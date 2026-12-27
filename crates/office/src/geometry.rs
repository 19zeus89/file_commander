//! The outlines of shapes: those that have a name and those that are described
//! by formulas in the file.

use crate::draw::{Path, Step};
use crate::xml::Node;
use std::collections::HashMap;
use std::f32::consts::{PI, SQRT_2};

/// A part of a shape.
pub struct Part {
    pub path: Path,
    pub fill: bool,
    pub stroke: bool,
}

/// The values that change the form of a shape, by their names.
pub type Adjust = HashMap<String, f32>;

pub fn adjust(geometry: &Node) -> Adjust {
    let list = geometry.child("avLst").into_iter().flat_map(|l| l.all("gd"));
    list.filter_map(|g| {
        let value = g.attr("fmla")?.strip_prefix("val ")?.trim().parse().ok()?;
        Some((g.attr("name")?.to_string(), value))
    })
    .collect()
}

fn part(path: Path) -> Vec<Part> {
    vec![Part { path, fill: true, stroke: true }]
}

/// A polygon with corners at equal angles, the first one at the top.
fn regular(count: usize, w: f32, h: f32) -> Path {
    let corner = |i: usize| (i as f32 / count as f32 * 2.0 * PI - PI / 2.0).sin_cos();
    let points: Vec<(f32, f32)> = (0..count).map(|i| corner(i)).map(|(s, c)| (c, s)).collect();
    fitted(&points, w, h)
}

/// Stretches a figure to the whole rectangle.
fn fitted(points: &[(f32, f32)], w: f32, h: f32) -> Path {
    let limits = |f: fn(&(f32, f32)) -> f32| {
        let low = points.iter().map(f).fold(f32::MAX, f32::min);
        (low, points.iter().map(f).fold(f32::MIN, f32::max) - low)
    };
    let ((x, long), (y, high)) = (limits(|p| p.0), limits(|p| p.1));
    let points: Vec<_> = points.iter().map(|p| ((p.0 - x) / long * w, (p.1 - y) / high * h)).collect();
    Path::polygon(&points)
}

fn star(count: usize, inner: f32, w: f32, h: f32) -> Path {
    let points: Vec<(f32, f32)> = (0..count * 2)
        .map(|i| {
            let (s, c) = (i as f32 / count as f32 * PI - PI / 2.0).sin_cos();
            let r = if i % 2 == 0 { 0.5 } else { inner };
            (0.5 + r * c, 0.5 + r * s)
        })
        .collect();
    let scaled: Vec<_> = points.iter().map(|p| (p.0 * w, p.1 * h)).collect();
    if count == 5 { fitted(&points, w, h) } else { Path::polygon(&scaled) }
}

/// Mirrors or turns a path that was made for a rectangle of `w` and `h`.
fn mapped(path: Path, f: impl Fn(f32, f32) -> (f32, f32)) -> Path {
    let step = |s: Step| match s {
        Step::Move(x, y) => {
            let p = f(x, y);
            Step::Move(p.0, p.1)
        }
        Step::Line(x, y) => {
            let p = f(x, y);
            Step::Line(p.0, p.1)
        }
        Step::Curve(c) => {
            let (a, b, c) = (f(c[0], c[1]), f(c[2], c[3]), f(c[4], c[5]));
            Step::Curve([a.0, a.1, b.0, b.1, c.0, c.1])
        }
        Step::Close => Step::Close,
    };
    Path(path.0.into_iter().map(step).collect())
}

/// The outline of a shape with a name in a rectangle at the corner.
pub fn preset(name: &str, w: f32, h: f32, adjust: &Adjust) -> Vec<Part> {
    let short = w.min(h);
    let value = |name: &str, usual: f32| adjust.get(name).copied().unwrap_or(usual) / 100_000.0;
    // The only value of a shape is called `adj`, several ones have numbers.
    let one = |usual: f32| adjust.get("adj").or(adjust.get("adj1")).copied().unwrap_or(usual) / 100_000.0;
    let poly = |points: &[(f32, f32)]| part(Path::polygon(points));
    let line = |points: &[(f32, f32)]| vec![Part { path: Path::lines(points), fill: false, stroke: true }];
    let open = |path: Path| vec![Part { path, fill: false, stroke: true }];
    let (cx, cy) = (w / 2.0, h / 2.0);
    // Shapes that point to the left or up are those to the right, mirrored.
    let mirror = |parts: Vec<Part>| -> Vec<Part> {
        parts.into_iter().map(|p| Part { path: mapped(p.path, |x, y| (w - x, y)), ..p }).collect()
    };
    let flip = |parts: Vec<Part>| -> Vec<Part> {
        parts.into_iter().map(|p| Part { path: mapped(p.path, |x, y| (x, h - y)), ..p }).collect()
    };
    let turned = |name: &str| -> Vec<Part> {
        preset(name, h, w, adjust).into_iter().map(|p| Part { path: mapped(p.path, |x, y| (y, x)), ..p }).collect()
    };
    match name {
        "rect" | "flowChartProcess" => poly(&[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]),
        "roundRect" | "flowChartAlternateProcess" => {
            let r = short * one(16667.0).clamp(0.0, 0.5);
            part(Path::rounded(0.0, 0.0, w, h, [r; 4]))
        }
        "round1Rect" | "round2SameRect" | "round2DiagRect" => {
            let (a, b) = (short * one(16667.0).clamp(0.0, 0.5), short * value("adj2", 0.0).clamp(0.0, 0.5));
            let r = match name {
                "round1Rect" => [0.0, a, 0.0, 0.0],
                "round2SameRect" => [a, a, b, b],
                _ => [a, b, a, b],
            };
            part(Path::rounded(0.0, 0.0, w, h, r))
        }
        "snip1Rect" | "snip2SameRect" | "snip2DiagRect" | "flowChartPunchedCard" => {
            let (a, b) = (short * one(16667.0).clamp(0.0, 0.5), short * value("adj2", 0.0).clamp(0.0, 0.5));
            let c = match name {
                "snip1Rect" => [0.0, a, 0.0, 0.0],
                "snip2SameRect" => [a, a, b, b],
                "flowChartPunchedCard" => [short * 0.2, 0.0, 0.0, 0.0],
                _ => [b, short * value("adj2", 16667.0).clamp(0.0, 0.5), b, a],
            };
            poly(&[
                (0.0, c[0]),
                (c[0], 0.0),
                (w - c[1], 0.0),
                (w, c[1]),
                (w, h - c[2]),
                (w - c[2], h),
                (c[3], h),
                (0.0, h - c[3]),
            ])
        }
        "ellipse" | "flowChartConnector" | "smileyFace" => part(Path::ellipse(0.0, 0.0, w, h)),
        "flowChartOr" | "flowChartSummingJunction" => {
            let mut parts = part(Path::ellipse(0.0, 0.0, w, h));
            let (dx, dy) = if name == "flowChartOr" { (0.0, 0.0) } else { (cx / SQRT_2, cy / SQRT_2) };
            if name == "flowChartOr" {
                parts.extend(line(&[(cx, 0.0), (cx, h)]));
                parts.extend(line(&[(0.0, cy), (w, cy)]));
            } else {
                parts.extend(line(&[(cx - dx, cy - dy), (cx + dx, cy + dy)]));
                parts.extend(line(&[(cx - dx, cy + dy), (cx + dx, cy - dy)]));
            }
            parts
        }
        "triangle" | "flowChartExtract" => poly(&[(w * one(50000.0), 0.0), (w, h), (0.0, h)]),
        "flowChartMerge" => poly(&[(0.0, 0.0), (w, 0.0), (cx, h)]),
        "rtTriangle" => poly(&[(0.0, 0.0), (w, h), (0.0, h)]),
        "parallelogram" | "flowChartInputOutput" => {
            let d = if name == "parallelogram" { (short * one(25000.0)).min(w) } else { w / 5.0 };
            poly(&[(d, 0.0), (w, 0.0), (w - d, h), (0.0, h)])
        }
        "trapezoid" => {
            let d = (short * one(25000.0)).min(cx);
            poly(&[(d, 0.0), (w - d, 0.0), (w, h), (0.0, h)])
        }
        "flowChartManualOperation" => poly(&[(0.0, 0.0), (w, 0.0), (w * 0.8, h), (w * 0.2, h)]),
        "flowChartManualInput" => poly(&[(0.0, h * 0.2), (w, 0.0), (w, h), (0.0, h)]),
        "diamond" | "flowChartDecision" => poly(&[(cx, 0.0), (w, cy), (cx, h), (0.0, cy)]),
        "flowChartSort" => {
            let mut parts = poly(&[(cx, 0.0), (w, cy), (cx, h), (0.0, cy)]);
            parts.extend(line(&[(0.0, cy), (w, cy)]));
            parts
        }
        "flowChartCollate" => poly(&[(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)]),
        "pentagon" => part(regular(5, w, h)),
        "heptagon" => part(regular(7, w, h)),
        "decagon" => part(regular(10, w, h)),
        "dodecagon" => part(regular(12, w, h)),
        "hexagon" | "flowChartPreparation" => {
            let d = if name == "hexagon" { (short * one(25000.0)).min(cx) } else { w / 5.0 };
            poly(&[(0.0, cy), (d, 0.0), (w - d, 0.0), (w, cy), (w - d, h), (d, h)])
        }
        "octagon" => {
            let d = short * one(29289.0).clamp(0.0, 0.5);
            poly(&[(0.0, d), (d, 0.0), (w - d, 0.0), (w, d), (w, h - d), (w - d, h), (d, h), (0.0, h - d)])
        }
        "star4" => part(star(4, one(12500.0), w, h)),
        "star5" => part(star(5, one(19098.0), w, h)),
        "star6" => part(star(6, one(28868.0), w, h)),
        "star7" => part(star(7, one(34601.0), w, h)),
        "star8" => part(star(8, one(37500.0), w, h)),
        "star10" => part(star(10, one(42533.0), w, h)),
        "star12" => part(star(12, one(37500.0), w, h)),
        "star16" => part(star(16, one(37500.0), w, h)),
        "star24" => part(star(24, one(37500.0), w, h)),
        "star32" => part(star(32, one(37500.0), w, h)),
        "irregularSeal1" | "irregularSeal2" => part(star(12, 0.3, w, h)),
        "sun" => part(star(12, 0.36, w, h)),
        "plus" | "mathPlus" => {
            let (dx, dy) = if name == "plus" {
                let d = short * one(25000.0).clamp(0.0, 0.5);
                (d, d)
            } else {
                let half = short * one(23520.0) / 2.0;
                (cx - half, cy - half)
            };
            let (l, t) = if name == "plus" { (0.0, 0.0) } else { (w * 0.1325, h * 0.1325) };
            let (r, b) = (w - l, h - t);
            poly(&[
                (l, dy),
                (dx, dy),
                (dx, t),
                (w - dx, t),
                (w - dx, dy),
                (r, dy),
                (r, h - dy),
                (w - dx, h - dy),
                (w - dx, b),
                (dx, b),
                (dx, h - dy),
                (l, h - dy),
            ])
        }
        "mathMinus" => {
            let half = h * one(23520.0) / 2.0;
            part(Path::rect(w * 0.1325, cy - half, w * 0.735, half * 2.0))
        }
        "mathEqual" => {
            let (thick, gap) = (h * one(23520.0), h * value("adj2", 11760.0));
            let mut parts = part(Path::rect(w * 0.1325, cy - gap / 2.0 - thick, w * 0.735, thick));
            parts.extend(part(Path::rect(w * 0.1325, cy + gap / 2.0, w * 0.735, thick)));
            parts
        }
        "mathMultiply" => {
            let half = short * one(23520.0) / 2.0;
            let plus = Path::polygon(&{
                let r = short * 0.42;
                [
                    (-r, -half),
                    (-half, -half),
                    (-half, -r),
                    (half, -r),
                    (half, -half),
                    (r, -half),
                    (r, half),
                    (half, half),
                    (half, r),
                    (-half, r),
                    (-half, half),
                    (-r, half),
                ]
            });
            part(mapped(plus, |x, y| (cx + (x - y) / SQRT_2, cy + (x + y) / SQRT_2)))
        }
        "mathDivide" => {
            let (thick, r) = (h * one(23520.0), h * value("adj3", 11760.0));
            let mut parts = part(Path::rect(w * 0.1325, cy - thick / 2.0, w * 0.735, thick));
            for y in [cy - thick - r, cy + thick + r] {
                parts.extend(part(Path::ellipse(cx - r, y - r, r * 2.0, r * 2.0)));
            }
            parts
        }
        "can" | "flowChartMagneticDisk" => {
            let r = if name == "can" { (short * one(25000.0) / 2.0).min(cy) } else { h / 6.0 };
            let mut body = Path::default();
            body.arc(cx, r, cx, r, 180.0, -180.0, false);
            body.arc(cx, h - r, cx, r, 0.0, 180.0, true);
            body.0.push(Step::Close);
            let mut parts = part(body);
            parts.extend(part(Path::ellipse(0.0, 0.0, w, r * 2.0)));
            parts
        }
        "cube" => {
            let d = short * one(25000.0).clamp(0.0, 1.0);
            let mut parts = poly(&[(0.0, d), (d, 0.0), (w, 0.0), (w, h - d), (w - d, h), (0.0, h)]);
            parts.extend(line(&[(0.0, d), (w - d, d), (w - d, h)]));
            parts.extend(line(&[(w - d, d), (w, 0.0)]));
            parts
        }
        "bevel" | "frame" => {
            let d = short * one(12500.0).clamp(0.0, 0.5);
            let mut path = Path::rect(0.0, 0.0, w, h);
            // The hole goes round the other way.
            let hole = Path::polygon(&[(d, d), (d, h - d), (w - d, h - d), (w - d, d)]);
            if name == "frame" {
                path.0.extend(hole.0);
                return part(path);
            }
            let mut parts = part(path);
            parts.push(Part { path: hole, fill: false, stroke: true });
            for (from, to) in [((0.0, 0.0), (d, d)), ((w, 0.0), (w - d, d)), ((w, h), (w - d, h - d)), ((0.0, h), (d, h - d))] {
                parts.extend(line(&[from, to]));
            }
            parts
        }
        "halfFrame" => {
            let (a, b) = (short * value("adj1", 33333.0), short * value("adj2", 33333.0));
            poly(&[(0.0, 0.0), (w, 0.0), (w - a * w / h, a), (b, a), (b, h - b * h / w), (0.0, h)])
        }
        "corner" => {
            let (a, b) = (short * value("adj1", 50000.0), short * value("adj2", 50000.0));
            poly(&[(0.0, 0.0), (b, 0.0), (b, h - a), (w, h - a), (w, h), (0.0, h)])
        }
        "diagStripe" => {
            let a = one(50000.0);
            poly(&[(0.0, h * a), (w * a, 0.0), (w, 0.0), (0.0, h)])
        }
        "donut" | "noSmoking" => {
            let d = short * one(if name == "donut" { 25000.0 } else { 18750.0 }).clamp(0.0, 0.5);
            let mut path = Path::ellipse(0.0, 0.0, w, h);
            path.arc(cx, cy, cx - d, cy - d, 0.0, -360.0, false);
            path.0.push(Step::Close);
            let mut parts = part(path);
            if name == "noSmoking" {
                let (x, y, half) = ((cx - d / 2.0) / SQRT_2, (cy - d / 2.0) / SQRT_2, d / 2.0 / SQRT_2);
                parts.extend(poly(&[
                    (cx - x + half, cy - y - half),
                    (cx + x + half, cy + y - half),
                    (cx + x - half, cy + y + half),
                    (cx - x - half, cy - y + half),
                ]));
            }
            parts
        }
        "blockArc" | "arc" | "pie" | "chord" => {
            let angle = |name: &str, usual: f32| adjust.get(name).copied().unwrap_or(usual) / 60_000.0;
            let (from, to) = match name {
                "arc" => (angle("adj1", 16_200_000.0), angle("adj2", 0.0)),
                "pie" => (angle("adj1", 0.0), angle("adj2", 16_200_000.0)),
                "chord" => (angle("adj1", 2_700_000.0), angle("adj2", 16_200_000.0)),
                _ => (angle("adj1", 10_800_000.0), angle("adj2", 0.0)),
            };
            let mut sweep = (to - from).rem_euclid(360.0);
            if sweep == 0.0 {
                sweep = 360.0;
            }
            // Angles are measured as if the ellipse was a circle that is stretched.
            let mut path = Path::default();
            path.arc(cx, cy, cx, cy, from, sweep, false);
            match name {
                "arc" => {
                    let mut filled = path.clone();
                    filled.0.push(Step::Line(cx, cy));
                    filled.0.push(Step::Close);
                    vec![Part { path: filled, fill: true, stroke: false }, Part { path, fill: false, stroke: true }]
                }
                "blockArc" => {
                    let d = short * value("adj3", 25000.0).clamp(0.0, 0.5);
                    path.arc(cx, cy, cx - d, cy - d, from + sweep, -sweep, true);
                    path.0.push(Step::Close);
                    part(path)
                }
                _ => {
                    if name == "pie" {
                        path.0.push(Step::Line(cx, cy));
                    }
                    path.0.push(Step::Close);
                    part(path)
                }
            }
        }
        "foldedCorner" => {
            let d = short * one(16667.0).clamp(0.0, 0.5);
            let mut parts = poly(&[(0.0, 0.0), (w, 0.0), (w, h - d), (w - d, h), (0.0, h)]);
            parts.extend(line(&[(w - d, h), (w - d * 0.8, h - d * 0.8), (w, h - d)]));
            parts
        }
        "heart" => {
            let mut path = Path(vec![Step::Move(cx, h / 4.0)]);
            path.0.push(Step::Curve([w * 0.708, -h / 3.0, w * 1.46, h / 4.0, cx, h]));
            path.0.push(Step::Curve([-w * 0.46, h / 4.0, w * 0.292, -h / 3.0, cx, h / 4.0]));
            part(path)
        }
        "teardrop" => {
            let mut path = Path::default();
            path.arc(cx, cy, cx, cy, 0.0, 270.0, false);
            let a = one(100_000.0);
            path.0.push(Step::Curve([cx + cx * a * 0.5, 0.0, cx + cx * a, cy - cy * a, cx + cx * a, cy - cy * a]));
            path.0.push(Step::Curve([cx + cx * a, cy - cy * a, w, cy - cy * a * 0.5, w, cy]));
            path.0.push(Step::Close);
            part(path)
        }
        "moon" => {
            let d = w * one(50000.0);
            let mut path = Path(vec![Step::Move(w, 0.0)]);
            path.0.push(Step::Curve([-w * 0.33, 0.0, -w * 0.33, h, w, h]));
            path.0.push(Step::Curve([d * 0.7, h * 0.8, d * 0.7, h * 0.2, w, 0.0]));
            path.0.push(Step::Close);
            part(path)
        }
        "lightningBolt" => {
            let p = [
                (8472, 0), (12860, 6080), (11050, 6797), (16577, 12007), (14767, 12877), (21600, 21600), (10012, 14915),
                (12222, 13987), (5022, 9705), (7602, 8382), (0, 3890),
            ];
            poly(&p.map(|(x, y)| (x as f32 / 21600.0 * w, y as f32 / 21600.0 * h)))
        }
        "cloud" | "cloudCallout" => {
            let mut path = Path::default();
            let bumps: [(f32, f32, f32); 7] = [(0.25, 0.3, 0.2), (0.5, 0.2, 0.19), (0.74, 0.28, 0.18), (0.83, 0.52, 0.17), (0.68, 0.74, 0.19), (0.42, 0.78, 0.2), (0.18, 0.62, 0.18)];
            let count = bumps.len();
            let direction = |i: usize| {
                let (a, b) = (bumps[i % count], bumps[(i + 1) % count]);
                // Where two circles meet, seen from the first one.
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let long = (dx * dx + dy * dy).sqrt().max(0.01);
                let side = ((long * long + a.2 * a.2 - b.2 * b.2) / (2.0 * long * a.2)).clamp(-1.0, 1.0).acos();
                let back = ((long * long + b.2 * b.2 - a.2 * a.2) / (2.0 * long * b.2)).clamp(-1.0, 1.0).acos();
                (dy.atan2(dx) - side, dy.atan2(dx) + PI + back)
            };
            for i in 0..count {
                let (from, to) = (direction((i + count - 1) % count).1.to_degrees(), direction(i).0.to_degrees());
                let (x, y, r) = bumps[i];
                path.arc(x * w, y * h, r * w, r * h, from, (to - from).rem_euclid(360.0), i > 0);
            }
            path.0.push(Step::Close);
            part(path)
        }
        "plaque" => {
            let r = short * one(16667.0).clamp(0.0, 0.5);
            let mut path = Path::default();
            for (i, (x, y, from)) in [(0.0, 0.0, 90.0), (w, 0.0, 180.0), (w, h, 270.0), (0.0, h, 0.0)].into_iter().enumerate() {
                path.arc(x, y, r, r, from, -90.0, i > 0);
            }
            path.0.push(Step::Close);
            part(path)
        }
        "leftBracket" | "rightBracket" | "bracketPair" => {
            let r = short * one(if name == "bracketPair" { 16667.0 } else { 8333.0 }).clamp(0.0, 0.5);
            let wide = if name == "bracketPair" { r } else { w };
            let bracket = |mirrored: bool| {
                let mut path = Path::default();
                path.arc(wide, h - r, wide, r, 90.0, 90.0, false);
                path.arc(wide, r, wide, r, 180.0, 90.0, true);
                if mirrored { mapped(path, |x, y| (w - x, y)) } else { path }
            };
            match name {
                "leftBracket" => open(bracket(false)),
                "rightBracket" => open(bracket(true)),
                _ => [bracket(false), bracket(true)].into_iter().flat_map(open).collect(),
            }
        }
        "leftBrace" | "rightBrace" | "bracePair" => {
            let r = short * one(8333.0).clamp(0.0, 0.25);
            let middle = if name == "bracePair" { cy } else { h * value("adj2", 50000.0) };
            let wide = if name == "bracePair" { r * 2.0 } else { w };
            let brace = |mirrored: bool| {
                let half = wide / 2.0;
                let mut path = Path::default();
                path.arc(wide, h - r, half, r, 90.0, 90.0, false);
                path.arc(0.0, middle + r, half, r, 0.0, -90.0, true);
                path.arc(0.0, middle - r, half, r, 90.0, -90.0, true);
                path.arc(wide, r, half, r, 180.0, 90.0, true);
                if mirrored { mapped(path, |x, y| (w - x, y)) } else { path }
            };
            match name {
                "leftBrace" => open(brace(false)),
                "rightBrace" => open(brace(true)),
                _ => [brace(false), brace(true)].into_iter().flat_map(open).collect(),
            }
        }
        "rightArrow" | "notchedRightArrow" | "stripedRightArrow" => {
            let (half, head) = (cy * value("adj1", 50000.0).clamp(0.0, 1.0), (short * value("adj2", 50000.0)).min(w));
            let mut points = vec![(0.0, cy - half), (w - head, cy - half), (w - head, 0.0), (w, cy), (w - head, h), (w - head, cy + half), (0.0, cy + half)];
            if name == "notchedRightArrow" {
                points.push((half * head / cy.max(0.01), cy));
            }
            let mut parts = Vec::new();
            if name == "stripedRightArrow" {
                points[0].0 = short * 0.156;
                points[6].0 = short * 0.156;
                parts.extend(part(Path::rect(0.0, cy - half, short / 32.0, half * 2.0)));
                parts.extend(part(Path::rect(short / 16.0, cy - half, short / 16.0, half * 2.0)));
            }
            parts.extend(poly(&points));
            parts
        }
        "leftArrow" => mirror(preset("rightArrow", w, h, adjust)),
        "downArrow" => turned("rightArrow"),
        "upArrow" => flip(turned("rightArrow")),
        "leftRightArrow" => {
            let (half, head) = (cy * value("adj1", 50000.0).clamp(0.0, 1.0), (short * value("adj2", 50000.0)).min(cx));
            poly(&[
                (0.0, cy),
                (head, 0.0),
                (head, cy - half),
                (w - head, cy - half),
                (w - head, 0.0),
                (w, cy),
                (w - head, h),
                (w - head, cy + half),
                (head, cy + half),
                (head, h),
            ])
        }
        "upDownArrow" => turned("leftRightArrow"),
        "quadArrow" => {
            let (a, b, c) = (short * value("adj1", 22500.0) / 2.0, short * value("adj2", 22500.0), short * value("adj3", 22500.0));
            poly(&[
                (0.0, cy), (c, cy - b), (c, cy - a), (cx - a, cy - a), (cx - a, c), (cx - b, c), (cx, 0.0), (cx + b, c),
                (cx + a, c), (cx + a, cy - a), (w - c, cy - a), (w - c, cy - b), (w, cy), (w - c, cy + b), (w - c, cy + a),
                (cx + a, cy + a), (cx + a, h - c), (cx + b, h - c), (cx, h), (cx - b, h - c), (cx - a, h - c), (cx - a, cy + a),
                (c, cy + a), (c, cy + b),
            ])
        }
        "bentArrow" => {
            let (thick, half, head) = (short * value("adj1", 25000.0), short * value("adj2", 25000.0), short * value("adj3", 25000.0));
            let r = short * value("adj4", 43750.0);
            let top = half - thick / 2.0;
            let mut path = Path(vec![Step::Move(0.0, h), Step::Line(0.0, top + r)]);
            path.arc(r, top + r, r, r, 180.0, 90.0, true);
            for p in [(w - head, top), (w - head, 0.0), (w, half), (w - head, half * 2.0), (w - head, half + thick / 2.0)] {
                path.0.push(Step::Line(p.0, p.1));
            }
            let inner = (r - thick).max(0.0);
            path.arc(thick + inner, top + thick + inner, inner, inner, 270.0, -90.0, true);
            path.0.push(Step::Line(thick, h));
            path.0.push(Step::Close);
            part(path)
        }
        "homePlate" | "rightArrowCallout" => {
            let d = (short * one(50000.0)).min(w);
            poly(&[(0.0, 0.0), (w - d, 0.0), (w, cy), (w - d, h), (0.0, h)])
        }
        "chevron" => {
            let d = (short * one(50000.0)).min(w);
            poly(&[(0.0, 0.0), (w - d, 0.0), (w, cy), (w - d, h), (0.0, h), (d, cy)])
        }
        "wedgeRectCallout" | "wedgeRoundRectCallout" | "wedgeEllipseCallout" => {
            let (dx, dy) = (w * value("adj1", -20833.0), h * value("adj2", 62500.0));
            let tip = (cx + dx, cy + dy);
            if name == "wedgeEllipseCallout" {
                let angle = (dy / h).atan2(dx / w);
                let open = 11f32.to_radians();
                let mut path = Path::default();
                path.arc(cx, cy, cx, cy, (angle + open).to_degrees(), 360.0 - 22.0, false);
                path.0.push(Step::Line(tip.0, tip.1));
                path.0.push(Step::Close);
                return part(path);
            }
            // The tip begins on the side it is nearest to.
            let flat = (dx / w).abs() > (dy / h).abs();
            let along = |size: f32, d: f32| if d < 0.0 { (size / 6.0, size * 5.0 / 12.0) } else { (size * 7.0 / 12.0, size * 5.0 / 6.0) };
            let ((x0, x1), (y0, y1)) = (along(w, dx), along(h, dy));
            let r = if name == "wedgeRectCallout" { 0.0 } else { short * value("adj3", 16667.0).clamp(0.0, 0.5) };
            let mut path = Path::default();
            path.arc(r, r, r, r, 180.0, 90.0, false);
            let mut side = |points: [(f32, f32); 3], when: bool, corner: (f32, f32, f32)| {
                if when {
                    points.iter().for_each(|p| path.0.push(Step::Line(p.0, p.1)));
                }
                path.arc(corner.0, corner.1, r, r, corner.2, 90.0, true);
            };
            side([(x0, 0.0), tip, (x1, 0.0)], !flat && dy < 0.0, (w - r, r, 270.0));
            side([(w, y0), tip, (w, y1)], flat && dx > 0.0, (w - r, h - r, 0.0));
            side([(x1, h), tip, (x0, h)], !flat && dy >= 0.0, (r, h - r, 90.0));
            if flat && dx <= 0.0 {
                [(0.0, y1), tip, (0.0, y0)].iter().for_each(|p| path.0.push(Step::Line(p.0, p.1)));
            }
            path.0.push(Step::Close);
            part(path)
        }
        "borderCallout1" | "callout1" | "accentCallout1" | "accentBorderCallout1" => {
            let p = |name: &str, usual: f32, size: f32| size * value(name, usual);
            let mut parts = part(Path::rect(0.0, 0.0, w, h));
            parts[0].stroke = name.contains("order");
            parts.extend(line(&[
                (p("adj2", -8333.0, w), p("adj1", 18750.0, h)),
                (p("adj4", -38333.0, w), p("adj3", 112_500.0, h)),
            ]));
            parts
        }
        "line" | "straightConnector1" => line(&[(0.0, 0.0), (w, h)]),
        "lineInv" => line(&[(0.0, h), (w, 0.0)]),
        "bentConnector2" => line(&[(0.0, 0.0), (w, 0.0), (w, h)]),
        "bentConnector3" => {
            let x = w * value("adj1", 50000.0);
            line(&[(0.0, 0.0), (x, 0.0), (x, h), (w, h)])
        }
        "bentConnector4" => {
            let (x, y) = (w * value("adj1", 50000.0), h * value("adj2", 50000.0));
            line(&[(0.0, 0.0), (x, 0.0), (x, y), (w, y), (w, h)])
        }
        "bentConnector5" => {
            let (x, y, z) = (w * value("adj1", 50000.0), h * value("adj2", 50000.0), w * value("adj3", 50000.0));
            line(&[(0.0, 0.0), (x, 0.0), (x, y), (z, y), (z, h), (w, h)])
        }
        "curvedConnector2" => open(Path(vec![Step::Move(0.0, 0.0), Step::Curve([cx, 0.0, w, cy, w, h])])),
        "curvedConnector3" | "curvedConnector4" | "curvedConnector5" => {
            let x = w * value("adj1", 50000.0);
            open(Path(vec![
                Step::Move(0.0, 0.0),
                Step::Curve([x / 2.0, 0.0, x, h / 4.0, x, cy]),
                Step::Curve([x, h * 0.75, (x + w) / 2.0, h, w, h]),
            ]))
        }
        "flowChartTerminator" => {
            let r = short / 2.0;
            part(Path::rounded(0.0, 0.0, w, h, [r; 4]))
        }
        "flowChartDocument" | "flowChartMultidocument" => {
            let sheet = |x: f32, y: f32, w: f32, h: f32| {
                let low = y + h * 0.8;
                Path(vec![
                    Step::Move(x, y),
                    Step::Line(x + w, y),
                    Step::Line(x + w, low),
                    Step::Curve([x + w * 0.5, low, x + w * 0.5, y + h * 1.1, x, y + h * 0.93]),
                    Step::Close,
                ])
            };
            if name == "flowChartDocument" {
                return part(sheet(0.0, 0.0, w, h));
            }
            (0..3).rev().flat_map(|i| part(sheet(w * 0.07 * i as f32, h * 0.085 * (2 - i) as f32, w * 0.86, h * 0.83))).collect()
        }
        "flowChartPredefinedProcess" | "flowChartInternalStorage" => {
            let mut parts = part(Path::rect(0.0, 0.0, w, h));
            let d = w / 8.0;
            parts.extend(line(&[(d, 0.0), (d, h)]));
            if name == "flowChartInternalStorage" {
                parts.extend(line(&[(0.0, h / 8.0), (w, h / 8.0)]));
            } else {
                parts.extend(line(&[(w - d, 0.0), (w - d, h)]));
            }
            parts
        }
        "flowChartDelay" => {
            let mut path = Path(vec![Step::Move(0.0, 0.0)]);
            path.arc(cx, cy, cx, cy, 270.0, 180.0, true);
            path.0.extend([Step::Line(0.0, h), Step::Close]);
            part(path)
        }
        "flowChartDisplay" => {
            let mut path = Path(vec![Step::Move(0.0, cy), Step::Line(w / 6.0, 0.0)]);
            path.arc(w * 5.0 / 6.0, cy, w / 6.0, cy, 270.0, 180.0, true);
            path.0.extend([Step::Line(w / 6.0, h), Step::Close]);
            part(path)
        }
        "flowChartOffpageConnector" => poly(&[(0.0, 0.0), (w, 0.0), (w, h * 0.8), (cx, h), (0.0, h * 0.8)]),
        "wave" | "doubleWave" | "flowChartPunchedTape" => {
            let d = h * one(12500.0).clamp(0.0, 0.2);
            part(Path(vec![
                Step::Move(0.0, d),
                Step::Curve([w / 3.0, -d * 7.0 / 3.0, w * 2.0 / 3.0, d * 13.0 / 3.0, w, d]),
                Step::Line(w, h - d),
                Step::Curve([w * 2.0 / 3.0, h + d * 7.0 / 3.0, w / 3.0, h - d * 13.0 / 3.0, 0.0, h - d]),
                Step::Close,
            ]))
        }
        _ => part(Path::rect(0.0, 0.0, w, h)),
    }
}

/// Where the text of a shape may be: the left, the top, the right and the
/// bottom edge.
pub fn text_area(name: &str, w: f32, h: f32, adjust: &Adjust) -> [f32; 4] {
    let whole = [0.0, 0.0, w, h];
    let short = w.min(h);
    let one = |usual: f32| adjust.get("adj").or(adjust.get("adj1")).copied().unwrap_or(usual) / 100_000.0;
    let inner = |x: f32, y: f32| [x, y, w - x, h - y];
    match name {
        "ellipse" | "flowChartConnector" | "flowChartOr" | "flowChartSummingJunction" | "wedgeEllipseCallout" | "donut"
        | "noSmoking" | "pie" | "chord" | "teardrop" => inner(w * 0.1464, h * 0.1464),
        "roundRect" | "wedgeRoundRectCallout" | "flowChartAlternateProcess" => {
            let d = short * one(16667.0).clamp(0.0, 0.5) * 0.29289;
            inner(d, d)
        }
        "round2SameRect" | "round2DiagRect" | "round1Rect" | "plaque" => {
            let d = short * one(16667.0).clamp(0.0, 0.5) * 0.29289;
            inner(d, d)
        }
        "triangle" | "flowChartExtract" => {
            let x = w * one(50000.0) / 2.0;
            [x, h / 2.0, x + w / 2.0, h]
        }
        "rtTriangle" => [w / 12.0, h * 7.0 / 12.0, w * 7.0 / 12.0, h * 11.0 / 12.0],
        "diamond" | "flowChartDecision" | "flowChartSort" => inner(w / 4.0, h / 4.0),
        "parallelogram" | "flowChartInputOutput" | "trapezoid" => {
            let d = (short * one(25000.0)).min(w) / 2.0;
            inner(d, if name == "trapezoid" { 0.0 } else { h / 12.0 })
        }
        "hexagon" | "flowChartPreparation" | "octagon" | "heptagon" | "decagon" | "dodecagon" => inner(w / 8.0, h / 8.0),
        "pentagon" => [w * 0.19, h * 0.24, w * 0.81, h],
        "star4" => inner(w * 0.4, h * 0.4),
        "star5" => [w * 0.31, h * 0.38, w * 0.69, h * 0.77],
        "star6" | "star7" | "star8" | "star10" | "star12" | "star16" | "star24" | "star32" | "sun" | "cloud" | "cloudCallout"
        | "heart" | "irregularSeal1" | "irregularSeal2" => inner(w / 5.0, h / 5.0),
        "plus" => {
            let d = short * one(25000.0);
            if w >= h { [0.0, d, w, h - d] } else { [d, 0.0, w - d, h] }
        }
        "can" | "flowChartMagneticDisk" => [0.0, (short * one(25000.0)).min(h / 2.0), w, h],
        "cube" => {
            let d = short * one(25000.0);
            [0.0, d, w - d, h]
        }
        "bevel" | "frame" => {
            let d = short * one(12500.0);
            inner(d, d)
        }
        "foldedCorner" => [0.0, 0.0, w, h - short * one(16667.0)],
        "rightArrow" | "leftArrow" | "leftRightArrow" | "notchedRightArrow" | "stripedRightArrow" => inner(0.0, h * (1.0 - one(50000.0)) / 2.0),
        "upArrow" | "downArrow" | "upDownArrow" => inner(w * (1.0 - one(50000.0)) / 2.0, 0.0),
        "homePlate" => [0.0, 0.0, w - short * one(50000.0) / 2.0, h],
        "chevron" => {
            let d = (short * one(50000.0)).min(w / 2.0);
            inner(d, 0.0)
        }
        "flowChartDocument" => [0.0, 0.0, w, h * 0.8],
        "flowChartPredefinedProcess" => inner(w / 8.0, 0.0),
        "flowChartInternalStorage" => [w / 8.0, h / 8.0, w, h],
        "flowChartManualOperation" => inner(w / 5.0, 0.0),
        "flowChartManualInput" => [0.0, h / 5.0, w, h],
        "flowChartOffpageConnector" => [0.0, 0.0, w, h * 0.8],
        "leftBracket" | "leftBrace" => [w * 0.3, 0.0, w, h],
        "rightBracket" | "rightBrace" => [0.0, 0.0, w * 0.7, h],
        _ => whole,
    }
}

/// The values of the formulas of a shape that has no name.
struct Formulas {
    known: HashMap<String, f64>,
}

impl Formulas {
    fn value(&self, word: &str) -> f64 {
        word.parse().ok().or_else(|| self.known.get(word).copied()).unwrap_or(0.0)
    }

    fn calculate(&self, formula: &str) -> f64 {
        let mut words = formula.split_whitespace();
        let name = words.next().unwrap_or("");
        let v: Vec<f64> = words.map(|w| self.value(w)).collect();
        let (a, b, c) = (v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0), v.get(2).copied().unwrap_or(0.0));
        let angle = |v: f64| (v / 60_000.0).to_radians();
        let result = match name {
            "*/" => a * b / c,
            "+-" => a + b - c,
            "+/" => (a + b) / c,
            "?:" => if a > 0.0 { b } else { c },
            "abs" => a.abs(),
            "at2" => b.atan2(a).to_degrees() * 60_000.0,
            "cat2" => a * c.atan2(b).cos(),
            "sat2" => a * c.atan2(b).sin(),
            "cos" => a * angle(b).cos(),
            "sin" => a * angle(b).sin(),
            "tan" => a * angle(b).tan(),
            "max" => a.max(b),
            "min" => a.min(b),
            "mod" => (a * a + b * b + c * c).sqrt(),
            "pin" => b.max(a).min(c.max(a)),
            "sqrt" => a.sqrt(),
            _ => a,
        };
        if result.is_finite() { result } else { 0.0 }
    }
}

/// The outline of a shape that is described in the file.
pub fn custom(geometry: &Node, w: f32, h: f32) -> Vec<Part> {
    // Formulas count in the smallest units there are.
    let (ew, eh) = ((w * 12700.0) as f64, (h * 12700.0) as f64);
    let short = ew.min(eh);
    let mut formulas = Formulas { known: HashMap::new() };
    let mut set = |name: &str, v: f64| formulas.known.insert(name.to_string(), v);
    for (name, v) in [("w", ew), ("r", ew), ("h", eh), ("b", eh), ("l", 0.0), ("t", 0.0), ("hc", ew / 2.0), ("vc", eh / 2.0), ("ss", short), ("ls", ew.max(eh))] {
        set(name, v);
    }
    for n in [2, 3, 4, 5, 6, 8, 10, 12, 16, 32] {
        set(&format!("wd{n}"), ew / n as f64);
        set(&format!("hd{n}"), eh / n as f64);
        set(&format!("ssd{n}"), short / n as f64);
    }
    for (name, v) in [("cd2", 180.0), ("cd4", 90.0), ("cd8", 45.0), ("3cd4", 270.0), ("3cd8", 135.0), ("5cd8", 225.0), ("7cd8", 315.0)] {
        set(name, v * 60_000.0);
    }
    for list in ["avLst", "gdLst"] {
        for g in geometry.child(list).into_iter().flat_map(|l| l.all("gd")) {
            let v = formulas.calculate(g.attr("fmla").unwrap_or(""));
            formulas.known.insert(g.attr("name").unwrap_or("").to_string(), v);
        }
    }
    let mut parts = Vec::new();
    for path in geometry.child("pathLst").into_iter().flat_map(|l| l.all("path")) {
        // Every path may be measured in units of its own.
        let size = |name: &str, own: f64| path.number(name).map(|v| v as f64).filter(|v| *v > 0.0).unwrap_or(own);
        let (sx, sy) = (w as f64 / size("w", ew), h as f64 / size("h", eh));
        let point = |p: &Node| {
            let v = |n: &str| formulas.value(p.attr(n).unwrap_or("0"));
            ((v("x") * sx) as f32, (v("y") * sy) as f32)
        };
        let mut out = Path::default();
        let mut now = (0.0, 0.0);
        for step in &path.children {
            let points: Vec<(f32, f32)> = step.all("pt").map(point).collect();
            match (&*step.name, &points[..]) {
                ("moveTo", [p]) => out.0.push(Step::Move(p.0, p.1)),
                ("lnTo", [p]) => out.0.push(Step::Line(p.0, p.1)),
                ("cubicBezTo", [a, b, c]) => out.0.push(Step::Curve([a.0, a.1, b.0, b.1, c.0, c.1])),
                ("quadBezTo", [a, b]) => {
                    let near = |p: (f32, f32)| (p.0 + (a.0 - p.0) * 2.0 / 3.0, p.1 + (a.1 - p.1) * 2.0 / 3.0);
                    let (c, d) = (near(now), near(*b));
                    out.0.push(Step::Curve([c.0, c.1, d.0, d.1, b.0, b.1]));
                }
                ("close", _) => out.0.push(Step::Close),
                ("arcTo", _) => {
                    let v = |n: &str| formulas.value(step.attr(n).unwrap_or("0"));
                    let (rx, ry) = ((v("wR") * sx) as f32, (v("hR") * sy) as f32);
                    let (from, sweep) = ((v("stAng") / 60_000.0) as f32, (v("swAng") / 60_000.0) as f32);
                    let (s, c) = from.to_radians().sin_cos();
                    let (cx, cy) = (now.0 - rx * c, now.1 - ry * s);
                    out.arc(cx, cy, rx, ry, from, sweep, true);
                    let (s, c) = (from + sweep).to_radians().sin_cos();
                    now = (cx + rx * c, cy + ry * s);
                }
                _ => {}
            }
            now = points.last().copied().unwrap_or(now);
        }
        let off = |v: Option<&str>| matches!(v, Some("0" | "false" | "none"));
        parts.push(Part { path: out, fill: !off(path.attr("fill")), stroke: !off(path.attr("stroke")) });
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(path: &Path) -> [f32; 4] {
        let points = path.0.iter().filter_map(|s| match s {
            Step::Move(x, y) | Step::Line(x, y) => Some((*x, *y)),
            Step::Curve(c) => Some((c[4], c[5])),
            Step::Close => None,
        });
        points.fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p.0), b[1].min(p.1), b[2].max(p.0), b[3].max(p.1)])
    }

    #[test]
    fn shapes_fill_their_rectangles() {
        for name in [
            "rect", "roundRect", "ellipse", "triangle", "diamond", "pentagon", "hexagon", "star5", "rightArrow", "leftArrow",
            "upArrow", "downArrow", "chevron", "homePlate", "cube", "octagon", "leftBrace", "donut", "flowChartDocument",
            "bentConnector3", "wedgeRectCallout", "nobody knows it",
        ] {
            let parts = preset(name, 80.0, 40.0, &Adjust::new());
            let b = bounds(&parts[0].path);
            assert!(b[0].abs() < 0.1 && b[1].abs() < 0.1 && (b[2] - 80.0).abs() < 0.1, "{name} {b:?}");
            let area = text_area(name, 80.0, 40.0, &Adjust::new());
            assert!(area[0] < area[2] && area[1] < area[3], "{name}");
        }
        // The point of the arrow is on the other side.
        let up = preset("upArrow", 40.0, 80.0, &Adjust::new());
        assert!(up[0].path.0.contains(&Step::Line(20.0, 0.0)));
    }

    #[test]
    fn formulas() {
        let node = Node::parse(
            br#"<custGeom><avLst><gd name="a" fmla="val 25000"/></avLst><gdLst><gd name="x" fmla="*/ w a 100000"/>
            <gd name="y" fmla="+- b 0 hd2"/></gdLst><pathLst><path><moveTo><pt x="l" y="t"/></moveTo>
            <lnTo><pt x="x" y="y"/></lnTo><close/></path><path w="10" h="10" fill="none"><moveTo><pt x="5" y="5"/></moveTo>
            <arcTo wR="5" hR="5" stAng="0" swAng="10800000"/></path></pathLst></custGeom>"#,
        )
        .unwrap();
        let parts = custom(&node, 100.0, 60.0);
        assert_eq!(parts[0].path.0, [Step::Move(0.0, 0.0), Step::Line(25.0, 30.0), Step::Close]);
        assert!(!parts[1].fill && parts[1].stroke);
        let b = bounds(&parts[1].path);
        assert!((b[0] + 50.0).abs() < 0.01 && (b[2] - 50.0).abs() < 0.01, "{b:?}");
    }
}
