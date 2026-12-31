//! Links inside of folders that are copied, moved, renamed or synchronized. The
//! folder is `L/box` with the data in `L/box/data` and the link `L/box/alias` to it.

use commander_core::sync::{self, Action, Options};
use commander_core::ops::*;
use commander_core::{fsutil, rename, threads};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

struct Lab(tempfile::TempDir);

impl Lab {
    fn new() -> Self {
        let l = Lab(tempfile::tempdir().unwrap());
        l.put("L/box/data/file", "data");
        l.link("L/box/alias", "L/box/data");
        fs::create_dir_all(l.p("R")).unwrap();
        l
    }
    fn p(&self, rel: &str) -> PathBuf {
        // The short names of Windows are no part of these tests.
        let top = fsutil::real_place(self.0.path()).unwrap();
        rel.split('/').filter(|s| !s.is_empty()).fold(top, |p, s| p.join(s))
    }
    fn put(&self, rel: &str, text: &str) {
        fs::create_dir_all(self.p(rel).parent().unwrap()).unwrap();
        fs::write(self.p(rel), text).unwrap();
    }
    fn get(&self, rel: &str) -> String {
        fs::read_to_string(self.p(rel)).unwrap_or_else(|e| format!("<{:?}>", e.kind()))
    }
    fn has(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.p(rel)).is_ok()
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
            assert!(made.status.success(), "{made:?}");
        }
    }
    /// Its kind and its own address are right, and nothing else is behind it.
    fn leads(&self, link: &str, to: &str) {
        let link = self.p(link);
        assert_eq!(fs::read_link(&link).unwrap(), self.p(to), "{link:?}");
        assert_eq!(fsutil::is_junction(&link), cfg!(windows), "{link:?}");
    }
}

fn job(from: &[PathBuf], to: PathBuf, moving: bool) -> Job {
    Job::Copy { sources: from.to_vec(), dest: to, rename: None, exists: Exists::Ask, moving, options: Default::default() }
}

fn talk(job: Job, mut answer: impl FnMut(&Question) -> Answer) -> Progress {
    let op = Op::spawn(job);
    loop {
        let s = op.snapshot();
        if s.phase == Phase::Finished {
            return s;
        }
        if let Some(q) = &s.question {
            op.answer(answer(q));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn clean(p: Progress) {
    assert!(p.errors.is_empty() && p.notes.is_empty() && !p.cancelled && !p.partial, "{p:?}");
}

/// No question, no trouble.
fn quiet(job: Job) {
    clean(talk(job, |q| panic!("{q:?}")));
}

/// The first button.
fn usual(q: &Question) -> Answer {
    if matches!(q, Question::FolderExists { .. }) {
        return Answer::Merge;
    }
    assert!(matches!(q, Question::InnerLinks { .. }), "{q:?}");
    q.buttons().remove(0).1
}

fn with_threads(test: impl Fn()) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    for n in [1, 4] {
        threads::set(n);
        test();
    }
    threads::set(0);
}

#[test]
fn moving_and_renaming_keep_the_connection() {
    with_threads(|| {
        // As a whole, through all files, by a new name and in a group.
        for way in 0..4 {
            let l = Lab::new();
            let new = if way < 2 { "R/box" } else { "L/735" };
            match way {
                0 => quiet(job(&[l.p("L/box")], l.p("R"), true)),
                1 => {
                    l.put("R/box/data/other", "old");
                    clean(talk(job(&[l.p("L/box")], l.p("R"), true), usual));
                }
                2 => quiet(Job::Rename(vec![(l.p("L/box"), l.p("L/735"))])),
                _ => {
                    l.put("L/next/file", "x");
                    l.link("L/next/to-box", "L/box/data");
                    quiet(Job::Rename(vec![(l.p("L/next"), l.p("L/box")), (l.p("L/box"), l.p("L/735"))]));
                    l.leads("L/box/to-box", "L/735/data");
                }
            }
            l.leads(&format!("{new}/alias"), &format!("{new}/data"));
            assert_eq!(l.get(&format!("{new}/alias/file")), "data");
            // What comes to the old place later has nothing to do with it.
            l.put("L/box/data/file", "stranger");
            assert_eq!(l.get(&format!("{new}/alias/file")), "data", "way {way}");
        }
    });
}

#[test]
fn a_copy_is_independent_if_wanted() {
    with_threads(|| {
        for (wanted, target) in [(Answer::ToCopy, "R/box/data"), (Answer::ToOriginal, "L/box/data")] {
            let l = Lab::new();
            l.put("library/file", "library");
            l.link("L/box/lib", "library");
            let mut asked = 0;
            clean(talk(job(&[l.p("L/box")], l.p("R"), false), |q| {
                let Question::InnerLinks { count: 1, outside: 1, sample } = q else { panic!("{q:?}") };
                assert_eq!((&sample.link, &sample.target), (&l.p("L/box/alias"), &l.p("L/box/data")));
                assert_eq!((&sample.new_link, &sample.new_target), (&l.p("R/box/alias"), &l.p("R/box/data")));
                assert!(!l.has("R/box"), "nothing is changed before the answer");
                assert_eq!(q.buttons()[0].1, Answer::ToCopy);
                asked += 1;
                wanted.clone()
            }));
            assert_eq!(asked, 1);
            l.leads("R/box/alias", target);
            l.leads("R/box/lib", "library");
            l.leads("L/box/alias", "L/box/data");
            l.put("R/box/alias/file", "changed");
            let changed = |p: &str| l.get(p) == "changed";
            assert_eq!((changed("R/box/data/file"), changed("L/box/data/file")), (wanted == Answer::ToCopy, wanted != Answer::ToCopy));
        }
        let l = Lab::new();
        assert!(talk(job(&[l.p("L/box")], l.p("R"), false), |_| Answer::Cancel).cancelled);
        assert!(!l.has("R/box"));
    });
}

/// Chains, circles, broken links and those that lead to other places.
#[test]
fn each_link_by_its_own_address() {
    with_threads(|| {
        for moving in [false, true] {
            for merge in [false, true] {
                let l = Lab::new();
                l.put("L/box2/data/file", "neighbour");
                l.link("L/box/other", "L/box2/data");
                l.link("L/box/second", "L/box/data");
                l.link("L/box/deep/chain", "L/box/alias");
                l.link("L/box/deep/loop", "L/box");
                l.link("L/box/broken", "L/box/gone");
                l.link("L/box/through", "L/box/other/sub");
                l.put("L/box2/data/sub/file", "through");
                if merge {
                    l.put("R/box/data/gone/file", "x");
                    l.put("R/box2/data/file", "stranger");
                }
                let p = talk(job(&[l.p("L/box")], l.p("R"), moving), usual);
                clean(p);
                l.leads("R/box/alias", "R/box/data");
                l.leads("R/box/second", "R/box/data");
                l.leads("R/box/deep/chain", "R/box/alias");
                l.leads("R/box/deep/loop", "R/box");
                l.leads("R/box/other", "L/box2/data");
                l.leads("R/box/through", "R/box/other/sub");
                assert_eq!(l.get("R/box/through/file"), "through");
                assert_eq!(l.get("R/box/deep/chain/file"), "data");
                assert_eq!(l.get("R/box/deep/loop/alias/file"), "data");
                // A broken one stays as it was, and nothing is made for it.
                l.leads("R/box/broken", "L/box/gone");
                assert!(!l.has("R/box/gone") && !l.has("L/box/gone"));
                assert_eq!(l.has("L/box"), !moving);
            }
        }
    });
}

#[test]
fn from_one_source_to_another() {
    with_threads(|| {
        for moving in [false, true] {
            let l = Lab::new();
            l.put("L/file", "x");
            l.link("L/out", "L/box/data");
            l.link("L/tools/to-box", "L/box");
            let all = ["L/tools", "L/out", "L/box", "L/file"].map(|p| l.p(p));
            clean(talk(job(&all, l.p("R"), moving), usual));
            l.leads("R/out", "R/box/data");
            l.leads("R/tools/to-box", "R/box");
            l.leads("R/box/alias", "R/box/data");
        }
        // Alone it keeps its address, there is nothing to ask.
        for moving in [false, true] {
            let l = Lab::new();
            quiet(job(&[l.p("L/box/alias")], l.p("R"), moving));
            l.leads("R/alias", "L/box/data");
            quiet(Job::Rename(vec![(l.p("R/alias"), l.p("R/new"))]));
            l.leads("R/new", "L/box/data");
        }
    });
}

/// The folder is reached by another path than the links have.
#[test]
fn another_way_to_the_same_folder() {
    for moving in [false, true] {
        let l = Lab::new();
        l.link("view", "L");
        clean(talk(job(&[l.p("view/box")], l.p("R"), moving), usual));
        l.leads("R/box/alias", "R/box/data");
        assert_eq!(l.has("L/box"), !moving);
    }
}

/// A folder with the same name is no replacement for what was not taken along.
#[test]
fn what_stays_is_not_replaced_by_a_namesake() {
    with_threads(|| {
        for moving in [false, true] {
            let l = Lab::new();
            l.put("stranger/file", "stranger");
            l.link("R/box/data", "stranger");
            let p = talk(job(&[l.p("L/box")], l.p("R"), moving), |q| match q {
                Question::FolderLink { .. } => Answer::Skip,
                q => usual(q),
            });
            assert!(p.partial && p.errors.is_empty() && p.notes.len() == 2, "{p:?}");
            assert!(p.notes.iter().any(|n| n.contains("alias")), "{p:?}");
            l.leads("R/box/alias", "L/box/data");
            assert_eq!((l.get("L/box/data/file"), l.get("stranger/file")), ("data".into(), "stranger".into()));

            // The link has stayed, the data has gone.
            let l = Lab::new();
            l.link("R/box/alias", "R");
            let p = talk(job(&[l.p("L/box")], l.p("R"), moving), |q| match q {
                Question::FileExists { .. } => Answer::Exists(Exists::Skip, false),
                q => usual(q),
            });
            l.leads("R/box/alias", "R");
            l.leads("L/box/alias", "L/box/data");
            assert_eq!((p.partial, p.notes.len()), (moving, moving as usize), "{p:?}");
        }
    });
}

/// A link in the way is asked about before the first file goes.
#[test]
fn stopped_before_anything_has_moved() {
    with_threads(|| {
        for moving in [false, true] {
            let l = Lab::new();
            l.put("L/box/a/plain", "1");
            l.put("L/box/z/sub/new", "2");
            l.put("outside/guard", "x");
            l.link("R/box/z/sub", "outside");
            let p = talk(job(&[l.p("L/box")], l.p("R"), moving), |q| {
                if matches!(q, Question::FolderLink { .. }) { Answer::Cancel } else { usual(q) }
            });
            assert!(p.cancelled && p.report.is_none(), "{p:?}");
            assert!(!l.has("R/box/a") && !l.has("R/box/data") && !l.has("outside/new"));
            assert_eq!((l.get("L/box/a/plain"), l.get("L/box/z/sub/new")), ("1".into(), "2".into()));
        }
    });
}

/// Both places are told, and what has moved is connected.
#[test]
fn stopped_on_the_way() {
    let l = Lab::new();
    l.put("L/last/same", "new");
    l.put("R/last/same", "old");
    let p = talk(job(&[l.p("L/box"), l.p("L/last")], l.p("R"), true), |q| {
        if matches!(q, Question::FileExists { .. }) { Answer::Cancel } else { usual(q) }
    });
    assert!(p.cancelled, "{p:?}");
    let report = p.report.unwrap();
    let lines: Vec<&str> = report.lines().collect();
    let (moved, left) = (l.p("R/box"), l.p("L/last/same"));
    assert_eq!(lines, ["Moved already: 1", moved.to_str().unwrap(), "", "Still in the old place:", left.to_str().unwrap()]);
    l.leads("R/box/alias", "R/box/data");
}

#[test]
fn synchronizing() {
    for wanted in [Answer::ToCopy, Answer::ToOriginal] {
        let l = Lab::new();
        l.put("L/box/new", "x");
        // The data is there already, only the link is missing.
        l.put("R/box/data/file", "data");
        let options = Options { by_content: true, ignore_date: true, ..Default::default() };
        let look = || sync::scan(&l.p("L"), &l.p("R"), &options, None, &Default::default(), &Default::default()).unwrap().items;
        let steps = sync::steps(&l.p("L"), &l.p("R"), &look(), None);
        assert_eq!(steps.len(), 2, "{steps:?}");
        let mut asked = 0;
        clean(talk(Job::Sync { steps, trash: false }, |q| {
            asked += 1;
            assert!(matches!(q, Question::InnerLinks { count: 1, .. }), "{q:?}");
            wanted.clone()
        }));
        assert_eq!(asked, 1);
        l.leads("R/box/alias", if wanted == Answer::ToCopy { "R/box/data" } else { "L/box/data" });
        assert!(look().iter().all(|i| i.action == Action::Equal), "{:?}", look());
    }
}

/// Undoing a group rename brings the addresses back, too.
#[test]
fn renamed_and_back() {
    let l = Lab::new();
    let there = vec![(l.p("L/box"), l.p("L/x"))];
    quiet(Job::Rename(there.clone()));
    l.leads("L/x/alias", "L/x/data");
    quiet(Job::Rename(there.into_iter().map(|(a, b)| (b, a)).collect()));
    l.leads("L/box/alias", "L/box/data");
    // Nothing happens if one of them cannot be renamed.
    l.put("L/second/file", "x");
    l.put("L/taken/file", "x");
    let all = vec![(l.p("L/box"), l.p("L/x")), (l.p("L/second"), l.p("L/taken"))];
    assert_eq!(talk(Job::Rename(all), |q| panic!("{q:?}")).errors.len(), 1);
    l.leads("L/box/alias", "L/box/data");
    assert!(l.has("L/second/file") && !l.has("L/x"));
    assert!(rename::rename_new(&l.p("L/box"), &l.p("L/taken")).is_err());
}

/// Relative links stay relative. Windows may forbid them.
#[test]
fn relative_links() {
    let make = |text: &Path, at: &Path| {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(text, at);
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(text, at)
    };
    for moving in [false, true] {
        let l = Lab::new();
        fs::remove_dir(l.p("L/box/alias")).or_else(|_| fs::remove_file(l.p("L/box/alias"))).unwrap();
        l.put("lib/file", "lib");
        if let Err(e) = make(Path::new("data"), &l.p("L/box/near")) {
            return println!("no right to make links, not checked: {e}");
        }
        let up: PathBuf = ["..", "..", "lib"].iter().collect();
        make(&up, &l.p("L/box/lib")).unwrap();
        make(&l.p("L/box/data"), &l.p("L/box/full")).unwrap();
        fs::create_dir_all(l.p("R/deeper")).unwrap();
        clean(talk(job(&[l.p("L/box")], l.p("R/deeper"), moving), |q| {
            assert!(matches!(q, Question::InnerLinks { count: 1, .. }), "{q:?}");
            Answer::ToCopy
        }));
        let text = |p: &str| fs::read_link(l.p(p)).unwrap();
        assert_eq!(text("R/deeper/box/near"), Path::new("data"));
        assert_eq!(text("R/deeper/box/lib"), Path::new("..").join(&up));
        assert_eq!(text("R/deeper/box/full"), l.p("R/deeper/box/data"));
        assert_eq!((l.get("R/deeper/box/near/file"), l.get("R/deeper/box/lib/file")), ("data".into(), "lib".into()));
    }
}
