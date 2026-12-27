//! Text documents of Word: reads what a document consists of and lays it out
//! on pages.

mod drawing;
mod flow;
mod styles;

use crate::art::{Art, Theme};
use crate::draw::Color;
use crate::fonts::Fonts;
use crate::math::{split, Math};
use crate::package::{of_kind, Links, Package};
use crate::text::{Align, End, Look, Piece, Shaped, Stop};
use crate::xml::Node;
use crate::{numbers, Paper, Trouble};
use drawing::{Anchor, Axis, Drawn, Offset, Wrap};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use styles::{apply_run, border, shade, twips, Border, Format, Lists, Styles};

/// Tables in tables in text boxes in tables are not read deeper than this.
const DEEPEST: usize = 24;

#[derive(Default)]
pub struct Paragraph {
    shaped: Option<Shaped>,
    format: Format,
    style: Option<String>,
    anchors: Vec<Anchor>,
    /// The borders of the paragraph before or after it go on.
    joined: [bool; 2],
    /// The end of the paragraph stays on the page of a break before it.
    stays: bool,
    /// The space that the paragraph before it leaves anyway.
    given: f32,
}

pub struct Table {
    columns: Vec<f32>,
    rows: Vec<Row>,
    left: f32,
    align: Align,
    /// The first column is at the right.
    backwards: bool,
}

#[derive(Default)]
pub struct Row {
    cells: Vec<Cell_>,
    height: f32,
    exact: bool,
    header: bool,
    whole: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Merge {
    None,
    Start,
    Continue,
}

/// A cell of a table.
pub struct Cell_ {
    blocks: Vec<Block>,
    column: usize,
    span: usize,
    merge: Merge,
    /// Left, top, right and bottom.
    margins: [f32; 4],
    /// Top, left, bottom and right.
    borders: [Option<Border>; 4],
    shade: Option<Color>,
    align: Align,
    /// Degrees the text is turned by.
    turn: f32,
}

pub enum Block {
    Paragraph(Box<Paragraph>),
    Table(Table),
}

/// Where paragraphs with a place of their own stand, and they themselves.
struct Frame(Node, Vec<Block>);

/// Pages of the same kind.
#[derive(Clone, Debug, Default)]
pub struct Section {
    width: f32,
    height: f32,
    /// Left, top, right and bottom.
    margins: [f32; 4],
    header: f32,
    footer: f32,
    /// The widths of the columns and the gaps after them.
    columns: Vec<(f32, f32)>,
    /// `continuous`, `nextPage`, `evenPage` or `oddPage`.
    kind: String,
    /// The usual one, that of the first page and that of even pages.
    headers: [Option<String>; 3],
    footers: [Option<String>; 3],
    first_differs: bool,
    start: Option<i32>,
    numbering: String,
    borders: Option<Node>,
}

/// What surrounds a text while it is being read.
#[derive(Clone, Copy)]
struct Around<'c> {
    links: &'c Links,
    width: f32,
    /// What the styles of the tables around say about letters and paragraphs.
    run: &'c [&'c Node],
    paragraph: &'c [&'c Node],
    /// The number of the page and how many there are.
    page: Option<(&'c str, usize)>,
    depth: usize,
    /// The number of the note that is being read.
    note: Option<usize>,
}

/// A field like the number of the page or a table of contents.
#[derive(Default)]
struct Field {
    code: String,
    /// The result has begun.
    shown: bool,
    /// It was written already, so the old result is not needed.
    replaced: bool,
}

/// The parts of a paragraph while it is being read.
struct Reading {
    base: Look,
    pieces: Vec<Piece>,
    anchors: Vec<Anchor>,
    stops: Vec<Stop>,
    /// There is a formula with a line of its own.
    formula: bool,
}

pub struct Document<'a> {
    package: &'a Package,
    fonts: &'a Fonts,
    theme: Theme,
    map: HashMap<String, String>,
    styles: Styles,
    lists: Lists,
    /// The distance between usual tab stops.
    tab: f32,
    /// Even pages have other headers than odd ones.
    even: bool,
    modern: bool,
    /// The end of a paragraph goes to the next page after a break.
    split: bool,
    /// The spaces between paragraphs are added to each other.
    sum: bool,
    paper: Option<Color>,
    notes: [HashMap<String, Node>; 2],
    /// Links of the parts with the notes.
    note_links: [Links; 2],
    /// The notes that have been referred to: 0 for a foot and 1 for an end one.
    used: RefCell<Vec<(usize, String)>>,
    counts: [Cell<usize>; 2],
    fields: RefCell<Vec<Field>>,
}

fn is_true(node: Option<&Node>, name: &str) -> bool {
    node.and_then(|n| n.flag(name)).unwrap_or(false)
}

/// Reads a document and lays it out.
pub fn read(package: Package, stop: &dyn Fn() -> bool) -> Result<Paper, Trouble> {
    let part = package.main().filter(|p| package.has(p)).unwrap_or("word/document.xml".into());
    let root = package.xml(&part).ok_or(Trouble::Damaged)?;
    let body = root.child("body").ok_or(Trouble::Damaged)?;
    let links = package.links(&part);
    let open = |kind: &str| of_kind(&links, kind).and_then(|p| package.xml(p));
    let styles = Styles::new(open("styles"));
    let settings = open("settings");
    let settings = settings.as_ref();
    let notes = |kind: &str| {
        let list = open(kind).map_or(Vec::new(), |n| n.children);
        list.into_iter().filter_map(|n| Some((n.attr("id")?.to_string(), n))).collect()
    };
    let note_links = |kind: &str| of_kind(&links, kind).map_or(Links::new(), |p| package.links(p));
    let mode = settings.and_then(|s| s.child("compat")).and_then(|c| {
        c.all("compatSetting").find(|s| s.attr("name") == Some("compatibilityMode"))?.number("val")
    });
    let shown = is_true(settings, "displayBackgroundShape");
    let fonts = Fonts::default();
    let document = Document {
        fonts: &fonts,
        theme: Theme::new(open("theme").as_ref()),
        map: HashMap::new(),
        lists: Lists::new(open("numbering"), &styles),
        styles,
        tab: twips(settings.and_then(|s| s.child("defaultTabStop")), "val").unwrap_or(36.0),
        even: is_true(settings, "evenAndOddHeaders"),
        sum: is_true(settings.and_then(|s| s.child("compat")), "doNotUseHTMLParagraphAutoSpacing"),
        split: is_true(settings.and_then(|s| s.child("compat")), "splitPgBreakAndParaMark"),
        modern: mode.is_some_and(|m| m >= 15.0),
        paper: root.child("background").filter(|_| shown).and_then(|b| styles::color(b, "color")),
        notes: [notes("footnotes"), notes("endnotes")],
        note_links: [note_links("footnotes"), note_links("endnotes")],
        used: Default::default(),
        counts: Default::default(),
        fields: Default::default(),
        package: &package,
    };
    let pages = document.lay(body, &links, stop)?;
    drop(document);
    Ok(Paper::new(pages, package))
}

/// The number that a picture or a border is given in, twentieths of a point.
fn attribute(node: Option<&Node>, name: &str, usual: f32) -> f32 {
    twips(node, name).unwrap_or(usual)
}

impl Section {
    fn new(node: Option<&Node>, links: &Links, before: Option<&Section>) -> Section {
        let get = |name: &str| node.and_then(|n| n.child(name));
        let (size, margin) = (get("pgSz"), get("pgMar"));
        let width = attribute(size, "w", 595.3).clamp(36.0, 5000.0);
        let height = attribute(size, "h", 841.9).clamp(36.0, 5000.0);
        let gutter = attribute(margin, "gutter", 0.0).max(0.0);
        let mut margins = [
            attribute(margin, "left", 72.0).max(0.0) + gutter,
            attribute(margin, "top", 72.0),
            attribute(margin, "right", 72.0).max(0.0),
            attribute(margin, "bottom", 72.0),
        ];
        if margins[0] + margins[2] > width - 18.0 {
            (margins[0], margins[2]) = (0.0, 0.0);
        }
        let part = |list: &str, before: Option<&[Option<String>; 3]>| {
            let mut out = before.cloned().unwrap_or_default();
            for r in node.into_iter().flat_map(|n| n.all(list)) {
                let place = match r.attr("type") {
                    Some("first") => 1,
                    Some("even") => 2,
                    _ => 0,
                };
                out[place] = r.link("id").and_then(|id| links.get(id)).map(|l| l.target.clone());
            }
            out
        };
        let area = width - margins[0] - margins[2];
        let cols = get("cols");
        let count = cols.and_then(|c| c.number("num")).unwrap_or(1.0).clamp(1.0, 20.0) as usize;
        let gap = attribute(cols, "space", 36.0).clamp(0.0, area / 2.0);
        let own: Vec<(f32, f32)> = cols
            .filter(|c| matches!(c.attr("equalWidth"), Some("0" | "false")))
            .into_iter()
            .flat_map(|c| c.all("col"))
            .map(|c| (attribute(Some(c), "w", 72.0).max(18.0), attribute(Some(c), "space", 0.0).max(0.0)))
            .collect();
        let equal = ((area - gap * (count - 1) as f32) / count as f32).max(18.0);
        let number = get("pgNumType");
        Section {
            width,
            height,
            margins,
            header: attribute(margin, "header", 36.0).max(0.0),
            footer: attribute(margin, "footer", 36.0).max(0.0),
            columns: if own.is_empty() { vec![(equal, gap); count] } else { own },
            kind: node.and_then(|n| n.val("type")).unwrap_or("nextPage").to_string(),
            headers: part("headerReference", before.map(|b| &b.headers)),
            footers: part("footerReference", before.map(|b| &b.footers)),
            first_differs: is_true(node, "titlePg"),
            start: number.and_then(|n| n.attr("start")?.parse().ok()),
            numbering: number.and_then(|n| n.attr("fmt")).unwrap_or("decimal").to_string(),
            borders: get("pgBorders").cloned(),
        }
    }

    fn area(&self) -> f32 {
        self.width - self.margins[0] - self.margins[2]
    }
}

impl<'a> Document<'a> {
    fn art<'b>(&'b self, links: &'b Links) -> Art<'b> {
        Art { package: self.package, fonts: self.fonts, theme: &self.theme, map: &self.map, links }
    }

    /// Divides the body into sections; the properties of a section stand at its
    /// end.
    fn sections(&self, body: &Node, links: &Links) -> Vec<(Rc<Section>, Vec<Block>)> {
        let mut parts: Vec<(Option<&Node>, Vec<&Node>)> = vec![(None, Vec::new())];
        fn collect<'n>(nodes: &'n [Node], parts: &mut Vec<(Option<&'n Node>, Vec<&'n Node>)>) {
            for node in nodes {
                match &*node.name {
                    "sectPr" => parts.last_mut().unwrap().0 = Some(node),
                    "sdt" => collect(node.child("sdtContent").map_or(&[], |c| &c.children), parts),
                    "customXml" | "ins" | "moveTo" => collect(&node.children, parts),
                    _ => {
                        let end = node.at(&["pPr", "sectPr"]).filter(|_| node.is("p"));
                        // A paragraph with nothing but the end of a section is not seen.
                        if end.is_none() || node.children.iter().any(|c| !c.is("pPr")) {
                            parts.last_mut().unwrap().1.push(node);
                        }
                        if let Some(end) = end {
                            parts.last_mut().unwrap().0 = Some(end);
                            parts.push((None, Vec::new()));
                        }
                    }
                }
            }
        }
        collect(&body.children, &mut parts);
        let mut out: Vec<(Rc<Section>, Vec<Block>)> = Vec::new();
        for (node, nodes) in parts {
            if node.is_none() && nodes.is_empty() && !out.is_empty() {
                continue;
            }
            let before = out.last().map(|s| s.0.clone());
            let section = Section::new(node, links, before.as_deref());
            let around = Around {
                links,
                width: section.columns[0].0,
                run: &[],
                paragraph: &[],
                page: None,
                depth: 0,
                note: None,
            };
            let mut blocks = self.blocks(&mut nodes.into_iter(), &around);
            // The space above counts from the end of the section before.
            if let (Some(Block::Paragraph(a)), Some(Block::Paragraph(b))) = (out.last().and_then(|s| s.1.last()), blocks.first_mut()) {
                b.given = if self.sum { 0.0 } else { a.format.after };
            }
            out.push((Rc::new(section), blocks));
        }
        out
    }

    fn blocks(&self, nodes: &mut dyn Iterator<Item = &Node>, around: &Around) -> Vec<Block> {
        let mut out = Vec::new();
        let mut frames = Vec::new();
        self.read_blocks(nodes, around, &mut out, &mut frames);
        if !frames.is_empty() {
            self.hang(&mut frames, around, &mut out);
        }
        settle(&mut out, self.sum, around.depth > 0);
        out
    }

    /// Gives frames to the paragraph that has just been read, or to an empty one.
    fn hang(&self, frames: &mut Vec<Frame>, around: &Around, out: &mut Vec<Block>) {
        if !matches!(out.last(), Some(Block::Paragraph(_))) {
            out.push(Block::Paragraph(Box::default()));
        }
        let Some(Block::Paragraph(p)) = out.last_mut() else { return };
        p.anchors.extend(frames.drain(..).map(|f| self.frame(f, around)));
    }

    /// Paragraphs that have a place of their own on the page.
    fn frame(&self, Frame(node, mut blocks): Frame, around: &Around) -> Anchor {
        settle(&mut blocks, self.sum, true);
        let natural = |b: &Block| match b {
            Block::Paragraph(p) => p.shaped.as_ref().map_or(0.0, |s| s.widths().0),
            _ => 0.0,
        };
        let natural = blocks.iter().map(natural).fold(1.0, f32::max) + 0.1;
        let width = twips(Some(&node), "w").filter(|w| *w > 1.0).unwrap_or(natural.min(around.width));
        let (ops, height) = self.stack(&blocks, width);
        let height = match (twips(Some(&node), "h"), node.attr("hRule")) {
            (Some(h), Some("exact")) => h,
            (Some(h), _) => height.max(h),
            _ => height,
        };
        let axis = |place: &str, align: &str, anchor: &str| {
            let offset = match node.attr(align) {
                Some("center") => Offset::Aligned(Align::Center),
                Some("right" | "bottom" | "outside") => Offset::Aligned(Align::Right),
                Some("left" | "top" | "inside") => Offset::Aligned(Align::Left),
                _ => Offset::Points(attribute(Some(&node), place, 0.0)),
            };
            let from = match node.attr(anchor) {
                Some("text") => if place == "x" { "column" } else { "paragraph" },
                Some("margin") => "margin",
                _ => "page",
            };
            Axis { from: from.into(), offset }
        };
        let (h, v) = (attribute(Some(&node), "hSpace", 0.0), attribute(Some(&node), "vSpace", 0.0));
        Anchor {
            ops: ops.into(),
            width,
            height,
            x: axis("x", "xAlign", "hAnchor"),
            y: axis("y", "yAlign", "vAnchor"),
            wrap: match node.attr("wrap") {
                Some("none" | "through") => Wrap::None,
                Some("notBeside") => Wrap::Apart,
                _ => Wrap::Around,
            },
            behind: false,
            distance: [h, v, h, v],
        }
    }

    fn read_blocks(&self, nodes: &mut dyn Iterator<Item = &Node>, around: &Around, out: &mut Vec<Block>, frames: &mut Vec<Frame>) {
        if around.depth > DEEPEST {
            return;
        }
        for node in nodes {
            match &*node.name {
                "p" => {
                    let paragraph = Block::Paragraph(Box::new(self.paragraph(node, around)));
                    if let Some(place) = node.at(&["pPr", "framePr"]) {
                        // Neighbours with the same place are in one frame.
                        match frames.last_mut().filter(|f| f.0 == *place) {
                            Some(f) => f.1.push(paragraph),
                            None => frames.push(Frame(place.clone(), vec![paragraph])),
                        }
                        continue;
                    }
                    out.push(paragraph);
                    if !frames.is_empty() {
                        self.hang(frames, around, out);
                    }
                }
                "tbl" => out.extend(self.table(node, around).map(Block::Table)),
                "sdt" => {
                    let inner = node.child("sdtContent");
                    self.read_blocks(&mut inner.into_iter().flat_map(|c| &c.children), around, out, frames);
                }
                "customXml" | "ins" | "moveTo" | "txbxContent" => {
                    self.read_blocks(&mut node.children.iter(), around, out, frames);
                }
                "AlternateContent" => self.read_blocks(&mut crate::art::choice(node), around, out, frames),
                "oMathPara" | "oMath" => {
                    let mut p = Node::default();
                    p.children.push(node.clone());
                    out.push(Block::Paragraph(Box::new(self.paragraph(&p, around))));
                }
                _ => {}
            }
        }
    }

    /// The looks of a paragraph and of its letters before anything is said in
    /// the paragraph itself, then the paragraph itself.
    fn format(&self, p: &Node, around: &Around) -> (Format, Look, Option<String>) {
        let mut format = Format { widows: true, ..Default::default() };
        format.rule.every = self.tab;
        format.rule.tight = self.modern;
        let mut look = Look::default();
        let own = p.child("pPr");
        if let Some(d) = &self.styles.paragraph {
            format.apply(d);
        }
        if let Some(d) = &self.styles.run {
            apply_run(&mut look, d, &self.theme);
        }
        around.paragraph.iter().for_each(|n| format.apply(n));
        around.run.iter().for_each(|n| apply_run(&mut look, n, &self.theme));
        let level = |format: &mut Format| {
            let level = format.list.as_ref().and_then(|(list, level)| self.lists.level(list, *level));
            // The level knows its list, but does not tell another one.
            let list = format.list.clone();
            if let Some(ppr) = level.and_then(|l| l.child("pPr")) {
                format.apply(ppr);
            }
            format.list = list;
        };
        let named = own.and_then(|n| n.val("pStyle"));
        let mut chain = self.styles.chain(named);
        if chain.is_empty() {
            chain = self.styles.chain(self.styles.usual_paragraph.as_deref());
        }
        let id = chain.last().and_then(|s| s.attr("styleId")).map(str::to_string);
        for style in &chain {
            if let Some(ppr) = style.child("pPr") {
                if let Some(num) = ppr.child("numPr") {
                    let only = Node::parent("pPr", num.clone());
                    format.apply(&only);
                    // The level may be found by the style that belongs to it.
                    if let (Some((list, l)), None, Some(id)) = (&mut format.list, num.child("ilvl"), style.attr("styleId")) {
                        let linked = (0..9).find(|n| self.lists.level(list, *n).and_then(|v| v.val("pStyle")) == Some(id));
                        *l = linked.unwrap_or(*l);
                    }
                    level(&mut format);
                }
                format.apply(ppr);
            }
            if let Some(rpr) = style.child("rPr") {
                apply_run(&mut look, rpr, &self.theme);
            }
        }
        if let Some(ppr) = own {
            if let Some(num) = ppr.child("numPr") {
                let only = Node::parent("pPr", num.clone());
                format.apply(&only);
                if num.val("numId") == Some("0") {
                    format.rule.left = 0.0;
                    format.rule.first = 0.0;
                }
                level(&mut format);
            }
            format.apply(ppr);
        }
        (format, look, id)
    }

    fn paragraph(&self, p: &Node, around: &Around) -> Paragraph {
        let (mut format, look, style) = self.format(p, around);
        let mut reading = Reading { base: look.clone(), pieces: Vec::new(), anchors: Vec::new(), stops: Vec::new(), formula: false };
        // How the end of the paragraph looks is important for empty ones.
        let mut last = look;
        if let Some(rpr) = p.at(&["pPr", "rPr"]) {
            apply_run(&mut last, rpr, &self.theme);
        }
        self.inline(&p.children, around, &mut reading);
        let mut label = None;
        if let Some((list, level)) = &format.list {
            let hidden = is_true(p.at(&["pPr", "rPr"]), "vanish") && reading.pieces.is_empty();
            if let (Some(text), Some(node)) = (self.lists.next(list, *level).filter(|_| !hidden), self.lists.level(list, *level)) {
                let mut look = Look { underline: false, ..last.clone() };
                if let Some(rpr) = node.child("rPr") {
                    apply_run(&mut look, rpr, &self.theme);
                }
                let look = Rc::new(look);
                let mut pieces = Vec::new();
                match node.child("lvlPicBulletId") {
                    Some(_) => pieces.push(Piece::Text("•".into(), look.clone())),
                    None => pieces.push(Piece::Text(text.as_str().into(), look.clone())),
                }
                match node.val("suff").unwrap_or("tab") {
                    _ if text.is_empty() && node.val("numFmt") == Some("none") => {}
                    "tab" => pieces.push(Piece::Tab(look.clone())),
                    "space" => pieces.push(Piece::Text(" ".into(), look.clone())),
                    _ => {}
                }
                let align = match node.val("lvlJc") {
                    Some("right" | "end") => Align::Right,
                    Some("center") => Align::Center,
                    _ => Align::Left,
                };
                label = Some((pieces, align));
            }
        }
        if reading.formula {
            format.rule.align = Align::Center;
        }
        format.rule.tabs.append(&mut reading.stops);
        let label = label.as_ref().map(|(p, a)| (&p[..], *a));
        let shaped = Shaped::new(self.fonts, &reading.pieces, &Rc::new(last), format.rule.clone(), label);
        Paragraph { shaped, format, style, anchors: reading.anchors, joined: [false; 2], stays: !self.split, given: 0.0 }
    }

    /// Reads runs and what they may be wrapped in.
    fn inline(&self, nodes: &[Node], around: &Around, out: &mut Reading) {
        for node in nodes {
            match &*node.name {
                "r" => self.run(node, around, out),
                "hyperlink" | "ins" | "moveTo" | "smartTag" | "customXml" | "bdo" | "dir" => {
                    self.inline(&node.children, around, out);
                }
                "sdt" => self.inline(node.child("sdtContent").map_or(&[], |c| &c.children), around, out),
                "fldSimple" => {
                    self.fields.borrow_mut().push(Field { code: node.attr("instr").unwrap_or("").into(), ..Default::default() });
                    let look = Rc::new(out.base.clone());
                    self.show_field(around, &look, out);
                    self.inline(&node.children, around, out);
                    self.fields.borrow_mut().pop();
                }
                "oMath" => self.formula(node, false, out),
                "oMathPara" => {
                    out.formula |= out.pieces.is_empty();
                    self.formula(node, true, out);
                }
                "AlternateContent" => {
                    let nodes: Vec<Node> = crate::art::choice(node).cloned().collect();
                    self.inline(&nodes, around, out);
                }
                _ => {}
            }
        }
    }

    /// The result of a field begins; some are written anew.
    fn show_field(&self, around: &Around, look: &Rc<Look>, out: &mut Reading) {
        let mut fields = self.fields.borrow_mut();
        let Some(field) = fields.last_mut() else { return };
        field.shown = true;
        let name = field.code.split_whitespace().next().unwrap_or("").to_uppercase();
        let text = match (name.as_str(), around.page) {
            ("PAGE", Some((page, _))) => page.to_string(),
            ("NUMPAGES" | "SECTIONPAGES", Some((_, count))) => count.to_string(),
            _ => return,
        };
        field.replaced = true;
        out.pieces.push(Piece::Text(text.into(), look.clone()));
    }

    /// The looks of a run.
    fn look(&self, rpr: Option<&Node>, base: &Look) -> Look {
        let mut look = base.clone();
        let Some(rpr) = rpr else { return look };
        let chain = self.styles.chain(rpr.val("rStyle"));
        if !chain.is_empty() {
            let (bold, italic) = (look.bold, look.italic);
            (look.bold, look.italic) = (false, false);
            chain.iter().filter_map(|s| s.child("rPr")).for_each(|n| apply_run(&mut look, n, &self.theme));
            // Bold letters in a bold style are not bold.
            look.bold ^= bold;
            look.italic ^= italic;
        }
        apply_run(&mut look, rpr, &self.theme);
        look
    }

    fn run(&self, r: &Node, around: &Around, out: &mut Reading) {
        let rpr = r.child("rPr");
        let mut look = self.look(rpr, &out.base);
        let backwards = is_true(rpr, "rtl");
        look.other.backwards = Some(backwards);
        let look = Rc::new(if backwards { look.other() } else { look });
        let hidden = is_true(rpr, "vanish");
        for node in &r.children {
            // What a field consists of is not shown.
            if let "fldChar" | "instrText" = &*node.name {
                match node.attr("fldCharType") {
                    Some("begin") => {
                        self.fields.borrow_mut().push(Field::default());
                        if let Some(check) = node.at(&["ffData", "checkBox"]) {
                            let on = check.flag("checked").or(check.flag("default")).unwrap_or(false);
                            out.pieces.push(Piece::Text(if on { "☒" } else { "☐" }.into(), look.clone()));
                        }
                    }
                    Some("separate") => self.show_field(around, &look, out),
                    Some("end") => {
                        if self.fields.borrow().last().is_some_and(|f| !f.shown) {
                            self.show_field(around, &look, out);
                        }
                        self.fields.borrow_mut().pop();
                    }
                    _ => {
                        if let Some(field) = self.fields.borrow_mut().last_mut() {
                            field.code += &node.text;
                        }
                    }
                }
                continue;
            }
            if hidden || self.fields.borrow().iter().any(|f| !f.shown || f.replaced) {
                continue;
            }
            self.run_part(node, around, &look, out);
        }
    }

    fn run_part(&self, node: &Node, around: &Around, look: &Rc<Look>, out: &mut Reading) {
        let text = |out: &mut Reading, text: &str| {
            if !text.is_empty() {
                out.pieces.push(Piece::Text(text.into(), look.clone()));
            }
        };
        match &*node.name {
            "t" => {
                let kept = node.attr("space") == Some("preserve");
                // Line breaks in the file are only spaces.
                let line = node.text.replace(['\n', '\r', '\t'], " ");
                text(out, if kept { &line } else { line.trim() });
            }
            "tab" => out.pieces.push(Piece::Tab(look.clone())),
            "ptab" => {
                let (align, at) = match node.attr("alignment") {
                    Some("center") => (Align::Center, around.width / 2.0),
                    Some("right") => (Align::Right, around.width),
                    _ => (Align::Left, 0.0),
                };
                if at > 0.0 {
                    out.stops.push(Stop { at, align, leader: None });
                    out.pieces.push(Piece::Tab(look.clone()));
                }
            }
            "cr" => out.pieces.push(Piece::Break(End::Line, look.clone())),
            "br" => {
                let end = match node.attr("type") {
                    Some("page") => End::Page,
                    Some("column") => End::Column,
                    _ => End::Line,
                };
                out.pieces.push(Piece::Break(end, look.clone()));
            }
            "noBreakHyphen" => text(out, "\u{2011}"),
            "softHyphen" => text(out, "\u{ad}"),
            "sym" => {
                let c = node.attr("char").and_then(|c| u32::from_str_radix(c, 16).ok()).and_then(char::from_u32);
                if let Some(c) = c {
                    let font = node.attr("font").map_or(look.font.clone(), |f| f.into());
                    let look = Look { font, ..(**look).clone() };
                    out.pieces.push(Piece::Text(c.to_string().into(), Rc::new(look)));
                }
            }
            "footnoteReference" | "endnoteReference" => {
                let kind = (&*node.name == "endnoteReference") as usize;
                let Some(id) = node.attr("id").filter(|id| self.notes[kind].contains_key(*id)) else { return };
                let mut used = self.used.borrow_mut();
                let number = self.counts[kind].get() + 1;
                self.counts[kind].set(number);
                used.push((kind, id.to_string()));
                let look = Look { script: 1, ..(**look).clone() };
                let sign = if kind == 0 { number.to_string() } else { numbers::write(number as i32, "lowerRoman") };
                out.pieces.push(Piece::Text(sign.into(), Rc::new(look)));
                if kind == 0 {
                    out.pieces.push(Piece::Mark(used.len() - 1));
                }
            }
            "footnoteRef" | "endnoteRef" => {
                let look = Look { script: 1, ..(**look).clone() };
                let number = around.note.unwrap_or(1);
                let sign = if &*node.name == "footnoteRef" { number.to_string() } else { numbers::write(number as i32, "lowerRoman") };
                out.pieces.push(Piece::Text(sign.into(), Rc::new(look)));
            }
            "ruby" => self.inline(node.child("rubyBase").map_or(&[], |b| &b.children), around, out),
            "drawing" | "pict" | "object" => {
                for drawn in self.drawing(node, around) {
                    match drawn {
                        Drawn::Inline(mut object) => {
                            // Formulas are moved down so that they fit into the line.
                            object.height += look.raise;
                            object.depth -= look.raise;
                            out.pieces.push(Piece::Object(Rc::new(object)));
                        }
                        Drawn::Anchor(anchor) => out.anchors.push(anchor),
                    }
                }
            }
            "AlternateContent" => crate::art::choice(node).for_each(|n| self.run_part(n, around, look, out)),
            _ => {}
        }
    }

    /// Letters of a formula are written like other text, so that a line may end
    /// between them; everything else is drawn.
    fn formula(&self, node: &Node, display: bool, out: &mut Reading) {
        let math = Math { fonts: self.fonts, color: out.base.color, display };
        for part in &node.children {
            let rpr = part.children.iter().rev().find(|c| c.is("rPr") && c.child("sty").is_none());
            let look = self.look(rpr, &out.base);
            match &*part.name {
                "r" => {
                    for (text, italic) in split(part) {
                        let look = Look { font: "Cambria".into(), italic, script: 0, ..look.clone() };
                        out.pieces.push(Piece::Text(text.into(), Rc::new(look)));
                    }
                }
                "oMath" => self.formula(part, display, out),
                name if name.ends_with("Pr") => {}
                _ => out.pieces.push(Piece::Object(Rc::new(math.object(part, out.base.size)))),
            }
        }
    }

    fn table(&self, tbl: &Node, around: &Around) -> Option<Table> {
        let own = tbl.child("tblPr");
        let mut chain = self.styles.chain(own.and_then(|p| p.val("tblStyle")));
        if chain.is_empty() {
            chain = self.styles.chain(self.styles.usual_table.as_deref());
        }
        // All properties of the table, the weakest ones first.
        let all: Vec<&Node> = chain.iter().filter_map(|s| s.child("tblPr")).chain(own).collect();
        let last = |name: &str| all.iter().rev().find_map(|p| p.child(name));
        let mut margins = [5.4, 0.0, 5.4, 0.0];
        for m in all.iter().filter_map(|p| p.child("tblCellMar")) {
            read_margins(m, &mut margins);
        }
        // Top, left, bottom, right, then between the rows and the columns.
        let mut borders: [Option<Border>; 6] = Default::default();
        for b in all.iter().filter_map(|p| p.child("tblBorders")) {
            read_borders(b, &mut borders);
        }
        let look = own.and_then(|p| p.child("tblLook"));
        let bits = look.and_then(|l| u32::from_str_radix(l.attr("val")?, 16).ok()).unwrap_or(0x04a0);
        let has = |name: &str, bit: u32| {
            let own = look.and_then(|l| l.attr(name));
            own.map_or(bits & bit != 0, |v| matches!(v, "1" | "true" | "on"))
        };
        let looks = Looks {
            first_row: has("firstRow", 0x20),
            last_row: has("lastRow", 0x40),
            first_column: has("firstColumn", 0x80),
            last_column: has("lastColumn", 0x100),
            rows: !has("noHBand", 0x200),
            columns: !has("noVBand", 0x400),
            band: |name: &str| all.iter().rev().find_map(|p| p.child(name)?.number("val")).unwrap_or(1.0).max(1.0) as usize,
        };

        let mut nodes: Vec<&Node> = Vec::new();
        collect(tbl, "tr", &mut nodes);
        let grid: Vec<f32> =
            tbl.child("tblGrid").into_iter().flat_map(|g| g.all("gridCol")).map(|c| attribute(Some(c), "w", 0.0).max(0.0)).collect();
        let mut table = Table { columns: grid, rows: Vec::new(), left: 0.0, align: Align::Left, backwards: false };
        table.backwards = own.and_then(|p| p.flag("bidiVisual")) == Some(true);
        let count = nodes.len();
        // Cells are read when the widths are known, so the places come first.
        let mut places: Vec<Vec<(&Node, usize, usize)>> = Vec::new();
        for tr in &nodes {
            let skipped = |name| tr.child("trPr").and_then(|p| p.val(name)).and_then(|v| v.parse().ok()).unwrap_or(0usize);
            let mut column = skipped("gridBefore").min(200);
            let mut cells: Vec<&Node> = Vec::new();
            collect(tr, "tc", &mut cells);
            let row = cells.into_iter().map(|tc| {
                let span = tc.child("tcPr").and_then(|p| p.val("gridSpan")).and_then(|v| v.parse().ok()).unwrap_or(1usize).clamp(1, 200);
                column += span;
                (tc, column - span, span)
            });
            places.push(row.collect());
        }
        let columns = places.iter().flatten().map(|p| p.1 + p.2).max()?;
        // In old documents the text of the cells is as wide as the other text.
        let area = around.width + if self.modern || around.depth > 0 { 0.0 } else { margins[0] + margins[2] };
        self.widths(&mut table.columns, &places, columns, last("tblW"), area);

        for (r, (tr, cells)) in nodes.iter().zip(&places).enumerate() {
            let trpr = tr.child("trPr");
            let height = trpr.and_then(|p| p.child("trHeight"));
            let mut row = Row {
                height: attribute(height, "val", 0.0).clamp(0.0, 5000.0),
                exact: height.is_some_and(|h| h.attr("hRule") == Some("exact")),
                header: is_true(trpr, "tblHeader") && r == table.rows.iter().take_while(|r| r.header).count(),
                whole: is_true(trpr, "cantSplit"),
                ..Default::default()
            };
            for &(tc, column, span) in cells {
                let kinds = looks.kinds(r, count, column, span, columns);
                // The parts of the styles that are for this cell.
                let parts: Vec<&Node> = kinds
                    .iter()
                    .flat_map(|k| chain.iter().flat_map(|s| s.all("tblStylePr")).filter(move |p| p.attr("type") == Some(*k)))
                    .collect();
                let base = chain.iter().copied();
                let from = |name: &'static str| base.clone().chain(parts.iter().copied()).filter_map(move |s| s.child(name));
                let tcpr = tc.child("tcPr");
                let mut cell = Cell_ {
                    blocks: Vec::new(),
                    column,
                    span,
                    merge: match tcpr.and_then(|p| p.child("vMerge")) {
                        None => Merge::None,
                        Some(m) if m.attr("val") == Some("restart") => Merge::Start,
                        Some(_) => Merge::Continue,
                    },
                    margins,
                    borders: Default::default(),
                    shade: None,
                    align: Align::Left,
                    turn: 0.0,
                };
                let (top, bottom) = (r == 0, r + 1 == count);
                let (left, right) = (column == 0, column + span >= columns);
                let mut lines = borders.clone();
                let sets = from("tcPr").filter_map(|p| p.child("tcBorders"));
                for set in sets.chain(parts.iter().filter_map(|p| p.at(&["tblPr", "tblBorders"]))) {
                    read_borders(set, &mut lines);
                }
                let pick = |outer: usize, inner: usize, edge: bool| if edge { lines[outer].clone() } else { lines[inner].clone() };
                // Parts of the style are drawn around groups of cells.
                let edge = |kind: &str, side: usize| {
                    parts.iter().filter(|p| p.attr("type") == Some(kind)).filter_map(|p| p.at(&["tcPr", "tcBorders"])).any(|b| b.child(SIDES[side]).is_some())
                };
                let head = edge("firstRow", 2) && r == 0;
                cell.borders = [pick(0, 4, top || edge("lastRow", 0) && bottom), pick(1, 5, left), pick(2, 4, bottom || head), pick(3, 5, right)];
                if let Some(set) = tcpr.and_then(|p| p.child("tcBorders")) {
                    let mut all: [Option<Border>; 6] = Default::default();
                    all[..4].clone_from_slice(&cell.borders);
                    read_borders(set, &mut all);
                    cell.borders.clone_from_slice(&all[..4]);
                }
                for p in from("tcPr").chain(tcpr) {
                    if let Some(m) = p.child("tcMar") {
                        read_margins(m, &mut cell.margins);
                    }
                    cell.shade = shade(p.child("shd")).unwrap_or(cell.shade);
                    if let Some(v) = p.val("vAlign") {
                        cell.align = match v {
                            "center" => Align::Center,
                            "bottom" => Align::Right,
                            _ => Align::Left,
                        };
                    }
                    if let Some(v) = p.val("textDirection") {
                        cell.turn = match v {
                            "btLr" | "tbLrV" => -90.0,
                            "tbRl" | "tbRlV" | "rl" => 90.0,
                            _ => 0.0,
                        };
                    }
                }
                let wide: f32 = table.columns[column..column + span].iter().sum();
                let run: Vec<&Node> = around.run.iter().copied().chain(from("rPr")).collect();
                let paragraph: Vec<&Node> = around.paragraph.iter().copied().chain(from("pPr")).collect();
                let inner = Around {
                    width: (wide - cell.margins[0] - cell.margins[2]).max(4.0),
                    run: &run,
                    paragraph: &paragraph,
                    depth: around.depth + 1,
                    ..*around
                };
                if cell.merge != Merge::Continue {
                    cell.blocks = self.blocks(&mut tc.children.iter(), &inner);
                    // An empty cell may ask not to make its row higher.
                    let nothing = |b: &Block| matches!(b, Block::Paragraph(p) if p.shaped.as_ref().is_none_or(|s| s.is_empty()) && p.anchors.is_empty());
                    if is_true(tcpr, "hideMark") && cell.blocks.iter().all(nothing) {
                        cell.blocks.clear();
                    }
                }
                row.cells.push(cell);
            }
            table.rows.push(row);
        }

        let indent = last("tblInd").filter(|i| i.attr("type") != Some("pct"));
        table.left = attribute(indent, "w", 0.0) - if self.modern || around.depth > 0 { 0.0 } else { margins[0] };
        let floating = own.and_then(|p| p.child("tblpPr"));
        table.align = match last("jc").and_then(|j| j.attr("val")).or(floating.and_then(|f| f.attr("tblpXSpec"))) {
            Some("center") => Align::Center,
            Some("right" | "end") => Align::Right,
            _ => Align::Left,
        };
        Some(table)
    }

    /// Finds out how wide the columns are. What Word wrote there is right,
    /// other programs often do not care.
    fn widths(&self, columns: &mut Vec<f32>, places: &[Vec<(&Node, usize, usize)>], count: usize, whole: Option<&Node>, area: f32) {
        let given = columns.len();
        columns.resize(count, 0.0);
        let share = |n: Option<&Node>| {
            let text = n?.attr("w")?;
            let percent = text.strip_suffix('%').and_then(|t| t.parse::<f32>().ok()).map(|v| v / 100.0);
            percent.or_else(|| n.filter(|n| n.attr("type") == Some("pct")).and_then(|n| n.number("w")).map(|v| v / 5000.0))
        };
        // The widths of the cells that are not joined with others.
        let mut cells = vec![0f32; count];
        for &(tc, column, span) in places.iter().flatten() {
            let w = tc.child("tcPr").and_then(|p| p.child("tcW"));
            if span == 1 && cells[column] == 0.0 {
                cells[column] = match (share(w), w.and_then(|w| w.attr("type"))) {
                    (Some(s), _) => s * area,
                    (None, Some("auto" | "nil")) => 0.0,
                    _ => attribute(w, "w", 0.0),
                };
            }
        }
        let known = |c: &[f32]| c.iter().all(|w| *w > 1.0);
        let equal = given > 1 && columns.windows(2).all(|w| (w[0] - w[1]).abs() < 0.1);
        if known(&cells) && (!known(columns) || equal || given != count) {
            *columns = cells;
        } else if !known(columns) {
            let sum: f32 = columns.iter().sum();
            let empty = columns.iter().filter(|w| **w <= 1.0).count();
            let rest = ((area - sum) / empty as f32).max(area / count as f32 / 2.0);
            columns.iter_mut().filter(|w| **w <= 1.0).for_each(|w| *w = rest);
        }
        let sum: f32 = columns.iter().sum();
        let wanted = share(whole).map(|s| s * area).or_else(|| {
            twips(whole.filter(|w| w.attr("type") != Some("auto")), "w").filter(|w| *w > 1.0 && (w / sum - 1.0).abs() > 0.05)
        });
        // A table with a wrong grid must not become wider than any paper.
        let wanted = wanted.unwrap_or(sum).min(area * 3.0).max(4.0);
        columns.iter_mut().for_each(|w| *w = (*w * wanted / sum).max(1.0));
    }
}

/// Which parts of the style of a table are used.
struct Looks<F> {
    first_row: bool,
    last_row: bool,
    first_column: bool,
    last_column: bool,
    rows: bool,
    columns: bool,
    band: F,
}

impl<F: Fn(&str) -> usize> Looks<F> {
    /// The parts for one cell, the weakest first.
    fn kinds(&self, row: usize, rows: usize, column: usize, span: usize, columns: usize) -> Vec<&'static str> {
        let mut out = vec!["wholeTable"];
        let (top, bottom) = (self.first_row && row == 0, self.last_row && row + 1 == rows && rows > 1);
        let (left, right) = (self.first_column && column == 0, self.last_column && column + span >= columns);
        if self.columns && !left && !right {
            let n = (column - self.first_column.min(column > 0) as usize) / (self.band)("tblStyleColBandSize");
            out.push(if n % 2 == 0 { "band1Vert" } else { "band2Vert" });
        }
        if self.rows && !top && !bottom {
            let n = (row - self.first_row as usize) / (self.band)("tblStyleRowBandSize");
            out.push(if n % 2 == 0 { "band1Horz" } else { "band2Horz" });
        }
        for (is, kind) in [
            (left, "firstCol"),
            (right, "lastCol"),
            (top, "firstRow"),
            (bottom, "lastRow"),
            (top && left, "nwCell"),
            (top && right, "neCell"),
            (bottom && left, "swCell"),
            (bottom && right, "seCell"),
        ] {
            if is {
                out.push(kind);
            }
        }
        out
    }
}

/// Rows and cells may be wrapped in other elements.
fn collect<'n>(node: &'n Node, name: &str, out: &mut Vec<&'n Node>) {
    for child in &node.children {
        match &*child.name {
            n if n == name => out.push(child),
            "sdt" | "sdtContent" | "customXml" | "ins" | "moveTo" => collect(child, name, out),
            _ => {}
        }
    }
}

const SIDES: [&str; 6] = ["top", "left", "bottom", "right", "insideH", "insideV"];

fn read_borders(node: &Node, out: &mut [Option<Border>; 6]) {
    for (line, name) in out.iter_mut().zip(SIDES) {
        let other = match name {
            "left" => "start",
            "right" => "end",
            n => n,
        };
        if let Some(b) = border(node.child(name).or(node.child(other))) {
            *line = b;
        }
    }
}

fn read_margins(node: &Node, out: &mut [f32; 4]) {
    for (i, names) in [["left", "start"], ["top", "top"], ["right", "end"], ["bottom", "bottom"]].into_iter().enumerate() {
        if let Some(v) = twips(node.child(names[0]).or(node.child(names[1])), "w") {
            out[i] = v.clamp(0.0, 500.0);
        }
    }
}

/// Neighbours of the same style may stand without a space and have borders in
/// common.
fn settle(blocks: &mut [Block], sum: bool, inside: bool) {
    // The spaces of web pages are only between paragraphs.
    if let Some(Block::Paragraph(p)) = blocks.first_mut().filter(|_| inside) {
        if p.format.auto[0] {
            p.format.before = 0.0;
        }
    }
    if let Some(Block::Paragraph(p)) = blocks.last_mut().filter(|_| inside) {
        if p.format.auto[1] {
            p.format.after = 0.0;
        }
    }
    for i in 1..blocks.len() {
        let (a, b) = blocks.split_at_mut(i);
        let (Block::Paragraph(a), Block::Paragraph(b)) = (&mut a[i - 1], &mut b[0]) else { continue };
        if a.style == b.style {
            if a.format.contextual {
                a.format.after = 0.0;
            }
            if b.format.contextual {
                b.format.before = 0.0;
            }
        }
        if a.format.list.is_some() && b.format.list.is_some() {
            if a.format.auto[1] {
                a.format.after = 0.0;
            }
            if b.format.auto[0] {
                b.format.before = 0.0;
            }
        }
        // Only the larger one of two spaces counts, unless the document says so.
        b.given = if sum { 0.0 } else { a.format.after };
        let boxed = a.format.borders.iter().any(Option::is_some);
        let sides = |p: &Paragraph| (p.format.rule.left, p.format.rule.right);
        if boxed && a.format.borders == b.format.borders && sides(a) == sides(b) {
            a.joined[1] = true;
            b.joined[0] = true;
        }
    }
}
