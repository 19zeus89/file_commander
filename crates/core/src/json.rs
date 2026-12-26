//! JSON laid out for reading. Only the spaces between its parts change: long
//! numbers, escapes, the order and repetition of fields, comments and even
//! mistakes stay the way they are in the file.

use crate::lines::{self, Lines, Needle, MAX_LINE};
use std::ops::Range;
use std::path::Path;

/// Larger files are shown only as text.
pub const LIMIT: u64 = 32 << 20;
/// The formatted text may be many times longer than the file.
const LONGEST: usize = 256 << 20;
const INDENT: usize = 2;
/// Deeper parts are not moved to the right any more.
const DEEPEST: usize = 50;

pub fn is_json(path: &Path) -> bool {
    let known = [
        "json", "jsonc", "jsonl", "ndjson", "jsonld", "geojson", "topojson", "webmanifest", "har",
        "ipynb", "gltf", "avsc",
    ];
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    ext.is_some_and(|e| known.contains(&e.as_str()))
}

/// What a part of a line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Key,
    Text,
    Number,
    /// true, false, null
    Word,
    /// Brackets, commas and colons.
    Sign,
    Comment,
    Wrong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Open,
    Close,
    Comma,
    Colon,
    Text,
    /// A string in quotes of a wrong kind.
    BadText,
    /// A string without its end; it takes the rest of the line.
    Torn,
    /// A comment up to the end of the line.
    Note,
    /// A comment with an end of its own.
    Block,
    Other,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// The length of a string up to its closing quote inclusive, and whether there
/// is one: strings do not go on in the next line.
fn closing(b: &[u8], quote: u8) -> (usize, bool) {
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\n' => return (i, false),
            c if c == quote => return (i + 1, true),
            b'\\' if b.get(i + 1).is_some_and(|c| *c != b'\n') => i += 2,
            _ => i += 1,
        }
    }
    (b.len(), false)
}

/// The kind and the length of what the text begins with; not of spaces.
fn token(s: &str) -> (Kind, usize) {
    let b = s.as_bytes();
    let comment = |i: usize| b[i] == b'/' && matches!(b.get(i + 1), Some(b'/' | b'*'));
    match b[0] {
        b'{' | b'[' => (Kind::Open, 1),
        b'}' | b']' => (Kind::Close, 1),
        b',' => (Kind::Comma, 1),
        b':' => (Kind::Colon, 1),
        q @ (b'"' | b'\'') => {
            let (len, closed) = closing(&b[1..], q);
            let kind = match (closed, q) {
                (false, _) => Kind::Torn,
                (true, b'"') => Kind::Text,
                _ => Kind::BadText,
            };
            (kind, len + 1)
        }
        _ if comment(0) && b[1] == b'/' => (Kind::Note, memchr::memchr(b'\n', b).unwrap_or(b.len())),
        _ if comment(0) => (Kind::Block, s[2..].find("*/").map_or(b.len(), |i| i + 4)),
        _ => {
            let ends = |i: usize| {
                is_space(b[i]) || b"{}[]:,\"'".contains(&b[i]) || comment(i)
            };
            (Kind::Other, (1..b.len()).find(|i| ends(*i)).unwrap_or(b.len()))
        }
    }
}

fn is_number(s: &str) -> bool {
    let b = s.strip_prefix('-').unwrap_or(s).as_bytes();
    let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut at = digits(0);
    if at == 0 || (at > 1 && b[0] == b'0') {
        return false;
    }
    if b.get(at) == Some(&b'.') {
        let n = digits(at + 1);
        if n == 0 {
            return false;
        }
        at += 1 + n;
    }
    if matches!(b.get(at), Some(b'e' | b'E')) {
        at += 1 + matches!(b.get(at + 1), Some(b'+' | b'-')) as usize;
        let n = digits(at);
        if n == 0 {
            return false;
        }
        at += n;
    }
    at == b.len()
}

fn is_word(s: &str) -> bool {
    matches!(s, "true" | "false" | "null")
}

/// Finds the first mistake. Comments, a comma after the last item and several
/// documents on lines of their own are common enough not to be one.
struct Check {
    /// Whether every open bracket is that of an object.
    open: Vec<bool>,
    want: Want,
}

#[derive(Clone, Copy, PartialEq)]
enum Want {
    Value,
    ItemOrEnd,
    KeyOrEnd,
    Colon,
    CommaOrEnd,
    /// A whole document has been read.
    Nothing,
}

impl Check {
    /// False if something else should have been here.
    fn step(&mut self, kind: Kind, text: &str, new_line: bool) -> bool {
        let value = match self.want {
            Want::Value | Want::ItemOrEnd => true,
            Want::Nothing => new_line,
            _ => false,
        };
        let (fine, want) = match kind {
            Kind::Note | Kind::Block => return true,
            Kind::Open => {
                let object = text == "{";
                self.open.push(object);
                (value, Some(if object { Want::KeyOrEnd } else { Want::ItemOrEnd }))
            }
            Kind::Close => {
                let same = self.open.pop() == Some(text == "}");
                let ends = [Want::ItemOrEnd, Want::KeyOrEnd, Want::CommaOrEnd];
                (same && ends.contains(&self.want), None)
            }
            Kind::Comma => {
                let object = self.open.last() == Some(&true);
                let want = if object { Want::KeyOrEnd } else { Want::ItemOrEnd };
                (self.want == Want::CommaOrEnd, Some(want))
            }
            Kind::Colon => (self.want == Want::Colon, Some(Want::Value)),
            Kind::Text if self.want == Want::KeyOrEnd => (true, Some(Want::Colon)),
            Kind::Text => (value, None),
            Kind::BadText | Kind::Torn => (false, None),
            Kind::Other => (value && (is_word(text) || is_number(text)), None),
        };
        let done = if self.open.is_empty() { Want::Nothing } else { Want::CommaOrEnd };
        self.want = want.unwrap_or(done);
        fine
    }
}

/// A formatted document.
#[derive(Debug, Default)]
pub struct Json {
    text: String,
    starts: Vec<u32>,
    /// Lines that only continue the previous ones.
    broken: Vec<usize>,
    /// Lines that begin inside of a string (then its quote is here) or of a
    /// comment (`*` or `/`).
    inside: Vec<(usize, u8)>,
    /// The line of the file with the first mistake.
    pub error: Option<usize>,
}

impl Json {
    /// None if the result would be too long.
    pub fn new(source: &str) -> Option<Json> {
        let unified;
        let source = if source.contains('\r') {
            unified = source.replace("\r\n", "\n");
            &unified
        } else {
            source
        };
        let mut out = Json { starts: vec![0], ..Default::default() };
        let mut check = Check { open: Vec::new(), want: Want::Value };
        let mut depth = 0usize;
        // The last part, and the last one that is not a comment.
        let (mut last, mut before) = (None, None);
        let mut mistake = None;
        let spaces = " ".repeat(DEEPEST * INDENT);
        let b = source.as_bytes();
        let mut at = 0;
        loop {
            let from = at;
            while at < b.len() && is_space(b[at]) {
                at += 1;
            }
            if at == b.len() {
                break;
            }
            let new_line = b[from..at].contains(&b'\n');
            let (kind, len) = token(&source[at..]);
            let text = &source[at..at + len];
            if !check.step(kind, text, new_line) && mistake.is_none() {
                mistake = Some(at);
            }
            if kind == Kind::Close {
                depth = depth.saturating_sub(1);
            }
            let after_comment = matches!(last, Some(Kind::Note | Kind::Block));
            // Whether a new line begins here, or else a space is needed.
            let gap = match (before, kind) {
                _ if last.is_none() => None,
                (_, Kind::Note | Kind::Block) => Some(new_line),
                _ if after_comment && new_line || last == Some(Kind::Torn) => Some(true),
                (_, Kind::Close) => (last != Some(Kind::Open)).then_some(true),
                (_, Kind::Comma | Kind::Colon) => None,
                (Some(Kind::Open | Kind::Comma), _) => Some(true),
                (Some(Kind::Colon) | None, _) => Some(false),
                // There should have been a comma, or it is another document.
                _ => Some(depth == 0),
            };
            match gap {
                Some(true) => {
                    out.text.push('\n');
                    out.begin(false, 0);
                    out.text.push_str(&spaces[..depth.min(DEEPEST) * INDENT]);
                }
                Some(false) => out.text.push(' '),
                None => {}
            }
            out.put(text, match kind {
                Kind::Text | Kind::BadText | Kind::Torn => b[at],
                Kind::Note => b'/',
                Kind::Block => b'*',
                _ => 0,
            });
            if kind == Kind::Open {
                depth += 1;
            }
            if out.text.len() > LONGEST {
                return None;
            }
            last = Some(kind);
            if !matches!(kind, Kind::Note | Kind::Block) {
                before = last;
            }
            at += len;
        }
        if mistake.is_none() && before.is_some() && check.want != Want::Nothing {
            // Something is missing after the last part.
            mistake = Some(source.trim_end().len());
        }
        out.error = mistake.map(|at| 1 + memchr::memchr_iter(b'\n', &b[..at]).count());
        Some(out)
    }

    fn begin(&mut self, broken: bool, inside: u8) {
        let n = self.starts.len();
        self.starts.push(self.text.len() as u32);
        if broken {
            self.broken.push(n);
        }
        if inside != 0 {
            self.inside.push((n, inside));
        }
    }

    /// Adds a part, breaking the lines that become too long.
    fn put(&mut self, text: &str, inside: u8) {
        let room = |s: &Json| {
            let start = s.starts.last().map_or(0, |s| *s as usize);
            MAX_LINE.saturating_sub(s.text.len() - start)
        };
        if inside != b'*' && text.len() <= room(self) {
            self.text.push_str(text);
            return;
        }
        let mut begun = false;
        for (i, mut line) in text.split('\n').enumerate() {
            if i > 0 {
                self.text.push('\n');
                self.begin(false, inside);
            }
            while line.len() > room(self) {
                let mut cut = room(self);
                while !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                // An escape and the end of a comment are not torn apart.
                let head = &line.as_bytes()[..cut];
                let slashes = head.iter().rev().take_while(|b| **b == b'\\').count();
                if slashes % 2 == 1 || (inside == b'*' && head.last() == Some(&b'*')) {
                    cut -= 1;
                }
                self.text.push_str(&line[..cut]);
                begun |= cut > 0;
                self.begin(true, if begun { inside } else { 0 });
                line = &line[cut..];
            }
            self.text.push_str(line);
            begun = true;
        }
    }

    /// The bytes of a line where parts of it begin. `line` is its text.
    pub fn tones(&self, n: usize, line: &str) -> Vec<(usize, Tone)> {
        let mut out = Vec::new();
        let mut at = 0;
        if let Ok(i) = self.inside.binary_search_by_key(&n, |l| l.0) {
            let (tone, len) = match self.inside[i].1 {
                b'/' => (Tone::Comment, line.len()),
                b'*' => (Tone::Comment, line.find("*/").map_or(line.len(), |i| i + 2)),
                quote => (Tone::Text, closing(line.as_bytes(), quote).0),
            };
            out.push((0, tone));
            at = len;
        }
        loop {
            at += line.as_bytes()[at..].iter().take_while(|b| is_space(**b)).count();
            if at == line.len() {
                return out;
            }
            let (kind, len) = token(&line[at..]);
            let (text, rest) = line[at..].split_at(len);
            let tone = match kind {
                Kind::Text | Kind::BadText if rest.trim_start().starts_with(':') => Tone::Key,
                Kind::Text | Kind::BadText | Kind::Torn => Tone::Text,
                Kind::Note | Kind::Block => Tone::Comment,
                Kind::Other if is_word(text) => Tone::Word,
                Kind::Other if is_number(text) => Tone::Number,
                Kind::Other => Tone::Wrong,
                _ => Tone::Sign,
            };
            out.push((at, tone));
            at += len;
        }
    }
}

impl Lines for Json {
    fn count(&self) -> usize {
        self.starts.len()
    }

    fn line(&self, n: usize) -> String {
        let Some(&from) = self.starts.get(n) else { return String::new() };
        let to = self.starts.get(n + 1).map_or(self.text.len(), |s| *s as usize);
        let line = self.text[from as usize..to].trim_end_matches('\n');
        let visible = |c: char| if c.is_control() && c != '\t' { '·' } else { c };
        line.chars().map(visible).collect()
    }

    fn is_continued(&self, n: usize) -> bool {
        self.broken.binary_search(&(n + 1)).is_ok()
    }

    fn number(&self, n: usize) -> usize {
        lines::number(&self.broken, n)
    }

    fn may_have(&self, lines: Range<usize>, needle: &Needle) -> bool {
        let start = |n: usize| self.starts.get(n).map_or(self.text.len(), |s| *s as usize);
        // A place may end in the next part of a broken line.
        let mut to = (start(lines.end) + 4 * needle.text.len()).min(self.text.len());
        while !self.text.is_char_boundary(to) {
            to -= 1;
        }
        needle.text.contains('·') || needle.is_in(&self.text[start(lines.start)..to])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lay(source: &str) -> (String, Option<usize>) {
        let j = Json::new(source).unwrap();
        ((0..j.count()).map(|n| j.line(n)).collect::<Vec<_>>().join("\n"), j.error)
    }

    #[test]
    fn names() {
        assert!(is_json(Path::new("a/B.JSON")) && is_json(Path::new("x.ipynb")));
        assert!(!is_json(Path::new("json")) && !is_json(Path::new("a.js")));
    }

    #[test]
    fn layout() {
        let source = r#"{"b":[1,2.50,{"x":null}],"a":{},"e":[ ],"b":"q\"{,}","n":12345678901234567890}"#;
        let want = r#"{
  "b": [
    1,
    2.50,
    {
      "x": null
    }
  ],
  "a": {},
  "e": [],
  "b": "q\"{,}",
  "n": 12345678901234567890
}"#;
        assert_eq!(lay(source), (want.to_string(), None));
        // What is formatted already does not change.
        assert_eq!(lay(want), (want.to_string(), None));
        assert_eq!(lay(&want.replace('\n', "\r\n")), (want.to_string(), None));
        assert_eq!(lay(""), (String::new(), None));
        assert_eq!(lay("{\"a\":1}\n{\"a\":2}\n").0, "{\n  \"a\": 1\n}\n{\n  \"a\": 2\n}");
        assert_eq!(lay("{\"a\":1}\n{\"a\":2}\n").1, None);
    }

    #[test]
    fn comments_stay_where_they_were() {
        let source = "// head\n{ // open\n\"a\": 1, // one\n/* two\n   lines */\n\"b\": /* in */ [1 // x\n, 2,],\n}";
        let want = "// head\n{ // open\n  \"a\": 1, // one\n  /* two\n   lines */\n  \"b\": /* in */ [\n    1 // x\n    ,\n    2,\n  ],\n}";
        assert_eq!(lay(source), (want.to_string(), None));
        assert_eq!(lay("[/* x */]").0, "[ /* x */\n]");
    }

    #[test]
    fn mistakes() {
        let wrong = [
            ("{\n\"a\": 1\n\"b\": 2}", 3),
            ("{\"a\":}", 1),
            ("[1,\n2\n", 2),
            ("[1}\n", 1),
            ("{\"a\":1}}", 1),
            ("[1,\n\nwhat]", 3),
            ("[01]", 1),
            ("['a']", 1),
            ("[\"open\n]", 1),
            ("{a:1}", 1),
            ("{,}", 1),
            ("1 2", 1),
            ("{\"a\"", 1),
        ];
        for (source, line) in wrong {
            assert_eq!(lay(source).1, Some(line), "{source}");
        }
        for source in ["[1,2,]", "-0.5e+7", "\"\\\\\"", "null", "[[],{}]", " \n", "// only a note"] {
            assert_eq!(lay(source).1, None, "{source}");
        }
    }

    /// Nothing but the spaces between the parts may change, whatever is inside.
    #[test]
    fn nothing_is_lost() {
        let bits = [
            "{", "}", "[", "]", ",", ":", "\"a b\"", "'c  d'", "\"open", "1.5", "true", "//x y\n",
            "/* p\n q */", "/", "*/", "ж漢", "\\", "\n", " ", "\"\\\"\"",
        ];
        let solid = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let mut seed = 7u64;
        for _ in 0..5_000 {
            let mut source = String::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                source += bits[(seed >> 33) as usize % bits.len()];
            }
            let (text, _) = lay(&source);
            assert_eq!(solid(&text), solid(&source), "{source:?}");
            // It is stable, too.
            assert_eq!(lay(&text).0, text, "{source:?}");
        }
    }

    #[test]
    fn long_lines_are_broken_and_keep_their_colours() {
        let long = "ab\\\\\\\"ж".repeat(2000);
        let source = format!("{{\"k\":\"{long}\",\"z\":1}}");
        let j = Json::new(&source).unwrap();
        assert!(j.count() > 6 && (0..j.count()).all(|n| j.line(n).len() <= MAX_LINE));
        assert_eq!(j.error, None);
        let whole: String = (0..j.count()).map(|n| j.line(n)).collect();
        assert_eq!(whole, format!("{{  \"k\": \"{long}\",  \"z\": 1}}"));
        let last = j.count() - 3;
        assert!(j.is_continued(last - 1) && !j.is_continued(last));
        assert_eq!([0, 1, 2, last, last + 1].map(|n| j.number(n)), [1, 2, 2, 2, 3]);
        for n in 2..last {
            assert_eq!(j.tones(n, &j.line(n)), [(0, Tone::Text)]);
        }
        let end = j.line(last);
        assert_eq!(j.tones(last, &end), [(0, Tone::Text), (end.len() - 1, Tone::Sign)]);
    }

    #[test]
    fn colours() {
        let j = Json::new("{\"a\":[-1,true,oops,\"s\"],/* 1\n2 */\"b\":null}").unwrap();
        let tones = |n: usize| {
            let line = j.line(n);
            j.tones(n, &line).into_iter().map(|t| t.1).collect::<Vec<_>>()
        };
        use Tone::*;
        assert_eq!(tones(1), [Key, Sign, Sign]);
        assert_eq!([tones(2)[0], tones(3)[0], tones(4)[0], tones(5)[0]], [Number, Word, Wrong, Text]);
        assert_eq!(tones(6), [Sign, Sign, Comment]);
        assert_eq!(tones(7), [Comment]);
        assert_eq!(tones(8), [Key, Sign, Word]);
    }

    #[test]
    fn depth_does_not_blow_it_up() {
        let j = Json::new(&"[".repeat(200_000)).unwrap();
        assert_eq!(j.count(), 200_000);
        assert_eq!(j.error, Some(1));
        assert!(Json::new(&"[".repeat(3 << 20)).is_none());
    }
}
