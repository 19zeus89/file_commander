//! Images of discs as drives of the system. It is the system that shows them: the
//! same happens after a double click in its own file manager.

use std::io;
use std::path::{Path, PathBuf};

/// Makes a drive of an image and tells where it is. One that is a drive already is
/// only looked for. This takes a moment, so call it in the background.
pub fn mount(image: &Path) -> io::Result<PathBuf> {
    if crate::fs::is_remote(image) {
        let text = crate::tr("Only an image on this computer can become a drive; copy it first");
        return Err(io::Error::new(io::ErrorKind::Unsupported, text));
    }
    system::mount(image)
}

/// Takes the disc out of its drive; a drive made of an image goes away.
pub fn eject(root: &Path) -> io::Result<()> {
    system::eject(root)
}

#[cfg(windows)]
pub use system::image_of;

#[cfg(windows)]
mod system {
    use super::*;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::Storage::Vhd::*;
    use windows_sys::Win32::System::Ioctl::IOCTL_STORAGE_EJECT_MEDIA;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    fn wide(p: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        p.as_ref().encode_wide().chain([0]).collect()
    }

    fn check(code: WIN32_ERROR) -> io::Result<()> {
        if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
    }

    /// Such as `\\.\CDROM1`; an error if the image is not a drive yet.
    fn device(disk: &Handle) -> io::Result<String> {
        let mut name = [0u16; 260];
        let mut size = std::mem::size_of_val(&name) as u32;
        check(unsafe { GetVirtualDiskPhysicalPath(disk.0, &mut size, name.as_mut_ptr()) })?;
        Ok(String::from_utf16_lossy(name.split(|c| *c == 0).next().unwrap_or_default()))
    }

    /// The letter of a device.
    fn letter(device: &str) -> Option<PathBuf> {
        let wanted = device.trim_start_matches(r"\\.\").to_lowercase();
        ('A'..='Z').find_map(|c| {
            let mut name = [0u16; 260];
            let n = unsafe { QueryDosDeviceW(wide(format!("{c}:")).as_ptr(), name.as_mut_ptr(), name.len() as u32) };
            let text = String::from_utf16_lossy(name[..n as usize].split(|c| *c == 0).next()?);
            (text.to_lowercase().strip_prefix(r"\device\") == Some(&wanted)).then(|| format!("{c}:\\").into())
        })
    }

    fn open(image: &Path, access: VIRTUAL_DISK_ACCESS_MASK) -> io::Result<Handle> {
        let kind = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };
        let mut disk = null_mut();
        check(unsafe { OpenVirtualDisk(&kind, wide(image).as_ptr(), access, OPEN_VIRTUAL_DISK_FLAG_NONE, null(), &mut disk) })?;
        Ok(Handle(disk))
    }

    /// The drive goes away, not only what is in it.
    fn detach(image: &Path) -> io::Result<()> {
        let disk = open(image, VIRTUAL_DISK_ACCESS_DETACH)?;
        check(unsafe { DetachVirtualDisk(disk.0, DETACH_VIRTUAL_DISK_FLAG_NONE, 0) })
    }

    /// Waits for the letter of a device and for the files, which come a little later.
    fn place(device: &str) -> io::Result<PathBuf> {
        const NOT_READY: Option<i32> = Some(ERROR_NOT_READY as i32);
        let start = Instant::now();
        loop {
            let root = letter(device);
            let files = root.as_ref().map(std::fs::read_dir);
            match (root, files) {
                (Some(root), Some(Ok(_))) => return Ok(root),
                // Nothing is in the drive.
                (_, Some(Err(e))) if e.raw_os_error() == NOT_READY && start.elapsed() > Duration::from_secs(3) => return Err(e),
                _ => {}
            }
            if start.elapsed() > Duration::from_secs(15) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, crate::tr("The system has not given the image a drive letter")));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn mount(image: &Path) -> io::Result<PathBuf> {
        let mut disk = open(image, VIRTUAL_DISK_ACCESS_READ)?;
        if let Ok(there) = device(&disk) {
            match place(&there) {
                // Another program has only opened the drive, so the image has to be put in again.
                Err(e) if e.raw_os_error() == Some(ERROR_NOT_READY as i32) => {
                    drop(disk);
                    detach(image)?;
                    disk = open(image, VIRTUAL_DISK_ACCESS_READ)?;
                }
                root => return root,
            }
        }
        // It stays until it is ejected, also when this program has ended.
        let how = ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME;
        check(unsafe { AttachVirtualDisk(disk.0, null_mut(), how, 0, null(), null()) })?;
        place(&device(&disk)?)
    }

    /// The file that a drive is made of; `None` for a disc in a real drive.
    pub fn image_of(drive: &Path) -> Option<PathBuf> {
        let drive = volume(drive, 0).ok()?;
        // The names follow the entries in the same memory, which has to be aligned for them.
        let mut room = [0u64; 1024];
        let info = room.as_mut_ptr().cast::<STORAGE_DEPENDENCY_INFO>();
        let mut used = 0;
        // SAFETY: the memory is large enough for what Windows is told, and it is not
        // moved while its entries and names are read. Each name ends with a zero.
        unsafe {
            (*info).Version = STORAGE_DEPENDENCY_INFO_VERSION_2;
            let size = std::mem::size_of_val(&room) as u32;
            let flags = GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES;
            check(GetStorageDependencyInformation(drive.0, flags, size, info, &mut used)).ok()?;
            let first = (&raw const (*info).Anonymous).cast::<STORAGE_DEPENDENCY_INFO_TYPE_2>();
            let entries = std::slice::from_raw_parts(first, (*info).NumberEntries as usize);
            // The image may itself be on a disk that is a file.
            let entry = entries.iter().min_by_key(|e| e.AncestorLevel)?;
            if entry.VirtualStorageType.DeviceId != VIRTUAL_STORAGE_TYPE_DEVICE_ISO {
                return None;
            }
            let text = |p: *const u16| {
                let len = if p.is_null() { 0 } else { (0..).take_while(|i| *p.add(*i) != 0).count() };
                std::ffi::OsString::from_wide(if len == 0 { &[] } else { std::slice::from_raw_parts(p, len) })
            };
            let mut path = text(entry.HostVolumeName);
            path.push(text(entry.DependentVolumeRelativePath));
            Some(path.into())
        }
    }

    /// A drive itself, not its files.
    fn volume(root: &Path, access: GENERIC_ACCESS_RIGHTS) -> io::Result<Handle> {
        let letter = root.to_string_lossy();
        let name = format!(r"\\.\{}", letter.trim_end_matches('\\'));
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let drive = unsafe { CreateFileW(wide(name).as_ptr(), access, share, null(), OPEN_EXISTING, 0, null_mut()) };
        if drive == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(Handle(drive)) }
    }

    /// Whether there is such a drive, with something in it or not.
    pub fn has_letter(root: &Path) -> bool {
        const NO_SUCH_DRIVE: u32 = 1;
        unsafe { GetDriveTypeW(wide(root).as_ptr()) != NO_SUCH_DRIVE }
    }

    pub fn eject(root: &Path) -> io::Result<()> {
        if let Some(image) = image_of(root) {
            detach(&image)?;
            // The letter stays a little longer than the files, and would be listed again.
            let start = Instant::now();
            while has_letter(root) && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(20));
            }
            return Ok(());
        }
        open_tray(root)
    }

    /// A real drive gives its disc back. A drive made of an image would stay, but empty.
    pub fn open_tray(root: &Path) -> io::Result<()> {
        let drive = volume(root, GENERIC_READ)?;
        let mut n = 0;
        let done = unsafe { DeviceIoControl(drive.0, IOCTL_STORAGE_EJECT_MEDIA, null(), 0, null_mut(), 0, &mut n, null_mut()) };
        if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;
    use std::process::Command;

    fn run(program: &str, args: &[&std::ffi::OsStr]) -> io::Result<String> {
        let out = Command::new(program).args(args).output()?;
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            false => Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string())),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn mount(image: &Path) -> io::Result<PathBuf> {
        let out = run("hdiutil", &["attach".as_ref(), "-readonly".as_ref(), image.as_os_str()])?;
        // The place is the last column of the line that has one.
        let place = out.lines().filter_map(|l| l.split('\t').next_back()).map(str::trim).find(|p| p.starts_with('/') && !p.starts_with("/dev"));
        place.map(Into::into).ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    #[cfg(target_os = "macos")]
    pub fn eject(root: &Path) -> io::Result<()> {
        run("hdiutil", &["detach".as_ref(), root.as_os_str()]).map(|_| ())
    }

    /// The disk service of the desktops: "Mapped file x as /dev/loop0."
    #[cfg(not(target_os = "macos"))]
    pub fn mount(image: &Path) -> io::Result<PathBuf> {
        let device = |out: &str| {
            let word = out.split_whitespace().find(|w| w.starts_with("/dev/"));
            word.map(|w| w.trim_end_matches('.').to_string()).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        };
        let out = run("udisksctl", &["loop-setup".as_ref(), "-r".as_ref(), "-f".as_ref(), image.as_os_str()])?;
        let loop_device = device(&out)?;
        // The desktop may have been quicker, and says so in its error.
        let out = run("udisksctl", &["mount".as_ref(), "-b".as_ref(), loop_device.as_ref()]).unwrap_or_else(|e| e.to_string());
        let at = out.rfind(" at ").map(|i| out[i + 4..].trim().trim_matches(['`', '\'', '.']).to_string());
        at.filter(|p| p.starts_with('/')).map(Into::into).ok_or_else(|| io::Error::other(out))
    }

    #[cfg(not(target_os = "macos"))]
    pub fn eject(root: &Path) -> io::Result<()> {
        let source = run("findmnt", &["-n".as_ref(), "-o".as_ref(), "SOURCE".as_ref(), root.as_os_str()])?;
        let source: &std::ffi::OsStr = source.trim().as_ref();
        run("udisksctl", &["unmount".as_ref(), "-b".as_ref(), source])?;
        run("udisksctl", &["loop-delete".as_ref(), "-b".as_ref(), source]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drive appears on this computer for a moment: `ISO` is the path of an image.
    #[test]
    #[ignore = "makes a drive"]
    fn there_and_back() {
        let image = PathBuf::from(std::env::var("ISO").unwrap());
        let root = mount(&image).unwrap();
        let again = mount(&image).unwrap();
        let there = std::fs::read_dir(&root).unwrap().count();
        let kind = crate::drives::list().into_iter().find(|d| d.path == root).map(|d| d.kind);
        #[cfg(windows)]
        assert!(crate::fsutil::same_file(&image_of(&root).unwrap(), &image));
        eject(&root).unwrap();
        println!("{root:?} {kind:?}, {there} items");
        assert!(root == again && there > 0 && kind == Some(crate::drives::DriveKind::Disc));
        // No empty drive is left behind.
        assert!(!has_letter(&root), "{root:?} is still there");
        assert!(crate::drives::list().iter().all(|d| d.path != root));
    }

    /// Asked in another way than the program does it.
    #[cfg(windows)]
    fn has_letter(root: &Path) -> bool {
        let letters = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        letters >> (root.to_string_lossy().as_bytes()[0] - b'A') & 1 == 1
    }

    #[cfg(not(windows))]
    fn has_letter(root: &Path) -> bool {
        std::fs::read_dir(root).is_ok()
    }

    /// Another program has taken the disc out and left the drive.
    #[test]
    #[cfg(windows)]
    #[ignore = "makes a drive"]
    fn an_empty_drive_is_used_again() {
        let image = PathBuf::from(std::env::var("ISO").unwrap());
        let root = mount(&image).unwrap();
        system::open_tray(&root).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(std::fs::read_dir(&root).is_err() && has_letter(&root));
        let root = mount(&image).unwrap();
        assert!(std::fs::read_dir(&root).unwrap().count() > 0);
        eject(&root).unwrap();
        assert!(!has_letter(&root));
    }

    #[test]
    #[cfg(windows)]
    fn a_disk_is_not_an_image() {
        assert_eq!(image_of(Path::new("C:\\")), None);
        assert_eq!(image_of(Path::new("no such drive")), None);
    }
}
