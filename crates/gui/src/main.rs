//! The windowed version of the file manager.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod article;
mod attributes;
mod calendar;
mod commands;
mod computers;
#[cfg(windows)]
mod desktop;
mod diff;
mod dialogs;
mod exchange;
mod facts;
mod files;
mod grid;
mod history;
mod icons;
mod keys;
mod marked;
mod marks;
#[cfg(all(unix, not(target_os = "macos")))]
mod modifiers;
mod office;
mod page;
mod packed;
mod pages;
mod palette;
mod place;
mod platform;
mod rename;
mod rows;
#[cfg(feature = "script")]
mod script;
mod search;
mod setup;
#[cfg(windows)]
mod shell;
mod solid;
mod spaces;
mod table;
mod sync;
mod tabs;
mod thumbs;
mod title;
mod tools;
mod viewer;

use commander_core::config::Config;
use slint::ComponentHandle;
use std::path::PathBuf;

fn main() -> Result<(), slint::PlatformError> {
    // commander [left folder] [right folder]
    let mut args = std::env::args_os().skip(1).map(PathBuf::from).map(|p| {
        let far = commander_core::fs::typed(&p.to_string_lossy());
        far.unwrap_or_else(|| std::path::absolute(&p).unwrap_or(p))
    });
    let start = [args.next(), args.next()];
    let cfg = Config::load();
    #[cfg(feature = "script")]
    script::prepare()?;
    let win = commander_ui::MainWindow::new()?;
    let (width, height) = cfg.gui.window.unwrap_or((1240, 780));
    place::place(win.window(), None, (width, height + title::height(cfg.settings.title_commands)));
    if let Some(split) = cfg.gui.split {
        win.set_split(split.clamp(0.1, 0.9));
    }
    let maximized = cfg.gui.maximized;
    let app = app::App::new(win, cfg, start);
    app.connect();
    app.apply_settings();
    app.win.show()?;
    app.win.window().set_maximized(maximized);
    // The title bar can be coloured only when the window exists.
    app::later(&app, |app| {
        dress!(app, app.win);
        app.accept_drops();
        app.win.invoke_focus_list();
    });
    app.refresh(0);
    app.refresh(1);
    app.load_drives();
    commander_core::watch::drives(|| app::post(|app| app.load_drives()));
    #[cfg(feature = "script")]
    script::start(&app);
    slint::run_event_loop_until_quit()
}
