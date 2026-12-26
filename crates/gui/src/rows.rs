//! What the panels show: rows are made from the entries only when visible.

use crate::app::App;
use commander_core::format;
use commander_core::Entry;
use commander_ui::{BriefColumn, FileRow};
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString};
use std::cell::Cell;
use std::rc::{Rc, Weak};

/// Index in `Icons.file` of icons.slint.
pub fn file_icon(e: &Entry) -> i32 {
    use commander_core::Kind;
    match e.kind {
        Kind::Parent => return 0,
        Kind::Dir => return 1,
        Kind::LinkDir => return 2,
        Kind::LinkBroken => return 17,
        _ => {}
    }
    let ext = e.ext().to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" | "log" | "nfo" | "ini" | "cfg" | "conf" | "rst" | "srt" | "diz" => 4,
        "rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "java" | "kt" | "py" | "js" | "ts"
        | "jsx" | "tsx" | "go" | "rb" | "php" | "pas" | "lpr" | "pp" | "inc" | "lua" | "pl"
        | "swift" | "html" | "htm" | "css" | "scss" | "xml" | "json" | "yaml" | "yml" | "toml"
        | "sql" | "sh" | "vue" | "slint" | "xaml" | "po" => 5,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tif" | "tiff"
        | "psd" | "raw" | "cr2" | "heic" | "avif" => 6,
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "wma" | "opus" | "mid" | "ape" => 7,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg" => 8,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso"
        | "jar" | "lz" | "lzma" => 9,
        "pdf" | "djvu" | "epub" | "fb2" => 10,
        "doc" | "docx" | "odt" | "rtf" => 11,
        "xls" | "xlsx" | "ods" | "csv" => 12,
        "ppt" | "pptx" | "odp" => 13,
        "ttf" | "otf" | "woff" | "woff2" | "fon" => 15,
        "dll" | "sys" | "drv" | "so" | "dylib" | "lib" | "ocx" => 16,
        "exe" | "com" | "bat" | "cmd" | "ps1" | "msi" => 14,
        _ if e.is_executable() => 14,
        _ => 3,
    }
}

fn make_row(app: &App, e: &Entry) -> FileRow {
    let set = &app.cfg.borrow().settings;
    let size = match e.is_dir() {
        true => e.dir_size.map(|n| set.size(n)).unwrap_or_default(),
        false => set.size(e.size),
    };
    FileRow {
        name: e.stem().into(),
        ext: e.ext().into(),
        size: size.into(),
        date: if e.is_parent() { SharedString::new() } else { format::date(e.modified).into() },
        attr: if e.is_parent() { SharedString::new() } else { format::attrs(e.attrs).into() },
        icon: file_icon(e),
        selected: e.selected,
        hidden: e.hidden,
    }
}

/// Rows `first..first + limit` of the active tab of one side.
pub struct Rows {
    app: Weak<App>,
    side: usize,
    first: usize,
    count: Cell<usize>,
    notify: ModelNotify,
}

impl Rows {
    pub fn new(app: Weak<App>, side: usize, first: usize, count: usize) -> Rc<Rows> {
        Rc::new(Rows { app, side, first, count: Cell::new(count), notify: Default::default() })
    }

    /// Shows the new contents, reusing the visible elements: the double click
    /// that is going on right now must not lose its row.
    pub fn update(&self, count: usize) {
        let old = self.count.replace(count);
        if count > old {
            self.notify.row_added(old, count - old);
        } else if count < old {
            self.notify.row_removed(count, old - count);
        }
        for i in 0..old.min(count) {
            self.notify.row_changed(i);
        }
    }
}

impl Model for Rows {
    type Data = FileRow;

    fn row_count(&self) -> usize {
        self.count.get()
    }

    fn row_data(&self, row: usize) -> Option<FileRow> {
        if row >= self.count.get() {
            return None;
        }
        let app = self.app.upgrade()?;
        let panels = app.panels.borrow();
        let tab = panels[self.side].tab();
        // The list may be shorter already: the notification comes next.
        Some(tab.row(self.first + row).map(|e| make_row(&app, e)).unwrap_or_default())
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

pub fn brief_columns(
    app: &Rc<App>,
    side: usize,
    count: usize,
    per_column: usize,
) -> Vec<BriefColumn> {
    (0..count)
        .step_by(per_column.max(1))
        .map(|first| BriefColumn {
            first: first as i32,
            rows: ModelRc::from(
                Rows::new(Rc::downgrade(app), side, first, per_column.min(count - first))
                    as Rc<dyn Model<Data = FileRow>>,
            ),
        })
        .collect()
}

/// Choices for the length of names in the brief view, 0 is "by the average".
pub const NAME_LENGTHS: [usize; 8] = [0, 15, 20, 30, 40, 60, 80, 100];

/// The average length of names. One endless name must not change it much.
fn average(names: &[&str]) -> usize {
    let sum: usize = names.iter().map(|n| n.chars().count().min(100)).sum();
    sum.div_ceil(names.len().max(1))
}

/// Rough width of a letter, only for choosing what to measure.
fn weight(c: char) -> u32 {
    match c {
        'i' | 'j' | 'l' | 't' | 'f' | 'r' | 'I' | ' ' | '.' | ',' | '-' | '\'' | '(' | ')' | '['
        | ']' | '!' => 5,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | 'ш' | 'щ' | 'ж' | 'ю' | 'ы' | 'ф' => 15,
        c if c >= '\u{1100}' => 20,
        c if c.is_uppercase() => 13,
        _ => 10,
    }
}

/// The beginnings of names that need the most room: the column of the brief
/// view is as wide as the widest of them. By the average (0) names of up to
/// `whole` characters are not cut.
pub fn widest_names(names: &[&str], chosen: usize, whole: usize) -> Vec<String> {
    const KEEP: usize = 8;
    let average = average(names).max(16);
    let mut found: Vec<(u32, &str)> = names
        .iter()
        .map(|n| {
            let limit = match chosen {
                0 if n.chars().count() <= whole => whole,
                0 => average,
                _ => chosen,
            };
            let end = n.char_indices().nth(limit).map_or(n.len(), |(i, _)| i);
            (n[..end].chars().map(weight).sum(), &n[..end])
        })
        .collect();
    if found.len() > KEEP {
        found.select_nth_unstable_by_key(KEEP - 1, |f| std::cmp::Reverse(f.0));
        found.truncate(KEEP);
    }
    found.into_iter().map(|f| f.1.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn longest(names: &[&str], chosen: usize, whole: usize) -> usize {
        let widest = widest_names(names, chosen, whole);
        widest.iter().map(|n| n.chars().count()).max().unwrap_or(0)
    }

    #[test]
    fn length_of_names() {
        let (long, middle) = ("ж".repeat(240), "x".repeat(64));
        let mut names = vec!["ten_chars_"; 20];
        names.push(&long);
        // By the average: the only long name does not widen the column...
        assert_eq!(longest(&names, 0, 64), 16);
        // ...but everything up to the threshold is shown whole.
        names.push(&middle);
        assert_eq!(longest(&names, 0, 64), 64);
        assert_eq!(longest(&names, 0, 63), 17);
        assert_eq!(longest(&names, 0, 255), 240);
        // If all names are long, so is the average.
        assert_eq!(longest(&["y".repeat(90).as_str(), "z".repeat(70).as_str()], 0, 64), 80);

        // The chosen length is the upper bound, short names need less.
        assert_eq!(longest(&names, 40, 64), 40);
        assert_eq!(longest(&names, 100, 64), 100);
        assert_eq!(longest(&["a.txt", "b"], 40, 64), 5);
        assert_eq!(widest_names(&names, 100, 64).len(), 8);
        assert!(widest_names(&[], 0, 64).is_empty());
    }
}
