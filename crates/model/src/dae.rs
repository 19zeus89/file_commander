//! COLLADA: scenes in XML.

use crate::geom::{Frame, V3};
use crate::mesh::{cut, pack, shade, Builder, Cover, Material, Piece, PLAIN};
use crate::words::{number, whole, Words};
use crate::xml::Node;
use crate::{Env, Trouble};
use std::collections::HashMap;

struct Scene<'a> {
    names: HashMap<&'a str, &'a Node>,
    /// The parts of the meshes and the names of their materials.
    meshes: HashMap<&'a str, Vec<(Piece, &'a str)>>,
    materials: HashMap<&'a str, u32>,
    plain: u32,
}

fn numbers(node: &Node) -> Vec<f64> {
    Words(node.text.as_bytes()).filter_map(number).collect()
}

fn link<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.attr(name).map(|v| v.trim_start_matches('#'))
}

/// Values and how many of them belong together.
fn source(names: &HashMap<&str, &Node>, id: &str) -> Option<(Vec<f64>, usize)> {
    let node = names.get(id)?;
    let values = numbers(node.child("float_array")?);
    let accessor = node.child("technique_common").and_then(|t| t.child("accessor"));
    let step = accessor.and_then(|a| a.attr("stride")?.parse().ok()).unwrap_or(3);
    Some((values, step))
}

impl<'a> Scene<'a> {
    fn mesh(&self, mesh: &'a Node) -> Vec<(Piece, &'a str)> {
        let mut out = Vec::new();
        for part in &mesh.children {
            let kind = &*part.name;
            if !matches!(kind, "triangles" | "polylist" | "polygons" | "tristrips" | "trifans" | "lines" | "linestrips") {
                continue;
            }
            let mut piece = Piece::default();
            let (mut points, mut normals, mut places) = (None, None, None);
            let mut wide = 1;
            for input in part.all("input") {
                let offset = input.attr("offset").and_then(|o| o.parse::<usize>().ok()).unwrap_or(0).min(100);
                wide = wide.max(offset + 1);
                let Some(id) = link(input, "source") else { continue };
                match input.attr("semantic") {
                    Some("VERTEX") => {
                        for i in self.names.get(id).into_iter().flat_map(|v| v.all("input")) {
                            let source = link(i, "source").and_then(|s| source(&self.names, s)).map(|s| (offset, s));
                            match i.attr("semantic") {
                                Some("POSITION") => points = source,
                                Some("NORMAL") => normals = source,
                                Some("TEXCOORD") => places = source,
                                _ => {}
                            }
                        }
                    }
                    Some("NORMAL") => normals = source(&self.names, id).map(|s| (offset, s)),
                    Some("TEXCOORD") if places.is_none() => places = source(&self.names, id).map(|s| (offset, s)),
                    _ => {}
                }
            }
            let Some((at, (values, step))) = points.filter(|(_, (_, step))| *step >= 3) else { continue };
            piece.points = values.chunks_exact(step).map(|p| V3::from([p[0], p[1], p[2]])).collect();
            let normals = normals.filter(|(_, (_, step))| *step >= 3);
            let normals = normals.map(|(at, (v, step))| (at, v.chunks_exact(step).map(|n| pack(V3::from([n[0], n[1], n[2]]))).collect::<Vec<_>>()));
            let places = places.filter(|(_, (_, step))| *step >= 2);
            let places = places.map(|(at, (v, step))| (at, v.chunks_exact(step).map(|n| [n[0] as f32, 1.0 - n[1] as f32]).collect::<Vec<_>>()));
            // Every list of corners, and how many corners the faces have.
            let mut faces: Vec<Vec<u32>> = Vec::new();
            for p in part.all("p").chain(part.all("ph").filter_map(|h| h.child("p"))) {
                let list: Vec<u32> = Words(p.text.as_bytes()).map(|w| whole(w).map_or(u32::MAX, |n| n as u32)).collect();
                match kind {
                    "triangles" => faces.extend(list.chunks_exact(3 * wide).map(<[u32]>::to_vec)),
                    "lines" => faces.extend(list.chunks_exact(2 * wide).map(<[u32]>::to_vec)),
                    "polylist" => {
                        let counts = part.child("vcount").map_or("", |c| &c.text);
                        let mut rest = &list[..];
                        for n in Words(counts.as_bytes()).filter_map(whole) {
                            let size = (n.max(0) as usize).saturating_mul(wide);
                            if size > rest.len() {
                                break;
                            }
                            faces.push(rest[..size].to_vec());
                            rest = &rest[size..];
                        }
                    }
                    "tristrips" | "trifans" => {
                        let corner = |i: usize| &list[i * wide..(i + 1) * wide];
                        for i in 2..list.len() / wide {
                            let first = if kind == "trifans" { [0, i - 1, i] } else { [i - 2 + i % 2, i - 1 - i % 2, i] };
                            faces.push(first.map(corner).concat());
                        }
                    }
                    _ => faces.push(list),
                }
            }
            for face in &faces {
                let corners: Vec<&[u32]> = face.chunks_exact(wide).collect();
                if corners.iter().any(|c| c[at] as usize >= piece.points.len()) {
                    continue;
                }
                if kind.starts_with("line") {
                    piece.lines.extend(corners.windows(2).map(|w| [w[0][at], w[1][at]]));
                    continue;
                }
                let around: Vec<V3> = corners.iter().map(|c| piece.points[c[at] as usize]).collect();
                for t in cut(&around) {
                    let t = t.map(|i| corners[i as usize]);
                    piece.triangles.push(t.map(|c| c[at]));
                    if let Some((at, n)) = &normals {
                        piece.normals.push(t.map(|c| n.get(c[*at] as usize).copied().unwrap_or(0)));
                    }
                    if let Some((at, n)) = &places {
                        piece.places.push(t.map(|c| n.get(c[*at] as usize).copied().unwrap_or_default()));
                    }
                }
            }
            if !piece.triangles.is_empty() || !piece.lines.is_empty() {
                out.push((piece, part.attr("material").unwrap_or_default()));
            }
        }
        out
    }

    fn node(&self, node: &'a Node, place: &Frame, depth: usize, out: &mut Builder) {
        if depth > 100 || out.too_large {
            return;
        }
        let mut place = *place;
        for c in &node.children {
            let n = || numbers(c);
            let own = match &*c.name {
                "translate" => n().get(..3).map(|n| Frame::moved(V3::from([n[0], n[1], n[2]]))),
                "scale" => n().get(..3).map(|n| Frame::scaled(n[0], n[1], n[2])),
                "rotate" => n().get(..4).map(|n| Frame::turned(V3::from([n[0], n[1], n[2]]), n[3].to_radians())),
                // Here the rows follow each other, not the columns.
                "matrix" => n().get(..16).and_then(|n| Frame::columns(&(0..16).map(|i| n[i % 4 * 4 + i / 4]).collect::<Vec<_>>())),
                _ => None,
            };
            if let Some(own) = own {
                place = place.then(&own);
            }
        }
        for c in &node.children {
            match &*c.name {
                "node" => self.node(c, &place, depth + 1, out),
                "instance_node" => {
                    if let Some(n) = link(c, "url").and_then(|u| self.names.get(u)) {
                        self.node(n, &place, depth + 1, out);
                    }
                }
                "instance_geometry" | "instance_controller" => {
                    let mut id = link(c, "url").unwrap_or_default();
                    // A skeleton moves the mesh, but here it stands still.
                    if &*c.name == "instance_controller" {
                        let skin = self.names.get(id).and_then(|n| n.child("skin").or(n.child("morph")));
                        id = skin.and_then(|s| link(s, "source")).unwrap_or_default();
                    }
                    let bound = |name: &str| {
                        let common = c.child("bind_material")?.child("technique_common")?;
                        let m = common.all("instance_material").find(|m| m.attr("symbol") == Some(name))?;
                        self.materials.get(link(m, "target")?).copied()
                    };
                    for (piece, name) in self.meshes.get(id).into_iter().flatten() {
                        let material = bound(name).or(self.materials.get(name).copied()).unwrap_or(self.plain);
                        out.add(piece, &place, material);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The colour or the picture of an effect.
fn effect(names: &HashMap<&str, &Node>, node: &Node, env: &Env) -> Option<Material> {
    let mut found = None;
    node.walk(&mut |n| {
        if &*n.name == "diffuse" && found.is_none() {
            found = Some(n);
        }
    });
    let diffuse = found?;
    if let Some(c) = diffuse.child("color").map(numbers).filter(|c| c.len() >= 3) {
        return Some(Material::new(shade([c[0], c[1], c[2]])));
    }
    // The name of a sampler, which names a surface, which names a picture.
    let texture = diffuse.child("texture")?.attr("texture")?;
    let mut params = HashMap::new();
    node.walk(&mut |n| {
        if let ("newparam", Some(id)) = (&*n.name, n.attr("sid")) {
            params.insert(id, n);
        }
    });
    let inner = |id: &str, kind: &str, what: &str| -> Option<String> {
        Some(params.get(id)?.child(kind)?.child(what)?.text.trim().to_string())
    };
    let surface = inner(texture, "sampler2D", "source");
    let image = surface.and_then(|s| inner(&s, "surface", "init_from")).unwrap_or(texture.to_string());
    let from = names.get(image.as_str())?.child("init_from")?;
    let name = from.child("ref").unwrap_or(from).text.trim().trim_start_matches("file://").to_string();
    Some(Material { color: [255; 3], cover: Cover::read(&env.file(&name)?) })
}

pub fn read(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let root = Node::parse(data).filter(|n| &*n.name == "COLLADA").ok_or(Trouble::Damaged)?;
    let mut names = HashMap::new();
    let (mut geometries, mut materials, mut scenes) = (Vec::new(), Vec::new(), Vec::new());
    root.walk(&mut |n| {
        if let Some(id) = n.attr("id") {
            names.insert(id, n);
            match &*n.name {
                "geometry" => geometries.push((id, n)),
                "material" => materials.push((id, n)),
                _ => {}
            }
        }
        if &*n.name == "visual_scene" {
            scenes.push(n);
        }
    });
    let asset = root.child("asset");
    let meter = asset.and_then(|a| a.child("unit")?.attr("meter")?.parse::<f64>().ok()).unwrap_or(1.0);
    out.unit(meter * 1000.0);
    out.up(match asset.and_then(|a| a.child("up_axis")).map(|a| a.text.trim()) {
        Some("Z_UP") => V3::Z,
        Some("X_UP") => V3::X,
        _ => V3::Y,
    });
    let plain = out.color(PLAIN);
    let mut scene = Scene { names, meshes: HashMap::new(), materials: HashMap::new(), plain };
    for (id, m) in materials {
        let url = m.child("instance_effect").and_then(|e| link(e, "url"));
        let effect = url.and_then(|u| scene.names.get(u)).and_then(|e| effect(&scene.names, e, env));
        scene.materials.insert(id, effect.map_or(plain, |e| out.material(e)));
    }
    for (id, g) in geometries {
        if env.stopped() {
            return Ok(());
        }
        if let Some(mesh) = g.child("mesh") {
            let parts = scene.mesh(mesh);
            scene.meshes.insert(id, parts);
        }
    }
    let shown = root.child("scene").and_then(|s| s.child("instance_visual_scene")).and_then(|i| link(i, "url"));
    let shown = shown.and_then(|u| scene.names.get(u).copied()).or(scenes.first().copied());
    if let Some(s) = shown {
        scene.node(s, &Frame::HERE, 0, out);
    }
    if out.is_empty() {
        for (piece, name) in scene.meshes.values().flatten() {
            out.add(piece, &Frame::HERE, scene.materials.get(name).copied().unwrap_or(plain));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::v3;
    use crate::stl::tests::read_with;

    #[test]
    fn a_scene() {
        let text = br##"<COLLADA><asset><unit meter="0.01"/><up_axis>Z_UP</up_axis></asset>
            <library_effects><effect id="e"><profile_COMMON><technique><lambert><diffuse><color>0 1 0 1</color></diffuse></lambert></technique></profile_COMMON></effect></library_effects>
            <library_materials><material id="m"><instance_effect url="#e"/></material></library_materials>
            <library_geometries><geometry id="g"><mesh>
              <source id="p"><float_array id="pa" count="12">0 0 0 2 0 0 2 2 0 0 2 0</float_array><technique_common><accessor stride="3"/></technique_common></source>
              <source id="n"><float_array id="na" count="3">0 0 1</float_array></source>
              <vertices id="v"><input semantic="POSITION" source="#p"/></vertices>
              <polylist material="s" count="1"><input semantic="VERTEX" source="#v" offset="0"/><input semantic="NORMAL" source="#n" offset="1"/>
                <vcount>4</vcount><p>0 0 1 0 2 0 3 0</p></polylist></mesh></geometry></library_geometries>
            <library_visual_scenes><visual_scene id="s"><node><translate>0 0 5</translate><rotate>1 0 0 90</rotate>
              <instance_geometry url="#g"><bind_material><technique_common><instance_material symbol="s" target="#m"/></technique_common></bind_material></instance_geometry>
              <node><matrix>1 0 0 10 0 1 0 0 0 0 1 0 0 0 0 1</matrix><instance_geometry url="#g"/></node></node></visual_scene></library_visual_scenes>
            <scene><instance_visual_scene url="#s"/></scene></COLLADA>"##;
        let m = read_with(read, text).unwrap();
        assert_eq!((m.triangles.len(), m.unit, m.up), (4, Some(10.0), V3::Z));
        assert!(m.size.far(v3(12.0, 0.0, 2.0)) < 1e-9, "{:?}", m.size);
        let color = |i: usize| m.materials[m.used[i] as usize].color;
        assert_eq!((color(0), color(3)), ([0, 255, 0], PLAIN));
        assert_eq!(read_with(read, b"<other/>").err(), Some(Trouble::Damaged));
    }
}
