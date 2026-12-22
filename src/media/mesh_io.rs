//! Mesh import and export: OBJ (+MTL), STL, PLY and glTF/GLB.
//!
//! Every tool loads whatever the path holds (by extension) and saves in the format the output
//! path asks for, so converting is just "load, save".

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine;
use serde_json::{json, Value};

use crate::media::mesh::Mesh;
use crate::media::vecmath::Vec3;

pub fn load(path: &Path) -> Result<Mesh, String> {
    load_with(path, &Value::Null)
}

/// Load a mesh with import options: `weld` (default true) for OBJ, STL and PLY, and `texture_root`
/// for relative texture references inside an OBJ's material library.
pub fn load_with(path: &Path, options: &Value) -> Result<Mesh, String> {
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "obj" => load_obj(path, options),
        "stl" => load_stl(path, options),
        "ply" => load_ply(path, options),
        "vox" => Ok(crate::media::voxel::VoxelGrid::load_vox(path)?.to_mesh()),
        other => Err(format!("cannot import '.{other}' as a mesh (OBJ, STL, PLY and VOX are supported)")),
    }
}

pub fn save(mesh: &Mesh, path: &Path, options: &Value) -> Result<(), String> {
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "obj" => save_obj(mesh, path, options),
        "stl" => save_stl(mesh, path, options.get("stl_ascii").and_then(Value::as_bool).unwrap_or(false)),
        "ply" => save_ply_file(mesh, path),
        "gltf" => save_gltf(mesh, path, false),
        "glb" => save_gltf(mesh, path, true),
        other => Err(format!("cannot export '.{other}' as a mesh (OBJ, STL, PLY, glTF and GLB are supported)")),
    }
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("could not read {} as text: {error}", path.display()))
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    crate::media::paths::ensure_parent(path)?;
    std::fs::write(path, text).map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::media::paths::ensure_parent(path)?;
    std::fs::write(path, bytes).map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn color_from_rgb(r: f64, g: f64, b: f64, a: f64) -> [u8; 4] {
    // OBJ vertex colors are officially 0..1, but many tools write 0..255.
    let (r, g, b) = if r > 1.0 || g > 1.0 || b > 1.0 { (r / 255.0, g / 255.0, b / 255.0) } else { (r, g, b) };
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    [channel(r), channel(g), channel(b), channel(a)]
}

/// A PLY color channel: integer types are already 0..255, floats are 0..1.
fn color_channel(value: f64, kind: PlyType) -> u8 {
    let scaled = match kind {
        PlyType::Float | PlyType::Double => value * 255.0,
        _ => value,
    };
    scaled.round().clamp(0.0, 255.0) as u8
}

// ---------------------------------------------------------------------------------------------
// OBJ / MTL
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MtlEntry {
    color: [u8; 4],
    texture: Option<String>,
}

/// The texture root is a path argument like any other: it goes through the same allowlist
/// (absolute paths included) and never falls back to the raw text.
fn texture_root(options: &Value) -> Result<Option<PathBuf>, String> {
    let Some(text) = options.get("texture_root").and_then(Value::as_str) else { return Ok(None) };
    let base = options.get("base").and_then(Value::as_str);
    crate::paths::resolve_with(text, base).map(Some).map_err(|error| format!("texture_root: {error}"))
}

/// Where a texture named inside a model file points. The file's own folder is tried first (and
/// kept when nothing else exists, as before); then an explicit texture root; then the call's base
/// folder (or the workspace), but only when its allowlist permits the result. Every candidate
/// stays inside its own root, so a file that says `../../secret.png` cannot reach out of any of
/// them.
fn resolve_texture_reference(directory: &Path, name: &str, texture_root: Option<&Path>, base: Option<&str>) -> Option<PathBuf> {
    let local = crate::media::paths::reference(directory, name);
    if local.as_ref().is_some_and(|path| path.exists()) {
        return local;
    }
    if let Some(root) = texture_root {
        if let Some(path) = crate::media::paths::reference(root, name).filter(|path| path.exists()) {
            return Some(path);
        }
    }
    if let Some(path) = crate::paths::resolve_with(name, base).ok().filter(|path| path.exists()) {
        return Some(path);
    }
    local
}

fn parse_mtl(path: &Path, texture_root: Option<&Path>, base: Option<&str>) -> HashMap<String, MtlEntry> {
    let mut materials = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else { return materials };
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut current = String::new();
    let mut rgb = [0.8, 0.8, 0.8];
    let mut alpha = 1.0;
    let mut has_kd = false;
    let mut texture: Option<String> = None;
    let flush = |materials: &mut HashMap<String, MtlEntry>,
                 current: &str,
                 rgb: [f64; 3],
                 alpha: f64,
                 texture: &Option<String>,
                 has_kd: bool| {
        if current.is_empty() {
            return;
        }
        let color = if texture.is_some() && !has_kd {
            [255, 255, 255, 255]
        } else {
            color_from_rgb(rgb[0], rgb[1], rgb[2], alpha)
        };
        materials.insert(current.to_string(), MtlEntry { color, texture: texture.clone() });
    };
    for line in text.lines() {
        let line = line.trim();
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("newmtl") => {
                flush(&mut materials, &current, rgb, alpha, &texture, has_kd);
                current = parts.collect::<Vec<_>>().join(" ");
                rgb = [0.8, 0.8, 0.8];
                alpha = 1.0;
                has_kd = false;
                texture = None;
            }
            Some("Kd") => {
                let values: Vec<f64> = parts.filter_map(|value| value.parse().ok()).collect();
                if values.len() >= 3 {
                    rgb = [values[0], values[1], values[2]];
                } else if values.len() == 1 {
                    rgb = [values[0]; 3];
                }
                has_kd = true;
            }
            Some("d") => {
                if let Some(value) = parts.next().and_then(|value| value.parse().ok()) {
                    alpha = value;
                }
            }
            Some("Tr") => {
                if let Some(value) = parts.next().and_then(|value| value.parse::<f64>().ok()) {
                    alpha = 1.0 - value;
                }
            }
            Some("map_Kd") => {
                // Texture options (like -s 1 1 1) can precede the file name; the file is last.
                let rest: Vec<&str> = parts.collect();
                if !rest.is_empty() {
                    let joined = rest.join(" ");
                    let name = if rest[0].starts_with('-') { rest[rest.len() - 1] } else { joined.as_str() };
                    // A path inside an imported file is untrusted input: it may not leave the
                    // folder that names it (or the texture root / workspace that answers next).
                    if let Some(path) = resolve_texture_reference(directory, name, texture_root, base) {
                        texture = Some(path.to_string_lossy().to_string());
                    }
                }
            }
            _ => {}
        }
    }
    flush(&mut materials, &current, rgb, alpha, &texture, has_kd);
    materials
}

fn weld_enabled(options: &Value) -> bool {
    options.get("weld").and_then(Value::as_bool).unwrap_or(true)
}

/// A tiny tolerance derived from the bounding box: exactly coincident vertices merge, distinct
/// ones stay apart even in a detailed model.
pub fn weld_tolerance(mesh: &Mesh) -> f64 {
    let extent = mesh.bounds().size();
    // Capped so a huge model (or huge coordinates) cannot turn the tolerance into a real distance.
    (extent.x.max(extent.y).max(extent.z).max(1.0) * 1e-9).min(1e-6)
}

fn load_obj(path: &Path, options: &Value) -> Result<Mesh, String> {
    let text = read_text(path)?;
    let directory = path.parent().unwrap_or(Path::new("."));
    let texture_root = texture_root(options)?;
    let mut positions: Vec<Vec3> = Vec::new();
    let mut texcoords: Vec<[f64; 2]> = Vec::new();
    let mut vertex_colors: Vec<Option<[u8; 4]>> = Vec::new();
    let mut named_materials: HashMap<String, MtlEntry> = HashMap::new();
    let mut faces: Vec<(Vec<u32>, Option<Vec<u32>>, Option<String>, Option<[u8; 4]>)> = Vec::new();
    let mut current_material: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("v") => {
                let values: Vec<f64> = parts.filter_map(|value| value.parse().ok()).collect();
                if values.len() >= 3 {
                    positions.push(Vec3::new(values[0], values[1], values[2]));
                    vertex_colors.push(if values.len() >= 6 {
                        Some(color_from_rgb(values[3], values[4], values[5], 1.0))
                    } else {
                        None
                    });
                }
            }
            Some("vt") => {
                let values: Vec<f64> = parts.filter_map(|value| value.parse().ok()).collect();
                if values.len() >= 2 {
                    // OBJ's v grows upward; Easy MCP stores image-style UVs with v downward.
                    texcoords.push([values[0], 1.0 - values[1]]);
                }
            }
            Some("mtllib") => {
                let name = parts.collect::<Vec<_>>().join(" ");
                // Same rule as map_Kd: a name inside the file may not leave its folder.
                if let Some(material_file) = crate::media::paths::reference(directory, &name) {
                    named_materials.extend(parse_mtl(&material_file, texture_root.as_deref(), options.get("base").and_then(Value::as_str)));
                }
            }
            Some("usemtl") => {
                current_material = Some(parts.collect::<Vec<_>>().join(" "));
            }
            Some("f") => {
                let mut indices = Vec::new();
                let mut uvs: Vec<u32> = Vec::new();
                let mut all_uvs = true;
                for token in parts {
                    let mut fields = token.split('/');
                    let position_field = fields.next().unwrap_or("");
                    let texcoord_field = fields.next().unwrap_or("");
                    let Ok(index) = position_field.parse::<i64>() else { continue };
                    let resolved = if index < 0 { positions.len() as i64 + index } else { index - 1 };
                    if resolved < 0 || resolved as usize >= positions.len() {
                        continue;
                    }
                    indices.push(resolved as u32);
                    if texcoord_field.is_empty() {
                        all_uvs = false;
                    } else if let Ok(texcoord) = texcoord_field.parse::<i64>() {
                        let resolved = if texcoord < 0 { texcoords.len() as i64 + texcoord } else { texcoord - 1 };
                        if resolved >= 0 && (resolved as usize) < texcoords.len() {
                            uvs.push(resolved as u32);
                        } else {
                            all_uvs = false;
                        }
                    } else {
                        all_uvs = false;
                    }
                }
                if indices.len() >= 3 {
                    let average_color = {
                        let colors: Vec<[u8; 4]> =
                            indices.iter().filter_map(|index| vertex_colors[*index as usize]).collect();
                        if colors.is_empty() {
                            None
                        } else {
                            Some([
                                (colors.iter().map(|color| color[0] as u32).sum::<u32>() / colors.len() as u32) as u8,
                                (colors.iter().map(|color| color[1] as u32).sum::<u32>() / colors.len() as u32) as u8,
                                (colors.iter().map(|color| color[2] as u32).sum::<u32>() / colors.len() as u32) as u8,
                                255,
                            ])
                        }
                    };
                    let uvs = if all_uvs && uvs.len() == indices.len() { Some(uvs) } else { None };
                    faces.push((indices, uvs, current_material.clone(), average_color));
                }
            }
            _ => {}
        }
    }
    if faces.is_empty() {
        return Err(format!("{} has no faces", path.display()));
    }
    let mut mesh = Mesh::new();
    mesh.positions = positions;
    mesh.texcoords = texcoords;
    mesh.materials.clear();
    for (indices, uvs, material_name, average_color) in faces {
        let entry = material_name.as_ref().and_then(|name| named_materials.get(name));
        let color = entry.map(|entry| entry.color).or(average_color).unwrap_or([200, 200, 200, 255]);
        let texture = entry.and_then(|entry| entry.texture.clone());
        // The OBJ's own material name is the identity Minecraft links to, so it is kept.
        let material = match &material_name {
            Some(name) => mesh.add_material_named(name, color, texture.as_deref()),
            None => mesh.add_material_full(color, texture.as_deref()),
        };
        match uvs {
            Some(uvs) if uvs.len() == indices.len() => mesh.add_face_uv(indices, uvs, material),
            _ => mesh.add_face(indices, material),
        }
    }
    if weld_enabled(options) {
        let tolerance = weld_tolerance(&mesh);
        mesh.weld(tolerance);
    }
    mesh.compact_texcoords();
    Ok(mesh)
}

/// Newell's normal for a polygon - stable for non-planar quads too.
fn face_normal(mesh: &Mesh, indices: &[u32]) -> Vec3 {
    let mut normal = Vec3::default();
    for corner in 0..indices.len() {
        let a = mesh.positions.get(indices[corner] as usize).copied().unwrap_or_default();
        let b = mesh.positions.get(indices[(corner + 1) % indices.len()] as usize).copied().unwrap_or_default();
        normal = normal
            + Vec3::new((a.y - b.y) * (a.z + b.z), (a.z - b.z) * (a.x + b.x), (a.x - b.x) * (a.y + b.y));
    }
    normal.normalized()
}

fn save_obj(mesh: &Mesh, path: &Path, options: &Value) -> Result<(), String> {
    // OBJ's v grows upward while Easy MCP stores image-style UVs; `flip_v` writes them as-is,
    // which is what a Minecraft pipeline (where the texture is already top-down) expects.
    let flip_v = options.get("flip_v").and_then(Value::as_bool).unwrap_or(false);
    let normals = options.get("normals").and_then(Value::as_str).unwrap_or("none");
    let write_mtl = options.get("write_mtl").and_then(Value::as_bool).unwrap_or(true);
    let mtl_path = path.with_extension("mtl");
    let mtl_name = options
        .get("mtllib")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| mtl_path.file_name().and_then(|name| name.to_str()).unwrap_or("material.mtl").to_string());
    let mtl_dir = path.parent().unwrap_or(Path::new("."));
    let texture_name = options.get("texture_path").and_then(Value::as_str);
    let copy_textures = options.get("copy_textures").and_then(Value::as_bool).unwrap_or(true);
    let mut mesh = mesh.clone();
    if options.get("dedupe_uv").and_then(Value::as_bool).unwrap_or(true) {
        mesh.compact_texcoords();
    }
    let mut text = String::new();
    text.push_str("# Easy MCP\n");
    text.push_str(&format!("mtllib {mtl_name}\n"));
    for position in &mesh.positions {
        text.push_str(&format!("v {:.6} {:.6} {:.6}\n", position.x, position.y, position.z));
    }
    for uv in &mesh.texcoords {
        let v = if flip_v { uv[1] } else { 1.0 - uv[1] };
        text.push_str(&format!("vt {:.6} {:.6}\n", uv[0], v));
    }
    // vn: one per face (flat) or one per vertex (smooth); none is the default, since the mesh
    // does not store imported normals.
    let face_normals: Vec<Vec3> = mesh.faces.iter().map(|face| face_normal(&mesh, &face.indices)).collect();
    let vertex_normals: Vec<Vec3> = {
        let mut sums = vec![Vec3::default(); mesh.positions.len()];
        for (face, normal) in mesh.faces.iter().zip(&face_normals) {
            for index in &face.indices {
                if let Some(sum) = sums.get_mut(*index as usize) {
                    *sum = *sum + *normal;
                }
            }
        }
        sums.into_iter().map(Vec3::normalized).collect()
    };
    match normals {
        "flat" => {
            for normal in &face_normals {
                text.push_str(&format!("vn {:.6} {:.6} {:.6}\n", normal.x, normal.y, normal.z));
            }
        }
        "smooth" => {
            for normal in &vertex_normals {
                text.push_str(&format!("vn {:.6} {:.6} {:.6}\n", normal.x, normal.y, normal.z));
            }
        }
        _ => {}
    }
    let mut current = usize::MAX;
    for (face_index, face) in mesh.faces.iter().enumerate() {
        if face.material != current {
            current = face.material;
            let name = mesh.materials.get(current).map(|material| material.name.as_str()).unwrap_or("default");
            text.push_str(&format!("usemtl {name}\n"));
        }
        text.push('f');
        for (corner, index) in face.indices.iter().enumerate() {
            let uv = face.texcoords.as_ref().and_then(|uvs| uvs.get(corner));
            let normal = match normals {
                "flat" => Some(face_index + 1),
                "smooth" => Some(*index as usize + 1),
                _ => None,
            };
            let token = match (uv, normal) {
                (Some(uv), Some(vn)) => format!(" {}/{}/{}", *index + 1, uv + 1, vn),
                (Some(uv), None) => format!(" {}/{}", *index + 1, uv + 1),
                (None, Some(vn)) => format!(" {}//{}", *index + 1, vn),
                (None, None) => format!(" {}", *index + 1),
            };
            text.push_str(&token);
        }
        text.push('\n');
    }
    if write_mtl {
        let mut mtl = String::new();
        for material in &mesh.materials {
            mtl.push_str(&format!("newmtl {}\n", material.name));
            mtl.push_str(&format!(
                "Kd {:.6} {:.6} {:.6}\n",
                material.color[0] as f64 / 255.0,
                material.color[1] as f64 / 255.0,
                material.color[2] as f64 / 255.0
            ));
            mtl.push_str(&format!("d {:.6}\n", material.color[3] as f64 / 255.0));
            if let Some(texture) = &material.texture {
                let source = Path::new(texture);
                let file_name = source.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
                if let Some(name) = texture_name {
                    // A resource location (`arcaneresearch:item/scanner`) or any name the caller
                    // wants the OBJ to reference - written verbatim, nothing is copied.
                    mtl.push_str(&format!("map_Kd {name}\n"));
                } else if !file_name.is_empty() {
                    let target = mtl_dir.join(&file_name);
                    if copy_textures && source.exists() && source != target {
                        let _ = std::fs::copy(source, &target);
                    }
                    mtl.push_str(&format!("map_Kd {file_name}\n"));
                }
            }
            mtl.push_str("illum 1\n\n");
        }
        write_text(&mtl_path, &mtl)?;
    }
    write_text(path, &text)
}

// ---------------------------------------------------------------------------------------------
// STL
// ---------------------------------------------------------------------------------------------

fn load_stl(path: &Path, options: &Value) -> Result<Mesh, String> {
    let bytes = read_bytes(path)?;
    let binary = bytes.len() >= 84 && {
        let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        84 + count * 50 <= bytes.len()
    };
    let mut mesh = Mesh::new();
    mesh.materials[0].color = [200, 200, 200, 255];
    if binary {
        let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        let mut offset = 84;
        for _ in 0..count {
            offset += 12; // normal
            let mut indices = Vec::with_capacity(3);
            for _ in 0..3 {
                let read = |at: usize| f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as f64;
                let position = Vec3::new(read(offset), read(offset + 4), read(offset + 8));
                indices.push(mesh.add_vertex(position));
                offset += 12;
            }
            offset += 2; // attribute byte count
            mesh.add_triangle(indices[0], indices[1], indices[2], 0);
        }
    } else {
        let text = String::from_utf8_lossy(&bytes);
        let mut vertices: Vec<u32> = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("vertex ") {
                let values: Vec<f64> = rest.split_whitespace().filter_map(|value| value.parse().ok()).collect();
                if values.len() >= 3 {
                    vertices.push(mesh.add_vertex(Vec3::new(values[0], values[1], values[2])));
                }
            } else if line.starts_with("endfacet") {
                if vertices.len() >= 3 {
                    mesh.add_triangle(vertices[0], vertices[1], vertices[2], 0);
                }
                vertices.clear();
            }
        }
    }
    if mesh.faces.is_empty() {
        return Err(format!("{} has no triangles", path.display()));
    }
    if weld_enabled(options) {
        let tolerance = weld_tolerance(&mesh);
        mesh.weld(tolerance);
    }
    Ok(mesh)
}

fn save_stl(mesh: &Mesh, path: &Path, ascii: bool) -> Result<(), String> {
    let triangles = mesh.triangles();
    if ascii {
        let mut text = String::from("solid easy-mcp\n");
        for (material, triangle) in &triangles {
            let a = mesh.positions[triangle[0] as usize];
            let b = mesh.positions[triangle[1] as usize];
            let c = mesh.positions[triangle[2] as usize];
            let normal = (b - a).cross(c - a).normalized();
            text.push_str(&format!("  facet normal {:.6} {:.6} {:.6}\n    outer loop\n", normal.x, normal.y, normal.z));
            for position in [a, b, c] {
                text.push_str(&format!("      vertex {:.6} {:.6} {:.6}\n", position.x, position.y, position.z));
            }
            text.push_str("    endloop\n  endfacet\n");
            let _ = material;
        }
        text.push_str("endsolid easy-mcp\n");
        return write_text(path, &text);
    }
    let mut bytes = vec![0u8; 80];
    bytes[0..12].copy_from_slice(b"easy-mcp.stl");
    bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
    for (_, triangle) in &triangles {
        let a = mesh.positions[triangle[0] as usize];
        let b = mesh.positions[triangle[1] as usize];
        let c = mesh.positions[triangle[2] as usize];
        let normal = (b - a).cross(c - a).normalized();
        for value in [normal.x, normal.y, normal.z, a.x, a.y, a.z, b.x, b.y, b.z, c.x, c.y, c.z] {
            bytes.extend_from_slice(&(value as f32).to_le_bytes());
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
    }
    write_bytes(path, &bytes)
}

// ---------------------------------------------------------------------------------------------
// PLY
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlyType {
    Char,
    UChar,
    Short,
    UShort,
    Int,
    UInt,
    Float,
    Double,
}

impl PlyType {
    fn parse(name: &str) -> Option<PlyType> {
        Some(match name {
            "char" | "int8" => PlyType::Char,
            "uchar" | "uint8" => PlyType::UChar,
            "short" | "int16" => PlyType::Short,
            "ushort" | "uint16" => PlyType::UShort,
            "int" | "int32" => PlyType::Int,
            "uint" | "uint32" => PlyType::UInt,
            "float" | "float32" => PlyType::Float,
            "double" | "float64" => PlyType::Double,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            PlyType::Char | PlyType::UChar => 1,
            PlyType::Short | PlyType::UShort => 2,
            PlyType::Int | PlyType::UInt | PlyType::Float => 4,
            PlyType::Double => 8,
        }
    }
}

struct PlyProperty {
    name: String,
    kind: PlyType,
    list_item: Option<PlyType>,
}

struct PlyElement {
    name: String,
    count: usize,
    properties: Vec<PlyProperty>,
}

struct ByteReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> ByteReader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        if self.offset + count > self.data.len() {
            return Err("unexpected end of PLY data".into());
        }
        let slice = &self.data[self.offset..self.offset + count];
        self.offset += count;
        Ok(slice)
    }

    fn value(&mut self, kind: PlyType, big_endian: bool) -> Result<f64, String> {
        let bytes = self.take(kind.size())?;
        let array: [u8; 8] = {
            let mut array = [0u8; 8];
            array[..bytes.len()].copy_from_slice(bytes);
            array
        };
        Ok(match kind {
            PlyType::Char => array[0] as i8 as f64,
            PlyType::UChar => array[0] as f64,
            PlyType::Short => {
                if big_endian {
                    i16::from_be_bytes([array[0], array[1]]) as f64
                } else {
                    i16::from_le_bytes([array[0], array[1]]) as f64
                }
            }
            PlyType::UShort => {
                if big_endian {
                    u16::from_be_bytes([array[0], array[1]]) as f64
                } else {
                    u16::from_le_bytes([array[0], array[1]]) as f64
                }
            }
            PlyType::Int => {
                if big_endian {
                    i32::from_be_bytes([array[0], array[1], array[2], array[3]]) as f64
                } else {
                    i32::from_le_bytes([array[0], array[1], array[2], array[3]]) as f64
                }
            }
            PlyType::UInt => {
                if big_endian {
                    u32::from_be_bytes([array[0], array[1], array[2], array[3]]) as f64
                } else {
                    u32::from_le_bytes([array[0], array[1], array[2], array[3]]) as f64
                }
            }
            PlyType::Float => {
                if big_endian {
                    f32::from_be_bytes([array[0], array[1], array[2], array[3]]) as f64
                } else {
                    f32::from_le_bytes([array[0], array[1], array[2], array[3]]) as f64
                }
            }
            PlyType::Double => {
                if big_endian {
                    f64::from_be_bytes(array)
                } else {
                    f64::from_le_bytes(array)
                }
            }
        })
    }
}

fn load_ply(path: &Path, options: &Value) -> Result<Mesh, String> {
    let bytes = read_bytes(path)?;
    let header_end = {
        let mut offset = 0;
        let mut end = None;
        while offset < bytes.len() {
            let line_end = bytes[offset..].iter().position(|byte| *byte == b'\n').map(|position| offset + position).unwrap_or(bytes.len());
            let line = String::from_utf8_lossy(&bytes[offset..line_end]).trim().to_string();
            offset = line_end + 1;
            if line == "end_header" {
                end = Some(offset);
                break;
            }
        }
        end.ok_or_else(|| format!("{}: no PLY header", path.display()))?
    };
    let header = String::from_utf8_lossy(&bytes[..header_end]).to_string();
    let mut ascii = true;
    let mut big_endian = false;
    let mut elements: Vec<PlyElement> = Vec::new();
    for line in header.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["format", "ascii", _] => ascii = true,
            ["format", "binary_little_endian", _] => {
                ascii = false;
                big_endian = false;
            }
            ["format", "binary_big_endian", _] => {
                ascii = false;
                big_endian = true;
            }
            ["element", name, count] => elements.push(PlyElement {
                name: name.to_string(),
                count: count.parse().unwrap_or(0),
                properties: Vec::new(),
            }),
            ["property", "list", item, kind, name] => {
                if let (Some(element), Some(item), Some(kind)) =
                    (elements.last_mut(), PlyType::parse(item), PlyType::parse(kind))
                {
                    element.properties.push(PlyProperty { name: name.to_string(), kind, list_item: Some(item) });
                }
            }
            ["property", kind, name] => {
                if let (Some(element), Some(kind)) = (elements.last_mut(), PlyType::parse(kind)) {
                    element.properties.push(PlyProperty { name: name.to_string(), kind, list_item: None });
                }
            }
            _ => {}
        }
    }
    let mut positions: Vec<Vec3> = Vec::new();
    let mut colors: Vec<Option<[u8; 4]>> = Vec::new();
    let mut vertex_uvs: Vec<Option<[f64; 2]>> = Vec::new();
    let mut face_indices: Vec<Vec<u32>> = Vec::new();
    let mut reader = ByteReader { data: &bytes[header_end..], offset: 0 };
    let ascii_text = if ascii { Some(String::from_utf8_lossy(&bytes[header_end..]).to_string()) } else { None };
    let ascii_tokens: Vec<&str> = ascii_text.as_deref().map(|text| text.split_whitespace().collect()).unwrap_or_default();
    let mut token_index = 0usize;
    let mut next_value = |kind: PlyType, reader: &mut ByteReader| -> Result<f64, String> {
        if ascii {
            let token = ascii_tokens.get(token_index).ok_or("unexpected end of PLY text")?;
            token_index += 1;
            token.parse::<f64>().map_err(|error| format!("bad PLY number '{token}': {error}"))
        } else {
            reader.value(kind, big_endian)
        }
    };
    for element in &elements {
        if element.name == "vertex" {
            for _ in 0..element.count {
                let mut x = 0.0;
                let mut y = 0.0;
                let mut z = 0.0;
                let mut color = [255u8, 255, 255, 255];
                let mut has_color = false;
                let mut u: Option<f64> = None;
                let mut v: Option<f64> = None;
                for property in &element.properties {
                    if let Some(item) = property.list_item {
                        // A list property is a count followed by that many items; reading it
                        // as one value would desync the rest of the element (ASCII and binary).
                        let count = next_value(item, &mut reader)? as usize;
                        for _ in 0..count {
                            next_value(property.kind, &mut reader)?;
                        }
                        continue;
                    }
                    let value = next_value(property.kind, &mut reader)?;
                    match property.name.as_str() {
                        "x" => x = value,
                        "y" => y = value,
                        "z" => z = value,
                        "red" | "r" => {
                            color[0] = color_channel(value, property.kind);
                            has_color = true;
                        }
                        "green" | "g" => color[1] = color_channel(value, property.kind),
                        "blue" | "b" => color[2] = color_channel(value, property.kind),
                        "alpha" | "a" => color[3] = color_channel(value, property.kind),
                        "s" | "u" | "texture_u" => u = Some(value),
                        "t" | "v" | "texture_v" => v = Some(value),
                        _ => {}
                    }
                }
                positions.push(Vec3::new(x, y, z));
                colors.push(if has_color { Some(color) } else { None });
                vertex_uvs.push(match (u, v) {
                    // PLY's t is usually bottom-up; store image-style v.
                    (Some(u), Some(v)) => Some([u, 1.0 - v]),
                    _ => None,
                });
            }
        } else if element.name == "face" {
            for _ in 0..element.count {
                let mut indices = Vec::new();
                for property in &element.properties {
                    if let Some(item) = property.list_item {
                        let count = next_value(item, &mut reader)? as usize;
                        if property.name == "vertex_indices" || property.name == "vertex_index" {
                            for _ in 0..count {
                                indices.push(next_value(property.kind, &mut reader)? as u32);
                            }
                        } else {
                            for _ in 0..count {
                                next_value(property.kind, &mut reader)?;
                            }
                        }
                    } else {
                        next_value(property.kind, &mut reader)?;
                    }
                }
                if indices.len() >= 3 {
                    face_indices.push(indices);
                }
            }
        } else {
            for _ in 0..element.count {
                for property in &element.properties {
                    if let Some(item) = property.list_item {
                        let count = next_value(item, &mut reader)? as usize;
                        for _ in 0..count {
                            next_value(property.kind, &mut reader)?;
                        }
                    } else {
                        next_value(property.kind, &mut reader)?;
                    }
                }
            }
        }
    }
    // A malformed file can name a vertex that does not exist: drop those faces now that the
    // vertex list is complete, so a bad index never reaches volume/area/render.
    let vertex_count = positions.len();
    face_indices.retain(|indices| indices.iter().all(|index| (*index as usize) < vertex_count));
    if face_indices.is_empty() {
        return Err(format!("{} has no faces", path.display()));
    }
    let mut mesh = Mesh::new();
    mesh.positions = positions;
    mesh.materials.clear();
    for indices in face_indices {
        let average = {
            let collected: Vec<[u8; 4]> = indices.iter().filter_map(|index| colors.get(*index as usize).copied().flatten()).collect();
            if collected.is_empty() {
                [200, 200, 200, 255]
            } else {
                [
                    (collected.iter().map(|color| color[0] as u32).sum::<u32>() / collected.len() as u32) as u8,
                    (collected.iter().map(|color| color[1] as u32).sum::<u32>() / collected.len() as u32) as u8,
                    (collected.iter().map(|color| color[2] as u32).sum::<u32>() / collected.len() as u32) as u8,
                    255,
                ]
            }
        };
        let uv_indices: Option<Vec<u32>> = indices
            .iter()
            .map(|index| vertex_uvs.get(*index as usize).copied().flatten())
            .collect::<Option<Vec<[f64; 2]>>>()
            .map(|list| {
                list.into_iter()
                    .map(|uv| {
                        mesh.texcoords.push(uv);
                        (mesh.texcoords.len() - 1) as u32
                    })
                    .collect()
            });
        let material = mesh.add_material(average);
        match uv_indices {
            Some(uvs) => mesh.add_face_uv(indices, uvs, material),
            None => mesh.add_face(indices, material),
        }
    }
    if weld_enabled(options) {
        let tolerance = weld_tolerance(&mesh);
        mesh.weld(tolerance);
    }
    Ok(mesh)
}

fn save_ply(mesh: &Mesh) -> String {
    // The face list count is written as a uchar: an n-gon with more than 255 corners
    // cannot be represented, so it is split into triangles first.
    let mut mesh = mesh.clone();
    if mesh.faces.iter().any(|face| face.indices.len() > 255) {
        mesh.triangulate();
    }
    let mut vertex_colors = vec![[200u8, 200, 200, 255]; mesh.positions.len()];
    let mut assigned = vec![false; mesh.positions.len()];
    for face in &mesh.faces {
        let color = mesh.material_color(face.material);
        for index in &face.indices {
            if let Some(slot) = assigned.get_mut(*index as usize) {
                if !*slot {
                    vertex_colors[*index as usize] = color;
                    *slot = true;
                }
            }
        }
    }
    // PLY stores s/t per vertex, so they can only be written when every corner of
    // every face has one - otherwise the faces without UVs would fabricate (0, 0).
    let complete_uvs = !mesh.faces.is_empty()
        && mesh.faces.iter().all(|face| {
            face.texcoords.as_ref().is_some_and(|uvs| {
                uvs.len() == face.indices.len() && uvs.iter().all(|uv| (*uv as usize) < mesh.texcoords.len())
            })
        });
    let mut positions: Vec<Vec3> = Vec::new();
    let mut colors: Vec<[u8; 4]> = Vec::new();
    let mut uvs: Vec<[f64; 2]> = Vec::new();
    let mut face_indices: Vec<Vec<u32>> = Vec::new();
    if complete_uvs {
        // A vertex shared by faces with different UVs is a seam: it becomes one PLY
        // vertex per (position, UV) pair, so each face keeps its own coordinates.
        let mut lookup: HashMap<(u32, u32), u32> = HashMap::new();
        for face in &mesh.faces {
            let face_uvs = face.texcoords.as_ref().expect("checked above");
            let mut indices = Vec::with_capacity(face.indices.len());
            for (corner, position) in face.indices.iter().enumerate() {
                let uv = face_uvs[corner];
                let next = lookup.len() as u32;
                let mapped = *lookup.entry((*position, uv)).or_insert(next);
                if mapped == next {
                    positions.push(mesh.positions[*position as usize]);
                    colors.push(vertex_colors[*position as usize]);
                    uvs.push(mesh.texcoords[uv as usize]);
                }
                indices.push(mapped);
            }
            face_indices.push(indices);
        }
    } else {
        positions = mesh.positions.clone();
        colors = vertex_colors;
        for face in &mesh.faces {
            face_indices.push(face.indices.clone());
        }
    }
    let mut text = String::new();
    text.push_str("ply\nformat ascii 1.0\ncomment created by Easy MCP\n");
    text.push_str(&format!("element vertex {}\n", positions.len()));
    text.push_str("property double x\nproperty double y\nproperty double z\n");
    if complete_uvs {
        text.push_str("property float s\nproperty float t\n");
    }
    text.push_str("property uchar red\nproperty uchar green\nproperty uchar blue\nproperty uchar alpha\n");
    text.push_str(&format!("element face {}\n", face_indices.len()));
    text.push_str("property list uchar int vertex_indices\nend_header\n");
    for (index, (position, color)) in positions.iter().zip(colors.iter()).enumerate() {
        text.push_str(&format!("{:.6} {:.6} {:.6}", position.x, position.y, position.z));
        if complete_uvs {
            let uv = uvs[index];
            // Back to the usual bottom-up t.
            text.push_str(&format!(" {:.6} {:.6}", uv[0], 1.0 - uv[1]));
        }
        text.push_str(&format!(" {} {} {} {}\n", color[0], color[1], color[2], color[3]));
    }
    for indices in &face_indices {
        text.push_str(&format!("{}", indices.len()));
        for index in indices {
            text.push_str(&format!(" {index}"));
        }
        text.push('\n');
    }
    text
}

fn save_ply_file(mesh: &Mesh, path: &Path) -> Result<(), String> {
    write_text(path, &save_ply(mesh))
}

// ---------------------------------------------------------------------------------------------
// glTF / GLB
// ---------------------------------------------------------------------------------------------

fn srgb_to_linear(channel: u8) -> f64 {
    let value = channel as f64 / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn embed_texture(
    path: &str,
    buffer: &mut Vec<u8>,
    buffer_views: &mut Vec<Value>,
    images: &mut Vec<Value>,
    textures: &mut Vec<Value>,
    cache: &mut HashMap<String, (usize, bool)>,
) -> Result<(usize, bool), String> {
    if let Some(entry) = cache.get(path) {
        return Ok(*entry);
    }
    let image = image::open(path).map_err(|error| format!("could not read texture {path}: {error}"))?.to_rgba8();
    // A texture with transparent pixels needs a blended material even when the
    // material color itself is opaque.
    let has_alpha = image.pixels().any(|pixel| pixel[3] < 255);
    let png = crate::media::image_tools::encode_png(&image)?;
    while !buffer.len().is_multiple_of(4) {
        buffer.push(0);
    }
    let start = buffer.len();
    buffer.extend_from_slice(&png);
    // Whatever is written next (positions, indices, another texture) must start on a 4-byte
    // boundary, so pad after the PNG - it rarely ends aligned.
    while !buffer.len().is_multiple_of(4) {
        buffer.push(0);
    }
    let view = buffer_views.len();
    buffer_views.push(json!({ "buffer": 0, "byteOffset": start, "byteLength": png.len() }));
    let image_index = images.len();
    images.push(json!({ "bufferView": view, "mimeType": "image/png" }));
    let texture_index = textures.len();
    textures.push(json!({ "sampler": 0, "source": image_index }));
    cache.insert(path.to_string(), (texture_index, has_alpha));
    Ok((texture_index, has_alpha))
}

fn save_gltf(mesh: &Mesh, path: &Path, binary: bool) -> Result<(), String> {
    let views = mesh.triangle_views();
    if views.is_empty() {
        return Err("the mesh has no triangles to export".into());
    }
    let normals = mesh.vertex_normals();
    let mut buffer: Vec<u8> = Vec::new();
    let mut buffer_views: Vec<Value> = Vec::new();
    let mut accessors: Vec<Value> = Vec::new();
    let mut primitives: Vec<Value> = Vec::new();
    let mut images_json: Vec<Value> = Vec::new();
    let mut textures_json: Vec<Value> = Vec::new();
    let mut texture_indices: HashMap<String, (usize, bool)> = HashMap::new();
    let mut by_material: HashMap<usize, Vec<crate::media::mesh::TriangleView>> = HashMap::new();
    for view in views {
        by_material.entry(view.material).or_default().push(view);
    }
    let mut materials_json: Vec<Value> = Vec::new();
    let mut material_indices: HashMap<usize, usize> = HashMap::new();
    let mut sorted: Vec<(usize, Vec<crate::media::mesh::TriangleView>)> = by_material.into_iter().collect();
    sorted.sort_by_key(|(material, _)| *material);
    for (material, triangles) in sorted {
        let has_uvs = triangles.iter().all(|triangle| triangle.texcoords.iter().all(Option::is_some));
        let mut unique: HashMap<(u32, u64, u64), u32> = HashMap::new();
        let mut original: Vec<u32> = Vec::new();
        let mut uv_list: Vec<[f64; 2]> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        for triangle in &triangles {
            for corner in 0..3 {
                let position_index = triangle.indices[corner];
                let uv = triangle.texcoords[corner].unwrap_or([0.0, 0.0]);
                let key = (position_index, uv[0].to_bits(), uv[1].to_bits());
                let next = unique.len() as u32;
                let mapped = *unique.entry(key).or_insert(next);
                if mapped == next {
                    original.push(position_index);
                    uv_list.push(uv);
                }
                indices.push(mapped);
            }
        }

        let position_bytes_start = buffer.len();
        for index in &original {
            let position = mesh.positions[*index as usize];
            for value in [position.x as f32, position.y as f32, position.z as f32] {
                buffer.extend_from_slice(&value.to_le_bytes());
            }
        }
        let position_view = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": position_bytes_start,
            "byteLength": buffer.len() - position_bytes_start,
            "target": 34962,
        }));
        while !buffer.len().is_multiple_of(4) {
            buffer.push(0);
        }
        let (min, max) = {
            let mut min = [f64::INFINITY; 3];
            let mut max = [f64::NEG_INFINITY; 3];
            for index in &original {
                let position = mesh.positions[*index as usize];
                for (axis, value) in [position.x, position.y, position.z].into_iter().enumerate() {
                    min[axis] = min[axis].min(value);
                    max[axis] = max[axis].max(value);
                }
            }
            (min, max)
        };
        let position_accessor = accessors.len();
        accessors.push(json!({
            "bufferView": position_view,
            "componentType": 5126,
            "count": original.len(),
            "type": "VEC3",
            "min": [min[0] as f32, min[1] as f32, min[2] as f32],
            "max": [max[0] as f32, max[1] as f32, max[2] as f32],
        }));

        let normal_bytes_start = buffer.len();
        for index in &original {
            let normal = normals[*index as usize];
            for value in [normal.x as f32, normal.y as f32, normal.z as f32] {
                buffer.extend_from_slice(&value.to_le_bytes());
            }
        }
        let normal_view = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": normal_bytes_start,
            "byteLength": buffer.len() - normal_bytes_start,
            "target": 34962,
        }));
        while !buffer.len().is_multiple_of(4) {
            buffer.push(0);
        }
        let normal_accessor = accessors.len();
        accessors.push(json!({
            "bufferView": normal_view,
            "componentType": 5126,
            "count": original.len(),
            "type": "VEC3",
        }));

        let texcoord_accessor = if has_uvs {
            let start = buffer.len();
            for uv in &uv_list {
                buffer.extend_from_slice(&(uv[0] as f32).to_le_bytes());
                buffer.extend_from_slice(&(uv[1] as f32).to_le_bytes());
            }
            let view = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": start,
                "byteLength": buffer.len() - start,
                "target": 34962,
            }));
            while !buffer.len().is_multiple_of(4) {
                buffer.push(0);
            }
            let accessor = accessors.len();
            accessors.push(json!({
                "bufferView": view,
                "componentType": 5126,
                "count": uv_list.len(),
                "type": "VEC2",
            }));
            Some(accessor)
        } else {
            None
        };

        let index_bytes_start = buffer.len();
        for index in &indices {
            buffer.extend_from_slice(&index.to_le_bytes());
        }
        let index_view = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": index_bytes_start,
            "byteLength": buffer.len() - index_bytes_start,
            "target": 34963,
        }));
        while !buffer.len().is_multiple_of(4) {
            buffer.push(0);
        }
        let index_accessor = accessors.len();
        accessors.push(json!({
            "bufferView": index_view,
            "componentType": 5125,
            "count": indices.len(),
            "type": "SCALAR",
        }));

        let color = mesh.material_color(material);
        let material_index = if let Some(index) = material_indices.get(&material) {
            *index
        } else {
            let index = materials_json.len();
            let mut alpha_blend = color[3] < 255;
            let mut entry = json!({
                "name": mesh.materials.get(material).map(|material| material.name.clone()).unwrap_or_else(|| format!("mat{material}")),
                "pbrMetallicRoughness": {
                    "baseColorFactor": [
                        srgb_to_linear(color[0]),
                        srgb_to_linear(color[1]),
                        srgb_to_linear(color[2]),
                        color[3] as f64 / 255.0
                    ],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.8
                },
                "doubleSided": true,
            });
            if let Some(texture) = mesh.materials.get(material).and_then(|material| material.texture.clone()) {
                let (texture_index, texture_has_alpha) = embed_texture(
                    &texture,
                    &mut buffer,
                    &mut buffer_views,
                    &mut images_json,
                    &mut textures_json,
                    &mut texture_indices,
                )?;
                // Only the texture may have alpha: the material still has to blend.
                alpha_blend |= texture_has_alpha;
                entry["pbrMetallicRoughness"]["baseColorTexture"] = json!({ "index": texture_index });
            }
            entry["alphaMode"] = json!(if alpha_blend { "BLEND" } else { "OPAQUE" });
            materials_json.push(entry);
            material_indices.insert(material, index);
            index
        };
        let mut primitive = json!({
            "attributes": { "POSITION": position_accessor, "NORMAL": normal_accessor },
            "indices": index_accessor,
            "material": material_index,
            "mode": 4,
        });
        if let Some(accessor) = texcoord_accessor {
            primitive["attributes"]["TEXCOORD_0"] = json!(accessor);
        }
        primitives.push(primitive);
    }
    let mut document = json!({
        "asset": { "version": "2.0", "generator": "easy-mcp" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "name": "easy-mcp", "primitives": primitives }],
        "materials": materials_json,
        "accessors": accessors,
        "bufferViews": buffer_views,
        "buffers": [{ "byteLength": buffer.len() }],
    });
    if !textures_json.is_empty() {
        document["samplers"] = json!([{ "magFilter": 9728, "minFilter": 9728, "wrapS": 10497, "wrapT": 10497 }]);
        document["images"] = Value::Array(images_json);
        document["textures"] = Value::Array(textures_json);
    }
    if !binary {
        document["buffers"][0]["uri"] = json!(format!(
            "data:application/octet-stream;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&buffer)
        ));
        let text = serde_json::to_string_pretty(&document).map_err(|error| error.to_string())?;
        return write_text(path, &text);
    }
    let mut json_bytes = serde_json::to_vec(&document).map_err(|error| error.to_string())?;
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }
    let mut bin = buffer;
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut bytes = Vec::with_capacity(total);
    bytes.extend_from_slice(b"glTF");
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&(total as u32).to_le_bytes());
    bytes.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"JSON");
    bytes.extend_from_slice(&json_bytes);
    bytes.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"BIN\0");
    bytes.extend_from_slice(&bin);
    write_bytes(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::uv::{self, UnwrapOptions};
    use image::{Rgba, RgbaImage};

    fn textured_cube(texture: &str) -> Mesh {
        let mut cube = crate::media::mesh::cube(Vec3::splat(2.0), [255, 255, 255, 255]);
        uv::unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        uv::assign_texture(&mut cube, texture, None, None).unwrap();
        cube
    }

    #[test]
    fn obj_round_trip_keeps_uvs_and_texture() {
        let dir = std::env::temp_dir();
        let texture = dir.join(format!("easy_mcp_obj_tex_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(2, 2, Rgba([1, 2, 3, 255])), &texture).unwrap();
        let obj = dir.join(format!("easy_mcp_roundtrip_{}.obj", std::process::id()));
        save(&textured_cube(&texture.to_string_lossy()), &obj, &serde_json::json!({})).unwrap();
        let loaded = load(&obj).unwrap();
        assert!(!loaded.texcoords.is_empty());
        assert!(loaded.faces.iter().all(|face| face.texcoords.is_some()));
        assert!(loaded.materials.iter().any(|material| material.texture.is_some()));
        let _ = std::fs::remove_file(&obj);
        let _ = std::fs::remove_file(obj.with_extension("mtl"));
        let _ = std::fs::remove_file(texture);
    }

    #[test]
    fn obj_round_trip_keeps_material_names() {
        let dir = std::env::temp_dir();
        let obj = dir.join(format!("easy_mcp_names_{}.obj", std::process::id()));
        let mut mesh = crate::media::mesh::cube(Vec3::splat(1.0), [10, 20, 30, 255]);
        mesh.materials[0].name = "body".into();
        let pane = mesh.add_material_named("pane", [200, 100, 50, 255], None);
        mesh.faces[0].material = pane;
        save(&mesh, &obj, &serde_json::json!({})).unwrap();
        let loaded = load(&obj).unwrap();
        assert!(loaded.materials.iter().any(|material| material.name == "body"));
        assert!(loaded.materials.iter().any(|material| material.name == "pane"));
        let _ = std::fs::remove_file(&obj);
        let _ = std::fs::remove_file(obj.with_extension("mtl"));
    }

    #[test]
    fn obj_export_writes_normals_when_asked() {
        let dir = std::env::temp_dir();
        let obj = dir.join(format!("easy_mcp_normals_{}.obj", std::process::id()));
        let cube = crate::media::mesh::cube(Vec3::splat(2.0), [200, 200, 200, 255]);
        save(&cube, &obj, &serde_json::json!({ "normals": "flat" })).unwrap();
        let flat = read_text(&obj).unwrap();
        assert_eq!(flat.lines().filter(|line| line.starts_with("vn ")).count(), cube.faces.len());
        assert!(flat.lines().filter(|line| line.starts_with("f ")).all(|line| line.matches('/').count() >= 2));
        save(&cube, &obj, &serde_json::json!({ "normals": "smooth" })).unwrap();
        let smooth = read_text(&obj).unwrap();
        assert_eq!(smooth.lines().filter(|line| line.starts_with("vn ")).count(), cube.positions.len());
        let _ = std::fs::remove_file(&obj);
        let _ = std::fs::remove_file(obj.with_extension("mtl"));
    }

    #[test]
    fn compaction_drops_unused_and_duplicate_texcoords() {
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::default(), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)];
        mesh.texcoords = vec![[0.0, 0.0], [0.0, 0.0], [1.0, 1.0], [0.5, 0.5]];
        mesh.add_face_uv(vec![0, 1, 2], vec![0, 1, 2], 0);
        assert_eq!(mesh.compact_texcoords(), 2);
        assert_eq!(mesh.texcoords, vec![[0.0, 0.0], [1.0, 1.0]]);
        assert_eq!(mesh.faces[0].texcoords, Some(vec![0, 0, 1]));
    }

    #[test]
    fn ply_round_trip_keeps_uvs() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("easy_mcp_roundtrip_{}.ply", std::process::id()));
        let mut cube = crate::media::mesh::cube(Vec3::splat(2.0), [40, 80, 120, 255]);
        uv::unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        save(&cube, &path, &serde_json::json!({})).unwrap();
        let loaded = load(&path).unwrap();
        assert!(!loaded.texcoords.is_empty());
        assert!(loaded.faces.iter().any(|face| face.texcoords.is_some()));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn gltf_embeds_the_texture() {
        let dir = std::env::temp_dir();
        let texture = dir.join(format!("easy_mcp_gltf_tex_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 4, Rgba([200, 30, 90, 255])), &texture).unwrap();
        let path = dir.join(format!("easy_mcp_roundtrip_{}.gltf", std::process::id()));
        save(&textured_cube(&texture.to_string_lossy()), &path, &serde_json::json!({})).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["images"].as_array().unwrap().len(), 1);
        assert_eq!(value["textures"].as_array().unwrap().len(), 1);
        assert!(value["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"].is_object());
        assert!(value["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"].is_number());
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(texture);
    }

    #[test]
    fn gltf_accessors_stay_aligned_after_an_embedded_texture() {
        let dir = std::env::temp_dir();
        let texture = dir.join(format!("easy_mcp_gltf_align_tex_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(3, 3, Rgba([10, 20, 30, 255])), &texture).unwrap();
        // A second material sorts after the textured one, so its accessors are written
        // after the embedded PNG.
        let mut mesh = textured_cube(&texture.to_string_lossy());
        let plain = mesh.add_material([10, 20, 30, 255]);
        mesh.faces[0].material = plain;
        let path = dir.join(format!("easy_mcp_gltf_align_{}.gltf", std::process::id()));
        save(&mesh, &path, &serde_json::json!({})).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let views = value["bufferViews"].as_array().unwrap();
        let mut checked = 0;
        for accessor in value["accessors"].as_array().unwrap() {
            let view = &views[accessor["bufferView"].as_u64().unwrap() as usize];
            let offset = view["byteOffset"].as_u64().unwrap();
            assert_eq!(offset % 4, 0, "accessor starts at unaligned offset {offset}");
            checked += 1;
        }
        assert!(checked >= 8, "only {checked} accessors?");
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(texture);
    }

    #[test]
    fn ply_faces_with_out_of_range_indices_are_dropped() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("easy_mcp_bad_indices_{}.ply", std::process::id()));
        let text = concat!(
            "ply\nformat ascii 1.0\n",
            "element vertex 3\nproperty float x\nproperty float y\nproperty float z\n",
            "element face 2\nproperty list uchar int vertex_indices\nend_header\n",
            "0 0 0\n1 0 0\n0 1 0\n",
            "3 0 1 2\n",
            "3 0 1 99\n",
        );
        std::fs::write(&path, text).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.faces.len(), 1);
        assert_eq!(loaded.faces[0].indices, vec![0, 1, 2]);
        // The dropped face cannot poison the derived values either.
        assert!(loaded.volume().is_finite());
        assert!(loaded.surface_area().is_finite());
        let _ = std::fs::remove_file(path);
    }

    fn temp_tree(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("easy_mcp_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn first_texture(mesh: &Mesh) -> Option<String> {
        mesh.materials.iter().find_map(|material| material.texture.clone())
    }

    fn as_slashes(path: &str) -> String {
        path.replace('\\', "/")
    }

    #[test]
    fn obj_texture_falls_back_to_the_texture_root() {
        let root = temp_tree("texture_root");
        let models = root.join("models");
        let textures = root.join("textures");
        std::fs::create_dir_all(&textures).unwrap();
        std::fs::write(textures.join("stone.png"), b"png").unwrap();
        write(&models.join("crate.mtl"), "newmtl body\nKd 1 1 1\nmap_Kd textures/stone.png\n");
        write(&models.join("crate.obj"), "mtllib crate.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl body\nf 1 2 3\n");
        let options = serde_json::json!({ "texture_root": root.to_string_lossy() });
        let mesh = load_with(&models.join("crate.obj"), &options).unwrap();
        let texture = first_texture(&mesh).expect("the texture root should answer");
        assert!(as_slashes(&texture).ends_with("textures/stone.png"), "{texture}");
        // Without the root the reference stays in the MTL folder, as before.
        let mesh = load(&models.join("crate.obj")).unwrap();
        let texture = first_texture(&mesh).expect("the local reference is kept");
        assert!(as_slashes(&texture).ends_with("models/textures/stone.png"), "{texture}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn obj_texture_prefers_the_mtl_folder() {
        let root = temp_tree("texture_local");
        let models = root.join("models");
        let textures = root.join("textures");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::create_dir_all(&textures).unwrap();
        std::fs::write(models.join("stone.png"), b"local").unwrap();
        std::fs::write(textures.join("stone.png"), b"root").unwrap();
        write(&models.join("crate.mtl"), "newmtl body\nmap_Kd stone.png\n");
        write(&models.join("crate.obj"), "mtllib crate.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl body\nf 1 2 3\n");
        let options = serde_json::json!({ "texture_root": textures.to_string_lossy() });
        let mesh = load_with(&models.join("crate.obj"), &options).unwrap();
        let texture = first_texture(&mesh).expect("texture");
        assert!(as_slashes(&texture).ends_with("models/stone.png"), "{texture}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn obj_texture_does_not_escape_the_texture_root() {
        let root = temp_tree("texture_escape");
        let models = root.join("models");
        let textures = root.join("textures");
        std::fs::create_dir_all(&textures).unwrap();
        std::fs::write(root.join("secret.png"), b"secret").unwrap();
        write(&models.join("crate.mtl"), "newmtl body\nmap_Kd ../secret.png\n");
        write(&models.join("crate.obj"), "mtllib crate.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl body\nf 1 2 3\n");
        let options = serde_json::json!({ "texture_root": textures.to_string_lossy() });
        let mesh = load_with(&models.join("crate.obj"), &options).unwrap();
        assert!(mesh.materials.iter().all(|material| material.texture.is_none()), "{:?}", first_texture(&mesh));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn obj_import_welds_duplicate_vertices() {
        let root = temp_tree("obj_weld");
        let path = root.join("quad.obj");
        write(
            &path,
            concat!(
                "mtllib quad.mtl\n",
                "v 0 0 0\nv 1 0 0\nv 1 1 0\n",
                "v 0 0 0\nv 1 1 0\nv 0 1 0\n",
                "vt 0 0\nvt 1 0\nvt 1 1\n",
                "vt 0 0\nvt 1 1\nvt 0 1\n",
                "usemtl red\nf 1/1 2/2 3/3\n",
                "usemtl blue\nf 4/4 5/5 6/6\n",
            ),
        );
        write(&root.join("quad.mtl"), "newmtl red\nKd 1 0 0\nnewmtl blue\nKd 0 0 1\n");
        let mesh = load(&path).unwrap();
        // The two triangles shared a diagonal, but each wrote its own corners: welded to one quad.
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.faces.len(), 2);
        assert!(mesh.faces.iter().all(|face| face.texcoords.as_ref().map(Vec::len) == Some(3)));
        assert!(mesh.materials.iter().any(|material| material.name == "red"));
        assert!(mesh.materials.iter().any(|material| material.name == "blue"));
        let unwelded = load_with(&path, &serde_json::json!({ "weld": false })).unwrap();
        assert_eq!(unwelded.positions.len(), 6);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ply_import_welds_duplicate_vertices() {
        let root = temp_tree("ply_weld");
        let path = root.join("quad.ply");
        write(
            &path,
            concat!(
                "ply\nformat ascii 1.0\n",
                "element vertex 6\n",
                "property float x\nproperty float y\nproperty float z\n",
                "property float s\nproperty float t\n",
                "element face 2\nproperty list uchar int vertex_indices\nend_header\n",
                "0 0 0 0 0\n1 0 0 1 0\n1 1 0 1 1\n",
                "0 0 0 0 0\n1 1 0 1 1\n0 1 0 0 1\n",
                "3 0 1 2\n3 3 4 5\n",
            ),
        );
        let mesh = load(&path).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.faces.len(), 2);
        assert_eq!(mesh.texcoords.len(), 6);
        assert!(mesh.faces.iter().all(|face| face.texcoords.as_ref().map(Vec::len) == Some(3)));
        let unwelded = load_with(&path, &serde_json::json!({ "weld": false })).unwrap();
        assert_eq!(unwelded.positions.len(), 6);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stl_import_welds_unless_disabled() {
        let root = temp_tree("stl_weld");
        let path = root.join("quad.stl");
        let quad = crate::media::mesh::plane(1.0, 1.0, 1, 1, [200, 200, 200, 255]);
        save(&quad, &path, &serde_json::json!({ "stl_ascii": false })).unwrap();
        // Two triangles written as six vertices: welded back to the four corners.
        let welded = load(&path).unwrap();
        assert_eq!(welded.positions.len(), 4);
        let kept = load_with(&path, &serde_json::json!({ "weld": false })).unwrap();
        assert_eq!(kept.positions.len(), 6);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn texture_root_cannot_escape_the_path_policy() {
        let root = temp_tree("texture_root_denied");
        let models = root.join("models");
        write(&models.join("crate.mtl"), "newmtl body\nmap_Kd stone.png\n");
        write(&models.join("crate.obj"), "mtllib crate.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl body\nf 1 2 3\n");
        // The state folder is refused by the path policy, so the raw text must not be kept.
        let state = crate::config::config_dir();
        let options = serde_json::json!({ "texture_root": state.to_string_lossy() });
        let error = load_with(&models.join("crate.obj"), &options).unwrap_err();
        assert!(error.contains("texture_root"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ply_vertex_list_properties_do_not_desync() {
        let root = temp_tree("ply_list");
        let path = root.join("list.ply");
        write(
            &path,
            concat!(
                "ply\nformat ascii 1.0\n",
                "element vertex 1\n",
                "property float x\nproperty float y\nproperty float z\n",
                "property list uchar int extra\n",
                "property uchar red\nproperty uchar green\nproperty uchar blue\n",
                "element face 1\nproperty list uchar int vertex_indices\nend_header\n",
                "0 0 0 2 7 8 128 0 0\n",
                "3 0 0 0\n",
            ),
        );
        let mesh = load(&path).unwrap();
        // Reading the list as one value would have taken 2 as red.
        assert_eq!(mesh.materials[0].color, [128, 0, 0, 255]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ply_float_colors_are_scaled_from_0_1() {
        let root = temp_tree("ply_float_color");
        let path = root.join("color.ply");
        write(
            &path,
            concat!(
                "ply\nformat ascii 1.0\n",
                "element vertex 3\n",
                "property float x\nproperty float y\nproperty float z\n",
                "property float red\nproperty float green\nproperty float blue\n",
                "element face 1\nproperty list uchar int vertex_indices\nend_header\n",
                "0 0 0 1.0 0.5 0.0\n1 0 0 1.0 0.5 0.0\n0 1 0 1.0 0.5 0.0\n",
                "3 0 1 2\n",
            ),
        );
        let mesh = load(&path).unwrap();
        assert_eq!(mesh.materials[0].color, [255, 128, 0, 255]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ply_export_splits_uv_seams_and_omits_partial_uvs() {
        let mut mesh = Mesh::new();
        mesh.positions = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
        ];
        mesh.texcoords = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.25, 0.75]];
        mesh.add_face_uv(vec![0, 1, 2], vec![0, 1, 2], 0);
        // Position 1 appears with UV 1 on the first face and UV 3 on the second.
        mesh.add_face_uv(vec![1, 3, 2], vec![3, 2, 1], 0);
        let root = temp_tree("ply_seam");
        let path = root.join("seam.ply");
        write(&path, &save_ply(&mesh));
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.faces.len(), 2);
        let uv_of = |mesh: &Mesh, face: usize, corner: usize| {
            let index = mesh.faces[face].texcoords.as_ref().unwrap()[corner] as usize;
            mesh.texcoords[index]
        };
        // The seam keeps both UVs instead of collapsing them to the first one.
        assert_eq!(uv_of(&loaded, 0, 1), [1.0, 0.0]);
        let seam = uv_of(&loaded, 1, 0);
        assert!((seam[0] - 0.25).abs() < 1e-6 && (seam[1] - 0.75).abs() < 1e-6, "{seam:?}");
        // One face without UVs: no s/t at all, instead of fabricated (0, 0).
        mesh.faces[1].texcoords = None;
        let text = save_ply(&mesh);
        assert!(!text.contains("property float s"));
        // ...and the vertices are still written (no texcoord column desync).
        write(&path, &text);
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.positions.len(), mesh.positions.len());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ply_writer_never_emits_more_than_255_corners() {
        let mut mesh = Mesh::new();
        let mut indices = Vec::new();
        for index in 0..300 {
            let angle = index as f64 / 300.0 * std::f64::consts::TAU;
            indices.push(mesh.add_vertex(Vec3::new(angle.cos(), 0.0, angle.sin())));
        }
        mesh.add_face(indices, 0);
        let text = save_ply(&mesh);
        let lines: Vec<&str> = text.lines().collect();
        let header_end = lines.iter().position(|line| *line == "end_header").unwrap();
        let vertex_count: usize = lines[..header_end]
            .iter()
            .find_map(|line| line.strip_prefix("element vertex "))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for line in &lines[header_end + 1 + vertex_count..] {
            let count: usize = line.split_whitespace().next().unwrap().parse().unwrap();
            assert!(count <= 255, "{count}");
        }
    }

    #[test]
    fn the_weld_tolerance_is_capped() {
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1e9, 0.0, 0.0)];
        // extent * 1e-9 would be 1.0 here; the cap keeps it a coincidence tolerance.
        assert_eq!(weld_tolerance(&mesh), 1e-6);
        mesh.positions = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)];
        assert!(weld_tolerance(&mesh) <= 1e-9);
    }

    #[test]
    fn gltf_alpha_mode_follows_the_texture() {
        let dir = std::env::temp_dir();
        let opaque = dir.join(format!("easy_mcp_gltf_opaque_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 4, Rgba([200, 30, 90, 255])), &opaque).unwrap();
        let transparent = dir.join(format!("easy_mcp_gltf_alpha_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 4, Rgba([200, 30, 90, 0])), &transparent).unwrap();
        for (texture, expected) in [(&opaque, "OPAQUE"), (&transparent, "BLEND")] {
            let path = dir.join(format!("easy_mcp_gltf_alpha_{}.gltf", std::process::id()));
            save(&textured_cube(&texture.to_string_lossy()), &path, &serde_json::json!({})).unwrap();
            let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(value["materials"][0]["alphaMode"], expected);
            let _ = std::fs::remove_file(path);
        }
        let _ = std::fs::remove_file(opaque);
        let _ = std::fs::remove_file(transparent);
    }
}
