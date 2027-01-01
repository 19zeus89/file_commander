//! Groups of files by what is in them, for the filter of the panels.

use crate::entry::Entry;
use crate::tr;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    Folders,
    Pictures,
    Documents,
    Archives,
    Music,
    Video,
    Models,
    Code,
    Programs,
    Other,
}

impl FileKind {
    pub const ALL: [FileKind; 10] = [
        FileKind::Folders,
        FileKind::Pictures,
        FileKind::Documents,
        FileKind::Archives,
        FileKind::Music,
        FileKind::Video,
        FileKind::Models,
        FileKind::Code,
        FileKind::Programs,
        FileKind::Other,
    ];

    pub fn title(self) -> String {
        match self {
            FileKind::Folders => tr("Folders"),
            FileKind::Pictures => tr("Pictures"),
            FileKind::Documents => tr("Documents"),
            FileKind::Archives => tr("Archive files"),
            FileKind::Music => tr("Music"),
            FileKind::Video => tr("Video"),
            FileKind::Models => tr("Models and drawings"),
            FileKind::Code => tr("Code and settings"),
            FileKind::Programs => tr("Programs"),
            FileKind::Other => tr("Other files"),
        }
    }

    /// By the name, as the pictures of the files are chosen.
    pub fn of(e: &Entry) -> FileKind {
        if e.is_dir() {
            return FileKind::Folders;
        }
        let name = e.name.rsplit(['/', '\\']).next().unwrap_or_default();
        match commander_icons::find(name) {
            Some("image" | "photo" | "vector") => FileKind::Pictures,
            Some("text" | "markdown" | "pdf" | "book" | "document" | "sheet" | "slides" | "mail") => FileKind::Documents,
            Some("archive" | "package" | "disk") => FileKind::Archives,
            Some("audio") => FileKind::Music,
            Some("video" | "subtitle") => FileKind::Video,
            Some("model" | "drawing" | "circuit") => FileKind::Models,
            // What can be started is usually looked for as such.
            Some("program") => FileKind::Programs,
            Some("code" | "script" | "web" | "data" | "settings" | "git" | "build" | "lock") => FileKind::Code,
            None if e.is_executable() => FileKind::Programs,
            _ => FileKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Kind;
    use std::path::PathBuf;

    #[test]
    fn by_names() {
        let of = |name: &str| FileKind::of(&Entry { name: name.into(), kind: Kind::File, ..Entry::parent(PathBuf::from(name)) });
        let names = ["a.JPG", "b.docx", "c.7z", "d.mp3", "e.mkv", "f.SLDASM", "g.rs", "h.exe", "i.zzz", "noext"];
        let kinds = names.map(of);
        assert_eq!(kinds[..], [&FileKind::ALL[1..], &[FileKind::Other]].concat());
        assert_eq!(of("sub\\x.png"), FileKind::Pictures);
        assert_eq!(FileKind::of(&Entry::parent(PathBuf::new())), FileKind::Folders);
    }
}
