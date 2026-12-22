mod app;
mod chart;
mod theme;

use app::{Close, Culprit, Quit, Refresh};
use gpui::{
    App, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions, point, prelude::*, px, size,
};
use std::path::PathBuf;

const USAGE: &str = "Usage: culprit-app [--demo] [--db FILE]

  --demo     Show synthetic history instead of this Mac's
  --db FILE  Read history from another file";

fn history_file() -> anyhow::Result<(PathBuf, bool)> {
    let mut args = std::env::args().skip(1);
    let mut found = (culprit_core::default_db(), false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--demo" => {
                let f = std::env::temp_dir().join(format!("culprit-demo-{}.db", std::process::id()));
                culprit_core::demo::write(&f)?;
                found = (f, true);
            }
            "--db" => found.0 = args.next().map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("--db needs a file"))?,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            a if a.starts_with("-psn") => {} // Passed by Finder on some systems.
            _ => anyhow::bail!("unknown option {a}\n\n{USAGE}"),
        }
    }
    Ok(found)
}

fn main() -> anyhow::Result<()> {
    let (db, demo) = history_file()?;
    let file = db.clone();
    gpui_platform::application().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", Close, None),
            KeyBinding::new("cmd-r", Refresh, None),
        ]);
        app::bind_keys(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus([Menu::new("Culprit").items([
            MenuItem::action("Refresh", Refresh),
            MenuItem::action("Close Window", Close),
            MenuItem::separator(),
            MenuItem::action("Quit Culprit", Quit),
        ])]);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1080.), px(760.)), cx))),
            window_min_size: Some(size(px(820.), px(560.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Culprit".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(16.), px(17.))),
            }),
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| cx.new(|cx| Culprit::new(db, window, cx))).detach_and_log_err(cx);
        cx.activate(true);
    });
    if demo {
        let _ = std::fs::remove_file(file);
    }
    Ok(())
}
