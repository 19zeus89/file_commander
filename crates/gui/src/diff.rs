//! Two files side by side: texts line by line, everything else byte by byte. Texts
//! can be changed here, if the user allows it.

use crate::app::{background, later, App, Child};
use crate::tools::{new_window, window};
use crate::viewer::forget;
use commander_core::compare::{self, Binary, Bytes, Ignore, Pair, Patch, Rows, Sought, Text};
use commander_core::lines::{Needle, Rules};
use commander_core::ops::describe;
use commander_core::view::{changed, TextDoc, ENCODINGS};
use commander_core::{format, fs, tr, vfs};
use commander_ui::{DiffPart, DiffRow, DiffSide, DiffWindow};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Characters of a line that are shown at most.
const WIDE: usize = 600;
/// Lines that can be typed at once.
const TYPED: usize = 2000;

#[derive(Clone, Default)]
enum Source {
    #[default]
    None,
    File(PathBuf),
    /// Something in the program, with its title.
    Text(String, String),
}

#[derive(Default)]
struct Side {
    source: Source,
    /// The encoding that the user wants.
    encoding: Option<&'static str>,
    doc: Option<TextDoc>,
    text: Arc<Text>,
    /// As it is in the file.
    kept: Arc<Text>,
    dirty: bool,
}

enum Loaded {
    Texts([(Option<TextDoc>, Arc<Text>); 2], Rows, bool),
    Binary(Binary),
}

/// What the question over the window is about.
#[derive(Clone)]
enum Ask {
    /// Write both files? And close the window then.
    Save(bool),
    Leave,
    /// Another program has written to the file of a side.
    Changed(usize, bool),
    /// The changes get lost by this.
    Lose(Next),
}

#[derive(Clone)]
enum Next {
    Load,
    Open(usize, Source),
    Encoding(usize, &'static str),
    Swap,
    Mode(bool),
}

struct DiffTool {
    win: DiffWindow,
    app: Weak<App>,
    sides: RefCell<[Side; 2]>,
    rows: RefCell<Rows>,
    binary: RefCell<Option<Arc<Binary>>>,
    /// What the user wants; otherwise the files decide.
    wanted: Cell<Option<bool>>,
    model: Rc<VecModel<DiffRow>>,
    /// The first shown row, and parts of one that the wheel has left.
    top: Cell<u64>,
    rest: Cell<f32>,
    row: Cell<u64>,
    column: Cell<usize>,
    /// Characters of the longest line.
    widest: Cell<usize>,
    /// Found bytes: right side, place.
    hit: RefCell<Option<compare::Found>>,
    undo: RefCell<Vec<(usize, Patch)>>,
    verdict: RefCell<String>,
    ask: RefCell<Option<Ask>>,
    turn: Cell<u64>,
    cancel: RefCell<Arc<AtomicBool>>,
    timer: Timer,
}

window!(DiffTool, DiffWindow, (1200, 760), |this| {
    this.cancel.borrow().store(true, Ordering::Relaxed);
    this.timer.stop();
});

/// Two marked files of the panel, or the current one and that with the same name in
/// the other panel, or the files under both cursors.
pub fn compare_files(app: &Rc<App>) {
    let side = app.active.get();
    let current = |s: usize| {
        app.with_tab(s, |t| {
            t.current().filter(|e| !e.is_dir() && !t.location.is_archive()).map(|e| e.path.clone())
        })
    };
    let marked: Vec<PathBuf> =
        app.targets().into_iter().filter(|e| !e.is_dir()).map(|e| e.path).collect();
    let mut pair = [Source::None, Source::None];
    match &marked[..] {
        [a, b] if !app.location(side).is_archive() => pair = [a, b].map(|p| Source::File(p.clone())),
        _ => {
            let other = 1 - side;
            let mine = current(side);
            let there = (!app.location(other).is_archive()).then(|| app.location(other).work_dir());
            let twin = mine.as_ref().and_then(|p| Some(there?.join(p.file_name()?))).filter(|p| fs::metadata(p).is_ok_and(|m| m.is_file()));
            let second = twin.or_else(|| current(other)).filter(|p| Some(p) != mine.as_ref());
            pair[side] = mine.map_or(Source::None, Source::File);
            pair[other] = second.map_or(Source::None, Source::File);
        }
    }
    open(app, pair);
}

pub fn compare_pair(app: &Rc<App>, a: PathBuf, b: PathBuf) {
    open(app, [Source::File(a), Source::File(b)]);
}

/// The titles tell what the sides are.
pub fn compare_texts(app: &Rc<App>, left: (String, String), right: (String, String)) {
    open(app, [Source::Text(left.0, left.1), Source::Text(right.0, right.1)]);
}

fn open(app: &Rc<App>, sources: [Source; 2]) {
    let win = new_window!(app, DiffWindow);
    win.set_caption(tr("Compare by contents").into());
    win.set_encodings(ModelRc::new(VecModel::from(ENCODINGS.map(SharedString::from).to_vec())));
    win.set_can_browse(cfg!(windows));
    let model = Rc::new(VecModel::default());
    win.set_rows(ModelRc::from(model.clone()));
    let t = Rc::new(DiffTool {
        win,
        app: Rc::downgrade(app),
        sides: RefCell::new(sources.map(|source| Side { source, ..Default::default() })),
        rows: Default::default(),
        binary: Default::default(),
        wanted: Cell::new(None),
        model,
        top: Cell::new(0),
        rest: Cell::new(0.0),
        row: Cell::new(0),
        column: Cell::new(0),
        widest: Cell::new(0),
        hit: Default::default(),
        undo: Default::default(),
        verdict: Default::default(),
        ask: Default::default(),
        turn: Cell::new(0),
        cancel: Default::default(),
        timer: Timer::default(),
    });
    /// Calls a method of the tool when the event is over.
    macro_rules! on {
        ($event:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
            let (me, app) = (Rc::downgrade(&t), Rc::downgrade(app));
            t.win.$event(move |$($arg),*| {
                let me = me.clone();
                let Some(app) = app.upgrade() else { return };
                later(&app, move |_| {
                    if let Some($me) = me.upgrade() {
                        $body
                    }
                });
            });
        }};
    }
    on!(on_open, |me, side, path| {
        let source = match path.trim() {
            "" => Source::None,
            p => Source::File(vfs::resolve_input(Path::new(""), p)),
        };
        me.risky(Next::Open(side as usize, source))
    });
    on!(on_browse, |me, side| me.browse(side as usize));
    on!(on_set_encoding, |me, side, i| {
        if let Some(name) = ENCODINGS.get(i as usize) {
            me.risky(Next::Encoding(side as usize, name));
        }
    });
    on!(on_swap_sides, |me| me.risky(Next::Swap));
    on!(on_set_binary, |me, on| me.risky(Next::Mode(on)));
    on!(on_reload, |me| me.risky(Next::Load));
    on!(on_set_ignore, |me| me.compare());
    on!(on_next, |me, forward| me.next(forward));
    on!(on_find, |me, back| me.find(back));
    on!(on_copy_block, |me, from| me.copy(from as usize));
    on!(on_edit_block, |me, side| me.edit(side as usize));
    on!(on_typed_done, |me, ok| me.typed(ok));
    on!(on_undo, |me| me.undo());
    on!(on_save, |me| me.ask_save(false));
    on!(on_answer, |me, i| me.answer(i));
    // Moving has to be quick.
    macro_rules! now {
        ($event:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
            let me = Rc::downgrade(&t);
            t.win.$event(move |$($arg),*| {
                if let Some($me) = me.upgrade() {
                    $body
                }
            });
        }};
    }
    now!(on_visible_rows, |me, _n| me.paint());
    now!(on_scroll, |me, by| {
        let by = by + me.rest.get();
        me.rest.set(by.fract());
        me.scroll_to(me.top.get() as f64 + by.trunc() as f64);
    });
    now!(on_slide, |me, vertical, at| {
        if vertical {
            me.scroll_to(at as f64 * me.count().saturating_sub(me.fit()) as f64);
        } else {
            me.column.set((at * me.widest.get().saturating_sub(me.columns()) as f32) as usize);
            me.paint();
        }
    });
    now!(on_sideways, |me, by| {
        let most = me.widest.get().saturating_sub(me.columns());
        me.column.set((me.column.get() as i64 + by as i64).clamp(0, most as i64) as usize);
        me.paint();
    });
    now!(on_go, |me, by| me.go_to((me.row.get() as i64 + by as i64).max(0) as u64, false));
    now!(on_go_end, |me, end| me.go_to(if end { u64::MAX } else { 0 }, false));
    now!(on_clicked, |me, i| {
        if me.top.get() + (i as u64) < me.count() {
            me.go_to(me.top.get() + i as u64, false);
        }
    });
    let me = t.clone();
    t.show(app);
    me.guard(app);
    me.load(true);
}

/// The part of a line that is shown, in pieces of one kind.
fn cut(line: &str, column: usize, tone: impl Fn(usize) -> i32) -> Vec<DiffPart> {
    let mut out: Vec<(String, i32)> = Vec::new();
    let mut at = 0;
    for (i, c) in line.char_indices() {
        let wide = if c == '\t' { 4 - at % 4 } else { 1 };
        if at >= column {
            let t = tone(i);
            if out.last().is_none_or(|p| p.1 != t) {
                out.push((String::new(), t));
            }
            let text = &mut out.last_mut().unwrap().0;
            match c {
                '\t' => (0..wide).for_each(|_| text.push(' ')),
                c if c.is_control() => text.push('·'),
                c => text.push(c),
            }
        }
        at += wide;
        if at > column + WIDE {
            break;
        }
    }
    out.into_iter().map(|(text, tone)| DiffPart { text: text.into(), tone }).collect()
}

fn model(parts: Vec<DiffPart>) -> ModelRc<DiffPart> {
    ModelRc::new(VecModel::from(parts))
}

/// 16 bytes as digits and characters.
fn hex(data: &[u8], column: usize, tone: impl Fn(usize) -> i32) -> Vec<DiffPart> {
    let mut signs: Vec<(char, i32)> = Vec::new();
    let of = |i: usize| if i < data.len() { tone(i) } else { 0 };
    for i in 0..16 {
        let text = data.get(i).map_or("  ".into(), |b| format!("{b:02X}"));
        signs.extend(text.chars().map(|c| (c, of(i))));
        // The space between two bytes of one kind belongs to them.
        let same = of(i) == of(i + 1) && i < 15;
        let gap = if same { of(i) } else { 0 };
        signs.push((' ', gap));
        if i == 7 {
            signs.push((' ', gap));
        }
    }
    signs.push((' ', 0));
    signs.extend(data.iter().enumerate().map(|(i, b)| (if (32..127).contains(b) { *b as char } else { '.' }, of(i))));
    let line: String = signs.iter().map(|s| s.0).collect();
    cut(&line, column, |i| signs[i].1)
}

impl DiffTool {
    fn guard(self: &Rc<Self>, app: &Rc<App>) {
        let (me, a) = (Rc::downgrade(self), Rc::downgrade(app));
        let leave = Rc::new(move || {
            let (Some(me), Some(app)) = (me.upgrade(), a.upgrade()) else { return };
            if me.is_dirty() { me.show_ask(Ask::Leave) } else { forget(&app, &me) }
        });
        let l = leave.clone();
        self.win.on_leave(move || l());
        self.win.window().on_close_requested(move || {
            leave();
            // `forget` hides the window when nothing is lost by that.
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    fn is_dirty(&self) -> bool {
        self.sides.borrow().iter().any(|s| s.dirty)
    }

    fn count(&self) -> u64 {
        match &*self.binary.borrow() {
            Some(b) => b.rows(),
            None => self.rows.borrow().rows.len() as u64,
        }
    }

    fn fit(&self) -> u64 {
        self.win.get_room().max(1) as u64
    }

    fn columns(&self) -> usize {
        self.win.get_columns().max(1) as usize
    }

    // -------------------------------------------------------- Loading

    fn browse(&self, side: usize) {
        #[cfg(windows)]
        {
            let owner = crate::platform::handle(self.win.window());
            let path = |i: usize| match i {
                0 => self.win.get_left_path(),
                _ => self.win.get_right_path(),
            };
            let start = [side, 1 - side].map(path).into_iter().find(|p| !p.is_empty()).unwrap_or_default();
            let (win, start) = (self.win.as_weak(), PathBuf::from(start.as_str()));
            std::thread::spawn(move || {
                let Some(file) = commander_core::programs::pick_file(owner, &start, false, "") else { return };
                let _ = win.upgrade_in_event_loop(move |win| win.invoke_open(side as i32, file.display().to_string().into()));
            });
        }
        #[cfg(not(windows))]
        let _ = side;
    }

    /// Does it, or asks before if changes would get lost.
    fn risky(self: &Rc<Self>, next: Next) {
        if self.is_dirty() {
            // The fields show what is still open.
            self.heads();
            return self.show_ask(Ask::Lose(next));
        }
        let first = !matches!(next, Next::Load | Next::Encoding(..));
        match next {
            Next::Load => {}
            Next::Open(side, source) => {
                self.sides.borrow_mut()[side] = Side { source, ..Default::default() };
                self.wanted.set(None);
            }
            Next::Encoding(side, name) => self.sides.borrow_mut()[side].encoding = Some(name),
            Next::Swap => self.sides.borrow_mut().swap(0, 1),
            Next::Mode(binary) => self.wanted.set(Some(binary)),
        }
        self.load(first);
    }

    /// A new job; the one before is no longer needed.
    fn begin(&self) -> (u64, Arc<AtomicBool>) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.replace(cancel.clone()).store(true, Ordering::Relaxed);
        self.timer.stop();
        self.turn.set(self.turn.get() + 1);
        self.win.set_busy(true);
        (self.turn.get(), cancel)
    }

    /// `first`: other files, so the first difference is shown.
    fn load(self: &Rc<Self>, first: bool) {
        self.undo.borrow_mut().clear();
        self.hit.take();
        for s in self.sides.borrow_mut().iter_mut() {
            (s.doc, s.dirty, s.text, s.kept) = (None, false, Default::default(), Default::default());
        }
        self.heads();
        self.win.set_message(SharedString::new());
        self.win.set_can_undo(false);
        let sources = self.sides.borrow().each_ref().map(|s| (s.source.clone(), s.encoding));
        if sources.iter().any(|s| matches!(s.0, Source::None)) {
            self.begin();
            self.win.set_busy(false);
            self.empty(tr("Choose the second file: type its path above, or press the button with the folder."));
            return;
        }
        let ignore = self.ignore();
        let wanted = self.wanted.get();
        let (turn, _) = self.begin();
        self.win.set_status(tr("Comparing…").into());
        let work = move || -> Result<Loaded, String> {
            let files: Vec<PathBuf> = sources.iter().filter_map(|s| if let Source::File(p) = &s.0 { Some(p.clone()) } else { None }).collect();
            let binary = || match &files[..] {
                [a, b] => Binary::open(a, b).map(Loaded::Binary).map_err(|e| describe(&e)),
                _ => Err(tr("This is not a text file, or its encoding is wrong.")),
            };
            if wanted == Some(true) {
                return binary();
            }
            let mut texts = Vec::new();
            for (source, encoding) in &sources {
                let Source::File(p) = source else {
                    let Source::Text(_, raw) = source else { return Err(String::new()) };
                    texts.push((None, Arc::new(Text::new(raw.clone()))));
                    continue;
                };
                match TextDoc::load(p, *encoding) {
                    Ok(d) if d.lossy && encoding.is_none() && wanted.is_none() => return binary(),
                    Ok(d) => {
                        let raw = d.raw();
                        texts.push((Some(d), Arc::new(Text::new(raw))));
                    }
                    Err(e) if e.kind() == io::ErrorKind::FileTooLarge && wanted.is_none() => return binary(),
                    Err(e) => return Err(format!("{}\n{}", fs::show(p), describe(&e))),
                }
            }
            let rows = compare::rows(&texts[0].1, &texts[1].1, &ignore);
            let same = match &files[..] {
                _ if texts[0].1.raw() != texts[1].1.raw() => false,
                [a, b] => compare::same_content(a, b, &AtomicBool::new(false)).map_err(|e| describe(&e))?,
                _ => true,
            };
            let texts = <[_; 2]>::try_from(texts).map_err(|_| String::new())?;
            Ok(Loaded::Texts(texts, rows, same))
        };
        let me = Rc::downgrade(self);
        background(work, move |_, res| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            me.win.set_busy(false);
            match res {
                Err(e) => me.empty(e),
                Ok(Loaded::Binary(b)) => {
                    let digits = format!("{:X}", b.rows() * 16).len().max(8);
                    me.win.set_number_width(20.0 + digits as f32 * 7.5);
                    *me.binary.borrow_mut() = Some(Arc::new(b));
                    me.rows.take();
                    me.widest.set(16 * 3 + 2 + 16);
                    me.win.set_binary(true);
                    me.win.set_editing(false);
                    me.win.set_can_edit(false);
                    me.heads();
                    // The search for the first one ends together with the counting.
                    me.count_bytes();
                    me.start(first);
                }
                Ok(Loaded::Texts(texts, rows, same)) => {
                    me.binary.take();
                    let ok = texts.iter().any(|t| t.0.as_ref().is_some_and(|d| !d.lossy));
                    let most = texts[0].1.count().max(texts[1].1.count());
                    me.win.set_number_width(24.0 + most.to_string().len().max(4) as f32 * 7.5);
                    for (side, (doc, text)) in me.sides.borrow_mut().iter_mut().zip(texts) {
                        (side.doc, side.text, side.kept) = (doc, text.clone(), text);
                    }
                    me.win.set_binary(false);
                    me.win.set_can_edit(ok);
                    me.win.set_editing(me.win.get_editing() && ok);
                    *me.rows.borrow_mut() = rows;
                    me.judge(same);
                    me.heads();
                    me.start(first);
                }
            }
        });
    }

    fn empty(&self, message: String) {
        self.binary.take();
        self.rows.take();
        self.win.set_can_edit(false);
        self.win.set_editing(false);
        self.verdict.take();
        self.win.set_message(message.into());
        self.paint();
        let has = |s: &Side| !matches!(s.source, Source::None);
        self.win.set_can_choose(self.sides.borrow().iter().all(has));
        self.heads();
    }

    /// Shows the first difference.
    fn start(self: &Rc<Self>, first: bool) {
        self.win.set_can_choose(self.sides.borrow().iter().all(|s| matches!(s.source, Source::File(_))));
        if !first {
            return self.go_to(self.row.get(), false);
        }
        self.column.set(0);
        self.top.set(0);
        self.row.set(0);
        let at = self.rows.borrow().blocks.first().map(|b| b.start as u64);
        self.go_to(at.unwrap_or(0), true);
        // The first row may be a difference itself.
        let binary = self.binary.borrow().clone();
        if binary.is_some_and(|b| b.row(0).is_ok_and(|r| r.0 == r.1) && b.rows() > 0) {
            self.next(true);
        }
    }

    fn ignore(&self) -> Ignore {
        let i = self.win.get_ignore();
        Ignore { spaces: i.spaces, case: i.case, ends: i.ends }
    }

    /// Compares the texts again as they are now.
    fn compare(self: &Rc<Self>) {
        if self.binary.borrow().is_some() || self.win.get_message() != "" {
            return;
        }
        let texts = self.sides.borrow().each_ref().map(|s| s.text.clone());
        let ignore = self.ignore();
        let (turn, _) = self.begin();
        let me = Rc::downgrade(self);
        background(move || compare::rows(&texts[0], &texts[1], &ignore), move |_, rows| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            me.win.set_busy(false);
            *me.rows.borrow_mut() = rows;
            let same = {
                let s = me.sides.borrow();
                let kind = |s: &Side| s.doc.as_ref().map(|d| (d.encoding, d.bom, d.lossy));
                // Broken signs of both may stand for different bytes.
                s[0].text.raw() == s[1].text.raw() && kind(&s[0]) == kind(&s[1]) && !s[0].doc.as_ref().is_some_and(|d| d.lossy)
            };
            me.judge(same);
            me.go_to(me.row.get(), false);
        });
    }

    /// What the comparison of the texts says. Equal only by the rules is not equal.
    fn judge(&self, same: bool) {
        let (rows, sides) = (self.rows.borrow(), self.sides.borrow());
        let text = if same {
            tr("The files are identical")
        } else if !rows.blocks.is_empty() {
            format!("{}: {}", tr("Differences"), rows.blocks.len())
        } else if sides[0].text.raw() == sides[1].text.raw() {
            tr("The texts are the same, but the files are not: another encoding or mark at the beginning")
        } else {
            tr("Equal only if the marked things are ignored; the files are not identical")
        };
        let long = |t: &Text| (0..t.count()).map(|n| t.line(n).0.len()).max().unwrap_or(0);
        self.widest.set(long(&sides[0].text).max(long(&sides[1].text)));
        *self.verdict.borrow_mut() = text;
    }

    fn count_bytes(self: &Rc<Self>) {
        let Some(b) = self.binary.borrow().clone() else { return };
        let (turn, cancel) = (self.turn.get(), Arc::new(AtomicBool::new(false)));
        self.cancel.replace(cancel.clone()).store(true, Ordering::Relaxed);
        let seen = Arc::new(AtomicU64::new(0));
        let (me, s, size) = (Rc::downgrade(self), seen.clone(), b.left.size.min(b.right.size).max(1));
        *self.verdict.borrow_mut() = tr("Comparing…");
        self.timer.start(TimerMode::Repeated, Duration::from_millis(300), move || {
            if let Some(me) = me.upgrade() {
                let part = (s.load(Ordering::Relaxed) as f64 * 100.0 / size as f64).min(100.0);
                *me.verdict.borrow_mut() = format!("{} {part:.0} %", tr("Comparing…"));
                me.tell();
            }
        });
        let me = Rc::downgrade(self);
        // Another reader, so that the pages do not wait for each other.
        let paths: Vec<PathBuf> = self.sides.borrow().iter().filter_map(|s| if let Source::File(p) = &s.source { Some(p.clone()) } else { None }).collect();
        let work = move || Binary::open(&paths[0], &paths[1]).and_then(|b| b.count(&seen, &cancel));
        background(work, move |_, res| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            me.timer.stop();
            *me.verdict.borrow_mut() = match res {
                Ok((0, _)) => tr("The files are identical"),
                Ok((runs, bytes)) => format!("{}: {runs}  ·  {}: {bytes}", tr("Differences"), tr("Different bytes")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return,
                Err(e) => describe(&e),
            };
            me.tell();
        });
    }

    // -------------------------------------------------------- Showing

    /// The lines with the paths.
    fn heads(&self) {
        let sides = self.sides.borrow();
        let binary = self.binary.borrow();
        let names = sides.each_ref().map(|s| if let Source::File(p) = &s.source { p.file_name().map(fs::show_name) } else { None });
        let mut caption = tr("Compare by contents");
        if let [Some(a), Some(b)] = names {
            caption = if a == b { format!("{a} - {caption}") } else { format!("{a} ↔ {b} - {caption}") };
        }
        self.win.set_caption(caption.into());
        for (i, s) in sides.iter().enumerate() {
            let path = match &s.source {
                Source::None => String::new(),
                Source::File(p) => fs::show(p),
                Source::Text(title, _) => title.clone(),
            };
            let mut about = match (&s.doc, &*binary) {
                (Some(d), _) => {
                    let mut about = format!("{}  ·  {}  ·  {}: {}", d.encoding, d.ends(), tr("Lines"), s.text.count());
                    if d.lossy {
                        about += &format!("  ·  {}", tr("not all signs could be read"));
                    }
                    about
                }
                (None, Some(b)) => format!("{} ({})", format::human([&b.left, &b.right][i].size), [&b.left, &b.right][i].size),
                _ => String::new(),
            };
            if s.dirty {
                about = format!("{}  ·  {about}", tr("Not saved"));
            }
            let encoding = s.doc.as_ref().and_then(|d| ENCODINGS.iter().position(|e| *e == d.encoding)).map_or(-1, |i| i as i32);
            let side = DiffSide { path: path.clone().into(), fixed: matches!(s.source, Source::Text(..)), encoding, dirty: s.dirty, about: about.into() };
            if i == 0 {
                self.win.set_left(side);
                self.win.set_left_path(path.into());
            } else {
                self.win.set_right(side);
                self.win.set_right_path(path.into());
            }
        }
    }

    fn scroll_to(&self, top: f64) {
        let most = self.count().saturating_sub(self.fit());
        self.top.set((top.max(0.0) as u64).min(most));
        self.paint();
    }

    /// Puts the cursor there; `middle`: with some rows above it.
    fn go_to(&self, row: u64, middle: bool) {
        let (count, fit) = (self.count(), self.fit());
        let row = row.min(count.saturating_sub(1));
        self.row.set(row);
        let top = self.top.get();
        let top = match () {
            _ if middle && (row < top || row >= top + fit.saturating_sub(3)) => row.saturating_sub(fit / 3),
            _ if row < top => row,
            _ if row >= top + fit => row + 1 - fit,
            _ => top,
        };
        self.top.set(top.min(count.saturating_sub(fit)));
        self.paint();
    }

    fn text_needle(&self) -> Option<Needle> {
        Needle::with(&self.win.get_needle(), Rules { case: self.win.get_needle_case(), ..Default::default() })
    }

    fn sought(&self) -> Option<Result<Sought, String>> {
        let text = self.win.get_needle();
        if self.win.get_needle_hex() { Some(Sought::hex(&text)) } else { Sought::text(&text, self.win.get_needle_case()).map(Ok) }
    }

    fn paint(&self) {
        let (count, fit) = (self.count(), self.fit());
        let top = self.top.get().min(count.saturating_sub(fit));
        self.top.set(top);
        let shown = top..(top + fit).min(count);
        let rows = match &*self.binary.borrow() {
            Some(b) => self.byte_rows(b, shown),
            None => self.text_rows(shown.start as usize..shown.end as usize),
        };
        self.model.set_vec(rows);
        self.win.set_bar_size((fit as f32 / count.max(1) as f32).min(1.0));
        self.win.set_bar_at((top as f64 / count.saturating_sub(fit).max(1) as f64) as f32);
        let wide = self.widest.get();
        let columns = self.columns();
        self.win.set_side_size((columns as f32 / wide.max(1) as f32).min(1.0));
        self.win.set_side_at(self.column.get() as f32 / wide.saturating_sub(columns).max(1) as f32);
        self.tell();
    }

    fn text_rows(&self, shown: Range<usize>) -> Vec<DiffRow> {
        let (rows, sides) = (self.rows.borrow(), self.sides.borrow());
        let ignore = self.ignore();
        let needle = self.text_needle();
        let column = self.column.get();
        let at = self.row.get() as usize;
        let block = rows.block(at).map(|b| rows.blocks[b].clone()).unwrap_or(at..at + 1);
        let row = |n: usize| {
            let Pair { left, right, changed } = rows.rows[n];
            let lines = [left.map(|n| sides[0].text.line(n)), right.map(|n| sides[1].text.line(n))];
            let mut kind = match (left, right, changed) {
                (Some(_), None, _) => 2,
                (None, Some(_), _) => 3,
                (_, _, true) => 1,
                _ => 0,
            };
            let mut marks = (Vec::new(), Vec::new());
            // The ends are shown only where they matter.
            let mut ends = false;
            if let [Some(a), Some(b)] = lines {
                if changed {
                    marks = compare::parts(a.0, b.0, &ignore);
                    ends = a.1 != b.1 && !ignore.ends;
                } else if a != b {
                    kind = 4;
                }
            }
            let side = |line: Option<(&str, &str)>, marks: &[Range<usize>]| {
                let Some((text, end)) = line else { return ModelRc::default() };
                let found: Vec<Range<usize>> = needle.iter().flat_map(|n| n.all(text)).take(WIDE).collect();
                let inside = |all: &[Range<usize>], i: usize| all.iter().any(|r| r.contains(&i));
                let mut parts = cut(text, column, |i| if inside(&found, i) { 2 } else if inside(marks, i) { 1 } else { 0 });
                if ends {
                    let end = match end {
                        "\r\n" => "CRLF".into(),
                        "\n" => "LF".into(),
                        _ => tr("no line break"),
                    };
                    parts.push(DiffPart { text: format!("  {end}").into(), tone: 3 });
                }
                model(parts)
            };
            let number = |n: Option<usize>| n.map_or(SharedString::new(), |n| (n + 1).to_string().into());
            DiffRow {
                left_number: number(left),
                right_number: number(right),
                left: side(lines[0], &marks.0),
                right: side(lines[1], &marks.1),
                kind,
                chosen: block.contains(&n),
            }
        };
        shown.map(row).collect()
    }

    fn byte_rows(&self, b: &Binary, shown: Range<u64>) -> Vec<DiffRow> {
        let hit = self.hit.borrow();
        let column = self.column.get();
        let row = |n: u64| {
            let (l, r) = b.row(n).unwrap_or_default();
            let at = n * 16;
            let side = |mine: &[u8], other: &[u8], file: &Bytes, right: bool| {
                if mine.is_empty() && at >= file.size {
                    return (SharedString::new(), ModelRc::default());
                }
                let found = |i: usize| hit.as_ref().is_some_and(|h| h.right == right && h.bytes.contains(&(at + i as u64)));
                let tone = |i: usize| if found(i) { 2 } else if mine.get(i) != other.get(i) { 1 } else { 0 };
                (format!("{at:08X}").into(), model(hex(mine, column, tone)))
            };
            let (left_number, left) = side(&l, &r, &b.left, false);
            let (right_number, right) = side(&r, &l, &b.right, true);
            let kind = match () {
                _ if l == r => 0,
                _ if r.is_empty() => 2,
                _ if l.is_empty() => 3,
                _ => 1,
            };
            DiffRow { left_number, left, right_number, right, kind, chosen: n == self.row.get() }
        };
        shown.map(row).collect()
    }

    /// The line at the bottom, and what can be done here.
    fn tell(&self) {
        let rows = self.rows.borrow();
        let mut text = self.verdict.borrow().clone();
        if self.binary.borrow().is_some() {
            text += &format!("  ·  {}: {:08X}", tr("Offset"), self.row.get() * 16);
        } else if let Some(n) = rows.block(self.row.get() as usize) {
            text += &format!("  ·  {} / {}", n + 1, rows.blocks.len());
        }
        self.win.set_status(text.into());
        self.win.set_on_block(!rows.rows.is_empty() || !self.win.get_binary() && self.win.get_message() == "");
        self.win.set_can_undo(!self.undo.borrow().is_empty());
    }

    fn note(&self, text: String) {
        self.win.set_status(text.into());
    }

    // -------------------------------------------------------- Going around

    fn next(self: &Rc<Self>, forward: bool) {
        let at = self.row.get();
        let Some(b) = self.binary.borrow().clone() else {
            let to = {
                let rows = self.rows.borrow();
                let mut starts = rows.blocks.iter().map(|b| b.start as u64);
                if forward { starts.find(|s| *s > at) } else { starts.rfind(|s| *s < at) }
            };
            return match to {
                Some(to) => self.go_to(to, true),
                None => self.note(tr(if forward { "There are no more differences below" } else { "There are no more differences above" })),
            };
        };
        self.seek(
            move |cancel| b.next(at, !forward, cancel),
            move |me, to| match to {
                Some(to) => me.go_to(to, true),
                None => me.note(tr(if forward { "There are no more differences below" } else { "There are no more differences above" })),
            },
        );
    }

    /// Looks through a file that may be large.
    fn seek<T: Send + 'static>(
        self: &Rc<Self>,
        work: impl FnOnce(&AtomicBool) -> io::Result<T> + Send + 'static,
        done: impl FnOnce(&Rc<Self>, T) + 'static,
    ) {
        if self.win.get_busy() {
            return;
        }
        self.win.set_busy(true);
        let turn = self.turn.get();
        // It ends together with the counting when the window closes.
        let cancel = self.cancel.borrow().clone();
        let me = Rc::downgrade(self);
        background(move || work(&cancel), move |_, res| {
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            me.win.set_busy(false);
            match res {
                Ok(v) => done(&me, v),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => me.note(describe(&e)),
            }
        });
    }

    fn find(self: &Rc<Self>, back: bool) {
        if self.win.get_needle().is_empty() {
            return;
        }
        if let Some(b) = self.binary.borrow().clone() {
            let what = match self.sought() {
                Some(Ok(s)) => s,
                Some(Err(e)) => return self.note(e),
                None => return,
            };
            let at = self.row.get() * 16;
            // From the last found place, if the cursor is still there.
            let near = |h: &compare::Found| h.bytes.start / 16 == self.row.get();
            let from = match self.hit.borrow().as_ref().filter(|h| near(h)) {
                Some(h) if back => h.bytes.start,
                Some(h) => h.bytes.start + 1,
                None => at,
            };
            return self.seek(
                move |cancel| {
                    let hit = b.find(&what, from, back, cancel)?;
                    // From the other end again.
                    if hit.is_some() { Ok(hit) } else { b.find(&what, if back { u64::MAX } else { 0 }, back, cancel) }
                },
                |me, hit| match hit {
                    Some(h) => {
                        let row = h.bytes.start / 16;
                        *me.hit.borrow_mut() = Some(h);
                        me.go_to(row, true);
                    }
                    None => {
                        me.hit.take();
                        me.paint();
                        me.note(format!("{}: {}", tr("Not found"), me.win.get_needle()));
                    }
                },
            );
        }
        let Some(needle) = self.text_needle() else { return };
        let found = {
            let (rows, sides) = (self.rows.borrow(), self.sides.borrow());
            let has = |n: &usize| {
                let Pair { left, right, .. } = rows.rows[*n];
                left.is_some_and(|l| needle.is_in(sides[0].text.line(l).0)) || right.is_some_and(|r| needle.is_in(sides[1].text.line(r).0))
            };
            let (at, count) = (self.row.get() as usize, rows.rows.len());
            if back { (0..at.min(count)).rev().chain((at..count).rev()).find(has) } else { (at + 1..count).chain(0..(at + 1).min(count)).find(has) }
        };
        match found {
            Some(row) => {
                self.show_column(row, &needle);
                self.go_to(row as u64, true);
            }
            None => {
                self.paint();
                self.note(format!("{}: {}", tr("Not found"), needle.text));
            }
        }
    }

    /// Long lines are moved until the found place is seen.
    fn show_column(&self, row: usize, needle: &Needle) {
        let (rows, sides) = (self.rows.borrow(), self.sides.borrow());
        let Pair { left, right, .. } = rows.rows[row];
        let places = [(left, 0), (right, 1)].into_iter().filter_map(|(n, side)| {
            let line = sides[side].text.line(n?).0;
            needle.all(line).next().map(|r| line[..r.end].chars().count())
        });
        let Some(end) = places.min() else { return };
        let (column, columns) = (self.column.get(), self.columns());
        if end < column + needle.text.chars().count() || end > column + columns {
            self.column.set(end.saturating_sub(columns / 2));
        }
        if end <= columns {
            self.column.set(0);
        }
    }

    // -------------------------------------------------------- Changing

    /// The lines of both sides at the cursor: a whole difference or one row.
    fn lines(&self) -> (Range<usize>, Range<usize>) {
        let rows = self.rows.borrow();
        if rows.rows.is_empty() {
            return (0..0, 0..0);
        }
        let at = self.row.get() as usize;
        rows.lines(&rows.block(at).map(|b| rows.blocks[b].clone()).unwrap_or(at..at + 1))
    }

    fn can_change(&self, side: usize) -> bool {
        if !self.win.get_editing() || self.win.get_busy() {
            return false;
        }
        let ok = self.sides.borrow()[side].doc.as_ref().is_some_and(|d| !d.lossy);
        if !ok {
            self.note(tr("This side can only be read here"));
        }
        ok
    }

    /// The usual end of a line on a side.
    fn end(&self, side: usize) -> &'static str {
        if self.sides.borrow()[side].doc.as_ref().is_some_and(|d| d.crlf) { "\r\n" } else { "\n" }
    }

    fn apply(self: &Rc<Self>, side: usize, p: Patch) {
        let back = self.put(side, p);
        self.undo.borrow_mut().push((side, back));
        self.compare();
    }

    fn put(&self, side: usize, p: Patch) -> Patch {
        let back = {
            let mut sides = self.sides.borrow_mut();
            let s = &mut sides[side];
            let back = Arc::make_mut(&mut s.text).patch(p);
            // What has been undone need not be saved.
            s.dirty = s.text.raw() != s.kept.raw();
            back
        };
        self.heads();
        back
    }

    /// The lines of one side replace those of the other one.
    fn copy(self: &Rc<Self>, from: usize) {
        let to = 1 - from;
        if !self.can_change(to) {
            return;
        }
        let (l, r) = self.lines();
        let (mine, there) = if from == 0 { (l, r) } else { (r, l) };
        let patch = {
            let s = self.sides.borrow();
            s[to].text.take(&there, &s[from].text, &mine, self.end(to))
        };
        self.apply(to, patch);
    }

    fn edit(&self, side: usize) {
        if !self.can_change(side) {
            return;
        }
        let (l, r) = self.lines();
        let lines = if side == 0 { l } else { r };
        if lines.len() > TYPED {
            return self.note(tr("There are too many lines here, use the editor for them"));
        }
        self.win.set_typed(self.sides.borrow()[side].text.shown(&lines).into());
        let title = tr(if side == 0 { "Edit on the left" } else { "Edit on the right" });
        let first = lines.start + 1;
        let place = if lines.len() > 1 { format!("{first}–{}", lines.end) } else { first.to_string() };
        self.win.set_typing_title(format!("{title}  ·  {}: {place}", tr("Lines")).into());
        self.win.set_typing(side as i32);
    }

    fn typed(self: &Rc<Self>, ok: bool) {
        let side = self.win.get_typing();
        self.win.set_typing(-1);
        self.win.invoke_take_keys();
        let (true, Ok(side)) = (ok, usize::try_from(side)) else { return };
        let (l, r) = self.lines();
        let lines = if side == 0 { l } else { r };
        let new = self.win.get_typed();
        let patch = {
            let s = self.sides.borrow();
            if s[side].text.shown(&lines) == new.as_str() {
                return;
            }
            s[side].text.retype(&lines, &new, self.end(side))
        };
        self.apply(side, patch);
    }

    fn undo(self: &Rc<Self>) {
        if self.win.get_busy() {
            return;
        }
        let Some((side, p)) = self.undo.borrow_mut().pop() else { return };
        self.put(side, p);
        self.compare();
    }

    // -------------------------------------------------------- Questions

    fn show_ask(&self, ask: Ask) {
        let names = |only: Option<usize>| -> String {
            let sides = self.sides.borrow();
            let files = sides.iter().enumerate().filter(|(i, s)| only.map_or(s.dirty, |o| o == *i));
            let names = files.filter_map(|(_, s)| if let Source::File(p) = &s.source { Some(fs::show(p)) } else { None });
            names.collect::<Vec<_>>().join("\n")
        };
        let (title, text, answers): (_, _, &[&str]) = match &ask {
            Ask::Save(_) => ("Write the changes to the file?", names(None), &["Write", "Cancel"]),
            Ask::Leave => ("Save the changes?", names(None), &["Save", "Don't save", "Cancel"]),
            Ask::Changed(side, _) => (
                "Another program has changed the file in the meantime",
                format!("{}\n\n{}", names(Some(*side)), tr("What it has written gets lost if you replace the file.")),
                &["Replace", "Cancel"],
            ),
            Ask::Lose(_) => ("The changes are not saved and will be lost", names(None), &["Discard the changes", "Cancel"]),
        };
        self.win.set_question(tr(title).into());
        self.win.set_question_text(text.into());
        self.win.set_answers(ModelRc::new(VecModel::from(answers.iter().map(|a| tr(a).into()).collect::<Vec<SharedString>>())));
        *self.ask.borrow_mut() = Some(ask);
        self.win.set_asking(true);
        self.win.invoke_take_keys();
    }

    fn answer(self: &Rc<Self>, i: i32) {
        let Some(ask) = self.ask.take() else { return };
        self.win.set_asking(false);
        self.win.invoke_take_keys();
        match (ask, i) {
            (Ask::Save(close), 0) => self.save(None, close),
            (Ask::Leave, 0) => self.save(None, true),
            (Ask::Leave, 1) => self.close_now(),
            (Ask::Changed(side, close), 0) => self.save(Some(side), close),
            (Ask::Lose(next), 0) => {
                for s in self.sides.borrow_mut().iter_mut() {
                    s.dirty = false;
                }
                self.risky(next);
            }
            _ => {}
        }
    }

    fn close_now(self: &Rc<Self>) {
        if let Some(app) = self.app.upgrade() {
            forget(&app, self);
        }
    }

    fn ask_save(&self, close: bool) {
        if self.is_dirty() && !self.win.get_busy() {
            self.show_ask(Ask::Save(close));
        }
    }

    /// `over`: the file of this side is replaced whatever is in it now.
    fn save(self: &Rc<Self>, over: Option<usize>, close: bool) {
        let jobs: Vec<(usize, PathBuf, TextDoc, Arc<Text>)> = {
            let sides = self.sides.borrow();
            let dirty = sides.iter().enumerate().filter(|(_, s)| s.dirty);
            dirty
                .filter_map(|(i, s)| match (&s.source, &s.doc) {
                    (Source::File(p), Some(d)) => Some((i, p.clone(), d.clone(), s.text.clone())),
                    _ => None,
                })
                .collect()
        };
        let turn = self.turn.get();
        self.win.set_busy(true);
        let work = move || {
            let write = |(side, path, mut doc, text): (usize, PathBuf, TextDoc, Arc<Text>)| {
                let res = doc.save_raw(&path, text.raw().to_string(), over == Some(side));
                (side, doc, res)
            };
            jobs.into_iter().map(write).collect::<Vec<_>>()
        };
        let me = Rc::downgrade(self);
        background(work, move |app, done| {
            // The files have been written, even if the window has gone.
            for side in 0..2 {
                app.refresh(side);
            }
            let Some(me) = me.upgrade().filter(|me| me.turn.get() == turn) else { return };
            me.win.set_busy(false);
            let mut failed = None;
            for (side, doc, res) in done {
                match res {
                    Ok(()) => {
                        let mut sides = me.sides.borrow_mut();
                        let s = &mut sides[side];
                        // Nothing can be changed during the writing.
                        (s.doc, s.dirty, s.kept) = (Some(doc), false, s.text.clone());
                    }
                    Err(e) => failed = Some((side, e)),
                }
            }
            me.heads();
            match failed {
                Some((side, e)) if changed(&e).is_some() => me.show_ask(Ask::Changed(side, close)),
                Some((_, e)) => me.note(describe(&e)),
                None if close => me.close_now(),
                None => {
                    me.tell();
                    me.note(tr("Saved"));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(parts: Vec<DiffPart>) -> Vec<(String, i32)> {
        parts.into_iter().map(|p| (p.text.to_string(), p.tone)).collect()
    }

    #[test]
    fn lines_are_cut() {
        let tone = |i: usize| (i >= 2) as i32;
        assert_eq!(show(cut("a\tbc", 0, tone)), [("a   ".into(), 0), ("bc".into(), 1)]);
        assert_eq!(show(cut("a\tbc", 4, tone)), [("bc".into(), 1)]);
        assert_eq!(show(cut("", 0, tone)), []);
        assert!(show(cut(&"x".repeat(9999), 5, |_| 0))[0].0.len() <= WIDE + 1);
    }

    #[test]
    fn bytes_in_a_row() {
        let got = show(hex(b"MZ\0", 0, |i| (i < 2) as i32));
        assert_eq!(got[0], ("4D 5A".into(), 1));
        assert!(got[1].0.starts_with(" 00 ") && got[1].1 == 0);
        assert_eq!(got[2..], [("MZ".into(), 1), (".".into(), 0)]);
    }
}
