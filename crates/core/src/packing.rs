//! What packing and unpacking is going to do, told before it starts.

use crate::archive::{self, Folders, Index};
use crate::{drives, format, fs, tr};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// The ways to treat folders and what they are called.
pub const FOLDERS: [(&str, Folders); 3] =
    [("Kept", Folders::Kept), ("Left out, only the files", Folders::None), ("With the full path", Folders::All)];

/// More names are only counted.
const SHOWN: usize = 6;

/// Names in the archive, how many more there are and how many get a number.
type Inside = (Vec<String>, usize, usize);

pub struct Plan {
    sources: Vec<PathBuf>,
    /// For each way to treat folders; the names are read from the disk once.
    inside: RefCell<[Option<Inside>; FOLDERS.len()]>,
}

/// "a, b, c … +12"
fn short(names: &[String], more: usize) -> String {
    let mut text = names.join(", ");
    if more > 0 {
        text += &format!(" … +{more}");
    }
    text
}

/// Another computer is not asked while something is typed.
fn is_there(path: &Path) -> bool {
    !fs::is_remote(path) && !drives::is_network(path) && path.exists()
}

impl Plan {
    pub fn new(sources: Vec<PathBuf>) -> Plan {
        Plan { sources, inside: Default::default() }
    }

    /// All in one archive. `folders` is a place in [`FOLDERS`].
    pub fn one(&self, target: &Path, folders: usize) -> String {
        let title = match is_there(target) {
            true if archive::is_editable(target) => "The files will be added to the archive that is there:",
            true => "Exists already, you will be asked:",
            false => "Will be created:",
        };
        // Its folder is in the field above.
        let name = fs::show_name(target.file_name().unwrap_or_default());
        let mut lines = vec![format!("{} {name}", tr(title))];
        let mut inside = self.inside.borrow_mut();
        let (names, more, changed) =
            inside[folders].get_or_insert_with(|| archive::preview(&self.sources, FOLDERS[folders].1, SHOWN));
        lines.push(format!("{} {}", tr("In the archive:"), short(names, *more)));
        if *changed > 0 {
            lines.push(format!("{}: {changed}", tr("Files with the same name, they get a number")));
        }
        lines.join("\n")
    }

    /// Where the archive of each item goes.
    pub fn pairs(&self, folder: &Path, format: usize) -> Vec<(PathBuf, PathBuf)> {
        let names = archive::names_of_each(&self.sources, format);
        self.sources.iter().cloned().zip(names.iter().map(|n| fs::child(folder, n))).collect()
    }

    /// An archive for each item.
    pub fn each(&self, folder: &Path, format: usize) -> String {
        let pairs = self.pairs(folder, format);
        let name = |p: &(PathBuf, PathBuf)| fs::show_name(p.1.file_name().unwrap_or_default());
        let names: Vec<String> = pairs.iter().take(SHOWN).map(name).collect();
        let old: Vec<String> = pairs.iter().filter(|p| is_there(&p.1)).map(name).collect();
        let mut text = format!("{} {}", tr("Will be created:"), short(&names, pairs.len() - names.len()));
        if !old.is_empty() {
            let first = &old[..old.len().min(SHOWN)];
            text += &format!("\n{} {}", tr("Exist already, you will be asked:"), short(first, old.len() - first.len()));
        }
        text
    }
}

/// What is in an archive that is going to be unpacked.
pub fn contents(index: &Index, size: impl Fn(u64) -> String) -> String {
    let (files, bytes) = index.stats(&[]);
    let top = index.list("");
    let name = |e: &crate::Entry| if e.is_dir() { format!("{}/", e.name) } else { e.name.clone() };
    let first: Vec<String> = top.iter().take(SHOWN).map(name).collect();
    let mut text = format!("{} {}", tr("In the archive:"), short(&first, top.len() - first.len()));
    text += &format!("\n{}: {} ({})", tr("Files"), format::grouped(files), size(bytes));
    let changed = index.changed_names();
    if changed > 0 {
        let what = tr("Names that are not possible here or are there twice, they will be changed");
        text += &format!("\n{what}: {changed}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn told_before() {
        let dir = tempfile::tempdir().unwrap();
        let at = |n: &str| dir.path().join(n);
        for d in ["a", "b"] {
            std::fs::create_dir(at(d)).unwrap();
            std::fs::write(at(d).join("same.txt"), d).unwrap();
        }
        std::fs::write(at("b.zip"), "").unwrap();
        let plan = Plan::new(vec![at("a"), at("b")]);
        let text = plan.each(dir.path(), 0);
        assert_eq!(text, "Will be created: a.zip, b.zip\nExist already, you will be asked: b.zip");
        let text = plan.one(&at("new.zip"), 1);
        assert!(text.starts_with("Will be created: ") && text.ends_with("they get a number: 1"), "{text}");
        assert!(plan.one(&at("b.zip"), 0).starts_with("The files will be added"));
    }
}
