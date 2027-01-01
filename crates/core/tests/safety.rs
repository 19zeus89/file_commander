//! What must survive when something is replaced, wiped or packed. `outside` is a
//! folder that no operation has been told to change.

use commander_core::archive::{self, PackOptions};
use commander_core::ops::*;
use commander_core::threads;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn p(&self, rel: &str) -> PathBuf {
        rel.split('/').filter(|s| !s.is_empty()).fold(self.0.path().to_path_buf(), |p, s| p.join(s))
    }
    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }
    fn get(&self, rel: &str) -> String {
        fs::read_to_string(self.p(rel)).unwrap_or_else(|e| format!("<{:?}>", e.kind()))
    }
    fn has(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.p(rel)).is_ok()
    }
    fn names(&self, rel: &str) -> Vec<String> {
        let mut all: Vec<_> =
            fs::read_dir(self.p(rel)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }
    /// A link to a folder; a junction on Windows, which needs no privileges.
    fn link(&self, at: &str, to: &str) {
        fs::create_dir_all(self.p(at).parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(self.p(to), self.p(at)).unwrap();
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([self.p(at), self.p(to)])
                .output()
                .unwrap();
            assert!(made.status.success());
        }
    }
    fn unlink(&self, at: &str) {
        if cfg!(windows) { fs::remove_dir(self.p(at)).unwrap() } else { fs::remove_file(self.p(at)).unwrap() }
    }
}

fn copy(from: PathBuf, to: PathBuf, exists: Exists, moving: bool) -> Job {
    Job::Copy { sources: vec![from], dest: to, rename: None, exists, moving, options: Default::default() }
}

fn pack(from: PathBuf, to: PathBuf, moving: bool) -> Job {
    let options = PackOptions { level: 0, password: None, ..Default::default() };
    Job::Pack { sources: vec![from], target: to, prefix: String::new(), options, moving }
}

fn unpack(file: PathBuf, to: PathBuf, exists: Exists) -> Job {
    Job::Extract { file, base: String::new(), picks: vec![], dest: to, exists, moving: false }
}

/// Runs a job; the function answers its questions.
fn talk(job: Job, mut answer: impl FnMut(&Question) -> Answer) -> Progress {
    let op = Op::spawn(job);
    let start = Instant::now();
    loop {
        let s = op.snapshot();
        assert!(start.elapsed() < Duration::from_secs(60), "{s:?}");
        match s.question {
            Some(q) => {
                op.answer(answer(&q));
                std::thread::sleep(Duration::from_millis(2));
            }
            None if s.phase == Phase::Finished => return s,
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn quiet(job: Job) -> Progress {
    let p = talk(job, |q| panic!("{q:?}"));
    assert!(p.errors.is_empty() && !p.cancelled, "{p:?}");
    p
}

/// The number of threads belongs to the whole program.
fn with_threads(test: impl Fn()) {
    static ONE: Mutex<()> = Mutex::new(());
    let _turn = ONE.lock().unwrap_or_else(|e| e.into_inner());
    for n in [1, 0] {
        threads::set(n);
        test();
    }
}

/// Large enough to be stopped on the way.
fn large(d: &Dir, rel: &str) -> PathBuf {
    let p = d.put(rel, "");
    fs::File::options().write(true).open(&p).unwrap().set_len(3 << 30).unwrap();
    p
}

// ------------------------------------------------------------ R-01

#[test]
fn a_cancelled_replacement_keeps_the_old_file() {
    let d = Dir::new();
    let big = large(&d, "s/big");
    let mut places = vec![(tempfile::tempdir_in(d.p("")).unwrap(), false)];
    // Only to another volume a move is more than a renaming.
    if let Ok(other) = std::env::var("COMMANDER_OTHER_DRIVE") {
        places.push((tempfile::tempdir_in(other).unwrap(), true));
    }
    for (place, moving) in places {
        let old = place.path().join("big");
        fs::write(&old, "old").unwrap();
        let op = Op::spawn(copy(big.clone(), place.path().into(), Exists::Overwrite, moving));
        while op.snapshot().bytes_done == 0 && !op.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        op.cancel();
        assert!(op.wait().cancelled, "moving: {moving}");
        assert_eq!(fs::read_to_string(&old).unwrap(), "old");
        assert_eq!(fs::read_dir(place.path()).unwrap().count(), 1);
        assert_eq!(fs::metadata(&big).unwrap().len(), 3 << 30);
    }
    // Without an old one nothing is left.
    let op = Op::spawn(copy(big, d.p("u"), Exists::Ask, false));
    while op.snapshot().bytes_done == 0 && !op.is_finished() {
        std::thread::sleep(Duration::from_millis(1));
    }
    op.cancel();
    assert!(op.wait().cancelled && d.names("u").is_empty());
}

#[test]
fn a_damaged_archive_keeps_the_old_file() {
    for ext in ["zip", "7z", "tar.gz"] {
        let d = Dir::new();
        let text: String = (0..60_000).map(|i| format!("{} ", i * 7919 % 10007)).collect();
        d.put("s/file", &text);
        let file = d.p(&format!("a.{ext}"));
        quiet(pack(d.p("s/file"), file.clone(), false));
        d.put("t/file", "old");
        quiet(unpack(file.clone(), d.p("t"), Exists::Overwrite));
        assert!(d.get("t/file") == text && d.names("t") == ["file"], "{ext}");
        let mut bytes = fs::read(&file).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..middle + 40].fill(0x55);
        // Another name, because the contents of an archive are remembered.
        let broken = d.p(&format!("b.{ext}"));
        fs::write(&broken, bytes).unwrap();
        d.put("t/file", "old");
        let p = talk(unpack(broken, d.p("t"), Exists::Overwrite), |_| Answer::Skip);
        assert!(!p.errors.is_empty(), "{ext}");
        // Only the last bytes of a tar.gz tell that it is damaged.
        if ext != "tar.gz" {
            assert_eq!((d.get("t/file"), d.names("t")), ("old".into(), vec!["file".into()]), "{ext}");
        }
    }
}

/// Somebody else has written to the file while the new one was on its way.
#[test]
fn a_file_changed_in_the_meantime_is_asked_about() {
    let d = Dir::new();
    d.put("s/a", "new");
    d.put("t/a", "old");
    let mut asked = 0;
    let p = talk(copy(d.p("s/a"), d.p("t"), Exists::Ask, false), |q| {
        assert!(matches!(q, Question::FileExists { .. }), "{q:?}");
        asked += 1;
        if asked == 1 {
            d.put("t/a", "written by somebody else");
            Answer::Exists(Exists::Overwrite, false)
        } else {
            Answer::Exists(Exists::Skip, false)
        }
    });
    assert!(asked == 2 && p.errors.is_empty(), "{p:?}");
    assert_eq!((d.get("t/a"), d.names("t")), ("written by somebody else".into(), vec!["a".into()]));
}

/// The same if the new contents have the size and the date of the old ones.
#[test]
fn other_contents_under_the_old_date_are_asked_about() {
    for moving in [false, true] {
        let d = Dir::new();
        d.put("s/a", "NEW1");
        let old = d.put("t/a", "OLD1");
        let before = std::time::SystemTime::now() - Duration::from_secs(3600);
        commander_core::fs::set_modified(&old, before).unwrap();
        let (mut asked, mut answers) = (0, [Exists::Overwrite, Exists::Skip].into_iter());
        let p = talk(copy(d.p("s/a"), d.p("t"), Exists::Ask, moving), |q| {
            let told = (asked == 1).then_some(Since::Answer);
            assert!(matches!(q, Question::FileExists { since, .. } if *since == told), "{q:?}");
            asked += 1;
            if asked == 1 {
                let time = fs::metadata(&old).unwrap().modified().unwrap();
                fs::write(&old, "EDIT").unwrap();
                commander_core::fs::set_modified(&old, time).unwrap();
                assert_eq!(fs::metadata(&old).unwrap().modified().unwrap(), time);
            }
            Answer::Exists(answers.next().unwrap(), false)
        });
        assert!(asked == 2 && p.errors.is_empty(), "{asked} {p:?}");
        assert_eq!((d.get("t/a"), d.get("s/a"), d.names("t")), ("EDIT".into(), "NEW1".into(), vec!["a".into()]));
    }
}

/// A link does not take the place of another file than the user has seen, either.
#[test]
fn a_link_replaces_only_what_was_seen() {
    for moving in [false, true] {
        let d = Dir::new();
        d.put("outside/inner", "x");
        fs::create_dir_all(d.p("s")).unwrap();
        d.link("s/a", "outside");
        d.put("t/a", "OLD1");
        let mut asked = 0;
        let p = talk(copy(d.p("s/a"), d.p("t"), Exists::Ask, moving), |q| {
            asked += 1;
            if asked == 1 {
                d.put("t/a", "EDIT");
            }
            match q {
                Question::OtherThing { .. } if asked == 1 => Answer::Replace,
                _ if asked == 1 => Answer::Exists(Exists::Overwrite, false),
                _ => Answer::Skip,
            }
        });
        assert!(asked == 2 && p.errors.is_empty(), "{asked} {p:?}");
        assert_eq!((d.get("t/a"), d.has("s/a")), ("EDIT".into(), true));
    }
}

/// The recycle bin is not asked about what is not there, and the user gets a message
/// in plain words.
#[test]
fn a_missing_file_is_told_in_plain_words() {
    let d = Dir::new();
    let mut told = String::new();
    let p = talk(Job::Delete { paths: vec![d.p("gone")], mode: DeleteMode::Trash }, |q| {
        told = q.text();
        Answer::Skip
    });
    assert_eq!(p.errors.len(), 1, "{p:?}");
    for text in [&told, &p.errors[0]] {
        assert!(!text.contains("trash") && !text.contains("description"), "{text}");
    }
}

#[test]
fn replaced_files_are_complete() {
    let d = Dir::new();
    d.put("s/Name.txt", "new");
    let old = d.put("t/Name.txt", "old");
    // Another name of the old file keeps the old contents.
    fs::hard_link(&old, d.p("other")).unwrap();
    let mut rights = fs::metadata(&old).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&old, rights).unwrap();
    quiet(copy(d.p("s/Name.txt"), d.p("t"), Exists::Overwrite, false));
    assert_eq!((d.get("t/Name.txt"), d.get("other")), ("new".into(), "old".into()));
    assert_eq!(d.names("t"), ["Name.txt"]);
}

/// Who may read the file does not change because its contents do.
#[cfg(windows)]
#[test]
fn rights_stay() {
    let d = Dir::new();
    d.put("s/a", "new");
    let old = d.put("t/a", "old");
    let icacls = |args: &[&str]| {
        let o = std::process::Command::new("icacls").arg(&old).args(args).output().unwrap();
        assert!(o.status.success());
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    // Guests by their number: the name depends on the language of Windows.
    icacls(&["/grant", "*S-1-5-32-546:(R)"]);
    let before = icacls(&[]);
    quiet(copy(d.p("s/a"), d.p("t"), Exists::Overwrite, false));
    assert_eq!((d.get("t/a"), icacls(&[])), ("new".into(), before));
    icacls(&["/inheritance:d"]);
    let before = icacls(&[]);
    quiet(copy(d.p("s/a"), d.p("t"), Exists::Overwrite, false));
    assert_eq!(icacls(&[]), before);
}

#[cfg(windows)]
#[test]
fn a_busy_target_is_told_before_copying() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = Dir::new();
    d.put("s/a", "new");
    let old = d.put("t/a", "old");
    let hold = fs::File::options().read(true).share_mode(1).open(&old).unwrap();
    let mut hold = Some(hold);
    let p = talk(copy(d.p("s/a"), d.p("t"), Exists::Overwrite, false), |q| {
        assert!(matches!(q, Question::Error { .. }), "{q:?}");
        assert_eq!(d.names("t"), ["a"]);
        hold.take();
        Answer::Retry
    });
    assert!(p.errors.is_empty(), "{p:?}");
    assert_eq!(d.get("t/a"), "new");
}

/// Two operations add to one archive.
#[test]
fn two_operations_pack_into_one_archive() {
    let d = Dir::new();
    for n in 0..40 {
        d.put(&format!("a/{n}"), &"one ".repeat(20_000));
        d.put(&format!("b/{n}"), &"two ".repeat(20_000));
    }
    d.put("old", "old");
    quiet(pack(d.p("old"), d.p("t.zip"), false));
    let ops = ["a", "b"].map(|n| Op::spawn(pack(d.p(n), d.p("t.zip"), false)));
    for op in ops {
        let p = op.wait();
        assert!(p.errors.is_empty(), "{p:?}");
    }
    let mut all = listed(&d.p("t.zip"), "");
    all.sort();
    assert_eq!(all, ["a", "b", "old"]);
    assert_eq!((listed(&d.p("t.zip"), "a").len(), listed(&d.p("t.zip"), "b").len()), (40, 40));
    quiet(Job::TestArchives(vec![d.p("t.zip")]));
    fs::remove_file(d.p("t.zip")).unwrap();
    assert_eq!(d.names(""), ["a", "b", "old"], "nothing is left");
}

/// The editor: the file stays the same one, and nothing is left beside it.
#[test]
fn edited_files() {
    let d = Dir::new();
    let file = d.put("t/a", "old");
    fs::hard_link(&file, d.p("other")).unwrap();
    commander_core::fsutil::save(&file, b"new").unwrap();
    commander_core::fsutil::save(&d.p("t/b"), b"first").unwrap();
    assert_eq!((d.get("other"), d.get("t/b"), d.names("t").len()), ("new".into(), "first".into(), 2));
    let mut rights = fs::metadata(&file).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&file, rights).unwrap();
    assert!(commander_core::fsutil::save(&file, b"never").is_err());
    assert_eq!((d.get("t/a"), d.names("t").len()), ("new".into(), 2));
}

// ------------------------------------------------------------ R-02

#[test]
fn nothing_goes_through_a_link_unasked() {
    with_threads(|| {
        for nested in [false, true] {
            for moving in [false, true] {
                let d = Dir::new();
                let x = if nested { "dir/x" } else { "x" };
                let top = if nested { "dir" } else { "x" };
                let set = || {
                    d.put(&format!("s/{x}/same"), "new");
                    d.put(&format!("s/{x}/sub/deep"), "new");
                };
                set();
                d.put("outside/same", "guard");
                d.link(&format!("t/{x}"), "outside");
                let run = |answer: Answer| {
                    talk(copy(d.p(&format!("s/{top}")), d.p("t"), Exists::Overwrite, moving), |q| {
                        assert!(matches!(q, Question::FolderLink { .. }), "{q:?}");
                        answer.clone()
                    })
                };
                run(Answer::Skip);
                assert_eq!((d.names("outside"), d.get("outside/same")), (vec!["same".into()], "guard".into()));
                assert!(d.has(&format!("s/{x}/sub/deep")), "skipped, so it stays");
                assert!(run(Answer::Cancel).cancelled);
                // Another name.
                assert!(run(Answer::Rename("y".into())).errors.is_empty());
                let y = if nested { "t/dir/y" } else { "t/y" };
                assert_eq!((d.get(&format!("{y}/same")), d.get("outside/same")), ("new".into(), "guard".into()));
                // Allowed.
                set();
                let p = run(Answer::Contents);
                assert!(p.errors.is_empty(), "{p:?}");
                assert_eq!((d.get("outside/same"), d.get("outside/sub/deep")), ("new".into(), "new".into()));
                assert!(fs::read_link(d.p(&format!("t/{x}"))).is_ok());
                assert_eq!(d.has(&format!("s/{x}")), !moving);
            }
        }
    });
}

#[test]
fn a_link_that_changes_is_asked_about_again() {
    let d = Dir::new();
    d.put("s/x/same", "new");
    d.put("outside/same", "guard");
    d.put("second/same", "guard");
    d.link("t/x", "outside");
    let mut asked = 0;
    talk(copy(d.p("s/x"), d.p("t"), Exists::Overwrite, false), |_| {
        asked += 1;
        if asked == 1 {
            d.unlink("t/x");
            d.link("t/x", "second");
            return Answer::Contents;
        }
        Answer::Skip
    });
    assert_eq!((asked, d.get("outside/same"), d.get("second/same")), (2, "guard".into(), "guard".into()));
}

/// The link leads back to what is copied.
#[test]
fn a_link_to_the_source_is_refused() {
    let d = Dir::new();
    d.put("s/x/a", "precious");
    d.link("t/x", "s/x");
    d.link("u/x", "s/x/in");
    fs::create_dir_all(d.p("s/x/in")).unwrap();
    for (to, moving) in [("t", false), ("t", true), ("u", false), ("u", true)] {
        let p = talk(copy(d.p("s/x"), d.p(to), Exists::Overwrite, moving), |_| Answer::Contents);
        assert_eq!(p.errors.len(), 1, "{p:?}");
        assert_eq!((d.get("s/x/a"), d.names("s/x")), ("precious".into(), vec!["a".into(), "in".into()]));
    }
}

#[test]
fn extracting_stays_in_the_folder() {
    for ext in ["zip", "7z", "tar"] {
        let d = Dir::new();
        d.put("s/x/same", "new");
        d.put("s/x/sub/deep", "new");
        d.put("s/plain", "new");
        let file = d.p(&format!("a.{ext}"));
        quiet(pack(d.p("s"), file.clone(), false));
        d.put("outside/same", "guard");
        d.link("t/s/x", "outside");
        let p = talk(unpack(file, d.p("t"), Exists::Overwrite), |q| panic!("{q:?}"));
        assert_eq!((d.names("outside"), d.get("outside/same")), (vec!["same".into()], "guard".into()), "{ext}");
        assert_eq!((p.errors.len(), d.get("t/s/plain")), (1, "new".into()), "{ext}: {p:?}");
        // The folder itself may be a link: the user has chosen it.
        d.link("chosen", "u");
        fs::create_dir_all(d.p("u")).unwrap();
        quiet(unpack(d.p(&format!("a.{ext}")), d.p("chosen"), Exists::Overwrite));
        assert_eq!(d.get("u/s/x/sub/deep"), "new", "{ext}");
    }
}

/// A folder has become a link after the comparison.
#[test]
fn synchronizing_stays_in_the_folder() {
    let d = Dir::new();
    d.put("l/x/a", "new");
    d.put("outside/a", "guard");
    d.put("outside/b", "guard");
    d.link("r/x", "outside");
    let (root, x) = (d.p("r"), d.p("r/x"));
    let steps = vec![
        SyncStep::Copy { from: d.p("l/x/a"), to: x.join("a"), root: root.clone(), from_seen: None, to_seen: None },
        SyncStep::Delete { path: x.join("b"), root, seen: None, other: None },
    ];
    let p = talk(Job::Sync { steps, trash: false }, |q| panic!("{q:?}"));
    assert_eq!(p.errors.len(), 2, "{p:?}");
    assert_eq!((d.get("outside/a"), d.get("outside/b")), ("guard".into(), "guard".into()));
}

// ------------------------------------------------------------ R-03

#[test]
fn wiping_leaves_other_names_alone() {
    with_threads(|| {
        for (answer, kept) in [(Answer::SkipAll, true), (Answer::NameOnlyAll, false)] {
            let d = Dir::new();
            // Some names are in the folder, one is not.
            for i in 0..40 {
                let file = d.put(&format!("outside/{i}"), "precious");
                fs::hard_link(&file, d.p("outside").join(format!("{i}b"))).unwrap();
                d.put(&format!("s/own{i}"), "secret");
                for sub in ["a", "b"] {
                    fs::create_dir_all(d.p("s").join(sub)).unwrap();
                    fs::hard_link(&file, d.p("s").join(sub).join(i.to_string())).unwrap();
                }
            }
            // All names are in the folder: still nobody is told that it is wiped.
            let both = d.put("s/one", "both");
            fs::hard_link(both, d.p("s/two")).unwrap();
            let p = talk(Job::Delete { paths: vec![d.p("s")], mode: DeleteMode::Wipe }, |q| {
                assert!(matches!(q, Question::OtherNames { .. }), "{q:?}");
                answer.clone()
            });
            assert!(p.errors.is_empty() && !p.notes.is_empty() && p.partial, "{p:?}");
            // 80 names of files outside and the two of one file inside.
            assert!(p.notes.iter().any(|n| n.contains("40") && n.contains("82")), "{:?}", p.notes.last());
            for i in 0..40 {
                assert_eq!(d.get(&format!("outside/{i}")), "precious");
                assert_eq!(d.has(&format!("s/a/{i}")), kept);
                assert!(!d.has(&format!("s/own{i}")));
            }
            assert_eq!(d.has("s"), kept);
            if kept {
                assert_eq!((d.get("s/one"), d.get("s/two")), ("both".into(), "both".into()));
            }
        }
    });
}

#[test]
fn deleting_one_name_changes_nothing_else() {
    let d = Dir::new();
    let file = d.put("outside/file", "precious");
    let mut rights = fs::metadata(&file).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&file, rights).unwrap();
    for mode in [DeleteMode::Permanent, DeleteMode::Wipe] {
        fs::create_dir_all(d.p("s")).unwrap();
        fs::hard_link(&file, d.p("s/file")).unwrap();
        let p = talk(Job::Delete { paths: vec![d.p("s")], mode }, |_| Answer::NameOnly);
        assert!(p.errors.is_empty() && !d.has("s"), "{p:?}");
        assert_eq!(d.get("outside/file"), "precious");
        assert!(fs::metadata(&file).unwrap().permissions().readonly(), "{mode:?}");
    }
}

// ------------------------------------------------------------ R-04

fn listed(file: &Path, inner: &str) -> Vec<String> {
    archive::index(file).unwrap().list(inner).iter().map(|e| e.name.clone()).collect()
}

#[test]
fn links_are_packed_as_the_user_wants() {
    for ext in ["zip", "7z", "tar", "tar.gz", "tar.xz", "tar.zst"] {
        let d = Dir::new();
        d.put("outside/inner.txt", "x");
        d.put("outside/deep/deeper/leaf.md", "y");
        d.put("s/own", "z");
        fs::create_dir_all(d.p("s/empty")).unwrap();
        d.link("s/link", "outside");
        let run = |name: &str, from: &str, answer: Answer| {
            let mut asked = 0;
            let p = talk(pack(d.p(from), d.p(&format!("{name}.{ext}")), false), |q| {
                assert!(matches!(q, Question::PackLink { outside: true, .. }), "{q:?}");
                asked += 1;
                answer.clone()
            });
            assert!(p.errors.is_empty() && (asked == 1 || p.cancelled), "{ext}: {p:?}");
            p
        };
        assert!(!run("with", "s", Answer::Contents).partial);
        quiet(unpack(d.p(&format!("with.{ext}")), d.p("t"), Exists::Ask));
        assert_eq!((d.get("t/s/link/inner.txt"), d.get("t/s/link/deep/deeper/leaf.md")), ("x".into(), "y".into()));
        assert_eq!((d.get("t/s/own"), d.names("t/s/empty").len()), ("z".into(), 0), "{ext}");
        // The link alone.
        run("alone", "s/link", Answer::Contents);
        assert_eq!(listed(&d.p(&format!("alone.{ext}")), "link"), ["deep", "inner.txt"], "{ext}");
        let p = run("without", "s", Answer::Skip);
        assert!(p.partial && p.notes.iter().any(|n| n.contains("link")), "{p:?}");
        assert_eq!(listed(&d.p(&format!("without.{ext}")), "s"), ["empty", "own"], "{ext}");
        assert!(run("never", "s", Answer::Cancel).cancelled && !d.has(&format!("never.{ext}")));
    }
}

#[test]
fn packed_links_and_what_is_deleted_then() {
    let d = Dir::new();
    d.put("outside/inner.txt", "x");
    d.put("s/own", "z");
    d.link("s/link", "outside");
    let p = talk(pack(d.p("s"), d.p("a.zip"), true), |_| Answer::Skip);
    assert!(p.partial && d.has("s/own") && d.has("s/link"), "not all of it is in the archive");
    talk(pack(d.p("s"), d.p("b.zip"), true), |_| Answer::Contents);
    assert!(!d.has("s"));
    assert_eq!(d.get("outside/inner.txt"), "x");
}

#[test]
fn packing_does_not_go_round() {
    let d = Dir::new();
    d.put("s/a/file", "1");
    d.put("s/b/file", "2");
    d.link("s/a/up", "s");
    d.link("s/a/b", "s/b");
    d.link("s/b/a", "s/a");
    d.link("s/broken", "nowhere");
    let p = talk(pack(d.p("s"), d.p("a.zip"), false), |q| {
        assert!(matches!(q, Question::PackLink { outside: false, .. }), "{q:?}");
        Answer::Contents
    });
    assert!(p.partial && !p.errors.is_empty(), "{p:?}");
    let file = d.p("a.zip");
    assert_eq!((listed(&file, "s/a/b"), listed(&file, "s/b/a")), (vec!["file".to_string()], vec!["file".to_string()]));
}

// ------------------------------------------------------------ Several operations

#[test]
fn two_operations_write_one_file() {
    let d = Dir::new();
    let sizes = [3 << 20, 5 << 20];
    for (i, size) in sizes.iter().enumerate() {
        for n in 0..12 {
            let p = d.put(&format!("s{i}/f{n}"), "");
            fs::write(p, vec![i as u8 + 1; *size]).unwrap();
        }
    }
    for round in 0..3 {
        // The same folder under another name.
        fs::create_dir_all(d.p("t")).unwrap();
        if round == 0 {
            d.link("other", "t");
        }
        let all: Vec<PathBuf> = (0..12).map(|n| d.p(&format!("s0/f{n}"))).collect();
        let more = (0..12).map(|n| d.p(&format!("s1/f{n}"))).collect();
        let job = |sources, dest| Job::Copy { sources, dest, rename: None, exists: Exists::Overwrite, moving: false, options: Default::default() };
        let ops = [Op::spawn(job(all, d.p("t"))), Op::spawn(job(more, d.p("other")))];
        for op in ops {
            let p = op.wait();
            assert!(p.errors.is_empty(), "{p:?}");
        }
        assert_eq!(d.names("t").len(), 12);
        for n in 0..12 {
            let data = fs::read(d.p(&format!("t/f{n}"))).unwrap();
            assert_eq!(data.len(), sizes[data[0] as usize - 1]);
            assert!(data.iter().all(|b| *b == data[0]));
        }
    }
}
