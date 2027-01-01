//! The window that synchronises two folders: comparison, plan, question, work and
//! comparison again.

use crate::app::{background, App, Child};
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::config::Config;
use commander_core::drives::has_trash;
use commander_core::ops::{Job, Op, Phase};
use commander_core::sync::{self, Action, Base, Direction, Item, Options, Part, Scan, Stat, Thing};
use commander_core::{format, fs, journal, tr, vfs};
use commander_ui::{SyncForm, SyncKind, SyncPart, SyncRow, SyncWindow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The kinds of rows in the order of the buttons that show them.
const KINDS: [(&[Action], &str, i32); 7] = [
    (&[Action::ToRight], "Copied to the right", 1),
    (&[Action::ToLeft], "Copied to the left", 1),
    (&[Action::DeleteLeft, Action::DeleteRight], "Deleted", 2),
    (&[Action::Conflict], "Conflicts: only you can decide", 3),
    (&[Action::Unchecked], "Not checked: excluded or not readable", 3),
    (&[Action::Skip], "Skipped", 0),
    (&[Action::Equal], "Equal", 0),
];
const SYMBOLS: [&str; 7] = ["→", "←", "×", "≠", "?", "·", "="];

fn kind(a: Action) -> usize {
    KINDS.iter().position(|k| k.0.contains(&a)).unwrap()
}

/// Files of a part that are listed in the question.
const LISTED: usize = 2000;

struct SyncTool {
    win: SyncWindow,
    app: Weak<App>,
    scan: RefCell<Scan>,
    /// Shown rows as indices into the items.
    shown: RefCell<Vec<usize>>,
    rows: Rc<VecModel<SyncRow>>,
    marks: RefCell<HashSet<usize>>,
    /// Where a range of marks begins.
    anchor: Cell<i32>,
    on: RefCell<[bool; 7]>,
    dirs: RefCell<(PathBuf, PathBuf)>,
    cancel: RefCell<Arc<AtomicBool>>,
    seen: RefCell<Arc<AtomicU64>>,
    turn: Cell<u64>,
    timer: Timer,
    op: RefCell<Option<Op>>,
    /// The question: its parts and which of them are open.
    parts: RefCell<Vec<(Part, Vec<usize>, u64)>>,
    open: RefCell<HashSet<usize>>,
    /// What a line of the question belongs to.
    lines: RefCell<Vec<Option<usize>>>,
    only: Cell<bool>,
    /// What the last run has ended with.
    outcome: RefCell<String>,
}

window!(SyncTool, SyncWindow, (1080, 720), |this| {
    this.cancel.borrow().store(true, Ordering::Relaxed);
    this.timer.stop();
});

pub fn open(app: &Rc<App>) {
    let win = new_window!(app, SyncWindow);
    let old = app.cfg.borrow().sync.clone();
    win.set_form(SyncForm {
        left: fs::show(&app.location(0).work_dir()).into(),
        right: fs::show(&app.location(1).work_dir()).into(),
        direction: old.direction as i32,
        // Never without being asked for.
        delete: false,
        subdirs: old.subdirs,
        by_content: old.by_content,
        ignore_date: old.ignore_date,
        newer: old.newer,
        only: old.only.into(),
        except: old.except.into(),
    });
    let rows = Rc::new(VecModel::default());
    win.set_rows(ModelRc::from(rows.clone()));
    let t = Rc::new(SyncTool {
        win,
        app: Rc::downgrade(app),
        scan: Default::default(),
        shown: Default::default(),
        rows,
        marks: Default::default(),
        anchor: Cell::new(0),
        on: RefCell::new([true, true, true, true, true, true, false]),
        dirs: Default::default(),
        cancel: Default::default(),
        seen: Default::default(),
        turn: Cell::new(0),
        timer: Timer::default(),
        op: Default::default(),
        parts: Default::default(),
        open: Default::default(),
        lines: Default::default(),
        only: Cell::new(false),
        outcome: Default::default(),
    });
    /// Calls a method of the tool when the event is over.
    macro_rules! on {
        ($event:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
            let (me, app) = (Rc::downgrade(&t), Rc::downgrade(app));
            t.win.$event(move |$($arg),*| {
                let me = me.clone();
                let Some(app) = app.upgrade() else { return };
                crate::app::later(&app, move |_| {
                    if let Some($me) = me.upgrade() {
                        $body
                    }
                });
            });
        }};
    }
    on!(on_compare, |me| {
        me.outcome.take();
        me.compare()
    });
    on!(on_stop, |me| me.stop());
    on!(on_edited, |me| me.outdated());
    on!(on_swap_sides, |me| {
        let f = me.win.get_form();
        let direction = [0, 2, 1][f.direction.clamp(0, 2) as usize];
        me.win.set_form(SyncForm { left: f.right.clone(), right: f.left.clone(), direction, ..f });
        me.outdated();
    });
    on!(on_toggle_kind, |me, i| {
        me.on.borrow_mut()[i as usize] ^= true;
        me.fill();
    });
    on!(on_filter, |me| me.fill());
    on!(on_cycle, |me, i| me.change(&[i as usize], |item| item.cycle()));
    on!(on_clicked, |me, i, ctrl, shift| me.click(i, ctrl, shift));
    on!(on_toggle_mark, |me, i| {
        me.anchor.set(i);
        me.mark(&[i as usize], None);
        me.tell();
    });
    on!(on_mark_all, |me| {
        let all: Vec<usize> = (0..me.rows.row_count()).collect();
        me.mark(&all, Some(true));
    });
    on!(on_decide, |me, what| me.decide(what));
    on!(on_contents, |me| me.contents());
    on!(on_ask, |me, only| me.ask(only));
    on!(on_open_part, |me, i| {
        let part = me.lines.borrow().get(i as usize).copied().flatten();
        if let Some(part) = part {
            let mut open = me.open.borrow_mut();
            if !open.remove(&part) {
                open.insert(part);
            }
            drop(open);
            me.show_parts();
        }
    });
    on!(on_begin, |me| me.start());
    t.fill();
    let first = t.clone();
    t.show(app);
    first.compare();
}

fn describe(s: &Option<Stat>) -> SharedString {
    match s {
        Some(s) => match &s.thing {
            Thing::File => format!("{}   {}", format::human(s.size), format::date(Some(s.modified))).into(),
            Thing::Link(to) => format!("→ {}", fs::show(to)).into(),
            Thing::Folder => tr("Folder").into(),
        },
        None => SharedString::new(),
    }
}

fn row(i: &Item, marked: bool) -> SyncRow {
    SyncRow {
        name: fs::show_name(i.rel.as_os_str()).into(),
        folder: [&i.left, &i.right].into_iter().flatten().any(|s| s.thing == Thing::Folder),
        left: describe(&i.left),
        right: describe(&i.right),
        symbol: i.action.symbol().into(),
        tone: KINDS[kind(i.action)].2,
        marked,
        chosen: i.action != i.usual,
    }
}

impl SyncTool {
    fn options(&self) -> Options {
        let f = self.win.get_form();
        Options {
            direction: [Direction::Both, Direction::ToRight, Direction::ToLeft][f.direction.clamp(0, 2) as usize],
            delete: f.delete,
            subdirs: f.subdirs,
            by_content: f.by_content,
            ignore_date: f.ignore_date,
            newer: f.newer,
            only: f.only.to_string(),
            except: f.except.to_string(),
        }
    }

    /// The rows belong to other settings.
    fn outdated(&self) {
        if self.win.get_ready() {
            self.win.set_ready(false);
            self.win.set_status(tr("The settings have changed, compare the folders again").into());
        }
    }

    fn stop(&self) {
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.turn.set(self.turn.get() + 1);
        self.timer.stop();
        self.win.set_running(false);
        self.win.set_status(tr("The comparison was stopped").into());
    }

    fn compare(self: &Rc<Self>) {
        let f = self.win.get_form();
        let (left, right) = (vfs::resolve_input(Path::new(""), &f.left), vfs::resolve_input(Path::new(""), &f.right));
        self.win.set_ready(false);
        let opt = self.options();
        if let Some(app) = self.app.upgrade() {
            app.cfg.borrow_mut().sync = Options { delete: false, ..opt.clone() };
        }
        *self.dirs.borrow_mut() = (left.clone(), right.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(cancel.clone()).store(true, Ordering::Relaxed);
        let seen = Arc::new(AtomicU64::new(0));
        *self.seen.borrow_mut() = seen.clone();
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        self.win.set_running(true);
        self.win.set_status(tr("Comparing…").into());
        let me = Rc::downgrade(self);
        self.timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(me) = me.upgrade() {
                let n = me.seen.borrow().load(Ordering::Relaxed);
                me.win.set_status(format!("{} {n}", tr("Comparing…")).into());
            }
        });
        let me = Rc::downgrade(self);
        let work = move || -> Result<Scan, String> {
            if let Some(why) = sync::refuse(&left, &right) {
                return Err(why);
            }
            let store = journal::is_on().then(|| Config::dir().join("sync"));
            let mut base = store.as_ref().map(|d| Base::load(d, &left, &right));
            let scan = sync::scan(&left, &right, &opt, base.as_ref(), &cancel, &seen).map_err(|e| commander_core::ops::describe(&e))?;
            // What is equal now tells the next time which side has changed.
            if let (Some(store), Some(base)) = (&store, &mut base) {
                base.learn(&left, &right, &scan);
                let _ = base.save(store, &left, &right);
            }
            Ok(scan)
        };
        background(work, move |_, res| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            me.timer.stop();
            me.win.set_running(false);
            me.marks.borrow_mut().clear();
            me.anchor.set(0);
            me.win.set_current(-1);
            match res {
                Ok(scan) => {
                    *me.scan.borrow_mut() = scan;
                    me.win.set_ready(true);
                    me.fill();
                }
                Err(e) => {
                    me.scan.take();
                    me.fill();
                    me.win.set_status(e.into());
                }
            }
        });
    }

    /// Shows the rows that the buttons let through.
    fn fill(&self) {
        let scan = self.scan.borrow();
        let on = *self.on.borrow();
        let place = self.win.get_place();
        let marks = self.marks.borrow();
        let fits = |i: usize| {
            let item = &scan.items[i];
            let both = item.left.is_some() == item.right.is_some();
            on[kind(item.action)]
                && match place {
                    1 => !both,
                    2 => both,
                    3 => marks.contains(&i),
                    _ => true,
                }
        };
        let now = self.current();
        let shown: Vec<usize> = (0..scan.items.len()).filter(|&i| fits(i)).collect();
        self.rows.set_vec(shown.iter().map(|&i| row(&scan.items[i], marks.contains(&i))).collect::<Vec<_>>());
        // The cursor stays on its file.
        let at = now.and_then(|n| shown.binary_search(&n).ok()).map_or(-1, |i| i as i32);
        drop((marks, scan));
        *self.shown.borrow_mut() = shown;
        self.win.set_current(at);
        self.count();
        self.tell();
    }

    fn count(&self) {
        let mut n = [0; 7];
        for i in &self.scan.borrow().items {
            n[kind(i.action)] += 1;
        }
        let on = self.on.borrow();
        let kinds = (0..7).map(|i| SyncKind { symbol: SYMBOLS[i].into(), tip: tr(KINDS[i].1).into(), count: n[i], on: on[i], tone: KINDS[i].2 });
        self.win.set_kinds(ModelRc::new(VecModel::from(kinds.collect::<Vec<_>>())));
        self.win.set_marked(self.marks.borrow().len() as i32);
        if !self.win.get_ready() {
            return;
        }
        let scan = self.scan.borrow();
        let hidden = scan.items.len() - self.shown.borrow().len();
        let mut text = self.outcome.borrow().clone();
        let mut add = |s: String| {
            if !text.is_empty() {
                text += "  ·  ";
            }
            text += &s;
        };
        if n[6] as usize == scan.items.len() {
            add(tr(if self.win.get_form().by_content { "The folders are equal" } else { "The folders are equal by size and date" }));
        }
        if hidden > 0 {
            add(format!("{}: {hidden}", tr("Hidden rows")));
        }
        if scan.left_out > 0 {
            add(format!("{}: {}", tr("Left out by the masks"), scan.left_out));
        }
        if !self.win.get_form().by_content {
            add(tr("The contents were not compared"));
        }
        self.win.set_status(text.into());
    }

    /// The item under the cursor.
    fn current(&self) -> Option<usize> {
        self.shown.borrow().get(usize::try_from(self.win.get_current()).ok()?).copied()
    }

    /// What is known about the row under the cursor.
    fn tell(&self) {
        let scan = self.scan.borrow();
        let text = self.current().and_then(|i| scan.items.get(i)).map(|i| i.note.text()).unwrap_or_default();
        self.win.set_about(text.into());
    }

    fn click(&self, i: i32, ctrl: bool, shift: bool) {
        self.win.set_current(i);
        if ctrl {
            self.mark(&[i as usize], None);
        } else {
            let from = if shift { self.anchor.get() } else { i };
            let range: Vec<usize> = (from.min(i).max(0) as usize..=from.max(i).max(0) as usize).collect();
            self.unmark_all(&range);
            self.mark(&range, Some(true));
        }
        if !shift {
            self.anchor.set(i);
        }
        self.tell();
    }

    fn unmark_all(&self, except: &[usize]) {
        let old = std::mem::take(&mut *self.marks.borrow_mut());
        let shown = self.shown.borrow();
        for i in old {
            if let Ok(at) = shown.binary_search(&i) {
                if !except.contains(&at) {
                    if let Some(r) = self.rows.row_data(at) {
                        self.rows.set_row_data(at, SyncRow { marked: false, ..r });
                    }
                }
            }
        }
    }

    /// Marks rows; `None` turns the marks round.
    fn mark(&self, rows: &[usize], on: Option<bool>) {
        let shown = self.shown.borrow();
        let mut marks = self.marks.borrow_mut();
        for &at in rows {
            let (Some(&i), Some(r)) = (shown.get(at), self.rows.row_data(at)) else { continue };
            let on = on.unwrap_or(!marks.contains(&i));
            if on {
                marks.insert(i);
            } else {
                marks.remove(&i);
            }
            if r.marked != on {
                self.rows.set_row_data(at, SyncRow { marked: on, ..r });
            }
        }
        self.win.set_marked(marks.len() as i32);
    }

    /// Changes shown rows.
    fn change(&self, rows: &[usize], f: impl Fn(&mut Item)) {
        if self.win.get_running() || self.win.get_working() {
            return;
        }
        for &at in rows {
            let Some(&i) = self.shown.borrow().get(at) else { continue };
            let mut scan = self.scan.borrow_mut();
            f(&mut scan.items[i]);
            self.rows.set_row_data(at, row(&scan.items[i], self.marks.borrow().contains(&i)));
        }
        self.count();
    }

    fn decide(&self, what: i32) {
        let shown = self.shown.borrow().clone();
        // Marked rows that are not shown are left alone.
        let mut rows: Vec<usize> = (0..shown.len()).filter(|&at| self.marks.borrow().contains(&shown[at])).collect();
        if rows.is_empty() {
            rows.extend(usize::try_from(self.win.get_current()));
        }
        let left_out = Cell::new(0);
        self.change(&rows, |i| {
            let done = match what {
                0 => i.set(Action::ToRight),
                1 => i.set(Action::ToLeft),
                2 => i.set(Action::DeleteLeft) || i.set(Action::DeleteRight),
                3 => i.set(Action::Skip),
                4 => i.take_newer(),
                _ => {
                    i.action = i.usual;
                    true
                }
            };
            if !done {
                left_out.set(left_out.get() + 1);
            }
        });
        if left_out.get() > 0 {
            self.win.set_about(format!("{}: {}", tr("Not possible for some rows"), left_out.get()).into());
        }
    }

    fn contents(&self) {
        let (Some(i), Some(app)) = (self.current(), self.app.upgrade()) else { return };
        let scan = self.scan.borrow();
        let Some(item) = scan.items.get(i) else { return };
        let is_file = |s: &Option<Stat>| s.as_ref().is_some_and(|s| s.thing == Thing::File);
        if !is_file(&item.left) || !is_file(&item.right) {
            return self.win.set_about(tr("There are no two files to compare").into());
        }
        let (left, right) = self.dirs.borrow().clone();
        crate::diff::compare_pair(&app, left.join(&item.rel), right.join(&item.rel));
    }

    fn ask(self: &Rc<Self>, only: bool) {
        self.only.set(only);
        self.open.borrow_mut().clear();
        let scan = self.scan.borrow();
        let marks = self.marks.borrow();
        let parts = sync::parts(&scan.items, only.then_some(&*marks));
        let has = |p: Part| parts.iter().find(|x| x.0 == p).map_or(0, |x| x.1.len());
        let (left, right) = &*self.dirs.borrow();
        let copies: u64 = parts.iter().filter(|p| matches!(p.0, Part::ToRight | Part::ToLeft)).map(|p| p.2).sum();
        let mut text = format!("{}: {}\n{}: {}", tr("Left"), fs::show(left), tr("Right"), fs::show(right));
        if copies > 0 {
            text += &format!("\n{}: {}", tr("Size of the copies"), format::human(copies));
        }
        let mut warning = Vec::new();
        let gone = has(Part::DeletedLeft) + has(Part::DeletedRight);
        if gone > 0 {
            let for_good = has(Part::DeletedLeft) > 0 && !has_trash(left) || has(Part::DeletedRight) > 0 && !has_trash(right);
            let how = if self.trash() && !for_good { "Files will go to the recycle bin" } else { "Files will be deleted for good" };
            warning.push(format!("{}: {gone}. {}.", tr("Will be deleted"), tr(how)));
        }
        if scan.empty[0] && has(Part::DeletedRight) > 0 || scan.empty[1] && has(Part::DeletedLeft) > 0 {
            warning.push(tr("One of the folders is completely empty. Is it the right one?"));
        }
        if has(Part::ReplacedNewer) > 0 {
            warning.push(format!("{}: {}", tr("Newer files will be replaced by older ones"), has(Part::ReplacedNewer)));
        }
        let work = has(Part::ToRight) + has(Part::ToLeft) + gone;
        if work == 0 {
            text += &format!("\n\n{}", tr("There is nothing to do"));
        }
        self.win.set_question(text.into());
        self.win.set_warning(warning.join("\n").into());
        self.win.set_can_start(work > 0);
        *self.parts.borrow_mut() = parts;
        // What is changed while the question is open must not get lost.
        let stakes = sync::stakes(left, right, &scan.items, only.then_some(&*marks));
        if !stakes.is_empty() {
            let (me, turn) = (Rc::downgrade(self), self.turn.get());
            background(move || sync::guard(stakes), move |_, stakes| {
                if let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) {
                    me.scan.borrow_mut().watch(stakes);
                }
            });
        }
        drop((scan, marks));
        self.show_parts();
        self.win.set_asking(true);
        self.win.invoke_take_keys();
    }

    fn trash(&self) -> bool {
        self.app.upgrade().is_some_and(|a| a.cfg.borrow().settings.delete_to_trash)
    }

    fn show_parts(&self) {
        let (parts, open, scan) = (self.parts.borrow(), self.open.borrow(), self.scan.borrow());
        let (mut rows, mut lines) = (Vec::new(), Vec::new());
        for (n, (part, items, bytes)) in parts.iter().enumerate() {
            let mut text = format!("{}: {}", part.title(), items.len());
            if *bytes > 0 {
                text += &format!("  ({})", format::human(*bytes));
            }
            let open = open.contains(&n);
            rows.push(SyncPart { text: text.into(), head: true, open, danger: part.is_dangerous() });
            lines.push(Some(n));
            if !open {
                continue;
            }
            for &i in items.iter().take(LISTED) {
                let item = &scan.items[i];
                let mut text = fs::show_name(item.rel.as_os_str());
                let note = item.note.text();
                if !note.is_empty() {
                    text += &format!("  —  {note}");
                }
                rows.push(SyncPart { text: text.into(), head: false, open: false, danger: false });
                lines.push(None);
            }
            if items.len() > LISTED {
                rows.push(SyncPart { text: format!("… {}: {}", tr("more"), items.len() - LISTED).into(), ..Default::default() });
                lines.push(None);
            }
        }
        *self.lines.borrow_mut() = lines;
        // Without a jump to the top.
        let old = self.win.get_parts();
        match old.as_any().downcast_ref::<VecModel<SyncPart>>() {
            Some(m) => m.set_vec(rows),
            None => self.win.set_parts(ModelRc::new(VecModel::from(rows))),
        }
    }

    fn start(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        self.win.set_asking(false);
        self.win.invoke_take_keys();
        let (left, right) = self.dirs.borrow().clone();
        let marks = self.marks.borrow().clone();
        let steps = sync::steps(&left, &right, &self.scan.borrow().items, self.only.get().then_some(&marks));
        let op = Op::spawn(Job::Sync { steps, trash: self.trash() });
        *self.op.borrow_mut() = Some(op.clone());
        app.run_op(op, None);
        self.win.set_working(true);
        self.win.set_ready(false);
        let me = Rc::downgrade(self);
        self.timer.start(TimerMode::Repeated, Duration::from_millis(150), move || {
            if let Some(me) = me.upgrade() {
                me.watch();
            }
        });
    }

    /// Looks how the work goes, and compares again at the end.
    fn watch(self: &Rc<Self>) {
        let Some(p) = self.op.borrow().as_ref().map(Op::snapshot) else { return };
        if p.phase == Phase::Waiting {
            return self.win.set_status(tr("There is a question in the main window").into());
        }
        if p.phase != Phase::Finished {
            return self.win.set_status(format!("{} {} / {}", tr("Synchronizing"), p.files_done, p.files_total).into());
        }
        self.timer.stop();
        self.op.take();
        self.win.set_working(false);
        let mut text = tr(if p.cancelled { "Stopped" } else { "Done" });
        if !p.errors.is_empty() {
            text += &format!(", {}: {}", tr("failed"), p.errors.len());
        }
        *self.outcome.borrow_mut() = format!("{text}. {}", tr("Compared again, this is what is left"));
        self.compare();
    }
}
