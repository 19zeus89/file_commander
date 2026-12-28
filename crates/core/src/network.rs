//! The computers of the network neighbourhood and what they share. Windows opens
//! `\\computer\share`, but it has no directories above that; they are made here:
//! `\\` for all computers and `\\computer` for its shares.

use commander_ssh::{FileKind, Item, Stat};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub use os::{list, login, needs_login};

/// The directory with all computers.
pub const ROOT: &str = r"\\";

pub(crate) const FOLDER: Stat = Stat { kind: FileKind::Dir, size: 0, mode: 0, modified: None };

/// A directory that only this program has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Everything,
    Computer(String),
}

/// The parts of `\\computer\share\…`.
fn parts(path: &Path) -> Option<Vec<&str>> {
    // Quick for the usual ones, and nothing of this exists elsewhere.
    if !cfg!(windows) || !path.as_os_str().as_encoded_bytes().starts_with(ROOT.as_bytes()) {
        return None;
    }
    let parts: Vec<&str> = path.to_str()?[2..].split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    // `\\?\C:\x`, `\\.\COM1` and the paths of `crate::fs` are something else.
    let other = parts.first().is_some_and(|p| matches!(*p, "?" | ".") || p.ends_with(':'));
    (!other).then_some(parts)
}

/// Whether the path leads into the network, be it a real one or one of these.
pub fn contains(path: &Path) -> bool {
    parts(path).is_some()
}

pub fn place(path: &Path) -> Option<Place> {
    match parts(path)?[..] {
        [] => Some(Place::Everything),
        [name] => Some(Place::Computer(name.into())),
        _ => None,
    }
}

/// The directory above if this is something of the network: the outer option is
/// empty where the usual rules apply.
pub(crate) fn parent(path: &Path) -> Option<Option<&Path>> {
    match parts(path)?[..] {
        [] => Some(None),
        [_] => Some(Some(Path::new(ROOT))),
        // The name ends where the next separator is.
        [name, _] => Some(path.to_str()?.get(..2 + name.len()).map(Path::new)),
        _ => None,
    }
}

pub(crate) fn child(dir: &Path, name: &str) -> PathBuf {
    match place(dir) {
        Some(Place::Computer(c)) => format!(r"\\{c}\{name}").into(),
        _ => format!(r"\\{name}").into(),
    }
}

pub(crate) fn label(path: &Path) -> Option<String> {
    match parts(path)?[..] {
        [] => Some(crate::tr("Network")),
        [name] | [_, name] => Some(name.into()),
        _ => None,
    }
}

/// Asks for a password only once in a row for the same place: Windows may say that
/// all is well and still not let anybody in.
#[derive(Default)]
pub struct Logins(Option<PathBuf>);

impl Logins {
    /// Whether to call [`login`] after this error.
    pub fn wanted(&mut self, path: &Path, e: &io::Error) -> bool {
        let again = self.0.take().is_some_and(|p| p == path);
        let wanted = !again && needs_login(path, e);
        if wanted {
            self.0 = Some(path.into());
        }
        wanted
    }

    pub fn done(&mut self) {
        self.0 = None;
    }
}

/// `\\` or `\\computer` as somebody has typed it.
pub fn typed(text: &str) -> Option<PathBuf> {
    let text = text.trim().replace('/', r"\");
    match place(Path::new(&text))? {
        Place::Everything => Some(ROOT.into()),
        Place::Computer(name) => Some(format!(r"\\{name}").into()),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn items(mut names: Vec<String>) -> Vec<Item> {
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by_key(|n| n.to_lowercase());
    names.into_iter().map(|n| Item { name: n.into_bytes(), stat: FOLDER, target: None }).collect()
}

#[cfg(not(windows))]
pub fn list(_: &Place) -> io::Result<Vec<Item>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
pub fn needs_login(_: &Path, _: &io::Error) -> bool {
    false
}

#[cfg(not(windows))]
pub fn login(_: &Path, _: isize) -> io::Result<bool> {
    Ok(false)
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::sync::mpsc::{channel, Sender};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::NetworkManagement::NetManagement::{NetApiBufferFree, MAX_PREFERRED_LENGTH};
    use windows_sys::Win32::NetworkManagement::WNet::*;
    use windows_sys::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE};

    /// Windows looks for the computers as long as it likes; somebody waits here.
    const PATIENCE: Duration = Duration::from_secs(8);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// # Safety
    /// `p` is null or a text that ends with a zero.
    unsafe fn text(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }

    fn done(code: u32) -> io::Result<()> {
        if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
    }

    pub fn list(place: &Place) -> io::Result<Vec<Item>> {
        match place {
            Place::Everything => Ok(items(computers())),
            Place::Computer(name) => shares(name).map(items),
        }
    }

    fn computers() -> Vec<String> {
        let mut out: Vec<String> = std::env::var("COMPUTERNAME").into_iter().collect();
        let (found, all) = channel();
        let other = found.clone();
        std::thread::spawn(move || neighbours(found));
        std::thread::spawn(move || connections(other));
        let end = Instant::now() + PATIENCE;
        while let Ok(name) = all.recv_timeout(end.saturating_duration_since(Instant::now())) {
            out.push(name);
        }
        out
    }

    fn tell(found: &Sender<String>, path: &str) {
        if let Some([name, ..]) = parts(Path::new(path)).as_deref() {
            let _ = found.send(name.to_string());
        }
    }

    /// What the Explorer shows as "Network". Routers and printers are there, too,
    /// but they have no such address.
    fn neighbours(found: Sender<String>) {
        use windows::core::HSTRING;
        use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::*;
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let run = || -> windows::core::Result<()> {
            unsafe {
                let place = HSTRING::from("shell:NetworkPlacesFolder");
                let network: IShellItem = SHCreateItemFromParsingName(&place, None)?;
                let all: IEnumShellItems = network.BindToHandler(None, &BHID_EnumItems)?;
                loop {
                    let mut one = [None];
                    let mut n = 0;
                    if all.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                        return Ok(());
                    }
                    let Some(item) = one[0].take() else { return Ok(()) };
                    if let Ok(name) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
                        tell(&found, &name.to_string().unwrap_or_default());
                        CoTaskMemFree(Some(name.0 as _));
                    }
                }
            }
        };
        let _ = run();
        if com {
            unsafe { CoUninitialize() };
        }
    }

    /// The computers that are connected or will be at the next start of Windows.
    fn connections(found: Sender<String>) {
        for scope in [RESOURCE_CONNECTED, RESOURCE_REMEMBERED] {
            unsafe {
                let mut all = std::ptr::null_mut();
                if WNetOpenEnumW(scope, RESOURCETYPE_DISK, 0, std::ptr::null(), &mut all) != 0 {
                    continue;
                }
                // Aligned for the structures; their texts are behind them.
                let mut buf = vec![0u64; 2048];
                loop {
                    let (mut count, mut size) = (u32::MAX, (buf.len() * 8) as u32);
                    if WNetEnumResourceW(all, &mut count, buf.as_mut_ptr() as _, &mut size) != 0 {
                        break;
                    }
                    for r in std::slice::from_raw_parts(buf.as_ptr() as *const NETRESOURCEW, count as usize) {
                        tell(&found, &text(r.lpRemoteName));
                    }
                }
                WNetCloseEnum(all);
            }
        }
    }

    fn shares(computer: &str) -> io::Result<Vec<String>> {
        let name = wide(&format!(r"\\{computer}"));
        let mut out = Vec::new();
        let mut resume = 0;
        loop {
            let (mut data, mut read, mut total) = (std::ptr::null_mut::<u8>(), 0, 0);
            let code = unsafe {
                NetShareEnum(name.as_ptr(), 1, &mut data, MAX_PREFERRED_LENGTH, &mut read, &mut total, &mut resume)
            };
            if !data.is_null() {
                let all = unsafe { std::slice::from_raw_parts(data as *const SHARE_INFO_1, read as usize) };
                // The upper bits mark what the system itself shares.
                let disks = all.iter().filter(|s| s.shi1_type == STYPE_DISKTREE);
                out.extend(disks.map(|s| unsafe { text(s.shi1_netname) }).filter(|n| !n.ends_with('$')));
                unsafe { NetApiBufferFree(data as _) };
            }
            if code != ERROR_MORE_DATA {
                return done(code).map(|()| out);
            }
        }
    }

    /// The computer wants to know who is asking.
    pub fn needs_login(path: &Path, e: &io::Error) -> bool {
        let asks = [
            ERROR_ACCESS_DENIED,
            ERROR_INVALID_PASSWORD,
            ERROR_LOGON_FAILURE,
            ERROR_ACCOUNT_RESTRICTION,
            ERROR_PASSWORD_EXPIRED,
            ERROR_BAD_USERNAME,
            ERROR_NOT_AUTHENTICATED,
        ];
        let near = parts(path).is_some_and(|p| matches!(p.len(), 1 | 2));
        near && e.raw_os_error().is_some_and(|c| asks.contains(&(c as u32)))
    }

    /// Windows asks for the name and the password in its own window; this program
    /// does not see them. `false` if the user has refused.
    pub fn login(path: &Path, window: isize) -> io::Result<bool> {
        let (kind, share) = match parts(path).as_deref() {
            Some([name]) => (RESOURCETYPE_ANY, format!(r"\\{name}\IPC$")),
            Some([name, share, ..]) => (RESOURCETYPE_DISK, format!(r"\\{name}\{share}")),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let mut remote = wide(&share);
        let what = NETRESOURCEW {
            dwType: kind,
            lpRemoteName: remote.as_mut_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        let flags = CONNECT_INTERACTIVE | CONNECT_PROMPT | CONNECT_TEMPORARY;
        let code =
            unsafe { WNetAddConnection3W(window as _, &what, std::ptr::null(), std::ptr::null(), flags) };
        match code {
            ERROR_CANCELLED => Ok(false),
            code => done(code).map(|()| true),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::fs;

    #[test]
    fn places() {
        let place = |s| super::place(Path::new(s));
        assert_eq!(place(r"\\"), Some(Place::Everything));
        assert_eq!((place(r"\\nas"), place(r"\\nas\")), (Some(Place::Computer("nas".into())), Some(Place::Computer("nas".into()))));
        for other in [r"\\nas\music", r"\\?\C:\x", r"\\.\COM1", r"\\ssh:\nas\", r"\\phone:\x\", r"C:\", r"\x"] {
            assert_eq!(place(other), None, "{other}");
        }
        assert!(contains(Path::new(r"\\nas\music\a")) && !contains(Path::new(r"\\ssh:\nas\")));
        let all: Vec<&Path> = fs::ancestors(Path::new(r"\\nas\music\old\a.mp3")).collect();
        assert_eq!(all[1..], [r"\\nas\music\old", r"\\nas\music\", r"\\nas", r"\\"].map(Path::new));
        let labels: Vec<String> = all.iter().map(|p| fs::label(p)).collect();
        assert_eq!(labels[..4], ["a.mp3", "old", "music", "nas"]);
        let fixed: Vec<bool> = all.iter().map(|p| fs::is_fixed(p)).collect();
        assert_eq!(fixed, [false, false, true, true, true]);
        assert_eq!(fs::child(Path::new(r"\\nas"), "music"), Path::new(r"\\nas\music"));
        assert_eq!(fs::child(Path::new(r"\\"), "nas"), Path::new(r"\\nas"));
        assert_eq!((typed("//nas/"), typed(r"\\nas\music")), (Some(r"\\nas".into()), None));
    }

    #[test]
    fn asks_once() {
        let denied = io::Error::from_raw_os_error(5);
        let (nas, share) = (Path::new(r"\\nas"), Path::new(r"\\nas\music"));
        let mut l = Logins::default();
        assert!(l.wanted(nas, &denied) && !l.wanted(nas, &denied) && l.wanted(nas, &denied));
        assert!(l.wanted(share, &denied));
        l.done();
        assert!(l.wanted(share, &denied));
        // A folder in a share has its own rights, a password changes nothing.
        assert!(!l.wanted(Path::new(r"\\nas\music\old"), &denied) && !l.wanted(Path::new(r"C:\"), &denied));
        assert!(!l.wanted(nas, &io::Error::from_raw_os_error(53)));
    }

    #[test]
    fn this_computer() {
        let name = std::env::var("COMPUTERNAME").unwrap();
        // The administrative shares do not appear.
        let all = list(&Place::Computer(name)).unwrap();
        assert!(all.iter().all(|i| !i.name.ends_with(b"$")));
    }
}
