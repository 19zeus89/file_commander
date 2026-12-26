use std::fs::Metadata;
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
    pub hidden: bool,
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
            selected: false,
            dir_size: None,
        }
    }

    pub fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        let name = match path.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => path.display().to_string(),
        };
        Ok(Self::from_meta(name, path.to_path_buf(), &meta))
    }

    /// Builds a row from metadata that does *not* follow symlinks.
    pub fn from_meta(name: String, path: PathBuf, meta: &Metadata) -> Self {
        let ty = meta.file_type();
        let mut size = meta.len();
        let mut modified = meta.modified().ok();
        let kind = if ty.is_symlink() {
            match std::fs::metadata(&path) {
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
        let hidden = is_hidden(&path, meta);
        Entry {
            name,
            path,
            kind,
            size: if matches!(kind, Kind::Dir | Kind::LinkDir) { 0 } else { size },
            modified,
            attrs,
            hidden,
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

/// "name.tar.gz" -> ("name.tar", "gz"); ".bashrc" -> (".bashrc", "").
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

#[cfg(windows)]
pub fn raw_attrs(meta: &Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes()
}

#[cfg(unix)]
pub fn raw_attrs(meta: &Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode()
}

/// A dot in front of the name hides a file everywhere, on Windows as well.
pub fn is_hidden(path: &Path, meta: &Metadata) -> bool {
    path.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
        || marked_hidden(meta)
}

/// The attribute "hidden". Files that are only "system" can be seen in the
/// Explorer too, like the folder of the fonts.
#[cfg(windows)]
fn marked_hidden(meta: &Metadata) -> bool {
    raw_attrs(meta) & 0x2 != 0
}

/// `UF_HIDDEN`, what the Finder does not show.
#[cfg(target_os = "macos")]
fn marked_hidden(meta: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    meta.st_flags() & 0x8000 != 0
}

#[cfg(not(any(windows, target_os = "macos")))]
fn marked_hidden(_: &Metadata) -> bool {
    false
}
