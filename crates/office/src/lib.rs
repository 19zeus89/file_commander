//! Documents of Word, Excel and PowerPoint for the viewer. Text documents and
//! presentations become pages of a PDF document in the memory, so that they are
//! drawn, enlarged, searched and copied from as any other pages; the sheets of
//! a workbook become tables.

mod art;
mod body;
mod chart;
mod csv;
mod draw;
mod fonts;
mod format;
mod geometry;
mod math;
mod media;
mod metafile;
mod numbers;
mod package;
mod pdf;
mod sheet;
mod slides;
mod text;
mod thumb;
mod word;
mod xml;

pub use thumb::thumbnail;
pub use csv::LIMIT as TEXT_LIMIT;
pub use format::{set_language, Locale};
pub use media::{load, Media, Picture};
pub use sheet::{letters, Book, Sheet, Shown};

use draw::Op;
use package::Package;
use std::path::Path;
use std::sync::Arc;

/// The beginning of the files of the old programs, and of new ones with a
/// password.
pub const OLE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    Password,
    Damaged,
    Unreadable,
    /// The format is known, but cannot be shown.
    Unsupported,
}

/// A page with everything that is drawn on it, in points.
pub(crate) struct Page {
    pub width: f32,
    pub height: f32,
    pub ops: Vec<Op>,
}

/// A document as pages.
pub struct Paper {
    /// A PDF document. Its pictures are not in it but come from `load`.
    pub pdf: Vec<u8>,
    /// Has to be kept as long as the pictures may be needed.
    pub media: Arc<Media>,
    /// The numbers of the pages with something whose place is not in the file.
    pub guessed: Vec<usize>,
}

impl Paper {
    fn new(pages: Vec<Page>, package: Package) -> Paper {
        let (sources, media) = package.pictures();
        let mut writer = pdf::Writer::new();
        sources.iter().for_each(|s| writer.picture(s));
        for page in &pages {
            writer.page(page.width, page.height, &page.ops);
        }
        Paper { pdf: writer.finish(), media, guessed: Vec::new() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Word,
    Slides,
}

/// Makes pages of a document; `stop` tells that nobody needs them any more.
pub fn pages(path: &Path, kind: Kind, stop: &dyn Fn() -> bool) -> Result<Paper, Trouble> {
    let package = Package::open(path)?;
    match kind {
        Kind::Word => word::read(package, stop),
        Kind::Slides => slides::read(package, stop),
    }
}
