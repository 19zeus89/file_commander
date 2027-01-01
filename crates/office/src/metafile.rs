//! Pictures of Windows that are lists of drawing commands: WMF and EMF. Old
//! formulas, diagrams and clip art are kept in this way.

use crate::draw::{Color, Matrix, Op, Paint, Path, Run, Shown, Step, BLACK, WHITE};
use crate::fonts::Fonts;
use encoding_rs::Encoding;
use std::rc::Rc;

/// More than this is not drawn, so that a page stays usable.
const MOST: usize = 200_000;
/// The largest number of objects, saved states and the like.
const MOST_KEPT: usize = 4096;

/// What a metafile is drawn with.
pub struct Tools<'a> {
    pub fonts: &'a Fonts,
    /// Keeps a picture that is a part of the file.
    pub keep: &'a dyn Fn(Vec<u8>) -> Option<usize>,
}

pub fn is_metafile(data: &[u8]) -> bool {
    is_emf(data) || is_wmf(data)
}

fn is_emf(data: &[u8]) -> bool {
    data.starts_with(&[1, 0, 0, 0]) && data.get(40..44) == Some(b" EMF")
}

fn is_wmf(data: &[u8]) -> bool {
    data.starts_with(&[0xd7, 0xcd, 0xc6, 0x9a]) || matches!(data, [1 | 2, 0, 9, 0, 0, 1 | 3, ..])
}

#[derive(Clone)]
struct Pen {
    color: Color,
    /// In units of the drawing; 0 is the thinnest line.
    width: f32,
    style: u32,
}

#[derive(Clone)]
struct Font {
    name: Rc<str>,
    /// Below zero without the space above the letters.
    height: f32,
    angle: f32,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    charset: u8,
}

#[derive(Clone)]
enum Object {
    Pen(Option<Pen>),
    Brush(Option<Color>),
    Font(Font),
    Other,
}

#[derive(Clone)]
struct State {
    world: Matrix,
    mode: u32,
    window: [f32; 4],
    viewport: [f32; 4],
    pen: Option<Pen>,
    brush: Option<Color>,
    font: Font,
    text: Color,
    behind: Color,
    opaque: bool,
    align: u32,
    odd: bool,
    clockwise: bool,
    at: (f32, f32),
    clip: Vec<Rc<Path>>,
}

struct Player<'a> {
    tools: &'a Tools<'a>,
    /// From the pixels of the device to the place on the page.
    device: Matrix,
    state: State,
    saved: Vec<State>,
    objects: Vec<Option<Object>>,
    /// What is drawn inside of the same borders.
    out: Vec<(Vec<Rc<Path>>, Vec<Op>)>,
    count: usize,
    /// A path that is being put together or is ready, in places on the page.
    path: Option<Path>,
    building: bool,
}

/// Numbers at a place; what is not there is 0.
struct Data<'a>(&'a [u8]);

impl Data<'_> {
    fn u16(&self, at: usize) -> u16 {
        self.0.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16(&self, at: usize) -> f32 {
        self.u16(at) as i16 as f32
    }

    fn u32(&self, at: usize) -> u32 {
        self.0.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&self, at: usize) -> f32 {
        self.u32(at) as i32 as f32
    }

    fn f32(&self, at: usize) -> f32 {
        let v = f32::from_bits(self.u32(at));
        if v.is_finite() { v } else { 0.0 }
    }

    fn color(&self, at: usize) -> Color {
        let v = self.u32(at).to_le_bytes();
        // Some colours are numbers of a palette that nobody has.
        if v[3] == 1 { BLACK } else { [v[0], v[1], v[2], 255] }
    }

    fn matrix(&self, at: usize) -> Matrix {
        Matrix(std::array::from_fn(|i| self.f32(at + 4 * i)))
    }

    fn part(&self, at: u32, size: u32) -> Option<&[u8]> {
        self.0.get(at as usize..(at as usize).checked_add(size as usize)?)
    }

    fn points(&self, at: usize, count: usize, small: bool) -> Vec<(f32, f32)> {
        let size = if small { 4 } else { 8 };
        let count = count.min(self.0.len().saturating_sub(at) / size);
        let point = |i: usize| match small {
            true => (self.i16(at + i * 4), self.i16(at + i * 4 + 2)),
            false => (self.i32(at + i * 8), self.i32(at + i * 8 + 4)),
        };
        (0..count).map(point).collect()
    }
}

/// How letters of one byte have to be read.
fn encoding(charset: u8) -> &'static Encoding {
    use encoding_rs as e;
    match charset {
        // The usual one of the system: that of the language is the best guess.
        1 => match crate::format::code().as_str() {
            "ru" | "uk" | "bg" => e::WINDOWS_1251,
            "pl" | "ro" => e::WINDOWS_1250,
            "vi" => e::WINDOWS_1258,
            "zh" => e::GBK,
            "ja" => e::SHIFT_JIS,
            _ => e::WINDOWS_1252,
        },
        77 => e::MACINTOSH,
        128 => e::SHIFT_JIS,
        129 | 130 => e::EUC_KR,
        134 => e::GBK,
        136 => e::BIG5,
        161 => e::WINDOWS_1253,
        162 => e::WINDOWS_1254,
        163 => e::WINDOWS_1258,
        177 => e::WINDOWS_1255,
        178 => e::WINDOWS_1256,
        186 => e::WINDOWS_1257,
        204 => e::WINDOWS_1251,
        222 => e::WINDOWS_874,
        238 => e::WINDOWS_1250,
        _ => e::WINDOWS_1252,
    }
}

/// The text of a font and its distances, one for every letter.
fn decode(bytes: &[u8], charset: u8, dx: &[f32]) -> (String, Vec<f32>) {
    if charset == 2 {
        let sign = |b: &u8| char::from_u32(if *b < 0x20 { 0x20 } else { *b as u32 }).unwrap_or(' ');
        return (bytes.iter().map(sign).collect(), dx.to_vec());
    }
    let encoding = encoding(charset);
    if encoding.is_single_byte() || dx.is_empty() {
        return (encoding.decode_without_bom_handling(bytes).0.into_owned(), dx.to_vec());
    }
    // Distances are told for bytes, but a letter may have two of them.
    let (mut text, mut widths, mut at) = (String::new(), Vec::new(), 0);
    while at < bytes.len() {
        let size = if bytes[at] >= 0x81 && at + 1 < bytes.len() { 2 } else { 1 };
        let letter = encoding.decode_without_bom_handling(&bytes[at..at + size]).0;
        text += &letter;
        let own = dx.iter().skip(at).take(size).sum::<f32>();
        widths.extend(letter.chars().enumerate().map(|(i, _)| if i == 0 { own } else { 0.0 }));
        at += size;
    }
    (text, widths)
}

/// A file of its own from the head and the pixels of a picture.
fn bitmap(head: &[u8], bits: &[u8]) -> Option<Vec<u8>> {
    let d = Data(head);
    let size = d.u32(0);
    if size >= 40 && matches!(d.u32(16), 4 | 5) {
        return Some(bits.to_vec());
    }
    let mut out = b"BM".to_vec();
    out.extend((14 + head.len() as u32 + bits.len() as u32).to_le_bytes());
    out.extend([0; 4]);
    out.extend((14 + head.len() as u32).to_le_bytes());
    out.extend_from_slice(head);
    out.extend_from_slice(bits);
    Some(out)
}

/// How long the head of a picture is, with its colours.
fn head_size(d: &Data) -> usize {
    let size = d.u32(0) as usize;
    if size < 40 {
        let colors = match d.u16(10) {
            bits @ 1..=8 => 1usize << bits,
            _ => 0,
        };
        return size + colors * 3;
    }
    let colors = match (d.u32(32) as usize, d.u16(14)) {
        (0, bits @ 1..=8) => 1usize << bits,
        (n, _) => n.min(256),
    };
    size + colors * 4 + if size == 40 && d.u32(16) == 3 { 12 } else { 0 }
}

/// How the pixels are put onto what is there.
#[derive(Clone, Copy, PartialEq)]
enum Mix {
    Copy,
    /// White changes nothing.
    And,
    /// Black changes nothing.
    Or,
}

/// Pictures with places that are not seen.
fn cut_out(file: Vec<u8>, mix: Mix) -> Option<Vec<u8>> {
    let clear = match mix {
        Mix::Copy => return Some(file),
        Mix::And => [255; 3],
        Mix::Or => [0; 3],
    };
    let mut picture = image::load_from_memory(&file).ok()?.into_rgba8();
    picture.pixels_mut().filter(|p| p.0[..3] == clear).for_each(|p| p.0[3] = 0);
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

impl Player<'_> {
    fn matrix(&self) -> Matrix {
        let s = &self.state;
        let ([wx, wy, ww, wh], [vx, vy, vw, vh]) = (s.window, s.viewport);
        let part = |v: f32, w: f32| if w == 0.0 { 1.0 } else { v / w };
        let (mut sx, mut sy) = match s.mode {
            7 | 8 => (part(vw, ww), part(vh, wh)),
            // Units of real length, upwards; a pixel is 1/96 of an inch.
            2 => (96.0 / 254.0, -96.0 / 254.0),
            3 => (96.0 / 2540.0, -96.0 / 2540.0),
            4 => (0.96, -0.96),
            5 => (0.096, -0.096),
            6 => (96.0 / 1440.0, -96.0 / 1440.0),
            _ => (1.0, 1.0),
        };
        if s.mode == 7 {
            let same = sx.abs().min(sy.abs());
            (sx, sy) = (same.copysign(sx), same.copysign(sy));
        }
        let window = Matrix([sx, 0.0, 0.0, sy, vx - wx * sx, vy - wy * sy]);
        s.world.then(window).then(self.device)
    }

    fn emit(&mut self, op: Op) {
        if self.count >= MOST {
            return;
        }
        self.count += 1;
        let clip = &self.state.clip;
        let same = |c: &[Rc<Path>]| c.len() == clip.len() && c.iter().zip(clip).all(|(a, b)| Rc::ptr_eq(a, b));
        match self.out.last_mut() {
            Some((c, ops)) if same(c) => ops.push(op),
            _ => self.out.push((clip.clone(), vec![op])),
        }
    }

    fn moved(&self, path: &Path) -> Path {
        let m = self.matrix();
        let step = |s: &Step| match s {
            Step::Move(x, y) => {
                let p = m.apply(*x, *y);
                Step::Move(p.0, p.1)
            }
            Step::Line(x, y) => {
                let p = m.apply(*x, *y);
                Step::Line(p.0, p.1)
            }
            Step::Curve(c) => {
                let (a, b, e) = (m.apply(c[0], c[1]), m.apply(c[2], c[3]), m.apply(c[4], c[5]));
                Step::Curve([a.0, a.1, b.0, b.1, e.0, e.1])
            }
            Step::Close => Step::Close,
        };
        Path(path.0.iter().map(step).collect())
    }

    /// Draws a path or adds it to the one that is put together.
    fn draw(&mut self, path: &Path, filled: bool) {
        let path = self.moved(path);
        if self.building {
            if let Some(own) = self.path.as_mut().filter(|p| p.0.len() < MOST) {
                own.0.extend(path.0);
            }
            return;
        }
        self.ink(path, filled, true);
    }

    fn ink(&mut self, path: Path, filled: bool, line: bool) {
        let path = Rc::new(path);
        if let Some(c) = self.state.brush.filter(|_| filled) {
            let paint = if self.state.odd { Paint::Odd(c) } else { Paint::Color(c) };
            self.emit(Op::Fill(path.clone(), paint));
        }
        if let Some(pen) = self.state.pen.clone().filter(|_| line) {
            let m = self.matrix().0;
            let scale = (m[0] * m[3] - m[1] * m[2]).abs().sqrt();
            let width = (pen.width * scale).max(0.35);
            let unit = width.max(0.75);
            let dashes: &[f32] = match pen.style & 15 {
                1 => &[3.0, 1.0],
                2 => &[1.0, 1.0],
                3 => &[3.0, 1.0, 1.0, 1.0],
                4 => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
                _ => &[],
            };
            let dashes: Vec<f32> = dashes.iter().map(|d| d * unit).collect();
            self.emit(Op::Stroke(path, pen.color, width, dashes.into()));
        }
    }

    fn polygons(&mut self, parts: &[Vec<(f32, f32)>], closed: bool) {
        let mut path = Path::default();
        for p in parts.iter().filter(|p| p.len() > 1) {
            path.0.extend(if closed { Path::polygon(p) } else { Path::lines(p) }.0);
        }
        if !path.0.is_empty() {
            self.draw(&path, closed);
        }
    }

    fn curves(&mut self, points: &[(f32, f32)], from_here: bool) {
        let mut path = Path::default();
        let first = if from_here { Some(self.state.at) } else { points.first().copied() };
        let Some(first) = first else { return };
        let rest = &points[if from_here { 0 } else { 1 }..];
        if !(from_here && self.building) {
            path.0.push(Step::Move(first.0, first.1));
        }
        for c in rest.as_chunks::<3>().0 {
            path.0.push(Step::Curve([c[0].0, c[0].1, c[1].0, c[1].1, c[2].0, c[2].1]));
        }
        if let Some(last) = points.last().filter(|_| from_here) {
            self.state.at = *last;
        }
        self.draw(&path, false);
    }

    fn lines_to(&mut self, points: &[(f32, f32)]) {
        let mut path = Path::default();
        let begun = self.building && self.path.as_ref().is_some_and(|p| !p.0.is_empty());
        if !begun {
            path.0.push(Step::Move(self.state.at.0, self.state.at.1));
        }
        path.0.extend(points.iter().map(|p| Step::Line(p.0, p.1)));
        if let Some(last) = points.last() {
            self.state.at = *last;
            self.draw(&path, false);
        }
    }

    fn move_to(&mut self, x: f32, y: f32) {
        self.state.at = (x, y);
        if self.building {
            self.draw(&Path(vec![Step::Move(x, y)]), false);
        }
    }

    /// A part of an ellipse between two directions: 0 is only the line, 1 with
    /// a straight line between the ends, 2 with the center.
    fn arc(&mut self, b: [f32; 4], from: (f32, f32), to: (f32, f32), kind: u8) {
        let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
        let (rx, ry) = ((b[2] - b[0]).abs() / 2.0, (b[3] - b[1]).abs() / 2.0);
        if rx == 0.0 || ry == 0.0 {
            return;
        }
        let angle = |p: (f32, f32)| ((p.1 - cy) / ry).atan2((p.0 - cx) / rx).to_degrees();
        let (start, end) = (angle(from), angle(to));
        let sweep = if self.state.clockwise { (end - start).rem_euclid(360.0) } else { -(start - end).rem_euclid(360.0) };
        let mut path = Path::default();
        path.arc(cx, cy, rx, ry, start, if sweep == 0.0 { 360.0 } else { sweep }, false);
        if kind == 2 {
            path.0.push(Step::Line(cx, cy));
        }
        if kind > 0 {
            path.0.push(Step::Close);
        }
        self.draw(&path, kind > 0);
    }

    fn rounded(&mut self, b: [f32; 4], w: f32, h: f32) {
        let (x, y) = (b[0].min(b[2]), b[1].min(b[3]));
        let (wide, high) = ((b[2] - b[0]).abs(), (b[3] - b[1]).abs());
        let r = (w.abs().min(wide) + h.abs().min(high)) / 4.0;
        self.draw(&Path::rounded(x, y, wide, high, [r; 4]), true);
    }

    fn ellipse(&mut self, b: [f32; 4]) {
        self.draw(&Path::ellipse(b[0], b[1], b[2] - b[0], b[3] - b[1]), true);
    }

    fn rectangle(&mut self, b: [f32; 4]) {
        self.draw(&Path::rect(b[0], b[1], b[2] - b[0], b[3] - b[1]), true);
    }

    fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        let path = self.moved(&Path::rect(x, y, w, h));
        self.emit(Op::Fill(Rc::new(path), Paint::Color(color)));
    }

    /// What the operations of pictures without a picture do.
    fn block(&mut self, [x, y, w, h]: [f32; 4], operation: u32) {
        let color = match operation {
            0x42 => Some(BLACK),
            0xff_0062 => Some(WHITE),
            0xf0_0021 => self.state.brush,
            _ => None,
        };
        if let Some(c) = color {
            self.fill(x, y, w, h, c);
        }
    }

    /// Shows a part of a picture in a rectangle. The part is told in pixels,
    /// for some commands from the first line in the file, which is the last one
    /// that is seen.
    fn show(&mut self, (head, bits): (&[u8], &[u8]), from: [f32; 4], to: [f32; 4], operation: u32, from_below: bool) {
        let d = Data(head);
        let (w, h) = if d.u32(0) < 40 { (d.i16(4), d.i16(6)) } else { (d.i32(4), d.i32(8)) };
        let (w, up, h) = (w.abs(), h > 0.0, h.abs());
        if w == 0.0 || h == 0.0 || w * h > 1e9 {
            return;
        }
        let mix = match operation {
            0x88_00c6 => Mix::And,
            0xee_0086 | 0x66_0046 => Mix::Or,
            _ => Mix::Copy,
        };
        let file = bitmap(head, bits).and_then(|f| cut_out(f, mix));
        let Some(picture) = file.and_then(|f| (self.tools.keep)(f)) else { return };
        let [sx, sy, sw, sh] = if from[2] == 0.0 || from[3] == 0.0 { [0.0, 0.0, w, h] } else { from };
        let top = if up && from_below { h - sy - sh.abs() } else { sy };
        let cut = [sx / w, top / h, 1.0 - (sx + sw.abs()) / w, 1.0 - (top + sh.abs()) / h].map(|c| c.clamp(0.0, 0.99));
        let m = self.matrix();
        // The picture fills a square that is stretched to its place.
        let square = Matrix::scale(to[2], to[3]).then(Matrix::shift(to[0], to[1])).then(m);
        let shown = Shown { picture, place: [0.0, 0.0, 1.0, 1.0], cut, alpha: 255 };
        self.emit(Op::Group(square, None, [Op::Picture(Rc::new(shown))].into()));
    }

    fn text(&mut self, x: f32, y: f32, text: &str, glyphs: Option<&[u16]>, dx: &[f32]) {
        let state = self.state.clone();
        let (font, m) = (&state.font, self.matrix().0);
        let Some(face) = self.tools.fonts.face(&font.name, font.bold, font.italic) else { return };
        let (sx, sy) = (m[0].hypot(m[1]), m[2].hypot(m[3]));
        let size = sy * if font.height < 0.0 { -font.height } else { font.height / face.height.max(0.5) };
        let size = if font.height == 0.0 { 9.0 } else { size };
        if !(0.01..10_000.0).contains(&size) || text.is_empty() && glyphs.is_none() {
            return;
        }
        let mut parts = match glyphs {
            Some(all) => {
                let letter = |g: &u16| crate::fonts::Letter { c: '\u{fffd}', glyph: *g, moved: (0, 0), width: face.advance(*g) };
                vec![(face.clone(), all.iter().map(letter).collect::<Vec<_>>())]
            }
            None => self.tools.fonts.letters(&face, text, font.bold, font.italic),
        };
        let count: usize = parts.iter().map(|p| p.1.len()).sum();
        if dx.len() >= count {
            let mut widths = dx.iter();
            for letter in parts.iter_mut().flat_map(|p| &mut p.1) {
                letter.width = widths.next().map_or(letter.width, |w| w * sx / size);
            }
        }
        let wide: f32 = parts.iter().flat_map(|p| &p.1).map(|l| l.width).sum::<f32>() * size;
        let (x, y) = if state.align & 1 != 0 { state.at } else { (x, y) };
        let from = match state.align & 6 {
            2 => -wide,
            6 => -wide / 2.0,
            _ => 0.0,
        };
        if state.align & 1 != 0 && sx > 0.0 && state.align & 6 == 0 {
            self.state.at.0 += wide / sx;
        }
        let down = match state.align & 24 {
            24 => 0.0,
            8 => -(face.height - face.ascent) * size,
            _ => face.ascent * size,
        };
        let mut ops = Vec::new();
        if state.opaque {
            ops.push(Op::rect(from, down - face.ascent * size, wide, face.height * size, state.behind));
        }
        let mut at = from;
        for (face, letters) in parts {
            let own: f32 = letters.iter().map(|l| l.width).sum::<f32>() * size;
            let run = Run { face, size, color: state.text, letters, spread: 0.0, stretch: 0.0 };
            ops.push(Op::Text(at, down, Rc::new(run)));
            at += own;
        }
        if font.underline {
            ops.push(Op::rect(from, down + size * 0.1, wide, (size / 18.0).max(0.3), state.text));
        }
        if font.strike {
            ops.push(Op::rect(from, down - size * 0.28, wide, (size / 18.0).max(0.3), state.text));
        }
        let turned = m[1].abs() > 1e-6 || m[0] < 0.0;
        let own = match turned {
            false => 0.0,
            true if m[0] * m[3] - m[1] * m[2] < 0.0 && m[0] < 0.0 => (-m[1]).atan2(-m[0]).to_degrees(),
            true => m[1].atan2(m[0]).to_degrees(),
        };
        let place = self.matrix().apply(x, y);
        self.emit(Op::Group(Matrix::turn(own - font.angle).then(Matrix::shift(place.0, place.1)), None, ops.into()));
    }

    fn create(&mut self, number: usize, object: Object) {
        if number >= MOST_KEPT {
            return;
        }
        if self.objects.len() <= number {
            self.objects.resize(number + 1, None);
        }
        self.objects[number] = Some(object);
    }

    /// The old format takes the first number that is free.
    fn add(&mut self, object: Object) {
        let free = self.objects.iter().position(Option::is_none).unwrap_or(self.objects.len());
        self.create(free, object);
    }

    fn select(&mut self, number: u32) {
        let pen = |color| Object::Pen(Some(Pen { color, width: 0.0, style: 0 }));
        let grey = |v| Object::Brush(Some([v, v, v, 255]));
        let object = match number {
            0x8000_0000 => grey(255),
            0x8000_0001 => grey(0xc0),
            0x8000_0002 => grey(0x80),
            0x8000_0003 => grey(0x40),
            0x8000_0004 => grey(0),
            0x8000_0005 => Object::Brush(None),
            0x8000_0006 => pen(WHITE),
            0x8000_0007 => pen(BLACK),
            0x8000_0008 => Object::Pen(None),
            0x8000_000a..=0x8000_0011 => Object::Font(usual_font()),
            n => match self.objects.get(n as usize) {
                Some(Some(o)) => o.clone(),
                _ => return,
            },
        };
        match object {
            Object::Pen(p) => self.state.pen = p,
            Object::Brush(b) => self.state.brush = b,
            Object::Font(f) => self.state.font = f,
            Object::Other => {}
        }
    }

    fn delete(&mut self, number: usize) {
        if let Some(o) = self.objects.get_mut(number) {
            *o = None;
        }
    }

    fn save(&mut self) {
        if self.saved.len() < MOST_KEPT {
            self.saved.push(self.state.clone());
        }
    }

    fn restore(&mut self, which: i32) {
        // Below zero they are counted from the last one.
        let keep = if which < 0 { self.saved.len() as i32 + which } else { which - 1 };
        if (0..self.saved.len() as i32).contains(&keep) {
            self.state = self.saved.swap_remove(keep as usize);
            self.saved.truncate(keep as usize);
        }
    }

    fn clip(&mut self, path: Path) {
        if self.state.clip.len() < 32 {
            self.state.clip.push(Rc::new(path));
        }
    }

    fn clip_rect(&mut self, b: [f32; 4]) {
        let path = self.moved(&Path::rect(b[0], b[1], b[2] - b[0], b[3] - b[1]));
        self.clip(path);
    }

    fn finish(self) -> Vec<Op> {
        let mut all = Vec::new();
        for (clip, ops) in self.out {
            let ops = clip.into_iter().rev().fold(ops, |ops, c| vec![Op::Group(Matrix::ONE, Some(c), ops.into())]);
            all.extend(ops);
        }
        all
    }

    /// One command of the newer format.
    fn emf(&mut self, kind: u32, d: &Data) {
        let count = d.u32(24) as usize;
        let bounds = |at: usize| std::array::from_fn(|i| d.i32(at + 4 * i));
        let pair = |at: usize| (d.i32(at), d.i32(at + 4));
        let several = |small: bool| {
            let (parts, mut at) = (count.min(d.0.len() / 4), 32 + count.min(d.0.len() / 4) * 4);
            let mut out = Vec::new();
            for i in 0..parts {
                let points = d.points(at, d.u32(32 + 4 * i) as usize, small);
                at += points.len() * if small { 4 } else { 8 };
                out.push(points);
            }
            out
        };
        match kind {
            2 | 85 => self.curves(&d.points(28, count, kind == 85), false),
            3 | 86 => self.polygons(&[d.points(28, count, kind == 86)], true),
            4 | 87 => self.polygons(&[d.points(28, count, kind == 87)], false),
            5 | 88 => self.curves(&d.points(28, count, kind == 88), true),
            6 | 89 => self.lines_to(&d.points(28, count, kind == 89)),
            7 | 90 => self.polygons(&several(kind == 90), false),
            8 | 91 => self.polygons(&several(kind == 91), true),
            9 => (self.state.window[2], self.state.window[3]) = pair(8),
            10 => (self.state.window[0], self.state.window[1]) = pair(8),
            11 => (self.state.viewport[2], self.state.viewport[3]) = pair(8),
            12 => (self.state.viewport[0], self.state.viewport[1]) = pair(8),
            15 => self.fill(d.i32(8), d.i32(12), 1.0, 1.0, d.color(16)),
            17 => self.state.mode = d.u32(8),
            18 => self.state.opaque = d.u32(8) == 2,
            19 => self.state.odd = d.u32(8) != 2,
            22 => self.state.align = d.u32(8),
            24 => self.state.text = d.color(8),
            25 => self.state.behind = d.color(8),
            27 => self.move_to(d.i32(8), d.i32(12)),
            30 => self.clip_rect(bounds(8)),
            33 => self.save(),
            34 => self.restore(d.u32(8) as i32),
            35 => self.state.world = d.matrix(8),
            36 => {
                self.state.world = match d.u32(32) {
                    1 => Matrix::ONE,
                    2 => d.matrix(8).then(self.state.world),
                    3 => self.state.world.then(d.matrix(8)),
                    _ => d.matrix(8),
                }
            }
            37 => self.select(d.u32(8)),
            38 => {
                let pen = Pen { color: d.color(24), width: d.i32(16).abs(), style: d.u32(12) };
                self.create(d.u32(8) as usize, Object::Pen(Some(pen).filter(|p| p.style & 15 != 5)));
            }
            39 => self.create(d.u32(8) as usize, Object::Brush(brush(d.u32(12), d.color(16)))),
            40 => self.delete(d.u32(8) as usize),
            41 => {
                let ((x, y), r) = (pair(8), d.u32(16) as f32);
                let mut path = Path(vec![Step::Move(self.state.at.0, self.state.at.1)]);
                path.arc(x, y, r, r, -d.f32(20), -d.f32(24), true);
                self.draw(&path, false);
            }
            42 => self.ellipse(bounds(8)),
            43 => self.rectangle(bounds(8)),
            44 => self.rounded(bounds(8), d.i32(24), d.i32(28)),
            45..=47 => self.arc(bounds(8), pair(24), pair(32), (kind - 45) as u8),
            55 => self.arc(bounds(8), pair(24), pair(32), 0),
            49 | 48 => {}
            54 => self.lines_to(&[pair(8)]),
            57 => self.state.clockwise = d.u32(8) == 2,
            59 => (self.path, self.building) = (Some(Path::default()), true),
            60 => self.building = false,
            61 => {
                if let Some(p) = self.path.as_mut() {
                    p.0.push(Step::Close);
                }
            }
            62..=64 => {
                if let Some(path) = self.path.take() {
                    self.ink(path, kind != 64, kind != 62);
                }
            }
            67 => {
                if let Some(path) = self.path.take() {
                    self.clip(path);
                }
            }
            68 => self.path = None,
            75 => {
                let (size, mode) = (d.u32(8), d.u32(12));
                if mode == 5 {
                    self.state.clip.clear();
                }
                if size > 0 && matches!(mode, 1 | 5) {
                    let mut path = Path::default();
                    for i in 0..(d.u32(24) as usize).min(d.0.len() / 16) {
                        let b: [f32; 4] = bounds(48 + 16 * i);
                        path.0.extend(Path::rect(b[0], b[1], b[2] - b[0], b[3] - b[1]).0);
                    }
                    // Regions are told in pixels of the device.
                    let own = std::mem::replace(&mut self.state.mode, 1);
                    let (world, window) = (std::mem::replace(&mut self.state.world, Matrix::ONE), self.state.window);
                    let viewport = self.state.viewport;
                    (self.state.window, self.state.viewport) = ([0.0; 4], [0.0; 4]);
                    let path = self.moved(&path);
                    (self.state.mode, self.state.world, self.state.window, self.state.viewport) = (own, world, window, viewport);
                    self.clip(path);
                }
            }
            76 | 77 | 114 => {
                let to = [d.i32(24), d.i32(28), d.i32(32), d.i32(36)];
                let operation = if kind == 114 { 0xcc_0020 } else { d.u32(40) };
                let (head, bits) = (d.part(d.u32(84), d.u32(88)), d.part(d.u32(92), d.u32(96)));
                match (head, bits) {
                    (Some(head), Some(bits)) if !head.is_empty() && !bits.is_empty() => {
                        let size = if kind == 76 { [to[2], to[3]] } else { [d.i32(100), d.i32(104)] };
                        self.show((head, bits), [d.i32(44), d.i32(48), size[0], size[1]], to, operation, false);
                    }
                    _ => self.block(to, operation),
                }
            }
            80 | 81 => {
                let (head, bits) = (d.part(d.u32(48), d.u32(52)), d.part(d.u32(56), d.u32(60)));
                let from = [d.i32(32), d.i32(36), d.i32(40), d.i32(44)];
                let size = if kind == 80 { [from[2], from[3]] } else { [d.i32(72), d.i32(76)] };
                let to = [d.i32(24), d.i32(28), size[0], size[1]];
                let operation = if kind == 80 { 0xcc_0020 } else { d.u32(68) };
                match (head, bits) {
                    (Some(head), Some(bits)) if !head.is_empty() && !bits.is_empty() => self.show((head, bits), from, to, operation, true),
                    _ => self.block(to, operation),
                }
            }
            82 => {
                let name: Vec<u16> = (0..32).map(|i| d.u16(40 + 2 * i)).take_while(|c| *c != 0).collect();
                let flag = |at: usize| d.0.get(at).is_some_and(|b| *b != 0);
                let font = Font {
                    name: String::from_utf16_lossy(&name).trim_start_matches('@').into(),
                    height: d.i32(12),
                    angle: d.i32(20) / 10.0,
                    bold: d.u32(28) >= 600,
                    italic: flag(32),
                    underline: flag(33),
                    strike: flag(34),
                    charset: d.0.get(35).copied().unwrap_or(0),
                };
                self.create(d.u32(8) as usize, Object::Font(font));
            }
            83 | 84 => self.emf_text(d, 36, kind == 84),
            96 | 97 => {
                for i in 0..(d.u32(36) as usize).min(d.0.len() / 40) {
                    self.emf_text(d, 40 + 40 * i, kind == 97);
                }
            }
            108 => {
                let (count, options) = (d.u32(16) as usize, d.u32(20));
                let at = if options & 0x100 != 0 { 36 } else { 52 };
                let text = match options & 0x200 {
                    0 => String::from_utf16_lossy(&(0..count.min(d.0.len())).map(|i| d.u16(at + 2 * i)).collect::<Vec<_>>()),
                    _ => d.0.get(at..at + count.min(d.0.len())).map(|b| b.iter().map(|b| *b as char).collect()).unwrap_or_default(),
                };
                self.text(d.i32(8), d.i32(12), &text, None, &[]);
            }
            93 | 94 => self.create(d.u32(8) as usize, Object::Brush(Some([0xa0, 0xa0, 0xa0, 255]))),
            95 => {
                let (style, brush) = (d.u32(28), d.u32(36));
                // Lines of the other kind are always one pixel wide.
                let width = if style & 0xf_0000 == 0 { 0.0 } else { d.u32(32) as f32 };
                let pen = Pen { color: d.color(40), width, style };
                self.create(d.u32(8) as usize, Object::Pen(Some(pen).filter(|p| p.style & 15 != 5 && brush != 1)));
            }
            118 => self.gradients(d),
            _ => {}
        }
    }

    fn emf_text(&mut self, d: &Data, at: usize, wide: bool) {
        let (count, from, options) = (d.u32(at + 8) as usize, d.u32(at + 12) as usize, d.u32(at + 16));
        let count = count.min(d.0.len());
        let (b, dx) = (std::array::from_fn::<f32, 4, _>(|i| d.i32(at + 20 + 4 * i)), d.u32(at + 36) as usize);
        if options & 2 != 0 {
            self.fill(b[0], b[1], b[2] - b[0], b[3] - b[1], self.state.behind);
        }
        // Every letter may have a second number for the way down.
        let step = if options & 0x2000 != 0 { 8 } else { 4 };
        let mut widths: Vec<f32> = match dx {
            0 => Vec::new(),
            _ if dx + step * count > d.0.len() => Vec::new(),
            _ => (0..count).map(|i| d.i32(dx + step * i)).collect(),
        };
        let (x, y) = (d.i32(at), d.i32(at + 4));
        let codes: Vec<u16> = (0..count).map(|i| if wide { d.u16(from + 2 * i) } else { d.0.get(from + i).copied().unwrap_or(0) as u16 }).collect();
        if options & 0x10 != 0 {
            return self.text(x, y, "", Some(&codes), &widths);
        }
        let text = match wide {
            true => {
                let mut own = Vec::new();
                let mut text = String::new();
                for (i, c) in char::decode_utf16(codes.iter().copied()).enumerate() {
                    text.push(c.unwrap_or(' '));
                    own.extend(widths.get(i));
                }
                if text.chars().count() == codes.len() {
                    widths = own;
                } else {
                    widths.clear();
                }
                text
            }
            false => {
                let bytes: Vec<u8> = codes.iter().map(|c| *c as u8).collect();
                let (text, own) = decode(&bytes, self.state.font.charset, &widths);
                widths = own;
                text
            }
        };
        self.text(x, y, &text, None, &widths);
    }

    fn gradients(&mut self, d: &Data) {
        let (points, count, mode) = (d.u32(24) as usize, d.u32(28) as usize, d.u32(32));
        let points = points.min(d.0.len() / 16);
        let point = |i: usize| {
            let at = 36 + 16 * i.min(points.saturating_sub(1));
            let color = [9, 11, 13].map(|o| d.0.get(at + o).copied().unwrap_or(0));
            ((d.i32(at), d.i32(at + 4)), [color[0], color[1], color[2], 255])
        };
        if mode > 1 || points == 0 {
            return;
        }
        for i in 0..count.min(d.0.len() / 8) {
            let at = 36 + 16 * points + 8 * i;
            let ((a, from), (b, to)) = (point(d.u32(at) as usize), point(d.u32(at + 4) as usize));
            let path = self.moved(&Path::rect(a.0, a.1, b.0 - a.0, b.1 - a.1));
            let (Some(Step::Move(x0, y0)), Some(Step::Line(x1, y1))) = (path.0.first().copied(), path.0.get(2).copied()) else { continue };
            let line = if mode == 0 { [x0, y0, x1, y0] } else { [x0, y0, x0, y1] };
            let gradient = crate::draw::Gradient { stops: vec![(0.0, from), (1.0, to)], line, radius: None };
            self.emit(Op::Fill(Rc::new(path), Paint::Gradient(Rc::new(gradient))));
        }
    }

    /// One command of the old format; its numbers come in the opposite order.
    fn wmf(&mut self, kind: u16, d: &Data) {
        // The number at a place from the end of the values.
        let v = |i: usize| d.i16(2 * i);
        let bounds = |i: usize| [v(i + 3), v(i + 2), v(i + 1), v(i)];
        match kind {
            0x001e => self.save(),
            0x0127 => self.restore(d.u16(0) as i16 as i32),
            0x0102 => self.state.opaque = d.u16(0) == 2,
            0x0106 => self.state.odd = d.u16(0) != 2,
            0x012e => self.state.align = d.u16(0) as u32,
            0x0201 => self.state.behind = d.color(0),
            0x0209 => self.state.text = d.color(0),
            0x020b => (self.state.window[0], self.state.window[1]) = (v(1), v(0)),
            0x020c => (self.state.window[2], self.state.window[3]) = (v(1), v(0)),
            0x020f => {
                self.state.window[0] += v(1);
                self.state.window[1] += v(0);
            }
            0x0410 => {
                let part = |a: f32, b: f32| if b == 0.0 { 1.0 } else { a / b };
                self.state.window[2] *= part(v(3), v(2));
                self.state.window[3] *= part(v(1), v(0));
            }
            0x012d => self.select(d.u16(0) as u32),
            0x01f0 => self.delete(d.u16(0) as usize),
            0x02fa => {
                let pen = Pen { color: d.color(6), width: v(1).abs(), style: d.u16(0) as u32 };
                self.add(Object::Pen(Some(pen).filter(|p| p.style & 15 != 5)));
            }
            0x02fc => self.add(Object::Brush(brush(d.u16(0) as u32, d.color(2)))),
            0x02fb => {
                let flag = |at: usize| d.0.get(at).is_some_and(|b| *b != 0);
                let name: Vec<u8> = d.0.iter().skip(18).take(32).copied().take_while(|b| *b != 0).collect();
                let charset = d.0.get(13).copied().unwrap_or(0);
                let font = Font {
                    name: encoding(charset).decode_without_bom_handling(&name).0.trim_start_matches('@').into(),
                    height: v(0),
                    angle: v(2) / 10.0,
                    bold: d.u16(8) >= 600,
                    italic: flag(10),
                    underline: flag(11),
                    strike: flag(12),
                    charset,
                };
                self.add(Object::Font(font));
            }
            0x0142 | 0x01f9 => self.add(Object::Brush(Some([0xa0, 0xa0, 0xa0, 255]))),
            0x00f7 | 0x06ff => self.add(Object::Other),
            0x0213 => self.lines_to(&[(v(1), v(0))]),
            0x0214 => self.move_to(v(1), v(0)),
            0x0324 => self.polygons(&[d.points(2, d.u16(0) as usize, true)], true),
            0x0325 => self.polygons(&[d.points(2, d.u16(0) as usize, true)], false),
            0x0538 => {
                let parts = d.u16(0) as usize;
                let mut at = 2 + 2 * parts;
                let mut all = Vec::new();
                for i in 0..parts {
                    let points = d.points(at, d.u16(2 + 2 * i) as usize, true);
                    at += points.len() * 4;
                    all.push(points);
                }
                self.polygons(&all, true);
            }
            0x0416 => self.clip_rect(bounds(0)),
            0x012c => self.state.clip.clear(),
            0x0418 => self.ellipse(bounds(0)),
            0x041b => self.rectangle(bounds(0)),
            0x061c => self.rounded(bounds(2), v(1), v(0)),
            0x0817 | 0x081a | 0x0830 => {
                let kind = [0x0817, 0x0830, 0x081a].iter().position(|k| *k == kind).unwrap_or(0) as u8;
                self.arc(bounds(4), (v(3), v(2)), (v(1), v(0)), kind);
            }
            0x041f => self.fill(v(3), v(2), 1.0, 1.0, d.color(0)),
            0x061d => self.block([v(5), v(4), v(3), v(2)], d.u32(0)),
            0x0521 => {
                let count = (d.u16(0) as usize).min(d.0.len());
                let at = 2 + count.next_multiple_of(2);
                let bytes = d.0.get(2..2 + count).unwrap_or_default();
                let text = decode(bytes, self.state.font.charset, &[]).0;
                self.text(d.i16(at + 2), d.i16(at), &text, None, &[]);
            }
            0x0a32 => {
                let (count, options) = ((d.u16(4) as usize).min(d.0.len()), d.u16(6));
                let at = if options & 6 != 0 { 16 } else { 8 };
                if options & 2 != 0 {
                    self.fill(v(4), v(5), v(6) - v(4), v(7) - v(5), self.state.behind);
                }
                let bytes = d.0.get(at..at + count).unwrap_or_default();
                let from = at + count.next_multiple_of(2);
                let widths: Vec<f32> = if from + 2 * count <= d.0.len() { (0..count).map(|i| d.i16(from + 2 * i)).collect() } else { Vec::new() };
                let (text, widths) = decode(bytes, self.state.font.charset, &widths);
                self.text(v(1), v(0), &text, None, &widths);
            }
            0x0940 | 0x0b41 | 0x0f43 => {
                let operation = d.u32(0);
                let (from, to, at) = match kind {
                    0x0940 => ([v(3), v(2), v(5), v(4)], [v(7), v(6), v(5), v(4)], 16),
                    0x0b41 => ([v(5), v(4), v(3), v(2)], [v(9), v(8), v(7), v(6)], 20),
                    _ => ([v(6), v(5), v(4), v(3)], [v(10), v(9), v(8), v(7)], 22),
                };
                let picture = d.0.get(at..).filter(|p| Data(p).u32(0) >= 12);
                match picture.and_then(|p| p.split_at_checked(head_size(&Data(p)))) {
                    Some((head, bits)) if !bits.is_empty() => self.show((head, bits), from, to, operation, kind == 0x0f43),
                    // Without a picture there is one number more.
                    _ if kind == 0x0940 => self.block([v(8), v(7), v(6), v(5)], operation),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn brush(style: u32, color: Color) -> Option<Color> {
    match style {
        1 => None,
        // Lines next to each other look like a paler colour.
        2 => Some([color[0], color[1], color[2], 110]),
        _ => Some(color),
    }
}

fn usual_font() -> Font {
    Font { name: "Arial".into(), height: -12.0, angle: 0.0, bold: false, italic: false, underline: false, strike: false, charset: 0 }
}

/// Draws a metafile into a rectangle at the corner. Nothing is returned if
/// there is nothing in it that can be shown.
pub fn play(data: &[u8], w: f32, h: f32, tools: &Tools) -> Option<Vec<Op>> {
    let d = Data(data);
    let state = State {
        world: Matrix::ONE,
        mode: 1,
        window: [0.0, 0.0, 1.0, 1.0],
        viewport: [0.0, 0.0, 1.0, 1.0],
        pen: Some(Pen { color: BLACK, width: 0.0, style: 0 }),
        brush: Some(WHITE),
        font: usual_font(),
        text: BLACK,
        behind: WHITE,
        opaque: true,
        align: 0,
        odd: true,
        clockwise: false,
        at: (0.0, 0.0),
        clip: Vec::new(),
    };
    let mut player = Player {
        tools,
        device: Matrix::ONE,
        state,
        saved: Vec::new(),
        objects: Vec::new(),
        out: Vec::new(),
        count: 0,
        path: None,
        building: false,
    };
    if is_emf(data) {
        // The borders are told in hundredths of a millimeter.
        let part = |pixels: f32, millimeters: f32| if millimeters > 0.0 { pixels / millimeters / 100.0 } else { 0.0378 };
        let (px, py) = (part(d.i32(72), d.i32(80)), part(d.i32(76), d.i32(84)));
        let mut b = [d.i32(24) * px, d.i32(28) * py, d.i32(32) * px, d.i32(36) * py];
        if b[2] <= b[0] || b[3] <= b[1] {
            b = [d.i32(8), d.i32(12), d.i32(16), d.i32(20)];
        }
        if b[2] <= b[0] || b[3] <= b[1] {
            return None;
        }
        player.device = Matrix::shift(-b[0], -b[1]).then(Matrix::scale(w / (b[2] - b[0]), h / (b[3] - b[1])));
        let mut at = d.u32(4) as usize;
        while let Some(rest) = data.get(at..).filter(|r| r.len() >= 8) {
            let (kind, size) = (Data(rest).u32(0), Data(rest).u32(4) as usize);
            if kind == 14 || size < 8 || player.count >= MOST {
                break;
            }
            player.emf(kind, &Data(&rest[..size.min(rest.len())]));
            at += size;
        }
    } else {
        let mut at = 0;
        // Everything is drawn into the whole place.
        (player.state.mode, player.state.viewport) = (8, [0.0, 0.0, w, h]);
        if data.starts_with(&[0xd7, 0xcd, 0xc6, 0x9a]) {
            let (x, y) = (d.i16(6), d.i16(8));
            player.state.window = [x, y, d.i16(10) - x, d.i16(12) - y];
            at = 22;
        }
        at += d.u16(at + 2) as usize * 2;
        while let Some(rest) = data.get(at..).filter(|r| r.len() >= 6) {
            let (size, kind) = (Data(rest).u32(0) as usize * 2, Data(rest).u16(4));
            if kind == 0 || size < 6 || player.count >= MOST {
                break;
            }
            player.wmf(kind, &Data(&rest[6..size.min(rest.len())]));
            at += size;
        }
    }
    let out = player.finish();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: u16, values: &[i16]) -> Vec<u8> {
        let mut out = (values.len() as u32 + 3).to_le_bytes().to_vec();
        out.extend(kind.to_le_bytes());
        values.iter().for_each(|v| out.extend(v.to_le_bytes()));
        out
    }

    fn wmf(records: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![1, 0, 9, 0, 0, 3];
        out.extend([0; 12]);
        records.iter().for_each(|r| out.extend(r));
        out.extend(record(0, &[]));
        out
    }

    fn draw(data: &[u8]) -> Option<Vec<Op>> {
        let fonts = Fonts::default();
        play(data, 100.0, 50.0, &Tools { fonts: &fonts, keep: &|_| Some(0) })
    }

    #[test]
    fn old_metafiles_fill_their_place() {
        let data = wmf(&[
            record(0x20b, &[0, 0]),
            record(0x20c, &[500, 1000]),
            // A red brush without a line around it.
            record(0x2fc, &[0, 0xff, 0, 0]),
            record(0x2fa, &[5, 0, 0, 0, 0]),
            record(0x12d, &[0]),
            record(0x12d, &[1]),
            record(0x41b, &[500, 1000, 0, 0]),
        ]);
        assert!(is_metafile(&data));
        let ops = draw(&data).unwrap();
        assert_eq!(ops.len(), 1);
        let Op::Fill(path, Paint::Odd(color)) = &ops[0] else { panic!() };
        assert_eq!((&**path, *color), (&Path::rect(0.0, 0.0, 100.0, 50.0), [255, 0, 0, 255]));
    }

    #[test]
    fn newer_metafiles_with_lines() {
        let mut data = vec![0; 88];
        data[0] = 1;
        data[4] = 88;
        data[40..44].copy_from_slice(b" EMF");
        let mut put = |at: usize, v: u32| data[at..at + 4].copy_from_slice(&v.to_le_bytes());
        [(32, 10_000), (36, 5_000), (72, 1000), (76, 1000), (80, 100), (84, 100)].into_iter().for_each(|(a, v)| put(a, v));
        for r in [&[27u32, 16, 0, 0][..], &[54, 16, 1000, 500], &[14, 20, 0, 0, 20]] {
            r.iter().for_each(|v| data.extend(v.to_le_bytes()));
        }
        let ops = draw(&data).unwrap();
        let Op::Stroke(path, ..) = &ops[0] else { panic!() };
        assert_eq!(path.0, [Step::Move(0.0, 0.0), Step::Line(100.0, 50.0)]);
    }

    #[test]
    fn broken_metafiles() {
        assert!(!is_metafile(b"text"));
        let whole = wmf(&[record(0x538, &[300, 5, 5]), record(0xa32, &[0, 0, 500, 6]), record(0xb41, &[1, 2]), record(0x127, &[-5])]);
        for end in 0..whole.len() {
            draw(&whole[..end]);
        }
        let mut data = vec![0xff; 400];
        data[..4].copy_from_slice(&[1, 0, 0, 0]);
        data[40..44].copy_from_slice(b" EMF");
        data[4..8].copy_from_slice(&[88, 0, 0, 0]);
        draw(&data);
        for kind in 0..123u32 {
            let mut data = data.clone();
            data[24..40].copy_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0]);
            data[88..92].copy_from_slice(&kind.to_le_bytes());
            data[92..96].copy_from_slice(&[60, 0, 0, 0]);
            draw(&data);
        }
    }

    #[test]
    fn distances_of_letters_with_two_bytes() {
        let (text, widths) = decode(&[0x82, 0xa0, b'a'], 128, &[5.0, 5.0, 6.0]);
        assert_eq!((text.as_str(), widths), ("あa", vec![10.0, 6.0]));
        assert_eq!(decode(&[0xcf], 204, &[]).0, "П");
    }
}
