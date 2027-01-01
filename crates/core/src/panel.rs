//! State of a file panel: tabs, cursor, selection, history. Loading is split
//! into [`Tab::begin`], [`Load::run`] (any thread) and [`Tab::finish`].

use crate::config::{SavedPanel, SavedTab, Settings, ViewMode};
use crate::entry::Entry;
use crate::kinds::FileKind;
use crate::mask::MaskList;
use crate::sort::{self, Sort, SortKey};
use crate::tree::{self, Branch, Grown, Node, Tree, Wish};
use crate::vfs::{self, Location};
use crate::{fs, tr};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

pub struct Tab {
    pub location: Location,
    pub entries: Vec<Entry>,
    /// Visible rows as indices into `entries`.
    pub rows: Vec<usize>,
    pub cursor: usize,
    pub sort: Sort,
    pub filter: String,
    pub flat: bool,
    /// Only the marked files are shown.
    pub only_marked: bool,
    /// Only files of this kind are shown.
    pub kind: Option<FileKind>,
    /// Then the rows are folders of the drive and the one under the cursor is the
    /// folder of the tab.
    tree: Option<Tree>,
    /// The directory cannot be changed; navigation opens a new tab.
    pub locked: bool,
    history: Vec<Location>,
    position: usize,
    /// The way to another place.
    pending: u64,
    cancel: Arc<AtomicBool>,
    /// A refresh has its own number: it comes at any time, and a folder of the network
    /// that takes long to open must not be forgotten because of it.
    renewal: u64,
    renewal_cancel: Arc<AtomicBool>,
    loaded: bool,
    /// Why the folder cannot be shown. It stays the folder of this tab until the user
    /// chooses another one.
    problem: Option<String>,
    stored_selection: HashSet<String>,
}

impl Drop for Tab {
    /// Nobody waits for the answer any more.
    fn drop(&mut self) {
        self.renewal_cancel.store(true, Ordering::Relaxed);
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A request to read a location.
#[derive(Clone)]
pub struct Load {
    id: u64,
    pub location: Location,
    flat: bool,
    focus: Option<String>,
    refresh: bool,
    history: Option<usize>,
    /// The folder was missing, so it may be something else now.
    again: bool,
    /// Folders for the tree instead of files.
    tree: Option<Wish>,
    cancel: Arc<AtomicBool>,
}

pub struct Loaded {
    load: Load,
    result: io::Result<Found>,
    near: Option<Location>,
}

enum Found {
    Files(Vec<Entry>),
    Folders(Grown),
}

impl Load {
    pub fn run(mut self) -> Loaded {
        if let (true, Location::Local(dir)) = (self.again, &self.location) {
            self.location = vfs::remembered(dir);
        }
        let result = match (self.tree.take(), &self.location) {
            (Some(wish), Location::Local(dir)) => tree::read(dir, wish, &self.cancel).map(|g| {
                self.location = Location::Local(g.at.clone());
                Found::Folders(g)
            }),
            _ => vfs::list(&self.location, self.flat, &self.cancel).map(Found::Files),
        };
        let dir = self.location.work_dir();
        let failed = result.is_err() && !self.cancel.load(Ordering::Relaxed) && !fs::is_remote(&dir);
        let near = failed.then(|| vfs::nearest(&dir));
        Loaded { load: self, result, near }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// Puts the cursor on this file when a refresh is done.
    pub fn focus_on(&mut self, name: String) {
        self.focus = Some(name);
        // Something new may be in a branch that is still closed.
        if let (Some(wish), Location::Local(dir)) = (&mut self.tree, &self.location) {
            wish.look_into(dir);
        }
    }
}

impl Loaded {
    pub fn id(&self) -> u64 {
        self.load.id
    }

    pub fn location(&self) -> &Location {
        &self.load.location
    }

    /// After an error: the nearest folder that there is, see [`vfs::nearest`].
    pub fn near(&self) -> Option<Location> {
        self.near.clone()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub files: usize,
    pub dirs: usize,
    pub size: u64,
    pub sel_files: usize,
    pub sel_dirs: usize,
    pub sel_size: u64,
}

static NEXT: AtomicU64 = AtomicU64::new(1);

impl Tab {
    pub fn new(location: Location) -> Tab {
        Tab {
            history: vec![location.clone()],
            location,
            entries: Vec::new(),
            rows: Vec::new(),
            cursor: 0,
            sort: Sort::default(),
            filter: String::new(),
            flat: false,
            only_marked: false,
            kind: None,
            tree: None,
            locked: false,
            position: 0,
            pending: 0,
            cancel: Arc::default(),
            renewal: 0,
            renewal_cancel: Arc::default(),
            loaded: false,
            problem: None,
            stored_selection: HashSet::new(),
        }
    }

    fn load(&mut self, location: Location) -> Load {
        // A newer request makes the previous one useless.
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.pending = NEXT.fetch_add(1, Ordering::Relaxed);
        Load {
            id: self.pending,
            location,
            flat: false,
            focus: None,
            refresh: false,
            history: None,
            again: false,
            tree: None,
            cancel: self.cancel.clone(),
        }
    }

    /// Goes to another location; `focus` is the name to put the cursor on.
    pub fn begin(&mut self, location: Location, focus: Option<String>) -> Load {
        let tree = self.tree.as_ref().map(Tree::wish);
        Load { focus, tree, ..self.load(location) }
    }

    pub fn refresh(&mut self) -> Load {
        self.settle();
        let (flat, again) = (self.flat, self.problem.is_some());
        let tree = self.tree.as_ref().map(|t| t.wish_again().near(self.loaded));
        self.renewal_cancel.store(true, Ordering::Relaxed);
        self.renewal_cancel = Arc::default();
        self.renewal = NEXT.fetch_add(1, Ordering::Relaxed);
        Load {
            id: self.renewal,
            location: self.location.clone(),
            flat,
            focus: None,
            refresh: true,
            history: None,
            again,
            tree,
            cancel: self.renewal_cancel.clone(),
        }
    }

    /// The folders of the drive instead of the files, and back.
    pub fn toggle_tree(&mut self) -> Load {
        self.settle();
        let tree = self.tree.is_none().then(Wish::default);
        let place = match &tree {
            Some(_) => Location::Local(self.location.work_dir()),
            None => self.location.clone(),
        };
        Load { tree, ..self.load(place) }
    }

    pub fn toggle_flat(&mut self) -> Load {
        self.settle();
        let flat = !self.flat;
        Load { flat, ..self.load(self.location.clone()) }
    }

    pub fn parent(&mut self) -> Option<Load> {
        let (up, name) = self.location.parent()?;
        Some(self.begin(up, Some(name)))
    }

    /// Moves through the history by `step` (-1 back, 1 forward).
    pub fn travel(&mut self, step: isize) -> Option<Load> {
        let to = self.position.checked_add_signed(step)?;
        let location = self.history.get(to)?.clone();
        let tree = self.tree.as_ref().map(Tree::wish);
        Some(Load { history: Some(to), tree, ..self.load(location) })
    }

    pub fn is_tree(&self) -> bool {
        self.tree.is_some()
    }

    /// A program without the tree shows the files instead. Nothing has been read yet.
    pub fn without_tree(&mut self) {
        self.tree = None;
    }

    pub fn node(&self, row: usize) -> Option<Node> {
        self.tree.as_ref()?.node(row)
    }

    /// Why a branch could not be opened, once.
    pub fn trouble(&mut self) -> Option<String> {
        self.tree.as_mut()?.trouble()
    }

    /// In the tree the folder under the cursor is the folder of the tab.
    pub fn settle(&mut self) {
        if let (Some(_), Some(e)) = (&self.tree, self.current()) {
            if !matches!(&self.location, Location::Local(p) if *p == e.path) {
                self.location = Location::Local(e.path.clone());
            }
        }
    }

    /// The chosen folder of the tree becomes a step that the user can come back to.
    pub fn commit(&mut self) {
        self.settle();
        self.step_to(self.location.clone());
    }

    fn step_to(&mut self, place: Location) {
        if self.history[self.position] != place {
            self.history.truncate(self.position + 1);
            self.history.push(place);
            self.position += 1;
        }
    }

    /// The right arrow in the tree: opens the branch, and goes into an open one.
    pub fn deeper(&mut self, row: usize) -> Option<Load> {
        let (node, dir) = (self.node(row)?, self.row(row)?.path.clone());
        self.cursor = row;
        match node.branch {
            Branch::Leaf => {}
            Branch::Open => self.cursor += 1,
            Branch::Closed => {
                self.settle();
                let tree = self.tree.as_mut()?;
                tree.open(&dir);
                let tree = Some(tree.wish().near(true));
                return Some(Load { refresh: true, tree, ..self.load(self.location.clone()) });
            }
        }
        self.settle();
        None
    }

    /// The left arrow in the tree: closes the branch, and goes up from a closed one.
    pub fn back(&mut self, row: usize, set: &Settings) {
        let Some(node) = self.node(row) else { return };
        if node.branch == Branch::Open {
            return self.fold(row, set);
        }
        self.cursor = row;
        self.climb();
    }

    /// To the folder above in the tree.
    pub fn climb(&mut self) {
        let Some(node) = self.node(self.cursor) else { return };
        let up = (0..self.cursor).rev().find(|&i| self.node(i).is_some_and(|n| n.depth < node.depth));
        self.cursor = up.unwrap_or(self.cursor);
        self.settle();
    }

    /// The folder that the files of an operation lie in. In the tree they are the
    /// chosen folder itself.
    pub fn place(&self) -> Location {
        match (&self.tree, &self.location) {
            (Some(_), Location::Local(dir)) => Location::Local(fs::parent(dir).unwrap_or(dir).to_path_buf()),
            (_, here) => here.clone(),
        }
    }

    /// Closes a branch. A folder chosen in it is no longer seen, so the branch itself
    /// is chosen then.
    pub fn fold(&mut self, row: usize, set: &Settings) {
        self.settle();
        let Some(dir) = self.row(row).map(|e| e.path.clone()) else { return };
        let Some(tree) = &mut self.tree else { return };
        tree.close(&dir);
        if fs::ancestors(&self.location.work_dir()).any(|a| a == dir) {
            self.cursor = row;
            self.settle();
        }
        self.arrange(set);
    }

    /// The folders whose changes can be seen here.
    pub fn watched(&self) -> Vec<PathBuf> {
        match (&self.tree, &self.location) {
            (Some(tree), _) => tree.shown(),
            (None, Location::Local(dir)) => vec![dir.clone()],
            (None, _) => Vec::new(),
        }
    }

    /// Whether files are left out because the user wants it so now.
    pub fn is_filtered(&self) -> bool {
        !self.filter.trim().is_empty() || self.kind.is_some() || self.only_marked
    }

    /// The kinds of files that are here and how many there are of each.
    pub fn kinds(&self, set: &Settings) -> Vec<(FileKind, usize)> {
        let mut out = FileKind::ALL.map(|k| (k, 0));
        for e in self.entries.iter().filter(|e| !e.is_parent() && set.shows(e)) {
            let kind = FileKind::of(e);
            out.iter_mut().filter(|(k, _)| *k == kind).for_each(|(_, n)| *n += 1);
        }
        out.into_iter().filter(|(k, n)| *n > 0 || self.kind == Some(*k)).collect()
    }

    pub fn can_travel(&self, step: isize) -> bool {
        self.position.checked_add_signed(step).is_some_and(|p| p < self.history.len())
    }

    pub fn is_loading(&self) -> bool {
        self.pending != 0 || self.renewal != 0
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Why there is nothing to see, see [`Tab::lose`].
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// The same for the user, with the path.
    pub fn missing(&self) -> Option<String> {
        let (why, dir) = (self.problem()?, self.location.display());
        Some(format!("{}\n{dir}\n\n{why}", tr("This folder is not available now")))
    }

    /// The folder cannot be shown now. The tab keeps its place, so that nothing goes
    /// to another folder by mistake; a refresh tries it again.
    pub fn lose(&mut self, why: String) {
        self.entries.clear();
        self.rows.clear();
        self.cursor = 0;
        self.only_marked = false;
        self.tree = self.tree.take().map(|_| Tree::default());
        self.loaded = false;
        self.problem = Some(why);
    }

    pub fn owns(&self, id: u64) -> bool {
        self.pending == id || self.renewal == id
    }

    /// Shows the result. On an error the panel stays where it was. Results of
    /// outdated requests are ignored (`Ok(false)`).
    pub fn finish(&mut self, loaded: Loaded, set: &Settings) -> io::Result<bool> {
        let Loaded { load, result, .. } = loaded;
        if load.id == self.renewal {
            self.renewal = 0;
        } else if load.id == self.pending {
            self.pending = 0;
            if result.is_ok() {
                // What is being read is the place that is left now.
                self.renewal_cancel.store(true, Ordering::Relaxed);
                self.renewal = 0;
            }
        } else {
            return Ok(false);
        }
        if load.again {
            // The same place, but perhaps an archive now.
            self.location = load.location.clone();
            self.history[self.position] = load.location.clone();
        }
        let mut entries = match result? {
            Found::Files(list) => {
                self.tree = None;
                list
            }
            Found::Folders(grown) => {
                self.show_tree(load, grown, set);
                return Ok(true);
            }
        };
        let here = self.current().map(|e| e.name.clone());
        let old_cursor = self.cursor;
        if load.refresh {
            let mut old: HashMap<PathBuf, (bool, Option<u64>)> = self
                .entries
                .drain(..)
                .filter(|e| e.selected || e.dir_size.is_some())
                .map(|e| (e.path, (e.selected, e.dir_size)))
                .collect();
            for e in &mut entries {
                if let Some((s, d)) = old.remove(&e.path) {
                    e.selected = s;
                    e.dir_size = d;
                }
            }
        } else {
            self.show_everything();
        }
        match load.history {
            Some(p) => self.position = p,
            None => self.step_to(load.location.clone()),
        }
        self.location = load.location;
        self.flat = load.flat;
        self.entries = entries;
        // They point into the old list.
        self.rows.clear();
        self.loaded = true;
        self.problem = None;
        self.arrange(set);
        let focus = if load.refresh { load.focus.or(here) } else { load.focus };
        if !focus.is_some_and(|n| self.focus(&n)) {
            let last = self.rows.len().saturating_sub(1);
            self.cursor = if load.refresh { old_cursor.min(last) } else { 0 };
        }
        Ok(true)
    }

    fn show_everything(&mut self) {
        self.filter.clear();
        self.only_marked = false;
        self.kind = None;
        self.stored_selection.clear();
    }

    fn show_tree(&mut self, load: Load, grown: Grown, set: &Settings) {
        self.settle();
        match load.history {
            Some(p) => self.position = p,
            // The disk may write the name in another way.
            None if load.refresh && !self.loaded => self.history[self.position] = load.location.clone(),
            None if load.refresh => {}
            None => self.step_to(load.location.clone()),
        }
        // The user may have gone on while the branches were read.
        let stay = load.refresh && self.loaded;
        let before = self.location.clone();
        if !stay {
            self.location = load.location;
        }
        self.show_everything();
        self.flat = false;
        self.tree.get_or_insert_default().take(grown, !load.refresh || !self.loaded);
        self.entries.clear();
        self.rows.clear();
        self.loaded = true;
        self.problem = None;
        self.arrange(set);
        if let (Some(name), true, Location::Local(dir)) = (load.focus, stay && self.location != before, &self.location) {
            let new = fs::child(dir, &name);
            if let Some(i) = self.entries.iter().position(|e| e.path == new) {
                self.cursor = i;
                self.settle();
            }
        }
    }

    /// Filters and sorts again, keeping the cursor on the same file.
    pub fn arrange(&mut self, set: &Settings) {
        self.settle();
        if let Some(tree) = &mut self.tree {
            let at = self.location.work_dir();
            self.entries = tree.rows(&at, set);
            self.rows = (0..self.entries.len()).collect();
            let row = |p: &Path| self.entries.iter().position(|e| e.path == p);
            self.cursor = fs::ancestors(&at).find_map(row).unwrap_or(0);
            return self.settle();
        }
        let here = self.current().map(|e| e.path.clone());
        let filter = self.filter.trim();
        let masks = (!filter.is_empty()).then(|| {
            let text = if filter.contains(['*', '?', ';', '|']) {
                filter.to_string()
            } else {
                format!("*{filter}*")
            };
            MaskList::new(&text, false)
        });
        for e in &mut self.entries {
            // What is not visible must not take part in operations.
            if !set.shows(e) {
                e.selected = false;
            }
        }
        self.only_marked &= self.entries.iter().any(|e| e.selected);
        self.rows = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                e.is_parent()
                    || (set.shows(e)
                        && self.kind.is_none_or(|k| FileKind::of(e) == k)
                        && (e.selected || !self.only_marked)
                        && masks.as_ref().is_none_or(|m| m.matches(&e.name)))
            })
            .collect();
        let (s, opt) = (self.sort, set.sort_options());
        let entries = &self.entries;
        self.rows.sort_by(|&a, &b| sort::compare(&entries[a], &entries[b], s, opt));
        if let Some(p) = here {
            if let Some(i) = self.rows.iter().position(|&r| self.entries[r].path == p) {
                self.cursor = i;
            }
        }
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    /// Same key again reverses the order. Sizes and dates start from the
    /// largest and the newest.
    pub fn sort_by(&mut self, key: SortKey, set: &Settings) {
        self.sort = if self.sort.key == key {
            Sort { key, desc: !self.sort.desc }
        } else {
            Sort { key, desc: matches!(key, SortKey::Size | SortKey::Date) }
        };
        self.arrange(set);
    }

    pub fn row(&self, i: usize) -> Option<&Entry> {
        self.rows.get(i).map(|&e| &self.entries[e])
    }

    pub fn row_mut(&mut self, i: usize) -> Option<&mut Entry> {
        self.rows.get(i).map(|&e| &mut self.entries[e])
    }

    pub fn current(&self) -> Option<&Entry> {
        self.row(self.cursor)
    }

    pub fn focus(&mut self, name: &str) -> bool {
        match (0..self.rows.len()).find(|&i| self.row(i).is_some_and(|e| e.name == name)) {
            Some(i) => {
                self.cursor = i;
                true
            }
            None => false,
        }
    }

    pub fn move_cursor(&mut self, by: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(by).min(last);
    }

    pub fn set_selected(&mut self, row: usize, on: bool) {
        // Marks in a tree would be out of sight as soon as a branch is closed.
        let on = on && self.tree.is_none();
        if let Some(e) = self.row_mut(row) {
            e.selected = on && !e.is_parent();
        }
    }

    /// After an operation its files are no longer marked.
    pub fn unselect(&mut self, paths: &[PathBuf]) {
        let paths: HashSet<&PathBuf> = paths.iter().collect();
        for e in &mut self.entries {
            e.selected &= !paths.contains(&e.path);
        }
    }

    pub fn toggle(&mut self, row: usize) {
        let on = self.row(row).is_some_and(|e| !e.selected);
        self.set_selected(row, on);
    }

    /// Selects exactly the rows between two positions.
    pub fn select_range(&mut self, a: usize, b: usize) {
        let (a, b) = (a.min(b), a.max(b));
        for i in 0..self.rows.len() {
            self.set_selected(i, (a..=b).contains(&i));
        }
    }

    fn for_rows(&mut self, mut f: impl FnMut(&mut Entry)) {
        if self.tree.is_some() {
            return;
        }
        for i in 0..self.rows.len() {
            if let Some(e) = self.row_mut(i).filter(|e| !e.is_parent()) {
                f(e);
            }
        }
    }

    pub fn select_all(&mut self, on: bool) {
        self.for_rows(|e| e.selected = on);
    }

    pub fn invert(&mut self) {
        // As in the original, directories take part only if one is selected.
        let dirs = self.entries.iter().any(|e| e.selected && e.is_dir());
        self.for_rows(|e| {
            if dirs || !e.is_dir() {
                e.selected = !e.selected;
            }
        });
    }

    pub fn select_mask(&mut self, mask: &str, on: bool) {
        let m = MaskList::new(mask, false);
        // "*" selects directories too, "*.*" and "*.txt" only files.
        let dirs = mask.trim() == "*";
        self.for_rows(|e| {
            if (dirs || !e.is_dir()) && m.matches(&e.name) {
                e.selected = on;
            }
        });
    }

    pub fn select_same_ext(&mut self, on: bool) {
        let Some(ext) = self.current().filter(|e| !e.is_dir()).map(|e| e.ext().to_lowercase())
        else {
            return;
        };
        self.for_rows(|e| {
            if !e.is_dir() && e.ext().to_lowercase() == ext {
                e.selected = on;
            }
        });
    }

    pub fn store_selection(&mut self) {
        let base = self.base();
        self.stored_selection =
            self.entries.iter().filter(|e| e.selected).map(|e| self.place_key(e, &base)).collect();
    }

    pub fn restore_selection(&mut self) {
        let base = self.base();
        for r in 0..self.rows.len() {
            let on = self.row(r).is_some_and(|e| self.stored_selection.contains(&self.place_key(e, &base)));
            self.set_selected(r, on);
        }
    }

    /// Selected files in display order, or the one under the cursor.
    pub fn targets(&self) -> Vec<&Entry> {
        let marked: Vec<&Entry> =
            self.rows.iter().map(|&i| &self.entries[i]).filter(|e| e.selected).collect();
        if !marked.is_empty() {
            return marked;
        }
        self.current().filter(|e| !e.is_parent()).into_iter().collect()
    }

    pub fn has_selection(&self) -> bool {
        self.rows.iter().any(|&i| self.entries[i].selected)
    }

    pub fn target_paths(&self) -> Vec<PathBuf> {
        self.targets().into_iter().map(|e| e.path.clone()).collect()
    }

    /// Paths inside the archive with `/` separators.
    pub fn target_inner(&self) -> Vec<String> {
        self.targets().iter().map(|e| e.path.to_string_lossy().replace('\\', "/")).collect()
    }

    pub fn totals(&self) -> Totals {
        let mut t = Totals::default();
        for &i in &self.rows {
            let e = &self.entries[i];
            if e.is_parent() {
                continue;
            }
            let (n, sel) = if e.is_dir() {
                (&mut t.dirs, &mut t.sel_dirs)
            } else {
                (&mut t.files, &mut t.sel_files)
            };
            *n += 1;
            t.size += e.known_size();
            if e.selected {
                *sel += 1;
                t.sel_size += e.known_size();
            }
        }
        t
    }

    /// How many are hidden or do not match the filter. "Mark all" leaves them out.
    pub fn unseen(&self) -> usize {
        self.entries.len() - self.rows.len()
    }

    pub fn set_dir_sizes(&mut self, sizes: &[(PathBuf, u64)]) {
        for (p, n) in sizes {
            if let Some(e) = self.entries.iter_mut().find(|e| e.path == *p) {
                e.dir_size = Some(*n);
            }
        }
    }

    /// Next row whose name starts with `text` (or contains it after `*`),
    /// beginning at `from` and wrapping around.
    pub fn quick_find(&self, text: &str, from: usize, back: bool) -> Option<usize> {
        let n = self.rows.len();
        if n == 0 || text.is_empty() {
            return None;
        }
        let mask = crate::mask::Mask::new(&format!("{text}*"), false);
        (0..n)
            .map(|k| if back { (from + n - k % n) % n } else { (from + k) % n })
            .find(|&i| self.row(i).is_some_and(|e| !e.is_parent() && mask.matches(&e.name)))
    }

    /// Marks files that are missing on the other side or are newer here.
    pub fn compare_with(&mut self, other: &Tab) {
        // The names of several folders may be the same.
        let (ours, base) = (self.base(), other.base());
        let theirs: HashMap<String, &Entry> = other
            .entries
            .iter()
            .filter(|e| !e.is_dir())
            .map(|e| (other.place_key(e, &base).to_lowercase(), e))
            .collect();
        for r in 0..self.rows.len() {
            let Some(e) = self.row(r).filter(|e| !e.is_parent()) else { continue };
            let on = !e.is_dir()
                && match theirs.get(&self.place_key(e, &ours).to_lowercase()) {
                    None => true,
                    Some(o) => match (e.modified, o.modified) {
                        (Some(a), Some(b)) => {
                            a.duration_since(b).is_ok_and(|d| d.as_secs() >= 2)
                                || (a == b && e.size != o.size)
                        }
                        _ => e.size != o.size,
                    },
                };
            self.set_selected(r, on);
        }
    }
}

pub struct Panel {
    /// Never empty: without tabs it is the folder that the panel shows.
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Whether the user has tabs, even if it is only one.
    pub tabbed: bool,
    pub view: ViewMode,
}

impl Panel {
    pub fn restore(saved: &SavedPanel, view: ViewMode, fallback: PathBuf) -> Panel {
        let mut tabs: Vec<Tab> = saved
            .tabs
            .iter()
            .map(|s| {
                let mut t = Tab::new(vfs::remembered(&s.path));
                t.sort = s.sort;
                t.locked = s.locked;
                t.flat = s.flat;
                t.filter = s.filter.clone();
                t.kind = s.kind;
                let folder = matches!(t.location, Location::Local(_));
                t.tree = (s.tree && folder).then(Tree::default);
                t
            })
            .collect();
        if tabs.is_empty() {
            tabs.push(Tab::new(vfs::locate(&fallback)));
        }
        let active = saved.active.min(tabs.len() - 1);
        let tabbed = saved.tabbed || tabs.len() > 1 || tabs[0].locked;
        Panel { tabs, active, tabbed, view }
    }

    pub fn save(&self) -> SavedPanel {
        let mut saved = self.save_all();
        for t in &mut saved.tabs {
            (t.flat, t.filter, t.kind) = (false, String::new(), None);
        }
        saved
    }

    /// With the filters, for a workspace.
    pub fn save_all(&self) -> SavedPanel {
        let tab = |t: &Tab| SavedTab {
            path: t.location.work_dir(),
            sort: t.sort,
            locked: t.locked,
            tree: t.is_tree(),
            flat: t.flat,
            filter: t.filter.clone(),
            kind: t.kind,
        };
        SavedPanel { tabs: self.tabs.iter().map(tab).collect(), active: self.active, tabbed: self.tabbed }
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// Adds a tab after the active one and switches to it.
    pub fn open_tab(&mut self, location: Location) {
        let first = !std::mem::replace(&mut self.tabbed, true);
        let old = self.tab();
        if first && old.location == location {
            return;
        }
        let mut t = Tab::new(location);
        t.sort = old.sort;
        if first {
            // It takes the place of the folder, which stays one step back.
            t.history.splice(..0, old.history[..=old.position].iter().cloned());
            t.position = t.history.len() - 1;
            self.tabs[self.active] = t;
        } else {
            self.active += 1;
            self.tabs.insert(self.active, t);
        }
    }

    pub fn toggle_lock(&mut self) {
        self.tabbed = true;
        let t = self.tab_mut();
        t.locked = !t.locked;
    }

    /// After the last one the panel shows its folder without any tabs.
    pub fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            self.tabbed = false;
            self.tabs[0].locked = false;
            return;
        }
        self.tabs.remove(i);
        if self.active > i || self.active == self.tabs.len() {
            self.active -= 1;
        }
    }

    pub fn close_others(&mut self) {
        let keep = self.active;
        let mut i = 0;
        let mut active = 0;
        self.tabs.retain(|t| {
            let stay = i == keep || t.locked;
            if stay && i < keep {
                active += 1;
            }
            i += 1;
            stay
        });
        self.active = active;
    }

    pub fn next_tab(&mut self, step: isize) {
        let n = self.tabs.len() as isize;
        self.active = (self.active as isize + step).rem_euclid(n) as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn set() -> Settings {
        Settings::default()
    }

    fn open(dir: &std::path::Path) -> Tab {
        let mut t = Tab::new(Location::Local(dir.to_path_buf()));
        let l = t.refresh().run();
        t.finish(l, &set()).unwrap();
        t
    }

    fn names(t: &Tab) -> Vec<&str> {
        (0..t.rows.len()).map(|i| t.row(i).unwrap().name.as_str()).collect()
    }

    fn fixture() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for d in ["beta", "alpha"] {
            fs::create_dir(t.path().join(d)).unwrap();
        }
        for (n, len) in [("b.txt", 10), ("a.txt", 30), ("c.log", 20)] {
            fs::write(t.path().join(n), vec![0; len]).unwrap();
        }
        fs::write(t.path().join("alpha/deep.txt"), "x").unwrap();
        t
    }

    #[test]
    fn order_filter_selection() {
        let dir = fixture();
        let mut t = open(dir.path());
        assert_eq!(names(&t), ["..", "alpha", "beta", "a.txt", "b.txt", "c.log"]);
        t.sort_by(SortKey::Size, &set());
        assert_eq!(names(&t)[3..], ["a.txt", "c.log", "b.txt"]);
        t.select_mask("*.txt", true);
        assert_eq!(t.totals().sel_files, 2);
        assert_eq!(t.totals().sel_size, 40);
        t.invert();
        assert_eq!(t.target_paths(), [dir.path().join("c.log")]);
        t.filter = "txt".into();
        t.arrange(&set());
        assert_eq!(names(&t), ["..", "a.txt", "b.txt"]);
        // The filtered c.log stays selected but does not take part, and the
        // cursor is on "..".
        assert!(t.targets().is_empty());
        assert!(!t.has_selection());
        assert_eq!(t.quick_find("b", 0, false), Some(2));
    }

    #[test]
    fn hidden_files() {
        let dir = fixture();
        fs::create_dir_all(dir.path().join("beta/.git")).unwrap();
        for n in [".dot", "beta/.git/config", "beta/seen.txt"] {
            fs::write(dir.path().join(n), "x").unwrap();
        }
        if cfg!(windows) {
            // The attributes "hidden" and "system" one by one.
            crate::fsutil::set_attrs(&dir.path().join("a.txt"), 0x2).unwrap();
            crate::fsutil::set_attrs(&dir.path().join("b.txt"), 0x4).unwrap();
        } else {
            fs::rename(dir.path().join("a.txt"), dir.path().join(".a.txt")).unwrap();
        }
        let shown = Settings { show_hidden: true, ..set() };
        let mut t = open(dir.path());
        t.arrange(&set());
        assert_eq!(names(&t), ["..", "alpha", "beta", "b.txt", "c.log"]);
        assert_eq!(t.unseen(), 2);
        t.arrange(&shown);
        assert_eq!(t.unseen(), 0);
        assert_eq!(t.rows.len(), 7);

        // Without directories: the insides of a hidden one do not appear.
        let l = t.toggle_flat().run();
        t.finish(l, &set()).unwrap();
        let flat = names(&t).join(" ");
        assert!(flat.contains("seen.txt") && flat.contains("deep.txt"), "{flat}");
        assert!(!flat.contains("config") && !flat.contains(".dot"), "{flat}");
        t.arrange(&shown);
        assert!(names(&t).join(" ").contains("config"));
    }

    #[test]
    fn kinds_of_files() {
        let dir = fixture();
        for n in ["p.png", "q.JPG", ".r.png"] {
            fs::write(dir.path().join(n), "x").unwrap();
        }
        let mut t = open(dir.path());
        let kinds = t.kinds(&set());
        assert_eq!(kinds, [(FileKind::Folders, 2), (FileKind::Pictures, 2), (FileKind::Documents, 3)]);
        t.kind = Some(FileKind::Pictures);
        t.arrange(&set());
        assert!(t.is_filtered());
        assert_eq!(names(&t), ["..", "p.png", "q.JPG"]);
        // All filters together: what is seen has to pass each of them.
        t.filter = "q".into();
        t.arrange(&set());
        assert_eq!(names(&t), ["..", "q.JPG"]);
        // Names with a dot have their own setting.
        t.filter.clear();
        t.arrange(&Settings { show_dots: Some(true), ..set() });
        assert_eq!(names(&t), ["..", ".r.png", "p.png", "q.JPG"]);
        // Another folder is shown whole.
        let l = t.begin(Location::Local(dir.path().join("alpha")), None).run();
        t.finish(l, &set()).unwrap();
        assert!(!t.is_filtered());
        assert_eq!(names(&t), ["..", "deep.txt"]);
    }

    #[test]
    fn a_refresh_does_not_stop_the_way() {
        let dir = fixture();
        let alpha = Location::Local(dir.path().join("alpha"));
        let mut t = open(dir.path());
        // The refresh comes while another folder is being opened, and is ready first.
        let way = t.begin(alpha.clone(), None);
        let fresh = t.refresh().run();
        assert!(t.finish(fresh, &set()).unwrap());
        assert!(t.is_loading());
        assert_eq!(t.location.work_dir(), dir.path());
        let way = way.run();
        assert!(t.owns(way.id()) && t.finish(way, &set()).unwrap());
        assert!(t.location == alpha && !t.is_loading());
        // It is ready last: that place is left already.
        let way = t.begin(Location::Local(dir.path().into()), None).run();
        let late = t.refresh().run();
        assert!(t.finish(way, &set()).unwrap());
        assert!(!t.owns(late.id()) && !t.finish(late, &set()).unwrap());
        assert!(t.location.work_dir() == dir.path() && !t.is_loading());
        // The other folder cannot be opened: the refresh still counts.
        let way = t.begin(Location::Local(dir.path().join("none")), None).run();
        std::fs::write(dir.path().join("new.txt"), "x").unwrap();
        let fresh = t.refresh().run();
        assert!(t.finish(way, &set()).is_err());
        assert!(t.finish(fresh, &set()).unwrap());
        assert!(names(&t).contains(&"new.txt") && !t.is_loading());
    }

    #[test]
    fn a_missing_folder_keeps_its_place() {
        let dir = fixture();
        let (alpha, away) = (dir.path().join("alpha"), dir.path().join("away"));
        let saved = |path: &std::path::Path| SavedPanel {
            tabs: vec![SavedTab { path: path.into(), ..Default::default() }],
            ..Default::default()
        };
        fs::rename(&alpha, &away).unwrap();
        let mut p = Panel::restore(&saved(&alpha), ViewMode::Columns, dir.path().into());
        let t = p.tab_mut();
        for _ in 0..2 {
            let l = t.refresh().run();
            let e = t.finish(l, &set()).unwrap_err();
            t.lose(e.to_string());
            assert!(!t.is_loaded() && t.problem().is_some() && t.rows.is_empty());
            assert_eq!(t.location, Location::Local(alpha.clone()));
        }
        assert_eq!(p.save().tabs[0].path, alpha);
        // It has come back.
        fs::rename(&away, &alpha).unwrap();
        let t = p.tab_mut();
        let l = t.refresh().run();
        t.finish(l, &set()).unwrap();
        assert_eq!((names(t), t.problem(), t.can_travel(-1)), (vec!["..", "deep.txt"], None, false));

        // The same with an archive.
        let zip = dir.path().join("x.zip");
        let mut p = Panel::restore(&saved(&zip), ViewMode::Columns, dir.path().into());
        let t = p.tab_mut();
        let l = t.refresh().run();
        let e = t.finish(l, &set()).unwrap_err();
        t.lose(e.to_string());
        // An empty one.
        fs::write(&zip, [b"PK\x05\x06".to_vec(), vec![0; 18]].concat()).unwrap();
        let l = t.refresh().run();
        t.finish(l, &set()).unwrap();
        assert!(t.location.is_archive() && !t.can_travel(-1), "{:?}", t.location);
    }

    #[test]
    fn navigation() {
        let dir = fixture();
        let mut t = open(dir.path());
        let l = t.begin(Location::Local(dir.path().join("beta")), None).run();
        t.finish(l, &set()).unwrap();
        let l = t.parent().unwrap().run();
        t.finish(l, &set()).unwrap();
        assert_eq!(t.current().unwrap().name, "beta");
        assert!(t.can_travel(-1) && !t.can_travel(1));
        let l = t.travel(-1).unwrap().run();
        t.finish(l, &set()).unwrap();
        assert!(t.location == Location::Local(dir.path().join("beta")));
        assert!(t.can_travel(1));

        // A failure leaves the panel usable.
        let l = t.begin(Location::Local(dir.path().join("missing")), None).run();
        assert!(t.finish(l, &set()).is_err());
        assert!(t.location == Location::Local(dir.path().join("beta")));
        // An outdated answer is dropped.
        let old = t.begin(Location::Local(dir.path().to_path_buf()), None);
        let new = t.begin(Location::Local(dir.path().join("alpha")), None);
        assert!(!t.finish(old.run(), &set()).unwrap());
        assert!(t.finish(new.run(), &set()).unwrap());
        assert!(t.location == Location::Local(dir.path().join("alpha")));
        let (old, new) = (t.refresh(), t.refresh());
        assert!(!t.finish(old.run(), &set()).unwrap());
        assert!(t.finish(new.run(), &set()).unwrap());
    }

    #[test]
    fn refresh_keeps_state() {
        let dir = fixture();
        let mut t = open(dir.path());
        t.focus("b.txt");
        t.toggle(t.cursor);
        fs::write(dir.path().join("aaa.txt"), "").unwrap();
        let l = t.refresh().run();
        t.finish(l, &set()).unwrap();
        assert_eq!(t.current().unwrap().name, "b.txt");
        assert!(t.current().unwrap().selected);
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        let l = t.refresh().run();
        t.finish(l, &set()).unwrap();
        assert_eq!(t.current().unwrap().name, "c.log");
    }

    #[test]
    fn flat_and_tabs() {
        let dir = fixture();
        let mut t = open(dir.path());
        let l = t.toggle_flat().run();
        t.finish(l, &set()).unwrap();
        let deep = format!("alpha{}deep.txt", std::path::MAIN_SEPARATOR);
        assert!(names(&t).contains(&deep.as_str()));

        // Tabs are opened and closed one by one, starting from none at all.
        let at = |name: &str| Location::Local(dir.path().join(name));
        let mut p =
            Panel { tabs: vec![t], active: 0, tabbed: false, view: ViewMode::Columns };
        p.open_tab(p.tab().location.clone());
        assert_eq!((p.tabbed, p.tabs.len()), (true, 1));
        assert!(names(p.tab()).contains(&deep.as_str()));
        p.open_tab(at("beta"));
        p.open_tab(at("alpha"));
        assert_eq!((p.active, p.tabs.len()), (2, 3));
        p.close_tab(0);
        assert_eq!((p.active, p.tabs.len()), (1, 2));
        p.close_tab(1);
        assert_eq!((p.tabbed, p.active, p.tabs.len()), (true, 0, 1));
        assert!(p.save().tabbed);
        p.close_tab(0);
        assert_eq!((p.tabbed, p.tabs.len()), (false, 1));
        assert!(p.tab().location == at("beta") && !p.save().tabbed);

        // Another folder is opened in one tab as well, the old one is a step back.
        p.open_tab(at("alpha"));
        assert_eq!((p.tabbed, p.tabs.len()), (true, 1));
        assert!(p.tab().location == at("alpha") && p.tab().can_travel(-1));
        assert!(p.tab_mut().travel(-1).unwrap().location == at("beta"));
        p.close_tab(0);

        // A lock is a tab too. It saves only from being closed with the others.
        p.toggle_lock();
        assert!(p.tabbed && p.tab().locked);
        p.open_tab(at("beta"));
        p.close_others();
        assert_eq!((p.active, p.tabs.len()), (1, 2));
        p.close_tab(0);
        assert_eq!((p.active, p.tabs.len()), (0, 1));
        p.toggle_lock();
        p.close_tab(0);
        assert!(!p.tabbed && !p.tab().locked);
    }
}
