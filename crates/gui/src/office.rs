//! Which documents of office programs the viewer can show, and how.

use commander_office::{load, pages, Kind, Picture};
use commander_pdf::{set_loader, Document, Made, Outside, Trouble};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Once, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Office {
    Pages(Kind),
    Table,
    /// A table that is a text.
    Text,
    /// A known format that cannot be shown.
    Old,
}

pub fn office(path: &Path) -> Option<Office> {
    Some(match path.extension()?.to_string_lossy().to_lowercase().as_str() {
        "docx" | "docm" | "dotx" | "dotm" => Office::Pages(Kind::Word),
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Office::Pages(Kind::Slides),
        "xlsx" | "xlsm" | "xltx" | "xltm" | "xlsb" | "xls" | "xlt" | "ods" => Office::Table,
        "csv" | "tsv" | "tab" => Office::Text,
        "doc" | "dot" | "ppt" | "pps" | "pot" => Office::Old,
        _ => return None,
    })
}

/// What is between the columns of a table that is a text.
pub fn has_tabs(path: &Path) -> bool {
    path.extension().is_some_and(|e| !e.eq_ignore_ascii_case("csv"))
}

/// The pages with something whose place is not known. They are there when the document
/// is open.
pub type Guessed = Arc<OnceLock<Vec<usize>>>;

/// Makes pages of a text document or a presentation in the background.
pub fn document(path: &Path, kind: Kind) -> (Document, Guessed) {
    static LOADER: Once = Once::new();
    LOADER.call_once(|| {
        set_loader(|key| {
            Some(match load(key)? {
                Picture::Jpeg(data) => Outside::Jpeg(data),
                Picture::Pixels { data, alpha, width, height } => Outside::Pixels { data, alpha, width, height },
            })
        });
    });
    let path: PathBuf = path.into();
    let guessed = Guessed::default();
    let g = guessed.clone();
    let document = Document::make(move |stop| {
        let paper = pages(&path, kind, &|| stop.load(Ordering::Relaxed)).map_err(trouble)?;
        let _ = g.set(paper.guessed);
        Ok(Made { data: paper.pdf, keep: paper.media })
    });
    (document, guessed)
}

pub fn trouble(t: commander_office::Trouble) -> Trouble {
    match t {
        commander_office::Trouble::Password => Trouble::Password,
        commander_office::Trouble::Damaged => Trouble::Damaged,
        commander_office::Trouble::Unreadable => Trouble::Unreadable,
        commander_office::Trouble::Unsupported => Trouble::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_files() {
        assert_eq!(office(Path::new("a.DOCX")), Some(Office::Pages(Kind::Word)));
        assert_eq!(office(Path::new("a.pptx")), Some(Office::Pages(Kind::Slides)));
        assert_eq!(office(Path::new("a.xls")), Some(Office::Table));
        assert_eq!(office(Path::new("a.csv")), Some(Office::Text));
        assert_eq!(office(Path::new("a.doc")), Some(Office::Old));
        assert!(!has_tabs(Path::new("A.CSV")) && has_tabs(Path::new("a.tsv")) && has_tabs(Path::new("a.TAB")));
        assert_eq!((office(Path::new("a.txt")), office(Path::new("docx"))), (None, None));
    }
}
