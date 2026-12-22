//! Import and export of Blockbench-adjacent model formats: Minecraft Java models, Bedrock
//! geometry and `.bbmodel` projects. Everything works on cube-shaped parts, which is what those
//! formats can express; a mesh made of merged cubes is decomposed by `blockbench::detect_boxes`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::media::blockbench::{self, box_uv_rects, face_uv_pixels, FaceUv, UvRect, DIRECTIONS};
use crate::media::mesh::Mesh;
use crate::media::vecmath::{rotate_euler, Vec3};

#[derive(Clone, Debug)]
pub struct ImportedModel {
    pub mesh: Mesh,
    pub kind: String,
    pub textures: Vec<PathBuf>,
    pub notes: Vec<String>,
}

fn vec3(value: Option<&Value>, default: Vec3) -> Vec3 {
    value.map(|value| Vec3::from_json(value, default)).unwrap_or(default)
}

fn face_size(size: Vec3, direction: &str) -> (f64, f64) {
    match direction {
        "north" | "south" => (size.x, size.y),
        "east" | "west" => (size.z, size.y),
        _ => (size.x, size.z),
    }
}

/// A UV entry is either [x1, y1, x2, y2], [u, v] (top-left, sized like the face) or an object.
fn rect_from_uv(value: Option<&Value>, size: (f64, f64)) -> Option<UvRect> {
    let value = value?;
    match value {
        Value::Array(items) if items.len() >= 4 => {
            let x1 = items[0].as_f64().unwrap_or(0.0);
            let y1 = items[1].as_f64().unwrap_or(0.0);
            let x2 = items[2].as_f64().unwrap_or(x1);
            let y2 = items[3].as_f64().unwrap_or(y1);
            let mut rect = UvRect::new(x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs());
            rect.flip_u = x2 < x1;
            rect.flip_v = y2 < y1;
            Some(rect)
        }
        Value::Array(items) if items.len() == 2 => Some(UvRect::new(
            items[0].as_f64().unwrap_or(0.0),
            items[1].as_f64().unwrap_or(0.0),
            size.0,
            size.1,
        )),
        Value::Object(_) => UvRect::from_json(value).ok(),
        _ => None,
    }
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    crate::media::paths::ensure_parent(path)?;
    let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    std::fs::write(path, text + "\n").map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn texture_dimensions(paths: &HashSet<String>) -> (u32, u32) {
    for path in paths {
        if let Ok((width, height)) = image::image_dimensions(path) {
            if width > 0 && height > 0 {
                return (width, height);
            }
        }
    }
    (16, 16)
}

// ---------------------------------------------------------------------------------------------
// Model JSON metadata (pure helpers, usable by other modules)
// ---------------------------------------------------------------------------------------------

/// Remove `//` and `/* */` comments from JSON text, leaving string contents alone.
fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = chars.next() {
        if in_string {
            out.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                out.push(character);
            }
            '/' => match chars.peek() {
                Some('/') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                }
                Some('*') => {
                    chars.next();
                    let mut previous = '\0';
                    for next in chars.by_ref() {
                        if previous == '*' && next == '/' {
                            break;
                        }
                        previous = next;
                    }
                }
                _ => out.push(character),
            },
            _ => out.push(character),
        }
    }
    out
}

/// Read a Minecraft Java model json, allowing the `//` and `/* */` comments model files often
/// carry.
pub fn read_model_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
    serde_json::from_str(&strip_json_comments(&text)).map_err(|error| format!("{} is not valid JSON: {error}", path.display()))
}

/// The model's texture map, with a leading '#' (a reference to another entry) stripped.
pub fn model_textures(value: &Value) -> HashMap<String, String> {
    value
        .get("textures")
        .and_then(Value::as_object)
        .map(|textures| {
            textures
                .iter()
                .filter_map(|(key, value)| {
                    value
                        .as_str()
                        .map(|texture| (key.clone(), texture.strip_prefix('#').unwrap_or(texture).to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The model's `display` object (an empty object when it has none).
pub fn model_display(value: &Value) -> Value {
    match value.get("display").and_then(Value::as_object) {
        Some(display) => Value::Object(display.clone()),
        None => Value::Object(Map::new()),
    }
}

// ---------------------------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------------------------

pub fn import(path: &Path, texture_dir: &Path) -> Result<ImportedModel, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text).map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
    let directory = path.parent().unwrap_or(Path::new("."));
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    if extension == "bbmodel" {
        return import_bbmodel(&value, directory, texture_dir);
    }
    if value.get("minecraft:geometry").is_some() {
        return import_bedrock(&value, directory);
    }
    if value.get("elements").is_some() {
        return import_java(&value, directory);
    }
    Err(format!("{} does not look like a Minecraft model, Bedrock geometry or .bbmodel", path.display()))
}

fn import_java(value: &Value, directory: &Path) -> Result<ImportedModel, String> {
    let elements = value.get("elements").and_then(Value::as_array).ok_or("the model has no elements")?;
    let textures: Option<&Map<String, Value>> = value.get("textures").and_then(Value::as_object);
    let resolve_texture = |key: &str| -> Option<String> {
        let map = textures?;
        let mut key = key.trim_start_matches('#').to_string();
        for _ in 0..8 {
            let raw = map.get(&key)?.as_str()?;
            if let Some(next) = raw.strip_prefix('#') {
                key = next.to_string();
            } else {
                // A texture name inside the model file: it may not leave the model's
                // folder, and only a file that really exists is stored - a bare resource
                // location like "minecraft:block/stone" is not a local path.
                for candidate in [raw.to_string(), format!("{raw}.png")] {
                    if let Some(path) = crate::media::paths::reference(directory, &candidate) {
                        if path.is_file() {
                            return Some(path.to_string_lossy().to_string());
                        }
                    }
                }
                return None;
            }
        }
        None
    };
    let mut used_textures: HashSet<String> = HashSet::new();
    for element in elements {
        if let Some(faces) = element.get("faces").and_then(Value::as_object) {
            for direction in DIRECTIONS {
                if let Some(texture) = faces.get(direction).and_then(|entry| entry.get("texture")).and_then(Value::as_str).and_then(resolve_texture) {
                    used_textures.insert(texture);
                }
            }
        }
    }
    let texture = value
        .get("texture_size")
        .and_then(Value::as_array)
        .map(|items| {
            (
                items.first().and_then(Value::as_u64).unwrap_or(16).max(1) as u32,
                items.get(1).and_then(Value::as_u64).unwrap_or(16).max(1) as u32,
            )
        })
        .unwrap_or_else(|| texture_dimensions(&used_textures));
    let mut mesh = Mesh::new();
    mesh.materials.clear();
    for element in elements {
        let from = vec3(element.get("from"), Vec3::default());
        let to = vec3(element.get("to"), Vec3::splat(1.0));
        let inflate = element.get("inflate").and_then(Value::as_f64).unwrap_or(0.0);
        let low = from.min(to) - Vec3::splat(inflate);
        let high = from.max(to) + Vec3::splat(inflate);
        let size = high - low;
        let start = mesh.positions.len();
        let mut specs: HashMap<&'static str, FaceUv> = HashMap::new();
        if let Some(faces) = element.get("faces").and_then(Value::as_object) {
            for direction in DIRECTIONS {
                let Some(entry) = faces.get(direction) else { continue };
                let texture_path = entry.get("texture").and_then(Value::as_str).and_then(resolve_texture);
                let rect = rect_from_uv(entry.get("uv"), face_size(size, direction))
                    .unwrap_or_else(|| UvRect::new(0.0, 0.0, texture.0 as f64, texture.1 as f64));
                let mut spec = FaceUv::new(rect).with_tint(if texture_path.is_some() { [255, 255, 255, 255] } else { [200, 200, 200, 255] });
                if let Some(texture_path) = &texture_path {
                    spec = spec.with_texture(texture_path.clone());
                }
                specs.insert(direction, spec);
            }
        }
        if specs.is_empty() {
            let rect = UvRect::new(0.0, 0.0, 16.0, 16.0);
            for direction in DIRECTIONS {
                specs.insert(direction, FaceUv::new(rect));
            }
        }
        blockbench::add_box(&mut mesh, low, high, &specs, texture);
        if let Some(rotation) = element.get("rotation").and_then(Value::as_object) {
            let origin = vec3(rotation.get("origin"), Vec3::default());
            let angle = rotation.get("angle").and_then(Value::as_f64).unwrap_or(0.0);
            let euler = match rotation.get("axis").and_then(Value::as_str).unwrap_or("y") {
                "x" => Vec3::new(angle, 0.0, 0.0),
                "z" => Vec3::new(0.0, 0.0, angle),
                _ => Vec3::new(0.0, angle, 0.0),
            };
            for position in &mut mesh.positions[start..] {
                *position = rotate_euler(*position - origin, euler) + origin;
            }
        }
    }
    if mesh.faces.is_empty() {
        return Err("the model has no usable elements".into());
    }
    Ok(ImportedModel {
        mesh,
        kind: "minecraft_java".into(),
        textures: used_textures.into_iter().map(PathBuf::from).collect(),
        notes: Vec::new(),
    })
}

fn import_bedrock(value: &Value, directory: &Path) -> Result<ImportedModel, String> {
    let geometry = value
        .get("minecraft:geometry")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or("no minecraft:geometry entry")?;
    let description = geometry.get("description").cloned().unwrap_or(Value::Null);
    let texture = (
        description.get("texture_width").and_then(Value::as_u64).unwrap_or(64).max(1) as u32,
        description.get("texture_height").and_then(Value::as_u64).unwrap_or(64).max(1) as u32,
    );
    let bones = geometry.get("bones").and_then(Value::as_array).ok_or("the geometry has no bones")?;
    let bone_map: HashMap<String, &Value> = bones
        .iter()
        .filter_map(|bone| bone.get("name").and_then(Value::as_str).map(|name| (name.to_string(), bone)))
        .collect();
    let mut mesh = Mesh::new();
    mesh.materials.clear();
    for bone in bones {
        let bone_name = bone.get("name").and_then(Value::as_str).unwrap_or("bone");
        for cube in bone.get("cubes").and_then(Value::as_array).into_iter().flatten() {
            let origin = vec3(cube.get("origin"), Vec3::default());
            let size = vec3(cube.get("size"), Vec3::splat(1.0));
            let inflate = cube.get("inflate").and_then(Value::as_f64).unwrap_or(0.0);
            let low = origin - Vec3::splat(inflate);
            let high = origin + size + Vec3::splat(inflate);
            let uv_offset = cube
                .get("uv")
                .and_then(Value::as_array)
                .map(|items| (items.first().and_then(Value::as_f64).unwrap_or(0.0), items.get(1).and_then(Value::as_f64).unwrap_or(0.0)))
                .unwrap_or((0.0, 0.0));
            let box_rects = box_uv_rects(size, uv_offset);
            let mirror = cube.get("mirror").and_then(Value::as_bool).unwrap_or(false);
            let mut specs: HashMap<&'static str, FaceUv> = HashMap::new();
            let faces = cube.get("faces").and_then(Value::as_object);
            for direction in DIRECTIONS {
                let mut rect = match faces.and_then(|faces| faces.get(direction)) {
                    Some(face) => {
                        let uv = face.get("uv").and_then(Value::as_array);
                        let uv_size = face.get("uv_size").and_then(Value::as_array);
                        if let (Some(uv), Some(uv_size)) = (uv, uv_size) {
                            UvRect::new(
                                uv.first().and_then(Value::as_f64).unwrap_or(0.0),
                                uv.get(1).and_then(Value::as_f64).unwrap_or(0.0),
                                uv_size.first().and_then(Value::as_f64).unwrap_or(1.0),
                                uv_size.get(1).and_then(Value::as_f64).unwrap_or(1.0),
                            )
                        } else {
                            box_rects.get(direction).copied().unwrap_or(UvRect::new(0.0, 0.0, texture.0 as f64, texture.1 as f64))
                        }
                    }
                    None => box_rects.get(direction).copied().unwrap_or(UvRect::new(0.0, 0.0, texture.0 as f64, texture.1 as f64)),
                };
                if mirror {
                    rect.flip_u = !rect.flip_u;
                }
                specs.insert(direction, FaceUv::new(rect).with_tint([255, 255, 255, 255]));
            }
            let start = mesh.positions.len();
            blockbench::add_box(&mut mesh, low, high, &specs, texture);
            if let Some(rotation) = cube.get("rotation") {
                let rotation = Vec3::from_json(rotation, Vec3::default());
                let pivot = vec3(cube.get("pivot"), origin + size * 0.5);
                for position in &mut mesh.positions[start..] {
                    *position = rotate_euler(*position - pivot, rotation) + pivot;
                }
            }
            apply_bone_chain(&mut mesh.positions[start..], bone_name, &bone_map);
        }
    }
    if mesh.faces.is_empty() {
        return Err("the geometry has no cubes".into());
    }
    Ok(ImportedModel {
        mesh,
        kind: "minecraft_bedrock".into(),
        textures: Vec::new(),
        notes: vec![format!("texture size {}x{}, from {}", texture.0, texture.1, directory.display())],
    })
}

fn apply_bone_chain(positions: &mut [Vec3], bone_name: &str, bones: &HashMap<String, &Value>) {
    let mut current = Some(bone_name.to_string());
    let mut guard = 0;
    while let Some(name) = current {
        guard += 1;
        if guard > 64 {
            break;
        }
        let Some(bone) = bones.get(&name) else { break };
        let pivot = vec3(bone.get("pivot"), Vec3::default());
        let rotation = vec3(bone.get("rotation"), Vec3::default());
        if rotation.length() > 1e-9 {
            for position in positions.iter_mut() {
                *position = rotate_euler(*position - pivot, rotation) + pivot;
            }
        }
        current = bone.get("parent").and_then(Value::as_str).map(str::to_string);
    }
}

fn import_bbmodel(value: &Value, directory: &Path, texture_dir: &Path) -> Result<ImportedModel, String> {
    let resolution = value.get("resolution").cloned().unwrap_or(Value::Null);
    let mut texture = (
        resolution.get("width").and_then(Value::as_u64).unwrap_or(16).max(1) as u32,
        resolution.get("height").and_then(Value::as_u64).unwrap_or(16).max(1) as u32,
    );
    let mut texture_paths: HashMap<String, String> = HashMap::new();
    let mut written: Vec<PathBuf> = Vec::new();
    // Embedded textures are only written after the whole import succeeded.
    let mut pending: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut reserved: HashSet<PathBuf> = HashSet::new();
    if let Some(textures) = value.get("textures").and_then(Value::as_array) {
        for (index, entry) in textures.iter().enumerate() {
            let id = entry
                .get("id")
                .and_then(|id| id.as_str().map(str::to_string).or_else(|| id.as_u64().map(|id| id.to_string())))
                .unwrap_or_else(|| index.to_string());
            let name = entry
                .get("path")
                .or_else(|| entry.get("name"))
                .and_then(Value::as_str)
                // A name from the file is not a path: keep its last component, so it cannot
                // climb out of the texture folder.
                .and_then(|name| Path::new(name).file_name())
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("texture_{index}.png"));
            let source = entry.get("source").and_then(Value::as_str).unwrap_or("");
            if let Some(rest) = source.strip_prefix("data:image/") {
                let payload = rest.split(',').nth(1).ok_or("malformed image data URI")?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(payload)
                    .map_err(|error| format!("could not decode embedded texture: {error}"))?;
                // Force an image extension: a name like "config.json" must never replace a
                // real file, and a unique name means nothing is overwritten either.
                let mut name = name;
                let extension = Path::new(&name).extension().and_then(|value| value.to_str()).map(|value| value.to_ascii_lowercase());
                if !matches!(extension.as_deref(), Some("png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp")) {
                    name = format!("{}.png", Path::new(&name).file_stem().and_then(|stem| stem.to_str()).unwrap_or("texture"));
                }
                let target = unique_texture_path(texture_dir, &name, &mut reserved);
                texture_paths.insert(id, target.to_string_lossy().to_string());
                pending.push((target, bytes));
            } else if !source.is_empty() {
                // A path inside an imported file is untrusted input too: it may not leave the
                // model's folder.
                let Some(path) = crate::media::paths::reference(directory, source) else { continue };
                texture_paths.insert(id, path.to_string_lossy().to_string());
                written.push(path);
            }
            if let (Some(width), Some(height)) = (entry.get("uv_width").and_then(Value::as_u64), entry.get("uv_height").and_then(Value::as_u64)) {
                texture = (width.max(1) as u32, height.max(1) as u32);
            }
        }
    }
    // Group transforms, keyed by element uuid, from root to the nearest parent.
    let mut group_chains: HashMap<String, Vec<String>> = HashMap::new();
    let mut groups: HashMap<String, &Value> = HashMap::new();
    fn walk<'a>(node: &'a Value, ancestors: &[String], chains: &mut HashMap<String, Vec<String>>, groups: &mut HashMap<String, &'a Value>) {
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            let mut chain = ancestors.to_vec();
            if let Some(uuid) = node.get("uuid").and_then(Value::as_str) {
                chain.push(uuid.to_string());
                groups.insert(uuid.to_string(), node);
            }
            for child in children {
                match child {
                    Value::String(uuid) => {
                        chains.insert(uuid.clone(), chain.clone());
                    }
                    Value::Object(_) => walk(child, &chain, chains, groups),
                    _ => {}
                }
            }
        }
    }
    if let Some(outliner) = value.get("outliner").and_then(Value::as_array) {
        for node in outliner {
            if let Value::Object(_) = node {
                walk(node, &[], &mut group_chains, &mut groups);
            }
        }
    }
    let elements = value.get("elements").and_then(Value::as_array).ok_or("the bbmodel has no elements")?;
    let mut mesh = Mesh::new();
    mesh.materials.clear();
    let mut notes = Vec::new();
    let mut skipped = 0;
    for element in elements {
        if element.get("type").and_then(Value::as_str) == Some("mesh") {
            skipped += 1;
            continue;
        }
        let from = vec3(element.get("from"), Vec3::default());
        let to = vec3(element.get("to"), Vec3::splat(1.0));
        let inflate = element.get("inflate").and_then(Value::as_f64).unwrap_or(0.0);
        let low = from.min(to) - Vec3::splat(inflate);
        let high = from.max(to) + Vec3::splat(inflate);
        let size = high - low;
        let origin = vec3(element.get("origin"), (low + high) * 0.5);
        let rotation = vec3(element.get("rotation"), Vec3::default());
        let uv_offset = element
            .get("uv_offset")
            .and_then(Value::as_array)
            .map(|items| (items.first().and_then(Value::as_f64).unwrap_or(0.0), items.get(1).and_then(Value::as_f64).unwrap_or(0.0)))
            .unwrap_or((0.0, 0.0));
        let box_rects = box_uv_rects(size, uv_offset);
        let mut specs: HashMap<&'static str, FaceUv> = HashMap::new();
        if let Some(faces) = element.get("faces").and_then(Value::as_object) {
            for direction in DIRECTIONS {
                let Some(entry) = faces.get(direction) else { continue };
                let texture_id = entry
                    .get("texture")
                    .and_then(|texture| texture.as_str().map(str::to_string).or_else(|| texture.as_u64().map(|id| id.to_string())));
                let texture_path = texture_id.as_ref().and_then(|id| texture_paths.get(id)).cloned();
                let mut rect = rect_from_uv(entry.get("uv"), face_size(size, direction))
                    .or_else(|| box_rects.get(direction).copied())
                    .unwrap_or(UvRect::new(0.0, 0.0, texture.0 as f64, texture.1 as f64));
                if entry.get("mirror").and_then(Value::as_bool).unwrap_or(false) {
                    rect.flip_u = !rect.flip_u;
                }
                if let Some(rotation) = entry.get("rotation").and_then(Value::as_i64) {
                    rect.rotation = rotation;
                }
                let mut spec = FaceUv::new(rect).with_tint(if texture_path.is_some() { [255, 255, 255, 255] } else { [200, 200, 200, 255] });
                if let Some(texture_path) = texture_path {
                    spec = spec.with_texture(texture_path);
                }
                specs.insert(direction, spec);
            }
        } else {
            for direction in DIRECTIONS {
                specs.insert(
                    direction,
                    FaceUv::new(box_rects.get(direction).copied().unwrap_or(UvRect::new(0.0, 0.0, 16.0, 16.0))),
                );
            }
        }
        let start = mesh.positions.len();
        blockbench::add_box(&mut mesh, low, high, &specs, texture);
        if rotation.length() > 1e-9 {
            for position in &mut mesh.positions[start..] {
                *position = rotate_euler(*position - origin, rotation) + origin;
            }
        }
        if let Some(uuid) = element.get("uuid").and_then(Value::as_str) {
            if let Some(chain) = group_chains.get(uuid) {
                for group_uuid in chain.iter().rev() {
                    let Some(group) = groups.get(group_uuid) else { continue };
                    let group_origin = vec3(group.get("origin"), Vec3::default());
                    let group_rotation = vec3(group.get("rotation"), Vec3::default());
                    if group_rotation.length() > 1e-9 {
                        for position in &mut mesh.positions[start..] {
                            *position = rotate_euler(*position - group_origin, group_rotation) + group_origin;
                        }
                    }
                }
            }
        }
    }
    if skipped > 0 {
        notes.push(format!("{skipped} free-mesh element(s) skipped (only cubes are supported)"));
    }
    if mesh.faces.is_empty() {
        return Err("the bbmodel has no cube elements".into());
    }
    // The import worked: now the embedded textures can be written, each to a fresh name.
    for (target, bytes) in pending {
        if target.exists() {
            return Err(format!("refusing to overwrite {}", target.display()));
        }
        crate::media::paths::ensure_parent(&target)?;
        std::fs::write(&target, bytes).map_err(|error| format!("could not write {}: {error}", target.display()))?;
        written.push(target);
    }
    Ok(ImportedModel { mesh, kind: "bbmodel".into(), textures: written, notes })
}

/// A file name that exists neither on disk nor in this import, so an embedded texture never
/// overwrites anything.
fn unique_texture_path(directory: &Path, name: &str, reserved: &mut HashSet<PathBuf>) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("texture");
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("png");
    let mut candidate = directory.join(format!("{stem}.{extension}"));
    let mut suffix = 2;
    while candidate.exists() || reserved.contains(&candidate) {
        candidate = directory.join(format!("{stem}_{suffix}.{extension}"));
        suffix += 1;
    }
    reserved.insert(candidate.clone());
    candidate
}

// ---------------------------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------------------------

fn copy_texture(texture: Option<&Path>, target_dir: &Path) -> Option<String> {
    let texture = texture?;
    let name = texture.file_name()?.to_string_lossy().to_string();
    let _ = std::fs::create_dir_all(target_dir);
    let target = target_dir.join(&name);
    if texture != target {
        let _ = std::fs::copy(texture, target);
    }
    Some(name)
}

fn box_elements(mesh: &Mesh, texture_size: (u32, u32)) -> Vec<Value> {
    blockbench::detect_boxes(mesh)
        .iter()
        .enumerate()
        .map(|(index, detected)| {
            let mut faces = Map::new();
            for (face_index, direction) in &detected.faces {
                let mut entry = json!({ "texture": "#0" });
                if let Some(uv) = face_uv_pixels(mesh, *face_index, texture_size) {
                    entry["uv"] = json!([uv[0], uv[1], uv[2], uv[3]]);
                }
                faces.insert(direction.to_string(), entry);
            }
            json!({
                "name": format!("cube{index}"),
                "from": [detected.bounds.min.x, detected.bounds.min.y, detected.bounds.min.z],
                "to": [detected.bounds.max.x, detected.bounds.max.y, detected.bounds.max.z],
                "faces": faces,
            })
        })
        .collect()
}

pub fn export_java(mesh: &Mesh, path: &Path, texture: Option<&Path>, texture_size: (u32, u32), name: &str) -> Result<Value, String> {
    let boxes = blockbench::detect_boxes(mesh);
    if boxes.is_empty() {
        return Err("no cube-shaped parts found - Minecraft Java models only hold axis-aligned cubes".into());
    }
    let elements = box_elements(mesh, texture_size);
    let texture_name = copy_texture(texture, path.parent().unwrap_or(Path::new("."))).unwrap_or_else(|| "texture.png".to_string());
    let document = json!({
        "credit": format!("{name} - made with Easy MCP"),
        "texture_size": [texture_size.0, texture_size.1],
        "textures": { "0": texture_name, "particle": texture_name },
        "elements": elements,
    });
    write_json(path, &document)?;
    Ok(json!({ "format": "minecraft_java", "elements": boxes.len(), "texture": texture_name }))
}

pub fn export_bedrock(mesh: &Mesh, path: &Path, texture_size: (u32, u32), identifier: &str) -> Result<Value, String> {
    let boxes = blockbench::detect_boxes(mesh);
    if boxes.is_empty() {
        return Err("no cube-shaped parts found - Bedrock geometry only holds cubes".into());
    }
    let mut cubes = Vec::new();
    for detected in &boxes {
        let size = detected.bounds.size();
        let mut cube = json!({
            "origin": [detected.bounds.min.x, detected.bounds.min.y, detected.bounds.min.z],
            "size": [size.x, size.y, size.z],
            "uv": [0, 0],
        });
        let mut faces = Map::new();
        for (face_index, direction) in &detected.faces {
            if let Some(uv) = face_uv_pixels(mesh, *face_index, texture_size) {
                faces.insert(
                    direction.to_string(),
                    json!({ "uv": [uv[0], uv[1]], "uv_size": [uv[2] - uv[0], uv[3] - uv[1]] }),
                );
            }
        }
        if !faces.is_empty() {
            cube["faces"] = Value::Object(faces);
        }
        cubes.push(cube);
    }
    let document = json!({
        "format_version": "1.12.0",
        "minecraft:geometry": [{
            "description": {
                "identifier": format!("geometry.{identifier}"),
                "texture_width": texture_size.0,
                "texture_height": texture_size.1,
                "visible_bounds_width": 4,
                "visible_bounds_height": 4,
                "visible_bounds_offset": [0, 2, 0],
            },
            "bones": [{ "name": "model", "pivot": [0, 0, 0], "cubes": cubes }],
        }],
    });
    write_json(path, &document)?;
    Ok(json!({ "format": "minecraft_bedrock", "cubes": boxes.len() }))
}

fn texture_data_uri(texture: &Path) -> Option<String> {
    let bytes = std::fs::read(texture).ok()?;
    let extension = texture.extension().and_then(|value| value.to_str()).unwrap_or("png").to_ascii_lowercase();
    let mime = match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "image/png",
    };
    Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

fn uuid(seed: usize) -> String {
    let mut hash = (seed as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x1234_5678_9abc_def0;
    let mut parts = [0u64; 4];
    for part in &mut parts {
        hash ^= hash >> 33;
        hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
        hash ^= hash >> 33;
        *part = hash;
    }
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:08x}{:04x}",
        parts[0] as u32,
        (parts[0] >> 32) as u16,
        (parts[1] & 0xfff) as u16,
        (((parts[1] >> 12) as u16) & 0x3fff) | 0x8000,
        (parts[2] >> 32) as u32,
        parts[3] as u16
    )
}

pub fn export_bbmodel(mesh: &Mesh, path: &Path, texture: Option<&Path>, texture_size: (u32, u32), name: &str) -> Result<Value, String> {
    let boxes = blockbench::detect_boxes(mesh);
    if boxes.is_empty() {
        return Err("no cube-shaped parts found - .bbmodel export only holds cubes".into());
    }
    let mut elements = Vec::new();
    let mut element_uuids = Vec::new();
    for (index, detected) in boxes.iter().enumerate() {
        let id = uuid(index);
        element_uuids.push(id.clone());
        let mut faces = Map::new();
        for (face_index, direction) in &detected.faces {
            let mut entry = json!({ "texture": 0, "rotation": 0 });
            if let Some(uv) = face_uv_pixels(mesh, *face_index, texture_size) {
                entry["uv"] = json!([uv[0], uv[1], uv[2], uv[3]]);
            }
            faces.insert(direction.to_string(), entry);
        }
        elements.push(json!({
            "name": format!("cube{index}"),
            "box_uv": false,
            "uuid": id,
            "type": "cube",
            "from": [detected.bounds.min.x, detected.bounds.min.y, detected.bounds.min.z],
            "to": [detected.bounds.max.x, detected.bounds.max.y, detected.bounds.max.z],
            "origin": [0, 0, 0],
            "faces": faces,
            "children": [],
            "inflate": 0.0,
        }));
    }
    let textures: Vec<Value> = match texture {
        Some(texture) => {
            let name = texture.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_else(|| "texture.png".into());
            vec![json!({
                "path": name,
                "name": name,
                "folder": "",
                "namespace": "",
                "id": "0",
                "width": texture_size.0,
                "height": texture_size.1,
                "uv_width": texture_size.0,
                "uv_height": texture_size.1,
                "particle": true,
                "render_mode": "default",
                "visible": true,
                "mode": "bitmap",
                "saved": true,
                "source": texture_data_uri(texture).unwrap_or_default(),
            })]
        }
        None => Vec::new(),
    };
    let document = json!({
        "meta": { "format_version": "4.10", "model_format": "free", "box_uv": false },
        "name": name,
        "model_identifier": name,
        "variable_placeholders": "",
        "variable_placeholder_buttons": [],
        "timeline_setups": [],
        "visible_box": [1, 1, 0],
        "unhandled_root_fields": {},
        "resolution": { "width": texture_size.0, "height": texture_size.1 },
        "elements": elements,
        "outliner": [{
            "name": "model",
            "origin": [0, 0, 0],
            "uuid": uuid(0xffff),
            "export": true,
            "mirror_uv": false,
            "isOpen": true,
            "locked": false,
            "visibility": true,
            "autouv": 0,
            "children": element_uuids,
        }],
        "textures": textures,
        "animations": [],
    });
    write_json(path, &document)?;
    Ok(json!({ "format": "bbmodel", "elements": boxes.len() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn cube_mesh() -> Mesh {
        let (mesh, _) = blockbench::cube(&json!({
            "from": [0, 0, 0],
            "to": [4, 6, 8],
            "box_uv": true,
            "texture_width": 64,
            "texture_height": 64,
            "color": "#cc8844"
        }))
        .unwrap();
        mesh
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("easy_mcp_{}_{name}", std::process::id()))
    }

    #[test]
    fn java_round_trip() {
        let path = temp("model.json");
        export_java(&cube_mesh(), &path, None, (64, 64), "test").unwrap();
        let imported = import(&path, &std::env::temp_dir()).unwrap();
        assert_eq!(imported.kind, "minecraft_java");
        assert_eq!(imported.mesh.faces.len(), 6);
        assert!(imported.mesh.texcoords.len() >= 24);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn bedrock_round_trip() {
        let path = temp("model.geo.json");
        export_bedrock(&cube_mesh(), &path, (64, 64), "test").unwrap();
        let imported = import(&path, &std::env::temp_dir()).unwrap();
        assert_eq!(imported.kind, "minecraft_bedrock");
        assert_eq!(imported.mesh.faces.len(), 6);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn model_json_comments_and_metadata() {
        let path = temp("commented_model.json");
        std::fs::write(
            &path,
            r##"{
                // a line comment
                "textures": { "0": "#block/oak", "particle": "block/oak", "odd": "block//double" },
                /* a block comment with "quotes" and // slashes */
                "display": { "thirdperson": { "rotation": [0, 90, 0] } },
                "elements": []
            }"##,
        )
        .unwrap();
        let value = read_model_json(&path).unwrap();
        assert!(value.get("elements").is_some());
        let textures = model_textures(&value);
        assert_eq!(textures.get("0").map(String::as_str), Some("block/oak"));
        assert_eq!(textures.get("particle").map(String::as_str), Some("block/oak"));
        // A '//' inside a string is not a comment.
        assert_eq!(textures.get("odd").map(String::as_str), Some("block//double"));
        assert_eq!(model_display(&value)["thirdperson"]["rotation"], json!([0, 90, 0]));
        assert_eq!(model_display(&json!({})), json!({}));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn bbmodel_round_trip() {
        let texture_path = temp("tex.png");
        crate::media::image_tools::save_image(&image::RgbaImage::from_pixel(8, 8, Rgba([200, 50, 90, 255])), &texture_path).unwrap();
        let path = temp("model.bbmodel");
        export_bbmodel(&cube_mesh(), &path, Some(&texture_path), (64, 64), "test").unwrap();
        let directory = std::env::temp_dir().join(format!("easy_mcp_bb_import_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&directory);
        let imported = import(&path, &directory).unwrap();
        assert_eq!(imported.kind, "bbmodel");
        assert_eq!(imported.mesh.faces.len(), 6);
        assert_eq!(imported.textures.len(), 1);
        assert!(imported.textures[0].exists());
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(texture_path);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn java_import_only_keeps_textures_that_exist() {
        let path = temp("missing_texture_model.json");
        std::fs::write(
            &path,
            r##"{
                "textures": { "0": "does_not_exist" },
                "elements": [{ "from": [0, 0, 0], "to": [1, 1, 1],
                    "faces": { "north": { "texture": "#0", "uv": [0, 0, 1, 1] } } }]
            }"##,
        )
        .unwrap();
        let imported = import(&path, &std::env::temp_dir()).unwrap();
        assert!(imported.textures.is_empty());
        assert!(imported.mesh.materials.iter().all(|material| material.texture.is_none()));
        let _ = std::fs::remove_file(path);
    }

    fn bbmodel_with_texture(name: &str, elements: Value) -> Value {
        json!({
            "resolution": { "width": 16, "height": 16 },
            // 8 bytes of base64 payload: the content does not matter, only where it lands.
            "textures": [{ "id": "0", "path": name, "source": "data:image/png;base64,iVBORw0KGgo=" }],
            "elements": elements,
            "outliner": [],
        })
    }

    #[test]
    fn bbmodel_embedded_textures_never_overwrite() {
        let directory = temp("bb_textures");
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let existing = directory.join("skin.png");
        std::fs::write(&existing, b"keep").unwrap();
        let path = temp("embedded.bbmodel");
        let element = json!({
            "type": "cube",
            "from": [0, 0, 0],
            "to": [1, 1, 1],
            "faces": { "north": { "texture": 0, "uv": [0, 0, 1, 1] } }
        });
        std::fs::write(&path, bbmodel_with_texture("skin.png", json!([element])).to_string()).unwrap();
        let imported = import(&path, &directory).unwrap();
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
        assert_eq!(imported.textures.len(), 1);
        assert_ne!(imported.textures[0], existing);
        assert!(imported.textures[0].exists());
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_failed_bbmodel_import_writes_no_texture() {
        let directory = temp("bb_failed");
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = temp("failed.bbmodel");
        // No elements: the import fails after the texture was decoded.
        std::fs::write(&path, bbmodel_with_texture("skin.png", json!([])).to_string()).unwrap();
        assert!(import(&path, &directory).is_err());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir_all(directory);
    }
}
