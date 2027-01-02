//! The console version of the file manager, in the manner of Midnight
//! Commander.

mod app;
mod dialog;
mod draw;
mod editor;
mod files;
mod find;
mod keys;
mod menu;
mod packed;
#[cfg(test)]
mod tests;
mod theme;
mod viewer;

use app::App;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use std::io::{self, stdout, IsTerminal};
use std::path::PathBuf;

pub type Screen = ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>;

pub fn enter() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)
}

pub fn leave() -> io::Result<()> {
    execute!(stdout(), DisableBracketedPaste, DisableMouseCapture, LeaveAlternateScreen)?;
    execute!(stdout(), crossterm::cursor::Show)?;
    disable_raw_mode()
}

fn usage() {
    println!(
        "commander-tui [LEFT] [RIGHT]\n\n\
         Two-panel file manager for the console.\n\n\
         \x20 LEFT, RIGHT     folders or archives to open\n\
         \x20 -v, --view FILE show a file and exit\n\
         \x20 -e, --edit FILE edit a file and exit\n\
         \x20 -V, --version   version\n\
         \x20 -h, --help      this text"
    );
}

fn main() -> io::Result<()> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut only = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_string_lossy().as_ref() {
            "-h" | "--help" => {
                usage();
                return Ok(());
            }
            "-V" | "--version" => {
                println!("commander-tui {}", commander_version::VERSION);
                return Ok(());
            }
            mode @ ("-v" | "--view" | "-e" | "--edit") => {
                let Some(file) = args.next() else {
                    usage();
                    std::process::exit(2);
                };
                only = Some((mode.contains('e') && !mode.contains('v'), PathBuf::from(file)));
            }
            text if text.starts_with('-') => {
                usage();
                std::process::exit(2);
            }
            _ => paths.push(std::path::absolute(&a).unwrap_or(a.into())),
        }
    }
    if !stdout().is_terminal() {
        eprintln!("commander-tui needs a terminal");
        std::process::exit(1);
    }

    // The terminal must stay usable even after a crash.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = leave();
        hook(info);
    }));
    // Ctrl+C is meant for the program started from the command line. A handler,
    // unlike ignoring, is not inherited by that program.
    let _ = ctrlc::set_handler(|| {});
    let mut app = App::new(paths);
    enter()?;
    let result = (|| {
        let mut screen = Screen::new(ratatui::backend::CrosstermBackend::new(stdout()))?;
        if let Some((edit, file)) = only {
            app.only(edit, &std::path::absolute(&file).unwrap_or(file));
        }
        app.run(&mut screen)
    })();
    leave()?;
    app.save();
    result
}
