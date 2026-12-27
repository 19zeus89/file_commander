//! VRML and X3D: the same scenes in two ways of writing.

use crate::geom::{v3, Frame, V3};
use crate::mesh::{body, cut, shade, Builder, Cover, Material, Piece, PLAIN};
use crate::words::number;
use crate::xml;
use crate::{Env, Trouble};
use std::collections::HashMap;
use std::rc::Rc;

/// A part of a scene. What stands inside of it can be told by its kind.
#[derive(Default, Debug)]
struct Item {
    kind: String,
    numbers: HashMap<String, Vec<f64>>,
    texts: HashMap<String, String>,
    children: Vec<Rc<Item>>,
}

impl Item {
    fn child(&self, kinds: &[&str]) -> Option<&Rc<Item>> {
        self.children.iter().find(|c| kinds.contains(&c.kind.as_str()))
    }

    fn list(&self, name: &str) -> &[f64] {
        self.numbers.get(name).map_or(&[], |n| n)
    }

    fn number(&self, name: &str, usual: f64) -> f64 {
        self.list(name).first().copied().unwrap_or(usual)
    }

    fn vector(&self, name: &str, usual: V3) -> V3 {
        self.list(name).get(..3).map_or(usual, |n| v3(n[0], n[1], n[2]))
    }

    fn turn(&self, name: &str) -> Frame {
        self.list(name).get(..4).map_or(Frame::HERE, |n| Frame::turned(v3(n[0], n[1], n[2]), n[3]))
    }

    fn is(&self, name: &str, usual: bool) -> bool {
        self.texts.get(name).map_or(usual, |t| t.eq_ignore_ascii_case("true"))
    }
}

// ------------------------------------------------------------------ VRML

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    named: HashMap<Vec<u8>, Rc<Item>>,
}

impl<'a> Reader<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            match self.data.get(self.at)? {
                b'#' => {
                    while self.data.get(self.at).is_some_and(|b| *b != b'\n' && *b != b'\r') {
                        self.at += 1;
                    }
                }
                b if b.is_ascii_whitespace() || *b == b',' => self.at += 1,
                _ => break,
            }
        }
        let start = self.at;
        match self.data[start] {
            b'{' | b'}' | b'[' | b']' => self.at += 1,
            b'"' => {
                self.at += 1;
                while let Some(b) = self.data.get(self.at) {
                    self.at += if *b == b'\\' { 2 } else { 1 };
                    if *b == b'"' {
                        break;
                    }
                }
                self.at = self.at.min(self.data.len());
            }
            _ => {
                let stop = |b: &u8| b.is_ascii_whitespace() || matches!(b, b',' | b'{' | b'}' | b'[' | b']' | b'"' | b'#');
                while self.data.get(self.at).is_some_and(|b| !stop(b)) {
                    self.at += 1;
                }
            }
        }
        Some(&self.data[start..self.at])
    }

    fn peek(&mut self) -> Option<&'a [u8]> {
        let at = self.at;
        let next = self.next();
        self.at = at;
        next
    }

    /// Skips everything up to the bracket that closes the next one.
    fn skip(&mut self) {
        let mut depth = 0;
        while let Some(word) = self.next() {
            match word {
                b"{" | b"[" => depth += 1,
                b"}" | b"]" => depth -= 1,
                _ => continue,
            }
            if depth <= 0 {
                return;
            }
        }
    }

    /// A node whose first word has been read.
    fn node(&mut self, word: &[u8], depth: usize) -> Option<Rc<Item>> {
        match word {
            b"USE" => return self.next().and_then(|n| self.named.get(n)).cloned(),
            b"DEF" => {
                let name = self.next()?.to_vec();
                let kind = self.next()?;
                let item = self.node(kind, depth)?;
                self.named.insert(name, item.clone());
                return Some(item);
            }
            b"PROTO" | b"EXTERNPROTO" => {
                self.next()?;
                self.skip();
                self.skip();
                return None;
            }
            b"ROUTE" => {
                (0..3).for_each(|_| _ = self.next());
                return None;
            }
            _ => {}
        }
        if self.peek() != Some(b"{") || depth > 200 {
            return None;
        }
        self.next();
        let mut item = Item { kind: String::from_utf8_lossy(word).into_owned(), ..Default::default() };
        while let Some(field) = self.next() {
            match field {
                b"}" => break,
                b"ROUTE" | b"PROTO" | b"EXTERNPROTO" => {
                    self.node(field, depth);
                }
                _ => self.field(field, &mut item, depth),
            }
        }
        Some(Rc::new(item))
    }

    fn field(&mut self, name: &[u8], item: &mut Item, depth: usize) {
        let name = String::from_utf8_lossy(name).into_owned();
        let mut numbers = Vec::new();
        let list = self.peek() == Some(b"[");
        if list {
            self.next();
        }
        while let Some(word) = self.peek() {
            if word == b"]" && list {
                self.next();
                break;
            }
            if word == b"}" {
                break;
            }
            if let Some(n) = number(word) {
                numbers.push(n);
                self.next();
                continue;
            }
            // Without brackets, the next word after numbers is the next field.
            if !list && !numbers.is_empty() {
                break;
            }
            self.next();
            if word[0] == b'"' {
                let text = String::from_utf8_lossy(word).trim_matches('"').to_string();
                item.texts.entry(name.clone()).or_insert(text);
            } else if matches!(word, b"TRUE" | b"FALSE") {
                item.texts.insert(name.clone(), String::from_utf8_lossy(word).into_owned());
            } else if word != b"NULL" && word != b"IS" {
                item.children.extend(self.node(word, depth + 1));
            }
            if !list {
                break;
            }
        }
        if !numbers.is_empty() {
            item.numbers.insert(name, numbers);
        }
    }
}

// ------------------------------------------------------------------ X3D

fn from_xml(node: &xml::Node, named: &mut HashMap<String, Rc<Item>>) -> Rc<Item> {
    if let Some(known) = node.attr("USE").and_then(|n| named.get(n)) {
        return known.clone();
    }
    let mut item = Item { kind: node.name.to_string(), ..Default::default() };
    for (name, value) in node.attrs() {
        let words = value.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty());
        match words.map(|w| number(w.as_bytes())).collect::<Option<Vec<f64>>>() {
            Some(numbers) if !numbers.is_empty() => drop(item.numbers.insert(name.into(), numbers)),
            _ => {
                let first = value.trim().trim_start_matches('"').split('"').next().unwrap_or_default();
                item.texts.insert(name.into(), first.into());
            }
        }
    }
    item.children = node.children.iter().map(|c| from_xml(c, named)).collect();
    let item = Rc::new(item);
    if let Some(name) = node.attr("DEF") {
        named.insert(name.into(), item.clone());
    }
    item
}

// ------------------------------------------------------------------ the scene

/// Lists of numbers that end with a negative one.
fn groups(list: &[f64]) -> impl Iterator<Item = &[f64]> {
    list.split(|n| *n < 0.0).filter(|g| !g.is_empty())
}

fn geometry(item: &Item, out: &mut Builder) -> Option<Piece> {
    let points = |item: &Item| -> Vec<V3> {
        let c = item.child(&["Coordinate", "CoordinateDouble"]);
        c.map_or(Vec::new(), |c| c.list("point").chunks_exact(3).map(|p| v3(p[0], p[1], p[2])).collect())
    };
    let colors: Vec<[u8; 3]> = item
        .child(&["Color", "ColorRGBA"])
        .map_or(Vec::new(), |c| {
            let wide = if c.kind == "Color" { 3 } else { 4 };
            c.list("color").chunks_exact(wide).map(|c| shade([c[0], c[1], c[2]])).collect()
        });
    Some(match item.kind.as_str() {
        "IndexedFaceSet" => {
            let mut piece = Piece { points: points(item), ..Default::default() };
            let places: Vec<[f32; 2]> = item
                .child(&["TextureCoordinate"])
                .map_or(Vec::new(), |c| c.list("point").chunks_exact(2).map(|p| [p[0] as f32, 1.0 - p[1] as f32]).collect());
            let by_face = !item.is("colorPerVertex", true) && item.list("colorPerVertex").first() != Some(&1.0);
            let order = item.list("texCoordIndex");
            let mut place_groups = groups(if order.is_empty() { item.list("coordIndex") } else { order });
            for (n, face) in groups(item.list("coordIndex")).enumerate() {
                let places_here = place_groups.next().unwrap_or_default();
                let around: Vec<V3> = face.iter().filter_map(|i| piece.points.get(*i as usize).copied()).collect();
                if around.len() != face.len() {
                    continue;
                }
                let color = by_face.then(|| {
                    let i = item.list("colorIndex").get(n).map_or(n, |i| *i as usize);
                    colors.get(i).map(|c| out.color(*c))
                });
                for t in cut(&around) {
                    piece.triangles.push(t.map(|i| face[i as usize] as u32));
                    if let Some(Some(c)) = color {
                        piece.materials.push(c);
                    }
                    if !places.is_empty() {
                        let at = |i: u32| places.get(*places_here.get(i as usize)? as usize).copied();
                        piece.places.push(t.map(|i| at(i).unwrap_or_default()));
                    }
                }
            }
            if !by_face && item.list("colorIndex").is_empty() {
                piece.tints = colors;
            }
            piece
        }
        "TriangleSet" | "IndexedTriangleSet" => {
            let points = points(item);
            let order: Vec<u32> = match item.list("index") {
                [] => (0..points.len() as u32).collect(),
                list => list.iter().map(|i| *i as u32).collect(),
            };
            Piece { triangles: order.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect(), points, tints: colors, ..Default::default() }
        }
        "IndexedLineSet" => {
            let lines = groups(item.list("coordIndex")).flat_map(|g| g.windows(2).map(|w| [w[0] as u32, w[1] as u32]));
            Piece { lines: lines.collect(), points: points(item), ..Default::default() }
        }
        "PointSet" => Piece { points: points(item), tints: colors, ..Default::default() },
        "Box" => {
            let size = item.vector("size", v3(2.0, 2.0, 2.0));
            body::block(size.x, size.y, size.z)
        }
        "Sphere" => body::ball(item.number("radius", 1.0)),
        "Cylinder" => {
            let (r, h) = (item.number("radius", 1.0), item.number("height", 2.0) / 2.0);
            body::lathe(&[(0.0, -h), (r, -h), (r, h), (0.0, h)])
        }
        "Cone" => {
            let (r, h) = (item.number("bottomRadius", 1.0), item.number("height", 2.0) / 2.0);
            body::lathe(&[(0.0, -h), (r, -h), (0.0, h)])
        }
        "ElevationGrid" => {
            let (nx, nz) = (item.number("xDimension", 0.0) as usize, item.number("zDimension", 0.0) as usize);
            let (dx, dz) = (item.number("xSpacing", 1.0), item.number("zSpacing", 1.0));
            let heights = item.list("height");
            if nx < 2 || nz < 2 || heights.len() < nx.checked_mul(nz)? {
                return None;
            }
            let point = |i: usize| v3((i % nx) as f64 * dx, heights[i], (i / nx) as f64 * dz);
            let square = |i: usize| {
                let a = i as u32;
                let b = a + nx as u32;
                [[a, b, a + 1], [a + 1, b, b + 1]]
            };
            let squares = (0..nx * (nz - 1)).filter(|i| i % nx != nx - 1);
            Piece { points: (0..nx * nz).map(point).collect(), triangles: squares.flat_map(square).collect(), ..Default::default() }
        }
        _ => return None,
    })
}

fn show(item: &Item, place: &Frame, depth: usize, env: &Env, out: &mut Builder) {
    if depth > 200 || out.too_large || env.stopped() {
        return;
    }
    let mut inner = *place;
    match item.kind.as_str() {
        "Transform" => {
            let center = item.vector("center", V3::ZERO);
            let scale = item.vector("scale", v3(1.0, 1.0, 1.0));
            let along = item.turn("scaleOrientation");
            let own = Frame::moved(item.vector("translation", V3::ZERO) + center)
                .then(&item.turn("rotation"))
                .then(&along)
                .then(&Frame::scaled(scale.x, scale.y, scale.z))
                .then(&along.inverse().unwrap_or_default())
                .then(&Frame::moved(-center));
            inner = place.then(&own);
        }
        "Shape" => {
            let look = item.child(&["Appearance"]);
            let color = look.and_then(|a| a.child(&["Material"])).map(|m| {
                let c = m.vector("diffuseColor", v3(0.8, 0.8, 0.8));
                shade([c.x, c.y, c.z])
            });
            let cover = look.and_then(|a| a.child(&["ImageTexture"])).and_then(|t| Cover::read(&env.file(t.texts.get("url")?)?));
            let color = if cover.is_some() { [255; 3] } else { color.unwrap_or(PLAIN) };
            for g in &item.children {
                let Some(piece) = geometry(g, out) else { continue };
                let material = out.material(Material { color, cover: cover.clone() });
                out.add(&piece, place, material);
            }
            return;
        }
        // The first one is the most exact.
        "LOD" => return item.children.iter().take(1).for_each(|c| show(c, place, depth + 1, env, out)),
        "Switch" => {
            let choice = item.number("whichChoice", -1.0);
            let chosen = (choice >= 0.0).then(|| item.children.get(choice as usize)).flatten();
            return chosen.into_iter().for_each(|c| show(c, place, depth + 1, env, out));
        }
        _ => {}
    }
    item.children.iter().for_each(|c| show(c, &inner, depth + 1, env, out));
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    if data.starts_with(b"#VRML V1") {
        return Err(Trouble::Unsupported);
    }
    if !data.starts_with(b"#VRML") {
        return Err(Trouble::Damaged);
    }
    let mut reader = Reader { data, at: 0, named: HashMap::new() };
    let mut root = Item::default();
    while let Some(word) = reader.next() {
        root.children.extend(reader.node(word, 0));
    }
    out.unit(1000.0);
    show(&root, &Frame::HERE, 0, env, out);
    Ok(())
}

pub fn read_x3d(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let root = xml::Node::parse(data).ok_or(Trouble::Damaged)?;
    let scene = root.child("Scene").ok_or(Trouble::Damaged)?;
    out.unit(1000.0);
    show(&from_xml(scene, &mut HashMap::new()), &Frame::HERE, 0, env, out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;

    #[test]
    fn both_ways() {
        let text = br##"#VRML V2.0 utf8
PROTO Any [ field SFColor c 1 0 0 ] { Shape { } }
DEF PART Transform { translation 0 0 5 rotation 1 0 0 1.5707963267948966
  children [ Shape { appearance Appearance { material DEF RED Material { diffuseColor 1 0 0 shininess 0.2 } }
    geometry IndexedFaceSet { solid FALSE coord Coordinate { point [ 0 0 0, 2 0 0, 2 2 0, 0 2 0 ] } coordIndex [ 0,1,2,3,-1 ] } } ] }
Transform { translation 10 0 0 children USE PART }
Shape { appearance Appearance { material USE RED } geometry Box { size 1 1 1 } }
"##;
        let m = read_with(read, text).unwrap();
        assert_eq!((m.triangles.len(), m.materials[m.used[0] as usize].color), (2 + 2 + 12, [255, 0, 0]));
        assert!(m.size.far(v3(12.5, 1.0, 7.5)) < 1e-9, "{:?}", m.size);
        let text = br##"<X3D><Scene><Transform DEF="PART" translation="0 0 5" rotation="1 0 0 1.5707963267948966"><Shape>
            <Appearance><Material DEF="RED" diffuseColor="1 0 0"/></Appearance>
            <IndexedFaceSet solid="false" coordIndex="0 1 2 3 -1"><Coordinate point="0 0 0, 2 0 0, 2 2 0, 0 2 0"/></IndexedFaceSet></Shape></Transform>
            <Transform translation="10 0 0"><Transform USE="PART"/></Transform>
            <Shape><Appearance><Material USE="RED"/></Appearance><Box size="1 1 1"/></Shape></Scene></X3D>"##;
        let m = read_with(read_x3d, text).unwrap();
        assert_eq!((m.triangles.len(), m.materials[m.used[0] as usize].color), (2 + 2 + 12, [255, 0, 0]));
        assert!(m.size.far(v3(12.5, 1.0, 7.5)) < 1e-9, "{:?}", m.size);
        assert_eq!(read_with(read, b"#VRML V1.0 ascii\n").err(), Some(Trouble::Unsupported));
    }

    #[test]
    fn bodies() {
        let text = b"#VRML V2.0 utf8\nShape { geometry Cylinder { radius 2 height 6 } } Switch { whichChoice -1 choice [ Shape { geometry Box { size 99 99 99 } } ] }";
        let m = read_with(read, text).unwrap();
        assert!(m.size.far(v3(4.0, 6.0, 4.0)) < 1e-9);
        for t in &m.triangles {
            let [a, b, c] = t.map(|p| V3::from(m.points[p as usize]));
            assert!((b - a).cross(c - a).dot(a + b + c) > 0.0);
        }
    }
}
