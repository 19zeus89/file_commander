//! The folders of a drive as a tree. A branch is read when it is opened, so nobody
//! goes through the whole drive, and a link that leads back up cannot lead in circles.

use crate::config::Settings;
use crate::entry::{Entry, Kind};
use crate::network::{self, Place};
use crate::sort::{self, Sort};
use crate::{fs, ops, ssh, tr};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The folders in the folders that have been read.
type Known = HashMap<PathBuf, Arc<Vec<Entry>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    Closed,
    Open,
    /// Nobody can open it: there are no folders in it.
    Leaf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub depth: usize,
    pub branch: Branch,
}

#[derive(Default)]
pub struct Tree {
    root: PathBuf,
    known: Known,
    open: HashSet<PathBuf>,
    /// These are being read.
    wanted: Vec<PathBuf>,
    /// For every row that is shown.
    nodes: Vec<Node>,
    /// Why a branch has not been opened.
    trouble: Option<String>,
}

/// What a thread needs to read a part of the tree.
#[derive(Clone, Default)]
pub struct Wish {
    known: Known,
    /// Read again even if they are known.
    again: Vec<PathBuf>,
    /// These are open afterwards.
    open: Vec<PathBuf>,
    /// If the folder has been deleted, the one above it is shown.
    near: bool,
}

impl Wish {
    pub fn near(self, near: bool) -> Wish {
        Wish { near, ..self }
    }

    /// The folder is read again and is open afterwards.
    pub fn look_into(&mut self, dir: &Path) {
        self.again.push(dir.to_path_buf());
        self.open.push(dir.to_path_buf());
    }
}

/// What it has read.
pub struct Grown {
    /// The folder that is to be shown, written as the disk writes it.
    pub at: PathBuf,
    /// The folders above it.
    way: Vec<PathBuf>,
    known: Known,
    read: Vec<PathBuf>,
    open: Vec<PathBuf>,
    trouble: Option<String>,
}

fn under(path: &Path, dir: &Path) -> bool {
    fs::ancestors(path).any(|a| a == dir)
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || cfg!(windows) && !fs::is_remote(a) && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// From the root of the drive down to the folder.
fn way_to(at: &Path) -> Vec<PathBuf> {
    // All computers of the network are a tree only for somebody who is there.
    let of_all = |p: &&Path| *p != at && network::place(p) == Some(Place::Everything);
    let mut way: Vec<PathBuf> = fs::ancestors(at).take_while(|p| !of_all(p)).map(Path::to_path_buf).collect();
    way.reverse();
    way
}

/// Whether a link leads to a folder that it lies in: then there is no end to it.
fn leads_up(dir: &Path) -> bool {
    let is_link = || std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink());
    if fs::is_remote(dir) || network::contains(dir) || !is_link() {
        return false;
    }
    match (std::fs::canonicalize(dir), dir.parent().map(std::fs::canonicalize)) {
        (Ok(target), Some(Ok(place))) => place.starts_with(target),
        _ => false,
    }
}

fn folders(dir: &Path, cancel: &AtomicBool) -> io::Result<Vec<Entry>> {
    if leads_up(dir) {
        return Err(io::Error::other(tr("The link leads to a folder that it lies in")));
    }
    let mut out = Vec::new();
    for item in fs::read_dir(dir)? {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let item = item?;
        let Ok(meta) = item.metadata() else { continue };
        let kind = meta.file_type();
        if kind.is_dir() || kind.is_symlink() {
            out.extend(Some(Entry::from_item(&item, &meta, None)).filter(Entry::is_dir));
        }
    }
    Ok(out)
}

/// Reads all that is needed to show the folder, and what the wish names.
pub fn read(at: &Path, wish: Wish, cancel: &AtomicBool) -> io::Result<Grown> {
    let Wish { mut known, again, open, near } = wish;
    let gone = |p: &Path| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    let at = match near {
        true => fs::ancestors(at).find(|p| !gone(p)).unwrap_or(at),
        false => at,
    };
    let way = way_to(at);
    let mut out =
        Grown { at: way[0].clone(), way: Vec::new(), known: Known::new(), read: Vec::new(), open, trouble: None };
    for next in &way[1..] {
        let here = out.at.clone();
        let find = |list: &[Entry]| list.iter().find(|e| same(&e.path, next)).map(|e| e.path.clone());
        let old = known.get(&here).filter(|_| !again.contains(&here)).and_then(|l| find(l));
        out.at = match old {
            Some(path) => path,
            None => {
                let (mut list, refused) = match folders(&here, cancel) {
                    Ok(list) => (list, None),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted || ssh::problem(&e).is_some() => return Err(e),
                    // The way may lead through a folder that must not be listed.
                    Err(e) => (Vec::new(), Some(e)),
                };
                let path = match find(&list) {
                    Some(path) => path,
                    None => match fs::metadata(next) {
                        Ok(m) if m.is_dir() => {
                            list.push(Entry::from_path(next)?);
                            next.clone()
                        }
                        Ok(_) => return Err(refused.unwrap_or_else(|| io::ErrorKind::NotADirectory.into())),
                        Err(e) => return Err(refused.unwrap_or(e)),
                    },
                };
                known.insert(here.clone(), Arc::new(list));
                out.read.push(here.clone());
                path
            }
        };
        out.way.push(here);
    }
    if way.len() == 1 {
        // A drive is shown with what is on it.
        known.insert(out.at.clone(), Arc::new(folders(&out.at, cancel)?));
        out.read.push(out.at.clone());
        out.way.push(out.at.clone());
    }
    for dir in again {
        if out.read.contains(&dir) {
            continue;
        }
        match folders(&dir, cancel) {
            Ok(list) => {
                known.insert(dir.clone(), Arc::new(list));
                out.read.push(dir);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(e) => {
                known.remove(&dir);
                if e.kind() != io::ErrorKind::NotFound {
                    out.trouble = Some(format!("{}\n{}", fs::show(&dir), ops::describe(&e)));
                }
            }
        }
    }
    out.known = known;
    Ok(out)
}

impl Tree {
    /// To go to a folder.
    pub fn wish(&self) -> Wish {
        Wish { known: self.known.clone(), again: self.wanted.clone(), open: self.wanted.clone(), near: false }
    }

    /// To read everything again that is shown.
    pub fn wish_again(&self) -> Wish {
        let again = self.open.iter().chain(&self.wanted).cloned().collect();
        Wish { known: self.known.clone(), again, open: self.wanted.clone(), near: false }
    }

    /// The branch shows up when it has been read. Those in it that were open before
    /// will be open again.
    pub fn open(&mut self, dir: &Path) {
        let inside: Vec<PathBuf> = self.open.iter().filter(|o| under(o, dir) && *o != dir).cloned().collect();
        self.wanted.extend(inside);
        self.wanted.push(dir.to_path_buf());
    }

    pub fn close(&mut self, dir: &Path) {
        self.open.remove(dir);
        self.wanted.retain(|w| w != dir);
    }

    /// `show` opens the way to the folder.
    pub fn take(&mut self, g: Grown, show: bool) {
        let root = g.way.first().unwrap_or(&g.at);
        if self.root != *root {
            *self = Tree { root: root.clone(), ..Default::default() };
        }
        self.known = g.known;
        self.wanted.clear();
        for dir in g.open {
            if g.read.contains(&dir) {
                self.open.insert(dir);
            }
        }
        if show {
            self.open.extend(g.way);
        }
        self.open.retain(|dir| self.known.contains_key(dir));
        self.trouble = g.trouble;
    }

    pub fn trouble(&mut self) -> Option<String> {
        self.trouble.take()
    }

    pub fn node(&self, row: usize) -> Option<Node> {
        self.nodes.get(row).copied()
    }

    /// The folders whose contents can be seen.
    pub fn shown(&self) -> Vec<PathBuf> {
        let open = |p: &&PathBuf| fs::ancestors(p).all(|a| self.open.contains(a) || !under(a, &self.root));
        self.open.iter().filter(open).cloned().collect()
    }

    /// The rows; the way to the folder `at` is there even if it is hidden.
    pub fn rows(&mut self, at: &Path, set: &Settings) -> Vec<Entry> {
        self.nodes.clear();
        if !self.known.contains_key(&self.root) {
            return Vec::new();
        }
        // Nothing can be done with the root itself, as with "..".
        let mut out = vec![Entry { name: fs::label(&self.root), ..Entry::parent(self.root.clone()) }];
        let mut nodes = vec![Node { depth: 0, branch: Branch::Closed }];
        let way: HashSet<&Path> = fs::ancestors(at).collect();
        self.grow(0, &way, set, &mut out, &mut nodes);
        self.nodes = nodes;
        out
    }

    fn grow(&self, row: usize, way: &HashSet<&Path>, set: &Settings, out: &mut Vec<Entry>, nodes: &mut Vec<Node>) {
        let dir = out[row].path.clone();
        let Some(all) = self.known.get(&dir) else { return };
        let mut list: Vec<&Entry> = all.iter().filter(|e| set.shows(e) || way.contains(&*e.path)).collect();
        if list.is_empty() {
            nodes[row].branch = Branch::Leaf;
            return;
        }
        if !self.open.contains(&dir) {
            return;
        }
        nodes[row].branch = Branch::Open;
        let options = set.sort_options();
        list.sort_by(|a, b| sort::compare(a, b, Sort::default(), options));
        let depth = nodes[row].depth + 1;
        for e in list {
            debug_assert!(matches!(e.kind, Kind::Dir | Kind::LinkDir));
            out.push(e.clone());
            nodes.push(Node { depth, branch: Branch::Closed });
            self.grow(out.len() - 1, way, set, out, nodes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::Tab;
    use crate::vfs::Location;

    fn set() -> Settings {
        Settings::default()
    }

    fn run(t: &mut Tab, l: crate::panel::Load) {
        t.finish(l.run(), &set()).unwrap();
    }

    /// The names with the depth below the given folder.
    fn names(t: &Tab, dir: &Path) -> Vec<String> {
        let base = t.entries.iter().position(|e| e.path == dir).unwrap();
        let depth = t.node(base).unwrap().depth;
        let inside = (base + 1..t.rows.len()).take_while(|&i| t.node(i).unwrap().depth > depth);
        inside.map(|i| format!("{}{}", " ".repeat(t.node(i).unwrap().depth - depth - 1), t.entries[i].name)).collect()
    }

    fn row(t: &Tab, dir: &Path) -> usize {
        t.entries.iter().position(|e| e.path == dir).unwrap()
    }

    fn here(t: &Tab) -> PathBuf {
        t.location.work_dir()
    }

    fn grown() -> (tempfile::TempDir, PathBuf, Tab) {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        // Without the strange beginning of Windows.
        let dir = PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\"));
        for d in ["a/one/deep", "a/two", "b", ".dot"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("file.txt"), "x").unwrap();
        let mut tab = Tab::new(Location::Local(dir.join("a")));
        let l = tab.refresh();
        run(&mut tab, l);
        let l = tab.toggle_tree();
        run(&mut tab, l);
        (t, dir, tab)
    }

    #[test]
    fn branches() {
        let (_guard, dir, mut t) = grown();
        assert!(t.is_tree() && here(&t) == dir.join("a"));
        // Only what is on the way has been read; the names of files are not there.
        assert_eq!(names(&t, &dir), ["a", "b"]);
        assert_eq!(t.node(0).unwrap(), Node { depth: 0, branch: Branch::Open });
        assert_eq!(t.node(t.cursor).unwrap().branch, Branch::Closed);

        let l = t.deeper(t.cursor).unwrap();
        run(&mut t, l);
        assert_eq!(names(&t, &dir), ["a", " one", " two", "b"]);
        // The next step goes to the first folder of the branch.
        assert!(t.deeper(t.cursor).is_none());
        assert_eq!(here(&t), dir.join("a/one"));
        // A folder without folders says so when somebody has looked.
        t.cursor = row(&t, &dir.join("b"));
        let l = t.deeper(t.cursor).unwrap();
        run(&mut t, l);
        assert_eq!(t.node(t.cursor).unwrap().branch, Branch::Leaf);
        assert!(t.deeper(t.cursor).is_none());

        // Closing the branch of the chosen folder chooses the branch.
        t.cursor = row(&t, &dir.join("a/two"));
        t.settle();
        t.fold(row(&t, &dir.join("a")), &set());
        assert_eq!((names(&t, &dir), here(&t)), (vec!["a".to_string(), "b".into()], dir.join("a")));
        // The left arrow goes up one by one.
        t.back(t.cursor, &set());
        assert_eq!(here(&t), dir);
        t.back(t.cursor, &set());
        assert_eq!(t.node(t.cursor).unwrap().branch, Branch::Closed);

        // Marks have no sense here.
        t.select_all(true);
        t.toggle(t.cursor);
        assert!(!t.has_selection());
    }

    #[test]
    fn branches_within_stay_open() {
        let (_guard, dir, mut t) = grown();
        for d in ["a", "a/one"] {
            let l = t.deeper(row(&t, &dir.join(d))).unwrap();
            run(&mut t, l);
        }
        let all = ["a", " one", "  deep", " two", "b"];
        assert_eq!(names(&t, &dir), all);
        t.fold(row(&t, &dir.join("a")), &set());
        // Two at once: the first answer comes too late, but is not forgotten.
        let first = t.deeper(row(&t, &dir.join("a"))).unwrap();
        let second = t.deeper(row(&t, &dir.join("b"))).unwrap();
        run(&mut t, first);
        run(&mut t, second);
        assert_eq!(names(&t, &dir), all);
        assert_eq!(t.node(row(&t, &dir.join("b"))).unwrap().branch, Branch::Leaf);
    }

    #[test]
    fn changes_from_outside() {
        let (_guard, dir, mut t) = grown();
        let l = t.deeper(t.cursor).unwrap();
        run(&mut t, l);
        t.cursor = row(&t, &dir.join("a/two"));
        t.settle();
        std::fs::create_dir(dir.join("a/new")).unwrap();
        std::fs::remove_dir(dir.join("a/two")).unwrap();
        let l = t.refresh();
        run(&mut t, l);
        assert_eq!(names(&t, &dir), ["a", " new", " one", "b"]);
        // The nearest folder that is still there.
        assert_eq!(here(&t), dir.join("a"));
        // The cursor may have moved on while the folders were read.
        let l = t.refresh();
        t.cursor = row(&t, &dir.join("b"));
        t.settle();
        run(&mut t, l);
        assert_eq!(here(&t), dir.join("b"));
        // A new folder is seen in the branch that was closed.
        std::fs::create_dir(dir.join("b/fresh")).unwrap();
        let mut l = t.refresh();
        l.focus_on("fresh".into());
        run(&mut t, l);
        assert_eq!((names(&t, &dir.join("b")), here(&t)), (vec!["fresh".to_string()], dir.join("b")));
        // A renamed one keeps the cursor.
        std::fs::rename(dir.join("b"), dir.join("c")).unwrap();
        let mut l = t.refresh();
        l.focus_on("c".into());
        run(&mut t, l);
        assert_eq!(here(&t), dir.join("c"));
    }

    #[test]
    fn steps_and_the_way_back() {
        let (_guard, dir, mut t) = grown();
        // Looking around is not a step, choosing a folder is one.
        t.cursor = row(&t, &dir.join("b"));
        t.settle();
        assert!(!t.can_travel(-1));
        t.commit();
        t.commit();
        assert!(t.can_travel(-1));
        let l = t.travel(-1).unwrap();
        run(&mut t, l);
        assert!(t.is_tree() && here(&t) == dir.join("a") && t.can_travel(1));
        let l = t.begin(Location::Local(dir.join("a/one/deep")), None);
        run(&mut t, l);
        assert_eq!(names(&t, &dir), ["a", " one", "  deep", " two", "b"]);
        // The files of the folder in the same tab.
        t.cursor = row(&t, &dir);
        let l = t.toggle_tree();
        run(&mut t, l);
        assert!(!t.is_tree() && here(&t) == dir);
        assert!(t.entries.iter().any(|e| e.name == "file.txt"));
        let l = t.travel(-1).unwrap();
        run(&mut t, l);
        assert_eq!(here(&t), dir.join("a/one/deep"));
    }

    #[test]
    fn a_folder_that_is_away() {
        let (_guard, dir, mut t) = grown();
        let away = dir.join("a/away");
        let l = t.begin(Location::Local(away.clone()), None);
        assert!(t.finish(l.run(), &set()).is_err());
        assert!(t.is_tree() && here(&t) == dir.join("a"));
        // As after a start of the program.
        let saved = crate::config::SavedPanel {
            tabs: vec![crate::config::SavedTab { path: away.clone(), tree: true, ..Default::default() }],
            ..Default::default()
        };
        let mut p = crate::panel::Panel::restore(&saved, Default::default(), dir.clone());
        let t = p.tab_mut();
        let l = t.refresh();
        let e = t.finish(l.run(), &set()).unwrap_err();
        t.lose(e.to_string());
        assert!(t.rows.is_empty() && here(t) == away);
        t.arrange(&set());
        assert!(t.rows.is_empty() && here(t) == away);
        std::fs::create_dir(&away).unwrap();
        let l = t.refresh();
        run(t, l);
        assert!(t.is_tree() && here(t) == away && t.problem().is_none());
        assert!(p.save().tabs[0].tree);
    }

    #[test]
    fn hidden_folders_on_the_way() {
        let (_guard, dir, mut t) = grown();
        let l = t.begin(Location::Local(dir.join(".dot")), None);
        run(&mut t, l);
        assert_eq!(names(&t, &dir), [".dot", "a", "b"]);
        let l = t.begin(Location::Local(dir.join("b")), None);
        run(&mut t, l);
        assert_eq!(names(&t, &dir), ["a", "b"]);
    }

    #[test]
    fn a_link_that_leads_up() {
        let (_guard, dir, mut t) = grown();
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("a").join("loop"))
            .arg(&dir)
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&dir, dir.join("a/loop")).is_ok();
        assert!(made);
        let l = t.deeper(t.cursor).unwrap();
        run(&mut t, l);
        assert_eq!(names(&t, &dir), ["a", " loop", " one", " two", "b"]);
        let at = row(&t, &dir.join("a/loop"));
        let l = t.deeper(at).unwrap();
        run(&mut t, l);
        assert!(t.trouble().unwrap().contains("loop"));
        assert_eq!(t.node(at).unwrap().branch, Branch::Closed);
        assert_eq!(names(&t, &dir).len(), 5);
        // A link to another place is a usual folder.
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("a/one"), dir.join("b/side")).unwrap();
        #[cfg(windows)]
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([dir.join("b").join("side"), dir.join("a").join("one")])
            .output()
            .unwrap();
        for d in ["b", "b/side"] {
            let l = t.deeper(row(&t, &dir.join(d))).unwrap();
            run(&mut t, l);
        }
        assert_eq!(names(&t, &dir.join("b")), ["side", " deep"]);
    }
}
