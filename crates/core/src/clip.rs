//! Files and text in the system clipboard.

use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

/// Files that this program has cut; needed where the clipboard itself cannot
/// carry the difference between copying and moving.
#[cfg(not(windows))]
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

/// Everything that was in the clipboard goes, or other programs would take
/// what is left of it instead of these files.
#[cfg(windows)]
pub fn set_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    windows::set_files(paths, cut)
}

#[cfg(not(windows))]
pub fn set_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    CUT.lock().unwrap().clear();
    with(|c| c.set().file_list(paths))?;
    if cut {
        *CUT.lock().unwrap() = paths.to_vec();
    }
    Ok(())
}

/// The same question without reading them.
pub fn has_files() -> bool {
    #[cfg(windows)]
    return clipboard_win::raw::is_format_avail(windows::FILES);
    #[cfg(not(windows))]
    files().is_some()
}

/// Files in the clipboard and whether they should be moved.
#[cfg(windows)]
pub fn files() -> Option<(Vec<PathBuf>, bool)> {
    windows::files()
}

#[cfg(not(windows))]
pub fn files() -> Option<(Vec<PathBuf>, bool)> {
    let files = with(|c| c.get().file_list()).ok().filter(|f| !f.is_empty())?;
    let cut = *CUT.lock().unwrap() == files;
    Some((files, cut))
}

/// Cut files can be pasted only once. What another program has put into the
/// clipboard since then stays.
pub fn forget_cut() {
    #[cfg(windows)]
    windows::forget_cut();
    #[cfg(not(windows))]
    {
        let was = std::mem::take(&mut *CUT.lock().unwrap());
        if !was.is_empty() && with(|c| c.get().file_list()).is_ok_and(|now| now == was) {
            let _ = with(|c| c.clear());
        }
    }
}

/// Explorer marks cut files with a separate clipboard format.
#[cfg(windows)]
mod windows {
    use super::*;
    use clipboard_win::{raw, Clipboard};
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    pub const FILES: u32 = 15; // CF_HDROP
    const COPY: u8 = 5;
    const MOVE: u8 = 2;

    /// The number of the clipboard whose files have been cut, 0 is none.
    static CUT: AtomicU32 = AtomicU32::new(0);

    fn number() -> u32 {
        raw::seq_num().map_or(0, |n| n.get())
    }

    fn effect() -> Option<u32> {
        raw::register_format("Preferred DropEffect").map(|f| f.get())
    }

    /// Another program may hold it for a moment.
    fn open() -> io::Result<Clipboard> {
        let mut last = None;
        for _ in 0..15 {
            match Clipboard::new() {
                Ok(c) => return Ok(c),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(last.map_or_else(|| io::ErrorKind::TimedOut.into(), fail))
    }

    /// The structure DROPFILES and the names, each with a zero, and one more.
    fn packed(paths: &[PathBuf]) -> Vec<u8> {
        const HEAD: u32 = 20;
        let mut out = HEAD.to_le_bytes().to_vec();
        out.extend([0; 12]);
        out.extend(1u32.to_le_bytes());
        for p in paths {
            let p = std::path::absolute(p).unwrap_or_else(|_| p.clone());
            out.extend(p.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
        }
        out.extend([0, 0]);
        out
    }

    pub fn set_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
        let data = packed(paths);
        let effect = effect().ok_or_else(io::Error::last_os_error)?;
        CUT.store(0, Ordering::Relaxed);
        let board = open()?;
        raw::empty().map_err(fail)?;
        let done = raw::set_without_clear(FILES, &data)
            .and_then(|()| raw::set_without_clear(effect, &[if cut { MOVE } else { COPY }, 0, 0, 0]));
        if let Err(e) = done {
            // Files without the mark could be copied instead of moved.
            let _ = raw::empty();
            return Err(fail(e));
        }
        drop(board);
        if cut {
            CUT.store(number(), Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn files() -> Option<(Vec<PathBuf>, bool)> {
        let board = open().ok()?;
        let mut files = Vec::new();
        raw::get_file_list_path(&mut files).ok().filter(|_| !files.is_empty())?;
        let mut mark = Vec::new();
        if let Some(f) = effect() {
            let _ = raw::get_vec(f, &mut mark);
        }
        let cut = mark.first() == Some(&MOVE);
        drop(board);
        CUT.store(if cut { number() } else { 0 }, Ordering::Relaxed);
        Some((files, cut))
    }

    pub fn forget_cut() {
        let was = CUT.swap(0, Ordering::Relaxed);
        if was == 0 {
            return;
        }
        if let Ok(_board) = open() {
            // Nobody else can change it now.
            if number() == was {
                let _ = raw::empty();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn formats() -> Vec<String> {
            let _board = open().unwrap();
            let mut all: Vec<String> = raw::EnumFormats::new()
                .map(|f| raw::format_name_big(f).unwrap_or_else(|| f.to_string()))
                .collect();
            all.sort();
            all
        }

        /// What Explorer leaves after Ctrl+X.
        fn cut_elsewhere(file: &str) {
            let _board = open().unwrap();
            raw::empty().unwrap();
            for name in ["Shell IDList Array", "FileNameW", "DataObject"] {
                raw::set_without_clear(raw::register_format(name).unwrap().get(), file.as_bytes()).unwrap();
            }
            raw::set_without_clear(FILES, &packed(&[file.into()])).unwrap();
            raw::set_without_clear(effect().unwrap(), &[MOVE, 0, 0, 0]).unwrap();
        }

        #[test]
        #[ignore = "changes the clipboard, needs a window station of its own"]
        fn exchange() {
            assert!(std::env::var_os("COMMANDER_OWN_CLIPBOARD").is_some());
            let (alpha, beta) = (PathBuf::from(r"C:\t\alpha.txt"), PathBuf::from(r"C:\t\Бета log.txt"));
            let ours = ["CF_HDROP", "Preferred DropEffect"];

            cut_elsewhere(r"C:\t\alpha.txt");
            assert_eq!(files(), Some((vec![alpha.clone()], true)));
            set_files(&[beta.clone(), alpha.clone()], false).unwrap();
            assert_eq!(formats(), ours);
            assert_eq!(files(), Some((vec![beta.clone(), alpha.clone()], false)));

            // The old text does not stay either.
            super::super::set_text("old").unwrap();
            assert_eq!(files(), None);
            set_files(&[beta.clone()], true).unwrap();
            assert_eq!(formats(), ours);
            assert_eq!(super::super::text(), None);
            assert_eq!(files(), Some((vec![beta.clone()], true)));
            forget_cut();
            assert_eq!(files(), None);

            // What has come later is not thrown away.
            set_files(&[beta.clone()], true).unwrap();
            assert!(files().is_some());
            super::super::set_text("new").unwrap();
            forget_cut();
            assert_eq!(super::super::text().as_deref(), Some("new"));
        }

        /// Another program holds the clipboard all the time.
        #[test]
        #[ignore = "needs a clipboard that is held"]
        fn busy() {
            assert!(std::env::var_os("COMMANDER_OWN_CLIPBOARD").is_some());
            assert!(set_files(&[r"C:\t\alpha.txt".into()], true).is_err());
            assert_eq!((CUT.load(Ordering::Relaxed), files()), (0, None));
        }
    }
}
