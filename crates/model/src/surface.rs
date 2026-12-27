//! The curves and the surfaces that solid bodies are made of.

use crate::geom::{v3, Frame, V3};
use crate::nurbs::{self, Local};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::sync::OnceLock;

/// How exact curved things are drawn.
#[derive(Clone, Copy, Debug)]
pub struct Detail {
    /// The largest distance between a curve and its straight parts.
    pub gap: f64,
    /// The largest angle between two of them.
    pub angle: f64,
}

impl Detail {
    /// The angle of one part of a circle.
    fn step(&self, r: f64) -> f64 {
        let by_gap = 2.0 * (1.0 - (self.gap / r.abs().max(1e-300)).min(1.0)).acos();
        by_gap.clamp(self.angle / 8.0, self.angle)
    }

    /// Parts of a curve for one unit of its parameter.
    fn density(&self, d: V3, bend: f64) -> f64 {
        // Two rules: the distance and the angle, but tiny parts need no angle.
        let by_gap = (bend / (8.0 * self.gap)).sqrt();
        let by_angle = bend / d.len().max(1e-300) / self.angle;
        by_gap.max(by_angle.min(by_gap * 8.0))
    }
}

#[derive(Clone, Debug)]
pub enum Curve {
    /// A point and a direction; its length is one unit of the parameter.
    Line(V3, V3),
    /// Also ellipses: the second number is the half of the other axis.
    Circle(Frame, f64, f64),
    Parabola(Frame, f64),
    Hyperbola(Frame, f64, f64),
    /// A unit of the parameter for every part.
    Chain(Vec<V3>),
    Nurbs(nurbs::Curve),
    /// A part of a curve from one parameter to another, maybe backwards. The
    /// parameter of the part goes from 0 to 1.
    Part(Box<Curve>, f64, f64),
    /// Curves one after another, with a unit of the parameter for each.
    Joined(Vec<Curve>),
}

impl Curve {
    /// The place and the first two derivatives.
    pub fn at(&self, t: f64) -> [V3; 3] {
        match self {
            Curve::Line(o, d) => [*o + *d * t, *d, V3::ZERO],
            Curve::Circle(f, a, b) => {
                let (sin, cos) = t.sin_cos();
                let (x, y) = (f.x * *a, f.y * *b);
                [f.o + x * cos + y * sin, y * cos - x * sin, -(x * cos + y * sin)]
            }
            Curve::Parabola(f, k) => {
                [f.o + f.x * (k * t * t) + f.y * (2.0 * k * t), f.x * (2.0 * k * t) + f.y * (2.0 * k), f.x * (2.0 * k)]
            }
            Curve::Hyperbola(f, a, b) => {
                let (sin, cos) = (t.sinh(), t.cosh());
                let (x, y) = (f.x * *a, f.y * *b);
                [f.o + x * cos + y * sin, x * sin + y * cos, x * cos + y * sin]
            }
            Curve::Chain(points) => {
                let i = (t.max(0.0) as usize).min(points.len() - 2);
                let d = points[i + 1] - points[i];
                [points[i] + d * (t - i as f64), d, V3::ZERO]
            }
            Curve::Nurbs(n) => n.at(t),
            Curve::Part(c, a, b) => {
                let k = b - a;
                let [p, d, dd] = c.at(a + k * t);
                [p, d * k, dd * (k * k)]
            }
            Curve::Joined(list) => {
                let i = (t.max(0.0) as usize).min(list.len() - 1);
                let c = &list[i];
                let (a, b) = c.domain().unwrap_or((0.0, 1.0));
                let k = b - a;
                let [p, d, dd] = c.at(a + k * (t - i as f64));
                [p, d * k, dd * (k * k)]
            }
        }
    }

    /// Where the parameter begins and ends, if it does.
    pub fn domain(&self) -> Option<(f64, f64)> {
        match self {
            Curve::Line(..) | Curve::Parabola(..) | Curve::Hyperbola(..) => None,
            Curve::Circle(..) => Some((0.0, TAU)),
            Curve::Chain(points) => Some((0.0, points.len() as f64 - 1.0)),
            Curve::Nurbs(n) => Some(n.domain()),
            Curve::Part(..) => Some((0.0, 1.0)),
            Curve::Joined(list) => Some((0.0, list.len() as f64)),
        }
    }

    /// The curve in another place.
    pub fn shaped(&self, f: &Frame) -> Curve {
        if f.is_here() {
            return self.clone();
        }
        match self {
            Curve::Line(o, d) => Curve::Line(f.point(*o), f.turn(*d)),
            Curve::Circle(at, a, b) => Curve::Circle(f.then(at), *a, *b),
            Curve::Parabola(at, k) => Curve::Parabola(f.then(at), *k),
            Curve::Hyperbola(at, a, b) => Curve::Hyperbola(f.then(at), *a, *b),
            Curve::Chain(points) => Curve::Chain(points.iter().map(|p| f.point(*p)).collect()),
            Curve::Nurbs(n) => Curve::Nurbs(n.shaped(|p| f.point(p))),
            Curve::Part(c, a, b) => Curve::Part(Box::new(c.shaped(f)), *a, *b),
            Curve::Joined(list) => Curve::Joined(list.iter().map(|c| c.shaped(f)).collect()),
        }
    }

    /// The length of the parameter after which the curve is the same again.
    pub fn period(&self) -> Option<f64> {
        if let Curve::Circle(..) = self {
            return Some(TAU);
        }
        let (a, b) = self.domain()?;
        let (p, q, m) = (self.at(a)[0], self.at(b)[0], self.at((a + b) / 2.0)[0]);
        (p.far(q) <= 1e-6 * p.far(m)).then_some(b - a)
    }

    /// Places between which the curve is smooth and not too complicated.
    fn breaks(&self) -> Vec<f64> {
        match self {
            Curve::Chain(points) => (0..points.len()).map(|i| i as f64).collect(),
            Curve::Nurbs(n) => n.breaks(),
            Curve::Part(c, a, b) => {
                let (from, to) = (a.min(*b), a.max(*b));
                let inner = c.breaks().into_iter().filter(|t| *t > from && *t < to);
                let mut out: Vec<f64> = [from].into_iter().chain(inner).chain([to]).map(|t| (t - a) / (b - a)).collect();
                if b < a {
                    out.reverse();
                }
                out
            }
            Curve::Joined(list) => {
                let part = |(i, c): (usize, &Curve)| {
                    let (a, b) = c.domain().unwrap_or((0.0, 1.0));
                    let inner = c.breaks();
                    inner.into_iter().map(move |t| i as f64 + (t - a) / (b - a)).collect::<Vec<_>>()
                };
                let mut out: Vec<f64> = list.iter().enumerate().flat_map(part).collect();
                out.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
                out
            }
            Curve::Circle(..) => (0..=8).map(|i| i as f64 * TAU / 8.0).collect(),
            _ => Vec::new(),
        }
    }

    /// Some values of the parameter all over the curve, to begin a search with.
    fn samples(&self) -> Vec<f64> {
        let breaks = self.breaks();
        let parts = (200 / breaks.len().max(1)).clamp(2, 12);
        let mut out: Vec<f64> =
            breaks.windows(2).flat_map(|w| (0..parts).map(|i| w[0] + (w[1] - w[0]) * i as f64 / parts as f64)).collect();
        out.extend(breaks.last());
        out
    }

    /// The parameter of the place that is the nearest one after a change of the
    /// space, which is given for a place and a direction there.
    fn nearest(&self, target: V3, hint: Option<f64>, change: impl Fn(V3, V3) -> (V3, V3)) -> f64 {
        let (target, _) = change(target, V3::ZERO);
        let domain = self.domain();
        let period = self.period();
        let gap = |t: f64| change(self.at(t)[0], V3::ZERO).0.far(target);
        let refine = |mut t: f64| {
            let mut best = (gap(t), t);
            for _ in 0..20 {
                let [p, d, _] = self.at(t);
                let (p, d) = change(p, d);
                let square = d.dot(d);
                if square < 1e-300 {
                    break;
                }
                let step = (target - p).dot(d) / square;
                let mut next = t + step;
                if let Some((a, b)) = domain {
                    next = match period {
                        Some(p) => a + (next - a).rem_euclid(p),
                        None => next.clamp(a, b),
                    };
                }
                let moved = (next - t).abs();
                t = next;
                let g = gap(t);
                if g < best.0 {
                    best = (g, t);
                }
                if moved < 1e-13 * (1.0 + t.abs()) {
                    break;
                }
            }
            best
        };
        if domain.is_none() {
            return refine(hint.unwrap_or(0.0)).1;
        }
        // The last place is usually near.
        let size = self.at(domain.unwrap().0)[0].far(self.at((domain.unwrap().0 + domain.unwrap().1) / 2.0)[0]);
        if let Some(t) = hint {
            let (g, t) = refine(t);
            if g < 1e-5 * size {
                return t;
            }
        }
        let mut list: Vec<(f64, f64)> = self.samples().into_iter().map(|t| (gap(t), t)).collect();
        list.sort_by(|a, b| a.0.total_cmp(&b.0));
        let found = list.iter().take(4).map(|(_, t)| refine(*t)).min_by(|a, b| a.0.total_cmp(&b.0));
        found.map_or(0.0, |f| f.1)
    }

    /// The parameter of a point of the curve.
    pub fn find(&self, p: V3) -> f64 {
        match self {
            Curve::Line(o, d) => (p - *o).dot(*d) / d.dot(*d).max(1e-300),
            Curve::Circle(f, a, b) => {
                let l = f.local(p);
                (l.y / b).atan2(l.x / a).rem_euclid(TAU)
            }
            Curve::Parabola(f, k) => f.local(p).y / (2.0 * k),
            Curve::Hyperbola(f, _, b) => (f.local(p).y / b).asinh(),
            _ => {
                // Most ends of edges are ends of curves.
                let (a, b) = self.domain().unwrap_or((0.0, 1.0));
                let (from, to) = (self.at(a)[0].far(p), self.at(b)[0].far(p));
                let t = self.nearest(p, None, |p, d| (p, d));
                let gap = self.at(t)[0].far(p);
                match from.min(to) <= gap * 1.000_001 + 1e-12 {
                    true => if from <= to { a } else { b },
                    false => t,
                }
            }
        }
    }

    /// Points of the curve from one parameter to another.
    pub fn points(&self, from: f64, to: f64, detail: &Detail) -> Vec<V3> {
        let at = |t: f64| self.at(t)[0];
        match self {
            Curve::Line(..) => vec![at(from), at(to)],
            Curve::Circle(_, a, b) => {
                let step = detail.step(a.abs().max(b.abs()));
                let n = ((to - from).abs() / step - 1e-6).ceil().clamp(1.0, 1000.0) as usize;
                (0..=n).map(|i| at(from + (to - from) * i as f64 / n as f64)).collect()
            }
            Curve::Chain(points) => {
                let (low, high) = (from.min(to), from.max(to));
                let inner = (0..points.len()).filter(|i| (*i as f64) > low + 1e-9 && (*i as f64) < high - 1e-9);
                let mut out: Vec<V3> = inner.map(|i| points[i]).collect();
                if to < from {
                    out.reverse();
                }
                out.insert(0, at(from));
                out.push(at(to));
                out
            }
            _ => {
                let (low, high) = (from.min(to), from.max(to));
                let inner = self.breaks().into_iter().filter(|t| *t > low + 1e-12 && *t < high - 1e-12);
                let mut marks: Vec<f64> = [low].into_iter().chain(inner).chain([high]).collect();
                if to < from {
                    marks.reverse();
                }
                let mut out = vec![at(from)];
                for w in marks.windows(2) {
                    let start = self.at(w[0]);
                    let end = self.at(w[1]);
                    self.divide((w[0], start), (w[1], end), detail, 0, &mut out);
                    out.push(end[0]);
                }
                out
            }
        }
    }

    fn divide(&self, a: (f64, [V3; 3]), b: (f64, [V3; 3]), detail: &Detail, depth: usize, out: &mut Vec<V3>) {
        let chord = b.1[0] - a.1[0];
        let t = (a.0 + b.0) / 2.0;
        let middle = self.at(t);
        // The middle and two more places, as a curve may cross its chord.
        let away = |p: V3| {
            let d = p - a.1[0];
            match chord.unit() {
                Some(c) => (d - c * d.dot(c)).len(),
                None => d.len(),
            }
        };
        let quarter = |k: f64| away(self.at(a.0 + (b.0 - a.0) * k)[0]);
        let gap = away(middle[0]).max(quarter(0.25)).max(quarter(0.75));
        let turn = |x: V3, y: V3| match (x.unit(), y.unit()) {
            (Some(x), Some(y)) => x.dot(y).clamp(-1.0, 1.0).acos(),
            _ => 0.0,
        };
        let angle = turn(a.1[1], middle[1]) + turn(middle[1], b.1[1]);
        // What is much smaller than can be seen is straight.
        let bent = gap > detail.gap || angle > detail.angle * 1.01 && gap > detail.gap / 64.0;
        if bent && depth < 9 {
            let m = (t, middle);
            self.divide(a, m, detail, depth + 1, out);
            out.push(middle[0]);
            self.divide(m, b, detail, depth + 1, out);
        }
    }
}

/// Changes the parameter of a surface so that a unit is one part.
#[derive(Clone, Debug)]
pub struct Scale {
    at: Vec<f64>,
    sum: Vec<f64>,
}

impl Scale {
    /// The same everywhere.
    fn even((a, b): (f64, f64), density: f64) -> Scale {
        let b = if b > a { b } else { a + 1.0 };
        // Even the straight directions have a part.
        Scale { at: vec![a, b], sum: vec![0.0, (density * (b - a)).clamp(1.0, 400.0)] }
    }

    fn of((a, b): (f64, f64), breaks: &[f64], density: impl Fn(f64) -> f64) -> Scale {
        let b = if b > a { b } else { a + 1.0 };
        // A break that is nearly an end would make a part without any length.
        let least = 1e-6 * (b - a);
        let mut at = vec![a];
        for t in breaks {
            if *t > at[at.len() - 1] + least && *t < b - least {
                at.push(*t);
            }
        }
        at.push(b);
        let parts = (24 / at.len()).max(3);
        let mut marks = vec![a];
        for w in at.windows(2) {
            marks.extend((1..=parts).map(|i| w[0] + (w[1] - w[0]) * i as f64 / parts as f64));
        }
        let mut sum = vec![0.0];
        for w in marks.windows(2) {
            let middle = density((w[0] + w[1]) / 2.0).max(density(w[0] + (w[1] - w[0]) * 0.1)).max(density(w[1] - (w[1] - w[0]) * 0.1));
            sum.push(sum[sum.len() - 1] + (middle * (w[1] - w[0])).max(1e-3 / marks.len() as f64));
        }
        // Not less than one part and not more than can be drawn.
        let whole = sum[sum.len() - 1];
        let k = whole.clamp(1.0, 250.0) / whole;
        sum.iter_mut().for_each(|s| *s *= k);
        Scale { at: marks, sum }
    }

    fn change(from: &[f64], to: &[f64], t: f64) -> f64 {
        let i = from.partition_point(|x| *x <= t).clamp(1, from.len() - 1);
        let (a, b) = (from[i - 1], from[i]);
        to[i - 1] + (to[i] - to[i - 1]) * (t - a) / (b - a)
    }

    pub fn part(&self, t: f64) -> f64 {
        Scale::change(&self.at, &self.sum, t)
    }

    pub fn back(&self, x: f64) -> f64 {
        Scale::change(&self.sum, &self.at, x)
    }
}

#[derive(Debug)]
pub enum Surface {
    Plane(Frame),
    Cylinder(Frame, f64),
    /// The radius at the origin and how much it grows for a unit of the axis.
    Cone(Frame, f64, f64),
    Sphere(Frame, f64),
    Torus(Frame, f64, f64),
    Extrusion(Curve, V3),
    /// A curve and the axis it is turned around.
    Revolution(Curve, Frame),
    Nurbs(Box<Free>),
    Offset(Box<Surface>, f64),
}

#[derive(Debug)]
pub struct Free {
    surface: nurbs::Surface,
    periods: [Option<f64>; 2],
    /// Where a border is only a point: for the smallest and the largest value of
    /// both parameters.
    poles: [[Option<V3>; 2]; 2],
    size: f64,
    /// Places all over the surface, to begin a search with.
    grid: OnceLock<Vec<(f64, f64, V3)>>,
}

impl Free {
    pub fn new(surface: nurbs::Surface) -> Free {
        let [(u0, u1), (v0, v1)] = surface.domain();
        let size = surface.space().size().len();
        let near = |a: V3, b: V3| a.far(b) <= 1e-6 * size;
        let steps = |k: usize| (0..=16).map(move |i| (i as f64 + if i % 16 == 0 { 0.0 } else { 0.03 * k as f64 }) / 16.0);
        let at = |u: f64, v: f64| surface.local(u0 + (u1 - u0) * u, v0 + (v1 - v0) * v).p;
        let closed_u = steps(1).all(|t| near(at(0.0, t), at(1.0, t)));
        let closed_v = steps(1).all(|t| near(at(t, 0.0), at(t, 1.0)));
        let pole = |place: &dyn Fn(f64) -> V3| {
            let first = place(0.0);
            steps(1).all(|t| near(place(t), first)).then_some(first)
        };
        let poles = [
            [pole(&|t| at(0.0, t)), pole(&|t| at(1.0, t))],
            [pole(&|t| at(t, 0.0)), pole(&|t| at(t, 1.0))],
        ];
        let periods = [closed_u.then_some(u1 - u0), closed_v.then_some(v1 - v0)];
        Free { surface, periods, poles, size, grid: OnceLock::new() }
    }

    fn grid(&self) -> &[(f64, f64, V3)] {
        self.grid.get_or_init(|| {
            let marks = |breaks: &[f64], degree: usize| -> Vec<f64> {
                let parts = (40 / breaks.len()).clamp(1, degree + 2);
                let mut out: Vec<f64> =
                    breaks.windows(2).flat_map(|w| (0..parts).map(|i| w[0] + (w[1] - w[0]) * i as f64 / parts as f64)).collect();
                out.extend(breaks.last());
                out
            };
            let [bu, bv] = self.surface.breaks();
            let (du, dv) = self.surface.degrees();
            let (us, vs) = (marks(&bu, du), marks(&bv, dv));
            us.iter().flat_map(|u| vs.iter().map(|v| (*u, *v, self.surface.local(*u, *v).p))).collect()
        })
    }

    fn refine(&self, p: V3, (mut u, mut v): (f64, f64)) -> (f64, f64, f64) {
        let domain = self.surface.domain();
        let inside = |t: f64, i: usize| {
            let (a, b) = domain[i];
            match self.periods[i] {
                Some(p) => a + (t - a).rem_euclid(p),
                None => t.clamp(a, b),
            }
        };
        let mut best = (f64::INFINITY, u, v);
        for _ in 0..24 {
            let l = self.surface.local(u, v);
            let r = p - l.p;
            let gap = r.len();
            if gap < best.0 {
                best = (gap, u, v);
            }
            if gap < 1e-9 * self.size {
                break;
            }
            let (uu, uv, vv) = (l.u.dot(l.u), l.u.dot(l.v), l.v.dot(l.v));
            let (ru, rv) = (r.dot(l.u), r.dot(l.v));
            let d = uu * vv - uv * uv;
            let (du, dv) = if d > 1e-10 * uu * vv && d > 0.0 {
                ((ru * vv - rv * uv) / d, (rv * uu - ru * uv) / d)
            } else if uu >= vv {
                (ru / uu.max(1e-300), 0.0)
            } else {
                (0.0, rv / vv.max(1e-300))
            };
            // Large steps lead anywhere.
            let limit = |d: f64, i: usize| {
                let most = 0.25 * (domain[i].1 - domain[i].0);
                d.clamp(-most, most)
            };
            let (nu, nv) = (inside(u + limit(du, 0), 0), inside(v + limit(dv, 1), 1));
            let moved = (nu - u).abs() / (domain[0].1 - domain[0].0) + (nv - v).abs() / (domain[1].1 - domain[1].0);
            (u, v) = (nu, nv);
            if moved < 1e-13 {
                break;
            }
        }
        best
    }

    fn find(&self, p: V3, hint: Option<(f64, f64)>) -> (f64, f64) {
        if let Some(hint) = hint {
            let (gap, u, v) = self.refine(p, hint);
            if gap < 1e-6 * self.size {
                return (u, v);
            }
        }
        let mut near: Vec<(f64, f64, f64)> = Vec::new();
        for (u, v, at) in self.grid() {
            let d = at.far(p);
            let place = near.partition_point(|n| n.0 < d);
            if place < 5 {
                near.insert(place, (d, *u, *v));
                near.truncate(5);
            }
        }
        let mut best = (f64::INFINITY, 0.0, 0.0);
        for (_, u, v) in near {
            let found = self.refine(p, (u, v));
            if found.0 < best.0 {
                best = found;
            }
            if best.0 < 1e-7 * self.size {
                break;
            }
        }
        (best.1, best.2)
    }
}

impl Surface {
    /// A place on the surface with its derivatives.
    pub fn local(&self, u: f64, v: f64) -> Local {
        let round = |f: &Frame| {
            let (sin, cos) = u.sin_cos();
            (f.x * cos + f.y * sin, f.y * cos - f.x * sin)
        };
        match self {
            Surface::Plane(f) => Local { p: f.o + f.x * u + f.y * v, u: f.x, v: f.y, ..Default::default() },
            Surface::Cylinder(f, r) => {
                let (out, along) = round(f);
                Local { p: f.o + out * *r + f.z * v, u: along * *r, v: f.z, uu: out * -r, ..Default::default() }
            }
            Surface::Cone(f, r, k) => {
                let (out, along) = round(f);
                let r = r + k * v;
                Local { p: f.o + out * r + f.z * v, u: along * r, v: out * *k + f.z, uu: out * -r, uv: along * *k, ..Default::default() }
            }
            Surface::Sphere(f, r) => {
                let (out, along) = round(f);
                let (sin, cos) = v.sin_cos();
                Local {
                    p: f.o + out * (r * cos) + f.z * (r * sin),
                    u: along * (r * cos),
                    v: out * (-r * sin) + f.z * (r * cos),
                    uu: out * (-r * cos),
                    uv: along * (-r * sin),
                    vv: out * (-r * cos) - f.z * (r * sin),
                }
            }
            Surface::Torus(f, big, r) => {
                let (out, along) = round(f);
                let (sin, cos) = v.sin_cos();
                let wide = big + r * cos;
                Local {
                    p: f.o + out * wide + f.z * (r * sin),
                    u: along * wide,
                    v: out * (-r * sin) + f.z * (r * cos),
                    uu: out * -wide,
                    uv: along * (-r * sin),
                    vv: out * (-r * cos) - f.z * (r * sin),
                }
            }
            Surface::Extrusion(c, d) => {
                let [p, du, duu] = c.at(u);
                Local { p: p + *d * v, u: du, v: *d, uu: duu, ..Default::default() }
            }
            Surface::Revolution(c, f) => {
                let [p, d, dd] = c.at(v);
                let turn = Frame::turned(f.z, u);
                let (p, d, dd) = (turn.turn(p - f.o), turn.turn(d), turn.turn(dd));
                let du = f.z.cross(p);
                Local { p: f.o + p, u: du, v: d, uu: f.z.cross(du), uv: f.z.cross(d), vv: dd }
            }
            Surface::Nurbs(n) => {
                let [(u0, u1), (v0, v1)] = n.surface.domain();
                let inside = |t: f64, p: Option<f64>, (a, b): (f64, f64)| match p {
                    Some(p) if t < a || t > b => a + (t - a).rem_euclid(p),
                    _ => t,
                };
                n.surface.local(inside(u, n.periods[0], (u0, u1)), inside(v, n.periods[1], (v0, v1)))
            }
            Surface::Offset(s, d) => {
                let mut l = s.local(u, v);
                // The derivatives are nearly the same.
                l.p = l.p + s.normal(u, v) * *d;
                l
            }
        }
    }

    pub fn point(&self, u: f64, v: f64) -> V3 {
        self.local(u, v).p
    }

    /// Square to the surface, on the side where both parameters turn left.
    pub fn normal(&self, u: f64, v: f64) -> V3 {
        match self {
            Surface::Offset(s, _) => s.normal(u, v),
            _ => {
                let l = self.local(u, v);
                l.u.cross(l.v).or(V3::ZERO)
            }
        }
    }

    pub fn periods(&self) -> [Option<f64>; 2] {
        match self {
            Surface::Plane(_) => [None, None],
            Surface::Cylinder(..) | Surface::Cone(..) | Surface::Sphere(..) => [Some(TAU), None],
            Surface::Torus(..) => [Some(TAU), Some(TAU)],
            Surface::Extrusion(c, _) => [c.period(), None],
            Surface::Revolution(c, _) => [Some(TAU), c.period()],
            Surface::Nurbs(n) => n.periods,
            Surface::Offset(s, _) => s.periods(),
        }
    }

    /// Where the parameters begin and end by themselves.
    pub fn domain(&self) -> [Option<(f64, f64)>; 2] {
        match self {
            Surface::Plane(_) => [None, None],
            Surface::Cylinder(..) | Surface::Cone(..) => [Some((0.0, TAU)), None],
            Surface::Sphere(..) => [Some((0.0, TAU)), Some((-FRAC_PI_2, FRAC_PI_2))],
            Surface::Torus(..) => [Some((0.0, TAU)), Some((-PI, PI))],
            Surface::Extrusion(c, _) => [c.domain(), None],
            Surface::Revolution(c, _) => [Some((0.0, TAU)), c.domain()],
            Surface::Nurbs(n) => n.surface.domain().map(Some),
            Surface::Offset(s, _) => s.domain(),
        }
    }

    /// The values of a parameter (0: the first one, 1: the second one) where the
    /// surface is only a point.
    pub fn poles(&self, which: usize) -> Vec<(f64, V3)> {
        match self {
            Surface::Cone(f, r, k) if which == 1 && k.abs() > 1e-12 => {
                let v = -r / k;
                vec![(v, f.o + f.z * v)]
            }
            Surface::Sphere(f, r) if which == 1 => vec![(-FRAC_PI_2, f.o - f.z * *r), (FRAC_PI_2, f.o + f.z * *r)],
            Surface::Revolution(c, f) if which == 1 => {
                let Some((a, b)) = c.domain() else { return Vec::new() };
                let size = c.at(a)[0].far(c.at((a + b) / 2.0)[0]);
                let on_axis = |t: &f64| {
                    let l = f.local(c.at(*t)[0]);
                    l.x.hypot(l.y) < 1e-6 * size
                };
                [a, b].into_iter().filter(on_axis).map(|t| (t, c.at(t)[0])).collect()
            }
            Surface::Nurbs(n) => {
                let (a, b) = n.surface.domain()[which];
                [(a, n.poles[which][0]), (b, n.poles[which][1])].into_iter().filter_map(|(t, p)| Some((t, p?))).collect()
            }
            Surface::Offset(s, _) => s.poles(which).into_iter().map(|(t, _)| (t, if which == 1 { self.point(0.3, t) } else { self.point(t, 0.3) })).collect(),
            _ => Vec::new(),
        }
    }

    /// The parameters of a point of the surface.
    pub fn find(&self, p: V3, hint: Option<(f64, f64)>) -> (f64, f64) {
        match self {
            Surface::Plane(f) => {
                let l = f.local(p);
                (l.x, l.y)
            }
            Surface::Cylinder(f, _) => {
                let l = f.local(p);
                (l.y.atan2(l.x), l.z)
            }
            Surface::Cone(f, r, k) => {
                let l = f.local(p);
                // Beyond the top the other half begins.
                let turned = if r + k * l.z < 0.0 { PI } else { 0.0 };
                (l.y.atan2(l.x) + turned, l.z)
            }
            Surface::Sphere(f, _) => {
                let l = f.local(p);
                (l.y.atan2(l.x), l.z.atan2(l.x.hypot(l.y)))
            }
            Surface::Torus(f, big, r) => {
                let l = f.local(p);
                let far = l.x.hypot(l.y);
                // A torus that goes through itself has an inner side.
                let inner = r > big && (far + big).hypot(l.z) - r < 1e-6 * r && ((far - big).hypot(l.z) - r).abs() > 1e-6 * r;
                match inner {
                    true => (l.y.atan2(l.x) + PI, l.z.atan2(-far - big)),
                    false => (l.y.atan2(l.x), l.z.atan2(far - big)),
                }
            }
            Surface::Extrusion(c, d) => {
                let axis = d.or(V3::Z);
                let flat = |v: V3| v - axis * v.dot(axis);
                let u = match c {
                    Curve::Line(o, along) => {
                        let along = flat(*along);
                        flat(p - *o).dot(along) / along.dot(along).max(1e-300)
                    }
                    _ => c.nearest(p, hint.map(|h| h.0), |p, d| (flat(p), flat(d))),
                };
                (u, (p - c.at(u)[0]).dot(*d) / d.dot(*d).max(1e-300))
            }
            Surface::Revolution(c, f) => {
                let change = |p: V3, d: V3| {
                    let l = f.local(p);
                    let far = l.x.hypot(l.y);
                    let turn = v3(d.dot(f.x), d.dot(f.y), d.dot(f.z));
                    let away = if far > 1e-300 { (l.x * turn.x + l.y * turn.y) / far } else { turn.x.hypot(turn.y) };
                    (v3(far, l.z, 0.0), v3(away, turn.z, 0.0))
                };
                let v = c.nearest(p, hint.map(|h| h.1), change);
                let (a, b) = (f.local(p), f.local(c.at(v)[0]));
                (a.y.atan2(a.x) - b.y.atan2(b.x), v)
            }
            Surface::Nurbs(n) => n.find(p, hint),
            Surface::Offset(s, d) => {
                let (mut u, mut v) = s.find(p, hint);
                for _ in 0..3 {
                    (u, v) = s.find(p - s.normal(u, v) * *d, Some((u, v)));
                }
                (u, v)
            }
        }
    }

    /// How the parameters have to be changed so that a part of the surface can
    /// be cut into triangles of the right size.
    pub fn scales(&self, u: (f64, f64), v: (f64, f64), detail: &Detail) -> [Scale; 2] {
        let round = |range: (f64, f64), r: f64| Scale::even(range, 1.0 / detail.step(r));
        let bent = |c: &Curve, range: (f64, f64)| {
            Scale::of(range, &c.breaks(), |t| {
                let [_, d, dd] = c.at(t);
                let side = dd - d * (dd.dot(d) / d.dot(d).max(1e-300));
                detail.density(d, side.len())
            })
        };
        match self {
            // Triangles in a plane may be of any size.
            Surface::Plane(_) => {
                let size = (u.1 - u.0).max(v.1 - v.0).max(1e-300);
                [u, v].map(|(a, _)| Scale { at: vec![a, a + size], sum: vec![0.0, 1.0] })
            }
            Surface::Cylinder(_, r) => [round(u, *r), Scale::even(v, 0.0)],
            Surface::Cone(_, r, k) => [round(u, (r + k * v.0).abs().max((r + k * v.1).abs())), Scale::even(v, 0.0)],
            Surface::Sphere(_, r) => [round(u, *r), round(v, *r)],
            Surface::Torus(_, big, r) => [round(u, big + r), round(v, *r)],
            Surface::Extrusion(c, _) => [bent(c, u), Scale::even(v, 0.0)],
            Surface::Revolution(c, f) => {
                let far = (0..=8).map(|i| {
                    let l = f.local(c.at(v.0 + (v.1 - v.0) * i as f64 / 8.0)[0]);
                    l.x.hypot(l.y)
                });
                [round(u, far.fold(0.0, f64::max)), bent(c, v)]
            }
            Surface::Nurbs(n) => {
                let [bu, bv] = n.surface.breaks();
                let twist = |l: &Local, n: V3| {
                    let whole = l.uv.dot(n).abs() * (u.1 - u.0) * (v.1 - v.0) / (4.0 * detail.gap);
                    whole.sqrt().min(40.0)
                };
                let across = |(a, b): (f64, f64)| (0..=6).map(move |i| a + (b - a) * (i as f64 + 0.01) / 6.02);
                let part = |l: Local, along: V3, bend: V3, size: f64| {
                    let normal = l.u.cross(l.v).or(V3::ZERO);
                    detail.density(along, bend.dot(normal).abs()).max(twist(&l, normal) / size.max(1e-300))
                };
                [
                    Scale::of(u, &bu, |t| {
                        across(v).map(|s| self.local(t, s)).map(|l| part(l, l.u, l.uu, u.1 - u.0)).fold(0.0, f64::max)
                    }),
                    Scale::of(v, &bv, |t| {
                        across(u).map(|s| self.local(s, t)).map(|l| part(l, l.v, l.vv, v.1 - v.0)).fold(0.0, f64::max)
                    }),
                ]
            }
            Surface::Offset(s, _) => s.scales(u, v, detail),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::nurbs::even_knots;

    pub const DETAIL: Detail = Detail { gap: 0.01, angle: 0.2 };

    pub fn wave() -> nurbs::Surface {
        let rows: Vec<Vec<V3>> =
            (0..6).map(|i| (0..5).map(|j| v3(i as f64, j as f64 * 1.5, ((i + j) % 3) as f64 * 0.7)).collect()).collect();
        nurbs::Surface::new((3, 2), (even_knots(3, 6, true), even_knots(2, 5, true)), &rows, None).unwrap()
    }

    #[test]
    fn places_are_found_again() {
        let f = Frame::new(v3(1.0, 2.0, 3.0), Some(v3(1.0, 1.0, 0.3)), Some(V3::Z));
        let points = [v3(3.0, 0.0, 0.0), v3(4.0, 0.5, 1.0), v3(3.0, 0.0, 2.0), v3(5.0, 0.0, 4.0)];
        let curve = nurbs::Curve::new(3, even_knots(3, 4, true), &points, None).unwrap();
        let surfaces = [
            Surface::Plane(f),
            Surface::Cylinder(f, 2.0),
            Surface::Cone(f, 2.0, 0.5),
            Surface::Sphere(f, 2.0),
            Surface::Torus(f, 5.0, 1.0),
            Surface::Extrusion(Curve::Nurbs(curve.clone()), v3(0.3, 2.0, 0.1)),
            Surface::Extrusion(Curve::Circle(f, 2.0, 1.0), f.z * 3.0),
            Surface::Revolution(Curve::Nurbs(curve), Frame::HERE),
            Surface::Nurbs(Box::new(Free::new(wave()))),
            Surface::Offset(Box::new(Surface::Cylinder(f, 2.0)), 0.5),
        ];
        for s in &surfaces {
            for (u, v) in [(0.1, 0.2), (0.5, 0.9), (0.9, 0.4), (0.33, 0.77)] {
                let p = s.point(u, v);
                for hint in [None, Some((u + 0.1, v - 0.1))] {
                    let (a, b) = s.find(p, hint);
                    assert!(s.point(a, b).far(p) < 1e-6, "{s:?} {u} {v}: {a} {b}");
                }
                let (l, h) = (s.local(u, v), 1e-6);
                assert!(l.u.far((s.point(u + h, v) - s.point(u - h, v)) * (0.5 / h)) < 0.6, "{s:?}");
                assert!(l.v.far((s.point(u, v + h) - s.point(u, v - h)) * (0.5 / h)) < 1e-4, "{s:?}");
            }
        }
    }

    #[test]
    fn curves_are_cut_into_parts() {
        let circle = Curve::Circle(Frame::HERE, 10.0, 10.0);
        let points = circle.points(0.0, TAU, &DETAIL);
        // The angle for a distance of 0.01 at a radius of 10 is 0.0894.
        assert_eq!(points.len(), 72);
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let square = [v3(1.0, 0.0, 0.0), v3(1.0, 1.0, 0.0), v3(0.0, 1.0, 0.0), v3(-1.0, 1.0, 0.0), v3(-1.0, 0.0, 0.0)];
        let half = nurbs::Curve::new(2, vec![0.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 2.0], &square.map(|p| p * 10.0), Some(&[1.0, q, 1.0, q, 1.0]));
        let half = Curve::Nurbs(half.unwrap());
        let points = half.points(2.0, 0.0, &DETAIL);
        assert!(points[0].far(v3(-10.0, 0.0, 0.0)) < 1e-9 && points.len() > 30 && points.len() < 80);
        for w in points.windows(2) {
            assert!((10.0 - w[0].mix(w[1], 0.5).len()) < 0.011);
        }
        assert!((half.find(v3(0.0, 10.0, 0.0)) - 1.0).abs() < 1e-9);
        assert_eq!((half.period(), circle.period()), (None, Some(TAU)));
        let part = Curve::Part(Box::new(circle), 1.0, 2.0);
        let all = Curve::Joined(vec![part, Curve::Chain(vec![V3::ZERO, V3::X, V3::Y])]);
        assert_eq!(all.domain(), Some((0.0, 2.0)));
        assert!(all.at(1.5)[0].far(V3::X) < 1e-12 && all.points(0.0, 2.0, &DETAIL).len() > 10);
    }

    #[test]
    fn closed_surfaces_and_their_poles() {
        // Half a circle that is turned around its axis: a ball.
        let half = Curve::Part(Box::new(Curve::Circle(Frame { x: V3::X, y: V3::Z, z: -V3::Y, o: V3::ZERO }, 1.0, 1.0)), -FRAC_PI_2, FRAC_PI_2);
        let ball = Surface::Revolution(half, Frame::HERE);
        let poles = ball.poles(1);
        assert!(poles.len() == 2 && poles[0].1.far(-V3::Z) < 1e-9 && poles[1].1.far(V3::Z) < 1e-9);
        assert!(ball.normal(0.3, 0.5).far(ball.point(0.3, 0.5)) < 1e-9);
        let free = Free::new(wave());
        assert_eq!((free.periods, free.poles), ([None, None], [[None; 2]; 2]));
    }

    #[test]
    fn breaks_next_to_the_ends_do_no_harm() {
        let scale = Scale::of((1.0, 2.0), &[1.0 + 1e-16, 1.5, 1.5, 2.0 - 2e-16], |_| 10.0);
        assert!((scale.part(2.0) - 10.0).abs() < 1e-9 && (scale.back(5.0) - 1.5).abs() < 1e-9);
    }

    #[test]
    fn scales_go_both_ways() {
        let s = Surface::Nurbs(Box::new(Free::new(wave())));
        let scales = s.scales((0.0, 3.0), (0.0, 3.0), &DETAIL);
        for scale in &scales {
            for i in 0..=30 {
                let t = i as f64 / 10.0;
                assert!((scale.back(scale.part(t)) - t).abs() < 1e-9);
            }
        }
        assert!(scales[0].part(3.0) > 4.0);
    }
}
