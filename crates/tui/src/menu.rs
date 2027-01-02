//! Commands with their keys and the pull-down menu (F9).

use crate::app::App;
use crate::draw::{width, Canvas};
use crate::theme::*;
use commander_core::tr;
use ratatui::layout::Rect;

pub struct Command {
    pub name: &'static str,
    pub title: &'static str,
    /// The first key is shown in the menu.
    pub keys: &'static [&'static str],
}

macro_rules! commands {
    ($($name:literal, $title:literal $(, $key:literal)*;)*) => {
        pub const COMMANDS: &[Command] = &[$(Command {
            name: $name, title: $title, keys: &[$($key),*],
        }),*];
    };
}

commands! {
    "Help", "Keyboard shortcuts", "F1";
    "Tools", "Tools", "F2";
    "View", "View", "F3";
    "Edit", "Edit", "F4";
    "EditNew", "New file", "Shift+F4";
    "Copy", "Copy", "F5";
    "CopySamePanel", "Copy within the panel", "Shift+F5";
    "Move", "Move", "F6";
    "Rename", "Rename", "Shift+F6";
    "MakeDir", "New folder", "F7";
    "Delete", "Delete", "F8", "Del";
    "DeleteOther", "Delete bypassing the recycle bin", "Shift+F8", "Shift+Del";
    "Wipe", "Wipe";
    // Windows keeps Alt+Enter for itself: its consoles fill the screen then.
    "Properties", "Properties", "Alt+A", "Alt+Enter";
    "Menu", "Menu", "F9";
    "Quit", "Quit", "F10", "Alt+X";

    "SelectGroup", "Select a group";
    "UnselectGroup", "Unselect a group";
    "Invert", "Invert the selection";
    "SelectAll", "Select all", "Ctrl+A";
    "CompareDirs", "Mark differences between the panels";

    "Pack", "Pack files", "Alt+F5";
    "Extract", "Extract files", "Alt+F6", "Alt+F9";
    "TestArchive", "Test archives";
    "ArchiveNames", "Encoding of the names in the archive";
    "Eject", "Eject the disc or the image";
    "Checksum", "Calculate checksums";
    "Verify", "Verify checksums";
    "Split", "Split a file";
    "Combine", "Combine files";
    "Space", "Occupied space", "Ctrl+Space";
    "AllSizes", "Sizes of all folders";

    "Find", "Search for files", "Alt+F7", "Alt+?";
    "Hotlist", "Directory hotlist", "Ctrl+\\", "Ctrl+D";
    "Workspaces", "Workspaces", "Alt+W";
    "DirHistory", "Directory history", "Alt+H";
    "CommandHistory", "Command history", "Alt+F8";
    "History", "History of operations";
    "Filter", "Quick filter", "Ctrl+F";
    "FilterKind", "Filter by type";
    "QuickSearch", "Quick search", "Ctrl+S", "Alt+S";
    "QuickView", "Quick view", "Ctrl+Q";
    "Swap", "Swap panels", "Ctrl+U";
    "SameDir", "Show the same folder in the other panel", "Alt+I";
    "ShowOther", "Open the folder in the other panel", "Alt+O";
    "Refresh", "Refresh", "Ctrl+R";
    "Screen", "Output of the commands", "Ctrl+O";
    "NameToLine", "File name to the command line", "Ctrl+Enter", "Ctrl+J";
    "PathToLine", "Path to the command line", "Ctrl+P";

    "LeftDrives", "Drives of the left panel", "Alt+F1";
    "RightDrives", "Drives of the right panel", "Alt+F2";
    "Back", "Back", "Alt+Left", "Alt+Y";
    "Forward", "Forward", "Alt+Right", "Alt+U";
    "Parent", "Parent directory", "Ctrl+PgUp";
    "Enter", "Open as an archive", "Ctrl+PgDn";
    "Root", "Root of the drive", "Ctrl+Home";
    "Home", "Home folder", "Alt+Home", "Ctrl+~";

    "NewTab", "New tab", "Ctrl+T";
    "CloseTab", "Close the tab", "Ctrl+W";
    "NextTab", "Next tab", "Ctrl+Tab", "Alt+N";
    "PrevTab", "Previous tab", "Ctrl+Shift+Tab", "Alt+P";

    "Mode", "Brief or full columns", "Alt+T";
    "SortName", "Sort by name", "Ctrl+F3";
    "SortExt", "Sort by extension", "Ctrl+F4";
    "SortDate", "Sort by date", "Ctrl+F5";
    "SortSize", "Sort by size", "Ctrl+F6";
    "Hidden", "Hidden files", "Ctrl+H", "Alt+.";
    "Flat", "Flat view", "Ctrl+B";
    "Options", "Settings";
    "SettingsFolder", "Folder with the settings";
    "About", "About the program";
}

/// Lines in the help that are not commands.
pub const MORE_KEYS: &[(&str, &str)] = &[
    ("Tab", "Other panel"),
    ("Enter", "Open"),
    ("Ins, Ctrl+Ins", "Mark a file"),
    ("Shift+↑, Shift+↓", "Mark while moving"),
    ("+  -  *", "Select, unselect, invert (when the command line is empty)"),
    ("Backspace", "Parent directory (when the command line is empty)"),
    ("↑, ↓ (Ctrl)", "Previous and next command"),
    ("Esc", "Clear the command line"),
];

const PANEL_MENU: &[&str] = &[
    "Mode", "-", "SortName", "SortExt", "SortSize", "SortDate", "-", "Filter", "FilterKind", "Flat", "Hidden",
    "-", "Drives", "Refresh",
];

pub const MENUS: &[(&str, &[&str])] = &[
    ("Left", PANEL_MENU),
    ("File", &[
        "View", "Edit", "EditNew", "Copy", "Move", "Rename", "MakeDir", "Delete", "Wipe",
        "Properties", "-", "SelectGroup", "UnselectGroup", "Invert", "SelectAll", "-", "Quit",
    ]),
    ("Command", &[
        "Find", "Hotlist", "Workspaces", "DirHistory", "CommandHistory", "History", "-", "Swap", "SameDir", "CompareDirs",
        "QuickView", "Screen", "-", "NewTab", "CloseTab", "NextTab",
    ]),
    ("Tools", TOOLS),
    ("Options", &["Options", "SettingsFolder", "Help", "About"]),
    ("Right", PANEL_MENU),
];

pub const TOOLS: &[&str] = &[
    "Pack", "Extract", "TestArchive", "ArchiveNames", "-", "Checksum", "Verify", "Split", "Combine", "-",
    "Space", "AllSizes", "Eject",
];

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

pub fn by_key(key: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.keys.contains(&key))
}

pub struct Menu {
    pub open: usize,
    pub item: usize,
    area: Rect,
    /// Start columns of the titles.
    titles: Vec<(u16, u16)>,
}

fn title(name: &str) -> (String, &'static str) {
    match find(name) {
        Some(c) => (tr(c.title), c.keys.first().copied().unwrap_or_default()),
        None if name == "Drives" => (tr("Drives"), ""),
        None => (String::new(), ""),
    }
}

impl Menu {
    pub fn new(open: usize) -> Menu {
        Menu { open, item: 0, area: Rect::default(), titles: Vec::new() }
    }

    fn items(&self) -> &'static [&'static str] {
        MENUS[self.open].1
    }

    fn step(&mut self, back: bool) {
        let n = self.items().len();
        loop {
            self.item = (self.item + if back { n - 1 } else { 1 }) % n;
            if self.items()[self.item] != "-" {
                return;
            }
        }
    }

    pub fn draw(&mut self, c: &mut Canvas) {
        self.titles.clear();
        let mut x = 2;
        for (i, (t, _)) in MENUS.iter().enumerate() {
            let t = format!(" {} ", tr(t));
            let w = width(&t) as u16;
            c.text(x - 1, 0, &t, if i == self.open { MENU_CURSOR } else { MENU });
            self.titles.push((x - 1, x - 1 + w));
            x += w + 2;
        }
        let items = self.items();
        let texts: Vec<_> = items.iter().map(|n| title(n)).collect();
        let w = texts.iter().map(|(t, k)| width(t) + width(k) + 7).max().unwrap_or(10) as u16;
        let left = self.titles[self.open].0.min(c.area().width.saturating_sub(w + 2));
        let height = (items.len() as u16 + 2).min(c.area().height.saturating_sub(1));
        self.area = Rect { x: left, y: 1, width: w, height };
        c.shadow(self.area);
        c.fill(self.area, MENU);
        c.frame(self.area, MENU, false);
        for (i, (t, key)) in texts.iter().enumerate().take((height as usize).saturating_sub(2)) {
            let y = 2 + i as u16;
            if items[i] == "-" {
                c.text(left + 1, y, &"─".repeat(w as usize - 2), MENU);
                continue;
            }
            let style = if i == self.item { MENU_CURSOR } else { MENU };
            c.fill(Rect { x: left + 1, y, width: w - 2, height: 1 }, style);
            c.text(left + 2, y, t, style);
            c.text(left + w - 2 - width(key) as u16, y, key, style);
        }
    }

    /// `Err` closes the menu with the name of the command or without it.
    pub fn key(&mut self, name: &str) -> Result<(), Option<&'static str>> {
        match name {
            "Esc" | "F9" | "F10" => return Err(None),
            "Left" => {
                self.open = (self.open + MENUS.len() - 1) % MENUS.len();
                self.item = 0;
            }
            "Right" | "Tab" => {
                self.open = (self.open + 1) % MENUS.len();
                self.item = 0;
            }
            "Up" => self.step(true),
            "Down" => self.step(false),
            "Home" => self.item = 0,
            "End" => self.item = self.items().len() - 1,
            "Enter" => return Err(Some(self.items()[self.item])),
            _ => {}
        }
        Ok(())
    }

    pub fn click(&mut self, x: u16, y: u16) -> Result<(), Option<&'static str>> {
        if y == 0 {
            if let Some(i) = self.titles.iter().position(|t| (t.0..t.1).contains(&x)) {
                self.open = i;
                self.item = 0;
                return Ok(());
            }
        }
        if !self.area.contains((x, y).into()) {
            return Err(None);
        }
        match (y as usize).checked_sub(2).and_then(|i| self.items().get(i)) {
            Some(&"-") | None => Ok(()),
            Some(name) => Err(Some(name)),
        }
    }
}

impl App {
    /// A command chosen in the menu; the Left and Right menus concern the
    /// panel of that name.
    pub fn menu_command(&mut self, open: usize, name: &str) {
        let side = match MENUS[open].0 {
            "Left" => Some(0),
            "Right" => Some(1),
            _ => None,
        };
        let Some(side) = side else { return self.command(name) };
        if name == "Drives" {
            return self.drives_dialog(side);
        }
        let before = self.active;
        self.active = side;
        self.command(name);
        // The filter dialog remembers the panel itself.
        self.active = before;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_consistent() {
        let mut keys: Vec<_> = COMMANDS.iter().flat_map(|c| c.keys).collect();
        let all = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(all, keys.len(), "one key for two commands");
        for (_, items) in MENUS {
            for name in items.iter().filter(|n| !["-", "Drives"].contains(n)) {
                assert!(find(name).is_some(), "{name}");
            }
        }
    }
}
