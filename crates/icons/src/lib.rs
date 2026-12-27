//! The program's own pictures for files. They are used where the system has
//! none. Which file gets which picture is written in types.txt.

use std::collections::HashMap;
use std::sync::LazyLock;

macro_rules! pictures {
    ($($name:literal,)*) => {
        /// The names of the pictures and the pictures in the format SVG.
        pub const PICTURES: &[(&str, &[u8])] =
            &[$(($name, include_bytes!(concat!("../svg/", $name, ".svg")))),*];
    };
}

pictures![
    "archive",
    "audio",
    "binary",
    "book",
    "broken",
    "build",
    "circuit",
    "code",
    "data",
    "database",
    "disk",
    "document",
    "download",
    "drawing",
    "file",
    "folder",
    "folder-link",
    "font",
    "git",
    "image",
    "key",
    "lock",
    "mail",
    "markdown",
    "model",
    "package",
    "pdf",
    "photo",
    "program",
    "script",
    "settings",
    "sheet",
    "shortcut",
    "slides",
    "subtitle",
    "system",
    "temporary",
    "text",
    "up",
    "vector",
    "video",
    "web",
];

/// What a file of an unknown type looks like.
pub const DEFAULT: &str = "file";

const TYPES: &str = include_str!("../types.txt");

/// Pairs of a picture and an extension or "=whole name".
fn types() -> impl Iterator<Item = (&'static str, &'static str)> {
    let lines = TYPES.lines().filter(|l| !l.starts_with('#'));
    let split = lines.filter_map(|l| l.split_once(':'));
    split.flat_map(|(picture, list)| list.split_whitespace().map(move |t| (picture, t)))
}

/// The picture for the name of a file, `None` if nothing is known about it.
pub fn find(name: &str) -> Option<&'static str> {
    static KNOWN: LazyLock<HashMap<&str, &str>> =
        LazyLock::new(|| types().map(|(picture, t)| (t, picture)).collect());
    let name = name.to_lowercase();
    let whole = KNOWN.get(format!("={name}").as_str());
    let ext = || KNOWN.get(name.rsplit_once('.')?.1).filter(|_| !name.starts_with('='));
    whole.or_else(ext).copied()
}

pub fn svg(picture: &str) -> Option<&'static [u8]> {
    PICTURES.iter().find(|p| p.0 == picture).map(|p| p.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(find("Assembly.SLDASM"), Some("model"));
        assert_eq!(find("a.b.stl"), Some("model"));
        assert_eq!(find("Makefile"), Some("build"));
        assert_eq!(find(".gitignore"), Some("git"));
        assert_eq!(find("package-lock.json"), Some("lock"));
        assert_eq!(find("package.json"), Some("data"));
        assert_eq!(find("unknown.zzz"), None);
        assert_eq!(find("noext"), None);
        assert_eq!(find(""), None);
    }

    #[test]
    fn library_is_whole() {
        let mut seen = HashMap::new();
        for (picture, t) in types() {
            assert!(svg(picture).is_some(), "no picture {picture}");
            assert_eq!(t, t.to_lowercase());
            assert_eq!(seen.insert(t, picture), None, "{t} is written twice");
        }
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("svg");
        let files = std::fs::read_dir(folder).unwrap();
        let mut files: Vec<_> =
            files.map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        files.sort();
        let mut listed: Vec<_> = PICTURES.iter().map(|p| format!("{}.svg", p.0)).collect();
        listed.sort();
        assert_eq!(files, listed);
        assert!(svg(DEFAULT).is_some());
    }
}
