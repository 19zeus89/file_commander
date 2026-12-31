//! Which files of the chosen ones are copied: masks for names, and what is counted
//! before anything starts.

use crate::checksum::Algo;
use crate::fs;
use crate::mask::MaskList;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// How to copy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopyOptions {
    /// Masks for files; empty means all.
    pub only: String,
    /// Masks for files and folders that stay out.
    pub except: String,
    /// Read the copy again and compare the checksums.
    pub verify: Option<Algo>,
    pub attributes: bool,
    pub folder_times: bool,
}

impl Default for CopyOptions {
    fn default() -> Self {
        CopyOptions { only: String::new(), except: String::new(), verify: None, attributes: true, folder_times: true }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    /// Files and folders that the masks keep out.
    pub left_out: u64,
}

pub struct Filter {
    only: Option<MaskList>,
    except: Option<MaskList>,
    /// The folders with something to copy in them.
    needed: HashSet<PathBuf>,
}

impl Filter {
    /// `None` if everything is wanted.
    pub fn new(options: &CopyOptions) -> Option<Filter> {
        let list = |text: &str| {
            // "|" has a field of its own here.
            let text = text.replace('|', ";");
            (!text.split(';').all(|m| m.trim().is_empty())).then(|| MaskList::new(&text, false))
        };
        let (only, except) = (list(&options.only), list(&options.except));
        (only.is_some() || except.is_some()).then(|| Filter { only, except, needed: HashSet::new() })
    }

    fn fits(&self, path: &Path, folder: bool) -> bool {
        let name = path.file_name().map(fs::show_name).unwrap_or_default();
        !self.except.as_ref().is_some_and(|m| m.matches(&name))
            && (folder || self.only.as_ref().is_none_or(|m| m.matches(&name)))
    }

    /// After [`Filter::walk`].
    pub fn wants(&self, path: &Path, folder: bool) -> bool {
        self.fits(path, folder) && (!folder || self.only.is_none() || self.needed.contains(path))
    }

    /// Goes through everything and calls `each` for what is wanted, except folders.
    /// Returns whether there is something. `each` and `check` can stop it.
    pub fn walk<E>(
        &mut self,
        path: &Path,
        count: &mut Count,
        each: &mut dyn FnMut(&Path, &fs::Metadata) -> Result<(), E>,
    ) -> Result<bool, E> {
        let Ok(meta) = fs::symlink_metadata(path) else { return Ok(false) };
        let folder = meta.is_dir() && !meta.file_type().is_symlink();
        if !self.fits(path, folder) {
            count.left_out += 1;
            return Ok(false);
        }
        if !folder {
            count.files += 1;
            count.bytes += meta.len();
            each(path, &meta)?;
            return Ok(true);
        }
        let mut any = false;
        for i in fs::read_dir(path).into_iter().flatten().flatten() {
            any |= self.walk(&i.path(), count, each)?;
        }
        let needed = any || self.only.is_none();
        if needed {
            count.folders += 1;
            self.needed.insert(path.to_path_buf());
        }
        Ok(needed)
    }
}

/// For a dialog. `None` if it has been stopped.
pub fn count(paths: &[PathBuf], options: &CopyOptions, stop: &dyn Fn() -> bool) -> Option<Count> {
    let mut filter = Filter::new(options).unwrap_or(Filter { only: None, except: None, needed: HashSet::new() });
    let mut all = Count::default();
    for p in paths {
        filter.walk(p, &mut all, &mut |_, _| if stop() { Err(()) } else { Ok(()) }).ok()?;
    }
    Some(all)
}
