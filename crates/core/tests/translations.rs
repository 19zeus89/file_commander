//! All files of `lang` against each other and against the sources.

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files() -> BTreeMap<String, Value> {
    let dir = std::fs::read_dir(root().join("lang")).unwrap();
    dir.map(|f| {
        let path = f.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(path.extension().unwrap(), "json", "{path:?}");
        (name, serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?}: {e}")))
    })
    .collect()
}

fn strings(file: &Value) -> &Map<String, Value> {
    file["strings"].as_object().unwrap()
}

/// The sources of the program without its tests.
fn sources() -> String {
    fn add(dir: &Path, out: &mut String) {
        for f in std::fs::read_dir(dir).unwrap() {
            let path = f.unwrap().path();
            if path.is_dir() {
                add(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs" || e == "slint") {
                let text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
                out.push_str(text.split("#[cfg(test)]\nmod tests").next().unwrap());
            }
        }
    }
    let mut out = String::new();
    for f in std::fs::read_dir(root().join("crates")).unwrap() {
        let path = f.unwrap().path();
        for part in ["src", "ui"] {
            if path.join(part).is_dir() {
                add(&path.join(part), &mut out);
            }
        }
    }
    out
}

/// The text after an opening quote as it is in the program.
fn literal(source: &str) -> String {
    let mut out = String::new();
    let mut chars = source.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                // The rest of the text is in the next line.
                Some('\n') => {
                    let rest = chars.as_str().trim_start();
                    chars = rest.chars();
                }
                Some('n') => out.push('\n'),
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

/// These belong to the fields of Slint itself.
const OF_SLINT: [&str; 6] = ["Undo", "Redo", "Cut", "Copy", "Paste", "Select All"];

#[test]
fn nothing_is_missing() {
    let source = sources();
    let mut used: BTreeSet<String> = OF_SLINT.map(String::from).into();
    for at in source.match_indices("tr(\"") {
        // "attr(" and the like are something else.
        if !source[..at.0].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
            used.insert(literal(&source[at.0 + 4..]));
        }
    }
    assert!(used.len() > 500, "{}", used.len());
    let all = files();
    assert_eq!(all.len(), 13);
    for (code, file) in &all {
        let known = strings(file);
        let missing: Vec<_> = used.iter().filter(|t| !known.contains_key(*t)).collect();
        assert!(missing.is_empty(), "{code}: {missing:#?}");
    }
}

#[test]
fn nothing_is_left_over() {
    let source = sources();
    let mut literals = BTreeSet::new();
    for at in source.match_indices('"') {
        literals.insert(literal(&source[at.0 + 1..]));
    }
    for text in strings(&files()["ru"]).keys() {
        // The short names of the keys are made of the long ones.
        let known = OF_SLINT.contains(&text.as_str()) || literals.contains(text.trim_end_matches('#'));
        assert!(known, "no longer used: {text}");
    }
}

#[test]
fn languages_are_alike() {
    let all = files();
    let keys: Vec<&String> = strings(&all["ru"]).keys().collect();
    let count = |list: &Value, n: usize, what: &str| {
        let list = list.as_array().unwrap_or_else(|| panic!("{what}"));
        assert!(list.len() == n && list.iter().all(|t| t.as_str().is_some_and(|t| !t.is_empty())), "{what}");
    };
    for (code, file) in &all {
        assert!(file["name"].as_str().is_some_and(|n| !n.is_empty()), "{code}");
        let f = &file["formats"];
        for (name, n) in [("months", 12), ("short_months", 12), ("days", 7), ("short_days", 7)] {
            count(&f[name], n, &format!("{code}: {name}"));
        }
        for name in ["decimal", "thousands", "date"] {
            assert!(f[name].as_str().is_some_and(|t| !t.is_empty()), "{code}: {name}");
        }
        assert_eq!(strings(file).keys().collect::<Vec<_>>(), keys, "{code}");
        for (text, other) in strings(file) {
            let other = other.as_str().unwrap_or_default();
            assert!(!other.trim().is_empty() && other.trim() == other, "{code}: {text}");
            // What the program puts in, and what must be typed as it is.
            for part in ["{}", "{{files}}", "{{file}}", "{{name}}", "{{folder}}", "{{other}}", "[N1-3]", "[YYYY]"] {
                assert_eq!(text.matches(part).count(), other.matches(part).count(), "{code}: {text}: {part}");
            }
            assert!(!other.contains('#'), "{code}: {text}");
        }
    }
}

#[test]
fn a_language_is_found_and_used() {
    use commander_core::i18n;
    // The files of the project as if they were the user's own: only a debug
    // version looks for them there by itself.
    std::env::set_var("COMMANDER_CONFIG_DIR", root());
    let codes: Vec<&str> = i18n::languages().iter().map(|l| l.code.as_str()).collect();
    assert_eq!(codes, ["en", "uk", "ru", "de", "fr", "es", "it", "pl", "pt", "ro", "bg", "vi", "zh", "ja"]);
    assert_eq!(i18n::set_language("de"), "de");
    assert_eq!((i18n::tr("Copy"), i18n::tr("no such text")), ("Kopieren".into(), "no such text".into()));
    assert_eq!(i18n::translation("de").unwrap().formats.short_months[2], "Mrz");
    for wrong in ["en", "xx", "../de", "de.json"] {
        assert_eq!((i18n::set_language(wrong), i18n::tr("Copy")), ("en", "Copy".to_string()), "{wrong}");
    }
}
