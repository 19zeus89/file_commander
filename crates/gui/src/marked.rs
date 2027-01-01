//! The window where favourites and workspaces are put in order.

use crate::app::{later, App, Child};
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::config::{Bookmark, SavedPanel, Workspace};
use commander_core::workspace::{groups, in_groups, move_favourite, move_group, rename_group};
use commander_core::{format, fs, tr, vfs};
use commander_ui::{MarkForm, MarkRow, MarkedWindow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// What a line of the list is; the numbers are those in the settings.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    Group(String),
    Mark(usize),
    Space(usize),
}

struct MarkedTool {
    win: MarkedWindow,
    rows: RefCell<Vec<Row>>,
}

window!(MarkedTool, MarkedWindow, (900, 580), |_this| {});

/// The lines of the favourites, which have to be in groups already.
fn rows(list: &[Bookmark]) -> Vec<Row> {
    let mut out = Vec::new();
    for group in groups(list) {
        if !group.is_empty() {
            out.push(Row::Group(group.clone()));
        }
        out.extend((0..list.len()).filter(|&i| list[i].group == group).map(Row::Mark));
    }
    out
}

/// All folders of a workspace, the ends of long paths.
fn folders(w: &Workspace) -> String {
    let panel = |title: &str, p: &SavedPanel| {
        let tabs = p.tabs.iter().enumerate().map(|(i, t)| {
            let sign = if i == p.active && p.tabs.len() > 1 { "•" } else { "  " };
            format!("{sign} {}", format::short_path(&fs::show(&t.path), 38))
        });
        format!("{}\n{}", tr(title), tabs.collect::<Vec<_>>().join("\n"))
    };
    format!("{}\n\n{}", panel("Left panel", &w.left), panel("Right panel", &w.right))
}

/// `page` is 0 for the favourites and 1 for the workspaces.
pub fn open(app: &Rc<App>, page: i32) {
    let win = new_window!(app, MarkedWindow);
    win.set_page(page);
    win.set_can_browse(cfg!(windows));
    {
        let mut cfg = app.cfg.borrow_mut();
        cfg.hotlist = in_groups(&cfg.hotlist);
    }
    let t = Rc::new(MarkedTool { win, rows: Default::default() });
    /// Calls a method of the tool when the event is over.
    macro_rules! on {
        ($event:ident, |$me:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
            let (me, app) = (Rc::downgrade(&t), Rc::downgrade(app));
            t.win.$event(move |$($arg),*| {
                let me = me.clone();
                let Some(app) = app.upgrade() else { return };
                later(&app, move |$app| {
                    if let Some($me) = me.upgrade() {
                        $body
                    }
                });
            });
        }};
    }
    on!(on_page_changed, |me, app| me.load(app, 0));
    on!(on_chosen, |me, app, i| me.choose(app, i as usize));
    on!(on_opened, |me, app, i| me.open_row(app, i as usize));
    on!(on_added, |me, app| me.add(app));
    on!(on_moved, |me, app, by| me.shift(app, by as isize));
    on!(on_name_edited, |me, app| me.rename(app));
    on!(on_folder_edited, |me, app| {
        let Some(Row::Mark(i)) = me.row() else { return };
        let text = me.win.get_form().folder;
        let text = text.trim();
        if !text.is_empty() {
            app.cfg.borrow_mut().hotlist[i].path = vfs::resolve_input(Path::new(""), text);
            me.show_row(app);
        }
    });
    on!(on_group_chosen, |me, app| {
        let form = me.win.get_form();
        // The name of a new one is still to be typed.
        if form.group + 1 < me.win.get_groups().row_count() as i32 {
            let name = if form.group == 0 { SharedString::new() } else { me.win.get_groups().row_data(form.group as usize).unwrap_or_default() };
            me.put_into(app, &name);
        }
    });
    on!(on_group_named, |me, app| {
        let name = me.win.get_form().new_group;
        if !name.trim().is_empty() {
            me.put_into(app, name.trim());
        }
    });
    on!(on_replaced, |me, app| {
        let Some(Row::Space(i)) = me.row() else { return };
        let name = app.cfg.borrow().workspaces[i].name.clone();
        app.keep_workspace(&name);
        me.load(app, i);
        me.win.set_status(format!("{}: {name}", tr("Saved")).into());
    });
    on!(on_removed, |me, app| match me.row() {
        Some(Row::Space(i)) => {
            let text = tr("Delete the workspace “{}”? The folders themselves stay as they are.");
            me.win.set_question(text.replacen("{}", &app.cfg.borrow().workspaces[i].name, 1).into());
            me.win.invoke_take_keys();
        }
        Some(_) => me.remove(app),
        None => {}
    });
    on!(on_answered, |me, app, yes| {
        me.win.set_question(SharedString::new());
        me.win.invoke_take_keys();
        if yes {
            me.remove(app);
        }
    });
    on!(on_browse, |me, _app| me.browse());
    t.load(app, 0);
    t.show(app);
}

impl MarkedTool {
    fn row(&self) -> Option<Row> {
        self.rows.borrow().get(usize::try_from(self.win.get_current()).ok()?).cloned()
    }

    fn line(&self, app: &App, row: &Row) -> MarkRow {
        let cfg = app.cfg.borrow();
        match row {
            Row::Group(name) => MarkRow { title: name.into(), heading: true, ..Default::default() },
            Row::Mark(i) => {
                let b = &cfg.hotlist[*i];
                MarkRow { title: b.title.as_str().into(), detail: fs::show(&b.path).into(), heading: false }
            }
            Row::Space(i) => {
                let w = &cfg.workspaces[*i];
                MarkRow { title: w.name.as_str().into(), detail: w.about().into(), heading: false }
            }
        }
    }

    /// The whole list again; the line with this number is chosen.
    fn load(&self, app: &App, current: usize) {
        let list = match self.win.get_page() {
            0 => rows(&app.cfg.borrow().hotlist),
            _ => (0..app.cfg.borrow().workspaces.len()).map(Row::Space).collect(),
        };
        let shown: Vec<MarkRow> = list.iter().map(|r| self.line(app, r)).collect();
        let last = list.len() as i32 - 1;
        *self.rows.borrow_mut() = list;
        self.win.set_rows(ModelRc::new(VecModel::from(shown)));
        self.win.set_status(SharedString::new());
        self.win.set_current(-1);
        self.choose(app, (current as i32).min(last).max(0) as usize);
    }

    fn load_at(&self, app: &App, wanted: &Row) {
        let at = rows(&app.cfg.borrow().hotlist).iter().position(|r| r == wanted);
        self.load(app, at.unwrap_or(0));
    }

    /// The line of what is being edited.
    fn show_row(&self, app: &App) {
        if let Some(row) = self.row() {
            self.win.get_rows().set_row_data(self.win.get_current() as usize, self.line(app, &row));
        }
        app.save();
    }

    fn choose(&self, app: &App, i: usize) {
        let row = self.rows.borrow().get(i).cloned();
        self.win.set_current(if row.is_some() { i as i32 } else { -1 });
        self.win.set_status(SharedString::new());
        let cfg = app.cfg.borrow();
        let known = groups(&cfg.hotlist);
        let (form, up, down) = match &row {
            None => (MarkForm::default(), false, false),
            Some(Row::Group(name)) => {
                let at = known.iter().position(|g| g == name).unwrap_or(0);
                (MarkForm { kind: 2, name: name.into(), ..Default::default() }, at > 1, at + 1 < known.len())
            }
            Some(Row::Mark(n)) => {
                let b = &cfg.hotlist[*n];
                let same: Vec<usize> = (0..cfg.hotlist.len()).filter(|&i| cfg.hotlist[i].group == b.group).collect();
                let form = MarkForm {
                    kind: 1,
                    name: b.title.as_str().into(),
                    folder: fs::show(&b.path).into(),
                    group: known.iter().position(|g| *g == b.group).unwrap_or(0) as i32,
                    ..Default::default()
                };
                (form, same.first() != Some(n), same.last() != Some(n))
            }
            Some(Row::Space(n)) => {
                let w = &cfg.workspaces[*n];
                let form = MarkForm { kind: 3, name: w.name.as_str().into(), about: folders(w).into(), ..Default::default() };
                (form, *n > 0, n + 1 < cfg.workspaces.len())
            }
        };
        let first = tr("Without a group");
        let names = [first].into_iter().chain(known.into_iter().skip(1)).chain([tr("New group…")]);
        self.win.set_groups(ModelRc::new(VecModel::from(names.map(SharedString::from).collect::<Vec<_>>())));
        self.win.set_form(form);
        self.win.set_can_up(up);
        self.win.set_can_down(down);
    }

    fn open_row(&self, app: &Rc<App>, i: usize) {
        let row = self.rows.borrow().get(i).cloned();
        match row {
            Some(Row::Mark(n)) => {
                let path = app.cfg.borrow().hotlist[n].path.clone();
                app.go(app.active.get(), vfs::locate(&path), None);
            }
            Some(Row::Space(n)) => {
                let w = app.cfg.borrow().workspaces[n].clone();
                app.open_workspace(&w);
            }
            _ => return,
        }
        // It has done what it was called for.
        self.win.invoke_leave();
    }

    fn add(&self, app: &Rc<App>) {
        if self.win.get_page() == 1 {
            let name = {
                let cfg = app.cfg.borrow();
                let free = |n: &usize| !cfg.workspaces.iter().any(|w| w.name == format!("{} {n}", tr("Workspace")));
                format!("{} {}", tr("Workspace"), (1..).find(free).unwrap_or(1))
            };
            app.keep_workspace(&name);
            let last = app.cfg.borrow().workspaces.len() - 1;
            self.load(app, last);
        } else {
            let (path, title) = (app.work_dir(), app.location(app.active.get()).title());
            // Into the group that is being looked at.
            let group = match self.row() {
                Some(Row::Group(name)) => name,
                Some(Row::Mark(i)) => app.cfg.borrow().hotlist[i].group.clone(),
                _ => String::new(),
            };
            let new = {
                let mut cfg = app.cfg.borrow_mut();
                let at = cfg.hotlist.iter().rposition(|b| b.group == group).map_or(0, |i| i + 1);
                cfg.hotlist.insert(at, Bookmark { title, path, group });
                at
            };
            app.save();
            self.load_at(app, &Row::Mark(new));
        }
        self.win.invoke_edit_name();
    }

    fn rename(&self, app: &App) {
        let name = self.win.get_form().name;
        let name = name.trim();
        self.win.set_status(SharedString::new());
        let Some(row) = self.row() else { return };
        if name.is_empty() {
            return self.win.set_status(tr("A name is needed").into());
        }
        match row {
            Row::Mark(i) => app.cfg.borrow_mut().hotlist[i].title = name.into(),
            Row::Group(old) => {
                if old == name {
                    return;
                }
                if groups(&app.cfg.borrow().hotlist).iter().any(|g| g == name) {
                    return self.win.set_status(tr("There is already one with this name").into());
                }
                rename_group(&mut app.cfg.borrow_mut().hotlist, &old, name);
                self.rows.borrow_mut()[self.win.get_current() as usize] = Row::Group(name.into());
            }
            Row::Space(i) => {
                let old = app.cfg.borrow().workspaces[i].name.clone();
                if old == name {
                    return;
                }
                if app.cfg.borrow().workspaces.iter().any(|w| w.name == name) {
                    return self.win.set_status(tr("There is already one with this name").into());
                }
                app.cfg.borrow_mut().workspaces[i].name = name.into();
                if *app.workspace.borrow() == old {
                    *app.workspace.borrow_mut() = name.into();
                }
            }
        }
        self.show_row(app);
    }

    fn put_into(&self, app: &App, group: &str) {
        let Some(Row::Mark(i)) = self.row() else { return };
        let at = {
            let list = &mut app.cfg.borrow_mut().hotlist;
            if list[i].group == group {
                return;
            }
            let mut b = list.remove(i);
            b.group = group.into();
            let at = list.iter().rposition(|b| b.group == group).map_or(list.len(), |i| i + 1);
            let at = if group.is_empty() && !list.iter().any(|b| b.group.is_empty()) { 0 } else { at };
            list.insert(at, b);
            at
        };
        app.save();
        self.load_at(app, &Row::Mark(at));
    }

    fn shift(&self, app: &App, by: isize) {
        let wanted = {
            let cfg = &mut *app.cfg.borrow_mut();
            match self.row() {
                Some(Row::Mark(i)) => Row::Mark(move_favourite(&mut cfg.hotlist, i, by)),
                Some(Row::Group(name)) => {
                    move_group(&mut cfg.hotlist, &name, by);
                    Row::Group(name)
                }
                Some(Row::Space(i)) => {
                    let to = i.saturating_add_signed(by).min(cfg.workspaces.len() - 1);
                    cfg.workspaces.swap(i, to);
                    Row::Space(to)
                }
                None => return,
            }
        };
        app.save();
        match wanted {
            Row::Space(i) => self.load(app, i),
            row => self.load_at(app, &row),
        }
    }

    fn remove(&self, app: &App) {
        let at = self.win.get_current().max(0) as usize;
        {
            let cfg = &mut *app.cfg.borrow_mut();
            match self.row() {
                Some(Row::Mark(i)) => drop(cfg.hotlist.remove(i)),
                Some(Row::Space(i)) => drop(cfg.workspaces.remove(i)),
                Some(Row::Group(name)) => {
                    rename_group(&mut cfg.hotlist, &name, "");
                    cfg.hotlist = in_groups(&cfg.hotlist);
                }
                None => return,
            }
        }
        app.save();
        self.load(app, at);
    }

    #[cfg(windows)]
    fn browse(&self) {
        let owner = crate::platform::handle(self.win.window());
        let start = PathBuf::from(self.win.get_form().folder.as_str());
        let win = self.win.as_weak();
        std::thread::spawn(move || {
            if let Some(dir) = commander_core::programs::pick_folder(owner, &start) {
                let _ = win.upgrade_in_event_loop(move |win| {
                    let mut form = win.get_form();
                    form.folder = fs::show(&dir).into();
                    win.set_form(form);
                    win.invoke_folder_edited();
                });
            }
        });
    }

    #[cfg(not(windows))]
    fn browse(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_the_favourites() {
        let mark = |title: &str, group: &str| Bookmark { title: title.into(), path: title.into(), group: group.into() };
        let list = in_groups(&[mark("a", "x"), mark("b", ""), mark("c", "x")]);
        assert_eq!(rows(&list), [Row::Mark(0), Row::Group("x".into()), Row::Mark(1), Row::Mark(2)]);
        assert!(rows(&[]).is_empty());
    }
}
