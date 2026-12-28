//! Three-dimensional models for the viewer: what they are made of is read in
//! the background, pictures of them are drawn there, too.

mod brep;
mod dae;
mod draw;
mod dxf;
mod fbx;
mod geom;
mod gltf;
mod hatch;
mod iges;
mod letters;
mod mesh;
mod note;
mod nurbs;
mod obj;
mod off;
mod part21;
mod ply;
mod sat;
mod stage;
mod step;
mod stl;
mod surface;
mod tds;
mod threemf;
mod vrml;
mod words;
mod xml;

pub use draw::{Camera, Side, Style};
pub use geom::V3;
pub use stage::{Info, Shot, Stage};

use mesh::{Builder, Model};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Larger files are not read into the memory.
pub const LIMIT: u64 = 4 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    Damaged,
    TooLarge,
    Unreadable,
    /// There is nothing in the file that could be shown.
    Empty,
    /// The way something is written there is not known.
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Step,
    Iges,
    Stl,
    Obj,
    Ply,
    Off,
    ThreeMf,
    Amf,
    Gltf,
    Dae,
    Fbx,
    Tds,
    Vrml,
    X3d,
    Dxf,
}

/// The kind of a model, judging by the name of a file; what only looks like
/// one by its name is told by its beginning.
pub fn kind(path: &Path) -> Option<Kind> {
    kind_as(path, path)
}

/// The same for a file that has not the right name.
pub fn kind_as(name: &Path, path: &Path) -> Option<Kind> {
    let kind = match name.extension()?.to_string_lossy().to_lowercase().as_str() {
        "step" | "stp" | "p21" | "stpz" | "stepz" => Kind::Step,
        "iges" | "igs" => Kind::Iges,
        "stl" => Kind::Stl,
        "obj" => Kind::Obj,
        "ply" => Kind::Ply,
        "off" => Kind::Off,
        "3mf" => Kind::ThreeMf,
        "amf" => Kind::Amf,
        "gltf" | "glb" => Kind::Gltf,
        "dae" => Kind::Dae,
        "fbx" => Kind::Fbx,
        "3ds" => Kind::Tds,
        "wrl" | "vrml" | "wrz" => Kind::Vrml,
        "x3d" => Kind::X3d,
        "dxf" => Kind::Dxf,
        _ => return None,
    };
    let mut head = Vec::new();
    File::open(path).and_then(|f| f.take(4096).read_to_end(&mut head)).ok()?;
    let is_text = !head.contains(&0);
    let is_packed = head.starts_with(&[0x1f, 0x8b]) || head.starts_with(b"PK");
    let has = |word: &[u8]| head.windows(word.len()).any(|w| w == word);
    // The last columns of a card tell which part of the file it belongs to.
    let has_cards = || head.split(|b| matches!(b, b'\n' | b'\r')).any(|l| matches!(l.get(72), Some(b'S' | b'C')));
    match kind {
        // Logic analyzers keep their sessions under the same name.
        Kind::Step if !is_packed && !has(b"ISO-10303") && !has(b"HEADER") => None,
        Kind::Iges if !has_cards() => None,
        // Compilers use the same name for something else.
        Kind::Obj | Kind::Off | Kind::Iges if !is_text => None,
        Kind::Ply if !head.starts_with(b"ply") => None,
        Kind::Dxf if !has(b"SECTION") && !head.starts_with(dxf::BINARY) => None,
        Kind::Tds if !head.starts_with(b"MM") => None,
        _ => Some(kind),
    }
}

/// What a reader may use besides the file itself.
struct Env<'a> {
    dir: PathBuf,
    stop: &'a AtomicBool,
}

impl Env<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Another file that the model needs. Only those next to it or deeper are
    /// read, whatever the model asks for.
    fn file(&self, name: &str) -> Option<Vec<u8>> {
        let name = name.trim().trim_matches('"').replace('\\', "/");
        let path = Path::new(&name);
        let near = path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        let read = |p: &Path| {
            let p = self.dir.join(p);
            let small = p.metadata().is_ok_and(|m| m.is_file() && m.len() < 1 << 30);
            small.then(|| std::fs::read(p).ok()).flatten()
        };
        let whole = near.then(|| read(path)).flatten();
        whole.or_else(|| read(Path::new(path.file_name()?)))
    }
}

/// The contents of a file that may be packed.
fn unpacked(data: Vec<u8>) -> Result<Vec<u8>, Trouble> {
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&data[..]).take(LIMIT).read_to_end(&mut out).map_err(|_| Trouble::Damaged)?;
        return Ok(out);
    }
    if data.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&data)).map_err(|_| Trouble::Damaged)?;
        let mut out = Vec::new();
        zip.by_index(0).map_err(|_| Trouble::Damaged)?.take(LIMIT).read_to_end(&mut out).map_err(|_| Trouble::Damaged)?;
        return Ok(out);
    }
    Ok(data)
}

fn read_file(path: &Path, stop: &AtomicBool) -> Result<Vec<u8>, Trouble> {
    let mut file = File::open(path).map_err(|_| Trouble::Unreadable)?;
    let size = file.metadata().map_err(|_| Trouble::Unreadable)?.len();
    if size > LIMIT {
        return Err(Trouble::TooLarge);
    }
    let mut data = Vec::with_capacity(size as usize);
    while !stop.load(Ordering::Relaxed) {
        if (&mut file).take(8 << 20).read_to_end(&mut data).map_err(|_| Trouble::Unreadable)? == 0 {
            break;
        }
    }
    Ok(data)
}

/// Reads a model; `stop` tells that nobody needs it any more.
fn read(path: &Path, kind: Kind, stop: &AtomicBool) -> Result<Model, Trouble> {
    let data = read_file(path, stop)?;
    let env = Env { dir: path.parent().unwrap_or(Path::new("")).to_path_buf(), stop };
    let mut out = Builder::default();
    let o = &mut out;
    match kind {
        Kind::Step => step::read(&unpacked(data)?, &env, o)?,
        Kind::Iges => iges::read(&data, &env, o)?,
        Kind::Stl => stl::read(&data, &env, o)?,
        Kind::Obj => obj::read(&data, &env, o)?,
        Kind::Ply => ply::read(&data, &env, o)?,
        Kind::Off => off::read(&data, &env, o)?,
        Kind::ThreeMf => threemf::read(data, &env, o)?,
        Kind::Amf => threemf::read_amf(&unpacked(data)?, &env, o)?,
        Kind::Gltf => gltf::read_scene(&data, &env, o)?,
        Kind::Dae => dae::read(&data, &env, o)?,
        Kind::Fbx => fbx::read(&data, &env, o)?,
        Kind::Tds => tds::read(&data, &env, o)?,
        Kind::Vrml => vrml::read(&unpacked(data)?, &env, o)?,
        Kind::X3d => vrml::read_x3d(&data, &env, o)?,
        Kind::Dxf => dxf::read(&data, &env, o)?,
    }
    // These have no rules about it, but most of them come from programs where
    // the axis Y goes up.
    if matches!(kind, Kind::Obj | Kind::Gltf | Kind::Vrml | Kind::X3d) {
        out.up(V3::Y);
    }
    if stop.load(Ordering::Relaxed) {
        return Err(Trouble::Unreadable);
    }
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_alone_are_not_enough() {
        let dir = tempfile::tempdir().unwrap();
        let of = |name: &str, data: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, data).unwrap();
            kind(&path)
        };
        assert_eq!(of("a.STP", b"ISO-10303-21;\nHEADER;"), Some(Kind::Step));
        assert_eq!(of("a.stpz", b"PK\x03\x04"), Some(Kind::Step));
        assert_eq!(of("b.stp", b"<session jtag_chain=\"none\">"), None);
        assert_eq!(of("a.igs", format!("{:<72}S0000001\n", "").as_bytes()), Some(Kind::Iges));
        assert_eq!(of("b.igs", b"some notes\n"), None);
        assert_eq!(of("a.obj", b"v 0 0 0\n"), Some(Kind::Obj));
        assert_eq!(of("b.obj", &[0x4c, 1, 3, 0]), None);
        assert_eq!(of("a.txt", b"v 0 0 0\n"), None);
    }
}
