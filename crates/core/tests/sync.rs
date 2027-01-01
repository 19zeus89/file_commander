//! Two folders are compared, synchronised and compared again.

use commander_core::ops::{Answer, Exists, Job, Op, Phase, Progress, Question, Since, SyncStep};
use commander_core::sync::{self, Action, Base, Direction, Item, Note, Options, Scan};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        let d = Dir(tempfile::tempdir().unwrap());
        for s in ["l", "r"] {
            fs::create_dir_all(d.p(s)).unwrap();
        }
        d
    }
    fn p(&self, s: &str) -> PathBuf {
        s.split('/').fold(self.0.path().to_path_buf(), |p, n| p.join(n))
    }
    /// `age` in minutes.
    fn put(&self, name: &str, text: &str, age: u64) {
        let p = self.p(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::options().write(true).open(p).unwrap().set_modified(start - Duration::from_secs(age * 60)).unwrap();
    }
    fn get(&self, name: &str) -> String {
        fs::read_to_string(self.p(name)).unwrap_or_else(|e| format!("({:?})", e.kind()))
    }
    fn scan(&self, opt: &Options, base: Option<&Base>) -> Scan {
        sync::scan(&self.p("l"), &self.p("r"), opt, base, &Default::default(), &Default::default()).unwrap()
    }
    fn steps(&self, items: &[Item], only: Option<&HashSet<usize>>) -> Vec<SyncStep> {
        sync::steps(&self.p("l"), &self.p("r"), items, only)
    }
    /// What is not equal.
    fn rest(&self, opt: &Options, base: Option<&Base>) -> Vec<(String, Action, Note)> {
        let all = self.scan(opt, base).items.into_iter().filter(|i| i.action != Action::Equal);
        all.map(|i| (i.rel.to_string_lossy().replace('\\', "/"), i.action, i.note)).collect()
    }
}

/// Runs it and answers the questions, all answers have to be needed.
fn run(steps: Vec<SyncStep>, answers: &[Answer]) -> Progress {
    let op = Op::spawn(Job::Sync { steps, trash: false });
    let mut answers = answers.iter();
    loop {
        let s = op.snapshot();
        if s.phase == Phase::Finished {
            assert!(answers.next().is_none(), "not all answers were needed: {s:?}");
            return s;
        }
        if let Some(q) = s.question {
            assert!(!matches!(q, Question::Error { .. }), "{q:?}");
            op.answer(answers.next().unwrap_or_else(|| panic!("{q:?}")).clone());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn clean(p: &Progress) {
    assert!(p.errors.is_empty() && p.notes.is_empty() && !p.cancelled, "{p:?}");
}

fn mirror(direction: Direction) -> Options {
    Options { direction, delete: true, by_content: true, ..Default::default() }
}

fn fill(d: &Dir) {
    d.put("l/same", "1", 0);
    d.put("r/same", "1", 0);
    d.put("l/new", "new", 0);
    d.put("r/new", "old one", 9);
    d.put("l/a/b/file", "x", 5);
    d.put("r/gone/deep/file", "x", 5);
    d.put("r/.hidden", "x", 5);
    fs::create_dir_all(d.p("l/empty")).unwrap();
    fs::create_dir_all(d.p("r/void/void")).unwrap();
}

#[test]
fn a_mirror_leaves_nothing_to_do() {
    for (direction, l, r) in [(Direction::ToRight, "l", "r"), (Direction::ToLeft, "r", "l")] {
        let d = Dir::new();
        fill(&d);
        if direction == Direction::ToLeft {
            for (a, b) in [("l", "x"), ("r", "l"), ("x", "r")] {
                fs::rename(d.p(a), d.p(b)).unwrap();
            }
        }
        let opt = mirror(direction);
        clean(&run(d.steps(&d.scan(&opt, None).items, None), &[]));
        assert_eq!(d.rest(&opt, None), [], "{direction:?}");
        let _ = l;
        assert_eq!((d.get(&format!("{r}/new")), d.get(&format!("{r}/a/b/file"))), ("new".into(), "x".into()));
        assert!(d.p(r).join("empty").is_dir() && !d.p(r).join("gone").exists() && !d.p(r).join("void").exists());
        // The date of a copied folder is the one of the original.
        let time = |s: &str| fs::metadata(d.p(s).join("empty")).unwrap().modified().unwrap();
        assert_eq!(time("l"), time("r"));
    }
}

#[test]
fn an_update_shows_what_it_leaves() {
    let d = Dir::new();
    fill(&d);
    d.put("l/older", "22", 9);
    d.put("r/older", "1", 0);
    let opt = Options { direction: Direction::ToRight, ..Default::default() };
    clean(&run(d.steps(&d.scan(&opt, None).items, None), &[]));
    let rest = d.rest(&opt, None);
    let conflicts: Vec<_> = rest.iter().filter(|r| r.1 != Action::Skip).cloned().collect();
    assert_eq!(conflicts, [("older".into(), Action::Conflict, Note::TargetNewer)]);
    let skipped: Vec<&str> = rest.iter().filter(|r| r.1 == Action::Skip).map(|r| &*r.0).collect();
    assert_eq!(skipped, [".hidden", "gone", "gone/deep", "gone/deep/file", "void", "void/void"]);
    assert_eq!(d.get("r/older"), "1");
}

/// Both ways, and the second time only what has changed.
#[test]
fn both_ways_twice() {
    let d = Dir::new();
    fill(&d);
    let opt = Options { newer: true, ..Default::default() };
    let mut base = Base::default();
    clean(&run(d.steps(&d.scan(&opt, None).items, None), &[]));
    let after = d.scan(&opt, None);
    assert!(after.items.iter().all(|i| i.action == Action::Equal), "{after:?}");
    base.learn(&d.p("l"), &d.p("r"), &after);
    fs::remove_dir_all(d.p("l/gone")).unwrap();
    d.put("r/new", "an old version again", 99);
    let opt = Options { delete: true, ..Default::default() };
    clean(&run(d.steps(&d.scan(&opt, Some(&base)).items, None), &[]));
    assert_eq!((d.get("l/new"), d.p("r/gone").exists()), ("an old version again".into(), false));
    assert_eq!(d.rest(&opt, Some(&base)), []);
}

#[test]
fn only_the_marked_ones() {
    let d = Dir::new();
    fill(&d);
    let opt = mirror(Direction::ToRight);
    let items = d.scan(&opt, None).items;
    let one = items.iter().position(|i| i.rel.ends_with("new")).unwrap();
    clean(&run(d.steps(&items, Some(&HashSet::from([one]))), &[]));
    assert_eq!((d.get("r/new"), d.get("r/gone/deep/file")), ("new".into(), "x".into()));
    assert!(!d.p("r/a").exists());
}

/// Each file is looked at once more, right before something happens to it.
#[test]
fn changes_after_the_comparison() {
    let d = Dir::new();
    d.put("l/source", "1", 0);
    d.put("l/target", "new", 0);
    d.put("r/target", "old", 9);
    d.put("l/came", "new", 0);
    d.put("r/changed", "1", 0);
    d.put("r/back", "1", 0);
    d.put("r/full/x", "1", 0);
    let items = d.scan(&mirror(Direction::ToRight), None).items;
    d.put("l/source", "22", 0);
    d.put("r/target", "somebody else", 0);
    d.put("r/came", "somebody else", 0);
    d.put("r/changed", "22", 0);
    d.put("l/back", "1", 0);
    d.put("r/full/y", "1", 0);
    // The two that are replaced or have come are asked about.
    let p = run(d.steps(&items, None), &[Answer::Skip, Answer::Skip]);
    assert_eq!((p.errors.len(), p.notes.len()), (3, 1), "{p:?}");
    assert!(!d.p("r/source").exists() && !d.p("r/full/x").exists());
    let kept = ["target", "came", "changed", "back", "full/y"].map(|n| d.get(&format!("r/{n}")));
    assert_eq!(kept, ["somebody else", "somebody else", "22", "1", "1"]);
}

/// The disk of the source is pulled out: nothing goes on the other side.
/// Other contents of the same size, and the old date.
fn edit(p: &std::path::Path, text: &str) {
    let time = fs::metadata(p).unwrap().modified().unwrap();
    assert_eq!(fs::read(p).unwrap().len(), text.len());
    fs::write(p, text).unwrap();
    commander_core::fs::set_modified(p, time).unwrap();
    assert_eq!(fs::metadata(p).unwrap().modified().unwrap(), time);
}

/// The plan is for what was there, whatever a file looks like from outside.
#[test]
fn other_contents_under_the_old_date_are_not_replaced() {
    for by_content in [false, true] {
        for (action, source, target) in [(Action::ToRight, "l/f", "r/f"), (Action::ToLeft, "r/f", "l/f")] {
            for answer in [Exists::Skip, Exists::Overwrite] {
                let d = Dir::new();
                d.put(source, "NEW1", 0);
                d.put(target, "BASE", 9);
                let opt = Options { by_content, ..Default::default() };
                let mut items = d.scan(&opt, None).items;
                assert!(items[0].set(action));
                edit(&d.p(target), "EDIT");
                let op = Op::spawn(Job::Sync { steps: d.steps(&items, None), trash: false });
                let q = loop {
                    let s = op.snapshot();
                    assert!(s.phase != Phase::Finished, "{s:?}");
                    if let Some(q) = s.question {
                        break q;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                assert!(matches!(&q, Question::FileExists { since: Some(Since::Comparison), .. }), "{q:?}");
                assert_eq!(d.get(target), "EDIT");
                op.answer(Answer::Exists(answer, false));
                clean(&op.wait());
                assert_eq!(d.get(target), if answer == Exists::Skip { "EDIT" } else { "NEW1" });
                assert_eq!(d.get(source), "NEW1");
            }
        }
    }
}

/// A source that is not the same any more is not copied, and nothing that has changed is
/// deleted. What has not changed needs no question.
#[test]
fn nothing_else_happens_to_changed_files() {
    for right in [true, false] {
        let (here, there) = if right { ("l", "r") } else { ("r", "l") };
        let d = Dir::new();
        for name in ["edited", "kept"] {
            d.put(&format!("{here}/{name}"), "NEW1", 0);
            d.put(&format!("{there}/{name}"), "BASE", 9);
            d.put(&format!("{there}/only {name}"), "LAST", 9);
        }
        let items = d.scan(&mirror(if right { Direction::ToRight } else { Direction::ToLeft }), None).items;
        assert_eq!(items.len(), 4);
        edit(&d.p(&format!("{here}/edited")), "NEW2");
        edit(&d.p(&format!("{there}/only edited")), "MORE");
        let p = run(d.steps(&items, None), &[]);
        assert!(p.errors.len() == 2 && p.errors.iter().all(|e| e.contains("edited")), "{p:?}");
        let now = ["edited", "kept", "only edited"].map(|n| d.get(&format!("{there}/{n}")));
        assert_eq!(now, ["BASE", "NEW1", "MORE"]);
        assert!(!d.p(&format!("{there}/only kept")).exists());
    }
}

/// A file that comes while the plan is on the screen.
#[test]
fn a_new_file_is_told_as_such() {
    let d = Dir::new();
    d.put("l/f", "NEW1", 0);
    let items = d.scan(&Options::default(), None).items;
    d.put("r/f", "EDIT", 0);
    let op = Op::spawn(Job::Sync { steps: d.steps(&items, None), trash: false });
    while op.snapshot().question.is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let q = op.snapshot().question.unwrap();
    assert!(matches!(&q, Question::FileExists { since: Some(Since::Nothing), .. }), "{q:?}");
    op.answer(Answer::Exists(Exists::Skip, false));
    op.wait();
    assert_eq!(d.get("r/f"), "EDIT");
}

/// Equal files get no mark by the comparison, it comes with the question.
#[test]
fn an_equal_file_that_the_user_wants_to_replace() {
    let d = Dir::new();
    d.put("l/f", "NEW1", 0);
    d.put("r/f", "BASE", 0);
    let mut scan = d.scan(&Options::default(), None);
    assert!(scan.items[0].action == Action::Equal && scan.items[0].set(Action::ToRight));
    let stakes = sync::stakes(&d.p("l"), &d.p("r"), &scan.items, None);
    assert_eq!(stakes.len(), 1);
    scan.watch(sync::guard(stakes));
    assert!(sync::stakes(&d.p("l"), &d.p("r"), &scan.items, None).is_empty());
    edit(&d.p("r/f"), "EDIT");
    run(d.steps(&scan.items, None), &[Answer::Exists(Exists::Skip, false)]);
    assert_eq!(d.get("r/f"), "EDIT");
}

#[test]
fn a_side_that_has_gone() {
    let d = Dir::new();
    d.put("l/x", "1", 0);
    d.put("r/only-here", "1", 0);
    d.put("r/dir/file", "1", 0);
    let items = d.scan(&mirror(Direction::ToRight), None).items;
    let steps = d.steps(&items, None);
    assert!(steps.iter().filter(|s| matches!(s, SyncStep::Delete { .. })).count() == 3);
    fs::rename(d.p("l"), d.p("pulled out")).unwrap();
    let deletes = steps.into_iter().filter(|s| matches!(s, SyncStep::Delete { .. })).collect();
    let p = run(deletes, &[]);
    assert_eq!(p.errors.len(), 3, "{p:?}");
    assert_eq!((d.get("r/only-here"), d.get("r/dir/file")), ("1".into(), "1".into()));
    assert!(sync::refuse(&d.p("l"), &d.p("r")).is_some());
}

/// What is behind a link belongs to neither side.
#[test]
fn a_mirror_with_links_to_a_third_folder() {
    let link = |to: PathBuf, at: PathBuf| {
        #[cfg(windows)]
        {
            let quoted = format!("mklink /J \"{}\" \"{}\"", at.display(), to.display());
            use std::os::windows::process::CommandExt;
            let ok = std::process::Command::new("cmd").raw_arg(format!("/c {quoted}")).output().unwrap();
            assert!(ok.status.success(), "{ok:?}");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
    };
    let d = Dir::new();
    d.put("third/guard", "precious", 7);
    d.put("other/guard", "precious", 7);
    link(d.p("third"), d.p("l/new"));
    link(d.p("third"), d.p("r/old"));
    link(d.p("third"), d.p("l/turned"));
    link(d.p("other"), d.p("r/turned"));
    let state = |s: &str| {
        let m = fs::metadata(d.p(s)).unwrap();
        (d.get(s), m.modified().unwrap(), m.created().ok(), fs::read_dir(d.p(s).parent().unwrap()).unwrap().count())
    };
    let before = (state("third/guard"), state("other/guard"));
    let opt = mirror(Direction::ToRight);
    clean(&run(d.steps(&d.scan(&opt, None).items, None), &[]));
    assert_eq!((state("third/guard"), state("other/guard")), before);
    assert_eq!(d.rest(&opt, None), []);
    assert!(fs::symlink_metadata(d.p("r/new")).unwrap().file_type().is_symlink() && fs::symlink_metadata(d.p("r/old")).is_err());
    assert_eq!(fs::canonicalize(d.p("r/turned")).unwrap(), fs::canonicalize(d.p("third")).unwrap());
}
