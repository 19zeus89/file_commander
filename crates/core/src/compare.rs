//! Directory synchronisation and text comparison.

use crate::links::under;
use crate::mask::MaskList;
use crate::ops::SyncStep;
use std::collections::{BTreeMap, HashMap, HashSet};
use crate::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    ToRight,
    ToLeft,
    Equal,
    /// Different, but it is not clear which one is newer.
    Unknown,
    DeleteLeft,
    DeleteRight,
    Skip,
}

impl Action {
    pub fn symbol(self) -> &'static str {
        match self {
            Action::ToRight => "→",
            Action::ToLeft => "←",
            Action::Equal => "=",
            Action::Unknown => "≠",
            Action::DeleteLeft => "✕←",
            Action::DeleteRight => "→✕",
            Action::Skip => "·",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Thing {
    File,
    /// And where it leads. Nothing behind it is looked at.
    Link(PathBuf),
    /// Only if there is a file or a link with this name on the other side.
    Folder,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub thing: Thing,
    pub size: u64,
    pub modified: SystemTime,
}

#[derive(Clone, Debug)]
pub struct SyncItem {
    /// Path relative to both roots.
    pub rel: PathBuf,
    pub left: Option<Stat>,
    pub right: Option<Stat>,
    pub action: Action,
}

impl SyncItem {
    /// Next sensible action when the user clicks the arrow.
    pub fn cycle(&mut self) {
        use Action::*;
        let folder = |s: &Option<Stat>| s.as_ref().is_some_and(|s| s.thing == Thing::Folder);
        let options: &[Action] = match (self.left.is_some(), self.right.is_some()) {
            // A whole folder is not replaced by one click.
            _ if folder(&self.left) || folder(&self.right) => &[Unknown, Skip],
            (true, true) => &[ToRight, ToLeft, Skip],
            (true, false) => &[ToRight, DeleteLeft, Skip],
            _ => &[ToLeft, DeleteRight, Skip],
        };
        let next = options.iter().position(|a| *a == self.action).map_or(0, |i| i + 1);
        self.action = options[next % options.len()];
    }
}

#[derive(Clone, Debug)]
pub struct SyncOptions {
    pub subdirs: bool,
    pub by_content: bool,
    pub ignore_date: bool,
    /// Make the right side an exact copy of the left one.
    pub asymmetric: bool,
    pub masks: String,
}

/// FAT stores times with a precision of two seconds.
const TOLERANCE: Duration = Duration::from_secs(2);

pub fn scan(
    left: &Path,
    right: &Path,
    opt: &SyncOptions,
    cancel: &AtomicBool,
) -> io::Result<Vec<SyncItem>> {
    let masks = MaskList::new(&opt.masks, false);
    let fold = !cfg!(target_os = "linux") && !fs::is_remote(left) && !fs::is_remote(right);
    // One file may be written differently on both sides.
    let key = |rel: &Path| match rel.to_str() {
        Some(s) if fold => PathBuf::from(s.to_lowercase()),
        _ => rel.to_path_buf(),
    };
    let sides = [left, right].map(|root| {
        let mut side = Side::default();
        collect(root, Path::new(""), opt.subdirs, &masks, cancel, &mut side).map(|()| side)
    });
    let [l, r] = sides;
    let (l, r) = (l?, r?);
    let mut all: BTreeMap<PathBuf, SyncItem> = BTreeMap::new();
    for (side, is_left) in [(&l, true), (&r, false)] {
        for (rel, stat) in &side.items {
            let item = all.entry(key(rel)).or_insert_with(|| SyncItem {
                rel: rel.clone(),
                left: None,
                right: None,
                action: Action::Unknown,
            });
            *(if is_left { &mut item.left } else { &mut item.right }) = Some(stat.clone());
        }
    }
    // A folder here, a file or a link there: what is in the folder must not be
    // written through the link, so the user has to decide.
    let mut mixed = HashSet::new();
    for (folders, others, is_left) in [(&l.folders, &r, true), (&r.folders, &l, false)] {
        let others: HashMap<PathBuf, &(PathBuf, Stat)> = others.items.iter().chain(&others.links).map(|i| (key(&i.0), i)).collect();
        for (rel, modified) in folders {
            let Some((_, other)) = others.get(&key(rel)) else { continue };
            let stats = (Some(Stat { thing: Thing::Folder, size: 0, modified: *modified }), Some(other.clone()));
            let (left, right) = if is_left { stats } else { (stats.1, stats.0) };
            all.insert(key(rel), SyncItem { rel: rel.clone(), left, right, action: Action::Unknown });
            mixed.insert(key(rel));
        }
    }
    all.retain(|k, _| mixed.is_empty() || !k.ancestors().skip(1).any(|a| mixed.contains(a)));

    let mut out = Vec::with_capacity(all.len());
    for (k, mut item) in all {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        item.action = match (&item.left, &item.right) {
            _ if mixed.contains(&k) => Action::Unknown,
            (Some(_), None) => Action::ToRight,
            (None, _) if opt.asymmetric => Action::DeleteRight,
            (None, _) => Action::ToLeft,
            (Some(a), Some(b)) => match (&a.thing, &b.thing) {
                (Thing::File, Thing::File) => files(left, right, &item.rel, a, b, opt, cancel)?,
                // The time of a link says nothing about where it leads.
                (Thing::Link(x), Thing::Link(y)) if x == y || counterparts((x, left), (y, right)) => Action::Equal,
                (Thing::Link(_), Thing::Link(_)) if opt.asymmetric => Action::ToRight,
                _ => Action::Unknown,
            },
        };
        out.push(item);
    }
    Ok(out)
}

/// Links from one place in the folder to another. In a copy of the folder they lead
/// to the copy.
fn counterparts((x, left): (&Path, &Path), (y, right): (&Path, &Path)) -> bool {
    match (under(x, left), under(y, right)) {
        (Some(x), Some(y)) => under(&x, &y).is_some_and(|rest| rest.as_os_str().is_empty()),
        _ => false,
    }
}

fn files(
    left: &Path,
    right: &Path,
    rel: &Path,
    a: &Stat,
    b: &Stat,
    opt: &SyncOptions,
    cancel: &AtomicBool,
) -> io::Result<Action> {
    let gap = match a.modified.duration_since(b.modified) {
        Ok(d) => d,
        Err(e) => e.duration(),
    };
    let same_date = opt.ignore_date || gap <= TOLERANCE;
    let equal = a.size == b.size
        && if opt.by_content {
            same_content(&left.join(rel), &right.join(rel), cancel)?
        } else {
            same_date
        };
    Ok(if equal {
        Action::Equal
    } else if opt.asymmetric {
        Action::ToRight
    } else if same_date {
        Action::Unknown
    } else if a.modified > b.modified {
        Action::ToRight
    } else {
        Action::ToLeft
    })
}

#[derive(Default)]
struct Side {
    items: Vec<(PathBuf, Stat)>,
    /// Those that the masks leave out.
    links: Vec<(PathBuf, Stat)>,
    folders: Vec<(PathBuf, SystemTime)>,
}

fn collect(
    root: &Path,
    rel: &Path,
    subdirs: bool,
    masks: &MaskList,
    cancel: &AtomicBool,
    out: &mut Side,
) -> io::Result<()> {
    for item in fs::read_dir(root.join(rel))? {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let item = item?;
        let meta = item.metadata()?;
        let rel = rel.join(item.file_name());
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let wanted = masks.matches(&fs::show_name(&item.file_name()));
        if meta.file_type().is_symlink() {
            let to = fs::read_link(root.join(&rel))?;
            let list = if wanted { &mut out.items } else { &mut out.links };
            list.push((rel, Stat { thing: Thing::Link(to), size: 0, modified }));
        } else if meta.is_dir() {
            if subdirs {
                collect(root, &rel, subdirs, masks, cancel, out)?;
            }
            out.folders.push((rel, modified));
        } else if wanted {
            out.items.push((rel, Stat { thing: Thing::File, size: meta.len(), modified }));
        }
    }
    Ok(())
}

pub fn same_content(a: &Path, b: &Path, cancel: &AtomicBool) -> io::Result<bool> {
    let mut x = BufReader::with_capacity(1 << 17, File::open(a)?);
    let mut y = BufReader::with_capacity(1 << 17, File::open(b)?);
    let (mut p, mut q) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = fill(&mut x, &mut p)?;
        let m = fill(&mut y, &mut q)?;
        if p[..n] != q[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn fill(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub fn steps(left: &Path, right: &Path, items: &[SyncItem]) -> Vec<SyncStep> {
    items
        .iter()
        .filter_map(|i| {
            let (l, r) = (left.join(&i.rel), right.join(&i.rel));
            Some(match i.action {
                Action::ToRight => SyncStep::Copy { from: l, to: r, root: right.into() },
                Action::ToLeft => SyncStep::Copy { from: r, to: l, root: left.into() },
                Action::DeleteLeft => SyncStep::Delete { path: l, root: left.into() },
                Action::DeleteRight => SyncStep::Delete { path: r, root: right.into() },
                Action::Equal | Action::Unknown | Action::Skip => return None,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffRow {
    /// Line number (from 1) and text; `None` is a gap.
    pub left: Option<(usize, String)>,
    pub right: Option<(usize, String)>,
    pub changed: bool,
}

/// Side-by-side rows of two texts.
pub fn diff(left: &str, right: &str) -> Vec<DiffRow> {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();
    let ops = similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &a,
        &b,
        // Very different files would take forever; the rest becomes one block.
        Some(std::time::Instant::now() + Duration::from_secs(3)),
    );
    let mut out = Vec::new();
    for op in ops {
        let (l, r) = (op.old_range(), op.new_range());
        let changed = op.tag() != similar::DiffTag::Equal;
        for i in 0..l.len().max(r.len()) {
            let pick = |range: &std::ops::Range<usize>, text: &[&str]| {
                let n = range.start + i;
                (n < range.end).then(|| (n + 1, text[n].to_string()))
            };
            out.push(DiffRow { left: pick(&l, &a), right: pick(&r, &b), changed });
        }
    }
    out
}

/// The lines that differ, with some lines around them, as one text.
pub fn differences(left: &str, right: &str) -> String {
    const AROUND: usize = 2;
    let rows = diff(left, right);
    let mut out = String::new();
    let mut from = 0;
    while let Some(first) = (from..rows.len()).find(|i| rows[*i].changed) {
        let end = (first..rows.len()).find(|i| !rows[*i].changed).unwrap_or(rows.len());
        let start = first.saturating_sub(AROUND).max(from);
        if start > from || from == 0 && start > 0 {
            out += "        …\n";
        }
        let next = (end + AROUND).min(rows.len());
        for r in rows[start..first].iter().filter_map(|r| r.right.as_ref()) {
            out += &format!("{:6}  {}\n", r.0, r.1);
        }
        for (sign, side) in [('-', true), ('+', false)] {
            let lines = rows[first..end].iter().filter_map(|r| if side { r.left.as_ref() } else { r.right.as_ref() });
            for (n, text) in lines {
                out += &format!("{n:6} {sign}{text}\n");
            }
        }
        // The lines behind it, unless the next change is that near.
        let quiet = (end..next).take_while(|i| !rows[*i].changed).count();
        for r in rows[end..end + quiet].iter().filter_map(|r| r.right.as_ref()) {
            out += &format!("{:6}  {}\n", r.0, r.1);
        }
        from = end + quiet;
    }
    if from > 0 && from < rows.len() {
        out += "        …\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_differences() {
        let text = |change: &[(usize, &str)]| {
            let line = |i: usize| change.iter().find(|c| c.0 == i).map_or(format!("line {i}"), |c| c.1.to_string());
            (1..=20).map(line).collect::<Vec<_>>().join("\n")
        };
        assert_eq!(differences("a\nb", "a\nb"), "");
        let got = differences(&text(&[]), &text(&[(1, "first"), (4, "near"), (12, "far")]));
        let want = "     1 -line 1\n     1 +first\n     2  line 2\n     3  line 3\n     4 -line 4\n     4 +near\n     5  line 5\n     6  line 6\n        …\n    10  line 10\n    11  line 11\n    12 -line 12\n    12 +far\n    13  line 13\n    14  line 14\n        …\n";
        assert_eq!(got, want);
        assert_eq!(differences("a", "a\nb"), "     1  a\n     2 +b\n");
        assert!(differences(&text(&[]), &text(&[(20, "x")])).starts_with("        …\n    18  line 18\n"));
    }

    #[test]
    fn text_rows() {
        let rows = diff("a\nb\nc\nd", "a\nX\nc\nd\ne");
        let marks: Vec<bool> = rows.iter().map(|r| r.changed).collect();
        assert_eq!(marks, [false, true, false, false, true]);
        assert_eq!(rows[1].right, Some((2, "X".into())));
        assert_eq!(rows[4].left, None);
    }

    /// Links are compared themselves, nothing is done behind them.
    #[test]
    fn links() {
        let t = tempfile::tempdir().unwrap();
        let (l, r, out) = (t.path().join("l"), t.path().join("r"), t.path().join("out"));
        for d in [&l, &r, &out] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(out.join("guard"), "1").unwrap();
        let link = |at: PathBuf| crate::fsutil::tests::link_dir(&out, &at);
        link(l.join("only"));
        link(l.join("both"));
        link(r.join("both"));
        // A link on one side and a folder on the other one.
        link(l.join("mixed"));
        fs::create_dir_all(r.join("mixed")).unwrap();
        fs::write(r.join("mixed/inside"), "2").unwrap();
        let mut opt = SyncOptions { subdirs: true, by_content: true, ignore_date: false, asymmetric: false, masks: String::new() };
        for asymmetric in [false, true] {
            opt.asymmetric = asymmetric;
            let items = scan(&l, &r, &opt, &AtomicBool::new(false)).unwrap();
            let list: Vec<(String, Action)> = items.iter().map(|i| (i.rel.to_string_lossy().into_owned(), i.action)).collect();
            let expected = [("both", Action::Equal), ("mixed", Action::Unknown), ("only", Action::ToRight)];
            assert_eq!(list, expected.map(|(n, a)| (n.to_string(), a)), "{asymmetric}");
        }
    }

    #[test]
    fn directories() {
        let t = tempfile::tempdir().unwrap();
        let (l, r) = (t.path().join("l"), t.path().join("r"));
        for d in [&l, &r] {
            fs::create_dir_all(d.join("sub")).unwrap();
        }
        let now = SystemTime::now();
        let old = now - Duration::from_secs(1000);
        let put = |p: PathBuf, text: &str, at: SystemTime| {
            fs::write(&p, text).unwrap();
            File::options().write(true).open(p).unwrap().set_modified(at).unwrap();
        };
        put(l.join("same"), "1", now);
        put(r.join("same"), "1", now);
        put(l.join("newer"), "22", now);
        put(r.join("newer"), "1", old);
        put(l.join("sub/only-left"), "1", now);
        put(r.join("only-right"), "1", now);
        put(l.join("sneaky"), "1", now);
        put(r.join("sneaky"), "2", now);

        let never = AtomicBool::new(false);
        let opt = SyncOptions {
            subdirs: true,
            by_content: false,
            ignore_date: false,
            asymmetric: false,
            masks: String::new(),
        };
        let run = |opt: &SyncOptions| -> BTreeMap<String, Action> {
            scan(&l, &r, opt, &never)
                .unwrap()
                .into_iter()
                .map(|i| (i.rel.file_name().unwrap().to_string_lossy().into_owned(), i.action))
                .collect()
        };
        let m = run(&opt);
        assert_eq!(m["same"], Action::Equal);
        assert_eq!(m["newer"], Action::ToRight);
        assert_eq!(m["only-left"], Action::ToRight);
        assert_eq!(m["only-right"], Action::ToLeft);
        assert_eq!(m["sneaky"], Action::Equal);
        assert_eq!(run(&SyncOptions { by_content: true, ..opt.clone() })["sneaky"], Action::Unknown);
        assert_eq!(
            run(&SyncOptions { asymmetric: true, ..opt })["only-right"],
            Action::DeleteRight
        );
    }
}
