//! What is drawn on a page: a list of simple things in points, from the upper
//! left corner. Layouts are made of such lists, which can be moved and put into
//! each other.

use crate::fonts::{Face, Letter};
use std::rc::Rc;

/// Red, green, blue and how opaque it is.
pub type Color = [u8; 4];

pub const BLACK: Color = [0, 0, 0, 255];
pub const WHITE: Color = [255, 255, 255, 255];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix(pub [f32; 6]);

impl Matrix {
    pub const ONE: Matrix = Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub fn shift(x: f32, y: f32) -> Matrix {
        Matrix([1.0, 0.0, 0.0, 1.0, x, y])
    }

    pub fn scale(x: f32, y: f32) -> Matrix {
        Matrix([x, 0.0, 0.0, y, 0.0, 0.0])
    }

    /// Clockwise, as the axis goes down.
    pub fn turn(degrees: f32) -> Matrix {
        let (s, c) = degrees.to_radians().sin_cos();
        Matrix([c, s, -s, c, 0.0, 0.0])
    }

    /// First this one, then the other.
    pub fn then(self, o: Matrix) -> Matrix {
        let ([a, b, c, d, e, f], m) = (self.0, o.0);
        Matrix([
            a * m[0] + b * m[2],
            a * m[1] + b * m[3],
            c * m[0] + d * m[2],
            c * m[1] + d * m[3],
            e * m[0] + f * m[2] + m[4],
            e * m[1] + f * m[3] + m[5],
        ])
    }

    /// Does something around a point instead of the corner.
    pub fn around(self, x: f32, y: f32) -> Matrix {
        Matrix::shift(-x, -y).then(self).then(Matrix::shift(x, y))
    }

    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        let m = self.0;
        (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5])
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Move(f32, f32),
    Line(f32, f32),
    Curve([f32; 6]),
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path(pub Vec<Step>);

/// How far the handles of a curve are away in a quarter of a circle.
const ROUND: f32 = 0.552_284_8;

impl Path {
    pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Path {
        Path::polygon(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
    }

    pub fn polygon(points: &[(f32, f32)]) -> Path {
        let mut path = Path::lines(points);
        path.0.push(Step::Close);
        path
    }

    pub fn lines(points: &[(f32, f32)]) -> Path {
        let step = |(i, p): (usize, &(f32, f32))| if i == 0 { Step::Move(p.0, p.1) } else { Step::Line(p.0, p.1) };
        Path(points.iter().enumerate().map(step).collect())
    }

    pub fn ellipse(x: f32, y: f32, w: f32, h: f32) -> Path {
        let mut path = Path::default();
        path.arc(x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0, 0.0, 360.0, false);
        path.0.push(Step::Close);
        path
    }

    /// A rectangle with corners of different roundness, from the upper left one
    /// clockwise.
    pub fn rounded(x: f32, y: f32, w: f32, h: f32, r: [f32; 4]) -> Path {
        let mut path = Path::default();
        let corners = [(x + r[0], y + r[0], 180.0), (x + w - r[1], y + r[1], 270.0), (x + w - r[2], y + h - r[2], 0.0), (x + r[3], y + h - r[3], 90.0)];
        for ((cx, cy, from), r) in corners.into_iter().zip(r) {
            path.arc(cx, cy, r, r, from, 90.0, true);
        }
        path.0.push(Step::Close);
        path
    }

    /// A part of an ellipse, clockwise from the right in degrees. It is joined
    /// with what is there already or begins anew.
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, from: f32, sweep: f32, join: bool) {
        let count = (sweep.abs() / 90.0).ceil().clamp(1.0, 16.0);
        let step = (sweep / count).to_radians();
        let handle = ROUND * (step / 4.0).tan() / (std::f32::consts::PI / 8.0).tan();
        let mut angle = from.to_radians();
        let (s, c) = angle.sin_cos();
        let start = (cx + rx * c, cy + ry * s);
        self.0.push(if join && !self.0.is_empty() { Step::Line(start.0, start.1) } else { Step::Move(start.0, start.1) });
        for _ in 0..count as usize {
            let ((s0, c0), (s1, c1)) = (angle.sin_cos(), (angle + step).sin_cos());
            self.0.push(Step::Curve([
                cx + rx * (c0 - handle * s0),
                cy + ry * (s0 + handle * c0),
                cx + rx * (c1 + handle * s1),
                cy + ry * (s1 - handle * c1),
                cx + rx * c1,
                cy + ry * s1,
            ]));
            angle += step;
        }
    }
}

#[derive(Clone, Debug)]
pub struct Gradient {
    /// From 0 to 1.
    pub stops: Vec<(f32, Color)>,
    /// The line from the first colour to the last one.
    pub line: [f32; 4],
    /// A round gradient goes from the first point of the line to a circle of this
    /// size around the second one.
    pub radius: Option<f32>,
}

#[derive(Clone, Debug)]
pub enum Paint {
    Color(Color),
    /// Where the path lies over itself, there is a hole.
    Odd(Color),
    Gradient(Rc<Gradient>),
}

/// A part of the text with the same looks.
#[derive(Clone)]
pub struct Run {
    pub face: Rc<Face>,
    pub size: f32,
    pub color: Color,
    pub letters: Vec<Letter>,
    /// Added to the width of every letter and of every space.
    pub spread: f32,
    pub stretch: f32,
}

#[derive(Clone)]
pub enum Op {
    /// The text begins at this place of the line it stands on.
    Text(f32, f32, Rc<Run>),
    /// The shadow of a text, which nobody wants to find or to copy.
    Shadow(f32, f32, Rc<Run>),
    Fill(Rc<Path>, Paint),
    /// With the width of the line and the lengths of strokes and gaps.
    Stroke(Rc<Path>, Color, f32, Rc<[f32]>),
    Picture(Rc<Shown>),
    /// Something moved or turned and, maybe, only seen inside of a path.
    Group(Matrix, Option<Rc<Path>>, Rc<[Op]>),
}

/// A picture in a rectangle.
pub struct Shown {
    pub picture: usize,
    pub place: [f32; 4],
    /// What is cut off at the left, the top, the right and the bottom, as
    /// parts of the picture.
    pub cut: [f32; 4],
    pub alpha: u8,
}

impl Op {
    pub fn rect(x: f32, y: f32, w: f32, h: f32, color: Color) -> Op {
        Op::Fill(Rc::new(Path::rect(x, y, w, h)), Paint::Color(color))
    }

    pub fn line(from: (f32, f32), to: (f32, f32), color: Color, width: f32, dashes: &[f32]) -> Op {
        Op::Stroke(Rc::new(Path::lines(&[from, to])), color, width, dashes.into())
    }

    pub fn moved(x: f32, y: f32, ops: impl Into<Rc<[Op]>>) -> Op {
        Op::Group(Matrix::shift(x, y), None, ops.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3
    }

    #[test]
    fn matrices() {
        let m = Matrix::turn(90.0).around(10.0, 10.0);
        assert!(near(m.apply(20.0, 10.0), (10.0, 20.0)));
        let m = Matrix::scale(2.0, 3.0).then(Matrix::shift(1.0, 1.0));
        assert!(near(m.apply(1.0, 1.0), (3.0, 4.0)));
    }

    #[test]
    fn arcs_end_where_they_should() {
        let mut p = Path::default();
        p.arc(0.0, 0.0, 10.0, 20.0, 0.0, 180.0, false);
        let Some(Step::Curve(c)) = p.0.last() else { panic!() };
        assert!(near((c[4], c[5]), (-10.0, 0.0)));
        // The middle of a quarter lies on the ellipse, too.
        let Step::Curve(c) = p.0[1] else { panic!() };
        let y = (0.0 + 3.0 * c[1] + 3.0 * c[3] + c[5]) / 8.0;
        assert!((y / 20.0 - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3);
    }
}
