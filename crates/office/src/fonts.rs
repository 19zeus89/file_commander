//! The fonts of the system: which one to take for a name in a document, how
//! wide its letters are, and what has to go into a PDF document.

use fontdb::{Database, Source, Style, ID};
use harfrust::{Direction, Feature, FontRef, ShapeOptions, ShaperData, Tag, UnicodeBuffer};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

struct Known {
    db: Database,
    /// Names of the families in small letters.
    families: HashMap<String, Vec<ID>>,
}

/// Looking through all fonts takes a while, so it is done once.
static KNOWN: LazyLock<Known> = LazyLock::new(|| {
    let mut db = Database::new();
    db.load_system_fonts();
    office_folders().iter().for_each(|f| db.load_fonts_dir(f));
    let mut families: HashMap<String, Vec<ID>> = HashMap::new();
    for face in db.faces() {
        for (name, _) in &face.families {
            let list = families.entry(name.to_lowercase()).or_default();
            if !list.contains(&face.id) {
                list.push(face.id);
            }
        }
    }
    Known { db, families }
});

/// Office has fonts of its own that the system does not know, new documents are
/// written with them.
fn office_folders() -> Vec<PathBuf> {
    let from = |name: &str, rest: &str| std::env::var_os(name).map(|v| PathBuf::from(v).join(rest));
    let all = if cfg!(windows) {
        let private = "Microsoft Office/root/vfs/Fonts/private";
        vec![
            from("LOCALAPPDATA", "Microsoft/FontCache/4/CloudFonts"),
            from("ProgramFiles", private),
            from("ProgramFiles(x86)", private),
        ]
    } else if cfg!(target_os = "macos") {
        let group = "Library/Group Containers/UBF8T346G9.Office/FontCache/4/CloudFonts";
        vec![from("HOME", group), Some("/Applications/Microsoft Word.app/Contents/Resources/DFonts".into())]
    } else {
        Vec::new()
    };
    all.into_iter().flatten().collect()
}

/// Fonts that look like each other or have letters of the same width.
const SIMILAR: &[&[&str]] = &[
    &["arial", "liberation sans", "helvetica", "arimo", "nimbus sans", "dejavu sans"],
    &["times new roman", "liberation serif", "times", "tinos", "nimbus roman", "dejavu serif"],
    &["courier new", "liberation mono", "courier", "cousine", "nimbus mono ps", "dejavu sans mono"],
    &["calibri", "carlito", "segoe ui", "arial"],
    &["cambria", "caladea", "times new roman", "liberation serif"],
    &["consolas", "cascadia mono", "menlo", "courier new", "liberation mono"],
    &["aptos", "calibri", "carlito", "segoe ui"],
    &["segoe ui", "selawik", "noto sans", "helvetica neue", "arial"],
    &["tahoma", "verdana", "dejavu sans", "arial"],
    &["georgia", "gelasio", "cambria", "times new roman"],
    &["garamond", "eb garamond", "book antiqua", "times new roman"],
    &["century gothic", "futura", "segoe ui", "arial"],
    &["symbol", "segoe ui symbol", "opensymbol"],
    &["wingdings", "segoe ui symbol", "opensymbol"],
];

/// Where letters are looked for that a font does not have.
const FALLBACK: &[&str] = &[
    "segoe ui",
    "arial",
    "segoe ui symbol",
    "segoe ui emoji",
    "microsoft yahei",
    "yu gothic",
    "malgun gothic",
    "simsun",
    "ms gothic",
    "nirmala ui",
    "leelawadee ui",
    "cambria math",
    "liberation sans",
    "dejavu sans",
    "noto sans",
    "noto sans cjk sc",
    "noto sans symbols",
    "noto sans symbols 2",
    "helvetica neue",
    "apple symbols",
    "pingfang sc",
    "hiragino sans",
];

const WEIGHTS: &[(&str, u16)] = &[
    (" extralight", 200),
    (" semilight", 350),
    (" light", 300),
    (" thin", 100),
    (" medium", 500),
    (" semibold", 600),
    (" demibold", 600),
    (" demi", 600),
    (" extrabold", 800),
    (" black", 900),
    (" heavy", 900),
    (" bold", 700),
    (" regular", 400),
];

pub struct Face {
    pub number: usize,
    pub name: String,
    data: Arc<Vec<u8>>,
    index: u32,
    glyphs: HashMap<char, u16>,
    advances: Vec<u16>,
    unit: f32,
    /// Everything below is in sizes of the font.
    pub ascent: f32,
    pub descent: f32,
    /// The distance between two lines.
    pub height: f32,
    /// The font has no such letters, so they are made of what there is.
    pub thicken: bool,
    pub slant: bool,
    shaper: OnceCell<Option<ShaperData>>,
    /// How much nearer to each other two letters stand, if it was asked for.
    pairs: RefCell<HashMap<(char, char), f32>>,
}

/// Movements of glyphs are counted in this part of the size of a font.
pub const MOVED: f32 = 1.0 / 64.0;

impl Face {
    /// Puts letters together that change with their neighbours, as in Arabic.
    /// The glyphs come in the order they are drawn in.
    fn shape(&self, text: &str, backwards: bool, features: &[Feature]) -> Option<Vec<Letter>> {
        let font = FontRef::from_index(&self.data, self.index).ok()?;
        let data = self.shaper.get_or_init(|| Some(ShaperData::new(&font))).as_ref()?;
        let shaper = data.shaper(&font).build();
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_direction(if backwards { Direction::RightToLeft } else { Direction::LeftToRight });
        buffer.guess_segment_properties();
        let glyphs = shaper.shape(buffer, ShapeOptions::new().features(features));
        let moved = |v: i32| (v as f32 / self.unit / MOVED).round().clamp(-127.0, 127.0) as i8;
        let letter = |(info, place): (&harfrust::GlyphInfo, &harfrust::GlyphPosition)| Letter {
            c: text.get(info.cluster as usize..).and_then(|t| t.chars().next()).unwrap_or(' '),
            glyph: info.glyph_id as u16,
            moved: (moved(place.x_offset), moved(place.y_offset)),
            width: place.x_advance as f32 / self.unit,
        };
        Some(glyphs.glyph_infos().iter().zip(glyphs.glyph_positions()).map(letter).collect())
    }

    /// What is added to the width of a letter before another one, as in "AV".
    pub fn kern(&self, a: char, b: char) -> f32 {
        if let Some(known) = self.pairs.borrow().get(&(a, b)) {
            return *known;
        }
        let alone = ["liga", "clig", "calt"].map(|n| Feature::new(Tag::new(n.as_bytes().try_into().unwrap_or(b"liga")), 0, ..));
        let change = self.shape(&format!("{a}{b}"), false, &alone).and_then(|pair| match pair[..] {
            [first, second] if self.glyph(a)?.0 == first.glyph && self.glyph(b)?.0 == second.glyph => {
                Some(first.width - self.advance(first.glyph))
            }
            _ => None,
        });
        let change = change.unwrap_or(0.0);
        self.pairs.borrow_mut().insert((a, b), change);
        change
    }

    /// The number of the glyph and its width.
    pub fn glyph(&self, c: char) -> Option<(u16, f32)> {
        let code = c as u32;
        let glyph = self.glyphs.get(&c).or_else(|| {
            // Fonts with signs instead of letters keep them in a place of their own.
            let moved = if code < 0x100 { code + 0xF000 } else { code.checked_sub(0xF000).filter(|c| *c < 0x100)? };
            self.glyphs.get(&char::from_u32(moved)?)
        })?;
        Some((*glyph, self.advance(*glyph)))
    }

    pub fn advance(&self, glyph: u16) -> f32 {
        self.advances.get(glyph as usize).map_or(0.0, |a| *a as f32 / self.unit)
    }

    /// The font as it is put into a PDF document, and whether its letters are
    /// written in the way of PostScript.
    pub fn file(&self) -> (Vec<u8>, bool) {
        embedded(&self.data, self.index).unwrap_or_default()
    }
}

/// Only the tables that are needed to draw glyphs; a collection of fonts has to
/// be taken apart anyway.
fn embedded(data: &[u8], index: u32) -> Option<(Vec<u8>, bool)> {
    let word = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let half = |at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?));
    let start = if data.starts_with(b"ttcf") { word(12 + 4 * index as usize)? as usize } else { 0 };
    let needed: [&[u8]; 12] =
        [b"CFF ", b"OS/2", b"cmap", b"cvt ", b"fpgm", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp", b"prep"];
    let mut tables = Vec::new();
    for i in 0..half(start + 4)? as usize {
        let entry = start + 12 + 16 * i;
        let tag = data.get(entry..entry + 4)?;
        if needed.contains(&tag) {
            let (from, size) = (word(entry + 8)? as usize, word(entry + 12)? as usize);
            tables.push((tag, word(entry + 4)?, data.get(from..from.checked_add(size)?)?));
        }
    }
    let cff = tables.iter().any(|t| t.0 == b"CFF ");
    let mut out = data.get(start..start + 4)?.to_vec();
    let count = tables.len() as u16;
    let power = count.checked_ilog2()? as u16;
    for v in [count, 16 << power, power, (count - (1 << power)) * 16] {
        out.extend(v.to_be_bytes());
    }
    let mut place = 12 + 16 * tables.len();
    for (tag, sum, table) in &tables {
        out.extend(*tag);
        for v in [*sum, place as u32, table.len() as u32] {
            out.extend(v.to_be_bytes());
        }
        place += table.len().next_multiple_of(4);
    }
    for (_, _, table) in &tables {
        out.extend(*table);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Some((out, cff))
}

/// Marks over and under letters and signs that are not seen.
fn is_attached(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{591}'..='\u{5bd}' | '\u{5bf}'..='\u{5c7}' | '\u{610}'..='\u{61a}'
        | '\u{64b}'..='\u{65f}' | '\u{670}' | '\u{6d6}'..='\u{6ed}' | '\u{8d3}'..='\u{8ff}'
        | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
}

type Wanted = (String, bool, bool);

/// The fonts of one document.
#[derive(Default)]
pub struct Fonts {
    faces: RefCell<Vec<Rc<Face>>>,
    loaded: RefCell<HashMap<(ID, bool, bool), Option<Rc<Face>>>>,
    named: RefCell<HashMap<Wanted, Option<Rc<Face>>>>,
    instead: RefCell<HashMap<(char, bool, bool), Option<Rc<Face>>>>,
}

/// Families have parts such as "Aptos Display", which documents know as families
/// of their own. To find them out every font has to be opened, so it is only
/// done if somebody asks for such a name.
static PARTS: LazyLock<HashMap<String, Vec<ID>>> = LazyLock::new(|| {
    let mut out: HashMap<String, Vec<ID>> = HashMap::new();
    for face in KNOWN.db.faces() {
        let name = match &face.source {
            Source::File(path) | Source::SharedFile(path, _) => part_name(path, face.index),
            Source::Binary(_) => None,
        };
        if let Some(name) = name {
            out.entry(name.to_lowercase()).or_default().push(face.id);
        }
    }
    out
});

/// The name of the family as old programs know it.
fn part_name(path: &Path, index: u32) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut read = |from: u64, count: usize| {
        let mut data = vec![0; count];
        file.seek(SeekFrom::Start(from)).ok()?;
        file.read_exact(&mut data).ok()?;
        Some(data)
    };
    let half = |d: &[u8], at: usize| Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?) as usize);
    let word = |d: &[u8], at: usize| Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?) as u64);
    let start = if read(0, 4)? == b"ttcf" { word(&read(12 + 4 * index as u64, 4)?, 0)? } else { 0 };
    let count = half(&read(start, 6)?, 4)?;
    let tables = read(start + 12, count * 16)?;
    let entry = tables.chunks(16).find(|t| t.starts_with(b"name"))?;
    let names = read(word(entry, 8)?, word(entry, 12)?.min(1 << 20) as usize)?;
    let texts = half(&names, 4)?;
    let mut found = None;
    for record in names.get(6..)?.chunks_exact(12).take(half(&names, 2)?) {
        let [platform, _, language, kind, size, place] = [0, 2, 4, 6, 8, 10].map(|i| half(record, i).unwrap_or(0));
        if platform == 3 && kind == 1 && (language == 0x409 || found.is_none()) {
            let text = names.get(texts + place..texts + place + size)?;
            let units: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            found = Some(String::from_utf16_lossy(&units));
        }
    }
    found
}

/// The faces that are the best ones for a style; there may be several of them.
fn nearest(ids: &[ID], weight: u16, italic: bool) -> Vec<ID> {
    let faces = || ids.iter().filter_map(|id| KNOWN.db.face(*id));
    let distance = |f: &fontdb::FaceInfo| {
        let upright = f.style == Style::Normal;
        (upright == italic, f.stretch.to_number().abs_diff(5), f.weight.0.abs_diff(weight))
    };
    let best = faces().map(distance).min();
    faces().filter(|f| Some(distance(f)) == best).map(|f| f.id).collect()
}

fn search(name: &str, weight: u16, italic: bool) -> Option<ID> {
    if let Some(ids) = KNOWN.families.get(name) {
        let best = nearest(ids, weight, italic);
        let own = || PARTS.get(name).and_then(|p| best.iter().find(|id| p.contains(id)));
        return if best.len() > 1 { own().or(best.first()).copied() } else { best.first().copied() };
    }
    let by_weight = || {
        let (ending, own) = WEIGHTS.iter().find(|(w, _)| name.ends_with(w))?;
        let ids = KNOWN.families.get(name.strip_suffix(ending)?)?;
        nearest(ids, (*own).max(if weight > 400 { weight } else { 0 }), italic).first().copied()
    };
    by_weight().or_else(|| nearest(PARTS.get(name)?, weight, italic).first().copied())
}

impl Fonts {
    fn load(&self, id: ID, bold: bool, italic: bool) -> Option<Rc<Face>> {
        if let Some(f) = self.loaded.borrow().get(&(id, bold, italic)) {
            return f.clone();
        }
        let face = self.read(id, bold, italic);
        self.loaded.borrow_mut().insert((id, bold, italic), face.clone());
        face
    }

    fn read(&self, id: ID, bold: bool, italic: bool) -> Option<Rc<Face>> {
        let info = KNOWN.db.face(id)?;
        let same = |f: &&Rc<Face>| f.index == info.index && f.name == info.post_script_name;
        let known = self.faces.borrow().iter().find(same).map(|f| f.data.clone());
        let data = match (known, &info.source) {
            (Some(data), _) => data,
            (_, Source::Binary(data)) => Arc::new(data.as_ref().as_ref().to_vec()),
            (_, Source::File(path) | Source::SharedFile(path, _)) => Arc::new(std::fs::read(path).ok()?),
        };
        let face = ttf_parser::Face::parse(&data, info.index).ok()?;
        let unit = face.units_per_em() as f32;
        let mut glyphs = HashMap::new();
        for table in face.tables().cmap.iter().flat_map(|c| c.subtables) {
            // Unicode and signs; the other tables count letters differently.
            use ttf_parser::PlatformId::{Unicode, Windows};
            let good = table.is_unicode() || table.platform_id == Windows && table.encoding_id == 0;
            if !(good && matches!(table.platform_id, Unicode | Windows)) {
                continue;
            }
            table.codepoints(|code| {
                if let (Some(c), Some(g)) = (char::from_u32(code), table.glyph_index(code)) {
                    glyphs.entry(c).or_insert(g.0);
                }
            });
        }
        let glyph = |n| face.glyph_hor_advance(ttf_parser::GlyphId(n)).unwrap_or(0);
        let advances = (0..face.number_of_glyphs()).map(glyph).collect();
        let (mut ascent, mut descent, gap) =
            (face.ascender() as f32, -face.descender() as f32, face.line_gap().max(0) as f32);
        let mut height = ascent + descent + gap;
        if let Some(os2) = face.tables().os2 {
            let (a, d) = (os2.windows_ascender() as f32, -os2.windows_descender() as f32);
            if os2.use_typographic_metrics() {
                (ascent, descent) = (os2.typographic_ascender() as f32, -os2.typographic_descender() as f32);
                height = ascent + descent + os2.typographic_line_gap().max(0) as f32;
            } else if a + d > 0.0 {
                (ascent, descent) = (a, d);
                height = height.max(a + d);
            }
        }
        if info.post_script_name == "CambriaMath" {
            // It has room for the highest signs of formulas, which are not
            // made of letters here.
            (ascent, descent, height) = (0.95 * unit, 0.222 * unit, 1.172 * unit);
        }
        let mut faces = self.faces.borrow_mut();
        let new = Rc::new(Face {
            number: faces.len(),
            name: info.post_script_name.clone(),
            index: info.index,
            glyphs,
            advances,
            unit,
            ascent: ascent / unit,
            descent: descent / unit,
            height: height / unit,
            thicken: bold && info.weight.0 < 600,
            slant: italic && info.style == Style::Normal,
            data,
            shaper: OnceCell::new(),
            pairs: Default::default(),
        });
        faces.push(new.clone());
        Some(new)
    }

    /// The font for a name in a document, or the one that is most like it.
    pub fn face(&self, name: &str, bold: bool, italic: bool) -> Option<Rc<Face>> {
        let key = (name.trim().to_lowercase(), bold, italic);
        if let Some(f) = self.named.borrow().get(&key) {
            return f.clone();
        }
        let weight = if bold { 700 } else { 400 };
        // "Times New Roman CYR" and the names of fonts inside of PDF files.
        let wanted = key.0.clone();
        let plain = wanted.split('+').next_back().unwrap_or(&wanted);
        let plain = [" cyr", " ce", " greek", " (cyrillic)", "mt"].iter().fold(plain, |n, e| n.trim_end_matches(e));
        let similar = SIMILAR.iter().filter(|s| s.contains(&plain)).flat_map(|s| s.iter()).copied();
        let names = [wanted.as_str(), plain].into_iter().chain(similar).chain(FALLBACK.iter().copied());
        let mut ids = names.filter_map(|n| search(n, weight, italic));
        let face = ids.next().and_then(|id| self.load(id, bold, italic));
        // On a system without any of these fonts there is at least some other.
        let face = face.or_else(|| KNOWN.db.faces().find_map(|f| self.load(f.id, bold, italic)));
        self.named.borrow_mut().insert(key, face.clone());
        face
    }

    /// Another font for a letter that a font does not have.
    fn other(&self, c: char, bold: bool, italic: bool) -> Option<Rc<Face>> {
        if let Some(f) = self.instead.borrow().get(&(c, bold, italic)) {
            return f.clone();
        }
        let weight = if bold { 700 } else { 400 };
        // Many italic fonts have no such letters, then the upright ones are inclined.
        let faces = |italics| FALLBACK.iter().filter_map(move |n| self.load(search(n, weight, italics)?, bold, italic));
        let found = faces(italic).find(|f| f.glyph(c).is_some()).or_else(|| faces(false).find(|f| f.glyph(c).is_some()));
        self.instead.borrow_mut().insert((c, bold, italic), found.clone());
        found
    }

    /// The same as `letters` for scripts whose letters have to be put together.
    pub fn joined(&self, face: &Rc<Face>, text: &str, bold: bool, italic: bool, backwards: bool) -> Vec<(Rc<Face>, Vec<Letter>)> {
        let mut parts: Vec<(Rc<Face>, String)> = Vec::new();
        for c in text.chars().filter(|c| !c.is_control()) {
            // Signs that belong to the letter before them stay with it.
            let part = is_attached(c).then(|| parts.last().map(|p| p.0.clone())).flatten();
            let own = || face.glyph(c).map(|_| face.clone());
            let face = part.or_else(own).or_else(|| self.other(c, bold, italic)).unwrap_or_else(|| face.clone());
            match parts.last_mut() {
                Some((f, text)) if f.number == face.number => text.push(c),
                _ => parts.push((face, c.to_string())),
            }
        }
        let shape = |(face, text): (Rc<Face>, String)| face.shape(&text, backwards, &[]).map(|l| (face, l));
        parts.into_iter().filter_map(shape).collect()
    }

    /// Divides a text into parts of one font each, with the glyphs of its letters.
    pub fn letters(&self, face: &Rc<Face>, text: &str, bold: bool, italic: bool) -> Vec<(Rc<Face>, Vec<Letter>)> {
        let mut out: Vec<(Rc<Face>, Vec<Letter>)> = Vec::new();
        for c in text.chars() {
            // Signs that only tell how to join or to show others.
            if matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{fe0e}' | '\u{fe0f}' | '\u{feff}' | '\u{ad}')
                || c.is_control()
            {
                continue;
            }
            let own = face.glyph(c).map(|g| (face.clone(), g));
            let (face, (glyph, width)) = own.unwrap_or_else(|| match self.other(c, bold, italic) {
                Some(f) => (f.clone(), f.glyph(c).unwrap_or_default()),
                None => (face.clone(), (0, face.advance(0))),
            });
            let letter = Letter { c, glyph, moved: (0, 0), width };
            match out.last_mut() {
                Some((f, letters)) if f.number == face.number => letters.push(letter),
                _ => out.push((face, vec![letter])),
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Letter {
    pub c: char,
    pub glyph: u16,
    /// How far the glyph is moved to the right and up, in parts of `MOVED`.
    pub moved: (i8, i8),
    /// In sizes of the font.
    pub width: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn some_font_is_always_found() {
        let fonts = Fonts::default();
        let a = fonts.face("There Is No Such Font", false, false).unwrap();
        let (glyph, width) = a.glyph('m').unwrap();
        assert!(glyph > 0 && width > a.glyph('i').unwrap().1);
        assert!(a.ascent > 0.5 && a.height >= a.ascent);
        assert!(Rc::ptr_eq(&a, &fonts.face(" there is no such font", false, false).unwrap()));
        let parts = fonts.letters(&a, "a\u{200b}b", false, false);
        assert_eq!(parts[0].1.len(), 2);
    }

    #[test]
    fn letters_stand_nearer() {
        // There are fonts without it, so only the direction is sure.
        let face = Fonts::default().face("Calibri", false, false).unwrap();
        assert!(face.kern('A', 'V') <= 0.0);
        assert_eq!((face.kern('n', 'n'), face.kern('\u{1}', 'A')), (0.0, 0.0));
        #[cfg(windows)]
        assert!((-0.1..-0.01).contains(&face.kern('A', 'V')));
    }

    #[test]
    fn a_font_taken_apart_is_still_a_font() {
        let fonts = Fonts::default();
        for (bold, italic) in [(false, false), (true, false), (false, true)] {
            let face = fonts.face("Cambria", bold, italic).unwrap();
            let (file, _) = face.file();
            let again = ttf_parser::Face::parse(&file, 0).unwrap();
            let glyph = again.glyph_index('ж').or(again.glyph_index('g')).unwrap();
            assert_eq!(again.glyph_hor_advance(glyph).unwrap() as f32 / again.units_per_em() as f32, face.advance(glyph.0));
        }
    }
}
