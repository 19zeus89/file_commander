//! 3DS: records in records, each with its number and size.

use crate::geom::Frame;
use crate::mesh::{shade, Builder, Piece, PLAIN};
use crate::words::Bytes;
use crate::{Env, Trouble};
use std::collections::HashMap;

/// The records inside of one.
fn records(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut r = Bytes::new(data);
    std::iter::from_fn(move || {
        let (id, size) = (r.u16()?, r.u32()? as usize);
        let left = r.data.len() - r.at;
        Some((id, r.take(size.checked_sub(6)?.min(left))?))
    })
}

/// A name that ends with a zero, and what follows it.
fn name(data: &[u8]) -> (&[u8], &[u8]) {
    let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
    (&data[..end], data.get(end + 1..).unwrap_or_default())
}

fn material(data: &[u8]) -> (&[u8], Option<[u8; 3]>) {
    let (mut title, mut color) = (&b""[..], None);
    for (id, data) in records(data) {
        match id {
            0xa000 => title = name(data).0,
            0xa020 => {
                for (id, data) in records(data) {
                    match id {
                        0x0011 | 0x0012 if data.len() >= 3 => color = Some([data[0], data[1], data[2]]),
                        0x0010 | 0x0013 => color = Bytes::new(data).three().map(|c| shade(c.map(|v| v as f64))),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    (title, color)
}

fn mesh(data: &[u8], materials: &HashMap<&[u8], u32>, plain: u32) -> Option<Piece> {
    let mut piece = Piece::default();
    for (id, data) in records(data) {
        let mut r = Bytes::new(data);
        match id {
            0x4110 => {
                let count = r.u16()?;
                piece.points = (0..count).map_while(|_| r.three()).map(Into::into).collect();
            }
            0x4120 => {
                let count = r.u16()?;
                for _ in 0..count {
                    let t = [r.u16()?, r.u16()?, r.u16()?];
                    r.u16()?;
                    piece.triangles.push(t.map(|p| p as u32));
                }
                piece.materials = vec![plain; piece.triangles.len()];
                for (_, data) in records(&data[r.at..]).filter(|(id, _)| *id == 0x4130) {
                    let (title, rest) = name(data);
                    let mut r = Bytes::new(rest);
                    let material = materials.get(title).copied().unwrap_or(plain);
                    for _ in 0..r.u16()? {
                        if let Some(m) = piece.materials.get_mut(r.u16()? as usize) {
                            *m = material;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(piece)
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let (_, main) = records(data).find(|(id, _)| *id == 0x4d4d).ok_or(Trouble::Damaged)?;
    let plain = out.color(PLAIN);
    let editor = records(main).find(|(id, _)| *id == 0x3d3d).ok_or(Trouble::Empty)?.1;
    let mut materials = HashMap::new();
    for (_, data) in records(editor).filter(|(id, _)| *id == 0xafff) {
        let (title, color) = material(data);
        materials.insert(title, out.color(color.unwrap_or(PLAIN)));
    }
    for (_, data) in records(editor).filter(|(id, _)| *id == 0x4000) {
        for (_, data) in records(name(data).1).filter(|(id, _)| *id == 0x4100) {
            if env.stopped() {
                return Ok(());
            }
            if let Some(piece) = mesh(data, &materials, plain) {
                out.add(&piece, &Frame::HERE, plain);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;

    fn record(id: u16, parts: &[&[u8]]) -> Vec<u8> {
        let data = parts.concat();
        [&id.to_le_bytes()[..], &(data.len() as u32 + 6).to_le_bytes(), &data].concat()
    }

    #[test]
    fn a_triangle() {
        let red = record(0xafff, &[&record(0xa000, &[b"red\0"]), &record(0xa020, &[&record(0x0011, &[&[255, 0, 0]])])]);
        let points: Vec<u8> = [0.0f32, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 4.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let group = record(0x4130, &[b"red\0\x01\0\0\0"]);
        let faces = record(0x4120, &[&[1, 0, 0, 0, 1, 0, 2, 0, 7, 0], &group]);
        let mesh = record(0x4100, &[&record(0x4110, &[&[3, 0], &points]), &faces]);
        let file = record(0x4d4d, &[&record(0x3d3d, &[&red, &record(0x4000, &[b"thing\0", &mesh])])]);
        let m = read_with(read, &file).unwrap();
        assert_eq!((m.triangles.len(), m.size.x, m.materials[m.used[0] as usize].color), (1, 3.0, [255, 0, 0]));
        assert_eq!(read_with(read, b"MM\xff\xff\xff\xffrest").err(), Some(Trouble::Empty));
    }
}
