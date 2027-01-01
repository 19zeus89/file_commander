//! Breaks paragraphs into lines, for text documents and for slides.

use crate::draw::{Color, Op, Run, BLACK};
use crate::fonts::{Face, Fonts, Letter};
use std::rc::Rc;
use unicode_bidi::{BidiInfo, Level};

/// How letters look.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub font: Rc<str>,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub caps: bool,
    pub small_caps: bool,
    pub color: Color,
    /// The colour behind the letters.
    pub shade: Option<Color>,
    /// Above the line (1) or below it (-1).
    pub script: i8,
    /// How far the letters stand above their usual place.
    pub raise: f32,
    /// Added after every letter.
    pub spread: f32,
    /// Pairs as "AV" stand nearer to each other in letters of this size and
    /// larger ones; not at all if it is 0.
    pub kern: f32,
    /// Where the shadow of the letters is and its colour.
    pub shadow: Option<(f32, f32, Color)>,
    /// What is different for Arabic, Hebrew and the like.
    pub other: Other,
    /// Odd if the letters are written from right to left.
    pub level: u8,
}

/// Documents have fonts and sizes of their own for letters that are written
/// from right to left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Other {
    pub font: Option<Rc<str>>,
    pub size: Option<f32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    /// The direction that a document gives to a part of its text.
    pub backwards: Option<bool>,
}

impl Look {
    pub fn other(&self) -> Look {
        let o = &self.other;
        Look {
            font: o.font.clone().unwrap_or(self.font.clone()),
            size: o.size.unwrap_or(self.size),
            bold: o.bold.unwrap_or(self.bold),
            italic: o.italic.unwrap_or(self.italic),
            ..self.clone()
        }
    }
}

impl Default for Look {
    fn default() -> Look {
        Look {
            font: "Times New Roman".into(),
            size: 10.0,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            caps: false,
            small_caps: false,
            color: BLACK,
            shade: None,
            script: 0,
            raise: 0.0,
            spread: 0.0,
            kern: 0.0,
            shadow: None,
            other: Other::default(),
            level: 0,
        }
    }
}

/// Something that stands in the text as a letter does.
pub struct Object {
    pub width: f32,
    /// Above the line the text stands on.
    pub height: f32,
    /// Below this line.
    pub depth: f32,
    pub ops: Rc<[Op]>,
}

#[derive(Clone)]
pub enum Piece {
    Text(Rc<str>, Rc<Look>),
    Tab(Rc<Look>),
    /// The next line, column or page begins.
    Break(End, Rc<Look>),
    Object(Rc<Object>),
    /// Tells on which line something is, without being seen.
    Mark(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    /// There was no more space.
    Full,
    Line,
    Column,
    Page,
    Paragraph,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
    /// Also the last line.
    Distribute,
    /// Only for tabs: the point of a number stands at the stop.
    Point,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spacing {
    Times(f32),
    Exact(f32),
    AtLeast(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    pub at: f32,
    pub align: Align,
    pub leader: Option<char>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub align: Align,
    pub left: f32,
    pub right: f32,
    /// The beginning of the first line, counted from `left`.
    pub first: f32,
    pub spacing: Spacing,
    pub tabs: Vec<Stop>,
    /// The distance between the tab stops that are not in the list.
    pub every: f32,
    /// The heights of lines are counted as on slides.
    pub slide: bool,
    /// Spaces may become narrower in lines that fill the whole width.
    pub tight: bool,
    /// The text begins at the right; left and right change their places.
    pub backwards: bool,
}

impl Default for Rule {
    fn default() -> Rule {
        Rule {
            align: Align::Left,
            left: 0.0,
            right: 0.0,
            first: 0.0,
            spacing: Spacing::Times(1.0),
            tabs: Vec::new(),
            every: 36.0,
            slide: false,
            tight: false,
            backwards: false,
        }
    }
}

#[derive(Clone)]
enum Kind {
    Word,
    Space,
    Tab,
    Break(End),
    Object(Rc<Object>),
    Mark(usize),
}

/// The smallest part that is not divided, unless a line is too narrow.
struct Atom {
    kind: Kind,
    face: Rc<Face>,
    look: Rc<Look>,
    size: f32,
    raise: f32,
    letters: Vec<Letter>,
    width: f32,
    /// A line may end after it.
    end: bool,
}

/// A paragraph with the widths of its words.
pub struct Shaped {
    atoms: Vec<Atom>,
    /// Atoms at the beginning that belong to the number or the sign of a list,
    /// and how it is aligned.
    label: (usize, Align),
    rule: Rule,
    /// Its height is that of an empty line.
    last: Atom,
    /// Something is written from right to left.
    mixed: bool,
}

/// Where a line begins: the atom and the letter in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct At(usize, usize);

pub struct Line {
    /// From the upper left corner of the line.
    pub ops: Vec<Op>,
    pub height: f32,
    /// What the last line of a text on a slide does not take at its bottom.
    pub spare: f32,
    pub end: End,
    pub next: At,
    pub marks: Vec<usize>,
}

/// Letters between which a line may end without a space.
fn is_ideograph(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff60}' | '\u{20000}'..='\u{3ffff}')
}

/// A line must not begin with these.
fn clings(c: char) -> bool {
    matches!(c, '、' | '。' | '，' | '．' | '」' | '』' | '）' | '】' | '》' | '！' | '？' | '：' | '；' | 'ー' | '々')
}

fn roman_sizes(look: &Look) -> (f32, f32) {
    match look.script {
        1.. => (look.size * 0.65, look.raise + look.size * 0.35),
        0 => (look.size, look.raise),
        _ => (look.size * 0.65, look.raise - look.size * 0.14),
    }
}

/// Divides a text into words, spaces and the like.
fn words(text: &str) -> Vec<(&str, bool, bool)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut letters = text.char_indices().peekable();
    while let Some((i, c)) = letters.next() {
        let after = i + c.len_utf8();
        let next = letters.peek().map(|n| n.1);
        let space = |c: char| c == ' ' || c == '\u{3000}' || ('\u{2000}'..='\u{200a}').contains(&c) && c != '\u{2007}';
        let own = space(c);
        let done = match next {
            None => true,
            Some(n) if space(n) != own => true,
            Some(_) if own => false,
            Some(n) if clings(n) => false,
            Some(n) if is_ideograph(c) || is_ideograph(n) => true,
            Some(n) => matches!(c, '-' | '–' | '—' | '\u{200b}' | '/' | '\\') && n.is_alphabetic() || c == '\u{ad}',
        };
        if done {
            // What follows in the next piece may belong to the same word.
            let end = own || next.is_some_and(|n| !space(n)) || matches!(c, '-' | '–' | '—') || is_ideograph(c);
            out.push((&text[start..after], own, end));
            start = after;
        }
    }
    out
}

impl Atom {
    fn new(fonts: &Fonts, kind: Kind, look: &Rc<Look>) -> Option<Atom> {
        let (size, raise) = roman_sizes(look);
        let face = fonts.face(&look.font, look.bold, look.italic)?;
        let end = !matches!(kind, Kind::Word | Kind::Mark(_));
        Some(Atom { kind, face, look: look.clone(), size, raise, letters: Vec::new(), width: 0.0, end })
    }

    fn letter(&self, l: &Letter) -> f32 {
        l.width * self.size + self.look.spread
    }

    fn above(&self) -> f32 {
        match &self.kind {
            Kind::Object(o) => o.height,
            Kind::Mark(_) => 0.0,
            _ => self.face.ascent * self.size + self.raise.max(0.0),
        }
    }

    fn below(&self) -> f32 {
        match &self.kind {
            Kind::Object(o) => o.depth,
            Kind::Mark(_) => 0.0,
            _ => (self.face.height - self.face.ascent) * self.size - self.raise.min(0.0),
        }
    }
}

/// Writes letters that are not capital ones as smaller capitals.
fn small_caps(text: &str, look: &Rc<Look>) -> Vec<(String, Rc<Look>)> {
    let small = Rc::new(Look { size: look.size * 0.8, small_caps: false, ..(**look).clone() });
    let mut out: Vec<(String, bool)> = Vec::new();
    for c in text.chars() {
        let is_small = c.is_lowercase();
        match out.last_mut() {
            Some((s, was)) if *was == is_small => s.extend(c.to_uppercase()),
            _ => out.push((c.to_uppercase().collect(), is_small)),
        }
    }
    out.into_iter().map(|(s, is_small)| (s, if is_small { small.clone() } else { look.clone() })).collect()
}

/// Whether letters are written from right to left.
fn is_backwards(c: char) -> bool {
    matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}' | '\u{200f}' | '\u{202b}' | '\u{202e}' | '\u{2067}')
}

/// Whether letters change with their neighbours.
fn is_joined(c: char) -> bool {
    is_backwards(c) || matches!(c, '\u{900}'..='\u{109f}' | '\u{1780}'..='\u{18af}')
}

/// Divides the pieces so that each of them has one direction; nothing if there
/// is only the usual one.
fn directions(pieces: &[Piece], backwards: bool) -> Option<Vec<Piece>> {
    let any = |p: &Piece| matches!(p, Piece::Text(t, l) if t.contains(is_backwards) || l.other.backwards == Some(true));
    if !backwards && !pieces.iter().any(any) {
        return None;
    }
    // Neighbours that are looked at together, and how the direction of a part
    // was given: by itself, by the document, or it has to be found out.
    let given = |p: &Piece| match p {
        Piece::Text(t, l) => match l.other.backwards {
            Some(false) if t.contains(is_backwards) => None,
            given => given,
        },
        _ => None,
    };
    let mut out = Vec::new();
    let mut from = 0;
    while from < pieces.len() {
        let kind = given(&pieces[from]);
        let count = pieces[from..].iter().take_while(|p| given(p) == kind).count();
        let part = &pieces[from..from + count];
        match kind {
            Some(false) => out.extend(part.iter().map(|p| match p {
                Piece::Text(t, l) => Piece::Text(t.clone(), Rc::new(Look { level: 2 * backwards as u8, ..(**l).clone() })),
                other => other.clone(),
            })),
            _ => divide(part, backwards || kind == Some(true), &mut out),
        }
        from += count;
    }
    Some(out)
}

fn divide(pieces: &[Piece], backwards: bool, out: &mut Vec<Piece>) {
    let mut all = String::new();
    for p in pieces {
        match p {
            Piece::Text(t, _) => all += t,
            Piece::Tab(_) => all.push('\t'),
            Piece::Break(..) => all.push('\u{2028}'),
            Piece::Object(_) => all.push('\u{fffc}'),
            Piece::Mark(_) => {}
        }
    }
    let base = if backwards { Level::rtl() } else { Level::ltr() };
    let info = BidiInfo::new(&all, Some(base));
    let level = |at: usize| info.levels.get(at).copied().unwrap_or(base).number();
    let mut place = 0;
    for p in pieces {
        match p {
            Piece::Text(t, look) => {
                let mut from = 0;
                while from < t.len() {
                    let own = level(place + from);
                    let to = (from + 1..t.len()).find(|i| level(place + i) != own).unwrap_or(t.len());
                    let part = &t[from..to];
                    let look = if part.contains(is_backwards) { look.other() } else { (**look).clone() };
                    out.push(Piece::Text(part.into(), Rc::new(Look { level: own, ..look })));
                    from = to;
                }
                place += t.len();
            }
            other => {
                place += match other {
                    Piece::Tab(_) => 1,
                    Piece::Break(..) | Piece::Object(_) => 3,
                    _ => 0,
                };
                out.push(other.clone());
            }
        }
    }
}

fn shape(fonts: &Fonts, pieces: &[Piece], look: &Rc<Look>, out: &mut Vec<Atom>) {
    for piece in pieces {
        match piece {
            Piece::Text(text, look) => {
                let parts = match () {
                    _ if look.caps => vec![(text.to_uppercase(), look.clone())],
                    _ if look.small_caps => small_caps(text, look),
                    _ => vec![(text.to_string(), look.clone())],
                };
                for (text, look) in &parts {
                    for (word, space, end) in words(text) {
                        let Some(first) = Atom::new(fonts, if space { Kind::Space } else { Kind::Word }, look) else {
                            continue;
                        };
                        let faces = if look.level % 2 == 1 || word.contains(is_joined) {
                            fonts.joined(&first.face, word, look.bold, look.italic, look.level % 2 == 1)
                        } else {
                            fonts.letters(&first.face, word, look.bold, look.italic)
                        };
                        let count = faces.len();
                        for (i, (face, letters)) in faces.into_iter().enumerate() {
                            let mut atom = Atom { face, letters, kind: first.kind.clone(), look: look.clone(), ..first };
                            atom.width = atom.letters.iter().map(|l| atom.letter(l)).sum();
                            atom.end = end && i + 1 == count;
                            if look.kern > 0.0 && look.size >= look.kern && look.level % 2 == 0 {
                                kern(out.last_mut(), &mut atom);
                            }
                            out.push(atom);
                        }
                    }
                }
            }
            Piece::Tab(look) => out.extend(Atom::new(fonts, Kind::Tab, look)),
            Piece::Break(end, look) => out.extend(Atom::new(fonts, Kind::Break(*end), look)),
            Piece::Object(o) => {
                // A line may end before it, too.
                if let Some(before) = out.last_mut().filter(|a| matches!(a.kind, Kind::Word)) {
                    before.end = true;
                }
                let atom = Atom::new(fonts, Kind::Object(o.clone()), look);
                out.extend(atom.map(|a| Atom { width: o.width, ..a }));
            }
            Piece::Mark(m) => out.extend(Atom::new(fonts, Kind::Mark(*m), look)),
        }
    }
}

/// Moves the letters of a word nearer to each other, and to the one before it.
fn kern(before: Option<&mut Atom>, atom: &mut Atom) {
    let face = atom.face.clone();
    for i in 1..atom.letters.len() {
        let change = face.kern(atom.letters[i - 1].c, atom.letters[i].c);
        atom.letters[i - 1].width += change;
        atom.width += change * atom.size;
    }
    let before = before.filter(|b| matches!(b.kind, Kind::Word | Kind::Space) && b.face.number == face.number && b.size == atom.size);
    if let Some((b, first)) = before.zip(atom.letters.first()) {
        if let Some(last) = b.letters.last_mut() {
            let change = face.kern(last.c, first.c);
            last.width += change;
            b.width += change * b.size;
        }
    }
}

/// What a line consists of while it is being made.
struct Part {
    atom: usize,
    from: usize,
    to: usize,
    x: f32,
    width: f32,
}

impl Shaped {
    /// The look of the paragraph itself is that of an empty line.
    pub fn new(fonts: &Fonts, pieces: &[Piece], look: &Rc<Look>, rule: Rule, label: Option<(&[Piece], Align)>) -> Option<Shaped> {
        let last = Atom::new(fonts, Kind::Space, look)?;
        let mut atoms = Vec::new();
        let mut count = (0, Align::Left);
        let divided = directions(pieces, rule.backwards);
        let mixed = divided.is_some();
        let pieces = divided.as_deref().unwrap_or(pieces);
        if let Some((pieces, align)) = label {
            let divided = directions(pieces, rule.backwards);
            shape(fonts, divided.as_deref().unwrap_or(pieces), look, &mut atoms);
            atoms.iter_mut().for_each(|a| a.end = false);
            count = (atoms.len(), align);
        }
        shape(fonts, pieces, look, &mut atoms);
        Some(Shaped { atoms, label: count, rule, last, mixed })
    }

    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// Where the first line begins, counted from the left edge. On slides the
    /// sign of a list stands at the left even if the text goes to the right.
    fn first(&self) -> f32 {
        if self.rule.slide && self.label.0 > 0 { self.rule.first.min(0.0) } else { self.rule.first }
    }

    /// The width without any line breaks and the width of the longest word.
    pub fn widths(&self) -> (f32, f32) {
        let (mut line, mut widest, mut word, mut longest) = (self.first(), 0f32, 0f32, 0f32);
        for (i, atom) in self.atoms.iter().enumerate() {
            match &atom.kind {
                Kind::Break(_) => (line, word) = (0.0, 0.0),
                Kind::Tab if self.rule.slide && i < self.label.0 => (line, word) = (line.max(self.rule.first), 0.0),
                Kind::Tab => {
                    line = self.stop(line + self.rule.left, false).at - self.rule.left;
                    word = 0.0;
                }
                _ => {
                    line += atom.width;
                    word = if matches!(atom.kind, Kind::Space) { 0.0 } else { word + atom.width };
                    longest = longest.max(word);
                    if atom.end {
                        word = 0.0;
                    }
                }
            }
            widest = widest.max(line);
        }
        let around = self.rule.left + self.rule.right;
        (widest + around, longest + around)
    }

    /// The next tab stop, counted from the edge of the paragraph.
    fn stop(&self, x: f32, first: bool) -> Stop {
        let rule = &self.rule;
        let own = rule.tabs.iter().filter(|t| t.at > x + 0.05).min_by(|a, b| a.at.total_cmp(&b.at));
        let every = if rule.every > 1.0 { rule.every } else { 36.0 };
        let usual = Stop { at: ((x + 0.05) / every).floor() * every + every, align: Align::Left, leader: None };
        // The left edge of the paragraph is a stop, too, if its first line
        // begins before it.
        let edge = Stop { at: rule.left, align: Align::Left, leader: None };
        let edge = Some(edge).filter(|_| first && rule.first < 0.0 && rule.left > x + 0.05);
        match (own, edge) {
            (Some(t), Some(e)) => if t.at <= e.at { *t } else { e },
            (Some(t), None) => *t,
            (None, Some(e)) => e,
            (None, None) => usual,
        }
    }

    /// How high a line is at least.
    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }

    /// Whether nothing stands from this place on.
    pub fn ends(&self, at: At) -> bool {
        at.0 >= self.atoms.len()
    }

    /// The height of an empty line without the spacing.
    pub fn natural(&self) -> f32 {
        self.last.face.height * self.last.size
    }

    /// Makes a line that begins at `at`. The text may be between `from` and
    /// `to`, but it keeps the distances of its paragraph to 0 and `width`.
    pub fn line(&self, at: At, width: f32, from: f32, to: f32) -> Line {
        let rule = &self.rule;
        let first = at == At::default();
        // Everything is counted from the side where the text begins.
        let (from, to) = match rule.backwards {
            true => (if to < width { width - to } else { 0.0 }, if from > 0.0 { width - from } else { f32::MAX }),
            false => (from, to),
        };
        let start = rule.left + if first { self.first() } else { 0.0 };
        let left = if from > 0.0 { from + start } else { start };
        let right = (width - rule.right).min(to).max(left + 1.0);

        let mut x = left;
        let mut parts: Vec<Part> = Vec::new();
        let mut marks = Vec::new();
        // The last place where the line may end: parts, x and the next atom.
        let mut good: Option<(usize, At)> = None;
        // A tab whose text does not begin at it: its part and its stop.
        let mut open: Option<(usize, Stop)> = None;
        let mut tabbed = 0;
        let mut end = End::Paragraph;
        let (mut n, mut skip) = (at.0, at.1);
        // Moves the text after a tab so that it stands at its stop.
        let settle = |open: &mut Option<(usize, Stop)>, parts: &mut Vec<Part>, x: &mut f32| {
            let Some((tab, stop)) = open.take() else { return };
            let begin = parts[tab].x;
            let after = &parts[tab + 1..];
            let long: f32 = after.iter().map(|p| p.width).sum();
            let before = match stop.align {
                Align::Center => long / 2.0,
                Align::Right => long,
                Align::Point => after.iter().map_while(|p| self.until_point(p)).sum(),
                _ => 0.0,
            };
            let gap = (stop.at + left - start - before - begin).max(0.0);
            parts[tab].width = gap;
            parts[tab + 1..].iter_mut().for_each(|p| p.x += gap);
            *x += gap;
        };
        while n < self.atoms.len() {
            let atom = &self.atoms[n];
            if first && n == self.label.0 && n > 0 {
                self.align_label(&mut parts, &mut x, left);
            }
            match &atom.kind {
                Kind::Mark(m) => {
                    marks.push(*m);
                    n += 1;
                    if let Some(g) = good.as_mut().filter(|g| g.0 == parts.len()) {
                        g.1 = At(n, 0);
                    }
                    continue;
                }
                Kind::Break(e) => {
                    parts.push(Part { atom: n, from: 0, to: 0, x, width: 0.0 });
                    (n, end) = (n + 1, *e);
                    break;
                }
                Kind::Tab if rule.slide && n < self.label.0 => {
                    // The text begins at its place or, if the sign before it is
                    // too wide, right after it.
                    let place = (left - start + rule.left + rule.first.max(0.0)).max(x);
                    parts.push(Part { atom: n, from: 0, to: 0, x, width: place - x });
                    (x, tabbed) = (place, parts.len());
                }
                Kind::Tab => {
                    settle(&mut open, &mut parts, &mut x);
                    let mut stop = self.stop(x - left + start, first);
                    if stop.at + left - start > right && !parts.is_empty() {
                        if x >= right - 1.0 {
                            end = End::Full;
                            break;
                        }
                        stop = Stop { at: right - left + start, ..stop };
                    }
                    parts.push(Part { atom: n, from: 0, to: 0, x, width: 0.0 });
                    tabbed = parts.len();
                    if stop.align == Align::Left {
                        let place = stop.at + left - start;
                        parts[tabbed - 1].width = (place - x).max(0.0);
                        x = place.max(x);
                    } else {
                        open = Some((tabbed - 1, stop));
                    }
                }
                Kind::Space => {
                    // Spaces may stand behind the end of a line.
                    parts.push(Part { atom: n, from: 0, to: atom.letters.len(), x, width: atom.width });
                    x += atom.width;
                }
                Kind::Word | Kind::Object(_) => {
                    let rest: f32 = if skip == 0 { atom.width } else { atom.letters[skip..].iter().map(|l| atom.letter(l)).sum() };
                    let room = right + 0.05 - self.owed(&open, &parts, left - start);
                    if x + rest > room && !self.squeezes(&parts[tabbed..], x + rest - room, room - x) {
                        if let Some((count, next)) = good {
                            parts.truncate(count);
                            (n, skip, end) = (next.0, next.1, End::Full);
                            break;
                        }
                        // One word is longer than the line.
                        if matches!(atom.kind, Kind::Word) {
                            let mut to = skip;
                            let mut long = 0.0;
                            for l in &atom.letters[skip..] {
                                let more = atom.letter(l);
                                if x + long + more > room && (to > skip || !parts.is_empty()) {
                                    break;
                                }
                                long += more;
                                to += 1;
                            }
                            if to > skip {
                                parts.push(Part { atom: n, from: skip, to, x, width: long });
                                x += long;
                            }
                            if to < atom.letters.len() {
                                (skip, end) = (to, End::Full);
                                break;
                            }
                            (n, skip) = (n + 1, 0);
                            continue;
                        } else if !parts.is_empty() {
                            end = End::Full;
                            break;
                        }
                    }
                    parts.push(Part { atom: n, from: skip, to: atom.letters.len(), x, width: rest });
                    x += rest;
                }
            }
            (n, skip) = (n + 1, 0);
            if atom.end {
                good = Some((parts.len(), At(n, 0)));
            }
        }
        if first && n == self.label.0 && n > 0 && n == self.atoms.len() {
            self.align_label(&mut parts, &mut x, left);
        }
        settle(&mut open, &mut parts, &mut x);
        // The next line does not begin with the spaces of this one.
        if end == End::Full && skip == 0 {
            while self.atoms.get(n).is_some_and(|a| matches!(a.kind, Kind::Space)) {
                n += 1;
            }
            if n == self.atoms.len() {
                end = End::Paragraph;
            }
        }
        let next = At(n, skip);
        self.finish(parts, marks, tabbed, end, next, (left, right, width))
    }

    /// Whether one more word is worth it to make the spaces narrower: they lose
    /// a quarter at most and only if they would grow much more without the word.
    /// These are the measures of Word.
    fn squeezes(&self, parts: &[Part], over: f32, free: f32) -> bool {
        if !self.rule.tight || self.rule.align != Align::Justify {
            return false;
        }
        let spaces = || parts.iter().filter(|p| matches!(self.atoms[p.atom].kind, Kind::Space)).map(|p| p.width);
        let (all, last) = (spaces().sum::<f32>(), spaces().next_back().unwrap_or(0.0));
        let grown = (free + last) / (all - last).max(0.01);
        all > 0.0 && over <= all * 0.26 && over / all * 2.0 <= grown
    }

    fn align_label(&self, parts: &mut [Part], x: &mut f32, left: f32) {
        let tail = parts.iter().rposition(|p| matches!(self.atoms[p.atom].kind, Kind::Tab));
        let count = tail.unwrap_or(parts.len());
        let long: f32 = parts[..count].iter().map(|p| p.width).sum();
        let back = match self.label.1 {
            Align::Center => long / 2.0,
            Align::Right => long,
            _ => return,
        };
        parts[..count].iter_mut().for_each(|p| p.x -= back);
        if let Some(tab) = tail {
            // Its end stays where it is, unless the text would begin too late.
            parts[tab].x -= back;
            let stop = self.stop(left + long - back + 0.0, true).at.max(left + long - back);
            let end = stop.min(*x);
            parts[tab].width = end - parts[tab].x;
            *x = end;
        } else {
            *x -= back;
        }
    }

    /// How much of the line is taken by a tab the text of which moves later.
    fn owed(&self, open: &Option<(usize, Stop)>, parts: &[Part], shift: f32) -> f32 {
        let Some((tab, stop)) = open else { return 0.0 };
        let long: f32 = parts[tab + 1..].iter().map(|p| p.width).sum();
        match stop.align {
            Align::Center => (stop.at + shift - parts[*tab].x - long / 2.0).max(0.0),
            _ => 0.0,
        }
    }

    /// The width up to the point of a number, nothing after it was found.
    fn until_point(&self, p: &Part) -> Option<f32> {
        let atom = &self.atoms[p.atom];
        let letters = atom.letters.get(p.from..p.to)?;
        let point = letters.iter().position(|l| matches!(l.c, '.' | ','));
        match point {
            Some(0) => None,
            Some(i) => Some(letters[..i].iter().map(|l| atom.letter(l)).sum()),
            None => Some(p.width),
        }
    }

    fn finish(&self, mut parts: Vec<Part>, marks: Vec<usize>, tabbed: usize, end: End, next: At, (left, right, whole): (f32, f32, f32)) -> Line {
        let rule = &self.rule;
        let kind = |p: &Part| &self.atoms[p.atom].kind;
        // Spaces at the end are not seen.
        let seen = parts.iter().rposition(|p| !matches!(kind(p), Kind::Space | Kind::Break(_))).map_or(0, |i| i + 1);
        let width = parts[..seen].last().map_or(left, |p| p.x + p.width);
        let free = right - width;
        let mut stretch = 0.0;
        let full = matches!(end, End::Full | End::Line);
        match rule.align {
            Align::Center => parts.iter_mut().for_each(|p| p.x += free / 2.0),
            Align::Right => parts.iter_mut().for_each(|p| p.x += free),
            Align::Justify | Align::Distribute if free > 0.0 && (full || rule.align == Align::Distribute) || rule.tight && free < -0.06 => {
                let from = tabbed.max(if parts.first().is_some_and(|p| p.atom < self.label.0) { self.label.0 } else { 0 });
                let count: usize = parts[from.min(seen)..seen]
                    .iter()
                    .filter(|p| matches!(kind(p), Kind::Space))
                    .map(|p| p.to - p.from)
                    .sum();
                if count > 0 {
                    stretch = free / count as f32;
                    let mut more = 0.0;
                    for p in &mut parts[from.min(seen)..seen] {
                        p.x += more;
                        if matches!(self.atoms[p.atom].kind, Kind::Space) {
                            let own = stretch * (p.to - p.from) as f32;
                            p.width += own;
                            more += own;
                        }
                    }
                }
            }
            _ => {}
        }

        // The height is that of the largest letters.
        let empty = [Part { atom: usize::MAX, from: 0, to: 0, x: 0.0, width: 0.0 }];
        let mut ascent = 0f32;
        let mut descent = 0f32;
        for p in if parts.is_empty() { &empty[..] } else { &parts[..] } {
            let atom = self.atoms.get(p.atom).unwrap_or(&self.last);
            ascent = ascent.max(atom.above());
            descent = descent.max(atom.below());
        }
        // A picture stands on the line, but the end of the paragraph has a height, too.
        if descent == 0.0 && end == End::Paragraph {
            descent = self.last.below().max(0.0);
        }
        let natural = ascent + descent;
        let mut spare = 0.0;
        let objects = parts.iter().any(|p| matches!(kind(p), Kind::Object(_)));
        let (height, base) = match rule.spacing {
            _ if rule.slide => {
                let (height, base, left) = self.slide_line(&parts);
                spare = left;
                (height, base)
            }
            // Pictures do not become larger with the spacing.
            Spacing::Times(t) if objects => {
                let text = self.last.face.height * self.last.size;
                (natural + text * (t - 1.0).max(0.0), ascent)
            }
            Spacing::Times(t) if t < 1.0 => (natural * t, ascent - natural * (1.0 - t)),
            Spacing::Times(t) => (natural * t, ascent),
            Spacing::Exact(h) => (h, h - (h * 0.2).max(0.0)),
            Spacing::AtLeast(h) => (natural.max(h), ascent + (h - natural).max(0.0)),
        };
        let seen = seen.min(parts.len());
        if self.mixed {
            self.turn(&mut parts[..seen], whole);
        }
        let ops = self.ops(&parts, &parts[..seen], stretch, base, height);
        Line { ops, height, spare, end, next, marks }
    }

    /// The height of a line on a slide, the place the letters stand at and what
    /// is free below them. All fonts are treated alike there: a line takes 1.2 of
    /// the size of its letters, and the font only tells how this is divided.
    /// Signs of lists and the ends of lines do not matter. These are the measures
    /// of PowerPoint.
    fn slide_line(&self, parts: &[Part]) -> (f32, f32, f32) {
        let atoms = || parts.iter().filter(|p| p.atom >= self.label.0).filter_map(|p| self.atoms.get(p.atom));
        let letters = |a: &&Atom| matches!(a.kind, Kind::Word | Kind::Space | Kind::Tab);
        let ends = |a: &&Atom| matches!(a.kind, Kind::Break(_));
        let mut above = 0f32;
        let mut below = 0f32;
        for atom in atoms() {
            if let Kind::Object(o) = &atom.kind {
                (above, below) = (above.max(o.height), below.max(o.depth));
            }
        }
        let empty = above == 0.0 && !atoms().any(|a| letters(&a));
        let size = match atoms().find(ends) {
            Some(end) if empty => end.look.size,
            _ if empty => self.last.look.size,
            _ => atoms().filter(letters).map(|a| a.look.size).fold(0.0, f32::max),
        };
        let share = |a: &Atom| a.face.ascent / (a.face.ascent + a.face.descent).max(0.01);
        let share = atoms().filter(|a| letters(a) || ends(a)).map(share).fold(1.0, f32::min);
        let share = if share < 1.0 { share } else { share.min(self.last.face.ascent / (self.last.face.ascent + self.last.face.descent).max(0.01)) };
        let text = size * 1.2;
        let base = above.max(text * share);
        let under = below.max(text * (1.0 - share));
        let natural = base + under;
        let height = match self.rule.spacing {
            Spacing::Times(t) => natural + text * (t - 1.0),
            Spacing::Exact(h) => h,
            Spacing::AtLeast(h) => natural.max(h),
        };
        let base = (base - (natural - height).max(0.0)).max(height * 0.75);
        (height, base, (height - base - under).max(0.0))
    }

    /// Moves the parts of a line to the places where they are seen.
    fn turn(&self, parts: &mut [Part], whole: f32) {
        let base = self.rule.backwards as u8;
        let level = |p: &Part| match &self.atoms[p.atom].kind {
            Kind::Word | Kind::Space => self.atoms[p.atom].look.level.max(base),
            _ => base,
        };
        let most = parts.iter().map(level).max().unwrap_or(base);
        for limit in (base + 1..=most).rev() {
            let mut from = 0;
            while from < parts.len() {
                let count = parts[from..].iter().take_while(|p| level(p) >= limit).count();
                let run = &mut parts[from..from + count];
                if let (Some(first), Some(last)) = (run.iter().map(|p| p.x).reduce(f32::min), run.iter().map(|p| p.x + p.width).reduce(f32::max)) {
                    run.iter_mut().for_each(|p| p.x = first + last - p.x - p.width);
                }
                from += count.max(1);
            }
        }
        if base == 1 {
            parts.iter_mut().for_each(|p| p.x = whole - p.x - p.width);
        }
        parts.sort_by(|a, b| a.x.total_cmp(&b.x));
    }

    fn ops(&self, parts: &[Part], seen: &[Part], stretch: f32, base: f32, height: f32) -> Vec<Op> {
        let mut behind = Vec::new();
        let mut shadows = Vec::new();
        let mut ops: Vec<Op> = Vec::new();
        // Parts with the same looks are drawn together.
        let mut from = 0;
        while from < seen.len() {
            let atom = &self.atoms[seen[from].atom];
            let same = |p: &Part| {
                let a = &self.atoms[p.atom];
                matches!((&a.kind, &atom.kind), (Kind::Word | Kind::Space, Kind::Word | Kind::Space))
                    && a.face.number == atom.face.number
                    && a.look == atom.look
                    && (p.atom < self.label.0) == (seen[from].atom < self.label.0)
            };
            let count = seen[from..].iter().take_while(|p| same(p)).count().max(1);
            let group = &seen[from..from + count];
            let (x, last) = (group[0].x, &group[count - 1]);
            // A space at the end of the line is underlined with nothing.
            let long = last.x + last.width - x;
            let at = base - atom.raise;
            if let Some(shade) = atom.look.shade {
                behind.push(Op::rect(x, 0.0, long, height, shade));
            }
            match &atom.kind {
                Kind::Word | Kind::Space => {
                    let mut letters = Vec::new();
                    for p in group {
                        letters.extend_from_slice(&self.atoms[p.atom].letters[p.from..p.to]);
                    }
                    // Spaces before a tab are not stretched.
                    let own = if group.iter().any(|p| matches!(self.atoms[p.atom].kind, Kind::Space) && (p.width - self.atoms[p.atom].width).abs() > 0.001) { stretch } else { 0.0 };
                    let run = Run { face: atom.face.clone(), size: atom.size, color: atom.look.color, letters, spread: atom.look.spread, stretch: own };
                    if let Some((right, down, color)) = atom.look.shadow {
                        shadows.push(Op::Shadow(x + right, at + down, Rc::new(Run { color, ..run.clone() })));
                    }
                    ops.push(Op::Text(x, at, Rc::new(run)));
                }
                Kind::Object(o) => ops.push(Op::moved(x, base - o.height, o.ops.clone())),
                Kind::Tab => ops.extend(self.leader(&seen[from], at)),
                _ => {}
            }
            let thick = (atom.look.size / 18.0).max(0.4);
            if atom.look.underline && !matches!(atom.kind, Kind::Object(_)) {
                ops.push(Op::rect(x, at + atom.size * 0.09, long, thick, atom.look.color));
            }
            if atom.look.strike && !matches!(atom.kind, Kind::Object(_)) {
                ops.push(Op::rect(x, at - atom.size * 0.28, long, thick, atom.look.color));
            }
            from += count;
        }
        // Underlined spaces and tabs at the end of a line are used as places to
        // write on.
        for p in &parts[seen.len()..] {
            let atom = &self.atoms[p.atom];
            if atom.look.underline && matches!(atom.kind, Kind::Space) && parts.iter().all(|p| matches!(self.atoms[p.atom].kind, Kind::Space)) {
                ops.push(Op::rect(p.x, base + atom.size * 0.09, p.width, (atom.look.size / 18.0).max(0.4), atom.look.color));
            }
        }
        behind.append(&mut shadows);
        behind.append(&mut ops);
        behind
    }

    /// The dots that fill the space of a tab.
    fn leader(&self, p: &Part, y: f32) -> Option<Op> {
        let rule = &self.rule;
        if rule.backwards {
            return self.dots(p, rule.tabs.iter().find_map(|t| t.leader)?, y);
        }
        let stop = rule.tabs.iter().filter(|t| t.at > p.x).min_by(|a, b| a.at.total_cmp(&b.at))?;
        self.dots(p, stop.leader?, y)
    }

    fn dots(&self, p: &Part, c: char, y: f32) -> Option<Op> {
        let atom = &self.atoms[p.atom];
        let to = p.x + p.width;
        let (glyph, width) = atom.face.glyph(c)?;
        let step = width * atom.size;
        let count = ((p.width - step) / step).floor();
        if step <= 0.0 || !(1.0..5000.0).contains(&count) {
            return None;
        }
        // Dots of different lines stand under each other.
        let x = (to / step).floor() * step - count * step;
        let letters = vec![Letter { c, glyph, moved: (0, 0), width }; count as usize];
        let run = Run { face: atom.face.clone(), size: atom.size, color: atom.look.color, letters, spread: 0.0, stretch: 0.0 };
        Some(Op::Text(x.max(p.x), y, Rc::new(run)))
    }

    /// All lines one under another in a space of this width, with their places.
    pub fn lines(&self, width: f32) -> Vec<Line> {
        let mut out = Vec::new();
        let mut at = At::default();
        loop {
            let line = self.line(at, width, 0.0, f32::MAX);
            let stuck = line.next == at;
            at = line.next;
            let done = line.end == End::Paragraph || stuck;
            out.push(line);
            if done {
                return out;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Vec<Piece> {
        let look = Rc::new(Look { font: "Arial".into(), size: 10.0, ..Default::default() });
        let mut out = Vec::new();
        for (i, part) in s.split('\t').enumerate() {
            if i > 0 {
                out.push(Piece::Tab(look.clone()));
            }
            for (i, line) in part.split('\n').enumerate() {
                if i > 0 {
                    out.push(Piece::Break(End::Line, look.clone()));
                }
                out.push(Piece::Text(line.into(), look.clone()));
            }
        }
        out
    }

    /// The runs of a line: their beginnings, ends and letters.
    fn runs(line: &Line) -> Vec<(f32, f32, String)> {
        let mut out = Vec::new();
        for op in &line.ops {
            if let Op::Text(x, _, run) = op {
                let spaces = run.letters.iter().filter(|l| l.c == ' ').count() as f32 * run.stretch;
                let long: f32 = run.letters.iter().map(|l| l.width * run.size + run.spread).sum();
                out.push((*x, x + long + spaces, run.letters.iter().map(|l| l.c).collect()));
            }
        }
        out
    }

    fn lay(s: &str, rule: Rule, width: f32) -> Vec<Vec<(f32, f32, String)>> {
        let fonts = Fonts::default();
        let look = Rc::new(Look::default());
        let shaped = Shaped::new(&fonts, &text(s), &look, rule, None).unwrap();
        shaped.lines(width).iter().map(runs).collect()
    }

    fn joined(lines: &[Vec<(f32, f32, String)>]) -> Vec<String> {
        lines.iter().map(|l| l.iter().map(|r| r.2.as_str()).collect()).collect()
    }

    #[test]
    fn lines_break_at_spaces() {
        let lines = lay("one two three four five six seven eight nine ten", Rule::default(), 80.0);
        assert!(lines.len() > 2);
        assert_eq!(joined(&lines).join(" "), "one two three four five six seven eight nine ten");
        assert!(lines.iter().all(|l| l.last().unwrap().1 <= 80.05));
        // A long word is divided, and nothing gets lost.
        let long = "x".repeat(100);
        let lines = lay(&format!("a {long} b"), Rule::default(), 80.0);
        assert_eq!(joined(&lines).concat().replace(' ', ""), format!("a{long}b"));
        // There is an end even if nothing fits.
        assert!(lay("abc def", Rule::default(), 0.0).len() <= 6);
        assert_eq!(lay("", Rule::default(), 80.0).len(), 1);
        assert_eq!(joined(&lay("a\nb\n", Rule::default(), 80.0)), ["a", "b", ""]);
    }

    #[test]
    fn alignment() {
        let rule = |align| Rule { align, left: 10.0, right: 10.0, ..Default::default() };
        let s = "one two three four five six seven eight";
        let near = |a: f32, b: f32| (a - b).abs() < 0.1;
        for line in lay(s, rule(Align::Right), 120.0) {
            assert!(near(line.last().unwrap().1, 110.0));
        }
        for line in lay(s, rule(Align::Center), 120.0) {
            assert!(near(line[0].0 + line.last().unwrap().1, 120.0));
        }
        let lines = lay(s, rule(Align::Justify), 120.0);
        for (i, line) in lines.iter().enumerate() {
            assert!(near(line[0].0, 10.0));
            assert_eq!(near(line.last().unwrap().1, 110.0), i + 1 < lines.len());
        }
    }

    #[test]
    fn tabs() {
        let stop = |at, align| Stop { at, align, leader: None };
        let tabs = vec![stop(50.0, Align::Left), stop(150.0, Align::Center), stop(200.0, Align::Right), stop(250.0, Align::Point)];
        let line = &lay("a\tb\tcenter\tright\t12.50\tz", Rule { tabs, ..Default::default() }, 400.0)[0];
        assert_eq!(line[1].0, 50.0);
        assert!((line[2].0 + line[2].1 - 300.0).abs() < 0.1);
        assert!((line[3].1 - 200.0).abs() < 0.1);
        assert!(line[4].0 < 250.0 && line[4].1 > 250.0);
        // After the last stop the usual ones follow.
        assert_eq!(line[5].0, 288.0);
        let dots = Rule { tabs: vec![Stop { at: 100.0, align: Align::Right, leader: Some('.') }], ..Default::default() };
        let line = &lay("a\t7", dots, 400.0)[0];
        assert!(line[1].2.starts_with("....") && line[1].0 >= line[0].1 && line[1].1 <= line[2].0 + 0.1);
    }

    #[test]
    fn numbers_of_lists() {
        let fonts = Fonts::default();
        let look = Rc::new(Look::default());
        let rule = Rule { left: 36.0, first: -18.0, ..Default::default() };
        let mut label = text("1.");
        label.push(Piece::Tab(look.clone()));
        for (align, start) in [(Align::Left, 18.0), (Align::Right, 9.66)] {
            let s = text("some words that need more than one line");
            let shaped = Shaped::new(&fonts, &s, &look, rule.clone(), Some((&label, align))).unwrap();
            let lines: Vec<_> = shaped.lines(120.0).iter().map(runs).collect();
            assert!((lines[0][0].0 - start).abs() < 1.0, "{:?}", lines[0]);
            assert_eq!((lines[0][1].0, lines[1][0].0), (36.0, 36.0));
        }
    }

    /// The numbers were measured in PowerPoint.
    #[test]
    fn signs_of_lists_on_slides() {
        let fonts = Fonts::default();
        let look = Rc::new(Look { font: "Arial".into(), size: 20.0, ..Default::default() });
        let start = |left, first, sign: &str| {
            let label = [Piece::Text(sign.into(), look.clone()), Piece::Tab(look.clone())];
            let rule = Rule { slide: true, left, first, ..Default::default() };
            let text = [Piece::Text("HHH".into(), look.clone())];
            let all = runs(&Shaped::new(&fonts, &text, &look, rule, Some((&label, Align::Left))).unwrap().lines(300.0)[0]);
            (all[0].0.round(), all[1].0.round())
        };
        assert_eq!(start(18.0, -18.0, "1."), (0.0, 18.0));
        assert_eq!(start(18.0, -18.0, "1000."), (0.0, 50.0));
        assert_eq!(start(30.0, 0.0, "5."), (30.0, 47.0));
        assert_eq!(start(30.0, 20.0, "5."), (30.0, 50.0));
    }

    /// These were measured, too.
    #[test]
    fn heights_on_slides() {
        let fonts = Fonts::default();
        let look = |size| Rc::new(Look { font: "Arial".into(), size, ..Default::default() });
        let lines = |pieces: &[Piece], spacing| {
            let rule = Rule { slide: true, spacing, left: 20.0, first: -20.0, ..Default::default() };
            // A large sign of a list does not make the line higher.
            let label = [Piece::Text("•".into(), look(40.0)), Piece::Tab(look(40.0))];
            Shaped::new(&fonts, pieces, &look(44.0), rule, Some((&label, Align::Left))).unwrap().lines(300.0)
        };
        let near = |a: f32, b: f32| (a - b).abs() < 0.3;
        let text = [Piece::Text("Hx".into(), look(20.0)), Piece::Break(End::Line, look(44.0)), Piece::Break(End::Line, look(30.0))];
        // The end of a line counts only if there is nothing else in it, and after
        // the last one there is a line as high as the end of the paragraph.
        let all = lines(&text, Spacing::Times(1.0));
        assert_eq!(all.iter().map(|l| l.height.round()).collect::<Vec<_>>(), [24.0, 36.0, 53.0]);
        let base = |l: &Line| l.ops.iter().rev().find_map(|op| match op { Op::Text(_, y, _) => Some(*y), _ => None }).unwrap();
        assert!(near(base(&all[0]), 19.4));
        for (spacing, height, base_at, last) in [
            (Spacing::Times(0.9), 21.6, 17.05, 21.6),
            (Spacing::Times(0.7), 16.8, 12.6, 16.8),
            (Spacing::Times(1.15), 27.6, 20.7, 25.26),
            (Spacing::Times(2.0), 48.0, 36.0, 40.55),
            (Spacing::Exact(30.0), 30.0, 22.5, 27.06),
            (Spacing::Exact(15.0), 15.0, 11.25, 15.0),
        ] {
            let line = &lines(&text[..1], spacing)[0];
            assert!(near(line.height, height) && near(base(line), base_at) && near(line.height - line.spare, last), "{spacing:?}");
        }
    }

    #[test]
    fn heights() {
        let fonts = Fonts::default();
        let look = Rc::new(Look { font: "Arial".into(), size: 10.0, ..Default::default() });
        let line = |spacing| {
            let rule = Rule { spacing, ..Default::default() };
            Shaped::new(&fonts, &text("a"), &look, rule, None).unwrap().lines(100.0).remove(0)
        };
        let one = line(Spacing::Times(1.0));
        assert!(one.height > 10.0 && one.height < 13.0);
        let two = line(Spacing::Times(2.0));
        assert_eq!(two.height, one.height * 2.0);
        assert_eq!(line(Spacing::Exact(7.0)).height, 7.0);
        assert_eq!(line(Spacing::AtLeast(7.0)).height, one.height);
        assert_eq!(line(Spacing::AtLeast(30.0)).height, 30.0);
    }
}
