//! Commands, their hotkeys and menus. The names and the keys are those of
//! Double Commander.

use crate::app::{later, App, Look};
use crate::dialogs::{Dialog, Menu, MenuItem};
use crate::keys;
use commander_core::config::{After, Config, Program, ViewMode, LINE, SPACE};
use commander_core::launch;
use commander_core::keyboard::{is_tilde, latin};
use commander_core::sort::SortKey;
use commander_core::drives::DriveKind;
use commander_core::{archive, clip, fs, tr, Location};
use commander_ui::{SystemMenu, SystemMenuInfo, SystemMenuItem};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::PathBuf;
use std::rc::Rc;

/// What can be put at the top of the context menu.
pub const QUICK: &[&str] = &[
    "CutToClipboard", "CopyToClipboard", "PasteFromClipboard", "RenameOnly", "Delete", "Copy", "Rename", "View",
    "Edit", "PackFiles", "ExtractFiles", "CompareContents", "CheckSumCalc", "CopyFullNamesToClip", "FileProperties",
    "SetFileProperties",
];

/// The short name of a command for a button.
fn short_title(name: &str) -> String {
    match name {
        LINE => tr("Separator"),
        SPACE => tr("The rest at the right edge"),
        // Beside "Cut" and "Paste" it is clear what is meant.
        "CopyToClipboard" => tr("Copy"),
        "CopyFullNamesToClip" => tr("Copy the path"),
        _ => tr(find(name).map_or("", |c| c.title)),
    }
}

pub struct Command {
    pub name: &'static str,
    pub title: &'static str,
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
    "View", "View", "F3";
    "Edit", "Edit", "F4";
    "Copy", "Copy", "F5";
    "CopySamePanel", "Copy within the panel", "Shift+F5";
    "Rename", "Move", "F6";
    "MakeDir", "New folder", "F7";
    "Delete", "Delete", "F8", "Del";
    "DeleteOther", "Delete bypassing the recycle bin", "Shift+F8", "Shift+Del";
    "Wipe", "Wipe", "Alt+Del";
    "RenameOnly", "Rename", "F2", "Shift+F6";
    "EditNew", "New file", "Shift+F4";
    "MultiRename", "Multi-rename tool", "Ctrl+M";
    "PackFiles", "Pack files", "Alt+F5";
    "ExtractFiles", "Extract files", "Alt+F9";
    "TestArchive", "Test archives", "Alt+Shift+F9";
    "ArchiveNames", "Encoding of the names in the archive";
    "EjectDrive", "Eject the disc or the image";
    "OpenArchive", "Open as an archive", "Ctrl+PgDn";
    "CheckSumCalc", "Calculate checksums";
    "CheckSumVerify", "Verify checksums";
    "FileSpliter", "Split a file";
    "FileLinker", "Combine files";
    "FileProperties", "Properties", "Alt+Enter";
    "SetFileProperties", "Change attributes", "Ctrl+Shift+A";
    "GoToFile", "Go to the folder of the file";
    "GoToTarget", "Go to the target of the link";
    "CalculateSpace", "Occupied space", "Ctrl+L";
    "CountDirContent", "Sizes of all folders", "Alt+Shift+Enter";
    "Open", "Open", "Enter";
    "ContextMenu", "Context menu", "Shift+F10", "Menu";
    "OtherContextMenu", "The other context menu", "Ctrl+Shift+F10";
    "Exit", "Exit", "Alt+X";

    "MarkPlus", "Select a group", "+";
    "MarkMinus", "Unselect a group", "-";
    "MarkInvert", "Invert the selection", "*";
    "MarkMarkAll", "Select all", "Ctrl+A", "Ctrl++";
    "MarkUnmarkAll", "Unselect all", "Ctrl+-";
    "MarkSameExt", "Select files with the same extension", "Alt++";
    "UnmarkSameExt", "Unselect files with the same extension", "Alt+-";
    "SaveSelection", "Remember the selection";
    "RestoreSelection", "Restore the selection";
    "SaveSelectionToFile", "Save the selection to a file";
    "LoadSelectionFromFile", "Load a selection from a file";
    "LoadSelectionFromClip", "Load a selection from the clipboard";
    "OnlyMarked", "Show only the selected files", "Ctrl+Shift+M";
    "NextMarked", "Next selected file", "Ctrl+Shift+Down";
    "PrevMarked", "Previous selected file", "Ctrl+Shift+Up";
    "CompareDirectories", "Mark differences between the panels";
    "CompareDirectoriesDeep", "Mark differences with subfolders";

    "Search", "Search for files", "Alt+F7";
    "QuickFilter", "Quick filter", "Ctrl+F";
    "FilterKind", "Filter by type", "Ctrl+Shift+F";
    "NoFilter", "Show all files again";
    "QuickSearch", "Quick search", "Ctrl+S";
    "SyncDirs", "Synchronize directories";
    "CompareContents", "Compare by contents";
    "DirHotList", "Directory hotlist", "Ctrl+D";
    "EditHotList", "Favourites and workspaces";
    "Workspaces", "Workspaces", "Ctrl+Shift+W";
    "DirHistory", "Directory history", "Alt+Down";
    "CmdHistory", "Command history", "Alt+F8", "Ctrl+Down";
    "RunTerm", "Terminal", "F9";
    "ConnectComputer", "Connect a computer over SSH";
    "OperationHistory", "History of operations", "Ctrl+Shift+H";
    "ExportList", "Save the list as a table (CSV)";
    "OpenInSystem", "Open the folder in the system file manager";
    "Exchange", "Swap panels", "Ctrl+U";
    "TargetEqualSource", "Show the same folder in the other panel", "Alt+Z";
    "Refresh", "Refresh", "Ctrl+R";
    "FocusCmdLine", "Go to the command line", "Shift+F2";
    "AddPathToCmdLine", "Path to the command line", "Ctrl+P";
    "AddFilenameToCmdLine", "File name to the command line", "Ctrl+Enter";

    "CopyToClipboard", "Copy to the clipboard", "Ctrl+C", "Ctrl+Ins";
    "CutToClipboard", "Cut", "Ctrl+X";
    "PasteFromClipboard", "Paste", "Ctrl+V", "Shift+Ins";
    "CopyNamesToClip", "Copy names as text", "Ctrl+Shift+X";
    "CopyFullNamesToClip", "Copy names with the path as text", "Ctrl+Shift+C";
    "CopyPathToClip", "Copy the path";
    "CopyRelativeToClip", "Copy the path relative to the other panel";
    "CopyNetworkToClip", "Copy the network path";

    "ViewHistoryPrev", "Back", "Alt+Left";
    "ViewHistoryNext", "Forward", "Alt+Right";
    "ChangeDirToParent", "Parent directory", "Ctrl+PgUp", "Backspace";
    "ChangeDirToRoot", "Root of the drive", "Ctrl+\\";
    "ChangeDirToHome", "Home folder", "Ctrl+~", "Ctrl+Shift+Home";
    "EditPath", "Edit the path", "Ctrl+G", "Alt+D";
    "ChooseFolder", "Choose another folder";
    "LeftOpenDrives", "Drives of the left panel", "Alt+F1";
    "RightOpenDrives", "Drives of the right panel", "Alt+F2";
    "TransferLeft", "Show in the left panel", "Ctrl+Left";
    "TransferRight", "Show in the right panel", "Ctrl+Right";

    "NewTab", "New tab", "Ctrl+T";
    "OpenDirInNewTab", "Open the folder in a new tab", "Ctrl+Up";
    "CloseTab", "Close the tab", "Ctrl+W";
    "CloseOtherTabs", "Close the other tabs";
    "LockTab", "Lock the tab";
    "NextTab", "Next tab", "Ctrl+Tab";
    "PrevTab", "Previous tab", "Ctrl+Shift+Tab";

    "BriefView", "Brief", "Ctrl+F1";
    "ColumnsView", "Columns", "Ctrl+F2";
    "ThumbsView", "Thumbnails", "Ctrl+Shift+F1";
    "TreeView", "Folder tree", "Ctrl+F8";
    "SortByName", "Sort by name", "Ctrl+F3";
    "SortByExt", "Sort by extension", "Ctrl+F4";
    "SortByDate", "Sort by date", "Ctrl+F5";
    "SortBySize", "Sort by size", "Ctrl+F6";
    "SortByAttr", "Sort by attributes";
    "ReverseOrder", "Reverse the order";
    "ShowSysFiles", "Hidden files", "Ctrl+H", "Ctrl+.";
    "FlatView", "Flat view", "Ctrl+B";
    "QuickView", "Quick view", "Ctrl+Q";
    "HorizontalFilePanels", "Panels one above the other";
    "FullScreen", "Full screen", "F11", "Alt+F11";
    "Options", "Settings", "Ctrl+,";
    "SettingsFolder", "Folder with the settings";
    "Palette", "All commands", "Ctrl+Shift+P";
    "Help", "Keyboard shortcuts", "F1";
    "About", "About the program";
}

/// These put files into the other panel, and these into the same one.
const INTO_OTHER: [&str; 6] = ["Copy", "Rename", "PackFiles", "ExtractFiles", "FileSpliter", "FileLinker"];
const INTO_THIS: [&str; 3] = ["MakeDir", "EditNew", "PasteFromClipboard"];

/// What the title alone does not say.
pub fn about(name: &str) -> &'static str {
    match name {
        "CopySamePanel" => "Makes a copy beside the file",
        "DeleteOther" => "If the recycle bin is off in the settings, it is used here",
        "Wipe" => "Overwrites the contents first, nothing can be restored",
        "OpenArchive" => "Also for archives with an unusual extension; the image of a disc becomes a drive",
        "CountDirContent" => "Counts all folders of the panel",
        "OtherContextMenu" => "That of Windows, or that of Commander if the first one is usual",
        "CompareDirectories" => "Selects files that are only here or newer",
        "CompareDirectoriesDeep" => "A folder is selected if something below it is different",
        "SaveSelection" => "Until the panel is closed",
        "LoadSelectionFromFile" | "LoadSelectionFromClip" => "Only marks files, nothing is changed on the disk",
        "QuickFilter" => "Shows only the files whose names fit",
        "FlatView" => "The files of all subfolders in one list",
        "FilterKind" => "Pictures, documents, archives and so on",
        "NoFilter" => "Ends the filter by name, by type and by selection",
        "Workspaces" => "Both panels with their tabs, filters and views under a name",
        "ThumbsView" => "What is in pictures, documents and videos",
        "TreeView" => "The tab shows the folders of the drive, Enter opens one in the other panel",
        "QuickView" => "Shows the current file in the other panel",
        "TransferLeft" | "TransferRight" => "Opens the folder under the cursor there",
        "TargetEqualSource" => "Opens the current folder there",
        "LockTab" => "It stays in its folder",
        "SetFileProperties" => "Also the date and the time, also for all files of a folder",
        "Palette" => "Finds a command by its name or key",
        _ => "",
    }
}

pub const MENUS: &[(&str, &[&str])] = &[
    ("Files", &[
        "Open", "View", "Edit", "EditNew", "-", "Copy", "Rename", "RenameOnly", "MakeDir", "Delete",
        "Wipe", "-", "PackFiles", "ExtractFiles", "TestArchive", "-", "CheckSumCalc",
        "CheckSumVerify", "FileSpliter", "FileLinker", "-", "SetFileProperties", "FileProperties",
        "CalculateSpace",
        "-", "Exit",
    ]),
    ("Mark", &[
        "MarkPlus", "MarkMinus", "MarkInvert", "MarkMarkAll", "MarkUnmarkAll", "-", "MarkSameExt",
        "UnmarkSameExt", "-", "OnlyMarked", "NextMarked", "PrevMarked", "-", "SaveSelection", "RestoreSelection",
        "SaveSelectionToFile", "LoadSelectionFromFile", "LoadSelectionFromClip", "-",
        "CompareDirectories", "CompareDirectoriesDeep", "-",
        "CopyToClipboard", "CutToClipboard", "PasteFromClipboard", "CopyNamesToClip",
        "CopyFullNamesToClip", "CopyPathToClip", "CopyRelativeToClip", "CopyNetworkToClip",
    ]),
    ("Commands", &[
        "Search", "QuickFilter", "FilterKind", "NoFilter", "QuickSearch", "MultiRename", "SyncDirs", "CompareContents", "-",
        "DirHotList", "Workspaces", "EditHotList", "DirHistory", "CmdHistory", "OperationHistory", "-", "CountDirContent", "ExportList", "RunTerm",
        "OpenInSystem", "-", "ConnectComputer", "EjectDrive", "ArchiveNames", "-", "Exchange", "TargetEqualSource", "-",
        "Palette",
    ]),
    ("Tabs", &[
        "NewTab", "OpenDirInNewTab", "CloseTab", "CloseOtherTabs", "LockTab", "-", "NextTab",
        "PrevTab",
    ]),
    ("Show", &[
        "ColumnsView", "BriefView", "ThumbsView", "TreeView", "-", "SortByName", "SortByExt", "SortBySize", "SortByDate",
        "SortByAttr", "ReverseOrder", "-", "ShowSysFiles", "FlatView", "QuickView",
        "HorizontalFilePanels", "FullScreen", "-", "Refresh",
    ]),
    ("Configuration", &["Options", "SettingsFolder"]),
    ("Help", &["Help", "SettingsFolder", "About"]),
];

/// Those that have a mark in the menu.
const CHECKABLE: &[&str] = &[
    "ColumnsView", "BriefView", "ThumbsView", "TreeView", "SortByName", "SortByExt", "SortBySize", "SortByDate", "SortByAttr",
    "ReverseOrder", "ShowSysFiles", "FlatView", "QuickView", "HorizontalFilePanels", "FullScreen",
    "LockTab", "OnlyMarked",
];

/// What Slint takes for a separator in a list of items.
const SEPARATOR: &str = "\u{E001}⸺";

/// "Ctrl+Shift+F5" and the like; `None` for modifiers alone.
pub fn key_name(text: &str, ctrl: bool, alt: bool, shift: bool) -> Option<String> {
    let c = text.chars().next()?;
    let mut shift_matters = true;
    let base = match c {
        '\u{8}' => "Backspace".into(),
        '\t' => "Tab".into(),
        '\u{19}' => return Some(join("Tab", ctrl, alt, true)),
        '\n' | '\r' => "Enter".into(),
        '\u{1b}' => "Esc".into(),
        '\u{7f}' => "Del".into(),
        ' ' => "Space".into(),
        '\u{f700}' => "Up".into(),
        '\u{f701}' => "Down".into(),
        '\u{f702}' => "Left".into(),
        '\u{f703}' => "Right".into(),
        '\u{f704}'..='\u{f71b}' => format!("F{}", c as u32 - 0xf704 + 1),
        '\u{f727}' => "Ins".into(),
        '\u{f729}' => "Home".into(),
        '\u{f72b}' => "End".into(),
        '\u{f72c}' => "PgUp".into(),
        '\u{f72d}' => "PgDn".into(),
        '\u{f735}' => "Menu".into(),
        // Shift, Ctrl and so on; the rest of the private area.
        '\u{10}'..='\u{18}' | '\u{f700}'..='\u{f8ff}' => return None,
        c if c.is_control() => return None,
        // With Shift or without, as it is called on the key.
        c if (ctrl || alt) && is_tilde(c) => {
            shift_matters = false;
            "~".into()
        }
        c => {
            let l = latin(c.to_lowercase().next().unwrap_or(c));
            // "+" needs Shift on the main keyboard and none on the numeric one.
            shift_matters = l.is_ascii_alphanumeric();
            l.to_uppercase().collect::<String>()
        }
    };
    Some(join(&base, ctrl, alt, shift && shift_matters))
}

fn join(base: &str, ctrl: bool, alt: bool, shift: bool) -> String {
    let mut s = String::new();
    for (on, name) in [(ctrl, "Ctrl+"), (alt, "Alt+"), (shift, "Shift+")] {
        if on {
            s += name;
        }
    }
    s + base
}

/// Whether a key only types something: it has neither Ctrl nor Alt.
fn is_character(key: &str) -> bool {
    key.chars().count() == 1
}

/// The letter that a text field has to get with Ctrl instead of the typed one:
/// the fields know "c", but neither "с" of the Russian layout nor "C".
pub fn field_key(text: &str, ctrl: bool, alt: bool, shift: bool) -> Option<char> {
    let mut chars = text.chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    // Ctrl+Alt is AltGr, which types characters.
    let key = latin(c.to_lowercase().next().unwrap_or(c));
    (ctrl && !alt && !shift && key != c && "acvxyz".contains(key)).then_some(key)
}

/// The Latin letter of a key pressed together with Ctrl; empty if it is anything else.
pub fn with_ctrl(text: &str, ctrl: bool, alt: bool) -> String {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if ctrl && !alt => latin(c.to_lowercase().next().unwrap_or(c)).into(),
        _ => String::new(),
    }
}

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

impl App {
    /// A key pressed in the panels. Returns whether it was used.
    pub fn key(self: &Rc<Self>, text: &str, ctrl: bool, alt: bool, shift: bool) -> bool {
        // AltGr is Ctrl+Alt and types characters on some layouts.
        let altgr = ctrl && alt && text.chars().all(|c| !c.is_control() && c < '\u{f700}');
        let Some(key) = key_name(text, ctrl && !altgr, alt && !altgr, shift) else { return false };
        #[cfg(windows)]
        if self.dragging.get() {
            if key == "Esc" {
                crate::desktop::cancel_drag();
            }
            return true;
        }
        if self.win.get_typing() && !for_panel(&key) {
            return false;
        }
        let side = self.active.get();
        let searching = !self.search.borrow().is_empty();
        if searching && self.search_key(&key, text) {
            return true;
        }
        let far = isize::MAX / 2;
        // How far the arrows to the side go, and a page.
        let (aside, page) = match self.look(side) {
            // To the next column, or to the ends of the list if there is only one.
            Look::Columns | Look::Tree => (far, self.page[side].get() as isize - 1),
            Look::Brief(n) => (n as isize, n as isize),
            Look::Thumbs(n) => (1, (self.grid[side].get().1 * n) as isize),
        };
        let page = page.max(1);
        match (self.look(side), key.as_str()) {
            (Look::Tree, "Right" | "+") => return self.branch_here(side, true),
            (Look::Tree, "Left" | "-") => return self.branch_here(side, false),
            (Look::Thumbs(n), "Up" | "Shift+Up") => return self.line_step(n, -1, shift),
            (Look::Thumbs(n), "Down" | "Shift+Down") => return self.line_step(n, 1, shift),
            _ => {}
        }
        match key.as_str() {
            "Up" => self.step(-1, false),
            "Down" => self.step(1, false),
            "Left" => self.step(-aside, false),
            "Right" => self.step(aside, false),
            "Shift+Left" if aside == 1 => self.step(-1, true),
            "Shift+Right" if aside == 1 => self.step(1, true),
            "PgUp" => self.step(-page, false),
            "PgDn" => self.step(page, false),
            "Home" => self.step(-far, false),
            "End" => self.step(far, false),
            "Shift+Up" => self.step(-1, true),
            "Shift+Down" => self.step(1, true),
            "Shift+PgUp" => self.step(-page, true),
            "Shift+PgDn" => self.step(page, true),
            "Shift+Home" => self.step(-far, true),
            "Shift+End" => self.step(far, true),
            "Tab" | "Shift+Tab" => self.activate(1 - side),
            "Ins" => {
                self.with_tab_mut(side, |t| {
                    t.toggle(t.cursor);
                    t.move_cursor(1);
                });
                self.sync_marks(side);
                self.sync_cursor(side);
            }
            "Space" if self.cfg.borrow().settings.space_view => self.toggle_quick_view(),
            "Space" => self.mark_and_measure(),
            "Enter" => {
                let line = self.win.get_command_line();
                if line.trim().is_empty() {
                    let row = self.with_tab(side, |t| t.cursor);
                    self.open_row(side, row);
                } else {
                    self.run_command_line(&line);
                }
            }
            "Esc" => {
                if self.filter_open[side].get() || self.with_tab(side, |t| t.is_filtered()) {
                    self.no_filter();
                } else {
                    self.win.set_command_line(SharedString::new());
                }
            }
            _ => {
                let command = keys::command(&self.own_keys(), &key);
                if let Some(name) = command {
                    self.command(&name);
                    return true;
                }
                if let Some(n) = digit(&key, "Alt+") {
                    self.tab_by_index(n);
                } else if let Some(n) = digit(&key, "Ctrl+") {
                    self.go_drive_number(side, n);
                } else if !ctrl && !alt || altgr {
                    return self.typed(text);
                } else {
                    return false;
                }
            }
        }
        true
    }

    fn branch_here(self: &Rc<Self>, side: usize, open: bool) -> bool {
        let row = self.with_tab(side, |t| t.cursor);
        self.branch(side, row, open);
        true
    }

    /// Up and down between the lines of thumbnails, `n` in each; not out of the first
    /// or the last one.
    fn line_step(self: &Rc<Self>, n: usize, by: isize, mark: bool) -> bool {
        let (at, last) = self.with_tab(self.active.get(), |t| (t.cursor / n, t.rows.len().saturating_sub(1) / n));
        if at.checked_add_signed(by).is_some_and(|to| to <= last) {
            self.step(by * n as isize, mark);
        }
        true
    }

    fn step(self: &Rc<Self>, by: isize, mark: bool) {
        let side = self.active.get();
        // It may be out of sight after the wheel, even if it cannot move.
        self.bump();
        self.with_tab_mut(side, |t| {
            let from = t.cursor;
            t.move_cursor(by);
            if mark {
                // The first file decides whether the others are marked.
                let on = t.row(from).is_some_and(|e| !e.selected);
                let single = by.abs() == 1;
                let (a, b) = (from.min(t.cursor), from.max(t.cursor));
                for i in a..=b {
                    if !single || i == from {
                        t.set_selected(i, on);
                    }
                }
            }
        });
        if mark {
            self.sync_marks(side);
        } else {
            self.sync_state(side);
        }
        self.sync_cursor(side);
    }

    pub fn copy_text(self: &Rc<Self>, text: &str) {
        match clip::set_text(text) {
            Ok(()) => self.toast(tr("Copied")),
            Err(e) => self.error(commander_core::ops::describe(&e)),
        }
    }

    /// Letters look for a file or go to the command line.
    fn typed(self: &Rc<Self>, text: &str) -> bool {
        if text.chars().any(|c| c.is_control() || c >= '\u{f700}' && c <= '\u{f8ff}') {
            return false;
        }
        if self.cfg.borrow().settings.letters_search {
            return self.search_more(text);
        }
        let line = format!("{}{text}", self.win.get_command_line());
        self.win.set_command_line(line.into());
        self.win.invoke_focus_command();
        true
    }

    fn search_more(self: &Rc<Self>, text: &str) -> bool {
        let side = self.active.get();
        let wanted = format!("{}{text}", self.search.borrow());
        let hit = self.with_tab(side, |t| t.quick_find(&wanted, t.cursor, false));
        // A letter that matches nothing is not added.
        if let Some(row) = hit {
            *self.search.borrow_mut() = wanted;
            self.with_tab_mut(side, |t| t.cursor = row);
        }
        self.sync_state(side);
        self.sync_cursor(side);
        true
    }

    /// Keys with a special meaning while a search is going on. All characters belong
    /// to the name then, also those that are commands otherwise, like "-".
    fn search_key(self: &Rc<Self>, key: &str, text: &str) -> bool {
        let side = self.active.get();
        let back = match key {
            "Esc" => {
                self.search.borrow_mut().clear();
                self.sync_state(side);
                return true;
            }
            "Backspace" => {
                self.search.borrow_mut().pop();
                self.sync_state(side);
                return true;
            }
            "Down" => false,
            "Up" => true,
            "Space" => return self.search_more(" "),
            k if is_character(k) => return self.search_more(text),
            _ => {
                self.search.borrow_mut().clear();
                self.sync_state(side);
                return false;
            }
        };
        let text = self.search.borrow().clone();
        self.with_tab_mut(side, |t| {
            let n = t.rows.len().max(1);
            let from = (t.cursor + if back { n - 1 } else { 1 }) % n;
            if let Some(row) = t.quick_find(&text, from, back) {
                t.cursor = row;
            }
        });
        self.sync_state(side);
        self.sync_cursor(side);
        true
    }

    fn tab_by_index(self: &Rc<Self>, i: usize) {
        let side = self.active.get();
        let ok = {
            let mut panels = self.panels.borrow_mut();
            let p = &mut panels[side];
            // Alt+0 is the last one.
            let i = if i == 9 { p.tabs.len() - 1 } else { i };
            let ok = i < p.tabs.len() && i != p.active;
            if ok {
                p.active = i;
            }
            ok
        };
        if ok {
            self.show_tab(side);
        }
    }

    // ------------------------------------------------------------ Command line

    pub fn command_line_key(self: &Rc<Self>, text: &str, ctrl: bool) -> bool {
        match key_name(text, ctrl, false, false).as_deref() {
            Some("Esc") => {
                self.win.set_command_line(SharedString::new());
                self.win.invoke_focus_list();
            }
            Some("Tab") => self.win.invoke_focus_list(),
            Some("Up") => {
                self.win.invoke_focus_list();
                self.step(-1, false);
            }
            Some("Down") => {
                self.win.invoke_focus_list();
                self.step(1, false);
            }
            _ => return false,
        }
        true
    }

    pub fn run_command_line(self: &Rc<Self>, text: &str) {
        let line = text.trim().to_string();
        self.win.set_command_line(SharedString::new());
        let (after, back) = {
            let set = &self.cfg.borrow().settings;
            (set.after_command, set.back_to_panel)
        };
        if back || line.is_empty() {
            self.win.invoke_focus_list();
        } else {
            self.win.invoke_focus_command();
        }
        if line.is_empty() {
            return;
        }
        self.cfg.borrow_mut().remember_command(&line);
        let side = self.active.get();
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((&line, ""));
        let rest = rest.trim();
        if word.eq_ignore_ascii_case("cd") && !rest.is_empty() {
            let rest = rest.strip_prefix("/d ").or(rest.strip_prefix("/D ")).unwrap_or(rest);
            return self.go_typed(side, rest);
        }
        #[cfg(windows)]
        if line.len() == 2 && line.ends_with(':') {
            return self.go_typed(side, &line);
        }
        let dir = self.work_dir();
        match commander_core::fsutil::open_terminal(&dir, Some(&line), after) {
            Ok(Some(child)) if back => crate::platform::return_after(child, self.win.window()),
            Ok(_) => {}
            Err(e) => self.error(format!("{line}\n{}", commander_core::ops::describe(&e))),
        }
    }

    fn append_to_command_line(self: &Rc<Self>, text: &str) {
        let quoted = if text.contains(' ') { format!("\"{text}\" ") } else { format!("{text} ") };
        self.win.set_command_line(format!("{}{quoted}", self.win.get_command_line()).into());
    }

    // ------------------------------------------------------------ Menus

    pub fn is_checked(&self, name: &str) -> bool {
        let side = self.active.get();
        let panels = self.panels.borrow();
        let tab = panels[side].tab();
        match name {
            "BriefView" => panels[side].view == ViewMode::Brief && !tab.is_tree(),
            "ColumnsView" => panels[side].view == ViewMode::Columns && !tab.is_tree(),
            "ThumbsView" => panels[side].view == ViewMode::Thumbs && !tab.is_tree(),
            "TreeView" => tab.is_tree(),
            "FilterKind" => tab.kind.is_some(),
            "SortByName" => tab.sort.key == SortKey::Name,
            "SortByExt" => tab.sort.key == SortKey::Ext,
            "SortBySize" => tab.sort.key == SortKey::Size,
            "SortByDate" => tab.sort.key == SortKey::Date,
            "SortByAttr" => tab.sort.key == SortKey::Attr,
            "ReverseOrder" => tab.sort.desc,
            "ShowSysFiles" => self.cfg.borrow().settings.show_hidden,
            "FlatView" => tab.flat,
            "QuickView" => self.quick.get(),
            "HorizontalFilePanels" => self.win.get_stacked(),
            "FullScreen" => self.win.window().is_fullscreen(),
            "LockTab" => tab.locked,
            "OnlyMarked" => tab.only_marked,
            _ => false,
        }
    }

    pub fn menu_items(&self, names: &[impl AsRef<str>]) -> Vec<MenuItem> {
        let mut items = Vec::new();
        for name in names.iter().map(AsRef::as_ref) {
            let Some(title) = self.title(name) else {
                items.push(MenuItem::separator());
                continue;
            };
            let command = name.to_string();
            items.push(
                MenuItem::new(title, move |app| app.command(&command))
                    .detail(self.key_of(name))
                    .checked(self.is_checked(name)),
            );
        }
        items
    }

    // ------------------------------------------------------------ Names and keys

    pub fn own_keys(&self) -> keys::Own {
        let cfg = self.cfg.borrow();
        let mut own = cfg.settings.keys.get(keys::OS).cloned().unwrap_or_default();
        // A command that this version does not know must not hold a key.
        own.retain(|name, _| find(name).is_some() || cfg.programs.iter().any(|p| p.id == *name));
        own
    }

    /// The first key of a command as it is shown, or nothing.
    pub fn key_of(&self, name: &str) -> String {
        keys::of(&self.own_keys(), name).first().map(|k| keys::shown(k)).unwrap_or_default()
    }

    fn program(&self, name: &str) -> Option<Program> {
        self.cfg.borrow().programs.iter().find(|p| p.id == name).cloned()
    }

    /// `None` if there is no such command, as with separators.
    pub fn title(&self, name: &str) -> Option<String> {
        match find(name) {
            Some(c) => Some(tr(c.title)),
            None => self.program(name).map(|p| p.title),
        }
    }

    /// For a button; a separator has a name there, too.
    pub fn short_title(&self, name: &str) -> String {
        let title = self.program(name).map_or_else(|| short_title(name), |p| p.title);
        match name {
            // The key tells it from the copying to the clipboard.
            "Copy" | "Rename" if !self.key_of(name).is_empty() => format!("{title} ({})", self.key_of(name)),
            _ => title,
        }
    }

    /// All that can be called, in the order of the program.
    pub fn all_commands(&self) -> Vec<String> {
        let own = self.cfg.borrow().programs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        COMMANDS.iter().map(|c| c.name.to_string()).chain(own).collect()
    }

    // ------------------------------------------------------------ Own commands

    fn run_program(self: &Rc<Self>, p: Program) {
        let side = self.active.get();
        let (here, other) = (self.location(side), self.location(1 - side).work_dir());
        let entries = self.targets();
        let folder = here.work_dir();
        let far = fs::is_remote(&folder) || fs::is_remote(&other) && (p.arguments.clone() + &p.folder).contains("{other}");
        let why = if launch::needs_file(&p) && entries.is_empty() {
            Some("no file is chosen")
        } else if here.is_archive() {
            Some("not inside an archive")
        } else if far || entries.iter().any(|e| fs::is_remote(&e.path)) {
            Some("only for files of this computer")
        } else {
            None
        };
        if let Some(why) = why {
            return self.toast(format!("{}: {}", p.title, tr(why)));
        }
        let under = self.with_tab(side, |t| t.current().filter(|e| !e.is_parent()).map(|e| e.path.clone()));
        let files: Vec<_> = entries.into_iter().map(|e| e.path).collect();
        let place = launch::Place { file: under.or_else(|| files.first().cloned()), files, folder, other };
        if p.trusted {
            return self.launch_program(&p, &place);
        }
        let list = launch::arguments(&p.arguments, &place);
        let list: Vec<_> = list.iter().map(|a| format!("    {}", a.display())).collect();
        let text = format!(
            "{}\n\n{}\n{}\n\n{}\n{}",
            tr("This command came with imported settings. It will run:"),
            p.program,
            list.join("\n"),
            tr("In the folder:"),
            launch::folder(&p, &place).display()
        );
        Dialog::new(p.title.clone()).message(text).width(640.0).buttons(&["Run", "Cancel"]).danger(true).accept(
            self,
            move |app, _| {
                if let Some(mine) = app.cfg.borrow_mut().programs.iter_mut().find(|q| q.id == p.id) {
                    mine.trusted = true;
                }
                app.save();
                app.launch_program(&p, &place);
            },
        );
    }

    fn launch_program(self: &Rc<Self>, p: &Program, place: &launch::Place) {
        if let Err(e) = launch::run(p, place) {
            self.error(format!("{}\n{}", p.program, commander_core::ops::describe(&e)));
        }
    }

    /// Shows the menu at the top of the screen (macOS) as it has to be now.
    pub fn sync_system_menu(&self) {
        if !self.win.get_system_menu() {
            return;
        }
        let names = MENUS.iter().flat_map(|m| m.1);
        let marks = names.map(|n| self.is_checked(n)).collect::<Vec<_>>();
        let state = (format!("{}{:?}", tr("Files"), self.own_keys()), marks);
        // Building it again is not free, and this is called for every step.
        if self.system_menu.replace(state.clone()) == state {
            return;
        }
        let menus = MENUS.iter().map(|(title, names)| {
            let items = names.iter().map(|name| match find(name) {
                Some(c) => SystemMenuItem {
                    title: match self.key_of(c.name) {
                        key if key.is_empty() => tr(c.title).into(),
                        key => format!("{}    {key}", tr(c.title)).into(),
                    },
                    command: c.name.into(),
                    checkable: CHECKABLE.contains(&c.name),
                    checked: self.is_checked(name),
                },
                None => SystemMenuItem { title: SEPARATOR.into(), ..Default::default() },
            });
            let items = ModelRc::new(VecModel::from(items.collect::<Vec<_>>()));
            SystemMenuInfo { title: tr(title).into(), items }
        });
        let menus = ModelRc::new(VecModel::from(menus.collect::<Vec<_>>()));
        self.win.global::<SystemMenu>().set_menus(menus);
    }

    /// The menu of the system can be used at any time, even over a dialog.
    pub fn system_command(self: &Rc<Self>, name: &str) {
        self.close_menu();
        if self.dialog.borrow().is_none() {
            self.command(name);
            self.sync_system_menu();
        }
    }

    pub fn main_menu(self: &Rc<Self>, i: usize, x: f32, y: f32) {
        let mut names: Vec<String> = MENUS[i].1.iter().map(|n| n.to_string()).collect();
        let own = self.cfg.borrow().programs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        if MENUS[i].0 == "Commands" && !own.is_empty() {
            names.push(LINE.into());
            names.extend(own);
        }
        let items = self.menu_items(&names);
        self.show_menu(Menu { items, width: 340.0, ..Default::default() }, x, y, 0);
    }

    pub fn command_menu(self: &Rc<Self>, names: &[impl AsRef<str>], x: f32, y: f32) {
        let items = self.menu_items(names);
        self.show_menu(Menu { items, width: 280.0, ..Default::default() }, x, y, usize::MAX);
    }

    fn drives_menu(self: &Rc<Self>, side: usize) {
        let drives = self.drives.borrow().clone();
        let here = self.drive_of(&self.location(side).work_dir()).map(|d| d.path);
        let current = drives.iter().position(|d| Some(&d.path) == here.as_ref()).unwrap_or(0);
        let items = drives
            .iter()
            .enumerate()
            .map(|(i, d)| {
                MenuItem::new(format!("{}  {}", d.label, d.volume), move |app| {
                    app.activate(side);
                    app.go_drive(side, i);
                })
                .detail(match d.total {
                    _ if d.kind == DriveKind::Remote => crate::computers::status_text(&d.label),
                    _ if d.kind == DriveKind::Home => fs::show(&d.path),
                    0 => String::new(),
                    t => format!(
                        "{} / {}",
                        commander_core::format::human(d.free),
                        commander_core::format::human(t)
                    ),
                })
                .checked(i == current)
                .sign(crate::app::drive_sign(d))
            });
        let mut items: Vec<MenuItem> = items.collect();
        items.push(MenuItem::separator());
        items.push(MenuItem::new(tr("Connect a computer over SSH"), move |app| {
            app.activate(side);
            app.add_computer();
        }).sign("computer"));
        let (x, y) = self.menu_place(side);
        let menu = Menu { title: tr("Drives"), items, width: 320.0, letters: true, ..Default::default() };
        self.show_menu(menu, x, y, current);
    }

    fn history_menu(self: &Rc<Self>) {
        let side = self.active.get();
        let items: Vec<MenuItem> = self
            .cfg
            .borrow()
            .dir_history
            .iter()
            .take(30)
            .map(|p| {
                let path = p.clone();
                MenuItem::new(fs::show(p), move |app| {
                    app.go(side, commander_core::vfs::locate(&path), None)
                })
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let (x, y) = self.menu_place(side);
        let menu =
            Menu { title: tr("Directory history"), items, width: 420.0, ..Default::default() };
        self.show_menu(menu, x, y, 0);
    }

    fn command_history_menu(self: &Rc<Self>) {
        let items: Vec<MenuItem> = self
            .cfg
            .borrow()
            .command_history
            .iter()
            .take(30)
            .map(|c| {
                let line = c.clone();
                MenuItem::new(c.clone(), move |app| {
                    app.win.set_command_line(line.as_str().into());
                    app.win.invoke_focus_command();
                })
            })
            .collect();
        if items.is_empty() {
            return self.toast(tr("The command history is empty"));
        }
        let height = self.win.window().size().height as f32 / self.win.window().scale_factor();
        let menu = Menu { title: tr("Command history"), items, width: 420.0, ..Default::default() };
        self.show_menu(menu, 60.0, height, 0);
    }

    // ------------------------------------------------------------ Commands

    pub fn command(self: &Rc<Self>, name: &str) {
        // A button may have to look pressed now.
        later(self, |app| app.sync_tools());
        if let Some(p) = self.program(name) {
            return self.run_program(p);
        }
        // A missing folder must not be made by mistake.
        let side = self.active.get();
        let wanted = [INTO_THIS.contains(&name).then_some(side), INTO_OTHER.contains(&name).then_some(1 - side)];
        if let Some(text) = wanted.into_iter().flatten().find_map(|s| self.with_tab(s, |t| t.missing())) {
            return self.info(&tr("Not possible"), text);
        }
        let side = self.active.get();
        match name {
            "View" => self.view_file(),
            "Edit" => self.edit_file(),
            "EditNew" => self.edit_new_file(),
            "Copy" => self.copy_dialog(false, false),
            "CopySamePanel" => self.copy_dialog(false, true),
            "Rename" => self.copy_dialog(true, false),
            "RenameOnly" => self.rename_dialog(),
            "MakeDir" => self.make_dir_dialog(),
            "Delete" => self.delete_dialog(false, false),
            "DeleteOther" => self.delete_dialog(true, false),
            "Wipe" => self.delete_dialog(false, true),
            "PackFiles" => self.pack_dialog(),
            "ExtractFiles" => self.extract_dialog(),
            "TestArchive" => self.test_archives(),
            "OpenArchive" => self.open_archive(),
            "ArchiveNames" => self.names_menu(),
            "EjectDrive" => self.eject_shown(),
            "CheckSumCalc" => self.checksum_dialog(),
            "CheckSumVerify" => self.verify_checksums(),
            "FileSpliter" => self.split_dialog(),
            "FileLinker" => self.combine_dialog(),
            "FileProperties" => self.properties_dialog(),
            "SetFileProperties" => crate::attributes::open(self),
            "GoToFile" => self.go_to_file(),
            "GoToTarget" => self.go_to_target(),
            "CalculateSpace" => self.calculate_space(),
            "CountDirContent" => self.measure_all(),
            "Open" => {
                let row = self.with_tab(side, |t| t.cursor);
                self.open_row(side, row);
            }
            "ContextMenu" => {
                let (x, y) = self.menu_place(side);
                self.context_menu(true, x, y + 40.0, false);
            }
            "OtherContextMenu" => {
                let (x, y) = self.menu_place(side);
                self.context_menu(true, x, y + 40.0, true);
            }
            "Exit" => self.exit(),

            "MarkPlus" => self.mask_dialog(true),
            "MarkMinus" => self.mask_dialog(false),
            "MarkInvert" => self.mark(|t| t.invert()),
            "MarkMarkAll" => self.mark(|t| t.select_all(true)),
            "MarkUnmarkAll" => self.mark(|t| t.select_all(false)),
            "MarkSameExt" => self.mark(|t| t.select_same_ext(true)),
            "UnmarkSameExt" => self.mark(|t| t.select_same_ext(false)),
            "SaveSelection" => self.mark(|t| t.store_selection()),
            "RestoreSelection" => self.mark(|t| t.restore_selection()),
            "SaveSelectionToFile" => self.save_selection(),
            "LoadSelectionFromFile" => self.load_selection(),
            "LoadSelectionFromClip" => self.paste_selection(),
            "OnlyMarked" => self.show_marked(),
            "NextMarked" => self.to_marked(false),
            "PrevMarked" => self.to_marked(true),
            "CompareDirectoriesDeep" => self.compare_deep(),
            "CompareDirectories" => {
                {
                    let mut panels = self.panels.borrow_mut();
                    let [l, r] = &mut *panels;
                    l.tab_mut().compare_with(r.tab());
                    r.tab_mut().compare_with(l.tab());
                }
                self.sync_marks(0);
                self.sync_marks(1);
            }

            "Search" => crate::search::open(self),
            "MultiRename" => crate::rename::open(self),
            "OperationHistory" => crate::history::open(self),
            "ExportList" => self.export_dialog(),
            "SyncDirs" => crate::sync::open(self),
            "CompareContents" => crate::diff::compare_files(self),
            "Options" => crate::tools::open_settings(self, 0),
            "Help" => crate::tools::open_settings(self, 3),
            "Palette" => self.open_palette(),
            "QuickFilter" if self.look(side) == Look::Tree => self.toast(tr("There are only folders in the tree")),
            "QuickFilter" if self.filter_open[side].get() => self.no_filter(),
            "QuickFilter" => {
                self.filter_open[side].set(true);
                self.sync(side);
            }
            "FilterKind" => self.kinds_menu(),
            "NoFilter" => self.no_filter(),
            "QuickSearch" => self.toast(tr("Just start typing the name of the file")),
            "DirHotList" => self.hotlist_menu(),
            "EditHotList" => crate::marked::open(self, 0),
            "Workspaces" => self.workspaces_menu(),
            "DirHistory" => self.history_menu(),
            "CmdHistory" => self.command_history_menu(),
            "RunTerm" => {
                if let Err(e) = commander_core::fsutil::open_terminal(&self.work_dir(), None, After::Stay) {
                    self.error(commander_core::ops::describe(&e));
                }
            }
            "OpenInSystem" => match self.work_dir() {
                d if fs::is_remote(&d) => self.toast(tr("The system cannot show this folder")),
                d => self.launch(&d),
            },
            "ConnectComputer" => self.add_computer(),
            "Exchange" => {
                self.panels.borrow_mut().swap(0, 1);
                self.show_tab(0);
                self.show_tab(1);
            }
            "TargetEqualSource" => {
                let here = self.location(side);
                self.go(1 - side, here, None);
            }
            "Refresh" => {
                self.load_drives();
                self.icons.forget_files();
                self.try_again(side);
                self.refresh(1 - side);
            }
            "FocusCmdLine" => self.win.invoke_focus_command(),
            "AddPathToCmdLine" => {
                let dir = fs::show(&self.work_dir());
                self.append_to_command_line(&dir);
            }
            "AddFilenameToCmdLine" => {
                let name = self.with_tab(side, |t| t.current().filter(|e| !e.is_parent()).map(|e| t.location.label(e)));
                if let Some(name) = name {
                    self.append_to_command_line(&name);
                }
            }

            "CopyToClipboard" | "CutToClipboard" => self.files_to_clipboard(name.starts_with("Cut")),
            "PasteFromClipboard" => self.paste(),
            "CopyNamesToClip" | "CopyFullNamesToClip" => {
                let full = name == "CopyFullNamesToClip";
                let names: Vec<String> = self.with_tab(side, |t| {
                    let base = t.location.display();
                    let list = t.targets();
                    list.iter()
                        .map(|e| match (&t.location, full) {
                            (_, false) => e.name.clone(),
                            (Location::Archive { .. }, _) => {
                                PathBuf::from(&base).join(&e.name).display().to_string()
                            }
                            _ => fs::show(&e.path),
                        })
                        .collect()
                });
                self.copy_text(&names.join("\n"));
            }
            "CopyRelativeToClip" => self.copy_relative_paths(),
            "CopyNetworkToClip" => self.copy_network_paths(),
            "CopyPathToClip" => self.copy_text(&self.location(side).display()),

            "ViewHistoryPrev" => self.travel(side, -1),
            "ViewHistoryNext" => self.travel(side, 1),
            "ChangeDirToParent" => self.go_parent(side),
            "ChangeDirToRoot" => {
                let dir = self.work_dir();
                if let Some(root) = fs::ancestors(&dir).last() {
                    self.go(side, Location::Local(root.to_path_buf()), None);
                }
            }
            "ChangeDirToHome" => self.go_typed(side, "~"),
            "EditPath" => self.win.invoke_edit_path(side as i32),
            "ChooseFolder" => self.choose_folder(),
            "LeftOpenDrives" => self.drives_menu(0),
            "RightOpenDrives" => self.drives_menu(1),
            "TransferLeft" | "TransferRight" => {
                let to = (name == "TransferRight") as usize;
                let location = self.with_tab(side, |t| match t.current() {
                    Some(e) if e.is_dir() && !e.is_parent() && !t.location.is_archive() => {
                        Location::Local(e.path.clone())
                    }
                    Some(e) if archive::is_archive(&e.path) && !t.location.is_archive() => {
                        Location::Archive { file: e.path.clone(), inner: String::new() }
                    }
                    _ => t.location.clone(),
                });
                self.go(to, location, None);
            }

            "NewTab" | "OpenDirInNewTab" => {
                let location = self.with_tab(side, |t| match t.current() {
                    Some(e)
                        if name == "OpenDirInNewTab"
                            && e.is_dir()
                            && !e.is_parent()
                            && !t.location.is_archive() =>
                    {
                        Location::Local(e.path.clone())
                    }
                    _ => t.location.clone(),
                });
                self.panels.borrow_mut()[side].open_tab(location);
                self.show_tab(side);
            }
            "CloseTab" => {
                {
                    let mut panels = self.panels.borrow_mut();
                    let active = panels[side].active;
                    panels[side].close_tab(active);
                }
                self.show_tab(side);
            }
            "CloseOtherTabs" => {
                self.panels.borrow_mut()[side].close_others();
                self.show_tab(side);
            }
            "LockTab" => {
                self.panels.borrow_mut()[side].toggle_lock();
                self.sync(side);
            }
            "NextTab" | "PrevTab" => {
                self.panels.borrow_mut()[side].next_tab(if name == "NextTab" { 1 } else { -1 });
                self.show_tab(side);
            }

            "BriefView" | "ColumnsView" | "ThumbsView" => {
                self.panels.borrow_mut()[side].view = match name {
                    "BriefView" => ViewMode::Brief,
                    "ThumbsView" => ViewMode::Thumbs,
                    _ => ViewMode::Columns,
                };
                self.bump();
                // The files of the chosen folder come back into the tab.
                if self.look(side) == Look::Tree {
                    let load = self.with_tab_mut(side, |t| t.toggle_tree());
                    self.start_load(side, load);
                }
                self.sync(side);
            }
            "TreeView" => {
                self.filter_open[side].set(false);
                let load = self.with_tab_mut(side, |t| t.toggle_tree());
                self.start_load(side, load);
            }
            "SortByName" => self.sort(side, SortKey::Name),
            "SortByExt" => self.sort(side, SortKey::Ext),
            "SortBySize" => self.sort(side, SortKey::Size),
            "SortByDate" => self.sort(side, SortKey::Date),
            "SortByAttr" => self.sort(side, SortKey::Attr),
            "ReverseOrder" => {
                let key = self.with_tab(side, |t| t.sort.key);
                self.sort(side, key);
            }
            "ShowSysFiles" => {
                {
                    let set = &mut self.cfg.borrow_mut().settings;
                    set.show_hidden = !set.show_hidden;
                }
                self.win.set_show_hidden(self.cfg.borrow().settings.show_hidden);
                self.rearrange();
            }
            "FlatView" => {
                let load = self.with_tab_mut(side, |t| t.toggle_flat());
                self.start_load(side, load);
            }
            "QuickView" => self.toggle_quick_view(),
            "HorizontalFilePanels" => self.win.set_stacked(!self.win.get_stacked()),
            "FullScreen" => {
                let w = self.win.window();
                crate::platform::full_screen(w, !w.is_fullscreen());
                self.sync_title();
            }
            "SettingsFolder" => self.open_settings_folder(),
            "About" => {
                let text = format!(
                    "{} {}\n\n{}\n\n{}:\n{}",
                    tr("Version"),
                    commander_version::VERSION,
                    tr("A two-panel file manager in Rust."),
                    tr("The settings are kept here"),
                    Config::dir().display()
                );
                Dialog::new("Commander")
                    .message(text)
                    .buttons(&["Open the folder", "OK"])
                    .accept(self, |app, _| app.open_settings_folder());
            }
            _ => eprintln!("unknown command {name}"),
        }
    }

    /// In the active tab, with the cursor on the file.
    pub fn open_settings_folder(self: &Rc<Self>) {
        // A new installation has no file yet.
        self.save();
        self.go(self.active.get(), Location::Local(Config::dir()), Some("config.json".into()));
    }

    fn exit(self: &Rc<Self>) {
        if self.has_ops() {
            Dialog::new(tr("Exit"))
                .message(tr("Operations are still running. Stop them and exit?"))
                .buttons(&["Exit", "Cancel"])
                .danger(true)
                .accept(self, |app, _| app.quit());
        } else {
            later(self, |app| app.quit());
        }
    }

    pub fn mark(self: &Rc<Self>, f: impl FnOnce(&mut commander_core::panel::Tab)) {
        let side = self.active.get();
        // Nothing is left of a list that shows only the marked files.
        let all = self.with_tab_mut(side, |t| {
            f(t);
            t.only_marked && !t.has_selection()
        });
        if all {
            let cfg = self.cfg.borrow();
            self.with_tab_mut(side, |t| t.arrange(&cfg.settings));
            drop(cfg);
            return self.sync(side);
        }
        self.sync_marks(side);
    }
}

fn digit(key: &str, prefix: &str) -> Option<usize> {
    let d = key.strip_prefix(prefix)?.parse::<usize>().ok().filter(|d| *d < 10)?;
    Some((d + 9) % 10)
}

/// Whether a key means something to the panels while a text is being typed. The
/// field takes what it needs first; what is left must not touch files.
fn for_panel(key: &str) -> bool {
    let base = match key.rfind('+') {
        Some(i) if i + 1 < key.len() => &key[i + 1..],
        // "Ctrl++" ends with the key itself.
        Some(_) => "+",
        None => key,
    };
    let (ctrl, alt) = (key.starts_with("Ctrl+"), key.contains("Alt+"));
    let function = base.len() > 1 && base.starts_with('F');
    let text = base.chars().count() == 1;
    match base {
        _ if alt || function => true,
        "Space" | "Del" | "Backspace" | "Ins" | "Home" | "End" | "Left" | "Right" => false,
        "A" | "C" | "V" | "X" | "Y" | "Z" => false,
        _ => ctrl || !text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_do_not_depend_on_the_layout() {
        assert_eq!(key_name("c", true, false, false).as_deref(), Some("Ctrl+C"));
        assert_eq!(key_name("с", true, false, false).as_deref(), Some("Ctrl+C"));
        assert_eq!(key_name("С", true, false, true).as_deref(), Some("Ctrl+Shift+C"));
        assert_eq!(key_name("і", true, false, false).as_deref(), Some("Ctrl+S"));
        for (text, shift) in [("`", false), ("~", true), ("ё", false), ("Ё", true)] {
            assert_eq!(key_name(text, true, false, shift).as_deref(), Some("Ctrl+~"), "{text}");
        }
        assert_eq!(key_name("`", false, false, false).as_deref(), Some("`"));
        // The fields for text get what they know, and only once.
        let field = |text| field_key(text, true, false, false);
        assert_eq!(["с", "м", "ч", "ф", "я", "C"].map(field), ["c", "v", "x", "a", "z", "c"].map(|c| c.chars().next()));
        assert_eq!(["c", "к", "\u{f727}", ""].map(field), [None; 4]);
        assert_eq!(field_key("с", false, false, false), None);
        assert_eq!(field_key("с", true, true, false), None);
        // Russian, Ukrainian, English with Caps Lock.
        for key in ["s", "ы", "і", "І", "S"] {
            assert_eq!(with_ctrl(key, true, false), "s", "{key}");
        }
        assert_eq!(with_ctrl("s", false, false), "");
        assert_eq!(with_ctrl("s", true, true), "");
        // Ctrl+H is on the same key in Russian.
        let key = key_name("р", true, false, false).unwrap();
        assert_eq!(keys::command(&keys::Own::new(), &key).as_deref(), Some("ShowSysFiles"));
        assert_eq!(key_name("+", false, false, true).as_deref(), Some("+"));
        assert_eq!(key_name("\u{f708}", false, true, false).as_deref(), Some("Alt+F5"));
        assert_eq!(key_name("\u{11}", true, false, false), None);
        assert_eq!(digit("Alt+1", "Alt+"), Some(0));
        assert_eq!(digit("Alt+0", "Alt+"), Some(9));
        assert_eq!(digit("Alt+F1", "Alt+"), None);
    }

    #[test]
    fn typing_does_not_touch_files() {
        let no = ["Del", "Shift+Del", "Ctrl+Del", "A", "+", "Shift+Ins", "Ctrl+V", "Ctrl+Z", "Space", "Backspace", "Ctrl+Left"];
        assert_eq!(no.map(for_panel), [false; 11]);
        let yes = ["F5", "Shift+F8", "Alt+F7", "Alt+X", "Ctrl+R", "Ctrl+Shift+P", "Ctrl++", "Esc", "Tab", "Down", "Alt+Left"];
        assert_eq!(yes.map(for_panel), [true; 11]);
    }

    #[test]
    fn tables_are_consistent() {
        let mut keys: Vec<_> = COMMANDS.iter().flat_map(|c| c.keys).collect();
        let all = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(all, keys.len(), "one key for two commands");
        assert!(CHECKABLE.iter().all(|n| find(n).is_some()));
        for name in commander_core::config::TOOLBAR.iter().chain(QUICK).filter(|n| ![LINE, SPACE].contains(n)) {
            assert!(find(name).is_some(), "{name}");
        }
        for (_, items) in MENUS {
            for name in items.iter().filter(|n| **n != "-") {
                assert!(find(name).is_some(), "{name}");
            }
        }
        // A message about the names in an archive sends the user there.
        let commands = MENUS.iter().find(|m| m.0 == "Commands").unwrap().1;
        assert!(["ArchiveNames", "EjectDrive"].iter().all(|n| commands.contains(n)));
        assert!(INTO_OTHER.iter().chain(&INTO_THIS).all(|n| find(n).is_some()));
    }

    #[test]
    fn signs_are_typed_while_searching() {
        let key = |text, ctrl, alt| key_name(text, ctrl, alt, false).unwrap();
        // They are commands as long as nothing is searched for.
        for sign in ["+", "-", "*"] {
            assert!(keys::command(&keys::Own::new(), &key(sign, false, false)).is_some(), "{sign}");
            assert!(is_character(&key(sign, false, false)), "{sign}");
            assert!(!is_character(&key(sign, true, false)) && !is_character(&key(sign, false, true)), "{sign}");
        }
        assert!(is_character(&key("ы", false, false)) && !is_character(&key("\u{f708}", false, false)));
    }
}
