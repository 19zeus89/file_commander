//! Presentations: every slide becomes a page.

use crate::art::{self, Art, Host, Place, Space, Theme, UNIT};
use crate::body::Body;
use crate::draw::{Matrix, Op, Path};
use crate::fonts::Fonts;
use crate::geometry::text_area;
use crate::package::{of_kind, Links, Package};
use crate::xml::Node;
use crate::{chart, Page, Paper, Trouble};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// A slide or what it is based on.
struct Layer {
    root: Node,
    links: Links,
}

/// Slides with the same master have a lot in common.
struct Master {
    layer: Layer,
    theme: Theme,
    map: HashMap<String, String>,
}

fn color_map(node: &Node) -> HashMap<String, String> {
    let names = ["bg1", "tx1", "bg2", "tx2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "hlink", "folHlink"];
    names.iter().filter_map(|n| Some((n.to_string(), node.attr(n)?.to_string()))).collect()
}

struct Show<'a> {
    package: &'a Package,
    fonts: &'a Fonts,
    /// The styles for text without any others.
    text: Option<Node>,
    tables: Option<Node>,
}

pub fn read(package: Package, stop: &dyn Fn() -> bool) -> Result<Paper, Trouble> {
    let part = package.main().filter(|p| package.has(p)).unwrap_or("ppt/presentation.xml".into());
    let root = package.xml(&part).ok_or(Trouble::Damaged)?;
    let links = package.links(&part);
    let size = root.child("sldSz");
    let side = |name: &str, usual: f32| size.and_then(|s| s.number(name)).map_or(usual, |v| (v / UNIT).clamp(36.0, 10_000.0));
    let (width, height) = (side("cx", 960.0), side("cy", 540.0));
    let first = root.number("firstSlideNum").unwrap_or(1.0) as i32;
    let slides: Vec<&str> = root
        .child("sldIdLst")
        .into_iter()
        .flat_map(|l| l.all("sldId"))
        .filter_map(|s| links.get(s.link("id")?).map(|l| l.target.as_str()))
        .collect();
    let fonts = Fonts::default();
    // Templates are often empty, this is no mistake.
    if slides.is_empty() {
        let (theme, map, links) = (Theme::new(None), HashMap::new(), Links::new());
        let art = Art { package: &package, fonts: &fonts, theme: &theme, map: &map, links: &links };
        let text = crate::format::tr("The presentation has no slides");
        let (text, _) = crate::body::label(&art, &text, 18.0, false, crate::draw::BLACK);
        return Ok(Paper::new(vec![Page { width, height, ops: vec![Op::moved(36.0, 36.0, text)] }], package));
    }
    let show = Show {
        package: &package,
        fonts: &fonts,
        text: root.child("defaultTextStyle").cloned(),
        tables: of_kind(&links, "tableStyles").and_then(|p| package.xml(p)),
    };
    let mut masters: HashMap<String, Rc<Master>> = HashMap::new();
    let mut layouts: HashMap<String, Rc<Layer>> = HashMap::new();
    let (mut pages, mut guessed) = (Vec::new(), Vec::new());
    for (i, part) in slides.into_iter().enumerate() {
        if stop() {
            return Err(Trouble::Unreadable);
        }
        // A broken slide must not hide the others.
        let guess = Guess::new(width, height);
        let ops = show.slide(part, first + i as i32, &guess, &mut masters, &mut layouts);
        if guess.needed.get() {
            guessed.push(i + 1);
        }
        pages.push(Page { width, height, ops: ops.unwrap_or_default() });
    }
    drop(show);
    Ok(Paper { guessed, ..Paper::new(pages, package) })
}

impl Show<'_> {
    fn layer(&self, part: &str) -> Option<Layer> {
        Some(Layer { root: self.package.xml(part)?, links: self.package.links(part) })
    }

    fn slide(
        &self,
        part: &str,
        number: i32,
        guess: &Guess,
        masters: &mut HashMap<String, Rc<Master>>,
        layouts: &mut HashMap<String, Rc<Layer>>,
    ) -> Option<Vec<Op>> {
        let (width, height) = guess.page;
        let slide = self.layer(part)?;
        let layout = of_kind(&slide.links, "slideLayout").and_then(|part| {
            if !layouts.contains_key(part) {
                layouts.insert(part.into(), Rc::new(self.layer(part)?));
            }
            layouts.get(part).cloned()
        });
        let empty = Links::new();
        let master = of_kind(layout.as_ref().map_or(&empty, |l| &l.links), "slideMaster").and_then(|part| {
            if !masters.contains_key(part) {
                let layer = self.layer(part)?;
                let theme = of_kind(&layer.links, "theme").and_then(|t| self.package.xml(t));
                let map = layer.root.child("clrMap").map(color_map).unwrap_or_default();
                masters.insert(part.into(), Rc::new(Master { theme: Theme::new(theme.as_ref()), map, layer }));
            }
            masters.get(part).cloned()
        });
        let master = master.unwrap_or_else(|| {
            let layer = Layer { root: Node::default(), links: Links::new() };
            Rc::new(Master { layer, theme: Theme::new(None), map: HashMap::new() })
        });
        // The slide or its layout may use the colours in another way.
        let other = |l: &Layer| l.root.at(&["clrMapOvr", "overrideClrMapping"]).map(color_map);
        let map = other(&slide).or_else(|| other(layout.as_ref()?)).unwrap_or_else(|| master.map.clone());

        let number = number.to_string();
        let mut layers: Vec<&Layer> = vec![&slide];
        layers.extend(layout.as_deref());
        layers.push(&master.layer);
        let mut ops = Vec::new();
        let paper = Rc::new(Path::rect(0.0, 0.0, width, height));
        for layer in &layers {
            let Some(bg) = layer.root.at(&["cSld", "bg"]) else { continue };
            let art = Art { package: self.package, fonts: self.fonts, theme: &master.theme, map: &map, links: &layer.links };
            let fill = match (bg.child("bgPr"), bg.child("bgRef")) {
                (Some(own), _) => art.fill(own, None, None),
                (_, Some(r)) => art.styled(r.number("idx").unwrap_or(0.0) as usize, art.color(r, None)),
                _ => None,
            };
            if let Some(fill) = fill {
                ops.extend(art::paint(&fill, &paper, width, height));
                break;
            }
        }
        // The shapes of the master are seen unless somebody hides them.
        let shows = |l: &Layer| !matches!(l.root.attr("showMasterSp"), Some("0" | "false"));
        let count = match layout.as_deref() {
            _ if !shows(&slide) => 1,
            Some(l) if !shows(l) => 2,
            _ => layers.len(),
        };
        for n in (0..count).rev() {
            let page = Slide { show: self, master: &master, map: &map, layers: &layers[n..], number: &number, own: n == 0, guess };
            if let Some(tree) = layers[n].root.at(&["cSld", "spTree"]) {
                ops.extend(art::tree(&page, &mut tree.children.iter(), &Space::PAGE, None));
            }
        }
        Some(vec![Op::Group(Matrix::ONE, Some(paper), ops.into())])
    }
}

struct Slide<'s> {
    show: &'s Show<'s>,
    master: &'s Master,
    map: &'s HashMap<String, String>,
    /// The layer that is drawn and those below it.
    layers: &'s [&'s Layer],
    number: &'s str,
    /// It is the slide itself and not its layout or master.
    own: bool,
    guess: &'s Guess,
}

/// Finds places for texts and tables of a slide that have none in the file, nor in
/// what the slide is based on.
struct Guess {
    page: (f32, f32),
    needed: Cell<bool>,
    /// From where to where something is on the slide already.
    taken: RefCell<Option<Vec<(f32, f32)>>>,
}

impl Guess {
    fn new(width: f32, height: f32) -> Guess {
        Guess { page: (width, height), needed: Cell::new(false), taken: Default::default() }
    }

    /// The highest free strip, as wide as the slide. `there` tells what has a place.
    fn find(&self, height: f32, there: impl FnOnce() -> Vec<(f32, f32)>) -> Place {
        self.needed.set(true);
        let (w, h) = self.page;
        let (edge, gap) = (h * 0.05, h * 0.02);
        let height = height.min(h - 2.0 * edge);
        let mut taken = self.taken.borrow_mut();
        let taken = taken.get_or_insert_with(there);
        let mut y = edge;
        while let Some(t) = taken.iter().filter(|t| t.0 < y + height && t.1 > y).max_by(|a, b| a.1.total_cmp(&b.1)) {
            y = t.1 + gap;
        }
        // Over something else is better than not at all.
        let y = y.min(h - edge - height);
        taken.push((y, y + height));
        Place { x: w * 0.05, y, w: w * 0.9, h: height, turn: 0.0, flip_h: false, flip_v: false }
    }
}

/// The kind and the number of a placeholder.
fn placeholder(shape: &Node) -> Option<(&str, Option<&str>)> {
    let ph = shape.children.iter().find_map(|c| c.at(&["nvPr", "ph"]))?;
    Some((ph.attr("type").unwrap_or("obj"), ph.attr("idx")))
}

fn has_text(body: &Node) -> bool {
    body.is("t") && !body.text.trim().is_empty() || body.children.iter().any(has_text)
}

/// Titles and bodies have several names.
fn general(kind: &str) -> &str {
    match kind {
        "ctrTitle" => "title",
        "subTitle" | "obj" | "tbl" | "chart" | "dgm" | "media" | "clipArt" | "pic" => "body",
        k => k,
    }
}

impl Slide<'_> {
    /// The placeholders of the layout and the master that a shape is based on.
    fn bases(&self, shape: &Node) -> Vec<&Node> {
        let Some((kind, idx)) = placeholder(shape) else { return Vec::new() };
        let mut kind = kind.to_string();
        let mut idx = idx.map(str::to_string);
        let mut out: Vec<&Node> = Vec::new();
        for (n, layer) in self.layers[1..].iter().enumerate() {
            let shapes = || layer.root.at(&["cSld", "spTree"]).into_iter().flat_map(|t| &t.children);
            let all = || shapes().filter_map(|s| Some((s, placeholder(s)?)));
            // The number is what counts in a layout, in the master the kind.
            let last = n + 1 == self.layers.len() - 1;
            let by_number = all().find(|(_, p)| idx.is_some() && p.1 == idx.as_deref()).filter(|_| !last);
            let found = by_number
                .or_else(|| all().find(|(_, p)| p.0 == kind))
                .or_else(|| all().find(|(_, p)| general(p.0) == general(&kind)));
            if let Some((shape, (k, i))) = found {
                out.push(shape);
                if k != "obj" {
                    kind = k.to_string();
                }
                idx = i.map(str::to_string).or(idx);
            }
        }
        out
    }

    fn known_place(&self, shape: &Node) -> Option<Place> {
        let own = |s: &Node| s.child("xfrm").or_else(|| s.child("spPr")?.child("xfrm")).and_then(Place::read);
        own(shape).or_else(|| self.bases(shape).into_iter().find_map(own))
    }

    /// Only for what would be missed: texts and tables of the slide itself.
    fn guess_place(&self, shape: &Node) -> Option<Place> {
        let (w, h) = self.guess.page;
        let need = match &*shape.name {
            _ if !self.own => return None,
            "sp" => self.body(shape, &self.bases(shape), shape.child("txBody").filter(|t| has_text(t))?).height(w * 0.9),
            "graphicFrame" => h * 0.4,
            "pic" => {
                self.guess.needed.set(true);
                return None;
            }
            _ => return None,
        };
        let tree = self.layers[0].root.at(&["cSld", "spTree"]);
        let there = || {
            let shapes = tree.into_iter().flat_map(|t| &t.children);
            let places = shapes.filter_map(|s| self.known_place(s)).map(|p| (p.y, p.y + p.h));
            // A picture behind everything leaves room for text.
            places.filter(|p| p.1 - p.0 < h * 0.8).collect()
        };
        Some(self.guess.find(need, there))
    }

    fn body<'b>(&'b self, shape: &'b Node, bases: &[&'b Node], body: &'b Node) -> Body<'b> {
        let mut lists: Vec<&Node> = self.show.text.iter().collect();
        let kind = placeholder(shape).map(|p| p.0).map(|k| {
            // The layout may know better what it is.
            let base = bases.iter().filter_map(|b| placeholder(b)).map(|p| p.0).find(|k| *k != "obj");
            if k == "obj" { base.unwrap_or(k) } else { k }
        });
        let styles = self.master.layer.root.child("txStyles");
        let name = match kind.map(general) {
            Some("title") => "titleStyle",
            Some("body") => "bodyStyle",
            _ => "otherStyle",
        };
        lists.extend(styles.and_then(|s| s.child(name)));
        lists.extend(bases.iter().rev().filter_map(|b| b.at(&["txBody", "lstStyle"])));
        let props = std::iter::once(body).chain(bases.iter().filter_map(|b| b.child("txBody"))).filter_map(|b| b.child("bodyPr"));
        let color = shape.at(&["style", "fontRef"]).and_then(|r| self.art().color(r, None));
        Body { art: self.art(), body, lists, props: props.collect(), color, bold: false, number: self.number }
    }

    fn table(&self, tbl: &Node, w: f32) -> Vec<Op> {
        let art = self.art();
        let look = tbl.child("tblPr");
        let is = |name: &str| matches!(look.and_then(|l| l.attr(name)), Some("1" | "true"));
        let id = look.and_then(|l| l.child("tableStyleId")).map_or("", |n| n.text.trim());
        let own = self.show.tables.as_ref().and_then(|t| t.all("tblStyle").find(|s| s.attr("styleId") == Some(id)));
        let usual = USUAL_TABLE.with(|t| t.clone());
        // The style that is used most is often not in the file.
        let style: Option<&Node> = own.or_else(|| (id == USUAL_TABLE_ID).then_some(&*usual));

        let mut columns: Vec<f32> =
            tbl.child("tblGrid").into_iter().flat_map(|g| g.all("gridCol")).map(|c| (c.number("w").unwrap_or(0.0) / UNIT).max(0.0)).collect();
        let rows: Vec<&Node> = tbl.all("tr").collect();
        let count = rows.iter().map(|r| r.all("tc").count()).max().unwrap_or(0);
        columns.resize(count.max(columns.len()), 36.0);
        let sum: f32 = columns.iter().sum();
        if sum <= 0.0 && count > 0 {
            let equal = w / columns.len() as f32;
            columns.fill(equal);
        }
        let mut places = vec![0.0];
        for c in &columns {
            places.push(places[places.len() - 1] + c);
        }
        struct Cell<'n> {
            node: &'n Node,
            row: usize,
            column: usize,
            rows: usize,
            columns: usize,
            parts: Vec<&'n Node>,
        }
        let mut cells: Vec<Cell> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            for (c, node) in row.all("tc").enumerate() {
                let hidden = |n: &str| matches!(node.attr(n), Some("1" | "true"));
                if hidden("hMerge") || hidden("vMerge") {
                    continue;
                }
                let span = |n: &str, most: usize| node.number(n).unwrap_or(1.0).clamp(1.0, most as f32) as usize;
                let mut names = vec!["wholeTbl"];
                let (first, last) = (is("firstRow") && r == 0, is("lastRow") && r + 1 == rows.len());
                if is("bandRow") && !first && !last {
                    names.push(if (r - is("firstRow") as usize) % 2 == 0 { "band1H" } else { "band2H" });
                }
                if is("bandCol") {
                    names.push(if (c + is("firstCol") as usize) % 2 == 0 { "band1V" } else { "band2V" });
                }
                for (on, name) in [
                    (is("firstCol") && c == 0, "firstCol"),
                    (is("lastCol") && c + 1 == count, "lastCol"),
                    (first, "firstRow"),
                    (last, "lastRow"),
                ] {
                    if on {
                        names.push(name);
                    }
                }
                let parts = names.iter().filter_map(|n| style?.child(n)).collect();
                cells.push(Cell {
                    node,
                    row: r,
                    column: c,
                    rows: span("rowSpan", rows.len() - r),
                    columns: span("gridSpan", columns.len() - c),
                    parts,
                });
            }
        }
        let lists: Vec<&Node> = self
            .show
            .text
            .iter()
            .chain(self.master.layer.root.at(&["txStyles", "otherStyle"]))
            .collect();
        // The margins of a cell are written in the names of the text of a shape.
        let props: Vec<Node> = cells
            .iter()
            .map(|c| {
                let own = c.node.child("tcPr");
                let mut node = Node::default();
                for (from, to) in [("marL", "lIns"), ("marT", "tIns"), ("marR", "rIns"), ("marB", "bIns"), ("anchor", "anchor"), ("vert", "vert")] {
                    if let Some(v) = own.and_then(|p| p.attr(from)) {
                        node.set(to, v);
                    }
                }
                node
            })
            .collect();
        let bodies: Vec<Option<Body>> = cells
            .iter()
            .zip(&props)
            .map(|(c, props)| {
                let texts = || c.parts.iter().rev().filter_map(|p| p.child("tcTxStyle"));
                let color = texts().find_map(|t| art.color(t, None));
                let bold = texts().find_map(|t| t.attr("b")) == Some("on");
                let body = c.node.child("txBody")?;
                Some(Body { art, body, lists: lists.clone(), props: vec![props], color, bold, number: self.number })
            })
            .collect();
        let mut heights: Vec<f32> = rows.iter().map(|r| (r.number("h").unwrap_or(0.0) / UNIT).max(1.0)).collect();
        for (c, body) in cells.iter().zip(&bodies) {
            let Some(body) = body.as_ref().filter(|_| c.rows == 1) else { continue };
            let turned = body.props[0].attr("vert").is_some_and(|v| v != "horz");
            if !turned {
                let need = body.height(places[c.column + c.columns] - places[c.column]);
                heights[c.row] = heights[c.row].max(need);
            }
        }
        let mut tops = vec![0.0];
        for h in &heights {
            tops.push(tops[tops.len() - 1] + h);
        }
        let (mut fills, mut lines, mut texts) = (Vec::new(), Vec::new(), Vec::new());
        for (c, body) in cells.iter().zip(&bodies) {
            let (x, y) = (places[c.column], tops[c.row]);
            let (w, h) = (places[c.column + c.columns] - x, tops[c.row + c.rows] - y);
            let own = c.node.child("tcPr");
            let fill = own.and_then(|p| art.fill(p, None, None)).or_else(|| {
                c.parts.iter().rev().find_map(|p| {
                    let style = p.child("tcStyle")?;
                    match (style.child("fill"), style.child("fillRef")) {
                        (Some(f), _) => art.fill(f, None, None),
                        (_, Some(r)) => art.styled(r.number("idx")? as usize, art.color(r, None)),
                        _ => None,
                    }
                })
            });
            if let Some(fill) = fill {
                fills.push(Op::moved(x, y, art::paint(&fill, &Rc::new(Path::rect(0.0, 0.0, w, h)), w, h)));
            }
            let inner = |kind: &str, side: &str| {
                let on_edge = match side {
                    "left" => c.column == 0,
                    "right" => c.column + c.columns == columns.len(),
                    "top" => c.row == 0,
                    _ => c.row + c.rows == rows.len(),
                };
                if on_edge { side.to_string() } else { kind.to_string() }
            };
            for (own_name, side, kind, from, to) in [
                ("lnL", "left", "insideV", (x, y), (x, y + h)),
                ("lnR", "right", "insideV", (x + w, y), (x + w, y + h)),
                ("lnT", "top", "insideH", (x, y), (x + w, y)),
                ("lnB", "bottom", "insideH", (x, y + h), (x + w, y + h)),
            ] {
                let written = own.and_then(|p| p.child(own_name)).filter(|l| !l.children.is_empty());
                let styled = || {
                    let name = inner(kind, side);
                    c.parts.iter().rev().find_map(|p| {
                        let borders = p.at(&["tcStyle", "tcBdr"])?;
                        let group = &*p.name != "wholeTbl";
                        // The parts of a style have borders of their own around them.
                        borders.child(if group { side } else { &name }).or_else(|| borders.child(&name))
                    })
                };
                let line = match written {
                    Some(l) => art.outline(Some(l), None),
                    None => styled().and_then(|s| match s.child("lnRef") {
                        Some(r) => art.outline(None, Some((r, art.color(r, None)))),
                        None => art.outline(s.child("ln"), None),
                    }),
                };
                lines.extend(line.iter().flat_map(|l| art::draw_line(l, &Rc::new(Path::lines(&[from, to])))));
            }
            if let Some(body) = body {
                let ops = body.draw([0.0, 0.0, w, h]);
                if !ops.is_empty() {
                    texts.push(Op::moved(x, y, ops));
                }
            }
        }
        fills.append(&mut lines);
        fills.append(&mut texts);
        fills
    }
}

const USUAL_TABLE_ID: &str = "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}";

thread_local! {
    /// "Medium Style 2 - Accent 1", the style of new tables.
    static USUAL_TABLE: Rc<Node> = {
        let side = |name: &str| format!("<{name}><ln w='12700'><solidFill><schemeClr val='lt1'/></solidFill></ln></{name}>");
        let all: String = ["left", "right", "top", "bottom", "insideH", "insideV"].map(side).concat();
        let fill = |tint: &str| format!("<fill><solidFill><schemeClr val='accent1'>{tint}</schemeClr></solidFill></fill>");
        let head = |name: &str, borders: &str| format!(
            "<{name}><tcTxStyle b='on'><schemeClr val='lt1'/></tcTxStyle><tcStyle><tcBdr>{borders}</tcBdr>{}</tcStyle></{name}>", fill(""));
        let thick = |name: &str| side(name).replace("12700", "38100");
        let band = |name: &str| format!("<{name}><tcStyle><tcBdr/>{}</tcStyle></{name}>", fill("<tint val='40000'/>"));
        let text = format!(
            "<tblStyle><wholeTbl><tcTxStyle><schemeClr val='dk1'/></tcTxStyle><tcStyle><tcBdr>{all}</tcBdr>{}</tcStyle></wholeTbl>{}{}{}{}{}{}</tblStyle>",
            fill("<tint val='20000'/>"), band("band1H"), band("band1V"), head("firstCol", ""), head("lastCol", ""),
            head("lastRow", &thick("top")), head("firstRow", &thick("bottom")));
        Rc::new(Node::parse(text.as_bytes()).unwrap_or_default())
    };
}

impl Host for Slide<'_> {
    fn art(&self) -> Art<'_> {
        Art {
            package: self.show.package,
            fonts: self.show.fonts,
            theme: &self.master.theme,
            map: self.map,
            links: &self.layers[0].links,
        }
    }

    fn place(&self, shape: &Node) -> Option<Place> {
        // What is only a place for something is not seen on the slide.
        if !self.own && placeholder(shape).is_some() {
            return None;
        }
        self.known_place(shape).or_else(|| self.guess_place(shape))
    }

    fn props<'n>(&'n self, shape: &'n Node) -> Vec<&'n Node> {
        std::iter::once(shape).chain(self.bases(shape)).filter_map(|s| s.child("spPr")).collect()
    }

    fn text(&self, shape: &Node, w: f32, h: f32) -> Vec<Op> {
        let Some(body) = shape.child("txBody") else { return Vec::new() };
        let bases = self.bases(shape);
        let area = art::named_geometry(&self.props(shape)).map_or([0.0, 0.0, w, h], |(n, a)| text_area(n, w, h, &a));
        self.body(shape, &bases, body).draw(area)
    }

    fn frame(&self, frame: &Node, w: f32, h: f32) -> Vec<Op> {
        match frame.at(&["graphic", "graphicData", "tbl"]) {
            Some(tbl) => self.table(tbl, w),
            None => chart::frame(&self.art(), frame, w, h),
        }
    }
}
