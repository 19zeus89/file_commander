//! Reading files for the built-in viewer and editor.

use crate::detect::{self, Found};
use crate::hex::{self, Look, Memory};
use crate::lines::{Lines, Needle, MAX_LINE};
use crate::tr;
use encoding_rs::Encoding;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Offered in the encoding menus.
pub const ENCODINGS: [&str; 9] = [
    "UTF-8",
    "UTF-16LE",
    "UTF-16BE",
    "windows-1251",
    "IBM866",
    "KOI8-R",
    "windows-1252",
    "windows-1250",
    "Shift_JIS",
];

pub fn encoding_by_name(name: &str) -> Option<&'static Encoding> {
    Encoding::for_label(name.as_bytes())
}

/// Guesses the encoding by the first part of a file.
pub fn guess_encoding(head: &[u8], complete: bool) -> &'static Encoding {
    if let Some((e, _)) = Encoding::for_bom(head) {
        return e;
    }
    // UTF-16 without a mark: every other byte of Latin text is zero.
    if head.len() >= 4 {
        let zeros = |start: usize| head.iter().skip(start).step_by(2).filter(|b| **b == 0).count();
        let half = head.len() / 2;
        if zeros(1) > half * 7 / 10 && zeros(0) <= half / 10 {
            return encoding_rs::UTF_16LE;
        }
        if zeros(0) > half * 7 / 10 && zeros(1) <= half / 10 {
            return encoding_rs::UTF_16BE;
        }
    }
    let valid = match std::str::from_utf8(head) {
        Ok(_) => true,
        // A character may be cut at the end of the sample.
        Err(e) => !complete && e.error_len().is_none(),
    };
    if valid {
        return encoding_rs::UTF_8;
    }
    let mut d = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    d.feed(head, true);
    d.guess(None, chardetng::Utf8Detection::Deny)
}

/// The beginning of a text; its last letter may be torn.
pub(crate) fn decode(head: &[u8]) -> String {
    guess_encoding(head, false).decode(head).0.into_owned()
}

/// Zero bytes in something that is not UTF-16.
pub fn is_binary(head: &[u8]) -> bool {
    let e = guess_encoding(head, false);
    e != encoding_rs::UTF_16LE && e != encoding_rs::UTF_16BE && head.contains(&0)
}

/// Whether the beginning of a file is not a text that somebody could read: there
/// are zero bytes or many of the signs that no text has.
pub(crate) fn is_unreadable(head: &[u8]) -> bool {
    let e = guess_encoding(head, false);
    if e == encoding_rs::UTF_16LE || e == encoding_rs::UTF_16BE {
        return false;
    }
    let strange = |b: &&u8| matches!(**b, 1..=8 | 14..=26 | 28..=31);
    is_binary(head) || head.iter().filter(strange).count() * 50 > head.len()
}

/// The place of every such line is remembered; the others are found from it.
/// So the index of a file of many gigabytes takes only a few megabytes.
const STEP: usize = 64;
/// Blocks of lines kept in memory.
const BLOCKS: usize = 16;

#[derive(Clone, Copy)]
struct Mark {
    at: u64,
    /// The number people know the line by, see [`Lines::number`].
    number: usize,
}

#[derive(Default)]
struct Index {
    marks: Vec<Mark>,
    count: usize,
    /// How much of the file has been looked through.
    seen: u64,
    done: bool,
}

struct Row {
    bytes: Range<usize>,
    number: usize,
    /// Goes on in the next row, because the line had to be broken.
    broken: bool,
}

/// Up to `STEP` lines that are read together.
struct Block {
    first: usize,
    data: Vec<u8>,
    rows: Vec<Row>,
}

/// Larger Intel HEX files are only texts.
const HEX_LIMIT: u64 = 128 << 20;

/// Random access to the lines and hex rows of a file of any size. The first
/// lines are ready at once, the rest is counted in the background.
pub struct FileView {
    pub path: PathBuf,
    /// What the file is if its name is wrong or says nothing.
    pub found: Option<Found>,
    pub size: u64,
    pub binary: bool,
    /// The bytes that an Intel HEX file is about.
    pub memory: Option<Arc<Memory>>,
    encoding: &'static Encoding,
    file: Mutex<File>,
    index: Arc<Mutex<Index>>,
    blocks: Mutex<Vec<Arc<Block>>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for FileView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl FileView {
    pub fn open(path: &Path) -> io::Result<FileView> {
        let mut file = crate::fs::open_local(path)?;
        let size = file.metadata()?.len();
        let mut head = Vec::new();
        (&mut file).take(64 * 1024).read_to_end(&mut head)?;
        let mut v = FileView {
            path: path.to_path_buf(),
            found: detect::of_file(path, &mut file, &head),
            size,
            binary: is_unreadable(&head),
            memory: None,
            encoding: guess_encoding(&head, head.len() as u64 == size),
            file: Mutex::new(file),
            index: Arc::default(),
            blocks: Mutex::default(),
            cancel: Arc::default(),
        };
        if size <= HEX_LIMIT && hex::is_intel(&head) {
            v.memory = Memory::parse(&v.read(0, size as usize)).map(Arc::new);
        }
        v.build_index();
        Ok(v)
    }

    /// The same file for another thread. The lines are not counted again.
    pub fn share(&self) -> io::Result<FileView> {
        Ok(FileView {
            path: self.path.clone(),
            found: self.found.clone(),
            size: self.size,
            binary: self.binary,
            memory: self.memory.clone(),
            encoding: self.encoding,
            file: Mutex::new(crate::fs::open_local(&self.path)?),
            index: self.index.clone(),
            blocks: Mutex::default(),
            cancel: Arc::default(),
        })
    }

    /// The path with the extension that fits to the contents.
    pub fn typed(&self) -> PathBuf {
        self.found.as_ref().map_or_else(|| self.path.clone(), |f| f.name(&self.path))
    }

    pub fn encoding(&self) -> &'static str {
        self.encoding.name()
    }

    pub fn set_encoding(&mut self, name: &str) {
        if let Some(e) = encoding_by_name(name) {
            self.encoding = e;
            self.build_index();
        }
    }

    fn unit(&self) -> Unit {
        match self.encoding {
            e if e == encoding_rs::UTF_16LE => Unit::Le,
            e if e == encoding_rs::UTF_16BE => Unit::Be,
            e if e == encoding_rs::UTF_8 => Unit::Utf8,
            _ => Unit::Byte,
        }
    }

    fn build_index(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.index = Arc::default();
        self.blocks = Mutex::default();
        let (index, cancel) = (self.index.clone(), self.cancel.clone());
        let Ok(file) = crate::fs::open_local(&self.path) else {
            index.lock().unwrap().done = true;
            return;
        };
        let mut indexer = Indexer::new(file.take(self.size), self.unit());
        // Small files and the first page of a large one are ready at once,
        // without a flash of an empty window.
        for _ in 0..4 {
            if !indexer.step(&index) {
                return;
            }
        }
        std::thread::spawn(move || {
            while !cancel.load(Ordering::Relaxed) && indexer.step(&index) {}
        });
    }

    pub fn line_count(&self) -> usize {
        self.index.lock().unwrap().count
    }

    pub fn is_indexed(&self) -> bool {
        self.index.lock().unwrap().done
    }

    /// The part of the file whose lines have been counted, from 0 to 1.
    pub fn progress(&self) -> f64 {
        let i = self.index.lock().unwrap();
        if i.done { 1.0 } else { i.seen as f64 / self.size.max(1) as f64 }
    }

    fn read(&self, from: u64, len: usize) -> Vec<u8> {
        let mut f = self.file.lock().unwrap();
        let mut buf = Vec::with_capacity(len);
        if f.seek(SeekFrom::Start(from)).is_ok() {
            let _ = (&mut *f).take(len as u64).read_to_end(&mut buf);
        }
        buf
    }

    /// The block with a line. `None` if there is no such line.
    fn block(&self, n: usize) -> Option<Arc<Block>> {
        let first = n / STEP * STEP;
        let mut blocks = self.blocks.lock().unwrap();
        let has = |b: &&Arc<Block>| b.first == first && n - first < b.rows.len();
        if let Some(b) = blocks.iter().find(has) {
            return Some(b.clone());
        }
        let (mark, next) = {
            let i = self.index.lock().unwrap();
            if n >= i.count {
                return None;
            }
            (i.marks[n / STEP], i.marks.get(n / STEP + 1).map(|m| m.at))
        };
        let longest = ((STEP + 1) * (MAX_LINE + 3)) as u64;
        let end = next.unwrap_or(self.size.min(mark.at + longest));
        let data = self.read(mark.at, end.saturating_sub(mark.at) as usize);
        let mut rows = Vec::with_capacity(STEP);
        let (mut at, mut number, unit) = (0, mark.number, self.unit());
        while rows.len() < STEP {
            let found = line_end(&data[at..], unit);
            let rest = found.is_none();
            // The block ends together with a line, a broken one if it has no
            // end of its own; the last line of the file does not need one.
            if rest && next.is_none() && end < self.size {
                break;
            }
            let (len, broken) = found.unwrap_or((data.len() - at, next.is_some()));
            rows.push(Row { bytes: at..at + len, number, broken });
            at += len;
            number += !broken as usize;
            if rest || (next.is_some() && at == data.len()) {
                break;
            }
        }
        let block = Arc::new(Block { first, data, rows });
        blocks.retain(|b| b.first != first);
        if blocks.len() >= BLOCKS {
            blocks.remove(0);
        }
        blocks.push(block.clone());
        (n - first < block.rows.len()).then_some(block)
    }

    pub fn line(&self, n: usize) -> String {
        let Some(b) = self.block(n) else { return String::new() };
        let bytes = &b.data[b.rows[n - b.first].bytes.clone()];
        let text = self.encoding.decode_with_bom_removal(bytes).0;
        text.trim_end_matches(['\r', '\n'])
            .chars()
            .map(|c| if c.is_control() && c != '\t' { '·' } else { c })
            .collect()
    }

    /// The whole text; only for files that are not too large.
    pub fn text(&self) -> String {
        let bytes = self.read(0, self.size as usize);
        self.encoding.decode_with_bom_removal(&bytes).0.into_owned()
    }

    pub fn hex_count(&self) -> usize {
        match &self.memory {
            Some(m) => m.rows(),
            None => self.size.div_ceil(hex::ROW as u64) as usize,
        }
    }

    /// The bytes of a row: of the file itself or of the memory it is about.
    pub fn hex_bytes(&self, n: usize) -> hex::Row {
        if let Some(m) = &self.memory {
            return m.row(n);
        }
        let address = (n * hex::ROW) as u64;
        let data = self.read(address, hex::ROW);
        let bytes = std::array::from_fn(|i| data.get(i).copied());
        hex::Row { address, bytes, areas: [0; hex::ROW] }
    }

    /// The address of the first byte in a part of the rows and the number of the
    /// bytes in it.
    pub fn hex_range(&self, part: Range<usize>) -> (u64, u64) {
        match &self.memory {
            Some(m) => m.range(part),
            None => {
                let from = (part.start as u64).min(self.size);
                (from, (part.end as u64).min(self.size).saturating_sub(from))
            }
        }
    }

    /// The columns of the rows with groups of so many bytes.
    pub fn hex_look(&self, group: usize, big: bool) -> Look {
        let last = self.hex_count().saturating_sub(1);
        let last = self.memory.as_ref().map_or((last * hex::ROW) as u64, |m| m.row(last).address);
        Look::new(group, big, last)
    }

    pub fn hex_row(&self, n: usize, look: &Look) -> String {
        // Multi-byte encodings cannot be shown byte by byte.
        let single = self.encoding.is_single_byte();
        let enc = if single { self.encoding } else { encoding_rs::WINDOWS_1252 };
        self.hex_bytes(n).text(look, |b| {
            let c = enc.decode_without_bom_handling(&[b]).0.chars().next().unwrap_or('.');
            let plain = if single { !c.is_control() && !is_joined(c) } else { (0x20..0x7f).contains(&b) };
            if plain { c } else { '.' }
        })
    }
}

/// Marks that some alphabets put above or below the letter before.
fn is_joined(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{591}'..='\u{5c7}' | '\u{610}'..='\u{61a}' | '\u{64b}'..='\u{65f}'
        | '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}' | '\u{200b}'..='\u{200f}')
}

impl Lines for FileView {
    fn count(&self) -> usize {
        self.line_count()
    }

    fn line(&self, n: usize) -> String {
        FileView::line(self, n)
    }

    fn is_continued(&self, n: usize) -> bool {
        self.block(n).is_some_and(|b| b.rows[n - b.first].broken)
    }

    fn number(&self, n: usize) -> usize {
        self.block(n).map_or(n + 1, |b| b.rows[n - b.first].number)
    }

    fn wait(&self, n: usize, stop: &AtomicBool) {
        loop {
            {
                let i = self.index.lock().unwrap();
                if i.done || i.count > n || stop.load(Ordering::Relaxed) {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Many lines are read and decoded at once, which is much faster.
    fn may_have(&self, lines: Range<usize>, needle: &Needle) -> bool {
        if !needle.is_plain() {
            return true;
        }
        let (from, to) = {
            let i = self.index.lock().unwrap();
            let Some(from) = i.marks.get(lines.start / STEP) else { return false };
            (from.at, i.marks.get(lines.end.div_ceil(STEP)).map_or(i.seen, |m| m.at))
        };
        // A place may end in the next part of a broken line.
        let to = (to + needle.reach() as u64).min(self.size);
        let bytes = self.read(from, (to - from) as usize);
        needle.is_in(&self.encoding.decode_without_bom_handling(&bytes).0)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Byte,
    Utf8,
    Le,
    Be,
}

/// Where the line at the beginning of the data ends, and whether it had to be
/// broken there. `None` if the data end sooner.
fn line_end(data: &[u8], unit: Unit) -> Option<(usize, bool)> {
    // An end of the line right after the limit does not begin a new part.
    let window = &data[..data.len().min(MAX_LINE + 2)];
    let pair = |nl: [u8; 2]| window.chunks_exact(2).position(|c| c == nl).map(|i| 2 * i + 2);
    let end = match unit {
        Unit::Byte | Unit::Utf8 => memchr::memchr(b'\n', window).map(|i| i + 1),
        Unit::Le => pair([b'\n', 0]),
        Unit::Be => pair([0, b'\n']),
    };
    if let Some(end) = end {
        return Some((end, false));
    }
    if data.len() <= MAX_LINE + 2 {
        return None;
    }
    // Characters are not torn apart.
    let mut cut = MAX_LINE;
    match unit {
        Unit::Byte => {}
        Unit::Utf8 => {
            while cut > MAX_LINE - 3 && data[cut] & 0xC0 == 0x80 {
                cut -= 1;
            }
        }
        Unit::Le | Unit::Be => {
            let high = data[if unit == Unit::Le { cut - 1 } else { cut - 2 }];
            if (0xD8..0xDC).contains(&high) {
                cut -= 2;
            }
        }
    }
    Some((cut, true))
}

/// Finds the lines of a file, a piece of it at a time.
struct Indexer<R> {
    file: R,
    unit: Unit,
    /// The end of the previous piece with an unfinished line, then a new one.
    buf: Vec<u8>,
    filled: usize,
    /// The next line.
    line: Mark,
    count: usize,
}

impl<R: Read> Indexer<R> {
    fn new(file: R, unit: Unit) -> Indexer<R> {
        let line = Mark { at: 0, number: 1 };
        Indexer { file, unit, buf: vec![0; 1 << 20], filled: 0, line, count: 0 }
    }

    /// Reads on; false when there is nothing more.
    fn step(&mut self, index: &Mutex<Index>) -> bool {
        let mut last = false;
        while !last && self.filled < self.buf.len() {
            match self.file.read(&mut self.buf[self.filled..]) {
                Ok(0) | Err(_) => last = true,
                Ok(n) => self.filled += n,
            }
        }
        let data = &self.buf[..self.filled];
        let mut marks = Vec::new();
        let mut at = 0;
        loop {
            let found = line_end(&data[at..], self.unit);
            // The last line may be empty.
            let rest = found.is_none();
            if rest && !last {
                break;
            }
            let (len, broken) = found.unwrap_or((data.len() - at, false));
            if self.count.is_multiple_of(STEP) {
                marks.push(self.line);
            }
            self.count += 1;
            self.line.at += len as u64;
            self.line.number += !broken as usize;
            at += len;
            if rest {
                break;
            }
        }
        self.buf.copy_within(at..self.filled, 0);
        self.filled -= at;
        let mut i = index.lock().unwrap();
        i.marks.extend(marks);
        (i.count, i.seen, i.done) = (self.count, self.line.at, last);
        !last
    }
}

/// Contents of the editor together with everything needed to write the file
/// back the way it was.
#[derive(Clone, Debug)]
pub struct TextDoc {
    pub text: String,
    pub encoding: &'static str,
    pub bom: bool,
    /// Of new lines, and of all if they are the same.
    pub crlf: bool,
    /// Some bytes could not be decoded; saving would damage the file.
    pub lossy: bool,
    /// The text as it is in the file, if its lines have different ends.
    mixed: Option<String>,
    /// What was in the file. `None`: there was no file.
    seen: Option<Sum>,
}

type Sum = [u8; 32];

/// Another program has written to the file, or deleted it, since it was read.
#[derive(Debug)]
pub struct Changed {
    pub gone: bool,
}

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&tr(if self.gone {
            "Another program has deleted the file"
        } else {
            "Another program has changed the file in the meantime"
        }))
    }
}
impl std::error::Error for Changed {}

/// Whether an editor has to ask what to do with the two versions.
pub fn changed(e: &io::Error) -> Option<&Changed> {
    e.get_ref()?.downcast_ref()
}

/// Some letters of a text do not exist in the encoding of its file.
#[derive(Debug)]
pub struct Unfit {
    pub encoding: &'static str,
    /// The first of them and the number of the line with the first one.
    pub letters: String,
    pub line: usize,
    /// The encodings that have all of them.
    pub others: Vec<&'static str>,
}

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let what = tr("These characters do not exist in the encoding");
        write!(f, "{what} {}: {} ({} {})", self.encoding, self.letters, tr("the first one is in line"), self.line)
    }
}
impl std::error::Error for Unfit {}

/// Whether another encoding has to be chosen to write a file.
pub fn unfit(e: &io::Error) -> Option<&Unfit> {
    e.get_ref()?.downcast_ref()
}

fn fits(text: &str, encoding: &str) -> bool {
    // All of Unicode is in these. The library would write UTF-8 instead of UTF-16.
    encoding.starts_with("UTF") || encoding_by_name(encoding).is_some_and(|e| !e.encode(text).2)
}

impl Unfit {
    fn of(text: &str, encoding: &'static str) -> Unfit {
        let mut found: Vec<char> = Vec::new();
        let mut line = 0;
        let mut buf = [0; 4];
        for (n, l) in text.lines().enumerate().filter(|(_, l)| !fits(l, encoding)) {
            line = if found.is_empty() { n + 1 } else { line };
            for c in l.chars().filter(|c| !c.is_ascii()) {
                if found.len() < 10 && !found.contains(&c) && !fits(c.encode_utf8(&mut buf), encoding) {
                    found.push(c);
                }
            }
            if found.len() == 10 {
                break;
            }
        }
        let letters = found.iter().map(char::to_string).collect::<Vec<_>>().join(" ");
        let others = ENCODINGS.into_iter().filter(|e| *e != encoding && *e != "UTF-16BE" && fits(text, e)).collect();
        Unfit { encoding, letters, line, others }
    }
}

fn sum(data: &[u8]) -> Sum {
    use sha2::Digest;
    sha2::Sha256::digest(data).into()
}

pub const EDIT_LIMIT: u64 = 16 << 20;

impl TextDoc {
    pub fn empty() -> TextDoc {
        TextDoc {
            text: String::new(),
            encoding: "UTF-8",
            bom: false,
            crlf: cfg!(windows),
            lossy: false,
            mixed: None,
            seen: None,
        }
    }

    /// For the line about the file.
    pub fn ends(&self) -> &'static str {
        match (&self.mixed, self.crlf) {
            (Some(_), _) => "CRLF + LF",
            (None, true) => "CRLF",
            (None, false) => "LF",
        }
    }

    pub fn load(path: &Path, encoding: Option<&str>) -> io::Result<TextDoc> {
        if crate::fs::metadata(path)?.len() > EDIT_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                tr("The file is too large for the built-in editor"),
            ));
        }
        let bytes = crate::fs::read(path)?;
        let enc = encoding
            .and_then(encoding_by_name)
            .unwrap_or_else(|| guess_encoding(&bytes, true));
        let bom = Encoding::for_bom(&bytes).is_some_and(|(e, _)| e == enc);
        let (text, malformed) = enc.decode_with_bom_removal(&bytes);
        let (all, long) = (text.matches('\n').count(), text.matches("\r\n").count());
        let mixed = long > 0 && long < all;
        Ok(TextDoc {
            encoding: enc.name(),
            bom,
            crlf: if all == 0 { cfg!(windows) } else { long * 2 >= all },
            lossy: malformed || is_binary(&bytes),
            text: text.replace("\r\n", "\n"),
            mixed: mixed.then(|| text.into_owned()),
            seen: Some(sum(&bytes)),
        })
    }

    /// The text is going to be written in another encoding.
    pub fn recode(&mut self, encoding: &'static str) {
        // Nobody would recognize UTF-16 without its mark.
        self.bom |= encoding.starts_with("UTF-16") && !self.encoding.starts_with("UTF-16");
        self.encoding = encoding;
    }

    /// Refuses if another program has written to the file since it was read, see
    /// [`changed`], or if its encoding does not have all the letters, see [`unfit`].
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        self.write(path, false)
    }

    /// Whatever is there now goes.
    pub fn overwrite(&mut self, path: &Path) -> io::Result<()> {
        self.write(path, true)
    }

    /// Writes the text to a new file, for which there must be no other one.
    pub fn save_new(&mut self, path: &Path) -> io::Result<()> {
        let seen = self.seen.take();
        self.write(path, false).inspect_err(|_| self.seen = seen)
    }

    /// The text with the ends of its lines, as they would be written.
    pub fn raw(&self) -> String {
        let text = self.text.replace("\r\n", "\n");
        match &self.mixed {
            Some(old) => with_ends(old, &text, self.crlf),
            None if self.crlf => text.replace('\n', "\r\n"),
            None => text,
        }
    }

    /// Writes this text with the ends that its lines have, instead of the own one.
    /// `over`: whatever is there now goes.
    pub fn save_raw(&mut self, path: &Path, raw: String, over: bool) -> io::Result<()> {
        self.put(path, raw, over)
    }

    fn write(&mut self, path: &Path, over: bool) -> io::Result<()> {
        self.put(path, self.raw(), over)
    }

    fn put(&mut self, path: &Path, text: String, over: bool) -> io::Result<()> {
        let mut out = Vec::new();
        match self.encoding {
            "UTF-16LE" => {
                let mark = self.bom.then_some(0xFEFF);
                out.extend(mark.into_iter().chain(text.encode_utf16()).flat_map(u16::to_le_bytes));
            }
            "UTF-16BE" => {
                let mark = self.bom.then_some(0xFEFF);
                out.extend(mark.into_iter().chain(text.encode_utf16()).flat_map(u16::to_be_bytes));
            }
            name => {
                if self.bom && name == "UTF-8" {
                    out.extend([0xEF, 0xBB, 0xBF]);
                }
                let enc = encoding_by_name(name).unwrap_or(encoding_rs::UTF_8);
                let (bytes, _, failed) = enc.encode(&text);
                if failed {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, Unfit::of(&text, enc.name())));
                }
                out.extend_from_slice(&bytes);
            }
        }
        let new = sum(&out);
        crate::fsutil::save_if(path, &out, || {
            let there = match crate::fs::read(path) {
                _ if over => return Ok(()),
                Ok(data) => Some(sum(&data)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            // The same contents are no other version, whoever has written them.
            if there == self.seen || there == Some(new) {
                return Ok(());
            }
            Err(io::Error::other(Changed { gone: there.is_none() }))
        })?;
        self.seen = Some(new);
        if self.mixed.is_some() {
            self.mixed = Some(text);
        }
        Ok(())
    }
}

/// Every line that was there keeps its end. A changed one has that of the line before
/// the change, and an additional one that of its neighbour.
pub(crate) fn with_ends(old: &str, new: &str, crlf: bool) -> String {
    let split = |text: &str| text.split('\n').count();
    let mut before: Vec<(&str, Option<bool>)> = Vec::with_capacity(split(old));
    for line in old.split('\n') {
        before.push(match line.strip_suffix('\r') {
            Some(l) => (l, Some(true)),
            None => (line, Some(false)),
        });
    }
    // Behind the last line is nothing.
    if let (Some(last), Some(line)) = (before.last_mut(), old.rsplit('\n').next()) {
        *last = (line, None);
    }
    let lines: Vec<&str> = new.split('\n').collect();
    let same = |a: &(&str, Option<bool>), b: &&str| a.0 == *b;
    let start = before.iter().zip(&lines).take_while(|(a, b)| same(a, b)).count();
    let most = before.len().min(lines.len()) - start;
    let end = before.iter().rev().zip(lines.iter().rev()).take(most).take_while(|(a, b)| same(a, b)).count();
    let mut ends: Vec<Option<bool>> = vec![None; lines.len()];
    for i in 0..start {
        ends[i] = before[i].1;
    }
    for i in 1..=end {
        ends[lines.len() - i] = before[before.len() - i].1;
    }
    let texts: Vec<&str> = before[start..before.len() - end].iter().map(|l| l.0).collect();
    let steps = similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &texts,
        &lines[start..lines.len() - end],
        Some(std::time::Instant::now() + std::time::Duration::from_secs(2)),
    );
    for s in steps {
        let (_, was, is) = s.as_tag_tuple();
        for (i, at) in is.enumerate() {
            let from = (start + was.start + i).min((start + was.end).saturating_sub(1));
            ends[start + at] = before[from].1;
        }
    }
    let mut out = String::with_capacity(old.len().max(new.len()) + lines.len());
    let mut last = crlf;
    for (i, line) in lines.iter().enumerate() {
        out.push_str(line);
        if i + 1 < lines.len() {
            last = ends[i].unwrap_or(last);
            out.push_str(if last { "\r\n" } else { "\n" });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::search;
    use std::fs;

    fn view(data: &[u8]) -> (tempfile::TempDir, FileView) {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        fs::write(&p, data).unwrap();
        let v = FileView::open(&p).unwrap();
        (t, v)
    }

    #[test]
    fn lines_and_hex() {
        let (_t, v) = view("one\r\nдва\n\nend".as_bytes());
        let all: Vec<String> = (0..v.line_count()).map(|i| v.line(i)).collect();
        assert_eq!(all, ["one", "два", "", "end"]);
        assert_eq!(v.encoding(), "UTF-8");
        let row = v.hex_row(0, &v.hex_look(1, true));
        assert!(row.starts_with("00000000  6F 6E 65 0D 0A "));
        assert!(row.contains(" one.."));
        assert!(!v.is_continued(0) && !v.is_continued(3));
        assert_eq!((v.line(4), v.is_continued(4)), (String::new(), false));
        for (data, count) in [("", 1), ("a", 1), ("a\n", 2), ("\n\n", 3)] {
            assert_eq!(view(data.as_bytes()).1.line_count(), count, "{data:?}");
        }
    }

    #[test]
    fn numbers_of_broken_lines() {
        let long = "ж".repeat(3000);
        for (nl, utf16) in [("\n", false), ("\r\n", false), ("\n", true)] {
            let text = format!("a{nl}{long}{nl}{nl}b");
            let bytes: Vec<u8> = match utf16 {
                true => ["\u{feff}", &text].concat().encode_utf16().flat_map(u16::to_le_bytes).collect(),
                false => text.clone().into_bytes(),
            };
            let (_t, v) = view(&bytes);
            let last = v.line_count() - 1;
            assert!(last > 4, "{last}");
            assert_eq!([0, 1, 2, last - 1, last].map(|n| v.number(n)), [1, 2, 2, 3, 4]);
            assert!(v.is_continued(1) && !v.is_continued(0) && !v.is_continued(last - 2));
            let whole: String = (1..last - 1).map(|n| v.line(n)).collect();
            assert!(whole == long);
            assert_eq!(v.text(), text);
        }
    }

    #[test]
    fn found_between_the_parts_of_a_line() {
        let text = format!("{}needle{}", "x".repeat(MAX_LINE - 3), "y".repeat(3 * MAX_LINE));
        let (_t, v) = view(text.as_bytes());
        let never = AtomicBool::new(false);
        let n = Needle::new("NEEDLE").unwrap();
        let hit = search(&v, &n, (0, 0), false, &never).unwrap();
        assert_eq!((hit.from, hit.to), ((0, MAX_LINE - 3), (1, 3)));
    }

    #[test]
    fn long_lines_lose_nothing() {
        let text = "ж".repeat(1_500_000);
        let (_t, v) = view(text.as_bytes());
        assert!(v.line_count() > 1000);
        let joined: String = (0..v.line_count()).map(|i| v.line(i)).collect();
        assert!(v.is_continued(0) && !v.is_continued(v.line_count() - 1));
        assert!(joined == text, "{} != {}", joined.len(), text.len());
    }

    /// The blocks must have the same lines that were counted at first.
    #[test]
    fn index_and_blocks_agree() {
        let bits = ["", "a", "ж漢🚀", "line of text", "\u{fffd}\t"];
        let mut seed = 5u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..3 {
            // 5 MB: more than is counted before the file is shown.
            let mut want = Vec::new();
            let mut text = String::new();
            while text.len() < 5 << 20 {
                let times = [0, 1, 3, 100, 700, 3000][next(6)];
                let line = bits[next(bits.len())].repeat(times);
                text += &line;
                text += if round % 2 == 0 { "\n" } else { "\r\n" };
                want.push(line.replace('\u{fffd}', "?"));
            }
            text += "end";
            want.push("end".into());
            let bytes: Vec<u8> = match round {
                0 => text.replace('\u{fffd}', "?").into_bytes(),
                1 => text.replace('\u{fffd}', "?").encode_utf16().flat_map(u16::to_le_bytes).collect(),
                _ => text.replace('\u{fffd}', "?").encode_utf16().flat_map(u16::to_be_bytes).collect(),
            };
            let (_t, mut v) = view(&bytes);
            v.set_encoding(["UTF-8", "UTF-16LE", "UTF-16BE"][round]);
            v.wait(usize::MAX, &AtomicBool::new(false));
            let v = v.share().unwrap();
            let mut have = vec![String::new()];
            for n in 0..v.line_count() {
                assert_eq!(v.number(n), have.len(), "{round} {n}");
                *have.last_mut().unwrap() += &v.line(n);
                if !v.is_continued(n) {
                    have.push(String::new());
                }
            }
            have.pop();
            assert_eq!(have.len(), want.len());
            assert!(have == want, "{round}");
            // And in any order.
            for _ in 0..300 {
                let n = next(v.line_count());
                let k = v.number(n) - 1;
                assert!(want[k].contains(&v.line(n)));
            }
        }
    }

    #[test]
    fn searching_a_long_file() {
        let mut lines: Vec<String> = (0..40_000).map(|i| format!("Строка {i} "))
            .collect();
        lines[20_000] += "ИГОЛКА";
        lines[39_999] += "иголка";
        for bytes in [
            lines.join("\n").into_bytes(),
            encoding_rs::WINDOWS_1251.encode(&lines.join("\n")).0.into_owned(),
        ] {
            let (_t, v) = view(&bytes);
            let n = Needle::new("Иголка").unwrap();
            let never = AtomicBool::new(false);
            let line = |from, back| search(&v, &n, from, back, &never).map(|h| h.from.0);
            assert_eq!(line((0, 0), false), Some(20_000));
            assert_eq!(line((20_001, 0), false), Some(39_999));
            assert_eq!(line((39_999, usize::MAX), false), Some(20_000));
            assert_eq!(line((39_999, 0), true), Some(20_000));
            assert_eq!(line((0, 0), true), Some(39_999));
        }
    }

    /// What has not been changed is written as it was, and nothing gets lost when
    /// the encoding does not have a letter.
    #[test]
    fn the_encoding_stays() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f.txt");
        let text = "Съешь ещё этих мягких французских булок, да выпей чаю.\r\nВторая строка\r\n";
        let utf16 = |to: fn(u16) -> [u8; 2]| -> Vec<u8> {
            std::iter::once(0xFEFF).chain(text.encode_utf16()).flat_map(to).collect()
        };
        let old = |name: &str| encoding_by_name(name).unwrap().encode(text).0.into_owned();
        let files = [
            ("UTF-8", text.as_bytes().to_vec()),
            ("UTF-8", [b"\xEF\xBB\xBF", text.as_bytes()].concat()),
            ("UTF-16LE", utf16(u16::to_le_bytes)),
            ("UTF-16BE", utf16(u16::to_be_bytes)),
            ("windows-1251", old("windows-1251")),
            ("IBM866", old("IBM866")),
        ];
        for (name, bytes) in &files {
            fs::write(&p, bytes).unwrap();
            let mut d = TextDoc::load(&p, None).unwrap();
            assert_eq!((d.encoding, d.crlf, d.lossy), (*name, true, false));
            d.save(&p).unwrap();
            assert_eq!(&fs::read(&p).unwrap(), bytes, "{name}");
        }
        for (name, bytes) in &files[4..] {
            fs::write(&p, bytes).unwrap();
            let mut d = TextDoc::load(&p, None).unwrap();
            d.text = d.text.replace("Вторая", "\n中→");
            let e = d.save(&p).unwrap_err();
            let u = unfit(&e).unwrap();
            assert_eq!((u.encoding, u.letters.as_str(), u.line), (*name, "中 →", 3));
            assert_eq!(u.others[0], "UTF-8");
            assert!(!u.others.contains(&"windows-1251") && u.others.contains(&"UTF-16LE"));
            assert_eq!(&fs::read(&p).unwrap(), bytes);
            for other in ["UTF-8", "UTF-16LE"] {
                d.recode(other);
                d.save(&p).unwrap();
                let there = TextDoc::load(&p, None).unwrap();
                assert_eq!((there.encoding, &there.text), (other, &d.text));
            }
        }
    }

    #[test]
    fn encodings() {
        let sample = "Съешь же ещё этих мягких французских булок, да выпей чаю";
        let (_t, v) = view(&encoding_rs::WINDOWS_1251.encode(sample).0);
        assert_eq!((v.encoding(), v.line(0).as_str()), ("windows-1251", sample));
        let utf16: Vec<u8> = "ab\ncd".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let (_t, v) = view(&utf16);
        assert_eq!((v.line(0), v.line(1), v.binary), ("ab".into(), "cd".into(), false));
        let (_t, v) = view(&[1, 0, 2, 0, 0, 0, 7, 255]);
        assert!(v.binary);
        // Without zero bytes, too, but colours for a terminal are still a text.
        let noise: Vec<u8> = (0..3000u32).map(|i| (i * 7919 % 255) as u8 + 1).collect();
        assert!(view(&noise).1.binary);
        assert!(!view("\x1b[32mok\x1b[0m\ttext\x0c\r\n".as_bytes()).1.binary);
        assert!(!view(b"").1.binary);
    }

    #[test]
    fn documents_round_trip() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        let samples: [&[u8]; 4] = [
            b"\xEF\xBB\xBFa\r\nb\r\n",
            "пример\nтекста".as_bytes(),
            b"\xFF\xFEa\0\n\0",
            b"\xEF\xBB\xBFmixed\r\nends\nof\r\nlines",
        ];
        for s in samples {
            fs::write(&p, s).unwrap();
            let mut d = TextDoc::load(&p, None).unwrap();
            assert!(!d.lossy);
            d.save(&p).unwrap();
            assert_eq!(fs::read(&p).unwrap(), s);
            d.encoding = "windows-1252";
            d.text = "ж".into();
            assert!(d.save(&p).is_err());
            assert_eq!(fs::read(&p).unwrap(), s);
        }
    }

    #[test]
    fn lines_keep_their_ends() {
        let old = "A\r\nB\nC\r\nD\nE";
        for (new, want) in [
            ("1A\nB\nC\nD\nE", "1A\r\nB\nC\r\nD\nE"),
            ("A\nB1\nC\nD\nE", "A\r\nB1\nC\r\nD\nE"),
            ("A\nB\nC\nD\nE1", "A\r\nB\nC\r\nD\nE1"),
            // Enter in the middle, before and behind a line, and at the end.
            ("A\nB\nb\nC\nD\nE", "A\r\nB\nb\nC\r\nD\nE"),
            ("A\nB\nC\nc\nD\nE", "A\r\nB\nC\r\nc\r\nD\nE"),
            ("A\nB\nC\nD\nE\n", "A\r\nB\nC\r\nD\nE\n"),
            ("new\nA\nB\nC\nD\nE", "new\r\nA\r\nB\nC\r\nD\nE"),
            // Without a line.
            ("A\nC\nD\nE", "A\r\nC\r\nD\nE"),
            ("A\nB\nC", "A\r\nB\nC"),
            ("B\nD", "B\nD"),
            ("D\nE", "D\nE"),
            ("", ""),
            // Two places at once.
            ("A\nB2\nC\nD\nx\ny\nE", "A\r\nB2\nC\r\nD\nx\ny\nE"),
            ("1\n2\n3\n4\n5\n6\n7", "1\r\n2\n3\r\n4\n5\n6\n7"),
        ] {
            assert_eq!(with_ends(old, new, true), want, "{new:?}");
        }
        assert_eq!(with_ends("a\r\nb\n", "a\nb\n", true), "a\r\nb\n");
        assert_eq!(with_ends("a\r\nb\r", "a\nb\r", true), "a\r\nb\r");
        // A long text in a moment.
        let old = "line\r\nnext\n".repeat(100_000);
        let new = format!("first\n{}last", old.replace("\r\n", "\n"));
        assert_eq!(with_ends(&old, &new, true), format!("first\r\n{old}last"));
    }

    /// Nothing that another program has written is lost without a question.
    #[test]
    fn foreign_changes_are_noticed() {
        let t = tempfile::tempdir().unwrap();
        let (p, other) = (t.path().join("f"), t.path().join("other"));
        let open = |text: &str| {
            fs::write(&p, text).unwrap();
            let mut d = TextDoc::load(&p, None).unwrap();
            d.text = "mine".into();
            d
        };
        let refused = |d: &mut TextDoc, gone: bool| {
            let names = || fs::read_dir(t.path()).unwrap().count();
            let before = names();
            let e = d.save(&p).unwrap_err();
            assert_eq!(changed(&e).unwrap().gone, gone);
            assert_eq!((d.text.as_str(), names()), ("mine", before));
        };
        // Also if the size is the same, or another file has taken the place.
        let mut d = open("abc");
        fs::write(&p, "xyz").unwrap();
        refused(&mut d, false);
        assert_eq!(fs::read(&p).unwrap(), b"xyz");
        d.overwrite(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"mine");
        // The own version is no foreign one.
        d.text = "again".into();
        d.save(&p).unwrap();

        let mut d = open("abc");
        fs::write(&other, "abc and more").unwrap();
        fs::rename(&other, &p).unwrap();
        refused(&mut d, false);

        let mut d = open("abc");
        fs::remove_file(&p).unwrap();
        refused(&mut d, true);
        assert!(!p.exists());
        d.save_new(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"mine");

        // A copy goes only to a free name.
        let mut d = open("abc");
        fs::write(&other, "taken").unwrap();
        assert!(changed(&d.save_new(&other).unwrap_err()).is_some());
        assert_eq!(fs::read(&other).unwrap(), b"taken");
        // The refusal has not changed what is known about the file.
        d.save(&p).unwrap();

        // Written again without a change, or as it is here.
        let mut d = open("abc");
        fs::write(&p, "abc").unwrap();
        d.save(&p).unwrap();
        let mut d = open("abc");
        fs::write(&p, "mine").unwrap();
        d.save(&p).unwrap();

        // A new file that somebody else has made, too.
        fs::remove_file(&p).unwrap();
        let mut d = TextDoc::empty();
        d.text = "mine".into();
        fs::write(&p, "theirs").unwrap();
        refused(&mut d, false);
    }
}
