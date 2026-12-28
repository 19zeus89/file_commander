//! Separate windows: search, multi-rename, synchronisation, comparison and
//! settings.

use crate::app::{background, later, theme_index, App, Child};
use crate::dialogs::Dialog;
use crate::rows::NAME_LENGTHS;
use crate::viewer::forget;
use commander_core::compare::{self, Action, Stat, SyncItem, SyncOptions};
use commander_core::config::{SizeFormat, Theme};
use commander_core::ops::Job;
use commander_core::rename::{self, Case, Preview, Rules, Source};
use commander_core::search::{Params, Search};
use commander_core::view::TextDoc;
use commander_core::{format, fs, i18n, programs, tr, vfs, Entry, Location};
use commander_ui::{
    DiffLine, DiffWindow, KeyInfo, ProgramInfo, RenameForm, RenameRow, RenameWindow, SearchForm, SearchWindow,
    SettingsForm, SettingsWindow, SyncForm, SyncRow, SyncWindow,
};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// The parts that all windows have in common: registration, theme, closing.
macro_rules! window {
    ($name:ident, $win:ty, |$this:ident| $on_close:block) => {
        impl Child for $name {
            fn close(&self) {
                let $this = self;
                $on_close
                let _ = self.win.hide();
            }
            fn window(&self) -> &slint::Window {
                self.win.window()
            }
            fn restyle(&self, app: &App) {
                crate::dress!(app, self.win);
            }
        }

        impl $name {
            fn show(self: Rc<Self>, app: &Rc<App>) {
                let (me, weak) = (Rc::downgrade(&self), Rc::downgrade(app));
                let leave = Rc::new(move || {
                    if let (Some(me), Some(app)) = (me.upgrade(), weak.upgrade()) {
                        forget(&app, &me);
                    }
                });
                let l = leave.clone();
                self.win.on_leave(move || l());
                self.win.window().on_close_requested(move || {
                    leave();
                    slint::CloseRequestResponse::HideWindow
                });
                crate::dress!(app, self.win);
                if let Err(e) = self.win.show() {
                    return app.error(e.to_string());
                }
                // The title bar can be coloured only when the window exists.
                crate::dress!(app, self.win);
                app.windows.borrow_mut().push(self);
            }
        }
    };
}

macro_rules! new_window {
    ($app:expr, $win:ident) => {
        match $win::new() {
            Ok(w) => w,
            Err(e) => return $app.error(e.to_string()),
        }
    };
}

// ---------------------------------------------------------------- Search

struct SearchTool {
    win: SearchWindow,
    search: RefCell<Option<Search>>,
    found: RefCell<Vec<PathBuf>>,
    rows: Rc<VecModel<SharedString>>,
    root: RefCell<PathBuf>,
    timer: Timer,
}

window!(SearchTool, SearchWindow, |this| {
    this.timer.stop();
    this.search.take();
});

pub fn open_search(app: &Rc<App>) {
    let win = new_window!(app, SearchWindow);
    win.set_form(SearchForm {
        folder: fs::show(&app.work_dir()).into(),
        masks: "*".into(),
        subdirs: true,
        hidden: true,
        ..Default::default()
    });
    let rows = Rc::new(VecModel::default());
    win.set_results(ModelRc::from(rows.clone()));
    let t = Rc::new(SearchTool {
        win,
        search: Default::default(),
        found: Default::default(),
        rows,
        root: Default::default(),
        timer: Timer::default(),
    });

    let me = Rc::downgrade(&t);
    t.win.on_start(move || me.upgrade().unwrap().start());
    let me = Rc::downgrade(&t);
    t.win.on_stop(move || {
        if let Some(s) = me.upgrade().unwrap().search.borrow().as_ref() {
            s.stop();
        }
    });
    let file = |t: &Rc<SearchTool>| {
        let me = Rc::downgrade(t);
        move |i: i32| -> Option<PathBuf> {
            me.upgrade()?.found.borrow().get(usize::try_from(i).ok()?).cloned()
        }
    };
    let (get, a, me) = (file(&t), Rc::downgrade(app), Rc::downgrade(&t));
    t.win.on_go(move |i| {
        let (Some(p), Some(app), Some(me)) = (get(i), a.upgrade(), me.upgrade()) else { return };
        let name = p.file_name().map(fs::show_name);
        let dir = p.parent().unwrap_or(&p).to_path_buf();
        app.go(app.active.get(), Location::Local(dir), name);
        forget(&app, &me);
    });
    let (get, a) = (file(&t), Rc::downgrade(app));
    t.win.on_view(move |i| {
        if let (Some(p), Some(_)) = (get(i), a.upgrade()) {
            background(move || Entry::from_path(&p).ok(), |app, e| {
                if let Some(e) = e.filter(|e| !e.is_dir()) {
                    app.with_file(&e, |app, path| crate::viewer::view(app, &path));
                }
            });
        }
    });
    let (get, a) = (file(&t), Rc::downgrade(app));
    t.win.on_edit(move |i| {
        if let (Some(p), Some(app)) = (get(i).filter(|p| fs::is_remote(p) || p.is_file()), a.upgrade()) {
            crate::viewer::edit(&app, &p);
        }
    });
    let (a, me) = (Rc::downgrade(app), Rc::downgrade(&t));
    t.win.on_to_panel(move || {
        let (Some(app), Some(me)) = (a.upgrade(), me.upgrade()) else { return };
        let location = Location::Results {
            title: format!("{}: {}", tr("Search results"), me.win.get_form().masks),
            items: Arc::new(me.found.borrow().clone()),
            origin: me.root.borrow().clone(),
        };
        app.go(app.active.get(), location, None);
        forget(&app, &me);
    });
    t.show(app);
}

impl SearchTool {
    fn start(self: &Rc<Self>) {
        if self.win.get_running() {
            return;
        }
        let form = self.win.get_form();
        let kb = |s: &SharedString| s.trim().parse::<f64>().ok().map(|n| (n * 1024.0) as u64);
        let roots: Vec<PathBuf> = form
            .folder
            .split(';')
            .filter(|s| !s.trim().is_empty())
            .map(|s| vfs::resolve_input(Path::new(""), s))
            .collect();
        if let Some(bad) = roots.iter().find(|r| !fs::is_remote(r) && !r.is_dir()) {
            let text = format!("{}: {}", tr("The path does not exist"), fs::show(bad));
            return self.win.set_status(text.into());
        }
        *self.root.borrow_mut() = roots.first().cloned().unwrap_or_default();
        let days = form.days.trim().parse::<f64>().ok().filter(|d| *d >= 0.0);
        let params = Params {
            roots,
            masks: form.masks.to_string(),
            text: form.text.to_string(),
            text_case: form.match_case,
            text_regex: form.regex,
            subdirs: form.subdirs,
            hidden: form.hidden,
            min_size: kb(&form.min_size),
            max_size: kb(&form.max_size),
            newer: days.and_then(|d| {
                SystemTime::now().checked_sub(Duration::from_secs_f64((d * 86400.0).min(1e10)))
            }),
            older: None,
        };
        let search = match Search::start(params) {
            Ok(s) => s,
            Err(e) => return self.win.set_status(e.into()),
        };
        *self.search.borrow_mut() = Some(search);
        self.found.borrow_mut().clear();
        self.rows.set_vec(Vec::new());
        self.win.set_found(0);
        self.win.set_current(0);
        self.win.set_running(true);
        let me = Rc::downgrade(self);
        self.timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(me) = me.upgrade() {
                me.poll();
            }
        });
    }

    fn poll(&self) {
        let known = self.found.borrow().len();
        let Some(s) = self.search.borrow().as_ref().map(|s| s.poll(known)) else { return };
        for p in &s.found {
            self.rows.push(fs::show(p).into());
        }
        self.found.borrow_mut().extend(s.found);
        let count = self.found.borrow().len();
        self.win.set_found(count as i32);
        let total = format!("{}: {count}", tr("Found"));
        if s.finished {
            self.timer.stop();
            self.win.set_running(false);
            self.win.set_status(format!("{total}, {}: {}", tr("checked"), s.scanned).into());
        } else {
            self.win.set_status(format!("{total}   {}", s.current).into());
        }
    }
}

// ---------------------------------------------------------------- Multi-rename

struct RenameTool {
    win: RenameWindow,
    files: RefCell<Vec<Source>>,
    previews: RefCell<Vec<Preview>>,
    /// Names before the last renaming, in the order of `files`.
    before: RefCell<Vec<PathBuf>>,
}

window!(RenameTool, RenameWindow, |_this| {});

fn default_rules() -> RenameForm {
    let r = Rules::default();
    RenameForm {
        name: r.name.into(),
        ext: r.ext.into(),
        start: r.start.to_string().into(),
        step: r.step.to_string().into(),
        width: r.width as i32,
        ..Default::default()
    }
}

pub fn open_rename(app: &Rc<App>) {
    let side = app.active.get();
    if app.location(side).is_archive() {
        return app.info(&tr("Not supported"), tr("This does not work inside an archive."));
    }
    let files: Vec<Source> = app
        .targets()
        .into_iter()
        .map(|e| Source { is_dir: e.is_dir(), modified: e.modified, path: e.path })
        .collect();
    if files.is_empty() {
        return;
    }
    let win = new_window!(app, RenameWindow);
    win.set_form(default_rules());
    let t = Rc::new(RenameTool {
        win,
        files: RefCell::new(files),
        previews: Default::default(),
        before: Default::default(),
    });
    t.preview();
    let me = Rc::downgrade(&t);
    t.win.on_changed(move || me.upgrade().unwrap().preview());
    let me = Rc::downgrade(&t);
    t.win.on_reset(move || {
        let me = me.upgrade().unwrap();
        me.win.set_form(default_rules());
        me.preview();
    });
    let me = Rc::downgrade(&t);
    t.win.on_run(move || {
        let me = me.upgrade().unwrap();
        if !me.win.get_valid() {
            return;
        }
        let old: Vec<PathBuf> = me.files.borrow().iter().map(|f| f.path.clone()).collect();
        me.apply(me.previews.borrow().clone(), old);
    });
    let me = Rc::downgrade(&t);
    t.win.on_undo(move || {
        let me = me.upgrade().unwrap();
        let before = me.before.take();
        let back: Vec<Preview> = me
            .files
            .borrow()
            .iter()
            .zip(&before)
            .map(|(f, old)| Preview {
                old: f.name(),
                new: fs::show_name(old.file_name().unwrap_or_default()),
                error: None,
            })
            .collect();
        me.apply(back, Vec::new());
    });
    t.show(app);
}

impl RenameTool {
    /// `old` are the names for undoing.
    fn apply(self: &Rc<Self>, new: Vec<Preview>, old: Vec<PathBuf>) {
        // Nothing can be started twice.
        self.win.set_valid(false);
        let (me, files) = (self.clone(), self.files.borrow().clone());
        background(move || rename::apply(&files, &new), move |app, res| {
            me.renamed(app, res.map(|new| (old, new)));
        });
    }

    fn rules(&self) -> Result<Rules, String> {
        let f = self.win.get_form();
        let number = |s: &SharedString| {
            s.trim().parse::<i64>().map_err(|_| tr("The counter must be a whole number"))
        };
        let case = |i: i32| Case::ALL.get(i as usize).copied().unwrap_or(Case::Keep);
        Ok(Rules {
            name: f.name.to_string(),
            ext: f.ext.to_string(),
            find: f.find.to_string(),
            replace: f.replace.to_string(),
            regex: f.regex,
            case_sensitive: f.match_case,
            name_case: case(f.name_case),
            ext_case: case(f.ext_case),
            start: number(&f.start)?,
            step: number(&f.step)?,
            width: f.width.max(1) as usize,
        })
    }

    fn preview(&self) {
        let list = self.rules().and_then(|r| rename::preview(&self.files.borrow(), &r));
        let list = match list {
            Ok(l) => l,
            Err(e) => {
                // The names stay visible; nothing can be renamed now.
                self.win.set_status(e.into());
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

    fn renamed(&self, app: &Rc<App>, res: std::io::Result<(Vec<PathBuf>, Vec<PathBuf>)>) {
        match res {
            Ok((old, new)) => {
                for (f, p) in self.files.borrow_mut().iter_mut().zip(new) {
                    f.path = p;
                }
                self.win.set_undoable(!old.is_empty());
                *self.before.borrow_mut() = old;
                self.win.set_form(default_rules());
                self.preview();
                self.win.set_status(tr("Done").into());
            }
            Err(e) => {
                self.preview();
                self.win.set_status(commander_core::ops::describe(&e).into());
            }
        }
        app.refresh(0);
        app.refresh(1);
    }
}

// ---------------------------------------------------------------- Synchronisation

struct SyncTool {
    win: SyncWindow,
    items: RefCell<Vec<SyncItem>>,
    /// Shown rows as indices into `items`.
    shown: RefCell<Vec<usize>>,
    rows: Rc<VecModel<SyncRow>>,
    dirs: RefCell<(PathBuf, PathBuf)>,
    cancel: RefCell<Arc<AtomicBool>>,
    run: Cell<u64>,
}

window!(SyncTool, SyncWindow, |this| {
    this.cancel.borrow().store(true, Ordering::Relaxed);
});

pub fn open_sync(app: &Rc<App>) {
    let win = new_window!(app, SyncWindow);
    win.set_form(SyncForm {
        left: fs::show(&app.location(0).work_dir()).into(),
        right: fs::show(&app.location(1).work_dir()).into(),
        subdirs: true,
        ..Default::default()
    });
    let rows = Rc::new(VecModel::default());
    win.set_rows(ModelRc::from(rows.clone()));
    let t = Rc::new(SyncTool {
        win,
        items: Default::default(),
        shown: Default::default(),
        rows,
        dirs: Default::default(),
        cancel: Default::default(),
        run: Cell::new(0),
    });
    let me = Rc::downgrade(&t);
    t.win.on_compare(move || me.upgrade().unwrap().compare());
    let me = Rc::downgrade(&t);
    t.win.on_filter(move || me.upgrade().unwrap().fill());
    let me = Rc::downgrade(&t);
    t.win.on_cycle(move |i| {
        let me = me.upgrade().unwrap();
        let Some(&at) = me.shown.borrow().get(i as usize) else { return };
        me.items.borrow_mut()[at].cycle();
        slint::Model::set_row_data(&*me.rows, i as usize, sync_row(&me.items.borrow()[at]));
        me.summary();
    });
    let (me, a) = (Rc::downgrade(&t), Rc::downgrade(app));
    t.win.on_run(move || {
        let (me, app) = (me.upgrade().unwrap(), a.upgrade().unwrap());
        let (left, right) = me.dirs.borrow().clone();
        let steps = compare::steps(&left, &right, &me.items.borrow());
        if steps.is_empty() {
            return me.win.set_status(tr("There is nothing to do").into());
        }
        let deletions =
            steps.iter().filter(|s| matches!(s, commander_core::ops::SyncStep::Delete(_))).count();
        forget(&app, &me);
        let mut text = format!("{}: {}", tr("Files to copy"), steps.len() - deletions);
        if deletions > 0 {
            text += &format!("\n{}: {deletions}", tr("Files to delete"));
        }
        Dialog::new(tr("Synchronize directories"))
            .message(text)
            .danger(deletions > 0)
            .buttons(&["Synchronize", "Cancel"])
            .accept(&app, move |app, _| app.start_job(Job::Sync(steps), false));
    });
    let first = t.clone();
    t.show(app);
    first.compare();
}

fn describe(s: &Option<Stat>) -> SharedString {
    match s {
        Some(s) => {
            format!("{}   {}", format::human(s.size), format::date(Some(s.modified))).into()
        }
        None => SharedString::new(),
    }
}

fn sync_row(i: &SyncItem) -> SyncRow {
    SyncRow {
        name: fs::show_name(i.rel.as_os_str()).into(),
        left: describe(&i.left),
        right: describe(&i.right),
        symbol: i.action.symbol().into(),
        tone: match i.action {
            Action::ToRight | Action::ToLeft => 1,
            Action::DeleteLeft | Action::DeleteRight => 2,
            Action::Unknown => 3,
            Action::Equal | Action::Skip => 0,
        },
    }
}

impl SyncTool {
    fn compare(self: &Rc<Self>) {
        let f = self.win.get_form();
        let dirs = (
            vfs::resolve_input(Path::new(""), &f.left),
            vfs::resolve_input(Path::new(""), &f.right),
        );
        self.win.set_ready(false);
        for d in [&dirs.0, &dirs.1] {
            if !fs::is_remote(d) && !d.is_dir() {
                let text = format!("{}: {}", tr("The path does not exist"), fs::show(d));
                return self.win.set_status(text.into());
            }
        }
        let far = fs::is_remote(&dirs.0) || fs::is_remote(&dirs.1);
        if dirs.0 == dirs.1 || !far && commander_core::fsutil::same_file(&dirs.0, &dirs.1) {
            return self.win.set_status(tr("Both sides show the same folder").into());
        }
        *self.dirs.borrow_mut() = dirs.clone();
        let opt = SyncOptions {
            subdirs: f.subdirs,
            by_content: f.by_content,
            ignore_date: f.ignore_date,
            asymmetric: f.asymmetric,
            masks: f.masks.to_string(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(cancel.clone()).store(true, Ordering::Relaxed);
        let run = self.run.get() + 1;
        self.run.set(run);
        self.win.set_running(true);
        self.win.set_status(tr("Comparing…").into());
        let weak = self.win.as_weak();
        std::thread::spawn(move || {
            let res = compare::scan(&dirs.0, &dirs.1, &opt, &cancel);
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            crate::app::post(move |app| {
                // The window may have been closed meanwhile.
                let Some(win) = weak.upgrade() else { return };
                let tool = SYNC.with(|s| s.borrow().upgrade());
                let Some(me) = tool.filter(|t| t.run.get() == run) else { return };
                win.set_running(false);
                match res {
                    Ok(items) => {
                        *me.items.borrow_mut() = items;
                        me.fill();
                        me.win.set_ready(true);
                    }
                    Err(e) => me.win.set_status(commander_core::ops::describe(&e).into()),
                }
                let _ = app;
            });
        });
        SYNC.with(|s| *s.borrow_mut() = Rc::downgrade(self));
    }

    fn fill(&self) {
        let equal = self.win.get_show_equal();
        let items = self.items.borrow();
        let shown: Vec<usize> =
            (0..items.len()).filter(|&i| equal || items[i].action != Action::Equal).collect();
        self.rows.set_vec(shown.iter().map(|&i| sync_row(&items[i])).collect::<Vec<_>>());
        *self.shown.borrow_mut() = shown;
        drop(items);
        self.summary();
    }

    fn summary(&self) {
        let items = self.items.borrow();
        let n = |f: &[Action]| items.iter().filter(|i| f.contains(&i.action)).count();
        self.win.set_status(
            format!(
                "→ {}   ← {}   × {}   ≠ {}   = {}",
                n(&[Action::ToRight]),
                n(&[Action::ToLeft]),
                n(&[Action::DeleteLeft, Action::DeleteRight]),
                n(&[Action::Unknown]),
                n(&[Action::Equal])
            )
            .into(),
        );
    }
}

thread_local! {
    /// The window whose comparison is running; closures sent from a thread
    /// cannot carry an `Rc`.
    static SYNC: RefCell<std::rc::Weak<SyncTool>> = const { RefCell::new(std::rc::Weak::new()) };
}

// ---------------------------------------------------------------- Comparison

struct DiffTool {
    win: DiffWindow,
    /// First rows of the blocks that differ.
    blocks: Vec<usize>,
}

window!(DiffTool, DiffWindow, |_this| {});

/// Two marked files of the panel, or the files under both cursors.
pub fn compare_files(app: &Rc<App>) {
    let side = app.active.get();
    let current = |s: usize| {
        app.with_tab(s, |t| {
            t.current().filter(|e| !e.is_dir() && !t.location.is_archive()).map(|e| e.path.clone())
        })
    };
    let marked: Vec<PathBuf> =
        app.targets().into_iter().filter(|e| !e.is_dir()).map(|e| e.path).collect();
    let pair = match &marked[..] {
        [a, b] if !app.location(side).is_archive() => Some((a.clone(), b.clone())),
        _ => match (current(0), current(1)) {
            (Some(a), Some(b)) if a != b => Some((a, b)),
            _ => None,
        },
    };
    let Some((a, b)) = pair else {
        return app.info(
            &tr("Compare by contents"),
            tr("Mark two files, or put the cursor of each panel on a file."),
        );
    };
    let (left, right) = (a.clone(), b.clone());
    std::thread::spawn(move || {
        let text = |p: &Path| TextDoc::load(p, None).ok().filter(|d| !d.lossy).map(|d| d.text);
        let rows = match (text(&left), text(&right)) {
            (Some(l), Some(r)) => Some(compare::diff(&l, &r)),
            _ => None,
        };
        let same = rows.is_none().then(|| {
            compare::same_content(&left, &right, &AtomicBool::new(false))
        });
        crate::app::post(move |app| match (rows, same) {
            (Some(rows), _) => show_diff(app, &a, &b, rows),
            (_, Some(Ok(same))) => {
                let text = tr(if same { "The files are identical" } else { "The files differ" });
                let text = format!("{}\n{}\n\n{text}", fs::show(&a), fs::show(&b));
                app.info(&tr("Compare by contents"), text);
            }
            (_, Some(Err(e))) => app.error(commander_core::ops::describe(&e)),
            _ => {}
        });
    });
}

fn show_diff(app: &Rc<App>, a: &Path, b: &Path, rows: Vec<compare::DiffRow>) {
    let win = new_window!(app, DiffWindow);
    let blocks: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].changed && (i == 0 || !rows[i - 1].changed))
        .collect();
    win.set_caption(tr("Compare by contents").into());
    win.set_left_title(fs::show(a).into());
    win.set_right_title(fs::show(b).into());
    win.set_status(if blocks.is_empty() {
        tr("The files are identical").into()
    } else {
        format!("{}: {}", tr("Differences"), blocks.len()).into()
    });
    let lines: Vec<DiffLine> = rows
        .into_iter()
        .map(|r| {
            let kind = match (&r.left, &r.right, r.changed) {
                (_, _, false) => 0,
                (Some(_), None, _) => 2,
                (None, Some(_), _) => 3,
                _ => 1,
            };
            let split = |s: Option<(usize, String)>| match s {
                Some((n, t)) => (n.to_string().into(), t.replace('\t', "    ").into()),
                None => (SharedString::new(), SharedString::new()),
            };
            let ((left_number, left), (right_number, right)) = (split(r.left), split(r.right));
            DiffLine { left_number, left, right_number, right, kind }
        })
        .collect();
    win.set_lines(model(lines));
    let t = Rc::new(DiffTool { win, blocks });
    let me = Rc::downgrade(&t);
    t.win.on_next(move |forward| {
        let me = me.upgrade().unwrap();
        let at = me.win.get_current();
        let mut list = me.blocks.iter().map(|b| *b as i32);
        let to = if forward { list.find(|b| *b > at) } else { list.rfind(|b| *b < at) };
        if let Some(to) = to {
            me.win.invoke_show_line(to);
        }
    });
    let first = t.blocks.first().copied();
    let win = t.win.as_weak();
    t.show(app);
    if let Some(first) = first {
        later(app, move |_| {
            if let Some(win) = win.upgrade() {
                win.invoke_show_line(first as i32);
            }
        });
    }
}

// ---------------------------------------------------------------- Settings

struct SettingsTool {
    win: SettingsWindow,
    programs: RefCell<Vec<ProgramInfo>>,
    filter: RefCell<String>,
}

window!(SettingsTool, SettingsWindow, |_this| {});

pub fn open_settings(app: &Rc<App>, page: i32) {
    let win = new_window!(app, SettingsWindow);
    let form = {
        let s = &app.cfg.borrow().settings;
        SettingsForm {
            theme: theme_index(s.theme),
            language: match i18n::LANGUAGES.iter().position(|l| l.0 == s.language) {
                Some(i) => i as i32 + 1,
                None => 0,
            },
            size_format: (s.size_format == SizeFormat::Bytes) as i32,
            show_hidden: s.show_hidden,
            natural_sort: s.natural_sort,
            case_sensitive: s.case_sensitive_sort,
            trash: s.delete_to_trash,
            confirm_delete: s.confirm_delete,
            confirm_copy: s.confirm_copy,
            letters_search: s.letters_search,
            single_click: s.single_click_open,
            command_line: s.show_command_line,
            function_keys: s.show_function_keys,
            drive_bar: s.show_drive_bar,
            attributes: s.show_attributes,
            whole_names: s.brief_whole_names.min(255) as i32,
            // A length written into the file by hand is shown as the nearest one.
            name_length: match s.brief_name_length {
                0 => 0,
                n => (1..NAME_LENGTHS.len()).min_by_key(|&i| NAME_LENGTHS[i].abs_diff(n)).unwrap() as i32,
            },
            editor_kind: match s.editor.trim() {
                "" => 0,
                programs::SYSTEM => 1,
                _ => 2,
            },
            editor: if s.editor.trim() == programs::SYSTEM { "".into() } else { s.editor.as_str().into() },
            viewer: s.viewer.as_str().into(),
            font_size: s.font_size.round() as i32,
        }
    };
    win.set_form(form);
    win.set_page(page);
    win.set_config_path(commander_core::config::Config::dir().display().to_string().into());
    let t = Rc::new(SettingsTool { win, programs: Default::default(), filter: Default::default() });
    t.texts();
    let me = Rc::downgrade(&t);
    t.win.on_filter_programs(move |text| {
        if let Some(me) = me.upgrade() {
            me.filter.replace(text.trim().to_lowercase());
            me.show_programs();
        }
    });
    let me = Rc::downgrade(&t);
    let find = || (programs::system_name(), programs::installed());
    crate::app::background(find, move |_, (system, all)| {
        let Some(me) = me.upgrade() else { return };
        me.win.set_system_editor(system.unwrap_or_default().into());
        me.programs.replace(all.into_iter().map(program_info).collect());
        me.win.set_programs_ready(true);
        me.show_programs();
    });
    let (me, a) = (Rc::downgrade(&t), Rc::downgrade(app));
    t.win.on_changed(move || {
        let me = me.clone();
        // The lists that are being rebuilt are still handling the event.
        later(&a.upgrade().unwrap(), move |app| {
            if let Some(me) = me.upgrade() {
                me.apply(app);
            }
        });
    });
    t.show(app);
}

fn program_info(p: programs::Program) -> ProgramInfo {
    // Programs from the store have no file.
    let store = p.command.contains("shell:AppsFolder");
    let place = if store { "Microsoft Store" } else { p.command.trim_matches('"') };
    ProgramInfo { name: p.name.into(), place: place.into(), command: p.command.into() }
}

impl SettingsTool {
    fn show_programs(&self) {
        let filter = self.filter.borrow();
        let fits = |p: &&ProgramInfo| p.name.to_lowercase().contains(&*filter);
        self.win.set_programs(model(self.programs.borrow().iter().filter(fits).cloned().collect()));
    }

    /// Strings that come from the program and not from the markup.
    fn texts(&self) {
        let mut languages = vec![SharedString::from(tr("Like in the system"))];
        languages.extend(i18n::LANGUAGES.iter().map(|l| SharedString::from(l.1)));
        self.win.set_languages(model(languages));
        let lengths = NAME_LENGTHS.iter().map(|&n| match n {
            0 => tr("By the average in the folder").into(),
            n => tr("Up to {} characters").replace("{}", &n.to_string()).into(),
        });
        self.win.set_name_lengths(model(lengths.collect::<Vec<SharedString>>()));
        let row = |keys: String, title: &str| KeyInfo { keys: keys.into(), title: tr(title).into() };
        let mut keys = vec![
            row("Tab".into(), "Other panel"),
            row("Ins, Space".into(), "Mark a file"),
            row("Shift+↑, Shift+↓".into(), "Mark while moving"),
            row("Alt+1 … Alt+0".into(), "Tab by number"),
            row("Ctrl+1 … Ctrl+0".into(), "Drive by number"),
        ];
        keys.extend(
            crate::commands::COMMANDS
                .iter()
                .filter(|c| !c.keys.is_empty())
                .map(|c| row(c.keys.join(", "), c.title)),
        );
        self.win.set_keys(model(keys));
    }

    fn apply(&self, app: &Rc<App>) {
        let f = self.win.get_form();
        let language = {
            let s = &mut app.cfg.borrow_mut().settings;
            let old = s.language.clone();
            s.theme = match f.theme {
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => Theme::System,
            };
            s.language = match f.language {
                n if n > 0 => i18n::LANGUAGES[(n - 1) as usize].0.into(),
                _ => "auto".into(),
            };
            s.size_format = if f.size_format == 1 { SizeFormat::Bytes } else { SizeFormat::Human };
            s.show_hidden = f.show_hidden;
            s.natural_sort = f.natural_sort;
            s.case_sensitive_sort = f.case_sensitive;
            s.delete_to_trash = f.trash;
            s.confirm_delete = f.confirm_delete;
            s.confirm_copy = f.confirm_copy;
            s.letters_search = f.letters_search;
            s.single_click_open = f.single_click;
            s.show_command_line = f.command_line;
            s.show_function_keys = f.function_keys;
            s.show_drive_bar = f.drive_bar;
            s.show_attributes = f.attributes;
            s.brief_whole_names = f.whole_names.clamp(8, 255) as usize;
            s.brief_name_length = NAME_LENGTHS.get(f.name_length as usize).copied().unwrap_or(0);
            s.editor = match f.editor_kind {
                0 => String::new(),
                1 => programs::SYSTEM.into(),
                _ => f.editor.trim().into(),
            };
            s.viewer = f.viewer.trim().into();
            s.font_size = f.font_size.clamp(9, 24) as f32;
            old != s.language
        };
        app.apply_settings();
        if language {
            self.texts();
        }
        app.save();
    }
}
