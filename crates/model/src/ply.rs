//! PLY: a list of what is in the file, then the numbers themselves.

use crate::geom::{v3, Frame};
use crate::mesh::{cut, Builder, Piece, PLAIN};
use crate::words::{number, Bytes, Words};
use crate::{Env, Trouble};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Int(u8),
    Uint(u8),
    Float(u8),
}

impl Kind {
    fn new(name: &[u8]) -> Option<Kind> {
        Some(match name {
            b"char" | b"int8" => Kind::Int(1),
            b"short" | b"int16" => Kind::Int(2),
            b"int" | b"int32" => Kind::Int(4),
            b"uchar" | b"uint8" => Kind::Uint(1),
            b"ushort" | b"uint16" => Kind::Uint(2),
            b"uint" | b"uint32" => Kind::Uint(4),
            b"float" | b"float32" => Kind::Float(4),
            b"double" | b"float64" => Kind::Float(8),
            _ => return None,
        })
    }
}

struct Property {
    name: Vec<u8>,
    kind: Kind,
    /// The kind of the number of values if there are many of them.
    list: Option<Kind>,
}

struct Element {
    name: Vec<u8>,
    count: usize,
    properties: Vec<Property>,
}

enum Values<'a> {
    Text(Words<'a>),
    Binary(Bytes<'a>, bool),
}

impl Values<'_> {
    fn next(&mut self, kind: Kind) -> Option<f64> {
        match self {
            Values::Text(words) => words.next().and_then(number),
            Values::Binary(bytes, big) => {
                let (Kind::Int(size) | Kind::Uint(size) | Kind::Float(size)) = kind;
                let mut b = [0; 8];
                b[..size as usize].copy_from_slice(bytes.take(size as usize)?);
                if *big {
                    b[..size as usize].reverse();
                }
                let n = u64::from_le_bytes(b);
                Some(match kind {
                    Kind::Uint(_) => n as f64,
                    Kind::Int(1) => n as i8 as f64,
                    Kind::Int(2) => n as i16 as f64,
                    Kind::Int(_) => n as i32 as f64,
                    Kind::Float(4) => f32::from_bits(n as u32) as f64,
                    Kind::Float(_) => f64::from_bits(n),
                })
            }
        }
    }
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let end = data.windows(10).take(1 << 20).position(|w| w == b"end_header").ok_or(Trouble::Damaged)?;
    let start = end + 10 + data[end + 10..].iter().position(|b| *b == b'\n').ok_or(Trouble::Damaged)? + 1;
    let mut elements: Vec<Element> = Vec::new();
    let mut values = Values::Text(Words(&data[start..]));
    for line in data[..end].split(|b| *b == b'\n') {
        let words: Vec<&[u8]> = Words(line).collect();
        match words[..] {
            [b"format", b"binary_little_endian", ..] => values = Values::Binary(Bytes { data, at: start }, false),
            [b"format", b"binary_big_endian", ..] => values = Values::Binary(Bytes { data, at: start }, true),
            [b"element", name, count] => elements.push(Element {
                name: name.to_vec(),
                count: number(count).ok_or(Trouble::Damaged)? as usize,
                properties: Vec::new(),
            }),
            [b"property", b"list", count, kind, name] => {
                let list = Some(Kind::new(count).ok_or(Trouble::Damaged)?);
                let property = Property { name: name.to_vec(), kind: Kind::new(kind).ok_or(Trouble::Damaged)?, list };
                elements.last_mut().ok_or(Trouble::Damaged)?.properties.push(property);
            }
            [b"property", kind, name] => {
                let property = Property { name: name.to_vec(), kind: Kind::new(kind).ok_or(Trouble::Damaged)?, list: None };
                elements.last_mut().ok_or(Trouble::Damaged)?.properties.push(property);
            }
            _ => {}
        }
    }
    let mut piece = Piece::default();
    let mut corners: Vec<u32> = Vec::new();
    'all: for e in &elements {
        let find = |names: &[&[u8]]| e.properties.iter().position(|p| names.contains(&p.name.as_slice()));
        let (is_point, is_face) = (e.name == b"vertex", e.name == b"face");
        let place = [find(&[b"x"]), find(&[b"y"]), find(&[b"z"])];
        let tint = [find(&[b"red", b"r", b"diffuse_red"]), find(&[b"green", b"g", b"diffuse_green"]), find(&[b"blue", b"b", b"diffuse_blue"])];
        let list = find(&[b"vertex_indices", b"vertex_index"]);
        let mut row = vec![0.0; e.properties.len()];
        for n in 0..e.count {
            if n % 200_000 == 0 && env.stopped() {
                return Ok(());
            }
            corners.clear();
            for (i, p) in e.properties.iter().enumerate() {
                let count = match p.list {
                    None => {
                        let Some(v) = values.next(p.kind) else { break 'all };
                        row[i] = v;
                        continue;
                    }
                    Some(kind) => values.next(kind),
                };
                for _ in 0..count.unwrap_or(0.0) as usize {
                    let Some(v) = values.next(p.kind) else { break 'all };
                    if is_face && list == Some(i) {
                        corners.push(v as u32);
                    }
                }
            }
            if let ([Some(x), Some(y), Some(z)], true) = (place, is_point) {
                piece.points.push(v3(row[x], row[y], row[z]));
                if let [Some(r), Some(g), Some(b)] = tint {
                    let scale = if matches!(e.properties[r].kind, Kind::Float(_)) { 255.0 } else { 1.0 };
                    piece.tints.push([r, g, b].map(|i| (row[i] * scale).clamp(0.0, 255.0) as u8));
                }
            }
            if corners.len() == 3 {
                piece.triangles.push([corners[0], corners[1], corners[2]]);
            } else if corners.len() > 3 {
                let around: Vec<_> = corners.iter().filter_map(|c| piece.points.get(*c as usize).copied()).collect();
                if around.len() == corners.len() {
                    piece.triangles.extend(cut(&around).into_iter().map(|t| t.map(|i| corners[i as usize])));
                }
            }
        }
    }
    let plain = out.color(PLAIN);
    out.add(&piece, &Frame::HERE, plain);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;

    fn head(format: &str) -> Vec<u8> {
        format!(
            "ply\nformat {format} 1.0\ncomment a square\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
             property uchar red\nproperty uchar green\nproperty uchar blue\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n"
        )
        .into_bytes()
    }

    #[test]
    fn three_ways() {
        let points = [[0.0f32, 0.0, 1.0], [2.0, 0.0, 1.0], [2.0, 2.0, 1.0], [0.0, 2.0, 1.0]];
        let mut text = head("ascii");
        let mut little = head("binary_little_endian");
        let mut big = head("binary_big_endian");
        for p in points {
            text.extend(format!("{} {} {} 255 128 0\n", p[0], p[1], p[2]).bytes());
            p.iter().for_each(|v| little.extend(v.to_le_bytes()));
            p.iter().for_each(|v| big.extend(v.to_be_bytes()));
            little.extend([255, 128, 0]);
            big.extend([255, 128, 0]);
        }
        text.extend(b"4 0 1 2 3\n");
        little.push(4);
        big.push(4);
        (0..4i32).for_each(|i| little.extend(i.to_le_bytes()));
        (0..4i32).for_each(|i| big.extend(i.to_be_bytes()));
        for data in [text, little, big] {
            let m = read_with(read, &data).unwrap();
            assert_eq!((m.triangles.len(), m.size, m.tints[3]), (2, v3(2.0, 2.0, 0.0), [255, 128, 0]));
        }
    }

    #[test]
    fn points_alone() {
        let text = b"ply\nformat ascii 1.0\nelement vertex 2\nproperty double x\nproperty double y\nproperty double z\nend_header\n0 0 0\n1 1 1\n";
        assert_eq!(read_with(read, text).unwrap().dots.len(), 2);
        assert_eq!(read_with(read, b"ply\nformat ascii 1.0\n").err(), Some(Trouble::Damaged));
    }
}
