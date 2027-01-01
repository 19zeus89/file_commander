//! Workspaces, favourites and the filters of a panel: the menus and commands.

use crate::app::{background, App, Look};
use crate::dialogs::{Dialog, Menu, MenuItem};
use commander_core::config::{Bookmark, Workspace};
use commander_core::kinds::FileKind;
use commander_core::workspace::{groups, in_groups};
use commander_core::{drives, format, fs, tr, vfs, Location};
use slint::ComponentHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;

impl App {
    // ------------------------------------------------------------ Workspaces

    /// Both panels as they are now.
    pub fn current_workspace(&self, name: &str) -> Workspace {
        Workspace::of(name, &self.panels.borrow(), self.active.get())
    }

    pub fn open_workspace(self: &Rc<Self>, w: &Workspace) {
        let before = self.current_workspace(&self.workspace.borrow());
        *self.before.borrow_mut() = Some(before);
        self.take_workspace(w);
    }

    fn take_workspace(self: &Rc<Self>, w: &Workspace) {
        *self.panels.borrow_mut() = w.panels(vfs::resolve_input(Path::new("."), "~"));
        *self.workspace.borrow_mut() = w.name.clone();
        self.filter_open.iter().for_each(|f| f.set(false));
        self.activate(w.active_right as usize);
        for side in 0..2 {
            self.show_tab(side);
        }
        self.win.invoke_focus_list();
    }

    pub fn workspaces_menu(self: &Rc<Self>) {
        let all = self.cfg.borrow().workspaces.clone();
        let here = self.workspace.borrow().clone();
        let current = all.iter().position(|w| w.name == here).unwrap_or(0);
        let mut items: Vec<MenuItem> = all
            .into_iter()
            .map(|w| {
                let (name, about) = (w.name.clone(), w.about());
                let checked = name == here;
                MenuItem::new(name, move |app| app.open_workspace(&w)).detail(about).checked(checked)
            })
            .collect();
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::new(tr("Save the current state…"), |app| app.save_workspace()));
        if let Some(before) = self.before.borrow().clone() {
            let text = tr("As it was before");
            let item = MenuItem::new(text, move |app| {
                app.before.borrow_mut().take();
                app.take_workspace(&before);
            });
            items.push(item);
        }
        items.push(MenuItem::new(tr("Rename, delete, change the order…"), |app| crate::marked::open(app, 1)));
        let (x, y) = self.menu_place(self.active.get());
        self.show_menu(Menu { title: tr("Workspaces"), items, width: 520.0, ..Default::default() }, x, y, current);
    }

    pub fn save_workspace(self: &Rc<Self>) {
        let names: Vec<String> = self.cfg.borrow().workspaces.iter().map(|w| w.name.clone()).collect();
        Dialog::new(tr("Save the workspace"))
            .message(tr("The folders of both panels with their tabs, filters and views. Passwords are never saved."))
            .text(&tr("Name"), self.workspace.borrow().as_str())
            .note("")
            .follow(move |f| {
                let there = names.iter().any(|n| n == f[0].value.trim());
                f[1].label = if there { tr("The one with this name will be replaced") } else { String::new() }.into();
            })
            .buttons(&["Save", "Cancel"])
            .accept(self, |app, r| {
                let name = r.text(0).trim().to_string();
                if name.is_empty() {
                    return app.toast(tr("A name is needed"));
                }
                app.keep_workspace(&name);
                app.toast(format!("{}: {name}", tr("Saved")));
            });
    }

    pub fn keep_workspace(&self, name: &str) {
        let new = self.current_workspace(name);
        self.cfg.borrow_mut().keep_workspace(new);
        *self.workspace.borrow_mut() = name.into();
        self.save();
    }

    // ------------------------------------------------------------ Favourites

    pub fn hotlist_menu(self: &Rc<Self>) {
        let side = self.active.get();
        let list = in_groups(&self.cfg.borrow().hotlist);
        let mut items = Vec::new();
        // Which favourite an item is.
        let mut which = Vec::new();
        for group in groups(&list) {
            if !group.is_empty() {
                items.push(MenuItem::heading(&group));
                which.push(None);
            }
            for b in list.iter().filter(|b| b.group == group) {
                let path = b.path.clone();
                let item = MenuItem::new(&b.title, move |app| app.go(side, vfs::locate(&path), None));
                items.push(item.detail(format::short_path(&fs::show(&b.path), 40)));
                which.push(Some(b.clone()));
            }
        }
        let any = !items.is_empty();
        if any {
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::new(tr("Add the current folder"), |app| app.add_favourite()));
        if any {
            items.push(MenuItem::new(tr("Groups, names, order…"), |app| crate::marked::open(app, 0)));
        }
        let first = items.iter().position(|i| i.enabled).unwrap_or(0);
        let menu = Menu {
            title: tr("Directory hotlist"),
            hint: if any { tr("Del removes") } else { String::new() },
            items,
            width: 420.0,
            on_remove: Some(Rc::new(move |app, i| {
                if let Some(Some(b)) = which.get(i) {
                    {
                        let list = &mut app.cfg.borrow_mut().hotlist;
                        if let Some(at) = list.iter().position(|x| x == b) {
                            list.remove(at);
                        }
                    }
                    app.save();
                    app.hotlist_menu();
                }
            })),
            ..Default::default()
        };
        let (x, y) = self.menu_place(side);
        self.show_menu(menu, x, y, first);
    }

    pub fn add_favourite(self: &Rc<Self>) {
        let path = self.work_dir();
        let title = self.location(self.active.get()).title();
        // No group, one that is there, or a new one.
        let known: Vec<String> = groups(&self.cfg.borrow().hotlist).split_off(1);
        let choices: Vec<String> = [tr("Without a group")].into_iter().chain(known.clone()).chain([tr("New group…")]).collect();
        let new = choices.len() - 1;
        Dialog::new(tr("Directory hotlist"))
            .text(&tr("Name"), title)
            .text(&tr("Folder"), fs::show(&path))
            .combo(&tr("Group"), &choices, 0)
            .text(&tr("Name of the group"), "")
            .follow(move |f| f[3].hidden = f[2].index != new as i32)
            .buttons(&["Add", "Cancel"])
            .accept(self, move |app, r| {
                let group = match r.index(2) {
                    0 => String::new(),
                    i if i == new => r.text(3).trim().into(),
                    i => known[i - 1].clone(),
                };
                let path = vfs::resolve_input(Path::new(""), &r.text(1));
                let title = Some(r.text(0).trim().to_string()).filter(|t| !t.is_empty());
                let title = title.unwrap_or_else(|| fs::label(&path));
                app.cfg.borrow_mut().hotlist.push(Bookmark { title, path, group });
                app.save();
            });
    }

    // ------------------------------------------------------------ Filters

    /// Everything is seen again that the filters have left out.
    pub fn no_filter(self: &Rc<Self>) {
        let side = self.active.get();
        self.filter_open[side].set(false);
        {
            let cfg = self.cfg.borrow();
            self.with_tab_mut(side, |t| {
                t.filter.clear();
                (t.kind, t.only_marked) = (None, false);
                t.arrange(&cfg.settings);
            });
        }
        self.bump();
        self.sync(side);
        self.win.invoke_focus_list();
    }

    pub fn kinds_menu(self: &Rc<Self>) {
        let side = self.active.get();
        if self.look(side) == Look::Tree {
            return self.toast(tr("There are only folders in the tree"));
        }
        let (kinds, now) = {
            let cfg = self.cfg.borrow();
            self.with_tab(side, |t| (t.kinds(&cfg.settings), t.kind))
        };
        let all: usize = kinds.iter().map(|k| k.1).sum();
        let set = move |app: &Rc<App>, kind: Option<FileKind>| {
            {
                let cfg = app.cfg.borrow();
                app.with_tab_mut(side, |t| {
                    t.kind = kind;
                    t.arrange(&cfg.settings);
                });
            }
            app.bump();
            app.sync(side);
        };
        let first = MenuItem::new(tr("All types"), move |app| set(app, None)).detail(all.to_string()).checked(now.is_none());
        let others = kinds.into_iter().map(|(kind, n)| {
            MenuItem::new(kind.title(), move |app| set(app, Some(kind))).detail(n.to_string()).checked(now == Some(kind))
        });
        let items: Vec<MenuItem> = [first, MenuItem::separator()].into_iter().chain(others).collect();
        let current = items.iter().position(|i| i.checked).unwrap_or(0);
        let (x, y) = self.menu_place(side);
        self.show_menu(Menu { title: tr("Filter by type"), items, width: 300.0, ..Default::default() }, x, y, current);
    }

    // ------------------------------------------------------------ Another folder

    /// The dialog of the system, where there is one; otherwise the path can be typed.
    pub fn choose_folder(self: &Rc<Self>) {
        let side = self.active.get();
        #[cfg(windows)]
        {
            let owner = crate::platform::handle(self.win.window());
            let (dir, lost) = self.with_tab(side, |t| (t.location.work_dir(), t.problem().is_some()));
            // Nobody waits for a computer that does not answer.
            let start = if lost && drives::is_network(&dir) { PathBuf::new() } else { dir };
            let pick = move || commander_core::programs::pick_folder(owner, &vfs::locate(&start).work_dir());
            background(pick, move |app, dir: Option<PathBuf>| {
                if let Some(dir) = dir {
                    app.go(side, Location::Local(dir), None);
                }
            });
        }
        #[cfg(not(windows))]
        self.win.invoke_edit_path(side as i32);
    }
}
