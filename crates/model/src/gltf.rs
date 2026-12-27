//! glTF: a description in JSON and numbers in binary files.

use crate::geom::{Frame, V3};
use crate::mesh::{from_light, pack, Builder, Color, Cover, Material, Piece, PLAIN};
use crate::{Env, Trouble};
use serde_json::Value;

struct Scene<'a> {
    json: Value,
    buffers: Vec<Vec<u8>>,
    env: &'a Env<'a>,
}

/// Text that stands for other bytes, six bits in a letter.
pub fn letters(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0);
    for b in text.bytes() {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

fn numbers(v: &Value) -> Option<Vec<f64>> {
    v.as_array()?.iter().map(Value::as_f64).collect()
}

fn whole(v: &Value, name: &str) -> Option<usize> {
    v.get(name)?.as_u64().map(|n| n as usize)
}

impl Scene<'_> {
    fn load(&self, uri: &str) -> Option<Vec<u8>> {
        if let Some(data) = uri.strip_prefix("data:") {
            return Some(letters(data.split_once(',')?.1));
        }
        // Names may have their signs replaced by numbers.
        let mut name = Vec::new();
        let mut bytes = uri.bytes();
        while let Some(b) = bytes.next() {
            let code = |a: Option<u8>, b: Option<u8>| u8::from_str_radix(std::str::from_utf8(&[a?, b?]).ok()?, 16).ok();
            name.push(if b == b'%' { code(bytes.next(), bytes.next())? } else { b });
        }
        self.env.file(&String::from_utf8(name).ok()?)
    }

    /// The bytes of a view, and the space between its values.
    fn view(&self, n: usize) -> Option<(&[u8], Option<usize>)> {
        let view = self.json["bufferViews"].get(n)?;
        let start = whole(view, "byteOffset").unwrap_or(0);
        let data = self.buffers.get(whole(view, "buffer")?)?;
        Some((data.get(start..start.checked_add(whole(view, "byteLength")?)?)?, whole(view, "byteStride")))
    }

    /// The values of an accessor one after another and how many belong together.
    fn values(&self, n: usize) -> Option<(Vec<f32>, usize)> {
        let a = self.json["accessors"].get(n)?;
        let size = match a["type"].as_str()? {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => return None,
        };
        let count = whole(a, "count")?;
        let normal = a["normalized"].as_bool().unwrap_or(false);
        let kind = whole(a, "componentType")?;
        let mut out = match whole(a, "bufferView") {
            Some(view) => {
                let (data, stride) = self.view(view)?;
                read(data.get(whole(a, "byteOffset").unwrap_or(0)..)?, kind, size, count, stride, normal)?
            }
            None => vec![0.0; count.min(1 << 28) * size],
        };
        // Some of the values may be replaced by others.
        if let Some(sparse) = a.get("sparse") {
            let part = |name: &str, kind: usize, size: usize| {
                let p = &sparse[name];
                let (data, _) = self.view(whole(p, "bufferView")?)?;
                read(data.get(whole(p, "byteOffset").unwrap_or(0)..)?, kind, size, whole(sparse, "count")?, None, normal)
            };
            let places = part("indices", whole(&sparse["indices"], "componentType")?, 1)?;
            let values = part("values", kind, size)?;
            for (i, place) in places.iter().enumerate() {
                out.get_mut(*place as usize * size..(*place as usize + 1) * size)?.copy_from_slice(&values[i * size..(i + 1) * size]);
            }
        }
        Some((out, size))
    }

    fn indices(&self, n: usize) -> Option<Vec<u32>> {
        let a = self.json["accessors"].get(n)?;
        let (data, _) = self.view(whole(a, "bufferView")?)?;
        let data = data.get(whole(a, "byteOffset").unwrap_or(0)..)?;
        let count = whole(a, "count")?;
        Some(match whole(a, "componentType")? {
            5121 => data.get(..count)?.iter().map(|b| *b as u32).collect(),
            5123 => data.get(..count.checked_mul(2)?)?.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as u32).collect(),
            _ => data.get(..count.checked_mul(4)?)?.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect(),
        })
    }

    fn material(&self, m: &Value) -> Material {
        let base = &m["pbrMetallicRoughness"];
        // An older way to describe materials.
        let old = &m["extensions"]["KHR_materials_pbrSpecularGlossiness"];
        let factor = numbers(&base["baseColorFactor"]).or(numbers(&old["diffuseFactor"])).filter(|c| c.len() >= 3);
        let texture = base.get("baseColorTexture").or(old.get("diffuseTexture"));
        let cover = texture.and_then(|t| {
            let texture = self.json["textures"].get(whole(t, "index")?)?;
            let source = whole(texture, "source").or_else(|| whole(&texture["extensions"]["EXT_texture_webp"], "source"))?;
            let image = self.json["images"].get(source)?;
            match image["uri"].as_str() {
                Some(uri) => Cover::read(&self.load(uri)?),
                None => Cover::read(self.view(whole(image, "bufferView")?)?.0),
            }
        });
        let color = factor.map_or([1.0; 3], |c| [c[0], c[1], c[2]]);
        Material { color: from_light(color), cover }
    }

    fn piece(&self, p: &Value) -> Option<Piece> {
        let mut piece = Piece::default();
        let attributes = &p["attributes"];
        let (points, 3) = self.values(whole(attributes, "POSITION")?)? else { return None };
        let count = points.len() / 3;
        piece.points = points.chunks_exact(3).map(|p| V3::from([p[0], p[1], p[2]])).collect();
        let order = match whole(p, "indices") {
            Some(n) => self.indices(n)?,
            None => (0..count as u32).collect(),
        };
        let pick = |i: usize| order[i];
        match whole(p, "mode").unwrap_or(4) {
            0 => return Some(piece),
            mode @ 1..=3 => {
                let step = if mode == 1 { 2 } else { 1 };
                piece.lines = (0..order.len().saturating_sub(1)).step_by(step).map(|i| [pick(i), pick(i + 1)]).collect();
                return Some(piece);
            }
            4 => piece.triangles = order.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect(),
            5 => piece.triangles = (2..order.len()).map(|i| [pick(i - 2 + i % 2), pick(i - 1 - i % 2), pick(i)]).collect(),
            _ => piece.triangles = (2..order.len()).map(|i| [pick(0), pick(i - 1), pick(i)]).collect(),
        }
        if piece.triangles.iter().flatten().any(|i| *i as usize >= count) {
            return None;
        }
        let of = |name: &str| self.values(whole(attributes, name)?);
        if let Some((n, 3)) = of("NORMAL").filter(|(n, _)| n.len() == count * 3) {
            let n: Vec<u32> = n.chunks_exact(3).map(|n| pack(V3::from([n[0], n[1], n[2]]))).collect();
            piece.normals = piece.triangles.iter().map(|t| t.map(|i| n[i as usize])).collect();
        }
        if let Some((n, 2)) = of("TEXCOORD_0").filter(|(n, _)| n.len() == count * 2) {
            piece.places = piece.triangles.iter().map(|t| t.map(|i| [n[i as usize * 2], n[i as usize * 2 + 1]])).collect();
        }
        if let Some((n, size)) = of("COLOR_0").filter(|(n, size)| *size >= 3 && n.len() == count * size) {
            let color = |c: &[f32]| -> Color { from_light([c[0] as f64, c[1] as f64, c[2] as f64]) };
            piece.tints = n.chunks_exact(size).map(color).collect();
        }
        Some(piece)
    }

    fn node(&self, n: usize, place: &Frame, meshes: &[Vec<(Piece, u32)>], depth: usize, out: &mut Builder) {
        let Some(node) = self.json["nodes"].get(n).filter(|_| depth < 100 && !out.too_large && !self.env.stopped()) else { return };
        let own = match numbers(&node["matrix"]) {
            Some(m) => Frame::columns(&m).unwrap_or_default(),
            None => {
                let part = |name: &str, usual: &[f64]| numbers(&node[name]).filter(|v| v.len() == usual.len()).unwrap_or(usual.to_vec());
                let (t, r, s) = (part("translation", &[0.0; 3]), part("rotation", &[0.0, 0.0, 0.0, 1.0]), part("scale", &[1.0; 3]));
                Frame::moved(V3::from([t[0], t[1], t[2]])).then(&Frame::quaternion(r[0], r[1], r[2], r[3])).then(&Frame::scaled(s[0], s[1], s[2]))
            }
        };
        let place = place.then(&own);
        for (piece, material) in whole(node, "mesh").and_then(|m| meshes.get(m)).into_iter().flatten() {
            out.add(piece, &place, *material);
        }
        for child in node["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            self.node(child as usize, &place, meshes, depth + 1, out);
        }
    }
}

fn read(data: &[u8], kind: usize, size: usize, count: usize, stride: Option<usize>, normal: bool) -> Option<Vec<f32>> {
    let wide = match kind {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        _ => 4,
    };
    let stride = stride.filter(|s| *s >= wide * size).unwrap_or(wide * size);
    if count == 0 || data.len() < stride.checked_mul(count - 1)? + wide * size {
        return None;
    }
    let mut out = Vec::with_capacity(count * size);
    for i in 0..count {
        for b in data[i * stride..i * stride + wide * size].chunks_exact(wide) {
            let (value, most) = match kind {
                5120 => (b[0] as i8 as f32, 127.0),
                5121 => (b[0] as f32, 255.0),
                5122 => (i16::from_le_bytes([b[0], b[1]]) as f32, 32767.0),
                5123 => (u16::from_le_bytes([b[0], b[1]]) as f32, 65535.0),
                5125 => (u32::from_le_bytes(b.try_into().ok()?) as f32, u32::MAX as f32),
                _ => (f32::from_le_bytes(b.try_into().ok()?), 1.0),
            };
            out.push(if normal { (value / most).max(-1.0) } else { value });
        }
    }
    Some(out)
}

pub fn read_scene(data: &[u8], env: &Env, out: &mut Builder) -> Result<(), Trouble> {
    let word = |i: usize| data.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let (text, mut packed) = if data.starts_with(b"glTF") {
        let size = word(12).ok_or(Trouble::Damaged)?;
        let text = data.get(20..20usize.saturating_add(size)).ok_or(Trouble::Damaged)?;
        let next = 20 + size;
        let part = word(next).and_then(|n| data.get(next + 8..(next + 8).saturating_add(n)));
        (text, part.map(<[u8]>::to_vec))
    } else {
        (data, None)
    };
    let json: Value = serde_json::from_slice(text.trim_ascii_end().strip_suffix(b"\0").unwrap_or(text)).map_err(|_| Trouble::Damaged)?;
    let needed = json["extensionsRequired"].as_array().into_iter().flatten().filter_map(Value::as_str);
    if needed.into_iter().any(|e| e.contains("draco") || e.contains("meshopt")) {
        return Err(Trouble::Unsupported);
    }
    let mut scene = Scene { json, buffers: Vec::new(), env };
    for i in 0..scene.json["buffers"].as_array().map_or(0, Vec::len) {
        let uri = scene.json["buffers"][i]["uri"].as_str();
        let data = match uri {
            Some(uri) => scene.load(uri),
            None => packed.take(),
        };
        scene.buffers.push(data.unwrap_or_default());
    }
    out.unit(1000.0);
    let plain = out.color(PLAIN);
    let list = |name: &str| scene.json[name].as_array().into_iter().flatten();
    let materials: Vec<u32> = list("materials").map(|m| out.material(scene.material(m))).collect();
    let mut meshes = Vec::new();
    for mesh in list("meshes") {
        if env.stopped() {
            return Ok(());
        }
        let parts = mesh["primitives"].as_array().into_iter().flatten().filter_map(|p| {
            let material = whole(p, "material").and_then(|m| materials.get(m)).copied().unwrap_or(plain);
            Some((scene.piece(p)?, material))
        });
        meshes.push(parts.collect::<Vec<_>>());
    }
    let shown = &scene.json["scenes"][whole(&scene.json, "scene").unwrap_or(0)]["nodes"];
    for n in shown.as_array().into_iter().flatten().filter_map(Value::as_u64) {
        scene.node(n as usize, &Frame::HERE, &meshes, 0, out);
    }
    if out.is_empty() {
        meshes.iter().flatten().for_each(|(piece, material)| out.add(piece, &Frame::HERE, *material));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::v3;
    use crate::stl::tests::read_with;

    fn sample(uri: &str) -> String {
        format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"children":[1,2],"scale":[2,2,2]}},{{"mesh":0}},{{"mesh":0,"translation":[0,0,3],"rotation":[0,0,0.70710678,0.70710678]}}],
            "materials":[{{"pbrMetallicRoughness":{{"baseColorFactor":[1,0,0,1]}}}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1,"material":0}}]}}],
            "buffers":[{{{uri}"byteLength":42}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":6}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}]}}"#
        )
    }

    fn check(data: &[u8]) {
        let m = read_with(read_scene, data).unwrap();
        assert_eq!((m.triangles.len(), m.unit, m.materials[m.used[0] as usize].color), (2, Some(1000.0), [255, 0, 0]));
        assert!(m.size.far(v3(8.0, 4.0, 6.0)) < 1e-5, "{:?}", m.size);
    }

    #[test]
    fn as_text_and_in_one_file() {
        let mut bytes: Vec<u8> = [0.0f32, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        bytes.extend([0, 0, 1, 0, 2, 0]);
        const ALL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let text: String = bytes
            .chunks(3)
            .flat_map(|c| {
                let n = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
                [18, 12, 6, 0].map(|s| ALL[(n >> s & 63) as usize] as char)
            })
            .collect();
        assert_eq!(letters(&text), bytes);
        check(sample(&format!(r#""uri":"data:application/octet-stream;base64,{text}","#)).as_bytes());
        let mut json = sample("").into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        bytes.extend([0, 0]);
        let mut file = b"glTF\x02\0\0\0\0\0\0\0".to_vec();
        file.extend((json.len() as u32).to_le_bytes());
        file.extend(b"JSON");
        file.extend(&json);
        file.extend((bytes.len() as u32).to_le_bytes());
        file.extend(b"BIN\0");
        file.extend(&bytes);
        check(&file);
        assert_eq!(read_with(read_scene, b"{}").err(), Some(Trouble::Empty));
        assert_eq!(read_with(read_scene, b"glTF").err(), Some(Trouble::Damaged));
        let packed = br#"{"extensionsRequired":["KHR_draco_mesh_compression"]}"#;
        assert_eq!(read_with(read_scene, packed).err(), Some(Trouble::Unsupported));
    }
}
