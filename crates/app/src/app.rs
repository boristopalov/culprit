use crate::{
    chart::{self, Pointer},
    theme::Theme,
};
use culprit_core::{
    query::{ProcRow, Snapshot},
    store::Reader,
    time::{self, Range, now},
    tree::{ROOT, Tree},
    units::{bytes, signed},
};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Div, ElementId, FocusHandle, FontFeatures, FontWeight, Hsla,
    KeyBinding, Pixels, SharedString, Stateful, Task, Window, WindowControlArea, actions, canvas, div, prelude::*, px,
    relative, uniform_list,
};
use std::{cell::Cell, collections::HashSet, path::PathBuf, rc::Rc, time::Duration};

actions!(culprit, [Quit, Close, Refresh, Back, Hour, Day, Week, Month]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Back, None),
        KeyBinding::new("1", Hour, None),
        KeyBinding::new("2", Day, None),
        KeyBinding::new("3", Week, None),
        KeyBinding::new("4", Month, None),
    ]);
}

const PRESETS: [(&str, &str, i64); 4] = [
    ("1 hour", "hour", 3600),
    ("24 hours", "24 hours", 86400),
    ("7 days", "7 days", 7 * 86400),
    ("30 days", "30 days", 30 * 86400),
];
const INSTALL: &str = "sudo culprit install";
const ROW: f32 = 28.;

/// Something the user picked. Processes are identified by path because row
/// numbers change between snapshots.
#[derive(Clone, PartialEq)]
enum Pick {
    Proc(String),
    Folder(String),
}

struct TreeRow {
    node: usize,
    depth: usize,
    open: Option<bool>, // None: nothing inside
}

pub struct Culprit {
    db: PathBuf,
    focus: FocusHandle,
    preset: usize,
    zoom: Vec<Range>,
    snap: Option<Rc<Snapshot>>,
    error: Option<SharedString>,
    /// Narrows the other list.
    filter: Option<Pick>,
    /// Shown in the bar at the bottom.
    detail: Option<Pick>,
    by_growth: bool,
    procs: Vec<ProcRow>,
    tree: Tree,
    rows: Vec<TreeRow>,
    /// Folders whose open state differs from the default.
    toggled: HashSet<String>,
    chart: Rc<chart::Data>,
    chart_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub pointer: Pointer,
    copied: Option<&'static str>,
    loading: Task<()>,
    copied_reset: Task<()>,
    _tick: Task<()>,
}

fn home() -> &'static str {
    static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOME.get_or_init(|| std::env::var("HOME").unwrap_or_default())
}

fn pretty(p: &str) -> String {
    let h = home();
    if h.len() > 1 && culprit_core::query::within(p, h) { format!("~{}", &p[h.len()..]) } else { p.into() }
}

impl Culprit {
    pub fn new(db: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, _, cx| cx.notify()).detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // The recorder saves once a minute; more frequent reads find nothing new.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(20)).await;
                if this.update(cx, |a, cx| a.load(cx)).is_err() {
                    break;
                }
            }
        });
        let mut app = Self {
            db,
            focus,
            preset: 1,
            zoom: vec![],
            snap: None,
            error: None,
            filter: None,
            detail: None,
            by_growth: false,
            procs: vec![],
            tree: Tree::build(std::iter::empty()),
            rows: vec![],
            toggled: HashSet::new(),
            chart: Rc::new(chart::Data { bars: vec![], buckets: vec![], step: 60, title: "".into() }),
            chart_bounds: Default::default(),
            pointer: Pointer::default(),
            copied: None,
            loading: Task::ready(()),
            copied_reset: Task::ready(()),
            _tick: tick,
        };
        app.load(cx);
        app
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let db = self.db.clone();
        let range = self.zoom.last().copied().unwrap_or_else(|| Range::last(PRESETS[self.preset].2));
        let read = cx.background_spawn(async move { Reader::open(&db)?.snapshot(range) });
        // Replacing the task drops a load that is no longer wanted.
        self.loading = cx.spawn(async move |this, cx| {
            let r = read.await;
            let _ = this.update(cx, |a, cx| {
                match r {
                    Ok(s) => {
                        a.snap = Some(Rc::new(s));
                        a.error = None;
                    }
                    Err(e) => a.error = Some(format!("{e:#}").into()),
                }
                a.derive();
                cx.notify();
            });
        });
    }

    /// Recomputes everything shown from the snapshot and the current filter.
    fn derive(&mut self) {
        let Some(s) = self.snap.clone() else { return };
        let proc = match &self.filter {
            Some(Pick::Proc(path)) => s.procs.iter().position(|p| p.path == *path).map(|i| i as u32),
            _ => None,
        };
        let folder = match &self.filter {
            Some(Pick::Folder(f)) => Some(f.as_str()),
            _ => None,
        };
        self.procs = s.processes(folder);
        if self.by_growth || folder.is_some() {
            self.procs.sort_by_key(|r| std::cmp::Reverse((r.delta.net(), r.written)));
        } else {
            self.procs.sort_by_key(|r| std::cmp::Reverse((r.written, r.delta.net())));
        }
        self.tree = s.tree(proc);
        self.flatten();
        self.chart = Rc::new(chart::Data {
            bars: s.timeline(proc),
            buckets: s.buckets.clone(),
            step: s.step,
            title: match proc {
                Some(p) => format!("Written by {}", s.procs[p as usize].name).into(),
                None => "Written to disk".into(),
            },
        });
    }

    fn flatten(&mut self) {
        self.rows.clear();
        let total = self.tree.nodes[ROOT].children.iter().map(|c| self.tree.nodes[*c].total.net().abs()).sum::<i64>();
        let mut stack: Vec<_> = self.tree.nodes[ROOT].children.iter().rev().map(|c| (*c, 0)).collect();
        while let Some((i, depth)) = stack.pop() {
            let n = &self.tree.nodes[i];
            let open = (!n.children.is_empty()).then(|| {
                // Start with the interesting parts already open.
                let default = depth < 4 && n.total.net().abs() * 8 >= total && total > 0;
                default != self.toggled.contains(&n.path)
            });
            self.rows.push(TreeRow { node: i, depth, open });
            if open == Some(true) {
                stack.extend(n.children.iter().rev().map(|c| (*c, depth + 1)));
            }
        }
    }

    fn pick(&mut self, p: Pick, cx: &mut Context<Self>) {
        let same_kind = |a: &Pick| std::mem::discriminant(a) == std::mem::discriminant(&p);
        if self.detail.as_ref() == Some(&p) {
            // A second click undoes the first.
            self.detail = self.filter.take_if(|f| *f != p);
            self.filter = self.detail.clone();
        } else {
            // Picking inside an already narrowed list inspects without losing it.
            if self.filter.as_ref().is_none_or(same_kind) {
                self.filter = Some(p.clone());
            }
            self.detail = Some(p);
        }
        self.derive();
        cx.notify();
    }

    fn clear_filter(&mut self, cx: &mut Context<Self>) {
        self.filter = None;
        self.detail = None;
        self.derive();
        cx.notify();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.pointer.from.take().is_some() {
            cx.notify();
        } else if self.filter.is_some() || self.detail.is_some() {
            self.clear_filter(cx);
        } else if self.zoom.pop().is_some() {
            self.load(cx);
        }
    }

    fn set_preset(&mut self, i: usize, cx: &mut Context<Self>) {
        self.preset = i;
        self.zoom.clear();
        self.load(cx);
        cx.notify();
    }

    pub fn finish_drag(&mut self, cx: &mut Context<Self>) {
        let Pointer { over, from } = std::mem::take(&mut self.pointer);
        let (Some(a), Some(b)) = (from, over) else { return };
        let (lo, hi, step) = (a.min(b), a.max(b), self.chart.step);
        if let (Some(first), Some(last)) = (self.chart.buckets.get(lo), self.chart.buckets.get(hi))
            && (hi > lo || step > 60)
        {
            let r = Range { from: first.ts, to: last.ts + step };
            if self.zoom.last() != Some(&r) {
                self.zoom.push(r);
                self.load(cx);
            }
        }
        cx.notify();
    }

    fn copy(&mut self, what: &'static str, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(what);
        self.copied_reset = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1400)).await;
            let _ = this.update(cx, |a, cx| {
                a.copied = None;
                cx.notify();
            });
        });
        cx.notify();
    }

    // ---- views ----

    fn button(&self, id: &'static str, label: &'static str, t: Theme) -> Stateful<Div> {
        div()
            .id(id)
            .px_2p5()
            .h(px(24.))
            .flex()
            .flex_none()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(t.line)
            .bg(t.surface)
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .child(if self.copied == Some(id) { "Copied" } else { label })
    }

    fn header(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.snap.as_ref().map(|s| &s.status);
        let (dot, text) = match live {
            Some(s) if s.recording() && !s.scan_done => (t.warn, "Recording, still measuring existing files".into()),
            Some(s) if s.recording() => (t.good, "Recording".to_string()),
            Some(s) => (t.warn, s.updated.map_or("Recorder is not running".into(), |u| {
                format!("Recorder stopped {}", time::ago(now() - u))
            })),
            None => (t.muted, "".into()),
        };
        let stopped = live.is_some_and(|s| !s.recording());
        div()
            .h(px(46.))
            .flex_none()
            .pl(px(if cfg!(target_os = "macos") { 88. } else { 20. }))
            .pr(px(20.))
            .flex()
            .items_center()
            .gap_3()
            .window_control_area(WindowControlArea::Drag)
            .child(
                div().flex().flex_none().p(px(2.)).gap(px(2.)).rounded_lg().bg(t.line.opacity(0.7)).children(
                    PRESETS.iter().enumerate().map(|(i, p)| {
                        let on = i == self.preset && self.zoom.is_empty();
                        div()
                            .id(p.0)
                            .occlude()
                            .px_2p5()
                            .py(px(3.))
                            .rounded_md()
                            .cursor_pointer()
                            .text_color(if on { t.text } else { t.muted })
                            .when(on, |d| d.bg(t.raised).shadow_xs())
                            .hover(move |s| s.text_color(t.text))
                            .on_click(cx.listener(move |a, _, _, cx| a.set_preset(i, cx)))
                            .child(p.0)
                    }),
                ),
            )
            .children(self.zoom.last().map(|r| {
                div()
                    .id("unzoom")
                    .occlude()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py(px(4.))
                    .rounded_md()
                    .bg(t.selected)
                    .cursor_pointer()
                    .on_click(cx.listener(|a, _, _, cx| {
                        a.zoom.pop();
                        a.load(cx);
                    }))
                    .child(time::span(*r))
                    .child(div().text_color(t.muted).child("✕"))
            }))
            .child(div().flex_1())
            .when(stopped, |d| {
                d.child(
                    self.button("restart", "Copy start command", t)
                        .occlude()
                        .on_click(cx.listener(|a, _, _, cx| a.copy("restart", INSTALL.into(), cx))),
                )
            })
            .when(live.is_some(), |d| d.child(div().flex_none().size(px(8.)).rounded_full().bg(dot)))
            .child(div().flex_none().text_color(t.muted).child(text))
    }

    fn headline(&self, s: &Snapshot, t: Theme) -> impl IntoElement {
        let when = match self.zoom.last() {
            Some(_) => "in this period".to_string(),
            None => format!("in the last {}", PRESETS[self.preset].1),
        };
        let title = match s.free_change {
            n if n.abs() < 50_000_000 => format!("Free space barely changed {when}"),
            n if n < 0 => format!("You lost {} of free space {when}", bytes(n.unsigned_abs())),
            n => format!("You gained {} of free space {when}", bytes(n as u64)),
        };
        let all = s.processes(None);
        let name = |r: &ProcRow| s.procs[r.proc as usize].name.clone();
        let grew = all.iter().max_by_key(|r| r.delta.net()).filter(|r| r.delta.net() > 0);
        let wrote = all.iter().max_by_key(|r| r.written).filter(|r| r.written > 0);
        let mut detail = match (grew, wrote) {
            (Some(g), Some(w)) if g.proc == w.proc => {
                format!("{} took the most space, {}, and wrote the most, {}.", name(g), bytes(g.delta.net() as u64), bytes(w.written))
            }
            (Some(g), Some(w)) => format!(
                "{} took the most space, {}. {} wrote the most, {}.",
                name(g),
                bytes(g.delta.net() as u64),
                name(w),
                bytes(w.written)
            ),
            (None, Some(w)) => format!("{} wrote the most, {}.", name(w), bytes(w.written)),
            _ => "Nothing recorded in this period.".into(),
        };
        // Growth Culprit cannot see: snapshots, other volumes, missed files.
        let unseen = -s.free_change - s.grew();
        if unseen > 1_000_000_000 && unseen * 5 > s.free_change.abs() {
            detail += &format!(" {} is outside tracked files, such as snapshots.", bytes(unseen as u64));
        }
        if let Some(since) = s.status.since.filter(|x| *x > s.range.from + s.step) {
            detail += &format!(" History starts {}.", time::date_clock(since));
        }
        let used = 1. - s.free as f32 / s.total.max(1) as f32;
        div()
            .flex()
            .flex_none()
            .items_end()
            .gap_8()
            .px(px(20.))
            .pt_2()
            .pb_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).line_height(px(30.)).child(title))
                    .child(div().text_color(t.muted).line_height(px(19.)).child(detail)),
            )
            .child(
                div()
                    .w(px(210.))
                    .flex_none()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{} free", bytes(s.free))))
                            .child(div().text_color(t.muted).child(format!("of {}", bytes(s.total)))),
                    )
                    .child(
                        div().mt(px(6.)).mb(px(5.)).h(px(6.)).rounded_full().bg(t.line).child(
                            div().h_full().rounded_full().bg(t.muted).w(relative(used.clamp(0., 1.))),
                        ),
                    ),
            )
    }

    fn timeline(&self, s: &Snapshot, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (data, pointer, app) = (self.chart.clone(), self.pointer, cx.entity());
        let bounds = self.chart_bounds.clone();
        let hint = if self.pointer.from.is_some() { "Release to zoom in" } else { "Click or drag to zoom in" };
        div()
            .relative()
            .flex_none()
            .mx(px(20.))
            .px_4()
            .pt_4()
            .pb_2()
            .rounded_lg()
            .border_1()
            .border_color(t.line)
            .bg(t.surface)
            .child(
                canvas(
                    |_, _, _| (),
                    move |b, _, w, cx| {
                        chart::paint(b, &data, pointer, t, w, cx);
                        chart::listen(b, data.buckets.len(), app, bounds, w);
                    },
                )
                .w_full()
                .h(px(chart::HEIGHT))
                .cursor(CursorStyle::Crosshair),
            )
            .children(self.pointer.over.and_then(|i| self.tooltip(s, i, hint, t)))
    }

    fn tooltip(&self, s: &Snapshot, i: usize, hint: &'static str, t: Theme) -> Option<impl IntoElement> {
        let (lo, hi) = match self.pointer.from {
            Some(f) => (f.min(i), f.max(i)),
            None => (i, i),
        };
        let first = self.chart.buckets.get(lo)?;
        let last = self.chart.buckets.get(hi)?;
        let written: u64 = self.chart.bars.get(lo..=hi)?.iter().sum();
        let mut by = vec![0u64; s.procs.len()];
        if !matches!(self.filter, Some(Pick::Proc(_))) {
            for (b, p, n) in &s.writes {
                if (lo..=hi).contains(&(*b as usize)) {
                    by[*p as usize] += n;
                }
            }
        }
        let mut top: Vec<_> = by.into_iter().enumerate().filter(|e| e.1 > 0).collect();
        top.sort_by_key(|e| std::cmp::Reverse(e.1));
        let line = |k: String, v: String, color: Hsla| {
            div()
                .flex()
                .justify_between()
                .gap_4()
                .child(div().truncate().text_color(color).child(k))
                .child(div().flex_none().child(v))
        };
        let b = self.chart_bounds.get();
        let slot = b.size.width / self.chart.buckets.len().max(1) as f32;
        let width = px(220.);
        let mut x = slot * (i as f32 + 1.) + px(26.);
        if x + width > b.size.width {
            x = slot * i as f32 - width + px(6.);
        }
        Some(
            div()
                .absolute()
                .left(x)
                .top(px(20.))
                .w(width)
                .p_2p5()
                .rounded_md()
                .border_1()
                .border_color(t.line)
                .bg(t.surface)
                .shadow_md()
                .text_size(px(12.))
                .line_height(px(17.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(time::span(Range {
                    from: first.ts,
                    to: last.ts + self.chart.step,
                })))
                .child(line("Written".into(), bytes(written), t.muted))
                .children(last.free.map(|f| line("Free space".into(), bytes(f), t.muted)))
                .when(!top.is_empty(), |d| d.child(div().my(px(5.)).h(px(1.)).bg(t.line)))
                .children(top.iter().take(3).map(|(p, n)| line(s.procs[*p].name.clone(), bytes(*n), t.text)))
                .child(div().mt(px(5.)).text_color(t.muted).child(hint)),
        )
    }

    fn panel(&self, title: String, filtered: bool, t: Theme, cx: &mut Context<Self>) -> Div {
        div().flex().flex_col().flex_1().min_w_0().rounded_lg().border_1().border_color(t.line).bg(t.surface).child(
            div()
                .h(px(38.))
                .flex_none()
                .px_4()
                .flex()
                .items_center()
                .gap_2()
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                .when(filtered, |d| {
                    d.child(
                        div()
                            .id("clear-filter")
                            .flex_none()
                            .px_1p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(t.muted)
                            .hover(move |s| s.bg(t.hover).text_color(t.text))
                            .on_click(cx.listener(|a, _, _, cx| a.clear_filter(cx)))
                            .child("Show all"),
                    )
                }),
        )
    }

    fn processes(&self, s: &Rc<Snapshot>, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = match &self.filter {
            Some(Pick::Folder(f)) => Some(f.clone()),
            _ => None,
        };
        let title = match &folder {
            Some(f) => format!("What changed {}", f.rsplit('/').next().unwrap_or(f)),
            None => "Processes".into(),
        };
        let by_growth = self.by_growth || folder.is_some();
        let sortable = folder.is_none();
        let sort = |id: &'static str, label: &'static str, growth: bool, width: f32, cx: &mut Context<Self>| {
            let on = by_growth == growth;
            div()
                .id(id)
                .w(px(width))
                .flex_none()
                .text_right()
                .text_color(if on { t.text } else { t.muted })
                .when(sortable, |d| {
                    d.cursor_pointer().hover(move |s| s.text_color(t.text)).on_click(cx.listener(move |a, _, _, cx| {
                        a.by_growth = growth;
                        a.derive();
                        cx.notify();
                    }))
                })
                .child(if on { format!("{label} ↓") } else { label.into() })
        };
        let max = self.procs.iter().map(|r| if by_growth { r.delta.net().unsigned_abs() } else { r.written }).max();
        let (max, snap, in_folder) = (max.unwrap_or(0).max(1), s.clone(), folder.is_some());
        let mut head = div()
            .flex()
            .flex_none()
            .px_4()
            .pb_1()
            .gap_3()
            .text_size(px(11.))
            .text_color(t.muted)
            .child(div().flex_1());
        if !in_folder {
            head = head.child(sort("by-written", "Written", false, 156., cx));
        }
        head = head.child(sort("by-growth", "Space taken", true, if in_folder { 176. } else { 84. }, cx));
        let list = uniform_list(
            "processes",
            self.procs.len(),
            cx.processor(move |a, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let r = a.procs[i];
                        let p = &snap.procs[r.proc as usize];
                        let pick = Pick::Proc(p.path.clone());
                        let on = a.detail.as_ref() == Some(&pick) || a.filter.as_ref() == Some(&pick);
                        let (value, color) = if by_growth {
                            (r.delta.net().unsigned_abs(), space_color(r.delta.net(), t))
                        } else {
                            (r.written, t.written)
                        };
                        let written = div().w(px(64.)).flex_none().text_right().child(bytes(r.written));
                        let space = div()
                            .w(px(84.))
                            .flex_none()
                            .text_right()
                            .when(!by_growth, |d| d.text_color(t.muted))
                            .child(signed(r.delta.net()));
                        row(("proc", i), on, t)
                            .on_click(cx.listener(move |a, _, _, cx| a.pick(pick.clone(), cx)))
                            .child(div().flex_1().min_w_0().truncate().child(p.name.clone()))
                            .child(bar(value as f64 / max as f64, color, t))
                            .when(!in_folder, |d| d.child(written))
                            .child(space)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0();
        self.panel(title, in_folder, t, cx)
            .child(head)
            .child(if self.procs.is_empty() {
                empty("No recorded activity in this period", t).into_any_element()
            } else {
                list.into_any_element()
            })
            .when(!in_folder && s.unattributed > 100_000_000, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px_4()
                        .py_2()
                        .border_t_1()
                        .border_color(t.line)
                        .text_size(px(12.))
                        .text_color(t.muted)
                        .truncate()
                        .child(format!("{} more written, process unknown", bytes(s.unattributed))),
                )
            })
    }

    fn folders(&self, s: &Snapshot, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let filtered = matches!(self.filter, Some(Pick::Proc(_)));
        let title = match &self.filter {
            Some(Pick::Proc(p)) => {
                let name = s.procs.iter().find(|x| x.path == *p).map_or("this process", |x| &x.name);
                format!("Where {name} takes space")
            }
            _ => "Folders".into(),
        };
        let max = self.rows.iter().map(|r| self.tree.nodes[r.node].total.net().unsigned_abs()).max().unwrap_or(0).max(1);
        let list = uniform_list(
            "folders",
            self.rows.len(),
            cx.processor(move |a, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let r = &a.rows[i];
                        let n = &a.tree.nodes[r.node];
                        let pick = Pick::Folder(n.path.clone());
                        let on = a.detail.as_ref() == Some(&pick) || a.filter.as_ref() == Some(&pick);
                        let net = n.total.net();
                        let path = n.path.clone();
                        let arrow = div()
                            .id(("toggle", i))
                            .w(px(16.))
                            .h_full()
                            .flex()
                            .flex_none()
                            .items_center()
                            .text_color(t.muted)
                            .text_size(px(9.))
                            .when_some(r.open, |d, open| {
                                d.child(if open { "▼" } else { "▶" }).hover(move |s| s.text_color(t.text)).on_click(
                                    cx.listener(move |a, _, _, cx| {
                                        cx.stop_propagation();
                                        if !a.toggled.remove(&path) {
                                            a.toggled.insert(path.clone());
                                        }
                                        a.flatten();
                                        cx.notify();
                                    }),
                                )
                            });
                        let name = if r.depth == 0 { pretty(&n.path) } else { n.name.clone() };
                        row(("folder", i), on, t)
                            .on_click(cx.listener(move |a, _, _, cx| a.pick(pick.clone(), cx)))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .pl(px(r.depth as f32 * 14.))
                                    .child(arrow)
                                    .child(div().flex_1().min_w_0().whitespace_nowrap().text_ellipsis_start().child(name)),
                            )
                            .child(bar(net.unsigned_abs() as f64 / max as f64, space_color(net, t), t))
                            .child(div().w(px(72.)).flex_none().text_right().child(signed(net)))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0();
        let key = |c: Hsla, label: &'static str| {
            div().flex().items_center().gap_1p5().child(div().size(px(8.)).rounded_xs().bg(c)).child(label)
        };
        self.panel(title, filtered, t, cx)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .px_4()
                    .pb_1()
                    .gap_3()
                    .text_size(px(11.))
                    .text_color(t.muted)
                    .child(key(t.grew, "grew"))
                    .child(key(t.shrank, "shrank"))
                    .child(div().flex_1())
                    .child("Space taken"),
            )
            .child(if self.rows.is_empty() {
                empty("No folder grew or shrank noticeably", t).into_any_element()
            } else {
                list.into_any_element()
            })
    }

    fn details(&self, s: &Snapshot, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let base = div()
            .h(px(44.))
            .flex_none()
            .px(px(20.))
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.));
        let Some(pick) = &self.detail else {
            return base
                .text_color(t.muted)
                .child("Select a process to see where it takes space, or a folder to see what changed it.");
        };
        let (path, note, pid) = match pick {
            Pick::Proc(path) => {
                let p = s.procs.iter().find(|p| p.path == *path);
                let pid = p.map(|p| p.pid).filter(|p| *p > 0);
                (path.clone(), pid.map_or(String::new(), |p| format!("last PID {p}")), pid)
            }
            Pick::Folder(path) => {
                let n = self.tree.nodes.iter().find(|n| n.path == *path).map_or(0, |n| n.total.changes);
                (path.clone(), format!("{n} file {}", if n == 1 { "write" } else { "writes" }), None)
            }
        };
        // kernel_task and unidentified processes have no file to show.
        let real = path.starts_with('/');
        let (reveal, copy) = (path.clone(), path.clone());
        base.child(div().min_w_0().whitespace_nowrap().text_ellipsis_start().child(pretty(&path)))
            .child(div().flex_none().text_color(t.muted).child(note))
            .child(div().flex_1())
            .when(real, |d| {
                d.child(self.button("reveal", "Show in Finder", t).on_click(cx.listener(move |_, _, _, cx| {
                    // It may have been deleted since; show the nearest folder left.
                    let mut p = std::path::Path::new(&reveal);
                    while !p.exists()
                        && let Some(up) = p.parent()
                    {
                        p = up;
                    }
                    cx.reveal_path(p);
                })))
                .child(
                    self.button("copy-path", "Copy path", t)
                        .on_click(cx.listener(move |a, _, _, cx| a.copy("copy-path", copy.clone(), cx))),
                )
            })
            .when_some(pid, |d, pid| {
                d.child(
                    self.button("copy-pid", "Copy PID", t)
                        .on_click(cx.listener(move |a, _, _, cx| a.copy("copy-pid", pid.to_string(), cx))),
                )
            })
    }

    fn welcome(&self, e: SharedString, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let missing = matches!(self.db.try_exists(), Ok(false));
        let (title, text) = if missing {
            ("Start recording", "macOS keeps no history of disk writes, so Culprit has to record it. Run this once in Terminal:".into())
        } else {
            ("History can't be read", e)
        };
        div().flex_1().flex().items_center().justify_center().child(
            div()
                .w(px(440.))
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(t.muted).line_height(px(20.)).child(text))
                .when(missing, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(t.line)
                            .bg(t.surface)
                            .child(div().font_family("Menlo").child(INSTALL))
                            .child(
                                self.button("copy-install", "Copy", t)
                                    .on_click(cx.listener(|a, _, _, cx| a.copy("copy-install", INSTALL.into(), cx))),
                            ),
                    )
                    .child(div().text_color(t.muted).child("Results appear here within a minute."))
                }),
        )
    }
}

fn space_color(net: i64, t: Theme) -> Hsla {
    if net >= 0 { t.grew } else { t.shrank }
}

fn bar(share: f64, color: Hsla, t: Theme) -> impl IntoElement {
    div().w(px(80.)).h(px(6.)).flex_none().rounded_r(px(3.)).bg(t.line.opacity(0.45)).when(share > 0., |d| {
        d.child(div().h_full().min_w(px(2.)).w(relative(share.min(1.) as f32)).rounded_r(px(3.)).bg(color))
    })
}

fn row(id: impl Into<ElementId>, on: bool, t: Theme) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(ROW))
        .w_full()
        .px_4()
        .flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .when(on, |d| d.bg(t.selected))
        .when(!on, |d| d.hover(move |s| s.bg(t.hover)))
}

fn empty(text: &'static str, t: Theme) -> impl IntoElement {
    div().flex_1().flex().items_center().justify_center().text_color(t.muted).child(text)
}

impl Render for Culprit {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(window.appearance());
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(13.))
            .font_family(".SystemUIFont")
            .font_features(FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)])))
            .track_focus(&self.focus)
            .on_action(cx.listener(|a, _: &Back, _, cx| a.back(cx)))
            .on_action(cx.listener(|a, _: &Refresh, _, cx| a.load(cx)))
            .on_action(cx.listener(|_, _: &Close, w, _| w.remove_window()))
            .on_action(cx.listener(|a, _: &Hour, _, cx| a.set_preset(0, cx)))
            .on_action(cx.listener(|a, _: &Day, _, cx| a.set_preset(1, cx)))
            .on_action(cx.listener(|a, _: &Week, _, cx| a.set_preset(2, cx)))
            .on_action(cx.listener(|a, _: &Month, _, cx| a.set_preset(3, cx)))
            .child(self.header(t, cx));
        match (&self.snap, &self.error) {
            (_, Some(e)) => root.child(self.welcome(e.clone(), t, cx)),
            (None, None) => root,
            (Some(s), None) => {
                let s = s.clone();
                root.child(self.headline(&s, t))
                    .child(self.timeline(&s, t, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .gap_3()
                            .px(px(20.))
                            .pt_3()
                            .child(self.processes(&s, t, cx))
                            .child(self.folders(&s, t, cx)),
                    )
                    .child(self.details(&s, t, cx))
            }
        }
    }
}
