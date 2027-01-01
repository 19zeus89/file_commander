//! Writes pages as a PDF document that is never saved, only shown.

use crate::draw::{Color, Gradient, Op, Paint, Path, Run, Shown, Step};
use crate::fonts::{Face, MOVED};
use crate::media::Source;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::rc::Rc;

struct Used {
    face: Rc<Face>,
    /// Its letters are not read as a text.
    quiet: bool,
    glyphs: BTreeMap<u16, char>,
}

/// Objects have the numbers of their places in the list plus one.
#[derive(Default)]
pub struct Writer {
    objects: Vec<Vec<u8>>,
    pages: Vec<usize>,
    fonts: BTreeMap<usize, Used>,
    pictures: Vec<usize>,
    alphas: HashMap<u8, usize>,
}

/// What is used on one page.
#[derive(Default)]
struct Sheet {
    drawing: String,
    fonts: Vec<usize>,
    pictures: Vec<usize>,
    alphas: Vec<u8>,
    /// Gradients and masks have objects of their own.
    shadings: Vec<usize>,
    masks: Vec<usize>,
}

const CATALOG: usize = 1;
const TREE: usize = 2;

/// A number without needless digits.
struct N(f32);

impl std::fmt::Display for N {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v = if self.0.is_finite() { (self.0.clamp(-1e6, 1e6) * 1000.0).round() / 1000.0 } else { 0.0 };
        write!(f, "{v}")
    }
}

fn colour(color: Color) -> String {
    let part = |c: u8| N(c as f32 / 255.0);
    format!("{} {} {}", part(color[0]), part(color[1]), part(color[2]))
}

fn trace(path: &Path, out: &mut String) {
    for step in &path.0 {
        let _ = match step {
            Step::Move(x, y) => writeln!(out, "{} {} m", N(*x), N(*y)),
            Step::Line(x, y) => writeln!(out, "{} {} l", N(*x), N(*y)),
            Step::Curve(c) => {
                c.iter().for_each(|v| {
                    let _ = write!(out, "{} ", N(*v));
                });
                writeln!(out, "c")
            }
            Step::Close => writeln!(out, "h"),
        };
    }
}

fn use_it<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

impl Writer {
    pub fn new() -> Writer {
        Writer { objects: vec![Vec::new(); 2], ..Default::default() }
    }

    fn add(&mut self, object: impl Into<Vec<u8>>) -> usize {
        self.objects.push(object.into());
        self.objects.len()
    }

    fn stream(&mut self, dict: &str, data: &[u8]) -> usize {
        let mut object = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        object.extend(data);
        object.extend(b"\nendstream");
        self.add(object)
    }

    /// Pictures get their numbers in the order they are added in.
    pub fn picture(&mut self, source: &Source) {
        let mask = if source.alpha { "/SMaskInData 1 " } else { "" };
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {} /Height {} {mask}/Filter /Outside",
            source.width, source.height
        );
        let number = self.stream(&dict, source.key.as_bytes());
        self.pictures.push(number);
    }

    pub fn page(&mut self, width: f32, height: f32, ops: &[Op]) {
        let mut sheet = Sheet::default();
        // Everything is counted from the upper corner.
        let _ = writeln!(sheet.drawing, "1 0 0 -1 0 {} cm", N(height));
        self.draw(ops, &mut sheet, 0);
        let contents = self.stream("", sheet.drawing.as_bytes());
        let resources = self.resources(&sheet);
        let page = self.add(format!(
            "<< /Type /Page /Parent {TREE} 0 R /MediaBox [0 0 {} {}] /Contents {contents} 0 R /Resources {resources} >>",
            N(width),
            N(height)
        ));
        self.pages.push(page);
    }

    fn resources(&mut self, sheet: &Sheet) -> String {
        let mut out = String::from("<< ");
        let mut group = |name: &str, items: Vec<String>| {
            if !items.is_empty() {
                let _ = write!(out, "/{name} << {} >> ", items.join(" "));
            }
        };
        // The fonts are written at the end, when it is known what is used.
        group("Font", sheet.fonts.iter().map(|f| format!("/F{f} @{f:06}@ 0 R")).collect());
        let pictures = sheet.pictures.iter().filter_map(|p| Some(format!("/P{p} {} 0 R", self.pictures.get(*p)?)));
        group("XObject", pictures.collect());
        group("Shading", sheet.shadings.iter().map(|s| format!("/S{s} {s} 0 R")).collect());
        let states = sheet.alphas.iter().filter_map(|a| Some(format!("/A{a} {} 0 R", self.alphas.get(a)?)));
        group("ExtGState", states.chain(sheet.masks.iter().map(|m| format!("/M{m} {m} 0 R"))).collect());
        out + ">>"
    }

    fn alpha(&mut self, alpha: u8, sheet: &mut Sheet) {
        if !self.alphas.contains_key(&alpha) {
            let a = N(alpha as f32 / 255.0);
            let number = self.add(format!("<< /Type /ExtGState /ca {a} /CA {a} >>"));
            self.alphas.insert(alpha, number);
        }
        use_it(&mut sheet.alphas, alpha);
        let _ = writeln!(sheet.drawing, "/A{alpha} gs");
    }

    fn draw(&mut self, ops: &[Op], sheet: &mut Sheet, depth: usize) {
        for op in ops {
            match op {
                Op::Text(x, y, run) => self.text(*x, *y, run, false, sheet),
                Op::Shadow(x, y, run) => self.text(*x, *y, run, true, sheet),
                Op::Fill(path, paint @ (Paint::Color(c) | Paint::Odd(c))) => {
                    if c[3] == 0 {
                        continue;
                    }
                    let clear = c[3] < 255;
                    if clear {
                        sheet.drawing += "q\n";
                        self.alpha(c[3], sheet);
                    }
                    let _ = writeln!(sheet.drawing, "{} rg", colour(*c));
                    trace(path, &mut sheet.drawing);
                    sheet.drawing += if matches!(paint, Paint::Odd(_)) { "f*\n" } else { "f\n" };
                    if clear {
                        sheet.drawing += "Q\n";
                    }
                }
                Op::Fill(path, Paint::Gradient(g)) => self.gradient(path, g, sheet),
                Op::Stroke(path, color, width, dashes) => {
                    if color[3] == 0 || *width <= 0.0 {
                        continue;
                    }
                    sheet.drawing += "q\n";
                    if color[3] < 255 {
                        self.alpha(color[3], sheet);
                    }
                    let _ = writeln!(sheet.drawing, "{} RG {} w 1 j", colour(*color), N(*width));
                    if dashes.iter().any(|d| *d > 0.0) {
                        let list: Vec<String> = dashes.iter().map(|d| N(d.max(0.01)).to_string()).collect();
                        let _ = writeln!(sheet.drawing, "[{}] 0 d", list.join(" "));
                    }
                    trace(path, &mut sheet.drawing);
                    sheet.drawing += "S\nQ\n";
                }
                Op::Picture(shown) => self.show(shown, sheet),
                Op::Group(matrix, clip, ops) if depth < 100 => {
                    let m = matrix.0;
                    let _ = writeln!(
                        sheet.drawing,
                        "q {} {} {} {} {} {} cm",
                        N(m[0]),
                        N(m[1]),
                        N(m[2]),
                        N(m[3]),
                        N(m[4]),
                        N(m[5])
                    );
                    if let Some(clip) = clip {
                        trace(clip, &mut sheet.drawing);
                        sheet.drawing += "W n\n";
                    }
                    self.draw(ops, sheet, depth + 1);
                    sheet.drawing += "Q\n";
                }
                Op::Group(..) => {}
            }
        }
    }

    fn show(&mut self, shown: &Shown, sheet: &mut Sheet) {
        let [x, y, w, h] = shown.place;
        let [l, t, r, b] = shown.cut;
        let (part_w, part_h) = (1.0 - l - r, 1.0 - t - b);
        if part_w <= 0.0 || part_h <= 0.0 || shown.alpha == 0 {
            return;
        }
        // The whole picture is larger than the part of it that is seen.
        let (all_w, all_h) = (w / part_w, h / part_h);
        sheet.drawing += "q\n";
        if shown.alpha < 255 {
            self.alpha(shown.alpha, sheet);
        }
        if shown.cut != [0.0; 4] {
            trace(&Path::rect(x, y, w, h), &mut sheet.drawing);
            sheet.drawing += "W n\n";
        }
        let (left, top) = (x - l * all_w, y - t * all_h);
        let _ = writeln!(
            sheet.drawing,
            "{} 0 0 {} {} {} cm /P{} Do Q",
            N(all_w),
            N(-all_h),
            N(left),
            N(top + all_h),
            shown.picture
        );
        use_it(&mut sheet.pictures, shown.picture);
    }

    fn text(&mut self, x: f32, y: f32, run: &Run, quiet: bool, sheet: &mut Sheet) {
        if run.size <= 0.0 || run.letters.is_empty() || run.color[3] == 0 {
            return;
        }
        let number = run.face.number * 2 + quiet as usize;
        let used = self.fonts.entry(number).or_insert_with(|| Used { face: run.face.clone(), quiet, glyphs: BTreeMap::new() });
        for l in &run.letters {
            used.glyphs.entry(l.glyph).or_insert(l.c);
        }
        use_it(&mut sheet.fonts, number);
        let clear = run.color[3] < 255;
        if clear {
            sheet.drawing += "q\n";
            self.alpha(run.color[3], sheet);
        }
        let colour = colour(run.color);
        let slant = if run.face.slant { 0.21 } else { 0.0 };
        let _ = write!(
            sheet.drawing,
            "BT /F{number} {} Tf {colour} rg {} Tc 1 0 {slant} -1 {} {} Tm ",
            N(run.size),
            N(run.spread),
            N(x),
            N(y)
        );
        if run.face.thicken {
            let _ = write!(sheet.drawing, "2 Tr {colour} RG {} w ", N(run.size / 30.0));
        }
        sheet.drawing += "[<";
        for l in &run.letters {
            // Glyphs that were put together may stand somewhere else than usual.
            let off = l.width - run.face.advance(l.glyph);
            if l.moved != (0, 0) || off.abs() > 0.001 {
                let (x, y) = (l.moved.0 as f32 * MOVED, l.moved.1 as f32 * MOVED);
                if y != 0.0 {
                    let _ = write!(sheet.drawing, ">] TJ {} Ts [<", N(y * run.size));
                }
                let _ = write!(sheet.drawing, "> {} <{:04X}> {} <", N(-x * 1000.0), l.glyph, N((x - off) * 1000.0));
                if y != 0.0 {
                    sheet.drawing += ">] TJ 0 Ts [<";
                }
                if l.c == ' ' && run.stretch != 0.0 {
                    let _ = write!(sheet.drawing, "> {} <", N(-run.stretch * 1000.0 / run.size));
                }
                continue;
            }
            let _ = write!(sheet.drawing, "{:04X}", l.glyph);
            if l.c == ' ' && run.stretch != 0.0 {
                let _ = write!(sheet.drawing, "> {} <", N(-run.stretch * 1000.0 / run.size));
            }
        }
        sheet.drawing += ">] TJ ";
        if run.face.thicken {
            sheet.drawing += "0 Tr ";
        }
        sheet.drawing += if clear { "ET\nQ\n" } else { "ET\n" };
    }

    /// The function that gives the colours or, if `alpha` is set, how opaque
    /// they are.
    fn shading(&mut self, g: &Gradient, alpha: bool) -> usize {
        let value = |c: Color| if alpha { N(c[3] as f32 / 255.0).to_string() } else { colour(c) };
        let mut stops = g.stops.clone();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        let parts: Vec<String> = stops
            .windows(2)
            .map(|w| {
                format!("<< /FunctionType 2 /Domain [0 1] /N 1 /C0 [{}] /C1 [{}] >>", value(w[0].1), value(w[1].1))
            })
            .collect();
        let inner: Vec<String> = stops[1..stops.len() - 1].iter().map(|s| N(s.0).to_string()).collect();
        let function = format!(
            "<< /FunctionType 3 /Domain [{} {}] /Functions [{}] /Bounds [{}] /Encode [{}] >>",
            N(stops[0].0),
            N(stops[stops.len() - 1].0),
            parts.join(" "),
            inner.join(" "),
            "0 1 ".repeat(parts.len())
        );
        let [x0, y0, x1, y1] = g.line;
        let (first, last) = (stops[0].0, stops[stops.len() - 1].0);
        // The first and the last colour need not be at the ends of the line.
        let at = |t: f32| (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
        let ((ax, ay), (bx, by)) = (at(first), at(last));
        // Circles around a point that lies outside of the last one must not
        // become larger than it, they would cover everything.
        let (kind, line, go_on) = match g.radius {
            Some(r) => {
                let line = format!("{} {} {} {} {} {}", N(ax), N(ay), N(r * first), N(bx), N(by), N(r * last));
                (3, line, (x1 - x0).hypot(y1 - y0) < r * 0.99)
            }
            None => (2, format!("{} {} {} {}", N(ax), N(ay), N(bx), N(by)), true),
        };
        self.add(format!(
            "<< /ShadingType {kind} /ColorSpace /{} /Coords [{line}] /Domain [{} {}] /Extend [true {go_on}] /Function {function} >>",
            if alpha { "DeviceGray" } else { "DeviceRGB" },
            N(first),
            N(last),
        ))
    }

    fn gradient(&mut self, path: &Path, g: &Gradient, sheet: &mut Sheet) {
        let different = g.stops.windows(2).any(|w| w[0].0 != w[1].0);
        let nowhere = g.radius.map_or(g.line[..2] == g.line[2..], |r| r <= 0.0);
        if g.stops.len() < 2 || !different || nowhere {
            let color = g.stops.last().map_or([0; 4], |s| s.1);
            return self.draw(&[Op::Fill(Rc::new(path.clone()), Paint::Color(color))], sheet, 0);
        }
        let shading = self.shading(g, false);
        sheet.shadings.push(shading);
        sheet.drawing += "q\n";
        trace(path, &mut sheet.drawing);
        sheet.drawing += "W n\n";
        let alpha = g.stops[0].1[3];
        if g.stops.iter().any(|s| s.1[3] != alpha) {
            let grey = self.shading(g, true);
            let form = self.stream(
                &format!(
                    "/Type /XObject /Subtype /Form /BBox [-20000 -20000 20000 20000] /Group << /S /Transparency \
                     /CS /DeviceGray >> /Resources << /Shading << /S {grey} 0 R >> >>"
                ),
                b"/S sh",
            );
            let mask = self.add(format!("<< /Type /ExtGState /SMask << /S /Luminosity /G {form} 0 R >> >>"));
            sheet.masks.push(mask);
            let _ = writeln!(sheet.drawing, "/M{mask} gs");
        } else if alpha < 255 {
            self.alpha(alpha, sheet);
        }
        let _ = writeln!(sheet.drawing, "/S{shading} sh Q");
    }

    fn font(&mut self, used: &Used) -> usize {
        let face = &used.face;
        let (data, cff) = face.file();
        let (key, extra) = if cff { ("FontFile3", "/Subtype /OpenType") } else { ("FontFile2", "") };
        let file = self.stream(extra, &data);
        let name = face.name.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "");
        let size = |v: f32| (v * 1000.0).round();
        let descriptor = self.add(format!(
            "<< /Type /FontDescriptor /FontName /{name} /Flags 4 /FontBBox [-1000 -500 2000 1500] /ItalicAngle 0 \
             /Ascent {} /Descent {} /CapHeight 700 /StemV 80 /{key} {file} 0 R >>",
            size(face.ascent),
            -size(face.descent)
        ));
        let widths: String = used.glyphs.keys().map(|g| format!("{g} [{}] ", N(face.advance(*g) * 1000.0))).collect();
        let inner = self.add(format!(
            "<< /Type /Font /Subtype /CIDFontType{} /BaseFont /{name} /CIDSystemInfo << /Registry (Adobe) \
             /Ordering (Identity) /Supplement 0 >> /FontDescriptor {descriptor} 0 R /DW 0 /W [{widths}] {} >>",
            if cff { 0 } else { 2 },
            if cff { "" } else { "/CIDToGIDMap /Identity" }
        ));
        let mut map = String::from(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /T def /CMapType 2 def\n\
             1 begincodespacerange <0000> <FFFF> endcodespacerange\n",
        );
        let letters: Vec<(&u16, &char)> = used.glyphs.iter().collect();
        for part in letters.chunks(100) {
            let _ = writeln!(map, "{} beginbfchar", part.len());
            for (glyph, c) in part {
                let _ = write!(map, "<{glyph:04X}> <");
                for unit in if used.quiet { '\u{feff}' } else { **c }.encode_utf16(&mut [0; 2]) {
                    let _ = write!(map, "{unit:04X}");
                }
                map += ">\n";
            }
            map += "endbfchar\n";
        }
        map += "endcmap CMapName currentdict /CMap defineresource pop end end";
        let map = self.stream("", map.as_bytes());
        self.add(format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /{name} /Encoding /Identity-H /DescendantFonts [{inner} 0 R] \
             /ToUnicode {map} 0 R >>"
        ))
    }

    pub fn finish(mut self) -> Vec<u8> {
        for (number, used) in std::mem::take(&mut self.fonts) {
            let font = self.font(&used);
            let (from, to) = (format!("@{number:06}@"), format!("{font:8}"));
            for page in &self.pages {
                let page = &mut self.objects[page - 1];
                let mut at = 0;
                while let Some(found) = page[at..].windows(8).position(|w| w == from.as_bytes()) {
                    page[at + found..at + found + 8].copy_from_slice(to.as_bytes());
                    at += found + 8;
                }
            }
        }
        let kids: Vec<String> = self.pages.iter().map(|p| format!("{p} 0 R")).collect();
        self.objects[CATALOG - 1] = format!("<< /Type /Catalog /Pages {TREE} 0 R >>").into_bytes();
        self.objects[TREE - 1] =
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), kids.len()).into_bytes();
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut places = Vec::new();
        for (i, object) in self.objects.iter_mut().enumerate() {
            places.push(out.len());
            out.extend(format!("{} 0 obj\n", i + 1).into_bytes());
            // It may be large, so it is not kept twice.
            out.append(object);
            out.extend(b"\nendobj\n");
        }
        let start = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", places.len() + 1).into_bytes());
        for place in &places {
            out.extend(format!("{place:010} 00000 n \n").into_bytes());
        }
        let end = format!("trailer\n<< /Size {} /Root {CATALOG} 0 R >>\nstartxref\n{start}\n%%EOF\n", places.len() + 1);
        out.extend(end.into_bytes());
        out
    }
}
