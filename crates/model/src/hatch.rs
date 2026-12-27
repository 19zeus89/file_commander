//! Hatches of drawings: the borders of a place and the lines it is filled with.

use crate::dxf::{arc, Group, Value};
use crate::geom::{v3, Frame, V3};
use crate::nurbs;
use crate::surface::{Curve, Detail};
use std::f64::consts::TAU;

/// Parallel lines with the same distance between them.
#[derive(Debug, Default)]
pub struct Family {
    angle: f64,
    base: V3,
    /// From one line to the next.
    offset: V3,
    /// Lengths of the parts and, below zero, of the gaps; none for whole lines.
    parts: Vec<f64>,
}

/// More lines than this would only be a grey spot.
const MOST: usize = 150_000;

/// Where the parts of a pattern are that begins at zero and repeats itself.
pub fn parts(pattern: &[f64], from: f64, to: f64, mut put: impl FnMut(f64, f64)) {
    let whole: f64 = pattern.iter().map(|p| p.abs()).sum();
    if !(whole > 0.0 && whole.is_finite()) {
        return put(from, to);
    }
    let mut at = (from / whole).floor() * whole;
    while at < to {
        for part in pattern {
            let end = at + part.abs();
            if *part >= 0.0 && end >= from && at <= to {
                put(at.max(from), end.min(to));
            }
            at = end;
        }
    }
}

/// The lines of the patterns inside of the borders. Nothing if there are too
/// many of them.
pub fn fill(rings: &[Vec<V3>], families: &[Family]) -> Option<Vec<[V3; 2]>> {
    let mut out = Vec::new();
    for f in families {
        let (sin, cos) = f.angle.to_radians().sin_cos();
        let (along, across) = (v3(cos, sin, 0.0), v3(-sin, cos, 0.0));
        let step = f.offset.dot(across);
        if !step.is_finite() || step.abs() < 1e-12 {
            continue;
        }
        // Every side of the borders crosses some of the lines.
        let mut crossed: Vec<(i64, f64)> = Vec::new();
        for ring in rings {
            for (i, b) in ring.iter().enumerate() {
                let a = ring[(i + ring.len() - 1) % ring.len()];
                let number = |p: V3| (p - f.base).dot(across) / step;
                let (m, n) = (number(a), number(*b));
                let (low, high) = (m.min(n).ceil(), m.max(n).ceil());
                if !(high - low < MOST as f64) || crossed.len() > 2 * MOST {
                    return None;
                }
                for k in low as i64..high as i64 {
                    let p = a.mix(*b, (k as f64 - m) / (n - m));
                    crossed.push((k, (p - f.base - f.offset * k as f64).dot(along)));
                }
            }
        }
        crossed.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let whole: f64 = f.parts.iter().map(|p| p.abs()).sum();
        for line in crossed.chunk_by(|a, b| a.0 == b.0) {
            let start = f.base + f.offset * line[0].0 as f64;
            for pair in line.chunks_exact(2) {
                let (from, to) = (pair[0].1, pair[1].1);
                if whole > 0.0 && (to - from) / whole * f.parts.len() as f64 > (MOST - out.len().min(MOST)) as f64 {
                    return None;
                }
                parts(&f.parts, from, to, |a, b| out.push([start + along * a, start + along * b]));
            }
        }
        if out.len() > MOST {
            return None;
        }
    }
    Some(out)
}

/// What a hatch says about itself.
#[derive(Debug, Default)]
pub struct Hatch {
    pub rings: Vec<Vec<V3>>,
    pub families: Vec<Family>,
}

/// Reads the borders and the pattern from the groups of a hatch.
pub fn read(groups: &[Group], step: f64) -> Hatch {
    let mut out = Hatch::default();
    let mut g = Walk { groups, at: 0 };
    if g.find(91).is_none() {
        return out;
    }
    let count = g.groups[g.at - 1].1.whole();
    for _ in 0..count {
        let Some(kind) = g.find(92) else { break };
        let ring = if kind.whole() & 2 != 0 { polyline(&mut g, step) } else { edges(&mut g, step) };
        let Some(ring) = ring else { break };
        if ring.len() > 2 {
            out.rings.push(ring);
        }
    }
    let count = g.find(78).map_or(0, |v| v.whole());
    for _ in 0..count.min(1000) {
        let mut line = || {
            let angle = g.next(53)?;
            let base = v3(g.next(43)?, g.next(44)?, 0.0);
            let offset = v3(g.next(45)?, g.next(46)?, 0.0);
            let parts = (0..g.next(79)? as usize).map_while(|_| g.next(49)).collect();
            Some(Family { angle, base, offset, parts })
        };
        match line() {
            Some(line) => out.families.push(line),
            None => break,
        }
    }
    out
}

/// Groups whose meaning depends on their order.
struct Walk<'a> {
    groups: &'a [Group<'a>],
    at: usize,
}

impl<'a> Walk<'a> {
    fn find(&mut self, code: i32) -> Option<Value<'a>> {
        let n = self.groups[self.at..].iter().position(|g| g.0 == code)?;
        self.at += n + 1;
        Some(self.groups[self.at - 1].1)
    }

    /// The next group if it has this code.
    fn next(&mut self, code: i32) -> Option<f64> {
        let g = self.groups.get(self.at).filter(|g| g.0 == code)?;
        self.at += 1;
        Some(g.1.real())
    }

    fn place(&mut self, code: i32) -> Option<V3> {
        Some(v3(self.next(code)?, self.next(code + 10)?, 0.0))
    }
}

fn polyline(g: &mut Walk, step: f64) -> Option<Vec<V3>> {
    g.next(72)?;
    g.next(73)?;
    let count = g.next(93)? as usize;
    let mut corners = Vec::new();
    for _ in 0..count {
        let p = g.place(10)?;
        corners.push((p, g.next(42).unwrap_or(0.0)));
    }
    let mut out = Vec::new();
    for (i, (p, bulge)) in corners.iter().enumerate() {
        let next = corners[(i + 1) % corners.len()].0;
        out.extend(crate::dxf::bent(*p, next, *bulge, step));
        out.pop();
    }
    Some(out)
}

fn edges(g: &mut Walk, step: f64) -> Option<Vec<V3>> {
    let mut parts: Vec<Vec<V3>> = Vec::new();
    for _ in 0..g.next(93)? as usize {
        parts.push(match g.next(72)? as i32 {
            1 => vec![g.place(10)?, g.place(11)?],
            kind @ (2 | 3) => {
                let middle = g.place(10)?;
                let (x, y) = if kind == 2 {
                    let r = g.next(40)?;
                    (V3::X * r, V3::Y * r)
                } else {
                    let x = g.place(11)?;
                    (x, v3(-x.y, x.x, 0.0) * g.next(40)?)
                };
                let (from, to) = (g.next(50)?.to_radians(), g.next(51)?.to_radians());
                let to = if to < from { to + TAU } else { to };
                // Going the other way angles are counted backwards, too.
                let way = if g.next(73)? == 0.0 { -1.0 } else { 1.0 };
                arc(&Frame { x, y, z: V3::Z, o: middle }, from * way, to * way, step)
            }
            4 => {
                let degree = g.next(94)? as usize;
                let (weighted, _) = (g.next(73)? != 0.0, g.next(74)?);
                let (knots, count) = (g.next(95)? as usize, g.next(96)? as usize);
                let knots: Vec<f64> = (0..knots).map_while(|_| g.next(40)).collect();
                let (mut points, mut weights) = (Vec::new(), Vec::new());
                for _ in 0..count {
                    points.push(g.place(10)?);
                    weights.push(g.next(42).unwrap_or(1.0));
                }
                // Points it goes through, and its directions at the ends.
                if let Some(count) = g.next(97) {
                    (0..count as usize).try_for_each(|_| g.place(11).map(drop))?;
                    let _ = (g.place(12), g.place(13));
                }
                curve(degree, knots, &points, weighted.then_some(&weights[..]))
            }
            _ => return None,
        });
    }
    // Some parts go against the others.
    let mut out: Vec<V3> = Vec::new();
    for i in 0..parts.len() {
        let part = &parts[i];
        let (Some(a), Some(b)) = (part.first(), part.last()) else { continue };
        let back = match out.last() {
            Some(end) => end.far(*b) < end.far(*a) * 0.5,
            None => parts.get(i + 1).and_then(|n| Some((*n.first()?, *n.last()?))).is_some_and(|(m, n)| {
                a.far(m).min(a.far(n)) < b.far(m).min(b.far(n)) * 0.5
            }),
        };
        match back {
            true => out.extend(part.iter().rev()),
            false => out.extend(part),
        }
    }
    out.dedup();
    Some(out)
}

/// A spline as straight parts; its corners if something is wrong with it.
pub fn curve(degree: usize, knots: Vec<f64>, points: &[V3], weights: Option<&[f64]>) -> Vec<V3> {
    let Some(curve) = nurbs::Curve::new(degree, knots, points, weights) else {
        return points.to_vec();
    };
    let size = crate::geom::Space::of(points.iter().copied()).size().len();
    let (from, to) = curve.domain();
    Curve::Nurbs(curve).points(from, to, &Detail { gap: size * 5e-4, angle: 0.15 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_inside_of_borders() {
        let square = |a: f64, b: f64| vec![v3(a, a, 0.0), v3(b, a, 0.0), v3(b, b, 0.0), v3(a, b, 0.0)];
        let family = |parts: &[f64]| Family { offset: v3(0.5, 1.0, 0.0), base: v3(0.0, 0.5, 0.0), parts: parts.to_vec(), ..Default::default() };
        let long = |lines: &[[V3; 2]]| lines.iter().map(|[a, b]| a.far(*b)).sum::<f64>();
        let rings = [square(0.0, 10.0), square(4.0, 6.0)];
        let lines = fill(&rings, &[family(&[])]).unwrap();
        // The two lines through the hole are cut.
        assert_eq!((lines.len(), long(&lines)), (12, 96.0));
        let lines = fill(&rings[..1], &[family(&[1.0, -1.0])]).unwrap();
        assert!((long(&lines) - 50.0).abs() < 1e-9 && lines.iter().all(|[a, b]| a.x >= 0.0 && b.x <= 10.0));
        let dense = Family { offset: v3(0.0, 1e-7, 0.0), ..Default::default() };
        assert!(fill(&rings, &[dense]).is_none());
    }

    #[test]
    fn dashes() {
        let mut out = Vec::new();
        parts(&[2.0, -1.0, 0.0, -1.0], 1.0, 9.0, |a, b| out.push((a, b)));
        assert_eq!(out, [(1.0, 2.0), (3.0, 3.0), (4.0, 6.0), (7.0, 7.0), (8.0, 9.0)]);
    }
}
