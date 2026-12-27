//! Outlines of letters from the fonts of the system. Sizes are measured in
//! heights of a capital letter, as drawings do it.

use fontdb::{Database, Source, ID};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use ttf_parser::{Face, OutlineBuilder};

struct Known {
    db: Database,
    /// By the names of families and of files, in small letters.
    names: HashMap<String, ID>,
}

/// Looking through all fonts takes a while, so it is done once.
static KNOWN: LazyLock<Known> = LazyLock::new(|| {
    let mut db = Database::new();
    db.load_system_fonts();
    let mut names = HashMap::new();
    for face in db.faces() {
        let is_usual = face.style == fontdb::Style::Normal && face.weight == fontdb::Weight::NORMAL;
        for (name, _) in &face.families {
            let name = name.to_lowercase();
            if is_usual || !names.contains_key(&name) {
                names.insert(name, face.id);
            }
        }
    }
    for face in db.faces() {
        if let Source::File(path) | Source::SharedFile(path, _) = &face.source {
            if let Some(stem) = path.file_stem() {
                names.entry(stem.to_string_lossy().to_lowercase()).or_insert(face.id);
            }
        }
    }
    Known { db, names }
});

/// What is taken for the fonts that only one program has: narrow letters after
/// the rules for drawings, and plain ones.
const DRAWN: &[&str] = &["gost type au", "gost type a", "gost common", "isocpeur", "iso 3098"];
const PLAIN: &[&str] = &["arial", "liberation sans", "helvetica", "dejavu sans", "noto sans", "segoe ui", "roboto"];
/// Fonts of lines that are often named without the ending of their files.
const STROKES: &[&str] = &["txt", "monotxt", "simplex", "complex", "romans", "romand", "italic", "isocp", "isoct"];
/// Where letters are looked for that a font does not have.
const FALLBACK: &[&str] = &[
    "arial",
    "segoe ui",
    "segoe ui symbol",
    "microsoft yahei",
    "simsun",
    "yu gothic",
    "malgun gothic",
    "dejavu sans",
    "noto sans",
    "noto sans cjk sc",
    "pingfang sc",
    "hiragino sans",
];

/// Closed lines around the filled places, and how far the next letter is.
struct Glyph {
    rings: Vec<Vec<[f64; 2]>>,
    advance: f64,
}

struct Font {
    data: Arc<Vec<u8>>,
    index: u32,
    glyphs: HashMap<char, Option<Arc<Glyph>>>,
}

impl Font {
    fn open(id: ID) -> Option<Font> {
        let (data, index) = KNOWN.db.with_face_data(id, |data, index| (Arc::new(data.to_vec()), index))?;
        Face::parse(&data, index).ok()?;
        Some(Font { data, index, glyphs: HashMap::new() })
    }

    fn glyph(&mut self, c: char, parts: usize) -> Option<Arc<Glyph>> {
        if let Some(known) = self.glyphs.get(&c) {
            return known.clone();
        }
        let found = self.outline(c, parts).map(Arc::new);
        self.glyphs.insert(c, found.clone());
        found
    }

    fn outline(&self, c: char, parts: usize) -> Option<Glyph> {
        let face = Face::parse(&self.data, self.index).ok()?;
        let id = face.glyph_index(c)?;
        let high = |c: char| face.glyph_index(c).and_then(|g| face.glyph_bounding_box(g)).map(|b| b.y_max as f64);
        let capital = high('H').or(face.capital_height().map(f64::from)).filter(|h| *h > 0.0);
        let mut pen = Pen { scale: 1.0 / capital.unwrap_or(face.units_per_em() as f64 * 0.7), parts, rings: Vec::new() };
        let _ = face.outline_glyph(id, &mut pen);
        let advance = face.glyph_hor_advance(id).unwrap_or(0) as f64 * pen.scale;
        pen.rings.retain(|r| r.len() > 2);
        Some(Glyph { rings: pen.rings, advance })
    }
}

struct Pen {
    scale: f64,
    /// Of every curve.
    parts: usize,
    rings: Vec<Vec<[f64; 2]>>,
}

impl Pen {
    fn put(&mut self, x: f64, y: f64) {
        let p = [x * self.scale, y * self.scale];
        if let Some(ring) = self.rings.last_mut() {
            ring.push(p);
        }
    }

    /// The last place, in units of the font.
    fn last(&self) -> [f64; 2] {
        self.rings.last().and_then(|r| r.last()).map_or([0.0; 2], |p| p.map(|v| v / self.scale))
    }
}

/// So many parts of a curve look round enough.
const PARTS: usize = 4;
const FEW: usize = 2;

impl OutlineBuilder for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.rings.push(Vec::new());
        self.put(x as f64, y as f64);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.put(x as f64, y as f64);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let ([ax, ay], [bx, by], [cx, cy]) = (self.last(), [x1 as f64, y1 as f64], [x as f64, y as f64]);
        for i in 1..=self.parts {
            let t = i as f64 / self.parts as f64;
            let (k, l, m) = ((1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t), t * t);
            self.put(ax * k + bx * l + cx * m, ay * k + by * l + cy * m);
        }
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let a = self.last();
        let points = [a, [x1 as f64, y1 as f64], [x2 as f64, y2 as f64], [x as f64, y as f64]];
        for i in 1..=self.parts + 2 {
            let t = i as f64 / (self.parts + 2) as f64;
            let u = 1.0 - t;
            let parts = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let sum = |j: usize| (0..4).map(|n| points[n][j] * parts[n]).sum();
            self.put(sum(0), sum(1));
        }
    }

    fn close(&mut self) {}
}

/// The fonts that a drawing uses.
#[derive(Default)]
pub struct Letters {
    fonts: Vec<Font>,
    /// Numbers of the fonts by what they are asked for.
    known: HashMap<String, Option<usize>>,
    simple: bool,
}

impl Letters {
    /// From now on curves have fewer parts.
    pub fn simplify(&mut self) {
        self.simple = true;
        self.fonts.iter_mut().for_each(|f| f.glyphs.clear());
    }

    fn parts(&self) -> usize {
        if self.simple { FEW } else { PARTS }
    }

    /// The number of a font for the name of a family or of a file.
    fn font(&mut self, name: &str) -> Option<usize> {
        if let Some(known) = self.known.get(name) {
            return *known;
        }
        let lower = name.to_lowercase();
        let file = lower.rsplit(['/', '\\']).next().unwrap_or("").trim();
        let (stem, kind) = file.rsplit_once('.').unwrap_or((file, ""));
        // Programs for drawings have such fonts of their own; what the system
        // knows under these names has lines without any width.
        let is_drawn = kind == "shx" || kind.is_empty() && STROKES.contains(&stem);
        let own = [file, stem].into_iter().filter(|_| !is_drawn);
        let similar = if stem.contains("gost") || stem.contains("iso") { DRAWN } else { &[] };
        let id = own.chain(similar.iter().copied()).chain(PLAIN.iter().copied()).find_map(|n| KNOWN.names.get(n));
        let id = id.copied().or_else(|| KNOWN.db.faces().next().map(|f| f.id));
        let font = id.and_then(Font::open).map(|font| {
            self.fonts.push(font);
            self.fonts.len() - 1
        });
        self.known.insert(name.into(), font);
        font
    }

    /// Only the system has such letters.
    fn other(&mut self, c: char) -> Option<Arc<Glyph>> {
        FALLBACK.iter().filter(|n| KNOWN.names.contains_key(**n)).find_map(|name| {
            let font = self.font(name)?;
            let parts = self.parts();
            self.fonts[font].glyph(c, parts)
        })
    }

    /// Calls `put` with the outlines of a text that begins at the origin; tells
    /// how long it is.
    pub fn write(&mut self, name: &str, text: &str, mut put: impl FnMut(Vec<[f64; 2]>)) -> f64 {
        let font = self.font(name);
        let (mut x, parts) = (0.0, self.parts());
        for c in text.chars() {
            let c = if c == '\t' { ' ' } else { c };
            let own = font.and_then(|f| self.fonts[f].glyph(c, parts));
            let Some(glyph) = own.or_else(|| self.other(c)) else {
                x += if c.is_control() { 0.0 } else { 0.9 };
                continue;
            };
            glyph.rings.iter().for_each(|r| put(r.iter().map(|p| [p[0] + x, p[1]]).collect()));
            x += glyph.advance;
        }
        x
    }

    pub fn width(&mut self, name: &str, text: &str) -> f64 {
        self.write(name, text, |_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_have_outlines() {
        if KNOWN.names.is_empty() {
            return;
        }
        let mut letters = Letters::default();
        let mut rings = Vec::new();
        let width = letters.write("arial.ttf", "HО", |r| rings.push(r));
        // Two capitals: one line around the first, two around the second.
        assert_eq!(rings.len(), 3);
        let top = rings[0].iter().map(|p| p[1]).fold(0.0, f64::max);
        assert!((top - 1.0).abs() < 1e-6 && (1.2..3.0).contains(&width), "{top} {width}");
        assert_eq!(letters.width("no such font.shx", ""), 0.0);
        assert!(letters.width("txt", "HHH") > 1.5);
    }
}
