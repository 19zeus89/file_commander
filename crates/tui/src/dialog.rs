//! Dialogs of the console version.

use crate::app::App;
use crate::draw::{clip, width, Canvas};
use crate::keys;
use crate::theme::*;
use commander_core::drives::has_letter;
use commander_core::keyboard::starts_with;
use commander_core::tr;
use crossterm::event::KeyEvent;
use ratatui::layout::Rect;

pub type Done = Box<dyn FnOnce(&mut App, Reply)>;

/// One line of text with a cursor, used by dialogs and the command line.
#[derive(Clone, Default)]
pub struct Line {
    pub text: Vec<char>,
    pub at: usize,
    /// The next typed character replaces everything.
    pub fresh: bool,
}

impl Line {
    pub fn new(s: &str) -> Line {
        let text: Vec<char> = s.chars().collect();
        Line { at: text.len(), text, fresh: true }
    }

    pub fn string(&self) -> String {
        self.text.iter().collect()
    }

    pub fn insert(&mut self, s: &str) {
        if std::mem::take(&mut self.fresh) {
            self.text.clear();
            self.at = 0;
        }
        for c in s.chars().filter(|c| !c.is_control()) {
            self.text.insert(self.at, c);
            self.at += 1;
        }
    }

    /// Returns whether the key was used.
    pub fn key(&mut self, e: &KeyEvent) -> bool {
        if let Some(c) = keys::typed(e) {
            self.insert(&c.to_string());
            return true;
        }
        let word_left = |s: &Line| {
            let mut i = s.at;
            while i > 0 && !s.text[i - 1].is_alphanumeric() {
                i -= 1;
            }
            while i > 0 && s.text[i - 1].is_alphanumeric() {
                i -= 1;
            }
            i
        };
        let word_right = |s: &Line| {
            let mut i = s.at;
            while i < s.text.len() && !s.text[i].is_alphanumeric() {
                i += 1;
            }
            while i < s.text.len() && s.text[i].is_alphanumeric() {
                i += 1;
            }
            i
        };
        match keys::name(e).as_str() {
            "Left" => self.at = self.at.saturating_sub(1),
            "Right" => self.at = (self.at + 1).min(self.text.len()),
            "Home" | "Ctrl+A" => self.at = 0,
            "End" | "Ctrl+E" => self.at = self.text.len(),
            "Ctrl+Left" => self.at = word_left(self),
            "Ctrl+Right" => self.at = word_right(self),
            "Backspace" => {
                if self.at > 0 {
                    self.at -= 1;
                    self.text.remove(self.at);
                }
            }
            "Del" => {
                if self.at < self.text.len() {
                    self.text.remove(self.at);
                }
            }
            "Ctrl+W" | "Ctrl+Backspace" => {
                let from = word_left(self);
                self.text.drain(from..self.at);
                self.at = from;
            }
            "Ctrl+U" | "Ctrl+Y" => {
                self.text.clear();
                self.at = 0;
            }
            "Ctrl+K" => self.text.truncate(self.at),
            _ => return false,
        }
        self.fresh = false;
        true
    }

    /// Visible part for a field of the given width and the cursor column.
    pub fn view(&self, space: usize) -> (String, usize) {
        let w = |r: &[char]| width(&r.iter().collect::<String>());
        let mut from = 0;
        while w(&self.text[from..self.at]) + 1 > space && from < self.at {
            from += 1;
        }
        (clip(&self.text[from..].iter().collect::<String>(), space), w(&self.text[from..self.at]))
    }
}

pub enum Control {
    Text(Line),
    Password(Line),
    Check(bool),
    /// Options and the chosen one.
    Choice(Vec<String>, usize),
    /// A list; Enter on an item presses the first button.
    List { items: Vec<String>, at: usize, top: usize },
}

pub struct Dialog {
    pub title: String,
    pub message: String,
    pub fields: Vec<(String, Control)>,
    pub buttons: Vec<String>,
    pub error: bool,
    /// A letter opens its item of the list at once instead of only moving to it.
    pub letters: bool,
    pub done: Option<Done>,
    /// Makes the rest fit what has been changed.
    pub follow: Option<Follow>,
    /// Fields first, then buttons.
    focus: usize,
    scroll: usize,
    lines: usize,
    room: usize,
    /// Places of the controls for the mouse.
    spots: Vec<(Rect, usize)>,
}

type Follow = Box<dyn Fn(&mut Dialog)>;

pub struct Reply {
    pub button: usize,
    pub fields: Vec<(String, Control)>,
}

impl Reply {
    pub fn text(&self, i: usize) -> String {
        match &self.fields[i].1 {
            Control::Text(l) | Control::Password(l) => l.string(),
            _ => String::new(),
        }
    }

    pub fn checked(&self, i: usize) -> bool {
        matches!(self.fields[i].1, Control::Check(true))
    }

    pub fn index(&self, i: usize) -> usize {
        match &self.fields[i].1 {
            Control::Choice(_, n) => *n,
            Control::List { at, .. } => *at,
            _ => 0,
        }
    }
}

pub enum Outcome {
    Open,
    Press(usize),
}

impl Dialog {
    pub fn new(title: impl Into<String>) -> Dialog {
        Dialog {
            title: title.into(),
            message: String::new(),
            fields: Vec::new(),
            buttons: Vec::new(),
            error: false,
            letters: false,
            done: None,
            follow: None,
            focus: 0,
            scroll: 0,
            lines: 0,
            room: 0,
            spots: Vec::new(),
        }
    }

    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = text.into();
        self
    }

    pub fn error(mut self, on: bool) -> Self {
        self.error = on;
        self
    }

    pub fn text(mut self, label: &str, value: &str) -> Self {
        self.fields.push((label.into(), Control::Text(Line::new(value))));
        self
    }

    pub fn password(mut self, label: &str) -> Self {
        self.fields.push((label.into(), Control::Password(Line::default())));
        self
    }

    pub fn check(mut self, label: &str, on: bool) -> Self {
        self.fields.push((label.into(), Control::Check(on)));
        self
    }

    pub fn choice(mut self, label: &str, options: Vec<String>, at: usize) -> Self {
        self.fields.push((label.into(), Control::Choice(options, at)));
        self
    }

    pub fn list(mut self, items: Vec<String>, at: usize) -> Self {
        self.fields.push((String::new(), Control::List { items, at, top: 0 }));
        self
    }

    pub fn follow(mut self, f: impl Fn(&mut Dialog) + 'static) -> Self {
        f(&mut self);
        self.follow = Some(Box::new(f));
        self
    }

    /// Has to be called after everything the user does.
    pub fn changed(&mut self) {
        if let Some(f) = self.follow.take() {
            f(self);
            self.follow = Some(f);
        }
    }

    pub fn buttons(mut self, names: &[&str]) -> Self {
        self.buttons = names.iter().map(|n| tr(n)).collect();
        self
    }

    /// `done` receives any button.
    pub fn show(mut self, app: &mut App, done: impl FnOnce(&mut App, Reply) + 'static) {
        self.done = Some(Box::new(done));
        app.dialogs.push_back(self);
    }

    /// `done` runs only for the first button.
    pub fn accept(self, app: &mut App, done: impl FnOnce(&mut App, Reply) + 'static) {
        self.show(app, |app, r| {
            if r.button == 0 {
                done(app, r)
            }
        });
    }

    /// The last button is the one that Esc presses.
    fn cancel(&self) -> Outcome {
        Outcome::Press(self.buttons.len() - 1)
    }

    pub fn paste(&mut self, text: &str) {
        if let Some((_, Control::Text(l) | Control::Password(l))) = self.fields.get_mut(self.focus) {
            l.insert(text);
        }
    }

    pub fn key(&mut self, e: &KeyEvent) -> Outcome {
        let count = self.fields.len() + self.buttons.len();
        let name = keys::name(e);
        match name.as_str() {
            "Esc" | "F10" => return self.cancel(),
            "Tab" => {
                self.focus = (self.focus + 1) % count;
                return Outcome::Open;
            }
            "Shift+Tab" => {
                self.focus = (self.focus + count - 1) % count;
                return Outcome::Open;
            }
            _ => {}
        }
        let room = self.room.max(1);
        match self.fields.get_mut(self.focus) {
            Some((_, control)) => match control {
                Control::Text(l) | Control::Password(l) => match name.as_str() {
                    "Enter" => return Outcome::Press(0),
                    "Down" => self.focus = (self.focus + 1) % count,
                    "Up" => self.focus = (self.focus + count - 1) % count,
                    _ => {
                        l.key(e);
                    }
                },
                Control::Check(on) => match name.as_str() {
                    "Space" => *on = !*on,
                    "Enter" => return Outcome::Press(0),
                    "Down" | "Right" => self.focus = (self.focus + 1) % count,
                    "Up" | "Left" => self.focus = (self.focus + count - 1) % count,
                    _ => {}
                },
                Control::Choice(options, at) => match name.as_str() {
                    "Right" | "Space" => *at = (*at + 1) % options.len(),
                    "Left" => *at = (*at + options.len() - 1) % options.len(),
                    "Enter" => return Outcome::Press(0),
                    "Down" => self.focus = (self.focus + 1) % count,
                    "Up" => self.focus = (self.focus + count - 1) % count,
                    _ => {}
                },
                Control::List { items, at, .. } => {
                    let last = items.len().saturating_sub(1);
                    match name.as_str() {
                        "Down" => *at = (*at + 1).min(last),
                        "Up" => *at = at.saturating_sub(1),
                        "PgDn" => *at = (*at + room).min(last),
                        "PgUp" => *at = at.saturating_sub(room),
                        "Home" => *at = 0,
                        "End" => *at = last,
                        "Enter" if !items.is_empty() => return Outcome::Press(0),
                        // Every other button has a key of its own.
                        "Del" if self.buttons.len() > 2 => return Outcome::Press(1),
                        // A letter moves to the item that begins with it.
                        _ => {
                            let Some(c) = keys::typed(e).filter(|c| c.is_alphanumeric()) else {
                                return Outcome::Open;
                            };
                            let mut hits: Vec<usize> =
                                (0..items.len()).filter(|&i| starts_with(&items[i], c)).collect();
                            let drive = |i: &usize| self.letters && has_letter(&items[*i]);
                            if hits.iter().any(drive) {
                                hits.retain(drive);
                            }
                            let next = hits.iter().find(|i| **i > *at).or(hits.first());
                            *at = next.copied().unwrap_or(*at);
                            if self.letters && hits.len() == 1 {
                                return Outcome::Press(0);
                            }
                        }
                    }
                }
            },
            None => match name.as_str() {
                "Enter" | "Space" => return Outcome::Press(self.focus - self.fields.len()),
                "Right" => self.focus = (self.focus + 1) % count,
                "Left" => self.focus = (self.focus + count - 1) % count,
                "Down" if self.scroll + room < self.lines => self.scroll += 1,
                "Up" if self.scroll > 0 => self.scroll -= 1,
                "Down" => self.focus = (self.focus + 1) % count,
                "Up" => self.focus = (self.focus + count - 1) % count,
                "PgDn" => {
                    self.scroll = (self.scroll + room).min(self.lines.saturating_sub(room));
                }
                "PgUp" => self.scroll = self.scroll.saturating_sub(room),
                _ => {}
            },
        }
        Outcome::Open
    }

    pub fn wheel(&mut self, down: bool) {
        if down {
            self.scroll = (self.scroll + 3).min(self.lines.saturating_sub(self.room));
        } else {
            self.scroll = self.scroll.saturating_sub(3);
        }
    }

    pub fn click(&mut self, x: u16, y: u16) -> Outcome {
        let hit = self.spots.iter().find(|(r, _)| r.contains((x, y).into())).copied();
        let Some((area, i)) = hit else { return Outcome::Open };
        self.focus = i;
        match self.fields.get_mut(i) {
            None => return Outcome::Press(i - self.fields.len()),
            Some((_, Control::Check(on))) => *on = !*on,
            Some((_, Control::Choice(options, at))) => *at = (*at + 1) % options.len(),
            Some((_, Control::List { items, at, top })) => {
                let row = *top + (y - area.y) as usize;
                if row < items.len() {
                    // The second click opens.
                    if std::mem::replace(at, row) == row {
                        return Outcome::Press(0);
                    }
                }
            }
            Some((_, Control::Text(l) | Control::Password(l))) => l.fresh = false,
        }
        Outcome::Open
    }

    /// Returns the position of the text cursor.
    pub fn draw(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        let screen = c.area();
        let (body, title_style, focus_style) = if self.error {
            (ERROR, ERROR_TITLE, ERROR_FOCUS)
        } else {
            (DIALOG, DIALOG_TITLE, FOCUS)
        };
        let button_rows = self.button_rows(screen.width.saturating_sub(8).max(20) as usize);
        let buttons_width =
            button_rows.iter().map(|r| r.iter().map(|&i| width(&self.buttons[i]) + 5).sum()).max();
        let list = self.fields.iter().find_map(|(_, f)| match f {
            Control::List { items, .. } => Some(items),
            _ => None,
        });
        let mut wide = buttons_width.unwrap_or(0).max(width(&self.title) + 4);
        wide = wide.max(self.message.lines().map(width).max().unwrap_or(0));
        wide = wide.max(list.map_or(0, |l| l.iter().map(|s| width(s) + 2).max().unwrap_or(0)));
        for (label, f) in &self.fields {
            wide = wide.max(match f {
                Control::Text(_) | Control::Password(_) => 60,
                Control::Check(_) => width(label) + 4,
                Control::Choice(o, _) => {
                    width(label) + o.iter().map(|s| width(s)).max().unwrap_or(0) + 7
                }
                Control::List { .. } => 40,
            });
        }
        let w = (wide + 6).min(screen.width.saturating_sub(4) as usize).max(20);
        let inner = w.saturating_sub(6).max(1);
        let text: Vec<String> = self.message.lines().flat_map(|l| wrap(l, inner)).collect();
        self.lines = text.len();

        let field_rows: usize = self
            .fields
            .iter()
            .map(|(label, f)| match f {
                Control::Text(_) | Control::Password(_) => 1 + usize::from(!label.is_empty()),
                Control::List { .. } => 0,
                _ => 1,
            })
            .sum();
        let gap = usize::from(!text.is_empty() && !self.fields.is_empty());
        let fixed = field_rows + gap + button_rows.len() + 5;
        let max = (screen.height as usize).saturating_sub(2).max(fixed + 1);
        let list_rows = list.map_or(0, |l| l.len().max(1).min(max.saturating_sub(fixed + text.len())));
        let text_rows = text.len().min(max.saturating_sub(fixed + list_rows));
        self.room = if list_rows > 0 { list_rows } else { text_rows };
        self.scroll = self.scroll.min(self.lines.saturating_sub(text_rows));
        let h = fixed + list_rows + text_rows;

        let area = Rect {
            x: screen.x + (screen.width.saturating_sub(w as u16)) / 2,
            y: screen.y + (screen.height.saturating_sub(h as u16)) / 2,
            width: w as u16,
            height: (h as u16).min(screen.height),
        };
        c.shadow(area);
        c.fill(area, body);
        let frame = Rect {
            x: area.x + 1,
            y: area.y,
            width: area.width - 2,
            height: area.height,
        };
        c.frame(frame, body, false);
        let title = format!(" {} ", clip(&self.title, inner));
        let tx = area.x + (area.width.saturating_sub(width(&title) as u16)) / 2;
        c.text(tx, area.y, &title, title_style);

        let x = area.x + 3;
        let mut y = area.y + 2;
        for line in text.iter().skip(self.scroll).take(text_rows) {
            c.text(x, y, line, body);
            y += 1;
        }
        if self.lines > text_rows {
            let mark = format!("{}–{}/{}", self.scroll + 1, self.scroll + text_rows, self.lines);
            c.text(area.right() - 3 - width(&mark) as u16, area.bottom() - 1, &mark, body);
        }
        y += gap as u16;

        self.spots.clear();
        let mut cursor = None;
        for (i, (label, f)) in self.fields.iter_mut().enumerate() {
            let focused = self.focus == i;
            match f {
                Control::Text(l) | Control::Password(l) => {
                    if !label.is_empty() {
                        c.text(x, y, &clip(label, inner), body);
                        y += 1;
                    }
                    let area = Rect { x, y, width: inner as u16, height: 1 };
                    c.fill(area, INPUT);
                    let (mut shown, at) = l.view(inner);
                    if matches!(f, Control::Password(_)) {
                        shown = "*".repeat(shown.chars().count());
                    }
                    c.text(x, y, &shown, INPUT);
                    if focused {
                        cursor = Some((x + at as u16, y));
                    }
                    self.spots.push((area, i));
                }
                Control::Check(on) => {
                    let s = format!("[{}] {}", if *on { 'x' } else { ' ' }, label);
                    c.text(x, y, &clip(&s, inner), if focused { focus_style } else { body });
                    self.spots.push((Rect { x, y, width: inner as u16, height: 1 }, i));
                }
                Control::Choice(options, at) => {
                    c.text(x, y, &format!("{label}:"), body);
                    let s = format!("◄ {} ►", options[*at]);
                    let ox = x + width(label) as u16 + 2;
                    c.text(ox, y, &s, if focused { focus_style } else { body });
                    self.spots.push((Rect { x, y, width: inner as u16, height: 1 }, i));
                }
                Control::List { items, at, top } => {
                    if *at < *top {
                        *top = *at;
                    }
                    if *at >= *top + list_rows {
                        *top = *at + 1 - list_rows;
                    }
                    for (n, item) in items.iter().enumerate().skip(*top).take(list_rows) {
                        let style = if n == *at { focus_style } else { body };
                        let row = Rect { x, y: y + (n - *top) as u16, width: inner as u16, height: 1 };
                        c.fill(row, style);
                        c.text(x + 1, row.y, &clip(item, inner - 1), style);
                    }
                    let area = Rect { x, y, width: inner as u16, height: list_rows as u16 };
                    self.spots.push((area, i));
                    y += list_rows as u16;
                    continue;
                }
            }
            y += 1;
        }
        y += 1;
        for row in &button_rows {
            let total: usize = row.iter().map(|&i| width(&self.buttons[i]) + 5).sum::<usize>() - 1;
            let mut bx = area.x + (area.width.saturating_sub(total as u16)) / 2;
            for &i in row {
                let focused = self.focus == self.fields.len() + i;
                let first = i == 0 && self.focus < self.fields.len();
                let s = if focused || first {
                    format!("[<{}>]", self.buttons[i])
                } else {
                    format!("[ {} ]", self.buttons[i])
                };
                c.text(bx, y, &s, if focused { focus_style } else { body });
                let w = width(&s) as u16;
                self.spots.push((Rect { x: bx, y, width: w, height: 1 }, self.fields.len() + i));
                bx += w + 1;
            }
            y += 1;
        }
        cursor
    }

    fn button_rows(&self, space: usize) -> Vec<Vec<usize>> {
        let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
        let mut used = 0;
        for (i, b) in self.buttons.iter().enumerate() {
            let w = width(b) + 5;
            if used + w > space && used > 0 {
                rows.push(Vec::new());
                used = 0;
            }
            rows.last_mut().expect("never empty").push(i);
            used += w;
        }
        rows
    }
}

/// Breaks a line at spaces, or anywhere if a word is too long.
pub fn wrap(line: &str, space: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in line.split_inclusive(' ') {
        if width(&cur) + width(word.trim_end()) > space && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        for ch in word.chars() {
            if width(&cur) + width(ch.encode_utf8(&mut [0; 4])) > space {
                if ch == ' ' {
                    continue;
                }
                out.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap("", 5), [""]);
        assert_eq!(wrap("  x", 5), ["  x"]);
    }

    #[test]
    fn long_text_scrolls_with_the_cursor() {
        let mut l = Line::new("0123456789");
        assert_eq!(l.view(5), ("6789".into(), 4));
        l.at = 0;
        assert_eq!(l.view(5), ("01234".into(), 0));
        l.insert("x");
        assert_eq!(l.string(), "x");
    }
}
