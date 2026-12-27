//! Lays out paragraphs and tables on pages.

use super::drawing::{Anchor, Axis, Offset, Wrap};
use super::styles::Border;
use super::{Around, Block, Cell_, Document, Merge, Paragraph, Section, Table};
use crate::draw::{Matrix, Op};
use crate::package::Links;
use crate::text::{Align, At, End};
use crate::xml::Node;
use crate::{numbers, Page, Trouble};
use std::collections::HashMap;
use std::rc::Rc;

/// A broken document must not fill the whole memory.
const MOST_PAGES: usize = 5000;
/// Text is not squeezed into a narrower place beside a picture.
const NARROW: f32 = 36.0;

/// A part of the text that is not divided between pages: a line or a row.
struct Strip {
    /// The space above it, which is left out at the beginning of a page.
    before: f32,
    height: f32,
    after: f32,
    ops: Vec<Op>,
    end: End,
    /// The foot notes it refers to.
    marks: Vec<usize>,
    /// Where the rest of the paragraph begins.
    next: At,
}

/// Where a line may be: how far it has to go down and its left and right edge.
type Slot<'s> = dyn Fn(f32, f32) -> (f32, f32, f32) + 's;

fn free(_: f32, _: f32) -> (f32, f32, f32) {
    (0.0, 0.0, f32::MAX)
}

/// Draws a straight border.
fn draw_border(b: &Border, from: (f32, f32), to: (f32, f32)) -> Vec<Op> {
    if !b.double {
        return vec![Op::line(from, to, b.color, b.width, &b.dashes)];
    }
    // Two thin lines instead of one.
    let d = b.width.max(0.5);
    let (dx, dy) = if from.0 == to.0 { (d, 0.0) } else { (0.0, d) };
    [-1.0, 1.0]
        .map(|s| Op::line((from.0 + dx * s, from.1 + dy * s), (to.0 + dx * s, to.1 + dy * s), b.color, d * 0.6, &[]))
        .into()
}

/// The borders of a table that have been drawn: from, to and how wide.
type Drawn = Vec<((f32, f32), (f32, f32), f32)>;

/// Draws the part of a border that no other cell has drawn yet; `y` is where
/// the row is.
fn trace(b: &Border, from: (f32, f32), to: (f32, f32), y: f32, drawn: &mut Drawn) -> Vec<Op> {
    let upright = from.0 == to.0;
    // The place of the line and its beginning and end along it.
    let see = |f: (f32, f32), t: (f32, f32)| if f.0 == t.0 { (f.0, f.1, t.1) } else { (f.1, f.0, t.0) };
    let (place, start, end) = see((from.0, from.1 + y), (to.0, to.1 + y));
    let mut left = vec![(start, end)];
    for (f, t, width) in drawn.iter() {
        let (p, a, b_) = see(*f, *t);
        if (f.0 == t.0) != upright || (p - place).abs() > 0.05 || *width < b.width {
            continue;
        }
        left = left.into_iter().flat_map(|(s, e)| [(s, e.min(a)), (s.max(b_), e)]).filter(|(s, e)| e - s > 0.05).collect();
    }
    drawn.push(((from.0, from.1 + y), (to.0, to.1 + y), b.width));
    let part = |(s, e): (f32, f32)| {
        if upright { draw_border(b, (from.0, s - y), (from.0, e - y)) } else { draw_border(b, (s, from.1), (e, from.1)) }
    };
    left.into_iter().flat_map(part).collect()
}

impl Paragraph {
    /// The lines from a certain place on, for a place of this width. If they are
    /// higher than `room`, only two of those that do not fit are looked for.
    fn strips(&self, from: At, width: f32, room: f32, slot: &Slot) -> Vec<Strip> {
        let format = &self.format;
        let Some(shaped) = &self.shaped else { return Vec::new() };
        let mut out: Vec<Strip> = Vec::new();
        let (left, right) = (format.rule.left.min(format.rule.left + format.rule.first), width - format.rule.right);
        let (left, right) = if format.rule.backwards { (width - right, width - left) } else { (left, right) };
        let [top, side, bottom, other, between] = &format.borders;
        let mut at = from;
        let mut y = 0.0;
        let mut more = 0;
        loop {
            let (skip, a, b) = slot(y, shaped.natural());
            let mut line = shaped.line(at, width, a, b);
            let stuck = line.next == at && line.end != End::Paragraph;
            let broken = matches!(line.end, End::Page | End::Column);
            let last = line.end == End::Paragraph || stuck || broken && self.stays && shaped.ends(line.next);
            let mut ops = Vec::new();
            let (mut above, mut below) = (0.0, 0.0);
            // The line above the first line of a paragraph belongs to it.
            let first = at == At::default();
            let upper = if self.joined[0] { between } else { top };
            if let Some(b) = upper.as_ref().filter(|_| first) {
                above = b.space + b.width;
                ops.extend(draw_border(b, (left, b.width / 2.0), (right, b.width / 2.0)));
            }
            if let Some(b) = bottom.as_ref().filter(|_| last && !self.joined[1]) {
                below = b.space + b.width;
                let y = above + line.height + b.space + b.width / 2.0;
                ops.extend(draw_border(b, (left, y), (right, y)));
            }
            let height = above + line.height + below;
            let after = if last { format.after } else { 0.0 };
            for (b, x) in [(side, left), (other, right)] {
                if let Some(b) = b {
                    let x = if x == left { x - b.space - b.width / 2.0 } else { x + b.space + b.width / 2.0 };
                    ops.extend(draw_border(b, (x, 0.0), (x, height)));
                }
            }
            if let Some(color) = format.shade {
                // The colour goes on between paragraphs that belong together.
                let more = if last && self.joined[1] { after } else { 0.0 };
                ops.insert(0, Op::rect(left, 0.0, (right - left).max(0.0), height + more, color));
            }
            if !line.ops.is_empty() {
                let text = std::mem::take(&mut line.ops);
                if above > 0.0 { ops.push(Op::moved(0.0, above, text)) } else { ops.extend(text) }
            }
            if skip > 0.0 {
                ops = vec![Op::moved(0.0, skip, ops)];
            }
            y += skip + height;
            out.push(Strip {
                before: if first { (format.before - self.given).max(0.0) } else { 0.0 },
                height: skip + height,
                after,
                ops,
                end: line.end,
                marks: line.marks,
                next: line.next,
            });
            at = line.next;
            more += (y > room) as usize;
            if last || more > 2 {
                return out;
            }
        }
    }
}

/// A row with everything that is in it.
struct LaidRow {
    height: f32,
    cells: Vec<LaidCell>,
    header: bool,
    /// Does not go on on the next page.
    whole: bool,
}

struct LaidCell {
    x: f32,
    width: f32,
    strips: Vec<Strip>,
    /// How many rows it goes over.
    rows: usize,
    /// Another cell above goes over this one.
    hidden: bool,
    margins: [f32; 4],
    align: Align,
    borders: [Option<Border>; 4],
    shade: Option<crate::draw::Color>,
}

fn content(strips: &[Strip]) -> f32 {
    strips.iter().map(|s| s.before + s.height + s.after).sum()
}

impl LaidCell {
    fn draw(&self, height: f32, y: f32, drawn: &mut Drawn, out: &mut Vec<Op>) {
        let row = y;
        let (x, w) = (self.x, self.width);
        if let Some(color) = self.shade {
            out.push(Op::rect(x, 0.0, w, height, color));
        }
        let room = height - self.margins[1] - self.margins[3] - content(&self.strips);
        let mut y = self.margins[1]
            + match self.align {
                Align::Center => (room / 2.0).max(0.0),
                Align::Right => room.max(0.0),
                _ => 0.0,
            };
        for s in &self.strips {
            y += s.before;
            if !s.ops.is_empty() {
                out.push(Op::moved(x + self.margins[0], y, s.ops.clone()));
            }
            y += s.height + s.after;
        }
        let corners = [((x, 0.0), (x + w, 0.0)), ((x, 0.0), (x, height)), ((x, height), (x + w, height)), ((x + w, 0.0), (x + w, height))];
        for (b, (from, to)) in self.borders.iter().zip(corners) {
            if let Some(b) = b {
                out.extend(trace(b, from, to, row, drawn));
            }
        }
    }
}

struct LaidTable {
    rows: Vec<LaidRow>,
}

impl LaidTable {
    /// Draws a row; cells that go over several rows need the heights of those
    /// that follow on this page. `y` is the place of the row.
    fn row(&self, number: usize, until: usize, y: f32, drawn: &mut Drawn) -> Vec<Op> {
        drawn.retain(|d| d.1 .1 > y - 0.5);
        let row = &self.rows[number];
        let mut out = Vec::new();
        for cell in row.cells.iter().filter(|c| !c.hidden) {
            let end = (number + cell.rows).min(until).max(number + 1);
            cell.draw(self.rows[number..end].iter().map(|r| r.height).sum(), y, drawn, &mut out);
        }
        // Colours must not cover the borders of the neighbours.
        let (mut fills, lines): (Vec<Op>, Vec<Op>) = out.into_iter().partition(|op| matches!(op, Op::Fill(..)));
        fills.extend(lines);
        fills
    }

    /// The rows that have to stay together with this one because of joined
    /// cells: the number of the first row after them.
    fn group(&self, number: usize) -> usize {
        let mut end = number + 1;
        let mut i = number;
        while i < end {
            end = self.rows[i].cells.iter().filter(|c| !c.hidden).fold(end, |e, c| e.max(i + c.rows)).min(self.rows.len());
            i += 1;
        }
        end
    }
}

impl Document<'_> {
    fn lay_cell(&self, cell: &Cell_, x: f32, width: f32, least: f32) -> LaidCell {
        let inner = (width - cell.margins[0] - cell.margins[2]).max(4.0);
        let strips = if cell.turn == 0.0 {
            self.strips(&cell.blocks, inner)
        } else {
            // Turned text runs along the height of the row or takes what it needs.
            let natural = |b: &Block| match b {
                Block::Paragraph(p) => p.shaped.as_ref().map_or(0.0, |s| s.widths().0),
                Block::Table(t) => t.columns.iter().sum(),
            };
            let long = cell.blocks.iter().map(natural).fold(0.0, f32::max).clamp(10.0, 400.0) + 0.1;
            let room = least - cell.margins[1] - cell.margins[3];
            let long = if room > 8.0 { room } else { long };
            let (ops, height) = self.stack(&cell.blocks, long);
            let side = match cell.align {
                Align::Center => (inner - height) / 2.0,
                Align::Right => inner - height,
                _ => 0.0,
            }
            .max(0.0);
            let m = if cell.turn < 0.0 {
                Matrix::turn(-90.0).then(Matrix::shift(side, long))
            } else {
                Matrix::turn(90.0).then(Matrix::shift(inner - side, 0.0))
            };
            vec![Strip {
                before: 0.0,
                height: long,
                after: 0.0,
                ops: vec![Op::Group(m, None, ops.into())],
                end: End::Paragraph,
                marks: Vec::new(),
                next: At::default(),
            }]
        };
        LaidCell {
            x,
            width,
            strips,
            rows: 1,
            hidden: cell.merge == Merge::Continue,
            margins: cell.margins,
            align: if cell.turn == 0.0 { cell.align } else { Align::Left },
            borders: cell.borders.clone(),
            shade: cell.shade,
        }
    }

    fn lay_table(&self, table: &Table, width: f32) -> LaidTable {
        let mut places = vec![match table.align {
            Align::Center => (width - table.columns.iter().sum::<f32>()) / 2.0,
            Align::Right => width - table.columns.iter().sum::<f32>(),
            _ => table.left,
        }];
        for w in &table.columns {
            places.push(places[places.len() - 1] + w);
        }
        let sum = places[0] + places[places.len() - 1];
        let mut rows: Vec<LaidRow> = Vec::new();
        for row in &table.rows {
            let cells: Vec<LaidCell> = row
                .cells
                .iter()
                .map(|c| {
                    let (from, to) = (places[c.column], places[c.column + c.span]);
                    let mut cell = self.lay_cell(c, from, to - from, row.height);
                    if table.backwards {
                        // The same distance, but from the right.
                        cell.x = if table.align == Align::Left { width - to } else { sum - to };
                        cell.borders.swap(1, 3);
                    }
                    cell
                })
                .collect();
            let need = |c: &LaidCell| content(&c.strips) + c.margins[1] + c.margins[3];
            // Cells that go over several rows are looked at below.
            let own = row.cells.iter().zip(&cells).filter(|(c, _)| c.merge == Merge::None).map(|(_, l)| need(l));
            // The line above a row belongs to it.
            let line = row.cells.iter().filter_map(|c| c.borders[1].as_ref()).map(|b| b.width).fold(0.0, f32::max);
            let own = own.fold(0.0, f32::max) + line;
            let height = if row.exact { row.height.max(1.0) } else { own.max(row.height).max(if own == 0.0 { 1.0 } else { 0.0 }) };
            rows.push(LaidRow { height, cells, header: row.header, whole: row.whole || row.exact });
        }
        for r in 0..rows.len() {
            for c in 0..rows[r].cells.len() {
                if table.rows[r].cells[c].merge != Merge::Start {
                    continue;
                }
                let place = (table.rows[r].cells[c].column, table.rows[r].cells[c].span);
                let goes_on = |row: &super::Row| {
                    row.cells.iter().any(|o| o.merge == Merge::Continue && (o.column, o.span) == place)
                };
                let count = 1 + table.rows[r + 1..].iter().take_while(|row| goes_on(row)).count();
                let cell = &mut rows[r].cells[c];
                cell.rows = count;
                let need = content(&cell.strips) + cell.margins[1] + cell.margins[3];
                // The last border is that of the last cell.
                if count > 1 {
                    let below = table.rows[r + count - 1].cells.iter().find(|o| (o.column, o.span) == place);
                    cell.borders[2] = below.and_then(|o| o.borders[2].clone());
                }
                let have: f32 = rows[r..r + count].iter().map(|r| r.height).sum();
                if need > have && !table.rows[r + count - 1].exact {
                    rows[r + count - 1].height += need - have;
                }
            }
        }
        LaidTable { rows }
    }

    /// Everything one under another in a place that is as high as needed.
    fn strips(&self, blocks: &[Block], width: f32) -> Vec<Strip> {
        let mut out = Vec::new();
        for (i, block) in blocks.iter().enumerate() {
            match block {
                Block::Paragraph(p) => {
                    // The empty paragraph that has to follow a table is not seen.
                    let after_table = i > 0 && matches!(blocks[i - 1], Block::Table(_));
                    let mut strips = p.strips(At::default(), width, f32::MAX, &free);
                    if after_table && i + 1 == blocks.len() && strips.len() == 1 && strips[0].ops.is_empty() && blocks.len() > 1 {
                        continue;
                    }
                    if let Some(first) = strips.first_mut() {
                        let place = |a: &Anchor| (self.along(&a.x, a.width, width), self.along(&a.y, a.height, a.height));
                        let mut ops = Vec::new();
                        for (over, a) in p.anchors.iter().map(|a| (!a.behind, a)) {
                            let (x, y) = place(a);
                            let op = Op::moved(x, y, a.ops.clone());
                            if over { first.ops.push(op) } else { ops.push(op) }
                        }
                        ops.append(&mut first.ops);
                        first.ops = ops;
                        // Text beside a picture is not possible here, so it goes on below.
                        let apart = p.anchors.iter().filter(|a| a.wrap == Wrap::Apart).map(|a| place(a).1 + a.height).fold(0.0, f32::max);
                        let whole: f32 = strips.iter().map(|s| s.height).sum();
                        if let Some(last) = strips.last_mut() {
                            last.after += (apart - whole).max(0.0);
                        }
                    }
                    out.append(&mut strips);
                }
                Block::Table(t) => {
                    let laid = self.lay_table(t, width);
                    let (mut drawn, mut y) = (Drawn::new(), 0.0);
                    for n in 0..laid.rows.len() {
                        out.push(Strip {
                            before: 0.0,
                            height: laid.rows[n].height,
                            after: 0.0,
                            ops: laid.row(n, laid.rows.len(), y, &mut drawn),
                            end: End::Paragraph,
                            marks: laid.rows[n].cells.iter().flat_map(|c| &c.strips).flat_map(|s| s.marks.clone()).collect(),
                            next: At::default(),
                        });
                        y += laid.rows[n].height;
                    }
                }
            }
        }
        out
    }

    /// The same as drawings and how high they are altogether.
    pub(super) fn stack(&self, blocks: &[Block], width: f32) -> (Vec<Op>, f32) {
        let mut out = Vec::new();
        let mut y = 0.0;
        for s in self.strips(blocks, width) {
            y += s.before;
            if !s.ops.is_empty() {
                out.push(Op::moved(0.0, y, s.ops));
            }
            y += s.height + s.after;
        }
        (out, y)
    }

    /// A place inside of an area that is not a page.
    fn along(&self, axis: &Axis, size: f32, area: f32) -> f32 {
        match &axis.offset {
            Offset::Points(p) => *p,
            Offset::Part(p) => p * area,
            Offset::Aligned(Align::Center) => (area - size) / 2.0,
            Offset::Aligned(Align::Right) => area - size,
            Offset::Aligned(_) => 0.0,
        }
    }

    pub(super) fn lay(&self, body: &Node, links: &Links, stop: &dyn Fn() -> bool) -> Result<Vec<Page>, Trouble> {
        let sections = self.sections(body, links);
        let first = sections.first().map(|s| s.0.clone()).ok_or(Trouble::Damaged)?;
        let mut pager = Pager {
            document: self,
            pages: Vec::new(),
            section: first,
            opened: false,
            y: 0.0,
            lowest: 0.0,
            top: 0.0,
            bottom: 0.0,
            column: 0,
            fresh: true,
            forced: true,
            walls: Vec::new(),
            notes: 0.0,
            limit: f32::MAX,
            heights: HashMap::new(),
            stop,
        };
        let count = sections.len();
        for (i, (section, blocks)) in sections.iter().enumerate() {
            let next = sections.get(i + 1).map(|s| s.0.kind.as_str());
            pager.begin(section.clone(), i == 0);
            if section.columns.len() > 1 && next == Some("continuous") {
                pager.balance(blocks);
            }
            pager.blocks(blocks)?;
            if i + 1 == count {
                pager.end_notes()?;
            }
        }
        pager.finish()
    }
}

/// What is on one page.
struct Sheet {
    section: Rc<Section>,
    /// Whether it is the first page of its section.
    first: bool,
    number: i32,
    behind: Vec<Op>,
    text: Vec<Op>,
    front: Vec<Op>,
    notes: Vec<(f32, Vec<Op>)>,
    /// Where the notes end.
    bottom: f32,
}

struct Pager<'d, 'a> {
    document: &'d Document<'a>,
    pages: Vec<Sheet>,
    section: Rc<Section>,
    /// The section has a page already.
    opened: bool,
    y: f32,
    /// The lowest point that the columns of this section have reached.
    lowest: f32,
    /// Where the columns begin and end on this page.
    top: f32,
    bottom: f32,
    column: usize,
    /// Nothing stands in the column yet.
    fresh: bool,
    /// The column began because the document says so.
    forced: bool,
    /// Pictures the text has to go around: left, top, right, bottom and whether
    /// there may be text beside them.
    walls: Vec<([f32; 4], bool)>,
    /// The height of the notes on this page.
    notes: f32,
    /// Columns that have to be of the same height end here.
    limit: f32,
    /// The heights of the headers and footers by the names of their parts.
    heights: HashMap<String, f32>,
    stop: &'d dyn Fn() -> bool,
}

/// The line above the notes with the space around it.
const NOTE_LINE: f32 = 8.0;

impl Pager<'_, '_> {
    /// Begins a section, on a new page if it has to be there.
    fn begin(&mut self, section: Rc<Section>, first: bool) {
        let before = std::mem::replace(&mut self.section, section.clone());
        self.limit = f32::MAX;
        let same = before.width == section.width && before.height == section.height;
        if !first && section.kind == "continuous" && same {
            // It goes on where the other one ended; its header comes on the next page.
            self.top = self.y.max(self.lowest);
            self.y = self.top;
            self.column = 0;
            self.opened = true;
            return;
        }
        self.opened = false;
        self.next_page(true);
        let odd = |n: i32| n.rem_euclid(2) == 1;
        let number = self.pages.last().map_or(1, |p| p.number);
        let wrong = section.kind == "oddPage" && !odd(number) || section.kind == "evenPage" && odd(number);
        if wrong && !first && section.start.is_none() {
            // The empty page belongs to the section before.
            if let Some(page) = self.pages.last_mut() {
                page.section = before;
            }
            self.opened = false;
            self.next_page(true);
        }
    }

    /// Divides the text of a section equally among its columns: finds the lowest
    /// height that is enough.
    fn balance(&mut self, blocks: &[Block]) {
        let count = self.section.columns.len();
        let strips = self.document.strips(blocks, self.section.columns[0].0);
        let fits = |height: f32| {
            let (mut column, mut y) = (0, 0.0);
            for s in &strips {
                let before = if y > 0.0 { s.before } else { 0.0 };
                if y + before + s.height > height + 0.05 {
                    (column, y) = (column + 1, 0.0);
                }
                y += if y > 0.0 { before } else { 0.0 } + s.height + s.after;
            }
            column < count
        };
        let whole = content(&strips);
        let (mut low, mut high) = (whole / count as f32 * 0.8, whole);
        while high - low > 0.5 {
            let middle = (low + high) / 2.0;
            if fits(middle) { high = middle } else { low = middle }
        }
        if self.y + high < self.bottom {
            self.limit = self.y + high + 0.1;
        }
    }

    /// The part with the header or the footer of a page.
    fn part<'s>(&self, list: &'s [Option<String>; 3], page: (bool, i32), section: &Section) -> Option<&'s str> {
        let kind = match page {
            (true, _) if section.first_differs => 1,
            (_, n) if self.document.even && n.rem_euclid(2) == 0 => 2,
            _ => 0,
        };
        list[kind].as_deref()
    }

    /// Reads a header or a footer for a page with this number.
    fn margin(&self, part: &str, number: &str, count: usize, section: &Section) -> (Vec<Op>, f32, Vec<Anchor>) {
        let d = self.document;
        let Some(root) = d.package.xml(part) else { return Default::default() };
        let links = d.package.links(part);
        let around = Around {
            links: &links,
            width: section.area(),
            run: &[],
            paragraph: &[],
            page: Some((number, count)),
            depth: 1,
            note: None,
        };
        let mut blocks = d.blocks(&mut root.children.iter(), &around);
        let mut anchors = Vec::new();
        for b in &mut blocks {
            if let Block::Paragraph(p) = b {
                // They have places on the page and not in the text.
                let (apart, own) = std::mem::take(&mut p.anchors).into_iter().partition(|a| a.wrap == Wrap::Apart && a.y.from == "paragraph");
                p.anchors = apart;
                anchors.extend::<Vec<Anchor>>(own);
            }
        }
        let (ops, height) = d.stack(&blocks, section.area());
        (ops, height, anchors)
    }

    fn margin_height(&mut self, part: Option<String>) -> f32 {
        let Some(part) = part else { return 0.0 };
        if let Some(h) = self.heights.get(&part) {
            return *h;
        }
        let height = self.margin(&part, "1", 1, &self.section.clone()).1;
        self.heights.insert(part, height);
        height
    }

    fn next_page(&mut self, forced: bool) {
        self.close_page();
        let section = self.section.clone();
        let first = !self.opened;
        let number = match (section.start.filter(|_| first), self.pages.last()) {
            (Some(n), _) => n,
            (None, Some(p)) => p.number.saturating_add(1),
            (None, None) => 1,
        };
        let header = self.part(&section.headers, (first, number), &section).map(str::to_string);
        let footer = self.part(&section.footers, (first, number), &section).map(str::to_string);
        let (above, below) = (self.margin_height(header), self.margin_height(footer));
        let [_, top, _, bottom] = section.margins;
        // A long header moves the text down, unless the margin is a negative number.
        self.top = if top < 0.0 || above == 0.0 { top.abs() } else { top.max(section.header + above) };
        let end = if bottom < 0.0 || below == 0.0 { bottom.abs() } else { bottom.max(section.footer + below) };
        self.bottom = section.height - end;
        if self.bottom < self.top + 36.0 {
            (self.top, self.bottom) = (section.height * 0.1, section.height * 0.9);
        }
        self.pages.push(Sheet {
            section,
            first,
            number,
            behind: Vec::new(),
            text: Vec::new(),
            front: Vec::new(),
            notes: Vec::new(),
            bottom: self.bottom,
        });
        (self.y, self.lowest, self.column, self.opened) = (self.top, self.top, 0, true);
        (self.fresh, self.forced) = (true, forced);
        self.walls.clear();
        self.notes = 0.0;
        self.limit = f32::MAX;
    }

    fn close_page(&mut self) {
        let bottom = self.bottom;
        if let Some(page) = self.pages.last_mut() {
            page.bottom = bottom;
        }
    }

    fn next_column(&mut self, forced: bool) {
        self.lowest = self.lowest.max(self.y);
        if self.column + 1 < self.section.columns.len() {
            self.column += 1;
            (self.y, self.fresh, self.forced) = (self.top, true, forced);
        } else {
            self.next_page(forced);
        }
    }

    /// The left edge and the width of the column.
    fn area(&self) -> (f32, f32) {
        let columns = &self.section.columns;
        let column = self.column.min(columns.len() - 1);
        let x: f32 = columns[..column].iter().map(|c| c.0 + c.1).sum();
        (self.section.margins[0] + x, columns[column].0)
    }

    /// The end of the column, above the notes.
    fn end(&self) -> f32 {
        let end = self.bottom - self.notes;
        // The last column takes everything that is left.
        if self.column + 1 < self.section.columns.len() { end.min(self.limit) } else { end }
    }

    fn sheet(&mut self) -> &mut Sheet {
        self.pages.last_mut().expect("a page was begun")
    }

    fn blocks(&mut self, blocks: &[Block]) -> Result<(), Trouble> {
        // The end of a group of blocks that stay together.
        let mut kept = 0;
        for (i, block) in blocks.iter().enumerate() {
            if (self.stop)() || self.pages.len() > MOST_PAGES {
                return if (self.stop)() { Err(Trouble::Unreadable) } else { Ok(()) };
            }
            if i >= kept && !self.fresh {
                kept = self.keep(blocks, i);
            }
            match block {
                Block::Paragraph(p) => self.paragraph(p),
                Block::Table(t) => self.table(t),
            }
        }
        Ok(())
    }

    /// Headings do not stay alone at the end of a page. Gives the number of the
    /// first block that was not looked at.
    fn keep(&mut self, blocks: &[Block], from: usize) -> usize {
        let width = self.area().1;
        let mut need = 0.0;
        let mut i = from;
        while let Some(Block::Paragraph(p)) = blocks.get(i).filter(|b| matches!(b, Block::Paragraph(p) if p.format.keep_next)) {
            let strips = p.strips(At::default(), width, self.bottom - self.top, &free);
            if strips.iter().any(|s| s.end == End::Page || s.end == End::Column) || i > from && p.format.break_before {
                return i;
            }
            need += content(&strips);
            i += 1;
            if i - from > 40 {
                return i;
            }
        }
        if i == from {
            return from;
        }
        need += match blocks.get(i) {
            Some(Block::Paragraph(p)) if !p.format.break_before => {
                let strips = p.strips(At::default(), width, self.bottom - self.top, &free);
                let count = if strips.len() <= 3 || p.format.keep_lines { strips.len() } else { 2 };
                strips[..count.min(strips.len())].iter().map(|s| s.before + s.height).sum()
            }
            Some(Block::Table(t)) => {
                let laid = self.document.lay_table(t, width);
                laid.rows.first().map_or(0.0, |r| if r.whole { r.height } else { r.height.min(40.0) })
            }
            _ => 0.0,
        };
        if self.y + need > self.end() && need < self.bottom - self.top {
            self.next_column(false);
        }
        i
    }

    /// Where a line of the text may be, see `Slot`.
    fn slot(&self, x: f32, width: f32, y: f32, height: f32) -> (f32, f32, f32) {
        let mut top = y;
        for _ in 0..=self.walls.len() * 2 {
            let (mut from, mut to) = (0.0, width);
            let mut below = f32::MAX;
            for ([l, t, r, b], beside) in &self.walls {
                if *t >= top + height || *b <= top + 0.01 || *r <= x || *l >= x + width {
                    continue;
                }
                below = below.min(*b);
                let (left, right) = (l - x - from, to - (r - x));
                if !beside {
                    (from, to) = (0.0, 0.0);
                } else if left >= right {
                    to = to.min(l - x);
                } else {
                    from = f32::max(from, r - x);
                }
            }
            if below == f32::MAX {
                return (top - y, 0.0, f32::MAX);
            }
            if to - from >= NARROW.min(width) {
                return (top - y, from, if to >= width { f32::MAX } else { to });
            }
            top = below;
        }
        (top - y, 0.0, f32::MAX)
    }

    /// Where something with a place of its own is on the page.
    fn position(&self, a: &Anchor, line: f32) -> (f32, f32) {
        let s = &self.section;
        let [left, _, right, _] = s.margins;
        let (column, width) = self.area();
        let (x0, w) = match a.x.from.as_str() {
            "page" => (0.0, s.width),
            "margin" | "left-margin-area" if a.x.from == "margin" => (left, s.area()),
            "leftMargin" | "insideMargin" | "left-margin-area" => (0.0, left),
            "rightMargin" | "outsideMargin" | "right-margin-area" => (s.width - right, right),
            _ => (column, width),
        };
        let (top, bottom) = (s.margins[1].abs(), s.margins[3].abs());
        let (y0, h) = match a.y.from.as_str() {
            "page" => (0.0, s.height),
            "margin" => (top, s.height - top - bottom),
            "topMargin" | "top-margin-area" => (0.0, top),
            "bottomMargin" | "bottom-margin-area" => (s.height - bottom, bottom),
            _ => (line, a.height),
        };
        let place = |axis: &Axis, from: f32, size: f32, area: f32| from + self.document.along(axis, size, area);
        (place(&a.x, x0, a.width, w), place(&a.y, y0, a.height, h))
    }

    fn paragraph(&mut self, p: &Paragraph) {
        if p.format.break_before && !self.fresh {
            self.next_page(true);
        }
        let mut at = At::default();
        let mut anchored = p.anchors.is_empty();
        loop {
            let start = at == At::default();
            let before = match (start, self.fresh) {
                (true, false) => (p.format.before - p.given).max(0.0),
                (true, true) if self.forced => (p.format.before - p.given).max(0.0),
                _ => 0.0,
            };
            let (x, width) = self.area();
            let first = self.y + before;
            let walls = self.walls.len();
            if !anchored {
                for a in &p.anchors {
                    let (ax, ay) = self.position(a, first);
                    if a.wrap != Wrap::None {
                        let [l, t, r, b] = a.distance;
                        self.walls.push(([ax - l, ay - t, ax + a.width + r, ay + a.height + b], a.wrap == Wrap::Around));
                    }
                }
            }
            let strips = p.strips(at, width, self.bottom - first, &|y, h| self.slot(x, width, first + y, h));
            // How many of the lines find a place here.
            let mut y = first;
            let mut notes = self.notes;
            let mut count = 0;
            for s in &strips {
                let more = self.note_height(&s.marks, width, notes == 0.0);
                if y + s.height > self.end() + self.notes - notes - more + 0.05 {
                    break;
                }
                (y, notes, count) = (y + s.height, notes + more, count + 1);
                if matches!(s.end, End::Page | End::Column) {
                    break;
                }
            }
            let ended = count > 0 && matches!(strips[count - 1].end, End::Page | End::Column);
            if count < strips.len() && !ended {
                if p.format.keep_lines && start && !self.fresh {
                    count = 0;
                }
                if p.format.widows {
                    // No single lines at the end or at the beginning of a page.
                    if strips.len() - count == 1 && count > 0 {
                        count -= 1;
                    }
                    if count == 1 && start && strips.len() > 1 {
                        count = 0;
                    }
                }
                if count == 0 && self.fresh {
                    count = 1;
                }
            }
            if count == 0 && !strips.is_empty() {
                self.walls.truncate(walls);
                self.next_column(false);
                continue;
            }
            if !anchored {
                anchored = true;
                for a in &p.anchors {
                    let (ax, ay) = self.position(a, first);
                    let op = Op::moved(ax, ay, a.ops.clone());
                    let sheet = self.sheet();
                    if a.behind { sheet.behind.push(op) } else { sheet.front.push(op) }
                }
            }
            let total = strips.len();
            let mut y = first;
            let mut end = End::Paragraph;
            for s in strips.into_iter().take(count) {
                self.add_notes(&s.marks, width);
                if !s.ops.is_empty() {
                    self.sheet().text.push(Op::moved(x, y, s.ops));
                }
                y += s.height + s.after;
                (at, end) = (s.next, s.end);
            }
            self.y = y;
            self.fresh = false;
            let done = count == total && p.stays && p.shaped.as_ref().is_none_or(|s| s.ends(at));
            match end {
                // Newer versions leave out the space above the next paragraph.
                End::Page => self.next_page(!self.document.modern),
                End::Column => self.next_column(true),
                _ if count < total => self.next_column(false),
                _ => return,
            }
            if done || self.pages.len() > MOST_PAGES {
                return;
            }
        }
    }

    fn table(&mut self, t: &Table) {
        let (mut x, width) = self.area();
        // A table does not begin beside a picture but below it.
        self.y += self.slot(x, width, self.y, 1.0).0;
        let wide = self.walls.iter().filter(|(w, _)| w[1] < self.y + 10.0 && w[3] > self.y).map(|(w, _)| w[3]).fold(self.y, f32::max);
        let sum: f32 = t.columns.iter().sum();
        if wide > self.y && self.slot(x, width, self.y, 10.0).2 - self.slot(x, width, self.y, 10.0).1 < sum {
            self.y = wide;
        }
        let mut laid = self.document.lay_table(t, width);
        let headers = laid.rows.iter().take_while(|r| r.header).count();
        let head: f32 = laid.rows[..headers].iter().map(|r| r.height).sum();
        let repeated = headers < laid.rows.len() && head < (self.bottom - self.top) / 2.0;
        let mut drawn = Drawn::new();
        let mut n = 0;
        while n < laid.rows.len() && self.pages.len() <= MOST_PAGES {
            // The headers stand above the first row, too.
            let group = if n == 0 && headers > 0 && repeated { laid.group(n).max(laid.group(headers)) } else { laid.group(n) };
            let height: f32 = laid.rows[n..group].iter().map(|r| r.height).sum();
            let page = self.bottom - self.top - if n >= headers && repeated { head } else { 0.0 };
            let room = self.end() - self.y + 0.05;
            let mut broken = false;
            if laid.rows[n].height > room || group > n + 1 && height > room && height <= page {
                let row = &laid.rows[n];
                let breakable = (group == n + 1 || height > page) && (!row.whole || row.height > page) && !row.header;
                if breakable && self.split(&mut laid, n, x, room, &mut drawn) {
                    broken = true;
                } else if !self.fresh {
                    broken = true;
                }
            }
            if broken {
                self.next_column(false);
                x = self.area().0;
                drawn.clear();
                if repeated && n >= headers {
                    for h in 0..headers {
                        let y = self.y;
                        let ops = laid.row(h, headers, y, &mut drawn);
                        self.sheet().text.push(Op::moved(x, y, ops));
                        self.y += laid.rows[h].height;
                    }
                }
                // Even if a row does not fit now, it has to be somewhere.
                self.fresh = true;
                self.go_on(&mut laid, n);
                continue;
            }
            // Joined cells end with the page.
            let mut y = self.y;
            let mut until = n;
            while until < laid.rows.len() && (until == n || y + laid.rows[until].height <= self.end() + 0.05) {
                y += laid.rows[until].height;
                until += 1;
            }
            let y = self.y;
            let ops = laid.row(n, until, y, &mut drawn);
            self.sheet().text.push(Op::moved(x, y, ops));
            let marks: Vec<usize> = laid.rows[n].cells.iter().flat_map(|c| &c.strips).flat_map(|s| s.marks.clone()).collect();
            self.add_notes(&marks, width);
            self.y += laid.rows[n].height;
            self.fresh = false;
            n += 1;
        }
    }

    /// Cells that go over several rows go on on the next page as empty ones.
    fn go_on(&self, laid: &mut LaidTable, row: usize) {
        for up in 0..row {
            for c in 0..laid.rows[up].cells.len() {
                let cell = &laid.rows[up].cells[c];
                if cell.hidden || up + cell.rows <= row {
                    continue;
                }
                let (x, width, rows) = (cell.x, cell.width, up + cell.rows - row);
                let (borders, shade) = (cell.borders.clone(), cell.shade);
                laid.rows[up].cells[c].rows = row - up;
                let below = laid.rows[row].cells.iter_mut().find(|o| o.hidden && (o.x - x).abs() < 0.01 && (o.width - width).abs() < 0.01);
                if let Some(o) = below {
                    (o.hidden, o.rows, o.borders, o.shade) = (false, rows, borders, shade);
                }
            }
        }
    }

    /// Draws the part of a row that finds a place here and leaves the rest.
    fn split(&mut self, laid: &mut LaidTable, n: usize, x: f32, room: f32, drawn: &mut Drawn) -> bool {
        let row = &laid.rows[n];
        let fits = |c: &LaidCell| {
            let mut y = c.margins[1] + c.margins[3];
            let count = c.strips.iter().take_while(|s| {
                y += s.before + s.height + s.after;
                y - s.after <= room
            });
            count.count()
        };
        let counts: Vec<usize> = row.cells.iter().map(fits).collect();
        // Every cell with text has to have some of it on both pages or all of it here.
        let useful = row.cells.iter().zip(&counts).filter(|(c, _)| !c.strips.is_empty());
        if useful.clone().count() == 0 || useful.clone().any(|(_, n)| *n == 0) || useful.clone().all(|(c, n)| *n == c.strips.len()) && room < row.height && row.height <= self.bottom - self.top {
            return false;
        }
        let row = &mut laid.rows[n];
        let mut ops = Vec::new();
        let mut rest = 0f32;
        let mut marks = Vec::new();
        for (cell, count) in row.cells.iter_mut().zip(&counts) {
            if cell.hidden {
                continue;
            }
            let left = cell.strips.split_off(*count);
            marks.extend(cell.strips.iter().flat_map(|s| s.marks.clone()));
            cell.draw(room, self.y, drawn, &mut ops);
            cell.strips = left;
            rest = rest.max(content(&cell.strips) + cell.margins[1] + cell.margins[3]);
        }
        row.height = rest;
        let y = self.y;
        self.sheet().text.push(Op::moved(x, y, ops));
        let width = self.area().1;
        self.add_notes(&marks, width);
        true
    }

    fn note(&self, mark: usize, width: f32) -> (Vec<Op>, f32) {
        let d = self.document;
        let used = d.used.borrow().get(mark).cloned();
        let Some((kind, id)) = used else { return Default::default() };
        let Some(node) = d.notes[kind].get(&id) else { return Default::default() };
        let number = d.used.borrow()[..=mark].iter().filter(|u| u.0 == kind).count();
        let around = Around {
            links: &d.note_links[kind],
            width,
            run: &[],
            paragraph: &[],
            page: None,
            depth: 1,
            note: Some(number),
        };
        let blocks = d.blocks(&mut node.children.iter(), &around);
        d.stack(&blocks, width)
    }

    fn note_height(&self, marks: &[usize], width: f32, first: bool) -> f32 {
        if marks.is_empty() {
            return 0.0;
        }
        let sum: f32 = marks.iter().map(|m| self.note(*m, width).1).sum();
        // A very long note must not push everything away.
        sum.min((self.bottom - self.top) / 2.0) + if first { NOTE_LINE } else { 0.0 }
    }

    fn add_notes(&mut self, marks: &[usize], width: f32) {
        for m in marks {
            let more = self.note_height(&[*m], width, self.notes == 0.0);
            let (ops, height) = self.note(*m, width);
            self.notes += more;
            self.sheet().notes.push((height, ops));
        }
    }

    /// The notes that stand after the text.
    fn end_notes(&mut self) -> Result<(), Trouble> {
        let used = self.document.used.borrow().clone();
        let mut first = true;
        for mark in used.iter().enumerate().filter(|(_, u)| u.0 == 1).map(|(i, _)| i) {
            let (x, width) = self.area();
            let (ops, height) = self.note(mark, width);
            if self.y + height + NOTE_LINE > self.end() && !self.fresh {
                self.next_column(false);
            }
            let y = self.y;
            if first {
                self.sheet().text.push(Op::rect(x, y + NOTE_LINE / 2.0, width.min(144.0), 0.5, crate::draw::BLACK));
                self.y += NOTE_LINE;
                first = false;
            }
            let y = self.y;
            self.sheet().text.push(Op::moved(x, y, ops));
            self.y += height;
            self.fresh = false;
        }
        Ok(())
    }

    /// Puts everything together when the number of the pages is known.
    fn finish(mut self) -> Result<Vec<Page>, Trouble> {
        self.close_page();
        let sheets = std::mem::take(&mut self.pages);
        let count = sheets.len();
        let mut out = Vec::new();
        for sheet in sheets {
            if (self.stop)() {
                return Err(Trouble::Unreadable);
            }
            let section = sheet.section.clone();
            self.section = section.clone();
            self.column = 0;
            let mut ops = Vec::new();
            if let Some(color) = self.document.paper {
                ops.push(Op::rect(0.0, 0.0, section.width, section.height, color));
            }
            ops.extend(sheet.behind);
            let number = numbers::write(sheet.number, &section.numbering);
            let page = (sheet.first, sheet.number);
            for (list, is_header) in [(&section.headers, true), (&section.footers, false)] {
                let Some(part) = self.part(list, page, &section) else { continue };
                let (text, height, anchors) = self.margin(part, &number, count, &section);
                let y = if is_header { section.header } else { section.height - section.footer - height };
                for a in &anchors {
                    let (x, y) = self.position(a, y);
                    ops.push(Op::moved(x, y, a.ops.clone()));
                }
                ops.push(Op::moved(section.margins[0], y, text));
            }
            ops.extend(sheet.text);
            if !sheet.notes.is_empty() {
                let height: f32 = sheet.notes.iter().map(|n| n.0).sum();
                let x = section.margins[0];
                let mut y = sheet.bottom - height;
                ops.push(Op::rect(x, y - NOTE_LINE / 2.0, section.area().min(144.0), 0.5, crate::draw::BLACK));
                for (height, note) in sheet.notes {
                    ops.push(Op::moved(x, y, note));
                    y += height;
                }
            }
            ops.extend(sheet.front);
            if let Some(borders) = &section.borders {
                ops.extend(page_borders(borders, &section));
            }
            out.push(Page { width: section.width, height: section.height, ops });
        }
        // The reader must not take this for the end of the document.
        if out.len() > MOST_PAGES {
            out.truncate(MOST_PAGES);
            let text = if crate::format::is_russian() {
                format!("Показаны только первые {MOST_PAGES} страниц документа")
            } else {
                format!("Only the first {MOST_PAGES} pages of the document are shown")
            };
            let links = Links::new();
            let (text, _) = crate::body::label(&self.document.art(&links), &text, 14.0, true, crate::draw::BLACK);
            let (width, height) = (self.section.width, self.section.height);
            out.push(Page { width, height, ops: vec![Op::moved(36.0, 36.0, text)] });
        }
        Ok(out)
    }
}

fn page_borders(node: &Node, section: &Section) -> Vec<Op> {
    let by_page = node.attr("offsetFrom") == Some("page");
    let line = |name: &str| super::border(node.child(name)).flatten();
    let sides = ["left", "top", "right", "bottom"].map(line);
    let (w, h, m) = (section.width, section.height, section.margins.map(f32::abs));
    let edge = |i: usize| {
        let space = sides[i].as_ref().map_or(0.0, |b| b.space);
        if by_page { space } else { m[i] - space }
    };
    let (l, t, r, b) = (edge(0), edge(1), w - edge(2), h - edge(3));
    let corners = [((l, t), (l, b)), ((l, t), (r, t)), ((r, t), (r, b)), ((l, b), (r, b))];
    sides.iter().zip(corners).filter_map(|(s, (from, to))| Some(draw_border(s.as_ref()?, from, to))).flatten().collect()
}

