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

/// Lines that [`Lines::may_have`] is asked about at once.
const CHUNK: usize = 8192;

/// The number of a line when some of the lines only continue the previous ones.
pub(crate) fn number(continuations: &[usize], n: usize) -> usize {
    n + 1 - continuations.partition_point(|c| *c <= n)
}

/// Text to look for. The case of the letters does not matter.
#[derive(Clone, Debug)]
pub struct Needle {
    pub text: String,
    pattern: regex::Regex,
}

impl Needle {
    pub fn new(text: &str) -> Option<Needle> {
        if text.is_empty() {
            return None;
        }
        let pattern = regex::RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .size_limit(1 << 28)
            .build()
            .ok()?;
        Some(Needle { text: text.to_string(), pattern })
    }

    pub fn is_in(&self, text: &str) -> bool {
        self.pattern.is_match(text)
    }

    /// All the places in a line one after another.
    pub fn all<'a>(&'a self, line: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.pattern.find_iter(line).map(|m| m.range())
    }
}

/// A found place: a line and a byte in it where it begins and where it ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub from: (usize, usize),
    pub to: (usize, usize),
}

/// The places that begin in a line. If the line had to be broken, they may end
/// in its next part.
pub fn hits(lines: &(impl Lines + ?Sized), n: usize, needle: &Needle) -> Vec<Hit> {
    let mut text = lines.line(n);
    let len = text.len();
    if lines.is_continued(n) {
        let next = lines.line(n + 1);
        // Letters of the other case may take more bytes, but not more than four.
        let mut end = next.len().min(4 * needle.text.chars().count());
        while !next.is_char_boundary(end) {
            end -= 1;
        }
        text += &next[..end];
    }
    let place = |at: usize| if at <= len { (n, at) } else { (n + 1, at - len) };
    let all = needle.all(&text).filter(|r| r.start < len);
    all.map(|r| Hit { from: (n, r.start), to: place(r.end) }).collect()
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

/// The next place after a position, or the previous one before it. After the
/// last place comes the first one again.
pub fn search(
    lines: &(impl Lines + ?Sized),
    needle: &Needle,
    from: (usize, usize),
    back: bool,
    stop: &AtomicBool,
) -> Option<Hit> {
    let stopped = || stop.load(Ordering::Relaxed);
    let in_line = |n: usize| hits(lines, n, needle).into_iter();
    // The lines of a chunk from the place itself on, or all of them.
    let look = |chunk: usize, near: bool| {
        let all = chunk * CHUNK..((chunk + 1) * CHUNK).min(lines.count());
        if all.is_empty() || stopped() || !lines.may_have(all.clone(), needle) {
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
