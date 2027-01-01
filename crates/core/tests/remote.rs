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
use commander_ssh::testing::{Options, TestServer};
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
