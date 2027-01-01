//! The pages of the settings about commands: their keys, the buttons above the
//! panels, own programs, and the settings as a file for another computer.

use crate::app::{later, App};
use crate::commands::{about, key_name};
use crate::keys::{self, Problem};
use crate::tools::SettingsTool;
use commander_core::config::{Config, Program, LINE, SPACE, TOOLBAR};
use commander_core::profile::{self, Profile};
use commander_core::{ops, tr};
use commander_ui::{KeyInfo, ProgramForm, ToolChoice};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Default)]
pub struct Setup {
    key_filter: RefCell<String>,
    /// The key that another command has, while the user is asked.
    key_wanted: RefCell<String>,
    tools_filter: RefCell<String>,
    /// The number of the own command that is being changed.
    program: Cell<Option<usize>>,
    waiting: RefCell<Option<Waiting>>,
}

/// What happens after "Apply".
enum Waiting {
    Import(Box<Profile>),
    Reset,
}

/// Keys that cannot be changed: where they work, the keys and what they do.
const FIXED: [(&str, &str, &str); 15] = [
    ("Panels", "Tab", "Other panel"),
    ("Panels", "Ins, Space", "Mark a file"),
    ("Panels", "Shift+↑, Shift+↓", "Mark while moving"),
    ("Panels", "Alt+1 … Alt+0", "Tab by number"),
    ("Panels", "Ctrl+1 … Ctrl+0", "Drive by number"),
    ("Command line", "Esc", "Clear the line"),
    ("Command line", "Tab, ↑, ↓", "Go to the panel"),
    ("Viewer", "Ctrl+F", "Search"),
    ("Viewer", "F3, Shift+F3", "Next and previous match"),
    ("Viewer", "F4", "Edit"),
    ("Viewer", "Ctrl+C", "Copy the selection"),
    ("Viewer", "Esc, Q, F10", "Close"),
    ("Editor", "Ctrl+S, F2", "Save"),
    ("Editor", "Ctrl+F, F7", "Search"),
    ("Editor", "Esc, F10", "Close"),
];

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// "{}" in a translated text.
fn with(text: &str, what: &str) -> String {
    tr(text).replacen("{}", what, 1)
}

/// What the user has to know before a profile is used.
fn report(read: &profile::Read, known: &dyn Fn(&str) -> bool, title: &dyn Fn(&str) -> String) -> String {
    let (p, mut lines) = (&read.profile, Vec::new());
    if read.newer {
        lines.push(tr("The file comes from a later version, a part of it may be lost."));
    }
    if !p.programs.is_empty() {
        lines.push(format!("{}:", tr("Own commands, each is shown before it runs for the first time")));
        lines.extend(p.programs.iter().map(|p| format!("    {}: {} {}", p.title, p.program, p.arguments)));
    }
    for (what, program) in [("Editor for F4", &p.settings.editor), ("External viewer", &p.settings.viewer)] {
        if !program.trim().is_empty() && program != commander_core::programs::SYSTEM {
            lines.push(format!("{}: {program}", tr(what)));
        }
    }
    if !p.hotlist.is_empty() {
        lines.push(format!("{}: {}", tr("Directory hotlist"), p.hotlist.len()));
    }
    if !p.workspaces.is_empty() {
        lines.push(format!("{}: {}", tr("Workspaces"), p.workspaces.len()));
    }
    if !p.searches.is_empty() {
        lines.push(format!("{}: {}", tr("Search templates"), p.searches.len()));
    }
    let own = p.settings.keys.get(keys::OS);
    match own {
        Some(own) if !own.is_empty() => lines.push(format!("{}: {}", tr("Commands with other keys"), own.len())),
        None if !p.settings.keys.is_empty() => {
            lines.push(tr("The keys are for another system, those of this one stay as they are."));
        }
        _ => {}
    }
    let mut bad = Vec::new();
    for (name, problem) in own.map(|own| keys::problems(own, known)).unwrap_or_default() {
        bad.push(match problem {
            Problem::Unknown => format!("{}: {name}", tr("Unknown command")),
            Problem::Refused(key, why) => format!("{} — {}: {}", keys::shown(&key), title(&name), tr(why)),
            Problem::Twice(key, other) => {
                format!("{} — {}: {}", keys::shown(&key), title(&name), with("the key belongs to \"{}\"", &title(&other)))
            }
        });
    }
    let buttons = p.settings.toolbar.iter().chain(&p.settings.quick_actions);
    for name in buttons.filter(|n| ![LINE, SPACE].contains(&n.as_str()) && !known(n)) {
        let line = format!("{}: {name}", tr("Unknown command"));
        if !bad.contains(&line) {
            bad.push(line);
        }
    }
    bad.extend(read.unknown.iter().map(|n| format!("{}: {n}", tr("Unknown setting"))));
    if !bad.is_empty() {
        lines.push(format!("\n{}:", tr("This will not be used")));
        lines.extend(bad.into_iter().map(|b| format!("    {b}")));
    }
    lines.push(format!("\n{}", tr("The settings of now are kept in a file beside the settings.")));
    lines.join("\n")
}

/// The dialogs of the system cannot be used by a script.
fn can_browse() -> bool {
    cfg!(windows) && std::env::var_os("COMMANDER_SCRIPT").is_none()
}

impl SettingsTool {
    /// Everything that depends on commands, their keys and the language.
    pub fn show_setup(&self, app: &App) {
        self.show_keys(app);
        self.show_tools(app);
        self.show_programs_page(app);
        let key = |name| match app.key_of(name) {
            key if key.is_empty() => "—".to_string(),
            key => key,
        };
        self.win.set_delete_hint(with("{} does the opposite", &key("DeleteOther")).into());
        self.win.set_menu_hint(with("The other one: Shift + right button, {}", &key("OtherContextMenu")).into());
    }

    fn changed(&self, app: &Rc<App>) {
        app.sync_names();
        app.sync_system_menu();
        self.show_setup(app);
        app.save();
    }

    // ------------------------------------------------------------ Keys

    fn show_keys(&self, app: &App) {
        let own = app.own_keys();
        let filter = self.setup.key_filter.borrow();
        let mut rows: Vec<KeyInfo> = app
            .find_commands(&filter)
            .into_iter()
            .map(|name| KeyInfo {
                title: app.title(&name).unwrap_or_default().into(),
                area: tr("Panels").into(),
                keys: keys::of(&own, &name).iter().map(|k| keys::shown(k)).collect::<Vec<_>>().join(", ").into(),
                changed: own.contains_key(&name),
                name: name.into(),
            })
            .collect();
        let wanted = filter.trim().to_lowercase();
        for (area, keys, title) in FIXED {
            let title = tr(title);
            if title.to_lowercase().contains(&wanted) || keys.to_lowercase().contains(&wanted) {
                let (area, keys) = (tr(area).into(), keys.into());
                rows.push(KeyInfo { name: "".into(), title: title.into(), area, keys, changed: false });
            }
        }
        self.win.set_keys(model(rows));
        let name = self.win.get_key_current();
        self.win.set_key_title(app.title(&name).unwrap_or_default().into());
        let text = match about(&name) {
            "" => app.cfg.borrow().programs.iter().find(|p| p.id == name.as_str()).map(|p| p.program.clone()),
            text => Some(tr(text)),
        };
        self.win.set_key_about(text.unwrap_or_default().into());
        let chips = keys::of(&own, &name).iter().map(|k| keys::shown(k).into()).collect::<Vec<SharedString>>();
        self.win.set_key_chips(model(chips));
        self.win.set_key_changed(own.contains_key(name.as_str()));
    }

    fn say_key(&self, text: String, question: bool) {
        self.win.set_key_message(text.into());
        self.win.set_key_question(question);
    }

    fn change_keys(&self, app: &Rc<App>, change: impl FnOnce(&mut keys::Own)) {
        {
            let all = &mut app.cfg.borrow_mut().settings.keys;
            change(all.entry(keys::OS.into()).or_default());
            all.retain(|_, own| !own.is_empty());
        }
        self.win.set_key_waiting(false);
        self.say_key(String::new(), false);
        self.changed(app);
    }

    fn key_pressed(&self, app: &Rc<App>, key: &str) {
        let name = self.win.get_key_current();
        if let Some(why) = keys::refusal(key) {
            return self.say_key(format!("{}: {}", keys::shown(key), tr(why)), false);
        }
        let holder = keys::command(&app.own_keys(), key);
        if holder.as_deref() == Some(name.as_str()) {
            self.win.set_key_waiting(false);
            return self.say_key(String::new(), false);
        }
        let other = holder.and_then(|h| app.title(&h)).or(keys::built_in(key).map(tr));
        match other {
            Some(other) => {
                self.setup.key_wanted.replace(key.into());
                let text = with("The key {} belongs to:", &keys::shown(key));
                self.say_key(format!("{text} {other}"), true);
            }
            None => self.change_keys(app, |own| keys::give(own, &name, key)),
        }
    }

    // ------------------------------------------------------------ Buttons

    fn show_tools(&self, app: &App) {
        let choice = |name: &String| ToolChoice {
            name: name.as_str().into(),
            title: app.short_title(name).into(),
            keys: app.key_of(name).into(),
        };
        let chosen = app.cfg.borrow().settings.toolbar.clone();
        self.win.set_tools(model(chosen.iter().map(choice).collect()));
        let mut others = app.find_commands(&self.setup.tools_filter.borrow());
        others.retain(|n| !chosen.contains(n));
        if !chosen.iter().any(|c| c == SPACE) {
            others.push(SPACE.into());
        }
        self.win.set_tools_others(model(others.iter().map(choice).collect()));
    }

    fn change_tools(&self, app: &Rc<App>, change: impl FnOnce(&mut Vec<String>)) {
        change(&mut app.cfg.borrow_mut().settings.toolbar);
        self.changed(app);
    }

    // ------------------------------------------------------------ Own commands

    fn show_programs_page(&self, app: &App) {
        let programs = app.cfg.borrow().programs.clone();
        let rows = programs.iter().map(|p| ToolChoice {
            name: p.id.as_str().into(),
            title: p.title.as_str().into(),
            keys: app.key_of(&p.id).into(),
        });
        let rows: Vec<_> = rows.collect();
        // The fields are not touched while the user types there.
        if self.win.get_own().iter().ne(rows.iter().cloned()) {
            self.win.set_own(model(rows));
        }
        let at = self.setup.program.get().filter(|i| *i < programs.len());
        self.win.set_own_current(at.map_or(-1, |i| i as i32));
        if let Some(p) = at.map(|i| &programs[i]) {
            let form = ProgramForm {
                title: p.title.as_str().into(),
                program: p.program.as_str().into(),
                arguments: p.arguments.as_str().into(),
                folder: p.folder.as_str().into(),
            };
            if self.win.get_own_form() != form {
                self.win.set_own_form(form);
            }
        }
    }

    fn programs_changed(&self, app: &Rc<App>) {
        let quick = app.cfg.borrow().settings.quick_actions.clone();
        self.show_quick(app, &quick);
        self.changed(app);
    }

    fn change_program(&self, app: &Rc<App>) {
        let form = self.win.get_own_form();
        let at = self.setup.program.get().unwrap_or(usize::MAX);
        if let Some(p) = app.cfg.borrow_mut().programs.get_mut(at) {
            p.title = form.title.into();
            p.program = form.program.into();
            p.arguments = form.arguments.into();
            p.folder = form.folder.into();
            // The user has seen what it runs.
            p.trusted = true;
        }
        self.programs_changed(app);
    }

    fn remove_program(&self, app: &Rc<App>) {
        {
            let cfg = &mut *app.cfg.borrow_mut();
            let Some(i) = self.setup.program.get().filter(|i| *i < cfg.programs.len()) else { return };
            let id = cfg.programs.remove(i).id;
            cfg.settings.toolbar.retain(|n| *n != id);
            cfg.settings.quick_actions.retain(|n| *n != id);
            cfg.settings.keys.values_mut().for_each(|own| drop(own.remove(&id)));
        }
        self.setup.program.set(None);
        self.programs_changed(app);
    }

    // ------------------------------------------------------------ A file with the settings

    fn say(&self, title: String, report: String, question: bool) {
        self.win.set_profile_title(title.into());
        self.win.set_profile_report(report.into());
        self.win.set_profile_question(question);
    }

    fn save_profile(&self, app: &App, file: &Path) {
        let done = profile::write(&app.cfg.borrow()).and_then(|text| std::fs::write(file, text));
        let file = file.display().to_string();
        self.setup.waiting.take();
        match done {
            Ok(()) => self.say(tr("The settings are saved"), file, false),
            Err(e) => self.say(tr("Error"), format!("{file}\n{}", ops::describe(&e)), false),
        }
    }

    fn load_profile(&self, app: &App, file: &Path) {
        self.setup.waiting.take();
        let name = file.display().to_string();
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) => return self.say(tr("Error"), format!("{name}\n{}", ops::describe(&e)), false),
        };
        let Some(read) = profile::read(&text) else {
            return self.say(tr("There are no settings of Commander in this file"), name, false);
        };
        let programs = read.profile.programs.clone();
        let theirs = |n: &str| programs.iter().find(|p| p.id == n).map(|p| p.title.clone());
        let known = |n: &str| crate::commands::find(n).is_some() || theirs(n).is_some();
        let title = |n: &str| theirs(n).or_else(|| app.title(n)).unwrap_or_else(|| n.into());
        self.say(name, report(&read, &known, &title), true);
        let mut new = read.profile;
        // Keys of other systems have rules of their own and are only kept.
        if let Some(own) = new.settings.keys.get_mut(keys::OS) {
            keys::clean(own, &known);
        }
        for list in [&mut new.settings.toolbar, &mut new.settings.quick_actions] {
            list.retain(|n| [LINE, SPACE].contains(&n.as_str()) || known(n));
        }
        self.setup.waiting.replace(Some(Waiting::Import(new.into())));
    }

    fn answer(&self, app: &Rc<App>, yes: bool) {
        let Some(what) = self.setup.waiting.take().filter(|_| yes) else {
            return self.say(String::new(), String::new(), false);
        };
        app.save();
        let kept: Result<PathBuf, _> = app.cfg.borrow().backup();
        let kept = match kept {
            Ok(file) => file,
            // Without a way back nothing is changed.
            Err(e) => return self.say(tr("Error"), ops::describe(&e), false),
        };
        {
            let cfg: &mut Config = &mut app.cfg.borrow_mut();
            match what {
                Waiting::Import(new) => cfg.adopt(*new),
                Waiting::Reset => cfg.reset(),
            }
        }
        app.apply_settings();
        self.setup.program.set(None);
        self.win.set_key_current("".into());
        self.reload(app);
        app.save();
        let text = format!("{}: {}", tr("The former ones are here"), kept.display());
        self.say(tr("The settings are changed"), text, false);
    }

    /// Asks the system for a file, or takes what is typed.
    fn with_file(self: &Rc<Self>, app: &Rc<App>, save: bool, then: fn(&SettingsTool, &App, &Path)) {
        let typed = self.win.get_profile_path();
        let typed = typed.trim().trim_matches('"');
        let start = match typed {
            "" => dirs_home().join("commander-settings.json"),
            typed => PathBuf::from(typed),
        };
        #[cfg(windows)]
        if can_browse() {
            let (win, app) = (self.win.as_weak(), app.clone());
            let _ = app;
            let owner = crate::platform::handle(self.win.window());
            std::thread::spawn(move || {
                let Some(file) = commander_core::programs::pick_file(owner, &start, save, "json") else { return };
                let _ = win.upgrade_in_event_loop(move |win| {
                    win.set_profile_path(file.display().to_string().into());
                    win.invoke_profile_chosen(save);
                });
            });
            return;
        }
        let _ = save;
        then(self, app, &start);
    }

    fn browse_program(&self) {
        #[cfg(windows)]
        {
            let owner = crate::platform::handle(self.win.window());
            let (win, start) = (self.win.as_weak(), PathBuf::from(self.win.get_own_form().program.as_str()));
            std::thread::spawn(move || {
                let Some(file) = commander_core::programs::pick_file(owner, &start, false, "exe") else { return };
                let _ = win.upgrade_in_event_loop(move |win| {
                    let mut form = win.get_own_form();
                    form.program = file.display().to_string().into();
                    win.set_own_form(form);
                    win.invoke_own_changed();
                });
            });
        }
    }

    // ------------------------------------------------------------ Callbacks

    pub fn connect_setup(self: &Rc<Self>, app: &Rc<App>) {
        let win = &self.win;
        win.set_can_browse(can_browse());
        // Everything happens later: the lists that are built again are still
        // handling the event.
        let (me, a) = (Rc::downgrade(self), Rc::downgrade(app));
        let run = move |f: Box<dyn FnOnce(&Rc<SettingsTool>, &Rc<App>)>| {
            let me = me.clone();
            if let Some(app) = a.upgrade() {
                later(&app, move |app| {
                    if let Some(me) = me.upgrade() {
                        f(&me, app);
                    }
                });
            }
        };
        macro_rules! on {
            ($event:ident, |$me:ident, $app:ident $(, $arg:ident)*| $body:expr) => {
                let r = run.clone();
                win.$event(move |$($arg),*| r(Box::new(move |$me, $app| { $body; })));
            };
        }
        on!(on_key_filter, |me, app, text| {
            me.setup.key_filter.replace(text.to_string());
            me.show_keys(app)
        });
        on!(on_key_select, |me, app, name| {
            me.win.set_key_waiting(false);
            me.say_key(String::new(), false);
            me.win.set_key_current(name);
            me.show_keys(app)
        });
        on!(on_key_pressed, |me, app, text, ctrl, alt, shift| {
            // AltGr types characters.
            let altgr = ctrl && alt && text.chars().all(|c| !c.is_control() && c < '\u{f700}');
            if let Some(key) = key_name(&text, ctrl && !altgr, alt && !altgr, shift) {
                me.key_pressed(app, &key);
            }
        });
        on!(on_key_removed, |me, app, i| {
            let name = me.win.get_key_current();
            let key = keys::of(&app.own_keys(), &name).into_iter().nth(i as usize);
            if let Some(key) = key {
                me.change_keys(app, |own| keys::take(own, &name, &key));
            }
        });
        on!(on_key_reset, |me, app| {
            let name = me.win.get_key_current();
            me.change_keys(app, |own| keys::reset(own, &name))
        });
        on!(on_key_reset_all, |me, app| {
            let _ = app;
            me.win.set_key_waiting(false);
            me.win.set_key_current("".into());
            me.say_key(tr("All commands get their usual keys again. Your keys will be lost."), true)
        });
        on!(on_key_answer, |me, app, yes| {
            let name = me.win.get_key_current();
            let key = me.setup.key_wanted.take();
            if !yes {
                me.win.set_key_waiting(false);
                me.say_key(String::new(), false);
            } else if name.is_empty() {
                me.change_keys(app, |own| own.clear());
            } else {
                me.change_keys(app, |own| keys::give(own, &name, &key));
            }
        });

        on!(on_tools_filter, |me, app, text| {
            me.setup.tools_filter.replace(text.to_string());
            me.show_tools(app)
        });
        on!(on_tools_add, |me, app, name| me.change_tools(app, |t| t.push(name.into())));
        on!(on_tools_removed, |me, app, i| me.change_tools(app, |t| {
            if (i as usize) < t.len() {
                t.remove(i as usize);
            }
        }));
        on!(on_tools_moved, |me, app, i, by| me.change_tools(app, |t| {
            let to = (i + by).max(0) as usize;
            if to < t.len() {
                t.swap(i as usize, to);
            }
        }));
        on!(on_tools_reset, |me, app| me.change_tools(app, |t| *t = TOOLBAR.map(String::from).to_vec()));

        on!(on_own_select, |me, app, i| {
            me.setup.program.set(Some(i as usize));
            me.show_programs_page(app)
        });
        on!(on_own_add, |me, app| {
            {
                let programs = &mut app.cfg.borrow_mut().programs;
                let id = profile::free_id(programs);
                let title = tr("New command");
                programs.push(Program { id, title, arguments: "{files}".into(), trusted: true, ..Default::default() });
                me.setup.program.set(Some(programs.len() - 1));
            }
            me.programs_changed(app)
        });
        on!(on_own_removed, |me, app| me.remove_program(app));
        on!(on_own_changed, |me, app| me.change_program(app));
        on!(on_own_browse, |me, app| {
            let _ = app;
            me.browse_program()
        });

        on!(on_profile_save, |me, app| me.with_file(app, true, SettingsTool::save_profile));
        on!(on_profile_load, |me, app| me.with_file(app, false, SettingsTool::load_profile));
        on!(on_profile_chosen, |me, app, save| {
            let file = PathBuf::from(me.win.get_profile_path().as_str());
            if save { me.save_profile(app, &file) } else { me.load_profile(app, &file) }
        });
        on!(on_profile_reset, |me, app| {
            let _ = app;
            me.setup.waiting.replace(Some(Waiting::Reset));
            let text = tr("The settings of now are kept in a file beside the settings.");
            me.say(tr("All settings, keys and buttons become as in a new installation."), text, true)
        });
        on!(on_profile_answer, |me, app, yes| me.answer(app, yes));
    }
}

fn dirs_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_is_explained() {
        let text = format!(
            r#"{{"format":"commander-profile","version":1,"settings":{{"glow":1,"editor":"evil.exe","toolbar":["Copy","-","Magic"],
            "keys":{{"{}":{{"Copy":["F5"],"Edit":["F5"],"Magic":["F6"],"User.1":["Ctrl+1"]}}}}}},
            "programs":[{{"id":"User.1","title":"Pack","program":"7z.exe","arguments":"a {{files}}"}}]}}"#,
            keys::OS
        );
        let read = profile::read(&text).unwrap();
        let known = |n: &str| crate::commands::find(n).is_some() || n == "User.1";
        let said = report(&read, &known, &|n| n.to_string());
        for part in ["Pack: 7z.exe a {files}", "evil.exe", "F5 — Edit", "Magic", "glow"] {
            assert!(said.contains(part), "{part} is not in\n{said}");
        }
        assert_eq!(said.matches("Magic").count(), 1, "{said}");
        assert!(!said.contains("Ctrl+1"));
    }
}
