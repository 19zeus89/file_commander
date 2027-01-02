//! Built-in editor (F4).

use crate::app::{App, Page};
use crate::dialog::Dialog;
use crate::draw::{clip, key_bar, squeeze, width, Canvas};
use crate::keys;
use crate::theme::*;
use crate::viewer::Viewer;
use commander_core::view::{changed, unfit, TextDoc, Unfit};
use commander_core::{clip as clipboard, compare, fs, ops, tr};
use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use std::io;
use std::path::{Path, PathBuf};
use unicode_width::UnicodeWidthChar;

/// Line and character.
type Pos = (usize, usize);

const KEYS: [&str; 10] =
    ["", "Save", "Mark", "Replace", "Copy", "Move", "Search", "Delete", "", "Close"];

#[derive(Clone)]
struct State {
    lines: Vec<Vec<char>>,
    at: Pos,
}

pub struct Editor {
    path: PathBuf,
    doc: TextDoc,
    lines: Vec<Vec<char>>,
    at: Pos,
    /// Column that Up and Down try to keep.
    goal: usize,
    mark: Option<Pos>,
    /// The mark was started by F3 and not by Shift.
    sticky: bool,
    top: usize,
    left: usize,
    rows: usize,
    undo: Vec<State>,
    redo: Vec<State>,
    /// Consecutive typing is undone at once.
    typing: bool,
    dirty: bool,
    /// The text of `doc` could not be written, so it is not the one of the file.
    unsaved: bool,
    needle: String,
    status: String,
    insert: bool,
    /// Is to be shown over the editor.
    above: Option<Viewer>,
}

impl Editor {
    fn with(path: &Path, doc: TextDoc) -> Editor {
        Editor {
            path: path.to_path_buf(),
            lines: split(&doc.text),
            doc,
            at: (0, 0),
            goal: 0,
            mark: None,
            sticky: false,
            top: 0,
            left: 0,
            rows: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            dirty: false,
            unsaved: false,
            needle: String::new(),
            status: String::new(),
            insert: true,
            above: None,
        }
    }

    pub fn open(path: &Path) -> io::Result<Editor> {
        let doc = TextDoc::load(path, None)?;
        let mut e = Self::with(path, doc);
        if e.doc.lossy {
            e.status =
                tr("This is not a text file, or its encoding is wrong. Saving would damage it.");
        }
        Ok(e)
    }

    pub fn empty(path: &Path) -> Editor {
        Self::with(path, TextDoc::empty())
    }

    fn text(&self) -> String {
        let lines: Vec<String> = self.lines.iter().map(|l| l.iter().collect()).collect();
        lines.join("\n")
    }

    fn remember(&mut self) {
        self.undo.push(State { lines: self.lines.clone(), at: self.at });
        // Copies of a large text take memory.
        let size: usize = self.lines.iter().map(|l| l.len() + 6).sum();
        let keep = (50_000_000 / size.max(1)).clamp(5, 1000);
        if self.undo.len() > keep {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.dirty = true;
    }

    fn change(&mut self) {
        self.typing = false;
        self.remember();
    }

    fn restore(&mut self, forward: bool) {
        self.typing = false;
        let from = if forward { &mut self.redo } else { &mut self.undo };
        let Some(s) = from.pop() else { return };
        let now = State { lines: std::mem::replace(&mut self.lines, s.lines), at: self.at };
        self.at = s.at;
        self.mark = None;
        if forward { self.undo.push(now) } else { self.redo.push(now) }
        self.dirty = !self.is_as_saved();
    }

    /// What has been undone or typed back need not be saved.
    fn is_as_saved(&self) -> bool {
        let mut file = self.doc.text.split('\n');
        let same = |l: &Vec<char>| file.next().is_some_and(|f| f.chars().eq(l.iter().copied()));
        !self.unsaved && self.lines.iter().all(same) && file.next().is_none()
    }

    fn range(&self) -> Option<(Pos, Pos)> {
        let m = self.mark?;
        (m != self.at).then(|| (m.min(self.at), m.max(self.at)))
    }

    fn copy(&self, a: Pos, b: Pos) -> String {
        let part = |i: usize| {
            let l = &self.lines[i];
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == b.0 { b.1 } else { l.len() };
            l[from..to].iter().collect::<String>()
        };
        (a.0..=b.0).map(part).collect::<Vec<_>>().join("\n")
    }

    fn cut(&mut self, a: Pos, b: Pos) {
        let end: Vec<char> = self.lines[b.0][b.1..].to_vec();
        self.lines[a.0].truncate(a.1);
        self.lines[a.0].extend(end);
        self.lines.drain(a.0 + 1..=b.0);
        self.at = a;
        self.mark = None;
        self.sticky = false;
    }

    fn put(&mut self, text: &str) {
        let mut new = split(&text.replace("\r\n", "\n").replace('\r', "\n"));
        let end = self.lines[self.at.0].split_off(self.at.1);
        let last = new.len() - 1;
        let column = if last == 0 { self.at.1 + new[0].len() } else { new[last].len() };
        new[last].extend(end);
        let mut rest = new.into_iter();
        self.lines[self.at.0].extend(rest.next().expect("never empty"));
        let at = self.at.0 + 1;
        self.lines.splice(at..at, rest);
        self.at = (self.at.0 + last, column);
    }

    pub fn paste(&mut self, text: &str) {
        self.change();
        if let Some((a, b)) = self.range() {
            self.cut(a, b);
        }
        self.put(text);
        self.keep_goal();
    }

    fn keep_goal(&mut self) {
        self.goal = columns(&self.lines[self.at.0], self.at.1);
    }

    fn vertical(&mut self, by: isize) {
        let line = self.at.0.saturating_add_signed(by).min(self.lines.len() - 1);
        self.at = (line, at_column(&self.lines[line], self.goal));
    }

    pub fn scroll(&mut self, by: isize) {
        self.vertical(by);
    }

    pub fn click(&mut self, x: u16, y: u16) {
        let line = self.top + (y as usize).saturating_sub(1);
        if y > 0 && line < self.lines.len() {
            self.at = (line, at_column(&self.lines[line], x as usize + self.left));
            self.mark = None;
            self.keep_goal();
        }
    }

    /// Returns whether everything is in the file. If there is a foreign version, the
    /// user is asked, and `closing` tells what happens after the answer.
    fn save(&mut self, app: &mut App, closing: bool) -> bool {
        if self.doc.lossy {
            self.status = tr("Saving would damage this file");
            return false;
        }
        self.doc.text = self.text();
        self.unsaved = true;
        let res = self.doc.save(&self.path);
        if let Some(c) = res.as_ref().err().and_then(changed) {
            self.ask_about_versions(app, &c.to_string(), c.gone, closing);
            return false;
        }
        if let Some(u) = res.as_ref().err().and_then(unfit) {
            self.ask_about_encoding(app, u, closing);
            return false;
        }
        self.saved(res)
    }

    fn saved(&mut self, res: io::Result<()>) -> bool {
        self.status = match &res {
            Ok(()) => tr("Saved"),
            Err(e) => ops::describe(e),
        };
        self.unsaved = res.is_err();
        self.dirty &= res.is_err();
        res.is_ok()
    }

    /// Offers the encodings that have all the letters.
    fn ask_about_encoding(&mut self, app: &mut App, u: &Unfit, closing: bool) {
        let others = u.others.clone();
        let names = others.iter().map(|o| o.to_string()).collect();
        let d = Dialog::new(tr("Encoding"))
            .message(format!("{u}. {}", tr("Nothing has been saved. Another encoding has them:")))
            .list(names, 0)
            .buttons(&["Save", "Cancel"]);
        Self::ask(app, d, move |e, r| {
            let Some(name) = others.get(r.index(0)).filter(|_| r.button == 0) else { return true };
            e.doc.recode(name);
            let res = e.doc.save(&e.path);
            !(e.saved(res) && closing)
        });
    }

    fn ask_about_versions(&mut self, app: &mut App, what: &str, gone: bool, closing: bool) {
        let names: &[&str] = if gone {
            &["Create the file again", "Save as a copy", "Cancel"]
        } else {
            &["Compare", "Save as a copy", "Read again", "Overwrite", "Cancel"]
        };
        let own = tr("Your version is only in the editor yet. Nothing has been saved.");
        let d = Dialog::new(tr("There are two versions of the file"))
            .message(format!("{}\n{what}.\n\n{own}", fs::show(&self.path)))
            .buttons(names);
        Self::ask(app, d, move |e, r| {
            e.doc.text = e.text();
            e.unsaved = true;
            match names[r.button.min(names.len() - 1)] {
                "Overwrite" | "Create the file again" => {
                    let res = e.doc.overwrite(&e.path);
                    !(e.saved(res) && closing)
                }
                "Save as a copy" => {
                    let copy = ops::free_name(&e.path);
                    let res = e.doc.save_new(&copy);
                    if !e.saved(res) {
                        return true;
                    }
                    // From now on the copy is what is edited.
                    e.status = format!("{}: {}", tr("Saved as"), fs::show_name(copy.file_name().unwrap_or_default()));
                    e.path = copy;
                    !closing
                }
                "Read again" => {
                    match TextDoc::load(&e.path, Some(e.doc.encoding)) {
                        Ok(doc) => e.replace(doc),
                        Err(err) => e.status = ops::describe(&err),
                    }
                    true
                }
                "Compare" => {
                    e.compare();
                    true
                }
                _ => true,
            }
        });
    }

    /// The version of the file comes into the editor. The own one can be brought back.
    fn replace(&mut self, doc: TextDoc) {
        self.change();
        self.lines = split(&doc.text);
        self.doc = doc;
        self.mark = None;
        self.at.0 = self.at.0.min(self.lines.len() - 1);
        self.at.1 = self.at.1.min(self.lines[self.at.0].len());
        self.keep_goal();
        (self.dirty, self.unsaved) = (false, false);
        self.status = tr("Read again, Ctrl+Z brings your version back");
    }

    fn compare(&mut self) {
        let view = TextDoc::load(&self.path, Some(self.doc.encoding)).and_then(|there| {
            let head = format!("- {}\n+ {}\n\n", tr("In the file"), tr("In the editor"));
            Viewer::text("differences.txt", &(head + &compare::differences(&there.text, &self.text())))
        });
        match view {
            Ok(v) => {
                self.above = Some(v);
                self.status = tr("Save again to choose what to do");
            }
            Err(e) => self.status = ops::describe(&e),
        }
    }

    fn find(&mut self) -> bool {
        let want: Vec<char> = self.needle.to_lowercase().chars().collect();
        if want.is_empty() {
            return false;
        }
        let n = self.lines.len();
        for k in 0..=n {
            let i = (self.at.0 + k) % n;
            let low: Vec<char> =
                self.lines[i].iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
            let from = if k == 0 { self.at.1 } else { 0 };
            let hit = (from..low.len().saturating_sub(want.len() - 1))
                .find(|&p| low[p..p + want.len()] == want[..]);
            if let Some(p) = hit {
                self.mark = Some((i, p));
                self.at = (i, p + want.len());
                self.keep_goal();
                return true;
            }
        }
        self.status = format!("{}: {}", tr("Not found"), self.needle);
        false
    }

    /// The editor is the topmost page again when the answer comes.
    fn ask(
        app: &mut App,
        d: Dialog,
        done: impl FnOnce(&mut Editor, crate::dialog::Reply) -> bool + 'static,
    ) {
        d.show(app, |app, r| {
            if let Some(Page::Edit(mut e)) = app.pages.pop() {
                if done(&mut e, r) {
                    let above = e.above.take();
                    app.pages.push(Page::Edit(e));
                    app.pages.extend(above.map(Page::View));
                } else {
                    app.refresh(0);
                    app.refresh(1);
                }
            }
        });
    }

    /// Returns whether the editor stays open.
    pub fn key(&mut self, app: &mut App, k: &KeyEvent, name: &str) -> bool {
        self.status.clear();
        // Shift with a movement selects.
        let plain = name.replace("Shift+", "");
        let moves = matches!(
            plain.as_str(),
            "Up" | "Down" | "Left" | "Right" | "Home" | "End" | "PgUp" | "PgDn" | "Ctrl+Home"
                | "Ctrl+End" | "Ctrl+Left" | "Ctrl+Right"
        );
        if moves {
            let shift = plain != name;
            if shift && self.mark.is_none() {
                self.mark = Some(self.at);
                self.sticky = false;
            } else if !shift && !self.sticky {
                self.mark = None;
            }
            self.typing = false;
            self.travel(&plain);
            return true;
        }
        match name {
            "Esc" | "F10" => {
                if !self.dirty || self.is_as_saved() {
                    app.refresh(0);
                    app.refresh(1);
                    return false;
                }
                let d = Dialog::new(tr("Edit"))
                    .message(tr("The file has unsaved changes."))
                    .buttons(&["Save", "Discard", "Cancel"]);
                // Saving may have a question of its own, so the editor stays until then.
                d.show(app, |app, r| {
                    let Some(Page::Edit(mut e)) = app.pages.pop() else { return };
                    let stays = match r.button {
                        0 => !e.save(app, true),
                        1 => false,
                        _ => true,
                    };
                    if stays {
                        app.pages.push(Page::Edit(e));
                    } else {
                        app.refresh(0);
                        app.refresh(1);
                    }
                });
            }
            "F2" | "Ctrl+S" => {
                self.save(app, false);
            }
            "F3" => {
                self.sticky = !self.sticky || self.mark.is_none();
                if self.sticky {
                    self.mark = Some(self.at);
                }
            }
            "F4" => {
                let d = Dialog::new(tr("Replace"))
                    .text(&tr("Find"), &self.needle)
                    .text(&tr("Replace with"), "")
                    .buttons(&["Replace all", "Cancel"]);
                Self::ask(app, d, |e, r| {
                    if r.button == 0 && !r.text(0).is_empty() {
                        e.needle = r.text(0);
                        e.replace_all(&r.text(1));
                    }
                    true
                });
            }
            "F5" => {
                if let Some((a, b)) = self.range() {
                    let text = self.copy(a, b);
                    self.change();
                    self.mark = None;
                    self.sticky = false;
                    self.put(&text);
                }
            }
            "F6" => {
                // Moves the block to the cursor: cut it, go there and press F6 again.
                if let Some((a, b)) = self.range() {
                    let _ = clipboard::set_text(&self.copy(a, b));
                    self.change();
                    self.cut(a, b);
                    self.status = tr("The block is in the clipboard, Ctrl+V puts it back");
                }
            }
            "F7" | "Ctrl+F" => {
                let d = Dialog::new(tr("Search"))
                    .text(&tr("Text"), &self.needle)
                    .buttons(&["Find", "Cancel"]);
                Self::ask(app, d, |e, r| {
                    if r.button == 0 {
                        e.needle = r.text(0);
                        e.find();
                    }
                    true
                });
            }
            "Shift+F7" | "Ctrl+G" => {
                self.find();
            }
            "F8" | "Ctrl+Y" => {
                self.change();
                match self.range() {
                    Some((a, b)) => self.cut(a, b),
                    None if self.lines.len() > 1 => {
                        self.lines.remove(self.at.0);
                        let line = self.at.0.min(self.lines.len() - 1);
                        self.at = (line, 0);
                    }
                    None => {
                        self.lines[0].clear();
                        self.at = (0, 0);
                    }
                }
            }
            "Ctrl+Z" | "Ctrl+U" => self.restore(false),
            "Ctrl+Shift+Z" | "Alt+Z" | "Ctrl+R" => self.restore(true),
            "Ctrl+A" => {
                self.mark = Some((0, 0));
                let last = self.lines.len() - 1;
                self.at = (last, self.lines[last].len());
            }
            "Ctrl+C" | "Ctrl+Ins" | "Ctrl+X" | "Shift+Del" => {
                if let Some((a, b)) = self.range() {
                    if let Err(e) = clipboard::set_text(&self.copy(a, b)) {
                        self.status = commander_core::ops::describe(&e);
                    } else if matches!(name, "Ctrl+X" | "Shift+Del") {
                        self.change();
                        self.cut(a, b);
                    }
                }
            }
            "Ctrl+V" | "Shift+Ins" => {
                if let Some(text) = clipboard::text() {
                    self.paste(&text);
                }
            }
            "Ins" => self.insert = !self.insert,
            "Enter" => {
                self.change();
                if let Some((a, b)) = self.range() {
                    self.cut(a, b);
                }
                // The new line keeps the indent.
                let line = &self.lines[self.at.0];
                let indent: String = line[..self.at.1]
                    .iter()
                    .take_while(|c| **c == ' ' || **c == '\t')
                    .collect();
                self.put(&format!("\n{indent}"));
            }
            "Tab" => self.type_text("\t"),
            "Backspace" | "Del" => {
                if let Some((a, b)) = self.range() {
                    self.change();
                    self.cut(a, b);
                } else {
                    let (line, col) = self.at;
                    let pair = if name == "Del" {
                        let end = self.lines[line].len();
                        match (col < end, line + 1 < self.lines.len()) {
                            (true, _) => Some((self.at, (line, col + 1))),
                            (_, true) => Some((self.at, (line + 1, 0))),
                            _ => None,
                        }
                    } else if col > 0 {
                        Some(((line, col - 1), self.at))
                    } else if line > 0 {
                        Some(((line - 1, self.lines[line - 1].len()), self.at))
                    } else {
                        None
                    };
                    if let Some((a, b)) = pair {
                        self.change();
                        self.cut(a, b);
                    }
                }
            }
            _ => {
                if let Some(c) = keys::typed(k) {
                    self.type_text(c.encode_utf8(&mut [0; 4]));
                }
            }
        }
        self.keep_goal();
        true
    }

    fn type_text(&mut self, text: &str) {
        if !self.typing || self.range().is_some() {
            self.remember();
            self.typing = true;
        }
        if let Some((a, b)) = self.range() {
            self.cut(a, b);
        }
        self.mark = None;
        let (line, col) = self.at;
        if !self.insert && col < self.lines[line].len() {
            self.lines[line].remove(col);
        }
        self.put(text);
    }

    fn travel(&mut self, name: &str) {
        let page = self.rows.saturating_sub(1).max(1) as isize;
        let (line, col) = self.at;
        let len = self.lines[line].len();
        match name {
            "Up" => return self.vertical(-1),
            "Down" => return self.vertical(1),
            "PgUp" => return self.vertical(-page),
            "PgDn" => return self.vertical(page),
            "Left" if col > 0 => self.at.1 -= 1,
            "Left" if line > 0 => self.at = (line - 1, self.lines[line - 1].len()),
            "Right" if col < len => self.at.1 += 1,
            "Right" if line + 1 < self.lines.len() => self.at = (line + 1, 0),
            "Home" => self.at.1 = 0,
            "End" => self.at.1 = len,
            "Ctrl+Home" => self.at = (0, 0),
            "Ctrl+End" => {
                let last = self.lines.len() - 1;
                self.at = (last, self.lines[last].len());
            }
            "Ctrl+Left" => {
                let l = &self.lines[line];
                let mut i = col;
                while i > 0 && !l[i - 1].is_alphanumeric() {
                    i -= 1;
                }
                while i > 0 && l[i - 1].is_alphanumeric() {
                    i -= 1;
                }
                self.at.1 = i;
            }
            "Ctrl+Right" => {
                let l = &self.lines[line];
                let mut i = col;
                while i < len && l[i].is_alphanumeric() {
                    i += 1;
                }
                while i < len && !l[i].is_alphanumeric() {
                    i += 1;
                }
                self.at.1 = i;
            }
            _ => {}
        }
        self.keep_goal();
    }

    fn replace_all(&mut self, with: &str) {
        self.change();
        self.at = (0, 0);
        let mut count = 0;
        loop {
            let before = self.at;
            if !self.find() || self.at < before {
                break;
            }
            let Some((a, b)) = self.range() else { break };
            self.cut(a, b);
            self.put(with);
            count += 1;
        }
        self.mark = None;
        self.status = format!("{}: {count}", tr("Replaced"));
    }

    pub fn draw(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        let a = c.area();
        self.rows = (a.height as usize).saturating_sub(2).max(1);
        let space = a.width as usize;
        let column = columns(&self.lines[self.at.0], self.at.1);
        if self.at.0 < self.top {
            self.top = self.at.0;
        }
        if self.at.0 >= self.top + self.rows {
            self.top = self.at.0 + 1 - self.rows;
        }
        if column < self.left {
            self.left = column.saturating_sub(8);
        }
        if column >= self.left + space {
            self.left = column + 8 - space.min(column + 8);
        }
        c.fill(a, VIEW);
        c.fill(Rect { height: 1, ..a }, VIEW_BAR);
        let right = format!(
            "{} {}  {}:{}  {}",
            self.doc.encoding,
            self.doc.ends(),
            self.at.0 + 1,
            column + 1,
            tr(if self.insert { "Insert" } else { "Overwrite" })
        );
        let name = if self.status.is_empty() {
            format!("{}{}", if self.dirty { "* " } else { "" }, fs::show(&self.path))
        } else {
            self.status.clone()
        };
        c.text(1, 0, &squeeze(&name, space.saturating_sub(width(&right) + 4)), VIEW_BAR);
        c.text(a.width.saturating_sub(width(&right) as u16 + 1), 0, &right, VIEW_BAR);

        let marked = self.range();
        for r in 0..self.rows {
            let i = self.top + r;
            let Some(line) = self.lines.get(i) else { break };
            let y = 1 + r as u16;
            let mut x = 0;
            for (n, ch) in line.iter().enumerate() {
                let w = advance(x, *ch);
                if x + w > self.left + space {
                    break;
                }
                if x >= self.left {
                    let on = marked.is_some_and(|(a, b)| (i, n) >= a && (i, n) < b);
                    let s = if *ch == '\t' { " ".repeat(w) } else { ch.to_string() };
                    let style = if on { SELECTION } else { VIEW };
                    c.text((x - self.left) as u16, y, &clip(&s, space), style);
                }
                x += w;
            }
        }
        key_bar(c, a.height - 1, &KEYS);
        Some(((column - self.left) as u16, 1 + (self.at.0 - self.top) as u16))
    }
}

fn split(text: &str) -> Vec<Vec<char>> {
    text.split('\n').map(|l| l.chars().collect()).collect()
}

fn advance(column: usize, c: char) -> usize {
    if c == '\t' { 8 - column % 8 } else { c.width().unwrap_or(0) }
}

/// Screen column of a character.
fn columns(line: &[char], at: usize) -> usize {
    line[..at].iter().fold(0, |x, c| x + advance(x, *c))
}

/// Character at a screen column.
fn at_column(line: &[char], column: usize) -> usize {
    let mut x = 0;
    for (i, c) in line.iter().enumerate() {
        x += advance(x, *c);
        if x > column {
            return i;
        }
    }
    line.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> Editor {
        let mut doc = TextDoc::empty();
        doc.text = text.into();
        Editor::with(Path::new("x"), doc)
    }

    #[test]
    fn editing_blocks() {
        let mut e = editor("one\ntwo\nthree");
        e.mark = Some((0, 1));
        e.at = (2, 2);
        let (a, b) = e.range().unwrap();
        assert_eq!(e.copy(a, b), "ne\ntwo\nth");
        e.change();
        e.cut(a, b);
        assert_eq!(e.text(), "oree");
        e.put("X\nY\nZ");
        assert_eq!(e.text(), "oX\nY\nZree");
        assert_eq!(e.at, (2, 1));
        e.restore(false);
        assert_eq!(e.text(), "one\ntwo\nthree");
        e.restore(true);
        assert_eq!(e.text(), "oX\nY\nZree");
    }

    #[test]
    fn typing_is_undone_at_once() {
        let mut e = editor("");
        for c in ["a", "b", "c"] {
            e.type_text(c);
        }
        assert_eq!(e.text(), "abc");
        e.restore(false);
        assert_eq!(e.text(), "");
    }

    #[test]
    fn undone_changes_need_no_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "original").unwrap();
        let mut e = Editor::open(&path).unwrap();
        assert!(!e.dirty && e.is_as_saved());
        e.type_text("x");
        assert!(e.dirty && !e.is_as_saved());
        e.restore(false);
        assert!(!e.dirty);
        e.restore(true);
        assert!(e.dirty);
        // From now on the other text is the one of the file.
        e.doc.text = e.text();
        let res = e.doc.save(&path);
        assert!(e.saved(res) && !e.dirty && e.is_as_saved());
        e.restore(false);
        assert!(e.dirty && e.text() == "original");
        // A text that could not be written is not the one of the file.
        e.doc.text = e.text();
        e.saved(Err(io::Error::other("no")));
        assert!(e.dirty && !e.is_as_saved());
    }

    #[test]
    fn replacing_ends() {
        let mut e = editor("a b a\nA");
        e.needle = "a".into();
        e.replace_all("aa");
        assert_eq!(e.text(), "aa b aa\naa");
        let mut e = editor("nothing");
        e.needle = "zzz".into();
        e.replace_all("");
        assert_eq!(e.text(), "nothing");
    }

    #[test]
    fn tabs_and_columns() {
        let line: Vec<char> = "a\tb".chars().collect();
        assert_eq!(columns(&line, 2), 8);
        assert_eq!(at_column(&line, 5), 1);
        assert_eq!(at_column(&line, 8), 2);
        assert_eq!(at_column(&line, 99), 3);
    }
}
