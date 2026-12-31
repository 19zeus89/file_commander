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
mod system {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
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

    pub fn mount(image: &Path) -> io::Result<PathBuf> {
        let kind = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };
        let mut disk = null_mut();
        let access = VIRTUAL_DISK_ACCESS_READ;
        check(unsafe { OpenVirtualDisk(&kind, wide(image).as_ptr(), access, OPEN_VIRTUAL_DISK_FLAG_NONE, null(), &mut disk) })?;
        let disk = Handle(disk);
        let device = device(&disk).or_else(|_| {
            // It stays until it is ejected, also when this program has ended.
            let how = ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME;
            check(unsafe { AttachVirtualDisk(disk.0, null_mut(), how, 0, null(), null()) })?;
            device(&disk)
        })?;
        let start = Instant::now();
        loop {
            // The files are there a little later than the letter.
            if let Some(root) = letter(&device).filter(|r| std::fs::read_dir(r).is_ok()) {
                return Ok(root);
            }
            if start.elapsed() > Duration::from_secs(15) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, crate::tr("The system has not given the image a drive letter")));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn eject(root: &Path) -> io::Result<()> {
        let letter = root.to_string_lossy();
        let name = format!(r"\\.\{}", letter.trim_end_matches('\\'));
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let drive = unsafe { CreateFileW(wide(name).as_ptr(), GENERIC_READ, share, null(), OPEN_EXISTING, 0, null_mut()) };
        if drive == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let drive = Handle(drive);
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
        eject(&root).unwrap();
        println!("{root:?} {kind:?}, {there} items");
        assert!(root == again && there > 0 && kind == Some(crate::drives::DriveKind::Disc));
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(std::fs::read_dir(&root).is_err());
    }
}
