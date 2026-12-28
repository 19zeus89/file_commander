//! Long file operations. Each one runs on its own thread; the interface polls
//! [`Op::snapshot`] and answers questions with [`Op::answer`].

use crate::archive::{self, PackOptions};
use crate::format::{date_seconds, grouped};
use crate::{checksum, fsutil, tr};
use std::collections::VecDeque;
use crate::fs::{self, File};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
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
    Password { file: PathBuf },
}

impl Question {
    pub fn title(&self) -> String {
        match self {
            Question::FileExists { .. } => tr("The file already exists"),
            Question::Error { .. } => tr("Error"),
            Question::NoSpace { .. } => tr("Not enough free space"),
            Question::Password { .. } => tr("Password required"),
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
            Question::Password { file } => fs::show(&file),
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
}

impl Progress {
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
    Copy { from: PathBuf, to: PathBuf },
    Delete(PathBuf),
}

/// Changes of attributes; `None` leaves the value alone.
#[derive(Clone, Debug, Default)]
pub struct AttrChange {
    /// Bits to set and to clear: Windows attributes or Unix mode bits.
    pub set: u32,
    pub clear: u32,
    pub modified: Option<SystemTime>,
    pub recursive: bool,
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
            }),
            answer: Mutex::new(None),
            wake: Condvar::new(),
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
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
            let mut ctx = Ctx {
                shared,
                exists: Exists::Ask,
                skip_errors: false,
                mark: (Instant::now(), 0),
            };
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
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
    Write(PathBuf),
    Append(PathBuf),
    Skip,
}

/// State of a running operation, seen from its own thread.
pub struct Ctx {
    shared: Arc<Shared>,
    exists: Exists,
    skip_errors: bool,
    /// When and at how many bytes the speed was measured last.
    mark: (Instant, u64),
}

impl Ctx {
    fn state(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn phase(&self, p: Phase) {
        self.state().phase = p;
    }

    /// Stops on cancel and sleeps while paused.
    pub fn check(&mut self) -> Result<(), Cancelled> {
        if self.shared.cancel.load(Ordering::Relaxed) {
            return Err(Cancelled);
        }
        if self.shared.paused.load(Ordering::Relaxed) {
            let before = std::mem::replace(&mut self.state().phase, Phase::Paused);
            let mut guard = self.shared.answer.lock().unwrap();
            while self.shared.paused.load(Ordering::SeqCst)
                && !self.shared.cancel.load(Ordering::SeqCst)
            {
                guard = self.shared.wake.wait_timeout(guard, Duration::from_millis(200)).unwrap().0;
            }
            drop(guard);
            self.phase(before);
            let done = self.state().bytes_done;
            self.mark = (Instant::now(), done);
            return self.check();
        }
        Ok(())
    }

    pub fn ask(&mut self, q: Question) -> Result<Answer, Cancelled> {
        *self.shared.answer.lock().unwrap() = None;
        let before = {
            let mut s = self.state();
            s.question = Some(q);
            std::mem::replace(&mut s.phase, Phase::Waiting)
        };
        let mut guard = self.shared.answer.lock().unwrap();
        let answer = loop {
            if self.shared.cancel.load(Ordering::SeqCst) {
                break Answer::Cancel;
            }
            if let Some(a) = guard.take() {
                break a;
            }
            guard = self.shared.wake.wait(guard).unwrap();
        };
        drop(guard);
        let mut s = self.state();
        s.question = None;
        s.phase = before;
        let done = s.bytes_done;
        drop(s);
        self.mark = (Instant::now(), done);
        if answer == Answer::Cancel { Err(Cancelled) } else { Ok(answer) }
    }

    pub fn ask_password(&mut self, file: &Path) -> Result<String, Cancelled> {
        match self.ask(Question::Password { file: file.to_path_buf() })? {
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
        let mut s = self.state();
        s.phase = Phase::Running;
        s.source = fs::show(&from);
        s.target = fs::show(&to);
        s.file_total = size;
        s.file_done = 0;
    }

    pub fn finish_file(&mut self) {
        self.state().files_done += 1;
    }

    /// The file will not be processed, so it no longer counts.
    pub fn skip_file(&mut self, size: u64) {
        let mut s = self.state();
        s.files_total = s.files_total.saturating_sub(1);
        s.bytes_total = s.bytes_total.saturating_sub(size);
    }

    pub fn add_bytes(&mut self, n: u64) {
        let (since, at) = self.mark;
        let mut s = self.state();
        s.bytes_done += n;
        s.file_done += n;
        let elapsed = since.elapsed().as_secs_f64();
        if elapsed >= 0.5 {
            let now = (s.bytes_done - at.min(s.bytes_done)) as f64 / elapsed;
            s.speed = if s.speed == 0.0 { now } else { s.speed * 0.6 + now * 0.4 };
            let done = s.bytes_done;
            drop(s);
            self.mark = (Instant::now(), done);
        }
    }

    pub fn fail(&mut self, path: &Path, e: &io::Error) {
        let text = format!("{}: {}", fs::show(&path), describe(e));
        self.state().errors.push(text);
    }

    pub fn note(&mut self, text: String) {
        self.state().notes.push(text);
    }

    pub fn report(&mut self, text: String) {
        self.state().report = Some(text);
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
            if !self.skip_errors {
                let q = Question::Error { path: path.to_path_buf(), message: describe(&e) };
                match self.ask(q)? {
                    Answer::Retry => continue,
                    Answer::SkipAll => self.skip_errors = true,
                    _ => {}
                }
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
                return Ok(ExistsChoice::Write(target));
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
            let mut policy = self.exists;
            if policy == Exists::Ask {
                let source = FileInfo { path: source.to_path_buf(), size, modified };
                let q = Question::FileExists { source, target: old.clone() };
                match self.ask(q)? {
                    Answer::Exists(p, all) => {
                        if all {
                            self.exists = p;
                        }
                        policy = p;
                    }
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
            let write = match policy {
                Exists::Overwrite => true,
                Exists::OverwriteOlder => modified > old.modified,
                Exists::OverwriteSmaller => size > old.size,
                Exists::OverwriteLarger => size < old.size,
                Exists::AutoRename => {
                    target = free_name(&target);
                    true
                }
                Exists::Ask | Exists::Skip => false,
            };
            return Ok(if write { ExistsChoice::Write(target) } else { ExistsChoice::Skip });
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

/// Strips Rust's "(os error 5)" tail.
pub fn describe(e: &io::Error) -> String {
    if let Some(p) = commander_ssh::problem(e) {
        return fs::explain(p);
    }
    let s = e.to_string();
    match s.rfind(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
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
            ctx.exists = exists;
            copy_all(ctx, sources, &dest, rename.as_deref(), moving)
        }
        Job::Delete { paths, mode } => delete_all(ctx, &paths, mode),
        Job::Extract { file, base, picks, dest, exists } => {
            ctx.exists = exists;
            archive::extract(ctx, &file, &base, &picks, &dest)
        }
        Job::Pack { sources, target, prefix, options, moving } => {
            archive::pack(ctx, &sources, &target, &prefix, &options)?;
            // Never delete the originals unless every file got in.
            if moving && ctx.state().errors.is_empty() {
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
                let (mut files, mut bytes) = (0, 0);
                scan(ctx, &p, &mut files, &mut bytes)?;
                let mut state = ctx.state();
                state.files_done += files;
                state.sizes.push((p, bytes));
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
    }
}

fn is_real_dir(meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink()
}

fn scan(ctx: &mut Ctx, path: &Path, files: &mut u64, bytes: &mut u64) -> Result<(), Cancelled> {
    ctx.check()?;
    let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
    if is_real_dir(&meta) {
        if let Ok(items) = fs::read_dir(path) {
            for i in items.flatten() {
                scan(ctx, &i.path(), files, bytes)?;
            }
        }
    } else {
        *files += 1;
        *bytes += meta.len();
        let mut s = ctx.state();
        s.source = fs::show(&path);
    }
    Ok(())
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
        ctx.check()?;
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
        // On the same volume a move is a rename; no need to look inside.
        if moving && (fs::symlink_metadata(&to).is_err() || fsutil::same_file(&src, &to)) {
            ctx.start_file(&src, &to, 0);
            if fs::rename(&src, &to).is_ok() {
                ctx.finish_file();
                continue;
            }
        }
        todo.push((src, to));
    }
    if todo.is_empty() {
        return Ok(());
    }
    let (mut files, mut bytes) = (0, 0);
    ctx.phase(Phase::Scanning);
    for (src, _) in &todo {
        scan(ctx, src, &mut files, &mut bytes)?;
    }
    ctx.set_totals(files, bytes);
    while let Some(free) = fsutil::free_space(dest).filter(|f| *f < bytes) {
        if ctx.ask(Question::NoSpace { need: bytes, free })? != Answer::Retry {
            break;
        }
    }
    for (src, to) in &todo {
        copy_item(ctx, src, to, moving)?;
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
    if fs::is_dir(src) && fsutil::is_inside(to, src) {
        return bad("A directory cannot be placed inside itself");
    }
    None
}

/// Returns whether the item was copied completely.
fn copy_item(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool) -> Result<bool, Cancelled> {
    ctx.check()?;
    let Some(meta) = ctx.attempt_io(src, || fs::symlink_metadata(src))? else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() {
        if fs::host(src) == fs::host(to) {
            return copy_link(ctx, src, to, moving);
        }
        // It would lead nowhere on another computer.
        return match fs::metadata(src) {
            Ok(meta) if meta.is_file() => copy_file(ctx, src, to, moving, &meta),
            _ => {
                ctx.note(format!("{}: {}", tr("Symbolic link skipped"), fs::show(src)));
                ctx.skip_file(0);
                Ok(false)
            }
        };
    }
    if meta.is_dir() {
        return copy_dir(ctx, src, to, moving, &meta);
    }
    copy_file(ctx, src, to, moving, &meta)
}

fn copy_dir(
    ctx: &mut Ctx,
    src: &Path,
    to: &Path,
    moving: bool,
    meta: &fs::Metadata,
) -> Result<bool, Cancelled> {
    let made = ctx.attempt_io(to, || match fs::create_dir(to) {
        Err(_) if fs::is_dir(to) => Ok(false),
        r => r.map(|()| true),
    })?;
    let Some(created) = made else { return Ok(false) };
    let Some(items) = ctx.attempt_io(src, || {
        fs::read_dir(src)?.map(|i| i.map(|i| i.path())).collect::<io::Result<Vec<_>>>()
    })?
    else {
        return Ok(false);
    };
    let mut complete = true;
    for item in items {
        let target = to.join(fs::fitting_name(item.file_name().unwrap_or_default(), to));
        complete &= copy_item(ctx, &item, &target, moving)?;
    }
    if created {
        let _ = fsutil::copy_attributes(src, to, meta);
    }
    if moving && complete {
        complete = ctx.attempt_io(src, || fsutil::remove_dir(src))?.is_some();
    }
    Ok(complete)
}

fn copy_link(ctx: &mut Ctx, src: &Path, to: &Path, moving: bool) -> Result<bool, Cancelled> {
    ctx.start_file(src, to, 0);
    let to = match ctx.resolve_exists(src, 0, None, to.to_path_buf())? {
        ExistsChoice::Write(p) => p,
        _ => {
            ctx.skip_file(0);
            return Ok(false);
        }
    };
    let done = ctx.attempt_io(src, || {
        if fs::symlink_metadata(&to).is_ok() {
            fsutil::remove_file(&to)?;
        }
        if moving && fs::rename(src, &to).is_ok() {
            return Ok(());
        }
        let target = fs::read_link(src)?;
        fs::symlink(&target, &to, fs::is_dir(src))?;
        if moving { fsutil::remove_file(src) } else { Ok(()) }
    })?;
    ctx.finish_file();
    Ok(done.is_some())
}

fn copy_file(
    ctx: &mut Ctx,
    src: &Path,
    to: &Path,
    moving: bool,
    meta: &fs::Metadata,
) -> Result<bool, Cancelled> {
    let size = meta.len();
    ctx.start_file(src, to, size);
    let (to, append) =
        match ctx.resolve_exists(src, size, meta.modified().ok(), to.to_path_buf())? {
            ExistsChoice::Write(p) => (p, false),
            ExistsChoice::Append(p) => (p, true),
            ExistsChoice::Skip => {
                ctx.skip_file(size);
                return Ok(false);
            }
        };
    if fsutil::same_file(src, &to) {
        let e = io::Error::new(
            io::ErrorKind::InvalidInput,
            tr("The source and the target are the same file"),
        );
        ctx.fail(src, &e);
        ctx.skip_file(size);
        return Ok(false);
    }
    let done = ctx.attempt(src, |ctx| {
        // A retry starts from the beginning.
        let already = {
            let mut s = ctx.state();
            s.bytes_done -= s.file_done.min(s.bytes_done);
            s.file_done = 0;
            s.bytes_done
        };
        ctx.mark = (Instant::now(), already);
        if append {
            return append_file(ctx, src, &to);
        }
        if moving && fs::rename(src, &to).is_ok() {
            ctx.add_bytes(size);
            return Ok(());
        }
        fsutil::make_writable(&to);
        fsutil::copy_data(ctx, src, &to, meta)
    })?;
    if done.is_none() {
        ctx.skip_file(size);
        return Ok(false);
    }
    ctx.finish_file();
    if moving && fs::symlink_metadata(src).is_ok() {
        return Ok(ctx.attempt_io(src, || fsutil::remove_file(src))?.is_some());
    }
    Ok(true)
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
        for p in paths {
            ctx.check()?;
            ctx.start_file(p, Path::new(""), 0);
            ctx.attempt_io(p, || trash::delete(p).map_err(|e| io::Error::other(e.to_string())))?;
            ctx.finish_file();
        }
        return Ok(());
    }
    let (mut files, mut bytes) = (0, 0);
    for p in paths {
        scan(ctx, p, &mut files, &mut bytes)?;
    }
    ctx.set_totals(files, if mode == DeleteMode::Wipe { bytes } else { 0 });
    for p in paths {
        delete_item(ctx, p, mode)?;
    }
    Ok(())
}

fn delete_item(ctx: &mut Ctx, path: &Path, mode: DeleteMode) -> Result<bool, Cancelled> {
    ctx.check()?;
    let Some(meta) = ctx.attempt_io(path, || fs::symlink_metadata(path))? else {
        return Ok(false);
    };
    // Links are removed themselves, their targets stay.
    if !is_real_dir(&meta) {
        ctx.start_file(path, Path::new(""), meta.len());
        let done = ctx.attempt(path, |ctx| {
            if mode == DeleteMode::Wipe && meta.is_file() {
                return wipe(ctx, path, meta.len());
            }
            fsutil::remove_file(path).map_err(PumpError::Io)
        })?;
        ctx.finish_file();
        return Ok(done.is_some());
    }
    let Some(items) = ctx.attempt_io(path, || {
        fs::read_dir(path)?.map(|i| i.map(|i| i.path())).collect::<io::Result<Vec<_>>>()
    })?
    else {
        return Ok(false);
    };
    let mut empty = true;
    for i in items {
        empty &= delete_item(ctx, &i, mode)?;
    }
    if !empty {
        return Ok(false);
    }
    Ok(ctx.attempt_io(path, || fsutil::remove_dir(path))?.is_some())
}

fn wipe(ctx: &mut Ctx, path: &Path, size: u64) -> Result<(), PumpError> {
    fsutil::make_writable(path);
    let io = PumpError::Io;
    let mut f = fs::OpenOptions::new().write(true).open(path).map_err(io)?;
    ctx.pump(&mut Noise::new().take(size), &mut f)?;
    f.sync_all().map_err(io)?;
    f.set_len(0).map_err(io)?;
    drop(f);
    // The name can be sensitive as well.
    let anon = free_name(&path.with_file_name("0"));
    let last = if fs::rename(path, &anon).is_ok() { anon.as_path() } else { path };
    fsutil::remove_file(last).map_err(io)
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

fn combine(ctx: &mut Ctx, first: &Path, target: &Path) -> Result<(), Cancelled> {
    let base = first.with_extension("");
    let parts: Vec<PathBuf> =
        (1..).map(|n| part_name(&base, n)).take_while(|p| fs::is_file(p)).collect();
    let total = parts.iter().filter_map(|p| fs::metadata(p).ok()).map(|m| m.len()).sum();
    ctx.set_totals(parts.len() as u64, total);
    let mut created = false;
    let res = (|| -> Result<(), PumpError> {
        let io = PumpError::Io;
        if parts.is_empty() {
            return Err(io(io::Error::new(
                io::ErrorKind::NotFound,
                tr("Select the first part (.001)"),
            )));
        }
        let mut out =
            fs::OpenOptions::new().write(true).create_new(true).open(target).map_err(io)?;
        created = true;
        let mut crc = crc32fast::Hasher::new();
        for p in &parts {
            let f = File::open(p).map_err(io)?;
            ctx.start_file(p, target, f.metadata().map_err(io)?.len());
            ctx.pump(&mut HashRead { inner: f, crc: &mut crc }, &mut out)?;
            ctx.finish_file();
        }
        out.flush().map_err(io)?;
        let mut crc_path = base.clone().into_os_string();
        crc_path.push(".crc");
        let expected = fs::read_to_string(crc_path).ok().and_then(|t| {
            let line = t.lines().find_map(|l| l.strip_prefix("crc32=").map(str::to_string))?;
            u32::from_str_radix(line.trim(), 16).ok()
        });
        match expected {
            Some(e) if e != crc.finalize() => Err(io(io::Error::new(
                io::ErrorKind::InvalidData,
                tr("The checksum does not match, the parts are damaged"),
            ))),
            _ => Ok(()),
        }
    })();
    match res {
        Ok(()) => Ok(()),
        Err(e) => {
            if created {
                let _ = fs::remove_file(target);
            }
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
    ctx.exists = Exists::Overwrite;
    let (mut files, mut bytes) = (0, 0);
    for s in &steps {
        if let SyncStep::Copy { from, .. } = s {
            scan(ctx, from, &mut files, &mut bytes)?;
        }
    }
    ctx.set_totals(files, bytes);
    for s in steps {
        match s {
            SyncStep::Copy { from, to } => {
                if let Some(dir) = to.parent() {
                    if ctx.attempt_io(dir, || fs::create_dir_all(dir))?.is_none() {
                        continue;
                    }
                }
                copy_item(ctx, &from, &to, false)?;
            }
            SyncStep::Delete(p) => {
                delete_item(ctx, &p, DeleteMode::Permanent)?;
            }
        }
    }
    Ok(())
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
    ctx.start_file(path, Path::new(""), 0);
    ctx.attempt_io(path, || {
        // Setting the time first: it fails on files that become read-only.
        if let Some(t) = change.modified {
            fsutil::make_writable(path);
            fs::set_modified(path, t)?;
        }
        let old = crate::entry::raw_attrs(&meta);
        let new = (old | change.set) & !change.clear;
        if new != old || change.modified.is_some() {
            fsutil::set_attrs(path, new)?;
        }
        Ok(())
    })?;
    ctx.finish_file();
    Ok(())
}

/// Only the contents; what has been written stays after a failure.
pub(crate) fn copy_streams(ctx: &mut Ctx, src: &Path, to: &Path) -> Result<(), PumpError> {
    let mut from = File::open(src).map_err(PumpError::Io)?;
    let mut out = File::create(to).map_err(PumpError::Io)?;
    out.expect(&from).map_err(PumpError::Io)?;
    ctx.pump(&mut from, &mut out)?;
    // The errors of the last parts come only now.
    out.flush().map_err(PumpError::Io)
}
