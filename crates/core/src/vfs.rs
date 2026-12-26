use crate::archive;
use crate::entry::Entry;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// What a panel is showing.
#[derive(Clone, Debug)]
pub enum Location {
    Local(PathBuf),
    /// `inner` uses `/` and is empty at the root of the archive.
    Archive { file: PathBuf, inner: String },
    /// Search results; `origin` is where ".." leads.
    Results { title: String, items: Arc<Vec<PathBuf>>, origin: PathBuf },
}

impl PartialEq for Location {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Location::Local(a), Location::Local(b)) => a == b,
            (
                Location::Archive { file: a, inner: x },
                Location::Archive { file: b, inner: y },
            ) => a == b && x == y,
            (Location::Results { items: a, .. }, Location::Results { items: b, .. }) => {
                Arc::ptr_eq(a, b)
            }
            _ => false,
        }
    }
}

impl Location {
    pub fn display(&self) -> String {
        match self {
            Location::Local(p) => p.display().to_string(),
            Location::Archive { file, inner } => {
                let sep = std::path::MAIN_SEPARATOR_STR;
                if inner.is_empty() {
                    format!("{}{sep}", file.display())
                } else {
                    format!("{}{sep}{}", file.display(), inner.replace('/', sep))
                }
            }
            Location::Results { title, .. } => title.clone(),
        }
    }

    /// Short caption for a tab.
    pub fn title(&self) -> String {
        match self {
            Location::Local(p) => file_label(p),
            Location::Archive { file, inner } => match inner.rsplit('/').next() {
                Some(last) if !last.is_empty() => last.to_string(),
                _ => file_label(file),
            },
            Location::Results { title, .. } => title.clone(),
        }
    }

    /// The parent location and the name to put the cursor on.
    pub fn parent(&self) -> Option<(Location, String)> {
        match self {
            Location::Local(p) => {
                let parent = p.parent()?;
                Some((Location::Local(parent.to_path_buf()), file_label(p)))
            }
            Location::Archive { file, inner } if inner.is_empty() => {
                let parent = file.parent()?;
                Some((Location::Local(parent.to_path_buf()), file_label(file)))
            }
            Location::Archive { file, inner } => {
                let (up, last) = inner.rsplit_once('/').unwrap_or(("", inner));
                Some((
                    Location::Archive { file: file.clone(), inner: up.to_string() },
                    last.to_string(),
                ))
            }
            Location::Results { origin, .. } => {
                Some((Location::Local(origin.clone()), String::new()))
            }
        }
    }

    pub fn local(&self) -> Option<&Path> {
        match self {
            Location::Local(p) => Some(p),
            _ => None,
        }
    }

    /// A real directory that can serve as the working directory.
    pub fn work_dir(&self) -> PathBuf {
        match self {
            Location::Local(p) => p.clone(),
            Location::Archive { file, .. } => file.parent().unwrap_or(file).to_path_buf(),
            Location::Results { origin, .. } => origin.clone(),
        }
    }

    pub fn is_archive(&self) -> bool {
        matches!(self, Location::Archive { .. })
    }
}

fn file_label(p: &Path) -> String {
    match p.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => p.display().to_string(),
    }
}

/// Reads a location. `flat` lists all files of the subdirectories as well.
pub fn list(loc: &Location, flat: bool, cancel: &AtomicBool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    if let Some((_, _)) = loc.parent() {
        out.push(Entry::parent(PathBuf::from("..")));
    }
    match loc {
        Location::Local(dir) if flat => list_flat(dir, dir, false, &mut out, cancel)?,
        Location::Local(dir) => {
            for item in std::fs::read_dir(dir)? {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let item = item?;
                // A file may vanish between the listing and the stat.
                if let Ok(meta) = item.metadata() {
                    let name = item.file_name().to_string_lossy().into_owned();
                    out.push(Entry::from_meta(name, item.path(), &meta));
                }
            }
        }
        Location::Archive { file, inner } => {
            out.extend(archive::index(file)?.list(inner));
        }
        Location::Results { items, .. } => {
            // The user has looked for them, so they are always shown.
            let found = items.iter().filter_map(|p| Entry::from_path(p).ok());
            out.extend(found.map(|e| Entry { hidden: false, ..e }));
        }
    }
    Ok(out)
}

fn list_flat(
    root: &Path,
    dir: &Path,
    hidden: bool,
    out: &mut Vec<Entry>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let items = match std::fs::read_dir(dir) {
        Ok(i) => i,
        // Only the starting directory must be readable.
        Err(e) if dir == root => return Err(e),
        Err(_) => return Ok(()),
    };
    for item in items.flatten() {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let Ok(meta) = item.metadata() else { continue };
        let path = item.path();
        if meta.is_dir() && !meta.file_type().is_symlink() {
            // What is inside of a hidden directory is hidden with it.
            let hidden = hidden || crate::entry::is_hidden(&path, &meta);
            list_flat(root, &path, hidden, out, cancel)?;
        } else {
            let name = path.strip_prefix(root).unwrap_or(&path).display().to_string();
            let mut e = Entry::from_meta(name, path, &meta);
            e.hidden |= hidden;
            out.push(e);
        }
    }
    Ok(())
}

/// Turns what the user typed into an absolute path: expands `~`, environment
/// variables, relative parts and bare drive letters.
pub fn resolve_input(base: &Path, input: &str) -> PathBuf {
    let text = expand_vars(input.trim().trim_matches('"'));
    let text = if let Some(rest) = text.strip_prefix('~') {
        match dirs::home_dir() {
            Some(home) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                format!("{}{}", home.display(), rest)
            }
            _ => text,
        }
    } else {
        text
    };
    // "D:" means the root of the drive, not its current directory.
    let text = if cfg!(windows) && text.len() == 2 && text.ends_with(':') {
        format!("{text}\\")
    } else {
        text
    };
    normalize(&base.join(text))
}

/// Resolves `.` and `..` without touching the disk.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn expand_vars(text: &str) -> String {
    let re = if cfg!(windows) { r"%([^%]+)%" } else { r"\$\{?(\w+)\}?" };
    let re = regex::Regex::new(re).expect("constant pattern");
    re.replace_all(text, |c: &regex::Captures| {
        std::env::var(&c[1]).unwrap_or_else(|_| c[0].to_string())
    })
    .into_owned()
}

/// Opens a directory or an archive by path, falling back to the nearest
/// existing parent (the directory may have been deleted meanwhile).
pub fn locate(path: &Path) -> Location {
    let mut p = path;
    loop {
        if p.is_dir() {
            return Location::Local(p.to_path_buf());
        }
        if p.is_file() && archive::is_archive(p) {
            let inner = path.strip_prefix(p).map(|r| {
                r.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            });
            return Location::Archive { file: p.to_path_buf(), inner: inner.unwrap_or_default() };
        }
        match p.parent() {
            Some(up) => p = up,
            None => {
                let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
                return Location::Local(home);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_input() {
        let base = if cfg!(windows) { Path::new("C:\\a\\b") } else { Path::new("/a/b") };
        assert_eq!(resolve_input(base, "../c"), base.parent().unwrap().join("c"));
        assert_eq!(resolve_input(base, "./x/./y"), base.join("x").join("y"));
        assert_eq!(resolve_input(base, "~"), dirs::home_dir().unwrap());
        #[cfg(windows)]
        assert_eq!(resolve_input(base, "d:"), PathBuf::from("d:\\"));
    }

    #[test]
    fn archive_parents() {
        let file = PathBuf::from(if cfg!(windows) { "C:\\x\\a.zip" } else { "/x/a.zip" });
        let loc = Location::Archive { file: file.clone(), inner: "d/e".into() };
        let (up, focus) = loc.parent().unwrap();
        assert_eq!(focus, "e");
        assert_eq!(up, Location::Archive { file: file.clone(), inner: "d".into() });
        let (root, _) = up.parent().unwrap();
        let (out, focus) = root.parent().unwrap();
        assert_eq!(out, Location::Local(file.parent().unwrap().into()));
        assert_eq!(focus, "a.zip");
    }
}
