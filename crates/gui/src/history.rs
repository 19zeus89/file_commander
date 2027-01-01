//! The window with the history of operations.

use crate::app::{background, App, Child};
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::journal::{self, Did, End, Item, Kind, Record, Undo};
use commander_core::ops::{Job, Op};
use commander_core::{tr, Location};
use commander_ui::{HistoryItem, HistoryRow, HistoryWindow};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

enum Wanted {
    Undo(Undo),
    Clear,
}

struct HistoryTool {
    win: HistoryWindow,
    app: Weak<App>,
    records: RefCell<Vec<Record>>,
    /// Those of the chosen operation.
    items: RefCell<Vec<Item>>,
    /// Grows with every choice; answers to an older one are too late.
    turn: Cell<u64>,
    retry: RefCell<Option<Job>>,
    wanted: RefCell<Option<Wanted>>,
}

window!(HistoryTool, HistoryWindow, (980, 640), |_this| {});

fn row(r: &Record) -> HistoryRow {
    HistoryRow {
        date: r.date().into(),
        action: r.action().into(),
        place: r.brief_place(34).into(),
        result: r.result().into(),
        state: match r.end {
            _ if r.undone => 3,
            End::Done => 0,
            End::Partly => 1,
            End::Cancelled => 2,
        },
    }
}

pub fn open(app: &Rc<App>) {
    let win = new_window!(app, HistoryWindow);
    let t = Rc::new(HistoryTool {
        win,
        app: Rc::downgrade(app),
        records: Default::default(),
        items: Default::default(),
        turn: Default::default(),
        retry: Default::default(),
        wanted: Default::default(),
    });
    /// Calls a method of the tool when the event is over.
    macro_rules! on {
        ($event:ident, |$me:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
            let (me, app) = (Rc::downgrade(&t), Rc::downgrade(app));
            t.win.$event(move |$($arg),*| {
                let me = me.clone();
                let Some(app) = app.upgrade() else { return };
                crate::app::later(&app, move |$app| {
                    if let Some($me) = me.upgrade() {
                        $body
                    }
                });
            });
        }};
    }
    on!(on_chosen, |me, _app, i| me.choose(i as usize));
    on!(on_retry, |me, app| {
        let job = me.retry.take();
        if let Some(job) = job {
            me.start(app, job);
        }
    });
    on!(on_undo, |me, _app| {
        let (Some(record), items, trash) = (me.record(), me.items.borrow().clone(), me.trash()) else { return };
        let (turn, me) = (me.turn.get(), Rc::downgrade(&me));
        // The files may have been changed since the operation was chosen here.
        background(move || journal::undo(&record, &items, trash), move |_, undo| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            match undo {
                Ok(undo) => me.ask(undo.text(), tr("Undo"), Wanted::Undo(undo)),
                Err(why) => {
                    me.win.set_can_undo(false);
                    me.win.set_status(format!("{}: {why}", tr("Undo")).into());
                }
            }
        });
    });
    on!(on_clear, |me, _app| {
        me.ask(tr("Forget all operations? The files themselves stay as they are."), tr("Clear"), Wanted::Clear)
    });
    on!(on_confirmed, |me, app, yes| {
        me.win.set_question(Default::default());
        me.win.invoke_take_keys();
        match me.wanted.take().filter(|_| yes) {
            Some(Wanted::Undo(undo)) => me.start(app, Job::Undo(undo)),
            Some(Wanted::Clear) => {
                journal::clear();
                me.load();
            }
            None => {}
        }
    });
    on!(on_copy, |me, app| {
        let record = me.record();
        if let Some(r) = record {
            app.copy_text(&r.details(&me.items.borrow()));
            me.win.set_status(tr("Copied").into());
        }
    });
    on!(on_open_folder, |me, app| {
        let Some(r) = me.record() else { return };
        let me = Rc::downgrade(&me);
        background(move || r.folder(), move |app, dir| match dir {
            Some(dir) => app.go(app.active.get(), Location::Local(dir), None),
            None => {
                if let Some(me) = me.upgrade() {
                    me.win.set_status(tr("The folder no longer exists").into());
                }
            }
        });
        let _ = app;
    });
    t.load();
    t.show(app);
}

impl HistoryTool {
    fn record(&self) -> Option<Record> {
        self.records.borrow().get(self.win.get_current().max(0) as usize).cloned()
    }

    fn trash(&self) -> bool {
        self.app.upgrade().is_some_and(|a| a.cfg.borrow().settings.delete_to_trash)
    }

    fn load(self: &Rc<Self>) {
        self.win.set_loading(true);
        self.win.set_hint(
            tr(match journal::is_on() {
                true => "Nothing has been copied, moved, renamed or deleted yet.",
                false => "The history is off. It can be switched on in the settings, under “Operations”.",
            })
            .into(),
        );
        let me = Rc::downgrade(self);
        background(journal::list, move |_, list| {
            let Some(me) = me.upgrade() else { return };
            me.win.set_rows(ModelRc::new(VecModel::from(list.iter().map(row).collect::<Vec<_>>())));
            me.win.set_loading(false);
            let any = !list.is_empty();
            *me.records.borrow_mut() = list;
            me.win.set_current(if any { 0 } else { -1 });
            me.choose(0);
        });
    }

    fn choose(self: &Rc<Self>, i: usize) {
        self.turn.set(self.turn.get() + 1);
        let turn = self.turn.get();
        self.retry.take();
        self.win.set_can_retry(false);
        self.win.set_can_undo(false);
        self.win.set_status(Default::default());
        let Some(record) = self.records.borrow().get(i).cloned() else {
            self.items.take();
            self.win.set_items(Default::default());
            return;
        };
        let trash = self.trash();
        let me = Rc::downgrade(self);
        // The files may be on a slow disk.
        let work = move || {
            let items = journal::items(&record);
            (journal::retry(&record, &items), journal::undo(&record, &items, trash), items, record)
        };
        background(work, move |_, (retry, undo, items, record)| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            let notes = record.notes.iter().map(|n| HistoryItem { text: n.replace('\n', " ").into(), failed: false });
            // The reason needs its place.
            let most = |i: &Item| if i.why.is_empty() { 66 } else { 38 };
            let lines = items.iter().map(|i| HistoryItem { text: i.brief(most(i)).into(), failed: i.did == Did::Failed });
            me.win.set_items(ModelRc::new(VecModel::from(notes.chain(lines).collect::<Vec<_>>())));
            me.win.set_can_retry(retry.is_ok());
            me.win.set_can_undo(undo.is_ok());
            // Something has failed and it is not possible to repeat it, or no way back.
            let why = match (&retry, &undo) {
                (Err(why), _) if record.failed > 0 => format!("{}: {why}", tr("Repeat")),
                (_, Err(why)) if matches!(record.kind, Kind::Copy | Kind::Move | Kind::Rename) => format!("{}: {why}", tr("Undo")),
                (_, Err(why)) => why.clone(),
                _ => String::new(),
            };
            me.win.set_status(why.into());
            *me.retry.borrow_mut() = retry.ok();
            *me.items.borrow_mut() = items;
        });
    }

    fn ask(&self, text: String, button: String, wanted: Wanted) {
        *self.wanted.borrow_mut() = Some(wanted);
        self.win.set_answer(button.into());
        self.win.set_question(text.into());
    }

    /// Progress and questions are in the main window.
    fn start(self: &Rc<Self>, app: &Rc<App>, job: Job) {
        self.win.set_can_retry(false);
        self.win.set_can_undo(false);
        let me = Rc::downgrade(self);
        app.run_op(Op::spawn(job), Some(Box::new(move |_, _| {
            if let Some(me) = me.upgrade() {
                me.load();
            }
        })));
    }
}

/// Where the history is kept and for how long.
pub fn keep(days: u32) {
    journal::keep(commander_core::config::Config::dir().join("history"), days);
}
