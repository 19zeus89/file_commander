//! The window that changes the attributes and the times of files.

use crate::app::{background, App, Child};
use crate::files::attribute_bits;
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::fs::Times;
use commander_core::ops::{AttrChange, Job, Only};
use commander_core::{drives, format, fs, network, tr, Entry};
use commander_ui::{AttributesForm, AttributesWindow, SearchAttribute};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::SystemTime;

/// What a box says. The numbers are those of `TriBox`.
const LEAVE: i32 = 0;
const SET: i32 = 1;
const CLEAR: i32 = 2;

struct AttributesTool {
    win: AttributesWindow,
    app: Weak<App>,
    targets: Vec<Entry>,
    bits: Vec<(&'static str, u32)>,
    /// How the files are now.
    first: Vec<i32>,
    states: RefCell<Vec<i32>>,
    /// The boxes that the user has chosen.
    touched: RefCell<Vec<bool>>,
    done: Cell<bool>,
}

window!(AttributesTool, AttributesWindow, (600, 610), |_this| {});

/// What all files have in common.
fn common(files: &[Entry], bit: u32) -> i32 {
    match files.iter().filter(|e| e.attrs & bit != 0).count() {
        0 => CLEAR,
        n if n == files.len() => SET,
        _ => LEAVE,
    }
}

/// What a click makes of a box. Leaving it as it is makes a difference only
/// where the files are not alike, else a box is just on or off.
fn next(state: i32, alike: bool) -> i32 {
    match state {
        SET => CLEAR,
        CLEAR if !alike => LEAVE,
        _ => SET,
    }
}

/// The bits to set and to clear. What the files have already needs no work, but
/// that is not known about the contents of folders.
fn change(bits: &[(&str, u32)], first: &[i32], now: &[i32], inside: bool) -> (u32, u32) {
    let mut out = (0, 0);
    for ((_, bit), (first, now)) in bits.iter().zip(first.iter().zip(now)) {
        match *now {
            SET if inside || first != now => out.0 |= bit,
            CLEAR if inside || first != now => out.1 |= bit,
            _ => {}
        }
    }
    out
}

/// "31.12.2026" and "15:49:15"
fn parts(t: Option<SystemTime>) -> (SharedString, SharedString) {
    let text = format::date_to_edit(t);
    let (day, time) = text.split_once(' ').unwrap_or_default();
    (day.into(), time.into())
}

/// `None` leaves the time as it is.
fn moment(on: bool, day: &str, time: &str) -> Result<Option<SystemTime>, String> {
    if !on {
        return Ok(None);
    }
    let text = format!("{} {}", day.trim(), time.trim());
    let time = format::parse_date_seconds(&text).ok_or_else(|| format!("{}: {}", tr("Wrong date or time"), text.trim()));
    time.map(Some)
}

pub fn open(app: &Rc<App>) {
    let side = app.active.get();
    let targets = app.targets();
    let Some(first) = targets.first() else { return app.toast(tr("No files are selected")) };
    if app.location(side).is_archive() {
        return app.info(&tr("Not supported"), tr("This does not work inside an archive."));
    }
    if fs::is_phone(&first.path) || network::contains(&first.path) {
        return app.info(&tr("Not supported"), tr("The other computer cannot do this"));
    }
    let win = new_window!(app, AttributesWindow);
    let far = fs::is_remote(&first.path);
    let mut bits = attribute_bits(!cfg!(windows) || far);
    if cfg!(windows) && !far {
        bits.push(("Not indexed for the search of Windows", 0x2000));
    }
    let states: Vec<i32> = bits.iter().map(|b| common(&targets, b.1)).collect();
    win.set_name(match targets.as_slice() {
        [one] => one.name.as_str().into(),
        _ => format!("{}: {}", tr("Items"), targets.len()).into(),
    });
    win.set_place(fs::show(&app.location(side).work_dir()).into());
    win.set_all_times(!far);
    win.set_has_owner(cfg!(unix) && !far);
    win.set_has_folders(targets.iter().any(|e| e.is_dir()));
    crate::calendar::connect(&win);
    let first = first.clone();
    let t = Rc::new(AttributesTool {
        win,
        app: Rc::downgrade(app),
        targets,
        bits,
        touched: RefCell::new(vec![false; states.len()]),
        first: states.clone(),
        states: RefCell::new(states),
        done: Default::default(),
    });
    t.show_states();
    t.show_times(first.modified, None, None, false);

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
    on!(on_toggled, |me, i| me.toggle(i as usize));
    on!(on_inside_toggled, |me| me.toggle_inside());
    on!(on_now, |me| me.now());
    on!(on_take, |me, which| me.take(which as usize));
    on!(on_run, |me| me.run());
    t.ask_times(&first, false);
    t.show(app);
}

impl AttributesTool {
    fn show_states(&self) {
        let states = self.states.borrow();
        let rows = self.bits.iter().zip(states.iter());
        let rows: Vec<_> = rows.map(|(b, s)| SearchAttribute { title: tr(b.0).into(), state: *s }).collect();
        self.win.set_attributes(ModelRc::new(VecModel::from(rows)));
        self.win.set_dashes(self.win.get_form().inside || self.first.contains(&LEAVE));
    }

    fn toggle(&self, i: usize) {
        let alike = self.first[i] != LEAVE && !self.win.get_form().inside;
        let state = next(self.states.borrow()[i], alike);
        self.states.borrow_mut()[i] = state;
        self.touched.borrow_mut()[i] = true;
        self.show_states();
    }

    /// The files in the folders may have other attributes than the folders: only
    /// what is chosen by hand is meant for all of them.
    fn toggle_inside(&self) {
        let inside = self.win.get_form().inside;
        for (i, state) in self.states.borrow_mut().iter_mut().enumerate() {
            if !self.touched.borrow()[i] {
                *state = if inside { LEAVE } else { self.first[i] };
            }
        }
        self.show_states();
    }

    /// Fills in what is known.
    fn show_times(&self, modified: Option<SystemTime>, created: Option<SystemTime>, accessed: Option<SystemTime>, on: bool) {
        let mut f = self.win.get_form();
        if modified.is_some() {
            (f.modified_date, f.modified_time) = parts(modified);
            f.modified_on |= on;
        }
        if created.is_some() && (on || !f.created_on) {
            (f.created_date, f.created_time) = parts(created);
            f.created_on |= on;
        }
        if accessed.is_some() && (on || !f.accessed_on) {
            (f.accessed_date, f.accessed_time) = parts(accessed);
            f.accessed_on |= on;
        }
        self.win.set_form(f);
    }

    /// The list of files does not know when they were made and opened.
    fn ask_times(self: &Rc<Self>, e: &Entry, on: bool) {
        if !self.win.get_all_times() || fs::is_remote(&e.path) {
            return;
        }
        let (me, path) = (Rc::downgrade(self), e.path.clone());
        let ask = move || std::fs::symlink_metadata(path).map(|m| (m.created().ok(), m.accessed().ok()));
        background(ask, move |_, times| {
            if let (Some(me), Ok((created, accessed))) = (me.upgrade(), times) {
                me.show_times(None, created, accessed, on);
            }
        });
    }

    fn now(&self) {
        let now = Some(SystemTime::now());
        let f = self.win.get_form();
        let any = f.modified_on || f.created_on || f.accessed_on;
        let when = |on: bool| now.filter(|_| on);
        self.show_times(when(f.modified_on || !any), when(f.created_on), when(f.accessed_on), true);
    }

    /// Everything as the file under the cursor has it; `which` 1 is the other panel.
    fn take(self: &Rc<Self>, which: usize) {
        let Some(app) = self.app.upgrade() else { return };
        let side = (app.active.get() + which) % 2;
        let file = app.with_tab(side, |t| t.current().filter(|e| !e.is_parent()).cloned());
        let Some(e) = file else { return self.win.set_error(tr("There is no file under the cursor").into()) };
        self.win.set_error(Default::default());
        // A file of Unix has none of the attributes of Windows.
        let unix = |e: &Entry| e.attrs & fs::UNIX_MODE != 0;
        if self.targets.iter().all(|t| unix(t) == unix(&e)) {
            for (state, (_, bit)) in self.states.borrow_mut().iter_mut().zip(&self.bits) {
                *state = if e.attrs & bit != 0 { SET } else { CLEAR };
            }
            self.touched.borrow_mut().fill(true);
            self.show_states();
        }
        self.show_times(e.modified, None, None, true);
        if !app.location(side).is_archive() && !drives::is_network(&e.path) {
            self.ask_times(&e, true);
        }
    }

    fn wanted(&self) -> Result<AttrChange, String> {
        let f: AttributesForm = self.win.get_form();
        let (set, clear) = change(&self.bits, &self.first, &self.states.borrow(), f.inside);
        let all = self.win.get_all_times();
        let name = |text: &str| Some(text.trim().to_string()).filter(|t| !t.is_empty());
        Ok(AttrChange {
            owner: name(&f.owner),
            group: name(&f.group),
            set,
            clear,
            times: Times {
                modified: moment(f.modified_on, &f.modified_date, &f.modified_time)?,
                created: moment(all && f.created_on, &f.created_date, &f.created_time)?,
                accessed: moment(all && f.accessed_on, &f.accessed_date, &f.accessed_time)?,
            },
            recursive: f.inside,
            only: match f.only {
                1 if f.inside => Only::Files,
                2 if f.inside => Only::Folders,
                _ => Only::Everything,
            },
        })
    }

    fn run(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let change = match self.wanted() {
            Ok(change) => change,
            Err(why) => return self.win.set_error(why.into()),
        };
        // The key and the button may come both.
        if self.done.replace(true) {
            return;
        }
        if !change.is_empty() {
            let paths: Vec<PathBuf> = self.targets.iter().map(|e| e.path.clone()).collect();
            app.start_job(Job::Attributes { paths, change }, false);
        }
        self.win.invoke_leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(attrs: u32) -> Entry {
        Entry { attrs, ..Entry::parent(PathBuf::from("a")) }
    }

    #[test]
    fn only_what_is_chosen() {
        let bits = [("a", 0x20), ("r", 0x1), ("h", 0x2)];
        let files = [file(0x21), file(0x20)];
        let first = bits.map(|b| common(&files, b.1));
        assert_eq!(first, [SET, LEAVE, CLEAR]);
        assert_eq!(change(&bits, &first, &first, false), (0, 0));
        assert_eq!(change(&bits, &first, &[CLEAR, SET, LEAVE], false), (0x1, 0x20));
        // Nobody knows what the files in a folder have.
        assert_eq!(change(&bits, &first, &[SET, LEAVE, CLEAR], true), (0x20, 0x2));
    }

    #[test]
    fn a_click_on_a_box() {
        assert_eq!([SET, CLEAR].map(|s| next(s, true)), [CLEAR, SET]);
        assert_eq!([LEAVE, SET, CLEAR].map(|s| next(s, false)), [SET, CLEAR, LEAVE]);
        // Chosen while the contents of folders were meant, too.
        assert_eq!(next(LEAVE, true), SET);
    }

    #[test]
    fn times_as_text() {
        let t = moment(true, " 30.12.2026", "17:44:55 ").unwrap();
        assert_eq!(parts(t), ("30.12.2026".into(), "17:44:55".into()));
        assert_eq!(moment(true, "30.12.2026", ""), moment(true, "2026-12-30", "00:00"));
        assert!(moment(true, "30.13.2026", "17:44").is_err());
        assert!(moment(true, "", "").is_err());
        assert_eq!(moment(false, "nonsense", ""), Ok(None));
    }
}
