//! Draws a model: for every point of the picture the nearest triangle or line
//! is found, and then its colour.

use crate::geom::{v3, V3};
use crate::brep::parallel;
use crate::mesh::{share, unpack, Area, Color, Ink, Model, WIRE};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The edges of surfaces, and those of dark ones.
const EDGE: Color = [0x2b, 0x31, 0x3a];
const PALE: Color = [0x6a, 0x72, 0x7c];

/// From where a model is seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Isometric,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

/// How a model is looked at. There is no perspective, as in technical drawings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// These directions of the model go to the right, up and to the eye.
    right: V3,
    up: V3,
    back: V3,
    /// This point of the model is in the middle of the picture.
    target: V3,
    /// Points of the picture in a unit of the model.
    zoom: f64,
}

impl Camera {
    /// Shows the whole model of a size from one of the usual sides.
    pub fn new(side: Side, up: V3, size: V3, view: (f64, f64)) -> Camera {
        // The model as if its axis Z went up.
        let (x, y, z) = if up == V3::Y {
            (V3::X, -V3::Z, V3::Y)
        } else if up == V3::X {
            (V3::Y, V3::Z, V3::X)
        } else {
            (V3::X, V3::Y, V3::Z)
        };
        let (right, up) = match side {
            Side::Isometric => ((x + y).or(x), (z * 2.0 - x + y).or(z)),
            Side::Front => (x, z),
            Side::Back => (-x, z),
            Side::Left => (-y, z),
            Side::Right => (y, z),
            Side::Top => (x, y),
            Side::Bottom => (x, -y),
        };
        let mut camera = Camera { right, up, back: right.cross(up), target: V3::ZERO, zoom: 1.0 };
        camera.fit(size, view);
        camera
    }

    /// Shows the whole model without turning it.
    pub fn fit(&mut self, size: V3, view: (f64, f64)) {
        let wide = |d: V3| (d.x * size.x).abs() + (d.y * size.y).abs() + (d.z * size.z).abs();
        let least = size.len() * 1e-3 + 1e-300;
        let zoom = (view.0 / wide(self.right).max(least)).min(view.1 / wide(self.up).max(least));
        self.target = V3::ZERO;
        self.zoom = (zoom * 0.88).clamp(1e-290, 1e290);
    }

    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// The same for a picture with more points.
    pub fn scaled(&self, k: f64) -> Camera {
        Camera { zoom: self.zoom * k, ..*self }
    }

    /// Turns the model as if it were rolled by the hand, by angles to the right
    /// and down.
    pub fn turn(&mut self, x: f64, y: f64) {
        let round = |a: V3, b: V3, angle: f64| {
            let (sin, cos) = angle.sin_cos();
            (a * cos + b * sin, b * cos - a * sin)
        };
        (self.right, self.back) = round(self.right, self.back, x);
        (self.up, self.back) = round(self.up, self.back, -y);
        // Small errors must not add up.
        self.back = self.back.or(V3::Z);
        self.right = (self.right - self.back * self.right.dot(self.back)).or(self.back.side());
        self.up = self.back.cross(self.right);
    }

    /// Moves the model on the screen.
    pub fn shift(&mut self, x: f64, y: f64) {
        self.target = self.target - self.right * (x / self.zoom) + self.up * (y / self.zoom);
    }

    /// Makes the model larger; the place that is so far from the middle of the
    /// picture stays there.
    pub fn enlarge(&mut self, times: f64, x: f64, y: f64, size: V3) {
        let whole = size.len().max(1e-300);
        let zoom = (self.zoom * times).clamp(2.0 / whole, 1e7 / whole);
        let times = zoom / self.zoom;
        self.shift(x / times - x, y / times - y);
        self.zoom = zoom;
    }

    /// The place on the screen, counted from its middle, and how near it is.
    fn place(&self, p: V3) -> V3 {
        let d = p - self.target;
        v3(d.dot(self.right) * self.zoom, -d.dot(self.up) * self.zoom, p.dot(self.back))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub edges: bool,
    /// The colour of lines that belong to no surface.
    pub wire: Color,
    /// Pixels of the screen in a logical one.
    pub density: f32,
}

/// Fills parts of a list on all processors.
fn fill<T: Send>(list: &mut [T], part: usize, work: impl Fn(usize, &mut [T]) + Sync) {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let count = list.len().div_ceil(part);
    let each = count.div_ceil(threads).max(1) * part;
    if list.len() < 10_000 || threads == 1 {
        return list.chunks_mut(part).enumerate().for_each(|(i, l)| work(i, l));
    }
    std::thread::scope(|s| {
        for (n, list) in list.chunks_mut(each).enumerate() {
            let work = &work;
            s.spawn(move || list.chunks_mut(part).enumerate().for_each(|(i, l)| work(n * each / part + i, l)));
        }
    });
}

/// The nearest thing for every point of the picture.
struct Field {
    width: usize,
    height: usize,
    /// How near it is and, in the lower half, its number.
    cells: Vec<AtomicU64>,
}

impl Field {
    fn put(&self, x: usize, y: usize, near: f64, id: u32) {
        let value = ((near.clamp(0.0, 1.0) * 4_294_967_040.0) as u64 + 1) << 32 | id as u64;
        let cell = &self.cells[y * self.width + x];
        if cell.load(Ordering::Relaxed) < value {
            cell.fetch_max(value, Ordering::Relaxed);
        }
    }

    fn triangle(&self, p: [[f64; 3]; 3], id: u32) {
        let [a, mut b, mut c] = p;
        let (w, h) = (self.width as f64, self.height as f64);
        let top = a[1].min(b[1]).min(c[1]);
        let bottom = a[1].max(b[1]).max(c[1]);
        let left = a[0].min(b[0]).min(c[0]);
        let right = a[0].max(b[0]).max(c[0]);
        // Between two points of the picture there is nothing to be seen.
        let (y0, y1) = ((top - 0.5).ceil().max(0.0), (bottom - 0.5).floor().min(h - 1.0));
        let (x0, x1) = ((left - 0.5).ceil().max(0.0), (right - 0.5).floor().min(w - 1.0));
        if y0 > y1 || x0 > x1 {
            return;
        }
        let mut area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area < 0.0 {
            (b, c) = (c, b);
            area = -area;
        }
        if area < 1e-9 {
            return;
        }
        // The depth grows evenly in both directions.
        let zx = ((b[2] - a[2]) * (c[1] - a[1]) - (c[2] - a[2]) * (b[1] - a[1])) / area;
        let zy = ((c[2] - a[2]) * (b[0] - a[0]) - (b[2] - a[2]) * (c[0] - a[0])) / area;
        let (near, far) = (a[2].max(b[2]).max(c[2]), a[2].min(b[2]).min(c[2]));
        let sides = [(a, b), (b, c), (c, a)].map(|(p, q)| (p[1] - q[1], q[0] - p[0], p[0] * q[1] - p[1] * q[0]));
        for y in y0 as usize..=y1 as usize {
            let py = y as f64 + 0.5;
            let (mut from, mut to) = (x0, x1);
            for (kx, ky, k) in sides {
                // On the right side of the line kx * x + rest is not negative.
                let rest = ky * py + k;
                if kx > 1e-12 {
                    from = from.max((-rest / kx - 0.5 - 1e-4).ceil());
                } else if kx < -1e-12 {
                    to = to.min((-rest / kx - 0.5 + 1e-4).floor());
                } else if rest < -1e-6 * area.max(1.0) {
                    to = -1.0;
                }
            }
            if from > to {
                continue;
            }
            let start = a[2] + zy * (py - a[1]) - zx * a[0];
            for x in from as usize..=to as usize {
                self.put(x, y, (start + zx * (x as f64 + 0.5)).clamp(far, near), id);
            }
        }
    }

    /// A place with any number of borders. It is even, but may be turned.
    fn area(&self, area: &Area, points: &[[f64; 3]], id: u32) {
        let (w, h) = (self.width as f64, self.height as f64);
        let range = |i: usize| points.iter().map(|p| p[i]).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(v), b.max(v)));
        let ((left, right), (top, bottom), (far, near)) = (range(0), range(1), range(2));
        let (y0, y1) = ((top - 0.5).ceil().max(0.0), (bottom - 0.5).floor().min(h - 1.0));
        if y0 > y1 || right < 0.0 || left > w {
            return;
        }
        let ring = |n: usize| {
            let start = if n == 0 { 0 } else { area.ends[n - 1] as usize };
            start..area.ends[n] as usize
        };
        // The plane it lies in, by all of its corners.
        let mut across = [0.0; 3];
        if near > far {
            let largest = (0..area.ends.len()).map(ring).max_by_key(|r| r.len()).unwrap_or(0..0);
            for i in largest.clone() {
                let (a, b) = (points[i], points[if i + 1 < largest.end { i + 1 } else { largest.start }]);
                across[0] += (a[1] - b[1]) * (a[2] + b[2]);
                across[1] += (a[2] - b[2]) * (a[0] + b[0]);
                across[2] += (a[0] - b[0]) * (a[1] + b[1]);
            }
            if across[2].abs() < 1e-9 {
                return;
            }
        }
        let depth = |x: f64, y: f64| match points.first() {
            Some(p) if near > far => (p[2] - ((x - p[0]) * across[0] + (y - p[1]) * across[1]) / across[2]).clamp(far, near),
            _ => near,
        };
        // Where the borders cross the rows, and whether they go up or down.
        let mut crossed: Vec<(u32, f32, i8)> = Vec::new();
        for n in 0..area.ends.len() {
            let r = ring(n);
            for i in r.clone() {
                let (a, b) = (points[i], points[if i + 1 < r.end { i + 1 } else { r.start }]);
                let (from, to) = ((a[1].min(b[1]) - 0.5).ceil().max(y0), (a[1].max(b[1]) - 0.5).ceil().min(y1 + 1.0));
                let slope = (b[0] - a[0]) / (b[1] - a[1]);
                let way = if a[1] < b[1] { 1 } else { -1 };
                for y in from as i64..to as i64 {
                    let x = a[0] + (y as f64 + 0.5 - a[1]) * slope;
                    crossed.push((y as u32, x as f32, way));
                }
            }
        }
        crossed.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        for row in crossed.chunk_by(|a, b| a.0 == b.0) {
            let mut inside = 0i32;
            for pair in row.windows(2) {
                inside = if area.letters { inside + pair[0].2 as i32 } else { 1 - inside };
                if inside == 0 {
                    continue;
                }
                let y = pair[0].0 as usize;
                let (from, to) = ((pair[0].1 as f64 - 0.5).ceil().max(0.0), (pair[1].1 as f64 - 0.5).ceil().min(w));
                for x in from as usize..to.max(0.0) as usize {
                    self.put(x, y, depth(x as f64 + 0.5, y as f64 + 0.5), id);
                }
            }
        }
    }

    fn line(&self, [mut a, mut b]: [[f64; 3]; 2], wide: f64, id: u32) {
        let (w, h) = (self.width as f64, self.height as f64);
        let (dx, dy) = ((b[0] - a[0]).abs(), (b[1] - a[1]).abs());
        let (m, n, most, other) = if dx >= dy { (0, 1, w, h) } else { (1, 0, h, w) };
        if a[m] > b[m] {
            (a, b) = (b, a);
        }
        let (from, to) = ((a[m] - 0.5).round().max(0.0), (b[m] - 0.5).round().min(most - 1.0));
        if from > to || a[n].max(b[n]) < -wide || a[n].min(b[n]) > other + wide {
            return;
        }
        let len = (b[m] - a[m]).max(1e-9);
        for i in from as usize..=to as usize {
            let t = ((i as f64 + 0.5 - a[m]) / len).clamp(0.0, 1.0);
            let (middle, near) = (a[n] + (b[n] - a[n]) * t, a[2] + (b[2] - a[2]) * t);
            let (low, high) = ((middle - wide / 2.0).round().max(0.0), (middle + wide / 2.0).round().min(other));
            for j in low as usize..high.max(0.0) as usize {
                let (x, y) = if m == 0 { (i, j) } else { (j, i) };
                self.put(x, y, near, id);
            }
        }
    }
}

/// A colour of a drawing as it can be seen on its background: what is nearly as
/// light or as dark is changed.
fn seen(ink: Ink, wire: Color) -> Color {
    let bright = |[r, g, b]: Color| r as f32 * 0.3 + g as f32 * 0.59 + b as f32 * 0.11;
    let is_dark = bright(wire) > 128.0;
    if ink == WIRE {
        return if is_dark { [0xe6, 0xe8, 0xeb] } else { [0x1e, 0x21, 0x26] };
    }
    let [_, r, g, b] = ink.to_be_bytes();
    let own = bright([r, g, b]);
    match is_dark {
        true if own < 95.0 => {
            let k = (95.0 - own) / (255.0 - own);
            [r, g, b].map(|c| (c as f32 + (255.0 - c as f32) * k) as u8)
        }
        false if own > 165.0 => [r, g, b].map(|c| (c as f32 * 165.0 / own) as u8),
        _ => [r, g, b],
    }
}

/// Where light comes from, in the directions of the camera.
const KEY: [f32; 3] = [-0.42, 0.56, 0.714];
const SOFT: [f32; 3] = [0.8, -0.1, 0.59];
/// Between the first light and the eye.
const SHINE: [f32; 3] = [-0.227, 0.302, 0.926];

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn light(n: [f32; 3]) -> (f32, f32) {
    let part = |l: [f32; 3]| dot(n, l).max(0.0);
    (0.34 + 0.56 * part(KEY) + 0.2 * part(SOFT), 0.16 * part(SHINE).powi(32))
}

/// Everything that the colour of a triangle needs, for the points next to each
/// other that belong to the same one.
struct Look<'a> {
    model: &'a Model,
    id: u32,
    corners: [[f64; 3]; 3],
    area: f64,
    normals: [[f32; 3]; 3],
}

impl<'a> Look<'a> {
    fn new(model: &'a Model, id: u32, corners: [[f64; 3]; 3], axes: &[[f32; 3]; 3], stretch: f64) -> Look<'a> {
        let [a, b, c] = corners;
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        // The side that is seen; on the screen the axis Y goes down.
        let along = |p: [f64; 3]| v3(p[0] - a[0], a[1] - p[1], (p[2] - a[2]) * stretch);
        let flat = along(b).cross(along(c));
        let flat = (if flat.z < 0.0 { -flat } else { flat }).or(V3::Z).f32();
        let normals = model.normals[id as usize].map(|n| {
            let n = unpack(n);
            let n = [dot(axes[0], n), dot(axes[1], n), dot(axes[2], n)];
            if dot(n, flat) < 0.0 { n.map(|v| -v) } else { n }
        });
        Look { model, id, corners, area, normals }
    }

    fn color(&self, x: f64, y: f64) -> [f32; 3] {
        let [a, b, c] = self.corners;
        let area = if self.area.abs() < 1e-12 { 1.0 } else { self.area };
        let part = |p: [f64; 3], q: [f64; 3]| ((p[0] - x) * (q[1] - y) - (p[1] - y) * (q[0] - x)) / area;
        let k = [part(b, c), part(c, a), part(a, b)].map(|k| k.clamp(0.0, 1.0) as f32);
        let mix = |v: [[f32; 3]; 3]| [0, 1, 2].map(|i| v[0][i] * k[0] + v[1][i] * k[1] + v[2][i] * k[2]);
        let mut n = mix(self.normals);
        n[2] = n[2].max(0.0);
        let len = dot(n, n).sqrt().max(1e-6);
        // There is no light on a sheet.
        let (bright, shine) = if self.model.flat.is_some() { (1.0, 0.0) } else { light(n.map(|v| v / len)) };
        let i = self.id as usize;
        let material = &self.model.materials[self.model.used[i] as usize];
        let mut color = material.color.map(|c| c as f32);
        if let (Some(cover), Some(places)) = (&material.cover, self.model.places.get(i)) {
            let at = |j: usize| places[0][j] * k[0] + places[1][j] * k[1] + places[2][j] * k[2];
            let c = cover.at(at(0), at(1));
            color = [0, 1, 2].map(|i| color[i] * c[i] as f32 / 255.0);
        }
        if !self.model.tints.is_empty() {
            let t = mix(self.model.triangles[i].map(|p| self.model.tints[p as usize].map(|c| c as f32)));
            color = [0, 1, 2].map(|i| color[i] * t[i] / 255.0);
        }
        color.map(|c| (c * bright + 255.0 * shine).min(255.0))
    }
}

/// Draws a picture with transparent places around the model; its colours are
/// already multiplied with their opacity. With `fine` lines and borders are
/// smooth. Nothing comes back if it was stopped.
pub fn draw(model: &Model, lines: &[[u32; 2]], camera: &Camera, (width, height): (usize, usize), style: &Style, fine: bool, stop: &AtomicBool) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return Some(Vec::new());
    }
    let times = if fine { 2 } else { 1 };
    let (w, h) = (width * times, height * times);
    let camera = &camera.scaled(times as f64);
    let radius = (model.size.len() / 2.0).max(1e-300);
    let (right, up, back) = (camera.right, camera.up, camera.back);
    let middle = camera.place(V3::ZERO);
    let (half_w, half_h) = (w as f64 / 2.0 + middle.x, h as f64 / 2.0 + middle.y);
    let zoom = camera.zoom;
    // The nearest is 1, the farthest is 0, with a little space for the lines.
    let deep = 0.96 / (2.0 * radius);
    let place = |p: u32| -> [f64; 3] {
        let p = V3::from(model.points[p as usize]);
        [p.dot(right) * zoom + half_w, half_h - p.dot(up) * zoom, p.dot(back) * deep + 0.49]
    };
    let mut cells = Vec::new();
    cells.resize_with(w * h, AtomicU64::default);
    let field = Field { width: w, height: h, cells };
    let stopped = |i: usize| i.is_multiple_of(4096) && stop.load(Ordering::Relaxed);
    let count = model.triangles.len();
    share(count, |range| {
        for i in range {
            if stopped(i) {
                return;
            }
            field.triangle(model.triangles[i].map(place), i as u32);
        }
    });
    // Lines lie a little above the surfaces they belong to.
    let above = 0.002 + (2.0 / zoom * deep).min(0.01);
    let raised = |p: u32| {
        let [x, y, z] = place(p);
        [x, y, z + above]
    };
    let wide = style.density as f64 * times as f64;
    // Lines of a drawing are equally thick everywhere.
    let wide = if model.objects > 0 { (wide * 0.75).round() } else { wide * if fine { 0.65 } else { 1.0 } }.max(1.0);
    share(lines.len(), |range| {
        for i in range {
            if stopped(i) {
                return;
            }
            field.line(lines[i].map(raised), wide, (count + i) as u32);
        }
    });
    let dot_size = wide * 1.5;
    share(model.dots.len(), |range| {
        for i in range {
            let [x, y, z] = raised(model.dots[i]);
            field.line([[x - dot_size / 2.0, y, z], [x + dot_size / 2.0, y, z]], dot_size, (count + lines.len() + i) as u32);
        }
    });
    let first_area = count + lines.len() + model.dots.len();
    // Letters are easier to read when they lie above other places.
    let lifted = [0.0, above / 2.0];
    parallel(model.areas.len(), stop, |i, points: &mut Vec<[f64; 3]>| {
        let area = &model.areas[i];
        let (low, high) = (V3::from(area.low), V3::from(area.high));
        let (middle, half) = ((low + high) * 0.5, (high - low) * 0.5);
        let reach = |d: V3| ((d.x * half.x).abs() + (d.y * half.y).abs() + (d.z * half.z).abs()) * zoom;
        let (x, y) = (middle.dot(right) * zoom + half_w, half_h - middle.dot(up) * zoom);
        let (dx, dy) = (reach(right), reach(up));
        if x + dx < 0.0 || x - dx > w as f64 || y + dy < 0.0 || y - dy > h as f64 {
            return;
        }
        // Nobody can read such small letters, least of all while they move.
        let thin = dy.min(dx) * 2.0;
        if area.letters && thin < if fine { 2.0 * wide } else { 4.0 } {
            let z = middle.dot(back) * deep + 0.49 + lifted[1];
            let ends = if dx > dy { [[x - dx, y, z], [x + dx, y, z]] } else { [[x, y - dy, z], [x, y + dy, z]] };
            return field.line(ends, (thin * 0.5).max(1.0), (first_area + i) as u32);
        }
        points.clear();
        let end = area.ends.last().copied().unwrap_or(0);
        points.extend((area.first..area.first + end).map(place));
        points.iter_mut().for_each(|p| p[2] += lifted[area.letters as usize]);
        field.area(area, points, (first_area + i) as u32);
    });
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    let axes = [right.f32(), up.f32(), back.f32()];
    let id = |x: usize, y: usize| match field.cells[y * w + x].load(Ordering::Relaxed) {
        0 => None,
        v => Some(v as u32 as usize),
    };
    let step = (3 * times).max(wide as usize + 1);
    // Lines stand alone where there is no surface next to them.
    let own_lines = lines.len() - model.inks.len().min(lines.len());
    let line_color = |x: usize, y: usize, n: usize| {
        if let Some(ink) = n.checked_sub(own_lines).and_then(|n| model.inks.get(n)) {
            return seen(*ink, style.wire);
        }
        let near = [(x.wrapping_sub(step), y), (x + step, y), (x, y.wrapping_sub(step)), (x, y + step)];
        let mut near = near.iter().filter(|(x, y)| *x < w && *y < h).filter_map(|(x, y)| id(*x, *y)).filter(|i| *i < count);
        near.next().map_or(style.wire, |i| {
            let [r, g, b] = model.materials[model.used[i] as usize].color.map(u32::from);
            if r * 3 + g * 6 + b < 700 { PALE } else { EDGE }
        })
    };
    let mut out = vec![0u8; width * height * 4];
    fill(&mut out, width * 4, |row, out| {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut looks: Vec<Option<Look>> = (0..times).map(|_| None).collect();
        for (column, out) in out.chunks_exact_mut(4).enumerate() {
            let (mut sum, mut covered) = ([0.0f32; 3], 0);
            for j in 0..times {
                for i in 0..times {
                    let (x, y) = (column * times + i, row * times + j);
                    let Some(n) = id(x, y) else { continue };
                    covered += 1;
                    let color = if n < count {
                        let look = &mut looks[j];
                        if look.as_ref().is_none_or(|l| l.id != n as u32) {
                            *look = Some(Look::new(model, n as u32, model.triangles[n].map(place), &axes, zoom / deep));
                        }
                        look.as_ref().map_or([0.0; 3], |l| l.color(x as f64 + 0.5, y as f64 + 0.5))
                    } else if n >= first_area {
                        seen(model.areas[n - first_area].ink, style.wire).map(|c| c as f32)
                    } else if n >= count + lines.len() {
                        let dot = model.dots[n - count - lines.len()] as usize;
                        model.tints.get(dot).unwrap_or(&style.wire).map(|c| c as f32)
                    } else {
                        line_color(x, y, n - count).map(|c| c as f32)
                    };
                    (0..3).for_each(|c| sum[c] += color[c]);
                }
            }
            if covered > 0 {
                let all = (times * times) as f32;
                (0..3).for_each(|c| out[c] = (sum[c] / all + 0.5) as u8);
                out[3] = (covered as f32 / all * 255.0 + 0.5) as u8;
            }
        }
    });
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    if model.flat.is_none() {
        compass(&mut out, width, height, [right, up, back], style.density as f64);
    }
    Some(out)
}

/// The directions of the axes in a corner of the picture.
fn compass(out: &mut [u8], width: usize, height: usize, [right, up, back]: [V3; 3], density: f64) {
    let size = 26.0 * density;
    let (x0, y0) = (size * 1.75, height as f64 - size * 1.75);
    if (width as f64) < size * 7.0 || (height as f64) < size * 7.0 {
        return;
    }
    let letters: [&[[f64; 4]]; 3] = [
        &[[-1.0, -1.0, 1.0, 1.0], [-1.0, 1.0, 1.0, -1.0]],
        &[[-1.0, -1.0, 0.0, 0.0], [1.0, -1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
        &[[-1.0, -1.0, 1.0, -1.0], [1.0, -1.0, -1.0, 1.0], [-1.0, 1.0, 1.0, 1.0]],
    ];
    let mut axes = [(V3::X, [0xe0, 0x4f, 0x4a], letters[0]), (V3::Y, [0x3f, 0xa8, 0x55], letters[1]), (V3::Z, [0x3b, 0x82, 0xe6], letters[2])];
    // The one that points to the eye is drawn last.
    axes.sort_by(|a, b| a.0.dot(back).total_cmp(&b.0.dot(back)));
    for (axis, color, letter) in axes {
        let (x, y) = (axis.dot(right), -axis.dot(up));
        stroke(out, width, height, [x0, y0, x0 + x * size, y0 + y * size], 1.8 * density, color);
        let k = 3.2 * density;
        let far = size + 8.0 * density;
        let (cx, cy) = (x0 + x * far, y0 + y * far);
        // A letter over the middle would hide the axes.
        if x.hypot(y) > 0.2 {
            for [a, b, c, d] in letter {
                stroke(out, width, height, [cx + a * k, cy + b * k, cx + c * k, cy + d * k], 1.3 * density, color);
            }
        }
    }
}

/// A line with smooth borders.
fn stroke(out: &mut [u8], width: usize, height: usize, [ax, ay, bx, by]: [f64; 4], wide: f64, color: Color) {
    let (dx, dy) = (bx - ax, by - ay);
    let square = (dx * dx + dy * dy).max(1e-9);
    let r = wide / 2.0;
    let range = |a: f64, b: f64, most: usize| (a.min(b) - r - 1.0).max(0.0) as usize..((a.max(b) + r + 2.0).max(0.0) as usize).min(most);
    for y in range(ay, by, height) {
        for x in range(ax, bx, width) {
            let (px, py) = (x as f64 + 0.5 - ax, y as f64 + 0.5 - ay);
            let t = ((px * dx + py * dy) / square).clamp(0.0, 1.0);
            let far = (px - dx * t).hypot(py - dy * t);
            let cover = (r + 0.5 - far).clamp(0.0, 1.0);
            if cover > 0.0 {
                let i = (y * width + x) * 4;
                for c in 0..4 {
                    let new = if c == 3 { 255.0 } else { color[c] as f64 };
                    out[i + c] = (out[i + c] as f64 * (1.0 - cover) + new * cover + 0.5) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Frame;
    use crate::mesh::{body, creases, Builder};

    const STYLE: Style = Style { edges: true, wire: [100; 3], density: 1.0 };

    fn picture(model: &Model, camera: &Camera, fine: bool) -> Vec<u8> {
        draw(model, &creases(model), camera, (200, 160), &STYLE, fine, &AtomicBool::new(false)).unwrap()
    }

    fn at(p: &[u8], x: usize, y: usize) -> [u8; 4] {
        p[(y * 200 + x) * 4..][..4].try_into().unwrap()
    }

    fn model(parts: &[(crate::mesh::Piece, V3, Color)]) -> Model {
        let mut b = Builder::default();
        for (piece, place, color) in parts {
            let color = b.color(*color);
            b.add(piece, &Frame::moved(*place), color);
        }
        b.finish().unwrap()
    }

    #[test]
    fn the_nearest_is_seen() {
        // A red block in front of a green one, that is higher.
        let red = (body::block(4.0, 1.0, 2.0), v3(0.0, -3.0, -1.0), [255, 0, 0]);
        let green = (body::block(4.0, 1.0, 4.0), v3(0.0, 0.0, 0.0), [0, 255, 0]);
        let m = model(&[red, green]);
        for fine in [false, true] {
            let front = picture(&m, &Camera::new(Side::Front, V3::Z, m.size, (200.0, 160.0)), fine);
            let (top, low, out) = (at(&front, 100, 45), at(&front, 100, 110), at(&front, 100, 3));
            assert!(top[1] > 100 && top[0] < 60 && low[0] > 100 && low[1] < 60, "{top:?} {low:?}");
            assert_eq!((top[3], out), (255, [0; 4]));
            let back = picture(&m, &Camera::new(Side::Back, V3::Z, m.size, (200.0, 160.0)), fine);
            assert!(at(&back, 100, 110)[1] > 100);
        }
    }

    #[test]
    fn the_sides_are_where_they_should_be() {
        // A long body along X with a small one on the end, up is Y or Z.
        for up in [V3::Z, V3::Y] {
            let end = (body::block(1.0, 1.0, 1.0), v3(5.0, 0.0, 0.0), [255, 0, 0]);
            let top = (body::block(1.0, 1.0, 1.0), up * 5.0, [0, 0, 255]);
            let m = model(&[(body::block(1.0, 1.0, 1.0), V3::ZERO, [0, 255, 0]), end, top]);
            let look = |side: Side| {
                let p = picture(&m, &Camera::new(side, up, m.size, (200.0, 160.0)), true);
                let find = |c: usize| {
                    let hits = (0..160 * 200).filter(|i| p[i * 4 + c] > 90 && (0..3).all(|d| d == c || p[i * 4 + d] < 60));
                    let hits: Vec<_> = hits.map(|i| (i % 200, i / 200)).collect();
                    let n = hits.len().max(1);
                    (hits.iter().map(|h| h.0).sum::<usize>() / n, hits.iter().map(|h| h.1).sum::<usize>() / n)
                };
                (find(0), find(1), find(2))
            };
            let (red, green, blue) = look(Side::Front);
            assert!(red.0 > green.0 + 50 && blue.1 + 50 < green.1 && red.1.abs_diff(green.1) < 5, "{red:?} {green:?} {blue:?}");
            let (red, green, _) = look(Side::Back);
            assert!(red.0 + 50 < green.0);
            let (red, _, blue) = look(Side::Isometric);
            assert!(red.0 > 110 && red.1 > blue.1 + 30, "{red:?} {blue:?}");
        }
    }

    #[test]
    fn the_camera_moves() {
        let size = v3(2.0, 4.0, 6.0);
        let mut c = Camera::new(Side::Front, V3::Z, size, (100.0, 100.0));
        assert!((c.place(v3(0.0, 0.0, 3.0)).y + 44.0).abs() < 1e-9);
        // A place under the pointer stays there.
        let p = v3(0.5, 0.0, 1.0);
        let before = c.place(p);
        c.enlarge(3.0, before.x, before.y, size);
        assert!(c.place(p).far(before) < 1e-9 && (c.zoom / 3.0 - 88.0 / 6.0).abs() < 1e-9);
        c.shift(10.0, -5.0);
        assert!(c.place(p).far(before + v3(10.0, -5.0, 0.0)) < 1e-9);
        // To the right: what was in front goes to the right side.
        let mut c = Camera::new(Side::Front, V3::Z, size, (100.0, 100.0));
        c.turn(std::f64::consts::FRAC_PI_2, 0.0);
        assert!(c.place(-V3::Y).x > 1.0 && c.right.far(-V3::Y) < 1e-9);
        let mut c = Camera::new(Side::Front, V3::Z, size, (100.0, 100.0));
        c.turn(0.0, 0.5);
        assert!(c.place(-V3::Y).y > 1.0);
        for _ in 0..1000 {
            c.turn(0.37, -0.21);
        }
        assert!((c.right.cross(c.up).dot(c.back) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn drawings_have_filled_places_and_colours() {
        let square = |a: f64, b: f64, z: f64| vec![v3(a, a, z), v3(b, a, z), v3(b, b, z), v3(a, b, z)];
        let put = |z: f64| {
            let mut b = Builder::default();
            // The second line around leaves a hole, but not in a letter.
            b.area([square(-10.0, 10.0, z), square(-5.0, 5.0, z)].into_iter().map(Vec::into_iter), 0xff0000, false);
            b.area([square(-4.0, 1.0, z), square(-1.0, 4.0, z)].into_iter().map(Vec::into_iter), 0x0000ff, true);
            // In the middle of a row of the picture.
            b.line([v3(-10.0, 65.5 / 8.8, z), v3(10.0, 65.5 / 8.8, z)].into_iter(), WIRE);
            b.drawing(3, 0);
            b
        };
        let m = put(0.0).finish().unwrap();
        assert_eq!(m.flat, Some(Side::Top));
        let camera = Camera::new(Side::Top, V3::Z, m.size, (200.0, 200.0));
        for fine in [false, true] {
            let p = draw(&m, &m.lines, &camera, (200, 200), &STYLE, fine, &AtomicBool::new(false)).unwrap();
            // 8.8 points of the picture in a unit.
            let of = |x: f64, y: f64| at(&p, (100.0 + x * 8.8) as usize, (100.0 - y * 8.8) as usize);
            assert_eq!((of(-7.0, 0.0), of(4.5, 0.0), of(0.0, 0.0), of(-3.0, -3.0)), ([255, 0, 0, 255], [0; 4], [0, 0, 255, 255], [0, 0, 255, 255]));
            assert_eq!((of(5.0, 7.45), of(3.0, -3.0), at(&p, 10, 190)), ([0x1e, 0x21, 0x26, 255], [0; 4], [0; 4]));
        }
        // The same turned: it is not cut where it goes away from the eye.
        let mut b = put(0.0);
        b.add(&body::block(1.0, 1.0, 1.0), &Frame::moved(v3(0.0, 0.0, 20.0)), 0);
        let m = b.finish().unwrap();
        assert_eq!(m.flat, None);
        let p = picture(&m, &Camera::new(Side::Isometric, V3::Z, m.size, (200.0, 160.0)), true);
        let red = p.chunks(4).filter(|c| c[0] > 200 && c[1] < 20).count();
        assert!((2700..3400).contains(&red), "{red}");
        // Yellow cannot be seen on white, and blue not on black.
        assert_eq!((seen(0xffff00, [80; 3])[2], seen(0xff0000, [80; 3])), (0, [255, 0, 0]));
        assert!(seen(0xffff00, [80; 3])[0] < 200 && seen(0x0000ff, [200; 3])[0] > 50);
    }

    #[test]
    fn lines_alone_and_strange_sizes() {
        let line = crate::mesh::Piece { points: vec![V3::ZERO, v3(4.0, 0.0, 4.0)], lines: vec![[0, 1]], ..Default::default() };
        let m = model(&[(line, V3::ZERO, [0; 3])]);
        let c = Camera::new(Side::Front, V3::Z, m.size, (200.0, 160.0));
        let p = draw(&m, &m.lines, &c, (200, 160), &STYLE, false, &AtomicBool::new(false)).unwrap();
        assert_eq!(at(&p, 100, 79), [100, 100, 100, 255]);
        for (w, h) in [(1, 1), (3, 200), (0, 0)] {
            let p = draw(&m, &m.lines, &c, (w, h), &STYLE, true, &AtomicBool::new(false)).unwrap();
            assert_eq!(p.len(), w * h * 4);
        }
        assert!(draw(&m, &m.lines, &c, (200, 160), &STYLE, true, &AtomicBool::new(true)).is_none());
        // Very near, most of it is outside.
        let block = model(&[(body::block(1.0, 1.0, 1.0), V3::ZERO, [0, 255, 0])]);
        let mut c = Camera::new(Side::Isometric, V3::Z, block.size, (200.0, 160.0));
        c.enlarge(1e5, 3.0, 2.0, block.size);
        let p = picture(&block, &c, false);
        assert!(p.chunks(4).filter(|p| p[3] == 255).count() > 150 * 200);
    }
}
