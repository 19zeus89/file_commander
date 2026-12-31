//! Links inside of folders that get another place. A link keeps the address of what
//! it leads to, so after `L\box` has become `R\box` the link `R\box\alias` would
//! still lead to `L\box\data`. Here it is found out which links lead to something
//! that goes with them, and later they get the new address.
//!
//! Only the address in the link itself counts: if it leads to another link, that one
//! stays between them. Nothing here goes through a link.

use crate::fs;
use crate::fsutil;
use crate::ops::Cancelled;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

/// Something that gets another place: where it is and where it will be.
pub type Root = (PathBuf, PathBuf);

/// All links in the folder, or the link itself.
pub fn find(
    top: &Path,
    found: &mut Vec<PathBuf>,
    check: &mut dyn FnMut(&Path) -> Result<(), Cancelled>,
) -> Result<(), Cancelled> {
    let Ok(meta) = fs::symlink_metadata(top) else { return Ok(()) };
    if meta.file_type().is_symlink() {
        found.push(top.to_path_buf());
    }
    let mut dirs = Vec::new();
    if meta.is_dir() && !meta.file_type().is_symlink() {
        dirs.push(top.to_path_buf());
    }
    while let Some(dir) = dirs.pop() {
        check(&dir)?;
        let Ok(items) = fs::read_dir(&dir) else { continue };
        for i in items.flatten() {
            // Known from the list, no file is opened for it.
            let Ok(meta) = i.metadata() else { continue };
            if meta.file_type().is_symlink() {
                found.push(i.path());
            } else if meta.is_dir() {
                dirs.push(i.path());
            }
        }
    }
    Ok(())
}

/// Two names of one thing are equal here, even if the letters are not.
fn key(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) if !cfg!(target_os = "linux") && !fs::is_remote(path) => s.to_lowercase().into(),
        _ => path.to_path_buf(),
    }
}

/// Without `.` and `..`; the disk is not asked.
fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some() => drop(out.pop()),
            Component::ParentDir if out.has_root() => {}
            c => out.push(c),
        }
    }
    out
}

/// What follows after `dir`, empty for the folder itself. Whole names are compared:
/// `box2` is not in `box`.
pub fn under(path: &Path, dir: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    let same = |a: &OsStr, b: &OsStr| a == b || key(Path::new(a)) == key(Path::new(b));
    for d in dir.components() {
        if !same(rest.next()?.as_os_str(), d.as_os_str()) {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

/// `join` with an empty path would add a separator.
fn at(dir: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { dir.to_path_buf() } else { dir.join(rest) }
}

/// The address in the link as a full path, and the text if that is a relative one.
fn address(link: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let to = fs::read_link(link).ok()?;
    if fs::is_remote(link) {
        // What a relative one means only the other computer knows.
        return fs::is_remote(&to).then_some((to, None));
    }
    if to.is_absolute() {
        return Some((clean(&to), None));
    }
    Some((clean(&link.parent()?.join(&to)), Some(to)))
}

/// The folder where it really is, and the name: a link stays itself.
fn real(path: &Path) -> Option<PathBuf> {
    let (dir, name) = (fs::parent(path)?, path.file_name()?);
    Some(fsutil::real_place(dir).ok()?.join(name))
}

/// `None` between different drives.
fn relative(to: &Path, dir: &Path) -> Option<PathBuf> {
    let up = dir.ancestors().position(|a| under(to, a).is_some())?;
    let rest = under(to, dir.ancestors().nth(up)?)?;
    let mut out: PathBuf = std::iter::repeat_n("..", up).collect();
    out.push(rest);
    Some(if out.as_os_str().is_empty() { ".".into() } else { out })
}

struct Link {
    path: PathBuf,
    /// The address before anything has changed.
    target: PathBuf,
    /// As it is written in the link, if it is a relative one.
    relative: Option<PathBuf>,
    inner: Option<Inner>,
}

/// The link leads to something that goes with it.
struct Inner {
    /// The part of the address that exists by itself. After it comes another link,
    /// whose own address decides about the `rest`.
    anchor: PathBuf,
    rest: PathBuf,
    /// Where the address will be if everything goes as planned.
    planned: PathBuf,
}

/// An example for a question.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub link: PathBuf,
    pub target: PathBuf,
    pub new_link: PathBuf,
    pub new_target: PathBuf,
}

/// What has not become as it should.
pub enum Trouble {
    /// The new link still leads to the old address.
    Failed { link: PathBuf, target: PathBuf, error: io::Error },
    /// It leads there because the target has stayed.
    LeftBehind { link: PathBuf, target: PathBuf },
    /// The link has stayed, and there is nothing at its address any more.
    Orphan { link: PathBuf, target: PathBuf },
}

/// Made before anything changes.
#[derive(Default)]
pub struct Plan {
    links: Vec<Link>,
    roots: Vec<Root>,
    /// What [`Plan::place`] is asked to remember.
    watched: HashSet<PathBuf>,
    placed: Mutex<HashMap<PathBuf, PathBuf>>,
    /// Links that lead out of the folders.
    pub outside: usize,
    /// The other side has the same things already, so not all of them are placed.
    pub mirror: bool,
}

impl Plan {
    pub fn new(links: Vec<PathBuf>, roots: Vec<Root>) -> Plan {
        let mut plan = Plan { roots, ..Default::default() };
        if links.is_empty() {
            return plan;
        }
        let real_roots: Vec<Option<PathBuf>> = plan.roots.iter().map(|r| real(&r.0)).collect();
        for path in links {
            let Some((target, relative)) = address(&path) else { continue };
            // A link that is broken stays as it is. Its text may be all that is left.
            if matches!(fs::symlink_metadata(&target), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                continue;
            }
            let inner = plan.inner(&path, &target, &real_roots);
            match &inner {
                Some(i) => drop(plan.watched.insert(key(&i.anchor))),
                None => plan.outside += 1,
            }
            if inner.is_some() || relative.is_some() {
                plan.watched.insert(key(&path));
                plan.links.push(Link { path, target, relative, inner });
            }
        }
        plan
    }

    fn inner(&self, link: &Path, target: &Path, real_roots: &[Option<PathBuf>]) -> Option<Inner> {
        // Several sources may contain it; the one with the link comes first.
        let mut order: Vec<usize> = (0..self.roots.len()).collect();
        order.sort_by_key(|i| under(link, &self.roots[*i].0).is_none());
        let direct = order.iter().find_map(|i| under(target, &self.roots[*i].0).map(|rest| (*i, rest)));
        // One folder may be reached by several paths.
        let (i, rest) = direct.or_else(|| {
            let target = real(target)?;
            order.iter().find_map(|i| under(&target, real_roots[*i].as_ref()?).map(|rest| (*i, rest)))
        })?;
        let (from, to) = &self.roots[i];
        let mut anchor = from.clone();
        let mut parts = rest.components();
        while !fsutil::is_link(&anchor) {
            match parts.next() {
                Some(p) => anchor.push(p),
                None => break,
            }
        }
        // Through itself it leads nowhere.
        if key(&anchor) == key(link) {
            return None;
        }
        Some(Inner { anchor, rest: parts.as_path().into(), planned: at(to, &rest) })
    }

    /// The links that need another address, because what they lead to goes with
    /// them. A relative address may be right in the new place as it is.
    fn affected(&self) -> impl Iterator<Item = &Link> {
        self.links.iter().filter(|l| l.inner.is_some() && self.changes(l))
    }

    fn changes(&self, l: &Link) -> bool {
        let Some(link) = self.planned(&l.path) else { return false };
        let wanted = l.inner.as_ref().map_or(&l.target, |i| &i.planned);
        let then = match (&l.relative, link.parent()) {
            (Some(text), Some(dir)) => clean(&dir.join(text)),
            _ => l.target.clone(),
        };
        key(&then) != key(wanted)
    }

    pub fn count(&self) -> usize {
        self.affected().count()
    }

    pub fn sample(&self) -> Option<Sample> {
        self.affected().find_map(|l| {
            Some(Sample {
                link: l.path.clone(),
                target: l.target.clone(),
                new_link: self.planned(&l.path)?,
                new_target: l.inner.as_ref()?.planned.clone(),
            })
        })
    }

    fn planned(&self, path: &Path) -> Option<PathBuf> {
        self.roots.iter().find_map(|(from, to)| under(path, from).map(|rest| at(to, &rest)))
    }

    /// Tries whether such links can be made in the folder. Otherwise the links would
    /// be lost only when everything else has got its new place. `all`: those too that
    /// keep their address.
    pub fn rehearse(&self, dir: &Path, all: bool) -> Result<(), (PathBuf, PathBuf, io::Error)> {
        let mut kinds = HashSet::new();
        for l in self.links.iter().filter(|l| all && l.inner.is_some() || self.changes(l)) {
            if kinds.insert((fsutil::is_junction(&l.path), fs::is_dir(&l.path))) {
                let new = fsutil::aside(&dir.join("x"));
                let made = fsutil::copy_link(&l.path, &new).and_then(|()| fsutil::remove_file(&new));
                #[cfg(test)]
                let made = made.and_then(|()| fsutil::tests::may_link(dir));
                made.map_err(|e| (l.path.clone(), l.target.clone(), e))?;
            }
        }
        Ok(())
    }

    /// Something from `from` is at `to` now.
    pub fn place(&self, from: &Path, to: &Path) {
        if !self.watched.is_empty() && self.watched.contains(&key(from)) {
            self.placed().insert(key(from), to.to_path_buf());
        }
    }

    /// The same with all that is in it.
    pub fn place_all(&self, from: &Path, to: &Path) {
        let mut placed = self.placed();
        let paths = self.links.iter().flat_map(|l| [Some(&l.path), l.inner.as_ref().map(|i| &i.anchor)]);
        for path in paths.flatten() {
            if let Some(rest) = under(path, from) {
                placed.insert(key(path), at(to, &rest));
            }
        }
    }

    fn placed(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, PathBuf>> {
        self.placed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where the target of a link is now, `None` if it has stayed.
    fn now(&self, inner: &Inner) -> Option<PathBuf> {
        let placed = self.placed().get(&key(&inner.anchor)).cloned();
        let same = || {
            let to = self.planned(&inner.anchor)?;
            let kind = |p: &Path| fs::symlink_metadata(p).ok().map(|m| (m.is_dir(), m.file_type().is_symlink()));
            (kind(&to)? == kind(&inner.anchor)?).then_some(to)
        };
        placed.or_else(|| if self.mirror { same() } else { None }).map(|p| at(&p, &inner.rest))
    }

    /// Gives the links their new addresses. The data is in its place already. With
    /// `keep` full addresses go on leading to the originals.
    pub fn finish(&self, moving: bool, keep: bool) -> Vec<Trouble> {
        let mut out = Vec::new();
        for l in &self.links {
            let Some(link) = self.placed().get(&key(&l.path)).cloned() else {
                let gone = moving && l.inner.as_ref().is_some_and(|i| self.now(i).is_some());
                if gone && fsutil::is_link(&l.path) && fs::symlink_metadata(&l.target).is_err() {
                    out.push(Trouble::Orphan { link: l.path.clone(), target: l.target.clone() });
                }
                continue;
            };
            // Something else may be there: the contents instead of the link.
            let Some((current, _)) = address(&link) else { continue };
            let keep = keep && l.relative.is_none();
            let new = if keep { None } else { l.inner.as_ref().and_then(|i| self.now(i)) };
            let left = !keep && l.inner.is_some() && new.is_none();
            let wanted = new.unwrap_or_else(|| l.target.clone());
            if key(&current) != key(&wanted) {
                if let Err(error) = point(&link, &wanted, l.relative.is_some()) {
                    out.push(Trouble::Failed { link, target: current, error });
                    continue;
                }
            }
            if left {
                out.push(Trouble::LeftBehind { link, target: wanted });
            }
        }
        out
    }
}

/// A relative link gets a relative address again.
fn point(link: &Path, to: &Path, relative_one: bool) -> io::Result<()> {
    // The folder of the link may be reached by a longer or a shorter way.
    let text = match link.parent().filter(|_| relative_one) {
        Some(dir) => relative(to, dir).ok_or(io::ErrorKind::CrossesDevices)?,
        None => to.to_path_buf(),
    };
    fsutil::point(link, &text)?;
    let there = |p: &Path| fsutil::real_place(p).ok();
    // A link in the chain may be broken. That is not the fault of this one.
    if address(link).map(|a| key(&a.0)) == Some(key(to)) || there(link).is_some_and(|p| Some(p) == there(to)) {
        return Ok(());
    }
    Err(io::Error::other(crate::tr("The link has another address than it should")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_by_whole_names() {
        let p = Path::new;
        assert_eq!(under(p("a/box/data"), p("a/box")), Some("data".into()));
        assert_eq!(under(p("a/box"), p("a/box")), Some("".into()));
        assert_eq!(under(p("a/box2/data"), p("a/box")), None);
        assert_eq!(under(p("a"), p("a/box")), None);
        assert_eq!(under(p("A/Box/Data"), p("a/box")).is_some(), !cfg!(target_os = "linux"));
        assert_eq!(clean(p("a/./b/../c")), p("a/c"));
        assert_eq!(relative(p("/x/lib"), p("/x/r/box")), Some("../../lib".into()));
        assert_eq!(relative(p("/x/r/box/data"), p("/x/r/box")), Some("data".into()));
        assert_eq!(relative(p("/x/r"), p("/x/r")), Some(".".into()));
        #[cfg(windows)]
        assert_eq!(relative(p(r"C:\lib"), p(r"D:\box")), None);
        #[cfg(windows)]
        assert_eq!(clean(p(r"C:\..\a")), p(r"C:\a"));
    }
}
