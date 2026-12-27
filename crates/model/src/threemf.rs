//! 3MF, a packed XML document for printers, and its forerunner AMF.

use crate::geom::{v3, Frame, V3};
use crate::mesh::{Builder, Color, Piece, PLAIN};
use crate::words::{number, whole, Words};
use crate::xml::{local, Node};
use crate::{Env, Trouble};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::{Cursor, Read};

/// Parts may stand in other files of the package.
type Name = (String, u32);

#[derive(Default)]
struct Object {
    piece: Piece,
    parts: Vec<(Name, Frame)>,
    color: Option<u32>,
}

fn attrs(tag: &BytesStart, mut each: impl FnMut(&[u8], &[u8])) {
    for a in tag.attributes().with_checks(false).flatten() {
        each(local(a.key.as_ref()), &a.value);
    }
}

fn color(text: &[u8]) -> Option<Color> {
    let digits = std::str::from_utf8(text).ok()?.trim().strip_prefix('#')?;
    let part = |i: usize| u8::from_str_radix(digits.get(i..i + 2)?, 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// Twelve numbers: three directions and the origin.
fn frame(text: &[u8]) -> Frame {
    let n: Vec<f64> = Words(text).filter_map(number).collect();
    if n.len() != 12 {
        return Frame::HERE;
    }
    Frame { x: v3(n[0], n[1], n[2]), y: v3(n[3], n[4], n[5]), z: v3(n[6], n[7], n[8]), o: v3(n[9], n[10], n[11]) }
}

fn unit(name: &[u8]) -> f64 {
    match name {
        b"micron" => 0.001,
        b"centimeter" => 10.0,
        b"meter" => 1000.0,
        b"inch" => 25.4,
        b"foot" | b"feet" => 304.8,
        _ => 1.0,
    }
}

struct Package {
    objects: HashMap<Name, Object>,
    items: Vec<(Name, Frame)>,
    unit: f64,
}

impl Package {
    /// Reads a document of the package; the others that it names are returned.
    fn read(&mut self, file: &str, data: &[u8], main: bool, env: &Env, out: &mut Builder) -> Vec<String> {
        let mut reader = Reader::from_reader(data);
        reader.config_mut().check_end_names = false;
        let mut others = Vec::new();
        // The colours of the groups of materials by the number of the group.
        let mut groups: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut group = 0;
        let mut id = 0;
        let mut object = Object::default();
        let mut usual = (None, 0);
        let mut count = 0usize;
        while let Ok(event) = reader.read_event() {
            let (tag, closed) = match &event {
                Event::Start(tag) => (tag, false),
                Event::Empty(tag) => (tag, true),
                Event::End(tag) => {
                    if local(tag.name().as_ref()) == b"object" {
                        self.objects.insert((file.into(), id), std::mem::take(&mut object));
                    }
                    continue;
                }
                Event::Eof => break,
                _ => continue,
            };
            count += 1;
            if count.is_multiple_of(100_000) && env.stopped() {
                break;
            }
            let number_of = |v: &[u8]| whole(v).unwrap_or(0) as u32;
            match local(tag.name().as_ref()) {
                b"vertex" => {
                    let mut p = V3::ZERO;
                    attrs(tag, |k, v| match k {
                        b"x" => p.x = number(v).unwrap_or(0.0),
                        b"y" => p.y = number(v).unwrap_or(0.0),
                        b"z" => p.z = number(v).unwrap_or(0.0),
                        _ => {}
                    });
                    object.piece.points.push(p);
                }
                b"triangle" => {
                    let (mut t, mut own, mut first) = ([0; 3], usual.0, None);
                    attrs(tag, |k, v| match k {
                        b"v1" => t[0] = number_of(v),
                        b"v2" => t[1] = number_of(v),
                        b"v3" => t[2] = number_of(v),
                        b"pid" => own = Some(number_of(v)),
                        b"p1" => first = Some(number_of(v)),
                        _ => {}
                    });
                    object.piece.triangles.push(t);
                    let material = own.and_then(|g| groups.get(&g)?.get(first.unwrap_or(usual.1) as usize).copied());
                    let done = object.piece.triangles.len() - 1;
                    if material.is_some() || !object.piece.materials.is_empty() {
                        let plain = object.color.unwrap_or_else(|| out.color(PLAIN));
                        object.piece.materials.resize(done, plain);
                        object.piece.materials.push(material.unwrap_or(plain));
                    }
                }
                b"object" => {
                    object = Object::default();
                    usual = (None, 0);
                    attrs(tag, |k, v| match k {
                        b"id" => id = number_of(v),
                        b"pid" => usual.0 = Some(number_of(v)),
                        b"pindex" => usual.1 = number_of(v),
                        _ => {}
                    });
                    object.color = usual.0.and_then(|g| groups.get(&g)?.get(usual.1 as usize).copied());
                    if closed {
                        self.objects.insert((file.into(), id), std::mem::take(&mut object));
                    }
                }
                name @ (b"component" | b"item") => {
                    let (mut part, mut place, mut printed) = ((file.to_string(), 0), Frame::HERE, true);
                    attrs(tag, |k, v| match k {
                        b"objectid" => part.1 = number_of(v),
                        b"transform" => place = frame(v),
                        b"path" => part.0 = String::from_utf8_lossy(v).trim_start_matches('/').to_lowercase(),
                        b"printable" => printed = v != b"0",
                        _ => {}
                    });
                    if part.0 != file {
                        others.push(part.0.clone());
                    }
                    if name == b"component" {
                        object.parts.push((part, place));
                    } else if main && printed {
                        self.items.push((part, place));
                    }
                }
                b"basematerials" | b"colorgroup" => attrs(tag, |k, v| {
                    if k == b"id" {
                        group = number_of(v);
                        groups.insert(group, Vec::new());
                    }
                }),
                b"base" | b"color" => attrs(tag, |k, v| {
                    if let (b"displaycolor" | b"color", Some(c)) = (k, color(v)) {
                        groups.entry(group).or_default().push(out.color(c));
                    }
                }),
                b"model" if main => attrs(tag, |k, v| {
                    if k == b"unit" {
                        self.unit = unit(v);
                    }
                }),
                _ => {}
            }
        }
        others
    }

    fn place(&self, name: &Name, place: &Frame, usual: u32, depth: usize, out: &mut Builder) {
        let Some(object) = self.objects.get(name).filter(|_| depth < 32 && !out.too_large) else { return };
        let usual = object.color.unwrap_or(usual);
        if !object.piece.triangles.is_empty() {
            out.add(&object.piece, place, usual);
        }
        for (part, own) in &object.parts {
            self.place(part, &place.then(own), usual, depth + 1, out);
        }
    }
}

pub fn read(data: Vec<u8>, env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).map_err(|_| Trouble::Damaged)?;
    let names: Vec<String> = zip.file_names().filter_map(|n| Some(n.ok()?.into_owned())).collect();
    let main = names.iter().find(|n| n.eq_ignore_ascii_case("3D/3dmodel.model"));
    let main = main.or_else(|| names.iter().find(|n| n.to_lowercase().ends_with(".model"))).ok_or(Trouble::Damaged)?;
    let mut package = Package { objects: HashMap::new(), items: Vec::new(), unit: 1.0 };
    let mut queue = vec![main.to_lowercase()];
    let mut done = 0;
    while done < queue.len() && queue.len() < 10_000 {
        let name = queue[done].clone();
        done += 1;
        let Some(real) = names.iter().find(|n| n.to_lowercase() == name) else { continue };
        let mut data = Vec::new();
        let file = zip.by_name(real).map_err(|_| Trouble::Damaged)?;
        file.take(crate::LIMIT).read_to_end(&mut data).map_err(|_| Trouble::Damaged)?;
        for other in package.read(&name, &data, done == 1, env, out) {
            if !queue.contains(&other) {
                queue.push(other);
            }
        }
    }
    let plain = out.color(PLAIN);
    out.unit(package.unit);
    for (name, place) in &package.items {
        package.place(name, place, plain, 0, out);
    }
    // Nothing is meant to be printed, but it can be looked at.
    if out.is_empty() {
        for object in package.objects.values().filter(|o| !o.piece.triangles.is_empty()) {
            out.add(&object.piece, &Frame::HERE, object.color.unwrap_or(plain));
        }
    }
    Ok(())
}

pub fn read_amf(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let root = Node::parse(data).filter(|n| &*n.name == "amf").ok_or(Trouble::Damaged)?;
    let value = |n: &Node, name: &str| n.child(name).and_then(|c| number(c.text.trim().as_bytes()));
    let color = |n: &Node| {
        let c = n.child("color")?;
        Some(crate::mesh::shade([value(c, "r")?, value(c, "g")?, value(c, "b")?]))
    };
    let plain = out.color(PLAIN);
    let mut materials = HashMap::new();
    for m in root.all("material") {
        if let (Some(id), Some(c)) = (m.attr("id"), color(m)) {
            materials.insert(id, out.color(c));
        }
    }
    let mut objects: HashMap<&str, (Piece, u32)> = HashMap::new();
    for object in root.all("object") {
        if env.stopped() {
            return Ok(());
        }
        let own = color(object).map_or(plain, |c| out.color(c));
        let mut piece = Piece::default();
        for mesh in object.all("mesh") {
            let first = piece.points.len() as u32;
            for vertex in mesh.child("vertices").into_iter().flat_map(|v| v.all("vertex")) {
                let at = |name: &str| vertex.child("coordinates").and_then(|c| value(c, name)).unwrap_or(0.0);
                piece.points.push(v3(at("x"), at("y"), at("z")));
            }
            for volume in mesh.all("volume") {
                let named = volume.attr("materialid").and_then(|m| materials.get(m)).copied();
                let usual = color(volume).map(|c| out.color(c)).or(named).unwrap_or(own);
                for t in volume.all("triangle") {
                    let corner = |name: &str| value(t, name).map_or(u32::MAX, |v| v as u32 + first);
                    piece.triangles.push([corner("v1"), corner("v2"), corner("v3")]);
                    piece.materials.push(color(t).map_or(usual, |c| out.color(c)));
                }
            }
        }
        objects.insert(object.attr("id").unwrap_or_default(), (piece, own));
    }
    out.unit(unit(root.attr("unit").unwrap_or_default().as_bytes()));
    for i in root.all("constellation").flat_map(|c| c.all("instance")) {
        let Some((piece, own)) = i.attr("objectid").and_then(|o| objects.get(o)) else { continue };
        let at = |name: &str| value(i, name).unwrap_or(0.0);
        let turn = |axis: V3, name: &str| Frame::turned(axis, at(name).to_radians());
        let turned = turn(V3::Z, "rz").then(&turn(V3::Y, "ry")).then(&turn(V3::X, "rx"));
        out.add(piece, &Frame { o: v3(at("deltax"), at("deltay"), at("deltaz")), ..turned }, *own);
    }
    if out.is_empty() {
        objects.values().for_each(|(piece, own)| out.add(piece, &Frame::HERE, *own));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stl::tests::read_with;
    use std::io::Write;

    #[test]
    fn a_package_with_parts_in_two_files() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut file = |name: &str, text: &str| {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        };
        let mesh = r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices>
            <triangles><triangle v1="0" v2="1" v3="2"/><triangle v1="2" v2="1" v3="0" pid="5" p1="1"/></triangles></mesh>"#;
        file("3D/Objects/a.model", &format!(r##"<model><resources><basematerials id="5"><base displaycolor="#FF0000"/><base displaycolor="#00FF00FF"/></basematerials>
            <object id="7" pid="5" pindex="0">{mesh}</object></resources></model>"##));
        file("3D/3dmodel.model", r#"<model unit="inch"><resources><object id="1"><components>
            <component objectid="7" p:path="/3D/Objects/a.model" transform="1 0 0 0 1 0 0 0 1 0 0 0"/>
            <component objectid="7" p:path="/3D/Objects/a.model" transform="1 0 0 0 1 0 0 0 1 9 0 0"/></components></object></resources>
            <build><item objectid="1"/><item objectid="1" printable="0"/></build></model>"#);
        let data = zip.finish().unwrap().into_inner();
        let m = read_with(|d, e, o| read(d.to_vec(), e, o), &data).unwrap();
        assert_eq!((m.triangles.len(), m.size, m.unit), (4, v3(10.0, 1.0, 0.0), Some(25.4)));
        let color = |i: usize| m.materials[m.used[i] as usize].color;
        assert_eq!((color(0), color(1)), ([255, 0, 0], [0, 255, 0]));
        assert_eq!(read_with(|d, e, o| read(d.to_vec(), e, o), b"none").err(), Some(Trouble::Damaged));
    }

    #[test]
    fn the_forerunner() {
        let point = |x: i32, y: i32| format!("<vertex><coordinates><x>{x}</x><y>{y}</y><z>0</z></coordinates></vertex>");
        let text = format!(
            "<amf unit=\"meter\"><material id=\"2\"><color><r>0</r><g>0</g><b>1</b></color></material><object id=\"1\"><mesh><vertices>{}{}{}</vertices>\
             <volume materialid=\"2\"><triangle><v1>0</v1><v2>1</v2><v3>2</v3></triangle></volume></mesh></object>\
             <constellation id=\"3\"><instance objectid=\"1\"><deltax>5</deltax><rz>90</rz></instance><instance objectid=\"1\"/></constellation></amf>",
            point(0, 0), point(2, 0), point(0, 1)
        );
        let m = read_with(read_amf, text.as_bytes()).unwrap();
        assert_eq!((m.triangles.len(), m.unit, m.materials[m.used[0] as usize].color), (2, Some(1000.0), [0, 0, 255]));
        assert!((m.size.x - 5.0).abs() < 1e-9 && (m.size.y - 2.0).abs() < 1e-9);
    }
}
