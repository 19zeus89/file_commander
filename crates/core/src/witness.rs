//! Notices that somebody changes a file while a question about it is open, also where
//! the file system does not write down when that was: on FAT and exFAT, and on other
//! computers. New contents of the same size under the old date look like the old ones
//! there.

use crate::fs;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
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
    _watcher: Option<Mutex<RecommendedWatcher>>,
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
                return Some(Witness { told: Some(told), _watcher: Some(Mutex::new(w)), read: None });
            }
        }
        Some(Witness { told: None, _watcher: None, read: Some(Pieces::new(path, size)) })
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
                std::thread::sleep(Duration::from_millis(30));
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

/// Reads the file in the background as long as nobody asks, and the same pieces again
/// then.
struct Pieces {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    /// Where they are, and what stands for their contents.
    seen: Arc<Mutex<Vec<(u64, u64)>>>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Pieces {
    fn new(path: &Path, size: u64) -> Pieces {
        let (stop, seen) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));
        let (file, ends, into) = (path.to_path_buf(), stop.clone(), seen.clone());
        let (first, begun) = mpsc::channel::<()>();
        let reader = std::thread::spawn(move || {
            let mut first = Some(first);
            let Ok(mut f) = fs::File::open(&file) else { return };
            let start = Instant::now();
            for at in places(size) {
                if ends.load(Ordering::SeqCst) || start.elapsed() > LONGEST {
                    return;
                }
                let Ok(sum) = piece(&mut f, at) else { return };
                into.lock().unwrap_or_else(|e| e.into_inner()).push((at, sum));
                first.take();
            }
        });
        // Nothing is sent, the other end goes when there is something.
        let _ = begun.recv_timeout(FIRST);
        Pieces { path: path.to_path_buf(), stop, seen, reader: Mutex::new(Some(reader)) }
    }

    fn changed(&self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(r) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = r.join();
        }
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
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
}
