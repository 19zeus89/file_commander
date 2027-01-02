//! Long file operations. Each one runs on its own thread; the interface polls
//! [`Op::snapshot`] and answers questions with [`Op::answer`].

use crate::archive::{self, PackOptions};
use crate::fsutil::Stamp;
use crate::links::{Plan, Trouble};
use crate::filter::{Count, Filter};
pub use crate::filter::CopyOptions;
use crate::journal::{self, Did, Item, Look, Record};
pub use crate::question::{Answer, Exists, FileInfo, Question, Side, Since, Thing, Verdict};
use crate::drives::has_trash;
use crate::{busy, checksum, fsutil, links, rename, threads, tr};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use crate::fs::{self, File};
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// The user pressed Cancel.
#[derive(Clone, Copy, Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for Cancelled {}

#[derive(Debug)]
pub enum PumpError {
    Cancelled,
    Io(io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Scanning,
    Running,
    Paused,
    Waiting,
    Finished,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub phase: Phase,
    pub files_total: u64,
    pub files_done: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub source: String,
    pub target: String,
    pub file_total: u64,
    pub file_done: u64,
    /// The shown file is complete and compared with the original now.
    pub checking: bool,
    /// Bytes per second.
    pub speed: f64,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
    pub question: Option<Question>,
    /// Sizes of directories, see [`Job::DirSizes`].
    pub sizes: Vec<(PathBuf, u64)>,
    /// Text to be shown when the operation ends.
    pub report: Option<String>,
    pub cancelled: bool,
    /// Something was left out, `notes` tell what.
    pub partial: bool,
}

impl Progress {
    /// Above the list of what the operation has to tell.
    pub fn outcome(&self, title: &str) -> String {
        match (self.cancelled, self.partial) {
            (true, _) => format!("{title}: {}", tr("stopped on the way")),
            (_, true) => format!("{title}: {}", tr("done, but not everything")),
            _ => title.to_string(),
        }
    }

    /// 0.0 to 1.0.
    pub fn fraction(&self) -> f32 {
        let part = |done: u64, total: u64| (done as f64 / total as f64).min(1.0) as f32;
        if self.bytes_total > 0 {
            part(self.bytes_done, self.bytes_total)
        } else if self.files_total > 0 {
            part(self.files_done, self.files_total)
        } else {
            0.0
        }
    }

    pub fn file_fraction(&self) -> f32 {
        if self.file_total == 0 {
            0.0
        } else {
            (self.file_done as f64 / self.file_total as f64).min(1.0) as f32
        }
    }

    pub fn remaining(&self) -> Option<Duration> {
        (self.speed > 1.0 && self.bytes_total > self.bytes_done).then(|| {
            Duration::from_secs_f64((self.bytes_total - self.bytes_done) as f64 / self.speed)
        })
    }
}

struct Shared {
    state: Mutex<Progress>,
    answer: Mutex<Option<Answer>>,
    wake: Condvar,
    cancel: AtomicBool,
    paused: AtomicBool,
    /// What the user has decided for all the following files.
    rules: Mutex<Rules>,
    /// Belongs to the thread whose question is on the screen.
    asking: Mutex<()>,
    /// When and at how many bytes the speed was measured last.
    mark: Mutex<(Instant, u64)>,
    /// The thread whose file is shown, 0 if it is done with it.
    shown: AtomicU64,
    /// Files with several names that must not be wiped, even if one name after the
    /// other has gone and only one is left.
    spared: Mutex<HashSet<(u64, u64)>>,
    /// Of wiping: files, names that were only deleted, skipped ones.
    wiped: [AtomicU64; 3],
    links: OnceLock<Plan>,
    /// Links in the way of folders: what the user has said, and about which target.
    decided: Mutex<HashMap<PathBuf, (PathBuf, Answer)>>,
    /// How many things have been moved, and the first of them.
    moved: Mutex<(u64, Vec<PathBuf>)>,
    /// Files and links that a folder shall replace: where the folder is, and the name
    /// that the old one has until the folder is complete.
    displaced: Mutex<HashMap<PathBuf, PathBuf>>,
    /// More than one question about taken names is possible, and about folders.
    many: AtomicBool,
    several: AtomicBool,
    options: OnceLock<CopyOptions>,
    filter: OnceLock<Filter>,
    /// What the user lets go before the operation starts, if it is still the same.
    agreed: Mutex<HashMap<PathBuf, Option<Stamp>>>,
    /// Targets that the user has decided about, each with its source.
    answered: Mutex<HashMap<PathBuf, PathBuf>>,
    /// Two compared folders are made equal.
    compared: AtomicBool,
    /// For the history, and whether it is written at all.
    items: Mutex<Vec<Item>>,
    remember: bool,
    cut: AtomicBool,
    skipped: AtomicU64,
    /// One thing gets another name, nothing is copied.
    renaming: AtomicBool,
}

#[derive(Clone, Copy)]
struct Rules {
    /// For files, for links, and for things of different kinds.
    exists: [Exists; 3],
    /// Go into the folders that are there already.
    merge: Option<bool>,
    skip_long: bool,
    skip_errors: bool,
    /// Do not go into linked folders.
    skip_linked: bool,
    /// Files with several names: delete the name or skip.
    other_names: Option<bool>,
    /// Links that are packed: take the contents or skip. The first is for links
    /// inside, the second for those that lead out.
    pack_links: [Option<bool>; 2],
}

impl Rules {
    fn new() -> Rules {
        Rules { exists: [Exists::Ask; 3], merge: None, skip_long: false, skip_errors: false, skip_linked: false, other_names: None, pack_links: [None; 2] }
    }

    /// Which of the rules holds.
    fn class(source: &FileInfo, target: Thing) -> usize {
        match source.thing {
            t if t != target => 2,
            Thing::Link => 1,
            _ => 0,
        }
    }

    /// The user has answered with "all". That holds for questions of the same kind.
    fn learn(&mut self, q: &Question, answer: &Answer) {
        match (q, answer) {
            (Question::FileExists { source, target, .. }, Answer::Exists(e, true)) => {
                self.exists[Rules::class(source, target.thing)] = *e;
            }
            (Question::OtherThing { .. }, Answer::SkipAll) => self.exists[2] = Exists::Skip,
            (Question::FolderExists { .. }, Answer::MergeAll) => self.merge = Some(true),
            (Question::FolderExists { .. }, Answer::SkipAll) => self.merge = Some(false),
            (Question::LongName { .. }, Answer::SkipAll) => self.skip_long = true,
            (Question::FolderLink { .. }, Answer::SkipAll) => self.skip_linked = true,
            (Question::OtherNames { .. }, Answer::SkipAll) => self.other_names = Some(false),
            (Question::OtherNames { .. }, Answer::NameOnlyAll) => self.other_names = Some(true),
            (Question::PackLink { outside, .. }, Answer::SkipAll) => self.pack_links[*outside as usize] = Some(false),
            (Question::PackLink { outside, .. }, Answer::ContentsAll) => self.pack_links[*outside as usize] = Some(true),
            (_, Answer::SkipAll) => self.skip_errors = true,
            _ => {}
        }
    }
}

/// A thread that has failed leaves nothing half done under these locks.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteMode {
    Trash,
    Permanent,
    /// Overwrites the contents before deleting.
    Wipe,
}

#[derive(Clone, Debug)]
pub enum SyncStep {
    /// `root` is the folder that has been compared; nothing outside of it changes.
    /// The other two are what the user has seen: a changed file is not copied, and one
    /// that has changed or has come is not replaced without a question.
    Copy { from: PathBuf, to: PathBuf, root: PathBuf, from_seen: Option<Stamp>, to_seen: Option<Stamp> },
    /// Only the folder itself.
    Folder { from: PathBuf, to: PathBuf, root: PathBuf },
    /// A folder has to be empty. `other`: the folder that it has been compared with, and
    /// the place there where nothing may be.
    Delete { path: PathBuf, root: PathBuf, seen: Option<Stamp>, other: Option<(PathBuf, PathBuf)> },
}

/// Changes of attributes; `None` leaves the value alone.
#[derive(Clone, Debug, Default)]
pub struct AttrChange {
    /// Bits to set and to clear: Windows attributes or Unix mode bits.
    pub set: u32,
    pub clear: u32,
    pub times: fs::Times,
    /// Names or numbers of the new owner and group, for Unix.
    pub owner: Option<String>,
    pub group: Option<String>,
    pub recursive: bool,
    pub only: Only,
}

/// What is changed in the folders.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Only {
    #[default]
    Everything,
    Files,
    Folders,
}

impl AttrChange {
    pub fn is_empty(&self) -> bool {
        self.set | self.clear == 0 && self.times.is_empty() && self.owner.is_none() && self.group.is_none()
    }
}

#[derive(Clone, Debug)]
pub enum Job {
    Copy {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        /// New name or mask for the copied items.
        rename: Option<String>,
        exists: Exists,
        moving: bool,
        options: CopyOptions,
    },
    /// The same, but each thing has a place of its own.
    Place { pairs: Vec<(PathBuf, PathBuf)>, exists: Exists, moving: bool, options: CopyOptions },
    /// Takes an operation back.
    Undo(journal::Undo),
    Delete { paths: Vec<PathBuf>, mode: DeleteMode },
    /// `moving`: what has been extracted leaves the archive, which has to be a zip.
    Extract { file: PathBuf, base: String, picks: Vec<String>, dest: PathBuf, exists: Exists, moving: bool },
    Pack {
        sources: Vec<PathBuf>,
        target: PathBuf,
        prefix: String,
        options: PackOptions,
        moving: bool,
    },
    /// Each thing goes into an archive of its own.
    PackEach { pairs: Vec<(PathBuf, PathBuf)>, options: PackOptions, moving: bool },
    DeleteInArchive { file: PathBuf, picks: Vec<String> },
    ChangeArchive { file: PathBuf, change: archive::Change },
    TestArchives(Vec<PathBuf>),
    DirSizes(Vec<PathBuf>),
    Checksum { sources: Vec<PathBuf>, algo: checksum::Algo, output: PathBuf },
    VerifyChecksum(PathBuf),
    Split { file: PathBuf, dest: PathBuf, part: u64 },
    Combine { first: PathBuf, target: PathBuf },
    /// `trash`: what is deleted goes to the recycle bin, where there is one.
    Sync { steps: Vec<SyncStep>, trash: bool },
    Attributes { paths: Vec<PathBuf>, change: AttrChange },
    /// Old and new names. Either all are renamed or none.
    Rename(Vec<(PathBuf, PathBuf)>),
}

impl Job {
    fn sources(&self) -> &[PathBuf] {
        match self {
            Job::Copy { sources, .. }
            | Job::Pack { sources, .. }
            | Job::Checksum { sources, .. } => sources,
            Job::Attributes { paths, .. } => paths,
            Job::TestArchives(files) => files,
            Job::Extract { file, picks, .. } if picks.is_empty() => std::slice::from_ref(file),
            _ => &[],
        }
    }

    pub fn title(&self) -> String {
        tr(match self {
            Job::Copy { moving: true, .. } | Job::Place { moving: true, .. } => "Moving",
            Job::Copy { .. } | Job::Place { .. } => "Copying",
            Job::Undo(_) => "Undoing",
            Job::Delete { mode: DeleteMode::Wipe, .. } => "Wiping",
            Job::Delete { .. } | Job::DeleteInArchive { .. } => "Deleting",
            Job::Extract { .. } => "Extracting",
            Job::Pack { .. } | Job::PackEach { .. } => "Packing",
            Job::ChangeArchive { change, .. } if change.rename.is_empty() => "Creating a folder",
            Job::ChangeArchive { .. } => "Renaming",
            Job::TestArchives(_) => "Testing archives",
            Job::DirSizes(_) => "Calculating sizes",
            Job::Checksum { .. } => "Calculating checksums",
            Job::VerifyChecksum(_) => "Verifying checksums",
            Job::Split { .. } => "Splitting",
            Job::Combine { .. } => "Combining",
            Job::Sync { .. } => "Synchronizing",
            Job::Attributes { .. } => "Changing attributes",
            Job::Rename(_) => "Renaming",
        })
    }
}

/// Handle of a running operation. Dropping it does not stop the work.
#[derive(Clone)]
pub struct Op {
    pub id: u64,
    pub title: String,
    pub started: Instant,
    /// What the operation works on.
    pub sources: Arc<[PathBuf]>,
    shared: Arc<Shared>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static QUEUE: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

impl Op {
    pub fn spawn(job: Job) -> Op {
        Self::start(job, false)
    }

    /// Runs after all previously queued operations are finished.
    pub fn enqueue(job: Job) -> Op {
        Self::start(job, true)
    }

    fn start(job: Job, queued: bool) -> Op {
        let record = Record::new(&job).filter(|_| journal::is_on());
        let shared = Arc::new(Shared {
            state: Mutex::new(Progress {
                phase: if queued { Phase::Queued } else { Phase::Scanning },
                files_total: 0,
                files_done: 0,
                bytes_total: 0,
                bytes_done: 0,
                source: String::new(),
                target: String::new(),
                file_total: 0,
                file_done: 0,
                checking: false,
                speed: 0.0,
                errors: Vec::new(),
                notes: Vec::new(),
                question: None,
                sizes: Vec::new(),
                report: None,
                cancelled: false,
                partial: false,
            }),
            answer: Mutex::new(None),
            wake: Condvar::new(),
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            rules: Mutex::new(Rules::new()),
            asking: Mutex::new(()),
            mark: Mutex::new((Instant::now(), 0)),
            shown: AtomicU64::new(0),
            spared: Mutex::default(),
            wiped: Default::default(),
            links: OnceLock::new(),
            decided: Mutex::default(),
            moved: Mutex::default(),
            displaced: Mutex::default(),
            many: AtomicBool::new(true),
            several: AtomicBool::new(true),
            options: OnceLock::new(),
            filter: OnceLock::new(),
            agreed: Default::default(),
            answered: Default::default(),
            compared: AtomicBool::new(false),
            items: Mutex::default(),
            remember: record.is_some(),
            cut: AtomicBool::new(false),
            skipped: AtomicU64::new(0),
            renaming: AtomicBool::new(false),
        });
        let op = Op {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            title: job.title(),
            started: Instant::now(),
            sources: job.sources().into(),
            shared: shared.clone(),
        };
        let id = op.id;
        if queued {
            QUEUE.lock().unwrap().push_back(id);
        }
        std::thread::spawn(move || {
            let mut ctx = Ctx::new(shared);
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if queued {
                    while QUEUE.lock().unwrap().front() != Some(&id) {
                        ctx.check()?;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    ctx.phase(Phase::Scanning);
                }
                run(&mut ctx, job)
            }));
            if queued {
                QUEUE.lock().unwrap().retain(|q| *q != id);
            }
            let mut s = ctx.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            match res {
                Ok(Ok(())) => {}
                Ok(Err(Cancelled)) => s.cancelled = true,
                Err(_) => s.errors.push(tr("Internal error, the operation was stopped")),
            }
            if let Some(record) = record {
                let end = s.clone();
                drop(s);
                ctx.write_history(record, &end);
                s = ctx.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            }
            s.question = None;
            s.phase = Phase::Finished;
        });
        op
    }

    pub fn snapshot(&self) -> Progress {
        let mut s = lock(&self.shared.state).clone();
        // Some of the threads may still be at work then.
        s.phase = match s.phase {
            Phase::Finished => Phase::Finished,
            _ if s.question.is_some() => Phase::Waiting,
            _ if self.is_paused() => Phase::Paused,
            p => p,
        };
        s
    }

    pub fn is_finished(&self) -> bool {
        let s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        s.phase == Phase::Finished
    }

    pub fn answer(&self, answer: Answer) {
        if answer == Answer::Retry {
            commander_ssh::try_again();
        }
        // Cleared before the thread can wake up, so a question seen afterwards
        // is a new one, even when it reads the same (a wrong password).
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).question = None;
        *self.shared.answer.lock().unwrap() = Some(answer);
        self.shared.wake.notify_all();
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
        // Taking the lock guarantees that a waiting thread sees the flag.
        drop(self.shared.answer.lock().unwrap());
        self.shared.wake.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, on: bool) {
        self.shared.paused.store(on, Ordering::SeqCst);
        self.shared.wake.notify_all();
    }

    /// Blocks until the end; for tests and scripts.
    pub fn wait(&self) -> Progress {
        while !self.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.snapshot()
    }
}

pub enum ExistsChoice {
    /// With the file that is there now and may be replaced.
    Write(PathBuf, Option<Stamp>),
    Append(PathBuf),
    Skip,
}

/// What a library does that works in threads of its own.
#[derive(Clone, Default)]
pub struct Pace {
    /// The bytes that it has got, and how many of them are done.
    pub read: Arc<AtomicU64>,
    pub done: Arc<AtomicU64>,
    pub stop: Arc<AtomicBool>,
}

/// State of a running operation, seen from one of its threads.
pub struct Ctx {
    shared: Arc<Shared>,
    /// Which thread it is.
    id: u64,
    /// How much of the file this thread has done.
    file_done: u64,
    /// What is copied now, and where to.
    doing: (PathBuf, PathBuf),
    /// The new file cannot be added to an old one.
    whole: bool,
    /// The file that is written now, if it is not clear from the error.
    target: PathBuf,
    /// It was this new file that had the error, not the one that is read.
    wrong: Option<PathBuf>,
}

impl Ctx {
    fn new(shared: Arc<Shared>) -> Ctx {
        Ctx {
            shared,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            file_done: 0,
            doing: Default::default(),
            whole: false,
            target: PathBuf::new(),
            wrong: None,
        }
    }

    fn state(&self) -> MutexGuard<'_, Progress> {
        lock(&self.shared.state)
    }

    /// Something has been left out.
    pub fn partial(&self) {
        self.state().partial = true;
    }

    fn phase(&self, p: Phase) {
        self.state().phase = p;
    }

    /// What the user has chosen beforehand. Something that would destroy a thing of
    /// another kind is asked about all the same.
    fn set_exists(&self, e: Exists) {
        let mut rules = lock(&self.shared.rules);
        let harmless = matches!(e, Exists::Skip | Exists::AutoRename);
        rules.exists = [e, e, if harmless { e } else { Exists::Ask }];
        rules.merge = (e != Exists::Ask).then_some(true);
    }


    /// Shows how far `work` is, and stops it on cancel.
    pub fn watched<T>(&mut self, pace: &Pace, work: impl FnOnce(&mut Ctx) -> io::Result<T>) -> io::Result<T> {
        // The same file, seen from another thread.
        let mut other = Ctx { id: self.id, ..Ctx::new(self.shared.clone()) };
        let res = std::thread::scope(|s| {
            let (_end, ended) = sync_channel::<()>(0);
            s.spawn(move || {
                let mut before = 0;
                loop {
                    let last = ended.recv_timeout(Duration::from_millis(100)) != Err(RecvTimeoutError::Timeout);
                    // It may do more than the files, like the headers of an archive.
                    let now = pace.done.load(Ordering::Relaxed).min(pace.read.load(Ordering::Relaxed));
                    if now > before {
                        other.add_bytes(now - before);
                        before = now;
                        let mut s = other.state();
                        s.file_done = s.file_done.min(s.file_total);
                    }
                    if other.shared.cancel.load(Ordering::Relaxed) {
                        pace.stop.store(true, Ordering::Relaxed);
                    }
                    if last {
                        return;
                    }
                }
            });
            work(self)
        });
        match self.check() {
            Err(c) if res.is_err() => Err(io::Error::other(c)),
            _ => res,
        }
    }

    /// The time until now does not count for the speed.
    fn restart_clock(&self) {
        let done = self.state().bytes_done;
        *lock(&self.shared.mark) = (Instant::now(), done);
    }

    /// Stops on cancel and sleeps while paused.
    pub fn check(&mut self) -> Result<(), Cancelled> {
        if self.shared.cancel.load(Ordering::Relaxed) {
            return Err(Cancelled);
        }
        if self.shared.paused.load(Ordering::Relaxed) {
            let mut guard = lock(&self.shared.answer);
            while self.shared.paused.load(Ordering::SeqCst)
                && !self.shared.cancel.load(Ordering::SeqCst)
            {
                guard = self.shared.wake.wait_timeout(guard, Duration::from_millis(200)).unwrap().0;
            }
            drop(guard);
            self.restart_clock();
            return self.check();
        }
        Ok(())
    }

    pub fn ask(&mut self, q: Question) -> Result<Answer, Cancelled> {
        self.ask_unless(q, |_| false).map(|a| a.expect("asked"))
    }

    /// Several threads may have a question; they ask one after the other. `None`
    /// if the user has decided about all of them in the meantime.
    fn ask_unless(&mut self, q: Question, decided: impl Fn(&Rules) -> bool) -> Result<Option<Answer>, Cancelled> {
        let shared = self.shared.clone();
        let _turn = lock(&shared.asking);
        if decided(&lock(&shared.rules)) {
            return Ok(None);
        }
        *lock(&shared.answer) = None;
        self.state().question = Some(q.clone());
        let mut guard = lock(&shared.answer);
        let answer = loop {
            if shared.cancel.load(Ordering::SeqCst) {
                break Answer::Cancel;
            }
            if let Some(a) = guard.take() {
                break a;
            }
            guard = shared.wake.wait(guard).unwrap();
        };
        drop(guard);
        self.state().question = None;
        self.restart_clock();
        if answer == Answer::Cancel {
            return Err(Cancelled);
        }
        lock(&shared.rules).learn(&q, &answer);
        Ok(Some(answer))
    }

    pub fn ask_password(&mut self, file: &Path) -> Result<String, Cancelled> {
        match self.ask(Question::Password { text: archive::password_request(file) })? {
            Answer::Password(p) => Ok(p),
            _ => Err(Cancelled),
        }
    }

    pub fn set_totals(&mut self, files: u64, bytes: u64) {
        let mut s = self.state();
        (s.files_total, s.bytes_total) = (files, bytes);
        (s.files_done, s.bytes_done) = (0, 0);
        s.phase = Phase::Running;
    }

    pub fn add_totals(&mut self, files: u64, bytes: u64) {
        let mut s = self.state();
        s.files_total += files;
        s.bytes_total += bytes;
    }

    pub fn start_file(&mut self, from: &Path, to: &Path, size: u64) {
        self.file_done = 0;
        let mut s = lock(&self.shared.state);
        s.phase = Phase::Running;
        // Of several files at once the largest one is shown.
        let shown = self.shared.shown.load(Ordering::Relaxed);
        if shown == 0 || shown == self.id || size >= s.file_total {
            self.shared.shown.store(self.id, Ordering::Relaxed);
            s.source = fs::show(&from);
            s.target = fs::show(&to);
            s.file_total = size;
            s.file_done = 0;
            s.checking = false;
        }
    }

    fn is_shown(&self) -> bool {
        self.shared.shown.load(Ordering::Relaxed) == self.id
    }

    pub(crate) fn checks_copy(&self) {
        if self.is_shown() {
            self.state().checking = true;
        }
    }

    fn leave_file(&self) {
        let _ = self.shared.shown.compare_exchange(self.id, 0, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn finish_file(&mut self) {
        self.state().files_done += 1;
        self.leave_file();
    }

    /// A retry starts from the beginning.
    pub(crate) fn restart_file(&mut self) {
        let done = std::mem::take(&mut self.file_done);
        let mut s = self.state();
        s.bytes_done = s.bytes_done.saturating_sub(done);
        if self.is_shown() {
            (s.file_done, s.checking) = (0, false);
        }
        drop(s);
        if done > 0 {
            self.restart_clock();
        }
    }

    /// The file will not be processed, so it no longer counts.
    pub fn skip_file(&mut self, size: u64) {
        let mut s = self.state();
        s.files_total = s.files_total.saturating_sub(1);
        s.bytes_total = s.bytes_total.saturating_sub(size);
        drop(s);
        self.leave_file();
    }

    pub fn add_bytes(&mut self, n: u64) {
        self.file_done += n;
        let mut s = lock(&self.shared.state);
        s.bytes_done += n;
        if self.is_shown() {
            s.file_done += n;
        }
        let mut mark = lock(&self.shared.mark);
        let elapsed = mark.0.elapsed().as_secs_f64();
        if elapsed >= 0.5 {
            let now = (s.bytes_done - mark.1.min(s.bytes_done)) as f64 / elapsed;
            s.speed = if s.speed == 0.0 { now } else { s.speed * 0.6 + now * 0.4 };
            *mark = (Instant::now(), s.bytes_done);
        }
    }

    pub fn fail(&mut self, path: &Path, e: &io::Error) {
        let mut text = format!("{}: {}", fs::show(&path), describe(e));
        if let Some(d) = archive::details(e) {
            text += &format!("\n{}: {d}", tr("Details"));
        }
        self.state().errors.push(text);
        let mut item = Item::new(Did::Failed, path, Path::new(""));
        // The place is needed to try it once more.
        let (from, to) = &self.doing;
        let dir = |p: &Path| fs::parent(p).map(Path::to_path_buf);
        if path == from || path == to || dir(path) == dir(to) && path != from {
            item = Item::new(Did::Failed, from, to);
        }
        item.why = journal::reason(e);
        self.remember(item);
    }

    /// For the history.
    fn remember(&self, item: Item) {
        if item.did == Did::Skipped {
            self.shared.skipped.fetch_add(1, Ordering::Relaxed);
        }
        if !self.shared.remember {
            return;
        }
        let mut items = lock(&self.shared.items);
        // Failures are more important than the rest.
        if items.len() < journal::MOST || item.did == Did::Failed && items.len() < 2 * journal::MOST {
            items.push(item);
        } else {
            self.shared.cut.store(true, Ordering::Relaxed);
        }
    }

    fn write_history(&self, mut record: Record, end: &Progress) {
        let items = std::mem::take(&mut *lock(&self.shared.items));
        record.failed = end.errors.len() as u64;
        record.skipped = self.shared.skipped.load(Ordering::Relaxed);
        // Deleting counts what it has tried.
        let tried = matches!(record.kind, journal::Kind::Trash | journal::Kind::Delete | journal::Kind::Wipe);
        record.done = end.files_done.saturating_sub(if tried { record.failed } else { 0 });
        record.end = match () {
            _ if end.cancelled => journal::End::Cancelled,
            _ if end.partial || record.failed + record.skipped > 0 => journal::End::Partly,
            _ => journal::End::Done,
        };
        record.cut = self.shared.cut.load(Ordering::Relaxed);
        // What has no place in the list is told here.
        record.notes = end.notes.iter().take(50).cloned().collect();
        let changed = items.iter().any(|i| !matches!(i.did, Did::Skipped | Did::Failed)) || record.kind == journal::Kind::Other;
        if changed || record.failed + record.skipped > 0 {
            journal::write(record, &items);
        }
    }

    /// The copy is read again, so there is more to do.
    fn work(&self, size: u64) -> u64 {
        if self.shared.options.get().is_some_and(|o| o.verify) { size * 3 } else { size }
    }

    fn wants(&self, path: &Path, folder: bool) -> bool {
        self.shared.filter.get().is_none_or(|f| f.wants(path, folder))
    }

    pub fn note(&mut self, text: String) {
        self.state().notes.push(text);
    }

    pub fn errors(&self) -> usize {
        self.state().errors.len()
    }

    /// Something has been left out.
    pub fn omit(&mut self, why: &str, path: &Path) {
        self.note(format!("{}: {}", tr(why), fs::show(path)));
        self.state().partial = true;
        self.remember(Item { why: tr(why), ..Item::new(Did::Skipped, path, Path::new("")) });
    }

    /// Whether to pack what a link leads to.
    pub fn ask_pack_link(&mut self, path: &Path, target: PathBuf, outside: bool) -> Result<bool, Cancelled> {
        let q = Question::PackLink { path: path.to_path_buf(), target, outside };
        let answer = self.ask_unless(q, |r| r.pack_links[outside as usize].is_some())?;
        Ok(match answer {
            Some(a) => matches!(a, Answer::Contents | Answer::ContentsAll),
            None => lock(&self.shared.rules).pack_links[outside as usize] == Some(true),
        })
    }

    pub fn report(&mut self, text: String) {
        self.state().report = Some(text);
    }

    fn renaming(&self) -> bool {
        self.shared.renaming.load(Ordering::Relaxed)
    }

    /// What a finished move is called in the history.
    fn moves(&self) -> Did {
        if self.renaming() { Did::Renamed } else { Did::Moved }
    }

    /// What was at `from` is at `to` now, or a copy of it.
    fn placed(&self, from: &Path, to: &Path) {
        if let Some(plan) = self.shared.links.get() {
            plan.place(from, to);
        }
    }

    /// The old place is empty. It is told if the rest does not follow.
    fn moved(&self, to: &Path) {
        let mut moved = lock(&self.shared.moved);
        moved.0 += 1;
        if moved.1.len() < SHOWN {
            moved.1.push(to.to_path_buf());
        }
    }

    /// Runs a step, letting the user retry or skip it when it fails.
    /// `None` means skipped.
    pub fn attempt<T>(
        &mut self,
        path: &Path,
        mut step: impl FnMut(&mut Ctx) -> Result<T, PumpError>,
    ) -> Result<Option<T>, Cancelled> {
        loop {
            self.wrong = None;
            let e = match step(self) {
                Ok(v) => return Ok(Some(v)),
                Err(PumpError::Cancelled) => return Err(Cancelled),
                Err(PumpError::Io(e)) => e,
            };
            let wrong = self.wrong.take();
            let path = wrong.as_deref().unwrap_or(path);
            let q = Question::Error { path: path.to_path_buf(), message: describe_fully(path, &e) };
            if self.ask_unless(q, |r| r.skip_errors)? == Some(Answer::Retry) {
                continue;
            }
            self.fail(path, &e);
            return Ok(None);
        }
    }

    fn attempt_io<T>(
        &mut self,
        path: &Path,
        mut step: impl FnMut() -> io::Result<T>,
    ) -> Result<Option<T>, Cancelled> {
        self.attempt(path, |_| step().map_err(PumpError::Io))
    }

    /// Copies a stream with progress. Tells how long it was.
    pub fn pump(&mut self, from: &mut dyn Read, to: &mut dyn Write) -> Result<u64, PumpError> {
        let mut buf = vec![0u8; 256 * 1024];
        let mut all = 0;
        loop {
            self.check().map_err(|_| PumpError::Cancelled)?;
            let n = match from.read(&mut buf) {
                Ok(0) => return Ok(all),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(PumpError::Io(e)),
            };
            to.write_all(&buf[..n]).map_err(|e| self.not_written(e))?;
            self.add_bytes(n as u64);
            all += n as u64;
        }
    }

    /// What is written from now on.
    pub fn writes(&mut self, file: &Path) {
        self.target = file.to_path_buf();
        self.wrong = None;
    }

    /// The message about this error names the new file.
    pub fn not_written(&mut self, e: io::Error) -> PumpError {
        self.wrong = Some(self.target.clone()).filter(|p| !p.as_os_str().is_empty());
        PumpError::Io(e)
    }

    /// Whether the last error was one of the new file.
    pub fn is_written(&self) -> bool {
        self.wrong.is_some()
    }

    /// The same as [`Ctx::fail`] for what may be an error of `file` or of the new file.
    pub fn fail_either(&mut self, file: &Path, e: &io::Error) {
        let wrong = self.wrong.take();
        self.fail(wrong.as_deref().unwrap_or(file), e);
    }

    /// The end of a file that was written, see [`File::close`]. `like` has the mode and the
    /// time for a file of another computer.
    pub fn close(&mut self, file: File, mode: Option<u32>, modified: Option<SystemTime>) -> Result<(), PumpError> {
        let mut stopped = false;
        let res = file.close(mode, modified, &mut || {
            stopped = self.check().is_err();
            !stopped
        });
        match res {
            Ok(()) => Ok(()),
            Err(_) if stopped => Err(PumpError::Cancelled),
            Err(e) => Err(self.not_written(e)),
        }
    }

    /// Nothing may stay of an unfinished file. If it has to, the user is told where it is.
    pub fn discard(&mut self, file: &Path) {
        if !fs::discard(file) {
            let text = match fs::is_computer(file) {
                true => "An unfinished copy may have stayed on the server, it is deleted at the next connection, if the program is not closed before",
                false => "An unfinished copy could not be deleted",
            };
            self.note(format!("{}: {}", tr(text), fs::show(&file)));
        }
    }

    /// The same for a file that cannot be added to another one.
    pub fn resolve_whole(&mut self, source: &FileInfo, target: PathBuf) -> Result<ExistsChoice, Cancelled> {
        self.whole = true;
        let choice = self.resolve_exists(source, target);
        self.whole = false;
        choice
    }

    /// Decides what to do when the target may already exist.
    pub fn resolve_exists(&mut self, source: &FileInfo, target: PathBuf) -> Result<ExistsChoice, Cancelled> {
        let mut target = target;
        let mut verdict = None;
        loop {
            let Some(place) = self.short_name(target)? else { return Ok(ExistsChoice::Skip) };
            target = place;
            let Ok(meta) = fs::symlink_metadata(&target) else {
                return Ok(ExistsChoice::Write(target, None));
            };
            let old = FileInfo::of(&target, &meta);
            let mut seen = Stamp::new(&meta).of_file(&target);
            let class = Rules::class(source, old.thing);
            if let Some(why) = (class == 0).then(|| one_file(source, &target)).flatten() {
                let text = format!("{}\n→ {}", tr(why), fs::show(&target));
                self.fail(&source.path, &io::Error::new(io::ErrorKind::InvalidInput, text));
                return Ok(ExistsChoice::Skip);
            }
            let mut policy = lock(&self.shared.rules).exists[class];
            // This holds only once.
            let known = lock(&self.shared.agreed).get_mut(&target).map(Option::take);
            let mut since = match &known {
                Some(Some(s)) if *s == seen => None,
                Some(_) => Some(Since::Comparison),
                None => self.shared.compared.load(Ordering::Relaxed).then_some(Since::Nothing),
            };
            let agreed = known.flatten().filter(|_| since.is_none());
            let decided = agreed.is_some();
            if let Some(s) = agreed {
                policy = Exists::Overwrite;
                seen = s.join(seen);
            }
            if policy == Exists::Ask {
                seen = seen.guard(&target);
                // The guard has come a moment later.
                if Stamp::exact(&target).as_ref() != Some(&seen) {
                    continue;
                }
                if lock(&self.shared.answered).get(&target).is_some_and(|from| *from == source.path) {
                    since = Some(Since::Answer);
                }
                let q = self.taken_name(source, old.clone(), verdict, since)?;
                let Some(answer) = self.ask_unless(q, |r| r.exists[class] != Exists::Ask)? else { continue };
                if matches!(answer, Answer::Exists(..) | Answer::Replace) {
                    lock(&self.shared.answered).insert(target.clone(), source.path.clone());
                }
                match answer {
                    Answer::Exists(p, _) => policy = p,
                    // Only a thing of another kind; the user knows that it will go.
                    Answer::Replace => policy = Exists::Overwrite,
                    Answer::Rename(name) => {
                        // The new name may be taken too, so look again.
                        if is_name(&name) {
                            target = named(&target, &name);
                            verdict = None;
                        }
                        continue;
                    }
                    Answer::RenameOld(name) => {
                        if is_name(&name) && !self.rename_old(&target, &name, &seen)? {
                            return Ok(ExistsChoice::Skip);
                        }
                        continue;
                    }
                    Answer::Compare => {
                        verdict = self.attempt(&source.path, |ctx| compare(ctx, &source.path, &target, |_, _| {}))?;
                        continue;
                    }
                    Answer::Append => return Ok(ExistsChoice::Append(target)),
                    _ => return Ok(ExistsChoice::Skip),
                }
            }
            let unasked = decided || lock(&self.shared.rules).exists[class] != Exists::Ask;
            let mut seen = Some(seen);
            let write = match policy {
                Exists::Overwrite => true,
                Exists::OverwriteOlder => source.modified > old.modified,
                Exists::OverwriteSmaller => source.size > old.size,
                Exists::OverwriteLarger => source.size < old.size,
                Exists::AutoRename => {
                    target = free_name(&target);
                    seen = None;
                    true
                }
                Exists::Ask | Exists::Skip => false,
            };
            if write && unasked && class == 0 && seen.is_some() && fsutil::names(&target).is_some_and(|n| n.0 > 1) {
                self.note(format!("{}: {}", tr("The replaced file has other names (hard links), they keep the old contents"), fs::show(&target)));
            }
            if !write {
                self.remember(Item { why: tr("The name is taken"), ..Item::new(Did::Skipped, &source.path, &target) });
            }
            return Ok(if write { ExistsChoice::Write(target, seen) } else { ExistsChoice::Skip });
        }
    }

    /// The question for two things that want one name.
    fn taken_name(
        &mut self,
        source: &FileInfo,
        mut old: FileInfo,
        verdict: Option<Verdict>,
        since: Option<Since>,
    ) -> Result<Question, Cancelled> {
        let free = fs::show_name(free_name(&old.path).file_name().unwrap_or_default());
        let (source, many) = (source.clone().complete(), self.shared.many.load(Ordering::Relaxed));
        if source.thing == old.thing {
            let append = !self.renaming() && !self.whole;
            return Ok(Question::FileExists { source, target: old.complete(), verdict, free, many, append, since });
        }
        if old.thing == Thing::Folder {
            // The user has to know what would be deleted.
            let mut found = Found::default();
            scan(self, &old.path, &mut found)?;
            old.inside = Some((found.files, found.bytes));
        }
        Ok(Question::OtherThing { source, target: old.complete(), free, many })
    }

    /// Gives what is there another name. Returns `false` if the user has given up.
    fn rename_old(&mut self, old: &Path, name: &str, seen: &Stamp) -> Result<bool, Cancelled> {
        busy::wait(self, old)?;
        // Something else is there now, so it is asked again.
        if !fsutil::still(old, Some(seen)) {
            return Ok(true);
        }
        let new = named(old, name);
        let done = self.attempt_io(old, || rename::rename_new(old, &new))?.is_some();
        if done {
            self.remember(Item::new(Did::Renamed, old, &new));
        }
        Ok(done)
    }

    /// Asks for another name if this one is too long for the place. `None` means
    /// skipped.
    fn short_name(&mut self, path: PathBuf) -> Result<Option<PathBuf>, Cancelled> {
        let mut path = path;
        while let Some(limit) = fsutil::too_long(&path) {
            let name = path.file_name().map(fs::show_name).unwrap_or_default();
            let q = Question::LongName { path: path.clone(), limit, free: fsutil::shortened(&name, &path, limit) };
            match self.ask_unless(q, |r| r.skip_long)? {
                Some(Answer::Rename(name)) => {
                    if is_name(&name) {
                        path = named(&path, &name);
                    }
                }
                _ => {
                    self.fail(&path, &io::Error::new(io::ErrorKind::InvalidFilename, tr("The name is too long")));
                    return Ok(None);
                }
            }
        }
        Ok(Some(path))
    }
}

fn is_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\'])
}

/// Two paths that lead to one file: there is nothing to copy, and why.
fn one_file(source: &FileInfo, target: &Path) -> Option<&'static str> {
    if source.packed || source.path == target {
        return None;
    }
    let (count, id) = fsutil::names(&source.path)?;
    if fsutil::identity(target) != Some(id) {
        return None;
    }
    Some(if count > 1 {
        "Both names belong to one file (hard links), there is nothing to copy"
    } else {
        "The source and the target are the same file"
    })
}

/// Whether two files have the same contents.
fn compare(ctx: &mut Ctx, a: &Path, b: &Path, mut read: impl FnMut(&mut Ctx, u64)) -> Result<Verdict, PumpError> {
    let open = |p: &Path| File::open(p).map(|f| io::BufReader::with_capacity(256 * 1024, f)).map_err(PumpError::Io);
    let (mut a, mut b) = (open(a)?, open(b)?);
    let mut done = 0;
    loop {
        ctx.check().map_err(|_| PumpError::Cancelled)?;
        let (x, y) = (a.fill_buf().map_err(PumpError::Io)?, b.fill_buf().map_err(PumpError::Io)?);
        let n = x.len().min(y.len());
        if let Some(i) = x.iter().zip(y).position(|(x, y)| x != y) {
            return Ok(Verdict::Differ(done + i as u64 + 1));
        }
        if n == 0 {
            return Ok(if x.len() == y.len() { Verdict::Same } else { Verdict::Differ(done + 1) });
        }
        a.consume(n);
        b.consume(n);
        done += n as u64;
        read(ctx, n as u64);
    }
}

/// What has become of a finished file that needs its name.
enum Settled {
    /// It is there.
    At(PathBuf),
    /// The user has left it out, or it was added to another file.
    Out,
    /// The connection was lost, so it has to be copied once more to this place. Nobody knows
    /// whether it has got the name.
    Again(PathBuf, Option<Stamp>),
}

/// One attempt to give the name.
enum Naming {
    Done(Option<(PathBuf, io::Error)>),
    /// Something else is there now.
    Ask,
    Again,
}

fn incomplete() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, tr("The server has only a part of the file"))
}

impl Ctx {
    /// Lets the finished file `new` take its place, if that is still as the user has
    /// seen it; otherwise asks again. `None` means that the user has skipped it. In
    /// any case nothing is left of `new`. `size` is what it has to have.
    pub fn settle(
        &mut self,
        source: &FileInfo,
        new: &Path,
        to: &Path,
        seen: Option<Stamp>,
        size: u64,
    ) -> Result<Option<PathBuf>, Cancelled> {
        let res = self.settle_file(source, new, to, seen, size, false);
        if !matches!(res, Ok(Settled::At(_))) {
            self.discard(new);
        }
        Ok(match res? {
            Settled::At(p) => Some(p),
            _ => None,
        })
    }

    /// `again`: the file can be copied once more. After a lost connection this is better than
    /// to give the name to something that the server may not have got.
    fn settle_file(
        &mut self,
        source: &FileInfo,
        new: &Path,
        to: &Path,
        mut seen: Option<Stamp>,
        size: u64,
        again: bool,
    ) -> Result<Settled, Cancelled> {
        let mut to = to.to_path_buf();
        let mut _taken = None;
        loop {
            self.check()?;
            let (mut tried, mut lost) = (false, false);
            let done = self.attempt_io(&to, || {
                if std::mem::replace(&mut tried, true) {
                    match fs::symlink_metadata(new) {
                        _ if again && lost => return Ok(Naming::Again),
                        Ok(m) if m.len() == size => {}
                        Ok(_) if again => return Ok(Naming::Again),
                        Ok(_) => return Err(incomplete()),
                        // It has got the name, only the answer did not come.
                        Err(e) if lost && e.kind() == io::ErrorKind::NotFound && fs::symlink_metadata(&to).is_ok_and(|m| m.is_file() && m.len() == size) => {
                            return Ok(Naming::Done(None));
                        }
                        Err(e) => return Err(e),
                    }
                }
                let res = give_name(new, &to, seen.as_ref());
                lost = res.as_ref().is_err_and(fs::is_lost);
                res
            })?;
            match done {
                None => return Ok(Settled::Out),
                Some(Naming::Again) => return Ok(Settled::Again(to, seen)),
                Some(Naming::Done(rest)) => {
                    if let Some((rest, e)) = &rest {
                        self.fail(rest, e);
                    }
                    return Ok(Settled::At(to));
                }
                Some(Naming::Ask) => {}
            }
            let path = match self.resolve_exists(source, to.clone())? {
                ExistsChoice::Write(p, s) => {
                    seen = s;
                    p
                }
                ExistsChoice::Append(p) => {
                    let mut dirty = None;
                    let done = self.attempt(&source.path, |ctx| append_file(ctx, new, &p, &mut dirty));
                    self.tell_dirty(&p, dirty);
                    done?;
                    return Ok(Settled::Out);
                }
                ExistsChoice::Skip => return Ok(Settled::Out),
            };
            if path != to {
                _taken = None;
                // With other letters it is the name that is held already.
                if fs::show(&path).to_lowercase() != fs::show(&to).to_lowercase() {
                    _taken = Some(busy::take(self, &path)?.0);
                }
                to = path;
            }
        }
    }

    /// Something was added to a file and could not be taken back.
    pub fn tell_dirty(&mut self, file: &Path, dirty: Option<u64>) {
        if dirty.is_some() {
            self.note(format!("{}: {}", tr("A part of the added data may have stayed at the end of the file"), fs::show(&file)));
        }
    }
}

/// Only if there is still what the user has seen.
fn give_name(new: &Path, to: &Path, seen: Option<&Stamp>) -> io::Result<Naming> {
    let there = match fs::symlink_metadata(to) {
        Ok(m) => Some(Stamp::new(&m).of_file(to)),
        // It may be there, but nobody can look.
        Err(e) if fs::is_lost(&e) => return Err(e),
        Err(_) => None,
    };
    match (&there, seen) {
        (None, _) if fs::is_computer(to) => {
            fs::rename(new, to)?;
            archive::written(to);
            Ok(Naming::Done(None))
        }
        (Some(now), Some(s)) if !s.holds(now) => Ok(Naming::Ask),
        (Some(_), None) => Ok(Naming::Ask),
        // Only the answer to a question lets a folder go.
        (_, Some(s)) if s.is_dir() => fsutil::replace_folder(new, to).map(Naming::Done),
        _ => fsutil::replace(new, to).map(|()| Naming::Done(None)),
    }
}

/// Like [`crate::entry::split_ext`], but "tar.gz" is one extension.
fn split_all(name: &str) -> (&str, &str) {
    let (stem, ext) = crate::entry::split_ext(name);
    let packed = ["gz", "bz2", "xz", "zst", "lz", "lz4", "lzma", "z", "br"];
    if packed.iter().any(|p| ext.eq_ignore_ascii_case(p)) {
        let (first, inner) = crate::entry::split_ext(stem);
        if inner.eq_ignore_ascii_case("tar") {
            return (first, &name[first.len() + 1..]);
        }
    }
    (stem, ext)
}

/// Another name in the same place.
fn named(path: &Path, name: &str) -> PathBuf {
    fs::renamed(path, fs::child(fs::parent(path).unwrap_or(Path::new("")), name))
}

/// "name.txt" -> "name (2).txt", the first one that is free.
pub fn free_name(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = split_all(&name);
    (2..)
        .map(|i| {
            let new = path.with_file_name(if ext.is_empty() {
                format!("{stem} ({i})")
            } else {
                format!("{stem} ({i}).{ext}")
            });
            fs::renamed(path, new)
        })
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("infinite range")
}

/// The text of the system, without Rust's "(os error 5)" tail.
fn told(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// The usual troubles; `None` for the rare ones.
fn usual(e: &io::Error) -> Option<&'static str> {
    use io::ErrorKind as K;
    // Rust has no names for these.
    #[cfg(windows)]
    match e.raw_os_error() {
        Some(32 | 33) => return Some("The file is used by another program"),
        Some(21) => return Some("The device is not ready"),
        Some(23 | 1117) => return Some("The disk has a damaged place, or the device fails"),
        Some(53 | 67) => return Some("The network folder cannot be found"),
        Some(86 | 1326) => return Some("The user name or the password is wrong"),
        Some(225) => return Some("The antivirus does not let this file be opened"),
        Some(1314) => return Some("There is no right to do this"),
        _ => {}
    }
    Some(match e.kind() {
        K::NotFound => "There is no such file or folder",
        K::PermissionDenied => "Access is denied",
        K::AlreadyExists => "A file or folder with this name already exists",
        K::StorageFull => "There is not enough space on the disk",
        K::QuotaExceeded => "The limit of disk space is used up",
        K::ReadOnlyFilesystem => "The disk is protected from writing",
        K::ResourceBusy | K::ExecutableFileBusy => "The file is used by another program",
        K::DirectoryNotEmpty => "The folder is not empty",
        K::NotADirectory => "This is not a folder",
        K::IsADirectory => "This is a folder",
        K::FileTooLarge => "The file is too large",
        K::InvalidFilename => "Such a name is not possible here",
        K::CrossesDevices => "The files are on different disks",
        K::TimedOut => "There is no answer for too long",
        K::ConnectionRefused | K::HostUnreachable | K::NetworkUnreachable | K::NetworkDown => {
            "The computer cannot be reached"
        }
        K::ConnectionReset | K::ConnectionAborted | K::NotConnected | K::BrokenPipe => "The connection is lost",
        K::UnexpectedEof => "The file ends too early, it is damaged",
        K::Unsupported => "This is not supported here",
        K::OutOfMemory => "There is not enough memory",
        _ => return None,
    })
}

/// The same for a server; [`describe_fully`] adds its own words.
fn refused(kind: io::ErrorKind) -> &'static str {
    use io::ErrorKind as K;
    match kind {
        K::ReadOnlyFilesystem => "The server allows only reading",
        K::StorageFull => "There is not enough space on the disk",
        K::QuotaExceeded => "The limit of disk space is used up",
        K::PermissionDenied => "Access is denied",
        K::InvalidFilename => "Such a name is not possible here",
        K::UnexpectedEof => "The server has only a part of the file",
        _ => "The server has refused this",
    }
}

/// One line in the language of the program. The code lets the user look for more.
pub fn describe(e: &io::Error) -> String {
    if let Some(p) = commander_ssh::problem(e) {
        return fs::explain(p);
    }
    // A text of our own is more exact than the kind.
    let text = match commander_ssh::said(e) {
        Some(_) => Some(refused(e.kind())),
        None if e.get_ref().is_some() => None,
        None => usual(e),
    };
    let text = text.map_or_else(|| told(e), tr);
    match e.raw_os_error() {
        Some(code) => format!("{} ({} {code})", text.trim_end_matches(['.', ' ']), tr("code")),
        None => text,
    }
}

/// The same for a window: with what the system says about it.
pub fn describe_fully(path: &Path, e: &io::Error) -> String {
    let mut text = describe(e);
    let gone = e.kind() == io::ErrorKind::NotFound;
    if let Some(target) = gone.then(|| fs::read_link(path).ok()).flatten() {
        text = format!("{}\n→ {}\n\n{text}", tr("The link leads to something that does not exist"), fs::show(&target));
    }
    let system = told(e);
    if e.raw_os_error().is_some() && !text.contains(system.trim_end_matches('.')) {
        text = format!("{text}\n{}: {system}", tr("Message of the system"));
    }
    if let Some(s) = commander_ssh::said(e).filter(|s| !s.is_empty()) {
        text = format!("{text}\n{}: {s}", tr("Answer of the server"));
    }
    if let Some(d) = archive::details(e) {
        text = format!("{text}\n\n{}: {d}", tr("Details"));
    }
    text
}

/// Where the user wants the files to go: an existing directory, or a new name
/// or mask in the last part of the path.
pub fn parse_target(base: &Path, text: &str, sources: usize) -> (PathBuf, Option<String>) {
    let path = crate::vfs::resolve_input(base, text);
    if text.trim_end().ends_with(['/', '\\']) || fs::is_dir(&path) {
        return (path, None);
    }
    let name = path.file_name().map(fs::show_name);
    match (name, fs::parent(&path)) {
        (Some(n), Some(dir)) if n.contains(['*', '?']) => {
            let keep = matches!(n.as_str(), "*" | "*.*");
            (dir.to_path_buf(), (!keep).then_some(n))
        }
        (Some(n), Some(dir)) if sources == 1 => (dir.to_path_buf(), Some(n)),
        _ => (path, None),
    }
}

fn run(ctx: &mut Ctx, job: Job) -> Result<(), Cancelled> {
    match job {
        Job::Copy { sources, dest, rename, exists, moving, options } => {
            ctx.set_exists(exists);
            let _ = ctx.shared.options.set(options);
            copy_all(ctx, sources, &dest, rename.as_deref(), moving)
        }
        Job::Place { pairs, exists, moving, options } => {
            ctx.set_exists(exists);
            // The masks have been used already.
            let _ = ctx.shared.options.set(CopyOptions { only: String::new(), except: String::new(), ..options });
            place_all(ctx, pairs, moving)
        }
        Job::Undo(undo) => take_back(ctx, undo),
        Job::Delete { paths, mode } => {
            let res = delete_all(ctx, &paths, mode);
            for p in paths.iter().filter(|p| !fs::is_remote(p) && fs::symlink_metadata(p).is_err()) {
                ctx.remember(Item::new(Did::Deleted, p, Path::new("")));
            }
            let [wiped, names, skipped] = [0, 1, 2].map(|i| ctx.shared.wiped[i].load(Ordering::Relaxed));
            if names + skipped > 0 {
                let what = [("Wiped", wiped), ("Only the name deleted", names), ("Skipped", skipped)];
                ctx.note(what.map(|(s, n)| format!("{}: {n}", tr(s))).join(", "));
            }
            res
        }
        Job::Extract { file, base, picks, dest, exists, moving } => {
            ctx.set_exists(exists);
            archive::extract(ctx, &file, &base, &picks, &dest, moving)
        }
        Job::Pack { sources, target, prefix, options, moving } => {
            archive::pack(ctx, &sources, &target, &prefix, &options, moving)?;
            // Never delete the originals unless every file got in.
            if moving {
                let complete = ctx.state().errors.is_empty() && !ctx.state().partial;
                if !complete {
                    ctx.note(tr("The originals stay: not all of them are in the archive"));
                    return Ok(());
                }
                delete_all(ctx, &sources, DeleteMode::Permanent)?;
            }
            Ok(())
        }
        Job::PackEach { pairs, options, moving } => {
            let done = archive::pack_each(ctx, &pairs, &options, moving)?;
            if moving {
                if done.len() < pairs.len() {
                    ctx.note(tr("The originals stay: not all of them are in the archive"));
                }
                delete_all(ctx, &done, DeleteMode::Permanent)?;
            }
            Ok(())
        }
        Job::DeleteInArchive { file, picks } => archive::delete(ctx, &file, &picks),
        Job::ChangeArchive { file, change } => archive::change(ctx, &file, &change),
        Job::TestArchives(files) => {
            for f in &files {
                archive::test(ctx, f)?;
            }
            if ctx.state().errors.is_empty() {
                ctx.report(tr("No errors found"));
            }
            Ok(())
        }
        Job::DirSizes(paths) => {
            for p in paths {
                let mut found = Found::default();
                scan(ctx, &p, &mut found)?;
                let mut state = ctx.state();
                state.files_done += found.files;
                state.sizes.push((p, found.bytes));
            }
            Ok(())
        }
        Job::Checksum { sources, algo, output } => checksum::create(ctx, &sources, algo, &output),
        Job::VerifyChecksum(file) => checksum::verify(ctx, &file),
        Job::Split { file, dest, part } => split(ctx, &file, &dest, part),
        Job::Combine { first, target } => combine(ctx, &first, &target),
        Job::Sync { steps, trash } => sync(ctx, steps, trash),
        Job::Attributes { paths, change } => {
            for p in paths {
                change_attrs(ctx, &p, &change)?;
            }
            Ok(())
        }
        Job::Rename(pairs) => rename_all(ctx, pairs),
    }
}

fn is_real_dir(meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink()
}

#[derive(Default)]
struct Found {
    files: u64,
    bytes: u64,
    links: Vec<PathBuf>,
}

fn scan(ctx: &mut Ctx, path: &Path, found: &mut Found) -> Result<(), Cancelled> {
    ctx.check()?;
    let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
    if is_real_dir(&meta) {
        if let Ok(items) = fs::read_dir(path) {
            for i in items.flatten() {
                scan(ctx, &i.path(), found)?;
            }
        }
    } else {
        if meta.file_type().is_symlink() {
            found.links.push(path.to_path_buf());
        }
        found.files += 1;
        found.bytes += meta.len();
        let mut s = ctx.state();
        s.source = fs::show(&path);
    }
    Ok(())
}

// ------------------------------------------------------------ Several threads

/// One file for one of the threads.
struct Step {
    src: PathBuf,
    size: u64,
    what: What,
    /// The folder that waits for it.
    folder: Option<Arc<Folder>>,
}

enum What {
    Copy { to: PathBuf, seen: Option<Stamp>, append: bool, moving: bool, meta: fs::Metadata, _taken: busy::Taken },
    Delete { wipe: bool },
}

impl Step {
    fn run(self, ctx: &mut Ctx) -> Result<(), Cancelled> {
        ctx.check()?;
        let ok = match &self.what {
            What::Copy { to, append: true, moving, meta, .. } => append_copy(ctx, &self.src, to, *moving, meta)?,
            What::Copy { to, seen, moving, meta, .. } => copy_file(ctx, &self.src, to, seen.clone(), *moving, meta)?,
            What::Delete { wipe } => delete_file(ctx, &self.src, self.size, *wipe)?,
        };
        let folder = self.folder.clone();
        // Another file may want the name now.
        drop(self);
        Folder::done(ctx, folder, ok)
    }
}

/// A folder is finished after all that is in it, by the thread that comes last.
struct Folder {
    up: Option<Arc<Folder>>,
    /// The entries that are not done yet, and one for the thread that lists them.
    left: AtomicUsize,
    complete: AtomicBool,
    /// Gets and returns whether everything has gone well.
    end: Box<dyn Fn(&mut Ctx, bool) -> Result<bool, Cancelled> + Send + Sync>,
}

impl Folder {
    fn new(
        up: Option<Arc<Folder>>,
        end: impl Fn(&mut Ctx, bool) -> Result<bool, Cancelled> + Send + Sync + 'static,
    ) -> Arc<Folder> {
        Arc::new(Folder { up, left: AtomicUsize::new(1), complete: AtomicBool::new(true), end: Box::new(end) })
    }

    /// For one more entry.
    fn wait_for_one(self: &Arc<Self>) -> Option<Arc<Folder>> {
        self.left.fetch_add(1, Ordering::Relaxed);
        Some(self.clone())
    }

    fn done(ctx: &mut Ctx, folder: Option<Arc<Folder>>, ok: bool) -> Result<(), Cancelled> {
        let (mut next, mut ok) = (folder, ok);
        while let Some(f) = next {
            if !ok {
                f.complete.store(false, Ordering::Relaxed);
            }
            if f.left.fetch_sub(1, Ordering::AcqRel) != 1 {
                return Ok(());
            }
            ok = (f.end)(ctx, f.complete.load(Ordering::Relaxed))?;
            next = f.up.clone();
        }
        Ok(())
    }
}

/// Takes the files that have been found and does them now or in other threads.
struct Crew<'a> {
    give: &'a dyn Fn(&mut Ctx, Step) -> Result<(), Cancelled>,
    /// Turns off when the places are on different drives.
    renames: Cell<bool>,
}

/// `walk` finds the files, asks about them in their order and gives them to the
/// crew. Everything is done when this returns.
fn with_crew(
    ctx: &mut Ctx,
    count: usize,
    walk: impl FnOnce(&mut Ctx, &Crew) -> Result<(), Cancelled>,
) -> Result<(), Cancelled> {
    if count <= 1 {
        return walk(ctx, &Crew { give: &|ctx, step| step.run(ctx), renames: Cell::new(true) });
    }
    let (steps, list): (SyncSender<Step>, Receiver<Step>) = sync_channel(count * 2);
    let list = Mutex::new(list);
    let stopped = AtomicBool::new(false);
    let broken = Mutex::new(None);
    // Small files go together, a large one goes alone.
    let turn = RwLock::new(());
    let work = |ctx: &mut Ctx| loop {
        let step = lock(&list).recv();
        let Ok(step) = step else { return };
        let large = step.size > threads::LARGE;
        let _alone = large.then(|| turn.write().unwrap_or_else(|e| e.into_inner()));
        let _together = (!large).then(|| turn.read().unwrap_or_else(|e| e.into_inner()));
        // A thread that is gone would let the others wait for it.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step.run(ctx)));
        let ok = matches!(res, Ok(Ok(())));
        if let Err(e) = res {
            *lock(&broken) = Some(e);
        }
        if !ok {
            stopped.store(true, Ordering::Relaxed);
            // The answer to a question stops the others, too.
            ctx.shared.cancel.store(true, Ordering::SeqCst);
            drop(lock(&ctx.shared.answer));
            ctx.shared.wake.notify_all();
        }
    };
    let walked = std::thread::scope(|s| {
        for _ in 0..count {
            let mut own = Ctx::new(ctx.shared.clone());
            let work = &work;
            s.spawn(move || work(&mut own));
        }
        let give = |ctx: &mut Ctx, step: Step| {
            ctx.check()?;
            steps.send(step).map_err(|_| Cancelled)
        };
        let res = walk(ctx, &Crew { give: &give, renames: Cell::new(true) });
        if res.is_err() {
            ctx.shared.cancel.store(true, Ordering::SeqCst);
        }
        drop(steps);
        res
    });
    if let Some(e) = lock(&broken).take() {
        std::panic::resume_unwind(e);
    }
    if stopped.load(Ordering::Relaxed) { Err(Cancelled) } else { walked }
}

fn threads_for<'a>(places: impl Iterator<Item = &'a Path>) -> usize {
    places.map(threads::at).min().unwrap_or(1)
}

fn copy_all(
    ctx: &mut Ctx,
    sources: Vec<PathBuf>,
    dest: &Path,
    rename: Option<&str>,
    moving: bool,
) -> Result<(), Cancelled> {
    if ctx.attempt_io(dest, || fs::create_dir_all(dest))?.is_none() {
        return Ok(());
    }
    let mut todo = Vec::new();
    for src in sources {
        // A share of the network has no name for Windows.
        let label = OsString::from(fs::label(&src));
        let name = src.file_name().unwrap_or(&label);
        let to = match rename {
            Some(mask) => {
                fs::renamed(&src, fs::child(dest, &crate::mask::apply_rename_mask(&fs::show_name(name), mask)))
            }
            None => dest.join(fs::fitting_name(name, dest)),
        };
        if let Some(e) = refuse(&src, &to, moving) {
            ctx.fail(&src, &e);
            continue;
        }
        todo.push((src, to));
    }
    copy_pairs(ctx, todo, dest, moving)
}

/// Things that go to different folders, which are made if they are missing.
fn place_all(ctx: &mut Ctx, pairs: Vec<(PathBuf, PathBuf)>, moving: bool) -> Result<(), Cancelled> {
    let mut todo = Vec::new();
    for (src, to) in pairs {
        let dir = fs::parent(&to).unwrap_or(Path::new("")).to_path_buf();
        if ctx.attempt_io(&dir, || fs::create_dir_all(&dir))?.is_none() {
            continue;
        }
        match refuse(&src, &to, moving) {
            Some(e) => ctx.fail(&src, &e),
            None => todo.push((src, to)),
        }
    }
    let Some(dest) = todo.first().and_then(|t| fs::parent(&t.1)).map(Path::to_path_buf) else { return Ok(()) };
    copy_pairs(ctx, todo, &dest, moving)
}

/// Everything is looked at once more: a file that has appeared at an old place is
/// asked about, a copy that has changed stays, also if this was a moment ago.
fn take_back(ctx: &mut Ctx, undo: journal::Undo) -> Result<(), Cancelled> {
    if !undo.renames.is_empty() {
        rename_all(ctx, undo.renames.clone())?;
    }
    if undo.needs_folders() {
        // They were deleted last.
        for (_, old) in undo.folders.iter().rev() {
            ctx.attempt_io(old, || fs::create_dir_all(old))?;
        }
    }
    if !undo.moves.is_empty() {
        place_all(ctx, undo.moves.clone(), true)?;
    }
    let taken = take_copies(ctx, &undo)?;
    // The last made ones come first. What is not empty stays.
    for (dir, old) in &undo.folders {
        let empty = fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none());
        if empty && fsutil::has_more(dir, old).unwrap_or(false) {
            ctx.omit(journal::CHANGED, dir);
        } else if empty {
            if let Some(m) = fs::symlink_metadata(dir).ok().filter(|_| undo.needs_folders()) {
                let _ = fsutil::copy_attributes(dir, old, &m);
            }
            ctx.attempt_io(dir, || fsutil::remove_dir(dir))?;
        }
    }
    for (now, old) in &undo.aside {
        if ctx.attempt_io(now, || rename::rename_new(now, old))?.is_some() {
            ctx.remember(Item::new(Did::Renamed, now, old));
        }
    }
    // If all copies have stayed, it is not undone.
    if ctx.state().errors.is_empty() && (taken > 0 || undo.copies.is_empty()) {
        undo.finished();
    }
    Ok(())
}

/// Deletes the copies that nobody has changed. Returns their number.
fn take_copies(ctx: &mut Ctx, undo: &journal::Undo) -> Result<usize, Cancelled> {
    if undo.copies.is_empty() {
        return Ok(0);
    }
    ctx.set_totals(undo.copies.len() as u64, undo.copies.iter().map(|c| c.read).sum());
    // A folder with nothing but copies goes to the recycle bin as a whole.
    let ours: HashSet<&Path> = undo.copies.iter().map(|c| &*c.path).chain(undo.folders.iter().map(|f| &*f.0)).collect();
    let mut whole: Vec<&Path> = Vec::new();
    // Something has been added to these themselves.
    let more: Vec<&Path> = undo.folders.iter().filter(|(dir, old)| fsutil::has_more(dir, old).unwrap_or(false)).map(|f| &*f.0).collect();
    for (dir, _) in undo.folders.iter().rev().filter(|f| undo.trash && has_trash(&f.0)) {
        if !whole.iter().any(|w| dir.starts_with(w)) && !more.iter().any(|m| m.starts_with(dir)) && only_these(dir, &ours) {
            whole.push(dir);
        }
    }
    let mut taken = 0;
    for dir in &whole {
        let inside: Vec<&journal::Copy> = undo.copies.iter().filter(|c| c.path.starts_with(dir)).collect();
        let mut seen = Vec::new();
        for c in &inside {
            seen.extend(still_ours(ctx, c)?.map(|s| (*c, s)));
        }
        // The first ones were looked at some time ago.
        let as_seen = |c: &journal::Copy, s: &Stamp| Stamp::exact(&c.path).as_ref() == Some(s);
        let untouched = || seen.iter().all(|(c, s)| as_seen(c, s)) && only_these(dir, &ours);
        if seen.len() == inside.len() && untouched() {
            if ctx.attempt_io(dir, || to_trash(dir))?.is_some() {
                ctx.remember(Item::new(Did::Deleted, dir, Path::new("")));
                taken += seen.len();
            }
            seen.iter().for_each(|_| ctx.finish_file());
            continue;
        }
        for (c, s) in &seen {
            taken += take_copy(ctx, c, s, true)? as usize;
        }
    }
    for c in undo.copies.iter().filter(|c| !whole.iter().any(|w| c.path.starts_with(w))) {
        if let Some(s) = still_ours(ctx, c)? {
            taken += take_copy(ctx, c, &s, undo.trash && has_trash(&c.path))? as usize;
        }
    }
    Ok(taken)
}

/// How a copy looks if it is still as it was made. Otherwise it stays, and the user
/// is told why.
fn still_ours(ctx: &mut Ctx, copy: &journal::Copy) -> Result<Option<Stamp>, Cancelled> {
    ctx.check()?;
    ctx.start_file(&copy.path, Path::new(""), copy.read);
    let seen = Stamp::exact(&copy.path);
    let why = match copy.look() {
        Look::Same => None,
        Look::Left(why) => Some(why),
        // Only the contents can tell.
        Look::Unsure(size) => {
            if copy.read == 0 {
                ctx.add_totals(0, size);
            }
            match compare(ctx, &copy.from, &copy.path, |ctx, n| ctx.add_bytes(n)) {
                Ok(Verdict::Same) if !copy.has_more() => None,
                Err(PumpError::Cancelled) => return Err(Cancelled),
                _ => Some(copy.why_not()),
            }
        }
    };
    if let Some(why) = why {
        ctx.omit(why, &copy.path);
        ctx.skip_file(0);
        return Ok(None);
    }
    Ok(seen)
}

/// Looks at the copy at the last moment, and once more after every error.
fn take_copy(ctx: &mut Ctx, copy: &journal::Copy, seen: &Stamp, trash: bool) -> Result<bool, Cancelled> {
    let path = &copy.path;
    let left = ctx.attempt_io(path, || match Stamp::exact(path) {
        Some(now) if now != *seen => Ok(Some(journal::CHANGED)),
        None if fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) => Ok(Some(journal::GONE)),
        _ if trash => to_trash(path).map(|()| None),
        _ => fsutil::remove_file(path).map(|()| None),
    })?;
    match left {
        Some(None) => ctx.remember(Item::new(Did::Deleted, path, Path::new(""))),
        Some(Some(why)) => ctx.omit(why, path),
        None => {}
    }
    ctx.finish_file();
    Ok(left == Some(None))
}

/// Whether there is nothing else in the folder.
fn only_these(dir: &Path, all: &HashSet<&Path>) -> bool {
    all.contains(dir)
        && list(dir).is_ok_and(|items| {
            items.iter().all(|i| match fs::symlink_metadata(i) {
                Ok(m) if is_real_dir(&m) => only_these(i, all),
                _ => all.contains(&**i),
            })
        })
}

/// Each source comes with its new place. `dest` is the folder that is written to.
fn copy_pairs(ctx: &mut Ctx, todo: Vec<(PathBuf, PathBuf)>, dest: &Path, moving: bool) -> Result<(), Cancelled> {
    if todo.is_empty() {
        return Ok(());
    }
    ctx.shared.several.store(todo.len() > 1, Ordering::Relaxed);
    if let [(src, _)] = &todo[..] {
        let one = fs::symlink_metadata(src).is_ok_and(|m| !is_real_dir(&m));
        ctx.shared.many.store(!one, Ordering::Relaxed);
    }
    // On the same volume a move is a rename, and the files need not be counted.
    let mut filter = ctx.shared.options.get().and_then(Filter::new);
    let whole = filter.is_none();
    let at_once: Vec<bool> = todo
        .iter()
        .map(|(src, to)| moving && whole && (fs::symlink_metadata(to).is_err() || fsutil::same_file(src, to)))
        .collect();
    let mut found = Found::default();
    ctx.phase(Phase::Scanning);
    for ((src, _), at_once) in todo.iter().zip(&at_once) {
        if let Some(f) = &mut filter {
            let mut count = Count::default();
            f.walk(src, &mut count, &mut |path, meta| {
                ctx.check()?;
                ctx.state().source = fs::show(path);
                if meta.file_type().is_symlink() {
                    found.links.push(path.to_path_buf());
                }
                Ok(())
            })?;
            found.files += count.files;
            found.bytes += count.bytes;
        } else if *at_once {
            find_links(ctx, src, &mut found.links)?;
        } else {
            scan(ctx, src, &mut found)?;
        }
    }
    if let Some(f) = filter {
        let _ = ctx.shared.filter.set(f);
    }
    let plan = Plan::new(std::mem::take(&mut found.links), todo.clone());
    // The questions that are known already come before the first change.
    for (src, to) in &todo {
        foresee(ctx, src, to, true)?;
    }
    let keep = ask_links(ctx, &plan, dest, moving, at_once.contains(&false))?;
    let _ = ctx.shared.links.set(plan);
    let old: Vec<PathBuf> = todo.iter().map(|t| t.0.clone()).collect();
    let res = copy_found(ctx, todo.into_iter().zip(at_once).collect(), found, dest, moving);
    mend_links(ctx, moving, keep, res.is_err());
    put_back(ctx);
    if moving && res.is_err() {
        tell_moved(ctx, &old);
    }
    res
}

/// Each source comes with its new place, and whether nothing is there yet.
fn copy_found(
    ctx: &mut Ctx,
    all: Vec<((PathBuf, PathBuf), bool)>,
    mut found: Found,
    dest: &Path,
    moving: bool,
) -> Result<(), Cancelled> {
    let mut todo = Vec::new();
    for ((src, to), at_once) in all {
        ctx.check()?;
        if at_once {
            // Two of them may get the same name.
            if fs::symlink_metadata(&to).is_err() || fsutil::same_file(&src, &to) {
                ctx.start_file(&src, &to, 0);
                if fs::rename(&src, &to).is_ok() {
                    ctx.finish_file();
                    ctx.moved(&to);
                    ctx.remember(Item::new(ctx.moves(), &src, &to));
                    if let Some(plan) = ctx.shared.links.get() {
                        plan.place_all(&src, &to);
                    }
                    continue;
                }
            }
            ctx.phase(Phase::Scanning);
            scan(ctx, &src, &mut found)?;
        }
        todo.push((src, to));
    }
    if todo.is_empty() {
        return Ok(());
    }
    let bytes = found.bytes;
    ctx.set_totals(found.files, ctx.work(bytes));
    // A move on one drive needs no space.
    let stays = moving && fsutil::folder_id(dest).is_some_and(|d| {
        todo.iter().all(|(src, _)| fs::parent(src).and_then(fsutil::folder_id).is_some_and(|s| s.0 == d.0))
    });
    while let Some(free) = fsutil::free_space(dest).filter(|f| !stays && *f < bytes) {
        if ctx.ask(Question::NoSpace { need: bytes, free })? != Answer::Retry {
            break;
        }
    }
    let count = threads_for(todo.iter().map(|t| &*t.0).chain([dest]));
    with_crew(ctx, count, |ctx, crew| {
        todo.iter().try_for_each(|(src, to)| copy_item(ctx, crew, src, to, moving, None))
    })
}

/// Links in something that is only renamed. A server would be asked for every single
/// folder, so there it is not done.
fn find_links(ctx: &mut Ctx, top: &Path, found: &mut Vec<PathBuf>) -> Result<(), Cancelled> {
    if fs::is_remote(top) {
        return Ok(());
    }
    links::find(top, found, &mut |dir| {
        ctx.check()?;
        ctx.state().source = fs::show(dir);
        Ok(())
    })
}

/// Returns whether links in the copy shall lead to the originals. `all`: the links
/// have to be made anew, a renaming is not enough.
fn ask_links(ctx: &mut Ctx, plan: &Plan, dest: &Path, moving: bool, all: bool) -> Result<bool, Cancelled> {
    if !moving {
        let Some(sample) = plan.sample() else { return Ok(false) };
        let q = Question::InnerLinks { count: plan.count(), outside: plan.outside, sample };
        return Ok(ctx.ask(q)? == Answer::ToOriginal);
    }
    while let Err((link, target, e)) = plan.rehearse(dest, all) {
        if ctx.ask(Question::LinksLost { link, target, message: describe(&e) })? != Answer::Retry {
            break;
        }
    }
    Ok(false)
}

/// After the data the links inside get their new addresses, even if the user has
/// stopped the rest.
fn mend_links(ctx: &mut Ctx, moving: bool, keep: bool, stopped: bool) {
    let shared = ctx.shared.clone();
    let Some(plan) = shared.links.get() else { return };
    for t in plan.finish(moving, keep) {
        let arrow = |link: &Path, to: &Path| format!("{} → {}", fs::show(link), fs::show(to));
        match t {
            Trouble::Failed { link, target, error } => {
                let text = format!("{}: {}\n{}", arrow(&link, &target), tr("The link still has the old address"), describe(&error));
                ctx.state().errors.push(text);
            }
            // Told by the list of what has stayed.
            _ if stopped => {}
            Trouble::LeftBehind { link, target } => {
                ctx.note(format!("{}: {}", tr("The link leads to the old place, what is there has not been taken along"), arrow(&link, &target)));
                ctx.state().partial = true;
            }
            Trouble::Orphan { link, target } => {
                ctx.note(format!("{}: {}", tr("The link has stayed, but what it leads to has been moved"), arrow(&link, &target)));
                ctx.state().partial = true;
            }
        }
    }
}

/// How many paths a list shows.
const SHOWN: usize = 15;

/// A stopped move leaves the files in two places.
fn tell_moved(ctx: &mut Ctx, sources: &[PathBuf]) {
    let (count, moved) = std::mem::take(&mut *lock(&ctx.shared.moved));
    if count == 0 {
        return;
    }
    let mut left = Vec::new();
    for s in sources {
        first_files(s, SHOWN + 1, &mut left);
    }
    let list = |paths: &[PathBuf], more: bool| {
        let mut lines: Vec<String> = paths.iter().take(SHOWN).map(|p| fs::show(p)).collect();
        lines.extend(more.then(|| "…".into()));
        lines.join("\n")
    };
    let mut text = format!("{}: {count}\n{}", tr("Moved already"), list(&moved, count > moved.len() as u64));
    if !left.is_empty() {
        text += &format!("\n\n{}:\n{}", tr("Still in the old place"), list(&left, left.len() > SHOWN));
    }
    ctx.report(text);
}

fn first_files(path: &Path, count: usize, out: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(path) else { return };
    if !is_real_dir(&meta) {
        return out.push(path.to_path_buf());
    }
    for i in list(path).unwrap_or_default() {
        if out.len() >= count {
            return;
        }
        first_files(&i, count, out);
    }
}

fn rename_all(ctx: &mut Ctx, mut pairs: Vec<(PathBuf, PathBuf)>) -> Result<(), Cancelled> {
    for (from, to) in &mut pairs {
        *to = fs::renamed(from, std::mem::take(to));
    }
    // A taken name is a question, as if the thing was moved there.
    if let [(from, to)] = &pairs[..] {
        if fsutil::too_long(to).is_some() || fs::symlink_metadata(to).is_ok() && !fsutil::same_file(from, to) {
            if let Some(e) = refuse(from, to, true) {
                ctx.fail(from, &e);
                return Ok(());
            }
            ctx.shared.renaming.store(true, Ordering::Relaxed);
            let dest = fs::parent(to).unwrap_or(Path::new("")).to_path_buf();
            return copy_pairs(ctx, pairs, &dest, true);
        }
    }
    let mut found = Vec::new();
    for (from, _) in &pairs {
        find_links(ctx, from, &mut found)?;
    }
    let plan = Plan::new(found, pairs.clone());
    if let Some(dir) = pairs.first().and_then(|p| fs::parent(&p.1)) {
        ask_links(ctx, &plan, dir, true, false)?;
    }
    ctx.set_totals(pairs.len() as u64, 0);
    if let Err(f) = rename::all(&pairs) {
        ctx.fail(&f.path, &f.error);
        for (now, old) in &f.stuck {
            ctx.note(format!("{}: {} → {}", tr("The file could not get its old name back"), fs::show(now), fs::show(old)));
            ctx.remember(Item::new(Did::Renamed, old, now));
        }
        if f.stuck.is_empty() {
            ctx.note(tr("All files have their old names, nothing has been renamed."));
        }
        return Ok(());
    }
    for (from, to) in &pairs {
        plan.place_all(from, to);
        ctx.finish_file();
        if from != to {
            ctx.remember(Item::new(Did::Renamed, from, to));
        }
    }
    let _ = ctx.shared.links.set(plan);
    mend_links(ctx, true, false, false);
    Ok(())
}

/// Finds the folders and links that are in the way of folders and asks about them.
/// What is said then holds in [`enter`], too. `top`: one of the chosen folders, not a
/// folder in it.
fn foresee(ctx: &mut Ctx, src: &Path, to: &Path, top: bool) -> Result<(), Cancelled> {
    ctx.check()?;
    let folder = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| is_real_dir(&m));
    if !ctx.wants(src, true) || !folder(src) || !(folder(to) || fsutil::is_link(to)) {
        return Ok(());
    }
    let from = FileInfo::new(src, Thing::Folder, 0, None);
    let Some(to) = enter(ctx, &from, to, top, true)?.filter(|t| folder(t)) else { return Ok(()) };
    let Ok(items) = fs::read_dir(src) else { return Ok(()) };
    for i in items.flatten() {
        if i.metadata().is_ok_and(|m| is_real_dir(&m)) {
            foresee(ctx, &i.path(), &to.join(fs::fitting_name(&i.file_name(), &to)), false)?;
        }
    }
    Ok(())
}

/// Operations that would destroy the source.
fn refuse(src: &Path, to: &Path, moving: bool) -> Option<io::Error> {
    let bad = |m: &str| Some(io::Error::new(io::ErrorKind::InvalidInput, tr(m)));
    if moving && fs::is_fixed(src) {
        return Some(fixed());
    }
    if fsutil::same_file(src, to) {
        // Moving onto itself is allowed only to change the case of the name.
        let renames = moving && src.file_name() != to.file_name() && src.parent() == to.parent();
        return match renames {
            true => None,
            false if fsutil::hard_linked(src, to) => bad("Both names belong to one file (hard links), there is nothing to copy"),
            false => bad("The source and the target are the same file"),
        };
    }
    let real_dir = fs::symlink_metadata(src).is_ok_and(|m| is_real_dir(&m));
    if real_dir && fsutil::is_inside(to, src) {
        return bad("A directory cannot be placed inside itself");
    }
    None
}

/// The folder gets to know whether the item was copied completely.
fn copy_item(
    ctx: &mut Ctx,
    crew: &Crew,
    src: &Path,
    to: &Path,
    moving: bool,
    folder: Option<Arc<Folder>>,
) -> Result<(), Cancelled> {
    ctx.check()?;
    busy::wait(ctx, to)?;
    ctx.doing = (src.to_path_buf(), to.to_path_buf());
    let Some(meta) = ctx.attempt_io(src, || fs::symlink_metadata(src))? else {
        return Folder::done(ctx, folder, false);
    };
    // It stays where it is, and so does its folder.
    if !ctx.wants(src, is_real_dir(&meta)) {
        return Folder::done(ctx, folder, false);
    }
    if meta.file_type().is_symlink() {
        if fs::host(src) == fs::host(to) {
            return match copy_link(ctx, src, to, moving)? {
                Linked::Done(ok) => Folder::done(ctx, folder, ok),
                Linked::Contents => copy_contents(ctx, crew, src, to, folder),
            };
        }
        // It would lead nowhere on another computer.
        return match fs::metadata(src) {
            Ok(meta) if meta.is_file() => give_file(ctx, crew, src, to, moving, meta, folder),
            _ => {
                ctx.note(format!("{}: {}", tr("Symbolic link skipped"), fs::show(src)));
                ctx.skip_file(0);
                Folder::done(ctx, folder, false)
            }
        };
    }
    if meta.is_dir() {
        return copy_dir(ctx, crew, src, to, moving, meta, folder);
    }
    give_file(ctx, crew, src, to, moving, meta, folder)
}

fn copy_dir(
    ctx: &mut Ctx,
    crew: &Crew,
    src: &Path,
    to: &Path,
    moving: bool,
    meta: fs::Metadata,
    up: Option<Arc<Folder>>,
) -> Result<(), Cancelled> {
    let from = FileInfo::of(src, &meta);
    let Some(to) = &enter(ctx, &from, to, up.is_none(), false)? else { return Folder::done(ctx, up, false) };
    let made = ctx.attempt_io(to, || match fs::create_dir(to) {
        Err(_) if fs::is_dir(to) => Ok(false),
        r => r.map(|()| true),
    })?;
    let Some(created) = made else { return Folder::done(ctx, up, false) };
    ctx.placed(src, to);
    if created {
        ctx.remember(Item::new(Did::Folder, src, to));
    }
    let Some(items) = ctx.attempt_io(src, || list(src))? else {
        return Folder::done(ctx, up, false);
    };
    let (from, target) = (src.to_path_buf(), to.to_path_buf());
    let folder = Folder::new(up, move |ctx, complete| {
        if created {
            let all = CopyOptions::default();
            let options = ctx.shared.options.get().unwrap_or(&all);
            let time = fs::symlink_metadata(&target).and_then(|m| m.modified());
            if options.attributes || options.folder_times {
                let _ = fsutil::copy_attributes(&from, &target, &meta);
            }
            if options.folder_times && !options.attributes {
                let _ = fsutil::usual_folder(&target);
            }
            if let (false, true, Ok(t)) = (options.folder_times, options.attributes, time) {
                let _ = fs::set_modified(&target, t);
            }
        }
        if complete {
            // The file that had this name is no longer needed.
            let old = lock(&ctx.shared.displaced).remove(&target);
            if let Some(old) = old {
                ctx.attempt_io(&old, || fsutil::remove_file(&old))?;
            }
        }
        if moving && complete {
            return Ok(ctx.attempt_io(&from, || fsutil::remove_dir(&from))?.is_some());
        }
        Ok(complete)
    });
    for item in items {
        let target = to.join(fs::fitting_name(item.file_name().unwrap_or_default(), to));
        copy_item(ctx, crew, &item, &target, moving, folder.wait_for_one())?;
    }
    Folder::done(ctx, Some(folder), true)
}

/// Where the contents of a folder go. If something else has its name, or a link to
/// another folder, only the user can decide. `None` means skipped. If it is `early`,
/// the answers are only remembered. `top`: a folder there is asked about, too.
pub fn enter(ctx: &mut Ctx, src: &FileInfo, to: &Path, top: bool, early: bool) -> Result<Option<PathBuf>, Cancelled> {
    let Some(mut to) = ctx.short_name(to.to_path_buf())? else { return Ok(None) };
    // Extracting starts again after a wrong password: what it has made or asked about
    // is no question any more.
    let packed = src.packed && top;
    let keep = |ctx: &Ctx, to: &Path, a: Answer| {
        if packed {
            lock(&ctx.shared.decided).insert(to.to_path_buf(), (to.to_path_buf(), a));
        }
    };
    loop {
        let Ok(meta) = fs::symlink_metadata(&to) else {
            keep(ctx, &to, Answer::Merge);
            return Ok(Some(to));
        };
        let old = FileInfo::of(&to, &meta);
        // What a link leads to, if that is a folder. A folder leads to itself.
        let target = match old.thing {
            Thing::Folder => Some(to.clone()),
            Thing::Link => fsutil::real_place(&to).ok().filter(|t| fs::is_dir(t)),
            Thing::File => None,
        };
        let Some(target) = target else {
            if early {
                return Ok(None);
            }
            match make_way(ctx, src, old, &Stamp::new(&meta).of_file(&to).guard(&to))? {
                Some(new) => to = new,
                None => return Ok(None),
            }
            if fs::symlink_metadata(&to).is_err() {
                return Ok(Some(to));
            }
            continue;
        };
        let folder = old.thing == Thing::Folder;
        if folder && !top {
            return Ok(Some(to));
        }
        // What was said about another target does not count.
        let known = lock(&ctx.shared.decided).get(&to).filter(|d| d.0 == target).map(|d| d.1.clone());
        let answer = match known {
            None if folder => {
                let rule = lock(&ctx.shared.rules).merge;
                match rule {
                    Some(true) => Some(Answer::Merge),
                    Some(false) => Some(Answer::Skip),
                    None => {
                        let free = fs::show_name(free_name(&to).file_name().unwrap_or_default());
                        let many = ctx.shared.several.load(Ordering::Relaxed);
                        let q = Question::FolderExists { source: src.clone(), target: old, free, many };
                        ctx.ask_unless(q, |r| r.merge.is_some())?
                    }
                }
            }
            None => {
                let q = Question::FolderLink { source: src.path.clone(), path: to.clone(), target: target.clone() };
                ctx.ask_unless(q, |r| r.skip_linked)?
            }
            known => known,
        };
        if let Some(a) = answer.as_ref().filter(|_| early) {
            lock(&ctx.shared.decided).insert(to.clone(), (target.clone(), a.clone()));
        }
        if let Some(a) = answer.as_ref().filter(|_| folder) {
            keep(ctx, &to, a.clone());
        }
        match answer {
            Some(Answer::Merge | Answer::MergeAll) if folder => return Ok(Some(to)),
            Some(Answer::Contents) if !folder => {
                // It may lead to another place by now. From here on the files go
                // to the folder that has been shown, not through the link.
                if fsutil::real_place(&to).ok().as_ref() != Some(&target) {
                    continue;
                }
                if !src.packed && fsutil::is_inside(&target, &src.path) {
                    if early {
                        return Ok(None);
                    }
                    let e = io::Error::new(io::ErrorKind::InvalidInput, tr("A directory cannot be placed inside itself"));
                    ctx.fail(&src.path, &e);
                    return Ok(None);
                }
                return Ok(Some(target));
            }
            Some(Answer::Rename(name)) => {
                if is_name(&name) {
                    to = named(&to, &name);
                }
            }
            _ => {
                if !early {
                    let why = if folder { "Skipped, a folder has this name" } else { "Skipped, a link has this name" };
                    ctx.omit(why, &to);
                }
                return Ok(None);
            }
        }
    }
}

/// A folder comes to a place where a file is, or a link to one. Returns the place to
/// look at next, `None` means skipped.
fn make_way(ctx: &mut Ctx, src: &FileInfo, old: FileInfo, seen: &Stamp) -> Result<Option<PathBuf>, Cancelled> {
    let to = old.path.clone();
    let free = free_name(&to);
    let answer = match lock(&ctx.shared.rules).exists[2] {
        Exists::Skip => Some(Answer::Skip),
        Exists::AutoRename => return Ok(Some(free)),
        _ => None,
    };
    let answer = match answer {
        Some(a) => a,
        None => {
            let q = ctx.taken_name(src, old, None, None)?;
            ctx.ask_unless(q, |r| r.exists[2] == Exists::Skip)?.unwrap_or(Answer::Skip)
        }
    };
    match answer {
        Answer::Rename(name) if is_name(&name) => Ok(Some(named(&to, &name))),
        Answer::RenameOld(name) if is_name(&name) => Ok(ctx.rename_old(&to, &name, seen)?.then_some(to)),
        // It gets another name until the folder is complete.
        Answer::Replace => {
            let name = fs::show_name(free.file_name().unwrap_or_default());
            if !ctx.rename_old(&to, &name, seen)? {
                return Ok(None);
            }
            if fs::symlink_metadata(&to).is_err() {
                lock(&ctx.shared.displaced).insert(to.clone(), free);
            }
            Ok(Some(to))
        }
        Answer::Rename(_) | Answer::RenameOld(_) => Ok(Some(to)),
        _ => {
            ctx.omit("Skipped, something else has this name", &to);
            Ok(None)
        }
    }
}

/// The folders that have replaced files are complete.
pub fn drop_displaced(ctx: &mut Ctx) -> Result<(), Cancelled> {
    let all = std::mem::take(&mut *lock(&ctx.shared.displaced));
    for old in all.values() {
        ctx.attempt_io(old, || fsutil::remove_file(old))?;
    }
    Ok(())
}

/// The files that should have been replaced by folders, but the folders are not
/// complete.
pub fn put_back(ctx: &mut Ctx) {
    let all = std::mem::take(&mut *lock(&ctx.shared.displaced));
    for (to, old) in all {
        // An empty folder may be left.
        let _ = fs::remove_dir(&to);
        if rename::rename_new(&old, &to).is_err() {
            ctx.note(format!("{}: {} → {}", tr("The folder is not complete, so the file that was there has been kept"), fs::show(&to), fs::show(&old)));
        }
    }
}

fn list(dir: &Path) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(dir)?.map(|i| i.map(|i| i.path())).collect()
}

enum Linked {
    /// And whether it is there.
    Done(bool),
    /// The user wants the contents instead.
    Contents,
}

/// The place for something without contents. `None` if the user has skipped it.
struct Spot {
    to: PathBuf,
    /// A folder is there, and the user lets it go.
    folder: bool,
    replaced: bool,
    _taken: busy::Taken,
}

fn find_spot(ctx: &mut Ctx, source: &FileInfo, to: &Path) -> Result<Option<Spot>, Cancelled> {
    ctx.start_file(&source.path, to, 0);
    loop {
        match ctx.resolve_exists(source, to.to_path_buf())? {
            ExistsChoice::Write(p, seen) => {
                let (taken, _) = busy::take(ctx, &p)?;
                // If something else is there now, it is asked again.
                if fsutil::still(&p, seen.as_ref()) {
                    let folder = seen.as_ref().is_some_and(|s| s.is_dir());
                    return Ok(Some(Spot { to: p, folder, replaced: seen.is_some(), _taken: taken }));
                }
            }
            _ => {
                ctx.skip_file(0);
                return Ok(None);
            }
        }
    }
}

/// It is there. After a move the original goes.
fn leave_spot(ctx: &mut Ctx, src: &Path, spot: &Spot, moving: bool, stamp: (u64, u64)) -> Result<bool, Cancelled> {
    ctx.finish_file();
    ctx.placed(src, &spot.to);
    let mut item = Item::new(if moving { ctx.moves() } else { Did::Copied }, src, &spot.to);
    (item.replaced, item.stamp) = (spot.replaced, Some(stamp));
    ctx.remember(item);
    let gone = !moving || ctx.attempt_io(src, || match fs::symlink_metadata(src) {
        Ok(_) => fsutil::remove_file(src),
        Err(_) => Ok(()),
    })?.is_some();
    if moving && gone {
        ctx.moved(&spot.to);
    }
    Ok(gone)
}

/// A pipe is made once more, for the rest there is only a message.
fn copy_special(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool, meta: &fs::Metadata) -> Result<bool, Cancelled> {
    let time = meta.modified().ok();
    let Some(spot) = find_spot(ctx, &FileInfo::new(src, Thing::File, 0, time), to)? else { return Ok(false) };
    let make = |to: &Path| fsutil::copy_special(src, to, meta);
    match ctx.attempt_io(src, || put_new(src, &spot.to, moving, spot.folder, make))? {
        Some(rest) => {
            if let Some((rest, e)) = rest {
                ctx.fail(&rest, &e);
            }
            leave_spot(ctx, src, &spot, moving, journal::stamp(0, time))
        }
        None => {
            ctx.skip_file(0);
            Ok(false)
        }
    }
}

fn copy_link(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool) -> Result<Linked, Cancelled> {
    let time = fs::symlink_metadata(src).and_then(|m| m.modified()).ok();
    let Some(spot) = find_spot(ctx, &FileInfo::new(src, Thing::Link, 0, time), to)? else { return Ok(Linked::Done(false)) };
    loop {
        let e = match put_link(src, &spot.to, moving, spot.folder) {
            Ok(None) => break,
            Ok(Some((rest, e))) => break ctx.fail(&rest, &e),
            Err(e) => e,
        };
        let q = Question::Link {
            path: src.to_path_buf(),
            target: fs::read_link(src).unwrap_or_default(),
            message: describe_fully(src, &e),
        };
        match ctx.ask_unless(q, |r| r.skip_errors)? {
            Some(Answer::Retry) => continue,
            Some(Answer::Contents) => return Ok(Linked::Contents),
            _ => {}
        }
        ctx.fail(src, &e);
        ctx.skip_file(0);
        return Ok(Linked::Done(false));
    }
    leave_spot(ctx, src, &spot, moving, (0, 0)).map(Linked::Done)
}

fn put_link(src: &Path, to: &Path, moving: bool, folder: bool) -> io::Result<Option<(PathBuf, io::Error)>> {
    #[cfg(test)]
    fsutil::tests::may_link(to)?;
    put_new(src, to, moving, folder, |to| fsutil::copy_link(src, to))
}

/// What is at `to` goes only when the new one is ready.
/// `folder`: a folder is there, and the user lets it go.
fn put_new(
    src: &Path,
    to: &Path,
    moving: bool,
    folder: bool,
    make: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<Option<(PathBuf, io::Error)>> {
    if moving && !folder && fs::rename(src, to).is_ok() {
        return Ok(None);
    }
    if fs::symlink_metadata(to).is_err() {
        return make(to).map(|()| None);
    }
    let new = fsutil::aside(to);
    make(&new)?;
    let put = if folder { fsutil::replace_folder(&new, to) } else { fsutil::replace(&new, to).map(|()| None) };
    put.inspect_err(|_| {
        let _ = fsutil::remove_file(&new);
    })
}

/// Copies what a link leads to. The link stays, even if it should be moved: the
/// files behind it belong to another place.
fn copy_contents(
    ctx: &mut Ctx,
    crew: &Crew,
    link: &Path,
    to: &Path,
    up: Option<Arc<Folder>>,
) -> Result<(), Cancelled> {
    let Some(meta) = ctx.attempt_io(link, || fs::metadata(link))? else {
        return Folder::done(ctx, up, false);
    };
    let up = Folder::new(up, |_, _| Ok(false));
    if !meta.is_dir() {
        give_file(ctx, crew, link, to, false, meta, up.wait_for_one())?;
    } else if fsutil::is_inside(to, link) {
        let e = io::Error::new(io::ErrorKind::InvalidInput, tr("A directory cannot be placed inside itself"));
        ctx.fail(link, &e);
    } else {
        copy_dir(ctx, crew, link, to, false, meta, up.wait_for_one())?;
    }
    Folder::done(ctx, Some(up), false)
}

/// Finds out where the file goes and lets the crew copy it.
fn give_file(
    ctx: &mut Ctx,
    crew: &Crew,
    src: &Path,
    to: &Path,
    moving: bool,
    meta: fs::Metadata,
    folder: Option<Arc<Folder>>,
) -> Result<(), Cancelled> {
    if meta.file_type().is_other() {
        let ok = copy_special(ctx, src, to, moving, &meta)?;
        return Folder::done(ctx, folder, ok);
    }
    let size = meta.len();
    let info = FileInfo::new(src, Thing::File, size, meta.modified().ok());
    let (to, seen, append, taken) = loop {
        let choice = ctx.resolve_exists(&info, to.to_path_buf())?;
        let (path, seen, append) = match choice {
            ExistsChoice::Write(p, seen) => (p, seen, false),
            ExistsChoice::Append(p) => (p, None, true),
            ExistsChoice::Skip => {
                ctx.skip_file(ctx.work(size));
                return Folder::done(ctx, folder, false);
            }
        };
        // Another file has got the name a moment ago, maybe in another operation.
        let (taken, waited) = busy::take(ctx, &path)?;
        // A file that is only renamed takes the place now, others look once more then.
        let renames = moving && !append && crew.renames.get() && !fs::is_remote(src) && !fs::is_remote(&path);
        let same = || if renames { fsutil::still(&path, seen.as_ref()) } else { Stamp::exact(&path) == seen };
        if !waited && (append || same()) {
            break (path, seen, append, taken);
        }
    };
    if fsutil::same_file(src, &to) {
        let e = io::Error::new(
            io::ErrorKind::InvalidInput,
            tr("The source and the target are the same file"),
        );
        ctx.fail(src, &e);
        ctx.skip_file(ctx.work(size));
        return Folder::done(ctx, folder, false);
    }
    // The file system changes one name after the other; several threads would only
    // be in the way of each other. Another computer is asked by the crew.
    if moving && !append && crew.renames.get() && !fs::is_remote(src) && !fs::is_remote(&to) {
        match fs::rename(src, &to) {
            Ok(()) => {
                let work = ctx.work(size);
                ctx.start_file(src, &to, work);
                ctx.add_bytes(work);
                ctx.finish_file();
                ctx.placed(src, &to);
                ctx.remember(Item { replaced: seen.is_some(), ..Item::new(ctx.moves(), src, &to) });
                let ok = remove_moved(ctx, src, &to)?;
                return Folder::done(ctx, folder, ok);
            }
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => crew.renames.set(false),
            Err(_) => {}
        }
    }
    let what = What::Copy { _taken: taken, to, seen, append, moving, meta };
    (crew.give)(ctx, Step { src: src.to_path_buf(), size, what, folder })
}

/// Files of this size go to a phone under another name until they are complete.
const WHOLE: u64 = 256 * 1024;

/// Nothing is left of an unfinished copy.
fn swept(copy: &Path) -> bool {
    fs::remove_file(copy).is_ok() || fs::is_missing(copy)
}

/// How a copy was made.
enum Made {
    /// The file has its name already.
    InPlace,
    /// It is complete, but has another name.
    Aside(PathBuf),
}

/// The old file stays until the new one is complete.
fn copy_file(
    ctx: &mut Ctx,
    src: &Path,
    to: &Path,
    mut seen: Option<Stamp>,
    moving: bool,
    meta: &fs::Metadata,
) -> Result<bool, Cancelled> {
    let size = ctx.work(meta.len());
    ctx.start_file(src, to, size);
    ctx.doing = (src.to_path_buf(), to.to_path_buf());
    ctx.writes(to);
    let replaced = seen.is_some();
    let info = FileInfo::new(src, Thing::File, meta.len(), meta.modified().ok());
    let mut to = to.to_path_buf();
    let mut before = None;
    // Unfinished copies that could not be deleted yet.
    let mut rest: Vec<PathBuf> = Vec::new();
    // A complete one: the connection was lost when it had to get its name.
    let mut unsure: Option<PathBuf> = None;
    let settled = loop {
        let made = ctx.attempt(src, |ctx| {
            ctx.restart_file();
            if let Some(new) = unsure.as_deref() {
                if has_name(ctx, src, new, &to)? {
                    ctx.add_bytes(size);
                    return Ok(Made::InPlace);
                }
                rest.extend(unsure.take());
            }
            rest.retain(|r| !swept(r));
            // The same for a file that only had to get another name on the server.
            let gone = moving && fs::is_remote(src) && before.is_some() && fs::is_missing(src);
            if gone && Stamp::of(&to) == before {
                ctx.add_bytes(size);
                return Ok(Made::InPlace);
            }
            before = Stamp::of(src);
            if moving && fs::is_remote(src) && fsutil::still(&to, seen.as_ref()) {
                match fs::rename(src, &to) {
                    Ok(()) => {
                        ctx.add_bytes(size);
                        return Ok(Made::InPlace);
                    }
                    Err(e) if fs::is_lost(&e) => return Err(PumpError::Io(e)),
                    Err(_) => {}
                }
            }
            // A lost connection leaves a part that looks like the whole file.
            let first_aside = fs::is_computer(&to) || fs::is_remote(&to) && size >= WHOLE;
            if seen.is_none() && !first_aside {
                match fsutil::copy_new(ctx, src, &to, meta) {
                    // Something has appeared there. It will be asked about.
                    Err(PumpError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    r => return r.and_then(|()| finish_copy(ctx, src, &to, &to)).map(|()| Made::InPlace),
                }
            } else if seen.is_some() {
                fsutil::check_replace(&to).map_err(PumpError::Io)?;
            }
            let new = fsutil::aside(&to);
            let copied = fsutil::copy_new(ctx, src, &new, meta);
            let lost = matches!(&copied, Err(PumpError::Io(e)) if fs::is_lost(e));
            if copied.is_err() && fs::is_remote(&new) && (lost || !swept(&new)) {
                rest.push(new.clone());
            }
            copied?;
            // The files of Windows have no rights of their own for a server.
            if seen.is_some() && meta.mode().is_none() {
                fsutil::keep_mode(&to, &new);
            }
            finish_copy(ctx, src, &new, &to)?;
            Ok(Made::Aside(new))
        });
        let new = match made {
            Ok(None) => break Ok(None),
            Ok(Some(Made::InPlace)) => break Ok(Some(to.clone())),
            Ok(Some(Made::Aside(new))) => new,
            Err(Cancelled) => break Err(Cancelled),
        };
        let length = before.as_ref().map_or(meta.len(), Stamp::size);
        match ctx.settle_file(&info, &new, &to, seen.clone(), length, true) {
            Ok(Settled::At(p)) => break Ok(Some(p)),
            Ok(Settled::Again(p, s)) => {
                ctx.writes(&p);
                (to, seen, unsure) = (p, s, Some(new));
            }
            Ok(Settled::Out) => {
                rest.push(new);
                break Ok(None);
            }
            Err(Cancelled) => {
                rest.push(new);
                break Err(Cancelled);
            }
        }
    };
    for r in rest.into_iter().chain(unsure) {
        ctx.discard(&r);
    }
    if let Some(old) = fs::put_aside(&to) {
        ctx.note(format!("{}: {}", tr("The old file may be here until the next connection, if the program is not closed before"), fs::show(&old)));
    }
    let Some(to) = settled? else {
        ctx.restart_file();
        ctx.skip_file(size);
        return Ok(false);
    };
    ctx.finish_file();
    ctx.placed(src, &to);
    let stamp = Some(journal::stamp(meta.len(), meta.modified().ok()));
    // Only this kind of copies can be taken back.
    let wanted = ctx.shared.remember && !moving && !replaced;
    let changed = wanted.then(|| fsutil::own_change_time(&to)).flatten();
    let copied = Item { stamp, changed, replaced, ..Item::new(Did::Copied, src, &to) };
    if !moving {
        ctx.remember(copied);
        return Ok(true);
    }
    // What has been written to it since then is only there.
    if Stamp::of(src).is_some_and(|now| Some(now) != before) {
        let e = io::Error::other(tr("The file has changed while it was copied, so the original stays"));
        ctx.remember(copied);
        ctx.fail(src, &e);
        return Ok(false);
    }
    // The last look before the only other copy goes.
    if fs::is_computer(&to) && !fs::is_missing(src) {
        let there = ctx.attempt_io(&to, || fs::symlink_metadata(&to).map(|m| m.len()))?;
        if there != before.as_ref().map(Stamp::size) {
            if there.is_some() {
                ctx.fail(&to, &incomplete());
            }
            ctx.remember(copied);
            return Ok(false);
        }
    }
    let gone = remove_moved(ctx, src, &to)?;
    ctx.remember(if gone { Item { did: ctx.moves(), stamp: None, ..copied } } else { copied });
    Ok(gone)
}

/// Whether a complete copy has got its name before the connection was lost: then it is not
/// under the other one any more, and the contents are right.
fn has_name(ctx: &mut Ctx, src: &Path, new: &Path, to: &Path) -> Result<bool, PumpError> {
    let size = |p: &Path| match fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m.len()).filter(|_| m.is_file())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(PumpError::Io(e)),
    };
    if size(new)?.is_some() {
        return Ok(false);
    }
    let there = size(to)?;
    let here = fs::metadata(src).map_err(PumpError::Io)?.len();
    Ok(there == Some(here) && matches!(compare(ctx, src, to, |_, _| {})?, Verdict::Same))
}

/// What the user wants to be done with a new copy before it gets its name. A copy
/// that is not right does not stay. `name` is the one that it will have.
fn finish_copy(ctx: &mut Ctx, src: &Path, copy: &Path, name: &Path) -> Result<(), PumpError> {
    let shared = ctx.shared.clone();
    let Some(options) = shared.options.get() else { return Ok(()) };
    #[cfg(test)]
    fsutil::tests::spoil(name, copy);
    let _ = name;
    if options.verify {
        checksum::check_copy(ctx, src, copy).inspect_err(|_| {
            let _ = fsutil::remove_file(copy);
        })?;
    }
    if !options.attributes {
        let _ = fsutil::usual_attributes(copy);
    }
    Ok(())
}

fn append_copy(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool, meta: &fs::Metadata) -> Result<bool, Cancelled> {
    ctx.start_file(src, to, meta.len());
    ctx.doing = (src.to_path_buf(), to.to_path_buf());
    ctx.writes(to);
    let mut dirty = None;
    let done = ctx.attempt(src, |ctx| {
        ctx.restart_file();
        append_file(ctx, src, to, &mut dirty)
    });
    ctx.tell_dirty(to, dirty);
    if done?.is_none() {
        ctx.skip_file(ctx.work(meta.len()));
        return Ok(false);
    }
    // It is not read again.
    ctx.add_bytes(ctx.work(meta.len()) - meta.len());
    ctx.finish_file();
    ctx.remember(Item::new(Did::Appended, src, to));
    if moving { remove_moved(ctx, src, to) } else { Ok(true) }
}

/// Deletes a file. If the answer got lost, the next attempt may find nothing.
fn remove(ctx: &mut Ctx, path: &Path) -> Result<bool, Cancelled> {
    let mut lost = false;
    let done = ctx.attempt_io(path, || match fsutil::remove_file(path) {
        Err(e) if lost && e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => {
            lost = r.as_ref().is_err_and(fs::is_lost);
            r
        }
    })?;
    Ok(done.is_some())
}

fn remove_moved(ctx: &mut Ctx, src: &Path, to: &Path) -> Result<bool, Cancelled> {
    let gone = fs::is_missing(src) || remove(ctx, src)?;
    if gone {
        ctx.moved(to);
    } else {
        ctx.note(format!("{}: {} → {}", tr("The copy is complete, but the original could not be deleted and is still there"), fs::show(src), fs::show(to)));
    }
    Ok(gone)
}

/// `dirty`: the length that the file has to get back, if this was not possible before.
pub(crate) fn append_file(ctx: &mut Ctx, src: &Path, to: &Path, dirty: &mut Option<u64>) -> Result<(), PumpError> {
    let mut from = File::open(src).map_err(PumpError::Io)?;
    let size = from.metadata().map_err(PumpError::Io)?.len();
    append(ctx, &mut from, size, to, dirty)
}

/// At least `size` bytes have to come. After a failure the file is as it was before.
pub(crate) fn append(ctx: &mut Ctx, from: &mut dyn Read, size: u64, to: &Path, dirty: &mut Option<u64>) -> Result<(), PumpError> {
    let open = |ctx: &mut Ctx| fs::OpenOptions::new().append(true).open(to).map_err(|e| ctx.not_written(e));
    if let Some(n) = *dirty {
        let out = fs::OpenOptions::new().write(true).open(to).map_err(|e| ctx.not_written(e))?;
        out.set_len(n).map_err(|e| ctx.not_written(e))?;
        *dirty = None;
    }
    let mut out = open(ctx)?;
    let before = out.metadata().map_err(|e| ctx.not_written(e))?.len();
    let res = match ctx.pump(from, &mut out) {
        Ok(n) if n < size => Err(PumpError::Io(io::ErrorKind::UnexpectedEof.into())),
        Ok(_) => {
            // The library closes the file whatever comes then.
            let res = ctx.close(out, None, None);
            if res.is_err() && back(to, before).is_err() {
                *dirty = Some(before);
            }
            return res;
        }
        Err(e) => Err(e),
    };
    if out.set_len(before).is_err() {
        *dirty = Some(before);
    }
    res
}

/// Takes back what was added.
fn back(file: &Path, size: u64) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(file)?.set_len(size)
}

fn fixed() -> io::Error {
    let text = "A computer, a shared folder or the storage of a device cannot be deleted or moved";
    io::Error::new(io::ErrorKind::Unsupported, tr(text))
}

/// What the recycle bin has said, which is not meant for a user.
#[derive(Debug)]
struct NotInTrash(String);

impl std::fmt::Display for NotInTrash {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&tr("It could not be moved to the recycle bin"))
    }
}
impl std::error::Error for NotInTrash {}

pub(crate) fn not_in_trash<'a>(e: &'a (dyn std::error::Error + Send + Sync + 'static)) -> Option<&'a str> {
    e.downcast_ref::<NotInTrash>().map(|e| &*e.0)
}

fn to_trash(path: &Path) -> io::Result<()> {
    // The usual message for what is not there.
    fs::symlink_metadata(path)?;
    trash::delete(path).map_err(|e| match e {
        // An error of Windows itself has a number that is known.
        #[cfg(windows)]
        trash::Error::Os { code, .. } if (code as u32) >> 16 == 0x8007 => io::Error::from_raw_os_error(code & 0xffff),
        trash::Error::Os { description, .. } | trash::Error::Unknown { description } => io::Error::other(NotInTrash(description)),
        e => io::Error::other(NotInTrash(e.to_string())),
    })
}

fn delete_all(ctx: &mut Ctx, paths: &[PathBuf], mode: DeleteMode) -> Result<(), Cancelled> {
    // Other computers have no recycle bin; the question has told that.
    if let Some(p) = paths.iter().find(|p| fs::is_fixed(p)) {
        ctx.fail(p, &fixed());
        return Ok(());
    }
    if mode == DeleteMode::Trash && !paths.iter().any(|p| fs::is_remote(p)) {
        ctx.set_totals(paths.len() as u64, 0);
        // Several threads are not faster here.
        for p in paths {
            ctx.check()?;
            ctx.start_file(p, Path::new(""), 0);
            ctx.attempt_io(p, || to_trash(p))?;
            ctx.finish_file();
        }
        return Ok(());
    }
    let mut found = Found::default();
    for p in paths {
        scan(ctx, p, &mut found)?;
    }
    ctx.set_totals(found.files, if mode == DeleteMode::Wipe { found.bytes } else { 0 });
    let wipe = mode == DeleteMode::Wipe;
    with_crew(ctx, threads_for(paths.iter().map(|p| &**p)), |ctx, crew| {
        paths.iter().try_for_each(|p| delete_item(ctx, crew, p, wipe, None))
    })
}

fn delete_item(
    ctx: &mut Ctx,
    crew: &Crew,
    path: &Path,
    wipe: bool,
    up: Option<Arc<Folder>>,
) -> Result<(), Cancelled> {
    ctx.check()?;
    let Some(meta) = ctx.attempt_io(path, || fs::symlink_metadata(path))? else {
        return Folder::done(ctx, up, false);
    };
    // Links are removed themselves, their targets stay.
    if !is_real_dir(&meta) {
        let wipe = wipe && meta.is_file();
        // The size matters only if something is written.
        let size = if wipe { meta.len() } else { 0 };
        return (crew.give)(ctx, Step { src: path.to_path_buf(), size, what: What::Delete { wipe }, folder: up });
    }
    let Some(items) = ctx.attempt_io(path, || list(path))? else {
        return Folder::done(ctx, up, false);
    };
    let dir = path.to_path_buf();
    let folder = Folder::new(up, move |ctx, empty| {
        Ok(empty && ctx.attempt_io(&dir, || fsutil::remove_dir(&dir))?.is_some())
    });
    for i in items {
        delete_item(ctx, crew, &i, wipe, folder.wait_for_one())?;
    }
    Folder::done(ctx, Some(folder), true)
}

fn delete_file(ctx: &mut Ctx, path: &Path, size: u64, wiped: bool) -> Result<bool, Cancelled> {
    ctx.start_file(path, Path::new(""), size);
    if !wiped {
        let done = remove(ctx, path)?;
        ctx.finish_file();
        return Ok(done);
    }
    let done = ctx.attempt(path, |ctx| {
        ctx.restart_file();
        wipe(ctx, path, size)
    })?;
    if done != Some(false) {
        if done.is_some() {
            ctx.shared.wiped[0].fetch_add(1, Ordering::Relaxed);
        }
        ctx.finish_file();
        return Ok(done.is_some());
    }
    // The contents belong to other names, too.
    let q = Question::OtherNames { path: path.to_path_buf(), names: fsutil::names(path).map(|n| n.0) };
    let only_name = match ctx.ask_unless(q, |r| r.other_names.is_some())? {
        Some(a) => matches!(a, Answer::NameOnly | Answer::NameOnlyAll),
        None => lock(&ctx.shared.rules).other_names == Some(true),
    };
    ctx.skip_file(size);
    if !only_name {
        ctx.shared.wiped[2].fetch_add(1, Ordering::Relaxed);
        ctx.omit("Skipped, the file has other names", path);
        return Ok(false);
    }
    let done = ctx.attempt_io(path, || fsutil::remove_file(path))?;
    if done.is_some() {
        ctx.shared.wiped[1].fetch_add(1, Ordering::Relaxed);
        ctx.omit("Only the name was deleted, the contents were not wiped", path);
    }
    Ok(done.is_some())
}

/// Whether the contents belong to this name alone. What has had several names once
/// is spared until the end: another thread may have deleted the others.
fn is_only_name(ctx: &Ctx, names: Option<fsutil::Names>) -> bool {
    let Some((count, id)) = names else { return false };
    let mut spared = lock(&ctx.shared.spared);
    if count != 1 {
        spared.insert(id);
    }
    !spared.contains(&id)
}

/// Returns `false`, and has changed nothing, if the file has other names.
fn wipe(ctx: &mut Ctx, path: &Path, size: u64) -> Result<bool, PumpError> {
    // The attributes belong to all names as well.
    if !is_only_name(ctx, fsutil::names(path)) {
        return Ok(false);
    }
    fsutil::make_writable(path);
    let io = PumpError::Io;
    let mut f = fs::OpenOptions::new().write(true).open(path).map_err(io)?;
    if !is_only_name(ctx, fsutil::names_of(&f)) {
        return Ok(false);
    }
    ctx.pump(&mut Noise::new().take(size), &mut f)?;
    f.sync_all().map_err(io)?;
    f.set_len(0).map_err(io)?;
    drop(f);
    // Two threads must not find the same free name.
    static NAMES: Mutex<()> = Mutex::new(());
    let _one = lock(&NAMES);
    // The name can be sensitive as well.
    let anon = free_name(&path.with_file_name("0"));
    let last = if fs::rename(path, &anon).is_ok() { anon.as_path() } else { path };
    fsutil::remove_file(last).map_err(io)?;
    Ok(true)
}

/// Fast noise for overwriting; it does not need to be cryptographic.
struct Noise(u64);
impl Noise {
    fn new() -> Self {
        let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        Noise(t.as_nanos() as u64 | 1)
    }
}
impl Read for Noise {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        for chunk in buf.chunks_mut(8) {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            chunk.copy_from_slice(&self.0.to_le_bytes()[..chunk.len()]);
        }
        Ok(buf.len())
    }
}

fn part_name(base: &Path, n: u64) -> PathBuf {
    let mut s = base.as_os_str().to_os_string();
    s.push(format!(".{n:03}"));
    PathBuf::from(s)
}

/// Splits into `name.001`, `name.002`… and writes `name.crc` with the checksum
/// in the format shared by Total Commander and Double Commander.
fn split(ctx: &mut Ctx, file: &Path, dest: &Path, part: u64) -> Result<(), Cancelled> {
    let name = file.file_name().unwrap_or_default().to_owned();
    let base = dest.join(&name);
    let mut made: Vec<PathBuf> = Vec::new();
    let res = (|| -> Result<(), PumpError> {
        let io = PumpError::Io;
        let mut src = File::open(file).map_err(io)?;
        let size = src.metadata().map_err(io)?.len();
        if part == 0 || size == 0 {
            return Err(io(io::Error::new(
                io::ErrorKind::InvalidInput,
                tr("The part size must be greater than zero"),
            )));
        }
        ctx.set_totals(size.div_ceil(part), size);
        ctx.writes(dest);
        fs::create_dir_all(dest).map_err(|e| ctx.not_written(e))?;
        let mut crc = crc32fast::Hasher::new();
        for n in 1..=size.div_ceil(part) {
            let path = part_name(&base, n);
            let len = part.min(size - (n - 1) * part);
            ctx.start_file(file, &path, len);
            ctx.writes(&path);
            // create_new: never overwrite somebody's files silently.
            let mut out =
                fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| ctx.not_written(e))?;
            made.push(path);
            let mut data = HashRead { inner: (&mut src).take(len), crc: &mut crc };
            ctx.pump(&mut data, &mut out)?;
            ctx.close(out, None, None)?;
            ctx.finish_file();
        }
        let text = format!(
            "filename={}\r\nsize={size}\r\ncrc32={:08X}\r\n",
            name.to_string_lossy(),
            crc.finalize()
        );
        let mut crc_path = base.clone().into_os_string();
        crc_path.push(".crc");
        ctx.writes(Path::new(&crc_path));
        fs::write(crc_path, text).map_err(|e| ctx.not_written(e))
    })();
    if let Err(e) = res {
        // Without a connection they stay. Their names are usual ones, so it would not be
        // safe to delete them later.
        for p in made.iter().rev() {
            let Err(e) = fs::remove_file(p) else { continue };
            if !fs::is_missing(p) {
                ctx.note(format!("{}: {}", tr("An unfinished copy could not be deleted"), fs::show(p)));
            }
            if fs::is_lost(&e) {
                break;
            }
        }
        return match e {
            PumpError::Cancelled => Err(Cancelled),
            PumpError::Io(e) => {
                ctx.fail_either(file, &e);
                Ok(())
            }
        };
    }
    Ok(())
}

struct HashRead<'a, R> {
    inner: R,
    crc: &'a mut crc32fast::Hasher,
}
impl<R: Read> Read for HashRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.crc.update(&buf[..n]);
        Ok(n)
    }
}

/// The numbers of the parts that are there, in their order.
fn part_numbers(base: &Path) -> io::Result<Vec<u64>> {
    let dir = fs::parent(base).filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for i in fs::read_dir(dir)?.flatten() {
        let name = i.file_name();
        let number = Path::new(&name).extension().and_then(|e| e.to_str()?.parse::<u64>().ok());
        let Some(n) = number.filter(|n| *n > 0) else { continue };
        // The letters may differ, but not the count of the digits.
        let wanted = part_name(base, n).file_name().map(|n| n.to_string_lossy().to_lowercase());
        if wanted == Some(name.to_string_lossy().to_lowercase()) && fs::is_file(i.path()) {
            out.push(n);
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// ".002, .005–.007" if these are not there but a later one is.
fn missing_parts(numbers: &[u64]) -> Option<String> {
    let mut gaps = Vec::new();
    let mut next = 1;
    for n in numbers {
        match n.saturating_sub(next) {
            0 => {}
            1 => gaps.push(format!(".{next:03}")),
            _ => gaps.push(format!(".{next:03}–.{:03}", n - 1)),
        }
        next = n + 1;
    }
    (!gaps.is_empty()).then(|| gaps.join(", "))
}

fn combine(ctx: &mut Ctx, first: &Path, target: &Path) -> Result<(), Cancelled> {
    let base = first.with_extension("");
    let new = fsutil::aside(target);
    let mut total = 0;
    let res = (|| -> Result<bool, PumpError> {
        let io = PumpError::Io;
        let wrong = |kind, text: String| Err(io(io::Error::new(kind, text)));
        let numbers = part_numbers(&base).map_err(io)?;
        if numbers.is_empty() {
            return wrong(io::ErrorKind::NotFound, tr("Select the first part (.001)"));
        }
        if let Some(gaps) = missing_parts(&numbers) {
            return wrong(io::ErrorKind::NotFound, format!("{}: {gaps}", tr("Nothing has been combined, parts are missing")));
        }
        if fs::symlink_metadata(target).is_ok() {
            return Err(io(io::ErrorKind::AlreadyExists.into()));
        }
        let parts: Vec<PathBuf> = numbers.iter().map(|n| part_name(&base, *n)).collect();
        for p in &parts {
            total += fs::metadata(p).map_err(io)?.len();
        }
        let mut crc_path = base.clone().into_os_string();
        crc_path.push(".crc");
        let sums = fs::read_to_string(crc_path).unwrap_or_default();
        let value = |name: &str| sums.lines().find_map(|l| l.trim().strip_prefix(name).map(str::trim));
        let expected = value("crc32=").and_then(|v| u32::from_str_radix(v, 16).ok());
        let size = value("size=").and_then(|v| v.parse::<u64>().ok());
        if expected.is_some() && size.is_some_and(|s| s != total) {
            return wrong(io::ErrorKind::InvalidData, tr("The size does not match, parts are missing or damaged"));
        }
        ctx.set_totals(parts.len() as u64, total);
        ctx.writes(target);
        let mut out = fs::OpenOptions::new().write(true).create_new(true).open(&new).map_err(|e| ctx.not_written(e))?;
        let mut crc = crc32fast::Hasher::new();
        for p in &parts {
            let f = File::open(p).map_err(io)?;
            ctx.start_file(p, target, f.metadata().map_err(io)?.len());
            ctx.pump(&mut HashRead { inner: f, crc: &mut crc }, &mut out)?;
            ctx.finish_file();
        }
        ctx.close(out, None, None)?;
        if expected.is_some_and(|e| e != crc.finalize()) {
            return wrong(io::ErrorKind::InvalidData, tr("The checksum does not match, the parts are damaged"));
        }
        Ok(expected.is_some())
    })();
    match res {
        Ok(verified) => {
            // Only what is complete gets the name.
            if ctx.settle(&FileInfo::new(first, Thing::File, total, None), &new, target, None, total)?.is_some() && !verified {
                ctx.note(tr("The result is not verified: there is no .crc file with a checksum. A missing last part cannot be noticed."));
            }
            Ok(())
        }
        Err(e) => {
            ctx.discard(&new);
            match e {
                PumpError::Cancelled => Err(Cancelled),
                PumpError::Io(e) => {
                    ctx.fail_either(first, &e);
                    Ok(())
                }
            }
        }
    }
}

fn sync(ctx: &mut Ctx, steps: Vec<SyncStep>, trash: bool) -> Result<(), Cancelled> {
    ctx.shared.compared.store(true, Ordering::Relaxed);
    let mut found = Found::default();
    // The compared folders, for links that lead from one place in them to another.
    let mut roots: Vec<links::Root> = Vec::new();
    for s in &steps {
        let SyncStep::Copy { from, to, root, to_seen, .. } = s else {
            found.files += 1;
            continue;
        };
        // The user has already confirmed each pair.
        if let Some(seen) = to_seen {
            lock(&ctx.shared.agreed).insert(to.clone(), Some(seen.clone()));
        }
        scan(ctx, from, &mut found)?;
        let depth = links::under(to, root).map(|rest| rest.components().count());
        if let Some(top) = depth.and_then(|n| from.ancestors().nth(n)) {
            if roots.last().is_none_or(|r| r.0 != top) && !roots.iter().any(|r| r.0 == top) {
                roots.push((top.to_path_buf(), root.clone()));
            }
        }
    }
    ctx.shared.many.store(true, Ordering::Relaxed);
    let mut plan = Plan::new(std::mem::take(&mut found.links), roots);
    plan.mirror = true;
    let keep = ask_links(ctx, &plan, Path::new(""), false, true)?;
    let _ = ctx.shared.links.set(plan);
    ctx.set_totals(found.files, found.bytes);
    let res = sync_steps(ctx, &steps, trash);
    put_back(ctx);
    mend_links(ctx, false, keep, res.is_err());
    res
}

fn sync_steps(ctx: &mut Ctx, steps: &[SyncStep], trash: bool) -> Result<(), Cancelled> {
    let is_copy = |s: &SyncStep| matches!(s, SyncStep::Copy { .. });
    for part in steps.chunk_by(|a, b| is_copy(a) == is_copy(b)) {
        if !is_copy(&part[0]) {
            // One after the other: each is looked at again right before.
            for s in part {
                ctx.check()?;
                match s {
                    SyncStep::Folder { from, to, root } => sync_folder(ctx, from, to, root)?,
                    SyncStep::Delete { path, root, seen, other } => sync_delete(ctx, path, root, seen.as_ref(), other.as_ref(), trash)?,
                    SyncStep::Copy { .. } => {}
                }
            }
            continue;
        }
        let places = part.iter().flat_map(|s| match s {
            SyncStep::Copy { from, to, .. } => vec![&**from, &**to],
            _ => vec![],
        });
        with_crew(ctx, threads_for(places), |ctx, crew| {
            for s in part {
                let SyncStep::Copy { from, to, root, from_seen, .. } = s else { continue };
                ctx.doing = (from.clone(), to.clone());
                if leaves(ctx, root, to) {
                    continue;
                }
                if from_seen.is_some() && Stamp::exact(from) != *from_seen {
                    ctx.fail(from, &changed_since());
                    continue;
                }
                if let Some(dir) = fs::parent(to) {
                    if ctx.attempt_io(dir, || fs::create_dir_all(dir))?.is_none() {
                        continue;
                    }
                }
                copy_item(ctx, crew, from, to, false, None)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn changed_since() -> io::Error {
    io::Error::other(tr("It has changed since the comparison; compare the folders again"))
}

fn sync_folder(ctx: &mut Ctx, from: &Path, to: &Path, root: &Path) -> Result<(), Cancelled> {
    ctx.start_file(from, to, 0);
    ctx.doing = (from.to_path_buf(), to.to_path_buf());
    if !leaves(ctx, root, to) {
        let made = ctx.attempt_io(to, || match fs::create_dir_all(to) {
            Err(_) if fs::is_dir(to) => Ok(()),
            r => r,
        })?;
        if made.is_some() {
            if let Ok(meta) = fs::symlink_metadata(from) {
                let _ = fsutil::copy_attributes(from, to, &meta);
            }
            ctx.remember(Item::new(Did::Folder, from, to));
        }
    }
    ctx.finish_file();
    Ok(())
}

/// What is only on one side goes, if that is still so.
fn sync_delete(
    ctx: &mut Ctx,
    path: &Path,
    root: &Path,
    seen: Option<&Stamp>,
    other: Option<&(PathBuf, PathBuf)>,
    trash: bool,
) -> Result<(), Cancelled> {
    ctx.start_file(path, Path::new(""), 0);
    ctx.doing = (path.to_path_buf(), PathBuf::new());
    if leaves(ctx, root, path) {
        return Ok(());
    }
    if let Some((folder, there)) = other {
        // On a disk that has gone nothing is found either.
        let missing = |p: &Path| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if !missing(there) || fs::read_dir(folder).is_err() {
            ctx.fail(path, &changed_since());
            return Ok(());
        }
    }
    let Some(now) = Stamp::exact(path) else {
        ctx.finish_file();
        return Ok(());
    };
    if seen.is_some_and(|s| !s.holds(&now)) {
        ctx.fail(path, &changed_since());
        return Ok(());
    }
    let done = if now.is_dir() {
        // Something has come or has stayed.
        if fs::read_dir(path).is_ok_and(|mut d| d.next().is_some()) {
            ctx.omit("The folder is not empty, so it stays", path);
            return Ok(());
        }
        ctx.attempt_io(path, || fsutil::remove_dir(path))?
    } else if trash && has_trash(path) {
        ctx.attempt_io(path, || to_trash(path))?
    } else {
        ctx.attempt_io(path, || fsutil::remove_file(path))?
    };
    if done.is_some() {
        ctx.remember(Item::new(Did::Deleted, path, Path::new("")));
    }
    ctx.finish_file();
    Ok(())
}

/// A folder between `root` and `path` has become a link since the comparison.
fn leaves(ctx: &mut Ctx, root: &Path, path: &Path) -> bool {
    let between = fs::ancestors(path).skip(1).take_while(|p| *p != root && p.starts_with(root));
    let Some(link) = between.filter(|p| fsutil::is_link(p)).last() else { return false };
    let e = io::Error::other(tr("The folder is a link now; compare the folders again"));
    ctx.fail(path, &io::Error::new(e.kind(), format!("{e} ({})", fs::show(link))));
    true
}

fn change_attrs(ctx: &mut Ctx, path: &Path, change: &AttrChange) -> Result<(), Cancelled> {
    ctx.check()?;
    let Some(meta) = ctx.attempt_io(path, || fs::symlink_metadata(path))? else { return Ok(()) };
    if change.recursive && is_real_dir(&meta) {
        if let Some(items) = ctx.attempt_io(path, || {
            fs::read_dir(path)?.map(|i| i.map(|i| i.path())).collect::<io::Result<Vec<_>>>()
        })? {
            for i in items {
                change_attrs(ctx, &i, change)?;
            }
        }
    }
    match change.only {
        Only::Files if is_real_dir(&meta) => return Ok(()),
        Only::Folders if !is_real_dir(&meta) => return Ok(()),
        _ => {}
    }
    ctx.start_file(path, Path::new(""), 0);
    ctx.attempt_io(path, || {
        fs::set_times(path, &change.times)?;
        let old = crate::entry::raw_attrs(&meta);
        let new = (old | change.set) & !change.clear;
        if new != old {
            fsutil::set_attrs(path, new)?;
        }
        if change.owner.is_some() || change.group.is_some() {
            fsutil::set_owner(path, change.owner.as_deref(), change.group.as_deref())?;
        }
        Ok(())
    })?;
    ctx.finish_file();
    Ok(())
}

/// The contents, into a new file. Nothing is left of it after a failure, if it was not
/// the connection that failed. For another computer `like` has the mode and the time.
pub(crate) fn copy_streams(ctx: &mut Ctx, src: &Path, to: &Path, like: Option<&fs::Metadata>) -> Result<(), PumpError> {
    let mut from = File::open(src).map_err(PumpError::Io)?;
    let mut out = match fs::OpenOptions::new().write(true).create_new(true).open(to) {
        Ok(f) => f,
        Err(e) => return Err(ctx.not_written(e)),
    };
    let done = match out.expect(&from) {
        Ok(()) => ctx.pump(&mut from, &mut out),
        Err(e) => Err(ctx.not_written(e)),
    };
    let done = done.and_then(|n| {
        // The other side may end it too early.
        if fs::is_remote(src) && like.is_some_and(|m| n < m.len()) && fs::metadata(src).map_err(PumpError::Io)?.len() > n {
            return Err(PumpError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        ctx.close(out, like.and_then(|m| m.mode()), like.and_then(|m| m.modified().ok()))
    });
    match &done {
        // The user does not have to wait for another connection.
        Err(PumpError::Io(e)) if fs::is_lost(e) => {}
        Err(_) => drop(fs::remove_file(to)),
        Ok(()) => {}
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where links cannot be made the user may take the contents. A move leaves
    /// the link and what is behind it where they are.
    #[test]
    fn errors_in_our_words() {
        let missing = fs::metadata(Path::new("there is no such thing")).unwrap_err();
        let code = missing.raw_os_error().unwrap();
        assert_eq!(describe(&missing), format!("There is no such file or folder (code {code})"));
        assert_eq!(describe(&io::ErrorKind::PermissionDenied.into()), "Access is denied");
        // Texts of our own stay as they are.
        assert_eq!(describe(&io::Error::new(io::ErrorKind::NotFound, "our text")), "our text");
        // So does what has no translation, with its code.
        let rare = describe(&io::Error::from_raw_os_error(9999));
        assert!(rare.ends_with("(code 9999)") && !rare.contains("os error"), "{rare}");
        #[cfg(windows)]
        {
            let busy = io::Error::from_raw_os_error(32);
            assert_eq!(describe(&busy), "The file is used by another program (code 32)");
            let full = describe_fully(Path::new("x"), &busy);
            assert!(full.starts_with("The file is used by another program (code 32)\nMessage of the system: "), "{full}");
        }
    }

    /// Flash drives have no recycle bin: the copies are deleted, and the question tells it.
    #[test]
    fn copies_are_taken_back_without_a_recycle_bin() {
        assert!(has_trash(Path::new(env!("CARGO_MANIFEST_DIR"))) && !has_trash(&fs::phone_root("p")));
        assert!(!cfg!(windows) || !has_trash(Path::new(r"\\nas\music")));
        let t = tempfile::tempdir().unwrap();
        let (from, place) = (t.path().join("s"), t.path().join("like-a-stick"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(place.join("s")).unwrap();
        let mut items = vec![Item::new(Did::Folder, &from, &place.join("s"))];
        for name in ["a", "b"] {
            std::fs::write(from.join(name), name).unwrap();
            let to = place.join("s").join(name);
            std::fs::write(&to, name).unwrap();
            let mut i = Item::new(Did::Copied, &from.join(name), &to);
            i.stamp = Some(journal::stamp(1, std::fs::metadata(&to).unwrap().modified().ok()));
            i.changed = fsutil::change_time(&to);
            items.push(i);
        }
        let record = journal::Record {
            file: t.path().join("none"),
            time: 0,
            kind: journal::Kind::Copy,
            title: String::new(),
            from: from.clone(),
            count: 1,
            to: place.clone(),
            end: journal::End::Done,
            done: 2,
            skipped: 0,
            failed: 0,
            options: Default::default(),
            notes: Vec::new(),
            cut: false,
            undone: false,
        };
        let undo = journal::undo(&record, &items, true).unwrap();
        assert!(undo.copies.len() == 2 && undo.text().contains("Copies that will be deleted"), "{}", undo.text());
        let p = Op::spawn(Job::Undo(undo)).wait();
        assert!(p.errors.is_empty() && p.notes.is_empty(), "{p:?}");
        assert!(std::fs::read_dir(&place).unwrap().next().is_none() && from.join("a").exists());
    }

    /// Other contents of the same size under the old date are noticed also where the
    /// file system does not tell. They may come during the question or the work.
    #[test]
    fn a_secret_change_is_asked_about() {
        let t = tempfile::tempdir().unwrap();
        let swap = |path: &Path, text: &str| {
            let time = std::fs::metadata(path).unwrap().modified().unwrap();
            std::fs::write(path, text).unwrap();
            fs::set_modified(path, time).unwrap();
        };
        let pack = |from: &Path, to: &Path| Job::Pack {
            sources: vec![from.into()],
            target: to.into(),
            prefix: String::new(),
            options: Default::default(),
            moving: false,
        };
        let copy = |from: &Path, to: &Path, moving| Job::Copy {
            sources: vec![from.into()],
            dest: to.parent().unwrap().into(),
            rename: None,
            exists: Exists::Ask,
            moving,
            options: Default::default(),
        };
        for (i, kind) in ["like-fat", "like-far"].into_iter().enumerate() {
            for how in ["copy", "move", "pack"] {
                for when in ["never", "during the question", "during the work"] {
                    // It takes no time within a drive.
                    if how == "move" && when == "during the work" {
                        continue;
                    }
                    let dir = t.path().join(format!("{i} {how} {when}")).join(kind);
                    std::fs::create_dir_all(&dir).unwrap();
                    let name = if how == "pack" { "a.7z" } else { "a" };
                    let (from, to) = (dir.parent().unwrap().join(name), dir.join(name));
                    std::fs::write(&from, "NEW1").unwrap();
                    std::fs::write(&to, "OLD1").unwrap();
                    crate::witness::settle();
                    let op = Op::spawn(if how == "pack" { pack(&from, &to) } else { copy(&from, &to, how == "move") });
                    let mut asked = 0;
                    let p = loop {
                        let s = op.snapshot();
                        if s.phase == Phase::Finished {
                            break s;
                        }
                        if s.question.is_none() {
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        asked += 1;
                        // A user needs more than that.
                        std::thread::sleep(Duration::from_millis(100));
                        if asked == 1 && when == "during the question" {
                            swap(&to, "EDIT");
                        }
                        let pause = asked == 1 && when == "during the work";
                        if pause {
                            op.set_paused(true);
                        }
                        op.answer(Answer::Exists(if asked == 1 { Exists::Overwrite } else { Exists::Skip }, false));
                        if pause {
                            std::thread::sleep(Duration::from_millis(50));
                            swap(&to, "EDIT");
                            op.set_paused(false);
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    let text = std::fs::read(&to).unwrap();
                    let about = format!("{kind}, {how}, {when}: asked {asked}, {p:?}");
                    if when == "never" {
                        assert!(asked == 1 && p.errors.is_empty() && text != b"OLD1", "{about}");
                        continue;
                    }
                    // A finished archive cannot be asked about, it is an error.
                    assert!(if how == "pack" { p.errors.len() == 1 } else { asked == 2 && p.errors.is_empty() }, "{about}");
                    assert!(text == b"EDIT" && from.exists(), "{about}");
                    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{about}");
                }
            }
        }
    }

    #[test]
    fn a_link_to_nothing_is_named() {
        let t = tempfile::tempdir().unwrap();
        let (link, target) = (t.path().join("link"), t.path().join("gone.txt"));
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&target, &link);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link);
        // Windows may forbid it.
        if made.is_err() {
            return;
        }
        let e = fs::metadata(&link).unwrap_err();
        let text = describe_fully(&link, &e);
        assert!(text.starts_with("The link leads to something that does not exist\n→ "), "{text}");
        assert!(text.contains("gone.txt"), "{text}");
    }

    /// The disk has written something else than it got.
    #[test]
    fn a_bad_copy_does_not_stay() {
        let t = tempfile::tempdir().unwrap();
        let p = |s: &str| t.path().join(s);
        std::fs::create_dir_all(p("s")).unwrap();
        std::fs::create_dir_all(p("t")).unwrap();
        for old in [false, true] {
            std::fs::write(p("s/spoil-me"), "precious").unwrap();
            if old {
                std::fs::write(p("t/spoil-me"), "old").unwrap();
            }
            let options = CopyOptions { verify: true, ..Default::default() };
            let op = Op::spawn(Job::Copy { sources: vec![p("s/spoil-me")], dest: p("t"), rename: None, exists: Exists::Overwrite, moving: false, options });
            let mut asked = 0;
            while !op.is_finished() {
                if let Some(q) = op.snapshot().question {
                    assert!(matches!(&q, Question::Error { message, .. } if message.contains("differs from the original")), "{q:?}");
                    asked += 1;
                    op.answer(if asked == 1 { Answer::Retry } else { Answer::Skip });
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let end = op.snapshot();
            assert!(asked == 2 && end.errors.len() == 1, "{end:?}");
            assert_eq!(std::fs::read_to_string(p("s/spoil-me")).unwrap(), "precious");
            assert_eq!(std::fs::read_to_string(p("t/spoil-me")).ok().as_deref(), old.then_some("old"));
            assert_eq!(list(&p("t")).unwrap().len(), old as usize);
        }
    }

    #[test]
    fn contents_instead_of_links() {
        let t = tempfile::tempdir().unwrap();
        let p = |s: &str| t.path().join(s);
        std::fs::create_dir_all(p("out/deep")).unwrap();
        std::fs::create_dir_all(p("s")).unwrap();
        std::fs::write(p("out/deep/file"), "x").unwrap();
        std::fs::write(p("s/plain"), "y").unwrap();
        crate::fsutil::tests::link_dir(&p("out"), &p("s/link"));
        for (dest, moving) in [("no-links-here/a", false), ("no-links-here/b", true)] {
            // The move would otherwise be one renaming.
            std::fs::create_dir_all(p(dest).join("s")).unwrap();
            let op = Op::spawn(Job::Copy { sources: vec![p("s")], dest: p(dest), rename: None, exists: Exists::Ask, moving, options: Default::default() });
            loop {
                let s = op.snapshot();
                match s.question {
                    Some(q) => {
                        // The folder is there already.
                        let answer = if matches!(q, Question::FolderExists { .. }) { Answer::Merge } else { Answer::Contents };
                        assert!(answer == Answer::Merge || matches!(&q, Question::Link { target, .. } if *target == p("out")), "{q:?}");
                        assert!(q.buttons().iter().any(|b| b.1 == answer));
                        op.answer(answer);
                        // The next one may already be there.
                        while op.snapshot().question.as_ref() == Some(&q) {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                    None if s.phase == Phase::Finished => break assert!(s.errors.is_empty(), "{s:?}"),
                    None => std::thread::sleep(Duration::from_millis(1)),
                }
            }
            let read = |f: &str| std::fs::read_to_string(p(dest).join("s").join(f)).unwrap();
            assert_eq!((read("link/deep/file"), read("plain")), ("x".into(), "y".into()));
        }
        assert!(p("out/deep/file").exists() && fs::read_link(p("s/link")).is_ok());
        assert!(!p("s/plain").exists());
    }

    /// Where the links inside would be lost, the user is told before anything moves.
    #[test]
    fn links_that_cannot_be_kept() {
        let t = tempfile::tempdir().unwrap();
        let p = |s: &str| t.path().join(s);
        let make = |box_: &str| {
            std::fs::create_dir_all(p(box_).join("data")).unwrap();
            std::fs::write(p(box_).join("data/file"), "x").unwrap();
            crate::fsutil::tests::link_dir(&p(box_).join("data"), &p(box_).join("alias"));
        };
        make("s");
        make("no-links-here/r");
        let renamed = vec![(p("no-links-here/r"), p("no-links-here/r2"))];
        let moved = Job::Copy { sources: vec![p("s")], dest: p("no-links-here"), rename: None, exists: Exists::Ask, moving: true, options: Default::default() };
        for (job, old, new) in [(moved, "s", "no-links-here/s"), (Job::Rename(renamed), "no-links-here/r", "no-links-here/r2")] {
            for last in [Answer::Cancel, Answer::Continue] {
                let mut answers = vec![Answer::Retry, last.clone()].into_iter();
                let op = Op::spawn(job.clone());
                let end = loop {
                    let s = op.snapshot();
                    if s.phase == Phase::Finished {
                        break s;
                    }
                    if let Some(q) = s.question {
                        assert!(matches!(&q, Question::LinksLost { message, .. } if message == "Access is denied"), "{q:?}");
                        assert!(p(old).join("data/file").exists() && !p(new).exists());
                        assert_eq!(q.buttons().last().unwrap().1, Answer::Cancel);
                        op.answer(answers.next().unwrap());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                assert!(answers.next().is_none());
                assert_eq!(end.cancelled, last == Answer::Cancel, "{end:?}");
                assert_eq!(p(new).join("data/file").exists(), last == Answer::Continue);
            }
        }
    }

    fn same(a: &Path, b: &Path) {
        for i in list(a).unwrap() {
            let other = b.join(i.file_name().unwrap());
            if i.is_dir() {
                same(&i, &other);
            } else {
                assert!(std::fs::read(&i).unwrap() == std::fs::read(&other).unwrap(), "{i:?}");
            }
        }
        assert_eq!(list(a).unwrap().len(), list(b).unwrap().len());
    }

    /// Copies and deletes the copies again. COMMANDER_FROM is the folder,
    /// COMMANDER_TO where a folder `_work` for the copies is made.
    #[test]
    #[ignore = "needs a folder with files"]
    fn speed() {
        let var = |n: &str| PathBuf::from(std::env::var(n).unwrap());
        let (from, work) = (var("COMMANDER_FROM"), var("COMMANDER_TO").join("_work"));
        assert!(!work.exists(), "{work:?} is there already");
        let time = |label: &str, job: Job| {
            let start = Instant::now();
            let p = Op::spawn(job).wait();
            assert!(p.errors.is_empty() && !p.cancelled, "{p:?}");
            println!("{label:8} {:6} files {:5.1} s", p.files_done, start.elapsed().as_secs_f64());
        };
        let copy = |from: PathBuf, to: &str, moving| {
            let dest = work.join(to);
            Job::Copy { sources: vec![from], dest, rename: None, exists: Exists::Ask, moving, options: Default::default() }
        };
        let name = from.file_name().unwrap();
        // So the move has to go through all files. COMMANDER_MOVE is on another drive.
        let other = std::env::var("COMMANDER_MOVE").map(|d| Path::new(&d).join("_work2")).ok();
        let second = other.clone().unwrap_or_else(|| work.join("b"));
        assert!(!second.exists(), "{second:?} is there already");
        std::fs::create_dir_all(second.join(name)).unwrap();
        time("copy", copy(from.clone(), "a", false));
        same(&from, &work.join("a").join(name));
        let sources = vec![work.join("a").join(name)];
        time("move", Job::Copy { sources, dest: second.clone(), rename: None, exists: Exists::Ask, moving: true, options: Default::default() });
        assert!(!work.join("a").join(name).exists());
        same(&from, &second.join(name));
        time("delete", Job::Delete { paths: std::iter::once(work.clone()).chain(other).collect(), mode: DeleteMode::Permanent });
        assert!(!work.exists() && from.exists());
    }
}
