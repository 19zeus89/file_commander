//! FBX: a tree of named records, as text or as numbers.

use crate::geom::{Frame, V3};
use crate::mesh::{cut, pack, shade, Builder, Cover, Material, Piece, PLAIN};
use crate::words::{number, Bytes};
use crate::{Env, Trouble};
use std::collections::HashMap;
use std::io::Read;

#[derive(Clone, Debug)]
enum Value {
    Number(f64),
    /// The numbers of objects do not fit into the others.
    Whole(i64),
    List(Vec<f64>),
    Text(Vec<u8>),
}

#[derive(Debug, Default)]
struct Node {
    name: Vec<u8>,
    values: Vec<Value>,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name.as_bytes())
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name.as_bytes())
    }

    fn number(&self, i: usize) -> Option<f64> {
        match self.values.get(i)? {
            Value::Number(n) => Some(*n),
            Value::Whole(n) => Some(*n as f64),
            _ => None,
        }
    }

    fn text(&self, i: usize) -> &[u8] {
        match self.values.get(i) {
            Some(Value::Text(t)) => t,
            _ => b"",
        }
    }

    /// A list of numbers, whichever way it was written.
    fn list(&self) -> Vec<f64> {
        if let Some(Value::List(list)) = self.values.first() {
            return list.clone();
        }
        let from = self.child("a").unwrap_or(self);
        (0..from.values.len()).filter_map(|i| from.number(i)).collect()
    }

    /// What an object is called in the connections: a number or, in older files,
    /// its name.
    fn id(&self, i: usize) -> Option<Vec<u8>> {
        match self.values.get(i)? {
            Value::Whole(n) => Some(n.to_string().into_bytes()),
            Value::Number(n) => Some(n.to_string().into_bytes()),
            Value::Text(t) => Some(t.clone()),
            Value::List(_) => None,
        }
    }

    /// A setting of an object, by its name.
    fn setting(&self, name: &str) -> Option<&[Value]> {
        for (list, row, skip) in [("Properties70", "P", 4), ("Properties60", "Property", 3)] {
            let row = self.child(list).and_then(|l| l.all(row).find(|p| p.text(0) == name.as_bytes()));
            if let Some(row) = row {
                return row.values.get(skip..);
            }
        }
        None
    }

    fn setting_number(&self, name: &str) -> Option<f64> {
        match self.setting(name)?.first()? {
            Value::Number(n) => Some(*n),
            Value::Whole(n) => Some(*n as f64),
            _ => None,
        }
    }

    fn vector(&self, name: &str) -> Option<V3> {
        let part = |v: &Value| match v {
            Value::Number(n) => Some(*n),
            Value::Whole(n) => Some(*n as f64),
            _ => None,
        };
        let v = self.setting(name)?;
        Some(V3::from([part(v.first()?)?, part(v.get(1)?)?, part(v.get(2)?)?]))
    }
}

// ------------------------------------------------------------------ as numbers

fn binary(r: &mut Bytes, wide: bool, depth: usize) -> Option<Node> {
    let size = |r: &mut Bytes| if wide { r.u64().map(|n| n as usize) } else { r.u32().map(|n| n as usize) };
    let (end, count, _) = (size(r)?, size(r)?, size(r)?);
    let length = r.u8()? as usize;
    let name = r.take(length)?.to_vec();
    if end == 0 {
        return None;
    }
    let mut node = Node { name, ..Default::default() };
    for _ in 0..count {
        node.values.push(value(r)?);
    }
    while r.at < end && depth < 64 {
        match binary(r, wide, depth + 1) {
            Some(child) => node.children.push(child),
            None => break,
        }
    }
    r.at = end;
    (end <= r.data.len()).then_some(node)
}

fn value(r: &mut Bytes) -> Option<Value> {
    Some(match r.u8()? {
        b'Y' => Value::Number(r.u16()? as i16 as f64),
        b'C' | b'B' => Value::Number(r.u8()? as f64),
        b'I' => Value::Whole(r.u32()? as i32 as i64),
        b'F' => Value::Number(r.f32()? as f64),
        b'D' => Value::Number(f64::from_bits(r.u64()?)),
        b'L' => Value::Whole(r.u64()? as i64),
        b'S' | b'R' => {
            let size = r.u32()? as usize;
            Value::Text(r.take(size)?.to_vec())
        }
        kind @ (b'f' | b'd' | b'l' | b'i' | b'b' | b'c') => {
            let (count, packed, size) = (r.u32()? as usize, r.u32()?, r.u32()? as usize);
            let wide = match kind {
                b'd' | b'l' => 8,
                b'f' | b'i' => 4,
                _ => 1,
            };
            let whole = count.checked_mul(wide).filter(|w| *w < 4 << 30)?;
            let data = if packed == 1 {
                let mut out = Vec::new();
                flate2::read::ZlibDecoder::new(r.take(size)?).take(whole as u64).read_to_end(&mut out).ok()?;
                out
            } else {
                r.take(whole)?.to_vec()
            };
            let one = |b: &[u8]| match kind {
                b'f' => f32::from_le_bytes(b.try_into().unwrap()) as f64,
                b'd' => f64::from_le_bytes(b.try_into().unwrap()),
                b'l' => i64::from_le_bytes(b.try_into().unwrap()) as f64,
                b'i' => i32::from_le_bytes(b.try_into().unwrap()) as f64,
                _ => b[0] as f64,
            };
            Value::List(data.chunks_exact(wide).map(one).collect())
        }
        _ => return None,
    })
}

// ------------------------------------------------------------------ as text

struct Text<'a> {
    data: &'a [u8],
    at: usize,
}

impl Text<'_> {
    /// Goes to the next sign; whether the line ends before it.
    fn skip(&mut self) -> bool {
        let mut new_line = false;
        while let Some(b) = self.data.get(self.at) {
            match b {
                b';' => {
                    while self.data.get(self.at).is_some_and(|b| *b != b'\n') {
                        self.at += 1;
                    }
                    continue;
                }
                b'\n' => new_line = true,
                b if b.is_ascii_whitespace() => {}
                _ => break,
            }
            self.at += 1;
        }
        new_line
    }

    fn nodes(&mut self, depth: usize) -> Vec<Node> {
        let mut out = Vec::new();
        loop {
            self.skip();
            let start = self.at;
            match self.data.get(self.at) {
                None => return out,
                Some(b'}') => {
                    self.at += 1;
                    return out;
                }
                _ => {}
            }
            while self.data.get(self.at).is_some_and(|b| !matches!(b, b':' | b'\n' | b'}' | b'{')) {
                self.at += 1;
            }
            if self.data.get(self.at) != Some(&b':') {
                self.at = self.at.max(start + 1);
                continue;
            }
            let mut node = Node { name: self.data[start..self.at].trim_ascii().to_vec(), ..Default::default() };
            self.at += 1;
            let mut comma = true;
            loop {
                let new_line = self.skip();
                match self.data.get(self.at) {
                    Some(b'{') => {
                        self.at += 1;
                        if depth < 64 {
                            node.children = self.nodes(depth + 1);
                        }
                        break;
                    }
                    Some(b',') => {
                        self.at += 1;
                        comma = true;
                    }
                    // A list goes on after a comma, even in the next line.
                    None | Some(b'}') => break,
                    _ if !comma || new_line && node.values.is_empty() => break,
                    Some(b'"') => {
                        let from = self.at + 1;
                        let end = self.data[from..].iter().position(|b| *b == b'"').map_or(self.data.len(), |i| from + i);
                        node.values.push(Value::Text(self.data[from..end].to_vec()));
                        self.at = end + 1;
                        comma = false;
                    }
                    _ => {
                        let from = self.at;
                        while self.data.get(self.at).is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b',' | b'{' | b'}')) {
                            self.at += 1;
                        }
                        let word = &self.data[from..self.at];
                        node.values.push(match (crate::words::whole(word), number(word)) {
                            (Some(n), _) => Value::Whole(n),
                            (_, Some(n)) => Value::Number(n),
                            _ => Value::Text(word.to_vec()),
                        });
                        comma = false;
                    }
                }
            }
            out.push(node);
        }
    }
}

// ------------------------------------------------------------------ the scene

fn turned(v: V3, order: usize) -> Frame {
    let turn = |axis: V3, angle: f64| Frame::turned(axis, angle.to_radians());
    let (x, y, z) = (turn(V3::X, v.x), turn(V3::Y, v.y), turn(V3::Z, v.z));
    // The first one that is named turns first.
    let [a, b, c] = [[x, y, z], [x, z, y], [y, z, x], [y, x, z], [z, x, y], [z, y, x]][order.min(5)];
    c.then(&b).then(&a)
}

fn own_place(model: &Node) -> Frame {
    let v = |name: &str| model.vector(name).unwrap_or_default();
    let moved = |name: &str| Frame::moved(v(name));
    let back = |f: Frame| f.inverse().unwrap_or_default();
    let scale = model.vector("Lcl Scaling").unwrap_or(V3::from([1.0; 3]));
    let order = model.setting_number("RotationOrder").unwrap_or(0.0) as usize;
    [
        moved("Lcl Translation"),
        moved("RotationOffset"),
        moved("RotationPivot"),
        turned(v("PreRotation"), 0),
        turned(v("Lcl Rotation"), order),
        back(turned(v("PostRotation"), 0)),
        back(moved("RotationPivot")),
        moved("ScalingOffset"),
        moved("ScalingPivot"),
        Frame::scaled(scale.x, scale.y, scale.z),
        back(moved("ScalingPivot")),
    ]
    .iter()
    .fold(Frame::HERE, |all, f| all.then(f))
}

/// The mesh; the materials are only numbers in the list of the model yet.
fn mesh(g: &Node) -> Option<Piece> {
    let points = g.child("Vertices")?.list();
    let order = g.child("PolygonVertexIndex")?.list();
    let mut piece = Piece { points: points.chunks_exact(3).map(|p| V3::from([p[0], p[1], p[2]])).collect(), ..Default::default() };
    // Values that belong to corners, points or faces, maybe by their numbers.
    struct Layer {
        values: Vec<f64>,
        order: Option<Vec<f64>>,
        by: Vec<u8>,
        wide: usize,
    }
    impl Layer {
        fn at(&self, corner: usize, point: usize, face: usize) -> Option<&[f64]> {
            let i = match self.by.as_slice() {
                b"ByPolygonVertex" => corner,
                b"ByVertice" | b"ByVertex" => point,
                b"ByPolygon" => face,
                _ => 0,
            };
            let i = match &self.order {
                Some(order) => *order.get(i)? as usize,
                None => i,
            };
            self.values.get(i.checked_mul(self.wide)?..(i + 1) * self.wide)
        }
    }
    let layer = |name: &str, values: &str, order: &str, wide: usize| {
        let l = g.child(name)?;
        let by_number = l.child("ReferenceInformationType").is_some_and(|r| r.text(0) != b"Direct");
        let order = l.child(order).filter(|_| by_number).map(Node::list);
        Some(Layer { values: l.child(values)?.list(), order, by: l.child("MappingInformationType")?.text(0).to_vec(), wide })
    };
    let normals = layer("LayerElementNormal", "Normals", "NormalsIndex", 3);
    let places = layer("LayerElementUV", "UV", "UVIndex", 2);
    let materials = layer("LayerElementMaterial", "Materials", "", 1);
    let (mut start, mut face) = (0, 0);
    let mut good = true;
    for i in 0..order.len() {
        if order[i] >= 0.0 {
            continue;
        }
        // The last corner of a face is written as a negative number.
        let point = |i: usize| if order[i] < 0.0 { -order[i] as usize - 1 } else { order[i] as usize };
        let around: Vec<V3> = (start..=i).filter_map(|i| piece.points.get(point(i)).copied()).collect();
        if around.len() == i + 1 - start {
            let material = materials.as_ref().and_then(|m| Some(m.at(start, 0, face)?[0].max(0.0) as u32)).unwrap_or(0);
            for t in cut(&around) {
                let t = t.map(|c| start + c as usize);
                piece.triangles.push(t.map(|c| point(c) as u32));
                piece.materials.push(material);
                if let Some(n) = &normals {
                    piece.normals.push(t.map(|c| match n.at(c, point(c), face) {
                        Some(n) => pack(V3::from([n[0], n[1], n[2]])),
                        None => {
                            good = false;
                            0
                        }
                    }));
                }
                if let Some(p) = &places {
                    piece.places.push(t.map(|c| p.at(c, point(c), face).map_or([0.0; 2], |p| [p[0] as f32, 1.0 - p[1] as f32])));
                }
            }
        }
        (start, face) = (i + 1, face + 1);
    }
    if !good {
        piece.normals.clear();
    }
    Some(piece)
}

type Id = Vec<u8>;

struct Scene<'a> {
    objects: HashMap<Id, &'a Node>,
    /// What belongs to an object.
    inside: HashMap<Id, Vec<Id>>,
    pieces: HashMap<Id, Piece>,
    materials: HashMap<Id, u32>,
    plain: u32,
}

impl Scene<'_> {
    fn show(&self, id: &Id, place: &Frame, depth: usize, env: &Env, out: &mut Builder) {
        let Some(model) = self.objects.get(id).filter(|_| depth < 100 && !out.too_large && !env.stopped()) else { return };
        if model.name != b"Model" {
            return;
        }
        let place = place.then(&own_place(model));
        let children = self.inside.get(id).map_or(&[][..], |c| c);
        let materials: Vec<u32> = children.iter().filter_map(|c| self.materials.get(c).copied()).collect();
        // This part of the placement is only for the mesh, not for the children.
        let v = |name: &str| model.vector(name);
        let scale = v("GeometricScaling").unwrap_or(V3::from([1.0; 3]));
        let own = Frame::moved(v("GeometricTranslation").unwrap_or_default())
            .then(&turned(v("GeometricRotation").unwrap_or_default(), 0))
            .then(&Frame::scaled(scale.x, scale.y, scale.z));
        for piece in children.iter().chain([id]).filter_map(|c| self.pieces.get(c)) {
            let mut piece = piece.clone();
            for m in &mut piece.materials {
                *m = materials.get(*m as usize).or(materials.first()).copied().unwrap_or(self.plain);
            }
            out.add(&piece, &place.then(&own), self.plain);
        }
        for child in children.iter().filter(|c| *c != id) {
            self.show(child, &place, depth + 1, env, out);
        }
    }
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let mut nodes = Vec::new();
    if data.starts_with(b"Kaydara FBX Binary") {
        let mut r = Bytes { data, at: 23 };
        let version = r.u32().ok_or(Trouble::Damaged)?;
        while let Some(node) = binary(&mut r, version >= 7500, 0) {
            nodes.push(node);
        }
    } else {
        nodes = Text { data, at: 0 }.nodes(0);
    }
    let root = Node { children: nodes, ..Default::default() };
    let objects = root.child("Objects").ok_or(Trouble::Damaged)?;
    let settings = root.child("GlobalSettings").or(objects.child("GlobalSettings"));
    let setting = |name: &str| settings.and_then(|s| s.setting_number(name));
    out.unit(setting("UnitScaleFactor").unwrap_or(1.0) * 10.0);
    out.up(match setting("UpAxis") {
        Some(0.0) => V3::X,
        Some(2.0) => V3::Z,
        _ => V3::Y,
    });
    let plain = out.color(PLAIN);
    let mut scene =
        Scene { objects: HashMap::new(), inside: HashMap::new(), pieces: HashMap::new(), materials: HashMap::new(), plain };
    for object in &objects.children {
        if let Some(id) = object.id(0) {
            scene.objects.insert(id, object);
        }
    }
    let mut inner = std::collections::HashSet::new();
    let links = root.child("Connections").into_iter().flat_map(|c| &c.children);
    for c in links.filter(|c| matches!(c.name.as_slice(), b"C" | b"Connect")) {
        if let (Some(child), Some(parent)) = (c.id(1), c.id(2)) {
            if scene.objects.get(&parent).is_some_and(|p| p.name == b"Model") {
                inner.insert(child.clone());
            }
            scene.inside.entry(parent).or_default().push(child);
        }
    }
    for object in &objects.children {
        if env.stopped() {
            return Ok(());
        }
        let Some(id) = object.id(0) else { continue };
        if object.name == b"Material" {
            let color = object.vector("DiffuseColor").or(object.vector("Diffuse")).map(|c| shade([c.x, c.y, c.z]));
            let factor = object.setting_number("DiffuseFactor").unwrap_or(1.0).clamp(0.0, 1.0);
            let color = color.map(|c| c.map(|v| (v as f64 * factor) as u8));
            // A picture may stand in the file itself or next to it.
            let within = |id: &Id| scene.inside.get(id).into_iter().flatten().filter_map(|c| Some((c, *scene.objects.get(c)?))).collect::<Vec<_>>();
            let texture = within(&id).into_iter().find(|(_, o)| o.name == b"Texture");
            let cover = texture.and_then(|(t, o)| {
                let packed = within(t).into_iter().find_map(|(_, v)| Some(v.child("Content")?.text(0)).filter(|c| !c.is_empty()));
                packed.and_then(Cover::read).or_else(|| {
                    let name = o.child("RelativeFilename").or(o.child("FileName"))?.text(0);
                    Cover::read(&env.file(&String::from_utf8_lossy(name))?)
                })
            });
            let color = if cover.is_some() { [255; 3] } else { color.unwrap_or(PLAIN) };
            let material = out.material(Material { color, cover });
            scene.materials.insert(id, material);
        } else if let Some(piece) = mesh(object) {
            scene.pieces.insert(id, piece);
        }
    }
    for object in objects.children.iter().filter(|o| o.name == b"Model") {
        if let Some(id) = object.id(0).filter(|id| !inner.contains(id)) {
            scene.show(&id, &Frame::HERE, 0, env, out);
        }
    }
    if out.is_empty() {
        for piece in scene.pieces.values() {
            let piece = Piece { materials: Vec::new(), ..piece.clone() };
            out.add(&piece, &Frame::HERE, plain);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::v3;
    use crate::stl::tests::read_with;

    const TEXT: &str = r#"; FBX 7.3.0 project file
GlobalSettings:  {
    Properties70:  {
        P: "UpAxis", "int", "Integer", "",2
        P: "UnitScaleFactor", "double", "Number", "",100
    }
}
Objects:  {
    Geometry: 10, "Geometry::", "Mesh" {
        Vertices: *12 {
            a: 0,0,0,2,0,0,
2,2,0,0,2,0
        }
        PolygonVertexIndex: *4 {
            a: 0,1,2,-4
        }
    }
    Model: 20, "Model::a", "Mesh" {
        Properties70:  {
            P: "Lcl Translation", "Lcl Translation", "", "A",0,0,5
            P: "Lcl Rotation", "Lcl Rotation", "", "A",90,0,0
        }
    }
    Material: 30, "Material::red", "" {
        Properties70:  {
            P: "DiffuseColor", "Color", "", "A",1,0,0
        }
    }
}
Connections:  {
    C: "OO",20,0
    C: "OO",10,20
    C: "OO",30,20
}
"#;

    #[test]
    fn as_text() {
        let m = read_with(read, TEXT.as_bytes()).unwrap();
        assert_eq!((m.triangles.len(), m.unit, m.up), (2, Some(1000.0), V3::Z));
        assert!(m.size.far(v3(2.0, 0.0, 2.0)) < 1e-9, "{:?}", m.size);
        assert_eq!(m.materials[m.used[0] as usize].color, [255, 0, 0]);
    }

    #[test]
    fn as_numbers() {
        // The same records in the other form.
        fn write(n: &Node, out: &mut Vec<u8>) {
            let start = out.len();
            out.extend([0; 12]);
            out.push(n.name.len() as u8);
            out.extend(&n.name);
            let mut count = n.values.len() as u32;
            let numbers: Option<Vec<f64>> = n.child("a").map(|a| a.list());
            if let Some(list) = &numbers {
                count = 1;
                out.push(b'd');
                [list.len() as u32, 0, list.len() as u32 * 8].iter().for_each(|v| out.extend(v.to_le_bytes()));
                list.iter().for_each(|v| out.extend(v.to_le_bytes()));
            } else {
                for v in &n.values {
                    match v {
                        Value::Whole(i) => {
                            out.push(b'L');
                            out.extend(i.to_le_bytes());
                        }
                        Value::Text(t) => {
                            out.push(b'S');
                            out.extend((t.len() as u32).to_le_bytes());
                            out.extend(t);
                        }
                        _ => unreachable!(),
                    }
                }
                n.children.iter().for_each(|c| write(c, out));
                if !n.children.is_empty() {
                    out.extend([0; 13]);
                }
            }
            let end = out.len() as u32;
            out[start..start + 4].copy_from_slice(&end.to_le_bytes());
            out[start + 4..start + 8].copy_from_slice(&count.to_le_bytes());
        }
        let mut data = b"Kaydara FBX Binary  \0\x1a\0".to_vec();
        data.extend(7300u32.to_le_bytes());
        Text { data: TEXT.as_bytes(), at: 0 }.nodes(0).iter().for_each(|n| write(n, &mut data));
        data.extend([0; 13]);
        let m = read_with(read, &data).unwrap();
        assert_eq!((m.triangles.len(), m.unit, m.materials[m.used[0] as usize].color), (2, Some(1000.0), [255, 0, 0]));
        assert!(m.size.far(v3(2.0, 0.0, 2.0)) < 1e-9);
        assert_eq!(read_with(read, &data[..60]).err(), Some(Trouble::Damaged));
    }
}
