//! The drawings that Word and PowerPoint have in common: colours of the theme,
//! fills, outlines, shapes and groups of them.

use crate::body::label;
use crate::draw::{Color, Gradient, Matrix, Op, Paint, Path, Shown, Step, BLACK, WHITE};
use crate::fonts::Fonts;
use crate::format::tr;
use crate::geometry::{self, Adjust, Part};
use crate::metafile::{self, Tools};
use crate::package::{Link, Links, Package};
use crate::xml::Node;
use std::collections::HashMap;
use std::rc::Rc;

/// The smallest units of length in a point.
pub const UNIT: f32 = 12700.0;

#[derive(Default)]
pub struct Theme {
    colors: HashMap<String, Color>,
    major: String,
    minor: String,
    /// The same for letters that are written from right to left.
    major_other: String,
    minor_other: String,
    fills: Vec<Node>,
    backgrounds: Vec<Node>,
    lines: Vec<Node>,
}

/// The colours of Office, if a file has none of its own.
const COLORS: [(&str, u32); 12] = [
    ("dk1", 0x000000),
    ("lt1", 0xffffff),
    ("dk2", 0x44546a),
    ("lt2", 0xe7e6e6),
    ("accent1", 0x4472c4),
    ("accent2", 0xed7d31),
    ("accent3", 0xa5a5a5),
    ("accent4", 0xffc000),
    ("accent5", 0x5b9bd5),
    ("accent6", 0x70ad47),
    ("hlink", 0x0563c1),
    ("folHlink", 0x954f72),
];

const NAMED: &[(&str, u32)] = &[
    ("black", 0x000000),
    ("white", 0xffffff),
    ("red", 0xff0000),
    ("green", 0x008000),
    ("blue", 0x0000ff),
    ("yellow", 0xffff00),
    ("cyan", 0x00ffff),
    ("aqua", 0x00ffff),
    ("magenta", 0xff00ff),
    ("fuchsia", 0xff00ff),
    ("gray", 0x808080),
    ("grey", 0x808080),
    ("ltGray", 0xd3d3d3),
    ("lightGray", 0xd3d3d3),
    ("dkGray", 0xa9a9a9),
    ("darkGray", 0xa9a9a9),
    ("silver", 0xc0c0c0),
    ("maroon", 0x800000),
    ("navy", 0x000080),
    ("darkBlue", 0x00008b),
    ("dkBlue", 0x00008b),
    ("darkRed", 0x8b0000),
    ("dkRed", 0x8b0000),
    ("darkGreen", 0x006400),
    ("dkGreen", 0x006400),
    ("olive", 0x808000),
    ("purple", 0x800080),
    ("teal", 0x008080),
    ("lime", 0x00ff00),
    ("orange", 0xffa500),
    ("gold", 0xffd700),
    ("pink", 0xffc0cb),
    ("brown", 0xa52a2a),
    ("darkYellow", 0x808000),
    ("darkCyan", 0x008080),
    ("darkMagenta", 0x800080),
    ("lightBlue", 0xadd8e6),
    ("skyBlue", 0x87ceeb),
    ("steelBlue", 0x4682b4),
];

pub fn rgb(v: u32) -> Color {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]
}

/// A colour of six hexadecimal digits, with or without `#`, or its name.
pub fn hex(text: &str) -> Option<Color> {
    let digits = text.trim().trim_start_matches('#');
    if digits.len() == 6 {
        return u32::from_str_radix(digits, 16).ok().map(rgb);
    }
    if digits.len() == 3 && text.starts_with('#') {
        let v = u32::from_str_radix(digits, 16).ok()?;
        return Some(rgb((v >> 8 & 15) * 0x110000 + (v >> 4 & 15) * 0x1100 + (v & 15) * 0x11));
    }
    named(digits)
}

pub fn named(name: &str) -> Option<Color> {
    NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| rgb(*v))
}

fn to_hsl(c: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = c;
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) / 2.0, max - min);
    if d <= 0.0 {
        return [0.0, 0.0, l];
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
    let h = match max {
        m if m == r => ((g - b) / d).rem_euclid(6.0),
        m if m == g => (b - r) / d + 2.0,
        _ => (r - g) / d + 4.0,
    };
    [h * 60.0, s.min(1.0), l]
}

fn from_hsl([h, s, l]: [f32; 3]) -> [f32; 3] {
    // Too much of saturation is not cut off before the end, as in Office.
    let (s, l) = (s.max(0.0), l.clamp(0.0, 1.0));
    let part = |n: f32| {
        let k = (n + h.rem_euclid(360.0) / 30.0) % 12.0;
        l - s * l.min(1.0 - l) * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [part(0.0), part(8.0), part(4.0)]
}

/// How the colours of a gradient follow each other.
#[derive(Clone, Copy, Debug)]
pub enum Way {
    /// The angle, and whether it is that of a square which is stretched later.
    Line(f32, bool),
    /// From the middle of this part of the shape to the circle around the shape.
    Circle([f32; 4]),
    /// From this part of the shape to its edges.
    Frames([f32; 4]),
}

/// Office lets two colours flow into each other softly and as light does, and
/// only between more of them it takes the numbers as they are.
fn softened(mut stops: Vec<(f32, Color)>) -> Vec<(f32, Color)> {
    const STEPS: usize = 16;
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let two = match stops[..] {
        [a, b] => a.1 != b.1,
        [a, b, c] => a.1 == c.1 && a.1 != b.1,
        _ => false,
    };
    if !two {
        return stops;
    }
    let mut out = vec![stops[0]];
    for pair in stops.windows(2) {
        let ((from, a), (to, b)) = (pair[0], pair[1]);
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            let share = (1.0 - (t * std::f32::consts::PI).cos()) / 2.0;
            let mix = |n: usize| {
                let (a, b) = (a[n] as f32 / 255.0, b[n] as f32 / 255.0);
                let v = if n == 3 { a + (b - a) * t } else { curved(linear(a) + (linear(b) - linear(a)) * share) };
                (v.clamp(0.0, 1.0) * 255.0).round() as u8
            };
            out.push((from + (to - from) * t, [0, 1, 2, 3].map(mix)));
        }
    }
    out
}

fn linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn curved(v: f32) -> f32 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

impl Theme {
    pub fn new(node: Option<&Node>) -> Theme {
        let mut theme = Theme {
            major: "Calibri Light".into(),
            minor: "Calibri".into(),
            major_other: "Times New Roman".into(),
            minor_other: "Arial".into(),
            ..Default::default()
        };
        theme.colors = COLORS.iter().map(|(n, v)| (n.to_string(), rgb(*v))).collect();
        let Some(elements) = node.and_then(|n| n.child("themeElements")) else { return theme };
        for color in elements.child("clrScheme").into_iter().flat_map(|s| &s.children) {
            let value = color.children.first().and_then(|c| match &*c.name {
                "srgbClr" => hex(c.attr("val")?),
                "sysClr" => hex(c.attr("lastClr").unwrap_or(if c.attr("val") == Some("window") { "ffffff" } else { "000000" })),
                _ => None,
            });
            if let Some(v) = value {
                theme.colors.insert(color.name.to_string(), v);
            }
        }
        let font = |kind: &str, script: &str| {
            let face = elements.at(&["fontScheme", kind, script])?.attr("typeface")?;
            (!face.is_empty()).then(|| face.to_string())
        };
        theme.major = font("majorFont", "latin").unwrap_or(theme.major);
        theme.minor = font("minorFont", "latin").unwrap_or(theme.minor);
        theme.major_other = font("majorFont", "cs").unwrap_or(theme.major_other);
        theme.minor_other = font("minorFont", "cs").unwrap_or(theme.minor_other);
        let list = |name: &str| elements.at(&["fmtScheme", name]).map_or(Vec::new(), |l| l.children.clone());
        theme.fills = list("fillStyleLst");
        theme.backgrounds = list("bgFillStyleLst");
        theme.lines = list("lnStyleLst");
        theme
    }

    /// A font by its name or by what it is for, as `+mn-lt` or `minorHAnsi`.
    pub fn font<'a>(&'a self, name: &'a str) -> &'a str {
        match name {
            "+mj-cs" | "majorBidi" => &self.major_other,
            "+mn-cs" | "minorBidi" => &self.minor_other,
            n if n.starts_with("+mj") || n.starts_with("major") => &self.major,
            n if n.starts_with("+mn") || n.starts_with("minor") => &self.minor,
            n => n,
        }
    }
}

/// How a shape is filled.
#[derive(Clone, Debug)]
pub enum Fill {
    None,
    Color(Color),
    Gradient { stops: Vec<(f32, Color)>, way: Way },
    Picture { picture: usize, cut: [f32; 4], inset: [f32; 4], tile: Option<(f32, f32)>, alpha: u8 },
}

#[derive(Clone, Debug)]
pub struct Outline {
    pub color: Color,
    pub width: f32,
    pub dashes: Vec<f32>,
    /// The kinds of the arrows at both ends with their lengths and widths.
    ends: [Option<(String, f32, f32)>; 2],
}

impl Outline {
    pub fn new(color: Color, width: f32, kind: &str) -> Outline {
        Outline { color, width, dashes: dashes(kind).iter().map(|d| d * width).collect(), ends: [None, None] }
    }
}

/// Where a shape is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Clockwise in degrees.
    pub turn: f32,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Place {
    /// Reads `xfrm`.
    pub fn read(node: &Node) -> Option<Place> {
        let (off, ext) = (node.child("off")?, node.child("ext")?);
        Some(Place {
            x: off.number("x")? / UNIT,
            y: off.number("y")? / UNIT,
            w: ext.number("cx")?.max(0.0) / UNIT,
            h: ext.number("cy")?.max(0.0) / UNIT,
            turn: node.number("rot").unwrap_or(0.0) / 60_000.0,
            flip_h: matches!(node.attr("flipH"), Some("1" | "true")),
            flip_v: matches!(node.attr("flipV"), Some("1" | "true")),
        })
    }

    /// From the corner of the shape to where it is. Letters are never seen as
    /// in a mirror.
    pub fn matrix(&self, letters: bool) -> Matrix {
        let (cx, cy) = (self.w / 2.0, self.h / 2.0);
        let mut m = Matrix::ONE;
        if !letters {
            m = Matrix::scale(if self.flip_h { -1.0 } else { 1.0 }, if self.flip_v { -1.0 } else { 1.0 });
        }
        m.then(Matrix::turn(self.turn)).around(cx, cy).then(Matrix::shift(self.x, self.y))
    }
}

/// How the places inside of a group become places on the page.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    from: (f32, f32),
    scale: (f32, f32),
    to: Place,
}

impl Space {
    pub const PAGE: Space = Space {
        from: (0.0, 0.0),
        scale: (1.0, 1.0),
        to: Place { x: 0.0, y: 0.0, w: 0.0, h: 0.0, turn: 0.0, flip_h: false, flip_v: false },
    };

    /// The inside of a group that has this place itself.
    pub fn group(to: Place, xfrm: Option<&Node>) -> Space {
        let inner = |name: &str, x: &str, y: &str| {
            let n = xfrm?.child(name)?;
            Some((n.number(x)? / UNIT, n.number(y)? / UNIT))
        };
        let from = inner("chOff", "x", "y").unwrap_or((to.x, to.y));
        let size = inner("chExt", "cx", "cy").unwrap_or((to.w, to.h));
        let scale = |to: f32, from: f32| if from > 0.0 && to > 0.0 { to / from } else { 1.0 };
        Space { from, scale: (scale(to.w, size.0), scale(to.h, size.1)), to }
    }

    /// Things that stand at this place come to the corner.
    pub fn shifted(self, x: f32, y: f32) -> Space {
        Space { from: (x, y), ..self }
    }

    pub fn place(&self, p: Place) -> Place {
        let (sx, sy) = self.scale;
        // A shape that lies on its side is stretched the other way.
        let side = (p.turn.rem_euclid(180.0) - 90.0).abs() < 45.0;
        let (w, h) = if side { (p.w * sy, p.h * sx) } else { (p.w * sx, p.h * sy) };
        let (cx, cy) = (p.x + p.w / 2.0 - self.from.0, p.y + p.h / 2.0 - self.from.1);
        let mut q = Place { x: self.to.x + cx * sx - w / 2.0, y: self.to.y + cy * sy - h / 2.0, w, h, ..p };
        if self.to.flip_h {
            q.x = 2.0 * self.to.x + self.to.w - q.x - w;
            q.flip_h = !q.flip_h;
            q.turn = -q.turn;
        }
        if self.to.flip_v {
            q.y = 2.0 * self.to.y + self.to.h - q.y - h;
            q.flip_v = !q.flip_v;
            q.turn = -q.turn;
        }
        q
    }
}

/// Everything that is needed to understand the drawings of one part of a file.
#[derive(Clone, Copy)]
pub struct Art<'a> {
    pub package: &'a Package,
    pub fonts: &'a Fonts,
    pub theme: &'a Theme,
    /// Which colour of the theme stands for which name.
    pub map: &'a HashMap<String, String>,
    pub links: &'a Links,
}

/// How long the strokes and the gaps of a line are, in widths of the line.
fn dashes(name: &str) -> &'static [f32] {
    match name {
        "dot" | "sysDot" => &[1.0, 1.0],
        "dash" => &[4.0, 3.0],
        "sysDash" => &[3.0, 1.0],
        "lgDash" => &[8.0, 3.0],
        "dashDot" => &[4.0, 3.0, 1.0, 3.0],
        "sysDashDot" => &[3.0, 1.0, 1.0, 1.0],
        "lgDashDot" => &[8.0, 3.0, 1.0, 3.0],
        "lgDashDotDot" => &[8.0, 3.0, 1.0, 3.0, 1.0, 3.0],
        "sysDashDotDot" => &[3.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        _ => &[],
    }
}

impl<'a> Art<'a> {
    /// The colour that is written inside of an element.
    pub fn color(&self, parent: &Node, own: Option<Color>) -> Option<Color> {
        parent.children.iter().find_map(|c| self.one_color(c, own))
    }

    fn one_color(&self, node: &Node, own: Option<Color>) -> Option<Color> {
        let val = node.attr("val");
        let part = |name: &str| Some(node.number(name)? / 100_000.0);
        let base = match &*node.name {
            "srgbClr" => hex(val?)?,
            "schemeClr" if val == Some("phClr") => own?,
            "schemeClr" => {
                let name = val?;
                let name = self.map.get(name).map_or(name, |n| n.as_str());
                let name = match name {
                    "tx1" => "dk1",
                    "tx2" => "dk2",
                    "bg1" => "lt1",
                    "bg2" => "lt2",
                    n => n,
                };
                *self.theme.colors.get(name)?
            }
            "sysClr" => hex(node.attr("lastClr").unwrap_or(if val == Some("window") { "ffffff" } else { "000000" }))?,
            "prstClr" => named(val?).unwrap_or(BLACK),
            "scrgbClr" => {
                let v = |n| (curved(part(n).unwrap_or(0.0).clamp(0.0, 1.0)) * 255.0).round() as u8;
                [v("r"), v("g"), v("b"), 255]
            }
            "hslClr" => {
                let c = from_hsl([node.number("hue")? / 60_000.0, part("sat")?, part("lum")?]);
                [(c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8, 255]
            }
            _ => return None,
        };
        let mut alpha = base[3] as f32 / 255.0;
        let mut c = [base[0], base[1], base[2]].map(|v| v as f32 / 255.0);
        for change in &node.children {
            let v = change.number("val").unwrap_or(0.0) / 100_000.0;
            let mut hsl = to_hsl(c);
            match &*change.name {
                "alpha" => alpha = v,
                "alphaMod" => alpha *= v,
                "alphaOff" => alpha += v,
                "shade" => c = c.map(|p| curved(linear(p) * v)),
                "tint" => c = c.map(|p| curved(linear(p) * v + 1.0 - v)),
                "inv" => c = c.map(|p| 1.0 - p),
                "gray" => c = [c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11; 3],
                name => {
                    match name {
                        "lumMod" => hsl[2] *= v,
                        "lumOff" => hsl[2] += v,
                        "lum" => hsl[2] = v,
                        "satMod" => hsl[1] *= v,
                        "satOff" => hsl[1] += v,
                        "sat" => hsl[1] = v,
                        "hueMod" => hsl[0] *= v,
                        "hueOff" => hsl[0] += v * 100_000.0 / 60_000.0,
                        "comp" => hsl[0] += 180.0,
                        _ => continue,
                    }
                    c = from_hsl(hsl).map(|p| p.clamp(0.0, 1.0));
                }
            }
        }
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Some([byte(c[0]), byte(c[1]), byte(c[2]), byte(alpha)])
    }

    /// The fill that is written inside of an element, if there is any.
    pub fn fill(&self, parent: &Node, own: Option<Color>, group: Option<&Fill>) -> Option<Fill> {
        parent.children.iter().find_map(|c| self.one_fill(c, own, group))
    }

    fn one_fill(&self, node: &Node, own: Option<Color>, group: Option<&Fill>) -> Option<Fill> {
        Some(match &*node.name {
            "noFill" => Fill::None,
            "solidFill" => self.color(node, own).map_or(Fill::None, Fill::Color),
            "grpFill" => group.cloned().unwrap_or(Fill::None),
            "pattFill" => {
                let part = |n: &str| node.child(n).and_then(|c| self.color(c, own));
                let (a, b) = (part("fgClr").unwrap_or(BLACK), part("bgClr").unwrap_or(WHITE));
                // The pattern itself is too fine to be worth it.
                let share = match node.attr("prst").unwrap_or("") {
                    p if p.starts_with("pct") => p[3..].parse::<f32>().unwrap_or(50.0) / 100.0,
                    p if p.starts_with("lt") => 0.25,
                    p if p.starts_with("dk") => 0.75,
                    _ => 0.4,
                };
                Fill::Color([0, 1, 2, 3].map(|i| (a[i] as f32 * share + b[i] as f32 * (1.0 - share)) as u8))
            }
            "gradFill" => {
                let stops: Vec<(f32, Color)> = node
                    .child("gsLst")?
                    .all("gs")
                    .filter_map(|g| Some(((g.number("pos")? / 100_000.0).clamp(0.0, 1.0), self.color(g, own)?)))
                    .collect();
                if stops.is_empty() {
                    return Some(Fill::None);
                }
                let way = match node.child("path") {
                    Some(p) => {
                        let [l, t, r, b] = sides(p.child("fillToRect"));
                        let inner = [l, t, l.max(1.0 - r), t.max(1.0 - b)];
                        if p.attr("path") == Some("circle") { Way::Circle(inner) } else { Way::Frames(inner) }
                    }
                    None => {
                        let line = node.child("lin");
                        let angle = line.and_then(|l| l.number("ang")).unwrap_or(0.0) / 60_000.0;
                        Way::Line(angle, matches!(line.and_then(|l| l.attr("scaled")), Some("1" | "true")))
                    }
                };
                Fill::Gradient { stops: softened(stops), way }
            }
            "blipFill" => self.picture(node).unwrap_or(Fill::None),
            _ => return None,
        })
    }

    fn blip(&self, node: &Node) -> Option<&Link> {
        let blip = node.child("blip")?;
        self.links.get(blip.link("embed").or_else(|| blip.link("link"))?).filter(|l| !l.external)
    }

    /// The picture of a `blipFill` in its place, whatever kind it is of.
    pub fn shown(&self, node: &Node, path: &Rc<Path>, w: f32, h: f32) -> Vec<Op> {
        match self.picture(node) {
            Some(fill) => paint(&fill, path, w, h),
            None => self.vector(self.blip(node).map_or("", |l| &l.target), path, sides(node.child("srcRect")), w, h),
        }
    }

    /// What is seen in the place of a picture that has no pixels.
    pub fn vector(&self, name: &str, path: &Rc<Path>, cut: [f32; 4], w: f32, h: f32) -> Vec<Op> {
        let tools = Tools { fonts: self.fonts, keep: &|data| self.package.keep(data) };
        // The whole picture is larger if a part of it is cut off.
        let (wide, high) = ((1.0 - cut[0] - cut[2]).max(0.01), (1.0 - cut[1] - cut[3]).max(0.01));
        let (wide, high) = (w / wide, h / high);
        let ops = self.package.metafile(name).and_then(|data| metafile::play(&data, wide, high, &tools));
        match ops {
            Some(ops) => vec![Op::Group(Matrix::ONE, Some(path.clone()), [Op::moved(-cut[0] * wide, -cut[1] * high, ops)].into())],
            None => self.missing(w, h),
        }
    }

    /// Something that cannot be shown leaves a pale frame which says so.
    pub fn missing(&self, w: f32, h: f32) -> Vec<Op> {
        if w < 1.0 || h < 1.0 {
            return Vec::new();
        }
        let grey = [0x80, 0x80, 0x80, 0x60];
        let mut out = vec![
            Op::rect(0.0, 0.0, w, h, [0x80, 0x80, 0x80, 0x18]),
            Op::Stroke(Rc::new(Path::rect(0.25, 0.25, w - 0.5, h - 0.5)), grey, 0.5, [].into()),
        ];
        let whole = tr("Unrecognized object");
        let words: Vec<&str> = whole.split(' ').collect();
        // In one line if there is enough space for it, otherwise in two.
        let tries = [vec![whole.as_str()], words].map(|lines| {
            let wide = lines.iter().map(|l| label(self, l, 1.0, false, BLACK).1).fold(0.01, f32::max);
            let size = ((w - 4.0) / wide).min((h - 2.0) / lines.len() as f32 / 1.2).min(9.0);
            (size, lines)
        });
        let [one, two] = tries;
        let (size, lines) = if one.0 >= two.0 { one } else { two };
        // Smaller letters cannot be read.
        if size >= 3.0 {
            let top = (h - lines.len() as f32 * size * 1.2) / 2.0;
            for (i, line) in lines.iter().enumerate() {
                let (ops, wide) = label(self, line, size, false, [0x60, 0x60, 0x60, 255]);
                out.push(Op::moved((w - wide) / 2.0, top + i as f32 * size * 1.2, ops));
            }
        }
        out
    }

    /// What is done with the colours of a picture, in words for the loader, and
    /// whether something of it becomes transparent.
    fn change(&self, blip: &Node) -> (String, bool) {
        let mut all = Vec::new();
        let mut clear = false;
        for c in &blip.children {
            let part = |name: &str| c.number(name).unwrap_or(0.0) / 100_000.0;
            match &*c.name {
                "clrChange" => {
                    let color = |name: &str| c.child(name).and_then(|n| self.color(n, None));
                    if let (Some(from), Some(to)) = (color("clrFrom"), color("clrTo")) {
                        let hex = |c: Color| c.map(|b| format!("{b:02x}")).concat();
                        all.push(format!("swap,{},{}", hex(from), hex(to)));
                        clear |= to[3] < 255;
                    }
                }
                "lum" => all.push(format!("light,{},{}", part("bright"), part("contrast"))),
                "grayscl" => all.push("grey".into()),
                _ => {}
            }
        }
        (all.join(" "), clear)
    }

    /// The picture of a `blipFill`.
    pub fn picture(&self, node: &Node) -> Option<Fill> {
        let blip = node.child("blip")?;
        let link = self.blip(node)?;
        let (change, clear) = self.change(blip);
        let picture = self.package.changed(self.package.picture(&link.target)?, &change, clear);
        let alpha = blip.child("alphaModFix").and_then(|a| a.number("amt")).map_or(255, |a| (a / 100_000.0 * 255.0) as u8);
        // Small pictures may fill a place side by side, with 96 pixels in an inch.
        let tile = node.child("tile").map(|t| {
            let v = |n| t.number(n).unwrap_or(100_000.0) / 100_000.0;
            let (w, h) = self.package.size(picture);
            (w as f32 * 0.75 * v("sx"), h as f32 * 0.75 * v("sy"))
        });
        Some(Fill::Picture { picture, cut: sides(node.child("srcRect")), inset: sides(node.at(&["stretch", "fillRect"])), tile, alpha })
    }

    /// The outline `ln` of an element, with what the theme says about it.
    pub fn outline(&self, line: Option<&Node>, style: Option<(&Node, Option<Color>)>) -> Option<Outline> {
        let usual = style.and_then(|(n, _)| {
            let number = n.number("idx")? as usize;
            self.theme.lines.get(number.checked_sub(1)?)
        });
        let own = style.and_then(|s| s.1);
        let all = [line, usual];
        let nodes = || all.iter().flatten().copied();
        let color = match nodes().find_map(|n| self.fill(n, own, None))? {
            Fill::Color(c) => c,
            Fill::Gradient { stops, .. } => stops[0].1,
            _ => return None,
        };
        let width = nodes().find_map(|n| n.number("w")).unwrap_or(9525.0) / UNIT;
        let kind = nodes().find_map(|n| n.child("prstDash")).and_then(|d| d.attr("val")).unwrap_or("solid");
        let ends = ["headEnd", "tailEnd"].map(|name| {
            let end = nodes().find_map(|n| n.child(name))?;
            let kind = end.attr("type").filter(|t| *t != "none")?;
            let size = |n| match end.attr(n) {
                Some("sm") => 2.0,
                Some("lg") => 5.0,
                _ => 3.0,
            };
            Some((kind.to_string(), size("len"), size("w")))
        });
        let width = width.max(0.25);
        Some(Outline { ends, ..Outline::new(color, width, kind) })
    }

    /// Draws a shape at the corner. What the shape itself does not say is
    /// looked for in the following elements.
    pub fn shape(&self, props: &[&Node], style: Option<&Node>, w: f32, h: f32, group: Option<&Fill>) -> Vec<Op> {
        let reference = |name: &str| {
            let node = style?.child(name)?;
            Some((node, self.color(node, None)))
        };
        let fill = props.iter().find_map(|p| self.fill(p, None, group)).or_else(|| {
            let (node, color) = reference("fillRef")?;
            self.styled(node.number("idx")? as usize, color)
        });
        let line = props.iter().find_map(|p| p.child("ln"));
        let outline = self.outline(line, reference("lnRef"));
        let mut out = Vec::new();
        for part in outlines(props, w, h) {
            let path = Rc::new(part.path);
            if let Some(fill) = fill.as_ref().filter(|_| part.fill) {
                out.extend(paint(fill, &path, w, h));
            }
            if let Some(outline) = outline.as_ref().filter(|_| part.stroke) {
                out.extend(draw_line(outline, &path));
            }
        }
        out
    }

    /// A fill of the theme by its number.
    pub fn styled(&self, number: usize, color: Option<Color>) -> Option<Fill> {
        let node = match number {
            0 | 1000 => return Some(Fill::None),
            1001.. => self.theme.backgrounds.get(number - 1001),
            _ => self.theme.fills.get(number - 1),
        };
        match node {
            Some(n) => self.one_fill(n, color, None),
            None => color.map(Fill::Color),
        }
    }
}

/// The geometry that comes first and its name and values.
pub fn named_geometry<'a>(props: &[&'a Node]) -> Option<(&'a str, Adjust)> {
    let node = props.iter().find_map(|p| p.child("prstGeom"))?;
    Some((node.attr("prst")?, geometry::adjust(node)))
}

fn outlines(props: &[&Node], w: f32, h: f32) -> Vec<Part> {
    for p in props {
        if let Some(node) = p.child("custGeom") {
            return geometry::custom(node, w, h);
        }
        if let Some((name, adjust)) = named_geometry(&[p]) {
            return geometry::preset(name, w, h, &adjust);
        }
    }
    geometry::preset("rect", w, h, &Adjust::new())
}

/// Fills a path that lies in a rectangle at the corner.
/// More small pictures than this are not drawn side by side.
const MOST_TILES: f32 = 3000.0;

pub fn paint(fill: &Fill, path: &Rc<Path>, w: f32, h: f32) -> Vec<Op> {
    match fill {
        Fill::None => Vec::new(),
        Fill::Color(c) => vec![Op::Fill(path.clone(), Paint::Color(*c))],
        Fill::Gradient { stops, way } => flow(stops, *way, path, w, h),
        Fill::Picture { picture, tile: Some((tw, th)), alpha, .. } if *tw >= 1.0 && *th >= 1.0 && w / tw * (h / th) < MOST_TILES => {
            let mut ops = Vec::new();
            for y in 0..(h / th).ceil() as usize {
                for x in 0..(w / tw).ceil() as usize {
                    let place = [x as f32 * tw, y as f32 * th, *tw, *th];
                    ops.push(Op::Picture(Rc::new(Shown { picture: *picture, place, cut: [0.0; 4], alpha: *alpha })));
                }
            }
            vec![Op::Group(Matrix::ONE, Some(path.clone()), ops.into())]
        }
        Fill::Picture { picture, cut, inset, alpha, .. } => {
            let place = [inset[0] * w, inset[1] * h, w * (1.0 - inset[0] - inset[2]), h * (1.0 - inset[1] - inset[3])];
            let shown = Op::Picture(Rc::new(Shown { picture: *picture, place, cut: *cut, alpha: *alpha }));
            let plain = **path == Path::rect(0.0, 0.0, w, h) && *inset == [0.0; 4];
            if plain { vec![shown] } else { vec![Op::Group(Matrix::ONE, Some(path.clone()), [shown].into())] }
        }
    }
}

/// Fills a shape with a gradient.
fn flow(stops: &[(f32, Color)], way: Way, path: &Rc<Path>, w: f32, h: f32) -> Vec<Op> {
    let fill = |path: &Rc<Path>, line: [f32; 4], radius: Option<f32>| {
        Op::Fill(path.clone(), Paint::Gradient(Rc::new(Gradient { stops: stops.to_vec(), line, radius })))
    };
    let (first, last) = (stops[0].1, stops[stops.len() - 1].1);
    let opaque = stops.iter().all(|s| s.1[3] == 255);
    match way {
        Way::Line(angle, scaled) => {
            let (s, c) = angle.to_radians().sin_cos();
            let (x, y) = if scaled { (c / w.max(0.01), s / h.max(0.01)) } else { (c, s) };
            let all = ((x * w).abs() + (y * h).abs()).max(1e-6);
            // Half of the way, which goes through the middle of the shape.
            let half = all / (x * x + y * y) / 2.0;
            vec![fill(path, [w / 2.0 - x * half, h / 2.0 - y * half, w / 2.0 + x * half, h / 2.0 + y * half], None)]
        }
        Way::Circle([l, t, r, b]) => {
            let (x, y) = ((l + r) / 2.0 * w, (t + b) / 2.0 * h);
            let radius = w.hypot(h) / 2.0;
            let gradient = fill(path, [x, y, w / 2.0, h / 2.0], Some(radius));
            // Seen from outside of the circle there are places it does not reach.
            let outside = (x - w / 2.0).hypot(y - h / 2.0) > radius * 0.99;
            match outside && opaque {
                true => vec![Op::Fill(path.clone(), Paint::Color(last)), gradient],
                false => vec![gradient],
            }
        }
        Way::Frames(inner) => {
            let [l, t, r, b] = inner.map(|v| v.clamp(0.0, 1.0));
            let (l, t, r, b) = (l * w, t * h, r * w, b * h);
            let mut ops = Vec::new();
            if opaque {
                ops.push(Op::Fill(path.clone(), Paint::Color(first)));
            }
            let mut side = |corners: [(f32, f32); 4], line: [f32; 4]| {
                if line[..2] != line[2..] {
                    let mut shape = Path::lines(&corners);
                    shape.0.push(Step::Close);
                    ops.push(fill(&Rc::new(shape), line, None));
                }
            };
            // What is above and below goes from edge to edge, so there are no
            // gaps at the corners when the other two are laid over it.
            side([(0.0, 0.0), (w, 0.0), (w, t), (0.0, t)], [0.0, t, 0.0, 0.0]);
            side([(0.0, b), (w, b), (w, h), (0.0, h)], [0.0, b, 0.0, h]);
            side([(0.0, 0.0), (l, t), (l, b), (0.0, h)], [l, 0.0, 0.0, 0.0]);
            side([(w, 0.0), (r, t), (r, b), (w, h)], [r, 0.0, w, 0.0]);
            vec![Op::Group(Matrix::ONE, Some(path.clone()), ops.into())]
        }
    }
}

/// The first points of a path from its beginning or from its end.
fn tip(path: &Path, end: bool) -> Option<((f32, f32), (f32, f32))> {
    let mut points: Vec<(f32, f32)> = Vec::new();
    for s in &path.0 {
        match s {
            Step::Move(x, y) | Step::Line(x, y) => points.push((*x, *y)),
            Step::Curve(c) => points.extend([(c[0], c[1]), (c[2], c[3]), (c[4], c[5])]),
            Step::Close => return None,
        }
    }
    if end {
        points.reverse();
    }
    let first = *points.first()?;
    let next = points.iter().find(|p| (p.0 - first.0).hypot(p.1 - first.1) > 0.01)?;
    Some((first, *next))
}

pub fn draw_line(line: &Outline, path: &Rc<Path>) -> Vec<Op> {
    let mut ops = Vec::new();
    let mut path = path.clone();
    for (end, arrow) in line.ends.iter().enumerate() {
        let Some((kind, long, wide)) = arrow else { continue };
        let Some((p, q)) = tip(&path, end == 1) else { continue };
        let unit = line.width.max(1.5);
        let (long, half) = (long * unit, wide * unit / 2.0);
        let distance = (q.0 - p.0).hypot(q.1 - p.1);
        let (dx, dy) = ((q.0 - p.0) / distance, (q.1 - p.1) / distance);
        // Along the line and across it, from the tip.
        let at = |a: f32, b: f32| (p.0 + dx * a - dy * b, p.1 + dy * a + dx * b);
        let fill = |path: Path| Op::Fill(Rc::new(path), Paint::Color(line.color));
        let back = match kind.as_str() {
            "arrow" => {
                ops.push(Op::Stroke(Rc::new(Path::lines(&[at(long, half), p, at(long, -half)])), line.color, line.width, [].into()));
                0.0
            }
            "oval" => {
                ops.push(fill(Path::ellipse(p.0 - half, p.1 - half, half * 2.0, half * 2.0)));
                0.0
            }
            "diamond" => {
                ops.push(fill(Path::polygon(&[at(-half, 0.0), at(0.0, half), at(half, 0.0), at(0.0, -half)])));
                0.0
            }
            "stealth" => {
                ops.push(fill(Path::polygon(&[p, at(long, half), at(long * 0.6, 0.0), at(long, -half)])));
                long * 0.6
            }
            _ => {
                ops.push(fill(Path::polygon(&[p, at(long, half), at(long, -half)])));
                long * 0.9
            }
        };
        // The line itself must not be seen beside the tip.
        if back > 0.0 && back < distance {
            let mut short = (*path).clone();
            let place = if end == 0 { short.0.first_mut() } else { short.0.last_mut() };
            let to = at(back, 0.0);
            match place {
                Some(Step::Move(x, y) | Step::Line(x, y)) => (*x, *y) = to,
                Some(Step::Curve(c)) => (c[4], c[5]) = to,
                _ => {}
            }
            path = Rc::new(short);
        }
    }
    ops.insert(0, Op::Stroke(path, line.color, line.width, line.dashes.as_slice().into()));
    ops
}

/// The part of a file that knows more about its shapes than is written in them.
pub trait Host {
    fn art(&self) -> Art<'_>;

    fn place(&self, shape: &Node) -> Option<Place> {
        let xfrm = shape.child("xfrm").or_else(|| shape.child("spPr")?.child("xfrm"));
        xfrm.and_then(Place::read)
    }

    /// The properties of a shape, then those it inherits.
    fn props<'n>(&'n self, shape: &'n Node) -> Vec<&'n Node> {
        shape.child("spPr").into_iter().collect()
    }

    /// The text of a shape of this size.
    fn text(&self, shape: &Node, w: f32, h: f32) -> Vec<Op>;

    /// A table, a chart or the like of this size.
    fn frame(&self, frame: &Node, w: f32, h: f32) -> Vec<Op>;
}

fn is_hidden(shape: &Node) -> bool {
    // The properties have different names in different shapes.
    let names = shape.children.iter().find_map(|c| c.child("cNvPr").or(Some(c).filter(|c| c.is("cNvPr"))));
    names.is_some_and(|n| matches!(n.attr("hidden"), Some("1" | "true")))
}

/// The choice of an `AlternateContent` that can be shown.
pub fn choice(node: &Node) -> impl Iterator<Item = &Node> {
    let known = |c: &&Node| {
        let what = c.attr("Requires").unwrap_or("");
        what.split(' ').all(|w| matches!(w, "wps" | "wpg" | "wpc" | "a14" | "p14" | "p15" | "v2" | "wp14" | "w14" | "w15"))
    };
    let one = node.all("Choice").find(known).or_else(|| node.child("Fallback")).or_else(|| node.child("Choice"));
    one.into_iter().flat_map(|n| &n.children)
}

/// Draws the shapes of a tree one over another.
pub fn tree(host: &dyn Host, nodes: &mut dyn Iterator<Item = &Node>, space: &Space, group: Option<&Fill>) -> Vec<Op> {
    let mut out = Vec::new();
    for node in nodes {
        if is_hidden(node) {
            continue;
        }
        let place = || host.place(node).map(|p| space.place(p));
        match &*node.name {
            "sp" | "wsp" | "cxnSp" => {
                let Some(place) = place() else { continue };
                let props = host.props(node);
                let shape = host.art().shape(&props, node.child("style"), place.w, place.h, group);
                if !shape.is_empty() {
                    out.push(Op::Group(place.matrix(false), None, shape.into()));
                }
                let text = host.text(node, place.w, place.h);
                if !text.is_empty() {
                    let turned = Place { turn: place.turn + if place.flip_v { 180.0 } else { 0.0 }, ..place };
                    out.push(Op::Group(turned.matrix(true), None, text.into()));
                }
            }
            "pic" => {
                let Some(place) = place() else { continue };
                let art = host.art();
                let (w, h) = (place.w, place.h);
                let props = host.props(node);
                let mut ops = Vec::new();
                let fill = node.child("blipFill");
                for part in outlines(&props, w, h) {
                    let path = Rc::new(part.path);
                    // Behind a transparent picture there may be a colour.
                    if let Some(behind) = props.iter().find_map(|p| art.fill(p, None, group)) {
                        ops.extend(paint(&behind, &path, w, h));
                    }
                    match &fill {
                        Some(f) => ops.extend(art.shown(f, &path, w, h)),
                        None => ops.extend(art.missing(w, h)),
                    }
                    let line = props.iter().find_map(|p| p.child("ln"));
                    ops.extend(art.outline(line, None).iter().flat_map(|l| draw_line(l, &path)));
                }
                out.push(Op::Group(place.matrix(false), None, ops.into()));
            }
            "grpSp" | "wgp" | "graphicGroup" => {
                let props = node.child("grpSpPr");
                let xfrm = props.and_then(|p| p.child("xfrm"));
                let own = xfrm.and_then(Place::read).map(|p| space.place(p));
                let art = host.art();
                let fill = props.and_then(|p| art.fill(p, None, group));
                let inner = own.map_or(*space, |p| Space::group(Place { turn: 0.0, ..p }, xfrm));
                let ops = tree(host, &mut node.children.iter(), &inner, fill.as_ref().or(group));
                match own.filter(|p| p.turn != 0.0) {
                    Some(p) => {
                        let turn = Matrix::turn(p.turn).around(p.x + p.w / 2.0, p.y + p.h / 2.0);
                        out.push(Op::Group(turn, None, ops.into()));
                    }
                    None => out.extend(ops),
                }
            }
            "graphicFrame" => {
                let Some(place) = place() else { continue };
                let ops = host.frame(node, place.w, place.h);
                out.push(Op::Group(place.matrix(true), None, ops.into()));
            }
            "AlternateContent" => out.extend(tree(host, &mut choice(node), space, group)),
            _ => {}
        }
    }
    out
}

fn sides(n: Option<&Node>) -> [f32; 4] {
    ["l", "t", "r", "b"].map(|s| n.and_then(|n| n.number(s)).unwrap_or(0.0) / 100_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_change() {
        for c in [[0.2, 0.4, 0.6], [1.0, 0.0, 0.0], [0.5, 0.5, 0.5], [0.9, 0.8, 0.1]] {
            let back = from_hsl(to_hsl(c));
            assert!(c.iter().zip(back).all(|(a, b)| (a - b).abs() < 1e-3), "{c:?} {back:?}");
        }
        assert_eq!(hex("#1F497D"), Some([0x1f, 0x49, 0x7d, 255]));
        assert_eq!((hex("#abc"), hex("auto"), hex("red")), (Some([0xaa, 0xbb, 0xcc, 255]), None, Some([255, 0, 0, 255])));
    }

    #[test]
    fn places_in_groups() {
        let xfrm = Node::parse(
            br#"<xfrm><off x="1270000" y="0"/><ext cx="1270000" cy="1270000"/><chOff x="0" y="0"/><chExt cx="2540000" cy="1270000"/></xfrm>"#,
        )
        .unwrap();
        let group = Place::read(&xfrm).unwrap();
        assert_eq!((group.x, group.w), (100.0, 100.0));
        let inside = Place { x: 20.0, y: 10.0, w: 40.0, h: 10.0, ..Default::default() };
        let p = Space::group(group, Some(&xfrm)).place(inside);
        assert_eq!((p.x, p.y, p.w, p.h), (110.0, 10.0, 20.0, 10.0));
        let p = Space::group(Place { flip_h: true, ..group }, Some(&xfrm)).place(inside);
        assert_eq!((p.x, p.flip_h), (170.0, true));
        // A turned shape keeps its middle.
        let (x, y) = Place { x: 10.0, y: 10.0, w: 20.0, h: 20.0, turn: 90.0, ..Default::default() }.matrix(true).apply(0.0, 0.0);
        assert!((x - 30.0).abs() < 1e-3 && (y - 10.0).abs() < 1e-3);
    }

    #[test]
    fn arrows() {
        let line = Outline { color: BLACK, width: 1.5, dashes: vec![], ends: [None, Some(("triangle".into(), 3.0, 3.0))] };
        let ops = draw_line(&line, &Rc::new(Path::lines(&[(0.0, 0.0), (100.0, 0.0)])));
        assert_eq!(ops.len(), 2);
        let Op::Stroke(path, ..) = &ops[0] else { panic!() };
        assert!(matches!(path.0[1], Step::Line(x, _) if x < 100.0 && x > 90.0));
    }
}
