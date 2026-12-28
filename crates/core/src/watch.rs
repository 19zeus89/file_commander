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
        let dirs = dirs.iter().filter(|d| !crate::fs::is_remote(d) && crate::network::place(d).is_none());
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
    use std::cell::RefCell;
    use std::sync::mpsc::Sender;
    use windows::core::{w, GUID, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    pub const CLASS: PCWSTR = w!("CommanderDevices");
    /// Phones; Windows tells about drives without being asked.
    const PORTABLE: GUID = GUID::from_u128(0x6ac27878_a6fa_4155_ba85_f98f491d4f33);

    thread_local!(static REPORT: RefCell<Option<Sender<()>>> = const { RefCell::new(None) });

    unsafe extern "system" fn message(w: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
        if m == WM_DEVICECHANGE {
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

    #[cfg(windows)]
    #[test]
    fn tells_about_devices() {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::*;
        let (tx, rx) = mpsc::channel();
        drives(move || drop(tx.send(())));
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
