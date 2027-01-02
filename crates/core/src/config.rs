use crate::entry::Entry;
use crate::kinds::FileKind;
use crate::sort::{Sort, SortOptions};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

/// What the right button of the mouse shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MenuKind {
    /// The menu of this program.
    Own,
    /// The same with quick actions and the way to the menu of the system.
    Combined,
    System,
}

/// The settings of a later version are kept aside before they are changed.
pub const VERSION: u32 = 1;

/// The keys of commands, for every system on its own: they are called by
/// `std::env::consts::OS`. Only commands that differ from the usual ones are here.
pub type Keys = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// A thin line between the buttons.
pub const LINE: &str = "-";
/// What follows is at the right edge.
pub const SPACE: &str = ">";

pub const TOOLBAR: [&str; 27] = [
    "MakeDir", LINE, "Copy", "Rename", "RenameOnly", "Delete", LINE, "PackFiles", "ExtractFiles", LINE, "Search",
    "MultiRename", "SyncDirs", "CompareContents", SPACE, "Refresh", "Exchange", "FlatView", "ShowSysFiles",
    "QuickView", LINE, "ColumnsView", "BriefView", "ThumbsView", "TreeView", LINE, "RunTerm",
];

/// The buttons of the version without thumbnails and the tree.
const OLD_TOOLBAR: [&str; 25] = [
    "MakeDir", LINE, "Copy", "Rename", "RenameOnly", "Delete", LINE, "PackFiles", "ExtractFiles", LINE, "Search",
    "MultiRename", "SyncDirs", "CompareContents", SPACE, "Refresh", "Exchange", "FlatView", "ShowSysFiles",
    "QuickView", LINE, "ColumnsView", "BriefView", LINE, "RunTerm",
];

/// What the window of a command does when the command has finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum After {
    Stay,
    /// It waits for a key.
    Wait,
    Close,
}

/// A program that the user has made a command of; see [`crate::launch`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Program {
    /// "User.1": the name of the command for the keys and the buttons.
    pub id: String,
    pub title: String,
    pub program: String,
    pub arguments: String,
    /// Empty is the folder of the panel.
    pub folder: String,
    /// One that came with a profile is shown before it runs for the first time.
    pub trusted: bool,
}

pub const QUICK_ACTIONS: [&str; 5] =
    ["CutToClipboard", "CopyToClipboard", "PasteFromClipboard", "RenameOnly", "Delete"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    Columns,
    Brief,
    /// Small pictures of the files; only the program with windows has them.
    Thumbs,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateFormat {
    /// 31.12.2026 21:24
    #[default]
    Fixed,
    /// As the system writes it in this region.
    Regional,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeFormat {
    Human,
    Bytes,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    /// "auto" or a code from [`crate::i18n::languages`].
    pub language: String,
    pub show_hidden: bool,
    /// Names that begin with a dot; `None` treats them like hidden files, as older
    /// versions have always done.
    pub show_dots: Option<bool>,
    /// The space bar opens the quick view instead of marking a file.
    pub space_view: bool,
    pub natural_sort: bool,
    pub case_sensitive_sort: bool,
    pub size_format: SizeFormat,
    pub date_format: DateFormat,
    pub delete_to_trash: bool,
    pub confirm_delete: bool,
    pub confirm_copy: bool,
    /// Files that are dropped into a panel are moved, not copied. `None` in the
    /// settings of an older version, which has always moved them.
    pub drag_moves: Option<bool>,
    pub context_menu: MenuKind,
    /// Commands at the top of the context menu.
    pub quick_actions: Vec<String>,
    /// The buttons above the panels, with [`LINE`] and [`SPACE`] between them.
    pub toolbar: Vec<String>,
    pub keys: Keys,
    /// For commands of the command line.
    pub after_command: After,
    /// The keyboard goes back to the panel after a command.
    pub back_to_panel: bool,
    /// Typing letters in a panel jumps to a file; otherwise they go to the
    /// command line.
    pub letters_search: bool,
    pub show_command_line: bool,
    pub show_function_keys: bool,
    pub show_drive_bar: bool,
    /// The folder of the user is among the drives under their name.
    pub show_home: bool,
    /// The column of the file lists.
    pub show_attributes: bool,
    /// How many characters of a name the brief view shows at most; 0 means the
    /// average length in the folder, but only for names over the next one.
    pub brief_name_length: usize,
    pub brief_whole_names: usize,
    pub single_click_open: bool,
    /// Empty means the built-in one; the editor can also be [`crate::programs::SYSTEM`].
    pub editor: String,
    pub viewer: String,
    /// Markdown files are shown formatted (the eye in the viewer).
    pub markdown: bool,
    /// The same for JSON files.
    pub json: bool,
    /// And for tables that are texts (CSV).
    pub csv: bool,
    pub font_size: f32,
    /// The side of the icons in the panels.
    pub icon_size: u32,
    /// The side of the thumbnails.
    pub thumb_size: u32,
    /// The search for commands has a field in the title bar (Windows); otherwise
    /// it only appears over the window when it is called.
    pub title_commands: bool,
    /// The size of the text in the viewer and in the editor; 0 means the same as everywhere.
    pub viewer_font_size: f32,
    /// How many bytes stand together in hex: 1, 2, 4 or 8, and whether the highest
    /// of them comes first.
    pub hex_group: usize,
    pub hex_big_endian: bool,
    /// The editor shows the numbers of the lines.
    pub line_numbers: bool,
    /// How many files are searched, copied, moved or deleted at once; 0 means
    /// as many as possible.
    pub threads: usize,
    /// How long the history of operations is kept; 0 means that there is none.
    pub history_days: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::System,
            language: "auto".into(),
            show_hidden: false,
            show_dots: None,
            space_view: false,
            natural_sort: true,
            case_sensitive_sort: false,
            size_format: SizeFormat::Human,
            date_format: DateFormat::Fixed,
            delete_to_trash: true,
            confirm_delete: true,
            confirm_copy: true,
            drag_moves: None,
            context_menu: MenuKind::Combined,
            quick_actions: QUICK_ACTIONS.map(String::from).to_vec(),
            toolbar: TOOLBAR.map(String::from).to_vec(),
            keys: Keys::new(),
            after_command: After::Stay,
            back_to_panel: true,
            letters_search: true,
            show_command_line: true,
            show_function_keys: true,
            show_drive_bar: true,
            show_home: true,
            show_attributes: true,
            brief_name_length: 0,
            brief_whole_names: 64,
            single_click_open: false,
            editor: String::new(),
            viewer: String::new(),
            markdown: true,
            json: true,
            csv: true,
            font_size: 13.0,
            icon_size: 16,
            thumb_size: 128,
            title_commands: true,
            viewer_font_size: 0.0,
            hex_group: 1,
            hex_big_endian: false,
            line_numbers: true,
            threads: 0,
            history_days: 30,
        }
    }
}

impl Settings {
    pub fn sort_options(&self) -> SortOptions {
        SortOptions { natural: self.natural_sort, case_sensitive: self.case_sensitive_sort }
    }

    /// Whether the settings let a file be seen.
    pub fn shows(&self, e: &Entry) -> bool {
        (self.show_hidden || !e.hidden) && (self.show_dots.unwrap_or(self.show_hidden) || !e.dotted)
    }

    pub fn size(&self, n: u64) -> String {
        match self.size_format {
            SizeFormat::Human => crate::format::human(n),
            SizeFormat::Bytes => crate::format::grouped(n),
        }
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub path: PathBuf,
    #[serde(default)]
    pub sort: Sort,
    #[serde(default)]
    pub locked: bool,
    /// The tab shows the folders of the drive.
    #[serde(default, skip_serializing_if = "is_default")]
    pub tree: bool,
    // Only in workspaces: nobody expects that a usual start leaves out files.
    #[serde(default, skip_serializing_if = "is_default")]
    pub flat: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub filter: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub kind: Option<FileKind>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPanel {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    pub tabbed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub title: String,
    pub path: PathBuf,
    /// Empty for those without a group.
    #[serde(default, skip_serializing_if = "is_default")]
    pub group: String,
}

/// Both panels under a name, see [`crate::workspace`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
    pub name: String,
    pub left: SavedPanel,
    pub right: SavedPanel,
    pub active_right: bool,
    pub view_left: Option<ViewMode>,
    pub view_right: Option<ViewMode>,
}

/// What the program remembers between runs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub left: SavedPanel,
    pub right: SavedPanel,
    pub active_right: bool,
    pub window: Option<(u32, u32)>,
    pub maximized: bool,
    pub split: Option<f32>,
    pub view_left: Option<ViewMode>,
    pub view_right: Option<ViewMode>,
}

/// A search under a name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    #[serde(default)]
    pub query: crate::search::Query,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 0 is a file from the time before there were versions.
    pub version: u32,
    pub settings: Settings,
    pub programs: Vec<Program>,
    pub hotlist: Vec<Bookmark>,
    pub workspaces: Vec<Workspace>,
    /// Computers that are reached over SSH, shown as drives.
    pub servers: Vec<commander_ssh::Server>,
    pub dir_history: Vec<PathBuf>,
    pub command_history: Vec<String>,
    /// What has been looked for, the last first.
    pub search_masks: Vec<String>,
    pub search_texts: Vec<String>,
    pub searches: Vec<Template>,
    pub renames: Vec<crate::rename::Template>,
    /// How files were copied the last time, without the masks.
    pub copying: crate::filter::CopyOptions,
    /// How folders were synchronised the last time.
    pub sync: crate::sync::Options,
    /// The two programs remember their windows separately.
    pub gui: Session,
    pub tui: Session,
    /// The favourites and the workspaces as they were in the file the last time.
    #[serde(skip)]
    pub(crate) seen: Option<(Vec<Bookmark>, Vec<Workspace>)>,
}

const HISTORY: usize = 50;

impl Config {
    /// `COMMANDER_CONFIG_DIR` overrides the place, e.g. for a portable copy.
    pub fn dir() -> PathBuf {
        if let Some(d) = std::env::var_os("COMMANDER_CONFIG_DIR") {
            // The user sees it and opens it from any folder.
            return std::path::absolute(&d).unwrap_or(d.into());
        }
        dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("commander")
    }

    fn file() -> PathBuf {
        Self::dir().join("config.json")
    }

    pub fn load() -> Config {
        let file = Self::file();
        let Ok(text) = fs::read_to_string(&file) else {
            let mut new = Config::default();
            // Nobody has to be told about a change.
            new.settings.drag_moves = Some(false);
            new.version = VERSION;
            return new;
        };
        let mut read = match serde_json::from_str::<Config>(&text) {
            Ok(c) => c,
            Err(_) => {
                // Do not destroy a file that somebody edited by hand. What can be
                // understood is used.
                let _ = fs::copy(&file, file.with_extension("json.broken"));
                serde_json::from_str(&text).map_or_else(|_| Config::default(), |v| Self::lenient(v))
            }
        };
        if read.version > VERSION {
            let _ = fs::copy(&file, file.with_extension(format!("v{}.json", read.version)));
        }
        read.version = VERSION;
        read.bring_up();
        read.remember_lists();
        read
    }

    /// New buttons for those who have never chosen their own ones.
    fn bring_up(&mut self) {
        if self.settings.toolbar == OLD_TOOLBAR {
            self.settings.toolbar = TOOLBAR.map(String::from).to_vec();
        }
    }

    fn lenient(mut value: serde_json::Value) -> Config {
        let settings = value.get_mut("settings").map(serde_json::Value::take);
        if let Some(object) = value.as_object_mut() {
            object.remove("settings");
        }
        let mut unknown = Vec::new();
        let mut c: Config = crate::profile::fill(value, &mut unknown);
        c.settings = crate::profile::fill(settings.unwrap_or_default(), &mut unknown);
        c
    }

    /// Keeps the file as it is now, before a change that cannot be taken back.
    pub fn backup(&self) -> io::Result<PathBuf> {
        self.save()?;
        let now = chrono::Local::now().format("%Y-%m-%d %H-%M-%S");
        let to = Self::dir().join(format!("config {now}.json"));
        fs::copy(Self::file(), &to)?;
        Ok(to)
    }

    pub fn save(&self) -> io::Result<()> {
        fs::create_dir_all(Self::dir())?;
        let tmp = Self::file().with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        fs::rename(&tmp, Self::file())
    }

    pub fn remember_dir(&mut self, dir: &std::path::Path) {
        self.dir_history.retain(|d| d != dir);
        self.dir_history.insert(0, dir.to_path_buf());
        self.dir_history.truncate(HISTORY);
    }

    pub fn remember_search(&mut self, q: &crate::search::Query) {
        let keep = |list: &mut Vec<String>, text: &str| {
            list.retain(|t| t != text);
            list.insert(0, text.to_string());
            list.truncate(HISTORY);
        };
        if !matches!(q.masks.trim(), "" | "*" | "*.*") {
            keep(&mut self.search_masks, &q.masks);
        }
        if q.with_text && !q.text.is_empty() {
            keep(&mut self.search_texts, &q.text);
        }
    }

    pub fn remember_command(&mut self, cmd: &str) {
        self.command_history.retain(|c| c != cmd);
        self.command_history.insert(0, cmd.to_string());
        self.command_history.truncate(HISTORY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_files_are_accepted() {
        let c: Config = serde_json::from_str(r#"{"settings":{"theme":"Dark"}}"#).unwrap();
        assert_eq!(c.settings.theme, Theme::Dark);
        assert!(c.settings.delete_to_trash);
        let text = serde_json::to_string(&c).unwrap();
        assert!(serde_json::from_str::<Config>(&text).is_ok());
    }

    #[test]
    fn a_file_of_an_older_version() {
        let text = r#"{"version":1,
            "settings":{"show_hidden":true,"toolbar":["Copy"]},
            "hotlist":[{"title":"Work","path":"D:\\work"}],
            "gui":{"left":{"tabs":[{"path":"C:\\a","sort":{"key":"Size","desc":true},"locked":true},{"path":"C:\\b"}],"active":1,"tabbed":true},
                   "view_left":"Brief"}}"#;
        let mut c: Config = serde_json::from_str(text).unwrap();
        c.bring_up();
        let dot = Entry { dotted: true, ..Entry::parent(PathBuf::new()) };
        assert!(c.settings.shows(&dot), "both kinds of hidden files had one setting");
        assert_eq!((c.settings.date_format, c.settings.toolbar.len()), (DateFormat::Fixed, 1));
        assert_eq!((c.hotlist[0].title.as_str(), c.hotlist[0].group.as_str()), ("Work", ""));
        let left = &c.gui.left;
        assert_eq!((left.tabs.len(), left.active, left.tabbed, c.gui.view_left), (2, 1, true, Some(ViewMode::Brief)));
        assert!(left.tabs[0].locked && !left.tabs[0].tree && left.tabs[0].filter.is_empty());
        // The usual buttons get the new ones, chosen ones stay as they are.
        c.settings.toolbar = OLD_TOOLBAR.map(String::from).to_vec();
        c.bring_up();
        assert_eq!(c.settings.toolbar, TOOLBAR);
    }

    #[test]
    fn hidden_files_and_dots() {
        let e = |hidden, dotted| Entry { hidden, dotted, ..Entry::parent(PathBuf::new()) };
        let seen = |show_hidden, show_dots| {
            let s = Settings { show_hidden, show_dots, ..Default::default() };
            [e(true, false), e(false, true), e(true, true)].map(|e| s.shows(&e))
        };
        assert_eq!(seen(false, None), [false, false, false]);
        assert_eq!(seen(true, None), [true, true, true]);
        assert_eq!(seen(false, Some(true)), [false, true, false]);
        assert_eq!(seen(true, Some(false)), [true, false, false]);
    }

    #[test]
    fn one_bad_value_does_not_cost_the_others() {
        let text = r#"{"settings":{"theme":"Pink","font_size":15.0,"new_thing":1},"command_history":["dir"],"hotlist":7}"#;
        let c = Config::lenient(serde_json::from_str(text).unwrap());
        assert_eq!((c.settings.theme, c.settings.font_size), (Theme::System, 15.0));
        assert_eq!((c.command_history, c.hotlist.len()), (vec!["dir".to_string()], 0));
        assert_eq!(Config::lenient(serde_json::json!(5)).settings.font_size, 13.0);
    }
}
