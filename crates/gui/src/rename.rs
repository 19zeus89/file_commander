//! The window that renames many files at once.

use crate::app::{App, Child};
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::ops::{Job, Op};
use commander_core::rename::{self, Area, Case, Preview, Rules, Source, Template, EXAMPLES};
use commander_core::sort::compare_names;
use commander_core::{entry, tr};
use commander_ui::{RenameForm, RenamePart, RenameRow, RenameTemplate, RenameWindow};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

/// The buttons that write into the mask.
const PARTS: [(&str, &str); 12] = [
    ("Name", "[N]"),
    ("Part of the name", "[N1-3]"),
    ("Extension", "[E]"),
    ("Counter", "[C]"),
    ("Folder", "[P]"),
    ("Date", "[YYYY]-[MM]-[DD]"),
    ("Year", "[YYYY]"),
    ("Month", "[MM]"),
    ("Day", "[DD]"),
    ("Time", "[hh]-[nn]-[ss]"),
    ("Hour", "[hh]"),
    ("Minute", "[nn]"),
];

struct RenameTool {
    win: RenameWindow,
    app: Weak<App>,
    files: RefCell<Vec<Source>>,
    previews: RefCell<Vec<Preview>>,
    /// The last renaming the other way round.
    back: RefCell<Vec<(PathBuf, PathBuf)>>,
}

window!(RenameTool, RenameWindow, (1080, 700), |_this| {});

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn form(r: &Rules) -> RenameForm {
    let case = |c: Case| Case::ALL.iter().position(|a| *a == c).unwrap_or(0) as i32;
    RenameForm {
        name: r.name.as_str().into(),
        ext: r.ext.as_str().into(),
        find: r.find.as_str().into(),
        replace: r.replace.as_str().into(),
        area: Area::ALL.iter().position(|a| *a == r.area).unwrap_or(0) as i32,
        regex: r.regex,
        match_case: r.case_sensitive,
        name_case: case(r.name_case),
        ext_case: case(r.ext_case),
        start: r.start.to_string().into(),
        step: r.step.to_string().into(),
        width: r.width as i32,
    }
}

fn rules(f: &RenameForm) -> Result<Rules, String> {
    let number =
        |s: &SharedString| s.trim().parse::<i64>().map_err(|_| tr("The counter must be a whole number"));
    let case = |i: i32| Case::ALL.get(i as usize).copied().unwrap_or(Case::Keep);
    Ok(Rules {
        name: f.name.to_string(),
        ext: f.ext.to_string(),
        find: f.find.to_string(),
        replace: f.replace.to_string(),
        area: Area::ALL.get(f.area as usize).copied().unwrap_or(Area::Whole),
        regex: f.regex,
        case_sensitive: f.match_case,
        name_case: case(f.name_case),
        ext_case: case(f.ext_case),
        start: number(&f.start)?,
        step: number(&f.step)?,
        width: f.width.max(1) as usize,
    })
}

/// Puts something in the place of the selection. The offsets are bytes. Also gives
/// the place behind it.
fn insert(text: &str, what: &str, a: i32, b: i32) -> (String, usize) {
    let at = |n: i32| {
        let mut n = (n.max(0) as usize).min(text.len());
        while !text.is_char_boundary(n) {
            n -= 1;
        }
        n
    };
    let (from, to) = (at(a.min(b)), at(a.max(b)));
    (format!("{}{what}{}", &text[..from], &text[to..]), from + what.len())
}

pub fn open(app: &Rc<App>) {
    let side = app.active.get();
    if app.location(side).is_archive() {
        return app.info(&tr("Not supported"), tr("This does not work inside an archive."));
    }
    let files: Vec<Source> = app
        .targets()
        .into_iter()
        .map(|e| Source { is_dir: e.is_dir(), modified: e.modified, size: e.size, path: e.path })
        .collect();
    if files.is_empty() {
        return app.toast(tr("No files are selected"));
    }
    let win = new_window!(app, RenameWindow);
    win.set_form(form(&Rules::default()));
    win.set_sample(files[0].name().into());
    win.set_examples(model(
        EXAMPLES.iter().map(|(mask, name)| RenameTemplate { title: (*mask).into(), detail: (*name).into() }).collect(),
    ));
    let t = Rc::new(RenameTool {
        win,
        app: Rc::downgrade(app),
        files: RefCell::new(files),
        previews: Default::default(),
        back: Default::default(),
    });
    t.show_templates();
    t.preview();

    /// Calls a method of the tool while the window is there.
    macro_rules! on {
        ($event:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
            let me = Rc::downgrade(&t);
            t.win.$event(move |$($arg),*| {
                if let Some($me) = me.upgrade() {
                    $body
                }
            });
        }};
    }
    on!(on_changed, |me| me.preview());
    on!(on_reset, |me| me.take(&Rules::default()));
    on!(on_insert, |me, code| me.insert(&code));
    on!(on_run, |me| me.run());
    on!(on_undo, |me| me.undo());
    on!(on_move, |me, by| me.shift(by));
    on!(on_sort, |me, by| me.sort(by));
    on!(on_take_example, |me, i| me.take(&Rules { name: EXAMPLES[i as usize].0.into(), ..Rules::default() }));
    on!(on_take_template, |me, i| {
        let rules = me.app.upgrade().and_then(|a| a.cfg.borrow().renames.get(i as usize).map(|t| t.rules.clone()));
        if let Some(rules) = rules {
            me.take(&rules);
        }
    });
    on!(on_remove_template, |me, i| me.templates(|list| {
        if (i as usize) < list.len() {
            list.remove(i as usize);
        }
    }));
    on!(on_save_template, |me, name| me.save_template(name.trim()));
    t.show(app);
}

impl RenameTool {
    /// Rules of an example or a template.
    fn take(&self, rules: &Rules) {
        self.win.set_form(form(rules));
        self.win.set_templates_open(false);
        self.preview();
        self.win.invoke_mark(-1);
    }

    fn insert(&self, code: &str) {
        let mut f = self.win.get_form();
        let field = if self.win.get_into_ext() { &mut f.ext } else { &mut f.name };
        let (text, at) = insert(field, code, self.win.get_anchor(), self.win.get_cursor());
        *field = text.into();
        self.win.set_form(f);
        self.win.invoke_mark(at as i32);
        self.preview();
    }

    fn templates(&self, change: impl FnOnce(&mut Vec<Template>)) {
        let Some(app) = self.app.upgrade() else { return };
        change(&mut app.cfg.borrow_mut().renames);
        app.save();
        // The row that was clicked is still busy with it.
        let me = self.win.as_weak();
        crate::app::later(&app, move |app| {
            if let Some(win) = me.upgrade() {
                show_templates(&win, app);
            }
        });
    }

    fn save_template(&self, name: &str) {
        let rules = match rules(&self.win.get_form()) {
            Ok(r) if !name.is_empty() => r,
            Ok(_) => return,
            Err(why) => return self.win.set_status(why.into()),
        };
        self.templates(|list| match list.iter_mut().find(|t| t.name == name) {
            Some(old) => old.rules = rules,
            None => list.push(Template { name: name.into(), rules }),
        });
        self.win.set_template_name(Default::default());
        self.win.set_status(format!("{}: {name}", tr("The template has been saved")).into());
    }

    fn show_templates(&self) {
        if let Some(app) = self.app.upgrade() {
            show_templates(&self.win, &app);
        }
    }

    /// Moves the chosen row, which changes the numbers.
    fn shift(&self, by: i32) {
        let i = self.win.get_current();
        let to = i + by;
        {
            let mut files = self.files.borrow_mut();
            let fits = |n: i32| n >= 0 && (n as usize) < files.len();
            if !fits(i) || !fits(to) {
                return;
            }
            files.swap(i as usize, to as usize);
        }
        self.preview();
        self.win.invoke_show(to);
    }

    fn sort(&self, by: i32) {
        let Some(app) = self.app.upgrade() else { return };
        let options = app.cfg.borrow().settings.sort_options();
        {
            let mut files = self.files.borrow_mut();
            let ext = |f: &Source| if f.is_dir { String::new() } else { entry::split_ext(&f.name()).1.to_string() };
            // Equal ones keep their order.
            match by {
                0 => files.sort_by(|a, b| compare_names(&a.name(), &b.name(), options)),
                1 => files.sort_by(|a, b| compare_names(&ext(a), &ext(b), options)),
                2 => files.sort_by_key(|f| f.size),
                3 => files.sort_by_key(|f| f.modified),
                _ => files.reverse(),
            }
        }
        self.win.set_current(-1);
        self.preview();
    }

    fn run(self: &Rc<Self>) {
        if !self.win.get_valid() {
            return;
        }
        match rename::pairs(&self.files.borrow(), &self.previews.borrow()) {
            Ok(pairs) => self.apply(pairs, true),
            Err(e) => self.win.set_status(commander_core::ops::describe(&e).replace('\n', " ").into()),
        }
    }

    fn undo(self: &Rc<Self>) {
        let back = self.back.take();
        if !back.is_empty() {
            self.apply(back, false);
        }
    }

    fn apply(self: &Rc<Self>, pairs: Vec<(PathBuf, PathBuf)>, undoable: bool) {
        let Some(app) = self.app.upgrade() else { return };
        // Nothing can be started twice.
        self.win.set_valid(false);
        self.win.set_undoable(false);
        let me = self.clone();
        // What is to be told or asked is in the main window.
        app.run_op(Op::spawn(Job::Rename(pairs.clone())), Some(Box::new(move |app, p| {
            let why = match p.errors.first() {
                Some(e) => Some(e.clone()),
                None if p.cancelled => Some(tr("Nothing has been renamed")),
                None => None,
            };
            if why.is_none() {
                let new: HashMap<&PathBuf, &PathBuf> = pairs.iter().map(|(a, b)| (a, b)).collect();
                for f in me.files.borrow_mut().iter_mut() {
                    if let Some(to) = new.get(&f.path) {
                        f.path = (*to).clone();
                    }
                }
                *me.back.borrow_mut() = match undoable {
                    true => pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect(),
                    false => Vec::new(),
                };
                me.win.set_form(form(&Rules::default()));
            } else if !undoable {
                *me.back.borrow_mut() = pairs;
            }
            me.win.set_undoable(!me.back.borrow().is_empty());
            me.preview();
            me.win.set_status(why.unwrap_or_else(|| tr("Done")).replace('\n', " ").into());
            app.refresh(0);
            app.refresh(1);
        })));
    }

    fn preview(&self) {
        self.show_parts();
        let rules = rules(&self.win.get_form());
        if let Ok(r) = &rules {
            let trial = rename::trial(&self.win.get_sample(), r);
            self.win.set_trial_wrong(trial.is_err());
            self.win.set_trial(trial.unwrap_or_else(|why| why).replace('\n', " ").into());
        }
        let list = rules.and_then(|r| rename::preview(&self.files.borrow(), &r));
        let list = match list {
            Ok(l) => l,
            Err(e) => {
                // The names stay visible; nothing can be renamed now.
                self.win.set_status(e.replace('\n', " ").into());
                self.win.set_valid(false);
                return;
            }
        };
        let changed = list.iter().filter(|p| p.old != p.new).count();
        let errors = list.iter().filter(|p| p.error.is_some()).count();
        self.win.set_rows(model(
            list.iter()
                .map(|p| RenameRow {
                    old: p.old.as_str().into(),
                    new: p.new.as_str().into(),
                    error: p.error.as_deref().unwrap_or_default().into(),
                    changed: p.old != p.new,
                })
                .collect(),
        ));
        let mut status = format!("{}: {changed} / {}", tr("Will be renamed"), list.len());
        if errors > 0 {
            status += &format!("   {}: {errors}", tr("Problems"));
        }
        self.win.set_status(status.into());
        self.win.set_valid(changed > 0 && errors == 0);
        *self.previews.borrow_mut() = list;
    }

    /// The buttons with what they give for the first file.
    fn show_parts(&self) {
        let files = self.files.borrow();
        let Some(first) = files.first() else { return };
        let width = self.win.get_form().width.max(1) as usize;
        let part = |&(title, code): &(&str, &str)| {
            let rules = Rules { name: code.into(), ext: String::new(), width, ..Rules::default() };
            let list = rename::preview(std::slice::from_ref(first), &rules).unwrap_or_default();
            let example = list.first().map(|p| p.new.clone()).unwrap_or_default();
            RenamePart { title: tr(title).into(), code: code.into(), example: example.into() }
        };
        self.win.set_parts(model(PARTS.iter().map(part).collect()));
    }
}

fn show_templates(win: &RenameWindow, app: &App) {
    let cfg = app.cfg.borrow();
    let about = |r: &Rules| match r.find.is_empty() {
        true => format!("{}.{}", r.name, r.ext),
        false => format!("{} → {}", r.find, r.replace),
    };
    let list = cfg.renames.iter();
    win.set_templates(model(
        list.map(|t| RenameTemplate { title: t.name.as_str().into(), detail: about(&t.rules).into() }).collect(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_writes_at_the_cursor() {
        assert_eq!(insert("[N]", "[C]", 3, 3), ("[N][C]".into(), 6));
        assert_eq!(insert("[N]", "[C]", 0, 0), ("[C][N]".into(), 3));
        assert_eq!(insert("ab[N]", "x", 2, 0), ("x[N]".into(), 1));
        // Not in the middle of a letter, and not behind the end.
        assert_eq!(insert("я", "x", 1, 1), ("xя".into(), 1));
        assert_eq!(insert("a", "x", 9, 9), ("ax".into(), 2));
    }

    #[test]
    fn rules_and_the_form() {
        let r = Rules { name: "[C]".into(), area: Area::Extension, ext_case: Case::ALL[2], width: 3, start: -5, ..Rules::default() };
        assert_eq!(rules(&form(&r)).unwrap(), r);
        assert!(rules(&RenameForm { start: "x".into(), step: "1".into(), ..form(&r) }).is_err());
    }
}
