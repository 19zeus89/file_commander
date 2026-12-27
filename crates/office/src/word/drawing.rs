//! Pictures, shapes and text boxes of a text document.

use super::{Around, Document};
use crate::art::{self, hex, Fill, Host, Outline, Place, Space, UNIT};
use crate::draw::{Matrix, Op, Path, Run, BLACK, WHITE};
use crate::text::{Align, Object};
use crate::xml::Node;
use std::collections::HashMap;
use std::rc::Rc;

/// How something is placed along one axis.
#[derive(Clone, Debug)]
pub struct Axis {
    /// `page`, `margin`, `column`, `paragraph` and so on.
    pub from: String,
    pub offset: Offset,
}

#[derive(Clone, Debug)]
pub enum Offset {
    Points(f32),
    Part(f32),
    /// The beginning, the middle or the end.
    Aligned(Align),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wrap {
    /// Text goes over or under it.
    None,
    /// Text goes around it.
    Around,
    /// Text goes above and below it.
    Apart,
}

/// Something that has a place of its own on the page.
#[derive(Clone)]
pub struct Anchor {
    pub ops: Rc<[Op]>,
    pub width: f32,
    pub height: f32,
    pub x: Axis,
    pub y: Axis,
    pub wrap: Wrap,
    pub behind: bool,
    /// The distance to the text at the left, the top, the right and the bottom.
    pub distance: [f32; 4],
}

pub enum Drawn {
    Inline(Object),
    Anchor(Anchor),
}

/// Shapes in a text document have text that is written like the document.
struct Shapes<'d, 'a, 'c> {
    document: &'d Document<'a>,
    around: Around<'c>,
}

impl Host for Shapes<'_, '_, '_> {
    fn art(&self) -> art::Art<'_> {
        self.document.art(self.around.links)
    }

    fn text(&self, shape: &Node, w: f32, h: f32) -> Vec<Op> {
        let Some(content) = shape.at(&["txbx", "txbxContent"]) else { return Vec::new() };
        let body = shape.child("bodyPr");
        let inset = |name: &str, usual: f32| body.and_then(|b| b.number(name)).map_or(usual, |v| v / UNIT);
        let sides = [inset("lIns", 7.2), inset("tIns", 3.6), inset("rIns", 7.2), inset("bIns", 3.6)];
        let props = self.props(shape);
        let area = art::named_geometry(&props).map_or([0.0, 0.0, w, h], |(n, a)| crate::geometry::text_area(n, w, h, &a));
        let turned = match body.and_then(|b| b.attr("vert")) {
            Some("vert270") => -90.0,
            Some("vert" | "eaVert") => 90.0,
            _ => 0.0,
        };
        let anchor = match body.and_then(|b| b.attr("anchor")) {
            Some("ctr") => Align::Center,
            Some("b") => Align::Right,
            _ => Align::Left,
        };
        // Text may have the colour of the style of the shape.
        let color = shape.at(&["style", "fontRef"]).and_then(|r| self.art().color(r, None));
        let run = color.map(|c| {
            let color = format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2]);
            Node::parent("rPr", Node::with("color", "val", &color))
        });
        let run: Vec<&Node> = run.iter().collect();
        self.document.boxed(content, &Around { run: &run, ..self.around }, area, sides, anchor, turned)
    }

    fn frame(&self, frame: &Node, w: f32, h: f32) -> Vec<Op> {
        crate::chart::frame(&self.art(), frame, w, h)
    }
}

/// The parts of a `style` attribute.
fn css(style: &str) -> HashMap<&str, &str> {
    style.split(';').filter_map(|p| p.split_once(':')).map(|(k, v)| (k.trim(), v.trim())).collect()
}

/// A length with its unit in points.
fn length(text: &str) -> Option<f32> {
    let at = text.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(text.len());
    let value: f32 = text[..at].trim().parse().ok()?;
    Some(match &text[at..] {
        "in" => value * 72.0,
        "cm" => value * 72.0 / 2.54,
        "mm" => value * 72.0 / 25.4,
        "px" => value * 0.75,
        "" if value != 0.0 => value / UNIT,
        _ => value,
    })
}

impl Document<'_> {
    /// Text inside of a shape at the corner.
    fn boxed(&self, content: &Node, around: &Around, area: [f32; 4], sides: [f32; 4], anchor: Align, turn: f32) -> Vec<Op> {
        let (mut w, mut h) = (area[2] - area[0], area[3] - area[1]);
        if turn != 0.0 {
            (w, h) = (h, w);
        }
        let width = (w - sides[0] - sides[2]).max(4.0);
        let around = Around { width, depth: around.depth + 1, paragraph: &[], ..*around };
        let blocks = self.blocks(&mut content.children.iter(), &around);
        let (ops, height) = self.stack(&blocks, width);
        if ops.is_empty() {
            return ops;
        }
        let free = h - sides[1] - sides[3] - height;
        let y = sides[1] + match anchor {
            Align::Center => free / 2.0,
            Align::Right => free,
            _ => 0.0,
        }
        .max(0.0);
        let mut m = Matrix::shift(sides[0] - w / 2.0, y - h / 2.0).then(Matrix::turn(turn));
        m = m.then(Matrix::shift((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0));
        vec![Op::Group(m, None, ops.into())]
    }

    /// Reads what a `drawing`, a `pict` or an `object` shows.
    pub(super) fn drawing(&self, node: &Node, around: &Around) -> Vec<Drawn> {
        if around.depth > super::DEEPEST {
            return Vec::new();
        }
        if !node.is("drawing") {
            return self.old_drawing(node, around);
        }
        let mut out = Vec::new();
        for place in &node.children {
            let (Some(size), inline) = (place.child("extent"), place.is("inline")) else { continue };
            let side = |name| size.number(name).map_or(0.0, |v| (v / UNIT).clamp(0.0, 10_000.0));
            let (w, h) = (side("cx"), side("cy"));
            let hidden = place.child("docPr").is_some_and(|p| matches!(p.attr("hidden"), Some("1" | "true")));
            let Some(data) = place.at(&["graphic", "graphicData"]).filter(|_| !hidden) else { continue };
            let ops = self.graphic(data, around, w, h);
            let distance = ["distL", "distT", "distR", "distB"].map(|n| place.number(n).unwrap_or(0.0) / UNIT);
            if inline {
                out.push(Drawn::Inline(Object { width: w, height: h, depth: 0.0, ops: ops.into() }));
                continue;
            }
            let wrap = place.children.iter().find_map(|c| match &*c.name {
                "wrapNone" => Some(Wrap::None),
                "wrapSquare" | "wrapTight" | "wrapThrough" => Some(Wrap::Around),
                "wrapTopAndBottom" => Some(Wrap::Apart),
                _ => None,
            });
            let axis = |name: &str, usual: &str| {
                // Newer files may tell a part of the page in an alternative.
                let node = place.children.iter().find_map(|c| match c.is("AlternateContent") {
                    true => art::choice(c).find(|c| c.is(name)),
                    false => Some(c).filter(|c| c.is(name)),
                });
                let from = node.and_then(|n| n.attr("relativeFrom")).unwrap_or(usual).to_string();
                let text = |n: &str| node.and_then(|p| p.child(n)).map(|n| n.text.trim().to_string());
                let offset = match (text("align"), text("posOffset"), text("pctPosHOffset").or(text("pctPosVOffset"))) {
                    (Some(a), ..) => Offset::Aligned(match a.as_str() {
                        "center" => Align::Center,
                        "right" | "bottom" | "outside" => Align::Right,
                        _ => Align::Left,
                    }),
                    (_, Some(p), _) => Offset::Points(p.parse::<f32>().unwrap_or(0.0) / UNIT),
                    (_, _, Some(p)) => Offset::Part(p.parse::<f32>().unwrap_or(0.0) / 100_000.0),
                    _ => Offset::Points(0.0),
                };
                Axis { from, offset }
            };
            out.push(Drawn::Anchor(Anchor {
                ops: ops.into(),
                width: w,
                height: h,
                x: axis("positionH", "column"),
                y: axis("positionV", "paragraph"),
                wrap: wrap.unwrap_or(Wrap::None),
                behind: matches!(place.attr("behindDoc"), Some("1" | "true")),
                distance,
            }));
        }
        out
    }

    fn graphic(&self, data: &Node, around: &Around, w: f32, h: f32) -> Vec<Op> {
        let host = Shapes { document: self, around: Around { depth: around.depth + 1, ..*around } };
        let Some(shape) = data.children.first() else { return Vec::new() };
        let own = shape.child("spPr").or(shape.child("grpSpPr")).and_then(|p| p.child("xfrm")).and_then(Place::read);
        let space = match own {
            // The place in the text is the one of the frame around it.
            Some(p) => Space::group(Place { w: p.w, h: p.h, ..Default::default() }, None).shifted(p.x, p.y),
            None => Space::PAGE,
        };
        match &*shape.name {
            "wpc" => art::tree(&host, &mut shape.children.iter(), &Space::PAGE, None),
            "chart" | "relIds" => host.frame(data, w, h),
            "pic" | "wsp" | "wgp" | "sp" | "grpSp" => art::tree(&host, &mut data.children.iter(), &space, None),
            _ => host.frame(data, w, h),
        }
    }

    /// Drawings of the time before Word 2007.
    fn old_drawing(&self, node: &Node, around: &Around) -> Vec<Drawn> {
        let mut types = HashMap::new();
        for t in node.all("shapetype") {
            types.insert(t.attr("id").unwrap_or(""), t);
        }
        let mut out = Vec::new();
        for shape in &node.children {
            if !matches!(&*shape.name, "shape" | "rect" | "roundrect" | "oval" | "line" | "group" | "polyline") {
                continue;
            }
            let style = css(shape.attr("style").unwrap_or(""));
            let get = |name: &str| style.get(name).copied().and_then(length);
            if style.get("visibility") == Some(&"hidden") {
                continue;
            }
            if matches!(shape.attr("hr"), Some("t" | "true")) {
                // A line over the whole width.
                let thick = get("height").unwrap_or(1.5).clamp(0.5, 20.0);
                let wide = get("width").filter(|w| *w > 0.0).unwrap_or(around.width).min(around.width);
                let color = shape.attr("fillcolor").and_then(hex).unwrap_or([0xa0, 0xa0, 0xa0, 255]);
                out.push(Drawn::Inline(Object { width: wide, height: thick, depth: 0.0, ops: [Op::rect(0.0, 0.0, wide, thick, color)].into() }));
                continue;
            }
            let (mut w, mut h) = (get("width").unwrap_or(0.0), get("height").unwrap_or(0.0));
            let mut ops;
            let mut corner = (get("margin-left").or(get("left")).unwrap_or(0.0), get("margin-top").or(get("top")).unwrap_or(0.0));
            if shape.is("line") {
                let point = |n: &str| {
                    let (x, y) = shape.attr(n)?.split_once(',')?;
                    Some((length(x)?, length(y)?))
                };
                let (a, b) = (point("from").unwrap_or_default(), point("to").unwrap_or_default());
                (w, h) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
                let (x, y) = (a.0.min(b.0), a.1.min(b.1));
                corner = (corner.0 + x, corner.1 + y);
                let line = Path::lines(&[(a.0 - x, a.1 - y), (b.0 - x, b.1 - y)]);
                ops = old_outline(shape).iter().flat_map(|o| art::draw_line(o, &Rc::new(line.clone()))).collect();
            } else {
                ops = self.old_shape(shape, &types, around, w, h);
            }
            if let Some(turn) = style.get("rotation").and_then(|t| t.trim_end_matches("fd").parse::<f32>().ok()) {
                let turn = if style["rotation"].ends_with("fd") { turn / 65536.0 } else { turn };
                ops = vec![Op::Group(Matrix::turn(turn).around(w / 2.0, h / 2.0), None, ops.into())];
            }
            if style.get("position") != Some(&"absolute") {
                out.push(Drawn::Inline(Object { width: w, height: h, depth: 0.0, ops: ops.into() }));
                continue;
            }
            let axis = |name: &str, usual: &str, at: f32| {
                let aligned = style.get(name).and_then(|v| match *v {
                    "left" | "top" | "inside" => Some(Align::Left),
                    "center" => Some(Align::Center),
                    "right" | "bottom" | "outside" => Some(Align::Right),
                    _ => None,
                });
                let from = style.get(format!("{name}-relative").as_str()).copied().unwrap_or(usual);
                let from = if from == "text" { usual } else { from };
                Axis { from: from.into(), offset: aligned.map_or(Offset::Points(at), Offset::Aligned) }
            };
            let wrap = match shape.child("wrap").and_then(|w| w.attr("type")) {
                Some("square" | "tight" | "through") => Wrap::Around,
                Some("topAndBottom") => Wrap::Apart,
                _ => Wrap::None,
            };
            let distance = [("left", 9.0), ("top", 0.0), ("right", 9.0), ("bottom", 0.0)]
                .map(|(side, usual)| get(&format!("mso-wrap-distance-{side}")).unwrap_or(usual));
            out.push(Drawn::Anchor(Anchor {
                ops: ops.into(),
                width: w,
                height: h,
                x: axis("mso-position-horizontal", "column", corner.0),
                y: axis("mso-position-vertical", "paragraph", corner.1),
                wrap,
                behind: style.get("z-index").is_some_and(|z| z.starts_with('-')),
                distance,
            }));
        }
        out
    }

    fn old_shape(&self, shape: &Node, types: &HashMap<&str, &Node>, around: &Around, w: f32, h: f32) -> Vec<Op> {
        let mut ops = Vec::new();
        if shape.is("group") {
            let pair = |name: &str, usual: (f32, f32)| {
                let read = |t: &str| {
                    let (x, y) = t.split_once(',')?;
                    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
                };
                shape.attr(name).and_then(read).unwrap_or(usual)
            };
            let (from, size) = (pair("coordorigin", (0.0, 0.0)), pair("coordsize", (1000.0, 1000.0)));
            let (sx, sy) = (w / size.0.max(1.0), h / size.1.max(1.0));
            for child in &shape.children {
                let style = css(child.attr("style").unwrap_or(""));
                // Inside of a group there are no units.
                let get = |name: &str| style.get(name).and_then(|v| v.trim_end_matches("pt").parse::<f32>().ok());
                let (Some(cw), Some(ch)) = (get("width"), get("height")) else { continue };
                let (x, y) = (get("left").unwrap_or(0.0) - from.0, get("top").unwrap_or(0.0) - from.1);
                let inner = self.old_shape(child, types, around, cw * sx, ch * sy);
                ops.push(Op::moved(x * sx, y * sy, inner));
            }
            return ops;
        }
        let kind = shape.attr("type").unwrap_or("").trim_start_matches('#');
        let base = types.get(kind);
        let path = Rc::new(match &*shape.name {
            "oval" => Path::ellipse(0.0, 0.0, w, h),
            "roundrect" => Path::rounded(0.0, 0.0, w, h, [w.min(h) * 0.2; 4]),
            _ => Path::rect(0.0, 0.0, w, h),
        });
        let art = self.art(around.links);
        let off = |name: &str| {
            let value = shape.attr(name).or(base.and_then(|b| b.attr(name)));
            matches!(value, Some("f" | "false"))
        };
        let picture = shape.child("imagedata");
        if let Some(text) = shape.child("textpath").and_then(|t| t.attr("string")) {
            return self.word_art(shape, text, w, h);
        }
        // Pictures and unknown figures have neither a colour nor a frame.
        let plain = picture.is_none() && (!shape.is("shape") || kind.ends_with("t202") || shape.attr("fillcolor").is_some());
        if plain && !off("filled") {
            let color = shape.attr("fillcolor").and_then(|c| hex(c.split(' ').next()?)).unwrap_or(WHITE);
            ops.extend(art::paint(&Fill::Color(color), &path, w, h));
        }
        if let Some(data) = picture {
            let link = data.link("id").or(data.link("pict")).and_then(|id| around.links.get(id));
            let cut = ["cropleft", "croptop", "cropright", "cropbottom"].map(|n| {
                let v = data.attr(n).unwrap_or("0");
                v.strip_suffix('f').and_then(|v| v.parse::<f32>().ok()).map_or(v.parse().unwrap_or(0.0), |v| v / 65536.0)
            });
            match link.and_then(|l| art.package.picture(&l.target)) {
                Some(picture) => {
                    let fill = Fill::Picture { picture, cut, inset: [0.0; 4], tile: None, alpha: 255 };
                    ops.extend(art::paint(&fill, &path, w, h));
                }
                None => ops.extend(art.vector(link.map_or("", |l| &l.target), &path, cut, w, h)),
            }
        }
        if plain && !off("stroked") {
            ops.extend(old_outline(shape).iter().flat_map(|o| art::draw_line(o, &path)));
        }
        if let Some(content) = shape.child("textbox").and_then(|t| t.child("txbxContent")) {
            let inset = shape.child("textbox").and_then(|t| t.attr("inset")).unwrap_or("");
            let mut sides = [7.2, 3.6, 7.2, 3.6];
            for (side, text) in sides.iter_mut().zip(inset.split(',')) {
                *side = length(text.trim()).unwrap_or(*side);
            }
            let middle = shape.attr("style").unwrap_or("").contains("v-text-anchor:middle");
            let anchor = if middle { Align::Center } else { Align::Left };
            ops.extend(self.boxed(content, around, [0.0, 0.0, w, h], sides, anchor, 0.0));
        }
        ops
    }

    /// Letters that fill a rectangle, as in watermarks.
    fn word_art(&self, shape: &Node, text: &str, w: f32, h: f32) -> Vec<Op> {
        let style = shape.child("textpath").and_then(|t| t.attr("style")).unwrap_or("");
        let style = css(style);
        let font = style.get("font-family").map_or("Arial", |f| f.trim_matches(['"', '\'']));
        let bold = style.get("font-weight") == Some(&"bold");
        let Some(face) = self.fonts.face(font, bold, false) else { return Vec::new() };
        let mut color = shape.attr("fillcolor").and_then(|c| hex(c.split(' ').next()?)).unwrap_or(BLACK);
        let opacity = shape.child("fill").and_then(|f| f.attr("opacity")).unwrap_or("1");
        let opacity = opacity.strip_suffix('f').and_then(|v| v.parse::<f32>().ok()).map_or(opacity.parse().unwrap_or(1.0), |v| v / 65536.0);
        color[3] = (opacity.clamp(0.0, 1.0) * 255.0) as u8;
        let parts = self.fonts.letters(&face, text, bold, false);
        let long: f32 = parts.iter().flat_map(|p| &p.1).map(|l| l.width).sum();
        if long <= 0.0 {
            return Vec::new();
        }
        let size = 100.0;
        let mut x = 0.0;
        let mut ops = Vec::new();
        for (face, letters) in parts {
            let wide: f32 = letters.iter().map(|l| l.width).sum();
            let run = Run { face: face.clone(), size, color, letters, spread: 0.0, stretch: 0.0 };
            ops.push(Op::Text(x, size * 0.75, Rc::new(run)));
            x += wide * size;
        }
        // The capital letters are as high as the rectangle.
        vec![Op::Group(Matrix::scale(w / (long * size), h / (size * 0.8)), None, ops.into())]
    }
}

fn old_outline(shape: &Node) -> Option<Outline> {
    if matches!(shape.attr("stroked"), Some("f" | "false")) {
        return None;
    }
    let color = shape.attr("strokecolor").and_then(|c| hex(c.split(' ').next()?)).unwrap_or(BLACK);
    let width = shape.attr("strokeweight").and_then(length).unwrap_or(0.75).max(0.25);
    let kind = shape.child("stroke").and_then(|s| s.attr("dashstyle")).unwrap_or("solid");
    Some(Outline::new(color, width, kind))
}
