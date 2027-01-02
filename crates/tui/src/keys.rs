//! Names of keys, the same as in the GUI: "Ctrl+Shift+F5".

use commander_core::keyboard::{is_tilde, latin};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::HashSet;

/// Windows types a character that the keyboard layout does not have ("&" on a
/// Russian one, or anything pasted by the terminal) as an Alt code, and that
/// comes as the release of a key that nobody has pressed.
#[derive(Default)]
pub struct Presses {
    held: HashSet<char>,
}

impl Presses {
    /// Leaves only what counts as a press.
    pub fn filter(&mut self, mut e: KeyEvent) -> Option<KeyEvent> {
        let low = |c: char| c.to_lowercase().next().unwrap_or(c);
        match (e.kind, e.code) {
            (KeyEventKind::Release, KeyCode::Char(c)) => {
                if self.held.remove(&low(c)) {
                    return None;
                }
                // Released after Shift, so the character is another one.
                if !self.held.is_empty() {
                    self.held.clear();
                    return None;
                }
                e.kind = KeyEventKind::Press;
                e.modifiers = KeyModifiers::NONE;
                Some(e)
            }
            (KeyEventKind::Release, _) => None,
            (_, KeyCode::Char(c)) => {
                self.held.insert(low(c));
                Some(e)
            }
            _ => Some(e),
        }
    }
}

pub fn name(e: &KeyEvent) -> String {
    let ctrl = e.modifiers.contains(KeyModifiers::CONTROL);
    let alt = e.modifiers.contains(KeyModifiers::ALT);
    let mut shift = e.modifiers.contains(KeyModifiers::SHIFT);
    let base = match e.code {
        KeyCode::Char(' ') => "Space".to_string(),
        KeyCode::Char(c) if (ctrl || alt) && is_tilde(c) => {
            shift = false;
            "~".into()
        }
        KeyCode::Char(c) => {
            let l = latin(c.to_lowercase().next().unwrap_or(c));
            shift &= l.is_ascii_alphanumeric();
            l.to_uppercase().collect()
        }
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Backspace => "Backspace".into(),
        KeyCode::Enter => "Enter".into(),
        KeyCode::Left => "Left".into(),
        KeyCode::Right => "Right".into(),
        KeyCode::Up => "Up".into(),
        KeyCode::Down => "Down".into(),
        KeyCode::Home => "Home".into(),
        KeyCode::End => "End".into(),
        KeyCode::PageUp => "PgUp".into(),
        KeyCode::PageDown => "PgDn".into(),
        KeyCode::Tab => "Tab".into(),
        KeyCode::BackTab => {
            shift = true;
            "Tab".into()
        }
        KeyCode::Delete => "Del".into(),
        KeyCode::Insert => "Ins".into(),
        KeyCode::Esc => "Esc".into(),
        _ => return String::new(),
    };
    let mut s = String::new();
    for (on, name) in [(ctrl, "Ctrl+"), (alt, "Alt+"), (shift, "Shift+")] {
        if on {
            s += name;
        }
    }
    s + &base
}

/// A character to be typed, as opposed to a shortcut.
pub fn typed(e: &KeyEvent) -> Option<char> {
    let KeyCode::Char(c) = e.code else { return None };
    let ctrl = e.modifiers.contains(KeyModifiers::CONTROL);
    let alt = e.modifiers.contains(KeyModifiers::ALT);
    // AltGr arrives as Ctrl+Alt.
    (ctrl == alt).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_without_a_key() {
        let mut p = Presses::default();
        let mut typed = String::new();
        use KeyEventKind::{Press, Release};
        // "A&b", where Shift is released before the key of "A", then "7" as
        // Shift+7 on a layout where that gives "?".
        for (c, kind) in [
            ('A', Press),
            ('a', Release),
            ('&', Release),
            ('b', Press),
            ('b', Release),
            ('?', Press),
            ('7', Release),
            ('#', Release),
        ] {
            let e = KeyEvent::new_with_kind(KeyCode::Char(c), KeyModifiers::NONE, kind);
            if let Some(KeyEvent { code: KeyCode::Char(c), .. }) = p.filter(e) {
                typed.push(c);
            }
        }
        assert_eq!(typed, "A&b?#");
    }

    #[test]
    fn names() {
        let k = |c, m| name(&KeyEvent::new(c, m));
        assert_eq!(k(KeyCode::Char('щ'), KeyModifiers::CONTROL), "Ctrl+O");
        assert_eq!(k(KeyCode::Char('+'), KeyModifiers::SHIFT), "+");
        assert_eq!(k(KeyCode::F(5), KeyModifiers::ALT), "Alt+F5");
        assert_eq!(k(KeyCode::BackTab, KeyModifiers::SHIFT), "Shift+Tab");
        assert_eq!(typed(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)), None);
    }
}
