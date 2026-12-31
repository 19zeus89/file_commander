//! Pictures of files: the icon of the system, otherwise one from the program's
//! own library, otherwise the blank page.

use crate::app::App;
use commander_core::detect::{self, Look};
use commander_core::{Entry, Kind};
use commander_ui::{FileIcon, Panels};
use slint::{ComponentHandle, Image, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// The pictures of the library have a margin, so they get more room.
const MARGIN: f32 = 1.125;
/// Files with icons of their own are not remembered forever.
const LIMIT: usize = 4000;
/// The same for what was found in files; that is only a line of text.
const FOUND: usize = 50_000;
/// Files that wait to be looked into. The older ones are not on the screen any
/// more when there are so many.
const WAITING: usize = 300;

/// Names the picture of an entry: what to ask the system for, "|" and the name
/// in the library. The first part is empty, "/" for any folder, "*.ext" for any
/// file of a type or a path; ">" in front of it stands for a link.
/// If the file has to be looked into, all this stands in the last line, and the
/// time, the size and the path are in the lines before.
pub fn key(e: &Entry, on_disk: bool) -> String {
    let key = key_by_name(e, on_disk);
    if !on_disk || e.kind != Kind::File || e.size == 0 || !can_look(e) {
        return key;
    }
    let time = e.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_millis());
    format!("\n{time}.{}\n{}\n{key}", e.size, e.path.display())
}

/// Not if the file would have to be downloaded first.
fn can_look(e: &Entry) -> bool {
    const AWAY: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
    let own = OWN.contains(&e.ext().to_lowercase().as_str());
    !own && !(cfg!(windows) && e.attrs & AWAY != 0) && !commander_core::fs::is_remote(&e.path)
}

/// These have a picture inside or lead to something that has it.
const OWN: [&str; 9] = ["exe", "scr", "ico", "cur", "ani", "lnk", "url", "msc", "appref-ms"];

fn key_by_name(e: &Entry, on_disk: bool) -> String {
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
    match ext.as_str() {
        "" => format!("|{picture}"),
        x if on_disk && OWN.contains(&x) => format!("{link}{}|{picture}", e.path.display()),
        _ => format!("{link}*.{ext}|{picture}"),
    }
}

/// The key for what a file really is, `None` if its name is right.
fn better(name: &str, look: &Look) -> Option<String> {
    if let Some(f) = look.found.as_ref().filter(|f| f.sure) {
        return Some(match f.picture {
            Some(picture) => format!("|{picture}"),
            None => {
                let picture = commander_icons::find(&format!("a.{}", f.ext)).unwrap_or(commander_icons::DEFAULT);
                format!("*.{}|{picture}", f.ext)
            }
        });
    }
    let ext = name.rsplit_once('.')?.1.to_lowercase();
    // The system knows only one of the programs that use the same name.
    let key = match (ext.as_str(), look.is_text) {
        ("stp", _) => "*.step|model",
        ("ts", true) => "|code",
        ("ts", false) => "*.mts|video",
        ("obj", false) => "|binary",
        _ => return None,
    };
    Some(key.into())
}

/// Files to be looked into, the last one first.
type Queue = Arc<(Mutex<Vec<String>>, Condvar)>;

fn look_into(queue: Queue) {
    loop {
        let id = {
            let wait = queue.1.wait_while(queue.0.lock().unwrap(), |q| q.is_empty());
            wait.unwrap().pop().unwrap_or_default()
        };
        let path = Path::new(id.split_once('\n').map_or("", |i| i.1));
        // A slow network would hold up everything behind it.
        if commander_core::drives::is_network(path) {
            continue;
        }
        let Ok(look) = detect::look(path) else { continue };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(key) = better(&name, &look) {
            crate::app::post(move |app| {
                app.icons.found.borrow_mut().insert(id, Some(key));
                app.icons.show(app);
            });
        }
    }
}

#[derive(Default)]
pub struct Icons {
    /// Keys of files that are not what their names say, by the time, the size
    /// and the path. `None` if the name is right or while nobody has looked.
    found: RefCell<HashMap<String, Option<String>>>,
    queue: std::cell::OnceCell<Queue>,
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
    pub fn get(&self, key: &str, scale: f32, side: f32) -> FileIcon {
        if let Some((id, name)) = key.strip_prefix('\n').and_then(|k| k.rsplit_once('\n')) {
            let real = self.look(id);
            return self.get(real.as_deref().unwrap_or(name), scale, side);
        }
        let (system, picture) = key.rsplit_once('|').unwrap_or(("", key));
        if !system.is_empty() {
            if let Some(image) = self.system(system, (side * scale).round() as usize) {
                return FileIcon { image, side };
            }
        }
        FileIcon { image: self.own(picture), side: side * MARGIN }
    }

    fn look(&self, id: &str) -> Option<String> {
        let mut found = self.found.borrow_mut();
        if let Some(key) = found.get(id) {
            return key.clone();
        }
        if found.len() > FOUND {
            found.clear();
        }
        let queue = self.queue.get_or_init(|| {
            let queue = Queue::default();
            let other = queue.clone();
            std::thread::spawn(move || look_into(other));
            queue
        });
        let mut waiting = queue.0.lock().unwrap();
        if waiting.len() >= WAITING {
            // They will be asked for again when they are shown again.
            for old in waiting.drain(..WAITING / 2) {
                found.remove(&old);
            }
        }
        waiting.push(id.into());
        found.insert(id.into(), None);
        queue.1.notify_one();
        None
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
        let look = |name, size| {
            let time = Some(std::time::UNIX_EPOCH + Duration::from_millis(5));
            key(&Entry { size, modified: time, ..entry(name, Kind::File, 0) }, true)
        };
        let path = PathBuf::from("dir").join("a.stp").display().to_string();
        assert_eq!(look("a.stp", 7), format!("\n5.7\n{path}\n*.stp|model"));
        assert_eq!(look("a.stp", 0), "*.stp|model");
        assert!(!look("a.lnk", 7).starts_with('\n'));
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
    fn by_contents() {
        let better = |name: &str, head: &[u8]| {
            let is_text = !head.contains(&0);
            better(name, &Look { found: detect::detect(name, head, 1000), is_text })
        };
        let step = b"ISO-10303-21;\nHEADER;\n";
        let session = b"<session jtag_chain=\"USB-Blaster\">\n</session>\n";
        assert_eq!(better("a.stp", step).as_deref(), Some("*.step|model"));
        assert_eq!(better("a.stp", session).as_deref(), Some("|circuit"));
        assert_eq!(better("a.step", step), None);
        assert_eq!(better("claude.json.backup", b"{\"a\": 1}").as_deref(), Some("*.json|data"));
        assert_eq!(better("a.ts", b"let a = 1;\n").as_deref(), Some("|code"));
        assert_eq!(better("a.txt", b"Only words\n"), None);
        // Another program may know what it is.
        assert_eq!(better("a.sldx", b"%PDF-1.4\n"), None);
        for kind in detect::kinds() {
            // Only this container says nothing about what is inside.
            assert!(kind == "ole" || commander_icons::find(&format!("a.{kind}")).is_some(), "no picture for {kind}");
        }
    }

    #[test]
    fn library_or_blank_page() {
        let icons = Icons::default();
        for (name, _) in commander_icons::PICTURES {
            let icon = icons.get(&format!("|{name}"), 1.0, 16.0);
            assert_eq!((icon.image.size().width, icon.side), (32, 18.0), "{name}");
        }
    }
}
