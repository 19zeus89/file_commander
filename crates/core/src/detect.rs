//! What a file really is. The name may be wrong or may say nothing, and some
//! extensions belong to several programs: ".stp" is a model or a session of a
//! logic analyzer, ".ts" is a program or a video. So the beginning of the file
//! is compared with what files with such a name look like.

use crate::view;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Enough to tell the types from each other.
pub const HEAD: usize = 4096;

/// The type of a file that its name does not tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The extension that such files normally have.
    pub ext: Cow<'static, str>,
    /// The picture in the library if the extension has not the right one.
    pub picture: Option<&'static str>,
    /// The name is wrong or says nothing. Otherwise the extension is not known
    /// here, and somebody else may know better what it is.
    pub sure: bool,
}

impl Found {
    /// The path with the right extension: for everything that goes by names.
    pub fn name(&self, path: &Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".");
        name.push(&*self.ext);
        path.with_file_name(name)
    }
}

/// A type and all extensions of files that begin in the same way.
const TYPES: &[(&str, &str)] = &[
    ("png", "png apng"),
    // Photos of cameras are TIFF inside.
    ("jpg", "jpg jpeg jpe jfif jif mpo thm"),
    ("gif", "gif"),
    ("bmp", "bmp dib"),
    ("webp", "webp"),
    ("ico", "ico"),
    ("cur", "cur"),
    ("tif", "tif tiff dng nef nrw cr2 arw srf sr2 pef raw rw2 orf 3fr erf kdc dcr mos iiq fff gpr"),
    ("psd", "psd psb"),
    ("pdf", "pdf ai pdfa fdf"),
    ("rtf", "rtf doc wri"),
    ("docx", "docx docm dotx dotm"),
    ("xlsx", "xlsx xlsm xltx xltm xlsb xlam"),
    ("pptx", "pptx pptm ppsx ppsm potx potm"),
    ("odt", "odt ott fodt"),
    ("ods", "ods ots"),
    ("odp", "odp otp"),
    ("epub", "epub"),
    ("3mf", "3mf"),
    (
        "zip",
        "zip jar war ear apk xapk apks apkm aab cbz xpi whl nupkg vsix docx docm dotx dotm xlsx xlsm xltx xltm xlsb \
         xlam pptx pptm ppsx ppsm potx potm odt ott ods ots odp otp odg odf epub 3mf vsdx fcstd sketch kmz ipa appx \
         msix xps oxps pages numbers key stpz stepz ora kra f3d mscz sb3 crx maff pbix aar egg love gz exe thmx",
    ),
    (
        "ole",
        "doc dot xls xlt xla ppt pps pot msi msp msg vsd vss pub mpp db suo sldprt sldasm slddrw prtdot asmdot drwdot \
         docx docm dotx dotm xlsx xlsm xltx xltm xlsb pptx pptm ppsx ppsm potx potm max ipt iam idw rfa rvt one wps \
         et dps hwp schdoc pcbdoc schlib pcblib intlib qbw opj",
    ),
    ("7z", "7z cb7 exe"),
    ("rar", "rar cbr"),
    ("gz", "gz tgz svgz emz wmz stpz stepz wrz blend crate dia adz gpz vgz mgz als prproj unitypackage aepx cpio"),
    ("bz2", "bz2 tbz tbz2 dmg"),
    ("xz", "xz txz"),
    ("zst", "zst tzst blend conda"),
    ("tar", "tar ova gem pax crate"),
    ("cab", "cab msu"),
    ("iso", "iso img udf"),
    ("exe", "exe dll sys scr com ocx cpl drv efi mui ax acm tsp pyd node fon ime winmd bpl"),
    ("so", "so o elf ko axf out bin ax prx a run appimage"),
    ("lib", "lib a deb ar"),
    ("class", "class"),
    ("wasm", "wasm"),
    ("sqlite", "sqlite sqlite3 db db3 s3db sl3 gpkg mbtiles kdb fossil"),
    ("wav", "wav wave bwf"),
    ("avi", "avi divx"),
    ("mp3", "mp3 mp2 mpga aac tta ape"),
    ("flac", "flac"),
    ("ogg", "ogg oga ogv opus spx ogx"),
    ("mid", "mid midi kar rmi"),
    ("mp4", "mp4 m4v m4a m4b m4p m4r mov qt 3gp 3g2 f4v heic heif hif avif cr3 insv"),
    ("mkv", "mkv webm mka mks mk3d"),
    ("wmv", "wmv wma asf"),
    ("flv", "flv f4v"),
    ("mpg", "mpg mpeg vob m1v m2v m2p"),
    ("mts", "mts m2ts ts tp trp tod m2t"),
    ("ttf", "ttf ttc otf"),
    ("otf", "otf ttf"),
    ("woff", "woff"),
    ("woff2", "woff2"),
    ("dwg", "dwg dwt"),
    ("dxf", "dxf"),
    ("step", "step stp p21 ifc stpnc"),
    ("glb", "glb vrm"),
    ("stl", "stl"),
    ("ply", "ply"),
    ("wrl", "wrl vrml"),
    ("3ds", "3ds"),
    ("fbx", "fbx"),
    ("blend", "blend blend1 blend2"),
    ("dae", "dae"),
    ("x3d", "x3d"),
    ("amf", "amf"),
    ("svg", "svg"),
    ("html", "html htm xhtml shtml php phtml asp aspx jsp vue hbs ejs tpl twig mht mhtml chm doc xls"),
    (
        "xml",
        "xml xsd xsl xslt xaml axaml svg html htm xhtml dae x3d amf fodt fods rss atom plist kml gpx csproj vcxproj \
         vbproj fsproj props targets filters user resx config manifest nuspec wsdl drawio ui qrc ts lpi lpk lps iml \
         storyboard xib strings jnlp osm tcx musicxml mxl brd sch lbr doc xls vdx fb2 opf ncx tmx tsx svgz ipxact \
         hwp xpr xise gise vsixmanifest slint launch sdf urdf",
    ),
    (
        "json",
        "json jsonc jsonl ndjson json5 jsonld geojson topojson webmanifest har ipynb gltf avsc map js mjs ts py yaml \
         yml lock ini conf cfg code-workspace sublime-project sublime-settings excalidraw bowerrc babelrc \
         eslintrc prettierrc",
    ),
    ("eml", "eml mht mhtml mbox"),
    ("pem", "pem key crt cer csr pub p7b p8 asc gpg sig ovpn ppk der"),
];

/// Extensions that say nothing about the contents.
const VAGUE: &str = "backup bak bck bkp old orig original tmp temp dat data txt text log out sav save saved copy new \
     bin file part unknown swp prev previous default dist sample example";
/// People see a text here, so only what is no doubt something else is shown in
/// another way.
const TEXT: &str = "txt text log out";
/// With a text inside these are certainly not what they are called.
const NEVER_TEXT: &str = "png jpg jpeg gif webp tif tiff ico pdf zip 7z rar docx xlsx pptx exe dll step stp mp4 mkv avi mp3 \
     flac jar apk glb 3mf sqlite";

/// Everything that can be told by the contents.
pub fn kinds() -> impl Iterator<Item = &'static str> {
    TYPES.iter().map(|t| t.0).chain(["c", "cpp", "v", "vhd", "sql", "py", "sh", "js", "rs", "ini", "yaml", "md", "csv", "tsv", "obj", "txt", "diff"])
}

fn is_in(list: &str, ext: &str) -> bool {
    !ext.is_empty() && list.split_ascii_whitespace().any(|e| e == ext)
}

fn split(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

fn is_vague(ext: &str) -> bool {
    ext.is_empty() || ext.ends_with('~') || ext.bytes().all(|b| b.is_ascii_digit()) || is_in(VAGUE, ext)
}

/// The name without ".bak", ".old.1" and the like: "a.rs.bak" is still a program.
fn inner_ext(name: &str) -> Option<String> {
    let mut name = name.trim_end_matches('~');
    loop {
        let (stem, ext) = split(name);
        if ext.is_empty() {
            return None;
        }
        if !is_vague(ext) {
            // A part of a sentence or of a version is not an extension.
            let plain = ext.len() <= 12 && ext.bytes().all(|b| b.is_ascii_alphanumeric());
            return plain.then(|| ext.to_string());
        }
        name = stem;
    }
}

/// The type of a file with this name and beginning, `None` if the name is right
/// or if nobody can tell.
pub fn detect(name: &str, head: &[u8], size: u64) -> Option<Found> {
    detect_with(name, head, &[], size)
}

/// `tail` is the end of a zip file: all names are written there.
fn detect_with(name: &str, head: &[u8], tail: &[u8], size: u64) -> Option<Found> {
    if head.is_empty() {
        return None;
    }
    let name = name.to_lowercase();
    let ext = split(&name).1;
    let vague = is_vague(ext) || name.ends_with('~');
    let known = TYPES.iter().any(|t| is_in(t.1, ext));
    let found = |ext: &'static str| Some(Found { ext: ext.into(), picture: None, sure: vague || known });

    let readable = !view::is_unreadable(head);
    let mut kind = by_mark(head, tail, size);
    // An address of a dll begins with "MZ" as well as a text does.
    if kind == Some("exe") && readable {
        kind = None;
    }
    let text = if readable { view::decode(head) } else { String::new() };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if kind.is_none() && readable {
        if is_signaltap(text) {
            return Some(Found { ext: "xml".into(), picture: Some("circuit"), sure: ext == "stp" || vague || known });
        }
        kind = by_text(text);
        // Templates and components of web pages begin with "<" too.
        if kind == Some("xml") && !text.starts_with("<?xml") && !vague && !is_in(NEVER_TEXT, ext) {
            kind = None;
        }
    }
    if let Some(kind) = kind {
        let family = if matches!(kind, "doc" | "xls" | "ppt") { "ole" } else { kind };
        let list = TYPES.iter().find(|t| t.0 == family).map_or("", |t| t.1);
        return if is_in(list, ext) || ext == kind { None } else { found(kind) };
    }
    if !readable {
        return None;
    }
    // Mistakes in a document do not make something else of it, but it has to
    // begin like one.
    let first = text.chars().next().unwrap_or_default();
    let is_other = match ext {
        "json" => !text.starts_with("//") && !text.starts_with("/*") && !"{[\"0123456789tfn".contains(first),
        "xml" | "svg" => first != '<',
        _ => is_in(NEVER_TEXT, ext),
    };
    if is_other && !text.is_empty() {
        return found(by_words(text).unwrap_or("txt"));
    }
    if is_in("txt text", ext) {
        // Colours do no harm if there is no doubt.
        return by_words(text).filter(|k| is_in("sh py pl rb php lua c cpp v vhd diff rs", k)).and_then(found);
    }
    if !vague || is_in(TEXT, ext) {
        return None;
    }
    if let Some(inner) = inner_ext(&name).filter(|e| !is_in(NEVER_TEXT, e)) {
        return Some(Found { ext: inner.into(), picture: None, sure: true });
    }
    found(by_words(text)?)
}

/// The path with the extension that fits to a text, for one that is being edited.
pub fn typed(path: &Path, text: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let head = &text[..text.floor_char_boundary(HEAD)];
    detect(&name, head.as_bytes(), text.len() as u64).map_or_else(|| path.to_path_buf(), |f| f.name(path))
}

/// What the beginning of a file tells.
pub struct Look {
    pub found: Option<Found>,
    pub is_text: bool,
}

/// Reads the beginning of a file and tells its type.
pub fn look(path: &Path) -> io::Result<Look> {
    let mut file = File::open(path)?;
    let mut head = Vec::with_capacity(HEAD);
    (&mut file).take(HEAD as u64).read_to_end(&mut head)?;
    Ok(Look { found: of_file(path, &mut file, &head), is_text: !view::is_unreadable(&head) })
}

/// The same if the beginning has been read already.
pub fn of_file(path: &Path, file: &mut (impl Read + Seek), head: &[u8]) -> Option<Found> {
    const TAIL: u64 = 64 << 10;
    let name = path.file_name()?.to_string_lossy();
    let size = file.seek(SeekFrom::End(0)).ok()?;
    let found = detect(&name, head, size)?;
    if found.ext != "zip" || size <= head.len() as u64 {
        return Some(found);
    }
    let mut tail = Vec::new();
    let _ = file.seek(SeekFrom::Start(size.saturating_sub(TAIL))).and_then(|_| file.take(TAIL).read_to_end(&mut tail));
    detect_with(&name, head, &tail, size)
}

fn has(data: &[u8], word: &[u8]) -> bool {
    memchr::memmem::find(data, word).is_some()
}

/// Files that begin with a sign of their own.
fn by_mark(h: &[u8], tail: &[u8], size: u64) -> Option<&'static str> {
    let at = |i: usize, mark: &[u8]| h.get(i..).is_some_and(|h| h.starts_with(mark));
    let word = |i: usize| h.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    Some(match h {
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0xff, 0xd8, 0xff, ..] => "jpg",
        _ if at(0, b"GIF87a") || at(0, b"GIF89a") => "gif",
        // The size is written in the file.
        [b'B', b'M', ..] if word(6) == Some(0) && word(14).is_some_and(|n| matches!(n, 12 | 40 | 52 | 56 | 64 | 108 | 124)) => "bmp",
        _ if at(0, b"RIFF") && at(8, b"WEBP") => "webp",
        _ if at(0, b"RIFF") && at(8, b"WAVE") => "wav",
        _ if at(0, b"RIFF") && at(8, b"AVI ") => "avi",
        [0, 0, 1, 0, n, 0, _, _, _, 0, ..] if *n > 0 && size > 22 => "ico",
        [0, 0, 2, 0, n, 0, _, _, _, 0, ..] if *n > 0 && size > 22 => "cur",
        _ if at(0, b"II*\0") || at(0, b"MM\0*") => "tif",
        _ if at(0, b"8BPS") => "psd",
        _ if at(0, b"%PDF-") => "pdf",
        _ if at(0, b"{\\rtf") => "rtf",
        [b'P', b'K', 3, 4, ..] | [b'P', b'K', 5, 6, ..] => by_zip(h, tail),
        [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1, ..] => by_ole(h),
        [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, ..] => "7z",
        _ if at(0, b"Rar!\x1a\x07") => "rar",
        [0x1f, 0x8b, 8, ..] => "gz",
        _ if at(0, b"BZh") && at(4, b"1AY&SY") => "bz2",
        [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => "xz",
        [0x28, 0xb5, 0x2f, 0xfd, ..] => "zst",
        _ if at(257, b"ustar") => "tar",
        _ if at(0, b"MSCF\0\0\0\0") => "cab",
        _ if at(0, b"MZ") => "exe",
        _ if at(0, b"\x7fELF") => "so",
        _ if at(0, b"!<arch>\n") => "lib",
        [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 30..=99, ..] => "class",
        _ if at(0, b"\0asm") => "wasm",
        _ if at(0, b"SQLite format 3\0") => "sqlite",
        _ if at(0, b"ID3") && h.get(3).is_some_and(|v| *v < 5) => "mp3",
        [0xff, 0xfa | 0xfb | 0xf2 | 0xf3, b, ..] if b >> 4 != 15 && b >> 4 != 0 && b >> 2 & 3 != 3 => "mp3",
        _ if at(0, b"fLaC") => "flac",
        _ if at(0, b"OggS") => "ogg",
        _ if at(0, b"MThd\0\0\0\x06") => "mid",
        _ if at(4, b"ftyp") => "mp4",
        [0x1a, 0x45, 0xdf, 0xa3, ..] => "mkv",
        [0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, ..] => "wmv",
        _ if at(0, b"FLV\x01") => "flv",
        [0, 0, 1, 0xba | 0xb3, ..] => "mpg",
        // Packets of the same length.
        [0x47, ..] if (1..5).all(|i| h.get(i * 188) == Some(&0x47)) => "mts",
        [_, _, _, _, 0x47, ..] if (1..5).all(|i| h.get(4 + i * 192) == Some(&0x47)) => "mts",
        [0, 1, 0, 0, 0, 1..=60, ..] if has(h, b"cmap") || has(h, b"glyf") => "ttf",
        _ if at(0, b"ttcf") => "ttf",
        _ if at(0, b"OTTO") => "otf",
        _ if at(0, b"wOFF") => "woff",
        _ if at(0, b"wOF2") => "woff2",
        _ if at(0, b"AC10") => "dwg",
        _ if at(0, b"AutoCAD Binary DXF") => "dxf",
        _ if at(0, b"glTF") && word(4).is_some_and(|v| v < 10) => "glb",
        _ if at(0, b"Kaydara FBX Binary") => "fbx",
        _ if at(0, b"BLENDER") => "blend",
        _ if at(0, b"ply\n") || at(0, b"ply\r") => "ply",
        // Such a file has no sign, but its size follows from the number of parts.
        _ if word(80).is_some_and(|n| n > 0 && 84 + 50 * n as u64 == size) => "stl",
        _ if at(0, b"MM") && word(2).is_some_and(|n| n as u64 == size) => "3ds",
        _ => return None,
    })
}

/// Old documents of Office are told by the names of their parts, if these are
/// near the beginning.
fn by_ole(head: &[u8]) -> &'static str {
    let parts = [("WordDocument", "doc"), ("PowerPoint Document", "ppt"), ("Workbook", "xls")];
    let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    parts.iter().find(|p| has(head, &wide(p.0))).map_or("ole", |p| p.1)
}

/// Many programs keep their documents in zip files.
fn by_zip(head: &[u8], tail: &[u8]) -> &'static str {
    let has = |word: &[u8]| has(head, word) || has(tail, word);
    // This one is always the first and is not packed.
    let starts = |kind: &[u8]| head.get(30..).is_some_and(|h| h.starts_with(b"mimetype") && self::has(&h[..h.len().min(120)], kind));
    match () {
        _ if starts(b"epub+zip") => "epub",
        _ if starts(b"opendocument.text") => "odt",
        _ if starts(b"opendocument.spreadsheet") => "ods",
        _ if starts(b"opendocument.presentation") => "odp",
        _ if !has(b"[Content_Types].xml") => "zip",
        _ if has(b"word/document") => "docx",
        _ if has(b"xl/workbook") => "xlsx",
        _ if has(b"ppt/presentation") => "pptx",
        _ if has(b"3D/3dmodel") => "3mf",
        _ => "zip",
    }
}

/// Sessions of the logic analyzer of Quartus.
fn is_signaltap(text: &str) -> bool {
    text.starts_with('<') && text.contains("<session") && (text.contains("jtag_chain") || text.contains("sld_signaltap"))
}

/// Texts of which there is no doubt.
fn by_text(t: &str) -> Option<&'static str> {
    let start = |words: &[&str]| words.iter().any(|w| t.get(..w.len()).is_some_and(|s| s.eq_ignore_ascii_case(w)));
    if start(&["ISO-10303-21"]) {
        return Some("step");
    }
    if start(&["#VRML"]) {
        return Some("wrl");
    }
    if start(&["-----BEGIN ", "ssh-rsa ", "ssh-ed25519 ", "PuTTY-User-Key-File"]) {
        return Some("pem");
    }
    if start(&["solid"]) && t.contains("facet normal") && t.contains("outer loop") {
        return Some("stl");
    }
    if is_dxf(t) {
        return Some("dxf");
    }
    if start(&["<!doctype html", "<html"]) {
        return Some("html");
    }
    if t.starts_with('<') {
        return by_xml(t);
    }
    is_json(t).then_some("json")
}

/// A number and a word on lines of their own.
fn is_dxf(t: &str) -> bool {
    let mut lines = t.lines().map(str::trim);
    // Notes stand under the number 999.
    while let (Some(code), Some(value)) = (lines.next(), lines.next()) {
        match (code, value) {
            ("999", _) => {}
            ("0", "SECTION") => return true,
            _ => return false,
        }
    }
    false
}

/// The kind of the document is the name of its first element.
fn by_xml(t: &str) -> Option<&'static str> {
    let declared = t.starts_with("<?xml");
    let mut rest = t;
    let root = loop {
        rest = rest.trim_start();
        let end = if rest.starts_with("<!--") {
            "-->"
        } else if rest.starts_with("<?") {
            "?>"
        } else if rest.starts_with("<!") {
            ">"
        } else {
            break rest.strip_prefix('<').unwrap_or_default();
        };
        match rest.find(end) {
            Some(i) => rest = &rest[i + end.len()..],
            None => break "",
        }
    };
    let len = root.find(|c: char| !c.is_alphanumeric() && !"_-.:".contains(c)).unwrap_or(root.len());
    let name = root[..len].rsplit(':').next().unwrap_or_default();
    Some(match name {
        "svg" => "svg",
        "html" => "html",
        "COLLADA" => "dae",
        "X3D" => "x3d",
        "amf" => "amf",
        _ if declared => "xml",
        // A text may begin with "<" too.
        _ if name.starts_with(char::is_alphabetic) && (root.contains("</") || root.contains("/>")) => "xml",
        _ => return None,
    })
}

/// Whether the beginning of a text obeys the rules of JSON. Several values may
/// follow each other. Only objects and lists count: a number is no document.
fn is_json(t: &str) -> bool {
    #[derive(PartialEq, Clone, Copy)]
    enum Want {
        Value,
        ValueOrEnd,
        Key,
        KeyOrEnd,
        Colon,
        CommaOrEnd,
    }
    let b = t.as_bytes();
    if !matches!(b.first(), Some(b'{' | b'[')) {
        return false;
    }
    let mut stack = Vec::new();
    let mut want = Want::Value;
    let mut parts = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        i += 1;
        if c.is_ascii_whitespace() {
            continue;
        }
        parts += 1;
        let value = matches!(want, Want::Value | Want::ValueOrEnd);
        match c {
            b'{' | b'[' if value => {
                stack.push(c);
                want = if c == b'{' { Want::KeyOrEnd } else { Want::ValueOrEnd };
                continue;
            }
            b'}' | b']' => {
                let open = if c == b'}' { b'{' } else { b'[' };
                let may = matches!(want, Want::CommaOrEnd | Want::KeyOrEnd | Want::ValueOrEnd);
                if !may || stack.pop() != Some(open) {
                    return false;
                }
            }
            b',' if want == Want::CommaOrEnd => {
                want = if stack.last() == Some(&b'{') { Want::Key } else { Want::Value };
                continue;
            }
            b':' if want == Want::Colon => {
                want = Want::Value;
                continue;
            }
            b'"' if value || matches!(want, Want::Key | Want::KeyOrEnd) => {
                loop {
                    match b.get(i) {
                        // The rest of the file has not been read.
                        None => return true,
                        Some(b'\\') => i += 2,
                        Some(b'"') => break,
                        Some(b'\n') => return false,
                        Some(_) => i += 1,
                    }
                }
                i += 1;
                if !value {
                    want = Want::Colon;
                    continue;
                }
            }
            _ if value => {
                let end = b[i..].iter().position(|c| !c.is_ascii_alphanumeric() && !b"+-.".contains(c));
                let Some(end) = end else { return parts > 2 };
                let word = &t[i - 1..i + end];
                i += end;
                if !matches!(word, "true" | "false" | "null") && word.parse::<f64>().map_or(true, |n| !n.is_finite()) {
                    return false;
                }
            }
            _ => return false,
        }
        want = if stack.is_empty() { Want::Value } else { Want::CommaOrEnd };
        // What follows has to be another document.
        if stack.is_empty() && !matches!(t[i..].trim_start().as_bytes().first(), None | Some(b'{' | b'[')) {
            return false;
        }
    }
    true
}

/// Languages and tables that can only be guessed. The name says nothing here,
/// so a mistake costs nothing but wrong colours.
fn by_words(t: &str) -> Option<&'static str> {
    // The last line may be torn.
    let whole = t.rsplit_once('\n').map_or(t, |p| p.0);
    let lines: Vec<&str> = whole.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).take(200).collect();
    let first = *lines.first()?;
    let begins = |word: &str| lines.iter().filter(|l| l.starts_with(word)).count();
    if let Some(program) = first.strip_prefix("#!") {
        let known = [("python", "py"), ("perl", "pl"), ("ruby", "rb"), ("node", "js"), ("php", "php"), ("lua", "lua")];
        return Some(known.iter().find(|k| program.contains(k.0)).map_or("sh", |k| k.1));
    }
    if first.starts_with("diff --git ") || begins("--- ") > 0 && begins("+++ ") > 0 && begins("@@ ") > 0 {
        return Some("diff");
    }
    if begins("#include") > 0 {
        let cpp = ["class ", "namespace ", "template", "std::", "using "].iter().any(|w| whole.contains(w));
        return Some(if cpp { "cpp" } else { "c" });
    }
    let module = |l: &&str| l.starts_with("module ") && (l.ends_with(['(', ',', ';']) || l.contains('('));
    if begins("`timescale") > 0 || lines.iter().any(module) {
        return Some("v");
    }
    // Corners and faces of a model.
    let numbers = |l: &&str| l.starts_with("v ") && l.split_whitespace().skip(1).filter(|n| n.parse::<f32>().is_ok()).count() > 2;
    if lines.iter().filter(|l| numbers(l)).count() > 2 {
        return Some("obj");
    }
    let small = whole.to_ascii_lowercase();
    if small.contains("library ieee") || small.contains("\narchitecture ") && small.contains("entity ") {
        return Some("vhd");
    }
    let sql = ["create table ", "insert into ", "drop table ", "alter table ", "create database "];
    if whole.contains(';') && sql.iter().any(|w| small.starts_with(w) || small.contains(&format!("\n{w}"))) {
        return Some("sql");
    }
    if small.starts_with("@echo off") {
        return Some("bat");
    }
    let ends = |c: char| lines.iter().filter(|l| l.ends_with(c)).count();
    if (whole.contains("fn ") && (whole.contains("let ") || whole.contains("pub "))) && ends('{') > 0 && ends(';') > 0 {
        return Some("rs");
    }
    let imports = begins("import ") + begins("from ");
    if ends(';') == 0 && lines.iter().any(|l| (l.starts_with("def ") || l.starts_with("class ")) && l.ends_with(':'))
        || imports > 1 && ends(':') > 0 && ends(';') == 0
    {
        return Some("py");
    }
    if ["function ", "const ", "let ", "var "].iter().any(|w| begins(w) > 0) && ends('{') + ends(';') > 1 {
        return Some("js");
    }
    if is_settings(&lines) {
        return Some("ini");
    }
    if first.starts_with("# ") && ["\n## ", "\n```", "]("].iter().any(|w| whole.contains(w)) {
        return Some("md");
    }
    if is_yaml(&lines) {
        return Some("yaml");
    }
    table(&lines)
}

/// "[part]" and "name = value" and nothing else.
fn is_settings(lines: &[&str]) -> bool {
    let is_part = |l: &str| l.starts_with('[') && l.ends_with(']');
    let mut rows = lines.iter().map(|l| l.trim()).filter(|l| !l.starts_with(['#', ';'])).peekable();
    rows.peek().is_some_and(|l| is_part(l)) && rows.all(|l| is_part(l) || l.contains('='))
}

fn is_yaml(lines: &[&str]) -> bool {
    let is_row = |l: &str| {
        let l = l.trim_start();
        let l = l.strip_prefix("- ").unwrap_or(l);
        let name = l.split(':').next().unwrap_or_default();
        l.starts_with('#')
            || l.len() > name.len()
                && (l.ends_with(':') || l.contains(": "))
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./".contains(&b))
    };
    let is_item = |l: &str| l.trim_start().starts_with("- ");
    let start = lines[0] == "---" || lines[0].starts_with("%YAML");
    let rows = &lines[start as usize..];
    let named = rows.iter().filter(|l| is_row(l)).count();
    let deep = rows.iter().any(|l| l.starts_with(' ') || is_item(l));
    (start && named > 0 || named > 2 && deep) && rows.iter().all(|l| is_row(l) || is_item(l))
}

/// The same number of the same signs in all lines.
fn table(lines: &[&str]) -> Option<&'static str> {
    let count = |l: &str, sign: char| {
        let mut quoted = false;
        let outside = |c: &char| {
            quoted ^= *c == '"';
            !quoted && *c == sign
        };
        l.chars().filter(outside).count()
    };
    let kinds = [('\t', "tsv", 1), (';', "csv", 1), (',', "csv", 2)];
    let same = |sign, least| {
        let n = count(lines[0], sign);
        n >= least && lines.len() > 2 && lines.iter().take(30).all(|l| count(l, sign) == n)
    };
    kinds.iter().find(|k| same(k.0, k.2)).map(|k| k.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(name: &str, head: &[u8]) -> Option<String> {
        detect(name, head, head.len() as u64).map(|f| f.ext.into_owned())
    }

    fn is(name: &str, head: impl AsRef<[u8]>, kind: &str) {
        assert_eq!(ext(name, head.as_ref()).as_deref(), Some(kind), "{name}");
    }

    fn right(name: &str, head: impl AsRef<[u8]>) {
        assert_eq!(ext(name, head.as_ref()), None, "{name}");
    }

    const STEP: &str = "ISO-10303-21;\nHEADER;\nFILE_DESCRIPTION(('a'),'2;1');\nENDSEC;\nDATA;\n";
    const TAP: &str = "<session jtag_chain=\"USB-Blaster\" sof_file=\"\">\n  <display_tree gui_logging_enabled=\"0\"/>\n";

    #[test]
    fn one_name_for_two_programs() {
        right("a.stp", STEP);
        let tap = detect("a.stp", TAP.as_bytes(), 900).unwrap();
        assert_eq!((&*tap.ext, tap.picture, tap.sure), ("xml", Some("circuit"), true));
        is("a.jpg", TAP, "xml");
        is("a.stp", "just a few words\n", "txt");
        right("a.ts", "export const a = 1;\n");
        let mut packets = vec![0u8; 188 * 6];
        packets.iter_mut().step_by(188).for_each(|b| *b = 0x47);
        right("a.ts", &packets);
        is("a.dat", &packets, "mts");
        right("a.obj", "v 0 0 0\nv 1 0 0\nf 1 2 3\n");
    }

    #[test]
    fn wrong_names() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        right("a.PNG", png);
        is("a.jpg", png, "png");
        is("a.txt", png, "png");
        is("noext", png, "png");
        is("a.dat", b"%PDF-1.7\n%\xe2\xe3\n1 0 obj", "pdf");
        is("a.pdf", "This was never a document.\n", "txt");
        is("model.dat", STEP, "step");
        // Another program knows this extension.
        let f = detect("a.sldx", png, 16).unwrap();
        assert_eq!((&*f.ext, f.sure), ("png", false));
        right("a.png", b"");
        right("a.dat", b"\x01\x02\x03\x04\0\0\xff\xfe\x10");
    }

    #[test]
    fn documents_in_zip() {
        let zip = |inner: &str| [&b"PK\x03\x04\x14\0\0\0\x08\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"[..], inner.as_bytes()].concat();
        is("a.bin", zip("a.txt"), "zip");
        is("a.bin", zip("[Content_Types].xml word/document.xml"), "docx");
        is("a", zip("mimetypeapplication/epub+zip"), "epub");
        for name in ["a.docx", "a.jar", "a.zip", "a.3mf"] {
            right(name, zip("a.txt"));
        }
        is("a.txt", zip("[Content_Types].xml xl/workbook.xml"), "xlsx");
        // A document with a password.
        right("a.docx", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\0\0\0\0");
        // All names are at the end of a large file.
        let dir = std::env::temp_dir().join(format!("commander-detect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("large.bin");
        let mut data = zip("[Content_Types].xml");
        data.extend(std::iter::repeat_n(7u8, 200_000));
        data.extend(b"PK\x01\x02 word/document.xml PK\x05\x06");
        std::fs::write(&path, data).unwrap();
        assert_eq!(look(&path).unwrap().found.unwrap().ext, "docx");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json() {
        for name in ["claude.json.backup", "a.txt", "a.bak", "a", "a.dat"] {
            is(name, "{\n  \"numStartups\": 12,\n  \"list\": [1, -2.5e3, true, null, {\"a\": \"b\\\"c\"}],\n  \"cut", "json");
        }
        right("a.json", "{\"a\": 1}");
        right("a.js", "{\"a\": 1}");
        is("a", "[]", "json");
        is("a", "{\"a\":1}\n{\"a\":2}\n", "json");
        is("a", "\u{feff}{\"a\":1}", "json");
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain("{\"a\": 1}".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        is("a.txt", wide, "json");
        for text in ["[main] started", "{ int a; }", "[12:30:01] hello", "{\"a\" 1}", "[1, 2] and more", "{}{", "{a: 1}"] {
            let found = ext("a.txt", text.as_bytes());
            assert!(found.is_none() || text == "{}{", "{text}: {found:?}");
        }
    }

    #[test]
    fn xml() {
        is("a.txt", "<?xml version=\"1.0\"?>\n<!-- note -->\n<svg:svg width=\"1\"/>", "svg");
        is("a.bak", "<?xml version=\"1.0\"?><note/>", "xml");
        is("a.json", "<?xml version=\"1.0\"?><note/>", "xml");
        is("a.xml", "#include <stdio.h>\nint main();\n", "c");
        is("a.png", "#include <stdio.h>\nint main();\n", "c");
        is("a.json", "Only words.\n", "txt");
        right("a.json", "{ \"a\": 1,, }");
        is("a", "<!DOCTYPE html><html>", "html");
        right("a.csproj", "<Project Sdk=\"x\"></Project>");
        right("a.xls", "<html><table>");
        right("a.txt", "< this is not xml");
    }

    #[test]
    fn copies_of_programs() {
        is("main.rs.bak", "// nothing special\n", "rs");
        is("main.c.old.1", "/* nothing special */\n", "c");
        is("main.py~", "x = 1\n", "py");
        right("notes.txt.bak", "Only words.\n");
        is("a.txt", "#include <stdio.h>\nint a;\n", "c");
        right("a.log", "#include <stdio.h>\nint a;\n");
        right("a.txt", "[part]\nname = 1\n");
    }

    #[test]
    fn languages() {
        is("a", "#!/usr/bin/env python3\nprint(1)\n", "py");
        is("a", "#!/bin/bash\nls\n", "sh");
        is("a", "#include <stdio.h>\nint main() { return 0; }\n", "c");
        is("a.old", "module top(input clk);\nendmodule\n", "v");
        is("a", "# note\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n", "obj");
        is("a.json", "-- note\ncreate table a(b int);\n", "sql");
        is("a.old", "library IEEE;\nuse ieee.std_logic_1164.all;\n", "vhd");
        is("a.bak", "import os\nimport sys\n\ndef main():\n    pass\n", "py");
        is("a.bak", "use std::fs;\nfn main() {\n    let a = 1;\n}\n", "rs");
        is("a.bak", "; note\n[part]\nname = 1\n", "ini");
        is("a.bak", "name: a\nlist:\n  - b\nother: 1\n", "yaml");
        is("a.dat", "a;b;c\n1;2;3\n4;\"5;6\";7\n", "csv");
        is("a.dat", "a\tb\n1\t2\n3\t4\n", "tsv");
        is("a", "# Title\n\nText\n\n## Part\n", "md");
        is("a", "diff --git a/x b/x\n", "diff");
        for text in ["module by module the work goes on\nand on\n", "Dear friends, hello, all\nThis is a letter.\nBye.\n", "a\nb\nc\n", "10:30: start\n10:31: end\n"] {
            right("a.dat", text);
        }
    }

    #[test]
    fn texts_that_are_edited() {
        let code = "`timescale 1ns/1ps\nmodule top(input clk);\nendmodule\n";
        let name = |name: &str, text: &str| typed(&Path::new("dir").join(name), text).file_name().unwrap().to_owned();
        assert_eq!(name("a.png", code), "a.png.v");
        assert_eq!(name("a.v", code), "a.v");
        // A log stays a log.
        assert_eq!(name("a.log", code), "a.log");
        assert_eq!(name("a.png", ""), "a.png");
        // The text is not cut in the middle of a letter.
        assert_eq!(name("main.rs.bak", &"ж".repeat(HEAD)), "main.rs.bak.rs");
        assert_eq!(name("main.rs.bak", &format!("x{}", "ж".repeat(HEAD))), "main.rs.bak.rs");
    }

    #[test]
    fn table_is_whole() {
        for (kind, list) in TYPES {
            let mut seen = std::collections::HashSet::new();
            assert!(list.split_ascii_whitespace().all(|e| seen.insert(e)), "{kind}: written twice");
        }
    }

    /// Files with a list of their real types: COMMANDER_TYPES is the folder.
    #[test]
    #[ignore = "needs a folder with files"]
    fn accuracy() {
        let root = PathBuf::from(std::env::var("COMMANDER_TYPES").unwrap());
        let part = std::env::var("COMMANDER_PART").unwrap_or_default();
        let list = std::fs::read_to_string(root.join("_manifest.csv")).unwrap();
        let mut wrong = std::collections::BTreeMap::<String, (usize, String)>::new();
        let (mut count, mut time) = (0, std::time::Duration::ZERO);
        for line in list.lines().skip(1).filter(|l| l.starts_with(&part)) {
            let mut parts = line.rsplitn(4, ',');
            let (right, _, real, path) = (parts.next(), parts.next(), parts.next().unwrap(), parts.next().unwrap());
            let path = root.join(path.trim_matches('"'));
            let Ok(mut file) = std::fs::File::open(&path) else { continue };
            let mut head = Vec::new();
            (&mut file).take(HEAD as u64).read_to_end(&mut head).unwrap();
            let start = std::time::Instant::now();
            let found = of_file(&path, &mut file, &head);
            time += start.elapsed();
            count += 1;
            let told = found.map_or("-".into(), |f| f.ext.into_owned());
            let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            let key = format!("{} {real:16} as {:8} -> {told}", if right == Some("yes") { "right" } else { "WRONG" }, ext);
            let entry = wrong.entry(key).or_insert((0, path.display().to_string()));
            entry.0 += 1;
        }
        for (key, (n, example)) in wrong {
            println!("{n:6} {key}   {example}");
        }
        println!("{count} files, {:?} each", time / count.max(1));
    }
}
