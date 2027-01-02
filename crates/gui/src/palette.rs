//! The list of all commands with a search, the buttons above the panels and the
//! function keys below them: everything that calls commands by their names.

use crate::app::{later, App};
use crate::commands::{find, MENUS};
use crate::keys;
use commander_core::config::{LINE, SPACE};
use commander_core::{clip, tr, Location};
use commander_ui::{FunctionInfo, KeyTips, PaletteRow, Panels, QuickIcons, Tool};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

/// The buttons at the bottom.
const FUNCTIONS: [&str; 8] = ["View", "Edit", "Copy", "Rename", "MakeDir", "Delete", "RunTerm", "Exit"];

const BUTTON: f32 = 32.0;
const GAP: f32 = 2.0;
const LINE_WIDTH: f32 = 9.0;

/// How well a command fits what was typed, 0 is best. Every word has to be found.
fn rank(title: &str, english: &str, keys: &[String], wanted: &str) -> Option<usize> {
    let (title, english, wanted) = (title.to_lowercase(), english.to_lowercase(), wanted.trim().to_lowercase());
    let bare = |k: &str| k.to_lowercase().replace(' ', "");
    if keys.iter().any(|k| bare(k) == bare(&wanted) || bare(&keys::shown(k)) == bare(&wanted)) {
        return Some(0);
    }
    if title.starts_with(&wanted) {
        return Some(1);
    }
    let words: Vec<&str> = wanted.split_whitespace().collect();
    let starts = |text: &str, w: &str| text.split(|c: char| !c.is_alphanumeric()).any(|t| t.starts_with(w));
    if words.iter().all(|w| starts(&title, w)) {
        return Some(2);
    }
    if words.iter().all(|w| title.contains(w)) {
        return Some(3);
    }
    if keys.iter().any(|k| bare(k).contains(&bare(&wanted))) {
        return Some(4);
    }
    words.iter().all(|w| starts(&english, w)).then_some(5)
}

/// How many of the buttons fit; the last ones go to the menu of the button "more".
fn fitting(widths: &[f32], room: f32) -> usize {
    let whole: f32 = widths.iter().map(|w| w + GAP).sum();
    if whole <= room {
        return widths.len();
    }
    let mut left = room - BUTTON;
    widths.iter().take_while(|w| { left -= **w + GAP; left >= 0.0 }).count()
}

impl App {
    /// The commands that fit, the best first.
    pub fn find_commands(&self, wanted: &str) -> Vec<String> {
        let own = self.own_keys();
        let all = self.all_commands().into_iter();
        let mut found: Vec<(usize, String)> = all
            .filter_map(|name| {
                let title = self.title(&name)?;
                let english = find(&name).map_or("", |c| c.title);
                Some((rank(&title, english, &keys::of(&own, &name), wanted)?, name))
            })
            .collect();
        found.sort_by_key(|f| f.0);
        found.into_iter().map(|f| f.1).collect()
    }

    pub fn open_palette(self: &Rc<Self>) {
        self.close_menu();
        self.palette_find("");
        self.win.set_palette_open(true);
    }

    pub fn palette_find(&self, wanted: &str) {
        let targets = self.targets();
        let clipboard = clip::has_files() || self.far_files().is_some();
        let (link, found) = self.with_tab(self.active.get(), |t| {
            (t.current().is_some_and(|e| e.is_link()), matches!(t.location, Location::Results { .. }))
        });
        let mut names = self.find_commands(wanted);
        names.retain(|n| match n.as_str() {
            "Palette" => false,
            "GoToFile" => found,
            "GoToTarget" => link,
            _ => true,
        });
        let own = self.own_keys();
        let mut rows: Vec<PaletteRow> = names
            .iter()
            .map(|name| {
                let why = self.obstacle(name, true, &targets, clipboard).map(tr).unwrap_or_default();
                let keys = keys::of(&own, name).iter().map(|k| keys::shown(k)).collect::<Vec<_>>().join(", ");
                let menu = MENUS.iter().find(|m| m.1.contains(&name.as_str())).map(|m| tr(m.0));
                PaletteRow {
                    name: name.as_str().into(),
                    title: self.title(name).unwrap_or_default().into(),
                    place: menu.unwrap_or_default().into(),
                    enabled: why.is_empty(),
                    detail: if why.is_empty() { keys.into() } else { why.into() },
                }
            })
            .collect();
        if wanted.trim().is_empty() {
            // What cannot be used now is not worth looking through.
            rows.sort_by_key(|r| !r.enabled);
        }
        let first = rows.iter().position(|r| r.enabled).map_or(-1, |i| i as i32);
        self.win.set_palette_rows(ModelRc::new(VecModel::from(rows)));
        self.win.set_palette_current(first);
    }

    fn close_palette(&self) {
        self.win.set_palette_open(false);
        self.win.invoke_focus_list();
    }

    pub fn connect_palette(self: &Rc<Self>) {
        crate::title::connect(self);
        let app = Rc::downgrade(self);
        self.win.on_palette_edited(move |text| app.upgrade().unwrap().palette_find(&text));
        let app = Rc::downgrade(self);
        self.win.on_palette_closed(move || later(&app.upgrade().unwrap(), |app| app.close_palette()));
        let app = Rc::downgrade(self);
        self.win.on_palette_picked(move |row| {
            // The list is still busy with this event.
            later(&app.upgrade().unwrap(), move |app| match row.enabled {
                true => {
                    app.close_palette();
                    app.command(&row.name);
                }
                // Another one may do.
                false => app.toast(format!("{}: {}", row.title, row.detail)),
            });
        });
        let app = Rc::downgrade(self);
        self.win.on_tools_room(move |width| {
            let app = app.upgrade().unwrap();
            app.tools_width.set(width);
            later(&app, |app| app.sync_tools());
        });
        let app = Rc::downgrade(self);
        self.win.on_tools_rest(move |x, y| {
            let app = app.upgrade().unwrap();
            let names = app.tools_rest.borrow().clone();
            app.command_menu(&names, x, y);
        });
    }

    // ------------------------------------------------------------ Buttons

    /// "Copy (F5)"
    fn tip(&self, name: &str) -> String {
        let title = self.title(name).unwrap_or_default();
        match self.key_of(name) {
            key if key.is_empty() => title,
            key => format!("{title} ({key})"),
        }
    }

    /// Shows the buttons above the panels as they have to be now.
    pub fn sync_tools(&self) {
        let names = self.cfg.borrow().settings.toolbar.clone();
        let icons = self.win.global::<QuickIcons>();
        let none = icons.invoke_icon("".into());
        let tool = |name: &String| {
            let kind = match name.as_str() {
                LINE => 1,
                SPACE => 2,
                _ => 0,
            };
            // Without a picture a button needs its name.
            let icon = kind == 0 && icons.invoke_icon(name.as_str().into()) != none;
            let written = kind == 0 && (!icon || name == "MakeDir");
            Tool {
                name: name.as_str().into(),
                kind,
                icon,
                title: if written { self.short_title(name).into() } else { Default::default() },
                tip: if kind == 0 { self.tip(name).into() } else { Default::default() },
                checked: self.is_checked(name),
            }
        };
        let known = |n: &&String| [LINE, SPACE].contains(&n.as_str()) || self.title(n).is_some();
        let names: Vec<String> = names.iter().filter(known).cloned().collect();
        let mut tools: Vec<Tool> = names.iter().map(tool).collect();
        let state = (format!("{tools:?}"), self.tools_width.get());
        if *self.tools_state.borrow() == state {
            return;
        }
        let widths: Vec<f32> = tools
            .iter()
            .map(|t| match t.kind {
                1 => LINE_WIDTH,
                2 => 0.0,
                _ if t.title.is_empty() => BUTTON,
                _ => {
                    let text = self.win.invoke_measure(t.title.clone(), 13.0, 400, false, false);
                    text + 18.0 + if t.icon { 22.0 } else { 0.0 }
                }
            })
            .collect();
        // The width is not known before the window appears.
        let count = match state.1 {
            w if w > 0.0 => fitting(&widths, w),
            _ => tools.len(),
        };
        let mut rest = names[count..].to_vec();
        for n in &mut rest {
            if n == SPACE {
                *n = LINE.into();
            }
        }
        rest.dedup_by(|a, b| a == LINE && a == b);
        while rest.first().is_some_and(|n| n == LINE) {
            rest.remove(0);
        }
        while rest.last().is_some_and(|n| n == LINE) {
            rest.pop();
        }
        tools.truncate(count);
        self.win.set_tools_more(!rest.is_empty());
        self.tools_rest.replace(rest);
        self.win.set_tools(ModelRc::new(VecModel::from(tools)));
        self.tools_state.replace(state);
    }

    /// The names and the keys that are shown in the window; after a change of the
    /// language or of the keys.
    pub fn sync_names(&self) {
        let functions = FUNCTIONS.map(|name| FunctionInfo {
            name: name.into(),
            key: self.key_of(name).into(),
            title: self.title(name).unwrap_or_default().into(),
        });
        self.win.set_functions(ModelRc::new(VecModel::from(functions.to_vec())));
        self.win.set_title_hint(match self.key_of("Palette") {
            key if key.is_empty() => tr("Search for commands"),
            key => format!("{} ({key})", tr("Search for commands")),
        }.into());
        self.win.global::<Panels>().set_tips(KeyTips {
            back: self.tip("ViewHistoryPrev").into(),
            forward: self.tip("ViewHistoryNext").into(),
            parent: self.tip("ChangeDirToParent").into(),
            root: self.tip("ChangeDirToRoot").into(),
            hotlist: self.tip("DirHotList").into(),
            history: self.tip("DirHistory").into(),
        });
        // One of them has a key, too.
        (0..2).for_each(|side| self.sync_drives(side));
        self.sync_tools();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_found() {
        let keys = |k: &[&str]| k.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let copy = |w: &str| rank("Копировать имена с путём", "Copy names with the path", &keys(&["Ctrl+Shift+C"]), w);
        assert_eq!(copy(""), Some(1));
        assert_eq!(copy("копир"), Some(1));
        assert_eq!(copy("пут имен"), Some(2));
        assert_eq!(copy("ировать"), Some(3));
        assert_eq!(copy("ctrl+shift+c"), Some(0));
        assert_eq!(copy("shift+c"), Some(4));
        assert_eq!(copy("path"), Some(5));
        assert_eq!(copy("удалить"), None);
        // As the key is shown, too.
        let sign = if cfg!(target_os = "macos") { "⌥←" } else { "Alt+←" };
        assert_eq!(rank("Назад", "Back", &keys(&["Alt+Left"]), sign), Some(0));
    }

    #[test]
    fn a_narrow_window_has_fewer_buttons() {
        let widths = [100.0, 32.0, 9.0, 32.0];
        assert_eq!(fitting(&widths, 181.0), 4);
        assert_eq!(fitting(&widths, 180.0), 3);
        assert_eq!(fitting(&widths, 140.0), 1);
        assert_eq!(fitting(&widths, 20.0), 0);
    }
}
