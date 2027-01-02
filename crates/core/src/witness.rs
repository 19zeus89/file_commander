//! Notices that somebody changes a file while a question about it is open, also where
//! the file system does not write down when that was: on FAT and exFAT, and on other
//! computers. New contents of the same size under the old date look like the old ones
//! there.

use crate::fs;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{BTreeSet, HashMap};
use std::hash::Hasher;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The contents are looked at in such pieces.
const PIECE: u64 = 256 << 10;
/// Larger files are not read as a whole, only so many pieces everywhere in them. And no
/// longer than this: the same is read once more in the end, when somebody waits.
const MOST: u64 = 128;
const LONGEST: Duration = Duration::from_secs(2);
/// The question waits so long for the first piece, which is the whole of most files. Only
/// what was read before a change can tell about it.
const FIRST: Duration = Duration::from_millis(300);

pub struct Witness {
    /// The system has told about a change.
    told: Option<Arc<AtomicBool>>,
    /// Keeps the system telling.
    _watcher: Option<Arc<Mutex<RecommendedWatcher>>>,
    /// It is one of many, so nobody waits for the system at each of them.
    hurries: bool,
    /// Or the contents are compared.
    read: Option<Pieces>,
}

impl std::fmt::Debug for Witness {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Witness({}, {})", if self.read.is_some() { "reads" } else { "is told" }, self.told())
    }
}

impl Witness {
    /// `size` is that of the file now. `None` if there is no way to know more.
    pub fn new(path: &Path, size: u64) -> Option<Witness> {
        // A phone gives a file only as a whole.
        if fs::is_phone(path) {
            return None;
        }
        if !is_far(path) {
            let told = Arc::new(AtomicBool::new(false));
            if let Ok(w) = watch(path, told.clone()) {
                return Some(Witness { told: Some(told), _watcher: Some(Arc::new(Mutex::new(w))), hurries: false, read: None });
            }
        }
        Some(Witness::reading(Pieces::new(path, size)))
    }

    fn reading(pieces: Pieces) -> Witness {
        Witness { told: None, _watcher: None, hurries: true, read: Some(pieces) }
    }

    /// The same for many files with their sizes. Those of other computers are read one after
    /// the other as long as nobody asks, so the last ones may stay without a witness.
    pub fn of_many(files: &[(PathBuf, u64)]) -> Vec<Option<Witness>> {
        let (mut far, mut near) = (Vec::new(), HashMap::new());
        let told: Vec<Arc<AtomicBool>> = files.iter().map(|_| Default::default()).collect();
        for (i, (path, _)) in files.iter().enumerate().filter(|f| !fs::is_phone(&f.1 .0)) {
            match is_far(path) {
                true => far.push(i),
                false => _ = near.insert(low(path), told[i].clone()),
            }
        }
        let watcher = (!near.is_empty()).then(|| watch_many(files, near).ok()).flatten().map(|w| Arc::new(Mutex::new(w)));
        let mut pieces: HashMap<usize, Pieces> = far.iter().map(|&i| (i, Pieces::idle(&files[i].0))).collect();
        let work: Vec<_> = far.iter().map(|i| (files[*i].clone(), pieces[i].stop.clone(), pieces[i].seen.clone())).collect();
        std::thread::spawn(move || {
            // The first piece is the whole of most files.
            for all in [false, true] {
                for ((path, size), stop, seen) in &work {
                    let places = places(*size).skip(all as usize).take(if all { usize::MAX } else { 1 });
                    read(path, places, stop, seen, || {});
                }
            }
        });
        let one = |(i, told): (usize, Arc<AtomicBool>)| match pieces.remove(&i) {
            Some(p) => Some(Witness::reading(p)),
            None if fs::is_phone(&files[i].0) => None,
            None => watcher.clone().map(|w| Witness { told: Some(told), _watcher: Some(w), hurries: true, read: None }),
        };
        told.into_iter().enumerate().map(one).collect()
    }

    /// Whether a change is known already. This takes no time.
    pub fn told(&self) -> bool {
        self.told.as_ref().is_some_and(|t| t.load(Ordering::SeqCst))
    }

    /// Whether the file has changed. This may read it, so it is for the last moment.
    pub fn changed(&self) -> bool {
        match &self.read {
            Some(r) => r.changed(),
            None => {
                // The system needs a moment to tell.
                if !self.hurries {
                    std::thread::sleep(Duration::from_millis(30));
                }
                self.told()
            }
        }
    }
}

/// Other computers do not always tell about changes.
fn is_far(path: &Path) -> bool {
    #[cfg(test)]
    if path.to_string_lossy().contains("like-far") {
        return true;
    }
    fs::is_remote(path) || crate::drives::is_network(path)
}

fn watch(path: &Path, told: Arc<AtomicBool>) -> notify::Result<RecommendedWatcher> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let own = name(path);
    let mut w = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let hit = match event {
            Ok(e) if matches!(e.kind, notify::EventKind::Access(_)) => false,
            // So many changes that the system has lost some.
            Ok(e) if e.need_rescan() => true,
            Ok(e) => e.paths.iter().any(|p| {
                // FAT may tell the short name.
                let short = || p.to_string_lossy().contains('~') && p.canonicalize().is_ok_and(|p| name(&p) == own);
                name(p) == own || short()
            }),
            Err(_) => true,
        };
        if hit {
            told.store(true, Ordering::SeqCst);
        }
    })?;
    w.watch(fs::parent(path).unwrap_or(path), RecursiveMode::NonRecursive)?;
    Ok(w)
}

/// One way to write a path.
fn low(path: &Path) -> String {
    path.components().collect::<PathBuf>().to_string_lossy().to_lowercase()
}

/// One watcher for files in many folders.
fn watch_many(files: &[(PathBuf, u64)], told: HashMap<String, Arc<AtomicBool>>) -> notify::Result<RecommendedWatcher> {
    let folders: BTreeSet<PathBuf> =
        files.iter().filter(|f| told.contains_key(&low(&f.0))).filter_map(|f| fs::parent(&f.0)).map(Path::to_path_buf).collect();
    let mut w = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let paths = match event {
            Ok(e) if matches!(e.kind, notify::EventKind::Access(_)) => return,
            Ok(e) if !e.need_rescan() => e.paths,
            // Some changes have been lost.
            _ => return told.values().for_each(|t| t.store(true, Ordering::SeqCst)),
        };
        for p in paths {
            // FAT may tell the short name.
            let long = || Some(p.parent()?.join(p.canonicalize().ok()?.file_name()?));
            if let Some(t) = told.get(&low(&p)).or_else(|| told.get(&low(&long()?))) {
                t.store(true, Ordering::SeqCst);
            }
        }
    })?;
    for f in folders {
        w.watch(&f, RecursiveMode::NonRecursive)?;
    }
    Ok(w)
}

/// macOS may tell a watcher also what has happened just before it began, like the making
/// of the file. The tests make their files a moment before.
#[cfg(test)]
pub fn settle() {
    if cfg!(target_os = "macos") {
        std::thread::sleep(Duration::from_millis(300));
    }
}

type Seen = Arc<Mutex<Vec<(u64, u64)>>>;

/// Notes what is at these places, until somebody wants it to stop.
fn read(path: &Path, places: impl Iterator<Item = u64>, stop: &AtomicBool, seen: &Seen, mut noted: impl FnMut()) {
    let mut places = places.peekable();
    if stop.load(Ordering::SeqCst) || places.peek().is_none() {
        return;
    }
    let Ok(mut f) = fs::File::open(path) else { return };
    let start = Instant::now();
    for at in places {
        if stop.load(Ordering::SeqCst) || start.elapsed() > LONGEST {
            return;
        }
        let Ok(sum) = piece(&mut f, at) else { return };
        seen.lock().unwrap_or_else(|e| e.into_inner()).push((at, sum));
        noted();
    }
}

/// Reads the file in the background as long as nobody asks, and the same pieces again
/// then.
struct Pieces {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    /// Where they are, and what stands for their contents.
    seen: Seen,
}

impl Pieces {
    fn idle(path: &Path) -> Pieces {
        Pieces { path: path.to_path_buf(), stop: Default::default(), seen: Default::default() }
    }

    fn new(path: &Path, size: u64) -> Pieces {
        let new = Pieces::idle(path);
        let (file, stop, seen) = (new.path.clone(), new.stop.clone(), new.seen.clone());
        let (first, begun) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut first = Some(first);
            read(&file, places(size), &stop, &seen, || _ = first.take());
        });
        // Nothing is sent, the other end goes when there is something.
        let _ = begun.recv_timeout(FIRST);
        new
    }

    fn changed(&self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        // What the reader gets now may be new already.
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // A file that could not be read before tells nothing now.
        if seen.is_empty() {
            return false;
        }
        let Ok(mut f) = fs::File::open(&self.path) else { return true };
        !seen.iter().all(|(at, sum)| piece(&mut f, *at).is_ok_and(|s| s == *sum))
    }
}

impl Drop for Pieces {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Where the pieces begin. Those of a large file are spread over it, and the first ones
/// already, because nobody knows how much time there is.
fn places(size: u64) -> impl Iterator<Item = u64> {
    let all = size.div_ceil(PIECE);
    let count = all.min(MOST);
    (0..count).map(move |i| match all > MOST {
        // Every number once, as 53 and 128 have no divisor in common.
        true => (i * 53 % MOST) * (all - 1) / (MOST - 1) * PIECE,
        false => i * PIECE,
    })
}

fn piece(f: &mut fs::File, at: u64) -> io::Result<u64> {
    f.seek(SeekFrom::Start(at))?;
    let mut buf = Vec::with_capacity(PIECE as usize);
    f.take(PIECE).read_to_end(&mut buf)?;
    let mut h = std::hash::DefaultHasher::new();
    h.write(&buf);
    Ok(h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// New contents of the same size, and the old date.
    fn swap(path: &Path, text: &[u8]) {
        let time = std::fs::metadata(path).unwrap().modified().unwrap();
        std::fs::write(path, text).unwrap();
        fs::set_modified(path, time).unwrap();
    }

    #[test]
    fn places_in_a_file() {
        assert_eq!(places(0).count(), 0);
        assert_eq!(places(1).collect::<Vec<_>>(), [0]);
        assert_eq!(places(PIECE * 2 + 1).collect::<Vec<_>>(), [0, PIECE, PIECE * 2]);
        let size = 5 << 30;
        let mut all: Vec<u64> = places(size).collect();
        assert!(all[1].abs_diff(all[0]) > size / 4, "{all:?}");
        all.sort();
        all.dedup();
        assert_eq!((all.len() as u64, all[0], *all.last().unwrap()), (MOST, 0, size - PIECE));
    }

    #[test]
    fn a_change_is_noticed() {
        let t = tempfile::tempdir().unwrap();
        for kind in ["like-fat", "like-far"] {
            let dir = t.path().join(kind);
            std::fs::create_dir(&dir).unwrap();
            let file = dir.join("Name.txt");
            std::fs::write(&file, vec![1; 600_000]).unwrap();
            std::fs::write(dir.join("other"), "1").unwrap();
            let start = || {
                settle();
                let w = Witness::new(&file, 600_000).unwrap();
                assert_eq!(w.read.is_some(), kind == "like-far");
                // The reader needs its time.
                std::thread::sleep(Duration::from_millis(200));
                w
            };
            let w = start();
            std::fs::write(dir.join("other"), "2").unwrap();
            std::fs::read(&file).unwrap();
            assert!(!w.changed() && !w.told(), "{kind}: {w:?}");
            // Only one byte near the end.
            let mut new = vec![1; 600_000];
            new[599_000] = 2;
            swap(&file, &new);
            assert!(w.changed(), "{kind}");
            let w = start();
            std::fs::remove_file(&file).unwrap();
            assert!(w.changed(), "{kind}");
            std::fs::write(&file, vec![1; 600_000]).unwrap();
        }
    }

    #[test]
    fn many_files_at_once() {
        let t = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for kind in ["like-fat", "like-far"] {
            for i in 0..40 {
                let dir = t.path().join(kind).join(format!("Folder {}", i % 4));
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join(format!("{i}.txt"));
                std::fs::write(&file, vec![1; 300_000]).unwrap();
                files.push((file, 300_000));
            }
        }
        // What the system has to tell about the new files.
        std::thread::sleep(Duration::from_millis(200));
        let all = Witness::of_many(&files);
        std::thread::sleep(Duration::from_millis(1500));
        for i in [7, 51] {
            let mut new = vec![1; 300_000];
            new[i * 5000] = 2;
            swap(&files[i].0, &new);
        }
        std::thread::sleep(Duration::from_millis(200));
        let changed: Vec<usize> = (0..files.len()).filter(|i| all[*i].as_ref().unwrap().changed()).collect();
        assert_eq!(changed, [7, 51]);
    }
}
