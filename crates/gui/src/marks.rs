//! Marked files: their list in a file or in the clipboard, only them, one after another,
//! and the differences of both panels with everything below.

use crate::app::{background, App};
use crate::dialogs::Dialog;
use commander_core::i18n::tr;
use commander_core::panel::Tab;
use commander_core::selection::{self, Picked};
use commander_core::sync::{self, Action, Options};
use commander_core::vfs::{self, Location};
use commander_core::{clip, fs};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

thread_local! {
    /// The file that was used last.
    static LAST: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// Ends the comparison that still runs.
    static CANCEL: RefCell<Arc<AtomicBool>> = RefCell::default();
}

/// A window is not for thousands of lines.
const LINES: usize = 500;

fn part(title: &str, lines: Vec<String>) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let more = lines.len().saturating_sub(LINES);
    let mut text = format!("{}: {}\n{}\n", tr(title), lines.len(), lines[..lines.len() - more].join("\n"));
    if more > 0 {
        text += &format!("… {}: {more}\n", tr("more"));
    }
    text
}

/// What was not found; the reasons stand apart.
fn told(p: &Picked) -> String {
    let missing = part("Not in this list", p.missing.iter().map(|p| fs::show(p)).collect());
    let ambiguous = part("Several files have this name", p.ambiguous.clone());
    [missing, ambiguous].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}

impl App {
    /// Changes the marks, also of files that are not shown at the moment.
    fn mark_all<T>(self: &Rc<Self>, side: usize, f: impl FnOnce(&mut Tab) -> T) -> T {
        let res = {
            let cfg = self.cfg.borrow();
            self.with_tab_mut(side, |t| {
                t.only_marked = false;
                t.arrange(&cfg.settings);
                f(t)
            })
        };
        self.sync(side);
        res
    }

    pub fn show_marked(self: &Rc<Self>) {
        let side = self.active.get();
        let done = {
            let cfg = self.cfg.borrow();
            self.with_tab_mut(side, |t| {
                t.only_marked = !t.only_marked;
                let on = t.only_marked;
                t.arrange(&cfg.settings);
                on == t.only_marked
            })
        };
        self.bump();
        self.sync(side);
        if !done {
            self.toast(tr("No files are selected"));
        }
    }

    pub fn to_marked(self: &Rc<Self>, back: bool) {
        let side = self.active.get();
        let to = self.with_tab_mut(side, |t| {
            let to = t.next_marked(back);
            t.cursor = to.unwrap_or(t.cursor);
            to
        });
        if to.is_none() {
            return self.toast(tr("No files are selected"));
        }
        self.bump();
        self.sync(side);
    }

    pub fn save_selection(self: &Rc<Self>) {
        let side = self.active.get();
        let dir = self.location(side).work_dir();
        let Some(text) = self.with_tab(side, |t| t.selection()) else {
            return self.toast(tr("No files are selected"));
        };
        let name = dir.file_name().map_or_else(|| "files".into(), fs::show_name);
        Dialog::new(tr("Save the selection to a file"))
            .width(560.0)
            .text(&tr("File"), fs::show(&fs::child(&dir, &format!("{name}.selection.txt"))))
            .buttons(&["Save", "Cancel"])
            .accept(self, move |_, r| {
                if r.text(0).trim().is_empty() {
                    return;
                }
                let path = vfs::resolve_input(&dir, &r.text(0));
                let p = path.clone();
                background(move || fs::exists(&p), move |app, there| {
                    if !there {
                        return write(path, text);
                    }
                    Dialog::new(tr("The file already exists"))
                        .message(fs::show(&path))
                        .danger(true)
                        .buttons(&["Overwrite", "Cancel"])
                        .accept(app, move |_, _| write(path, text));
                });
            });
    }

    pub fn load_selection(self: &Rc<Self>) {
        let side = self.active.get();
        let dir = self.location(side).work_dir();
        // The file under the cursor, if it can be one.
        let current = self.with_tab(side, |t| {
            t.current().filter(|e| !e.is_dir() && e.ext().eq_ignore_ascii_case("txt")).map(|e| e.path.clone())
        });
        let current = current.filter(|_| !self.location(side).is_archive());
        let start = current.or_else(|| LAST.with(|l| l.borrow().clone())).unwrap_or_else(|| dir.clone());
        let bases = [tr("Of the saved folder"), tr("Of the folder in the panel")];
        Dialog::new(tr("Load a selection from a file"))
            .width(560.0)
            .text(&tr("File"), fs::show(&start))
            .combo(&tr("Relative paths are"), &bases, 0)
            .buttons(&["Load", "Cancel"])
            .accept(self, move |_, r| {
                let path = vfs::resolve_input(&dir, &r.text(0));
                let here = r.index(1) == 1;
                let p = path.clone();
                background(move || selection::read(&p), move |app, res| match res {
                    Ok(text) => {
                        LAST.with(|l| *l.borrow_mut() = Some(path));
                        app.take_selection(side, &text, here);
                    }
                    Err(e) => app.io_error(&path, &e),
                });
            });
    }

    pub fn paste_selection(self: &Rc<Self>) {
        let files = clip::files().map(|(f, _)| f.iter().map(|p| fs::show(p)).collect::<Vec<_>>().join("\n"));
        match files.or_else(clip::text).filter(|t| !t.trim().is_empty()) {
            Some(text) => self.take_selection(self.active.get(), &text, false),
            None => self.toast(tr("There is no list of files in the clipboard")),
        }
    }

    fn take_selection(self: &Rc<Self>, side: usize, text: &str, here: bool) {
        let p = self.mark_all(side, |t| t.select_listed(text, here));
        let marked = format!("{}: {}", tr("Selected"), p.marked);
        let rest = told(&p);
        if rest.is_empty() {
            return self.toast(marked);
        }
        Dialog::new(tr("Not everything was found")).message(marked).report(rest).buttons(&["OK"]).show(self, |_, _| {});
    }

    /// Marks what is different in the folders of both panels and in all below.
    pub fn compare_deep(self: &Rc<Self>) {
        let places = [self.location(0), self.location(1)];
        let [Location::Local(left), Location::Local(right)] = places.clone() else {
            return self.toast(tr("Both panels must show folders"));
        };
        if let Some(why) = sync::refuse(&left, &right) {
            return self.error(why);
        }
        Dialog::new(tr("Mark differences with subfolders"))
            .message(tr("Files that are only on one side or newer there are marked, and the folders that have them"))
            .check(&tr("By contents"), false)
            .check(&tr("Ignore the date"), false)
            .buttons(&["Compare", "Cancel"])
            .accept(self, move |app, r| {
                let opt = Options { by_content: r.checked(0), ignore_date: r.checked(1), newer: true, ..Default::default() };
                let cancel = Arc::new(AtomicBool::new(false));
                CANCEL.with(|c| c.replace(cancel.clone()).store(true, Ordering::Relaxed));
                app.toast(tr("Comparing…"));
                let c = cancel.clone();
                let work = move || sync::scan(&left, &right, &opt, None, &c, &AtomicU64::new(0));
                background(work, move |app, res| {
                    // Another comparison or another folder has taken its place.
                    if cancel.load(Ordering::Relaxed) || [app.location(0), app.location(1)] != places {
                        return;
                    }
                    let items = match res {
                        Ok(s) => s.items,
                        Err(e) => return app.error(commander_core::ops::describe(&e)),
                    };
                    let of = |to: Action| -> Vec<PathBuf> {
                        items.iter().filter(|i| i.action == to || i.action == Action::Conflict).map(|i| i.rel.clone()).collect()
                    };
                    let found = [of(Action::ToRight), of(Action::ToLeft)];
                    let mut count = 0;
                    for (side, places) in found.iter().enumerate() {
                        app.mark_all(side, |t| t.select_below(places));
                        count += places.len();
                    }
                    let unread = items.iter().filter(|i| i.action == Action::Unchecked);
                    let unread = part("Not checked", unread.map(|i| format!("{} · {}", fs::show(&i.rel), i.note.text())).collect());
                    let text = match count {
                        0 => tr("There are no differences"),
                        _ => format!("{}: {} ← → {}", tr("Differences"), found[0].len(), found[1].len()),
                    };
                    if unread.is_empty() {
                        return app.toast(text);
                    }
                    Dialog::new(tr("Mark differences with subfolders")).message(text).report(unread).buttons(&["OK"]).show(app, |_, _| {});
                });
            });
    }
}

fn write(path: PathBuf, text: String) {
    let p = path.clone();
    background(move || fs::write(&p, text), move |app, res| match res {
        Ok(()) => {
            app.toast(format!("{}: {}", tr("Saved"), fs::show(&path)));
            LAST.with(|l| *l.borrow_mut() = Some(path));
            app.refresh(0);
            app.refresh(1);
        }
        Err(e) => app.io_error(&path, &e),
    });
}
