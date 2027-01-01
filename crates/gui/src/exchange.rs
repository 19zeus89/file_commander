//! Files that are dragged between the panels and other programs, and the
//! context menu.

use crate::app::{background, later, App};
use crate::commands::QUICK;
use commander_core::config::LINE;
use crate::dialogs::{Menu, MenuItem};
use commander_core::config::MenuKind;
use commander_core::{archive, clip, fs, tr, Entry, Location};
use slint::{ComponentHandle, DataTransfer};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The way of writing a path does not matter for the system.
fn plain(p: &Path) -> PathBuf {
    if cfg!(windows) { p.to_string_lossy().to_lowercase().into() } else { p.to_path_buf() }
}

/// Whether the files can be put into the folder at all: not where they already
/// are, and no folder into itself.
fn fits(files: &[PathBuf], dir: &Path) -> bool {
    let dir = plain(dir);
    let files: Vec<PathBuf> = files.iter().map(|f| plain(f)).collect();
    !files.is_empty()
        && !files.iter().any(|f| dir.starts_with(f))
        && !files.iter().all(|f| fs::parent(f) == Some(&dir))
}

impl App {
    // ------------------------------------------------------------ Drag and drop

    fn dragged(&self, side: usize, row: usize) -> Vec<PathBuf> {
        self.with_tab(side, |t| {
            if t.location.is_archive() {
                return Vec::new();
            }
            match t.row(row) {
                Some(e) if e.selected => t.target_paths(),
                Some(e) if !e.is_parent() => vec![e.path.clone()],
                _ => Vec::new(),
            }
        })
    }

    /// Where the system does not help, files go only between the panels.
    pub fn drag_data(self: &Rc<Self>, side: usize, row: usize) -> DataTransfer {
        let mut data = DataTransfer::default();
        let paths = self.dragged(side, row);
        if paths.iter().any(|p| fs::is_remote(p)) {
            // Only this program can do something with them.
            let text: Vec<String> = paths.iter().map(|p| fs::show(p)).collect();
            data.set_plain_text(text.join("\n").into());
        } else if !paths.is_empty() {
            data.set_file_paths(paths);
        }
        data
    }

    pub fn dropped(self: &Rc<Self>, side: usize, row: i32, data: DataTransfer, moving: bool) -> bool {
        let files = match data.file_paths() {
            Ok(files) => files.map(Path::to_path_buf).collect::<Vec<_>>(),
            Err(_) => {
                let text = data.plain_text().unwrap_or_default();
                text.lines().filter_map(fs::typed).collect()
            }
        };
        let Some(to) = self.drop_place(side, row, &files) else { return false };
        later(self, move |_| App::receive(files, to, moving));
        true
    }

    /// The folder or the archive that would get the files, `None` if it cannot.
    fn drop_place(&self, side: usize, row: i32, files: &[PathBuf]) -> Option<Location> {
        if self.with_tab(side, |t| t.problem().is_some()) {
            return None;
        }
        let to = self.with_tab(side, |t| {
            let dir = usize::try_from(row).ok().and_then(|r| t.row(r)).filter(|e| e.is_dir());
            match (dir, &t.location) {
                (Some(e), _) if t.is_tree() => Some(Location::Local(e.path.clone())),
                (Some(e), Location::Archive { file, .. }) if !e.is_parent() => Some(Location::Archive {
                    file: file.clone(),
                    inner: e.path.to_string_lossy().replace('\\', "/"),
                }),
                (Some(e), Location::Local(_) | Location::Results { .. }) if !e.is_parent() => {
                    Some(Location::Local(e.path.clone()))
                }
                (Some(_), here) => here.parent().map(|p| p.0),
                // Results of a search are no folder.
                (None, Location::Results { .. }) => None,
                (None, here) => Some(here.clone()),
            }
        })?;
        let good = match &to {
            Location::Local(dir) => fits(files, dir),
            Location::Archive { file, .. } => {
                archive::is_editable(file) && !files.is_empty() && !files.iter().any(|f| plain(f) == plain(file))
            }
            Location::Results { .. } => false,
        };
        good.then_some(to)
    }

    /// Files from outside: the clipboard or a drop.
    pub fn receive(files: Vec<PathBuf>, to: Location, moving: bool) {
        let Some(first) = files.first() else { return };
        let from = Location::Local(fs::parent(first).unwrap_or(first).to_path_buf());
        let work = move || files.iter().filter_map(|f| Entry::from_path(f).ok()).collect::<Vec<_>>();
        background(work, move |app, entries| app.transfer(from, entries, to, moving, false));
    }

    // ------------------------------------------------------------ Context menu

    /// `other` asks for the menu that is not the usual one.
    pub fn context_menu(self: &Rc<Self>, on_file: bool, x: f32, y: f32, other: bool) {
        let kind = self.cfg.borrow().settings.context_menu;
        if (kind == MenuKind::System) != other && self.system_menu(on_file, x, y) {
            return;
        }
        self.own_menu(on_file, x, y, kind != MenuKind::Own);
    }

    fn own_menu(self: &Rc<Self>, on_file: bool, x: f32, y: f32, combined: bool) {
        let side = self.active.get();
        let (link, found) = self.with_tab(side, |t| {
            (t.current().is_some_and(|e| e.is_link()), matches!(t.location, Location::Results { .. }))
        });
        let names: &[&str] = if on_file {
            &[
                "Open", "View", "Edit", "GoToFile", "GoToTarget", "-", "Copy", "Rename", "RenameOnly", "Delete", "-",
                "CutToClipboard", "CopyToClipboard", "PasteFromClipboard", "CopyFullNamesToClip", "-",
                "CompareContents", "PackFiles", "ExtractFiles", "CheckSumCalc", "-", "SetFileProperties",
                "FileProperties",
            ]
        } else {
            &[
                "MakeDir", "EditNew", "PasteFromClipboard", "CopyPathToClip", "-", "ColumnsView", "BriefView",
                "ThumbsView", "TreeView", "-", "Refresh", "ShowSysFiles", "OpenInSystem", "RunTerm",
            ]
        };
        let quick: Vec<String> = {
            let cfg = self.cfg.borrow();
            let known = |c: &&String| {
                QUICK.contains(&c.as_str()) || *c == LINE || cfg.programs.iter().any(|p| p.id == **c)
            };
            if combined { cfg.settings.quick_actions.iter().filter(known).cloned().collect() } else { Vec::new() }
        };
        let mut names = names.to_vec();
        names.retain(|n| match *n {
            "GoToFile" => found,
            "GoToTarget" => link,
            // Those are at the top already.
            n => n == LINE || !quick.iter().any(|q| q == n),
        });
        // Not two lines in a row, nor one at the end.
        names.dedup_by(|a, b| *a == "-" && a == b);
        let mut items = self.menu_items(&names);
        let targets = if on_file { self.targets() } else { Vec::new() };
        let clipboard = clip::has_files() || self.far_files().is_some();
        let obstacle = |name: &str| self.obstacle(name, on_file, &targets, clipboard).map(|t| tr(t));
        let mark = |item: &mut MenuItem, name: &str| {
            if let Some(why) = obstacle(name) {
                item.enabled = false;
                item.detail = why;
            }
        };
        items.iter_mut().zip(&names).for_each(|(item, name)| mark(item, name));
        if cfg!(windows) {
            items.push(MenuItem::separator());
            let mut item = MenuItem::new(tr("Show the menu of Windows"), move |app| {
                app.system_menu(on_file, x, y);
            });
            let usual = self.cfg.borrow().settings.context_menu == MenuKind::System;
            // How to get there at once, without this menu.
            item.detail = tr(if usual { "right button" } else { "Shift + right button" });
            if let Some(why) = self.system_obstacle(on_file) {
                item.enabled = false;
                item.detail = tr(why);
            }
            items.push(item);
        }
        let buttons = quick.iter().filter(|q| *q != LINE).count();
        let width = buttons as f32 * 88.0 + (quick.len() - buttons) as f32 * 11.0 + 10.0;
        let quick: Vec<_> = quick.into_iter().map(|n| (self.short_title(&n), obstacle(&n), n)).collect();
        let quick = quick.into_iter().map(|(title, why, name)| (name, title, why)).collect();
        let several = targets.len() > 1;
        let menu = Menu {
            // It has to be clear that the whole group is meant.
            title: if several { format!("{}: {}", tr("Items"), targets.len()) } else { String::new() },
            items,
            width: 340f32.max(width),
            quick,
            ..Default::default()
        };
        self.show_menu(menu, x, y, usize::MAX);
    }

    /// Why a command of the context menu cannot be used now.
    pub fn obstacle(&self, name: &str, on_file: bool, targets: &[Entry], clipboard: bool) -> Option<&'static str> {
        let location = self.location(self.active.get());
        let of_files = matches!(
            name,
            "View" | "Edit" | "Copy" | "CopySamePanel" | "Rename" | "Delete" | "DeleteOther" | "Wipe" | "RenameOnly"
                | "PackFiles" | "ExtractFiles" | "TestArchive" | "OpenArchive" | "CheckSumCalc" | "CheckSumVerify"
                | "FileSpliter" | "FileLinker" | "FileProperties" | "SetFileProperties" | "GoToFile" | "GoToTarget"
                | "CopyToClipboard" | "CutToClipboard" | "CopyNamesToClip" | "CopyFullNamesToClip" | "MultiRename"
                | "CopyRelativeToClip" | "CopyNetworkToClip"
        ) || self.cfg.borrow().programs.iter().any(|p| p.id == name && commander_core::launch::needs_file(p));
        if of_files && (!on_file || targets.is_empty()) {
            return Some("no file is chosen");
        }
        if let Location::Archive { file, inner } = &location {
            match name {
                "CutToClipboard" | "CopyToClipboard" | "PackFiles" | "CheckSumCalc" | "CompareContents"
                | "SetFileProperties" | "MultiRename" => {
                    return Some("not inside an archive");
                }
                "Edit" | "Rename" | "RenameOnly" | "MakeDir" | "EditNew" | "Delete" | "PasteFromClipboard"
                    if !archive::is_changeable(file, inner) =>
                {
                    return Some("the archive cannot be changed");
                }
                _ => {}
            }
        }
        match name {
            "PasteFromClipboard" | "MakeDir" | "EditNew" if matches!(location, Location::Results { .. }) => {
                Some("this is not a folder")
            }
            "PasteFromClipboard" if !clipboard => Some("no files in the clipboard"),
            "Edit" if self.with_tab(self.active.get(), |t| t.current().is_some_and(|e| e.is_dir())) => {
                Some("this is a folder")
            }
            "ExtractFiles" if !location.is_archive() && !targets.iter().any(|e| archive::is_archive(&e.path)) => {
                Some("this is not an archive")
            }
            _ => None,
        }
    }

    /// Why the menu of Windows cannot be shown: it knows only files that it can
    /// open itself, and only those of one folder.
    fn system_obstacle(&self, on_file: bool) -> Option<&'static str> {
        let location = self.location(self.active.get());
        if location.is_archive() {
            return Some("not inside an archive");
        }
        let folder = location.work_dir();
        if !on_file {
            return match location {
                Location::Results { .. } => Some("this is not a folder"),
                _ if fs::is_remote(&folder) => Some("only for files of this computer"),
                _ => None,
            };
        }
        let targets = self.targets();
        let Some(first) = targets.first() else { return Some("no file is chosen") };
        if targets.iter().any(|e| fs::is_remote(&e.path)) {
            return Some("only for files of this computer");
        }
        let parent = fs::parent(&first.path);
        (!targets.iter().all(|e| fs::parent(&e.path) == parent)).then_some("the files are in different folders")
    }
}

#[cfg(not(windows))]
impl App {
    fn system_menu(self: &Rc<Self>, _: bool, _: f32, _: f32) -> bool {
        false
    }

    pub fn begin_drag(self: &Rc<Self>, _: usize, _: usize) {}

    pub fn accept_drops(self: &Rc<Self>) {}
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::app::post;
    use crate::desktop::{self, About, Action, Chosen, End, Taker, Wish};
    use commander_core::fsutil;
    use commander_ui::Panels;
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::LogicalPosition;
    use std::cell::Cell;
    use std::rc::Weak;
    use std::time::{Duration, Instant};

    /// The main window for dragged files.
    struct Drops {
        app: Weak<App>,
        /// When the list has moved because the mouse is at its edge.
        moved: Cell<Option<Instant>>,
    }

    /// Archivers delete the files that they have unpacked as soon as the button is
    /// released, but copying begins later. So these get a second name, or a copy
    /// where that is not possible.
    fn keep(files: Vec<PathBuf>) -> std::io::Result<Vec<PathBuf>> {
        fn same(from: &Path, to: &Path) -> std::io::Result<()> {
            let kind = std::fs::symlink_metadata(from)?.file_type();
            if kind.is_dir() {
                std::fs::create_dir(to)?;
                for e in std::fs::read_dir(from)? {
                    let e = e?;
                    same(&e.path(), &to.join(e.file_name()))?;
                }
                Ok(())
            } else {
                std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(|_| ()))
            }
        }
        let place = fsutil::temp_dir()?;
        files
            .iter()
            .map(|f| {
                let to = place.join(f.file_name().unwrap_or_default());
                same(f, &to).map(|()| to)
            })
            .collect()
    }

    impl Drops {
        fn find(&self, app: &App, files: &[PathBuf], wish: Wish, x: i32, y: i32) -> (Action, Option<(usize, i32, Location)>) {
            let busy = app.dialog.borrow().is_some() || app.win.get_flyout().open;
            let scale = app.win.window().scale_factor();
            let panels = app.win.global::<Panels>();
            panels.set_drag_x(x as f32 / scale);
            panels.set_drag_y(y as f32 / scale);
            let (side, row) = (app.win.get_drop_side(), app.win.get_drop_row());
            if side < 0 || busy {
                return (Action::None, None);
            }
            let row = app.with_tab(side as usize, |t| {
                // Only folders take files themselves.
                let folder = usize::try_from(row).ok().and_then(|r| t.row(r)).is_some_and(|e| e.is_dir());
                if folder { row } else { -1 }
            });
            let Some(to) = app.drop_place(side as usize, row, files) else { return (Action::None, None) };
            let moves = app.cfg.borrow().settings.drag_moves.unwrap_or(false);
            match wish.action(moves) {
                Action::None => (Action::None, None),
                action => (action, Some((side as usize, row, to))),
            }
        }

        fn scroll(&self, app: &App) {
            let (side, edge) = (app.win.get_drop_side(), app.win.get_drop_edge());
            if edge == 0 {
                return self.moved.set(None);
            }
            let step = Duration::from_millis(if app.with_tab(side as usize, |t| t.rows.len() > 500) { 40 } else { 90 });
            // It only begins to move after a while: the edge is also crossed on the
            // way to somewhere else.
            let now = Instant::now();
            match self.moved.get() {
                None => self.moved.set(Some(now + Duration::from_millis(300))),
                Some(t) if now >= t => {
                    app.win.invoke_scroll_panel(side, edge);
                    self.moved.set(Some(now + step));
                }
                _ => {}
            }
        }
    }

    impl Taker for Drops {
        fn over(&self, files: &[PathBuf], wish: Wish, x: i32, y: i32) -> Action {
            let Some(app) = self.app.upgrade() else { return Action::None };
            let (action, target) = self.find(&app, files, wish, x, y);
            self.scroll(&app);
            let panels = app.win.global::<Panels>();
            let Some((side, row, to)) = target else {
                panels.set_drag_side(-1);
                return Action::None;
            };
            let what = match files {
                [one] => one.file_name().unwrap_or(one.as_os_str()).to_string_lossy().into_owned(),
                _ => format!("{}: {}", tr("Items"), files.len()),
            };
            let doing = tr(if action == Action::Move { "Move" } else { "Copy" });
            panels.set_drag_text(format!("{doing}: {what} → {}", to.display()).into());
            panels.set_drag_row(row);
            panels.set_drag_side(side as i32);
            action
        }

        fn left(&self) {
            self.moved.set(None);
            if let Some(app) = self.app.upgrade() {
                app.win.global::<Panels>().set_drag_side(-1);
            }
        }

        fn take(&self, files: Vec<PathBuf>, wish: Wish, x: i32, y: i32) -> Action {
            let Some(app) = self.app.upgrade() else { return Action::None };
            let (action, target) = self.find(&app, &files, wish, x, y);
            let Some((side, _, to)) = target else { return Action::None };
            let temporary = plain(&std::env::temp_dir());
            let ours = app.dragging.get();
            let (files, action) = if !ours && files.iter().all(|f| plain(f).starts_with(&temporary)) {
                match keep(files) {
                    // The other program throws its own ones away.
                    Ok(files) => (files, Action::Copy),
                    Err(e) => {
                        app.error(commander_core::ops::describe(&e));
                        return Action::None;
                    }
                }
            } else {
                (files, action)
            };
            let first = app.cfg.borrow().settings.drag_moves.is_none();
            post(move |app| {
                app.activate(side);
                if first {
                    app.cfg.borrow_mut().settings.drag_moves = Some(false);
                    app.info(
                        &tr("Drag and drop"),
                        tr("Files dropped into a panel are copied now, earlier they were moved. Shift moves them. The old way can be chosen in the settings, page \"Mouse and menu\"."),
                    );
                }
                App::receive(files, to, action == Action::Move);
            });
            action
        }
    }

    impl App {
        pub fn accept_drops(self: &Rc<Self>) {
            let window = crate::platform::handle(self.win.window());
            if window == 0 {
                // It appears a little later than the program asks for it.
                let app = Rc::downgrade(self);
                return slint::Timer::single_shot(Duration::from_millis(20), move || {
                    if let Some(app) = app.upgrade() {
                        app.accept_drops();
                    }
                });
            }
            let drops = Drops { app: Rc::downgrade(self), moved: Cell::new(None) };
            let native = desktop::accept(window, Box::new(drops));
            self.win.global::<Panels>().set_native_drag(native);
        }

        pub fn begin_drag(self: &Rc<Self>, side: usize, row: usize) {
            let files = self.dragged(side, row);
            if files.is_empty() || self.dragging.replace(true) {
                return;
            }
            let window = self.win.window();
            desktop::drag(crate::platform::handle(window), files, |end| {
                post(move |app| {
                    app.dragging.set(false);
                    match end {
                        End::Done => {}
                        End::Left => app.toast(tr("The other program has got copies, the files stay here too")),
                        End::Failed(text) => app.error(text),
                    }
                    (0..2).for_each(|side| app.refresh(side));
                });
            });
            // The system takes the mouse, so the window will not hear of the release.
            later(self, |app| {
                let position = LogicalPosition::new(-1.0, -1.0);
                let button = PointerEventButton::Left;
                app.win.window().dispatch_event(WindowEvent::PointerReleased { position, button });
                app.win.window().dispatch_event(WindowEvent::PointerExited);
            });
        }

        /// False if there is none for these files.
        pub(super) fn system_menu(self: &Rc<Self>, on_file: bool, x: f32, y: f32) -> bool {
            if self.system_obstacle(on_file).is_some() {
                return false;
            }
            let about = match on_file {
                true => About::Files(self.targets().into_iter().map(|e| e.path).collect()),
                false => About::Folder(self.location(self.active.get()).work_dir()),
            };
            let window = self.win.window();
            let scale = window.scale_factor();
            let at = ((x * scale) as i32, (y * scale) as i32);
            desktop::show_menu(crate::platform::handle(window), about, at, move |chosen| {
                post(move |app| {
                    app.win.invoke_focus_list();
                    match chosen {
                        Chosen::Nothing => {}
                        Chosen::Done => (0..2).for_each(|side| app.refresh(side)),
                        Chosen::Rename => app.command("RenameOnly"),
                        Chosen::Failed(text) => {
                            app.toast(format!("{} {text}", tr("The menu of Windows does not work here.")));
                            app.own_menu(on_file, x, y, true);
                        }
                    }
                })
            });
            true
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn unpacked_files_are_kept() {
            let t = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(t.path().join("dir/sub")).unwrap();
            std::fs::write(t.path().join("dir/sub/a.txt"), "a").unwrap();
            std::fs::write(t.path().join("b.txt"), "b").unwrap();
            let kept = keep(vec![t.path().join("dir"), t.path().join("b.txt")]).unwrap();
            drop(t);
            assert_eq!(std::fs::read_to_string(kept[0].join("sub/a.txt")).unwrap(), "a");
            assert_eq!(std::fs::read_to_string(&kept[1]).unwrap(), "b");
            std::fs::remove_dir_all(kept[1].parent().unwrap()).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_files_fit() {
        let path = |s: &str| PathBuf::from(s.replace('/', std::path::MAIN_SEPARATOR_STR));
        let root = if cfg!(windows) { "C:/w" } else { "/w" };
        let at = |s: &str| path(&format!("{root}/{s}"));
        assert!(fits(&[at("a"), at("b")], &at("c")));
        assert!(!fits(&[], &at("c")));
        // Where they are, a folder into itself and into its own folder.
        assert!(!fits(&[at("a"), at("b")], &path(root)));
        assert!(!fits(&[at("a"), at("b")], &at("a")));
        assert!(!fits(&[at("a")], &at("a/deep/er")));
        assert!(fits(&[at("a")], &at("ab")));
        // From different folders, one of them is this one.
        assert!(fits(&[at("a"), at("d/x")], &path(root)));
        assert_eq!(fits(&[at("a")], &at("A/x")), !cfg!(windows));
    }
}
