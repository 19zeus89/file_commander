//! The files that are being written, by all operations together. Two sources may have
//! the same name, and the second one has to see that the first one is there.

use crate::ops::{Cancelled, Ctx};
use crate::{fs, fsutil};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

static NAMES: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
static FREE: Condvar = Condvar::new();

fn names() -> MutexGuard<'static, HashSet<String>> {
    NAMES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The same for all paths that lead to a file.
fn key(path: &Path) -> String {
    type Last = Option<(PathBuf, Option<(u64, u64)>, Instant)>;
    // Usually many files of one folder follow each other.
    thread_local!(static LAST: RefCell<Last> = const { RefCell::new(None) });
    let (Some(dir), Some(name)) = (fs::parent(path), path.file_name()) else {
        return path.to_string_lossy().to_lowercase();
    };
    let id = LAST.with_borrow_mut(|last| match last {
        Some((d, id, at)) if d == dir && at.elapsed() < Duration::from_secs(1) => *id,
        _ => {
            let id = fsutil::folder_id(dir);
            *last = Some((dir.to_path_buf(), id, Instant::now()));
            id
        }
    });
    match id {
        Some((volume, id)) => format!("{volume:x}:{id:x}/{}", name.to_string_lossy().to_lowercase()),
        None => path.to_string_lossy().to_lowercase(),
    }
}

/// Another operation may be paused, so this can be cancelled. Returns whether it
/// was busy.
fn wait_for(ctx: &mut Ctx, key: &str) -> Result<(MutexGuard<'static, HashSet<String>>, bool), Cancelled> {
    let mut waited = false;
    let mut all = names();
    while all.contains(key) {
        waited = true;
        drop(FREE.wait_timeout(all, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()));
        ctx.check()?;
        all = names();
    }
    Ok((all, waited))
}

pub fn wait(ctx: &mut Ctx, path: &Path) -> Result<(), Cancelled> {
    // Nothing to look up if nobody writes.
    if names().is_empty() {
        return Ok(());
    }
    wait_for(ctx, &key(path)).map(|_| ())
}

/// The name is taken until the result is dropped. Also tells whether it was busy,
/// so there may be something new now.
pub fn take(ctx: &mut Ctx, path: &Path) -> Result<(Taken, bool), Cancelled> {
    let key = key(path);
    let (mut all, waited) = wait_for(ctx, &key)?;
    all.insert(key.clone());
    Ok((Taken(key), waited))
}

pub struct Taken(String);

impl Drop for Taken {
    fn drop(&mut self) {
        names().remove(&self.0);
        FREE.notify_all();
    }
}
