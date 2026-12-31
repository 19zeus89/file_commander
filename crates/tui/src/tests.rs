//! The whole program driven by keys, drawn into memory instead of a console.

use crate::app::App;
use crate::draw::Canvas;
use commander_core::config::ViewMode;
use commander_ssh::testing::{Options, TestServer};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{buffer::Buffer, layout::Rect};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

struct Run {
    app: App,
    dir: tempfile::TempDir,
}

fn code(name: &str) -> KeyCode {
    match name {
        "Enter" => KeyCode::Enter,
        "Esc" => KeyCode::Esc,
        "Tab" => KeyCode::Tab,
        "Ins" => KeyCode::Insert,
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Left" => KeyCode::Left,
        "Right" => KeyCode::Right,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "PgDn" => KeyCode::PageDown,
        "PgUp" => KeyCode::PageUp,
        "Space" => KeyCode::Char(' '),
        "Backspace" => KeyCode::Backspace,
        n if n.chars().count() > 1 => KeyCode::F(n[1..].parse().expect("a function key")),
        n => KeyCode::Char(n.chars().next().unwrap()),
    }
}

impl Run {
    fn new() -> Run {
        static SETUP: Once = Once::new();
        SETUP.call_once(|| {
            // The settings of the user must not be touched.
            let dir = tempfile::tempdir().unwrap().keep();
            let far = dir.join("far");
            std::fs::create_dir_all(far.join("folder")).unwrap();
            std::fs::write(far.join("remote.txt"), "from far away").unwrap();
            // Another computer, and a home without known ones.
            let server = Box::leak(Box::new(TestServer::start(Options::new(&far))));
            // Only the pictures can be in another language.
            let language = std::env::var("COMMANDER_TEST_LANGUAGE").unwrap_or("en".into());
            let config = format!(
                r#"{{"settings":{{"language":"{language}"}},"servers":[{{"name":"nas","host":"127.0.0.1","port":{},"user":"tester"}}]}}"#,
                server.port
            );
            std::fs::write(dir.join("config.json"), config).unwrap();
            std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &far);
            std::env::set_var("COMMANDER_CONFIG_DIR", dir);
        });
        let dir = tempfile::tempdir().unwrap();
        let (l, r) = (dir.path().join("left"), dir.path().join("right"));
        std::fs::create_dir_all(l.join("sub")).unwrap();
        std::fs::create_dir_all(&r).unwrap();
        for (name, text) in [("a.txt", "alpha"), ("b.txt", "beta\n\tline two\n"), ("c.md", "#")] {
            std::fs::write(l.join(name), text).unwrap();
        }
        std::fs::write(l.join("sub/deep.txt"), "deep").unwrap();
        let mut run = Run { app: App::new(vec![l, r]), dir };
        run.wait_for("b.txt");
        run
    }

    fn left(&self) -> PathBuf {
        self.dir.path().join("left")
    }

    fn right(&self) -> PathBuf {
        self.dir.path().join("right")
    }

    fn screen(&mut self) -> String {
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 30));
        self.app.paint(&mut Canvas { buf: &mut buf });
        let row = |y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>();
        (0..30).map(row).collect::<Vec<_>>().join("\n")
    }

    fn wait(&mut self, what: &str, done: impl Fn(&mut Run) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            self.app.tick();
            if done(self) {
                return;
            }
            let screen = if Instant::now() > end { self.screen() } else { String::new() };
            assert!(screen.is_empty(), "no {what} on the screen:\n{screen}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for(&mut self, text: &str) {
        self.wait(text, |r| r.screen().contains(text));
    }

    fn wait_file(&mut self, path: &Path) {
        self.wait(&path.display().to_string(), |r| path.exists() && r.app.ops.is_empty());
    }

    fn keys(&mut self, names: &str) {
        for name in names.split(' ') {
            let mut m = KeyModifiers::NONE;
            let mut rest = name;
            for (prefix, flag) in [
                ("Ctrl+", KeyModifiers::CONTROL),
                ("Alt+", KeyModifiers::ALT),
                ("Shift+", KeyModifiers::SHIFT),
            ] {
                if let Some(r) = rest.strip_prefix(prefix) {
                    (rest, m) = (r, m | flag);
                }
            }
            self.app.event(Event::Key(KeyEvent::new(code(rest), m)));
            self.app.tick();
        }
    }

    fn text(&mut self, text: &str) {
        for c in text.chars() {
            self.app.event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
    }

    fn cursor_on(&mut self, name: &str) {
        let side = self.app.active;
        assert!(self.app.panels[side].tab_mut().focus(name), "{name}");
    }

    fn click(&mut self, x: u16, y: u16, button: MouseButton) {
        let kind = MouseEventKind::Down(button);
        let e = MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE };
        self.app.event(Event::Mouse(e));
        self.app.tick();
    }
}

#[test]
fn copying_and_a_conflict() {
    let mut r = Run::new();
    r.cursor_on("a.txt");
    r.keys("Ins Ins F5");
    r.wait_for("Items: 2");
    r.keys("Enter");
    let b = r.right().join("b.txt");
    r.wait_file(&b);
    assert!(r.right().join("a.txt").exists());
    // The copied files are not marked any more.
    assert!(!r.app.tab(0).has_selection());

    std::fs::write(&b, "other").unwrap();
    r.cursor_on("b.txt");
    r.keys("F5 Enter");
    r.wait_for("The file already exists");
    // Skip.
    r.keys("Tab Right Enter");
    r.wait("end of the copying", |r| r.app.ops.is_empty());
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "other");
}

/// Only some of the files are copied, and the history takes them back.
#[test]
fn masks_and_the_history() {
    let mut r = Run::new();
    r.cursor_on("a.txt");
    r.keys("Ins Ins Ins F5 Tab Tab Tab Enter");
    r.wait_for("Only these files");
    r.text("*.txt");
    r.keys("Enter");
    r.wait_for("Left out: 1");
    r.keys("Enter");
    let b = r.right().join("b.txt");
    r.wait_file(&b);
    assert!(r.right().join("a.txt").exists() && !r.right().join("c.md").exists());

    // Other tests write into the same history, but not at the top of it by name.
    let right = r.right();
    let at = || commander_core::journal::list().iter().position(|o| o.to == right);
    r.wait("the history", |_| at().is_some());
    r.app.command("History");
    r.wait_for("History of operations");
    for _ in 0..at().unwrap() {
        r.keys("Down");
    }
    r.keys("Tab Tab Tab Enter");
    r.wait_for("Copies that");
    r.keys("Enter");
    r.wait("the way back", |r| !b.exists() && r.app.ops.is_empty());
    assert!(!r.right().join("a.txt").exists() && r.left().join("a.txt").exists());
}

#[test]
fn several_folders() {
    let mut r = Run::new();
    r.keys("F7");
    r.text("one|two/three");
    r.keys("Tab Space Enter");
    r.wait("new folders", |r| r.app.current().is_some_and(|e| e.name == "one"));
    assert!(r.left().join("two/three").is_dir());
}

#[test]
fn folders_renaming_and_moving() {
    let mut r = Run::new();
    r.keys("F7");
    r.text("new/inner");
    r.keys("Enter");
    r.wait("new folder", |r| r.app.current().is_some_and(|e| e.name == "new"));
    assert!(r.left().join("new/inner").is_dir());

    r.cursor_on("c.md");
    r.keys("Shift+F6");
    r.text("d.md");
    r.keys("Enter");
    r.wait("d.md", |r| r.app.current().is_some_and(|e| e.name == "d.md"));

    r.keys("F6 Enter");
    let there = r.right().join("d.md");
    r.wait_file(&there);
    assert!(!r.left().join("d.md").exists());
}

#[test]
fn walking_and_archives() {
    let mut r = Run::new();
    r.cursor_on("sub");
    r.keys("Enter");
    r.wait_for("deep.txt");
    r.keys("Backspace");
    r.wait("sub", |r| r.app.current().is_some_and(|e| e.name == "sub"));

    r.keys("Alt+F5");
    r.wait_for("Pack files");
    r.keys("Enter");
    let zip = r.right().join("sub.zip");
    r.wait_file(&zip);
    r.keys("Tab");
    r.wait("sub.zip", |r| r.app.panels[1].tab_mut().focus("sub.zip"));
    r.keys("Enter");
    r.wait("inside", |r| {
        r.app.tab(1).location.is_archive() && r.app.panels[1].tab_mut().focus("sub")
    });
    r.keys("Enter");
    r.wait("deep.txt", |r| r.app.panels[1].tab_mut().focus("deep.txt"));
    r.keys("F3");
    r.wait("viewer", |r| r.app.pages.len() == 1 && r.screen().contains("deep"));
}

/// F7, Shift+F6, F4 and F6 work in a zip archive as in a folder.
#[test]
fn changes_in_an_archive() {
    use commander_core::archive;
    let mut r = Run::new();
    r.cursor_on("a.txt");
    r.keys("Ins Ins Alt+F5");
    r.wait_for("In the archive: a.txt, b.txt");
    r.keys("Enter");
    let zip = r.right().join("left.zip");
    r.wait_file(&zip);
    let inside = |path: &Path| -> Vec<String> {
        archive::index(path).map(|i| i.items.iter().map(|i| i.path.clone()).collect()).unwrap_or_default()
    };
    r.keys("Tab");
    r.wait("left.zip", |r| r.app.panels[1].tab_mut().focus("left.zip"));
    r.keys("Enter");
    r.wait("inside", |r| r.app.tab(1).location.is_archive() && r.app.panels[1].tab_mut().focus("a.txt"));

    r.keys("Shift+F6");
    r.text("z.txt");
    r.keys("Enter");
    r.wait("the new name", |r| r.app.current().is_some_and(|e| e.name == "z.txt"));
    r.keys("F7");
    r.text("new/deep");
    r.keys("Enter");
    r.wait("the new folder", |r| r.app.current().is_some_and(|e| e.name == "new"));
    let mut names = inside(&zip);
    names.sort();
    assert_eq!(names, ["b.txt", "new/deep", "z.txt"]);

    r.cursor_on("z.txt");
    r.keys("F4");
    r.wait("the editor", |r| r.app.pages.len() == 1);
    r.text("new ");
    r.keys("F2 Esc");
    let done = |path: &Path| archive::sum(path, "z.txt").ok().flatten().map(|s| s.0);
    r.wait("the changed file", |r| r.app.ops.is_empty() && done(&zip) == Some(9));

    // Out of the archive, and there it is gone.
    r.wait("the list", |r| r.app.panels[1].tab_mut().focus("z.txt"));
    r.keys("F6");
    r.wait_for("safely on the disk");
    r.keys("Enter");
    let out = r.left().join("z.txt");
    r.wait_file(&out);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "new alpha");
    assert!(!inside(&zip).contains(&"z.txt".into()));
}

/// An archive in an archive is opened like a folder, and nothing can be changed there.
#[test]
fn an_archive_in_an_archive() {
    let mut r = Run::new();
    r.cursor_on("sub");
    r.keys("Alt+F5 Enter");
    let zip = r.right().join("sub.zip");
    r.wait_file(&zip);
    r.keys("Tab");
    r.wait("sub.zip", |r| r.app.panels[1].tab_mut().focus("sub.zip"));
    r.keys("Alt+F5");
    r.wait_for("Pack files");
    let outer = r.left().join("outer.zip");
    r.text(&outer.display().to_string());
    r.keys("Enter");
    r.wait_file(&outer);
    r.keys("Tab");
    r.wait("outer.zip", |r| r.app.panels[0].tab_mut().focus("outer.zip"));
    r.keys("Enter");
    r.wait("inside", |r| r.app.tab(0).location.is_archive() && r.app.panels[0].tab_mut().focus("sub.zip"));
    r.keys("Enter");
    r.wait("the inner one", |r| r.app.panels[0].tab_mut().focus("sub"));
    r.keys("F7");
    r.wait_for("Only zip archives can be changed");
    r.keys("Esc Enter");
    r.wait("deep.txt", |r| r.app.panels[0].tab_mut().focus("deep.txt"));
    r.keys("F3");
    r.wait("viewer", |r| r.app.pages.len() == 1 && r.screen().contains("deep"));
}

/// Two archives at once.
#[test]
fn an_archive_for_each_item() {
    let mut r = Run::new();
    r.cursor_on("a.txt");
    r.keys("Ins Ins Alt+F5");
    r.wait_for("Each item to its own archive");
    r.keys("Tab Tab Tab Tab Tab Tab Space");
    r.wait_for("Will be created: a.zip, b.zip");
    r.keys("Enter");
    let b = r.right().join("b.zip");
    r.wait_file(&b);
    assert!(r.right().join("a.zip").exists() && !r.right().join("left.zip").exists());
}

#[test]
fn name_of_an_archive_follows_its_format() {
    let mut r = Run::new();
    r.cursor_on("sub");
    r.keys("Alt+F5");
    let there = |name: &str| format!("right{}{name}", std::path::MAIN_SEPARATOR);
    r.wait_for(&there("sub.zip"));
    r.keys("Tab Right");
    let screen = r.screen();
    assert!(screen.matches("sub.7z").count() == 2 && !screen.contains("sub.zip"), "{screen}");
    // The typed ending changes the format.
    r.keys("Shift+Tab End Backspace Backspace");
    r.text("tar.gz");
    let screen = r.screen();
    assert!(screen.matches("sub.tar.gz").count() == 2 && screen.matches("tar.gz").count() == 3, "{screen}");
    // It cannot have a password; what has been typed comes back.
    r.keys("Tab Tab Tab");
    r.text("secret");
    r.keys("Enter");
    r.wait_for("Only zip and 7z archives can have a password");
    r.keys("Enter");
    r.wait_for("sub.tar.gz");
    r.keys("Tab Left Left");
    assert!(r.screen().contains("sub.7z"));
    r.keys("Enter");
    let file = r.right().join("sub.7z");
    r.wait_file(&file);
}

#[test]
fn a_wrong_password_is_told() {
    let mut r = Run::new();
    r.cursor_on("sub");
    r.keys("Alt+F5");
    r.wait_for("Pack files");
    r.keys("Tab Tab Tab");
    r.text("right");
    r.keys("Enter");
    let zip = r.right().join("sub.zip");
    r.wait_file(&zip);
    std::fs::remove_dir_all(r.left().join("sub")).unwrap();
    r.keys("Tab");
    r.wait("sub.zip", |r| r.app.panels[1].tab_mut().focus("sub.zip"));
    for again in [false, true] {
        r.keys("Alt+F9 Enter");
        if again {
            // The folder is there since the first time.
            r.wait_for("The contents can be merged");
            r.keys("Enter");
        }
        r.wait_for("Password required");
        assert!(!r.screen().contains("It was wrong"));
        r.text("other");
        r.keys("Enter");
        r.wait_for("It was wrong");
        r.keys("Esc");
        r.wait("the end", |r| r.app.ops.is_empty());
    }
    r.keys("Alt+F9 Enter");
    r.wait_for("The contents can be merged");
    r.keys("Enter");
    r.wait_for("Password required");
    r.text("right");
    r.keys("Enter");
    let file = r.left().join("sub/deep.txt");
    r.wait_file(&file);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "deep");
}

#[test]
fn files_one_after_another() {
    let mut r = Run::new();
    r.cursor_on("b.txt");
    let place = |r: &mut Run| {
        let bar = r.screen().lines().next().unwrap().trim().to_string();
        bar.split(']').next().unwrap().trim_start_matches('[').to_string()
    };
    r.keys("F3");
    r.wait_for("line two");
    let first = place(&mut r);
    let (at, count) = first.split_once('/').unwrap();
    let (at, count): (usize, usize) = (at.parse().unwrap(), count.parse().unwrap());
    assert!(count > 1);
    // To the last one, and not any further.
    for _ in at..count {
        r.keys("Ctrl+f");
    }
    assert_eq!(place(&mut r), format!("{count}/{count}"));
    r.keys("Ctrl+f");
    r.wait_for("This is the last file");
    for _ in at..count {
        r.keys("Ctrl+b");
    }
    r.wait_for("line two");
    // One that is not there any more is only told about.
    std::fs::remove_file(r.left().join("b.txt")).unwrap();
    let away = if at > 1 { ("Ctrl+b", "Ctrl+f") } else { ("Ctrl+f", "Ctrl+b") };
    r.keys(away.0);
    r.keys(away.1);
    assert_eq!(place(&mut r), first);
    assert!(r.screen().lines().next().unwrap().contains("b.txt: "));
    r.keys("Esc");
    assert!(r.app.pages.is_empty());
}

#[test]
fn letters_that_the_encoding_does_not_have() {
    let mut r = Run::new();
    let file = r.left().join("b.txt");
    // "Привет, как дела?" in the encoding 1251.
    let old = b"\xcf\xf0\xe8\xe2\xe5\xf2, \xea\xe0\xea \xe4\xe5\xeb\xe0?\r\n";
    std::fs::write(&file, old).unwrap();
    r.cursor_on("b.txt");
    r.keys("F4");
    r.wait_for("windows-1251");
    r.keys("F2");
    r.wait_for("Saved");
    assert_eq!(std::fs::read(&file).unwrap(), old);
    r.text("→");
    r.keys("F2");
    r.wait_for("These characters do not exist");
    r.keys("Esc");
    assert_eq!(std::fs::read(&file).unwrap(), old);
    r.keys("F2 Enter");
    r.wait_for("Saved");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "→Привет, как дела?\r\n");
    r.keys("F10");
    assert!(r.app.pages.is_empty());
}

#[test]
fn viewer_and_editor() {
    let mut r = Run::new();
    r.cursor_on("b.txt");
    r.keys("F3");
    r.wait_for("        line two");
    r.keys("F4");
    assert!(r.screen().contains("62 65 74 61"));
    r.keys("Esc F4");
    r.text("X");
    r.keys("F2 F10");
    assert!(r.app.pages.is_empty());
    let text = std::fs::read_to_string(r.left().join("b.txt")).unwrap();
    let text = &*text;
    assert_eq!(text, "Xbeta\n\tline two\n");

    // Another program writes to the file while it is edited.
    let file = r.left().join("b.txt");
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();
    r.keys("F4");
    r.text("Y");
    std::fs::write(&file, "theirs\n\tline two\n").unwrap();
    r.keys("F2");
    r.wait_for("two versions");
    r.keys("Esc");
    assert_eq!(read(&file), "theirs\n\tline two\n");
    r.keys("F2 Enter");
    r.wait_for("+YXbeta");
    assert!(r.screen().contains("-theirs"));
    r.keys("Esc F2 Right Enter");
    r.wait_for("Saved as: b (2).txt");
    assert_eq!((read(&file), read(&r.left().join("b (2).txt"))), ("theirs\n\tline two\n".into(), "YXbeta\n\tline two\n".into()));
    r.keys("F10");
    assert!(r.app.pages.is_empty());
    std::fs::remove_file(r.left().join("b (2).txt")).unwrap();
    // Read again, and what was typed comes back; then it goes over the other one.
    r.cursor_on("b.txt");
    r.keys("F4");
    r.text("Z");
    std::fs::write(&file, "third\n").unwrap();
    r.keys("F2 Right Right Enter");
    r.wait_for("Read again, Ctrl+Z");
    assert!(r.screen().contains("third") && !r.screen().contains("Ztheirs"));
    r.keys("Ctrl+z");
    r.wait_for("Ztheirs");
    std::fs::write(&file, "fourth\n").unwrap();
    // On the way out, too.
    r.keys("Esc");
    r.wait_for("unsaved changes");
    r.keys("Enter");
    r.wait_for("two versions");
    r.keys("Right Right Right Enter");
    assert!(r.app.pages.is_empty());
    assert_eq!(read(&file), "Ztheirs\n\tline two\n");
    // The file is gone.
    r.keys("F4");
    r.text("W");
    std::fs::remove_file(&file).unwrap();
    r.keys("F2");
    r.wait_for("deleted the file");
    r.keys("Esc");
    assert!(!file.exists());
    r.keys("F2 Enter F10");
    assert!(r.app.pages.is_empty());
    assert_eq!(read(&file), "WZtheirs\n\tline two\n");
    std::fs::write(&file, text).unwrap();

    // Leaving with changes asks; "Discard" keeps the file.
    r.keys("F4");
    r.text("Y");
    r.keys("Esc");
    r.wait_for("unsaved changes");
    r.keys("Right Enter");
    assert!(r.app.pages.is_empty());
    assert_eq!(std::fs::read_to_string(r.left().join("b.txt")).unwrap(), text);
}

#[test]
fn search_for_files() {
    let mut r = Run::new();
    r.keys("Alt+F7 Tab");
    r.text("*.txt");
    r.keys("Tab");
    r.text("deep");
    r.keys("Enter");
    r.wait_for("Found: 1");
    r.keys("Enter");
    r.wait("deep.txt", |r| r.app.current().is_some_and(|e| e.name == "deep.txt"));
}

#[test]
fn search_with_more_conditions() {
    let mut r = Run::new();
    // Bad conditions are told and can be corrected.
    r.keys("Alt+F7");
    r.wait_for("Whole words");
    r.keys("Tab Tab Tab Tab Tab Tab Tab Tab Tab Tab Tab Tab Tab Enter");
    r.wait_for("by contents");
    r.text("soon");
    r.keys("Enter");
    r.wait_for("Not a date");
    r.keys("Enter");
    r.wait_for("Whole words");
    r.keys("Esc");
    assert!(r.app.pages.is_empty());

    std::fs::write(r.left().join("same1.bin"), b"twins").unwrap();
    std::fs::write(r.left().join("same2.bin"), b"twins").unwrap();
    let q = commander_core::search::Query {
        folder: r.left().to_string_lossy().into_owned(),
        duplicates: true,
        same_name: false,
        same_content: true,
        ..Default::default()
    };
    crate::find::Find::start(&mut r.app, q);
    r.wait_for("Found: 2");
    let screen = r.screen();
    assert!(screen.contains("1  ") && screen.contains("same2.bin"), "{screen}");
}

#[test]
fn menu_mouse_and_command_line() {
    let mut r = Run::new();
    r.screen();
    r.keys("F9 Right");
    assert!(r.screen().contains("Properties"));
    r.keys("Esc");
    // The second row of the left panel is "sub", the third is a.txt.
    let y = r.app.layout.lists[0].y;
    r.click(5, y + 2, MouseButton::Left);
    assert_eq!(r.app.current().unwrap().name, "a.txt");
    r.click(5, y + 2, MouseButton::Right);
    assert!(r.app.tab(0).has_selection());
    r.click(60, y, MouseButton::Left);
    assert_eq!(r.app.active, 1);

    r.text("cd ../left/sub");
    r.keys("Enter");
    r.wait("sub", |r| r.app.tab(1).location.work_dir().ends_with("sub"));
    r.keys("Ctrl+Up");
    assert_eq!(r.app.command.string(), "cd ../left/sub");
}

#[test]
fn left_and_right_go_to_the_ends_of_a_table() {
    let mut r = Run::new();
    r.screen();
    assert!(r.app.panels[0].view == ViewMode::Columns);
    r.cursor_on("a.txt");
    r.keys("Right");
    assert_eq!(r.app.current().unwrap().name, "c.md");
    r.keys("Left");
    assert_eq!(r.app.tab(0).cursor, 0);
    // A text in the command line is edited as before.
    r.text("ac");
    r.keys("Left");
    r.text("b");
    assert_eq!((r.app.command.string().as_str(), r.app.tab(0).cursor), ("abc", 0));
}

#[test]
fn hidden_files_come_and_go() {
    let mut r = Run::new();
    std::fs::write(r.left().join(".dot"), "").unwrap();
    std::fs::write(r.left().join("new.txt"), "").unwrap();
    r.keys("Ctrl+R");
    r.wait_for("new.txt");
    assert!(!r.screen().contains(".dot") && r.screen().contains("not shown: 1"));
    r.keys("Ctrl+H");
    assert!(r.screen().contains(".dot") && !r.screen().contains("not shown"));
    r.keys("Ctrl+H");
    assert!(!r.screen().contains(".dot"));
}

#[test]
fn tabs_come_and_go_one_by_one() {
    let mut r = Run::new();
    assert!(!r.screen().contains("1:left"));
    r.keys("Ctrl+T");
    let s = r.screen();
    assert!(s.contains("1:left") && !s.contains("2:left"));
    r.keys("Ctrl+T");
    assert!(r.screen().contains("2:left"));
    r.keys("Ctrl+W");
    let s = r.screen();
    assert!(s.contains("1:left") && !s.contains("2:left"));
    r.keys("Ctrl+W");
    assert!(!r.screen().contains("1:left"));
}

#[test]
fn a_letter_opens_a_drive_on_any_layout() {
    use commander_core::drives::{Drive, DriveKind};
    for key in ["d", "D", "в", "В"] {
        let mut r = Run::new();
        let drive = |label: &str, path: PathBuf| Drive {
            path,
            label: label.into(),
            volume: "Soft".into(),
            total: 0,
            free: 0,
            kind: DriveKind::Fixed,
        };
        // Whatever the computer has is replaced as soon as it is known.
        r.wait("drives", |r| !r.app.drives.is_empty());
        r.app.drives = vec![drive("C:", r.right()), drive("D:", r.left().join("sub"))];
        r.keys("Alt+F1 х");
        assert_eq!(r.app.dialogs.len(), 1, "no such drive");
        r.keys(key);
        r.wait("deep.txt", |r| r.app.tab(0).location.work_dir().ends_with("sub"));
        assert!(r.app.dialogs.is_empty());
    }
}

#[test]
fn every_command_can_be_drawn() {
    // Nothing here may start a program or leave the test folder.
    let skip = ["Quit", "Screen", "Home", "Root"];
    for c in crate::menu::COMMANDS.iter().filter(|c| !skip.contains(&c.name)) {
        let mut r = Run::new();
        r.cursor_on("a.txt");
        r.app.command(c.name);
        for _ in 0..3 {
            r.app.tick();
            r.screen();
        }
        // And in windows of any size.
        for (w, h) in [(1, 1), (10, 3), (30, 8), (40, 12), (250, 70)] {
            let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
            r.app.paint(&mut Canvas { buf: &mut buf });
        }
        r.keys("Esc");
    }
}

/// `cargo test -p commander-tui -- --ignored --nocapture pictures`, in another
/// language with `COMMANDER_TEST_LANGUAGE=de` and the like.
#[test]
#[ignore]
fn pictures() {
    let mut r = Run::new();
    println!("{}", r.screen());
    for keys in ["F1", "F2", "F9", "F5", "F8", "Alt+F7", "Alt+F5", "Alt+Enter", "Ctrl+Q"] {
        r.cursor_on("b.txt");
        r.keys(keys);
        println!("{keys}\n{}", r.screen());
        r.keys("Esc");
    }
}

#[test]
fn a_drive_of_another_computer() {
    let mut run = Run::new();
    run.wait("drives", |r| !r.app.drives.is_empty());
    run.keys("Alt+F1");
    run.wait_for("tester@127.0.0.1");
    // Windows has the network after it.
    run.keys(if cfg!(windows) { "End Up Enter" } else { "End Enter" });
    run.wait_for("Connect to a new computer?");
    run.keys("Enter");
    run.wait_for("Password required");
    run.text("wrong");
    run.keys("Enter");
    run.wait_for("It was wrong");
    run.text("only for tests");
    run.keys("Enter");
    run.wait_for("remote.txt");
    run.cursor_on("remote.txt");
    run.keys("F5 Enter");
    let copy = run.right().join("remote.txt");
    run.wait_file(&copy);
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "from far away");
    run.keys("F3");
    run.wait_for("from far away");
    run.keys("Esc");
    run.cursor_on("folder");
    run.keys("Enter");
    run.wait_for("ssh://nas/folder");
}
