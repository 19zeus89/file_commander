//! The keys of commands: those of the program and those that the user has chosen
//! instead. All of them work in the panels; the viewer, the editor and the fields
//! for text have keys of their own.

use crate::commands::{find, COMMANDS};
use std::collections::BTreeMap;

pub const OS: &str = std::env::consts::OS;

/// Commands with other keys than the usual ones.
pub type Own = BTreeMap<String, Vec<String>>;

/// The usual keys, without those that the user has given to other commands.
fn usual(own: &Own, name: &str) -> Vec<String> {
    let taken = |k: &str| own.iter().any(|(n, keys)| n != name && keys.iter().any(|t| t == k));
    let keys = find(name).map_or(&[][..], |c| c.keys);
    keys.iter().filter(|k| !taken(k)).map(|k| k.to_string()).collect()
}

pub fn of(own: &Own, name: &str) -> Vec<String> {
    own.get(name).cloned().unwrap_or_else(|| usual(own, name))
}

/// The command of a key. Names that this version does not know keep their keys.
pub fn command(own: &Own, key: &str) -> Option<String> {
    let chosen = own.iter().find(|(_, keys)| keys.iter().any(|k| k == key)).map(|(name, _)| name.clone());
    let usual = || COMMANDS.iter().find(|c| c.keys.contains(&key) && !own.contains_key(c.name)).map(|c| c.name.into());
    chosen.or_else(usual)
}

fn put(own: &mut Own, name: &str, keys: Vec<String>) {
    own.remove(name);
    if usual(own, name) != keys {
        own.insert(name.into(), keys);
    }
}

/// Gives a key to a command and takes it from the one that had it.
pub fn give(own: &mut Own, name: &str, key: &str) {
    if let Some(old) = command(own, key).filter(|old| old != name) {
        take(own, &old, key);
    }
    let mut keys = of(own, name);
    if !keys.iter().any(|k| k == key) {
        keys.push(key.into());
    }
    put(own, name, keys);
}

pub fn take(own: &mut Own, name: &str, key: &str) {
    let mut keys = of(own, name);
    keys.retain(|k| k != key);
    put(own, name, keys);
}

pub fn reset(own: &mut Own, name: &str) {
    own.remove(name);
}

/// Why a key cannot be given to any command.
pub fn refusal(key: &str) -> Option<&'static str> {
    const MOVE: [&str; 9] = ["Up", "Down", "Left", "Right", "PgUp", "PgDn", "Home", "End", "Tab"];
    let bare = key.strip_prefix("Shift+").unwrap_or(key);
    match bare {
        _ if MOVE.contains(&bare) => Some("This key moves the cursor"),
        "Ins" | "Space" if bare == key => Some("This key marks files"),
        "Enter" | "Esc" if bare == key => Some("The panels need this key themselves"),
        "Alt+F4" | "Alt+Tab" | "Alt+Esc" | "Alt+Space" | "Ctrl+Esc" => Some("The system takes this key"),
        _ if bare.chars().count() == 1 && bare.chars().all(char::is_alphanumeric) => {
            Some("Letters and digits alone are for typing")
        }
        _ => None,
    }
}

/// What a key does besides the commands.
pub fn built_in(key: &str) -> Option<&'static str> {
    let digit = |prefix: &str| key.strip_prefix(prefix).is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit());
    match () {
        _ if digit("Alt+") => Some("Tab by number"),
        _ if digit("Ctrl+") => Some("Drive by number"),
        _ => None,
    }
}

/// Keys of a profile that cannot work: a key of two commands, a refused one, a
/// command that is not known.
pub fn problems(own: &Own, known: &dyn Fn(&str) -> bool) -> Vec<(String, Problem)> {
    let mut out = Vec::new();
    let mut seen = BTreeMap::<&str, &str>::new();
    for (name, keys) in own {
        if !known(name) {
            out.push((name.clone(), Problem::Unknown));
            continue;
        }
        for key in keys {
            if let Some(why) = refusal(key) {
                out.push((name.clone(), Problem::Refused(key.clone(), why)));
            } else if let Some(first) = seen.insert(key, name) {
                out.push((name.clone(), Problem::Twice(key.clone(), first.into())));
            }
        }
    }
    out
}

#[derive(Debug, PartialEq)]
pub enum Problem {
    Unknown,
    Refused(String, &'static str),
    /// The key and the other command.
    Twice(String, String),
}

/// Leaves out what [`problems`] finds. A command that loses all its keys this way
/// has the usual ones.
pub fn clean(own: &mut Own, known: &dyn Fn(&str) -> bool) {
    let mut seen = Vec::<String>::new();
    own.retain(|name, keys| {
        if !known(name) {
            return false;
        }
        let without = keys.is_empty();
        keys.retain(|k| {
            let good = refusal(k).is_none() && !seen.contains(k);
            seen.push(k.clone());
            good
        });
        without || !keys.is_empty()
    });
}

/// A key as the user sees it.
pub fn shown(key: &str) -> String {
    if cfg!(target_os = "macos") {
        return mac_key(key);
    }
    let (start, base) = match key.rfind('+') {
        Some(i) if i + 1 < key.len() => key.split_at(i + 1),
        _ => ("", key),
    };
    let sign = match base {
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        other => other,
    };
    format!("{start}{sign}")
}

/// The keys as macOS writes them. Command is there what Ctrl is elsewhere. They
/// are only shown: as keys of the menu they would be taken from text fields.
fn mac_key(key: &str) -> String {
    let (mut rest, mut out) = (key, String::new());
    for (name, sign) in [("Ctrl+", "⌘"), ("Alt+", "⌥"), ("Shift+", "⇧")] {
        if let Some(r) = rest.strip_prefix(name).filter(|r| !r.is_empty()) {
            out += sign;
            rest = r;
        }
    }
    out + match rest {
        "Enter" => "↩",
        "Del" => "⌦",
        "Backspace" => "⌫",
        "Tab" => "⇥",
        "Esc" => "⎋",
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        "PgUp" => "⇞",
        "PgDn" => "⇟",
        "Home" => "↖",
        "End" => "↘",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(own: &Own, name: &str) -> String {
        of(own, name).join(" ")
    }

    #[test]
    fn a_key_has_one_command() {
        let mut own = Own::new();
        assert_eq!(command(&own, "F5").as_deref(), Some("Copy"));
        give(&mut own, "View", "F5");
        assert_eq!((keys(&own, "View"), keys(&own, "Copy")), ("F3 F5".into(), String::new()));
        assert_eq!(command(&own, "F5").as_deref(), Some("View"));
        // The usual key does not come back while another command has it.
        reset(&mut own, "Copy");
        assert_eq!(keys(&own, "Copy"), "");
        give(&mut own, "Copy", "F5");
        assert!(own.get("Copy").is_none(), "as usual again");
        assert_eq!((keys(&own, "View"), command(&own, "F5").as_deref()), ("F3".into(), Some("Copy")));
        take(&mut own, "Copy", "F5");
        assert_eq!(command(&own, "F5"), None);
        reset(&mut own, "Copy");
        assert_eq!(command(&own, "F5").as_deref(), Some("Copy"));
    }

    #[test]
    fn own_keys_win_over_new_usual_ones() {
        // The user had this key before the program gave it to "Palette".
        let own: Own = [("User.1".to_string(), vec!["Ctrl+Shift+P".to_string()])].into();
        assert_eq!(command(&own, "Ctrl+Shift+P").as_deref(), Some("User.1"));
        assert_eq!(keys(&own, "Palette"), "");
    }

    #[test]
    fn some_keys_are_refused() {
        for key in ["A", "Shift+A", "7", "Tab", "Shift+Up", "Enter", "Alt+F4", "Space"] {
            assert!(refusal(key).is_some(), "{key}");
        }
        for key in ["Ctrl+A", "F5", "Shift+Enter", "+", "*", "Ctrl+1", "Alt+Up", "Shift+Ins", "Ctrl+Up"] {
            assert!(refusal(key).is_none(), "{key}");
        }
        for key in COMMANDS.iter().flat_map(|c| c.keys).filter(|k| **k != "Enter") {
            assert!(refusal(key).is_none(), "{key} is a usual one");
        }
        assert_eq!((built_in("Ctrl+1"), built_in("Alt+F1")), (Some("Drive by number"), None));
    }

    #[test]
    fn a_foreign_profile_is_checked() {
        let one = |n: &str, k: &str| (n.to_string(), vec![k.to_string()]);
        let mut own: Own = [one("Copy", "F5"), one("Edit", "F5"), one("NoSuch", "F6"), one("View", "Tab")].into();
        let found = problems(&own, &|n| find(n).is_some());
        assert_eq!(
            found,
            [
                ("Edit".into(), Problem::Twice("F5".into(), "Copy".into())),
                ("NoSuch".into(), Problem::Unknown),
                ("View".into(), Problem::Refused("Tab".into(), "This key moves the cursor")),
            ]
        );
        own.insert("PackFiles".into(), Vec::new());
        clean(&mut own, &|n| find(n).is_some());
        let who = ["F3", "F4", "F5", "F6"].map(|k| command(&own, k).unwrap_or_default());
        assert_eq!(who, ["View", "Edit", "Copy", "Rename"], "the usual keys are back");
        assert!(own["PackFiles"].is_empty(), "without keys on purpose");
    }

    #[test]
    fn keys_as_they_are_shown() {
        if !cfg!(target_os = "macos") {
            assert_eq!(["Alt+Left", "Ctrl++", "+", "F5", "Down"].map(shown), ["Alt+←", "Ctrl++", "+", "F5", "↓"]);
        }
    }

    #[test]
    fn keys_of_macos() {
        assert_eq!(mac_key("Ctrl+Shift+F5"), "⌘⇧F5");
        assert_eq!(mac_key("Alt+Shift+Enter"), "⌥⇧↩");
        assert_eq!((mac_key("+"), mac_key("Ctrl++"), mac_key("Ctrl+-")), ("+".into(), "⌘+".into(), "⌘-".into()));
    }
}
