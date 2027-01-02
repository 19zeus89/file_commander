//! Reading and writing of zip, 7z and tar archives, reading of RAR, CAB and ISO.

use crate::entry::{Entry, Kind};
use crate::ops::{self, Cancelled, Ctx, ExistsChoice, FileInfo, Pace, Thing};
use crate::libarchive::{self, Kind as Old};
use crate::{busy, fsutil, rar, threads, tr, udf};
use std::collections::{HashMap, HashSet};
use crate::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    Rar,
    Cab,
    /// An image of a disc.
    Iso,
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
    } else if ends(&[".rar", ".cbr"]) {
        Format::Rar
    } else if ends(&[".cab"]) {
        Format::Cab
    } else if ends(&[".iso"]) {
        Format::Iso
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
    let mut file = File::open(path)?;
    let n = file.read(&mut head)?;
    match &head[..n] {
        [b'P', b'K', 3 | 5, 4 | 6, ..] => Ok(Format::Zip),
        [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C] => Ok(Format::SevenZ),
        b"Rar!\x1a\x07" => Ok(Format::Rar),
        [b'M', b'S', b'C', b'F', 0, 0] => Ok(Format::Cab),
        _ => {
            let mut mark = [0u8; 5];
            let read = file.seek(SeekFrom::Start(0x8001)).and_then(|_| file.read_exact(&mut mark));
            if read.is_ok() && &mark == b"CD001" { Ok(Format::Iso) } else { Err(unsupported()) }
        }
    }
}

/// An image of a disc, which the system can show as a drive.
pub fn is_image(path: &Path) -> bool {
    detect(path) == Some(Format::Iso)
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

/// What the formats that can only be read tell about a file.
#[derive(Clone, Debug)]
pub struct Part {
    pub item: Item,
    pub mode: Option<u32>,
    /// Where a link leads.
    pub link: Option<String>,
}

#[derive(Debug, Default)]
pub struct Index {
    pub items: Vec<Item>,
    /// The archive does not tell in which encoding some of the names are.
    pub unsure: bool,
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
                hidden: false,
                dotted: name.starts_with('.'),
                selected: false,
                dir_size: None,
            });
        }
        out
    }

    /// How many files cannot be on this disk with the names that they have here.
    pub fn changed_names(&self) -> usize {
        let mut seen = HashSet::new();
        let differs = |i: &&Item| {
            let place = safe_path(&i.path);
            let same = place.as_ref().is_some_and(|p| p.to_string_lossy().replace('\\', "/") == i.path);
            let lower = cfg!(any(windows, target_os = "macos"));
            let key = if lower { i.path.to_lowercase() } else { i.path.clone() };
            !same || !seen.insert(key)
        };
        self.items.iter().filter(|i| !i.is_dir).filter(differs).count()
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

pub(crate) fn norm(name: &str) -> String {
    name.replace('\\', "/")
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Encodings that names can be read in. The first one means what the program finds
/// best, the last one is that of the first archivers.
pub const NAME_ENCODINGS: [&str; 13] = [
    "", "UTF-8", "IBM866", "windows-1251", "KOI8-R", "KOI8-U", "windows-1250", "windows-1252", "Shift_JIS", "GBK",
    "Big5", "EUC-KR", OLDEST,
];
const OLDEST: &str = "IBM437";

static NAMES: Mutex<Vec<(PathBuf, usize)>> = Mutex::new(Vec::new());

/// Remembers until the program exits how the names of an archive are read: a place in
/// [`NAME_ENCODINGS`].
pub fn set_names(file: &Path, encoding: usize) {
    let mut n = NAMES.lock().unwrap();
    n.retain(|(f, _)| f != file);
    n.push((file.into(), encoding));
    CACHE.lock().unwrap().retain(|c| c.0 != file);
}

pub fn names(file: &Path) -> usize {
    NAMES.lock().unwrap().iter().find(|(f, _)| f == file).map_or(0, |n| n.1)
}

/// Old archivers store names in the OEM code page without marking it.
fn zip_name(raw: &[u8], decoded: io::Result<String>, names: usize) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        // Marked names have been decoded in the same way.
        if names < 2 || raw.is_ascii() || decoded.as_ref().is_ok_and(|d| d == s) {
            return s.to_string();
        }
    }
    let chosen = NAME_ENCODINGS[names];
    if names > 0 && chosen != OLDEST {
        if let Some(e) = crate::view::encoding_by_name(chosen) {
            return e.decode_without_bom_handling(raw).0.into_owned();
        }
    }
    if chosen == OLDEST {
        return decoded.unwrap_or_else(|_| String::from_utf8_lossy(raw).into_owned());
    }
    let lang = crate::i18n::system_language();
    if matches!(lang.as_str(), "ru" | "uk" | "be" | "bg") {
        return encoding_rs::IBM866.decode(raw).0.into_owned();
    }
    decoded.unwrap_or_else(|_| String::from_utf8_lossy(raw).into_owned())
}

fn name_in<R: Read>(f: &zip::read::ZipFile<R>, names: usize) -> String {
    zip_name(f.name_raw(), f.name().map(|n| n.into_owned()).map_err(zip_err), names)
}

/// By this a changed archive is known: its date, its size, and when the file system has
/// noted a change.
type State = (Option<SystemTime>, u64, Option<i64>);

fn state(file: &Path) -> io::Result<State> {
    let meta = fs::metadata(file)?;
    Ok((meta.modified().ok(), meta.len(), fsutil::change_time(file)))
}

static CACHE: Mutex<Vec<(PathBuf, State, Arc<Index>)>> = Mutex::new(Vec::new());
/// Counts the archives that this program has written.
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Something new is in the place of a file. If that was an archive, its contents are
/// read again, even if it looks like the old one: FAT knows the time only to two seconds.
pub fn written(file: &Path) {
    if is_archive(file) {
        WRITTEN.fetch_add(1, Ordering::SeqCst);
    }
    CACHE.lock().unwrap().retain(|c| c.0 != file);
    // What was unpacked is still shown under its name.
    NESTED.lock().unwrap().iter_mut().filter(|n| n.outer == file).for_each(|n| n.stamp = None);
}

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
        true => format!("{}\n{}", shown(file), tr("It was wrong, try again")),
        false => shown(file),
    }
}

fn password(file: &Path) -> Option<String> {
    let p = PASSWORDS.lock().unwrap();
    p.iter().find(|(f, _)| f == file).map(|(_, p)| p.clone())
}

/// Table of contents, cached while the file stays unchanged.
pub fn index(file: &Path) -> io::Result<Arc<Index>> {
    let written = WRITTEN.load(Ordering::SeqCst);
    let state = state(file)?;
    if let Some(hit) = CACHE.lock().unwrap().iter().find(|c| c.0 == file && c.1 == state) {
        return Ok(hit.2.clone());
    }
    let index = Arc::new(read_index(file).map_err(|e| match needs_password(&e) {
        true => io::Error::other(NeedPassword(Some(file.into()))),
        false => in_archive(name_of(file), e),
    })?);
    let mut cache = CACHE.lock().unwrap();
    // It may have been replaced since then.
    if WRITTEN.load(Ordering::SeqCst) == written {
        cache.retain(|c| c.0 != file);
        if cache.len() >= 8 {
            cache.remove(0);
        }
        cache.push((file.to_path_buf(), state, index.clone()));
    }
    Ok(index)
}

fn read_index(file: &Path) -> io::Result<Index> {
    let mut items = Vec::new();
    let mut unsure = false;
    let names = names(file);
    match detect_deep(file)? {
        Format::Zip => {
            let mut zip = open_zip(file)?;
            for i in 0..zip.len() {
                let f = zip.by_index_raw(i).map_err(zip_err)?;
                let name = name_in(&f, names);
                unsure |= std::str::from_utf8(f.name_raw()).is_err();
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
                let raw = e.path_bytes();
                unsure |= std::str::from_utf8(&raw).is_err();
                items.push(Item {
                    path: norm(&tar_name(&raw, names)),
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
        format @ (Format::Rar | Format::Cab | Format::Iso) => items = list_parts(file, format)?,
    }
    items.retain(|i| !i.path.is_empty());
    Ok(Index { items, unsure })
}

fn tar_name(raw: &[u8], names: usize) -> String {
    let as_it_is = String::from_utf8_lossy(raw);
    match names {
        0 => as_it_is.into_owned(),
        _ => zip_name(raw, Ok(as_it_is.into_owned()), names),
    }
}

fn is_new_rar(file: &Path) -> io::Result<bool> {
    let mut head = [0; 8];
    File::open(file)?.read_exact(&mut head)?;
    Ok(head == rar::SIGNATURE)
}

/// How the library of the system calls the chosen encoding of the names.
fn old_names(file: &Path) -> Option<&'static str> {
    match NAME_ENCODINGS[names(file)] {
        "" => None,
        "IBM866" => Some("CP866"),
        OLDEST => Some("CP437"),
        "windows-1251" => Some("CP1251"),
        "windows-1250" => Some("CP1250"),
        "windows-1252" => Some("CP1252"),
        n => Some(n),
    }
}

/// The contents of RAR, CAB and ISO.
fn list_parts(file: &Path, format: Format) -> io::Result<Vec<Item>> {
    let items = |parts: Vec<Part>| parts.into_iter().map(|p| p.item).collect();
    match format {
        Format::Rar if is_new_rar(file)? => {
            Ok(rar::Rar::open(file, password(file))?.members.into_iter().map(|m| m.part.item).collect())
        }
        Format::Rar => libarchive::list(file, Old::Rar, old_names(file)),
        Format::Cab => libarchive::list(file, Old::Cab, old_names(file)),
        _ if udf::is_udf(file) => Ok(items(udf::Udf::open(file)?.parts)),
        _ => libarchive::list(file, Old::Iso, None),
    }
}

/// Reads the wanted files of RAR, CAB and ISO one after another until the function
/// says `false`.
fn each_part(
    file: &Path,
    format: Format,
    wanted: &dyn Fn(&Part) -> bool,
    give: &mut dyn FnMut(&Part, &mut dyn Read) -> io::Result<bool>,
) -> io::Result<()> {
    match format {
        Format::Rar if is_new_rar(file)? => rar::Rar::open(file, password(file))?.each(wanted, give),
        Format::Rar => libarchive::each(file, Old::Rar, old_names(file), wanted, give),
        Format::Cab => libarchive::each(file, Old::Cab, old_names(file), wanted, give),
        _ if udf::is_udf(file) => udf::Udf::open(file)?.each(wanted, give),
        _ => libarchive::each(file, Old::Iso, None, wanted, give),
    }
}

// ------------------------------------------------------------ Archives in archives

/// An archive inside of another one, unpacked for as long as the program runs.
struct Nested {
    outer: PathBuf,
    /// Of the outer one. `None` if that has been written since then.
    stamp: Option<State>,
    path: String,
    file: PathBuf,
}

static NESTED: Mutex<Vec<Nested>> = Mutex::new(Vec::new());

/// A name for the user: an unpacked archive is shown where it really is.
pub fn shown(file: &Path) -> String {
    let found = NESTED.lock().unwrap().iter().find(|n| n.file == file).map(|n| (n.outer.clone(), n.path.clone()));
    match found {
        Some((outer, path)) => {
            let sep = std::path::MAIN_SEPARATOR_STR;
            format!("{}{sep}{}", shown(&outer), path.replace('/', sep))
        }
        None => crate::fs::show(file),
    }
}

/// The first archive on the way to `inner`, and the rest of the way.
fn next_archive<'a>(file: &Path, inner: &'a str) -> io::Result<Option<(&'a str, &'a str)>> {
    let ends = inner.match_indices('/').map(|(i, _)| i).chain([inner.len()]);
    for end in ends.filter(|e| is_archive(Path::new(&inner[..*e]))) {
        let path = &inner[..end];
        // A folder may have such a name, too.
        if index(file)?.items.iter().any(|i| i.path == path && !i.is_dir) {
            return Ok(Some((path, inner[end..].trim_start_matches('/'))));
        }
    }
    Ok(None)
}

/// Whether a place in an archive is in another archive inside of it.
pub fn is_nested(file: &Path, inner: &str) -> bool {
    next_archive(file, inner).is_ok_and(|n| n.is_some())
}

/// Whether files can be added to and changed in a place of an archive.
pub fn is_changeable(file: &Path, inner: &str) -> bool {
    is_editable(file) && !is_nested(file, inner)
}

/// The size and the checksum that a file has in a zip archive.
pub fn sum(file: &Path, inner: &str) -> io::Result<Option<(u64, u32)>> {
    let mut zip = open_zip(file)?;
    let names = names(file);
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).map_err(zip_err)?;
        if norm(&name_in(&f, names)) == inner {
            return Ok(Some((f.size(), f.crc32())));
        }
    }
    Ok(None)
}

/// Goes through the archives on the way to `inner`. Gives the last one as a file,
/// where it is in the first one, and the place in it.
pub fn reach(file: &Path, inner: &str, cancel: &AtomicBool) -> io::Result<(PathBuf, String, String)> {
    let Some((path, rest)) = next_archive(file, inner)? else {
        return Ok((file.into(), String::new(), inner.into()));
    };
    let stamp = Some(state(file)?);
    let known = |n: &&Nested| n.outer == file && n.path == path && n.stamp == stamp && n.file.exists();
    let known = NESTED.lock().unwrap().iter().find(known).map(|n| n.file.clone());
    let unpacked = match known {
        Some(f) => f,
        None => {
            let f = unpack_one(file, path, cancel)?;
            let new = Nested { outer: file.into(), stamp, path: path.into(), file: f.clone() };
            let mut all = NESTED.lock().unwrap();
            all.retain(|n| n.outer != file || n.path != path);
            all.push(new);
            f
        }
    };
    let (last, before, rest) = reach(&unpacked, rest, cancel)?;
    let way = if before.is_empty() { path.to_string() } else { format!("{path}/{before}") };
    Ok((last, way, rest))
}

fn unpack_one(file: &Path, path: &str, cancel: &AtomicBool) -> io::Result<PathBuf> {
    let to = fsutil::temp_dir()?.join(safe_path(path).and_then(|p| Some(p.file_name()?.to_owned())).unwrap_or_default());
    let mut done = None;
    read_each(file, &|p| p == path, &mut |_, data| {
        done = Some(copy_until(data, &to, cancel));
        false
    })?;
    match done {
        Some(Ok(())) => Ok(to),
        Some(Err(e)) => {
            let _ = fs::remove_file(&to);
            Err(e)
        }
        None => Err(io::Error::other(NeedPassword(Some(file.into())))),
    }
}

fn copy_until(data: &mut dyn Read, to: &Path, cancel: &AtomicBool) -> io::Result<()> {
    let mut out = File::create(to)?;
    let mut buf = vec![0; 1 << 17];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match data.read(&mut buf)? {
            0 => return out.flush(),
            n => out.write_all(&buf[..n])?,
        }
    }
}

/// Number of files and their total size under any of the given paths, all of them in
/// the same folder.
pub fn stats(file: &Path, inner: &str, picks: &[String]) -> io::Result<(u64, u64)> {
    let (last, way, _) = reach(file, inner, &AtomicBool::new(false))?;
    Ok(index(&last)?.stats(&without(&way, picks)))
}

/// Paths in an archive that is itself at `way`.
fn without(way: &str, picks: &[String]) -> Vec<String> {
    let cut = |p: &String| p.strip_prefix(way).unwrap_or(p).trim_start_matches('/').to_string();
    if way.is_empty() { picks.to_vec() } else { picks.iter().map(cut).collect() }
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

/// Says that the upper half of the attributes of a 7z archive is the mode of Unix.
const UNIX_MODE: u32 = 0x8000;

fn mode_in(e: &sevenz_rust2::ArchiveEntry) -> Option<u32> {
    (e.has_windows_attributes && e.windows_attributes & UNIX_MODE != 0).then_some(e.windows_attributes >> 16)
}

/// Gives all that is wanted in a 7z archive, until the function says `false`. The files
/// of a block can only be unpacked one after another, but the other blocks are left out.
fn each_7z(
    file: &Path,
    wanted: &dyn Fn(&str) -> bool,
    each: &mut dyn FnMut(&sevenz_rust2::ArchiveEntry, &mut dyn Read) -> bool,
) -> Result<(), sevenz_rust2::Error> {
    let pass = password(file).map_or_else(sevenz_rust2::Password::empty, |p| p.as_str().into());
    let mut source = BufReader::new(File::open(file)?);
    let archive = sevenz_rust2::Archive::read(&mut source, &pass)?;
    let threads = threads::available() as u32;
    let fits = |e: &sevenz_rust2::ArchiveEntry| wanted(&norm(e.name()));
    for i in 0..archive.blocks.len() {
        let block = sevenz_rust2::BlockDecoder::new(threads, i, &archive, &pass, &mut source);
        let mut left = block.entries().iter().filter(|e| e.has_stream && fits(e)).count();
        let mut after = block.entries().iter().filter(|e| e.has_stream).count();
        let mut go_on = true;
        if left == 0 {
            continue;
        }
        block.for_each_entries(&mut |e, data| {
            after -= e.has_stream as usize;
            if e.has_stream && fits(e) {
                left -= 1;
                go_on = each(e, data);
            }
            // At its end the block is checked.
            Ok(go_on && (left > 0 || after == 0))
        })?;
        if !go_on {
            return Ok(());
        }
    }
    // Folders and empty files have no data.
    for e in archive.files.iter().filter(|e| !e.has_stream && fits(e)) {
        if !each(e, &mut io::empty()) {
            break;
        }
    }
    Ok(())
}

/// Reads the wanted files one after another until the function says `false`. Files
/// with an unknown password are left out.
pub fn read_each(
    file: &Path,
    wanted: &dyn Fn(&str) -> bool,
    each: &mut dyn FnMut(&str, &mut dyn Read) -> bool,
) -> io::Result<()> {
    let names = names(file);
    match detect_deep(file)? {
        Format::Zip => {
            let mut zip = open_zip(file)?;
            let pass = password(file);
            for i in 0..zip.len() {
                let (path, encrypted) = {
                    let f = zip.by_index_raw(i).map_err(zip_err)?;
                    let name = name_in(&f, names);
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
            each_7z(file, wanted, &mut |e, data| e.is_directory() || each(&norm(e.name()), data)).map_err(sz_err)?;
        }
        Format::Tar(codec) => {
            let mut tar = tar::Archive::new(decoder(codec, File::open(file)?)?);
            for e in tar.entries()? {
                let mut e = e?;
                let path = norm(&tar_name(&e.path_bytes(), names));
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
        format @ (Format::Rar | Format::Cab | Format::Iso) => {
            let fits = |p: &Part| !p.item.is_dir && p.link.is_none() && wanted(&p.item.path);
            each_part(file, format, &fits, &mut |p, data| Ok(each(&p.item.path, data)))
                .map_err(|e| in_archive(name_of(file), e))?;
        }
    }
    Ok(())
}

/// Marks errors that a password can fix. It tells which archive wants one if that is
/// known.
#[derive(Debug, Default)]
pub struct NeedPassword(pub Option<PathBuf>);
impl std::fmt::Display for NeedPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&tr("The archive is encrypted: a password is required"))
    }
}
impl std::error::Error for NeedPassword {}

pub fn needs_password(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<NeedPassword>())
}

/// The archive that needs a password; it may be inside of another one.
pub fn locked(e: &io::Error) -> Option<&Path> {
    e.get_ref()?.downcast_ref::<NeedPassword>()?.0.as_deref()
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

/// The archive can be read, but not one of its files.
#[derive(Debug)]
struct Damaged {
    name: String,
    details: String,
    /// It would have replaced a file, which is still there.
    kept: bool,
}

impl std::fmt::Display for Damaged {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let text = match is_sum(&self.details) {
            true => "The data of “{}” in the archive is damaged: the checksum does not match",
            false => "The data of “{}” in the archive is damaged or not complete",
        };
        f.write_str(&tr(text).replace("{}", &self.name))?;
        if self.kept {
            write!(f, ". {}", tr("The old file has not been changed"))?;
        }
        Ok(())
    }
}
impl std::error::Error for Damaged {}

/// What the library has said about a broken archive.
pub fn details(e: &io::Error) -> Option<&str> {
    let e = e.get_ref()?;
    let broken = e.downcast_ref::<Unreadable>().map(|u| &*u.details).or_else(|| Some(&*e.downcast_ref::<Damaged>()?.details));
    broken.or_else(|| crate::ops::not_in_trash(e))
}

/// [`in_archive`] for the data of one file.
fn in_file(format: &'static str, name: &str, e: io::Error) -> io::Error {
    // An archive without its end. Only the list of a ZIP comes last.
    let cut = e.kind() == io::ErrorKind::UnexpectedEof && format != "ZIP";
    // There is nothing but this file.
    let single = matches!(format, "GZ" | "BZ2" | "XZ" | "ZST") && !is_sum(&e.to_string());
    let e = in_archive(format, e);
    if cut || single {
        return e;
    }
    match e.get_ref().and_then(|r| r.downcast_ref::<Unreadable>()) {
        Some(u) => io::Error::new(io::ErrorKind::InvalidData, Damaged { name: name.into(), details: u.details.clone(), kept: false }),
        None => e,
    }
}

/// Whether a library has found a wrong checksum.
fn is_sum(said: &str) -> bool {
    let said = said.to_lowercase();
    said.contains("checksum") || said.contains("crc")
}

fn is_damaged(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<Damaged>())
}

pub(crate) fn unreadable(format: &'static str, details: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Unreadable { format, details: details.to_string() })
}

/// For errors while something is read from an archive. Those of the system have a
/// code, and what the libraries do not like has none.
fn in_archive(format: &'static str, e: io::Error) -> io::Error {
    use io::ErrorKind as K;
    let own = e.get_ref().is_some_and(|r| r.is::<NeedPassword>() || r.is::<Unreadable>() || r.is::<Damaged>() || r.is::<Cancelled>());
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
        Ok(Format::Rar) => "RAR",
        Ok(Format::Cab) => "CAB",
        Ok(Format::Iso) => "ISO",
        _ => "ZIP",
    }
}

/// A file inside of an archive, with the format and its name.
struct Packed<'a, R>(R, &'static str, &'a str);

impl<R: Read> Read for Packed<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|e| in_file(self.1, self.2, e))
    }
}

fn zip_err(e: zip::result::ZipError) -> io::Error {
    use zip::result::ZipError as Z;
    match e {
        Z::Io(e) => in_archive("ZIP", e),
        Z::InvalidPassword | Z::UnsupportedArchive(Z::PASSWORD_REQUIRED) => {
            io::Error::other(NeedPassword(None))
        }
        e => unreadable("ZIP", e),
    }
}

fn sz_err(e: sevenz_rust2::Error) -> io::Error {
    use sevenz_rust2::Error as S;
    match e {
        S::PasswordRequired | S::MaybeBadPassword(_) => io::Error::other(NeedPassword(None)),
        S::Io(e, _) => in_archive("7z", e),
        e => unreadable("7z", e),
    }
}

pub(crate) fn unix_time(secs: u64) -> SystemTime {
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
    moving: bool,
) -> Result<(), Cancelled> {
    // Where an archive inside of another one is, has to be found first.
    let (place, base, picks) = loop {
        match reach(file, base, &AtomicBool::new(false)) {
            Ok((last, way, rest)) => break (last, rest, without(&way, picks)),
            Err(e) if needs_password(&e) => {
                let which = locked(&e).unwrap_or(file).to_path_buf();
                let pass = ctx.ask_password(&which)?;
                set_password(&which, &pass);
            }
            Err(e) => {
                ctx.fail(file, &e);
                return Ok(());
            }
        }
    };
    let (file, base, picks) = (&*place, &*base, &picks[..]);
    loop {
        let errors = ctx.errors();
        let mut done_files = Vec::new();
        let done = extract_once(ctx, file, base, picks, dest, &mut done_files);
        if done.is_ok() && ctx.errors() == errors {
            ops::drop_displaced(ctx)?;
            return if moving { leave(ctx, file, picks, &done_files) } else { Ok(()) };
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
                let e = if ctx.is_written() { e } else { in_archive(name_of(file), e) };
                ctx.fail_either(file, &e);
                return Ok(());
            }
        }
    }
}

/// The end of moving out of an archive: only what is safely on the disk leaves it.
fn leave(ctx: &mut Ctx, file: &Path, picks: &[String], done: &[(String, PathBuf)]) -> Result<(), Cancelled> {
    let sums = match checksums(file) {
        Ok(s) => s,
        Err(e) => {
            ctx.fail(file, &e);
            return Ok(());
        }
    };
    let mut safe = HashSet::new();
    for (path, target) in done {
        ctx.check()?;
        match (sums.get(path), sum_of(target)) {
            (Some(right), Ok(sum)) if *right == sum => _ = safe.insert(path.as_str()),
            (_, Err(e)) => ctx.fail(target, &e),
            _ => ctx.fail(target, &io::Error::other(tr("The copy differs from the file in the archive, so that one stays"))),
        }
    }
    let index = match index(file) {
        Ok(i) => i,
        Err(e) => {
            ctx.fail(file, &e);
            return Ok(());
        }
    };
    let stays = |i: &&Item| !i.is_dir && is_picked(&i.path, picks) && !safe.contains(i.path.as_str());
    let staying: Vec<&str> = index.items.iter().filter(stays).map(|i| i.path.as_str()).collect();
    // A folder goes when nothing in it stays.
    let empty = |i: &&Item| i.is_dir && is_picked(&i.path, picks) && !staying.iter().any(|s| is_picked(s, std::slice::from_ref(&i.path)));
    let mut remove: Vec<String> = safe.iter().map(|s| s.to_string()).collect();
    remove.extend(index.items.iter().filter(empty).map(|i| i.path.clone()));
    if !staying.is_empty() {
        ctx.note(tr("What was not extracted stays in the archive"));
    }
    if remove.is_empty() { Ok(()) } else { delete(ctx, file, &remove) }
}

/// The size and the checksum of every file of a zip archive.
fn checksums(file: &Path) -> io::Result<HashMap<String, (u64, u32)>> {
    let mut zip = open_zip(file)?;
    let (names, pass) = (names(file), password(file));
    let mut out = HashMap::new();
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).map_err(zip_err)?;
        let (path, mut sum) = (norm(&name_in(&f, names)), (f.size(), f.crc32()));
        let secret = f.encrypted();
        drop(f);
        // Files with strong encryption have no checksum in the list.
        if secret && sum.1 == 0 {
            let pass = pass.as_deref().unwrap_or_default().as_bytes();
            sum = sum_data(&mut zip.by_index_decrypt(i, pass).map_err(zip_err)?)?;
        }
        out.insert(path, sum);
    }
    Ok(out)
}

fn sum_data(data: &mut dyn Read) -> io::Result<(u64, u32)> {
    let mut hash = crc32fast::Hasher::new();
    let mut buf = vec![0; 1 << 17];
    let mut size = 0;
    loop {
        match data.read(&mut buf)? {
            0 => return Ok((size, hash.finalize())),
            n => {
                hash.update(&buf[..n]);
                size += n as u64;
            }
        }
    }
}

fn sum_of(file: &Path) -> io::Result<(u64, u32)> {
    sum_data(&mut File::open(file)?)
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
    done: &mut Vec<(String, PathBuf)>,
) -> Result<(), Fail> {
    let (files, bytes) = index(file)?.stats(picks);
    ctx.set_totals(files, bytes);
    make_folder(ctx, dest)?;
    let base = if base.is_empty() { String::new() } else { format!("{base}/") };
    let mut inside = Inside::new(dest)?;
    let names = names(file);
    // Different names in the archive may be the same on the disk.
    let mut taken: HashMap<String, String> = HashMap::new();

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
        let Some(mut to) = dir.zip(p.file_name()).map(|(d, n)| d.join(n)) else { return Ok(None) };
        let key = |p: &Path| if cfg!(any(windows, target_os = "macos")) { crate::fs::show(p).to_lowercase() } else { crate::fs::show(p) };
        if taken.get(&key(&to)).is_some_and(|before| before != path) {
            to = ops::free_name(&to);
            ctx.note(format!("{}: {path} → {}", tr("Another file of the archive has the same name here"), crate::fs::show(&to)));
        }
        taken.insert(key(&to), path.into());
        Ok(Some(to))
    };
    // The archive is read in many ways, but what happens to a file is always the same.
    let mut write = |ctx: &mut Ctx, path: &str, target: &Path, size, time, mode, data: &mut dyn Read| -> Result<(), Fail> {
        if let Some(to) = write_item(ctx, path, target, size, time, mode, data)? {
            done.push((path.into(), to));
        }
        Ok(())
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
                        name_in(&f, names);
                    (n.clone(), n.ends_with(['/', '\\']), f.encrypted())
                };
                let path = norm(&name);
                let size = (!is_dir).then(|| zip.by_index_raw(i).map_or(0, |f| f.size()));
                let Some(target) = place(ctx, &path, size)? else { continue };
                if is_dir {
                    make_folder(ctx, &target)?;
                    continue;
                }
                let f = if encrypted {
                    let pass = pass.as_ref().ok_or_else(|| io::Error::other(NeedPassword(None)))?;
                    zip.by_index_decrypt(i, pass.as_bytes()).map_err(zip_err)?
                } else {
                    zip.by_index(i).map_err(zip_err)?
                };
                let size = f.size();
                let time = f.last_modified().and_then(zip_time);
                let mode = f.unix_mode();
                match write(ctx, &path, &target, size, time, mode, &mut Packed(f, "ZIP", &path)) {
                    // The others are on their own.
                    Err(Fail::Io(e)) if is_damaged(&e) => {
                        ctx.fail_either(file, &e);
                        ctx.restart_file();
                        ctx.skip_file(size);
                    }
                    r => r?,
                }
            }
        }
        Format::SevenZ => {
            let mut stop = None;
            let res = each_7z(file, &|path| is_picked(path, picks), &mut |e, data| {
                let path = norm(e.name());
                let step = (|| -> Result<(), Fail> {
                    ctx.check()?;
                    let size = (!e.is_directory()).then(|| e.size());
                    let Some(target) = place(ctx, &path, size)? else { return Ok(()) };
                    if e.is_directory() {
                        make_folder(ctx, &target)?;
                        return Ok(());
                    }
                    let time = e.has_last_modified_date.then(|| e.last_modified_date().into());
                    write(ctx, &path, &target, e.size(), time, mode_in(e), &mut Packed(data, "7z", &path))
                })();
                stop = step.err();
                stop.is_none()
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
                let path = norm(&tar_name(&e.path_bytes(), names));
                let h = e.header().clone();
                let ty = h.entry_type();
                let size = (!ty.is_dir()).then(|| h.size().unwrap_or(0));
                let Some(target) = place(ctx, &path, size)? else { continue };
                if ty.is_dir() {
                    make_folder(ctx, &target)?;
                } else if ty.is_file() {
                    let time = h.mtime().ok().map(unix_time);
                    write(ctx, &path, &target, h.size().map_err(broken)?, time, h.mode().ok(), &mut Packed(e, "TAR", &path))?;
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
                write(ctx, &name, &target, 0, time, None, &mut Packed(r, kind, &name))?;
            }
        }
        format @ (Format::Rar | Format::Cab | Format::Iso) => {
            let mut stop = None;
            let mut links = Vec::new();
            let fits = |p: &Part| !p.item.path.is_empty() && is_picked(&p.item.path, picks);
            let kind = name_of(file);
            let res = each_part(file, format, &fits, &mut |p, data| {
                let item = &p.item;
                let step = || -> Result<(), Fail> {
                    ctx.check()?;
                    let Some(target) = place(ctx, &item.path, (!item.is_dir).then_some(item.size))? else { return Ok(()) };
                    if item.is_dir {
                        make_folder(ctx, &target)?;
                    } else if let Some(to) = &p.link {
                        links.push((target, PathBuf::from(to)));
                    } else {
                        write(ctx, &item.path, &target, item.size, item.modified, p.mode, &mut Packed(data, kind, &item.path))?;
                    }
                    Ok(())
                };
                match step() {
                    Ok(()) => Ok(true),
                    Err(f) => {
                        stop = Some(f);
                        Err(io::Error::other("stopped"))
                    }
                }
            });
            if let Some(f) = stop {
                return Err(f);
            }
            res.map_err(|e| in_archive(kind, e))?;
            for (at, to) in links {
                make_link(ctx, &at, &to)?;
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
        std::os::unix::fs::symlink(to, &new).and_then(|()| {
            let size = fs::symlink_metadata(&new)?.len();
            ctx.settle(&source, &new, &at, seen, size).map(|_| ()).map_err(io::Error::other)
        })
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

fn make_folder(ctx: &mut Ctx, dir: &Path) -> Result<(), Fail> {
    ctx.writes(dir);
    Ok(fs::create_dir_all(dir).map_err(|e| ctx.not_written(e))?)
}

/// Tells where the file is now, `None` if it was left out or added to another one.
fn write_item(
    ctx: &mut Ctx,
    from: &str,
    target: &Path,
    size: u64,
    time: Option<SystemTime>,
    mode: Option<u32>,
    data: &mut dyn Read,
) -> Result<Option<PathBuf>, Fail> {
    if let Some(dir) = target.parent() {
        make_folder(ctx, dir)?;
    }
    ctx.start_file(Path::new(from), target, size);
    let source = FileInfo::packed(from, Thing::File, size, time);
    let (target, seen, append) = match ctx.resolve_exists(&source, target.to_path_buf())? {
        ExistsChoice::Write(p, seen) => (p, seen, false),
        ExistsChoice::Append(p) => (p, None, true),
        ExistsChoice::Skip => {
            ctx.skip_file(size);
            return Ok(None);
        }
    };
    let (_taken, _) = busy::take(ctx, &target)?;
    ctx.writes(&target);
    if append {
        let mut dirty = None;
        let done = ops::append(ctx, data, 0, &target, &mut dirty);
        ctx.tell_dirty(&target, dirty);
        done?;
        ctx.finish_file();
        return Ok(None);
    }
    // An old file stays until the new one is complete.
    let create = |path: &Path| File::options().write(true).create_new(true).open(path);
    // On another computer a part of a file looks like the whole one if the connection ends.
    let direct = seen.is_none() && !fs::is_computer(&target);
    let (mut out, new) = match direct.then(|| create(&target)) {
        Some(Ok(f)) => (f, target.clone()),
        Some(Err(e)) if e.kind() != io::ErrorKind::AlreadyExists => return Err(ctx.not_written(e).into()),
        _ => {
            let new = fsutil::aside(&target);
            (create(&new).map_err(|e| ctx.not_written(e))?, new)
        }
    };
    let mode = plain(mode);
    let res = (|| -> Result<u64, Fail> {
        let n = ctx.pump(data, &mut out)?;
        if !fs::is_computer(&new) {
            out.flush().map_err(|e| ctx.not_written(e))?;
            if let Some(t) = time {
                let _ = out.set_modified(t);
            }
        }
        ctx.close(out, mode, time)?;
        Ok(n)
    })();
    let written = match res {
        Ok(n) => n,
        Err(e) => {
            // Half of a file is worse than none.
            ctx.discard(&new);
            return Err(match e {
                Fail::Io(mut e) => {
                    if let Some(d) = e.get_mut().and_then(|r| r.downcast_mut::<Damaged>()) {
                        d.kept = seen.is_some();
                    }
                    Fail::Io(e)
                }
                e => e,
            });
        }
    };
    if mode.is_none() && seen.is_some() {
        fsutil::keep_mode(&target, &new);
    }
    set_mode(&new, mode);
    if new != target && ctx.settle(&source, &new, &target, seen, written)?.is_none() {
        ctx.skip_file(0);
        return Ok(None);
    }
    ctx.finish_file();
    Ok(Some(target))
}

/// Never restore setuid bits from an archive. Some programs write no rights at all.
fn plain(mode: Option<u32>) -> Option<u32> {
    mode.map(|m| m & 0o777).filter(|m| *m != 0)
}

/// Another computer has got it with the end of the file.
fn set_mode(target: &Path, mode: Option<u32>) {
    #[cfg(unix)]
    if let Some(mode) = mode.filter(|_| !fs::is_remote(target)) {
        let _ = fs::set_permissions(target, std::os::unix::fs::PermissionsExt::from_mode(mode));
    }
    let _ = (target, mode);
}

/// Which folders come into an archive with the files.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Folders {
    /// As they are where the files have been chosen.
    #[default]
    Kept,
    /// All files are at the top.
    None,
    /// From the drive on.
    All,
}

#[derive(Clone, Debug)]
pub struct PackOptions {
    /// 0 (store) to 9 (best).
    pub level: u32,
    pub password: Option<String>,
    pub folders: Folders,
}

impl Default for PackOptions {
    fn default() -> Self {
        PackOptions { level: 6, password: None, folders: Folders::Kept }
    }
}

/// The names in the archive for what the user has chosen.
pub fn names_inside(sources: &[PathBuf], folders: Folders) -> Vec<String> {
    let name = |p: &PathBuf| p.file_name().map(fs::show_name).unwrap_or_default();
    let whole = |p: &PathBuf| {
        let text = fs::show(p);
        let text = text.split_once("://").map_or(&*text, |(_, rest)| rest);
        norm(&text.replace(':', ""))
    };
    let parent = |p: &PathBuf| fs::parent(p).map(Path::to_path_buf);
    match folders {
        Folders::None => sources.iter().map(name).collect(),
        Folders::All => sources.iter().map(whole).collect(),
        Folders::Kept => {
            let first = sources.first().and_then(parent);
            if sources.iter().all(|s| parent(s) == first) {
                return sources.iter().map(name).collect();
            }
            // Found files are from many folders, so they keep the way from the common one.
            let common = first.iter().flat_map(|f| f.ancestors()).find(|a| sources.iter().all(|s| s.starts_with(a)));
            match common.filter(|c| !c.as_os_str().is_empty()) {
                Some(c) => sources.iter().map(|s| norm(&fs::show_name(s.strip_prefix(c).unwrap_or(s).as_os_str()))).collect(),
                None => sources.iter().map(whole).collect(),
            }
        }
    }
}

/// Another name for the second file with the same one: "a (2).txt".
fn numbered(name: &str, taken: &mut HashSet<String>) -> String {
    let (dir, last) = name.rsplit_once('/').map_or(("", name), |(d, l)| (d, l));
    let (stem, ext) = last.rfind('.').filter(|i| *i > 0).map_or((last, ""), |i| last.split_at(i));
    let slash = if dir.is_empty() { "" } else { "/" };
    let mut now = name.to_string();
    for n in 2.. {
        if taken.insert(now.to_lowercase()) {
            break;
        }
        now = format!("{dir}{slash}{stem} ({n}){ext}");
    }
    now
}

/// One archive for each of the things: what they will be called.
pub fn names_of_each(sources: &[PathBuf], format: usize) -> Vec<String> {
    let mut taken = HashSet::new();
    let stem = |p: &PathBuf| {
        let name = p.file_name().map(fs::show_name).unwrap_or_default();
        let dot = name.rfind('.').filter(|i| *i > 0 && !fs::is_dir(p));
        dot.map_or(name.clone(), |i| name[..i].to_string())
    };
    sources.iter().map(|s| numbered(&format!("{}.{}", stem(s), PACK_FORMATS[format]), &mut taken)).collect()
}

/// What an archive will have in it: the first names, how many more there are and
/// which of them had to be changed. It looks at the disk only for a moment.
pub fn preview(sources: &[PathBuf], folders: Folders, most: usize) -> (Vec<String>, usize, usize) {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(150);
    let mut names = names_inside(sources, folders);
    let far = sources.first().is_some_and(|s| fs::is_remote(s));
    let mut changed = 0;
    if folders == Folders::None && !far {
        let mut open = sources.to_vec();
        let mut taken = HashSet::new();
        names.clear();
        while let Some(p) = open.pop().filter(|_| std::time::Instant::now() < until) {
            if !fs::is_dir(&p) || fsutil::is_link(&p) {
                let name = p.file_name().map(fs::show_name).unwrap_or_default();
                let new = numbered(&name, &mut taken);
                changed += (new != name) as usize;
                names.push(new);
            } else if let Ok(list) = fs::read_dir(&p) {
                open.extend(list.flatten().map(|i| i.path()));
            }
        }
        names.sort();
    } else {
        for (n, s) in names.iter_mut().zip(sources) {
            if !far && fs::is_dir(s) {
                n.push('/');
            }
        }
    }
    let more = names.len().saturating_sub(most);
    names.truncate(most);
    (names, more, changed)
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
fn collect(ctx: &mut Ctx, sources: &[PathBuf], prefix: &str, folders: Folders) -> Result<Vec<Source>, Cancelled> {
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
    for (s, name) in sources.iter().zip(names_inside(sources, folders)) {
        let name = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let way = Way { place: real(s), up: None };
        w.walk(s, name, (!fsutil::is_link(s)).then_some(&way))?;
    }
    let (ctx, mut out) = (w.ctx, w.out);
    if folders == Folders::None {
        let mut taken = HashSet::new();
        out.retain(|s| !s.meta.is_dir());
        for s in &mut out {
            let last = s.path.file_name().map(fs::show_name).unwrap_or_default();
            let name = if prefix.is_empty() { last } else { format!("{prefix}/{last}") };
            s.name = numbered(&name, &mut taken);
            if s.name != name {
                ctx.note(format!("{}: {} → {}", tr("The name is taken"), fs::show(&s.path), s.name));
            }
        }
    }
    Ok(out)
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
    /// Reading is not the work then, see [`Ctx::watched`].
    pace: Option<&'a Pace>,
}

impl Read for Tracked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ctx.check().map_err(|_| io::Error::other(Cancelled))?;
        let n = self.file.read(buf)?;
        match self.pace {
            Some(p) => _ = p.read.fetch_add(n as u64, Ordering::Relaxed),
            None => self.ctx.add_bytes(n as u64),
        }
        Ok(n)
    }
}

/// How LZMA packs so many bytes.
#[derive(Debug)]
struct Lzma {
    preset: u32,
    /// How long a repetition has to be to take it at once.
    nice: Option<u32>,
    /// How far back a repetition is looked for. A thread needs about twelve times as
    /// much memory.
    dict: u32,
    /// Every thread gets a part of this size.
    part: u64,
    threads: u32,
}

impl Lzma {
    fn new(level: u32, size: u64, threads: usize) -> Lzma {
        const MB: u64 = 1 << 20;
        let (preset, nice, most) = match level {
            0..=3 => (level, None, 4 * MB),
            4..=6 => (4, Some(32), 8 * MB),
            // The smallest archive, so all in one piece.
            _ => (level, Some(128), 64 * MB),
        };
        let threads = if level > 6 { 1 } else { threads.max(1) as u64 };
        let part = size.div_ceil(threads).div_ceil(MB).clamp(4, 16) * MB;
        let threads = threads.min(size.div_ceil(part)).max(1);
        // The 7z writer notes other sizes as smaller than they are, and nobody could
        // unpack that: 64 KB, 96 KB, 128 KB, 192 KB ...
        let mut sizes = (16..27).flat_map(|n| [1u64 << n, 3 << (n - 1)]);
        let dict = match threads {
            1 => sizes.find(|d| *d >= size),
            _ => sizes.take_while(|d| *d <= part).last(),
        };
        Lzma { preset, nice, dict: dict.unwrap_or(most).min(most) as u32, part, threads: threads as u32 }
    }

    fn for_7z(&self, pace: &Pace) -> sevenz_rust2::encoder_options::Lzma2Options {
        use sevenz_rust2::encoder_options::Lzma2Options;
        let mut o = match self.threads {
            1 => Lzma2Options::from_level(self.preset),
            n => Lzma2Options::from_level_mt(self.preset, n, self.part),
        };
        o.set_dictionary_size(self.dict);
        if let Some(n) = self.nice {
            o.set_nice_len(n);
        }
        o.set_progress(pace.done.clone());
        o.set_cancellation(pace.stop.clone());
        o
    }

    fn for_xz(&self) -> lzma_rust2::XzOptions {
        let mut o = lzma_rust2::XzOptions::with_preset(self.preset);
        o.lzma_options.dict_size = self.dict;
        if let Some(n) = self.nice {
            o.lzma_options.nice_len = n;
        }
        if self.threads > 1 {
            o.set_block_size(std::num::NonZeroU64::new(self.part));
        }
        o
    }
}

fn is_cancel(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<Cancelled>())
}

/// Creates `target` or adds to it when it is an existing zip archive.
/// `prefix` is the directory inside the archive. `careful`: the files will be deleted
/// then, so the archive is read once more.
pub fn pack(
    ctx: &mut Ctx,
    sources: &[PathBuf],
    target: &Path,
    prefix: &str,
    opt: &PackOptions,
    careful: bool,
) -> Result<(), Cancelled> {
    let format = match detect_deep(target).ok().or_else(|| detect(target)) {
        Some(Format::Rar | Format::Cab | Format::Iso) => {
            let e = io::Error::new(io::ErrorKind::Unsupported, tr("Archives of this kind can only be read"));
            ctx.fail(target, &e);
            return Ok(());
        }
        Some(f) => f,
        None => {
            ctx.fail(target, &unsupported());
            return Ok(());
        }
    };
    let mut target = target.to_path_buf();
    let guarded = |p: &Path| fsutil::Stamp::exact(p).map(|s| s.guard(p));
    let mut seen = guarded(&target);
    let mut add = seen.is_some();
    // Only a zip archive can take more files, for others the user decides.
    if add && format != Format::Zip {
        let size = sources.first().and_then(|s| fs::metadata(s).ok()).map_or(0, |m| m.len());
        let name = target.file_name().map(fs::show_name).unwrap_or_default();
        let new = FileInfo::packed(&name, Thing::File, if sources.len() == 1 { size } else { 0 }, None);
        match ctx.resolve_whole(&new, target)? {
            ExistsChoice::Write(to, old) => (target, seen, add) = (to, old, false),
            _ => {
                ctx.partial();
                return Ok(());
            }
        }
    }
    let (_taken, waited) = busy::take(ctx, &target)?;
    // Another operation may have made it or added to it.
    if waited && format == Format::Zip {
        seen = guarded(&target);
        add = seen.is_some();
    }
    let mut items = collect(ctx, sources, prefix, opt.folders)?;
    items.retain(|i| i.path != target);
    // Everything goes to a temporary file, so a failure leaves the old archive
    // intact.
    let tmp = fsutil::aside(&target);
    let res = match format {
        Format::Zip => {
            let old = add.then_some(&*target);
            write_zip(ctx, old, &tmp, &items, &Change::default(), opt, careful || add)
        }
        Format::SevenZ => write_7z(ctx, &tmp, &items, opt),
        Format::Tar(codec) => write_tar(ctx, &tmp, &items, codec, opt),
        Format::Single(codec) => write_single(ctx, &tmp, &items, codec, opt),
        Format::Rar | Format::Cab | Format::Iso => Err(unsupported()),
    };
    replace(ctx, res, &tmp, &target, seen)
}

/// Every thing gets an archive of its own.
pub fn pack_each(
    ctx: &mut Ctx,
    pairs: &[(PathBuf, PathBuf)],
    opt: &PackOptions,
    careful: bool,
) -> Result<Vec<PathBuf>, Cancelled> {
    let mut done = Vec::new();
    for (source, target) in pairs {
        let errors = ctx.errors();
        let mut target = target.clone();
        // It is not one archive that grows, so an old one is not simply added to.
        if fs::symlink_metadata(&target).is_ok() {
            let size = fs::metadata(source).map_or(0, |m| if m.is_dir() { 0 } else { m.len() });
            let name = target.file_name().map(fs::show_name).unwrap_or_default();
            let new = FileInfo::packed(&name, Thing::File, size, None);
            let adds = is_editable(&target);
            let choice = if adds { ctx.resolve_exists(&new, target)? } else { ctx.resolve_whole(&new, target)? };
            match choice {
                ExistsChoice::Append(to) => target = to,
                ExistsChoice::Write(to, None) => target = to,
                ExistsChoice::Write(to, Some(seen)) => {
                    let (_taken, _) = busy::take(ctx, &to)?;
                    let one = std::slice::from_ref(source);
                    let items = collect(ctx, one, "", opt.folders)?;
                    let tmp = fsutil::aside(&to);
                    let res = match detect(&to) {
                        Some(Format::Zip) => write_zip(ctx, None, &tmp, &items, &Change::default(), opt, careful),
                        Some(Format::SevenZ) => write_7z(ctx, &tmp, &items, opt),
                        Some(Format::Tar(codec)) => write_tar(ctx, &tmp, &items, codec, opt),
                        _ => Err(unsupported()),
                    };
                    replace(ctx, res, &tmp, &to, Some(seen))?;
                    if ctx.errors() == errors {
                        done.push(source.clone());
                    }
                    continue;
                }
                ExistsChoice::Skip => {
                    ctx.partial();
                    continue;
                }
            }
        }
        pack(ctx, std::slice::from_ref(source), &target, "", opt, careful)?;
        if ctx.errors() == errors {
            done.push(source.clone());
        }
    }
    Ok(done)
}

/// What happens to the files that are in a zip archive already.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub remove: Vec<String>,
    /// Old and new paths of files and folders.
    pub rename: Vec<(String, String)>,
    /// New empty folders.
    pub folders: Vec<String>,
}

impl Change {
    fn new_path(&self, path: &str) -> Option<String> {
        self.rename.iter().find_map(|(from, to)| {
            let rest = path.strip_prefix(from.as_str())?;
            (rest.is_empty() || rest.starts_with('/')).then(|| format!("{to}{rest}"))
        })
    }

    /// Two things in one folder must not have the same name.
    fn check(&self, index: &Index) -> io::Result<()> {
        let stays = |p: &str| !is_picked(p, &self.remove) || self.remove.is_empty();
        // Folders may exist only as a part of paths.
        let mut there: HashSet<String> = HashSet::new();
        for i in index.items.iter().filter(|i| stays(&i.path) && self.new_path(&i.path).is_none()) {
            there.extend(i.path.match_indices('/').map(|(n, _)| i.path[..n].to_lowercase()));
            there.insert(i.path.to_lowercase());
        }
        let new = self.rename.iter().map(|r| &r.1).chain(&self.folders);
        for path in new {
            let last = path.rsplit('/').next().unwrap_or(path);
            if safe_path(path).is_none() || last.is_empty() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, tr("This name cannot be used")));
            }
            if !there.insert(path.to_lowercase()) {
                let text = format!("{}: {path}", tr("The archive already has a file or a folder with this name"));
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, text));
            }
        }
        Ok(())
    }
}

/// Deletes paths from a zip archive.
pub fn delete(ctx: &mut Ctx, file: &Path, picks: &[String]) -> Result<(), Cancelled> {
    change(ctx, file, &Change { remove: picks.to_vec(), ..Default::default() })
}

/// Changes what is in a zip archive.
pub fn change(ctx: &mut Ctx, file: &Path, change: &Change) -> Result<(), Cancelled> {
    if !is_editable(file) {
        let e = io::Error::new(io::ErrorKind::Unsupported, tr("Only zip archives can be modified"));
        ctx.fail(file, &e);
        return Ok(());
    }
    let (_taken, _) = busy::take(ctx, file)?;
    let seen = fsutil::Stamp::exact(file).map(|s| s.guard(file));
    let tmp = fsutil::aside(file);
    let res = index(file)
        .and_then(|i| change.check(&i))
        .and_then(|()| write_zip(ctx, Some(file), &tmp, &[], change, &PackOptions::default(), true));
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
        if !fsutil::still(to, seen.as_ref()) {
            return Err(io::Error::other(tr("Another program has changed the file in the meantime")));
        }
        if seen.is_some() {
            return fsutil::replace(tmp, to);
        }
        fs::rename(tmp, to)?;
        written(to);
        Ok(())
    });
    if let Err(e) = res {
        ctx.discard(tmp);
        if is_cancel(&e) {
            return Err(Cancelled);
        }
        ctx.fail(to, &e);
    }
    Ok(())
}

/// The new archive. Tests can make a disk that gets full.
fn create(path: &Path) -> io::Result<BufWriter<File>> {
    let file = File::create(path)?;
    #[cfg(test)]
    if path.to_string_lossy().contains("full-disk") {
        file.set_len(0)?;
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(BufWriter::new(file))
}

/// After an error nothing is written any more: the library tries to end the archive even
/// then, and would tell on the console that this does not work. It gets to know the places
/// where everything would be, otherwise it stops the whole operation.
struct Ended<W> {
    out: W,
    failed: bool,
    at: u64,
    size: u64,
}

impl<W> Ended<W> {
    fn new(out: W) -> Self {
        Ended { out, failed: false, at: 0, size: 0 }
    }

    fn run<T>(&mut self, f: impl FnOnce(&mut W) -> io::Result<T>) -> io::Result<Option<T>> {
        if self.failed {
            return Ok(None);
        }
        let res = f(&mut self.out);
        self.failed = res.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::Interrupted);
        res.map(Some)
    }
}

impl<W: Write> Write for Ended<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.run(|w| w.write(buf))?.unwrap_or(buf.len());
        self.at += n as u64;
        self.size = self.size.max(self.at);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.run(|w| w.flush()).map(|_| ())
    }
}

impl<W: Seek> Seek for Ended<W> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let would_be = match to {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(n) => self.at.saturating_add_signed(n),
            SeekFrom::End(n) => self.size.saturating_add_signed(n),
        };
        self.at = self.run(|w| w.seek(to))?.unwrap_or(would_be);
        Ok(self.at)
    }
}

/// `check`: the new archive is read once more before it takes the place of the old
/// one or of the files.
fn write_zip(
    ctx: &mut Ctx,
    old: Option<&Path>,
    out: &Path,
    items: &[Source],
    change: &Change,
    opt: &PackOptions,
    check: bool,
) -> io::Result<()> {
    let mut w = zip::ZipWriter::new(Ended::new(create(out)?));
    let mut opt = opt.clone();
    opt.password = opt.password.filter(|p| !p.is_empty());
    // The files that have to be in the new archive.
    let mut kept: Vec<(u64, u32)> = Vec::new();
    let mut secret = HashSet::new();
    if let Some(old) = old {
        let new: HashSet<&str> = items.iter().map(|i| i.name.as_str()).collect();
        let mut zip = open_zip(old)?;
        let names = names(old);
        w.set_raw_comment(zip.comment().into()).map_err(zip_err)?;
        for i in 0..zip.len() {
            ctx.check().map_err(io::Error::other)?;
            let f = zip.by_index_raw(i).map_err(zip_err)?;
            let stored = name_in(&f, names);
            let name = norm(&stored);
            if new.contains(name.as_str()) {
                // What was secret must not become readable by a change.
                if f.encrypted() {
                    secret.insert(name);
                }
                continue;
            }
            if !change.remove.is_empty() && is_picked(&name, &change.remove) {
                continue;
            }
            let (size, crc) = (f.size(), f.crc32());
            match change.new_path(&name) {
                Some(to) => {
                    let dir = if stored.ends_with(['/', '\\']) { "/" } else { "" };
                    w.raw_copy_file_rename(f, format!("{to}{dir}")).map_err(zip_err)?;
                    kept.push((size, crc));
                }
                None => {
                    w.raw_copy_file(f).map_err(zip_err)?;
                    kept.push((size, crc));
                }
            }
        }
        if !secret.is_empty() && opt.password.is_none() {
            opt.password = Some(password(old).ok_or_else(|| io::Error::other(NeedPassword(None)))?);
        }
    }
    let plain = zip::write::SimpleFileOptions::default();
    for path in &change.folders {
        let now = to_zip_time(SystemTime::now()).unwrap_or_default();
        w.add_directory(path.as_str(), plain.last_modified_time(now)).map_err(zip_err)?;
        kept.push((0, 0));
    }
    let mut added = Vec::new();
    for item in items {
        let mut o = plain.large_file(item.meta.len() >= u32::MAX as u64);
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
        let secret = secret.is_empty() || secret.contains(&item.name);
        match opt.password.as_deref().filter(|_| secret) {
            Some(p) => w.start_file(
                item.name.as_str(),
                o.with_aes_encryption(zip::AesMode::Aes256, p),
            ),
            None => w.start_file(item.name.as_str(), o),
        }
        .map_err(zip_err)?;
        let mut data = Summed { data: Tracked { file, ctx, pace: None }, hash: Default::default(), size: 0 };
        io::copy(&mut data, &mut w)?;
        added.push((item.name.clone(), data.size, data.hash.finalize()));
        ctx.finish_file();
    }
    let out_file = w.finish().map_err(zip_err)?;
    if out_file.failed {
        return Err(io::ErrorKind::WriteZero.into());
    }
    let mut file = out_file.out.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    close(ctx, file)?;
    #[cfg(test)]
    fsutil::tests::spoil(out, out);
    if check { check_zip(ctx, out, &kept, &added, opt.password.as_deref()) } else { Ok(()) }
}

/// Whether everything is in the new archive. What is new in it is unpacked once more,
/// the rest has been copied as it was.
fn check_zip(
    ctx: &mut Ctx,
    file: &Path,
    kept: &[(u64, u32)],
    added: &[(String, u64, u32)],
    password: Option<&str>,
) -> io::Result<()> {
    let wrong = |e: io::Error| match is_cancel(&e) || fs::is_lost(&e) {
        true => e,
        false => io::Error::other(tr("The new archive is not as it should be, so nothing has been changed")),
    };
    let mut look = || -> io::Result<bool> {
        let mut zip = open_zip(file)?;
        let mut there: HashMap<String, usize> = HashMap::new();
        let mut sums: HashMap<(u64, u32), usize> = HashMap::new();
        for i in 0..zip.len() {
            let f = zip.by_index_raw(i).map_err(zip_err)?;
            *sums.entry((f.size(), f.crc32())).or_default() += 1;
            there.insert(norm(&name_in(&f, 0)), i);
            there.insert(norm(&String::from_utf8_lossy(f.name_raw())), i);
        }
        for sum in kept {
            match sums.get_mut(sum) {
                Some(n @ 1..) => *n -= 1,
                _ => return Ok(false),
            }
        }
        for (name, size, crc) in added {
            ctx.check().map_err(io::Error::other)?;
            let Some(&i) = there.get(&norm(name)) else { return Ok(false) };
            let secret = zip.by_index_raw(i).map_err(zip_err)?.encrypted();
            let mut f = match password.filter(|_| secret) {
                Some(p) => zip.by_index_decrypt(i, p.as_bytes()).map_err(zip_err)?,
                None => zip.by_index(i).map_err(zip_err)?,
            };
            if sum_data(&mut f)? != (*size, *crc) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    match look() {
        Ok(true) => Ok(()),
        Ok(false) => Err(wrong(io::ErrorKind::InvalidData.into())),
        Err(e) => Err(wrong(e)),
    }
}

/// Knows what has been read.
struct Summed<R> {
    data: R,
    hash: crc32fast::Hasher,
    size: u64,
}

impl<R: Read> Read for Summed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(buf)?;
        self.hash.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }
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
    use sevenz_rust2::ArchiveEntry;
    let mut w = SevenZip::new(create(out)?).map_err(sz_err)?;
    let entry = |item: &Source| {
        if item.meta.local().is_some() {
            return ArchiveEntry::from_path(&item.path, item.name.clone());
        }
        let dir = item.meta.is_dir();
        let new = if dir { ArchiveEntry::new_directory } else { ArchiveEntry::new_file };
        let mut e = new(&item.name);
        if let Some(mode) = item.meta.mode() {
            let (kind, attrs) = if dir { (0o040000, 0x10) } else { (0o100000, 0x20) };
            e.windows_attributes = attrs | UNIX_MODE | (kind | mode) << 16;
            e.has_windows_attributes = true;
        }
        if let Some(t) = item.meta.modified().ok().and_then(|t| t.try_into().ok()) {
            e.last_modified_date = t;
            e.has_last_modified_date = true;
        }
        e
    };
    // Making a key from the password takes its time, so it is one for all.
    let pass = opt.password.as_deref().filter(|p| !p.is_empty());
    let lock = pass.map(|p| sevenz_rust2::encoder_options::AesEncoderOptions::new(p.into()));
    let how = (opt.level, lock);
    // Small files are packed together, as each of them is like the others.
    const SMALL: u64 = 8 << 20;
    const TOGETHER: u64 = 32 << 20;
    let mut group: Vec<(ArchiveEntry, io::Cursor<Vec<u8>>)> = Vec::new();
    let mut held = 0;
    for item in items {
        if item.meta.is_dir() {
            w.push_archive_entry::<File>(entry(item), None).map_err(sz_err)?;
            continue;
        }
        let Some(mut file) = open_source(ctx, item) else { continue };
        let size = item.meta.len();
        if size > SMALL {
            let pace = Pace::default();
            ctx.watched(&pace, |ctx| {
                let data = Tracked { file, ctx, pace: Some(&pace) };
                push_7z(&mut w, vec![(entry(item), data)], size, &how, &pace)
            })?;
            ctx.finish_file();
            continue;
        }
        ctx.check().map_err(io::Error::other)?;
        let mut data = Vec::with_capacity(size as usize);
        if let Err(e) = file.read_to_end(&mut data) {
            ctx.fail(&item.path, &e);
            ctx.skip_file(size);
            continue;
        }
        if data.is_empty() {
            w.push_archive_entry::<File>(entry(item), None).map_err(sz_err)?;
            ctx.finish_file();
            continue;
        }
        held += data.len() as u64;
        group.push((entry(item), io::Cursor::new(data)));
        if held >= TOGETHER {
            push_group(ctx, &mut w, &mut group, &mut held, &how)?;
        }
    }
    push_group(ctx, &mut w, &mut group, &mut held, &how)?;
    let file = w.finish()?.into_inner().map_err(|e| e.into_error())?;
    close(ctx, file)
}

/// The archive has to be complete before it gets its name, see [`File::close`].
fn close(ctx: &mut Ctx, file: File) -> io::Result<()> {
    ctx.close(file, None, None).map_err(|e| match e {
        ops::PumpError::Cancelled => io::Error::other(Cancelled),
        ops::PumpError::Io(e) => e,
    })
}

type SevenZip = sevenz_rust2::ArchiveWriter<BufWriter<File>>;
/// The level, and the password.
type How = (u32, Option<sevenz_rust2::encoder_options::AesEncoderOptions>);

fn push_group(
    ctx: &mut Ctx,
    w: &mut SevenZip,
    group: &mut Vec<(sevenz_rust2::ArchiveEntry, io::Cursor<Vec<u8>>)>,
    held: &mut u64,
    how: &How,
) -> io::Result<()> {
    let (files, size) = (std::mem::take(group), std::mem::take(held));
    let count = files.len();
    if count == 0 {
        return Ok(());
    }
    let pace = Pace::default();
    pace.read.store(size, Ordering::Relaxed);
    ctx.watched(&pace, |_| push_7z(w, files, size, how, &pace))?;
    (0..count).for_each(|_| ctx.finish_file());
    Ok(())
}

/// One block. To unpack a file, all that is before it in the block is needed.
fn push_7z<R: Read>(
    w: &mut SevenZip,
    files: Vec<(sevenz_rust2::ArchiveEntry, R)>,
    size: u64,
    (level, lock): &How,
    pace: &Pace,
) -> io::Result<()> {
    let lzma = Lzma::new(*level, size, threads::packing()).for_7z(pace);
    w.set_content_methods(lock.iter().map(|l| l.clone().into()).chain([lzma.into()]).collect());
    let (entries, data): (Vec<_>, Vec<_>) = files.into_iter().map(|(e, d)| (e, d.into())).unzip();
    w.push_archive_entries(entries, data).map(|_| ()).map_err(sz_err)
}

fn write_tar(
    ctx: &mut Ctx,
    out: &Path,
    items: &[Source],
    codec: Codec,
    opt: &PackOptions,
) -> io::Result<()> {
    fn fill<W: Write>(ctx: &mut Ctx, w: W, items: &[Source], pace: Option<&Pace>) -> io::Result<W> {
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
            let data = Tracked { file, ctx: &mut *ctx, pace }.take(size).chain(io::repeat(0)).take(size);
            tar.append_data(&mut h, &item.name, data)?;
            ctx.finish_file();
        }
        tar.into_inner()
    }
    let size = items.iter().map(|i| i.meta.len()).sum();
    compress(ctx, codec, opt, size, File::create(out)?, |ctx, w, pace| fill(ctx, w, items, pace).map(|_| ()))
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
    compress(ctx, codec, opt, item.meta.len(), File::create(out)?, |ctx, w, pace| {
        io::copy(&mut Tracked { file, ctx, pace }, w).map(|_| ())
    })?;
    ctx.finish_file();
    Ok(())
}

/// About `size` bytes come from `fill`.
fn compress(
    ctx: &mut Ctx,
    codec: Codec,
    opt: &PackOptions,
    size: u64,
    out: File,
    fill: impl FnOnce(&mut Ctx, &mut dyn Write, Option<&Pace>) -> io::Result<()>,
) -> io::Result<()> {
    let mut out = BufWriter::new(out);
    match codec {
        Codec::Plain => fill(ctx, &mut out, None)?,
        Codec::Gz => {
            let mut w = flate2::write::GzEncoder::new(&mut out, flate2::Compression::new(opt.level));
            fill(ctx, &mut w, None)?;
            w.finish()?;
        }
        Codec::Bz2 => {
            let level = bzip2::Compression::new(opt.level.clamp(1, 9));
            let mut w = bzip2::write::BzEncoder::new(&mut out, level);
            fill(ctx, &mut w, None)?;
            w.finish()?;
        }
        Codec::Xz => {
            let how = Lzma::new(opt.level, size, threads::packing());
            if how.threads == 1 {
                let mut w = lzma_rust2::XzWriter::new(&mut out, how.for_xz())?;
                fill(ctx, &mut w, None)?;
                w.finish()?;
            } else {
                let pace = Pace::default();
                let mut w = lzma_rust2::XzWriterMt::new(&mut out, how.for_xz(), how.threads)?;
                w.set_progress(pace.done.clone())?;
                w.set_cancellation(pace.stop.clone())?;
                ctx.watched(&pace, |ctx| {
                    fill(ctx, &mut w, Some(&pace))?;
                    w.finish().map(|_| ())
                })?;
            }
        }
        Codec::Zst => {
            let mut w = zstd::stream::write::Encoder::new(&mut out, opt.level as i32 * 2)?;
            fill(ctx, &mut w, None)?;
            w.finish()?;
        }
    }
    let file = out.into_inner().map_err(|e| e.into_error())?;
    close(ctx, file)
}

/// Reads everything to check the stored checksums.
pub fn test(ctx: &mut Ctx, file: &Path) -> Result<(), Cancelled> {
    loop {
        let res = (|| -> Result<(), Fail> {
            let (files, bytes) = index(file)?.stats(&[]);
            ctx.set_totals(files, bytes);
            let names = names(file);
            let mut sink = io::sink();
            match detect_deep(file)? {
                Format::Zip => {
                    let mut zip = open_zip(file)?;
                    let pass = password(file).unwrap_or_default();
                    for i in 0..zip.len() {
                        let enc = zip.by_index_raw(i).map_err(zip_err)?.encrypted();
                        if enc && pass.is_empty() {
                            return Err(io::Error::other(NeedPassword(None)).into());
                        }
                        let f = if enc {
                            zip.by_index_decrypt(i, pass.as_bytes()).map_err(zip_err)?
                        } else {
                            zip.by_index(i).map_err(zip_err)?
                        };
                        let name = norm(&name_in(&f, names));
                        ctx.start_file(Path::new(&name), Path::new(""), f.size());
                        match ctx.pump(&mut Packed(f, "ZIP", &name), &mut sink) {
                            Err(ops::PumpError::Io(e)) if is_damaged(&e) => ctx.fail(file, &e),
                            r => _ = r?,
                        }
                        ctx.finish_file();
                    }
                }
                Format::SevenZ => {
                    let mut stop = None;
                    let res = open_7z(file)?.for_each_entries(|e, data| {
                        ctx.start_file(Path::new(e.name()), Path::new(""), e.size());
                        match ctx.pump(&mut Packed(data, "7z", e.name()), &mut sink) {
                            Ok(_) => {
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
                        let e = e?;
                        let name = norm(&e.path()?.to_string_lossy());
                        ctx.start_file(Path::new(&name), Path::new(""), e.size());
                        ctx.pump(&mut Packed(e, "TAR", &name), &mut sink)?;
                        ctx.finish_file();
                    }
                    io::copy(&mut tar.into_inner(), &mut sink)?;
                }
                Format::Single(codec) => {
                    ctx.start_file(file, Path::new(""), 0);
                    ctx.pump(&mut decoder(codec, File::open(file)?)?, &mut sink)?;
                    ctx.finish_file();
                }
                format @ (Format::Rar | Format::Cab | Format::Iso) => {
                    let mut stop = None;
                    let res = each_part(file, format, &|p| !p.item.is_dir && p.link.is_none(), &mut |p, data| {
                        ctx.start_file(Path::new(&p.item.path), Path::new(""), p.item.size);
                        match ctx.pump(&mut Packed(data, name_of(file), &p.item.path), &mut sink) {
                            Ok(_) => {
                                ctx.finish_file();
                                Ok(true)
                            }
                            Err(f) => {
                                stop = Some(f);
                                Err(io::Error::other("stopped"))
                            }
                        }
                    });
                    if let Some(f) = stop {
                        return Err(f.into());
                    }
                    res?;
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
                let e = if ctx.is_written() { e } else { in_archive(name_of(file), e) };
                ctx.fail_either(file, &e);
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

    /// Wherever the writing stops, the library has to take it calmly.
    #[test]
    fn a_zip_that_cannot_be_written_to_the_end() {
        struct Short(io::Cursor<Vec<u8>>, usize);
        impl Write for Short {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.1 = self.1.checked_sub(buf.len()).ok_or(io::ErrorKind::NotConnected)?;
                self.0.write(buf)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Seek for Short {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                self.0.seek(to)
            }
        }
        let data: Vec<u8> = (0..100_000u32).map(|n| (n.wrapping_mul(n) >> 7) as u8).collect();
        for room in (0..210_000).step_by(1700) {
            let mut w = zip::ZipWriter::new(Ended::new(Short(Default::default(), room)));
            let mut write = || -> io::Result<()> {
                for name in ["a", "b", "c"] {
                    w.start_file(name, zip::write::SimpleFileOptions::default()).map_err(zip_err)?;
                    w.write_all(&data)?;
                }
                let _ = w.set_comment("end");
                Ok(())
            };
            let _ = write();
            if let Ok(out) = w.finish() {
                let whole = || zip::ZipArchive::new(out.out.0).is_ok_and(|z| z.len() == 3);
                assert!(out.failed || whole(), "{room}");
            }
        }
    }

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
        let idx = Index { items: vec![item("a/b/c.txt", false), item("a", true), item("z", false)], unsure: false };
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

    #[test]
    fn parts_for_lzma() {
        const MB: u64 = 1 << 20;
        let of = |level, size, threads| {
            let l = Lzma::new(level, size, threads);
            (l.threads, l.part / MB, l.dict)
        };
        // A small file needs no large dictionary, and no second thread.
        assert_eq!(of(6, 0, 4), (1, 4, 64 << 10));
        assert_eq!(of(6, 70_000, 4), (1, 4, 96 << 10));
        assert_eq!(of(6, 16 * MB, 4), (4, 4, 4 << 20));
        assert_eq!(of(6, 40 * MB, 4), (4, 10, 8 << 20));
        assert_eq!(of(6, 5 << 30, 4), (4, 16, 8 << 20));
        assert_eq!(of(6, 20 * MB, 4), (4, 5, 4 << 20));
        assert_eq!(of(6, 24 * MB, 4), (4, 6, 6 << 20));
        assert_eq!(of(3, 5 << 30, 4), (4, 16, 4 << 20));
        assert_eq!(of(6, 5 << 30, 1), (1, 16, 8 << 20));
        assert_eq!(of(9, 20 * MB, 4), (1, 16, 24 << 20));
        assert_eq!(of(9, 5 << 30, 4), (1, 16, 64 << 20));
        for size in (0..200).map(|n| n * 999_983) {
            for threads in 1..9 {
                for level in 0..10 {
                    let l = Lzma::new(level, size, threads);
                    // What the 7z writer can note.
                    assert!((l.dict >> (30 - l.dict.leading_zeros())) << (30 - l.dict.leading_zeros()) == l.dict, "{l:?}");
                    assert!(l.threads == 1 || l.dict as u64 <= l.part && l.part * l.threads as u64 >= size.min(l.part), "{l:?}");
                    assert!((1..=threads as u32).contains(&l.threads), "{l:?}");
                }
            }
        }
    }

    /// A new archive may have the size and the date of the old one.
    #[test]
    fn what_was_written_is_read_again() {
        use crate::ops::{Job, Op};
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("like-fat");
        std::fs::create_dir(&dir).unwrap();
        let [one, inner, outer, new] = ["one.txt", "in.zip", "out.zip", "new.zip"].map(|n| dir.join(n));
        // Not compressed, so that the sizes stay the same.
        let pack = |from: &PathBuf, to: &PathBuf| {
            let options = PackOptions { level: 0, ..Default::default() };
            let job = Job::Pack { sources: vec![from.clone()], target: to.clone(), prefix: String::new(), options, moving: false };
            assert!(Op::spawn(job).wait().errors.is_empty());
            crate::witness::settle();
        };
        std::fs::write(&one, "1").unwrap();
        pack(&one, &inner);
        pack(&inner, &outer);
        let names = |f: &Path| index(f).unwrap().items.iter().map(|i| i.path.clone()).collect::<Vec<_>>();
        let inside = || names(&reach(&outer, "in.zip", &AtomicBool::new(false)).unwrap().0);
        assert!(names(&inner) == ["one.txt"] && inside() == ["one.txt"]);
        let in_secret = |f: &Path, change: &dyn Fn()| {
            let old = std::fs::metadata(f).unwrap();
            change();
            fs::set_modified(f, old.modified().unwrap()).unwrap();
            assert_eq!(std::fs::metadata(f).unwrap().len(), old.len());
        };
        in_secret(&inner, &|| {
            let change = Change { rename: vec![("one.txt".into(), "two.txt".into())], ..Default::default() };
            let p = Op::spawn(Job::ChangeArchive { file: inner.clone(), change }).wait();
            assert!(p.errors.is_empty(), "{p:?}");
        });
        assert_eq!(names(&inner), ["two.txt"]);
        pack(&inner, &new);
        in_secret(&outer, &|| fsutil::replace(&new, &outer).unwrap());
        assert_eq!(inside(), ["two.txt"]);
    }

    /// The old archive is not touched before the new one is complete.
    #[test]
    fn the_old_archive_stays() {
        use crate::ops::{Job, Op};
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.txt");
        std::fs::write(&first, vec![7; 300_000]).unwrap();
        let good = dir.path().join("good.zip");
        let add = |sources: &[&PathBuf], target: &Path, moving| Job::Pack {
            sources: sources.iter().map(|p| p.to_path_buf()).collect(),
            target: target.into(),
            prefix: String::new(),
            options: PackOptions::default(),
            moving,
        };
        assert!(Op::spawn(add(&[&first], &good, false)).wait().errors.is_empty());
        let second = dir.path().join("second.bin");
        std::fs::write(&second, (0..40_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect::<Vec<_>>()).unwrap();
        // With threads of their own, too: these stop soon.
        for name in ["a.7z", "a.tar.xz"] {
            let file = dir.path().join(name);
            let mut job = add(&[&second], &file, true);
            let Job::Pack { options, .. } = &mut job else { unreachable!() };
            options.level = 9 - 3 * (name == "a.tar.xz") as u32;
            let op = Op::spawn(job);
            while op.snapshot().bytes_done == 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let start = std::time::Instant::now();
            op.cancel();
            let p = op.wait();
            assert!(p.cancelled && p.errors.is_empty() && p.bytes_done < p.bytes_total, "{name}: {p:?}");
            assert!(start.elapsed().as_secs() < 5, "{name}: {:?}", start.elapsed());
            assert!(second.exists() && std::fs::read_dir(dir.path()).unwrap().count() == 3, "{name}");
        }
        for place in ["full-disk", "spoil-me", "cancelled"] {
            let place = dir.path().join(place);
            std::fs::create_dir(&place).unwrap();
            let file = place.join("a.zip");
            std::fs::copy(&good, &file).unwrap();
            let renamed = Change { rename: vec![("first.txt".into(), "other.txt".into())], ..Default::default() };
            let jobs = [
                add(&[&second], &file, true),
                Job::ChangeArchive { file: file.clone(), change: renamed },
                Job::DeleteInArchive { file: file.clone(), picks: vec!["first.txt".into()] },
            ];
            let cancel = place.ends_with("cancelled");
            for job in jobs.into_iter().take(if cancel { 1 } else { 3 }) {
                let op = Op::spawn(job);
                if cancel {
                    while op.snapshot().bytes_done == 0 {
                        std::thread::yield_now();
                    }
                    op.cancel();
                }
                let p = op.wait();
                assert!(p.cancelled == cancel && p.errors.is_empty() == cancel, "{place:?}: {p:?}");
                assert_eq!(std::fs::read(&file).unwrap(), std::fs::read(&good).unwrap(), "{place:?}");
                // Nothing is left of the new one, and the file to be moved is where it was.
                assert_eq!(std::fs::read_dir(&place).unwrap().count(), 1, "{place:?}");
                assert!(second.exists());
            }
        }
    }

    #[test]
    fn a_file_of_an_archive_has_not_changed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.zip");
        let mut w = zip::ZipWriter::new(File::create(&file).unwrap());
        w.start_file("d/x.txt", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(b"123456789").unwrap();
        w.finish().unwrap();
        assert_eq!(sum(&file, "d/x.txt").unwrap(), Some((9, 0xCBF43926)));
        assert_eq!(sum(&file, "d").unwrap(), None);
    }
}
