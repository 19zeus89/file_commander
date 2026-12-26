//! Translations. The strings of the engine and of both interfaces live in one
//! gettext file per language, `lang/<code>/LC_MESSAGES/commander-ui.po`; the
//! English text is the key.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

const RU: &str = include_str!("../../../lang/ru/LC_MESSAGES/commander-ui.po");

type Table = HashMap<String, String>;
static CURRENT: RwLock<Option<&'static Table>> = RwLock::new(None);

/// Codes and native names of the available languages.
pub const LANGUAGES: [(&str, &str); 2] = [("en", "English"), ("ru", "Русский")];

/// "auto" follows the system. Returns the code that was chosen.
pub fn set_language(code: &str) -> &'static str {
    static RU_TABLE: OnceLock<Table> = OnceLock::new();
    let system;
    let code = if code == "auto" || code.is_empty() {
        system = system_language();
        system.as_str()
    } else {
        code
    };
    let (table, name) = match code {
        "ru" => (Some(RU_TABLE.get_or_init(|| parse(RU))), "ru"),
        _ => (None, "en"),
    };
    *CURRENT.write().unwrap() = table;
    name
}

/// Two-letter code of the system language.
pub fn system_language() -> String {
    sys_locale::get_locale().unwrap_or_default().chars().take(2).collect::<String>().to_lowercase()
}

pub fn tr(text: &str) -> String {
    let table = *CURRENT.read().unwrap();
    match table.and_then(|t| t.get(text)) {
        Some(t) if !t.is_empty() => t.clone(),
        _ => text.to_string(),
    }
}

fn parse(po: &str) -> Table {
    let mut out = Table::new();
    let (mut id, mut text) = (String::new(), String::new());
    let mut in_text = false;
    for line in po.lines().map(str::trim).chain(["msgid \"\""]) {
        if let Some(s) = line.strip_prefix("msgid ") {
            if !id.is_empty() {
                out.insert(std::mem::take(&mut id), std::mem::take(&mut text));
            }
            text.clear();
            id = unquote(s);
            in_text = false;
        } else if let Some(s) = line.strip_prefix("msgstr ") {
            text = unquote(s);
            in_text = true;
        } else if line.starts_with('"') {
            if in_text { &mut text } else { &mut id }.push_str(&unquote(line));
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (c, c == '\\') {
            (_, false) => out.push(c),
            _ => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(c) => out.push(c),
                None => {}
            },
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn po_format() {
        let t = parse("msgid \"\"\nmsgstr \"head\\n\"\n\nmsgid \"a \\\"b\\\"\"\nmsgstr \"\"\n\"x\"\n\"y\"\n");
        assert_eq!(t["a \"b\""], "xy");
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn shipped_file_is_complete() {
        let t = parse(RU);
        assert!(t.len() > 100);
        let empty: Vec<_> = t.iter().filter(|(_, v)| v.is_empty()).map(|(k, _)| k).collect();
        assert!(empty.is_empty(), "{empty:?}");
    }
}
