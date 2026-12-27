//! Cuts a part of a surface that lies between edges into triangles.
//!
//! The edges are drawn on the flat map of the surface that its two parameters
//! make, the map is cut into triangles, and these are put back into space. Most
//! of the work are surfaces that meet themselves, like cylinders, and those that
//! end in a point, like balls and cones.

use crate::geom::{Space, V3};
use crate::mesh::{pack, Color, Piece};
use crate::surface::{Curve, Detail, Scale, Surface};
use spade::{ConstrainedDelaunayTriangulation, HasPosition, Point2, Triangulation};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

/// How the lines around a face are written down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The face is always to the left of them.
    Sides,
    /// The first one is the outer border, whichever way it goes.
    First,
    /// All of them are holes; outside the surface simply ends.
    Natural,
}

pub struct Face<'a> {
    pub surface: &'a Surface,
    /// The front of the face is the front of the surface.
    pub same: bool,
    /// Closed lines on the surface with the face to the left of them, seen from
    /// the front. The first point is not repeated at the end.
    pub loops: Vec<Vec<V3>>,
    pub order: Order,
}

/// The surface with its parameters, maybe the other way round.
struct Map<'a> {
    surface: &'a Surface,
    swap: bool,
    periods: [Option<f64>; 2],
    domain: [Option<(f64, f64)>; 2],
    /// The values of the second parameter where there is only a point.
    poles: Vec<(f64, V3)>,
}

impl Map<'_> {
    fn new(surface: &Surface, swap: bool) -> Map<'_> {
        let (mut periods, mut domain) = (surface.periods(), surface.domain());
        if swap {
            periods.swap(0, 1);
            domain.swap(0, 1);
        }
        Map { surface, swap, periods, domain, poles: surface.poles(if swap { 0 } else { 1 }) }
    }

    fn turn<T>(&self, (u, v): (T, T)) -> (T, T) {
        if self.swap { (v, u) } else { (u, v) }
    }

    fn find(&self, p: V3, hint: Option<(f64, f64)>) -> (f64, f64) {
        self.turn(self.surface.find(p, hint.map(|h| self.turn(h))))
    }

    fn point(&self, u: f64, v: f64) -> V3 {
        let (u, v) = self.turn((u, v));
        self.surface.point(u, v)
    }

    fn normal(&self, u: f64, v: f64) -> V3 {
        let (u, v) = self.turn((u, v));
        self.surface.normal(u, v)
    }

    fn scales(&self, u: (f64, f64), v: (f64, f64), detail: &Detail) -> [Scale; 2] {
        let (a, b) = self.turn((u, v));
        let [x, y] = self.surface.scales(a, b, detail);
        if self.swap { [y, x] } else { [x, y] }
    }
}

/// A point on the map.
#[derive(Clone, Copy, Debug)]
struct Dot {
    u: f64,
    v: f64,
    p: V3,
    pole: bool,
}

#[derive(Clone, Debug)]
struct Ring {
    dots: Vec<Dot>,
    /// How often it goes around the surface in both directions.
    turns: (i32, i32),
}

impl Ring {
    fn area(&self) -> f64 {
        let d = &self.dots;
        let next = |i: usize| d[(i + 1) % d.len()];
        let first = d[0];
        (0..d.len()).map(|i| (d[i].u - first.u) * (next(i).v - first.v) - (next(i).u - first.u) * (d[i].v - first.v)).sum::<f64>() / 2.0
    }

    fn middle(&self) -> f64 {
        self.dots.iter().map(|d| d.v).sum::<f64>() / self.dots.len() as f64
    }

    fn shift(&mut self, u: f64, v: f64) {
        self.dots.iter_mut().for_each(|d| {
            d.u += u;
            d.v += v;
        });
    }

    fn turned(mut self) -> Ring {
        self.dots.reverse();
        Ring { turns: (-self.turns.0, -self.turns.1), ..self }
    }

    fn has(&self, u: f64, v: f64) -> bool {
        let d = &self.dots;
        let mut inside = false;
        for i in 0..d.len() {
            let (a, b) = (d[i], d[(i + 1) % d.len()]);
            if (a.v > v) != (b.v > v) && u < a.u + (b.u - a.u) * (v - a.v) / (b.v - a.v) {
                inside = !inside;
            }
        }
        inside
    }

    fn range(&self) -> [(f64, f64); 2] {
        let of = |f: fn(&Dot) -> f64| {
            self.dots.iter().map(f).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(v), b.max(v)))
        };
        [of(|d| d.u), of(|d| d.v)]
    }
}

fn nearest(d: f64, period: Option<f64>) -> f64 {
    period.map_or(d, |p| d - (d / p).round() * p)
}

/// How far a point is from a straight line between two others.
fn aside(p: V3, a: V3, b: V3) -> f64 {
    let d = b - a;
    let t = ((p - a).dot(d) / d.dot(d).max(1e-300)).clamp(0.0, 1.0);
    p.far(a + d * t)
}

/// Draws a closed line on the map. Where it goes through a pole, `left` tells on
/// which side the face is.
fn draw(map: &Map, points: &[V3], left: bool) -> Option<Ring> {
    let size = Space::of(points.iter().copied()).size().len();
    let pole_of = |p: V3| map.poles.iter().position(|(_, at)| at.far(p) <= 1e-5 * size);
    let mut hint = None;
    let mut raw: Vec<(f64, f64, V3, Option<usize>)> = Vec::with_capacity(points.len());
    for p in points {
        let pole = pole_of(*p);
        let (u, v) = match pole {
            Some(i) => (0.0, map.poles[i].0),
            None => map.find(*p, hint),
        };
        if !(u.is_finite() && v.is_finite()) {
            return None;
        }
        if pole.is_none() {
            hint = Some((u, v));
        }
        raw.push((u, v, *p, pole));
    }
    let start = raw.iter().position(|r| r.3.is_none())?;
    raw.rotate_left(start);
    let first = Dot { u: raw[0].0, v: raw[0].1, p: raw[0].2, pole: false };
    let mut dots = vec![first];
    let mut last = first;
    let mut end = first;
    let mut through = None;
    for i in 1..=raw.len() {
        let (u, v, p, pole) = raw[i % raw.len()];
        if pole.is_some() {
            through = pole;
            continue;
        }
        let mut du = nearest(u - last.u, map.periods[0]);
        let dv = nearest(v - last.v, map.periods[1]);
        // The line may pass a pole between two of its points.
        if let (None, Some(period)) = (through, map.periods[0]) {
            if du.abs() > 0.3 * period {
                let near = |q: V3| aside(q, last.p, p) < 0.25 * last.p.far(p);
                through = map.poles.iter().position(|(_, q)| near(*q));
            }
        }
        if let Some(pole) = through.take() {
            let (at, q) = map.poles[pole];
            if let Some(period) = map.periods[0] {
                // With the face to the left, the way along the upper border goes
                // back, and the one along the lower border goes on.
                let back = (at > last.v) == left;
                du = (u - last.u).rem_euclid(period);
                if back {
                    du = if du < 1e-6 * period { -period } else { du - period };
                } else if du > (1.0 - 1e-6) * period || du < 1e-6 * period {
                    du = period;
                }
            }
            dots.push(Dot { u: last.u, v: at, p: q, pole: true });
            dots.push(Dot { u: last.u + du, v: at, p: q, pole: true });
        }
        last = Dot { u: last.u + du, v: last.v + dv, p, pole: false };
        end = last;
        if i < raw.len() {
            dots.push(last);
        }
    }
    let turns = |d: f64, period: Option<f64>| period.map_or(0, |p| (d / p).round() as i32);
    let turns = (turns(end.u - first.u, map.periods[0]), turns(end.v - first.v, map.periods[1]));
    Some(Ring { dots, turns })
}

/// Straight lines of the map may be curved in space, so they need more points.
fn between(map: &Map, scale: &Scale, a: Dot, b: Dot) -> Vec<Dot> {
    let n = (scale.part(b.v) - scale.part(a.v)).abs().ceil().min(200.0) as usize;
    (1..n)
        .map(|i| {
            let t = i as f64 / n as f64;
            let v = scale.back(scale.part(a.v) + (scale.part(b.v) - scale.part(a.v)) * t);
            let u = a.u + (b.u - a.u) * t;
            Dot { u, v, p: map.point(u, v), pole: false }
        })
        .collect()
}

fn crosses(a: Dot, b: Dot, c: Dot, d: Dot) -> bool {
    let side = |a: Dot, b: Dot, c: Dot| (b.u - a.u) * (c.v - a.v) - (b.v - a.v) * (c.u - a.u);
    // The line may also go exactly through a corner of the other one.
    (side(a, b, c) >= 0.0) != (side(a, b, d) >= 0.0) && side(c, d, a) * side(c, d, b) < 0.0
}

/// Moves a ring by whole periods until it lies in one of the others.
fn put_in(ring: &mut Ring, outer: &[Ring], periods: [Option<f64>; 2]) -> bool {
    let tries = |p: Option<f64>| -> Vec<f64> { p.map_or(vec![0.0], |p| [0.0, 1.0, -1.0, 2.0, -2.0].map(|k| k * p).to_vec()) };
    let probe: Vec<Dot> = ring.dots.iter().step_by((ring.dots.len() / 5).max(1)).copied().collect();
    for du in tries(periods[0]) {
        for dv in tries(periods[1]) {
            let hits = |o: &Ring| probe.iter().filter(|d| o.has(d.u + du, d.v + dv)).count();
            if outer.iter().any(|o| hits(o) * 2 > probe.len()) {
                ring.shift(du, dv);
                return true;
            }
        }
    }
    false
}

/// The part of the map between a line that goes around the surface to the right
/// and either another one above it, that goes back, or a border of the map.
fn strip(map: &Map, scale: &Scale, lower: &Ring, upper: Option<&Ring>, border: Option<(f64, Option<V3>)>, others: &[Ring]) -> Option<Ring> {
    let period = map.periods[0]?;
    let moved = |d: Dot, k: f64| Dot { u: d.u + k * period, ..d };
    let mut dots: Vec<Dot>;
    match (upper, border) {
        (Some(upper), _) => {
            // The best place to cut both lines is where nothing else is crossed.
            let (n, m) = (lower.dots.len(), upper.dots.len());
            let mut best: Option<(f64, usize, usize, f64)> = None;
            for i in (0..n).step_by((n / 48).max(1)) {
                let a = lower.dots[i];
                if a.pole {
                    continue;
                }
                let gap = |j: &usize| nearest(upper.dots[*j].u - a.u, Some(period)).abs();
                let Some(j) = (0..m).filter(|j| !upper.dots[*j].pole).min_by(|x, y| gap(x).total_cmp(&gap(y))) else { continue };
                let k = ((upper.dots[j].u - a.u) / period).round();
                let b = moved(upper.dots[j], -k);
                let clear = |r: &Ring| {
                    let l = r.dots.len();
                    let range = r.range()[0];
                    let from = ((range.0 - a.u.max(b.u)) / period).floor() as i32 - 1;
                    let to = ((range.1 - a.u.min(b.u)) / period).ceil() as i32 + 1;
                    (from..=to).all(|s| {
                        let s = -s as f64;
                        (0..l).all(|i| {
                            let (c, d) = (r.dots[i], r.dots[(i + 1) % l]);
                            // The line to the first point of a ring that goes around is another one.
                            let d = if i + 1 == l { moved(d, r.turns.0 as f64) } else { d };
                            !crosses(a, b, moved(c, s), moved(d, s))
                        })
                    })
                };
                let mut cost = gap(&j);
                if !(others.iter().all(clear) && clear(lower) && clear(upper)) {
                    cost += 10.0 * period;
                }
                if best.is_none_or(|b| cost < b.0) {
                    best = Some((cost, i, j, k));
                }
                if cost < 1e-9 * period {
                    break;
                }
            }
            let (_, i, j, k) = best?;
            dots = (0..n).map(|s| moved(lower.dots[(i + s) % n], if i + s >= n { 1.0 } else { 0.0 })).collect();
            let start = lower.dots[i];
            let top = moved(upper.dots[j], -k);
            let side = between(map, scale, start, top);
            dots.push(moved(start, 1.0));
            dots.extend(side.iter().map(|d| moved(*d, 1.0)));
            dots.extend((0..m).map(|s| moved(upper.dots[(j + s) % m], 1.0 - k - if j + s >= m { 1.0 } else { 0.0 })));
            dots.push(top);
            dots.extend(side.iter().rev());
        }
        (None, Some((v, pole))) => {
            let n = lower.dots.len();
            let i = (0..n).find(|i| !lower.dots[*i].pole)?;
            dots = (0..n).map(|s| moved(lower.dots[(i + s) % n], if i + s >= n { 1.0 } else { 0.0 })).collect();
            let start = lower.dots[i];
            let top = Dot { u: start.u, v, p: pole.unwrap_or_else(|| map.point(start.u, v)), pole: pole.is_some() };
            let side = between(map, scale, start, top);
            dots.push(moved(start, 1.0));
            dots.extend(side.iter().map(|d| moved(*d, 1.0)));
            if pole.is_some() {
                dots.push(moved(top, 1.0));
            } else {
                dots.extend((1..=48).rev().map(|s| {
                    let u = start.u + period * s as f64 / 48.0;
                    Dot { u, v, p: map.point(u, v), pole: false }
                }));
            }
            dots.push(top);
            dots.extend(side.iter().rev());
        }
        _ => return None,
    }
    Some(Ring { dots, turns: (0, 0) })
}

/// The whole map of a surface that has no borders of its own.
fn whole(map: &Map, detail: &Detail, holes: &[Ring]) -> Option<Ring> {
    let [(mut u0, mut u1), (mut v0, mut v1)] = [map.domain[0]?, map.domain[1]?];
    // It is cut open where there are no holes.
    let free = |which: usize, period: f64, usual: f64| {
        let mut taken: Vec<(f64, f64)> = holes.iter().map(|h| h.range()[which]).collect();
        taken.sort_by(|a, b| a.0.total_cmp(&b.0));
        let hit = |t: f64| taken.iter().any(|(a, b)| ((a - t) / period).ceil() <= ((b - t) / period).floor());
        let mut tries = vec![usual];
        tries.extend(taken.iter().flat_map(|(a, b)| [b + 1e-3 * period, a - 1e-3 * period]));
        tries.extend((1..64).map(|i| usual + period * i as f64 / 64.0));
        tries.into_iter().find(|t| !hit(*t)).unwrap_or(usual)
    };
    if let Some(p) = map.periods[0] {
        u0 = free(0, p, u0);
        u1 = u0 + p;
    }
    if let Some(p) = map.periods[1] {
        v0 = free(1, p, v0);
        v1 = v0 + p;
    }
    let [su, sv] = map.scales((u0, u1), (v0, v1), detail);
    let steps = |s: &Scale, a: f64, b: f64| {
        let n = (s.part(b) - s.part(a)).ceil().clamp(2.0, 400.0) as usize;
        (0..n).map(|i| s.back(s.part(a) + (s.part(b) - s.part(a)) * i as f64 / n as f64)).collect::<Vec<_>>()
    };
    let (us, vs) = (steps(&su, u0, u1), steps(&sv, v0, v1));
    let pole = |v: f64| map.poles.iter().find(|(t, _)| (t - v).abs() < 1e-9 * (v1 - v0)).map(|p| p.1);
    let dot = |u: f64, v: f64| {
        let pole = pole(v);
        Dot { u, v, p: pole.unwrap_or_else(|| map.point(u, v)), pole: pole.is_some() }
    };
    let mut dots = Vec::new();
    let across = |v: f64| if pole(v).is_some() { &us[..1] } else { &us[..] };
    dots.extend(across(v0).iter().map(|u| dot(*u, v0)));
    dots.extend(vs.iter().map(|v| dot(u1, *v)));
    dots.push(dot(u1, v1));
    dots.extend(across(v1).iter().rev().map(|u| dot(*u, v1)));
    dots.extend(vs.iter().skip(1).rev().map(|v| dot(u0, *v)));
    Some(Ring { dots, turns: (0, 0) })
}

/// Finds the parts of the map that belong to the face: its borders and holes.
fn arrange(map: &Map, mut rings: Vec<Ring>, order: Order, detail: &Detail) -> Option<Vec<Ring>> {
    if order != Order::Sides {
        for (i, ring) in rings.iter_mut().enumerate().filter(|(_, r)| r.turns == (0, 0)) {
            if (ring.area() > 0.0) != (i == 0 && order == Order::First) {
                *ring = std::mem::replace(ring, Ring { dots: Vec::new(), turns: (0, 0) }).turned();
            }
        }
    }
    let around: Vec<Ring> = rings.extract_if(.., |r| r.turns.0 != 0).collect();
    let closed = map.domain.iter().zip(&map.periods).zip([false, true]).all(|((d, p), second)| {
        d.is_some() && (p.is_some() || second && map.poles.len() == 2)
    });
    if around.is_empty() {
        let outer = rings.iter().any(|r| r.area() > 0.0);
        let mut borders: Vec<Ring> = if outer {
            rings.extract_if(.., |r| r.area() > 0.0).collect()
        } else if closed || rings.is_empty() || order == Order::Natural {
            vec![whole(map, detail, &rings)?]
        } else {
            // Somebody has mixed up the sides.
            std::mem::take(&mut rings).into_iter().map(Ring::turned).collect()
        };
        // A torus may have its holes in another place of the map.
        let count = borders.len();
        for mut hole in rings {
            if put_in(&mut hole, &borders[..count], map.periods) {
                borders.push(hole);
            }
        }
        return Some(borders);
    }
    let (mut lower, mut upper): (Vec<Ring>, Vec<Ring>) = around.into_iter().partition(|r| r.turns.0 > 0);
    // Two lines that go the same way cannot be right.
    while lower.len() > upper.len() + 1 || upper.len() > lower.len() + 1 {
        let (many, few) = if lower.len() > upper.len() { (&mut lower, &mut upper) } else { (&mut upper, &mut lower) };
        let odd = many.pop()?;
        few.push(odd.turned());
    }
    // Sorted from below, but where the map meets itself there is no below.
    if let (Some(period), [a], [b]) = (map.periods[1], &lower[..], &mut upper[..]) {
        let gap = (b.middle() - a.middle()).rem_euclid(period);
        b.shift(0.0, a.middle() + gap - b.middle());
    } else if let ([a], [b]) = (&lower[..], &upper[..]) {
        if a.middle() > b.middle() {
            let (a, b) = (lower.pop()?, upper.pop()?);
            lower.push(b.turned());
            upper.push(a.turned());
        }
    }
    let by_height = |a: &Ring, b: &Ring| a.middle().total_cmp(&b.middle());
    lower.sort_by(by_height);
    upper.sort_by(by_height);
    let all = lower.iter().chain(&upper).flat_map(|r| r.dots.iter().map(|d| d.v));
    let (low, high) = all.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(v), b.max(v)));
    // A border of the map: a pole or simply its end.
    let border = |above: bool, from: f64| -> Option<(f64, Option<V3>)> {
        let beyond = |v: f64| if above { v > from } else { v < from };
        let pole = map.poles.iter().filter(|p| beyond(p.0)).min_by(|a, b| (a.0 - from).abs().total_cmp(&(b.0 - from).abs()));
        pole.map(|(v, p)| (*v, Some(*p))).or_else(|| {
            let (a, b) = map.domain[1].filter(|_| map.periods[1].is_none())?;
            let v = if above { b } else { a };
            ((v - from).abs() > 1e-6 * (b - a) && beyond(v)).then_some((v, None))
        })
    };
    let mut borders = Vec::new();
    let scale_to = |v: f64| map.scales((0.0, map.periods[0].unwrap_or(1.0)), (low.min(v), high.max(v)), detail)[1].clone();
    let scale = scale_to(low);
    if lower.len() == upper.len() {
        for (a, b) in lower.iter().zip(&upper) {
            borders.push(strip(map, &scale, a, Some(b), None, &rings)?);
        }
    } else {
        // One line alone: the face goes on to the end of the surface.
        let is_lower = lower.len() > upper.len();
        let odd = if is_lower { lower.pop()? } else { upper.remove(0) };
        for (a, b) in lower.iter().zip(&upper) {
            borders.push(strip(map, &scale, a, Some(b), None, &rings)?);
        }
        let from = odd.middle();
        // If there is nothing on the right side, somebody has mixed them up.
        let end = border(is_lower, from).or_else(|| border(!is_lower, from))?;
        let odd = if odd.turns.0 > 0 { odd } else { odd.turned() };
        borders.push(strip(map, &scale_to(end.0), &odd, None, Some(end), &rings)?);
    }
    let count = borders.len();
    for mut hole in rings {
        if put_in(&mut hole, &borders[..count], map.periods) {
            borders.push(hole);
        }
    }
    Some(borders)
}

struct Corner {
    at: Point2<f64>,
    index: usize,
}

impl HasPosition for Corner {
    type Scalar = f64;
    fn position(&self) -> Point2<f64> {
        self.at
    }
}

/// Whether a point is inside: a way to the outside crosses the borders an odd
/// number of times.
fn is_inside(sides: &[[(f64, f64); 2]], x: f64, y: f64) -> bool {
    let hit = |s: &&[(f64, f64); 2]| {
        let [a, b] = **s;
        (a.1 > y) != (b.1 > y) && x < a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1)
    };
    sides.iter().filter(hit).count() % 2 == 1
}

/// Cuts what is inside of the borders into triangles.
fn fill(map: &Map, borders: &[Ring], detail: &Detail, same: bool) -> Option<Piece> {
    let far = |a: (f64, f64), b: (f64, f64)| (a.0.min(b.0), a.1.max(b.1));
    let [u, v] = borders.iter().map(Ring::range).reduce(|a, b| [far(a[0], b[0]), far(a[1], b[1])])?;
    let [su, sv] = map.scales(u, v, detail);
    // Places that are nearly the same become the same, and none is near zero.
    let snap = |t: f64| ((t + 8.0) * 16_777_216.0).round() / 16_777_216.0;
    let flat = |d: &Dot| (snap(su.part(d.u)), snap(sv.part(d.v)));
    let mut dots: Vec<Dot> = Vec::new();
    let mut places: Vec<(f64, f64)> = Vec::new();
    let mut edges: Vec<[usize; 2]> = Vec::new();
    for ring in borders {
        let first = dots.len();
        for d in &ring.dots {
            let at = flat(d);
            if places.len() == first || places[places.len() - 1] != at {
                dots.push(*d);
                places.push(at);
            }
        }
        while places.len() > first + 1 && places[places.len() - 1] == places[first] {
            places.pop();
            dots.pop();
        }
        let n = places.len() - first;
        if n < 3 {
            places.truncate(first);
            dots.truncate(first);
            continue;
        }
        edges.extend((0..n).map(|i| [first + i, first + (i + 1) % n]));
    }
    if edges.is_empty() {
        return None;
    }
    let sides: Vec<[(f64, f64); 2]> = edges.iter().map(|e| e.map(|i| places[i])).collect();
    // Points inside, where the surface is curved in both directions.
    let range = |of: fn(&(f64, f64)) -> f64| {
        places.iter().map(of).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(v), b.max(v)))
    };
    let ((x0, x1), (y0, y1)) = (range(|p| p.0), range(|p| p.1));
    let (mut columns, mut rows) = ((x1 - x0 - 0.01).ceil().max(1.0), (y1 - y0 - 0.01).ceil().max(1.0));
    let too_many = (columns * rows / 60_000.0).sqrt();
    if too_many > 1.0 {
        (columns, rows) = ((columns / too_many).ceil(), (rows / too_many).ceil());
    }
    if rows >= 2.0 {
        let (dx, dy) = ((x1 - x0) / columns, (y1 - y0) / rows);
        let (n, m) = (columns as usize, rows as usize);
        let mut taken = vec![false; (n + 1) * (m + 1)];
        const NEAR: f64 = 0.35;
        for [a, b] in &sides {
            let low = |p: f64, q: f64, from: f64, step: f64| ((p.min(q) - NEAR - from) / step).ceil().max(0.0) as usize;
            let high = |p: f64, q: f64, from: f64, step: f64, most: usize| (((p.max(q) + NEAR - from) / step).floor().max(-1.0) + 1.0).min(most as f64 + 1.0) as usize;
            for i in low(a.0, b.0, x0, dx)..high(a.0, b.0, x0, dx, n) {
                for j in low(a.1, b.1, y0, dy)..high(a.1, b.1, y0, dy, m) {
                    let p = V3 { x: x0 + i as f64 * dx, y: y0 + j as f64 * dy, z: 0.0 };
                    let flat = |p: &(f64, f64)| V3 { x: p.0, y: p.1, z: 0.0 };
                    taken[j * (n + 1) + i] |= aside(p, flat(a), flat(b)) < NEAR;
                }
            }
        }
        for j in 1..m {
            let y = y0 + j as f64 * dy;
            let mut hits: Vec<f64> = sides
                .iter()
                .filter(|[a, b]| (a.1 > y) != (b.1 > y))
                .map(|[a, b]| a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1))
                .collect();
            hits.sort_by(f64::total_cmp);
            for i in 1..n {
                let x = x0 + i as f64 * dx;
                if !taken[j * (n + 1) + i] && hits.partition_point(|h| *h < x) % 2 == 1 {
                    let (u, v) = (su.back(x - 8.0), sv.back(y - 8.0));
                    dots.push(Dot { u, v, p: map.point(u, v), pole: false });
                    places.push((x, y));
                }
            }
        }
    }
    let corners = places.iter().enumerate().map(|(index, p)| Corner { at: Point2::new(p.0, p.1), index }).collect();
    let mut conflicts = 0;
    let net = ConstrainedDelaunayTriangulation::<Corner>::try_bulk_load_cdt(corners, edges, |_| conflicts += 1).ok()?;
    // Triangles that are not divided by a border are all inside or all outside.
    let mut state = vec![0u8; net.num_all_faces()];
    let mut inside = Vec::new();
    for face in net.inner_faces() {
        if state[face.fix().index()] != 0 {
            continue;
        }
        let mut group = vec![face];
        state[face.fix().index()] = 1;
        let mut next = 0;
        while conflicts == 0 && next < group.len() {
            for e in group[next].adjacent_edges() {
                let other = e.rev().face();
                if let (false, Some(f)) = (e.is_constraint_edge(), other.as_inner()) {
                    let s = &mut state[f.fix().index()];
                    if *s == 0 {
                        *s = 1;
                        group.push(f);
                    }
                }
            }
            next += 1;
        }
        // The largest one is the best to ask.
        let probe = group.iter().max_by(|a, b| a.area().total_cmp(&b.area()))?;
        let c = probe.center();
        if is_inside(&sides, c.x, c.y) {
            inside.extend(group.iter().map(|f| f.vertices().map(|v| v.data().index)));
        }
    }
    let sign = if same { 1.0 } else { -1.0 };
    let normals: Vec<V3> = dots.iter().map(|d| if d.pole { V3::ZERO } else { map.normal(d.u, d.v) * sign }).collect();
    let mut piece = Piece::default();
    for mut t in inside {
        let [a, b, c] = t.map(|i| dots[i]);
        let front = (b.p - a.p).cross(c.p - a.p);
        if a.p == b.p || b.p == c.p || a.p == c.p {
            continue;
        }
        let mut n = t.map(|i| normals[i]);
        // A pole has as many directions as there are ways to it, and some
        // surfaces have places without any.
        for k in 0..3 {
            if n[k] == V3::ZERO {
                let (d, e, f) = (dots[t[k]], dots[t[(k + 1) % 3]], dots[t[(k + 2) % 3]]);
                let v = d.v * 0.9 + (e.v + f.v) * 0.05;
                n[k] = map.normal((e.u + f.u) / 2.0, v) * sign;
            }
        }
        let sum = n[0] + n[1] + n[2];
        let flat = front.or(sum);
        if front.dot(sum) < 0.0 {
            t.swap(1, 2);
            n.swap(1, 2);
        }
        let flat = if flat.dot(sum) < 0.0 { -flat } else { flat };
        piece.triangles.push(t.map(|i| i as u32));
        piece.normals.push(n.map(|n| pack(n.or(flat))));
    }
    piece.points = dots.iter().map(|d| d.p).collect();
    (!piece.triangles.is_empty()).then_some(piece)
}

fn attempt(face: &Face, detail: &Detail, swap: bool) -> Result<Option<Piece>, bool> {
    let map = Map::new(face.surface, swap);
    let mut rings = Vec::new();
    for points in &face.loops {
        let mut points = points.clone();
        points.dedup();
        while points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        // A point alone has no meaning here.
        if points.len() < 2 {
            continue;
        }
        // On the map the face is always to the left.
        if face.same == swap {
            points.reverse();
        }
        let Some(mut ring) = draw(&map, &points, true) else { continue };
        if ring.turns.0 != 0 && ring.dots.iter().any(|d| d.pole) {
            if let Some(other) = draw(&map, &points, false).filter(|r| r.turns.0 == 0) {
                ring = other;
            }
        }
        rings.push(ring);
    }
    let sideways = rings.iter().any(|r| r.turns.1 != 0);
    if !swap && sideways && rings.iter().all(|r| r.turns.0 == 0) {
        return Err(true);
    }
    rings.retain(|r| r.dots.len() > 2 || r.turns != (0, 0));
    Ok(arrange(&map, rings, face.order, detail).and_then(|borders| fill(&map, &borders, detail, face.same)))
}

/// The triangles of a face; nothing if it is too broken.
pub fn cut(face: &Face, detail: &Detail) -> Option<Piece> {
    // Poles have to be at the ends of the second parameter.
    let swap = face.surface.poles(1).is_empty() && !face.surface.poles(0).is_empty();
    match attempt(face, detail, swap) {
        Ok(piece) => piece,
        Err(swap) => attempt(face, detail, swap).ok().flatten(),
    }
}

/// A part of a curve between two points.
pub struct Edge {
    /// Nothing if it is simply straight.
    curve: Option<Curve>,
    from: f64,
    to: f64,
    ends: [V3; 2],
}

impl Edge {
    pub fn straight(a: V3, b: V3) -> Edge {
        Edge { curve: None, from: 0.0, to: 1.0, ends: [a, b] }
    }

    /// The part of a curve from one point to another, along its direction or
    /// against it. If both points are the same it is the whole curve.
    pub fn new(curve: Curve, a: V3, b: V3, same: bool) -> Edge {
        if let Curve::Line(..) = curve {
            return Edge::straight(a, b);
        }
        let (from, mut to) = (curve.find(a), curve.find(b));
        if let Some(period) = curve.period() {
            let ahead = (to - from).rem_euclid(period);
            let ahead = if ahead < 1e-9 * period || a == b { period } else { ahead };
            let back = if period - ahead < 1e-9 * period { period } else { period - ahead };
            to = if same { from + ahead } else { from - back };
        }
        Edge { curve: Some(curve), from, to, ends: [a, b] }
    }

    /// A curve between two values of its parameter.
    pub fn part(curve: Curve, from: f64, to: f64) -> Edge {
        let ends = [curve.at(from)[0], curve.at(to)[0]];
        Edge { curve: Some(curve), from, to, ends }
    }

    pub fn ends(&self) -> [V3; 2] {
        self.ends
    }

    fn is_straight(&self) -> bool {
        self.curve.is_none()
    }

    pub fn points(&self, detail: &Detail) -> Vec<V3> {
        let [a, b] = self.ends;
        let Some(curve) = &self.curve else { return vec![a, b] };
        let mut out = match (curve, curve.domain()) {
            // Going over the end of a closed curve means to begin again.
            (Curve::Circle(..), _) | (_, None) => curve.points(self.from, self.to, detail),
            (_, Some((low, high))) if self.to > high + 1e-9 * (high - low) => {
                let mut out = curve.points(self.from, high, detail);
                out.extend(curve.points(low, self.to - (high - low), detail).drain(1..));
                out
            }
            (_, Some((low, high))) if self.to < low - 1e-9 * (high - low) => {
                let mut out = curve.points(self.from, low, detail);
                out.extend(curve.points(high, self.to + (high - low), detail).drain(1..));
                out
            }
            _ => curve.points(self.from, self.to, detail),
        };
        // The ends are the same for all edges that meet there.
        let last = out.len() - 1;
        out[0] = a;
        out[last] = b;
        out
    }

    pub fn space(&self) -> Space {
        let mut space = Space::of(self.ends);
        if let Some(curve) = &self.curve {
            (1..8).for_each(|i| space.add(curve.at(self.from + (self.to - self.from) * i as f64 / 8.0)[0]));
        }
        space
    }
}

/// An edge with its number and whether it is used in its own direction.
pub type Side = (Arc<Edge>, u64, bool);

/// The points of an edge with its number.
type Line = (u64, Arc<Vec<V3>>);

/// A face before it is cut.
pub struct Shape {
    pub surface: Surface,
    pub same: bool,
    pub loops: Vec<Vec<Side>>,
    pub color: Option<Color>,
    pub order: Order,
}

impl Shape {
    pub fn space(&self) -> Space {
        let mut space = Space::default();
        for (edge, ..) in self.loops.iter().flatten() {
            let s = edge.space();
            space.add(s.min);
            space.add(s.max);
        }
        if let (true, [Some(u), Some(v)]) = (self.loops.iter().all(Vec::is_empty), self.surface.domain()) {
            for i in 0..25 {
                let at = |(a, b): (f64, f64), i: usize| a + (b - a) * i as f64 / 5.0;
                space.add(self.surface.point(at(u, i % 5), at(v, i / 5)));
            }
        }
        space
    }

    /// There is no room between the borders: they go back the way they came.
    fn is_nothing(&self) -> bool {
        self.loops.iter().all(|sides| {
            if let [(a, ..), (b, ..)] = &sides[..] {
                let size = a.space().size().len().max(b.space().size().len());
                let detail = Detail { gap: 1e-3 * size, angle: 0.1 };
                let (a, b) = (a.points(&detail), b.points(&detail));
                let near = |p: V3, line: &[V3]| line.windows(2).any(|w| p.far_from(w[0], w[1]) <= 2e-3 * size);
                return a.iter().all(|p| near(*p, &b)) && b.iter().all(|p| near(*p, &a));
            }
            let line: Vec<V3> = sides.iter().map(|(e, _, forward)| e.ends()[!*forward as usize]).collect();
            let sum = (1..line.len()).map(|i| (line[i - 1] - line[0]).cross(line[i] - line[0])).fold(V3::ZERO, |a, b| a + b);
            let size = Space::of(line.iter().copied()).size().len();
            sides.iter().all(|s| s.0.is_straight()) && sum.len() <= 1e-9 * size * size
        }) && !self.loops.is_empty()
    }

    /// Some programs write sides that go against the others. They are turned so
    /// that each begins where the one before it ends.
    fn ways(sides: &[Side]) -> Vec<bool> {
        let given: Vec<bool> = sides.iter().map(|s| s.2).collect();
        let ends = |i: usize, way: bool| {
            let [a, b] = sides[i].0.ends();
            if way { [a, b] } else { [b, a] }
        };
        let gaps = |ways: &[bool]| -> f64 {
            let next = |i: usize| (i + 1) % sides.len();
            (0..sides.len()).map(|i| (ends(i, ways[i])[1] - ends(next(i), ways[next(i)])[0]).len()).sum()
        };
        let before = gaps(&given);
        let size = Space::of(sides.iter().flat_map(|s| s.0.ends())).size().len();
        if sides.len() < 2 || before <= 0.01 * size {
            return given;
        }
        let follow = |first: bool| {
            let mut ways = vec![first];
            for i in 1..sides.len() {
                let end = ends(i - 1, ways[i - 1])[1];
                let far = |way: bool| (ends(i, way)[0] - end).len();
                ways.push(if far(!given[i]) < far(given[i]) { !given[i] } else { given[i] });
            }
            ways
        };
        let (one, two) = (follow(given[0]), follow(!given[0]));
        let best = if gaps(&two) < 0.5 * gaps(&one) { two } else { one };
        if gaps(&best) <= 0.01 * before { best } else { given }
    }

    /// The triangles of the face, and its edges with their numbers.
    fn cut(&self, detail: &Detail, known: &mut HashMap<u64, Arc<Vec<V3>>>) -> (Option<Piece>, Vec<Line>) {
        let mut edges = Vec::new();
        let mut loops = Vec::new();
        for sides in &self.loops {
            let mut line: Vec<V3> = Vec::new();
            for ((edge, id, _), forward) in sides.iter().zip(Self::ways(sides)) {
                let points = known.entry(*id).or_insert_with(|| Arc::new(edge.points(detail))).clone();
                match forward {
                    true => line.extend(&points[..points.len() - 1]),
                    false => line.extend(points[1..].iter().rev()),
                }
                edges.push((*id, points));
            }
            loops.push(line);
        }
        // An edge that a face has twice is only where its surface is cut open.
        let twice = |id: u64| edges.iter().filter(|e| e.0 == id).count() > 1;
        let shown = edges.iter().filter(|e| !twice(e.0)).cloned().collect();
        (cut(&Face { surface: &self.surface, same: self.same, loops, order: self.order }, detail), shown)
    }
}

/// Does many pieces of work on all processors. The results come in the order of
/// the pieces; when it is stopped, some are missing.
pub fn parallel<T: Send, C: Default>(count: usize, stop: &AtomicBool, work: impl Fn(usize, &mut C) -> T + Sync) -> Vec<T> {
    const PART: usize = 16;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(count.div_ceil(PART)).max(1);
    let next = AtomicUsize::new(0);
    let run = || {
        let mut out = Vec::new();
        let mut cache = C::default();
        loop {
            let start = next.fetch_add(PART, Ordering::Relaxed);
            if start >= count || stop.load(Ordering::Relaxed) {
                return out;
            }
            out.extend((start..(start + PART).min(count)).map(|i| (i, work(i, &mut cache))));
        }
    };
    let mut all = if threads == 1 {
        run()
    } else {
        std::thread::scope(|s| {
            let running: Vec<_> = (0..threads).map(|_| s.spawn(run)).collect();
            running.into_iter().flat_map(|r| r.join().unwrap_or_default()).collect()
        })
    };
    all.sort_unstable_by_key(|r| r.0);
    all.into_iter().map(|r| r.1).collect()
}

/// Cuts bodies, each made of several faces. What cannot be cut is counted.
/// `color` finds the number of a material.
pub fn bodies(bodies: &[Vec<Shape>], stop: &AtomicBool, usual: u32, mut color: impl FnMut(Color) -> u32) -> (Vec<Piece>, usize) {
    let total: usize = bodies.iter().map(Vec::len).sum();
    // The more there is to see, the less exact it has to be.
    let (angle, gap): (f64, f64) = match total {
        0..4_000 => (7.5, 0.0003),
        4_000..20_000 => (10.0, 0.0006),
        20_000..80_000 => (15.0, 0.001),
        _ => (20.0, 0.002),
    };
    let jobs: Vec<(usize, usize)> = bodies.iter().enumerate().flat_map(|(i, b)| (0..b.len()).map(move |j| (i, j))).collect();
    let spaces = parallel(jobs.len(), stop, |n, _: &mut ()| bodies[jobs[n].0][jobs[n].1].space());
    let mut whole = vec![Space::default(); bodies.len()];
    for ((i, _), s) in jobs.iter().zip(&spaces).filter(|(_, s)| !s.is_empty() && s.min.is_finite() && s.max.is_finite()) {
        whole[*i].add(s.min);
        whole[*i].add(s.max);
    }
    let details: Vec<Detail> =
        whole.iter().map(|s| Detail { gap: (s.size().len() * gap).max(1e-9), angle: angle.to_radians() }).collect();
    // Edges have the same numbers only in the same body.
    type Known = (usize, HashMap<u64, Arc<Vec<V3>>>);
    let pieces = parallel(jobs.len(), stop, |n, known: &mut Known| {
        let (i, j) = jobs[n];
        if known.0 != i || known.1.len() > 10_000 {
            *known = (i, HashMap::new());
        }
        // One broken face must not spoil the others.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| bodies[i][j].cut(&details[i], &mut known.1))).unwrap_or_default()
    });
    let mut out: Vec<Piece> = bodies.iter().map(|_| Piece::default()).collect();
    let mut seen = HashSet::new();
    let mut lost = 0;
    for ((i, j), (piece, edges)) in jobs.iter().zip(pieces) {
        let body = &mut out[*i];
        if let Some(piece) = piece {
            let first = body.points.len() as u32;
            body.points.extend(piece.points);
            body.materials.extend(std::iter::repeat_n(bodies[*i][*j].color.map_or(usual, &mut color), piece.triangles.len()));
            body.triangles.extend(piece.triangles.iter().map(|t| t.map(|p| p + first)));
            body.normals.extend(piece.normals);
        } else if !bodies[*i][*j].is_nothing() {
            lost += 1;
        }
        for (id, line) in edges {
            if seen.insert((*i, id)) {
                let first = body.points.len() as u32;
                body.points.extend(&line[..]);
                body.lines.extend((1..line.len() as u32).map(|k| [first + k - 1, first + k]));
            }
        }
    }
    (out, lost)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::geom::{v3, Frame};
    use crate::mesh::unpack;
    use crate::nurbs;
    use crate::surface::{Curve, Free};
    use std::f64::consts::{PI, TAU};

    const FINE: Detail = Detail { gap: 0.002, angle: 0.12 };

    pub fn area(p: &Piece) -> f64 {
        let of = |t: &[u32; 3]| {
            let [a, b, c] = t.map(|i| p.points[i as usize]);
            (b - a).cross(c - a).len() / 2.0
        };
        p.triangles.iter().map(of).sum()
    }

    /// Every triangle looks in the direction of its corners.
    fn check(face: &Face, want: f64, outside: impl Fn(V3) -> V3) {
        let p = cut(face, &FINE).expect("a face");
        let got = area(&p);
        assert!((got / want - 1.0).abs() < 0.01, "area {got} instead of {want} on {:?}", face.surface);
        for (t, n) in p.triangles.iter().zip(&p.normals) {
            let [a, b, c] = t.map(|i| p.points[i as usize]);
            let flat = (b - a).cross(c - a).or(V3::ZERO);
            let middle = (a + b + c) * (1.0 / 3.0);
            assert!(flat.dot(outside(middle)) > 0.7 || flat == V3::ZERO, "{a:?} {b:?} {c:?} on {:?}", face.surface);
            assert!(n.iter().all(|n| V3::from(unpack(*n)).dot(flat) > 0.5 || flat == V3::ZERO));
        }
    }

    fn circle(z: f64, r: f64, back: bool) -> Vec<V3> {
        let n = 60;
        let mut out: Vec<V3> = (0..n).map(|i| (i as f64 / n as f64 * TAU).sin_cos()).map(|(s, c)| v3(r * c, r * s, z)).collect();
        if back {
            out.reverse();
        }
        out
    }

    fn away(p: V3) -> V3 {
        v3(p.x, p.y, 0.0).or(V3::ZERO)
    }

    #[test]
    fn planes_with_holes() {
        let square = vec![v3(-5.0, -5.0, 0.0), v3(5.0, -5.0, 0.0), v3(5.0, 5.0, 0.0), v3(-5.0, 5.0, 0.0)];
        let s = Surface::Plane(Frame::HERE);
        let want = 100.0 - PI * 4.0;
        check(&Face { surface: &s, same: true, loops: vec![square.clone(), circle(0.0, 2.0, true)], order: Order::Sides }, want, |_| V3::Z);
        // The holes turn the wrong way.
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false), square.clone()], order: Order::Sides }, want, |_| V3::Z);
        let back: Vec<V3> = square.into_iter().rev().collect();
        check(&Face { surface: &s, same: false, loops: vec![back], order: Order::Sides }, 100.0, |_| -V3::Z);
    }

    fn piece(surface: Surface, sides: Vec<(Edge, bool)>) -> (f64, usize) {
        let sides = sides.into_iter().enumerate().map(|(i, (e, way))| (Arc::new(e), i as u64, way)).collect();
        let shape = Shape { surface, same: true, loops: vec![sides], color: None, order: Order::Sides };
        let (pieces, lost) = bodies(&[vec![shape]], &AtomicBool::new(false), 0, |_| 0);
        (area(&pieces[0]), lost)
    }

    #[test]
    fn sides_that_go_the_wrong_way() {
        let arc = |z: f64| Edge::new(Curve::Circle(Frame { o: v3(0.0, 0.0, z), ..Frame::HERE }, 2.0, 2.0), v3(2.0, 0.0, z), v3(-2.0, 0.0, z), true);
        let line = |x: f64| Edge::straight(v3(x, 0.0, 0.0), v3(x, 0.0, 5.0));
        for ways in [[true, true, false, false], [false, true, true, false], [true, false, false, true]] {
            let sides = [arc(0.0), line(-2.0), arc(5.0), line(2.0)].into_iter().zip(ways).collect();
            let (area, lost) = piece(Surface::Cylinder(Frame::HERE, 2.0), sides);
            assert!((area / (PI * 2.0 * 5.0) - 1.0).abs() < 0.01 && lost == 0, "{ways:?}: {area}, {lost}");
        }
    }

    #[test]
    fn nothing_is_not_lost() {
        let arc = || Edge::new(Curve::Circle(Frame::HERE, 2.0, 2.0), v3(2.0, 0.0, 0.0), v3(0.0, 2.0, 0.0), true);
        assert_eq!(piece(Surface::Plane(Frame::HERE), vec![(arc(), true), (arc(), false)]), (0.0, 0));
        let line = Edge::straight(v3(2.0, 0.0, 0.0), v3(0.0, 2.0, 0.0));
        let (area, lost) = piece(Surface::Plane(Frame::HERE), vec![(arc(), true), (line, false)]);
        assert!((area - (PI - 2.0)).abs() < 0.02 && lost == 0, "{area}, {lost}");
    }

    #[test]
    fn cylinders() {
        let s = Surface::Cylinder(Frame::HERE, 2.0);
        let want = TAU * 2.0 * 5.0;
        // Two circles; from outside the lower one goes to the right.
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false), circle(5.0, 2.0, true)], order: Order::Sides }, want, away);
        check(&Face { surface: &s, same: false, loops: vec![circle(0.0, 2.0, true), circle(5.0, 2.0, false)], order: Order::Sides }, want, |p| -away(p));
        // One line with a seam that is used twice.
        let mut line = circle(0.0, 2.0, false);
        line.push(v3(2.0, 0.0, 0.0));
        line.push(v3(2.0, 0.0, 5.0));
        line.extend(circle(5.0, 2.0, true));
        line.push(v3(2.0, 0.0, 5.0));
        let mut turned = line.clone();
        turned.pop();
        check(&Face { surface: &s, same: true, loops: vec![line], order: Order::Sides }, want, away);
        // A window in the wall, just where the map would be cut.
        let at = |a: f64, z: f64| v3(2.0 * a.cos(), 2.0 * a.sin(), z);
        let mut window: Vec<V3> = (0..=8).map(|i| at(-0.4 + i as f64 * 0.1, 1.0)).collect();
        window.extend((0..=8).map(|i| at(0.4 - i as f64 * 0.1, 3.0)));
        window.reverse();
        let loops = vec![circle(0.0, 2.0, false), window, circle(5.0, 2.0, true)];
        check(&Face { surface: &s, same: true, loops, order: Order::Sides }, want - 0.8 * 2.0 * 2.0, away);
        // A half of it, through the place where the angle jumps.
        let mut half: Vec<V3> = (0..=30).map(|i| at(PI / 2.0 + i as f64 * PI / 30.0, 0.0)).collect();
        half.extend((0..=30).map(|i| at(PI * 1.5 - i as f64 * PI / 30.0, 5.0)));
        check(&Face { surface: &s, same: true, loops: vec![half], order: Order::Sides }, want / 2.0, away);
    }

    #[test]
    fn cones() {
        // The top is at 4, the radius at the bottom is 2.
        let s = Surface::Cone(Frame::HERE, 2.0, -0.5);
        let side = 20f64.sqrt();
        let up = |p: V3| (away(p) + V3::Z * 0.5).or(V3::Z);
        let top = v3(0.0, 0.0, 4.0);
        let whole = PI * 2.0 * side;
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false)], order: Order::Sides }, whole, up);
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false), vec![top]], order: Order::Sides }, whole, up);
        let mut line = circle(0.0, 2.0, false);
        line.extend([v3(2.0, 0.0, 0.0), top]);
        check(&Face { surface: &s, same: true, loops: vec![line], order: Order::Sides }, whole, up);
        // Only a quarter with the top.
        let mut part: Vec<V3> = (0..=15).map(|i| (i as f64 * PI / 30.0).sin_cos()).map(|(s, c)| v3(2.0 * c, 2.0 * s, 0.0)).collect();
        part.push(top);
        check(&Face { surface: &s, same: true, loops: vec![part], order: Order::Sides }, whole / 4.0, up);
    }

    #[test]
    fn balls() {
        let s = Surface::Sphere(Frame::HERE, 3.0);
        let whole = 4.0 * PI * 9.0;
        let out = |p: V3| p.or(V3::ZERO);
        check(&Face { surface: &s, same: true, loops: vec![], order: Order::Sides }, whole, out);
        check(&Face { surface: &s, same: false, loops: vec![vec![v3(0.0, 0.0, 3.0)]], order: Order::Sides }, whole, |p| -out(p));
        // The seam from pole to pole and back.
        let arc: Vec<V3> = (0..=30).map(|i| (-PI / 2.0 + i as f64 * PI / 30.0).sin_cos()).map(|(s, c)| v3(3.0 * c, 0.0, 3.0 * s)).collect();
        let mut seam = arc.clone();
        seam[0] = v3(0.0, 0.0, -3.0);
        seam[30] = v3(0.0, 0.0, 3.0);
        let mut line = seam.clone();
        line.extend(seam.iter().rev().skip(1));
        line.pop();
        check(&Face { surface: &s, same: true, loops: vec![line], order: Order::Sides }, whole, out);
        // The upper half.
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 3.0, false)], order: Order::Sides }, whole / 2.0, out);
        // A half with a vertical border, which goes through both poles.
        for shift in [0.0, 0.5] {
            let ring: Vec<V3> = (0..60).map(|i| ((i as f64 + shift) * TAU / 60.0).sin_cos()).map(|(s, c)| v3(0.0, 3.0 * c, 3.0 * s)).collect();
            check(&Face { surface: &s, same: true, loops: vec![ring.clone()], order: Order::Sides }, whole / 2.0, out);
            let back = ring.into_iter().rev().collect();
            check(&Face { surface: &s, same: true, loops: vec![back], order: Order::Sides }, whole / 2.0, out);
        }
        // Everything but a small round hole on the side.
        let r = 0.5f64;
        let far = (9.0 - r * r).sqrt();
        let hole: Vec<V3> = (0..40).map(|i| (i as f64 * TAU / 40.0).sin_cos()).map(|(s, c)| v3(far, r * s, r * c)).collect();
        let cap = TAU * 3.0 * (3.0 - far);
        check(&Face { surface: &s, same: true, loops: vec![hole.clone()], order: Order::Sides }, whole - cap, out);
        check(&Face { surface: &s, same: true, loops: vec![hole.into_iter().rev().collect()], order: Order::Sides }, cap, out);
    }

    #[test]
    fn rings() {
        let s = Surface::Torus(Frame::HERE, 5.0, 1.0);
        let whole = 4.0 * PI * PI * 5.0;
        let out = |p: V3| (p - away(p) * 5.0).or(V3::ZERO);
        check(&Face { surface: &s, same: true, loops: vec![], order: Order::Sides }, whole, out);
        // The outer half lies between two large circles, the inner one, too.
        let outer = PI * TAU * (5.0 + 2.0 / PI);
        check(&Face { surface: &s, same: true, loops: vec![circle(-1.0, 5.0, false), circle(1.0, 5.0, true)], order: Order::Sides }, outer, out);
        check(&Face { surface: &s, same: true, loops: vec![circle(-1.0, 5.0, true), circle(1.0, 5.0, false)], order: Order::Sides }, whole - outer, out);
        // A quarter of a pipe lies between two small ones.
        let small = |a: f64, back: bool| {
            let mut c: Vec<V3> = (0..40)
                .map(|i| (i as f64 * TAU / 40.0).sin_cos())
                .map(|(s, c)| v3((5.0 + c) * a.cos(), (5.0 + c) * a.sin(), s))
                .collect();
            if back {
                c.reverse();
            }
            c
        };
        check(&Face { surface: &s, same: true, loops: vec![small(0.0, true), small(PI / 2.0, false)], order: Order::Sides }, whole / 4.0, out);
        check(&Face { surface: &s, same: true, loops: vec![small(0.0, false), small(PI / 2.0, true)], order: Order::Sides }, whole * 0.75, out);
    }

    #[test]
    fn free_surfaces() {
        // A pipe of control points; the seam is where it begins.
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let round = [(1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (-1.0, 1.0), (-1.0, 0.0), (-1.0, -1.0), (0.0, -1.0), (1.0, -1.0), (1.0, 0.0)];
        let knots = vec![0.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 4.0];
        let weights: Vec<Vec<f64>> = (0..9).map(|i| vec![if i % 2 == 1 { q } else { 1.0 }; 2]).collect();
        let pipe = |top: f64| {
            let rows: Vec<Vec<V3>> = round.iter().map(|(x, y)| vec![v3(2.0 * x, 2.0 * y, 0.0), v3(top * x, top * y, 5.0)]).collect();
            let s = nurbs::Surface::new((2, 1), (knots.clone(), vec![0.0, 0.0, 1.0, 1.0]), &rows, Some(&weights)).unwrap();
            Surface::Nurbs(Box::new(Free::new(s)))
        };
        let s = pipe(2.0);
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false), circle(5.0, 2.0, true)], order: Order::Sides }, TAU * 10.0, away);
        // The same way to write a cone.
        let s = pipe(0.0);
        let want = PI * 2.0 * 29f64.sqrt();
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false)], order: Order::Sides }, want, away);
        // A saddle without an edge of its own has its natural borders.
        let rows = [vec![v3(0.0, 0.0, 0.0), v3(0.0, 4.0, 2.0)], vec![v3(4.0, 0.0, 2.0), v3(4.0, 4.0, 0.0)]];
        let even = || vec![0.0, 0.0, 1.0, 1.0];
        let s = Surface::Nurbs(Box::new(Free::new(nurbs::Surface::new((1, 1), (even(), even()), &rows, None).unwrap())));
        let p = cut(&Face { surface: &s, same: true, loops: vec![rows[0].iter().rev().chain(&rows[1]).copied().collect()], order: Order::Sides }, &FINE).unwrap();
        assert!(p.triangles.len() > 50 && (area(&p) - 17.4).abs() < 0.5, "{} {}", p.triangles.len(), area(&p));
    }

    #[test]
    fn curves_that_are_turned() {
        let line = Curve::Part(Box::new(Curve::Line(v3(2.0, 0.0, 0.0), v3(0.0, 0.0, 5.0))), 0.0, 1.0);
        let s = Surface::Revolution(line, Frame::HERE);
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false), circle(5.0, 2.0, true)], order: Order::Sides }, TAU * 10.0, away);
        let s = Surface::Extrusion(Curve::Circle(Frame::HERE, 2.0, 2.0), V3::Z);
        check(&Face { surface: &s, same: true, loops: vec![circle(0.0, 2.0, false), circle(5.0, 2.0, true)], order: Order::Sides }, TAU * 10.0, away);
    }
}
