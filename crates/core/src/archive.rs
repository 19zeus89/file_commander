//! Reading and writing of zip, 7z and tar archives.

use crate::entry::{Entry, Kind};
use crate::ops::{self, Cancelled, Ctx, ExistsChoice, FileInfo, Thing};
use crate::{busy, fsutil, tr};
use std::collections::{HashMap, HashSet};
use crate::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Plain,
    Gz,
    Bz2,
    Xz,
    Zst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    Tar(Codec),
    /// A single compressed file such as `notes.txt.gz`.
    Single(Codec),
}

/// Formats offered in the "Pack" dialog.
pub const PACK_FORMATS: [&str; 6] = ["zip", "7z", "tar", "tar.gz", "tar.xz", "tar.zst"];

/// Other endings that mean one of [`PACK_FORMATS`] or can be made too.
const SAME: [&str; 6] = ["tgz", "txz", "tzst", "tbz", "tbz2", "tar.bz2"];

/// The ending of the name of an archive: "a.tar.gz" -> "tar.gz".
fn ending(name: &str) -> Option<&str> {
    let lower = name.to_lowercase();
    let known = PACK_FORMATS.iter().chain(&SAME).filter(|f| lower.ends_with(&format!(".{f}")));
    known.map(|f| &name[name.len() - f.len()..]).max_by_key(|e| e.len())
}

/// Without the ending: "a.b.tar.gz" -> "a.b".
pub fn stem(name: &str) -> &str {
    ending(name).map_or(name, |e| &name[..name.len() - e.len() - 1])
}

/// Which of [`PACK_FORMATS`] the ending stands for.
pub fn format_of(name: &str) -> Option<usize> {
    let e = ending(name)?.to_lowercase();
    let e = match e.as_str() {
        "tgz" => "tar.gz",
        "txz" => "tar.xz",
        "tzst" => "tar.zst",
        e => e,
    };
    PACK_FORMATS.iter().position(|f| *f == e)
}

/// The same name for another format.
pub fn with_format(name: &str, format: usize) -> String {
    if format_of(name) == Some(format) { name.into() } else { format!("{}.{}", stem(name), PACK_FORMATS[format]) }
}

/// Keeps the typed name and the chosen format of a dialog the same: the one that
/// has been changed last counts.
pub struct Agreement(std::cell::Cell<usize>);

impl Agreement {
    pub fn new(format: usize) -> Agreement {
        Agreement(format.into())
    }

    pub fn settle(&self, name: &str, format: usize) -> (String, usize) {
        let chosen = self.0.get() != format;
        let name = if chosen { with_format(name, format) } else { name.to_string() };
        let format = format_of(&name).unwrap_or(format);
        self.0.set(format);
        (name, format)
    }
}

/// What will be created: a known ending stays, otherwise that of the format is added.
pub fn full_name(name: &str, format: usize) -> String {
    let known = matches!(detect(Path::new(name)), Some(Format::Zip | Format::SevenZ | Format::Tar(_)));
    if known { name.into() } else { format!("{name}.{}", PACK_FORMATS[format]) }
}

/// Whether an archive with this name can have a password.
pub fn can_encrypt(path: &Path) -> bool {
    matches!(detect(path), Some(Format::Zip | Format::SevenZ))
}

pub fn detect(path: &Path) -> Option<Format> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let ends = |list: &[&str]| list.iter().any(|e| name.ends_with(e));
    Some(if ends(&[".zip", ".jar", ".war", ".apk", ".xapk", ".apks", ".apkm", ".cbz", ".xpi", ".whl", ".nupkg", ".vsix"]) {
        Format::Zip
    } else if ends(&[".7z"]) {
        Format::SevenZ
    } else if ends(&[".tar"]) {
        Format::Tar(Codec::Plain)
    } else if ends(&[".tar.gz", ".tgz", ".crate"]) {
        Format::Tar(Codec::Gz)
    } else if ends(&[".tar.bz2", ".tbz", ".tbz2"]) {
        Format::Tar(Codec::Bz2)
    } else if ends(&[".tar.xz", ".txz"]) {
        Format::Tar(Codec::Xz)
    } else if ends(&[".tar.zst", ".tzst"]) {
        Format::Tar(Codec::Zst)
    } else if ends(&[".gz"]) {
        Format::Single(Codec::Gz)
    } else if ends(&[".bz2"]) {
        Format::Single(Codec::Bz2)
    } else if ends(&[".xz"]) {
        Format::Single(Codec::Xz)
    } else if ends(&[".zst"]) {
        Format::Single(Codec::Zst)
    } else {
        return None;
    })
}

/// Opens on Enter.
pub fn is_archive(path: &Path) -> bool {
    detect(path).is_some()
}

/// Also recognises documents that are zip files inside (Ctrl+PgDn).
fn detect_deep(path: &Path) -> io::Result<Format> {
    if let Some(f) = detect(path) {
        return Ok(f);
    }
    let mut head = [0u8; 6];
    let n = File::open(path)?.read(&mut head)?;
    match &head[..n] {
        [b'P', b'K', 3 | 5, 4 | 6, ..] => Ok(Format::Zip),
        [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C] => Ok(Format::SevenZ),
        _ => Err(unsupported()),
    }
}

/// Looks into files only on this computer: it is asked while a menu is opened.
pub fn can_open(path: &Path) -> bool {
    if fs::is_remote(path) { is_archive(path) } else { detect_deep(path).is_ok() }
}

/// Whether files can be added to or deleted from an existing archive.
pub fn is_editable(path: &Path) -> bool {
    let format = if fs::is_remote(path) { detect(path) } else { detect_deep(path).ok() };
    matches!(format, Some(Format::Zip))
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, tr("Unsupported archive format"))
}

#[derive(Clone, Debug)]
pub struct Item {
    /// Normalised: `/` separators, no leading or trailing slash.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Default)]
pub struct Index {
    pub items: Vec<Item>,
}

impl Index {
    /// Direct children of `inner`, including directories that exist only as a
    /// part of file paths.
    pub fn list(&self, inner: &str) -> Vec<Entry> {
        let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
        let mut out: Vec<Entry> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for item in &self.items {
            let Some(rest) = item.path.strip_prefix(&prefix) else { continue };
            if rest.is_empty() {
                continue;
            }
            let (name, is_dir, own) = match rest.split_once('/') {
                Some((dir, _)) => (dir, true, false),
                None => (rest, item.is_dir, true),
            };
            if let Some(&i) = seen.get(name) {
                if own {
                    out[i].modified = item.modified.or(out[i].modified);
                }
                continue;
            }
            seen.insert(name.to_string(), out.len());
            out.push(Entry {
                name: name.to_string(),
                path: PathBuf::from(format!("{prefix}{name}")),
                kind: if is_dir { Kind::Dir } else { Kind::File },
                size: if is_dir { 0 } else { item.size },
                modified: if own { item.modified } else { None },
                attrs: 0,
                hidden: name.starts_with('.'),
                selected: false,
                dir_size: None,
            });
        }
        out
    }

    /// Number of files and their total size under any of the given paths.
    pub fn stats(&self, picks: &[String]) -> (u64, u64) {
        self.items
            .iter()
            .filter(|i| !i.is_dir && is_picked(&i.path, picks))
            .fold((0, 0), |(n, s), i| (n + 1, s + i.size))
    }
}

/// `picks` are paths inside the archive; an empty list means everything.
fn is_picked(path: &str, picks: &[String]) -> bool {
    picks.is_empty()
        || picks.iter().any(|p| {
            path.strip_prefix(p.as_str()).is_some_and(|r| r.is_empty() || r.starts_with('/'))
        })
}

fn norm(name: &str) -> String {
    name.replace('\\', "/")
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Old archivers store names in the OEM code page without marking it.
fn zip_name(raw: &[u8], decoded: io::Result<String>) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    let lang = crate::i18n::system_language();
    if matches!(lang.as_str(), "ru" | "uk" | "be" | "bg") {
        return encoding_rs::IBM866.decode(raw).0.into_owned();
    }
    decoded.unwrap_or_else(|_| String::from_utf8_lossy(raw).into_owned())
}

type Cached = (PathBuf, Option<SystemTime>, u64, Arc<Index>);
static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());
static PASSWORDS: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// Remembers a password until the program exits; it is never written to disk.
pub fn set_password(file: &Path, password: &str) {
    let mut p = PASSWORDS.lock().unwrap();
    p.retain(|(f, _)| f != file);
    p.push((file.to_path_buf(), password.to_string()));
}

/// What to say when a password is asked for. One that is known already did not
/// fit; it is forgotten, so that this is told only once.
pub fn password_request(file: &Path) -> String {
    let mut p = PASSWORDS.lock().unwrap();
    let before = p.len();
    p.retain(|(f, _)| f != file);
    match p.len() < before {
        true => format!("{}\n{}", crate::fs::show(file), tr("It was wrong, try again")),
        false => crate::fs::show(file),
    }
}

fn password(file: &Path) -> Option<String> {
    let p = PASSWORDS.lock().unwrap();
    p.iter().find(|(f, _)| f == file).map(|(_, p)| p.clone())
}

/// Table of contents, cached while the file stays unchanged.
pub fn index(file: &Path) -> io::Result<Arc<Index>> {
    let meta = fs::metadata(file)?;
    let stamp = (meta.modified().ok(), meta.len());
    if let Some(hit) = CACHE
        .lock()
        .unwrap()
        .iter()
        .find(|c| c.0 == file && (c.1, c.2) == stamp)
    {
        return Ok(hit.3.clone());
    }
    let index = Arc::new(Index { items: read_index(file).map_err(|e| in_archive(name_of(file), e))? });
    let mut cache = CACHE.lock().unwrap();
    cache.retain(|c| c.0 != file);
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push((file.to_path_buf(), stamp.0, stamp.1, index.clone()));
    Ok(index)
}

fn read_index(file: &Path) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    match detect_deep(file)? {
        Format::Zip => {
            let mut zip = open_zip(file)?;
            for i in 0..zip.len() {
                let f = zip.by_index_raw(i).map_err(zip_err)?;
                let name = zip_name(f.name_raw(), f.name().map(|n| n.into_owned()).map_err(zip_err));
                items.push(Item {
                    path: norm(&name),
                    is_dir: name.ends_with(['/', '\\']),
                    size: f.size(),
                    modified: f.last_modified().and_then(zip_time),
                });
            }
        }
        Format::SevenZ => {
            let reader = open_7z(file)?;
            for f in &reader.archive().files {
                items.push(Item {
                    path: norm(f.name()),
                    is_dir: f.is_directory(),
                    size: f.size(),
                    modified: f.has_last_modified_date.then(|| f.last_modified_date().into()),
                });
            }
        }
        Format::Tar(codec) => {
            let mut tar = tar::Archive::new(decoder(codec, File::open(file)?)?);
            for e in tar.entries()? {
                let e = e?;
                let h = e.header();
                if !(h.entry_type().is_file() || h.entry_type().is_dir()) {
                    continue;
                }
                items.push(Item {
                    path: norm(&e.path()?.to_string_lossy()),
                    is_dir: h.entry_type().is_dir(),
                    size: h.size()?,
                    modified: h.mtime().ok().map(unix_time),
                });
            }
        }
        Format::Single(_) => {
            let meta = fs::metadata(file)?;
            items.push(Item {
                path: file.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                is_dir: false,
                // The unpacked size is not known until it is unpacked.
                size: meta.len(),
                modified: meta.modified().ok(),
            });
        }
    }
    items.retain(|i| !i.path.is_empty());
    Ok(items)
}

type Zip = zip::ZipArchive<BufReader<File>>;

fn open_zip(file: &Path) -> io::Result<Zip> {
    zip::ZipArchive::new(BufReader::new(File::open(file)?)).map_err(zip_err)
}

fn open_7z(file: &Path) -> io::Result<sevenz_rust2::ArchiveReader<BufReader<File>>> {
    let pass = match password(file) {
        Some(p) => sevenz_rust2::Password::from(p.as_str()),
        None => sevenz_rust2::Password::empty(),
    };
    sevenz_rust2::ArchiveReader::new(BufReader::new(File::open(file)?), pass).map_err(sz_err)
}

/// Reads the wanted files one after another until the function says `false`. Files
/// with an unknown password are left out.
pub fn read_each(
    file: &Path,
    wanted: &dyn Fn(&str) -> bool,
    each: &mut dyn FnMut(&str, &mut dyn Read) -> bool,
) -> io::Result<()> {
    match detect_deep(file)? {
        Format::Zip => {
            let mut zip = open_zip(file)?;
            let pass = password(file);
            for i in 0..zip.len() {
                let (path, encrypted) = {
                    let f = zip.by_index_raw(i).map_err(zip_err)?;
                    let name = zip_name(f.name_raw(), f.name().map(|n| n.into_owned()).map_err(zip_err));
                    (norm(&name), f.encrypted())
                };
                if !wanted(&path) {
                    continue;
                }
                let f = match &pass {
                    Some(p) if encrypted => zip.by_index_decrypt(i, p.as_bytes()),
                    _ => zip.by_index(i),
                };
                if let Ok(mut f) = f {
                    if !each(&path, &mut f) {
                        break;
                    }
                }
            }
        }
        Format::SevenZ => {
            let read = open_7z(file)?.for_each_entries(|e, data| {
                let path = norm(e.name());
                Ok(e.is_directory() || !wanted(&path) || each(&path, data))
            });
            read.map_err(sz_err)?;
        }
        Format::Tar(codec) => {
            let mut tar = tar::Archive::new(decoder(codec, File::open(file)?)?);
            for e in tar.entries()? {
                let mut e = e?;
                let path = norm(&e.path()?.to_string_lossy());
                if wanted(&path) && !each(&path, &mut e) {
                    break;
                }
            }
        }
        Format::Single(codec) => {
            let path = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            if wanted(&path) {
                each(&path, &mut decoder(codec, File::open(file)?)?);
            }
        }
    }
    Ok(())
}

/// Marks errors that a password can fix.
#[derive(Debug)]
pub struct NeedPassword;
impl std::fmt::Display for NeedPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&tr("The archive is encrypted: a password is required"))
    }
}
impl std::error::Error for NeedPassword {}

pub fn needs_password(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<NeedPassword>())
}

/// The archive itself is the trouble, not a disk or a right. The words of the library
/// are only the details.
#[derive(Debug)]
struct Unreadable {
    format: &'static str,
    details: String,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let text = "The {} archive cannot be read. The file may have a wrong extension, be damaged or not be downloaded completely";
        f.write_str(&tr(text).replace("{}", self.format))
    }
}
impl std::error::Error for Unreadable {}

/// What the library has said about a broken archive.
pub fn details(e: &io::Error) -> Option<&str> {
    e.get_ref()?.downcast_ref::<Unreadable>().map(|u| &*u.details)
}

fn unreadable(format: &'static str, details: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Unreadable { format, details: details.to_string() })
}

/// For errors while something is read from an archive. Those of the system have a
/// code, and what the libraries do not like has none.
fn in_archive(format: &'static str, e: io::Error) -> io::Error {
    use io::ErrorKind as K;
    let own = e.get_ref().is_some_and(|r| r.is::<NeedPassword>() || r.is::<Unreadable>() || r.is::<Cancelled>());
    let theirs = matches!(e.kind(), K::InvalidData | K::InvalidInput | K::UnexpectedEof | K::Other);
    if own || !theirs || e.raw_os_error().is_some() || crate::ssh::problem(&e).is_some() {
        return e;
    }
    unreadable(format, e)
}

fn name_of(file: &Path) -> &'static str {
    match detect_deep(file) {
        Ok(Format::SevenZ) => "7z",
        Ok(Format::Tar(_)) => "TAR",
        Ok(Format::Single(Codec::Gz)) => "GZ",
        Ok(Format::Single(Codec::Bz2)) => "BZ2",
        Ok(Format::Single(Codec::Xz)) => "XZ",
        Ok(Format::Single(_)) => "ZST",
        _ => "ZIP",
    }
}

/// A file inside of an archive.
struct Packed<R>(R, &'static str);

impl<R: Read> Read for Packed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|e| in_archive(self.1, e))
    }
}

fn zip_err(e: zip::result::ZipError) -> io::Error {
    use zip::result::ZipError as Z;
    match e {
        Z::Io(e) => in_archive("ZIP", e),
        Z::InvalidPassword | Z::UnsupportedArchive(Z::PASSWORD_REQUIRED) => {
            io::Error::other(NeedPassword)
        }
        e => unreadable("ZIP", e),
    }
}

fn sz_err(e: sevenz_rust2::Error) -> io::Error {
    use sevenz_rust2::Error as S;
    match e {
        S::PasswordRequired | S::MaybeBadPassword(_) => io::Error::other(NeedPassword),
        S::Io(e, _) => in_archive("7z", e),
        e => unreadable("7z", e),
    }
}

fn unix_time(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
}

fn zip_time(t: zip::DateTime) -> Option<SystemTime> {
    use chrono::TimeZone;
    chrono::Local
        .with_ymd_and_hms(
            t.year().into(),
            t.month().into(),
            t.day().into(),
            t.hour().into(),
            t.minute().into(),
            t.second().into(),
        )
        .earliest()
        .map(SystemTime::from)
}

fn to_zip_time(t: SystemTime) -> Option<zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let t = chrono::DateTime::<chrono::Local>::from(t);
    zip::DateTime::from_date_and_time(
        t.year().try_into().ok()?,
        t.month() as u8,
        t.day() as u8,
        t.hour() as u8,
        t.minute() as u8,
        // Leap seconds do not fit into a DOS timestamp.
        t.second().min(59) as u8,
    )
    .ok()
}

fn decoder(codec: Codec, file: File) -> io::Result<Box<dyn Read>> {
    let r = BufReader::with_capacity(1 << 16, file);
    Ok(match codec {
        Codec::Plain => Box::new(r),
        Codec::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Codec::Zst => Box::new(zstd::stream::read::Decoder::new(r)?),
    })
}

/// A relative path that cannot escape the destination directory, or `None`
/// when the archive is trying to do so.
pub fn safe_path(inner: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in inner.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ => {}
        }
        let clean: String = part
            .chars()
            .map(|c| match c {
                '\0'..='\x1f' => '_',
                ':' | '*' | '?' | '"' | '<' | '>' | '|' if cfg!(windows) => '_',
                c => c,
            })
            .collect();
        // Windows silently strips these, which could make two names collide.
        let clean = if cfg!(windows) { clean.trim_end_matches(['.', ' ']) } else { &clean };
        if clean.is_empty() {
            return None;
        }
        out.push(clean);
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Unpacks `picks` (paths inside the archive, empty = everything) into `dest`.
/// `base` is the part of the inner path that is not recreated.
pub fn extract(
    ctx: &mut Ctx,
    file: &Path,
    base: &str,
    picks: &[String],
    dest: &Path,
) -> Result<(), Cancelled> {
    loop {
        let errors = ctx.errors();
        let done = extract_once(ctx, file, base, picks, dest);
        if done.is_ok() && ctx.errors() == errors {
            return ops::drop_displaced(ctx);
        }
        ops::put_back(ctx);
        match done {
            Ok(()) => return Ok(()),
            Err(Fail::Cancelled) => return Err(Cancelled),
            Err(Fail::Io(e)) if needs_password(&e) => {
                let pass = ctx.ask_password(file)?;
                set_password(file, &pass);
            }
            Err(Fail::Io(e)) => {
                ctx.fail(file, &e);
                return Ok(());
            }
        }
    }
}

enum Fail {
    Cancelled,
    Io(io::Error),
}
impl From<Cancelled> for Fail {
    fn from(_: Cancelled) -> Self {
        Fail::Cancelled
    }
}
impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Io(e)
    }
}

fn extract_once(
    ctx: &mut Ctx,
    file: &Path,
    base: &str,
    picks: &[String],
    dest: &Path,
) -> Result<(), Fail> {
    let (files, bytes) = index(file)?.stats(picks);
    ctx.set_totals(files, bytes);
    fs::create_dir_all(dest)?;
    let base = if base.is_empty() { String::new() } else { format!("{base}/") };
    let mut inside = Inside::new(dest)?;

    // Returns the target path, or None to skip the item. `size` is None for a folder.
    let mut place = |ctx: &mut Ctx, path: &str, size: Option<u64>| -> Result<Option<PathBuf>, Fail> {
        if path.is_empty() || !is_picked(path, picks) {
            return Ok(None);
        }
        let rel = path.strip_prefix(&base).unwrap_or(path);
        let Some(p) = safe_path(rel) else {
            ctx.note(format!("{}: {}", tr("Unsafe path skipped"), path));
            return Ok(None);
        };
        let Some(size) = size else { return Ok(inside.folder(ctx, &p)?) };
        let dir = inside.folder(ctx, p.parent().unwrap_or(Path::new("")))?;
        if dir.is_none() {
            ctx.skip_file(size);
        }
        Ok(dir.zip(p.file_name()).map(|(d, n)| d.join(n)))
    };

    match detect_deep(file)? {
        Format::Zip => {
            let mut zip = open_zip(file)?;
            let pass = password(file);
            for i in 0..zip.len() {
                ctx.check()?;
                let (name, is_dir, encrypted) = {
                    let f = zip.by_index_raw(i).map_err(zip_err)?;
                    let n =
                        zip_name(f.name_raw(), f.name().map(|n| n.into_owned()).map_err(zip_err));
                    (n.clone(), n.ends_with(['/', '\\']), f.encrypted())
                };
                let path = norm(&name);
                let size = (!is_dir).then(|| zip.by_index_raw(i).map_or(0, |f| f.size()));
                let Some(target) = place(ctx, &path, size)? else { continue };
                if is_dir {
                    fs::create_dir_all(&target)?;
                    continue;
                }
                let f = if encrypted {
                    let pass = pass.as_ref().ok_or_else(|| io::Error::other(NeedPassword))?;
                    zip.by_index_decrypt(i, pass.as_bytes()).map_err(zip_err)?
                } else {
                    zip.by_index(i).map_err(zip_err)?
                };
                let size = f.size();
                let time = f.last_modified().and_then(zip_time);
                let mode = f.unix_mode();
                write_item(ctx, &path, &target, size, time, mode, &mut Packed(f, "ZIP"))?;
            }
        }
        Format::SevenZ => {
            let mut reader = open_7z(file)?;
            let mut stop = None;
            let res = reader.for_each_entries(|e, data| {
                let path = norm(e.name());
                let step = (|| -> Result<(), Fail> {
                    ctx.check()?;
                    let size = (!e.is_directory()).then(|| e.size());
                    let Some(target) = place(ctx, &path, size)? else { return Ok(()) };
                    if e.is_directory() {
                        fs::create_dir_all(&target)?;
                        return Ok(());
                    }
                    let time = e.has_last_modified_date.then(|| e.last_modified_date().into());
                    write_item(ctx, &path, &target, e.size(), time, None, &mut Packed(data, "7z"))
                })();
                match step {
                    Ok(()) => Ok(true),
                    Err(f) => {
                        stop = Some(f);
                        Err(sevenz_rust2::Error::Other("stopped".into()))
                    }
                }
            });
            if let Some(f) = stop {
                return Err(f);
            }
            res.map_err(sz_err)?;
        }
        Format::Tar(codec) => {
            let broken = |e| in_archive("TAR", e);
            let mut tar = tar::Archive::new(decoder(codec, File::open(file)?).map_err(broken)?);
            // Links are created last, so nothing can be written through them.
            let mut links = Vec::new();
            for e in tar.entries().map_err(broken)? {
                ctx.check()?;
                let e = e.map_err(broken)?;
                let path = norm(&e.path().map_err(broken)?.to_string_lossy());
                let h = e.header().clone();
                let ty = h.entry_type();
                let size = (!ty.is_dir()).then(|| h.size().unwrap_or(0));
                let Some(target) = place(ctx, &path, size)? else { continue };
                if ty.is_dir() {
                    fs::create_dir_all(&target)?;
                } else if ty.is_file() {
                    let time = h.mtime().ok().map(unix_time);
                    write_item(ctx, &path, &target, h.size().map_err(broken)?, time, h.mode().ok(), &mut Packed(e, "TAR"))?;
                } else if ty.is_symlink() {
                    if let Some(to) = e.link_name().map_err(broken)? {
                        links.push((target, to.into_owned()));
                    }
                }
            }
            for (at, to) in links {
                make_link(ctx, &at, &to)?;
            }
            // The checksum of the whole archive comes last.
            io::copy(&mut tar.into_inner(), &mut io::sink()).map_err(broken)?;
        }
        Format::Single(codec) => {
            let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            if let Some(target) = place(ctx, &name, Some(0))? {
                let time = fs::metadata(file)?.modified().ok();
                let kind = name_of(file);
                let r = decoder(codec, File::open(file)?).map_err(|e| in_archive(kind, e))?;
                write_item(ctx, &name, &target, 0, time, None, &mut Packed(r, kind))?;
            }
        }
    }
    Ok(())
}

/// What is extracted stays in the chosen folder, also if there are links in it that
/// lead to other places.
struct Inside {
    root: PathBuf,
    real: PathBuf,
    /// Where the folders of the archive are, `None` if nothing is extracted there.
    known: HashMap<PathBuf, Option<PathBuf>>,
}

impl Inside {
    fn new(root: &Path) -> io::Result<Self> {
        Ok(Inside { root: root.into(), real: fs::canonicalize(root)?, known: HashMap::new() })
    }

    /// The place for a folder of the archive. If something is there already, the user
    /// may have chosen another name.
    fn folder(&mut self, ctx: &mut Ctx, dir: &Path) -> Result<Option<PathBuf>, Cancelled> {
        let (Some(up), Some(name)) = (dir.parent(), dir.file_name()) else { return Ok(Some(self.root.clone())) };
        if let Some(known) = self.known.get(dir) {
            return Ok(known.clone());
        }
        let place = match self.folder(ctx, up)? {
            None => None,
            Some(up_there) => {
                let to = up_there.join(name);
                if !fsutil::is_link(&to) {
                    let from = FileInfo::packed(&dir.to_string_lossy(), Thing::Folder, 0, None);
                    ops::enter(ctx, &from, &to, up.as_os_str().is_empty(), false)?
                } else if fs::canonicalize(&to).is_ok_and(|real| real.starts_with(&self.real) && fs::is_dir(&real)) {
                    Some(to)
                } else {
                    ctx.fail(&to, &io::Error::other(tr("The link leads out of the folder, nothing is extracted there")));
                    None
                }
            }
        };
        self.known.insert(dir.into(), place.clone());
        Ok(place)
    }
}

#[cfg(unix)]
fn make_link(ctx: &mut Ctx, at: &Path, to: &Path) -> Result<(), Cancelled> {
    if let Some(dir) = at.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let name = at.file_name().unwrap_or_default().to_string_lossy();
    let source = FileInfo { target: Some(to.into()), ..FileInfo::packed(&name, Thing::Link, 0, None) };
    let ExistsChoice::Write(at, seen) = ctx.resolve_exists(&source, at.to_path_buf())? else { return Ok(()) };
    let made = if seen.is_none() {
        std::os::unix::fs::symlink(to, &at)
    } else {
        let new = fsutil::aside(&at);
        std::os::unix::fs::symlink(to, &new).and_then(|()| ctx.settle(&source, &new, &at, seen).map(|_| ()).map_err(io::Error::other))
    };
    if let Err(e) = made {
        ctx.fail(&at, &e);
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_link(ctx: &mut Ctx, at: &Path, _: &Path) -> Result<(), Cancelled> {
    ctx.note(format!("{}: {}", tr("Symbolic link skipped"), fs::show(&at)));
    Ok(())
}

fn write_item(
    ctx: &mut Ctx,
    from: &str,
    target: &Path,
    size: u64,
    time: Option<SystemTime>,
    mode: Option<u32>,
    data: &mut dyn Read,
) -> Result<(), Fail> {
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    ctx.start_file(Path::new(from), target, size);
    let source = FileInfo::packed(from, Thing::File, size, time);
    let (target, seen, append) = match ctx.resolve_exists(&source, target.to_path_buf())? {
        ExistsChoice::Write(p, seen) => (p, seen, false),
        ExistsChoice::Append(p) => (p, None, true),
        ExistsChoice::Skip => {
            ctx.skip_file(size);
            return Ok(());
        }
    };
    let (_taken, _) = busy::take(ctx, &target)?;
    if append {
        let mut out = File::options().append(true).open(&target)?;
        let before = out.metadata()?.len();
        if let Err(e) = ctx.pump(data, &mut out).map_err(Fail::from).and_then(|()| Ok(out.flush()?)) {
            let _ = out.set_len(before);
            return Err(e);
        }
        ctx.finish_file();
        return Ok(());
    }
    // An old file stays until the new one is complete.
    let create = |path: &Path| File::options().write(true).create_new(true).open(path);
    let (mut out, new) = match seen.is_none().then(|| create(&target)) {
        Some(Ok(f)) => (f, target.clone()),
        Some(Err(e)) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {
            let new = fsutil::aside(&target);
            (create(&new)?, new)
        }
    };
    let res = (|| -> Result<(), Fail> {
        ctx.pump(data, &mut out)?;
        out.flush()?;
        if let Some(t) = time {
            let _ = out.set_modified(t);
        }
        Ok(())
    })();
    drop(out);
    if let Err(e) = res {
        // Half of a file is worse than none.
        let _ = fs::remove_file(&new);
        return Err(e);
    }
    set_mode(&new, mode);
    if new != target && ctx.settle(&source, &new, &target, seen)?.is_none() {
        ctx.skip_file(0);
        return Ok(());
    }
    ctx.finish_file();
    Ok(())
}

#[cfg(unix)]
fn set_mode(target: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(m) = mode {
        // Never restore setuid bits from an archive.
        let _ = fs::set_permissions(target, fs::Permissions::from_mode(m & 0o777));
    }
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: Option<u32>) {}

#[derive(Clone, Debug)]
pub struct PackOptions {
    /// 0 (store) to 9 (best).
    pub level: u32,
    pub password: Option<String>,
}

impl Default for PackOptions {
    fn default() -> Self {
        PackOptions { level: 6, password: None }
    }
}

/// Files and directories to be packed: the real path and the path inside.
/// Where a walk is. Every link that is followed adds the place that it leads to.
struct Way<'a> {
    place: PathBuf,
    up: Option<&'a Way<'a>>,
}

impl Way<'_> {
    /// Whether `target` has the place, so that following it would never end.
    fn is_in(&self, target: &Path) -> bool {
        self.place.starts_with(target) || self.up.is_some_and(|w| w.is_in(target))
    }
}

/// The files to pack. No format here keeps every kind of link, so the user decides
/// what comes instead of it.
fn collect(ctx: &mut Ctx, sources: &[PathBuf], prefix: &str) -> Result<Vec<Source>, Cancelled> {
    struct Walk<'a> {
        ctx: &'a mut Ctx,
        roots: Vec<PathBuf>,
        out: Vec<Source>,
    }
    impl Walk<'_> {
        fn walk(&mut self, p: &Path, name: String, way: Option<&Way>) -> Result<(), Cancelled> {
            self.ctx.check()?;
            let meta = match fs::symlink_metadata(p) {
                Ok(m) => m,
                Err(e) => {
                    self.ctx.fail(p, &e);
                    return Ok(());
                }
            };
            if meta.file_type().is_symlink() {
                return self.link(p, name, way);
            }
            self.add(p, name, meta, way)
        }

        fn link(&mut self, p: &Path, name: String, way: Option<&Way>) -> Result<(), Cancelled> {
            let (meta, target) = match fs::metadata(p).and_then(|m| Ok((m, fsutil::real_place(p)?))) {
                Ok(both) => both,
                Err(e) => {
                    let gone = e.kind() == io::ErrorKind::NotFound;
                    let e = if gone { io::Error::new(e.kind(), tr("The target of the link does not exist")) } else { e };
                    self.ctx.fail(p, &e);
                    return Ok(());
                }
            };
            if meta.is_dir() && way.is_some_and(|w| w.is_in(&target)) {
                self.ctx.omit("Not packed, the link leads back to a folder that it is in", p);
                return Ok(());
            }
            let outside = !self.roots.iter().any(|r| target.starts_with(r));
            if !self.ctx.ask_pack_link(p, target.clone(), outside)? {
                self.ctx.omit("The link was not packed", p);
                return Ok(());
            }
            self.add(p, name, meta, Some(&Way { place: target, up: way }))
        }

        fn add(&mut self, p: &Path, name: String, meta: fs::Metadata, way: Option<&Way>) -> Result<(), Cancelled> {
            if !meta.is_dir() {
                self.ctx.add_totals(1, meta.len());
                self.out.push(Source { path: p.into(), name, meta });
                return Ok(());
            }
            self.out.push(Source { path: p.into(), name: name.clone(), meta });
            let list = || fs::read_dir(p)?.map(|i| i.map(|i| i.path())).collect::<io::Result<Vec<_>>>();
            let mut items = match list() {
                Ok(i) => i,
                Err(e) => {
                    self.ctx.fail(p, &e);
                    return Ok(());
                }
            };
            items.sort();
            for i in items {
                let last = i.file_name().unwrap_or_default();
                let here = way.map(|w| Way { place: w.place.join(last), up: w.up });
                self.walk(&i, format!("{name}/{}", fs::show_name(last)), here.as_ref())?;
            }
            Ok(())
        }
    }
    let real = |p: &PathBuf| fsutil::real_place(p).unwrap_or_else(|_| p.clone());
    // The link itself may be picked; it leads out unless its target is picked, too.
    let roots = sources.iter().filter(|s| !fsutil::is_link(s)).map(real).collect();
    let mut w = Walk { ctx, roots, out: Vec::new() };
    for s in sources {
        let name = s.file_name().unwrap_or_default().to_string_lossy();
        let name = if prefix.is_empty() { name.into_owned() } else { format!("{prefix}/{name}") };
        let way = Way { place: real(s), up: None };
        w.walk(s, name, (!fsutil::is_link(s)).then_some(&way))?;
    }
    Ok(w.out)
}

struct Source {
    path: PathBuf,
    name: String,
    meta: fs::Metadata,
}

/// Feeds a file to a compressor, reporting progress and honouring
/// pause/cancel on the way.
struct Tracked<'a> {
    file: File,
    ctx: &'a mut Ctx,
}

impl Read for Tracked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctx.check().map_err(|_| io::Error::other(Cancelled))?;
        let n = self.file.read(buf)?;
        self.ctx.add_bytes(n as u64);
        Ok(n)
    }
}

fn is_cancel(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<Cancelled>())
}

/// Creates `target` or adds to it when it is an existing zip archive.
/// `prefix` is the directory inside the archive.
pub fn pack(
    ctx: &mut Ctx,
    sources: &[PathBuf],
    target: &Path,
    prefix: &str,
    opt: &PackOptions,
) -> Result<(), Cancelled> {
    let format = match detect_deep(target).ok().or_else(|| detect(target)) {
        Some(f) => f,
        None => {
            ctx.fail(target, &unsupported());
            return Ok(());
        }
    };
    let (_taken, _) = busy::take(ctx, target)?;
    let seen = fsutil::Stamp::of(target);
    let exists = seen.is_some();
    if exists && format != Format::Zip {
        let e = io::Error::new(
            io::ErrorKind::Unsupported,
            tr("Only zip archives can be modified; choose another name"),
        );
        ctx.fail(target, &e);
        return Ok(());
    }
    let mut items = collect(ctx, sources, prefix)?;
    items.retain(|i| i.path != target);
    // Everything goes to a temporary file, so a failure leaves the old archive
    // intact.
    let tmp = fsutil::aside(target);
    let res = match format {
        Format::Zip => write_zip(ctx, exists.then_some(target), &tmp, &items, &[], opt),
        Format::SevenZ => write_7z(ctx, &tmp, &items, opt),
        Format::Tar(codec) => write_tar(ctx, &tmp, &items, codec, opt),
        Format::Single(codec) => write_single(ctx, &tmp, &items, codec, opt),
    };
    replace(ctx, res, &tmp, target, seen)
}

/// Deletes paths from a zip archive.
pub fn delete(ctx: &mut Ctx, file: &Path, picks: &[String]) -> Result<(), Cancelled> {
    if !is_editable(file) {
        let e = io::Error::new(io::ErrorKind::Unsupported, tr("Only zip archives can be modified"));
        ctx.fail(file, &e);
        return Ok(());
    }
    let (_taken, _) = busy::take(ctx, file)?;
    let seen = fsutil::Stamp::of(file);
    let tmp = fsutil::aside(file);
    let res = write_zip(ctx, Some(file), &tmp, &[], picks, &PackOptions::default());
    replace(ctx, res, &tmp, file, seen)
}

/// The old archive goes only now, and only if nobody else has changed it.
fn replace(
    ctx: &mut Ctx,
    res: io::Result<()>,
    tmp: &Path,
    to: &Path,
    seen: Option<fsutil::Stamp>,
) -> Result<(), Cancelled> {
    let res = res.and_then(|()| {
        if fsutil::Stamp::of(to) != seen {
            return Err(io::Error::other(tr("Another program has changed the file in the meantime")));
        }
        if seen.is_some() { fsutil::replace(tmp, to) } else { fs::rename(tmp, to) }
    });
    if let Err(e) = res {
        let _ = fs::remove_file(tmp);
        if is_cancel(&e) {
            return Err(Cancelled);
        }
        ctx.fail(to, &e);
    }
    Ok(())
}

fn write_zip(
    ctx: &mut Ctx,
    old: Option<&Path>,
    out: &Path,
    items: &[Source],
    remove: &[String],
    opt: &PackOptions,
) -> io::Result<()> {
    let mut w = zip::ZipWriter::new(BufWriter::new(File::create(out)?));
    if let Some(old) = old {
        let new: HashSet<&str> = items.iter().map(|i| i.name.as_str()).collect();
        let mut zip = open_zip(old)?;
        for i in 0..zip.len() {
            ctx.check().map_err(io::Error::other)?;
            let f = zip.by_index_raw(i).map_err(zip_err)?;
            let name = norm(&zip_name(
                f.name_raw(),
                f.name().map(|n| n.into_owned()).map_err(zip_err),
            ));
            let gone = !remove.is_empty() && is_picked(&name, remove);
            if !gone && !new.contains(name.as_str()) {
                w.raw_copy_file(f).map_err(zip_err)?;
            }
        }
    }
    for item in items {
        let mut o = zip::write::SimpleFileOptions::default()
            .large_file(item.meta.len() >= u32::MAX as u64);
        o = if opt.level == 0 {
            o.compression_method(zip::CompressionMethod::Stored)
        } else {
            o.compression_method(zip::CompressionMethod::Deflated)
                .compression_level(Some(opt.level.min(9) as i64))
        };
        if let Some(t) = item.meta.modified().ok().and_then(to_zip_time) {
            o = o.last_modified_time(t);
        }
        #[cfg(unix)]
        {
            o = o.unix_permissions(item.meta.mode().unwrap_or(0o644) & 0o777);
        }
        if item.meta.is_dir() {
            w.add_directory(item.name.as_str(), o).map_err(zip_err)?;
            continue;
        }
        let Some(file) = open_source(ctx, item) else { continue };
        match opt.password.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => w.start_file(
                item.name.as_str(),
                o.with_aes_encryption(zip::AesMode::Aes256, p),
            ),
            None => w.start_file(item.name.as_str(), o),
        }
        .map_err(zip_err)?;
        io::copy(&mut Tracked { file, ctx }, &mut w)?;
        ctx.finish_file();
    }
    w.finish().map_err(zip_err)?.flush()
}

fn open_source(ctx: &mut Ctx, item: &Source) -> Option<File> {
    ctx.start_file(&item.path, Path::new(&item.name), item.meta.len());
    match File::open(&item.path) {
        Ok(f) => Some(f),
        Err(e) => {
            ctx.fail(&item.path, &e);
            ctx.skip_file(item.meta.len());
            None
        }
    }
}

fn write_7z(ctx: &mut Ctx, out: &Path, items: &[Source], opt: &PackOptions) -> io::Result<()> {
    use sevenz_rust2::{encoder_options as eo, ArchiveEntry, ArchiveWriter};
    let mut w = ArchiveWriter::new(BufWriter::new(File::create(out)?)).map_err(sz_err)?;
    let entry = |item: &Source| {
        if item.meta.local().is_some() {
            return ArchiveEntry::from_path(&item.path, item.name.clone());
        }
        let dir = item.meta.is_dir();
        let new = if dir { ArchiveEntry::new_directory } else { ArchiveEntry::new_file };
        let mut e = new(&item.name);
        if let Some(t) = item.meta.modified().ok().and_then(|t| t.try_into().ok()) {
            e.last_modified_date = t;
            e.has_last_modified_date = true;
        }
        e
    };
    let mut methods: Vec<sevenz_rust2::EncoderConfiguration> = Vec::new();
    if let Some(p) = opt.password.as_deref().filter(|p| !p.is_empty()) {
        methods.push(eo::AesEncoderOptions::new(p.into()).into());
    }
    methods.push(eo::Lzma2Options::from_level(opt.level).into());
    w.set_content_methods(methods);
    for item in items {
        if item.meta.is_dir() {
            let e = entry(item);
            w.push_archive_entry::<File>(e, None).map_err(sz_err)?;
            continue;
        }
        let Some(file) = open_source(ctx, item) else { continue };
        let e = entry(item);
        w.push_archive_entry(e, Some(Tracked { file, ctx })).map_err(sz_err)?;
        ctx.finish_file();
    }
    w.finish()?.flush()
}

fn write_tar(
    ctx: &mut Ctx,
    out: &Path,
    items: &[Source],
    codec: Codec,
    opt: &PackOptions,
) -> io::Result<()> {
    fn fill<W: Write>(ctx: &mut Ctx, w: W, items: &[Source]) -> io::Result<W> {
        let mut tar = tar::Builder::new(w);
        for item in items {
            let mut h = tar::Header::new_gnu();
            match &item.meta {
                fs::Metadata::Local(m) => h.set_metadata(m),
                m => {
                    let dir = m.is_dir();
                    h.set_entry_type(if dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
                    h.set_mode(m.mode().unwrap_or(if dir { 0o755 } else { 0o644 }));
                    let time = m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
                    h.set_mtime(time.unwrap_or_default().as_secs());
                    h.set_size(m.len());
                }
            }
            if item.meta.is_dir() {
                h.set_size(0);
                tar.append_data(&mut h, format!("{}/", item.name), io::empty())?;
                continue;
            }
            let Some(file) = open_source(ctx, item) else { continue };
            // The header is already written: a file that grows meanwhile is
            // cut, one that shrinks is padded.
            let size = item.meta.len();
            let data = Tracked { file, ctx }.take(size).chain(io::repeat(0)).take(size);
            tar.append_data(&mut h, &item.name, data)?;
            ctx.finish_file();
        }
        tar.into_inner()
    }
    compress(codec, opt, File::create(out)?, |w| fill(ctx, w, items).map(|_| ()))
}

fn write_single(
    ctx: &mut Ctx,
    out: &Path,
    items: &[Source],
    codec: Codec,
    opt: &PackOptions,
) -> io::Result<()> {
    let [item] = items else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            tr("This format holds a single file; use tar, zip or 7z"),
        ));
    };
    if item.meta.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let Some(file) = open_source(ctx, item) else { return Ok(()) };
    compress(codec, opt, File::create(out)?, |w| {
        io::copy(&mut Tracked { file, ctx }, w).map(|_| ())
    })?;
    ctx.finish_file();
    Ok(())
}

fn compress(
    codec: Codec,
    opt: &PackOptions,
    out: File,
    fill: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let mut out = BufWriter::new(out);
    match codec {
        Codec::Plain => fill(&mut out)?,
        Codec::Gz => {
            let mut w = flate2::write::GzEncoder::new(&mut out, flate2::Compression::new(opt.level));
            fill(&mut w)?;
            w.finish()?;
        }
        Codec::Bz2 => {
            let level = bzip2::Compression::new(opt.level.clamp(1, 9));
            let mut w = bzip2::write::BzEncoder::new(&mut out, level);
            fill(&mut w)?;
            w.finish()?;
        }
        Codec::Xz => {
            let options = lzma_rust2::XzOptions::with_preset(opt.level);
            let mut w = lzma_rust2::XzWriter::new(&mut out, options)?;
            fill(&mut w)?;
            w.finish()?;
        }
        Codec::Zst => {
            let mut w = zstd::stream::write::Encoder::new(&mut out, opt.level as i32 * 2)?;
            fill(&mut w)?;
            w.finish()?;
        }
    }
    out.flush()
}

/// Reads everything to check the stored checksums.
pub fn test(ctx: &mut Ctx, file: &Path) -> Result<(), Cancelled> {
    loop {
        let res = (|| -> Result<(), Fail> {
            let (files, bytes) = index(file)?.stats(&[]);
            ctx.set_totals(files, bytes);
            let mut sink = io::sink();
            match detect_deep(file)? {
                Format::Zip => {
                    let mut zip = open_zip(file)?;
                    let pass = password(file).unwrap_or_default();
                    for i in 0..zip.len() {
                        let enc = zip.by_index_raw(i).map_err(zip_err)?.encrypted();
                        if enc && pass.is_empty() {
                            return Err(io::Error::other(NeedPassword).into());
                        }
                        let mut f = if enc {
                            zip.by_index_decrypt(i, pass.as_bytes()).map_err(zip_err)?
                        } else {
                            zip.by_index(i).map_err(zip_err)?
                        };
                        let name = norm(&f.name().map_err(zip_err)?);
                        ctx.start_file(Path::new(&name), Path::new(""), f.size());
                        ctx.pump(&mut f, &mut sink)?;
                        ctx.finish_file();
                    }
                }
                Format::SevenZ => {
                    let mut stop = None;
                    let res = open_7z(file)?.for_each_entries(|e, data| {
                        ctx.start_file(Path::new(e.name()), Path::new(""), e.size());
                        match ctx.pump(data, &mut sink) {
                            Ok(()) => {
                                if !e.is_directory() {
                                    ctx.finish_file();
                                }
                                Ok(true)
                            }
                            Err(f) => {
                                stop = Some(f);
                                Err(sevenz_rust2::Error::Other("stopped".into()))
                            }
                        }
                    });
                    if let Some(f) = stop {
                        return Err(f.into());
                    }
                    res.map_err(sz_err)?;
                }
                Format::Tar(codec) => {
                    let mut tar = tar::Archive::new(decoder(codec, File::open(file)?)?);
                    for e in tar.entries()? {
                        let mut e = e?;
                        let name = norm(&e.path()?.to_string_lossy());
                        ctx.start_file(Path::new(&name), Path::new(""), e.size());
                        ctx.pump(&mut e, &mut sink)?;
                        ctx.finish_file();
                    }
                    io::copy(&mut tar.into_inner(), &mut sink)?;
                }
                Format::Single(codec) => {
                    ctx.start_file(file, Path::new(""), 0);
                    ctx.pump(&mut decoder(codec, File::open(file)?)?, &mut sink)?;
                    ctx.finish_file();
                }
            }
            Ok(())
        })();
        match res {
            Ok(()) => return Ok(()),
            Err(Fail::Cancelled) => return Err(Cancelled),
            Err(Fail::Io(e)) if needs_password(&e) => {
                let pass = ctx.ask_password(file)?;
                set_password(file, &pass);
            }
            Err(Fail::Io(e)) => {
                ctx.fail(file, &in_archive(name_of(file), e));
                return Ok(());
            }
        }
    }
}

impl From<crate::ops::PumpError> for Fail {
    fn from(e: crate::ops::PumpError) -> Self {
        match e {
            crate::ops::PumpError::Cancelled => Fail::Cancelled,
            crate::ops::PumpError::Io(e) => Fail::Io(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_format() {
        let mut name = "my.data v1.2.zip".to_string();
        for (format, expected) in [
            (1, "my.data v1.2.7z"),
            (3, "my.data v1.2.tar.gz"),
            (2, "my.data v1.2.tar"),
            (0, "my.data v1.2.zip"),
        ] {
            name = with_format(&name, format);
            assert_eq!((name.as_str(), format_of(&name)), (expected, Some(format)));
        }
        assert_eq!(with_format("a.TGZ", 3), "a.TGZ");
        assert_eq!(with_format("a.tar.bz2", 0), "a.zip");
        assert_eq!(with_format("notes", 1), "notes.7z");
        assert_eq!((format_of("a.b"), format_of("zip"), format_of("a.Txz")), (None, None, Some(4)));
        assert_eq!(full_name("report.2024", 1), "report.2024.7z");
        assert_eq!(full_name("a.tar.bz2", 0), "a.tar.bz2");
        assert_eq!(full_name("data.gz", 0), "data.gz.zip");
        let a = Agreement::new(0);
        assert_eq!(a.settle("x/a.zip", 1), ("x/a.7z".into(), 1));
        assert_eq!(a.settle("x/a.tar.gz", 1), ("x/a.tar.gz".into(), 3));
        assert_eq!(a.settle("x/a", 3), ("x/a".into(), 3));
        assert_eq!(a.settle("x/a", 0), ("x/a.zip".into(), 0));
        assert_eq!(stem("архив.tar.zst"), "архив");
    }

    #[test]
    fn paths_cannot_escape() {
        assert_eq!(safe_path("a/b.txt"), Some(PathBuf::from("a").join("b.txt")));
        assert_eq!(safe_path("/etc/passwd"), Some(PathBuf::from("etc").join("passwd")));
        assert_eq!(safe_path("../x"), None);
        assert_eq!(safe_path("a/../../x"), None);
        assert_eq!(safe_path("a\\..\\..\\x"), None);
        assert_eq!(safe_path(""), None);
        #[cfg(windows)]
        assert_eq!(safe_path("C:/x"), Some(PathBuf::from("C_").join("x")));
    }

    #[test]
    fn implied_directories() {
        let item = |p: &str, d| Item { path: p.into(), is_dir: d, size: 5, modified: None };
        let idx = Index { items: vec![item("a/b/c.txt", false), item("a", true), item("z", false)] };
        let names = |inner: &str| -> Vec<(String, bool)> {
            idx.list(inner).into_iter().map(|e| (e.name.clone(), e.is_dir())).collect()
        };
        assert_eq!(names(""), [("a".into(), true), ("z".into(), false)]);
        assert_eq!(names("a"), [("b".into(), true)]);
        assert_eq!(names("a/b"), [("c.txt".into(), false)]);
        assert_eq!(idx.stats(&["a".into()]), (1, 5));
        // "a" must not pick "ab".
        assert!(!is_picked("ab", &["a".into()]));
    }
}
