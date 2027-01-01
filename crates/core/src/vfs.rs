use crate::archive;
use crate::entry::{self, Entry};
use crate::{drives, fs, network};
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
            Location::Local(p) => fs::show(&p),
            Location::Archive { file, inner } => {
                let sep = std::path::MAIN_SEPARATOR_STR;
                if inner.is_empty() {
                    format!("{}{sep}", fs::show(&file))
                } else {
                    format!("{}{sep}{}", fs::show(&file), inner.replace('/', sep))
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
                let parent = fs::parent(p)?;
                Some((Location::Local(parent.to_path_buf()), file_label(p)))
            }
            Location::Archive { file, inner } if inner.is_empty() => {
                let parent = fs::parent(file)?;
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

    /// Where a file of the results lies: they come from many folders and may have
    /// the same name. `None` where all files are in one folder.
    pub fn place(&self, file: &Path) -> Option<String> {
        let Location::Results { origin, .. } = self else { return None };
        let dir = fs::parent(file)?;
        Some(match dir.strip_prefix(origin) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".into(),
            Ok(rel) if !fs::is_remote(dir) => fs::show_name(rel.as_os_str()),
            _ => fs::show(dir),
        })
    }

    /// The same for a short line: from the folder of the search on.
    pub fn short_label(&self, e: &Entry) -> String {
        match self.place(&e.path).filter(|p| p != ".") {
            Some(place) => format!("{place}{}{}", std::path::MAIN_SEPARATOR, e.name),
            None => e.name.clone(),
        }
    }

    /// What tells the user which file it is.
    pub fn label(&self, e: &Entry) -> String {
        match self {
            Location::Results { .. } => fs::show(&e.path),
            _ => e.name.clone(),
        }
    }

    pub fn is_archive(&self) -> bool {
        matches!(self, Location::Archive { .. })
    }
}

fn file_label(p: &Path) -> String {
    fs::label(p)
}

/// Reads a location. `flat` lists all files of the subdirectories as well.
pub fn list(loc: &Location, flat: bool, cancel: &AtomicBool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    if let Some((_, _)) = loc.parent() {
        out.push(Entry::parent(PathBuf::from("..")));
    }
    match loc {
        Location::Local(dir) if flat => list_flat(dir, dir, (false, false), &mut out, cancel)?,
        Location::Local(dir) => {
            for item in fs::read_dir(dir)? {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let item = item?;
                // A file may vanish between the listing and the stat.
                if let Ok(meta) = item.metadata() {
                    out.push(Entry::from_item(&item, &meta, None));
                }
            }
        }
        Location::Archive { file, inner } => {
            // Another archive may be on the way.
            let (last, way, rest) = archive::reach(file, inner, cancel)?;
            let list = archive::index(&last)?.list(&rest).into_iter();
            out.extend(list.map(|e| if way.is_empty() { e } else { Entry { path: Path::new(&way).join(e.path), ..e } }));
        }
        Location::Results { items, .. } => {
            // The user has looked for them, so they are always shown.
            let found = items.iter().filter_map(|p| Entry::from_path(p).ok());
            out.extend(found.map(|e| Entry { hidden: false, dotted: false, ..e }));
        }
    }
    Ok(out)
}

/// The archive that is shown in a place: `inner` may lead into others.
pub fn last_archive(file: &Path, inner: &str) -> io::Result<PathBuf> {
    archive::reach(file, inner, &AtomicBool::new(false)).map(|r| r.0)
}

fn list_flat(
    root: &Path,
    dir: &Path,
    above: (bool, bool),
    out: &mut Vec<Entry>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let items = match fs::read_dir(dir) {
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
            let here = (above.0 || entry::marked_hidden(&meta), above.1 || entry::is_dotted(&path));
            list_flat(root, &path, here, out, cancel)?;
        } else {
            let name = fs::show_name(path.strip_prefix(root).unwrap_or(&path).as_os_str());
            let mut e = Entry::from_item(&item, &meta, Some(name));
            e.hidden |= above.0;
            e.dotted |= above.1;
            out.push(e);
        }
    }
    Ok(())
}

/// Turns what the user typed into an absolute path: expands `~`, environment
/// variables, relative parts and bare drive letters.
pub fn resolve_input(base: &Path, input: &str) -> PathBuf {
    let text = input.trim().trim_matches('"');
    if let Some(path) = fs::typed(text).or_else(|| network::typed(text)) {
        return path;
    }
    let text = expand_vars(text);
    let text = if let Some(rest) = text.strip_prefix('~') {
        match dirs::home_dir() {
            Some(home) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                format!("{}{}", fs::show(&home), rest)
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
    if fs::is_remote(base) && !Path::new(&text).is_absolute() {
        return fs::typed_in(base, &text).unwrap_or_default();
    }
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

/// The place that a tab had. If it is not there now, it may come back: a drive that
/// is not connected yet, a folder that has another name for a while. So no other
/// folder gets its place.
pub fn remembered(path: &Path) -> Location {
    match locate(path) {
        Location::Local(near) if near != path => Location::Local(path.to_path_buf()),
        place => place,
    }
}

/// Opens a directory or an archive by path, falling back to the nearest
/// existing parent (the directory may have been deleted meanwhile).
///
/// The directories of other computers are not looked at: this has to be quick, and
/// one that cannot be reached has to be told as such.
pub fn locate(path: &Path) -> Location {
    let remote = fs::is_remote(path);
    let far = remote || drives::is_network(path);
    if far && !path.ancestors().any(archive::is_archive) || network::place(path).is_some() {
        return Location::Local(path.to_path_buf());
    }
    seek(path, |p| !remote && p.is_dir())
}

/// The same, but other computers are asked, too. This may take long, so it is not for
/// the thread of the window.
pub fn nearest(path: &Path) -> Location {
    seek(path, |p| network::place(p).is_none() && fs::metadata(p).is_ok_and(|m| m.is_dir()))
}

/// Out of a folder that cannot be shown, to the nearest one above it that can be read. It
/// may be there itself, but closed to this user. This may take long, too.
pub fn way_out(from: &Location) -> Location {
    let dir = from.work_dir();
    let up = from.local().and_then(|d| d.parent()).unwrap_or(&dir);
    seek(up, |p| network::place(p).is_none() && fs::read_dir(p).is_ok())
}

/// A folder of the network cannot be shown, but perhaps the nearest one above it can.
/// The name is for the cursor: it may have been a file.
pub fn above(target: &Location, near: Option<Location>) -> Option<(Location, Option<String>)> {
    let dir = target.local().filter(|d| drives::is_network(d))?;
    let near = near.filter(|n| n != target && dir.starts_with(n.work_dir()))?;
    let name = target.parent().filter(|(up, _)| *up == near).map(|(_, name)| name);
    Some((near, name))
}

fn seek(path: &Path, is_dir: impl Fn(&Path) -> bool) -> Location {
    let remote = fs::is_remote(path);
    let mut p = path;
    loop {
        if is_dir(p) {
            return Location::Local(p.to_path_buf());
        }
        if archive::is_archive(p) && (remote || p.is_file()) {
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

/// A path that the program was started with: a file stands for its folder.
pub fn given(path: PathBuf) -> PathBuf {
    let near = || match nearest(&path) {
        Location::Local(near) if path.is_file() => Some(near),
        _ => None,
    };
    if fs::is_remote(&path) { None } else { near() }.unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_at_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n);
        std::fs::write(p("a.txt"), "a").unwrap();
        std::fs::write(p("b.zip"), "b").unwrap();
        assert_eq!(given(p("a.txt")), dir.path());
        for same in [p("b.zip"), p("b.zip/docs"), p("missing"), dir.path().into(), "ssh://nas/a.txt".into()] {
            assert_eq!(given(same.clone()), same);
        }
        for d in [p(""), p("missing/more"), p("a.txt/more")] {
            assert_eq!(nearest(&d).work_dir(), dir.path());
        }
        assert_eq!(remembered(&p("missing/deep")), Location::Local(p("missing/deep")));
        // The way out leads up, even if the folder is there: it may be closed.
        std::fs::create_dir(p("closed")).unwrap();
        for d in [p("closed"), p("closed/more"), p("missing/more")] {
            let up = if d == p("closed/more") { p("closed") } else { dir.path().into() };
            assert_eq!(way_out(&Location::Local(d)), Location::Local(up));
        }
        let gone = Location::Archive { file: p("gone.zip"), inner: "docs".into() };
        assert_eq!(way_out(&gone), Location::Local(dir.path().into()));
        assert!(remembered(&p("b.zip/docs")).is_archive());
    }

    #[test]
    fn user_input() {
        let base = if cfg!(windows) { Path::new("C:\\a\\b") } else { Path::new("/a/b") };
        assert_eq!(resolve_input(base, "../c"), base.parent().unwrap().join("c"));
        assert_eq!(resolve_input(base, "./x/./y"), base.join("x").join("y"));
        assert_eq!(resolve_input(base, "~"), dirs::home_dir().unwrap());
        #[cfg(windows)]
        assert_eq!(resolve_input(base, "d:"), PathBuf::from("d:\\"));
        // The same on another computer.
        let far = resolve_input(base, "ssh://nas/home/me/../you");
        assert_eq!(fs::show(&far), "ssh://nas/home/you");
        assert_eq!(fs::show(&resolve_input(&far, "../../../x:y")), "ssh://nas/x:y");
        assert_eq!(resolve_input(&far, "~"), dirs::home_dir().unwrap());
        let here = base.join("file");
        assert_eq!(resolve_input(&far, &here.display().to_string()), here);
    }

    #[test]
    fn places_of_results() {
        let root = PathBuf::from(if cfg!(windows) { "C:\\x" } else { "/x" });
        let loc = Location::Results { title: "t".into(), items: Default::default(), origin: root.join("a") };
        let place = |p: PathBuf| loc.place(&p);
        assert_eq!(place(root.join("a/f")).unwrap(), ".");
        assert_eq!(place(root.join("a").join("b").join("c").join("f")).unwrap(), PathBuf::from("b").join("c").display().to_string());
        assert_eq!(place(root.join("other/f")).unwrap(), root.join("other").display().to_string());
        assert_eq!(Location::Local(root.clone()).place(&root.join("f")), None);
        let mut e = Entry::parent(root.join("a").join("b").join("f"));
        e.name = "f".into();
        assert_eq!(loc.short_label(&e), PathBuf::from("b").join("f").display().to_string());
        assert_eq!(loc.label(&e), e.path.display().to_string());
        assert_eq!(Location::Local(root).label(&e), "f");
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
        let far = Location::Local(fs::root_of("nas"));
        assert_eq!((far.title(), far.display(), far.parent()), ("nas".into(), "ssh://nas/".into(), None));
        // Without a connection.
        let inside = fs::typed("ssh://nas/x/a.zip/d").unwrap();
        let Location::Archive { file, inner } = locate(&inside) else { panic!() };
        assert_eq!((fs::show(&file), inner), ("ssh://nas/x/a.zip".into(), "d".into()));
    }
}
