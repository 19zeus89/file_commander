//! Putting another text in the places that were found, for the editor.

use crate::lines::Needle;
use regex::Captures;
use std::ops::Range;

/// What is put in the place of a found text.
#[derive(Clone, Copy, Debug, Default)]
pub struct Change<'a> {
    pub with: &'a str,
    /// `CAT` becomes `DOG`, `Cat` becomes `Dog`.
    pub keep_case: bool,
}

impl Change<'_> {
    fn of(&self, needle: &Needle, found: &Captures) -> String {
        let with = if needle.rules.regex { expand(self.with, found) } else { self.with.to_string() };
        if self.keep_case { like(&found[0], with) } else { with }
    }

    /// The new text for one place. `None` if the text is not there any more.
    pub fn at(&self, needle: &Needle, text: &str, place: &Range<usize>) -> Option<String> {
        let found = needle.pattern().captures_at(text, place.start)?;
        (found.get(0)?.range() == *place).then(|| self.of(needle, &found))
    }

    /// The new text of a part, with all the places in it changed, and their number.
    pub fn all(&self, needle: &Needle, text: &str, part: Range<usize>) -> (String, usize) {
        let (mut out, mut count, mut done) = (String::new(), 0, part.start);
        for place in needle.all_from(text, part.start).take_while(|p| p.end <= part.end) {
            let Some(new) = self.at(needle, text, &place) else { continue };
            out += &text[done..place.start];
            out += &new;
            done = place.end;
            count += 1;
        }
        out += &text[done..part.end];
        (out, count)
    }
}

/// `$1` is the first group of the expression, `$0` and `$&` are all of it, `$$`
/// is the sign itself; `\n`, `\t` and `\\` are what they always are.
fn expand(with: &str, found: &Captures) -> String {
    let mut out = String::new();
    let mut rest = with;
    while let Some(at) = rest.find(['$', '\\']) {
        out += &rest[..at];
        let (sign, tail) = rest[at..].split_at(1);
        let digits = tail.bytes().take(2).take_while(u8::is_ascii_digit).count();
        // `$12` is the group 1 and a 2 if there are not so many groups.
        let group = (1..=digits).rev().find_map(|n| {
            let number: usize = tail[..n].parse().ok()?;
            (number < found.len()).then_some((number, n))
        });
        let next = tail.chars().next();
        let (new, used) = match (sign, next, group) {
            ("$", _, Some((group, n))) => (found.get(group).map_or("", |m| m.as_str()), n),
            ("$", Some('&'), _) => (&found[0], 1),
            ("$", Some('$'), _) => ("$", 1),
            ("\\", Some('n'), _) => ("\n", 1),
            ("\\", Some('t'), _) => ("\t", 1),
            ("\\", Some('\\'), _) => ("\\", 1),
            _ => (sign, 0),
        };
        out += new;
        rest = &tail[used..];
    }
    out + rest
}

/// The new text with the capital letters where the old one has them.
fn like(old: &str, new: String) -> String {
    let letters = |s: &str, f: fn(char) -> bool| s.chars().any(f);
    let (lower, upper) = (letters(old, char::is_lowercase), letters(old, char::is_uppercase));
    let first = old.chars().next().unwrap_or(' ');
    let mut chars = new.chars();
    match (lower, upper) {
        // One capital letter says nothing about the others.
        (false, true) if old.chars().filter(|c| c.is_alphabetic()).count() > 1 => new.to_uppercase(),
        (true, false) => new.to_lowercase(),
        (_, true) if first.is_uppercase() => {
            chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
        }
        (true, true) if first.is_lowercase() => {
            chars.next().map_or(String::new(), |c| c.to_lowercase().chain(chars).collect())
        }
        _ => new,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::Rules;

    fn all(text: &str, what: &str, rules: Rules, with: &str, keep_case: bool) -> (String, usize) {
        Change { with, keep_case }.all(&Needle::with(what, rules).unwrap(), text, 0..text.len())
    }

    #[test]
    fn plain_text() {
        let plain = Rules::default();
        assert_eq!(all("Кот и кот", "кот", plain, "$1\\n", false), ("$1\\n и $1\\n".into(), 2));
        assert_eq!(all("aaa", "a", plain, "aa", false), ("aaaaaa".into(), 3));
        assert_eq!(all("a-b", "-", plain, "", false), ("ab".into(), 1));
        assert_eq!(all("ab", "x", plain, "y", false), ("ab".into(), 0));
        let words = Rules { words: true, case: true, ..plain };
        assert_eq!(all("cat cats Cat", "cat", words, "dog", false), ("dog cats Cat".into(), 1));
    }

    #[test]
    fn the_same_case() {
        let to = |text: &str, with: &str| all(text, "cat", Rules::default(), with, true).0;
        assert_eq!(to("cat Cat CAT cAt", "Dog"), "dog Dog DOG dog");
        assert_eq!(to("Cat", "bigDog"), "BigDog");
        let one = Rules { regex: true, ..Rules::default() };
        assert_eq!(all("A a 1", "[a1]", one, "xy", true).0, "Xy xy xy");
    }

    #[test]
    fn groups_of_an_expression() {
        let to = |text: &str, what: &str, with: &str| {
            all(text, what, Rules { regex: true, ..Rules::default() }, with, false).0
        };
        assert_eq!(to("x=1, y=22", r"(\w)=(\d+)", "$2:$1"), "1:x, 22:y");
        assert_eq!(to("ab", "(a)(b)", "$12$0$&$$$3\\"), "a2abab$$3\\");
        assert_eq!(to("a;b", ";", r"\n\t\\\q"), "a\n\t\\\\qb");
        assert_eq!(to("one\ntwo", "^", "- "), "one\ntwo");
        assert_eq!(to("one\ntwo", "^(.)", "- $1"), "- one\n- two");
    }

    #[test]
    fn only_a_part() {
        let n = Needle::new("a").unwrap();
        let c = Change { with: "bb", keep_case: false };
        assert_eq!(c.all(&n, "aaaa", 1..3), ("bbbb".into(), 2));
        assert_eq!(c.at(&n, "xa", &(1..2)), Some("bb".into()));
        assert_eq!(c.at(&n, "xa", &(0..1)), None);
    }
}
