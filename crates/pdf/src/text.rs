//! The text of a document: lines of letters that know their places on the page.

use commander_core::lines::Lines;
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::{BfString, WritingMode};
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Device, DrawMode, DrawProps, Image, ImageDrawProps, SoftMask,
};
use hayro::kurbo::{BezPath, Point, Vec2};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How far letters reach above and below the line they stand on.
const ABOVE: f32 = 0.82;
const BELOW: f32 = 0.24;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Letters that stand one after another. All the numbers are points, counted
/// from the upper left corner of the page.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub text: String,
    /// Where the first letter stands.
    start: (f32, f32),
    /// The direction of the text.
    along: (f32, f32),
    size: f32,
    /// Where every character begins, and in the end where the last one ends.
    edges: Vec<f32>,
}

impl Line {
    fn edge(&self, at: usize) -> f32 {
        let n = self.text.get(..at).map_or(usize::MAX, |t| t.chars().count());
        self.edges[n.min(self.edges.len() - 1)]
    }

    /// The place next to a point: a byte of the text.
    pub fn at(&self, x: f32, y: f32) -> usize {
        let (to, _) = self.beside(x, y);
        let middle = |i: usize| (self.edges[i] + self.edges[i + 1]) / 2.0;
        let mut chars = self.text.char_indices().enumerate();
        chars.find(|(i, _)| to < middle(*i)).map_or(self.text.len(), |(_, (at, _))| at)
    }

    /// Where a point is, seen from the beginning of the line: along the line
    /// and down from it.
    fn beside(&self, x: f32, y: f32) -> (f32, f32) {
        let (dx, dy) = (x - self.start.0, y - self.start.1);
        let (ax, ay) = self.along;
        (dx * ax + dy * ay, dy * ax - dx * ay)
    }

    /// How far a point is from the letters: before or after them, above or below.
    fn distance(&self, x: f32, y: f32) -> (f32, f32) {
        let (to, down) = self.beside(x, y);
        let outside = |v: f32, a: f32, b: f32| (a - v).max(v - b).max(0.0);
        (outside(to, 0.0, self.length()), outside(down, -self.size * ABOVE, self.size * BELOW))
    }

    fn length(&self) -> f32 {
        *self.edges.last().unwrap_or(&0.0)
    }

    /// Whether the lines have the same direction and stand one above another.
    fn is_in_column(&self, other: &Line) -> bool {
        let (from, _) = self.beside(other.start.0, other.start.1);
        let turn = self.along.0 * other.along.0 + self.along.1 * other.along.1;
        turn > 0.99 && from < self.length() && from + other.length() > 0.0
    }

    /// The place that a part of the text takes up; slanted text needs several.
    pub fn boxes(&self, part: Range<usize>) -> Vec<Rect> {
        let (from, to) = (self.edge(part.start), self.edge(part.end));
        let (ax, ay) = self.along;
        if ax.abs() > 0.999 || ay.abs() > 0.999 {
            return vec![self.around(from, to)];
        }
        let inside = |w: &&[f32]| w[0] >= from && w[1] <= to && w[0] < w[1];
        self.edges.windows(2).filter(inside).map(|w| self.around(w[0], w[1])).collect()
    }

    fn around(&self, from: f32, to: f32) -> Rect {
        let (ax, ay) = self.along;
        let corner = |along: f32, down: f32| {
            (self.start.0 + along * ax - down * ay, self.start.1 + along * ay + down * ax)
        };
        let (up, low) = (-self.size * ABOVE, self.size * BELOW);
        let all = [corner(from, up), corner(to, up), corner(from, low), corner(to, low)];
        let (mut a, mut b) = (all[0], all[0]);
        for (x, y) in all {
            a = (a.0.min(x), a.1.min(y));
            b = (b.0.max(x), b.1.max(y));
        }
        Rect { x: a.0, y: a.1, width: b.0 - a.0, height: b.1 - a.1 }
    }
}

/// The line that is meant by a point. Next to the end of a short line it is this
/// line, even if a longer one above or below is closer.
pub fn nearest(lines: &[Arc<Line>], x: f32, y: f32) -> Option<usize> {
    let far = |l: &Line| {
        let (beside, over) = l.distance(x, y);
        beside.hypot(over)
    };
    let closest = |a: &(usize, &Arc<Line>), b: &(usize, &Arc<Line>)| far(a.1).total_cmp(&far(b.1));
    let (first, best) = lines.iter().enumerate().min_by(closest)?;
    let level = |l: &Arc<Line>| l.distance(x, y).1 == 0.0 && best.is_in_column(l);
    let same = lines.iter().enumerate().filter(|(_, l)| level(l)).min_by(closest);
    Some(same.map_or(first, |(i, _)| i))
}

#[derive(Default)]
struct Read {
    lines: Vec<Arc<Line>>,
    /// The number of the first line of every page that has been read, and in the
    /// end the number of all lines.
    starts: Vec<usize>,
    complete: bool,
}

/// The text of all pages. It grows until the whole document has been read.
#[derive(Default)]
pub struct Text {
    read: Mutex<Read>,
    more: Condvar,
}

impl Text {
    pub(crate) fn push(&self, lines: Vec<Line>) {
        let mut read = self.read.lock().unwrap();
        if read.starts.is_empty() {
            read.starts.push(0);
        }
        read.lines.extend(lines.into_iter().map(Arc::new));
        let count = read.lines.len();
        read.starts.push(count);
        self.more.notify_all();
    }

    pub(crate) fn finish(&self) {
        self.read.lock().unwrap().complete = true;
        self.more.notify_all();
    }

    pub fn is_complete(&self) -> bool {
        self.read.lock().unwrap().complete
    }

    /// How many pages have been read.
    pub fn pages(&self) -> usize {
        self.read.lock().unwrap().starts.len().saturating_sub(1)
    }

    /// The lines of a page, if it has been read.
    pub fn page(&self, page: usize) -> Option<(usize, Vec<Arc<Line>>)> {
        let read = self.read.lock().unwrap();
        let (from, to) = (*read.starts.get(page)?, *read.starts.get(page + 1)?);
        Some((from, read.lines[from..to].to_vec()))
    }

    pub fn page_of(&self, line: usize) -> usize {
        let read = self.read.lock().unwrap();
        read.starts.partition_point(|s| *s <= line).saturating_sub(1)
    }

    pub fn get(&self, line: usize) -> Option<Arc<Line>> {
        self.read.lock().unwrap().lines.get(line).cloned()
    }
}

impl Lines for Text {
    fn count(&self) -> usize {
        self.read.lock().unwrap().lines.len()
    }

    fn line(&self, n: usize) -> String {
        self.get(n).map(|l| l.text.clone()).unwrap_or_default()
    }

    /// People know the pages, not the lines.
    fn number(&self, n: usize) -> usize {
        self.page_of(n) + 1
    }

    fn wait(&self, n: usize, stop: &AtomicBool) {
        let mut read = self.read.lock().unwrap();
        while !read.complete && read.lines.len() <= n && !stop.load(Ordering::Relaxed) {
            read = self.more.wait_timeout(read, Duration::from_millis(50)).unwrap().0;
        }
    }
}

/// Listens to a page being drawn and writes down the letters.
pub(crate) struct Reader {
    width: f64,
    height: f64,
    lines: Vec<Line>,
    /// The letters that have been met and their places: bold and outlined text
    /// may be drawn several times.
    met: HashSet<(char, i64, i64)>,
}

impl Reader {
    pub fn new(width: f32, height: f32) -> Reader {
        Reader { width: width as f64, height: height as f64, lines: Vec::new(), met: HashSet::new() }
    }

    pub fn finish(mut self) -> Vec<Line> {
        for line in &mut self.lines {
            let kept = line.text.trim_end().len();
            line.text.truncate(kept);
            line.edges.truncate(line.text.chars().count() + 1);
        }
        self.lines.retain(|l| !l.text.is_empty());
        self.lines
    }

    /// Whether the same letter stands in the same place already.
    fn is_double(&mut self, c: char, at: Point, size: f64) -> bool {
        let step = size * 0.06;
        let (x, y) = ((at.x / step).round() as i64, (at.y / step).round() as i64);
        let near = |d: i64| (x + d % 3 - 1, y + d / 3 - 1);
        let double = (0..9).map(near).any(|(x, y)| self.met.contains(&(c, x, y)));
        self.met.insert((c, x, y));
        double
    }

    fn letter(&mut self, text: &str, from: Point, to: Vec2, size: f64) {
        let known = from.is_finite() && to.is_finite() && (0.01..1e5).contains(&size);
        let seen = from.x > -size && from.x < self.width + size;
        let seen = seen && from.y > -size && from.y < self.height + size;
        let Some(first) = text.chars().next().filter(|_| known && seen) else { return };
        let length = to.hypot();
        let blank = text.trim().is_empty();
        if !blank && self.is_double(first, from, size) {
            return;
        }
        let along = if length > 1e-6 { to / length } else { Vec2::new(1.0, 0.0) };
        // The place of the letter, seen from the line that is being written.
        let next = self.lines.last().and_then(|line| {
            let (ax, ay) = (line.along.0 as f64, line.along.1 as f64);
            let (dx, dy) = (from.x - line.start.0 as f64, from.y - line.start.1 as f64);
            let (to, down) = (dx * ax + dy * ay, dy * ax - dx * ay);
            let gap = to - *line.edges.last()? as f64;
            let big = size.max(line.size as f64);
            // Raised and lowered letters belong to the line, too.
            let goes_on = length < 1e-6 || along.x * ax + along.y * ay > 0.99;
            let near = down.abs() < 0.5 * big && gap > -0.6 * big && gap < 4.0 * big;
            (goes_on && near).then_some((to, gap))
        });
        let Some((at, gap)) = next else {
            if !blank {
                self.lines.push(Line {
                    text: String::new(),
                    start: (from.x as f32, from.y as f32),
                    along: (along.x as f32, along.y as f32),
                    size: size as f32,
                    edges: vec![0.0],
                });
                self.add(text, 0.0, length);
            }
            return;
        };
        let line = self.lines.last_mut().expect("the line was found");
        line.size = line.size.max(size as f32);
        let spaced = line.text.ends_with(' ');
        if gap > 0.17 * size && !blank && !spaced {
            line.text.push(' ');
            line.edges.push(at as f32);
        } else if let Some(edge) = line.edges.last_mut() {
            // The letters touch each other, so there are no holes between them.
            *edge = at as f32;
        }
        if !blank {
            self.add(text, at, length);
        } else if !spaced {
            self.add(" ", at, length);
        }
    }

    /// Writes the letters of a sign (there are several in a ligature).
    fn add(&mut self, text: &str, at: f64, length: f64) {
        let line = self.lines.last_mut().expect("there is a line");
        let count = text.chars().count() as f64;
        for (i, c) in text.chars().enumerate() {
            line.text.push(c);
            line.edges.push((at + length * (i + 1) as f64 / count) as f32);
        }
    }
}

/// The usual letters instead of ligatures and special spaces, so that the text
/// is found when somebody looks for it.
fn plain(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\u{fb00}' => out += "ff",
            '\u{fb01}' => out += "fi",
            '\u{fb02}' => out += "fl",
            '\u{fb03}' => out += "ffi",
            '\u{fb04}' => out += "ffl",
            '\u{fb05}' | '\u{fb06}' => out += "st",
            '\u{ad}' => out.push('-'),
            c if c.is_whitespace() => out.push(' '),
            // Signs that nobody sees or knows.
            '\u{200b}'..='\u{200f}' | '\u{feff}' | '\u{fffd}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

impl<'a> Device<'a> for Reader {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for glyph in run.glyphs() {
            let text = match glyph.as_unicode() {
                Some(BfString::Char(c)) => plain(c.encode_utf8(&mut [0; 4])),
                Some(BfString::String(s)) => plain(&s),
                None => continue,
            };
            let width = match &**glyph {
                Glyph::Outline(g) => g.advance_width(),
                Glyph::Type3(g) => g.advance_width(),
            };
            // A thousand units are the size of the letters.
            let t = props.transform * glyph.transform();
            let from = t * Point::ORIGIN;
            let size = (t * Point::new(0.0, 1000.0) - from).hypot();
            let to = match run.writing_mode() {
                WritingMode::Horizontal => Point::new(width.unwrap_or(500.0) as f64, 0.0),
                WritingMode::Vertical => Point::new(0.0, -1000.0),
            };
            self.letter(&text, from, t * to - from, size);
        }
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters 5 points wide and 10 high, one after another.
    fn write(r: &mut Reader, text: &str, x: f64, y: f64) {
        for (i, c) in text.chars().enumerate() {
            r.letter(c.encode_utf8(&mut [0; 4]), Point::new(x + 5.0 * i as f64, y), Vec2::new(5.0, 0.0), 10.0);
        }
    }

    fn texts(r: Reader) -> Vec<String> {
        r.finish().into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn letters_make_lines() {
        let mut r = Reader::new(300.0, 300.0);
        write(&mut r, "one ", 10.0, 20.0);
        // A gap is a space, but there is one already.
        write(&mut r, "two", 33.0, 20.0);
        write(&mut r, "three", 51.0, 20.0);
        // A raised number, then the next line, then a column far away.
        r.letter("2", Point::new(76.0, 16.0), Vec2::new(3.0, 0.0), 6.0);
        write(&mut r, "next  line ", 10.0, 32.0);
        write(&mut r, "far", 200.0, 32.0);
        // Out of the page.
        write(&mut r, "lost", 10.0, 900.0);
        assert_eq!(texts(r), ["one two three2", "next line", "far"]);
    }

    #[test]
    fn doubled_letters_are_read_once() {
        let mut r = Reader::new(300.0, 300.0);
        write(&mut r, "ball", 10.0, 20.0);
        write(&mut r, "ball", 10.3, 20.0);
        assert_eq!(texts(r), ["ball"]);
    }

    #[test]
    fn places_in_a_line() {
        let mut r = Reader::new(300.0, 300.0);
        write(&mut r, "да no", 10.0, 20.0);
        let lines = r.finish();
        let line = &lines[0];
        assert_eq!(line.at(0.0, 20.0), 0);
        assert_eq!(line.at(16.0, 20.0), 2);
        assert_eq!(line.at(18.0, 20.0), 4);
        assert_eq!(line.at(99.0, 20.0), 7);
        let part = line.boxes(2..5)[0];
        assert_eq!((part.x, part.width), (15.0, 10.0));
        assert!(part.y < 12.0 && part.y + part.height > 22.0);
        assert_eq!(line.distance(20.0, 18.0), (0.0, 0.0));
        assert_eq!(line.distance(45.0, 18.0), (10.0, 0.0));
        // From below upwards.
        let mut r = Reader::new(300.0, 300.0);
        for (i, c) in ["u", "p"].iter().enumerate() {
            r.letter(c, Point::new(50.0, 100.0 - 5.0 * i as f64), Vec2::new(0.0, -5.0), 10.0);
        }
        let lines = r.finish();
        assert_eq!(lines[0].text, "up");
        let b = lines[0].boxes(1..2)[0];
        assert!((b.y - 90.0).abs() < 0.01 && (b.height - 5.0).abs() < 0.01, "{b:?}");
        assert!(b.x < 50.0 && b.x + b.width > 50.0);
        assert_eq!(lines[0].at(48.0, 94.0), 1);
    }

    #[test]
    fn the_line_that_is_meant() {
        let mut r = Reader::new(400.0, 300.0);
        write(&mut r, "short", 10.0, 20.0);
        write(&mut r, "a much longer line", 10.0, 32.0);
        write(&mut r, "second column", 200.0, 20.0);
        write(&mut r, "after a gap", 200.0, 60.0);
        let lines: Vec<_> = r.finish().into_iter().map(Arc::new).collect();
        assert_eq!(nearest(&lines, 80.0, 18.0), Some(0));
        assert_eq!(nearest(&lines, 80.0, 30.0), Some(1));
        assert_eq!(nearest(&lines, 190.0, 18.0), Some(2));
        // There is only a line of the other column at this height.
        assert_eq!(nearest(&lines, 220.0, 31.0), Some(2));
        assert_eq!(nearest(&lines, 5.0, 250.0), Some(1));
        assert_eq!(nearest(&[], 5.0, 5.0), None);
    }

    #[test]
    fn signs_become_letters() {
        assert_eq!(plain("\u{fb01}n\u{a0}\u{200b}\u{0}x"), "fin x");
    }

    #[test]
    fn pages_and_their_lines() {
        let text = Text::default();
        let line = |t: &str| Line { text: t.into(), edges: vec![0.0; t.len() + 1], ..Default::default() };
        text.push(vec![line("a"), line("b")]);
        text.push(vec![]);
        text.push(vec![line("c")]);
        assert_eq!((text.count(), text.pages()), (3, 3));
        assert_eq!([0, 1, 2].map(|n| text.number(n)), [1, 1, 3]);
        assert_eq!(text.page(0).unwrap().1.len(), 2);
        assert_eq!(text.page(1).unwrap().0, 2);
        assert!(text.page(3).is_none());
        text.wait(10, &AtomicBool::new(true));
        text.finish();
        text.wait(10, &AtomicBool::new(false));
    }
}
