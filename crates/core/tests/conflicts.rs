//! What happens when a name is taken already, in all operations.

use commander_core::ops::{Answer, DeleteMode, Exists, Job, Op, Phase, Progress, Question, Thing, Verdict};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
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
    fn link(&self, at: &str, to: &str) {
        #[cfg(windows)]
        {
            let path = |rel: &str| self.p(&rel.replace('/', "\\"));
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(path(at)).arg(path(to)).output();
            assert!(made.unwrap().status.success());
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(self.p(to), self.p(at)).unwrap();
    }
}

fn copy(from: PathBuf, to: PathBuf, exists: Exists, moving: bool) -> Job {
    Job::Copy { sources: vec![from], dest: to, rename: None, exists, moving, options: Default::default() }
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
fn renaming_to_a_taken_name() {
    let d = Dir::new();
    let rename = |a: &str, b: &str| Job::Rename(vec![(d.p(a), d.p(b))]);
    d.put("a.txt", "new");
    d.put("b.txt", "old");
    // Nothing happens without an answer.
    let (p, q) = talk(rename("a.txt", "b.txt"), &[Answer::Cancel]);
    assert!(p.cancelled);
    assert_eq!((d.get("a.txt"), d.get("b.txt")), ("new".into(), "old".into()));
    // One file: nothing "for all", and nothing to append.
    let buttons: Vec<Answer> = q[0].buttons().into_iter().map(|b| b.1).collect();
    assert!(!buttons.iter().any(|a| matches!(a, Answer::Append | Answer::Exists(_, true))), "{buttons:?}");
    assert_eq!(q[0].input().as_deref(), Some("b (2).txt"));

    // The old one gets another name.
    let (p, _) = talk(rename("a.txt", "b.txt"), &[Answer::RenameOld("b (2).txt".into())]);
    clean(&p);
    assert_eq!((d.get("b.txt"), d.get("b (2).txt"), d.names("").len()), ("new".into(), "old".into(), 2));
    // The new one gets a third name.
    let (p, _) = talk(rename("b.txt", "b (2).txt"), &[Answer::Rename("c.txt".into())]);
    clean(&p);
    assert_eq!((d.get("c.txt"), d.get("b (2).txt")), ("new".into(), "old".into()));
    // Compared, then replaced.
    let (p, q) = talk(rename("c.txt", "b (2).txt"), &[Answer::Compare, Answer::Exists(Exists::Overwrite, false)]);
    clean(&p);
    assert!(matches!(&q[1], Question::FileExists { verdict: Some(Verdict::Differ(1)), .. }), "{q:?}");
    assert_eq!((d.names(""), d.get("b (2).txt")), (vec!["b (2).txt".to_string()], "new".into()));
}

#[test]
fn renaming_a_folder_to_a_taken_name() {
    let d = Dir::new();
    d.put("a/one", "1");
    d.put("a/both", "new");
    d.put("b/two", "2");
    d.put("b/both", "old");
    let job = Job::Rename(vec![(d.p("a"), d.p("b"))]);
    let (p, q) = talk(job, &[Answer::Merge, Answer::Exists(Exists::Overwrite, false)]);
    clean(&p);
    assert!(matches!(&q[0], Question::FolderExists { many: false, .. }), "{q:?}");
    assert_eq!((d.names(""), d.names("b")), (vec!["b".to_string()], vec!["both".into(), "one".into(), "two".into()]));
    assert_eq!(d.get("b/both"), "new");
}

#[test]
fn folders_are_merged_on_purpose() {
    for moving in [false, true] {
        let d = Dir::new();
        let set = || {
            d.put("s/x/new", "new");
            d.put("s/x/in/deep", "new");
            d.put("t/x/old", "old");
            d.put("t/x/in/old", "old");
        };
        set();
        let job = || copy(d.p("s/x"), d.p("t"), Exists::Ask, moving);
        let (p, _) = talk(job(), &[Answer::Skip]);
        assert!(p.partial && d.names("t/x") == ["in", "old"], "{p:?}");
        assert_eq!(d.get("s/x/new"), "new");
        // The folder inside belongs to it, so there is one question.
        let (p, q) = talk(job(), &[Answer::Merge]);
        clean(&p);
        assert!(q[0].sides().is_some());
        assert_eq!((d.names("t/x"), d.names("t/x/in")), (vec!["in".into(), "new".to_string(), "old".into()], vec!["deep".into(), "old".to_string()]));
        assert_eq!(d.p("s/x").exists(), !moving);
        set();
        let (p, _) = talk(job(), &[Answer::Rename("y".into())]);
        clean(&p);
        assert_eq!((d.names("t"), d.names("t/y")), (vec!["x".into(), "y".to_string()], vec!["in".into(), "new".to_string()]));
        // Who has chosen something for the files beforehand is not asked.
        set();
        let (p, _) = talk(copy(d.p("s/x"), d.p("t"), Exists::Overwrite, moving), &[]);
        clean(&p);
    }
}

#[test]
fn a_file_and_a_folder() {
    let d = Dir::new();
    d.put("s/x", "file");
    d.put("t/x/in/precious", "12345");
    // "Overwrite" is not meant for folders.
    let job = || copy(d.p("s/x"), d.p("t"), Exists::Overwrite, false);
    let (p, q) = talk(job(), &[Answer::Skip]);
    clean(&p);
    let Question::OtherThing { target, .. } = &q[0] else { panic!("{q:?}") };
    assert_eq!((target.thing, target.inside), (Thing::Folder, Some((1, 5))));
    // The first button does not destroy anything.
    assert_eq!(q[0].buttons()[0].1, Answer::Skip);
    assert_eq!(d.get("t/x/in/precious"), "12345");
    let (p, _) = talk(job(), &[Answer::RenameOld("old".into())]);
    clean(&p);
    assert_eq!((d.get("t/x"), d.get("t/old/in/precious")), ("file".into(), "12345".into()));
    fs::remove_file(d.p("t/x")).unwrap();
    fs::rename(d.p("t/old"), d.p("t/x")).unwrap();
    let (p, _) = talk(job(), &[Answer::Replace]);
    clean(&p);
    assert_eq!((d.get("t/x"), d.names("t").len()), ("file".into(), 1));

    // The other way: a folder comes to the place of a file.
    let d = Dir::new();
    d.put("s/x/in/a", "new");
    d.put("t/x", "old");
    for moving in [false, true] {
        let job = || copy(d.p("s/x"), d.p("t"), Exists::Overwrite, moving);
        let (p, _) = talk(job(), &[Answer::Skip]);
        assert!(p.partial && d.get("t/x") == "old", "{p:?}");
        let (p, _) = talk(job(), &[Answer::Replace]);
        clean(&p);
        assert_eq!((d.get("t/x/in/a"), d.names("t").len(), d.p("s/x").exists()), ("new".into(), 1, !moving));
        fs::remove_dir_all(d.p("t/x")).unwrap();
        d.put("t/x", "old");
    }
}

/// The folder does not get complete, so the file stays.
#[test]
fn a_folder_that_fails_gives_the_file_back() {
    let d = Dir::new();
    d.put("s/x/a", "new");
    d.put("s/x/b/c", "new");
    d.put("t/x", "old");
    // Something in the source is taken away while the question is there.
    let op = Op::spawn(copy(d.p("s/x"), d.p("t"), Exists::Ask, false));
    let end = loop {
        let s = op.snapshot();
        match s.question {
            Some(Question::OtherThing { .. }) => {
                fs::remove_dir_all(d.p("s/x")).unwrap();
                op.answer(Answer::Replace);
            }
            Some(Question::Error { .. }) => op.answer(Answer::Skip),
            Some(q) => panic!("{q:?}"),
            None if s.phase == Phase::Finished => break s,
            None => {}
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(!end.errors.is_empty(), "{end:?}");
    assert_eq!((d.get("t/x"), d.names("t")), ("old".into(), vec!["x".to_string()]));
}

/// "For all" holds for questions of the same kind.
#[test]
fn all_files_are_not_all_things() {
    let d = Dir::new();
    let mut from = Vec::new();
    for n in ["1", "2", "3"] {
        from.push(d.put(&format!("s/{n}"), "new"));
        d.put(&format!("t/{n}"), "old");
    }
    fs::remove_file(d.p("t/2")).unwrap();
    d.put("t/2/guard", "precious");
    d.put("outside/guard", "precious");
    d.link("t/4", "outside");
    from.push(d.put("s/4", "new"));
    let job = Job::Copy { sources: from, dest: d.p("t"), rename: None, exists: Exists::Ask, moving: false, options: Default::default() };
    let (p, q) = talk(job, &[Answer::Exists(Exists::Overwrite, true), Answer::Skip, Answer::Replace]);
    clean(&p);
    assert!(matches!(q[1], Question::OtherThing { .. }) && matches!(q[2], Question::OtherThing { .. }), "{q:?}");
    let all = ["1", "2/guard", "3", "4"].map(|n| d.get(&format!("t/{n}")));
    assert_eq!(all, ["new", "precious", "new", "new"]);
    // The link has gone, not what it has led to.
    assert_eq!(d.names("outside"), ["guard"]);
}

#[test]
fn the_same_file_by_another_name() {
    let d = Dir::new();
    let a = d.put("s/a", "one");
    fs::create_dir_all(d.p("t")).unwrap();
    fs::hard_link(&a, d.p("t/a")).unwrap();
    d.link("way", "t");
    for moving in [false, true] {
        for exists in [Exists::Ask, Exists::Overwrite] {
            for (from, to, why) in [("s/a", "t", "hard links"), ("t/a", "way", "the same file")] {
                let (p, _) = talk(copy(d.p(from), d.p(to), exists, moving), &[]);
                assert!(p.errors.len() == 1 && p.errors[0].contains(why), "{p:?}");
                assert_eq!((d.get("s/a"), d.get("t/a")), ("one".into(), "one".into()));
            }
        }
    }
}

#[test]
fn other_names_of_the_target_are_told() {
    let d = Dir::new();
    d.put("s/a", "new");
    let old = d.put("t/a", "old");
    fs::hard_link(&old, d.p("other")).unwrap();
    let (p, q) = talk(copy(d.p("s/a"), d.p("t"), Exists::Ask, false), &[Answer::Exists(Exists::Overwrite, false)]);
    clean(&p);
    assert!(q[0].text().contains("(hard links): 2."), "{}", q[0].text());
    assert_eq!((d.get("t/a"), d.get("other")), ("new".into(), "old".into()));
}

/// The same time does not mean the same file.
#[test]
fn dates_are_not_enough() {
    let d = Dir::new();
    let time = std::time::SystemTime::now() - Duration::from_secs(1000);
    for (path, text) in [("s/a", "one"), ("t/a", "two"), ("s/b", "one"), ("t/b", "longer")] {
        let p = d.put(path, text);
        fs::File::options().write(true).open(p).unwrap().set_modified(time).unwrap();
    }
    let job = |n: &str| copy(d.p(&format!("s/{n}")), d.p("t"), Exists::Ask, false);
    let skip = Answer::Exists(Exists::Skip, false);
    let (_, q) = talk(job("a"), &[Answer::Compare, skip.clone()]);
    assert!(q[0].text().contains("may be different"), "{}", q[0].text());
    assert!(matches!(q[1], Question::FileExists { verdict: Some(Verdict::Differ(1)), .. }));
    let (_, q) = talk(job("b"), &[skip.clone()]);
    assert!(q[0].text().contains("these are different files"), "{}", q[0].text());
    d.put("t/a", "one");
    let (_, q) = talk(job("a"), &[Answer::Compare, skip]);
    assert!(matches!(q[1], Question::FileExists { verdict: Some(Verdict::Same), .. }));
}

#[test]
fn names_with_numbers() {
    let d = Dir::new();
    for (name, next) in [
        ("a.txt", "a (2).txt"),
        ("a.tar.gz", "a (2).tar.gz"),
        ("a.b.txt", "a.b (2).txt"),
        (".hidden", ".hidden (2)"),
        ("plain", "plain (2)"),
        (".tar.gz", ".tar (2).gz"),
    ] {
        let from = d.put(&format!("s/{name}"), "new");
        d.put(&format!("t/{name}"), "old");
        let (p, _) = talk(copy(from, d.p("t"), Exists::AutoRename, false), &[]);
        clean(&p);
        assert_eq!((d.get(&format!("t/{name}")), d.get(&format!("t/{next}"))), ("old".into(), "new".into()));
    }
}

#[test]
fn a_name_that_is_too_long() {
    let d = Dir::new();
    let long = format!("{}.txt", "n".repeat(251));
    let from = d.put(&format!("s/{long}"), "new");
    d.put(&format!("t/{long}"), "old");
    // With " (2)" it has more letters than a disk takes.
    let (p, q) = talk(copy(from, d.p("t"), Exists::Ask, false), &[Answer::Rename(format!("{} (2).txt", "n".repeat(251))), Answer::Rename("short.txt".into())]);
    clean(&p);
    let Question::LongName { limit: 255, free, .. } = &q[1] else { panic!("{q:?}") };
    assert!(free.len() == 255 && free.ends_with(".txt"), "{free}");
    assert_eq!(d.get("t/short.txt"), "new");
    // A long path alone is no reason to ask.
    let deep = vec!["d".repeat(100); 4].join("/");
    let (p, _) = talk(copy(d.p("s"), d.p(&deep), Exists::Ask, false), &[]);
    clean(&p);
    assert_eq!(d.get(&format!("{deep}/s/{long}")), "new");
    clean(&Op::spawn(Job::Delete { paths: vec![d.p(&"d".repeat(100))], mode: DeleteMode::Permanent }).wait());
}

#[test]
fn unpacking_asks_the_same() {
    let d = Dir::new();
    d.put("s/x/a", "new");
    d.put("s/y/b", "new");
    let options = commander_core::archive::PackOptions { level: 0, password: None, ..Default::default() };
    let sources = vec![d.p("s/x"), d.p("s/y")];
    for ext in ["zip", "7z", "tar.gz"] {
        let file = d.p(&format!("a.{ext}"));
        let (p, _) = talk(Job::Pack { sources: sources.clone(), target: file.clone(), prefix: String::new(), options: options.clone(), moving: false }, &[]);
        clean(&p);
        let job = |exists| Job::Extract { file: file.clone(), base: String::new(), picks: vec![], dest: d.p("t"), exists, moving: false };
        d.put("t/x/a", "old");
        d.put("t/x/own", "old");
        d.put("t/y", "a file");
        // Merged, one file skipped; the file gives way to the folder.
        let (p, q) = talk(job(Exists::Ask), &[Answer::Merge, Answer::Exists(Exists::Skip, false), Answer::Replace]);
        clean(&p);
        assert!(matches!(&q[1], Question::FileExists { source, .. } if source.packed), "{q:?}");
        assert!(!q[1].buttons().iter().any(|b| b.1 == Answer::Compare));
        assert_eq!((d.get("t/x/a"), d.get("t/x/own"), d.get("t/y/b"), d.names("t").len()), ("old".into(), "old".into(), "new".into(), 2), "{ext}");
        fs::remove_dir_all(d.p("t/y")).unwrap();
        d.put("t/y", "a file");
        let (p, _) = talk(job(Exists::Overwrite), &[Answer::Rename("z".into())]);
        clean(&p);
        assert_eq!((d.get("t/x/a"), d.get("t/y"), d.get("t/z/b")), ("new".into(), "a file".into(), "new".into()), "{ext}");
        fs::remove_dir_all(d.p("t")).unwrap();
    }
}
