//! Comparison of two files.

use crate::fs::File;
use crate::hex::ROW;
use crate::view::with_ends;
use regex::bytes::Regex;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn same_content(a: &Path, b: &Path, cancel: &AtomicBool) -> io::Result<bool> {
    let mut x = BufReader::with_capacity(1 << 17, File::open(a)?);
    let mut y = BufReader::with_capacity(1 << 17, File::open(b)?);
    let (mut p, mut q) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = fill(&mut x, &mut p)?;
        let m = fill(&mut y, &mut q)?;
        if p[..n] != q[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn fill(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffRow {
    /// Line number (from 1) and text; `None` is a gap.
    pub left: Option<(usize, String)>,
    pub right: Option<(usize, String)>,
    pub changed: bool,
}

/// Side-by-side rows of two texts.
pub fn diff(left: &str, right: &str) -> Vec<DiffRow> {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();
    let ops = similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &a,
        &b,
        // Very different files would take forever; the rest becomes one block.
        Some(std::time::Instant::now() + Duration::from_secs(3)),
    );
    let mut out = Vec::new();
    for op in ops {
        let (l, r) = (op.old_range(), op.new_range());
        let changed = op.tag() != similar::DiffTag::Equal;
        for i in 0..l.len().max(r.len()) {
            let pick = |range: &std::ops::Range<usize>, text: &[&str]| {
                let n = range.start + i;
                (n < range.end).then(|| (n + 1, text[n].to_string()))
            };
            out.push(DiffRow { left: pick(&l, &a), right: pick(&r, &b), changed });
        }
    }
    out
}

/// The lines that differ, with some lines around them, as one text.
pub fn differences(left: &str, right: &str) -> String {
    const AROUND: usize = 2;
    let rows = diff(left, right);
    let mut out = String::new();
    let mut from = 0;
    while let Some(first) = (from..rows.len()).find(|i| rows[*i].changed) {
        let end = (first..rows.len()).find(|i| !rows[*i].changed).unwrap_or(rows.len());
        let start = first.saturating_sub(AROUND).max(from);
        if start > from || from == 0 && start > 0 {
            out += "        …\n";
        }
        let next = (end + AROUND).min(rows.len());
        for r in rows[start..first].iter().filter_map(|r| r.right.as_ref()) {
            out += &format!("{:6}  {}\n", r.0, r.1);
        }
        for (sign, side) in [('-', true), ('+', false)] {
            let lines = rows[first..end].iter().filter_map(|r| if side { r.left.as_ref() } else { r.right.as_ref() });
            for (n, text) in lines {
                out += &format!("{n:6} {sign}{text}\n");
            }
        }
        // The lines behind it, unless the next change is that near.
        let quiet = (end..next).take_while(|i| !rows[*i].changed).count();
        for r in rows[end..end + quiet].iter().filter_map(|r| r.right.as_ref()) {
            out += &format!("{:6}  {}\n", r.0, r.1);
        }
        from = end + quiet;
    }
    if from > 0 && from < rows.len() {
        out += "        …\n";
    }
    out
}

// ------------------------------------------------------------ Two texts

/// What does not count as a difference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ignore {
    pub spaces: bool,
    pub case: bool,
    /// How the lines end.
    pub ends: bool,
}

/// A text with the places of its lines. Each line keeps its own end.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    raw: String,
    /// Where the lines begin.
    starts: Vec<usize>,
}

/// Another text for a part of it, in bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct Patch {
    pub at: Range<usize>,
    pub text: String,
}

impl Text {
    pub fn new(raw: String) -> Text {
        let mut starts = Vec::new();
        if !raw.is_empty() {
            starts.push(0);
            starts.extend(memchr::memchr_iter(b'\n', raw.as_bytes()).map(|i| i + 1).filter(|i| *i < raw.len()));
        }
        Text { raw, starts }
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn count(&self) -> usize {
        self.starts.len()
    }

    fn start(&self, n: usize) -> usize {
        self.starts.get(n).copied().unwrap_or(self.raw.len())
    }

    /// The line and its end.
    pub fn line(&self, n: usize) -> (&str, &'static str) {
        let all = &self.raw[self.start(n)..self.start(n + 1)];
        for end in ["\r\n", "\n"] {
            if let Some(line) = all.strip_suffix(end) {
                return (line, end);
            }
        }
        (all, "")
    }

    /// The bytes of some lines, with their ends.
    pub fn bytes(&self, lines: &Range<usize>) -> Range<usize> {
        self.start(lines.start)..self.start(lines.end.max(lines.start))
    }

    /// Some lines for a field where they are edited.
    pub fn shown(&self, lines: &Range<usize>) -> String {
        let all = &self.raw[self.bytes(lines)];
        let all = all.strip_suffix('\n').map_or(all, |a| a.strip_suffix('\r').unwrap_or(a));
        all.replace("\r\n", "\n")
    }

    /// Returns what takes it back.
    pub fn patch(&mut self, p: Patch) -> Patch {
        let old = self.raw[p.at.clone()].to_string();
        let at = p.at.start..p.at.start + p.text.len();
        let mut raw = std::mem::take(&mut self.raw);
        raw.replace_range(p.at, &p.text);
        *self = Text::new(raw);
        Patch { at, text: old }
    }

    /// Lines of another text instead of some lines. `end`: the usual end of a line.
    pub fn take(&self, place: &Range<usize>, from: &Text, lines: &Range<usize>, end: &str) -> Patch {
        self.fit(place, from.raw[from.bytes(lines)].to_string(), end)
    }

    /// The lines as they have been edited. No text means no lines.
    pub fn retype(&self, place: &Range<usize>, new: &str, end: &str) -> Patch {
        let new = new.replace("\r\n", "\n");
        if new.is_empty() {
            return self.fit(place, new, end);
        }
        let old = &self.raw[self.bytes(place)];
        let last = if old.is_empty() { end } else { self.line(place.end - 1).1 };
        let body = old.strip_suffix(last).unwrap_or(old);
        let new = if body.is_empty() { new.replace('\n', end) } else { with_ends(body, &new, end == "\r\n") };
        self.fit(place, new + last, end)
    }

    /// Lines must not run into each other.
    fn fit(&self, place: &Range<usize>, mut new: String, end: &str) -> Patch {
        let at = self.bytes(place);
        if !new.is_empty() {
            if at.end < self.raw.len() && !new.ends_with('\n') {
                new += end;
            }
            if at.start > 0 && !self.raw[..at.start].ends_with('\n') {
                new.insert_str(0, end);
            }
        }
        Patch { at, text: new }
    }
}

/// Two lines side by side; `None` is a gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub changed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rows {
    pub rows: Vec<Pair>,
    /// Rows that differ and follow one another.
    pub blocks: Vec<Range<usize>>,
}

impl Rows {
    /// The block of a row.
    pub fn block(&self, row: usize) -> Option<usize> {
        let n = self.blocks.partition_point(|b| b.end <= row);
        self.blocks.get(n).filter(|b| b.contains(&row)).map(|_| n)
    }

    /// The lines of both sides in some rows. Where there are none, it is the place
    /// where they would be.
    pub fn lines(&self, rows: &Range<usize>) -> (Range<usize>, Range<usize>) {
        let side = |of: fn(&Pair) -> Option<usize>| {
            let mut inside = self.rows[rows.clone()].iter().filter_map(of);
            let first = inside.next();
            match first {
                Some(a) => a..inside.next_back().unwrap_or(a) + 1,
                None => {
                    let at = self.rows[..rows.start].iter().rev().find_map(of).map_or(0, |n| n + 1);
                    at..at
                }
            }
        };
        (side(|p| p.left), side(|p| p.right))
    }
}

/// What two lines are compared by.
fn plain<'a>(line: &'a str, ignore: &Ignore) -> Cow<'a, str> {
    let mut out = Cow::Borrowed(line);
    if ignore.spaces && line.contains(char::is_whitespace) {
        out = out.chars().filter(|c| !c.is_whitespace()).collect::<String>().into();
    }
    if ignore.case && out.chars().any(|c| !c.is_lowercase()) {
        out = out.to_lowercase().into();
    }
    out
}

/// Side-by-side rows of two texts.
pub fn rows(a: &Text, b: &Text, ignore: &Ignore) -> Rows {
    // Numbers are compared faster than texts.
    let mut numbers: HashMap<(Cow<str>, &str), u32> = HashMap::new();
    let mut ids = |t: &'_ Text| -> Vec<u32> {
        // The borrow of both texts lives as long as the map.
        let t: &Text = if std::ptr::eq(t, a) { a } else { b };
        let mut out = Vec::with_capacity(t.count());
        for n in 0..t.count() {
            let (line, end) = t.line(n);
            let next = numbers.len() as u32;
            out.push(*numbers.entry((plain(line, ignore), if ignore.ends { "" } else { end })).or_insert(next));
        }
        out
    };
    let (x, y) = (ids(a), ids(b));
    let ops = similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &x,
        &y,
        // Very different files would take forever; the rest becomes one block.
        Some(Instant::now() + Duration::from_secs(3)),
    );
    let mut out = Rows::default();
    for op in ops {
        let (l, r) = (op.old_range(), op.new_range());
        let changed = op.tag() != similar::DiffTag::Equal;
        let first = out.rows.len();
        out.rows.extend((0..l.len().max(r.len())).map(|i| Pair {
            left: l.clone().nth(i),
            right: r.clone().nth(i),
            changed,
        }));
        if changed {
            match out.blocks.last_mut().filter(|b| b.end == first) {
                Some(b) => b.end = out.rows.len(),
                None => out.blocks.push(first..out.rows.len()),
            }
        }
    }
    out
}

/// The parts of two lines that are different, in bytes.
pub fn parts(a: &str, b: &str, ignore: &Ignore) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    /// In longer lines only the ends are compared.
    const LIMIT: usize = 4000;
    let words = |s: &str| {
        let mut out: Vec<Range<usize>> = Vec::new();
        let mut word = false;
        for (i, c) in s.char_indices() {
            let end = i + c.len_utf8();
            let more = c.is_alphanumeric();
            match out.last_mut().filter(|_| more && word) {
                Some(last) => last.end = end,
                None => out.push(i..end),
            }
            word = more;
        }
        if ignore.spaces {
            out.retain(|r| !s[r.clone()].trim().is_empty());
        }
        out
    };
    if a.len() + b.len() > LIMIT {
        let start = a.char_indices().zip(b.chars()).find(|((_, x), y)| x != y).map(|((i, _), _)| i).unwrap_or(a.len().min(b.len()));
        let mut end = a[start..].chars().rev().zip(b[start..].chars().rev()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum::<usize>();
        end = end.min(a.len() - start).min(b.len() - start);
        let part = |s: &str| if start < s.len() - end { vec![start..s.len() - end] } else { vec![] };
        return (part(a), part(b));
    }
    let (x, y) = (words(a), words(b));
    let text = |s: &str, all: &[Range<usize>]| -> Vec<String> { all.iter().map(|r| plain(&s[r.clone()], &Ignore { spaces: false, ..*ignore }).into_owned()).collect() };
    let ops = similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &text(a, &x), &text(b, &y), Some(Instant::now() + Duration::from_millis(20)));
    let (mut l, mut r) = (Vec::new(), Vec::new());
    for op in ops.iter().filter(|op| op.tag() != similar::DiffTag::Equal) {
        for (all, range, out) in [(&x, op.old_range(), &mut l), (&y, op.new_range(), &mut r)] {
            if !range.is_empty() {
                out.push(all[range.start].start..all[range.end - 1].end);
            }
        }
    }
    (l, r)
}

// ------------------------------------------------------------ Two files byte by byte

/// Bytes that are read at once.
const PORTION: usize = 1 << 16;

/// Random access to the bytes of a file of any size.
pub struct Bytes {
    pub size: u64,
    part: Mutex<Part>,
}

struct Part {
    file: File,
    at: u64,
    data: Vec<u8>,
}

impl Bytes {
    pub fn open(path: &Path) -> io::Result<Bytes> {
        let mut file = File::open(path)?;
        let size = file.seek(SeekFrom::End(0))?;
        Ok(Bytes { size, part: Mutex::new(Part { file, at: 0, data: Vec::new() }) })
    }

    /// Up to `len` bytes; fewer only at the end.
    pub fn read(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let len = (self.size.saturating_sub(at)).min(len as u64) as usize;
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut part = self.part.lock().unwrap_or_else(|e| e.into_inner());
        let inside = |p: &Part| at >= p.at && at + len as u64 <= p.at + p.data.len() as u64;
        if !inside(&part) {
            // Rows near each other come from one portion, also on the way back.
            let from = if len >= PORTION { at } else { at.saturating_sub(PORTION as u64 / 2) };
            let mut data = vec![0; len.max(PORTION).max((at - from) as usize + len)];
            part.data.clear();
            part.file.seek(SeekFrom::Start(from))?;
            let n = fill(&mut part.file, &mut data)?;
            data.truncate(n);
            (part.at, part.data) = (from, data);
        }
        if !inside(&part) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, crate::tr("The file has become shorter in the meantime")));
        }
        let start = (at - part.at) as usize;
        Ok(part.data[start..start + len].to_vec())
    }
}

/// Two files of any size. They are compared in rows of 16 bytes at the same place.
pub struct Binary {
    pub left: Bytes,
    pub right: Bytes,
}

/// How many rows are looked at together.
const STRIDE: u64 = (PORTION / ROW) as u64;

fn stopped(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
}

impl Binary {
    pub fn open(left: &Path, right: &Path) -> io::Result<Binary> {
        Ok(Binary { left: Bytes::open(left)?, right: Bytes::open(right)? })
    }

    pub fn rows(&self) -> u64 {
        self.left.size.max(self.right.size).div_ceil(ROW as u64)
    }

    /// From this row on only one of the files goes on.
    fn tail(&self) -> u64 {
        if self.left.size == self.right.size { self.rows() } else { self.left.size.min(self.right.size) / ROW as u64 }
    }

    pub fn row(&self, n: u64) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let at = n * ROW as u64;
        Ok((self.left.read(at, ROW)?, self.right.read(at, ROW)?))
    }

    /// Which of the rows are different; `None` if all of them are the same.
    fn different(&self, rows: Range<u64>) -> io::Result<Option<Vec<bool>>> {
        let (at, len) = (rows.start * ROW as u64, (rows.end - rows.start) as usize * ROW);
        let (a, b) = (self.left.read(at, len)?, self.right.read(at, len)?);
        if a == b {
            return Ok(None);
        }
        let row = |d: &'_ [u8], i: usize| -> Vec<u8> { d.get(i * ROW..((i + 1) * ROW).min(d.len()).max(i * ROW)).unwrap_or_default().to_vec() };
        Ok(Some((0..(rows.end - rows.start) as usize).map(|i| row(&a, i) != row(&b, i)).collect()))
    }

    /// The first row of the next difference behind the one at a row, or of the one
    /// before it.
    pub fn next(&self, from: u64, back: bool, cancel: &AtomicBool) -> io::Result<Option<u64>> {
        let tail = self.tail();
        if back {
            let mut found = (from > tail && tail < self.rows()).then_some(tail);
            let mut end = from.min(tail);
            while end > 0 {
                stopped(cancel)?;
                let start = end.saturating_sub(STRIDE);
                match self.different(start..end)? {
                    None if found.is_some() => return Ok(found),
                    None => {}
                    Some(rows) => {
                        for (i, differs) in rows.iter().enumerate().rev() {
                            match (differs, found) {
                                (true, _) => found = Some(start + i as u64),
                                (false, Some(_)) => return Ok(found),
                                _ => {}
                            }
                        }
                    }
                }
                end = start;
            }
            return Ok(found);
        }
        // The rest of the current one is no new one.
        let mut inside = from < self.rows();
        let mut start = from;
        while start < tail {
            stopped(cancel)?;
            let end = (start + STRIDE).min(tail);
            match self.different(start..end)? {
                None => inside = false,
                Some(rows) => {
                    for (i, differs) in rows.iter().enumerate() {
                        if *differs && !inside {
                            return Ok(Some(start + i as u64));
                        }
                        inside &= *differs;
                    }
                }
            }
            start = end;
        }
        Ok((!inside && start == tail && tail < self.rows()).then_some(tail))
    }

    /// How many differences there are, and how many bytes are different.
    pub fn count(&self, seen: &AtomicU64, cancel: &AtomicBool) -> io::Result<(u64, u64)> {
        let (tail, mut start) = (self.tail(), 0);
        let (mut runs, mut bytes, mut inside) = (0, 0, false);
        let step = STRIDE * 16;
        while start < tail {
            stopped(cancel)?;
            let end = (start + step).min(tail);
            let (at, len) = (start * ROW as u64, (end - start) as usize * ROW);
            let (a, b) = (self.left.read(at, len)?, self.right.read(at, len)?);
            if a == b {
                inside = false;
            } else {
                for (x, y) in a.chunks(ROW).zip(b.chunks(ROW)) {
                    let n = if x == y { 0 } else { x.iter().zip(y).filter(|(x, y)| x != y).count() as u64 };
                    runs += (n > 0 && !inside) as u64;
                    inside = n > 0;
                    bytes += n;
                }
            }
            seen.store(end * ROW as u64, Ordering::Relaxed);
            start = end;
        }
        if tail < self.rows() {
            runs += !inside as u64;
            let at = tail * ROW as u64;
            let (a, b) = self.row(tail)?;
            let common = a.len().min(b.len());
            bytes += a.iter().zip(&b).filter(|(x, y)| x != y).count() as u64;
            bytes += self.left.size.max(self.right.size) - at - common as u64;
        }
        Ok((runs, bytes))
    }

    /// The nearest place in one of the files that begins behind a byte, or before it.
    pub fn find(&self, what: &Sought, from: u64, back: bool, cancel: &AtomicBool) -> io::Result<Option<Found>> {
        const PART: u64 = 1 << 20;
        let size = self.left.size.max(self.right.size);
        // Where the search goes through, part by part.
        let mut at = if back { from.min(size) } else { from };
        while if back { at > 0 } else { at < size } {
            stopped(cancel)?;
            let part = if back { at.saturating_sub(PART)..at } else { at..(at + PART).min(size) };
            let mut best: Option<Found> = None;
            for (side, file) in [&self.left, &self.right].into_iter().enumerate() {
                let data = file.read(part.start, (part.end - part.start) as usize + Sought::REACH)?;
                let inside = |r: &Range<u64>| r.start < part.end;
                let mut all = what.0.find_iter(&data).map(|m| part.start + m.start() as u64..part.start + m.end() as u64);
                let hit = if back { all.take_while(inside).last() } else { all.next().filter(inside) };
                let Some(bytes) = hit else { continue };
                let better = best.as_ref().is_none_or(|b| if back { bytes.start > b.bytes.start } else { bytes.start < b.bytes.start });
                if better {
                    best = Some(Found { right: side == 1, bytes });
                }
            }
            if best.is_some() {
                return Ok(best);
            }
            at = if back { part.start } else { part.end };
        }
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub right: bool,
    pub bytes: Range<u64>,
}

/// Bytes or a text to look for in files.
#[derive(Clone, Debug)]
pub struct Sought(Regex);

impl Sought {
    /// The longest thing that is found for sure.
    const REACH: usize = 4096;

    /// Such as `4D 5A ?? 00`.
    pub fn hex(code: &str) -> Result<Sought, String> {
        crate::search::hex_pattern(code).map(Sought)
    }

    /// The text in the usual encodings.
    pub fn text(text: &str, case: bool) -> Option<Sought> {
        let bytes = |data: Vec<u8>| data.iter().map(|b| format!("\\x{b:02X}")).collect::<String>();
        let encoded = |encode: &dyn Fn(&str) -> Option<Vec<u8>>| -> Option<String> {
            text.chars()
                .map(|c| {
                    let same = encode(&c.to_string()).map(bytes)?;
                    let others = [c.to_lowercase().to_string(), c.to_uppercase().to_string()];
                    let others = others.iter().filter(|_| !case).filter_map(|o| encode(o).map(bytes));
                    let mut all = vec![same];
                    all.extend(others);
                    all.sort();
                    all.dedup();
                    Some(format!("(?:{})", all.join("|")))
                })
                .collect()
        };
        let old = |e: &'static encoding_rs::Encoding| {
            move |s: &str| {
                let (data, _, failed) = e.encode(s);
                (!failed).then(|| data.into_owned())
            }
        };
        let mut all = vec![encoded(&|s| Some(s.as_bytes().to_vec())), encoded(&|s| Some(s.encode_utf16().flat_map(u16::to_le_bytes).collect()))];
        if !text.is_ascii() {
            all.extend([encoding_rs::WINDOWS_1251, encoding_rs::WINDOWS_1252, encoding_rs::IBM866].map(|e| encoded(&old(e))));
        }
        let all: Vec<String> = all.into_iter().flatten().collect();
        (!text.is_empty()).then(|| regex::bytes::RegexBuilder::new(&all.join("|")).unicode(false).build().ok().map(Sought)).flatten()
    }

    /// The places in some bytes.
    pub fn all<'a>(&'a self, data: &'a [u8]) -> impl Iterator<Item = Range<usize>> + 'a {
        self.0.find_iter(data).map(|m| m.range())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Text {
        Text::new(s.into())
    }

    fn view(a: &str, b: &str, ignore: Ignore) -> Vec<(Option<usize>, Option<usize>, bool)> {
        rows(&text(a), &text(b), &ignore).rows.iter().map(|p| (p.left, p.right, p.changed)).collect()
    }

    #[test]
    fn what_does_not_count() {
        let (a, b) = ("One  two\r\nx\n", "one two\nx");
        let all = Ignore { spaces: true, case: true, ends: true };
        assert_eq!(view(a, b, all), [(Some(0), Some(0), false), (Some(1), Some(1), false)]);
        for less in [Ignore { spaces: false, ..all }, Ignore { case: false, ..all }] {
            assert_eq!(view(a, b, less), [(Some(0), Some(0), true), (Some(1), Some(1), false)]);
        }
        // Both ends are different, that of the last line, too.
        assert_eq!(view(a, b, Ignore { ends: false, ..all }), [(Some(0), Some(0), true), (Some(1), Some(1), true)]);
        assert_eq!(view("", "", all), []);
    }

    #[test]
    fn blocks_and_their_lines() {
        let r = rows(&text("a\nb\nc\nd\n"), &text("a\nX\nY\nc\n"), &Ignore::default());
        assert_eq!(r.blocks, [1..3, 4..5]);
        assert_eq!((r.block(0), r.block(2), r.block(3), r.block(4)), (None, Some(0), None, Some(1)));
        assert_eq!((r.lines(&r.blocks[0]), r.lines(&r.blocks[1])), ((1..2, 1..3), (3..4, 4..4)));
    }

    /// Copying every block over makes both the same, whatever the ends are.
    #[test]
    fn blocks_are_copied() {
        let texts = ["", "a", "a\n", "a\r\nb\nc", "b\nc\n", "x\r\ny\r\nc\r\n", "a\nb\nz\nc\nq"];
        for a in texts {
            for b in texts {
                let (x, mut y) = (text(a), text(b));
                let mut undo = Vec::new();
                for _ in 0..20 {
                    let r = rows(&x, &y, &Ignore::default());
                    let Some(block) = r.blocks.first() else { break };
                    let (from, to) = r.lines(block);
                    let p = y.take(&to, &x, &from, "\n");
                    undo.push(y.patch(p));
                }
                assert_eq!(y.raw(), a, "{a:?} {b:?}");
                for p in undo.into_iter().rev() {
                    y.patch(p);
                }
                assert_eq!(y, text(b));
            }
        }
    }

    #[test]
    fn lines_are_typed() {
        let t = text("a\r\nb\nc");
        let typed = |place: Range<usize>, new: &str| {
            let mut t = t.clone();
            t.patch(t.retype(&place, new, "\r\n"));
            t.raw().to_string()
        };
        assert_eq!(t.shown(&(0..2)), "a\nb");
        assert_eq!(typed(0..2, "a\nb"), t.raw());
        assert_eq!(typed(1..2, "x"), "a\r\nx\nc");
        assert_eq!(typed(1..1, "x\ny"), "a\r\nx\r\ny\r\nb\nc");
        assert_eq!(typed(3..3, "x"), "a\r\nb\nc\r\nx\r\n");
        assert_eq!(typed(1..3, ""), "a\r\n");
        assert_eq!(typed(2..3, "x"), "a\r\nb\nx");
    }

    #[test]
    fn parts_of_lines() {
        let of = |a: &str, b: &str, i: Ignore| {
            let (l, r) = parts(a, b, &i);
            let cut = |s: &str, all: Vec<Range<usize>>| all.into_iter().map(|r| s[r].to_string()).collect::<Vec<_>>();
            (cut(a, l), cut(b, r))
        };
        let s = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(of("let x = 12;", "let xy = 12;", Ignore::default()), (s(&["x"]), s(&["xy"])));
        assert_eq!(of("Привет  мир", "привет мир!", Ignore { spaces: true, case: true, ends: false }), (s(&[]), s(&["!"])));
        let long = "ы".repeat(3000);
        assert_eq!(of(&format!("{long}1{long}"), &format!("{long}23{long}"), Ignore::default()), (s(&["1"]), s(&["23"])));
        assert_eq!(of(&long, &format!("{long}{long}"), Ignore::default()), (s(&[]), vec![long.clone()]));
    }

    fn files(a: &[u8], b: &[u8]) -> (tempfile::TempDir, Binary) {
        let d = tempfile::tempdir().unwrap();
        let (x, y) = (d.path().join("a"), d.path().join("b"));
        std::fs::write(&x, a).unwrap();
        std::fs::write(&y, b).unwrap();
        let both = Binary::open(&x, &y).unwrap();
        (d, both)
    }

    #[test]
    fn differences_byte_by_byte() {
        let go = AtomicBool::new(false);
        let a: Vec<u8> = (0..500_000u32).map(|i| (i % 251) as u8).collect();
        let mut b = a.clone();
        // In one row, in two rows next to each other, around the border of a portion.
        for i in [5, 7, 1600, 1616, 65535, 65536, 400_000] {
            b[i] ^= 1;
        }
        let forward = |f: &Binary| {
            let mut all = Vec::new();
            let mut at = if f.row(0).is_ok_and(|r| r.0 != r.1) { Some(0) } else { f.next(0, false, &go).unwrap() };
            while let Some(n) = at {
                all.push(n);
                at = f.next(n, false, &go).unwrap();
            }
            all
        };
        let backward = |f: &Binary| {
            let mut all = Vec::new();
            let mut at = f.next(f.rows(), true, &go).unwrap();
            while let Some(n) = at {
                all.insert(0, n);
                at = f.next(n, true, &go).unwrap();
            }
            all
        };
        let count = |f: &Binary| f.count(&AtomicU64::new(0), &go).unwrap();
        let (_d, f) = files(&a, &b);
        assert_eq!(forward(&f), [0, 100, 4095, 25000]);
        assert_eq!(backward(&f), forward(&f));
        assert_eq!(count(&f), (4, 7));
        // One of them goes on.
        b.extend([1; 1000]);
        let (_d, f) = files(&a, &b);
        assert_eq!(forward(&f), [0, 100, 4095, 25000, 31250]);
        assert_eq!((backward(&f), count(&f)), (forward(&f), (5, 1007)));
        let (_d, f) = files(&a, &a);
        assert_eq!((forward(&f), backward(&f), count(&f)), (vec![], vec![], (0, 0)));
        let (_d, f) = files(b"", b"abc");
        assert_eq!((f.next(1, true, &go).unwrap(), count(&f)), (Some(0), (1, 3)));
        go.store(true, Ordering::Relaxed);
        assert!(f.next(9, true, &go).is_ok() && files(&a, &b).1.next(0, false, &go).is_err());
    }

    #[test]
    fn bytes_are_found() {
        let go = AtomicBool::new(false);
        let mut a = vec![0u8; 3 << 20];
        let mut b = a.clone();
        // One place lies across two parts.
        let at = (1 << 20) - 3;
        a[at..at + 6].copy_from_slice(b"Needle");
        b[2_500_000..2_500_006].copy_from_slice(b"needle");
        let wide: Vec<u8> = "нить".encode_utf16().flat_map(u16::to_le_bytes).collect();
        b[100..100 + wide.len()].copy_from_slice(&wide);
        let (_d, f) = files(&a, &b);
        let find = |s: &Sought, from: u64, back: bool| f.find(s, from, back, &go).unwrap().map(|f| (f.right, f.bytes.start));
        let any = Sought::text("needle", false).unwrap();
        assert_eq!(find(&any, 0, false), Some((false, at as u64)));
        assert_eq!(find(&any, at as u64 + 1, false), Some((true, 2_500_000)));
        assert_eq!(find(&any, 2_500_001, false), None);
        assert_eq!(find(&any, 2_500_000, true), Some((false, at as u64)));
        assert_eq!(find(&Sought::text("needle", true).unwrap(), 0, false), Some((true, 2_500_000)));
        assert_eq!(find(&Sought::text("НИТЬ", false).unwrap(), 0, false), Some((true, 100)));
        assert_eq!(find(&Sought::hex("4E 65 ?? 64").unwrap(), 0, false), Some((false, at as u64)));
        assert!(Sought::text("", false).is_none() && Sought::hex("zz").is_err());
    }

    #[test]
    fn only_the_differences() {
        let text = |change: &[(usize, &str)]| {
            let line = |i: usize| change.iter().find(|c| c.0 == i).map_or(format!("line {i}"), |c| c.1.to_string());
            (1..=20).map(line).collect::<Vec<_>>().join("\n")
        };
        assert_eq!(differences("a\nb", "a\nb"), "");
        let got = differences(&text(&[]), &text(&[(1, "first"), (4, "near"), (12, "far")]));
        let want = "     1 -line 1\n     1 +first\n     2  line 2\n     3  line 3\n     4 -line 4\n     4 +near\n     5  line 5\n     6  line 6\n        …\n    10  line 10\n    11  line 11\n    12 -line 12\n    12 +far\n    13  line 13\n    14  line 14\n        …\n";
        assert_eq!(got, want);
        assert_eq!(differences("a", "a\nb"), "     1  a\n     2 +b\n");
        assert!(differences(&text(&[]), &text(&[(20, "x")])).starts_with("        …\n    18  line 18\n"));
    }

    #[test]
    fn text_rows() {
        let rows = diff("a\nb\nc\nd", "a\nX\nc\nd\ne");
        let marks: Vec<bool> = rows.iter().map(|r| r.changed).collect();
        assert_eq!(marks, [false, true, false, false, true]);
        assert_eq!(rows[1].right, Some((2, "X".into())));
        assert_eq!(rows[4].left, None);
    }
}
