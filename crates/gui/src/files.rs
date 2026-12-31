//! Commands that work with the marked files.

use crate::app::{background, App};
use crate::dialogs::Dialog;
use commander_core::archive::{self, Agreement, PackOptions, PACK_FORMATS};
use commander_core::checksum::Algo;
use commander_core::filter::{self, CopyOptions};
use commander_core::listing;
use commander_core::ops::{self, AttrChange, DeleteMode, Exists, Job, Op};
use commander_core::{clip, format, fs, fsutil, tr, vfs, Entry, Location};
use commander_ui::Field;
use std::cell::RefCell;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const EXISTS: [(&str, Exists); 6] = [
    ("Ask", Exists::Ask),
    ("Overwrite", Exists::Overwrite),
    ("Skip", Exists::Skip),
    ("Overwrite older", Exists::OverwriteOlder),
    ("Rename", Exists::AutoRename),
    ("Overwrite smaller", Exists::OverwriteSmaller),
];

/// "3 files" would need plural forms in every language; this does not.
fn what(list: &[Entry]) -> String {
    match list {
        [one] => one.name.clone(),
        _ => format!("{}: {}", tr("Items"), list.len()),
    }
}

fn names(list: &[Entry], from: &Location) -> String {
    let mut s: Vec<String> = list.iter().take(8).map(|e| from.label(e)).collect();
    if list.len() > 8 {
        s.push("…".into());
    }
    s.join("\n")
}

/// The ways to check a copy; the first one after "No" is the usual one.
const CHECKS: [Algo; 5] = [Algo::Sha256, Algo::Sha512, Algo::Sha1, Algo::Md5, Algo::Crc32];

/// The places of the fields in the dialog of copying, behind the switch for them.
const MORE: usize = 3;
const ONLY: usize = 4;
const EXCEPT: usize = 5;
const COUNT: usize = 6;
const VERIFY: usize = 7;
const ATTRIBUTES: usize = 8;
const FOLDER_TIMES: usize = 9;

/// Adds the fields for [`CopyOptions`] to the dialog of copying.
fn more_options(app: &Rc<App>, d: Dialog, sources: Vec<PathBuf>, options: &CopyOptions) -> Dialog {
    // What is not as usual must not work unseen.
    let open = *options != CopyOptions::default();
    let mut checks = vec![tr("No")];
    checks.extend(CHECKS.iter().map(|a| a.name().to_string()));
    let check = options.verify.and_then(|v| CHECKS.iter().position(|c| *c == v)).map_or(0, |i| i + 1);
    let sources = Arc::new(sources);
    // What is counted now, and how to stop that.
    let counting: RefCell<(String, Arc<AtomicBool>)> = Default::default();
    let weak = Rc::downgrade(app);
    let follow = move |f: &mut [Field]| {
        let open = f[MORE].checked;
        for field in &mut f[ONLY..=FOLDER_TIMES] {
            field.hidden = !open;
        }
        let (only, except) = (f[ONLY].value.trim().to_string(), f[EXCEPT].value.trim().to_string());
        f[COUNT].hidden = !open || only.is_empty() && except.is_empty();
        let key = if f[COUNT].hidden { String::new() } else { format!("{only}|{except}") };
        let mut now = counting.borrow_mut();
        if now.0 == key {
            return;
        }
        now.1.store(true, Ordering::Relaxed);
        *now = (key.clone(), Default::default());
        let Some(app) = weak.upgrade().filter(|_| !key.is_empty()) else { return };
        f[COUNT].label = tr("Counting…").into();
        let (stop, sources, generation) = (now.1.clone(), sources.clone(), app.generation.get());
        let options = CopyOptions { only, except, ..Default::default() };
        // Not for every letter.
        slint::Timer::single_shot(Duration::from_millis(350), move || {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let s = stop.clone();
            let work = move || filter::count(&sources, &options, &|| s.load(Ordering::Relaxed));
            background(work, move |app, count| {
                if let Some(count) = count.filter(|_| !stop.load(Ordering::Relaxed)) {
                    app.dialog_note(generation, COUNT, counted(&count, |n| app.cfg.borrow().settings.size(n)));
                }
            });
        });
    };
    d.check(&tr("More options"), open)
        .text(&tr("Only these files, for example *.jpg; *.png"), options.only.as_str())
        .hidden(!open)
        .text(&tr("Except these files and folders"), options.except.as_str())
        .hidden(!open)
        .note("")
        .hidden(true)
        .combo(&tr("Read the copy again and compare it"), &checks, check)
        .hidden(!open)
        .check(&tr("Keep the attributes"), options.attributes)
        .hidden(!open)
        .check(&tr("Keep the dates of folders"), options.folder_times)
        .hidden(!open)
        .follow(follow)
}

fn counted(c: &filter::Count, size: impl Fn(u64) -> String) -> String {
    format!(
        "{}: {} ({}), {}: {}, {}: {}",
        tr("Files"),
        c.files,
        size(c.bytes),
        tr("Folders"),
        c.folders,
        tr("Left out"),
        c.left_out
    )
}

fn write_table(path: PathBuf, files: Vec<Entry>, separator: char) {
    let p = path.clone();
    background(move || fs::write(&p, listing::csv(&files, separator)), move |app, res| match res {
        Ok(()) => {
            app.toast(format!("{}: {}", tr("Saved"), fs::show(&path)));
            app.refresh(0);
            app.refresh(1);
        }
        Err(e) => app.io_error(&path, &e),
    });
}

/// What the dialog of packing shows.
struct PackForm {
    name: String,
    format: usize,
    level: usize,
    password: String,
    moving: bool,
}

impl App {
    pub fn targets(&self) -> Vec<Entry> {
        self.with_tab(self.active.get(), |t| t.targets().into_iter().cloned().collect())
    }

    fn not_in_archives(self: &Rc<Self>) {
        self.info(&tr("Not supported"), tr("This does not work inside an archive."));
    }

    fn sources(targets: &[Entry]) -> Vec<PathBuf> {
        targets.iter().map(|e| e.path.clone()).collect()
    }

    fn inner(targets: &[Entry]) -> Vec<String> {
        targets.iter().map(|e| e.path.to_string_lossy().replace('\\', "/")).collect()
    }

    // ------------------------------------------------------------ Copy, move

    pub fn copy_dialog(self: &Rc<Self>, moving: bool, same_panel: bool) {
        let side = self.active.get();
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        let to = self.location(if same_panel { side } else { 1 - side });
        self.transfer(self.location(side), targets, to, moving, same_panel);
    }

    /// Copies, extracts or packs, depending on where the files are and go.
    pub fn transfer(
        self: &Rc<Self>,
        from: Location,
        targets: Vec<Entry>,
        to: Location,
        moving: bool,
        with_name: bool,
    ) {
        if let Location::Archive { file, inner } = to {
            if from.is_archive() {
                return self.not_in_archives();
            }
            if !archive::is_editable(&file) {
                return self.info(
                    &tr("Not supported"),
                    tr("Files can be added only to existing zip archives."),
                );
            }
            let app = self.clone();
            let title = tr(if moving { "Move to the archive" } else { "Add to the archive" });
            return Dialog::new(title)
                .message(format!("{}\n→ {}", what(&targets), fs::show(&file)))
                .buttons(&["OK", "Cancel"])
                .accept(&app, move |app, _| {
                    let job = Job::Pack {
                        sources: Self::sources(&targets),
                        target: file,
                        prefix: inner,
                        options: PackOptions::default(),
                        moving,
                    };
                    app.start_job(job, false);
                });
        }
        if from.is_archive() && moving {
            return self.not_in_archives();
        }
        let dir = to.work_dir();
        let mut text = fs::show(&dir);
        if !text.ends_with(['/', '\\']) {
            text.push(if fs::is_remote(&dir) { '/' } else { MAIN_SEPARATOR });
        }
        if with_name && targets.len() == 1 {
            text += &targets[0].name;
        }
        let base = from.work_dir();
        let subject = what(&targets);
        let archived = from.is_archive();
        let sources = Self::sources(&targets);
        let start = move |text: String, exists: Exists, queue: bool, options: CopyOptions| {
            let count = targets.len();
            // The target may be on a slow disk or another computer.
            background(move || ops::parse_target(&base, &text, count), move |app, (dest, rename)| {
                let job = match &from {
                    Location::Archive { file, inner } => {
                        // A new name is not possible here: it becomes a directory.
                        let dest = rename.map_or(dest.clone(), |n| fs::child(&dest, &n));
                        Job::Extract {
                            file: file.clone(),
                            base: inner.clone(),
                            picks: Self::inner(&targets),
                            dest,
                            exists,
                        }
                    }
                    _ => Job::Copy { sources: Self::sources(&targets), dest, rename, exists, moving, options },
                };
                app.start_job(job, queue);
            });
        };
        let usual = self.cfg.borrow().copying.clone();
        if !self.cfg.borrow().settings.confirm_copy && !with_name {
            return start(text, Exists::Ask, false, usual);
        }
        let title = tr(if moving { "Move" } else { "Copy" });
        let options: Vec<String> = EXISTS.iter().map(|e| tr(e.0)).collect();
        let mut d = Dialog::new(title)
            .message(subject)
            .width(560.0)
            .text(&tr("To"), text)
            .combo(&tr("If the file exists"), &options, 0)
            .check(&tr("Wait for the other operations"), self.has_ops());
        if !archived {
            d = more_options(self, d, sources, &usual);
        }
        d.buttons(&[if moving { "Move" } else { "Copy" }, "Cancel"]).accept(self, move |app, r| {
            let mut options = CopyOptions::default();
            if !archived && r.checked(MORE) {
                options = CopyOptions {
                    only: r.text(ONLY).trim().into(),
                    except: r.text(EXCEPT).trim().into(),
                    verify: r.index(VERIFY).checked_sub(1).map(|i| CHECKS[i]),
                    attributes: r.checked(ATTRIBUTES),
                    folder_times: r.checked(FOLDER_TIMES),
                };
            }
            if !archived {
                // Masks are meant for one time.
                let kept = CopyOptions { only: String::new(), except: String::new(), ..options.clone() };
                if app.cfg.borrow().copying != kept {
                    app.cfg.borrow_mut().copying = kept;
                    app.save();
                }
            }
            if !r.text(0).trim().is_empty() {
                start(r.text(0), EXISTS[r.index(1)].1, r.checked(2), options);
            }
        });
    }

    pub fn rename_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        if self.location(side).is_archive() {
            return self.not_in_archives();
        }
        let entry = self.with_tab(side, |t| t.current().filter(|e| !e.is_parent()).cloned());
        let Some(e) = entry else { return };
        // The flat view shows a part of the path as well.
        let old = e.path.file_name().map_or_else(|| e.name.clone(), fs::show_name);
        Dialog::new(tr("Rename"))
            .text(&tr("New name"), old.as_str())
            .buttons(&["Rename", "Cancel"])
            .accept(self, move |app, r| {
                let name = r.text(0);
                let name = name.trim();
                if name.is_empty() || name == old {
                    return;
                }
                let to = fs::child(fs::parent(&e.path).unwrap_or(Path::new("")), name);
                let new = fs::show_name(to.file_name().unwrap_or_default());
                let op = Op::spawn(Job::Rename(vec![(e.path, to)]));
                app.run_op(op, Some(Box::new(move |app, p| {
                    if !p.errors.is_empty() || p.cancelled {
                        return;
                    }
                    let load = app.with_tab_mut(side, |t| {
                        let mut load = t.refresh();
                        load.focus_on(new);
                        load
                    });
                    app.start_load(side, load);
                })));
            });
    }

    pub fn make_dir_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        if self.location(side).is_archive() {
            return self.not_in_archives();
        }
        let base = self.work_dir();
        let name = self.with_tab(side, |t| {
            t.current().filter(|e| !e.is_parent()).map(|e| e.stem().to_string())
        });
        // The name, the switch, the lines and what a bar means in them.
        Dialog::new(tr("New folder"))
            .text(&tr("Name"), name.unwrap_or_default())
            .check(&tr("Several folders"), false)
            .area(&tr("Names, one in each line"))
            .hidden(true)
            .check(&tr("“|” separates names, too"), false)
            .hidden(true)
            .follow(|f| {
                let several = f[1].checked;
                if several && !f[0].hidden {
                    f[2].value = f[0].value.clone();
                }
                f[0].hidden = several;
                f[2].hidden = !several;
                f[3].hidden = !several;
            })
            .buttons(&["Create", "Cancel"])
            .accept(self, move |_, r| {
                let list = match r.checked(1) {
                    true => listing::names(&r.text(2), r.checked(3)),
                    false => vec![r.text(0)],
                };
                let list: Vec<PathBuf> =
                    list.iter().filter(|t| !t.trim().is_empty()).map(|t| vfs::resolve_input(&base, t)).collect();
                if list.is_empty() {
                    return;
                }
                let work = move || {
                    // Each one is tried, whatever happens to the others.
                    let made = |p: &PathBuf| match fs::symlink_metadata(p) {
                        Ok(_) => Err(tr("A file or folder with this name already exists")),
                        Err(_) => fs::create_dir_all(p).map_err(|e| ops::describe_fully(p, &e)),
                    };
                    let res: Vec<_> = list.iter().map(made).collect();
                    (list, res)
                };
                background(work, move |app, (list, res)| {
                    let mut problems = Vec::new();
                    let mut first = None;
                    for (path, res) in list.iter().zip(&res) {
                        match res {
                            Ok(()) if first.is_none() => {
                                let name = path.strip_prefix(&base).ok().and_then(|p| p.iter().next());
                                first = Some(name.map(fs::show_name));
                            }
                            Ok(()) => {}
                            Err(why) => problems.push(format!("{}\n{why}", fs::show(path))),
                        }
                    }
                    if let Some(first) = first {
                        let load = app.with_tab_mut(side, |t| {
                            let mut load = t.refresh();
                            if let Some(first) = first {
                                load.focus_on(first);
                            }
                            load
                        });
                        app.start_load(side, load);
                    }
                    match problems.as_slice() {
                        [] => {}
                        [one] => app.error(one),
                        all => Dialog::new(tr("Some folders have not been created"))
                            .report(all.join("\n\n"))
                            .buttons(&["OK"])
                            .show(app, |_, _| {}),
                    }
                });
            });
    }

    /// The paths of the chosen files as seen from the folder of the other panel.
    pub fn copy_relative_paths(self: &Rc<Self>) {
        let side = self.active.get();
        if self.location(side).is_archive() || self.location(1 - side).is_archive() {
            return self.not_in_archives();
        }
        let from = self.location(1 - side).work_dir();
        let list: Option<Vec<String>> =
            self.targets().iter().map(|e| listing::relative(&from, &e.path).map(|p| fs::show(&p))).collect();
        match list {
            Some(l) if l.is_empty() => self.toast(tr("No files are selected")),
            Some(l) => self.copy_text(&l.join("\n")),
            None => self.info(
                &tr("Not possible"),
                tr("There is no relative path between the panels: they are on different drives or computers."),
            ),
        }
    }

    /// The paths by which other computers find the chosen files.
    pub fn copy_network_paths(self: &Rc<Self>) {
        if self.location(self.active.get()).is_archive() {
            return self.not_in_archives();
        }
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        // Windows may ask the network.
        background(
            move || targets.iter().map(|e| listing::unc(&e.path)).collect::<Option<Vec<_>>>(),
            |app, list| match list {
                Some(l) => app.copy_text(&l.join("\n")),
                None => app.info(
                    &tr("Not possible"),
                    tr("These files are not on a network drive, so they have no network path."),
                ),
            },
        );
    }

    /// Writes what the panel shows as a table.
    pub fn export_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        let location = self.location(side);
        let dir = location.work_dir();
        let (all, chosen) = self.with_tab(side, |t| {
            let all: Vec<Entry> = t.rows.iter().map(|&i| t.entries[i].clone()).filter(|e| !e.is_parent()).collect();
            (all, t.has_selection())
        });
        if all.is_empty() {
            return self.toast(tr("The list is empty"));
        }
        let name = dir.file_name().map_or_else(|| "files".into(), fs::show_name);
        let separators = [tr("Semicolon"), tr("Comma"), tr("Tabulator")];
        Dialog::new(tr("Save the list as a table (CSV)"))
            .width(560.0)
            .text(&tr("File"), fs::show(&fs::child(&dir, &format!("{name}.csv"))))
            .combo(&tr("Separator"), &separators, 0)
            .check(&tr("Only the selected files"), chosen)
            .hidden(!chosen)
            .buttons(&["Save", "Cancel"])
            .accept(self, move |_, r| {
                if r.text(0).trim().is_empty() {
                    return;
                }
                let path = vfs::resolve_input(&dir, &r.text(0));
                let files: Vec<Entry> = all.into_iter().filter(|e| !r.checked(2) || e.selected).collect();
                let separator = listing::SEPARATORS[r.index(1).min(2)];
                let p = path.clone();
                background(move || fs::exists(&p), move |app, there| {
                    if !there {
                        return write_table(path, files, separator);
                    }
                    Dialog::new(tr("The file already exists"))
                        .message(fs::show(&path))
                        .danger(true)
                        .buttons(&["Overwrite", "Cancel"])
                        .accept(app, move |_, _| write_table(path, files, separator));
                });
            });
    }

    pub fn delete_dialog(self: &Rc<Self>, other: bool, wipe: bool) {
        let side = self.active.get();
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        let location = self.location(side);
        if let Location::Archive { file, .. } = location.clone() {
            if !archive::is_editable(&file) {
                return self.info(
                    &tr("Not supported"),
                    tr("Files can be deleted only from zip archives."),
                );
            }
            return Dialog::new(tr("Delete from the archive"))
                .message(names(&targets, &location))
                .danger(true)
                .buttons(&["Delete", "Cancel"])
                .accept(self, move |app, _| {
                    app.start_job(Job::DeleteInArchive { file, picks: Self::inner(&targets) }, false);
                });
        }
        let (trash, confirm) = {
            let set = &self.cfg.borrow().settings;
            (set.delete_to_trash != other, set.confirm_delete)
        };
        // Another computer has no recycle bin that we could use.
        let trash = trash && !targets.iter().any(|e| fs::is_remote(&e.path));
        let mode = match (wipe, trash) {
            (true, _) => DeleteMode::Wipe,
            (_, true) => DeleteMode::Trash,
            _ => DeleteMode::Permanent,
        };
        let job = Job::Delete { paths: Self::sources(&targets), mode };
        // What cannot be restored is always confirmed.
        if !confirm && mode == DeleteMode::Trash {
            return self.start_job(job, false);
        }
        let title = match mode {
            DeleteMode::Trash => tr("Move to the recycle bin?"),
            DeleteMode::Permanent => tr("Delete permanently?"),
            DeleteMode::Wipe => tr("Overwrite and delete permanently?"),
        };
        Dialog::new(title)
            .message(if targets.len() > 1 {
                format!("{}\n\n{}", what(&targets), names(&targets, &location))
            } else {
                names(&targets, &location)
            })
            .danger(mode != DeleteMode::Trash)
            .buttons(&["Delete", "Cancel"])
            .accept(self, move |app, _| app.start_job(job, false));
    }

    // ------------------------------------------------------------ Archives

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
        let target = fs::child(&self.location(1 - side).work_dir(), &format!("{name}.zip"));
        let form = PackForm { name: fs::show(&target), format: 0, level: 2, password: String::new(), moving: false };
        self.ask_pack(targets, location.work_dir(), form);
    }

    fn ask_pack(self: &Rc<Self>, targets: Vec<Entry>, base: PathBuf, form: PackForm) {
        let formats: Vec<String> = PACK_FORMATS.iter().map(|s| s.to_string()).collect();
        let levels = ["Store", "Fast", "Normal", "Best"].map(tr);
        let folder = base.clone();
        let result = move |name: &str, format: usize| {
            let path = vfs::resolve_input(&folder, &archive::full_name(name, format));
            format!("{} {}", tr("Will be created:"), fs::show(&path))
        };
        let same = Agreement::new(form.format);
        let mut dialog = Dialog::new(tr("Pack files"))
            .message(what(&targets))
            .width(560.0)
            .text(&tr("Archive"), form.name.as_str())
            .combo(&tr("Format"), &formats, form.format)
            .combo(&tr("Compression"), &levels, form.level)
            .password(&tr("Password (zip and 7z)"))
            .check(&tr("Delete the files after packing"), form.moving)
            .note(result(&form.name, form.format))
            .follow(move |f| {
                let (name, format) = same.settle(&f[0].value, f[1].index.max(0) as usize);
                f[5].label = result(&name, format).into();
                f[0].value = name.into();
                f[1].index = format as i32;
            })
            .buttons(&["Pack", "Cancel"]);
        dialog.fields[3].value = form.password.into();
        dialog.accept(self, move |app, r| {
            let form = PackForm {
                name: r.text(0),
                format: r.index(1),
                level: r.index(2),
                password: r.text(3),
                moving: r.checked(4),
            };
            let target = vfs::resolve_input(&base, &archive::full_name(&form.name, form.format));
            if !form.password.is_empty() && !archive::can_encrypt(&target) {
                app.error(tr("Only zip and 7z archives can have a password"));
                // Nothing that has been typed is lost.
                return app.ask_pack(targets, base, form);
            }
            let password = Some(form.password).filter(|p| !p.is_empty());
            let job = Job::Pack {
                sources: Self::sources(&targets),
                target,
                prefix: String::new(),
                options: PackOptions { level: [0, 3, 6, 9][form.level], password },
                moving: form.moving,
            };
            app.start_job(job, false);
        });
    }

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
        Dialog::new(tr("Extract files"))
            .message(message)
            .width(560.0)
            .text(&tr("To"), fs::show(&dest))
            .combo(&tr("If the file exists"), &options, 0)
            .check(&tr("Each archive to its own folder"), files.len() > 1)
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
                    };
                    app.start_job(job, many);
                }
            });
    }

    pub fn test_archives(self: &Rc<Self>) {
        let files: Vec<PathBuf> = match self.location(self.active.get()) {
            Location::Archive { file, .. } => vec![file],
            _ => self
                .targets()
                .into_iter()
                .filter(|e| !e.is_dir() && archive::can_open(&e.path))
                .map(|e| e.path)
                .collect(),
        };
        if files.is_empty() {
            return self.info(&tr("Test archives"), tr("There are no archives among the selected files."));
        }
        self.start_job(Job::TestArchives(files), false);
    }

    pub fn open_archive(self: &Rc<Self>) {
        let side = self.active.get();
        let current = self.with_tab(side, |t| {
            t.current().filter(|_| !t.location.is_archive()).cloned()
        });
        let Some(e) = current else { return };
        if e.is_parent() {
            self.go_parent(side);
        } else if e.is_dir() {
            self.go(side, Location::Local(e.path), None);
        } else if archive::can_open(&e.path) {
            self.go(side, Location::Archive { file: e.path, inner: String::new() }, None);
        } else {
            self.toast(tr("This is not an archive"));
        }
    }

    // ------------------------------------------------------------ Checksums, parts

    pub fn checksum_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        if self.location(side).is_archive() {
            return self.not_in_archives();
        }
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        let base = self.work_dir();
        let name = match &targets[..] {
            [one] => one.name.clone(),
            _ => self.location(side).title().trim_end_matches([':', '\\', '/']).to_string(),
        };
        let algos: Vec<String> = Algo::ALL.iter().map(|a| a.name().to_string()).collect();
        Dialog::new(tr("Calculate checksums"))
            .message(what(&targets))
            .text(&tr("Save as (the extension is added)"), name)
            .combo(&tr("Algorithm"), &algos, 3)
            .buttons(&["Calculate", "Cancel"])
            .accept(self, move |app, r| {
                let algo = Algo::ALL[r.index(1)];
                let path = vfs::resolve_input(&base, &r.text(0));
                let output = PathBuf::from(format!("{}.{}", path.display(), algo.extension()));
                let job = Job::Checksum { sources: Self::sources(&targets), algo, output };
                app.start_job(job, false);
            });
    }

    pub fn verify_checksums(self: &Rc<Self>) {
        let side = self.active.get();
        let current = self.with_tab(side, |t| {
            t.current().filter(|_| !t.location.is_archive()).map(|e| e.path.clone())
        });
        match current.filter(|p| Algo::from_path(p).is_some()) {
            Some(p) => self.start_job(Job::VerifyChecksum(p), false),
            None => self.info(
                &tr("Verify checksums"),
                tr("Put the cursor on a checksum file: sfv, md5, sha1, sha256 or sha512."),
            ),
        }
    }

    fn current_file(&self) -> Option<Entry> {
        self.with_tab(self.active.get(), |t| {
            t.current().filter(|e| !e.is_dir() && !t.location.is_archive()).cloned()
        })
    }

    pub fn split_dialog(self: &Rc<Self>) {
        let Some(e) = self.current_file() else { return };
        let dest = self.location(1 - self.active.get()).work_dir();
        let base = self.work_dir();
        Dialog::new(tr("Split a file"))
            .message(format!("{}  ({})", e.name, format::human(e.size)))
            .text(&tr("To"), fs::show(&dest))
            .text(&tr("Size of a part, MB"), "100")
            .buttons(&["Split", "Cancel"])
            .accept(self, move |app, r| {
                let size = r.text(1).trim().replace(',', ".").parse::<f64>().unwrap_or(0.0);
                let part = (size * 1024.0 * 1024.0) as u64;
                if part == 0 {
                    return app.error(tr("Wrong size of a part"));
                }
                let dest = vfs::resolve_input(&base, &r.text(0));
                app.start_job(Job::Split { file: e.path, dest, part }, false);
            });
    }

    pub fn combine_dialog(self: &Rc<Self>) {
        let first = self.current_file().filter(|e| {
            !e.ext().is_empty() && e.ext().chars().all(|c| c.is_ascii_digit())
        });
        let Some(e) = first else {
            return self.info(&tr("Combine files"), tr("Put the cursor on the first part: name.001."));
        };
        let base = self.work_dir();
        let target = self.location(1 - self.active.get()).work_dir();
        let target = fs::child(&target, e.stem());
        Dialog::new(tr("Combine files"))
            .message(e.name.clone())
            .text(&tr("To"), fs::show(&target))
            .buttons(&["Combine", "Cancel"])
            .accept(self, move |app, r| {
                let target = vfs::resolve_input(&base, &r.text(0));
                app.start_job(Job::Combine { first: e.path, target }, false);
            });
    }

    // ------------------------------------------------------------ Information

    /// Shows the file in its own folder, for the results of a search.
    pub fn go_to_file(self: &Rc<Self>) {
        let side = self.active.get();
        let entry = self.with_tab(side, |t| t.current().filter(|e| !e.is_parent()).cloned());
        let Some(e) = entry.filter(|_| !self.location(side).is_archive()) else { return };
        self.show_in_folder(side, &e.path);
    }

    pub fn go_to_target(self: &Rc<Self>) {
        let side = self.active.get();
        let entry = self.with_tab(side, |t| t.current().filter(|e| e.is_link()).cloned());
        let Some(e) = entry else { return self.toast(tr("This is not a link")) };
        let find = move || {
            let to = fsutil::link_target(&e.path)?;
            Ok((fs::symlink_metadata(&to).is_ok(), to))
        };
        background(find, move |app, res: std::io::Result<_>| match res {
            Ok((true, to)) => app.show_in_folder(side, &to),
            Ok((false, to)) => {
                app.error(format!("{}\n{}", tr("The target of the link does not exist"), fs::show(&to)))
            }
            Err(e) => app.error(commander_core::ops::describe(&e)),
        });
    }

    fn show_in_folder(self: &Rc<Self>, side: usize, path: &Path) {
        match (fs::parent(path), path.file_name()) {
            (Some(dir), Some(name)) => {
                self.go(side, Location::Local(dir.to_path_buf()), Some(fs::show_name(name)));
            }
            _ => self.go(side, Location::Local(path.to_path_buf()), None),
        }
    }

    pub fn properties_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        let targets = self.targets();
        let Some(first) = targets.first().cloned() else { return };
        let archive = self.location(side).is_archive();
        let mut info = Vec::new();
        let mut asked = None;
        if targets.len() == 1 {
            info.push(fs::show(&first.path));
            if !first.is_dir() {
                info.push(format!("{}: {} {}", tr("Size"), format::grouped(first.size), tr("bytes")));
            }
            asked = (!archive).then(|| first.path.clone());
        } else {
            let size: u64 = targets.iter().map(|e| e.known_size()).sum();
            info.push(what(&targets));
            info.push(format!("{}: {} {}", tr("Size"), format::grouped(size), tr("bytes")));
        }
        let ask = move || {
            let Some(path) = asked else { return info };
            if let Ok(to) = fs::read_link(&path) {
                let kind = if fsutil::is_junction(&path) { "Junction" } else { "Symbolic link" };
                info.push(format!("{} → {}", tr(kind), fs::show(&to)));
                if fs::metadata(&path).is_err() {
                    info.push(tr("The target of the link does not exist"));
                }
            }
            if let Ok(created) = fs::metadata(&path).and_then(|m| m.created()) {
                info.push(format!("{}: {}", tr("Created"), format::date_seconds(Some(created))));
            }
            info
        };
        background(ask, move |app, info| app.show_properties(targets, info, archive));
    }

    fn show_properties(self: &Rc<Self>, targets: Vec<Entry>, info: Vec<String>, archive: bool) {
        let first = targets[0].clone();
        let d = Dialog::new(tr("Properties")).message(info.join("\n")).width(520.0);
        if archive {
            return d.buttons(&["OK"]).show(self, |_, _| {});
        }
        let date = format::date_seconds(first.modified);
        let d = d.text(&tr("Modified"), date.as_str());
        let bits = attribute_bits(!cfg!(windows) || fs::is_remote(&first.path));
        let d = bits.iter().fold(d, |d, (label, bit)| d.check(&tr(label), first.attrs & bit != 0));
        let has_dirs = targets.iter().any(|e| e.is_dir());
        let d = if has_dirs { d.check(&tr("Including the contents of folders"), false) } else { d };
        d.buttons(&["Apply", "Cancel"]).accept(self, move |app, r| {
            let mut change = AttrChange::default();
            for (i, (_, bit)) in bits.iter().enumerate() {
                let on = r.checked(i + 1);
                // Only what the user has touched: the files may differ.
                if on != (first.attrs & bit != 0) {
                    if on { change.set |= bit } else { change.clear |= bit }
                }
            }
            if r.text(0) != date {
                match format::parse_date_seconds(&r.text(0)) {
                    Some(t) => change.times.modified = Some(t),
                    None => return app.error(tr("Wrong date; use YYYY-MM-DD hh:mm:ss")),
                }
            }
            change.recursive = has_dirs && r.checked(bits.len() + 1);
            if !change.is_empty() {
                let job = Job::Attributes { paths: Self::sources(&targets), change };
                app.start_job(job, false);
            }
        });
    }

    pub fn calculate_space(self: &Rc<Self>) {
        let side = self.active.get();
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        if self.location(side).is_archive() {
            return self.archive_space(targets);
        }
        let paths = Self::sources(&targets);
        let op = Op::spawn(Job::DirSizes(paths));
        self.run_op(op, Some(Box::new(move |app, p| {
            if p.cancelled {
                return;
            }
            let total: u64 = p.sizes.iter().map(|s| s.1).sum();
            let text = format!(
                "{}\n\n{}: {}\n{}: {} {}  ({})",
                what(&targets),
                tr("Files"),
                p.files_done,
                tr("Size"),
                format::grouped(total),
                tr("bytes"),
                format::human(total)
            );
            app.info(&tr("Occupied space"), text);
        })));
    }

    fn archive_space(self: &Rc<Self>, targets: Vec<Entry>) {
        let Location::Archive { file, .. } = self.location(self.active.get()) else { return };
        if let Ok(index) = archive::index(&file) {
            let (files, bytes) = index.stats(&Self::inner(&targets));
            let text = format!(
                "{}\n\n{}: {files}\n{}: {} {}",
                what(&targets),
                tr("Files"),
                tr("Size"),
                format::grouped(bytes),
                tr("bytes")
            );
            self.info(&tr("Occupied space"), text);
        }
    }

    /// The space bar: marks the file and shows the size of a directory.
    pub fn mark_and_measure(self: &Rc<Self>) {
        let side = self.active.get();
        self.mark(|t| t.toggle(t.cursor));
        let dir = self.with_tab(side, |t| {
            t.current()
                .filter(|e| e.selected && e.is_dir() && e.dir_size.is_none())
                .filter(|_| !t.location.is_archive())
                .map(|e| e.path.clone())
        });
        if let Some(dir) = dir {
            self.start_job(Job::DirSizes(vec![dir]), false);
        }
    }

    pub fn measure_all(self: &Rc<Self>) {
        let dirs: Vec<PathBuf> = self.with_tab(self.active.get(), |t| {
            if t.location.is_archive() {
                return Vec::new();
            }
            t.entries.iter().filter(|e| e.is_dir() && !e.is_parent()).map(|e| e.path.clone()).collect()
        });
        if !dirs.is_empty() {
            self.start_job(Job::DirSizes(dirs), false);
        }
    }

    pub fn mask_dialog(self: &Rc<Self>, on: bool) {
        Dialog::new(tr(if on { "Select a group" } else { "Unselect a group" }))
            .text(&tr("Masks separated by ; and exceptions after |"), "*")
            .buttons(&["OK", "Cancel"])
            .accept(self, move |app, r| app.mark(|t| t.select_mask(&r.text(0), on)));
    }

    // ------------------------------------------------------------ Clipboard

    pub fn files_to_clipboard(self: &Rc<Self>, cut: bool) {
        if self.location(self.active.get()).is_archive() {
            return self.not_in_archives();
        }
        let paths = Self::sources(&self.targets());
        if paths.is_empty() {
            return;
        }
        if fs::is_remote(&paths[0]) {
            // The system cannot use such files, but this program can paste them.
            let text: Vec<String> = paths.iter().map(|p| fs::show(p)).collect();
            if let Err(e) = clip::set_text(&text.join("\n")) {
                return self.error(ops::describe(&e));
            }
            self.far_files.replace((text.join("\n"), cut));
            return self.toast(format!(
                "{}: {}",
                tr(if cut { "Ready to be moved" } else { "Copied" }),
                paths.len()
            ));
        }
        match clip::set_files(&paths, cut) {
            Ok(()) => self.toast(format!(
                "{}: {}",
                tr(if cut { "Ready to be moved" } else { "Copied" }),
                paths.len()
            )),
            Err(e) => self.error(ops::describe(&e)),
        }
    }

    pub fn paste(self: &Rc<Self>) {
        let side = self.active.get();
        let Some((files, cut)) = clip::files().or_else(|| self.far_files()) else {
            return self.toast(tr("There are no files in the clipboard"));
        };
        let to = self.location(side);
        if to.is_archive() {
            return Self::receive(files, to, cut);
        }
        // Pasting where the files already are makes copies.
        let dest = to.work_dir();
        let same = files.iter().all(|f| fs::parent(f) == Some(&dest));
        if same && cut {
            return;
        }
        let exists = if same { Exists::AutoRename } else { Exists::Ask };
        let options = self.cfg.borrow().copying.clone();
        let job = Job::Copy { sources: files, dest, rename: None, exists, moving: cut, options };
        self.start_job(job, false);
        if cut {
            clip::forget_cut();
            self.far_files.take();
        }
    }

    /// Files of other computers are in the clipboard as a text.
    pub fn far_files(&self) -> Option<(Vec<PathBuf>, bool)> {
        let text = clip::text()?;
        let far = self.far_files.borrow();
        let files: Vec<PathBuf> = text.lines().filter_map(fs::typed).collect();
        // Something else may have been copied since then.
        (!files.is_empty() && far.0.lines().eq(text.lines())).then_some((files, far.1))
    }

    // ------------------------------------------------------------ Viewer, editor

    pub fn view_file(self: &Rc<Self>) {
        let side = self.active.get();
        let current = self.with_tab(side, |t| t.current().cloned());
        let Some(e) = current else { return };
        if e.is_dir() {
            if !e.is_parent() {
                self.calculate_space();
            }
            return;
        }
        if self.location(side).is_archive() {
            return self.unpack_temporarily(side, e.path, |app, p| crate::viewer::view(app, &p));
        }
        self.with_file(&e, |app, path| crate::viewer::view(app, &path));
    }

    pub fn edit_file(self: &Rc<Self>) {
        let side = self.active.get();
        let current = self.with_tab(side, |t| t.current().filter(|e| !e.is_dir()).cloned());
        let Some(e) = current else { return };
        if self.location(side).is_archive() {
            return self.not_in_archives();
        }
        crate::viewer::edit(self, &e.path);
    }

    pub fn edit_new_file(self: &Rc<Self>) {
        if self.location(self.active.get()).is_archive() {
            return self.not_in_archives();
        }
        let base = self.work_dir();
        Dialog::new(tr("New file"))
            .text(&tr("Name"), tr("New file") + ".txt")
            .buttons(&["Create", "Cancel"])
            .accept(self, move |_, r| {
                if r.text(0).trim().is_empty() {
                    return;
                }
                let path = vfs::resolve_input(&base, &r.text(0));
                let new = path.clone();
                let work = move || match fs::exists(&new) {
                    true => Ok(false),
                    false => fs::File::options().write(true).create_new(true).open(&new).map(|_| true),
                };
                background(work, move |app, made| match made {
                    Err(e) => app.io_error(&path, &e),
                    Ok(new) => {
                        if new {
                            app.refresh(app.active.get());
                        }
                        crate::viewer::edit(app, &path);
                    }
                });
            });
    }
}

pub fn attribute_bits(unix: bool) -> Vec<(&'static str, u32)> {
    if !unix {
        return vec![("Read-only", 0x1), ("Hidden", 0x2), ("System", 0x4), ("Archive attribute", 0x20)];
    }
    vec![
        ("Owner: read", 0o400),
        ("Owner: write", 0o200),
        ("Owner: execute", 0o100),
        ("Group: read", 0o040),
        ("Group: write", 0o020),
        ("Group: execute", 0o010),
        ("Others: read", 0o004),
        ("Others: write", 0o002),
        ("Others: execute", 0o001),
    ]
}
