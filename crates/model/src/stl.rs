//! STL: only triangles, as text or as numbers.

use crate::geom::{v3, Frame};
use crate::mesh::{Builder, Piece, Quick, PLAIN};
use crate::words::{lines, Bytes, Words};
use crate::{Env, Trouble};
use std::collections::HashMap;

/// Gives equal points the same number.
#[derive(Default)]
pub struct Points {
    known: HashMap<[u32; 3], u32, Quick>,
    pub piece: Piece,
}

impl Points {
    pub fn add(&mut self, p: [f32; 3]) -> u32 {
        // There are two zeros, but only one of them is needed.
        let p = p.map(|v| v + 0.0);
        *self.known.entry(p.map(f32::to_bits)).or_insert_with(|| {
            self.piece.points.push(v3(p[0] as f64, p[1] as f64, p[2] as f64));
            self.piece.points.len() as u32 - 1
        })
    }
}

fn is_text(data: &[u8]) -> bool {
    let count = data.get(80..84).map_or(0, |n| u32::from_le_bytes(n.try_into().unwrap()) as usize);
    let exact = data.len() >= 84 && data.len() - 84 == count.saturating_mul(50);
    let head = &data[..data.len().min(2048)];
    !exact && head.trim_ascii_start().starts_with(b"solid") && !head.contains(&0)
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let mut points = Points::default();
    let plain = out.color(PLAIN);
    if is_text(data) {
        let mut corners = [0; 3];
        let mut count = 0;
        for line in lines(data) {
            let mut words = Words(line);
            match words.next() {
                Some(b"vertex") => {
                    let p = words.three().ok_or(Trouble::Damaged)?;
                    corners[count % 3] = points.add(p.map(|v| v as f32));
                    count += 1;
                    if count % 3 == 0 {
                        points.piece.triangles.push(corners);
                        if count % 300_000 == 0 && env.stopped() {
                            return Ok(());
                        }
                    }
                }
                Some(b"facet") => count -= count % 3,
                _ => {}
            }
        }
    } else {
        // Two programs have found two ways to write colours.
        let magics = data.get(..80).and_then(|h| h.windows(6).position(|w| w == b"COLOR="));
        let whole = magics.and_then(|i| data.get(i + 6..i + 9)).map(|c| out.color([c[0], c[1], c[2]]));
        let mut r = Bytes { data, at: 80 };
        let count = r.u32().ok_or(Trouble::Damaged)? as usize;
        // A file that was cut off still has a beginning.
        let count = count.min((data.len() - 84) / 50);
        let mut colored = false;
        let mut materials = Vec::with_capacity(count);
        for i in 0..count {
            r.at += 12;
            let mut corner = || r.three().map(|p| points.add(p));
            let (Some(a), Some(b), Some(c)) = (corner(), corner(), corner()) else { break };
            points.piece.triangles.push([a, b, c]);
            let mark = r.u16().unwrap_or(0);
            let part = |shift: u32| ((mark >> shift & 31) as u32 * 255 / 31) as u8;
            let color = match (mark >> 15 == 1, magics.is_some()) {
                (false, true) => Some([part(0), part(5), part(10)]),
                (true, false) => Some([part(10), part(5), part(0)]),
                _ => None,
            };
            colored |= color.is_some();
            materials.push(color.map_or(whole.unwrap_or(plain), |c| out.color(c)));
            if i % 100_000 == 0 && env.stopped() {
                return Ok(());
            }
        }
        if colored || whole.is_some() {
            points.piece.materials = materials;
        }
    }
    out.add(&points.piece, &Frame::HERE, plain);
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::geom::V3;
    use crate::mesh::body;
    use std::sync::atomic::AtomicBool;

    pub fn read_with(read: impl Fn(&[u8], &Env, &mut Builder) -> Result<(), Trouble>, data: &[u8]) -> Result<crate::mesh::Model, Trouble> {
        let stop = AtomicBool::new(false);
        let mut out = Builder::default();
        read(data, &Env { dir: "".into(), stop: &stop }, &mut out)?;
        out.finish()
    }

    pub fn binary(piece: &Piece, mark: u16) -> Vec<u8> {
        let mut data = vec![0; 80];
        data[..5].copy_from_slice(b"solid");
        data.extend((piece.triangles.len() as u32).to_le_bytes());
        for t in &piece.triangles {
            data.extend([0; 12]);
            t.iter().flat_map(|p| piece.points[*p as usize].f32()).for_each(|v| data.extend(v.to_le_bytes()));
            data.extend(mark.to_le_bytes());
        }
        data
    }

    #[test]
    fn both_ways() {
        let block = body::block(1.0, 2.0, 3.0);
        let m = read_with(read, &binary(&block, 0)).unwrap();
        assert_eq!((m.points.len(), m.triangles.len(), m.size), (8, 12, v3(1.0, 2.0, 3.0)));
        assert_eq!(m.materials[0].color, PLAIN);
        let red = read_with(read, &binary(&block, 0x8000 | 31 << 10)).unwrap();
        assert_eq!(red.materials[red.used[0] as usize].color, [255, 0, 0]);
        let mut text = String::from("solid block\n");
        for t in &block.triangles {
            text += "facet normal 0 0 0\r\n outer loop\r\n";
            for V3 { x, y, z } in t.map(|p| block.points[p as usize]) {
                text += &format!("  vertex {x:e} {y} {z}\r\n");
            }
            text += " endloop\r\nendfacet\r\n";
        }
        let m = read_with(read, text.as_bytes()).unwrap();
        assert_eq!((m.points.len(), m.triangles.len(), m.size), (8, 12, v3(1.0, 2.0, 3.0)));
    }

    #[test]
    fn broken_files() {
        let whole = binary(&body::block(1.0, 1.0, 1.0), 0);
        assert_eq!(read_with(read, &whole[..84 + 50 * 5 + 20]).unwrap().triangles.len(), 5);
        assert_eq!(read_with(read, b"short").err(), Some(Trouble::Damaged));
        assert_eq!(read_with(read, b"solid nothing\nendsolid\n").err(), Some(Trouble::Empty));
    }
}
