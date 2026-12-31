//! What the texts in the viewer have in common: lines, their numbers and a way
//! to find something in them.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

/// Longer lines are broken, so a file without line ends is still usable.
pub const MAX_LINE: usize = 2048;

pub trait Lines {
    fn count(&self) -> usize;
    fn line(&self, n: usize) -> String;
    /// Whether the line is only a part of a longer one that had to be broken.
    fn is_continued(&self, _n: usize) -> bool {
        false
    }
    /// The number people know the line by; the parts of a broken one share it.
    fn number(&self, n: usize) -> usize {
        n + 1
    }
    /// Waits until a line is counted, if they still are, or there are no more.
    fn wait(&self, _n: usize, _stop: &AtomicBool) {}
    /// Whether it makes sense to look for the text in these lines one by one.
    fn may_have(&self, _lines: Range<usize>, _needle: &Needle) -> bool {
        true
    }
}

impl<T: Lines + ?Sized> Lines for std::sync::Arc<T> {
    fn count(&self) -> usize {
        (**self).count()
    }
    fn line(&self, n: usize) -> String {
        (**self).line(n)
    }
    fn is_continued(&self, n: usize) -> bool {
        (**self).is_continued(n)
    }
    fn number(&self, n: usize) -> usize {
        (**self).number(n)
    }
    fn wait(&self, n: usize, stop: &AtomicBool) {
        (**self).wait(n, stop)
    }
    fn may_have(&self, lines: Range<usize>, needle: &Needle) -> bool {
        (**self).may_have(lines, needle)
    }
}

/// Lines that [`Lines::may_have`] is asked about at once.
const CHUNK: usize = 8192;

/// The number of a line when some of the lines only continue the previous ones.
pub(crate) fn number(continuations: &[usize], n: usize) -> usize {
    n + 1 - continuations.partition_point(|c| *c <= n)
}

/// How a text is looked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// Small and capital letters are different.
    pub case: bool,
    /// Only whole words are found.
    pub words: bool,
    /// The text is a regular expression.
    pub regex: bool,
}

/// A line and a byte in it.
pub type Place = (usize, usize);

/// Text to look for.
#[derive(Clone, Debug)]
pub struct Needle {
    pub text: String,
    pub rules: Rules,
    /// Only what is between these two places counts.
    pub within: Option<(Place, Place)>,
    pattern: regex::Regex,
}

impl Needle {
    /// The case of the letters does not matter.
    pub fn new(text: &str) -> Option<Needle> {
        Needle::with(text, Rules::default())
    }

    /// `None` if there is no text or if it is no regular expression.
    pub fn with(text: &str, rules: Rules) -> Option<Needle> {
        if text.is_empty() {
            return None;
        }
        let build = |pattern: &str| {
            regex::RegexBuilder::new(pattern)
                .case_insensitive(!rules.case)
                .multi_line(true)
                .crlf(true)
                .size_limit(1 << 28)
                .build()
                .ok()
        };
        let source = if rules.regex { text.to_string() } else { regex::escape(text) };
        let mut pattern = build(&source)?;
        if rules.words {
            // Signs at the ends of the text are words of their own.
            let (start, end) = (r"(?:\b{start-half}|\b{end})", r"(?:\b{end-half}|\b{start})");
            pattern = build(&format!("{start}(?:{source}){end}"))?;
        }
        Some(Needle { text: text.to_string(), rules, within: None, pattern })
    }

    pub(crate) fn pattern(&self) -> &regex::Regex {
        &self.pattern
    }

    pub fn is_in(&self, text: &str) -> bool {
        self.pattern.is_match(text)
    }

    /// Whether many lines can be asked at once if the text is in them. Signs
    /// that stand for others are seen only in ready lines, and some expressions
    /// ask for the beginning of everything.
    pub(crate) fn is_plain(&self) -> bool {
        let begins = |s: &str| self.rules.regex && self.text.contains(s);
        !self.text.contains(['·', '\u{fffd}']) && !begins("\\A") && !begins("\\z")
    }

    /// How many bytes a place may take. Letters of the other case may take more
    /// of them, but not more than four.
    pub(crate) fn reach(&self) -> usize {
        if self.rules.regex { MAX_LINE } else { 4 * self.text.chars().count() }
    }

    /// All the places in a text that begin at a byte of it or after it.
    pub fn all_from<'a>(&'a self, text: &'a str, from: usize) -> impl Iterator<Item = Range<usize>> + 'a {
        let mut at = Some(from);
        std::iter::from_fn(move || {
            loop {
                let found = self.pattern.find_at(text, at?)?.range();
                // An expression may also match nothing at all.
                let step = || text[found.end..].chars().next().map(|c| found.end + c.len_utf8());
                at = if found.is_empty() { step() } else { Some(found.end) };
                if !found.is_empty() {
                    return Some(found);
                }
            }
        })
    }

    /// All the places in a line one after another.
    pub fn all<'a>(&'a self, line: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.all_from(line, 0)
    }

    /// Whether nothing in these lines counts.
    fn misses(&self, lines: &Range<usize>) -> bool {
        self.within.is_some_and(|(a, b)| lines.end <= a.0 || lines.start > b.0)
    }
}

/// A found place: a line and a byte in it where it begins and where it ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub from: Place,
    pub to: Place,
}

/// The places that begin in a line. If the line had to be broken, they may end
/// in its next part.
pub fn hits(lines: &(impl Lines + ?Sized), n: usize, needle: &Needle) -> Vec<Hit> {
    if needle.misses(&(n..n + 1)) {
        return Vec::new();
    }
    let line = lines.line(n);
    // A word may have begun in the part before.
    let looks_back = (needle.rules.words || needle.rules.regex) && n > 0 && lines.is_continued(n - 1);
    let before = if looks_back { lines.line(n - 1).chars().next_back() } else { None };
    let mut text = before.map(String::from).unwrap_or_default();
    let start = text.len();
    text += &line;
    if lines.is_continued(n) {
        let next = lines.line(n + 1);
        let mut end = next.len().min(needle.reach());
        while !next.is_char_boundary(end) {
            end -= 1;
        }
        text += &next[..end];
    }
    let len = line.len();
    let place = |at: usize| if at <= len { (n, at) } else { (n + 1, at - len) };
    let all = needle.all_from(&text, start).take_while(|r| r.start < start + len);
    let hits = all.map(|r| Hit { from: (n, r.start - start), to: place(r.end - start) });
    hits.filter(|h| needle.within.is_none_or(|(a, b)| h.from >= a && h.to <= b)).collect()
}

/// The parts of a line that belong to found places.
pub fn marks(lines: &(impl Lines + ?Sized), n: usize, needle: &Needle) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if n > 0 && lines.is_continued(n - 1) {
        let before = hits(lines, n - 1, needle);
        out.extend(before.iter().filter(|h| h.to.0 == n).map(|h| 0..h.to.1));
    }
    out.extend(hits(lines, n, needle).iter().map(|h| {
        let end = if h.to.0 == n { h.to.1 } else { lines.line(n).len() };
        h.from.1..end
    }));
    out
}

/// Tells about all the places from the first one to the last, in portions, until
/// it is told to stop.
pub fn places(
    lines: &(impl Lines + ?Sized),
    needle: &Needle,
    stop: &AtomicBool,
    mut tell: impl FnMut(Vec<Hit>) -> bool,
) {
    for chunk in 0.. {
        lines.wait((chunk + 1) * CHUNK, stop);
        let all = chunk * CHUNK..((chunk + 1) * CHUNK).min(lines.count());
        let over = needle.within.is_some_and(|w| all.start > w.1.0);
        if all.is_empty() || over || stop.load(Ordering::Relaxed) {
            return;
        }
        if needle.misses(&all) || !lines.may_have(all.clone(), needle) {
            continue;
        }
        let go = all.take_while(|_| !stop.load(Ordering::Relaxed));
        if !tell(go.flat_map(|n| hits(lines, n, needle)).collect()) {
            return;
        }
    }
}

/// The next place after a position, or the previous one before it. After the
/// last place comes the first one again.
pub fn search(
    lines: &(impl Lines + ?Sized),
    needle: &Needle,
    from: Place,
    back: bool,
    stop: &AtomicBool,
) -> Option<Hit> {
    let stopped = || stop.load(Ordering::Relaxed);
    let in_line = |n: usize| hits(lines, n, needle).into_iter();
    // The lines of a chunk from the place itself on, or all of them.
    let look = |chunk: usize, near: bool| {
        let all = chunk * CHUNK..((chunk + 1) * CHUNK).min(lines.count());
        if all.is_empty() || stopped() || needle.misses(&all) || !lines.may_have(all.clone(), needle) {
            return None;
        }
        let mut go = all.clone().take_while(|_| !stopped());
        match (near, back) {
            (true, false) => (all.start.max(from.0)..all.end)
                .take_while(|_| !stopped())
                .find_map(|n| in_line(n).find(|h| h.from >= from)),
            (true, true) => (all.start..all.end.min(from.0.saturating_add(1)))
                .rev()
                .take_while(|_| !stopped())
                .find_map(|n| in_line(n).rfind(|h| h.to <= from)),
            (false, false) => go.find_map(|n| in_line(n).next()),
            (false, true) => all.rev().take_while(|_| !stopped()).find_map(|n| in_line(n).next_back()),
        }
    };
    let first = from.0 / CHUNK;
    if back {
        let near = (0..=first).rev().find_map(|c| look(c, true));
        return near.or_else(|| {
            lines.wait(usize::MAX, stop);
            (first..lines.count().div_ceil(CHUNK)).rev().find_map(|c| look(c, false))
        });
    }
    // The lines may still be being counted.
    let mut chunk = first;
    loop {
        lines.wait((chunk + 1) * CHUNK, stop);
        if stopped() || chunk * CHUNK >= lines.count() {
            break;
        }
        if let Some(hit) = look(chunk, true) {
            return Some(hit);
        }
        chunk += 1;
    }
    (0..=first).find_map(|c| look(c, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines that end with `\` go on in the next one.
    struct Text(Vec<&'static str>);

    impl Lines for Text {
        fn count(&self) -> usize {
            self.0.len()
        }

        fn line(&self, n: usize) -> String {
            self.0[n].trim_end_matches('\\').to_string()
        }

        fn is_continued(&self, n: usize) -> bool {
            self.0[n].ends_with('\\')
        }
    }

    fn hit(from: (usize, usize), to: (usize, usize)) -> Option<Hit> {
        Some(Hit { from, to })
    }

    #[test]
    fn there_and_back_around_the_text() {
        let t = Text(vec!["Лис и ЛИСА", "nothing", "лис"]);
        let never = AtomicBool::new(false);
        let n = Needle::new("лис").unwrap();
        let next = |from| search(&t, &n, from, false, &never);
        let previous = |from| search(&t, &n, from, true, &never);
        assert_eq!(next((0, 0)), hit((0, 0), (0, 6)));
        assert_eq!(next((0, 6)), hit((0, 10), (0, 16)));
        assert_eq!(next((0, 16)), hit((2, 0), (2, 6)));
        assert_eq!(next((2, 6)), hit((0, 0), (0, 6)));
        assert_eq!(previous((2, 0)), hit((0, 10), (0, 16)));
        assert_eq!(previous((0, 10)), hit((0, 0), (0, 6)));
        assert_eq!(previous((0, 0)), hit((2, 0), (2, 6)));
        // The only place is found again from itself.
        let n = Needle::new("NOTHING").unwrap();
        assert_eq!(search(&t, &n, (1, 7), false, &never), hit((1, 0), (1, 7)));
        assert_eq!(search(&t, &n, (1, 0), true, &never), hit((1, 0), (1, 7)));
        assert_eq!(search(&t, &Needle::new("cat").unwrap(), (1, 0), true, &never), None);
        assert_eq!(search(&t, &n, (0, 0), false, &AtomicBool::new(true)), None);
        assert_eq!(search(&Text(vec![]), &n, (0, 0), false, &never), None);
        assert!(Needle::new("").is_none());
    }

    #[test]
    fn signs_have_no_special_meaning() {
        let n = Needle::new("a.b(").unwrap();
        assert_eq!(n.all("axb( A.B( a.b(").collect::<Vec<_>>(), [5..9, 10..14]);
    }

    #[test]
    fn case_words_and_expressions() {
        let found = |text: &str, case, words, regex, line: &str| {
            let n = Needle::with(text, Rules { case, words, regex }).unwrap();
            n.all(line).map(|r| line[r].to_string()).collect::<Vec<_>>()
        };
        assert_eq!(found("Лис", true, false, false, "лис Лис ЛИСА"), ["Лис"]);
        assert_eq!(found("Лис", false, true, false, "лис Лиса, (ЛИС)"), ["лис", "ЛИС"]);
        // The ends of the text need not be letters.
        assert_eq!(found("-a", false, true, false, "x-a -ab -a"), ["-a", "-a"]);
        assert_eq!(found(r"\d+", true, false, true, "a1 22, x333"), ["1", "22", "333"]);
        assert_eq!(found(r"\d+", true, true, true, "a1 22, x333"), ["22"]);
        assert_eq!(found("^a|b$", true, false, true, "a ab b"), ["a", "b"]);
        assert_eq!(found("a|b", true, true, true, "a ab b"), ["a", "b"]);
        assert_eq!(found("x*", true, false, true, "xx жx"), ["xx", "x"]);
        for wrong in ["(", "a)(b", "["] {
            for words in [false, true] {
                assert!(Needle::with(wrong, Rules { words, regex: true, ..Rules::default() }).is_none());
            }
        }
    }

    #[test]
    fn only_a_part_of_the_text() {
        let t = Text(vec!["one one", "one", "one one one", "one"]);
        let never = AtomicBool::new(false);
        let mut n = Needle::new("one").unwrap();
        let all = |n: &Needle| {
            let mut all = Vec::new();
            places(&t, n, &never, |p| { all.extend(p.iter().map(|h| h.from)); true });
            all
        };
        assert_eq!(all(&n), [(0, 0), (0, 4), (1, 0), (2, 0), (2, 4), (2, 8), (3, 0)]);
        n.within = Some(((0, 2), (2, 8)));
        assert_eq!(all(&n), [(0, 4), (1, 0), (2, 0), (2, 4)]);
        assert_eq!(search(&t, &n, (2, 5), false, &never), hit((0, 4), (0, 7)));
        assert_eq!(search(&t, &n, (0, 4), true, &never), hit((2, 4), (2, 7)));
        assert!(marks(&t, 3, &n).is_empty());
    }

    #[test]
    fn words_in_broken_lines() {
        let t = Text(vec!["a cat\\", "cat\\", " cat"]);
        let n = Needle::with("cat", Rules { words: true, ..Rules::default() }).unwrap();
        assert_eq!([0, 1, 2].map(|i| marks(&t, i, &n)), [vec![], vec![], vec![1..4]]);
        let n = Needle::with("^c", Rules { regex: true, ..Rules::default() }).unwrap();
        assert!(marks(&t, 1, &n).is_empty());
    }

    #[test]
    fn places_in_broken_lines() {
        let t = Text(vec!["one tw\\", "o two t\\", "wo"]);
        let never = AtomicBool::new(false);
        let n = Needle::new("two").unwrap();
        assert_eq!(search(&t, &n, (0, 0), false, &never), hit((0, 4), (1, 1)));
        assert_eq!(search(&t, &n, (1, 1), false, &never), hit((1, 2), (1, 5)));
        assert_eq!(search(&t, &n, (1, 5), false, &never), hit((1, 6), (2, 2)));
        assert_eq!(marks(&t, 0, &n), [4..6]);
        assert_eq!(marks(&t, 1, &n), [0..1, 2..5, 6..7]);
        assert_eq!(marks(&t, 2, &n), [0..2]);
        // The lines 1 and 2 continue the line 0.
        assert_eq!([0, 1, 2, 3].map(|i| number(&[1, 2], i)), [1, 1, 1, 2]);
    }
}
