//! Notices changes made by other programs in the displayed directories.

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// A series of changes is reported once.
const DEBOUNCE: Duration = Duration::from_millis(300);

pub struct Watcher {
    inner: Option<RecommendedWatcher>,
    dirs: HashSet<PathBuf>,
}

impl Watcher {
    /// `report` receives the changed directories on a background thread.
    pub fn new(report: impl Fn(HashSet<PathBuf>) + Send + 'static) -> Watcher {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        std::thread::spawn(move || {
            while let Ok(first) = rx.recv() {
                std::thread::sleep(DEBOUNCE);
                report(std::iter::once(first).chain(rx.try_iter()).collect());
            }
        });
        let inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            for p in event.paths {
                if let Some(dir) = p.parent() {
                    let _ = tx.send(dir.to_path_buf());
                }
                // The directory itself was removed or renamed.
                let _ = tx.send(p);
            }
        })
        .ok();
        Watcher { inner, dirs: HashSet::new() }
    }

    /// Watches exactly these directories (not their subdirectories).
    pub fn set(&mut self, dirs: &[&Path]) {
        let Some(w) = &mut self.inner else { return };
        // Other computers do not tell about changes.
        let dirs = dirs.iter().filter(|d| !crate::fs::is_remote(d));
        let new: HashSet<PathBuf> = dirs.map(|d| d.to_path_buf()).collect();
        for d in self.dirs.difference(&new) {
            let _ = w.unwatch(d);
        }
        let added: Vec<PathBuf> = new.difference(&self.dirs).cloned().collect();
        self.dirs = new;
        for d in added {
            if w.watch(&d, RecursiveMode::NonRecursive).is_err() {
                // Not every file system can be watched; Ctrl+R still works.
                self.dirs.remove(&d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_new_file() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut w = Watcher::new(move |d| drop(tx.send(d)));
        w.set(&[&dir]);
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        let got = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(got.contains(&dir), "{got:?}");
    }
}
