//! Vectors and placements in space.

use std::ops::{Add, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

pub const fn v3(x: f64, y: f64, z: f64) -> V3 {
    V3 { x, y, z }
}

impl Add for V3 {
    type Output = V3;
    fn add(self, o: V3) -> V3 {
        v3(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for V3 {
    type Output = V3;
    fn sub(self, o: V3) -> V3 {
        v3(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl Neg for V3 {
    type Output = V3;
    fn neg(self) -> V3 {
        v3(-self.x, -self.y, -self.z)
    }
}

impl Mul<f64> for V3 {
    type Output = V3;
    fn mul(self, k: f64) -> V3 {
        v3(self.x * k, self.y * k, self.z * k)
    }
}

impl V3 {
    pub const ZERO: V3 = v3(0.0, 0.0, 0.0);
    pub const X: V3 = v3(1.0, 0.0, 0.0);
    pub const Y: V3 = v3(0.0, 1.0, 0.0);
    pub const Z: V3 = v3(0.0, 0.0, 1.0);

    pub fn dot(self, o: V3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn cross(self, o: V3) -> V3 {
        v3(self.y * o.z - self.z * o.y, self.z * o.x - self.x * o.z, self.x * o.y - self.y * o.x)
    }

    pub fn len(self) -> f64 {
        self.dot(self).sqrt()
    }

    pub fn far(self, o: V3) -> f64 {
        (self - o).len()
    }

    /// How far it is to the nearest point between two others.
    pub fn far_from(self, a: V3, b: V3) -> f64 {
        let along = b - a;
        let t = (self - a).dot(along) / along.dot(along).max(1e-300);
        self.far(a + along * t.clamp(0.0, 1.0))
    }

    /// The same direction with the length of 1; nothing for a point.
    pub fn unit(self) -> Option<V3> {
        let len = self.len();
        (len > 1e-300 && len.is_finite()).then(|| self * (1.0 / len))
    }

    pub fn or(self, other: V3) -> V3 {
        self.unit().unwrap_or(other)
    }

    /// Any direction square to this one.
    pub fn side(self) -> V3 {
        let (x, y, z) = (self.x.abs(), self.y.abs(), self.z.abs());
        let axis = if x <= y && x <= z { V3::X } else if y <= z { V3::Y } else { V3::Z };
        (axis - self * (self.dot(axis) / self.dot(self).max(1e-300))).or(V3::X)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    pub fn mix(self, o: V3, t: f64) -> V3 {
        self * (1.0 - t) + o * t
    }

    pub fn f32(self) -> [f32; 3] {
        [self.x as f32, self.y as f32, self.z as f32]
    }
}

impl From<[f32; 3]> for V3 {
    fn from(p: [f32; 3]) -> V3 {
        v3(p[0] as f64, p[1] as f64, p[2] as f64)
    }
}

impl From<[f64; 3]> for V3 {
    fn from(p: [f64; 3]) -> V3 {
        v3(p[0], p[1], p[2])
    }
}

/// A placement: three directions and the origin. The directions may be of any
/// length, so it may also stretch or mirror.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: V3,
    pub y: V3,
    pub z: V3,
    pub o: V3,
}

impl Default for Frame {
    fn default() -> Frame {
        Frame::HERE
    }
}

impl Frame {
    pub const HERE: Frame = Frame { x: V3::X, y: V3::Y, z: V3::Z, o: V3::ZERO };

    /// The usual way to give a placement: the axis and roughly the direction
    /// of the first of the others.
    pub fn new(o: V3, axis: Option<V3>, first: Option<V3>) -> Frame {
        let z = axis.and_then(V3::unit).unwrap_or(V3::Z);
        let first = first.unwrap_or(if z.x.abs() > 0.999_999 { V3::Y } else { V3::X });
        let x = (first - z * first.dot(z)).unit().filter(|x| x.is_finite()).unwrap_or(z.side());
        Frame { x, y: z.cross(x), z, o }
    }

    pub fn moved(o: V3) -> Frame {
        Frame { o, ..Frame::HERE }
    }

    pub fn scaled(x: f64, y: f64, z: f64) -> Frame {
        Frame { x: V3::X * x, y: V3::Y * y, z: V3::Z * z, o: V3::ZERO }
    }

    /// Turned around an axis through the origin.
    pub fn turned(axis: V3, angle: f64) -> Frame {
        let Some(k) = axis.unit() else { return Frame::HERE };
        let (sin, cos) = angle.sin_cos();
        let turn = |v: V3| v * cos + k.cross(v) * sin + k * (k.dot(v) * (1.0 - cos));
        Frame { x: turn(V3::X), y: turn(V3::Y), z: turn(V3::Z), o: V3::ZERO }
    }

    /// From a quaternion.
    pub fn quaternion(x: f64, y: f64, z: f64, w: f64) -> Frame {
        let len = (x * x + y * y + z * z).sqrt();
        Frame::turned(v3(x, y, z), 2.0 * len.atan2(w))
    }

    /// From a matrix that stands in 16 numbers, one column after another.
    pub fn columns(m: &[f64]) -> Option<Frame> {
        let at = |i: usize| v3(m[i], m[i + 1], m[i + 2]);
        (m.len() >= 16).then(|| Frame { x: at(0), y: at(4), z: at(8), o: at(12) })
    }

    pub fn turn(&self, v: V3) -> V3 {
        self.x * v.x + self.y * v.y + self.z * v.z
    }

    pub fn point(&self, p: V3) -> V3 {
        self.turn(p) + self.o
    }

    /// First the other placement, then this one.
    pub fn then(&self, inner: &Frame) -> Frame {
        Frame { x: self.turn(inner.x), y: self.turn(inner.y), z: self.turn(inner.z), o: self.point(inner.o) }
    }

    pub fn volume(&self) -> f64 {
        self.x.cross(self.y).dot(self.z)
    }

    pub fn inverse(&self) -> Option<Frame> {
        let d = self.volume();
        if !(d.abs() > 1e-300 && d.is_finite()) {
            return None;
        }
        let (a, b, c) = (self.y.cross(self.z) * (1.0 / d), self.z.cross(self.x) * (1.0 / d), self.x.cross(self.y) * (1.0 / d));
        let turn = Frame { x: v3(a.x, b.x, c.x), y: v3(a.y, b.y, c.y), z: v3(a.z, b.z, c.z), o: V3::ZERO };
        Some(Frame { o: -turn.turn(self.o), ..turn })
    }

    /// The coordinates of a point in a placement whose directions are square to
    /// each other and have the length of 1.
    pub fn local(&self, p: V3) -> V3 {
        let d = p - self.o;
        v3(d.dot(self.x), d.dot(self.y), d.dot(self.z))
    }

    pub fn is_here(&self) -> bool {
        *self == Frame::HERE
    }
}

/// The space that something takes.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    pub min: V3,
    pub max: V3,
}

impl Default for Space {
    fn default() -> Space {
        let far = f64::INFINITY;
        Space { min: v3(far, far, far), max: v3(-far, -far, -far) }
    }
}

impl Space {
    pub fn add(&mut self, p: V3) {
        self.min = v3(self.min.x.min(p.x), self.min.y.min(p.y), self.min.z.min(p.z));
        self.max = v3(self.max.x.max(p.x), self.max.y.max(p.y), self.max.z.max(p.z));
    }

    pub fn of(points: impl IntoIterator<Item = V3>) -> Space {
        let mut space = Space::default();
        points.into_iter().for_each(|p| space.add(p));
        space
    }

    pub fn is_empty(&self) -> bool {
        !(self.min.x <= self.max.x)
    }

    pub fn middle(&self) -> V3 {
        if self.is_empty() { V3::ZERO } else { (self.min + self.max) * 0.5 }
    }

    pub fn size(&self) -> V3 {
        if self.is_empty() { V3::ZERO } else { self.max - self.min }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placements() {
        let f = Frame::new(v3(1.0, 2.0, 3.0), Some(v3(0.0, 1.0, 0.0)), Some(v3(1.0, 5.0, 0.0)));
        assert_eq!((f.x, f.y, f.z), (V3::X, v3(0.0, 0.0, -1.0), V3::Y));
        let p = v3(4.0, -5.0, 6.0);
        assert!(f.local(f.point(p)).far(p) < 1e-12);
        let g = Frame { x: v3(2.0, 0.0, 0.0), y: v3(1.0, 3.0, 0.0), ..Frame::moved(v3(7.0, 8.0, 9.0)) };
        assert!(g.inverse().unwrap().point(g.point(p)).far(p) < 1e-12);
        assert!(f.then(&g).point(p).far(f.point(g.point(p))) < 1e-12);
        assert!(Frame::scaled(1.0, 0.0, 1.0).inverse().is_none());
        // A direction along the axis is of no use.
        let odd = Frame::new(V3::ZERO, Some(V3::X), Some(V3::X));
        assert!(odd.x.dot(V3::X).abs() < 1e-12 && (odd.volume() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn turns() {
        let q = std::f64::consts::FRAC_PI_4;
        for f in [Frame::turned(V3::Z, 2.0 * q), Frame::quaternion(0.0, 0.0, q.sin(), q.cos())] {
            assert!(f.point(V3::X).far(V3::Y) < 1e-12 && f.point(V3::Y).far(-V3::X) < 1e-12);
        }
    }
}
