//! Search for files: a dialog and a page with the results.

use crate::app::{App, Page};
use crate::dialog::Dialog;
use crate::draw::{clip, key_bar, tail, width, Canvas};
use crate::theme::*;
use commander_core::search::{Found, Query, Search, SIZE_UNITS, TIME_UNITS};
use commander_core::{fs, tr, vfs, Location};
use ratatui::layout::Rect;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const KEYS: [&str; 10] = ["", "", "View", "Edit", "To panel", "", "", "Stop", "", "Close"];

/// How many levels can be chosen.
const LEVELS: usize = 10;

pub struct Find {
    search: Search,
    root: PathBuf,
    masks: String,
    found: Vec<Found>,
    /// All of them are here and in order.
    complete: bool,
    status: String,
    at: usize,
    top: usize,
    rows: usize,
}

impl Find {
    pub fn ask(app: &mut App, dir: &Path) {
        let location = app.tab(app.active).location.clone();
        // The archive itself is looked through.
        let (folder, archives) = match &location {
            Location::Archive { file, .. } => (fs::show(file), true),
            _ => (fs::show(dir), false),
        };
        Self::ask_again(app, Query { folder, archives, ..Default::default() });
    }

    /// The first page of the conditions.
    fn ask_again(app: &mut App, q: Query) {
        let levels = (1..=LEVELS).map(|n| format!("{}: {n}", tr("Levels below")));
        let depths = [tr("All (unlimited)"), tr("Only this folder")].into_iter().chain(levels).collect();
        let text = if q.with_text { q.text.as_str() } else { "" };
        Dialog::new(tr("Search for files"))
            .text(&tr("Search in"), &q.folder)
            .text(&tr("File masks"), &q.masks)
            .text(&tr("With text"), text)
            .check(&format!("{}: {}", tr("File masks"), tr("Regular expression")), q.name_regex)
            .choice(&tr("Subfolders"), depths, q.depth.map_or(0, |d| d.min(LEVELS) + 1))
            .check(&tr("In archives too"), q.archives)
            .check(&tr("Hidden files"), q.hidden)
            .check(&tr("Whole words"), q.words)
            .check(&tr("Match case"), q.case)
            .check(&format!("{}: {}", tr("With text"), tr("Regular expression")), q.regex)
            .check(&tr("Hex code"), q.hex)
            .check(&tr("Files WITHOUT this text"), q.without)
            .buttons(&["Start", "Advanced", "Cancel"])
            .show(app, move |app, r| {
                let q = Query {
                    folder: r.text(0),
                    masks: r.text(1),
                    with_text: !r.text(2).is_empty(),
                    text: r.text(2),
                    name_regex: r.checked(3),
                    depth: r.index(4).checked_sub(1),
                    archives: r.checked(5),
                    hidden: r.checked(6),
                    words: r.checked(7),
                    case: r.checked(8),
                    regex: r.checked(9),
                    hex: r.checked(10),
                    without: r.checked(11),
                    ..q
                };
                match r.button {
                    0 => Self::start(app, q),
                    1 => Self::ask_more(app, q),
                    _ => {}
                }
            });
    }

    /// The second one: dates, sizes and equal files.
    fn ask_more(app: &mut App, q: Query) {
        let names = |list: &[&str]| list.iter().map(|n| tr(n)).collect::<Vec<_>>();
        let kinds = [tr("Any"), "=".into(), ">".into(), "<".into()].to_vec();
        Dialog::new(tr("Advanced"))
            .text(&tr("Date from (dd.mm.yyyy)"), &q.date_from)
            .text(&tr("Date to (dd.mm.yyyy)"), &q.date_to)
            .text(&tr("Not older than"), if q.by_newer { &q.newer } else { "" })
            .choice(&tr("Unit"), names(&TIME_UNITS), q.newer_unit)
            .choice(&tr("File size"), kinds, if q.by_size { q.size_kind + 1 } else { 0 })
            .text("", &q.size)
            .choice(&tr("Unit"), names(&SIZE_UNITS), q.size_unit)
            .check(&tr("Find duplicates: files that are equal"), q.duplicates)
            .check(&tr("by name"), q.same_name)
            .check(&tr("by size"), q.same_size)
            .check(&tr("by contents"), q.same_content)
            .buttons(&["Start", "Back"])
            .show(app, move |app, r| {
                let q = Query {
                    by_date: true,
                    date_from: r.text(0),
                    date_to: r.text(1),
                    by_newer: !r.text(2).trim().is_empty(),
                    newer: r.text(2),
                    newer_unit: r.index(3),
                    by_size: r.index(4) > 0,
                    size_kind: r.index(4).saturating_sub(1),
                    size: r.text(5),
                    size_unit: r.index(6),
                    duplicates: r.checked(7),
                    same_name: r.checked(8),
                    same_size: r.checked(9),
                    same_content: r.checked(10),
                    ..q
                };
                if r.button == 0 { Self::start(app, q) } else { Self::ask_again(app, q) }
            });
    }

    pub fn start(app: &mut App, q: Query) {
        let work_dir = app.work_dir();
        let folders = q.folder.split(';').map(str::trim).filter(|s| !s.is_empty());
        let roots: Vec<PathBuf> = folders.map(|s| vfs::resolve_input(&work_dir, s)).collect();
        let error = match roots.iter().find(|r| fs::metadata(r).is_err()) {
            Some(bad) => Some(format!("{}\n{}", fs::show(bad), tr("The path does not exist"))),
            None => roots.is_empty().then(|| tr("Choose where to search")),
        };
        let Some(first) = roots.first().cloned().filter(|_| error.is_none()) else {
            app.error(error.unwrap_or_default());
            return Self::ask_again(app, q);
        };
        match q.params(roots) {
            Ok(params) => {
                app.cfg.remember_search(&q);
                let root = if fs::is_dir(&first) { &first } else { first.parent().unwrap_or(&first) };
                app.pages.push(Page::Find(Find {
                    search: Search::start(params),
                    root: root.to_path_buf(),
                    masks: q.masks,
                    found: Vec::new(),
                    complete: false,
                    status: String::new(),
                    at: 0,
                    top: 0,
                    rows: 1,
                }));
            }
            Err(e) => {
                app.error(e);
                Self::ask_again(app, q);
            }
        }
    }

    pub fn scroll(&mut self, by: isize) {
        let last = self.found.len().saturating_sub(1);
        self.at = self.at.saturating_add_signed(by).min(last);
    }

    pub fn click(&mut self, y: u16) {
        let row = self.top + (y as usize).saturating_sub(1);
        if y > 0 && row < self.found.len() {
            self.at = row;
        }
    }

    pub fn key(&mut self, app: &mut App, name: &str) -> bool {
        let page = self.rows as isize;
        let current = self.found.get(self.at).cloned();
        match name {
            "Esc" | "F10" => return false,
            "F8" => self.search.stop(),
            "Up" => self.scroll(-1),
            "Down" => self.scroll(1),
            "PgUp" => self.scroll(-page),
            "PgDn" => self.scroll(page),
            "Home" => self.scroll(isize::MIN),
            "End" => self.scroll(isize::MAX),
            "F3" | "F4" => {
                let Some(f) = current.filter(|f| !f.is_dir) else { return true };
                match f.inner {
                    Some(inner) if name == "F3" => {
                        let base = inner.rsplit_once('/').map_or("", |i| i.0).to_string();
                        app.unpack_from(f.path, base, inner.into(), |app, p| app.view(&p));
                    }
                    Some(inner) if commander_core::archive::is_changeable(&f.path, &inner) => {
                        let base = inner.rsplit_once('/').map_or("", |i| i.0).to_string();
                        let file = f.path.clone();
                        app.unpack_from(f.path, base, inner.clone().into(), |app, p| app.edit_copy(file, inner, p));
                    }
                    Some(_) => app.info(
                        &tr("Not supported"),
                        tr("Only zip archives can be changed, and only if they are not in another archive."),
                    ),
                    None if name == "F3" => app.view(&f.path),
                    None => app.edit(&f.path),
                }
            }
            "Enter" => {
                if let Some(f) = current {
                    let (location, name) = f.place();
                    app.go(app.active, location, name);
                    return false;
                }
            }
            "F5" if !self.found.is_empty() => {
                let location = Location::Results {
                    title: format!("{}: {}", tr("Search results"), self.masks),
                    items: Arc::new(Found::paths(&self.found)),
                    origin: self.root.clone(),
                };
                app.go(app.active, location, None);
                return false;
            }
            _ => {}
        }
        true
    }

    fn poll(&mut self) {
        let s = self.search.poll(self.found.len());
        if !s.finished {
            self.found.extend(s.found);
            self.status = format!("{}: {}   {}", tr("Found"), self.found.len(), s.current);
            return;
        }
        self.complete = true;
        // The same file stays under the cursor and at the same place of the screen.
        // At the first line there was no choice yet.
        let key = |f: &Found| (f.path.clone(), f.inner.clone());
        if let Some(old) = self.found.get(self.at).filter(|_| self.at > 0).map(key) {
            let new = s.found.iter().position(|f| key(f) == old).unwrap_or(0);
            self.top = (self.top + new).saturating_sub(self.at);
            self.at = new;
        }
        self.found = s.found;
        let stopped = if s.stopped { format!("{}. ", tr("The search was stopped")) } else { String::new() };
        self.status =
            format!("{stopped}{}: {}, {}: {}", tr("Found"), self.found.len(), tr("checked"), s.scanned);
        if s.skipped > 0 {
            self.status += &format!(", {}: {}", tr("skipped"), s.skipped);
        }
    }

    pub fn draw(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        if !self.complete {
            self.poll();
        }
        let a = c.area();
        c.fill(a, VIEW);
        self.rows = (a.height as usize).saturating_sub(3).max(1);
        if self.at < self.top {
            self.top = self.at;
        }
        if self.at >= self.top + self.rows {
            self.top = self.at + 1 - self.rows;
        }
        c.fill(Rect { height: 1, ..a }, VIEW_BAR);
        let title = format!("{}: {}  —  {}", tr("Search results"), self.masks, fs::show(&self.root));
        c.text(1, 0, &clip(&title, a.width as usize - 2), VIEW_BAR);
        for (i, f) in self.found.iter().enumerate().skip(self.top).take(self.rows) {
            let y = 1 + (i - self.top) as u16;
            let style = if i == self.at { CURSOR } else { VIEW };
            c.fill(Rect { x: 0, y, width: a.width, height: 1 }, style);
            let mut x = 1;
            if f.group > 0 {
                let mark = format!("{:>4}  ", f.group);
                c.text(x, y, &mark, style);
                x += width(&mark) as u16;
            }
            c.text(x, y, &tail(&f.show(), (a.width as usize).saturating_sub(x as usize + 1)), style);
        }
        let y = a.height.saturating_sub(2);
        c.fill(Rect { x: 0, y, width: a.width, height: 1 }, COMMAND);
        let space = a.width as usize - 2;
        let status = if width(&self.status) > space { clip(&self.status, space) } else { self.status.clone() };
        c.text(1, y, &status, COMMAND);
        key_bar(c, a.height - 1, &KEYS);
        None
    }
}
