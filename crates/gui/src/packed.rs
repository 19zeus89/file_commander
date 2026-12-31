//! Work inside of archives: changes in zip files, copies that are edited and put
//! back, and the dialogs of packing and unpacking.

use crate::app::{background, App};
use crate::dialogs::{Dialog, Menu, MenuItem};
use crate::files::{what, EXISTS};
use commander_core::archive::{self, Agreement, Change, PackOptions, NAME_ENCODINGS, PACK_FORMATS};
use commander_core::drives::DriveKind;
use commander_core::ops::{Job, Op};
use commander_core::packing::{self, Plan, FOLDERS};
use commander_core::{fs, fsutil, tr, vfs, Entry, Location};
use slint::{Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

/// A file of an archive that has been unpacked to look at it or to change it.
#[derive(Clone)]
struct Working {
    file: PathBuf,
    inner: String,
    copy: PathBuf,
    /// The size and the checksum in the archive when it was unpacked. `None` for a new
    /// file.
    sum: Option<(u64, u32)>,
    /// The copy as it was when it was last looked at.
    stamp: Option<(SystemTime, u64)>,
    /// Another program has it open, so nobody tells when it is saved.
    watched: bool,
}

thread_local! {
    static WORKING: RefCell<Vec<Working>> = Default::default();
    static WATCH: Timer = Default::default();
}

fn stamp(copy: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(copy).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn find(copy: &Path) -> Option<Working> {
    WORKING.with(|w| w.borrow().iter().find(|w| w.copy == copy).cloned())
}

fn update(copy: &Path, change: impl FnOnce(&mut Working)) {
    WORKING.with(|w| w.borrow_mut().iter_mut().find(|w| w.copy == copy).map(change));
}

/// Where a copy comes from, for the title of a window.
pub fn shown(path: &Path) -> String {
    match find(path) {
        Some(w) => format!("{}/{}", archive::shown(&w.file), w.inner).replace('/', std::path::MAIN_SEPARATOR_STR),
        None => fs::show(path),
    }
}

/// Remembers what a copy is a copy of.
pub fn track(file: PathBuf, inner: String, copy: PathBuf) {
    WORKING.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|w| w.copy != copy);
        let stamp = stamp(&copy);
        w.push(Working { file, inner, copy, sum: None, stamp, watched: false });
    });
}

impl App {
    /// The archive that is shown if something can be changed in it. The user is told
    /// why it cannot.
    fn changeable(self: &Rc<Self>, side: usize) -> Option<(PathBuf, String)> {
        let Location::Archive { file, inner } = self.location(side) else { return None };
        if archive::is_changeable(&file, &inner) {
            return Some((file, inner));
        }
        self.info(&tr("Not supported"), tr("Only zip archives can be changed, and only if they are not in another archive."));
        None
    }

    fn change_archive(self: &Rc<Self>, side: usize, file: PathBuf, change: Change, focus: String) {
        let op = Op::spawn(Job::ChangeArchive { file, change });
        self.run_op(op, Some(Box::new(move |app, p| {
            if !p.errors.is_empty() || p.cancelled {
                return;
            }
            let load = app.with_tab_mut(side, |t| {
                let mut load = t.refresh();
                load.focus_on(focus);
                load
            });
            app.start_load(side, load);
        })));
    }

    pub fn rename_packed(self: &Rc<Self>, side: usize) {
        let Some((file, _)) = self.changeable(side) else { return };
        let entry = self.with_tab(side, |t| t.current().filter(|e| !e.is_parent()).cloned());
        let Some(e) = entry else { return };
        Dialog::new(tr("Rename"))
            .text(&tr("New name"), e.name.as_str())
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
                app.change_archive(side, file, Change { rename: vec![(old, to)], ..Default::default() }, new);
            });
    }

    pub fn make_dir_packed(self: &Rc<Self>, side: usize) {
        let Some((file, inner)) = self.changeable(side) else { return };
        Dialog::new(tr("New folder")).text(&tr("Name"), "").buttons(&["Create", "Cancel"]).accept(self, move |app, r| {
            let name = r.text(0).replace('\\', "/");
            let name = name.trim().trim_matches('/');
            if name.is_empty() {
                return;
            }
            let path = if inner.is_empty() { name.to_string() } else { format!("{inner}/{name}") };
            let first = name.split('/').next().unwrap_or(name).to_string();
            app.change_archive(side, file, Change { folders: vec![path], ..Default::default() }, first);
        });
    }

    // ------------------------------------------------------------ Copies

    /// Changes a file of an archive in a copy of it.
    pub fn edit_packed(self: &Rc<Self>, side: usize, e: Entry) {
        if self.changeable(side).is_some() {
            self.unpack_temporarily(side, e.path, |app, copy| crate::viewer::edit(app, &copy));
        }
    }

    pub fn new_packed_file(self: &Rc<Self>, side: usize) {
        let Some((file, inner)) = self.changeable(side) else { return };
        let name = tr("New file") + ".txt";
        Dialog::new(tr("New file")).text(&tr("Name"), name).buttons(&["Create", "Cancel"]).accept(self, move |app, r| {
            let name = r.text(0).trim().to_string();
            let path = if inner.is_empty() { name.clone() } else { format!("{inner}/{name}") };
            let there = archive::index(&file).is_ok_and(|i| i.items.iter().any(|i| i.path.eq_ignore_ascii_case(&path)));
            if there {
                return app.error(tr("The archive already has a file or a folder with this name"));
            }
            let good = !name.contains(['/', '\\']) && archive::safe_path(&name) == Some(PathBuf::from(&name));
            if !good {
                return app.error(tr("This name cannot be used"));
            }
            let made = fsutil::temp_dir().and_then(|d| std::fs::write(d.join(&name), "").map(|()| d.join(&name)));
            match made {
                Ok(copy) => {
                    track(file, path, copy.clone());
                    crate::viewer::edit(app, &copy);
                    app.toast(tr("It gets into the archive when it is saved"));
                }
                Err(e) => app.io_error(&file, &e),
            }
        });
    }

    /// The editor opens a file. `other`: it is not our own one.
    pub fn editing(self: &Rc<Self>, path: &Path, other: bool) {
        let Some(w) = find(path) else { return };
        if !archive::is_changeable(&w.file, &w.inner) {
            return self.toast(tr("This is only a copy: what you change does not get into the archive"));
        }
        let sum = archive::sum(&w.file, &w.inner).ok().flatten();
        update(path, |w| (w.sum, w.watched) = (sum, w.watched || other));
        if !other {
            return;
        }
        let app = Rc::downgrade(self);
        WATCH.with(|t| {
            t.start(TimerMode::Repeated, Duration::from_millis(1500), move || {
                if let Some(app) = app.upgrade() {
                    app.look_at_copies();
                }
            });
        });
    }

    /// Another program does not tell when it has saved a copy.
    fn look_at_copies(self: &Rc<Self>) {
        // One question at a time.
        if self.dialog.borrow().is_some() {
            return;
        }
        let list: Vec<Working> = WORKING.with(|w| w.borrow().iter().filter(|w| w.watched).cloned().collect());
        for w in list {
            let now = stamp(&w.copy);
            if now.is_none() || now == w.stamp {
                continue;
            }
            // It may still be written.
            if now.is_some_and(|n| n.0.elapsed().is_ok_and(|e| e < Duration::from_secs(1))) {
                continue;
            }
            update(&w.copy, |w| w.stamp = now);
            let text = format!("{}\n\n{}", shown(&w.copy), tr("The copy has been changed in another program."));
            return Dialog::new(tr("Put the changed file into the archive?"))
                .message(text)
                .buttons(&["Put into the archive", "Not now"])
                .accept(self, move |app, _| app.put_back(&w.copy));
        }
    }

    /// A copy has been saved, so the file in the archive has to be replaced.
    pub fn put_back(self: &Rc<Self>, copy: &Path) {
        let Some(w) = find(copy) else { return };
        if !archive::is_changeable(&w.file, &w.inner) {
            return;
        }
        update(copy, |w| w.stamp = stamp(&w.copy));
        let (file, inner) = (w.file.clone(), w.inner.clone());
        background(move || archive::sum(&file, &inner), move |app, now| match now {
            Ok(now) if now == w.sum => app.replace_packed(w),
            Ok(_) => Dialog::new(tr("Another program has changed the archive"))
                .message(format!("{}\n\n{}", shown(&w.copy), tr("The file in it is not the one that you have opened.")))
                .danger(true)
                .buttons(&["Replace", "Cancel"])
                .accept(app, move |app, _| app.replace_packed(w)),
            Err(e) => app.io_error(&w.file, &e),
        });
    }

    fn replace_packed(self: &Rc<Self>, w: Working) {
        let prefix = w.inner.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
        let job = Job::Pack {
            sources: vec![w.copy.clone()],
            target: w.file.clone(),
            prefix,
            options: PackOptions::default(),
            moving: false,
        };
        self.run_op(Op::spawn(job), Some(Box::new(move |app, p| {
            if p.cancelled || !p.errors.is_empty() {
                let text = tr("The archive is as it was. Your version is here:");
                return app.info(&tr("Not saved in the archive"), format!("{text}\n{}", fs::show(&w.copy)));
            }
            let sum = archive::sum(&w.file, &w.inner).ok().flatten();
            update(&w.copy, |w| w.sum = sum);
            app.toast(format!("{}: {}", tr("Saved in the archive"), w.inner));
        })));
    }

    // ------------------------------------------------------------ Names

    /// In which encoding the names of the shown archive are.
    pub fn names_menu(self: &Rc<Self>) {
        let side = self.active.get();
        let Location::Archive { file, inner } = self.location(side) else {
            return self.toast(tr("This works only in an archive"));
        };
        // The names of an archive in an archive are its own.
        let last = match vfs::last_archive(&file, &inner) {
            Ok(l) => l,
            Err(e) => return self.io_error(&file, &e),
        };
        let now = archive::names(&last);
        let items = NAME_ENCODINGS.iter().enumerate().map(|(i, name)| {
            let (file, last) = (file.clone(), last.clone());
            MenuItem::new(encoding_title(name), move |app| {
                archive::set_names(&last, i);
                // The folders above may have other names now.
                app.go(side, Location::Archive { file: file.clone(), inner: String::new() }, None);
            })
            .checked(i == now)
        });
        let (x, y) = self.menu_place(side);
        let menu = Menu { title: tr("Encoding of the names"), items: items.collect(), width: 320.0, ..Default::default() };
        self.show_menu(menu, x, y, now);
    }

    /// The first look into an archive with names that may be wrong.
    pub fn told_about_names(self: &Rc<Self>, file: &Path) {
        thread_local!(static TOLD: RefCell<Vec<PathBuf>> = Default::default());
        let new = TOLD.with(|t| !t.borrow().iter().any(|f| f == file));
        if new && archive::names(file) == 0 && archive::index(file).is_ok_and(|i| i.unsure) {
            TOLD.with(|t| t.borrow_mut().push(file.into()));
            self.toast(tr("The names in this archive may be shown wrongly. Their encoding can be chosen in the menu “Commands”."));
        }
    }

    /// Takes the disc out of the drive that is shown.
    pub fn eject_shown(self: &Rc<Self>) {
        match self.drive_of(&self.work_dir()).filter(|d| d.kind == DriveKind::Disc) {
            Some(d) => self.eject(d.path),
            None => self.toast(tr("The panel does not show a disc or an image")),
        }
    }

    // ------------------------------------------------------------ Packing

    pub fn pack_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        let location = self.location(side);
        if location.is_archive() {
            return self.not_in_archives();
        }
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        let name = match &targets[..] {
            [one] => one.stem().to_string(),
            _ => location.title().trim_end_matches([':', '\\', '/']).to_string(),
        };
        let name = if name.is_empty() { "archive".to_string() } else { name };
        let folder = self.location(1 - side).work_dir();
        let form = PackForm {
            name: fs::show(&fs::child(&folder, &format!("{name}.zip"))),
            folder: fs::show(&folder),
            level: 2,
            ..Default::default()
        };
        self.ask_pack(targets, location.work_dir(), form);
    }

    fn ask_pack(self: &Rc<Self>, targets: Vec<Entry>, base: PathBuf, form: PackForm) {
        let formats: Vec<String> = PACK_FORMATS.iter().map(|s| s.to_string()).collect();
        let levels = ["Store", "Fast", "Normal", "Best"].map(tr);
        let folders = FOLDERS.map(|f| tr(f.0));
        let sources = Self::sources(&targets);
        let (from, plan) = (base.clone(), Plan::new(sources.clone()));
        let same = Agreement::new(form.format);
        let many = targets.len() > 1;
        let mut dialog = Dialog::new(tr("Pack files"))
            .message(what(&targets))
            .width(560.0)
            .text(&tr("Archive"), form.name.as_str())
            .hidden(form.each)
            .text(&tr("Folder for the archives"), form.folder.as_str())
            .hidden(!form.each)
            .combo(&tr("Format"), &formats, form.format)
            .combo(&tr("Compression"), &levels, form.level)
            .combo(&tr("Folders in the archive"), &folders, form.folders)
            .password(&tr("Password (zip and 7z)"))
            .check(&tr("Each item to its own archive"), form.each)
            .hidden(!many)
            .check(&tr("Delete the files after packing"), form.moving)
            .note("")
            .follow(move |f| {
                let mut form = PackForm::read(f);
                (f[0].hidden, f[1].hidden) = (form.each, !form.each);
                if !form.each {
                    (form.name, form.format) = same.settle(&form.name, form.format);
                    f[0].value = form.name.as_str().into();
                    f[2].index = form.format as i32;
                }
                f[8].label = match form.each {
                    true => plan.each(&vfs::resolve_input(&from, &form.folder), form.format),
                    false => plan.one(&form.target(&from), form.folders),
                }
                .into();
            })
            .buttons(&["Pack", "Cancel"]);
        dialog.fields[5].value = form.password.into();
        dialog.accept(self, move |app, r| {
            let form = PackForm::read(&r.fields);
            let target = form.target(&base);
            let secret = !form.password.is_empty();
            let first = if form.each { Path::new("a").with_extension(PACK_FORMATS[form.format]) } else { target.clone() };
            if secret && !archive::can_encrypt(&first) {
                app.error(tr("Only zip and 7z archives can have a password"));
                // Nothing that has been typed is lost.
                return app.ask_pack(targets, base, form);
            }
            let options = PackOptions {
                level: [0, 3, 6, 9][form.level],
                password: Some(form.password).filter(|_| secret),
                folders: FOLDERS[form.folders].1,
            };
            let moving = form.moving;
            let job = if form.each {
                let pairs = Plan::new(sources).pairs(&vfs::resolve_input(&base, &form.folder), form.format);
                Job::PackEach { pairs, options, moving }
            } else {
                Job::Pack { sources, target, prefix: String::new(), options, moving }
            };
            app.start_job(job, false);
        });
    }

    // ------------------------------------------------------------ Unpacking

    pub fn extract_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        // Inside an archive the usual copying does the same.
        if self.location(side).is_archive() {
            return self.copy_dialog(false, false);
        }
        let files: Vec<PathBuf> = self
            .targets()
            .into_iter()
            .filter(|e| !e.is_dir() && archive::can_open(&e.path))
            .map(|e| e.path)
            .collect();
        if files.is_empty() {
            return self.info(&tr("Extract files"), tr("There are no archives among the selected files."));
        }
        let base = self.work_dir();
        let dest = self.location(1 - side).work_dir();
        let options: Vec<String> = EXISTS.iter().map(|e| tr(e.0)).collect();
        let message = match &files[..] {
            [one] => fs::show_name(one.file_name().unwrap_or_default()),
            _ => format!("{}: {}", tr("Archives"), files.len()),
        };
        // What is in it can take a while to find out.
        let one = match &files[..] {
            [one] => Some(one.clone()),
            _ => None,
        };
        let known = one.as_deref().map_or(0, archive::names);
        let (unsure, last) = (Rc::new(Cell::new(known > 0)), Cell::new(usize::MAX));
        let encodings = NAME_ENCODINGS.map(encoding_title);
        let app = Rc::downgrade(self);
        Dialog::new(tr("Extract files"))
            .message(message)
            .width(560.0)
            .text(&tr("To"), fs::show(&dest))
            .combo(&tr("If the file exists"), &options, 0)
            .check(&tr("Each archive to its own folder"), files.len() > 1)
            .combo(&tr("Encoding of the names"), &encodings, known)
            .hidden(true)
            .note("")
            .hidden(one.is_none())
            .follow(move |f| {
                f[3].hidden = !unsure.get();
                let (Some(file), Some(app)) = (one.clone(), app.upgrade()) else { return };
                let chosen = f[3].index.max(0) as usize;
                if last.replace(chosen) == chosen {
                    return;
                }
                if archive::names(&file) != chosen {
                    archive::set_names(&file, chosen);
                }
                f[4].label = tr("Reading…").into();
                let (unsure, generation) = (unsure.clone(), app.generation.get());
                background(move || archive::index(&file), move |app, index| {
                    let text = match index {
                        Ok(i) => {
                            unsure.set(unsure.get() || i.unsure);
                            packing::contents(&i, |n| app.cfg.borrow().settings.size(n))
                        }
                        Err(e) => commander_core::ops::describe(&e),
                    };
                    app.dialog_note(generation, 4, text);
                });
            })
            .buttons(&["Extract", "Cancel"])
            .accept(self, move |app, r| {
                let dest = vfs::resolve_input(&base, &r.text(0));
                let many = files.len() > 1;
                for file in files {
                    let name = fs::show_name(file.file_name().unwrap_or_default());
                    let stem = match archive::stem(&name) {
                        s if s == name => commander_core::entry::split_ext(&name).0,
                        s => s,
                    };
                    let dest = if r.checked(2) { fs::child(&dest, stem) } else { dest.clone() };
                    let job = Job::Extract {
                        file,
                        base: String::new(),
                        picks: Vec::new(),
                        dest,
                        exists: EXISTS[r.index(1)].1,
                        moving: false,
                    };
                    app.start_job(job, many);
                }
            });
    }
}

fn encoding_title(name: &str) -> String {
    if name.is_empty() { tr("Automatic") } else { name.into() }
}

/// What the dialog of packing shows.
#[derive(Clone, Default)]
struct PackForm {
    name: String,
    folder: String,
    format: usize,
    level: usize,
    folders: usize,
    password: String,
    each: bool,
    moving: bool,
}

impl PackForm {
    fn target(&self, base: &Path) -> PathBuf {
        vfs::resolve_input(base, &archive::full_name(&self.name, self.format))
    }

    fn read(f: &[commander_ui::Field]) -> PackForm {
        let index = |i: usize| f[i].index.max(0) as usize;
        PackForm {
            name: f[0].value.to_string(),
            folder: f[1].value.to_string(),
            format: index(2),
            level: index(3),
            folders: index(4),
            password: f[5].value.to_string(),
            each: f[6].checked,
            moving: f[7].checked,
        }
    }
}
