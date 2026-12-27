//! A model as triangles, ready to be drawn.

use crate::draw::Side;
use crate::geom::{v3, Frame, Space, V3};
use crate::Trouble;
use std::collections::HashMap;
use std::sync::Arc;

/// More than this is not kept; the memory of a computer has to be enough.
pub const MOST: usize = 40_000_000;
/// Where faces meet at a larger angle there is an edge.
const CREASE: f64 = 0.82;
/// No direction is written like this: it has to be found out.
pub const NONE: [u32; 3] = [0x8000_8000; 3];

pub type Color = [u8; 3];
/// The colour of what has none.
pub const PLAIN: Color = [0xb9, 0xc3, 0xce];

/// The colour of a line in a drawing: its parts in one number.
pub type Ink = u32;
/// Black on something light and white on something dark.
pub const WIRE: Ink = u32::MAX;

/// A filled place of a drawing. It is not cut into triangles.
#[derive(Clone, Debug)]
pub struct Area {
    /// The first of its points; they stand one after another.
    pub first: u32,
    /// Where the closed lines around it end, counted from the first point.
    pub ends: Vec<u32>,
    pub ink: Ink,
    /// The lines around a letter may cross each other, those around other
    /// places leave holes there.
    pub letters: bool,
    /// The space it takes.
    pub low: [f32; 3],
    pub high: [f32; 3],
}

/// A picture that covers faces.
pub struct Cover {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<Color>,
}

impl Cover {
    pub fn read(data: &[u8]) -> Option<Arc<Cover>> {
        let picture = image::load_from_memory(data).ok()?;
        // Nothing larger can be seen anyway.
        let picture = if picture.width().max(picture.height()) > 2048 { picture.thumbnail(2048, 2048) } else { picture };
        let picture = picture.into_rgb8();
        let (width, height) = picture.dimensions();
        Some(Arc::new(Cover { width, height, pixels: picture.pixels().map(|p| p.0).collect() }))
    }

    /// The picture repeats itself outside of its borders.
    pub fn at(&self, u: f32, v: f32) -> Color {
        let place = |t: f32, size: u32| ((t - t.floor()) * size as f32).min(size as f32 - 1.0).max(0.0) as usize;
        self.pixels[place(v, self.height) * self.width as usize + place(u, self.width)]
    }
}

#[derive(Clone)]
pub struct Material {
    pub color: Color,
    pub cover: Option<Arc<Cover>>,
}

impl Material {
    pub fn new(color: Color) -> Material {
        Material { color, cover: None }
    }
}

/// Directions in 4 bytes each.
pub fn pack(n: V3) -> u32 {
    let n = n.or(V3::Z);
    let sum = n.x.abs() + n.y.abs() + n.z.abs();
    let (mut x, mut y) = (n.x / sum, n.y / sum);
    if n.z < 0.0 {
        let sign = |v: f64| if v < 0.0 { -1.0 } else { 1.0 };
        (x, y) = ((1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y));
    }
    let short = |v: f64| (v * 32767.0).round() as i16 as u16 as u32;
    short(x) | short(y) << 16
}

pub fn unpack(n: u32) -> [f32; 3] {
    let (x, y) = (n as u16 as i16 as f32 / 32767.0, (n >> 16) as u16 as i16 as f32 / 32767.0);
    let z = 1.0 - x.abs() - y.abs();
    let sign = |v: f32| if v < 0.0 { -1.0 } else { 1.0 };
    let (x, y) = if z < 0.0 { ((1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y)) } else { (x, y) };
    let len = (x * x + y * y + z * z).sqrt();
    [x / len, y / len, z / len]
}

/// A part of a model while it is being read.
#[derive(Clone, Default)]
pub struct Piece {
    pub points: Vec<V3>,
    pub triangles: Vec<[u32; 3]>,
    /// Directions for the corners of every triangle; none if they have to be
    /// found out.
    pub normals: Vec<[u32; 3]>,
    /// Places on the covers for the corners of every triangle, or none.
    pub places: Vec<[[f32; 2]; 3]>,
    /// The materials of the triangles; if there are less of them than
    /// triangles, the others have the last one.
    pub materials: Vec<u32>,
    /// Colours of the points, or none.
    pub tints: Vec<Color>,
    /// Lines between points.
    pub lines: Vec<[u32; 2]>,
}

#[derive(Default)]
pub struct Model {
    /// Around the middle of the model.
    pub points: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    pub normals: Vec<[u32; 3]>,
    pub places: Vec<[[f32; 2]; 3]>,
    pub materials: Vec<Material>,
    pub used: Vec<u16>,
    pub tints: Vec<Color>,
    pub lines: Vec<[u32; 2]>,
    /// The colours of the lines, if it is a drawing.
    pub inks: Vec<Ink>,
    pub areas: Vec<Area>,
    /// The parts of a drawing.
    pub objects: usize,
    /// A drawing on a sheet is seen only from this side.
    pub flat: Option<Side>,
    /// Points that belong to nothing else.
    pub dots: Vec<u32>,
    /// Edges of the surfaces are known.
    pub exact: bool,
    /// How many faces could not be recognized.
    pub lost: usize,
    pub size: V3,
    /// Millimetres in a unit, if the file tells it.
    pub unit: Option<f64>,
    /// The direction that is up in the file.
    pub up: V3,
}

/// Collects the parts of a model.
pub struct Builder {
    points: Vec<V3>,
    model: Model,
    known: HashMap<Color, u32>,
    pub too_large: bool,
}

impl Default for Builder {
    fn default() -> Builder {
        let model = Model { up: V3::Z, ..Default::default() };
        Builder { points: Vec::new(), model, known: HashMap::new(), too_large: false }
    }
}

impl Builder {
    pub fn material(&mut self, material: Material) -> u32 {
        // There are only so many colours that can be told from each other.
        let last = self.model.materials.len() as u32;
        if material.cover.is_none() {
            if let Some(n) = self.known.get(&material.color) {
                return *n;
            }
            if last >= u16::MAX as u32 {
                return last - 1;
            }
            self.known.insert(material.color, last);
        }
        self.model.materials.push(material);
        last
    }

    pub fn color(&mut self, color: Color) -> u32 {
        self.material(Material::new(color))
    }

    pub fn unit(&mut self, millimetres: f64) {
        self.model.unit = Some(millimetres);
    }

    pub fn up(&mut self, up: V3) {
        self.model.up = up;
    }

    /// The model has been made of exact surfaces, except for so many of them.
    pub fn exact(&mut self, lost: usize) {
        (self.model.exact, self.model.lost) = (true, lost);
    }

    /// The model is a drawing with so many parts, some of them unknown.
    pub fn drawing(&mut self, objects: usize, lost: usize) {
        (self.model.objects, self.model.lost) = (objects, lost);
    }

    /// Lines of a drawing, one after another.
    /// How many points there are until now.
    pub fn count(&self) -> usize {
        self.points.len()
    }

    pub fn line(&mut self, points: impl Iterator<Item = V3>, ink: Ink) {
        if self.points.len() > MOST * 3 {
            self.too_large = true;
            return;
        }
        let first = self.points.len() as u32;
        self.points.extend(points);
        let m = &mut self.model;
        m.lines.extend((first + 1..self.points.len() as u32).map(|i| [i - 1, i]));
        m.inks.resize(m.lines.len(), ink);
    }

    /// A filled place of a drawing with the closed lines around it.
    pub fn area<R: Iterator<Item = V3>>(&mut self, rings: impl Iterator<Item = R>, ink: Ink, letters: bool) {
        if self.points.len() > MOST * 3 {
            self.too_large = true;
            return;
        }
        let first = self.points.len();
        let mut ends = Vec::new();
        for ring in rings {
            self.points.extend(ring);
            ends.push((self.points.len() - first) as u32);
        }
        if self.points.len() > first {
            self.model.areas.push(Area { first: first as u32, ends, ink, letters, low: [0.0; 3], high: [0.0; 3] });
        }
    }

    /// The space of everything until now.
    pub fn space(&self) -> Space {
        Space::of(self.points.iter().copied().filter(|p| p.is_finite()))
    }

    /// Puts a part in its place. What has no material gets `usual`.
    pub fn add(&mut self, piece: &Piece, place: &Frame, usual: u32) {
        let m = &mut self.model;
        if m.triangles.len() + piece.triangles.len() > MOST || self.points.len() + piece.points.len() > MOST * 3 {
            self.too_large = true;
            return;
        }
        let first = self.points.len() as u32;
        let count = piece.points.len() as u32;
        self.points.extend(piece.points.iter().map(|p| place.point(*p)));
        let mirrored = place.volume() < 0.0;
        let has_normals = piece.normals.len() == piece.triangles.len();
        let has_places = piece.places.len() == piece.triangles.len();
        // Directions are turned in such a way that they stay square to the faces.
        let straight = place.is_here();
        let turn = |n: u32| {
            let n = V3::from(unpack(n));
            let sign = if mirrored { -1.0 } else { 1.0 };
            let across = [place.y.cross(place.z), place.z.cross(place.x), place.x.cross(place.y)];
            pack((across[0] * n.x + across[1] * n.y + across[2] * n.z) * sign)
        };
        if !m.places.is_empty() || has_places {
            m.places.resize(m.triangles.len(), Default::default());
        }
        for (i, t) in piece.triangles.iter().enumerate() {
            if t.iter().any(|p| *p >= count) || t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
                continue;
            }
            let order = |v: [u32; 3]| if mirrored { [v[0], v[2], v[1]] } else { v };
            m.triangles.push(order(*t).map(|p| p + first));
            m.normals.push(match has_normals {
                true if straight || piece.normals[i] == NONE => piece.normals[i],
                true => order(piece.normals[i]).map(turn),
                false => NONE,
            });
            if has_places {
                let [a, b, c] = piece.places[i];
                m.places.push(if mirrored { [a, c, b] } else { [a, b, c] });
            }
            m.used.push(piece.materials.get(i).or(piece.materials.last()).copied().unwrap_or(usual) as u16);
        }
        if !m.tints.is_empty() || !piece.tints.is_empty() {
            m.tints.resize(first as usize, [255; 3]);
            m.tints.extend(piece.tints.iter().take(count as usize));
            m.tints.resize(self.points.len(), [255; 3]);
        }
        let lines = piece.lines.iter().filter(|l| l[0] < count && l[1] < count && l[0] != l[1]);
        m.lines.extend(lines.map(|l| l.map(|p| p + first)));
        if piece.triangles.is_empty() && piece.lines.is_empty() {
            m.dots.extend(first..first + count);
        }
    }

    pub fn is_empty(&self) -> bool {
        let m = &self.model;
        m.triangles.is_empty() && m.lines.is_empty() && m.dots.is_empty() && m.areas.is_empty()
    }

    pub fn finish(mut self) -> Result<Model, Trouble> {
        if self.is_empty() {
            return Err(if self.too_large { Trouble::TooLarge } else { Trouble::Empty });
        }
        let mut m = self.model;
        if m.materials.is_empty() {
            m.materials.push(Material::new(PLAIN));
        }
        let last = m.materials.len() as u16 - 1;
        m.used.iter_mut().for_each(|u| *u = (*u).min(last));
        // A place that is no number would spoil everything else, and so would one
        // that is too far away for short numbers.
        for p in &mut self.points {
            if !(p.x.abs().max(p.y.abs()).max(p.z.abs()) < 1e18 && p.is_finite()) {
                *p = V3::ZERO;
            }
        }
        let mut space = Space::default();
        m.triangles.iter().flatten().chain(m.lines.iter().flatten()).chain(&m.dots).for_each(|p| space.add(self.points[*p as usize]));
        let ends = |a: &Area| a.first as usize..a.first as usize + a.ends.last().map_or(0, |e| *e as usize);
        let spaces: Vec<Space> = m.areas.iter().map(|a| Space::of(self.points[ends(a)].iter().copied())).collect();
        spaces.iter().for_each(|s| [s.min, s.max].into_iter().for_each(|p| space.add(p)));
        let middle = space.middle();
        m.size = space.size();
        for (area, s) in m.areas.iter_mut().zip(spaces) {
            (area.low, area.high) = ((s.min - middle).f32(), (s.max - middle).f32());
        }
        if m.objects > 0 {
            m.flat = sheet(&m, &self.points);
        }
        m.points = self.points.iter().map(|p| (*p - middle).f32()).collect();
        drop(self.points);
        if !m.places.is_empty() {
            m.places.resize(m.triangles.len(), Default::default());
        }
        smooth(&mut m);
        Ok(m)
    }
}

/// The side of a drawing that has no depth. Some parts may lie higher than the
/// others, as long as they are not connected.
fn sheet(m: &Model, points: &[V3]) -> Option<Side> {
    let least = m.size.len() * 1e-4;
    let is_even = |of: fn(V3) -> f64| {
        let steep = |a: u32, b: u32| (of(points[a as usize]) - of(points[b as usize])).abs() > least;
        let lines = m.lines.iter().filter(|l| steep(l[0], l[1])).count();
        let faces = m.triangles.iter().any(|t| steep(t[0], t[1]) || steep(t[0], t[2]));
        let areas = m.areas.iter().filter(|a| of(V3::from(a.high)) - of(V3::from(a.low)) > least).count();
        !faces && (lines + areas) * 50 <= m.lines.len() + m.areas.len()
    };
    let sides: [(fn(V3) -> f64, Side); 3] = [(|p| p.z, Side::Top), (|p| p.y, Side::Front), (|p| p.x, Side::Right)];
    sides.into_iter().find(|s| is_even(s.0)).map(|s| s.1)
}

/// Runs a function for ranges of numbers on all processors.
pub fn share<T: Send>(count: usize, work: impl Fn(std::ops::Range<usize>) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = if count < 20_000 { 1 } else { threads };
    let part = count.div_ceil(threads).max(1);
    if threads == 1 {
        return vec![work(0..count)];
    }
    std::thread::scope(|s| {
        let work = &work;
        let parts: Vec<_> = (0..threads).map(|i| (i * part).min(count)..((i + 1) * part).min(count)).collect();
        let running: Vec<_> = parts.into_iter().map(|r| s.spawn(move || work(r))).collect();
        running.into_iter().map(|r| r.join().expect("no part may fail")).collect()
    })
}

/// Finds the directions of the corners that have none: neighbours that lie
/// nearly in the same plane look like one curved surface.
fn smooth(m: &mut Model) {
    if !m.normals.contains(&NONE) {
        return;
    }
    // Points at the same place are one, whatever their numbers are.
    let mut same: HashMap<[u32; 3], u32, Quick> = HashMap::with_capacity_and_hasher(m.points.len() / 4, Quick);
    let one: Vec<u32> = m
        .points
        .iter()
        .enumerate()
        .map(|(i, p)| *same.entry(p.map(|v| (v + 0.0).to_bits())).or_insert(i as u32))
        .collect();
    drop(same);
    // The triangles around every point.
    let mut starts = vec![0u32; m.points.len() + 1];
    let wanted: Vec<bool> = m.normals.iter().map(|n| *n == NONE).collect();
    let mine = |i: usize| m.triangles[i].map(|p| one[p as usize] as usize);
    for i in (0..m.triangles.len()).filter(|i| wanted[*i]) {
        mine(i).iter().for_each(|p| starts[p + 1] += 1);
    }
    for i in 1..starts.len() {
        starts[i] += starts[i - 1];
    }
    let mut next = starts.clone();
    let mut around = vec![0u32; starts[starts.len() - 1] as usize];
    for i in (0..m.triangles.len()).filter(|i| wanted[*i]) {
        for p in mine(i) {
            around[next[p] as usize] = i as u32;
            next[p] += 1;
        }
    }
    let flat = |i: usize| {
        let [a, b, c] = m.triangles[i].map(|p| V3::from(m.points[p as usize]));
        (b - a).cross(c - a)
    };
    let parts = share(m.triangles.len(), |range| {
        let mut out = Vec::with_capacity(range.len());
        for i in range {
            if !wanted[i] {
                out.push(m.normals[i]);
                continue;
            }
            let own = flat(i);
            let Some(unit) = own.unit() else {
                out.push([pack(V3::Z); 3]);
                continue;
            };
            out.push(mine(i).map(|p| {
                let near = &around[starts[p] as usize..starts[p + 1] as usize];
                // Points with very many neighbours are the middles of flat fans.
                if near.len() > 200 {
                    return pack(unit);
                }
                let mut sum = V3::ZERO;
                for n in near {
                    let other = flat(*n as usize);
                    let len = other.len();
                    let turn = other.dot(unit);
                    // Some files do not care about which side is the front.
                    if turn.abs() > CREASE * len {
                        sum = sum + if turn < 0.0 { -other } else { other };
                    }
                }
                pack(sum.or(unit))
            }));
        }
        out
    });
    m.normals = parts.concat();
}

/// The lines where the faces of a mesh meet at an angle, and its borders.
pub fn creases(m: &Model) -> Vec<[u32; 2]> {
    let mut same: HashMap<[u32; 3], u32, Quick> = HashMap::with_capacity_and_hasher(m.points.len() / 4, Quick);
    let one: Vec<u32> =
        m.points.iter().enumerate().map(|(i, p)| *same.entry(p.map(|v| (v + 0.0).to_bits())).or_insert(i as u32)).collect();
    drop(same);
    let mut sides: Vec<(u32, u32, u32)> = Vec::with_capacity(m.triangles.len() * 3);
    for (i, t) in m.triangles.iter().enumerate() {
        let t = t.map(|p| one[p as usize]);
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            if a != b {
                sides.push((a.min(b), a.max(b), i as u32));
            }
        }
    }
    sides.sort_unstable();
    let flat = |i: u32| {
        let [a, b, c] = m.triangles[i as usize].map(|p| V3::from(m.points[p as usize]));
        (b - a).cross(c - a).unit()
    };
    let mut out = Vec::new();
    for group in sides.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
        let sharp = match group {
            [one, two] => match (flat(one.2), flat(two.2)) {
                (Some(a), Some(b)) => a.dot(b).abs() < CREASE,
                _ => false,
            },
            _ => true,
        };
        if sharp {
            out.push([group[0].0, group[0].1]);
        }
    }
    out
}

/// A simple and quick way to mix the bits of numbers.
#[derive(Clone, Copy, Default)]
pub struct Quick;

pub struct Mixer(u64);

impl std::hash::BuildHasher for Quick {
    type Hasher = Mixer;
    fn build_hasher(&self) -> Mixer {
        Mixer(0)
    }
}

impl std::hash::Hasher for Mixer {
    fn write(&mut self, bytes: &[u8]) {
        for part in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..part.len()].copy_from_slice(part);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(26) ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }

    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}

/// Cuts a face with any number of corners into triangles.
pub fn cut(corners: &[V3]) -> Vec<[u32; 3]> {
    let n = corners.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![[0, 1, 2]];
    }
    // The plane that fits best.
    let normal = (0..n).fold(V3::ZERO, |s, i| s + (corners[i] - corners[0]).cross(corners[(i + 1) % n] - corners[0]));
    let Some(normal) = normal.unit() else {
        return (1..n as u32 - 1).map(|i| [0, i, i + 1]).collect();
    };
    let x = normal.side();
    let y = normal.cross(x);
    let flat: Vec<(f64, f64)> = corners.iter().map(|p| ((*p - corners[0]).dot(x), (*p - corners[0]).dot(y))).collect();
    let turn = |a: usize, b: usize, c: usize| {
        let (a, b, c) = (flat[a], flat[b], flat[c]);
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    };
    if (0..n).all(|i| turn(i, (i + 1) % n, (i + 2) % n) >= 0.0) {
        return (1..n as u32 - 1).map(|i| [0, i, i + 1]).collect();
    }
    // One ear after another is cut off.
    let mut left: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n - 2);
    while left.len() > 3 {
        let k = left.len();
        let ear = (0..k).find(|i| {
            let (a, b, c) = (left[(i + k - 1) % k], left[*i], left[(i + 1) % k]);
            let inside = |p: usize| turn(a, b, p) >= 0.0 && turn(b, c, p) >= 0.0 && turn(c, a, p) >= 0.0;
            turn(a, b, c) > 0.0 && !left.iter().any(|p| ![a, b, c].contains(p) && inside(*p))
        });
        // A face that crosses itself has none.
        let i = ear.unwrap_or(0);
        out.push([left[(i + k - 1) % k], left[i], left[(i + 1) % k]].map(|p| p as u32));
        left.remove(i);
    }
    out.push([left[0], left[1], left[2]].map(|p| p as u32));
    out
}

/// From numbers between 0 and 1.
pub fn shade(c: [f64; 3]) -> Color {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// The same for light that is measured, not seen.
pub fn from_light(c: [f64; 3]) -> Color {
    shade(c.map(|v| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
    }))
}

/// A few simple bodies that some formats know.
pub mod body {
    use super::*;
    use std::f64::consts::TAU;

    const STEPS: usize = 32;

    pub fn block(x: f64, y: f64, z: f64) -> Piece {
        let (x, y, z) = (x / 2.0, y / 2.0, z / 2.0);
        let points = (0..8).map(|i| {
            let sign = |bit: usize| if i >> bit & 1 == 1 { 1.0 } else { -1.0 };
            v3(x * sign(0), y * sign(1), z * sign(2))
        });
        let sides = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let triangles = sides.iter().flat_map(|[a, b, c, d]| [[*a, *b, *c], [*a, *c, *d]]).collect();
        Piece { points: points.collect(), triangles, ..Default::default() }
    }

    /// Turns a line of (radius, height) around the axis Y.
    pub fn lathe(line: &[(f64, f64)]) -> Piece {
        let mut piece = Piece::default();
        for (r, y) in line {
            piece.points.extend((0..STEPS).map(|i| {
                let (sin, cos) = (i as f64 / STEPS as f64 * TAU).sin_cos();
                v3(r * sin, *y, r * cos)
            }));
        }
        for row in 1..line.len() {
            for i in 0..STEPS {
                let at = |row: usize, i: usize| (row * STEPS + i % STEPS) as u32;
                let (a, b, c, d) = (at(row - 1, i), at(row - 1, i + 1), at(row, i + 1), at(row, i));
                // At the axis there is only a point.
                if line[row - 1].0 > 0.0 {
                    piece.triangles.push([a, b, c]);
                }
                if line[row].0 > 0.0 {
                    piece.triangles.push([a, c, d]);
                }
            }
        }
        piece
    }

    pub fn ball(r: f64) -> Piece {
        let half = STEPS / 2;
        let line: Vec<_> = (0..=half)
            .map(|i| {
                let a = i as f64 / half as f64 * TAU / 2.0;
                (if i == 0 || i == half { 0.0 } else { r * a.sin() }, -r * a.cos())
            })
            .collect();
        lathe(&line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_in_four_bytes() {
        for n in [V3::X, -V3::X, V3::Y, -V3::Y, V3::Z, -V3::Z, v3(1.0, -2.0, -3.0), v3(-0.3, 0.2, 0.9)] {
            assert!(V3::from(unpack(pack(n))).far(n.unit().unwrap()) < 1e-3, "{n:?}");
        }
    }

    #[test]
    fn a_block_has_edges_and_a_ball_has_none() {
        let build = |piece: Piece| {
            let mut b = Builder::default();
            b.add(&piece, &Frame::moved(v3(100.0, 0.0, 0.0)), 0);
            b.finish().unwrap()
        };
        let block = build(body::block(2.0, 4.0, 6.0));
        assert_eq!((block.triangles.len(), block.size), (12, v3(2.0, 4.0, 6.0)));
        assert_eq!(creases(&block).len(), 12);
        // Every corner looks straight out of its own side.
        for (t, n) in block.triangles.iter().zip(&block.normals) {
            let [a, b, c] = t.map(|p| V3::from(block.points[p as usize]));
            let flat = (b - a).cross(c - a).unit().unwrap();
            assert!(n.iter().all(|n| V3::from(unpack(*n)).far(flat) < 1e-3) && flat.dot(a) > 0.0);
        }
        let ball = build(body::ball(5.0));
        assert!(creases(&ball).is_empty());
        for (t, n) in ball.triangles.iter().zip(&ball.normals) {
            let out = |i: usize| V3::from(ball.points[t[i] as usize]).unit().unwrap();
            assert!((0..3).all(|i| V3::from(unpack(n[i])).far(out(i)) < 0.05));
        }
    }

    #[test]
    fn faces_are_cut() {
        let area = |points: &[V3]| -> f64 {
            let part = |t: &[u32; 3]| {
                let [a, b, c] = t.map(|i| points[i as usize]);
                (b - a).cross(c - a).z / 2.0
            };
            let parts: Vec<f64> = cut(points).iter().map(part).collect();
            assert!(parts.len() == points.len() - 2 && parts.iter().all(|a| *a > 0.0));
            parts.iter().sum()
        };
        let line = |p: &[(f64, f64)]| p.iter().map(|(x, y)| v3(*x, *y, 1.0)).collect::<Vec<_>>();
        assert_eq!(area(&line(&[(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 2.0)])), 4.0);
        // The letter L, and an arrow.
        assert_eq!(area(&line(&[(0.0, 0.0), (3.0, 0.0), (3.0, 1.0), (1.0, 1.0), (1.0, 3.0), (0.0, 3.0)])), 5.0);
        assert_eq!(area(&line(&[(0.0, 0.0), (2.0, 1.0), (4.0, 0.0), (2.0, 4.0)])), 6.0);
    }

    #[test]
    fn mirrored_parts_keep_their_front() {
        let mut b = Builder::default();
        b.add(&body::block(1.0, 1.0, 1.0), &Frame::scaled(-1.0, 2.0, 1.0), 0);
        let m = b.finish().unwrap();
        for t in &m.triangles {
            let [a, b, c] = t.map(|p| V3::from(m.points[p as usize]));
            assert!((b - a).cross(c - a).dot(a) > 0.0);
        }
    }

    #[test]
    fn nothing_is_nothing() {
        assert!(matches!(Builder::default().finish(), Err(Trouble::Empty)));
    }
}
