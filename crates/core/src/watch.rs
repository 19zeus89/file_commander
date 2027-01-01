//! Notices changes made by other programs in the displayed directories.

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// A series of changes is reported once.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// So long nothing is held on a drive that is to be taken out, if nobody tells more.
const RELEASED: Duration = Duration::from_secs(30);

pub struct Watcher(Option<Arc<Mutex<Held>>>);

/// The thread that hears about devices needs it, too.
struct Held {
    inner: RecommendedWatcher,
    dirs: HashSet<PathBuf>,
    /// Not watched now, because the system wants to have the drive for itself.
    released: HashMap<PathBuf, Instant>,
}

static ALL: Mutex<Vec<Weak<Mutex<Held>>>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Held {
    fn watch(&mut self, dir: PathBuf) {
        // Not every file system can be watched; Ctrl+R still works.
        if self.inner.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
            self.dirs.insert(dir);
        }
    }

    fn leave(&mut self, dir: &Path) {
        let _ = self.inner.unwatch(dir);
        self.dirs.remove(dir);
    }
}

/// What happens to a drive.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Turn {
    /// It is to be taken out or formatted. That is refused as long as a folder there
    /// is watched.
    Wanted,
    /// It stays.
    Stays,
    Gone,
}

#[cfg(any(windows, test))]
fn turn(root: &Path, turn: Turn) {
    let all: Vec<_> = lock(&ALL).iter().filter_map(Weak::upgrade).collect();
    for held in all {
        let mut h = lock(&held);
        if turn != Turn::Stays {
            let there: Vec<PathBuf> = h.dirs.iter().filter(|d| d.starts_with(root)).cloned().collect();
            for d in there {
                h.leave(&d);
                h.released.insert(d, Instant::now());
            }
        }
        if turn != Turn::Wanted {
            let there: Vec<PathBuf> = h.released.keys().filter(|d| d.starts_with(root)).cloned().collect();
            for d in there {
                h.released.remove(&d);
                // A drive that comes back is read again, and is watched from then on.
                if turn == Turn::Stays {
                    h.watch(d);
                }
            }
        }
    }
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
        let held = inner.map(|inner| Arc::new(Mutex::new(Held { inner, dirs: HashSet::new(), released: HashMap::new() })));
        let mut all = lock(&ALL);
        all.retain(|h| h.strong_count() > 0);
        all.extend(held.iter().map(Arc::downgrade));
        Watcher(held)
    }

    /// Watches exactly these directories (not their subdirectories).
    pub fn set(&mut self, dirs: &[&Path]) {
        let Some(held) = &self.0 else { return };
        // Other computers do not tell about changes.
        let dirs = dirs.iter().filter(|d| !crate::fs::is_remote(d) && crate::network::place(d).is_none());
        let new: HashSet<PathBuf> = dirs.map(|d| d.to_path_buf()).collect();
        let mut h = lock(held);
        let old: Vec<PathBuf> = h.dirs.difference(&new).cloned().collect();
        h.released.retain(|d, since| new.contains(d) && since.elapsed() < RELEASED);
        let added: Vec<PathBuf> = new.into_iter().filter(|d| !h.dirs.contains(d) && !h.released.contains_key(d)).collect();
        if old.is_empty() && added.is_empty() {
            return;
        }
        old.iter().for_each(|d| h.leave(d));
        added.into_iter().for_each(|d| h.watch(d));
        drop(h);
        #[cfg(windows)]
        devices::look();
    }
}

/// Calls when a drive or a phone has been connected or taken away.
pub fn drives(report: impl Fn() + Send + 'static) {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            // One device tells several times, and it needs a moment to be ready.
            for pause in [400, 2000] {
                std::thread::sleep(Duration::from_millis(pause));
                while rx.try_recv().is_ok() {}
                report();
            }
        }
    });
    std::thread::spawn(move || devices::wait(&tx));
}

#[cfg(windows)]
mod devices {
    use super::{lock, turn, Turn, Weak, ALL};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::mpsc::Sender;
    use windows::core::{w, GUID, PCWSTR};
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    pub const CLASS: PCWSTR = w!("CommanderDevices");
    /// Phones; Windows tells about drives without being asked.
    const PORTABLE: GUID = GUID::from_u128(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);

    /// A program wants a drive for itself, for formatting for example.
    const LOCK: GUID = GUID::from_u128(0x50708874_c9af_11d1_8fef_00a0c9a06d32);
    const LOCK_FAILED: GUID = GUID::from_u128(0xae2eed10_0ba8_11d2_8ffb_00a0c9a06d32);
    const UNLOCK: GUID = GUID::from_u128(0x9a8c3d68_d0cb_11d1_8fef_00a0c9a06d32);
    /// Other folders are watched now.
    const LOOK: u32 = WM_APP;

    thread_local! {
        static REPORT: RefCell<Option<Sender<()>>> = const { RefCell::new(None) };
        /// Drives with watched folders. Windows asks before they are taken out.
        static DRIVES: RefCell<Vec<(PathBuf, HDEVNOTIFY)>> = const { RefCell::new(Vec::new()) };
    }
    static WINDOW: AtomicIsize = AtomicIsize::new(0);

    pub fn look() {
        let w = WINDOW.load(Ordering::Relaxed);
        if w != 0 {
            // SAFETY: a message to a window of our own, which stays until the end.
            let _ = unsafe { PostMessageW(Some(HWND(w as _)), LOOK, WPARAM(0), LPARAM(0)) };
        }
    }

    fn root(dir: &Path) -> Option<PathBuf> {
        let Some(Component::Prefix(p)) = dir.components().next() else { return None };
        match p.kind() {
            Prefix::Disk(c) => Some(format!("{}:\\", c as char).into()),
            _ => None,
        }
    }

    /// Asks Windows to tell about the drives with watched folders, and only about them.
    fn registered(window: HWND) {
        let all: Vec<_> = lock(&ALL).iter().filter_map(Weak::upgrade).collect();
        let mut roots = HashSet::new();
        for held in all {
            let h = lock(&held);
            roots.extend(h.dirs.iter().chain(h.released.keys()).filter_map(|d| root(d)));
        }
        roots.retain(|r| !crate::drives::is_network(r));
        let (known, old): (Vec<_>, Vec<_>) = DRIVES.take().into_iter().partition(|d| roots.contains(&d.0));
        for (_, n) in old {
            // SAFETY: it was given by Windows and is given back once.
            let _ = unsafe { UnregisterDeviceNotification(n) };
        }
        roots.retain(|r| !known.iter().any(|d| d.0 == *r));
        DRIVES.set(known);
        for root in roots {
            const ALL_SHARED: u32 = 7;
            const BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let open = std::fs::OpenOptions::new().access_mode(0).share_mode(ALL_SHARED).custom_flags(BACKUP_SEMANTICS).open(&root);
            let Ok(drive) = open else { continue };
            let what = DEV_BROADCAST_HANDLE {
                dbch_size: size_of::<DEV_BROADCAST_HANDLE>() as u32,
                dbch_devicetype: DBT_DEVTYP_HANDLE.0,
                dbch_handle: HANDLE(drive.as_raw_handle()),
                ..Default::default()
            };
            // The handle is needed only for asking, and would be in the way later.
            // SAFETY: the description and the handle live longer than the call.
            let done = unsafe { RegisterDeviceNotificationW(window.into(), &what as *const _ as _, DEVICE_NOTIFY_WINDOW_HANDLE) };
            if let Ok(n) = done {
                DRIVES.with_borrow_mut(|d| d.push((root, n)));
            }
        }
    }

    /// The system tells about one drive.
    unsafe fn about_drive(window: HWND, what: u32, info: *const DEV_BROADCAST_HDR) {
        if info.is_null() || (*info).dbch_devicetype != DBT_DEVTYP_HANDLE {
            return;
        }
        let info = &*info.cast::<DEV_BROADCAST_HANDLE>();
        let n = info.dbch_hdevnotify;
        let Some(root) = DRIVES.with_borrow(|d| d.iter().find(|d| d.1 == n).map(|d| d.0.clone())) else { return };
        let now = match (what, info.dbch_eventguid) {
            (DBT_DEVICEQUERYREMOVE, _) | (DBT_CUSTOMEVENT, LOCK) => Turn::Wanted,
            (DBT_DEVICEQUERYREMOVEFAILED, _) | (DBT_CUSTOMEVENT, LOCK_FAILED | UNLOCK) => Turn::Stays,
            (DBT_DEVICEREMOVECOMPLETE, _) => Turn::Gone,
            _ => return,
        };
        turn(&root, now);
        if now == Turn::Gone {
            registered(window);
        }
    }

    unsafe extern "system" fn message(w: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
        if m == LOOK {
            registered(w);
            return LRESULT(0);
        }
        if m == WM_DEVICECHANGE {
            about_drive(w, a.0 as u32, b.0 as _);
            // Arrived, removed or some other change of the devices.
            if matches!(a.0 as u32, DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE | DBT_DEVNODES_CHANGED) {
                REPORT.with(|r| r.borrow().as_ref().map(|r| r.send(())));
            }
            return LRESULT(1);
        }
        DefWindowProcW(w, m, a, b)
    }

    /// An invisible window, because only windows are told.
    pub fn wait(report: &Sender<()>) {
        REPORT.with(|r| *r.borrow_mut() = Some(report.clone()));
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let class = WNDCLASSW {
                lpfnWndProc: Some(message),
                hInstance: module.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&class);
            let style = WINDOW_EX_STYLE(0);
            let made = CreateWindowExW(
                style, CLASS, w!(""), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(module.into()), None,
            );
            let Ok(window) = made else { return };
            let what = DEV_BROADCAST_DEVICEINTERFACE_W {
                dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
                dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
                dbcc_classguid: PORTABLE,
                ..Default::default()
            };
            let _phones = RegisterDeviceNotificationW(
                window.into(),
                &what as *const _ as _,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            );
            WINDOW.store(window.0 as isize, Ordering::Relaxed);
            registered(window);
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                DispatchMessageW(&m);
            }
        }
    }
}

/// Other systems keep a list of what is mounted.
#[cfg(not(windows))]
mod devices {
    use std::sync::mpsc::Sender;

    fn mounted() -> Vec<u8> {
        if cfg!(target_os = "macos") {
            let names = std::fs::read_dir("/Volumes").into_iter().flatten().flatten();
            let mut names: Vec<_> = names.map(|e| e.file_name()).collect();
            names.sort();
            return names.iter().flat_map(|n| [n.as_encoded_bytes(), b"/"].concat()).collect();
        }
        std::fs::read("/proc/self/mounts").unwrap_or_default()
    }

    pub fn wait(report: &Sender<()>) {
        let mut old = mounted();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let new = mounted();
            if std::mem::replace(&mut old, new) != old && report.send(()).is_err() {
                return;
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

    #[test]
    fn lets_go_of_a_drive() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let (tx, rx) = mpsc::channel();
        let mut w = Watcher::new(move |d| drop(tx.send(d)));
        w.set(&[&dir]);
        let watched = |w: &Watcher| lock(w.0.as_ref().unwrap()).dirs.len();
        let told = |name: &str, wait: u64| {
            // Something about the file before it may be still on the way.
            std::thread::sleep(DEBOUNCE * 2);
            while rx.try_recv().is_ok() {}
            std::fs::write(dir.join(name), "x").unwrap();
            rx.recv_timeout(Duration::from_millis(wait)).is_ok()
        };
        turn(Path::new("another drive"), Turn::Wanted);
        assert!(watched(&w) == 1 && told("a", 10_000));
        turn(&dir, Turn::Wanted);
        // The panel is read again in the meantime.
        w.set(&[&dir]);
        assert!(watched(&w) == 0 && !told("b", 1000));
        turn(&dir, Turn::Stays);
        assert!(watched(&w) == 1 && told("c", 10_000));
        turn(&dir, Turn::Gone);
        assert!(watched(&w) == 0);
        w.set(&[&dir]);
        assert!(watched(&w) == 1 && told("d", 10_000));
    }

    #[cfg(windows)]
    #[test]
    fn tells_about_devices() {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::*;
        let (tx, rx) = mpsc::channel();
        drives(move || _ = tx.send(()));
        // The program itself may be running, too, with a window of the same class.
        let own = |w: &HWND| {
            let mut id = 0;
            unsafe { GetWindowThreadProcessId(*w, Some(&mut id)) };
            id == std::process::id()
        };
        let next = |w: &Option<HWND>| unsafe { FindWindowExW(None, *w, super::devices::CLASS, None) }.ok();
        let window = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            std::iter::successors(next(&None), |w| next(&Some(*w))).find(own)
        });
        // An arrival cannot be sent without a description of the device.
        let changed = WPARAM(DBT_DEVNODES_CHANGED as usize);
        unsafe { SendMessageW(window.unwrap(), WM_DEVICECHANGE, Some(changed), Some(LPARAM(0))) };
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }
}
