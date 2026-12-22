//! The timeline: bytes written as bars, free space as a line below, sharing one
//! time axis. Two plots because the two measures have different scales.

use crate::{app::Culprit, theme::Theme};
use culprit_core::{query::Bucket, time, units::bytes};
use gpui::{
    App, Bounds, Entity, FontFeatures, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder,
    Pixels, Point, SharedString, TextAlign, TextRun, Window, fill, font, point, px, size,
};
use std::{cell::Cell, rc::Rc};

pub const HEIGHT: f32 = 188.;
const BARS_TOP: f32 = 16.;
const BARS_H: f32 = 92.;
const LINE_TOP: f32 = 134.;
const LINE_H: f32 = 28.;
const AXIS_Y: f32 = 171.;

/// Bucket the pointer is over, and the bucket a drag began at.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Pointer {
    pub over: Option<usize>,
    pub from: Option<usize>,
}

pub struct Data {
    pub bars: Vec<u64>,
    pub buckets: Vec<Bucket>,
    pub step: i64,
    pub title: SharedString,
}

fn run(s: &str, color: Hsla) -> TextRun {
    let mut f = font(".SystemUIFont");
    f.features = FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]));
    TextRun { len: s.len(), font: f, color, ..Default::default() }
}

fn label(s: impl Into<SharedString>, at: Point<Pixels>, align: TextAlign, color: Hsla, w: &mut Window, cx: &mut App) {
    let s = s.into();
    let line = w.text_system().shape_line(s.clone(), px(11.), &[run(&s, color)], None);
    let x = match align {
        TextAlign::Right => at.x - line.width(),
        TextAlign::Center => at.x - line.width() / 2.,
        _ => at.x,
    };
    let _ = line.paint(point(x, at.y), px(14.), TextAlign::Left, None, w, cx);
}

fn tick(ts: i64, step: i64) -> String {
    let l = time::local(ts);
    if l.hour == 0 && l.min == 0 || step >= 14400 { time::date(ts) } else { time::clock(ts) }
}

pub fn bucket_at(x: Pixels, b: Bounds<Pixels>, n: usize) -> usize {
    let f = (x - b.left()) / b.size.width;
    ((f * n as f32).max(0.) as usize).min(n.saturating_sub(1))
}

pub fn paint(b: Bounds<Pixels>, d: &Data, p: Pointer, t: Theme, w: &mut Window, cx: &mut App) {
    let n = d.buckets.len();
    if n == 0 {
        return;
    }
    let slot = b.size.width / n as f32;
    let x = |i: usize| b.left() + slot * i as f32;
    let y = |v: f32| b.top() + px(v);
    let base = y(BARS_TOP + BARS_H);
    let hairline = |yy: Pixels, w: &mut Window| {
        w.paint_quad(fill(Bounds::new(point(b.left(), yy), size(b.size.width, px(1.))), t.line));
    };

    if let (Some(a), Some(o)) = (p.from, p.over) {
        let (lo, hi) = (a.min(o), a.max(o));
        let area = Bounds::new(point(x(lo), y(BARS_TOP)), size(x(hi + 1) - x(lo), px(LINE_TOP + LINE_H - BARS_TOP)));
        w.paint_quad(fill(area, t.written.opacity(0.12)));
    } else if let Some(o) = p.over {
        let area = Bounds::new(point(x(o), y(BARS_TOP)), size(slot, px(LINE_TOP + LINE_H - BARS_TOP)));
        w.paint_quad(fill(area, t.text.opacity(0.07)));
    }

    // Ticks land on round times and never collide.
    let round = |u: i64| 3600 % u == 0 || (u % 3600 == 0 && 86400 % u == 0) || u % 86400 == 0;
    let unit = (1..=n as i64)
        .map(|k| k * d.step)
        .find(|u| round(*u) && slot * (*u / d.step) as f32 >= px(76.))
        .unwrap_or(86400);
    for (i, bucket) in d.buckets.iter().enumerate() {
        let local = bucket.ts + time::local(bucket.ts).offset;
        if local.rem_euclid(unit) == 0 && x(i) + px(50.) < b.right() {
            let line = Bounds::new(point(x(i), y(BARS_TOP)), size(px(1.), px(AXIS_Y - BARS_TOP + 12.)));
            w.paint_quad(fill(line, t.line));
            label(tick(bucket.ts, d.step), point(x(i) + px(5.), y(AXIS_Y)), TextAlign::Left, t.muted, w, cx);
        }
    }

    let max = d.bars.iter().copied().max().unwrap_or(0);
    label(d.title.clone(), point(b.left(), y(-3.)), TextAlign::Left, t.muted, w, cx);
    if max > 0 {
        let s = format!("peak {} per {}", bytes(max), step_name(d.step));
        label(s, point(b.right(), y(-3.)), TextAlign::Right, t.muted, w, cx);
    }
    hairline(base, w);
    let gap = if slot > px(5.) { px(2.) } else { px(1.) };
    let bar_w = (slot - gap).max(px(1.)).min(px(24.));
    for (i, v) in d.bars.iter().enumerate().filter(|b| *b.1 > 0) {
        let h = px((*v as f64 / max as f64 * BARS_H as f64) as f32).max(px(1.));
        let left = x(i) + (slot - bar_w) / 2.;
        let r = px(3.).min(bar_w / 2.).min(h);
        let mut q = fill(Bounds::new(point(left, base - h), size(bar_w, h)), t.written);
        q.corner_radii.top_left = r;
        q.corner_radii.top_right = r;
        w.paint_quad(q);
    }

    let free = || d.buckets.iter().filter_map(|b| b.free);
    if let (Some(lo), Some(hi)) = (free().min(), free().max()) {
        label("Free space", point(b.left(), y(LINE_TOP - 18.)), TextAlign::Left, t.muted, w, cx);
        let (a, z) = (bytes(lo), bytes(hi));
        let s = if a == z { a } else { format!("{a} to {z}") };
        label(s, point(b.right(), y(LINE_TOP - 18.)), TextAlign::Right, t.muted, w, cx);
        // A range under 1% of the values is noise; do not blow it up to full height.
        let range = ((hi - lo) as f64).max(hi as f64 * 0.01).max(1.);
        let at = |i: usize, v: u64| {
            let f = (hi - v) as f64 / range;
            point(x(i) + slot / 2., y(LINE_TOP + 2. + f as f32 * (LINE_H - 4.)))
        };
        let mut path: Option<PathBuilder> = None;
        let mut last = None;
        let mut done = Vec::new();
        for (i, bucket) in d.buckets.iter().enumerate() {
            match bucket.free {
                Some(v) => {
                    let pt = at(i, v);
                    match &mut path {
                        Some(p) => p.line_to(pt),
                        None => {
                            let mut p = PathBuilder::stroke(px(2.));
                            p.move_to(pt);
                            path = Some(p);
                        }
                    }
                    last = Some(pt);
                }
                None => done.extend(path.take()), // Nothing recorded: leave a gap.
            }
        }
        done.extend(path);
        for p in done {
            if let Ok(p) = p.build() {
                w.paint_path(p, t.muted);
            }
        }
        if let Some(c) = last {
            for (r, color) in [(6., t.surface), (4., t.text)] {
                let dot = Bounds::new(c - point(px(r), px(r)), size(px(r * 2.), px(r * 2.)));
                w.paint_quad(fill(dot, color).corner_radii(px(r)));
            }
        }
    }

}

pub fn step_name(step: i64) -> String {
    match step {
        60 => "minute".into(),
        3600 => "hour".into(),
        86400 => "day".into(),
        s if s % 3600 == 0 => format!("{} hours", s / 3600),
        s => format!("{} minutes", s / 60),
    }
}

/// Hover, click and drag. Registered while painting so they know the bounds.
pub fn listen(b: Bounds<Pixels>, n: usize, app: Entity<Culprit>, seen: Rc<Cell<Bounds<Pixels>>>, w: &mut Window) {
    seen.set(b);
    if n == 0 {
        return;
    }
    let e = app.clone();
    w.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
        if !phase.bubble() {
            return;
        }
        let dragging = e.read(cx).pointer.from.is_some();
        let over = (b.contains(&ev.position) || dragging).then(|| bucket_at(ev.position.x, b, n));
        if e.read(cx).pointer.over != over {
            e.update(cx, |a, cx| {
                a.pointer.over = over;
                cx.notify();
            });
        }
    });
    let e = app.clone();
    w.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
        if phase.bubble() && ev.button == MouseButton::Left && b.contains(&ev.position) {
            let i = bucket_at(ev.position.x, b, n);
            e.update(cx, |a, cx| {
                a.pointer = Pointer { over: Some(i), from: Some(i) };
                cx.notify();
            });
        }
    });
    w.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
        if phase.bubble() && ev.button == MouseButton::Left && app.read(cx).pointer.from.is_some() {
            app.update(cx, |a, cx| a.finish_drag(cx));
        }
    });
}
