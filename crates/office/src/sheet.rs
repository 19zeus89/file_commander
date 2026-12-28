//! Workbooks as plain tables: values with their formats and the widths of the
//! columns. The sheets are read in the background one after another.

use crate::csv::Csv;
use crate::format;
use crate::package::{of_kind, Package};
use crate::xml::{reference, Node};
use crate::{Trouble, OLE};
use calamine::Data;
use quick_xml::events::{BytesStart, Event};
use std::io::{BufRead, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// The largest sheet there may be.
const ROWS: usize = 1 << 20;
const COLUMNS: usize = 1 << 14;
/// Pixels, if a file does not tell how wide its columns are.
const WIDTH: f32 = 64.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    Number(f64),
    /// The number of a text: first come those of the book, then of the sheet.
    Text(u32),
    /// The same for `#N/A` and the like.
    Error(u32),
    Flag(bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cell {
    column: u16,
    style: u16,
    value: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    format: Box<str>,
    bold: bool,
}

/// Many short texts one after another.
#[derive(Debug, Default)]
struct Texts {
    text: String,
    ends: Vec<u32>,
}

impl Texts {
    /// Returns the number of the text.
    fn push(&mut self, text: &str) -> u32 {
        if self.text.len() + text.len() <= u32::MAX as usize {
            self.text += text;
        }
        self.ends.push(self.text.len() as u32);
        self.ends.len() as u32 - 1
    }

    fn get(&self, n: usize) -> &str {
        let from = if n == 0 { 0 } else { self.ends.get(n - 1).copied().unwrap_or(0) };
        self.ends.get(n).map_or("", |to| &self.text[from as usize..*to as usize])
    }
}

/// What is the same for all the sheets.
#[derive(Default)]
struct Info {
    names: Vec<String>,
    /// The sheet that was open the last time.
    active: usize,
    styles: Vec<Style>,
    texts: Texts,
    from_1904: bool,
}

/// What a cell shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub column: usize,
    pub text: String,
    pub bold: bool,
    /// Numbers stand at the right.
    pub is_number: bool,
}

#[derive(Default)]
pub struct Sheet {
    info: Arc<Info>,
    /// The number of a row and its first cell.
    rows: Vec<(u32, u32)>,
    cells: Vec<Cell>,
    texts: Texts,
    count: usize,
    /// In pixels.
    pub widths: Vec<f32>,
    /// Pictures, charts and the like: the upper row, the left column, the lower
    /// row and the right column.
    pub objects: Vec<[usize; 4]>,
    /// The whole table if it is a text.
    csv: Option<Csv>,
}

impl Sheet {
    /// How many rows there are down to the last one with a value.
    pub fn rows(&self) -> usize {
        self.count
    }

    fn add(&mut self, row: u32, cell: Cell) {
        if self.rows.last().is_none_or(|r| r.0 < row) {
            self.rows.push((row, self.cells.len() as u32));
        }
        self.cells.push(cell);
    }

    /// Counts the rows and the columns.
    fn finish(&mut self, widths: &[(usize, usize, f32)], usual: f32) {
        let objects = self.objects.iter().map(|o| (o[2] + 1, o[3] + 1));
        let (rows, columns) = objects.fold((1, 1), |a, b| (a.0.max(b.0), a.1.max(b.1)));
        self.count = self.rows.last().map_or(0, |r| r.0 as usize + 1).max(rows).min(ROWS);
        let columns = self.cells.iter().map(|c| c.column as usize + 1).max().unwrap_or(0).max(columns);
        self.widths = vec![usual; columns.min(COLUMNS)];
        for (from, to, width) in widths {
            let to = (to + 1).min(self.widths.len());
            self.widths.get_mut(*from..to).into_iter().flatten().for_each(|w| *w = *width);
        }
    }

    /// The cells of a row from the left to the right.
    pub fn row(&self, number: usize) -> Vec<Shown> {
        if let Some(csv) = &self.csv {
            return csv.row(number);
        }
        let Ok(i) = self.rows.binary_search_by_key(&(number as u32), |r| r.0) else { return Vec::new() };
        let to = self.rows.get(i + 1).map_or(self.cells.len(), |r| r.1 as usize);
        self.cells[self.rows[i].1 as usize..to].iter().map(|c| self.show(c)).collect()
    }

    fn show(&self, cell: &Cell) -> Shown {
        let text = |n: u32| match (n as usize).checked_sub(self.info.texts.ends.len()) {
            Some(own) => self.texts.get(own),
            None => self.info.texts.get(n as usize),
        };
        let style = self.info.styles.get(cell.style as usize);
        let format = style.map_or("General", |s| &s.format);
        let words = if format::is_russian() { ["ЛОЖЬ", "ИСТИНА"] } else { ["FALSE", "TRUE"] };
        let shown = match cell.value {
            Value::Number(v) => format::number(v, format, self.info.from_1904).0,
            Value::Text(n) => format::text(text(n), format),
            Value::Error(n) => text(n).to_string(),
            Value::Flag(v) => words[v as usize].to_string(),
        };
        // Every row has one line.
        let text = shown.replace(['\n', '\t'], " ").replace('\r', "");
        Shown { column: cell.column as usize, text, bold: style.is_some_and(|s| s.bold), is_number: matches!(cell.value, Value::Number(_)) }
    }
}

type Sheets = Vec<OnceLock<Result<Sheet, Trouble>>>;

#[derive(Default)]
struct Shared {
    opened: OnceLock<Result<(Arc<Info>, Sheets), Trouble>>,
    /// The sheet that is needed first.
    wanted: AtomicUsize,
    done: AtomicBool,
    stop: AtomicBool,
}

/// A workbook that is read in the background.
pub struct Book(Arc<Shared>);

impl Drop for Book {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

impl Book {
    pub fn open(path: &Path) -> Book {
        Self::start(path, None)
    }

    /// A table that is a text in this encoding; `tabs` if they are between the columns.
    pub fn text(path: &Path, encoding: &str, tabs: bool) -> Book {
        let encoding = encoding_rs::Encoding::for_label(encoding.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        Self::start(path, Some((encoding, tabs)))
    }

    fn start(path: &Path, text: Option<(&'static encoding_rs::Encoding, bool)>) -> Book {
        let shared = Arc::new(Shared::default());
        let (own, path) = (shared.clone(), path.to_path_buf());
        std::thread::spawn(move || {
            match text {
                Some((encoding, tabs)) => own.read_text(&path, encoding, tabs),
                None => own.read(&path),
            }
            own.done.store(true, Ordering::Release);
        });
        Book(shared)
    }

    /// The names of the sheets and the one that was open the last time; nothing
    /// as long as the file is being opened.
    pub fn names(&self) -> Option<Result<(&[String], usize), Trouble>> {
        self.0.opened.get().map(|o| o.as_ref().map(|o| (&o.0.names[..], o.0.active)).map_err(|t| *t))
    }

    /// Nothing as long as the sheet is being read.
    pub fn sheet(&self, n: usize) -> Option<Result<&Sheet, Trouble>> {
        self.0.wanted.store(n, Ordering::Relaxed);
        let (_, sheets) = self.0.opened.get()?.as_ref().ok()?;
        Some(sheets.get(n)?.get()?.as_ref().map_err(|t| *t))
    }

    pub fn is_busy(&self) -> bool {
        !self.0.done.load(Ordering::Acquire)
    }
}

/// The ways to read a sheet.
enum Source {
    Xlsx(Package, Vec<String>),
    Other(Box<dyn FnMut(&str) -> Option<calamine::Range<Data>>>),
}

impl Shared {
    fn read_text(&self, path: &Path, encoding: &'static encoding_rs::Encoding, tabs: bool) {
        let info = Info { names: vec![String::new()], ..Default::default() };
        let Ok(data) = std::fs::read(path) else {
            let _ = self.opened.set(Err(Trouble::Unreadable));
            return;
        };
        let text = match encoding.decode(&data).0 {
            std::borrow::Cow::Owned(text) => text,
            std::borrow::Cow::Borrowed(text) => text.to_string(),
        };
        drop(data);
        let table = Csv::new(text, tabs, &|| self.stop.load(Ordering::Relaxed)).map(|csv| Sheet {
            count: csv.rows(),
            widths: csv.widths(),
            csv: Some(csv),
            ..Default::default()
        });
        let _ = self.opened.set(Ok((Arc::new(info), vec![OnceLock::from(table.ok_or(Trouble::Unsupported))])));
    }

    fn read(&self, path: &Path) {
        let (info, mut source) = match open(path) {
            Ok((info, source)) => (Arc::new(info), source),
            Err(t) => {
                let _ = self.opened.set(Err(t));
                return;
            }
        };
        self.wanted.store(info.active, Ordering::Relaxed);
        let sheets: Sheets = info.names.iter().map(|_| OnceLock::new()).collect();
        let _ = self.opened.set(Ok((info.clone(), sheets)));
        let Some(Ok((_, sheets))) = self.opened.get() else { return };
        let stop = || self.stop.load(Ordering::Relaxed);
        while !stop() {
            let free = |n: &usize| sheets.get(*n).is_some_and(|s| s.get().is_none());
            let next = Some(self.wanted.load(Ordering::Relaxed)).filter(free).or_else(|| (0..sheets.len()).find(free));
            let Some(n) = next else { return };
            let sheet = match &mut source {
                Source::Xlsx(package, parts) => read_sheet(package, &parts[n], &info, &stop),
                Source::Other(range) => range(&info.names[n]).map(|r| copy(&r, &info)).ok_or(Trouble::Damaged),
            };
            let _ = sheets[n].set(sheet);
        }
    }
}

/// Reads what is said about the whole book.
fn open(path: &Path) -> Result<(Info, Source), Trouble> {
    let mut head = [0; 8];
    let mut file = std::fs::File::open(path).map_err(|_| Trouble::Unreadable)?;
    let _ = file.read(&mut head);
    if head == OLE {
        let book = calamine::open_workbook::<calamine::Xls<_>, _>(path).map_err(|e| match e {
            calamine::XlsError::Password => Trouble::Password,
            // A new file with a password is hidden in one of the old kind.
            _ if calamine::open_workbook::<calamine::Xlsx<_>, _>(path).is_err_and(|e| matches!(e, calamine::XlsxError::Password)) => Trouble::Password,
            _ => Trouble::Damaged,
        })?;
        return Ok(other(book));
    }
    let package = Package::open(path)?;
    if package.has("xl/workbook.bin") {
        return Ok(other(calamine::open_workbook::<calamine::Xlsb<_>, _>(path).map_err(|_| Trouble::Damaged)?));
    }
    if package.has("content.xml") {
        return Ok(other(calamine::open_workbook::<calamine::Ods<_>, _>(path).map_err(|_| Trouble::Damaged)?));
    }
    let main = package.main().unwrap_or("xl/workbook.xml".into());
    let book = package.xml(&main).ok_or(Trouble::Damaged)?;
    let links = package.links(&main);
    let mut info = Info::default();
    let mut parts = Vec::new();
    let active = book.at(&["bookViews", "workbookView"]).and_then(|v| v.number("activeTab")).unwrap_or(0.0) as usize;
    for (i, sheet) in book.child("sheets").into_iter().flat_map(|s| s.all("sheet")).enumerate() {
        let part = sheet.link("id").and_then(|id| links.get(id));
        let (Some(part), None | Some("visible")) = (part, sheet.attr("state")) else { continue };
        if i <= active {
            info.active = parts.len();
        }
        parts.push(part.target.clone());
        info.names.push(sheet.attr("name").unwrap_or("").to_string());
    }
    if parts.is_empty() {
        return Err(Trouble::Damaged);
    }
    info.from_1904 = book.child("workbookPr").and_then(|p| p.attr("date1904")).is_some_and(|v| v == "1" || v == "true");
    if let Some(styles) = of_kind(&links, "styles").and_then(|p| package.xml(p)) {
        info.styles = read_styles(&styles);
    }
    if let Some(name) = of_kind(&links, "sharedStrings") {
        package.stream(name, &mut |data| read_texts(data, &mut info.texts));
    }
    Ok((info, Source::Xlsx(package, parts)))
}

fn other<R: std::io::Read + std::io::Seek + 'static, B: calamine::Reader<R> + 'static>(mut book: B) -> (Info, Source) {
    let formats = if format::is_russian() { ["dd.mm.yyyy", "dd.mm.yyyy h:mm", "h:mm:ss"] } else { ["m/d/yyyy", "m/d/yyyy h:mm", "h:mm:ss"] };
    let formats = ["General"].into_iter().chain(formats).chain(["[h]:mm:ss"]);
    let visible = |s: &&calamine::Sheet| s.visible == calamine::SheetVisible::Visible;
    let info = Info {
        names: book.sheets_metadata().iter().filter(visible).map(|s| s.name.clone()).collect(),
        styles: formats.map(|f| Style { format: f.into(), bold: false }).collect(),
        ..Default::default()
    };
    (info, Source::Other(Box::new(move |name| book.worksheet_range(name).ok())))
}

/// A sheet of the other formats. Their columns are as wide as their texts.
fn copy(range: &calamine::Range<Data>, info: &Arc<Info>) -> Sheet {
    let mut sheet = Sheet { info: info.clone(), ..Default::default() };
    let (top, left) = range.start().unwrap_or((0, 0));
    for (r, row) in range.rows().enumerate() {
        for (c, data) in row.iter().enumerate() {
            let mut style = 0;
            let value = match data {
                Data::Empty => continue,
                Data::Int(v) => Value::Number(*v as f64),
                Data::Float(v) => Value::Number(*v),
                Data::Bool(v) => Value::Flag(*v),
                Data::Error(e) => Value::Error(sheet.texts.push(&e.to_string())),
                Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => Value::Text(sheet.texts.push(s)),
                Data::DateTime(d) => {
                    let v = d.as_f64();
                    style = match () {
                        _ if d.is_duration() => 4,
                        _ if v.fract() == 0.0 => 1,
                        _ if v < 1.0 => 3,
                        _ => 2,
                    };
                    Value::Number(v)
                }
            };
            let column = left as usize + c;
            if column < COLUMNS {
                sheet.add(top + r as u32, Cell { column: column as u16, style, value });
            }
        }
    }
    sheet.finish(&[], WIDTH);
    // The first rows are enough to tell how wide the columns have to be.
    let mut widest = vec![0; sheet.widths.len()];
    for shown in (0..sheet.count.min(500)).flat_map(|n| sheet.row(n)) {
        widest[shown.column] = widest[shown.column].max(shown.text.chars().count());
    }
    let wide = |n: usize| (n as f32 * 7.0 + 12.0).clamp(WIDTH, 420.0);
    sheet.widths.iter_mut().zip(widest).for_each(|(w, n)| *w = wide(n));
    sheet
}

fn read_styles(root: &Node) -> Vec<Style> {
    let list = |name: &str| root.child(name).map_or(&[][..], |n| &n.children);
    let own = |id: u32| {
        let node = list("numFmts").iter().find(|n| n.number("numFmtId") == Some(id as f32))?;
        node.attr("formatCode").map(str::to_string)
    };
    let bold: Vec<bool> = list("fonts").iter().map(|f| f.flag("b") == Some(true)).collect();
    let style = |xf: &Node| {
        let number = |name| xf.number(name).unwrap_or(0.0) as u32;
        let id = number("numFmtId");
        let format = own(id).unwrap_or_else(|| format::built_in(id).to_string());
        Style { format: format.into(), bold: bold.get(number("fontId") as usize) == Some(&true) }
    };
    list("cellXfs").iter().map(style).collect()
}

/// Goes through the elements of a large XML file without keeping it.
fn walk<'a>(data: &mut dyn BufRead, mut each: impl FnMut(Event<'_>) -> bool + 'a) {
    let mut reader = quick_xml::Reader::from_reader(data);
    reader.config_mut().check_end_names = false;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Eof) | Err(_) => return,
            Ok(e) => {
                if !each(e) {
                    return;
                }
            }
        }
    }
}

fn read_texts(data: &mut dyn BufRead, texts: &mut Texts) {
    let mut text = String::new();
    // Signs that only tell how to pronounce others are left out.
    let (mut inside, mut other) = (false, false);
    walk(data, |event| {
        match event {
            Event::Start(e) => match e.local_name().as_ref() {
                b"si" => text.clear(),
                b"t" => inside = !other,
                b"rPh" => other = true,
                _ => {}
            },
            Event::Empty(e) if e.local_name().as_ref() == b"si" => {
                texts.push("");
            }
            Event::End(e) => match e.local_name().as_ref() {
                b"si" => {
                    texts.push(&text);
                }
                b"t" => inside = false,
                b"rPh" => other = false,
                _ => {}
            },
            Event::Text(t) if inside => text += &t.xml10_content().unwrap_or_default(),
            Event::GeneralRef(r) if inside => text += &reference(&r),
            _ => {}
        }
        true
    });
}

fn value<T: std::str::FromStr>(e: &BytesStart, name: &[u8]) -> Option<T> {
    let found = e.attributes().with_checks(false).flatten().find(|a| a.key.local_name().as_ref() == name)?;
    std::str::from_utf8(&found.value).ok()?.parse().ok()
}

fn read_sheet(package: &Package, part: &str, info: &Arc<Info>, stop: &dyn Fn() -> bool) -> Result<Sheet, Trouble> {
    let mut sheet = Sheet { info: info.clone(), ..Default::default() };
    let shared = info.texts.ends.len() as u32;
    let (mut row, mut column, mut style) = (0u32, 0u32, 0u16);
    let mut kind = String::new();
    let (mut text, mut inside) = (String::new(), false);
    let (mut widths, mut usual, mut drawing) = (Vec::new(), WIDTH, None);
    let mut count = 0u32;
    let known = package.stream(part, &mut |data| {
        walk(data, |event| {
            match &event {
                Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                    b"row" => {
                        // Rows and cells without a place follow the ones before.
                        row = value::<u32>(e, b"r").map_or(row + 1, |r| r.max(1)).min(ROWS as u32);
                        column = 0;
                    }
                    b"c" => {
                        let place = value::<String>(e, b"r").and_then(|r| place(r.as_bytes()));
                        column = place.map_or(column + 1, |p| p.1 + 1);
                        style = value(e, b"s").unwrap_or(0);
                        kind = value(e, b"t").unwrap_or_default();
                        text.clear();
                        count += 1;
                    }
                    b"v" | b"t" => inside = matches!(event, Event::Start(_)),
                    b"col" => {
                        let (from, to) = (value::<usize>(e, b"min").unwrap_or(1), value::<usize>(e, b"max").unwrap_or(1));
                        let hidden = value::<String>(e, b"hidden").is_some_and(|h| h == "1" || h == "true");
                        let own = value::<f32>(e, b"width").map_or(usual, width);
                        widths.push((from.max(1) - 1, to.max(1) - 1, if hidden { 0.0 } else { own }));
                    }
                    b"sheetFormatPr" => usual = value::<f32>(e, b"defaultColWidth").map_or(usual, width),
                    b"drawing" => drawing = value::<String>(e, b"id"),
                    _ => {}
                },
                Event::End(e) => match e.local_name().as_ref() {
                    b"v" | b"t" => inside = false,
                    b"c" if !text.is_empty() => {
                        let own = |sheet: &mut Sheet| shared + sheet.texts.push(&text);
                        let value = match kind.as_str() {
                            "s" => text.trim().parse().map(Value::Text).ok(),
                            "b" => Some(Value::Flag(text.trim() == "1")),
                            "e" => Some(Value::Error(own(&mut sheet))),
                            "str" | "inlineStr" | "d" => Some(Value::Text(own(&mut sheet))),
                            _ => text.trim().parse().map(Value::Number).ok(),
                        };
                        if let Some(value) = value.filter(|_| row > 0 && (1..=COLUMNS as u32).contains(&column)) {
                            sheet.add(row - 1, Cell { column: column as u16 - 1, style, value });
                        }
                        text.clear();
                    }
                    _ => {}
                },
                Event::Text(t) if inside => text += &t.xml10_content().unwrap_or_default(),
                Event::GeneralRef(r) if inside => text += &reference(r),
                _ => {}
            }
            count & 0xfff != 0 || !stop()
        })
    });
    if !known {
        return Err(Trouble::Damaged);
    }
    if let Some(link) = drawing.and_then(|id| package.links(part).get(&id).cloned()) {
        let root = package.xml(&link.target);
        sheet.objects = root.iter().flat_map(|r| &r.children).filter_map(object).collect();
    }
    sheet.finish(&widths, usual);
    Ok(sheet)
}

/// The cells that lie under a picture or a chart.
fn object(anchor: &Node) -> Option<[usize; 4]> {
    let side = |node: &Node, name: &str| Some(node.child(name)?.text.trim().parse::<usize>().ok()?.min(COLUMNS - 1));
    let from = anchor.child("from")?;
    let (row, column) = (side(from, "row")?, side(from, "col")?);
    let to = anchor.child("to");
    let end = |name, usual| to.and_then(|t| side(t, name)).unwrap_or(usual);
    Some([row, column, end("row", row + 8).max(row), end("col", column + 4).max(column)])
}

/// The letters of a column, as `AB`.
pub fn letters(mut column: usize) -> String {
    let mut out = String::new();
    loop {
        out.insert(0, (b'A' + (column % 26) as u8) as char);
        if column < 26 {
            return out;
        }
        column = column / 26 - 1;
    }
}

/// The row and the column of a place like `AB12`.
fn place(name: &[u8]) -> Option<(u32, u32)> {
    let (mut row, mut column) = (0u32, 0u32);
    for b in name {
        match b {
            b'A'..=b'Z' => column = column.checked_mul(26)?.checked_add((b - b'A') as u32 + 1)?,
            b'0'..=b'9' => row = row.checked_mul(10)?.checked_add((b - b'0') as u32)?,
            _ => return None,
        }
    }
    (row > 0 && column > 0).then(|| (row - 1, column - 1))
}

/// How many pixels so many digits are wide.
fn width(digits: f32) -> f32 {
    (digits * 7.0).clamp(0.0, 1800.0).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_places() {
        for (n, name) in [(0, "A"), (25, "Z"), (26, "AA"), (701, "ZZ"), (702, "AAA"), (16383, "XFD")] {
            assert_eq!(letters(n), name);
            assert_eq!(place(format!("{name}7").as_bytes()), Some((6, n as u32)));
        }
        assert_eq!((place(b"A0"), place(b"7"), place(b"A99999999999")), (None, None, None));
    }

    #[test]
    fn texts_with_formats_inside() {
        let data = "<sst><si><t>a &amp; b</t></si><si/><si><r><t>c</t></r><r><rPr><b/></rPr><t>d</t></r><rPh><t>x</t></rPh></si></sst>";
        let mut texts = Texts::default();
        read_texts(&mut data.as_bytes(), &mut texts);
        assert_eq!([0, 1, 2, 3].map(|n| texts.get(n)), ["a & b", "", "cd", ""]);
    }

    fn cell(column: u16, value: Value) -> Cell {
        Cell { column, style: 0, value }
    }

    #[test]
    fn rows_have_gaps() {
        let mut sheet = Sheet::default();
        let text = sheet.texts.push("one\ntwo");
        sheet.add(1, cell(0, Value::Number(1.5)));
        sheet.add(1, cell(2, Value::Text(text)));
        sheet.add(4, cell(1, Value::Flag(true)));
        sheet.objects.push([5, 0, 9, 3]);
        sheet.finish(&[(1, 1, 100.0), (3, 900, 0.0)], 50.0);
        assert_eq!((sheet.rows(), &sheet.widths[..]), (10, &[50.0, 100.0, 50.0, 0.0][..]));
        assert_eq!([0, 1, 2, 4, 9].map(|n| sheet.row(n).len()), [0, 2, 0, 1, 0]);
        assert_eq!((sheet.row(1)[1].text.as_str(), sheet.row(1)[1].column), ("one two", 2));
    }
}
