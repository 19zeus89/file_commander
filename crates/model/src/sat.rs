//! The edges of regions and bodies that drawings keep in the format of ACIS.

use crate::brep::Edge;
use crate::geom::{v3, Frame, V3};
use crate::nurbs;
use crate::surface::{Curve, Detail};
use crate::words::{number, Words};

struct Record<'a> {
    name: &'a [u8],
    words: Vec<&'a [u8]>,
}

impl<'a> Record<'a> {
    /// The numbers of the records it needs.
    fn links(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().filter_map(|w| std::str::from_utf8(w.strip_prefix(b"$")?).ok()?.parse().ok())
    }

    /// The numbers after the last link.
    fn numbers(&self) -> Vec<f64> {
        let first = self.words.iter().rposition(|w| w.starts_with(b"$")).map_or(0, |n| n + 1);
        self.words[first..].iter().map_while(|w| number(w)).collect()
    }
}

/// The text is hidden in a simple way: every sign is replaced by another one.
fn shown(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut signs = text.iter();
    while let Some(b) = signs.next() {
        out.push(match b {
            // This one stands for itself with a space behind it.
            b'^' => {
                signs.next();
                b'A'
            }
            33..=126 => 159 - b,
            _ => *b,
        });
    }
    out
}

/// The edges as lines. `text` are the pieces that stand in the drawing.
pub fn edges(text: &[u8], step: f64) -> Vec<Vec<V3>> {
    // Files of other programs may contain it as it is.
    let is_open = text.windows(5).any(|w| w == b"body " || w == b"edge ");
    let text = if is_open { text.to_vec() } else { shown(text) };
    let mut records = Vec::new();
    // Three lines tell about the version and the units.
    let start = text.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(2).map_or(0, |(i, _)| i + 1);
    for part in text[start..].split(|b| *b == b'#') {
        let mut words = Words(part);
        // Some have their number in front of them.
        let mut name = words.next().unwrap_or(b"");
        if name.starts_with(b"-") && name.len() > 1 {
            name = words.next().unwrap_or(b"");
        }
        records.push(Record { name, words: words.collect() });
    }
    let point = |vertex: usize| -> Option<V3> {
        let link = records.get(vertex).filter(|r| r.name == b"vertex")?;
        let point = link.links().filter_map(|n| records.get(n)).find(|r| r.name == b"point")?;
        let n = point.numbers();
        (n.len() >= 3).then(|| v3(n[0], n[1], n[2]))
    };
    let edge = |r: &Record| -> Option<Vec<V3>> {
        let mut ends = r.links().filter_map(point);
        let (a, b) = (ends.next()?, ends.next()?);
        let curve = r.links().filter_map(|n| records.get(n)).find(|r| r.name.ends_with(b"-curve"));
        let same = !r.words.contains(&&b"reversed"[..]);
        let detail = Detail { gap: a.far(b) * 1e-3, angle: step };
        match curve {
            Some(c) if c.name == b"ellipse-curve" => {
                let n = c.numbers();
                if n.len() < 10 {
                    return None;
                }
                let x = v3(n[6], n[7], n[8]);
                let frame = Frame::new(v3(n[0], n[1], n[2]), Some(v3(n[3], n[4], n[5])), Some(x));
                Some(Edge::new(Curve::Circle(frame, x.len(), x.len() * n[9]), a, b, same).points(&Detail { gap: x.len() * 1e-3, ..detail }))
            }
            Some(c) if c.name == b"intcurve-curve" => Some(spline(&c.words, a, b, step).unwrap_or(vec![a, b])),
            _ => Some(vec![a, b]),
        }
    };
    records.iter().filter(|r| r.name == b"edge").filter_map(edge).filter(|l| l.iter().all(|p| p.is_finite())).collect()
}

/// A free curve from one point to another.
fn spline(words: &[&[u8]], a: V3, b: V3, step: f64) -> Option<Vec<V3>> {
    let start = words.iter().position(|w| matches!(*w, b"nubs" | b"nurbs"))?;
    let weighted = words[start] == b"nurbs";
    let mut left = words[start + 1..].iter();
    let degree = number(left.next()?)? as usize;
    // Whether it is closed; some versions write more words here.
    let mut left = left.skip_while(|w| number(w).is_none());
    let count = number(left.next()?)? as usize;
    let mut knots = Vec::new();
    for i in 0..count.min(100_000) {
        let (knot, times) = (number(left.next()?)?, number(left.next()?)? as usize);
        // At the ends one is left out.
        let times = times + (i == 0 || i + 1 == count) as usize;
        knots.extend(std::iter::repeat_n(knot, times.min(degree + 1)));
    }
    let count = knots.len().checked_sub(degree + 1)?;
    let (mut points, mut weights) = (Vec::new(), Vec::new());
    for _ in 0..count {
        let mut next = || number(left.next()?);
        points.push(v3(next()?, next()?, next()?));
        weights.push(if weighted { next()? } else { 1.0 });
    }
    let size = crate::geom::Space::of(points.iter().copied()).size().len();
    let curve = Curve::Nurbs(nurbs::Curve::new(degree, knots, &points, Some(&weights))?);
    let (from, to) = (curve.find(a), curve.find(b));
    let fits = curve.at(from)[0].far(a).max(curve.at(to)[0].far(b)) < size * 0.01;
    fits.then(|| curve.points(from, to, &Detail { gap: size * 5e-4, angle: step }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    /// A half of a disc.
    const HALF: &str = "400 9 1 0\n16 Some program 1 9 1\n1 1e-06 1e-10\n\
        body $-1 $1 $-1 $-1 #\nedge $-1 $3 $4 $-1 $5 forward #\nedge $-1 $4 $3 $-1 $6 forward #\n\
        vertex $-1 $1 $7 #\nvertex $-1 $1 $8 #\nellipse-curve $-1 0 0 0 0 0 1 2 0 0 1 I I #\n\
        straight-curve $-1 -2 0 0 1 0 0 I I #\npoint $-1 2 0 0 #\npoint $-1 -2 0 0 #\nEnd-of-ACIS-data";

    #[test]
    fn edges_of_a_region() {
        let long = |l: &[V3]| l.windows(2).map(|w| w[0].far(w[1])).sum::<f64>();
        let hidden: Vec<u8> = HALF.bytes().flat_map(|b| if b == b'A' { vec![b'^', b' '] } else if b > 32 { vec![159 - b] } else { vec![b] }).collect();
        for text in [HALF.as_bytes(), &hidden] {
            let lines = edges(text, 0.1);
            assert_eq!(lines.len(), 2);
            assert!((long(&lines[0]) - PI * 2.0).abs() < 0.01 && long(&lines[1]) == 4.0);
        }
        assert!(edges(b"nothing", 0.1).is_empty());
    }
}
