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
    // "nas" and "nas.local" are the same; numbers are an address.
    let short: Vec<String> = names.iter().map(|n| n.to_lowercase()).filter(|n| !n.contains('.')).collect();
    names.retain(|n| n.split_once('.').is_none_or(|(first, _)| !short.contains(&first.to_lowercase())));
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
    use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
    use std::sync::mpsc::{channel, Sender};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    use windows_sys::Win32::NetworkManagement::NetManagement::{NetApiBufferFree, MAX_PREFERRED_LENGTH};
    use windows_sys::Win32::NetworkManagement::WNet::*;
    use windows_sys::Win32::Networking::WinSock::*;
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
        let third = found.clone();
        std::thread::spawn(move || neighbours(found));
        std::thread::spawn(move || around(third));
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

    /// Many computers do not announce themselves, above all in a network that
    /// Windows takes for a public one; they answer if they are asked. Only the
    /// addresses next to the own ones are, and only in private networks.
    fn around(found: Sender<String>) {
        let nets = own_nets();
        let mut known: Vec<Ipv4Addr> = nets.iter().map(|n| n.0).collect();
        for (own, hosts) in &nets {
            let _ = ask_names(*own, hosts, &mut known, &found);
        }
        // Those without NetBIOS have answered in another way: their addresses are known now.
        let others = seen().into_iter().filter(|a| !known.contains(a) && nets.iter().any(|n| n.1.contains(a)));
        for address in others {
            let found = found.clone();
            std::thread::spawn(move || {
                let shares = SocketAddr::from((address, 445));
                if TcpStream::connect_timeout(&shares, Duration::from_millis(800)).is_ok() {
                    let _ = found.send(name_of(address).unwrap_or_else(|| address.to_string()));
                }
            });
        }
    }

    /// The addresses of this computer and those around them, 254 at most.
    fn own_nets() -> Vec<(Ipv4Addr, Vec<Ipv4Addr>)> {
        let mut out = Vec::new();
        unsafe {
            let mut table = std::ptr::null_mut();
            if GetUnicastIpAddressTable(AF_INET, &mut table) != 0 {
                return out;
            }
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
            for r in rows.iter().filter(|r| r.DadState == IpDadStatePreferred) {
                let own = address(&r.Address);
                if own.is_private() && r.OnLinkPrefixLength <= 30 {
                    out.push((own, near(own, r.OnLinkPrefixLength)));
                }
            }
            FreeMibTable(table as _);
        }
        out
    }

    pub(super) fn near(own: Ipv4Addr, prefix: u8) -> Vec<Ipv4Addr> {
        let host = u32::MAX >> prefix.clamp(24, 30);
        let net = own.to_bits() & !host;
        (net + 1..net + host).map(Ipv4Addr::from_bits).filter(|a| *a != own).collect()
    }

    fn address(a: &SOCKADDR_INET) -> Ipv4Addr {
        Ipv4Addr::from(unsafe { a.Ipv4.sin_addr.S_un.S_addr }.to_ne_bytes())
    }

    /// The addresses in the network that Windows has met.
    fn seen() -> Vec<Ipv4Addr> {
        unsafe {
            let mut table = std::ptr::null_mut();
            if GetIpNetTable2(AF_INET, &mut table) != 0 {
                return Vec::new();
            }
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
            let there = rows.iter().filter(|r| (NlnsProbe..=NlnsReachable).contains(&r.State));
            let out = there.map(|r| address(&r.Address)).collect();
            FreeMibTable(table as _);
            out
        }
    }

    /// Asks for the names of NetBIOS, as `nbtstat -A` does.
    fn ask_names(
        own: Ipv4Addr,
        hosts: &[Ipv4Addr],
        known: &mut Vec<Ipv4Addr>,
        found: &Sender<String>,
    ) -> io::Result<()> {
        let mut question = vec![0x43, 0x4d, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 32, b'C', b'K'];
        question.extend([b'A'; 30]);
        question.extend([0, 0, 0x21, 0, 1]);
        let socket = UdpSocket::bind((own, 0))?;
        // An answer may get lost, so everybody has two chances.
        for _ in 0..2 {
            for h in hosts.iter().filter(|h| !known.contains(h)) {
                let _ = socket.send_to(&question, (*h, 137));
            }
            let end = Instant::now() + Duration::from_millis(700);
            let mut buf = [0; 1500];
            loop {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                socket.set_read_timeout(Some(left))?;
                // An error may only mean that one of them does not want to talk.
                let Ok((n, SocketAddr::V4(from))) = socket.recv_from(&mut buf) else { continue };
                if known.contains(from.ip()) || !hosts.contains(from.ip()) {
                    continue;
                }
                if let Some(name) = netbios_name(&buf[..n]) {
                    known.push(*from.ip());
                    let _ = found.send(name);
                }
            }
        }
        Ok(())
    }

    /// The name under which the computer shares files, from its answer.
    pub(super) fn netbios_name(answer: &[u8]) -> Option<String> {
        const SERVER: u8 = 0x20;
        const GROUP: u8 = 0x80;
        let count = *answer.get(56)? as usize;
        let mut names = answer.get(57..)?.chunks_exact(18).take(count);
        let name = names.find(|n| n[15] == SERVER && n[16] & GROUP == 0)?;
        let name = std::str::from_utf8(&name[..15]).ok()?.trim_end_matches([' ', '\0']);
        let usual = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        (!name.is_empty() && name.chars().all(usual)).then(|| name.to_string())
    }

    fn name_of(a: Ipv4Addr) -> Option<String> {
        let mut name = [0u16; 256];
        let code = unsafe {
            let mut to: SOCKADDR_IN = std::mem::zeroed();
            to.sin_family = AF_INET;
            to.sin_addr.S_un.S_addr = u32::from_ne_bytes(a.octets());
            let size = std::mem::size_of::<SOCKADDR_IN>() as i32;
            let (len, none) = (name.len() as u32, std::ptr::null_mut());
            GetNameInfoW(&to as *const _ as _, size, name.as_mut_ptr(), len, none, 0, NI_NAMEREQD as i32)
        };
        let name = unsafe { text(name.as_ptr()) };
        (code == 0 && !name.is_empty() && !name.contains(['\\', '/'])).then_some(name)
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
    fn answers() {
        let mut a = vec![0; 56];
        a.push(3);
        for (name, kind, flags) in [("OFFICE-1", 0x00, 0x04), ("WORKGROUP", 0x20, 0x84), ("OFFICE-1", 0x20, 0x04)] {
            a.extend(format!("{name:15}").bytes());
            a.extend([kind, flags, 0]);
        }
        assert_eq!(os::netbios_name(&a).as_deref(), Some("OFFICE-1"));
        assert_eq!((os::netbios_name(&a[..80]), os::netbios_name(&a[..40])), (None, None));
        a[57 + 36] = b'\\';
        assert_eq!(os::netbios_name(&a), None);

        let own = "192.168.1.81".parse().unwrap();
        let all = os::near(own, 24);
        assert_eq!((all.len(), all[0].to_string(), all[252].to_string()), (253, "192.168.1.1".into(), "192.168.1.254".into()));
        assert_eq!((os::near(own, 16).len(), os::near(own, 30).len()), (253, 1));

        let names = ["nas.local", "NAS", "mac.local", "192.168.1.5", "nas"].map(String::from).to_vec();
        let names: Vec<_> = items(names).into_iter().map(|i| String::from_utf8(i.name).unwrap()).collect();
        assert_eq!(names, ["192.168.1.5", "mac.local", "NAS"]);
    }

    /// Prints the computers around and what they share.
    #[test]
    #[ignore = "asks the network"]
    fn neighbourhood() {
        let start = std::time::Instant::now();
        for i in list(&Place::Everything).unwrap() {
            let name = String::from_utf8(i.name).unwrap();
            println!("{:?} {name}", start.elapsed());
            let shares = list(&Place::Computer(name)).map(|l| l.len());
            println!("  shares: {shares:?}");
        }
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
