//! Windows of the viewer and the editor.

use crate::app::{background, later, post, App, Child};
use crate::article::Article;
use crate::commands::key_name;
use crate::grid::{is_plain, Grid, Source};
use crate::office::{document, has_tabs, office, Guessed, Office};
use crate::page::{self, kind, Content, Face, Fonts, Marks, Pos, Scene, Sheets};
use crate::pages::{self, Fit, Pages};
use crate::solid::{Grip, Solid};
use crate::table::Table;
use crate::tabs::Tabs;
use commander_core::config::Settings;
use commander_core::hex::Memory;
use commander_core::highlight::{Colours, Highlight};
use commander_core::json::{self, is_json, Json};
use commander_core::lines::{places, search, Hit, Lines, Needle, Place, Rules};
use commander_core::markdown::{is_markdown, Doc, Target};
use commander_core::replace::Change;
use commander_core::view::{changed, unfit, FileView, TextDoc, ENCODINGS};
use commander_core::{clip, detect, format, fs, fsutil, ops, programs, tr};
use commander_pdf::{is_pdf, Document, Trouble};
use commander_ui::{EditorWindow, FindRules, MainWindow, PageBox, PagePicture, PageRun, View, ViewerWindow};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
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

/// Files that are looked at one after another.
pub struct Series {
    items: Vec<Item>,
    at: Cell<usize>,
    /// How far the ones that have been left were scrolled.
    places: RefCell<HashMap<usize, f32>>,
    /// Only the last file that has been asked for is shown.
    asked: Cell<usize>,
    viewer: RefCell<Weak<Viewer>>,
}

pub enum Item {
    File(PathBuf),
    /// The archive and the path in it.
    Packed(PathBuf, String),
}

impl Series {
    pub fn new(items: Vec<Item>, at: usize) -> Rc<Series> {
        let (at, viewer) = (Cell::new(at), RefCell::new(Weak::new()));
        Rc::new(Series { items, at, places: Default::default(), asked: Cell::new(0), viewer })
    }

    /// Gives the current file. Those of other computers and of archives are
    /// fetched first.
    fn fetch(&self, app: &Rc<App>, then: impl FnOnce(&Rc<App>, PathBuf) + 'static) {
        match &self.items[self.at.get()] {
            Item::File(path) if fs::is_remote(path) => {
                let path = path.clone();
                let p = path.clone();
                background(move || commander_core::Entry::from_path(&p), move |app, e| match e {
                    Ok(e) => app.with_file(&e, then),
                    Err(e) => app.io_error(&path, &e),
                });
            }
            Item::File(path) => then(app, path.clone()),
            Item::Packed(file, inner) => {
                let base = inner.rsplit_once('/').map_or("", |i| i.0).to_string();
                app.unpack_from(file.clone(), base, inner.into(), then);
            }
        }
    }

    fn title(&self) -> String {
        match &self.items[self.at.get()] {
            Item::File(path) => fs::show(path),
            Item::Packed(file, inner) => {
                format!("{}/{inner}", commander_core::archive::shown(file)).replace('/', std::path::MAIN_SEPARATOR_STR)
            }
        }
    }

    /// Opens the viewer with the current file.
    pub fn open(self: Rc<Self>, app: &Rc<App>) {
        self.clone().fetch(app, move |app, path| view_as(app, &path, Some(self)));
    }

    /// Shows the file before or behind the current one in the same window.
    fn step(self: &Rc<Self>, app: &Rc<App>, forward: bool) {
        let Some(v) = self.viewer.borrow().upgrade() else { return };
        let at = self.at.get();
        let to = if forward { Some(at + 1).filter(|i| *i < self.items.len()) } else { at.checked_sub(1) };
        let Some(to) = to else {
            return v.say(tr(if forward { "This is the last file" } else { "This is the first file" }));
        };
        if v.is_ready() {
            self.places.borrow_mut().insert(at, v.place());
        }
        self.at.set(to);
        self.asked.set(self.asked.get() + 1);
        let (me, asked) = (self.clone(), self.asked.get());
        self.fetch(app, move |app, path| {
            // Another one may have been asked for meanwhile, or the window is closed.
            if me.asked.get() == asked {
                if let Some(v) = me.viewer.borrow().upgrade() {
                    // The callback that has led here has to end first.
                    later(app, move |app| v.turn_to(app, &path));
                }
            }
        });
    }
}

pub fn view(app: &Rc<App>, path: &Path) {
    view_as(app, path, None);
}

fn view_as(app: &Rc<App>, path: &Path, series: Option<Rc<Series>>) {
    let external = app.cfg.borrow().settings.viewer.trim().to_string();
    if !external.is_empty() {
        if let Err(e) = fsutil::run_with_file(&external, path) {
            app.error(format!("{external}\n{}", commander_core::ops::describe(&e)));
        }
        return;
    }
    match FileView::open(path) {
        Ok(v) => Viewer::open(app, v, series),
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
    app.editing(path, !external.is_empty());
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
/// What is written in a program, a song or a film about itself.
const ABOUT: i32 = 6;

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

/// More places are not counted.
const COUNT_LIMIT: usize = 100_000;

/// The places of a text, counted in the background.
#[derive(Default)]
struct Counted {
    places: Mutex<Vec<Place>>,
    done: AtomicBool,
    stop: AtomicBool,
}

impl Counted {
    fn run(&self, lines: &dyn Lines, needle: &Needle) {
        places(lines, needle, &self.stop, |found| {
            let mut places = self.places.lock().unwrap();
            places.extend(found.iter().map(|h| h.from));
            places.len() < COUNT_LIMIT
        });
        self.done.store(true, Ordering::Relaxed);
    }

    /// "2 of 7" if one of the places is chosen.
    fn describe(&self, chosen: Option<Place>) -> String {
        let done = self.done.load(Ordering::Relaxed);
        let places = self.places.lock().unwrap();
        let more = match done {
            true if places.len() >= COUNT_LIMIT => "+",
            true => "",
            false => "…",
        };
        tally(chosen.and_then(|p| places.binary_search(&p).ok()), places.len(), more, done)
    }
}

/// The text beside the search field.
fn tally(current: Option<usize>, count: usize, more: &str, done: bool) -> String {
    let all = format!("{}{more}", format::grouped(count.min(COUNT_LIMIT) as u64));
    match current {
        _ if count == 0 && done => tr("Not found"),
        _ if count == 0 => more.into(),
        Some(i) => format!("{} {} {all}", format::grouped(i as u64 + 1), tr("of")),
        None => format!("{}: {all}", tr("Found")),
    }
}

fn rules(r: FindRules) -> Rules {
    Rules { case: r.match_case, words: r.whole_words, regex: r.regex }
}

/// What is searched for when the search is opened while `chosen` is selected, if
/// it is something else than now.
fn wanted(needle: &str, rules: FindRules, chosen: &str) -> Option<String> {
    let odd = chosen.trim().is_empty() || chosen.contains(['\n', '\r']) || chosen.len() > 200;
    if odd || rules.regex {
        return None;
    }
    let found = Needle::with(needle, self::rules(rules)).and_then(|n| n.all(chosen).next());
    (found != Some(0..chosen.len())).then(|| chosen.to_string())
}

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
    /// What was looked for the last time.
    sought: RefCell<Option<Arc<Needle>>>,
    searching: RefCell<Arc<AtomicBool>>,
    /// The part of the text that the search does not leave.
    part: Cell<Option<(Pos, Pos)>>,
    /// The places that have been found, for "2 of 7".
    counted: RefCell<Arc<Counted>>,
    counting: Timer,
    typing: Timer,
    /// The way of the wheel that has not changed the size of the text yet.
    turned: Cell<f32>,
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
    /// The other files that can be looked at.
    series: RefCell<Option<Rc<Series>>>,
    /// The picture as it is in the file, and how it is turned.
    picture: RefCell<Option<Image>>,
    turns: Cell<Turn>,
    /// What is known about a photo.
    photo: RefCell<String>,
    guessed: RefCell<Guessed>,
}

/// Clockwise quarters, and whether it is like in a mirror before that.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Turn {
    quarters: u8,
    mirror: bool,
}

impl Turn {
    /// From the number in a photo.
    fn of(orientation: u8) -> Turn {
        let (quarters, mirror) = match orientation {
            2 => (0, true),
            3 => (2, false),
            4 => (2, true),
            5 => (3, true),
            6 => (1, false),
            7 => (1, true),
            8 => (3, false),
            _ => (0, false),
        };
        Turn { quarters, mirror }
    }
}

/// Turns pixels; gives them with the new width.
fn turned_pixels<T: Copy>(pixels: &[T], width: usize, turn: Turn) -> (Vec<T>, usize) {
    let height = pixels.len() / width.max(1);
    let (w, h) = if turn.quarters % 2 == 1 { (height, width) } else { (width, height) };
    let mut out = Vec::with_capacity(pixels.len());
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = match turn.quarters {
                0 => (x, y),
                1 => (y, height - 1 - x),
                2 => (width - 1 - x, height - 1 - y),
                _ => (width - 1 - y, x),
            };
            out.push(pixels[sy * width + if turn.mirror { width - 1 - sx } else { sx }]);
        }
    }
    (out, w)
}

fn turned_image(image: &Image, turn: Turn) -> Image {
    if turn == Turn::default() {
        return image.clone();
    }
    let Some(old) = image.to_rgba8() else { return image.clone() };
    let (pixels, width) = turned_pixels(old.as_slice(), old.width() as usize, turn);
    let height = pixels.len() / width.max(1);
    let mut new = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width as u32, height as u32);
    new.make_mut_slice().copy_from_slice(&pixels);
    Image::from_rgba8(new)
}

impl Child for Viewer {
    fn close(&self) {
        self.halt();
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
        self.font_size.set(text_size(&app.cfg.borrow().settings));
        self.fonts.forget();
        self.resize();
    }
}

impl Viewer {
    /// Ends everything that is still being done for the file.
    fn halt(&self) {
        self.searching.borrow().store(true, Ordering::Relaxed);
        self.counted.borrow().stop.store(true, Ordering::Relaxed);
        self.counting.stop();
        self.typing.stop();
        self.timer.stop();
        self.drag.stop();
        self.colours.stop();
        self.shots.stop();
    }

    fn open(app: &Rc<App>, file: FileView, series: Option<Rc<Series>>) {
        let win = match ViewerWindow::new() {
            Ok(w) => w,
            Err(e) => return app.error(e.to_string()),
        };
        let title = format!("{} — {}", crate::packed::shown(&app.origin(&file.path)), tr("View"));
        let v = Viewer::new(app, file, Host::Window(win.clone_strong()), &title);
        v.join(series);
        crate::dress!(app, win);
        crate::place::place(win.window(), Some(app.win.window()), (920, 680));
        #[cfg(all(unix, not(target_os = "macos")))]
        crate::modifiers::watch(win.window());
        let _ = win.show();
        crate::dress!(app, win);
        v.resize();
        keep(app, v);
    }

    /// The file is one of several.
    fn join(self: &Rc<Self>, series: Option<Rc<Series>>) {
        let ui = self.ui();
        let many = series.as_ref().filter(|s| s.items.len() > 1);
        let (at, count) = many.map_or((0, 0), |s| (s.at.get(), s.items.len()));
        let place = if count > 0 { format!("{} / {}", at + 1, count) } else { String::new() };
        ui.set_place(place.into());
        ui.set_has_previous(at > 0);
        ui.set_has_next(at + 1 < count);
        if let Some(s) = &series {
            *s.viewer.borrow_mut() = Rc::downgrade(self);
        }
        *self.series.borrow_mut() = series;
    }

    /// Another file comes into the same window.
    fn turn_to(self: &Rc<Self>, app: &Rc<App>, path: &Path) {
        let Host::Window(win) = &self.host else { return };
        let Some(series) = self.series.borrow().clone() else { return };
        let title = format!("{} — {}", series.title(), tr("View"));
        let file = match FileView::open(path) {
            Ok(f) => f,
            Err(e) => {
                // The way to the other files stays open.
                self.halt();
                self.ui().set_title(title.into());
                self.ui().set_empty(ops::describe_fully(path, &e).into());
                return self.join(Some(series));
            }
        };
        self.halt();
        let v = Viewer::new(app, file, Host::Window(win.clone_strong()), &title);
        let place = series.places.borrow().get(&series.at.get()).copied();
        v.join(Some(series));
        let old = Rc::as_ptr(self) as *const ();
        for w in app.windows.borrow_mut().iter_mut().filter(|w| Rc::as_ptr(w) as *const () == old) {
            *w = v.clone();
        }
        v.resize();
        if let Some(at) = place.filter(|at| *at > 0.0) {
            v.go_to(at);
        }
        if v.ui().get_finding() {
            v.count();
        }
    }

    /// Whether a file is shown and not only a message.
    fn is_ready(&self) -> bool {
        self.ui().get_empty().is_empty()
    }

    /// Shows a file in the main window.
    pub fn open_pane(app: &Rc<App>, file: FileView, name: &str) -> Rc<Viewer> {
        let v = Viewer::new(app, file, Host::Pane(app.win.clone_strong()), name);
        v.join(None);
        v.resize();
        // The search panel stays open while files are walked through.
        v.count();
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
        } else if file.binary && commander_core::about::is_known(&typed) {
            (ABOUT, true)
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
        let heavy = matches!(preview, PAGES | TABLE | MODEL | ABOUT);
        let mode = match (&picture, file.binary && !heavy) {
            (Some(_), _) => 2,
            // Intel HEX is a text about the bytes of a memory.
            _ if file.memory.is_some() => 1,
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
        let turn = if picture.is_some() { Turn::of(commander_core::about::orientation(&path)) } else { Turn::default() };
        ui.set_picture(picture.as_ref().map(|p| turned_image(p, turn)).unwrap_or_default());
        ui.set_warning(SharedString::new());
        ui.set_zoom(0.0);
        ui.set_over_link(false);
        ui.set_mode(mode);
        ui.set_hex_group(settings.hex_group as i32);
        ui.set_hex_big(settings.hex_big_endian);
        ui.set_limited(false);
        ui.set_tally(SharedString::new());
        ui.set_failed(false);
        let wrap = ui.get_wrap();
        let file = Rc::new(RefCell::new(file));
        let fonts = WindowFonts {
            host: host.share(),
            widths: Default::default(),
            heights: Default::default(),
        };
        let mut grid = Grid::new(Source::File(file.clone()), mode == 1, wrap);
        grid.set_order(settings.hex_group, settings.hex_big_endian);
        let v = Rc::new(Viewer {
            path,
            typed,
            grid: RefCell::new(grid),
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
            part: Cell::new(None),
            counted: Default::default(),
            counting: Timer::default(),
            typing: Timer::default(),
            turned: Cell::new(0.0),
            font_size: Cell::new(text_size(&settings)),
            message: Default::default(),
            to_end: Cell::new(false),
            pan: Cell::new(None),
            held: Cell::new(None),
            timer: Timer::default(),
            drag: Timer::default(),
            colours: Timer::default(),
            shots: Timer::default(),
            series: Default::default(),
            picture: RefCell::new(picture),
            turns: Cell::new(turn),
            photo: Default::default(),
            guessed: Default::default(),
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
        if preview == ABOUT || mode == 2 {
            v.look_up(preview == ABOUT);
        } else if heavy {
            v.follow_pages();
        }
        if known == Some(Office::Old) && mode == 1 {
            v.warn(pages::describe(Trouble::Unsupported));
        }
        v
    }

    /// Finds out what the file tells about itself.
    fn look_up(self: &Rc<Self>, page: bool) {
        let (v, path) = (Rc::downgrade(self), self.path.clone());
        if !page {
            return background(move || commander_core::about::photo(&path), move |_, facts| {
                if let Some(v) = v.upgrade().filter(|_| !facts.is_empty()) {
                    *v.photo.borrow_mut() = facts.join(" · ");
                    v.status();
                }
            });
        }
        let typed = self.typed.clone();
        background(move || commander_core::about::read(&path, &typed), move |_, facts| {
            let Some(v) = v.upgrade() else { return };
            if facts.is_empty() {
                v.ui().set_preview(NO_PREVIEW);
                *v.preview.borrow_mut() = None;
                // Somebody may have chosen something else already.
                return v.set_mode(v.ui().get_mode().max(1));
            }
            let origin = v.series.borrow().as_ref().map(|s| s.title());
            let name = origin.map_or_else(|| v.path.clone(), PathBuf::from);
            let name = fs::show_name(name.file_name().unwrap_or_default());
            let doc = Doc::parse(&commander_core::about::page(&name, &facts));
            *v.preview.borrow_mut() = Some(Preview::Markdown(Article::new(doc, |_| None)));
            if v.is_formatted() {
                v.resize();
            }
        });
    }

    /// Says something that stays on the screen, with a way to another program.
    fn warn(&self, text: String) {
        self.ui().set_warning(text.into());
    }

    fn turn_picture(&self, right: bool) {
        let mut turn = self.turns.get();
        turn.quarters = (turn.quarters + if right { 1 } else { 3 }) % 4;
        self.turns.set(turn);
        if let Some(p) = self.picture.borrow().as_ref() {
            self.ui().set_picture(turned_image(p, turn));
        }
        self.status();
    }

    /// From the size that it has on the screen now.
    fn zoom_picture(&self, times: f32) {
        let now = self.ui().get_shown_zoom().max(0.01);
        self.ui().set_zoom((now * times).clamp(0.02, 32.0));
    }

    /// Tells about slides that may look different than they should.
    fn warn_about_guesses(&self) {
        let list = match self.guessed.borrow().get() {
            Some(l) if !l.is_empty() && self.ui().get_warning().is_empty() => l.clone(),
            _ => return,
        };
        let mut numbers: Vec<String> = list.iter().take(12).map(|n| n.to_string()).collect();
        if list.len() > numbers.len() {
            numbers.push("…".into());
        }
        let text = tr("The file does not tell where some things on these slides belong, so they may look different:");
        self.warn(format!("{text} {}", numbers.join(", ")));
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
                Some(Preview::Pages(p)) => {
                    let busy = p.is_busy();
                    (p.refresh(), busy, known(p.trouble()))
                }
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
                None if new => {
                    v.warn_about_guesses();
                    if v.is_formatted() {
                        v.paint();
                    }
                }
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
        self.warn(trouble);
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
            (PAGES, Some(Office::Pages(kind))) => {
                let (document, guessed) = document(&self.path, kind);
                *self.guessed.borrow_mut() = guessed;
                return Some(Preview::Pages(Pages::new(document)));
            }
            // It is replaced as soon as something is known.
            (ABOUT, _) => {
                let name = fs::show_name(self.path.file_name().unwrap_or_default());
                let doc = Doc::parse(&commander_core::about::page(&name, &[]));
                return Some(Preview::Markdown(Article::new(doc, |_| None)));
            }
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

    /// What is being looked for: the text in the search panel.
    fn needle(&self) -> Option<Arc<Needle>> {
        let (text, rules) = (self.ui().get_needle(), rules(self.ui().get_rules()));
        let within = self.part.get().map(|(a, b)| ((a.line, a.at), (b.line, b.at)));
        let mut known = self.needle.borrow_mut();
        let same = |n: &Arc<Needle>| n.text == text.as_str() && n.rules == rules && n.within == within;
        if !known.as_ref().is_some_and(same) {
            let mut new = Needle::with(&text, rules);
            new.iter_mut().for_each(|n| n.within = within);
            *known = new.map(Arc::new);
        }
        known.clone()
    }

    /// The text that is searched, for another thread. `None` if it cannot leave
    /// this one or if there is no text at all.
    fn lines(&self) -> std::io::Result<Option<Box<dyn Lines + Send>>> {
        if let Some(json) = self.json() {
            return Ok(Some(Box::new(json)));
        }
        if let Some(text) = self.pages(|p| p.text().clone()) {
            return Ok(Some(Box::new(text)));
        }
        if let Some(rows) = self.table(|t| t.rows().clone()) {
            return Ok(Some(Box::new(rows)));
        }
        if self.is_formatted() {
            return Ok(None);
        }
        Ok(Some(Box::new(self.file.borrow().share()?)))
    }

    /// Something else is wanted in the search panel, or it was opened or closed.
    fn sought(self: &Rc<Self>, typed: bool) {
        if !self.ui().get_finding() {
            self.limit(false);
        }
        self.paint();
        let v = Rc::downgrade(self);
        // Not for every letter.
        self.typing.start(TimerMode::SingleShot, Duration::from_millis(150), move || {
            let Some(v) = v.upgrade() else { return };
            v.count();
            let new = !same(&v.needle(), &v.sought.borrow());
            // Hex would turn into a text, so there it has to be asked for.
            if typed && new && v.ui().get_mode() == 0 && v.needle().is_some() {
                v.find(false);
            }
        });
    }

    /// The search panel is about to be opened: a selected word is what is
    /// searched for, several lines are where it is searched.
    fn opening(self: &Rc<Self>) {
        let (a, b) = self.selected();
        if self.ui().get_mode() != 0 || a == b {
            return;
        }
        if a.line != b.line {
            self.limit(true);
        } else {
            let text = self.with(|c| page::text(c, (a, b), COPY_LIMIT));
            let Some(new) = wanted(&self.ui().get_needle(), self.ui().get_rules(), &text) else { return };
            self.ui().set_needle(new.into());
        }
        if self.ui().get_finding() {
            self.sought(false);
        }
    }

    /// Only what is selected now is looked through, or everything.
    fn limit(&self, on: bool) {
        let (a, b) = self.selected();
        self.part.set((on && a != b).then_some((a, b)));
        self.ui().set_limited(self.part.get().is_some());
    }

    /// Counts the places in the background.
    fn count(self: &Rc<Self>) {
        let new = Arc::new(Counted::default());
        self.counted.replace(new.clone()).stop.store(true, Ordering::Relaxed);
        self.counting.stop();
        let needle = self.needle().filter(|_| self.ui().get_finding() && self.solid(|_| ()).is_none());
        let Some(needle) = needle else { return self.tell_count() };
        match (self.lines(), &*self.preview.borrow()) {
            (Ok(Some(lines)), _) => {
                std::thread::spawn(move || new.run(&*lines, &needle));
            }
            (Ok(None), Some(Preview::Markdown(article))) => new.run(article, &needle),
            _ => new.done.store(true, Ordering::Relaxed),
        }
        let v = Rc::downgrade(self);
        self.counting.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            let Some(v) = v.upgrade() else { return };
            if v.counted.borrow().done.load(Ordering::Relaxed) {
                v.counting.stop();
            }
            v.tell_count();
        });
    }

    fn tell_count(&self) {
        let ui = self.ui();
        let (text, failed) = match self.needle() {
            _ if ui.get_needle().is_empty() => (String::new(), false),
            None => (tr("Mistake"), true),
            Some(_) => {
                let (a, b) = self.selected();
                let counted = self.counted.borrow();
                let none = counted.done.load(Ordering::Relaxed) && counted.places.lock().unwrap().is_empty();
                (counted.describe((a != b).then_some((a.line, a.at))), none)
            }
        };
        ui.set_tally(text.into());
        ui.set_failed(failed);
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
            parts.push(format!("{:.0} %", self.ui().get_shown_zoom() * 100.0));
            parts.push(self.photo.borrow().clone());
            parts.retain(|p| !p.is_empty());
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
            match &f.memory {
                Some(m) if self.ui().get_mode() == 1 => parts.extend(about(m)),
                // The page about a program or a film has no lines of the file.
                _ if self.ui().get_mode() == 0 && self.ui().get_preview() == ABOUT && self.ui().get_formatted() => {}
                _ => {
                    parts.push(lines);
                    parts.push(f.encoding().to_string());
                }
            }
        }
        drop(f);
        if let Some(line) = json.as_ref().and_then(|j| j.error) {
            parts.push(format!("{}: {line}", tr("Mistake in the JSON, line of the file")));
        }
        let (a, b) = self.selected();
        self.ui().set_has_selection(a != b);
        // Lines are what a part is made of.
        let lines = self.ui().get_mode() == 0 && (!self.is_formatted() || json.is_some());
        self.ui().set_can_limit(lines && a != b);
        let bytes = self.grid.borrow().chosen((a, b)).filter(|_| self.ui().get_mode() == 1);
        if let Some(address) = self.table(|t| t.address((a, b))).filter(|a| !a.is_empty()) {
            parts.push(format!("{}: {address}", tr("Selected")));
        } else if let Some((address, count)) = bytes {
            parts.push(format!("{}: {address:08X}", tr("Address")));
            parts.push(format!("{}: {}", tr("Selected"), format::grouped(count)));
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
        self.limit(false);
        self.message.borrow_mut().clear();
        self.ui().set_over_link(false);
        self.resize();
        self.status();
        // The places are others now.
        if self.ui().get_finding() {
            self.ui().invoke_sought(false);
        }
    }

    /// How the bytes stand in hex.
    fn set_order(&self, app: &App, group: usize, big: bool) {
        let settings = &mut app.cfg.borrow_mut().settings;
        (settings.hex_group, settings.hex_big_endian) = (group, big);
        self.ui().set_hex_group(group as i32);
        self.ui().set_hex_big(big);
        self.grid.borrow_mut().set_order(group, big);
        self.paint();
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
        let end = self.with(|c| c.last());
        self.select(Pos::default(), end);
        self.message.borrow_mut().clear();
        self.paint();
        if let Some((read, count)) = self.pages(|p| (p.text().pages(), p.count())).filter(|(a, b)| a < b) {
            self.say(format!("{}: {read} / {count}", tr("The text is still being read, pages")));
        }
    }

    /// Whether there is a text whose size can be changed: not a picture, not
    /// pages of a document and not a model.
    fn is_text(&self) -> bool {
        self.ui().get_mode() != 2 && self.pages(|_| ()).is_none() && self.solid(|_| ()).is_none()
    }

    /// Changes the size of the text for this and all the next files; 0 gives it
    /// the size that everything has.
    fn resize_text(&self, app: &App, by: i32) {
        let size = change_size(app, by);
        self.font_size.set(size);
        self.resize();
        self.say(format!("{}: {size}", tr("Text size")));
    }

    fn rescale(&self, app: &App, kind: i32) {
        if self.ui().get_mode() == 2 {
            match kind {
                1 => self.zoom_picture(1.25),
                -1 => self.zoom_picture(0.8),
                _ => self.ui().set_zoom(if kind == 2 { 1.0 } else { 0.0 }),
            }
            return;
        }
        if self.is_text() {
            return self.resize_text(app, kind);
        }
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
    fn zoom_at(&self, app: &App, delta: f32, x: f32, y: f32) {
        if self.ui().get_mode() == 2 {
            return self.zoom_picture(1.2f32.powf(delta / 60.0));
        }
        if self.is_text() {
            if let Some(by) = turned(&self.turned, delta) {
                self.resize_text(app, by);
            }
            return;
        }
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
        let series = self.series.borrow().clone().filter(|s| s.items.len() > 1);
        if let Some(s) = &series {
            let image = self.ui().get_mode() == 2 || !self.is_ready();
            match name {
                "N" | "Ctrl+Right" => return { s.step(app, true); true },
                "P" | "Ctrl+Left" => return { s.step(app, false); true },
                // There is nothing to be scrolled through.
                "PgDn" | "Space" if image => return { s.step(app, true); true },
                "PgUp" | "Backspace" if image => return { s.step(app, false); true },
                _ => {}
            }
        }
        if !self.is_ready() {
            return false;
        }
        let is_image = self.ui().get_mode() == 2;
        let is_paged = self.pages(|_| ()).is_some();
        let is_solid = self.solid(|_| ()).is_some();
        let is_hex = self.ui().get_mode() == 1;
        let (group, big) = (self.ui().get_hex_group() as usize, self.ui().get_hex_big());
        // These mean the same with Ctrl.
        let name = match name.strip_prefix("Ctrl+") {
            Some(sign @ ("+" | "=" | "-" | "0")) => sign,
            _ => name,
        };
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
            "R" if is_image => self.turn_picture(true),
            "L" if is_image => self.turn_picture(false),
            "+" | "=" => self.rescale(app, 1),
            "-" => self.rescale(app, -1),
            "0" => self.rescale(app, 0),
            "9" if is_paged || is_image => self.rescale(app, 2),
            "G" if is_hex => self.set_order(app, if group == 8 { 1 } else { group * 2 }, big),
            "B" if is_hex && group > 1 => self.set_order(app, group, !big),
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
                let anchor = self.selection.borrow().anchor.0;
                let here = if shift { self.with(|c| c.reach(anchor, x, y, &self.fonts)) } else { hit() };
                let bytes = self.with(|c| c.is_bytes());
                let mut s = self.selection.borrow_mut();
                let again = s.press.is_some_and(|(t, px, py)| {
                    t.elapsed() < Duration::from_millis(500) && (x - px).abs() + (y - py).abs() < 5.0
                });
                s.unit = match s.unit {
                    _ if bytes => Unit::Word,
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
        let anchor = self.selection.borrow().anchor.0;
        let head = self.with(|c| c.reach(anchor, x, y, &self.fonts));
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
        on!(on_opening, |v, app| v.opening());
        on!(on_sought, |v, app, typed| v.sought(typed));
        on!(on_limit, |v, app| {
            v.limit(!v.ui().get_limited());
            v.sought(false);
        });
        on!(on_set_group, |v, app, group| v.set_order(&app, group as usize, v.ui().get_hex_big()));
        on!(on_set_big, |v, app, big| v.set_order(&app, v.ui().get_hex_group() as usize, big));
        on!(on_copy, |v, app| v.copy());
        on!(on_select_all, |v, app| v.select_all());
        on!(on_edit, |v, app| edit(&app, &v.path));
        on!(on_step, |v, app, forward| {
            let series = v.series.borrow().clone();
            if let Some(s) = series {
                s.step(&app, forward);
            }
        });
        on!(on_turn_picture, |v, app, right| v.turn_picture(right));
        on!(on_zoomed, |v, app| {
            if v.ui().get_mode() == 2 {
                v.status();
            }
        });
        on!(on_open_outside, |v, app| {
            if let Err(e) = fsutil::open_default(&v.path) {
                v.say(ops::describe(&e));
            }
        });
        on!(on_resized, |v, app, _w, _h| v.resize());
        on!(on_wheel, |v, app, x, y| v.scroll(x, y));
        on!(on_rescale, |v, app, kind| v.rescale(&app, kind));
        on!(on_zoom_at, |v, app, delta, x, y| v.zoom_at(&app, delta, x, y));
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
        self.tell_count();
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
        let new = !same(&self.sought.replace(Some(needle.clone())), &Some(needle.clone()));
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
        let lines = match self.lines() {
            Ok(Some(lines)) => lines,
            Ok(None) => {
                let hit = match &*self.preview.borrow() {
                    Some(Preview::Markdown(article)) => search(article, &needle, from, back, &stop),
                    _ => None,
                };
                return self.found(&needle.text, hit);
            }
            Err(e) => return self.say(commander_core::ops::describe(&e)),
        };
        self.say(tr("Searching…"));
        let (send, answer) = std::sync::mpsc::channel();
        let text = needle.text.clone();
        std::thread::spawn(move || {
            let hit = search(&*lines, &needle, from, back, &stop);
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

/// The smallest and the largest text of the viewer.
const SMALLEST: f32 = 7.0;
const LARGEST: f32 = 40.0;

/// The size of the text in the viewer and in the editor.
fn text_size(s: &Settings) -> f32 {
    if s.viewer_font_size > 0.0 { s.viewer_font_size.clamp(SMALLEST, LARGEST) } else { s.font_size }
}

/// Remembers a larger or a smaller size and returns it.
fn change_size(app: &App, by: i32) -> f32 {
    let settings = &mut app.cfg.borrow_mut().settings;
    settings.viewer_font_size = match by {
        0 => 0.0,
        _ => (text_size(settings).round() + by as f32).clamp(SMALLEST, LARGEST),
    };
    text_size(settings)
}

/// Adds up how far the wheel has been turned, because a touchpad sends many
/// small steps. Returns the direction once it is far enough.
fn turned(sum: &Cell<f32>, delta: f32) -> Option<i32> {
    let way = sum.get() + delta;
    let far = way.abs() >= 30.0;
    sum.set(if far { 0.0 } else { way });
    far.then_some(way.signum() as i32)
}

/// Whether the same is looked for.
fn same(a: &Option<Arc<Needle>>, b: &Option<Arc<Needle>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.text == b.text && a.rules == b.rules && a.within == b.within,
        _ => false,
    }
}

/// What the status says about an Intel HEX file.
fn about(m: &Memory) -> Vec<String> {
    let areas = m.areas();
    let count = areas.len();
    let (first, last) = areas.fold((u64::MAX, 0), |(a, b), (from, to)| (a.min(from), b.max(to)));
    let mut parts = vec![
        "Intel HEX".to_string(),
        format!("{}: {first:08X}–{last:08X}", tr("Addresses")),
        format!("{}: {}", tr("Bytes in the memory"), format::grouped(m.size())),
    ];
    if count > 1 {
        parts.push(format!("{}: {}", tr("Areas"), format::grouped(count as u64)));
    }
    if m.unit > 1 {
        parts.push(format!("{}: {}", tr("Bytes at an address"), m.unit));
    }
    if let Some(at) = m.start {
        parts.push(format!("{}: {at:08X}", tr("Start of the program")));
    }
    if let Some(line) = m.error {
        parts.push(format!("{}: {line}", tr("Mistake in the line")));
    }
    parts
}

// ---------------------------------------------------------------- Editor

type Then = Box<dyn FnOnce()>;

/// What is looked for in the editor and where it is.
#[derive(Default)]
struct Hunt {
    needle: Option<Needle>,
    /// The text with its real tabs, the places in it and in the shown text.
    text: String,
    places: Vec<Range<usize>>,
    shown: Vec<Range<usize>>,
    /// Where the lines of the shown text begin.
    lines: Vec<usize>,
    /// The part of the shown text that the search does not leave, and what is
    /// searched in the text itself.
    part: Option<Range<usize>>,
    whole: Range<usize>,
    /// The text has been changed since then.
    old: bool,
}

/// A replacement is two steps for the text field: one text is taken out, another
/// one is put in. These are the texts before, between and after them.
struct Swap {
    before: u64,
    between: u64,
    after: u64,
    /// Where the cursor belongs after it, if a lot has been replaced.
    at: Option<usize>,
}

fn print(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

struct Editor {
    win: EditorWindow,
    path: RefCell<PathBuf>,
    doc: RefCell<TextDoc>,
    tabs: Cell<Tabs>,
    dirty: Cell<bool>,
    /// The text that is in the file, as it is shown, and how it is written there.
    kept: RefCell<(SharedString, &'static str, bool)>,
    hunt: RefCell<Hunt>,
    marks: Rc<VecModel<PageBox>>,
    swaps: RefCell<Vec<Swap>>,
    /// The text after the last change: its print (while there are swaps) and length.
    now: Cell<(u64, usize)>,
    turned: Cell<f32>,
    /// What follows when the user has decided about another version of the file.
    after: RefCell<Option<Then>>,
    sight: RefCell<Sight>,
    runs: Rc<VecModel<PageRun>>,
    numbers: Rc<VecModel<PageRun>>,
    /// Finds the colours, a little at a time.
    painting: Timer,
}

/// What is needed to draw the visible part of the text.
#[derive(Default)]
struct Sight {
    /// The shown text after the last change and where its lines begin.
    text: SharedString,
    lines: Vec<usize>,
    colours: Option<Colours>,
    /// The width of a usual letter and of the font that it was measured for.
    cell: (f32, f32),
}

/// Longer texts stay without colours while they are being edited.
const COLOUR_LIMIT: usize = 1 << 20;

fn starts(text: &str) -> Vec<usize> {
    let ends = text.bytes().enumerate().filter(|(_, b)| *b == b'\n');
    std::iter::once(0).chain(ends.map(|(i, _)| i + 1)).collect()
}

/// The line without its end.
fn line_at<'t>(text: &'t str, lines: &[usize], n: usize) -> &'t str {
    let end = lines.get(n + 1).map_or(text.len(), |e| e - 1);
    lines.get(n).and_then(|from| text.get(*from..end)).unwrap_or_default()
}

impl Sight {
    /// Takes the text after a change. Tells the colours which lines are new.
    fn learn(&mut self, text: SharedString) {
        let (old, new) = (self.text.as_bytes(), text.as_bytes());
        let lines = starts(&text);
        if let Some(c) = &mut self.colours {
            let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
            let room = old.len().min(new.len()) - head;
            let tail = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
            // The lines with the first and with the last changed byte.
            let line = |lines: &[usize], at: usize| lines.partition_point(|l| *l <= at) - 1;
            let first = line(&self.lines, head);
            let (before, after) = (line(&self.lines, old.len() - tail), line(&lines, new.len() - tail));
            c.change(first, before + 1 - first, after + 1 - first);
        }
        (self.text, self.lines) = (text, lines);
    }

    /// Another text, or the same one under another name.
    fn start(&mut self, name: &Path, text: SharedString, tabs: Tabs) {
        self.lines = starts(&text);
        let long = self.lines.windows(2).any(|l| l[1] - l[0] > 4000);
        self.colours = None;
        if text.len() <= COLOUR_LIMIT && !long {
            // The name may be wrong or say nothing, as in the viewer.
            let head = tabs.hide(&text[..text.floor_char_boundary(2 * detect::HEAD)]);
            let name = detect::typed(name, &head);
            self.colours = Colours::new(&name, &tabs.hide(line_at(&text, &self.lines, 0)), self.lines.len());
        }
        self.text = text;
    }
}

impl Child for Editor {
    fn close(&self) {
        self.painting.stop();
        let _ = self.win.hide();
    }

    fn window(&self) -> &slint::Window {
        self.win.window()
    }

    fn restyle(&self, app: &App) {
        crate::dress!(app, self.win);
        self.set_size(text_size(&app.cfg.borrow().settings));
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
        win.set_text_size(text_size(&app.cfg.borrow().settings));
        win.set_gutter(if app.cfg.borrow().settings.line_numbers { 1.0 } else { 0.0 });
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
            kept: Default::default(),
            hunt: Default::default(),
            marks: Default::default(),
            swaps: Default::default(),
            now: Default::default(),
            turned: Default::default(),
            after: Default::default(),
            sight: Default::default(),
            runs: Default::default(),
            numbers: Default::default(),
            painting: Timer::default(),
        });
        e.keep();
        e.now.set((0, e.win.get_text().len()));
        e.win.set_marks(e.marks.clone().into());
        e.win.set_runs(e.runs.clone().into());
        e.win.set_line_numbers(e.numbers.clone().into());
        e.sight.borrow_mut().lines = starts(&e.win.get_text());
        e.sight.borrow_mut().text = e.win.get_text();
        e.connect(app);
        e.title();
        crate::dress!(app, e.win);
        crate::place::place(e.win.window(), Some(app.win.window()), (920, 680));
        #[cfg(all(unix, not(target_os = "macos")))]
        crate::modifiers::watch(e.win.window());
        let _ = e.win.show();
        crate::dress!(app, e.win);
        e.paint();
        keep(app, e.clone());
        // The languages are loaded only once.
        background(commander_core::highlight::prepare, move |_, ()| e.colour());
    }

    /// Finds the colours of the whole text again.
    fn colour(self: &Rc<Self>) {
        self.sight.borrow_mut().start(&self.path.borrow(), self.win.get_text(), self.tabs.get());
        self.win.set_coloured(self.sight.borrow().colours.is_some());
        self.look_at_colours();
    }

    /// Finds colours for a moment, then lets the window work and goes on.
    fn look_at_colours(self: &Rc<Self>) {
        if self.sight.borrow().colours.is_none() {
            return self.paint();
        }
        let more = {
            let sight = &mut *self.sight.borrow_mut();
            let (text, lines, tabs) = (&sight.text, &sight.lines, self.tabs.get());
            let start = Instant::now();
            let line = |n: usize| tabs.hide(line_at(text, lines, n));
            let colours = sight.colours.as_mut();
            colours.is_some_and(|c| c.work(line, || start.elapsed() > Duration::from_millis(7)))
        };
        self.paint();
        if !more {
            return self.painting.stop();
        }
        if !self.painting.running() {
            let e = Rc::downgrade(self);
            self.painting.start(TimerMode::Repeated, Duration::from_millis(16), move || {
                if let Some(e) = e.upgrade() {
                    e.look_at_colours();
                }
            });
        }
    }

    /// The width of a usual letter.
    fn cell(&self) -> f32 {
        let size = self.win.get_text_size();
        let mut sight = self.sight.borrow_mut();
        if sight.cell.1 != size {
            sight.cell = (self.measure(&"0".repeat(64)) / 64.0, size);
        }
        sight.cell.0
    }

    fn measure(&self, text: &str) -> f32 {
        let size = self.win.get_text_size();
        self.win.invoke_measure(text.into(), size * WindowFonts::SCALE) / WindowFonts::SCALE
    }

    /// Letters that every font has are as wide as all the others.
    fn width(&self, text: &str, cell: f32) -> f32 {
        match text.chars().all(is_plain) {
            true => text.chars().count() as f32 * cell,
            false => self.measure(text),
        }
    }

    /// Draws the numbers of the visible lines, and their text if it is coloured.
    fn paint(&self) {
        let cell = self.cell();
        let sight = self.sight.borrow();
        let count = sight.lines.len();
        let height = self.win.get_text_height() / count.max(1) as f32;
        if height < 1.0 {
            return;
        }
        let (left, top) = (self.win.get_left(), self.win.get_top());
        let right = left + self.win.get_seen_width();
        // A little more than is seen, so that nothing is missing while it moves.
        let first = ((top / height).max(0.0) as usize).saturating_sub(8);
        let last = (((top + self.win.get_seen_height()) / height) as usize + 9).min(count);
        let cursor = self.win.get_cursor().max(0) as usize;
        let here = sight.lines.partition_point(|l| *l <= cursor).saturating_sub(1);
        let size = self.win.get_text_size();
        let run = |text: &str, x: f32, n: usize, tone: i32| PageRun {
            text: text.into(),
            x,
            y: n as f32 * height,
            size,
            weight: 400,
            italic: false,
            mono: true,
            tone,
        };
        let mut numbers = Vec::new();
        if self.win.get_gutter() > 0.0 {
            let digits = count.to_string().len().max(3);
            let gutter = (digits + 2) as f32 * cell;
            if self.win.get_gutter() != gutter {
                self.win.set_gutter(gutter);
            }
            for n in first..last {
                let text = (n + 1).to_string();
                let x = (digits + 1 - text.len()) as f32 * cell;
                numbers.push(run(&text, x, n, if n == here { page::tone::SECONDARY } else { page::tone::FAINT }));
            }
        }
        page::update(&self.numbers, numbers);
        let Some(colours) = &sight.colours else { return page::update(&self.runs, Vec::new()) };
        let tabs = self.tabs.get();
        let sign = tabs.sign();
        let mut runs = Vec::new();
        for n in first..last {
            let line = line_at(&sight.text, &sight.lines, n);
            let mut x = 0.0;
            let mut draw = |text: &str, tone: i32| {
                // The signs for tabulators are only a help.
                for (i, part) in text.split(sign.as_str()).enumerate() {
                    if i > 0 {
                        if x < right {
                            runs.push(run(&sign, x, n, page::tone::FAINT));
                        }
                        x += self.width(&sign, cell);
                    }
                    if part.is_empty() || x > right {
                        continue;
                    }
                    let to = x + self.width(part, cell);
                    let blank = part.len() - part.trim_start_matches(' ').len();
                    if to > left && blank < part.len() {
                        runs.push(run(&part[blank..], x + blank as f32 * cell, n, tone));
                    }
                    x = to;
                }
            };
            // The colours are those of the text with its real tabulators.
            let own = tabs.hide(line);
            let (mut from, mut now) = (0, page::tone::NORMAL);
            for (at, tone) in colours.tones(n) {
                let at = (*at).min(own.len());
                if at > from && own.is_char_boundary(at) {
                    draw(&tabs.show(&own[from..at]), now);
                    from = at;
                }
                now = crate::grid::code_colour(*tone);
            }
            draw(&tabs.show(&own[from..]), now);
        }
        page::update(&self.runs, runs);
        let before = &line_at(&sight.text, &sight.lines, here);
        let before = before.get(..cursor - sight.lines[here]).unwrap_or(before);
        self.win.set_caret(PageBox { x: self.width(before, cell), y: here as f32 * height, width: 0.0, height, kind: 0 });
    }

    fn toggle_numbers(&self, app: &App) {
        let on = self.win.get_gutter() == 0.0;
        app.cfg.borrow_mut().settings.line_numbers = on;
        // The right width is found when they are drawn.
        self.win.set_gutter(if on { 1.0 } else { 0.0 });
        self.paint();
    }

    /// Everything that is shown is in the file now.
    fn keep(&self) {
        let d = self.doc.borrow();
        self.kept.replace((self.win.get_text(), d.encoding, d.bom));
        self.dirty.set(false);
    }

    /// What has been undone need not be saved.
    fn judge(&self) {
        let (kept, d) = (self.kept.borrow(), self.doc.borrow());
        self.dirty.set((d.encoding, d.bom) != (kept.1, kept.2) || self.win.get_text() != kept.0);
    }

    fn title(&self) {
        let mark = if self.dirty.get() { "● " } else { "" };
        self.win.set_caption(format!("{mark}{} — {}", crate::packed::shown(&self.path.borrow()), tr("Edit")).into());
        let d = self.doc.borrow();
        let bom = if d.bom { " BOM" } else { "" };
        self.win.set_status(format!("{}{bom}   {}", d.encoding, d.ends()).into());
    }

    /// The same file in another encoding.
    fn reread(self: &Rc<Self>, doc: std::io::Result<TextDoc>) {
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
                self.keep();
                self.title();
                self.swaps.borrow_mut().clear();
                self.now.set((0, self.win.get_text().len()));
                self.colour();
                self.limit(false);
                self.look();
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
        self.win.set_unfit(SharedString::new());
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
        let written = (shown, doc.encoding, doc.bom);
        // Another one may have been chosen meanwhile.
        (doc.encoding, doc.bom) = (self.doc.borrow().encoding, self.doc.borrow().bom);
        *self.doc.borrow_mut() = doc;
        if let Err(e) = res {
            if let Some(u) = unfit(&e) {
                self.win.set_message(SharedString::new());
                let others = u.others.iter().take(3).map(|o| SharedString::from(*o)).collect::<Vec<_>>();
                self.win.set_others(ModelRc::new(VecModel::from(others)));
                self.win.set_unfit(format!("{u}. {}", tr("Nothing has been saved. Another encoding has them:")).into());
                *self.after.borrow_mut() = Some(then);
                return;
            }
            let Some(c) = changed(&e) else { return self.win.set_message(ops::describe(&e).into()) };
            let own = tr("Your version is only in the editor yet. Nothing has been saved.");
            self.win.set_message(SharedString::new());
            self.win.set_gone(c.gone);
            self.win.set_versions(format!("{c}. {own}").into());
            *self.after.borrow_mut() = Some(then);
            return;
        }
        // Somebody may have typed meanwhile.
        self.kept.replace(written);
        self.judge();
        self.win.set_message(SharedString::new());
        let name = fs::show_name(to.file_name().unwrap_or_default());
        let moved = self.path.replace(to.clone()) != to;
        self.title();
        if moved {
            self.win.set_status(format!("{}: {name}", tr("Saved as")).into());
        }
        // It may be a copy of a file in an archive.
        post(move |app| app.put_back(&to));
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

    /// Saves in one of the encodings that have all the letters.
    fn fit(self: &Rc<Self>, i: i32) {
        self.win.set_unfit(SharedString::new());
        self.win.invoke_focus_text();
        let then = self.after.take().unwrap_or_else(|| Box::new(|| {}));
        let name = usize::try_from(i).ok().and_then(|i| self.win.get_others().row_data(i));
        let Some(name) = name.and_then(|n| ENCODINGS.into_iter().find(|e| *e == n.as_str())) else { return };
        self.doc.borrow_mut().recode(name);
        self.win.set_encoding(encoding_index(name));
        self.title();
        let path = self.path.borrow().clone();
        self.write(path, TextDoc::save, then);
    }

    /// The text has been changed.
    fn changed(self: &Rc<Self>, app: &Weak<App>) {
        let text = self.win.get_text();
        self.sight.borrow_mut().learn(text.clone());
        self.look_at_colours();
        let (before, length) = self.now.get();
        let print = if self.swaps.borrow().is_empty() { 0 } else { print(&text) };
        self.now.set((print, text.len()));
        // One more step after a half of a replacement has been undone or done again.
        let half = |s: &Swap| s.between == print && (before == s.before || before == s.after);
        let undone = self.swaps.borrow().iter().rev().find(|s| half(s)).map(|s| before == s.after);
        if let (Some(undone), Some(app)) = (undone, app.upgrade()) {
            let e = Rc::downgrade(self);
            later(&app, move |_| match e.upgrade() {
                Some(e) if undone => e.win.invoke_undo(),
                Some(e) => e.win.invoke_redo(),
                None => {}
            });
        }
        let whole = |s: &&Swap| before == s.between && (print == s.before || print == s.after);
        let at = self.swaps.borrow().iter().rev().find(whole).and_then(|s| s.at);
        if let (Some(at), Some(app)) = (at, app.upgrade()) {
            let e = Rc::downgrade(self);
            later(&app, move |_| {
                if let Some(e) = e.upgrade() {
                    e.win.invoke_select_range(at as i32, at as i32);
                }
            });
        }
        // The part that is looked through grows or moves with the text.
        if let Some(part) = &mut self.hunt.borrow_mut().part {
            let moved = |at: usize| {
                let mut at = (at + text.len()).saturating_sub(length).min(text.len());
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                at
            };
            let cursor = self.chosen().end;
            let end = moved(part.end);
            if cursor <= part.start {
                *part = moved(part.start)..end;
            } else if cursor <= end.max(part.end) {
                part.end = end.max(part.start);
            }
        }
        if self.win.get_finding() {
            self.look();
        } else {
            self.hunt.borrow_mut().old = true;
        }
    }

    /// The selected part of the shown text.
    fn chosen(&self) -> Range<usize> {
        let (a, b) = (self.win.get_anchor().max(0) as usize, self.win.get_cursor().max(0) as usize);
        a.min(b)..a.max(b)
    }

    /// The same as for the viewer.
    fn opening(&self) {
        let part = self.chosen();
        let shown = self.win.get_text();
        let Some(chosen) = shown.get(part).filter(|c| !c.is_empty()) else { return };
        if chosen.contains('\n') {
            self.limit(true);
        } else {
            let chosen = self.tabs.get().hide(chosen);
            let Some(new) = wanted(&self.win.get_needle(), self.win.get_rules(), &chosen) else { return };
            self.win.set_needle(new.into());
        }
        self.look();
    }

    /// Only what is selected now is looked through, or everything.
    fn limit(&self, on: bool) {
        let part = Some(self.chosen()).filter(|p| on && !p.is_empty());
        self.win.set_limited(part.is_some());
        self.hunt.borrow_mut().part = part;
    }

    /// Finds all the places again: something else is wanted, or the text is new.
    fn look(&self) {
        let shown = self.win.get_text();
        let tabs = self.tabs.get();
        let needle = Needle::with(&self.win.get_needle(), rules(self.win.get_rules()));
        let mut hunt = self.hunt.borrow_mut();
        let mut new = Hunt { part: hunt.part.take(), ..Hunt::default() };
        if let Some(needle) = &needle {
            new.text = tabs.hide(&shown);
            new.whole = match &new.part {
                Some(p) => tabs.hidden(&shown, p.start)..tabs.hidden(&shown, p.end),
                None => 0..new.text.len(),
            };
            let all = needle.all_from(&new.text, new.whole.start).take_while(|p| p.end <= new.whole.end);
            new.places = all.take(COUNT_LIMIT).collect();
            new.shown = tabs.shown(&new.text, &new.places);
        }
        new.lines = starts(&shown);
        new.needle = needle;
        *hunt = new;
        drop(hunt);
        self.mark();
    }

    /// Marks the places on the screen and tells how many there are.
    fn mark(&self) {
        let hunt = self.hunt.borrow();
        if !self.win.get_finding() {
            return page::update(&self.marks, Vec::new());
        }
        let current = hunt.shown.binary_search_by_key(&self.chosen().start, |p| p.start).ok();
        let current = current.filter(|i| hunt.shown[*i] == self.chosen());
        let count = hunt.shown.len();
        let (text, failed) = match &hunt.needle {
            _ if self.win.get_needle().is_empty() => (String::new(), false),
            None => (tr("Mistake"), true),
            Some(_) => (tally(current, count, if count == COUNT_LIMIT { "+" } else { "" }, true), count == 0),
        };
        self.win.set_tally(text.into());
        self.win.set_failed(failed);
        page::update(&self.marks, self.boxes(&hunt));
    }

    fn set_size(&self, size: f32) {
        let before = self.win.get_text_size();
        if size != before {
            self.win.set_text_size(size);
            self.win.invoke_keep_place(size / before);
            self.mark();
            self.paint();
        }
    }

    /// Changes the size of the text for this and all the next files.
    fn rescale(&self, app: &App, by: i32) {
        let size = change_size(app, by);
        self.set_size(size);
        self.win.set_status(format!("{}: {size}", tr("Text size")).into());
    }

    /// The visible places and the part that is looked through.
    fn boxes(&self, hunt: &Hunt) -> Vec<PageBox> {
        let shown = self.win.get_text();
        let height = self.win.get_text_height() / hunt.lines.len().max(1) as f32;
        if height < 1.0 {
            return Vec::new();
        }
        let cell = self.cell();
        let width = |text: &str| self.width(text, cell);
        let (left, top) = (self.win.get_left(), self.win.get_top());
        let right = left + self.win.get_seen_width();
        let first = (top / height).max(0.0) as usize;
        let last = ((top + self.win.get_seen_height()) / height) as usize + 1;
        let mut out = Vec::new();
        for n in first..last.min(hunt.lines.len()) {
            let end = hunt.lines.get(n + 1).map_or(shown.len(), |e| e - 1);
            let line = hunt.lines[n]..end;
            let part = hunt.part.iter();
            let from = hunt.shown.partition_point(|p| p.end <= line.start);
            let places = hunt.shown[from..].iter().take_while(|p| p.start < line.end);
            // From the beginning of the line for the part, and then on and on.
            for (all, kind) in [(part.collect::<Vec<_>>(), kind::PART), (places.collect(), kind::FOUND)] {
                let (mut at, mut x) = (line.start, 0.0);
                for p in all {
                    let (a, b) = (p.start.clamp(line.start, line.end), p.end.clamp(line.start, line.end));
                    if a >= b || x > right {
                        continue;
                    }
                    let from = x + width(&shown[at..a]);
                    let to = from + width(&shown[a..b]);
                    (at, x) = (b, to);
                    if to > left && from < right {
                        out.push(PageBox { x: from, y: n as f32 * height, width: to - from, height, kind });
                    }
                }
            }
        }
        out
    }

    /// Goes to the next place or to the previous one; after the last one comes
    /// the first. What is `new` may be in the selected place itself.
    fn find(&self, back: bool, new: bool) {
        if self.hunt.borrow().old || self.hunt.borrow().needle.is_none() {
            self.look();
        }
        let here = self.chosen();
        let hunt = self.hunt.borrow();
        let (shown, last) = (&hunt.shown, hunt.shown.len().wrapping_sub(1));
        let i = match back {
            false => shown.partition_point(|p| p.start < if new { here.start } else { here.end }),
            true => shown.partition_point(|p| p.end <= here.start).wrapping_sub(1),
        };
        let place = shown.get(if i > last { if back { last } else { 0 } } else { i }).cloned();
        drop(hunt);
        match place {
            Some(p) => {
                self.win.invoke_select_range(p.start as i32, p.end as i32);
                self.mark();
            }
            None if self.win.get_needle().is_empty() => {
                self.win.set_finding(true);
                self.win.invoke_focus_panel(false);
            }
            None => {
                let text = format!("{}: {}", tr("Not found"), self.win.get_needle());
                self.win.set_status(text.into());
            }
        }
    }

    /// Changes the selected place and goes to the next one. If none is selected,
    /// only goes there.
    fn replace(&self) {
        if self.hunt.borrow().old {
            self.look();
        }
        let here = self.chosen();
        let new = {
            let hunt = self.hunt.borrow();
            let i = hunt.shown.iter().position(|p| *p == here);
            let with = self.win.get_with();
            let change = Change { with: &with, keep_case: self.win.get_keep_case() };
            i.zip(hunt.needle.as_ref()).and_then(|(i, n)| change.at(n, &hunt.text, &hunt.places[i]))
        };
        if let Some(new) = new {
            self.put(here, &self.tabs.get().show(&new), None);
        }
        self.find(false, false);
    }

    fn replace_all(&self) {
        if self.hunt.borrow().old {
            self.look();
        }
        let here = self.chosen().start;
        let (part, new, count) = {
            let hunt = self.hunt.borrow();
            let (Some(first), Some(needle)) = (hunt.places.first(), &hunt.needle) else { return };
            let with = self.win.get_with();
            let change = Change { with: &with, keep_case: self.win.get_keep_case() };
            // There may be more places than have been counted.
            let part = first.start..hunt.whole.end;
            let (new, count) = change.all(needle, &hunt.text, part.clone());
            (self.tabs.get().shown(&hunt.text, &[part]).remove(0), new, count)
        };
        self.put(part, &self.tabs.get().show(&new), Some(here));
        self.win.invoke_select_range(here as i32, here as i32);
        self.mark();
        self.win.set_status(format!("{}: {}", tr("Replaced"), format::grouped(count as u64)).into());
    }

    /// Types a text in the place of another one, so that this can be undone. The
    /// cursor may belong to another place then.
    fn put(&self, part: Range<usize>, new: &str, at: Option<usize>) {
        let before = self.win.get_text();
        let (left, right) = (&before[..part.start], &before[part.end..]);
        let after = [left, new, right].concat();
        if after == before.as_str() {
            return;
        }
        let swap = Swap { before: print(&before), between: print(&[left, right].concat()), after: print(&after), at };
        self.win.invoke_select_range(part.start as i32, part.end as i32);
        self.win.invoke_focus_text();
        // Nothing instead of something is only one step.
        let text = SharedString::from(if new.is_empty() { "\u{7f}" } else { new });
        let window = self.win.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        if self.win.get_text() != after.as_str() {
            // There are signs in the text that cannot be typed.
            self.win.set_text(after.into());
            self.win.invoke_edited();
        } else if !new.is_empty() {
            self.now.set((swap.after, after.len()));
            self.swaps.borrow_mut().push(swap);
        }
    }

    /// The bar with the choice stays under the window with the differences.
    fn compare(&self) {
        let path = self.path.borrow().clone();
        let (encoding, mine) = (self.doc.borrow().encoding, self.tabs.get().hide(&self.win.get_text()));
        let titles = (format!("{}: {}", tr("In the file"), fs::show(&path)), tr("In the editor"));
        let work = move || TextDoc::load(&path, Some(encoding)).map(|there| (there.text, mine));
        let win = self.win.as_weak();
        background(work, move |app, texts| match texts {
            Ok((there, mine)) => crate::diff::compare_texts(app, (titles.0, there), (titles.1, mine)),
            Err(e) => {
                if let Some(w) = win.upgrade() {
                    w.set_message(ops::describe(&e).into());
                }
            }
        });
    }

    fn connect(self: &Rc<Self>, app: &Rc<App>) {
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_edited(move || {
            let e = e.upgrade().unwrap();
            if let Some((text, at)) = e.tabs.get().repair(&e.win.get_text()) {
                e.win.set_text(text.into());
                e.win.invoke_select_range(at as i32, at as i32);
            }
            e.judge();
            e.title();
            e.changed(&a);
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
                e.doc.borrow_mut().recode(name);
                e.judge();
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
        self.win.on_find(move |back| e.upgrade().unwrap().find(back, false));
        let e = Rc::downgrade(self);
        self.win.on_moved(move || {
            if let Some(e) = e.upgrade() {
                e.mark();
                e.paint();
            }
        });
        let e = Rc::downgrade(self);
        self.win.on_opening(move || e.upgrade().unwrap().opening());
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_rescale(move |by| e.upgrade().unwrap().rescale(&a.upgrade().unwrap(), by));
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_zoom(move |delta| {
            let (Some(e), Some(app)) = (e.upgrade(), a.upgrade()) else { return };
            if let Some(by) = turned(&e.turned, delta) {
                e.rescale(&app, by);
            }
        });
        let e = Rc::downgrade(self);
        self.win.on_sought(move |typed| {
            let e = e.upgrade().unwrap();
            if !e.win.get_finding() {
                e.limit(false);
            }
            e.look();
            if typed && !e.hunt.borrow().places.is_empty() {
                e.find(false, true);
            }
        });
        let e = Rc::downgrade(self);
        self.win.on_limit(move || {
            let e = e.upgrade().unwrap();
            e.limit(!e.win.get_limited());
            e.look();
        });
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_replace(move |all| {
            // The new text is typed, which cannot be done inside of another event.
            let e = e.clone();
            later(&a.upgrade().unwrap(), move |_| {
                let Some(e) = e.upgrade() else { return };
                if all { e.replace_all() } else { e.replace() }
                e.win.invoke_focus_panel(true);
            });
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
        self.win.on_toggle_numbers(move || {
            if let (Some(e), Some(app)) = (e.upgrade(), a.upgrade()) {
                e.toggle_numbers(&app);
            }
        });
        let (e, a) = (Rc::downgrade(self), Rc::downgrade(app));
        self.win.on_fit(move |i| {
            // The button goes with its bar.
            let e = e.clone();
            later(&a.upgrade().unwrap(), move |_| {
                if let Some(e) = e.upgrade() {
                    e.fit(i);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_text_is_searched_for() {
        let plain = FindRules::default();
        assert_eq!(wanted("", plain.clone(), "word"), Some("word".into()));
        assert_eq!(wanted("other", plain.clone(), "word"), Some("word".into()));
        // This has just been found, perhaps with other letters.
        assert_eq!(wanted("word", plain.clone(), "WORD"), None);
        assert_eq!(wanted("word", FindRules { match_case: true, ..plain.clone() }, "WORD"), Some("WORD".into()));
        for odd in ["", "  ", "a\nb", &"x".repeat(201)] {
            assert_eq!(wanted("word", plain.clone(), odd), None);
        }
        assert_eq!(wanted("w+", FindRules { regex: true, ..plain }, "word"), None);
    }

    #[test]
    fn pictures_are_turned() {
        // 1 2 3
        // 4 5 6
        let old = [1, 2, 3, 4, 5, 6];
        let turned = |n| turned_pixels(&old, 3, Turn::of(n));
        assert_eq!(turned(1), (vec![1, 2, 3, 4, 5, 6], 3));
        assert_eq!(turned(2), (vec![3, 2, 1, 6, 5, 4], 3));
        assert_eq!(turned(3), (vec![6, 5, 4, 3, 2, 1], 3));
        assert_eq!(turned(4), (vec![4, 5, 6, 1, 2, 3], 3));
        assert_eq!(turned(5), (vec![1, 4, 2, 5, 3, 6], 2));
        assert_eq!(turned(6), (vec![4, 1, 5, 2, 6, 3], 2));
        assert_eq!(turned(7), (vec![6, 3, 5, 2, 4, 1], 2));
        assert_eq!(turned(8), (vec![3, 6, 2, 5, 1, 4], 2));
    }

    /// The colours in the editor stay those of the text, whatever is changed in it.
    #[test]
    fn colours_follow_the_changes() {
        let tabs = Tabs::new("");
        let all = |s: &mut Sight| {
            let Sight { text, lines, colours, .. } = s;
            let c = colours.as_mut().unwrap();
            assert!(!c.work(|n| tabs.hide(line_at(text, lines, n)), || false));
            (0..lines.len()).map(|n| c.tones(n).to_vec()).collect::<Vec<_>>()
        };
        let mut s = Sight::default();
        let name = Path::new("a.rs");
        s.start(name, "fn a() {}\nlet b = 1;\n".into(), tabs);
        all(&mut s);
        let texts = [
            "fn a() {}\nlet b = 12;\n",
            "fn a() {}\n/*let b = 12;\n",
            "fn a() {}\n/*let b = 12;\n\nx */ let",
            "fn a() {}\n/*let b = 12;\n\n\nx */ let",
            "x */ let",
            "",
            "\n",
            "\n\n",
            "\n",
            "/*\nlet\nlet\nlet\n",
            "/*\nlet\nlet\n",
            "\nlet\nlet\n",
            "let\nпривет\n// при",
            "let\nпривит\n// при",
        ];
        for text in texts {
            s.learn(text.into());
            let mut new = Sight::default();
            new.start(name, text.into(), tabs);
            assert_eq!(s.lines, new.lines);
            assert_eq!(all(&mut s), all(&mut new), "{text:?}");
        }
    }

    /// The editor looks at the contents, too, and not only at the name.
    #[test]
    fn colours_of_files_with_wrong_names() {
        // Whether the second line begins with a keyword.
        let is_code = |name: &str, text: &str| {
            let (mut s, tabs) = (Sight::default(), Tabs::new(text));
            s.start(Path::new(name), tabs.show(text).into(), tabs);
            let Sight { text, lines, colours, .. } = &mut s;
            colours.as_mut().is_some_and(|c| {
                assert!(!c.work(|n| tabs.hide(line_at(text, lines, n)), || false));
                c.tones(1).first() == Some(&(0, commander_core::highlight::Tone::Keyword))
            })
        };
        let code = "`timescale 1ns/1ps\nmodule top(\n\tinput clk);\nendmodule\n";
        for name in ["a.v", "a.png", "a.v.bak", "a"] {
            assert!(is_code(name, code), "{name}");
        }
        // A log has colours of its own, and words have none.
        assert!(!is_code("a.log", code) && !is_code("a.png", "Only words.\nmodule\n"));
    }

    #[test]
    fn small_steps_of_the_wheel_add_up() {
        let sum = Cell::new(0.0);
        assert_eq!([12.0, 12.0, 12.0].map(|d| turned(&sum, d)), [None, None, Some(1)]);
        assert_eq!([-20.0, -20.0, 5.0].map(|d| turned(&sum, d)), [None, Some(-1), None]);
        assert_eq!(turned(&sum, 60.0), Some(1));
    }
}
