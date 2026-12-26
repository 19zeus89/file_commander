//! Commands that work with the marked files.

use crate::app::App;
use crate::dialogs::Dialog;
use commander_core::archive::{self, PackOptions, PACK_FORMATS};
use commander_core::checksum::Algo;
use commander_core::ops::{self, AttrChange, DeleteMode, Exists, Job, Op};
use commander_core::{clip, format, rename, tr, vfs, Entry, Location};
use slint::DataTransfer;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::rc::Rc;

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

fn names(list: &[Entry]) -> String {
    let mut s: Vec<&str> = list.iter().take(8).map(|e| e.name.as_str()).collect();
    if list.len() > 8 {
        s.push("…");
    }
    s.join("\n")
}

/// Strips a known archive extension: "a.tar.gz" -> "a".
fn archive_stem(name: &str) -> &str {
    let lower = name.to_lowercase();
    PACK_FORMATS
        .iter()
        .filter(|f| lower.ends_with(&format!(".{f}")))
        .map(|f| &name[..name.len() - f.len() - 1])
        .min_by_key(|s| s.len())
        .unwrap_or(name)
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
                .message(format!("{}\n→ {}", what(&targets), file.display()))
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
        let mut text = dir.display().to_string();
        if !text.ends_with(['/', '\\']) {
            text.push(MAIN_SEPARATOR);
        }
        if with_name && targets.len() == 1 {
            text += &targets[0].name;
        }
        let base = from.work_dir();
        let subject = what(&targets);
        let start = move |app: &Rc<App>, text: &str, exists: Exists, queue: bool| {
            let (dest, rename) = ops::parse_target(&base, text, targets.len());
            let job = match &from {
                Location::Archive { file, inner } => {
                    // A new name is not possible here: it becomes a directory.
                    let dest = rename.map_or(dest.clone(), |n| dest.join(n));
                    Job::Extract {
                        file: file.clone(),
                        base: inner.clone(),
                        picks: Self::inner(&targets),
                        dest,
                        exists,
                    }
                }
                _ => Job::Copy { sources: Self::sources(&targets), dest, rename, exists, moving },
            };
            app.start_job(job, queue);
        };
        if !self.cfg.borrow().settings.confirm_copy && !with_name {
            return start(self, &text, Exists::Ask, false);
        }
        let title = tr(if moving { "Move" } else { "Copy" });
        let options: Vec<String> = EXISTS.iter().map(|e| tr(e.0)).collect();
        Dialog::new(title)
            .message(subject)
            .width(560.0)
            .text(&tr("To"), text)
            .combo(&tr("If the file exists"), &options, 0)
            .check(&tr("Wait for the other operations"), self.has_ops())
            .buttons(&[if moving { "Move" } else { "Copy" }, "Cancel"])
            .accept(self, move |app, r| {
                if !r.text(0).trim().is_empty() {
                    start(app, &r.text(0), EXISTS[r.index(1)].1, r.checked(2));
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
        Dialog::new(tr("Rename"))
            .text(&tr("New name"), e.name.as_str())
            .buttons(&["Rename", "Cancel"])
            .accept(self, move |app, r| {
                let name = r.text(0);
                let name = name.trim();
                if name.is_empty() || name == e.name {
                    return;
                }
                let to = e.path.parent().unwrap_or(Path::new("")).join(name);
                match rename::rename_new(&e.path, &to) {
                    Ok(()) => {
                        // Refreshing keeps the cursor on the name, so it goes first.
                        let new = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        let loc = app.location(side);
                        let load = app.with_tab_mut(side, |t| {
                            let mut load = t.refresh();
                            load.focus_on(new);
                            load
                        });
                        app.start_load(side, load);
                        if app.location(1 - side) == loc {
                            app.refresh(1 - side);
                        }
                    }
                    Err(err) => app.io_error(&e.path, &err),
                }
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
        Dialog::new(tr("New folder"))
            .text(&tr("Name"), name.unwrap_or_default())
            .buttons(&["Create", "Cancel"])
            .accept(self, move |app, r| {
                let text = r.text(0);
                if text.trim().is_empty() {
                    return;
                }
                let path = vfs::resolve_input(&base, &text);
                if std::fs::symlink_metadata(&path).is_ok() {
                    return app.error(format!(
                        "{}\n{}",
                        path.display(),
                        tr("A file or folder with this name already exists")
                    ));
                }
                match std::fs::create_dir_all(&path) {
                    Ok(()) => {
                        let first = path.strip_prefix(&base).ok().and_then(|p| p.iter().next());
                        let first = first.map(|n| n.to_string_lossy().into_owned());
                        let load = app.with_tab_mut(side, |t| {
                            let mut load = t.refresh();
                            if let Some(first) = first {
                                load.focus_on(first);
                            }
                            load
                        });
                        app.start_load(side, load);
                    }
                    Err(e) => app.io_error(&path, &e),
                }
            });
    }

    pub fn delete_dialog(self: &Rc<Self>, other: bool, wipe: bool) {
        let side = self.active.get();
        let targets = self.targets();
        if targets.is_empty() {
            return self.toast(tr("No files are selected"));
        }
        let location = self.location(side);
        if let Location::Archive { file, .. } = location {
            if !archive::is_editable(&file) {
                return self.info(
                    &tr("Not supported"),
                    tr("Files can be deleted only from zip archives."),
                );
            }
            return Dialog::new(tr("Delete from the archive"))
                .message(names(&targets))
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
                format!("{}\n\n{}", what(&targets), names(&targets))
            } else {
                names(&targets)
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
        let base = location.work_dir();
        let target = self.location(1 - side).work_dir().join(format!("{name}.zip"));
        let formats: Vec<String> = PACK_FORMATS.iter().map(|s| s.to_string()).collect();
        let levels = ["Store", "Fast", "Normal", "Best"].map(tr);
        Dialog::new(tr("Pack files"))
            .message(what(&targets))
            .width(560.0)
            .text(&tr("Archive"), target.display().to_string())
            .combo(&tr("Format"), &formats, 0)
            .combo(&tr("Compression"), &levels, 2)
            .password(&tr("Password (zip and 7z)"))
            .check(&tr("Delete the files after packing"), false)
            .buttons(&["Pack", "Cancel"])
            .accept(self, move |app, r| {
                let typed = vfs::resolve_input(&base, &r.text(0));
                let name = typed.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let stem = archive_stem(&name);
                let chosen = PACK_FORMATS[r.index(1)];
                // A known extension typed by hand wins over an untouched list.
                let ext = match name.strip_prefix(stem).map(|e| e.trim_start_matches('.')) {
                    Some(e) if !e.is_empty() && chosen == "zip" => e.to_string(),
                    _ => chosen.to_string(),
                };
                let target = typed.with_file_name(format!("{stem}.{ext}"));
                let password = Some(r.text(3)).filter(|p| !p.is_empty());
                if password.is_some() && !matches!(ext.as_str(), "zip" | "7z") {
                    return app.error(tr("Only zip and 7z archives can have a password"));
                }
                let job = Job::Pack {
                    sources: Self::sources(&targets),
                    target,
                    prefix: String::new(),
                    options: PackOptions { level: [0, 3, 6, 9][r.index(2)], password },
                    moving: r.checked(4),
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
            [one] => one.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            _ => format!("{}: {}", tr("Archives"), files.len()),
        };
        Dialog::new(tr("Extract files"))
            .message(message)
            .width(560.0)
            .text(&tr("To"), dest.display().to_string())
            .combo(&tr("If the file exists"), &options, 0)
            .check(&tr("Each archive to its own folder"), files.len() > 1)
            .buttons(&["Extract", "Cancel"])
            .accept(self, move |app, r| {
                let dest = vfs::resolve_input(&base, &r.text(0));
                let many = files.len() > 1;
                for file in files {
                    let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let stem = match archive_stem(&name) {
                        s if s == name => commander_core::entry::split_ext(&name).0,
                        s => s,
                    };
                    let dest = if r.checked(2) { dest.join(stem) } else { dest.clone() };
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
            .text(&tr("To"), dest.display().to_string())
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
        let target = self.location(1 - self.active.get()).work_dir().join(e.stem());
        Dialog::new(tr("Combine files"))
            .message(e.name.clone())
            .text(&tr("To"), target.display().to_string())
            .buttons(&["Combine", "Cancel"])
            .accept(self, move |app, r| {
                let target = vfs::resolve_input(&base, &r.text(0));
                app.start_job(Job::Combine { first: e.path, target }, false);
            });
    }

    // ------------------------------------------------------------ Information

    pub fn properties_dialog(self: &Rc<Self>) {
        let side = self.active.get();
        let targets = self.targets();
        let Some(first) = targets.first().cloned() else { return };
        let archive = self.location(side).is_archive();
        let mut info = Vec::new();
        if targets.len() == 1 {
            info.push(first.path.display().to_string());
            if !first.is_dir() {
                info.push(format!("{}: {} {}", tr("Size"), format::grouped(first.size), tr("bytes")));
            }
            if let Ok(to) = std::fs::read_link(&first.path) {
                info.push(format!("→ {}", to.display()));
            }
            if let Ok(created) = std::fs::metadata(&first.path).and_then(|m| m.created()) {
                info.push(format!("{}: {}", tr("Created"), format::date_seconds(Some(created))));
            }
        } else {
            let size: u64 = targets.iter().map(|e| e.known_size()).sum();
            info.push(what(&targets));
            info.push(format!("{}: {} {}", tr("Size"), format::grouped(size), tr("bytes")));
        }
        let d = Dialog::new(tr("Properties")).message(info.join("\n")).width(520.0);
        if archive {
            return d.buttons(&["OK"]).show(self, |_, _| {});
        }
        let date = format::date_seconds(first.modified);
        let d = d.text(&tr("Modified"), date.as_str());
        let bits = attribute_bits();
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
                    Some(t) => change.modified = Some(t),
                    None => return app.error(tr("Wrong date; use YYYY-MM-DD hh:mm:ss")),
                }
            }
            change.recursive = has_dirs && r.checked(bits.len() + 1);
            if change.set | change.clear != 0 || change.modified.is_some() {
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

    // ------------------------------------------------------------ Clipboard, drag and drop

    pub fn files_to_clipboard(self: &Rc<Self>, cut: bool) {
        if self.location(self.active.get()).is_archive() {
            return self.not_in_archives();
        }
        let paths = Self::sources(&self.targets());
        if paths.is_empty() {
            return;
        }
        match clip::set_files(&paths, cut) {
            Ok(()) => self.toast(format!(
                "{}: {}",
                tr(if cut { "Ready to be moved" } else { "Copied" }),
                paths.len()
            )),
            Err(e) => self.error(e.to_string()),
        }
    }

    pub fn paste(self: &Rc<Self>) {
        let side = self.active.get();
        let Some((files, cut)) = clip::files() else {
            return self.toast(tr("There are no files in the clipboard"));
        };
        let to = self.location(side);
        if to.is_archive() {
            return self.receive(files, to, cut);
        }
        // Pasting where the files already are makes copies.
        let dest = to.work_dir();
        let same = files.iter().all(|f| f.parent() == Some(&dest));
        if same && cut {
            return;
        }
        let exists = if same { Exists::AutoRename } else { Exists::Ask };
        let job = Job::Copy { sources: files, dest, rename: None, exists, moving: cut };
        self.start_job(job, false);
        if cut {
            clip::forget_cut();
        }
    }

    /// Files from outside: the clipboard or a drop.
    fn receive(self: &Rc<Self>, files: Vec<PathBuf>, to: Location, moving: bool) {
        let entries: Vec<Entry> = files.iter().filter_map(|f| Entry::from_path(f).ok()).collect();
        if let Some(first) = files.first() {
            let from = Location::Local(first.parent().unwrap_or(first).to_path_buf());
            self.transfer(from, entries, to, moving, false);
        }
    }

    pub fn drag_data(self: &Rc<Self>, side: usize, row: usize) -> DataTransfer {
        let mut data = DataTransfer::default();
        let paths = self.with_tab(side, |t| {
            if t.location.is_archive() {
                return Vec::new();
            }
            match t.row(row) {
                Some(e) if e.selected => t.target_paths(),
                Some(e) if !e.is_parent() => vec![e.path.clone()],
                _ => Vec::new(),
            }
        });
        if !paths.is_empty() {
            data.set_file_paths(paths);
        }
        data
    }

    pub fn dropped(
        self: &Rc<Self>,
        side: usize,
        row: i32,
        data: DataTransfer,
        moving: bool,
    ) -> bool {
        let Ok(files) = data.file_paths().map(|p| p.map(Path::to_path_buf).collect::<Vec<_>>())
        else {
            return false;
        };
        let to = self.with_tab(side, |t| {
            let dir = usize::try_from(row).ok().and_then(|r| t.row(r)).filter(|e| e.is_dir());
            match (dir, &t.location) {
                (Some(e), Location::Archive { file, .. }) if !e.is_parent() => Location::Archive {
                    file: file.clone(),
                    inner: e.path.to_string_lossy().replace('\\', "/"),
                },
                (Some(e), Location::Local(_)) if !e.is_parent() => Location::Local(e.path.clone()),
                (Some(_), here) => here.parent().map_or(here.clone(), |p| p.0),
                (None, here) => here.clone(),
            }
        });
        // Dropped where it was taken, or a directory onto itself.
        if let Location::Local(dir) = &to {
            if files.iter().any(|f| f == dir) || files.iter().all(|f| f.parent() == Some(dir)) {
                return false;
            }
        }
        if files.is_empty() {
            return false;
        }
        crate::app::later(self, move |app| app.receive(files, to, moving));
        true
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
        crate::viewer::view(self, &e.path);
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
            .accept(self, move |app, r| {
                if r.text(0).trim().is_empty() {
                    return;
                }
                let path = vfs::resolve_input(&base, &r.text(0));
                if !path.exists() {
                    let made = std::fs::File::options().write(true).create_new(true).open(&path);
                    if let Err(e) = made {
                        return app.io_error(&path, &e);
                    }
                    app.refresh(app.active.get());
                }
                crate::viewer::edit(app, &path);
            });
    }
}

#[cfg(windows)]
fn attribute_bits() -> Vec<(&'static str, u32)> {
    vec![("Read-only", 0x1), ("Hidden", 0x2), ("System", 0x4), ("Archive attribute", 0x20)]
}

#[cfg(not(windows))]
fn attribute_bits() -> Vec<(&'static str, u32)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        assert_eq!(archive_stem("a.tar.gz"), "a");
        assert_eq!(archive_stem("a.b.zip"), "a.b");
        assert_eq!(archive_stem("photo.jpg"), "photo.jpg");
    }
}
