//! Synchronisation of two folders: what is different, what can be done about it, and
//! what was equal the last time.

use crate::compare::same_content;
use crate::fs;
use crate::fsutil::{self, Stamp};
use crate::journal;
use crate::links::under;
use crate::mask::MaskList;
use crate::ops::SyncStep;
use crate::tr;
use crate::witness::Witness;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    ToRight,
    ToLeft,
    Equal,
    /// Different, and only the user can tell what is right.
    Conflict,
    DeleteLeft,
    DeleteRight,
    Skip,
    /// Nothing is known about it, so nothing is done.
    Unchecked,
}

impl Action {
    pub fn symbol(self) -> &'static str {
        match self {
            Action::ToRight => "→",
            Action::ToLeft => "←",
            Action::Equal => "=",
            Action::Conflict => "≠",
            Action::DeleteLeft => "×←",
            Action::DeleteRight => "→×",
            Action::Skip => "·",
            Action::Unchecked => "?",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Thing {
    File,
    /// And where it leads. Nothing behind it is looked at.
    Link(PathBuf),
    Folder,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub thing: Thing,
    pub size: u64,
    pub modified: SystemTime,
    stamp: Stamp,
}

impl Stat {
    fn new(thing: Thing, meta: &fs::Metadata) -> Stat {
        Stat {
            size: if thing == Thing::File { meta.len() } else { 0 },
            thing,
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            stamp: Stamp::new(meta),
        }
    }

    fn mark(&self) -> (u64, u64) {
        journal::stamp(self.size, Some(self.modified))
    }
}

/// Why an item has the action that it has.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Note {
    #[default]
    None,
    /// The same date, but not the same contents.
    SameDate,
    /// Both have changed since the last synchronisation.
    BothChanged,
    /// It is not known which of them has changed.
    NoHistory,
    /// The one that would be replaced is newer.
    TargetNewer,
    /// It was on the other side the last time.
    DeletedThere,
    /// A folder here and a file or a link there.
    OtherKind,
    /// Two links to different places.
    OtherTarget,
    /// Two names of one side differ only in the case of letters.
    SameLetters,
    /// A folder that the masks keep out.
    Excluded,
    Unreadable(String),
}

impl Note {
    pub fn text(&self) -> String {
        tr(match self {
            Note::None => return String::new(),
            Note::SameDate => "The same date, but different contents",
            Note::BothChanged => "Both have changed since the last time",
            Note::NoHistory => "It is not known which of them has changed",
            Note::TargetNewer => "The file that would be replaced is newer",
            Note::DeletedThere => "It was on the other side the last time",
            Note::OtherKind => "A folder, a file and a link cannot replace each other by themselves",
            Note::OtherTarget => "The links lead to different places",
            Note::SameLetters => "Names that differ only in the case of letters",
            Note::Excluded => "Excluded, it is not compared",
            Note::Unreadable(why) => return format!("{}: {why}", tr("It could not be read")),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    /// Path relative to both roots.
    pub rel: PathBuf,
    pub left: Option<Stat>,
    pub right: Option<Stat>,
    pub action: Action,
    /// What has been proposed.
    pub usual: Action,
    pub note: Note,
}

impl Item {
    fn is_folder(&self) -> bool {
        [&self.left, &self.right].into_iter().flatten().any(|s| s.thing == Thing::Folder)
    }

    /// What the user can choose.
    pub fn choices(&self) -> &'static [Action] {
        use Action::*;
        match (self.left.is_some(), self.right.is_some()) {
            _ if self.action == Unchecked => &[],
            // A whole folder is not replaced by one click.
            (true, true) if self.is_folder() => &[Conflict, Skip],
            (true, true) => &[ToRight, ToLeft, Skip],
            (true, false) => &[ToRight, DeleteLeft, Skip],
            (false, _) => &[ToLeft, DeleteRight, Skip],
        }
    }

    /// The next one when the user clicks the arrow.
    pub fn cycle(&mut self) {
        let all = self.choices();
        if !all.is_empty() {
            let next = all.iter().position(|a| *a == self.action).map_or(0, |i| i + 1);
            self.action = all[next % all.len()];
        }
    }

    /// Whether that is possible.
    pub fn set(&mut self, action: Action) -> bool {
        let ok = action == self.usual || self.choices().contains(&action);
        if ok {
            self.action = action;
        }
        ok
    }

    /// Notes exactly which versions these are, so that new contents under the old date are
    /// found later. A file that is not as in the listing any more keeps its old mark.
    fn note_versions(&mut self, left: &Path, right: &Path) {
        for (root, stat) in [(left, &mut self.left), (right, &mut self.right)] {
            let Some(s) = stat.as_mut().filter(|s| !fs::is_remote(root) && !s.stamp.is_exact()) else { continue };
            if let Some(now) = Stamp::exact(&root.join(&self.rel)).filter(|now| *now == s.stamp) {
                s.stamp = now;
            }
        }
    }

    /// The side that would be replaced or deleted: whether it is the left one.
    fn at_stake(&self) -> Option<bool> {
        match self.action {
            Action::ToRight | Action::DeleteRight => self.right.is_some().then_some(false),
            Action::ToLeft | Action::DeleteLeft => self.left.is_some().then_some(true),
            _ => None,
        }
    }

    /// The newer one replaces the older one, if there are two files.
    pub fn take_newer(&mut self) -> bool {
        let (Some(l), Some(r)) = (&self.left, &self.right) else { return false };
        let (a, b) = (l.modified, r.modified);
        let files = l.thing == Thing::File && r.thing == Thing::File;
        files && !near(a, b) && self.set(if a > b { Action::ToRight } else { Action::ToLeft })
    }

    /// The file that would be replaced is newer than the one that is copied.
    fn loses_newer(&self) -> bool {
        let (Some(l), Some(r)) = (&self.left, &self.right) else { return false };
        !near(l.modified, r.modified)
            && match self.action {
                Action::ToRight => r.modified > l.modified,
                Action::ToLeft => l.modified > r.modified,
                _ => false,
            }
    }

    /// How much is copied.
    fn bytes(&self) -> u64 {
        match self.action {
            Action::ToRight => self.left.as_ref().map_or(0, |s| s.size),
            Action::ToLeft => self.right.as_ref().map_or(0, |s| s.size),
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    #[default]
    Both,
    ToRight,
    ToLeft,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub direction: Direction,
    /// One way: the target becomes an exact copy, what is only there goes. Both ways:
    /// what has been deleted on one side since the last time goes on the other one.
    pub delete: bool,
    pub subdirs: bool,
    pub by_content: bool,
    pub ignore_date: bool,
    /// Both ways: the newer file is the right one, if nothing else is known.
    pub newer: bool,
    /// Masks of files; empty means all.
    pub only: String,
    /// Masks of files and folders that stay out.
    pub except: String,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            direction: Direction::Both,
            delete: false,
            subdirs: true,
            by_content: false,
            ignore_date: false,
            newer: false,
            only: String::new(),
            except: String::new(),
        }
    }
}

impl Options {
    fn mirror(&self) -> bool {
        self.delete && self.direction != Direction::Both
    }

    /// Equal means that they really are, as far as size and date can tell.
    fn is_reliable(&self) -> bool {
        self.by_content || !self.ignore_date
    }
}

/// The masks. `None` lets everything in.
struct Wanted {
    only: Option<MaskList>,
    except: Option<MaskList>,
}

impl Wanted {
    fn new(opt: &Options) -> Wanted {
        let list = |text: &str| {
            let text = text.replace('|', ";");
            (!text.split(';').all(|m| m.trim().is_empty())).then(|| MaskList::new(&text, false))
        };
        Wanted { only: list(&opt.only), except: list(&opt.except) }
    }

    fn folder(&self, name: &str) -> bool {
        self.except.as_ref().is_none_or(|m| !m.matches(name))
    }

    fn file(&self, name: &str) -> bool {
        self.folder(name) && self.only.as_ref().is_none_or(|m| m.matches(name))
    }

    /// Whether a comparison looks at it.
    fn path(&self, rel: &str, folder: bool, subdirs: bool) -> bool {
        let mut names: Vec<&str> = rel.split(['/', '\\']).collect();
        let last = names.pop().unwrap_or_default();
        (subdirs || names.is_empty() && !folder)
            && names.iter().all(|n| self.folder(n))
            && if folder { self.only.is_none() && self.folder(last) } else { self.file(last) }
    }
}

/// FAT stores times with a precision of two seconds.
const TOLERANCE: Duration = Duration::from_secs(2);

fn near(a: SystemTime, b: SystemTime) -> bool {
    a.duration_since(b).unwrap_or_else(|e| e.duration()) <= TOLERANCE
}

/// Folders that must not be synchronised, and why.
pub fn refuse(left: &Path, right: &Path) -> Option<String> {
    for d in [left, right] {
        if fs::read_dir(d).is_err() {
            return Some(format!("{}: {}", tr("The folder is not available"), fs::show(d)));
        }
    }
    let same = |a: &Path, b: &Path| a == b || fsutil::same_file(a, b);
    if same(left, right) || fsutil::is_inside(left, right) && fsutil::is_inside(right, left) {
        return Some(tr("Both sides show the same folder"));
    }
    // One folder may have several addresses, such as a drive and a share.
    let inside = |a: &Path, b: &Path| {
        fsutil::is_inside(a, b) || !fs::is_remote(a) && !fs::is_remote(b) && fs::ancestors(a).skip(1).any(|p| same(p, b))
    };
    (inside(left, right) || inside(right, left)).then(|| tr("One of the folders is inside the other one"))
}

/// The result of a comparison.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub items: Vec<Item>,
    /// Files that the masks keep out.
    pub left_out: u64,
    /// One of the sides has nothing at all: left, right.
    pub empty: [bool; 2],
    /// Folders that are on both sides.
    folders: Vec<PathBuf>,
    options: Options,
}

fn folds(left: &Path, right: &Path) -> bool {
    !cfg!(target_os = "linux") && !fs::is_remote(left) && !fs::is_remote(right)
}

fn key(rel: &Path, fold: bool) -> PathBuf {
    match rel.to_str() {
        Some(s) if fold => PathBuf::from(s.to_lowercase()),
        _ => rel.to_path_buf(),
    }
}

pub fn scan(
    left: &Path,
    right: &Path,
    opt: &Options,
    base: Option<&Base>,
    cancel: &AtomicBool,
    seen: &AtomicU64,
) -> io::Result<Scan> {
    let wanted = Wanted::new(opt);
    // One file may be written differently on both sides.
    let fold = folds(left, right);
    let key = |rel: &Path| key(rel, fold);
    let [l, r] = [left, right].map(|root| {
        let mut side = Side::default();
        let walk = Walk { root, subdirs: opt.subdirs, wanted: &wanted, cancel, seen };
        walk.folder(Path::new(""), &mut side)?;
        // A disk that has gone meanwhile looks empty at the end.
        fs::read_dir(root).map(|_| side)
    });
    let (l, r) = (l?, r?);
    let new = |rel: &Path| Item {
        rel: rel.to_path_buf(),
        left: None,
        right: None,
        action: Action::Conflict,
        usual: Action::Conflict,
        note: Note::None,
    };
    let mut all: BTreeMap<PathBuf, Item> = BTreeMap::new();
    let mut unchecked: BTreeMap<PathBuf, (PathBuf, Note)> = BTreeMap::new();
    for (side, is_left) in [(&l, true), (&r, false)] {
        for (rel, stat) in &side.items {
            let item = all.entry(key(rel)).or_insert_with(|| new(rel));
            let place = if is_left { &mut item.left } else { &mut item.right };
            if place.is_some() {
                unchecked.insert(key(rel), (rel.clone(), Note::SameLetters));
            }
            *place = Some(stat.clone());
        }
        for (rel, note) in &side.unchecked {
            unchecked.entry(key(rel)).or_insert_with(|| (rel.clone(), note.clone()));
        }
    }

    // A folder here, a file or a link there: what is in the folder must not be
    // written through the link, so the user has to decide.
    let mut mixed = HashSet::new();
    let mut both = Vec::new();
    for (folders, others, is_left) in [(&l.folders, &r, true), (&r.folders, &l, false)] {
        let names: HashMap<PathBuf, &(PathBuf, Stat)> =
            others.items.iter().chain(&others.hidden).map(|i| (key(&i.0), i)).collect();
        let same: HashSet<PathBuf> = others.folders.iter().map(|f| key(&f.rel)).collect();
        for f in folders {
            let k = key(&f.rel);
            let stat = Some(f.stat.clone());
            if let Some((_, other)) = names.get(&k) {
                let (left, right) = if is_left { (stat, Some(other.clone())) } else { (Some(other.clone()), stat) };
                all.insert(k.clone(), Item { left, right, note: Note::OtherKind, ..new(&f.rel) });
                mixed.insert(k);
            } else if same.contains(&k) {
                if is_left {
                    both.push(f.rel.clone());
                }
            } else if f.whole && wanted.only.is_none() {
                let (left, right) = if is_left { (stat, None) } else { (None, stat) };
                all.insert(k, Item { left, right, ..new(&f.rel) });
            }
        }
    }
    let within = |k: &Path, set: &dyn Fn(&Path) -> bool| k.ancestors().skip(1).any(set);
    all.retain(|k, _| mixed.is_empty() || !within(k, &|a| mixed.contains(a)));

    // Nothing is concluded from what has not been seen, on both sides.
    if !unchecked.is_empty() {
        all.retain(|k, _| !unchecked.contains_key(k) && !within(k, &|a| unchecked.contains_key(a)));
        let top: Vec<_> = unchecked.iter().filter(|(k, _)| !within(k, &|a| unchecked.contains_key(a) || mixed.contains(a))).collect();
        for (k, (rel, note)) in top {
            let (action, note) = (Action::Unchecked, note.clone());
            all.insert(k.clone(), Item { action, usual: action, note, ..new(rel) });
        }
    }

    let mut items = Vec::with_capacity(all.len());
    for (k, mut item) in all {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if item.action != Action::Unchecked && !mixed.contains(&k) {
            let known = base.and_then(|b| b.of(&k));
            // Before they are read.
            if opt.by_content && matches!((&item.left, &item.right), (Some(a), Some(b)) if a.size == b.size) {
                item.note_versions(left, right);
            }
            let judge = Judge { left, right, opt, cancel };
            let mut res = judge.item(&item, known);
            // A listing may be older than the file itself.
            if !matches!(res, Ok((Action::Equal, _))) && judge.refresh(&mut item) {
                res = judge.item(&item, known);
            }
            (item.action, item.note) = match res {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(e) => (Action::Unchecked, Note::Unreadable(crate::ops::describe(&e))),
                Ok(r) => r,
            };
            item.usual = item.action;
        }
        items.push(item);
    }
    // A folder does not go if something in it is still needed.
    let gone = |i: &Item| matches!(i.action, Action::DeleteLeft | Action::DeleteRight);
    let kept: HashSet<PathBuf> =
        items.iter().filter(|i| !gone(i)).flat_map(|i| i.rel.ancestors().skip(1).map(Path::to_path_buf)).collect();
    for i in items.iter_mut().filter(|i| gone(i) && kept.contains(&i.rel)) {
        i.action = if i.action == Action::DeleteLeft { Action::ToRight } else { Action::ToLeft };
        i.usual = i.action;
    }
    let uncertain = items.iter_mut().filter(|i| !matches!(i.action, Action::Equal | Action::Unchecked));
    note_all(left, right, &mut uncertain.collect::<Vec<_>>(), cancel);
    Ok(Scan {
        items,
        left_out: l.left_out + r.left_out,
        empty: [l.is_empty(), r.is_empty()],
        folders: both,
        options: opt.clone(),
    })
}

/// [`Item::note_versions`] for many of them. Each file has to be opened.
fn note_all(left: &Path, right: &Path, items: &mut [&mut Item], cancel: &AtomicBool) {
    let part = items.len().div_ceil(crate::threads::reading(left)).max(64);
    std::thread::scope(|s| {
        for part in items.chunks_mut(part) {
            s.spawn(move || {
                for i in part.iter_mut().take_while(|_| !cancel.load(Ordering::Relaxed)) {
                    i.note_versions(left, right);
                }
            });
        }
    });
}

/// A file that will be replaced or deleted, and about which the comparison does not know
/// enough to notice every change.
pub struct Stake {
    index: usize,
    left: bool,
    path: PathBuf,
    stamp: Stamp,
}

/// `only`: just these rows.
pub fn stakes(left: &Path, right: &Path, items: &[Item], only: Option<&HashSet<usize>>) -> Vec<Stake> {
    let marked = items.iter().enumerate().filter(|(i, _)| only.is_none_or(|o| o.contains(i)));
    let stake = |(index, i): (usize, &Item)| {
        let is_left = i.at_stake()?;
        let (root, stat) = if is_left { (left, &i.left) } else { (right, &i.right) };
        let stamp = stat.as_ref().map(|s| &s.stamp).filter(|s| !s.is_exact())?;
        Some(Stake { index, left: is_left, path: root.join(&i.rel), stamp: stamp.clone() })
    };
    marked.filter_map(stake).collect()
}

/// From now on their changes are noticed. This looks at the files, so it takes its time.
pub fn guard(mut stakes: Vec<Stake>) -> Vec<Stake> {
    for s in stakes.iter_mut().filter(|s| !fs::is_remote(&s.path)) {
        if let Some(now) = Stamp::exact(&s.path).filter(|now| *now == s.stamp) {
            s.stamp = now;
        }
    }
    let (mut done, rest): (Vec<Stake>, Vec<Stake>) = stakes.into_iter().partition(|s| s.stamp.is_exact());
    let files: Vec<(PathBuf, u64)> = rest.iter().map(|s| (s.path.clone(), s.stamp.size())).collect();
    let witnesses = Witness::of_many(&files);
    done.extend(rest.into_iter().zip(witnesses).map(|(s, w)| Stake { stamp: s.stamp.watched(w), ..s }));
    done
}

impl Scan {
    /// Takes over what [`guard`] knows about its files.
    pub fn watch(&mut self, stakes: Vec<Stake>) {
        for s in stakes {
            let Some(item) = self.items.get_mut(s.index) else { continue };
            if let Some(stat) = if s.left { &mut item.left } else { &mut item.right } {
                stat.stamp = s.stamp;
            }
        }
    }
}

struct Judge<'a> {
    left: &'a Path,
    right: &'a Path,
    opt: &'a Options,
    cancel: &'a AtomicBool,
}

impl Judge<'_> {
    /// Asks the files themselves. Tells whether something is different then.
    fn refresh(&self, item: &mut Item) -> bool {
        let mut changed = false;
        for (root, stat) in [(self.left, &mut item.left), (self.right, &mut item.right)] {
            let Some(old) = stat.as_mut().filter(|s| s.thing == Thing::File && !fs::is_remote(root)) else { continue };
            if let Ok(m) = fs::symlink_metadata(root.join(&item.rel)) {
                let new = Stat::new(Thing::File, &m);
                if m.is_file() && new != *old {
                    changed |= new.size != old.size || new.modified != old.modified;
                    *old = new;
                }
            }
        }
        changed
    }

    fn item(&self, item: &Item, known: Option<&Known>) -> io::Result<(Action, Note)> {
        let opt = self.opt;
        Ok(match (&item.left, &item.right) {
            (Some(a), None) => self.single(a, known.map(|k| k.0), true),
            (None, Some(b)) => self.single(b, known.map(|k| k.1), false),
            (Some(a), Some(b)) => match (&a.thing, &b.thing) {
                (Thing::File, Thing::File) => self.files(&item.rel, a, b, known)?,
                // The time of a link says nothing about where it leads.
                (Thing::Link(x), Thing::Link(y)) if x == y || counterparts((x, self.left), (y, self.right)) => {
                    (Action::Equal, Note::None)
                }
                (Thing::Link(_), Thing::Link(_)) if opt.mirror() => (self.forward(), Note::None),
                (Thing::Link(_), Thing::Link(_)) => (Action::Conflict, Note::OtherTarget),
                _ => (Action::Conflict, Note::OtherKind),
            },
            (None, None) => (Action::Unchecked, Note::None),
        })
    }

    fn forward(&self) -> Action {
        if self.opt.direction == Direction::ToLeft { Action::ToLeft } else { Action::ToRight }
    }

    /// Only one side has it.
    fn single(&self, stat: &Stat, known: Option<Mark>, is_left: bool) -> (Action, Note) {
        let (copy, delete) = if is_left { (Action::ToRight, Action::DeleteLeft) } else { (Action::ToLeft, Action::DeleteRight) };
        if self.opt.direction != Direction::Both {
            return match () {
                _ if copy == self.forward() => (copy, Note::None),
                _ if self.opt.delete => (delete, Note::None),
                _ => (Action::Skip, Note::None),
            };
        }
        let Some(known) = known else { return (copy, Note::None) };
        // A folder goes only if nothing is left in it.
        let same = match stat.thing {
            Thing::File => known == stat.mark(),
            Thing::Folder => true,
            Thing::Link(_) => false,
        };
        (if same && self.opt.delete { delete } else { copy }, Note::DeletedThere)
    }

    fn files(&self, rel: &Path, a: &Stat, b: &Stat, known: Option<&Known>) -> io::Result<(Action, Note)> {
        let opt = self.opt;
        let same_date = near(a.modified, b.modified);
        let equal = a.size == b.size
            && if opt.by_content {
                same_content(&self.left.join(rel), &self.right.join(rel), self.cancel)?
            } else {
                opt.ignore_date || same_date
            };
        if equal {
            return Ok((Action::Equal, Note::None));
        }
        let left_newer = a.modified > b.modified;
        let changed = known.map(|k| (k.0 != a.mark(), k.1 != b.mark()));
        let forward = self.forward();
        Ok(match opt.direction {
            Direction::Both => match changed {
                Some((true, false)) => (Action::ToRight, Note::None),
                Some((false, true)) => (Action::ToLeft, Note::None),
                Some((true, true)) => (Action::Conflict, Note::BothChanged),
                _ if same_date => (Action::Conflict, Note::SameDate),
                None if opt.newer && !opt.ignore_date => (if left_newer { Action::ToRight } else { Action::ToLeft }, Note::None),
                _ => (Action::Conflict, Note::NoHistory),
            },
            _ => {
                let target_newer = !same_date && left_newer != (forward == Action::ToRight);
                // Only the source has changed since the last time.
                let sure = matches!((forward, changed), (Action::ToRight, Some((true, false))) | (Action::ToLeft, Some((false, true))));
                match () {
                    _ if sure => (forward, Note::None),
                    _ if opt.mirror() => (forward, if target_newer { Note::TargetNewer } else { Note::None }),
                    _ if same_date => (Action::Conflict, Note::SameDate),
                    _ if target_newer && !opt.ignore_date => (Action::Conflict, Note::TargetNewer),
                    _ => (forward, Note::None),
                }
            }
        })
    }
}

/// Links from one place in the folder to another. In a copy of the folder they lead
/// to the copy.
fn counterparts((x, left): (&Path, &Path), (y, right): (&Path, &Path)) -> bool {
    match (under(x, left), under(y, right)) {
        (Some(x), Some(y)) => under(&x, &y).is_some_and(|rest| rest.as_os_str().is_empty()),
        _ => false,
    }
}

#[derive(Default)]
struct Side {
    items: Vec<(PathBuf, Stat)>,
    /// Those that the masks leave out.
    hidden: Vec<(PathBuf, Stat)>,
    folders: Vec<Folder>,
    unchecked: Vec<(PathBuf, Note)>,
    left_out: u64,
}

struct Folder {
    rel: PathBuf,
    stat: Stat,
    /// Everything in it is known and takes part.
    whole: bool,
}

impl Side {
    fn is_empty(&self) -> bool {
        self.items.is_empty() && self.hidden.is_empty() && self.folders.is_empty() && self.unchecked.is_empty()
    }
}

struct Walk<'a> {
    root: &'a Path,
    subdirs: bool,
    wanted: &'a Wanted,
    cancel: &'a AtomicBool,
    seen: &'a AtomicU64,
}

impl Walk<'_> {
    /// Returns whether everything in it takes part.
    fn folder(&self, rel: &Path, out: &mut Side) -> io::Result<bool> {
        // Either all of it is known or nothing.
        let list = fs::read_dir(self.root.join(rel)).and_then(|d| d.collect::<io::Result<Vec<_>>>());
        let list = match list {
            Err(e) if !rel.as_os_str().is_empty() => {
                out.unchecked.push((rel.to_path_buf(), Note::Unreadable(crate::ops::describe(&e))));
                return Ok(false);
            }
            list => list?,
        };
        let mut whole = true;
        for item in list {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.seen.fetch_add(1, Ordering::Relaxed);
            let shown = fs::show_name(&item.file_name());
            let rel = rel.join(item.file_name());
            let looked = item.metadata().and_then(|m| {
                let link = m.file_type().is_symlink();
                Ok(if link { Stat::new(Thing::Link(fs::read_link(self.root.join(&rel))?), &m) } else { Stat::new(if m.is_dir() { Thing::Folder } else { Thing::File }, &m) })
            });
            let stat = match looked {
                Ok(s) => s,
                Err(e) => {
                    whole = false;
                    out.unchecked.push((rel, Note::Unreadable(crate::ops::describe(&e))));
                    continue;
                }
            };
            if stat.thing == Thing::Folder {
                if !self.wanted.folder(&shown) {
                    whole = false;
                    out.unchecked.push((rel, Note::Excluded));
                    continue;
                }
                let all = self.subdirs && self.folder(&rel, out)?;
                whole &= all;
                out.folders.push(Folder { rel, stat, whole: all });
            } else if self.wanted.file(&shown) {
                out.items.push((rel, stat));
            } else {
                whole = false;
                out.left_out += 1;
                out.hidden.push((rel, stat));
            }
        }
        Ok(whole)
    }
}

// ------------------------------------------------------------ What is done

/// The parts of what is going to happen, for the question before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    ToRight,
    ToLeft,
    Replaced,
    /// They are among the replaced ones, too.
    ReplacedNewer,
    DeletedLeft,
    DeletedRight,
    Conflicts,
    Skipped,
    /// The user wants only some of the rows.
    NotMarked,
    Unchecked,
}

impl Part {
    pub fn title(self) -> String {
        tr(match self {
            Part::ToRight => "Copied to the right",
            Part::ToLeft => "Copied to the left",
            Part::Replaced => "Of them, replace an existing file",
            Part::ReplacedNewer => "Of them, replace a NEWER file",
            Part::DeletedLeft => "Deleted on the left",
            Part::DeletedRight => "Deleted on the right",
            Part::Conflicts => "Conflicts without a decision, nothing happens",
            Part::Skipped => "Skipped",
            Part::NotMarked => "Not marked, nothing happens",
            Part::Unchecked => "Not checked, nothing happens",
        })
    }

    pub fn is_dangerous(self) -> bool {
        matches!(self, Part::ReplacedNewer | Part::DeletedLeft | Part::DeletedRight)
    }
}

/// What will be done with the items, as indices, and how much is copied. Empty parts
/// are left out. `only`: just these rows.
pub fn parts(items: &[Item], only: Option<&HashSet<usize>>) -> Vec<(Part, Vec<usize>, u64)> {
    use Part::*;
    let order = [ToRight, ToLeft, Replaced, ReplacedNewer, DeletedLeft, DeletedRight, Conflicts, Skipped, NotMarked, Unchecked];
    let mut out = order.map(|p| (p, Vec::new(), 0));
    for (i, item) in items.iter().enumerate() {
        let marked = only.is_none_or(|o| o.contains(&i));
        let part = match item.action {
            Action::Equal => continue,
            Action::Unchecked => Unchecked,
            _ if !marked => NotMarked,
            Action::ToRight => ToRight,
            Action::ToLeft => ToLeft,
            Action::DeleteLeft => DeletedLeft,
            Action::DeleteRight => DeletedRight,
            Action::Conflict => Conflicts,
            Action::Skip => Skipped,
        };
        let mut add = |part: Part| {
            let at = &mut out[order.iter().position(|p| *p == part).unwrap()];
            at.1.push(i);
            at.2 += item.bytes();
        };
        add(part);
        if matches!(part, ToRight | ToLeft) && item.left.is_some() && item.right.is_some() {
            add(Replaced);
            if item.loses_newer() {
                add(ReplacedNewer);
            }
        }
    }
    out.into_iter().filter(|p| !p.1.is_empty()).collect()
}

/// `only`: just these rows.
pub fn steps(left: &Path, right: &Path, items: &[Item], only: Option<&HashSet<usize>>) -> Vec<SyncStep> {
    let marked = |i: usize| only.is_none_or(|o| o.contains(&i));
    // A folder stays if something in it does.
    let mut kept: HashSet<&Path> = HashSet::new();
    for (i, item) in items.iter().enumerate() {
        if !marked(i) || !matches!(item.action, Action::DeleteLeft | Action::DeleteRight) {
            kept.extend(item.rel.ancestors().skip(1));
        }
    }
    let (mut folders, mut copies, mut files, mut empty) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (_, i) in items.iter().enumerate().filter(|(i, _)| marked(*i)) {
        let (l, r) = (left.join(&i.rel), right.join(&i.rel));
        let stamp = |s: &Option<Stat>| s.as_ref().map(|s| s.stamp.clone());
        let copy = |from: PathBuf, to: PathBuf, root: &Path, a: &Option<Stat>, b: &Option<Stat>| match a {
            Some(s) if s.thing == Thing::Folder => (true, SyncStep::Folder { from, to, root: root.into() }),
            _ => (false, SyncStep::Copy { from, to, root: root.into(), from_seen: stamp(a), to_seen: stamp(b) }),
        };
        let delete = |path: PathBuf, root: &Path, other: PathBuf, other_root: &Path, s: &Option<Stat>| {
            let folder = s.as_ref().is_some_and(|s| s.thing == Thing::Folder);
            let step = SyncStep::Delete {
                path,
                root: root.into(),
                // The date of a folder changes with what is in it.
                seen: stamp(s).filter(|_| !folder),
                other: Some((other_root.into(), other)),
            };
            (folder, step)
        };
        let deleted = match i.action {
            Action::ToRight | Action::ToLeft => {
                let (folder, step) = match i.action {
                    Action::ToRight => copy(l, r, right, &i.left, &i.right),
                    _ => copy(r, l, left, &i.right, &i.left),
                };
                if folder { &mut folders } else { &mut copies }.push(step);
                continue;
            }
            Action::DeleteLeft => delete(l, left, r, right, &i.left),
            Action::DeleteRight => delete(r, right, l, left, &i.right),
            Action::Equal | Action::Conflict | Action::Skip | Action::Unchecked => continue,
        };
        match deleted {
            (false, step) => files.push(step),
            (true, step) if !kept.contains(&*i.rel) => empty.push(step),
            _ => {}
        }
    }
    // What is deeper goes first.
    empty.reverse();
    // New copies are there before something goes.
    [folders, copies, files, empty].concat()
}

// ------------------------------------------------------------ The last time

type Mark = (u64, u64);
type Known = (Mark, Mark);

/// Sizes and dates of what was equal on both sides. It tells which side has changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Base {
    known: HashMap<PathBuf, Known>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Head {
    left: String,
    right: String,
}

/// Pairs of folders that are remembered.
const PAIRS: usize = 100;

/// The file for two folders, and whether they are the other way round there.
fn place(dir: &Path, left: &Path, right: &Path) -> (PathBuf, Head, bool) {
    let name = |p: &Path| {
        let real = fsutil::real_place(p).unwrap_or_else(|_| p.to_path_buf());
        let text = fs::show(&real);
        if folds(left, right) { text.to_lowercase() } else { text }
    };
    let (l, r) = (name(left), name(right));
    let turned = l > r;
    let (left, right) = if turned { (r, l) } else { (l, r) };
    // FNV-1a; the folders themselves are in the file, too.
    let hash = left.bytes().chain([0]).chain(right.bytes()).fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    (dir.join(format!("{hash:016x}.jsonl")), Head { left, right }, turned)
}

impl Base {
    fn of(&self, key: &Path) -> Option<&Known> {
        self.known.get(key)
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// Nothing is known if something is wrong with the file.
    pub fn load(dir: &Path, left: &Path, right: &Path) -> Base {
        let (file, head, turned) = place(dir, left, right);
        let read = || -> Option<Base> {
            let mut lines = io::BufReader::new(std::fs::File::open(file).ok()?).lines();
            if serde_json::from_str::<Head>(&lines.next()?.ok()?).ok()? != head {
                return None;
            }
            let mut known = HashMap::new();
            for line in lines {
                let (rel, a, b): (String, Mark, Mark) = serde_json::from_str(&line.ok()?).ok()?;
                known.insert(PathBuf::from(rel), if turned { (b, a) } else { (a, b) });
            }
            Some(Base { known })
        };
        read().unwrap_or_default()
    }

    /// Adds what a comparison has found.
    pub fn learn(&mut self, left: &Path, right: &Path, scan: &Scan) {
        if !scan.options.is_reliable() {
            return;
        }
        let fold = folds(left, right);
        let wanted = Wanted::new(&scan.options);
        let mut there: HashSet<PathBuf> = scan.folders.iter().map(|f| key(f, fold)).collect();
        let mut unchecked = HashSet::new();
        for i in &scan.items {
            let set = if i.action == Action::Unchecked { &mut unchecked } else { &mut there };
            set.insert(key(&i.rel, fold));
        }
        // What is on neither side is forgotten, if the comparison has looked for it.
        self.known.retain(|k, (a, _)| {
            there.contains(k)
                || k.ancestors().any(|a| unchecked.contains(a))
                || !k.to_str().is_some_and(|rel| wanted.path(rel, *a == FOLDER, scan.options.subdirs))
        });
        for f in scan.folders.iter().filter(|f| f.to_str().is_some()) {
            self.known.insert(key(f, fold), (FOLDER, FOLDER));
        }
        for i in scan.items.iter().filter(|i| i.usual == Action::Equal && i.rel.to_str().is_some()) {
            if let (Some(a), Some(b)) = (&i.left, &i.right) {
                if a.thing == Thing::File && b.thing == Thing::File {
                    self.known.insert(key(&i.rel, fold), (a.mark(), b.mark()));
                }
            }
        }
    }

    pub fn save(&self, dir: &Path, left: &Path, right: &Path) -> io::Result<()> {
        let (file, head, turned) = place(dir, left, right);
        std::fs::create_dir_all(dir)?;
        let new = file.with_extension("tmp");
        let mut out = io::BufWriter::new(std::fs::File::create(&new)?);
        serde_json::to_writer(&mut out, &head)?;
        for (rel, (a, b)) in &self.known {
            let (a, b) = if turned { (b, a) } else { (a, b) };
            out.write_all(b"\n")?;
            serde_json::to_writer(&mut out, &(rel.to_string_lossy(), a, b))?;
        }
        out.into_inner().map_err(|e| e.into_error())?;
        std::fs::rename(&new, &file)?;
        // The pairs that have not been used for the longest time go.
        let mut all: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(dir)?
            .flatten()
            .filter(|i| i.path().extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|i| Some((i.metadata().ok()?.modified().ok()?, i.path())))
            .collect();
        all.sort();
        for (_, old) in all.iter().take(all.len().saturating_sub(PAIRS)) {
            let _ = std::fs::remove_file(old);
        }
        Ok(())
    }
}

/// Stands for a folder.
const FOLDER: Mark = (u64::MAX, 0);

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(tempfile::TempDir);

    impl Dir {
        fn new() -> Dir {
            let d = Dir(tempfile::tempdir().unwrap());
            for s in ["l", "r"] {
                std::fs::create_dir_all(d.p(s)).unwrap();
            }
            d
        }
        fn p(&self, s: &str) -> PathBuf {
            self.0.path().join(s)
        }
        /// `age` in minutes.
        fn put(&self, name: &str, text: &str, age: u64) {
            let p = self.p(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            std::fs::File::options().write(true).open(p).unwrap().set_modified(start - Duration::from_secs(age * 60)).unwrap();
        }
        fn scan(&self, opt: &Options, base: Option<&Base>) -> Scan {
            scan(&self.p("l"), &self.p("r"), opt, base, &AtomicBool::new(false), &AtomicU64::new(0)).unwrap()
        }
        fn look(&self, opt: &Options, base: Option<&Base>) -> BTreeMap<String, (Action, Note)> {
            let all = self.scan(opt, base).items;
            all.into_iter().map(|i| (i.rel.to_string_lossy().replace('\\', "/"), (i.action, i.note))).collect()
        }
    }

    /// Where the file system does not tell about a change, the question does.
    #[test]
    fn changes_during_the_question() {
        use crate::ops::{Answer, Job, Op, Phase, Question, Since};
        for kind in ["like-fat", "like-far"] {
            let d = Dir::new();
            let (l, r) = (d.p("l"), d.p(&format!("r/{kind}")));
            for name in ["edited", "kept", "gone", "stays"] {
                if !["gone", "stays"].contains(&name) {
                    d.put(&format!("l/{name}"), "NEW1", 0);
                }
                d.put(&format!("r/{kind}/{name}"), "BASE", 9);
            }
            let mut all = scan(&l, &r, &mode(Direction::ToRight, true), None, &AtomicBool::new(false), &AtomicU64::new(0)).unwrap();
            let open = stakes(&l, &r, &all.items, None);
            assert_eq!(open.len(), 4, "{kind}");
            // What the system has to tell about the new files.
            std::thread::sleep(Duration::from_millis(200));
            all.watch(guard(open));
            std::thread::sleep(Duration::from_millis(500));
            for name in ["edited", "stays"] {
                let time = std::fs::metadata(r.join(name)).unwrap().modified().unwrap();
                std::fs::write(r.join(name), "EDIT").unwrap();
                fs::set_modified(&r.join(name), time).unwrap();
            }
            std::thread::sleep(Duration::from_millis(200));
            let op = Op::spawn(Job::Sync { steps: steps(&l, &r, &all.items, None), trash: false });
            let mut asked = Vec::new();
            let p = loop {
                let s = op.snapshot();
                if s.phase == Phase::Finished {
                    break s;
                }
                if let Some(Question::FileExists { target, since, .. }) = s.question {
                    asked.push((target.path.file_name().unwrap().to_owned(), since));
                    op.answer(Answer::Skip);
                }
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(asked, [("edited".into(), Some(Since::Comparison))], "{kind}");
            assert!(p.errors.len() == 1 && p.errors[0].contains("stays"), "{kind} {p:?}");
            let read = |n: &str| std::fs::read_to_string(r.join(n)).unwrap_or_default();
            assert_eq!(["edited", "kept", "gone", "stays"].map(read), ["EDIT", "NEW1", "", "EDIT"], "{kind}");
        }
    }

    fn mode(direction: Direction, delete: bool) -> Options {
        Options { direction, delete, ..Default::default() }
    }

    #[test]
    fn what_each_direction_does() {
        use {Action::*, Note as N};
        let d = Dir::new();
        for side in ["l", "r"] {
            d.put(&format!("{side}/same"), "1", 0);
        }
        d.put("l/newer", "22", 0);
        d.put("r/newer", "1", 50);
        d.put("l/older", "22", 50);
        d.put("r/older", "1", 0);
        d.put("l/date", "22", 0);
        d.put("r/date", "1", 0);
        d.put("l/sub/left", "1", 0);
        d.put("r/right/file", "1", 0);
        std::fs::create_dir_all(d.p("l/empty/deep")).unwrap();
        let expect = |opt: Options, want: [(&str, Action, Note); 10]| {
            let got = d.look(&opt, None);
            let want: BTreeMap<String, (Action, Note)> = want.into_iter().map(|(n, a, w)| (n.into(), (a, w))).collect();
            assert_eq!(got, want, "{opt:?}");
        };
        expect(mode(Direction::Both, false), [
            ("same", Equal, N::None), ("newer", Conflict, N::NoHistory), ("older", Conflict, N::NoHistory), ("date", Conflict, N::SameDate),
            ("sub", ToRight, N::None), ("sub/left", ToRight, N::None), ("right", ToLeft, N::None), ("right/file", ToLeft, N::None),
            ("empty", ToRight, N::None), ("empty/deep", ToRight, N::None),
        ]);
        expect(Options { newer: true, ..Default::default() }, [
            ("same", Equal, N::None), ("newer", ToRight, N::None), ("older", ToLeft, N::None), ("date", Conflict, N::SameDate),
            ("sub", ToRight, N::None), ("sub/left", ToRight, N::None), ("right", ToLeft, N::None), ("right/file", ToLeft, N::None),
            ("empty", ToRight, N::None), ("empty/deep", ToRight, N::None),
        ]);
        expect(mode(Direction::ToRight, false), [
            ("same", Equal, N::None), ("newer", ToRight, N::None), ("older", Conflict, N::TargetNewer), ("date", Conflict, N::SameDate),
            ("sub", ToRight, N::None), ("sub/left", ToRight, N::None), ("right", Skip, N::None), ("right/file", Skip, N::None),
            ("empty", ToRight, N::None), ("empty/deep", ToRight, N::None),
        ]);
        expect(mode(Direction::ToLeft, true), [
            ("same", Equal, N::None), ("newer", ToLeft, N::TargetNewer), ("older", ToLeft, N::None), ("date", ToLeft, N::None),
            ("sub", DeleteLeft, N::None), ("sub/left", DeleteLeft, N::None), ("right", ToLeft, N::None), ("right/file", ToLeft, N::None),
            ("empty", DeleteLeft, N::None), ("empty/deep", DeleteLeft, N::None),
        ]);
    }

    #[test]
    fn contents_and_dates() {
        let d = Dir::new();
        d.put("l/sneaky", "1", 0);
        d.put("r/sneaky", "2", 0);
        d.put("l/moved", "1", 0);
        d.put("r/moved", "1", 9);
        let get = |opt: Options| d.look(&opt, None);
        assert_eq!(get(Options::default())["sneaky"].0, Action::Equal);
        assert_eq!(get(Options { by_content: true, ..Default::default() })["sneaky"], (Action::Conflict, Note::SameDate));
        assert_eq!(get(Options { by_content: true, ..Default::default() })["moved"].0, Action::Equal);
        assert_eq!(get(Options::default())["moved"].0, Action::Conflict);
        assert_eq!(get(Options { ignore_date: true, ..Default::default() })["moved"].0, Action::Equal);
    }

    /// What was equal once tells which side has changed.
    #[test]
    fn the_last_time() {
        let d = Dir::new();
        for name in ["a", "b", "both", "gone", "changed", "dir/file"] {
            d.put(&format!("l/{name}"), "1", 9);
            d.put(&format!("r/{name}"), "1", 9);
        }
        let mut base = Base::default();
        base.learn(&d.p("l"), &d.p("r"), &d.scan(&Options::default(), None));
        // An old version came back, so the date is no help.
        d.put("l/a", "old", 99);
        d.put("r/b", "new", 1);
        d.put("l/both", "22", 1);
        d.put("r/both", "333", 0);
        std::fs::remove_file(d.p("r/gone")).unwrap();
        std::fs::remove_file(d.p("r/changed")).unwrap();
        d.put("l/changed", "22", 1);
        std::fs::remove_dir_all(d.p("l/dir")).unwrap();
        // It survives the way to the disk, also with the sides exchanged.
        let store = d.p("store");
        base.save(&store, &d.p("l"), &d.p("r")).unwrap();
        assert_eq!(Base::load(&store, &d.p("l"), &d.p("r")), base);
        let turned = Base::load(&store, &d.p("r"), &d.p("l"));
        assert!(turned.known.len() == base.known.len() && !turned.is_empty());
        assert!(Base::load(&store, &d.p("l"), &d.p("store")).is_empty());

        let got = d.look(&Options::default(), Some(&base));
        let of = |n: &str| got[n].clone();
        assert_eq!((of("a").0, of("b").0, of("both")), (Action::ToRight, Action::ToLeft, (Action::Conflict, Note::BothChanged)));
        assert_eq!(of("gone"), (Action::ToRight, Note::DeletedThere));
        let got = d.look(&mode(Direction::Both, true), Some(&base));
        let of = |n: &str| got[n].0;
        // A changed one is not deleted.
        assert_eq!((of("gone"), of("changed"), of("dir"), of("dir/file")), (Action::DeleteLeft, Action::ToRight, Action::DeleteRight, Action::DeleteRight));

        // Conflicts keep what is known about them, what has gone on both sides does not.
        let known = base.known.len();
        std::fs::remove_file(d.p("l/gone")).unwrap();
        base.learn(&d.p("l"), &d.p("r"), &d.scan(&Options { only: "*.txt".into(), ..Default::default() }, None));
        assert_eq!(base.known.len(), known);
        base.learn(&d.p("l"), &d.p("r"), &d.scan(&Options::default(), None));
        assert_eq!(base.known.len(), known - 1);
        assert_eq!(d.look(&Options::default(), Some(&base))["both"].1, Note::BothChanged);
    }

    /// Nothing is concluded from what is not known.
    #[test]
    fn unchecked_branches() {
        let d = Dir::new();
        d.put("r/keep/file", "1", 0);
        d.put("r/node_modules/x", "1", 0);
        d.put("l/other/a.txt", "1", 0);
        d.put("r/mine/a.tmp", "1", 0);
        d.put("r/mine/a.txt", "1", 0);
        let opt = Options { except: "node_modules;*.tmp".into(), ..mode(Direction::ToRight, true) };
        let got = d.look(&opt, None);
        assert_eq!(got["node_modules"], (Action::Unchecked, Note::Excluded));
        assert!(!got.contains_key("node_modules/x") && !got.contains_key("mine/a.tmp"));
        // The folder has more than what goes.
        assert!(!got.contains_key("mine") && got["mine/a.txt"].0 == Action::DeleteRight);
        let s = d.scan(&opt, None);
        assert_eq!((s.left_out, s.empty), (1, [false, false]));
        let gone: Vec<String> = steps(&d.p("l"), &d.p("r"), &s.items, None)
            .iter()
            .filter_map(|s| if let SyncStep::Delete { path, .. } = s { Some(path.strip_prefix(d.p("r")).unwrap().to_string_lossy().replace('\\', "/")) } else { None })
            .collect();
        assert_eq!(gone, ["keep/file", "mine/a.txt", "keep"]);
        // A side that is not there is an error, not an empty folder.
        std::fs::remove_dir_all(d.p("l")).unwrap();
        assert!(scan(&d.p("l"), &d.p("r"), &opt, None, &AtomicBool::new(false), &AtomicU64::new(0)).is_err());
        assert!(refuse(&d.p("l"), &d.p("r")).is_some());
    }

    #[test]
    fn a_folder_stays_if_something_in_it_does() {
        let d = Dir::new();
        d.put("r/x/a", "1", 0);
        d.put("r/x/y/b", "1", 0);
        let mut items = d.scan(&mode(Direction::ToRight, true), None).items;
        let count = |items: &[Item], only: Option<&HashSet<usize>>| steps(&d.p("l"), &d.p("r"), items, only).len();
        assert_eq!((items.len(), count(&items, None)), (4, 4));
        let b = items.iter().position(|i| i.rel.ends_with("b")).unwrap();
        assert!(items[b].set(Action::Skip));
        assert_eq!(count(&items, None), 1);
        assert_eq!(parts(&items, None).iter().map(|p| (p.0, p.1.len())).collect::<Vec<_>>(), [(Part::DeletedRight, 3), (Part::Skipped, 1)]);
        assert_eq!(parts(&items, Some(&HashSet::from([b]))).iter().map(|p| (p.0, p.1.len())).collect::<Vec<_>>(), [(Part::Skipped, 1), (Part::NotMarked, 3)]);
    }

    #[test]
    fn folders_that_are_refused() {
        let d = Dir::new();
        d.put("l/in/x", "1", 0);
        assert_eq!(refuse(&d.p("l"), &d.p("r")), None);
        assert!(refuse(&d.p("l"), &d.p("l")).is_some());
        assert!(refuse(&d.p("l"), &d.p("l/in")).is_some() && refuse(&d.p("l/in"), &d.p("l")).is_some());
        // Under another name.
        crate::fsutil::tests::link_dir(&d.p("l"), &d.p("alias"));
        assert!(refuse(&d.p("alias"), &d.p("l")).is_some() && refuse(&d.p("alias/in"), &d.p("l")).is_some());
    }

    /// Links are compared themselves, nothing is done behind them.
    #[test]
    fn links() {
        let d = Dir::new();
        d.put("out/guard", "1", 0);
        for l in ["l/only", "l/both", "r/both", "l/mixed"] {
            crate::fsutil::tests::link_dir(&d.p("out"), &d.p(l));
        }
        // A link on one side and a folder on the other one.
        d.put("r/mixed/inside", "2", 0);
        for delete in [false, true] {
            let got = d.look(&Options { by_content: true, ..mode(Direction::ToRight, delete) }, None);
            let list: Vec<(&str, Action)> = got.iter().map(|(n, a)| (&**n, a.0)).collect();
            assert_eq!(list, [("both", Action::Equal), ("mixed", Action::Conflict), ("only", Action::ToRight)], "{delete}");
        }
    }
}
