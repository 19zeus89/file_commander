//! Built-in viewer (F3): text of any size and hex.

use crate::app::App;
use crate::dialog::Dialog;
use crate::draw::{clip, key_bar, squeeze, width, Canvas};
use crate::theme::*;
use commander_core::lines::{search, Needle};
use commander_core::view::{FileView, ENCODINGS};
use commander_core::{format, fs, fsutil, ops, tr};
use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use unicode_width::UnicodeWidthChar;

pub struct Viewer {
    file: FileView,
    hex: bool,
    wrap: bool,
    /// First visible line (or hex row) and the part of it.
    top: usize,
    part: usize,
    left: usize,
    rows: usize,
    columns: usize,
    needle: String,
    found: Option<usize>,
    /// What is told instead of the name of the file until the next key.
    status: String,
    series: Series,
    /// Goes last, when the file is closed.
    _temporary: Option<Temporary>,
}

/// The files that follow one another, and how far those that have been left were
/// scrolled.
#[derive(Default)]
pub struct Series {
    pub files: Vec<PathBuf>,
    pub at: usize,
    places: HashMap<usize, (usize, usize)>,
}

impl Series {
    pub fn new(files: Vec<PathBuf>, at: usize) -> Series {
        Series { files, at, places: HashMap::new() }
    }
}

/// A folder that is only needed as long as something in it is shown.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Breaks a line into pieces of the given width; tabs become spaces.
pub fn fold(line: &str, space: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut used = 0;
    let mut push = |c: char, w: usize, cur: &mut String, used: &mut usize| {
        if *used + w > space.max(1) {
            out.push(std::mem::take(cur));
            *used = 0;
        }
        cur.push(c);
        *used += w;
    };
    let mut column = 0;
    for c in line.chars() {
        if c == '\t' {
            for _ in 0..8 - column % 8 {
                push(' ', 1, &mut cur, &mut used);
            }
            column += 8 - column % 8;
        } else {
            let w = c.width().unwrap_or(0);
            push(c, w, &mut cur, &mut used);
            column += w;
        }
    }
    out.push(cur);
    out
}

impl Viewer {
    pub fn new(file: FileView) -> Viewer {
        Viewer {
            // Intel HEX is a text about the bytes of a memory.
            hex: file.binary || file.memory.is_some(),
            file,
            wrap: true,
            top: 0,
            part: 0,
            left: 0,
            rows: 1,
            columns: 80,
            needle: String::new(),
            found: None,
            status: String::new(),
            series: Series::default(),
            _temporary: None,
        }
    }

    pub fn one_of(self, series: Series) -> Viewer {
        Viewer { series, ..self }
    }

    /// Shows the file before or behind this one.
    fn step(&mut self, forward: bool) {
        let at = self.series.at;
        let to = if forward { Some(at + 1).filter(|i| *i < self.series.files.len()) } else { at.checked_sub(1) };
        let Some(to) = to else {
            self.status = tr(if forward { "This is the last file" } else { "This is the first file" });
            return;
        };
        let mut series = std::mem::take(&mut self.series);
        if self.file.path == series.files[at] {
            series.places.insert(at, (self.top, self.part));
        }
        series.at = to;
        let path = series.files[to].clone();
        match FileView::open(&path) {
            Ok(file) => {
                let mut new = Viewer::new(file);
                (new.wrap, new.rows, new.columns) = (self.wrap, self.rows, self.columns);
                new.needle = std::mem::take(&mut self.needle);
                (new.top, new.part) = series.places.get(&to).copied().unwrap_or_default();
                *self = new;
            }
            // The next step goes on from there.
            Err(e) => {
                let name = fs::show_name(path.file_name().unwrap_or_default());
                self.status = format!("{name}: {}", ops::describe(&e));
            }
        }
        self.series = series;
    }

    /// Shows a text that is in no file.
    pub fn text(name: &str, text: &str) -> io::Result<Viewer> {
        let dir = Temporary(fsutil::temp_dir()?);
        let file = dir.0.join(name);
        std::fs::write(&file, text)?;
        Ok(Viewer { hex: false, _temporary: Some(dir), ..Viewer::new(FileView::open(&file)?) })
    }

    pub fn is_ready(&self) -> bool {
        self.file.is_indexed()
    }

    fn count(&self) -> usize {
        if self.hex { self.file.hex_count() } else { self.file.line_count() }
    }

    fn parts(&self, line: usize) -> usize {
        if self.hex || !self.wrap { 1 } else { fold(&self.file.line(line), self.columns).len() }
    }

    pub fn scroll(&mut self, by: isize) {
        if by > 0 {
            for _ in 0..by {
                if self.part + 1 < self.parts(self.top) {
                    self.part += 1;
                } else if self.top + 1 < self.count() {
                    self.top += 1;
                    self.part = 0;
                } else {
                    break;
                }
            }
            self.stay_inside();
        } else {
            for _ in 0..-by {
                if self.part > 0 {
                    self.part -= 1;
                } else if self.top > 0 {
                    self.top -= 1;
                    self.part = self.parts(self.top) - 1;
                } else {
                    break;
                }
            }
        }
    }

    /// The last page stays full.
    fn stay_inside(&mut self) {
        let mut below = 0;
        let count = self.count();
        for i in self.top..count.min(self.top + self.rows) {
            below += self.parts(i);
        }
        if below.saturating_sub(self.part) < self.rows {
            self.end();
        }
    }

    fn end(&mut self) {
        let mut left = self.rows;
        let mut at = self.count();
        while at > 0 {
            at -= 1;
            let n = self.parts(at);
            if n >= left {
                self.top = at;
                self.part = n - left;
                return;
            }
            left -= n;
        }
        self.top = 0;
        self.part = 0;
    }

    fn find(&mut self, app: &mut App, back: bool) {
        let Some(needle) = Needle::new(&self.needle) else { return };
        if self.hex {
            self.hex = false;
            self.top = 0;
        }
        let from = match (self.found, back) {
            (None, _) => self.top,
            (Some(n), false) => n + 1,
            (Some(n), true) => n,
        };
        match search(&self.file, &needle, (from, 0), back, &AtomicBool::new(false)) {
            Some(hit) => {
                let n = hit.from.0;
                self.found = Some(n);
                self.top = n.saturating_sub(self.rows / 3);
                self.part = 0;
                self.stay_inside();
            }
            None => {
                let text = format!("{}: {}", tr("Not found"), self.needle);
                app.info(&tr("Search"), text);
            }
        }
    }

    /// Asks for something and passes the answer back to the viewer, which is
    /// the topmost page again by then.
    fn ask(app: &mut App, d: Dialog, done: impl FnOnce(&mut Viewer, &mut App, crate::dialog::Reply) + 'static) {
        d.accept(app, |app, r| {
            if let Some(crate::app::Page::View(mut v)) = app.pages.pop() {
                done(&mut v, app, r);
                app.pages.push(crate::app::Page::View(v));
            }
        });
    }

    pub fn key(&mut self, app: &mut App, _: &KeyEvent, name: &str) -> bool {
        let page = self.rows.saturating_sub(1).max(1) as isize;
        self.status.clear();
        match name {
            "Ctrl+F" | "Ctrl+Right" if self.series.files.len() > 1 => self.step(true),
            "Ctrl+B" | "Ctrl+Left" if self.series.files.len() > 1 => self.step(false),
            "Esc" | "F10" | "F3" | "Q" => return false,
            "Down" | "Enter" => self.scroll(1),
            "Up" => self.scroll(-1),
            "PgDn" | "Space" => self.scroll(page),
            "PgUp" | "Backspace" => self.scroll(-page),
            "Home" | "Ctrl+Home" | "G" => {
                self.top = 0;
                self.part = 0;
            }
            "End" | "Ctrl+End" | "Shift+G" => self.end(),
            "Left" => self.left = self.left.saturating_sub(8),
            "Right" if !self.wrap && !self.hex => self.left += 8,
            "F2" | "W" => {
                self.wrap = !self.wrap;
                self.left = 0;
                self.part = 0;
            }
            "F4" | "H" => {
                // Stay at about the same place of the file.
                let part = self.top as f64 / self.count().max(1) as f64;
                self.hex = !self.hex;
                self.top = (part * self.count() as f64) as usize;
                self.part = 0;
                self.left = 0;
            }
            "F6" => {
                let path = self.file.path.clone();
                app.edit(&path);
            }
            "F5" => {
                let d = Dialog::new(tr("Go to line"))
                    .text(&tr("Number"), "")
                    .buttons(&["OK", "Cancel"]);
                Self::ask(app, d, |v, _, r| {
                    if let Ok(n) = r.text(0).trim().parse::<usize>() {
                        v.top = n.saturating_sub(1).min(v.count().saturating_sub(1));
                        v.part = 0;
                    }
                });
            }
            "F7" | "/" | "Ctrl+F" => {
                let d = Dialog::new(tr("Search"))
                    .text(&tr("Text"), &self.needle)
                    .buttons(&["Find", "Cancel"]);
                Self::ask(app, d, |v, app, r| {
                    v.needle = r.text(0);
                    v.found = None;
                    v.find(app, false);
                });
            }
            "F8" | "E" => {
                let names: Vec<String> = ENCODINGS.iter().map(|s| s.to_string()).collect();
                let at = names.iter().position(|n| n == self.file.encoding()).unwrap_or(0);
                let d = Dialog::new(tr("Encoding")).list(names, at).buttons(&["OK", "Cancel"]);
                Self::ask(app, d, |v, _, r| {
                    v.file.set_encoding(ENCODINGS[r.index(0)]);
                    v.top = v.top.min(v.count().saturating_sub(1));
                });
            }
            "N" | "Shift+F7" => self.find(app, false),
            "Shift+N" => self.find(app, true),
            _ => {}
        }
        true
    }

    pub fn draw(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        let a = c.area();
        self.rows = (a.height as usize).saturating_sub(2).max(1);
        self.columns = a.width as usize;
        c.fill(a, VIEW);
        c.fill(Rect { height: 1, ..a }, VIEW_BAR);
        let count = self.count();
        let more = if self.file.is_indexed() { "" } else { "+" };
        let percent = if count <= self.rows { 100 } else { (self.top + self.rows).min(count) * 100 / count };
        let right = format!(
            "{}  {}/{count}{more}  {} {}  {percent}%",
            self.file.encoding(),
            self.top + 1,
            format::grouped(self.file.size),
            tr("bytes")
        );
        let space = (a.width as usize).saturating_sub(width(&right) + 4);
        let mut name = if self.status.is_empty() { fs::show(&self.file.path) } else { self.status.clone() };
        if self.series.files.len() > 1 {
            name = format!("[{}/{}] {name}", self.series.at + 1, self.series.files.len());
        }
        c.text(1, 0, &squeeze(&name, space), VIEW_BAR);
        c.text(a.width.saturating_sub(width(&right) as u16 + 1), 0, &right, VIEW_BAR);

        let mut y = 1;
        let bottom = a.height - 1;
        let needle = self.needle.to_lowercase();
        let look = self.file.hex_look(1, true);
        let mut line = self.top;
        while y < bottom && line < count {
            let pieces = if self.hex {
                vec![self.file.hex_row(line, &look)]
            } else if self.wrap {
                fold(&self.file.line(line), self.columns)
            } else {
                let whole = fold(&self.file.line(line), usize::MAX).remove(0);
                vec![whole.chars().skip(self.left).collect()]
            };
            let skip = if line == self.top { self.part.min(pieces.len() - 1) } else { 0 };
            for p in pieces.iter().skip(skip) {
                if y >= bottom {
                    break;
                }
                c.text(0, y, &clip(p, self.columns), VIEW);
                if self.found == Some(line) && !needle.is_empty() {
                    highlight(c, y, p, &needle);
                }
                y += 1;
            }
            line += 1;
        }
        let keys = [
            "",
            if self.wrap { "Unwrap" } else { "Wrap" },
            "Close",
            if self.hex { "Text" } else { "Hex" },
            "Line",
            "Edit",
            "Search",
            "Encoding",
            "",
            "Close",
        ];
        key_bar(c, a.height - 1, &keys);
        None
    }
}

fn highlight(c: &mut Canvas, y: u16, line: &str, needle: &str) {
    let chars: Vec<char> = line.chars().collect();
    let want: Vec<char> = needle.chars().collect();
    let same = |a: char, b: char| a.to_lowercase().eq(b.to_lowercase());
    let mut x = 0;
    let mut i = 0;
    while i < chars.len() {
        let hit = chars[i..].len() >= want.len()
            && chars[i..].iter().zip(&want).all(|(a, b)| same(*a, *b));
        if hit {
            let s: String = chars[i..i + want.len()].iter().collect();
            c.text(x, y, &s, FOUND);
            x += width(&s) as u16;
            i += want.len();
        } else {
            x += chars[i].width().unwrap_or(0) as u16;
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding() {
        assert_eq!(fold("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(fold("a\tb", 80), ["a       b"]);
        assert_eq!(fold("", 4), [""]);
        assert_eq!(fold("日本語", 4), ["日本", "語"]);
    }

    #[test]
    fn scrolling_stops_at_the_ends() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.txt");
        let text: Vec<String> = (1..=100).map(|i| format!("line {i}")).collect();
        std::fs::write(&p, text.join("\n")).unwrap();
        let mut v = Viewer::new(FileView::open(&p).unwrap());
        v.rows = 10;
        v.scroll(1000);
        assert_eq!(v.top, 90);
        v.scroll(-3);
        assert_eq!(v.top, 87);
        v.scroll(-1000);
        assert_eq!((v.top, v.part), (0, 0));
        // A line longer than the window is scrolled by its parts.
        std::fs::write(&p, "x".repeat(1000)).unwrap();
        let mut v = Viewer::new(FileView::open(&p).unwrap());
        (v.rows, v.columns) = (5, 20);
        v.scroll(7);
        assert_eq!((v.top, v.part), (0, 7));
        v.scroll(1000);
        assert_eq!((v.top, v.part), (0, 45));
    }
}
