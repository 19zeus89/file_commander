//! Files and text in the system clipboard.

use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

/// Files that this program has cut; needed where the clipboard itself cannot
/// carry the difference between copying and moving.
static CUT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn fail(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

pub fn set_text(text: &str) -> io::Result<()> {
    with(|c| c.set_text(text))
}

pub fn text() -> Option<String> {
    with(|c| c.get_text()).ok()
}

/// On X11 the contents live only as long as their owner, so it is kept.
fn with<T>(f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> io::Result<T> {
    static BOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);
    let mut b = BOARD.lock().unwrap_or_else(|e| e.into_inner());
    if b.is_none() {
        *b = Some(arboard::Clipboard::new().map_err(fail)?);
    }
    f(b.as_mut().expect("just created")).map_err(fail)
}

pub fn set_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    with(|c| c.set().file_list(paths))?;
    *CUT.lock().unwrap() = if cut { paths.to_vec() } else { Vec::new() };
    #[cfg(windows)]
    windows::set_effect(cut);
    Ok(())
}

/// Files in the clipboard and whether they should be moved.
pub fn files() -> Option<(Vec<PathBuf>, bool)> {
    let files = with(|c| c.get().file_list()).ok().filter(|f| !f.is_empty())?;
    #[cfg(windows)]
    let cut = windows::is_cut();
    #[cfg(not(windows))]
    let cut = *CUT.lock().unwrap() == files;
    Some((files, cut))
}

/// Cut files can be pasted only once.
pub fn forget_cut() {
    let was = std::mem::take(&mut *CUT.lock().unwrap());
    if !was.is_empty() {
        let _ = with(|c| c.clear());
    }
}

/// Explorer marks cut files with a separate clipboard format.
#[cfg(windows)]
mod windows {
    use clipboard_win::{raw, Clipboard};

    const COPY: u8 = 5;
    const MOVE: u8 = 2;

    fn format() -> Option<u32> {
        raw::register_format("Preferred DropEffect").map(|f| f.get())
    }

    pub fn set_effect(cut: bool) {
        if let (Some(f), Ok(_c)) = (format(), Clipboard::new_attempts(10)) {
            let _ = raw::set_without_clear(f, &[if cut { MOVE } else { COPY }, 0, 0, 0]);
        }
    }

    pub fn is_cut() -> bool {
        let mut v = Vec::new();
        if let (Some(f), Ok(_c)) = (format(), Clipboard::new_attempts(10)) {
            let _ = raw::get_vec(f, &mut v);
        }
        v.first() == Some(&MOVE)
    }
}
