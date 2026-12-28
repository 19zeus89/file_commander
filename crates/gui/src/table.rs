//! A sheet of a workbook as a simple table: the letters of the columns stay at
//! the top and the numbers of the rows at the left.

use crate::office::trouble;
use crate::page::{kind, tone, Bar, Content, Face, Fonts, Marks, Pos, Scene};
use commander_core::lines::Lines;
use commander_core::tr;
use commander_office::{letters, Book, Sheet, Shown};
use commander_pdf::Trouble;
use std::path::Path;
use std::sync::Arc;

/// The space between a text and the edge of its cell.
const PAD: f32 = 5.0;
/// Columns are made for letters of this size.
const NATURAL: f32 = 13.0;
/// The letters of the window are wider than those of most books.
const WIDER: f32 = 1.1;

/// One sheet as lines of text with tabs between the cells. Every line has a
/// place for each column.
#[derive(Clone)]
pub struct Rows {
    book: Arc<Book>,
    number: usize,
}

impl Rows {
    fn sheet(&self) -> Option<&Sheet> {
        self.book.sheet(self.number)?.ok()
    }
}

fn join(cells: &[Shown], columns: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    for c in cells.iter().filter(|c| c.column < columns) {
        out.extend(std::iter::repeat_n('\t', c.column.saturating_sub(at)));
        at = at.max(c.column);
        out += &c.text;
    }
    out.extend(std::iter::repeat_n('\t', (columns - 1).saturating_sub(at)));
    out
}

/// The cell a place in a line belongs to.
fn column(line: &str, at: usize) -> usize {
    line.as_bytes()[..at.min(line.len())].iter().filter(|b| **b == b'\t').count()
}

/// Where the text of a cell stands in its line.
fn part(line: &str, column: usize) -> (usize, usize) {
    let from = match column.checked_sub(1) {
        None => 0,
        Some(n) => line.match_indices('\t').nth(n).map_or(line.len(), |(i, _)| i + 1),
    };
    (from, line[from..].find('\t').map_or(line.len(), |i| from + i))
}

impl Lines for Rows {
    fn count(&self) -> usize {
        self.sheet().map_or(0, Sheet::rows)
    }

    fn line(&self, n: usize) -> String {
        self.sheet().map_or_else(String::new, |s| join(&s.row(n), s.widths.len()))
    }
}

pub struct Table {
    rows: Rows,
    names: Vec<String>,
    trouble: Option<Trouble>,
    ready: bool,
    view: (f32, f32),
    face: Face,
    line: f32,
    gutter: f32,
    /// The left edges of the columns, one more than there are.
    lefts: Vec<f64>,
    /// The first visible row; a part of it is only remembered.
    top: f64,
    side: f64,
}

impl Table {
    pub fn open(path: &Path) -> Table {
        Self::new(Book::open(path))
    }

    /// A table that is a text in this encoding.
    pub fn text(path: &Path, encoding: &str, tabs: bool) -> Table {
        Self::new(Book::text(path, encoding, tabs))
    }

    fn new(book: Book) -> Table {
        Table {
            rows: Rows { book: Arc::new(book), number: 0 },
            names: Vec::new(),
            trouble: None,
            ready: false,
            view: (0.0, 0.0),
            face: Face { size: NATURAL, bold: false, italic: false, mono: false },
            line: 20.0,
            gutter: 0.0,
            lefts: vec![0.0],
            top: 0.0,
            side: 0.0,
        }
    }

    pub fn rows(&self) -> &Rows {
        &self.rows
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn current(&self) -> usize {
        self.rows.number
    }

    pub fn trouble(&self) -> Option<Trouble> {
        self.trouble
    }

    pub fn is_busy(&self) -> bool {
        self.rows.book.is_busy()
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn columns(&self) -> usize {
        self.lefts.len() - 1
    }

    /// Takes what has been read; tells whether there is anything new.
    pub fn refresh(&mut self, fonts: &dyn Fonts) -> bool {
        let mut new = false;
        if self.names.is_empty() && self.trouble.is_none() {
            match self.rows.book.names() {
                None => return false,
                Some(Err(t)) => self.trouble = Some(trouble(t)),
                Some(Ok((names, active))) => (self.names, self.rows.number) = (names.to_vec(), active),
            }
            new = true;
        }
        if !self.ready && self.trouble.is_none() {
            match self.rows.book.sheet(self.rows.number) {
                None => {}
                // The other sheets may be better.
                Some(result) => {
                    (self.ready, new) = (true, true);
                    if let (Err(t), 1) = (result, self.names.len()) {
                        self.trouble = Some(trouble(t));
                    }
                    self.arrange(fonts);
                }
            }
        }
        new
    }

    pub fn choose(&mut self, number: usize, fonts: &dyn Fonts) {
        if number < self.names.len() && number != self.rows.number {
            self.rows.number = number;
            (self.ready, self.lefts, self.top, self.side) = (false, vec![0.0], 0.0, 0.0);
            self.refresh(fonts);
        }
    }

    fn arrange(&mut self, fonts: &dyn Fonts) {
        self.line = (fonts.height(self.face).0 + 5.0).round();
        let count = self.rows.count();
        self.gutter = (fonts.width(self.face, &"0".repeat(count.max(100).to_string().len())) + 14.0).round();
        let scale = self.face.size / NATURAL * WIDER;
        let mut at = 0.0;
        self.lefts = vec![0.0];
        for w in self.rows.sheet().map_or(&[][..], |s| &s.widths) {
            at += (w * scale).round() as f64;
            self.lefts.push(at);
        }
        self.clamp();
    }

    /// How many rows are seen as a whole.
    fn page(&self) -> f64 {
        ((self.view.1 / self.line).floor() - 1.0).max(1.0) as f64
    }

    fn wide(&self) -> f64 {
        self.lefts.last().copied().unwrap_or(0.0)
    }

    fn room(&self) -> f64 {
        (self.view.0 - self.gutter).max(20.0) as f64
    }

    fn clamp(&mut self) {
        self.top = self.top.clamp(0.0, (self.rows.count() as f64 - self.page()).max(0.0));
        self.side = self.side.clamp(0.0, (self.wide() - self.room()).max(0.0));
    }

    /// The corners of the selection as rows and columns, both ends included.
    fn corners(&self, (a, b): (Pos, Pos)) -> Option<[usize; 4]> {
        if a == b {
            return None;
        }
        let (x, y) = (column(&self.rows.line(a.line), a.at), column(&self.rows.line(b.line), b.at));
        Some([a.line, x.min(y), b.line, x.max(y)])
    }

    /// The name of the selected part, as `B2:C10`.
    pub fn address(&self, selection: (Pos, Pos)) -> String {
        let Some([row, column, last, end]) = self.corners(selection) else { return String::new() };
        let name = |row: usize, column: usize| format!("{}{}", letters(column), row + 1);
        match (row, column) == (last, end) {
            true => name(row, column),
            false => format!("{}:{}", name(row, column), name(last, end)),
        }
    }

    /// Where a column begins in the window.
    fn x(&self, column: usize) -> f32 {
        (self.lefts[column.min(self.columns())] - self.side) as f32 + self.gutter
    }

    fn visible(&self) -> std::ops::Range<usize> {
        let from = self.lefts.partition_point(|l| *l <= self.side).saturating_sub(1);
        let to = self.lefts.partition_point(|l| *l < self.side + self.room());
        from..to.min(self.columns())
    }

    /// As much of a text as there is space for.
    fn fit<'a>(&self, text: &'a str, face: Face, width: f32, fonts: &dyn Fonts) -> &'a str {
        // Such letters are never wider than they are high.
        let mut to = text.char_indices().nth((width / face.size * 5.0).max(0.0) as usize).map_or(text.len(), |c| c.0);
        while to > 0 {
            let wide = fonts.width(face, &text[..to]);
            if wide <= width {
                break;
            }
            let guess = (to as f32 * width.max(0.0) / wide) as usize;
            let before = text[..to].char_indices().next_back().map_or(0, |c| c.0);
            to = text.floor_char_boundary(guess.min(before));
        }
        &text[..to]
    }

    fn message(&self, text: &str, fonts: &dyn Fonts, scene: &mut Scene) {
        let x = (self.view.0 - fonts.width(self.face, text)) / 2.0;
        scene.text(text, x.max(8.0).round(), (self.view.1 / 2.0 - 10.0).round(), self.face, tone::SECONDARY);
    }

    fn row(&self, sheet: &Sheet, n: usize, y: f32, marks: Marks, fonts: &dyn Fonts, scene: &mut Scene) {
        let cells: Vec<Shown> = sheet.row(n).into_iter().filter(|c| !c.text.trim().is_empty()).collect();
        let seen = self.visible();
        for (i, cell) in cells.iter().enumerate() {
            if cell.column >= seen.end || self.lefts[cell.column + 1] <= self.lefts[cell.column] {
                continue;
            }
            let face = Face { bold: cell.bold, ..self.face };
            let left = self.x(cell.column);
            // A long text goes on over empty cells.
            let end = match cell.is_number {
                true => cell.column + 1,
                false => cells.get(i + 1).map_or(self.columns(), |c| c.column),
            };
            let room = self.x(end) - left - 2.0 * PAD;
            if left + PAD + room < self.gutter {
                continue;
            }
            let mut text = self.fit(&cell.text, face, room.min(self.view.0 * 2.0), fonts);
            if cell.is_number && text.len() < cell.text.len() {
                text = self.fit("##########", face, room, fonts);
            }
            let x = match cell.is_number {
                true => left + PAD + (room - fonts.width(face, text)).max(0.0),
                false => left + PAD,
            };
            if let Some(needle) = marks.needle {
                for place in needle.all(&cell.text) {
                    let (from, to) = (place.start.min(text.len()), place.end.min(text.len()));
                    let at = |n: usize| text.get(..n).map_or(0.0, |t| fonts.width(face, t));
                    // Something behind the visible part is found, too.
                    let width = if from < to { at(to) - at(from) } else { 4.0 };
                    scene.rect(x + at(from), y + 2.0, width, self.line - 4.0, kind::FOUND);
                }
            }
            scene.text(text, x, y + 2.0, face, tone::NORMAL);
        }
    }

    /// Pictures and charts are only marked.
    fn object(&self, object: &[usize; 4], first: usize, fonts: &dyn Fonts, scene: &mut Scene) {
        let [row, column, last, end] = *object;
        let y = |row: usize| (row as f32 - first as f32 + 1.0) * self.line;
        let (top, bottom) = (y(row).max(self.line), y(last + 1).min(self.view.1));
        let (left, right) = (self.x(column), self.x(end + 1));
        if bottom <= top || right <= self.gutter || left >= self.view.0 {
            return;
        }
        scene.rect(left, top, right - left, bottom - top, kind::CODE);
        let name = tr("Unrecognized object");
        let text = self.fit(&name, self.face, right - left - 2.0 * PAD, fonts);
        let x = (left + right - fonts.width(self.face, text)) / 2.0;
        scene.text(text, x, (top + bottom - self.line) / 2.0 + 2.0, self.face, tone::SECONDARY);
    }
}

impl Content for Table {
    fn resize(&mut self, width: f32, height: f32, size: f32, fonts: &dyn Fonts) {
        (self.view, self.face.size) = ((width, height), size);
        self.arrange(fonts);
    }

    fn paint(&self, marks: Marks, fonts: &dyn Fonts, scene: &mut Scene) {
        if let Some(t) = self.trouble {
            return self.message(&crate::pages::describe(t), fonts, scene);
        }
        let Some(sheet) = self.rows.sheet().filter(|_| self.ready) else {
            if self.ready {
                self.message(&crate::pages::describe(Trouble::Damaged), fonts, scene);
            }
            return;
        };
        scene.gutter = self.gutter;
        let first = self.top.floor() as usize;
        let last = (first + (self.view.1 / self.line).ceil() as usize).min(self.rows.count());
        let (seen, high) = (self.visible(), (last - first + 1) as f32 * self.line);
        let right = self.x(seen.end).min(self.view.0);
        scene.rect(self.gutter, 0.0, right - self.gutter, self.line, kind::HEADER);
        if let Some([a, from, b, to]) = self.corners(marks.selection) {
            let (a, b) = (a.max(first), (b + 1).min(last));
            if a < b {
                let y = (a - first + 1) as f32 * self.line;
                scene.rect(self.x(from), y, self.x(to + 1) - self.x(from), (b - a) as f32 * self.line, kind::SELECTION);
            }
        }
        for c in seen.clone() {
            let (left, right) = (self.x(c), self.x(c + 1));
            if right <= left {
                continue;
            }
            scene.rect(right - 1.0, 0.0, 1.0, high, kind::LINE);
            let name = letters(c);
            let x = (left + right - fonts.width(self.face, &name)) / 2.0;
            scene.text(&name, x, 2.0, self.face, tone::SECONDARY);
        }
        for n in first..last {
            let y = (n - first + 1) as f32 * self.line;
            scene.rect(self.gutter, y + self.line - 1.0, right - self.gutter, 1.0, kind::LINE);
            let x = self.gutter - 8.0 - fonts.width(self.face, &(n + 1).to_string());
            scene.number(n + 1, x, y + 2.0, self.face, tone::FAINT);
            self.row(sheet, n, y, marks, fonts, scene);
        }
        sheet.objects.iter().for_each(|o| self.object(o, first, fonts, scene));
    }

    fn hit(&self, x: f32, y: f32, _: &dyn Fonts) -> Pos {
        let count = self.rows.count();
        if count == 0 {
            return Pos::default();
        }
        let below = (y / self.line).floor() as f64 - 1.0;
        let row = ((self.top.floor() + below).max(0.0) as usize).min(count - 1);
        let line = self.rows.line(row);
        let at = (x - self.gutter).max(0.0) as f64 + self.side;
        let column = self.lefts.partition_point(|l| *l <= at).saturating_sub(1).min(self.columns().saturating_sub(1));
        let (from, to) = part(&line, column);
        let middle = (self.x(column) + self.x(column + 1)) / 2.0;
        Pos::new(row, if x < middle { from } else { to })
    }

    fn word(&self, line: &str, at: usize) -> (usize, usize) {
        part(line, column(line, at))
    }

    fn copied(&self, selection: (Pos, Pos), limit: usize) -> Option<String> {
        let mut out = String::new();
        let Some([row, from, last, to]) = self.corners(selection) else { return Some(out) };
        for n in row..=last.min(self.rows.count().saturating_sub(1)) {
            let line = self.rows.line(n);
            out += &line[part(&line, from).0..part(&line, to).1];
            if n < last {
                out += "\n";
            }
            if out.len() > limit {
                break;
            }
        }
        Some(out)
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        self.side += dx as f64;
        self.top += (dy / self.line) as f64;
        self.clamp();
    }

    fn bars(&self) -> (Bar, Bar) {
        let bar = |at: f64, view: f64, total: f64| match total > view + 0.5 {
            true => Bar { at: (at / (total - view)) as f32, size: (view / total) as f32 },
            false => Bar::WHOLE,
        };
        (bar(self.top, self.page(), self.rows.count() as f64), bar(self.side, self.room(), self.wide()))
    }

    fn scroll_to(&mut self, vertical: bool, at: f32) {
        let share = at.clamp(0.0, 1.0) as f64;
        match vertical {
            true => self.top = share * (self.rows.count() as f64 - self.page()),
            false => self.side = share * (self.wide() - self.room()),
        }
        self.clamp();
    }

    fn show(&mut self, place: Pos, _: &dyn Fonts) {
        let row = place.line as f64;
        if row < self.top.floor() || row >= self.top.floor() + self.page() {
            self.top = row - (self.page() / 3.0).floor();
        }
        let column = column(&self.rows.line(place.line), place.at).min(self.columns().saturating_sub(1));
        let (left, right) = (self.lefts[column], self.lefts.get(column + 1).copied().unwrap_or(0.0));
        if left < self.side || right > self.side + self.room() {
            self.side = left - self.room() / 3.0;
        }
        self.clamp();
    }

    fn top(&self) -> Pos {
        Pos::new(self.top.floor() as usize, 0)
    }
}

impl Lines for Table {
    fn count(&self) -> usize {
        self.rows.count()
    }

    fn line(&self, n: usize) -> String {
        self.rows.line(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::tests::Fake;
    use commander_core::lines::Needle;
    use std::io::Write;
    use std::time::{Duration, Instant};

    /// A book with two sheets.
    fn book() -> (tempfile::TempDir, Table) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.xlsx");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let long = "a long text that goes on over the empty cells";
        let parts = [
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="One" id="1" r:id="a"/><sheet name="Gone" id="3" state="hidden" r:id="b"/><sheet name="Two" id="2" r:id="b"/></sheets></workbook>"#.to_string(),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="a" Type="x/worksheet" Target="s1.xml"/><Relationship Id="b" Type="x/worksheet" Target="s2.xml"/><Relationship Id="c" Type="x/styles" Target="styles.xml"/></Relationships>"#.to_string(),
            ),
            ("xl/styles.xml", r#"<styleSheet><cellXfs><xf numFmtId="0"/><xf numFmtId="10"/></cellXfs></styleSheet>"#.to_string()),
            (
                "xl/s1.xml",
                format!(
                    r#"<worksheet><cols><col min="1" max="1" width="10"/></cols><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>{long}</t></is></c></row><row r="3"><c r="B3" s="1"><v>0.5</v></c><c r="C3"><v>123456789012</v></c></row></sheetData></worksheet>"#
                ),
            ),
            ("xl/s2.xml", r#"<worksheet><sheetData><row r="100"><c r="A100"><v>7</v></c></row></sheetData></worksheet>"#.to_string()),
        ];
        for (name, text) in parts {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let mut table = Table::open(&path);
        table.resize(400.0, 200.0, 13.0, &Fake);
        await_sheet(&mut table);
        (dir, table)
    }

    fn await_sheet(table: &mut Table) {
        let start = Instant::now();
        while !table.is_ready() && table.trouble().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20));
            table.refresh(&Fake);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn painted(table: &Table, selection: (Pos, Pos), needle: Option<&Needle>) -> Scene {
        let mut scene = Scene::default();
        table.paint(Marks { selection, needle }, &Fake, &mut scene);
        scene
    }

    #[test]
    fn sheets_are_tables() {
        let (_dir, mut table) = book();
        assert_eq!((table.names(), table.trouble()), (&["One".to_string(), "Two".to_string()][..], None));
        assert_eq!((table.count(), table.line(0).matches('\t').count(), table.line(1)), (3, 2, "\t\t".to_string()));
        assert_eq!(table.line(2), "\t50.00%\t1.23457E+11");
        let scene = painted(&table, Default::default(), None);
        let texts: Vec<_> = scene.runs.iter().map(|r| r.text.to_string()).collect();
        assert_eq!(texts[..3], ["A", "B", "C"]);
        assert!(texts[3].starts_with("a long text that goes") && texts[4] == "50.00%", "{texts:?}");
        assert_eq!(scene.numbers.len(), 3);
        table.choose(1, &Fake);
        await_sheet(&mut table);
        table.scroll_to(true, 1.0);
        assert_eq!((table.count(), table.bars().0.at), (100, 1.0));
        let scene = painted(&table, Default::default(), None);
        assert_eq!(scene.numbers.last().unwrap().text, "100");
    }

    #[test]
    fn a_rectangle_is_selected() {
        let (_dir, table) = book();
        let at = |column: usize, row: usize| table.hit(table.x(column) + 2.0, (row + 1) as f32 * table.line + 3.0, &Fake);
        let selection = (at(1, 0), at(2, 2));
        assert_eq!(table.address(selection), "B1:C3");
        assert_eq!(table.copied(selection, 1000).unwrap(), "\t\n\t\n50.00%\t1.23457E+11");
        // From the lower left corner to the upper right one.
        let selection = (at(2, 1), at(1, 2));
        assert_eq!(table.address(selection), "B2:C3");
        let line = table.line(2);
        assert_eq!(table.word(&line, at(1, 2).at), (1, 7));
        assert!(painted(&table, selection, None).boxes.iter().any(|b| b.kind == kind::SELECTION));
        assert_eq!(table.address((at(1, 1), at(1, 1))), "");
    }

    #[test]
    fn found_places_are_shown() {
        let (_dir, mut table) = book();
        let needle = Needle::new("0.00").unwrap();
        let scene = painted(&table, Default::default(), Some(&needle));
        assert_eq!(scene.boxes.iter().filter(|b| b.kind == kind::FOUND).count(), 1);
        table.view.0 = 60.0;
        table.show(Pos::new(2, 9), &Fake);
        assert!(table.side > 0.0);
    }

    #[test]
    fn a_text_is_a_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.csv");
        std::fs::write(&path, b"\xe8\xec\xff;size\n\"a;b\";12\n").unwrap();
        let mut table = Table::text(&path, "windows-1251", false);
        table.resize(400.0, 200.0, 13.0, &Fake);
        await_sheet(&mut table);
        assert_eq!((table.count(), table.columns(), table.trouble()), (2, 2, None));
        assert_eq!((table.line(0), table.line(1)), ("имя\tsize".into(), "a;b\t12".into()));
        assert!(!painted(&table, Default::default(), None).runs.is_empty());
        // Even an empty file is a table.
        std::fs::write(&path, "").unwrap();
        let mut table = Table::text(&path, "UTF-8", true);
        table.resize(400.0, 200.0, 13.0, &Fake);
        await_sheet(&mut table);
        assert_eq!((table.count(), table.trouble()), (0, None));
        painted(&table, Default::default(), None);
    }

    #[test]
    fn broken_books() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("no.xlsx");
        std::fs::write(&path, "no book").unwrap();
        let mut table = Table::open(&path);
        table.resize(400.0, 200.0, 13.0, &Fake);
        await_sheet(&mut table);
        assert_eq!(table.trouble(), Some(Trouble::Damaged));
        assert_eq!(painted(&table, Default::default(), None).runs.len(), 1);
    }
}
