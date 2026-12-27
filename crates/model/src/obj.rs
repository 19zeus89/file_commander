//! OBJ: text with points, faces and names of materials from another file.

use crate::geom::{v3, Frame};
use crate::mesh::{cut, shade, Builder, Cover, Material, Piece, PLAIN};
use crate::words::{lines, number, whole, Words};
use crate::{Env, Trouble};
use std::collections::HashMap;

/// The materials of a file by their names.
fn materials(data: &[u8], env: &Env, out: &mut Builder, known: &mut HashMap<Vec<u8>, u32>) {
    let mut current: Option<(Vec<u8>, Material)> = None;
    let mut mapped = false;
    let mut finish = |m: Option<(Vec<u8>, Material)>, mapped: bool| {
        if let Some((name, mut material)) = m {
            // Some programs write black where the picture has the colour.
            if mapped && material.color == [0; 3] {
                material.color = if material.cover.is_some() { [255; 3] } else { PLAIN };
            }
            known.insert(name, out.material(material));
        }
    };
    for line in lines(data) {
        let mut words = Words(line);
        match words.next() {
            Some(b"newmtl") => {
                finish(current.take(), mapped);
                mapped = false;
                current = Some((words.0.trim_ascii().to_vec(), Material::new(PLAIN)));
            }
            Some(b"Kd") => {
                if let (Some((_, m)), Some(c)) = (&mut current, words.three()) {
                    m.color = shade(c);
                }
            }
            Some(b"map_Kd") => {
                mapped = true;
                // There may be settings in front of the name.
                let mut rest = words.0.trim_ascii();
                while rest.starts_with(b"-") {
                    let mut w = Words(rest);
                    w.next();
                    while w.0.trim_ascii_start().first().is_some_and(|b| b.is_ascii_digit() || *b == b'-') && number(Words(w.0).next().unwrap_or(b"")).is_some() {
                        w.next();
                    }
                    if w.0.len() == rest.len() {
                        break;
                    }
                    rest = w.0.trim_ascii();
                }
                let cover = std::str::from_utf8(rest).ok().and_then(|n| env.file(n)).and_then(|d| Cover::read(&d));
                if let (Some((_, m)), Some(cover)) = (&mut current, cover) {
                    m.cover = Some(cover);
                }
            }
            _ => {}
        }
    }
    finish(current, mapped);
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let mut piece = Piece::default();
    let mut places: Vec<[f32; 2]> = Vec::new();
    let mut known = HashMap::new();
    let plain = out.color(PLAIN);
    let mut material = plain;
    let mut corners: Vec<(u32, u32)> = Vec::new();
    // A number counts from the beginning or, if it is negative, from the end.
    let index = |word: &[u8], count: usize| -> Option<u32> {
        let n = whole(word)?;
        let n = if n < 0 { count as i64 + n } else { n - 1 };
        (0..count as i64).contains(&n).then_some(n as u32)
    };
    for (n, line) in lines(data).enumerate() {
        if n % 200_000 == 0 && env.stopped() {
            return Ok(());
        }
        let mut words = Words(line);
        match words.next() {
            Some(b"v") => {
                let [x, y, z] = words.three().unwrap_or_default();
                piece.points.push(v3(x, y, z));
                // Some programs put a colour behind the place.
                if let Some(c) = words.three() {
                    piece.tints.resize(piece.points.len() - 1, [255; 3]);
                    piece.tints.push(shade(c));
                }
            }
            Some(b"vt") => {
                let (u, v) = (words.number().unwrap_or(0.0), words.number().unwrap_or(0.0));
                places.push([u as f32, 1.0 - v as f32]);
            }
            Some(b"f") => {
                corners.clear();
                for word in words {
                    let mut parts = word.split(|b| *b == b'/');
                    let point = parts.next().and_then(|w| index(w, piece.points.len()));
                    let place = parts.next().and_then(|w| index(w, places.len()));
                    corners.extend(point.map(|p| (p, place.unwrap_or(u32::MAX))));
                }
                let around: Vec<_> = corners.iter().map(|c| piece.points[c.0 as usize]).collect();
                for t in cut(&around) {
                    let t = t.map(|i| corners[i as usize]);
                    piece.triangles.push(t.map(|c| c.0));
                    piece.materials.push(material);
                    if !places.is_empty() {
                        piece.places.push(t.map(|c| places.get(c.1 as usize).copied().unwrap_or_default()));
                    }
                }
            }
            Some(b"l") => {
                let line: Vec<u32> = words.filter_map(|w| index(w.split(|b| *b == b'/').next()?, piece.points.len())).collect();
                piece.lines.extend(line.windows(2).map(|w| [w[0], w[1]]));
            }
            Some(b"usemtl") => material = known.get(words.0.trim_ascii()).copied().unwrap_or(plain),
            Some(b"mtllib") => {
                let name = String::from_utf8_lossy(words.0.trim_ascii()).into_owned();
                if let Some(data) = env.file(&name) {
                    materials(&data, env, out, &mut known);
                }
            }
            _ => {}
        }
    }
    // The first faces may have been without places on a picture.
    if !piece.places.is_empty() {
        let missing = piece.triangles.len() - piece.places.len();
        piece.places.splice(0..0, std::iter::repeat_n(Default::default(), missing));
    }
    out.add(&piece, &Frame::HERE, plain);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn faces_and_lines() {
        let text = b"# a square and a triangle\nv 0 0 0 1 0 0\nv 2 0 0\nv 2 2 0\nv 0 2 0\nvt 0 0\nf 1/1 2/1 3/1 4/1\r\nf -4//1 -3//1 -1//1\nl 1 2 3\nf 1 2 99\n";
        let m = read_with(read, text).unwrap();
        assert_eq!((m.triangles.len(), m.lines.len(), m.places.len()), (3, 2, 3));
        assert_eq!((m.tints[0], m.tints[1]), ([255, 0, 0], [255; 3]));
    }

    #[test]
    fn materials_from_another_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a b.mtl"), "newmtl red one\nKd 1 0 0\nnewmtl map\nKd 0 0 0\nmap_Kd -s 1 1 1 a.png\nnewmtl lost\nKd 0 0 0\nmap_Kd b.png\n").unwrap();
        image::RgbImage::from_pixel(2, 2, image::Rgb([0, 0, 255])).save(dir.path().join("a.png")).unwrap();
        let text = b"mtllib a b.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl red one\nf 1 2 3\nusemtl map\nf 3 2 1\nusemtl none\nf 1 2 3\nusemtl lost\nf 1 2 3\n";
        let stop = AtomicBool::new(false);
        let mut out = Builder::default();
        read(text, &Env { dir: dir.path().into(), stop: &stop }, &mut out).unwrap();
        let m = out.finish().unwrap();
        let used: Vec<_> = m.used.iter().map(|u| &m.materials[*u as usize]).collect();
        assert_eq!((used[0].color, used[2].color), ([255, 0, 0], PLAIN));
        assert_eq!((used[1].color, used[3].color), ([255; 3], PLAIN));
        assert_eq!(used[1].cover.as_ref().unwrap().at(0.5, 0.5), [0, 0, 255]);
    }

    #[test]
    fn only_files_nearby_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("in")).unwrap();
        std::fs::write(dir.path().join("secret.mtl"), "a").unwrap();
        let stop = AtomicBool::new(false);
        let env = Env { dir: dir.path().join("in"), stop: &stop };
        assert!(env.file("../secret.mtl").is_none());
        assert!(env.file(&dir.path().join("secret.mtl").to_string_lossy()).is_none());
        std::fs::write(dir.path().join("in/b.mtl"), "b").unwrap();
        assert_eq!(env.file("C:\\far\\away\\b.mtl").as_deref(), Some(&b"b"[..]));
    }
}
