//! Minecraft model workflows: a resource-pack bundle, a model linter and display-pose renders.
//!
//! A Java item model is a JSON file plus a texture, and optionally an OBJ/MTL pair whose
//! material names the JSON's `textures` map explains. These tools keep the three in sync: the
//! bundle writes the whole layout, the lint reports what does not line up, and the pose render
//! shows the model through the `display` transforms the game applies.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage};
use serde_json::{json, Map, Value};

use crate::media::blockbench;
use crate::media::image_tools::{draw_text_block, encode_png, optional_bool, optional_color, optional_f64, optional_str, optional_u32, required_str};
use crate::media::mesh::Mesh;
use crate::media::mesh_io;
use crate::media::paths;
use crate::media::render::{self, RenderOptions};
use crate::media::vecmath::Vec3;
use crate::providers::ToolOutput;

// ---------------------------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------------------------

fn vector(entry: &Value, key: &str, default: Vec3) -> Vec3 {
    entry.get(key).map(|value| Vec3::from_json(value, default)).unwrap_or(default)
}

/// A name used as a file/folder component: letters, digits, `_`, `-` and `.` survive, the rest
/// becomes `_`. A sanitized name cannot climb out of the output folder.
fn safe_name(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' || character == '.' {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|character| character == '.' || character == '_');
    if trimmed.is_empty() {
        "model".into()
    } else {
        trimmed.to_string()
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    paths::ensure_parent(path)?;
    std::fs::write(path, bytes).map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// A file/folder name that is also a valid resource location: Minecraft only accepts
/// lowercase `[a-z0-9_-]`, so the sanitized name is lowercased too.
fn resource_name(value: &str) -> String {
    safe_name(value).to_ascii_lowercase()
}

// ---------------------------------------------------------------------------------------------
// mc_export_bundle
// ---------------------------------------------------------------------------------------------

/// A Java model generated from cube-shaped parts, using the classic box UVs.
fn generated_model(mesh: &Mesh, texture_size: (u32, u32), namespace: &str, name: &str) -> Result<Value, String> {
    let boxes = blockbench::detect_boxes(mesh);
    if boxes.is_empty() {
        return Err("no cube-shaped parts found - a Minecraft Java model only holds axis-aligned cubes; pass a model json instead".into());
    }
    let mut elements = Vec::new();
    for (index, detected) in boxes.iter().enumerate() {
        let mut faces = Map::new();
        for (face_index, direction) in &detected.faces {
            let mut entry = json!({ "texture": "#0" });
            if let Some(uv) = blockbench::face_uv_pixels(mesh, *face_index, texture_size) {
                entry["uv"] = json!([uv[0], uv[1], uv[2], uv[3]]);
            }
            faces.insert(direction.to_string(), entry);
        }
        elements.push(json!({
            "name": format!("cube{index}"),
            "from": [detected.bounds.min.x, detected.bounds.min.y, detected.bounds.min.z],
            "to": [detected.bounds.max.x, detected.bounds.max.y, detected.bounds.max.z],
            "faces": faces,
        }));
    }
    let resource = format!("{namespace}:item/{name}");
    Ok(json!({
        "credit": format!("{name} - made with Easy MCP"),
        "texture_size": [texture_size.0, texture_size.1],
        "textures": { "0": resource, "particle": resource },
        "elements": elements,
    }))
}

/// Make sure every material the OBJ writes has a key in the generated model's texture map -
/// that is the link Minecraft (and the linter) follows from `usemtl` to an image.
fn cover_materials(model: &mut Value, mesh: &Mesh, resource: &str) -> Result<(), String> {
    let object = model.as_object_mut().ok_or("the model json must be an object")?;
    let textures = object.entry("textures").or_insert_with(|| json!({}));
    if !textures.is_object() {
        *textures = json!({});
    }
    let map = textures.as_object_mut().ok_or("the model's textures field must be an object")?;
    for material in &mesh.materials {
        map.entry(material.name.clone()).or_insert_with(|| json!(resource));
    }
    map.entry("0".to_string()).or_insert_with(|| json!(resource));
    map.entry("particle".to_string()).or_insert_with(|| json!(resource));
    Ok(())
}

/// The texture key an OBJ material should carry: its own name when the model has it, else the
/// model's single/main texture - so `usemtl` always names something the JSON explains.
fn texture_key(model: &Value, material: &str) -> String {
    let Some(textures) = model.get("textures").and_then(Value::as_object) else { return material.to_string() };
    if textures.contains_key(material) {
        return material.to_string();
    }
    let keys: Vec<&String> = textures.keys().filter(|key| key.as_str() != "particle").collect();
    if keys.len() == 1 {
        return keys[0].to_string();
    }
    if textures.contains_key("0") {
        return "0".to_string();
    }
    keys.first().map(|key| key.to_string()).unwrap_or_else(|| material.to_string())
}

pub fn bundle(args: &Value) -> Result<ToolOutput, String> {
    let mesh_path = paths::resolve(required_str(args, "path")?)?;
    let output_root = paths::resolve(required_str(args, "output")?)?;
    let namespace = resource_name(optional_str(args, "namespace").unwrap_or("minecraft"));
    let name = resource_name(optional_str(args, "name").unwrap_or_else(|| {
        mesh_path.file_stem().and_then(|value| value.to_str()).unwrap_or("model")
    }));
    let texture_path = optional_str(args, "texture").map(paths::resolve).transpose()?;
    let model_path = optional_str(args, "model").map(paths::resolve).transpose()?;
    let overwrite = optional_bool(args, "overwrite", false);
    let mesh = mesh_io::load(&mesh_path)?;
    let resource = format!("{namespace}:item/{name}");
    let texture_size = blockbench::texture_size(args, texture_path.as_deref().and_then(|path| path.to_str()));

    // A given model is written back exactly as it was handed in; only a generated one is ours
    // to shape. The OBJ (which the bundle does rewrite) is aligned to it instead.
    let (model, model_text) = match &model_path {
        Some(path) => {
            let text = std::fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
            let value: Value = serde_json::from_str(&text).map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
            (value, text)
        }
        None => {
            let mut value = generated_model(&mesh, texture_size, &namespace, &name)?;
            cover_materials(&mut value, &mesh, &resource)?;
            let text = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())? + "\n";
            (value, text)
        }
    };
    if !model.is_object() {
        return Err("the model json must be an object".into());
    }

    let models_dir = output_root.join("assets").join(&namespace).join("models").join("item");
    let textures_dir = output_root.join("assets").join(&namespace).join("textures").join("item");
    let model_target = models_dir.join(format!("{name}.json"));
    let texture_target = textures_dir.join(format!("{name}.png"));
    let wants_obj = mesh_path.extension().and_then(|value| value.to_str()).map(|value| value.eq_ignore_ascii_case("obj")).unwrap_or(false)
        || optional_bool(args, "obj", false);
    let obj_target = models_dir.join(format!("{name}.obj"));
    let mtl_target = models_dir.join(format!("{name}.mtl"));

    // Never overwrite silently: every target is checked before the first byte is written.
    let mut targets = vec![model_target.clone()];
    if texture_path.is_some() {
        targets.push(texture_target.clone());
    }
    if wants_obj {
        targets.push(obj_target.clone());
        targets.push(mtl_target.clone());
    }
    if !overwrite {
        let existing: Vec<String> = targets.iter().filter(|path| path.exists()).map(|path| path.display().to_string()).collect();
        if !existing.is_empty() {
            return Err(format!("refusing to overwrite {} - pass \"overwrite\": true to replace", existing.join(", ")));
        }
    }

    let mut written: Vec<PathBuf> = Vec::new();
    write_file(&model_target, model_text.as_bytes())?;
    written.push(model_target);
    if let Some(texture_path) = &texture_path {
        let texture = image::open(texture_path).map_err(|error| format!("could not read {}: {error}", texture_path.display()))?.to_rgba8();
        write_file(&texture_target, &encode_png(&texture)?)?;
        written.push(texture_target);
    }
    if wants_obj {
        let mut obj_mesh = mesh.clone();
        // The MTL is the OBJ's link to the texture: every material points at the item texture,
        // and its name is a key the model's texture map explains.
        for material in &mut obj_mesh.materials {
            material.name = texture_key(&model, &material.name);
            material.texture = Some(resource.clone());
        }
        let options = json!({
            "mtllib": resource,
            "texture_path": resource,
            "flip_v": true,
            "normals": "flat",
            "write_mtl": true,
            "copy_textures": false,
        });
        mesh_io::save(&obj_mesh, &obj_target, &options)?;
        written.push(obj_target);
        written.push(mtl_target);
    }

    let relative: Vec<String> = written
        .iter()
        .map(|path| path.strip_prefix(&output_root).unwrap_or(path.as_path()).display().to_string())
        .collect();
    let mut summary = format!("Wrote {} file(s) for {resource} under {}\n", written.len(), output_root.display());
    for line in &relative {
        summary.push_str(&format!("  {line}\n"));
    }
    Ok(ToolOutput::text(summary.trim_end()).with_structured(json!({
        "root": output_root.display().to_string(),
        "resource": resource,
        "namespace": namespace,
        "name": name,
        "files": relative,
        "texture_size": [texture_size.0, texture_size.1],
    })))
}

// ---------------------------------------------------------------------------------------------
// mc_model_lint
// ---------------------------------------------------------------------------------------------

/// Follow `#name` references in a texture map to the value that names a file.
fn resolve_reference<'a>(textures: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    let mut current = key.trim_start_matches('#').to_string();
    for _ in 0..8 {
        let value = textures
            .get(&current)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("texture reference '#{current}' is not defined"))?;
        if let Some(next) = value.strip_prefix('#') {
            current = next.to_string();
        } else {
            return Ok(value);
        }
    }
    Err(format!("texture reference '#{key}' loops"))
}

/// The resource-pack root a model lives in: the folder above `assets`, when there is one.
fn pack_root(model_path: &Path) -> PathBuf {
    let mut current = model_path.parent();
    while let Some(directory) = current {
        if directory.file_name().map(|name| name == "assets").unwrap_or(false) {
            return directory.parent().unwrap_or(directory).to_path_buf();
        }
        current = directory.parent();
    }
    model_path.parent().unwrap_or(Path::new(".")).to_path_buf()
}

/// Every place a texture name could point, restricted to the roots it is read from.
fn texture_candidates(roots: &[&Path], value: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push = |root: &Path, relative: &str| {
        let Some(path) = paths::reference(root, relative) else { return };
        if path.extension().is_some() {
            candidates.push(path);
        } else {
            candidates.push(path.with_extension("png"));
            candidates.push(path);
        }
    };
    for root in roots {
        let root = *root;
        if let Some((namespace, path)) = value.split_once(':') {
            push(root, &format!("assets/{namespace}/textures/{path}"));
        }
        push(root, value);
        if let Some(file) = Path::new(value).file_name().and_then(|name| name.to_str()) {
            push(root, file);
        }
    }
    candidates.sort();
    candidates.dedup();
    candidates
}

pub fn lint(args: &Value) -> Result<ToolOutput, String> {
    let mesh_path = paths::resolve(required_str(args, "path")?)?;
    let model_path = paths::resolve(required_str(args, "model")?)?;
    let texture_root = optional_str(args, "texture_root").map(paths::resolve).transpose()?;
    let mesh = mesh_io::load(&mesh_path)?;
    let model = crate::media::model_io::read_model_json(&model_path)?;
    let model_dir = model_path.parent().unwrap_or(Path::new("."));
    let root = pack_root(&model_path);
    let mut roots: Vec<&Path> = vec![model_dir];
    if root.as_path() != model_dir {
        roots.push(root.as_path());
    }
    if let Some(texture_root) = &texture_root {
        roots.push(texture_root.as_path());
    }
    let mut problems: Vec<(&'static str, String)> = Vec::new();

    let textures = model.get("textures").and_then(Value::as_object);
    match textures {
        Some(textures) => {
            // Every material the OBJ names must be explained by the model.
            let texture_names = crate::media::model_io::model_textures(&model);
            let used: BTreeSet<&str> = mesh
                .faces
                .iter()
                .filter_map(|face| mesh.materials.get(face.material))
                .map(|material| material.name.as_str())
                .collect();
            for name in used {
                if !texture_names.contains_key(name) {
                    problems.push(("warning", format!("OBJ material '{name}' has no entry in the model's textures map")));
                }
            }
            // Every texture that is referenced must resolve and exist.
            let mut checked: BTreeSet<String> = BTreeSet::new();
            for key in textures.keys() {
                let value = match resolve_reference(textures, key) {
                    Ok(value) => value,
                    Err(error) => {
                        problems.push(("error", error));
                        continue;
                    }
                };
                if !checked.insert(value.to_string()) {
                    continue;
                }
                let candidates = texture_candidates(&roots, value);
                let found = candidates.iter().find(|path| path.is_file());
                match found {
                    Some(found) => {
                        let found = found.as_path();
                        if let Some((declared_width, declared_height)) = model
                            .get("texture_size")
                            .and_then(Value::as_array)
                            .and_then(|items| Some((items.first()?.as_u64()? as u32, items.get(1)?.as_u64()? as u32)))
                        {
                            match image::image_dimensions(found) {
                                Ok((width, height)) if (width, height) != (declared_width, declared_height) => problems.push((
                                    "warning",
                                    format!(
                                        "texture {} is {width}x{height} but texture_size says {declared_width}x{declared_height}",
                                        found.display()
                                    ),
                                )),
                                Ok(_) => {}
                                Err(error) => problems.push(("warning", format!("could not read image {}: {error}", found.display()))),
                            }
                        }
                    }
                    None => problems.push((
                        "error",
                        format!(
                            "texture '{value}' not found (looked at {})",
                            candidates.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ")
                        ),
                    )),
                }
            }
        }
        None => problems.push(("error", "the model has no textures map".into())),
    }

    // UVs outside 0..1 are not always wrong (tiling textures), but usually are a mistake.
    let outside: Vec<(usize, [f64; 2])> = mesh
        .texcoords
        .iter()
        .enumerate()
        .filter(|(_, uv)| !(uv[0] >= -1e-6 && uv[0] <= 1.0 + 1e-6 && uv[1] >= -1e-6 && uv[1] <= 1.0 + 1e-6))
        .map(|(index, uv)| (index, *uv))
        .collect();
    if !outside.is_empty() {
        let sample = outside
            .iter()
            .take(3)
            .map(|(index, uv)| format!("#{index} [{:.3}, {:.3}]", uv[0], uv[1]))
            .collect::<Vec<_>>()
            .join(", ");
        problems.push(("warning", format!("{} UV coordinate(s) outside 0..1 ({sample})", outside.len())));
    }

    let errors = problems.iter().filter(|(severity, _)| *severity == "error").count();
    let warnings = problems.len() - errors;
    let mut report = if problems.is_empty() {
        format!("{}: no problems", model_path.display())
    } else {
        format!("{}: {} problem(s) ({} error(s), {} warning(s))", model_path.display(), problems.len(), errors, warnings)
    };
    for (severity, message) in &problems {
        report.push_str(&format!("\n{severity}: {message}"));
    }
    Ok(ToolOutput::text(report).with_structured(json!({
        "ok": errors == 0,
        "errors": errors,
        "warnings": warnings,
        "problems": problems.iter().map(|(severity, message)| json!({ "severity": severity, "message": message })).collect::<Vec<_>>(),
        "mesh": mesh_path.display().to_string(),
        "model": model_path.display().to_string(),
    })))
}

// ---------------------------------------------------------------------------------------------
// Display poses
// ---------------------------------------------------------------------------------------------

pub type Matrix = [[f64; 4]; 4];

fn identity() -> Matrix {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    let mut out = [[0.0; 4]; 4];
    for (row, line) in out.iter_mut().enumerate() {
        for (column, cell) in line.iter_mut().enumerate() {
            *cell = (0..4).map(|k| a[row][k] * b[k][column]).sum::<f64>();
        }
    }
    out
}

fn translation(offset: Vec3) -> Matrix {
    let mut matrix = identity();
    matrix[0][3] = offset.x;
    matrix[1][3] = offset.y;
    matrix[2][3] = offset.z;
    matrix
}

fn scaling(scale: Vec3) -> Matrix {
    let mut matrix = identity();
    matrix[0][0] = scale.x;
    matrix[1][1] = scale.y;
    matrix[2][2] = scale.z;
    matrix
}

fn rotation_x(degrees: f64) -> Matrix {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let mut matrix = identity();
    matrix[1][1] = cos;
    matrix[1][2] = -sin;
    matrix[2][1] = sin;
    matrix[2][2] = cos;
    matrix
}

fn rotation_y(degrees: f64) -> Matrix {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let mut matrix = identity();
    matrix[0][0] = cos;
    matrix[0][2] = sin;
    matrix[2][0] = -sin;
    matrix[2][2] = cos;
    matrix
}

fn rotation_z(degrees: f64) -> Matrix {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let mut matrix = identity();
    matrix[0][0] = cos;
    matrix[0][1] = -sin;
    matrix[1][0] = sin;
    matrix[1][1] = cos;
    matrix
}

/// What Minecraft's item transform does: translate (in 1/16 block units), rotate Y then X then
/// Z, then scale.
fn display_matrix(entry: &Value) -> Matrix {
    let offset = vector(entry, "translation", Vec3::default()) / 16.0;
    let rotation = vector(entry, "rotation", Vec3::default());
    let scale = vector(entry, "scale", Vec3::splat(1.0));
    let matrix = multiply(&translation(offset), &rotation_y(rotation.y));
    let matrix = multiply(&matrix, &rotation_x(rotation.x));
    let matrix = multiply(&matrix, &rotation_z(rotation.z));
    multiply(&matrix, &scaling(scale))
}

fn labeled_grid(tiles: &[(String, RgbaImage)], background: [u8; 4]) -> RgbaImage {
    let count = tiles.len().max(1) as u32;
    let columns = ((count as f64).sqrt().ceil() as u32).max(1);
    let rows = count.div_ceil(columns);
    let tile_width = tiles.iter().map(|(_, tile)| tile.width()).max().unwrap_or(1);
    let tile_height = tiles.iter().map(|(_, tile)| tile.height()).max().unwrap_or(1);
    let mut canvas = RgbaImage::from_pixel(tile_width * columns, tile_height * rows, Rgba(background));
    for (index, (label, tile)) in tiles.iter().enumerate() {
        let x = (index as u32 % columns) * tile_width;
        let y = (index as u32 / columns) * tile_height;
        image::imageops::overlay(&mut canvas, tile, x as i64, y as i64);
        draw_text_block(&mut canvas, label, x as i64 + 9, y as i64 + 9, 2, Rgba([0, 0, 0, 200]), 1.0, 0, "left");
        draw_text_block(&mut canvas, label, x as i64 + 8, y as i64 + 8, 2, Rgba([255, 255, 255, 235]), 1.0, 0, "left");
    }
    canvas
}

pub fn display_pose(args: &Value) -> Result<ToolOutput, String> {
    let mesh_path = paths::resolve(required_str(args, "path")?)?;
    let model_path = paths::resolve(required_str(args, "model")?)?;
    let mesh = mesh_io::load(&mesh_path)?;
    let model = crate::media::model_io::read_model_json(&model_path)?;
    let display: HashMap<String, Value> = match crate::media::model_io::model_display(&model) {
        Value::Object(map) => map.into_iter().collect(),
        _ => HashMap::new(),
    };
    if display.is_empty() {
        return Err(format!("{} has no display transforms", model_path.display()));
    }
    let view = match optional_str(args, "view") {
        Some(view) if view == "single" || view == "all" || display.contains_key(view) => view,
        Some(view) => {
            let mut names: Vec<&str> = display.keys().map(String::as_str).collect();
            names.sort();
            return Err(format!("unknown view '{view}' - use single, all or one of: {}", names.join(", ")));
        }
        None => "single",
    };
    let all_names = || {
        let mut names: Vec<String> = display.keys().cloned().collect();
        names.sort();
        names
    };
    let requested: Vec<String> = if view == "all" {
        all_names()
    } else if view != "single" && display.contains_key(view) {
        vec![view.to_string()]
    } else {
        match args.get("poses").or_else(|| args.get("pose")) {
            Some(Value::String(value)) if value.as_str() == "all" => all_names(),
            Some(Value::String(value)) => value.split(',').map(|part| part.trim().to_string()).filter(|part| !part.is_empty()).collect(),
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_string).collect(),
            _ => all_names(),
        }
    };
    // "all" is accepted anywhere in the list, and a name asked for twice is drawn once.
    let mut names: Vec<String> = Vec::new();
    for name in requested {
        if name == "all" {
            for entry in all_names() {
                if !names.contains(&entry) {
                    names.push(entry);
                }
            }
        } else if !names.contains(&name) {
            names.push(name);
        }
    }
    let poses: Vec<(String, Matrix)> = names
        .iter()
        .filter_map(|name| display.get(name).map(|entry| (name.clone(), display_matrix(entry))))
        .collect();
    if poses.is_empty() {
        return Err(format!("none of the requested poses exist in {} (it has: {})", model_path.display(), {
            let mut names: Vec<&str> = display.keys().map(String::as_str).collect();
            names.sort();
            names.join(", ")
        }));
    }

    let width = optional_u32(args, "width", optional_u32(args, "size", 384)).clamp(64, 2048);
    let height = optional_u32(args, "height", optional_u32(args, "size", 384)).clamp(64, 2048);
    let background = optional_color(args, "background", Rgba([24, 24, 32, 255]))?.0;
    let yaw = optional_f64(args, "yaw", 35.0);
    let pitch = optional_f64(args, "pitch", 25.0);
    let zoom = optional_f64(args, "zoom", 1.0);
    let orthographic = optional_bool(args, "orthographic", false);
    let supersample = optional_u32(args, "supersample", 2).clamp(1, 4);
    let options = |matrix: Matrix, width: u32, height: u32| RenderOptions {
        width,
        height,
        yaw,
        pitch,
        zoom,
        orthographic,
        background,
        supersample,
        pose: Some(matrix),
        ..RenderOptions::default()
    };

    let mut result = ToolOutput::text(String::new());
    if view == "all" {
        let columns = ((poses.len() as f64).sqrt().ceil() as u32).max(1);
        let rows = (poses.len() as u32).div_ceil(columns);
        let tile_width = (width / columns).max(64);
        let tile_height = (height / rows).max(64);
        let tiles: Vec<(String, RgbaImage)> = poses
            .iter()
            .map(|(name, matrix)| (name.clone(), render::render(&mesh, &options(*matrix, tile_width, tile_height))))
            .collect();
        let grid = labeled_grid(&tiles, background);
        result.text = format!("Rendered {} display pose(s) of {} as a {}x{} grid", poses.len(), model_path.display(), grid.width(), grid.height());
        result = result.with_image("image/png", encode_png(&grid)?);
    } else {
        let mut lines = Vec::new();
        for (name, matrix) in &poses {
            let image = render::render(&mesh, &options(*matrix, width, height));
            result = result.with_image("image/png", encode_png(&image)?);
            lines.push(name.clone());
        }
        result.text = format!(
            "Rendered {} display pose(s) of {} ({}): {}",
            poses.len(),
            model_path.display(),
            mesh_path.display(),
            lines.join(", ")
        );
    }
    let names: Vec<&str> = poses.iter().map(|(name, _)| name.as_str()).collect();
    result.structured = Some(json!({
        "mesh": mesh_path.display().to_string(),
        "model": model_path.display().to_string(),
        "poses": names,
        "view": view,
        "width": width,
        "height": height,
    }));
    Ok(result)
}

/// Runs one of the Minecraft tools by its catalog name.
pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    match name {
        "mc_export_bundle" => bundle(args),
        "mc_model_lint" => lint(args),
        "mc_display_pose" => display_pose(args),
        other => Err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_matrix_translates_in_sixteenths_and_scales() {
        let entry = json!({ "translation": [16.0, 0.0, -8.0], "rotation": [0.0, 90.0, 0.0], "scale": [2.0, 2.0, 2.0] });
        let matrix = display_matrix(&entry);
        // +X after a 90 degree Y rotation points along -Z, scaled by two, offset by (1, 0, -0.5).
        let point = render::transform_point(&matrix, Vec3::new(1.0, 0.0, 0.0));
        assert!((point.x - 1.0).abs() < 1e-9, "{point:?}");
        assert!((point.y - 0.0).abs() < 1e-9, "{point:?}");
        assert!((point.z + 2.5).abs() < 1e-9, "{point:?}");
    }

    #[test]
    fn a_generated_model_uses_the_item_texture() {
        let cube = crate::media::mesh::cube(Vec3::new(2.0, 2.0, 2.0), [200, 200, 200, 255]);
        let model = generated_model(&cube, (16, 16), "test", "sword").unwrap();
        assert_eq!(model["textures"]["0"], "test:item/sword");
        assert_eq!(model["texture_size"], json!([16, 16]));
        assert_eq!(model["elements"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn obj_materials_follow_the_texture_map() {
        let model = json!({ "textures": { "0": "test:item/sword", "particle": "test:item/sword" } });
        assert_eq!(texture_key(&model, "whatever"), "0");
        let model = json!({ "textures": { "skin": "test:item/sword" } });
        assert_eq!(texture_key(&model, "whatever"), "skin");
        let model = json!({ "textures": { "body": "a", "extra": "b" } });
        assert_eq!(texture_key(&model, "body"), "body");
    }

    #[test]
    fn sanitized_names_stay_inside_the_output_folder() {
        assert_eq!(safe_name("../evil"), "evil");
        assert!(!safe_name("../../etc/passwd").contains('/'));
        assert_eq!(safe_name(""), "model");
    }

    #[test]
    fn resource_names_are_lowercase() {
        // Minecraft only accepts lowercase resource locations.
        assert_eq!(resource_name("MyModel"), "mymodel");
        assert_eq!(resource_name("Sword Of Doom"), "sword_of_doom");
        assert_eq!(resource_name("../Evil"), "evil");
    }
}
