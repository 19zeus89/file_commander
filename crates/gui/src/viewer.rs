//! Windows of the viewer and the editor.

use crate::app::{background, later, App, Child};
use crate::article::Article;
use crate::commands::key_name;
use crate::grid::{Grid, Source};
use crate::office::{document, has_tabs, office, Office};
use crate::page::{self, Content, Face, Fonts, Marks, Pos, Scene, Sheets};
use crate::pages::{self, Fit, Pages};
use crate::solid::{Grip, Solid};
use crate::table::Table;
use crate::tabs::Tabs;
use commander_core::highlight::Highlight;
use commander_core::json::{self, is_json, Json};
use commander_core::lines::{search, Hit, Lines, Needle};
use commander_core::markdown::{is_markdown, Doc, Target};
use commander_core::view::{changed, FileView, TextDoc, ENCODINGS};
use commander_core::{clip, compare, format, fs, fsutil, ops, programs, tr};
use commander_pdf::{is_pdf, Document, Trouble};
use commander_ui::{EditorWindow, MainWindow, PageBox, PagePicture, PageRun, View, ViewerWindow};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Pictures larger than this are not decoded for the quick view.
const PICTURE_LIMIT: u64 = 64 << 20;

/// `name` is the path with the right extension.
pub fn load_picture(name: &Path, path: &Path, size: u64) -> Option<Image> {
    let ext = name.extension()?.to_string_lossy().to_ascii_lowercase();
    let known = [
        "png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "tga", "qoi",
    ];
    if !known.contains(&ext.as_str()) || size > PICTURE_LIMIT {
        return None;
    }
    let image = match name == path {
        true => Image::load_from_path(path),
        false => Image::load_from_data(&std::fs::read(path).ok()?, Some(&ext)),
    };
    image.ok().filter(|i| i.size().width > 0)
}

fn encodings() -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(ENCODINGS.map(SharedString::from).to_vec()))
}

fn encoding_index(name: &str) -> i32 {
    ENCODINGS.iter().position(|e| *e == name).map_or(-1, |i| i as i32)
}

/// Registers the window so that it lives until it is closed.
fn keep(app: &Rc<App>, child: Rc<dyn Child>) {
    app.windows.borrow_mut().push(child);
}

/// Forgets a closed window after its own callback has returned.
pub fn forget(app: &Rc<App>, child: &Rc<impl Child + 'static>) {
    let gone = Rc::as_ptr(child) as *const ();
    child.close();
    later(app, move |app| {
        app.windows.borrow_mut().retain(|w| Rc::as_ptr(w) as *const () != gone);
    });
}

pub fn view(app: &Rc<App>, path: &Path) {
    let external = app.cfg.borrow().settings.viewer.trim().to_string();
    if !external.is_empty() {
        if let Err(e) = fsutil::run_with_file(&external, path) {
            app.error(format!("{external}\n{}", commander_core::ops::describe(&e)));
        }
        return;
    }
    match FileView::open(path) {
        Ok(v) => Viewer::open(app, v),
        Err(e) => app.io_error(path, &e),
    }
}

pub fn edit(app: &Rc<App>, path: &Path) {
    // Changes of a downloaded copy would be lost.
    let path = &*app.origin(path);
    if fs::is_remote(path) {
        // Another program could not save it to the other computer.
        let from = path.to_path_buf();
        let path = from.clone();
        app.toast(tr("Downloading…"));
        return background(move || TextDoc::load(&from, None), move |app, res| match res {
            Ok(doc) => Editor::open(app, &path, doc),
            Err(e) => app.io_error(&path, &e),
        });
    }
    let external = app.cfg.borrow().settings.editor.trim().to_string();
    if !external.is_empty() {
        let started = match external.as_str() {
            programs::SYSTEM => programs::edit(path),
            _ => fsutil::run_with_file(&external, path),
        };
        if let Err(e) = started {
            let name = if external == programs::SYSTEM { tr("The one of the system") } else { external };
            app.error(format!("{name}\n{}", commander_core::ops::describe(&e)));
        }
        return;
    }
    match TextDoc::load(path, None) {
        Ok(doc) => Editor::open(app, path, doc),
        Err(e) => app.io_error(path, &e),
    }
}

// ---------------------------------------------------------------- Viewer

/// Larger documents are shown only as text.
const MARKDOWN_LIMIT: u64 = 8 << 20;
/// More than this is not put into the clipboard.
const COPY_LIMIT: usize = 64 << 20;
/// Larger documents are not formatted by themselves in the quick view.
const PANE_LIMIT: u64 = 2 << 20;

/// Where the viewer is shown.
enum Host {
    Window(ViewerWindow),
    /// The quick view over a panel of the main window.
    Pane(MainWindow),
}

/// Both windows have the same properties and functions for the viewer.
macro_rules! both {
    ($host:expr, $win:ident => $body:expr) => {
        match $host {
            Host::Window($win) => $body,
            Host::Pane($win) => $body,
        }
    };
}

impl Host {
    fn share(&self) -> Host {
        match self {
            Host::Window(w) => Host::Window(w.clone_strong()),
            Host::Pane(w) => Host::Pane(w.clone_strong()),
        }
    }

    fn is_pane(&self) -> bool {
        matches!(self, Host::Pane(_))
    }

    fn view(&self) -> View<'_> {
        both!(self, w => w.global::<View>())
    }

    fn window(&self) -> &slint::Window {
        both!(self, w => w.window())
    }

    fn is_dark(&self) -> bool {
        both!(self, w => w.global::<commander_ui::Theme>().get_dark())
    }

    fn page_width(&self) -> f32 {
        both!(self, w => w.get_page_width())
    }

    fn page_height(&self) -> f32 {
        both!(self, w => w.get_page_height())
    }

    fn measure(&self, text: &str, size: f32, weight: i32, italic: bool, mono: bool) -> f32 {
        both!(self, w => w.invoke_measure(text.into(), size, weight, italic, mono))
    }

    fn line_height(&self, size: f32, weight: i32, italic: bool, mono: bool) -> f32 {
        both!(self, w => w.invoke_line_height(size, weight, italic, mono))
    }

    fn line_ascent(&self, size: f32, weight: i32, italic: bool, mono: bool) -> f32 {
        both!(self, w => w.invoke_line_ascent(size, weight, italic, mono))
    }
}

/// Measures text by means of the window. Words repeat, so the results are kept.
struct WindowFonts {
    host: Host,
    widths: RefCell<HashMap<(u32, u8), HashMap<Box<str>, f32>>>,
    heights: RefCell<HashMap<(u32, u8), (f32, f32)>>,
}

impl WindowFonts {
    /// The window rounds sizes up to whole pixels, so letters are measured
    /// this many times as large.
    const SCALE: f32 = 16.0;

    fn key(f: Face) -> (u32, u8) {
        (f.size.to_bits(), f.bold as u8 | (f.italic as u8) << 1 | (f.mono as u8) << 2)
    }

    fn forget(&self) {
        self.widths.borrow_mut().clear();
        self.heights.borrow_mut().clear();
    }
}

impl Fonts for WindowFonts {
    fn width(&self, f: Face, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let key = Self::key(f);
        if let Some(w) = self.widths.borrow().get(&key).and_then(|m| m.get(text)) {
            return *w;
        }
        let weight = if f.bold { 600 } else { 400 };
        let size = f.size * Self::SCALE;
        let w = self.host.measure(text, size, weight, f.italic, f.mono) / Self::SCALE;
        let mut widths = self.widths.borrow_mut();
        let known = widths.entry(key).or_default();
        if known.len() > 100_000 {
            known.clear();
        }
        known.insert(text.into(), w);
        w
    }

    fn height(&self, f: Face) -> (f32, f32) {
        let key = Self::key(f);
        if let Some(h) = self.heights.borrow().get(&key) {
            return *h;
        }
        let weight = if f.bold { 600 } else { 400 };
        let size = f.size * Self::SCALE;
        let height = self.host.line_height(size, weight, f.italic, f.mono) / Self::SCALE;
        let ascent = self.host.line_ascent(size, weight, f.italic, f.mono) / Self::SCALE;
        self.heights.borrow_mut().insert(key, (height, ascent));
        (height, ascent)
    }
}

/// What a click selects: one press letters, two words, three lines.
#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Letter,
    Word,
    Line,
}

struct Selection {
    /// What was selected by the press itself; it always stays selected.
    anchor: (Pos, Pos),
    head: Pos,
    unit: Unit,
    dragging: bool,
    /// The pointer and the time and the place of the last press.
    at: (f32, f32),
    press: Option<(Instant, f32, f32)>,
}

/// Files that can be shown formatted; see `preview` in viewer.slint.
const NO_PREVIEW: i32 = 0;
const MARKDOWN: i32 = 1;
const JSON: i32 = 2;
/// Pages of PDF, Word and PowerPoint.
const PAGES: i32 = 3;
const TABLE: i32 = 4;
const MODEL: i32 = 5;

enum Preview {
    Markdown(Article),
    Json(Grid, Arc<Json>),
    Pages(Pages),
    Table(Table),
    Model(Box<Solid>),
}

/// A model that is being moved: what is done with it, where the button was
/// pressed and where the pointer is now.
type Held = (Grip, (f32, f32), (f32, f32));

pub struct Viewer {
    host: Host,
    path: PathBuf,
    /// The path with the extension that fits to the contents.
    typed: PathBuf,
    file: Rc<RefCell<FileView>>,
    grid: RefCell<Grid>,
    /// The formatted document, made when it is needed for the first time.
    preview: RefCell<Option<Preview>>,
    fonts: WindowFonts,
    selection: RefCell<Selection>,
    runs: Rc<VecModel<PageRun>>,
    boxes: Rc<VecModel<PageBox>>,
    pictures: Rc<VecModel<PagePicture>>,
    numbers: Rc<VecModel<PageRun>>,
    /// The names of the sheets of a workbook.
    tabs: Rc<VecModel<SharedString>>,
    sheets: Sheets,
    details: Sheets,
    needle: RefCell<Option<Arc<Needle>>>,
    /// The text of the last search.
    sought: RefCell<String>,
    searching: RefCell<Arc<AtomicBool>>,
    font_size: Cell<f32>,
    /// Shown instead of the usual status until something is selected.
    message: RefCell<String>,
    /// The end of the file was wanted before its lines had been counted.
    to_end: Cell<bool>,
    /// Where the pointer was when it moved the page the last time.
    pan: Cell<Option<(f32, f32)>>,
    held: Cell<Option<Held>>,
    timer: Timer,
    drag: Timer,
    colours: Timer,
    /// Looks for pages that have been drawn.
    shots: Timer,
}

impl Child for Viewer {
    fn close(&self) {
        self.searching.borrow().store(true, Ordering::Relaxed);
        self.timer.stop();
        self.drag.stop();
        self.colours.stop();
        self.shots.stop();
        if let Host::Window(w) = &self.host {
            let _ = w.hide();
        }
    }

    fn window(&self) -> &slint::Window {
        self.host.window()
    }

    fn restyle(&self, app: &App) {
        // The main window has been dressed already.
        if let Host::Window(w) = &self.host {
            crate::dress!(app, *w);
        }
        self.font_size.set(app.cfg.borrow().settings.font_size);
        self.fonts.forget();
        self.resize();
    }
}

impl Viewer {
    fn open(app: &Rc<App>, file: FileView) {
        let win = match ViewerWindow::new() {
            Ok(w) => w,
            Err(e) => return app.error(e.to_string()),
        };
        let title = format!("{} — {}", fs::show(&app.origin(&file.path)), tr("View"));
        let v = Viewer::new(app, file, Host::Window(win.clone_strong()), &title);
        crate::dress!(app, win);
        crate::place::place(win.window(), Some(app.win.window()), (920, 680));
        let _ = win.show();
        crate::dress!(app, win);
        v.resize();
        keep(app, v);
    }

    /// Shows a file in the main window.
    pub fn open_pane(app: &Rc<App>, file: FileView, name: &str) -> Rc<Viewer> {
        let v = Viewer::new(app, file, Host::Pane(app.win.clone_strong()), name);
        v.resize();
        v
    }

    fn new(app: &Rc<App>, file: FileView, host: Host, title: &str) -> Rc<Viewer> {
        let path = file.path.clone();
        let typed = file.typed();
        let picture = load_picture(&typed, &path, file.size);
        let settings = app.cfg.borrow().settings.clone();
        // A list is walked through quickly, so nothing may take long there.
        let quick = !host.is_pane() || file.size <= PANE_LIMIT;
        let known = office(&typed);
        let (preview, formatted) = if is_pdf(&path) || matches!(known, Some(Office::Pages(_))) {
            (PAGES, true)
        } else if known == Some(Office::Table) {
            (TABLE, true)
        } else if known == Some(Office::Text) && !file.binary && file.size <= commander_office::TEXT_LIMIT {
            (TABLE, settings.csv)
        } else if commander_model::kind_as(&typed, &path).is_some() {
            (MODEL, true)
        } else if file.binary {
            (NO_PREVIEW, false)
        } else if is_markdown(&typed) && file.size <= MARKDOWN_LIMIT {
            (MARKDOWN, settings.markdown && quick)
        } else if is_json(&typed) && file.size <= json::LIMIT {
            (JSON, settings.json && quick)
        } else {
            (NO_PREVIEW, false)
        };
        // These are opened in the background.
        let heavy = matches!(preview, PAGES | TABLE | MODEL);
        let mode = match (&picture, file.binary && !heavy) {
            (Some(_), _) => 2,
            (None, true) => 1,
            _ => 0,
        };
        let ui = host.view();
        // Says that the name is not to be trusted.
        ui.set_title(match file.found.as_ref() {
            Some(f) if f.picture == Some("circuit") => format!("{title}  [SignalTap]"),
            Some(f) => format!("{title}  [{}]", f.ext.to_uppercase()),
            None => title.to_string(),
        }.into());
        ui.set_empty(SharedString::new());
        ui.set_encodings(encodings());
        ui.set_encoding(encoding_index(file.encoding()));
        ui.set_has_image(picture.is_some());
        ui.set_preview(preview);
        ui.set_formatted(formatted);
        ui.set_plain_table(known == Some(Office::Text));
        ui.set_picture(picture.unwrap_or_default());
        ui.set_zoom(0.0);
        ui.set_over_link(false);
        ui.set_mode(mode);
        let wrap = ui.get_wrap();
        let file = Rc::new(RefCell::new(file));
        let fonts = WindowFonts {
            host: host.share(),
            widths: Default::default(),
            heights: Default::default(),
        };
        let v = Rc::new(Viewer {
            path,
            typed,
            grid: RefCell::new(Grid::new(Source::File(file.clone()), mode == 1, wrap)),
            file,
            preview: Default::default(),
            fonts,
            selection: RefCell::new(Selection {
                anchor: Default::default(),
                head: Default::default(),
                unit: Unit::Letter,
                dragging: false,
                at: (0.0, 0.0),
                press: None,
            }),
            runs: Default::default(),
            boxes: Default::default(),
            pictures: Default::default(),
            numbers: Default::default(),
            tabs: Default::default(),
            sheets: Default::default(),
            details: Default::default(),
            needle: Default::default(),
            sought: Default::default(),
            searching: Default::default(),
            font_size: Cell::new(settings.font_size),
            message: Default::default(),
            to_end: Cell::new(false),
            pan: Cell::new(None),
            held: Cell::new(None),
            timer: Timer::default(),
            drag: Timer::default(),
            colours: Timer::default(),
            shots: Timer::default(),
            host,
        });
        let ui = v.ui();
        ui.set_runs(v.runs.clone().into());
        ui.set_boxes(v.boxes.clone().into());
        ui.set_pictures(v.pictures.clone().into());
        ui.set_numbers(v.numbers.clone().into());
        ui.set_tabs(v.tabs.clone().into());
        ui.set_sheets(v.sheets.places.clone().into());
        ui.set_sheet_images(v.sheets.images.clone().into());
        ui.set_details(v.details.places.clone().into());
        ui.set_detail_images(v.details.images.clone().into());
        ui.set_hand(0);
        v.connect(app);
        v.watch_index();
        v.colour();
        if heavy {
            v.follow_pages();
        }
        if known == Some(Office::Old) && mode == 1 {
            v.say(pages::describe(Trouble::Unsupported));
        }
        v
    }

    fn ui(&self) -> View<'_> {
        self.host.view()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// How far the page is scrolled, from 0 to 1.
    pub fn place(&self) -> f32 {
        self.with(|c| c.bars().0.at)
    }

    pub fn go_to(&self, at: f32) {
        self.slide(true, at);
    }

    /// Finds the colours of source code in the background.
    fn colour(self: &Rc<Self>) {
        self.grid.borrow_mut().set_code(Highlight::start(&self.file.borrow()));
        let v = Rc::downgrade(self);
        self.colours.start(TimerMode::Repeated, Duration::from_millis(30), move || {
            let Some(v) = v.upgrade() else { return };
            let (pale, more) = (v.grid.borrow().is_pale(), v.grid.borrow().is_colouring());
            if !more {
                v.colours.stop();
            }
            if pale && !v.is_formatted() {
                v.paint();
            }
        });
    }

    /// Shows the pages of a document or a model as soon as they are drawn.
    fn follow_pages(self: &Rc<Self>) {
        let v = Rc::downgrade(self);
        self.shots.start(TimerMode::Repeated, Duration::from_millis(15), move || {
            let Some(v) = v.upgrade() else { return };
            // Asked before, so that nothing is missed that becomes ready now.
            // A document with a password only says so.
            let known = |t: Option<Trouble>| t.filter(|t| *t != Trouble::Password).map(pages::describe);
            let (new, busy, trouble) = match v.preview.borrow_mut().as_mut() {
                Some(Preview::Pages(p)) => (p.refresh(), p.is_busy(), known(p.trouble())),
                Some(Preview::Table(t)) => {
                    let busy = t.is_busy();
                    (t.refresh(&v.fonts), busy, known(t.trouble()))
                }
                Some(Preview::Model(s)) => {
                    let busy = s.is_busy();
                    (s.refresh(), busy, s.trouble())
                }
                _ => Default::default(),
            };
            // The timer goes on when more pages are asked for.
            if !busy {
                v.shots.stop();
            }
            match trouble {
                Some(t) => v.give_up(t),
                None if new && v.is_formatted() => v.paint(),
                None => {}
            }
        });
    }

    /// The document turned out to be none, so the file is shown as it is.
    fn give_up(&self, trouble: String) {
        self.ui().set_preview(NO_PREVIEW);
        *self.preview.borrow_mut() = None;
        let mode = if self.file.borrow().binary { 1 } else { 0 };
        self.set_mode(if self.ui().get_mode() == 0 { mode } else { self.ui().get_mode() });
        self.say(trouble);
    }

    /// Does something with the pages if they are on the screen.
    fn pages<R>(&self, f: impl FnOnce(&mut Pages) -> R) -> Option<R> {
        if !self.is_formatted() {
            return None;
        }
        match self.preview.borrow_mut().as_mut() {
            Some(Preview::Pages(pages)) => Some(f(pages)),
            _ => None,
        }
    }

    /// The same for the sheets of a workbook.
    fn table<R>(&self, f: impl FnOnce(&mut Table) -> R) -> Option<R> {
        if !self.is_formatted() {
            return None;
        }
        match self.preview.borrow_mut().as_mut() {
            Some(Preview::Table(table)) => Some(f(table)),
            _ => None,
        }
    }

    /// The same for a model.
    fn solid<R>(&self, f: impl FnOnce(&mut Solid) -> R) -> Option<R> {
        if !self.is_formatted() {
            return None;
        }
        match self.preview.borrow_mut().as_mut() {
            Some(Preview::Model(solid)) => Some(f(solid)),
            _ => None,
        }
    }

    /// Changes something about the model on the screen.
    fn adjust(&self, f: impl FnOnce(&mut Solid)) {
        if self.solid(f).is_some() {
            self.paint();
        }
    }

    fn choose_tab(&self, number: usize) {
        if self.table(|t| t.choose(number, &self.fonts)).is_some() {
            if !self.shots.running() {
                self.shots.restart();
            }
            self.changed();
        }
    }

    fn is_formatted(&self) -> bool {
        self.ui().get_mode() == 0 && self.ui().get_preview() != NO_PREVIEW && self.ui().get_formatted()
    }

    /// The formatted JSON if it is on the screen.
    fn json(&self) -> Option<Arc<Json>> {
        match &*self.preview.borrow() {
            Some(Preview::Json(_, json)) if self.is_formatted() => Some(json.clone()),
            _ => None,
        }
    }

    /// Works with what is on the screen.
    fn with<R>(&self, f: impl FnOnce(&mut dyn Content) -> R) -> R {
        if self.is_formatted() && self.preview.borrow().is_none() {
            let made = self.make_preview();
            if made.is_none() {
                self.ui().set_preview(NO_PREVIEW);
                *self.message.borrow_mut() = tr("The document is too long to be formatted");
            }
            *self.preview.borrow_mut() = made;
        }
        if !self.is_formatted() {
            return f(&mut *self.grid.borrow_mut());
        }
        match self.preview.borrow_mut().as_mut() {
            Some(Preview::Markdown(article)) => f(article),
            Some(Preview::Json(grid, _)) => f(grid),
            Some(Preview::Pages(pages)) => f(pages),
            Some(Preview::Table(table)) => f(table),
            Some(Preview::Model(solid)) => f(&mut **solid),
            None => f(&mut *self.grid.borrow_mut()),
        }
    }

    fn make_preview(&self) -> Option<Preview> {
        match (self.ui().get_preview(), office(&self.typed)) {
            (PAGES, Some(Office::Pages(kind))) => return Some(Preview::Pages(Pages::new(document(&self.path, kind)))),
            (PAGES, _) => return Some(Preview::Pages(Pages::new(Document::open(&self.path)))),
            (TABLE, Some(Office::Text)) => {
                let encoding = self.file.borrow().encoding();
                return Some(Preview::Table(Table::text(&self.path, encoding, has_tabs(&self.typed))));
            }
            (TABLE, _) => return Some(Preview::Table(Table::open(&self.path))),
            (MODEL, _) => {
                let kind = commander_model::kind_as(&self.typed, &self.path)?;
                return Some(Preview::Model(Box::new(Solid::open(&self.path, kind))));
            }
            _ => {}
        }
        if self.ui().get_preview() == JSON {
            let json = Arc::new(Json::new(&self.file.borrow().text())?);
            let grid = Grid::new(Source::Json(json.clone()), false, self.ui().get_wrap());
            return Some(Preview::Json(grid, json));
        }
        let encoding = self.file.borrow().encoding();
        let source = TextDoc::load(&self.path, Some(encoding)).map(|d| d.text).unwrap_or_default();
        let article = Article::new(Doc::parse(&source), |name| match Target::of(name, &self.path) {
            Some(Target::File(p)) => load_picture(&p, &p, std::fs::metadata(&p).ok()?.len()),
            // Nothing is downloaded.
            _ => None,
        });
        Some(Preview::Markdown(article))
    }

    /// What is being looked for: the text in the search bar.
    fn needle(&self) -> Option<Arc<Needle>> {
        let text = self.ui().get_needle();
        let mut known = self.needle.borrow_mut();
        if known.as_ref().is_none_or(|n| n.text != text.as_str()) {
            *known = Needle::new(&text).map(Arc::new);
        }
        known.clone()
    }

    fn resize(&self) {
        let (w, h) = (self.host.page_width(), self.host.page_height());
        if w > 1.0 && h > 1.0 {
            self.with(|c| c.resize(w, h, self.font_size.get(), &self.fonts));
            self.paint();
        }
    }

    fn selected(&self) -> (Pos, Pos) {
        let s = self.selection.borrow();
        let head = self.unit_at(s.head, s.unit);
        (s.anchor.0.min(head.0), s.anchor.1.max(head.1))
    }

    fn unit_at(&self, p: Pos, unit: Unit) -> (Pos, Pos) {
        if unit == Unit::Letter {
            return (p, p);
        }
        let line = self.with(|c| c.line(p.line));
        let (a, b) = if unit == Unit::Word { self.with(|c| c.word(&line, p.at)) } else { (0, line.len()) };
        (Pos::new(p.line, a), Pos::new(p.line, b))
    }

    fn select(&self, a: Pos, b: Pos) {
        let mut s = self.selection.borrow_mut();
        (s.anchor, s.head, s.unit, s.dragging) = ((a, a), b, Unit::Letter, false);
    }

    /// Draws the visible part again.
    fn paint(&self) {
        let selection = self.selected();
        // All the places are marked as long as the search bar is open.
        let needle = if self.ui().get_finding() { self.needle() } else { None };
        let mut scene = Scene::default();
        let density = self.host.window().scale_factor();
        self.pages(|p| p.set_density(density));
        self.solid(|s| s.dress(density, self.host.is_dark()));
        let (vertical, horizontal) = self.with(|c| {
            c.paint(Marks { selection, needle: needle.as_deref() }, &self.fonts, &mut scene);
            c.bars()
        });
        page::update(&self.boxes, scene.boxes);
        page::update(&self.pictures, scene.pictures);
        page::update(&self.runs, scene.runs);
        page::update(&self.numbers, scene.numbers);
        self.sheets.update(scene.sheets);
        self.details.update(scene.details);
        let (busy, picture, fit) =
            self.pages(|p| (p.is_busy(), p.is_picture(), p.fit())).unwrap_or((false, false, Fit::Width));
        let solid = self.solid(|s| (s.is_busy(), s.side(), s.edges(), s.is_drawing(), s.is_flat()));
        let (moving, side, edges, drawing, flat) = solid.unwrap_or_default();
        self.ui().set_side(side as i32);
        self.ui().set_edges(edges);
        self.ui().set_drawing(drawing);
        self.ui().set_flat(flat);
        let reading = self.table(|t| !t.is_ready() && t.trouble().is_none()) == Some(true);
        if (busy || moving || reading) && !self.shots.running() {
            self.shots.restart();
        }
        let (names, current) = self.table(|t| (t.names().to_vec(), t.current())).unwrap_or_default();
        if self.tabs.iter().ne(names.iter().map(|n| SharedString::from(n))) {
            self.tabs.set_vec(names.iter().map(SharedString::from).collect::<Vec<_>>());
        }
        self.ui().set_tab(current as i32);
        self.ui().set_fit(match fit {
            Fit::Width => 0,
            Fit::Page => 1,
            Fit::Scale(_) => 2,
        });
        let moved = self.pan.get().is_some() || self.held.get().is_some();
        self.ui().set_hand(if moved { 2 } else { (picture || solid.is_some()) as i32 });
        self.ui().set_gutter(scene.gutter);
        self.ui().set_bar_at(vertical.at);
        self.ui().set_bar_size(vertical.size);
        self.ui().set_side_at(horizontal.at);
        self.ui().set_side_size(horizontal.size);
        self.status();
    }

    /// The line index of a large file grows in the background.
    fn watch_index(self: &Rc<Self>) {
        if self.file.borrow().is_indexed() {
            return;
        }
        let v = Rc::downgrade(self);
        self.timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            let Some(v) = v.upgrade() else { return };
            let ready = v.file.borrow().is_indexed();
            if ready {
                v.timer.stop();
            }
            v.grid.borrow_mut().grown();
            if v.to_end.get() {
                v.with(|c| c.scroll_to(true, 1.0));
                v.to_end.set(!ready);
            }
            v.paint();
        });
    }

    fn status(&self) {
        let json = self.json();
        let f = self.file.borrow();
        let mut parts = vec![format!("{} {}", format::grouped(f.size), tr("bytes"))];
        if self.ui().get_mode() == 2 {
            let s = self.ui().get_picture().size();
            parts.push(format!("{} × {}", s.width, s.height));
        } else if let Some((open, page, count, zoom)) =
            self.pages(|p| (p.is_open(), p.page() + 1, p.count(), p.zoom()))
        {
            if open {
                parts.push(format!("{}: {page} / {count}", tr("Page")));
                parts.push(format!("{:.0} %", zoom * 100.0));
            } else if self.pages(|p| p.trouble()).flatten().is_none() {
                parts.push(tr("Opening…"));
            }
        } else if let Some((ready, rows, columns, trouble)) =
            self.table(|t| (t.is_ready(), t.rows().count(), t.columns(), t.trouble()))
        {
            if ready {
                parts.push(format!("{} {}", tr("Rows:"), format::grouped(rows as u64)));
                parts.push(format!("{} {}", tr("Columns:"), format::grouped(columns as u64)));
            } else if trouble.is_none() {
                parts.push(tr("Opening…"));
            }
        } else if let Some(texts) = self.solid(|s| s.describe()) {
            parts.extend(texts);
        } else {
            let last = |l: &dyn Lines| l.number(l.count().saturating_sub(1));
            let count = json.as_deref().map_or_else(|| last(&*f), |j| last(j));
            let mut lines = format!("{}: {}", tr("Lines"), format::grouped(count as u64));
            if !f.is_indexed() {
                lines += &format!("… ({} %)", (f.progress() * 100.0) as u32);
            }
            parts.push(lines);
            parts.push(f.encoding().to_string());
        }
        drop(f);
        if let Some(line) = json.as_ref().and_then(|j| j.error) {
            parts.push(format!("{}: {line}", tr("Mistake in the JSON, line of the file")));
        }
        let (a, b) = self.selected();
        self.ui().set_has_selection(a != b);
        if let Some(address) = self.table(|t| t.address((a, b))).filter(|a| !a.is_empty()) {
            parts.push(format!("{}: {address}", tr("Selected")));
        } else if a != b && self.ui().get_mode() != 2 {
            // A long selection is not read only to be counted.
            let (what, count) = if b.line - a.line < 300 {
                let text = self.with(|c| page::text(c, (a, b), COPY_LIMIT));
                (tr("Selected"), text.chars().count())
            } else {
                let what = if self.pages(|_| ()).is_some() { "Selected pages" } else { "Selected lines" };
                (tr(what), self.with(|c| c.number(b.line) - c.number(a.line) + 1))
            };
            parts.push(format!("{what}: {}", format::grouped(count as u64)));
        }
        let message = self.message.borrow();
        if !message.is_empty() {
            parts.push(message.clone());
        }
        self.ui().set_status(parts.join("   ").into());
    }

    fn say(&self, text: impl Into<String>) {
        *self.message.borrow_mut() = text.into();
        self.status();
    }

    fn set_mode(&self, mode: i32) {
        if mode == 2 && !self.ui().get_has_image() {
            return;
        }
        self.ui().set_mode(mode);
        if mode != 2 {
            self.grid.borrow_mut().set_hex(mode == 1);
        }
        self.changed();
    }

    /// Something else is on the screen now.
    fn changed(&self) {
        self.select(Pos::default(), Pos::default());
        self.message.borrow_mut().clear();
        self.ui().set_over_link(false);
        self.resize();
        self.status();
    }

    fn toggle_formatted(&self, app: &App) {
        let preview = self.ui().get_preview();
        if preview == NO_PREVIEW {
            return;
        }
        // The eye also leads from hex to the document.
        let on = !self.is_formatted();
        self.ui().set_formatted(on);
        let settings = &mut app.cfg.borrow_mut().settings;
        match preview {
            JSON => settings.json = on,
            MARKDOWN => settings.markdown = on,
            TABLE if office(&self.typed) == Some(Office::Text) => settings.csv = on,
            // Pages are always what a document is opened for.
            _ => {}
        }
        // What is no text is easier to read in hex.
        self.set_mode((!on && self.file.borrow().binary) as i32);
    }

    fn toggle_wrap(&self) {
        let on = !self.ui().get_wrap();
        self.ui().set_wrap(on);
        self.grid.borrow_mut().set_wrap(on);
        if let Some(Preview::Json(grid, _)) = self.preview.borrow_mut().as_mut() {
            grid.set_wrap(on);
        }
        self.resize();
    }

    fn copy(&self) {
        let selection = self.selected();
        if selection.0 == selection.1 {
            return;
        }
        let text = self.with(|c| page::text(c, selection, COPY_LIMIT));
        if text.len() > COPY_LIMIT {
            return self.say(tr("Too much text is selected to be copied"));
        }
        match clip::set_text(&text) {
            Ok(()) => self.say(tr("Copied")),
            Err(e) => self.say(commander_core::ops::describe(&e)),
        }
    }

    fn select_all(&self) {
        let end = self.with(|c| {
            let last = c.count().saturating_sub(1);
            Pos::new(last, c.line(last).len())
        });
        self.select(Pos::default(), end);
        self.message.borrow_mut().clear();
        self.paint();
        if let Some((read, count)) = self.pages(|p| (p.text().pages(), p.count())).filter(|(a, b)| a < b) {
            self.say(format!("{}: {read} / {count}", tr("The text is still being read, pages")));
        }
    }

    fn rescale(&self, kind: i32) {
        self.pages(|p| match kind {
            1 => p.zoom_by(1.25, None),
            -1 => p.zoom_by(0.8, None),
            2 => p.set_fit(Fit::Page),
            _ => p.set_fit(Fit::Width),
        });
        self.solid(|s| match kind {
            1 => s.enlarge(1.25, None),
            -1 => s.enlarge(0.8, None),
            _ => s.fit(),
        });
        self.paint();
    }

    /// Zooms with the wheel; the place under the pointer stays there.
    fn zoom_at(&self, delta: f32, x: f32, y: f32) {
        let (times, at) = (1.2f64.powf(delta as f64 / 60.0), Some((x, y)));
        self.pages(|p| p.zoom_by(times, at));
        self.solid(|s| s.enlarge(times, at));
        self.paint();
    }

    fn turn(&self, forward: bool) {
        if self.pages(|p| p.turn(forward)).is_some() {
            return self.paint();
        }
        let page = self.host.page_height() - 24.0;
        self.scroll(0.0, if forward { page } else { -page });
    }

    fn scroll(&self, dx: f32, dy: f32) {
        self.to_end.set(false);
        self.with(|c| c.scroll(dx, dy));
        self.paint();
    }

    fn key(&self, app: &Rc<App>, name: &str) -> bool {
        let zoom = self.ui().get_zoom();
        let is_image = self.ui().get_mode() == 2;
        let is_paged = self.pages(|_| ()).is_some();
        let is_solid = self.solid(|_| ()).is_some();
        match name {
            // There is no text in a model.
            "Ctrl+F" | "F7" | "/" if is_solid => {}
            "Ctrl+F" | "F7" | "/" => self.ui().invoke_open_search(),
            "Ctrl+C" | "Ctrl+Ins" => self.copy(),
            "Ctrl+A" => self.select_all(),
            "F4" => edit(app, &self.path),
            "1" => self.set_mode(0),
            "3" => self.set_mode(1),
            "6" => self.set_mode(2),
            "M" => self.toggle_formatted(app),
            "W" => self.toggle_wrap(),
            "+" | "=" if is_image => {
                self.ui().set_zoom(if zoom == 0.0 { 1.25 } else { (zoom * 1.25).min(16.0) });
            }
            "-" if is_image => {
                self.ui().set_zoom(if zoom == 0.0 { 0.8 } else { (zoom * 0.8).max(0.05) });
            }
            "0" if is_image => self.ui().set_zoom(0.0),
            "+" | "=" if is_paged || is_solid => self.rescale(1),
            "-" if is_paged || is_solid => self.rescale(-1),
            "0" if is_paged || is_solid => self.rescale(0),
            "9" if is_paged => self.rescale(2),
            "Ctrl+PgDn" | "Ctrl+PgUp" => {
                let next = |t: &mut Table| (t.current() as i64 + if name == "Ctrl+PgDn" { 1 } else { -1 }) as usize;
                if let Some(n) = self.table(next) {
                    self.choose_tab(n);
                }
            }
            "E" if is_solid => self.adjust(Solid::toggle_edges),
            "Left" if is_solid => self.adjust(|s| s.step(-1.0, 0.0)),
            "Right" if is_solid => self.adjust(|s| s.step(1.0, 0.0)),
            "Up" if is_solid => self.adjust(|s| s.step(0.0, -1.0)),
            "Down" if is_solid => self.adjust(|s| s.step(0.0, 1.0)),
            "Down" => self.scroll(0.0, 48.0),
            "Up" => self.scroll(0.0, -48.0),
            "Left" => self.scroll(-48.0, 0.0),
            "Right" => self.scroll(48.0, 0.0),
            "PgDn" | "Space" => self.turn(true),
            "PgUp" | "Backspace" => self.turn(false),
            "Home" | "Ctrl+Home" => self.slide(true, 0.0),
            "End" | "Ctrl+End" => self.slide(true, 1.0),
            _ => return false,
        }
        true
    }

    fn slide(&self, vertical: bool, at: f32) {
        let counted = self.pages(|_| ()).is_some() || self.table(|_| ()).is_some() || self.file.borrow().is_indexed();
        self.to_end.set(vertical && at == 1.0 && !counted);
        self.with(|c| c.scroll_to(vertical, at));
        self.paint();
    }

    /// The mouse over a model: the left button moves it, the middle one turns it
    /// and the right one makes it larger or smaller. Drawings on a sheet are
    /// moved by the middle one, too.
    fn grasp(&self, kind: i32, x: f32, y: f32) {
        let grip = match kind {
            0 => Some(Grip::Move),
            5 => Some(Grip::Turn),
            6 => Some(Grip::Zoom),
            _ => None,
        };
        if let Some(grip) = grip {
            self.held.set(Some((grip, (x, y), (x, y))));
            // A double click shows the whole model again.
            let press = (grip == Grip::Move).then(|| (Instant::now(), x, y));
            let last = std::mem::replace(&mut self.selection.borrow_mut().press, press);
            let again = last.is_some_and(|(t, px, py)| {
                t.elapsed() < Duration::from_millis(500) && (x - px).abs() + (y - py).abs() < 5.0
            });
            if again && press.is_some() {
                self.selection.borrow_mut().press = None;
                self.solid(|s| s.fit());
            }
            return self.paint();
        }
        match (kind, self.held.get()) {
            (1, Some((grip, from, (px, py)))) => {
                self.held.set(Some((grip, from, (x, y))));
                self.adjust(|s| s.drag(grip, x - px, y - py, from));
            }
            (2 | 4, Some(_)) => {
                self.held.set(None);
                self.paint();
            }
            _ => {}
        }
    }

    fn pointer(self: &Rc<Self>, app: &Rc<App>, kind: i32, x: f32, y: f32, shift: bool) {
        if self.solid(|_| ()).is_some() {
            return self.grasp(kind, x, y);
        }
        let hit = || self.with(|c| c.hit(x, y, &self.fonts));
        // The page is moved with the middle button, and with the left one where
        // there is nothing to select.
        let grabs = kind == 5 || kind == 0 && self.pages(|p| p.is_picture()) == Some(true);
        match (kind, self.pan.get()) {
            _ if grabs => {
                self.pan.set(Some((x, y)));
                return self.ui().set_hand(2);
            }
            (1, Some((px, py))) => {
                self.pan.set(Some((x, y)));
                return self.scroll(px - x, py - y);
            }
            (2 | 4, Some(_)) => {
                self.pan.set(None);
                return self.paint();
            }
            _ => {}
        }
        match kind {
            // Pressed.
            0 => {
                let here = hit();
                let mut s = self.selection.borrow_mut();
                let again = s.press.is_some_and(|(t, px, py)| {
                    t.elapsed() < Duration::from_millis(500) && (x - px).abs() + (y - py).abs() < 5.0
                });
                s.unit = match s.unit {
                    Unit::Letter if again => Unit::Word,
                    Unit::Word if again => Unit::Line,
                    _ => Unit::Letter,
                };
                (s.press, s.at, s.dragging) = (Some((Instant::now(), x, y)), (x, y), true);
                let unit = s.unit;
                drop(s);
                self.message.borrow_mut().clear();
                let anchor = self.unit_at(here, unit);
                let mut s = self.selection.borrow_mut();
                if !shift {
                    s.anchor = anchor;
                }
                s.head = here;
                drop(s);
                self.paint();
            }
            // Dragged.
            1 => {
                if !self.selection.borrow().dragging {
                    return;
                }
                self.selection.borrow_mut().at = (x, y);
                self.extend();
                let outside = y < 0.0 || y > self.host.page_height();
                if outside && !self.drag.running() {
                    // The page moves as long as the pointer is held outside.
                    let v = Rc::downgrade(self);
                    self.drag.start(TimerMode::Repeated, Duration::from_millis(30), move || {
                        if let Some(v) = v.upgrade() {
                            let y = v.selection.borrow().at.1;
                            let height = v.host.page_height();
                            let over = if y < 0.0 { y } else { (y - height).max(0.0) };
                            v.with(|c| c.scroll(0.0, (over * 0.5).clamp(-200.0, 200.0)));
                            v.extend();
                        }
                    });
                } else if !outside {
                    self.drag.stop();
                }
            }
            // Released or cancelled.
            2 | 4 => {
                self.drag.stop();
                let was = std::mem::replace(&mut self.selection.borrow_mut().dragging, false);
                let (a, b) = self.selected();
                if kind == 2 && was && a == b && !shift {
                    if let Some(link) = self.with(|c| c.link(x, y)) {
                        self.follow(app, &link);
                    }
                }
            }
            // Moved without a button.
            _ => {
                let link = self.with(|c| c.link(x, y));
                let over = link.is_some();
                if over || self.ui().get_over_link() {
                    self.ui().set_over_link(over);
                    let text = link.as_deref().unwrap_or_default();
                    if *self.message.borrow() != text {
                        self.say(text);
                    }
                }
            }
        }
    }

    /// Selects up to the pointer.
    fn extend(&self) {
        let (x, y) = self.selection.borrow().at;
        // Outside of the page the first and the last visible line count.
        let y = y.clamp(0.0, self.host.page_height() - 1.0);
        let head = self.with(|c| c.hit(x, y, &self.fonts));
        self.selection.borrow_mut().head = head;
        self.paint();
    }

    fn follow(&self, app: &Rc<App>, link: &str) {
        match Target::of(link, &self.path) {
            Some(Target::Web(url)) => {
                if let Err(e) = fsutil::open_default(Path::new(&url)) {
                    self.say(commander_core::ops::describe(&e));
                }
            }
            Some(Target::Anchor(name)) => {
                let found = match self.preview.borrow_mut().as_mut() {
                    Some(Preview::Markdown(article)) => article.go(&name),
                    _ => false,
                };
                self.paint();
                if !found {
                    self.say(format!("{}: {name}", tr("Not found")));
                }
            }
            // Files are only shown, never started.
            Some(Target::File(path)) if path.is_file() => {
                later(app, move |app| view(app, &path));
            }
            _ => self.say(format!("{}: {link}", tr("Not found"))),
        }
    }

    fn connect(self: &Rc<Self>, app: &Rc<App>) {
        /// A callback with the viewer and the program at hand.
        macro_rules! on {
            ($method:ident, |$v:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
                let (v, a) = (Rc::downgrade(self), Rc::downgrade(app));
                self.ui().$method(move |$($arg),*| {
                    // The quick view may be closed already.
                    let (Some($v), Some($app)) = (v.upgrade(), a.upgrade()) else {
                        return Default::default();
                    };
                    let _ = &$app;
                    let result = $body;
                    result
                });
            }};
        }
        on!(on_set_mode, |v, app, mode| v.set_mode(mode));
        on!(on_toggle_formatted, |v, app| v.toggle_formatted(&app));
        on!(on_choose_tab, |v, app, i| v.choose_tab(i as usize));
        on!(on_look, |v, app, side| v.adjust(|s| s.look(side as usize)));
        on!(on_toggle_edges, |v, app| v.adjust(Solid::toggle_edges));
        on!(on_toggle_wrap, |v, app| v.toggle_wrap());
        on!(on_set_encoding, |v, app, i| {
            if let Some(name) = ENCODINGS.get(i as usize) {
                v.file.borrow_mut().set_encoding(name);
                v.grid.borrow_mut().forget();
                *v.preview.borrow_mut() = None;
                v.changed();
                v.watch_index();
                v.colour();
            }
        });
        on!(on_find, |v, app, back| v.find(back));
        on!(on_sought, |v, app| v.paint());
        on!(on_copy, |v, app| v.copy());
        on!(on_select_all, |v, app| v.select_all());
        on!(on_edit, |v, app| edit(&app, &v.path));
        on!(on_resized, |v, app, _w, _h| v.resize());
        on!(on_wheel, |v, app, x, y| v.scroll(x, y));
        on!(on_rescale, |v, app, kind| v.rescale(kind));
        on!(on_zoom_at, |v, app, delta, x, y| v.zoom_at(delta, x, y));
        on!(on_slide, |v, app, vertical, at| v.slide(vertical, at));
        on!(on_pointer, |v, app, kind, x, y, shift| v.pointer(&app, kind, x, y, shift));
        if self.host.is_pane() {
            on!(on_key, |v, app, text, ctrl, alt, shift| {
                let finding = v.ui().get_finding();
                match key_name(&text, ctrl, alt, shift).as_deref() {
                    Some("Esc") if finding => v.ui().set_finding(false),
                    Some("Esc" | "Tab") => app.win.invoke_focus_list(),
                    Some("F3") if finding => v.find(false),
                    Some("Shift+F3") if finding => v.find(true),
                    // These mean the same as in the list.
                    Some("F3" | "Shift+F3" | "F4" | "F7") | None => return false,
                    Some(name) => return v.key(&app, name),
                }
                true
            });
            return;
        }
        let (v, a) = (Rc::downgrade(self), Rc::downgrade(app));
        let leave = Rc::new(move || {
            if let (Some(v), Some(app)) = (v.upgrade(), a.upgrade()) {
                forget(&app, &v);
            }
        });
        let l = leave.clone();
        on!(on_key, |v, app, text, ctrl, alt, shift| {
            match key_name(&text, ctrl, alt, shift).as_deref() {
                Some("Esc") if v.ui().get_finding() => v.ui().set_finding(false),
                Some("Esc" | "Q" | "F10") => l(),
                Some("F3") => v.find(false),
                Some("Shift+F3") => v.find(true),
                Some(name) => return v.key(&app, name),
                None => return false,
            }
            true
        });
        self.host.window().on_close_requested(move || {
            leave();
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn found(&self, needle: &str, hit: Option<Hit>) {
        let Some(hit) = hit else {
            let empty = |p: &mut Pages| p.text().is_complete() && p.text().count() == 0;
            if self.pages(empty) == Some(true) {
                return self.say(tr("There is no text in the document, only pictures"));
            }
            return self.say(format!("{}: {needle}", tr("Not found")));
        };
        let place = |(line, at)| Pos::new(line, at);
        self.to_end.set(false);
        self.select(place(hit.from), place(hit.to));
        let number = self.with(|c| {
            c.show(place(hit.from), &self.fonts);
            c.number(hit.from.0)
        });
        // Paragraphs of a document have no numbers anybody knows.
        let numbered = !self.is_formatted() || self.json().is_some() || self.table(|_| ()).is_some();
        *self.message.borrow_mut() = match self.pages(|_| ()) {
            Some(()) => format!("{}: {number}", tr("Found on page")),
            None if numbered => format!("{}: {}", tr("Line"), format::grouped(number as u64)),
            None => String::new(),
        };
        self.paint();
    }

    fn find(self: &Rc<Self>, back: bool) {
        if self.solid(|_| ()).is_some() {
            return;
        }
        let Some(needle) = self.needle() else {
            self.ui().invoke_open_search();
            return;
        };
        if self.ui().get_mode() != 0 {
            // The text is searched for as text.
            self.set_mode(0);
        }
        // Next to what is selected, otherwise from the top of the window. The
        // selected place itself may have the new text, too.
        let new = self.sought.replace(needle.text.clone()) != needle.text;
        let (a, b) = self.selected();
        let from = match a == b {
            true => self.with(|c| c.top()),
            false if back == new => b,
            false => a,
        };
        let from = (from.line, from.at);
        // A large file is searched in the background; a new search stops the old.
        let stop = Arc::new(AtomicBool::new(false));
        self.searching.replace(stop.clone()).store(true, Ordering::Relaxed);
        let json = self.json();
        let pages = self.pages(|p| p.text().clone());
        let rows = self.table(|t| t.rows().clone());
        if self.is_formatted() && json.is_none() && pages.is_none() && rows.is_none() {
            let hit = match &*self.preview.borrow() {
                Some(Preview::Markdown(article)) => search(article, &needle, from, back, &stop),
                _ => None,
            };
            return self.found(&needle.text, hit);
        }
        let file = match self.file.borrow().share() {
            Ok(f) => f,
            Err(e) => return self.say(commander_core::ops::describe(&e)),
        };
        self.say(tr("Searching…"));
        let (send, answer) = std::sync::mpsc::channel();
        let text = needle.text.clone();
        std::thread::spawn(move || {
            let hit = match (json, pages, rows) {
                (Some(json), ..) => search(&*json, &needle, from, back, &stop),
                (_, Some(text), _) => search(&*text, &needle, from, back, &stop),
                (.., Some(rows)) => search(&rows, &needle, from, back, &stop),
                _ => search(&file, &needle, from, back, &stop),
            };
            if !stop.load(Ordering::Relaxed) {
                let _ = send.send(hit);
            }
        });
        self.await_answer(text, answer);
    }

    fn await_answer(self: &Rc<Self>, needle: String, answer: Receiver<Option<Hit>>) {
        let v = Rc::downgrade(self);
        Timer::single_shot(Duration::from_millis(15), move || {
            let Some(v) = v.upgrade() else { return };
            match answer.try_recv() {
                Ok(hit) => v.found(&needle, hit),
                Err(TryRecvError::Empty) => v.await_answer(needle, answer),
                // Stopped by another search.
                Err(TryRecvError::Disconnected) => {}
            }
        });
    }
}

// ---------------------------------------------------------------- Editor

type Then = Box<dyn FnOnce()>;

struct Editor {
    win: EditorWindow,
    path: RefCell<PathBuf>,
    doc: RefCell<TextDoc>,
    tabs: Cell<Tabs>,
    dirty: Cell<bool>,
    needle: RefCell<String>,
    at: Cell<usize>,
    /// What follows when the user has decided about another version of the file.
    after: RefCell<Option<Then>>,
}

impl Child for Editor {
    fn close(&self) {
        let _ = self.win.hide();
    }

    fn window(&self) -> &slint::Window {
        self.win.window()
    }

    fn restyle(&self, app: &App) {
        crate::dress!(app, self.win);
    }
}

impl Editor {
    fn open(app: &Rc<App>, path: &Path, doc: TextDoc) {
        let win = match EditorWindow::new() {
            Ok(w) => w,
            Err(e) => return app.error(e.to_string()),
        };
        win.set_encodings(encodings());
        win.set_encoding(encoding_index(doc.encoding));
        let tabs = Tabs::new(&doc.text);
        win.set_text(tabs.show(&doc.text).into());
        if doc.lossy {
            win.set_message(
                tr("This is not a text file, or its encoding is wrong. Saving would damage it.").into(),
            );
        }
        let e = Rc::new(Editor {
            win,
            path: RefCell::new(path.to_path_buf()),
            doc: RefCell::new(doc),
            tabs: Cell::new(tabs),
            dirty: Cell::new(false),
            needle: Default::default(),
            at: Cell::new(0),
            after: Default::default(),
        });
        e.connect(app);
        e.title();
        crate::dress!(app, e.win);
        crate::place::place(e.win.window(), Some(app.win.window()), (920, 680));
        let _ = e.win.show();
        crate::dress!(app, e.win);
        keep(app, e);
    }

    fn title(&self) {
        let mark = if self.dirty.get() { "● " } else { "" };
        self.win.set_caption(format!("{mark}{} — {}", fs::show(&self.path.borrow()), tr("Edit")).into());
        let d = self.doc.borrow();
        let bom = if d.bom { " BOM" } else { "" };
        self.win.set_status(format!("{}{bom}   {}", d.encoding, d.ends()).into());
    }

    /// The same file in another encoding.
    fn reread(&self, doc: std::io::Result<TextDoc>) {
        match doc {
            // Something has been typed since then.
            Ok(_) if self.dirty.get() => {}
            Ok(d) => {
                self.tabs.set(Tabs::new(&d.text));
                self.win.set_text(self.tabs.get().show(&d.text).into());
                if !d.lossy {
                    self.win.set_message(SharedString::new());
                }
                self.win.set_encoding(encoding_index(d.encoding));
                *self.doc.borrow_mut() = d;
                self.title();
            }
            Err(e) => self.win.set_message(commander_core::ops::describe(&e).into()),
        }
    }

    /// `then` is called when the file has been saved.
    fn save(self: &Rc<Self>, then: impl FnOnce() + 'static) {
        // Writing may change the path, so it must not be borrowed any more.
        let path = self.path.borrow().clone();
        self.write(path, TextDoc::save, Box::new(then));
    }

    fn write(self: &Rc<Self>, to: PathBuf, how: fn(&mut TextDoc, &Path) -> std::io::Result<()>, then: Then) {
        self.win.set_asking(false);
        self.win.set_versions(SharedString::new());
        let shown = self.win.get_text();
        let mut doc = {
            let mut d = self.doc.borrow_mut();
            d.text = self.tabs.get().hide(&shown);
            if d.lossy {
                return;
            }
            d.clone()
        };
        if !fs::is_remote(&to) {
            let res = how(&mut doc, &to);
            return self.written(shown, to, doc, res, then);
        }
        self.win.set_message(tr("Saving…").into());
        let (me, path) = (self.clone(), to.clone());
        let work = move || {
            let res = how(&mut doc, &path);
            (doc, res)
        };
        background(work, move |app, (doc, res)| {
            // The copies are old now, even if the time is the same.
            app.fetched.borrow_mut().iter_mut().filter(|f| f.is_of(&to)).for_each(|f| f.outdate());
            me.written(shown, to, doc, res, then);
            app.refresh(0);
            app.refresh(1);
        });
    }

    fn written(&self, shown: SharedString, to: PathBuf, mut doc: TextDoc, res: std::io::Result<()>, then: Then) {
        // Another one may have been chosen meanwhile.
        doc.encoding = self.doc.borrow().encoding;
        *self.doc.borrow_mut() = doc;
        if let Err(e) = res {
            let Some(c) = changed(&e) else { return self.win.set_message(ops::describe(&e).into()) };
            let own = tr("Your version is only in the editor yet. Nothing has been saved.");
            self.win.set_message(SharedString::new());
            self.win.set_gone(c.gone);
            self.win.set_versions(format!("{c}. {own}").into());
            *self.after.borrow_mut() = Some(then);
            return;
        }
        // Somebody may have typed meanwhile.
        self.dirty.set(self.win.get_text() != shown);
        self.win.set_message(SharedString::new());
        let name = fs::show_name(to.file_name().unwrap_or_default());
        let moved = self.path.replace(to.clone()) != to;
        self.title();
        if moved {
            self.win.set_status(format!("{}: {name}", tr("Saved as")).into());
        }
        if !self.dirty.get() {
            then();
        }
    }

    /// The user has decided about the two versions.
    fn resolve(self: &Rc<Self>, what: i32) {
        let path = self.path.borrow().clone();
        let after = || self.after.take().unwrap_or_else(|| Box::new(|| {}));
        match what {
            0 => return self.compare(),
            // From now on the copy is what is edited.
            1 => self.write(ops::free_name(&path), TextDoc::save_new, after()),
            2 => {
                let weak = Rc::downgrade(self);
                let encoding = self.doc.borrow().encoding;
                background(move || TextDoc::load(&path, Some(encoding)), move |_, res| {
                    let Some(e) = weak.upgrade() else { return };
                    if res.is_ok() {
                        e.dirty.set(false);
                    }
                    e.reread(res);
                });
            }
            3 => self.write(path, TextDoc::overwrite, after()),
            _ => drop(after()),
        }
        self.win.set_versions(SharedString::new());
        self.win.invoke_focus_text();
    }

    /// The bar with the choice stays under the window with the differences.
    fn compare(&self) {
        let path = self.path.borrow().clone();
        let (encoding, mine) = (self.doc.borrow().encoding, self.tabs.get().hide(&self.win.get_text()));
        let titles = (format!("{}: {}", tr("In the file"), fs::show(&path)), tr("In the editor"));
        let work = move || TextDoc::load(&path, Some(encoding)).map(|there| compare::diff(&there.text, &mine));
        let win = self.win.as_weak();
        background(work, move |app, rows| match rows {
            Ok(rows) => crate::tools::show_diff(app, titles.0, titles.1, rows),
            Err(e) => {
                if let Some(w) = win.upgrade() {
                    w.set_message(ops::describe(&e).into());
                }
            }
        });
    }

    fn connect(self: &Rc<Self>, app: &Rc<App>) {
        let e = Rc::downgrade(self);
        self.win.on_edited(move || {
            let e = e.upgrade().unwrap();
            if let Some((text, at)) = e.tabs.get().repair(&e.win.get_text()) {
                e.win.set_text(text.into());
                e.win.invoke_select_range(at as i32, at as i32);
            }
            if !e.dirty.replace(true) {
                e.title();
            }
        });
        let e = Rc::downgrade(self);
        self.win.on_tab(move || {
            // The field has no function to insert a text, but it can be typed.
            let e = e.clone();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                let Some(e) = e.upgrade() else { return };
                let text = SharedString::from(e.tabs.get().sign());
                let window = e.win.window();
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
            });
        });
        let e = Rc::downgrade(self);
        self.win.on_save(move || {
            e.upgrade().unwrap().save(|| {});
        });
        let e = Rc::downgrade(self);
        self.win.on_set_encoding(move |i| {
            let e = e.upgrade().unwrap();
            let Some(name) = ENCODINGS.get(i as usize) else { return };
            if e.dirty.get() {
                // The text stays; it will be saved in the new encoding.
                e.doc.borrow_mut().encoding = name;
                e.title();
                return;
            }
            if fs::is_remote(&e.path.borrow()) {
                let (path, weak) = (e.path.borrow().clone(), Rc::downgrade(&e));
                return background(move || TextDoc::load(&path, Some(name)), move |_, res| {
                    if let Some(e) = weak.upgrade() {
                        e.reread(res);
                    }
                });
            }
            let doc = TextDoc::load(&e.path.borrow(), Some(name));
            e.reread(doc);
        });
        let e = Rc::downgrade(self);
        self.win.on_find(move |text| {
            let e = e.upgrade().unwrap();
            if !text.is_empty() {
                *e.needle.borrow_mut() = text.to_string();
            }
            let needle = e.needle.borrow().to_lowercase();
            if needle.is_empty() {
                e.win.set_finding(true);
                return;
            }
            let text = e.win.get_text();
            match find_ignoring_case(&text, &needle, e.at.get()) {
                Some((a, b)) => {
                    e.at.set(b);
                    e.win.invoke_select_range(a as i32, b as i32);
                }
                None => {
                    e.at.set(0);
                    e.win.set_status(format!("{}: {needle}", tr("Not found")).into());
                }
            }
        });
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        let leave = Rc::new(move || {
            let (Some(e), Some(app)) = (e.upgrade(), a.upgrade()) else { return };
            if e.dirty.get() {
                e.win.set_versions(SharedString::new());
                e.win.set_asking(true);
            } else {
                forget(&app, &e);
            }
        });
        let l = leave.clone();
        self.win.on_leave(move || l());
        self.win.window().on_close_requested(move || {
            leave();
            // `forget` hides the window when nothing is lost by that.
            slint::CloseRequestResponse::KeepWindowShown
        });
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_answer(move |i| {
            // The button goes with the bar, so it has to be done with its event.
            let e = e.clone();
            later(&a.upgrade().unwrap(), move |app| {
                let Some(e) = e.upgrade() else { return };
                e.win.set_asking(false);
                e.win.invoke_focus_text();
                if i == 1 {
                    forget(app, &e);
                } else if i == 0 {
                    let (me, app) = (e.clone(), app.clone());
                    e.save(move || forget(&app, &me));
                }
            });
        });
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_resolve(move |i| {
            let e = e.clone();
            later(&a.upgrade().unwrap(), move |_| {
                if let Some(e) = e.upgrade() {
                    e.resolve(i);
                }
            });
        });
    }
}

/// Byte range of the first match at or after `from`; wraps around.
fn find_ignoring_case(text: &str, needle: &str, from: usize) -> Option<(usize, usize)> {
    let re = pattern(needle);
    let from = if text.is_char_boundary(from) { from } else { 0 };
    re.find_at(text, from).or_else(|| re.find(text)).map(|m| (m.start(), m.end()))
}

fn pattern(needle: &str) -> regex::Regex {
    regex::RegexBuilder::new(&regex::escape(needle))
        .case_insensitive(true)
        .build()
        .expect("escaped text is a valid pattern")
}
