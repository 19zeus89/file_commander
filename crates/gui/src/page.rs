//! What the viewer has in common for plain text, hex and formatted documents:
//! lines made of places that can be pointed at and selected letter by letter.
//! The window only draws the pieces it is told to.

use commander_core::lines::{Lines, Needle};
use commander_ui::{PageBox, PagePicture, PageRun};
use slint::{Image, Model, VecModel};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

/// A place between two characters: a line (or a paragraph) and a byte in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub at: usize,
}

impl Pos {
    pub fn new(line: usize, at: usize) -> Pos {
        Pos { line, at }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
}

pub trait Fonts {
    fn width(&self, face: Face, text: &str) -> f32;
    /// The height of a line and how much of it is above the baseline.
    fn height(&self, face: Face) -> (f32, f32);
}

#[derive(Default)]
pub struct Scene {
    pub runs: Vec<PageRun>,
    pub boxes: Vec<PageBox>,
    pub pictures: Vec<PagePicture>,
    /// Pages of a document, and the sharper pictures of their parts.
    pub sheets: Vec<Sheet>,
    pub details: Vec<Sheet>,
    /// Numbers of the lines; they stay when the text is scrolled sideways.
    pub numbers: Vec<PageRun>,
    /// The width of the place for them.
    pub gutter: f32,
}

/// A large picture: a page or a part of it.
pub struct Sheet {
    /// Tells the picture from all the others.
    pub key: u64,
    pub image: Image,
    /// The left and upper edge, the width and the height.
    pub place: (f32, f32, f32, f32),
}

/// What stands out in the text.
#[derive(Clone, Copy)]
pub struct Marks<'a> {
    pub selection: (Pos, Pos),
    /// What is being looked for.
    pub needle: Option<&'a Needle>,
}

/// Colours of the text, see `Page` in viewer.slint.
pub mod tone {
    pub const NORMAL: i32 = 0;
    pub const SECONDARY: i32 = 1;
    pub const LINK: i32 = 2;
    pub const KEY: i32 = 3;
    pub const STRING: i32 = 4;
    pub const NUMBER: i32 = 5;
    pub const WORD: i32 = 6;
    pub const COMMENT: i32 = 7;
    pub const WRONG: i32 = 8;
    pub const FAINT: i32 = 9;
    pub const FUNCTION: i32 = 10;
    pub const TYPE: i32 = 11;
    /// On white paper in the dark theme, too.
    pub const PAPER: i32 = 12;
}

/// Kinds of the boxes, see `Page` in viewer.slint.
pub mod kind {
    pub const SELECTION: i32 = 0;
    pub const CODE: i32 = 1;
    pub const QUOTE: i32 = 2;
    pub const LINE: i32 = 3;
    pub const HEADER: i32 = 4;
    pub const STRIKE: i32 = 5;
    pub const DOT: i32 = 6;
    pub const UNCHECKED: i32 = 7;
    pub const CHECKED: i32 = 8;
    pub const FOUND: i32 = 9;
    pub const SELECTED_ON_PAPER: i32 = 10;
    pub const FOUND_ON_PAPER: i32 = 11;
    /// Every other area of a memory.
    pub const AREA: i32 = 12;
    /// The part of the text that is looked through.
    pub const PART: i32 = 13;
}

fn run(text: &str, x: f32, y: f32, face: Face, tone: i32) -> PageRun {
    PageRun {
        text: text.into(),
        x,
        y,
        size: face.size,
        weight: if face.bold { 600 } else { 400 },
        italic: face.italic,
        mono: face.mono,
        tone,
    }
}

impl Scene {
    pub fn text(&mut self, text: &str, x: f32, y: f32, face: Face, tone: i32) {
        if !text.trim().is_empty() {
            self.runs.push(run(text, x, y, face, tone));
        }
    }

    pub fn number(&mut self, number: usize, x: f32, y: f32, face: Face, tone: i32) {
        self.numbers.push(run(&number.to_string(), x, y, face, tone));
    }

    pub fn rect(&mut self, x: f32, y: f32, width: f32, height: f32, kind: i32) {
        self.boxes.push(PageBox { x, y, width, height, kind });
    }
}

/// The visible part of a scrolled direction, both from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub at: f32,
    pub size: f32,
}

impl Bar {
    pub const WHOLE: Bar = Bar { at: 0.0, size: 1.0 };
}

pub trait Content: Lines {
    fn resize(&mut self, width: f32, height: f32, size: f32, fonts: &dyn Fonts);
    fn paint(&self, marks: Marks, fonts: &dyn Fonts, scene: &mut Scene);
    /// The nearest place to a point.
    fn hit(&self, x: f32, y: f32, fonts: &dyn Fonts) -> Pos;
    fn link(&self, _x: f32, _y: f32) -> Option<Rc<str>> {
        None
    }
    fn scroll(&mut self, dx: f32, dy: f32);
    /// Vertical and horizontal.
    fn bars(&self) -> (Bar, Bar);
    fn scroll_to(&mut self, vertical: bool, at: f32);
    /// Makes a place visible.
    fn show(&mut self, place: Pos, fonts: &dyn Fonts);
    /// The first visible place.
    fn top(&self) -> Pos;
    /// Whether a press selects a whole piece at once: bytes are no letters.
    fn is_bytes(&self) -> bool {
        false
    }
    /// The place that a selection reaches when the mouse is moved to a point.
    fn reach(&self, _from: Pos, x: f32, y: f32, fonts: &dyn Fonts) -> Pos {
        self.hit(x, y, fonts)
    }
    /// The end of everything.
    fn last(&self) -> Pos {
        let line = self.count().saturating_sub(1);
        Pos::new(line, self.line(line).len())
    }
    /// The part of a line that a double click selects.
    fn word(&self, line: &str, at: usize) -> (usize, usize) {
        word(line, at)
    }
    /// What is copied, if it is not simply the text between two places.
    fn copied(&self, _selection: (Pos, Pos), _limit: usize) -> Option<String> {
        None
    }
    /// What separates a line from the next one in copied text.
    fn joint(&self, n: usize) -> &'static str {
        if self.is_continued(n) { "" } else { "\n" }
    }
}

/// The part of a line that a selection covers, and whether it goes on.
pub fn covered(selection: (Pos, Pos), line: usize, from: usize, to: usize) -> Option<(usize, usize, bool)> {
    let (a, b) = selection;
    if a == b || a > Pos::new(line, to) || b < Pos::new(line, from) {
        return None;
    }
    let start = if a.line < line { from } else { a.at.max(from) };
    let end = if b.line > line { to } else { b.at.min(to) };
    Some((start, end, b.line > line))
}

/// The parts of a row that belong to found places. What is selected keeps the
/// colour of the selection.
pub fn found(
    places: &[Range<usize>],
    selection: (Pos, Pos),
    line: usize,
    (from, to): (usize, usize),
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let taken = covered(selection, line, from, to);
    for r in places.iter().filter(|r| r.end > from && r.start < to) {
        let (a, b) = (r.start.max(from), r.end.min(to));
        let (left, right) = taken.map_or((b, b), |(x, y, _)| (x.clamp(a, b), y.clamp(a, b)));
        out.extend([(a, left), (right, b)].into_iter().filter(|(a, b)| a < b));
    }
    out
}

/// Boundaries of the word (or of the gap between words) at a place.
pub fn word(line: &str, at: usize) -> (usize, usize) {
    let class = |c: char| match c {
        c if c.is_alphanumeric() || c == '_' => 0,
        c if c.is_whitespace() => 1,
        _ => 2,
    };
    let at = at.min(line.len());
    let next = line[at..].chars().next().or(line[..at].chars().next_back());
    let Some(kind) = next.map(class) else { return (at, at) };
    let before: usize =
        line[..at].chars().rev().take_while(|c| class(*c) == kind).map(char::len_utf8).sum();
    let after: usize = line[at..].chars().take_while(|c| class(*c) == kind).map(char::len_utf8).sum();
    (at - before, at + after)
}

/// Selected text; stops at the limit.
pub fn text(content: &dyn Content, (a, b): (Pos, Pos), limit: usize) -> String {
    if let Some(text) = content.copied((a, b), limit) {
        return text;
    }
    let mut out = String::new();
    if a == b {
        return out;
    }
    for n in a.line..=b.line.min(content.count().saturating_sub(1)) {
        let line = content.line(n);
        let from = if n == a.line { a.at.min(line.len()) } else { 0 };
        let to = if n == b.line { b.at.min(line.len()) } else { line.len() };
        out += line.get(from..to).unwrap_or_default();
        if n < b.line {
            out += content.joint(n);
        }
        if out.len() > limit {
            break;
        }
    }
    out
}

/// Changes only the rows that differ, so that the window keeps its elements.
pub fn update<T: Clone + PartialEq + 'static>(model: &VecModel<T>, new: Vec<T>) {
    let old = model.row_count();
    for i in (new.len()..old).rev() {
        model.remove(i);
    }
    for (i, item) in new.into_iter().enumerate() {
        if i >= old {
            model.push(item);
        } else if model.row_data(i).as_ref() != Some(&item) {
            model.set_row_data(i, item);
        }
    }
}

/// The large pictures in the window. Every picture keeps its row while it is
/// seen, because the window takes much time to load it again.
#[derive(Default)]
pub struct Sheets {
    keys: RefCell<Vec<Option<u64>>>,
    pub images: Rc<VecModel<Image>>,
    pub places: Rc<VecModel<PageBox>>,
}

impl Sheets {
    pub fn update(&self, sheets: Vec<Sheet>) {
        let mut keys = self.keys.borrow_mut();
        let gone = |k: &Option<u64>| !sheets.iter().any(|s| Some(s.key) == *k);
        let mut free: Vec<usize> = (0..keys.len()).filter(|i| gone(&keys[*i])).rev().collect();
        let mut places = vec![PageBox::default(); keys.len()];
        for Sheet { key, image, place: (x, y, width, height) } in sheets {
            let row = keys.iter().position(|k| *k == Some(key)).unwrap_or_else(|| {
                let row = free.pop().unwrap_or_else(|| {
                    keys.push(None);
                    places.push(PageBox::default());
                    self.images.push(Image::default());
                    keys.len() - 1
                });
                keys[row] = Some(key);
                self.images.set_row_data(row, image);
                row
            });
            places[row] = PageBox { x, y, width, height, kind: 0 };
        }
        // The rows stay, but the memory of the pictures is not needed any more.
        for row in free {
            if keys[row].take().is_some() {
                self.images.set_row_data(row, Image::default());
            }
        }
        update(&self.places, places);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Every character is half as wide as it is high.
    pub struct Fake;

    impl Fonts for Fake {
        fn width(&self, face: Face, text: &str) -> f32 {
            text.chars().count() as f32 * face.size / 2.0
        }

        fn height(&self, face: Face) -> (f32, f32) {
            (face.size * 1.25, face.size)
        }
    }

    #[test]
    fn words() {
        assert_eq!(word("быстрая лиса", 4), (0, 14));
        assert_eq!(word("a_1 = b;", 1), (0, 3));
        assert_eq!(word("a_1 = b;", 4), (4, 5));
        assert_eq!(word("a  b", 1), (1, 3));
        assert_eq!(word("end", 3), (0, 3));
        assert_eq!(word("", 0), (0, 0));
    }

    #[test]
    fn sheets_keep_their_rows() {
        let s = Sheets::default();
        let sheet = |key, y| Sheet { key, image: Image::default(), place: (0.0, y, 10.0, 20.0) };
        let rows = || s.places.iter().map(|p| (p.y, p.width)).collect::<Vec<_>>();
        s.update(vec![sheet(1, 0.0), sheet(2, 30.0)]);
        assert_eq!(rows(), [(0.0, 10.0), (30.0, 10.0)]);
        // The first one is gone, the second one has moved, a new one has come.
        s.update(vec![sheet(2, 5.0)]);
        assert_eq!(rows(), [(0.0, 0.0), (5.0, 10.0)]);
        s.update(vec![sheet(2, 1.0), sheet(3, 31.0), sheet(4, 61.0)]);
        assert_eq!(rows(), [(31.0, 10.0), (1.0, 10.0), (61.0, 10.0)]);
        assert_eq!(*s.keys.borrow(), [Some(3), Some(2), Some(4)]);
        assert_eq!(s.images.row_count(), 3);
    }

    #[test]
    fn covered_parts() {
        let s = (Pos::new(1, 3), Pos::new(3, 2));
        assert_eq!(covered(s, 0, 0, 9), None);
        assert_eq!(covered(s, 1, 0, 9), Some((3, 9, true)));
        assert_eq!(covered(s, 2, 0, 0), Some((0, 0, true)));
        assert_eq!(covered(s, 3, 0, 9), Some((0, 2, false)));
        assert_eq!(covered(s, 4, 0, 9), None);
    }

    #[test]
    fn found_parts() {
        let none = (Pos::default(), Pos::default());
        let places = [2..5, 7..12];
        assert_eq!(found(&places, none, 1, (0, 20)), [(2, 5), (7, 12)]);
        // A row of a wrapped line.
        assert_eq!(found(&places, none, 1, (4, 10)), [(4, 5), (7, 10)]);
        assert_eq!(found(&places, none, 1, (12, 20)), []);
        let selected = |a, b| found(&places, (Pos::new(1, a), Pos::new(1, b)), 1, (0, 20));
        assert_eq!(selected(7, 12), [(2, 5)]);
        assert_eq!(selected(3, 4), [(2, 3), (4, 5), (7, 12)]);
        assert_eq!(selected(4, 8), [(2, 4), (8, 12)]);
        assert_eq!(selected(15, 18), [(2, 5), (7, 12)]);
    }
}
