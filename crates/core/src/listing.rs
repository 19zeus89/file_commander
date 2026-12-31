//! Paths and lists of files as text for other programs.

use crate::entry::split_ext;
use crate::format::date_seconds;
use crate::{fs, tr, Entry};
use std::path::{Component, Path, PathBuf};

/// The way from a folder to a file: "..\other\file". `None` if they are on different
/// drives or computers.
pub fn relative(from: &Path, to: &Path) -> Option<PathBuf> {
    if fs::host(from) != fs::host(to) {
        return None;
    }
    let same = |a: &Component, b: &Component| match cfg!(windows) && !fs::is_remote(from) {
        true => a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase(),
        false => a == b,
    };
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let common = a.iter().zip(&b).take_while(|(a, b)| same(a, b)).count();
    // At least the drive.
    if common == 0 {
        return None;
    }
    let mut out: PathBuf = a[common..].iter().map(|_| Component::ParentDir).collect();
    out.extend(&b[common..]);
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    Some(out)
}

/// `\\server\share\…` for a path on a network drive.
#[cfg(windows)]
pub fn unc(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    let text = path.to_string_lossy();
    if text.starts_with(r"\\") && !text.starts_with(r"\\?\") {
        return Some(text.into_owned());
    }
    let drive = text.get(..2).filter(|d| d.ends_with(':'))?;
    let label: Vec<u16> = std::ffi::OsStr::new(drive).encode_wide().chain([0]).collect();
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    // SAFETY: both strings end with a zero, `len` is the room in `name`.
    let code = unsafe { WNetGetConnectionW(label.as_ptr(), name.as_mut_ptr(), &mut len) };
    let end = name.iter().position(|c| *c == 0)?;
    (code == 0).then(|| String::from_utf16_lossy(&name[..end]) + text[2..].trim_end_matches('\\'))
}

/// Only Windows has them.
#[cfg(not(windows))]
pub fn unc(_: &Path) -> Option<String> {
    None
}

/// The separators to choose from.
pub const SEPARATORS: [char; 3] = [';', ',', '\t'];

/// A table for a spreadsheet, with the mark that tells it that this is UTF-8.
pub fn csv(files: &[Entry], separator: char) -> String {
    let field = |text: &str| {
        if text.contains([separator, '"', '\n', '\r']) || text.starts_with(' ') || text.ends_with(' ') {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_string()
        }
    };
    let row = |fields: &[String]| {
        fields.iter().map(|f| field(f)).collect::<Vec<_>>().join(&separator.to_string()) + "\r\n"
    };
    let mut out = String::from('\u{feff}');
    out += &row(&["Name", "Extension", "Type", "Size", "Date", "Attributes", "Path"].map(tr));
    for e in files {
        let ext = if e.is_dir() { "" } else { split_ext(&e.name).1 };
        let size = if e.is_dir() { e.dir_size.map(|s| s.to_string()).unwrap_or_default() } else { e.size.to_string() };
        out += &row(&[
            e.name.clone(),
            ext.into(),
            tr(if e.is_dir() { "Folder" } else { "File" }),
            size,
            date_seconds(e.modified),
            crate::format::attrs(e.attrs),
            fs::show(&e.path),
        ]);
    }
    out
}

/// The folders of a list with one name in each line. `bars`: "|" separates them, too.
pub fn names(text: &str, bars: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = if bars { line.split('|').collect() } else { vec![line] };
        for name in parts.into_iter().map(str::trim).filter(|n| !n.is_empty()) {
            if !out.iter().any(|o| o == name) {
                out.push(name.into());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ways_between_folders() {
        let way = |a: &str, b: &str| relative(Path::new(a), Path::new(b)).map(|p| p.to_string_lossy().replace('\\', "/"));
        let root = if cfg!(windows) { "D:/" } else { "/" };
        let p = |s: &str| format!("{root}{s}");
        assert_eq!(way(&p("a/b"), &p("a/c/f.txt")).as_deref(), Some("../c/f.txt"));
        assert_eq!(way(&p("a"), &p("a/f.txt")).as_deref(), Some("f.txt"));
        assert_eq!(way(&p("a/b/c"), &p("a")).as_deref(), Some("../.."));
        assert_eq!(way(&p("a"), &p("a")).as_deref(), Some("."));
        assert_eq!(way(&p("a"), &p("ab")).as_deref(), Some("../ab"));
        if cfg!(windows) {
            assert_eq!(way("D:/A/b", "d:/a/c").as_deref(), Some("../c"));
            assert_eq!(way("D:/a", "E:/a"), None);
            assert_eq!(way(r"\\server\one\a", r"\\server\two\a"), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn network_paths() {
        assert_eq!(unc(Path::new(r"\\server\share\a.txt")).as_deref(), Some(r"\\server\share\a.txt"));
        assert_eq!(unc(Path::new(r"\\?\C:\a")), None);
        assert_eq!(unc(Path::new(r"C:\Windows")), None);
    }

    #[test]
    fn tables() {
        let file = |name: &str| Entry { name: name.into(), size: 7, kind: crate::Kind::File, ..Entry::parent(PathBuf::from(name)) };
        let text = csv(&[file("a;b.txt"), file("say \"hi\".txt"), file("a,b")], ';');
        let lines: Vec<&str> = text.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[1].starts_with("\"a;b.txt\";txt;File;7;"), "{}", lines[1]);
        assert!(lines[2].starts_with("\"say \"\"hi\"\".txt\";txt;"), "{}", lines[2]);
        assert!(lines[3].starts_with("a,b;;File;7;"), "{}", lines[3]);
        assert!(csv(&[file("a,b")], ',').contains("\"a,b\",,File"));
    }

    #[test]
    fn several_names() {
        assert_eq!(names(" one\ntwo|three \n\none\r\n", false), ["one", "two|three"]);
        assert_eq!(names("one|two\n|three|", true), ["one", "two", "three"]);
    }
}
