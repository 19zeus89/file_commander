//! Drawing: helpers over the ratatui buffer and the main screen.

use crate::app::App;
use crate::dialog::wrap;
use crate::theme::*;
use commander_core::config::ViewMode;
use commander_core::entry::printable;
use commander_core::ops::Phase;
use commander_core::sort::SortKey;
use commander_core::{archive, format, fs, tr, Entry, Kind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn width(s: &str) -> usize {
    s.width()
}

/// Cuts to a number of columns.
pub fn clip(s: &str, space: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > space {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// Long names are cut in the middle, so the extension stays visible.
pub fn squeeze(s: &str, space: usize) -> String {
    if width(s) <= space {
        return s.to_string();
    }
    if space < 4 {
        return clip(s, space);
    }
    let head = clip(s, (space - 1) / 2 + (space - 1) % 2);
    let mut tail = String::new();
    let mut used = 0;
    for c in s.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w > space - 1 - width(&head) {
            break;
        }
        used += w;
        tail.insert(0, c);
    }
    format!("{head}~{tail}")
}

/// Keeps the end, which matters most in a path.
pub fn tail(s: &str, space: usize) -> String {
    if width(s) <= space {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 1;
    for c in s.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w > space {
            break;
        }
        used += w;
        out.insert(0, c);
    }
    format!("…{out}")
}

pub struct Canvas<'a> {
    pub buf: &'a mut Buffer,
}

impl Canvas<'_> {
    pub fn area(&self) -> Rect {
        self.buf.area
    }

    /// Text outside the screen is cut.
    pub fn text(&mut self, x: u16, y: u16, s: &str, style: Style) {
        let a = self.buf.area;
        if y < a.bottom() && x < a.right() {
            self.buf.set_stringn(x, y, s, (a.right() - x) as usize, style);
        }
    }

    pub fn fill(&mut self, r: Rect, style: Style) {
        let r = r.intersection(self.buf.area);
        for y in r.top()..r.bottom() {
            for x in r.left()..r.right() {
                self.buf[(x, y)].reset();
                self.buf[(x, y)].set_style(style);
            }
        }
    }

    pub fn shadow(&mut self, r: Rect) {
        let a = self.buf.area;
        let right = Rect { x: r.right(), y: r.y + 1, width: 2, height: r.height };
        let below = Rect { x: r.x + 2, y: r.bottom(), width: r.width, height: 1 };
        for part in [right.intersection(a), below.intersection(a)] {
            for y in part.top()..part.bottom() {
                for x in part.left()..part.right() {
                    self.buf[(x, y)].set_style(SHADOW);
                }
            }
        }
    }

    pub fn frame(&mut self, r: Rect, style: Style, double: bool) {
        let [tl, tr, bl, br, h, v] = if double {
            ["╔", "╗", "╚", "╝", "═", "║"]
        } else {
            ["┌", "┐", "└", "┘", "─", "│"]
        };
        if r.width < 2 || r.height < 2 {
            return;
        }
        let (x2, y2) = (r.right() - 1, r.bottom() - 1);
        let line = h.repeat(r.width as usize - 2);
        self.text(r.x, r.y, tl, style);
        self.text(r.x + 1, r.y, &line, style);
        self.text(x2, r.y, tr, style);
        for y in r.y + 1..y2 {
            self.text(r.x, y, v, style);
            self.text(x2, y, v, style);
        }
        self.text(r.x, y2, bl, style);
        self.text(r.x + 1, y2, &line, style);
        self.text(x2, y2, br, style);
    }

    pub fn gauge(&mut self, r: Rect, part: f32, style: Style) {
        let filled = (r.width as f32 * part.clamp(0.0, 1.0)).round() as u16;
        for x in 0..r.width {
            let on = x < filled;
            self.text(r.x + x, r.y, if on { "█" } else { "░" }, style);
        }
        let label = format!(" {:.0}% ", part.clamp(0.0, 1.0) * 100.0);
        let x = r.x + r.width.saturating_sub(width(&label) as u16) / 2;
        self.text(x, r.y, &label, style);
    }
}

/// Characters before the name, as in Midnight Commander.
fn mark(e: &Entry) -> char {
    match e.kind {
        Kind::Parent | Kind::Dir => '/',
        Kind::LinkDir => '~',
        Kind::LinkFile => '@',
        Kind::LinkBroken => '!',
        Kind::Other => '=',
        Kind::File if e.is_executable() => '*',
        Kind::File => ' ',
    }
}

fn file_style(e: &Entry) -> Style {
    if e.selected {
        return MARKED;
    }
    match e.kind {
        Kind::LinkBroken => BROKEN,
        Kind::Parent => DIR,
        _ if e.is_hidden() => HIDDEN,
        Kind::Dir | Kind::LinkDir => DIR,
        Kind::LinkFile => LINK,
        _ if e.is_executable() => EXE,
        _ if archive::is_archive(&e.path) => ARCHIVE,
        _ => PANEL,
    }
}

/// Places on the screen, kept for the mouse.
#[derive(Clone, Copy, Default)]
pub struct Layout {
    pub panels: [Rect; 2],
    /// Rows of files inside the panels.
    pub lists: [Rect; 2],
    pub command: Rect,
    pub keys: Rect,
}

pub const KEYS: [&str; 10] =
    ["Help", "Tools", "View", "Edit", "Copy", "Move", "Folder", "Delete", "Menu", "Quit"];

/// The keys have little space, so some words have a shorter translation.
fn short(label: &str) -> String {
    let long = format!("{label}#");
    match tr(&long) {
        t if t == long => tr(label),
        t => t,
    }
}

pub fn key_bar(c: &mut Canvas, y: u16, labels: &[&str; 10]) {
    let w = c.area().width;
    for (i, label) in labels.iter().enumerate() {
        let from = w as usize * i / 10;
        let to = w as usize * (i + 1) / 10;
        let number = format!("{:>2}", i + 1);
        c.text(from as u16, y, &number, KEY);
        let space = to.saturating_sub(from + 2);
        let text = format!("{:<space$}", clip(&short(label), space));
        // Padding by characters is not padding by columns.
        c.text(from as u16 + 2, y, &clip(&text, space), KEY_TEXT);
    }
}

impl App {
    pub fn draw_main(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        let a = c.area();
        if a.width < 20 || a.height < 6 {
            c.text(0, 0, &tr("The window is too small"), COMMAND);
            return None;
        }
        let half = a.width / 2;
        let height = a.height - 3;
        let panels = [
            Rect { x: 0, y: 1, width: half, height },
            Rect { x: half, y: 1, width: a.width - half, height },
        ];
        self.layout = Layout {
            panels,
            lists: panels,
            command: Rect { x: 0, y: a.height - 2, width: a.width, height: 1 },
            keys: Rect { x: 0, y: a.height - 1, width: a.width, height: 1 },
        };
        c.fill(Rect { x: 0, y: 0, width: a.width, height: 1 }, MENU);
        let mut x = 2;
        for (title, _) in crate::menu::MENUS {
            let t = tr(title);
            c.text(x, 0, &t, MENU);
            x += width(&t) as u16 + 4;
        }
        for (side, area) in panels.into_iter().enumerate() {
            if self.quick && side != self.active {
                self.draw_quick(c, area);
            } else {
                self.draw_panel(c, side, area);
            }
        }

        // Command line
        let row = self.layout.command;
        c.fill(row, COMMAND);
        let dir = fs::show(&self.panels[self.active].tab().location.work_dir());
        let prompt = format!("{}> ", tail(&dir, a.width as usize / 2));
        c.text(0, row.y, &prompt, COMMAND);
        let px = width(&prompt) as u16;
        let (text, at) = self.command.view((a.width - px) as usize);
        c.text(px, row.y, &text, COMMAND);
        key_bar(c, self.layout.keys.y, &KEYS);
        Some((px + at as u16, row.y))
    }

    fn draw_panel(&mut self, c: &mut Canvas, side: usize, area: Rect) {
        let active = side == self.active;
        c.fill(area, PANEL);
        c.frame(area, FRAME, false);
        let inner = area.width as usize - 2;

        // Title: tabs if the user has any, otherwise the path.
        let p = &self.panels[side];
        let title_style = if active { TITLE_ACTIVE } else { FRAME };
        if p.tabbed {
            let mut x = area.x + 2;
            for (i, t) in p.tabs.iter().enumerate() {
                let s = format!(" {}:{} ", i + 1, squeeze(&t.location.title(), 14));
                if x + width(&s) as u16 > area.right() - 2 {
                    break;
                }
                c.text(x, area.y, &s, if i == p.active { title_style } else { FRAME });
                x += width(&s) as u16;
            }
        } else {
            let s = format!(" {} ", tail(&p.tab().location.display(), inner.saturating_sub(6)));
            let x = area.x + (area.width - width(&s) as u16) / 2;
            c.text(x, area.y, &s, title_style);
        }

        let mini = area.height > 8;
        let list = Rect {
            x: area.x + 1,
            y: area.y + 2,
            width: area.width - 2,
            height: area.height - 3 - if mini { 2 } else { 0 },
        };
        self.layout.lists[side] = list;
        let rows = list.height as usize;
        let brief = p.view == ViewMode::Brief;
        let columns = if brief { 2 } else { 1 };
        self.page[side] = rows * columns;
        self.column[side] = rows;

        // Scrolling
        let cursor = self.panels[side].tab().cursor;
        let count = self.panels[side].tab().rows.len();
        let top = &mut self.top[side];
        if cursor < *top {
            *top = cursor;
        }
        if cursor >= *top + rows * columns {
            *top = cursor + 1 - rows * columns;
        }
        *top = (*top).min(count.saturating_sub(rows * columns));
        let top = *top;

        let tab = self.panels[side].tab();
        let set = &self.cfg.settings;
        let sort = |key: SortKey, label: &str| {
            let arrow = if tab.sort.key != key { "" } else if tab.sort.desc { "↓" } else { "↑" };
            format!("{}{arrow}", tr(label))
        };
        let head = area.y + 1;
        if brief {
            let w = inner / 2;
            for col in 0..2 {
                let x = area.x + 1 + (col * (w + 1)) as u16;
                let t = sort(SortKey::Name, "Name");
                c.text(x + (w.saturating_sub(width(&t)) / 2) as u16, head, &t, HEADER);
                let space = if col == 0 { w } else { inner - w - 1 };
                for r in 0..rows {
                    let i = top + col * rows + r;
                    let y = list.y + r as u16;
                    let e = tab.row(i);
                    let here = active && i == cursor && e.is_some();
                    let style = match e {
                        Some(e) if here => if e.selected { CURSOR_MARKED } else { CURSOR },
                        Some(e) => file_style(e),
                        None => PANEL,
                    };
                    let name = e.map_or(String::new(), |e| format!("{}{}", mark(e), printable(&e.name)));
                    c.fill(Rect { x, y, width: space as u16, height: 1 }, style);
                    c.text(x, y, &squeeze(&name, space), style);
                }
            }
            for y in head..list.bottom() {
                c.text(area.x + 1 + w as u16, y, "│", FRAME);
            }
        } else {
            let dw = width(&format::date_sample());
            let (sw, dw) = (9, if inner > 28 + dw { dw } else { 0 });
            let nw = inner.saturating_sub(sw + 1 + if dw > 0 { dw + 1 } else { 0 });
            let title = sort(SortKey::Name, "Name");
            let center = |w: usize, t: &str| (w.saturating_sub(width(t)) / 2) as u16;
            c.text(area.x + 1 + center(nw, &title), head, &title, HEADER);
            let sx = area.x + 2 + nw as u16;
            let title = sort(SortKey::Size, "Size");
            c.text(sx + center(sw, &title), head, &title, HEADER);
            let dx = sx + sw as u16 + 1;
            if dw > 0 {
                let title = sort(SortKey::Date, "Date");
                c.text(dx + center(dw, &title), head, &title, HEADER);
            }
            for r in 0..rows {
                let y = list.y + r as u16;
                let Some(e) = tab.row(top + r) else {
                    for x in [sx - 1, dx - 1] {
                        if dw > 0 || x == sx - 1 {
                            c.text(x, y, "│", FRAME);
                        }
                    }
                    continue;
                };
                let here = active && top + r == cursor;
                let style = match (here, e.selected) {
                    (true, true) => CURSOR_MARKED,
                    (true, false) => CURSOR,
                    _ => file_style(e),
                };
                c.fill(Rect { x: list.x, y, width: list.width, height: 1 }, style);
                let mut name = format!("{}{}", mark(e), printable(&e.name));
                if let Some(place) = tab.location.place(&e.path).filter(|_| !e.is_parent()) {
                    let space = nw.saturating_sub(width(&name) + 2);
                    if space > 4 {
                        name = format!("{name}  {}", clip(&place, space));
                    }
                }
                c.text(list.x, y, &squeeze(&name, nw), style);
                let size = match (e.is_parent(), e.is_dir(), e.dir_size) {
                    (true, ..) => tr("UP"),
                    (_, true, None) => tr("DIR"),
                    (_, true, Some(n)) => set.size(n),
                    _ if e.kind == Kind::LinkBroken => tr("no target"),
                    _ => set.size(e.size),
                };
                // Full numbers of bytes may not fit.
                let size = if width(&size) > sw { format::human(e.known_size()) } else { size };
                c.text(sx + (sw.saturating_sub(width(&size))) as u16, y, &size, style);
                let bar = if here { style } else { FRAME };
                c.text(sx - 1, y, "│", bar);
                if dw > 0 {
                    c.text(dx - 1, y, "│", bar);
                    if !e.is_parent() {
                        c.text(dx, y, &format::date(e.modified), style);
                    }
                }
            }
            c.text(sx - 1, head, "│", FRAME);
            if dw > 0 {
                c.text(dx - 1, head, "│", FRAME);
            }
        }

        if let Some(text) = tab.missing() {
            let keys = tr("Enter tries it again, Ctrl+PgUp opens the nearest folder");
            let text = format!("{text}\n\n{keys}");
            let lines: Vec<String> = text.lines().flat_map(|l| wrap(l, inner.saturating_sub(2))).collect();
            let first = list.y + list.height.saturating_sub(lines.len() as u16) / 2;
            for (y, line) in (first..list.bottom()).zip(&lines) {
                c.fill(Rect { x: list.x, y, width: list.width, height: 1 }, PANEL);
                c.text(list.x + (inner.saturating_sub(width(line)) / 2) as u16, y, line, PANEL);
            }
        }

        // The file under the cursor and the totals.
        if mini {
            let y = list.bottom();
            c.text(area.x + 1, y, &"─".repeat(inner), FRAME);
            c.text(area.x, y, "├", FRAME);
            c.text(area.right() - 1, y, "┤", FRAME);
            let t = tab.totals();
            let mut parts = Vec::new();
            let marked = t.sel_files + t.sel_dirs;
            if marked > 0 {
                parts.push(format!("{}: {marked}, {}", tr("Selected"), set.size(t.sel_size)));
            }
            if tab.unseen() > 0 {
                parts.push(format!("{}: {}", tr("not shown"), tab.unseen()));
            }
            if !parts.is_empty() {
                let s = clip(&format!(" {} ", parts.join(", ")), inner);
                let style = if marked > 0 { MARKED } else { FRAME };
                c.text(area.x + (area.width - width(&s) as u16) / 2, y, &s, style);
            }
            let info = match (&self.search, tab.current()) {
                (Some(text), _) if active => format!("{}: {text}", tr("Search")),
                (_, Some(e)) if e.is_link() && !fs::is_remote(&e.path) => match std::fs::read_link(&e.path) {
                    Ok(to) => format!("{} → {}", printable(&e.name), printable(&fs::show(&to))),
                    Err(_) => printable(&e.name).into(),
                },
                (_, Some(e)) if !e.is_parent() => {
                    let attrs = format::attrs(e.attrs);
                    let space = inner.saturating_sub(width(&attrs) + 1);
                    let name = squeeze(&tab.location.label(e), space);
                    let pad = space - width(&name);
                    format!("{name}{} {attrs}", " ".repeat(pad))
                }
                (_, Some(e)) => printable(&e.name).into(),
                _ if tab.is_loading() => tr("Reading…"),
                _ => String::new(),
            };
            c.text(area.x + 1, y + 1, &clip(&info, inner), PANEL);
        }
        let mut foot = match self.free[side] {
            Some(n) => format!(" {} {} ", tr("Free:"), format::human(n)),
            None => String::new(),
        };
        if tab.is_filtered() {
            let kind = tab.kind.map(|k| k.title());
            let all = [Some(tab.filter.trim().to_string()), kind].into_iter().flatten().filter(|t| !t.is_empty());
            foot = format!(" {}: {} {foot}", tr("Filter"), all.collect::<Vec<_>>().join(", "));
        }
        if tab.is_loading() {
            foot = format!(" {} {foot}", tr("Reading…"));
        }
        let foot = clip(&foot, inner);
        c.text(area.right() - 1 - width(&foot) as u16, area.bottom() - 1, &foot, FRAME);
    }

    fn draw_quick(&mut self, c: &mut Canvas, area: Rect) {
        c.fill(area, PANEL);
        c.frame(area, FRAME, false);
        let inner = area.width as usize - 2;
        let rows = area.height as usize - 2;
        let Some((name, lines)) = self.quick_lines(rows, inner) else {
            c.text(area.x + 2, area.y + 1, &tr("Nothing to show"), HIDDEN);
            return;
        };
        let title = format!(" {} ", squeeze(&name, inner.saturating_sub(4)));
        c.text(area.x + (area.width - width(&title) as u16) / 2, area.y, &title, HEADER);
        for (i, line) in lines.iter().take(rows).enumerate() {
            c.text(area.x + 1, area.y + 1 + i as u16, &clip(line, inner), PANEL);
        }
    }

    /// The operation that has the user's attention.
    pub fn draw_progress(&self, c: &mut Canvas) {
        let mut background = 0;
        let mut shown = false;
        for r in &self.ops {
            if r.background {
                background += 1;
                continue;
            }
            // Quick operations must not flash.
            if shown || r.op.started.elapsed().as_millis() < 250 {
                continue;
            }
            shown = true;
            let p = r.op.snapshot();
            let a = c.area();
            let w = a.width.saturating_sub(4).min(70).max(20);
            let area = Rect {
                x: (a.width - w) / 2,
                y: a.height.saturating_sub(12) / 2,
                width: w,
                height: 11.min(a.height),
            };
            c.shadow(area);
            c.fill(area, DIALOG);
            c.frame(Rect { x: area.x + 1, width: w - 2, ..area }, DIALOG, false);
            let title = format!(" {} ", r.op.title);
            c.text(area.x + (w - (width(&title) as u16).min(w)) / 2, area.y, &title, DIALOG_TITLE);
            let (x, space) = (area.x + 3, w as usize - 6);
            c.text(x, area.y + 1, &tail(&p.source, space), DIALOG);
            if !p.target.is_empty() {
                c.text(x, area.y + 2, &tail(&format!("→ {}", p.target), space), DIALOG);
            }
            let bar = Rect { x, y: area.y + 3, width: space as u16, height: 1 };
            if p.file_total > 0 {
                c.gauge(bar, p.file_fraction(), GAUGE);
            }
            c.gauge(Rect { y: area.y + 5, ..bar }, p.fraction(), GAUGE);
            let mut s = match p.phase {
                Phase::Scanning => tr("Preparing…"),
                Phase::Queued => tr("Waiting for the other operations"),
                Phase::Paused => tr("Paused"),
                _ if p.checking => format!("{}   {} / {}", tr("Comparing the copy"), p.files_done, p.files_total),
                _ => format!("{} / {}", p.files_done, p.files_total),
            };
            if p.bytes_total > 0 {
                s += &format!(
                    "   {} / {}",
                    format::human(p.bytes_done),
                    format::human(p.bytes_total)
                );
            }
            if p.speed > 1.0 && p.phase == Phase::Running {
                s += &format!("   {}/s", format::human(p.speed as u64));
            }
            if let Some(left) = p.remaining() {
                s += &format!("   {} {}", tr("left"), format::duration(left));
            }
            c.text(x, area.y + 7, &clip(&s, space), DIALOG);
            let keys = format!(
                "Esc {}   P {}   B {}",
                tr("Cancel"),
                tr(if r.op.is_paused() { "Resume" } else { "Pause" }),
                tr("In the background")
            );
            let kx = x + (space.saturating_sub(width(&keys)) / 2) as u16;
            c.text(kx, area.y + 9, &clip(&keys, space), DIALOG);
        }
        if background > 0 {
            let s = format!(" {}: {background} ", tr("In the background"));
            c.text(c.area().width.saturating_sub(width(&s) as u16 + 1), 0, &s, FOUND);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutting() {
        assert_eq!(clip("файл.txt", 4), "файл");
        assert_eq!(clip("日本語", 5), "日本");
        assert_eq!(squeeze("a_very_long_name.txt", 11), "a_ver~e.txt");
        assert_eq!(squeeze("short", 11), "short");
        assert_eq!(tail("C:\\Users\\name", 6), "…\\name");
        for n in 0..20 {
            assert!(width(&squeeze("日本語のファイル.txt", n)) <= n.max(1));
        }
    }
}
