//! Search for files: a dialog and a page with the results.

use crate::app::{App, Page};
use crate::dialog::Dialog;
use crate::draw::{clip, key_bar, tail, width, Canvas};
use crate::theme::*;
use commander_core::search::{Params, Search};
use commander_core::{tr, vfs, Location};
use ratatui::layout::Rect;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const KEYS: [&str; 10] = ["", "", "View", "Edit", "To panel", "", "", "Stop", "", "Close"];

pub struct Find {
    search: Search,
    root: PathBuf,
    masks: String,
    found: Vec<PathBuf>,
    status: String,
    at: usize,
    top: usize,
    rows: usize,
}

impl Find {
    pub fn ask(app: &mut App, dir: &Path) {
        Dialog::new(tr("Search for files"))
            .text(&tr("Search in"), &dir.display().to_string())
            .text(&tr("File masks"), "*")
            .text(&tr("Containing text"), "")
            .check(&tr("Subdirectories"), true)
            .check(&tr("Hidden files"), true)
            .check(&tr("Match case"), false)
            .check(&tr("Regular expression"), false)
            .buttons(&["Start", "Cancel"])
            .accept(app, |app, r| {
                let root = vfs::resolve_input(&app.work_dir(), &r.text(0));
                if !root.is_dir() {
                    let text = tr("The path does not exist");
                    return app.error(format!("{}\n{text}", root.display()));
                }
                let params = Params {
                    roots: vec![root.clone()],
                    masks: r.text(1),
                    text: r.text(2),
                    text_case: r.checked(5),
                    text_regex: r.checked(6),
                    subdirs: r.checked(3),
                    hidden: r.checked(4),
                    min_size: None,
                    max_size: None,
                    newer: None,
                    older: None,
                };
                match Search::start(params) {
                    Ok(search) => app.pages.push(Page::Find(Find {
                        search,
                        root,
                        masks: r.text(1),
                        found: Vec::new(),
                        status: String::new(),
                        at: 0,
                        top: 0,
                        rows: 1,
                    })),
                    Err(e) => app.error(e),
                }
            });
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
                if let Some(p) = current.filter(|p| p.is_file()) {
                    if name == "F3" { app.view(&p) } else { app.edit(&p) }
                }
            }
            "Enter" => {
                if let Some(p) = current {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                    let dir = p.parent().unwrap_or(&p).to_path_buf();
                    app.go(app.active, Location::Local(dir), name);
                    return false;
                }
            }
            "F5" if !self.found.is_empty() => {
                let location = Location::Results {
                    title: format!("{}: {}", tr("Search results"), self.masks),
                    items: Arc::new(self.found.clone()),
                    origin: self.root.clone(),
                };
                app.go(app.active, location, None);
                return false;
            }
            _ => {}
        }
        true
    }

    pub fn draw(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        let s = self.search.poll(self.found.len());
        self.found.extend(s.found);
        self.status = if s.finished {
            format!("{}: {}, {}: {}", tr("Found"), self.found.len(), tr("checked"), s.scanned)
        } else {
            format!("{}: {}   {}", tr("Found"), self.found.len(), s.current)
        };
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
        let title = format!("{}: {}  —  {}", tr("Search results"), self.masks, self.root.display());
        c.text(1, 0, &clip(&title, a.width as usize - 2), VIEW_BAR);
        for (i, p) in self.found.iter().enumerate().skip(self.top).take(self.rows) {
            let y = 1 + (i - self.top) as u16;
            let style = if i == self.at { CURSOR } else { VIEW };
            c.fill(Rect { x: 0, y, width: a.width, height: 1 }, style);
            c.text(1, y, &tail(&p.display().to_string(), a.width as usize - 2), style);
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
