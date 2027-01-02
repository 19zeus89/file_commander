//! The history of operations: what has been done with which files, so that the user
//! can read it, repeat what has failed and take something back.
//!
//! Each operation has a file of its own with one line of JSON for the operation and
//! one for each thing. Contents of files, passwords and keys are never in it.

use crate::drives::has_trash;
use crate::filter::CopyOptions;
use crate::format::date_full;
use crate::ops::{describe, DeleteMode, Job};
use crate::{fs, fsutil, tr};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// More than this is not remembered about one operation.
pub const MOST: usize = 20_000;
/// So many operations.
const FILES: usize = 500;
/// So many bytes are compared before the question whether to take something back.
const AT_ONCE: u64 = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Did {
    Copied,
    Moved,
    Renamed,
    /// A folder has been made at the target.
    Folder,
    Appended,
    Deleted,
    Skipped,
    Failed,
}

impl Did {
    pub fn name(self) -> String {
        tr(match self {
            Did::Copied => "Copied",
            Did::Moved => "Moved",
            Did::Renamed => "Renamed",
            Did::Folder => "Folder created",
            Did::Appended => "Appended",
            Did::Deleted => "Deleted",
            Did::Skipped => "Skipped",
            Did::Failed => "Failed",
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub did: Did,
    #[serde(with = "path")]
    pub from: PathBuf,
    #[serde(with = "path", default, skip_serializing_if = "is_none")]
    pub to: PathBuf,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// Of a copy, so that a changed one is not deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<(u64, u64)>,
    /// What the file system has noted about the copy, see [`fsutil::change_time`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<i64>,
    /// Something else had this place before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
}

/// The end of a path says more than its beginning.
fn shorter(path: &str, most: usize) -> String {
    let n = path.chars().count();
    if n <= most {
        return path.into();
    }
    let end: String = path.chars().skip(n - most.saturating_sub(1)).collect();
    // Not from the middle of a name, if possible.
    let cut = end.find(['/', '\\']).filter(|&i| i + 1 < end.len()).unwrap_or(0);
    format!("…{}", &end[cut..])
}

fn is_none(p: &Path) -> bool {
    p.as_os_str().is_empty()
}

/// A name that is no proper text gets replacement signs. Nothing is found under such
/// a path later, so nothing happens to a wrong file.
mod path {
    use super::*;
    pub fn serialize<S: serde::Serializer>(p: &Path, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&p.to_string_lossy())
    }
    pub fn deserialize<'a, D: serde::Deserializer<'a>>(d: D) -> Result<PathBuf, D::Error> {
        String::deserialize(d).map(PathBuf::from)
    }
}

pub fn stamp(size: u64, modified: Option<SystemTime>) -> (u64, u64) {
    let time = modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
    (size, time.map_or(0, |t| t.as_secs()))
}

impl Item {
    pub fn new(did: Did, from: &Path, to: &Path) -> Item {
        Item { did, from: from.into(), to: to.into(), why: String::new(), stamp: None, changed: None, replaced: false }
    }

    pub fn line(&self) -> String {
        self.brief(usize::MAX)
    }

    /// With paths of at most so many characters.
    pub fn brief(&self, most: usize) -> String {
        let mut text = format!("{}: {}", self.did.name(), shorter(&fs::show(&self.from), most));
        if !is_none(&self.to) {
            text += &format!(" → {}", shorter(&fs::show(&self.to), most));
        }
        if !self.why.is_empty() {
            text += &format!(" ({})", self.why.replace('\n', " "));
        }
        text
    }
}

/// What can be started again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Copy,
    Move,
    Rename,
    Trash,
    Delete,
    Wipe,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum End {
    Done,
    /// Something was left out or has failed.
    Partly,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    #[serde(skip)]
    pub file: PathBuf,
    /// Seconds.
    pub time: u64,
    pub kind: Kind,
    /// In English, it is translated when it is shown.
    pub title: String,
    #[serde(with = "path")]
    pub from: PathBuf,
    /// The number of things the user has chosen.
    pub count: usize,
    #[serde(with = "path")]
    pub to: PathBuf,
    pub end: End,
    pub done: u64,
    pub skipped: u64,
    pub failed: u64,
    #[serde(default)]
    pub options: CopyOptions,
    #[serde(default)]
    pub notes: Vec<String>,
    /// There were too many things for the list.
    #[serde(default)]
    pub cut: bool,
    #[serde(default)]
    pub undone: bool,
}

struct Place {
    dir: PathBuf,
    days: u32,
}

static PLACE: Mutex<Option<Place>> = Mutex::new(None);

/// Where the history is and how many days it is kept. 0 days: nothing is written.
/// Without this call nothing is written, either.
pub fn keep(dir: PathBuf, days: u32) {
    *PLACE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Place { dir, days });
}

fn dir() -> Option<(PathBuf, u32)> {
    PLACE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| (p.dir.clone(), p.days))
}

pub fn is_on() -> bool {
    dir().is_some_and(|d| d.1 > 0)
}

impl Record {
    /// `None` for what does not change any files.
    pub fn new(job: &Job) -> Option<Record> {
        let first = |paths: &[PathBuf]| paths.first().and_then(|p| fs::parent(p)).unwrap_or(Path::new("")).to_path_buf();
        let none = PathBuf::new;
        let (kind, title, from, count, to) = match job {
            Job::Copy { sources, dest, moving, .. } => {
                (if *moving { Kind::Move } else { Kind::Copy }, "", first(sources), sources.len(), dest.clone())
            }
            Job::Place { pairs, moving, .. } => {
                let to = pairs.first().and_then(|p| fs::parent(&p.1)).unwrap_or(Path::new("")).to_path_buf();
                let from: Vec<PathBuf> = pairs.iter().take(1).map(|p| p.0.clone()).collect();
                (if *moving { Kind::Move } else { Kind::Copy }, "", first(&from), pairs.len(), to)
            }
            Job::Rename(pairs) => match &pairs[..] {
                [(from, to)] => (Kind::Rename, "", from.clone(), 1, to.clone()),
                _ => (Kind::Rename, "", first(&pairs.iter().take(1).map(|p| p.0.clone()).collect::<Vec<_>>()), pairs.len(), none()),
            },
            Job::Delete { paths, mode } => {
                let kind = match mode {
                    DeleteMode::Trash => Kind::Trash,
                    DeleteMode::Permanent => Kind::Delete,
                    DeleteMode::Wipe => Kind::Wipe,
                };
                (kind, "", first(paths), paths.len(), none())
            }
            Job::Extract { file, dest, .. } => (Kind::Other, "Extracting", file.clone(), 1, dest.clone()),
            Job::Pack { sources, target, .. } => (Kind::Other, "Packing", first(sources), sources.len(), target.clone()),
            Job::PackEach { pairs, .. } => {
                let from: Vec<PathBuf> = pairs.iter().take(1).map(|p| p.0.clone()).collect();
                let to = pairs.first().and_then(|p| fs::parent(&p.1)).map_or_else(none, Path::to_path_buf);
                (Kind::Other, "Packing", first(&from), pairs.len(), to)
            }
            Job::ChangeArchive { file, change } => {
                let what = if change.rename.is_empty() { "Creating a folder" } else { "Renaming" };
                (Kind::Other, what, file.clone(), change.rename.len() + change.folders.len(), none())
            }
            Job::DeleteInArchive { file, picks } => (Kind::Other, "Deleting", file.clone(), picks.len(), none()),
            Job::Split { file, dest, .. } => (Kind::Other, "Splitting", file.clone(), 1, dest.clone()),
            Job::Combine { first, target } => (Kind::Other, "Combining", first.clone(), 1, target.clone()),
            Job::Sync { steps, .. } => (Kind::Other, "Synchronizing", none(), steps.len(), none()),
            Job::Attributes { paths, .. } => (Kind::Other, "Changing attributes", first(paths), paths.len(), none()),
            Job::Undo(undo) => {
                let all = undo.renames.iter().chain(&undo.moves).chain(&undo.aside).map(|p| &p.0);
                let first = all.chain(undo.copies.iter().map(|c| &c.path)).next();
                (Kind::Other, "Undoing", first.and_then(|p| fs::parent(p)).map_or_else(none, Path::to_path_buf), undo.count(), none())
            }
            _ => return None,
        };
        let options = match job {
            Job::Copy { options, .. } | Job::Place { options, .. } => options.clone(),
            _ => CopyOptions::default(),
        };
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
        Some(Record {
            file: none(),
            time,
            kind,
            title: title.into(),
            from,
            count,
            to,
            end: End::Done,
            done: 0,
            skipped: 0,
            failed: 0,
            options,
            notes: Vec::new(),
            cut: false,
            undone: false,
        })
    }

    pub fn action(&self) -> String {
        tr(match self.kind {
            Kind::Copy => "Copying",
            Kind::Move => "Moving",
            Kind::Rename => "Renaming",
            Kind::Trash => "Moving to the recycle bin",
            Kind::Delete => "Deleting",
            Kind::Wipe => "Wiping",
            Kind::Other => &self.title,
        })
    }

    pub fn date(&self) -> String {
        date_full(Some(SystemTime::UNIX_EPOCH + Duration::from_secs(self.time)))
    }

    pub fn place(&self) -> String {
        self.brief_place(usize::MAX)
    }

    /// With paths of at most so many characters.
    pub fn brief_place(&self, most: usize) -> String {
        let mut text = shorter(&fs::show(&self.from), most);
        if self.count > 1 {
            text += &format!(" ({}: {})", tr("Items"), self.count);
        }
        if !is_none(&self.to) {
            text += &format!(" → {}", shorter(&fs::show(&self.to), most));
        }
        text
    }

    pub fn result(&self) -> String {
        if self.undone {
            return tr("Undone");
        }
        if self.end == End::Done && self.skipped + self.failed == 0 {
            return format!("{}: {}", tr("Done"), self.done);
        }
        let mut text = tr(match self.end {
            End::Done => "Done",
            End::Partly => "Partly",
            End::Cancelled => "Stopped",
        });
        for (name, n) in [("done", self.done), ("skipped", self.skipped), ("failed", self.failed)] {
            if n > 0 {
                text += &format!(", {}: {n}", tr(name));
            }
        }
        text
    }

    /// Everything as text, for the clipboard.
    pub fn details(&self, items: &[Item]) -> String {
        let mut lines = vec![format!("{}  {}", self.date(), self.action()), self.place(), self.result()];
        lines.extend(self.notes.iter().cloned());
        if self.cut {
            lines.push(tr("There were too many files, only a part of them is listed."));
        }
        lines.push(String::new());
        lines.extend(items.iter().map(Item::line));
        lines.join("\n")
    }

    /// A folder to go to.
    pub fn folder(&self) -> Option<PathBuf> {
        let near = |p: &Path| match () {
            _ if is_none(p) => None,
            _ if fs::is_dir(p) => Some(p.to_path_buf()),
            _ => fs::parent(p).filter(|d| fs::is_dir(d)).map(Path::to_path_buf),
        };
        near(&self.to).or_else(|| near(&self.from))
    }
}

fn lines(record: &Record, items: &[Item]) -> io::Result<Vec<u8>> {
    let mut out = serde_json::to_vec(record)?;
    out.push(b'\n');
    for i in items {
        serde_json::to_writer(&mut out, i)?;
        out.push(b'\n');
    }
    Ok(out)
}

/// Failures are not told: the operation itself is what matters.
pub fn write(mut record: Record, items: &[Item]) {
    let Some((dir, days)) = dir().filter(|d| d.1 > 0) else { return };
    static N: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let name = format!("{millis:014}-{}-{}.jsonl", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    record.file = dir.join(name);
    let _ = std::fs::create_dir_all(&dir);
    let _ = lines(&record, items).and_then(|text| std::fs::write(&record.file, text));
    clean(&dir, days);
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|i| i.path());
    let mut all: Vec<PathBuf> = all.filter(|p| p.extension().is_some_and(|e| e == "jsonl")).collect();
    // The names begin with the time.
    all.sort();
    all.reverse();
    all
}

/// Deletes what is too old.
fn clean(dir: &Path, days: u32) {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let first = now.saturating_sub(days as u128 * 24 * 3600 * 1000);
    for (i, f) in files(dir).iter().enumerate() {
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        let time = name.split('-').next().and_then(|t| t.parse::<u128>().ok());
        if i >= FILES || time.is_some_and(|t| t < first) {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// The last operation comes first.
pub fn list() -> Vec<Record> {
    let Some((dir, days)) = dir() else { return Vec::new() };
    if days > 0 {
        clean(&dir, days);
    }
    let read = |file: PathBuf| {
        let mut line = String::new();
        io::BufReader::new(std::fs::File::open(&file).ok()?).read_line(&mut line).ok()?;
        serde_json::from_str::<Record>(&line).ok().map(|r| Record { file, ..r })
    };
    files(&dir).into_iter().filter_map(read).collect()
}

pub fn items(record: &Record) -> Vec<Item> {
    let Ok(file) = std::fs::File::open(&record.file) else { return Vec::new() };
    let lines = io::BufReader::new(file).lines().skip(1).map_while(Result::ok);
    lines.filter_map(|l| serde_json::from_str(&l).ok()).collect()
}

pub fn clear() {
    if let Some((dir, _)) = dir() {
        for f in files(&dir) {
            let _ = std::fs::remove_file(f);
        }
    }
}

fn mark_undone(file: &Path) -> io::Result<()> {
    let text = std::fs::read_to_string(file)?;
    let (first, rest) = text.split_once('\n').unwrap_or((&text, ""));
    let record = Record { undone: true, ..serde_json::from_str(first)? };
    let mut new = serde_json::to_vec(&record)?;
    new.push(b'\n');
    new.extend(rest.as_bytes());
    let tmp = file.with_extension("tmp");
    std::fs::File::create(&tmp)?.write_all(&new)?;
    std::fs::rename(&tmp, file)
}

/// The operation for what has failed, or why there is none.
pub fn retry(record: &Record, items: &[Item]) -> Result<Job, String> {
    let failed = || items.iter().filter(|i| i.did == Did::Failed);
    if failed().next().is_none() {
        return Err(tr("Nothing has failed"));
    }
    let pairs: Vec<_> = failed().filter(|i| !is_none(&i.to)).map(|i| (i.from.clone(), i.to.clone())).collect();
    match record.kind {
        Kind::Copy | Kind::Move if !pairs.is_empty() => {
            Ok(Job::Place { pairs, exists: crate::ops::Exists::Ask, moving: record.kind == Kind::Move, options: record.options.clone() })
        }
        Kind::Rename if !pairs.is_empty() => Ok(Job::Rename(pairs)),
        Kind::Trash | Kind::Delete | Kind::Wipe => {
            let mode = match record.kind {
                Kind::Trash => DeleteMode::Trash,
                Kind::Wipe => DeleteMode::Wipe,
                _ => DeleteMode::Permanent,
            };
            Ok(Job::Delete { paths: failed().map(|i| i.from.clone()).collect(), mode })
        }
        _ => Err(tr("This cannot be repeated from here, start it again in the panel")),
    }
}

pub const CHANGED: &str = "It has been changed since then";
pub const GONE: &str = "It is no longer there";
const MAYBE: &str = "It may have been changed since then, this cannot be checked";

/// A copy that was made, and how it was then.
#[derive(Clone, Debug)]
pub struct Copy {
    pub path: PathBuf,
    pub from: PathBuf,
    stamp: Option<(u64, u64)>,
    changed: Option<i64>,
    /// So much has to be read to be sure.
    pub read: u64,
}

pub enum Look {
    Same,
    /// The size and the date are the same, which says little about the contents.
    Unsure(u64),
    /// It is another file now.
    Left(&'static str),
}

impl Copy {
    pub fn look(&self) -> Look {
        let meta = match fs::symlink_metadata(&self.path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Look::Left(GONE),
            Err(_) => return Look::Left(MAYBE),
        };
        let link = meta.file_type().is_symlink();
        // Links are remembered without a size and a date.
        if link && self.stamp == Some((0, 0)) {
            return Look::Same;
        }
        if link || meta.is_dir() || !unchanged(self.stamp, &meta) {
            return Look::Left(CHANGED);
        }
        match self.changed {
            Some(old) if fsutil::change_time(&self.path) == Some(old) => Look::Same,
            // There is nothing in it that could get lost.
            _ if meta.len() == 0 && !self.has_more() => Look::Same,
            _ => Look::Unsure(meta.len()),
        }
    }

    /// Whether something has been added beside the contents, or this cannot be told.
    pub fn has_more(&self) -> bool {
        fsutil::has_more(&self.path, &self.from).unwrap_or(true)
    }

    /// The reason if the copy is not the same as the original: one of both is not as
    /// it was.
    pub fn why_not(&self) -> &'static str {
        if fs::metadata(&self.from).is_ok_and(|m| unchanged(self.stamp, &m)) { CHANGED } else { MAYBE }
    }

    /// Like `look`, but reads files that are not too large at once. `budget` is for
    /// all of them.
    fn look_closely(&mut self, budget: &mut u64) -> Look {
        let look = self.look();
        let Look::Unsure(size) = look else { return look };
        self.read = size;
        if size > *budget || fs::is_remote(&self.path) || fs::is_remote(&self.from) {
            return look;
        }
        *budget -= size;
        match (fs::read(&self.from), fs::read(&self.path)) {
            (Ok(a), Ok(b)) if a == b && !self.has_more() => Look::Same,
            _ => Look::Left(self.why_not()),
        }
    }
}

/// How to take an operation back. Everything is looked at again when it runs.
#[derive(Clone, Debug, Default)]
pub struct Undo {
    file: PathBuf,
    /// All or none.
    pub renames: Vec<(PathBuf, PathBuf)>,
    /// Back to the old place.
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub copies: Vec<Copy>,
    /// So many of them are compared with their originals first.
    unsure: usize,
    /// Folders that go if they are empty then, and what they were made of.
    pub folders: Vec<(PathBuf, PathBuf)>,
    /// They had to make room, one after the other.
    pub aside: Vec<(PathBuf, PathBuf)>,
    /// What stays as it is, and why.
    pub left: Vec<(PathBuf, String)>,
    pub trash: bool,
    /// Something was moved, so its folders are needed again.
    moving: bool,
}

impl Undo {
    pub fn count(&self) -> usize {
        self.renames.len() + self.moves.len() + self.copies.len() + self.aside.len()
    }

    pub fn needs_folders(&self) -> bool {
        self.moving
    }

    pub fn finished(&self) {
        let _ = mark_undone(&self.file);
    }

    /// What will happen, for the question before it.
    pub fn text(&self) -> String {
        let mut lines = Vec::new();
        for (what, n) in [
            ("Names that will be given back", self.renames.len() + self.aside.len()),
            ("Moved back to the old place", self.moves.len()),
            // The question has to be right if they are really deleted.
            (if self.trash { "Copies that go to the recycle bin" } else { "Copies that will be deleted" }, self.copies.len()),
        ] {
            if n > 0 {
                lines.push(format!("{}: {n}", tr(what)));
            }
        }
        if self.unsure > 0 {
            lines.push(format!("{}: {}", tr("Compared with the originals first, changed ones stay"), self.unsure));
        }
        if !self.left.is_empty() {
            lines.push(format!("\n{}: {}", tr("Stays as it is"), self.left.len()));
            lines.extend(self.left.iter().take(5).map(|(p, why)| format!("{}: {why}", fs::show(p))));
            if self.left.len() > 5 {
                lines.push("…".into());
            }
        }
        lines.join("\n")
    }
}

/// Looks whether an operation can be taken back; otherwise tells why not. `trash`:
/// copies go to the recycle bin where there is one.
pub fn undo(record: &Record, items: &[Item], trash: bool) -> Result<Undo, String> {
    match record.kind {
        _ if record.undone => return Err(tr("This has been undone already")),
        Kind::Trash => return Err(tr("The files are in the recycle bin, they can be restored there")),
        Kind::Delete => return Err(tr("What is deleted without the recycle bin cannot be restored")),
        Kind::Wipe => return Err(tr("What is wiped cannot be restored")),
        Kind::Other => return Err(tr("Only copying, moving and renaming can be undone")),
        _ if record.cut => return Err(tr("There were too many files to remember all of them")),
        _ => {}
    }
    let mut u = Undo { file: record.file.clone(), trash, moving: record.kind == Kind::Move, ..Undo::default() };
    let whole = record.kind == Kind::Rename && items.iter().all(|i| i.did == Did::Renamed);
    // What makes room for something that comes back.
    let leaving: HashSet<&Path> = items.iter().filter(|i| i.did != Did::Skipped && i.did != Did::Failed).map(|i| &*i.to).collect();
    let free = |p: &Path| fs::symlink_metadata(p).is_err() || leaving.contains(p);
    let mut budget = AT_ONCE;
    for i in items.iter().rev() {
        let mut stay = |why: &str| u.left.push((i.to.clone(), tr(why)));
        match i.did {
            Did::Skipped | Did::Failed | Did::Deleted => {}
            Did::Appended => stay("Something was appended to it, that cannot be taken out"),
            Did::Folder => u.folders.push((i.to.clone(), i.from.clone())),
            Did::Copied if i.replaced => stay("It has replaced another file, which cannot be restored"),
            Did::Copied => {
                let mut c = Copy { path: i.to.clone(), from: i.from.clone(), stamp: i.stamp, changed: i.changed, read: 0 };
                match c.look_closely(&mut budget) {
                    Look::Left(why) => stay(why),
                    look => {
                        u.unsure += matches!(look, Look::Unsure(_)) as usize;
                        u.copies.push(c);
                    }
                }
            }
            _ if fs::symlink_metadata(&i.to).is_err() => stay(GONE),
            Did::Moved | Did::Renamed if !free(&i.from) => stay("The old place is taken"),
            Did::Renamed if whole => u.renames.push((i.to.clone(), i.from.clone())),
            Did::Renamed => u.aside.push((i.to.clone(), i.from.clone())),
            Did::Moved => u.moves.push((i.to.clone(), i.from.clone())),
        }
    }
    // Names may be swapped, so a part of them is not enough.
    if whole && !u.left.is_empty() {
        let (path, why) = &u.left[0];
        return Err(format!("{}: {why}", fs::show(path)));
    }
    if u.count() == 0 {
        return Err(match u.left.first() {
            Some((path, why)) => format!("{}: {why}", fs::show(path)),
            None => tr("Nothing has been changed"),
        });
    }
    u.trash = trash && u.copies.iter().all(|c| has_trash(&c.path));
    Ok(u)
}

/// Some file systems keep only even seconds.
fn unchanged(stamp: Option<(u64, u64)>, meta: &fs::Metadata) -> bool {
    let now = self::stamp(meta.len(), meta.modified().ok());
    stamp.is_some_and(|old| old.0 == now.0 && old.1.abs_diff(now.1) <= 2)
}

/// Why something has failed, in one line.
pub fn reason(e: &io::Error) -> String {
    describe(e).replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_show_their_end() {
        assert_eq!(shorter("C:/one/two", 10), "C:/one/two");
        assert_eq!(shorter("C:/one/two/three.txt", 13), "…/three.txt");
        assert_eq!(shorter("C:/a-very-long-name.txt", 9), "…name.txt");
        assert_eq!(shorter("я/ю/я.txt", 6), "…я.txt");
    }
}
