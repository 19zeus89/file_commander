//! The text of shapes on slides and in diagrams.

use crate::art::{Art, Fill, UNIT};
use crate::draw::{Color, Matrix, Op, Run};
use crate::math::Math;
use crate::numbers;
use crate::text::{Align, End, Look, Piece, Rule, Shaped, Spacing, Stop};
use crate::xml::Node;
use std::rc::Rc;

pub struct Body<'b> {
    pub art: Art<'b>,
    pub body: &'b Node,
    /// Styles with levels, the weakest first.
    pub lists: Vec<&'b Node>,
    /// The properties of the text itself, the strongest first.
    pub props: Vec<&'b Node>,
    /// What the style of the shape says about the colour.
    pub color: Option<Color>,
    /// Letters of the style of a table are bold.
    pub bold: bool,
    /// The number of the slide.
    pub number: &'b str,
}

/// How the sign before a paragraph looks.
#[derive(Clone, Default)]
struct Bullet {
    text: Option<String>,
    /// The kind of numbers and the first one.
    count: Option<(String, i32)>,
    font: Option<String>,
    color: Option<Color>,
    size: Option<f32>,
}

#[derive(Clone)]
struct Style {
    look: Look,
    rule: Rule,
    before: Spacing,
    after: Spacing,
    bullet: Bullet,
}

/// A space between lines: in parts of the letters or in points.
fn spacing(node: Option<&Node>) -> Option<Spacing> {
    let node = node?;
    if let Some(p) = node.child("spcPct") {
        let text = p.attr("val")?;
        let v = text.strip_suffix('%').and_then(|t| t.parse::<f32>().ok()).map(|v| v / 100.0);
        return Some(Spacing::Times(v.or(p.number("val").map(|v| v / 100_000.0))?.clamp(0.0, 20.0)));
    }
    node.child("spcPts").and_then(|p| p.number("val")).map(|v| Spacing::Exact((v / 100.0).max(0.0)))
}

fn is_on(text: &str) -> bool {
    matches!(text, "1" | "true")
}

impl Body<'_> {
    fn apply_run(&self, look: &mut Look, rpr: &Node) {
        if let Some(v) = rpr.number("sz") {
            look.size = (v / 100.0).clamp(1.0, 4000.0);
        }
        if let Some(v) = rpr.attr("b") {
            look.bold = is_on(v);
        }
        if let Some(v) = rpr.attr("i") {
            look.italic = is_on(v);
        }
        if let Some(v) = rpr.attr("u") {
            look.underline = v != "none";
        }
        if let Some(v) = rpr.attr("strike") {
            look.strike = v != "noStrike";
        }
        if let Some(v) = rpr.attr("cap") {
            (look.caps, look.small_caps) = (v == "all", v == "small");
        }
        if let Some(v) = rpr.number("spc") {
            look.spread = v / 100.0;
        }
        if let Some(v) = rpr.number("baseline") {
            // Smaller letters above or below the line; how far, is a part of
            // their size, which is not known yet.
            look.script = if v > 0.0 { 1 } else if v < 0.0 { -1 } else { 0 };
            look.raise = v / 100_000.0;
        }
        if let Some(v) = rpr.number("kern") {
            look.kern = v / 100.0;
        }
        if let Some(effects) = rpr.child("effectLst") {
            look.shadow = effects.child("outerShdw").and_then(|s| {
                let mut color = self.art.color(s, None)?;
                let (far, turn) = (s.number("dist").unwrap_or(0.0) / UNIT, s.number("dir").unwrap_or(0.0) / 60_000.0);
                // A soft shadow is paler than one with sharp edges.
                if s.number("blurRad").unwrap_or(0.0) > 0.0 {
                    color[3] = (color[3] as f32 * 0.6) as u8;
                }
                let (down, right) = turn.to_radians().sin_cos();
                (far > 0.0).then_some((right * far, down * far, color))
            });
        }
        match self.art.fill(rpr, None, None) {
            Some(Fill::Color(c)) => look.color = c,
            Some(Fill::Gradient { stops, .. }) => look.color = stops[0].1,
            _ => {}
        }
        if let Some(c) = rpr.child("highlight").and_then(|h| self.art.color(h, None)) {
            look.shade = Some(c);
        }
        let font = ["latin", "sym"].into_iter().find_map(|n| rpr.child(n)?.attr("typeface")).filter(|f| !f.is_empty());
        if let Some(font) = font {
            look.font = self.art.theme.font(font).into();
        }
        if let Some(font) = rpr.child("cs").and_then(|c| c.attr("typeface")).filter(|f| !f.is_empty()) {
            look.other.font = Some(self.art.theme.font(font).into());
        }
    }

    fn apply(&self, style: &mut Style, ppr: &Node) {
        let rule = &mut style.rule;
        if let Some(v) = ppr.number("marL") {
            rule.left = v / UNIT;
        }
        if let Some(v) = ppr.number("marR") {
            rule.right = v / UNIT;
        }
        if let Some(v) = ppr.number("indent") {
            rule.first = v / UNIT;
        }
        if let Some(v) = ppr.number("defTabSz") {
            rule.every = v / UNIT;
        }
        if let Some(v) = ppr.attr("rtl") {
            rule.backwards = is_on(v);
        }
        if let Some(v) = ppr.attr("algn") {
            rule.align = match v {
                "ctr" => Align::Center,
                "r" => Align::Right,
                "just" | "justLow" => Align::Justify,
                "dist" | "thaiDist" => Align::Distribute,
                _ => Align::Left,
            };
        }
        if let Some(tabs) = ppr.child("tabLst") {
            rule.tabs = tabs
                .all("tab")
                .filter_map(|t| {
                    let align = match t.attr("algn") {
                        Some("ctr") => Align::Center,
                        Some("r") => Align::Right,
                        Some("dec") => Align::Point,
                        _ => Align::Left,
                    };
                    Some(Stop { at: t.number("pos")? / UNIT, align, leader: None })
                })
                .collect();
        }
        rule.spacing = spacing(ppr.child("lnSpc")).unwrap_or(rule.spacing);
        style.before = spacing(ppr.child("spcBef")).unwrap_or(style.before);
        style.after = spacing(ppr.child("spcAft")).unwrap_or(style.after);
        let bullet = &mut style.bullet;
        for c in &ppr.children {
            match &*c.name {
                "buNone" => (bullet.text, bullet.count) = (None, None),
                "buChar" => (bullet.text, bullet.count) = (c.attr("char").map(str::to_string), None),
                "buBlip" => (bullet.text, bullet.count) = (Some("•".into()), None),
                "buAutoNum" => {
                    let start = c.number("startAt").unwrap_or(1.0) as i32;
                    (bullet.text, bullet.count) = (None, Some((c.attr("type").unwrap_or("arabicPeriod").into(), start)));
                }
                "buFont" => bullet.font = c.attr("typeface").map(|f| self.art.theme.font(f).to_string()),
                "buFontTx" => bullet.font = None,
                "buClr" => bullet.color = self.art.color(c, None),
                "buClrTx" => bullet.color = None,
                "buSzPct" => bullet.size = c.number("val").map(|v| v / 100_000.0),
                "buSzPts" => bullet.size = c.number("val").map(|v| v / 100.0 / style.look.size),
                "buSzTx" => bullet.size = None,
                "defRPr" => self.apply_run(&mut style.look, c),
                _ => {}
            }
        }
    }

    fn property<'n>(&'n self, name: &str) -> Option<&'n str> {
        self.props.iter().find_map(|p| p.attr(name))
    }

    /// The paragraphs, ready to be divided into lines, with their spaces above
    /// and below.
    fn paragraphs(&self) -> Vec<(Shaped, f32, f32)> {
        let fit = self.props.iter().find_map(|p| p.child("normAutofit").or(p.child("noAutofit")).or(p.child("spAutoFit")));
        let part = |name: &str, usual: f32| fit.and_then(|f| f.number(name)).map_or(usual, |v| v / 100_000.0);
        let (scale, less) = (part("fontScale", 1.0).clamp(0.1, 1.0), part("lnSpcReduction", 0.0).clamp(0.0, 0.8));
        // Sizes that were made smaller are whole numbers.
        let sized = |look: &mut Look| {
            if scale < 1.0 {
                look.size = (look.size * scale + 0.5).floor().max(1.0);
            }
            let usual = [0.14, 0.0, -0.35][(look.script + 1) as usize];
            look.raise = if look.script == 0 { 0.0 } else { (look.raise + usual) * look.size };
        };
        // The numbers of the lists by levels.
        let mut counts: [Option<(String, i32)>; 9] = Default::default();
        let mut out = Vec::new();
        for p in self.body.all("p") {
            let own = p.child("pPr");
            let level = own.and_then(|n| n.number("lvl")).unwrap_or(0.0).clamp(0.0, 8.0) as usize;
            let look = Look { font: self.art.theme.font("+mn-lt").into(), size: 18.0, ..Default::default() };
            let rule = Rule { every: 72.0, slide: true, ..Default::default() };
            let none = Spacing::Exact(0.0);
            let mut style = Style { look, rule, before: none, after: none, bullet: Bullet::default() };
            let name = format!("lvl{}pPr", level + 1);
            for list in &self.lists {
                if let Some(usual) = list.child("defPPr") {
                    self.apply(&mut style, usual);
                }
                if let Some(level) = list.child(&name) {
                    self.apply(&mut style, level);
                }
            }
            // The style of the shape is stronger than those of the slide.
            style.look.color = self.color.unwrap_or(style.look.color);
            style.look.bold |= self.bold;
            if let Some(list) = self.body.child("lstStyle").and_then(|l| l.child(&name)) {
                self.apply(&mut style, list);
            }
            if let Some(own) = own {
                self.apply(&mut style, own);
            }
            let base = style.look.clone();
            let mut pieces = Vec::new();
            let mut first: Option<Rc<Look>> = None;
            let mut size: f32 = 0.0;
            for r in &p.children {
                let mut look = base.clone();
                if let Some(rpr) = r.child("rPr") {
                    self.apply_run(&mut look, rpr);
                    if let Some(link) = rpr.child("hlinkClick").filter(|l| l.link("id").is_some_and(|i| !i.is_empty())) {
                        let color = self.art.color(&Node::parent("solidFill", Node::with("schemeClr", "val", "hlink")), None);
                        if link.child("extLst").is_none() {
                            look.color = color.unwrap_or(look.color);
                        }
                        look.underline = true;
                    }
                }
                sized(&mut look);
                let look = Rc::new(look);
                match &*r.name {
                    "r" | "fld" => {
                        let text = r.child("t").map_or("", |t| t.text.as_str());
                        let number = r.is("fld") && r.attr("type") == Some("slidenum") && !self.number.is_empty();
                        let text = if number { self.number } else { text };
                        if text.is_empty() {
                            continue;
                        }
                        first.get_or_insert(look.clone());
                        size = size.max(look.size);
                        for (i, line) in text.split(['\n', '\u{b}']).enumerate() {
                            if i > 0 {
                                pieces.push(Piece::Break(End::Line, look.clone()));
                            }
                            for (i, part) in line.split('\t').enumerate() {
                                if i > 0 {
                                    pieces.push(Piece::Tab(look.clone()));
                                }
                                if !part.is_empty() {
                                    pieces.push(Piece::Text(part.into(), look.clone()));
                                }
                            }
                        }
                    }
                    "br" => pieces.push(Piece::Break(End::Line, look)),
                    "m" | "oMath" | "AlternateContent" => {
                        let math = Math { fonts: self.art.fonts, color: look.color, display: false };
                        let object = r.find("oMath").map(|f| math.object(f, look.size));
                        pieces.extend(object.map(|o| Piece::Object(Rc::new(o))));
                        first.get_or_insert(look);
                    }
                    _ => {}
                }
            }
            let mut last = base.clone();
            if let Some(end) = p.child("endParaRPr") {
                self.apply_run(&mut last, end);
            }
            sized(&mut last);
            // An empty last line is as high as the end of the paragraph or, if
            // nothing is said about it, as the line before it.
            if let (None, Some(Piece::Break(_, look))) = (p.child("endParaRPr"), pieces.last()) {
                last = (**look).clone();
            }
            if size == 0.0 {
                size = last.size;
            }

            counts[level + 1..].fill(None);
            let mut label = None;
            if let Some(first) = first.filter(|_| !pieces.is_empty()) {
                let bullet = &style.bullet;
                let text = match &bullet.count {
                    Some((kind, start)) => {
                        let n = match &counts[level] {
                            Some((k, n)) if k == kind => n + 1,
                            _ => *start,
                        };
                        counts[level] = Some((kind.clone(), n));
                        Some(auto_number(n, kind))
                    }
                    None => {
                        counts[level] = None;
                        bullet.text.clone()
                    }
                };
                if let Some(text) = text {
                    // Numbers are always written with the font of the text.
                    let font = bullet.font.as_deref().filter(|_| bullet.count.is_none());
                    let look = Rc::new(Look {
                        font: font.map_or(first.font.clone(), |f| f.into()),
                        color: bullet.color.unwrap_or(first.color),
                        size: first.size * bullet.size.unwrap_or(1.0),
                        bold: first.bold,
                        ..Look::default()
                    });
                    label = Some(vec![Piece::Text(text.into(), look.clone()), Piece::Tab(look)]);
                }
            }
            let mut rule = style.rule.clone();
            // Here left is always left, but lines are counted from their beginning.
            rule.align = match rule.align {
                Align::Left if rule.backwards => Align::Right,
                Align::Right if rule.backwards => Align::Left,
                a => a,
            };
            rule.spacing = match rule.spacing {
                Spacing::Times(t) => Spacing::Times((t - less).max(0.2)),
                s => s,
            };
            if label.is_none() && rule.first < 0.0 && style.bullet.text.is_none() && style.bullet.count.is_none() && rule.left == 0.0 {
                rule.first = 0.0;
            }
            let space = |s: Spacing| match s {
                Spacing::Times(t) => t * size * 1.2,
                Spacing::Exact(h) | Spacing::AtLeast(h) => h,
            };
            let label = label.as_ref().map(|l| (&l[..], Align::Left));
            if let Some(shaped) = Shaped::new(self.art.fonts, &pieces, &Rc::new(last), rule, label) {
                out.push((shaped, space(style.before), space(style.after)));
            }
        }
        out
    }

    /// The height that the text needs in a place of this width.
    pub fn height(&self, width: f32) -> f32 {
        let inset = |name: &str, usual: f32| self.property(name).and_then(|v| v.parse::<f32>().ok()).map_or(usual, |v| v / UNIT);
        let inner = (width - inset("lIns", 7.2) - inset("rIns", 7.2)).max(4.0);
        stacked(&self.paragraphs(), inner).1 + inset("tIns", 3.6) + inset("bIns", 3.6)
    }

    /// Draws the text of a shape at the corner; the text may be in this area.
    pub fn draw(&self, area: [f32; 4]) -> Vec<Op> {
        let paragraphs = self.paragraphs();
        if paragraphs.is_empty() {
            return Vec::new();
        }
        let inset = |name: &str, usual: f32| self.property(name).and_then(|v| v.parse::<f32>().ok()).map_or(usual, |v| v / UNIT);
        let sides = [inset("lIns", 7.2), inset("tIns", 3.6), inset("rIns", 7.2), inset("bIns", 3.6)];
        let mut turn = match self.property("vert") {
            Some("vert270") => -90.0,
            Some("vert" | "eaVert" | "wordArtVert") => 90.0,
            _ => 0.0,
        };
        let (mut w, mut h) = (area[2] - area[0], area[3] - area[1]);
        if turn != 0.0 {
            (w, h) = (h, w);
        }
        turn += self.property("rot").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0) / 60_000.0;
        let mut width = (w - sides[0] - sides[2]).max(1.0);
        let mut x = sides[0];
        if self.property("wrap") == Some("none") {
            // The text is as wide as it wants to be.
            let natural = paragraphs.iter().map(|p| p.0.widths().0).fold(1.0, f32::max) + 0.1;
            x += match paragraphs[0].0.rule().align {
                Align::Center => (width - natural) / 2.0,
                Align::Right => width - natural,
                _ => 0.0,
            };
            width = natural;
        }
        let columns = self.property("numCol").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).clamp(1, 16);
        let gap = inset("spcCol", 0.0);
        let inner = ((width - gap * (columns - 1) as f32) / columns as f32).max(1.0);
        let (mut lines, mut height) = stacked(&paragraphs, inner);
        let room = h - sides[1] - sides[3];
        if columns > 1 && height > room {
            // The lines that do not fit go on in the next column.
            let (mut column, mut top) = (0, 0.0);
            for line in &mut lines {
                if line.1 + line.2 - top > room && column + 1 < columns {
                    (column, top) = (column + 1, line.1);
                }
                line.0 += column as f32 * (inner + gap);
                line.1 -= top;
            }
            height = room;
        }
        let y = sides[1]
            + match self.property("anchor") {
                Some("ctr") => (room - height) / 2.0,
                Some("b") => room - height,
                _ => 0.0,
            };
        if matches!(self.property("anchorCtr"), Some("1" | "true")) {
            let natural = paragraphs.iter().map(|p| p.0.widths().0).fold(1.0, f32::max);
            x += ((width - natural) / 2.0).max(0.0);
        }
        let ops: Vec<Op> = lines.into_iter().filter(|l| !l.3.is_empty()).map(|l| Op::moved(l.0 + x, l.1 + y, l.3)).collect();
        if ops.is_empty() {
            return ops;
        }
        let m = Matrix::shift(-w / 2.0, -h / 2.0).then(Matrix::turn(turn));
        vec![Op::Group(m.then(Matrix::shift((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0)), None, ops.into())]
    }
}

/// The lines of all paragraphs with their places and heights, and how high they
/// are together.
#[allow(clippy::type_complexity)]
fn stacked(paragraphs: &[(Shaped, f32, f32)], width: f32) -> (Vec<(f32, f32, f32, Vec<Op>)>, f32) {
    let mut out = Vec::new();
    let mut y = 0.0;
    for (i, (shaped, before, after)) in paragraphs.iter().enumerate() {
        if i > 0 {
            y += before;
        }
        let mut spare = 0.0;
        for line in shaped.lines(width) {
            out.push((0.0, y, line.height, line.ops));
            y += line.height;
            spare = line.spare;
        }
        y += if i + 1 < paragraphs.len() { *after } else { -spare };
    }
    (out, y)
}

/// Numbers with a point or brackets, as `alphaLcParenR`.
fn auto_number(n: i32, kind: &str) -> String {
    let number = match kind {
        k if k.starts_with("alphaLc") => numbers::write(n, "lowerLetter"),
        k if k.starts_with("alphaUc") => numbers::write(n, "upperLetter"),
        k if k.starts_with("romanLc") => numbers::write(n, "lowerRoman"),
        k if k.starts_with("romanUc") => numbers::write(n, "upperRoman"),
        k if k.starts_with("circle") => numbers::write(n, "decimalEnclosedCircle"),
        _ => n.to_string(),
    };
    match kind {
        k if k.ends_with("ParenBoth") => format!("({number})"),
        k if k.ends_with("ParenR") => format!("{number})"),
        k if k.ends_with("Period") => format!("{number}."),
        _ => number,
    }
}

/// One line of a text without any styles, and how wide it is.
pub fn label(art: &Art, text: &str, size: f32, bold: bool, color: Color) -> (Vec<Op>, f32) {
    let Some(face) = art.fonts.face(art.theme.font("+mn-lt"), bold, false) else { return Default::default() };
    let mut x = 0.0;
    let mut out = Vec::new();
    for (face, letters) in art.fonts.letters(&face, text, bold, false) {
        let width: f32 = letters.iter().map(|l| l.width).sum();
        let run = Run { face, size, color, letters, spread: 0.0, stretch: 0.0 };
        out.push(Op::Text(x, size * 0.95, Rc::new(run)));
        x += width * size;
    }
    (out, x)
}

#[cfg(test)]
mod tests {
    use super::auto_number;

    #[test]
    fn numbers_of_lists() {
        let all = ["arabicPeriod", "alphaLcParenR", "romanUcParenBoth", "arabicPlain"].map(|k| auto_number(4, k));
        assert_eq!(all, ["4.", "d)", "(IV)", "4"]);
    }
}
