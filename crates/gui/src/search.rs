//! The window of the search for files.

use crate::app::{App, Child};
use crate::tools::{new_window, window};
use crate::viewer::{forget, Item, Series};
use commander_core::config::Template;
use commander_core::drives::DriveKind;
use commander_core::search::{self, Found, Query, Search, Sieve};
use commander_core::{format, fs, tr, vfs, Location};
use commander_ui::{SearchAttribute, SearchCard, SearchForm, SearchPlace, SearchRow, SearchSkip, SearchWindow};
use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The rows are made only for the part of the list that is seen.
struct Rows {
    found: RefCell<Vec<Found>>,
    /// Those that the filter lets through, as indices.
    shown: RefCell<Vec<usize>>,
    sieve: RefCell<Sieve>,
    /// The folder that is searched; the rows show the folders below it.
    root: RefCell<PathBuf>,
    notify: ModelNotify,
}

impl Rows {
    fn new() -> Rows {
        Rows {
            found: Default::default(),
            shown: Default::default(),
            sieve: RefCell::new(Sieve::new("", 0)),
            root: Default::default(),
            notify: Default::default(),
        }
    }

    fn clear(&self) {
        self.found.borrow_mut().clear();
        self.shown.borrow_mut().clear();
        self.notify.reset();
    }

    fn total(&self) -> usize {
        self.found.borrow().len()
    }

    fn get(&self, row: usize) -> Option<Found> {
        self.found.borrow().get(*self.shown.borrow().get(row)?).cloned()
    }

    /// Those that are shown.
    fn all(&self) -> Vec<Found> {
        let found = self.found.borrow();
        self.shown.borrow().iter().map(|i| found[*i].clone()).collect()
    }

    /// The numbers of all from `from` on that the filter lets through.
    fn sifted(&self, from: usize) -> Vec<usize> {
        let (found, sieve) = (self.found.borrow(), self.sieve.borrow());
        (from..found.len()).filter(|i| sieve.is_open() || sieve.lets(&found[*i])).collect()
    }

    /// All of them in the final order. Tells where the row `at` is now.
    fn replace(&self, all: Vec<Found>, at: usize) -> usize {
        let old = self.get(at);
        *self.found.borrow_mut() = all;
        self.follow(old)
    }

    /// Another filter; nobody asks the disk.
    fn sift(&self, sieve: Sieve, at: usize) -> usize {
        let old = self.get(at);
        *self.sieve.borrow_mut() = sieve;
        self.follow(old)
    }

    fn follow(&self, old: Option<Found>) -> usize {
        let shown = self.sifted(0);
        let new = {
            let found = self.found.borrow();
            let same = |o: &Found, i: usize| found[i].path == o.path && found[i].inner == o.inner;
            old.and_then(|o| shown.iter().position(|i| same(&o, *i))).unwrap_or(0)
        };
        *self.shown.borrow_mut() = shown;
        self.notify.reset();
        new
    }

    fn extend(&self, more: Vec<Found>) {
        let from = self.total();
        self.found.borrow_mut().extend(more);
        let new = self.sifted(from);
        let (at, count) = (self.row_count(), new.len());
        if count > 0 {
            self.shown.borrow_mut().extend(new);
            self.notify.row_added(at, count);
        }
    }

    /// The folder of a file below the one that is searched, or all of it.
    fn folder_of(&self, f: &Found) -> String {
        let full = f.place().0.display();
        let root = fs::show(&self.root.borrow());
        match full.strip_prefix(root.trim_end_matches(['\\', '/'])) {
            Some("") => ".".into(),
            Some(rest) if rest.starts_with(['\\', '/']) => match rest.trim_matches(['\\', '/']) {
                "" => ".".into(),
                rest => rest.to_string(),
            },
            _ => full,
        }
    }
}

impl Model for Rows {
    type Data = SearchRow;

    fn row_count(&self) -> usize {
        self.shown.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<SearchRow> {
        let found = self.found.borrow();
        let f = found.get(*self.shown.borrow().get(row)?)?;
        let mut path = f.show();
        if let Some(n) = f.depth() {
            path += &format!("   ·   {}: {n}", tr("Level inside of the archive"));
        }
        Some(SearchRow {
            name: f.name().into(),
            folder: self.folder_of(f).into(),
            path: path.into(),
            size: if f.is_dir { tr("Folder") } else { format::human(f.size) }.into(),
            date: format::date(f.modified).into(),
            group: f.group as i32,
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

/// What can be done with the card of a search in the main window.
#[derive(Clone, Copy, PartialEq)]
pub enum Card {
    Open,
    ToPanel,
    Stop,
    Close,
}

pub struct SearchTool {
    /// Of the card.
    id: i32,
    in_background: Cell<bool>,
    win: SearchWindow,
    app: std::rc::Weak<App>,
    search: RefCell<Option<Search>>,
    rows: Rc<Rows>,
    /// What was selected in the panel.
    selected: Vec<PathBuf>,
    folder: String,
    /// The conditions of what is shown.
    last: RefCell<Last>,
    /// What the search has said at its end.
    result: RefCell<String>,
    timer: Timer,
}

window!(SearchTool, SearchWindow, (880, 760), |this| {
    this.timer.stop();
    this.search.take();
});

/// A search that can be repeated.
#[derive(Clone, Default)]
struct Last {
    query: Query,
    only_selected: bool,
    /// Only these were searched.
    among: Option<Arc<Vec<Found>>>,
}

fn list<S: Into<SharedString>>(items: impl IntoIterator<Item = S>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from_iter(items.into_iter().map(Into::into)))
}

/// How many levels can be chosen.
const LEVELS: usize = 10;

fn form(q: &Query) -> SearchForm {
    SearchForm {
        masks: q.masks.as_str().into(),
        name_regex: q.name_regex,
        stem: q.stem,
        kind: q.kind.min(2) as i32,
        links: q.links.min(2) as i32,
        folder: q.folder.as_str().into(),
        only_selected: false,
        archives: q.archives,
        hidden: q.hidden,
        depth: q.depth.map_or(0, |d| d.min(LEVELS) as i32 + 1),
        with_text: q.with_text,
        text: q.text.as_str().into(),
        words: q.words,
        match_case: q.case,
        regex: q.regex,
        hex: q.hex,
        without: q.without,
        ansi: q.ansi,
        oem: q.oem,
        utf16: q.utf16,
        utf8: q.utf8,
        office: q.office,
        by_date: q.by_date,
        date_from: q.date_from.as_str().into(),
        date_to: q.date_to.as_str().into(),
        by_newer: q.by_newer,
        newer: q.newer.as_str().into(),
        newer_unit: q.newer_unit as i32,
        by_older: q.by_older,
        older: q.older.as_str().into(),
        older_unit: q.older_unit as i32,
        by_size: q.by_size,
        size_kind: q.size_kind as i32,
        size: q.size.as_str().into(),
        size_to: q.size_to.as_str().into(),
        size_unit: q.size_unit as i32,
        duplicates: q.duplicates,
        same_name: q.same_name,
        same_size: q.same_size,
        same_content: q.same_content,
    }
}

fn query(f: &SearchForm) -> Query {
    let index = |n: i32| n.max(0) as usize;
    Query {
        folder: f.folder.to_string(),
        masks: f.masks.to_string(),
        name_regex: f.name_regex,
        stem: f.stem,
        kind: index(f.kind),
        links: index(f.links),
        archives: f.archives,
        hidden: f.hidden,
        depth: index(f.depth).checked_sub(1),
        with_text: f.with_text,
        text: f.text.to_string(),
        words: f.words,
        case: f.match_case,
        regex: f.regex,
        hex: f.hex,
        without: f.without,
        ansi: f.ansi,
        oem: f.oem,
        utf16: f.utf16,
        utf8: f.utf8,
        office: f.office,
        by_date: f.by_date,
        date_from: f.date_from.to_string(),
        date_to: f.date_to.to_string(),
        by_newer: f.by_newer,
        newer: f.newer.to_string(),
        newer_unit: index(f.newer_unit),
        by_older: f.by_older,
        older: f.older.to_string(),
        older_unit: index(f.older_unit),
        by_size: f.by_size,
        size_kind: index(f.size_kind),
        size: f.size.to_string(),
        size_to: f.size_to.to_string(),
        size_unit: index(f.size_unit),
        attributes: [None; 7],
        duplicates: f.duplicates,
        same_name: f.same_name,
        same_size: f.same_size,
        same_content: f.same_content,
    }
}

/// The attributes that this system has, as indices of [`search::ATTRIBUTES`].
fn known_attributes() -> &'static [usize] {
    if cfg!(windows) { &[0, 1, 2, 3, 4, 5, 6] } else { &[1, 2, 4] }
}

fn split_folders(text: &str) -> Vec<String> {
    text.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

pub fn open(app: &Rc<App>) {
    let win = new_window!(app, SearchWindow);
    let location = app.location(app.active.get());
    let (folder, in_archive) = match &location {
        // The archive itself is looked through.
        Location::Archive { file, .. } => (fs::show(file), true),
        l => (fs::show(&l.work_dir()), false),
    };
    let marked = app.with_tab(app.active.get(), |t| t.has_selection()) && !in_archive;
    let selected = if marked { app.targets().into_iter().map(|e| e.path).collect() } else { Vec::new() };
    win.set_selected_count(selected.len() as i32);
    win.set_can_browse(cfg!(windows));
    let levels = (1..=LEVELS).map(|n| format!("{}: {n}", tr("Levels below")));
    win.set_depths(list([tr("All (unlimited)"), tr("Only this folder")].into_iter().chain(levels)));
    win.set_time_units(list(search::TIME_UNITS.map(tr)));
    win.set_size_units(list(search::SIZE_UNITS.map(tr)));
    crate::calendar::connect(&win);
    let rows = Rc::new(Rows::new());
    win.set_results(ModelRc::from(rows.clone()));
    let t = Rc::new(SearchTool {
        id: next_id(),
        in_background: Cell::new(false),
        win,
        app: Rc::downgrade(app),
        search: Default::default(),
        rows,
        selected,
        folder,
        last: Default::default(),
        result: Default::default(),
        timer: Timer::default(),
    });
    t.show_query(&Query { folder: t.folder.clone(), archives: in_archive, ..Default::default() });
    t.show_history();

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
    on!(on_run, |me| me.start(None));
    on!(on_run_among, |me| {
        let these = Arc::new(me.rows.all());
        me.start(Some(these));
    });
    on!(on_repeat, |me| {
        let last = me.last.borrow().clone();
        me.show_query(&last.query);
        let mut form = me.win.get_form();
        form.only_selected = last.only_selected;
        me.win.set_form(form);
        me.start(last.among);
    });
    on!(on_sift, |me| me.sift());
    on!(on_enter, |me| me.enter());
    on!(on_stop, |me| if let Some(s) = me.search.borrow().as_ref() { s.stop() });
    on!(on_reset, |me| {
        me.show_query(&Query { folder: me.folder.clone(), ..Default::default() });
        me.say(String::new());
    });
    on!(on_go, |me, i| me.go(i));
    on!(on_view, |me, i| me.view(i));
    on!(on_edit, |me, i| me.edit(i));
    on!(on_to_panel, |me| me.to_panel());
    on!(on_to_background, |me| me.to_background());
    on!(on_browse, |me| me.browse());
    on!(on_open_places, |me| me.show_places());
    on!(on_toggle_place, |me, i| me.toggle_place(i));
    on!(on_save_template, |me, name| me.save_template(&name));
    on!(on_load_template, |me, i| me.load_template(i));
    on!(on_delete_template, |me, i| me.delete_template(i));

    t.show(app);
}

fn next_id() -> i32 {
    static LAST: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// A button of a card.
pub fn on_card(app: &Rc<App>, id: i32, what: Card) {
    let Some(me) = app.searches.borrow().iter().find(|s| s.id == id).cloned() else { return };
    match what {
        Card::Open => me.expand(app),
        Card::ToPanel => me.to_panel(),
        Card::Stop => {
            if let Some(s) = me.search.borrow().as_ref() {
                s.stop();
            }
        }
        Card::Close => me.drop_card(app),
    }
}

impl SearchTool {
    // ------------------------------------------------------------ Conditions

    fn show_query(&self, q: &Query) {
        self.win.set_form(form(q));
        let state = |i: &usize| SearchAttribute {
            title: tr(search::ATTRIBUTES[*i]).into(),
            state: match q.attributes[*i] {
                None => 0,
                Some(true) => 1,
                Some(false) => 2,
            },
        };
        self.win.set_attributes(ModelRc::new(VecModel::from_iter(known_attributes().iter().map(state))));
        self.win.invoke_check_attributes();
    }

    fn query(&self) -> Query {
        let mut q = query(&self.win.get_form());
        for (a, i) in self.win.get_attributes().iter().zip(known_attributes()) {
            q.attributes[*i] = [None, Some(true), Some(false)][a.state.clamp(0, 2) as usize];
        }
        q
    }

    fn show_history(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let cfg = app.cfg.borrow();
        self.win.set_old_masks(list(cfg.search_masks.iter().map(|s| s.as_str())));
        self.win.set_old_texts(list(cfg.search_texts.iter().map(|s| s.as_str())));
        self.win.set_old_folders(list(cfg.dir_history.iter().map(|d| fs::show(d))));
        self.win.set_templates(list(cfg.searches.iter().map(|t| t.name.as_str())));
    }

    fn set_folder(&self, text: String) {
        let mut form = self.win.get_form();
        form.folder = text.into();
        self.win.set_form(form);
    }

    fn drives(&self) -> Vec<(String, String)> {
        let Some(app) = self.app.upgrade() else { return Vec::new() };
        let drives = app.drives.borrow();
        let usable = drives.iter().filter(|d| d.kind != DriveKind::Network);
        usable.map(|d| (d.label.clone(), fs::show(&d.path))).collect()
    }

    fn show_places(&self) {
        let now = split_folders(&self.win.get_form().folder);
        let place = |(label, path): (String, String)| SearchPlace {
            label: label.into(),
            checked: now.contains(&path),
            path: path.into(),
        };
        self.win.set_places(ModelRc::new(VecModel::from_iter(self.drives().into_iter().map(place))));
    }

    fn toggle_place(&self, i: i32) {
        let places = self.win.get_places();
        let Some(mut place) = places.row_data(i.max(0) as usize) else { return };
        place.checked = !place.checked;
        places.set_row_data(i.max(0) as usize, place);
        // The drives replace the folder that was there.
        let chosen: Vec<String> = places.iter().filter(|p| p.checked).map(|p| p.path.to_string()).collect();
        self.set_folder(if chosen.is_empty() { self.folder.clone() } else { chosen.join(";") });
    }

    #[cfg(windows)]
    fn browse(self: &Rc<Self>) {
        let owner = crate::platform::handle(self.win.window());
        let start = split_folders(&self.win.get_form().folder).into_iter().next().unwrap_or_default();
        let win = self.win.as_weak();
        std::thread::spawn(move || {
            if let Some(dir) = commander_core::programs::pick_folder(owner, Path::new(&start)) {
                let _ = win.upgrade_in_event_loop(move |win| {
                    let mut form = win.get_form();
                    form.folder = fs::show(&dir).into();
                    win.set_form(form);
                });
            }
        });
    }

    #[cfg(not(windows))]
    fn browse(self: &Rc<Self>) {}

    // ------------------------------------------------------------ Templates

    fn save_template(&self, name: &str) {
        let (Some(app), name) = (self.app.upgrade(), name.trim()) else { return };
        if name.is_empty() {
            return;
        }
        let at = {
            let list = &mut app.cfg.borrow_mut().searches;
            let new = Template { name: name.to_string(), query: self.query() };
            match list.iter().position(|t| t.name == name) {
                Some(i) => {
                    list[i] = new;
                    i
                }
                None => {
                    list.push(new);
                    list.len() - 1
                }
            }
        };
        app.save();
        self.show_history();
        self.win.set_template(at as i32);
        self.say(format!("{}: {name}", tr("The template has been saved")));
    }

    fn load_template(&self, i: i32) {
        let Some(app) = self.app.upgrade() else { return };
        let found = app.cfg.borrow().searches.get(i.max(0) as usize).cloned();
        if let Some(t) = found {
            self.show_query(&t.query);
            self.win.set_page(0);
            self.say(format!("{}: {}", tr("Template"), t.name));
        }
    }

    fn delete_template(&self, i: i32) {
        let Some(app) = self.app.upgrade() else { return };
        let i = i.max(0) as usize;
        if i < app.cfg.borrow().searches.len() {
            app.cfg.borrow_mut().searches.remove(i);
            app.save();
            self.win.set_template(-1);
            self.show_history();
        }
    }

    // ------------------------------------------------------------ Background

    /// The window goes away, the search goes on in a card.
    fn to_background(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        if self.in_background.replace(true) {
            return;
        }
        let gone = Rc::as_ptr(self) as *const ();
        app.windows.borrow_mut().retain(|w| Rc::as_ptr(w) as *const () != gone);
        app.searches.borrow_mut().push(self.clone());
        let (scanned, current) = match self.search.borrow().as_ref().map(|s| s.poll(usize::MAX)) {
            Some(s) => (s.scanned, s.current),
            None => Default::default(),
        };
        self.show_card(scanned, &current);
        let _ = self.win.hide();
    }

    fn show_card(&self, scanned: u64, current: &str) {
        let Some(app) = self.app.upgrade() else { return };
        let running = self.win.get_running();
        let found = self.rows.total();
        let q = &self.last.borrow().query;
        let what = if q.with_text { format!("{}, \"{}\"", q.masks, q.text) } else { q.masks.clone() };
        let stopped = self.search.borrow().as_ref().is_some_and(|s| s.is_stopped());
        let state = match (running, stopped) {
            (true, _) => String::new(),
            (_, true) => format!("{}  ·  ", tr("The search was stopped")),
            _ => format!("{}  ·  ", tr("Finished")),
        };
        let card = SearchCard {
            id: self.id,
            title: format!("{}: {what} — {}", tr("Search"), self.win.get_form().folder).into(),
            detail: format!("{state}{}: {found}  ·  {}: {scanned}", tr("Found"), tr("checked")).into(),
            place: current.into(),
            running,
            found: found as i32,
        };
        let cards = &app.search_cards;
        match cards.iter().position(|c| c.id == self.id) {
            Some(i) => cards.set_row_data(i, card),
            None => cards.push(card),
        }
    }

    fn remove_card(&self, app: &App) {
        self.in_background.set(false);
        app.searches.borrow_mut().retain(|s| s.id != self.id);
        if let Some(i) = app.search_cards.iter().position(|c| c.id == self.id) {
            app.search_cards.remove(i);
        }
    }

    /// The search ends together with its card.
    fn drop_card(self: &Rc<Self>, app: &Rc<App>) {
        self.remove_card(app);
        self.close();
    }

    fn expand(self: &Rc<Self>, app: &Rc<App>) {
        self.remove_card(app);
        self.clone().show(app);
    }

    // ------------------------------------------------------------ Results

    fn say(&self, text: String) {
        self.win.set_failed(false);
        self.win.set_status(text.into());
    }

    fn fail(&self, text: String) {
        self.win.set_failed(true);
        self.win.set_status(text.into());
    }

    /// `among`: only these are searched, not the folders.
    fn start(self: &Rc<Self>, among: Option<Arc<Vec<Found>>>) {
        if self.win.get_running() {
            return;
        }
        let q = self.query();
        let roots: Vec<PathBuf> = if self.win.get_form().only_selected {
            self.selected.clone()
        } else {
            split_folders(&q.folder).iter().map(|s| vfs::resolve_input(Path::new(""), s)).collect()
        };
        if among.is_none() {
            if roots.is_empty() {
                return self.fail(tr("Choose where to search"));
            }
            if let Some(bad) = roots.iter().find(|r| !fs::is_remote(r) && !r.exists()) {
                return self.fail(format!("{}: {}", tr("The path does not exist"), fs::show(bad)));
            }
        }
        let first = roots.first().cloned().unwrap_or_default();
        let params = match q.params(roots) {
            Ok(p) => p,
            Err(e) => return self.fail(e),
        };
        let params = match &among {
            Some(found) => params.among(found.clone()),
            None => {
                let is_file = !fs::is_remote(&first) && first.is_file();
                // ".." of the results leads there.
                *self.rows.root.borrow_mut() = match first.parent() {
                    Some(p) if is_file || self.win.get_form().only_selected => p.to_path_buf(),
                    _ => first,
                };
                params
            }
        };
        if let Some(app) = self.app.upgrade() {
            app.cfg.borrow_mut().remember_search(&q);
        }
        self.show_history();
        *self.last.borrow_mut() = Last { query: q, only_selected: self.win.get_form().only_selected, among };
        *self.search.borrow_mut() = Some(Search::start(params));
        self.rows.clear();
        // The new results are not hidden by the filter of the old ones.
        self.win.set_sieve(SharedString::new());
        self.win.set_sieve_kind(0);
        *self.rows.sieve.borrow_mut() = Sieve::new("", 0);
        self.win.set_found(0);
        self.win.set_total(0);
        self.win.set_skipped(0);
        self.win.set_showing_skips(false);
        self.win.set_can_repeat(true);
        self.win.set_current(0);
        self.win.set_moved(false);
        self.win.set_running(true);
        self.say(tr("Searching…"));
        let me = Rc::downgrade(self);
        self.timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(me) = me.upgrade() {
                me.poll();
            }
        });
    }

    fn enter(self: &Rc<Self>) {
        let same = {
            let last = self.last.borrow();
            last.query == self.query() && last.only_selected == self.win.get_form().only_selected
        };
        if self.rows.total() == 0 || !same {
            self.start(None);
        } else {
            self.go(self.win.get_current());
        }
    }

    fn poll(&self) {
        let known = self.rows.total();
        let Some(s) = self.search.borrow().as_ref().map(|s| s.poll(known)) else { return };
        if s.finished {
            let new = self.rows.replace(s.found, self.win.get_current().max(0) as usize);
            self.win.set_found(self.rows.row_count() as i32);
            // The same file stays under the cursor and at the same place of the
            // window. Without a choice of the user the list begins at its top.
            if self.win.get_moved() {
                self.win.invoke_follow(new as i32);
            }
        } else {
            self.rows.extend(s.found);
        }
        self.win.set_found(self.rows.row_count() as i32);
        self.win.set_total(self.rows.total() as i32);
        self.win.set_skipped(s.skipped as i32);
        let total = format!("{}: {}", tr("Found"), self.rows.total());
        if s.finished {
            self.timer.stop();
            self.win.set_running(false);
            let skips = self.search.borrow().as_ref().map(|s| s.skipped()).unwrap_or_default();
            let root = fs::show(&self.rows.root.borrow());
            let skips = skips.into_iter().map(|s| {
                let below = s.path.strip_prefix(&*root).map(|p| p.trim_start_matches(['/', '\\'])).filter(|p| !p.is_empty());
                SearchSkip { path: below.unwrap_or(&s.path).into(), why: s.why.lines().collect::<Vec<_>>().join(" ").into() }
            });
            self.win.set_skips(ModelRc::new(VecModel::from_iter(skips)));
            let mut text = format!("{total}, {}: {}", tr("checked"), s.scanned);
            if s.stopped {
                text = format!("{}. {text}", tr("The search was stopped"));
            }
            if self.last.borrow().among.is_some() {
                text += &format!("  ·  {}", tr("only among the earlier results"));
            }
            // From now on it is only a list, the files may change.
            text += &format!("  ·  {}: {}", tr("The list is as of"), format::date(Some(std::time::SystemTime::now())));
            *self.result.borrow_mut() = text;
            self.tell();
        } else {
            self.say(format!("{total}   {}", s.current));
        }
        if self.in_background.get() {
            self.show_card(s.scanned, &s.current);
        }
    }

    /// The line with the result of the search.
    fn tell(&self) {
        let (shown, total) = (self.rows.row_count(), self.rows.total());
        let mut text = self.result.borrow().clone();
        if shown < total {
            text = format!("{}: {shown}  ·  {text}", tr("Shown by the filter"));
        }
        self.say(text);
    }

    fn sift(&self) {
        let sieve = Sieve::new(&self.win.get_sieve(), self.win.get_sieve_kind().max(0) as usize);
        let new = self.rows.sift(sieve, self.win.get_current().max(0) as usize);
        self.win.set_found(self.rows.row_count() as i32);
        self.win.invoke_follow(new as i32);
        if !self.win.get_running() {
            self.tell();
        }
    }

    fn at(&self, i: i32) -> Option<Found> {
        self.rows.get(usize::try_from(i).ok()?)
    }

    fn go(self: &Rc<Self>, i: i32) {
        let (Some(f), Some(app)) = (self.at(i), self.app.upgrade()) else { return };
        let (location, name) = f.place();
        app.go(app.active.get(), location, name);
        // The other results stay at hand.
        self.to_background();
    }

    fn view(&self, i: i32) {
        let (Some(f), Some(app)) = (self.at(i).filter(|f| !f.is_dir), self.app.upgrade()) else { return };
        // The other files that have been found are not far, unless there are too many.
        let count = self.rows.shown.borrow().len();
        let (all, i) = if count <= 50_000 { (self.rows.all(), i as usize) } else { (vec![f], 0) };
        let at = all[..i].iter().filter(|f| !f.is_dir).count();
        let items = all.into_iter().filter(|f| !f.is_dir).map(|f| match f.inner {
            Some(inner) => Item::Packed(f.path, inner),
            None => Item::File(f.path),
        });
        Series::new(items.collect(), at).open(&app);
    }

    fn edit(&self, i: i32) {
        let (Some(f), Some(app)) = (self.at(i).filter(|f| !f.is_dir), self.app.upgrade()) else { return };
        if let Some(inner) = f.inner {
            if !commander_core::archive::is_changeable(&f.path, &inner) {
                return self.fail(tr("Only zip archives can be changed, and only if they are not in another archive."));
            }
            let base = inner.rsplit_once('/').map_or("", |i| i.0).to_string();
            return app.unpack_from(f.path, base, inner.into(), |app, p| crate::viewer::edit(app, &p));
        }
        crate::viewer::edit(&app, &f.path);
    }

    fn to_panel(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let location = Location::Results {
            title: format!("{}: {}", tr("Search results"), self.win.get_form().masks),
            items: Arc::new(Found::paths(&self.rows.all())),
            origin: self.rows.root.borrow().clone(),
        };
        app.go(app.active.get(), location, None);
        // A card stays until it is closed.
        if !self.in_background.get() {
            forget(&app, self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_keeps_everything() {
        let q = Query {
            folder: "a;b".into(),
            masks: "x".into(),
            name_regex: true,
            stem: true,
            kind: 2,
            links: 1,
            archives: true,
            hidden: false,
            depth: Some(0),
            with_text: true,
            text: "t".into(),
            words: true,
            without: true,
            office: false,
            by_date: true,
            date_to: "1.2.2024".into(),
            by_older: true,
            older_unit: 5,
            by_size: true,
            size_kind: 3,
            size_to: "7".into(),
            duplicates: true,
            same_content: true,
            ..Default::default()
        };
        assert_eq!(query(&form(&q)), q);
        assert_eq!(query(&form(&Query::default())), Query::default());
    }

    /// The filter hides rows, and the cursor stays on its file.
    #[test]
    fn results_are_sifted() {
        let file = |p: &str| Found { path: p.into(), inner: None, size: 0, modified: None, is_dir: false, group: 0 };
        let rows = Rows::new();
        rows.extend(vec![file("/x/one.txt"), file("/y/one.txt")]);
        assert_eq!(rows.sift(Sieve::new("y", 0), 1), 0);
        rows.extend(vec![file("/x/two.txt"), file("/y/two.txt")]);
        let names = |r: &Rows| r.all().iter().map(|f| f.path.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!((names(&rows), rows.total()), (vec!["/y/one.txt".into(), "/y/two.txt".into()], 4));
        assert_eq!(rows.get(1).unwrap().path, PathBuf::from("/y/two.txt"));
        assert_eq!(rows.sift(Sieve::new("", 0), 1), 3);
        assert_eq!(rows.sift(Sieve::new("nothing", 0), 3), 0);
        assert!(rows.get(0).is_none());
    }

    #[test]
    fn folders() {
        assert_eq!(split_folders(r" C:\ ;; D:\x"), [r"C:\", r"D:\x"]);
    }
}
