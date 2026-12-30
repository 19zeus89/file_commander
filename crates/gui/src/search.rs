//! The window of the search for files.

use crate::app::{background, App, Child};
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::config::Template;
use commander_core::drives::DriveKind;
use commander_core::search::{self, Found, Query, Search};
use commander_core::{format, fs, tr, vfs, Entry, Location};
use commander_ui::{Calendar, SearchAttribute, SearchCard, SearchForm, SearchPlace, SearchRow, SearchWindow};
use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The rows are made only for the part of the list that is seen.
#[derive(Default)]
struct Rows {
    found: RefCell<Vec<Found>>,
    /// The folder that is searched; the rows show the folders below it.
    root: RefCell<PathBuf>,
    notify: ModelNotify,
}

impl Rows {
    fn clear(&self) {
        self.found.borrow_mut().clear();
        self.notify.reset();
    }

    /// All of them in the final order. Tells where the row `at` is now.
    fn replace(&self, all: Vec<Found>, at: usize) -> usize {
        let key = |f: &Found| (f.path.clone(), f.inner.clone());
        let old = self.found.borrow().get(at).map(key);
        let new = old.and_then(|k| all.iter().position(|f| key(f) == k)).unwrap_or(0);
        *self.found.borrow_mut() = all;
        self.notify.reset();
        new
    }

    fn extend(&self, more: Vec<Found>) {
        let at = self.found.borrow().len();
        let count = more.len();
        if count > 0 {
            self.found.borrow_mut().extend(more);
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
        self.found.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<SearchRow> {
        let found = self.found.borrow();
        let f = found.get(row)?;
        Some(SearchRow {
            name: f.name().into(),
            folder: self.folder_of(f).into(),
            path: f.show().into(),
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
    last: RefCell<(Query, bool)>,
    /// The year and the month that the calendar shows, and the chosen day.
    month: Cell<(i32, u32)>,
    day: Cell<Option<(i32, u32, u32)>>,
    timer: Timer,
}

window!(SearchTool, SearchWindow, (880, 760), |this| {
    this.timer.stop();
    this.search.take();
});

fn list<S: Into<SharedString>>(items: impl IntoIterator<Item = S>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from_iter(items.into_iter().map(Into::into)))
}

/// How many levels can be chosen.
const LEVELS: usize = 10;

fn form(q: &Query) -> SearchForm {
    SearchForm {
        masks: q.masks.as_str().into(),
        name_regex: q.name_regex,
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
    win.global::<Calendar>().set_week(list(["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].map(tr)));
    let rows = Rc::new(Rows::default());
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
        month: Default::default(),
        day: Default::default(),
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
    on!(on_run, |me| me.start());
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

    let calendar = t.win.global::<Calendar>();
    let me = Rc::downgrade(&t);
    calendar.on_open(move |text| {
        if let Some(me) = me.upgrade() {
            let date = search::parse_date(&text).ok().map(|d| ymd(d.0.date()));
            me.day.set(date);
            let (y, m, _) = date.unwrap_or_else(|| ymd(today()));
            me.show_month(y, m);
        }
    });
    let me = Rc::downgrade(&t);
    calendar.on_turn(move |by| {
        if let Some(me) = me.upgrade() {
            let (y, m) = me.month.get();
            let n = (y * 12 + m as i32 - 1 + by).clamp(12 * 1601, 12 * 9999);
            me.show_month(n.div_euclid(12), n.rem_euclid(12) as u32 + 1);
        }
    });
    let me = Rc::downgrade(&t);
    calendar.on_pick(move |day| {
        let (y, m) = me.upgrade().map(|me| me.month.get()).unwrap_or_default();
        format!("{day:02}.{m:02}.{y}").into()
    });
    drop(calendar);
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

fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
}

fn ymd(d: chrono::NaiveDate) -> (i32, u32, u32) {
    use chrono::Datelike;
    (d.year(), d.month(), d.day())
}

/// The days of a month in rows of seven, zeros before the first one.
fn days_of(year: i32, month: u32) -> Vec<i32> {
    use chrono::Datelike;
    let Some(first) = chrono::NaiveDate::from_ymd_opt(year, month, 1) else { return Vec::new() };
    let count = first.iter_days().take_while(|d| d.month() == month).count() as i32;
    let empty = first.weekday().num_days_from_monday() as usize;
    std::iter::repeat_n(0, empty).chain(1..=count).collect()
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

    fn show_month(&self, year: i32, month: u32) {
        const NAMES: [&str; 12] = [
            "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
            "November", "December",
        ];
        self.month.set((year, month));
        let c = self.win.global::<Calendar>();
        c.set_title(format!("{} {year}", tr(NAMES[(month as usize - 1) % 12])).into());
        c.set_days(ModelRc::new(VecModel::from(days_of(year, month))));
        let here = |d: Option<(i32, u32, u32)>| d.filter(|d| (d.0, d.1) == (year, month)).map_or(0, |d| d.2 as i32);
        c.set_today(here(Some(ymd(today()))));
        c.set_chosen(here(self.day.get()));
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
        let found = self.rows.row_count();
        let q = &self.last.borrow().0;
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

    fn start(self: &Rc<Self>) {
        if self.win.get_running() {
            return;
        }
        let q = self.query();
        let roots: Vec<PathBuf> = if self.win.get_form().only_selected {
            self.selected.clone()
        } else {
            split_folders(&q.folder).iter().map(|s| vfs::resolve_input(Path::new(""), s)).collect()
        };
        if roots.is_empty() {
            return self.fail(tr("Choose where to search"));
        }
        if let Some(bad) = roots.iter().find(|r| !fs::is_remote(r) && !r.exists()) {
            return self.fail(format!("{}: {}", tr("The path does not exist"), fs::show(bad)));
        }
        let first = roots[0].clone();
        let is_file = !fs::is_remote(&first) && first.is_file();
        let params = match q.params(roots) {
            Ok(p) => p,
            Err(e) => return self.fail(e),
        };
        // ".." of the results leads there.
        *self.rows.root.borrow_mut() = match first.parent() {
            Some(p) if is_file || self.win.get_form().only_selected => p.to_path_buf(),
            _ => first,
        };
        if let Some(app) = self.app.upgrade() {
            app.cfg.borrow_mut().remember_search(&q);
        }
        self.show_history();
        *self.last.borrow_mut() = (q, self.win.get_form().only_selected);
        *self.search.borrow_mut() = Some(Search::start(params));
        self.rows.clear();
        self.win.set_found(0);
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
        if self.rows.row_count() == 0 || (self.query(), self.win.get_form().only_selected) != *self.last.borrow() {
            self.start();
        } else {
            self.go(self.win.get_current());
        }
    }

    fn poll(&self) {
        let known = self.rows.row_count();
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
        let count = self.rows.row_count();
        self.win.set_found(count as i32);
        let total = format!("{}: {count}", tr("Found"));
        if s.finished {
            self.timer.stop();
            self.win.set_running(false);
            let total = format!("{total}, {}: {}", tr("checked"), s.scanned);
            self.say(if s.stopped { format!("{}. {total}", tr("The search was stopped")) } else { total });
        } else {
            self.say(format!("{total}   {}", s.current));
        }
        if self.in_background.get() {
            self.show_card(s.scanned, &s.current);
        }
    }

    fn at(&self, i: i32) -> Option<Found> {
        self.rows.found.borrow().get(usize::try_from(i).ok()?).cloned()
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
        if let Some(inner) = f.inner {
            let base = inner.rsplit_once('/').map_or("", |i| i.0).to_string();
            return app.unpack_from(f.path, base, inner.into(), |app, p| crate::viewer::view(app, &p));
        }
        background(move || Entry::from_path(&f.path).ok(), |app, e| {
            if let Some(e) = e.filter(|e| !e.is_dir()) {
                app.with_file(&e, |app, path| crate::viewer::view(app, &path));
            }
        });
    }

    fn edit(&self, i: i32) {
        let (Some(f), Some(app)) = (self.at(i).filter(|f| !f.is_dir), self.app.upgrade()) else { return };
        if f.inner.is_some() {
            return self.fail(tr("This does not work inside an archive."));
        }
        crate::viewer::edit(&app, &f.path);
    }

    fn to_panel(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let location = Location::Results {
            title: format!("{}: {}", tr("Search results"), self.win.get_form().masks),
            items: Arc::new(Found::paths(&self.rows.found.borrow())),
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

    #[test]
    fn months() {
        // The first of February 2024 was a Thursday.
        let days = days_of(2024, 2);
        assert_eq!((days.len(), &days[..5], days.last()), (3 + 29, &[0, 0, 0, 1, 2][..], Some(&29)));
        assert_eq!(days_of(2026, 6)[0], 1);
    }

    #[test]
    fn folders() {
        assert_eq!(split_folders(r" C:\ ;; D:\x"), [r"C:\", r"D:\x"]);
    }
}
