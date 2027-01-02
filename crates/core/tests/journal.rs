//! Masks and checks of copying, and the history: repeating and taking back.

use commander_core::filter::{self, Count};
use commander_core::journal::{self, Did, End, Item, Kind, Record};
use commander_core::ops::{Answer, CopyOptions, DeleteMode, Exists, Job, Op, Phase, Progress, Question};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// One place for the whole program, so each test looks for its own operations.
fn history() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let d = tempfile::tempdir().unwrap();
        journal::keep(d.path().join("history"), 30);
        d
    });
    dir.path()
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        history();
        Dir(tempfile::tempdir().unwrap())
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.0.path().join(rel)
    }
    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }
    fn get(&self, rel: &str) -> String {
        fs::read_to_string(self.p(rel)).unwrap_or_else(|e| format!("{rel}: {e}"))
    }
    fn names(&self, rel: &str) -> Vec<String> {
        let mut all: Vec<String> =
            fs::read_dir(self.p(rel)).unwrap().map(|i| i.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }
}

impl Dir {
    /// The last operation in this folder.
    fn last(&self) -> (Record, Vec<Item>) {
        // What takes back is written, too.
        let ours = |r: &Record| r.kind != Kind::Other && r.from.starts_with(self.0.path());
        let r = journal::list().into_iter().find(ours).expect("nothing is written");
        let items = journal::items(&r);
        (r, items)
    }
    fn undo(&self) -> Result<Progress, String> {
        let (r, items) = self.last();
        let undo = journal::undo(&r, &items, false)?;
        assert!(!undo.text().is_empty());
        let p = talk(Job::Undo(undo), &[]).0;
        clean(&p);
        Ok(p)
    }
}

fn copy(from: PathBuf, to: PathBuf, moving: bool, options: CopyOptions) -> Job {
    Job::Copy { sources: vec![from], dest: to, rename: None, exists: Exists::Ask, moving, options }
}

/// Answers the questions in their order, all answers have to be needed.
fn talk(job: Job, answers: &[Answer]) -> (Progress, Vec<Question>) {
    let op = Op::spawn(job);
    let (mut answers, mut asked) = (answers.iter(), Vec::new());
    loop {
        let s = op.snapshot();
        match s.question {
            Some(q) => {
                let a = answers.next().unwrap_or_else(|| panic!("{q:?}"));
                // Only what is offered.
                let offered = q.buttons().iter().any(|b| std::mem::discriminant(&b.1) == std::mem::discriminant(a));
                assert!(offered, "{a:?} to {q:?}");
                assert!(!q.title().is_empty() && !q.text().is_empty());
                asked.push(q);
                op.answer(a.clone());
            }
            None if s.phase == Phase::Finished => {
                assert!(answers.next().is_none(), "not all answers were needed: {asked:?}");
                return (s, asked);
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn clean(p: &Progress) {
    assert!(p.errors.is_empty() && !p.cancelled, "{p:?}");
}

#[test]
fn masks() {
    let d = Dir::new();
    for f in ["a.txt", "b.bak", "in/c.TXT", "in/d.jpg", "only/e.jpg", "target/f.txt"] {
        d.put(&format!("s/{f}"), "12345");
    }
    fs::create_dir_all(d.p("s/empty")).unwrap();
    let options = CopyOptions { only: "*.txt; *.bak".into(), except: "*.bak;target".into(), ..Default::default() };
    let count = filter::count(&[d.p("s")], &options, &|| false).unwrap();
    assert_eq!(count, Count { files: 2, folders: 2, bytes: 10, left_out: 4 });
    assert!(filter::count(&[d.p("s")], &options, &|| true).is_none());

    let (p, _) = talk(copy(d.p("s"), d.p("t"), false, options.clone()), &[]);
    clean(&p);
    assert_eq!((p.files_total, p.bytes_done), (count.files, count.bytes));
    assert_eq!((d.names("t/s"), d.names("t/s/in")), (vec!["a.txt".into(), "in".to_string()], vec!["c.TXT".to_string()]));

    // What stays out stays where it is, also on one drive.
    let (p, _) = talk(copy(d.p("s"), d.p("u"), true, options), &[]);
    clean(&p);
    assert_eq!(d.names("u/s/in"), ["c.TXT"]);
    assert_eq!((d.names("s"), d.names("s/in")), (vec!["b.bak".into(), "empty".into(), "in".into(), "only".into(), "target".to_string()], vec!["d.jpg".to_string()]));
    // Without masks for files the empty folder is wanted, too.
    let options = CopyOptions { except: "only".into(), ..Default::default() };
    clean(&talk(copy(d.p("s"), d.p("v"), false, options), &[]).0);
    assert_eq!(d.names("v/s"), ["b.bak", "empty", "in", "target"]);
}

#[test]
fn verified_copies() {
    let d = Dir::new();
    // Larger than the parts it is read in, and not a multiple of a sector.
    let text = "0123456789abcdef\n".repeat(150_001);
    for i in 0..4 {
        d.put("s/a", &text);
        // Exactly some parts.
        d.put("s/b", &text[..1 << 21]);
        d.put("s/empty", "");
        let (p, _) = talk(copy(d.p("s"), d.p(&format!("t{i}")), i % 2 == 0, CopyOptions { verify: true, ..Default::default() }), &[]);
        clean(&p);
        // Written once, read twice.
        let work = if i % 2 == 0 { 0 } else { 3 * (text.len() + (1 << 21)) as u64 };
        assert_eq!((p.bytes_total, p.bytes_done), (work, work));
        assert!(d.get(&format!("t{i}/s/a")) == text);
    }
}

#[test]
fn attributes_and_times_are_a_choice() {
    let d = Dir::new();
    let file = d.put("s/a", "x");
    let old = std::time::SystemTime::now() - Duration::from_secs(1_000_000);
    let mut rights = fs::metadata(&file).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&file, rights).unwrap();
    commander_core::fs::set_modified(&d.p("s"), old).unwrap();
    for on in [true, false] {
        let to = format!("t{on}");
        let options = CopyOptions { attributes: on, folder_times: on, ..Default::default() };
        clean(&talk(copy(d.p("s"), d.p(&to), false, options), &[]).0);
        assert_eq!(fs::metadata(d.p(&format!("{to}/s/a"))).unwrap().permissions().readonly(), on);
        let time = fs::metadata(d.p(&format!("{to}/s"))).unwrap().modified().unwrap();
        assert_eq!(time.duration_since(old).unwrap_or_default() < Duration::from_secs(5), on);
    }
}

#[test]
fn a_copy_is_taken_back() {
    let d = Dir::new();
    d.put("s/x/a", "1");
    d.put("s/x/in/b", "2");
    d.put("s/x/both", "new");
    d.put("t/x/both", "old");
    let (p, _) = talk(copy(d.p("s/x"), d.p("t"), false, Default::default()), &[Answer::Merge, Answer::Exists(Exists::Overwrite, false)]);
    clean(&p);
    let (r, items) = d.last();
    assert_eq!((r.kind, r.end, r.done, r.failed), (Kind::Copy, End::Done, 3, 0));
    assert_eq!(items.len(), 4, "{items:?}");
    assert!(r.details(&items).contains("both"));
    let undo = journal::undo(&r, &items, false).unwrap();
    assert_eq!((undo.copies.len(), undo.left.len()), (2, 1));
    assert!(undo.left[0].1.contains("cannot be restored"));
    // One of them has been changed since then.
    d.put("t/x/a", "mine now");
    d.undo().unwrap();
    assert_eq!((d.names("t/x"), d.get("t/x/a"), d.get("t/x/both")), (vec!["a".into(), "both".to_string()], "mine now".into(), "new".into()));
    assert_eq!(d.get("s/x/in/b"), "2");
}

#[test]
fn a_whole_copy_is_taken_back() {
    let d = Dir::new();
    d.put("s/x/in/b", "2");
    fs::create_dir_all(d.p("s/x/empty")).unwrap();
    clean(&talk(copy(d.p("s/x"), d.p("t"), false, Default::default()), &[]).0);
    // Something of the user is in it now, and stays.
    d.put("t/x/in/own", "own");
    d.undo().unwrap();
    assert_eq!((d.names("t/x"), d.names("t/x/in")), (vec!["in".to_string()], vec!["own".to_string()]));
    let (r, items) = d.last();
    assert!(r.kind == Kind::Copy && r.undone, "{r:?}");
    assert!(journal::undo(&r, &items, false).is_err());
    clean(&talk(copy(d.p("s/x"), d.p("u"), false, Default::default()), &[]).0);
    d.undo().unwrap();
    assert!(d.names("u").is_empty());
    let back = journal::list().into_iter().find(|r| r.kind == Kind::Other && r.from.starts_with(d.p("u"))).unwrap();
    // Only the files that were copied are deleted, never a whole folder.
    let items = journal::items(&back);
    assert!(items.len() == 1 && items[0].did == Did::Deleted && items[0].from == d.p("u/x/in/b"), "{items:?}");
}

#[test]
fn moves_are_taken_back() {
    let d = Dir::new();
    let set = || {
        d.put("s/x/a", "1");
        d.put("s/x/in/b", "2");
    };
    set();
    clean(&talk(copy(d.p("s/x"), d.p("t"), true, Default::default()), &[]).0);
    assert!(!d.p("s/x").exists());
    d.undo().unwrap();
    assert_eq!((d.get("s/x/a"), d.get("s/x/in/b"), d.names("t").len()), ("1".into(), "2".into(), 0));
    // One by one, into a folder that is there; one of the old ones makes room.
    d.put("t/x/a", "old");
    clean(&talk(copy(d.p("s/x"), d.p("t"), true, Default::default()), &[Answer::Merge, Answer::RenameOld("a.old".into())]).0);
    assert_eq!((d.get("t/x/a"), d.get("t/x/a.old"), d.p("s/x").exists()), ("1".into(), "old".into(), false));
    d.undo().unwrap();
    assert_eq!((d.get("s/x/a"), d.get("s/x/in/b")), ("1".into(), "2".into()));
    assert_eq!((d.names("t/x"), d.get("t/x/a")), (vec!["a".to_string()], "old".into()));
    // Somebody has taken the old place.
    fs::remove_dir_all(d.p("t")).unwrap();
    clean(&talk(copy(d.p("s/x"), d.p("t"), true, Default::default()), &[]).0);
    d.put("s/x", "new");
    let why = d.undo().unwrap_err();
    assert!(why.contains("The old place is taken"), "{why}");
    assert_eq!((d.get("s/x"), d.get("t/x/a")), ("new".into(), "1".into()));
}

#[test]
fn names_are_given_back() {
    let d = Dir::new();
    d.put("a", "1");
    d.put("b", "2");
    d.put("c", "3");
    // In a circle.
    let all = vec![(d.p("a"), d.p("b")), (d.p("b"), d.p("c")), (d.p("c"), d.p("a"))];
    clean(&talk(Job::Rename(all), &[]).0);
    assert_eq!([d.get("a"), d.get("b"), d.get("c")], ["3", "1", "2"]);
    d.undo().unwrap();
    assert_eq!([d.get("a"), d.get("b"), d.get("c")], ["1", "2", "3"]);
    // Also with two files of one name in different folders.
    let all = vec![(d.put("x/f", "x"), d.p("x/g")), (d.put("y/f", "y"), d.p("y/g"))];
    clean(&talk(Job::Rename(all), &[]).0);
    // A file that has appeared later is not replaced, and nothing is done by halves.
    d.put("y/f", "later");
    assert!(d.undo().is_err());
    assert_eq!([d.get("x/g"), d.get("y/g"), d.get("y/f")], ["x", "y", "later"]);
    fs::remove_file(d.p("y/f")).unwrap();
    d.undo().unwrap();
    assert_eq!([d.get("x/f"), d.get("y/f")], ["x", "y"]);
}

#[test]
fn only_what_has_failed_is_repeated() {
    let d = Dir::new();
    let files = [d.put("s/a", "1"), d.p("s/b"), d.put("s/c", "3")];
    let job = Job::Copy { sources: files.into(), dest: d.p("t"), rename: None, exists: Exists::Ask, moving: false, options: Default::default() };
    // The second one is not there.
    let (p, _) = talk(job, &[Answer::Skip]);
    assert_eq!(p.errors.len(), 1);
    let (r, items) = d.last();
    assert_eq!((r.end, r.done, r.failed), (End::Partly, 2, 1));
    assert!(items.iter().any(|i| i.did == Did::Failed && !i.why.is_empty()), "{items:?}");
    d.put("s/b", "2");
    d.put("t/a", "changed later");
    let Ok(Job::Place { pairs, .. }) = journal::retry(&r, &items) else { panic!() };
    assert_eq!(pairs, [(d.p("s/b"), d.p("t/b"))]);
    clean(&talk(journal::retry(&r, &items).unwrap(), &[]).0);
    assert_eq!([d.get("t/a"), d.get("t/b"), d.get("t/c")], ["changed later", "2", "3"]);
    let (r, items) = d.last();
    assert_eq!(r.end, End::Done);
    assert!(journal::retry(&r, &items).is_err());
}

#[test]
fn what_cannot_be_taken_back() {
    let d = Dir::new();
    d.put("a", "1");
    for (mode, why) in [(DeleteMode::Permanent, "without the recycle bin"), (DeleteMode::Wipe, "wiped")] {
        d.put("a", "1");
        clean(&talk(Job::Delete { paths: vec![d.p("a")], mode }, &[]).0);
        let (r, items) = d.last();
        assert_eq!(items[0].did, Did::Deleted);
        let e = journal::undo(&r, &items, false).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    // The contents are nobody's business.
    d.put("s/secret.txt", "my password is 12345678");
    clean(&talk(copy(d.p("s"), d.p("t"), false, Default::default()), &[]).0);
    for f in fs::read_dir(history().join("history")).unwrap() {
        assert!(!fs::read_to_string(f.unwrap().path()).unwrap().contains("12345678"));
    }
}

/// New contents of the same size and under the old date, as some programs write them.
fn swap(file: &Path, text: &str) {
    let time = fs::metadata(file).unwrap().modified().unwrap();
    assert_eq!(fs::read(file).unwrap().len(), text.len());
    // The system notes the time of a change in steps of some milliseconds; nobody
    // edits a file within the step in which it was copied, but a test does.
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::write(file, text).unwrap();
    commander_core::fs::set_modified(file, time).unwrap();
    assert_eq!(fs::metadata(file).unwrap().modified().unwrap(), time);
}

#[test]
fn a_copy_with_other_contents_stays() {
    let d = Dir::new();
    for f in ["edited", "same", "touched"] {
        d.put(&format!("s/x/{f}"), "BASE");
    }
    clean(&talk(copy(d.p("s/x"), d.p("t"), false, Default::default()), &[]).0);
    let (r, items) = d.last();
    if cfg!(windows) {
        assert!(items.iter().filter(|i| i.did == Did::Copied).all(|i| i.changed.is_some()), "{items:?}");
    }
    swap(&d.p("t/x/edited"), "EDIT");
    // Written once more with the same contents.
    swap(&d.p("t/x/touched"), "BASE");
    let undo = journal::undo(&r, &items, false).unwrap();
    assert_eq!((undo.copies.len(), undo.left.len()), (2, 1), "{undo:?}");
    assert!(undo.left[0].0.ends_with("edited") && undo.left[0].1.contains("changed since then"), "{undo:?}");
    d.undo().unwrap();
    assert_eq!((d.names("t/x"), d.get("t/x/edited")), (vec!["edited".to_string()], "EDIT".into()));
    assert_eq!(d.names("s/x").len(), 3);
}

#[test]
fn a_change_during_the_question_is_seen() {
    let d = Dir::new();
    for f in ["a", "b", "in/c", "in/gone"] {
        d.put(&format!("s/x/{f}"), "BASE");
    }
    clean(&talk(copy(d.p("s/x"), d.p("t"), false, Default::default()), &[]).0);
    let (r, items) = d.last();
    let undo = journal::undo(&r, &items, false).unwrap();
    assert_eq!((undo.copies.len(), undo.left.len()), (4, 0));
    // The question is on the screen, and somebody works on.
    d.put("t/x/a", "CHANGED DURING CONFIRMATION");
    swap(&d.p("t/x/in/c"), "EDIT");
    fs::rename(d.p("t/x/in/gone"), d.p("gone")).unwrap();
    let (p, _) = talk(Job::Undo(undo), &[]);
    clean(&p);
    assert!(p.partial && p.notes.len() == 3, "{p:?}");
    assert_eq!(p.notes.iter().filter(|n| n.contains("changed since then")).count(), 2, "{p:?}");
    assert_eq!(p.notes.iter().filter(|n| n.contains("no longer there")).count(), 1, "{p:?}");
    assert_eq!((d.names("t/x"), d.names("t/x/in")), (vec!["a".into(), "in".to_string()], vec!["c".to_string()]));
    assert_eq!([d.get("t/x/a"), d.get("t/x/in/c"), d.get("gone")], ["CHANGED DURING CONFIRMATION", "EDIT", "BASE"]);
    assert!(d.last().0.undone);

    // If nothing has been taken back, it is not called undone.
    clean(&talk(copy(d.p("s/x/a"), d.p("u"), false, Default::default()), &[]).0);
    let (r, items) = d.last();
    let undo = journal::undo(&r, &items, false).unwrap();
    d.put("u/a", "other");
    assert!(talk(Job::Undo(undo), &[]).0.partial);
    assert!(d.get("u/a") == "other" && !d.last().0.undone);
}

#[test]
fn without_a_time_of_the_change_the_contents_tell() {
    let d = Dir::new();
    let large = "x".repeat(17 << 20);
    for (f, text) in [("edited", "BASE"), ("large", &*large), ("lost", "BASE"), ("same", "BASE")] {
        d.put(&format!("s/{f}"), text);
    }
    let sources = ["edited", "large", "lost", "same"].map(|f| d.p(&format!("s/{f}"))).into();
    let job = Job::Copy { sources, dest: d.p("t"), rename: None, exists: Exists::Ask, moving: false, options: Default::default() };
    clean(&talk(job, &[]).0);
    // Written by an older version, or by a file system that does not know it.
    let (r, mut items) = d.last();
    items.iter_mut().for_each(|i| i.changed = None);
    swap(&d.p("t/edited"), "EDIT");
    fs::remove_file(d.p("s/lost")).unwrap();
    let undo = journal::undo(&r, &items, false).unwrap();
    let left = |f: &str| undo.left.iter().find(|l| l.0.ends_with(f)).map(|l| l.1.clone()).unwrap_or_default();
    assert!(undo.left.len() == 2 && left("edited").contains("has been changed") && left("lost").contains("cannot be checked"), "{undo:?}");
    // It is too large to be read before the question.
    assert!(undo.text().contains("Compared with the originals first, changed ones stay: 1"), "{}", undo.text());
    swap(&d.p("t/large"), &("y".to_string() + &large[1..]));
    let (p, _) = talk(Job::Undo(undo), &[]);
    clean(&p);
    assert!(p.notes.len() == 1 && p.notes[0].contains("large"), "{p:?}");
    assert_eq!(d.names("t"), ["edited", "large", "lost"]);
}

#[test]
fn what_was_edited_comes_back_with_the_new_contents() {
    let d = Dir::new();
    d.put("s/x/a", "BASE");
    clean(&talk(copy(d.p("s/x"), d.p("t"), true, Default::default()), &[]).0);
    swap(&d.p("t/x/a"), "EDIT");
    d.undo().unwrap();
    assert_eq!(d.get("s/x/a"), "EDIT");
    clean(&talk(Job::Rename(vec![(d.p("s/x/a"), d.p("s/x/b"))]), &[]).0);
    d.put("s/x/b", "longer than before");
    d.undo().unwrap();
    assert_eq!((d.get("s/x/a"), d.names("s/x")), ("longer than before".into(), vec!["a".to_string()]));
}

/// Something may be written beside the contents, and nobody sees it there.
#[cfg(windows)]
#[test]
fn a_copy_with_another_stream_stays() {
    let d = Dir::new();
    for f in ["dated", "soon", "other", "same", "plain"] {
        d.put(&format!("s/x/{f}"), "BASE");
    }
    d.put("s/x/empty", "");
    d.put("s/x/in/file", "BASE");
    let stream = |rel: &str, text: &str| fs::write(d.p(&format!("{rel}:note")), text).unwrap();
    stream("s/x/other", "one");
    stream("s/x/same", "one");
    clean(&talk(copy(d.p("s/x"), d.p("t"), false, Default::default()), &[]).0);
    assert_eq!(d.get("t/x/same:note"), "one");
    // Under the old date, a moment after the copying, and another text of the same size.
    let keep = |rel: &str, text: &str| {
        let time = fs::metadata(d.p(rel)).unwrap().modified().unwrap();
        stream(rel, text);
        commander_core::fs::set_modified(&d.p(rel), time).unwrap();
    };
    keep("t/x/dated", "added");
    stream("t/x/soon", "added");
    keep("t/x/other", "two");
    keep("t/x/same", "one");
    keep("t/x/empty", "added");
    stream("t/x/in", "added");
    let (r, items) = d.last();
    let undo = journal::undo(&r, &items, false).unwrap();
    let mut left: Vec<String> = undo.left.iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["dated", "empty", "other", "soon"], "{undo:?}");
    assert!(undo.left.iter().all(|l| l.1.contains("changed since then")), "{undo:?}");
    d.undo().unwrap();
    assert_eq!(d.names("t/x"), ["dated", "empty", "in", "other", "soon"]);
    assert_eq!((d.get("t/x/dated:note"), d.get("t/x/in:note"), d.names("t/x/in").len()), ("added".into(), "added".into(), 0));
}

/// The question was answered a moment ago.
#[cfg(windows)]
#[test]
fn a_stream_during_the_question_is_seen() {
    let d = Dir::new();
    d.put("s/a", "BASE");
    clean(&talk(copy(d.p("s/a"), d.p("t"), false, Default::default()), &[]).0);
    let (r, items) = d.last();
    let undo = journal::undo(&r, &items, false).unwrap();
    fs::write(d.p("t/a:note"), "added").unwrap();
    let p = Op::spawn(Job::Undo(undo)).wait();
    assert!(p.errors.is_empty(), "{p:?}");
    assert_eq!((d.get("t/a"), d.get("t/a:note")), ("BASE".into(), "added".into()));
}
