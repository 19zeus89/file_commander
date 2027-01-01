//! Which files of the chosen ones are copied: masks for names, and what is counted
//! before anything starts.

use crate::fs;
use crate::mask::MaskList;
use crate::tr;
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
    /// Read the copy again and compare it with the original.
    #[serde(deserialize_with = "on_or_off")]
    pub verify: bool,
    pub attributes: bool,
    pub folder_times: bool,
}

impl CopyOptions {
    /// What is not as usual, for a dialog that does not show the options themselves.
    pub fn told(&self) -> Vec<String> {
        let named = |label: &str, text: &str| (!text.trim().is_empty()).then(|| format!("{}: {}", tr(label), text.trim()));
        let on = |is: bool, text: &str| is.then(|| tr(text));
        let all = [
            named("Only these files", &self.only),
            named("Except", &self.except),
            on(self.verify, "The copy is read again and compared"),
            on(!self.attributes, "Without the attributes"),
            on(!self.folder_times, "Without the dates of folders"),
        ];
        all.into_iter().flatten().collect()
    }
}

impl Default for CopyOptions {
    fn default() -> Self {
        CopyOptions { only: String::new(), except: String::new(), verify: false, attributes: true, folder_times: true }
    }
}

/// Older versions have written the name of a checksum, or nothing.
fn on_or_off<'a, D: serde::Deserializer<'a>>(d: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Any {
        Switch(bool),
        Name(Option<String>),
    }
    Ok(match Any::deserialize(d)? {
        Any::Switch(on) => on,
        Any::Name(name) => name.is_some(),
    })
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
