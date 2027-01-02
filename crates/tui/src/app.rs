//! State and event loop of the console version.

use crate::dialog::{Dialog, Line, Outcome, Reply};
use crate::draw::{Canvas, Layout};
use crate::editor::Editor;
use crate::find::Find;
use crate::menu::{self, Menu, MENUS};
use crate::viewer::{Series, Viewer};
use crate::{keys, Screen};
use commander_core::config::{Config, SavedPanel, SavedTab, ViewMode};
use commander_core::drives::{self, Drive};
use commander_core::ops::{Exists, Job, Op, Phase, Progress, Question};
use commander_core::panel::{Load, Loaded, Panel, Tab};
use commander_core::sort::SortKey;
use commander_core::view::FileView;
use commander_core::watch::Watcher;
use commander_core::ssh::{self, Given, Problem};
use commander_core::{archive, format, fs, fsutil, i18n, network, tr, vfs, Entry, Location};
use crossterm::event::{Event, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

type After = Box<dyn FnOnce(&mut App, &Progress)>;
/// Work for the main thread that other threads have prepared.
pub type Task = Box<dyn FnOnce(&mut App) + Send>;

pub struct Running {
    pub op: Op,
    pub background: bool,
    after: Option<After>,
    asking: bool,
}

/// Something that covers the panels.
pub enum Page {
    View(Viewer),
    Edit(Editor),
    Find(Find),
}

pub struct App {
    pub cfg: Config,
    pub panels: [Panel; 2],
    pub active: usize,
    pub command: Line,
    /// Position in the command history while going through it.
    recall: Option<usize>,
    pub dialogs: VecDeque<Dialog>,
    pub menu: Option<Menu>,
    pub pages: Vec<Page>,
    pub ops: Vec<Running>,
    pub drives: Vec<Drive>,
    pub search: Option<String>,
    pub quick: bool,
    quick_file: Option<(PathBuf, FileView)>,
    pub free: [Option<u64>; 2],
    pub top: [usize; 2],
    pub page: [usize; 2],
    pub column: [usize; 2],
    pub layout: Layout,
    pub sender: Sender<Task>,
    logins: network::Logins,
    tasks: Receiver<Task>,
    watcher: Watcher,
    presses: keys::Presses,
    clicked: Option<(Instant, usize, usize)>,
    /// A shell command to be run when the screen can be given away.
    shell: Option<Shell>,
    redraw: bool,
    quit: bool,
    /// Files of archives that are edited.
    pub working: Vec<crate::packed::Working>,
    /// Only the viewer or the editor was asked for.
    single: bool,
}

/// The folder tree is a thing of the windowed version, here the same tab shows files.
pub fn plain(mut panel: Panel) -> Panel {
    panel.tabs.iter_mut().for_each(|t| t.without_tree());
    panel
}

enum Shell {
    Run(String),
    /// Ctrl+O: just look at the output.
    Look,
}

impl App {
    pub fn new(paths: Vec<PathBuf>) -> App {
        let cfg = Config::load();
        i18n::set_language(&cfg.settings.language);
        commander_core::threads::set(cfg.settings.threads);
        format::set_dates(cfg.settings.date_format);
        commander_core::journal::keep(Config::dir().join("history"), cfg.settings.history_days);
        let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut saved = [cfg.tui.left.clone(), cfg.tui.right.clone()];
        for (s, p) in saved.iter_mut().zip(paths) {
            let tab = SavedTab { path: vfs::given(p), ..Default::default() };
            *s = SavedPanel { tabs: vec![tab], ..Default::default() };
        }
        let views = [cfg.tui.view_left, cfg.tui.view_right].map(|v| v.unwrap_or(ViewMode::Columns));
        let panels = [
            Panel::restore(&saved[0], views[0], here.clone()),
            Panel::restore(&saved[1], views[1], here),
        ]
        .map(plain);
        let (sender, tasks) = channel::<Task>();
        let tx = sender.clone();
        let watcher = Watcher::new(move |dirs| {
            let _ = tx.send(Box::new(move |app: &mut App| {
                for side in 0..2 {
                    let hit = app.tab(side).location.local().is_some_and(|d| dirs.contains(d));
                    if hit {
                        app.refresh(side);
                    }
                }
            }));
        });
        let mut app = App {
            active: cfg.tui.active_right as usize,
            cfg,
            panels,
            command: Line::default(),
            recall: None,
            dialogs: VecDeque::new(),
            menu: None,
            pages: Vec::new(),
            ops: Vec::new(),
            drives: Vec::new(),
            search: None,
            quick: false,
            quick_file: None,
            free: [None; 2],
            top: [0; 2],
            page: [20; 2],
            column: [20; 2],
            layout: Layout::default(),
            sender,
            logins: Default::default(),
            tasks,
            watcher,
            presses: Default::default(),
            clicked: None,
            shell: None,
            redraw: true,
            quit: false,
            working: Vec::new(),
            single: false,
        };
        ssh::set_servers(&app.cfg.servers);
        let tx = app.sender.clone();
        // The list of drives shows it.
        ssh::listen(move |_, _| {
            let _ = tx.send(Box::new(|_: &mut App| {}));
        });
        app.refresh(0);
        app.refresh(1);
        app.load_drives();
        let tx = app.sender.clone();
        commander_core::watch::drives(move || drop(tx.send(Box::new(|app: &mut App| app.load_drives()))));
        app
    }

    /// Opens the viewer or the editor and nothing else.
    pub fn only(&mut self, edit: bool, file: &Path) {
        self.single = true;
        if edit {
            if !file.exists() {
                return self.pages.push(Page::Edit(Editor::empty(file)));
            }
            self.edit(file);
        } else {
            self.view(file);
        }
    }

    pub fn save(&mut self) {
        if self.single {
            return;
        }
        // The windowed version may have been used meanwhile.
        let disk = Config::load();
        self.cfg.keep_up(&disk);
        self.cfg.gui = disk.gui;
        // Computers are added only there.
        self.cfg.servers = disk.servers;
        self.cfg.tui.left = self.panels[0].save();
        self.cfg.tui.right = self.panels[1].save();
        self.cfg.tui.view_left = Some(self.panels[0].view);
        self.cfg.tui.view_right = Some(self.panels[1].view);
        self.cfg.tui.active_right = self.active == 1;
        if let Err(e) = self.cfg.save() {
            eprintln!("{}: {e}", Config::dir().display());
        }
    }

    pub fn tab(&self, side: usize) -> &Tab {
        self.panels[side].tab()
    }

    pub fn tab_mut(&mut self, side: usize) -> &mut Tab {
        self.panels[side].tab_mut()
    }

    pub fn current(&self) -> Option<&Entry> {
        self.tab(self.active).current()
    }

    pub fn targets(&self) -> Vec<Entry> {
        self.tab(self.active).targets().into_iter().cloned().collect()
    }

    pub fn work_dir(&self) -> PathBuf {
        self.tab(self.active).location.work_dir()
    }

    // ------------------------------------------------------------ Main loop

    pub fn run(&mut self, screen: &mut Screen) -> io::Result<()> {
        let mut last = Instant::now();
        while !self.quit {
            self.tick();
            if let Some(shell) = self.shell.take() {
                self.use_shell(shell)?;
                screen.clear()?;
                self.redraw = true;
            }
            if self.single && self.pages.is_empty() && self.dialogs.is_empty() {
                break;
            }
            // Progress and background searches change without any input.
            let live = !self.ops.is_empty()
                || matches!(self.pages.last(), Some(Page::Find(_)))
                || matches!(self.pages.last(), Some(Page::View(v)) if !v.is_ready());
            if self.redraw || live && last.elapsed() > Duration::from_millis(100) {
                self.redraw = false;
                last = Instant::now();
                self.draw(screen)?;
            }
            let busy = live || self.panels.iter().any(|p| p.tabs.iter().any(|t| t.is_loading()));
            let wait = Duration::from_millis(if busy { 15 } else { 100 });
            if crossterm::event::poll(wait)? {
                // Everything that has come is handled before drawing.
                loop {
                    let event = crossterm::event::read()?;
                    self.event(event);
                    self.redraw = true;
                    let more = crossterm::event::poll(Duration::ZERO)?;
                    if self.quit || self.shell.is_some() || !more {
                        break;
                    }
                }
            }
        }
        for r in &self.ops {
            r.op.cancel();
        }
        Ok(())
    }

    /// Takes what the background threads have done.
    pub fn tick(&mut self) {
        while let Ok(task) = self.tasks.try_recv() {
            task(self);
            self.redraw = true;
        }
        self.poll_ops();
    }

    fn draw(&mut self, screen: &mut Screen) -> io::Result<()> {
        screen.draw(|frame| {
            let mut canvas = Canvas { buf: frame.buffer_mut() };
            if let Some(at) = self.paint(&mut canvas) {
                frame.set_cursor_position(at);
            }
        })?;
        Ok(())
    }

    /// Draws everything and returns the place of the text cursor.
    pub fn paint(&mut self, c: &mut Canvas) -> Option<(u16, u16)> {
        let mut cursor = match self.pages.last_mut() {
            Some(Page::View(v)) => v.draw(c),
            Some(Page::Edit(e)) => e.draw(c),
            Some(Page::Find(f)) => f.draw(c),
            None => self.draw_main(c),
        };
        if let Some(m) = &mut self.menu {
            m.draw(c);
            cursor = None;
        }
        self.draw_progress(c);
        if let Some(d) = self.dialogs.front_mut() {
            cursor = d.draw(c);
        }
        cursor
    }

    pub fn event(&mut self, e: Event) {
        match e {
            Event::Key(k) => {
                if let Some(k) = self.presses.filter(k) {
                    self.key(k);
                }
            }
            Event::Mouse(m) => self.mouse(m),
            Event::Paste(text) => match (self.dialogs.front_mut(), self.pages.last_mut()) {
                (Some(d), _) => {
                    d.paste(&text);
                    d.changed();
                }
                (_, Some(Page::Edit(e))) => e.paste(&text),
                (_, Some(_)) => {}
                _ => self.command.insert(&text),
            },
            _ => {}
        }
    }

    fn close_dialog(&mut self, outcome: Outcome) {
        let Outcome::Press(button) = outcome else { return };
        let Some(d) = self.dialogs.pop_front() else { return };
        if let Some(done) = d.done {
            done(self, Reply { button, fields: d.fields });
        }
    }

    fn key(&mut self, k: KeyEvent) {
        let name = keys::name(&k);
        if let Some(d) = self.dialogs.front_mut() {
            let outcome = d.key(&k);
            d.changed();
            return self.close_dialog(outcome);
        }
        if let Some(m) = &mut self.menu {
            if let Err(chosen) = m.key(&name) {
                self.menu_closed(chosen);
            }
            return;
        }
        // An operation in the foreground takes the keys.
        let running = self.ops.iter_mut().find(|r| {
            !r.background && r.op.started.elapsed() > Duration::from_millis(250)
        });
        if let Some(r) = running {
            match name.as_str() {
                "Esc" | "F10" => {
                    let op = r.op.clone();
                    let was_paused = op.is_paused();
                    op.set_paused(true);
                    return Dialog::new(op.title.clone())
                        .message(tr("Stop the operation?"))
                        .buttons(&["Stop", "Continue"])
                        .show(self, move |_, r| {
                            if r.button == 0 {
                                op.cancel();
                            }
                            op.set_paused(was_paused);
                        });
                }
                "P" | "Space" => r.op.set_paused(!r.op.is_paused()),
                "B" => r.background = true,
                _ => {}
            }
            return;
        }
        if let Some(page) = self.pages.pop() {
            // The page gets the application, so it is taken out for a moment.
            let at = self.pages.len();
            let stays = match page {
                Page::View(mut v) => v.key(self, &k, &name).then_some(Page::View(v)),
                Page::Edit(mut e) => e.key(self, &k, &name).then_some(Page::Edit(e)),
                Page::Find(mut f) => f.key(self, &name).then_some(Page::Find(f)),
            };
            if let Some(page) = stays {
                // It may have opened another page above itself.
                self.pages.insert(at, page);
            }
            return;
        }
        self.panel_key(&k, &name);
    }

    fn menu_closed(&mut self, chosen: Option<&'static str>) {
        if let (Some(m), Some(name)) = (self.menu.take(), chosen) {
            self.menu_command(m.open, name);
        }
    }

    // ------------------------------------------------------------ Panels

    fn panel_key(&mut self, k: &KeyEvent, name: &str) {
        if self.search.is_some() && self.search_key(k, name) {
            return;
        }
        let side = self.active;
        let brief = self.panels[side].view == ViewMode::Brief;
        let page = (self.page[side].saturating_sub(1)).max(1) as isize;
        let column = self.column[side].max(1) as isize;
        let empty = self.command.text.is_empty();
        let far = isize::MAX / 2;
        match name {
            "Up" => self.step(-1, false),
            "Down" => self.step(1, false),
            // To the next column, or to the ends of the list if there is only one.
            "Left" if empty => self.step(if brief { -column } else { -far }, false),
            "Right" if empty => self.step(if brief { column } else { far }, false),
            "PgUp" => self.step(-page, false),
            "PgDn" => self.step(page, false),
            "Home" if empty => self.step(-far, false),
            "End" if empty => self.step(far, false),
            "Shift+Up" => self.step(-1, true),
            "Shift+Down" => self.step(1, true),
            "Shift+PgUp" => self.step(-page, true),
            "Shift+PgDn" => self.step(page, true),
            "Shift+Home" => self.step(-far, true),
            "Shift+End" => self.step(far, true),
            "Tab" | "Shift+Tab" => self.active = 1 - side,
            // Ctrl+Ins is what some terminals send instead of Ins.
            "Ins" | "Ctrl+Ins" => {
                let t = self.tab_mut(side);
                t.toggle(t.cursor);
                t.move_cursor(1);
            }
            "Enter" => {
                let line = self.command.string();
                if line.trim().is_empty() {
                    self.open_current();
                } else {
                    self.run_line(line.trim());
                }
            }
            "Esc" => {
                self.command = Line::default();
                self.recall = None;
            }
            "Backspace" if empty => self.go_parent(side),
            "Ctrl+Up" => self.recall_command(true),
            "Ctrl+Down" => self.recall_command(false),
            "+" if empty => self.command("SelectGroup"),
            "-" if empty => self.command("UnselectGroup"),
            "\\" if empty => self.command("UnselectGroup"),
            "*" if empty => self.command("Invert"),
            _ => {
                if let Some(c) = menu::by_key(name) {
                    // Del and Ctrl+A edit the command line if it has a text.
                    if empty || !matches!(name, "Del" | "Ctrl+A" | "Ctrl+W" | "Ctrl+U") {
                        return self.command(c.name);
                    }
                }
                if let Some(n) = name.strip_prefix("Alt+").and_then(|n| n.parse::<usize>().ok()) {
                    if (1..=self.panels[side].tabs.len()).contains(&n) {
                        self.panels[side].active = n - 1;
                        self.show_tab(side);
                    }
                    return;
                }
                self.command.fresh = false;
                self.command.key(k);
            }
        }
    }

    fn step(&mut self, by: isize, mark: bool) {
        let t = self.panels[self.active].tab_mut();
        let from = t.cursor;
        t.move_cursor(by);
        if mark {
            let on = t.row(from).is_some_and(|e| !e.selected);
            if by.abs() == 1 {
                return t.set_selected(from, on);
            }
            for i in from.min(t.cursor)..=from.max(t.cursor) {
                t.set_selected(i, on);
            }
        }
    }

    fn search_key(&mut self, k: &KeyEvent, name: &str) -> bool {
        let Some(mut text) = self.search.take() else { return false };
        let t = self.panels[self.active].tab_mut();
        let n = t.rows.len().max(1);
        match name {
            "Esc" => return true,
            "Backspace" => {
                text.pop();
            }
            "Down" | "Ctrl+S" | "Alt+S" => {
                if let Some(i) = t.quick_find(&text, (t.cursor + 1) % n, false) {
                    t.cursor = i;
                }
            }
            "Up" => {
                if let Some(i) = t.quick_find(&text, (t.cursor + n - 1) % n, true) {
                    t.cursor = i;
                }
            }
            _ => {
                let Some(c) = keys::typed(k) else { return false };
                let longer = format!("{text}{c}");
                if let Some(i) = t.quick_find(&longer, t.cursor, false) {
                    t.cursor = i;
                    text = longer;
                }
            }
        }
        self.search = Some(text);
        true
    }

    fn recall_command(&mut self, older: bool) {
        let list = &self.cfg.command_history;
        self.recall = match (self.recall, older) {
            (None, true) if !list.is_empty() => Some(0),
            (Some(i), true) => Some((i + 1).min(list.len().saturating_sub(1))),
            (Some(i), false) if i > 0 => Some(i - 1),
            _ => None,
        };
        let text = self.recall.and_then(|i| list.get(i)).cloned().unwrap_or_default();
        self.command = Line::new(&text);
        self.command.fresh = false;
    }

    fn mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        let down = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        if let Some(d) = self.dialogs.front_mut() {
            match m.kind {
                MouseEventKind::ScrollDown => d.wheel(true),
                MouseEventKind::ScrollUp => d.wheel(false),
                _ if down => {
                    let outcome = d.click(x, y);
                    d.changed();
                    self.close_dialog(outcome);
                }
                _ => {}
            }
            return;
        }
        if let Some(menu) = &mut self.menu {
            if down {
                if let Err(chosen) = menu.click(x, y) {
                    self.menu_closed(chosen);
                }
            }
            return;
        }
        if let Some(page) = self.pages.last_mut() {
            let by = match m.kind {
                MouseEventKind::ScrollDown => 3,
                MouseEventKind::ScrollUp => -3,
                _ => {
                    match page {
                        Page::Edit(e) if down => e.click(x, y),
                        Page::Find(f) if down => f.click(y),
                        _ => {}
                    }
                    return;
                }
            };
            match page {
                Page::View(v) => v.scroll(by),
                Page::Edit(e) => e.scroll(by),
                Page::Find(f) => f.scroll(by),
            }
            return;
        }
        if down && y == 0 {
            let mut menu = Menu::new(0);
            // The titles are known only after drawing.
            let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect {
                x: 0,
                y: 0,
                width: self.layout.command.width.max(1),
                height: self.layout.keys.y.max(4) + 1,
            });
            menu.draw(&mut Canvas { buf: &mut buf });
            if menu.click(x, y).is_ok() {
                self.menu = Some(menu);
            }
            return;
        }
        if down && y == self.layout.keys.y && self.layout.keys.width > 0 {
            let i = x as usize * 10 / self.layout.keys.width as usize;
            if let Some(c) = menu::by_key(&format!("F{}", i.min(9) + 1)) {
                self.command(c.name);
            }
            return;
        }
        let at = (x, y).into();
        let Some(side) = (0..2).find(|&s| self.layout.panels[s].contains(at)) else { return };
        match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let by = if m.kind == MouseEventKind::ScrollDown { 3 } else { -3 };
                self.tab_mut(side).move_cursor(by);
            }
            MouseEventKind::Down(button) => {
                if self.quick && side != self.active {
                    return;
                }
                self.active = side;
                self.search = None;
                let list = self.layout.lists[side];
                if y + 1 == list.y {
                    return self.click_header(side, x);
                }
                if !list.contains(at) {
                    return;
                }
                let mut row = self.top[side] + (y - list.y) as usize;
                if self.panels[side].view == ViewMode::Brief && x - list.x > (list.width - 1) / 2 {
                    row += list.height as usize;
                }
                let t = self.panels[side].tab_mut();
                if row >= t.rows.len() {
                    return;
                }
                t.cursor = row;
                if button == MouseButton::Right {
                    return t.toggle(row);
                }
                let twice = self.clicked.is_some_and(|(when, s, r)| {
                    when.elapsed() < Duration::from_millis(450) && (s, r) == (side, row)
                });
                self.clicked = (!twice).then(|| (Instant::now(), side, row));
                if twice {
                    self.open_current();
                }
            }
            _ => {}
        }
    }

    fn click_header(&mut self, side: usize, x: u16) {
        let list = self.layout.lists[side];
        let right = list.right() - x;
        let key = if self.panels[side].view == ViewMode::Brief {
            SortKey::Name
        } else if list.width > 44 {
            if right <= 16 {
                SortKey::Date
            } else if right <= 26 {
                SortKey::Size
            } else {
                SortKey::Name
            }
        } else if right <= 9 {
            SortKey::Size
        } else {
            SortKey::Name
        };
        self.sort(side, key);
    }

    pub fn sort(&mut self, side: usize, key: SortKey) {
        let set = self.cfg.settings.clone();
        self.tab_mut(side).sort_by(key, &set);
    }

    // ------------------------------------------------------------ Navigation

    pub fn load(&mut self, load: Load) {
        let tx = self.sender.clone();
        std::thread::spawn(move || {
            let dir = load.location.work_dir();
            let loaded = load.run();
            let free = fsutil::free_space(&dir);
            let _ = tx.send(Box::new(move |app: &mut App| app.finish_load(loaded, free)));
        });
    }

    fn finish_load(&mut self, loaded: Loaded, free: Option<u64>) {
        let id = loaded.id();
        // The panels may have been swapped meanwhile.
        let found = (0..2).find_map(|s| {
            self.panels[s].tabs.iter().position(|t| t.owns(id)).map(|i| (s, i))
        });
        let Some((side, i)) = found else { return };
        let (target, near) = (loaded.location().clone(), loaded.near());
        let tab = &mut self.panels[side].tabs[i];
        let moved = !tab.is_loaded() || tab.location != target;
        match tab.finish(loaded, &self.cfg.settings) {
            Ok(_) => {
                self.logins.done();
                if i == self.panels[side].active {
                    self.free[side] = free;
                    if let Some(dir) = target.local().filter(|_| moved) {
                        self.cfg.remember_dir(dir);
                    }
                }
            }
            Err(e) => {
                if i == self.panels[side].active && self.tab(side).location == target {
                    self.free[side] = free;
                }
                self.load_failed(side, target, e, near);
            }
        }
        let dirs: Vec<PathBuf> =
            (0..2).filter_map(|s| self.tab(s).location.local().map(Path::to_path_buf)).collect();
        self.watcher.set(&dirs.iter().map(PathBuf::as_path).collect::<Vec<_>>());
    }

    fn load_failed(&mut self, side: usize, target: Location, e: io::Error, near: Option<Location>) {
        if archive::needs_password(&e) {
            let Location::Archive { file, .. } = &target else { return };
            // It may be an archive inside of the one that is shown.
            let file = archive::locked(&e).unwrap_or(file).to_path_buf();
            return Dialog::new(tr("Password required"))
                .message(archive::password_request(&file))
                .password(&tr("Password"))
                .buttons(&["OK", "Cancel"])
                .accept(self, move |app, r| {
                    archive::set_password(&file, &r.text(0));
                    app.go(side, target, None);
                });
        }
        let dir = target.work_dir();
        let same = self.tab(side).location == target;
        if let (Some(name), Some(problem)) = (fs::computer(&dir), ssh::problem(&e).cloned()) {
            // Only somebody who wants to go there is asked for a password.
            if same && self.tab(side).is_loaded() {
                return self.error(format!("{name}\n{}", fs::explain(&problem)));
            }
            if same {
                self.tab_mut(side).lose(commander_core::ops::describe(&e));
                if !matches!(problem, Problem::NeedSecret { .. } | Problem::NewKey { .. }) {
                    return;
                }
            }
            return self.not_connected(side, name, Some(target), Given::default(), problem);
        }
        if !(same && self.tab(side).is_loaded()) && self.logins.wanted(&dir, &e) {
            let tx = self.sender.clone();
            std::thread::spawn(move || {
                let res = network::login(&dir, 0);
                let _ = tx.send(Box::new(move |app: &mut App| match res {
                    Ok(true) => app.go(side, target, None),
                    Ok(false) => app.logins.done(),
                    Err(e) => app.io_error(&dir, &e),
                }));
            });
            return;
        }
        if same && !self.tab(side).is_loaded() {
            // The place of the tab, which may come back. Files must not go to another
            // folder only because that one is there.
            return self.tab_mut(side).lose(commander_core::ops::describe(&e));
        }
        if fs::is_remote(&dir) {
            // Nobody has looked whether it exists; it may be a file.
            self.io_error(&dir, &e);
            if let Some((up, name)) = target.parent() {
                self.go(side, up, Some(name));
            }
            return;
        }
        let t = self.tab(side);
        if !same && drives::is_network(&dir) {
            if let Some((up, name)) = vfs::above(&target, near) {
                if e.kind() != io::ErrorKind::NotADirectory {
                    self.io_error(&dir, &e);
                }
                return self.go(side, up, name);
            }
        } else if let Some(near) = near.filter(|_| same || !t.is_loaded()) {
            // The directory has disappeared: the nearest one that exists.
            if same && !dir.starts_with(near.work_dir()) {
                // Not only the folder, but the whole drive.
                return self.tab_mut(side).lose(commander_core::ops::describe(&e));
            }
            if near != target {
                return self.go(side, near, None);
            }
        }
        self.io_error(Path::new(&target.display()), &e);
    }

    /// Goes to a drive of another computer; connects if that is needed.
    pub fn visit(&mut self, side: usize, name: String, to: Option<Location>, given: Given) {
        let tx = self.sender.clone();
        std::thread::spawn(move || {
            let res = ssh::connect(&name, &given).map_err(io::Error::from).and_then(|()| match to.clone() {
                Some(to) => Ok(to),
                None => fs::start_dir(&name).map(Location::Local),
            });
            let _ = tx.send(Box::new(move |app: &mut App| match res {
                Ok(to) => app.go(side, to, None),
                Err(e) => match ssh::problem(&e).cloned() {
                    Some(p) => app.not_connected(side, name, to, given, p),
                    None => app.io_error(&fs::root_of(&name), &e),
                },
            }));
        });
    }

    fn not_connected(&mut self, side: usize, name: String, to: Option<Location>, mut given: Given, p: Problem) {
        let whose = ssh::server(&name).map(|s| format!("{name}  ({})", s.address())).unwrap_or(name.clone());
        match p {
            Problem::NeedSecret { passphrase, wrong } => {
                let title = if passphrase { "The key has a passphrase" } else { "Password required" };
                let wrong = if wrong { format!("\n{}", tr("It was wrong, try again")) } else { String::new() };
                Dialog::new(tr(title))
                    .message(whose + &wrong)
                    .password(&tr(if passphrase { "Passphrase" } else { "Password" }))
                    .buttons(&["Connect", "Cancel"])
                    .accept(self, move |app, r| {
                        given.secret = Some(r.text(0));
                        app.visit(side, name, to, given);
                    });
            }
            Problem::NewKey { kind, fingerprint } => {
                let text = tr("This computer is not known yet. Make sure that this is the fingerprint of its key:");
                Dialog::new(tr("Connect to a new computer?"))
                    .message(format!("{whose}\n\n{text}\n\n{kind}\n{fingerprint}"))
                    .buttons(&["Trust and connect", "Cancel"])
                    .accept(self, move |app, _| {
                        given.trust = Some(fingerprint);
                        app.visit(side, name, to, given);
                    });
            }
            Problem::ChangedKey { fingerprint, line } => {
                let text = tr("The key of the computer is not the one that is known. Another computer may be pretending to be it, so there is no connection. If the key has really been changed, remove the old one from the file ~/.ssh/known_hosts.");
                self.error(format!("{whose}\n\n{text}\n\n{fingerprint}\n{}: {line}", tr("Line")));
            }
            p => self.error(format!("{whose}\n\n{}", fs::explain(&p))),
        }
    }

    pub fn go(&mut self, side: usize, location: Location, focus: Option<String>) {
        self.search = None;
        let p = &mut self.panels[side];
        if p.tab().locked && p.tab().location != location {
            p.open_tab(location.clone());
        }
        let load = p.tab_mut().begin(location, focus);
        self.load(load);
    }

    /// The user wants to see the folder again, also after a lost connection.
    pub fn try_again(&mut self, side: usize) {
        ssh::try_again();
        let here = self.tab(side).location.clone();
        match fs::computer(&here.work_dir()).filter(|_| self.tab(side).problem().is_some()) {
            Some(name) => self.visit(side, name, Some(here), Given::default()),
            None => self.refresh(side),
        }
    }

    pub fn refresh(&mut self, side: usize) {
        let load = self.tab_mut(side).refresh();
        self.load(load);
    }

    pub fn refresh_on(&mut self, side: usize, name: String) {
        let mut load = self.tab_mut(side).refresh();
        load.focus_on(name);
        self.load(load);
    }

    pub fn go_parent(&mut self, side: usize) {
        if self.tab(side).problem().is_some() {
            let from = self.tab(side).location.clone();
            let tx = self.sender.clone();
            std::thread::spawn(move || {
                let near = vfs::way_out(&from);
                let _ = tx.send(Box::new(move |app: &mut App| app.go(side, near, None)));
            });
            return;
        }
        if let Some((up, name)) = self.tab(side).location.parent() {
            self.go(side, up, Some(name));
        }
    }

    pub fn show_tab(&mut self, side: usize) {
        self.search = None;
        self.top[side] = 0;
        self.refresh(side);
    }

    fn open_current(&mut self) {
        let side = self.active;
        if self.tab(side).problem().is_some() {
            return self.try_again(side);
        }
        let Some(e) = self.current().cloned() else { return };
        if e.is_parent() {
            return self.go_parent(side);
        }
        match self.tab(side).location.clone() {
            Location::Archive { file, .. } => {
                // An archive in an archive is opened in the same way.
                if e.is_dir() || archive::is_archive(&e.path) {
                    let inner = e.path.to_string_lossy().replace('\\', "/");
                    return self.go(side, Location::Archive { file, inner }, None);
                }
                self.unpack_temporarily(e.path, |app, p| app.launch(&p));
            }
            _ if e.is_dir() => self.go(side, Location::Local(e.path), None),
            _ if archive::is_archive(&e.path) => {
                self.go(side, Location::Archive { file: e.path, inner: String::new() }, None)
            }
            // Programs run here, documents open where the system opens them.
            _ if !fs::is_remote(&e.path) && e.is_executable() && !is_windowed(&e.path) => {
                let line = quote(&fs::show(&e.path));
                self.shell = Some(Shell::Run(line));
            }
            _ => self.launch(&e.path),
        }
    }

    /// Downloads a file of another computer to show it.
    fn download(&mut self, path: &Path, then: impl FnOnce(&mut App, PathBuf) + 'static) {
        let dest = match fsutil::temp_dir() {
            Ok(d) => d,
            Err(e) => return self.error(commander_core::ops::describe(&e)),
        };
        let copy = dest.join(fs::fitting_name(path.file_name().unwrap_or_default(), &dest));
        let job = Job::Copy {
            sources: vec![path.to_path_buf()],
            dest,
            rename: None,
            exists: Exists::Overwrite,
            moving: false,
            options: Default::default(),
        };
        self.run_op(Op::spawn(job), Some(Box::new(move |app, p| {
            if !p.cancelled && copy.is_file() {
                then(app, copy);
            }
        })));
    }

    pub fn launch(&mut self, path: &Path) {
        if fs::is_remote(path) {
            return self.download(path, |app, p| app.launch(&p));
        }
        if let Err(e) = fsutil::open_default(path) {
            self.io_error(path, &e);
        }
    }

    /// A path typed by the user.
    pub fn go_typed(&mut self, side: usize, text: &str) {
        let base = self.tab(side).location.work_dir();
        let path = vfs::resolve_input(&base, text);
        let near = vfs::locate(&path);
        let exact = match &near {
            Location::Local(p) => *p == path,
            _ => true,
        };
        if exact {
            self.go(side, near, None);
        } else if path.is_file() {
            let name = path.file_name().map(fs::show_name);
            self.go(side, near, name);
        } else {
            self.error(format!("{}\n{}", fs::show(&path), tr("The path does not exist")));
        }
    }

    pub fn load_drives(&self) {
        let tx = self.sender.clone();
        std::thread::spawn(move || {
            let list = commander_core::drives::list();
            let _ = tx.send(Box::new(move |app: &mut App| {
                let list = drives::with_computers(list, &app.cfg.servers);
                let list = drives::with_home(list, app.cfg.settings.show_home);
                for side in 0..2 {
                    let dir = app.tab(side).location.work_dir();
                    if app.drives.iter().any(|d| d.has(&dir) && d.is_gone(&list)) {
                        let home = vfs::resolve_input(Path::new("."), "~");
                        app.go(side, Location::Local(home), None);
                    }
                }
                app.drives = list;
            }));
        });
    }

    // ------------------------------------------------------------ Shell

    pub fn run_line(&mut self, line: &str) {
        self.cfg.remember_command(line);
        self.command = Line::default();
        self.recall = None;
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        if word.eq_ignore_ascii_case("cd") {
            let rest = rest.strip_prefix("/d ").or(rest.strip_prefix("/D ")).unwrap_or(rest);
            let to = if rest.is_empty() { "~" } else { rest };
            return self.go_typed(self.active, to);
        }
        if cfg!(windows) && line.len() == 2 && line.ends_with(':') {
            return self.go_typed(self.active, line);
        }
        if word == "exit" && rest.is_empty() {
            return self.command("Quit");
        }
        self.shell = Some(Shell::Run(line.to_string()));
    }

    pub fn look_at_output(&mut self) {
        self.shell = Some(Shell::Look);
    }

    /// Gives the console to a program and takes it back.
    fn use_shell(&mut self, shell: Shell) -> io::Result<()> {
        crate::leave()?;
        let mut out = io::stdout();
        if let Shell::Run(line) = shell {
            let dir = self.work_dir();
            writeln!(out, "{}> {line}", fs::show(&dir))?;
            out.flush()?;
            let status = run_in_shell(&line, &dir);
            match status {
                Ok(s) if !s.success() => {
                    writeln!(out, "\n[{}: {}]", tr("exit code"), s.code().unwrap_or(-1))?
                }
                Err(e) => writeln!(out, "{}", commander_core::ops::describe(&e))?,
                _ => {}
            }
            write!(out, "\n{}", tr("Press any key…"))?;
            out.flush()?;
        }
        crossterm::terminal::enable_raw_mode()?;
        while crossterm::event::poll(Duration::ZERO)? {
            crossterm::event::read()?;
        }
        loop {
            if let Event::Key(k) = crossterm::event::read()? {
                if self.presses.filter(k).is_some_and(|k| !keys::name(&k).is_empty()) {
                    break;
                }
            }
        }
        crossterm::terminal::disable_raw_mode()?;
        writeln!(out)?;
        crate::enter()?;
        self.refresh(0);
        self.refresh(1);
        Ok(())
    }

    // ------------------------------------------------------------ Operations

    pub fn start_job(&mut self, job: Job) {
        self.run_op(Op::spawn(job), None);
    }

    pub fn run_op(&mut self, op: Op, after: Option<After>) {
        self.ops.push(Running { op, after, background: false, asking: false });
    }

    /// Extracts one file of the shown archive to look at it.
    pub fn unpack_temporarily(
        &mut self,
        inner: PathBuf,
        then: impl FnOnce(&mut App, PathBuf) + 'static,
    ) {
        if let Location::Archive { file, inner: base } = self.tab(self.active).location.clone() {
            self.unpack_from(file, base, inner, then);
        }
    }

    pub fn unpack_from(
        &mut self,
        file: PathBuf,
        base: String,
        inner: PathBuf,
        then: impl FnOnce(&mut App, PathBuf) + 'static,
    ) {
        let dest = match fsutil::temp_dir() {
            Ok(d) => d,
            Err(e) => return self.error(commander_core::ops::describe(&e)),
        };
        let pick = inner.to_string_lossy().replace('\\', "/");
        let name = pick.rsplit('/').next().unwrap_or_default();
        // Some names are not possible on the disk.
        let result = dest.join(archive::safe_path(name).unwrap_or_else(|| name.into()));
        let job = Job::Extract {
            file,
            base,
            picks: vec![pick],
            dest,
            exists: Exists::Overwrite,
            moving: false,
        };
        let after: After = Box::new(move |app, p| {
            if !p.cancelled && result.exists() {
                then(app, result);
            }
        });
        self.run_op(Op::spawn(job), Some(after));
    }

    pub fn poll_ops(&mut self) {
        self.put_back_saved();
        let mut i = 0;
        while i < self.ops.len() {
            let p = self.ops[i].op.snapshot();
            if p.phase == Phase::Finished {
                let r = self.ops.remove(i);
                self.op_finished(r, p);
                self.redraw = true;
                continue;
            }
            if let (Some(q), false) = (p.question, self.ops[i].asking) {
                self.ops[i].asking = true;
                let op = self.ops[i].op.clone();
                self.ask(op, q);
                self.redraw = true;
            }
            i += 1;
        }
    }

    fn ask(&mut self, op: Op, q: Question) {
        let password = matches!(q, Question::Password { .. });
        let mut d = Dialog::new(q.title()).message(q.text()).error(!password);
        d.buttons = q.buttons().into_iter().map(|b| b.0).collect();
        let input = q.input();
        if let Some(text) = &input {
            d = if password { d.password(&q.label()) } else { d.text(&q.label(), text) };
        }
        d.show(self, move |app, r| {
            let typed = input.is_some().then(|| r.text(0));
            let answer = q.decide(r.button, typed.as_deref());
            op.answer(answer);
            for r in app.ops.iter_mut().filter(|r| r.op.id == op.id) {
                r.asking = false;
            }
        });
    }

    fn op_finished(&mut self, r: Running, p: Progress) {
        if !p.cancelled && p.errors.is_empty() {
            for side in 0..2 {
                self.tab_mut(side).unselect(&r.op.sources);
            }
        }
        if p.sizes.is_empty() {
            self.refresh(0);
            self.refresh(1);
        } else {
            for side in 0..2 {
                self.tab_mut(side).set_dir_sizes(&p.sizes);
            }
        }
        if let Some(after) = r.after {
            after(self, &p);
        }
        if !p.errors.is_empty() {
            Dialog::new(format!("{}: {}", r.op.title, tr("finished with errors")))
                .message(p.errors.join("\n"))
                .error(true)
                .buttons(&["OK"])
                .show(self, |_, _| {});
        }
        let report: Vec<String> = p.report.iter().chain(&p.notes).cloned().collect();
        if !report.is_empty() {
            self.info(&p.outcome(&r.op.title), report.join("\n"));
        }
    }

    // ------------------------------------------------------------ Messages

    pub fn info(&mut self, title: &str, text: impl Into<String>) {
        Dialog::new(title).message(text).buttons(&["OK"]).show(self, |_, _| {});
    }

    pub fn error(&mut self, text: impl Into<String>) {
        Dialog::new(tr("Error")).message(text).error(true).buttons(&["OK"]).show(self, |_, _| {});
    }

    pub fn io_error(&mut self, path: &Path, e: &io::Error) {
        self.error(format!("{}\n{}", fs::show(&path), commander_core::ops::describe_fully(path, e)));
    }

    // ------------------------------------------------------------ Viewer, editor

    pub fn view(&mut self, path: &Path) {
        if fs::is_remote(path) {
            return self.download(path, |app, p| app.view(&p));
        }
        match FileView::open(path) {
            Ok(f) => self.pages.push(Page::View(Viewer::new(f))),
            Err(e) => self.io_error(path, &e),
        }
    }

    /// The next ones are those of the panel, or the marked ones if this is one of them.
    pub fn view_in_order(&mut self, e: &Entry) {
        if fs::is_remote(&e.path) {
            return self.view(&e.path);
        }
        let t = self.panels[self.active].tab();
        let marked = e.selected && t.targets().len() > 1;
        let shown = t.rows.iter().map(|&i| &t.entries[i]).filter(|f| !f.is_dir() && (f.selected || !marked));
        let files: Vec<PathBuf> = shown.map(|f| f.path.clone()).collect();
        let at = files.iter().position(|f| *f == e.path).unwrap_or(0);
        match FileView::open(&e.path) {
            Ok(f) => self.pages.push(Page::View(Viewer::new(f).one_of(Series::new(files, at)))),
            Err(err) => self.io_error(&e.path, &err),
        }
    }

    pub fn edit(&mut self, path: &Path) {
        match Editor::open(path) {
            Ok(e) => self.pages.push(Page::Edit(e)),
            Err(e) => self.io_error(path, &e),
        }
    }

    /// Name and first lines of the file under the cursor.
    pub fn quick_lines(&mut self, rows: usize, space: usize) -> Option<(String, Vec<String>)> {
        let t = self.panels[self.active].tab();
        let e = t.current().filter(|e| !e.is_dir() && !t.location.is_archive())?;
        let (name, path) = (e.name.clone(), e.path.clone());
        if fs::is_remote(&path) {
            return Some((name, vec![tr("The file is not on this computer; F3 downloads it")]));
        }
        if self.quick_file.as_ref().is_none_or(|f| f.0 != path) {
            self.quick_file = Some((path.clone(), FileView::open(&path).ok()?));
        }
        let f = &self.quick_file.as_ref()?.1;
        if f.binary || f.memory.is_some() {
            let look = f.hex_look(1, true);
            return Some((name, (0..f.hex_count().min(rows)).map(|i| f.hex_row(i, &look)).collect()));
        }
        let mut lines = Vec::new();
        for i in 0..f.line_count().min(rows) {
            lines.extend(crate::viewer::fold(&f.line(i), space));
        }
        Some((name, lines))
    }

    pub fn quit(&mut self) {
        if self.ops.is_empty() {
            self.quit = true;
            return;
        }
        Dialog::new(tr("Exit"))
            .message(tr("Operations are still running. Stop them and exit?"))
            .buttons(&["Exit", "Cancel"])
            .accept(self, |app, _| app.quit = true);
    }

    pub fn open_menu(&mut self) {
        // As in Midnight Commander: the menu of the active panel.
        self.menu = Some(Menu::new(if self.active == 0 { 0 } else { MENUS.len() - 1 }));
    }
}

fn quote(s: &str) -> String {
    if s.contains(' ') { format!("\"{s}\"") } else { s.to_string() }
}

fn run_in_shell(line: &str, dir: &Path) -> io::Result<std::process::ExitStatus> {
    if let Some(args) = fsutil::ssh_args(dir, Some(line), false)? {
        return std::process::Command::new("ssh").args(args).status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let shell = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
        // With /S cmd.exe removes exactly the outer quotes and keeps the rest.
        std::process::Command::new(shell)
            .raw_arg(format!("/S /C \"{line}\""))
            .current_dir(dir)
            .status()
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
        std::process::Command::new(shell).arg("-c").arg(line).current_dir(dir).status()
    }
}

/// Programs with windows do not need the console (subsystem 2 in the header).
#[cfg(windows)]
fn is_windowed(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let check = || -> io::Result<bool> {
        let mut f = std::fs::File::open(path)?;
        let mut head = [0u8; 64];
        f.read_exact(&mut head)?;
        if &head[..2] != b"MZ" {
            return Ok(false);
        }
        let pe = u32::from_le_bytes([head[60], head[61], head[62], head[63]]);
        // The optional header begins 24 bytes after "PE\0\0".
        f.seek(SeekFrom::Start(pe as u64 + 24 + 68))?;
        let mut sub = [0u8; 2];
        f.read_exact(&mut sub)?;
        Ok(u16::from_le_bytes(sub) == 2)
    };
    check().unwrap_or(false)
}

#[cfg(not(windows))]
fn is_windowed(_: &Path) -> bool {
    false
}
