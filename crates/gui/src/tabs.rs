//! The text field of Slint draws a tab as an empty box. While a text is being
//! edited a tab is shown as an arrow with fillers, and turned back afterwards.
//! An arrow without its fillers is just an arrow.

use std::ops::Range;

const ARROWS: [char; 3] = ['→', '►', '◊'];
const FILLER: char = '\u{a0}';
const FILL: usize = 3;

#[derive(Clone, Copy, Default)]
pub struct Tabs {
    arrow: Option<char>,
    /// The text has no such characters of its own.
    own_fillers: bool,
}

impl Tabs {
    /// Chooses an arrow that cannot be mistaken for what the text has.
    pub fn new(text: &str) -> Tabs {
        let taken = |c: &char| text.contains(&format!("{c}{FILLER}"));
        // A tab before a filler of the text would swallow it.
        let mixed = text.contains(&format!("\t{FILLER}"));
        Tabs {
            arrow: ARROWS.into_iter().find(|c| !taken(c) && !mixed),
            own_fillers: !text.contains(FILLER),
        }
    }

    /// What is typed by the Tab key.
    pub fn sign(&self) -> String {
        match self.arrow {
            Some(c) => std::iter::once(c).chain(std::iter::repeat_n(FILLER, FILL)).collect(),
            None => "\t".into(),
        }
    }

    pub fn show(&self, text: &str) -> String {
        text.replace('\t', &self.sign())
    }

    pub fn hide(&self, text: &str) -> String {
        text.replace(&self.sign(), "\t")
    }

    /// The same places in the shown text. They follow one another.
    pub fn shown(&self, text: &str, places: &[Range<usize>]) -> Vec<Range<usize>> {
        let more = self.sign().len() - 1;
        let (mut tabs, mut seen) = (0, 0);
        let mut to = |at: usize| {
            tabs += text.as_bytes()[seen..at].iter().filter(|b| **b == b'\t').count();
            seen = at;
            at + tabs * more
        };
        places.iter().map(|p| to(p.start)..to(p.end)).collect()
    }

    /// The place in the text itself.
    pub fn hidden(&self, shown: &str, at: usize) -> usize {
        self.hide(&shown[..at]).len()
    }

    /// After a part of a tab has been deleted, removes the rest of it.
    /// Returns the new text and the place of the cursor in it.
    pub fn repair(&self, text: &str) -> Option<(String, usize)> {
        let arrow = self.arrow?;
        let mut before = None;
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let c = rest.chars().next()?;
            if c != FILLER {
                before = Some((at, c));
                at += c.len_utf8();
                continue;
            }
            let len = rest.chars().take_while(|c| *c == FILLER).count();
            let end = at + len * FILLER.len_utf8();
            let from = match before {
                Some((i, c)) if c == arrow && len < FILL => Some(i),
                Some((_, c)) if c == arrow => None,
                _ if self.own_fillers && len == FILL => Some(at),
                _ => None,
            };
            if let Some(from) = from {
                return Some((format!("{}{}", &text[..from], &text[end..]), from));
            }
            before = None;
            at = end;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_lost() {
        let n = '\u{a0}';
        for text in [
            String::new(),
            "a\tb".into(),
            "\t\t\tx\n\ty".into(),
            "→\t→►".into(),
            format!("→{n}{n}{n}\tb"),
            format!("a{n}{n}\tb{n}"),
            format!("\t{n}"),
            format!("→{n}►{n}◊{n}\t"),
        ] {
            let t = Tabs::new(&text);
            let shown = t.show(&text);
            assert_eq!(t.hide(&shown), text, "{text:?}");
            assert_eq!(t.repair(&shown), None, "{text:?}");
        }
        assert!(!Tabs::new("a\tb").show("a\tb").contains('\t'));
    }

    #[test]
    fn places_among_tabs() {
        let text = "\ta\t\tb\t";
        for t in [Tabs::new(text), Tabs { arrow: None, own_fillers: false }] {
            let shown = t.show(text);
            let places = [0..1, 1..2, 2..5, 5..6];
            let there = t.shown(text, &places);
            for (p, s) in places.iter().zip(&there) {
                assert_eq!(t.hide(&shown[s.clone()]), text[p.clone()]);
                assert_eq!((t.hidden(&shown, s.start), t.hidden(&shown, s.end)), (p.start, p.end));
            }
        }
    }

    #[test]
    fn a_tab_is_deleted_at_once() {
        let t = Tabs::new("");
        let shown = t.show("x\ty");
        let last = shown.replacen("\u{a0}y", "y", 1);
        assert_eq!(t.repair(&last), Some(("xy".into(), 1)));
        let first = shown.replacen('→', "", 1);
        assert_eq!(t.repair(&first), Some(("xy".into(), 1)));
        // An arrow or a non-breaking space from elsewhere stays.
        assert_eq!(t.repair("a → b\u{a0}c"), None);
        assert_eq!(t.hide("a → b\u{a0}c"), "a → b\u{a0}c");
    }
}
