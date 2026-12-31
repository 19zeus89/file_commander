//! Marked files as a text: they are written to a file and found again in a panel.

use crate::entry::Entry;
use crate::fs;
use crate::panel::Tab;
use crate::view;
use crate::vfs::Location;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The first line of a file with a selection. What follows it is the folder that the
/// relative paths belong to.
const BASE: &str = "#base ";

/// What has become of the lines of a text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picked {
    pub marked: usize,
    /// Not in the list of the panel.
    pub missing: Vec<PathBuf>,
    /// Several files in the panel have this name.
    pub ambiguous: Vec<String>,
}

/// Longer lists are not for a panel.
const LIMIT: u64 = 64 << 20;

/// A list of files, also one that another program has written.
pub fn read(path: &Path) -> io::Result<String> {
    let mut data = Vec::new();
    fs::File::open(path)?.take(LIMIT).read_to_end(&mut data)?;
    Ok(view::decode(&data))
}

/// The same for all ways to write a path. `fold`: capital letters mean nothing.
fn key(path: &Path, fold: bool) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.trim_end_matches('/');
    if fold { text.to_lowercase() } else { text.into() }
}

impl Tab {
    /// The folder of the panel; inside of an archive it goes on behind its file.
    pub fn base(&self) -> PathBuf {
        match &self.location {
            Location::Archive { file, inner } if inner.is_empty() => file.clone(),
            Location::Archive { file, inner } => file.join(inner),
            l => l.work_dir(),
        }
    }

    /// Names here may differ only in capital letters.
    fn folds(&self) -> bool {
        !cfg!(target_os = "linux") && !self.location.is_archive() && !fs::is_remote(&self.base())
    }

    fn whole(&self, e: &Entry) -> PathBuf {
        match &self.location {
            Location::Archive { file, .. } => file.join(&e.path),
            _ => e.path.clone(),
        }
    }

    /// Below the folder of the panel if it is there. Unlike the name it is the only
    /// one in a list of several folders.
    fn below(&self, e: &Entry, base: &Path) -> PathBuf {
        let whole = self.whole(e);
        whole.strip_prefix(base).map(Path::to_path_buf).unwrap_or(whole)
    }

    pub(crate) fn place_key(&self, e: &Entry, base: &Path) -> String {
        key(&self.below(e, base), false)
    }

    /// The marked files, one in a line. `None`: there are none.
    pub fn selection(&self) -> Option<String> {
        let base = self.base();
        let marked = self.rows.iter().map(|i| &self.entries[*i]).filter(|e| e.selected);
        let lines: Vec<String> = marked.map(|e| fs::show(&self.below(e, &base))).collect();
        (!lines.is_empty()).then(|| format!("{BASE}{}\n{}\n", fs::show(&base), lines.join("\n")))
    }

    /// Marks exactly the files of a text. `here`: relative paths belong to the folder
    /// of the panel, whatever the text says.
    pub fn select_listed(&mut self, text: &str, here: bool) -> Picked {
        let mut lines = text.trim_start_matches('\u{feff}').lines().peekable();
        let own = lines.next_if(|l| l.starts_with(BASE)).map(|l| PathBuf::from(l[BASE.len()..].trim()));
        // Such a text is exact, any other one has been typed or copied from somewhere.
        let exact = own.is_some();
        let fold = self.folds();
        let base = own.filter(|_| !here).unwrap_or_else(|| self.base());

        let rows: Vec<(usize, String)> = (0..self.rows.len())
            .filter_map(|r| self.row(r).filter(|e| !e.is_parent()).map(|e| (r, key(&self.whole(e), fold))))
            .collect();
        let places: HashMap<&str, usize> = rows.iter().map(|(r, k)| (&**k, *r)).collect();
        let mut names: HashMap<&str, Vec<usize>> = HashMap::new();
        for (r, k) in &rows {
            names.entry(k.rsplit('/').next().unwrap_or(k)).or_default().push(*r);
        }
        let (mut wanted, mut out) = (HashSet::new(), Picked::default());
        for line in lines {
            let line = if exact { line } else { line.trim().trim_matches('"') };
            if line.is_empty() {
                continue;
            }
            let own_folder = line.strip_prefix("./").or(line.strip_prefix(".\\")).filter(|_| !exact);
            let path = Path::new(own_folder.unwrap_or(line));
            let whole = fs::typed(line).unwrap_or_else(|| base.join(path));
            if let Some(r) = places.get(&*key(&whole, fold)) {
                wanted.insert(*r);
                continue;
            }
            // Only the end of a path is known.
            let end = key(path, fold);
            let last = end.rsplit('/').next().unwrap_or(&end);
            let same = |r: &&usize| {
                let k = &rows[rows.partition_point(|x| x.0 < **r)].1;
                *k == end || k.ends_with(&format!("/{end}"))
            };
            let found: Vec<usize> = match names.get(last) {
                Some(all) if !exact && !path.is_absolute() => all.iter().filter(same).copied().collect(),
                _ => Vec::new(),
            };
            match found[..] {
                [] => out.missing.push(whole),
                [r] => _ = wanted.insert(r),
                _ => out.ambiguous.push(line.to_string()),
            }
        }
        out.marked = wanted.len();
        for r in 0..self.rows.len() {
            self.set_selected(r, wanted.contains(&r));
        }
        out
    }

    /// Marks the files and folders at these places below the folder of the panel, and
    /// the folders that have one of them.
    pub fn select_below(&mut self, places: &[PathBuf]) {
        let (base, fold) = (self.base(), self.folds());
        let above = places.iter().flat_map(|p| p.ancestors()).filter(|a| !a.as_os_str().is_empty());
        let all: HashSet<String> = above.map(|p| key(p, fold)).collect();
        for r in 0..self.rows.len() {
            let on = self.row(r).is_some_and(|e| all.contains(&key(&self.below(e, &base), fold)));
            self.set_selected(r, on);
        }
    }

    /// The row of the next marked file; after the last one comes the first.
    pub fn next_marked(&self, back: bool) -> Option<usize> {
        let n = self.rows.len();
        (1..=n)
            .map(|k| if back { (self.cursor + n - k) % n } else { (self.cursor + k) % n })
            .find(|r| self.row(*r).is_some_and(|e| e.selected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    /// Two branches with the same names.
    fn tab(root: &Path, flat: bool) -> Tab {
        for name in ["a/same.txt", "b/same.txt", "b/only.txt"] {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, name).unwrap();
        }
        let mut t = Tab::new(Location::Local(root.into()));
        let load = if flat { t.toggle_flat() } else { t.refresh() };
        t.finish(load.run(), &Settings::default()).unwrap();
        t
    }

    fn marked(t: &Tab) -> Vec<String> {
        let base = t.base();
        let mut all: Vec<String> = t.entries.iter().filter(|e| e.selected).map(|e| t.below(e, &base).to_string_lossy().replace('\\', "/")).collect();
        all.sort();
        all
    }

    #[test]
    fn a_selection_comes_back() {
        let d = tempfile::tempdir().unwrap();
        let mut t = tab(d.path(), true);
        t.select_below(&["b/same.txt".into()]);
        assert_eq!(marked(&t), ["b/same.txt"]);
        t.store_selection();
        let text = t.selection().unwrap();
        t.select_all(false);
        assert_eq!((marked(&t).len(), t.selection()), (0, None));
        t.restore_selection();
        assert_eq!(marked(&t), ["b/same.txt"]);
        t.select_all(true);
        assert_eq!(t.select_listed(&text, false), Picked { marked: 1, ..Default::default() });
        assert_eq!(marked(&t), ["b/same.txt"]);

        // The same list in a copy of the folder.
        let other = tempfile::tempdir().unwrap();
        let mut o = tab(other.path(), true);
        let p = o.select_listed(&text, false);
        assert_eq!((p.marked, p.missing.len()), (0, 1));
        assert_eq!(p.missing[0], d.path().join("b").join("same.txt"));
        assert_eq!(o.select_listed(&text, true).marked, 1);
        assert_eq!(marked(&o), ["b/same.txt"]);

        // A file with the same name elsewhere is not the one.
        std::fs::remove_file(other.path().join("b/same.txt")).unwrap();
        let load = o.refresh();
        o.finish(load.run(), &Settings::default()).unwrap();
        let p = o.select_listed(&text, true);
        assert_eq!((p.marked, p.missing.len(), marked(&o).len()), (0, 1, 0));
        std::fs::write(d.path().join("list"), &text).unwrap();
        assert_eq!(read(&d.path().join("list")).unwrap(), text);
    }

    #[test]
    fn names_without_a_folder() {
        let d = tempfile::tempdir().unwrap();
        let mut t = tab(d.path(), true);
        let whole = d.path().join("a").join("same.txt");
        let text = format!("only.txt\r\n\"same.txt\"\ngone.txt\n\n{}\n.\\b\\only.txt", whole.display());
        let p = t.select_listed(&text, false);
        assert_eq!((p.marked, &p.ambiguous[..], p.missing.len()), (2, &["same.txt".to_string()][..], 1));
        if cfg!(windows) {
            assert_eq!(marked(&t), ["a/same.txt", "b/only.txt"]);
        }
    }

    #[test]
    fn folders_with_differences_and_going_around() {
        let d = tempfile::tempdir().unwrap();
        let mut t = tab(d.path(), false);
        t.select_below(&["b/only.txt".into()]);
        assert_eq!(marked(&t), ["b"]);
        t.select_all(true);
        t.cursor = 0;
        let mut seen = Vec::new();
        for _ in 0..3 {
            t.cursor = t.next_marked(false).unwrap();
            seen.push(t.current().unwrap().name.clone());
        }
        assert_eq!(seen, ["a", "b", "a"]);
        t.cursor = t.next_marked(true).unwrap();
        assert_eq!(t.current().unwrap().name, "b");
        // Only the marked ones are shown, until there are none.
        t.select_mask("a", false);
        t.select_below(&["a".into()]);
        t.only_marked = true;
        t.arrange(&Settings::default());
        assert_eq!(t.rows.iter().filter(|i| !t.entries[**i].is_parent()).count(), 1);
        t.select_all(false);
        t.arrange(&Settings::default());
        assert!(!t.only_marked && t.rows.len() >= 2);
    }
}
