//! Pictures of files: the icon of the system, otherwise one from the program's
//! own library, otherwise the blank page.

use crate::app::App;
use commander_core::{Entry, Kind};
use commander_ui::{FileIcon, Panels};
use slint::{ComponentHandle, Image, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// The side of an icon of the system; its own size, so that it stays sharp.
const SIDE: f32 = 16.0;
/// Files with icons of their own are not remembered forever.
const LIMIT: usize = 4000;

/// Names the picture of an entry: what to ask the system for, "|" and the name
/// in the library. The first part is empty, "/" for any folder, "*.ext" for any
/// file of a type or a path; ">" in front of it stands for a link.
pub fn key(e: &Entry, on_disk: bool) -> String {
    // The system does not know the files of other computers either.
    let on_disk = on_disk && !commander_core::fs::is_remote(&e.path);
    let link = if matches!(e.kind, Kind::LinkDir | Kind::LinkFile) { ">" } else { "" };
    // Windows marks folders with an icon of their own as read-only or system.
    let special = cfg!(windows) && on_disk && e.attrs & 0x5 != 0;
    match e.kind {
        Kind::Parent => return "|up".into(),
        Kind::LinkBroken => return "|broken".into(),
        Kind::LinkDir => return ">/|folder-link".into(),
        Kind::Dir if special => return format!("{}|folder", e.path.display()),
        Kind::Dir => return "/|folder".into(),
        _ => {}
    }
    let name = e.name.rsplit(['/', '\\']).next().unwrap_or_default();
    let known = commander_icons::find(name);
    let program = if e.is_executable() { "program" } else { commander_icons::DEFAULT };
    let picture = known.unwrap_or(program);
    let ext = e.ext().to_lowercase();
    // These have a picture inside or lead to something that has it.
    let own = ["exe", "scr", "ico", "cur", "ani", "lnk", "url", "msc", "appref-ms"];
    match ext.as_str() {
        "" => format!("|{picture}"),
        x if on_disk && own.contains(&x) => format!("{link}{}|{picture}", e.path.display()),
        _ => format!("{link}*.{ext}|{picture}"),
    }
}

#[derive(Default)]
pub struct Icons {
    /// Answers of the system; `None` while there is no answer or no icon.
    known: RefCell<HashMap<String, Option<Image>>>,
    library: RefCell<HashMap<String, Image>>,
    /// The side of the icons in pixels of the screen.
    side: Cell<usize>,
    redraw: Timer,
    #[cfg(windows)]
    worker: std::cell::OnceCell<std::sync::mpsc::Sender<(String, usize)>>,
}

impl Icons {
    pub fn get(&self, key: &str, scale: f32) -> FileIcon {
        let (system, picture) = key.rsplit_once('|').unwrap_or(("", key));
        if !system.is_empty() {
            if let Some(image) = self.system(system, (SIDE * scale).round() as usize) {
                return FileIcon { image, side: SIDE };
            }
        }
        FileIcon { image: self.own(picture), side: 18.0 }
    }

    fn own(&self, picture: &str) -> Image {
        if let Some(image) = self.library.borrow().get(picture) {
            return image.clone();
        }
        let svg = commander_icons::svg(picture).unwrap_or_default();
        let image = Image::load_from_svg_data(svg).unwrap_or_default();
        self.library.borrow_mut().insert(picture.into(), image.clone());
        image
    }

    /// Asks the system in the background if it has not been asked yet.
    fn system(&self, key: &str, side: usize) -> Option<Image> {
        let mut known = self.known.borrow_mut();
        if self.side.replace(side) != side || known.len() > LIMIT {
            known.clear();
        }
        if let Some(image) = known.get(key) {
            return image.clone();
        }
        known.insert(key.into(), None);
        self.ask(key, side);
        None
    }

    /// Icons of single files may have changed.
    pub fn forget_files(&self) {
        self.known.borrow_mut().retain(|k, _| k.contains('*') || k.ends_with('/'));
    }

    #[cfg(not(windows))]
    fn ask(&self, _: &str, _: usize) {}

    #[cfg(windows)]
    fn ask(&self, key: &str, side: usize) {
        let worker = self.worker.get_or_init(|| {
            let (send, wanted) = std::sync::mpsc::channel();
            std::thread::spawn(move || work(wanted));
            send
        });
        let _ = worker.send((key.into(), side));
    }

    #[cfg(windows)]
    fn answer(&self, app: &Rc<App>, key: String, side: usize, picture: crate::shell::Picture) {
        // The window has moved to a screen of another scale in the meantime.
        if side != self.side.get() {
            return;
        }
        use slint::{Rgba8Pixel, SharedPixelBuffer};
        let side = picture.side as u32;
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&picture.rgba, side, side);
        self.known.borrow_mut().insert(key, Some(Image::from_rgba8(pixels)));
        self.show(app);
    }

    /// Several answers are shown together.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn show(&self, app: &Rc<App>) {
        if self.redraw.running() {
            return;
        }
        let app = Rc::downgrade(app);
        self.redraw.start(TimerMode::SingleShot, Duration::from_millis(20), move || {
            if let Some(app) = app.upgrade() {
                let panels = app.win.global::<Panels>();
                panels.set_icons(panels.get_icons() + 1);
            }
        });
    }
}

#[cfg(windows)]
fn work(wanted: std::sync::mpsc::Receiver<(String, usize)>) {
    use crate::shell::{Shell, Whose};
    let shell = Shell::new();
    let mut waiting = Vec::new();
    while let Ok(first) = wanted.recv() {
        waiting.push(first);
        // What was asked for last is on the screen now.
        while let Some((key, side)) = {
            waiting.extend(wanted.try_iter());
            waiting.pop()
        } {
            let name = key.strip_prefix('>');
            let link = name.is_some();
            let whose = match name.unwrap_or(&key) {
                "/" => Whose::Folder,
                k => k.strip_prefix("*.").map_or(Whose::Path(k), Whose::Type),
            };
            if let Some(picture) = shell.icon(whose, link, side) {
                crate::app::post(move |app| app.icons.answer(app, key, side, picture));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn keys() {
        let entry = |name: &str, kind, attrs| Entry {
            name: name.into(),
            path: PathBuf::from("dir").join(name),
            kind,
            attrs,
            ..Entry::parent(PathBuf::new())
        };
        let file = |name| key(&entry(name, Kind::File, 0), true);
        assert_eq!(file("A.SLDASM"), "*.sldasm|model");
        assert_eq!(file("a.zzz"), "*.zzz|file");
        assert_eq!(file("Makefile"), "|build");
        assert_eq!(file("sub/x.rs"), "*.rs|code");
        let path = PathBuf::from("dir").join("a.lnk").display().to_string();
        assert_eq!(file("a.lnk"), format!("{path}|shortcut"));
        // There is no such file outside of the archive.
        assert_eq!(key(&entry("a.lnk", Kind::File, 0), false), "*.lnk|shortcut");
        assert_eq!(key(&entry("a", Kind::Dir, 0), true), "/|folder");
        assert_eq!(key(&entry("a", Kind::LinkDir, 0), true), ">/|folder-link");
        assert_eq!(key(&entry("a.txt", Kind::LinkFile, 0), true), ">*.txt|text");
        assert_eq!(key(&entry("a", Kind::LinkBroken, 0), true), "|broken");
        assert_eq!(key(&Entry::parent(PathBuf::new()), true), "|up");
        if cfg!(windows) {
            assert!(key(&entry("a", Kind::Dir, 1), true).ends_with("a|folder"));
            assert_eq!(key(&entry("a", Kind::Dir, 1), false), "/|folder");
        }
    }

    #[test]
    fn library_or_blank_page() {
        let icons = Icons::default();
        for (name, _) in commander_icons::PICTURES {
            let icon = icons.get(&format!("|{name}"), 1.0);
            assert_eq!((icon.image.size().width, icon.side), (32, 18.0), "{name}");
        }
    }
}
