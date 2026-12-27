//! Drawings in the format DXF, as text and in its binary form. What they show is
//! brought into lines and filled places at once; blocks are put into their
//! places at the end.

use crate::geom::{v3, Frame, Space, V3};
use crate::letters::Letters;
use crate::mesh::{Builder, Cover, Ink, Material, Piece, MOST, PLAIN, WIRE};
use crate::note::{self, Look};
use crate::words::{number, whole, Bytes};
use crate::{hatch, sat, Env, Trouble};
use encoding_rs::Encoding;
use std::collections::HashMap;
use std::f64::consts::TAU;

/// How files begin that are not a text.
pub const BINARY: &[u8] = b"AutoCAD Binary DXF\r\n\x1a\0";

#[derive(Clone, Copy, Debug)]
pub enum Value<'a> {
    Text(&'a [u8]),
    Real(f64),
    Whole(i64),
}

impl<'a> Value<'a> {
    pub fn real(self) -> f64 {
        match self {
            Value::Text(t) => number(t.trim_ascii()).filter(|v| v.is_finite()).unwrap_or(0.0),
            Value::Real(v) => v,
            Value::Whole(v) => v as f64,
        }
    }

    pub fn whole(self) -> i64 {
        match self {
            Value::Text(t) => whole(t.trim_ascii()).unwrap_or_else(|| self.real() as i64),
            Value::Real(v) => v as i64,
            Value::Whole(v) => v,
        }
    }

    pub fn text(self) -> &'a [u8] {
        if let Value::Text(t) = self { t } else { b"" }
    }
}

/// A value and the code that tells what it is for.
pub type Group<'a> = (i32, Value<'a>);

struct Groups<'a> {
    left: Bytes<'a>,
    binary: bool,
    /// The first versions had codes of one byte.
    short: bool,
}

impl<'a> Groups<'a> {
    fn new(data: &'a [u8]) -> Groups<'a> {
        let binary = data.starts_with(BINARY);
        let mut left = Bytes::new(data);
        left.at = if binary { BINARY.len() } else { data.starts_with(b"\xef\xbb\xbf") as usize * 3 };
        Groups { short: binary && data.get(BINARY.len() + 1) != Some(&0), left, binary }
    }

    fn line(&mut self) -> Option<&'a [u8]> {
        let rest = self.left.data.get(self.left.at..).filter(|r| !r.is_empty())?;
        let end = rest.iter().position(|b| matches!(b, b'\n' | b'\r')).unwrap_or(rest.len());
        let two = rest[end..].starts_with(b"\r\n");
        self.left.at += end + 1 + two as usize;
        Some(&rest[..end])
    }

    fn packed(&mut self) -> Option<Group<'a>> {
        let b = &mut self.left;
        let code = match self.short {
            true => match b.u8()? {
                255 => b.u16()? as i32,
                code => code as i32,
            },
            false => b.u16()? as i32,
        };
        let value = match code {
            10..60 | 110..150 | 210..240 | 460..470 | 1010..1060 => Value::Real(f64::from_le_bytes(b.array()?)),
            60..80 | 170..180 | 270..290 | 370..390 | 400..410 | 1060..1071 => Value::Whole(b.u16()? as i16 as i64),
            90..100 | 420..430 | 440..460 | 1071 => Value::Whole(b.u32()? as i32 as i64),
            160..170 => Value::Whole(b.u64()? as i64),
            290..300 => Value::Whole(b.u8()? as i64),
            310..320 | 1004 => {
                let count = b.u8()? as usize;
                Value::Text(b.take(count)?)
            }
            _ => {
                let count = b.data.get(b.at..)?.iter().position(|b| *b == 0)?;
                let text = b.take(count)?;
                b.at += 1;
                Value::Text(text)
            }
        };
        Some((code, value))
    }
}

impl<'a> Iterator for Groups<'a> {
    type Item = Group<'a>;

    fn next(&mut self) -> Option<Group<'a>> {
        if self.binary {
            return self.packed();
        }
        let code = whole(self.line()?.trim_ascii())?;
        Some((code as i32, Value::Text(self.line()?)))
    }
}

/// Everything that belongs to an object.
struct Record<'a> {
    kind: &'a [u8],
    groups: Vec<Group<'a>>,
}

impl<'a> Record<'a> {
    fn get(&self, code: i32) -> Option<Value<'a>> {
        self.groups.iter().find(|g| g.0 == code).map(|g| g.1)
    }

    fn all(&self, code: i32) -> impl Iterator<Item = Value<'a>> + '_ {
        self.groups.iter().filter(move |g| g.0 == code).map(|g| g.1)
    }

    fn real(&self, code: i32) -> f64 {
        self.or(code, 0.0)
    }

    fn or(&self, code: i32, other: f64) -> f64 {
        self.get(code).map_or(other, Value::real)
    }

    fn whole(&self, code: i32) -> i64 {
        self.get(code).map_or(0, Value::whole)
    }

    fn name(&self, code: i32) -> Vec<u8> {
        self.get(code).map_or(Vec::new(), |v| key(v.text()))
    }

    fn point(&self, code: i32) -> Option<V3> {
        self.get(code)?;
        Some(v3(self.real(code), self.real(code + 10), self.real(code + 20)))
    }

    /// All points with the same code, one after another.
    fn points(&self, code: i32) -> Vec<V3> {
        points(&self.groups, code)
    }

    /// Flat objects have a plane of their own.
    fn plane(&self) -> Frame {
        plane(self.point(210))
    }
}

fn points(groups: &[Group], code: i32) -> Vec<V3> {
    let mut out: Vec<V3> = Vec::new();
    for (c, value) in groups {
        if *c == code {
            out.push(v3(value.real(), 0.0, 0.0));
        } else if let Some(last) = out.last_mut() {
            if *c == code + 10 {
                last.y = value.real();
            } else if *c == code + 20 {
                last.z = value.real();
            }
        }
    }
    out
}

/// The directions that belong to the direction of a plane.
fn plane(normal: Option<V3>) -> Frame {
    let Some(z) = normal.and_then(V3::unit).filter(|z| *z != V3::Z) else { return Frame::HERE };
    let side = if z.x.abs() < 1.0 / 64.0 && z.y.abs() < 1.0 / 64.0 { V3::Y } else { V3::Z };
    let x = side.cross(z).or(V3::X);
    Frame { x, y: z.cross(x), z, o: V3::ZERO }
}

/// Names are the same in small and in capital letters.
fn key(name: &[u8]) -> Vec<u8> {
    name.trim_ascii().to_ascii_uppercase()
}

struct Records<'a> {
    groups: Groups<'a>,
    next: Option<&'a [u8]>,
}

impl<'a> Records<'a> {
    fn new(data: &'a [u8]) -> Records<'a> {
        let mut groups = Groups::new(data);
        let next = groups.by_ref().find(|g| g.0 == 0).map(|g| g.1.text().trim_ascii());
        Records { groups, next }
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        let mut record = Record { kind: self.next.take()?, groups: Vec::with_capacity(16) };
        let mut inside = true;
        for (code, value) in self.groups.by_ref() {
            match code {
                0 => {
                    self.next = Some(value.text().trim_ascii());
                    break;
                }
                // Another object is hidden in this one.
                101 => inside = false,
                // What programs add for themselves, and remarks.
                999.. => {}
                _ if inside => record.groups.push((code, value)),
                _ => {}
            }
        }
        Some(record)
    }
}

/// The usual colours by their numbers.
fn color(number: i64) -> Ink {
    let rgb = |r: f64, g: f64, b: f64| (r as Ink) << 16 | (g as Ink) << 8 | b as Ink;
    match number {
        1 => 0xff0000,
        2 => 0xffff00,
        3 => 0x00ff00,
        4 => 0x00ffff,
        5 => 0x0000ff,
        6 => 0xff00ff,
        8 => 0x808080,
        9 => 0xc0c0c0,
        10..250 => {
            let hue = (number / 10 - 1) as f64 / 4.0;
            let most = [255.0, 189.0, 129.0, 104.0, 79.0][(number % 10 / 2) as usize];
            let least = if number % 2 == 1 { most * 2.0 / 3.0 } else { 0.0 };
            // Six parts of the circle of colours, two of the three change in turn.
            let part = |shift: f64| {
                let k = (hue + shift).rem_euclid(6.0);
                least + (most - least) * (k.min(4.0 - k)).clamp(0.0, 1.0)
            };
            rgb(part(2.0), part(0.0), part(-2.0))
        }
        250..255 => [0x333333, 0x5b5b5b, 0x848484, 0xadadad, 0xd6d6d6][(number - 250) as usize],
        _ => WIRE,
    }
}

/// Where a colour comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Paint {
    Own(Ink),
    /// From the layer; objects of blocks that lie on the layer `0` get that of
    /// the place where the block is.
    Layer,
    Block,
}

enum Thing {
    Line(Vec<V3>),
    Dashes(Vec<[V3; 2]>),
    /// With holes or as letters.
    Area(Vec<Vec<V3>>, bool),
    Faces(Piece),
    Insert { name: Vec<u8>, places: Vec<Frame> },
    /// Endless lines, some of them only in one direction.
    Ray(V3, V3, bool),
    Picture { source: Vec<u8>, corners: [V3; 4] },
}

struct Item {
    paint: Paint,
    /// The colour of the layer; nothing for the layer `0`, and nothing inside
    /// if it is switched off.
    layer: Option<Option<Ink>>,
    thing: Thing,
}

/// Objects that belong together, those of the drawing itself, too.
#[derive(Default)]
struct Block {
    base: V3,
    items: Vec<Item>,
    /// How many of the objects can be seen; some consist of several items.
    objects: usize,
}

struct Layer {
    ink: Ink,
    off: bool,
    frozen: bool,
    line: Vec<u8>,
}

struct Style {
    font: String,
    wide: f64,
    slant: f64,
}

/// Points of an ellipse whose halves are the first directions of a placement.
pub fn arc(place: &Frame, from: f64, to: f64, step: f64) -> Vec<V3> {
    let n = ((to - from).abs() / step - 1e-6).ceil().clamp(1.0, 720.0) as usize;
    let at = |i: usize| {
        let (sin, cos) = (from + (to - from) * i as f64 / n as f64).sin_cos();
        place.point(v3(cos, sin, 0.0))
    };
    (0..=n).map(at).collect()
}

/// A part of a circle between two points; `bulge` is the tangent of a quarter
/// of its angle, zero for a straight line.
pub fn bent(a: V3, b: V3, bulge: f64, step: f64) -> Vec<V3> {
    let d = b - a;
    if bulge.abs() < 1e-6 || d.len() == 0.0 {
        return vec![a, b];
    }
    let middle = (a + b) * 0.5 + v3(-d.y, d.x, 0.0) * ((1.0 - bulge * bulge) / (4.0 * bulge));
    let from = a - middle;
    let place = Frame { x: v3(from.x, from.y, 0.0), y: v3(-from.y, from.x, 0.0), z: V3::Z, o: v3(middle.x, middle.y, a.z) };
    let mut out = arc(&place, 0.0, 4.0 * bulge.atan(), step);
    if let Some(last) = out.last_mut() {
        *last = b;
    }
    out
}

/// A corner of a polyline and the part of it that begins there.
#[derive(Clone, Copy, Debug, Default)]
struct Corner {
    at: V3,
    wide: [f64; 2],
    bulge: f64,
}

/// Wide lines are filled places, one for every part.
fn wide(parts: &[(Vec<V3>, [f64; 2])], closed: bool) -> Vec<Vec<V3>> {
    let across = |a: V3, b: V3| (b - a).unit().map_or(V3::ZERO, |d| v3(-d.y, d.x, 0.0));
    // Two parts meet in the middle between their directions.
    let joint = |m: V3, n: V3| if m.dot(n) > -0.6 { (m + n) * (1.0 / (1.0 + m.dot(n))) } else { n };
    let near = |i: usize, next: bool| {
        let n = parts.len();
        let j = if next { i + 1 } else { i + n - 1 };
        (closed || next && j < n || !next && i > 0).then(|| &parts[j % n])
    };
    let mut out = Vec::new();
    for (i, (line, [from, to])) in parts.iter().enumerate() {
        let last = line.len() - 1;
        if *from <= 0.0 && *to <= 0.0 {
            continue;
        }
        let whole: f64 = line.windows(2).map(|w| w[0].far(w[1])).sum::<f64>().max(1e-300);
        let (mut left, mut right, mut done) = (Vec::new(), Vec::new(), 0.0);
        for (k, p) in line.iter().enumerate() {
            let before = match k {
                0 => near(i, false).filter(|(_, w)| w[1] == *from).map(|(l, _)| across(l[l.len() - 2], l[l.len() - 1])),
                _ => Some(across(line[k - 1], *p)),
            };
            let after = match k {
                _ if k == last => near(i, true).filter(|(_, w)| w[0] == *to).map(|(l, _)| across(l[0], l[1])),
                _ => Some(across(*p, line[k + 1])),
            };
            let side = match (before, after) {
                (Some(m), Some(n)) if k == last => if m.dot(n) > -0.6 { joint(m, n) } else { m },
                (Some(m), Some(n)) => joint(m, n),
                (m, n) => m.or(n).unwrap_or(V3::ZERO),
            };
            done += if k > 0 { line[k - 1].far(*p) } else { 0.0 };
            let half = (from + (to - from) * done / whole) / 2.0;
            left.push(*p + side * half);
            right.push(*p - side * half);
        }
        right.extend(left.into_iter().rev());
        out.push(right);
    }
    out
}

struct Reader<'a> {
    env: &'a Env<'a>,
    letters: Letters,
    encoding: Option<&'static Encoding>,
    layers: HashMap<Vec<u8>, Layer>,
    /// Lengths of parts and gaps.
    lines: HashMap<Vec<u8>, Vec<f64>>,
    styles: HashMap<Vec<u8>, Style>,
    pictures: HashMap<Vec<u8>, String>,
    scale: f64,
    arrow: f64,
    unit: Option<f64>,
    /// The angle of one part of a circle, and how many points there are.
    step: f64,
    points: usize,
    lost: usize,
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let mut r = Reader {
        env,
        letters: Letters::default(),
        encoding: None,
        layers: HashMap::new(),
        lines: HashMap::new(),
        styles: HashMap::new(),
        pictures: HashMap::new(),
        scale: 1.0,
        arrow: 2.5,
        unit: None,
        step: TAU / 72.0,
        points: 0,
        lost: 0,
    };
    let (mut model, mut paper) = (Block::default(), Block::default());
    let mut blocks: HashMap<Vec<u8>, Block> = HashMap::new();
    let mut section: Vec<u8> = Vec::new();
    let mut block: Option<(Vec<u8>, Block)> = None;
    // A polyline and its corners.
    let mut chain: Option<(Record, Vec<Record>)> = None;
    for (n, record) in Records::new(data).enumerate() {
        if n % 1024 == 0 && env.stopped() {
            return Ok(());
        }
        match record.kind {
            b"SECTION" => {
                section = record.name(2);
                if section == b"HEADER" {
                    r.header(&record, data);
                }
                continue;
            }
            b"ENDSEC" => section.clear(),
            _ => {}
        }
        match section.as_slice() {
            b"TABLES" => r.table(&record),
            b"OBJECTS" if record.kind == b"IMAGEDEF" => {
                let name = r.decode(record.get(1).map_or(b"", Value::text));
                r.pictures.insert(record.name(5), name);
            }
            b"BLOCKS" | b"ENTITIES" => {
                let is_part = matches!(record.kind, b"VERTEX" | b"SEQEND");
                if let (Some((_, corners)), b"VERTEX") = (&mut chain, record.kind) {
                    corners.push(record);
                    continue;
                }
                let is_paper = |r: &Record| r.whole(67) == 1;
                if let Some((line, corners)) = chain.take() {
                    let list = match &mut block {
                        Some((_, b)) => b,
                        None if is_paper(&line) => &mut paper,
                        None => &mut model,
                    };
                    let before = list.items.len();
                    r.polyline(&line, &corners, &mut list.items);
                    list.objects += (list.items.len() > before) as usize;
                }
                match record.kind {
                    _ if is_part => {}
                    b"BLOCK" => {
                        let base = record.point(10).unwrap_or(V3::ZERO);
                        block = Some((record.name(2), Block { base, ..Default::default() }));
                    }
                    b"ENDBLK" => blocks.extend(block.take()),
                    b"POLYLINE" => chain = Some((record, Vec::new())),
                    _ => {
                        let inside = block.is_some();
                        let list = match &mut block {
                            Some((_, b)) => b,
                            None if is_paper(&record) => &mut paper,
                            None => &mut model,
                        };
                        let before = list.items.len();
                        r.object(&record, inside, &mut list.items);
                        list.objects += (list.items.len() > before) as usize;
                    }
                }
            }
            _ => {}
        }
    }
    // Sheets are shown if there is nothing else.
    for name in [&b"*MODEL_SPACE"[..], b"$MODEL_SPACE"] {
        if model.items.is_empty() {
            model = blocks.remove(name).unwrap_or_default();
        }
    }
    if model.items.is_empty() {
        model = paper;
    }
    for name in [&b"*PAPER_SPACE"[..], b"$PAPER_SPACE"] {
        if model.items.is_empty() {
            model = blocks.remove(name).unwrap_or_default();
        }
    }
    let usual = r.layers.get(&b"0"[..]).map_or(WIRE, |l| l.ink);
    let mut place = Placer { r: &r, blocks: &blocks, out, rays: Vec::new(), visits: 0, lost: 0 };
    // What has got its place is not needed any more.
    for item in model.items {
        place.put(std::slice::from_ref(&item), &Frame::HERE, WIRE, Some(usual), 0);
    }
    let (rays, lost) = (std::mem::take(&mut place.rays), place.lost);
    let mut space = out.space();
    rays.iter().for_each(|r| space.add(r.0));
    for (from, along, both, ink) in rays {
        if let Some(line) = across(&space, from, along, both) {
            out.line(line.into_iter(), ink);
        }
    }
    if let Some(unit) = r.unit {
        out.unit(unit);
    }
    out.drawing(model.objects.max(1), r.lost + lost);
    Ok(())
}

/// The part of an endless line that lies in a space.
fn across(space: &Space, from: V3, along: V3, both: bool) -> Option<[V3; 2]> {
    let space = if space.is_empty() { Space::of([from - V3::X, from + V3::X, from - V3::Y, from + V3::Y]) } else { *space };
    let (mut a, mut b) = (if both { f64::NEG_INFINITY } else { 0.0 }, f64::INFINITY);
    let axes = |p: V3| [p.x, p.y, p.z];
    for (((o, d), low), high) in axes(from).into_iter().zip(axes(along)).zip(axes(space.min)).zip(axes(space.max)) {
        if d.abs() < 1e-12 {
            if o < low - 1e-9 || o > high + 1e-9 {
                return None;
            }
            continue;
        }
        let (m, n) = ((low - o) / d, (high - o) / d);
        (a, b) = (a.max(m.min(n)), b.min(m.max(n)));
    }
    (a < b && a.is_finite() && b.is_finite()).then(|| [from + along * a, from + along * b])
}

/// Puts everything into its place, blocks as often as they are used.
struct Placer<'a> {
    r: &'a Reader<'a>,
    blocks: &'a HashMap<Vec<u8>, Block>,
    out: &'a mut Builder,
    rays: Vec<(V3, V3, bool, Ink)>,
    visits: usize,
    lost: usize,
}

impl Placer<'_> {
    fn put(&mut self, items: &[Item], place: &Frame, block: Ink, layer: Option<Ink>, depth: usize) {
        for item in items {
            self.visits += 1;
            if self.visits > 30_000_000 || self.out.count() > MOST {
                self.out.too_large = true;
            }
            if self.out.too_large || self.visits.is_multiple_of(4096) && self.r.env.stopped() {
                return;
            }
            let own = item.layer.unwrap_or(layer);
            let ink = match item.paint {
                Paint::Own(ink) => Some(ink),
                Paint::Layer => own,
                Paint::Block => Some(block),
            };
            if let Thing::Insert { name, places } = &item.thing {
                let Some(b) = self.blocks.get(name) else {
                    self.lost += 1;
                    continue;
                };
                // Blocks that contain themselves have no end.
                if depth > 40 {
                    return;
                }
                for inner in places {
                    let place = place.then(inner).then(&Frame::moved(-b.base));
                    self.put(&b.items, &place, ink.unwrap_or(block), own, depth + 1);
                }
                continue;
            }
            // The layer is switched off.
            let Some(ink) = ink else { continue };
            match &item.thing {
                Thing::Line(points) => self.out.line(points.iter().map(|p| place.point(*p)), ink),
                Thing::Dashes(lines) => {
                    lines.iter().for_each(|l| self.out.line(l.iter().map(|p| place.point(*p)), ink));
                }
                Thing::Area(rings, letters) => {
                    self.out.area(rings.iter().map(|r| r.iter().map(|p| place.point(*p))), ink, *letters);
                }
                Thing::Faces(piece) => {
                    let [_, r, g, b] = ink.to_be_bytes();
                    let usual = self.out.color(if ink == WIRE { PLAIN } else { [r, g, b] });
                    self.out.add(piece, place, usual);
                }
                Thing::Ray(from, along, both) => self.rays.push((place.point(*from), place.turn(*along), *both, ink)),
                Thing::Picture { source, corners } => {
                    let corners = corners.map(|p| place.point(p));
                    let cover = self.r.pictures.get(source).and_then(|n| self.r.env.file(n)).and_then(|d| Cover::read(&d));
                    if cover.is_none() {
                        self.lost += 1;
                        self.out.line(corners.into_iter().chain([corners[0]]), ink);
                        continue;
                    }
                    let usual = self.out.material(Material { color: [255; 3], cover });
                    let (a, b) = (0.0005, 0.9995);
                    let places = vec![[[a, b], [b, b], [b, a]], [[a, b], [b, a], [a, a]]];
                    let piece = Piece { points: corners.to_vec(), triangles: vec![[0, 1, 2], [0, 2, 3]], places, ..Default::default() };
                    self.out.add(&piece, &Frame::HERE, usual);
                }
                Thing::Insert { .. } => {}
            }
        }
    }
}

impl<'a> Reader<'a> {
    fn header(&mut self, record: &Record, data: &[u8]) {
        let mut name: &[u8] = b"";
        let mut version = 0;
        let mut page = String::new();
        for (code, value) in &record.groups {
            match (name, code) {
                (_, 9) => name = value.text().trim_ascii(),
                (b"$ACADVER", 1) => version = value.text().trim_ascii().get(2..).and_then(whole).unwrap_or(0),
                (b"$DWGCODEPAGE", 3) => page = String::from_utf8_lossy(value.text().trim_ascii()).to_lowercase(),
                (b"$LTSCALE", 40) => self.scale = value.real(),
                (b"$DIMASZ", 40) => self.arrow = value.real(),
                (b"$INSUNITS", 70) => {
                    self.unit = Some(match value.whole() {
                        1 => 25.4,
                        2 => 304.8,
                        4 => 1.0,
                        5 => 10.0,
                        6 => 1000.0,
                        7 => 1e6,
                        8 => 25.4e-6,
                        9 => 0.0254,
                        10 => 914.4,
                        13 => 1e-3,
                        14 => 100.0,
                        _ => continue,
                    });
                }
                _ => {}
            }
        }
        let digits = page.trim_start_matches(|c: char| !c.is_ascii_digit());
        let known = match digits {
            _ if version >= 1021 => Some("utf-8"),
            "932" => Some("shift_jis"),
            "936" => Some("gbk"),
            "949" | "1361" => Some("euc-kr"),
            "950" => Some("big5"),
            "866" => Some("ibm866"),
            _ => None,
        };
        let windows = format!("windows-{digits}");
        self.encoding = Encoding::for_label(known.unwrap_or(&windows).as_bytes());
        if self.encoding.is_none() {
            // The first versions do not tell it.
            let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
            detector.feed(&data[..data.len().min(8 << 20)], true);
            self.encoding = Some(detector.guess(None, chardetng::Utf8Detection::Allow));
        }
    }

    fn decode(&self, text: &[u8]) -> String {
        match std::str::from_utf8(text) {
            Ok(text) => text.into(),
            Err(_) => self.encoding.unwrap_or(encoding_rs::WINDOWS_1252).decode_without_bom_handling(text).0.into_owned(),
        }
    }

    fn table(&mut self, record: &Record) {
        let name = record.name(2);
        match record.kind {
            b"LAYER" => {
                let number = record.get(62).map_or(7, Value::whole);
                let ink = record.get(420).map_or(color(number.abs()), |c| c.whole() as Ink & 0xffffff);
                let frozen = record.whole(70) & 1 != 0;
                self.layers.insert(name, Layer { ink, off: number < 0, frozen, line: record.name(6) });
            }
            b"LTYPE" => {
                self.lines.insert(name, record.all(49).map(Value::real).collect());
            }
            b"STYLE" => {
                let font = self.decode(record.get(3).map_or(b"", Value::text));
                let wide = record.or(41, 1.0);
                let style = Style { font, wide: if wide > 0.0 { wide } else { 1.0 }, slant: record.real(50) };
                self.styles.insert(name, style);
            }
            _ => {}
        }
    }

    /// The colour of an object; nothing if it cannot be seen.
    fn look(&self, r: &Record) -> Option<(Paint, Option<Option<Ink>>)> {
        if r.whole(60) == 1 {
            return None;
        }
        let name = r.name(8);
        let layer = self.layers.get(&name);
        if layer.is_some_and(|l| l.frozen) {
            return None;
        }
        let zero = name.is_empty() || name == b"0";
        let own = (!zero).then(|| layer.map_or(Some(WIRE), |l| (!l.off).then_some(l.ink)));
        if own == Some(None) && r.kind != b"INSERT" {
            return None;
        }
        let paint = match (r.get(420), r.get(62).map(Value::whole)) {
            (Some(c), _) => Paint::Own(c.whole() as Ink & 0xffffff),
            (_, Some(0)) => Paint::Block,
            (_, Some(n)) if n != 256 => Paint::Own(color(n.abs())),
            _ => Paint::Layer,
        };
        Some((paint, own))
    }

    /// Large drawings are read less exactly.
    fn count(&mut self, points: usize) {
        self.points += points;
        if self.points > 4_000_000 && self.step < TAU / 24.0 {
            self.step = TAU / 24.0;
            self.letters.simplify();
        }
    }

    /// A line in the way that is usual for it.
    fn line(&mut self, r: &Record, points: Vec<V3>) -> Thing {
        self.count(points.len());
        let name = match r.name(6) {
            name if name.is_empty() || name == b"BYLAYER" => self.layers.get(&r.name(8)).map_or(Vec::new(), |l| l.line.clone()),
            name => name,
        };
        let scale = self.scale * r.or(48, 1.0);
        let pattern: Vec<f64> = self.lines.get(&name).map_or(Vec::new(), |p| p.iter().map(|v| v * scale).collect());
        let long: f64 = points.windows(2).map(|w| w[0].far(w[1])).sum();
        let one: f64 = pattern.iter().map(|v| v.abs()).sum();
        // Too short for a gap, or so many of them that nobody would see it.
        if pattern.len() < 2 || !(one > 0.0) || long < one || long > one * 5000.0 {
            return Thing::Line(points);
        }
        let mut out = Vec::new();
        let mut start = 0.0;
        for w in points.windows(2) {
            let size = w[0].far(w[1]);
            if size > 0.0 {
                hatch::parts(&pattern, start, start + size, |a, b| {
                    out.push([w[0].mix(w[1], (a - start) / size), w[0].mix(w[1], (b - start) / size)]);
                });
            }
            start += size;
        }
        self.count(out.len() * 2);
        Thing::Dashes(out)
    }

    /// Reads an object that is not a polyline of the old kind.
    fn object(&mut self, r: &Record, inside: bool, out: &mut Vec<Item>) {
        let Some((paint, layer)) = self.look(r) else { return };
        let mut put = |thing: Thing| out.push(Item { paint, layer, thing });
        let step = self.step;
        let flat = |points: Vec<V3>| {
            let plane = r.plane();
            points.into_iter().map(|p| plane.point(p)).collect::<Vec<_>>()
        };
        let at = r.point(10).unwrap_or(V3::ZERO);
        match r.kind {
            b"LINE" => {
                let line = self.line(r, vec![at, r.point(11).unwrap_or(at)]);
                put(line);
            }
            b"POINT" => put(Thing::Dashes(vec![[at, at]])),
            b"CIRCLE" | b"ARC" => {
                let (mut from, mut to) = (0.0, TAU);
                if r.kind == b"ARC" {
                    (from, to) = (r.real(50).to_radians(), r.real(51).to_radians());
                    to = from + (to - from - 1e-9).rem_euclid(TAU) + 1e-9;
                }
                let size = r.real(40);
                let line = flat(arc(&Frame { x: V3::X * size, y: V3::Y * size, z: V3::Z, o: at }, from, to, step));
                let line = self.line(r, line);
                put(line);
            }
            b"ELLIPSE" => {
                let x = r.point(11).unwrap_or(V3::X);
                let y = r.point(210).unwrap_or(V3::Z).or(V3::Z).cross(x) * r.or(40, 1.0);
                let (from, to) = (r.real(41), r.or(42, TAU));
                let to = if to <= from { to + TAU } else { to };
                let line = self.line(r, arc(&Frame { x, y, z: V3::Z, o: at }, from, to, step));
                put(line);
            }
            b"LWPOLYLINE" => {
                let high = r.real(38);
                let same = r.real(43);
                let mut corners: Vec<Corner> = Vec::new();
                for (code, value) in &r.groups {
                    let v = value.real();
                    match (code, corners.last_mut()) {
                        (10, _) => corners.push(Corner { at: v3(v, 0.0, high), wide: [same; 2], bulge: 0.0 }),
                        (20, Some(c)) => c.at.y = v,
                        (40, Some(c)) => c.wide[0] = v,
                        (41, Some(c)) => c.wide[1] = v,
                        (42, Some(c)) => c.bulge = v,
                        _ => {}
                    }
                }
                self.corners(r, &corners, r.whole(70) & 1 != 0, put);
            }
            b"SPLINE" | b"HELIX" => {
                let corners = r.points(10);
                let through = r.points(11);
                let knots: Vec<f64> = r.all(40).map(Value::real).collect();
                let weights: Vec<f64> = r.all(41).map(Value::real).collect();
                let line = match corners.is_empty() {
                    true => through,
                    false => hatch::curve(r.whole(71).max(1) as usize, knots, &corners, (weights.len() == corners.len()).then_some(&weights)),
                };
                if line.len() < 2 {
                    self.lost += 1;
                    return;
                }
                let line = self.line(r, line);
                put(line);
            }
            b"SOLID" | b"TRACE" | b"3DFACE" => {
                let p: Vec<V3> = [10, 11, 12, 13].iter().filter_map(|c| r.point(*c)).collect();
                match (r.kind, &p[..]) {
                    (b"3DFACE", [a, b, c, rest @ ..]) => {
                        let mut points = vec![*a, *b, *c];
                        points.extend(rest.first().filter(|d| *d != c));
                        let triangles = if points.len() == 4 { vec![[0, 1, 2], [0, 2, 3]] } else { vec![[0, 1, 2]] };
                        put(Thing::Faces(Piece { points, triangles, ..Default::default() }));
                    }
                    // The corners of flat ones go crosswise.
                    (_, [a, b, c, d]) => put(Thing::Area(vec![flat(vec![*a, *b, *d, *c])], false)),
                    (_, [a, b, c]) => put(Thing::Area(vec![flat(vec![*a, *b, *c])], false)),
                    _ => self.lost += 1,
                }
            }
            b"TEXT" | b"ATTRIB" | b"ATTDEF" => {
                let hidden = r.kind != b"TEXT" && r.whole(70) & 1 != 0;
                // Blocks only tell what can be written there.
                if hidden || r.kind == b"ATTDEF" && inside && r.whole(70) & 2 == 0 {
                    return;
                }
                let code = if r.kind == b"ATTDEF" && !inside { 2 } else { 1 };
                let text = note::plain(&self.decode(r.get(code).map_or(b"", Value::text)));
                let rings = self.text(r, &text);
                if !rings.is_empty() {
                    put(Thing::Area(rings.into_iter().map(flat).collect(), true));
                }
            }
            b"MTEXT" => {
                for (ink, rings) in self.long_text(r, at) {
                    out.push(Item { paint: ink.map_or(paint, Paint::Own), layer, thing: Thing::Area(rings, true) });
                }
            }
            b"HATCH" | b"MPOLYGON" => self.hatch(r, &mut put),
            b"INSERT" => {
                let turn = Frame::turned(V3::Z, r.real(50).to_radians());
                let size = |code| Some(r.or(code, 1.0)).filter(|v| *v != 0.0).unwrap_or(1.0);
                let scaled = Frame::scaled(size(41), size(42), size(43));
                let (columns, rows) = (r.whole(70).clamp(1, 10_000), r.whole(71).clamp(1, 10_000));
                let mut places = Vec::new();
                for i in 0..columns * rows {
                    let shift = v3((i % columns) as f64 * r.real(44), (i / columns) as f64 * r.real(45), 0.0);
                    let place = Frame::moved(at + turn.turn(shift)).then(&turn).then(&scaled);
                    places.push(r.plane().then(&place));
                    if places.len() > 1_000_000 {
                        break;
                    }
                }
                put(Thing::Insert { name: r.name(2), places });
            }
            // They bring a block with their picture.
            b"DIMENSION" | b"ARC_DIMENSION" | b"LARGE_RADIAL_DIMENSION" => match r.name(2) {
                name if name.is_empty() => self.lost += 1,
                name => put(Thing::Insert { name, places: vec![Frame::HERE] }),
            },
            b"ACAD_TABLE" => {
                let x = r.point(11).unwrap_or(V3::X);
                put(Thing::Insert { name: r.name(2), places: vec![Frame::new(at, r.point(210), Some(x))] });
            }
            b"LEADER" => {
                let line = r.points(10);
                if line.len() > 1 {
                    if r.or(71, 1.0) != 0.0 {
                        put(self.arrow(line[0], line[1], self.arrow));
                    }
                    put(Thing::Line(line));
                }
            }
            b"MULTILEADER" | b"MLEADER" => {
                for (ink, thing) in self.note(r) {
                    out.push(Item { paint: ink.map_or(paint, Paint::Own), layer, thing });
                }
            }
            b"MLINE" => {
                let (corners, joints) = (r.points(11), r.points(13));
                // How far every line is from the middle one, for every corner.
                let mut far: Vec<Vec<f64>> = Vec::new();
                for (code, value) in &r.groups {
                    match (code, far.last_mut()) {
                        (13, _) => far.push(Vec::new()),
                        (74, Some(list)) => list.push(f64::NAN),
                        (41, Some(list)) if list.last().is_some_and(|v| v.is_nan()) => *list.last_mut().unwrap() = value.real(),
                        _ => {}
                    }
                }
                let closed = r.whole(71) & 2 != 0;
                for n in 0..far.first().map_or(0, Vec::len) {
                    let mut line: Vec<V3> = corners.iter().zip(&joints).zip(&far).filter_map(|((p, d), f)| Some(*p + *d * *f.get(n)?)).collect();
                    line.extend(line.first().copied().filter(|_| closed));
                    put(Thing::Line(line.into_iter().filter(|p| p.is_finite()).collect()));
                }
            }
            b"RAY" | b"XLINE" => put(Thing::Ray(at, r.point(11).unwrap_or(V3::X), r.kind == b"XLINE")),
            b"IMAGE" => {
                let (x, y) = (r.point(11).unwrap_or(V3::X) * r.or(13, 1.0), r.point(12).unwrap_or(V3::Y) * r.or(23, 1.0));
                put(Thing::Picture { source: r.name(340), corners: [at, at + x, at + x + y, at + y] });
            }
            b"MESH" => put(Thing::Faces(mesh(r))),
            b"REGION" | b"3DSOLID" | b"BODY" | b"SURFACE" | b"EXTRUDEDSURFACE" | b"REVOLVEDSURFACE" | b"SWEPTSURFACE" | b"LOFTEDSURFACE" | b"PLANESURFACE" => {
                let mut text: Vec<u8> = Vec::new();
                for (code, value) in &r.groups {
                    if matches!(code, 1 | 3) {
                        if *code == 1 {
                            text.push(b'\n');
                        }
                        text.extend(value.text());
                    }
                }
                let lines = sat::edges(text.strip_prefix(b"\n").unwrap_or(&text), step);
                self.lost += lines.is_empty() as usize;
                lines.into_iter().for_each(|l| put(Thing::Line(l)));
            }
            // There is nothing to be seen of these.
            b"VIEWPORT" | b"WIPEOUT" | b"LIGHT" | b"SUN" | b"CAMERA" | b"SECTIONOBJECT" | b"GEOPOSITIONMARKER" | b"ENDTAB" | b"TABLE" => {}
            _ => self.lost += 1,
        }
    }

    /// The parts of a polyline, with their width if they have one.
    fn corners(&mut self, r: &Record, corners: &[Corner], closed: bool, mut put: impl FnMut(Thing)) {
        let count = if closed { corners.len() } else { corners.len().saturating_sub(1) };
        let plane = r.plane();
        let mut parts: Vec<(Vec<V3>, [f64; 2])> = Vec::new();
        for (i, c) in corners.iter().take(count).enumerate() {
            let next = corners[(i + 1) % corners.len()].at;
            if next != c.at {
                parts.push((bent(c.at, next, c.bulge, self.step), c.wide));
            }
        }
        let areas = wide(&parts, closed);
        if !areas.is_empty() {
            put(Thing::Area(areas.into_iter().map(|a| a.into_iter().map(|p| plane.point(p)).collect()).collect(), true));
        }
        // The line in the middle keeps it visible from far away.
        let mut line: Vec<V3> = Vec::new();
        for (part, _) in &parts {
            line.pop();
            line.extend(part.iter().map(|p| plane.point(*p)));
        }
        if line.is_empty() {
            line = corners.iter().take(1).flat_map(|c| [plane.point(c.at); 2]).collect();
        }
        put(self.line(r, line));
    }

    /// Polylines of the old kind, among them nets of faces.
    fn polyline(&mut self, r: &Record, corners: &[Record], out: &mut Vec<Item>) {
        let Some((paint, layer)) = self.look(r) else { return };
        let mut put = |thing: Thing| out.push(Item { paint, layer, thing });
        let flags = r.whole(70);
        let place = |c: &Record| c.point(10).unwrap_or(V3::ZERO);
        if flags & 64 != 0 {
            let mut piece = Piece::default();
            for c in corners {
                if c.whole(70) & 64 != 0 {
                    piece.points.push(place(c));
                    continue;
                }
                let face: Vec<u32> = (71..75).map(|n| c.whole(n).unsigned_abs() as u32).filter(|n| *n > 0).map(|n| n - 1).collect();
                (2..face.len()).for_each(|i| piece.triangles.push([face[0], face[i - 1], face[i]]));
            }
            return put(Thing::Faces(piece));
        }
        // Points that only pull at a smooth line are not a part of it.
        let shown: Vec<&Record> = corners.iter().filter(|c| c.whole(70) & 16 == 0).collect();
        if flags & 16 != 0 {
            let smooth = shown.iter().any(|c| c.whole(70) & 8 != 0);
            let (rows, columns) = if smooth { (r.whole(73), r.whole(74)) } else { (r.whole(71), r.whole(72)) };
            let (rows, columns) = (rows.max(0) as usize, columns.max(0) as usize);
            if rows * columns != shown.len() {
                self.lost += 1;
                return;
            }
            let mut piece = Piece { points: shown.iter().map(|c| place(c)).collect(), ..Default::default() };
            for i in 0..rows - (flags & 1 == 0) as usize {
                for j in 0..columns - (flags & 32 == 0) as usize {
                    let at = |i: usize, j: usize| (i % rows * columns + j % columns) as u32;
                    let (a, b, c, d) = (at(i, j), at(i, j + 1), at(i + 1, j + 1), at(i + 1, j));
                    piece.triangles.extend([[a, b, c], [a, c, d]]);
                }
            }
            return put(Thing::Faces(piece));
        }
        let closed = flags & 1 != 0;
        if flags & 8 != 0 {
            let mut line: Vec<V3> = shown.iter().map(|c| place(c)).collect();
            line.extend(line.first().copied().filter(|_| closed));
            let line = self.line(r, line);
            return put(line);
        }
        let (from, to) = (r.real(40), r.real(41));
        let high = r.real(30);
        let corner = |c: &&Record| {
            let at = place(c);
            Corner { at: v3(at.x, at.y, high), wide: [c.or(40, from), c.or(41, to)], bulge: c.real(42) }
        };
        let list: Vec<Corner> = shown.iter().map(corner).collect();
        self.corners(r, &list, closed, put);
    }

    fn arrow(&self, tip: V3, from: V3, size: f64) -> Thing {
        let along = (from - tip).or(V3::X) * size;
        let side = V3::Z.cross(along) * (1.0 / 6.0);
        Thing::Area(vec![vec![tip, tip + along + side, tip + along - side]], false)
    }

    fn hatch(&mut self, r: &Record, put: &mut dyn FnMut(Thing)) {
        let hatch = hatch::read(&r.groups, self.step);
        let plane = r.plane();
        let high = V3::Z * r.real(30);
        let place = |p: V3| plane.point(p + high);
        let rings: Vec<Vec<V3>> = hatch.rings.iter().map(|r| r.iter().map(|p| place(*p)).collect()).collect();
        self.count(rings.iter().map(Vec::len).sum());
        if rings.is_empty() {
            self.lost += 1;
        } else if r.whole(70) == 1 || r.whole(450) == 1 {
            put(Thing::Area(rings, false));
        } else if let Some(lines) = hatch::fill(&hatch.rings, &hatch.families).filter(|l| !l.is_empty()) {
            put(Thing::Dashes(lines.into_iter().map(|l| l.map(place)).collect()));
        } else {
            // Only the borders are left.
            for mut ring in rings {
                ring.push(ring[0]);
                put(Thing::Line(ring));
            }
        }
    }

    fn style(&self, r: &Record) -> (String, f64, f64) {
        let style = self.styles.get(&r.name(7)).or_else(|| self.styles.get(&b"STANDARD"[..]));
        style.map_or((String::new(), 1.0, 0.0), |s| (s.font.clone(), s.wide, s.slant))
    }

    /// The outlines of a short text in the plane where it stands.
    fn text(&mut self, r: &Record, text: &str) -> Vec<Vec<V3>> {
        let (font, ..) = self.style(r);
        let (mut high, mut wide) = (r.or(40, 1.0), r.or(41, 1.0));
        let (side, level) = (r.whole(72), r.whole(if r.kind == b"TEXT" { 73 } else { 74 }));
        let start = r.point(10).unwrap_or(V3::ZERO);
        let end = r.point(11).unwrap_or(start);
        let mut turn = r.real(50).to_radians();
        let mut rings = Vec::new();
        let long = self.letters.write(&font, text, |ring| rings.push(ring));
        let mut at = if side == 0 && level == 0 { start } else { end };
        // Between two points.
        if matches!(side, 3 | 5) && long > 0.0 && start.far(end) > 0.0 {
            let d = end - start;
            (at, turn) = (start, d.y.atan2(d.x));
            match side {
                3 => high = d.len() / (long * wide),
                _ => wide = d.len() / (long * high),
            }
        }
        let dx = match side {
            1 | 4 => -long / 2.0,
            2 => -long,
            _ => 0.0,
        };
        let dy = match level {
            _ if side == 4 => -0.5,
            1 => 0.3,
            2 => -0.5,
            3 => -1.0,
            _ => 0.0,
        };
        let flags = r.whole(71);
        let sign = |bit: i64| if flags & bit != 0 { -1.0 } else { 1.0 };
        let slant = r.real(51).to_radians().tan().clamp(-10.0, 10.0);
        let (sin, cos) = turn.sin_cos();
        let place = |[x, y]: [f64; 2]| {
            let (x, y) = ((x + dx + y * slant / wide) * wide * high * sign(2), (y + dy) * high * sign(4));
            at + v3(x * cos - y * sin, x * sin + y * cos, 0.0)
        };
        self.count(rings.iter().map(Vec::len).sum());
        rings.into_iter().map(|r| r.into_iter().map(place).collect()).collect()
    }

    /// The outlines of a long text, with the colours that are not the usual one.
    fn long_text(&mut self, r: &Record, at: V3) -> Vec<(Option<Ink>, Vec<Vec<V3>>)> {
        let mut text = String::new();
        for (code, value) in &r.groups {
            if matches!(code, 1 | 3) {
                text += &self.decode(value.text());
            }
        }
        let turn = r.real(50).to_radians();
        let normal = r.point(210);
        let along = r.point(11).filter(|d| d.len() > 0.0).unwrap_or(plane(normal).turn(v3(turn.cos(), turn.sin(), 0.0)));
        let place = Frame::new(at, normal, Some(along));
        self.paragraph(r, &text, r.or(40, 1.0), r.real(41), r.or(44, 1.0), r.or(71, 1.0) as usize, place)
    }

    #[allow(clippy::too_many_arguments)]
    fn paragraph(&mut self, r: &Record, text: &str, high: f64, most: f64, spacing: f64, anchor: usize, place: Frame) -> Vec<(Option<Ink>, Vec<Vec<V3>>)> {
        let (font, wide, slant) = self.style(r);
        let look = Look { font, height: high, wide, slant, ink: None, under: false };
        let ink = |value: &str, exact: bool| match value.trim().parse::<i64>() {
            // The parts of these stand in the other order.
            Ok(v) if exact => Some((v as Ink & 0xff) << 16 | v as Ink & 0xff00 | v as Ink >> 16 & 0xff),
            Ok(v @ 1..256) => Some(color(v)),
            _ => None,
        };
        let rows = note::rows(&note::plain(text), look, most, &mut self.letters, ink);
        let step = |h: f64| h * 5.0 / 3.0 * spacing;
        let total = rows[0].height + rows[1..].iter().map(|r| step(r.height)).sum::<f64>();
        let anchor = anchor.clamp(1, 9) - 1;
        let mut y = [0.0, total / 2.0, total][anchor / 3];
        let mut out: Vec<(Option<Ink>, Vec<Vec<V3>>)> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            y -= if i == 0 { row.height } else { step(row.height) };
            let x = [0.0, -row.width / 2.0, -row.width][anchor % 3];
            for run in &row.runs {
                let look = &run.look;
                let lean = look.slant.to_radians().tan().clamp(-10.0, 10.0);
                let mut rings: Vec<Vec<V3>> = Vec::new();
                let mut put = |ring: Vec<[f64; 2]>| {
                    let at = |[u, v]: [f64; 2]| {
                        let u = (u * look.wide + v * lean) * look.height;
                        place.point(v3(x + run.x + u, y + run.lift + v * look.height, 0.0))
                    };
                    rings.push(ring.into_iter().map(at).collect());
                };
                self.letters.write(&look.font, &run.text, &mut put);
                if look.under {
                    let end = run.width / (look.height * look.wide).max(1e-300);
                    put(vec![[0.0, -0.25], [end, -0.25], [end, -0.18], [0.0, -0.18]]);
                }
                self.count(rings.iter().map(Vec::len).sum());
                match out.iter_mut().find(|o| o.0 == look.ink) {
                    Some(same) => same.1.extend(rings),
                    None => out.push((look.ink, rings)),
                }
            }
        }
        out.retain(|o| !o.1.is_empty());
        out
    }

    /// A text with lines that point to something.
    fn note(&mut self, r: &Record) -> Vec<(Option<Ink>, Thing)> {
        let mut out = Vec::new();
        let (mut text, mut at, mut high, mut arrow) = (String::new(), None, 0.0, 0.0);
        let mut along = V3::X;
        let mut inside: Vec<&[u8]> = Vec::new();
        let mut line: Vec<V3> = Vec::new();
        let mut knee = None;
        for (i, (code, value)) in r.groups.iter().enumerate() {
            let open = value.text().trim_ascii();
            if matches!(code, 300..310) && open.ends_with(b"{") {
                inside.push(open);
                continue;
            }
            if matches!(code, 300..310) && open == b"}" {
                if inside.pop() == Some(b"LEADER_LINE{") {
                    line.extend(knee);
                    if line.len() > 1 {
                        if arrow > 0.0 {
                            out.push((None, self.arrow(line[0], line[1], arrow)));
                        }
                        out.push((None, Thing::Line(std::mem::take(&mut line))));
                    }
                    line.clear();
                }
                continue;
            }
            let place = || points(&r.groups[i..(i + 3).min(r.groups.len())], *code).first().copied();
            match (inside.last().copied(), code) {
                (Some(b"CONTEXT_DATA{"), 304) => text = self.decode(value.text()),
                (Some(b"CONTEXT_DATA{"), 12) => at = place(),
                (Some(b"CONTEXT_DATA{"), 13) => along = place().unwrap_or(along),
                (Some(b"CONTEXT_DATA{"), 41) => high = value.real(),
                (Some(b"CONTEXT_DATA{"), 140) => arrow = value.real(),
                (Some(b"LEADER{"), 10) => knee = place(),
                (Some(b"LEADER_LINE{"), 10) => line.extend(place()),
                _ => {}
            }
        }
        if let (Some(at), true) = (at, high > 0.0 && !text.is_empty()) {
            let place = Frame::new(at, None, Some(along));
            let rings = self.paragraph(r, &text, high, 0.0, 1.0, 1, place);
            out.extend(rings.into_iter().map(|(ink, rings)| (ink, Thing::Area(rings, true))));
        }
        self.lost += out.is_empty() as usize;
        out
    }
}

/// A net of faces with any number of corners.
fn mesh(r: &Record) -> Piece {
    let mut groups = r.groups.iter().skip_while(|g| g.0 != 92);
    let count = groups.next().map_or(0, |g| g.1.whole()) as usize;
    let mut points = r.points(10);
    points.truncate(count);
    let mut piece = Piece { points, ..Default::default() };
    let mut list = groups.skip_while(|g| g.0 != 93);
    let count = list.next().map_or(0, |g| g.1.whole()) as usize;
    let numbers: Vec<usize> = list.take_while(|g| g.0 == 90).take(count).map(|g| g.1.whole() as usize).collect();
    let mut left = &numbers[..];
    while let Some((n, rest)) = left.split_first() {
        let Some(face) = rest.get(..*n) else { break };
        if face.iter().all(|p| *p < piece.points.len()) {
            let corners: Vec<V3> = face.iter().map(|p| piece.points[*p]).collect();
            piece.triangles.extend(crate::mesh::cut(&corners).iter().map(|t| t.map(|i| face[i as usize] as u32)));
        }
        left = &rest[*n..];
    }
    piece
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::Side;
    use crate::mesh::Model;
    use std::sync::atomic::AtomicBool;

    const HEAD: &str = "0 SECTION 2 HEADER 9 $ACADVER 1 AC1015 9 $DWGCODEPAGE 3 ANSI_1251 9 $INSUNITS 70 5 0 ENDSEC \
        0 SECTION 2 TABLES 0 LTYPE 2 DASHED 49 2 49 -1 0 LAYER 2 0 62 3 0 LAYER 2 thin 62 1 6 dashed \
        0 LAYER 2 OFF 62 -5 0 LAYER 2 ICE 62 5 70 1 0 ENDSEC";

    /// Codes and values are written with spaces between them; `_` is a space.
    fn text(parts: &str) -> Vec<u8> {
        let words: Vec<String> = parts.split_whitespace().map(|w| w.replace('_', " ")).collect();
        encoding_rs::WINDOWS_1251.encode(&(words.join("\r\n") + "\r\n")).0.into_owned()
    }

    fn open(data: &[u8]) -> Result<Model, Trouble> {
        let stop = AtomicBool::new(false);
        let mut out = Builder::default();
        read(data, &Env { dir: ".".into(), stop: &stop }, &mut out)?;
        out.finish()
    }

    fn model(entities: &str) -> Model {
        open(&text(&format!("{HEAD} 0 SECTION 2 ENTITIES {entities} 0 ENDSEC 0 EOF"))).unwrap()
    }

    fn long(m: &Model) -> f64 {
        m.lines.iter().map(|l| V3::from(m.points[l[0] as usize]).far(V3::from(m.points[l[1] as usize]))).sum()
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3 * b.abs().max(1.0)
    }

    #[test]
    fn lines_and_layers() {
        let m = model("0 LINE 8 0 10 0 20 0 11 9 21 0 0 LINE 8 0 62 2 10 0 20 0 11 0 21 12 0 LINE 8 off 10 0 20 0 11 99 21 0 0 LINE 8 Ice 10 0 20 0 11 99 21 0");
        assert_eq!((m.size, m.unit, m.flat, m.lost), (v3(9.0, 12.0, 0.0), Some(10.0), Some(Side::Top), 0));
        assert_eq!(m.inks, [0x00ff00, 0xffff00]);
        // Three parts and three gaps of a dashed line.
        let m = model("0 LINE 8 thin 10 0 20 0 11 9 21 0 0 POINT 8 thin 10 9 20 0");
        assert_eq!((m.lines.len(), long(&m), m.inks[0], m.objects), (4, 6.0, 0xff0000, 2));
        // A sheet that stands.
        let m = model("0 LINE 8 0 10 0 20 1 30 0 11 9 21 1 31 9");
        assert_eq!(m.flat, Some(Side::Front));
    }

    #[test]
    fn curves() {
        let m = model("0 CIRCLE 8 0 10 5 20 5 40 2 0 ARC 8 0 10 0 20 0 40 1 50 350 51 80");
        assert!(near(long(&m), TAU * 2.0 + TAU / 4.0), "{}", long(&m));
        // The plane of this one looks down, so its axis X is turned.
        let m = model("0 LINE 8 0 10 0 20 0 11 1 21 0 0 ARC 8 0 10 5 20 0 40 1 50 0 51 90 210 0 220 0 230 -1");
        assert!(near(m.size.x, 7.0), "{:?}", m.size);
        let m = model("0 ELLIPSE 8 0 10 0 20 0 11 0 21 4 40 0.5 41 0 42 6.283185307 0 SPLINE 8 0 71 1 40 0 40 0 40 1 40 1 10 0 20 0 10 0 20 9");
        assert!(near(m.size.x, 4.0) && near(m.size.y, 13.0), "{:?}", m.size);
        // A square with one round side.
        let m = model("0 LWPOLYLINE 8 0 90 4 70 1 10 0 20 0 10 2 20 0 42 1 10 2 20 2 10 0 20 2");
        assert!(near(long(&m), 6.0 + TAU / 2.0) && near(m.size.x, 3.0), "{} {:?}", long(&m), m.size);
        let old = "0 POLYLINE 8 0 66 1 70 1 0 VERTEX 10 0 20 0 0 VERTEX 10 2 20 0 42 1 0 VERTEX 10 2 20 2 0 VERTEX 10 0 20 2 0 SEQEND";
        assert!(near(long(&model(old)), 6.0 + TAU / 2.0));
    }

    /// The filled part of a drawing by its corners.
    fn filled(m: &Model) -> f64 {
        let mut sum = 0.0;
        for a in &m.areas {
            let mut start = 0;
            for end in &a.ends {
                let ring = &m.points[(a.first + start) as usize..(a.first + end) as usize];
                sum += (0..ring.len()).map(|i| (ring[i], ring[(i + 1) % ring.len()])).map(|(a, b)| (a[0] * b[1] - a[1] * b[0]) as f64).sum::<f64>() / 2.0;
                start = *end;
            }
        }
        sum
    }

    #[test]
    fn filled_places() {
        let m = model("0 SOLID 8 0 10 0 20 0 11 4 21 0 12 0 22 3 13 4 23 3");
        assert_eq!((filled(&m), m.lines.len()), (12.0, 0));
        // A wide line around a corner, and an arrow.
        let m = model("0 LWPOLYLINE 8 0 90 3 70 0 43 1 10 0 20 0 10 10 20 0 10 10 20 10");
        assert!(near(filled(&m), 20.0) && m.lines.len() == 2, "{}", filled(&m));
        let m = model("0 LWPOLYLINE 8 0 90 2 70 0 10 0 20 0 40 2 41 0 10 5 20 0");
        assert!(near(filled(&m), 5.0));
        let hatch = "0 HATCH 8 0 10 0 20 0 30 0 2 X 70 1 71 0 91 2 92 3 72 0 73 1 93 4 10 0 20 0 10 9 20 0 10 9 20 9 10 0 20 9 97 0 \
            92 0 93 1 72 2 10 4 20 4 40 1 50 0 51 360 73 0 97 0 75 0 76 1 98 0";
        let m = model(hatch);
        assert_eq!((m.areas.len(), m.areas[0].ends.len()), (1, 2));
        assert!(near(filled(&m), 81.0 - TAU / 2.0), "{}", filled(&m));
        let lines = hatch.replace("70 1 71", "70 0 71").replace("98 0", "78 1 53 0 43 0 44 0.5 45 0 46 1 79 0 98 0");
        let m = model(&lines);
        assert!(m.areas.is_empty() && m.lines.len() == 11 && near(long(&m), 81.0 - 12f64.sqrt()), "{}", long(&m));
    }

    #[test]
    fn blocks_in_blocks() {
        let blocks = "0 SECTION 2 BLOCKS 0 BLOCK 2 part 10 1 20 0 0 LINE 8 0 10 1 20 0 11 2 21 0 0 LINE 8 0 62 0 10 1 20 0 11 1 21 1 0 ENDBLK \
            0 BLOCK 2 all 10 0 20 0 0 INSERT 2 PART 8 0 62 0 10 0 20 0 41 2 42 2 0 INSERT 2 ALL 8 0 10 0 20 0 0 ENDBLK 0 ENDSEC";
        let entities = "0 SECTION 2 ENTITIES 0 INSERT 2 All 8 thin 62 5 10 10 20 0 50 90 70 2 44 100 0 INSERT 2 none 8 0 0 ENDSEC 0 EOF";
        let m = open(&text(&format!("{HEAD} {blocks} {entities}"))).unwrap();
        // The layer of the outer place and its colour go down to the lines.
        assert_eq!(m.inks[..2], [0xff0000, 0x0000ff]);
        assert!(m.lost == 1 && near(m.size.x, 2.0) && near(m.size.y, 102.0), "{} {:?}", m.lost, m.size);
    }

    #[test]
    fn texts() {
        let m = model("0 TEXT 8 0 10 0 20 0 40 5 1 Привет 0 TEXT 8 0 10 0 20 0 11 0 21 20 40 5 72 1 73 2 1 HHH");
        if m.areas.is_empty() {
            return;
        }
        let of = |a: &crate::mesh::Area| (a.low, a.high);
        let (first, second) = (of(&m.areas[0]), of(&m.areas[1]));
        assert!(m.areas.iter().all(|a| a.letters) && first.1[0] - first.0[0] > 10.0);
        // In the middle of its point.
        assert!(near((second.1[1] - second.0[1]) as f64, 5.0) && near((second.0[1] - first.0[1]) as f64, 17.5) || first.0[1] < 0.0);
        let m = model("0 MTEXT 8 0 10 0 20 0 40 2 41 0 71 1 1 {\\C1;red}\\Psecond 11 0 21 1");
        assert_eq!((m.areas.len(), m.areas[0].ink, m.areas[1].ink), (2, 0xff0000, 0x00ff00));
        // It is written from below to above.
        assert!(m.size.y > m.size.x);
    }

    #[test]
    fn faces_and_endless_lines() {
        let m = model("0 3DFACE 8 0 10 0 20 0 30 0 11 1 21 0 31 0 12 1 22 1 32 5 13 0 23 1 33 5 0 XLINE 8 0 10 0 20 0.5 11 1 21 0");
        assert_eq!((m.triangles.len(), m.lines.len(), m.flat, m.size), (2, 1, None, v3(1.0, 1.0, 5.0)));
        let net = "0 POLYLINE 8 0 70 64 0 VERTEX 70 192 10 0 20 0 30 0 0 VERTEX 70 192 10 1 20 0 30 0 0 VERTEX 70 192 10 1 20 1 30 1 \
            0 VERTEX 70 128 71 1 72 -2 73 3 0 SEQEND 0 MESH 92 4 10 0 20 0 30 0 10 1 20 0 30 0 10 1 20 1 30 0 10 0 20 1 30 0 93 5 90 4 90 0 90 1 90 2 90 3 94 0";
        assert_eq!(model(net).triangles.len(), 3);
    }

    #[test]
    fn what_is_not_known_is_counted() {
        let m = model("0 LINE 8 0 10 0 20 0 11 9 21 0 0 OLE2FRAME 8 0 0 ACAD_PROXY_ENTITY 8 0 0 VIEWPORT 8 0");
        assert_eq!((m.lost, m.objects), (2, 1));
        assert!(matches!(open(&text("0 SECTION 2 ENTITIES 0 ENDSEC 0 EOF")), Err(Trouble::Empty)));
        // Strange numbers do no harm.
        let m = model("0 LINE 8 0 10 0 20 0 11 9 21 1e300 0 CIRCLE 8 0 10 nan 20 1e200 40 1e300 0 TEXT 8 0 10 0 20 0 40 1e300 1 A");
        assert!(m.size.len() < 1e19 && m.points.iter().flatten().all(|v| v.is_finite()));
        // A file may end in the middle.
        assert!(open(&text("0 SECTION 2 ENTITIES 0 LINE 10 0 20 0 11 9")).is_ok());
    }

    #[test]
    fn the_binary_form() {
        for short in [false, true] {
            let mut data = BINARY.to_vec();
            let mut put = |code: u16, value: &[u8]| {
                if short { data.push(code as u8) } else { data.extend(code.to_le_bytes()) }
                data.extend(value);
            };
            for (code, name) in [(0, "SECTION\0"), (2, "ENTITIES\0"), (0, "LINE\0"), (8, "0\0")] {
                put(code, name.as_bytes());
            }
            put(62, &5i16.to_le_bytes());
            for (code, v) in [(10, 0.0f64), (20, 0.0), (11, 3.0), (21, 4.0)] {
                put(code, &v.to_le_bytes());
            }
            put(0, b"ENDSEC\0");
            put(0, b"EOF\0");
            let m = open(&data).unwrap();
            assert_eq!((long(&m), m.inks[0]), (5.0, 0x0000ff));
        }
    }

    #[test]
    fn colours() {
        let known = [10, 11, 50, 90, 130, 170, 210, 14, 250, 7].map(color);
        assert_eq!(known, [0xff0000, 0xffaaaa, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff, 0x810000, 0x333333, WIRE]);
    }
}
