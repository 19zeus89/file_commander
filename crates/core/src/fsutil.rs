//! Small platform-specific file system helpers.

use crate::config::After;
use crate::ops::{self, Ctx, PumpError};
use crate::fs::{self, Metadata};
use crate::witness::Witness;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;

/// Both paths lead to the same existing file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    if fs::is_remote(a) || fs::is_remote(b) {
        let place = |p: &Path| {
            let dir = fs::canonicalize(fs::parent(p).unwrap_or(p)).ok()?;
            fs::symlink_metadata(p).ok().map(|_| (dir, p.file_name().map(|n| n.to_owned())))
        };
        // Files of different computers are never the same.
        if fs::host(a) != fs::host(b) {
            return false;
        }
        if a == b {
            return fs::symlink_metadata(a).is_ok();
        }
        let (Some((dir, x)), Some((other, y))) = (place(a), place(b)) else { return false };
        return dir == other && (x == y || one_name(&dir, x.as_deref(), y.as_deref()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Compared without following links, so a link is not "the same" as its
        // target; hard links are.
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (real_path(a), real_path(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        }
    }
}

/// Two names of one file, not two ways to one name. Only for what `same_file`
/// has found to be the same: elsewhere than Unix it never is by hard links.
pub fn hard_linked(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let entry = |p: &Path| Some(std::fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?));
        !fs::is_remote(a)
            && std::fs::symlink_metadata(a).is_ok_and(|m| m.nlink() > 1)
            && entry(a) != entry(b)
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// `a` and `A` may be two files there, or one. Both are found, so the list tells it.
fn one_name(dir: &Path, a: Option<&OsStr>, b: Option<&OsStr>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    if fs::show_name(a).to_lowercase() != fs::show_name(b).to_lowercase() {
        return false;
    }
    let Ok(all) = fs::read_dir(dir).and_then(|d| d.map(|e| Ok(e?.file_name())).collect::<io::Result<Vec<_>>>()) else { return false };
    let has = |n: &OsStr| all.iter().any(|x| x == n);
    has(a) != has(b)
}

/// Canonical parent plus the name as stored on disk; does not follow the last
/// component when it is a link.
#[cfg(not(unix))]
fn real_path(p: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(p).ok()?;
    if meta.file_type().is_symlink() {
        let name = p.file_name()?.to_string_lossy().to_lowercase();
        return Some(p.parent()?.canonicalize().ok()?.join(name));
    }
    p.canonicalize().ok()
}

/// `path` (which may not exist yet) is `dir` itself or lies inside it.
pub fn is_inside(path: &Path, dir: &Path) -> bool {
    if fs::host(path) != fs::host(dir) {
        return false;
    }
    let Ok(dir) = fs::canonicalize(dir) else { return false };
    let mut p = Some(path);
    // The nearest existing ancestor tells where the path really is.
    while let Some(cur) = p {
        // Another computer may tell a path even if there is no such file.
        if let Some(real) = fs::exists(cur).then(|| fs::canonicalize(cur).ok()).flatten() {
            return real.starts_with(&dir);
        }
        p = fs::parent(cur);
    }
    false
}

/// Removes a file or a link, including directory links and read-only files.
pub fn remove_file(path: &Path) -> io::Result<()> {
    let first = match fs::remove_file(path) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if cfg!(windows) {
        make_writable(path);
        // On Windows a link to a directory is removed like a directory.
        let is_link = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        if fs::remove_file(path).is_ok() || (is_link && fs::remove_dir(path).is_ok()) {
            return Ok(());
        }
    }
    Err(first)
}

pub fn remove_dir(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => {
            make_writable(path);
            fs::remove_dir(path)
        }
        r => r,
    }
}

/// Clears the Windows read-only attribute. On Unix deleting and replacing
/// depend on the directory, so nothing is done there.
pub fn make_writable(path: &Path) {
    #[cfg(windows)]
    if let Some(m) = Some(path).filter(|p| !fs::is_remote(p)).and_then(|p| std::fs::symlink_metadata(p).ok()) {
        let mut p = m.permissions();
        if p.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = fs::set_permissions(path, p);
        }
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// The same link in another place: the same text, and a junction stays a
/// junction. There must be nothing at `to`.
pub fn copy_link(src: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if !fs::is_remote(src) && !fs::is_remote(to) {
        if let Some(j) = sys::junction(src)? {
            return sys::make_junction(to, &j);
        }
    }
    let target = fs::read_link(src)?;
    fs::symlink(&target, to, leads_to_dir(src))
}

/// The same pipe in another place. Sockets and devices belong to a program or to the
/// system and cannot be made again. There must be nothing at `to`.
pub fn copy_special(src: &Path, to: &Path, meta: &Metadata) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(m) = meta.local().filter(|m| !fs::is_remote(to) && std::os::unix::fs::FileTypeExt::is_fifo(&m.file_type())) {
        sys::make_pipe(to)?;
        let _ = sys::copy_attributes(src, to, m);
        return Ok(());
    }
    let _ = (src, to, meta);
    Err(fs::no_contents())
}

/// Gives a link another address. It stays the same kind of link, and after a failure
/// it is as it was.
pub fn point(link: &Path, to: &Path) -> io::Result<()> {
    let time = fs::symlink_metadata(link).ok().and_then(|m| m.modified().ok());
    set_address(link, to)?;
    if let Some(t) = time.filter(|_| !fs::is_remote(link)) {
        let _ = filetime::set_symlink_file_times(link, t.into(), t.into());
    }
    Ok(())
}

fn set_address(link: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if !fs::is_remote(link) && sys::junction(link)?.is_some() {
        return sys::set_junction(link, &sys::junction_to(to)?);
    }
    let new = aside(link);
    fs::symlink(to, &new, leads_to_dir(link))?;
    replace(&new, link).inspect_err(|_| {
        let _ = remove_file(&new);
    })
}

/// Where a link leads, as a full path; it need not exist.
pub fn link_target(link: &Path) -> io::Result<PathBuf> {
    let to = fs::read_link(link)?;
    if fs::is_remote(link) {
        // The other computer knows what its relative path means.
        return if fs::is_remote(&to) { Ok(to) } else { fs::canonicalize(link) };
    }
    std::path::absolute(link.parent().unwrap_or(link).join(to))
}

/// Windows has different links for files and for folders, and knows it even if
/// the target is gone.
fn leads_to_dir(link: &Path) -> bool {
    #[cfg(windows)]
    if let Some(m) = fs::symlink_metadata(link).ok().as_ref().and_then(|m| m.local()) {
        use std::os::windows::fs::MetadataExt;
        return m.file_attributes() & 0x10 != 0;
    }
    fs::is_dir(link)
}

/// A link of Windows from one folder to another on the same computer.
pub fn is_junction(path: &Path) -> bool {
    #[cfg(windows)]
    return !fs::is_remote(path) && sys::junction(path).is_ok_and(|j| j.is_some());
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Something that all names (hard links) of one file have in common. Unknown for
/// files of other computers.
pub fn identity(path: &Path) -> Option<(u64, u64)> {
    if fs::is_remote(path) {
        return None;
    }
    names(path).map(|n| n.1)
}

/// How many names the file has, and its [`identity`].
pub type Names = (u64, (u64, u64));

pub fn names(path: &Path) -> Option<Names> {
    if fs::is_remote(path) {
        return None;
    }
    #[cfg(windows)]
    return sys::names(&sys::open_link(path, 0).ok()?);
    #[cfg(unix)]
    std::fs::symlink_metadata(path).ok().map(|m| sys::names(&m))
}

/// The same for a file that is open, so that it cannot be another one.
pub fn names_of(file: &fs::File) -> Option<Names> {
    let fs::File::Local(f) = file else { return None };
    #[cfg(windows)]
    return sys::names(f);
    #[cfg(unix)]
    f.metadata().ok().map(|m| sys::names(&m))
}

/// What a folder is, no matter by which path or link it is reached.
pub fn folder_id(dir: &Path) -> Option<(u64, u64)> {
    if fs::is_remote(dir) {
        return None;
    }
    #[cfg(windows)]
    return sys::folder_id(dir);
    #[cfg(unix)]
    std::fs::metadata(dir).ok().map(|m| sys::names(&m).1)
}

pub fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Where the path really is, without the `\\?\` of Windows if it can do without.
pub fn real_place(path: &Path) -> io::Result<PathBuf> {
    let real = fs::canonicalize(path)?;
    if cfg!(windows) && !fs::is_remote(&real) {
        let text = real.to_string_lossy();
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{share}")));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\").filter(|r| r.as_bytes().get(1) == Some(&b':')) {
            return Ok(rest.into());
        }
    }
    Ok(real)
}

/// When the file system has noted the last change of a file. Unlike the date of a
/// file, programs do not set it, so new contents under an old date are found.
/// `None` where there is no such time.
pub fn change_time(path: &Path) -> Option<i64> {
    #[cfg(test)]
    if path.to_string_lossy().contains("like-fa") {
        return None;
    }
    if fs::is_remote(path) {
        return None;
    }
    #[cfg(windows)]
    return sys::open_link(path, 0).ok().filter(sys::keeps_changes).and_then(|f| sys::change_time(&f));
    #[cfg(unix)]
    std::fs::symlink_metadata(path).ok().map(|m| sys::times(&m).0)
}

/// Whether there is something beside the contents of a copy that the original does not
/// have: named streams of NTFS. What only the original has was perhaps never copied.
pub fn has_more(copy: &Path, from: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    if !fs::is_remote(copy) {
        let theirs = sys::streams(copy)?;
        if theirs.is_empty() {
            return Ok(false);
        }
        let ours = if fs::is_remote(from) { Vec::new() } else { sys::streams(from).unwrap_or_default() };
        for s in theirs {
            if !ours.contains(&s) || !sys::same_stream(copy, from, &s.0)? {
                return Ok(true);
            }
        }
    }
    let _ = (copy, from);
    Ok(false)
}

/// The same for remembering it. Some file systems only repeat the date of the file,
/// which tells nothing.
pub fn own_change_time(path: &Path) -> Option<i64> {
    #[cfg(unix)]
    if std::fs::symlink_metadata(path).is_ok_and(|m| sys::times(&m).0 == sys::times(&m).1) {
        return None;
    }
    change_time(path)
}

/// Tells whether a file is still the one that the user has seen.
#[derive(Clone, Debug)]
pub struct Stamp {
    link: bool,
    dir: bool,
    size: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
    /// Only if it was looked for, see [`Stamp::exact`].
    changed: Option<i64>,
    /// Where the file system does not know it, see [`Stamp::guard`].
    witness: Option<Arc<Witness>>,
}

impl PartialEq for Stamp {
    fn eq(&self, other: &Stamp) -> bool {
        let same = (self.link, self.dir, self.size, self.modified, self.created)
            == (other.link, other.dir, other.size, other.modified, other.created);
        let told = |s: &Stamp| s.witness.as_ref().is_some_and(|w| w.told());
        same && (self.changed == other.changed || self.changed.is_none() || other.changed.is_none()) && !told(self) && !told(other)
    }
}

impl Stamp {
    pub fn new(m: &Metadata) -> Stamp {
        Stamp {
            link: m.file_type().is_symlink(),
            dir: m.is_dir(),
            size: m.len(),
            modified: m.modified().ok(),
            created: m.created().ok(),
            changed: None,
            witness: None,
        }
    }

    /// For a file that is about to be replaced or deleted: it may have got new
    /// contents of the same size and with the same date.
    pub fn exact(path: &Path) -> Option<Stamp> {
        let look = || fs::symlink_metadata(path).ok().map(|m| Stamp::new(&m).of_file(path));
        let now = look()?;
        // The clock for it goes in steps. Another change in this one would leave no trace.
        match now.changed.is_some_and(|c| (sys::clock() - c).abs() < sys::STEP) {
            true => {
                std::thread::sleep(std::time::Duration::from_millis(17));
                look()
            }
            false => Some(now),
        }
    }

    /// The same if the rest is known.
    pub fn of_file(self, path: &Path) -> Stamp {
        // A folder changes with everything that is in it.
        Stamp { changed: if self.is_dir() { None } else { change_time(path) }, ..self }
    }

    /// From now on changes are noticed that leave no trace in the file system. This is
    /// for as long as a question is open or a new file is made.
    pub fn guard(self, path: &Path) -> Stamp {
        let needed = self.changed.is_none() && self.witness.is_none() && !self.dir && !self.link;
        match needed.then(|| Witness::new(path, self.size)).flatten() {
            Some(w) => Stamp { witness: Some(Arc::new(w)), ..self },
            None => self,
        }
    }

    /// Two looks at one file: `now`, and what has been watched since this one.
    pub fn join(self, now: Stamp) -> Stamp {
        Stamp { witness: self.witness, ..now }
    }

    /// Whether another look at it can tell about every change.
    pub fn is_exact(&self) -> bool {
        self.dir || self.link || self.changed.is_some() || self.witness.is_some()
    }

    pub fn watched(self, by: Option<Witness>) -> Stamp {
        Stamp { witness: by.map(Arc::new), ..self }
    }

    /// Whether `now` is the same file, for the last moment before something happens to
    /// it. This may read the file.
    pub fn holds(&self, now: &Stamp) -> bool {
        self == now && !self.witness.as_ref().is_some_and(|w| w.changed())
    }

    pub fn of(path: &Path) -> Option<Stamp> {
        fs::symlink_metadata(path).ok().map(|m| Stamp::new(&m))
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// A folder itself, not a link to one.
    pub fn is_dir(&self) -> bool {
        self.dir && !self.link
    }
}

/// Whether there is still what the user has seen, or still nothing. This is for the last
/// moment, see [`Stamp::holds`].
pub fn still(path: &Path, seen: Option<&Stamp>) -> bool {
    match (Stamp::exact(path), seen) {
        (None, None) => true,
        (Some(now), Some(seen)) => seen.holds(&now),
        _ => false,
    }
}

/// The same for the whole run. Programs on several computers may write to one server.
fn chance() -> u16 {
    use std::hash::{BuildHasher, RandomState};
    static ONCE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| RandomState::new().hash_one(std::process::id()) as u16)
}

/// A name for something unfinished next to `path`.
pub fn aside(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = fs::parent(path).unwrap_or(path);
    loop {
        let name = format!(".new{}-{}-{:04x}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed), chance());
        let new = fs::child(dir, &name);
        // Another program with this number may have left one.
        if fs::is_remote(&new) || std::fs::symlink_metadata(&new).is_err() {
            return new;
        }
    }
}

/// Puts something finished in the place of a file or a link. Until then the old
/// one is there. After a failure both are.
pub fn replace(new: &Path, to: &Path) -> io::Result<()> {
    put_instead(new, to)?;
    crate::archive::written(to);
    Ok(())
}

fn put_instead(new: &Path, to: &Path) -> io::Result<()> {
    // The name belongs to the link itself there.
    let link = !fs::is_computer(to) && is_link(to);
    let local = !fs::is_remote(new) && !fs::is_remote(to);
    if !link {
        #[cfg(windows)]
        if local && to.exists() {
            sys::keep_rights(to, new)?;
        }
        let first = match fs::rename(new, to) {
            Ok(()) => return Ok(()),
            // All ways have been tried. If the connection is lost, it may be done already.
            Err(e) if fs::is_computer(to) => return Err(e),
            Err(e) => e,
        };
        if local {
            let old = std::fs::symlink_metadata(to).map(|m| m.permissions());
            make_writable(to);
            return fs::rename(new, to).map_err(|_| {
                if let Ok(p) = old {
                    let _ = fs::set_permissions(to, p);
                }
                first
            });
        }
    }
    let old = aside(to);
    fs::rename(to, &old)?;
    if let Err(e) = fs::rename(new, to) {
        return Err(match fs::rename(&old, to) {
            Ok(()) => e,
            Err(_) => io::Error::new(e.kind(), format!("{e}\n{}: {}", crate::tr("The old file is here"), fs::show(&old))),
        });
    }
    remove_file(&old)
}

/// The same, but it is a folder that goes, with all that is in it. It is deleted only
/// when the new thing has its name. Returns what could not be deleted then, and why.
pub fn replace_folder(new: &Path, to: &Path) -> io::Result<Option<(PathBuf, io::Error)>> {
    let old = aside(to);
    fs::rename(to, &old)?;
    if let Err(e) = fs::rename(new, to) {
        return Err(match fs::rename(&old, to) {
            Ok(()) => e,
            Err(_) => io::Error::new(e.kind(), format!("{e}\n{}: {}", crate::tr("The old folder is here"), fs::show(&old))),
        });
    }
    Ok(remove_tree(&old).err().map(|e| {
        // Under a name that tells what it is.
        let rest = ops::free_name(to);
        (if fs::rename(&old, &rest).is_ok() { rest } else { old }, e)
    }))
}

/// Links in it are deleted themselves, not what they lead to.
fn remove_tree(dir: &Path) -> io::Result<()> {
    for i in fs::read_dir(dir)? {
        let path = i?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            remove_tree(&path)?;
        } else {
            remove_file(&path)?;
        }
    }
    remove_dir(dir)
}

/// The usual limit of file systems.
const NAME: usize = 255;

/// Unix counts bytes, Windows and macOS count what UTF-16 needs.
pub fn name_length(name: &str, place: &Path) -> usize {
    if fs::is_remote(place) || cfg!(not(any(windows, target_os = "macos"))) {
        name.len()
    } else {
        name.encode_utf16().count()
    }
}

/// The limit, if the last part of the path has more. How long the whole path is does
/// not matter.
pub fn too_long(path: &Path) -> Option<usize> {
    let name = path.file_name()?;
    // The usual case is decided without the rest.
    if name.len() <= NAME || fs::is_phone(path) {
        return None;
    }
    (name_length(&fs::show_name(name), path) > NAME).then_some(NAME)
}

/// The beginning of the name with its extension.
pub fn shortened(name: &str, place: &Path, limit: usize) -> String {
    let (stem, ext) = crate::entry::split_ext(name);
    let ext = if ext.is_empty() || ext.len() > 40 { String::new() } else { format!(".{ext}") };
    let mut stem = stem.to_string();
    while !stem.is_empty() && name_length(&stem, place) + name_length(&ext, place) > limit {
        stem.pop();
    }
    stem.trim_end().to_string() + &ext
}

/// Finds out early whether [`replace`] will be refused.
pub fn check_replace(to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if !fs::is_remote(to) {
        const DELETE: u32 = 0x0001_0000;
        return match sys::open_link(to, DELETE) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let _ = to;
    Ok(())
}

/// The rights of the file that goes, for the one that comes instead of it: a script on a
/// server can still be started then.
pub fn keep_mode(old: &Path, new: &Path) {
    if !fs::is_remote(new) {
        return;
    }
    if let Some(mode) = fs::symlink_metadata(old).ok().filter(|m| m.is_file()).and_then(|m| m.mode()) {
        let _ = fs::set_mode(new, mode);
    }
}

/// Writes a file as an editor does: it stays the same file, with its rights and its
/// other names. If this fails on the way, the new contents are kept beside it.
pub fn save(path: &Path, data: &[u8]) -> io::Result<()> {
    save_if(path, data, || Ok(()))
}

/// The same if `check` allows it. It is asked at the last moment.
pub fn save_if(path: &Path, data: &[u8], check: impl Fn() -> io::Result<()>) -> io::Result<()> {
    if !fs::exists(path) {
        check()?;
        return fs::write(path, data);
    }
    let mut spare = aside(path);
    let mut res = fs::write(&spare, data);
    if res.is_err() {
        // Not everybody who may change the file may make another one.
        fs::discard(&spare);
        spare = aside(&std::env::temp_dir().join("x"));
        res = fs::write(&spare, data);
    }
    if res.is_err() {
        fs::discard(&spare);
        return res;
    }
    if let Err(e) = check() {
        fs::discard(&spare);
        return Err(e);
    }
    let before = fs::metadata(path).ok().map(|m| Stamp::new(&m));
    let done = fs::write(path, data);
    let untouched = || fs::metadata(path).ok().map(|m| Stamp::new(&m)) == before;
    if done.is_ok() || untouched() {
        fs::discard(&spare);
        return done;
    }
    done.map_err(|e| {
        let kept = crate::tr("The file may be damaged. The new contents are here");
        io::Error::new(e.kind(), format!("{}\n{kept}: {}", ops::describe(&e), fs::show(&spare)))
    })
}

/// Copies the contents, the time and, if both sides have them, the attributes.
/// There must be nothing at `to`; after a failure there is nothing, too.
pub fn copy_new(ctx: &mut Ctx, src: &Path, to: &Path, meta: &Metadata) -> Result<(), PumpError> {
    if let Some(m) = meta.local().filter(|_| !fs::is_remote(to)) {
        return sys::copy_new(ctx, src, to, m);
    }
    ops::copy_streams(ctx, src, to, Some(meta))?;
    // The data is there, so a server that refuses the rest is no reason to fail.
    if !fs::is_computer(to) {
        let _ = copy_attributes(src, to, meta);
    }
    Ok(())
}

pub fn copy_attributes(src: &Path, to: &Path, meta: &Metadata) -> io::Result<()> {
    if let Some(m) = meta.local().filter(|_| !fs::is_remote(to)) {
        return sys::copy_attributes(src, to, m);
    }
    if let Some(mode) = meta.mode() {
        if fs::is_remote(to) {
            fs::set_mode(to, mode)?;
        } else if cfg!(unix) {
            sys::set_attrs(to, mode)?;
        }
    }
    fs::set_modified(to, meta.modified()?)
}

/// The same as the system gives to new files.
pub fn usual_attributes(path: &Path) -> io::Result<()> {
    if fs::is_remote(path) {
        return Ok(());
    }
    // Windows: "archive". Unix: everybody may read.
    sys::set_attrs(path, if cfg!(windows) { 0x20 } else { 0o644 })
}

/// Unix: names or numbers of the owner and the group. Usually only the administrator
/// may give files away.
pub fn set_owner(path: &Path, owner: Option<&str>, group: Option<&str>) -> io::Result<()> {
    #[cfg(unix)]
    if !fs::is_remote(path) {
        return sys::set_owner(path, owner, group);
    }
    let _ = (path, owner, group);
    Err(io::Error::new(io::ErrorKind::Unsupported, crate::tr("The owner cannot be changed here")))
}

pub fn usual_folder(path: &Path) -> io::Result<()> {
    if fs::is_remote(path) {
        return Ok(());
    }
    sys::set_attrs(path, if cfg!(windows) { 0 } else { 0o755 })
}

/// Reads what is on the disk, not what the system still has in memory.
pub fn open_uncached(path: &Path) -> io::Result<Box<dyn io::Read>> {
    #[cfg(windows)]
    if !fs::is_remote(path) {
        if let Ok(f) = sys::Uncached::open(path) {
            return Ok(Box::new(f));
        }
    }
    Ok(Box::new(fs::File::open(path)?))
}

pub fn set_attrs(path: &Path, attrs: u32) -> io::Result<()> {
    if fs::is_remote(path) { fs::set_mode(path, attrs) } else { sys::set_attrs(path, attrs) }
}

pub fn free_space(dir: &Path) -> Option<u64> {
    if fs::is_remote(dir) {
        return fs::remote_space(dir).map(|s| s.0);
    }
    sys::free_space(dir)
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::io::Read;
    use std::fs::Metadata;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_REQUEST_ABORTED, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        CopyFileExW, GetDiskFreeSpaceExW, SetFileAttributesW, LPPROGRESS_ROUTINE_CALLBACK_REASON,
    };

    /// UTF-16 path, with the `\\?\` prefix when it is too long for the plain API.
    fn wide(path: &Path) -> Vec<u16> {
        let s = path.as_os_str();
        let long = s.len() >= 240 && path.is_absolute() && !path.starts_with(r"\\?\");
        let mut out: Vec<u16> = Vec::new();
        if long {
            let text: Vec<u16> =
                s.encode_wide().map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c }).collect();
            if text.starts_with(&[b'\\' as u16, b'\\' as u16]) {
                out.extend(r"\\?\UNC".encode_utf16());
                out.extend(&text[1..]);
            } else {
                out.extend(r"\\?\".encode_utf16());
                out.extend(text);
            }
        } else {
            out.extend(s.encode_wide());
        }
        out.push(0);
        out
    }

    const TAG_JUNCTION: u32 = 0xA000_0003;

    /// The link itself, not what it leads to.
    pub fn open_link(path: &Path, access: u32) -> io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(7)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(path)
    }

    fn control(f: &std::fs::File, code: u32, give: &[u8], take: &mut [u8]) -> io::Result<usize> {
        let mut len = 0u32;
        let (give_ptr, take_ptr) = match (give.is_empty(), take.is_empty()) {
            (_, true) => (give.as_ptr(), std::ptr::null_mut()),
            (true, _) => (std::ptr::null(), take.as_mut_ptr()),
            _ => (give.as_ptr(), take.as_mut_ptr()),
        };
        // SAFETY: the handle is open, both buffers are as long as is told, and
        // the call is synchronous.
        let ok = unsafe {
            windows_sys::Win32::System::IO::DeviceIoControl(
                f.as_raw_handle() as HANDLE,
                code,
                give_ptr as *const c_void,
                give.len() as u32,
                take_ptr as *mut c_void,
                take.len() as u32,
                &mut len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(len as usize) }
    }

    /// What the file system keeps about a junction; `None` for everything else.
    pub fn junction(path: &Path) -> io::Result<Option<Vec<u8>>> {
        const GET_REPARSE_POINT: u32 = 0x0009_00A8;
        use std::os::windows::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path)?;
        if !m.file_type().is_symlink() || m.file_attributes() & 0x10 == 0 {
            return Ok(None);
        }
        let mut data = vec![0; 16 << 10];
        let len = control(&open_link(path, 0)?, GET_REPARSE_POINT, &[], &mut data)?;
        data.truncate(len);
        let tag = data.first_chunk().map(|t| u32::from_le_bytes(*t));
        Ok((tag == Some(TAG_JUNCTION)).then_some(data))
    }

    pub fn make_junction(at: &Path, data: &[u8]) -> io::Result<()> {
        std::fs::create_dir(at)?;
        set_junction(at, data).inspect_err(|_| {
            let _ = std::fs::remove_dir(at);
        })
    }

    /// Of an empty folder, or of one that is a junction already.
    pub fn set_junction(at: &Path, data: &[u8]) -> io::Result<()> {
        const SET_REPARSE_POINT: u32 = 0x0009_00A4;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        control(&open_link(at, GENERIC_WRITE)?, SET_REPARSE_POINT, data, &mut []).map(|_| ())
    }

    /// What the file system has to keep about a junction to this folder. Only folders
    /// of this computer are possible.
    pub fn junction_to(to: &Path) -> io::Result<Vec<u8>> {
        use std::path::{Component, Prefix};
        let local = match to.components().next() {
            Some(Component::Prefix(p)) => matches!(p.kind(), Prefix::Disk(_)),
            _ => false,
        };
        if !local || !to.is_absolute() {
            let text = crate::tr("Such a link can only lead to a folder of this computer");
            return Err(io::Error::new(io::ErrorKind::Unsupported, text));
        }
        // It may have been written with other signs.
        let path: PathBuf = to.components().collect();
        let shown: Vec<u16> = path.as_os_str().encode_wide().collect();
        let name: Vec<u16> = r"\??\".encode_utf16().chain(shown.iter().copied()).collect();
        let bytes = |n: usize| u16::try_from(n * 2).map_err(|_| io::Error::from(io::ErrorKind::InvalidFilename));
        // Both names, each with a zero behind it, after the four numbers about them.
        let mut data = TAG_JUNCTION.to_le_bytes().to_vec();
        for n in [bytes(4 + name.len() + 1 + shown.len() + 1)?, 0, 0, bytes(name.len())?, bytes(name.len() + 1)?, bytes(shown.len())?] {
            data.extend(n.to_le_bytes());
        }
        data.extend(name.iter().chain(&[0]).chain(&shown).chain(&[0]).flat_map(|c| c.to_le_bytes()));
        Ok(data)
    }

    pub fn folder_id(dir: &Path) -> Option<(u64, u64)> {
        use std::os::windows::fs::OpenOptionsExt;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let f = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(7)
            .custom_flags(BACKUP_SEMANTICS)
            .open(dir)
            .ok()?;
        names(&f).map(|n| n.1)
    }

    /// The rights that somebody has given to the old file itself go on to the new
    /// one; those of the folder it has already.
    pub fn keep_rights(old: &Path, new: &Path) -> io::Result<()> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
        };
        use windows_sys::Win32::Security::{
            GetAce, GetSecurityDescriptorControl, ACE_HEADER, DACL_SECURITY_INFORMATION, INHERITED_ACE,
            PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
        };
        use std::ptr::null_mut as null;
        let (old, new) = (wide(old), wide(new));
        let (mut acl, mut all) = (null(), null());
        // SAFETY: NUL-terminated strings; `acl` lies in `all`, which is freed last.
        unsafe {
            let dacl = DACL_SECURITY_INFORMATION;
            if GetNamedSecurityInfoW(old.as_ptr(), SE_FILE_OBJECT, dacl, null(), null(), &mut acl, null(), &mut all) != 0 {
                return Ok(());
            }
            let (mut control, mut revision) = (0, 0);
            GetSecurityDescriptorControl(all, &mut control, &mut revision);
            let protected = control & SE_DACL_PROTECTED != 0;
            // A drive without rights has no list.
            let count = if acl.is_null() { 0 } else { (*acl).AceCount as u32 };
            let own = (0..count).any(|i| {
                let mut ace = null();
                GetAce(acl, i, &mut ace) != 0 && (*(ace as *const ACE_HEADER)).AceFlags as u32 & INHERITED_ACE == 0
            });
            let mut code = 0;
            if !acl.is_null() && (protected || own) {
                let how = if protected { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
                code = SetNamedSecurityInfoW(new.as_ptr(), SE_FILE_OBJECT, dacl | how, null(), null(), acl, null());
            }
            LocalFree(all);
            if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
        }
    }

    pub fn names(f: &std::fs::File) -> Option<Names> {
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        // SAFETY: plain data; the handle is open during the call.
        unsafe {
            let mut i: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            (GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut i) != 0).then(|| {
                let id = (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64;
                (i.nNumberOfLinks as u64, (i.dwVolumeSerialNumber as u64, id))
            })
        }
    }

    pub fn change_time(f: &std::fs::File) -> Option<i64> {
        use windows_sys::Win32::Storage::FileSystem::{FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO};
        // SAFETY: plain data of the size that is told; the handle is open during the call.
        unsafe {
            let mut i: FILE_BASIC_INFO = std::mem::zeroed();
            let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
            let done = GetFileInformationByHandleEx(f.as_raw_handle() as HANDLE, FileBasicInfo, (&raw mut i).cast(), size);
            (done != 0 && i.ChangeTime != 0).then_some(i.ChangeTime)
        }
    }

    /// The named streams of a file or a folder with their sizes, without the contents
    /// themselves.
    pub fn streams(path: &Path) -> io::Result<Vec<(String, i64)>> {
        use windows_sys::Win32::Foundation::{
            ERROR_CALL_NOT_IMPLEMENTED, ERROR_HANDLE_EOF, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA};
        let name = wide(path);
        let mut data = WIN32_FIND_STREAM_DATA::default();
        let mut out = Vec::new();
        // SAFETY: the name ends with a zero, the data has the size for this level, and
        // the handle is closed once.
        unsafe {
            let all = FindFirstStreamW(name.as_ptr(), FindStreamInfoStandard, (&raw mut data).cast(), 0);
            if all == INVALID_HANDLE_VALUE {
                let e = io::Error::last_os_error();
                // A folder without them, or a file system that has none.
                let none = [ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_INVALID_FUNCTION, ERROR_CALL_NOT_IMPLEMENTED];
                return if none.iter().any(|n| e.raw_os_error() == Some(*n as i32)) { Ok(out) } else { Err(e) };
            }
            let end = loop {
                let len = data.cStreamName.iter().position(|c| *c == 0).unwrap_or(data.cStreamName.len());
                let name = String::from_utf16_lossy(&data.cStreamName[..len]);
                if name != "::$DATA" {
                    out.push((name, data.StreamSize));
                }
                if FindNextStreamW(all, (&raw mut data).cast()) == 0 {
                    break io::Error::last_os_error();
                }
            };
            FindClose(all);
            if end.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) { Ok(out) } else { Err(end) }
        }
    }

    /// Whether a named stream is the same in both files.
    pub fn same_stream(a: &Path, b: &Path, name: &str) -> io::Result<bool> {
        let open = |p: &Path| {
            let mut p = p.as_os_str().to_os_string();
            p.push(name);
            std::fs::File::open(p).map(|f| io::BufReader::with_capacity(64 * 1024, f))
        };
        let (mut a, mut b) = (open(a)?, open(b)?);
        loop {
            use std::io::BufRead;
            let (x, y) = (a.fill_buf()?, b.fill_buf()?);
            let n = x.len().min(y.len());
            if x[..n] != y[..n] || n == 0 {
                return Ok(x.len() == y.len() && n == 0);
            }
            a.consume(n);
            b.consume(n);
        }
    }

    /// 16 ms in the units of [`change_time`].
    pub const STEP: i64 = 160_000;

    pub fn clock() -> i64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        (now.as_nanos() / 100) as i64 + 116_444_736_000_000_000
    }

    /// Whether the file system writes down every change of a file. FAT does not.
    pub fn keeps_changes(f: &std::fs::File) -> bool {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
        let (mut name, none) = ([0u16; 16], std::ptr::null_mut::<u32>());
        // SAFETY: the buffer is as long as is told, the rest is not wanted.
        let done = unsafe {
            let handle = f.as_raw_handle() as HANDLE;
            GetVolumeInformationByHandleW(handle, std::ptr::null_mut(), 0, none, none, none, name.as_mut_ptr(), name.len() as u32)
        };
        let name = String::from_utf16_lossy(&name);
        done != 0 && matches!(name.trim_end_matches('\0'), "NTFS" | "ReFS")
    }

    /// The memory for this has to begin at a multiple of the size of a sector.
    pub struct Uncached {
        file: std::fs::File,
        buf: Vec<u8>,
        start: usize,
        pos: usize,
        len: usize,
    }

    impl Uncached {
        const SIZE: usize = 1 << 20;
        const ALIGN: usize = 1 << 16;

        pub fn open(path: &Path) -> io::Result<Uncached> {
            use std::os::windows::fs::OpenOptionsExt;
            const NO_BUFFERING: u32 = 0x2000_0000;
            const SEQUENTIAL: u32 = 0x0800_0000;
            let file = std::fs::File::options().read(true).custom_flags(NO_BUFFERING | SEQUENTIAL).open(path)?;
            let buf = vec![0; Self::SIZE + Self::ALIGN];
            let start = buf.as_ptr().align_offset(Self::ALIGN);
            let mut new = Uncached { file, buf, start, pos: 0, len: 0 };
            // Some file systems refuse this only now.
            new.fill()?;
            Ok(new)
        }

        fn fill(&mut self) -> io::Result<()> {
            self.pos = 0;
            self.len = self.file.read(&mut self.buf[self.start..self.start + Self::SIZE])?;
            Ok(())
        }
    }

    impl Read for Uncached {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            // After the last part the position is no multiple any more.
            if self.pos == self.len && self.len == Self::SIZE {
                self.fill()?;
            }
            let n = out.len().min(self.len - self.pos);
            let at = self.start + self.pos;
            out[..n].copy_from_slice(&self.buf[at..at + n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct Watch<'a> {
        ctx: &'a mut Ctx,
        done: u64,
        cancelled: bool,
    }

    unsafe extern "system" fn on_progress(
        _total: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _from: HANDLE,
        _to: HANDLE,
        data: *const c_void,
    ) -> u32 {
        const CONTINUE: u32 = 0;
        const CANCEL: u32 = 1;
        // SAFETY: `data` is the `Watch` passed to CopyFileExW below; the call
        // is synchronous, so the value is alive and not used elsewhere.
        let watch = unsafe { &mut *(data as *mut Watch) };
        let now = transferred.max(0) as u64;
        watch.ctx.add_bytes(now.saturating_sub(watch.done));
        watch.done = watch.done.max(now);
        if watch.ctx.check().is_err() {
            watch.cancelled = true;
            return CANCEL;
        }
        CONTINUE
    }

    /// CopyFileEx keeps attributes, times and alternate data streams, and
    /// removes the target itself when it is cancelled.
    pub fn copy_new(ctx: &mut Ctx, src: &Path, to: &Path, _: &Metadata) -> Result<(), PumpError> {
        const FAIL_IF_EXISTS: u32 = 1;
        let (from_w, to_w) = (wide(src), wide(to));
        let mut watch = Watch { ctx, done: 0, cancelled: false };
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let ok = unsafe {
            CopyFileExW(
                from_w.as_ptr(),
                to_w.as_ptr(),
                Some(on_progress),
                &mut watch as *mut Watch as *const c_void,
                std::ptr::null_mut(),
                FAIL_IF_EXISTS,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if watch.cancelled || e.raw_os_error() == Some(ERROR_REQUEST_ABORTED as i32) {
            return Err(PumpError::Cancelled);
        }
        Err(PumpError::Io(e))
    }

    pub fn set_attrs(path: &Path, attrs: u32) -> io::Result<()> {
        // Only the bits that SetFileAttributes accepts.
        const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x100 | 0x1000 | 0x2000;
        const NORMAL: u32 = 0x80;
        let a = attrs & SETTABLE;
        let w = wide(path);
        // SAFETY: NUL-terminated string that outlives the call.
        if unsafe { SetFileAttributesW(w.as_ptr(), if a == 0 { NORMAL } else { a }) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn copy_attributes(_: &Path, to: &Path, meta: &Metadata) -> io::Result<()> {
        if let Ok(t) = meta.modified() {
            filetime::set_file_mtime(to, t.into())?;
        }
        use std::os::windows::fs::MetadataExt;
        set_attrs(to, meta.file_attributes())
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        let w = wide(dir);
        let mut free = 0u64;
        // SAFETY: valid string and out-pointer; the other two may be null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }
}

#[cfg(unix)]
mod sys {
    use super::*;
    use std::fs::Metadata;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    pub fn copy_new(ctx: &mut Ctx, src: &Path, to: &Path, meta: &Metadata) -> Result<(), PumpError> {
        ops::copy_streams(ctx, src, to, None)?;
        let _ = copy_attributes(src, to, meta);
        Ok(())
    }

    pub fn names(m: &Metadata) -> Names {
        use std::os::unix::fs::MetadataExt;
        (m.nlink(), (m.dev(), m.ino()))
    }

    pub fn make_pipe(to: &Path) -> io::Result<()> {
        let c = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: the string ends with a zero and is valid during the call.
        if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// 16 ms in the units of [`change_time`].
    pub const STEP: i64 = 16_000_000;

    pub fn clock() -> i64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        now.as_nanos() as i64
    }

    pub fn times(m: &Metadata) -> (i64, i64) {
        use std::os::unix::fs::MetadataExt;
        let whole = |s: i64, n: i64| s.saturating_mul(1_000_000_000).saturating_add(n);
        (whole(m.ctime(), m.ctime_nsec()), whole(m.mtime(), m.mtime_nsec()))
    }

    pub fn set_attrs(path: &Path, mode: u32) -> io::Result<()> {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))
    }

    pub fn set_owner(path: &Path, owner: Option<&str>, group: Option<&str>) -> io::Result<()> {
        let unknown = |name: &str| io::Error::new(io::ErrorKind::NotFound, format!("{}: {name}", crate::tr("There is no such user or group")));
        let text = |name: &str| std::ffi::CString::new(name).map_err(|_| unknown(name));
        // SAFETY: the strings end with a zero, the results are read at once.
        let user = |name: &str| unsafe { libc::getpwnam(text(name)?.as_ptr()).as_ref() }.map(|p| p.pw_uid).ok_or_else(|| unknown(name));
        // SAFETY: the same.
        let team = |name: &str| unsafe { libc::getgrnam(text(name)?.as_ptr()).as_ref() }.map(|g| g.gr_gid).ok_or_else(|| unknown(name));
        let number = |name: Option<&str>, find: &dyn Fn(&str) -> io::Result<u32>| match name {
            Some(n) => n.parse().or_else(|_| find(n)).map(Some),
            None => Ok(None),
        };
        // A link itself, not what it leads to.
        std::os::unix::fs::lchown(path, number(owner, &user)?, number(group, &team)?)
    }

    pub fn copy_attributes(_: &Path, to: &Path, meta: &Metadata) -> io::Result<()> {
        std::fs::set_permissions(to, meta.permissions())?;
        filetime::set_file_mtime(to, meta.modified()?.into())
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: statvfs is plain data; the string is valid during the call.
        unsafe {
            let mut s: libc::statvfs = std::mem::zeroed();
            (libc::statvfs(c.as_ptr(), &mut s) == 0)
                .then(|| s.f_bavail as u64 * s.f_frsize as u64)
        }
    }
}

/// Opens a file with the associated program.
pub fn open_default(path: &Path) -> io::Result<()> {
    // The program would wait for it.
    if !fs::is_remote(path) && fs::metadata(path).is_ok_and(|m| m.file_type().is_other()) {
        return Err(fs::no_contents());
    }
    open::that_detached(path)
}

/// Opens a terminal window in the directory. With a command, runs it there, and
/// `after` tells what becomes of the window. The process is returned if its end
/// is the end of the command.
pub fn open_terminal(dir: &Path, command: Option<&str>, after: After) -> io::Result<Option<Child>> {
    if let Some(args) = ssh_args(dir, command, true)? {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x10;
            return Command::new("ssh").args(args).creation_flags(CREATE_NEW_CONSOLE).spawn().map(Some);
        }
        #[cfg(unix)]
        {
            let line: Vec<String> = args.iter().map(|a| quote_sh(a)).collect();
            let home = dirs::home_dir().unwrap_or_else(|| "/".into());
            return open_terminal(&home, Some(&format!("ssh {}", line.join(" "))), after);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        if command.is_none()
            && Command::new("wt.exe").arg("-d").arg(terminal_dir(dir)).spawn().is_ok()
        {
            return Ok(None);
        }
        let shell = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        let mut c = Command::new(shell);
        c.current_dir(dir).creation_flags(CREATE_NEW_CONSOLE);
        if let Some(cmd) = command {
            // cmd.exe has its own quoting rules, so the line is passed as is. With
            // /S it takes away only the outer quotes.
            c.raw_arg("/S").raw_arg(if after == After::Stay { "/K" } else { "/C" });
            c.raw_arg(if after == After::Wait { format!("\"{cmd} & pause\"") } else { format!("\"{cmd}\"") });
        }
        c.spawn().map(|c| command.map(|_| c))
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = Command::new("osascript");
        let end = match after {
            After::Stay => "",
            After::Wait => "; read -r _; exit",
            After::Close => "; exit",
        };
        let line = match command {
            Some(cmd) => format!("cd {} && {cmd}{end}", quote_sh(&dir.display().to_string())),
            None => format!("cd {}", quote_sh(&dir.display().to_string())),
        };
        let line = line.replace('\\', "\\\\").replace('"', "\\\"");
        c.args(["-e", &format!("tell application \"Terminal\" to do script \"{line}\"")]);
        c.args(["-e", "tell application \"Terminal\" to activate"]);
        c.spawn().map(|_| None)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
        let line = command.map(|c| match after {
            After::Stay => format!("{c}; exec {shell}"),
            After::Wait => format!("{c}; read -r _"),
            After::Close => c.to_string(),
        });
        let mut terminals: Vec<String> = std::env::var("TERMINAL").into_iter().collect();
        for t in ["x-terminal-emulator", "gnome-terminal", "konsole", "xfce4-terminal", "xterm"] {
            terminals.push(t.into());
        }
        let mut last = io::ErrorKind::NotFound.into();
        for t in terminals {
            let mut c = Command::new(&t);
            c.current_dir(dir);
            if let Some(line) = &line {
                c.arg(if t == "gnome-terminal" { "--" } else { "-e" });
                c.args([&shell, "-c", line]);
            }
            match c.spawn() {
                Ok(_) => return Ok(None),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

/// `wt -d "C:\"` treats the backslash as an escape of the quote.
#[cfg(windows)]
fn terminal_dir(dir: &Path) -> PathBuf {
    let s = dir.as_os_str().to_string_lossy();
    if s.ends_with('\\') { dir.join(".") } else { dir.to_path_buf() }
}

/// How `ssh` is called for a shell in a directory of another computer; `None`
/// for the directories of this one. `stay` leaves the shell open.
pub fn ssh_args(dir: &Path, command: Option<&str>, stay: bool) -> io::Result<Option<Vec<String>>> {
    let Some(name) = fs::computer(dir) else { return Ok(None) };
    let s = commander_ssh::server(&name).ok_or(commander_ssh::Problem::Unknown)?;
    let mut args = vec!["-t".to_string(), "-p".into(), s.port.to_string()];
    if s.login == commander_ssh::Login::Key {
        args.extend(["-i".into(), s.key.display().to_string()]);
    }
    args.extend(["-l".into(), s.user, "--".into(), s.host]);
    let there = fs::show(dir);
    let there = quote_sh(there.strip_prefix(&format!("ssh://{name}")).unwrap_or("/"));
    let run = command.map(|c| format!(" && {c}")).unwrap_or_default();
    let shell = if stay { "; exec \"$SHELL\" -l" } else { "" };
    args.push(format!("cd {there}{run}{shell}"));
    Ok(Some(args))
}

fn quote_sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Starts an external program with a file as the argument. `command` may have
/// its own arguments and quotes: `"C:\Program Files\x.exe" -n`.
pub fn run_with_file(command: &str, file: &Path) -> io::Result<()> {
    // A path with spaces is easily written without quotes.
    let whole = Path::new(command.trim()).is_file();
    let parts = if whole { vec![command.trim().to_string()] } else { split_command(command) };
    let mut parts = parts.into_iter();
    let Some(program) = parts.next() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    #[cfg(windows)]
    if let Some(id) = program.strip_prefix(crate::programs::APPS) {
        return crate::programs::activate(id, file);
    }
    let mut c = Command::new(program);
    c.args(parts).arg(file);
    if let Some(dir) = file.parent() {
        c.current_dir(dir);
    }
    c.spawn().map(|_| ())
}

fn split_command(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A private directory for files extracted for viewing.
pub fn temp_dir() -> io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "commander-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Like a drive without links, or a user without the right to make them.
    pub fn may_link(at: &Path) -> io::Result<()> {
        if at.to_string_lossy().contains("no-links-here") { Err(io::ErrorKind::PermissionDenied.into()) } else { Ok(()) }
    }

    /// Like a disk that writes something else.
    pub fn spoil(name: &Path, written: &Path) {
        if name.to_string_lossy().contains("spoil-me") {
            let mut data = std::fs::read(written).unwrap();
            data[0] ^= 1;
            std::fs::write(written, data).unwrap();
        }
    }

    /// Junctions need no privileges, unlike symbolic links.
    pub fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            // "/" would start an option.
            let [link, target] = [link, target].map(|p| p.components().collect::<PathBuf>());
            let s = Command::new("cmd").args(["/c", "mklink", "/J"]).args([link, target]).output().unwrap();
            assert!(s.status.success());
        }
    }

    #[test]
    fn command_lines() {
        assert_eq!(
            split_command(r#""C:\Program Files\n.exe" -n  x"#),
            [r"C:\Program Files\n.exe", "-n", "x"]
        );
    }

    #[test]
    fn a_shell_on_another_computer() {
        let server = commander_ssh::Server {
            name: "shell-test".into(),
            host: "example.test".into(),
            user: "me".into(),
            port: 2222,
            ..Default::default()
        };
        commander_ssh::set_servers(&[server]);
        let dir = fs::typed("ssh://shell-test/it's here").unwrap();
        let args = ssh_args(&dir, Some("ls -l"), true).unwrap().unwrap();
        assert_eq!(args[..7], ["-t", "-p", "2222", "-l", "me", "--", "example.test"]);
        assert_eq!(args[7], r#"cd '/it'\''s here' && ls -l; exec "$SHELL" -l"#);
        assert!(ssh_args(Path::new("/x"), None, true).unwrap().is_none());
        assert!(ssh_args(&fs::root_of("nobody"), None, true).is_err());
    }

    #[test]
    fn nesting() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("dir");
        fs::create_dir(&d).unwrap();
        assert!(is_inside(&d.join("new/deeper"), &d));
        assert!(is_inside(&d, &d));
        assert!(!is_inside(&t.path().join("dir2"), &d));
    }
}
