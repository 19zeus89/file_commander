//! State of the main window and everything that connects it to the engine.

use crate::calendar::MONTHS;
use crate::dialogs::{Dialog, Menu};
use crate::viewer::Viewer;
use crate::icons::Icons;
use crate::thumbs::Thumbs;
use crate::rows::{brief_columns, widest_names, Rows};
use commander_core::config::{Config, SavedTab, SizeFormat, Theme as ThemeSetting, ViewMode, Workspace};
use commander_core::drives::{self, Drive, DriveKind};
use commander_core::ops::{Exists, Job, Op, Phase, Progress};
use commander_core::panel::{Load, Loaded, Panel, Tab};
use commander_core::tree::Branch;
use commander_core::watch::Watcher;
use commander_core::{archive, format, fs, fsutil, network, phone, ssh, tr, vfs, Entry, Location};
use commander_ui::{
    FileIcon,
    DriveInfo, FileRow, MainWindow, OpInfo, PanelState, Panels, SearchCard, TabInfo, View, SystemMenu,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

type After = Box<dyn FnOnce(&Rc<App>, &Progress)>;

/// The limits for the side of the icons in the panels.
const SMALLEST_ICON: u32 = 12;
const LARGEST_ICON: u32 = 96;

/// How the files of a panel are shown now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    Columns,
    /// The files in a column.
    Brief(usize),
    /// The files in a line.
    Thumbs(usize),
    /// Folders only, see [`commander_core::tree`].
    Tree,
}

fn thumb_side(set: u32) -> f32 {
    set.clamp(48, 384) as f32
}

/// An operation shown in the corner of the window.
struct Running {
    op: Op,
    after: Option<After>,
    /// A dialog with a question of this operation is open.
    asking: bool,
}

pub struct App {
    pub win: MainWindow,
    pub cfg: RefCell<Config>,
    pub panels: RefCell<[Panel; 2]>,
    pub active: Cell<usize>,
    pub drives: RefCell<Vec<Drive>>,
    pub dialog: RefCell<Option<Dialog>>,
    pub dialogs: RefCell<VecDeque<Dialog>>,
    pub menu: RefCell<Menu>,
    pub generation: Cell<i32>,
    /// Letters typed in the panel.
    pub search: RefCell<String>,
    pub filter_open: [Cell<bool>; 2],
    pub page: [Cell<usize>; 2],
    pub column: [Cell<usize>; 2],
    /// How many thumbnails are in a line, and the lines that can be seen.
    pub grid: [Cell<(usize, usize)>; 2],
    pub quick: Cell<bool>,
    quick_file: RefCell<Option<Entry>>,
    quick_timer: Timer,
    /// When the file of the quick view was changed the last time.
    quick_since: Cell<Option<Instant>>,
    pane: RefCell<Option<Rc<Viewer>>>,
    /// Windows of the viewer, the editor and the tools.
    pub windows: RefCell<Vec<Rc<dyn Child>>>,
    pub icons: Icons,
    pub thumbs: Thumbs,
    /// The name of the workspace that was opened last, and the panels before it.
    pub workspace: RefCell<String>,
    pub before: RefCell<Option<Workspace>>,
    rows: RefCell<[Option<Rc<Rows>>; 2]>,
    free: RefCell<[Option<u64>; 2]>,
    list_generation: Cell<i32>,
    /// What the menu at the top of the screen shows (macOS).
    pub system_menu: RefCell<(String, Vec<bool>)>,
    ops: RefCell<Vec<Running>>,
    cards: Rc<VecModel<OpInfo>>,
    /// Searches without a window.
    pub searches: RefCell<Vec<Rc<crate::search::SearchTool>>>,
    pub search_cards: Rc<VecModel<SearchCard>>,
    timer: Timer,
    toast_timer: Timer,
    logins: RefCell<network::Logins>,
    slow_timer: Timer,
    show_loading: Cell<bool>,
    watcher: RefCell<Watcher>,
    /// The connections as they were shown the last time.
    pub statuses: RefCell<HashMap<String, ssh::Status>>,
    /// Copies of files of other computers.
    pub fetched: RefCell<Vec<crate::computers::Fetched>>,
    /// Those that were put into the clipboard as a text, and whether to move them.
    pub far_files: RefCell<(String, bool)>,
    /// Files of this window are being dragged.
    pub dragging: Cell<bool>,
    /// The room for the buttons above the panels, what is shown there and the
    /// commands that do not fit.
    pub tools_width: Cell<f32>,
    pub tools_state: RefCell<(String, f32)>,
    pub tools_rest: RefCell<Vec<String>>,
    /// Stops the download for the quick view.
    pub quick_stop: RefCell<Arc<AtomicBool>>,
}

/// A window besides the main one.
pub trait Child {
    fn close(&self);
    #[cfg_attr(not(feature = "script"), allow(dead_code))]
    fn window(&self) -> &slint::Window;
    /// The settings have changed.
    fn restyle(&self, app: &App);
}

type Finish = Box<dyn FnOnce(&Rc<App>)>;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    /// What has to be done after the work of other threads.
    static WAITING: RefCell<(u64, HashMap<u64, Finish>)> = RefCell::default();
}

/// How a language writes numbers and dates in documents.
fn locale(code: &str) -> Option<commander_office::Locale> {
    let t = commander_core::i18n::translation(code)?;
    let f = t.formats.clone();
    Some(commander_office::Locale {
        point: f.decimal,
        between: f.thousands,
        date: f.date,
        months: MONTHS.map(|m| t.tr(m)).to_vec(),
        months_after_day: f.months,
        short_months: f.short_months,
        days: f.days,
        short_days: f.short_days,
    })
}

/// Does something slow in another thread and the rest in the UI thread, where it
/// has to be called.
pub fn background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&Rc<App>, T) + 'static,
) {
    // What waits for the result may stay in this thread.
    let result = Arc::new(std::sync::Mutex::new(None));
    let r = result.clone();
    let finish = move |app: &Rc<App>| {
        if let Some(value) = r.lock().unwrap().take() {
            done(app, value);
        }
    };
    let id = WAITING.with(|w| {
        let mut w = w.borrow_mut();
        w.0 += 1;
        let id = w.0;
        w.1.insert(id, Box::new(finish));
        id
    });
    std::thread::spawn(move || {
        let value = work();
        *result.lock().unwrap() = Some(value);
        post(move |app| {
            let finish = WAITING.with(|w| w.borrow_mut().1.remove(&id));
            if let Some(f) = finish {
                f(app);
            }
        });
    });
}

/// Runs a closure in the UI thread; may be called from any thread.
pub fn post(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(app) = app {
            f(&app);
        }
    });
}

/// Runs a closure when the current event has been handled completely.
pub fn later(app: &Rc<App>, f: impl FnOnce(&Rc<App>) + 'static) {
    let app = Rc::downgrade(app);
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(app) = app.upgrade() {
            f(&app);
        }
    });
}

/// Every window has its own copy of the global theme.
#[macro_export]
macro_rules! dress {
    ($app:expr, $win:expr) => {{
        use slint::ComponentHandle as _;
        let weak = $win.as_weak();
        $win.global::<commander_ui::Keys>().on_other_layout(move |text, ctrl, alt, shift| {
            match (weak.upgrade(), $crate::commands::field_key(&text, ctrl, alt, shift)) {
                (Some(w), Some(key)) => {
                    let event = slint::platform::WindowEvent::KeyPressed { text: key.into() };
                    w.window().dispatch_event_with_result(event).is_ok()
                }
                _ => false,
            }
        });
        $win.global::<commander_ui::Keys>()
            .on_with_ctrl(|text, ctrl, alt| $crate::commands::with_ctrl(&text, ctrl, alt).into());
        let theme = $win.global::<commander_ui::Theme>();
        let cfg = $app.cfg.borrow();
        theme.set_font_size(cfg.settings.font_size);
        theme.set_font($crate::platform::ui_font().into());
        theme.set_mono($crate::platform::mono_font().into());
        theme.set_italic($crate::platform::italic_font().into());
        theme.set_mica($crate::platform::has_mica());
        theme.invoke_set_scheme(match cfg.settings.theme {
            commander_core::config::Theme::System => 0,
            commander_core::config::Theme::Light => 1,
            commander_core::config::Theme::Dark => 2,
        });
        $crate::app::style(
            &$win,
            |w| w.global::<commander_ui::Theme>().get_dark(),
            100,
            |w| w.global::<commander_ui::Theme>().set_mica(false),
        );
    }};
}

/// A window appears some time after `show`, and only then it can get its title bar
/// and backdrop. `opaque` is called if the system does not draw the backdrop:
/// otherwise the window would stay transparent. The theme of the system is not
/// known before the window exists, so `dark` is asked every time.
pub fn style<W: ComponentHandle + 'static>(win: &W, dark: fn(&W) -> bool, tries: u32, opaque: fn(&W)) {
    let styled = crate::platform::style_window(win.window(), dark(win));
    if styled.is_some() {
        crate::platform::take_keys(win.window());
        let weak = win.as_weak();
        crate::platform::keep_title(win.window(), move || weak.upgrade().map(|w| dark(&w)));
    }
    match styled {
        Some(true) => {}
        None if tries > 0 => {
            let win = win.as_weak();
            Timer::single_shot(Duration::from_millis(20), move || {
                if let Some(win) = win.upgrade() {
                    style(&win, dark, tries - 1, opaque);
                }
            });
        }
        _ => opaque(win),
    }
}

impl App {
    pub fn new(win: MainWindow, cfg: Config, start: [Option<PathBuf>; 2]) -> Rc<App> {
        let home = commander_core::vfs::resolve_input(Path::new("."), "~");
        let mut left = cfg.gui.left.clone();
        let mut right = cfg.gui.right.clone();
        for (saved, path) in [&mut left, &mut right].into_iter().zip(start) {
            if let Some(path) = path {
                *saved = Default::default();
                saved.tabs.push(SavedTab { path: vfs::given(path), ..Default::default() });
            }
        }
        let view = |v: Option<ViewMode>| v.unwrap_or(ViewMode::Columns);
        let panels = [
            Panel::restore(&left, view(cfg.gui.view_left), home.clone()),
            Panel::restore(&right, view(cfg.gui.view_right), home),
        ];
        let app = Rc::new(App {
            active: Cell::new(cfg.gui.active_right as usize),
            win,
            cfg: RefCell::new(cfg),
            panels: RefCell::new(panels),
            drives: Default::default(),
            dialog: Default::default(),
            dialogs: Default::default(),
            menu: Default::default(),
            generation: Default::default(),
            search: Default::default(),
            filter_open: Default::default(),
            page: [Cell::new(20), Cell::new(20)],
            column: [Cell::new(20), Cell::new(20)],
            grid: [Cell::new((4, 4)), Cell::new((4, 4))],
            quick: Default::default(),
            quick_file: Default::default(),
            icons: Default::default(),
            thumbs: Default::default(),
            workspace: Default::default(),
            before: Default::default(),
            quick_timer: Timer::default(),
            quick_since: Default::default(),
            pane: Default::default(),
            windows: Default::default(),
            rows: Default::default(),
            free: Default::default(),
            list_generation: Default::default(),
            system_menu: Default::default(),
            ops: Default::default(),
            cards: Rc::new(VecModel::default()),
            searches: Default::default(),
            search_cards: Rc::new(VecModel::default()),
            timer: Timer::default(),
            toast_timer: Timer::default(),
            logins: RefCell::default(),
            slow_timer: Timer::default(),
            show_loading: Default::default(),
            statuses: Default::default(),
            fetched: Default::default(),
            far_files: Default::default(),
            dragging: Default::default(),
            tools_width: Default::default(),
            tools_state: Default::default(),
            tools_rest: Default::default(),
            quick_stop: Default::default(),
            watcher: RefCell::new(Watcher::new(|dirs| {
                post(move |app| {
                    for side in 0..2 {
                        if app.with_tab(side, |t| t.watched().iter().any(|d| dirs.contains(d))) {
                            app.refresh(side);
                        }
                    }
                })
            })),
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
        for side in 0..2 {
            let rows = Rows::new(Rc::downgrade(&app), side, 0, 0);
            let model = ModelRc::from(rows.clone() as Rc<dyn Model<Data = FileRow>>);
            if side == 0 {
                app.win.set_left_rows(model);
            } else {
                app.win.set_right_rows(model);
            }
            app.rows.borrow_mut()[side] = Some(rows);
        }
        app.win.set_caption(format!("Commander {}", commander_version::VERSION).into());
        app.win.set_operations(ModelRc::from(app.cards.clone()));
        app.win.set_searches(ModelRc::from(app.search_cards.clone()));
        app
    }

    /// Breaks the reference cycles when the program ends.
    pub fn quit(self: &Rc<Self>) {
        self.save();
        for w in self.windows.take() {
            w.close();
        }
        self.searches.take();
        self.close_pane();
        for r in self.ops.borrow().iter() {
            r.op.cancel();
        }
        self.forget_fetched();
        let _ = self.win.hide();
        let _ = slint::quit_event_loop();
    }

    pub fn save(&self) {
        let mut cfg = self.cfg.borrow_mut();
        let panels = self.panels.borrow();
        // The console version may have been used meanwhile.
        let disk = Config::load();
        cfg.keep_up(&disk);
        cfg.tui = disk.tui;
        cfg.gui.left = panels[0].save();
        cfg.gui.right = panels[1].save();
        cfg.gui.view_left = Some(panels[0].view);
        cfg.gui.view_right = Some(panels[1].view);
        cfg.gui.active_right = self.active.get() == 1;
        cfg.gui.split = Some(self.win.get_split());
        let window = self.win.window();
        cfg.gui.maximized = window.is_maximized();
        if !cfg.gui.maximized && !window.is_minimized() && !window.is_fullscreen() {
            // The height without a title bar, whoever draws it.
            let mut size = window.size();
            size.height = size.height.saturating_sub(crate::title::extra(self));
            let size = size.to_logical(window.scale_factor());
            if size.width > 100.0 {
                cfg.gui.window = Some((size.width as u32, size.height as u32));
            }
        }
        if let Err(e) = cfg.save() {
            eprintln!("{}: {e}", Config::dir().display());
        }
    }

    /// Whether the window has its own title bar. In full screen there is none.
    pub fn sync_title(self: &Rc<Self>) {
        let on = self.cfg.borrow().settings.title_commands;
        crate::title::apply(self, on);
    }

    pub fn apply_settings(self: &Rc<Self>) {
        {
            let cfg = self.cfg.borrow();
            let set = &cfg.settings;
            let lang = commander_core::i18n::set_language(&set.language);
            commander_ui::translate_with(commander_core::i18n::find);
            commander_ui::east_asian_fonts(lang);
            commander_office::set_language(lang, commander_core::tr, locale);
            commander_core::threads::set(set.threads);
            format::set_dates(set.date_format);
            crate::history::keep(set.history_days);
            self.win.set_show_command_line(set.show_command_line);
            self.win.global::<Panels>().set_drag_moves(set.drag_moves.unwrap_or(false));
            self.win.set_show_function_keys(set.show_function_keys);
            self.win.set_show_drives(set.show_drive_bar);
            self.win.set_show_attributes(set.show_attributes);
            let panels = self.win.global::<Panels>();
            let side = set.icon_size.clamp(SMALLEST_ICON, LARGEST_ICON) as f32;
            if panels.get_icon_size() != side {
                panels.set_icon_size(side);
                panels.set_icons(panels.get_icons() + 1);
            }
            panels.set_thumb_size(thumb_side(set.thumb_size));
            panels.set_date_sample(format::date_sample().into());
            panels.set_size_sample(if set.size_format == SizeFormat::Bytes { "888 888 888 888" } else { "1023.9 M" }.into());
            self.win.set_show_hidden(set.show_hidden);
        }
        self.sync_home();
        dress!(self, self.win);
        self.sync_title();
        let menus = crate::commands::MENUS.iter().map(|m| tr(m.0).into()).collect::<Vec<SharedString>>();
        self.win.set_menus(ModelRc::new(VecModel::from(menus)));
        self.sync_names();
        self.rearrange();
        for w in self.windows.borrow().iter() {
            w.restyle(self);
        }
        let pane = self.pane.borrow().clone();
        if let Some(pane) = pane {
            pane.restyle(self);
        }
    }

    /// Filters and sorts both panels again.
    pub fn rearrange(self: &Rc<Self>) {
        {
            let cfg = self.cfg.borrow();
            for p in self.panels.borrow_mut().iter_mut() {
                for t in &mut p.tabs {
                    t.arrange(&cfg.settings);
                }
            }
        }
        self.sync(0);
        self.sync(1);
    }

    pub fn with_tab<T>(&self, side: usize, f: impl FnOnce(&Tab) -> T) -> T {
        f(self.panels.borrow()[side].tab())
    }

    pub fn with_tab_mut<T>(&self, side: usize, f: impl FnOnce(&mut Tab) -> T) -> T {
        f(self.panels.borrow_mut()[side].tab_mut())
    }

    pub fn location(&self, side: usize) -> Location {
        self.with_tab(side, |t| t.location.clone())
    }

    pub fn work_dir(&self) -> PathBuf {
        self.with_tab(self.active.get(), |t| t.location.work_dir())
    }

    // ------------------------------------------------------------ Display

    /// Everything about one panel.
    pub fn sync(self: &Rc<Self>, side: usize) {
        self.sync_tabs(side);
        self.sync_rows(side);
        self.sync_state(side);
        self.sync_drives(side);
        self.sync_cursor(side);
    }

    fn sync_tabs(&self, side: usize) {
        let tabs: Vec<TabInfo> = {
            let panels = self.panels.borrow();
            let p = &panels[side];
            let shown = if p.tabbed { &p.tabs[..] } else { &[] };
            let tab = |t: &Tab| TabInfo { title: t.location.title().into(), locked: t.locked, tree: t.is_tree() };
            shown.iter().map(tab).collect()
        };
        let old = if side == 0 { self.win.get_left_tabs() } else { self.win.get_right_tabs() };
        if old.iter().eq(tabs.iter().cloned()) {
            return;
        }
        let tabs = ModelRc::new(VecModel::from(tabs));
        if side == 0 { self.win.set_left_tabs(tabs) } else { self.win.set_right_tabs(tabs) }
    }

    /// How the files of a panel are shown.
    pub fn look(&self, side: usize) -> Look {
        let panels = self.panels.borrow();
        match panels[side].view {
            _ if panels[side].tab().is_tree() => Look::Tree,
            ViewMode::Columns => Look::Columns,
            ViewMode::Brief => Look::Brief(self.column[side].get()),
            ViewMode::Thumbs => Look::Thumbs(self.grid[side].get().0),
        }
    }

    fn sync_rows(self: &Rc<Self>, side: usize) {
        let count = self.with_tab(side, |t| t.rows.len());
        let rows = self.rows.borrow()[side].clone();
        if let Some(r) = rows {
            r.update(count);
        }
        let look = self.look(side);
        if let Look::Brief(n) | Look::Thumbs(n) = look {
            let model = ModelRc::new(VecModel::from(brief_columns(self, side, count, n)));
            if side == 0 { self.win.set_left_brief(model) } else { self.win.set_right_brief(model) }
        }
        if let Look::Brief(_) = look {
            self.sync_widest(side);
        }
    }

    fn sync_widest(&self, side: usize) {
        let (length, whole) = {
            let set = &self.cfg.borrow().settings;
            (set.brief_name_length, set.brief_whole_names)
        };
        let widest: Vec<SharedString> = self.with_tab(side, |t| {
            let shown = t.rows.iter().map(|&i| &t.entries[i]).filter(|e| !e.is_parent());
            let names: Vec<&str> = shown.map(|e| e.name.as_str()).collect();
            widest_names(&names, length, whole).into_iter().map(Into::into).collect()
        });
        let widest = ModelRc::new(VecModel::from(widest));
        if side == 0 { self.win.set_left_widest(widest) } else { self.win.set_right_widest(widest) }
    }

    /// The marks of the files have changed, but not the list.
    pub fn sync_marks(self: &Rc<Self>, side: usize) {
        self.sync_rows(side);
        self.sync_state(side);
    }

    pub fn sync_cursor(self: &Rc<Self>, side: usize) {
        let cursor = self.with_tab(side, |t| t.cursor) as i32;
        if side == 0 { self.win.set_left_cursor(cursor) } else { self.win.set_right_cursor(cursor) }
        if self.quick.get() && side == self.active.get() {
            self.update_quick_view();
        }
    }

    /// Scrolls to the cursor after the contents were replaced.
    pub fn bump(&self) {
        self.list_generation.set(self.list_generation.get() + 1);
    }

    pub fn sync_state(self: &Rc<Self>, side: usize) {
        let look = self.look(side);
        if look == Look::Tree {
            // The cursor tells the folder of the tab.
            self.with_tab_mut(side, |t| t.settle());
            self.sync_tabs(side);
        }
        let state = {
            let cfg = self.cfg.borrow();
            let set = &cfg.settings;
            let panels = self.panels.borrow();
            let p = &panels[side];
            let tab = p.tab();
            let t = tab.totals();
            let (dirs, files) = (tr("Folders"), tr("Files"));
            let unseen = match tab.unseen() {
                0 => String::new(),
                n => format!(", {}: {n}", tr("not shown")),
            };
            let only = if tab.only_marked { format!("{}  ·  ", tr("Only the selected files are shown")) } else { String::new() };
            let status = if look == Look::Tree {
                format!("{dirs}: {}", t.dirs)
            } else if tab.has_selection() {
                format!(
                    "{only}{}: {files} {} / {}, {dirs} {} / {}, {} / {}{unseen}",
                    tr("Selected"),
                    t.sel_files,
                    t.files,
                    t.sel_dirs,
                    t.dirs,
                    set.size(t.sel_size),
                    set.size(t.size)
                )
            } else {
                format!("{only}{files}: {}, {dirs}: {}, {}{unseen}", t.files, t.dirs, set.size(t.size))
            };
            let facts = tab.current().map(|e| crate::facts::of(e, &tab.location, |n| set.size(n)));
            let missing = tab.missing();
            let lost = missing.is_some();
            let empty = if let Some(text) = missing {
                text
            } else if tab.is_loading() && !tab.is_loaded() {
                String::new()
            } else if look != Look::Tree && tab.rows.iter().all(|&i| tab.entries[i].is_parent()) {
                let hidden = tab.entries.iter().any(|e| !e.is_parent());
                if hidden && tab.is_filtered() {
                    tr("Nothing matches the filter")
                } else if hidden {
                    tr("All files here are hidden")
                } else {
                    tr("The folder is empty")
                }
            } else {
                String::new()
            };
            let total = self.drive_of(&tab.location.work_dir()).map(|d| d.total);
            let free = match (self.free.borrow()[side], total) {
                (Some(f), Some(t)) if t > 0 => {
                    format!("{} {} / {}", tr("Free:"), format::human(f), format::human(t))
                }
                (Some(f), _) => format!("{} {}", tr("Free:"), format::human(f)),
                _ => String::new(),
            };
            PanelState {
                active: side == self.active.get(),
                active_tab: p.active as i32,
                path: tab.location.display().into(),
                crumbs: ModelRc::new(VecModel::from(
                    crumbs(&tab.location).into_iter().map(|c| c.0.into()).collect::<Vec<SharedString>>(),
                )),
                can_back: tab.can_travel(-1),
                can_forward: tab.can_travel(1),
                sort_key: tab.sort.key as i32,
                sort_desc: tab.sort.desc,
                brief: matches!(look, Look::Brief(_)),
                thumbs: matches!(look, Look::Thumbs(_)),
                tree: look == Look::Tree,
                loading: tab.is_loading() && self.show_loading.get(),
                empty: empty.into(),
                lost,
                status: status.into(),
                facts: facts.unwrap_or_default(),
                free: free.into(),
                filter: tab.filter.as_str().into(),
                filter_open: self.filter_open[side].get(),
                filtered: tab.is_filtered(),
                kind: tab.kind.map(|k| k.title()).unwrap_or_default().into(),
                only_marked: tab.only_marked,
                can_mark: tab.has_selection(),
                search: if side == self.active.get() {
                    self.search.borrow().as_str().into()
                } else {
                    SharedString::new()
                },
                generation: self.list_generation.get(),
            }
        };
        if side == self.active.get() {
            self.win.set_flat(self.with_tab(side, |t| t.flat));
            self.win.set_prompt(format!("{}>", fs::show(&self.work_dir())).into());
        }
        if side == 0 { self.win.set_left(state) } else { self.win.set_right(state) }
        self.sync_system_menu();
        self.sync_tools();
    }

    pub fn drive_of(&self, path: &Path) -> Option<Drive> {
        let drives = self.drives.borrow();
        let best = drives
            .iter()
            .filter(|d| d.kind != DriveKind::Home && d.has(path))
            .max_by_key(|d| d.path.as_os_str().len());
        best.cloned()
    }

    pub fn sync_drives(&self, side: usize) {
        let here = self.drive_of(&self.location(side).work_dir()).map(|d| d.path);
        let list: Vec<DriveInfo> = self
            .drives
            .borrow()
            .iter()
            .map(|d| DriveInfo {
                label: d.label.as_str().into(),
                tip: match self.key_of("ChangeDirToHome") {
                    key if d.kind == DriveKind::Home && !key.is_empty() => format!("{} ({key})", drive_tip(d)),
                    _ => drive_tip(d),
                }.into(),
                active: here.as_ref() == Some(&d.path),
                sign: drive_sign(d).into(),
            })
            .collect();
        let model = ModelRc::new(VecModel::from(list));
        if side == 0 { self.win.set_left_drives(model) } else { self.win.set_right_drives(model) }
    }

    /// Shows the folder of the user among the drives as the settings want it.
    fn sync_home(&self) {
        let old = self.drives.borrow().clone();
        // Nothing is known yet.
        if old.is_empty() {
            return;
        }
        let new = drives::with_home(old.clone(), self.cfg.borrow().settings.show_home);
        if new != old {
            *self.drives.borrow_mut() = new;
            (0..2).for_each(|side| self.sync_drives(side));
        }
    }

    /// Asks the system for the drives; a sleeping network drive may take long.
    pub fn load_drives(&self) {
        std::thread::spawn(|| {
            let list = commander_core::drives::list();
            post(move |app| {
                let list = drives::with_computers(list, &app.cfg.borrow().servers);
                let list = drives::with_home(list, app.cfg.borrow().settings.show_home);
                if *app.drives.borrow() == list {
                    return;
                }
                let gone = |side| app.drive_of(&app.location(side).work_dir()).filter(|d| d.is_gone(&list));
                let gone = [gone(0), gone(1)];
                // A missing folder may be there now.
                let new = |d: &&Drive| !app.drives.borrow().contains(d);
                let back = |side| app.with_tab(side, |t| t.problem().is_some() && list.iter().filter(new).any(|d| d.has(&t.location.work_dir())));
                let back = [back(0), back(1)];
                *app.drives.borrow_mut() = list;
                for side in (0..2).filter(|&s| back[s]) {
                    app.refresh(side);
                }
                for (side, gone) in gone.into_iter().enumerate() {
                    app.sync_drives(side);
                    app.sync_state(side);
                    if let Some(d) = gone {
                        app.toast(format!("{}: {}", d.label, tr("The drive has been disconnected")));
                        let home = vfs::resolve_input(Path::new("."), "~");
                        app.go(side, Location::Local(home), None);
                    }
                }
            });
        });
    }

    pub fn activate(self: &Rc<Self>, side: usize) {
        if self.active.get() == side {
            return;
        }
        self.search.borrow_mut().clear();
        self.active.set(side);
        self.sync_state(0);
        self.sync_state(1);
        self.win.set_quick_side(1 - side as i32);
        if self.quick.get() {
            self.update_quick_view();
        }
    }

    pub fn toast(self: &Rc<Self>, text: impl Into<SharedString>) {
        self.win.set_toast(text.into());
        let app = Rc::downgrade(self);
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(3), move || {
            if let Some(app) = app.upgrade() {
                app.win.set_toast(SharedString::new());
            }
        });
    }

    // ------------------------------------------------------------ Navigation

    pub fn start_load(self: &Rc<Self>, side: usize, load: Load) {
        std::thread::spawn(move || {
            let dir = load.location.work_dir();
            let loaded = load.run();
            let free = fsutil::free_space(&dir);
            post(move |app| app.finish_load(side, loaded, free));
        });
        // Fast directories must not flash a spinner.
        let app = Rc::downgrade(self);
        self.slow_timer.start(TimerMode::SingleShot, Duration::from_millis(250), move || {
            if let Some(app) = app.upgrade() {
                app.show_loading.set(true);
                app.sync_state(0);
                app.sync_state(1);
            }
        });
    }

    fn finish_load(self: &Rc<Self>, side: usize, loaded: Loaded, free: Option<u64>) {
        let id = loaded.id();
        let near = loaded.near();
        let (result, target, active, moved) = {
            let cfg = self.cfg.borrow();
            let mut panels = self.panels.borrow_mut();
            let p = &mut panels[side];
            let active = p.active;
            let Some(i) = p.tabs.iter().position(|t| t.owns(id)) else { return };
            let target = loaded.location().clone();
            let moved = !p.tabs[i].is_loaded() || p.tabs[i].location != target;
            (p.tabs[i].finish(loaded, &cfg.settings), target, i == active, moved)
        };
        let busy = self.panels.borrow().iter().any(|p| p.tabs.iter().any(|t| t.is_loading()));
        if !busy {
            self.slow_timer.stop();
            self.show_loading.set(false);
        }
        match result {
            Ok(_) => {
                self.logins.borrow_mut().done();
                if moved {
                    self.thumbs.cancel();
                    let panels = self.win.global::<Panels>();
                    panels.set_icons(panels.get_icons() + 1);
                }
                let trouble = self.with_tab_mut(side, |t| t.trouble());
                if let Some(text) = trouble {
                    self.toast(text);
                }
                if active {
                    self.free.borrow_mut()[side] = free;
                    if let Some(dir) = target.local().filter(|_| moved) {
                        self.cfg.borrow_mut().remember_dir(dir);
                    }
                    self.bump();
                    if let Location::Archive { file, .. } = &target {
                        self.told_about_names(file);
                    }
                    // Windows shows the others only in a private network.
                    let place = target.local().and_then(network::place);
                    if moved && place == Some(network::Place::Everything) && self.with_tab(side, |t| t.entries.len() < 2) {
                        self.toast(tr("Windows shows no other computers here. The address can be typed in the path: \\\\computer"));
                    }
                }
            }
            Err(e) => {
                if active && self.location(side) == target {
                    self.free.borrow_mut()[side] = free;
                }
                self.load_failed(side, target, e, near);
            }
        }
        self.sync(side);
        self.watch();
    }

    fn load_failed(self: &Rc<Self>, side: usize, target: Location, e: std::io::Error, near: Option<Location>) {
        if archive::needs_password(&e) {
            let Location::Archive { file, .. } = &target else { return };
            // It may be an archive inside of the one that is shown.
            let file = archive::locked(&e).unwrap_or(file).to_path_buf();
            return Dialog::new(tr("Password required"))
                .message(archive::password_request(&file))
                .password(&tr("Password"))
                .buttons(&["OK", "Cancel"])
                .accept(self, move |app, r| {
                    archive::set_password(&file, &r.text(0));
                    app.go(side, target, None);
                });
        }
        // The directory has disappeared or was never there: go up to the
        // nearest one that exists.
        let (same, loaded) = self.with_tab(side, |t| (t.location == target, t.is_loaded()));
        let dir = target.work_dir();
        if let Some(problem) = ssh::problem(&e).cloned() {
            // Only somebody who wants to go there is asked for a password.
            if same && !loaded {
                return self.with_tab_mut(side, |t| t.lose(commander_core::ops::describe(&e)));
            }
            if same {
                return self.toast(format!("{}: {}", fs::computer(&dir).unwrap_or_default(), fs::explain(&problem)));
            }
            return self.no_connection(side, target, problem);
        }
        if !same && self.logins.borrow_mut().wanted(&dir, &e) {
            let window = crate::platform::handle(self.win.window());
            return background(move || network::login(&dir, window), move |app, res| match res {
                Ok(true) => app.go(side, target, None),
                Ok(false) => app.logins.borrow_mut().done(),
                Err(e) => app.io_error(Path::new(&target.display()), &e),
            });
        }
        if same && !loaded {
            // The place of the tab, which may come back. Files must not go to another
            // folder only because that one is there.
            self.with_tab_mut(side, |t| t.lose(commander_core::ops::describe(&e)));
            return;
        }
        if fs::is_remote(&dir) {
            // Nobody has looked whether it exists; it may be a file.
            self.toast(format!("{}\n{}", target.display(), commander_core::ops::describe(&e)));
            return match target.parent() {
                Some((up, name)) => self.go(side, up, Some(name)),
                None => {}
            };
        }
        if !same && drives::is_network(&dir) {
            if let Some((up, name)) = vfs::above(&target, near) {
                if e.kind() != std::io::ErrorKind::NotADirectory {
                    self.toast(format!("{}\n{}", target.display(), commander_core::ops::describe(&e)));
                }
                return self.go(side, up, name);
            }
        } else if let Some(near) = near.filter(|_| same || !loaded) {
            if same && !dir.starts_with(near.work_dir()) {
                // Not only the folder, but the whole drive.
                self.with_tab_mut(side, |t| t.lose(commander_core::ops::describe(&e)));
                return;
            }
            if near != target {
                if same {
                    self.toast(format!("{}\n{}", tr("The folder no longer exists"), target.display()));
                }
                return self.go(side, near, None);
            }
        }
        self.io_error(Path::new(&target.display()), &e);
    }

    /// Watches the directories that are visible now.
    fn watch(&self) {
        /// Nobody opens more branches of a tree than this and looks at all of them.
        const MOST: usize = 64;
        let dirs: Vec<PathBuf> = (0..2).flat_map(|s| self.with_tab(s, |t| t.watched())).take(MOST).collect();
        let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        self.watcher.borrow_mut().set(&dirs);
    }

    pub fn go(self: &Rc<Self>, side: usize, location: Location, focus: Option<String>) {
        self.search.borrow_mut().clear();
        let load = {
            let mut panels = self.panels.borrow_mut();
            let p = &mut panels[side];
            if p.tab().locked && p.tab().location != location {
                p.open_tab(location.clone());
            }
            p.tab_mut().begin(location, focus)
        };
        self.start_load(side, load);
    }

    pub fn refresh(self: &Rc<Self>, side: usize) {
        let load = self.with_tab_mut(side, |t| t.refresh());
        self.start_load(side, load);
    }

    /// The user wants to see the folder again, also after a lost connection.
    pub fn try_again(self: &Rc<Self>, side: usize) {
        ssh::try_again();
        if !(self.with_tab(side, |t| t.problem().is_some()) && self.connect_again(side)) {
            self.refresh(side);
        }
    }

    pub fn go_parent(self: &Rc<Self>, side: usize) {
        self.search.borrow_mut().clear();
        if self.with_tab(side, |t| t.problem().is_some()) {
            let from = self.location(side);
            return background(move || vfs::way_out(&from), move |app, near| app.go(side, near, None));
        }
        if self.look(side) == Look::Tree {
            self.with_tab_mut(side, |t| t.climb());
            self.bump();
            self.sync_state(side);
            return self.sync_cursor(side);
        }
        if let Some((up, name)) = self.location(side).parent() {
            self.go(side, up, Some(name));
        }
    }

    pub fn travel(self: &Rc<Self>, side: usize, step: isize) {
        if let Some(load) = self.with_tab_mut(side, |t| t.travel(step)) {
            self.start_load(side, load);
        }
    }

    /// Shows the active tab, reading it if that has not happened yet.
    pub fn show_tab(self: &Rc<Self>, side: usize) {
        self.search.borrow_mut().clear();
        self.bump();
        self.sync(side);
        // It may also have become outdated while it was not visible.
        self.refresh(side);
    }

    /// Enter or a double click.
    pub fn open_row(self: &Rc<Self>, side: usize, row: usize) {
        if self.with_tab(side, |t| t.problem().is_some()) {
            return self.try_again(side);
        }
        let (location, entry) = {
            let panels = self.panels.borrow();
            let t = panels[side].tab();
            let Some(e) = t.row(row) else { return };
            (t.location.clone(), e.clone())
        };
        if self.look(side) == Look::Tree {
            return self.open_chosen(side);
        }
        if entry.is_parent() {
            return self.go_parent(side);
        }
        match location {
            Location::Archive { file, .. } => {
                // An archive in an archive is opened in the same way.
                if entry.is_dir() || archive::is_archive(&entry.path) {
                    let inner = entry.path.to_string_lossy().replace('\\', "/");
                    return self.go(side, Location::Archive { file, inner }, None);
                }
                self.unpack_temporarily(side, entry.path.clone(), |app, path| app.launch(&path));
            }
            _ if entry.is_dir() => self.go(side, Location::Local(entry.path), None),
            _ if archive::is_archive(&entry.path) => {
                self.go(side, Location::Archive { file: entry.path, inner: String::new() }, None)
            }
            _ => self.with_file(&entry, |app, path| app.launch(&path)),
        }
    }

    /// The files of the folder that is chosen in the tree appear in the other panel.
    fn open_chosen(self: &Rc<Self>, side: usize) {
        self.with_tab_mut(side, |t| t.commit());
        self.sync_state(side);
        if self.quick.get() {
            self.toggle_quick_view();
        }
        self.go(1 - side, self.location(side), None);
    }

    /// The arrow before a folder of the tree: opens its branch or closes it.
    pub fn turn_branch(self: &Rc<Self>, side: usize, row: usize) {
        let open = self.with_tab(side, |t| t.node(row).is_some_and(|n| n.branch == Branch::Open));
        self.branch(side, row, !open);
    }

    /// Opens or closes a branch; the arrow keys go on from there.
    pub fn branch(self: &Rc<Self>, side: usize, row: usize, open: bool) {
        if open {
            if let Some(load) = self.with_tab_mut(side, |t| t.deeper(row)) {
                self.start_load(side, load);
            }
            self.sync_state(side);
        } else {
            {
                let cfg = self.cfg.borrow();
                self.with_tab_mut(side, |t| t.back(row, &cfg.settings));
            }
            self.sync(side);
            self.watch();
        }
        self.bump();
        self.sync_state(side);
        self.sync_cursor(side);
    }

    pub fn launch(self: &Rc<Self>, path: &Path) {
        if let Err(e) = fsutil::open_default(path) {
            self.io_error(path, &e);
        }
    }

    /// Extracts one file of the shown archive to look at it.
    pub fn unpack_temporarily(
        self: &Rc<Self>,
        side: usize,
        inner: PathBuf,
        then: impl FnOnce(&Rc<App>, PathBuf) + 'static,
    ) {
        if let Location::Archive { file, inner: base } = self.location(side) {
            self.unpack_from(file, base, inner, then);
        }
    }

    pub fn unpack_from(
        self: &Rc<Self>,
        file: PathBuf,
        base: String,
        inner: PathBuf,
        then: impl FnOnce(&Rc<App>, PathBuf) + 'static,
    ) {
        let dest = match fsutil::temp_dir() {
            Ok(d) => d,
            Err(e) => return self.error(commander_core::ops::describe(&e)),
        };
        let pick = inner.to_string_lossy().replace('\\', "/");
        let name = pick.rsplit('/').next().unwrap_or_default().to_string();
        // Some names are not possible on the disk.
        let result = dest.join(archive::safe_path(&name).unwrap_or_else(|| name.into()));
        let origin = (file.clone(), pick.clone());
        let job = Job::Extract {
            file,
            base,
            picks: vec![pick],
            dest,
            exists: Exists::Overwrite,
            moving: false,
        };
        self.run_op(Op::spawn(job), Some(Box::new(move |app, p| {
            if !p.cancelled && result.exists() {
                crate::packed::track(origin.0, origin.1, result.clone());
                then(app, result);
            }
        })));
    }

    // ------------------------------------------------------------ Operations

    pub fn start_job(self: &Rc<Self>, job: Job, queue: bool) {
        self.run_op(if queue { Op::enqueue(job) } else { Op::spawn(job) }, None);
    }

    pub fn run_op(self: &Rc<Self>, op: Op, after: Option<After>) {
        self.ops.borrow_mut().push(Running { op, after, asking: false });
        let app = Rc::downgrade(self);
        if !self.timer.running() {
            self.timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
                if let Some(app) = app.upgrade() {
                    app.poll_ops();
                }
            });
        }
    }

    pub fn has_ops(&self) -> bool {
        !self.ops.borrow().is_empty()
    }

    fn poll_ops(self: &Rc<Self>) {
        let mut finished = Vec::new();
        let mut cards = Vec::new();
        let mut question = None;
        {
            let mut ops = self.ops.borrow_mut();
            let mut i = 0;
            while i < ops.len() {
                let p = ops[i].op.snapshot();
                if p.phase == Phase::Finished {
                    finished.push((ops.remove(i), p));
                    continue;
                }
                if let (Some(q), false, None) = (&p.question, ops[i].asking, &question) {
                    if self.dialog.borrow().is_none() {
                        ops[i].asking = true;
                        question = Some((ops[i].op.clone(), q.clone()));
                    }
                }
                // Quick operations must not flash. The hidden ones are always
                // the last ones, so indices of cards and operations agree.
                if ops[i].op.started.elapsed() > Duration::from_millis(300) {
                    cards.push(card(&ops[i].op, &p));
                }
                i += 1;
            }
            if ops.is_empty() {
                self.timer.stop();
            }
        }
        for (i, c) in cards.iter().enumerate() {
            if i < self.cards.row_count() {
                self.cards.set_row_data(i, c.clone());
            } else {
                self.cards.push(c.clone());
            }
        }
        while self.cards.row_count() > cards.len() {
            self.cards.remove(self.cards.row_count() - 1);
        }
        if let Some((op, q)) = question {
            self.ask(op, q);
        }
        for (r, p) in finished {
            self.op_finished(r, p);
        }
    }

    fn ask(self: &Rc<Self>, op: Op, q: commander_core::ops::Question) {
        let sides = q.sides();
        // Three buttons in a row need more room than two.
        let width = if sides.is_some() { 700.0 } else { 560.0 };
        let mut d = Dialog::new(q.title()).message(if sides.is_some() { q.comment() } else { q.text() }).width(width);
        d.sides = sides.into_iter().flatten().collect();
        d.buttons = q.buttons().into_iter().map(|b| b.0).collect();
        let input = q.input();
        if let Some(text) = &input {
            let password = matches!(q, commander_core::ops::Question::Password { .. });
            d = if password { d.password(&q.label()) } else { d.text(&q.label(), text.as_str()) };
        }
        d.show(self, move |app, r| {
            let typed = input.is_some().then(|| r.text(0));
            let answer = q.decide(r.button, typed.as_deref());
            op.answer(answer);
            for r in app.ops.borrow_mut().iter_mut().filter(|r| r.op.id == op.id) {
                r.asking = false;
            }
        });
    }

    fn op_finished(self: &Rc<Self>, r: Running, p: Progress) {
        if !p.cancelled && p.errors.is_empty() {
            for side in 0..2 {
                self.with_tab_mut(side, |t| t.unselect(&r.op.sources));
            }
        }
        if !p.sizes.is_empty() {
            for side in 0..2 {
                self.with_tab_mut(side, |t| t.set_dir_sizes(&p.sizes));
                self.sync_marks(side);
            }
        } else {
            self.refresh(0);
            self.refresh(1);
        }
        if let Some(after) = r.after {
            after(self, &p);
        }
        if !p.errors.is_empty() {
            Dialog::new(format!("{}: {}", r.op.title, tr("finished with errors")))
                .report(p.errors.join("\n"))
                .buttons(&["OK"])
                .show(self, |_, _| {});
        }
        let report: Vec<String> = p.report.iter().chain(&p.notes).cloned().collect();
        if !report.is_empty() {
            Dialog::new(p.outcome(&r.op.title))
                .report(report.join("\n"))
                .buttons(&["OK"])
                .show(self, |_, _| {});
        } else if p.errors.is_empty() && !p.cancelled && r.op.started.elapsed().as_secs() >= 3 {
            self.toast(format!("{}: {}", r.op.title, tr("done")));
        }
        self.load_drives();
    }

    // ------------------------------------------------------------ Quick view

    pub fn update_quick_view(self: &Rc<Self>) {
        let side = self.active.get();
        self.win.set_quick_side(1 - side as i32);
        let entry = self.with_tab(side, |t| {
            t.current().filter(|_| !t.location.is_archive()).cloned()
        });
        let key = |e: &Option<Entry>| e.as_ref().map(|e| (e.path.clone(), e.size, e.modified));
        if key(&self.quick_file.borrow()) == key(&entry) && self.win.get_quick_open() {
            return;
        }
        *self.quick_file.borrow_mut() = entry;
        // While a key is held down in the list, files are not opened.
        let last = self.quick_since.replace(Some(Instant::now()));
        if last.is_none_or(|t| t.elapsed() > Duration::from_millis(200)) {
            self.quick_timer.stop();
            return self.show_quick_file();
        }
        let app = Rc::downgrade(self);
        self.quick_timer.start(TimerMode::SingleShot, Duration::from_millis(120), move || {
            if let Some(app) = app.upgrade() {
                app.show_quick_file();
            }
        });
    }

    pub fn show_quick_file(self: &Rc<Self>) {
        let entry = self.quick_file.borrow().clone();
        let empty = match entry.as_ref().filter(|e| !e.is_dir()) {
            None => tr("Nothing to show"),
            Some(e) => match self.quick_copy(e).and_then(|path| {
                commander_core::view::FileView::open(&path).map_err(|e| commander_core::ops::describe(&e))
            }) {
                Ok(file) => {
                    // A file that was changed stays at the same place.
                    let old = self.pane.borrow().clone().filter(|p| p.path() == file.path);
                    let place = old.map(|p| p.place());
                    self.close_pane();
                    let pane = Viewer::open_pane(self, file, &e.name);
                    if let Some(at) = place {
                        pane.go_to(at);
                    }
                    *self.pane.borrow_mut() = Some(pane);
                    return self.win.set_quick_open(true);
                }
                Err(text) => text,
            },
        };
        self.quick_message(&entry.map(|e| e.name).unwrap_or_default(), &empty);
    }

    /// A text instead of a file in the quick view.
    pub fn quick_message(self: &Rc<Self>, title: &str, text: &str) {
        self.close_pane();
        let view = self.win.global::<View>();
        view.set_title(title.into());
        view.set_empty(text.into());
        self.win.set_quick_open(true);
    }

    fn close_pane(&self) {
        let pane = self.pane.borrow_mut().take();
        if let Some(pane) = pane {
            pane.close();
        }
    }

    pub fn toggle_quick_view(self: &Rc<Self>) {
        let on = !self.quick.get();
        self.quick.set(on);
        *self.quick_file.borrow_mut() = None;
        self.quick_since.set(None);
        if on {
            self.update_quick_view();
        } else {
            self.quick_timer.stop();
            self.close_pane();
            self.win.set_quick_open(false);
            self.win.global::<View>().set_finding(false);
            self.win.invoke_focus_list();
        }
    }

    // ------------------------------------------------------------ Callbacks

    pub fn connect(self: &Rc<Self>) {
        self.connect_dialogs();
        self.connect_palette();
        self.show_computers();
        ssh::listen(|name, status| {
            let name = name.to_string();
            post(move |app| app.computer_changed(&name, status));
        });
        phone::listen(|| {
            post(|app| {
                app.sync_drives(0);
                app.sync_drives(1);
            });
        });
        let win = &self.win;
        macro_rules! on {
            ($obj:expr, $name:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                $obj.$name(move |$($arg),*| {
                    let $app = weak.upgrade().unwrap();
                    let $app = &$app;
                    // The binding ends the temporaries before `app` goes.
                    #[allow(clippy::let_unit_value)]
                    let result = $body;
                    result
                });
            }};
        }
        let panels = win.global::<Panels>();
        on!(panels, on_activate, |app, side| app.activate(side as usize));
        on!(panels, on_icon, |app, key, _turn| {
            let side = app.cfg.borrow().settings.icon_size.clamp(SMALLEST_ICON, LARGEST_ICON);
            app.icons.get(&key, app.win.window().scale_factor(), side as f32)
        });
        on!(panels, on_picture, |app, thumb, key, _turn| {
            let scale = app.win.window().scale_factor();
            let side = thumb_side(app.cfg.borrow().settings.thumb_size);
            match app.thumbs.get(&thumb, (side * scale).round() as u32) {
                // Small pictures keep their size.
                Some((image, width, height)) => FileIcon { image, side: (width.max(height) as f32 / scale).min(side) },
                None => app.icons.get(&key, scale, (side * 0.6).min(96.0).round()),
            }
        });
        on!(panels, on_branch, |app, side, row| {
            app.activate(side as usize);
            app.win.invoke_focus_list();
            later(app, move |app| app.turn_branch(side as usize, row as usize));
        });
        on!(panels, on_grid_size, |app, side, files, lines| {
            let (old, _) = app.grid[side as usize].replace((files.max(1) as usize, lines.max(1) as usize));
            if old != files.max(1) as usize {
                later(app, move |app| app.sync(side as usize));
            }
        });
        on!(panels, on_focus_list, |app| app.win.invoke_focus_list());
        on!(panels, on_click, |app, side, row, ctrl, shift| {
            app.click(side as usize, row as usize, ctrl, shift)
        });
        on!(panels, on_open, |app, side, row| app.open_row(side as usize, row as usize));
        on!(panels, on_sort, |app, side, key| {
            use commander_core::sort::SortKey::*;
            app.sort(side as usize, [Name, Ext, Size, Date, Attr][key as usize])
        });
        on!(panels, on_command, |app, side, name| {
            app.activate(side as usize);
            app.command(&name);
        });
        on!(panels, on_tab, |app, side, i| {
            let side = side as usize;
            app.activate(side);
            app.win.invoke_focus_list();
            app.panels.borrow_mut()[side].active = i as usize;
            app.show_tab(side);
        });
        on!(panels, on_close_tab, |app, side, i| {
            app.panels.borrow_mut()[side as usize].close_tab(i as usize);
            app.show_tab(side as usize);
        });
        on!(panels, on_tab_menu, |app, side, i, x, y| {
            app.activate(side as usize);
            app.panels.borrow_mut()[side as usize].active = i as usize;
            app.show_tab(side as usize);
            app.command_menu(&["NewTab", "CloseTab", "CloseOtherTabs", "-", "LockTab"], x, y);
        });
        on!(panels, on_context, |app, side, row, x, y, other| {
            app.activate(side as usize);
            if row >= 0 {
                let beside = app.with_tab_mut(side as usize, |t| {
                    t.cursor = row as usize;
                    t.has_selection() && !t.current().is_some_and(|e| e.selected)
                });
                app.sync_cursor(side as usize);
                // The menu is about the file under the mouse and not about a group
                // somewhere else.
                if beside {
                    app.mark(|t| t.select_all(false));
                } else {
                    app.sync_state(side as usize);
                }
            }
            app.context_menu(row >= 0, x, y, other);
        });
        on!(panels, on_drive, |app, side, i| {
            app.activate(side as usize);
            app.go_drive(side as usize, i as usize);
            app.win.invoke_focus_list();
        });
        on!(panels, on_drive_menu, |app, side, i, x, y| app.drive_menu(side as usize, i as usize, x, y));
        on!(panels, on_crumb, |app, side, i| {
            let side = side as usize;
            app.activate(side);
            app.win.invoke_focus_list();
            let mut list = crumbs(&app.location(side));
            let from = list.get(i as usize + 1).map(|c| c.0.clone());
            if (i as usize) < list.len() {
                app.go(side, list.swap_remove(i as usize).1, from);
            }
        });
        on!(panels, on_path_entered, |app, side, text| {
            app.activate(side as usize);
            app.go_typed(side as usize, &text);
        });
        on!(panels, on_filter_changed, |app, side, text| {
            let side = side as usize;
            {
                let cfg = app.cfg.borrow();
                let mut panels = app.panels.borrow_mut();
                let t = panels[side].tab_mut();
                t.filter = text.to_string();
                t.arrange(&cfg.settings);
            }
            app.sync(side);
        });
        on!(panels, on_page_size, |app, side, n| app.page[side as usize].set(n.max(1) as usize));
        on!(panels, on_column_size, |app, side, n| {
            app.column[side as usize].set(n.max(1) as usize);
            // Called while the layout is being computed.
            later(app, move |app| app.sync(side as usize));
        });
        on!(panels, on_begin_drag, |app, side, row| app.begin_drag(side as usize, row as usize));
        on!(panels, on_drag_data, |app, side, row| app.drag_data(side as usize, row as usize));
        on!(panels, on_drop, |app, side, row, data, moving| {
            app.dropped(side as usize, row, data, moving)
        });

        on!(win, on_key, |app, text, ctrl, alt, shift, _meta| {
            app.key(&text, ctrl, alt, shift)
        });
        on!(win, on_command, |app, name| {
            app.win.invoke_focus_list();
            app.command(&name);
        });
        on!(win.global::<SystemMenu>(), on_command, |app, name| {
            // The menu is still busy with this event.
            later(&app, move |app| app.system_command(&name));
        });
        on!(win, on_menu_opened, |app, i, x, y| app.main_menu(i as usize, x, y));
        on!(win, on_run_command, |app, text| app.run_command_line(&text));
        on!(win, on_command_key, |app, text, ctrl| app.command_line_key(&text, ctrl));
        on!(win, on_search_open, |app, id| crate::search::on_card(&app, id, crate::search::Card::Open));
        on!(win, on_search_to_panel, |app, id| crate::search::on_card(&app, id, crate::search::Card::ToPanel));
        on!(win, on_search_stop, |app, id| crate::search::on_card(&app, id, crate::search::Card::Stop));
        on!(win, on_search_close, |app, id| crate::search::on_card(&app, id, crate::search::Card::Close));
        on!(win, on_op_pause, |app, i| {
            if let Some(r) = app.ops.borrow().get(i as usize) {
                r.op.set_paused(!r.op.is_paused());
            }
        });
        on!(win, on_op_stop, |app, i| {
            if let Some(r) = app.ops.borrow().get(i as usize) {
                r.op.cancel();
            }
        });
        let weak = Rc::downgrade(self);
        win.window().on_close_requested(move || {
            if let Some(app) = weak.upgrade() {
                app.command("Exit");
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    pub fn sort(self: &Rc<Self>, side: usize, key: commander_core::sort::SortKey) {
        {
            let cfg = self.cfg.borrow();
            self.panels.borrow_mut()[side].tab_mut().sort_by(key, &cfg.settings);
        }
        self.sync(side);
    }

    fn click(self: &Rc<Self>, side: usize, row: usize, ctrl: bool, shift: bool) {
        self.win.invoke_focus_list();
        self.activate(side);
        self.search.borrow_mut().clear();
        let marked = self.with_tab_mut(side, |t| {
            let from = std::mem::replace(&mut t.cursor, row);
            if shift {
                t.select_range(from, row);
            } else if ctrl {
                t.toggle(row);
            }
            shift || ctrl
        });
        self.sync_cursor(side);
        if marked {
            self.sync_marks(side);
        } else {
            self.sync_state(side);
            if self.cfg.borrow().settings.single_click_open {
                later(self, move |app| app.open_row(side, row));
            }
        }
    }

    /// The folder of the user has a key of its own and no number.
    pub fn go_drive_number(self: &Rc<Self>, side: usize, n: usize) {
        let drives = self.drives.borrow();
        let i = drives.iter().enumerate().filter(|(_, d)| d.kind != DriveKind::Home).nth(n).map(|(i, _)| i);
        drop(drives);
        if let Some(i) = i {
            self.go_drive(side, i);
        }
    }

    pub fn go_drive(self: &Rc<Self>, side: usize, i: usize) {
        let Some(drive) = self.drives.borrow().get(i).cloned() else { return };
        if drive.kind == DriveKind::Remote {
            return self.go_computer(side, &drive.label);
        }
        // As in the original: return to the last directory used on the drive.
        if drive.kind == DriveKind::Phone && phone::is_lost(&drive.label) {
            // The folders are only what Windows remembers.
            self.toast(phone::lost_text());
        }
        let always_root = matches!(drive.kind, DriveKind::Home | DriveKind::Network);
        let last = self.cfg.borrow().dir_history.iter().find(|d| drive.has(d) && !always_root).cloned();
        let here = drive.has(&self.location(side).work_dir());
        let to = last.filter(|_| !here).unwrap_or(drive.path);
        self.go(side, Location::Local(to), None);
    }

    /// A path typed by the user: a directory, an archive or a file.
    pub fn go_typed(self: &Rc<Self>, side: usize, text: &str) {
        let base = self.location(side).work_dir();
        let path = vfs::resolve_input(&base, text);
        let near = vfs::locate(&path);
        let exact = match &near {
            Location::Local(p) => *p == path,
            Location::Archive { .. } => true,
            _ => false,
        };
        if exact {
            self.go(side, near, None);
        } else if path.is_file() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            self.go(side, near, name);
        } else {
            self.error(format!("{}\n{}", fs::show(&path), tr("The path does not exist")));
        }
    }
}

/// The name of its icon, see `DriveIcons` in Slint.
pub fn drive_sign(d: &Drive) -> &'static str {
    match d.kind {
        // As it was before there were names.
        DriveKind::Home if d.label == "~" => "drive",
        DriveKind::Home => "home",
        DriveKind::Remote => crate::computers::status_sign(&d.label),
        DriveKind::Phone if phone::is_lost(&d.label) => "phone-lost",
        DriveKind::Phone => "phone",
        DriveKind::Network => "network",
        DriveKind::Share => "share",
        DriveKind::Disc => "disc",
        DriveKind::Removable => "usb",
        DriveKind::Fixed => "drive",
    }
}

pub fn drive_tip(d: &Drive) -> String {
    if d.kind == DriveKind::Remote {
        return format!("{}  {}", d.volume, crate::computers::status_text(&d.label));
    }
    if d.kind == DriveKind::Phone && phone::is_lost(&d.label) {
        return phone::lost_text();
    }
    let mut s = if d.kind == DriveKind::Network { d.label.clone() } else { fs::show(&d.path) };
    if !d.volume.is_empty() {
        s += &format!("  {}", d.volume);
    }
    if d.total > 0 {
        s += &format!("  {} {} / {}", tr("Free:"), format::human(d.free), format::human(d.total));
    }
    s
}

/// Parts of the address bar and where they lead.
pub fn crumbs(location: &Location) -> Vec<(String, Location)> {
    let label = |p: &Path| match p.file_name() {
        _ if fs::is_remote(p) || network::contains(p) => fs::label(p),
        Some(n) => fs::show_name(n),
        None => {
            let s = p.display().to_string();
            let cut = s.trim_end_matches('\\');
            if cut.is_empty() { s } else { cut.to_string() }
        }
    };
    let local = |p: &Path| -> Vec<(String, Location)> {
        let mut v: Vec<_> =
            fs::ancestors(p).map(|a| (label(a), Location::Local(a.to_path_buf()))).collect();
        v.reverse();
        v
    };
    match location {
        Location::Local(p) => local(p),
        Location::Archive { file, inner } => {
            let mut v = local(file);
            if let Some(last) = v.last_mut() {
                last.1 = Location::Archive { file: file.clone(), inner: String::new() };
            }
            let mut at = String::new();
            for part in inner.split('/').filter(|p| !p.is_empty()) {
                if !at.is_empty() {
                    at.push('/');
                }
                at += part;
                v.push((
                    part.to_string(),
                    Location::Archive { file: file.clone(), inner: at.clone() },
                ));
            }
            v
        }
        Location::Results { title, .. } => vec![(title.clone(), location.clone())],
    }
}

fn card(op: &Op, p: &Progress) -> OpInfo {
    let mut detail = Vec::new();
    match p.phase {
        Phase::Queued => detail.push(tr("Waiting for the other operations")),
        Phase::Scanning => detail.push(tr("Preparing…")),
        Phase::Paused => detail.push(tr("Paused")),
        _ if p.checking => detail.push(tr("Comparing the copy")),
        _ => {}
    }
    if p.files_total > 0 {
        detail.push(format!("{} / {}", p.files_done, p.files_total));
    }
    if p.bytes_total > 0 {
        detail.push(format!("{} / {}", format::human(p.bytes_done), format::human(p.bytes_total)));
        if p.speed > 1.0 && p.phase == Phase::Running {
            detail.push(format!("{}/s", format::human(p.speed as u64)));
        }
        if let Some(left) = p.remaining() {
            detail.push(format!("{} {}", tr("left"), format::duration(left)));
        }
    }
    OpInfo {
        title: op.title.as_str().into(),
        percent: if p.phase == Phase::Scanning { -1.0 } else { p.fraction() },
        file_percent: if p.files_total > 1 && p.file_total > 0 { p.file_fraction() } else { -1.0 },
        source: p.source.as_str().into(),
        target: p.target.as_str().into(),
        detail: detail.join("  ·  ").into(),
        paused: op.is_paused(),
        waiting: p.phase == Phase::Waiting,
    }
}

/// Theme setting as an index of the list in the settings window.
pub fn theme_index(t: ThemeSetting) -> i32 {
    match t {
        ThemeSetting::System => 0,
        ThemeSetting::Light => 1,
        ThemeSetting::Dark => 2,
    }
}
