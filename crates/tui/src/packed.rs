//! Work inside of archives: changes in zip files and copies that are edited and put
//! back.

use crate::app::App;
use crate::dialog::Dialog;
use commander_core::archive::{self, Change, PackOptions, NAME_ENCODINGS};
use commander_core::ops::{Job, Op};
use commander_core::{drives::DriveKind, fs, fsutil, image, tr, vfs, Entry, Location};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A file of an archive that is edited in a copy.
#[derive(Clone)]
pub struct Working {
    file: PathBuf,
    inner: String,
    copy: PathBuf,
    /// The size and the checksum in the archive when it was unpacked.
    sum: Option<(u64, u32)>,
    stamp: Option<(SystemTime, u64)>,
}

fn stamp(copy: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(copy).ok()?;
    Some((m.modified().ok()?, m.len()))
}

impl App {
    /// The archive that is shown if something can be changed in it.
    fn changeable(&mut self) -> Option<(PathBuf, String)> {
        let Location::Archive { file, inner } = self.tab(self.active).location.clone() else { return None };
        if archive::is_changeable(&file, &inner) {
            return Some((file, inner));
        }
        self.info(&tr("Not supported"), tr("Only zip archives can be changed, and only if they are not in another archive."));
        None
    }

    fn change_archive(&mut self, file: PathBuf, change: Change, focus: String) {
        let side = self.active;
        let op = Op::spawn(Job::ChangeArchive { file, change });
        self.run_op(op, Some(Box::new(move |app, p| {
            if p.errors.is_empty() && !p.cancelled {
                app.refresh_on(side, focus);
            }
        })));
    }

    pub fn rename_packed(&mut self, e: Entry) {
        let Some((file, _)) = self.changeable() else { return };
        Dialog::new(tr("Rename"))
            .text(&tr("New name"), &e.name)
            .buttons(&["Rename", "Cancel"])
            .accept(self, move |app, r| {
                let new = r.text(0).trim().to_string();
                if new.is_empty() || new == e.name {
                    return;
                }
                if new.contains(['/', '\\']) {
                    return app.error(tr("This name cannot be used"));
                }
                let old = e.path.to_string_lossy().replace('\\', "/");
                let to = old.rsplit_once('/').map_or(new.clone(), |(dir, _)| format!("{dir}/{new}"));
                app.change_archive(file, Change { rename: vec![(old, to)], ..Default::default() }, new);
            });
    }

    pub fn make_dir_packed(&mut self) {
        let Some((file, inner)) = self.changeable() else { return };
        Dialog::new(tr("New folder")).text(&tr("Name"), "").buttons(&["Create", "Cancel"]).accept(self, move |app, r| {
            let name = r.text(0).replace('\\', "/");
            let name = name.trim().trim_matches('/');
            if name.is_empty() {
                return;
            }
            let path = if inner.is_empty() { name.to_string() } else { format!("{inner}/{name}") };
            let first = name.split('/').next().unwrap_or(name).to_string();
            app.change_archive(file, Change { folders: vec![path], ..Default::default() }, first);
        });
    }

    // ------------------------------------------------------------ Copies

    pub fn edit_packed(&mut self, inner: PathBuf) {
        if let Some((file, _)) = self.changeable() {
            let path = inner.to_string_lossy().replace('\\', "/");
            self.unpack_temporarily(inner, move |app, copy| app.edit_copy(file, path, copy));
        }
    }

    /// Opens the copy of a file in an archive.
    pub fn edit_copy(&mut self, file: PathBuf, inner: String, copy: PathBuf) {
        match archive::sum(&file, &inner) {
            Ok(sum) => {
                self.working.push(Working { stamp: stamp(&copy), file, inner, copy: copy.clone(), sum });
                self.edit(&copy);
            }
            Err(e) => self.io_error(&file, &e),
        }
    }

    pub fn new_packed_file(&mut self) {
        let Some((file, inner)) = self.changeable() else { return };
        Dialog::new(tr("New file")).text(&tr("Name"), "").buttons(&["Create", "Cancel"]).accept(self, move |app, r| {
            let name = r.text(0).trim().to_string();
            if name.is_empty() {
                return;
            }
            let path = if inner.is_empty() { name.clone() } else { format!("{inner}/{name}") };
            let there = archive::index(&file).is_ok_and(|i| i.items.iter().any(|i| i.path.eq_ignore_ascii_case(&path)));
            if there {
                return app.error(tr("The archive already has a file or a folder with this name"));
            }
            if name.contains(['/', '\\']) || archive::safe_path(&name) != Some(PathBuf::from(&name)) {
                return app.error(tr("This name cannot be used"));
            }
            match fsutil::temp_dir().and_then(|d| std::fs::write(d.join(&name), "").map(|()| d.join(&name))) {
                Ok(copy) => app.edit_copy(file, path, copy),
                Err(e) => app.io_error(&file, &e),
            }
        });
    }

    /// Puts the copies that have been saved into their archives.
    pub fn put_back_saved(&mut self) {
        for i in 0..self.working.len() {
            let now = stamp(&self.working[i].copy);
            if now.is_none() || now == self.working[i].stamp {
                continue;
            }
            self.working[i].stamp = now;
            let w = self.working[i].clone();
            match archive::sum(&w.file, &w.inner) {
                Ok(now) if now == w.sum => self.replace_packed(w),
                Ok(_) => Dialog::new(tr("Another program has changed the archive"))
                    .message(format!("{}\n{}\n\n{}", fs::show(&w.file), w.inner, tr("The file in it is not the one that you have opened.")))
                    .error(true)
                    .buttons(&["Replace", "Cancel"])
                    .accept(self, move |app, _| app.replace_packed(w)),
                Err(e) => self.io_error(&w.file, &e),
            }
        }
    }

    fn replace_packed(&mut self, w: Working) {
        let job = Job::Pack {
            sources: vec![w.copy.clone()],
            target: w.file.clone(),
            prefix: w.inner.rsplit_once('/').map_or("", |(dir, _)| dir).to_string(),
            options: PackOptions::default(),
            moving: false,
        };
        self.run_op(Op::spawn(job), Some(Box::new(move |app, p| {
            if p.cancelled || !p.errors.is_empty() {
                let text = tr("The archive is as it was. Your version is here:");
                return app.info(&tr("Not saved in the archive"), format!("{text}\n{}", fs::show(&w.copy)));
            }
            let sum = archive::sum(&w.file, &w.inner).ok().flatten();
            for other in app.working.iter_mut().filter(|o| o.copy == w.copy) {
                other.sum = sum;
            }
        })));
    }

    // ------------------------------------------------------------ Names and discs

    /// In which encoding the names of the shown archive are.
    pub fn archive_names(&mut self) {
        let side = self.active;
        let Location::Archive { file, inner } = self.tab(side).location.clone() else {
            return self.info(&tr("Encoding of the names"), tr("This works only in an archive"));
        };
        // The names of an archive in an archive are its own.
        let last = match vfs::last_archive(&file, &inner) {
            Ok(l) => l,
            Err(e) => return self.io_error(&file, &e),
        };
        let names = NAME_ENCODINGS.map(|n| if n.is_empty() { tr("Automatic") } else { n.into() });
        Dialog::new(tr("Encoding of the names"))
            .list(names.to_vec(), archive::names(&last))
            .buttons(&["OK", "Cancel"])
            .accept(self, move |app, r| {
                archive::set_names(&last, r.index(0));
                // The folders above may have other names now.
                app.go(side, Location::Archive { file, inner: String::new() }, None);
            });
    }

    /// The system makes a drive of an image, and the panel goes there.
    pub fn mount(&mut self, side: usize, path: PathBuf) {
        let from = self.tab(side).location.clone();
        let tx = self.sender.clone();
        std::thread::spawn(move || {
            let root = image::mount(&path);
            let _ = tx.send(Box::new(move |app: &mut App| match root {
                Ok(root) => {
                    app.load_drives();
                    if app.tab(side).location == from {
                        app.go(side, Location::Local(root), None);
                    }
                }
                Err(e) => app.io_error(&path, &e),
            }));
        });
    }

    /// Takes the disc out of the drive that is shown.
    pub fn eject(&mut self) {
        let dir = self.work_dir();
        let Some(drive) = self.drives.iter().find(|d| d.kind == DriveKind::Disc && d.has(&dir)).cloned() else {
            return self.info(&tr("Eject"), tr("The panel does not show a disc or an image"));
        };
        for side in 0..2 {
            if drive.has(&self.tab(side).location.work_dir()) {
                self.go(side, Location::Local(vfs::resolve_input(Path::new("."), "~")), None);
            }
        }
        let tx = self.sender.clone();
        std::thread::spawn(move || {
            let done = image::eject(&drive.path);
            let _ = tx.send(Box::new(move |app: &mut App| {
                if let Err(e) = done {
                    app.io_error(&drive.path, &e);
                }
                app.load_drives();
            }));
        });
    }
}
