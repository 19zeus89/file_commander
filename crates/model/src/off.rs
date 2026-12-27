//! OFF: text with points and faces.

use crate::geom::{v3, Frame};
use crate::mesh::{cut, Builder, Piece, PLAIN};
use crate::words::{lines, number, Words};
use crate::{Env, Trouble};

pub fn read(data: &[u8], _: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let mut rows = lines(data).map(|l| l.split(|b| *b == b'#').next().unwrap_or(l).trim_ascii()).filter(|l| !l.is_empty());
    let mut first = rows.next().ok_or(Trouble::Damaged)?;
    let name = Words(first).next().unwrap_or_default();
    let mut skipped = 0;
    if name.ends_with(b"OFF") {
        if name.contains(&b'4') || name.contains(&b'n') {
            return Err(Trouble::Unsupported);
        }
        // Directions stand between the place and the colour.
        skipped = if name.contains(&b'N') { 3 } else { 0 };
        first = first[name.len()..].trim_ascii();
        if first.is_empty() {
            first = rows.next().ok_or(Trouble::Damaged)?;
        }
    }
    let mut counts = Words(first);
    let (points, faces) = (counts.whole().ok_or(Trouble::Damaged)?, counts.whole().ok_or(Trouble::Damaged)?);
    let mut piece = Piece::default();
    let plain = out.color(PLAIN);
    // Colours are numbers up to 1 or up to 255.
    let color = |words: Words| -> Option<[u8; 3]> {
        let words: Vec<&[u8]> = words.collect();
        let c = words.get(..3)?;
        let share = c.iter().any(|w| w.contains(&b'.'));
        let part = |w: &[u8]| Some((number(w)? * if share { 255.0 } else { 1.0 }).clamp(0.0, 255.0) as u8);
        Some([part(c[0])?, part(c[1])?, part(c[2])?])
    };
    for line in rows.by_ref().take(points.max(0) as usize) {
        let mut words = Words(line);
        let [x, y, z] = words.three().ok_or(Trouble::Damaged)?;
        piece.points.push(v3(x, y, z));
        (0..skipped).for_each(|_| _ = words.next());
        if let Some(c) = color(words) {
            piece.tints.resize(piece.points.len() - 1, [255; 3]);
            piece.tints.push(c);
        }
    }
    for line in rows.take(faces.max(0) as usize) {
        let mut words = Words(line);
        let count = words.whole().unwrap_or(0).max(0) as usize;
        let corners: Vec<u32> = (0..count).map_while(|_| words.whole()).map(|n| n as u32).collect();
        let material = color(words).map_or(plain, |c| out.color(c));
        let around: Vec<_> = corners.iter().filter_map(|c| piece.points.get(*c as usize).copied()).collect();
        if around.len() == corners.len() {
            for t in cut(&around) {
                piece.triangles.push(t.map(|i| corners[i as usize]));
                piece.materials.push(material);
            }
        }
    }
    out.add(&piece, &Frame::HERE, plain);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;

    #[test]
    fn a_pyramid() {
        let text = b"OFF\n# five points\n5 5 0\n0 0 0\n2 0 0\n2 2 0\n0 2 0\n1 1 3\n4 3 2 1 0 255 0 0\n3 0 1 4\n3 1 2 4\n3 2 3 4\n3 3 0 4 0.0 1.0 0.0\n";
        let m = read_with(read, text).unwrap();
        assert_eq!((m.triangles.len(), m.size), (6, v3(2.0, 2.0, 3.0)));
        let color = |i: usize| m.materials[m.used[i] as usize].color;
        assert_eq!((color(0), color(2), color(5)), ([255, 0, 0], PLAIN, [0, 255, 0]));
        assert!(read_with(read, b"OFF 3 1 0\n0 0\n").is_err());
    }
}
