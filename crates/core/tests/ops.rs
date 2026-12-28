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
        moving,
    }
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
    ok(talk(job, &[Answer::Exists(Exists::Skip, false)]));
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
        moving,
    };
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
