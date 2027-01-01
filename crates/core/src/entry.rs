use crate::fs::{self, DirEntry, Metadata};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The ".." row.
    Parent,
    Dir,
    File,
    LinkDir,
    LinkFile,
    LinkBroken,
    /// Sockets, devices, pipes.
    Other,
}

/// One row of a file panel.
///
/// `path` is the real path (or the path inside an archive); `name` is what is
/// shown and may be lossy when the file name is not valid Unicode.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Windows file attributes or the Unix mode.
    pub attrs: u32,
    /// Has the attribute "hidden", or lies in a folder that has it.
    pub hidden: bool,
    /// The same for a name that begins with a dot.
    pub dotted: bool,
    pub selected: bool,
    /// Filled in when the user asks to calculate the size of a directory.
    pub dir_size: Option<u64>,
}

impl Entry {
    pub fn parent(path: PathBuf) -> Self {
        Entry {
            name: "..".into(),
            path,
            kind: Kind::Parent,
            size: 0,
            modified: None,
            attrs: 0,
            hidden: false,
            dotted: false,
            selected: false,
            dir_size: None,
        }
    }

    pub fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        let name = match path.file_name() {
            Some(n) => fs::show_name(n),
            None => fs::show(&path),
        };
        Ok(Self::from_meta(name, path.to_path_buf(), &meta))
    }

    /// Something in a directory; another name may be shown for it.
    pub fn from_item(item: &DirEntry, meta: &Metadata, name: Option<String>) -> Self {
        let name = name.unwrap_or_else(|| fs::show_name(&item.file_name()));
        Self::build(name, item.path(), meta, item.target())
    }

    /// Builds a row from metadata that does *not* follow symlinks.
    pub fn from_meta(name: String, path: PathBuf, meta: &Metadata) -> Self {
        Self::build(name, path, meta, None)
    }

    fn build(name: String, path: PathBuf, meta: &Metadata, target: Option<std::io::Result<Metadata>>) -> Self {
        let ty = meta.file_type();
        let mut size = meta.len();
        let mut modified = meta.modified().ok();
        let kind = if ty.is_symlink() {
            match target.unwrap_or_else(|| fs::metadata(&path)) {
                Ok(target) => {
                    size = target.len();
                    modified = target.modified().ok().or(modified);
                    if target.is_dir() { Kind::LinkDir } else { Kind::LinkFile }
                }
                Err(_) => Kind::LinkBroken,
            }
        } else if ty.is_dir() {
            Kind::Dir
        } else if ty.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        let attrs = raw_attrs(meta);
        let (hidden, dotted) = (marked_hidden(meta), is_dotted(&path));
        Entry {
            name,
            path,
            kind,
            size: if matches!(kind, Kind::Dir | Kind::LinkDir) { 0 } else { size },
            modified,
            attrs,
            hidden,
            dotted,
            selected: false,
            dir_size: None,
        }
    }

    /// Can be entered.
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Parent | Kind::Dir | Kind::LinkDir)
    }

    pub fn is_parent(&self) -> bool {
        self.kind == Kind::Parent
    }

    /// Usually not shown, for whatever reason.
    pub fn is_hidden(&self) -> bool {
        self.hidden || self.dotted
    }

    pub fn is_link(&self) -> bool {
        matches!(self.kind, Kind::LinkDir | Kind::LinkFile | Kind::LinkBroken)
    }

    /// Extension without the dot; directories and dot-files have none.
    pub fn ext(&self) -> &str {
        if self.is_dir() { "" } else { split_ext(&self.name).1 }
    }

    pub fn stem(&self) -> &str {
        if self.is_dir() { &self.name } else { split_ext(&self.name).0 }
    }

    /// Size to be summed up in the status bar.
    pub fn known_size(&self) -> u64 {
        if self.is_dir() { self.dir_size.unwrap_or(0) } else { self.size }
    }

    pub fn is_executable(&self) -> bool {
        if self.is_dir() {
            return false;
        }
        if self.attrs & fs::UNIX_MODE != 0 {
            return self.attrs & 0o111 != 0;
        }
        #[cfg(windows)]
        {
            matches!(
                self.ext().to_ascii_lowercase().as_str(),
                "exe" | "com" | "bat" | "cmd" | "ps1" | "msi"
            )
        }
        #[cfg(not(windows))]
        {
            self.attrs & 0o111 != 0
        }
    }
}

/// A name in one line: a line break and the like have signs of their own.
pub fn printable(name: &str) -> Cow<'_, str> {
    let sign = |c: char| match c {
        '\0'..='\x1f' => char::from_u32(0x2400 + c as u32),
        '\x7f' => Some('\u{2421}'),
        '\u{80}'..='\u{9f}' | '\u{2028}' | '\u{2029}' => Some('\u{2424}'),
        _ => None,
    };
    match name.chars().any(|c| sign(c).is_some()) {
        true => name.chars().map(|c| sign(c).unwrap_or(c)).collect(),
        false => name.into(),
    }
}

/// "name.tar.gz" -> ("name.tar", "gz"); ".bashrc" -> (".bashrc", ""); "name." -> ("name.", "").
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// The attributes of Windows, or the mode of Unix. The mode of a file of another
/// computer is marked with [`fs::UNIX_MODE`].
pub fn raw_attrs(meta: &Metadata) -> u32 {
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    match meta {
        #[cfg(windows)]
        Metadata::Local(m) => m.file_attributes(),
        #[cfg(unix)]
        Metadata::Local(m) => m.mode(),
        // What it can tell is the same on every system.
        Metadata::Plain(_) if cfg!(windows) => if meta.is_dir() { 0x10 } else { 0 },
        Metadata::Plain(_) => if meta.is_dir() { 0o040000 } else { 0o100000 },
        Metadata::Remote(_) => {
            let ty = meta.file_type();
            let kind = if ty.is_dir() { 0o040000 } else if ty.is_symlink() { 0o120000 } else { 0o100000 };
            fs::UNIX_MODE | kind | meta.mode().unwrap_or(0)
        }
    }
}

/// A dot in front of the name hides a file everywhere, on Windows as well.
pub fn is_dotted(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
}

/// The attribute "hidden". Files that are only "system" can be seen in the
/// Explorer too, like the folder of the fonts.
#[cfg(windows)]
pub fn marked_hidden(meta: &Metadata) -> bool {
    meta.local().is_some() && raw_attrs(meta) & 0x2 != 0
}

/// `UF_HIDDEN`, what the Finder does not show.
#[cfg(target_os = "macos")]
pub fn marked_hidden(meta: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    meta.local().is_some_and(|m| m.st_flags() & 0x8000 != 0)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn marked_hidden(_: &Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_for_the_list() {
        assert_eq!(printable("plain имя.txt"), "plain имя.txt");
        assert_eq!(printable("two\nlines\t\u{7f}"), "two\u{240a}lines\u{2409}\u{2421}");
        let all = ["a.b.c", ".a", "a.", "a.b.", ".", "a"].map(split_ext);
        assert_eq!(all, [("a.b", "c"), (".a", ""), ("a.", ""), ("a.b.", ""), (".", ""), ("a", "")]);
    }
}
