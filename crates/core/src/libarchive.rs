//! Reading of CAB, ISO and old RAR archives with the archive library of the system.
//! Windows 11 and macOS have it, on Linux nearly every system does.

use crate::archive::{norm, unix_time, unreadable, Item, Part};
use crate::fs::File;
use crate::tr;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Rar,
    Cab,
    Iso,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Rar => "RAR",
            Kind::Cab => "CAB",
            Kind::Iso => "ISO",
        }
    }

    /// As the library calls it.
    fn module(self) -> &'static CStr {
        match self {
            Kind::Rar => c"rar",
            Kind::Cab => c"cab",
            Kind::Iso => c"iso9660",
        }
    }
}

/// Names come in the wide characters of the system: those in bytes depend on its
/// language and would be lost.
#[cfg(windows)]
type Wide = u16;
#[cfg(not(windows))]
type Wide = u32;

type Archive = *mut c_void;
type Entry = *mut c_void;
type OnRead = extern "C" fn(Archive, *mut c_void, *mut *const c_void) -> isize;
type OnSeek = extern "C" fn(Archive, *mut c_void, i64, c_int) -> i64;
type OnSkip = extern "C" fn(Archive, *mut c_void, i64) -> i64;

macro_rules! library {
    ($($name:ident: fn($($arg:ty),*) -> $out:ty;)*) => {
        #[allow(non_snake_case)]
        struct Library {
            /// Keeps the functions in the memory.
            _library: libloading::Library,
            $($name: unsafe extern "C" fn($($arg),*) -> $out,)*
        }

        impl Library {
            fn load() -> Option<Library> {
                let library = find()?;
                unsafe {
                    Some(Library {
                        $($name: *library.get(concat!(stringify!($name), "\0").as_bytes()).ok()?,)*
                        _library: library,
                    })
                }
            }
        }
    };
}

library! {
    archive_read_new: fn() -> Archive;
    archive_read_free: fn(Archive) -> c_int;
    archive_read_set_option: fn(Archive, *const c_char, *const c_char, *const c_char) -> c_int;
    archive_read_set_read_callback: fn(Archive, OnRead) -> c_int;
    archive_read_set_seek_callback: fn(Archive, OnSeek) -> c_int;
    archive_read_set_skip_callback: fn(Archive, OnSkip) -> c_int;
    archive_read_set_callback_data: fn(Archive, *mut c_void) -> c_int;
    archive_read_open1: fn(Archive) -> c_int;
    archive_read_next_header: fn(Archive, *mut Entry) -> c_int;
    archive_read_data: fn(Archive, *mut c_void, usize) -> isize;
    archive_error_string: fn(Archive) -> *const c_char;
    archive_entry_pathname_w: fn(Entry) -> *const Wide;
    archive_entry_symlink_w: fn(Entry) -> *const Wide;
    archive_entry_hardlink_w: fn(Entry) -> *const Wide;
    archive_entry_mode: fn(Entry) -> u32;
    archive_entry_size: fn(Entry) -> i64;
    archive_entry_mtime: fn(Entry) -> i64;
    archive_entry_mtime_is_set: fn(Entry) -> c_int;
}

#[cfg(windows)]
fn find() -> Option<libloading::Library> {
    use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // Only the one of the system, a file with this name may lie anywhere.
    unsafe { Library::load_with_flags("archiveint.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok().map(Into::into)
}

#[cfg(not(windows))]
fn find() -> Option<libloading::Library> {
    let names = match cfg!(target_os = "macos") {
        true => &["/usr/lib/libarchive.2.dylib", "libarchive.dylib"][..],
        false => &["libarchive.so.13", "libarchive.so"],
    };
    #[cfg(unix)]
    unsafe {
        // Without this the library knows only Latin letters.
        libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
    }
    names.iter().find_map(|n| unsafe { libloading::Library::new(n) }.ok())
}

fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY.get_or_init(Library::load).as_ref()
}

/// What the library reads from.
struct Client {
    file: File,
    size: u64,
    at: u64,
    buffer: Vec<u8>,
    trouble: Option<io::Error>,
}

const FAILED: i64 = -30;

impl Client {
    fn note<T>(&mut self, r: io::Result<T>) -> Option<T> {
        r.map_err(|e| self.trouble = Some(e)).ok()
    }

    fn go(&mut self, to: u64) -> Option<u64> {
        let r = self.file.seek(SeekFrom::Start(to));
        self.at = self.note(r)?;
        Some(self.at)
    }
}

extern "C" fn on_read(_: Archive, client: *mut c_void, out: *mut *const c_void) -> isize {
    let c = unsafe { &mut *(client as *mut Client) };
    let r = c.file.read(&mut c.buffer);
    let Some(n) = c.note(r) else { return FAILED as isize };
    c.at += n as u64;
    unsafe { *out = c.buffer.as_ptr().cast() };
    n as isize
}

extern "C" fn on_seek(_: Archive, client: *mut c_void, offset: i64, from: c_int) -> i64 {
    let c = unsafe { &mut *(client as *mut Client) };
    let base = [0, c.at, c.size].get(from as usize).copied().unwrap_or(0);
    base.checked_add_signed(offset).and_then(|to| c.go(to)).map_or(FAILED, |at| at as i64)
}

extern "C" fn on_skip(_: Archive, client: *mut c_void, request: i64) -> i64 {
    let c = unsafe { &mut *(client as *mut Client) };
    // More than there is must not be promised.
    let n = (request.max(0) as u64).min(c.size.saturating_sub(c.at));
    match n {
        0 => 0,
        n => c.go(c.at + n).map_or(FAILED, |_| n as i64),
    }
}

struct Reader {
    lib: &'static Library,
    archive: Archive,
    client: *mut Client,
    kind: Kind,
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            (self.lib.archive_read_free)(self.archive);
            drop(Box::from_raw(self.client));
        }
    }
}

fn too_old(kind: Kind) -> io::Error {
    let text = tr("The library of this system cannot open {} archives").replace("{}", kind.name());
    io::Error::new(io::ErrorKind::Unsupported, text)
}

fn text(p: *const c_char) -> Option<String> {
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn wide(p: *const Wide) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(p, (0..).take_while(|i| *p.add(*i) != 0).count()) };
    #[cfg(windows)]
    return Some(String::from_utf16_lossy(text));
    #[cfg(not(windows))]
    Some(text.iter().map(|c| char::from_u32(*c).unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}

impl Reader {
    fn open(path: &Path, kind: Kind, names: Option<&str>) -> io::Result<Reader> {
        let lib = library().ok_or_else(|| too_old(kind))?;
        let mut file = File::open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        file.rewind()?;
        let client = Client { file, size, at: 0, buffer: vec![0; 1 << 17], trouble: None };
        let archive = unsafe { (lib.archive_read_new)() };
        if archive.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let r = Reader { lib, archive, client: Box::into_raw(Box::new(client)), kind };
        unsafe {
            type Support = unsafe extern "C" fn(Archive) -> c_int;
            let name = format!("archive_read_support_format_{}\0", kind.module().to_string_lossy());
            let support = lib._library.get::<Support>(name.as_bytes()).map_err(|_| too_old(kind))?;
            support(archive);
            if let Some(names) = names.and_then(|n| CString::new(n).ok()) {
                (lib.archive_read_set_option)(archive, kind.module().as_ptr(), c"hdrcharset".as_ptr(), names.as_ptr());
            }
            (lib.archive_read_set_read_callback)(archive, on_read);
            (lib.archive_read_set_seek_callback)(archive, on_seek);
            (lib.archive_read_set_skip_callback)(archive, on_skip);
            (lib.archive_read_set_callback_data)(archive, r.client.cast());
            if (lib.archive_read_open1)(archive) < 0 {
                return Err(r.trouble());
            }
        }
        Ok(r)
    }

    fn trouble(&self) -> io::Error {
        if let Some(e) = unsafe { &mut *self.client }.trouble.take() {
            return e;
        }
        let words = text(unsafe { (self.lib.archive_error_string)(self.archive) }).unwrap_or_default();
        let lower = words.to_lowercase();
        if self.kind == Kind::Rar && ["encrypt", "password"].iter().any(|w| lower.contains(w)) {
            let text = tr("RAR archives of the old format (before version 5) cannot be opened if they have a password");
            return io::Error::new(io::ErrorKind::Unsupported, text);
        }
        unreadable(self.kind.name(), words)
    }

    /// The next file and what it shares its contents with.
    fn next(&mut self) -> io::Result<Option<(Part, Option<String>)>> {
        let mut e: Entry = null_mut();
        match unsafe { (self.lib.archive_read_next_header)(self.archive, &mut e) } {
            1 => return Ok(None),
            // A warning, mostly about a name that cannot be shown.
            0 | -20 if !e.is_null() => {}
            _ => return Err(self.trouble()),
        }
        let l = self.lib;
        unsafe {
            let mode = (l.archive_entry_mode)(e) & 0xffff;
            let modified = ((l.archive_entry_mtime_is_set)(e) != 0).then(|| (l.archive_entry_mtime)(e));
            let same = wide((l.archive_entry_hardlink_w)(e)).map(|p| norm(&p));
            let is_dir = mode & 0o170000 == 0o040000;
            let part = Part {
                item: Item {
                    path: norm(&wide((l.archive_entry_pathname_w)(e)).unwrap_or_default()),
                    is_dir,
                    size: if is_dir { 0 } else { (l.archive_entry_size)(e).max(0) as u64 },
                    modified: modified.and_then(|t| u64::try_from(t).ok()).map(unix_time),
                },
                // Nobody has set the rights in a cabinet or on a disc.
                mode: None,
                link: wide((l.archive_entry_symlink_w)(e)).filter(|_| mode & 0o170000 == 0o120000),
            };
            Ok(Some((part, same)))
        }
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe { (self.lib.archive_read_data)(self.archive, buf.as_mut_ptr().cast(), buf.len()) };
        usize::try_from(n).map_err(|_| self.trouble())
    }
}

/// Everything in the archive. The library finds out about names without contents.
pub fn list(path: &Path, kind: Kind, names: Option<&str>) -> io::Result<Vec<Item>> {
    let mut r = Reader::open(path, kind, names)?;
    let mut out: Vec<Item> = Vec::new();
    let mut sizes = std::collections::HashMap::new();
    while let Some((mut part, same)) = r.next()? {
        match same {
            Some(same) => part.item.size = sizes.get(&same).copied().unwrap_or(0),
            None => drop(sizes.insert(part.item.path.clone(), part.item.size)),
        }
        out.push(part.item);
    }
    Ok(out)
}

/// Gives the wanted files one after another until the function says `false`.
pub fn each(
    path: &Path,
    kind: Kind,
    names: Option<&str>,
    wanted: &dyn Fn(&Part) -> bool,
    give: &mut dyn FnMut(&Part, &mut dyn Read) -> io::Result<bool>,
) -> io::Result<()> {
    // A file that is on a disc twice has its contents only once.
    let mut copies: Vec<(Part, String)> = Vec::new();
    let mut r = Reader::open(path, kind, names)?;
    while let Some((part, same)) = r.next()? {
        if !wanted(&part) {
            continue;
        }
        match same {
            Some(same) => copies.push((part, same)),
            None => {
                if !give(&part, &mut r)? {
                    return Ok(());
                }
            }
        }
    }
    while !copies.is_empty() {
        let before = copies.len();
        let mut r = Reader::open(path, kind, names)?;
        while let Some((part, same)) = r.next()? {
            let found = copies.iter().position(|(_, s)| same.is_none() && *s == part.item.path);
            let Some((mut copy, _)) = found.map(|i| copies.swap_remove(i)) else { continue };
            copy.item.size = part.item.size;
            if !give(&copy, &mut r)? {
                return Ok(());
            }
        }
        if copies.len() == before {
            return Err(unreadable(kind.name(), format!("{}: the contents are missing", copies[0].0.item.path)));
        }
    }
    Ok(())
}
