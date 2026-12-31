//! Plain text, hex and formatted JSON: a grid of equal cells like in a terminal.
//! Only the lines on the screen are read, so the size of the file does not matter.

use crate::page::{covered, found, kind, tone, Bar, Content, Face, Fonts, Marks, Pos, Scene};
use commander_core::hex::{Look, Part, Row, ROW};
use commander_core::highlight::{self, Highlight};
use commander_core::json::{Json, Tone};
use commander_core::lines::{marks, Lines};
use commander_core::view::FileView;
use std::cell::{self, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub const TAB: usize = 4;
const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 6.0;
/// Space before the numbers of the lines and after them, where the text that
/// is scrolled sideways disappears.
const NUMBER_X: f32 = 10.0;
const NUMBER_GAP: f32 = 5.0;
/// Room for the numbers of short files, in digits.
const DIGITS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cell {
    at: usize,
    column: usize,
    width: usize,
}

/// A line divided into cells and broken into rows.
#[derive(Debug)]
pub struct Shaped {
    pub text: String,
    cells: Vec<Cell>,
    pub rows: Vec<Range<usize>>,
    /// The bytes where another colour begins.
    tones: Vec<(usize, i32)>,
}

/// A byte in hex and the part of the row where it was pointed at. All the parts
/// of a byte are before the next one.
fn spot(line: usize, byte: usize, part: Part) -> Pos {
    Pos::new(line, byte * PARTS + part as usize)
}

const PARTS: usize = 4;

fn part_of(at: usize) -> Part {
    match at % PARTS {
        1 => Part::Digits,
        2 => Part::Signs,
        _ => Part::Address,
    }
}

/// The bytes of a selection, counted from the first row.
fn bytes((a, b): (Pos, Pos)) -> Range<usize> {
    a.line * ROW + a.at / PARTS..b.line * ROW + b.at / PARTS
}

/// Characters that every monospaced font has, all of the same width.
pub fn is_plain(c: char) -> bool {
    matches!(c,
        ' '..='~' | '\u{a0}'..='\u{ac}' | '\u{ae}'..='\u{24f}' | 'Ά'..='ώ' | 'Ѐ'..='ҁ' | 'Ґ' | 'ґ'
        | '–' | '—' | '‘' | '’' | '“' | '”' | '„' | '•' | '…'
        | '─' | '│' | '┌' | '┐' | '└' | '┘' | '├' | '┤' | '┬' | '┴' | '┼' | '═'..='╬'
        | '▀' | '▄' | '█' | '▌'..='▓')
}

impl Shaped {
    pub fn new(text: String, columns: usize) -> Shaped {
        let mut cells = Vec::with_capacity(text.len());
        let mut column = 0;
        for (at, g) in text.grapheme_indices(true) {
            let width = match g {
                "\t" => TAB - column % TAB,
                _ if g.len() == 1 => 1,
                _ => g.width().clamp(1, 2),
            };
            cells.push(Cell { at, column, width });
            column += width;
        }
        let mut rows = Vec::new();
        let mut start = 0;
        for (i, c) in cells.iter().enumerate() {
            if i > start && c.column + c.width - cells[start].column > columns {
                rows.push(start..i);
                start = i;
            }
        }
        rows.push(start..cells.len());
        Shaped { text, cells, rows, tones: Vec::new() }
    }

    fn tone(&self, at: usize) -> i32 {
        match self.tones.partition_point(|t| t.0 <= at) {
            0 => tone::NORMAL,
            i => self.tones[i - 1].1,
        }
    }

    fn at(&self, cell: usize) -> usize {
        self.cells.get(cell).map_or(self.text.len(), |c| c.at)
    }

    fn column(&self, cell: usize) -> usize {
        match self.cells.get(cell) {
            Some(c) => c.column,
            None => self.cells.last().map_or(0, |c| c.column + c.width),
        }
    }

    pub fn width(&self) -> usize {
        self.column(self.cells.len())
    }

    /// The bytes of a row.
    pub fn range(&self, row: usize) -> (usize, usize) {
        (self.at(self.rows[row].start), self.at(self.rows[row].end))
    }

    /// The row with a byte.
    fn row_of(&self, at: usize) -> usize {
        self.rows.iter().rposition(|r| self.at(r.start) <= at).unwrap_or(0)
    }

    /// The column of a byte, counted from the beginning of the row.
    pub fn column_of(&self, row: usize, at: usize) -> usize {
        let cell = self.cells.partition_point(|c| c.at < at).min(self.rows[row].end);
        self.column(cell).saturating_sub(self.column(self.rows[row].start))
    }

    /// The byte nearest to a column of a row.
    pub fn at_column(&self, row: usize, column: f32) -> usize {
        let row = self.rows[row].clone();
        let column = column + self.column(row.start) as f32;
        let hit = |c: &Cell| column < c.column as f32 + c.width as f32 / 2.0;
        match self.cells[row.clone()].iter().find(|c| hit(c)) {
            Some(c) => c.at,
            None => self.at(row.end),
        }
    }

    /// Pieces of the row that can be drawn as a whole, with their columns and
    /// colours.
    /// Anything a font may lack or draw wider gets a place of its own.
    pub fn pieces(&self, row: usize, visible: Range<usize>, mut draw: impl FnMut(usize, i32, &str)) {
        let row = self.rows[row].clone();
        let origin = self.column(row.start);
        let mut open: Option<(Range<usize>, i32)> = None;
        let mut flush = |open: &mut Option<(Range<usize>, i32)>| {
            if let Some((r, tone)) = open.take() {
                let text = &self.text[self.at(r.start)..self.at(r.end)];
                draw(self.column(r.start) - origin, tone, text);
            }
        };
        for i in row {
            let c = self.cells[i];
            let column = c.column - origin;
            if column + c.width <= visible.start || column >= visible.end {
                continue;
            }
            let text = &self.text[c.at..self.at(i + 1)];
            let tone = self.tone(c.at);
            if open.as_ref().is_some_and(|o| o.1 != tone) {
                flush(&mut open);
            }
            let mut chars = text.chars();
            let plain = chars.next().is_some_and(is_plain) && chars.next().is_none();
            if plain {
                open = Some((open.map_or(i, |o| o.0.start)..i + 1, tone));
                continue;
            }
            flush(&mut open);
            if text != "\t" {
                open = Some((i..i + 1, tone));
                flush(&mut open);
            }
        }
        flush(&mut open);
    }
}

/// How far the text is scrolled: a line, a row of it and a part of the row.
type Place = (usize, usize, f32);

#[derive(Clone)]
pub enum Source {
    File(Rc<RefCell<FileView>>),
    Json(Arc<Json>),
}

pub struct Grid {
    pub source: Source,
    hex: bool,
    /// Bytes in a group, and whether the highest of them comes first.
    order: (usize, bool),
    look: Look,
    wrap: bool,
    face: Face,
    cell: f32,
    row: f32,
    width: f32,
    height: f32,
    place: Place,
    left: f32,
    /// The right edge of the numbers of the lines; 0 if there are none.
    gutter: f32,
    /// The longest line seen so far, in cells.
    widest: cell::Cell<usize>,
    lines: RefCell<HashMap<usize, Rc<Shaped>>>,
    /// The colours of source code.
    code: Option<Highlight>,
    /// Something was drawn before its colours were known.
    pale: cell::Cell<bool>,
}

impl Grid {
    pub fn new(source: Source, hex: bool, wrap: bool) -> Grid {
        let look = look(&source, (1, false));
        Grid {
            source,
            hex,
            order: (1, false),
            look,
            wrap,
            face: Face { size: 13.0, bold: false, italic: false, mono: true },
            cell: 7.0,
            row: 16.0,
            width: 0.0,
            height: 0.0,
            place: (0, 0, 0.0),
            left: 0.0,
            gutter: 0.0,
            widest: Default::default(),
            lines: Default::default(),
            code: None,
            pale: Default::default(),
        }
    }

    pub fn set_code(&mut self, code: Option<Highlight>) {
        self.code = code;
        self.lines.borrow_mut().clear();
    }

    /// Whether there are colours that were not there the last time.
    pub fn is_pale(&self) -> bool {
        self.pale.get()
    }

    /// Whether there may be more colours later.
    pub fn is_colouring(&self) -> bool {
        self.code.as_ref().is_some_and(|c| !c.is_done())
    }

    /// Stays at about the same part of the file.
    pub fn set_hex(&mut self, on: bool) {
        if on != self.hex {
            let part = self.place.0 as f64 / self.count().max(1) as f64;
            self.hex = on;
            self.place = ((part * self.count() as f64) as usize, 0, 0.0);
            self.forget();
        }
    }

    /// How the bytes stand in hex.
    pub fn set_order(&mut self, group: usize, big: bool) {
        self.order = (group, big);
        self.look = look(&self.source, self.order);
        if self.hex {
            self.forget();
        }
    }

    /// The address of the first selected byte in hex and the number of them.
    pub fn chosen(&self, selection: (Pos, Pos)) -> Option<(u64, u64)> {
        match &self.source {
            Source::File(f) if self.hex && selection.0 != selection.1 => {
                Some(f.borrow().hex_range(bytes(selection)))
            }
            _ => None,
        }
    }

    pub fn set_wrap(&mut self, on: bool) {
        self.wrap = on;
        self.place.1 = 0;
        self.forget();
    }

    /// The contents have changed: another encoding or more lines.
    pub fn forget(&mut self) {
        self.grown();
        self.widest.set(0);
        self.left = 0.0;
        self.clamp();
    }

    /// More lines were found in a file that is still being read.
    pub fn grown(&mut self) {
        self.lines.borrow_mut().clear();
        self.gutter = if self.hex {
            0.0
        } else {
            let mut last = self.number(self.count().saturating_sub(1));
            // The place is made at once for as many lines as there will be.
            if let Source::File(f) = &self.source {
                last = (last as f64 / f.borrow().progress().max(1e-9)) as usize;
            }
            NUMBER_X + digits(last).max(DIGITS) as f32 * self.cell
        };
    }

    /// Where the text begins if it is not scrolled.
    fn origin(&self) -> f32 {
        self.gutter + PAD_X
    }

    /// The width of the whole text together with the margins.
    fn whole(&self) -> f32 {
        self.origin() + self.widest.get() as f32 * self.cell + PAD_X
    }

    fn columns(&self) -> usize {
        if self.wrap && !self.hex {
            (((self.width - self.origin() - PAD_X) / self.cell) as usize).max(1)
        } else {
            usize::MAX
        }
    }

    fn shaped(&self, n: usize) -> Rc<Shaped> {
        if let Some(s) = self.lines.borrow().get(&n) {
            return s.clone();
        }
        let mut s = Shaped::new(self.line(n), self.columns());
        if let Source::Json(json) = &self.source {
            s.tones = json.tones(n, &s.text).into_iter().map(|(at, t)| (at, colour(t))).collect();
        }
        if self.hex {
            // The address is not a part of the contents.
            s.tones = vec![(0, tone::FAINT), (self.look.digits(), tone::NORMAL)];
        }
        if let Some(code) = self.code.as_ref().filter(|_| !self.hex) {
            if !code.is_known(n) {
                return Rc::new(s);
            }
            s.tones = code.tones(n).into_iter().map(|(at, t)| (at, code_colour(t))).collect();
        }
        let s = Rc::new(s);
        let mut lines = self.lines.borrow_mut();
        if lines.len() > 2000 {
            lines.clear();
        }
        lines.insert(n, s.clone());
        s
    }

    /// Rows that fit into the window.
    fn room(&self) -> f32 {
        ((self.height - 2.0 * PAD_Y) / self.row).max(1.0)
    }

    /// The place where the last row touches the bottom of the window.
    fn end(&self) -> Place {
        let mut left = self.room();
        for n in (0..self.count()).rev() {
            let rows = self.shaped(n).rows.len() as f32;
            if rows >= left {
                let over = rows - left;
                return (n, over as usize, over.fract() * self.row);
            }
            left -= rows;
        }
        (0, 0, 0.0)
    }

    fn clamp(&mut self) {
        let end = self.end();
        if self.place > end {
            self.place = end;
        }
        self.left = self.left.min(self.whole() - self.width).max(0.0);
    }

    /// A place as a number of lines.
    fn distance(&self, (line, part, shift): Place) -> f64 {
        let rows = self.shaped(line).rows.len() as f64;
        line as f64 + (part as f64 + (shift / self.row) as f64) / rows
    }

    /// Calls back for every visible row until it returns false.
    fn visible(&self, mut each: impl FnMut(usize, &Shaped, usize, f32) -> bool) {
        let (mut line, mut part, shift) = self.place;
        let mut y = PAD_Y - shift;
        while y < self.height && line < self.count() {
            let s = self.shaped(line);
            for row in part..s.rows.len() {
                if y >= self.height || !each(line, &s, row, y) {
                    return;
                }
                y += self.row;
            }
            line += 1;
            part = 0;
        }
    }
}

/// The columns of the rows in hex.
fn look(source: &Source, (group, big): (usize, bool)) -> Look {
    match source {
        Source::File(f) => f.borrow().hex_look(group, big),
        Source::Json(_) => Look::new(group, big, 0),
    }
}

/// The places in a row that follow one another, as columns.
fn joined(mut taken: Vec<bool>) -> Vec<Range<usize>> {
    taken.push(false);
    let mut out = Vec::new();
    let mut from = None;
    for (i, on) in taken.into_iter().enumerate() {
        match (on, from) {
            (true, None) => from = Some(i),
            (false, Some(start)) => {
                out.push(start..i);
                from = None;
            }
            _ => {}
        }
    }
    out
}

impl Grid {
    /// The columns that some of the bytes of a row take: the digits and the
    /// characters. The gaps between neighbours belong to them.
    fn columns_of(&self, row: &Row, has: impl Fn(usize) -> bool) -> Vec<Range<usize>> {
        let mut taken = vec![false; self.look.sign(ROW)];
        for i in (0..ROW).filter(|i| row.bytes[*i].is_some() && has(*i)) {
            let at = self.look.byte(i);
            (taken[at], taken[at + 1], taken[self.look.sign(i)]) = (true, true, true);
        }
        for i in (1..ROW).filter(|i| self.look.group(*i).start == *i) {
            let start = |i: usize| self.look.group(i).map(|b| self.look.byte(b)).min().unwrap_or(0);
            let (end, next) = (start(i - 1) + 2 * self.look.group(0).len(), start(i));
            if taken[end - 1] && taken[next] {
                taken[end..next].fill(true);
            }
        }
        joined(taken)
    }

    /// The backgrounds of a row in hex.
    fn paint_bytes(&self, line: usize, selection: (Pos, Pos), y: f32, scene: &mut Scene) {
        let Source::File(f) = &self.source else { return };
        let row = f.borrow().hex_bytes(line);
        let mut marks: Vec<(Range<usize>, i32)> = Vec::new();
        // Areas of a memory with nothing between them differ from one another.
        let area = |i: usize| row.bytes[i].map(|_| row.areas[i]);
        let first = (0..ROW).find_map(area);
        let other = |a: usize| a % 2 == 1;
        if (0..ROW).filter_map(area).all(|a| Some(a) == first) {
            if first.is_some_and(other) {
                scene.rect(0.0, y, self.width, self.row, kind::AREA);
            }
        } else {
            if first.is_some_and(other) {
                // The address goes with the first area.
                let edge = self.origin() - self.left + (self.look.digits() + 2) as f32 * self.cell;
                scene.rect(0.0, y, edge.max(0.0), self.row, kind::AREA);
            }
            let columns = self.columns_of(&row, |i| area(i).is_some_and(other));
            marks.extend(columns.into_iter().map(|c| (c, kind::AREA)));
        }
        let (all, here) = (bytes(selection), line * ROW..(line + 1) * ROW);
        if selection.0 != selection.1 && all.start < here.end && all.end > here.start {
            if part_of(selection.0.at) == Part::Address {
                let last = (0..ROW).rfind(|i| row.bytes[*i].is_some()).unwrap_or(0);
                marks.push((0..self.look.sign(last) + 1, kind::SELECTION));
            } else {
                let columns = self.columns_of(&row, |i| all.contains(&(here.start + i)));
                marks.extend(columns.into_iter().map(|c| (c, kind::SELECTION)));
            }
        }
        for (columns, kind) in marks {
            let x = self.origin() - self.left + columns.start as f32 * self.cell;
            scene.rect(x, y, columns.len() as f32 * self.cell, self.row, kind);
        }
    }

    /// The row at a height, the nearest one if there is none.
    fn row_at(&self, y: f32) -> usize {
        let rows = ((y - PAD_Y + self.place.2) / self.row).floor().max(0.0) as usize;
        (self.place.0 + rows).min(self.count().saturating_sub(1))
    }
}

impl Content for Grid {
    fn resize(&mut self, width: f32, height: f32, size: f32, fonts: &dyn Fonts) {
        self.face.size = size;
        // Measured on a long string, as the window rounds the sizes.
        self.cell = (fonts.width(self.face, &"0".repeat(64)) / 64.0).max(1.0);
        self.row = (fonts.height(self.face).0 + 1.0).round().max(4.0);
        (self.width, self.height) = (width, height);
        let at = self.top().at;
        self.grown();
        if self.count() > 0 {
            self.place.1 = self.shaped(self.place.0).row_of(at);
        }
        self.clamp();
    }

    fn paint(&self, Marks { selection, needle }: Marks, _: &dyn Fonts, scene: &mut Scene) {
        let from = ((self.left - PAD_X) / self.cell).max(0.0) as usize;
        let visible = from..from + (self.width / self.cell) as usize + 2;
        let x = self.origin() - self.left;
        if self.gutter > 0.0 {
            scene.gutter = self.gutter + NUMBER_GAP;
        }
        // Hex is not what is searched.
        let needle = needle.filter(|_| !self.hex);
        let part = needle.and_then(|n| n.within);
        let part = part.map(|(a, b)| (Pos::new(a.0, a.1), Pos::new(b.0, b.1)));
        let mut places = (usize::MAX, Vec::new());
        self.pale.set(false);
        self.visible(|line, s, row, y| {
            if !self.hex && self.code.as_ref().is_some_and(|c| !c.is_known(line)) {
                self.pale.set(true);
            }
            self.widest.set(self.widest.get().max(s.width()));
            if self.hex {
                self.paint_bytes(line, selection, y, scene);
                s.pieces(row, visible.clone(), |column, tone, text| {
                    scene.text(text, x + column as f32 * self.cell, y, self.face, tone);
                });
                return true;
            }
            let (start, end) = s.range(row);
            let first = row == 0 && (line == 0 || !self.is_continued(line - 1));
            if self.gutter > 0.0 && first {
                let n = self.number(line);
                let (a, b) = selection;
                let here = a != b && (a.line..=b.line).contains(&line);
                let tone = if here { tone::NORMAL } else { tone::FAINT };
                let width = digits(n) as f32 * self.cell;
                scene.number(n, self.gutter - width, y, self.face, tone);
            }
            if let Some((a, b, more)) = part.and_then(|p| covered(p, line, start, end)) {
                let from = x + s.column_of(row, a) as f32 * self.cell;
                let to = if more { self.width } else { x + s.column_of(row, b) as f32 * self.cell };
                if to > from {
                    scene.rect(from, y, to - from, self.row, kind::PART);
                }
            }
            if let Some(needle) = needle {
                if places.0 != line {
                    places = (line, marks(self, line, needle));
                }
                for (a, b) in found(&places.1, selection, line, (start, end)) {
                    let (a, b) = (s.column_of(row, a) as f32, s.column_of(row, b) as f32);
                    let width = (b - a) * self.cell;
                    scene.rect(x + a * self.cell, y, width, self.row, kind::FOUND);
                }
            }
            if let Some((a, b, more)) = covered(selection, line, start, end) {
                let (a, b) = (s.column_of(row, a) as f32, s.column_of(row, b) as f32);
                // The end of a line is selected too.
                let tail = if more && row + 1 == s.rows.len() { 0.5 } else { 0.0 };
                if b + tail > a {
                    let width = (b + tail - a) * self.cell;
                    scene.rect(x + a * self.cell, y, width, self.row, kind::SELECTION);
                }
            }
            s.pieces(row, visible.clone(), |column, tone, text| {
                scene.text(text, x + column as f32 * self.cell, y, self.face, tone);
            });
            true
        });
    }

    fn is_bytes(&self) -> bool {
        self.hex
    }

    fn reach(&self, from: Pos, x: f32, y: f32, fonts: &dyn Fonts) -> Pos {
        let part = part_of(from.at);
        if !self.hex || part == Part::Address {
            return self.hit(x, y, fonts);
        }
        // The bytes stay the same ones over the other half of the row.
        let column = (x - self.origin() + self.left) / self.cell;
        let byte = match part {
            Part::Signs => (column - self.look.sign(0) as f32).max(0.0) as usize,
            _ => self.look.nearest(column),
        };
        spot(self.row_at(y), byte.min(ROW - 1), part)
    }

    fn last(&self) -> Pos {
        let line = self.count().saturating_sub(1);
        if self.hex { spot(line, ROW, Part::Address) } else { Pos::new(line, self.line(line).len()) }
    }

    /// In hex these are the bytes that belong to a pressed place.
    fn word(&self, line: &str, at: usize) -> (usize, usize) {
        if !self.hex {
            return crate::page::word(line, at);
        }
        let (byte, part) = (at / PARTS, part_of(at));
        let bytes = match part {
            Part::Address => 0..ROW,
            Part::Digits => self.look.group(byte.min(ROW - 1)),
            Part::Signs => byte..byte + 1,
        };
        (bytes.start * PARTS + part as usize, bytes.end * PARTS + part as usize)
    }

    /// The same half of the rows that was selected: groups of digits, characters
    /// or everything together with the addresses.
    fn copied(&self, selection: (Pos, Pos), limit: usize) -> Option<String> {
        let Source::File(f) = &self.source else { return None };
        if !self.hex {
            return None;
        }
        let (all, part) = (bytes(selection), part_of(selection.0.at));
        let mut out = String::new();
        if all.is_empty() {
            return Some(out);
        }
        for n in all.start / ROW..=((all.end - 1) / ROW).min(self.count().saturating_sub(1)) {
            let text = f.borrow().hex_row(n, &self.look);
            if !out.is_empty() && part != Part::Signs {
                out.push('\n');
            }
            if part == Part::Address {
                out += &text;
            } else {
                let row = f.borrow().hex_bytes(n);
                let mut chosen: Vec<usize> =
                    (0..ROW).filter(|i| row.bytes[*i].is_some() && all.contains(&(n * ROW + i))).collect();
                let column = |i: usize| if part == Part::Signs { self.look.sign(i) } else { self.look.byte(i) };
                chosen.sort_by_key(|i| column(*i));
                let mut before = None;
                for i in chosen {
                    let group = Some(self.look.group(i));
                    if part == Part::Digits && before.is_some() && before != group {
                        out.push(' ');
                    }
                    before = group;
                    let wide = if part == Part::Signs { 1 } else { 2 };
                    out.extend(text.chars().skip(column(i)).take(wide));
                }
            }
            if out.len() > limit {
                break;
            }
        }
        Some(out)
    }

    fn hit(&self, x: f32, y: f32, _: &dyn Fonts) -> Pos {
        let mut hit = None;
        let column = (x - self.origin() + self.left) / self.cell;
        if self.hex {
            let (byte, part) = self.look.at(column);
            return spot(self.row_at(y), byte, part);
        }
        self.visible(|line, s, row, top| {
            // Below the end of the text.
            let below = y >= top + self.row;
            let last = line + 1 == self.count() && row + 1 == s.rows.len();
            let at = if below && last { s.text.len() } else { s.at_column(row, column) };
            hit = Some(Pos::new(line, at));
            below
        });
        hit.unwrap_or_default()
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        self.left = (self.left + dx).max(0.0);
        let (mut line, mut part, shift) = self.place;
        let way = shift + dy;
        let mut rows = (way / self.row).floor() as i64;
        let mut shift = way - rows as f32 * self.row;
        while rows > 0 && line < self.count() {
            let n = self.shaped(line).rows.len();
            if part + 1 < n {
                part += 1;
            } else {
                line += 1;
                part = 0;
            }
            rows -= 1;
        }
        while rows < 0 {
            if part > 0 {
                part -= 1;
            } else if line > 0 {
                line -= 1;
                part = self.shaped(line).rows.len() - 1;
            } else {
                shift = 0.0;
                break;
            }
            rows += 1;
        }
        self.place = (line, part, shift);
        self.clamp();
    }

    fn bars(&self) -> (Bar, Bar) {
        if self.count() == 0 {
            return (Bar::WHOLE, Bar::WHOLE);
        }
        let end = self.distance(self.end());
        let vertical = if end <= 0.0 {
            Bar::WHOLE
        } else {
            let room = (self.count() as f64 - end).max(0.0);
            Bar {
                at: (self.distance(self.place) / end) as f32,
                size: (room / self.count() as f64) as f32,
            }
        };
        let text = self.whole();
        let horizontal = if self.columns() != usize::MAX || text <= self.width {
            Bar::WHOLE
        } else {
            Bar { at: self.left / (text - self.width), size: self.width / text }
        };
        (vertical, horizontal)
    }

    fn scroll_to(&mut self, vertical: bool, at: f32) {
        let at = at.clamp(0.0, 1.0);
        if !vertical {
            self.left = ((self.whole() - self.width) * at).max(0.0);
            return;
        }
        if self.count() == 0 {
            return;
        }
        let to = self.distance(self.end()) * at as f64;
        let line = (to as usize).min(self.count() - 1);
        let rows = self.shaped(line).rows.len() as f64 * to.fract();
        self.place = (line, rows as usize, rows.fract() as f32 * self.row);
        self.clamp();
    }

    fn show(&mut self, place: Pos, _: &dyn Fonts) {
        if self.count() == 0 {
            return;
        }
        let line = place.line.min(self.count() - 1);
        let s = self.shaped(line);
        let part = s.row_of(place.at);
        let mut seen = false;
        self.visible(|l, _, row, y| {
            seen = (l, row) == (line, part) && y >= 0.0 && y + self.row <= self.height;
            !seen
        });
        if !seen {
            self.place = (line, part, 0.0);
            self.scroll(0.0, -self.height / 3.0);
        }
        self.widest.set(self.widest.get().max(s.width()));
        let x = s.column_of(part, place.at) as f32 * self.cell + self.origin();
        if x < self.left + self.origin() || x > self.left + self.width - PAD_X {
            self.left = (x - self.width / 3.0).max(0.0);
        }
        self.clamp();
    }

    fn top(&self) -> Pos {
        let (line, part, _) = self.place;
        if line >= self.count() {
            return Pos::default();
        }
        let s = self.shaped(line);
        Pos::new(line, s.range(part.min(s.rows.len() - 1)).0)
    }

}

impl Lines for Grid {
    fn count(&self) -> usize {
        match &self.source {
            Source::File(f) if self.hex => f.borrow().hex_count(),
            Source::File(f) => f.borrow().count(),
            Source::Json(j) => j.count(),
        }
    }

    fn line(&self, n: usize) -> String {
        if let Some(s) = self.lines.borrow().get(&n) {
            return s.text.clone();
        }
        match &self.source {
            Source::File(f) if self.hex => f.borrow().hex_row(n, &self.look),
            Source::File(f) => f.borrow().line(n),
            Source::Json(j) => j.line(n),
        }
    }

    fn is_continued(&self, n: usize) -> bool {
        match &self.source {
            Source::File(f) => !self.hex && f.borrow().is_continued(n),
            Source::Json(j) => j.is_continued(n),
        }
    }

    fn number(&self, n: usize) -> usize {
        match &self.source {
            Source::File(_) if self.hex => n + 1,
            Source::File(f) => f.borrow().number(n),
            Source::Json(j) => j.number(n),
        }
    }
}

fn digits(n: usize) -> usize {
    n.max(1).ilog10() as usize + 1
}

fn colour(tone: Tone) -> i32 {
    match tone {
        Tone::Key => tone::KEY,
        Tone::Text => tone::STRING,
        Tone::Number => tone::NUMBER,
        Tone::Word => tone::WORD,
        Tone::Sign => tone::SECONDARY,
        Tone::Comment => tone::COMMENT,
        Tone::Wrong => tone::WRONG,
    }
}

pub fn code_colour(tone: highlight::Tone) -> i32 {
    use highlight::Tone::*;
    match tone {
        Normal => tone::NORMAL,
        Comment => tone::COMMENT,
        Text => tone::STRING,
        Number => tone::NUMBER,
        Keyword => tone::WORD,
        Function => tone::FUNCTION,
        Type => tone::TYPE,
        Name => tone::KEY,
        Wrong => tone::WRONG,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{tests::Fake, text};
    use commander_core::lines::Needle;

    /// The numbers take three digits of 5.
    const LEFT: f32 = NUMBER_X + 15.0 + PAD_X;
    const NONE: Marks = Marks { selection: (Pos { line: 0, at: 0 }, Pos { line: 0, at: 0 }), needle: None };

    #[test]
    fn cells() {
        let s = Shaped::new("a\tж漢e\u{301}!".into(), usize::MAX);
        let columns: Vec<_> = s.cells.iter().map(|c| c.column).collect();
        assert_eq!(columns, [0, 1, 4, 5, 7, 8]);
        let mut pieces = Vec::new();
        s.pieces(0, 0..100, |c, _, t| pieces.push((c, t.to_string())));
        let want = [(0, "a"), (4, "ж"), (5, "漢"), (7, "e\u{301}"), (8, "!")];
        assert_eq!(pieces, want.map(|(c, t)| (c, t.to_string())));
        assert_eq!(s.at_column(0, 4.4), 2);
        assert_eq!(s.at_column(0, 4.6), 4);
        assert_eq!(s.at_column(0, 99.0), s.text.len());

        let s = Shaped::new("abcdefgh".into(), 3);
        assert_eq!((0..3).map(|r| s.range(r)).collect::<Vec<_>>(), [(0, 3), (3, 6), (6, 8)]);
        assert_eq!((s.row_of(4), s.column_of(1, 4), s.at_column(2, 0.2)), (1, 1, 6));
        assert_eq!(Shaped::new(String::new(), 3).range(0), (0, 0));
    }

    fn grid(text: &str, wrap: bool) -> (tempfile::TempDir, Grid) {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f.txt");
        std::fs::write(&p, text).unwrap();
        let file = Rc::new(RefCell::new(FileView::open(&p).unwrap()));
        let mut g = Grid::new(Source::File(file), false, wrap);
        // Cells of 5, rows of 14 (1.25 * 10 + 1, rounded); 10 columns, 10 rows.
        g.resize(LEFT + PAD_X + 50.0, 2.0 * PAD_Y + 140.0, 10.0, &Fake);
        assert_eq!((g.cell, g.row), (5.0, 14.0));
        (t, g)
    }

    #[test]
    fn pointing_and_copying() {
        let (_t, g) = grid("one two\n\tтри\n", true);
        let at = |column: f32, row: f32| g.hit(LEFT + column * 5.0, PAD_Y + row * 14.0 + 7.0, &Fake);
        assert_eq!(at(4.1, 0.0), Pos::new(0, 4));
        assert_eq!(at(5.0, 1.0), Pos::new(1, 3));
        assert_eq!(at(-3.0, 0.0), Pos::new(0, 0));
        assert_eq!(at(2.0, 50.0), Pos::new(2, 0));
        assert_eq!(text(&g, (at(4.1, 0.0), at(5.0, 1.0)), 1000), "two\n\tт");
        assert_eq!(text(&g, (at(1.0, 0.0), at(3.0, 0.0)), 1000), "ne");
        let mut scene = Scene::default();
        let selection = (at(1.0, 0.0), at(3.0, 0.0));
        g.paint(Marks { selection, needle: None }, &Fake, &mut scene);
        assert_eq!(scene.boxes.len(), 1);
        assert_eq!((scene.boxes[0].x, scene.boxes[0].width), (LEFT + 5.0, 10.0));
        assert_eq!(scene.runs[1].text, "три");
        assert_eq!(scene.runs[1].x, LEFT + 20.0);
        let numbers: Vec<_> = scene.numbers.iter().map(|n| (n.text.as_str(), n.x, n.y, n.tone)).collect();
        let x = NUMBER_X + 10.0;
        let (now, other) = (tone::NORMAL, tone::FAINT);
        assert_eq!(numbers, [("1", x, 6.0, now), ("2", x, 20.0, other), ("3", x, 34.0, other)]);
    }

    #[test]
    fn scrolling() {
        let lines: Vec<String> = (0..100).map(|i| format!("{i}")).collect();
        let (_t, mut g) = grid(&lines.join("\n"), true);
        g.scroll(0.0, 1e6);
        assert_eq!(g.place, (90, 0, 0.0));
        assert_eq!(g.bars().0, Bar { at: 1.0, size: 0.1 });
        g.scroll(0.0, -21.0);
        assert_eq!(g.place, (88, 0, 7.0));
        g.scroll(0.0, -1e6);
        assert_eq!(g.place, (0, 0, 0.0));
        g.scroll_to(true, 0.5);
        assert_eq!(g.place, (45, 0, 0.0));
        g.show(Pos::new(46, 0), &Fake);
        assert_eq!(g.place.0, 45);
        g.show(Pos::new(20, 0), &Fake);
        assert!((14..20).contains(&g.place.0), "{:?}", g.place);

        // A long line: 100 rows of 10 cells.
        let (_t, mut g) = grid(&"x".repeat(1000), true);
        g.scroll(0.0, 140.0);
        assert_eq!(g.place, (0, 10, 0.0));
        // Ten whole rows and a part of the next one are visible.
        assert_eq!(g.hit(1e6, 1e6, &Fake), Pos::new(0, 210));
        g.scroll(0.0, 1e6);
        assert_eq!(g.place, (0, 90, 0.0));
        assert_eq!(g.hit(0.0, 1e6, &Fake), Pos::new(0, 1000));
        // The same place after the window has become twice as wide.
        g.scroll_to(true, 0.0);
        g.scroll(0.0, 14.0 * 20.0);
        g.resize(LEFT + PAD_X + 100.0, 2.0 * PAD_Y + 140.0, 10.0, &Fake);
        assert_eq!(g.place, (0, 10, 0.0));

        // And without wrapping.
        let (_t, mut g) = grid(&"x".repeat(1000), false);
        g.show(Pos::new(0, 500), &Fake);
        assert!(g.left > 0.0 && g.bars().1.size < 0.1);
        g.scroll(1e6, 0.0);
        assert_eq!(g.bars().1.at, 1.0);
        // An empty file.
        let (_t, mut g) = grid("", true);
        g.scroll(0.0, 100.0);
        g.scroll_to(true, 0.7);
        assert_eq!(g.hit(50.0, 50.0, &Fake), Pos::default());
    }

    #[test]
    fn numbers() {
        // The second line is broken for reading and then wrapped.
        let (_t, mut g) = grid(&format!("one\n{}\nend", "x".repeat(5000)), true);
        let seen = |g: &Grid| {
            let mut scene = Scene::default();
            g.paint(NONE, &Fake, &mut scene);
            scene.numbers.iter().map(|n| n.text.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(seen(&g), ["1", "2"]);
        g.scroll(0.0, 14.0 * 300.0);
        assert_eq!(seen(&g), [""; 0]);
        g.scroll(0.0, 1e6);
        assert_eq!(seen(&g), ["3"]);
        g.set_hex(true);
        assert_eq!((seen(&g).len(), g.gutter), (0, 0.0));
        // More digits need more room.
        let (_t, g) = grid(&"\n".repeat(12_345), true);
        assert_eq!(g.gutter, NUMBER_X + 25.0);
    }

    #[test]
    fn bytes_and_their_characters() {
        // Two rows: the letters from A to P and "end".
        let (_t, mut g) = grid("ABCDEFGHIJKLMNOPend", true);
        g.set_hex(true);
        g.resize(2000.0, 200.0, 10.0, &Fake);
        let at = |g: &Grid, column: f32, row: f32| g.hit(PAD_X + column * 5.0, PAD_Y + row * 14.0 + 7.0, &Fake);
        let press = |g: &Grid, p: Pos| {
            let (a, b) = g.word("", p.at);
            (Pos::new(p.line, a), Pos::new(p.line, b))
        };
        let boxes = |g: &Grid, selection| {
            let mut scene = Scene::default();
            g.paint(Marks { selection, needle: None }, &Fake, &mut scene);
            let all = scene.boxes.iter();
            all.map(|b| (((b.x - PAD_X) / 5.0) as usize, ((b.y - PAD_Y) / 14.0) as usize, (b.width / 5.0) as usize))
                .collect::<Vec<_>>()
        };
        // The digits of C, then its letter.
        let c = press(&g, at(&g, 16.5, 0.0));
        assert_eq!(boxes(&g, c), [(16, 0, 2), (62, 0, 1)]);
        assert_eq!((text(&g, c, 100), g.chosen(c)), ("43".into(), Some((2, 1))));
        let c = press(&g, at(&g, 62.2, 0.0));
        assert_eq!(boxes(&g, c), [(16, 0, 2), (62, 0, 1)]);
        assert_eq!(text(&g, c, 100), "C");
        // From O to the second row, over the gaps.
        let o = press(&g, at(&g, 53.0, 0.0));
        let to = g.reach(o.0, PAD_X + 14.0 * 5.0, PAD_Y + 20.0, &Fake);
        let several = (o.0, press(&g, to).1);
        assert_eq!(boxes(&g, several), [(53, 0, 5), (74, 0, 2), (10, 1, 5), (60, 1, 2)]);
        assert_eq!((text(&g, several, 100), g.chosen(several)), ("4F 50\n65 6E".into(), Some((14, 4))));
        // The letters are not left when the mouse goes to the digits.
        let from = press(&g, at(&g, 61.2, 0.0)).0;
        assert_eq!(part_of(g.reach(from, PAD_X, PAD_Y, &Fake).at), Part::Signs);
        // The address selects the row.
        let row = press(&g, at(&g, 3.0, 1.0));
        assert_eq!(text(&g, row, 100), g.line(1));
        assert_eq!(text(&g, (Pos::default(), g.last()), 1000), format!("{}\n{}", g.line(0), g.line(1)));

        // Groups of four with the lowest byte first.
        g.set_order(4, false);
        let group = press(&g, at(&g, 21.0, 0.0));
        assert_eq!(boxes(&g, group), [(19, 0, 8), (52, 0, 4)]);
        assert_eq!((text(&g, group, 100), g.chosen(group)), ("48474645".into(), Some((4, 4))));
        // One letter of the group, the last group is not full.
        let one = press(&g, at(&g, 53.0, 0.0));
        assert_eq!(boxes(&g, one), [(23, 0, 2), (53, 0, 1)]);
        let last = press(&g, at(&g, 14.0, 1.0));
        assert_eq!((text(&g, last, 100), g.chosen(last)), ("646E65".into(), Some((16, 3))));
        // Nothing is selected before a press.
        assert_eq!((boxes(&g, NONE.selection), g.chosen(NONE.selection)), (vec![], None));
    }

    #[test]
    fn areas_of_a_memory() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f.hex");
        // 4 bytes at 0, 2 at 8, 1 at 0x20 and 1 at 0x40.
        std::fs::write(&p, ":0400000001020304F2\n:020008000506EB\n:0100200007D8\n:0100400008B7\n:00000001FF\n").unwrap();
        let file = FileView::open(&p).unwrap();
        assert_eq!(file.memory.as_ref().map(|m| (m.areas().len(), m.error)), Some((4, None)));
        let mut g = Grid::new(Source::File(Rc::new(RefCell::new(file))), true, true);
        g.resize(1000.0, 200.0, 10.0, &Fake);
        let mut scene = Scene::default();
        g.paint(NONE, &Fake, &mut scene);
        let found: Vec<_> = scene.boxes.iter().map(|b| (b.kind, b.x, b.y, b.width)).collect();
        let (a, x) = (kind::AREA, |column: usize| PAD_X + column as f32 * 5.0);
        assert_eq!(found, [(a, x(35), 6.0, 25.0), (a, x(68), 6.0, 10.0), (a, 0.0, 34.0, 1000.0)]);
        let addresses: Vec<_> = scene.runs.iter().filter(|r| r.tone == tone::FAINT).map(|r| r.text.trim().to_string()).collect();
        assert_eq!(addresses, ["00000000", "00000020", "00000040"]);
        assert_eq!(g.chosen((Pos::default(), g.last())), Some((0, 8)));
        let second = (spot(1, 0, Part::Digits), spot(1, 1, Part::Digits));
        assert_eq!(g.chosen(second), Some((0x20, 1)));
    }

    #[test]
    fn found_places() {
        // Wrapped after 10 characters, in the middle of a place.
        let (_t, g) = grid("a fox, 45 Foxes\n\nfox", true);
        let needle = Needle::new("fox").unwrap();
        let boxes = |selection| {
            let mut scene = Scene::default();
            g.paint(Marks { selection, needle: Some(&needle) }, &Fake, &mut scene);
            let all = scene.boxes.iter();
            all.map(|b| (b.kind, (b.x - LEFT) / 5.0, (b.y - PAD_Y) / 14.0, b.width / 5.0)).collect::<Vec<_>>()
        };
        let f = kind::FOUND;
        assert_eq!(boxes(NONE.selection), [(f, 2.0, 0.0, 3.0), (f, 0.0, 1.0, 3.0), (f, 0.0, 3.0, 3.0)]);
        // The place that is selected looks like any selection.
        let now = (Pos::new(0, 2), Pos::new(0, 5));
        assert_eq!(boxes(now)[0], (kind::SELECTION, 2.0, 0.0, 3.0));
        assert_eq!(boxes(now).iter().filter(|b| b.0 == f).count(), 2);
    }

    #[test]
    fn colours_of_code() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, "let x = 1; // one").unwrap();
        let file = FileView::open(&path).unwrap();
        let code = Highlight::start(&file);
        let mut g = Grid::new(Source::File(Rc::new(RefCell::new(file))), false, true);
        g.set_code(code);
        g.resize(400.0, 300.0, 10.0, &Fake);
        while g.is_colouring() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let mut scene = Scene::default();
        g.paint(NONE, &Fake, &mut scene);
        assert!(!g.is_pale());
        let runs: Vec<_> = scene.runs.iter().map(|r| (r.text.trim(), r.tone)).collect();
        assert_eq!(runs[0], ("let", tone::WORD));
        assert!(runs.contains(&("1", tone::NUMBER)));
        assert_eq!(runs.last(), Some(&("// one", tone::COMMENT)));
    }

    #[test]
    fn colours_of_json() {
        let json = Json::new("{\"a\":[1,null]}").unwrap();
        let mut g = Grid::new(Source::Json(Arc::new(json)), false, true);
        g.resize(400.0, 300.0, 10.0, &Fake);
        let mut scene = Scene::default();
        g.paint(NONE, &Fake, &mut scene);
        let runs: Vec<_> = scene.runs.iter().map(|r| (r.text.trim(), r.tone)).collect();
        let sign = tone::SECONDARY;
        let want = [
            ("{", sign), ("\"a\"", tone::KEY), (": [", sign), ("1", tone::NUMBER), (",", sign),
            ("null", tone::WORD), ("]", sign), ("}", sign),
        ];
        assert_eq!(runs, want);
        assert_eq!(scene.numbers.len(), 6);
        assert_eq!(text(&g, (Pos::new(1, 2), Pos::new(2, 5)), 100), "\"a\": [\n    1");
    }

    #[test]
    fn lines_broken_for_reading_are_copied_whole() {
        let long = "ж".repeat(5000);
        let (_t, g) = grid(&format!("{long}\nend"), true);
        assert!(g.count() > 3);
        let all = (Pos::default(), Pos::new(g.count() - 1, 3));
        assert!(text(&g, all, usize::MAX) == format!("{long}\nend"));
    }
}
