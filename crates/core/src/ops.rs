//! Long file operations. Each one runs on its own thread; the interface polls
//! [`Op::snapshot`] and answers questions with [`Op::answer`].

use crate::archive::{self, PackOptions};
use crate::format::{date_seconds, grouped};
use crate::fsutil::Stamp;
use crate::links::{Plan, Sample, Trouble};
use crate::{busy, checksum, fsutil, links, rename, threads, tr};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use crate::fs::{self, File};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Exists {
    Ask,
    Overwrite,
    Skip,
    OverwriteOlder,
    OverwriteSmaller,
    OverwriteLarger,
    AutoRename,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// The flag means "for all the following files".
    Exists(Exists, bool),
    Rename(String),
    Append,
    Retry,
    Skip,
    SkipAll,
    /// Of a link: what it leads to instead of the link.
    Contents,
    ContentsAll,
    /// Of a file with several names: this name goes, the contents stay.
    NameOnly,
    NameOnlyAll,
    /// Links inside of copied folders: lead to the copy, or still to the original.
    ToCopy,
    ToOriginal,
    /// In spite of what the question has told.
    Continue,
    Password(String),
    Cancel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    FileExists { source: FileInfo, target: FileInfo },
    Error { path: PathBuf, message: String },
    NoSpace { need: u64, free: u64 },
    Password { text: String },
    /// The link cannot be made there.
    Link { path: PathBuf, target: PathBuf, message: String },
    /// A folder comes to a place where a link to another folder is.
    FolderLink { source: PathBuf, path: PathBuf, target: PathBuf },
    /// The file to wipe has more names. Their number is not known everywhere.
    OtherNames { path: PathBuf, names: Option<u64> },
    /// A link among the files to pack. `outside`: it leads out of them.
    PackLink { path: PathBuf, target: PathBuf, outside: bool },
    /// Links lead to something that is copied with them. `outside`: how many others.
    InnerLinks { count: usize, outside: usize, sample: Sample },
    /// The same when something is moved, but links cannot be made there.
    LinksLost { link: PathBuf, target: PathBuf, message: String },
}

impl Question {
    pub fn title(&self) -> String {
        match self {
            Question::FileExists { .. } => tr("The file already exists"),
            Question::Error { .. } => tr("Error"),
            Question::NoSpace { .. } => tr("Not enough free space"),
            Question::Password { .. } => tr("Password required"),
            Question::Link { .. } => tr("The link cannot be created here"),
            Question::FolderLink { .. } => tr("There is a link to another folder"),
            Question::OtherNames { names: Some(_), .. } => tr("The file has other names"),
            Question::OtherNames { names: None, .. } => tr("The file may have other names"),
            Question::PackLink { .. } => tr("Links cannot be kept in the archive"),
            Question::InnerLinks { .. } => tr("Where shall the links lead?"),
            Question::LinksLost { .. } => tr("The links cannot be kept"),
        }
    }

    pub fn text(&self) -> String {
        let describe = |f: &FileInfo| {
            format!(
                "{}\n{} {}, {}",
                fs::show(&f.path),
                grouped(f.size),
                tr("bytes"),
                date_seconds(f.modified)
            )
        };
        match self {
            Question::FileExists { source, target } => {
                format!("{}\n\n{}\n{}", describe(target), tr("Replace with:"), describe(source))
            }
            Question::Error { path, message } => format!("{}\n{message}", fs::show(&path)),
            Question::NoSpace { need, free } => format!(
                "{}: {}\n{}: {}",
                tr("Required"),
                crate::format::human(*need),
                tr("Available"),
                crate::format::human(*free)
            ),
            Question::Password { text } => text.clone(),
            Question::Link { path, target, message } => {
                format!("{}\n→ {}\n\n{message}", fs::show(path), fs::show(target))
            }
            Question::FolderLink { source, path, target } => format!(
                "{}\n→ {}\n\n{}\n{}",
                fs::show(path),
                fs::show(target),
                tr("Everything written there would get into the other folder. It should come from:"),
                fs::show(source)
            ),
            Question::OtherNames { path, names } => {
                let mut text = fs::show(path) + "\n\n";
                text += &match names {
                    Some(n) => format!("{}: {n}\n", tr("Names of this file (hard links)")),
                    None => tr("It is not known how many names the file has, so it is not wiped.") + "\n",
                };
                text + &tr("Wiping would destroy the contents under all names. Without it the contents stay readable under the others.")
            }
            Question::PackLink { path, target, outside } => {
                let text = if *outside {
                    "The link leads out of the packed files. What is there can be packed instead of it."
                } else {
                    "What the link leads to can be packed instead of it."
                };
                format!("{}\n→ {}\n\n{}", fs::show(path), fs::show(target), tr(text))
            }
            Question::InnerLinks { count, outside, sample } => {
                let mut text = format!("{}: {count}\n", tr("Links to something that is copied with them"));
                if *outside > 0 {
                    text += &format!("{}: {outside}\n", tr("Other links, they keep their address"));
                }
                format!(
                    "{text}\n{}\n→ {}\n\n{}\n→ {}\n\n{}",
                    fs::show(&sample.link),
                    fs::show(&sample.target),
                    tr("In an independent copy the link leads to the copied data:"),
                    fs::show(&sample.new_target),
                    tr("Otherwise it leads to the original: what is changed through the link changes there.")
                )
            }
            Question::LinksLost { link, target, message } => format!(
                "{}\n→ {}\n\n{message}\n\n{}",
                fs::show(link),
                fs::show(target),
                tr("The links would go on leading to the old place, where nothing is any more. Nothing has been changed yet.")
            ),
        }
    }

    /// Buttons in display order; the first one is the default.
    pub fn buttons(&self) -> Vec<(String, Answer)> {
        use Answer as A;
        match self {
            Question::FileExists { .. } => vec![
                (tr("Overwrite"), A::Exists(Exists::Overwrite, false)),
                (tr("Skip"), A::Exists(Exists::Skip, false)),
                (tr("Append"), A::Append),
                (tr("Overwrite all"), A::Exists(Exists::Overwrite, true)),
                (tr("Skip all"), A::Exists(Exists::Skip, true)),
                (tr("Rename all"), A::Exists(Exists::AutoRename, true)),
                (tr("Overwrite all older"), A::Exists(Exists::OverwriteOlder, true)),
                (tr("Overwrite all smaller"), A::Exists(Exists::OverwriteSmaller, true)),
                (tr("Overwrite all larger"), A::Exists(Exists::OverwriteLarger, true)),
                (tr("Cancel"), A::Cancel),
            ],
            Question::Error { .. } => vec![
                (tr("Retry"), A::Retry),
                (tr("Skip"), A::Skip),
                (tr("Skip all"), A::SkipAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::Link { path, .. } => {
                let mut all = vec![
                    (tr("Retry"), A::Retry),
                    (tr("Copy the contents"), A::Contents),
                    (tr("Skip"), A::Skip),
                    (tr("Skip all"), A::SkipAll),
                    (tr("Cancel"), A::Cancel),
                ];
                all.retain(|b| b.1 != A::Contents || fs::metadata(path).is_ok());
                all
            }
            Question::FolderLink { .. } => vec![
                (tr("Skip"), A::Skip),
                (tr("Use the new name"), A::Rename(String::new())),
                (tr("Write to the other folder"), A::Contents),
                (tr("Skip all"), A::SkipAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::OtherNames { .. } => vec![
                (tr("Skip"), A::Skip),
                (tr("Delete only this name"), A::NameOnly),
                (tr("Skip all"), A::SkipAll),
                (tr("Delete all such names"), A::NameOnlyAll),
                (tr("Cancel"), A::Cancel),
            ],
            // More than the user has chosen is packed only on purpose.
            Question::PackLink { .. } => vec![
                (tr("Skip"), A::Skip),
                (tr("Pack the contents"), A::Contents),
                (tr("Skip all"), A::SkipAll),
                (tr("Pack the contents of all"), A::ContentsAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::InnerLinks { .. } => vec![
                (tr("Independent copy"), A::ToCopy),
                (tr("Links to the original"), A::ToOriginal),
                (tr("Cancel"), A::Cancel),
            ],
            Question::LinksLost { .. } => vec![
                (tr("Retry"), A::Retry),
                (tr("Continue anyway"), A::Continue),
                (tr("Cancel"), A::Cancel),
            ],
            Question::NoSpace { .. } => vec![
                (tr("Retry"), A::Retry),
                (tr("Continue anyway"), A::Skip),
                (tr("Cancel"), A::Cancel),
            ],
            Question::Password { .. } => {
                vec![(tr("OK"), A::Password(String::new())), (tr("Cancel"), A::Cancel)]
            }
        }
    }

    /// Text field shown above the buttons, if any.
    pub fn input(&self) -> Option<String> {
        match self {
            Question::FileExists { target, .. } => {
                Some(target.path.file_name().unwrap_or_default().to_string_lossy().into_owned())
            }
            Question::Password { .. } => Some(String::new()),
            Question::FolderLink { path, .. } => {
                Some(fs::show_name(free_name(path).file_name().unwrap_or_default()))
            }
            _ => None,
        }
    }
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
}

#[derive(Clone, Copy)]
struct Rules {
    exists: Exists,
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
        Rules { exists: Exists::Ask, skip_errors: false, skip_linked: false, other_names: None, pack_links: [None; 2] }
    }

    /// The user has answered with "all".
    fn learn(&mut self, q: &Question, answer: &Answer) {
        match (q, answer) {
            (Question::FileExists { .. }, Answer::Exists(e, true)) => self.exists = *e,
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
    Copy { from: PathBuf, to: PathBuf, root: PathBuf },
    Delete { path: PathBuf, root: PathBuf },
}

/// Changes of attributes; `None` leaves the value alone.
#[derive(Clone, Debug, Default)]
pub struct AttrChange {
    /// Bits to set and to clear: Windows attributes or Unix mode bits.
    pub set: u32,
    pub clear: u32,
    pub times: fs::Times,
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
        self.set | self.clear == 0 && self.times.is_empty()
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
    },
    Delete { paths: Vec<PathBuf>, mode: DeleteMode },
    Extract { file: PathBuf, base: String, picks: Vec<String>, dest: PathBuf, exists: Exists },
    Pack {
        sources: Vec<PathBuf>,
        target: PathBuf,
        prefix: String,
        options: PackOptions,
        moving: bool,
    },
    DeleteInArchive { file: PathBuf, picks: Vec<String> },
    TestArchives(Vec<PathBuf>),
    DirSizes(Vec<PathBuf>),
    Checksum { sources: Vec<PathBuf>, algo: checksum::Algo, output: PathBuf },
    VerifyChecksum(PathBuf),
    Split { file: PathBuf, dest: PathBuf, part: u64 },
    Combine { first: PathBuf, target: PathBuf },
    Sync(Vec<SyncStep>),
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
            Job::Copy { moving: true, .. } => "Moving",
            Job::Copy { .. } => "Copying",
            Job::Delete { mode: DeleteMode::Wipe, .. } => "Wiping",
            Job::Delete { .. } | Job::DeleteInArchive { .. } => "Deleting",
            Job::Extract { .. } => "Extracting",
            Job::Pack { .. } => "Packing",
            Job::TestArchives(_) => "Testing archives",
            Job::DirSizes(_) => "Calculating sizes",
            Job::Checksum { .. } => "Calculating checksums",
            Job::VerifyChecksum(_) => "Verifying checksums",
            Job::Split { .. } => "Splitting",
            Job::Combine { .. } => "Combining",
            Job::Sync(_) => "Synchronizing",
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

/// State of a running operation, seen from one of its threads.
pub struct Ctx {
    shared: Arc<Shared>,
    /// Which thread it is.
    id: u64,
    /// How much of the file this thread has done.
    file_done: u64,
}

impl Ctx {
    fn new(shared: Arc<Shared>) -> Ctx {
        Ctx { shared, id: NEXT_ID.fetch_add(1, Ordering::Relaxed), file_done: 0 }
    }

    fn state(&self) -> MutexGuard<'_, Progress> {
        lock(&self.shared.state)
    }

    fn phase(&self, p: Phase) {
        self.state().phase = p;
    }

    fn set_exists(&self, e: Exists) {
        lock(&self.shared.rules).exists = e;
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
        }
    }

    fn is_shown(&self) -> bool {
        self.shared.shown.load(Ordering::Relaxed) == self.id
    }

    fn leave_file(&self) {
        let _ = self.shared.shown.compare_exchange(self.id, 0, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn finish_file(&mut self) {
        self.state().files_done += 1;
        self.leave_file();
    }

    /// A retry starts from the beginning.
    fn restart_file(&mut self) {
        let done = std::mem::take(&mut self.file_done);
        let mut s = self.state();
        s.bytes_done = s.bytes_done.saturating_sub(done);
        if self.is_shown() {
            s.file_done = 0;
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
    }

    pub fn note(&mut self, text: String) {
        self.state().notes.push(text);
    }

    /// Something has been left out.
    pub fn omit(&mut self, why: &str, path: &Path) {
        self.note(format!("{}: {}", tr(why), fs::show(path)));
        self.state().partial = true;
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
            let e = match step(self) {
                Ok(v) => return Ok(Some(v)),
                Err(PumpError::Cancelled) => return Err(Cancelled),
                Err(PumpError::Io(e)) => e,
            };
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

    /// Copies a stream with progress.
    pub fn pump(&mut self, from: &mut dyn Read, to: &mut dyn Write) -> Result<(), PumpError> {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            self.check().map_err(|_| PumpError::Cancelled)?;
            let n = match from.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(PumpError::Io(e)),
            };
            to.write_all(&buf[..n]).map_err(PumpError::Io)?;
            self.add_bytes(n as u64);
        }
    }

    /// Decides what to do when the target may already exist.
    pub fn resolve_exists(
        &mut self,
        source: &Path,
        size: u64,
        modified: Option<SystemTime>,
        target: PathBuf,
    ) -> Result<ExistsChoice, Cancelled> {
        let mut target = target;
        loop {
            let Ok(meta) = fs::symlink_metadata(&target) else {
                return Ok(ExistsChoice::Write(target, None));
            };
            if meta.is_dir() {
                let e = io::Error::new(
                    io::ErrorKind::IsADirectory,
                    tr("A directory with this name already exists"),
                );
                self.fail(&target, &e);
                return Ok(ExistsChoice::Skip);
            }
            let old = FileInfo {
                path: target.clone(),
                size: meta.len(),
                modified: meta.modified().ok(),
            };
            let mut policy = lock(&self.shared.rules).exists;
            if policy == Exists::Ask {
                let source = FileInfo { path: source.to_path_buf(), size, modified };
                let q = Question::FileExists { source, target: old.clone() };
                match self.ask(q)? {
                    Answer::Exists(p, _) => policy = p,
                    Answer::Rename(name) => {
                        // The new name may be taken too, so look again.
                        if !name.is_empty() && !name.contains(['/', '\\']) {
                            target.set_file_name(name);
                        }
                        continue;
                    }
                    Answer::Append => return Ok(ExistsChoice::Append(target)),
                    _ => return Ok(ExistsChoice::Skip),
                }
            }
            let mut seen = Some(Stamp::new(&meta));
            let write = match policy {
                Exists::Overwrite => true,
                Exists::OverwriteOlder => modified > old.modified,
                Exists::OverwriteSmaller => size > old.size,
                Exists::OverwriteLarger => size < old.size,
                Exists::AutoRename => {
                    target = free_name(&target);
                    seen = None;
                    true
                }
                Exists::Ask | Exists::Skip => false,
            };
            return Ok(if write { ExistsChoice::Write(target, seen) } else { ExistsChoice::Skip });
        }
    }
}

impl Ctx {
    /// Lets the finished file `new` take its place, if that is still as the user has
    /// seen it; otherwise asks again. `None` means that the user has skipped it. In
    /// any case nothing is left of `new`.
    pub fn settle(
        &mut self,
        source: &Path,
        (size, modified): (u64, Option<SystemTime>),
        new: &Path,
        to: &Path,
        seen: Option<Stamp>,
    ) -> Result<Option<PathBuf>, Cancelled> {
        let res = self.settle_file(source, (size, modified), new, to, seen);
        if fs::symlink_metadata(new).is_ok() && fsutil::remove_file(new).is_err() {
            self.note(format!("{}: {}", tr("An unfinished copy could not be deleted"), fs::show(new)));
        }
        res
    }

    fn settle_file(
        &mut self,
        source: &Path,
        (size, modified): (u64, Option<SystemTime>),
        new: &Path,
        to: &Path,
        mut seen: Option<Stamp>,
    ) -> Result<Option<PathBuf>, Cancelled> {
        let mut to = to.to_path_buf();
        let mut _taken = None;
        loop {
            self.check()?;
            let there = Stamp::of(&to);
            if there.is_some() && there != seen {
                let path = match self.resolve_exists(source, size, modified, to.clone())? {
                    ExistsChoice::Write(p, s) => {
                        seen = s;
                        p
                    }
                    ExistsChoice::Append(p) => {
                        let done = self.attempt(source, |ctx| append_file(ctx, new, &p))?;
                        return Ok(done.map(|()| p));
                    }
                    ExistsChoice::Skip => return Ok(None),
                };
                if path != to {
                    _taken = None;
                    // With other letters it is the name that is held already.
                    if fs::show(&path).to_lowercase() != fs::show(&to).to_lowercase() {
                        _taken = Some(busy::take(self, &path)?.0);
                    }
                    to = path;
                }
                continue;
            }
            let mut changed = false;
            let done = self.attempt_io(&to, || {
                changed = Stamp::of(&to).is_some_and(|s| Some(s) != seen);
                if changed { Ok(()) } else { fsutil::replace(new, &to) }
            })?;
            if done.is_none() {
                return Ok(None);
            }
            if !changed {
                return Ok(Some(to));
            }
        }
    }
}

/// "name.txt" -> "name (2).txt", the first one that is free.
pub fn free_name(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = crate::entry::split_ext(&name);
    (2..)
        .map(|i| {
            path.with_file_name(if ext.is_empty() {
                format!("{stem} ({i})")
            } else {
                format!("{stem} ({i}).{ext}")
            })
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

/// One line in the language of the program. The code lets the user look for more.
pub fn describe(e: &io::Error) -> String {
    if let Some(p) = commander_ssh::problem(e) {
        return fs::explain(p);
    }
    // A text of our own is more exact than the kind.
    let text = if e.get_ref().is_some() { None } else { usual(e).map(tr) };
    let text = text.unwrap_or_else(|| told(e));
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
        Job::Copy { sources, dest, rename, exists, moving } => {
            ctx.set_exists(exists);
            copy_all(ctx, sources, &dest, rename.as_deref(), moving)
        }
        Job::Delete { paths, mode } => {
            let res = delete_all(ctx, &paths, mode);
            let [wiped, names, skipped] = [0, 1, 2].map(|i| ctx.shared.wiped[i].load(Ordering::Relaxed));
            if names + skipped > 0 {
                let what = [("Wiped", wiped), ("Only the name deleted", names), ("Skipped", skipped)];
                ctx.note(what.map(|(s, n)| format!("{}: {n}", tr(s))).join(", "));
            }
            res
        }
        Job::Extract { file, base, picks, dest, exists } => {
            ctx.set_exists(exists);
            archive::extract(ctx, &file, &base, &picks, &dest)
        }
        Job::Pack { sources, target, prefix, options, moving } => {
            archive::pack(ctx, &sources, &target, &prefix, &options)?;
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
        Job::DeleteInArchive { file, picks } => archive::delete(ctx, &file, &picks),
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
        Job::Sync(steps) => sync(ctx, steps),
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
                fs::child(dest, &crate::mask::apply_rename_mask(&fs::show_name(name), mask))
            }
            None => dest.join(fs::fitting_name(name, dest)),
        };
        if let Some(e) = refuse(&src, &to, moving) {
            ctx.fail(&src, &e);
            continue;
        }
        todo.push((src, to));
    }
    if todo.is_empty() {
        return Ok(());
    }
    // On the same volume a move is a rename, and the files need not be counted.
    let at_once: Vec<bool> = todo
        .iter()
        .map(|(src, to)| moving && (fs::symlink_metadata(to).is_err() || fsutil::same_file(src, to)))
        .collect();
    let mut found = Found::default();
    ctx.phase(Phase::Scanning);
    for ((src, _), at_once) in todo.iter().zip(&at_once) {
        if *at_once {
            find_links(ctx, src, &mut found.links)?;
        } else {
            scan(ctx, src, &mut found)?;
        }
    }
    let plan = Plan::new(std::mem::take(&mut found.links), todo.clone());
    // The questions that are known already come before the first change.
    for (src, to) in &todo {
        foresee(ctx, src, to)?;
    }
    let keep = ask_links(ctx, &plan, dest, moving, at_once.contains(&false))?;
    let _ = ctx.shared.links.set(plan);
    let old: Vec<PathBuf> = todo.iter().map(|t| t.0.clone()).collect();
    let res = copy_found(ctx, todo.into_iter().zip(at_once).collect(), found, dest, moving);
    mend_links(ctx, moving, keep, res.is_err());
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
    ctx.set_totals(found.files, bytes);
    while let Some(free) = fsutil::free_space(dest).filter(|f| *f < bytes) {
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

fn rename_all(ctx: &mut Ctx, pairs: Vec<(PathBuf, PathBuf)>) -> Result<(), Cancelled> {
    let mut found = Vec::new();
    for (from, _) in &pairs {
        find_links(ctx, from, &mut found)?;
    }
    let plan = Plan::new(found, pairs.clone());
    if let Some(dir) = pairs.first().and_then(|p| fs::parent(&p.1)) {
        ask_links(ctx, &plan, dir, true, false)?;
    }
    ctx.set_totals(pairs.len() as u64, 0);
    if let Err((path, e)) = rename::all(&pairs) {
        ctx.fail(&path, &e);
        return Ok(());
    }
    for (from, to) in &pairs {
        plan.place_all(from, to);
        ctx.finish_file();
    }
    let _ = ctx.shared.links.set(plan);
    mend_links(ctx, true, false, false);
    Ok(())
}

/// Finds the links that are in the way of folders and asks about them. What is said
/// then holds in [`enter`], too.
fn foresee(ctx: &mut Ctx, src: &Path, to: &Path) -> Result<(), Cancelled> {
    ctx.check()?;
    let folder = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| is_real_dir(&m));
    if !folder(src) || !(folder(to) || fsutil::is_link(to)) {
        return Ok(());
    }
    let Some(to) = enter(ctx, src, to, true)?.filter(|t| folder(t)) else { return Ok(()) };
    let Ok(items) = fs::read_dir(src) else { return Ok(()) };
    for i in items.flatten() {
        if i.metadata().is_ok_and(|m| is_real_dir(&m)) {
            foresee(ctx, &i.path(), &to.join(fs::fitting_name(&i.file_name(), &to)))?;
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
        return if renames { None } else { bad("The source and the target are the same file") };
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
    let Some(meta) = ctx.attempt_io(src, || fs::symlink_metadata(src))? else {
        return Folder::done(ctx, folder, false);
    };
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
    let Some(to) = &enter(ctx, src, to, false)? else { return Folder::done(ctx, up, false) };
    let made = ctx.attempt_io(to, || match fs::create_dir(to) {
        Err(_) if fs::is_dir(to) => Ok(false),
        r => r.map(|()| true),
    })?;
    let Some(created) = made else { return Folder::done(ctx, up, false) };
    ctx.placed(src, to);
    let Some(items) = ctx.attempt_io(src, || list(src))? else {
        return Folder::done(ctx, up, false);
    };
    let (from, target) = (src.to_path_buf(), to.to_path_buf());
    let folder = Folder::new(up, move |ctx, complete| {
        if created {
            let _ = fsutil::copy_attributes(&from, &target, &meta);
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

/// Where the contents of a folder go. If a link to another folder has its name, they
/// would get there; only the user can allow that. `None` means skipped. If it is
/// `early`, the answers are only remembered.
fn enter(ctx: &mut Ctx, src: &Path, to: &Path, early: bool) -> Result<Option<PathBuf>, Cancelled> {
    let mut to = to.to_path_buf();
    loop {
        if !fsutil::is_link(&to) {
            return Ok(Some(to));
        }
        let target = match fsutil::real_place(&to) {
            Ok(t) if fs::is_dir(&t) => t,
            _ if early => return Ok(None),
            _ => {
                let e = io::Error::new(io::ErrorKind::AlreadyExists, tr("A link with this name already exists"));
                ctx.fail(&to, &e);
                return Ok(None);
            }
        };
        let q = Question::FolderLink { source: src.to_path_buf(), path: to.clone(), target: target.clone() };
        // What was said about another target does not count.
        let known = lock(&ctx.shared.decided).get(&to).filter(|d| d.0 == target).map(|d| d.1.clone());
        let answer = match known {
            None => ctx.ask_unless(q, |r| r.skip_linked)?,
            known => known,
        };
        if let Some(a) = answer.as_ref().filter(|_| early) {
            lock(&ctx.shared.decided).insert(to.clone(), (target.clone(), a.clone()));
        }
        match answer {
            Some(Answer::Contents) => {
                // It may lead to another place by now. From here on the files go
                // to the folder that has been shown, not through the link.
                if fsutil::real_place(&to).ok().as_ref() != Some(&target) {
                    continue;
                }
                if fsutil::is_inside(&target, src) {
                    if early {
                        return Ok(None);
                    }
                    let e = io::Error::new(io::ErrorKind::InvalidInput, tr("A directory cannot be placed inside itself"));
                    ctx.fail(src, &e);
                    return Ok(None);
                }
                return Ok(Some(target));
            }
            Some(Answer::Rename(name)) => {
                if !name.is_empty() && !name.contains(['/', '\\']) {
                    to = fs::child(fs::parent(&to).unwrap_or(Path::new("")), &name);
                }
            }
            _ => {
                if !early {
                    ctx.omit("Skipped, a link has this name", &to);
                }
                return Ok(None);
            }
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

fn copy_link(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool) -> Result<Linked, Cancelled> {
    ctx.start_file(src, to, 0);
    let to = match ctx.resolve_exists(src, 0, None, to.to_path_buf())? {
        ExistsChoice::Write(p, _) => p,
        _ => {
            ctx.skip_file(0);
            return Ok(Linked::Done(false));
        }
    };
    let (_taken, _) = busy::take(ctx, &to)?;
    loop {
        let e = match put_link(src, &to, moving) {
            Ok(()) => break,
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
    ctx.finish_file();
    ctx.placed(src, &to);
    let gone = !moving || ctx.attempt_io(src, || match fs::symlink_metadata(src) {
        Ok(_) => fsutil::remove_file(src),
        Err(_) => Ok(()),
    })?.is_some();
    if moving && gone {
        ctx.moved(&to);
    }
    Ok(Linked::Done(gone))
}

/// What is at `to` goes only when the new link is ready.
fn put_link(src: &Path, to: &Path, moving: bool) -> io::Result<()> {
    #[cfg(test)]
    fsutil::tests::may_link(to)?;
    if moving && fs::rename(src, to).is_ok() {
        return Ok(());
    }
    if fs::symlink_metadata(to).is_err() {
        return fsutil::copy_link(src, to);
    }
    let new = fsutil::aside(to);
    fsutil::copy_link(src, &new)?;
    fsutil::replace(&new, to).inspect_err(|_| {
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
    let size = meta.len();
    let (to, seen, append, taken) = loop {
        let choice = ctx.resolve_exists(src, size, meta.modified().ok(), to.to_path_buf())?;
        let (path, seen, append) = match choice {
            ExistsChoice::Write(p, seen) => (p, seen, false),
            ExistsChoice::Append(p) => (p, None, true),
            ExistsChoice::Skip => {
                ctx.skip_file(size);
                return Folder::done(ctx, folder, false);
            }
        };
        // Another file has got the name a moment ago, maybe in another operation.
        let (taken, waited) = busy::take(ctx, &path)?;
        if !waited && (append || Stamp::of(&path) == seen) {
            break (path, seen, append, taken);
        }
    };
    if fsutil::same_file(src, &to) {
        let e = io::Error::new(
            io::ErrorKind::InvalidInput,
            tr("The source and the target are the same file"),
        );
        ctx.fail(src, &e);
        ctx.skip_file(size);
        return Folder::done(ctx, folder, false);
    }
    // The file system changes one name after the other; several threads would only
    // be in the way of each other. Another computer is asked by the crew.
    if moving && !append && crew.renames.get() && !fs::is_remote(src) && !fs::is_remote(&to) {
        match fs::rename(src, &to) {
            Ok(()) => {
                ctx.start_file(src, &to, size);
                ctx.add_bytes(size);
                ctx.finish_file();
                ctx.placed(src, &to);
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

/// The old file stays until the new one is complete.
fn copy_file(
    ctx: &mut Ctx,
    src: &Path,
    to: &Path,
    seen: Option<Stamp>,
    moving: bool,
    meta: &fs::Metadata,
) -> Result<bool, Cancelled> {
    let size = meta.len();
    ctx.start_file(src, to, size);
    let mut before = None;
    let done = ctx.attempt(src, |ctx| {
        ctx.restart_file();
        before = Stamp::of(src);
        if moving && fs::is_remote(src) && Stamp::of(to) == seen && fs::rename(src, to).is_ok() {
            ctx.add_bytes(size);
            return Ok(None);
        }
        if seen.is_none() {
            match fsutil::copy_new(ctx, src, to, meta) {
                // Something has appeared there. It will be asked about.
                Err(PumpError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => {}
                r => return r.map(|()| None),
            }
        } else {
            fsutil::check_replace(to).map_err(PumpError::Io)?;
        }
        let new = fsutil::aside(to);
        fsutil::copy_new(ctx, src, &new, meta)?;
        Ok(Some(new))
    })?;
    let settled = match done {
        None => None,
        Some(None) => Some(to.to_path_buf()),
        Some(Some(new)) => ctx.settle(src, (size, meta.modified().ok()), &new, to, seen)?,
    };
    let Some(to) = settled else {
        ctx.restart_file();
        ctx.skip_file(size);
        return Ok(false);
    };
    ctx.finish_file();
    ctx.placed(src, &to);
    if !moving {
        return Ok(true);
    }
    // What has been written to it since then is only there.
    if Stamp::of(src).is_some_and(|now| Some(now) != before) {
        let e = io::Error::other(tr("The file has changed while it was copied, so the original stays"));
        ctx.fail(src, &e);
        return Ok(false);
    }
    remove_moved(ctx, src, &to)
}

fn append_copy(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool, meta: &fs::Metadata) -> Result<bool, Cancelled> {
    ctx.start_file(src, to, meta.len());
    let done = ctx.attempt(src, |ctx| {
        ctx.restart_file();
        append_file(ctx, src, to)
    })?;
    if done.is_none() {
        ctx.skip_file(meta.len());
        return Ok(false);
    }
    ctx.finish_file();
    if moving { remove_moved(ctx, src, to) } else { Ok(true) }
}

fn remove_moved(ctx: &mut Ctx, src: &Path, to: &Path) -> Result<bool, Cancelled> {
    let gone = fs::symlink_metadata(src).is_err() || ctx.attempt_io(src, || fsutil::remove_file(src))?.is_some();
    if gone {
        ctx.moved(to);
    }
    Ok(gone)
}

fn append_file(ctx: &mut Ctx, src: &Path, to: &Path) -> Result<(), PumpError> {
    let mut from = File::open(src).map_err(PumpError::Io)?;
    let mut out = fs::OpenOptions::new().append(true).open(to).map_err(PumpError::Io)?;
    let before = out.metadata().map_err(PumpError::Io)?.len();
    let res = ctx.pump(&mut from, &mut out).and_then(|()| out.flush().map_err(PumpError::Io));
    if res.is_err() {
        let _ = out.set_len(before);
    }
    res
}

fn fixed() -> io::Error {
    let text = "A computer, a shared folder or the storage of a device cannot be deleted or moved";
    io::Error::new(io::ErrorKind::Unsupported, tr(text))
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
            ctx.attempt_io(p, || trash::delete(p).map_err(|e| io::Error::other(e.to_string())))?;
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
        let done = ctx.attempt_io(path, || fsutil::remove_file(path))?;
        ctx.finish_file();
        return Ok(done.is_some());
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
        fs::create_dir_all(dest).map_err(io)?;
        let mut crc = crc32fast::Hasher::new();
        for n in 1..=size.div_ceil(part) {
            let path = part_name(&base, n);
            let len = part.min(size - (n - 1) * part);
            ctx.start_file(file, &path, len);
            // create_new: never overwrite somebody's files silently.
            let mut out =
                fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(io)?;
            made.push(path);
            let mut data = HashRead { inner: (&mut src).take(len), crc: &mut crc };
            ctx.pump(&mut data, &mut out)?;
            out.flush().map_err(io)?;
            ctx.finish_file();
        }
        let text = format!(
            "filename={}\r\nsize={size}\r\ncrc32={:08X}\r\n",
            name.to_string_lossy(),
            crc.finalize()
        );
        let mut crc_path = base.clone().into_os_string();
        crc_path.push(".crc");
        fs::write(crc_path, text).map_err(io)
    })();
    if let Err(e) = res {
        for p in made {
            let _ = fs::remove_file(p);
        }
        return match e {
            PumpError::Cancelled => Err(Cancelled),
            PumpError::Io(e) => {
                ctx.fail(file, &e);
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
        let mut out = fs::OpenOptions::new().write(true).create_new(true).open(&new).map_err(io)?;
        let mut crc = crc32fast::Hasher::new();
        for p in &parts {
            let f = File::open(p).map_err(io)?;
            ctx.start_file(p, target, f.metadata().map_err(io)?.len());
            ctx.pump(&mut HashRead { inner: f, crc: &mut crc }, &mut out)?;
            ctx.finish_file();
        }
        out.flush().map_err(io)?;
        if expected.is_some_and(|e| e != crc.finalize()) {
            return wrong(io::ErrorKind::InvalidData, tr("The checksum does not match, the parts are damaged"));
        }
        Ok(expected.is_some())
    })();
    match res {
        Ok(verified) => {
            // Only what is complete gets the name.
            if ctx.settle(first, (total, None), &new, target, None)?.is_some() && !verified {
                ctx.note(tr("The result is not verified: there is no .crc file with a checksum. A missing last part cannot be noticed."));
            }
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&new);
            match e {
                PumpError::Cancelled => Err(Cancelled),
                PumpError::Io(e) => {
                    ctx.fail(first, &e);
                    Ok(())
                }
            }
        }
    }
}

fn sync(ctx: &mut Ctx, steps: Vec<SyncStep>) -> Result<(), Cancelled> {
    // The user has already confirmed each pair.
    ctx.set_exists(Exists::Overwrite);
    let mut found = Found::default();
    // The compared folders, for links that lead from one place in them to another.
    let mut roots: Vec<links::Root> = Vec::new();
    for s in &steps {
        let SyncStep::Copy { from, to, root } = s else { continue };
        scan(ctx, from, &mut found)?;
        let depth = links::under(to, root).map(|rest| rest.components().count());
        if let Some(top) = depth.and_then(|n| from.ancestors().nth(n)) {
            if roots.last().is_none_or(|r| r.0 != top) && !roots.iter().any(|r| r.0 == top) {
                roots.push((top.to_path_buf(), root.clone()));
            }
        }
    }
    let mut plan = Plan::new(std::mem::take(&mut found.links), roots);
    plan.mirror = true;
    let keep = ask_links(ctx, &plan, Path::new(""), false, true)?;
    let _ = ctx.shared.links.set(plan);
    ctx.set_totals(found.files, found.bytes);
    let res = sync_steps(ctx, &steps);
    mend_links(ctx, false, keep, res.is_err());
    res
}

fn sync_steps(ctx: &mut Ctx, steps: &[SyncStep]) -> Result<(), Cancelled> {
    // A folder may have to go before a file with its name comes.
    let is_copy = |s: &SyncStep| matches!(s, SyncStep::Copy { .. });
    for part in steps.chunk_by(|a, b| is_copy(a) == is_copy(b)) {
        let places = part.iter().flat_map(|s| match s {
            SyncStep::Copy { from, to, .. } => vec![&**from, &**to],
            SyncStep::Delete { path, .. } => vec![&**path],
        });
        with_crew(ctx, threads_for(places), |ctx, crew| {
            for s in part {
                match s {
                    SyncStep::Copy { from, to, root } => {
                        if leaves(ctx, root, to) {
                            continue;
                        }
                        if let Some(dir) = to.parent() {
                            if ctx.attempt_io(dir, || fs::create_dir_all(dir))?.is_none() {
                                continue;
                            }
                        }
                        copy_item(ctx, crew, from, to, false, None)?;
                    }
                    SyncStep::Delete { path, root } => {
                        if !leaves(ctx, root, path) {
                            delete_item(ctx, crew, path, false, None)?;
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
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
        Ok(())
    })?;
    ctx.finish_file();
    Ok(())
}

/// Only the contents, into a new file. Nothing is left of it after a failure.
pub(crate) fn copy_streams(ctx: &mut Ctx, src: &Path, to: &Path) -> Result<(), PumpError> {
    let mut from = File::open(src).map_err(PumpError::Io)?;
    let mut out = fs::OpenOptions::new().write(true).create_new(true).open(to).map_err(PumpError::Io)?;
    let done = out.expect(&from).map_err(PumpError::Io).and_then(|()| {
        ctx.pump(&mut from, &mut out)?;
        // The errors of the last parts come only now.
        out.flush().map_err(PumpError::Io)
    });
    drop(out);
    if done.is_err() {
        let _ = fs::remove_file(to);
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
            let op = Op::spawn(Job::Copy { sources: vec![p("s")], dest: p(dest), rename: None, exists: Exists::Ask, moving });
            loop {
                let s = op.snapshot();
                match s.question {
                    Some(q) => {
                        assert!(matches!(&q, Question::Link { target, .. } if *target == p("out")), "{q:?}");
                        assert!(q.buttons().iter().any(|b| b.1 == Answer::Contents));
                        op.answer(Answer::Contents);
                        while op.snapshot().question.is_some() {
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
        let moved = Job::Copy { sources: vec![p("s")], dest: p("no-links-here"), rename: None, exists: Exists::Ask, moving: true };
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
            Job::Copy { sources: vec![from], dest, rename: None, exists: Exists::Ask, moving }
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
        time("move", Job::Copy { sources, dest: second.clone(), rename: None, exists: Exists::Ask, moving: true });
        assert!(!work.join("a").join(name).exists());
        same(&from, &second.join(name));
        time("delete", Job::Delete { paths: std::iter::once(work.clone()).chain(other).collect(), mode: DeleteMode::Permanent });
        assert!(!work.exists() && from.exists());
    }
}
