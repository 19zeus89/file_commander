//! A formatted Markdown document. The text is laid out here and not by the
//! window, because any part of it can be selected.

use crate::grid::Shaped;
use crate::page::{covered, found, kind, tone, Bar, Content, Face, Fonts, Marks, Pos, Scene};
use commander_core::lines::Lines;
use commander_core::markdown::{Align, Doc, Kind, Marker, Nest, Para, Style};
use commander_ui::PagePicture;
use slint::Image;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

/// Lines longer than this are hard to read.
const WIDEST: f32 = 900.0;
const MARGIN: f32 = 24.0;
const QUOTE: f32 = 18.0;
const LIST: f32 = 26.0;
const CODE_X: f32 = 14.0;
const CODE_Y: f32 = 10.0;
const CELL_X: f32 = 12.0;
const CELL_Y: f32 = 6.0;
/// Space around `code` in a line.
const CHIP: f32 = 4.0;

/// Text of one style within a row.
#[derive(Clone, Debug)]
struct Frag {
    from: usize,
    to: usize,
    x: f32,
    width: f32,
    /// The height and the ascent of the font, or the height of the picture.
    height: f32,
    ascent: f32,
    face: Face,
    span: usize,
    picture: bool,
}

#[derive(Debug)]
enum Inner {
    Flow(Vec<Frag>),
    /// A row of a line of code; the line begins at the byte.
    Code { line: Rc<Shaped>, start: usize, row: usize },
}

#[derive(Debug)]
struct Row {
    /// From the top of the paragraph.
    y: f32,
    height: f32,
    /// From the top of the row.
    base: f32,
    from: usize,
    to: usize,
    inner: Inner,
}

/// A paragraph on its place.
#[derive(Debug, Default)]
struct Placed {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    /// Where the rows begin inside of it.
    dx: f32,
    dy: f32,
    rows: Vec<Row>,
}

/// Text that is moved to the next row as a whole.
struct Piece {
    from: usize,
    to: usize,
    span: usize,
    width: f32,
    /// Space before and after, inside of the width.
    lead: f32,
    trail: f32,
    kind: PieceKind,
    /// Belongs to the word before it.
    glued: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum PieceKind {
    Word,
    Space,
    Break,
    Picture(f32),
}

pub struct Article {
    doc: Doc,
    pictures: HashMap<Rc<str>, Option<Image>>,
    size: f32,
    cell: f32,
    width: f32,
    height: f32,
    left: f32,
    scroll: f32,
    total: f32,
    placed: Vec<Placed>,
}

fn font_size(kind: Kind, base: f32) -> f32 {
    base * match kind {
        Kind::Heading(1) => 2.0,
        Kind::Heading(2) => 1.5,
        Kind::Heading(3) => 1.25,
        Kind::Heading(4) => 1.1,
        Kind::Code => 0.93,
        _ => 1.0,
    }
}

/// Space before and after a paragraph, in sizes of the font.
fn gaps(p: &Para) -> (f32, f32) {
    match p.kind {
        Kind::Heading(1 | 2) => (1.7, 0.7),
        Kind::Heading(_) => (1.4, 0.5),
        Kind::Rule => (1.2, 1.2),
        Kind::Code | Kind::Cell { .. } => (0.3, 1.0),
        Kind::Text if p.tight => (0.0, 0.25),
        Kind::Text => (0.0, 0.8),
    }
}

impl Article {
    /// `load` finds the pictures.
    pub fn new(doc: Doc, load: impl Fn(&str) -> Option<Image>) -> Article {
        let mut pictures = HashMap::new();
        for s in doc.paras.iter().flat_map(|p| &p.spans) {
            if let Some(name) = &s.style.image {
                pictures.entry(name.clone()).or_insert_with(|| load(name));
            }
        }
        Article {
            doc,
            pictures,
            size: 14.0,
            cell: 7.0,
            width: 0.0,
            height: 0.0,
            left: MARGIN,
            scroll: 0.0,
            total: 0.0,
            placed: Vec::new(),
        }
    }

    fn picture(&self, style: &Style) -> Option<&Image> {
        self.pictures.get(style.image.as_ref()?)?.as_ref()
    }

    fn face(&self, p: &Para, style: &Style) -> Face {
        let size = font_size(p.kind, self.size);
        let head = matches!(p.kind, Kind::Heading(_) | Kind::Cell { row: 0, .. });
        Face {
            size: if style.code { size * 0.93 } else { size },
            bold: style.bold || head,
            italic: style.italic,
            mono: style.code || p.kind == Kind::Code,
        }
    }

    /// Divides a paragraph into words.
    fn pieces(&self, p: &Para, width: f32, fonts: &dyn Fonts) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::new();
        for (i, s) in p.spans.iter().enumerate() {
            let text = &p.text[s.from..s.to];
            if let Some(image) = self.picture(&s.style) {
                let size = image.size();
                let scale = (width / size.width as f32).min(1.0);
                out.push(Piece {
                    from: s.from,
                    to: s.to,
                    span: i,
                    width: size.width as f32 * scale,
                    lead: 0.0,
                    trail: 0.0,
                    kind: PieceKind::Picture(size.height as f32 * scale),
                    glued: false,
                });
                continue;
            }
            let face = self.face(p, &s.style);
            let class = |c: char| match c {
                '\n' => 1,
                ' ' | '\t' => 2,
                // Hieroglyphs are not divided into words.
                c if c.width() == Some(2) => 3,
                _ => 0,
            };
            let mut from = 0;
            while from < text.len() {
                let kind = class(text[from..].chars().next().unwrap());
                let len: usize = match kind {
                    0 | 2 => text[from..].chars().take_while(|c| class(*c) == kind).map(char::len_utf8).sum(),
                    1 => 1,
                    _ => text[from..].graphemes(true).next().map_or(1, str::len),
                };
                let to = from + len;
                let lead = if s.style.code && from == 0 { CHIP } else { 0.0 };
                let trail = if s.style.code && to == text.len() { CHIP } else { 0.0 };
                let word = |k: &PieceKind| *k == PieceKind::Word;
                out.push(Piece {
                    from: s.from + from,
                    to: s.from + to,
                    span: i,
                    width: if kind == 1 { 0.0 } else { fonts.width(face, &text[from..to]) + lead + trail },
                    lead,
                    trail,
                    kind: [PieceKind::Word, PieceKind::Break, PieceKind::Space, PieceKind::Word][kind],
                    glued: kind == 0 && from == 0 && out.last().is_some_and(|l| word(&l.kind)),
                });
                from = to;
            }
        }
        out
    }

    /// Breaks a paragraph into rows. Returns them and the width of the widest.
    fn flow(&self, p: &Para, width: f32, fonts: &dyn Fonts) -> (Vec<Row>, f32) {
        let pieces = self.pieces(p, width, fonts);
        let mut lines: Vec<(usize, usize, Vec<Frag>)> = Vec::new();
        let mut line: Vec<Frag> = Vec::new();
        let (mut x, mut widest, mut from) = (0.0f32, 0.0f32, 0);
        let mut space: Option<&Piece> = None;
        let frag = |piece: &Piece, x: f32| {
            let face = self.face(p, &p.spans[piece.span].style);
            let (height, ascent) = match piece.kind {
                PieceKind::Picture(h) => (h, h),
                _ => fonts.height(face),
            };
            Frag {
                from: piece.from,
                to: piece.to,
                x: x + piece.lead,
                width: piece.width - piece.lead - piece.trail,
                height,
                ascent,
                face,
                span: piece.span,
                picture: matches!(piece.kind, PieceKind::Picture(_)),
            }
        };
        let place = |line: &mut Vec<Frag>, x: &mut f32, piece: &Piece| {
            let new = frag(piece, *x);
            *x += piece.width;
            match line.last_mut() {
                Some(l) if l.span == new.span && l.to == new.from && !l.picture => {
                    l.width += new.width;
                    l.to = new.to;
                }
                _ => line.push(new),
            }
        };
        let mut i = 0;
        while i < pieces.len() {
            let piece = &pieces[i];
            match piece.kind {
                PieceKind::Space => {
                    space = Some(piece).filter(|_| !line.is_empty());
                    i += 1;
                    continue;
                }
                PieceKind::Break => {
                    widest = widest.max(x);
                    lines.push((from, piece.from, std::mem::take(&mut line)));
                    (x, from, space) = (0.0, piece.to, None);
                    i += 1;
                    continue;
                }
                _ => {}
            }
            let mut end = i + 1;
            while pieces.get(end).is_some_and(|p| p.glued) {
                end += 1;
            }
            let word = &pieces[i..end];
            let long: f32 = word.iter().map(|p| p.width).sum();
            if !line.is_empty() && x + space.map_or(0.0, |s| s.width) + long > width + 0.01 {
                widest = widest.max(x);
                let to = line.last().map_or(from, |f| f.to);
                lines.push((from, to, std::mem::take(&mut line)));
                (x, from, space) = (0.0, piece.from, None);
            }
            if let Some(s) = space.take() {
                place(&mut line, &mut x, s);
            }
            for piece in word {
                let whole = long <= width + 0.01 || piece.kind != PieceKind::Word;
                if whole || x + piece.width <= width {
                    place(&mut line, &mut x, piece);
                    continue;
                }
                // A long address or the like is broken anywhere.
                let face = self.face(p, &p.spans[piece.span].style);
                let mut part = piece.from;
                for (at, g) in p.text[piece.from..piece.to].grapheme_indices(true) {
                    let to = piece.from + at + g.len();
                    let now = fonts.width(face, &p.text[part..to]);
                    if x + now > width && (to - part > g.len() || !line.is_empty()) {
                        let cut = Piece {
                            to: piece.from + at,
                            from: part,
                            width: fonts.width(face, &p.text[part..piece.from + at]),
                            lead: 0.0,
                            trail: 0.0,
                            ..*piece
                        };
                        if cut.to > cut.from {
                            place(&mut line, &mut x, &cut);
                        }
                        widest = widest.max(x);
                        lines.push((from, cut.to, std::mem::take(&mut line)));
                        (x, from, part) = (0.0, cut.to, cut.to);
                    }
                }
                let rest = Piece {
                    from: part,
                    width: fonts.width(face, &p.text[part..piece.to]) + piece.trail,
                    lead: 0.0,
                    ..*piece
                };
                place(&mut line, &mut x, &rest);
            }
            i = end;
        }
        widest = widest.max(x);
        lines.push((from, p.text.len(), line));

        // Heights: the text has some air above and below, the pictures do not.
        let face = self.face(p, &Style::default());
        let (natural, ascent) = fonts.height(face);
        let line_height = if matches!(p.kind, Kind::Heading(_)) { 1.3 } else { 1.5 };
        let full = (face.size * line_height).max(natural).round();
        let mut y = 0.0;
        let rows = lines
            .into_iter()
            .map(|(from, to, frags)| {
                let above = (full - natural) / 2.0 + ascent;
                let picture = frags.iter().filter(|f| f.picture).map(|f| f.height + 2.0);
                let base = picture.fold(above, f32::max).round();
                let row = Row { y, height: base + full - above, base, from, to, inner: Inner::Flow(frags) };
                y += row.height;
                row
            })
            .collect();
        (rows, widest)
    }

    fn code(&self, p: &Para, width: f32, fonts: &dyn Fonts) -> Vec<Row> {
        let face = self.face(p, &Style::default());
        let (natural, ascent) = fonts.height(face);
        let height = (natural + 2.0).round();
        let columns = ((width / self.cell) as usize).max(1);
        let (mut rows, mut start) = (Vec::new(), 0);
        for text in p.text.split('\n') {
            let line = Rc::new(Shaped::new(text.to_string(), columns));
            for row in 0..line.rows.len() {
                let (from, to) = line.range(row);
                rows.push(Row {
                    y: rows.len() as f32 * height,
                    height,
                    base: 1.0 + ascent,
                    from: start + from,
                    to: start + to,
                    inner: Inner::Code { line: line.clone(), start, row },
                });
            }
            start += text.len() + 1;
        }
        rows
    }

    fn indent(p: &Para) -> f32 {
        p.nest.iter().map(|n| if *n == Nest::Quote { QUOTE } else { LIST }).sum()
    }

    fn layout(&mut self, fonts: &dyn Fonts) {
        let full = (self.width - 2.0 * MARGIN).clamp(40.0, WIDEST);
        self.left = ((self.width - full) / 2.0).max(0.0).round();
        let mut placed: Vec<Placed> = Vec::with_capacity(self.doc.paras.len());
        let (mut y, mut gap) = (18.0, 0.0f32);
        while placed.len() < self.doc.paras.len() {
            let i = placed.len();
            let p = &self.doc.paras[i];
            let (before, after) = gaps(p);
            if i > 0 {
                y += gap.max(before * self.size).round();
            }
            gap = after * self.size;
            let indent = Self::indent(p).min(full - 40.0);
            let (x, width) = (self.left + indent, full - indent);
            match p.kind {
                Kind::Cell { table, .. } => {
                    let same = |p: &Para| matches!(p.kind, Kind::Cell { table: t, .. } if t == table);
                    let count = self.doc.paras[i..].iter().take_while(|p| same(p)).count();
                    y = self.table(i..i + count, table, (x, y), width, fonts, &mut placed);
                    continue;
                }
                Kind::Code => {
                    let rows = self.code(p, width - 2.0 * CODE_X, fonts);
                    let height = rows.iter().map(|r| r.height).sum::<f32>() + 2.0 * CODE_Y;
                    placed.push(Placed { x, y, width, height, dx: CODE_X, dy: CODE_Y, rows });
                    y += height;
                }
                Kind::Rule => {
                    placed.push(Placed { x, y, width, height: 1.0, ..Default::default() });
                    y += 1.0;
                }
                _ => {
                    let (rows, _) = self.flow(p, width, fonts);
                    let height = rows.iter().map(|r| r.height).sum::<f32>();
                    placed.push(Placed { x, y, width, height, dx: 0.0, dy: 0.0, rows });
                    y += height;
                }
            }
        }
        self.placed = placed;
        self.total = y + 24.0;
    }

    /// Lays out the cells and returns the bottom of the table.
    fn table(
        &self,
        cells: Range<usize>,
        table: usize,
        (left, top): (f32, f32),
        width: f32,
        fonts: &dyn Fonts,
        placed: &mut Vec<Placed>,
    ) -> f32 {
        let align = &self.doc.tables[table];
        let count = align.len().max(1);
        let paras = &self.doc.paras[cells];
        // Every column wants the width of its text and needs that of a word.
        let mut want = vec![0.0f32; count];
        let mut need = vec![0.0f32; count];
        for (i, p) in paras.iter().enumerate() {
            let c = i % count;
            want[c] = want[c].max(self.flow(p, f32::MAX, fonts).1.ceil() + 2.0 * CELL_X);
            let longest = self.pieces(p, width / 3.0, fonts).iter().map(|p| p.width).fold(0.0, f32::max);
            need[c] = need[c].max(longest.ceil() + 2.0 * CELL_X).min(want[c]);
        }
        let (wants, needs): (f32, f32) = (want.iter().sum(), need.iter().sum());
        let widths: Vec<f32> = if wants <= width {
            want
        } else if needs <= width {
            let share = (width - needs) / (wants - needs).max(1.0);
            need.iter().zip(&want).map(|(n, w)| (n + (w - n) * share).floor()).collect()
        } else {
            let least = 2.0 * CELL_X + self.size;
            need.iter().map(|n| (n * width / needs).floor().max(least)).collect()
        };
        let mut y = top;
        for line in paras.chunks(count) {
            let mut x = left;
            let mut tallest = 0.0f32;
            let first = placed.len();
            for (c, p) in line.iter().enumerate() {
                let inner = (widths[c] - 2.0 * CELL_X).max(1.0);
                let (mut rows, _) = self.flow(p, inner, fonts);
                let share = match align.get(c) {
                    Some(Align::Center) => 0.5,
                    Some(Align::Right) => 1.0,
                    _ => 0.0,
                };
                for row in &mut rows {
                    let Inner::Flow(frags) = &mut row.inner else { continue };
                    let end = frags.last().map_or(0.0, |f| f.x + f.width);
                    let shift = ((inner - end) * share).max(0.0).floor();
                    frags.iter_mut().for_each(|f| f.x += shift);
                }
                tallest = tallest.max(rows.iter().map(|r| r.height).sum::<f32>());
                placed.push(Placed { x, y, width: widths[c], height: 0.0, dx: CELL_X, dy: CELL_Y, rows });
                x += widths[c];
            }
            let height = tallest + 2.0 * CELL_Y;
            placed[first..].iter_mut().for_each(|p| p.height = height);
            y += height;
        }
        y
    }

    fn x_of(&self, para: usize, row: &Row, at: usize, fonts: &dyn Fonts) -> f32 {
        match &row.inner {
            Inner::Code { line, start, row } => {
                line.column_of(*row, at.saturating_sub(*start)) as f32 * self.cell
            }
            Inner::Flow(frags) => {
                let text = &self.doc.paras[para].text;
                for f in frags {
                    if at <= f.from {
                        return f.x;
                    }
                    if at < f.to {
                        let part = if f.picture { 0.0 } else { fonts.width(f.face, &text[f.from..at]) };
                        return f.x + part.min(f.width);
                    }
                }
                frags.last().map_or(0.0, |f| f.x + f.width)
            }
        }
    }

    fn at_of(&self, para: usize, row: &Row, x: f32, fonts: &dyn Fonts) -> usize {
        match &row.inner {
            Inner::Code { line, start, row } => start + line.at_column(*row, x / self.cell),
            Inner::Flow(frags) => {
                let Some(f) = frags.iter().find(|f| x < f.x + f.width).or(frags.last()) else {
                    return row.from;
                };
                if x <= f.x {
                    return f.from;
                }
                if x >= f.x + f.width || f.picture {
                    return if x < f.x + f.width / 2.0 { f.from } else { f.to };
                }
                let text = &self.doc.paras[para].text[f.from..f.to];
                let mut stops: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
                stops.push(text.len());
                let part = |i: usize| fonts.width(f.face, &text[..stops[i]]);
                // The last stop that is not to the right of the point.
                let (mut a, mut b) = (0, stops.len() - 1);
                while b - a > 1 {
                    let m = (a + b) / 2;
                    if part(m) <= x - f.x { a = m } else { b = m }
                }
                let nearer = if x - f.x - part(a) > part(b) - (x - f.x) { b } else { a };
                f.from + stops[nearer]
            }
        }
    }

    /// The paragraph nearest to a point and the row in it.
    fn nearest(&self, x: f32, y: f32) -> Option<(usize, Option<&Row>)> {
        let y = y + self.scroll;
        let away = |v: f32, from: f32, size: f32| (from - v).max(v - from - size).max(0.0);
        let best = self.placed.iter().enumerate().min_by(|(_, a), (_, b)| {
            let far = |p: &Placed| (away(y, p.y, p.height), away(x, p.x, p.width));
            far(a).partial_cmp(&far(b)).unwrap_or(std::cmp::Ordering::Equal)
        })?;
        let (i, p) = best;
        let inside = y - p.y - p.dy;
        let row = p.rows.iter().find(|r| inside < r.y + r.height).or(p.rows.last());
        Some((i, row))
    }

    /// Scrolls to a heading; false if there is no such name.
    pub fn go(&mut self, name: &str) -> bool {
        let lower = name.to_lowercase();
        let Some(&i) = self.doc.anchors.get(name).or(self.doc.anchors.get(&lower)) else {
            return name.is_empty() && { self.scroll = 0.0; true };
        };
        let Some(p) = self.placed.get(i) else { return false };
        self.scroll = p.y - 10.0;
        self.clamp();
        true
    }

    fn clamp(&mut self) {
        self.scroll = self.scroll.min(self.total - self.height).max(0.0);
    }

    /// Bars of quotations, frames, markers of lists.
    fn decorate(&self, i: usize, fonts: &dyn Fonts, scene: &mut Scene) {
        let (p, at) = (&self.doc.paras[i], &self.placed[i]);
        let y = at.y - self.scroll;
        let mut x = self.left;
        for (level, n) in p.nest.iter().enumerate() {
            let first = !matches!(p.kind, Kind::Cell { column, .. } if column > 0);
            if *n == Nest::Quote && first {
                let next = self.doc.paras.iter().zip(&self.placed).skip(i + 1);
                let mut next = next.filter(|(_, a)| a.y > at.y);
                let bottom = match next.next() {
                    Some((q, a)) if q.nest.get(..=level) == p.nest.get(..=level) => a.y - self.scroll,
                    _ => y + at.height,
                };
                scene.rect(x, y, 3.0, bottom - y, kind::QUOTE);
            }
            x += if *n == Nest::Quote { QUOTE } else { LIST };
        }
        match p.kind {
            Kind::Code => scene.rect(at.x, y, at.width, at.height, kind::CODE),
            Kind::Rule => scene.rect(at.x, y, at.width, 1.0, kind::LINE),
            Kind::Cell { table, row, column } => {
                if row == 0 {
                    scene.rect(at.x, y, at.width, at.height, kind::HEADER);
                    scene.rect(at.x, y, at.width, 1.0, kind::LINE);
                }
                scene.rect(at.x, y + at.height, at.width, 1.0, kind::LINE);
                scene.rect(at.x, y, 1.0, at.height, kind::LINE);
                if column + 1 == self.doc.tables[table].len() {
                    scene.rect(at.x + at.width, y, 1.0, at.height + 1.0, kind::LINE);
                }
            }
            _ => {}
        }
        let (Some(marker), Some(row)) = (&p.marker, at.rows.first()) else { return };
        let base = y + at.dy + row.y + row.base;
        let middle = base - self.size * 0.34;
        match marker {
            Marker::Bullet => scene.rect(at.x - 15.0, middle - 2.5, 5.0, 5.0, kind::DOT),
            Marker::Task(on) => {
                let kind = if *on { kind::CHECKED } else { kind::UNCHECKED };
                scene.rect(at.x - 22.0, (middle - 7.5).round(), 15.0, 15.0, kind);
            }
            Marker::Number(n) => {
                let face = self.face(p, &Style::default());
                let face = Face { size: self.size, bold: false, ..face };
                let text = format!("{n}.");
                let x = at.x - 7.0 - fonts.width(face, &text);
                scene.text(&text, x, base - fonts.height(face).1, face, tone::SECONDARY);
            }
        }
    }
}

impl Content for Article {
    fn resize(&mut self, width: f32, height: f32, size: f32, fonts: &dyn Fonts) {
        // The first visible paragraph stays where it was.
        let first = self.placed.iter().position(|p| p.y + p.height > self.scroll);
        let first = first.map(|i| (i, (self.scroll - self.placed[i].y) / self.placed[i].height.max(1.0)));
        self.size = size + 1.0;
        (self.width, self.height) = (width, height);
        let code = Face { size: font_size(Kind::Code, self.size), bold: false, italic: false, mono: true };
        self.cell = (fonts.width(code, &"0".repeat(64)) / 64.0).max(1.0);
        self.layout(fonts);
        if let Some((i, part)) = first.filter(|_| self.scroll > 0.0) {
            self.scroll = self.placed[i].y + part * self.placed[i].height;
        }
        self.clamp();
    }

    fn paint(&self, Marks { selection, needle }: Marks, fonts: &dyn Fonts, scene: &mut Scene) {
        let seen = |p: &Placed| {
            p.y + p.height >= self.scroll && p.y <= self.scroll + self.height
        };
        for (i, at) in self.placed.iter().enumerate().filter(|(_, p)| seen(p)) {
            self.decorate(i, fonts, scene);
            let p = &self.doc.paras[i];
            let last = at.rows.len().saturating_sub(1);
            let places: Vec<_> = needle.map_or(Vec::new(), |n| n.all(&p.text).collect());
            for (n, row) in at.rows.iter().enumerate() {
                let y = at.y - self.scroll + at.dy + row.y;
                if y > self.height || y + row.height < 0.0 {
                    continue;
                }
                let x = at.x + at.dx;
                if let Inner::Flow(frags) = &row.inner {
                    for f in frags.iter().filter(|f| f.face.mono && !f.picture) {
                        let top = y + row.base - f.ascent - 1.0;
                        scene.rect(x + f.x - CHIP, top, f.width + 2.0 * CHIP, f.height + 2.0, kind::CODE);
                    }
                }
                for (a, b) in found(&places, selection, i, (row.from, row.to)) {
                    let (a, b) = (self.x_of(i, row, a, fonts), self.x_of(i, row, b, fonts));
                    scene.rect(x + a, y, b - a, row.height, kind::FOUND);
                }
                if let Some((a, b, more)) = covered(selection, i, row.from, row.to) {
                    let (a, b) = (self.x_of(i, row, a, fonts), self.x_of(i, row, b, fonts));
                    let tail = if more && n == last { 5.0 } else { 0.0 };
                    if b + tail > a {
                        scene.rect(x + a, y, b + tail - a, row.height, kind::SELECTION);
                    }
                }
                match &row.inner {
                    Inner::Code { line, row: r, .. } => {
                        let face = self.face(p, &Style::default());
                        line.pieces(*r, 0..usize::MAX, |column, tone, text| {
                            scene.text(text, x + column as f32 * self.cell, y + 1.0, face, tone);
                        });
                    }
                    Inner::Flow(frags) => {
                        for f in frags {
                            let style = &p.spans[f.span].style;
                            let top = y + row.base - f.ascent;
                            if let Some(source) = self.picture(style).filter(|_| f.picture) {
                                scene.pictures.push(PagePicture {
                                    source: source.clone(),
                                    x: x + f.x,
                                    y: top,
                                    width: f.width,
                                    height: f.height,
                                });
                                continue;
                            }
                            let quiet = p.nest.contains(&Nest::Quote)
                                || p.kind == Kind::Heading(6)
                                || style.image.is_some();
                            let tone = match () {
                                _ if style.link.as_ref().is_some_and(|l| !l.is_empty()) => tone::LINK,
                                _ if quiet => tone::SECONDARY,
                                _ => tone::NORMAL,
                            };
                            scene.text(&p.text[f.from..f.to], x + f.x, top, f.face, tone);
                            if style.strike {
                                let middle = (y + row.base - f.face.size * 0.28).round();
                                scene.rect(x + f.x, middle, f.width, 1.0, kind::STRIKE);
                            }
                        }
                    }
                }
            }
        }
    }

    fn hit(&self, x: f32, y: f32, fonts: &dyn Fonts) -> Pos {
        match self.nearest(x, y) {
            Some((i, Some(row))) => {
                let p = &self.placed[i];
                Pos::new(i, self.at_of(i, row, x - p.x - p.dx, fonts))
            }
            Some((i, None)) => Pos::new(i, 0),
            None => Pos::default(),
        }
    }

    fn link(&self, x: f32, y: f32) -> Option<Rc<str>> {
        let (i, row) = self.nearest(x, y)?;
        let (p, row) = (&self.placed[i], row?);
        let Inner::Flow(frags) = &row.inner else { return None };
        let (x, y) = (x - p.x - p.dx, y + self.scroll - p.y - p.dy);
        let over = |f: &&Frag| x >= f.x && x < f.x + f.width && y >= row.y && y < row.y + row.height;
        let f = frags.iter().find(over)?;
        self.doc.paras[i].spans[f.span].style.link.clone().filter(|l| !l.is_empty())
    }

    fn scroll(&mut self, _: f32, dy: f32) {
        self.scroll += dy;
        self.clamp();
    }

    fn bars(&self) -> (Bar, Bar) {
        if self.total <= self.height {
            return (Bar::WHOLE, Bar::WHOLE);
        }
        let at = self.scroll / (self.total - self.height);
        (Bar { at, size: self.height / self.total }, Bar::WHOLE)
    }

    fn scroll_to(&mut self, vertical: bool, at: f32) {
        if vertical {
            self.scroll = at.clamp(0.0, 1.0) * (self.total - self.height);
            self.clamp();
        }
    }

    fn show(&mut self, place: Pos, _: &dyn Fonts) {
        let Some(p) = self.placed.get(place.line) else { return };
        let row = p.rows.iter().rfind(|r| r.from <= place.at).or(p.rows.first());
        let (y, height) = row.map_or((p.y, p.height), |r| (p.y + p.dy + r.y, r.height));
        if y < self.scroll || y + height > self.scroll + self.height {
            self.scroll = y - self.height / 3.0;
            self.clamp();
        }
    }

    fn top(&self) -> Pos {
        let first = self.placed.iter().position(|p| p.y + p.height > self.scroll);
        Pos::new(first.unwrap_or(0), 0)
    }

    fn joint(&self, n: usize) -> &'static str {
        self.doc.joint(n)
    }
}

/// The lines are paragraphs here.
impl Lines for Article {
    fn count(&self) -> usize {
        self.doc.paras.len()
    }

    fn line(&self, n: usize) -> String {
        self.doc.paras.get(n).map(|p| p.text.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{tests::Fake, text};
    use commander_core::lines::Needle;

    fn article(source: &str, width: f32) -> Article {
        let mut a = Article::new(Doc::parse(source), |_| None);
        a.resize(width, 300.0, 9.0, &Fake);
        assert_eq!(a.placed.len(), a.doc.paras.len());
        a
    }

    /// All rows of the text, as they are seen.
    fn rows(a: &Article) -> Vec<String> {
        let row = |i: usize, r: &Row| a.doc.paras[i].text[r.from..r.to].to_string();
        a.placed.iter().enumerate().flat_map(|(i, p)| p.rows.iter().map(move |r| row(i, r))).collect()
    }

    #[test]
    fn words_are_wrapped() {
        // The size of the text is 10, so 20 characters fit into 100.
        let a = article("one two **three**four five *six*, seven\n\nabcdefghijklmnopqrstuvwxyz", 148.0);
        let want = ["one two threefour", "five six, seven", "abcdefghijklmnopqrst", "uvwxyz"];
        assert_eq!(rows(&a), want);
        let a = article("one  \ntwo\n\nправда ли, что `код длиннее строки`?", 148.0);
        assert_eq!(rows(&a), ["one", "two", "правда ли, что код", "длиннее строки?"]);
    }

    #[test]
    fn every_place_can_be_pointed_at() {
        let source = "# Head\n\ntext with **bold *mix*** and `code x` [link](a.md) end of it\n\n- item\n  1. inner\n\n> quote\n\n```\n\tcode\nmore\n```\n\n|a|b|\n|-|:-:|\n|one|two three|\n\n漢字漢字漢字漢字漢字漢字漢字漢字";
        for width in [148.0, 260.0, 900.0] {
            let mut a = article(source, width);
            a.resize(width, 5000.0, 9.0, &Fake);
            let mut places = 0;
            for (i, p) in a.placed.iter().enumerate() {
                let line = a.line(i);
                for r in &p.rows {
                    let stops = line.char_indices().map(|(i, _)| i).chain([line.len()]);
                    for at in stops.filter(|at| (r.from..=r.to).contains(at)) {
                        let x = p.x + p.dx + a.x_of(i, r, at, &Fake);
                        let hit = a.hit(x + 0.1, p.y + p.dy + r.y + 1.0, &Fake);
                        assert_eq!(hit, Pos::new(i, at), "{width} {line:?}");
                        places += 1;
                    }
                }
                // Nothing sticks out.
                let end = p.rows.iter().map(|r| a.x_of(i, r, r.to, &Fake)).fold(0.0, f32::max);
                assert!(p.dx + end <= p.width + 0.1 && p.x + p.width <= width, "{width} {line:?}");
            }
            assert!(places > 100);
            let mut scene = Scene::default();
            let selection = (Pos::new(0, 1), Pos::new(a.count() - 1, 3));
            a.paint(Marks { selection, needle: None }, &Fake, &mut scene);
            assert!(scene.runs.iter().any(|r| r.text == "link" && r.tone == tone::LINK));
            // Found text is seen in all kinds of paragraphs.
            let needle = Needle::new("O").unwrap();
            let marks = Marks { selection: Default::default(), needle: Some(&needle) };
            let mut scene = Scene::default();
            a.paint(marks, &Fake, &mut scene);
            let boxes = scene.boxes.iter().filter(|b| b.kind == kind::FOUND);
            // bold, code, of, quote, code, more, one, two
            assert_eq!(boxes.count(), 8);
        }
    }

    #[test]
    fn copying_and_links() {
        let a = article("one **two** three\n\n- a\n- b\n\n|x|y|\n|-|-|\n|1|[2](z.md)|", 900.0);
        let all = (Pos::new(0, 4), Pos::new(a.count() - 1, 1));
        assert_eq!(text(&a, all, 1000), "two three\n\na\nb\n\nx\ty\n1\t2");
        let p = a.placed.last().unwrap();
        assert_eq!(a.link(p.x + p.dx + 1.0, p.y + p.dy + 3.0).as_deref(), Some("z.md"));
        assert_eq!(a.link(p.x + 1.0, p.y + 1.0), None);
        assert_eq!(a.link(1.0, 1.0), None);
    }

    #[test]
    fn scrolling_and_anchors() {
        let source: String = (0..50).map(|i| format!("## Part {i}\n\nsome text\n\n")).collect();
        let mut a = article(&source, 400.0);
        assert!(a.go("part-30") && !a.go("nothing"));
        assert_eq!(a.top().line, 60);
        a.resize(200.0, 300.0, 12.0, &Fake);
        assert_eq!(a.top().line, 60);
        a.scroll_to(true, 1.0);
        assert_eq!(a.bars().0.at, 1.0);
        a.show(Pos::new(3, 2), &Fake);
        assert!(a.top().line <= 3);
        assert_eq!(article("", 300.0).hit(5.0, 5.0, &Fake), Pos::default());
    }
}
