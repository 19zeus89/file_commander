//! What only the files of Linux and macOS can be: pipes, sockets, names that are no text, and
//! the rights in a 7z archive.
#![cfg(unix)]

use commander_core::archive::PackOptions;
use commander_core::checksum::Algo;
use commander_core::ops::*;
use commander_core::search::{Query, Search};
use commander_core::view::FileView;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Nothing here may wait for ever.
fn run(job: Job) -> Progress {
    let (op, start) = (Op::spawn(job), Instant::now());
    while !op.is_finished() {
        assert!(op.snapshot().question.is_none(), "{:?}", op.snapshot().question);
        assert!(start.elapsed() < Duration::from_secs(20), "it waits: {:?}", op.snapshot());
        std::thread::sleep(Duration::from_millis(2));
    }
    op.snapshot()
}

fn copy(from: PathBuf, to: PathBuf, exists: Exists, moving: bool) -> Job {
    Job::Copy { sources: vec![from], dest: to, rename: None, exists, moving, options: Default::default() }
}

fn pipe(at: &Path, mode: u32) {
    assert!(std::process::Command::new("mkfifo").arg(at).status().unwrap().success());
    mode_of(at, mode);
}

fn mode_of(at: &Path, mode: u32) {
    fs::set_permissions(at, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(at: &Path) -> u32 {
    fs::symlink_metadata(at).unwrap().permissions().mode() & 0o7777
}

fn is_pipe(at: &Path) -> bool {
    fs::symlink_metadata(at).is_ok_and(|m| m.file_type().is_fifo())
}

const TOLD: &str = "This is a pipe, a socket or a device and not a file with contents";

#[test]
fn a_pipe_is_copied_and_moved_as_a_pipe() {
    let t = tempfile::tempdir().unwrap();
    let p = |s: &str| t.path().join(s);
    fs::create_dir_all(p("s")).unwrap();
    fs::create_dir_all(p("t")).unwrap();
    pipe(&p("s/pipe"), 0o640);
    fs::write(p("s/file"), "x").unwrap();
    let end = run(copy(p("s"), p("t"), Exists::Overwrite, false));
    assert!(end.errors.is_empty() && end.files_done == 2, "{end:?}");
    assert!(is_pipe(&p("t/s/pipe")) && mode(&p("t/s/pipe")) == 0o640 && p("t/s/file").is_file());
    // A file gives way only to the finished one, and the other way round.
    fs::remove_file(p("t/s/pipe")).unwrap();
    fs::write(p("t/s/pipe"), "old").unwrap();
    assert!(run(copy(p("s/pipe"), p("t/s"), Exists::Overwrite, false)).errors.is_empty());
    assert!(is_pipe(&p("t/s/pipe")));
    fs::create_dir(p("f")).unwrap();
    fs::write(p("f/pipe"), "new").unwrap();
    assert!(run(copy(p("f/pipe"), p("t/s"), Exists::Overwrite, false)).errors.is_empty());
    assert_eq!(fs::read_to_string(p("t/s/pipe")).unwrap(), "new");
    // Here, and to another disk.
    let other = tempfile::tempdir_in("/dev/shm").ok().map_or(p("u"), |d| d.keep());
    fs::create_dir_all(p("u")).unwrap();
    for dir in [&p("u"), &other] {
        let end = run(copy(p("s/pipe"), dir.clone(), Exists::Overwrite, true));
        assert!(end.errors.is_empty(), "{end:?}");
        assert!(is_pipe(&dir.join("pipe")) && !p("s/pipe").exists());
        fs::rename(dir.join("pipe"), p("s/pipe")).or_else(|_| fs::remove_file(dir.join("pipe"))).unwrap();
        if !p("s/pipe").exists() {
            pipe(&p("s/pipe"), 0o640);
        }
    }
    if other != p("u") {
        fs::remove_dir(other).unwrap();
    }
    assert!(run(Job::Delete { paths: vec![p("s")], mode: DeleteMode::Wipe }).errors.is_empty());
    assert!(!p("s").exists());
}

#[test]
fn nobody_waits_for_a_pipe() {
    let t = tempfile::tempdir().unwrap();
    let p = |s: &str| t.path().join(s);
    fs::create_dir_all(p("s")).unwrap();
    fs::create_dir_all(p("t")).unwrap();
    pipe(&p("s/pipe"), 0o644);
    symlink("pipe", p("s/link")).unwrap();
    fs::write(p("s/file"), "needle").unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(p("s/sock")).unwrap();
    for name in ["pipe", "link", "sock"] {
        let e = FileView::open(&p("s").join(name)).err().expect("no contents");
        assert_eq!(describe(&e), TOLD, "{name}");
        assert!(commander_core::fsutil::open_default(&p("s").join(name)).is_err());
    }
    assert!(FileView::open(Path::new("/dev/zero")).is_err());
    let told = |end: &Progress, names: &[&str]| {
        assert_eq!(end.errors.len(), names.len(), "{end:?}");
        for n in names {
            assert!(end.errors.iter().any(|e| e.contains(&format!("/{n}: {TOLD}"))), "{n} {end:?}");
        }
    };
    // Only a question could come for a socket.
    let op = Op::spawn(copy(p("s"), p("t"), Exists::Overwrite, false));
    let start = Instant::now();
    while !op.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", op.snapshot());
        if let Some(q) = op.snapshot().question {
            assert!(matches!(&q, Question::Error { message, .. } if message.contains(TOLD)), "{q:?}");
            op.answer(Answer::Skip);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    told(&op.snapshot(), &["sock"]);
    assert!(is_pipe(&p("t/s/pipe")) && p("t/s/file").is_file());
    let options = PackOptions::default;
    for ext in ["zip", "7z", "tar.gz"] {
        let job = Job::Pack { sources: vec![p("s/pipe"), p("s/file")], target: p(&format!("x.{ext}")), prefix: String::new(), options: options(), moving: false };
        let end = run(job);
        assert!(end.errors.len() <= 1 && p(&format!("x.{ext}")).is_file(), "{ext} {end:?}");
    }
    told(&run(Job::Checksum { sources: vec![p("s/pipe"), p("s/file")], algo: Algo::Md5, output: p("sums.md5") }), &["pipe"]);
    for query in [
        Query { with_text: true, text: "needle".into(), ..Default::default() },
        Query { duplicates: true, same_size: true, same_content: true, ..Default::default() },
    ] {
        let (search, start) = (Search::start(query.params(vec![p("s")]).unwrap()), Instant::now());
        while !search.poll(0).finished {
            assert!(start.elapsed() < Duration::from_secs(20), "the search waits");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Whoever writes to the pipe is not woken up by us.
#[test]
fn looking_at_a_pipe_does_not_disturb() {
    let t = tempfile::tempdir().unwrap();
    let at = t.path().join("pipe");
    pipe(&at, 0o600);
    let writer = {
        let at = at.clone();
        std::thread::spawn(move || fs::write(at, "message"))
    };
    std::thread::sleep(Duration::from_millis(100));
    for _ in 0..3 {
        assert!(FileView::open(&at).is_err());
        assert!(commander_core::fs::File::open(&at).is_err());
    }
    assert_eq!(fs::read_to_string(&at).unwrap(), "message");
    writer.join().unwrap().unwrap();
}

#[test]
fn a_7z_archive_keeps_the_rights() {
    for ext in ["7z", "zip", "tar"] {
        let t = tempfile::tempdir().unwrap();
        let p = |s: &str| t.path().join(s);
        fs::create_dir_all(p("s")).unwrap();
        for (name, mode) in [("secret", 0o600), ("script.sh", 0o755), ("read", 0o444), ("empty", 0o700)] {
            fs::write(p("s").join(name), if name == "empty" { "" } else { "text" }).unwrap();
            mode_of(&p("s").join(name), mode);
        }
        let file = p(&format!("x.{ext}"));
        let pack = Job::Pack { sources: vec![p("s")], target: file.clone(), prefix: String::new(), options: Default::default(), moving: false };
        assert!(run(pack).errors.is_empty());
        let job = Job::Extract { file, base: String::new(), picks: vec![], dest: p("t"), exists: Exists::Overwrite, moving: false };
        assert!(run(job).errors.is_empty());
        let modes = ["secret", "script.sh", "read", "empty"].map(|n| mode(&p("t/s").join(n)));
        assert_eq!(modes, [0o600, 0o755, 0o444, 0o700], "{ext} {modes:?}");
    }
}

#[test]
fn a_new_name_keeps_the_bytes_that_are_no_text() {
    let t = tempfile::tempdir().unwrap();
    let at = |name: &[u8]| t.path().join(OsStr::from_bytes(name));
    let as_typed = |name: &[u8], before: &str| t.path().join(format!("{before}{}", String::from_utf8_lossy(name)));
    let old = b"b\xe9ta.txt";
    // The file system of a Mac has no such names: it refuses them or writes others.
    let made = fs::write(at(old), "1");
    if cfg!(target_os = "macos") && made.is_err() {
        return;
    }
    made.unwrap();
    if fs::read_dir(t.path()).unwrap().next().unwrap().unwrap().file_name().as_bytes() != old {
        return;
    }
    let names = || -> Vec<Vec<u8>> {
        let mut all: Vec<_> = fs::read_dir(t.path()).unwrap().map(|e| e.unwrap().file_name().as_bytes().to_vec()).collect();
        all.sort();
        all
    };
    assert!(run(Job::Rename(vec![(at(old), as_typed(old, "new "))])).errors.is_empty());
    assert_eq!(names(), [b"new b\xe9ta.txt"]);
    let job = |rename: &str, exists| Job::Copy {
        sources: vec![at(b"new b\xe9ta.txt")],
        dest: t.path().into(),
        rename: Some(rename.into()),
        exists,
        moving: false,
        options: Default::default(),
    };
    assert!(run(job("*.bak", Exists::Overwrite)).errors.is_empty());
    assert!(run(job("*.bak", Exists::AutoRename)).errors.is_empty());
    assert_eq!(names(), [&b"new b\xe9ta (2).bak"[..], b"new b\xe9ta.bak", b"new b\xe9ta.txt"]);
}
