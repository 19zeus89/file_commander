use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use sysinfo::{DiskKind, DiskRefreshKind, Disks};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    /// A disc in its drive, or an image that the system shows as one.
    Disc,
    /// A letter or a folder that leads to another computer.
    Share,
    /// The folder of the user.
    Home,
    /// Another computer, see [`crate::fs`].
    Remote,
    /// A phone or a camera, see [`crate::phone`].
    Phone,
    /// All computers of the network, see [`crate::network`].
    Network,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub path: PathBuf,
    /// Short caption for a button: "C:" or the last part of the mount point.
    pub label: String,
    pub volume: String,
    pub total: u64,
    pub free: u64,
    pub kind: DriveKind,
}

impl Drive {
    fn place(path: PathBuf, label: String, kind: DriveKind) -> Drive {
        Drive { path, label, volume: String::new(), total: 0, free: 0, kind }
    }

    /// Whether the path is on this drive.
    pub fn has(&self, path: &Path) -> bool {
        match self.kind {
            DriveKind::Network => crate::network::contains(path),
            _ => path.starts_with(&self.path),
        }
    }

    /// It has been pulled out.
    pub fn is_gone(&self, now: &[Drive]) -> bool {
        let there = || now.iter().any(|d| d.path == self.path);
        match self.kind {
            DriveKind::Phone => !there(),
            DriveKind::Home | DriveKind::Remote | DriveKind::Network => false,
            // A disk may be connected over USB, too.
            _ => !there() && std::fs::metadata(&self.path).is_err(),
        }
    }
}

/// Puts the computers of the settings after the drives of this one.
pub fn with_computers(mut list: Vec<Drive>, servers: &[commander_ssh::Server]) -> Vec<Drive> {
    list.retain(|d| d.kind != DriveKind::Remote);
    let at = list.iter().position(|d| d.kind == DriveKind::Network).unwrap_or(list.len());
    list.splice(at..at, servers.iter().map(remote));
    list
}

/// Puts the folder of the user before the drives, under the name of the user if
/// that is wanted. Without the name it is "~", and Windows has none.
pub fn with_home(mut list: Vec<Drive>, named: bool) -> Vec<Drive> {
    list.retain(|d| d.kind != DriveKind::Home);
    if let Some(home) = dirs::home_dir().filter(|_| named || !cfg!(windows)) {
        let label = if named { user(&home) } else { "~".into() };
        list.insert(0, Drive::place(home, label, DriveKind::Home));
    }
    list
}

/// The name that the user signs in with, or that of the folder.
fn user(home: &Path) -> String {
    let names: &[&str] = if cfg!(windows) { &["USERNAME"] } else { &["USER", "LOGNAME"] };
    let known = names.iter().filter_map(|n| std::env::var(n).ok()).find(|n| !n.trim().is_empty());
    known.or_else(|| Some(home.file_name()?.to_string_lossy().into_owned())).unwrap_or_else(|| "~".into())
}

/// Whether a line in the list of drives begins with a letter like "C:". A key opens
/// such a drive even if the name of the user begins with the same one.
pub fn has_letter(line: &str) -> bool {
    matches!(line.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

/// The drive of another computer. Does not connect to it.
pub fn remote(s: &commander_ssh::Server) -> Drive {
    Drive {
        path: crate::fs::root_of(&s.name),
        label: s.name.clone(),
        volume: s.address(),
        total: 0,
        free: 0,
        kind: DriveKind::Remote,
    }
}

/// May take a while when a network drive does not respond, so call it in the
/// background.
pub fn list() -> Vec<Drive> {
    let mut out = disks();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    let phone = |name: String| Drive::place(crate::fs::phone_root(&name), name, DriveKind::Phone);
    out.extend(crate::phone::list().into_iter().map(phone));
    if cfg!(windows) {
        out.push(Drive::place(crate::network::ROOT.into(), crate::tr("Network"), DriveKind::Network));
    }
    out
}

/// What Windows calls the drive of a path. Nobody has to answer for that.
#[cfg(windows)]
fn drive_type(path: &Path) -> Option<u32> {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let Some(Component::Prefix(prefix)) = path.components().next() else { return None };
    match prefix.kind() {
        Prefix::Disk(c) | Prefix::VerbatimDisk(c) => {
            let root = [c as u16, b':' as u16, b'\\' as u16, 0];
            // SAFETY: the name has its end.
            Some(unsafe { GetDriveTypeW(root.as_ptr()) })
        }
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => Some(NETWORK),
        _ => None,
    }
}

#[cfg(windows)]
const NETWORK: u32 = 4;

/// Whether a file is on another computer.
#[cfg(windows)]
pub fn is_network(path: &Path) -> bool {
    drive_type(path) == Some(NETWORK)
}

/// Whether something that is deleted here can go to a recycle bin. Windows has none
/// on flash drives and on other computers.
pub fn has_trash(path: &Path) -> bool {
    #[cfg(test)]
    if path.to_string_lossy().contains("like-a-stick") {
        return false;
    }
    #[cfg(windows)]
    if drive_type(path).is_some_and(|t| t != FIXED) {
        return false;
    }
    !crate::fs::is_remote(path)
}

#[cfg(windows)]
const FIXED: u32 = 3;

#[cfg(not(windows))]
pub fn is_network(_: &Path) -> bool {
    false
}

/// All letters, also those of network drives and of `subst`. A reader without a
/// card or a disc is left out; Windows tells when there is one.
#[cfg(windows)]
fn disks() -> Vec<Drive> {
    use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
    const REMOVABLE: u32 = 2;
    const REMOTE: u32 = 4;
    const CD: u32 = 5;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let text = |b: &[u16]| String::from_utf16_lossy(b.split(|c| *c == 0).next().unwrap_or_default());
    let mut old = 0;
    // No window that asks for a disc.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old) };
    let letters = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for letter in ('A'..='Z').enumerate().filter(|(i, _)| letters >> i & 1 == 1).map(|(_, c)| c) {
        let label = format!("{letter}:");
        let root = format!("{label}\\");
        let path = wide(&root);
        let ty = unsafe { GetDriveTypeW(path.as_ptr()) };
        let kind = match ty {
            REMOVABLE => DriveKind::Removable,
            CD => DriveKind::Disc,
            REMOTE => DriveKind::Share,
            _ => DriveKind::Fixed,
        };
        let mut drive = Drive::place(root.into(), label, kind);
        let mut name = [0u16; 512];
        if ty == REMOTE {
            // The other computer may be off, so it is not asked.
            let mut len = name.len() as u32;
            let code = unsafe { WNetGetConnectionW(wide(&drive.label).as_ptr(), name.as_mut_ptr(), &mut len) };
            if code == 0 {
                drive.volume = text(&name);
            }
            out.push(drive);
            continue;
        }
        let none = std::ptr::null_mut();
        let ready = unsafe {
            GetVolumeInformationW(path.as_ptr(), name.as_mut_ptr(), name.len() as u32, none, none, none, none as _, 0)
        } != 0;
        if ready {
            drive.volume = text(&name);
            unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut drive.free, &mut drive.total, std::ptr::null_mut()) };
        } else if matches!(kind, DriveKind::Removable | DriveKind::Disc) {
            continue;
        }
        out.push(drive);
    }
    unsafe { SetThreadErrorMode(old, std::ptr::null_mut()) };
    out
}

#[cfg(not(windows))]
fn disks() -> Vec<Drive> {
    let disks =
        Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage());
    let mut out: Vec<Drive> = Vec::new();
    for d in disks.list() {
        let path = d.mount_point().to_path_buf();
        if out.iter().any(|x| x.path == path) || is_service(&path) {
            continue;
        }
        let label = match path.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => "/".into(),
        };
        out.push(Drive {
            path,
            label,
            volume: d.name().to_string_lossy().into_owned(),
            total: d.total_space(),
            free: d.available_space(),
            kind: match d.kind() {
                _ if is_share(&d.file_system().to_string_lossy()) => DriveKind::Share,
                _ if ["iso9660", "udf", "cd9660"].iter().any(|s| d.file_system() == *s) => DriveKind::Disc,
                DiskKind::HDD | DiskKind::SSD if !d.is_removable() => DriveKind::Fixed,
                _ if d.is_removable() => DriveKind::Removable,
                _ => DriveKind::Fixed,
            },
        });
    }
    out
}

/// File systems of other computers.
#[cfg(not(windows))]
fn is_share(system: &str) -> bool {
    ["nfs", "cifs", "smb", "afpfs", "webdav", "davfs", "fuse.sshfs"].iter().any(|s| system.starts_with(s))
}

/// Mounts that nobody browses.
#[cfg(not(windows))]
fn is_service(p: &Path) -> bool {
    ["/boot", "/snap", "/var/snap", "/System/Volumes", "/run", "/dev"]
        .iter()
        .any(|s| p.starts_with(s) && !p.starts_with("/run/media"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_places() {
        let usb = Drive::place("X:\\".into(), "X:".into(), DriveKind::Removable);
        let phone = Drive::place(crate::fs::phone_root("phone"), "phone".into(), DriveKind::Phone);
        let net = Drive::place(r"\\".into(), "Network".into(), DriveKind::Network);
        let nas = commander_ssh::Server { name: "nas".into(), ..Default::default() };
        let list = with_computers(vec![usb, phone, net], &[nas.clone()]);
        let list = with_computers(list, &[nas]);
        let labels: Vec<&str> = list.iter().map(|d| &*d.label).collect();
        assert_eq!(labels, ["X:", "phone", "nas", "Network"]);
        let dir = crate::fs::typed("phone://phone/Internal/DCIM").unwrap();
        assert!(list[1].has(&dir) && !list[3].has(&dir) && !list[2].has(&dir));
        assert_eq!(list[3].has(Path::new(r"\\nas\music")), cfg!(windows));
        // The folder of the user is the first one, and only once.
        let named = with_home(with_home(list.clone(), true), true);
        assert_eq!((named.len(), named[0].kind, &named[1..]), (5, DriveKind::Home, &list[..]));
        assert!(!named[0].label.is_empty() && named[0].label != "~" && named[0].path.is_dir());
        let bare = with_home(named, false);
        if cfg!(windows) {
            assert_eq!(bare, list);
        } else {
            assert_eq!((bare.len(), &*bare[0].label), (5, "~"));
        }
        assert!(has_letter("C:  Windows") && has_letter("d:") && !has_letter("Carl") && !has_letter("") && !has_letter("~"));
        assert!(!list[1].is_gone(&list) && list[1].is_gone(&list[2..]) && !list[3].is_gone(&[]));
    }
}
