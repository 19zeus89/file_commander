//! Commands of the console version.

use crate::app::{App, Page};
use crate::dialog::{Control, Dialog, Line};
use crate::find::Find;
use crate::menu::{self, COMMANDS, MORE_KEYS, TOOLS};
use commander_core::archive::{self, Agreement, PackOptions, PACK_FORMATS};
use commander_core::checksum::Algo;
use commander_core::config::{Bookmark, Config, DateFormat, SizeFormat, ViewMode, Workspace};
use commander_core::workspace::in_groups;
use commander_core::filter::{self, CopyOptions};
use commander_core::journal;
use commander_core::packing::{Plan, FOLDERS};
use commander_core::ops::{self, AttrChange, DeleteMode, Exists, Job, Op};
use commander_core::sort::SortKey;
use commander_core::drives::{self, has_trash, Drive, DriveKind};
use commander_core::{format, fs, i18n, listing, ssh, tr, vfs, Entry, Location};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::time::{Duration, Instant};

const EXISTS: [(&str, Exists); 5] = [
    ("Ask", Exists::Ask),
    ("Overwrite", Exists::Overwrite),
    ("Skip", Exists::Skip),
    ("Overwrite older", Exists::OverwriteOlder),
    ("Rename", Exists::AutoRename),
];

/// The choices for the history.
const HISTORY_DAYS: [u32; 5] = [0, 7, 30, 90, 365];

/// What the dialog of copying shows.
#[derive(Clone)]
struct CopyForm {
    from: Location,
    targets: Vec<Entry>,
    moving: bool,
    to: String,
    exists: usize,
    options: CopyOptions,
}

/// What the dialog of packing shows.
#[derive(Default)]
struct PackForm {
    name: String,
    format: usize,
    level: usize,
    password: String,
    folders: usize,
    each: bool,
    moving: bool,
}

fn exists_options() -> Vec<String> {
    EXISTS.iter().map(|e| tr(e.0)).collect()
}

fn what(list: &[Entry]) -> String {
    match list {
        [one] => commander_core::entry::printable(&one.name).into(),
        _ => format!("{}: {}", tr("Items"), list.len()),
    }
}

fn paths(list: &[Entry]) -> Vec<PathBuf> {
    list.iter().map(|e| e.path.clone()).collect()
}

fn inner(list: &[Entry]) -> Vec<String> {
    list.iter().map(|e| e.path.to_string_lossy().replace('\\', "/")).collect()
}

impl App {
    pub fn command(&mut self, name: &str) {
        let side = self.active;
        self.search = None;
        // A missing folder must not be made by mistake.
        let wanted = match name {
            "Copy" | "Move" | "Pack" | "Extract" | "Split" | "Combine" => Some(1 - side),
            "MakeDir" | "EditNew" => Some(side),
            _ => None,
        };
        if let Some(text) = wanted.and_then(|s| self.tab(s).missing()) {
            return self.info(&tr("Not possible"), text);
        }
        match name {
            "Help" => self.help(),
            "Tools" => self.tools(),
            "View" => {
                let Some(e) = self.current().cloned() else { return };
                if e.is_dir() {
                    self.command(if e.is_parent() { "Parent" } else { "Space" });
                } else if self.tab(side).location.is_archive() {
                    self.unpack_temporarily(e.path, |app, p| app.view(&p));
                } else {
                    self.view_in_order(&e);
                }
            }
            "Edit" => {
                let Some(e) = self.current().filter(|e| !e.is_dir()).cloned() else { return };
                match self.tab(side).location.is_archive() {
                    true => self.edit_packed(e.path),
                    false => self.edit(&e.path),
                }
            }
            "EditNew" => self.new_file(),
            "Copy" => self.copy_dialog(false, false),
            "CopySamePanel" => self.copy_dialog(false, true),
            "Move" => self.copy_dialog(true, false),
            "Rename" => self.rename_dialog(),
            "MakeDir" => self.make_dir(),
            "History" => self.history(),
            "Delete" => self.delete_dialog(false, false),
            "DeleteOther" => self.delete_dialog(true, false),
            "Wipe" => self.delete_dialog(false, true),
            "Properties" => self.properties(),
            "Menu" => self.open_menu(),
            "Quit" => self.quit(),

            "SelectGroup" | "UnselectGroup" => {
                let on = name == "SelectGroup";
                Dialog::new(tr(if on { "Select a group" } else { "Unselect a group" }))
                    .text(&tr("Masks separated by ; and exceptions after |"), "*")
                    .buttons(&["OK", "Cancel"])
                    .accept(self, move |app, r| app.tab_mut(side).select_mask(&r.text(0), on));
            }
            "Invert" => self.tab_mut(side).invert(),
            "SelectAll" => self.tab_mut(side).select_all(true),
            "CompareDirs" => {
                let [l, r] = &mut self.panels;
                l.tab_mut().compare_with(r.tab());
                r.tab_mut().compare_with(l.tab());
            }

            "Pack" => self.pack_dialog(),
            "Extract" => self.extract_dialog(),
            "ArchiveNames" => self.archive_names(),
            "Eject" => self.eject(),
            "TestArchive" => {
                let files = match &self.tab(side).location {
                    Location::Archive { file, .. } => vec![file.clone()],
                    _ => self.archives(),
                };
                if files.is_empty() {
                    return self.info(
                        &tr("Test archives"),
                        tr("There are no archives among the selected files."),
                    );
                }
                self.start_job(Job::TestArchives(files));
            }
            "Checksum" => self.checksum_dialog(),
            "Verify" => {
                let file = self.current().map(|e| e.path.clone());
                match file.filter(|p| Algo::from_path(p).is_some()) {
                    Some(p) if self.outside_archives() => self.start_job(Job::VerifyChecksum(p)),
                    Some(_) => {}
                    None => self.info(
                        &tr("Verify checksums"),
                        tr("Put the cursor on a checksum file: sfv, md5, sha1, sha256 or sha512."),
                    ),
                }
            }
            "Split" => self.split_dialog(),
            "Combine" => self.combine_dialog(),
            "Space" => self.space(),
            "AllSizes" => {
                let dirs: Vec<PathBuf> = self
                    .tab(side)
                    .entries
                    .iter()
                    .filter(|e| e.is_dir() && !e.is_parent())
                    .map(|e| e.path.clone())
                    .collect();
                if !dirs.is_empty() && self.outside_archives() {
                    self.start_job(Job::DirSizes(dirs));
                }
            }

            "Find" => {
                let dir = self.work_dir();
                Find::ask(self, &dir);
            }
            "Hotlist" => self.hotlist(0),
            "Workspaces" => self.workspaces(),
            "DirHistory" => {
                let list = self.cfg.dir_history.clone();
                self.pick(&tr("Directory history"), list, |p| fs::show(&p), |app, p| {
                    app.go(app.active, vfs::locate(&p), None)
                });
            }
            "CommandHistory" => {
                let list = self.cfg.command_history.clone();
                self.pick(&tr("Command history"), list, |c| c.clone(), |app, c| {
                    app.command = crate::dialog::Line::new(&c);
                    app.command.fresh = false;
                });
            }
            "Filter" => {
                let old = self.tab(side).filter.clone();
                Dialog::new(tr("Quick filter"))
                    .text(&tr("Filter: part of a name or masks like *.txt;*.md"), &old)
                    .buttons(&["OK", "Show all", "Cancel"])
                    .show(self, move |app, r| {
                        let text = match r.button {
                            0 => r.text(0),
                            1 => String::new(),
                            _ => return,
                        };
                        let set = app.cfg.settings.clone();
                        let tab = app.tab_mut(side);
                        if text.is_empty() {
                            (tab.kind, tab.only_marked) = (None, false);
                        }
                        tab.filter = text;
                        tab.arrange(&set);
                    });
            }
            "FilterKind" => {
                let (kinds, now) = (self.tab(side).kinds(&self.cfg.settings), self.tab(side).kind);
                let all: usize = kinds.iter().map(|k| k.1).sum();
                let lines = kinds.iter().map(|(k, n)| format!("{}: {n}", k.title()));
                let lines = [format!("{}: {all}", tr("All types"))].into_iter().chain(lines).collect();
                let at = kinds.iter().position(|k| Some(k.0) == now).map_or(0, |i| i + 1);
                Dialog::new(tr("Filter by type")).list(lines, at).buttons(&["OK", "Cancel"]).accept(self, move |app, r| {
                    let set = app.cfg.settings.clone();
                    let tab = app.tab_mut(side);
                    tab.kind = r.index(0).checked_sub(1).map(|i| kinds[i].0);
                    tab.arrange(&set);
                });
            }
            "QuickSearch" => self.search = Some(String::new()),
            "QuickView" => self.quick = !self.quick,
            "Swap" => {
                self.panels.swap(0, 1);
                self.free.swap(0, 1);
                self.top.swap(0, 1);
                self.refresh(0);
                self.refresh(1);
            }
            "SameDir" => {
                let here = self.tab(side).location.clone();
                self.go(1 - side, here, None);
            }
            "ShowOther" => {
                let t = self.tab(side);
                let to = match t.current() {
                    Some(e) if e.is_dir() && !e.is_parent() && !t.location.is_archive() => {
                        Location::Local(e.path.clone())
                    }
                    _ => t.location.clone(),
                };
                self.go(1 - side, to, None);
            }
            "Refresh" => {
                self.load_drives();
                self.try_again(self.active);
                self.refresh(1 - self.active);
            }
            "Screen" => self.look_at_output(),
            "NameToLine" => {
                let name = self.current().filter(|e| !e.is_parent()).map(|e| e.name.clone());
                if let Some(name) = name {
                    self.add_to_line(&name);
                }
            }
            "PathToLine" => {
                let dir = fs::show(&self.work_dir());
                self.add_to_line(&dir);
            }

            "LeftDrives" => self.drives_dialog(0),
            "RightDrives" => self.drives_dialog(1),
            "Back" | "Forward" => {
                let step = if name == "Back" { -1 } else { 1 };
                if let Some(load) = self.tab_mut(side).travel(step) {
                    self.load(load);
                }
            }
            "Parent" => self.go_parent(side),
            "Enter" => {
                let Some(e) = self.current().cloned() else { return };
                if self.tab(side).location.is_archive() {
                    return;
                }
                if e.is_parent() {
                    self.go_parent(side);
                } else if e.is_dir() {
                    self.go(side, Location::Local(e.path), None);
                } else if archive::is_image(&e.path) && !fs::is_remote(&e.path) {
                    self.mount(side, e.path);
                } else if archive::can_open(&e.path) {
                    self.go(side, Location::Archive { file: e.path, inner: String::new() }, None);
                }
            }
            "Root" => {
                if let Some(root) = self.work_dir().ancestors().last() {
                    self.go(side, Location::Local(root.to_path_buf()), None);
                }
            }
            "Home" => self.go_typed(side, "~"),

            "NewTab" => {
                let here = self.tab(side).location.clone();
                self.panels[side].open_tab(here);
                self.show_tab(side);
            }
            "CloseTab" => {
                let i = self.panels[side].active;
                self.panels[side].close_tab(i);
                self.show_tab(side);
            }
            "NextTab" | "PrevTab" => {
                self.panels[side].next_tab(if name == "NextTab" { 1 } else { -1 });
                self.show_tab(side);
            }

            "Mode" => {
                let v = &mut self.panels[side].view;
                *v = if *v == ViewMode::Brief { ViewMode::Columns } else { ViewMode::Brief };
            }
            "SortName" => self.sort(side, SortKey::Name),
            "SortExt" => self.sort(side, SortKey::Ext),
            "SortSize" => self.sort(side, SortKey::Size),
            "SortDate" => self.sort(side, SortKey::Date),
            "Hidden" => {
                self.cfg.settings.show_hidden = !self.cfg.settings.show_hidden;
                self.rearrange();
            }
            "Flat" => {
                let load = self.tab_mut(side).toggle_flat();
                self.load(load);
            }
            "Options" => self.options(),
            "SettingsFolder" => self.open_settings_folder(),
            "About" => {
                let text = format!(
                    "{} {}\n\n{}\n\n{}",
                    tr("Version"),
                    commander_version::VERSION,
                    tr("A two-panel file manager in Rust."),
                    settings_place()
                );
                Dialog::new("Commander")
                    .message(text)
                    .buttons(&["Open the folder", "OK"])
                    .accept(self, |app, _| app.open_settings_folder());
            }
            _ => {}
        }
    }

    /// In the active tab, with the cursor on the file.
    fn open_settings_folder(&mut self) {
        // A new installation has no file yet.
        self.save();
        self.go(self.active, Location::Local(Config::dir()), Some("config.json".into()));
    }

    pub fn rearrange(&mut self) {
        let set = self.cfg.settings.clone();
        for p in &mut self.panels {
            for t in &mut p.tabs {
                t.arrange(&set);
            }
        }
    }

    fn nothing_selected(&mut self) {
        self.info("Commander", tr("No files are selected"));
    }

    /// Says so and returns false when the panel shows an archive.
    fn outside_archives(&mut self) -> bool {
        let ok = !self.tab(self.active).location.is_archive();
        if !ok {
            self.info(&tr("Not supported"), tr("This does not work inside an archive."));
        }
        ok
    }

    fn add_to_line(&mut self, text: &str) {
        self.command.fresh = false;
        let quoted = if text.contains(' ') { format!("\"{text}\" ") } else { format!("{text} ") };
        self.command.insert(&quoted);
    }

    /// A list to choose from.
    fn pick<T: Clone + 'static>(
        &mut self,
        title: &str,
        list: Vec<T>,
        label: impl Fn(&T) -> String,
        done: impl FnOnce(&mut App, T) + 'static,
    ) {
        if list.is_empty() {
            return self.info(title, tr("The list is empty"));
        }
        let items = list.iter().map(label).collect();
        Dialog::new(title).list(items, 0).buttons(&["Open", "Cancel"]).accept(self, move |app, r| {
            done(app, list[r.index(0)].clone())
        });
    }

    fn help(&mut self) {
        let line = |keys: &str, title: &str| format!("{keys:<24}{}", tr(title));
        let mut text: Vec<String> = MORE_KEYS.iter().map(|(k, t)| line(k, t)).collect();
        text.push(String::new());
        text.extend(
            COMMANDS.iter().filter(|c| !c.keys.is_empty()).map(|c| line(&c.keys.join(", "), c.title)),
        );
        text.extend([String::new(), settings_place()]);
        self.info(&tr("Keyboard shortcuts"), text.join("\n"));
    }

    fn tools(&mut self) {
        let names: Vec<&'static str> = TOOLS.iter().copied().filter(|n| *n != "-").collect();
        self.pick(
            &tr("Tools"),
            names,
            |n| menu::find(n).map(|c| tr(c.title)).unwrap_or_default(),
            |app, n| app.command(n),
        );
    }

    pub fn drives_dialog(&mut self, side: usize) {
        let list = self.drives.clone();
        let label = |d: &Drive| match d.total {
            _ if d.kind == DriveKind::Remote => {
                let state = tr(match ssh::status(&d.label) {
                    ssh::Status::Offline => "Not connected",
                    ssh::Status::Connecting => "Connecting…",
                    ssh::Status::Online => "Connected",
                    ssh::Status::Lost => "No connection",
                });
                format!("{:<6} {:<20} {state}", d.label, d.volume)
            }
            _ if d.kind == DriveKind::Network => d.label.clone(),
            _ if d.kind == DriveKind::Home && d.label != "~" => format!("⌂ {}  {}", d.label, fs::show(&d.path)),
            _ if d.kind == DriveKind::Phone && commander_core::phone::is_lost(&d.label) => {
                format!("{}  {}", d.label, tr("Connect the cable again"))
            }
            _ if d.kind == DriveKind::Share && !d.volume.is_empty() => format!("{:<6} {}", d.label, d.volume),
            0 => format!("{:<6} {}", d.label, fs::show(&d.path)),
            t => format!(
                "{:<6} {:<20} {} / {}",
                d.label,
                d.volume,
                format::human(d.free),
                format::human(t)
            ),
        };
        self.pick(&tr("Drives"), list, label, move |app, d| {
            app.active = side;
            // Return to the last directory used on the drive.
            let here = d.has(&app.work_dir());
            let always_root = matches!(d.kind, DriveKind::Home | DriveKind::Network);
            let last = app.cfg.dir_history.iter().find(|p| d.has(p) && !always_root).cloned();
            if d.kind == DriveKind::Remote {
                let to = if here { Some(app.tab(side).location.clone()) } else { last.map(Location::Local) };
                return app.visit(side, d.label, to, Default::default());
            }
            let to = last.filter(|_| !here).unwrap_or(d.path);
            app.go(side, Location::Local(to), None);
        });
        // The current drive is chosen from the beginning.
        let here = self.tab(side).location.work_dir();
        let on = |d: &&Drive| d.kind != DriveKind::Home && d.has(&here);
        let drive = self.drives.iter().filter(on).max_by_key(|d| d.path.as_os_str().len());
        let at = drive.and_then(|drive| self.drives.iter().position(|d| d == drive));
        let Some(d) = self.dialogs.back_mut() else { return };
        d.letters = true;
        if let (Some(at), Some((_, crate::dialog::Control::List { at: a, .. }))) =
            (at, d.fields.first_mut())
        {
            *a = at;
        }
    }

    fn hotlist(&mut self, at: usize) {
        self.cfg.hotlist = in_groups(&self.cfg.hotlist);
        let line = |b: &Bookmark| {
            let group = if b.group.is_empty() { String::new() } else { format!("{} › ", b.group) };
            format!("{group}{}   {}", b.title, fs::show(&b.path))
        };
        let items: Vec<String> = self.cfg.hotlist.iter().map(line).collect();
        let mut names = vec!["Open", "Remove", "Add the current folder", "Cancel"];
        if items.is_empty() {
            names.drain(..2);
        }
        let empty = items.is_empty();
        let d = Dialog::new(tr("Directory hotlist"));
        let d = if empty { d.message(tr("The list is empty")) } else { d.list(items, at) };
        d.buttons(&names).show(self, move |app, r| {
            let button = r.button + if empty { 2 } else { 0 };
            match button {
                0 => {
                    let path = app.cfg.hotlist[r.index(0)].path.clone();
                    app.go(app.active, vfs::locate(&path), None);
                }
                1 => {
                    let i = r.index(0);
                    app.cfg.hotlist.remove(i);
                    app.hotlist(i.saturating_sub(1));
                }
                2 => {
                    let path = app.work_dir();
                    let title = app.tab(app.active).location.title();
                    Dialog::new(tr("Directory hotlist"))
                        .text(&tr("Name"), &title)
                        .text(&tr("Folder"), &fs::show(&path))
                        .text(&tr("Group (may be empty)"), "")
                        .buttons(&["Add", "Cancel"])
                        .accept(app, |app, r| {
                            let path = vfs::resolve_input(Path::new(""), &r.text(1));
                            let group = r.text(2).trim().to_string();
                            app.cfg.hotlist.push(Bookmark { title: r.text(0), path, group });
                        });
                }
                _ => {}
            }
        });
    }

    fn workspaces(&mut self) {
        let all = &self.cfg.workspaces;
        let items: Vec<String> = all.iter().map(|w| format!("{}   {}", w.name, w.about())).collect();
        let mut names = vec!["Open", "Save", "Rename", "Delete", "Cancel"];
        let empty = items.is_empty();
        if empty {
            names = vec!["Save", "Cancel"];
        }
        let d = Dialog::new(tr("Workspaces"));
        let d = if empty { d.message(tr("Both panels with their tabs, filters and views under a name")) } else { d.list(items, 0) };
        d.buttons(&names).show(self, move |app, r| {
            let at = if empty { 0 } else { r.index(0) };
            let name = app.cfg.workspaces.get(at).map(|w| w.name.clone()).unwrap_or_default();
            match r.button + empty as usize {
                0 => app.open_workspace(at),
                1 => Dialog::new(tr("Save the workspace"))
                    .message(tr("The folders of both panels with their tabs, filters and views. Passwords are never saved."))
                    .text(&tr("Name"), &name)
                    .buttons(&["Save", "Cancel"])
                    .accept(app, |app, r| app.save_workspace(r.text(0).trim())),
                _ if empty => {}
                2 => Dialog::new(tr("Workspaces")).text(&tr("Name"), &name).buttons(&["Rename", "Cancel"]).accept(
                    app,
                    move |app, r| {
                        let new = r.text(0).trim().to_string();
                        if new.is_empty() || app.cfg.workspaces.iter().any(|w| w.name == new) {
                            return app.info(&tr("Workspaces"), tr("There is already one with this name"));
                        }
                        app.cfg.workspaces[at].name = new;
                        app.save();
                    },
                ),
                3 => {
                    let text = tr("Delete the workspace “{}”? The folders themselves stay as they are.");
                    Dialog::new(tr("Workspaces"))
                        .message(text.replacen("{}", &name, 1))
                        .buttons(&["Delete", "Cancel"])
                        .accept(app, move |app, _| {
                            app.cfg.workspaces.remove(at);
                            app.save();
                        });
                }
                _ => {}
            }
        });
    }

    fn open_workspace(&mut self, at: usize) {
        let w = &self.cfg.workspaces[at];
        self.active = w.active_right as usize;
        self.panels = w.panels(vfs::resolve_input(Path::new("."), "~")).map(crate::app::plain);
        self.show_tab(0);
        self.show_tab(1);
    }

    fn save_workspace(&mut self, name: &str) {
        if name.is_empty() {
            return self.info(&tr("Workspaces"), tr("A name is needed"));
        }
        self.cfg.keep_workspace(Workspace::of(name, &self.panels, self.active));
        self.save();
    }

    // ------------------------------------------------------------ Files

    fn copy_dialog(&mut self, moving: bool, same: bool) {
        let side = self.active;
        let targets = self.targets();
        if targets.is_empty() {
            return self.nothing_selected();
        }
        let from = self.tab(side).location.clone();
        let to = self.tab(if same { side } else { 1 - side }).location.clone();
        if let Location::Archive { file, inner: prefix } = to {
            if !self.outside_archives() {
                return;
            }
            if !archive::is_changeable(&file, &prefix) {
                return self.info(
                    &tr("Not supported"),
                    tr("Files can be added only to existing zip archives."),
                );
            }
            return Dialog::new(tr(if moving { "Move to the archive" } else { "Add to the archive" }))
                .message(format!("{}\n→ {}", what(&targets), fs::show(&file)))
                .buttons(&["OK", "Cancel"])
                .accept(self, move |app, _| {
                    app.start_job(Job::Pack {
                        sources: paths(&targets),
                        target: file,
                        prefix,
                        options: PackOptions::default(),
                        moving,
                    });
                });
        }
        if let Location::Archive { file, inner } = &from {
            if moving && !archive::is_changeable(file, inner) {
                let text = tr("Files can be moved only out of zip archives. Copying works with every archive.");
                return self.info(&tr("Not supported"), text);
            }
        }
        let mut text = fs::show(&to.work_dir());
        if !text.ends_with(['/', '\\']) {
            text.push(if fs::is_remote(&to.work_dir()) { '/' } else { MAIN_SEPARATOR });
        }
        if same && targets.len() == 1 {
            text += &targets[0].name;
        }
        let options = self.cfg.copying.clone();
        self.ask_copy(CopyForm { from, targets, moving, to: text, exists: 0, options });
    }

    fn ask_copy(&mut self, form: CopyForm) {
        let mut message = what(&form.targets);
        let only = &form.options;
        if !only.only.is_empty() || !only.except.is_empty() {
            // Only as long as nobody has to wait for it.
            let start = Instant::now();
            if let Some(c) = filter::count(&paths(&form.targets), only, &|| start.elapsed() > Duration::from_secs(2)) {
                let size = self.cfg.settings.size(c.bytes);
                message += &format!("\n{}: {} ({size}), {}: {}", tr("Files"), c.files, tr("Left out"), c.left_out);
            }
        }
        let action = if form.moving { "Move" } else { "Copy" };
        let archived = form.from.is_archive();
        // Nothing unusual may work unseen.
        for line in only.told().iter().filter(|_| !archived) {
            message += &format!("\n• {line}");
        }
        if archived && form.moving {
            message += &format!("\n{}", tr("The files leave the archive only when they are safely on the disk."));
        }
        let names: &[&str] = if archived { &[action, "Cancel"] } else { &[action, "More options", "Cancel"] };
        Dialog::new(tr(action))
            .message(message)
            .text(&tr("To"), &form.to)
            .choice(&tr("If the file exists"), exists_options(), form.exists)
            .buttons(names)
            .show(self, move |app, r| {
                let form = CopyForm { to: r.text(0), exists: r.index(1), ..form };
                match r.button {
                    0 if !form.to.trim().is_empty() => app.copy(form),
                    1 if !archived => app.copy_options(form),
                    _ => {}
                }
            });
    }

    fn copy(&mut self, form: CopyForm) {
        let CopyForm { from, targets, moving, to, exists, options } = form;
        // Masks are meant for one time.
        let kept = CopyOptions { only: String::new(), except: String::new(), ..options.clone() };
        if !from.is_archive() && self.cfg.copying != kept {
            self.cfg.copying = kept;
            self.save();
        }
        let (dest, rename) = ops::parse_target(&from.work_dir(), &to, targets.len());
        let exists = EXISTS[exists].1;
        self.start_job(match from {
            Location::Archive { file, inner: base } => Job::Extract {
                file,
                base,
                picks: inner(&targets),
                dest: rename.map_or(dest.clone(), |n| fs::child(&dest, &n)),
                exists,
                moving,
            },
            _ => Job::Copy { sources: paths(&targets), dest, rename, exists, moving, options },
        });
    }

    fn copy_options(&mut self, form: CopyForm) {
        let o = &form.options;
        Dialog::new(tr("More options"))
            .text(&tr("Only these files, for example *.jpg; *.png"), &o.only)
            .text(&tr("Except these files and folders"), &o.except)
            .check(&tr("Read the copy again and compare it"), o.verify)
            .check(&tr("Keep the attributes"), o.attributes)
            .check(&tr("Keep the dates of folders"), o.folder_times)
            .buttons(&["OK", "Cancel"])
            .show(self, move |app, r| {
                let mut form = form;
                if r.button == 0 {
                    form.options = CopyOptions {
                        only: r.text(0).trim().into(),
                        except: r.text(1).trim().into(),
                        verify: r.checked(2),
                        attributes: r.checked(3),
                        folder_times: r.checked(4),
                    };
                }
                app.ask_copy(form);
            });
    }

    // ------------------------------------------------------------ History

    fn history(&mut self) {
        let records = journal::list();
        if records.is_empty() {
            return self.info(
                &tr("History of operations"),
                tr(match journal::is_on() {
                    true => "Nothing has been copied, moved, renamed or deleted yet.",
                    false => "The history is off. It can be switched on in the settings, under “Operations”.",
                }),
            );
        }
        let rows = records.iter().map(|r| format!("{}  {}  {}  {}", r.date(), r.action(), r.place(), r.result()));
        Dialog::new(tr("History of operations"))
            .list(rows.collect(), 0)
            .buttons(&["Details", "Repeat what has failed", "Undo", "Close"])
            .show(self, move |app, r| {
                let record = &records[r.index(0).min(records.len() - 1)];
                let items = journal::items(record);
                match r.button {
                    0 => {
                        let mut text = record.details(&items);
                        // The window has no room for thousands of lines.
                        if let Some((end, _)) = text.match_indices('\n').nth(200) {
                            text.truncate(end);
                            text += "\n…";
                        }
                        Dialog::new(record.action()).message(text).buttons(&["Back"]).show(app, |app, _| app.history());
                    }
                    1 => match journal::retry(record, &items) {
                        Ok(job) => app.start_job(job),
                        Err(why) => app.info(&tr("Repeat what has failed"), why),
                    },
                    2 => match journal::undo(record, &items, app.cfg.settings.delete_to_trash) {
                        Ok(undo) => Dialog::new(tr("Undo"))
                            .message(undo.text())
                            .buttons(&["Undo", "Cancel"])
                            .accept(app, move |app, _| app.start_job(Job::Undo(undo))),
                        Err(why) => app.info(&tr("Undo"), why),
                    },
                    _ => {}
                }
            });
    }

    fn rename_dialog(&mut self) {
        let side = self.active;
        let Some(e) = self.current().filter(|e| !e.is_parent()).cloned() else { return };
        if self.tab(side).location.is_archive() {
            return self.rename_packed(e);
        }
        // The flat view shows a part of the path as well.
        let old = e.path.file_name().map_or_else(|| e.name.clone(), fs::show_name);
        Dialog::new(tr("Rename"))
            .text(&tr("New name"), &old)
            .buttons(&["Rename", "Cancel"])
            .accept(self, move |app, r| {
                let name = r.text(0).trim().to_string();
                if name.is_empty() || name == old {
                    return;
                }
                let to = fs::child(fs::parent(&e.path).unwrap_or(Path::new("")), &name);
                let op = Op::spawn(Job::Rename(vec![(e.path, to)]));
                app.run_op(op, Some(Box::new(move |app, p| {
                    if p.errors.is_empty() && !p.cancelled {
                        app.refresh_on(side, name);
                    }
                })));
            });
    }

    fn make_dir(&mut self) {
        let side = self.active;
        if self.tab(side).location.is_archive() {
            return self.make_dir_packed();
        }
        let base = self.work_dir();
        Dialog::new(tr("New folder"))
            .text(&tr("Name"), "")
            .check(&tr("Several folders with “|” between the names"), false)
            .buttons(&["Create", "Cancel"])
            .accept(self, move |app, r| {
                let mut problems = Vec::new();
                let mut first = None;
                for name in listing::names(&r.text(0), r.checked(1)) {
                    let path = vfs::resolve_input(&base, &name);
                    let res = match fs::symlink_metadata(&path) {
                        Ok(_) => Err(tr("A file or folder with this name already exists")),
                        Err(_) => fs::create_dir_all(&path).map_err(|e| ops::describe_fully(&path, &e)),
                    };
                    match res {
                        Ok(()) if first.is_none() => {
                            let name = path.strip_prefix(&base).ok().and_then(|p| p.iter().next());
                            first = Some(name.map(fs::show_name));
                        }
                        Ok(()) => {}
                        Err(why) => problems.push(format!("{}\n{why}", fs::show(&path))),
                    }
                }
                if let Some(first) = first {
                    match first {
                        Some(name) => app.refresh_on(side, name),
                        None => app.refresh(side),
                    }
                    app.refresh(1 - side);
                }
                if !problems.is_empty() {
                    app.error(problems.join("\n\n"));
                }
            });
    }

    fn new_file(&mut self) {
        if self.tab(self.active).location.is_archive() {
            return self.new_packed_file();
        }
        let base = self.work_dir();
        Dialog::new(tr("New file"))
            .text(&tr("Name"), "")
            .buttons(&["Create", "Cancel"])
            .accept(self, move |app, r| {
                if r.text(0).trim().is_empty() {
                    return;
                }
                let path = vfs::resolve_input(&base, &r.text(0));
                if fs::exists(&path) {
                    return app.edit(&path);
                }
                // The file appears when it is saved.
                app.pages.push(Page::Edit(crate::editor::Editor::empty(&path)));
            });
    }

    fn delete_dialog(&mut self, other: bool, wipe: bool) {
        let targets = self.targets();
        if targets.is_empty() {
            return self.nothing_selected();
        }
        let from = self.tab(self.active).location.clone();
        let mut list: Vec<String> = targets.iter().take(8).map(|e| from.label(e)).collect();
        if targets.len() > 8 {
            list.push("…".into());
        }
        let mut text = list.join("\n");
        if targets.len() > 1 {
            text = format!("{}\n\n{text}", what(&targets));
        }
        let (title, job) = match self.tab(self.active).location.clone() {
            Location::Archive { file, inner: here } => {
                if !archive::is_changeable(&file, &here) {
                    return self.info(
                        &tr("Not supported"),
                        tr("Files can be deleted only from zip archives."),
                    );
                }
                ("Delete from the archive", Job::DeleteInArchive { file, picks: inner(&targets) })
            }
            _ => {
                let set = &self.cfg.settings;
                let wanted = set.delete_to_trash != other;
                let bin = targets.iter().all(|e| has_trash(&e.path));
                let (mode, title) = if wipe {
                    (DeleteMode::Wipe, "Overwrite and delete permanently?")
                } else if wanted && bin {
                    (DeleteMode::Trash, "Move to the recycle bin?")
                } else {
                    (DeleteMode::Permanent, "Delete permanently?")
                };
                if wanted && !bin && !wipe {
                    text += &format!("\n\n{}", tr("There is no recycle bin in this place"));
                }
                let job = Job::Delete { paths: paths(&targets), mode };
                if !set.confirm_delete && mode == DeleteMode::Trash {
                    return self.start_job(job);
                }
                (title, job)
            }
        };
        Dialog::new(tr(title))
            .message(text)
            .error(true)
            .buttons(&["Delete", "Cancel"])
            .accept(self, move |app, _| app.start_job(job));
    }

    fn archives(&self) -> Vec<PathBuf> {
        self.targets()
            .into_iter()
            .filter(|e| !e.is_dir() && archive::can_open(&e.path))
            .map(|e| e.path)
            .collect()
    }

    fn pack_dialog(&mut self) {
        let targets = self.targets();
        if targets.is_empty() {
            return self.nothing_selected();
        }
        if !self.outside_archives() {
            return;
        }
        let name = match &targets[..] {
            [one] => one.stem().to_string(),
            _ => self.tab(self.active).location.title().trim_end_matches([':', '\\', '/']).into(),
        };
        let name = if name.is_empty() { "archive".to_string() } else { name };
        let target = self.tab(1 - self.active).location.work_dir();
        let target = fs::child(&target, &format!("{name}.zip"));
        let form = PackForm { name: fs::show(&target), level: 2, ..Default::default() };
        self.ask_pack(targets, self.work_dir(), form);
    }

    fn ask_pack(&mut self, targets: Vec<Entry>, base: PathBuf, form: PackForm) {
        let formats = PACK_FORMATS.iter().map(|s| s.to_string()).collect();
        let levels = ["Store", "Fast", "Normal", "Best"].map(tr).to_vec();
        let (folder, title, same) = (base.clone(), what(&targets), Agreement::new(form.format));
        let (plan, many) = (Plan::new(paths(&targets)), targets.len() > 1);
        let mut dialog = Dialog::new(tr("Pack files"))
            .text(&tr("Archive"), &form.name)
            .choice(&tr("Format"), formats, form.format)
            .choice(&tr("Compression"), levels, form.level)
            .password(&tr("Password (zip and 7z)"))
            .choice(&tr("Folders in the archive"), FOLDERS.map(|f| tr(f.0)).to_vec(), form.folders)
            .check(&tr("Delete the files after packing"), form.moving);
        if many {
            dialog = dialog.check(&tr("Each item to its own archive"), form.each);
        }
        let mut dialog = dialog
            .follow(move |d| {
                let each = matches!(d.fields.get(6), Some((_, Control::Check(true))));
                let folders = if let Control::Choice(_, i) = d.fields[4].1 { i } else { 0 };
                let [(_, Control::Text(name)), (_, Control::Choice(_, format)), ..] = &mut d.fields[..] else {
                    return;
                };
                let old = name.string();
                let (new, now) = same.settle(&old, *format);
                *format = now;
                let path = vfs::resolve_input(&folder, &archive::full_name(&new, now));
                if new != old {
                    *name = Line::new(&new);
                }
                let text = match each {
                    true => plan.each(fs::parent(&path).unwrap_or(&folder), now),
                    false => plan.one(&path, folders),
                };
                d.message = format!("{title}\n{text}");
            })
            .buttons(&["Pack", "Cancel"]);
        dialog.fields[3].1 = Control::Password(Line::new(&form.password));
        dialog.accept(self, move |app, r| {
            let form = PackForm {
                name: r.text(0),
                format: r.index(1),
                level: r.index(2),
                password: r.text(3),
                folders: r.index(4),
                moving: r.checked(5),
                each: many && r.checked(6),
            };
            let target = vfs::resolve_input(&base, &archive::full_name(&form.name, form.format));
            if !form.password.is_empty() && !archive::can_encrypt(&target) {
                app.error(tr("Only zip and 7z archives can have a password"));
                // Nothing that has been typed is lost.
                return app.ask_pack(targets, base, form);
            }
            let password = Some(form.password).filter(|p| !p.is_empty());
            let options = PackOptions { level: [0, 3, 6, 9][form.level], password, folders: FOLDERS[form.folders].1 };
            let (sources, moving) = (paths(&targets), form.moving);
            app.start_job(match form.each {
                true => {
                    // The folder of the name counts; each item has its own name.
                    let folder = fs::parent(&target).unwrap_or(&base).to_path_buf();
                    Job::PackEach { pairs: Plan::new(sources).pairs(&folder, form.format), options, moving }
                }
                false => Job::Pack { sources, target, prefix: String::new(), options, moving },
            });
        });
    }

    fn extract_dialog(&mut self) {
        // Inside an archive the usual copying does the same.
        if self.tab(self.active).location.is_archive() {
            return self.copy_dialog(false, false);
        }
        let files = self.archives();
        if files.is_empty() {
            return self
                .info(&tr("Extract files"), tr("There are no archives among the selected files."));
        }
        let base = self.work_dir();
        let dest = self.tab(1 - self.active).location.work_dir();
        let many = files.len() > 1;
        let message = match &files[..] {
            [one] => fs::show_name(one.file_name().unwrap_or_default()),
            _ => format!("{}: {}", tr("Archives"), files.len()),
        };
        Dialog::new(tr("Extract files"))
            .message(message)
            .text(&tr("To"), &fs::show(&dest))
            .choice(&tr("If the file exists"), exists_options(), 0)
            .check(&tr("Each archive to its own folder"), many)
            .buttons(&["Extract", "Cancel"])
            .accept(self, move |app, r| {
                let dest = vfs::resolve_input(&base, &r.text(0));
                for file in files {
                    let name = fs::show_name(file.file_name().unwrap_or_default());
                    let stem = match archive::stem(&name) {
                        s if s == name => commander_core::entry::split_ext(&name).0,
                        s => s,
                    };
                    let job = Job::Extract {
                        dest: if r.checked(2) { fs::child(&dest, stem) } else { dest.clone() },
                        file,
                        base: String::new(),
                        picks: Vec::new(),
                        exists: EXISTS[r.index(1)].1,
                        moving: false,
                    };
                    app.run_op(if many { Op::enqueue(job) } else { Op::spawn(job) }, None);
                }
            });
    }

    fn checksum_dialog(&mut self) {
        let targets = self.targets();
        if targets.is_empty() {
            return self.nothing_selected();
        }
        if !self.outside_archives() {
            return;
        }
        let base = self.work_dir();
        let name = match &targets[..] {
            [one] => one.name.clone(),
            _ => self.tab(self.active).location.title().trim_end_matches([':', '\\', '/']).into(),
        };
        let algos = Algo::ALL.iter().map(|a| a.name().to_string()).collect();
        Dialog::new(tr("Calculate checksums"))
            .message(what(&targets))
            .text(&tr("Save as (the extension is added)"), &name)
            .choice(&tr("Algorithm"), algos, 3)
            .buttons(&["Calculate", "Cancel"])
            .accept(self, move |app, r| {
                let algo = Algo::ALL[r.index(1)];
                let path = vfs::resolve_input(&base, &r.text(0));
                let output = PathBuf::from(format!("{}.{}", path.display(), algo.extension()));
                app.start_job(Job::Checksum { sources: paths(&targets), algo, output });
            });
    }

    fn split_dialog(&mut self) {
        let Some(e) = self.current().filter(|e| !e.is_dir()).cloned() else { return };
        if !self.outside_archives() {
            return;
        }
        let dest = self.tab(1 - self.active).location.work_dir();
        let base = self.work_dir();
        Dialog::new(tr("Split a file"))
            .message(format!("{}  ({})", e.name, format::human(e.size)))
            .text(&tr("To"), &fs::show(&dest))
            .text(&tr("Size of a part, MB"), "100")
            .buttons(&["Split", "Cancel"])
            .accept(self, move |app, r| {
                let size = r.text(1).trim().replace(',', ".").parse::<f64>().unwrap_or(0.0);
                let part = (size * 1024.0 * 1024.0) as u64;
                if part == 0 {
                    return app.error(tr("Wrong size of a part"));
                }
                let dest = vfs::resolve_input(&base, &r.text(0));
                app.start_job(Job::Split { file: e.path, dest, part });
            });
    }

    fn combine_dialog(&mut self) {
        let first = self.current().filter(|e| {
            !e.is_dir() && !e.ext().is_empty() && e.ext().chars().all(|c| c.is_ascii_digit())
        });
        let Some(e) = first.cloned() else {
            return self.info(&tr("Combine files"), tr("Put the cursor on the first part: name.001."));
        };
        if !self.outside_archives() {
            return;
        }
        let base = self.work_dir();
        let target = self.tab(1 - self.active).location.work_dir();
        let target = fs::child(&target, e.stem());
        Dialog::new(tr("Combine files"))
            .message(e.name.clone())
            .text(&tr("To"), &fs::show(&target))
            .buttons(&["Combine", "Cancel"])
            .accept(self, move |app, r| {
                let target = vfs::resolve_input(&base, &r.text(0));
                app.start_job(Job::Combine { first: e.path, target });
            });
    }

    fn space(&mut self) {
        let targets = self.targets();
        if targets.is_empty() {
            return self.nothing_selected();
        }
        let show = move |app: &mut App, files: u64, bytes: u64| {
            let text = format!(
                "{}\n\n{}: {files}\n{}: {} {}  ({})",
                what(&targets),
                tr("Files"),
                tr("Size"),
                format::grouped(bytes),
                tr("bytes"),
                format::human(bytes)
            );
            app.info(&tr("Occupied space"), text);
        };
        let targets = self.targets();
        if let Location::Archive { file, inner: here } = &self.tab(self.active).location {
            if let Ok((files, bytes)) = archive::stats(file, here, &inner(&targets)) {
                show(self, files, bytes);
            }
            return;
        }
        let op = Op::spawn(Job::DirSizes(paths(&targets)));
        self.run_op(op, Some(Box::new(move |app, p| {
            if !p.cancelled {
                show(app, p.files_done, p.sizes.iter().map(|s| s.1).sum());
            }
        })));
    }

    fn properties(&mut self) {
        let targets = self.targets();
        let Some(first) = targets.first().cloned() else { return };
        let mut info = vec![if targets.len() == 1 {
            fs::show(&first.path)
        } else {
            what(&targets)
        }];
        if targets.len() == 1 && !first.is_dir() {
            info.push(format!("{}: {} {}", tr("Size"), format::grouped(first.size), tr("bytes")));
        }
        if let Ok(to) = fs::read_link(&first.path) {
            let kind = if commander_core::fsutil::is_junction(&first.path) { "Junction" } else { "Symbolic link" };
            info.push(format!("{} → {}", tr(kind), fs::show(&to)));
            if fs::metadata(&first.path).is_err() {
                info.push(tr("The target of the link does not exist"));
            }
        }
        let d = Dialog::new(tr("Properties")).message(info.join("\n"));
        if self.tab(self.active).location.is_archive() {
            return d.buttons(&["OK"]).show(self, |_, _| {});
        }
        let date = format::date_seconds(first.modified);
        let bits = attribute_bits(!cfg!(windows) || fs::is_remote(&first.path));
        let has_dirs = targets.iter().any(|e| e.is_dir());
        let mut d = d.text(&tr("Modified"), &date);
        for (label, bit) in bits {
            d = d.check(&tr(label), first.attrs & bit != 0);
        }
        if has_dirs {
            d = d.check(&tr("Including the contents of folders"), false);
        }
        let owner = cfg!(unix) && !fs::is_remote(&first.path);
        if owner {
            d = d.text(&tr("Owner"), "").text(&tr("Group"), "");
        }
        d.buttons(&["Apply", "Cancel"]).accept(self, move |app, r| {
            let mut change = AttrChange::default();
            for (i, (_, bit)) in bits.iter().enumerate() {
                let on = r.checked(i + 1);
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
            if owner {
                let name = |i: usize| Some(r.text(i).trim().to_string()).filter(|t| !t.is_empty());
                let at = bits.len() + 1 + has_dirs as usize;
                (change.owner, change.group) = (name(at), name(at + 1));
            }
            if !change.is_empty() {
                app.start_job(Job::Attributes { paths: paths(&targets), change });
            }
        });
    }

    fn options(&mut self) {
        let s = &self.cfg.settings;
        let mut languages = vec![tr("Like in the system")];
        languages.extend(i18n::languages().iter().map(|l| l.name.clone()));
        let language = i18n::languages().iter().position(|l| l.code == s.language).map_or(0, |i| i + 1);
        let bytes = (s.size_format == SizeFormat::Bytes) as usize;
        let most = commander_core::threads::available();
        let mut threads = vec![format!("{} ({most})", tr("As many as possible")), tr("Only one thread")];
        threads.extend((2..=most).map(|n| n.to_string()));
        Dialog::new(tr("Settings"))
            .message(settings_place())
            .choice(&tr("Language"), languages, language)
            .choice(&tr("Size format"), vec![tr("Short (1.5 M)"), tr("Bytes")], bytes)
            .check(&tr("Show hidden files"), s.show_hidden)
            .check(&tr("Natural sorting"), s.natural_sort)
            .check(&tr("Case-sensitive sorting"), s.case_sensitive_sort)
            .check(&tr("Delete to the recycle bin"), s.delete_to_trash)
            .check(&tr("Confirm deletion"), s.confirm_delete)
            .choice(&tr("Parallel work"), threads, s.threads.min(most))
            .choice(
                &tr("History of operations"),
                ["Off", "7 days", "30 days", "90 days", "A year"].iter().map(|n| tr(n)).collect(),
                HISTORY_DAYS.iter().position(|d| *d == s.history_days).unwrap_or(2),
            )
            .choice(
                &tr("Date format"),
                vec!["31.12.2026 21:24".into(), tr("Like in the system")],
                (s.date_format == DateFormat::Regional) as usize,
            )
            .choice(
                &tr("Names with a dot in front"),
                vec![tr("Like hidden files"), tr("Always shown"), tr("Never shown")],
                s.show_dots.map_or(0, |on| if on { 1 } else { 2 }),
            )
            .check(&tr("Home folder with the name of the user"), s.show_home)
            .buttons(&["Save", "Cancel"])
            .accept(self, |app, r| {
                let s = &mut app.cfg.settings;
                s.language = match r.index(0) {
                    0 => "auto".into(),
                    n => i18n::languages()[n - 1].code.clone(),
                };
                s.size_format =
                    if r.index(1) == 1 { SizeFormat::Bytes } else { SizeFormat::Human };
                s.show_hidden = r.checked(2);
                s.natural_sort = r.checked(3);
                s.case_sensitive_sort = r.checked(4);
                s.delete_to_trash = r.checked(5);
                s.confirm_delete = r.checked(6);
                s.threads = r.index(7);
                commander_core::threads::set(s.threads);
                s.history_days = HISTORY_DAYS[r.index(8)];
                journal::keep(Config::dir().join("history"), s.history_days);
                i18n::set_language(&s.language);
                s.date_format = if r.index(9) == 1 { DateFormat::Regional } else { DateFormat::Fixed };
                format::set_dates(s.date_format);
                s.show_dots = [None, Some(true), Some(false)][r.index(10)];
                s.show_home = r.checked(11);
                app.drives = drives::with_home(std::mem::take(&mut app.drives), s.show_home);
                app.rearrange();
                app.save();
            });
    }
}

fn attribute_bits(unix: bool) -> &'static [(&'static str, u32)] {
    if !unix {
        return &[("Read-only", 0x1), ("Hidden", 0x2), ("System", 0x4), ("Archive attribute", 0x20)];
    }
    &[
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

fn settings_place() -> String {
    format!("{}: {}", tr("The settings are kept here"), Config::dir().display())
}
