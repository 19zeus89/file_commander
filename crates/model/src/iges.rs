//! IGES: an old format with curves and surfaces in lines of 80 signs.

use crate::brep::{bodies, parallel, Edge, Order, Shape, Side};
use crate::geom::{v3, Frame, V3};
use crate::mesh::{shade, Builder, Color, Piece, PLAIN};
use crate::nurbs;
use crate::surface::{Curve, Detail, Free, Surface};
use crate::words::number;
use crate::{Env, Trouble};
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::sync::Arc;

/// An entry of the directory.
#[derive(Clone, Copy, Debug)]
struct Entry {
    kind: u32,
    form: i64,
    first: usize,
    count: usize,
    placement: usize,
    color: i64,
    hidden: bool,
    /// Only a part of something else.
    inner: bool,
}

struct File<'a> {
    /// By their numbers, which are the odd ones.
    entries: HashMap<usize, Entry>,
    order: Vec<usize>,
    lines: Vec<&'a [u8]>,
    between: u8,
    end: u8,
}

/// Cuts a text into values. What is no number becomes "not a number".
fn values(text: &[u8], between: u8, end: u8) -> Vec<f64> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        while text.get(at).is_some_and(|b| *b == b' ') {
            at += 1;
        }
        let start = at;
        while text.get(at).is_some_and(|b| *b != between && *b != end && *b != b'H') {
            at += 1;
        }
        let word = text[start..at].trim_ascii();
        if text.get(at) == Some(&b'H') {
            // So many signs follow, whatever they are.
            let count = number(word).unwrap_or(0.0) as usize;
            at = (at + 1).saturating_add(count).min(text.len());
            while text.get(at).is_some_and(|b| *b != between && *b != end) {
                at += 1;
            }
            out.push(f64::NAN);
        } else if word.is_empty() {
            out.push(0.0);
        } else {
            let value = number(word).or_else(|| {
                let word: Vec<u8> = word.iter().map(|b| if matches!(b, b'D' | b'd') { b'E' } else { *b }).collect();
                number(&word)
            });
            out.push(value.unwrap_or(f64::NAN));
        }
        if text.get(at).is_none_or(|b| *b == end) {
            break;
        }
        at += 1;
    }
    out
}

impl<'a> File<'a> {
    fn new(data: &'a [u8]) -> Result<(File<'a>, f64), Trouble> {
        let mut lines: Vec<&[u8]> = data.split(|b| *b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect();
        if lines[0].len() > 500 {
            // Without ends of lines.
            lines = data.chunks(80).collect();
        }
        let of = |c: u8| lines.iter().filter(move |l| l.get(72) == Some(&c)).copied();
        if of(b'C').next().is_some() {
            return Err(Trouble::Unsupported);
        }
        let global: Vec<u8> = of(b'G').flat_map(|l| l[..72].iter().copied()).collect();
        // The first values tell how the others are divided.
        let (mut between, mut end) = (b',', b';');
        let mut rest = &global[..];
        if rest.starts_with(b"1H") && rest.len() > 4 {
            between = rest[2];
            rest = &rest[4..];
        } else {
            rest = rest.get(1..).unwrap_or_default();
        }
        if rest.starts_with(b"1H") && rest.len() > 4 {
            end = rest[2];
            rest = &rest[4..];
        } else {
            rest = rest.get(1..).unwrap_or_default();
        }
        let global = values(rest, between, end);
        let scale = global.get(10).copied().filter(|s| *s > 0.0).unwrap_or(1.0);
        let unit = match global.get(11).copied().unwrap_or(2.0) as i64 {
            1 => 25.4,
            4 => 304.8,
            5 => 1_609_344.0,
            6 => 1000.0,
            7 => 1e6,
            8 => 0.0254,
            9 => 0.001,
            10 => 10.0,
            11 => 0.000_025_4,
            _ => 1.0,
        };
        let directory: Vec<&[u8]> = of(b'D').collect();
        let mut entries = HashMap::new();
        let mut order = Vec::new();
        for (n, pair) in directory.chunks_exact(2).enumerate() {
            let field = |line: usize, i: usize| -> i64 {
                let word = pair[line].get(i * 8..i * 8 + 8).unwrap_or_default().trim_ascii();
                number(word).unwrap_or(0.0) as i64
            };
            // Eight digits, where spaces mean zeros.
            let status: Vec<u8> = pair[0][64..72].iter().map(|b| if *b == b' ' { b'0' } else { *b }).collect();
            let entry = Entry {
                kind: field(0, 0) as u32,
                form: field(1, 4),
                first: field(0, 1).max(1) as usize - 1,
                count: field(1, 3).max(1) as usize,
                placement: field(0, 6).max(0) as usize,
                color: field(1, 2),
                hidden: &status[..2] == b"01",
                inner: matches!(&status[2..4], b"01" | b"03") || &status[4..6] == b"02",
            };
            entries.insert(n * 2 + 1, entry);
            order.push(n * 2 + 1);
        }
        let lines: Vec<&[u8]> = of(b'P').collect();
        if entries.is_empty() || lines.is_empty() {
            return Err(Trouble::Damaged);
        }
        Ok((File { entries, order, lines, between, end }, unit / scale))
    }

    fn get(&self, id: usize) -> Option<(Entry, Vec<f64>)> {
        let e = *self.entries.get(&id)?;
        let lines = self.lines.get(e.first..e.first.checked_add(e.count)?.min(self.lines.len()))?;
        let text: Vec<u8> = lines.iter().flat_map(|l| l[..64].iter().copied()).collect();
        let mut v = values(&text, self.between, self.end);
        // The kind of the entry comes first again.
        (v.first() == Some(&(e.kind as f64))).then(|| v.remove(0))?;
        Some((e, v))
    }

    fn placement(&self, id: usize, depth: usize) -> Option<Frame> {
        if id == 0 {
            return Some(Frame::HERE);
        }
        let (e, m) = self.get(id).filter(|(e, m)| e.kind == 124 && m.len() >= 12 && depth < 10)?;
        let own = Frame { x: v3(m[0], m[4], m[8]), y: v3(m[1], m[5], m[9]), z: v3(m[2], m[6], m[10]), o: v3(m[3], m[7], m[11]) };
        Some(self.placement(e.placement, depth + 1)?.then(&own))
    }

    fn color(&self, e: &Entry) -> Option<Color> {
        match e.color {
            1 => Some([0, 0, 0]),
            2 => Some([255, 0, 0]),
            3 => Some([0, 255, 0]),
            4 => Some([0, 0, 255]),
            5 => Some([255, 255, 0]),
            6 => Some([255, 0, 255]),
            7 => Some([0, 255, 255]),
            8 => Some([255, 255, 255]),
            c if c < 0 => {
                let (_, v) = self.get(-c as usize).filter(|(e, v)| e.kind == 314 && v.len() >= 3)?;
                Some(shade([v[0] / 100.0, v[1] / 100.0, v[2] / 100.0]))
            }
            _ => None,
        }
    }

    /// Curves that follow each other, each with a part of its parameter.
    fn curves(&self, id: usize, depth: usize) -> Option<Vec<(Curve, f64, f64)>> {
        let (e, v) = self.get(id).filter(|_| depth < 10)?;
        let place = self.placement(e.placement, 0)?;
        let at = |i: usize| v.get(i).copied().filter(|n| n.is_finite());
        if e.kind == 102 {
            let mut out = Vec::new();
            for i in 1..=at(0)? as usize {
                for (c, a, b) in self.curves(at(i)? as usize, depth + 1)? {
                    out.push((c.shaped(&place), a, b));
                }
            }
            return Some(out);
        }
        let point = |i: usize| Some(v3(at(i)?, at(i + 1)?, at(i + 2)?));
        let (c, a, b) = match e.kind {
            100 => {
                let o = v3(at(1)?, at(2)?, at(0)?);
                let (from, to) = (v3(at(3)?, at(4)?, o.z) - o, v3(at(5)?, at(6)?, o.z) - o);
                let start = from.y.atan2(from.x);
                let turn = (to.y.atan2(to.x) - start).rem_euclid(TAU);
                let r = from.len();
                (Curve::Circle(Frame::moved(o), r, r), start, start + if turn < 1e-9 { TAU } else { turn })
            }
            104 => {
                let (from, to) = (v3(at(7)?, at(8)?, at(6)?), v3(at(9)?, at(10)?, at(6)?));
                conic([at(0)?, at(1)?, at(2)?, at(3)?, at(4)?, at(5)?], from, to)?
            }
            106 => {
                let count = at(1)? as usize;
                let (first, step) = match at(0)? as i64 {
                    1 => (3, 2),
                    2 => (2, 3),
                    _ => (2, 6),
                };
                // Only these are lines, the others are points and signs.
                if !matches!(e.form, 11..=13 | 20 | 21 | 31..=38 | 40 | 63) {
                    return None;
                }
                let mut points: Vec<V3> = (0..count)
                    .map(|i| {
                        let i = first + i * step;
                        Some(v3(at(i)?, at(i + 1)?, if step == 2 { at(2)? } else { at(i + 2)? }))
                    })
                    .collect::<Option<_>>()?;
                points.dedup();
                let last = points.len().checked_sub(1).filter(|n| *n > 0)? as f64;
                (Curve::Chain(points), 0.0, last)
            }
            110 => (Curve::Line(point(0)?, point(3)? - point(0)?), 0.0, 1.0),
            112 => {
                let n = at(3)? as usize;
                let marks: Vec<f64> = (0..=n).map(|i| at(4 + i)).collect::<Option<_>>()?;
                let mut points = Vec::new();
                for i in 0..n {
                    let first = 5 + n + i * 12;
                    let part = |k: usize| Some(v3(at(first + k)?, at(first + 4 + k)?, at(first + 8 + k)?));
                    let own = bezier([part(0)?, part(1)?, part(2)?, part(3)?], marks[i + 1] - marks[i]);
                    points.extend(&own[(i > 0) as usize..]);
                }
                let c = nurbs::Curve::new(3, bezier_knots(&marks), &points, None)?;
                (Curve::Nurbs(c), marks[0], marks[n])
            }
            126 => {
                let (k, degree) = (at(0)? as usize, at(1)? as usize);
                let list = |from: usize, count: usize| v.get(from..from.checked_add(count)?).map(<[f64]>::to_vec);
                let knots = list(6, k + degree + 2)?;
                let weights = list(8 + k + degree, k + 1)?;
                let first = 9 + 2 * k + degree;
                let points: Vec<V3> = (0..=k).map(|i| point(first + i * 3)).collect::<Option<_>>()?;
                let c = nurbs::Curve::new(degree, knots, &points, Some(&weights))?;
                let (low, high) = c.domain();
                let from = first + 3 * (k + 1);
                let (a, b) = (at(from).unwrap_or(low).max(low), at(from + 1).unwrap_or(high).min(high));
                let (a, b) = if a < b { (a, b) } else { (low, high) };
                (Curve::Nurbs(c), a, b)
            }
            _ => return None,
        };
        Some(vec![(c.shaped(&place), a, b)])
    }

    fn curve(&self, id: usize) -> Option<Curve> {
        let mut parts: Vec<Curve> = self
            .curves(id, 0)?
            .into_iter()
            .map(|(c, a, b)| if c.domain() == Some((a, b)) { c } else { Curve::Part(Box::new(c), a, b) })
            .collect();
        if parts.len() == 1 { parts.pop() } else { (!parts.is_empty()).then_some(Curve::Joined(parts)) }
    }

    /// A point or a direction that is an entry of its own.
    fn vector(&self, id: usize) -> Option<V3> {
        let (e, v) = self.get(id).filter(|(_, v)| v.len() >= 3)?;
        let (p, place) = (v3(v[0], v[1], v[2]), self.placement(e.placement, 0)?);
        Some(if e.kind == 123 { place.turn(p) } else { place.point(p) })
    }

    /// A surface, and how its own parameters are changed into ours.
    fn surface(&self, id: usize, depth: usize) -> Option<(Surface, Change)> {
        let (e, v) = self.get(id).filter(|_| depth < 5)?;
        let place = self.placement(e.placement, 0)?;
        let at = |i: usize| v.get(i).copied().filter(|n| n.is_finite());
        let id = |i: usize| Some(at(i)?.max(0.0) as usize);
        let frame = |axis: usize, first: usize| {
            let first = at(first).filter(|d| *d > 0.0).and_then(|d| self.vector(d as usize));
            let f = Frame::new(self.vector(id(0)?)?, Some(self.vector(id(axis)?)?), first);
            Some(place.then(&f))
        };
        let free = |s: nurbs::Surface| Surface::Nurbs(Box::new(Free::new(s)));
        Some(match e.kind {
            108 => {
                let n = v3(at(0)?, at(1)?, at(2)?);
                let o = n * (at(3)? / n.dot(n).max(1e-300));
                (Surface::Plane(place.then(&Frame::new(o, Some(n), None))), Change::Unknown)
            }
            114 => {
                let (m, n) = (at(2)? as usize, at(3)? as usize);
                let marks = |from: usize, n: usize| (from..=from + n).map(at).collect::<Option<Vec<f64>>>();
                let (us, vs) = (marks(4, m)?, marks(5 + m, n)?);
                let mut rows = vec![vec![V3::ZERO; 3 * n + 1]; 3 * m + 1];
                for i in 0..m {
                    for j in 0..n {
                        let first = 6 + m + n + (i * (n + 1) + j) * 48;
                        let part = |k: usize| Some(place.turn(v3(at(first + k)?, at(first + 16 + k)?, at(first + 32 + k)?)));
                        let mut lines = [[V3::ZERO; 4]; 4];
                        for (k, line) in lines.iter_mut().enumerate() {
                            *line = bezier([part(k * 4)?, part(k * 4 + 1)?, part(k * 4 + 2)?, part(k * 4 + 3)?], us[i + 1] - us[i]);
                        }
                        for a in 0..4 {
                            let own = bezier([lines[0][a], lines[1][a], lines[2][a], lines[3][a]], vs[j + 1] - vs[j]);
                            (0..4).for_each(|b| rows[3 * i + a][3 * j + b] = own[b] + place.o);
                        }
                    }
                }
                (free(nurbs::Surface::new((3, 3), (bezier_knots(&us), bezier_knots(&vs)), &rows, None)?), Change::None)
            }
            118 => {
                // Straight lines between two curves.
                let (a, b) = (self.curve(id(0)?)?, self.curve(id(1)?)?);
                let ends = |c: &Curve| c.domain();
                let ((a0, a1), (b0, b1)) = (ends(&a)?, ends(&b)?);
                let (b0, b1) = if at(2)? == 1.0 { (b1, b0) } else { (b0, b1) };
                const PARTS: usize = 96;
                let rows: Vec<Vec<V3>> = (0..=PARTS)
                    .map(|i| i as f64 / PARTS as f64)
                    .map(|t| vec![a.at(a0 + (a1 - a0) * t)[0], b.at(b0 + (b1 - b0) * t)[0]])
                    .map(|r| r.into_iter().map(|p| place.point(p)).collect())
                    .collect();
                let mut knots: Vec<f64> = (0..=PARTS).map(|i| i as f64 / PARTS as f64).collect();
                knots.insert(0, 0.0);
                knots.push(1.0);
                (free(nurbs::Surface::new((1, 1), (knots, vec![0.0, 0.0, 1.0, 1.0]), &rows, None)?), Change::None)
            }
            120 => {
                let Curve::Line(o, d) = self.curves(id(0)?, 0)?.pop()?.0 else { return None };
                let c = self.curve(id(1)?)?.shaped(&place);
                let f = Frame::new(place.point(o), Some(place.turn(d)), None);
                (Surface::Revolution(c, f), Change::Swapped)
            }
            122 => {
                let c = self.curve(id(0)?)?;
                let (a, _) = c.domain()?;
                let d = v3(at(1)?, at(2)?, at(3)?) - c.at(a)[0];
                let c = c.shaped(&place);
                let domain = c.domain()?;
                (Surface::Extrusion(c, place.turn(d)), Change::First(domain))
            }
            128 => {
                let (k1, k2, m1, m2) = (at(0)? as usize, at(1)? as usize, at(2)? as usize, at(3)? as usize);
                if k1.max(k2) > 100_000 || m1.max(m2) > 100 {
                    return None;
                }
                let list = |from: usize, count: usize| v.get(from..from + count).map(<[f64]>::to_vec);
                let (n1, n2) = (k1 + m1 + 2, k2 + m2 + 2);
                let knots = (list(9, n1)?, list(9 + n1, n2)?);
                let (weights, points) = (9 + n1 + n2, 9 + n1 + n2 + (k1 + 1) * (k2 + 1));
                let mut rows = vec![Vec::with_capacity(k2 + 1); k1 + 1];
                let mut heavy = vec![Vec::with_capacity(k2 + 1); k1 + 1];
                for j in 0..=k2 {
                    for i in 0..=k1 {
                        let n = j * (k1 + 1) + i;
                        rows[i].push(place.point(v3(at(points + n * 3)?, at(points + n * 3 + 1)?, at(points + n * 3 + 2)?)));
                        heavy[i].push(at(weights + n)?);
                    }
                }
                (free(nurbs::Surface::new((m1, m2), knots, &rows, Some(&heavy))?), Change::None)
            }
            140 => {
                let (s, change) = self.surface(id(4)?, depth + 1)?;
                (Surface::Offset(Box::new(s), at(3)?), change)
            }
            190 => (Surface::Plane(frame(1, 2)?), Change::Unknown),
            192 => (Surface::Cylinder(frame(1, 3)?, at(2)?), Change::Unknown),
            194 => (Surface::Cone(frame(1, 4)?, at(2)?, at(3)?.to_radians().tan()), Change::Unknown),
            196 => {
                let axis = at(2).filter(|d| *d > 0.0).and_then(|d| self.vector(d as usize));
                (Surface::Sphere(place.then(&Frame::new(self.vector(id(0)?)?, axis, None)), at(1)?), Change::Unknown)
            }
            198 => (Surface::Torus(frame(1, 4)?, at(2)?, at(3)?), Change::Unknown),
            _ => return None,
        })
    }

    fn sides(&self, curve: usize) -> Option<Vec<Side>> {
        let parts = self.curves(curve, 0)?;
        // The parts of a line have the numbers of their own.
        let id = |i: usize| (curve as u64) << 20 | i as u64;
        let mut sides: Vec<Side> = parts.into_iter().enumerate().map(|(i, (c, a, b))| (Arc::new(Edge::part(c, a, b)), id(i), true)).collect();
        chain(&mut sides);
        Some(sides)
    }

    /// A curve that is drawn on a surface, as points in space.
    fn border(&self, id: usize, surface: &Surface, change: &Change) -> Option<Vec<Side>> {
        let (e, v) = self.get(id)?;
        if e.kind != 142 {
            return self.sides(id);
        }
        let at = |i: usize| v.get(i).copied().filter(|n| *n > 0.0).map(|n| n as usize);
        if let Some(sides) = at(3).and_then(|c| self.sides(c)) {
            return Some(sides);
        }
        // Only on the map of the surface.
        let mut points: Vec<V3> = Vec::new();
        for (c, a, b) in self.curves(at(2)?, 0)? {
            let count = if let Curve::Line(..) = c { 16 } else { 64 };
            for i in 0..=count {
                let p = c.at(a + (b - a) * i as f64 / count as f64)[0];
                let (x, y) = change.of(p.x, p.y)?;
                points.push(surface.point(x, y));
            }
        }
        points.dedup();
        let last = points.len().checked_sub(1).filter(|n| *n > 0)? as f64;
        Some(vec![(Arc::new(Edge::part(Curve::Chain(points), 0.0, last)), (id as u64) << 20, true)])
    }

    fn face(&self, id: usize) -> Option<Shape> {
        let (e, v) = self.get(id)?;
        let color = self.color(&e);
        let at = |i: usize| v.get(i).map(|n| n.max(0.0) as usize);
        match e.kind {
            144 => {
                let (surface, change) = self.surface(at(0)?, 0)?;
                let mut loops = Vec::new();
                let has_outer = at(1)? == 1 && at(3)? > 0;
                if has_outer {
                    loops.push(self.border(at(3)?, &surface, &change)?);
                }
                for i in 0..at(2)? {
                    loops.push(self.border(at(4 + i)?, &surface, &change)?);
                }
                let order = if has_outer { Order::First } else { Order::Natural };
                Some(Shape { surface, same: true, loops, color, order })
            }
            143 => {
                let (surface, _) = self.surface(at(1)?, 0)?;
                let mut loops = Vec::new();
                for i in 0..at(2)? {
                    let (_, b) = self.get(at(3 + i)?).filter(|(e, _)| e.kind == 141)?;
                    let at = |i: usize| b.get(i).map(|n| n.max(0.0) as usize);
                    let mut sides = Vec::new();
                    let mut k = 4;
                    for _ in 0..at(3)? {
                        let mut own = self.sides(at(k)?)?;
                        if at(k + 1)? == 2 {
                            own.reverse();
                            own.iter_mut().for_each(|s| s.2 = false);
                        }
                        sides.extend(own);
                        k += 3 + at(k + 2)?;
                    }
                    chain(&mut sides);
                    loops.push(sides);
                }
                Some(Shape { surface, same: true, loops, color, order: Order::First })
            }
            510 => {
                let (surface, _) = self.surface(at(0)?, 0)?;
                let loops = (0..at(1)?).map(|i| self.ring(at(3 + i)?)).collect::<Option<_>>()?;
                Some(Shape { surface, same: true, loops, color, order: Order::Sides })
            }
            _ => {
                let (surface, _) = self.surface(id, 0)?;
                Some(Shape { surface, same: true, loops: Vec::new(), color, order: Order::Natural })
            }
        }
    }

    /// The edges around a face of a solid.
    fn ring(&self, id: usize) -> Option<Vec<Side>> {
        let (_, v) = self.get(id).filter(|(e, _)| e.kind == 508)?;
        let at = |i: usize| v.get(i).map(|n| n.max(0.0) as usize);
        let mut out = Vec::new();
        let mut k = 1;
        for _ in 0..at(0)? {
            let (kind, list, n, forward) = (at(k)?, at(k + 1)?, at(k + 2)?, at(k + 3)? != 0);
            k += 5 + 2 * at(k + 4)?;
            if kind == 1 {
                continue;
            }
            let (_, e) = self.get(list).filter(|(e, _)| e.kind == 504)?;
            let first = 1 + n.checked_sub(1)? * 5;
            let own = |i: usize| e.get(first + i).map(|n| n.max(0.0) as usize);
            let end = |list: usize, n: usize| {
                let (_, p) = self.get(list).filter(|(e, _)| e.kind == 502)?;
                let i = 1 + n.checked_sub(1)? * 3;
                Some(v3(*p.get(i)?, *p.get(i + 1)?, *p.get(i + 2)?))
            };
            let (a, b) = (end(own(1)?, own(2)?)?, end(own(3)?, own(4)?)?);
            let edge = Edge::new(self.curve(own(0)?)?, a, b, true);
            out.push((Arc::new(edge), (list as u64) << 32 | n as u64, forward));
        }
        Some(out)
    }

    /// The faces and curves that something is made of.
    fn contents(&self, id: usize, out: &mut (Vec<usize>, Vec<usize>, Vec<usize>), depth: usize) {
        let Some((e, v)) = self.get(id).filter(|(e, _)| !e.hidden && depth < 10) else { return };
        let at = |i: usize| v.get(i).map_or(0, |n| n.max(0.0) as usize);
        match e.kind {
            186 => {
                self.contents(at(0), out, depth + 1);
                (0..at(2)).for_each(|i| self.contents(at(3 + 2 * i), out, depth + 1));
            }
            514 => (0..at(0)).for_each(|i| self.contents(at(1 + 2 * i), out, depth + 1)),
            // Planes without a border and offsets of nothing have no end.
            108 if at(4) == 0 => {}
            114 | 118 | 120 | 122 | 128 | 140 | 143 | 144 | 510 => out.0.push(id),
            100 | 102 | 104 | 106 | 110 | 112 | 126 => out.1.push(id),
            116 => out.2.push(id),
            _ => {}
        }
    }
}

/// Turns the parts of a line in such a way that each begins where the last one
/// ends, as not all programs care about it.
fn chain(sides: &mut [Side]) {
    let run = |first: bool| {
        let mut ways = vec![first];
        let mut end = sides[0].0.ends()[first as usize];
        let mut gap = 0.0;
        for s in &sides[1..] {
            let [a, b] = s.0.ends();
            let forward = a.far(end) <= b.far(end);
            gap += a.far(end).min(b.far(end));
            end = if forward { b } else { a };
            ways.push(forward);
        }
        (gap, ways)
    };
    if sides.len() > 1 {
        let (one, two) = (run(true), run(false));
        let ways = if one.0 <= two.0 { one.1 } else { two.1 };
        sides.iter_mut().zip(ways).for_each(|(s, way)| s.2 = way);
    }
}

/// How the parameters of a file are changed into ours.
enum Change {
    None,
    Swapped,
    /// The first one goes from 0 to 1 in the file.
    First((f64, f64)),
    Unknown,
}

impl Change {
    fn of(&self, u: f64, v: f64) -> Option<(f64, f64)> {
        match self {
            Change::None => Some((u, v)),
            Change::Swapped => Some((v, u)),
            Change::First((a, b)) => Some((a + (b - a) * u, v)),
            Change::Unknown => None,
        }
    }
}

/// Four control points for a part that is given by powers of the parameter.
fn bezier([a, b, c, d]: [V3; 4], len: f64) -> [V3; 4] {
    let (b, c, d) = (b * len, c * (len * len), d * (len * len * len));
    [a, a + b * (1.0 / 3.0), a + b * (2.0 / 3.0) + c * (1.0 / 3.0), a + b + c + d]
}

fn bezier_knots(marks: &[f64]) -> Vec<f64> {
    let last = marks.len() - 1;
    marks.iter().enumerate().flat_map(|(i, m)| std::iter::repeat_n(*m, if i == 0 || i == last { 4 } else { 3 })).collect()
}

/// A curve of the second order from its equation.
fn conic([a, b, c, d, e, f]: [f64; 6], from: V3, to: V3) -> Option<(Curve, f64, f64)> {
    let whole = 4.0 * a * c - b * b;
    if whole.abs() < 1e-12 * (a * a + b * b + c * c) {
        // A parabola along one of the axes.
        let points: Vec<V3> = (0..=32)
            .map(|i| i as f64 / 32.0)
            .map(|t| {
                let (x, y) = (from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
                match a.abs() > c.abs() {
                    true => v3(x, -(a * x * x + d * x + f) / e, from.z),
                    false => v3(-(c * y * y + e * y + f) / d, y, from.z),
                }
            })
            .collect();
        return points.iter().all(|p| p.is_finite()).then_some((Curve::Chain(points), 0.0, 32.0));
    }
    let (x, y) = ((b * e - 2.0 * c * d) / whole, (b * d - 2.0 * a * e) / whole);
    let rest = f + (d * x + e * y) / 2.0;
    let angle = 0.5 * b.atan2(a - c);
    let (sin, cos) = angle.sin_cos();
    let long = a * cos * cos + b * sin * cos + c * sin * sin;
    let short = a * sin * sin - b * sin * cos + c * cos * cos;
    let (p, q) = (-rest / long, -rest / short);
    let axes = Frame { x: v3(cos, sin, 0.0), y: v3(-sin, cos, 0.0), z: V3::Z, o: v3(x, y, from.z) };
    if p > 0.0 && q > 0.0 {
        let c = Curve::Circle(axes, p.sqrt(), q.sqrt());
        let start = c.find(from);
        let turn = (c.find(to) - start).rem_euclid(TAU);
        return Some((c, start, start + if turn < 1e-9 { TAU } else { turn }));
    }
    // The branch that the points are on.
    let mut axes = if p > 0.0 { axes } else { Frame { x: axes.y, y: -axes.x, ..axes } };
    if (from - axes.o).dot(axes.x) < 0.0 {
        (axes.x, axes.y) = (-axes.x, -axes.y);
    }
    let c = Curve::Hyperbola(axes, p.max(q).sqrt(), (-p.min(q)).sqrt());
    let (start, end) = (c.find(from), c.find(to));
    Some((c, start, end))
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let (file, unit) = File::new(data)?;
    // Everything that stands alone, and the parts that are used several times.
    let mut contents = vec![Default::default()];
    let mut uses = vec![(0, Frame::HERE)];
    let mut known: HashMap<usize, usize> = HashMap::new();
    for id in &file.order {
        let e = file.entries[id];
        if e.hidden || e.inner {
            continue;
        }
        if e.kind != 408 {
            file.contents(*id, &mut contents[0], 0);
            continue;
        }
        let Some((_, v)) = file.get(*id).filter(|(_, v)| v.len() >= 4) else { continue };
        let part = v[0].max(0.0) as usize;
        let n = *known.entry(part).or_insert_with(|| {
            let mut own = Default::default();
            if let Some((_, d)) = file.get(part).filter(|(e, _)| e.kind == 308) {
                let count = d.get(2).map_or(0, |n| n.max(0.0) as usize);
                d.iter().skip(3).take(count).for_each(|i| file.contents(i.max(0.0) as usize, &mut own, 0));
            }
            contents.push(own);
            contents.len() - 1
        });
        let k = v.get(4).copied().filter(|k| *k > 0.0).unwrap_or(1.0);
        let place = file.placement(e.placement, 0).unwrap_or_default();
        uses.push((n, place.then(&Frame { o: v3(v[1], v[2], v[3]), ..Frame::scaled(k, k, k) })));
    }
    let jobs: Vec<(usize, usize)> = contents.iter().enumerate().flat_map(|(i, c)| c.0.iter().map(move |f| (i, *f))).collect();
    let shapes = parallel(jobs.len(), env.stop, |n, _: &mut ()| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| file.face(jobs[n].1))).ok().flatten()
    });
    let unread = shapes.iter().filter(|s| s.is_none()).count();
    let mut faces: Vec<Vec<Shape>> = contents.iter().map(|_| Vec::new()).collect();
    for ((i, _), shape) in jobs.iter().zip(shapes) {
        faces[*i].extend(shape);
    }
    let plain = out.color(PLAIN);
    let (mut pieces, broken) = bodies(&faces, env.stop, plain, |c| out.color(c));
    for (piece, (_, wires, points)) in pieces.iter_mut().zip(&contents) {
        for (edge, ..) in wires.iter().filter_map(|w| file.sides(*w)).flatten() {
            let first = piece.points.len() as u32;
            let size = edge.space().size().len();
            let line = edge.points(&Detail { gap: (size * 0.002).max(1e-9), angle: 0.2 });
            piece.lines.extend((1..line.len() as u32).map(|k| [first + k - 1, first + k]));
            piece.points.extend(line);
        }
        if piece.triangles.is_empty() && piece.lines.is_empty() {
            *piece = Piece { points: points.iter().filter_map(|p| file.vector(*p)).collect(), ..Default::default() };
        }
    }
    out.unit(1.0);
    out.exact(unread + broken);
    let size = Frame::scaled(unit, unit, unit);
    for (n, place) in uses {
        if !pieces[n].points.is_empty() {
            out.add(&pieces[n], &size.then(&place), plain);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;

    /// Writes a file with entries: the kind, the form, the status, the placement
    /// and the values.
    fn write(unit: u32, entries: &[(u32, u32, &str, u32, &str)]) -> Vec<u8> {
        let mut out = format!("{:<72}S0000001\n", "A test");
        out += &format!("{:<72}G0000001\n", format!("1H,,1H;,4Hname,1Ha,1Hb,1Hc,32,38,6,308,15,1Hd,1.,{unit},2HMM,1,0.01;"));
        let (mut directory, mut values) = (String::new(), String::new());
        let mut line = 1;
        for (n, (kind, form, status, placement, text)) in entries.iter().enumerate() {
            let text = format!("{kind},{text};");
            let parts: Vec<&str> = text.as_bytes().chunks(60).map(|c| std::str::from_utf8(c).unwrap()).collect();
            let n = n * 2 + 1;
            directory += &format!("{kind:>8}{line:>8}{:>8}{:>8}{:>8}{:>8}{placement:>8}{:>8}{status:>8}D{n:>7}\n", 0, 0, 0, 0, 0);
            directory += &format!("{kind:>8}{:>8}{:>8}{:>8}{form:>8}{:>32}D{:>7}\n", 0, 2, parts.len(), "", n + 1);
            for p in &parts {
                values += &format!("{p:<64}{n:>8}P{line:>7}\n");
                line += 1;
            }
        }
        (out + &directory + &values).into_bytes()
    }

    #[test]
    fn values_are_read() {
        let v = values(b" 1.5, -2D+01,,5HA,B;C,3 ;7", b',', b';');
        assert!(v.len() == 5 && v[..3] == [1.5, -20.0, 0.0] && v[3].is_nan() && v[4] == 3.0);
    }

    #[test]
    fn a_plate_with_a_hole() {
        // A flat surface of 10 x 10 inches with a round hole; the borders turn
        // the wrong way.
        let plate = "1,1,1,1,0,0,1,0,0,0.,0.,1.,1.,0.,0.,1.,1.,1.,1.,1.,1.,0.,0.,0.,10.,0.,0.,0.,10.,0.,10.,10.,0.,0.,1.,0.,1.";
        let file = write(
            1,
            &[
                (128, 0, "00010000", 0, plate),
                (106, 12, "00010000", 0, "2,5,0.,0.,0.,0.,10.,0.,10.,10.,0.,10.,0.,0.,0.,0.,0."),
                (142, 0, "00010000", 0, "1,1,0,3,2"),
                (100, 0, "00010000", 0, "0.,5.,5.,7.,5.,7.,5."),
                (142, 0, "00010000", 0, "1,1,0,7,2"),
                (144, 0, "00000000", 0, "1,1,1,5,9"),
                (110, 0, "01000000", 0, "0.,0.,0.,99.,0.,0."),
            ],
        );
        let m = read_with(read, &file).unwrap();
        let area: f64 = m
            .triangles
            .iter()
            .map(|t| t.map(|p| V3::from(m.points[p as usize])))
            .map(|[a, b, c]| (b - a).cross(c - a).len() / 2.0)
            .sum();
        let want = (100.0 - 4.0 * std::f64::consts::PI) * 25.4 * 25.4;
        assert!((area / want - 1.0).abs() < 0.005, "{area} {want}");
        assert!(m.size.far(v3(254.0, 254.0, 0.0)) < 1e-6 && m.exact);
        assert_eq!(m.materials[m.used[0] as usize].color, [255, 0, 0]);
    }

    #[test]
    fn turned_surfaces_and_parts() {
        let file = write(
            2,
            &[
                // A pipe with the radius 2 and the length 5, moved and used twice.
                (110, 0, "00010000", 0, "0.,0.,0.,0.,0.,1."),
                (110, 0, "00010000", 0, "2.,0.,0.,2.,0.,5."),
                (120, 0, "00010000", 7, "1,3,0.,6.283185307"),
                (124, 0, "00010000", 0, "1.,0.,0.,100.,0.,1.,0.,0.,0.,0.,1.,0."),
                (308, 0, "00000200", 0, "0,4Hpipe,1,5"),
                (408, 0, "00000000", 0, "9,0.,0.,0.,1."),
                (408, 0, "00000000", 0, "9,10.,0.,0.,2."),
            ],
        );
        let m = read_with(read, &file).unwrap();
        // From 98 to 102, and from 10 + 2 * 98 to 10 + 2 * 102.
        assert!(m.size.far(v3(214.0 - 98.0, 8.0, 10.0)) < 0.05, "{:?}", m.size);
    }

    #[test]
    fn conics() {
        // x² / 9 + y² / 4 = 1 from (3, 0) to (0, 2).
        let (c, a, b) = conic([4.0, 0.0, 9.0, 0.0, 0.0, -36.0], v3(3.0, 0.0, 0.0), v3(0.0, 2.0, 0.0)).unwrap();
        assert!(c.at(a)[0].far(v3(3.0, 0.0, 0.0)) < 1e-9 && c.at(b)[0].far(v3(0.0, 2.0, 0.0)) < 1e-9 && b - a < 1.6);
        // x² - y² = 1 on the left side.
        let (from, to) = (v3(-(5f64.sqrt()), -2.0, 0.0), v3(-(2f64.sqrt()), 1.0, 0.0));
        let (c, a, b) = conic([1.0, 0.0, -1.0, 0.0, 0.0, -1.0], from, to).unwrap();
        assert!(c.at(a)[0].far(from) < 1e-9 && c.at(b)[0].far(to) < 1e-9);
        // y = x² / 4.
        let (c, a, _) = conic([1.0, 0.0, 0.0, 0.0, -4.0, 0.0], v3(-2.0, 1.0, 0.0), v3(2.0, 1.0, 0.0)).unwrap();
        assert!(c.at(a + 16.0)[0].far(V3::ZERO) < 1e-9);
    }
}
