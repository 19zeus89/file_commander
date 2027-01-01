//! How many files are read, copied or deleted at the same time.

use crate::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The setting of the user, 0 is as many as possible.
static LIMIT: AtomicUsize = AtomicUsize::new(0);

/// What the processor can do at once.
pub fn available() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

pub fn set(limit: usize) {
    LIMIT.store(limit, Ordering::Relaxed);
}

/// The number for copying, moving and deleting in this place.
pub fn at(path: &Path) -> usize {
    number(path, available())
}

/// The number for a search. It waits for the disk, not for the processor, and a
/// hard disk is faster if it can choose from more requests.
pub fn reading(path: &Path) -> usize {
    number(path, for_search(available()))
}

/// The number for packing. Every one of them needs memory of its own.
pub fn packing() -> usize {
    allowed(LIMIT.load(Ordering::Relaxed), available(), available()).min(8)
}

fn for_search(available: usize) -> usize {
    available.max(8)
}

fn number(path: &Path, most: usize) -> usize {
    // To measure what more of them would give.
    #[cfg(test)]
    if let Some(n) = std::env::var("COMMANDER_THREADS").ok().and_then(|n| n.parse().ok()) {
        return n;
    }
    let n = allowed(LIMIT.load(Ordering::Relaxed), available(), most);
    match fs::is_phone(path) {
        // It answers one question after the other.
        true => 1,
        // More of them would only wait in the same connection.
        false if fs::is_remote(path) => n.min(4),
        false => n,
    }
}

/// `most` is for as many as possible, a given number stays within the processor.
fn allowed(limit: usize, available: usize, most: usize) -> usize {
    match limit {
        0 => most,
        n => n.min(available),
    }
}

/// Large files take turns: several at once would only move the heads of the disk.
pub const LARGE: u64 = 16 << 20;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!([0, 1, 3, 8, 99].map(|n| allowed(n, 8, 8)), [8, 1, 3, 8, 8]);
        assert_eq!([0, 1, 3, 9].map(|n| allowed(n, 4, for_search(4))), [8, 1, 3, 4]);
        assert_eq!([1, 4, 8, 16].map(for_search), [8, 8, 8, 16]);
        assert_eq!([0, 1, 2].map(|n| allowed(n, 1, 1)), [1, 1, 1]);
        assert_eq!((at(&fs::phone_root("x")), reading(&fs::phone_root("x"))), (1, 1));
        assert!(reading(&fs::root_of("x")) <= 4);
        assert!(at(&fs::root_of("x")) <= 4 && at(Path::new("x")) >= 1);
    }
}
