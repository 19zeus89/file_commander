//! Formulas. Every part becomes a box that stands on the line of the text.

use crate::draw::{Color, Matrix, Op, Path, Run};
use crate::fonts::Fonts;
use crate::text::Object;
use crate::xml::Node;
use std::rc::Rc;

/// The middle of the signs, where the line of a fraction is, in sizes of the
/// letters.
const AXIS: f32 = 0.25;
const SMALLER: f32 = 0.7;
/// Broken formulas may be endless.
const DEEPEST: usize = 40;

#[derive(Default)]
struct Part {
    ops: Vec<Op>,
    width: f32,
    above: f32,
    below: f32,
}

impl Part {
    /// Puts another part into this one; `y` is where its line is, down.
    fn put(&mut self, x: f32, y: f32, other: Part) {
        self.above = self.above.max(other.above - y);
        self.below = self.below.max(other.below + y);
        self.width = self.width.max(x + other.width);
        if !other.ops.is_empty() {
            self.ops.push(Op::moved(x, y, other.ops));
        }
    }

    fn add(&mut self, other: Part) {
        self.put(self.width, 0.0, other);
    }
}

pub struct Math<'f> {
    pub fonts: &'f Fonts,
    pub color: Color,
    /// The formula has a line of its own and more space.
    pub display: bool,
}

/// Signs with some space around them.
fn is_operator(c: char) -> bool {
    matches!(c, '=' | '+' | '−' | '<' | '>' | '±' | '∓' | '×' | '÷' | '·' | '∙' | '⋅' | '∗' | '→' | '←' | '↔' | '⇒' | '⇔' | '∈' | '∉' | '∪' | '∩' | '⊂' | '⊆' | '∧' | '∨')
        || ('\u{2248}'..='\u{226b}').contains(&c)
}

fn text_of(node: &Node) -> String {
    node.all("t").map(|t| t.text.as_str()).collect::<String>().replace('-', "−")
}

/// Whether letters have to stand upright.
fn is_upright(run: &Node) -> bool {
    let props = run.children.iter().filter(|c| c.is("rPr"));
    props.into_iter().any(|p| p.val("sty").is_some_and(|s| s == "p" || s == "b") || p.child("nor").is_some())
}

/// The text of a run in parts: slanted letters, other signs and spaces.
pub fn split(run: &Node) -> Vec<(String, bool)> {
    let upright = is_upright(run);
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut before = None;
    for c in text_of(run).chars() {
        let slanted = c.is_alphabetic() && !upright;
        // A sign before a number belongs to it.
        let own = matches!(c, '+' | '−' | '±' | '∓') && before.is_none_or(|b| is_operator(b) || matches!(b, '(' | '[' | '{' | ',' | ';'));
        let text = if is_operator(c) && !own { format!(" {c} ") } else { c.to_string() };
        before = Some(c).filter(|c| *c != ' ').or(before);
        match out.last_mut() {
            Some((t, s)) if *s == slanted => *t += &text,
            _ => out.push((text, slanted)),
        }
    }
    out
}

impl Math<'_> {
    /// The object for one part of a formula.
    pub fn object(&self, node: &Node, size: f32) -> Object {
        let part = self.part(node, size, 0);
        // Its corner is above the line it stands on.
        Object { width: part.width, height: part.above, depth: part.below, ops: [Op::moved(0.0, part.above, part.ops)].into() }
    }

    fn write(&self, text: &str, size: f32, slanted: bool) -> Part {
        let mut out = Part::default();
        let Some(face) = self.fonts.face("Cambria", false, slanted) else { return out };
        for (face, letters) in self.fonts.letters(&face, text, false, slanted) {
            let width = letters.iter().map(|l| l.width).sum::<f32>() * size;
            let run = Run { face, size, color: self.color, letters, spread: 0.0, stretch: 0.0 };
            out.ops.push(Op::Text(out.width, 0.0, Rc::new(run)));
            out.width += width;
        }
        (out.above, out.below) = (size * 0.75, size * 0.22);
        out
    }

    fn all<'n>(&self, nodes: impl IntoIterator<Item = &'n Node>, size: f32, depth: usize) -> Part {
        let mut out = Part { above: size * 0.5, ..Default::default() };
        nodes.into_iter().for_each(|n| out.add(self.part(n, size, depth + 1)));
        out
    }

    fn child(&self, node: &Node, name: &str, size: f32, depth: usize) -> Part {
        self.all(node.child(name).map_or(&[][..], |n| &n.children), size, depth)
    }

    fn bar(&self, x: f32, y: f32, width: f32, thick: f32) -> Op {
        Op::rect(x, y - thick / 2.0, width, thick, self.color)
    }

    /// A bracket or another sign as high as what it stands around.
    fn tall(&self, sign: &str, size: f32, above: f32, below: f32) -> Part {
        let mut part = self.write(sign, size, false);
        let need = (above + below) / size;
        if need <= 1.15 || part.ops.is_empty() {
            return part;
        }
        // The signs of the font are about as high as its letters.
        let scale = need / 0.97;
        let y = below - size * scale * 0.2;
        let ops = std::mem::take(&mut part.ops);
        Part { ops: vec![Op::Group(Matrix::scale(1.0, scale).then(Matrix::shift(0.0, y)), None, ops.into())], width: part.width, above, below }
    }

    fn scripts(&self, base: Part, sub: Option<Part>, sup: Option<Part>, size: f32) -> Part {
        let (above, below, x) = (base.above, base.below, base.width);
        let mut out = base;
        let small = size * SMALLER;
        if let Some(sup) = sup {
            let y = (above - small * 0.45).max(size * 0.36);
            out.put(x + size * 0.04, -y, sup);
        }
        if let Some(sub) = sub {
            let y = (below - small * 0.1).max(size * 0.16);
            out.put(x + size * 0.02, y, sub);
        }
        out
    }

    /// Something in the middle of a line above or below another part.
    fn limits(&self, base: Part, under: Option<Part>, over: Option<Part>, size: f32) -> Part {
        let width = [Some(&base), under.as_ref(), over.as_ref()].into_iter().flatten().map(|p| p.width).fold(0.0, f32::max);
        let (above, below) = (base.above, base.below);
        let mut out = Part::default();
        out.put((width - base.width) / 2.0, 0.0, base);
        if let Some(p) = over {
            out.put((width - p.width) / 2.0, -(above + p.below + size * 0.06), p);
        }
        if let Some(p) = under {
            out.put((width - p.width) / 2.0, below + p.above + size * 0.06, p);
        }
        out.width = width;
        out
    }

    fn rows(&self, rows: Vec<Vec<Part>>, size: f32, centered: bool) -> Part {
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        let widths: Vec<f32> = (0..columns).map(|c| rows.iter().filter_map(|r| r.get(c)).map(|p| p.width).fold(0.0, f32::max)).collect();
        let height = |r: &Vec<Part>| r.iter().fold((size * 0.6, size * 0.2), |h, p| (p.above.max(h.0), p.below.max(h.1)));
        let gap = size * 0.25;
        let whole: f32 = rows.iter().map(|r| height(r).0 + height(r).1 + gap).sum::<f32>() - gap;
        let mut y = -whole / 2.0 - size * AXIS;
        let mut out = Part::default();
        for row in rows {
            let (above, below) = height(&row);
            let mut x = 0.0;
            for (c, part) in row.into_iter().enumerate() {
                let free = widths[c] - part.width;
                out.put(x + if centered { free / 2.0 } else { 0.0 }, y + above, part);
                x += widths[c] + size * 0.8;
            }
            y += above + below + gap;
        }
        out.width = widths.iter().sum::<f32>() + size * 0.8 * columns.saturating_sub(1) as f32;
        out
    }

    fn part(&self, node: &Node, size: f32, depth: usize) -> Part {
        if depth > DEEPEST {
            return Part::default();
        }
        let small = size * SMALLER;
        let child = |name: &str, size: f32| self.child(node, name, size, depth);
        let props = node.children.iter().find(|c| c.name.ends_with("Pr"));
        let sign = |name: &str, usual: &str| match props.and_then(|p| p.child(name)) {
            Some(n) => n.attr("val").unwrap_or("").to_string(),
            None => usual.to_string(),
        };
        let is = |name: &str| props.and_then(|p| p.flag(name)) == Some(true);
        match &*node.name {
            "r" => {
                let mut out = Part::default();
                split(node).iter().for_each(|(text, slanted)| out.add(self.write(text, size, *slanted)));
                out
            }
            "f" => {
                let kind = sign("type", "bar");
                if kind == "lin" || kind == "skw" {
                    let mut out = child("num", size);
                    out.add(self.write("/", size, false));
                    out.add(child("den", size));
                    return out;
                }
                let own = if self.display && depth < 3 { size } else { small };
                let (num, den) = (child("num", own), child("den", own));
                let width = num.width.max(den.width) + size * 0.2;
                let (axis, gap) = (-size * AXIS, size * 0.12);
                let mut out = Part::default();
                out.put((width - num.width) / 2.0, axis - gap - num.below, num);
                out.put((width - den.width) / 2.0, axis + gap + den.above, den);
                if kind != "noBar" {
                    out.ops.push(self.bar(0.0, axis, width, size * 0.05));
                }
                out.width = width + size * 0.06;
                out
            }
            "sSup" => self.scripts(child("e", size), None, Some(child("sup", small)), size),
            "sSub" => self.scripts(child("e", size), Some(child("sub", small)), None, size),
            "sSubSup" => self.scripts(child("e", size), Some(child("sub", small)), Some(child("sup", small)), size),
            "sPre" => {
                let mut out = self.scripts(Part::default(), Some(child("sub", small)), Some(child("sup", small)), size);
                out.add(child("e", size));
                out
            }
            "limLow" => self.limits(child("e", size), Some(child("lim", small)), None, size),
            "limUpp" => self.limits(child("e", size), None, Some(child("lim", small)), size),
            "nary" => {
                let text = sign("chr", "∫");
                let large = if self.display { 1.5 } else { 1.2 } * size;
                let mut mark = self.write(&text, large, false);
                mark.ops = vec![Op::moved(0.0, (large - size) * 0.3, mark.ops)];
                let usual = if text.starts_with(['∫', '∬', '∭', '∮']) || !self.display { "subSup" } else { "undOvr" };
                let sub = (!is("subHide")).then(|| child("sub", small));
                let sup = (!is("supHide")).then(|| child("sup", small));
                let mut out = match sign("limLoc", usual).as_str() {
                    "undOvr" => self.limits(mark, sub, sup, size),
                    _ => self.scripts(mark, sub, sup, size),
                };
                out.width += size * 0.12;
                out.add(child("e", size));
                out
            }
            "rad" => {
                let inner = child("e", size);
                let degree = (!is("degHide")).then(|| child("deg", size * 0.55)).filter(|d| d.width > 0.0);
                let (top, bottom) = (-inner.above - size * 0.14, inner.below);
                let before = degree.as_ref().map_or(0.0, |d| (d.width - size * 0.25).max(0.0));
                let (wide, thick) = (size * 0.55, size * 0.05);
                let mut out = Part::default();
                if let Some(d) = degree {
                    out.put(0.0, bottom - (bottom - top) * 0.5 - d.below, d);
                }
                // The hook, then the long line up and the one above.
                let x = before;
                let high = bottom - top;
                let points = [
                    (x + wide * 0.05, bottom - high * 0.42),
                    (x + wide * 0.28, bottom - high * 0.5),
                    (x + wide * 0.52, bottom),
                    (x + wide, top),
                    (x + wide + inner.width + size * 0.05, top),
                ];
                out.ops.push(Op::Stroke(Rc::new(Path::lines(&points)), self.color, thick, [].into()));
                out.above = out.above.max(-top + thick);
                out.put(x + wide, 0.0, inner);
                out.width += size * 0.08;
                out
            }
            "d" => {
                let between = sign("sepChr", "|");
                let mut inner = Part::default();
                for (i, e) in node.all("e").enumerate() {
                    if i > 0 {
                        inner.add(self.write(&between, size, false));
                    }
                    inner.add(self.all(&e.children, size, depth));
                }
                let (above, below) = (inner.above, inner.below);
                let mut out = Part::default();
                for (part, text) in [(None, sign("begChr", "(")), (Some(inner), String::new()), (None, sign("endChr", ")"))] {
                    match part {
                        Some(p) => out.add(p),
                        None if !text.is_empty() => out.add(self.tall(&text, size, above, below)),
                        None => {}
                    }
                }
                out
            }
            "func" => {
                let mut out = child("fName", size);
                out.width += size * 0.17;
                out.add(child("e", size));
                out
            }
            "acc" => {
                let mark = self.write(&sign("chr", "\u{302}").replace('\u{302}', "^").replace('\u{303}', "~").replace('\u{304}', "¯").replace('\u{307}', "˙").replace('\u{308}', "¨").replace('\u{20d7}', "→"), size * 0.8, false);
                let base = child("e", size);
                let (width, up) = (base.width, base.above);
                let mut out = base;
                let ops = mark.ops;
                out.ops.push(Op::moved((width - mark.width) / 2.0, -up + size * 0.42, ops));
                out.above += size * 0.2;
                out
            }
            "bar" => {
                let mut out = child("e", size);
                let y = if sign("pos", "bot") == "top" { -out.above - size * 0.08 } else { out.below + size * 0.08 };
                out.ops.push(self.bar(0.0, y, out.width, size * 0.05));
                (out.above, out.below) = (out.above.max(-y), out.below.max(y));
                out
            }
            "groupChr" => {
                // A brace that lies on its side.
                let mut out = child("e", size);
                let top = sign("pos", "bot") == "top";
                let (y, d) = if top { (-out.above - size * 0.1, -size * 0.18) } else { (out.below + size * 0.1, size * 0.18) };
                let w = out.width;
                let points = [(0.0, y), (w * 0.04, y + d * 0.6), (w * 0.45, y + d * 0.6), (w * 0.5, y + d), (w * 0.55, y + d * 0.6), (w * 0.96, y + d * 0.6), (w, y)];
                out.ops.push(Op::Stroke(Rc::new(Path::lines(&points)), self.color, size * 0.05, [].into()));
                (out.above, out.below) = (out.above.max(-(y + d)), out.below.max(y + d));
                out
            }
            "borderBox" => {
                let inner = child("e", size);
                let pad = size * 0.15;
                let (w, above, below) = (inner.width + pad * 2.0, inner.above + pad, inner.below + pad);
                let mut out = Part::default();
                out.put(pad, 0.0, inner);
                out.ops.push(Op::Stroke(Rc::new(Path::rect(0.0, -above, w, above + below)), self.color, size * 0.05, [].into()));
                (out.width, out.above, out.below) = (w, above, below);
                out
            }
            "m" => {
                let row = |r: &Node| r.all("e").map(|e| self.all(&e.children, size, depth)).collect();
                self.rows(node.all("mr").map(row).collect(), size, true)
            }
            "eqArr" => self.rows(node.all("e").map(|e| vec![self.all(&e.children, size, depth)]).collect(), size, false),
            name if name.ends_with("Pr") => Part::default(),
            _ => self.all(&node.children, size, depth),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(xml: &str) -> Object {
        let fonts = Fonts::default();
        let math = Math { fonts: &fonts, color: [0, 0, 0, 255], display: true };
        math.object(&Node::parse(xml.as_bytes()).unwrap(), 10.0)
    }

    #[test]
    fn fractions_are_higher_than_letters() {
        let letter = object("<r><t>x</t></r>");
        let fraction = object("<f><num><r><t>x</t></r></num><den><r><t>y</t></r></den></f>");
        assert!(fraction.height > letter.height && fraction.depth > letter.depth);
        let brackets = object("<d><e><f><num><r><t>x</t></r></num><den><r><t>y</t></r></den></f></e></d>");
        assert!(brackets.width > fraction.width && (brackets.height - fraction.height).abs() < 0.01);
    }

    #[test]
    fn signs_have_space() {
        let run = Node::parse(b"<r><t>a=1-b</t></r>").unwrap();
        let parts: Vec<_> = split(&run);
        assert_eq!(parts, [("a".into(), true), (" = 1 − ".into(), false), ("b".into(), true)]);
        let run = Node::parse(b"<r><t>-1</t></r>").unwrap();
        assert_eq!(split(&run), [("−1".into(), false)]);
    }

    #[test]
    fn endless_formulas() {
        let text = "<e>".repeat(200) + &"</e>".repeat(200);
        object(&format!("<rad>{text}</rad>"));
        object("<nary/>");
        object("<m><mr/></m>");
    }
}
