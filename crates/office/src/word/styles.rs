//! What a document says about the looks of its text: styles, lists and the
//! properties of paragraphs and letters.

use crate::art::{hex, named, Theme};
use crate::draw::{Color, BLACK};
use crate::numbers;
use crate::text::{Align, Look, Rule, Spacing, Stop};
use crate::xml::Node;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Twentieths of a point.
pub fn twips(node: Option<&Node>, name: &str) -> Option<f32> {
    let text = node?.attr(name)?;
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite());
    // Newer files may have a unit, too.
    for (unit, points) in [("pt", 1.0), ("cm", 72.0 / 2.54), ("mm", 72.0 / 25.4), ("in", 72.0), ("pc", 12.0)] {
        if let Some(v) = text.strip_suffix(unit) {
            return Some(number(v)? * points);
        }
    }
    Some(number(text)? / 20.0)
}

/// A colour attribute; `auto` is no colour.
pub fn color(node: &Node, name: &str) -> Option<Color> {
    node.attr(name).filter(|v| *v != "auto").and_then(hex)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Border {
    pub width: f32,
    pub color: Color,
    pub dashes: Vec<f32>,
    pub double: bool,
    /// The distance to the text.
    pub space: f32,
}

/// Reads one border; `Some(None)` says that there must be none.
pub fn border(node: Option<&Node>) -> Option<Option<Border>> {
    let node = node?;
    let kind = node.attr("val")?;
    if matches!(kind, "nil" | "none") {
        return Some(None);
    }
    let width = (node.number("sz").unwrap_or(4.0) / 8.0).clamp(0.25, 12.0);
    let dashes = match kind {
        "dotted" => vec![width, width],
        "dashed" | "dashSmallGap" | "dashDotStroked" => vec![width * 4.0, width * 2.0],
        "dotDash" | "dotDotDash" => vec![width * 4.0, width * 2.0, width, width * 2.0],
        _ => Vec::new(),
    };
    let double = matches!(kind, "double" | "triple") || kind.starts_with("thin") || kind.starts_with("thick") && kind != "thick";
    let space = node.number("space").unwrap_or(0.0).clamp(0.0, 31.0);
    Some(Some(Border { width, color: color(node, "color").unwrap_or(BLACK), dashes, double, space }))
}

/// The properties of a paragraph after all styles were applied.
#[derive(Clone, Debug, Default)]
pub struct Format {
    pub rule: Rule,
    pub before: f32,
    pub after: f32,
    /// No space between paragraphs of the same style.
    pub contextual: bool,
    /// The spaces above and below are those of web pages.
    pub auto: [bool; 2],
    pub keep_next: bool,
    pub keep_lines: bool,
    pub break_before: bool,
    pub widows: bool,
    pub shade: Option<Color>,
    /// Top, left, bottom, right and between paragraphs with the same borders.
    pub borders: [Option<Border>; 5],
    /// The number of the list and the level in it.
    pub list: Option<(String, usize)>,
}

pub fn shade(node: Option<&Node>) -> Option<Option<Color>> {
    let shd = node?;
    let back = color(shd, "fill");
    let share = match shd.attr("val").unwrap_or("clear") {
        "clear" | "nil" => return Some(back),
        "solid" => 1.0,
        v => v.strip_prefix("pct").and_then(|p| p.parse::<f32>().ok()).unwrap_or(30.0) / 100.0,
    };
    let (front, back) = (color(shd, "color").unwrap_or(BLACK), back.unwrap_or([255; 4]));
    Some(Some([0, 1, 2, 3].map(|i| (front[i] as f32 * share + back[i] as f32 * (1.0 - share)).round() as u8)))
}

impl Format {
    pub fn apply(&mut self, ppr: &Node) {
        self.rule.backwards = ppr.flag("bidi").unwrap_or(self.rule.backwards);
        if let Some(jc) = ppr.val("jc") {
            self.rule.align = match jc {
                "center" => Align::Center,
                "right" | "end" => Align::Right,
                "both" | "lowKashida" | "mediumKashida" | "highKashida" => Align::Justify,
                "distribute" => Align::Distribute,
                _ => Align::Left,
            };
        }
        if let Some(ind) = ppr.child("ind") {
            let ind = Some(ind);
            if let Some(v) = twips(ind, "left").or(twips(ind, "start")) {
                self.rule.left = v;
            }
            if let Some(v) = twips(ind, "right").or(twips(ind, "end")) {
                self.rule.right = v;
            }
            if let Some(v) = twips(ind, "firstLine") {
                self.rule.first = v;
            }
            if let Some(v) = twips(ind, "hanging") {
                self.rule.first = -v;
            }
        }
        if let Some(spacing) = ppr.child("spacing") {
            let auto = |name: &str| spacing.attr(name).map(|v| !matches!(v, "0" | "false" | "off"));
            let s = Some(spacing);
            if let Some(v) = twips(s, "before") {
                self.before = v;
            }
            if let Some(v) = twips(s, "after") {
                self.after = v;
            }
            for (i, name) in ["beforeAutospacing", "afterAutospacing"].into_iter().enumerate() {
                self.auto[i] = auto(name).unwrap_or(self.auto[i]);
            }
            if self.auto[0] {
                self.before = 14.0;
            }
            if self.auto[1] {
                self.after = 14.0;
            }
            if let Some(line) = spacing.number("line") {
                self.rule.spacing = match spacing.attr("lineRule") {
                    Some("exact") => Spacing::Exact((line / 20.0).abs().max(1.0)),
                    Some("atLeast") => Spacing::AtLeast(line / 20.0),
                    _ => Spacing::Times((line / 240.0).clamp(0.1, 20.0)),
                };
            }
        }
        for (name, value) in [
            ("contextualSpacing", &mut self.contextual),
            ("keepNext", &mut self.keep_next),
            ("keepLines", &mut self.keep_lines),
            ("pageBreakBefore", &mut self.break_before),
            ("widowControl", &mut self.widows),
        ] {
            *value = ppr.flag(name).unwrap_or(*value);
        }
        self.shade = shade(ppr.child("shd")).unwrap_or(self.shade);
        if let Some(b) = ppr.child("pBdr") {
            for (i, name) in ["top", "left", "bottom", "right", "between"].into_iter().enumerate() {
                if let Some(b) = border(b.child(name)) {
                    self.borders[i] = b;
                }
            }
        }
        for tab in ppr.child("tabs").into_iter().flat_map(|t| t.all("tab")) {
            let Some(at) = twips(Some(tab), "pos") else { continue };
            self.rule.tabs.retain(|t| (t.at - at).abs() > 0.05);
            let align = match tab.attr("val").unwrap_or("left") {
                "clear" | "bar" => continue,
                "center" => Align::Center,
                "right" | "end" => Align::Right,
                "decimal" => Align::Point,
                _ => Align::Left,
            };
            let leader = match tab.attr("leader").unwrap_or("none") {
                "dot" => Some('.'),
                "hyphen" => Some('-'),
                "underscore" | "heavy" => Some('_'),
                "middleDot" => Some('·'),
                _ => None,
            };
            self.rule.tabs.push(Stop { at, align, leader });
        }
        if let Some(num) = ppr.child("numPr") {
            let known = self.list.take();
            let level = num.val("ilvl").and_then(|v| v.parse().ok()).or(known.as_ref().map(|k| k.1)).unwrap_or(0);
            let list = num.val("numId").map(str::to_string).or(known.map(|k| k.0));
            self.list = list.filter(|n| n != "0").map(|n| (n, level.min(8)));
        }
    }
}

/// Applies the properties of letters.
pub fn apply_run(look: &mut Look, rpr: &Node, theme: &Theme) {
    if let Some(fonts) = rpr.child("rFonts") {
        let by_theme = fonts.attr("asciiTheme").or(fonts.attr("hAnsiTheme")).map(|t| theme.font(t));
        if let Some(font) = by_theme.or(fonts.attr("ascii")).or(fonts.attr("hAnsi")) {
            look.font = font.into();
        }
        let other = fonts.attr("cstheme").map(|t| theme.font(t)).or(fonts.attr("cs"));
        look.other.font = other.map(Into::into).or(look.other.font.take());
    }
    if let Some(size) = rpr.child("szCs").and_then(|s| s.number("val")) {
        look.other.size = Some((size / 2.0).clamp(1.0, 1638.0));
    }
    look.other.bold = rpr.flag("bCs").or(look.other.bold);
    look.other.italic = rpr.flag("iCs").or(look.other.italic);
    if let Some(size) = rpr.child("sz").and_then(|s| s.number("val")) {
        look.size = (size / 2.0).clamp(1.0, 1638.0);
    }
    for (name, value) in [
        ("b", &mut look.bold),
        ("i", &mut look.italic),
        ("caps", &mut look.caps),
        ("smallCaps", &mut look.small_caps),
        ("u", &mut look.underline),
        ("strike", &mut look.strike),
    ] {
        *value = rpr.flag(name).unwrap_or(*value);
    }
    if rpr.flag("dstrike") == Some(true) {
        look.strike = true;
    }
    if let Some(c) = rpr.child("color") {
        look.color = color(c, "val").unwrap_or(BLACK);
    }
    if let Some(shd) = shade(rpr.child("shd")) {
        look.shade = shd;
    }
    if let Some(name) = rpr.val("highlight") {
        look.shade = if name == "none" { None } else { named(name) };
    }
    if let Some(v) = rpr.val("vertAlign") {
        look.script = match v {
            "superscript" => 1,
            "subscript" => -1,
            _ => 0,
        };
    }
    if let Some(v) = rpr.child("position").and_then(|p| p.number("val")) {
        look.raise = v / 2.0;
    }
    if let Some(v) = twips(rpr.child("spacing"), "val") {
        look.spread = v.clamp(-look.size / 2.0, 1000.0);
    }
}

#[derive(Default)]
pub struct Styles {
    pub run: Option<Node>,
    pub paragraph: Option<Node>,
    by_id: HashMap<String, Node>,
    /// What is used if nothing is said.
    pub usual_paragraph: Option<String>,
    pub usual_table: Option<String>,
}

impl Styles {
    pub fn new(root: Option<Node>) -> Styles {
        let mut styles = Styles::default();
        let Some(root) = root else { return styles };
        styles.run = root.at(&["docDefaults", "rPrDefault", "rPr"]).cloned();
        styles.paragraph = root.at(&["docDefaults", "pPrDefault", "pPr"]).cloned();
        for style in root.children {
            let Some(id) = style.attr("styleId").map(str::to_string).filter(|_| style.is("style")) else { continue };
            if matches!(style.attr("default"), Some("1" | "true")) {
                match style.attr("type") {
                    Some("paragraph") => styles.usual_paragraph = Some(id.clone()),
                    Some("table") => styles.usual_table = Some(id.clone()),
                    _ => {}
                }
            }
            styles.by_id.insert(id, style);
        }
        styles
    }

    /// A style and those it is based on, the most basic one first.
    pub fn chain(&self, id: Option<&str>) -> Vec<&Node> {
        let mut out: Vec<&Node> = Vec::new();
        let mut next = id;
        while let Some(style) = next.and_then(|id| self.by_id.get(id)) {
            if out.len() > 30 {
                break;
            }
            out.push(style);
            next = style.val("basedOn");
        }
        out.reverse();
        out
    }
}

struct List {
    base: String,
    levels: HashMap<usize, Node>,
    starts: HashMap<usize, i32>,
}

/// Lists with numbers or signs.
#[derive(Default)]
pub struct Lists {
    bases: HashMap<String, Node>,
    lists: HashMap<String, List>,
    counters: RefCell<HashMap<String, [Option<i32>; 9]>>,
    /// Lists that have begun to count anew.
    begun: RefCell<HashSet<(String, usize)>>,
}

fn level_number(node: &Node) -> usize {
    node.attr("ilvl").and_then(|v| v.parse().ok()).unwrap_or(0).min(8)
}

impl Lists {
    pub fn new(root: Option<Node>, styles: &Styles) -> Lists {
        let mut out = Lists::default();
        let Some(root) = root else { return out };
        for num in root.all("num") {
            let (Some(id), Some(base)) = (num.attr("numId"), num.val("abstractNumId")) else { continue };
            let mut list = List { base: base.to_string(), levels: HashMap::new(), starts: HashMap::new() };
            for change in num.all("lvlOverride") {
                let level = level_number(change);
                if let Some(start) = change.val("startOverride").and_then(|v| v.parse().ok()) {
                    list.starts.insert(level, start);
                }
                if let Some(node) = change.child("lvl") {
                    list.levels.insert(level, node.clone());
                }
            }
            out.lists.insert(id.to_string(), list);
        }
        for base in root.children {
            if let Some(id) = base.attr("abstractNumId").map(str::to_string).filter(|_| base.is("abstractNum")) {
                out.bases.insert(id, base);
            }
        }
        // Some lists only refer to a style with another list.
        let linked: Vec<(String, String)> = out
            .bases
            .iter()
            .filter_map(|(id, base)| {
                let chain = styles.chain(base.val("numStyleLink"));
                let list = chain.iter().rev().find_map(|s| s.at(&["pPr", "numPr"])?.val("numId"))?;
                Some((id.clone(), out.lists.get(list)?.base.clone()))
            })
            .collect();
        for (from, to) in linked {
            out.lists.values_mut().filter(|l| l.base == from).for_each(|l| l.base = to.clone());
        }
        out
    }

    pub fn level(&self, list: &str, level: usize) -> Option<&Node> {
        let list = self.lists.get(list)?;
        list.levels.get(&level).or_else(|| self.bases.get(&list.base)?.all("lvl").find(|l| level_number(l) == level))
    }

    /// Counts further and gives the text that stands before the paragraph.
    pub fn next(&self, id: &str, level: usize) -> Option<String> {
        let list = self.lists.get(id)?;
        let start = |l: usize| self.level(id, l).and_then(|n| n.val("start")).and_then(|v| v.parse().ok()).unwrap_or(1);
        let mut counters = self.counters.borrow_mut();
        let counters = counters.entry(list.base.clone()).or_default();
        let anew = list.starts.get(&level).filter(|_| self.begun.borrow_mut().insert((id.to_string(), level)));
        counters[level] = Some(match (anew, counters[level]) {
            (Some(v), _) => *v,
            (None, Some(v)) => v.saturating_add(1),
            (None, None) => start(level),
        });
        counters[level + 1..].fill(None);
        let node = self.level(id, level)?;
        let text = node.val("lvlText").unwrap_or("");
        let kind = |l: usize| self.level(id, l).and_then(|n| n.val("numFmt")).unwrap_or("decimal");
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            let digit = chars.peek().and_then(|d| d.to_digit(10)).filter(|d| c == '%' && (1..=9).contains(d));
            let Some(l) = digit.map(|d| d as usize - 1) else {
                out.push(c);
                continue;
            };
            chars.next();
            let n = *counters[l].get_or_insert_with(|| start(l));
            let plain = node.flag("isLgl") == Some(true) && kind(l) != "decimalZero";
            out += &numbers::write(n, if plain { "decimal" } else { kind(l) });
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_are_based_on_each_other() {
        let styles = Styles::new(Node::parse(
            br#"<w:styles><w:style w:type="paragraph" w:default="1" w:styleId="a"/>
            <w:style w:type="paragraph" w:styleId="b"><w:basedOn w:val="a"/></w:style>
            <w:style w:styleId="x"><w:basedOn w:val="y"/></w:style><w:style w:styleId="y"><w:basedOn w:val="x"/></w:style></w:styles>"#,
        ));
        assert_eq!(styles.usual_paragraph.as_deref(), Some("a"));
        let ids: Vec<_> = styles.chain(Some("b")).iter().map(|s| s.attr("styleId").unwrap()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert!(styles.chain(Some("x")).len() < 40 && styles.chain(None).is_empty());
    }

    #[test]
    fn lists_count() {
        let lists = Lists::new(
            Node::parse(
                br#"<w:numbering><w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:start w:val="3"/><w:numFmt w:val="upperRoman"/><w:lvlText w:val="%1."/></w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1-%2)"/></w:lvl></w:abstractNum>
                <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
                <w:num w:numId="2"><w:abstractNumId w:val="0"/><w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride></w:num>
                </w:numbering>"#,
            ),
            &Styles::default(),
        );
        let labels = [("1", 0), ("1", 1), ("1", 1), ("1", 0), ("1", 1), ("2", 0), ("2", 0)].map(|(n, l)| lists.next(n, l).unwrap());
        assert_eq!(labels, ["III.", "III-a)", "III-b)", "IV.", "IV-a)", "I.", "II."]);
        assert_eq!(lists.next("7", 0), None);
    }

    #[test]
    fn properties() {
        let node = Node::parse(
            br#"<w:pPr><w:jc w:val="both"/><w:ind w:left="720" w:hanging="360"/><w:spacing w:before="120" w:line="360" w:lineRule="auto"/>
            <w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9000"/></w:tabs><w:numPr><w:ilvl w:val="1"/><w:numId w:val="5"/></w:numPr>
            <w:shd w:val="clear" w:fill="FF0000"/><w:keepNext/><w:pBdr><w:top w:val="single" w:sz="8" w:color="auto"/></w:pBdr></w:pPr>"#,
        )
        .unwrap();
        let mut f = Format::default();
        f.apply(&node);
        assert_eq!((f.rule.align, f.rule.left, f.rule.first, f.before), (Align::Justify, 36.0, -18.0, 6.0));
        assert_eq!((f.rule.spacing, f.keep_next, f.shade), (Spacing::Times(1.5), true, Some([255, 0, 0, 255])));
        assert_eq!(f.rule.tabs[0], Stop { at: 450.0, align: Align::Right, leader: Some('.') });
        assert_eq!(f.list, Some(("5".into(), 1)));
        assert_eq!(f.borders[0].as_ref().unwrap().width, 1.0);
        f.apply(&Node::parse(br#"<w:pPr><w:numPr><w:numId w:val="0"/></w:numPr></w:pPr>"#).unwrap());
        assert_eq!(f.list, None);
        let mut look = Look::default();
        let node = br#"<w:rPr><w:rFonts w:ascii="Arial"/><w:b/><w:i w:val="0"/><w:sz w:val="28"/><w:color w:val="00ff00"/></w:rPr>"#;
        apply_run(&mut look, &Node::parse(node).unwrap(), &Theme::new(None));
        assert_eq!((&*look.font, look.size, look.bold, look.italic, look.color), ("Arial", 14.0, true, false, [0, 255, 0, 255]));
    }
}
