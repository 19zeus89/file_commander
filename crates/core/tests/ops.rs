//! File operations on a real temporary directory.

use commander_core::archive::{self, PackOptions};
use commander_core::checksum::Algo;
use commander_core::ops::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn p(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.0.path().to_path_buf(), |p, s| p.join(s))
    }
    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }
    fn get(&self, rel: &str) -> String {
        fs::read_to_string(self.p(rel)).unwrap_or_else(|e| format!("<{e}>"))
    }
    fn has(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.p(rel)).is_ok()
    }
}

fn copy(sources: &[PathBuf], dest: &Path, exists: Exists, moving: bool) -> Job {
    Job::Copy {
        sources: sources.to_vec(),
        dest: dest.to_path_buf(),
        rename: None,
        exists,
        moving, options: Default::default() }
}

fn ok(p: Progress) -> Progress {
    assert!(p.errors.is_empty() && !p.cancelled, "{p:?}");
    p
}

/// Runs a job and answers its questions in order.
fn talk(job: Job, answers: &[Answer]) -> Progress {
    let op = Op::spawn(job);
    let mut answers = answers.iter();
    loop {
        let s = op.snapshot();
        if s.phase == Phase::Finished {
            assert!(answers.next().is_none(), "not all answers were needed");
            return s;
        }
        if s.question.is_some() {
            op.answer(answers.next().unwrap_or_else(|| panic!("{:?}", s.question)).clone());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn copies_trees_with_times() {
    let d = Dir::new();
    let f = d.put("src/sub/a.txt", "hello");
    d.put("src/b.txt", "world");
    let old = SystemTime::now() - Duration::from_secs(100_000);
    fs::File::options().write(true).open(&f).unwrap().set_modified(old).unwrap();
    let p = ok(Op::spawn(copy(&[d.p("src")], &d.p("dst"), Exists::Ask, false)).wait());
    assert_eq!((p.files_done, p.bytes_done, p.bytes_total), (2, 10, 10));
    assert_eq!(d.get("dst/src/sub/a.txt"), "hello");
    assert_eq!(d.get("src/b.txt"), "world");
    let t = fs::metadata(d.p("dst/src/sub/a.txt")).unwrap().modified().unwrap();
    assert!(old.duration_since(t).unwrap_or_default() < Duration::from_secs(2));
}

#[test]
fn never_destroys_the_source() {
    let d = Dir::new();
    let f = d.put("dir/a.txt", "precious");
    // Onto itself, both ways, and into itself.
    for moving in [false, true] {
        let p = Op::spawn(copy(&[f.clone()], &d.p("dir"), Exists::Overwrite, moving)).wait();
        assert_eq!(d.get("dir/a.txt"), "precious", "moving: {moving}");
        assert_eq!(p.errors.len(), 1);
        let p = Op::spawn(copy(&[d.p("dir")], &d.p("dir/in"), Exists::Overwrite, moving)).wait();
        assert_eq!(p.errors.len(), 1);
        assert_eq!(d.get("dir/a.txt"), "precious");
    }
}

#[test]
fn conflicts() {
    let d = Dir::new();
    let src: Vec<PathBuf> = ["1", "2", "3", "4"].map(|n| d.put(&format!("s/{n}"), "new")).into();
    for n in ["1", "2", "3", "4"] {
        d.put(&format!("t/{n}"), "old");
    }
    let p = talk(
        copy(&src, &d.p("t"), Exists::Ask, false),
        &[
            Answer::Exists(Exists::Skip, false),
            Answer::Rename("2new".into()),
            Answer::Append,
            Answer::Exists(Exists::Overwrite, true),
        ],
    );
    ok(p);
    let all = ["1", "2", "2new", "3", "4"].map(|n| d.get(&format!("t/{n}")));
    assert_eq!(all, ["old", "old", "new", "oldnew", "new"]);

    ok(Op::spawn(copy(&src[..1], &d.p("t"), Exists::AutoRename, false)).wait());
    assert_eq!(d.get("t/1 (2)"), "new");
    // Same size: neither smaller nor larger.
    d.put("t/1", "abc");
    ok(Op::spawn(copy(&src[..1], &d.p("t"), Exists::OverwriteSmaller, false)).wait());
    assert_eq!(d.get("t/1"), "abc");
}

#[test]
fn moves_and_merges() {
    let d = Dir::new();
    d.put("s/dir/a", "1");
    d.put("s/dir/b", "2");
    d.put("t/dir/a", "old");
    let job = copy(&[d.p("s/dir")], &d.p("t"), Exists::Ask, true);
    ok(talk(job, &[Answer::Merge, Answer::Exists(Exists::Skip, false)]));
    // The skipped file keeps its directory alive.
    assert_eq!((d.get("s/dir/a").as_str(), d.has("s/dir/b")), ("1", false));
    assert_eq!((d.get("t/dir/a").as_str(), d.get("t/dir/b").as_str()), ("old", "2"));
    ok(Op::spawn(copy(&[d.p("s/dir")], &d.p("t"), Exists::Overwrite, true)).wait());
    assert!(!d.has("s/dir"));
    assert_eq!(d.get("t/dir/a"), "1");
}

#[test]
fn renames_by_mask_and_case() {
    let d = Dir::new();
    let f = d.put("a.txt", "x");
    let job = |rename: &str, moving| Job::Copy {
        sources: vec![f.clone()],
        dest: d.p(""),
        rename: Some(rename.into()),
        exists: Exists::Ask,
        moving, options: Default::default() };
    ok(Op::spawn(job("*.bak", false)).wait());
    assert_eq!(d.get("a.bak"), "x");
    ok(Op::spawn(job("A.TXT", true)).wait());
    let names: Vec<String> = fs::read_dir(d.p(""))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&"A.TXT".to_string()), "{names:?}");
}

#[test]
fn cancel_leaves_no_partial_file() {
    let d = Dir::new();
    let big = d.p("big");
    fs::File::create(&big).unwrap().set_len(3 << 30).unwrap();
    let op = Op::spawn(copy(&[big], &d.p("t"), Exists::Ask, false));
    while op.snapshot().bytes_done == 0 && !op.is_finished() {
        std::thread::sleep(Duration::from_millis(1));
    }
    op.set_paused(true);
    std::thread::sleep(Duration::from_millis(100));
    let a = op.snapshot().bytes_done;
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(a, op.snapshot().bytes_done);
    op.cancel();
    assert!(op.wait().cancelled);
    assert!(!d.has("t/big"));
    assert!(d.has("big"));
}

/// Several threads: every file arrives, the folders get their times and go last.
#[test]
fn many_files() {
    let d = Dir::new();
    let old = SystemTime::now() - Duration::from_secs(100_000);
    for i in 0..400 {
        d.put(&format!("s/{}/{}/{i}", i % 5, i % 3), &format!("text {i}"));
    }
    for i in 0..5 {
        filetime::set_file_mtime(d.p(&format!("s/{i}")), old.into()).unwrap();
    }
    let p = ok(Op::spawn(copy(&[d.p("s")], &d.p("t"), Exists::Ask, false)).wait());
    assert_eq!((p.files_done, p.bytes_done), (400, p.bytes_total));
    for i in 0..5 {
        let t = fs::metadata(d.p(&format!("t/s/{i}"))).unwrap().modified().unwrap();
        assert!(old.duration_since(t).unwrap_or_default() < Duration::from_secs(2), "{i}");
    }
    // Through all files, because the folder is there.
    d.put("m/s/new", "x");
    let p = ok(Op::spawn(copy(&[d.p("t/s")], &d.p("m"), Exists::Overwrite, true)).wait());
    assert_eq!((p.files_done, d.has("t/s"), d.has("t")), (400, false, true));
    assert!((0..400).all(|i| d.get(&format!("m/s/{}/{}/{i}", i % 5, i % 3)) == format!("text {i}")));
    // One file that stays keeps the folders above it, and only them.
    d.put("n/s/2/1/7", "old");
    let job = copy(&[d.p("s")], &d.p("n"), Exists::Skip, true);
    ok(Op::spawn(job).wait());
    assert!(d.has("s/2/1/7") && !d.has("s/2/0") && !d.has("s/0"));
    for (dir, mode) in [("m", DeleteMode::Permanent), ("s", DeleteMode::Wipe)] {
        ok(Op::spawn(Job::Delete { paths: vec![d.p(dir)], mode }).wait());
        assert!(!d.has(dir));
    }
}

/// Files with one name from many folders, as a search finds them.
#[test]
fn the_same_name_many_times() {
    let d = Dir::new();
    let all: Vec<PathBuf> = (0..60).map(|i| d.put(&format!("s/{i}/a.txt"), &format!("{i:03}"))).collect();
    ok(Op::spawn(copy(&all, &d.p("t"), Exists::AutoRename, false)).wait());
    let mut found: Vec<String> =
        fs::read_dir(d.p("t")).unwrap().map(|f| fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    found.sort();
    assert_eq!(found, (0..60).map(|i| format!("{i:03}")).collect::<Vec<_>>());
    // The second one sees the first one.
    ok(talk(copy(&all[..2], &d.p("u"), Exists::Ask, false), &[Answer::Exists(Exists::Skip, false)]));
    assert_eq!(d.get("u/a.txt"), "000");
    ok(talk(copy(&all, &d.p("v"), Exists::Ask, false), &[Answer::Exists(Exists::Overwrite, true)]));
    assert_eq!(d.get("v/a.txt"), "059");
}

/// "Skip all" holds for all threads, "Cancel" stops them.
#[cfg(windows)]
#[test]
fn errors_of_many_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = Dir::new();
    let files: Vec<PathBuf> = (0..40).map(|i| d.put(&format!("s/{i}"), "x")).collect();
    let open = |f: &PathBuf| fs::File::options().read(true).share_mode(0).open(f).unwrap();
    let locked: Vec<fs::File> = files.iter().step_by(2).map(open).collect();
    let p = talk(copy(&[d.p("s")], &d.p("t"), Exists::Ask, false), &[Answer::SkipAll]);
    assert_eq!((p.errors.len(), p.files_done, p.files_total, p.cancelled), (20, 20, 20, false));
    let p = talk(copy(&[d.p("s")], &d.p("u"), Exists::Ask, false), &[Answer::Cancel]);
    assert!(p.cancelled);
    let p = talk(Job::Delete { paths: vec![d.p("s")], mode: DeleteMode::Permanent }, &[Answer::SkipAll]);
    assert_eq!((p.errors.len(), fs::read_dir(d.p("s")).unwrap().count()), (20, 20));
    drop(locked);
}

#[test]
fn deletes_links_not_targets() {
    let d = Dir::new();
    d.put("keep/a", "x");
    d.put("del/sub/b", "x");
    let link = d.p("del/link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(d.p("keep"), &link).unwrap();
    // Junctions need no privileges, unlike symbolic links.
    #[cfg(windows)]
    {
        let s = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(d.p("keep"))
            .output()
            .unwrap();
        assert!(s.status.success());
    }
    let mut perm = fs::metadata(d.p("del/sub/b")).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(d.p("del/sub/b"), perm).unwrap();
    ok(Op::spawn(Job::Delete { paths: vec![d.p("del")], mode: DeleteMode::Permanent }).wait());
    assert!(!d.has("del"));
    assert_eq!(d.get("keep/a"), "x");
    ok(Op::spawn(Job::Delete { paths: vec![d.p("keep")], mode: DeleteMode::Wipe }).wait());
    assert!(!d.has("keep"));
}

#[cfg(windows)]
fn cmd(args: &[&str], paths: &[&Path]) -> String {
    let s = std::process::Command::new("cmd").arg("/c").args(args).args(paths).output().unwrap();
    assert!(s.status.success(), "{args:?} {paths:?}");
    String::from_utf8_lossy(&s.stdout).into_owned()
}

/// A junction stays a junction, wherever it goes, and its target is left alone.
/// COMMANDER_OTHER_DRIVE may be a folder of another volume.
#[cfg(windows)]
#[test]
fn junctions() {
    let d = Dir::new();
    let guard = d.put("out/guard", "x");
    d.put("s/sub/file", "1");
    let out = d.p("out");
    cmd(&["mklink", "/J"], &[&d.p("s/sub/j"), &out]);
    cmd(&["mklink", "/J"], &[&d.p("s/broken"), &d.p("nowhere")]);
    let check = |dir: PathBuf| {
        let list = cmd(&["dir", "/AL", "/S"], &[&dir]);
        assert_eq!(list.matches("<JUNCTION>").count(), 2, "{list}");
        assert_eq!(fs::read_link(dir.join("sub/j")).unwrap(), out);
        assert_eq!(fs::read_to_string(dir.join("sub/file")).unwrap(), "1");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    };
    ok(Op::spawn(copy(&[d.p("s")], &d.p("t"), Exists::Ask, false)).wait());
    check(d.p("t/s"));
    // Over the junctions that are there.
    ok(Op::spawn(copy(&[d.p("s")], &d.p("t"), Exists::Overwrite, false)).wait());
    check(d.p("t/s"));
    // Through all files, and as a whole.
    fs::create_dir_all(d.p("m/s")).unwrap();
    ok(Op::spawn(copy(&[d.p("t/s")], &d.p("m"), Exists::Overwrite, true)).wait());
    check(d.p("m/s"));
    assert!(!d.has("t/s"));
    ok(Op::spawn(copy(&[d.p("m/s")], &d.p("n"), Exists::Ask, true)).wait());
    check(d.p("n/s"));
    assert!(!d.has("m/s"));
    if let Ok(other) = std::env::var("COMMANDER_OTHER_DRIVE") {
        let other = tempfile::tempdir_in(other).unwrap();
        ok(Op::spawn(copy(&[d.p("n/s")], other.path(), Exists::Ask, true)).wait());
        check(other.path().join("s"));
        assert!(!d.has("n/s"));
        ok(Op::spawn(Job::Delete { paths: vec![other.path().join("s")], mode: DeleteMode::Wipe }).wait());
        assert!(!other.path().join("s").exists());
    }
    assert_eq!(fs::read_to_string(guard).unwrap(), "x");
}

/// What is written over a link must not go to its target.
#[test]
fn files_over_links() {
    let d = Dir::new();
    let target = d.put("out/guard", "precious");
    d.put("s/a", "new");
    fs::create_dir_all(d.p("t")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, d.p("t/a")).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(&target, d.p("t/a")) {
        return println!("no right to make links, not checked: {e}");
    }
    // "Overwrite" is meant for files, a link is something else.
    ok(talk(copy(&[d.p("s/a")], &d.p("t"), Exists::Overwrite, false), &[Answer::Replace]));
    assert_eq!((d.get("out/guard"), d.get("t/a")), ("precious".into(), "new".into()));
    assert!(!fs::symlink_metadata(d.p("t/a")).unwrap().is_symlink());
    assert_eq!(fs::read_dir(d.p("t")).unwrap().count(), 1);
}

/// Deleting a shared folder or the storage of a phone would delete all that is in it.
#[test]
fn places_stay() {
    let d = Dir::new();
    let mut places = vec![commander_core::fs::typed("phone://nobody/Storage").unwrap()];
    if cfg!(windows) {
        places.extend([r"\\no-such.invalid", r"\\no-such.invalid\share", r"\\no-such.invalid\share\"].map(PathBuf::from));
    }
    for place in places {
        for mode in [DeleteMode::Trash, DeleteMode::Permanent, DeleteMode::Wipe] {
            // The other one is not touched either.
            let file = d.put("a", "x");
            let p = Op::spawn(Job::Delete { paths: vec![file, place.clone()], mode }).wait();
            assert!(p.errors.len() == 1 && p.errors[0].contains("cannot be deleted"), "{p:?}");
            assert_eq!(d.get("a"), "x");
        }
        let p = Op::spawn(copy(&[place], &d.p(""), Exists::Ask, true)).wait();
        assert!(p.errors.len() == 1 && p.errors[0].contains("cannot be deleted"), "{p:?}");
    }
}

fn tree(d: &Dir) -> Vec<PathBuf> {
    d.put("s/dir/имя.txt", "text");
    d.put("s/dir/sub/b.bin", &"0123456789".repeat(100_000));
    d.put("s/c.txt", "c");
    vec![d.p("s/dir"), d.p("s/c.txt")]
}

fn pack(d: &Dir, sources: &[PathBuf], name: &str, options: PackOptions) -> PathBuf {
    let target = d.p(name);
    ok(Op::spawn(Job::Pack {
        sources: sources.to_vec(),
        target: target.clone(),
        prefix: String::new(),
        options,
        moving: false,
    })
    .wait());
    target
}

fn unpack(file: &Path, picks: &[&str], base: &str, dest: PathBuf) -> Job {
    Job::Extract {
        file: file.into(),
        base: base.into(),
        picks: picks.iter().map(|s| s.to_string()).collect(),
        dest,
        exists: Exists::Ask,
    }
}

#[test]
fn archives_round_trip() {
    for ext in archive::PACK_FORMATS.iter().chain(&["tar.bz2"]) {
        let d = Dir::new();
        let sources = tree(&d);
        let file = pack(&d, &sources, &format!("a.{ext}"), PackOptions { level: 1, password: None });
        let idx = archive::index(&file).unwrap();
        let names: Vec<String> = idx.list("dir").iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["sub", "имя.txt"], "{ext}");
        assert_eq!(idx.stats(&[]), (3, 1_000_005), "{ext}");

        ok(Op::spawn(unpack(&file, &[], "", d.p("all"))).wait());
        assert_eq!(d.get("all/dir/имя.txt"), "text", "{ext}");
        assert_eq!(d.get("all/dir/sub/b.bin").len(), 1_000_000, "{ext}");
        ok(Op::spawn(unpack(&file, &["dir/sub"], "dir", d.p("part"))).wait());
        assert!(d.has("part/sub/b.bin") && !d.has("part/имя.txt"), "{ext}");
        assert!(ok(Op::spawn(Job::TestArchives(vec![file])).wait()).report.is_some());
    }
}

#[test]
fn zip_is_edited_in_place() {
    let d = Dir::new();
    let sources = tree(&d);
    let file = pack(&d, &sources, "a.zip", PackOptions::default());
    d.put("s/c.txt", "changed");
    ok(Op::spawn(Job::Pack {
        sources: vec![d.p("s/c.txt")],
        target: file.clone(),
        prefix: "dir".into(),
        options: PackOptions::default(),
        moving: false,
    })
    .wait());
    pack(&d, &[d.p("s/c.txt")], "a.zip", PackOptions::default());
    ok(Op::spawn(Job::DeleteInArchive { file: file.clone(), picks: vec!["dir/sub".into()] }).wait());
    ok(Op::spawn(unpack(&file, &[], "", d.p("out"))).wait());
    assert_eq!(d.get("out/c.txt"), "changed");
    assert_eq!(d.get("out/dir/c.txt"), "changed");
    assert_eq!(d.get("out/dir/имя.txt"), "text");
    assert!(!d.has("out/dir/sub"));
}

#[test]
fn passwords() {
    for ext in ["zip", "7z"] {
        let d = Dir::new();
        let src = d.put("secret.txt", "secret");
        let opt = PackOptions { level: 1, password: Some("пароль".into()) };
        let file = pack(&d, &[src], &format!("a.{ext}"), opt);
        let job = unpack(&file, &[], "", d.p("out"));
        let p = talk(
            job,
            &[Answer::Password("wrong".into()), Answer::Password("пароль".into())],
        );
        ok(p);
        assert_eq!(d.get("out/secret.txt"), "secret", "{ext}");
    }
}

#[test]
fn hostile_archives_stay_inside() {
    let d = Dir::new();
    let mut tar = tar::Builder::new(fs::File::create(d.p("evil.tar")).unwrap());
    for name in ["../escaped", "ok"] {
        let mut h = tar::Header::new_gnu();
        // set_path refuses "..", so the raw field is written.
        h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        h.set_size(1);
        h.set_cksum();
        tar.append(&h, &b"x"[..]).unwrap();
    }
    tar.finish().unwrap();
    drop(tar);
    let p = Op::spawn(unpack(&d.p("evil.tar"), &[], "", d.p("out"))).wait();
    assert_eq!(p.notes.len(), 1);
    assert!(!d.has("escaped") && d.has("out/ok"));
}

#[test]
fn split_combine_checksums() {
    let d = Dir::new();
    let data = "abcdefghij".repeat(1000);
    let f = d.put("f.bin", &data);
    ok(Op::spawn(Job::Split { file: f.clone(), dest: d.p("parts"), part: 3000 }).wait());
    assert!(d.has("parts/f.bin.004") && !d.has("parts/f.bin.005"));
    let join = |to: &str| Job::Combine { first: d.p("parts/f.bin.001"), target: d.p(to) };
    ok(Op::spawn(join("joined")).wait());
    assert_eq!(d.get("joined"), data);
    d.put("parts/f.bin.002", &"x".repeat(3000));
    assert_eq!(Op::spawn(join("bad")).wait().errors.len(), 1);
    assert!(!d.has("bad"));
    // Without the checksum it is told that nobody can know.
    fs::remove_file(d.p("parts/f.bin.crc")).unwrap();
    let p = ok(Op::spawn(join("unknown")).wait());
    assert!(p.notes.len() == 1 && p.notes[0].contains("not verified"), "{p:?}");
    assert_eq!(d.get("unknown").len(), data.len());

    d.put("sums/sub/x.txt", "x");
    d.put("sums/y.txt", "y");
    for algo in Algo::ALL {
        let out = d.p(&format!("sums/all.{}", algo.extension()));
        let sources = vec![d.p("sums/sub"), d.p("sums/y.txt")];
        ok(Op::spawn(Job::Checksum { sources, algo, output: out.clone() }).wait());
        let r = ok(Op::spawn(Job::VerifyChecksum(out.clone())).wait()).report.unwrap();
        assert!(r.starts_with("Correct: 2, Failed: 0"), "{r}");
        d.put("sums/y.txt", "changed");
        let r = Op::spawn(Job::VerifyChecksum(out)).wait().report.unwrap();
        assert!(r.starts_with("Correct: 1, Failed: 1"), "{r}");
        d.put("sums/y.txt", "y");
    }
}

#[test]
fn occupied_space() {
    let d = Dir::new();
    d.put("a/one.txt", "12345");
    d.put("a/b/two.txt", "123");
    let file = d.put("three.txt", "1");
    let p = ok(talk(Job::DirSizes(vec![d.p("a"), file.clone()]), &[]));
    assert_eq!((p.files_done, p.sizes), (3, vec![(d.p("a"), 8), (file, 1)]));
}

#[test]
fn queue_runs_in_order() {
    let d = Dir::new();
    let ops: Vec<Op> = (0..4)
        .map(|i| {
            let f = d.put(&format!("s/{i}"), "x");
            Op::enqueue(copy(&[f], &d.p("t"), Exists::Ask, false))
        })
        .collect();
    for op in &ops {
        ok(op.wait());
    }
    assert!((0..4).all(|i| d.has(&format!("t/{i}"))));
}

#[test]
fn targets_typed_by_user() {
    let d = Dir::new();
    d.put("dir/x", "");
    let base = d.p("");
    assert_eq!(parse_target(&base, "dir", 1), (d.p("dir"), None));
    assert_eq!(parse_target(&base, "dir/new.txt", 1), (d.p("dir"), Some("new.txt".into())));
    assert_eq!(parse_target(&base, "dir/new", 2), (d.p("dir/new"), None));
    assert_eq!(parse_target(&base, "dir/*.*", 2), (d.p("dir"), None));
    assert_eq!(parse_target(&base, "dir/*.bak", 2), (d.p("dir"), Some("*.bak".into())));
    let slash = format!("dir{0}new{0}", std::path::MAIN_SEPARATOR);
    assert_eq!(parse_target(&base, &slash, 1), (d.p("dir/new"), None));
}

/// A part that is missing between others is noticed before anything is written.
#[test]
fn missing_parts_are_told() {
    for (gone, told) in [(vec![2], ".002"), (vec![1], ".001"), (vec![1, 2, 4], ".001–.002, .004")] {
        for crc in [false, true] {
            let d = Dir::new();
            let f = d.put("f.bin", &"abcdefghij".repeat(500));
            ok(Op::spawn(Job::Split { file: f, dest: d.p("parts"), part: 1000 }).wait());
            for n in &gone {
                fs::remove_file(d.p(&format!("parts/f.bin.00{n}"))).unwrap();
            }
            // Not parts of it.
            d.put("parts/f.bin.0007", "x");
            d.put("parts/other.bin.009", "x");
            if !crc {
                fs::remove_file(d.p("parts/f.bin.crc")).unwrap();
            }
            d.put("out/old", "x");
            let p = Op::spawn(Job::Combine { first: d.p("parts/f.bin.001"), target: d.p("out/f.bin") }).wait();
            assert!(p.errors.len() == 1 && p.errors[0].ends_with(&format!("missing: {told}")), "{p:?}");
            assert_eq!(fs::read_dir(d.p("out")).unwrap().count(), 1);
            // What is there already stays.
            let p = Op::spawn(Job::Combine { first: d.p("parts/other.bin.009"), target: d.p("out/old") }).wait();
            assert_eq!((p.errors.len(), d.get("out/old")), (1, "x".into()));
        }
    }
    // The last one is only known by the size.
    let d = Dir::new();
    let f = d.put("f.bin", &"x".repeat(5000));
    ok(Op::spawn(Job::Split { file: f, dest: d.p("parts"), part: 1000 }).wait());
    fs::remove_file(d.p("parts/f.bin.005")).unwrap();
    let p = Op::spawn(Job::Combine { first: d.p("parts/f.bin.001"), target: d.p("f2") }).wait();
    assert!(p.errors.len() == 1 && p.errors[0].contains("size does not match") && !d.has("f2"), "{p:?}");
}

/// The words of the libraries are only the details.
#[test]
fn broken_archives_are_told_in_our_words() {
    for (ext, format) in [("zip", "ZIP"), ("7z", "7z"), ("tar.gz", "TAR"), ("tar", "TAR"), ("gz", "GZ")] {
        let d = Dir::new();
        d.put("s/a", &"some text ".repeat(9000));
        let whole = if ext == "gz" {
            pack(&d, &[d.p("s/a")], "whole.gz", PackOptions::default())
        } else {
            pack(&d, &[d.p("s")], &format!("whole.{ext}"), PackOptions::default())
        };
        let data = fs::read(whole).unwrap();
        let csv = "name,size\n".repeat(200).into_bytes();
        for (what, bytes) in [("csv", &csv[..]), ("half", &data[..data.len() / 2])] {
            let file = d.p(&format!("{what}.{ext}"));
            fs::write(&file, bytes).unwrap();
            d.put("out/s/a", "old");
            let jobs = [
                Job::TestArchives(vec![file.clone()]),
                Job::Extract { file: file.clone(), base: String::new(), picks: vec![], dest: d.p("out"), exists: Exists::Skip },
            ];
            for (i, job) in jobs.into_iter().enumerate() {
                let p = Op::spawn(job).wait();
                // Not every format notices it when nothing is written.
                if i == 1 && what == "half" && p.errors.is_empty() {
                    continue;
                }
                assert_eq!(p.errors.len(), 1, "{ext} {what}: {p:?}");
                let lines: Vec<&str> = p.errors[0].lines().collect();
                assert!(lines[0].contains(&format!("{what}.{ext}: The {format} archive cannot be read.")), "{lines:?}");
                assert!(lines[1].starts_with("Details: "), "{lines:?}");
            }
            assert_eq!(d.get("out/s/a"), "old", "{ext} {what}");
        }
    }
}

/// Times and attributes of a folder with everything in it; read-only files are no
/// obstacle.
#[test]
#[cfg(windows)]
fn attributes_and_times() {
    use commander_core::fs::Times;
    use std::os::windows::fs::MetadataExt;
    let d = Dir::new();
    let f = d.put("dir/sub/a.txt", "x");
    let mut p = fs::metadata(&f).unwrap().permissions();
    p.set_readonly(true);
    fs::set_permissions(&f, p).unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let older = SystemTime::UNIX_EPOCH + Duration::from_secs(900_000_000);
    let run = |change: AttrChange| ok(Op::spawn(Job::Attributes { paths: vec![d.p("dir")], change }).wait());
    let bits = |rel: &str| fs::metadata(d.p(rel)).unwrap().file_attributes() & 0x27;
    let before = bits("dir/sub");

    let times = Times { modified: Some(old), created: Some(older), accessed: None };
    run(AttrChange { set: 0x2, times, recursive: true, only: Only::Files, ..Default::default() });
    let m = fs::metadata(&f).unwrap();
    assert_eq!((m.modified().unwrap(), m.created().unwrap()), (old, older));
    assert_eq!((bits("dir/sub/a.txt"), bits("dir/sub"), bits("dir")), (0x23, before, before));
    assert_ne!(fs::metadata(d.p("dir")).unwrap().modified().unwrap(), old);

    run(AttrChange { clear: 0x3, recursive: true, ..Default::default() });
    assert_eq!(bits("dir/sub/a.txt"), 0x20);
    let times = Times { modified: Some(old), ..Default::default() };
    run(AttrChange { times, recursive: true, only: Only::Folders, ..Default::default() });
    assert_eq!(fs::metadata(d.p("dir")).unwrap().modified().unwrap(), old);
    assert_eq!(fs::metadata(d.p("dir/sub")).unwrap().modified().unwrap(), old);
    // Without the contents only the folder itself is changed.
    run(AttrChange { set: 0x2, ..Default::default() });
    assert_eq!((bits("dir") & 0x2, bits("dir/sub") & 0x2), (0x2, 0));
    run(AttrChange { clear: 0x2, ..Default::default() });
}
