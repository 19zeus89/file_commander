//! Search for files: by name, date, size, attributes and contents, also inside of
//! archives, and the search for equal files.

use crate::archive;
use crate::fs::{self, File};
use crate::mask::MaskList;
use crate::{threads, tr};
use crate::{Entry, Location};
use chrono::{Local, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// The attributes in the order of [`Query::attributes`].
pub const ATTRIBUTES: [&str; 7] =
    ["Archive attribute", "Read-only", "Hidden", "System", "Folder", "Compressed", "Encrypted"];
const FOLDER: usize = 4;
pub const TIME_UNITS: [&str; 6] = ["minutes", "hours", "days", "weeks", "months", "years"];
pub const SIZE_UNITS: [&str; 4] = ["bytes", "KB", "MB", "GB"];

/// What the user has typed; it can be saved as a template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    /// Several folders are separated by `;`.
    pub folder: String,
    pub masks: String,
    pub name_regex: bool,
    /// The masks are for the name without its extension.
    pub stem: bool,
    /// Files and folders, only files, only folders.
    pub kind: usize,
    pub archives: bool,
    /// Links to folders: not followed, only inside of the searched folders, everywhere.
    pub links: usize,
    pub hidden: bool,
    /// How many levels below the folder are looked at.
    pub depth: Option<usize>,

    pub with_text: bool,
    pub text: String,
    pub words: bool,
    pub case: bool,
    pub regex: bool,
    pub hex: bool,
    /// Files that do not have the text.
    pub without: bool,
    pub ansi: bool,
    pub oem: bool,
    pub utf16: bool,
    pub utf8: bool,
    /// Also the texts of docx, xlsx, odt, epub and so on.
    pub office: bool,

    pub by_date: bool,
    pub date_from: String,
    pub date_to: String,
    /// Not older than; the units are [`TIME_UNITS`].
    pub by_newer: bool,
    pub newer: String,
    pub newer_unit: usize,
    pub by_older: bool,
    pub older: String,
    pub older_unit: usize,

    pub by_size: bool,
    /// Equal, larger, smaller, between.
    pub size_kind: usize,
    pub size: String,
    pub size_to: String,
    pub size_unit: usize,

    /// Has to be set, must not be set or does not matter.
    pub attributes: [Option<bool>; 7],

    pub duplicates: bool,
    pub same_name: bool,
    pub same_size: bool,
    pub same_content: bool,
}

impl Default for Query {
    fn default() -> Self {
        Query {
            folder: String::new(),
            masks: "*".into(),
            name_regex: false,
            stem: false,
            kind: 0,
            archives: false,
            links: 0,
            hidden: true,
            depth: None,
            with_text: false,
            text: String::new(),
            words: false,
            case: false,
            regex: false,
            hex: false,
            without: false,
            ansi: true,
            oem: true,
            utf16: true,
            utf8: true,
            office: true,
            by_date: false,
            date_from: String::new(),
            date_to: String::new(),
            by_newer: false,
            newer: "1".into(),
            newer_unit: 2,
            by_older: false,
            older: "1".into(),
            older_unit: 2,
            by_size: false,
            size_kind: 0,
            size: "1".into(),
            size_to: String::new(),
            size_unit: 1,
            attributes: [None; 7],
            duplicates: false,
            same_name: true,
            same_size: true,
            same_content: false,
        }
    }
}

impl Query {
    /// Prepares the search in the folders and files; the error is for the user.
    pub fn params(&self, roots: Vec<PathBuf>) -> Result<Params, String> {
        let mut p = Params {
            roots,
            names: Names::new(&self.masks, self.name_regex)?,
            stem: self.stem,
            kind: self.kind,
            archives: self.archives && !self.duplicates,
            links: self.links,
            among: None,
            hidden: self.hidden,
            depth: self.depth,
            content: None,
            newer: None,
            older: None,
            min_size: None,
            max_size: None,
            attributes: self.attributes,
            limits: Limits::default(),
            same: self.duplicates.then_some(Same {
                name: self.same_name || !self.same_size && !self.same_content,
                size: self.same_size || self.same_content,
                content: self.same_content,
            }),
        };
        if self.with_text && !self.text.is_empty() {
            p.content = Some(Arc::new(Content::new(self)?));
        }
        self.dates(&mut p)?;
        if self.by_size {
            let unit = 1024f64.powi(self.size_unit.min(3) as i32);
            let n = number(&self.size)?;
            let bytes = |n: f64| (n * unit) as u64;
            match self.size_kind {
                // As it is shown: 5 MB is everything that is rounded to it.
                0 if self.size_unit > 0 => {
                    p.min_size = Some(bytes((n - 0.5).max(0.0)));
                    p.max_size = Some(bytes(n + 0.5).saturating_sub(1));
                }
                0 => (p.min_size, p.max_size) = (Some(n as u64), Some(n as u64)),
                1 => p.min_size = Some(bytes(n).saturating_add(1)),
                2 if n <= 0.0 => return Err(tr("No file can be smaller")),
                2 => p.max_size = Some(bytes(n).saturating_sub(1)),
                _ => (p.min_size, p.max_size) = (Some(bytes(n)), Some(bytes(number(&self.size_to)?))),
            }
        }
        Ok(p)
    }

    fn dates(&self, p: &mut Params) -> Result<(), String> {
        let mut newer = |t: Option<SystemTime>| p.newer = p.newer.max(t);
        if self.by_date && !self.date_from.trim().is_empty() {
            newer(moment(parse_date(&self.date_from)?.0));
        }
        if self.by_newer {
            newer(Some(ago(&self.newer, self.newer_unit)?));
        }
        let mut older = |t: Option<SystemTime>| p.older = p.older.into_iter().chain(t).min();
        if self.by_date && !self.date_to.trim().is_empty() {
            let (time, whole_day) = parse_date(&self.date_to)?;
            let step = if whole_day { TimeDelta::days(1) } else { TimeDelta::minutes(1) };
            older(time.checked_add_signed(step).and_then(moment));
        }
        if self.by_older {
            older(Some(ago(&self.older, self.older_unit)?));
        }
        Ok(())
    }
}

fn number(text: &str) -> Result<f64, String> {
    let n = text.trim().replace(',', ".").parse::<f64>().ok();
    n.filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| format!("{}: \"{text}\"", tr("Not a number")))
}

/// "28.12.2026", "2026-12-28", also with a time; tells whether there is no time.
pub fn parse_date(text: &str) -> Result<(NaiveDateTime, bool), String> {
    let text = text.trim().replace('/', ".");
    let (day, time) = text.split_once(' ').unwrap_or((&text, ""));
    let date = ["%d.%m.%Y", "%Y-%m-%d"].iter().find_map(|f| NaiveDate::parse_from_str(day, f).ok());
    // "26" means 2026.
    let date = date.and_then(|d| {
        use chrono::Datelike;
        if d.year() < 100 { d.with_year(d.year() + 2000) } else { Some(d) }
    });
    let time = match time.trim() {
        "" => Some(NaiveTime::MIN),
        t => ["%H:%M", "%H:%M:%S"].iter().find_map(|f| NaiveTime::parse_from_str(t, f).ok()),
    };
    match (date, time) {
        (Some(d), Some(t)) => Ok((d.and_time(t), !text.contains(' '))),
        _ => Err(format!("{}: \"{text}\"", tr("Not a date"))),
    }
}

fn moment(t: NaiveDateTime) -> Option<SystemTime> {
    Local.from_local_datetime(&t).earliest().map(SystemTime::from)
}

fn ago(text: &str, unit: usize) -> Result<SystemTime, String> {
    let n = number(text)?;
    let now = Local::now();
    let far = || format!("{}: \"{text}\"", tr("Not a number"));
    let minutes = [1.0, 60.0, 1440.0, 10080.0];
    let time = match minutes.get(unit) {
        Some(m) => TimeDelta::try_milliseconds((n * m * 60_000.0) as i64).and_then(|d| now.checked_sub_signed(d)),
        None => {
            let months = if unit == 4 { n } else { n * 12.0 };
            now.checked_sub_months(Months::new(months as u32))
        }
    };
    // Windows has no times before 1601.
    time.filter(|t| t.timestamp() > -11_000_000_000).map(SystemTime::from).ok_or_else(far)
}

/// The reason is in the last line, a picture of the place comes before it.
fn bad_regex(e: regex::Error) -> String {
    let text = e.to_string();
    let reason = text.lines().last().unwrap_or_default().trim_start_matches("error: ");
    format!("{}: {reason}", tr("Error in the regular expression"))
}

/// Which names are wanted.
#[derive(Clone, Debug)]
enum Names {
    Masks { masks: MaskList, not_in: MaskList },
    Regex(regex::Regex),
}

impl Names {
    fn new(text: &str, is_regex: bool) -> Result<Names, String> {
        if is_regex {
            let re = regex::RegexBuilder::new(text).case_insensitive(true).build();
            return re.map(Names::Regex).map_err(bad_regex);
        }
        // A part of a name is enough, only "name" in quotes is the whole one.
        let part = |m: &str| match m.trim() {
            "" => String::new(),
            m if m.len() > 1 && m.starts_with('"') && m.ends_with('"') => m[1..m.len() - 1].into(),
            m if m.contains(['*', '?']) => m.into(),
            m => format!("*{m}*"),
        };
        let parts = |s: &str| s.split(';').map(part).filter(|m| !m.is_empty()).collect::<Vec<_>>();
        let (inc, exc) = text.split_once('|').unwrap_or((text, ""));
        // `|name\` keeps out of the folders with the name.
        let (dirs, files): (Vec<&str>, Vec<&str>) =
            exc.split(';').map(str::trim).partition(|m| m.ends_with(['\\', '/']));
        let not_in = dirs.iter().map(|d| d.trim_end_matches(['\\', '/'])).filter(|d| !d.is_empty());
        let masks = format!("{}|{}", parts(inc).join(";"), parts(&files.join(";")).join(";"));
        Ok(Names::Masks {
            masks: MaskList::new(&masks, false),
            not_in: MaskList::new(&format!("|{}", not_in.collect::<Vec<_>>().join(";")), false),
        })
    }

    fn matches(&self, name: &str) -> bool {
        match self {
            Names::Masks { masks, .. } => masks.matches(name),
            Names::Regex(re) => re.is_match(name),
        }
    }

    fn enters(&self, dir: &str) -> bool {
        match self {
            Names::Masks { not_in, .. } => not_in.matches(dir),
            Names::Regex(_) => true,
        }
    }
}

/// What equal files have in common.
#[derive(Clone, Copy, Debug)]
struct Same {
    name: bool,
    size: bool,
    content: bool,
}

/// A checked [`Query`].
#[derive(Clone, Debug)]
pub struct Params {
    roots: Vec<PathBuf>,
    names: Names,
    stem: bool,
    kind: usize,
    archives: bool,
    links: usize,
    /// Only these are looked at, as they are now.
    among: Option<Arc<Vec<Found>>>,
    hidden: bool,
    depth: Option<usize>,
    content: Option<Arc<Content>>,
    newer: Option<SystemTime>,
    /// This moment itself is too late.
    older: Option<SystemTime>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    attributes: [Option<bool>; 7],
    same: Option<Same>,
    pub limits: Limits,
}

impl Params {
    /// Searches only what has been found before.
    pub fn among(mut self, found: Arc<Vec<Found>>) -> Params {
        // What is in an archive that was found has not been found.
        self.archives = false;
        self.among = Some(found);
        self
    }
}

/// How much is done for archives inside of archives. A small file can hide a very
/// large one.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How many archives may be inside of each other, without the first one.
    pub depth: usize,
    pub files: usize,
    /// Unpacked bytes.
    pub bytes: u64,
    pub time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { depth: 3, files: 100_000, bytes: 2 << 30, time: Duration::from_secs(300) }
    }
}

/// An archive that is searched, and where it is in the first one.
struct Inside<'a> {
    file: &'a Path,
    root: &'a Path,
    way: &'a str,
    level: usize,
    since: Instant,
}

impl Inside<'_> {
    fn full(&self, path: &str) -> String {
        if self.way.is_empty() { path.into() } else { format!("{}/{path}", self.way) }
    }

    fn show(&self, path: &str) -> String {
        let text = format!("{}/{}", fs::show(self.root), self.full(path));
        text.trim_end_matches('/').replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR)
    }
}

/// What has not been looked at, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Skipped {
    pub path: String,
    pub why: String,
}

/// More of them are only counted.
const SKIPPED: usize = 10_000;

/// Chooses among the results without looking at the disk.
#[derive(Clone, Debug)]
pub struct Sieve {
    /// Files and folders, only files, only folders.
    kind: usize,
    text: String,
    masks: Option<MaskList>,
}

impl Sieve {
    /// `*` and `?` make it a mask for names, anything else is a part of the path.
    pub fn new(text: &str, kind: usize) -> Sieve {
        let text = text.trim();
        let masks = text.contains(['*', '?']).then(|| MaskList::new(text, false));
        Sieve { kind, text: text.to_lowercase(), masks }
    }

    pub fn is_open(&self) -> bool {
        self.kind == 0 && self.text.is_empty()
    }

    pub fn lets(&self, f: &Found) -> bool {
        let kind = match self.kind {
            1 => !f.is_dir,
            2 => f.is_dir,
            _ => true,
        };
        kind && match &self.masks {
            Some(m) => m.matches(&f.name()),
            None => self.text.is_empty() || f.show().to_lowercase().contains(&self.text),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Found {
    /// The file, or the archive that has it.
    pub path: PathBuf,
    pub inner: Option<String>,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub is_dir: bool,
    /// Equal files have the same number.
    pub group: usize,
}

impl Found {
    pub fn show(&self) -> String {
        match &self.inner {
            Some(i) => format!("{}/{i}", fs::show(&self.path)).replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR),
            None => fs::show(&self.path),
        }
    }

    pub fn name(&self) -> String {
        self.place().1.unwrap_or_else(|| self.show())
    }

    /// Where it lies and its name there.
    pub fn place(&self) -> (Location, Option<String>) {
        match &self.inner {
            Some(inner) => {
                let (dir, name) = inner.rsplit_once('/').unwrap_or(("", inner));
                (Location::Archive { file: self.path.clone(), inner: dir.into() }, Some(name.into()))
            }
            None => {
                let dir = self.path.parent().unwrap_or(&self.path);
                (Location::Local(dir.to_path_buf()), self.path.file_name().map(fs::show_name))
            }
        }
    }

    /// How deep it lies inside of its archive; 1 is the top.
    pub fn depth(&self) -> Option<usize> {
        self.inner.as_ref().map(|i| i.trim_matches('/').split('/').count())
    }

    /// What a panel can show.
    pub fn paths(all: &[Found]) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        all.iter().map(|f| &f.path).filter(|p| seen.insert(*p)).cloned().collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub found: Vec<Found>,
    pub scanned: u64,
    pub current: String,
    pub finished: bool,
    /// The user has ended it, so there may be more.
    pub stopped: bool,
    /// How many places were not looked at, see [`Search::skipped`].
    pub skipped: usize,
}

/// The threads find the files in any order; this one is always the same: by
/// folder and name, also inside of archives.
fn in_order(found: &mut [Found]) {
    // A folder comes before its neighbours with a longer name: "a/b", then "a b".
    let plain = |s: String| s.to_lowercase().replace(['/', '\\'], "\0");
    found.sort_by_cached_key(|f| {
        let (place, name) = f.place();
        (plain(place.display()), name.unwrap_or_default().to_lowercase(), f.show())
    });
}

/// A search running in the background.
pub struct Search {
    status: Arc<Mutex<Status>>,
    skipped: Arc<Mutex<Vec<Skipped>>>,
    cancel: Arc<AtomicBool>,
    /// Equal files stand together.
    grouped: bool,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Search {
    pub fn start(p: Params) -> Search {
        let status = Arc::new(Mutex::new(Status::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let grouped = p.same.is_some();
        let skipped = Arc::new(Mutex::new(Vec::new()));
        let w = Worker {
            params: p,
            skipped: skipped.clone(),
            visited: Mutex::default(),
            links: Mutex::default(),
            all: Mutex::default(),
            status: status.clone(),
            cancel: cancel.clone(),
            large: Mutex::default(),
            nested: Default::default(),
        };
        std::thread::spawn(move || {
            w.walk();
            if let Some(same) = w.params.same {
                w.duplicates(same);
            }
            let mut s = w.status.lock().unwrap();
            if w.params.same.is_none() {
                in_order(&mut s.found);
            }
            s.finished = true;
            s.current.clear();
        });
        Search { status, skipped, cancel, grouped }
    }

    /// What has not been looked at so far.
    pub fn skipped(&self) -> Vec<Skipped> {
        self.skipped.lock().unwrap().clone()
    }

    /// The user has ended it before it was ready.
    pub fn is_stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        // Pressed too late it changes nothing.
        if !self.status.lock().unwrap().finished {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// New results, those from index `from` on. When the search has finished, all of
    /// them once more and in order.
    pub fn poll(&self, from: usize) -> Status {
        // It may take a while until the thread notices.
        let stopped = self.cancel.load(Ordering::Relaxed);
        let (mut status, sorted) = {
            let s = self.status.lock().unwrap();
            let finished = s.finished || stopped;
            let status = Status {
                found: s.found.get(if finished { 0 } else { from }..).unwrap_or_default().to_vec(),
                scanned: s.scanned,
                current: s.current.clone(),
                finished,
                stopped,
                skipped: s.skipped,
            };
            (status, s.finished || self.grouped)
        };
        if status.finished && !sorted {
            in_order(&mut status.found);
        }
        status
    }
}

/// Work for the threads that read files.
enum Job {
    Text(Entry),
    Archive(Entry),
}

struct Worker {
    params: Params,
    /// Those that may be equal, kept until the end.
    all: Mutex<Vec<Found>>,
    status: Arc<Mutex<Status>>,
    skipped: Arc<Mutex<Vec<Skipped>>>,
    /// Where the walk has been, if it follows links.
    visited: Mutex<HashSet<PathBuf>>,
    /// Links to folders and how deep they are. They wait until everything else has
    /// been looked at, so that a file is found where it really is.
    links: Mutex<Vec<(PathBuf, usize)>>,
    cancel: Arc<AtomicBool>,
    /// Belongs to the thread that reads a large file.
    large: Mutex<()>,
    /// Files, bytes and milliseconds that archives inside of archives have taken.
    nested: [AtomicU64; 3],
}

impl Worker {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn skip(&self, path: String, why: String) {
        if self.stopped() {
            return;
        }
        self.status.lock().unwrap().skipped += 1;
        let mut all = self.skipped.lock().unwrap();
        if all.len() < SKIPPED {
            all.push(Skipped { path, why });
        }
    }

    fn walk(&self) {
        if let Some(found) = self.params.among.clone() {
            return self.among(&found);
        }
        for root in &self.params.roots {
            self.crew(root, &|give| self.root(root, give));
        }
        // The links in the targets of links come last again.
        loop {
            let next = std::mem::take(&mut *self.links.lock().unwrap());
            if next.is_empty() || self.stopped() {
                return;
            }
            for (link, level) in next {
                if let Err(why) = self.may_follow(&link) {
                    self.skip(fs::show(&link), why);
                    continue;
                }
                self.crew(&link, &|give| self.dir(&link, level, give));
            }
        }
    }

    /// Whether a link stays inside of the borders.
    fn may_follow(&self, link: &Path) -> Result<(), String> {
        let real = crate::fsutil::real_place(link).map_err(|e| crate::ops::describe(&e))?;
        let inside = |r: &PathBuf| crate::fsutil::real_place(r).is_ok_and(|r| crate::fsutil::is_inside(&real, &r));
        if self.params.links < 2 && !self.params.roots.iter().any(inside) {
            return Err(tr("The link leads out of the searched folders"));
        }
        Ok(())
    }

    /// Several threads read the files that the walk through folders gives them.
    fn crew(&self, place: &Path, walk: &dyn Fn(&dyn Fn(Job))) {
        let count = match self.params.content.is_some() || self.params.archives {
            true => threads::reading(place),
            false => 1,
        };
        if count == 1 {
            return walk(&|job| self.work(job));
        }
        // Not many wait, so that the folder on the screen is the right one.
        let (jobs, list): (SyncSender<Job>, Receiver<Job>) = sync_channel(count);
        let list = Mutex::new(list);
        std::thread::scope(|s| {
            for _ in 0..count {
                s.spawn(|| {
                    be_modest();
                    loop {
                        let job = list.lock().unwrap().recv();
                        let Ok(job) = job else { return };
                        self.work(job);
                    }
                });
            }
            walk(&|job| {
                let _ = jobs.send(job);
            });
            drop(jobs);
        });
    }

    /// Looks once more at what has been found, as it is now.
    fn among(&self, found: &[Found]) {
        let mut packed: Vec<(&Path, HashSet<&str>)> = Vec::new();
        let first = found.iter().find(|f| f.inner.is_none()).map(|f| f.path.clone()).unwrap_or_default();
        self.crew(&first, &|give| {
            for f in found.iter().filter(|f| f.inner.is_none()) {
                if self.stopped() {
                    return;
                }
                match Entry::from_path(&f.path) {
                    Ok(e) => self.item(e, give),
                    Err(e) => self.skip(f.show(), crate::ops::describe(&e)),
                }
            }
        });
        for f in found {
            let Some(inner) = &f.inner else { continue };
            match packed.iter_mut().rfind(|p| p.0 == f.path) {
                Some(p) => _ = p.1.insert(inner),
                None => packed.push((&f.path, HashSet::from([&**inner]))),
            }
        }
        for (file, only) in packed {
            if !self.stopped() {
                self.archive(file, Some(&only));
            }
        }
    }

    fn work(&self, job: Job) {
        if self.stopped() {
            return;
        }
        let (Job::Text(e) | Job::Archive(e)) = &job;
        let _turn = (e.size > threads::LARGE).then(|| self.large.lock().unwrap());
        match &job {
            Job::Text(e) if self.has_text(e) => self.add(e, None),
            Job::Text(_) => {}
            Job::Archive(e) => self.archive(&e.path, None),
        }
    }

    /// A folder, or a file that the user has selected.
    fn root(&self, path: &Path, give: &dyn Fn(Job)) {
        match fs::metadata(path) {
            Ok(m) if !m.is_dir() => {
                if let Ok(e) = Entry::from_path(path) {
                    self.item(e, give);
                }
            }
            _ => self.dir(path, 0, give),
        }
    }

    fn dir(&self, dir: &Path, level: usize, give: &dyn Fn(Job)) {
        if self.params.links > 0 {
            let real = crate::fsutil::real_place(dir).unwrap_or_else(|_| dir.to_path_buf());
            if !self.visited.lock().unwrap().insert(real) {
                return self.skip(fs::show(dir), tr("This folder has already been searched under another path"));
            }
        }
        let items = match fs::read_dir(dir) {
            Ok(i) => i,
            Err(e) => return self.skip(fs::show(dir), crate::ops::describe(&e)),
        };
        self.status.lock().unwrap().current = fs::show(dir);
        let mut subdirs = Vec::new();
        for item in items {
            if self.stopped() {
                return;
            }
            let item = match item {
                Ok(i) => i,
                Err(e) => {
                    self.skip(fs::show(dir), crate::ops::describe(&e));
                    continue;
                }
            };
            let meta = match item.metadata() {
                Ok(m) => m,
                Err(e) => {
                    self.skip(fs::show(&item.path()), crate::ops::describe(&e));
                    continue;
                }
            };
            let real_dir = meta.is_dir() && !meta.file_type().is_symlink();
            let entry = Entry::from_item(&item, &meta, None);
            if entry.is_hidden() && !self.params.hidden {
                continue;
            }
            if self.params.depth.is_none_or(|d| level < d) && self.params.names.enters(&entry.name) {
                if real_dir {
                    subdirs.push(entry.path.clone());
                } else if self.params.links > 0 && entry.is_link() && fs::is_dir(&entry.path) {
                    self.links.lock().unwrap().push((entry.path.clone(), level + 1));
                }
            }
            self.item(entry, give);
        }
        for d in subdirs {
            self.dir(&d, level + 1, give);
        }
    }

    fn item(&self, e: Entry, give: &dyn Fn(Job)) {
        self.status.lock().unwrap().scanned += 1;
        let archive = self.params.archives && !e.is_dir() && archive::is_archive(&e.path);
        if self.fits(&e, false) {
            match self.params.content {
                Some(_) => give(Job::Text(e.clone())),
                None => self.add(&e, None),
            }
        }
        if archive {
            give(Job::Archive(e));
        }
    }

    fn add(&self, e: &Entry, archive: Option<&Path>) {
        let found = Found {
            path: archive.unwrap_or(&e.path).to_path_buf(),
            inner: archive.map(|_| e.path.to_string_lossy().into_owned()),
            size: e.size,
            modified: e.modified,
            is_dir: e.is_dir(),
            group: 0,
        };
        match self.params.same {
            Some(_) => self.all.lock().unwrap().push(found),
            None => self.status.lock().unwrap().found.push(found),
        }
    }

    /// Everything that is known without reading the file.
    fn fits(&self, e: &Entry, packed: bool) -> bool {
        let p = &self.params;
        // Folders have no extensions.
        let name = match e.name.rfind('.') {
            Some(dot) if p.stem && dot > 0 && !e.is_dir() => &e.name[..dot],
            _ => &e.name,
        };
        if !p.names.matches(name) || p.kind == 1 && e.is_dir() || p.kind == 2 && !e.is_dir() {
            return false;
        }
        let only_files = p.min_size.is_some() || p.max_size.is_some() || p.content.is_some() || p.same.is_some();
        if e.is_dir() && only_files {
            return false;
        }
        // A link is not a copy: without its target nothing would be left.
        if p.same.is_some() && e.is_link() {
            return false;
        }
        if p.min_size.is_some_and(|m| e.size < m) || p.max_size.is_some_and(|m| e.size > m) {
            return false;
        }
        if (p.newer.is_some() || p.older.is_some())
            && !e.modified.is_some_and(|t| p.newer.is_none_or(|n| t >= n) && p.older.is_none_or(|o| t < o))
        {
            return false;
        }
        p.attributes.iter().enumerate().all(|(i, want)| want.is_none_or(|w| w == has_attribute(e, i, packed)))
    }

    fn has_text(&self, e: &Entry) -> bool {
        let Some(c) = self.params.content.clone() else { return true };
        let file = &e.path;
        let test = || -> io::Result<bool> {
            if c.office.is_some() && is_office(&e.name) && c.in_office(File::open(&e.path)?, &self.cancel)? {
                return Ok(true);
            }
            c.is_in(&mut File::open(&e.path)?, &self.cancel)
        };
        match test() {
            Ok(found) => found != c.without,
            // Nothing is known about a file that cannot be read.
            Err(e) => {
                self.skip(fs::show(file), crate::ops::describe(&e));
                false
            }
        }
    }

    /// `only`: just these of its files.
    fn archive(&self, file: &Path, only: Option<&HashSet<&str>>) {
        self.archive_at(&Inside { file, root: file, way: "", level: 0, since: Instant::now() }, only);
    }

    /// Why no more is done for archives inside of archives.
    fn too_much(&self, at: &Inside) -> Option<String> {
        let l = &self.params.limits;
        let [files, bytes, time] = [0, 1, 2].map(|i| self.nested[i].load(Ordering::Relaxed));
        let time = time + if at.level > 0 { at.since.elapsed().as_millis() as u64 } else { 0 };
        let what = if files > l.files as u64 {
            format!("{} {}", crate::format::grouped(l.files as u64), tr("files"))
        } else if bytes > l.bytes {
            crate::format::human(l.bytes)
        // Counted in whole milliseconds, so no time at all is over at once.
        } else if time >= l.time.as_millis() as u64 {
            crate::format::duration(l.time)
        } else {
            return None;
        };
        Some(tr("The limit for archives inside of archives is reached: {}").replace("{}", &what))
    }

    fn archive_at(&self, at: &Inside, only: Option<&HashSet<&str>>) {
        self.status.lock().unwrap().current = at.show("");
        let index = match archive::index(at.file) {
            Ok(i) => i,
            Err(e) => return self.skip(at.show(""), crate::ops::describe(&e)),
        };
        if at.level > 0 {
            self.nested[0].fetch_add(index.items.len() as u64, Ordering::Relaxed);
            if let Some(why) = self.too_much(at) {
                return self.skip(at.show(""), why);
            }
        }
        let mut wanted = Vec::new();
        let mut archives: HashSet<String> = HashSet::new();
        for i in &index.items {
            let full = at.full(&i.path);
            if !i.is_dir && archive::is_archive(Path::new(&i.path)) {
                let start = format!("{full}/");
                if only.is_none_or(|o| o.iter().any(|p| p.starts_with(&start))) {
                    if at.level >= self.params.limits.depth {
                        let text = tr("Archives inside of archives are searched only {} levels deep");
                        self.skip(at.show(&i.path), text.replace("{}", &self.params.limits.depth.to_string()));
                    } else {
                        archives.insert(i.path.clone());
                    }
                }
            }
            if only.is_some_and(|o| !o.contains(&*full)) {
                continue;
            }
            let name = i.path.rsplit('/').next().unwrap_or(&i.path);
            let mut e = Entry::parent(PathBuf::from(&full));
            e.kind = if i.is_dir { crate::entry::Kind::Dir } else { crate::entry::Kind::File };
            (e.name, e.size, e.modified) = (name.to_string(), i.size, i.modified);
            self.status.lock().unwrap().scanned += 1;
            if self.fits(&e, true) {
                wanted.push((i.path.clone(), e));
            }
        }
        let content = self.params.content.clone();
        if content.is_none() {
            wanted.drain(..).for_each(|(_, e)| self.add(&e, Some(at.root)));
        }
        let wanted: HashMap<String, Entry> = wanted.into_iter().collect();
        if wanted.is_empty() && archives.is_empty() {
            return;
        }
        // Files with an unknown password are left out without an error.
        let mut read_so_far: HashSet<String> = HashSet::new();
        let mut stop = None;
        let fits = |path: &str| wanted.contains_key(path) || archives.contains(path);
        let read = archive::read_each(at.file, &fits, &mut |path, data| {
            read_so_far.insert(path.into());
            if self.stopped() {
                return false;
            }
            let mut metered = Metered { data, worker: self, at, count: at.level > 0 || archives.contains(path), trouble: None };
            let test = |data: &mut dyn Read, e: &Entry| {
                let Some(content) = &content else { return };
                match self.has_packed_text(content, e, data) {
                    Ok(found) if found != content.without => self.add(e, Some(at.root)),
                    Ok(_) => {}
                    Err(e) => self.skip(at.show(path), crate::ops::describe(&e)),
                }
            };
            if archives.contains(path) {
                self.nested_archive(at, path, &mut metered, only, wanted.get(path), &test);
            } else if let Some(e) = wanted.get(path) {
                test(&mut metered, e);
            }
            stop = metered.trouble.take();
            stop.is_none()
        });
        if let Err(e) = read {
            return self.skip(at.show(""), crate::ops::describe(&e));
        }
        if self.stopped() {
            return;
        }
        let mut left: Vec<&String> = wanted.keys().chain(&archives).filter(|p| !read_so_far.contains(*p)).collect();
        left.sort();
        left.dedup();
        for path in left {
            let why = stop.clone().unwrap_or_else(|| archive::NeedPassword(None).to_string());
            self.skip(at.show(path), why);
        }
    }

    fn has_packed_text(&self, content: &Content, e: &Entry, data: &mut dyn Read) -> io::Result<bool> {
        if content.office.is_some() && is_office(&e.name) && e.size <= IN_MEMORY {
            let mut whole = Vec::new();
            data.take(IN_MEMORY).read_to_end(&mut whole)?;
            let inside = content.in_office(Cursor::new(&whole), &self.cancel).unwrap_or(false);
            return Ok(inside || content.is_in(&mut &whole[..], &self.cancel)?);
        }
        content.is_in(data, &self.cancel)
    }

    /// Unpacks an archive that is inside of another one, searches it and deletes it.
    fn nested_archive(
        &self,
        at: &Inside,
        path: &str,
        data: &mut dyn Read,
        only: Option<&HashSet<&str>>,
        entry: Option<&Entry>,
        test: &dyn Fn(&mut dyn Read, &Entry),
    ) {
        let since = if at.level == 0 { Instant::now() } else { at.since };
        let mut work = || -> io::Result<()> {
            let dir = Unpacked(crate::fsutil::temp_dir()?);
            // The name tells the format.
            let last = path.rsplit('/').next().unwrap_or(path);
            let name = archive::safe_path(last).unwrap_or_else(|| "archive".into());
            let file = dir.0.join(name);
            let mut out = File::create(&file)?;
            io::copy(data, &mut out)?;
            out.flush()?;
            drop(out);
            if let Some(e) = entry {
                test(&mut File::open(&file)?, e);
            }
            let way = at.full(path);
            self.archive_at(&Inside { file: &file, root: at.root, way: &way, level: at.level + 1, since }, only);
            Ok(())
        };
        if let Err(e) = work() {
            self.skip(at.show(path), crate::ops::describe(&e));
        }
        if at.level == 0 {
            self.nested[2].fetch_add(since.elapsed().as_millis() as u64, Ordering::Relaxed);
        }
    }

    // ------------------------------------------------------------ Equal files

    fn duplicates(&self, same: Same) {
        let mut seen = HashSet::new();
        let mut all = std::mem::take(&mut *self.all.lock().unwrap());
        // The threads add them as they come, and not every system lists a folder
        // in order. Which name of a file stays must not depend on that.
        all.sort_by(|a, b| a.path.cmp(&b.path));
        // The folders of the user may overlap.
        all.retain(|f| seen.insert(f.path.clone()));
        let mut groups: Vec<Vec<Found>> = split(vec![all], |f| {
            let name = f.path.file_name().map(|n| fs::show_name(n).to_lowercase());
            Some((name.filter(|_| same.name), same.size.then_some(f.size)))
        });
        if same.content {
            // Most of the different files differ at the beginning.
            let heads = self.heads(groups.iter().flatten());
            groups = split(groups, |f| heads.get(&f.path).copied());
            let (small, large) = groups.into_iter().partition::<Vec<_>, _>(|g| g[0].size <= HEAD);
            groups = split(large, |f| self.sum(f, u64::MAX));
            groups.extend(small);
        }
        if self.stopped() {
            return;
        }
        for g in &mut groups {
            self.unite(g);
        }
        groups.retain(|g| g.len() > 1);
        if self.stopped() {
            return;
        }
        let name = |f: &Found| f.path.file_name().map(|n| fs::show_name(n).to_lowercase());
        groups.sort_by_cached_key(|g| (name(&g[0]), g[0].path.clone()));
        let numbered = groups.into_iter().enumerate();
        let list = numbered.flat_map(|(i, g)| g.into_iter().map(move |f| Found { group: i + 1, ..f }));
        self.status.lock().unwrap().found = list.collect();
    }

    /// Several names of one file (hard links) are no copies, only the first one stays.
    fn unite(&self, group: &mut Vec<Found>) {
        let mut times: HashMap<(u64, Option<SystemTime>), usize> = HashMap::new();
        for f in group.iter() {
            *times.entry((f.size, f.modified)).or_default() += 1;
        }
        let mut seen = HashSet::new();
        group.retain(|f| {
            // They have the same time, so most files need not be opened.
            let alone = f.inner.is_some() || times[&(f.size, f.modified)] == 1;
            alone || self.stopped() || crate::fsutil::identity(&f.path).is_none_or(|id| seen.insert(id))
        });
    }

    /// The sums of the beginnings.
    fn heads<'a>(&self, files: impl Iterator<Item = &'a Found>) -> HashMap<PathBuf, [u8; 20]> {
        let files: Vec<&Found> = files.collect();
        let count = files.iter().map(|f| threads::reading(&f.path)).min().unwrap_or(1);
        let (next, sums) = (AtomicUsize::new(0), Mutex::new(HashMap::new()));
        std::thread::scope(|s| {
            for _ in 0..count {
                s.spawn(|| {
                    be_modest();
                    while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if let Some(sum) = self.sum(f, HEAD) {
                            sums.lock().unwrap().insert(f.path.clone(), sum);
                        }
                    }
                });
            }
        });
        sums.into_inner().unwrap()
    }

    fn sum(&self, f: &Found, limit: u64) -> Option<[u8; 20]> {
        self.status.lock().unwrap().current = fs::show(&f.path);
        let mut from = File::open(&f.path).ok()?.take(limit);
        let mut sum = Sha1::new();
        let mut buf = vec![0; 256 << 10];
        loop {
            if self.stopped() {
                return None;
            }
            match from.read(&mut buf).ok()? {
                0 => return Some(sum.finalize().into()),
                n => sum.update(&buf[..n]),
            }
        }
    }
}

/// Data of archives inside of archives, until there are too many.
struct Metered<'a> {
    data: &'a mut dyn Read,
    worker: &'a Worker,
    at: &'a Inside<'a>,
    count: bool,
    trouble: Option<String>,
}

impl Read for Metered<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.worker.stopped() {
            return Err(io::Error::other(crate::ops::Cancelled));
        }
        let n = self.data.read(buf)?;
        if self.count {
            self.worker.nested[1].fetch_add(n as u64, Ordering::Relaxed);
            if let Some(why) = self.worker.too_much(self.at) {
                self.trouble = Some(why.clone());
                return Err(io::Error::other(why));
            }
        }
        Ok(n)
    }
}

/// A folder that goes away with what is in it.
struct Unpacked(PathBuf);

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const HEAD: u64 = 64 << 10;

/// The windows come first: many threads would take all processors.
fn be_modest() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::*;
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Divides the groups further; those without a pair and those without a key go.
fn split<K: std::hash::Hash + Eq>(groups: Vec<Vec<Found>>, key: impl Fn(&Found) -> Option<K>) -> Vec<Vec<Found>> {
    let mut out = Vec::new();
    for g in groups {
        let mut parts: HashMap<K, Vec<Found>> = HashMap::new();
        for f in g {
            if let Some(k) = key(&f) {
                parts.entry(k).or_default().push(f);
            }
        }
        out.extend(parts.into_values().filter(|p| p.len() > 1));
    }
    out
}

fn has_attribute(e: &Entry, which: usize, packed: bool) -> bool {
    if which == FOLDER {
        return e.is_dir();
    }
    if packed {
        return false;
    }
    let windows = cfg!(windows) && e.attrs & fs::UNIX_MODE == 0;
    match which {
        1 if !windows => e.attrs & 0o222 == 0,
        2 if !windows => e.is_hidden(),
        _ => windows && e.attrs & [0x20, 0x1, 0x2, 0x4, 0x10, 0x800, 0x4000][which] != 0,
    }
}

// ---------------------------------------------------------------- Contents

const CHUNK: usize = 1 << 20;
/// Longest match that can cross a chunk boundary.
const OVERLAP: usize = 4096;
/// Documents inside of archives are unpacked here.
const IN_MEMORY: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Code {
    /// The pattern does not depend on it.
    Any,
    Utf8,
    Utf16 { big: bool },
    Single(&'static encoding_rs::Encoding),
}

type Bytes = regex::bytes::Regex;

#[derive(Debug)]
struct Content {
    patterns: Vec<(Code, Bytes)>,
    /// The patterns want texts in UTF-8, the files have to be decoded.
    decode: bool,
    /// Letters must not touch the text.
    words: bool,
    without: bool,
    /// For the texts of documents.
    office: Option<Bytes>,
}

impl Content {
    fn new(q: &Query) -> Result<Content, String> {
        if q.hex {
            let re = hex_pattern(&q.text)?;
            let patterns = vec![(Code::Any, re)];
            return Ok(Content { patterns, decode: false, words: false, without: q.without, office: None });
        }
        let mut codes = Vec::new();
        if q.utf8 {
            codes.push(Code::Utf8);
        }
        if q.utf16 {
            codes.extend([Code::Utf16 { big: false }, Code::Utf16 { big: true }]);
        }
        if q.ansi {
            codes.extend([Code::Single(encoding_rs::WINDOWS_1251), Code::Single(encoding_rs::WINDOWS_1252)]);
        }
        if q.oem {
            codes.push(Code::Single(encoding_rs::IBM866));
        }
        if codes.is_empty() {
            return Err(tr("Choose at least one encoding"));
        }
        if q.regex {
            let text = if q.words { format!(r"\b(?:{})\b", q.text) } else { q.text.clone() };
            let build = regex::bytes::RegexBuilder::new(&text).case_insensitive(!q.case).multi_line(true).build();
            let re = build.map_err(bad_regex)?;
            return Ok(Content {
                patterns: codes.into_iter().map(|c| (c, re.clone())).collect(),
                decode: true,
                words: false,
                without: q.without,
                office: q.office.then_some(re),
            });
        }
        let build = |p: &str| {
            regex::bytes::RegexBuilder::new(p).unicode(false).size_limit(50 << 20).build().map_err(bad_regex)
        };
        let mut variants: Vec<(Code, String)> = Vec::new();
        for code in codes {
            if let Some(v) = variant(&q.text, q.case, code) {
                // Latin letters are the same everywhere.
                if q.words || !variants.iter().any(|o| o.1 == v) {
                    variants.push((code, v));
                }
            }
        }
        let patterns = if q.words {
            variants.iter().map(|(c, v)| Ok((*c, build(v)?))).collect::<Result<_, String>>()?
        } else {
            let all: Vec<&str> = variants.iter().map(|v| &*v.1).collect();
            vec![(Code::Any, build(&all.join("|"))?)]
        };
        let own = variant(&q.text, q.case, Code::Utf8).unwrap_or_default();
        let office = if q.office { Some(build(&own)?) } else { None };
        Ok(Content { patterns, decode: false, words: q.words, without: q.without, office })
    }

    fn is_in(&self, from: &mut dyn Read, cancel: &AtomicBool) -> io::Result<bool> {
        let mut buf = Vec::new();
        let mut first = true;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let keep = buf.len().min(OVERLAP);
            buf.drain(..buf.len() - keep);
            let n = (&mut *from).take(CHUNK as u64).read_to_end(&mut buf)?;
            if n == 0 && !first {
                return Ok(false);
            }
            if self.is_in_part(&buf, first, n < CHUNK) {
                return Ok(true);
            }
            if n < CHUNK {
                return Ok(false);
            }
            first = false;
        }
    }

    fn is_in_part(&self, buf: &[u8], first: bool, last: bool) -> bool {
        let one = |re: &Bytes| re.is_match(buf);
        if !self.decode && !self.words {
            return self.patterns.iter().any(|p| one(&p.1));
        }
        // A text that is right in UTF-8 is not read as something else.
        let utf8 = self.patterns.iter().any(|p| p.0 == Code::Utf8) && is_utf8(buf);
        self.patterns.iter().any(|(code, re)| {
            if utf8 && matches!(code, Code::Single(_)) {
                return false;
            }
            if self.words {
                return is_word(re, buf, *code, first, last);
            }
            match code {
                Code::Any | Code::Utf8 => one(re),
                Code::Utf16 { big } => {
                    let enc = if *big { encoding_rs::UTF_16BE } else { encoding_rs::UTF_16LE };
                    // Spaces and line ends have a zero there.
                    buf.contains(&0) && re.is_match(enc.decode_without_bom_handling(buf).0.as_bytes())
                }
                Code::Single(enc) => re.is_match(enc.decode_without_bom_handling(buf).0.as_bytes()),
            }
        })
    }

    /// The texts of a document that is a zip file with XML.
    fn in_office(&self, from: impl Read + Seek, cancel: &AtomicBool) -> io::Result<bool> {
        let Some(re) = &self.office else { return Ok(false) };
        let mut zip = zip::ZipArchive::new(BufReader::new(from)).map_err(io::Error::other)?;
        for i in 0..zip.len() {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let Ok(part) = zip.by_index(i) else { continue };
            let name = String::from_utf8_lossy(part.name_raw()).to_lowercase();
            if ![".xml", ".xhtml", ".html", ".htm"].iter().any(|e| name.ends_with(e)) {
                continue;
            }
            let mut xml = Vec::new();
            if part.take(2 * IN_MEMORY).read_to_end(&mut xml).is_err() {
                continue;
            }
            let text = xml_text(&encoding_rs::UTF_8.decode(&xml).0);
            let found = match self.words {
                true => is_word(re, text.as_bytes(), Code::Utf8, true, true),
                false => re.is_match(text.as_bytes()),
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The text as bytes of a code, `None` if the code has no such letters.
fn variant(text: &str, case: bool, code: Code) -> Option<String> {
    let encode = |c: char| -> Option<Vec<u8>> {
        match code {
            Code::Any | Code::Utf8 => Some(c.to_string().into_bytes()),
            Code::Utf16 { big } => {
                let bytes = |u: &u16| if big { u.to_be_bytes() } else { u.to_le_bytes() };
                Some(c.encode_utf16(&mut [0; 2]).iter().flat_map(bytes).collect())
            }
            Code::Single(enc) => {
                let text = c.to_string();
                let (bytes, _, failed) = enc.encode(&text);
                (!failed).then(|| bytes.into_owned())
            }
        }
    };
    let mut pattern = String::new();
    for c in text.chars() {
        let mut forms = vec![c];
        if !case {
            forms.extend(c.to_lowercase());
            forms.extend(c.to_uppercase());
        }
        let mut codes: Vec<String> = Vec::new();
        for f in forms {
            let code: String = encode(f)?.iter().map(|b| format!("\\x{b:02x}")).collect();
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
        pattern += &format!("(?:{})", codes.join("|"));
    }
    Some(pattern)
}

/// "4D 5A ?? 00": bytes, `??` is any of them.
pub(crate) fn hex_pattern(text: &str) -> Result<Bytes, String> {
    let digits: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut pattern = String::from("(?s-u)");
    for pair in digits.chunks(2) {
        match pair {
            ['?', '?'] => pattern.push('.'),
            [a, b] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit() => pattern += &format!("\\x{a}{b}"),
            _ => return Err(tr("The hex code has to look like this: 4D 5A ?? 00")),
        }
    }
    regex::bytes::RegexBuilder::new(&pattern).size_limit(50 << 20).build().map_err(|e| e.to_string())
}

/// The ends of a part may be in the middle of a letter.
fn is_utf8(buf: &[u8]) -> bool {
    let from = buf.iter().take(4).take_while(|b| **b & 0xc0 == 0x80).count();
    match std::str::from_utf8(&buf[from..]) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

fn is_word(re: &Bytes, buf: &[u8], code: Code, first: bool, last: bool) -> bool {
    let letter = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let decode = |b: &[u8]| -> Option<char> {
        match code {
            Code::Any | Code::Utf8 => None,
            Code::Utf16 { big } => {
                let b = b.try_into().ok()?;
                char::from_u32(if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) } as u32)
            }
            Code::Single(enc) => enc.decode_without_bom_handling(b).0.chars().next(),
        }
    };
    let width = if matches!(code, Code::Utf16 { .. }) { 2 } else { 1 };
    let mut at = 0;
    while let Some(m) = re.find_at(buf, at) {
        at = m.start() + 1;
        // The neighbours are in the part before or after, and it has this place, too.
        if m.start() < 4 && !first || m.end() + 4 > buf.len() && !last {
            continue;
        }
        let (before, after) = match code {
            Code::Any | Code::Utf8 => {
                let from = (1..=4).filter_map(|n| buf.get(m.start().checked_sub(n)?..m.start()));
                let before = from.filter_map(|b| std::str::from_utf8(b).ok()).find_map(|s| s.chars().next_back());
                let to = (1..=4).filter_map(|n| buf.get(m.end()..m.end() + n));
                let after = to.filter_map(|b| std::str::from_utf8(b).ok()).find_map(|s| s.chars().next());
                // What is not UTF-8 here is a letter of another code, as a rule.
                let other = |b: Option<&u8>| b.map(|_| 'x');
                (before.or(other(buf[..m.start()].last())), after.or(other(buf.get(m.end()))))
            }
            _ => (
                m.start().checked_sub(width).and_then(|s| decode(&buf[s..m.start()])),
                buf.get(m.end()..m.end() + width).and_then(decode),
            ),
        };
        if !letter(before) && !letter(after) {
            return true;
        }
    }
    false
}

fn is_office(name: &str) -> bool {
    const KNOWN: [&str; 17] = [
        "docx", "docm", "dotx", "xlsx", "xlsm", "xltx", "pptx", "pptm", "ppsx", "odt", "ods", "odp", "odg", "ott",
        "ots", "otp", "epub",
    ];
    KNOWN.contains(&crate::entry::split_ext(name).1.to_lowercase().as_str())
}

/// Only the texts, every paragraph and cell in a line of its own. Word divides
/// words as it likes, so other tags leave nothing.
fn xml_text(xml: &str) -> String {
    const LINES: [&str; 23] = [
        "p", "br", "cr", "tab", "si", "is", "c", "v", "row", "tr", "td", "th", "li", "div", "h", "h1", "h2", "h3",
        "h4", "title", "table-cell", "line-break", "s",
    ];
    let mut out = String::with_capacity(xml.len() / 4);
    let mut rest = xml;
    while let Some(i) = rest.find(['<', '&']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if rest.starts_with('&') {
            let end = rest.bytes().take(12).position(|b| b == b';');
            let c = end.and_then(|e| entity(&rest[1..e]));
            out.push(c.unwrap_or('&'));
            rest = &rest[if c.is_some() { end.unwrap_or(0) + 1 } else { 1 }..];
            continue;
        }
        let end = if rest.starts_with("<!--") { rest.find("-->").map(|e| e + 2) } else { rest.find('>') };
        let Some(end) = end else { return out };
        let tag = rest[1..end].trim_start_matches('/');
        let name = tag.split([' ', '/', '\t', '\r', '\n']).next().unwrap_or_default();
        let name = name.rsplit(':').next().unwrap_or_default();
        if LINES.contains(&name) {
            out.push(if name == "s" { ' ' } else { '\n' });
        }
        rest = &rest[end + 1..];
    }
    out + rest
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => {
            let n = name.strip_prefix('#')?;
            let hex = n.strip_prefix(['x', 'X']);
            char::from_u32(hex.map_or_else(|| n.parse(), |h| u32::from_str_radix(h, 16)).ok()?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn try_run(root: &Path, q: Query) -> Result<Vec<String>, String> {
        let s = Search::start(q.params(vec![root.to_path_buf()])?);
        while !s.poll(0).finished {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let name = |f: &Found| f.show().rsplit(['/', '\\']).next().unwrap().to_string();
        let mut names: Vec<String> = s.poll(0).found.iter().map(name).collect();
        if !q.duplicates {
            names.sort();
        }
        Ok(names)
    }

    fn run(root: &Path, q: Query) -> Vec<String> {
        try_run(root, q).unwrap()
    }

    /// Many files on a slow disk: COMMANDER_TYPES is the folder.
    #[test]
    #[ignore = "needs a folder with files"]
    fn speed() {
        let root = PathBuf::from(std::env::var("COMMANDER_TYPES").unwrap());
        let time = |label: &str, part: &str, q: Query| {
            let start = std::time::Instant::now();
            let found = run(&root.join(part), q).len();
            println!("{label:32} {found:6} found, {:?}", start.elapsed());
        };
        let all = |masks: &str| Query { masks: masks.into(), ..Default::default() };
        time("names, 50 000 files", "flat", all("*.json"));
        time("names, 600 folders", "tree", all("*.json"));
        for label in ["text, 12 000 files", "text again"] {
            time(label, "tree", text("needle_common"));
        }
        time("duplicates, 12 000 files", "tree", Query { duplicates: true, same_name: false, same_content: true, ..all("*") });
        time("text, file of 1 GB", "big", Query { masks: "log_1g.log".into(), ..text("needle_big") });
    }

    /// Only the text: COMMANDER_TYPES is the folder, COMMANDER_THREADS how many read it.
    #[test]
    #[ignore = "needs a folder with files"]
    fn speed_of_text() {
        for root in std::env::var("COMMANDER_TYPES").unwrap().split(';') {
            let path = crate::fs::typed(root).unwrap_or_else(|| root.into());
            let start = std::time::Instant::now();
            println!("{root}: {} found, {:?}", run(&path, text("needle_common")).len(), start.elapsed());
        }
    }

    /// A link is not a copy of its target, and two names of one file take its
    /// place only once.
    #[test]
    fn links_are_no_duplicates() {
        let t = tempfile::tempdir().unwrap();
        for name in ["a", "b", "single"] {
            put(t.path(), name, if name == "single" { b"another text" } else { b"the same" });
        }
        std::fs::hard_link(t.path().join("single"), t.path().join("second name")).unwrap();
        std::fs::hard_link(t.path().join("a"), t.path().join("a2")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.path().join("single"), t.path().join("link")).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(t.path().join("single"), t.path().join("link")) {
            println!("no right to make links, checked without one: {e}");
        }
        let q = Query { masks: "*".into(), duplicates: true, same_name: false, same_content: true, ..Default::default() };
        let mut found: Vec<String> = run(t.path(), q);
        found.sort();
        assert_eq!(found, ["a", "b"]);
    }

    fn shown(root: &Path, s: &Search) -> (Vec<String>, Vec<String>) {
        while !s.poll(0).finished {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let root = crate::fs::show(root);
        let short = |p: &str| p.trim_start_matches(&*root).trim_start_matches(['/', '\\']).replace('\\', "/");
        let found = s.poll(0).found.iter().map(|f| short(&f.show())).collect();
        let mut skipped: Vec<String> = s.skipped().iter().map(|f| short(&f.path)).collect();
        skipped.sort();
        (found, skipped)
    }

    #[test]
    fn kinds_and_names_without_extension() {
        let t = tempfile::tempdir().unwrap();
        for name in ["data", "data.txt", "my.data"] {
            put(t.path(), name, b"");
        }
        fs::create_dir(t.path().join("data.d")).unwrap();
        let q = |masks: &str, kind: usize, stem: bool| {
            run(t.path(), Query { masks: masks.into(), kind, stem, ..Default::default() })
        };
        assert_eq!(q("*data*", 0, false), ["data", "data.d", "data.txt", "my.data"]);
        assert_eq!(q("*data*", 1, false), ["data", "data.txt", "my.data"]);
        assert_eq!(q("*data*", 2, false), ["data.d"]);
        assert_eq!(q("\"data\"", 0, true), ["data", "data.txt"]);
        let end = Query { masks: "a$".into(), name_regex: true, stem: true, ..Default::default() };
        assert_eq!(run(t.path(), end), ["data", "data.txt"]);
    }

    /// A cycle, a link that leads out, and one that leads to nothing.
    #[test]
    fn links_are_followed_only_if_wanted() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(t.path().join("out")).unwrap();
        put(&root.join("a"), "one.txt", b"");
        put(&root.join("a/b"), "two.txt", b"");
        put(&t.path().join("out"), "three.txt", b"");
        crate::fsutil::tests::link_dir(&root, &root.join("a/b/up"));
        crate::fsutil::tests::link_dir(&t.path().join("out"), &root.join("0out"));
        crate::fsutil::tests::link_dir(&root, &t.path().join("out/back"));
        let look = |links: usize, depth: Option<usize>| {
            let q = Query { masks: "*.txt".into(), links, depth, ..Default::default() };
            shown(&root, &Search::start(q.params(vec![root.clone()]).unwrap()))
        };
        let s = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(look(0, None), (s(&["a/one.txt", "a/b/two.txt"]), s(&[])));
        assert_eq!(look(1, None), (s(&["a/one.txt", "a/b/two.txt"]), s(&["0out", "a/b/up"])));
        assert_eq!(look(2, None), (s(&["0out/three.txt", "a/one.txt", "a/b/two.txt"]), s(&["0out/back", "a/b/up"])));
    }

    /// Only among the found ones, also in archives; what has gone is named.
    #[test]
    fn among_the_found() {
        let t = tempfile::tempdir().unwrap();
        for (name, text) in [("a.txt", "needle"), ("b.txt", "nothing"), ("gone.txt", "needle"), ("c.md", "needle")] {
            put(t.path(), name, text.as_bytes());
        }
        let mut zip = zip::ZipWriter::new(std::fs::File::create(t.path().join("z.zip")).unwrap());
        for (name, text) in [("d/in.txt", "needle"), ("d/no.txt", "-"), ("d/in.md", "needle"), ("more.zip", "?")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        put(t.path(), "broken.zip", b"no archive");
        let q = Query { masks: "*.txt".into(), archives: true, ..Default::default() };
        let first = Search::start(q.params(vec![t.path().into()]).unwrap());
        let s = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(shown(t.path(), &first), (s(&["a.txt", "b.txt", "gone.txt", "z.zip/d/in.txt", "z.zip/d/no.txt"]), s(&["broken.zip", "z.zip/more.zip"])));
        let found = Arc::new(first.poll(0).found);
        assert_eq!(found.iter().map(Found::depth).collect::<Vec<_>>(), [None, None, None, Some(2), Some(2)]);
        fs::remove_file(t.path().join("gone.txt")).unwrap();
        let q = Query { masks: "*".into(), archives: true, ..text("needle") };
        let second = Search::start(q.params(vec![]).unwrap().among(found.clone()));
        assert_eq!(shown(t.path(), &second), (s(&["a.txt", "z.zip/d/in.txt"]), s(&["gone.txt"])));
        // Without the disk.
        let sieve = |text: &str, kind: usize| found.iter().filter(|f| Sieve::new(text, kind).lets(f)).count();
        assert_eq!([sieve("", 0), sieve("", 2), sieve("Z.ZIP", 0), sieve("*n*.txt", 1), sieve("?.txt", 0)], [5, 0, 2, 3, 2]);
    }

    #[test]
    fn many_files_with_text() {
        let t = tempfile::tempdir().unwrap();
        let mut expected = Vec::new();
        for i in 0..300 {
            let dir = t.path().join(format!("d{}", i % 7));
            fs::create_dir_all(&dir).unwrap();
            let name = format!("{i:03}.txt");
            put(&dir, &name, if i % 3 == 0 { b"with a needle" } else { b"nothing" });
            if i % 3 == 0 {
                expected.push(name);
            }
        }
        put(t.path(), "z.zip", &zipped(&[("in.txt", b"needle"), ("no.txt", b"-")]));
        expected.push("in.txt".into());
        assert_eq!(run(t.path(), Query { archives: true, ..text("needle") }), expected);
        // Nothing hangs if nobody waits for the end.
        for _ in 0..20 {
            drop(Search::start(text("needle").params(vec![t.path().into()]).unwrap()));
        }
        // The equal ones among those with the text.
        let q = Query { duplicates: true, same_name: false, same_content: true, ..text("needle") };
        assert_eq!(run(t.path(), q).len(), 100);
    }

    fn text(text: &str) -> Query {
        Query { with_text: true, text: text.into(), ..Default::default() }
    }

    fn put(dir: &Path, name: &str, data: &[u8]) {
        fs::write(dir.join(name), data).unwrap();
    }

    fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn example() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("sub/deep")).unwrap();
        put(t.path(), "a.txt", "Привет, мир".as_bytes());
        put(t.path(), "b.txt", &encoding_rs::WINDOWS_1251.encode("скажи ПРИВЕТ").0);
        put(t.path(), "sub/c.txt", &utf16("xпривет"));
        put(t.path(), "sub/deep/d.txt", b"deep");
        put(t.path(), "e.bin", &[0; 100]);
        t
    }

    #[test]
    fn names_and_depth() {
        let t = example();
        let find = |masks: &str| run(t.path(), Query { masks: masks.into(), ..Default::default() });
        assert_eq!(find("*.txt"), ["a.txt", "b.txt", "c.txt", "d.txt"]);
        assert_eq!(find("ee"), ["deep"]);
        assert_eq!(find("\"a.txt\";e.b"), ["a.txt", "e.bin"]);
        assert_eq!(find("*.txt|a;b"), ["c.txt", "d.txt"]);
        assert_eq!(find("*.txt|deep\\"), ["a.txt", "b.txt", "c.txt"]);
        let q = Query { masks: "*.txt".into(), ..Default::default() };
        assert_eq!(run(t.path(), Query { depth: Some(0), ..q.clone() }), ["a.txt", "b.txt"]);
        assert_eq!(run(t.path(), Query { depth: Some(1), ..q.clone() }), ["a.txt", "b.txt", "c.txt"]);
        // A selected file.
        assert_eq!(run(&t.path().join("a.txt"), q), ["a.txt"]);
        let q = Query { masks: r"^[ab]\.TXT$".into(), name_regex: true, ..Default::default() };
        assert_eq!(run(t.path(), q.clone()), ["a.txt", "b.txt"]);
        let error = try_run(t.path(), Query { masks: "(".into(), ..q }).unwrap_err();
        assert!(error.ends_with(": unclosed group"), "{error}");
    }

    #[test]
    fn texts() {
        let t = example();
        let find = |q: Query| run(t.path(), q);
        assert_eq!(find(text("привет")), ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(find(Query { case: true, ..text("привет") }), ["c.txt"]);
        assert_eq!(find(Query { words: true, ..text("привет") }), ["a.txt", "b.txt"]);
        assert_eq!(find(Query { regex: true, ..text("прив.т") }), ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(find(Query { regex: true, words: true, ..text("прив.т") }), ["a.txt", "b.txt"]);
        assert_eq!(find(Query { without: true, ..text("привет") }), ["d.txt", "e.bin"]);
        assert_eq!(find(Query { utf8: false, ansi: false, oem: false, ..text("привет") }), ["c.txt"]);
        assert_eq!(find(Query { utf8: false, utf16: false, ..text("привет") }), ["b.txt"]);
        assert_eq!(find(Query { hex: true, ..text("64 65 ?? 70") }), ["d.txt"]);
        assert_eq!(find(Query { hex: true, ..text("0000") }), ["e.bin"]);
        for bad in ["6", "xy", "4D5"] {
            assert!(try_run(t.path(), Query { hex: true, ..text(bad) }).is_err(), "{bad}");
        }
        let none = Query { utf8: false, utf16: false, ansi: false, oem: false, ..text("a") };
        assert!(try_run(t.path(), none).is_err());
        // The text is not asked for.
        assert_eq!(find(Query { with_text: false, masks: "*.bin".into(), ..text("x") }), ["e.bin"]);
    }

    #[test]
    fn words_have_ends() {
        let t = tempfile::tempdir().unwrap();
        put(t.path(), "latin", "котcat".as_bytes());
        put(t.path(), "ansi", &encoding_rs::WINDOWS_1251.encode("котcat").0);
        put(t.path(), "wide", &utf16("the cat."));
        put(t.path(), "good", b"cats, cat");
        assert_eq!(run(t.path(), Query { words: true, ..text("cat") }), ["good", "wide"]);
    }

    #[test]
    fn match_across_chunks() {
        let t = tempfile::tempdir().unwrap();
        // The neighbours are in another part, too.
        for (i, shift) in [0, 1, 3, 6, 7].into_iter().enumerate() {
            let mut data = vec![b'.'; CHUNK - shift];
            data.extend(b"needle");
            data.extend(vec![b'.'; if i % 2 == 0 { 0 } else { CHUNK }]);
            put(t.path(), &format!("{i}"), &data);
        }
        put(t.path(), "joined", &[&vec![b'x'; CHUNK][..], b"needle"].concat());
        assert_eq!(run(t.path(), text("needle")), ["0", "1", "2", "3", "4", "joined"]);
        assert_eq!(run(t.path(), Query { words: true, ..text("needle") }), ["0", "1", "2", "3", "4"]);
    }

    #[test]
    fn sizes_and_attributes() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("dir")).unwrap();
        for n in [0, 100, 1000, 1024, 3000, 10_000] {
            put(t.path(), &n.to_string(), &vec![0; n]);
        }
        let size = |kind, size: &str, to: &str, unit| {
            let q = Query { by_size: true, size_kind: kind, size: size.into(), size_to: to.into(), ..Default::default() };
            try_run(t.path(), Query { size_unit: unit, ..q })
        };
        assert_eq!(size(0, "100", "", 0).unwrap(), ["100"]);
        assert_eq!(size(0, "1", "", 1).unwrap(), ["1000", "1024"]);
        assert_eq!(size(1, "1", "", 1).unwrap(), ["10000", "3000"]);
        assert_eq!(size(2, "1", "", 1).unwrap(), ["0", "100", "1000"]);
        assert_eq!(size(3, "0,5", "3", 1).unwrap(), ["1000", "1024", "3000"]);
        assert!(size(3, "1", "", 1).is_err() && size(0, "x", "", 0).is_err() && size(2, "0", "", 0).is_err());

        let mut readonly = fs::metadata(t.path().join("100")).unwrap().permissions();
        readonly.set_readonly(true);
        fs::set_permissions(t.path().join("100"), readonly).unwrap();
        let find = |which: usize, on| {
            let mut q = Query::default();
            q.attributes[which] = Some(on);
            run(t.path(), q)
        };
        assert_eq!((find(1, true), find(FOLDER, true)), (vec!["100".into()], vec!["dir".into()]));
        assert_eq!((find(1, false).len(), find(FOLDER, false).len(), find(6, true).len()), (6, 6, 0));
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut p = fs::metadata(t.path().join("100")).unwrap().permissions();
            p.set_readonly(false);
            fs::set_permissions(t.path().join("100"), p).unwrap();
        }
    }

    #[test]
    fn dates() {
        let t = tempfile::tempdir().unwrap();
        for (name, date) in [("may", "20.05.2024 23:30"), ("june", "2024-06-01"), ("now", "")] {
            put(t.path(), name, b"");
            if !date.is_empty() {
                let time = moment(parse_date(date).unwrap().0).unwrap();
                filetime::set_file_mtime(t.path().join(name), time.into()).unwrap();
            }
        }
        let between = |a: &str, b: &str| {
            let q = Query { by_date: true, date_from: a.into(), date_to: b.into(), ..Default::default() };
            try_run(t.path(), q)
        };
        assert_eq!(between("20.05.2024", "20.05.24").unwrap(), ["may"]);
        assert_eq!(between("", "01/06/2024").unwrap(), ["june", "may"]);
        assert_eq!(between("20.05.2024 23:31", "").unwrap(), ["june", "now"]);
        assert!(between("31.02.2024", "").is_err() && between("", "soon").is_err());
        let q = Query { by_newer: true, newer: "2".into(), newer_unit: 1, ..Default::default() };
        assert_eq!(run(t.path(), q), ["now"]);
        let q = Query { by_older: true, older: "1".into(), older_unit: 4, ..Default::default() };
        assert_eq!(run(t.path(), q.clone()), ["june", "may"]);
        // More than there have been.
        assert!(try_run(t.path(), Query { older: "9999".into(), older_unit: 5, ..q }).is_err());
    }

    #[test]
    fn archives_and_documents() {
        let t = tempfile::tempdir().unwrap();
        let word = "<w:p><w:r><w:t>Дого</w:t></w:r><w:r><w:t>вор &#8470;5 &amp; акт</w:t></w:r></w:p><w:p><w:t>end</w:t></w:p>";
        let doc = zipped(&[("word/document.xml", word.as_bytes()), ("x.bin", b"secret")]);
        put(t.path(), "doc.docx", &doc);
        let all = zipped(&[("in/one.txt", b"needle"), ("in/two.txt", b"hay"), ("doc2.docx", &doc)]);
        put(t.path(), "pack.zip", &all);
        let q = Query { masks: "*.txt".into(), ..Default::default() };
        assert!(run(t.path(), q.clone()).is_empty());
        assert_eq!(run(t.path(), Query { archives: true, ..q }), ["one.txt", "two.txt"]);
        assert_eq!(run(t.path(), Query { archives: true, ..text("needle") }), ["one.txt"]);
        let find = |s: &str| run(t.path(), Query { archives: true, words: true, ..text(s) });
        assert_eq!(find("договор №5 & акт"), ["doc.docx", "doc2.docx"]);
        assert!(find("актend").is_empty() && find("говор").is_empty());
        assert!(run(t.path(), Query { office: false, ..text("договор") }).is_empty());
        let s = Search::start(Query { archives: true, ..text("needle") }.params(vec![t.path().into()]).unwrap());
        while !s.poll(0).finished {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let f = s.poll(0).found.remove(0);
        assert_eq!((f.path, f.inner.as_deref()), (t.path().join("pack.zip"), Some("in/one.txt")));
    }

    fn finished(p: Params) -> (Vec<String>, Vec<Skipped>) {
        let s = Search::start(p);
        while !s.poll(0).finished {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let found = s.poll(0).found.iter().filter_map(|f| f.inner.clone()).collect();
        let skipped = s.skipped.lock().unwrap().clone();
        (found, skipped)
    }

    #[test]
    fn archives_in_archives() {
        let t = tempfile::tempdir().unwrap();
        let mut inner = zipped(&[("deep/needle.txt", b"needle")]);
        for level in ["d", "c", "b", "a"] {
            let name = format!("{level}.zip");
            inner = zipped(&[(&name, &inner), (&format!("{level}.txt"), b"needle")]);
        }
        put(t.path(), "all.zip", &inner);
        let params = |q: Query| Query { archives: true, ..q }.params(vec![t.path().into()]).unwrap();
        // Four archives are inside of each other, and only three are looked into.
        let names = Query { masks: "*.txt".into(), ..Default::default() };
        let way = ["a.txt", "a.zip/b.txt", "a.zip/b.zip/c.txt", "a.zip/b.zip/c.zip/d.txt"];
        for q in [names.clone(), Query { masks: "*.txt".into(), ..text("needle") }] {
            let (mut found, skipped) = finished(params(q));
            found.sort_by_key(|f| f.len());
            assert_eq!(found, way);
            assert_eq!(skipped.len(), 1);
            assert!(skipped[0].path.ends_with("d.zip") && skipped[0].why.contains('3'), "{skipped:?}");
        }
        let mut p = params(names.clone());
        p.limits.depth = 9;
        let (found, skipped) = finished(p);
        assert!(found.len() == 5 && skipped.is_empty() && found.iter().any(|f| f.ends_with("d.zip/deep/needle.txt")));
        // What was found before the limit stays.
        for limit in 0..3 {
            let mut p = params(names.clone());
            match limit {
                0 => p.limits.files = 3,
                1 => p.limits.bytes = 700,
                _ => p.limits.time = Duration::ZERO,
            }
            let (found, skipped) = finished(p);
            assert!((1..4).contains(&found.len()) && found.contains(&"a.txt".to_string()), "{limit}: {found:?}");
            assert_eq!(skipped.len(), 1, "{limit}: {skipped:?}");
        }
        // A panel can show such a place, and a file in it can be unpacked.
        let file = t.path().join("all.zip");
        let place = Location::Archive { file: file.clone(), inner: "a.zip/b.zip".into() };
        let list = crate::vfs::list(&place, false, &AtomicBool::new(false)).unwrap();
        assert!(list.iter().any(|e| e.path == Path::new("a.zip/b.zip/c.txt")), "{list:?}");
        assert_eq!(archive::stats(&file, "a.zip", &["a.zip/b.txt".into()]).unwrap(), (1, 6));
        assert!(archive::is_nested(&file, "a.zip") && !archive::is_nested(&file, "a.txt"));
    }

    #[test]
    fn always_in_the_same_order() {
        let t = tempfile::tempdir().unwrap();
        for dir in ["b", "a b", "a/b", "A2"] {
            fs::create_dir_all(t.path().join(dir)).unwrap();
            for i in 0..40 {
                // Files of different sizes are ready at different times.
                let text = "needle ".repeat(1 + (i * 7919) % 5000);
                fs::write(t.path().join(dir).join(format!("File{i:02}.txt")), text).unwrap();
            }
        }
        put(t.path(), "b/pack.zip", &zipped(&[("z/x.txt", b"needle"), ("a.txt", b"needle")]));
        let search = |stop: bool| {
            let q = Query { archives: true, ..text("needle") };
            let s = Search::start(q.params(vec![t.path().into()]).unwrap());
            loop {
                let status = s.poll(0);
                if status.finished {
                    assert_eq!(status.stopped, stop);
                    return status.found.iter().map(|f| f.show()).collect::<Vec<_>>();
                }
                if stop && status.found.len() > 5 {
                    s.stop();
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let first = search(false);
        assert_eq!(first.len(), 162);
        let short = |s: &String| s[t.path().to_string_lossy().len() + 1..].replace('\\', "/");
        let at = [0, 40, 80, 120, 160, 161].map(|i| short(&first[i]));
        assert_eq!(at, ["a/b/File00.txt", "a b/File00.txt", "A2/File00.txt", "b/File00.txt", "b/pack.zip/a.txt", "b/pack.zip/z/x.txt"]);
        for _ in 0..3 {
            assert_eq!(search(false), first);
        }
    }

    #[test]
    fn a_part_is_in_order_too() {
        let place = std::env::temp_dir();
        let found = |n: &str| Found { path: place.join(n), inner: None, size: 0, modified: None, is_dir: false, group: 0 };
        let status = Status { found: ["c", "B", "a"].map(found).to_vec(), ..Default::default() };
        let s = Search { status: Arc::new(Mutex::new(status)), skipped: Default::default(), cancel: Default::default(), grouped: false };
        assert_eq!(s.poll(3).found.len(), 0);
        s.stop();
        let end = s.poll(3);
        assert!(end.stopped && end.finished);
        assert_eq!(end.found.iter().map(|f| f.name()).collect::<Vec<_>>(), ["a", "B", "c"]);
    }

    #[test]
    fn equal_files() {
        let t = tempfile::tempdir().unwrap();
        for d in ["x", "y", "z"] {
            fs::create_dir(t.path().join(d)).unwrap();
        }
        let big = |end: u8| [vec![7; 100_000], vec![end]].concat();
        for (name, data) in [
            ("x/a.txt", &b"one"[..]),
            ("y/A.TXT", b"two"),
            ("z/a.txt", b"three"),
            ("x/big", &big(1)),
            ("y/copy", &big(1)),
            ("z/other", &big(2)),
        ] {
            put(t.path(), name, data);
        }
        let find = |same_name, same_size, same_content| {
            run(t.path(), Query { duplicates: true, same_name, same_size, same_content, ..Default::default() })
        };
        assert_eq!(find(true, false, false).len(), 3);
        let mut two = find(true, true, false);
        two.sort();
        assert_eq!(two, ["A.TXT", "a.txt"]);
        assert_eq!(find(false, true, false).len(), 5);
        let mut same = find(false, false, true);
        same.sort();
        assert_eq!(same, ["big", "copy"]);
        // The same folder twice does not make copies.
        let q = Query { duplicates: true, same_name: false, same_content: true, ..Default::default() };
        let s = Search::start(q.params(vec![t.path().join("x"), t.path().join("x")]).unwrap());
        while !s.poll(0).finished {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(s.poll(0).found.is_empty());
    }

    #[test]
    fn templates_are_kept() {
        let mut q = text("x");
        q.attributes[2] = Some(true);
        q.depth = Some(3);
        let json = serde_json::to_string(&q).unwrap();
        assert_eq!(serde_json::from_str::<Query>(&json).unwrap(), q);
        assert_eq!(serde_json::from_str::<Query>("{}").unwrap(), Query::default());
    }
}
