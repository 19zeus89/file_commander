//! The functions of `std::fs` for the files of this computer, of those that are
//! reached over SSH and of phones that are connected by a cable.
//!
//! A remote file has a path, too: `\\ssh:\name\home\user` on Windows and
//! `/ssh:/name/home/user` elsewhere. Nothing real can have such a path, so every
//! part of the program can handle it like any other one, as long as it opens
//! files only here. People see and type `ssh://name/home/user`. The files of a
//! phone are in `\\phone:\name\storage`, shown as `phone://name/storage`.
//!
//! The network is here, too: `\\` has the computers and `\\computer` its shares;
//! what is inside of a share are usual paths for Windows.

use crate::{network, phone, tr};
use commander_ssh as ssh;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub use std::fs::Permissions;

/// The one who has the files that are not on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Computer(String),
    Phone(String),
}

#[cfg(windows)]
const ROOTS: [&str; 2] = [r"\\ssh:\", r"\\phone:\"];
#[cfg(not(windows))]
const ROOTS: [&str; 2] = ["/ssh:/", "/phone:/"];
const SCHEMES: [&str; 2] = ["ssh://", "phone://"];
const SEP: char = std::path::MAIN_SEPARATOR;

/// Marks the attributes of an entry as a Unix mode, on Windows too.
pub const UNIX_MODE: u32 = 1 << 31;

// ---------------------------------------------------------------- Paths

/// A name or a path of the other side as a text: `\` and `:` mean something in
/// the paths of Windows, so they have other characters here (those of Cygwin).
/// Bytes that are no UTF-8 have some of their own.
fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for part in bytes.utf8_chunks() {
        for c in part.valid().chars() {
            out.push(match c {
                '/' => SEP,
                '\\' | ':' if cfg!(windows) => char::from_u32(0xf000 + c as u32).unwrap_or('_'),
                c => c,
            });
        }
        out.extend(part.invalid().iter().map(|b| char::from_u32(0xf700 + *b as u32).unwrap_or('_')));
    }
    out
}

fn decode(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for c in text.chars() {
        match c as u32 {
            _ if c == SEP => out.push(b'/'),
            n @ 0xf780..=0xf7ff => out.push((n - 0xf700) as u8),
            n @ (0xf05c | 0xf03a) if cfg!(windows) => out.push((n - 0xf000) as u8),
            _ => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

/// The path of a file on another computer. Nothing leads above its root.
fn join(host: &Host, path: &[u8]) -> PathBuf {
    let mut parts: Vec<&[u8]> = Vec::new();
    for part in path.split(|b| *b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => drop(parts.pop()),
            p => parts.push(p),
        }
    }
    let parts: Vec<String> = parts.into_iter().map(encode).collect();
    let (at, name) = host.place();
    PathBuf::from(format!("{}{name}{SEP}{}", ROOTS[at], parts.join(std::path::MAIN_SEPARATOR_STR)))
}

/// The name of the computer and the path there.
fn split(path: &Path) -> Option<(Host, Vec<u8>)> {
    // Quick for the local ones.
    let at = root_index(path)?;
    let text = path.as_os_str().to_string_lossy();
    let rest = &text[ROOTS[at].len()..];
    let (name, inner) = rest.split_once(['/', '\\']).unwrap_or((rest, ""));
    let inner = inner.replace(['/', SEP], &SEP.to_string());
    let mut out = vec![b'/'];
    out.extend(decode(inner.trim_matches(SEP)));
    Some((Host::new(at, name), out))
}

fn root_index(path: &Path) -> Option<usize> {
    let bytes = path.as_os_str().as_encoded_bytes();
    ROOTS.iter().position(|r| bytes.starts_with(r.as_bytes()))
}

impl Host {
    fn new(at: usize, name: &str) -> Host {
        if at == 0 { Host::Computer(name.into()) } else { Host::Phone(name.into()) }
    }

    /// The index in `ROOTS` and the name.
    fn place(&self) -> (usize, &str) {
        match self {
            Host::Computer(n) => (0, n),
            Host::Phone(n) => (1, n),
        }
    }

    fn stat(&self, path: &[u8], follow: bool) -> io::Result<Metadata> {
        match self {
            Host::Computer(n) if follow => ssh::stat(n, path).map(Metadata::Remote).map_err(readable),
            Host::Computer(n) => ssh::lstat(n, path).map(Metadata::Remote).map_err(readable),
            Host::Phone(n) => phone::stat(n, path).map(Metadata::Plain),
        }
    }
}

/// Who has the file if it is not this computer.
pub fn host(path: &Path) -> Option<Host> {
    split(path).map(|s| s.0)
}

/// A short name of a directory for a tab or a button.
pub fn label(path: &Path) -> String {
    match (split(path), network::label(path)) {
        (Some((host, inner)), _) if inner == b"/" => host.place().1.to_string(),
        (None, Some(name)) => name,
        _ => match path.file_name() {
            Some(n) => show_name(n),
            None => show(path),
        },
    }
}

/// Something that has a place in the list but cannot be deleted or moved: a
/// computer of the network, its share, the storage of a phone. Deleting one would
/// delete everything in it.
pub fn is_fixed(path: &Path) -> bool {
    match split(path) {
        Some((Host::Phone(_), inner)) => inner.iter().filter(|b| **b == b'/').count() < 2,
        Some(_) => false,
        None => network::place(path).is_some() || parent(path).is_some_and(|p| network::place(p).is_some()),
    }
}

/// The name of the computer that is reached over SSH.
pub fn computer(path: &Path) -> Option<String> {
    match host(path)? {
        Host::Computer(name) => Some(name),
        Host::Phone(_) => None,
    }
}

/// The system does not know the path, only the functions here do.
pub fn is_remote(path: &Path) -> bool {
    root_index(path).is_some()
}

/// Whether a computer has the file that is reached over SSH.
pub fn is_computer(path: &Path) -> bool {
    root_index(path) == Some(0)
}

/// Whether there is no connection to the other computer, so that nobody knows what has
/// become of the last request.
pub fn is_lost(e: &io::Error) -> bool {
    ssh::problem(e).is_some()
}

/// Deletes an unfinished file of this program. If its computer cannot be reached, this
/// is done when it is there again. Tells whether the file is gone now.
pub fn discard(path: &Path) -> bool {
    match remove_file(path) {
        Ok(()) => true,
        Err(e) if is_lost(&e) => match split(path) {
            Some((Host::Computer(n), p)) => ssh::remove_soon(&n, &p),
            _ => false,
        },
        Err(_) => is_missing(path),
    }
}

/// Nothing is there. That it cannot be looked at is something else.
pub fn is_missing(path: &Path) -> bool {
    symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Where the old version of a file is, if the connection was lost while it was replaced.
pub fn put_aside(path: &Path) -> Option<PathBuf> {
    match split(path)? {
        (Host::Computer(n), p) => ssh::put_aside(&n, &p).map(|old| join(&Host::Computer(n), &old)),
        _ => None,
    }
}

/// Whether a phone has the file.
pub fn is_phone(path: &Path) -> bool {
    matches!(split(path), Some((Host::Phone(_), _)))
}

/// The root directory of another computer.
pub fn root_of(name: &str) -> PathBuf {
    join(&Host::Computer(name.into()), b"/")
}

pub fn phone_root(name: &str) -> PathBuf {
    join(&Host::Phone(name.into()), b"/")
}

/// The directory where the drive of another computer opens. Connects to it.
pub fn start_dir(name: &str) -> io::Result<PathBuf> {
    ssh::start_folder(name).map(|p| join(&Host::Computer(name.into()), &p))
}

/// As people see it.
pub fn show(path: &Path) -> String {
    match split(path) {
        Some((host, inner)) => {
            let (at, name) = host.place();
            format!("{}{name}{}", SCHEMES[at], String::from_utf8_lossy(&inner))
        }
        None => path.display().to_string(),
    }
}

/// A name for people that may be a part of a remote path.
pub fn show_name(name: &OsStr) -> String {
    let text = name.to_string_lossy();
    match text.contains(['\u{f05c}', '\u{f03a}']) || text.contains(|c| matches!(c, '\u{f780}'..='\u{f7ff}')) {
        true => String::from_utf8_lossy(&decode(&text)).into_owned(),
        false => text.into_owned(),
    }
}

/// `ssh://name/path` or `phone://name/path` as somebody has typed it.
pub fn typed(text: &str) -> Option<PathBuf> {
    let (at, rest) = SCHEMES.iter().enumerate().find_map(|(i, s)| {
        text.strip_prefix(s).or_else(|| text.strip_prefix(&s.replace('/', "\\"))).map(|r| (i, r))
    })?;
    let (name, inner) = rest.split_once(['/', '\\']).unwrap_or((rest, ""));
    (!name.is_empty()).then(|| join(&Host::new(at, name), &slashes(inner)))
}

/// People who use Windows may type both signs.
fn slashes(text: &str) -> Vec<u8> {
    if cfg!(windows) { text.replace('\\', "/").into_bytes() } else { text.as_bytes().to_vec() }
}

/// A path that somebody has typed while in a remote directory.
pub fn typed_in(base: &Path, text: &str) -> Option<PathBuf> {
    let (name, inner) = split(base)?;
    let text = slashes(text);
    Some(match text.starts_with(b"/") {
        true => join(&name, &text),
        false => join(&name, &[&inner[..], b"/", &text].concat()),
    })
}

/// The directory above; none above the root of another computer.
pub fn parent(path: &Path) -> Option<&Path> {
    if let Some(up) = network::parent(path) {
        return up;
    }
    match split(path) {
        Some((_, inner)) if inner == b"/" => None,
        _ => path.parent(),
    }
}

/// The path and all directories above it.
pub fn ancestors(path: &Path) -> impl Iterator<Item = &Path> {
    std::iter::successors(Some(path), |p| parent(p))
}

/// The file in the directory. Unlike [`Path::join`] a name can never lead out of
/// it, whatever another computer calls its files.
pub fn child(dir: &Path, name: &str) -> PathBuf {
    match split(dir) {
        Some((host, inner)) => join(&host, &[&inner[..], b"/", name.as_bytes()].concat()),
        None if network::place(dir).is_some() => network::child(dir, name),
        None => dir.join(name),
    }
}

/// A new name for `from` was typed as people see the old one, where `\u{fffd}` stands for
/// what is no UTF-8. These bytes come back.
pub fn renamed(from: &Path, to: PathBuf) -> PathBuf {
    let Some(new) = to.file_name().map(show_name).filter(|n| n.contains('\u{fffd}')) else { return to };
    let Some(name) = name_bytes(from).filter(|n| std::str::from_utf8(n).is_err()) else { return to };
    let name = bring_back(&name, &new);
    let dir = parent(&to).map(Path::to_path_buf).unwrap_or_default();
    match split(&dir) {
        Some((host, inner)) => join(&host, &[&inner[..], b"/", &name].concat()),
        #[cfg(unix)]
        None => dir.join(<OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&name)),
        #[cfg(not(unix))]
        None => to,
    }
}

/// The last part of a path as its file system has it.
fn name_bytes(path: &Path) -> Option<Vec<u8>> {
    match split(path) {
        Some((_, inner)) => inner.rsplit(|b| *b == b'/').next().map(<[u8]>::to_vec),
        #[cfg(unix)]
        None => path.file_name().map(|n| std::os::unix::ffi::OsStrExt::as_bytes(n).to_vec()),
        #[cfg(not(unix))]
        None => None,
    }
}

fn bring_back(old: &[u8], new: &str) -> Vec<u8> {
    // Each letter as it is seen, and as it is.
    let mut letters: Vec<(char, Vec<u8>)> = Vec::new();
    for part in old.utf8_chunks() {
        letters.extend(part.valid().chars().map(|c| (c, c.to_string().into_bytes())));
        if !part.invalid().is_empty() {
            letters.push(('\u{fffd}', part.invalid().to_vec()));
        }
    }
    let new: Vec<char> = new.chars().collect();
    let same = |a: &(&(char, Vec<u8>), &char)| a.0 .0 == *a.1;
    let start = letters.iter().zip(&new).take_while(same).count();
    let end = letters[start..].iter().rev().zip(new[start..].iter().rev()).take_while(same).count();
    let mut lost = letters[start..letters.len() - end].iter().filter(|l| l.0 == '\u{fffd}').map(|l| l.1.clone());
    let mut out: Vec<u8> = letters[..start].iter().flat_map(|l| l.1.clone()).collect();
    for c in &new[start..new.len() - end] {
        let known = (*c == '\u{fffd}').then(|| lost.next()).flatten();
        out.extend(known.unwrap_or_else(|| c.to_string().into_bytes()));
    }
    out.extend(letters[letters.len() - end..].iter().flat_map(|l| l.1.clone()));
    out
}

/// How a file of another computer can be called in this directory.
pub fn fitting_name(name: &OsStr, dir: &Path) -> OsString {
    if is_remote(dir) {
        return name.to_os_string();
    }
    let shown = show_name(name);
    if !cfg!(windows) || !shown.contains(|c: char| c < ' ' || r#"\/:*?"<>|"#.contains(c)) && !shown.ends_with(['.', ' ']) {
        return if shown == name.to_string_lossy() { name.to_os_string() } else { shown.into() };
    }
    let good = |c: char| if c < ' ' || r#"\/:*?"<>|"#.contains(c) { '_' } else { c };
    let mut name: String = shown.chars().map(good).collect();
    if name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    name.into()
}

// ---------------------------------------------------------------- Errors

/// The errors of a connection in the language of the user.
pub fn explain(p: &ssh::Problem) -> String {
    use ssh::Problem as P;
    let with = |text: &str, detail: &str| match detail {
        "" => tr(text),
        d => format!("{}: {d}", tr(text)),
    };
    match p {
        P::Unknown => tr("There is no such computer in the settings"),
        P::NeedSecret { .. } => tr("A password is needed; choose the drive to enter it"),
        P::NewKey { .. } => tr("The computer is not known yet; choose the drive to check its key"),
        P::ChangedKey { .. } => tr("The key of the computer has changed"),
        P::Unreachable(e) if e == "timeout" => tr("The computer does not answer"),
        P::Unreachable(e) => with("The computer cannot be reached", e),
        P::Refused(e) => with("The computer has refused the login", e),
        P::BadKey(e) => with("The key file cannot be used", e),
        P::Lost => tr("The connection to the computer is lost"),
    }
}

fn readable(e: io::Error) -> io::Error {
    if ssh::problem(&e).is_some() || e.get_ref().is_some() {
        return e;
    }
    // This computer would tell its own text; the other one has told only a code.
    match e.kind() {
        io::ErrorKind::NotFound => io::Error::new(e.kind(), tr("There is no such file or folder")),
        io::ErrorKind::PermissionDenied => io::Error::new(e.kind(), tr("Access is denied")),
        io::ErrorKind::Unsupported => io::Error::new(e.kind(), tr("The other computer cannot do this")),
        _ => e,
    }
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, tr("The other computer cannot do this"))
}

// ---------------------------------------------------------------- Metadata

#[derive(Clone, Debug)]
pub enum Metadata {
    Local(std::fs::Metadata),
    Remote(ssh::Stat),
    /// Without a mode: a phone or something of the network.
    Plain(ssh::Stat),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileType(ssh::FileKind);

impl FileType {
    pub fn is_dir(&self) -> bool {
        self.0 == ssh::FileKind::Dir
    }

    pub fn is_file(&self) -> bool {
        self.0 == ssh::FileKind::File
    }

    pub fn is_symlink(&self) -> bool {
        self.0 == ssh::FileKind::Link
    }

    /// A pipe, a socket or a device.
    pub fn is_other(&self) -> bool {
        self.0 == ssh::FileKind::Other
    }
}

impl Metadata {
    pub fn file_type(&self) -> FileType {
        use ssh::FileKind::*;
        FileType(match self {
            Metadata::Local(m) => match m.file_type() {
                t if t.is_symlink() => Link,
                t if t.is_dir() => Dir,
                t if t.is_file() => File,
                _ => Other,
            },
            Metadata::Remote(s) | Metadata::Plain(s) => s.kind,
        })
    }

    pub fn is_dir(&self) -> bool {
        match self {
            Metadata::Local(m) => m.is_dir(),
            Metadata::Remote(_) | Metadata::Plain(_) => self.file_type().is_dir(),
        }
    }

    pub fn is_file(&self) -> bool {
        match self {
            Metadata::Local(m) => m.is_file(),
            Metadata::Remote(_) | Metadata::Plain(_) => self.file_type().is_file(),
        }
    }

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u64 {
        match self {
            Metadata::Local(m) => m.len(),
            Metadata::Remote(s) | Metadata::Plain(s) => s.size,
        }
    }

    pub fn modified(&self) -> io::Result<SystemTime> {
        match self {
            Metadata::Local(m) => m.modified(),
            Metadata::Remote(s) | Metadata::Plain(s) => s.modified.ok_or_else(unsupported),
        }
    }

    pub fn created(&self) -> io::Result<SystemTime> {
        match self {
            Metadata::Local(m) => m.created(),
            Metadata::Remote(_) | Metadata::Plain(_) => Err(unsupported()),
        }
    }

    pub fn local(&self) -> Option<&std::fs::Metadata> {
        match self {
            Metadata::Local(m) => Some(m),
            Metadata::Remote(_) | Metadata::Plain(_) => None,
        }
    }

    /// The bits of the mode without the kind of the file; `None` for the files
    /// of Windows.
    pub fn mode(&self) -> Option<u32> {
        match self {
            #[cfg(unix)]
            Metadata::Local(m) => Some(std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o7777),
            #[cfg(not(unix))]
            Metadata::Local(_) => None,
            Metadata::Remote(s) => Some(s.mode),
            Metadata::Plain(_) => None,
        }
    }
}

pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    match split(path.as_ref()) {
        Some((host, p)) => host.stat(&p, true),
        None if network::place(path.as_ref()).is_some() => Ok(Metadata::Plain(network::FOLDER)),
        None => std::fs::metadata(path).map(Metadata::Local),
    }
}

/// Does not follow links.
pub fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    match split(path.as_ref()) {
        Some((host, p)) => host.stat(&p, false),
        None if network::place(path.as_ref()).is_some() => Ok(Metadata::Plain(network::FOLDER)),
        None => std::fs::symlink_metadata(path).map(Metadata::Local),
    }
}

pub fn is_dir(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok_and(|m| m.is_dir())
}

pub fn is_file(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok_and(|m| m.is_file())
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok()
}

// ---------------------------------------------------------------- Directories

pub enum ReadDir {
    Local(std::fs::ReadDir),
    /// The function tells what the items are.
    Remote(PathBuf, std::vec::IntoIter<ssh::Item>, fn(ssh::Stat) -> Metadata),
}

pub enum DirEntry {
    Local(std::fs::DirEntry),
    Remote(PathBuf, ssh::Item, fn(ssh::Stat) -> Metadata),
}

pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    match split(path.as_ref()) {
        Some((host, p)) => {
            let at = join(&host, &p);
            Ok(match host {
                Host::Computer(n) => {
                    let items = ssh::read_dir(&n, &p).map_err(readable)?;
                    ReadDir::Remote(at, items.into_iter(), Metadata::Remote)
                }
                Host::Phone(n) => ReadDir::Remote(at, phone::read_dir(&n, &p)?.into_iter(), Metadata::Plain),
            })
        }
        None => match network::place(path.as_ref()) {
            Some(place) => {
                let items = network::list(&place)?;
                Ok(ReadDir::Remote(path.as_ref().into(), items.into_iter(), Metadata::Plain))
            }
            None => std::fs::read_dir(path).map(ReadDir::Local),
        },
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            ReadDir::Local(r) => r.next().map(|e| e.map(DirEntry::Local)),
            ReadDir::Remote(dir, items, f) => items.next().map(|i| Ok(DirEntry::Remote(dir.clone(), i, *f))),
        }
    }
}

impl DirEntry {
    pub fn file_name(&self) -> OsString {
        match self {
            DirEntry::Local(e) => e.file_name(),
            DirEntry::Remote(_, i, _) => encode(&i.name).into(),
        }
    }

    pub fn path(&self) -> PathBuf {
        match self {
            DirEntry::Local(e) => e.path(),
            // Not `join`: the root of a computer ends with a separator already.
            DirEntry::Remote(dir, i, _) if network::place(dir).is_some() => {
                network::child(dir, &String::from_utf8_lossy(&i.name))
            }
            DirEntry::Remote(dir, i, _) => {
                let dir = dir.to_string_lossy();
                format!("{}{SEP}{}", dir.trim_end_matches(SEP), encode(&i.name)).into()
            }
        }
    }

    /// Does not follow links.
    pub fn metadata(&self) -> io::Result<Metadata> {
        match self {
            DirEntry::Local(e) => e.metadata().map(Metadata::Local),
            DirEntry::Remote(_, i, f) => Ok(f(i.stat)),
        }
    }

    /// Where a link leads, if that is known without another request.
    pub fn target(&self) -> Option<io::Result<Metadata>> {
        match self {
            DirEntry::Local(_) => None,
            DirEntry::Remote(_, i, _) => {
                Some(i.target.map(Metadata::Remote).ok_or_else(|| io::ErrorKind::NotFound.into()))
            }
        }
    }
}

pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    match split(path.as_ref()) {
        Some((Host::Computer(n), p)) => ssh::create_dir(&n, &p).map_err(readable),
        Some((Host::Phone(n), p)) => phone::create_dir(&n, &p),
        None => std::fs::create_dir(path),
    }
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    if !is_remote(path) {
        return std::fs::create_dir_all(path);
    }
    match metadata(path) {
        Ok(m) if m.is_dir() => return Ok(()),
        // Without a connection there is no need to ask for every part.
        Err(e) if ssh::problem(&e).is_some() => return Err(e),
        _ => {}
    }
    if let Some(up) = parent(path) {
        create_dir_all(up)?;
    }
    create_dir(path).or_else(|e| if is_dir(path) { Ok(()) } else { Err(e) })
}

pub fn remove_dir(path: impl AsRef<Path>) -> io::Result<()> {
    match split(path.as_ref()) {
        Some((Host::Computer(n), p)) => ssh::remove_dir(&n, &p).map_err(readable),
        Some((Host::Phone(n), p)) => phone::remove(&n, &p),
        None => std::fs::remove_dir(path),
    }
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    match split(path.as_ref()) {
        Some((Host::Computer(n), p)) => ssh::remove_file(&n, &p).map_err(readable),
        Some((Host::Phone(n), p)) => phone::remove(&n, &p),
        None => std::fs::remove_file(path),
    }
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    match (split(from.as_ref()), split(to.as_ref())) {
        (None, None) => {
            std::fs::rename(&from, &to)?;
            #[cfg(windows)]
            rename_letters(from.as_ref(), to.as_ref())?;
            Ok(())
        }
        (Some((a, from)), Some((b, to))) if a == b => match a {
            Host::Computer(n) => ssh::rename(&n, &from, &to).map_err(readable),
            Host::Phone(n) => phone::rename(&n, &from, &to),
        },
        _ => Err(io::ErrorKind::CrossesDevices.into()),
    }
}

/// On exFAT Windows says that `name` has become `NAME`, but it has not. That needs
/// another name in between.
#[cfg(windows)]
fn rename_letters(from: &Path, to: &Path) -> io::Result<()> {
    let small = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    if from.file_name() == to.file_name() || small(from) != small(to) || from.parent() != to.parent() {
        return Ok(());
    }
    let Ok(real) = std::fs::canonicalize(to) else { return Ok(()) };
    if real.file_name() == to.file_name() || small(&real) != small(to) {
        return Ok(());
    }
    let between = crate::fsutil::aside(to);
    std::fs::rename(to, &between)?;
    std::fs::rename(&between, to).inspect_err(|_| drop(std::fs::rename(&between, from)))
}

/// Where a link leads. The text is that of the other side: relative or not.
pub fn read_link(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    match split(path.as_ref()) {
        Some((Host::Phone(_), _)) => Err(unsupported()),
        Some((host, p)) => {
            let to = ssh::read_link(host.place().1, &p).map_err(readable)?;
            Ok(if to.starts_with(b"/") { join(&host, &to) } else { encode(&to).into() })
        }
        None => std::fs::read_link(path),
    }
}

pub fn symlink(target: &Path, link: &Path, is_dir: bool) -> io::Result<()> {
    let Some((host, at)) = split(link) else {
        if is_remote(target) {
            return Err(unsupported());
        }
        #[cfg(windows)]
        return if is_dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        };
        #[cfg(unix)]
        {
            let _ = is_dir;
            return std::os::unix::fs::symlink(target, link);
        }
    };
    let target = match split(target) {
        _ if matches!(host, Host::Phone(_)) => return Err(unsupported()),
        Some((other, p)) if other == host => p,
        None if target.is_relative() => decode(&target.to_string_lossy()),
        _ => return Err(unsupported()),
    };
    ssh::symlink(host.place().1, &target, &at).map_err(readable)
}

pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    match split(path.as_ref()) {
        Some((host @ Host::Phone(_), p)) => Ok(join(&host, &p)),
        Some((host, p)) => ssh::real_path(host.place().1, &p).map(|p| join(&host, &p)).map_err(readable),
        None => path.as_ref().canonicalize(),
    }
}

pub fn set_permissions(path: impl AsRef<Path>, p: Permissions) -> io::Result<()> {
    if is_remote(path.as_ref()) {
        return Err(unsupported());
    }
    std::fs::set_permissions(path, p)
}

/// The mode of a file of another computer.
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    let Some((Host::Computer(name), p)) = split(path) else { return Err(unsupported()) };
    ssh::set_stat(&name, &p, Some(mode & 0o7777), None).map_err(readable)
}

/// The times of a file; `None` leaves one as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Times {
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

impl Times {
    pub fn is_empty(&self) -> bool {
        *self == Times::default()
    }
}

/// Works for folders and for files that are read-only, too.
pub fn set_times(path: &Path, times: &Times) -> io::Result<()> {
    if times.is_empty() {
        return Ok(());
    }
    if is_remote(path) {
        return match times {
            Times { modified: Some(t), created: None, accessed: None } => set_modified(path, *t),
            _ => Err(unsupported()),
        };
    }
    set_local_times(path, times)
}

#[cfg(windows)]
fn set_local_times(path: &Path, times: &Times) -> io::Result<()> {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    const WRITE_ATTRIBUTES: u32 = 0x100;
    // Needed for folders, and the times of a link are its own.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let mut new = std::fs::FileTimes::new();
    if let Some(t) = times.modified {
        new = new.set_modified(t);
    }
    if let Some(t) = times.created {
        new = new.set_created(t);
    }
    if let Some(t) = times.accessed {
        new = new.set_accessed(t);
    }
    let mut how = std::fs::OpenOptions::new();
    how.access_mode(WRITE_ATTRIBUTES).custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT);
    how.open(path)?.set_times(new)
}

#[cfg(not(windows))]
fn set_local_times(path: &Path, times: &Times) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(t) = times.created {
        use std::os::macos::fs::FileTimesExt;
        std::fs::File::open(path)?.set_times(std::fs::FileTimes::new().set_created(t))?;
    }
    #[cfg(not(target_os = "macos"))]
    if times.created.is_some() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, tr("The system cannot change this time")));
    }
    if let Some(t) = times.accessed {
        filetime::set_file_atime(path, t.into())?;
    }
    if let Some(t) = times.modified {
        filetime::set_file_mtime(path, t.into())?;
    }
    Ok(())
}

pub fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    match split(path) {
        Some((Host::Computer(n), p)) => ssh::set_stat(&n, &p, None, Some(time)).map_err(readable),
        Some((Host::Phone(_), _)) => Err(unsupported()),
        None => filetime::set_file_mtime(path, time.into()),
    }
}

/// Free and total bytes where the other side has the directory.
pub fn remote_space(path: &Path) -> Option<(u64, u64)> {
    match split(path)? {
        (Host::Computer(n), p) => ssh::space(&n, &p).ok().flatten(),
        (Host::Phone(n), p) => phone::space(&n, &p).ok().flatten(),
    }
}

/// For pipes and the like: whoever reads one waits until somebody writes, maybe for ever.
pub fn no_contents() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, tr("This is a pipe, a socket or a device and not a file with contents"))
}

/// Opens a file of this computer without waiting for anybody.
fn open_here(how: &mut std::fs::OpenOptions, path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        // Disks can be read. Only looking does not wake up who waits at the other end.
        let waits = |m: std::fs::Metadata| !(m.is_file() || m.is_dir() || m.file_type().is_block_device());
        if std::fs::metadata(path).is_ok_and(waits) {
            return Err(no_contents());
        }
        // One that has come a moment ago.
        how.custom_flags(libc::O_NONBLOCK);
    }
    how.open(path)
}

/// For those who read only the files of this computer.
pub fn open_local(path: &Path) -> io::Result<std::fs::File> {
    open_here(std::fs::OpenOptions::new().read(true), path)
}

// ---------------------------------------------------------------- Files

#[derive(Clone, Default)]
pub struct OpenOptions(ssh::Mode);

impl OpenOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&mut self, on: bool) -> &mut Self {
        self.0.read = on;
        self
    }

    pub fn write(&mut self, on: bool) -> &mut Self {
        self.0.write = on;
        self
    }

    pub fn append(&mut self, on: bool) -> &mut Self {
        self.0.append = on;
        self
    }

    pub fn truncate(&mut self, on: bool) -> &mut Self {
        self.0.truncate = on;
        self
    }

    pub fn create(&mut self, on: bool) -> &mut Self {
        self.0.create = on;
        self
    }

    pub fn create_new(&mut self, on: bool) -> &mut Self {
        self.0.create_new = on;
        self
    }

    pub fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
        let m = self.0;
        match split(path.as_ref()) {
            Some((Host::Computer(n), p)) => return ssh::File::open(&n, &p, m).map(File::Remote).map_err(readable),
            Some((Host::Phone(n), p)) => return phone::File::open(&n, &p, m).map(File::Phone),
            None => {}
        }
        let mut o = std::fs::OpenOptions::new();
        o.read(m.read).write(m.write).append(m.append).truncate(m.truncate);
        open_here(o.create(m.create).create_new(m.create_new), path.as_ref()).map(File::Local)
    }
}

/// What is written to a remote file is safe only after [`File::close`].
pub enum File {
    Local(std::fs::File),
    Remote(ssh::File),
    Phone(phone::File),
}

impl File {
    pub fn open(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new().read(true).open(path)
    }

    pub fn create(path: impl AsRef<Path>) -> io::Result<File> {
        OpenOptions::new().write(true).create(true).truncate(true).open(path)
    }

    /// The new file will be a copy of the other one: a phone wants to know the size
    /// and the time before the contents.
    pub fn expect(&mut self, from: &File) -> io::Result<()> {
        if let File::Phone(f) = self {
            let m = from.metadata()?;
            // A phone cannot send and take at the same time.
            let size = (!matches!(from, File::Phone(_))).then(|| m.len());
            f.expect(size, m.modified().ok());
        }
        Ok(())
    }

    pub fn options() -> OpenOptions {
        OpenOptions::new()
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        match self {
            File::Local(f) => f.metadata().map(Metadata::Local),
            File::Remote(f) => f.stat().map(Metadata::Remote).map_err(readable),
            File::Phone(f) => f.stat().map(Metadata::Plain),
        }
    }

    pub fn set_len(&self, size: u64) -> io::Result<()> {
        match self {
            File::Local(f) => f.set_len(size),
            File::Remote(f) => f.set_len(size).map_err(readable),
            File::Phone(_) => Err(unsupported()),
        }
    }

    pub fn set_modified(&self, time: SystemTime) -> io::Result<()> {
        match self {
            File::Local(f) => f.set_modified(time),
            File::Remote(f) => f.set_stat(None, Some(time)).map_err(readable),
            File::Phone(_) => Err(unsupported()),
        }
    }

    /// Waits until the other computer has the whole file, see [`ssh::File::close`]. Only
    /// there the mode and the time are set.
    pub fn close(self, mode: Option<u32>, modified: Option<SystemTime>, go_on: &mut dyn FnMut() -> bool) -> io::Result<()> {
        match self {
            File::Local(_) => Ok(()),
            File::Remote(f) => f.close(mode, modified, go_on).map_err(readable),
            File::Phone(mut f) => f.flush(),
        }
    }

    /// The same without an end to the patience.
    pub fn finish(self) -> io::Result<()> {
        self.close(None, None, &mut || true)
    }

    /// Everything has to be on the disk.
    pub fn sync_all(&mut self) -> io::Result<()> {
        match self {
            File::Local(f) => f.sync_all(),
            File::Remote(f) => f.flush().map_err(readable),
            File::Phone(f) => f.flush(),
        }
    }
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            File::Local(f) => f.read(buf),
            File::Remote(f) => f.read(buf).map_err(readable),
            File::Phone(f) => f.read(buf),
        }
    }
}

impl Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            File::Local(f) => f.write(buf),
            File::Remote(f) => f.write(buf).map_err(readable),
            File::Phone(f) => f.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            File::Local(f) => f.flush(),
            File::Remote(f) => f.flush().map_err(readable),
            File::Phone(f) => f.flush(),
        }
    }
}

impl Seek for File {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            File::Local(f) => f.seek(to),
            File::Remote(f) => f.seek(to).map_err(readable),
            File::Phone(f) => f.seek(to),
        }
    }
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    File::open(path)?.read_to_end(&mut out)?;
    Ok(out)
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn write(path: impl AsRef<Path>, data: impl AsRef<[u8]>) -> io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(data.as_ref())?;
    f.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nas(path: &[u8]) -> PathBuf {
        join(&Host::Computer("nas".into()), path)
    }

    /// Only what has been typed is new.
    #[test]
    fn bytes_that_are_no_text_stay() {
        let back = |new: &str| bring_back(b"a\xe9b \xf0\x9f.txt", new);
        let seen = String::from_utf8_lossy(b"a\xe9b \xf0\x9f.txt").into_owned();
        assert_eq!(seen, "a\u{fffd}b \u{fffd}.txt");
        assert_eq!(back(&seen), b"a\xe9b \xf0\x9f.txt");
        assert_eq!(back("new a\u{fffd}b \u{fffd}.txt"), b"new a\xe9b \xf0\x9f.txt");
        assert_eq!(back("1a\u{fffd}bb \u{fffd}.doc"), b"1a\xe9bb \xf0\x9f.doc");
        assert_eq!(back("b \u{fffd}.txt"), b"b \xf0\x9f.txt");
        assert_eq!(back("plain"), b"plain");
        let there = |name: &[u8]| join(&Host::Computer("x".into()), &[b"/dir/", name].concat());
        assert_eq!(renamed(&there(b"\xe9"), child(&there(b""), "a\u{fffd}")), there(b"a\xe9"));
        // It may be a letter like all others.
        assert_eq!(renamed(&there(b"a"), child(&there(b""), "\u{fffd}")), there("\u{fffd}".as_bytes()));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let at = |name: &[u8]| Path::new("/dir").join(OsStr::from_bytes(name));
            assert_eq!(renamed(&at(b"\xe9.txt"), at("new \u{fffd}.txt".as_bytes())), at(b"new \xe9.txt"));
        }
    }

    #[test]
    fn remote_paths() {
        let home = typed("ssh://nas/home/me/").unwrap();
        assert_eq!(home, nas(b"/home/me"));
        assert_eq!(split(&home), Some((Host::Computer("nas".into()), b"/home/me".to_vec())));
        assert_eq!(show(&home), "ssh://nas/home/me");
        assert_eq!(computer(&home).as_deref(), Some("nas"));
        assert_eq!(parent(&home), Some(&*nas(b"/home")));
        assert_eq!(home.file_name(), Some(OsStr::new("me")));
        let root = root_of("nas");
        assert_eq!((parent(&root), show(&root)), (None, "ssh://nas/".into()));
        assert_eq!(split(&root.join("a")), Some((Host::Computer("nas".into()), b"/a".to_vec())));
        assert_eq!(typed("ssh://nas").unwrap(), root);
        assert_eq!(parent(parent(&home).unwrap()), Some(&*root));
        let all: Vec<String> = ancestors(&home).map(show).collect();
        assert_eq!(all, ["ssh://nas/home/me", "ssh://nas/home", "ssh://nas/"]);
        assert_eq!(typed_in(&home, "x/y").unwrap(), nas(b"/home/me/x/y"));
        assert_eq!(typed_in(&home, "/etc").unwrap(), nas(b"/etc"));
        assert!(typed("ssh://").is_none() && typed("C:\\x").is_none());
        assert!(!is_remote(Path::new("/home")) && split(Path::new(r"\\server\share\x")).is_none());
    }

    #[test]
    fn phones() {
        let dir = typed("phone://my phone 5/Internal/DCIM").unwrap();
        assert_eq!(split(&dir), Some((Host::Phone("my phone 5".into()), b"/Internal/DCIM".to_vec())));
        assert_eq!((show(&dir), computer(&dir)), ("phone://my phone 5/Internal/DCIM".into(), None));
        let root = phone_root("my phone 5");
        assert_eq!((parent(&root), label(&root), label(&dir)), (None, "my phone 5".into(), "DCIM".into()));
        // The storage cannot be deleted, a folder in it can.
        assert!(is_phone(&dir) && !is_phone(&root_of("my phone 5")));
        assert!(is_remote(&dir) && !is_fixed(&dir) && is_fixed(parent(&dir).unwrap()) && is_fixed(&root));
        assert_ne!(host(&root), host(&root_of("my phone 5")));
        assert!(!is_fixed(&nas(b"/")) && !is_fixed(Path::new("/home")));
    }

    #[test]
    fn strange_names() {
        let dir = nas(b"/d");
        for name in [&b"a:b"[..], b"C:evil", br"back\slash", b"\xff\xfe.txt", "имя".as_bytes(), b"..x"] {
            let path = nas(&[b"/d/", name].concat());
            assert_eq!(split(&path).unwrap().1, [b"/d/", name].concat());
            // Every name is one part of the path and stays in the directory.
            assert_eq!((path.parent(), path.strip_prefix(&dir).unwrap().iter().count()), (Some(&*dir), 1));
        }
        let path = child(&dir, "C:evil");
        assert_eq!(show(&path), "ssh://nas/d/C:evil");
        assert_eq!(show_name(path.file_name().unwrap()), "C:evil");
        let local = Path::new("here");
        let name = fitting_name(path.file_name().unwrap(), local);
        assert_eq!(name, if cfg!(windows) { "C_evil" } else { "C:evil" });
        assert_eq!(fitting_name(OsStr::new("usual.txt"), local), "usual.txt");
        if cfg!(windows) {
            assert_eq!(fitting_name(OsStr::new("what? ."), local), "what_ _");
        }
    }
}
