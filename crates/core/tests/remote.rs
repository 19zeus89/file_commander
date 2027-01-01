//! The operations with files of another computer: a server in this process gives
//! a temporary directory over a real SSH connection.

use commander_core::archive::{self, PackOptions};
use commander_core::checksum::Algo;
use commander_core::compare;
use commander_core::sync;
use commander_core::ops::*;
use commander_core::search::{Found, Query, Search};
use commander_core::vfs::{self, Location};
use commander_core::{fs, fsutil, rename};
use commander_ssh::testing::{Hold, Options, Stage, TestServer};
use commander_ssh::{Given, Server};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

/// Every test has a computer of its own: the list is common for the process.
struct Far {
    name: &'static str,
    server: Option<TestServer>,
    options: Options,
    dir: tempfile::TempDir,
    here: tempfile::TempDir,
}

impl Far {
    fn new(name: &'static str) -> Far {
        static LIST: std::sync::Mutex<Vec<Server>> = std::sync::Mutex::new(Vec::new());
        static HOME: std::sync::Once = std::sync::Once::new();
        HOME.call_once(|| {
            // The known hosts of the user stay as they are.
            let home = tempfile::tempdir().unwrap().keep();
            std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, home);
        });
        let dir = tempfile::tempdir().unwrap();
        let options = Options::new(dir.path());
        let server = TestServer::start(options.clone());
        let mut list = LIST.lock().unwrap();
        list.push(Server {
            name: name.into(),
            host: "127.0.0.1".into(),
            port: server.port,
            user: "tester".into(),
            ..Default::default()
        });
        commander_ssh::set_servers(&list);
        let given = Given { secret: Some("only for tests".into()), trust: Some(server.fingerprint.clone()) };
        commander_ssh::connect(name, &given).unwrap();
        drop(list);
        Far { name, server: Some(server), options, dir, here: tempfile::tempdir().unwrap() }
    }

    /// The server goes down and comes again with these options.
    fn stop(&mut self) -> u16 {
        let server = self.server.take().unwrap();
        let port = server.port;
        server.stop();
        port
    }

    fn start(&mut self, port: u16, change: impl Fn(&mut Options)) {
        let mut options = Options { port, ..self.options.clone() };
        change(&mut options);
        self.server = Some(TestServer::start(options));
    }

    /// Of the other computer.
    fn far(&self, rel: &str) -> PathBuf {
        fs::typed(&format!("ssh://{}/{rel}", self.name)).unwrap()
    }

    fn here(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.here.path().to_path_buf(), |p, s| p.join(s))
    }

    /// What the server really has.
    fn there(&self, rel: &str) -> String {
        std::fs::read_to_string(rel.split('/').fold(self.dir.path().to_path_buf(), |p, s| p.join(s)))
            .unwrap_or_else(|e| format!("<{:?}>", e.kind()))
    }
}

fn put(path: PathBuf, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

fn get(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| format!("<{:?}>", e.kind()))
}

fn copy(source: PathBuf, dest: PathBuf, moving: bool) -> Job {
    Job::Copy { sources: vec![source], dest, rename: None, exists: Exists::Overwrite, moving, options: Default::default() }
}

fn run(job: Job) -> Progress {
    let p = Op::spawn(job).wait();
    assert!(p.errors.is_empty() && !p.cancelled, "{p:?}");
    p
}

#[test]
fn copies_and_moves_both_ways() {
    let t = Far::new("copy");
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    put(t.here("tree/one.txt"), "one");
    put(t.here("tree/sub/two.txt"), &"two ".repeat(200_000));
    put(t.here("tree/empty"), "");
    fs::set_modified(&t.here("tree/one.txt"), time).unwrap();

    let p = run(copy(t.here("tree"), t.far("in"), false));
    assert_eq!((p.files_done, p.files_total), (3, 3));
    assert_eq!(t.there("in/tree/one.txt"), "one");
    assert_eq!(t.there("in/tree/sub/two.txt").len(), 800_000);
    assert_eq!(t.there("in/tree/empty"), "");
    assert_eq!(fs::metadata(t.far("in/tree/one.txt")).unwrap().modified().unwrap(), time);

    // Back, over an existing file.
    put(t.here("back/tree/one.txt"), "a longer old text");
    run(copy(t.far("in/tree"), t.here("back"), false));
    assert_eq!(get(&t.here("back/tree/one.txt")), "one");
    assert_eq!(get(&t.here("back/tree/sub/two.txt")).len(), 800_000);
    assert_eq!(fs::metadata(t.here("back/tree/one.txt")).unwrap().modified().unwrap(), time);

    // Inside the other computer: only the name changes.
    run(copy(t.far("in/tree"), t.far("moved"), true));
    assert_eq!((t.there("in/tree/one.txt"), t.there("moved/tree/one.txt")), ("<NotFound>".into(), "one".into()));
    run(copy(t.far("moved/tree"), t.far("twice"), false));
    assert_eq!((t.there("twice/tree/one.txt"), t.there("moved/tree/one.txt")), ("one".into(), "one".into()));

    // Over a file that is there.
    put(t.here("new/one.txt"), "a newer text");
    run(copy(t.here("new/one.txt"), t.far("twice/tree"), false));
    assert_eq!(t.there("twice/tree/one.txt"), "a newer text");
    let all: Vec<_> = fs::read_dir(t.far("twice/tree")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(all.len(), 3, "{all:?}");
    fsutil::save(&t.far("twice/tree/one.txt"), b"edited").unwrap();
    assert_eq!(t.there("twice/tree/one.txt"), "edited");

    // Away from there.
    run(copy(t.far("moved/tree"), t.here("taken"), true));
    assert_eq!(get(&t.here("taken/tree/sub/two.txt")).len(), 800_000);
    assert!(!fs::exists(t.far("moved/tree")) && fs::exists(t.far("moved")));
    run(copy(t.here("taken/tree"), t.far("moved"), true));
    assert!(!fs::exists(t.here("taken/tree")));
    assert_eq!(t.there("moved/tree/one.txt"), "one");

    // Into itself, onto itself.
    let p = Op::spawn(copy(t.far("moved"), t.far("moved/tree"), false)).wait();
    assert!(!p.errors.is_empty());
    let one = t.far("moved/tree/one.txt");
    let _ = Op::spawn(copy(one.clone(), t.far("moved/tree"), false)).wait();
    assert_eq!(get(&one), "one");
}

/// The other computer does not tell about other contents under the old date.
#[test]
fn a_secret_change_is_asked_about() {
    let t = Far::new("secret");
    let new = put(t.here("a"), "NEW1");
    let old = put(t.dir.path().join("a"), "OLD1");
    let job = |exists| Job::Copy { sources: vec![new.clone()], dest: t.far(""), rename: None, exists, moving: false, options: Default::default() };
    for changes in [true, false] {
        let op = Op::spawn(job(Exists::Ask));
        let mut asked = 0;
        while !op.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
            if op.snapshot().question.is_none() {
                continue;
            }
            asked += 1;
            std::thread::sleep(Duration::from_millis(300));
            if asked == 1 && changes {
                let time = fs::metadata(&old).unwrap().modified().unwrap();
                fs::write(&old, "EDIT").unwrap();
                fs::set_modified(&old, time).unwrap();
            }
            op.answer(Answer::Exists(if asked == 1 { Exists::Overwrite } else { Exists::Skip }, false));
            std::thread::sleep(Duration::from_millis(5));
        }
        let p = op.wait();
        assert!(p.errors.is_empty() && asked == 1 + changes as i32, "{asked} {p:?}");
        assert_eq!(t.there("a"), if changes { "EDIT" } else { "NEW1" });
    }
}

#[test]
fn a_directory_is_listed() {
    let t = Far::new("list");
    put(t.far("d/b.txt"), "12345");
    put(t.far("d/.hidden"), "");
    fs::create_dir(t.far("d/sub")).unwrap();
    let list = vfs::list(&Location::Local(t.far("d")), false, &AtomicBool::new(false)).unwrap();
    let mut names: Vec<_> = list.iter().filter(|e| !e.is_parent()).map(|e| (e.name.as_str(), e.is_dir(), e.is_hidden(), e.size)).collect();
    names.sort();
    assert_eq!(names[0], (".hidden", false, true, 0));
    assert_eq!(names[1], ("b.txt", false, false, 5));
    assert_eq!((names[2].0, names[2].1, names.len()), ("sub", true, 3));
    let b = list.iter().find(|e| e.name == "b.txt").unwrap();
    assert_eq!((&b.path, commander_core::format::attrs(b.attrs).len()), (&t.far("d/b.txt"), 10));
    let flat = vfs::list(&Location::Local(t.far("")), true, &AtomicBool::new(false)).unwrap();
    assert!(flat.iter().any(|e| Path::new(&e.name) == Path::new("d").join("b.txt")));
    let gone = vfs::list(&Location::Local(t.far("nothing")), false, &AtomicBool::new(false));
    assert_eq!(gone.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn deletes() {
    let t = Far::new("delete");
    put(t.far("d/sub/a"), "a");
    put(t.far("d/b"), "b");
    // There is no recycle bin.
    run(Job::Delete { paths: vec![t.far("d/sub")], mode: DeleteMode::Trash });
    assert!(!fs::exists(t.far("d/sub")));
    // The server does not tell whether the file has other names.
    let op = Op::spawn(Job::Delete { paths: vec![t.far("d")], mode: DeleteMode::Wipe });
    while !matches!(op.snapshot().question, Some(Question::OtherNames { names: None, .. })) {
        assert!(!op.is_finished());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(t.there("d/b"), "b");
    op.answer(Answer::NameOnly);
    assert!(op.wait().partial && !fs::exists(t.far("d")));
}

#[test]
fn archives() {
    let t = Far::new("archives");
    put(t.here("src/a.txt"), "aaa");
    put(t.here("src/sub/b.txt"), &"b".repeat(300_000));
    for name in ["x.zip", "x.7z", "x.tar.gz", "x.tar"] {
        let pack = |from: PathBuf, target: PathBuf| Job::Pack {
            sources: vec![from],
            target,
            prefix: String::new(),
            options: PackOptions::default(),
            moving: false,
        };
        // Packed to the other computer, unpacked from it to it.
        let file = t.far(name);
        run(pack(t.here("src"), file.clone()));
        let list = archive::index(&file).unwrap().list("src");
        assert_eq!(list.len(), 2, "{name}");
        let dest = t.far(&format!("out-{name}"));
        fs::create_dir(&dest).unwrap();
        run(Job::Extract {
            file: file.clone(),
            base: String::new(),
            picks: vec![],
            dest,
            exists: Exists::Overwrite,
            moving: false,
        });
        assert_eq!(t.there(&format!("out-{name}/src/a.txt")), "aaa");
        assert_eq!(t.there(&format!("out-{name}/src/sub/b.txt")).len(), 300_000);
        // Files of the other computer into an archive here.
        let local = t.here(name);
        run(pack(t.far(&format!("out-{name}/src")), local.clone()));
        assert_eq!(archive::index(&local).unwrap().stats(&[]), (2, 300_003), "{name}");
    }
    run(Job::DeleteInArchive { file: t.far("x.zip"), picks: vec!["src/a.txt".into()] });
    assert_eq!(archive::index(&t.far("x.zip")).unwrap().stats(&[]).0, 1);
}

#[test]
fn tools() {
    let t = Far::new("tools");
    put(t.far("d/one.txt"), "some words");
    put(t.far("d/sub/two.txt"), "other words");
    put(t.far("d/three.log"), "words");

    let find = |q: Query| {
        let search = Search::start(q.params(vec![t.far("d")]).unwrap());
        while !search.poll(0).finished {
            std::thread::sleep(Duration::from_millis(5));
        }
        search.poll(0).found
    };
    let q = Query { masks: "*.txt".into(), with_text: true, text: "other".into(), ..Default::default() };
    assert_eq!(Found::paths(&find(q.clone())), [t.far("d/sub/two.txt")]);
    // Several files are read at the same time.
    for i in 0..40 {
        put(t.far(&format!("many/{i:02}.txt")), &format!("{} {i}", "text ".repeat(i * 500)));
    }
    let many = Query { folder: String::new(), with_text: true, text: "text".into(), ..Default::default() };
    let search = Search::start(many.params(vec![t.far("many")]).unwrap());
    while !search.poll(0).finished {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(search.poll(0).found.len(), 39);
    // The same file in an archive there.
    run(Job::Pack {
        sources: vec![t.far("d/sub")],
        target: t.far("d/p.zip"),
        prefix: String::new(),
        options: PackOptions::default(),
        moving: false,
    });
    let found = find(Query { archives: true, ..q.clone() });
    let inner: Vec<_> = found.iter().filter_map(|f| f.inner.as_deref()).collect();
    assert_eq!((found.len(), &inner[..]), (2, &["sub/two.txt"][..]));
    fs::remove_file(t.far("d/p.zip")).unwrap();
    // Equal files.
    put(t.far("d/sub/copy.txt"), "some words");
    let same = Query { duplicates: true, same_name: false, same_content: true, ..Default::default() };
    assert_eq!(find(same).len(), 2);
    fs::remove_file(t.far("d/sub/copy.txt")).unwrap();

    let output = t.far("d/sums.sha256");
    run(Job::Checksum { sources: vec![t.far("d/one.txt"), t.far("d/sub")], algo: Algo::Sha256, output: output.clone() });
    assert!(get(&output).contains("*sub/two.txt"));
    run(Job::VerifyChecksum(output));

    run(Job::Split { file: t.far("d/one.txt"), dest: t.far("d/sub"), part: 4 });
    assert_eq!(t.there("d/sub/one.txt.001"), "some");
    run(Job::Combine { first: t.far("d/sub/one.txt.001"), target: t.far("whole.txt") });
    assert_eq!(t.there("whole.txt"), "some words");

    let from = rename::Source { path: t.far("d/three.log"), is_dir: false, modified: None, size: 0 };
    let rules = rename::Rules { name: "[N]-[C]".into(), ..Default::default() };
    let files = [from];
    let new = rename::preview(&files, &rules).unwrap();
    assert_eq!((new[0].new.as_str(), &new[0].error), ("three-1.log", &None));
    run(Job::Rename(rename::pairs(&files, &new).unwrap()));
    assert_eq!(t.there("d/three-1.log"), "words");

    // The two sides of a synchronization.
    put(t.here("d/one.txt"), "some words");
    put(t.here("d/new.txt"), "new");
    let opt = sync::Options { newer: true, ..Default::default() };
    let items = sync::scan(&t.here("d"), &t.far("d"), &opt, None, &AtomicBool::new(false), &Default::default()).unwrap().items;
    run(Job::Sync { steps: sync::steps(&t.here("d"), &t.far("d"), &items, None), trash: false });
    assert_eq!(t.there("d/new.txt"), "new");
    assert_eq!(get(&t.here("d/sub/two.txt")), "other words");
    assert!(compare::same_content(&t.here("d/new.txt"), &t.far("d/new.txt"), &AtomicBool::new(false)).unwrap());

    let sizes = run(Job::DirSizes(vec![t.far("d/sub")])).sizes;
    assert!(sizes[0].1 > 11);
    assert!(fsutil::same_file(&t.far("d/one.txt"), &t.far("d/sub/../one.txt")));
    assert!(!fsutil::same_file(&t.far("d/one.txt"), &t.here("d/one.txt")));
    assert!(fsutil::is_inside(&t.far("d/sub/new/deep"), &t.far("d")));
    assert!(!fsutil::is_inside(&t.here("d"), &t.far("d")));
}

/// What could not be copied to the end does not look like the whole file, and nothing
/// of it stays when the connection is there again.
#[test]
fn a_connection_lost_in_the_middle() {
    let mut t = Far::new("middle");
    let text: Vec<u8> = (0..40_000_000u32).map(|i| (i * 7 >> 3) as u8).collect();
    let real = t.dir.path().join("d");
    for old in [false, true] {
        fs::write(t.here("big"), &text).unwrap();
        let _ = std::fs::remove_dir_all(&real);
        std::fs::create_dir(&real).unwrap();
        if old {
            std::fs::write(real.join("big"), "old").unwrap();
        }
        let op = Op::spawn(copy(t.here("big"), t.far("d"), true));
        while op.snapshot().bytes_done < 3_000_000 {
            assert!(!op.is_finished());
            std::thread::sleep(Duration::from_millis(1));
        }
        let server = t.server.take().unwrap();
        let port = server.port;
        server.stop();
        let mut asked = 0;
        while !op.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
            if !matches!(op.snapshot().question, Some(Question::Error { .. })) {
                continue;
            }
            asked += 1;
            if asked == 1 {
                // The unfinished part has another name.
                assert_eq!(std::fs::read(real.join("big")).ok(), old.then(|| b"old".to_vec()));
                t.server = Some(TestServer::start(Options { port, ..t.options.clone() }));
                // So long nobody tries to connect again.
                std::thread::sleep(Duration::from_secs(4));
            }
            op.answer(if asked < 3 { Answer::Retry } else { Answer::Cancel });
            std::thread::sleep(Duration::from_millis(50));
        }
        let p = op.wait();
        assert!(asked > 0 && p.errors.is_empty() && p.notes.is_empty() && !p.cancelled, "{asked} {p:?}");
        assert!(std::fs::read(real.join("big")).unwrap() == text && !fs::exists(t.here("big")));
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 1);
    }
}

fn bytes(n: u32) -> Vec<u8> {
    (0..n).map(|i| (i * 7 >> 3) as u8 ^ (i >> 11) as u8).collect()
}

/// Nothing can make this smaller.
fn noise(size: usize) -> Vec<u8> {
    let mut n = 1u64;
    let mut next = || {
        n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (n >> 56) as u8
    };
    (0..size).map(|_| next()).collect()
}

/// What is in a folder of the server besides of the file `big`.
fn rest(dir: &Path) -> Vec<String> {
    let names = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    names.filter(|n| n != "big").collect()
}

/// Waits for the question about an error and gives this answer until the end.
fn answer_errors(op: &Op, answer: Answer) -> u32 {
    let mut asked = 0;
    while !op.is_finished() {
        std::thread::sleep(Duration::from_millis(5));
        if let Some(q) = op.snapshot().question {
            assert!(matches!(q, Question::Error { .. }) && asked < 3, "{q:?}");
            asked += 1;
            op.answer(answer.clone());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    asked
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A server may say that everything is written and go down before it is true. What it has
/// then must not get the name of the file, and the original must not be deleted.
#[test]
fn a_server_that_writes_later_than_it_says() {
    let mut t = Far::new("lazy");
    let text = bytes(16 << 20);
    let real = t.dir.path().join("d");
    std::fs::create_dir(&real).unwrap();
    for (moving, old) in [(true, false), (true, true), (false, true)] {
        std::fs::write(t.here("big"), &text).unwrap();
        let _ = std::fs::remove_file(real.join("big"));
        if old {
            std::fs::write(real.join("big"), "ORIGINAL_VERSION_KEEP").unwrap();
        }
        let port = t.stop();
        t.start(port, |o| o.lazy = Some(12 << 20));
        commander_ssh::connect("lazy", &Given::default()).unwrap();
        let op = Op::spawn(copy(t.here("big"), t.far("d"), moving));
        wait_for("everything is sent", || op.snapshot().bytes_done == text.len() as u64);
        std::thread::sleep(Duration::from_millis(200));
        t.stop();
        wait_for("a question", || op.snapshot().question.is_some());
        // The server has a part of it, and it is no secret that this is a part.
        let part = rest(&real);
        assert_eq!(part.len(), 1, "{part:?}");
        assert!(std::fs::metadata(real.join(&part[0])).unwrap().len() < text.len() as u64);
        assert_eq!(std::fs::read(real.join("big")).ok(), old.then(|| b"ORIGINAL_VERSION_KEEP".to_vec()));
        assert!(std::fs::read(t.here("big")).unwrap() == text);
        t.start(port, |_| {});
        assert!(answer_errors(&op, Answer::Retry) > 0);
        let p = op.wait();
        assert!(p.errors.is_empty() && p.notes.is_empty(), "{p:?}");
        let now = std::fs::read(real.join("big")).unwrap();
        assert!(now == text, "{} of {} bytes, moving: {moving}, old: {old}", now.len(), text.len());
        assert_eq!(t.here("big").exists(), !moving);
        assert_eq!(rest(&real), [""; 0]);
    }
}

/// The connection ends at a step of a move, and the user tries it again or gives up.
fn lost_at(name: &'static str, stages: &[Stage]) {
    let mut t = Far::new(name);
    let real = t.dir.path().join("d");
    std::fs::create_dir(&real).unwrap();
    for &stage in stages {
        for (size, old, retry) in [(3_000_000, false, true), (3_000_000, true, true), (2_000, false, true), (2_000, true, false), (3_000_000, false, false)] {
            let about = format!("{stage:?}, {size} bytes, old: {old}, retry: {retry}");
            let text = bytes(size);
            std::fs::write(t.here("big"), &text).unwrap();
            let _ = std::fs::remove_file(real.join("big"));
            if old {
                std::fs::write(real.join("big"), "old").unwrap();
            }
            // Other programs have such files, too.
            std::fs::write(real.join(".new1-1.tmp"), "of somebody").unwrap();
            let hold = Hold::new(stage, 0);
            let port = t.stop();
            t.start(port, |o| o.hold = Some(hold.clone()));
            commander_ssh::connect(name, &Given::default()).unwrap();
            let op = Op::spawn(copy(t.here("big"), t.far("d"), true));
            wait_for(&about, || hold.reached() || op.is_finished());
            assert!(hold.reached(), "{about}: {:?}", op.snapshot());
            t.stop();
            wait_for(&about, || op.snapshot().question.is_some());
            let Some(Question::Error { path, .. }) = op.snapshot().question else { panic!("{about}") };
            assert_eq!(path, t.far("d/big"), "{about}");
            assert!(std::fs::read(t.here("big")).unwrap() == text, "{about}");
            if !retry {
                assert!(answer_errors(&op, Answer::Cancel) > 0);
                let p = op.wait();
                assert!(p.cancelled, "{about}");
                // Nobody can tell whether it is there. The user gets to know the place.
                assert!(p.notes[0].contains("An unfinished copy may") && p.notes[0].contains("/d/.new"), "{about}: {p:?}");
                // This server does not replace a file in one step.
                let aside = old && matches!(stage, Stage::BeforeRename | Stage::AfterRename);
                assert_eq!(p.notes.len(), 1 + aside as usize, "{about}: {p:?}");
                assert!(!aside || p.notes[1].contains("The old file may be here") && p.notes[1].ends_with(".old"), "{p:?}");
            }
            t.start(port, |_| {});
            if retry {
                answer_errors(&op, Answer::Retry);
                let p = op.wait();
                assert!(p.errors.is_empty() && p.notes.is_empty(), "{about}: {p:?}");
                assert!(!t.here("big").exists(), "{about}");
                assert!(std::fs::read(real.join("big")).unwrap() == text, "{about}");
            } else {
                // The next connection puts everything in order.
                commander_ssh::connect(name, &Given::default()).unwrap();
                assert!(std::fs::read(t.here("big")).unwrap() == text, "{about}");
                let now = std::fs::read(real.join("big")).ok();
                assert!(now == old.then(|| b"old".to_vec()) || stage == Stage::AfterRename && now.as_ref() == Some(&text), "{about}: {now:?}");
            }
            assert_eq!(rest(&real), [".new1-1.tmp"], "{about}");
        }
    }
}

#[test]
fn a_connection_lost_while_a_file_is_made() {
    lost_at("steps1", &[Stage::Open, Stage::Opened]);
}

#[test]
fn a_connection_lost_while_a_file_is_closed() {
    lost_at("steps2", &[Stage::Close, Stage::Attributes]);
}

#[test]
fn a_connection_lost_while_a_file_gets_its_name() {
    lost_at("steps3", &[Stage::BeforeRename, Stage::AfterRename]);
}

/// The file is deleted, only nobody gets to know it. This is no reason for an error.
#[test]
fn a_lost_answer_to_a_deletion() {
    let mut t = Far::new("removed");
    for moving in [true, false] {
        put(t.far("d/a"), "text");
        let hold = Hold::new(Stage::Remove, 0);
        let port = t.stop();
        t.start(port, |o| o.hold = Some(hold.clone()));
        commander_ssh::connect("removed", &Given::default()).unwrap();
        let op = Op::spawn(match moving {
            true => copy(t.far("d/a"), t.here(""), true),
            false => Job::Delete { paths: vec![t.far("d/a")], mode: DeleteMode::Permanent },
        });
        wait_for("the deletion", || hold.reached());
        t.stop();
        wait_for("a question", || op.snapshot().question.is_some());
        t.start(port, |_| {});
        answer_errors(&op, Answer::Retry);
        let p = op.wait();
        assert!(p.errors.is_empty() && !p.cancelled, "{p:?}");
        assert!(!moving || get(&t.here("a")) == "text");
        assert_eq!(t.there("d/a"), "<NotFound>");
    }
}

/// What was added before the connection was lost is not added once more.
#[test]
fn a_connection_lost_while_something_is_added() {
    let mut t = Far::new("append");
    let text = bytes(20_000_000);
    std::fs::write(t.here("big"), &text).unwrap();
    for retry in [true, false] {
        put(t.far("d/big"), "first ");
        let op = Op::spawn(Job::Copy {
            sources: vec![t.here("big")],
            dest: t.far("d"),
            rename: None,
            exists: Exists::Ask,
            moving: false,
            options: Default::default(),
        });
        wait_for("a question", || matches!(op.snapshot().question, Some(Question::FileExists { append: true, .. })));
        op.answer(Answer::Append);
        wait_for("a part", || op.snapshot().bytes_done > 3_000_000);
        let port = t.stop();
        wait_for("an error", || matches!(op.snapshot().question, Some(Question::Error { .. })));
        if !retry {
            answer_errors(&op, Answer::Cancel);
            let p = op.wait();
            assert!(p.notes.len() == 1 && p.notes[0].contains("/d/big"), "{p:?}");
        }
        t.start(port, |_| {});
        if retry {
            answer_errors(&op, Answer::Retry);
            let p = op.wait();
            assert!(p.errors.is_empty() && p.notes.is_empty(), "{p:?}");
            let now = std::fs::read(t.dir.path().join("d/big")).unwrap();
            assert!(now == [b"first ", &text[..]].concat(), "{}", now.len());
        }
        commander_ssh::connect("append", &Given::default()).unwrap();
    }
}

/// Archives, parts of files and saved texts are complete, too, before they get their names.
#[test]
fn other_writers_wait_for_a_slow_server() {
    let mut t = Far::new("writers");
    let text = noise(6 << 20);
    let (src, real) = (t.here("src"), t.dir.path().join("d"));
    std::fs::create_dir(&src).unwrap();
    std::fs::create_dir(&real).unwrap();
    std::fs::write(src.join("big"), &text).unwrap();
    let pack = |target: PathBuf| Job::Pack {
        sources: vec![src.join("big")],
        target,
        prefix: String::new(),
        options: PackOptions { level: 0, ..Default::default() },
        moving: true,
    };
    run(Job::Pack { sources: vec![src.clone()], target: t.here("x.zip"), prefix: String::new(), options: PackOptions::default(), moving: false });
    run(Job::Split { file: src.join("big"), dest: t.here("parts"), part: 2 << 20 });
    let unpack = Job::Extract { file: t.here("x.zip"), base: "src".into(), picks: vec!["src/big".into()], dest: t.far("d"), exists: Exists::Overwrite, moving: true };
    let jobs = [
        ("big", unpack),
        ("x.zip", pack(t.far("d/x.zip"))),
        ("x.7z", pack(t.far("d/x.7z"))),
        ("x.tar", pack(t.far("d/x.tar"))),
        ("whole", Job::Combine { first: t.here("parts/big.001"), target: t.far("d/whole") }),
    ];
    for (name, job) in jobs {
        std::fs::write(src.join("big"), &text).unwrap();
        let port = t.stop();
        t.start(port, |o| o.lazy = Some(3 << 20));
        commander_ssh::connect("writers", &Given::default()).unwrap();
        let op = Op::spawn(job);
        let size = |n: &str| std::fs::metadata(real.join(n)).map_or(0, |m| m.len());
        wait_for(name, || rest(&real).iter().any(|n| n.starts_with(".new") && size(n) > 1 << 20));
        t.stop();
        let p = op.wait();
        assert!(p.question.is_none() && p.errors.len() == 1 && p.errors[0].contains("/d/"), "{name}: {p:?}");
        assert!(!p.errors[0].contains("://writers/d/.new"), "{p:?}");
        assert!(!real.join(name).exists(), "{name}");
        assert!(std::fs::read(src.join("big")).unwrap() == text, "{name}");
        assert_eq!(archive::index(&t.here("x.zip")).unwrap().stats(&[]), (1, 6 << 20));
        t.start(port, |_| {});
        commander_ssh::connect("writers", &Given::default()).unwrap();
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0, "{name}: {:?}", rest(&real));
    }
}

/// An archive is not written once more, but it is an error that the user can understand,
/// and nothing stays on the server.
#[test]
fn a_connection_lost_while_something_is_packed() {
    let mut t = Far::new("packed");
    let text = noise(12_000_000);
    std::fs::create_dir(t.dir.path().join("d")).unwrap();
    std::fs::write(t.here("big"), &text).unwrap();
    for (name, writes) in [("x.zip", 0), ("x.zip", 20), ("x.7z", 20), ("x.tar", 20), ("x.tar.gz", 20)] {
        let hold = Hold::new(Stage::Write, writes);
        let port = t.stop();
        t.start(port, |o| o.hold = Some(hold.clone()));
        commander_ssh::connect("packed", &Given::default()).unwrap();
        let op = Op::spawn(Job::Pack {
            sources: vec![t.here("big")],
            target: t.far(&format!("d/{name}")),
            prefix: String::new(),
            options: PackOptions { level: 0, ..Default::default() },
            moving: true,
        });
        wait_for(name, || hold.reached());
        t.stop();
        let p = op.wait();
        assert_eq!(p.errors, [format!("ssh://packed/d/{name}: The connection to the computer is lost")]);
        t.start(port, |_| {});
        commander_ssh::connect("packed", &Given::default()).unwrap();
        assert_eq!(rest(&t.dir.path().join("d")), [""; 0], "{name}");
        assert!(std::fs::read(t.here("big")).unwrap() == text);
    }
}

/// The parts have usual names, so they are not deleted some time later.
#[test]
fn a_connection_lost_while_a_file_is_split() {
    let mut t = Far::new("split");
    std::fs::write(t.here("big"), bytes(40 << 20)).unwrap();
    put(t.far("d/other"), "other");
    let op = Op::spawn(Job::Split { file: t.here("big"), dest: t.far("d"), part: 1 << 20 });
    wait_for("some parts", || op.snapshot().files_done > 3);
    let port = t.stop();
    let start = std::time::Instant::now();
    let p = op.wait();
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(p.errors.len() == 1 && p.errors[0].contains("/d/big.0"), "{p:?}");
    assert!(p.notes.len() == 1 && p.notes[0].contains("could not be deleted: ssh://split/d/big.0"), "{p:?}");
    t.start(port, |_| {});
    commander_ssh::connect("split", &Given::default()).unwrap();
    assert_eq!((get(&t.far("d/other")), fs::read(t.far("d/big.001")).unwrap().len()), ("other".into(), 1 << 20));
}

/// A server that gives files but does not take any.
#[test]
fn a_server_that_allows_only_reading() {
    let mut t = Far::new("closed");
    let text = "text ".repeat(100_000);
    put(t.here("a"), &text);
    put(t.here("tree/sub/b"), "b");
    put(t.far("d/old"), "old");
    put(t.far("d/a"), "before");
    run(Job::Pack { sources: vec![t.here("a")], target: t.here("x.zip"), prefix: String::new(), options: PackOptions::default(), moving: false });
    let port = t.stop();
    t.start(port, |o| o.read_only = true);
    commander_ssh::connect("closed", &Given::default()).unwrap();
    let jobs = [
        ("d/a", copy(t.here("a"), t.far("d"), true)),
        ("a", copy(t.here("a"), t.far(""), true)),
        ("d/tree", copy(t.here("tree"), t.far("d"), true)),
        ("d/a", Job::Extract { file: t.here("x.zip"), base: String::new(), picks: vec![], dest: t.far("d"), exists: Exists::Overwrite, moving: true }),
        ("d/y.zip", Job::Pack { sources: vec![t.here("a")], target: t.far("d/y.zip"), prefix: String::new(), options: PackOptions::default(), moving: true }),
        ("d/a.001", Job::Split { file: t.here("a"), dest: t.far("d"), part: 1000 }),
        ("d/old", Job::Delete { paths: vec![t.far("d/old")], mode: DeleteMode::Permanent }),
        ("d/old", copy(t.far("d/old"), t.here("new"), true)),
    ];
    for (path, job) in jobs {
        let about = format!("{job:?}");
        let op = Op::spawn(job);
        let mut asked = None;
        while !op.is_finished() {
            if let Some(Question::Error { path, message }) = op.snapshot().question {
                asked = Some((path, message));
                op.answer(Answer::Skip);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let p = op.wait();
        if let Some((file, message)) = asked {
            assert_eq!(file, t.far(path), "{about}");
            assert!(message.starts_with("The server allows only reading\nAnswer of the server: Read-only file system"), "{message}");
        }
        assert_eq!(p.errors, [format!("{}: The server allows only reading", fs::show(&t.far(path)))], "{about}");
        assert!(p.notes.iter().all(|n| !n.contains("unfinished")), "{p:?}");
        assert_eq!((get(&t.here("a")), t.there("d/a"), t.there("d/old")), (text.clone(), "before".into(), "old".into()), "{about}");
        assert_eq!(archive::index(&t.here("x.zip")).unwrap().stats(&[]).0, 1);
    }
}

/// The same with the program of OpenSSH, if there is one.
#[test]
fn the_server_of_openssh() {
    let places = [r"C:\Program Files\Git\usr\lib\ssh\sftp-server.exe", "/usr/lib/openssh/sftp-server", "/usr/libexec/sftp-server"];
    let Some(program) = places.iter().map(Path::new).find(|p| p.is_file()) else { return };
    let mut t = Far::new("openssh");
    let text = bytes(24 << 20);
    let real = t.dir.path().join("d");
    std::fs::create_dir(&real).unwrap();
    let port = t.stop();
    t.options.program = Some(program.to_path_buf());
    for old in [false, true] {
        for retry in [true, false] {
            std::fs::write(t.here("big"), &text).unwrap();
            let _ = std::fs::remove_file(real.join("big"));
            if old {
                std::fs::write(real.join("big"), "old").unwrap();
            }
            t.start(port, |_| {});
            commander_ssh::connect("openssh", &Given::default()).unwrap();
            // The home directory is a real path for this server.
            let home = String::from_utf8(commander_ssh::start_folder("openssh").unwrap()).unwrap();
            let far = t.far(&format!("{}/d", home.trim_start_matches('/')));
            let op = Op::spawn(copy(t.here("big"), far, true));
            wait_for("a part", || op.snapshot().bytes_done > 8 << 20 || op.is_finished());
            t.stop();
            wait_for("a question", || op.snapshot().question.is_some() || op.is_finished());
            assert_eq!(std::fs::read(real.join("big")).ok(), old.then(|| b"old".to_vec()));
            if !retry {
                answer_errors(&op, Answer::Cancel);
                assert!(op.wait().cancelled);
            }
            t.start(port, |_| {});
            if retry {
                answer_errors(&op, Answer::Retry);
                let p = op.wait();
                assert!(p.errors.is_empty() && p.notes.is_empty(), "{p:?}");
                assert!(std::fs::read(real.join("big")).unwrap() == text && !t.here("big").exists());
            } else {
                commander_ssh::connect("openssh", &Given::default()).unwrap();
                assert!(std::fs::read(t.here("big")).unwrap() == text);
                assert_eq!(std::fs::read(real.join("big")).ok(), old.then(|| b"old".to_vec()));
            }
            assert_eq!(rest(&real), [""; 0], "old: {old}, retry: {retry}");
            t.stop();
        }
    }
    t.start(port, |o| o.read_only = true);
    commander_ssh::connect("openssh", &Given::default()).unwrap();
    let home = String::from_utf8(commander_ssh::start_folder("openssh").unwrap()).unwrap();
    let op = Op::spawn(copy(t.here("big"), t.far(&format!("{}/d", home.trim_start_matches('/'))), true));
    wait_for("a question", || op.snapshot().question.is_some());
    let Some(Question::Error { path, message }) = op.snapshot().question else { panic!() };
    assert!(fs::show(&path).ends_with("/d/big") && fs::is_remote(&path), "{path:?} {message}");
    op.answer(Answer::Skip);
    assert_eq!(op.wait().errors.len(), 1);
    println!("{message}");
}

/// A script can be started after a new version of it has come.
#[test]
fn the_rights_of_files_stay() {
    let t = Far::new("rights");
    let mode = |rel: &str| fs::metadata(t.far(rel)).unwrap().mode().unwrap();
    let script = put(t.far("d/run.sh"), "old");
    fs::set_mode(&script, 0o750).unwrap();
    put(t.here("run.sh"), "a new version");
    run(copy(t.here("run.sh"), t.far("d"), false));
    assert_eq!(t.there("d/run.sh"), "a new version");
    // The files of Unix have rights of their own, the files of Windows have not.
    if cfg!(windows) {
        assert_eq!(mode("d/run.sh"), 0o750);
    }
    fs::set_mode(&script, 0o751).unwrap();
    fsutil::save(&script, b"edited").unwrap();
    assert_eq!((t.there("d/run.sh").as_str(), mode("d/run.sh")), ("edited", 0o751));
    // Through an archive and back.
    let file = t.here("x.tar");
    run(Job::Pack { sources: vec![script], target: file.clone(), prefix: String::new(), options: PackOptions::default(), moving: false });
    fs::create_dir(t.far("out")).unwrap();
    run(Job::Extract { file, base: String::new(), picks: vec![], dest: t.far("out"), exists: Exists::Overwrite, moving: false });
    assert_eq!((t.there("out/run.sh").as_str(), mode("out/run.sh")), ("edited", 0o751));
}

/// Another computer with Windows or macOS has one file for `a` and `A`.
#[test]
fn other_letters_of_a_name() {
    let t = Far::new("letters");
    put(t.far("d/report.txt"), "1");
    run(Job::Rename(vec![(t.far("d/report.txt"), t.far("d/Report.txt"))]));
    let names = |rel: &str| {
        let mut all: Vec<_> = fs::read_dir(t.far(rel)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    };
    assert_eq!((names("d"), t.there("d/Report.txt")), (vec!["Report.txt".to_string()], "1".to_string()));
    assert!(!fsutil::same_file(&t.far("d/Report.txt"), &t.far("d/other.txt")));
    // Names that are taken stay as they are, also if two files are there.
    put(t.far("d/two.txt"), "2");
    assert!(rename::rename_new(&t.far("d/Report.txt"), &t.far("d/two.txt")).is_err());
    let two = t.far("d/TWO.txt");
    let one = fs::exists(&two);
    assert_eq!(fsutil::same_file(&t.far("d/two.txt"), &two), one);
    if !one {
        put(two.clone(), "3");
        assert!(!fsutil::same_file(&t.far("d/two.txt"), &two) && rename::rename_new(&t.far("d/two.txt"), &two).is_err());
    }
}

#[test]
fn a_lost_connection_is_an_error_and_not_an_empty_directory() {
    let mut t = Far::new("lost");
    put(t.far("d/a"), "a");
    put(t.here("b"), &"b".repeat(1_000_000));
    t.server.take().unwrap().stop();
    let e = vfs::list(&Location::Local(t.far("d")), false, &AtomicBool::new(false)).unwrap_err();
    assert!(commander_ssh::problem(&e).is_some(), "{e:?}");
    assert!(!describe(&e).is_empty());
    // Moving must not lose the file.
    let op = Op::spawn(copy(t.here("b"), t.far("d"), true));
    while !op.is_finished() {
        if op.snapshot().question.is_some() {
            op.cancel();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(get(&t.here("b")).len(), 1_000_000);
}
