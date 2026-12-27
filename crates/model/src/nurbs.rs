//! Smooth curves and surfaces that are given by control points.

use crate::geom::{Space, V3};

/// The highest degree that is known, much more than anybody uses.
const DEGREE: usize = 25;
/// A point with its weight.
type Point = [f64; 4];

fn heavy(p: V3, w: f64) -> Point {
    [p.x * w, p.y * w, p.z * w, w]
}

fn light(p: Point) -> V3 {
    let w = if p[3] == 0.0 { 1.0 } else { p[3] };
    V3 { x: p[0] / w, y: p[1] / w, z: p[2] / w }
}

/// Whether knots fit to a number of control points.
fn fits(degree: usize, knots: &[f64], count: usize) -> bool {
    (1..=DEGREE).contains(&degree)
        && count > degree
        && knots.len() == count + degree + 1
        && knots.windows(2).all(|k| k[0] <= k[1])
        && knots.iter().all(|k| k.is_finite())
        && knots[degree] < knots[count]
}

/// Knots where every control point has the same part, for formats that leave
/// them out.
pub fn even_knots(degree: usize, count: usize, clamped: bool) -> Vec<f64> {
    (0..count + degree + 1)
        .map(|i| if clamped { i.clamp(degree, count) as f64 - degree as f64 } else { i as f64 - degree as f64 })
        .collect()
}

fn span(degree: usize, knots: &[f64], count: usize, t: f64) -> usize {
    let n = knots[..=count].partition_point(|k| *k <= t);
    // Empty spans at the end do not count.
    let mut n = n.clamp(degree + 1, count) - 1;
    while n > degree && knots[n] >= knots[n + 1] {
        n -= 1;
    }
    n
}

/// The share of the control points and its first two derivatives.
type Shares = [[f64; DEGREE + 1]; 3];

fn shares(degree: usize, knots: &[f64], i: usize, t: f64) -> Shares {
    // The share of the points for every lower degree is needed on the way.
    let mut ndu = [[0.0; DEGREE + 1]; DEGREE + 1];
    let (mut left, mut right) = ([0.0; DEGREE + 1], [0.0; DEGREE + 1]);
    ndu[0][0] = 1.0;
    for j in 1..=degree {
        left[j] = t - knots[i + 1 - j];
        right[j] = knots[i + j] - t;
        let mut saved = 0.0;
        for r in 0..j {
            ndu[j][r] = right[r + 1] + left[j - r];
            let part = if ndu[j][r] == 0.0 { 0.0 } else { ndu[r][j - 1] / ndu[j][r] };
            ndu[r][j] = saved + right[r + 1] * part;
            saved = left[j - r] * part;
        }
        ndu[j][j] = saved;
    }
    let mut out = [[0.0; DEGREE + 1]; 3];
    for j in 0..=degree {
        out[0][j] = ndu[j][degree];
    }
    for r in 0..=degree {
        let mut a = [[0.0; 4]; 2];
        a[0][0] = 1.0;
        let (mut s1, mut s2) = (0, 1);
        for k in 1..=2.min(degree) {
            let mut d = 0.0;
            let pk = degree - k;
            let div = |x: f64, y: f64| if y == 0.0 { 0.0 } else { x / y };
            if r >= k {
                a[s2][0] = div(a[s1][0], ndu[pk + 1][r - k]);
                d = a[s2][0] * ndu[r - k][pk];
            }
            let j1 = if r + 1 >= k { 1 } else { k - r };
            let j2 = if r <= pk + 1 { k - 1 } else { degree - r };
            for j in j1..=j2 {
                a[s2][j] = div(a[s1][j] - a[s1][j - 1], ndu[pk + 1][r + j - k]);
                d += a[s2][j] * ndu[r + j - k][pk];
            }
            if r <= pk {
                a[s2][k] = div(-a[s1][k - 1], ndu[pk + 1][r]);
                d += a[s2][k] * ndu[r][pk];
            }
            out[k][r] = d;
            (s1, s2) = (s2, s1);
        }
    }
    let mut factor = degree as f64;
    for k in 1..=2.min(degree) {
        out[k][..=degree].iter_mut().for_each(|v| *v *= factor);
        factor *= (degree - k) as f64;
    }
    out
}

#[derive(Clone, Debug)]
pub struct Curve {
    degree: usize,
    knots: Vec<f64>,
    points: Vec<Point>,
}

impl Curve {
    pub fn new(degree: usize, knots: Vec<f64>, points: &[V3], weights: Option<&[f64]>) -> Option<Curve> {
        if !fits(degree, &knots, points.len()) || weights.is_some_and(|w| w.len() != points.len()) {
            return None;
        }
        let weight = |i: usize| weights.map_or(1.0, |w| w[i]);
        let points = points.iter().enumerate().map(|(i, p)| heavy(*p, weight(i))).collect();
        Some(Curve { degree, knots, points })
    }

    pub fn domain(&self) -> (f64, f64) {
        (self.knots[self.degree], self.knots[self.points.len()])
    }

    /// The inner knots, where the curve may change its character.
    pub fn breaks(&self) -> Vec<f64> {
        let mut out = self.knots[self.degree..=self.points.len()].to_vec();
        out.dedup();
        out
    }

    /// The place and the first two derivatives.
    pub fn at(&self, t: f64) -> [V3; 3] {
        let (a, b) = self.domain();
        let t = t.clamp(a, b);
        let i = span(self.degree, &self.knots, self.points.len(), t);
        let n = shares(self.degree, &self.knots, i, t);
        let sum = |k: usize| {
            let mut s = [0.0; 4];
            for j in 0..=self.degree {
                let p = self.points[i - self.degree + j];
                (0..4).for_each(|c| s[c] += n[k][j] * p[c]);
            }
            s
        };
        divide([sum(0), sum(1), sum(2)])
    }

    pub fn shaped(&self, change: impl Fn(V3) -> V3) -> Curve {
        let points = self.points.iter().map(|p| heavy(change(light(*p)), p[3])).collect();
        Curve { points, ..self.clone() }
    }
}

/// Derivatives without the weights.
fn divide(s: [Point; 3]) -> [V3; 3] {
    let v = |p: Point| V3 { x: p[0], y: p[1], z: p[2] };
    let w = if s[0][3] == 0.0 { 1.0 } else { 1.0 / s[0][3] };
    let p = v(s[0]) * w;
    let d = (v(s[1]) - p * s[1][3]) * w;
    let dd = (v(s[2]) - d * (2.0 * s[1][3]) - p * s[2][3]) * w;
    [p, d, dd]
}

#[derive(Clone, Debug)]
pub struct Surface {
    degree: (usize, usize),
    knots: (Vec<f64>, Vec<f64>),
    count: (usize, usize),
    /// One row for every value of the first parameter.
    points: Vec<Point>,
}

/// A place on a surface with its derivatives.
#[derive(Clone, Copy, Debug, Default)]
pub struct Local {
    pub p: V3,
    pub u: V3,
    pub v: V3,
    pub uu: V3,
    pub uv: V3,
    pub vv: V3,
}

impl Surface {
    pub fn new(degree: (usize, usize), knots: (Vec<f64>, Vec<f64>), rows: &[Vec<V3>], weights: Option<&[Vec<f64>]>) -> Option<Surface> {
        let count = (rows.len(), rows.first()?.len());
        let good = fits(degree.0, &knots.0, count.0)
            && fits(degree.1, &knots.1, count.1)
            && rows.iter().all(|r| r.len() == count.1)
            && weights.is_none_or(|w| w.len() == count.0 && w.iter().all(|r| r.len() == count.1));
        if !good {
            return None;
        }
        let weight = |i: usize, j: usize| weights.map_or(1.0, |w| w[i][j]);
        let points = rows.iter().enumerate().flat_map(|(i, r)| r.iter().enumerate().map(move |(j, p)| heavy(*p, weight(i, j))));
        Some(Surface { degree, knots, count, points: points.collect() })
    }

    pub fn domain(&self) -> [(f64, f64); 2] {
        [(self.knots.0[self.degree.0], self.knots.0[self.count.0]), (self.knots.1[self.degree.1], self.knots.1[self.count.1])]
    }

    pub fn breaks(&self) -> [Vec<f64>; 2] {
        let cut = |knots: &[f64], degree: usize, count: usize| {
            let mut out = knots[degree..=count].to_vec();
            out.dedup();
            out
        };
        [cut(&self.knots.0, self.degree.0, self.count.0), cut(&self.knots.1, self.degree.1, self.count.1)]
    }

    pub fn degrees(&self) -> (usize, usize) {
        self.degree
    }

    pub fn local(&self, u: f64, v: f64) -> Local {
        let [(u0, u1), (v0, v1)] = self.domain();
        let (u, v) = (u.clamp(u0, u1), v.clamp(v0, v1));
        let (p, q) = self.degree;
        let i = span(p, &self.knots.0, self.count.0, u);
        let j = span(q, &self.knots.1, self.count.1, v);
        let nu = shares(p, &self.knots.0, i, u);
        let nv = shares(q, &self.knots.1, j, v);
        // Sums over the second parameter for each of its derivatives.
        let mut s = [[[0.0; 4]; 3]; 3];
        for a in 0..=p {
            let row = (i - p + a) * self.count.1 + j - q;
            let mut part = [[0.0; 4]; 3];
            for b in 0..=q {
                let point = self.points[row + b];
                for (k, part) in part.iter_mut().enumerate() {
                    (0..4).for_each(|c| part[c] += nv[k][b] * point[c]);
                }
            }
            for k in 0..3 {
                for l in 0..3 - k {
                    (0..4).for_each(|c| s[k][l][c] += nu[k][a] * part[l][c]);
                }
            }
        }
        let [point, du, duu] = divide([s[0][0], s[1][0], s[2][0]]);
        let [_, dv, dvv] = divide([s[0][0], s[0][1], s[0][2]]);
        let w = if s[0][0][3] == 0.0 { 1.0 } else { 1.0 / s[0][0][3] };
        let mixed = V3 { x: s[1][1][0], y: s[1][1][1], z: s[1][1][2] };
        let duv = (mixed - dv * s[1][0][3] - du * s[0][1][3] - point * s[1][1][3]) * w;
        Local { p: point, u: du, v: dv, uu: duu, uv: duv, vv: dvv }
    }

    pub fn space(&self) -> Space {
        Space::of(self.points.iter().map(|p| light(*p)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::v3;

    /// A quarter of a circle with the radius 1.
    fn quarter() -> Curve {
        let points = [v3(1.0, 0.0, 0.0), v3(1.0, 1.0, 0.0), v3(0.0, 1.0, 0.0)];
        Curve::new(2, vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0], &points, Some(&[1.0, 0.5f64.sqrt(), 1.0])).unwrap()
    }

    #[test]
    fn a_circle() {
        let c = quarter();
        for i in 0..=10 {
            let [p, d, dd] = c.at(i as f64 / 10.0);
            assert!((p.len() - 1.0).abs() < 1e-12 && d.dot(p).abs() < 1e-12);
            // The curvature of a circle.
            assert!((d.cross(dd).len() / d.len().powi(3) - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn derivatives() {
        let points: Vec<V3> = (0..7).map(|i| v3(i as f64, (i * i % 5) as f64, (i % 3) as f64)).collect();
        let c = Curve::new(3, vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.5, 4.0, 5.0, 5.0, 5.0, 5.0], &points, None).unwrap();
        assert_eq!((c.domain(), c.breaks()), ((0.0, 5.0), vec![0.0, 1.0, 1.5, 4.0, 5.0]));
        assert!(c.at(0.0)[0].far(points[0]) < 1e-12 && c.at(5.0)[0].far(points[6]) < 1e-12);
        let h = 1e-5;
        for t in [0.3, 1.2, 3.0, 4.7] {
            let [p, d, dd] = c.at(t);
            let (a, b) = (c.at(t - h)[0], c.at(t + h)[0]);
            assert!(d.far((b - a) * (0.5 / h)) < 1e-6 && dd.far((a + b - p * 2.0) * (1.0 / h / h)) < 1e-3);
        }
        assert!(Curve::new(3, vec![0.0; 11], &points, None).is_none());
        assert!(Curve::new(3, even_knots(3, 7, true), &points, None).is_some());
    }

    #[test]
    fn surface_derivatives() {
        let rows: Vec<Vec<V3>> = (0..4).map(|i| (0..5).map(|j| v3(i as f64, j as f64, (i * j % 4) as f64)).collect()).collect();
        let weights: Vec<Vec<f64>> = (0..4).map(|i| (0..5).map(|j| 1.0 + (i + 2 * j) as f64 / 10.0).collect()).collect();
        let s = Surface::new((2, 3), (even_knots(2, 4, true), even_knots(3, 5, true)), &rows, Some(&weights)).unwrap();
        let h = 1e-5;
        let l = s.local(0.7, 1.3);
        let at = |u: f64, v: f64| s.local(0.7 + u * h, 1.3 + v * h).p;
        assert!(l.u.far((at(1.0, 0.0) - at(-1.0, 0.0)) * (0.5 / h)) < 1e-6);
        assert!(l.v.far((at(0.0, 1.0) - at(0.0, -1.0)) * (0.5 / h)) < 1e-6);
        assert!(l.vv.far((at(0.0, 1.0) + at(0.0, -1.0) - l.p * 2.0) * (1.0 / h / h)) < 1e-3);
        assert!(l.uv.far((at(1.0, 1.0) - at(1.0, -1.0) - at(-1.0, 1.0) + at(-1.0, -1.0)) * (0.25 / h / h)) < 1e-3);
    }
}
