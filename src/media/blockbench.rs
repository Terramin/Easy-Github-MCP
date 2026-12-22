//! Blockbench-style modeling helpers: cubes with box or per-face UVs, per-face UV assignment,
//! symmetry, and detection of cube-shaped parts (which the Minecraft and bbmodel exporters use).

use std::collections::{HashMap, HashSet};

use image::Rgba;
use serde_json::{json, Value};

use crate::media::image_tools::{optional_bool, optional_color, optional_f64, optional_str, parse_color};
use crate::media::mesh::Mesh;
use crate::media::paths;
use crate::media::vecmath::{rotate_euler, Aabb, Vec3};

pub const DIRECTIONS: [&str; 6] = ["north", "south", "east", "west", "up", "down"];

pub fn direction_from_normal(normal: Vec3) -> &'static str {
    let absolute = [normal.x.abs(), normal.y.abs(), normal.z.abs()];
    if absolute[0] >= absolute[1] && absolute[0] >= absolute[2] {
        if normal.x >= 0.0 {
            "east"
        } else {
            "west"
        }
    } else if absolute[1] >= absolute[2] {
        if normal.y >= 0.0 {
            "up"
        } else {
            "down"
        }
    } else if normal.z >= 0.0 {
        "south"
    } else {
        "north"
    }
}

/// Raw (un-normalized) coordinates of a face, oriented so a texture read from outside is upright.
fn face_raw(point: Vec3, direction: &str) -> (f64, f64) {
    match direction {
        "north" => (-point.x, -point.y),
        "south" => (point.x, -point.y),
        "east" => (-point.z, -point.y),
        "west" => (point.z, -point.y),
        "up" => (point.x, point.z),
        _ => (point.x, -point.z),
    }
}

fn normalized(points: &[Vec3], direction: &str) -> Vec<(f64, f64)> {
    let raw: Vec<(f64, f64)> = points.iter().map(|point| face_raw(*point, direction)).collect();
    let min_u = raw.iter().map(|value| value.0).fold(f64::INFINITY, f64::min);
    let min_v = raw.iter().map(|value| value.1).fold(f64::INFINITY, f64::min);
    let span_u = (raw.iter().map(|value| value.0).fold(f64::NEG_INFINITY, f64::max) - min_u).max(1e-9);
    let span_v = (raw.iter().map(|value| value.1).fold(f64::NEG_INFINITY, f64::max) - min_v).max(1e-9);
    raw.into_iter().map(|(u, v)| ((u - min_u) / span_u, (v - min_v) / span_v)).collect()
}

#[derive(Clone, Copy, Debug)]
pub struct UvRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: i64,
    pub flip_u: bool,
    pub flip_v: bool,
}

impl UvRect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> UvRect {
        UvRect { x, y, width, height, rotation: 0, flip_u: false, flip_v: false }
    }

    pub fn from_json(value: &Value) -> Result<UvRect, String> {
        match value {
            Value::Array(items) if items.len() >= 4 => Ok(UvRect::new(
                items[0].as_f64().unwrap_or(0.0),
                items[1].as_f64().unwrap_or(0.0),
                items[2].as_f64().unwrap_or(1.0),
                items[3].as_f64().unwrap_or(1.0),
            )),
            Value::Object(map) => {
                let number = |key: &str, default: f64| map.get(key).and_then(Value::as_f64).unwrap_or(default);
                let x = number("x", number("u", 0.0));
                let y = number("y", number("v", 0.0));
                let width = map.get("width").and_then(Value::as_f64).or_else(|| map.get("w").and_then(Value::as_f64)).unwrap_or(1.0);
                let height = map.get("height").and_then(Value::as_f64).or_else(|| map.get("h").and_then(Value::as_f64)).unwrap_or(1.0);
                let mut rect = UvRect::new(x, y, width.max(1e-9), height.max(1e-9));
                rect.rotation = map.get("rotation").and_then(Value::as_i64).unwrap_or(0);
                rect.flip_u = map.get("flip_u").and_then(Value::as_bool).unwrap_or(false)
                    || map.get("mirror").and_then(Value::as_bool).unwrap_or(false);
                rect.flip_v = map.get("flip_v").and_then(Value::as_bool).unwrap_or(false);
                Ok(rect)
            }
            _ => Err("a UV rectangle is [x, y, width, height] or {x, y, width, height, rotation, flip_u, flip_v}".into()),
        }
    }

    /// Map a point inside the face (0..1) into texture space (0..1).
    pub fn map(&self, local: (f64, f64), texture: (u32, u32)) -> [f64; 2] {
        let mut u = local.0.clamp(0.0, 1.0);
        let mut v = local.1.clamp(0.0, 1.0);
        if self.flip_u {
            u = 1.0 - u;
        }
        if self.flip_v {
            v = 1.0 - v;
        }
        let (u, v) = match self.rotation.rem_euclid(360) {
            90 => (v, 1.0 - u),
            180 => (1.0 - u, 1.0 - v),
            270 => (1.0 - v, u),
            _ => (u, v),
        };
        [
            (self.x + u * self.width) / texture.0.max(1) as f64,
            (self.y + v * self.height) / texture.1.max(1) as f64,
        ]
    }
}

/// The classic Minecraft/Blockbench box UV net for a box of `size`.
pub fn box_uv_rects(size: Vec3, offset: (f64, f64)) -> HashMap<&'static str, UvRect> {
    let (w, h, d) = (size.x.max(0.0), size.y.max(0.0), size.z.max(0.0));
    let (ox, oy) = offset;
    HashMap::from([
        ("up", UvRect::new(ox + d, oy, w, d)),
        ("down", UvRect::new(ox + d + w, oy, w, d)),
        ("east", UvRect::new(ox, oy + d, d, h)),
        ("north", UvRect::new(ox + d, oy + d, w, h)),
        ("west", UvRect::new(ox + d + w, oy + d, d, h)),
        ("south", UvRect::new(ox + d + w + d, oy + d, w, h)),
    ])
}

pub fn texture_size(args: &Value, texture: Option<&str>) -> (u32, u32) {
    if let (Some(width), Some(height)) = (args.get("texture_width"), args.get("texture_height")) {
        if let (Some(width), Some(height)) = (width.as_u64(), height.as_u64()) {
            return (width.max(1) as u32, height.max(1) as u32);
        }
    }
    if let Some(texture) = texture {
        if let Ok((width, height)) = image::image_dimensions(texture) {
            if width > 0 && height > 0 {
                return (width, height);
            }
        }
    }
    (64, 64)
}

fn set_axis(point: &mut Vec3, axis: usize, value: f64) {
    match axis {
        0 => point.x = value,
        1 => point.y = value,
        _ => point.z = value,
    }
}

/// The six quads of a box, with outward winding and the cube primitive's vertex order.
pub const CUBE_FACES: [(&str, [u32; 4]); 6] = [
    ("north", [0, 3, 2, 1]),
    ("south", [4, 5, 6, 7]),
    ("down", [0, 1, 5, 4]),
    ("east", [1, 2, 6, 5]),
    ("up", [2, 3, 7, 6]),
    ("west", [3, 0, 4, 7]),
];

/// One face of a box: which texture rectangle it uses, and the material color/texture.
#[derive(Clone, Debug)]
pub struct FaceUv {
    pub rect: UvRect,
    pub texture: Option<String>,
    pub tint: [u8; 4],
}

impl FaceUv {
    pub fn new(rect: UvRect) -> FaceUv {
        FaceUv { rect, texture: None, tint: [255, 255, 255, 255] }
    }

    pub fn with_texture(mut self, texture: impl Into<String>) -> FaceUv {
        self.texture = Some(texture.into());
        self
    }

    pub fn with_tint(mut self, tint: [u8; 4]) -> FaceUv {
        self.tint = tint;
        self
    }
}

/// Append an axis-aligned box with per-face UVs. Returns how many faces were added.
pub fn add_box(
    mesh: &mut Mesh,
    low: Vec3,
    high: Vec3,
    faces: &HashMap<&'static str, FaceUv>,
    texture: (u32, u32),
) -> usize {
    let base = mesh.positions.len() as u32;
    let corners = [
        Vec3::new(low.x, low.y, low.z),
        Vec3::new(high.x, low.y, low.z),
        Vec3::new(high.x, high.y, low.z),
        Vec3::new(low.x, high.y, low.z),
        Vec3::new(low.x, low.y, high.z),
        Vec3::new(high.x, low.y, high.z),
        Vec3::new(high.x, high.y, high.z),
        Vec3::new(low.x, high.y, high.z),
    ];
    for corner in corners {
        mesh.add_vertex(corner);
    }
    let mut count = 0;
    for (direction, indices) in CUBE_FACES {
        let Some(spec) = faces.get(direction) else { continue };
        let points: Vec<Vec3> = indices.iter().map(|index| corners[*index as usize]).collect();
        let locals = normalized(&points, direction);
        let material = mesh.add_material_full(spec.tint, spec.texture.as_deref());
        let mut uv_indices = Vec::with_capacity(4);
        for local in locals {
            mesh.texcoords.push(spec.rect.map(local, texture));
            uv_indices.push((mesh.texcoords.len() - 1) as u32);
        }
        mesh.add_face_uv(indices.iter().map(|index| index + base).collect(), uv_indices, material);
        count += 1;
    }
    count
}

/// A Blockbench cube: from/to corners, pivot rotation, inflate, box or per-face UVs, a texture.
pub fn cube(args: &Value) -> Result<(Mesh, Value), String> {
    let a = args.get("from").map(|value| Vec3::from_json(value, Vec3::default())).unwrap_or_default();
    let b = args.get("to").map(|value| Vec3::from_json(value, Vec3::splat(1.0))).unwrap_or_else(|| Vec3::splat(1.0));
    let inflate = optional_f64(args, "inflate", 0.0);
    let low = a.min(b) - Vec3::splat(inflate);
    let high = a.max(b) + Vec3::splat(inflate);
    let size = high - low;
    let origin = args
        .get("origin")
        .or_else(|| args.get("pivot"))
        .map(|value| Vec3::from_json(value, (low + high) * 0.5))
        .unwrap_or_else(|| (low + high) * 0.5);
    let rotation = args.get("rotation").map(|value| Vec3::from_json(value, Vec3::default())).unwrap_or_default();
    let texture_path = match optional_str(args, "texture") {
        Some(texture) => Some(paths::resolve_with(texture, optional_str(args, "base"))?),
        None => None,
    };
    let texture_text = texture_path.as_ref().map(|path| path.to_string_lossy().to_string());
    let texture = texture_size(args, texture_path.as_deref().and_then(|path| path.to_str()));
    let color = optional_color(
        args,
        "color",
        if texture_path.is_some() { Rgba([255, 255, 255, 255]) } else { Rgba([200, 200, 200, 255]) },
    )?
    .0;
    let mirror = optional_bool(args, "mirror", false);
    let offset = args
        .get("uv_offset")
        .and_then(Value::as_array)
        .map(|items| (items.first().and_then(Value::as_f64).unwrap_or(0.0), items.get(1).and_then(Value::as_f64).unwrap_or(0.0)))
        .unwrap_or((0.0, 0.0));
    let box_uv = match args.get("box_uv") {
        Some(Value::Bool(true)) => Some(box_uv_rects(size, offset)),
        Some(Value::Object(map)) => {
            let offset = map
                .get("offset")
                .and_then(Value::as_array)
                .map(|items| (items.first().and_then(Value::as_f64).unwrap_or(0.0), items.get(1).and_then(Value::as_f64).unwrap_or(0.0)))
                .unwrap_or(offset);
            Some(box_uv_rects(size, offset))
        }
        _ => None,
    };
    let face_overrides: HashMap<String, UvRect> = match args.get("faces").and_then(Value::as_object) {
        Some(map) => {
            let mut parsed = HashMap::new();
            for (direction, value) in map {
                parsed.insert(direction.clone(), UvRect::from_json(value)?);
            }
            parsed
        }
        None => HashMap::new(),
    };
    let default_rect = UvRect::new(0.0, 0.0, texture.0 as f64, texture.1 as f64);
    let mut mesh = Mesh::with_color(color);
    let mut faces: HashMap<&'static str, FaceUv> = HashMap::new();
    for direction in DIRECTIONS {
        let mut rect = face_overrides
            .get(direction)
            .copied()
            .or_else(|| box_uv.as_ref().and_then(|rects| rects.get(direction).copied()))
            .unwrap_or(default_rect);
        if mirror {
            rect.flip_u = !rect.flip_u;
        }
        let mut spec = FaceUv::new(rect).with_tint(color);
        if let Some(texture) = &texture_text {
            spec = spec.with_texture(texture.clone());
        }
        faces.insert(direction, spec);
    }
    add_box(&mut mesh, low, high, &faces, texture);
    if rotation.length() > 1e-9 {
        for position in &mut mesh.positions {
            *position = rotate_euler(*position - origin, rotation) + origin;
        }
    }
    Ok((
        mesh,
        json!({
            "textureSize": [texture.0, texture.1],
            "boxUv": box_uv.is_some(),
            "from": [low.x, low.y, low.z],
            "to": [high.x, high.y, high.z],
            "origin": [origin.x, origin.y, origin.z],
        }),
    ))
}

/// Re-map UVs of selected faces onto a texture rectangle (Blockbench's per-face UV editing).
pub fn assign_face_uvs(mesh: &mut Mesh, args: &Value) -> Result<Value, String> {
    // Old texcoords are compacted first: an in-place edit otherwise keeps stale entries that
    // the faces no longer reference, and the file grows on every run.
    let removed = mesh.compact_texcoords();
    let directions: Vec<String> = args
        .get("directions")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_else(|| vec!["all".to_string()]);
    let only_material = args.get("material").and_then(|value| match value {
        Value::String(name) => Some(name.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    });
    let texture_path = match optional_str(args, "texture") {
        Some(texture) => Some(paths::resolve_with(texture, optional_str(args, "base"))?),
        None => None,
    };
    let texture = texture_size(args, texture_path.as_deref().and_then(|path| path.to_str()));
    let default_rect = args.get("uv").or_else(|| args.get("rect")).map(UvRect::from_json).transpose()?;
    let mut per_face: HashMap<String, UvRect> = HashMap::new();
    if let Some(map) = args.get("faces").and_then(Value::as_object) {
        for (direction, value) in map {
            per_face.insert(direction.clone(), UvRect::from_json(value)?);
        }
    }
    if default_rect.is_none() && per_face.is_empty() {
        return Err("give a uv rectangle (or a faces object)".into());
    }
    let tint = args.get("tint").map(parse_color).transpose()?.map(|color| color.0);
    let texture_material = texture_path.as_ref().map(|path| {
        mesh.add_material_full(tint.unwrap_or([255, 255, 255, 255]), Some(path.to_string_lossy().as_ref()))
    });
    let mut updates: Vec<(usize, Vec<[f64; 2]>)> = Vec::new();
    for (face_index, face) in mesh.faces.iter().enumerate() {
        if face.indices.len() < 3 {
            continue;
        }
        if let Some(only) = &only_material {
            let named = mesh.materials.get(face.material).is_some_and(|material| &material.name == only);
            if !named && only.parse::<usize>().ok() != Some(face.material) {
                continue;
            }
        }
        let a = mesh.positions[face.indices[0] as usize];
        let b = mesh.positions[face.indices[1] as usize];
        let c = mesh.positions[face.indices[2] as usize];
        let direction = direction_from_normal((b - a).cross(c - a));
        if !directions.iter().any(|wanted| wanted == "all" || wanted == direction) {
            continue;
        }
        let rect = per_face.get(direction).copied().or(default_rect).ok_or_else(|| {
            format!("no uv rectangle for the {direction} face - pass uv or faces.{direction}")
        })?;
        let points: Vec<Vec3> = face.indices.iter().map(|index| mesh.positions[*index as usize]).collect();
        let locals = normalized(&points, direction);
        updates.push((face_index, locals.into_iter().map(|local| rect.map(local, texture)).collect()));
    }
    if updates.is_empty() {
        return Err("no face matched those directions".into());
    }
    let count = updates.len();
    for (face_index, uvs) in updates {
        let mut indices = Vec::with_capacity(uvs.len());
        for uv in uvs {
            mesh.texcoords.push(uv);
            indices.push((mesh.texcoords.len() - 1) as u32);
        }
        mesh.faces[face_index].texcoords = Some(indices);
        if let Some(material) = texture_material {
            mesh.faces[face_index].material = material;
        }
    }
    let compacted = mesh.compact_texcoords();
    Ok(json!({ "faces": count, "textureSize": [texture.0, texture.1], "texcoordsRemoved": removed + compacted }))
}

/// Duplicate the mesh mirrored across an axis and merge both halves.
pub fn symmetry(mesh: &mut Mesh, axis: &str, center: Option<f64>, mirror_uv: bool, weld: bool) -> Result<Value, String> {
    let axis_index = match axis {
        "x" => 0,
        "y" => 1,
        "z" => 2,
        other => return Err(format!("axis must be x, y or z, not '{other}'")),
    };
    let center = center.unwrap_or_else(|| mesh.bounds().center().axis(axis_index));
    let mut copy = mesh.clone();
    for position in &mut copy.positions {
        let value = position.axis(axis_index);
        set_axis(position, axis_index, 2.0 * center - value);
    }
    copy.flip_normals();
    if mirror_uv {
        for uv in &mut copy.texcoords {
            if axis_index == 1 {
                uv[1] = 1.0 - uv[1];
            } else {
                uv[0] = 1.0 - uv[0];
            }
        }
    }
    mesh.merge(&copy);
    if weld {
        // The same capped tolerance every automatic weld uses.
        mesh.weld(crate::media::mesh_io::weld_tolerance(mesh));
    }
    Ok(json!({ "copies": 2, "axis": axis, "center": center, "vertices": mesh.positions.len(), "faces": mesh.faces.len() }))
}

// ---------------------------------------------------------------------------------------------
// Materials
// ---------------------------------------------------------------------------------------------

fn rename_pairs(map: &Value) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    match map {
        Value::Object(entries) => {
            // A single rename may be written as {from, to}; anything else is {old: new}.
            if entries.contains_key("from") || entries.contains_key("to") {
                let from = entries.get("from").and_then(Value::as_str).ok_or("'from' must be a material name")?;
                let to = entries.get("to").and_then(Value::as_str).ok_or("'to' must be a material name")?;
                pairs.push((from.to_string(), to.to_string()));
            } else {
                for (from, to) in entries {
                    let to = to.as_str().ok_or_else(|| format!("the new name for '{from}' must be a string"))?;
                    pairs.push((from.clone(), to.to_string()));
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                let from = item.get("from").and_then(Value::as_str).ok_or("each rename needs 'from'")?;
                let to = item.get("to").and_then(Value::as_str).ok_or("each rename needs 'to'")?;
                pairs.push((from.to_string(), to.to_string()));
            }
        }
        _ => return Err("renames must be an object {old: new}, an array of {from, to}, or {from, to}".into()),
    }
    Ok(pairs)
}

fn unique_name(used: &HashSet<String>, name: &str) -> String {
    if !used.contains(name) {
        return name.to_string();
    }
    let mut suffix = 2;
    loop {
        let candidate = format!("{name}_{suffix}");
        if !used.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

/// Rename materials from an object {old: new}, an array of {from, to}, or a single {from, to}.
/// Names stay unique: a rename onto a taken name gets a numeric suffix. Returns the applied
/// renames as (old, new) pairs.
pub fn rename_materials(mesh: &mut Mesh, map: &Value) -> Result<Vec<(String, String)>, String> {
    let mut renames: HashMap<String, String> = HashMap::new();
    for (from, to) in rename_pairs(map)? {
        renames.insert(from, to);
    }
    let before: Vec<String> = mesh.materials.iter().map(|material| material.name.clone()).collect();
    // All renames apply at once: a -> b and b -> c swap rather than chain.
    let desired: Vec<String> = before
        .iter()
        .map(|name| renames.get(name).cloned().unwrap_or_else(|| name.clone()))
        .collect();
    let mut used: HashSet<String> = HashSet::new();
    let mut final_names: Vec<Option<String>> = vec![None; desired.len()];
    // Materials that keep their name claim it first, so a rename never steals it.
    for (index, name) in desired.iter().enumerate() {
        if renames.contains_key(&before[index]) {
            continue;
        }
        let unique = unique_name(&used, name);
        used.insert(unique.clone());
        final_names[index] = Some(unique);
    }
    for (index, name) in desired.iter().enumerate() {
        if final_names[index].is_some() {
            continue;
        }
        let unique = unique_name(&used, name);
        used.insert(unique.clone());
        final_names[index] = Some(unique);
    }
    let mut applied = Vec::new();
    for (index, material) in mesh.materials.iter_mut().enumerate() {
        let name = final_names[index].take().unwrap_or_else(|| desired[index].clone());
        if name != before[index] {
            applied.push((before[index].clone(), name.clone()));
        }
        material.name = name;
    }
    Ok(applied)
}

struct TextureAssignment {
    material: String,
    texture: String,
    tint: Option<[u8; 4]>,
}

fn texture_assignments(list: &Value) -> Result<Vec<TextureAssignment>, String> {
    let mut assignments = Vec::new();
    match list {
        Value::Object(entries) => {
            for (material, texture) in entries {
                let texture = texture.as_str().ok_or_else(|| format!("the texture for '{material}' must be a path"))?;
                assignments.push(TextureAssignment { material: material.clone(), texture: texture.to_string(), tint: None });
            }
        }
        Value::Array(items) => {
            for item in items {
                let material = item
                    .get("material")
                    .and_then(|value| value.as_str().map(str::to_string).or_else(|| value.as_u64().map(|index| index.to_string())))
                    .ok_or("each assignment needs a material (name, index or '*')")?;
                let texture = item.get("texture").and_then(Value::as_str).ok_or("each assignment needs a texture")?;
                let tint = item.get("tint").map(parse_color).transpose()?.map(|color| color.0);
                assignments.push(TextureAssignment { material, texture: texture.to_string(), tint });
            }
        }
        _ => return Err("textures must be an object {material: texture} or an array of {material, texture, tint?}".into()),
    }
    Ok(assignments)
}

/// Assign textures in a batch: {material: texture} or [{material, texture, tint?}]. The material
/// may be a name, an index or "*" for every material; paths go through the workspace policy
/// (relative to `base` when the call sets one). Returns one note per assignment (including ones
/// that matched nothing).
pub fn assign_textures(mesh: &mut Mesh, list: &Value, base: Option<&str>) -> Result<Vec<String>, String> {
    let assignments = texture_assignments(list)?;
    let mut notes = Vec::new();
    for assignment in assignments {
        let path = paths::resolve_with(&assignment.texture, base)?;
        let targets: Vec<usize> = if assignment.material == "*" {
            (0..mesh.materials.len()).collect()
        } else {
            let mut matched: Vec<usize> = mesh
                .materials
                .iter()
                .enumerate()
                .filter(|(_, material)| material.name == assignment.material)
                .map(|(index, _)| index)
                .collect();
            if matched.is_empty() {
                if let Ok(index) = assignment.material.parse::<usize>() {
                    if index < mesh.materials.len() {
                        matched.push(index);
                    }
                }
            }
            matched
        };
        if targets.is_empty() {
            notes.push(format!("no material matched '{}'", assignment.material));
            continue;
        }
        let texture = path.to_string_lossy().to_string();
        for index in &targets {
            mesh.materials[*index].texture = Some(texture.clone());
            if let Some(tint) = assignment.tint {
                mesh.materials[*index].color = tint;
            }
        }
        notes.push(format!("{} -> {} ({} material(s))", assignment.material, path.display(), targets.len()));
    }
    Ok(notes)
}

/// Merge materials sharing a name (`by` = "name") or a texture (`by` = "texture"; untextured
/// materials stay separate), remapping every face. Reports what was merged.
pub fn merge_materials(mesh: &mut Mesh, by: &str) -> Result<Value, String> {
    let by_texture = match by {
        "name" => false,
        "texture" => true,
        other => return Err(format!("unknown merge key '{other}' (use name or texture)")),
    };
    let before = mesh.materials.len();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for index in 0..mesh.materials.len() {
        let material = &mesh.materials[index];
        let key = if by_texture {
            match &material.texture {
                Some(texture) => format!("texture:{texture}"),
                // Nothing shared: each untextured material is its own group.
                None => format!("material:{index}"),
            }
        } else {
            format!("name:{}", material.name)
        };
        groups.entry(key).or_default().push(index);
    }
    let mut remap: Vec<usize> = (0..mesh.materials.len()).collect();
    let mut merged_groups = 0;
    for members in groups.values() {
        if members.len() < 2 {
            continue;
        }
        merged_groups += 1;
        for member in &members[1..] {
            remap[*member] = members[0];
        }
    }
    for face in &mut mesh.faces {
        if let Some(target) = remap.get(face.material) {
            face.material = *target;
        }
    }
    // Drop the merged-away materials and renumber the kept ones.
    let mut new_index = vec![usize::MAX; mesh.materials.len()];
    let mut materials = Vec::new();
    for index in 0..mesh.materials.len() {
        if remap[index] == index {
            new_index[index] = materials.len();
            materials.push(mesh.materials[index].clone());
        }
    }
    for index in 0..mesh.materials.len() {
        if remap[index] != index {
            new_index[index] = new_index[remap[index]];
        }
    }
    for face in &mut mesh.faces {
        face.material = new_index.get(face.material).copied().unwrap_or(0);
    }
    mesh.materials = materials;
    Ok(json!({
        "by": by,
        "merged": before - mesh.materials.len(),
        "groups": merged_groups,
        "materials": mesh.materials.len(),
        "faces": mesh.faces.len(),
    }))
}

/// One cube-shaped part found in a mesh.
pub struct DetectedBox {
    pub bounds: Aabb,
    /// (face index, direction) for the six sides.
    pub faces: Vec<(usize, &'static str)>,
}

/// Group faces into connected components and keep those that form an axis-aligned box with one
/// full face per side. This is how a merged model becomes a list of Blockbench/Minecraft cubes.
pub fn detect_boxes(mesh: &Mesh) -> Vec<DetectedBox> {
    let mut vertex_faces: HashMap<u32, Vec<usize>> = HashMap::new();
    for (face_index, face) in mesh.faces.iter().enumerate() {
        for index in &face.indices {
            vertex_faces.entry(*index).or_default().push(face_index);
        }
    }
    let mut visited = vec![false; mesh.faces.len()];
    let mut boxes = Vec::new();
    for start in 0..mesh.faces.len() {
        if visited[start] {
            continue;
        }
        let mut component = Vec::new();
        let mut queue = std::collections::VecDeque::from([start]);
        visited[start] = true;
        while let Some(face) = queue.pop_front() {
            component.push(face);
            for index in &mesh.faces[face].indices {
                for neighbor in vertex_faces.get(index).into_iter().flatten() {
                    if !visited[*neighbor] {
                        visited[*neighbor] = true;
                        queue.push_back(*neighbor);
                    }
                }
            }
        }
        if let Some(detected) = box_from_component(mesh, &component) {
            boxes.push(detected);
        }
    }
    boxes
}

fn box_from_component(mesh: &Mesh, component: &[usize]) -> Option<DetectedBox> {
    if component.len() != 6 {
        return None;
    }
    let points = Aabb::from_points(component.iter().flat_map(|face| mesh.faces[*face].indices.iter().map(|index| mesh.positions[*index as usize])));
    if points.is_empty() {
        return None;
    }
    let size = points.size();
    if size.x <= 1e-9 || size.y <= 1e-9 || size.z <= 1e-9 {
        return None;
    }
    let mut seen_directions = std::collections::HashSet::new();
    let mut faces = Vec::new();
    for face_index in component {
        let face = &mesh.faces[*face_index];
        if face.indices.len() != 4 {
            return None;
        }
        let a = mesh.positions[face.indices[0] as usize];
        let b = mesh.positions[face.indices[1] as usize];
        let c = mesh.positions[face.indices[2] as usize];
        let direction = direction_from_normal((b - a).cross(c - a));
        let axis = match direction {
            "east" | "west" => 0,
            "up" | "down" => 1,
            _ => 2,
        };
        let plane = match direction {
            "east" | "up" | "south" => points.max.axis(axis),
            _ => points.min.axis(axis),
        };
        for index in &face.indices {
            let position = mesh.positions[*index as usize];
            if (position.axis(axis) - plane).abs() > 1e-6 {
                return None;
            }
        }
        // The face must span the whole side.
        for other in 0..3 {
            if other == axis {
                continue;
            }
            let min = face.indices.iter().map(|index| mesh.positions[*index as usize].axis(other)).fold(f64::INFINITY, f64::min);
            let max = face.indices.iter().map(|index| mesh.positions[*index as usize].axis(other)).fold(f64::NEG_INFINITY, f64::max);
            if (min - points.min.axis(other)).abs() > 1e-6 || (max - points.max.axis(other)).abs() > 1e-6 {
                return None;
            }
        }
        if !seen_directions.insert(direction) {
            return None;
        }
        faces.push((*face_index, direction));
    }
    if seen_directions.len() != 6 {
        return None;
    }
    Some(DetectedBox { bounds: points, faces })
}

/// The UV area a face covers, in texture pixels, as [x1, y1, x2, y2].
pub fn face_uv_pixels(mesh: &Mesh, face_index: usize, texture: (u32, u32)) -> Option<[f64; 4]> {
    let face = mesh.faces.get(face_index)?;
    let uvs = face.texcoords.as_ref()?;
    let mut min_u = f64::INFINITY;
    let mut min_v = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for index in uvs {
        if let Some(uv) = mesh.texcoords.get(*index as usize) {
            min_u = min_u.min(uv[0]);
            min_v = min_v.min(uv[1]);
            max_u = max_u.max(uv[0]);
            max_v = max_v.max(uv[1]);
        }
    }
    if !min_u.is_finite() {
        return None;
    }
    Some([
        (min_u * texture.0 as f64).round(),
        (min_v * texture.1 as f64).round(),
        (max_u * texture.0 as f64).round(),
        (max_v * texture.1 as f64).round(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_has_uvs_on_every_face() {
        let (mesh, info) = cube(&json!({ "from": [0, 0, 0], "to": [2, 3, 4], "box_uv": true, "texture_width": 64, "texture_height": 64 })).unwrap();
        assert_eq!(mesh.faces.len(), 6);
        assert_eq!(mesh.texcoords.len(), 24);
        assert!(mesh.faces.iter().all(|face| face.texcoords.as_ref().map(Vec::len) == Some(4)));
        assert_eq!(info["textureSize"], json!([64, 64]));
        let boxes = detect_boxes(&mesh);
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0].faces.len(), 6);
    }

    #[test]
    fn box_uv_layout_is_the_classic_net() {
        let rects = box_uv_rects(Vec3::new(2.0, 3.0, 4.0), (0.0, 0.0));
        assert_eq!((rects["up"].x, rects["up"].y, rects["up"].width, rects["up"].height), (4.0, 0.0, 2.0, 4.0));
        assert_eq!((rects["north"].x, rects["north"].y), (4.0, 4.0));
        assert_eq!(rects["south"].x, 10.0);
    }

    #[test]
    fn symmetry_doubles_the_mesh() {
        let (mut mesh, _) = cube(&json!({ "from": [0, 0, 0], "to": [1, 1, 1] })).unwrap();
        symmetry(&mut mesh, "x", Some(0.5), true, true).unwrap();
        assert_eq!(mesh.faces.len(), 12);
        let bounds = mesh.bounds();
        assert!((bounds.min.x - 0.0).abs() < 1e-9);
        assert!((bounds.max.x - 1.0).abs() < 1e-9);
        assert!(symmetry(&mut mesh, "w", None, false, false).is_err());
    }

    #[test]
    fn symmetry_welds_with_a_capped_tolerance() {
        // A one-unit cube a billion units from the origin: an uncapped tolerance
        // (extent * 1e-6 = 1000) would collapse it, the capped one keeps every distinct
        // vertex.
        let (mut mesh, _) = cube(&json!({ "from": [0, 0, 0], "to": [1, 1, 1] })).unwrap();
        for position in &mut mesh.positions {
            *position = *position + Vec3::splat(1e9);
        }
        symmetry(&mut mesh, "x", Some(1e9 + 1.0), false, true).unwrap();
        // 16 corners, 4 shared on the mirror plane.
        assert_eq!(mesh.positions.len(), 12);
    }

    #[test]
    fn assign_uv_remaps_a_direction() {
        let (mut mesh, _) = cube(&json!({ "from": [0, 0, 0], "to": [1, 1, 1] })).unwrap();
        let result = assign_face_uvs(&mut mesh, &json!({ "directions": ["north"], "uv": [0, 0, 8, 8], "texture_width": 16, "texture_height": 16 })).unwrap();
        assert_eq!(result["faces"], 1);
        let north = mesh
            .faces
            .iter()
            .find(|face| {
                let a = mesh.positions[face.indices[0] as usize];
                let b = mesh.positions[face.indices[1] as usize];
                let c = mesh.positions[face.indices[2] as usize];
                direction_from_normal((b - a).cross(c - a)) == "north"
            })
            .unwrap();
        for index in north.texcoords.as_ref().unwrap() {
            let uv = mesh.texcoords[*index as usize];
            assert!(uv[0] <= 0.51 && uv[1] <= 0.51, "{uv:?}");
        }
    }

    #[test]
    fn rename_materials_keeps_names_unique() {
        let mut mesh = crate::media::mesh::cube(Vec3::splat(1.0), [10, 20, 30, 255]);
        mesh.materials[0].name = "body".into();
        let pane = mesh.add_material_named("pane", [1, 2, 3, 255], None);
        mesh.faces[0].material = pane;
        // Renaming onto a taken name suffixes the renamed one, never the kept one.
        let applied = rename_materials(&mut mesh, &json!({ "body": "pane" })).unwrap();
        assert_eq!(applied, vec![("body".to_string(), "pane_2".to_string())]);
        assert!(mesh.materials.iter().any(|material| material.name == "pane"));
        assert!(mesh.materials.iter().any(|material| material.name == "pane_2"));
        // Array form, then the single from/to form.
        rename_materials(&mut mesh, &json!([{ "from": "pane_2", "to": "skin" }])).unwrap();
        assert!(mesh.materials.iter().any(|material| material.name == "skin"));
        rename_materials(&mut mesh, &json!({ "from": "skin", "to": "body" })).unwrap();
        assert!(mesh.materials.iter().any(|material| material.name == "body"));
        assert!(rename_materials(&mut mesh, &json!(42)).is_err());
    }

    #[test]
    fn assign_textures_batches_and_tints() {
        let (mut mesh, _) = cube(&json!({ "from": [0, 0, 0], "to": [1, 1, 1] })).unwrap();
        mesh.materials[0].name = "body".into();
        let pane = mesh.add_material_named("pane", [9, 9, 9, 255], None);
        mesh.faces[0].material = pane;
        let notes = assign_textures(&mut mesh, &json!({ "body": "textures/body.png", "pane": "textures/pane.png" }), None).unwrap();
        assert_eq!(notes.len(), 2);
        let texture_of = |mesh: &Mesh, name: &str| {
            mesh.materials
                .iter()
                .find(|material| material.name == name)
                .and_then(|material| material.texture.clone())
                .map(|texture| texture.replace('\\', "/"))
                .unwrap_or_default()
        };
        assert!(texture_of(&mesh, "body").ends_with("textures/body.png"));
        assert!(texture_of(&mesh, "pane").ends_with("textures/pane.png"));
        // Array form with a wildcard and a tint.
        let notes = assign_textures(&mut mesh, &json!([{ "material": "*", "texture": "textures/all.png", "tint": "#ff0000" }]), None).unwrap();
        assert_eq!(notes.len(), 1);
        assert!(mesh.materials.iter().all(|material| material.color == [255, 0, 0, 255]));
        assert!(mesh.materials.iter().all(|material| material.texture.as_ref().is_some_and(|texture| texture.replace('\\', "/").ends_with("textures/all.png"))));
        // An index selector works, a miss is reported instead of failing.
        let notes = assign_textures(&mut mesh, &json!([{ "material": 0, "texture": "textures/zero.png" }, { "material": "missing", "texture": "x.png" }]), None).unwrap();
        assert!(texture_of(&mesh, "body").ends_with("textures/zero.png"));
        assert!(notes[1].contains("no material"), "{notes:?}");
    }

    #[test]
    fn merge_materials_remaps_faces() {
        let mut mesh = crate::media::mesh::cube(Vec3::splat(1.0), [1, 2, 3, 255]);
        mesh.materials[0].name = "wood".into();
        let second = mesh.add_material_named("wood_2", [4, 5, 6, 255], None);
        mesh.materials[second].name = "wood".into(); // same name, different look
        let stone = mesh.add_material_named("stone", [7, 8, 9, 255], None);
        mesh.faces[0].material = second;
        mesh.faces[1].material = stone;
        let report = merge_materials(&mut mesh, "name").unwrap();
        assert_eq!(report["merged"], 1);
        assert_eq!(report["groups"], 1);
        assert_eq!(mesh.materials.len(), 2);
        assert_eq!(mesh.faces[0].material, 0);
        assert!(mesh.faces.iter().all(|face| face.material < mesh.materials.len()));

        // By texture: same texture merges, untextured materials stay apart.
        let mut mesh = crate::media::mesh::cube(Vec3::splat(1.0), [1, 2, 3, 255]);
        mesh.materials[0].texture = Some("a.png".into());
        let same = mesh.add_material_named("copy", [4, 5, 6, 255], Some("a.png"));
        let other = mesh.add_material_named("other", [7, 8, 9, 255], Some("b.png"));
        mesh.faces[0].material = same;
        mesh.faces[1].material = other;
        let report = merge_materials(&mut mesh, "texture").unwrap();
        assert_eq!(report["merged"], 1);
        assert_eq!(mesh.materials.len(), 2);
        assert!(mesh.faces.iter().all(|face| face.material < mesh.materials.len()));
        assert!(merge_materials(&mut mesh, "color").is_err());
    }
}
