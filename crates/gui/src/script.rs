//! Drives the program from a text file, for checking it without touching the
//! real mouse and keyboard. The windows stay outside of the screen and do not
//! take the focus:
//!
//! ```text
//! cargo build -p commander-gui --features script
//! COMMANDER_SCRIPT=steps.txt target/debug/commander
//! ```
//!
//! Steps: `key Ctrl+F5`, `type text`, `click X Y`, `double X Y`, `right X Y`,
//! `move X Y`, `down X Y`, `up X Y`, `drag X Y X2 Y2`, `middle X Y X2 Y2` (a drag with
//! the middle button), `pull X Y X2 Y2` (the same with the right one),
//! `wheel X Y DELTA`, `zoom X Y DELTA` (the wheel with Ctrl), `cmd Name`, `wait MS`,
//! `size W H`, `shot FILE.bmp`, `quit`. They go to the window opened last.
//! `expect NAME` ends the program if the cursor is on another file. `mac` shows the
//! title bar as it is on macOS, without the three buttons.
//!
//! A wrong click must not reach real files: the program ends at once if a panel
//! shows a folder outside of `COMMANDER_SCRIPT_ROOT` (without it, outside of the
//! folder of the script). Other computers are allowed, or only this folder of them:
//! `COMMANDER_SCRIPT_FAR`.

use crate::app::App;
use commander_core::fs;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{LogicalPosition, SharedString, Timer, TimerMode};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Must be called before the first window is created.
pub fn prepare() -> Result<(), slint::PlatformError> {
    use slint::winit_030::winit::{dpi::PhysicalPosition, window::Theme};
    if std::env::var_os("COMMANDER_SCRIPT").is_none() {
        return Ok(());
    }
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|a| {
            // The windows believe that the system is dark or light.
            let theme = std::env::var("COMMANDER_SYSTEM_THEME").ok().map(|t| match t.as_str() {
                "dark" => Theme::Dark,
                _ => Theme::Light,
            });
            a.with_active(false).with_position(PhysicalPosition::new(-20000, 0)).with_theme(theme)
        })
        .select()
}

pub fn start(app: &Rc<App>) {
    let Some(file) = std::env::var_os("COMMANDER_SCRIPT") else { return };
    let text = std::fs::read_to_string(&file).expect("script");
    let steps: VecDeque<String> =
        text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    let steps = RefCell::new(steps);
    // Several ones with `;` between them: a folder and its name in the network.
    let roots = std::env::var("COMMANDER_SCRIPT_ROOT")
        .unwrap_or_else(|_| Path::new(&file).parent().expect("a folder").display().to_string());
    let root = |r: &str| Path::new(r).canonicalize().expect("the folder of the check");
    let roots: Vec<PathBuf> = roots.split(';').map(root).collect();
    // Places that are not there and must not be asked: their names only.
    let dead = std::env::var("COMMANDER_SCRIPT_DEAD").unwrap_or_default();
    let far = std::env::var_os("COMMANDER_SCRIPT_FAR").map(PathBuf::from);
    let until = RefCell::new(Instant::now() + Duration::from_millis(1500));
    let timer = Rc::new(Timer::default());
    let keep = timer.clone();
    let app = app.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(60), move || {
        let _ = &keep;
        if Instant::now() < *until.borrow() {
            return;
        }
        let Some(line) = steps.borrow_mut().pop_front() else { return };
        let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
        if word == "mac" {
            app.win.set_title_native(true);
            return app.win.set_title_size(28.0);
        }
        if word == "wait" {
            *until.borrow_mut() = Instant::now() + Duration::from_millis(rest.parse().unwrap());
            return;
        }
        if !matches!(word, "shot" | "size" | "quit") {
            for side in 0..2 {
                let dir = app.location(side).work_dir();
                // A drive made of an image of the check is as good as its folder.
                #[cfg(windows)]
                let dir = commander_core::image::image_of(&dir).unwrap_or(dir);
                let inside = fs::is_remote(&dir) && far.as_ref().is_none_or(|f| dir.starts_with(f))
                    || commander_core::network::place(&dir).is_some()
                    || dead.split(';').any(|d| !d.is_empty() && dir.starts_with(d))
                    // A missing folder belongs to the nearest one that is there.
                    || dir.ancestors().find_map(|d| d.canonicalize().ok()).is_some_and(|d| roots.iter().any(|r| d.starts_with(r)));
                if !inside {
                    println!("STOPPED before \"{line}\": {} is not for checks", dir.display());
                    std::process::exit(3);
                }
            }
        }
        if word == "expect" {
            let here = app.with_tab(app.active.get(), |t| t.current().map(|e| e.name.clone()));
            if here.as_deref() != Some(rest) {
                println!("STOPPED: the cursor is on {here:?}, not on {rest:?}");
                std::process::exit(3);
            }
            return;
        }
        let start = Instant::now();
        step(&app, word, rest);
        if start.elapsed().as_millis() > 100 {
            println!("{} ms: {line}", start.elapsed().as_millis());
        }
    });
}

fn step(app: &Rc<App>, word: &str, rest: &str) {
    let child = app.windows.borrow().last().cloned();
    let window = match &child {
        Some(c) => c.window(),
        None => slint::ComponentHandle::window(&app.win),
    };
    let n: Vec<f32> = rest.split(' ').filter_map(|s| s.parse().ok()).collect();
    let send = |e: WindowEvent| {
        let _ = window.dispatch_event_with_result(e);
    };
    let at = |i: usize| LogicalPosition::new(n[i], n[i + 1]);
    let press = |button| {
        send(WindowEvent::PointerMoved { position: at(0) });
        send(WindowEvent::PointerPressed { position: at(0), button });
        send(WindowEvent::PointerReleased { position: at(0), button });
    };
    match word {
        "key" => {
            let mut parts: Vec<&str> = rest.split('+').collect();
            // "Ctrl++" ends with the key itself.
            if rest.ends_with('+') {
                parts.truncate(parts.len() - 2);
                parts.push("+");
            }
            let texts: Vec<SharedString> = parts.iter().map(|p| key(p)).collect();
            for text in &texts {
                send(WindowEvent::KeyPressed { text: text.clone() });
            }
            for text in texts.iter().rev() {
                send(WindowEvent::KeyReleased { text: text.clone() });
            }
        }
        "type" => {
            for c in rest.chars() {
                send(WindowEvent::KeyPressed { text: c.into() });
                send(WindowEvent::KeyReleased { text: c.into() });
            }
        }
        "move" => send(WindowEvent::PointerMoved { position: at(0) }),
        // The button stays pressed until "up".
        "down" => {
            send(WindowEvent::PointerMoved { position: at(0) });
            send(WindowEvent::PointerPressed { position: at(0), button: PointerEventButton::Left });
        }
        "up" => send(WindowEvent::PointerReleased {
            position: at(0),
            button: PointerEventButton::Left,
        }),
        "click" => press(PointerEventButton::Left),
        "right" => press(PointerEventButton::Right),
        "double" => {
            press(PointerEventButton::Left);
            press(PointerEventButton::Left);
        }
        "drag" | "middle" | "pull" => {
            let button = match word {
                "drag" => PointerEventButton::Left,
                "middle" => PointerEventButton::Middle,
                _ => PointerEventButton::Right,
            };
            send(WindowEvent::PointerMoved { position: at(0) });
            send(WindowEvent::PointerPressed { position: at(0), button });
            for i in 1..=8 {
                let k = i as f32 / 8.0;
                let position =
                    LogicalPosition::new(n[0] + (n[2] - n[0]) * k, n[1] + (n[3] - n[1]) * k);
                send(WindowEvent::PointerMoved { position });
            }
            send(WindowEvent::PointerReleased { position: at(2), button });
        }
        // Shows a drive as if it were on another computer.
        "share" => {
            for d in app.drives.borrow_mut().iter_mut().filter(|d| rest.contains(&d.label)) {
                (d.kind, d.volume) = (commander_core::drives::DriveKind::Share, r"\\nas\music".into());
            }
            (0..2).for_each(|side| app.sync_drives(side));
        }
        "wheel" | "zoom" => {
            let ctrl = SharedString::from(Key::Control);
            if word == "zoom" {
                send(WindowEvent::KeyPressed { text: ctrl.clone() });
            }
            send(WindowEvent::PointerScrolled { position: at(0), delta_x: 0.0, delta_y: n[2] });
            if word == "zoom" {
                send(WindowEvent::KeyReleased { text: ctrl });
            }
        }
        "cmd" => app.command(rest),
        "size" => window.set_size(slint::LogicalSize::new(n[0], n[1])),
        "shot" => match window.take_snapshot() {
            Ok(p) => save_bmp(rest, p.width(), p.height(), p.as_bytes()),
            Err(e) => println!("shot {rest}: {e}"),
        },
        "quit" => app.quit(),
        _ => println!("unknown step: {word}"),
    }
}

fn key(name: &str) -> SharedString {
    match name {
        "Ctrl" => Key::Control.into(),
        "Alt" => Key::Alt.into(),
        "Shift" => Key::Shift.into(),
        "Enter" => Key::Return.into(),
        "Esc" => Key::Escape.into(),
        "Tab" => Key::Tab.into(),
        "Backspace" => Key::Backspace.into(),
        "Del" => Key::Delete.into(),
        "Ins" => Key::Insert.into(),
        "Space" => " ".into(),
        "Up" => Key::UpArrow.into(),
        "Down" => Key::DownArrow.into(),
        "Left" => Key::LeftArrow.into(),
        "Right" => Key::RightArrow.into(),
        "Home" => Key::Home.into(),
        "End" => Key::End.into(),
        "PgUp" => Key::PageUp.into(),
        "PgDn" => Key::PageDown.into(),
        n if n.len() > 1 && n.starts_with('F') => {
            let i: u32 = n[1..].parse().expect("function key");
            char::from_u32(0xf704 + i - 1).expect("private area").into()
        }
        n => n.to_lowercase().as_str().into(),
    }
}

/// The simplest format there is: 32 bits per pixel, top row first.
fn save_bmp(file: &str, width: u32, height: u32, rgba: &[u8]) {
    let mut out = Vec::with_capacity(rgba.len() + 54);
    out.extend(b"BM");
    out.extend((54 + rgba.len() as u32).to_le_bytes());
    out.extend([0; 4]);
    out.extend(54u32.to_le_bytes());
    out.extend(40u32.to_le_bytes());
    out.extend(width.to_le_bytes());
    out.extend((-(height as i32)).to_le_bytes());
    out.extend([1, 0, 32, 0]);
    out.extend([0; 24]);
    for p in rgba.chunks_exact(4) {
        out.extend([p[2], p[1], p[0], p[3]]);
    }
    if let Err(e) = std::fs::write(file, out) {
        println!("{file}: {e}");
    }
}
