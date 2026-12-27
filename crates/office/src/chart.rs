//! Charts and diagrams. Only the values that the program has saved are drawn.

use crate::art::{self, Art, Fill, Host, Space};
use crate::body::{label, Body};
use crate::draw::{Color, Matrix, Op, Paint, Path, Step};
use crate::xml::Node;
use std::rc::Rc;

/// What a `graphicFrame` or `graphicData` shows, besides tables.
pub fn frame(art: &Art, frame: &Node, w: f32, h: f32) -> Vec<Op> {
    let data = frame.at(&["graphic", "graphicData"]).unwrap_or(frame);
    if let Some(node) = data.child("chart") {
        let part = node.link("id").and_then(|id| art.links.get(id)).map(|l| l.target.clone());
        let root = part.as_ref().and_then(|p| art.package.xml(p));
        if let (Some(root), Some(part)) = (root, part) {
            let links = art.package.links(&part);
            let chart = Chart::new(Art { links: &links, ..*art }, &root);
            return if chart.groups.is_empty() { art.missing(w, h) } else { chart.draw(w, h) };
        }
    }
    if let Some(node) = data.child("relIds") {
        // The program has drawn the diagram and saved the drawing, too.
        let model = node.link("dm").and_then(|id| art.links.get(id)).map(|l| l.target.replace("/data", "/drawing"));
        let known = |p: &String| art.package.has(p);
        let part = model.filter(known).or_else(|| {
            let mut all = art.links.values().filter(|l| l.kind == "diagramDrawing");
            all.next().map(|l| l.target.clone())
        });
        if let Some(root) = part.as_ref().and_then(|p| art.package.xml(p)) {
            let links = art.package.links(part.as_deref().unwrap_or(""));
            let host = Diagram { art: Art { links: &links, ..*art } };
            if let Some(tree) = root.child("spTree") {
                return art::tree(&host, &mut tree.children.iter(), &Space::PAGE, None);
            }
        }
    }
    // Objects of other programs have a picture.
    match data.find("pic").and_then(|p| p.child("blipFill")) {
        Some(fill) => art.shown(fill, &Rc::new(Path::rect(0.0, 0.0, w, h)), w, h),
        None => art.missing(w, h),
    }
}

struct Diagram<'a> {
    art: Art<'a>,
}

impl Host for Diagram<'_> {
    fn art(&self) -> Art<'_> {
        self.art
    }

    fn text(&self, shape: &Node, w: f32, h: f32) -> Vec<Op> {
        let Some(body) = shape.child("txBody") else { return Vec::new() };
        let color = shape.at(&["style", "fontRef"]).and_then(|r| self.art.color(r, None));
        let props = body.child("bodyPr").into_iter().collect();
        let body = Body { art: self.art, body, lists: Vec::new(), props, color, bold: false, number: "" };
        // The text has a place of its own.
        let own = shape.child("txXfrm").and_then(art::Place::read);
        let area = match (own, shape.child("spPr").and_then(|p| p.child("xfrm")).and_then(art::Place::read)) {
            (Some(t), Some(s)) => [t.x - s.x, t.y - s.y, t.x - s.x + t.w, t.y - s.y + t.h],
            _ => [0.0, 0.0, w, h],
        };
        body.draw(area)
    }

    fn frame(&self, _: &Node, w: f32, h: f32) -> Vec<Op> {
        self.art.missing(w, h)
    }
}

struct Series {
    name: String,
    names: Vec<String>,
    values: Vec<Option<f64>>,
    /// Places along the lower axis in charts of points.
    along: Vec<Option<f64>>,
    color: Color,
    /// Parts with colours of their own.
    points: Vec<(usize, Color)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Columns,
    Bars,
    Lines,
    Areas,
    Points,
    Pie,
    Ring,
}

struct Group {
    kind: Kind,
    /// Values stand on each other, as they are or as parts of the whole.
    stacked: bool,
    whole: bool,
    gap: f64,
    overlap: f64,
    marks: bool,
    values: bool,
    percent: bool,
    series: Vec<Series>,
}

struct Chart<'a> {
    art: Art<'a>,
    title: Option<String>,
    legend: Option<String>,
    groups: Vec<Group>,
    limits: (Option<f64>, Option<f64>),
    format: String,
    axes: bool,
    grid: bool,
    paper: Option<Fill>,
}

const TEXT: Color = [0x59, 0x59, 0x59, 255];
const GRID: Color = [0xd9, 0xd9, 0xd9, 255];

/// The saved values of a series, some of which may be missing.
fn saved(node: Option<&Node>) -> Vec<Option<String>> {
    let Some(cache) = node.and_then(|n| ["numCache", "strCache", "multiLvlStrCache", "numLit", "strLit"].iter().find_map(|c| n.find(c))) else {
        return Vec::new();
    };
    let points = if cache.is("multiLvlStrCache") { cache.child("lvl").unwrap_or(cache) } else { cache };
    let count = cache.child("ptCount").and_then(|c| c.number("val")).unwrap_or(0.0).clamp(0.0, 100_000.0) as usize;
    let mut out = vec![None; count];
    for p in points.all("pt") {
        let place = p.number("idx").unwrap_or(0.0) as usize;
        if let (Some(place), Some(v)) = (out.get_mut(place), p.child("v")) {
            *place = Some(v.text.clone());
        }
    }
    out
}

fn numbers(node: Option<&Node>) -> Vec<Option<f64>> {
    saved(node).into_iter().map(|v| v?.trim().parse().ok().filter(|v: &f64| v.is_finite())).collect()
}

/// Steps that are easy to read, as 1, 2, 5, 10.
fn step(range: f64, count: f64) -> f64 {
    let rough = range / count;
    let power = 10f64.powf(rough.log10().floor());
    let rest = rough / power;
    power * if rest <= 1.0 { 1.0 } else if rest <= 2.0 { 2.0 } else if rest <= 5.0 { 5.0 } else { 10.0 }
}

impl<'a> Chart<'a> {
    fn new(art: Art<'a>, root: &Node) -> Chart<'a> {
        let chart = root.child("chart");
        let plot = chart.and_then(|c| c.child("plotArea"));
        let mut groups = Vec::new();
        let mut number = 0;
        for node in plot.map_or(&[][..], |p| &p.children) {
            let kind = match &*node.name {
                "barChart" | "bar3DChart" if node.val("barDir") == Some("bar") => Kind::Bars,
                "barChart" | "bar3DChart" => Kind::Columns,
                "lineChart" | "line3DChart" | "stockChart" | "radarChart" => Kind::Lines,
                "areaChart" | "area3DChart" | "surfaceChart" => Kind::Areas,
                "scatterChart" | "bubbleChart" => Kind::Points,
                "pieChart" | "pie3DChart" | "ofPieChart" => Kind::Pie,
                "doughnutChart" => Kind::Ring,
                _ => continue,
            };
            let grouping = node.val("grouping").unwrap_or("");
            let series: Vec<Series> = node.all("ser").map(|s| {
                number += 1;
                Self::series(&art, s, number - 1, kind)
            }).collect();
            let shows = |name: &str| node.child("dLbls").into_iter().chain(node.all("ser").filter_map(|s| s.child("dLbls"))).any(|l| l.flag(name) == Some(true));
            let get = |name: &str, usual: f64| node.child(name).and_then(|n| n.number("val")).map_or(usual, |v| v as f64);
            groups.push(Group {
                kind,
                stacked: grouping.ends_with("tacked"),
                whole: grouping == "percentStacked",
                gap: get("gapWidth", 150.0) / 100.0,
                overlap: get("overlap", 0.0) / 100.0,
                marks: node.all("ser").any(|s| s.at(&["marker"]).is_none_or(|m| m.val("symbol") != Some("none"))) && node.flag("marker") != Some(false),
                values: shows("showVal"),
                percent: shows("showPercent"),
                series,
            });
        }
        let axis = plot.and_then(|p| p.child("valAx"));
        let limit = |name: &str| axis.and_then(|a| a.child("scaling")?.child(name)?.number("val")).map(f64::from);
        let title = chart.and_then(|c| c.child("title")).map(|t| {
            let text: Vec<String> = t.find("rich").into_iter().flat_map(|r| r.all("p")).map(|p| {
                p.children.iter().filter_map(|r| r.child("t")).map(|t| t.text.as_str()).collect()
            }).collect();
            text.join(" ")
        });
        // A single series gives the chart its name.
        let title = title.map(|t| match groups.first().and_then(|g| g.series.first()) {
            Some(s) if t.trim().is_empty() => s.name.clone(),
            _ => t,
        });
        let removed = |a: &Node| a.flag("delete") == Some(true);
        Chart {
            title: title.filter(|t| !t.trim().is_empty()),
            legend: chart.and_then(|c| c.child("legend")).map(|l| l.val("legendPos").unwrap_or("r").to_string()),
            limits: (limit("min"), limit("max")),
            format: axis.and_then(|a| a.child("numFmt")?.attr("formatCode")).unwrap_or("General").to_string(),
            axes: axis.is_some_and(|a| !removed(a)),
            grid: axis.is_some_and(|a| a.child("majorGridlines").is_some()),
            paper: root.child("spPr").and_then(|p| art.fill(p, None, None)),
            groups,
            art,
        }
    }

    fn series(art: &Art, node: &Node, number: usize, kind: Kind) -> Series {
        let name = saved(node.child("tx")).into_iter().flatten().next();
        let name = name.or_else(|| Some(node.at(&["tx", "v"])?.text.clone()));
        let accent = |n: usize| {
            let node = Node::parent("solidFill", Node::with("schemeClr", "val", &format!("accent{}", n % 6 + 1)));
            let c = art.color(&node, None).unwrap_or(TEXT);
            // After six colours come darker ones.
            if n / 6 % 2 == 1 { [c[0] / 5 * 3, c[1] / 5 * 3, c[2] / 5 * 3, 255] } else { c }
        };
        let own = |n: &Node| {
            let props = n.child("spPr")?;
            let line = matches!(kind, Kind::Lines | Kind::Points).then(|| props.child("ln")).flatten();
            match art.fill(line.unwrap_or(props), None, None)? {
                Fill::Color(c) => Some(c),
                Fill::Gradient { stops, .. } => Some(stops[0].1),
                _ => None,
            }
        };
        let values = numbers(node.child("val").or(node.child("yVal")));
        let mut points: Vec<(usize, Color)> = Vec::new();
        if matches!(kind, Kind::Pie | Kind::Ring) {
            points.extend((0..values.len()).map(|n| (n, accent(n))));
        }
        for p in node.all("dPt") {
            if let (Some(n), Some(c)) = (p.child("idx").and_then(|i| i.number("val")), own(p)) {
                points.retain(|q| q.0 != n as usize);
                points.push((n as usize, c));
            }
        }
        Series {
            name: name.unwrap_or_else(|| format!("{}", number + 1)),
            names: saved(node.child("cat")).into_iter().map(Option::unwrap_or_default).collect(),
            along: numbers(node.child("xVal")),
            values,
            color: own(node).unwrap_or(accent(number)),
            points,
        }
    }

    fn write(&self, v: f64) -> String {
        crate::format::number(v, &self.format, false).0
    }

    fn draw(&self, w: f32, h: f32) -> Vec<Op> {
        let mut out = Vec::new();
        let path = Rc::new(Path::rect(0.0, 0.0, w, h));
        if let Some(paper) = &self.paper {
            out.extend(art::paint(paper, &path, w, h));
        }
        let small = (h / 30.0).clamp(6.0, 12.0);
        let mut area = [small, small, w - small, h - small];
        if let Some(title) = &self.title {
            let size = small * 1.4;
            let (ops, wide) = label(&self.art, title, size, false, TEXT);
            out.push(Op::moved(((w - wide) / 2.0).max(0.0), area[1], ops));
            area[1] += size * 1.7;
        }
        if let Some(place) = &self.legend {
            self.draw_legend(place, small, &mut area, &mut out);
        }
        let round = self.groups.iter().any(|g| matches!(g.kind, Kind::Pie | Kind::Ring));
        if area[2] - area[0] > 20.0 && area[3] - area[1] > 20.0 {
            if round { self.draw_round(small, area, &mut out) } else { self.draw_axes(small, area, &mut out) }
        }
        vec![Op::Group(Matrix::ONE, Some(path), out.into())]
    }

    fn draw_legend(&self, place: &str, small: f32, area: &mut [f32; 4], out: &mut Vec<Op>) {
        let mut items: Vec<(String, Color)> = Vec::new();
        for g in &self.groups {
            for s in &g.series {
                if matches!(g.kind, Kind::Pie | Kind::Ring) {
                    let color = |n: usize| s.points.iter().find(|p| p.0 == n).map_or(s.color, |p| p.1);
                    items = (0..s.values.len()).map(|n| (s.names.get(n).cloned().unwrap_or_default(), color(n))).collect();
                } else {
                    items.push((s.name.clone(), s.color));
                }
            }
        }
        items.truncate(40);
        let drawn: Vec<(Vec<Op>, f32, Color)> = items
            .iter()
            .map(|(name, color)| {
                let (ops, wide) = label(&self.art, name, small, false, TEXT);
                (ops, wide + small * 1.6, *color)
            })
            .collect();
        let line = small * 1.5;
        let mut item = |x: f32, y: f32, (ops, _, color): &(Vec<Op>, f32, Color)| {
            out.push(Op::rect(x, y + small * 0.3, small * 0.7, small * 0.7, *color));
            out.push(Op::moved(x + small, y, ops.clone()));
        };
        if matches!(place, "t" | "b") {
            let room = area[2] - area[0];
            let mut rows: Vec<(f32, Vec<usize>)> = vec![(0.0, Vec::new())];
            for (i, d) in drawn.iter().enumerate() {
                if rows.last().is_some_and(|r| r.0 + d.1 > room && !r.1.is_empty()) {
                    rows.push((0.0, Vec::new()));
                }
                let row = rows.last_mut().unwrap();
                row.0 += d.1;
                row.1.push(i);
            }
            let high = rows.len() as f32 * line;
            let mut y = if place == "t" { area[1] } else { area[3] - high };
            if place == "t" { area[1] += high + small } else { area[3] -= high + small }
            for (long, row) in rows {
                let mut x = area[0] + (room - long).max(0.0) / 2.0;
                for i in row {
                    item(x, y, &drawn[i]);
                    x += drawn[i].1;
                }
                y += line;
            }
        } else {
            let wide = drawn.iter().map(|d| d.1).fold(0.0, f32::max).min((area[2] - area[0]) * 0.4);
            let mut y = ((area[1] + area[3] - drawn.len() as f32 * line) / 2.0).max(area[1]);
            let x = if place == "l" { area[0] } else { area[2] - wide };
            if place == "l" { area[0] += wide + small } else { area[2] -= wide + small }
            for d in &drawn {
                item(x, y, d);
                y += line;
            }
        }
    }

    fn draw_round(&self, small: f32, area: [f32; 4], out: &mut Vec<Op>) {
        let (cx, cy) = ((area[0] + area[2]) / 2.0, (area[1] + area[3]) / 2.0);
        let radius = (area[2] - area[0]).min(area[3] - area[1]) / 2.0 * 0.92;
        let Some(group) = self.groups.iter().find(|g| matches!(g.kind, Kind::Pie | Kind::Ring)) else { return };
        let rings = if group.kind == Kind::Ring { group.series.len().max(1) } else { 1 };
        for (i, s) in group.series.iter().take(rings).enumerate() {
            let sum: f64 = s.values.iter().flatten().map(|v| v.abs()).sum();
            if sum <= 0.0 {
                continue;
            }
            let (inner, outer) = match group.kind {
                Kind::Ring => {
                    let step = radius * 0.5 / rings as f32;
                    (radius * 0.5 + step * i as f32, radius * 0.5 + step * (i + 1) as f32)
                }
                _ => (0.0, radius),
            };
            let mut from = -90.0;
            for (n, v) in s.values.iter().enumerate() {
                let part = v.unwrap_or(0.0).abs() / sum;
                let sweep = (part * 360.0) as f32;
                if sweep <= 0.0 {
                    continue;
                }
                let mut path = Path::default();
                path.arc(cx, cy, outer, outer, from, sweep, false);
                if inner > 0.0 {
                    path.arc(cx, cy, inner, inner, from + sweep, -sweep, true);
                } else {
                    path.0.push(Step::Line(cx, cy));
                }
                path.0.push(Step::Close);
                let path = Rc::new(path);
                let color = s.points.iter().find(|p| p.0 == n).map_or(s.color, |p| p.1);
                out.push(Op::Fill(path.clone(), Paint::Color(color)));
                out.push(Op::Stroke(path, [255; 4], 0.75, [].into()));
                if group.percent || group.values {
                    let text = if group.percent { format!("{:.0} %", part * 100.0) } else { self.write(v.unwrap_or(0.0)) };
                    let dark = color[..3].iter().map(|c| *c as u32).sum::<u32>() < 420;
                    let (ops, wide) = label(&self.art, &text, small, false, if dark { [255; 4] } else { TEXT });
                    let (sin, cos) = (from + sweep / 2.0).to_radians().sin_cos();
                    let r = if inner > 0.0 { (inner + outer) / 2.0 } else { outer * 0.65 };
                    if sweep > 8.0 {
                        out.push(Op::moved(cx + r * cos - wide / 2.0, cy + r * sin - small / 2.0, ops));
                    }
                }
                from += sweep;
            }
        }
    }

    /// The lowest and the highest value with the space that is needed.
    fn range(&self) -> (f64, f64, f64) {
        let (mut low, mut high) = (0f64, 0f64);
        for g in &self.groups {
            let count = g.series.iter().map(|s| s.values.len()).max().unwrap_or(0);
            if g.whole {
                high = high.max(1.0);
                continue;
            }
            for n in 0..count {
                let values = g.series.iter().filter_map(|s| s.values.get(n).copied().flatten());
                if g.stacked {
                    let (up, down): (Vec<f64>, Vec<f64>) = values.partition(|v| *v > 0.0);
                    (low, high) = (low.min(down.iter().sum()), high.max(up.iter().sum()));
                } else {
                    values.for_each(|v| (low, high) = (low.min(v), high.max(v)));
                }
            }
        }
        if high <= low {
            high = low + 1.0;
        }
        let least = self.groups.iter().flat_map(|g| &g.series).flat_map(|s| s.values.iter().flatten()).copied().fold(f64::MAX, f64::min);
        // Lines far away from zero need not begin there.
        let far = least > 0.0 && least < f64::MAX && least > high * 5.0 / 6.0 && self.groups.iter().all(|g| matches!(g.kind, Kind::Lines | Kind::Points));
        if far {
            low = least - (high - least);
        }
        let (low, high) = (self.limits.0.unwrap_or(low), self.limits.1.unwrap_or(high));
        let high = if high <= low { low + 1.0 } else { high };
        let step = step(high - low, 6.0);
        let from = if self.limits.0.is_some() { low } else { (low / step).floor() * step };
        let whole = self.groups.iter().all(|g| g.whole);
        let to = match self.limits.1 {
            Some(v) => v.max(from + step / 2.0),
            None if whole => 1.0,
            None => ((high + step * 0.05) / step).ceil() * step,
        };
        (from, to, step)
    }

    fn draw_axes(&self, small: f32, mut area: [f32; 4], out: &mut Vec<Op>) {
        let sideways = self.groups.iter().any(|g| g.kind == Kind::Bars);
        let points = self.groups.iter().all(|g| g.kind == Kind::Points);
        let (low, high, step) = self.range();
        let names: Vec<String> = self.groups.iter().flat_map(|g| &g.series).map(|s| s.names.clone()).max_by_key(Vec::len).unwrap_or_default();
        let count = self.groups.iter().flat_map(|g| &g.series).map(|s| s.values.len()).max().unwrap_or(0).max(names.len()).max(1);
        let marks: Vec<f64> = (0..=60).map(|i| low + step * i as f64).take_while(|v| *v <= high + step * 1e-6).collect();
        let texts: Vec<(Vec<Op>, f32)> = marks.iter().map(|v| label(&self.art, &self.write(*v), small, false, TEXT)).collect();
        let written: Vec<(Vec<Op>, f32)> = names.iter().take(400).map(|n| label(&self.art, n, small, false, TEXT)).collect();
        let widest = |l: &[(Vec<Op>, f32)]| l.iter().map(|t| t.1).fold(0.0, f32::max);
        if self.axes || !names.is_empty() {
            let side = if sideways { widest(&written) } else if self.axes { widest(&texts) } else { 0.0 };
            area[0] += side.min((area[2] - area[0]) * 0.4) + small * 0.6;
            area[3] -= small * 1.8;
        }
        let [x0, y0, x1, y1] = area;
        if x1 - x0 < 10.0 || y1 - y0 < 10.0 {
            return;
        }
        let share = |v: f64| ((v.clamp(low, high) - low) / (high - low)) as f32;
        // Where a value and a place along the other axis are.
        let at = |along: f32, v: f64| {
            if sideways { (x0 + (x1 - x0) * share(v), y1 - (y1 - y0) * along) } else { (x0 + (x1 - x0) * along, y1 - (y1 - y0) * share(v)) }
        };
        for (v, (ops, wide)) in marks.iter().zip(&texts) {
            if self.grid {
                out.push(Op::line(at(0.0, *v), at(1.0, *v), GRID, 0.5, &[]));
            }
            if self.axes {
                let (x, y) = at(0.0, *v);
                let place = if sideways { (x - wide / 2.0, y + small * 0.4) } else { (x - wide - small * 0.5, y - small * 0.6) };
                out.push(Op::moved(place.0, place.1, ops.clone()));
            }
        }
        // Not all names find a place.
        let room = if sideways { (y1 - y0) / count as f32 / (small * 1.2) } else { (x1 - x0) / count as f32 / (widest(&written) + small * 0.5) };
        let every = (1.0 / room.max(1e-3)).ceil().max(1.0) as usize;
        for (n, (ops, wide)) in written.iter().enumerate().step_by(every).filter(|_| !points) {
            let (x, y) = at((n as f32 + 0.5) / count as f32, low);
            let place = if sideways { (x0 - wide - small * 0.5, y - small * 0.6) } else { (x - wide / 2.0, y1 + small * 0.4) };
            out.push(Op::moved(place.0, place.1, ops.clone()));
        }
        let along: Vec<f64> = self.groups.iter().flat_map(|g| &g.series).flat_map(|s| s.along.iter().flatten()).copied().collect();
        let (left, right) = (along.iter().copied().fold(0.0, f64::min), along.iter().copied().fold(f64::MIN, f64::max));
        let right = if right <= left { left + count as f64 } else { right };
        if points && self.axes {
            let step = self::step(right - left, 8.0);
            for i in 0..=((right - left) / step) as usize {
                let v = left + step * i as f64;
                let (ops, wide) = label(&self.art, &crate::format::number(v, "General", false).0, small, false, TEXT);
                out.push(Op::moved(x0 + (x1 - x0) * ((v - left) / (right - left)) as f32 - wide / 2.0, y1 + small * 0.4, ops));
            }
        }
        for g in &self.groups {
            let mut bases = vec![(0f64, 0f64); count];
            let sums: Vec<f64> = (0..count).map(|n| g.series.iter().filter_map(|s| s.values.get(n).copied().flatten()).map(f64::abs).sum()).collect();
            let bars = if g.stacked { 1 } else { g.series.len().max(1) } as f64;
            let overlap = if g.stacked { 0.0 } else { g.overlap.clamp(-1.0, 1.0) };
            let bar = 1.0 / (bars - overlap * (bars - 1.0) + g.gap);
            for (i, s) in g.series.iter().enumerate() {
                let mut line: Vec<(f32, f32)> = Vec::new();
                let mut under: Vec<(f32, f32)> = Vec::new();
                for (n, v) in s.values.iter().enumerate().take(count) {
                    let Some(mut v) = *v else { continue };
                    let real = v;
                    if g.whole {
                        v = if sums[n] > 0.0 { v / sums[n] } else { 0.0 };
                    }
                    let base = if !g.stacked {
                        0.0
                    } else if v >= 0.0 {
                        bases[n].0 += v;
                        bases[n].0 - v
                    } else {
                        bases[n].1 += v;
                        bases[n].1 - v
                    };
                    let top = base + v;
                    let middle = match g.kind {
                        Kind::Points => ((s.along.get(n).copied().flatten().unwrap_or(n as f64 + 1.0) - left) / (right - left)) as f32,
                        Kind::Areas if count > 1 => n as f32 / (count - 1) as f32,
                        _ => (n as f32 + 0.5) / count as f32,
                    };
                    let mut mark = at(middle, top);
                    if matches!(g.kind, Kind::Columns | Kind::Bars) {
                        let place = if g.stacked { 0.0 } else { i as f64 * bar * (1.0 - overlap) };
                        let from = (n as f64 + g.gap * bar / 2.0 + place) / count as f64;
                        let (a, b) = (at(from as f32, base.max(low)), at((from + bar / count as f64) as f32, top));
                        let color = s.points.iter().find(|p| p.0 == n).map_or(s.color, |p| p.1);
                        out.push(Op::rect(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs(), color));
                        mark = if sideways { (b.0, (a.1 + b.1) / 2.0) } else { ((a.0 + b.0) / 2.0, b.1) };
                    } else {
                        line.push(mark);
                        under.push(at(middle, base.max(low)));
                    }
                    if g.values {
                        let (ops, wide) = label(&self.art, &self.write(real), small * 0.9, false, TEXT);
                        let place = if sideways { (mark.0 + 2.0, mark.1 - small * 0.6) } else { (mark.0 - wide / 2.0, mark.1 - small * 1.3) };
                        out.push(Op::moved(place.0, place.1, ops));
                    }
                }
                if g.kind == Kind::Areas && line.len() > 1 {
                    under.reverse();
                    let points: Vec<_> = line.iter().chain(&under).copied().collect();
                    out.push(Op::Fill(Rc::new(Path::polygon(&points)), Paint::Color(s.color)));
                }
                if matches!(g.kind, Kind::Lines | Kind::Points) {
                    if g.kind == Kind::Lines && line.len() > 1 {
                        out.push(Op::Stroke(Rc::new(Path::lines(&line)), s.color, 2.0, [].into()));
                    }
                    if g.marks || g.kind == Kind::Points {
                        let r = 2.5;
                        out.extend(line.iter().map(|p| Op::Fill(Rc::new(Path::ellipse(p.0 - r, p.1 - r, r * 2.0, r * 2.0)), Paint::Color(s.color))));
                    }
                }
            }
        }
        out.push(Op::line(at(0.0, low.max(0.0).min(high)), at(1.0, low.max(0.0).min(high)), [0xbf, 0xbf, 0xbf, 255], 0.75, &[]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_round() {
        assert_eq!((step(10.0, 6.0), step(97.0, 6.0), step(0.5, 6.0)), (2.0, 20.0, 0.1));
    }

    #[test]
    fn values_that_were_saved() {
        let node = Node::parse(
            b"<val><numRef><f>A1</f><numCache><ptCount val='3'/><pt idx='0'><v>1.5</v></pt><pt idx='2'><v>x</v></pt></numCache></numRef></val>",
        )
        .unwrap();
        assert_eq!(numbers(Some(&node)), [Some(1.5), None, None]);
        assert_eq!(saved(None), Vec::<Option<String>>::new());
    }
}
