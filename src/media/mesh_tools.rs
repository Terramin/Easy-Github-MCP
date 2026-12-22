//! 3D tools: primitives, image-to-3D, transforms, booleans, voxels, rendering and export.

use std::path::Path;

use image::{Rgba, RgbaImage};
use serde_json::{json, Value};

use crate::media::image_tools::{
    draw_text_block, optional_bool, optional_color, optional_f64, optional_str, optional_u32, parse_color, required_color, required_str,
};
use crate::media::mesh::{self, Mesh};
use crate::media::mesh_io;
use crate::media::paths;
use crate::media::render::{self, RenderMode, RenderOptions};
use crate::providers::ToolOutput;
use crate::media::vecmath::{rotate_euler, Vec3};
use crate::media::voxel::{self, VoxelGrid};

fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(target), Some(source)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    base
}

/// Resolve one of the tool's path arguments: a per-call `base` folder first, then the usual
/// workspace/allowlist policy.
fn resolve_path(args: &Value, key: &str) -> Result<std::path::PathBuf, String> {
    paths::resolve_with(required_str(args, key)?, optional_str(args, "base"))
}

fn load_mesh_key(args: &Value, key: &str) -> Result<(std::path::PathBuf, Mesh), String> {
    load_mesh_at(args, required_str(args, key)?)
}

/// Load an explicit path string with the same policy and import options as `load_mesh`.
fn load_mesh_at(args: &Value, input: &str) -> Result<(std::path::PathBuf, Mesh), String> {
    let path = paths::resolve_with(input, optional_str(args, "base"))?;
    // The whole args object carries the import options too: `texture_root` for an OBJ's MTL,
    // `weld` for coincident vertices.
    let mesh = mesh_io::load_with(&path, args)?;
    Ok((path, mesh))
}

fn load_mesh(args: &Value) -> Result<(std::path::PathBuf, Mesh), String> {
    load_mesh_key(args, "path")
}

fn transform_args(mesh: &mut Mesh, args: &Value) {
    let translate = args
        .get("position")
        .or_else(|| args.get("translate"))
        .map(|value| Vec3::from_json(value, Vec3::default()))
        .unwrap_or_default();
    let rotate = args
        .get("rotation")
        .or_else(|| args.get("rotate"))
        .map(|value| Vec3::from_json(value, Vec3::default()))
        .unwrap_or_default();
    let scale = args
        .get("scale")
        .map(|value| Vec3::from_json(value, Vec3::splat(1.0)))
        .unwrap_or_else(|| Vec3::splat(1.0));
    mesh.transform(translate, rotate, scale);
}

fn mesh_preview(args: &Value, mesh: &Mesh) -> Result<Option<crate::providers::InlineImage>, String> {
    if !optional_bool(args, "preview", false) {
        return Ok(None);
    }
    let size = optional_u32(args, "preview_size", 384).clamp(64, 1024);
    let yaw = optional_f64(args, "preview_yaw", 35.0);
    let pitch = optional_f64(args, "preview_pitch", 25.0);
    // More than one view is a filmstrip: the model seen from several sides, so a shape that
    // only reads from one angle can still be judged. A single view stays a plain square.
    let views = optional_u32(args, "preview_views", 1).clamp(1, 12).min((4096 / size).max(1));
    let background = optional_color(args, "preview_background", Rgba([24, 24, 32, 255]))?.0;
    let options = |yaw: f64| RenderOptions {
        width: size,
        height: size,
        yaw,
        pitch,
        supersample: 2,
        shadow: true,
        background,
        ..RenderOptions::default()
    };
    let image = if views == 1 {
        render::render(mesh, &options(yaw))
    } else {
        let mut strip = RgbaImage::new(size * views, size);
        for index in 0..views {
            let angle = yaw + 360.0 * index as f64 / views as f64;
            let tile = render::render(mesh, &options(angle));
            image::imageops::overlay(&mut strip, &tile, (index * size) as i64, 0);
        }
        strip
    };
    Ok(Some(crate::providers::InlineImage { mime: "image/png".into(), data: crate::media::image_tools::encode_png(&image)? }))
}

fn save_mesh(args: &Value, mesh: &Mesh, path: &Path, notes: &[String], extra: Value) -> Result<ToolOutput, String> {
    // Keep the previous version so an edit can be undone with file_history.
    crate::media::history::snapshot(path).ok();
    mesh_io::save(mesh, path, args)?;
    let mut text = format!(
        "Saved {} ({} vertices, {} faces, {} triangles)",
        path.display(),
        mesh.positions.len(),
        mesh.faces.len(),
        mesh.triangle_count()
    );
    if !notes.is_empty() {
        text.push_str(" - ");
        text.push_str(&notes.join("; "));
    }
    let mut output = ToolOutput::text(text).with_structured(merge(
        json!({
            "path": path.display().to_string(),
            "vertices": mesh.positions.len(),
            "faces": mesh.faces.len(),
            "triangles": mesh.triangle_count(),
        }),
        extra,
    ));
    if let Some(preview) = mesh_preview(args, mesh)? {
        output.images.push(preview);
    }
    Ok(output)
}

// ---------------------------------------------------------------------------------------------
// Primitives and construction
// ---------------------------------------------------------------------------------------------

pub fn primitive(args: &Value) -> Result<ToolOutput, String> {
    let path = resolve_path(args, "path")?;
    let shape = required_str(args, "shape")?.to_ascii_lowercase();
    let color = optional_color(args, "color", Rgba([200, 200, 200, 255]))?.0;
    let segments = optional_u32(args, "segments", 32).clamp(3, 256) as usize;
    let rings = optional_u32(args, "rings", 16).clamp(2, 256) as usize;
    let sides = optional_u32(args, "sides", 12).clamp(3, 256) as usize;
    let radius = optional_f64(args, "radius", 0.5);
    let height = optional_f64(args, "height", 1.0);
    let caps = optional_bool(args, "caps", true);
    let size = args.get("size").map(|value| Vec3::from_json(value, Vec3::splat(1.0))).unwrap_or_else(|| Vec3::splat(1.0));
    let mut mesh = match shape.as_str() {
        "cube" | "box" => mesh::cube(size, color),
        "plane" | "grid" => mesh::plane(size.x, size.z, segments.min(128), segments.min(128), color),
        "sphere" | "uv_sphere" => mesh::uv_sphere(radius, segments, rings, color),
        "icosphere" | "ico" => mesh::icosphere(radius, optional_u32(args, "subdivisions", 2).min(5) as usize, color),
        "cylinder" => mesh::cylinder(radius, height, segments, caps, color),
        "cone" => mesh::cone(radius, height, segments, caps, color),
        "torus" | "donut" => mesh::torus(
            optional_f64(args, "major_radius", 0.5),
            optional_f64(args, "minor_radius", 0.2),
            segments,
            sides,
            color,
        ),
        "capsule" => mesh::capsule(radius, height, segments, rings, color),
        "torus_knot" | "knot" => mesh::torus_knot(
            optional_u32(args, "p", 2).clamp(1, 16) as usize,
            optional_u32(args, "q", 3).clamp(1, 16) as usize,
            radius,
            optional_f64(args, "tube", 0.1),
            segments.max(48),
            sides,
            color,
        ),
        other => {
            return Err(format!(
                "unknown shape '{other}' (cube, plane, sphere, icosphere, cylinder, cone, torus, capsule, torus_knot)"
            ))
        }
    };
    transform_args(&mut mesh, args);
    save_mesh(args, &mesh, &path, &[format!("{shape} primitive")], Value::Null)
}

pub fn from_image(args: &Value) -> Result<ToolOutput, String> {
    // The source image is a path argument too: resolve it with the call's base before reading.
    let image_path = resolve_path(args, "path")?;
    let (image_path, image) = crate::media::image_tools::load_image(&image_path.to_string_lossy())?;
    let output = resolve_path(args, "output")?;
    let mode = optional_str(args, "mode").unwrap_or("extrude");
    let cell = optional_f64(args, "pixel_size", 1.0).max(1e-6);
    let depth = optional_u32(args, "depth", 1).clamp(1, 512);
    let max_height = optional_u32(args, "max_height", 16).clamp(1, 512);
    let threshold = optional_u32(args, "threshold", 1).min(255) as u8;
    let flip_y = optional_bool(args, "flip_y", false);
    let grid = VoxelGrid::from_image(&image, mode, cell, depth, max_height, threshold, flip_y)?;
    if grid.count() == 0 {
        return Err(format!("{} has no pixels above the alpha threshold", image_path.display()));
    }
    if let Some(voxels_output) = optional_str(args, "voxels_output") {
        grid.save_json(&paths::resolve_with(voxels_output, optional_str(args, "base"))?)?;
    }
    let mut mesh = grid.to_mesh();
    transform_args(&mut mesh, args);
    save_mesh(
        args,
        &mesh,
        &output,
        &[format!("{mode} from {}", image_path.display()), format!("{} voxels", grid.count())],
        json!({ "voxels": grid.count(), "dims": grid.dims }),
    )
}

// ---------------------------------------------------------------------------------------------
// Editing
// ---------------------------------------------------------------------------------------------

/// Apply mesh_transform's geometry edits. A reflection anywhere in the chain - the mirror
/// axis, an odd number of negative scale components or a negative `size` - reverses the
/// winding, so the normals are turned back outward once at the end.
fn transform_mesh(mesh: &mut Mesh, args: &Value) -> Result<(), String> {
    if optional_bool(args, "center", false) {
        mesh.center_at_origin();
    }
    let mut determinant = 1.0;
    if let Some(size) = args.get("size").and_then(Value::as_f64) {
        // A negative size is a uniform negative scale, not just a length.
        if size < 0.0 {
            determinant = -determinant;
        }
        mesh.normalize_size(size);
    }
    if let Some(axis) = optional_str(args, "mirror") {
        let scale = match axis {
            "x" => Vec3::new(-1.0, 1.0, 1.0),
            "y" => Vec3::new(1.0, -1.0, 1.0),
            "z" => Vec3::new(1.0, 1.0, -1.0),
            other => return Err(format!("mirror must be x, y or z, not '{other}'")),
        };
        for position in &mut mesh.positions {
            *position = position.component_mul(scale);
        }
        determinant = -determinant;
    }
    let scale = args
        .get("scale")
        .map(|value| Vec3::from_json(value, Vec3::splat(1.0)))
        .unwrap_or_else(|| Vec3::splat(1.0));
    if scale.x * scale.y * scale.z < 0.0 {
        determinant = -determinant;
    }
    transform_args(mesh, args);
    // One decision for the whole chain: correcting the geometric reflections and honoring an
    // explicit winding request are combined instead of two flips that silently cancel.
    let explicit_flip = optional_bool(args, "flip_normals", false);
    if (determinant < 0.0) != explicit_flip {
        mesh.flip_normals();
    }
    Ok(())
}

pub fn transform(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = match optional_str(args, "output") {
        Some(output) => paths::resolve_with(output, optional_str(args, "base"))?,
        None => input.clone(),
    };
    transform_mesh(&mut mesh, args)?;
    save_mesh(args, &mesh, &output, &[], Value::Null)
}

pub fn merge_meshes(args: &Value) -> Result<ToolOutput, String> {
    let output = resolve_path(args, "output")?;
    let input_paths = args.get("paths").and_then(Value::as_array).ok_or("merge needs a paths array")?;
    if input_paths.is_empty() {
        return Err("paths is empty".into());
    }
    let mut combined = Mesh::new();
    // Optional per-input transform, parallel to paths: place each part before merging.
    let transforms = args.get("transforms").and_then(Value::as_array);
    if transforms.is_some_and(|items| items.len() != input_paths.len()) {
        return Err("transforms must have one entry per path".into());
    }
    for (index, input) in input_paths.iter().enumerate() {
        let path = input.as_str().ok_or("each path must be a string")?;
        let (_, mut mesh) = load_mesh_at(args, path)?;
        if let Some(transform) = transforms.and_then(|items| items.get(index)).filter(|value| !value.is_null()) {
            transform_args(&mut mesh, transform);
        }
        combined.merge(&mesh);
    }
    save_mesh(args, &combined, &output, &[format!("{} meshes merged", input_paths.len())], Value::Null)
}

pub fn material(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = match optional_str(args, "output") {
        Some(output) => paths::resolve_with(output, optional_str(args, "base"))?,
        None => input,
    };
    let action = optional_str(args, "action").unwrap_or("set");
    if action == "rename" {
        let map = match args.get("map") {
            Some(map) => map.clone(),
            None => {
                let from = required_str(args, "from")?.to_string();
                let to = required_str(args, "to")?.to_string();
                let mut map = serde_json::Map::new();
                map.insert(from, Value::String(to));
                Value::Object(map)
            }
        };
        let renamed = crate::media::blockbench::rename_materials(&mut mesh, &map)?;
        return save_mesh(
            args,
            &mesh,
            &output,
            &[format!("{} material(s) renamed", renamed.len())],
            json!({ "renamed": renamed }),
        );
    }
    match action {
        "set" => {
            let color = required_color(args, "color")?.0;
            for entry in &mut mesh.materials {
                entry.color = color;
            }
            save_mesh(args, &mesh, &output, &["material color set".to_string()], Value::Null)
        }
        "replace" => {
            let from = required_color(args, "from")?.0;
            let to = required_color(args, "to")?.0;
            let tolerance = optional_u32(args, "tolerance", 0).min(255) as u8;
            // Only the matching materials change color: their names and textures stay.
            let mut matched = 0;
            for entry in &mut mesh.materials {
                if (0..4).all(|channel| entry.color[channel].abs_diff(from[channel]) <= tolerance) {
                    entry.color = to;
                    matched += 1;
                }
            }
            if matched == 0 {
                // Nothing matched: save nothing, but report it instead of claiming success.
                return Ok(ToolOutput::text(format!("No material matched {} - {} left unchanged", voxel::hex(from), output.display()))
                    .with_structured(json!({ "path": output.display().to_string(), "materials": 0 })));
            }
            save_mesh(args, &mesh, &output, &[format!("{matched} material(s) recolored")], json!({ "materials": matched }))
        }
        "gradient" => {
            let from = required_color(args, "from")?.0;
            let to = required_color(args, "to")?.0;
            let axis = match optional_str(args, "axis").unwrap_or("y") {
                "x" => 0,
                "y" => 1,
                "z" => 2,
                other => return Err(format!("axis must be x, y or z, not '{other}'")),
            };
            let bounds = mesh.bounds();
            let min = bounds.min.axis(axis);
            let span = (bounds.max.axis(axis) - min).max(1e-9);
            let face_colors: Vec<[u8; 4]> = mesh
                .faces
                .iter()
                .map(|face| {
                    let mut centroid = Vec3::default();
                    for index in &face.indices {
                        centroid = centroid + mesh.positions[*index as usize];
                    }
                    centroid = centroid * (1.0 / face.indices.len().max(1) as f64);
                    let t = ((centroid.axis(axis) - min) / span).clamp(0.0, 1.0);
                    std::array::from_fn(|channel| (from[channel] as f64 + (to[channel] as f64 - from[channel] as f64) * t).round() as u8)
                })
                .collect();
            // A face gets a material derived from its own: same name and texture, new color.
            // The derived ones are shared between faces that end up identical.
            let sources: Vec<(usize, [u8; 4])> = mesh.faces.iter().enumerate().map(|(index, face)| (face.material, face_colors[index])).collect();
            let mut derived: std::collections::HashMap<(usize, [u8; 4]), usize> = std::collections::HashMap::new();
            let mut indices: Vec<usize> = Vec::with_capacity(sources.len());
            for (material, color) in sources {
                if let Some(index) = derived.get(&(material, color)) {
                    indices.push(*index);
                    continue;
                }
                let index = if mesh.materials.get(material).is_some_and(|entry| entry.color == color) {
                    material
                } else {
                    let mut entry = mesh.materials.get(material).cloned().unwrap_or_else(|| crate::media::mesh::Material::new("default", color));
                    entry.color = color;
                    mesh.materials.push(entry);
                    mesh.materials.len() - 1
                };
                derived.insert((material, color), index);
                indices.push(index);
            }
            for (face, index) in mesh.faces.iter_mut().zip(indices) {
                face.material = index;
            }
            save_mesh(args, &mesh, &output, &["material gradient".to_string()], Value::Null)
        }
        other => Err(format!("unknown material action '{other}' (set, replace, gradient, rename)")),
    }
}

pub fn smooth(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = match optional_str(args, "output") {
        Some(output) => paths::resolve_with(output, optional_str(args, "base"))?,
        None => input,
    };
    let iterations = optional_u32(args, "iterations", 2).clamp(1, 50) as usize;
    let factor = optional_f64(args, "factor", 0.5).clamp(0.0, 1.0);
    let keep_boundary = optional_bool(args, "keep_boundary", true);
    mesh.smooth(iterations, factor, keep_boundary);
    save_mesh(args, &mesh, &output, &[format!("{iterations} smoothing passes")], Value::Null)
}

pub fn subdivide(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = match optional_str(args, "output") {
        Some(output) => paths::resolve_with(output, optional_str(args, "base"))?,
        None => input,
    };
    let levels = optional_u32(args, "levels", 1).clamp(0, 3) as usize;
    let projected = mesh.triangle_count().saturating_mul(4usize.pow(levels as u32));
    if projected > 1_500_000 {
        return Err(format!("subdivision would produce {projected} triangles - use fewer levels or a smaller mesh"));
    }
    let dropped_uvs = if levels == 0 {
        // Zero levels is a no-op, welding included.
        false
    } else {
        // The same capped tolerance as every other automatic weld: a huge model must not
        // collapse into itself.
        mesh.weld(mesh_io::weld_tolerance(&mesh));
        mesh.subdivide(levels)
    };
    let mut notes = vec![format!("{levels} Loop subdivision level(s)")];
    if dropped_uvs {
        notes.push("UVs were dropped - run mesh_uv_unwrap again".to_string());
    }
    save_mesh(args, &mesh, &output, &notes, Value::Null)
}

fn output_or_input(args: &Value, input: &Path) -> Result<std::path::PathBuf, String> {
    match optional_str(args, "output") {
        Some(output) => paths::resolve_with(output, optional_str(args, "base")),
        None => Ok(input.to_path_buf()),
    }
}

pub fn uv_unwrap(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let options = crate::media::uv::UnwrapOptions {
        mode: optional_str(args, "mode").unwrap_or("box").to_string(),
        axis: optional_str(args, "axis").unwrap_or("z").to_string(),
        angle: optional_f64(args, "angle", 66.0),
        margin: optional_f64(args, "margin", 0.02),
        scale: optional_f64(args, "scale", 1.0),
        rotate: optional_f64(args, "rotate", 0.0),
        pack: optional_bool(args, "pack", true),
    };
    let stats = crate::media::uv::unwrap(&mut mesh, &options)?;
    let _ = crate::media::history::snapshot(&output);
    mesh_io::save(&mesh, &output, args)?;
    let islands = stats.get("islands").and_then(Value::as_u64).unwrap_or(0);
    let texcoords = stats.get("texcoords").and_then(Value::as_u64).unwrap_or(0);
    let mut result = ToolOutput::text(format!(
        "Saved {} - {} unwrapped with {islands} island(s), {texcoords} unique texcoords",
        output.display(),
        options.mode
    ))
    .with_structured(merge(json!({ "path": output.display().to_string() }), stats));
    if optional_bool(args, "layout", false) {
        let size = optional_u32(args, "layout_size", 768);
        let image = crate::media::uv::layout(&mesh, size, Rgba([16, 16, 22, 255]))?;
        result = result.with_image("image/png", crate::media::image_tools::encode_png(&image)?);
    }
    if let Some(preview) = mesh_preview(args, &mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

/// The faces a selector-driven edit touches: every face when no selector was given, exactly
/// `FaceFilter::select`'s answer otherwise (so `invert` alone selects nothing).
fn filter_faces(filter: &crate::media::select::FaceFilter, mesh: &Mesh) -> Vec<usize> {
    if filter.is_empty() && !filter.invert {
        (0..mesh.faces.len()).collect()
    } else {
        filter.select(mesh)
    }
}

pub fn uv_transform(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let action = optional_str(args, "action").unwrap_or("transform");
    // The same face selectors the removal tool uses: material, bounds, uv, direction, faces.
    // `invert` alone counts as a selector too, so it selects nothing (like FaceFilter::select)
    // instead of silently meaning "every face".
    let filter = crate::media::select::FaceFilter::from_args(args)?;
    let faces = filter_faces(&filter, &mesh);
    if faces.is_empty() {
        return Err("no face matched the selector".into());
    }
    let stats = match action {
        "fit" => {
            let rect = args.get("rect").and_then(Value::as_array).filter(|items| items.len() == 4).and_then(|items| {
                let numbers: Vec<f64> = items.iter().filter_map(Value::as_f64).collect();
                (numbers.len() == 4).then(|| [numbers[0], numbers[1], numbers[2], numbers[3]])
            });
            crate::media::uv::fit(&mut mesh, &faces, rect)?
        }
        "relax" => crate::media::uv::relax(
            &mut mesh,
            &faces,
            optional_u32(args, "iterations", 10).clamp(1, 200) as usize,
            optional_f64(args, "strength", 0.5).clamp(0.0, 1.0),
        )?,
        "project" => crate::media::uv::project(
            &mut mesh,
            &faces,
            optional_str(args, "mode").unwrap_or("planar"),
            optional_str(args, "axis").unwrap_or("z"),
        )?,
        "transform" => crate::media::uv::transform(&mut mesh, &faces, args)?,
        other => return Err(format!("unknown UV action '{other}' (transform, fit, relax, project)")),
    };
    let _ = crate::media::history::snapshot(&output);
    mesh_io::save(&mesh, &output, args)?;
    let mut result = ToolOutput::text(format!("Saved {} - UVs {action} on {} face(s)", output.display(), faces.len()))
        .with_structured(merge(json!({ "path": output.display().to_string(), "faces": faces.len() }), stats));
    if let Some(preview) = mesh_preview(args, &mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

pub fn uv_pack(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let margin = optional_f64(args, "margin", 0.02).clamp(0.0, 0.5);
    let stats = crate::media::uv::pack(&mut mesh, margin)?;
    let _ = crate::media::history::snapshot(&output);
    mesh_io::save(&mesh, &output, args)?;
    let mut result = ToolOutput::text(format!(
        "Saved {} - {} island(s) packed into 0..1, {} texcoords",
        output.display(),
        stats["islands"],
        stats["texcoords"]
    ))
    .with_structured(merge(json!({ "path": output.display().to_string() }), stats));
    if optional_bool(args, "layout", false) {
        let size = optional_u32(args, "layout_size", 768);
        let image = crate::media::uv::layout(&mesh, size, Rgba([16, 16, 22, 255]))?;
        result = result.with_image("image/png", crate::media::image_tools::encode_png(&image)?);
    }
    if let Some(preview) = mesh_preview(args, &mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

pub fn uv_layout(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let size = optional_u32(args, "size", 1024);
    let background = optional_color(args, "background", Rgba([16, 16, 22, 255]))?.0;
    let texture = if optional_bool(args, "texture", false) { crate::media::uv::shared_texture(&mesh) } else { None };
    let image = crate::media::uv::layout_with(&mesh, size, Rgba(background), texture.as_ref())?;
    if let Some(output) = optional_str(args, "output") {
        crate::media::image_tools::save_image(&image, &paths::resolve_with(output, optional_str(args, "base"))?)?;
    }
    let png = crate::media::image_tools::encode_png(&image)?;
    let note = if texture.is_some() { " over its texture" } else { "" };
    Ok(ToolOutput::text(format!("UV layout of {} ({}x{}){note}", input.display(), image.width(), image.height()))
        .with_structured(crate::media::uv::info(&mesh))
        .with_image("image/png", png))
}

pub fn texture(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let action = optional_str(args, "action").unwrap_or("apply");
    let linear = optional_str(args, "texture_filter") == Some("linear");
    let material_filter = optional_str(args, "material");
    let material_matches = |mesh: &Mesh, index: usize| match material_filter {
        Some(only) => mesh.materials.get(index).is_some_and(|material| material.name == only) || only.parse::<usize>().ok() == Some(index),
        None => true,
    };
    let mut atlas_image: Option<RgbaImage> = None;
    let note = match action {
        "apply" => {
            let texture = resolve_path(args, "texture")?;
            if !texture.exists() {
                return Err(format!("texture {} does not exist", texture.display()));
            }
            let tint = args.get("tint").map(parse_color).transpose()?.map(|color| color.0);
            let count = crate::media::uv::assign_texture(&mut mesh, &texture.to_string_lossy(), tint, material_filter)?;
            format!("applied {} to {count} material(s)", texture.display())
        }
        "procedural" | "generate" => {
            let (image, description) = crate::media::uv::procedural_texture(args)?;
            let texture_path = match optional_str(args, "texture_output") {
                Some(path) => paths::resolve_with(path, optional_str(args, "base"))?,
                None => input.with_file_name(format!(
                    "{}_texture.png",
                    input.file_stem().and_then(|stem| stem.to_str()).unwrap_or("texture")
                )),
            };
            crate::media::image_tools::save_image(&image, &texture_path)?;
            let tint = args.get("tint").map(parse_color).transpose()?.map(|color| color.0);
            let count = crate::media::uv::assign_texture(&mut mesh, &texture_path.to_string_lossy(), tint, material_filter)?;
            format!("{description} saved as {} and applied to {count} material(s)", texture_path.display())
        }
        "bake" => {
            let count = crate::media::uv::bake(&mut mesh, linear)?;
            format!("baked {count} face(s) into material colors")
        }
        "clear" => {
            for material in &mut mesh.materials {
                material.texture = None;
            }
            "textures cleared".to_string()
        }
        "tint" => {
            let tint = required_color(args, "tint")?.0;
            match optional_str(args, "mode").unwrap_or("multiply") {
                "multiply" => {
                    for material in &mut mesh.materials {
                        for channel in 0..4 {
                            material.color[channel] = (material.color[channel] as u32 * tint[channel] as u32 / 255) as u8;
                        }
                    }
                }
                "set" => {
                    for material in &mut mesh.materials {
                        material.color = tint;
                    }
                }
                other => return Err(format!("unknown tint mode '{other}' (multiply, set)")),
            }
            format!("tinted materials with {}", voxel::hex(tint))
        }
        "list" => {
            let materials: Vec<Value> = mesh
                .materials
                .iter()
                .enumerate()
                .filter(|(index, _)| mesh.faces.iter().any(|face| face.material == *index))
                .map(|(index, material)| {
                    let faces = mesh.faces.iter().filter(|face| face.material == index).count();
                    let texture = material.texture.as_deref().map(|path| {
                        let exists = Path::new(path).exists();
                        let size = if exists { image::image_dimensions(path).ok() } else { None };
                        json!({
                            "path": path,
                            "exists": exists,
                            "width": size.map(|size| size.0),
                            "height": size.map(|size| size.1),
                        })
                    });
                    json!({
                        "index": index,
                        "name": material.name,
                        "color": voxel::hex(material.color),
                        "faces": faces,
                        "texture": texture,
                    })
                })
                .collect();
            let textured = materials.iter().filter(|entry| !entry["texture"].is_null()).count();
            let text = format!("{} material(s) in use, {textured} with a texture", materials.len());
            return Ok(ToolOutput::text(text).with_structured(json!({ "path": input.display().to_string(), "materials": materials })));
        }
        "replace" => {
            let texture = resolve_path(args, "texture")?;
            let matching: Vec<usize> = (0..mesh.materials.len()).filter(|index| material_matches(&mesh, *index)).collect();
            if matching.is_empty() {
                return Err(format!("no material matched '{}'", material_filter.unwrap_or("")));
            }
            for index in &matching {
                mesh.materials[*index].texture = Some(texture.to_string_lossy().into_owned());
            }
            format!("replaced the texture of {} material(s) with {}", matching.len(), texture.display())
        }
        "extract" => {
            let directory = match optional_str(args, "texture_output") {
                Some(directory) => paths::resolve_with(directory, optional_str(args, "base"))?,
                None => input.with_file_name(format!(
                    "{}_textures",
                    input.file_stem().and_then(|stem| stem.to_str()).unwrap_or("mesh")
                )),
            };
            std::fs::create_dir_all(&directory).map_err(|error| format!("could not create {}: {error}", directory.display()))?;
            let rewrite = optional_bool(args, "rewrite", false);
            let mut written: Vec<String> = Vec::new();
            for material in &mut mesh.materials {
                let Some(texture) = material.texture.clone() else { continue };
                let source = Path::new(&texture);
                if !source.exists() {
                    continue;
                }
                let Some(file_name) = source.file_name() else { continue };
                let target = directory.join(file_name);
                if source != target {
                    std::fs::copy(source, &target).map_err(|error| format!("could not copy {}: {error}", source.display()))?;
                }
                if rewrite {
                    material.texture = Some(target.to_string_lossy().into_owned());
                }
                written.push(target.display().to_string());
            }
            if written.is_empty() {
                return Err("no material has a texture file to extract".into());
            }
            format!("{} texture(s) extracted to {}", written.len(), directory.display())
        }
        "atlas" => {
            let padding = optional_u32(args, "padding", 2).min(64);
            let size = optional_u32(args, "size", 2048).clamp(64, 8192);
            let (image, stats) = crate::media::uv::atlas(&mut mesh, padding, size)?;
            let texture_path = match optional_str(args, "texture_output") {
                Some(path) => paths::resolve_with(path, optional_str(args, "base"))?,
                None => input.with_file_name(format!(
                    "{}_atlas.png",
                    input.file_stem().and_then(|stem| stem.to_str()).unwrap_or("mesh")
                )),
            };
            crate::media::image_tools::save_image(&image, &texture_path)?;
            let atlas_path = texture_path.to_string_lossy().into_owned();
            let used: Vec<usize> = (0..mesh.materials.len()).filter(|index| mesh.faces.iter().any(|face| face.material == *index)).collect();
            for index in used {
                mesh.materials[index].texture = Some(atlas_path.clone());
            }
            let note = format!(
                "{} material(s) packed into a {}x{} atlas saved as {}",
                stats["materials"],
                image.width(),
                image.height(),
                texture_path.display()
            );
            atlas_image = Some(image);
            note
        }
        "multi" => {
            let list = args.get("textures").ok_or("multi needs textures: {material: texture} or [{material, texture, tint}]")?;
            let notes = crate::media::blockbench::assign_textures(&mut mesh, list, optional_str(args, "base"))?;
            notes.join("; ")
        }
        "merge" => {
            let by = optional_str(args, "by").unwrap_or("name");
            let report = crate::media::blockbench::merge_materials(&mut mesh, by)?;
            format!("{} material(s) merged into {}", report["merged"], report["materials"])
        }
        other => {
            return Err(format!(
                "unknown texture action '{other}' (apply, procedural, bake, clear, tint, list, replace, extract, atlas, multi, merge)"
            ))
        }
    };
    let _ = crate::media::history::snapshot(&output);
    mesh_io::save(&mesh, &output, args)?;
    let mut result = ToolOutput::text(format!("Saved {} - {note}", output.display()))
        .with_structured(merge(json!({ "path": output.display().to_string() }), crate::media::uv::info(&mesh)));
    if let Some(image) = atlas_image {
        result.images.push(crate::providers::InlineImage {
            mime: "image/png".into(),
            data: crate::media::image_tools::encode_png(&image)?,
        });
    }
    if let Some(preview) = mesh_preview(args, &mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

fn parse_profile_points(value: &Value) -> Result<Vec<(f64, f64)>, String> {
    let items = value.as_array().ok_or("points must be an array of [x, y] or {x, y}")?;
    items
        .iter()
        .map(|item| match item {
            Value::Array(pair) if pair.len() >= 2 => Ok((
                pair[0].as_f64().ok_or("point x must be a number")?,
                pair[1].as_f64().ok_or("point y must be a number")?,
            )),
            Value::Object(map) => Ok((
                map.get("x").or_else(|| map.get("radius")).and_then(Value::as_f64).ok_or("point needs x (or radius)")?,
                map.get("y").and_then(Value::as_f64).ok_or("point needs y")?,
            )),
            _ => Err("each point must be [x, y] or {x, y}".to_string()),
        })
        .collect()
}

pub fn extrude(args: &Value) -> Result<ToolOutput, String> {
    let path = resolve_path(args, "path")?;
    let points = parse_profile_points(args.get("points").ok_or("extrude needs points")?)?;
    let depth = optional_f64(args, "depth", 1.0);
    let center = optional_bool(args, "center", true);
    let caps = optional_bool(args, "caps", true);
    let color = optional_color(args, "color", Rgba([200, 200, 200, 255]))?.0;
    let mut mesh = crate::media::profile::extrude_profile(&points, depth, center, caps, color);
    if mesh.faces.is_empty() {
        return Err("the profile needs at least 3 points".into());
    }
    transform_args(&mut mesh, args);
    save_mesh(args, &mesh, &path, &[format!("extruded {} points by {depth}", points.len())], Value::Null)
}

pub fn lathe(args: &Value) -> Result<ToolOutput, String> {
    let path = resolve_path(args, "path")?;
    let profile = parse_profile_points(args.get("profile").ok_or("lathe needs a profile")?)?;
    let segments = optional_u32(args, "segments", 32).clamp(3, 512) as usize;
    let caps = optional_bool(args, "caps", true);
    let color = optional_color(args, "color", Rgba([200, 200, 200, 255]))?.0;
    let start_angle = optional_f64(args, "start_angle", 0.0);
    let mut mesh = crate::media::profile::lathe_profile(&profile, segments, caps, color, start_angle);
    if mesh.faces.is_empty() {
        return Err("the profile needs at least 2 points".into());
    }
    transform_args(&mut mesh, args);
    save_mesh(
        args,
        &mesh,
        &path,
        &[format!("lathed {} points over {segments} segments from {start_angle}°", profile.len())],
        Value::Null,
    )
}

pub fn array(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let count = optional_u32(args, "count", 3).clamp(1, 1000) as usize;
    let kind = optional_str(args, "kind").unwrap_or("linear");
    // Per-copy variation: a different UV region for each socket, or a color ramp.
    let uv_offset = args
        .get("uv_offset")
        .map(|value| Vec3::from_json(value, Vec3::default()))
        .map(|value| [value.x, value.y])
        .unwrap_or([0.0, 0.0]);
    let color_from = args.get("color_from").map(parse_color).transpose()?.map(|color| color.0);
    let color_to = args.get("color_to").map(parse_color).transpose()?.map(|color| color.0);
    // Validate the radial axis before the loop so a typo never silently becomes y.
    let radial_axis = if matches!(kind, "radial" | "circle") {
        Some(match optional_str(args, "axis").unwrap_or("y") {
            "x" => 0,
            "y" => 1,
            "z" => 2,
            other => return Err(format!("axis must be x, y or z, not '{other}'")),
        })
    } else {
        None
    };
    let mut combined: Option<Mesh> = None;
    for index in 0..count {
        let mut copy = mesh.clone();
        if index > 0 {
            match kind {
                "linear" => {
                    let offset = args
                        .get("offset")
                        .map(|value| Vec3::from_json(value, Vec3::new(1.0, 0.0, 0.0)))
                        .unwrap_or_else(|| Vec3::new(1.0, 0.0, 0.0));
                    transform_args(
                        &mut copy,
                        &json!({ "position": [offset.x * index as f64, offset.y * index as f64, offset.z * index as f64] }),
                    );
                }
                "radial" | "circle" => {
                    let step = args.get("angle").and_then(Value::as_f64).unwrap_or(360.0 / count as f64);
                    let rotation = match radial_axis.unwrap_or(1) {
                        0 => Vec3::new(step * index as f64, 0.0, 0.0),
                        2 => Vec3::new(0.0, 0.0, step * index as f64),
                        _ => Vec3::new(0.0, step * index as f64, 0.0),
                    };
                    let pivot = if optional_bool(args, "center", false) { copy.bounds().center() } else { Vec3::default() };
                    for position in &mut copy.positions {
                        *position = rotate_euler(*position - pivot, rotation) + pivot;
                    }
                }
                other => return Err(format!("unknown array kind '{other}' (linear, radial)")),
            }
        }
        if uv_offset != [0.0, 0.0] {
            let shift = [uv_offset[0] * index as f64, uv_offset[1] * index as f64];
            for uv in &mut copy.texcoords {
                uv[0] += shift[0];
                uv[1] += shift[1];
            }
        }
        if let (Some(from), Some(to)) = (color_from, color_to) {
            let t = if count > 1 { index as f64 / (count - 1) as f64 } else { 0.0 };
            let color: [u8; 4] =
                std::array::from_fn(|channel| (from[channel] as f64 + (to[channel] as f64 - from[channel] as f64) * t).round() as u8);
            for material in &mut copy.materials {
                material.color = color;
            }
        }
        match &mut combined {
            Some(combined) => combined.merge(&copy),
            None => combined = Some(copy),
        }
    }
    let combined = combined.unwrap_or_default();
    save_mesh(args, &combined, &output, &[format!("{count} copies ({kind})")], Value::Null)
}

pub fn weld(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let before = mesh.positions.len();
    let extent = mesh.bounds().size();
    let tolerance = optional_f64(args, "tolerance", extent.x.max(extent.y).max(extent.z).max(1.0) * 1e-6);
    mesh.weld(tolerance);
    let after = mesh.positions.len();
    save_mesh(
        args,
        &mesh,
        &output,
        &[format!("{} vertices merged (tolerance {tolerance:.2e})", before.saturating_sub(after))],
        Value::Null,
    )
}

pub fn triangulate(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let before = mesh.faces.len();
    mesh.triangulate();
    save_mesh(
        args,
        &mesh,
        &output,
        &[format!("{before} faces became {} triangles", mesh.faces.len())],
        Value::Null,
    )
}

pub fn info(args: &Value) -> Result<ToolOutput, String> {
    let (path, mesh) = load_mesh(args)?;
    let bounds = mesh.bounds();
    let size = bounds.size();
    let center = bounds.center();
    let materials: Vec<Value> = mesh
        .materials
        .iter()
        .enumerate()
        .filter(|(index, _)| mesh.faces.iter().any(|face| face.material == *index))
        .map(|(index, material)| {
            let faces: Vec<&crate::media::mesh::Face> = mesh.faces.iter().filter(|face| face.material == index).collect();
            let triangles: usize = faces.iter().map(|face| face.indices.len().saturating_sub(2)).sum();
            let mut bounds: Option<([f64; 3], [f64; 3])> = None;
            let mut uv_bounds: Option<([f64; 2], [f64; 2])> = None;
            for face in &faces {
                for (corner, index) in face.indices.iter().enumerate() {
                    if let Some(position) = mesh.positions.get(*index as usize) {
                        let entry = bounds.get_or_insert(([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]));
                        for axis in 0..3 {
                            entry.0[axis] = entry.0[axis].min(position.axis(axis));
                            entry.1[axis] = entry.1[axis].max(position.axis(axis));
                        }
                    }
                    if let Some(uv) = face
                        .texcoords
                        .as_ref()
                        .and_then(|uvs| uvs.get(corner))
                        .and_then(|uv| mesh.texcoords.get(*uv as usize))
                    {
                        let entry = uv_bounds.get_or_insert(([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]));
                        for axis in 0..2 {
                            entry.0[axis] = entry.0[axis].min(uv[axis]);
                            entry.1[axis] = entry.1[axis].max(uv[axis]);
                        }
                    }
                }
            }
            json!({
                "name": material.name,
                "color": voxel::hex(material.color),
                "texture": material.texture,
                "faces": faces.len(),
                "triangles": triangles,
                "bounds": bounds.map(|(min, max)| json!({ "min": min, "max": max })),
                "uvBounds": uv_bounds.map(|(min, max)| json!({ "min": min, "max": max })),
            })
        })
        .collect();
    let watertight = mesh.is_watertight();
    let volume = mesh.volume();
    let area = mesh.surface_area();
    let uv_info = crate::media::uv::info(&mesh);
    let uvs = uv_info.get("texcoords").and_then(Value::as_u64).unwrap_or(0);
    let textures = uv_info.get("texturedMaterials").and_then(Value::as_u64).unwrap_or(0);
    let structured = json!({
        "path": path.display().to_string(),
        "vertices": mesh.positions.len(),
        "faces": mesh.faces.len(),
        "triangles": mesh.triangle_count(),
        "materials": materials,
        "watertight": watertight,
        "volume": volume,
        "surfaceArea": area,
        "uv": uv_info,
        "bounds": { "min": [bounds.min.x, bounds.min.y, bounds.min.z], "max": [bounds.max.x, bounds.max.y, bounds.max.z] },
        "center": [center.x, center.y, center.z],
        "size": [size.x, size.y, size.z],
    });
    let text = format!(
        "{}: {} vertices, {} faces ({} triangles), {} materials, {} textures, {} UVs, {}; size {:.3} x {:.3} x {:.3}; volume {:.3}, area {:.3}",
        path.display(),
        mesh.positions.len(),
        mesh.faces.len(),
        mesh.triangle_count(),
        materials.len(),
        textures,
        uvs,
        if watertight { "watertight" } else { "not watertight" },
        size.x,
        size.y,
        size.z,
        volume,
        area
    );
    let mut output = ToolOutput::text(text).with_structured(structured);
    if let Some(preview) = mesh_preview(args, &mesh)? {
        output.images.push(preview);
    }
    Ok(output)
}

// ---------------------------------------------------------------------------------------------
// Voxels
// ---------------------------------------------------------------------------------------------

pub fn voxelize(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let output = resolve_path(args, "output")?;
    let resolution = optional_u32(args, "resolution", 64).clamp(4, 192);
    let solid = optional_bool(args, "solid", true);
    let grid = VoxelGrid::from_mesh(&mesh, resolution, solid)?;
    let extension = output.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let file_name = output.file_name().and_then(|value| value.to_str()).unwrap_or("");
    let _ = crate::media::history::snapshot(&output);
    let (kind, preview_mesh) = if file_name.ends_with(".voxels.json") || extension == "json" {
        grid.save_json(&output)?;
        ("voxels json", grid.to_mesh())
    } else if extension == "vox" {
        grid.save_vox(&output)?;
        ("MagicaVoxel", grid.to_mesh())
    } else {
        let surface = grid.to_mesh();
        mesh_io::save(&surface, &output, args)?;
        ("mesh", surface)
    };
    let mut result = ToolOutput::text(format!(
        "Saved {} ({kind}, {} voxels, grid {}x{}x{}, cell {:.4}) from {}",
        output.display(),
        grid.count(),
        grid.dims[0],
        grid.dims[1],
        grid.dims[2],
        grid.cell,
        input.display()
    ))
    .with_structured(json!({
        "path": output.display().to_string(),
        "kind": kind,
        "voxels": grid.count(),
        "dims": grid.dims,
        "cell": grid.cell,
    }));
    if let Some(preview) = mesh_preview(args, &preview_mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

pub fn from_voxels(args: &Value) -> Result<ToolOutput, String> {
    let output = resolve_path(args, "output")?;
    let grid = if let Some(input) = optional_str(args, "path") {
        VoxelGrid::load_json(&paths::resolve_with(input, optional_str(args, "base"))?)?
    } else {
        let layers_value = args.get("layers").ok_or("from_voxels needs a path to a voxels file, or layers")?;
        let layers = voxel::parse_layers(layers_value)?;
        let palette = voxel::layer_palette(args.get("palette").ok_or("layers needs a palette")?)?;
        let cell = optional_f64(args, "cell", 1.0).max(1e-6);
        VoxelGrid::from_layers(&layers, &palette, cell)?
    };
    if grid.count() == 0 {
        return Err("the voxel model is empty".into());
    }
    let mut mesh = grid.to_mesh();
    transform_args(&mut mesh, args);
    save_mesh(args, &mesh, &output, &[format!("{} voxels", grid.count())], json!({ "voxels": grid.count() }))
}

pub fn boolean(args: &Value) -> Result<ToolOutput, String> {
    let (_, a) = load_mesh_key(args, "a")?;
    let (_, b) = load_mesh_key(args, "b")?;
    let output = resolve_path(args, "output")?;
    let operation = optional_str(args, "operation").unwrap_or("difference");
    let resolution = optional_u32(args, "resolution", 64).clamp(8, 160);
    let grid_a = VoxelGrid::from_mesh(&a, resolution, true)?;
    let grid_b = VoxelGrid::from_mesh(&b, resolution, true)?;
    let result = grid_a.boolean(&grid_b, operation)?;
    let mesh = result.to_mesh();
    save_mesh(
        args,
        &mesh,
        &output,
        &[format!("{operation} at resolution {resolution}")],
        json!({ "operation": operation, "voxels": result.count() }),
    )
}

/// Split a mesh into independent parts, one file each: per material (a gem per socket) or per
/// connected piece. Each part is a self-contained mesh with only its own vertices, UVs and
/// materials, so a tool can be run on it alone.
pub fn split(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let by = optional_str(args, "by").unwrap_or("material");
    let groups: Vec<(String, Vec<usize>)> = match by {
        "material" => mesh
            .materials
            .iter()
            .enumerate()
            .filter_map(|(index, material)| {
                let faces: Vec<usize> = mesh.faces.iter().enumerate().filter(|(_, face)| face.material == index).map(|(face, _)| face).collect();
                (!faces.is_empty()).then(|| (sanitize_name(&material.name), faces))
            })
            .collect(),
        "loose" => loose_groups(&mesh)
            .into_iter()
            .enumerate()
            .map(|(index, faces)| (format!("part{index}"), faces))
            .collect(),
        other => return Err(format!("unknown split mode '{other}' (material, loose)")),
    };
    if groups.is_empty() {
        return Err("nothing to split".into());
    }
    let extension = input.extension().and_then(|value| value.to_str()).unwrap_or("obj");
    let stem = input.file_stem().and_then(|value| value.to_str()).unwrap_or("mesh");
    let template = optional_str(args, "output").map(str::to_string);
    if let Some(template) = &template {
        validate_split_template(template)?;
    }
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut used_paths: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    // Every target is planned first, so a name collision fails before the first file is written.
    let mut planned: Vec<(String, Vec<usize>, std::path::PathBuf)> = Vec::new();
    for (index, (name, faces)) in groups.iter().enumerate() {
        // Different material names can sanitize to the same file name: suffix the repeats.
        let name = unique_part_name(&mut used_names, name);
        let path_text = match &template {
            Some(template) => template.replace("{index}", &index.to_string()).replace("{name}", &name),
            None => format!("{stem}_{index}_{name}.{extension}"),
        };
        let path = if std::path::Path::new(&path_text).is_absolute() {
            paths::resolve(&path_text)?
        } else {
            paths::resolve(&input.with_file_name(&path_text).to_string_lossy())?
        };
        let key = path.to_string_lossy().to_ascii_lowercase();
        if let Some(previous) = used_paths.insert(key, name.clone()) {
            return Err(format!("split parts '{previous}' and '{name}' would both write {}", path.display()));
        }
        planned.push((name, faces.clone(), path));
    }
    let mut written = Vec::new();
    for (name, faces, path) in &planned {
        let part = extract_faces(&mesh, faces);
        let _ = crate::media::history::snapshot(path);
        mesh_io::save(&part, path, args)?;
        written.push(json!({
            "path": path.display().to_string(),
            "name": name,
            "faces": part.faces.len(),
            "vertices": part.positions.len(),
            "materials": part.materials.len(),
        }));
    }
    let text = format!(
        "Split {} into {} part(s) by {by}:\n{}",
        input.display(),
        written.len(),
        written
            .iter()
            .map(|entry| format!(
                "{} ({} faces, {} vertices)",
                entry["path"].as_str().unwrap_or(""),
                entry["faces"],
                entry["vertices"]
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(ToolOutput::text(text).with_structured(json!({ "by": by, "parts": written })))
}

fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() || character == '-' { character } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('_').to_string();
    if trimmed.is_empty() { "part".to_string() } else { trimmed }
}

/// Keep part names unique: two materials can sanitize to the same file-name component.
fn unique_part_name(used: &mut std::collections::HashSet<String>, name: &str) -> String {
    if used.insert(name.to_string()) {
        return name.to_string();
    }
    let mut suffix = 2;
    loop {
        let candidate = format!("{name}_{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

/// A split output template must name each part: a constant path would write every part to one
/// file, silently keeping only the last.
fn validate_split_template(template: &str) -> Result<(), String> {
    if template.contains("{index}") || template.contains("{name}") {
        Ok(())
    } else {
        Err("output template must contain {index} or {name}".into())
    }
}

fn loose_groups(mesh: &Mesh) -> Vec<Vec<usize>> {
    let mut vertex_faces: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for (index, face) in mesh.faces.iter().enumerate() {
        for vertex in &face.indices {
            vertex_faces.entry(*vertex).or_default().push(index);
        }
    }
    let mut seen = vec![false; mesh.faces.len()];
    let mut groups = Vec::new();
    for start in 0..mesh.faces.len() {
        if seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let mut group = Vec::new();
        while let Some(face) = stack.pop() {
            group.push(face);
            for vertex in &mesh.faces[face].indices {
                for neighbour in vertex_faces.get(vertex).into_iter().flatten() {
                    if !seen[*neighbour] {
                        seen[*neighbour] = true;
                        stack.push(*neighbour);
                    }
                }
            }
        }
        group.sort_unstable();
        groups.push(group);
    }
    groups
}

/// Clean a mesh up: weld, drop bad faces, close holes, turn the normals outward.
pub fn repair(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let mut notes = Vec::new();
    if optional_bool(args, "weld", true) {
        let extent = mesh.bounds().size();
        let tolerance = optional_f64(args, "tolerance", extent.x.max(extent.y).max(extent.z).max(1.0) * 1e-6);
        let before = mesh.positions.len();
        mesh.weld(tolerance);
        notes.push(format!("{} vertices welded", before.saturating_sub(mesh.positions.len())));
    }
    if optional_bool(args, "remove_degenerate", true) {
        notes.push(format!("{} degenerate faces removed", mesh.remove_degenerate()));
    }
    if optional_bool(args, "remove_duplicates", true) {
        notes.push(format!("{} duplicate faces removed", mesh.remove_duplicate_faces()));
    }
    if optional_bool(args, "fill_holes", true) {
        let max_hole = optional_u32(args, "max_hole", 64).clamp(3, 4096) as usize;
        notes.push(format!("{} holes filled", mesh.fill_holes(max_hole)));
    }
    if optional_bool(args, "fix_normals", true) {
        notes.push(format!("{} faces flipped outward", mesh.orient_outward()));
    }
    let watertight = mesh.is_watertight();
    notes.push(if watertight { "watertight".into() } else { "not watertight".to_string() });
    save_mesh(args, &mesh, &output, &notes, json!({ "watertight": watertight }))
}

/// A box from `{min: [x, y, z], max: [x, y, z]}` or `[minx, miny, minz, maxx, maxy, maxz]`.
fn parse_bounds(value: &Value) -> Result<(Vec3, Vec3), String> {
    let (min, max) = if let Some(object) = value.as_object() {
        let read = |key: &str| object.get(key).map(|value| Vec3::from_json(value, Vec3::default())).unwrap_or_default();
        (read("min"), read("max"))
    } else if let Some(items) = value.as_array().filter(|items| items.len() == 6) {
        let numbers: Vec<f64> = items.iter().filter_map(Value::as_f64).collect();
        if numbers.len() != 6 {
            return Err("bounds needs six numbers".into());
        }
        (Vec3::new(numbers[0], numbers[1], numbers[2]), Vec3::new(numbers[3], numbers[4], numbers[5]))
    } else {
        return Err("bounds must be {min, max} or six numbers".into());
    };
    let low = Vec3::new(min.x.min(max.x), min.y.min(max.y), min.z.min(max.z));
    let high = Vec3::new(min.x.max(max.x), min.y.max(max.y), min.z.max(max.z));
    Ok((low, high))
}

/// The [u0, v0, u1, v1] rectangle, ordered.
fn parse_uv_rect(value: &Value) -> Result<[f64; 4], String> {
    let numbers: Vec<f64> = value.as_array().map(|items| items.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
    if numbers.len() != 4 {
        return Err("uv must be [u0, v0, u1, v1]".into());
    }
    Ok([
        numbers[0].min(numbers[2]),
        numbers[1].min(numbers[3]),
        numbers[0].max(numbers[2]),
        numbers[1].max(numbers[3]),
    ])
}

/// The Minecraft/Blockbench direction a face points in.
fn face_direction(mesh: &Mesh, face: &crate::media::mesh::Face) -> &'static str {
    if face.indices.len() < 3 {
        return "";
    }
    let at = |corner: usize| mesh.positions.get(face.indices[corner] as usize).copied().unwrap_or_default();
    let normal = (at(1) - at(0)).cross(at(2) - at(0));
    let (x, y, z) = (normal.x.abs(), normal.y.abs(), normal.z.abs());
    if x >= y && x >= z {
        if normal.x >= 0.0 { "east" } else { "west" }
    } else if y >= x && y >= z {
        if normal.y >= 0.0 { "up" } else { "down" }
    } else if normal.z >= 0.0 {
        "south"
    } else {
        "north"
    }
}

/// Remove (or keep only) faces matching material, bounds, UV region or direction.
pub fn remove_faces(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let material = args.get("material").and_then(|value| match value {
        Value::String(name) => Some(name.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    });
    let bounds = args.get("bounds").map(parse_bounds).transpose()?;
    let uv_rect = args.get("uv").map(parse_uv_rect).transpose()?;
    let direction = optional_str(args, "direction").map(str::to_string);
    if material.is_none() && bounds.is_none() && uv_rect.is_none() && direction.is_none() {
        return Err("give at least one selector: material, bounds, uv or direction".into());
    }
    let matches: Vec<bool> = mesh
        .faces
        .iter()
        .map(|face| {
            if let Some(only) = &material {
                let named = mesh.materials.get(face.material).is_some_and(|entry| &entry.name == only);
                if !named && only.parse::<usize>().ok() != Some(face.material) {
                    return false;
                }
            }
            if let Some((low, high)) = bounds {
                let mut centroid = Vec3::default();
                for index in &face.indices {
                    centroid = centroid + mesh.positions.get(*index as usize).copied().unwrap_or_default();
                }
                centroid = centroid * (1.0 / face.indices.len().max(1) as f64);
                let inside = (0..3).all(|axis| centroid.axis(axis) >= low.axis(axis) && centroid.axis(axis) <= high.axis(axis));
                if !inside {
                    return false;
                }
            }
            if let Some([u0, v0, u1, v1]) = uv_rect {
                let Some(uvs) = &face.texcoords else { return false };
                let values: Vec<[f64; 2]> = uvs.iter().filter_map(|uv| mesh.texcoords.get(*uv as usize).copied()).collect();
                if values.is_empty() {
                    return false;
                }
                let min_u = values.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min);
                let min_v = values.iter().map(|uv| uv[1]).fold(f64::INFINITY, f64::min);
                let max_u = values.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max);
                let max_v = values.iter().map(|uv| uv[1]).fold(f64::NEG_INFINITY, f64::max);
                if max_u < u0 || min_u > u1 || max_v < v0 || min_v > v1 {
                    return false;
                }
            }
            if let Some(direction) = &direction {
                if face_direction(&mesh, face) != direction {
                    return false;
                }
            }
            true
        })
        .collect();
    let matched = matches.iter().filter(|matched| **matched).count();
    if matched == 0 {
        return Err("no face matched the selectors".into());
    }
    let keep_matching = optional_bool(args, "invert", false);
    let before = mesh.faces.len();
    mesh.faces = mesh.faces.into_iter().zip(matches).filter(|(_, matched)| *matched == keep_matching).map(|(face, _)| face).collect();
    mesh.compact_positions();
    let removed = before - mesh.faces.len();
    save_mesh(
        args,
        &mesh,
        &output,
        &[format!("{matched} face(s) matched, {removed} removed, {} kept", mesh.faces.len())],
        json!({ "matched": matched, "removed": removed }),
    )
}

/// Reduce the triangle count by vertex clustering.
pub fn decimate(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let before = mesh.triangle_count();
    let target = match args.get("triangles").and_then(Value::as_u64) {
        Some(target) => target as usize,
        None => (before as f64 * optional_f64(args, "ratio", 0.5).clamp(0.01, 1.0)).round() as usize,
    };
    // The schema minimum is enforced here too: a target of zero would save an empty mesh.
    if target == 0 {
        return Err("triangles must be at least 1".into());
    }
    if target >= before {
        return Err(format!("the mesh already has {before} triangles - give a target below that"));
    }
    mesh.decimate(target);
    let after = mesh.triangle_count();
    if after == 0 {
        return Err(format!("decimation to {target} triangles removed every triangle - use a higher target"));
    }
    if after >= before {
        return Err("decimation could not remove anything".into());
    }
    save_mesh(args, &mesh, &output, &[format!("{before} triangles -> {after}")], json!({ "before": before, "after": after }))
}

/// A mesh holding only the given faces, with their vertices, UVs and materials renumbered.
fn extract_faces(mesh: &Mesh, faces: &[usize]) -> Mesh {
    let mut part = Mesh::new();
    part.materials.clear();
    let mut materials: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut positions: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    let mut texcoords: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    for face_index in faces {
        let face = &mesh.faces[*face_index];
        let material = *materials.entry(face.material).or_insert_with(|| {
            part.materials.push(mesh.materials[face.material].clone());
            part.materials.len() - 1
        });
        let indices: Vec<u32> = face
            .indices
            .iter()
            .map(|index| {
                *positions.entry(*index).or_insert_with(|| {
                    part.positions.push(mesh.positions[*index as usize]);
                    part.positions.len() as u32 - 1
                })
            })
            .collect();
        match &face.texcoords {
            Some(uvs) => {
                let mapped: Vec<u32> = uvs
                    .iter()
                    .map(|uv| {
                        *texcoords.entry(*uv).or_insert_with(|| {
                            part.texcoords.push(mesh.texcoords[*uv as usize]);
                            part.texcoords.len() as u32 - 1
                        })
                    })
                    .collect();
                part.add_face_uv(indices, mapped, material);
            }
            None => part.add_face(indices, material),
        }
    }
    part
}

// ---------------------------------------------------------------------------------------------
// Rendering and export
// ---------------------------------------------------------------------------------------------

fn view_angles(view: &str) -> Result<(f64, f64), String> {
    Ok(match view {
        "perspective" => (35.0, 25.0),
        "front" => (0.0, 0.0),
        "back" => (180.0, 0.0),
        "right" | "side" => (90.0, 0.0),
        "left" => (-90.0, 0.0),
        "top" => (0.0, 89.0),
        "bottom" => (0.0, -89.0),
        other => {
            return Err(format!(
                "unknown view '{other}' (perspective, front, back, left, right, side, top, bottom, quad)"
            ))
        }
    })
}

fn render_options(args: &Value, width: u32, height: u32, yaw: f64, pitch: f64) -> Result<RenderOptions, String> {
    let background = optional_color(args, "background", Rgba([24, 24, 32, 255]))?.0;
    let background2 = args.get("background2").map(parse_color).transpose()?.map(|color| color.0);
    let mode = match optional_str(args, "mode").unwrap_or("material") {
        "material" => RenderMode::Material,
        "solid" => RenderMode::Solid,
        "clay" => RenderMode::Clay,
        "normal" => RenderMode::Normal,
        "uv" => RenderMode::Uv,
        "depth" => RenderMode::Depth,
        other => return Err(format!("unknown render mode '{other}' (material, solid, clay, normal, uv, depth)")),
    };
    Ok(RenderOptions {
        width,
        height,
        yaw,
        pitch,
        zoom: optional_f64(args, "zoom", 1.0),
        orthographic: optional_bool(args, "orthographic", false),
        fov: optional_f64(args, "fov", 45.0),
        background,
        background2,
        wireframe: optional_bool(args, "wireframe", false),
        smooth: optional_bool(args, "smooth", true),
        linear_texture: optional_str(args, "texture_filter") == Some("linear"),
        supersample: optional_u32(args, "supersample", 2).clamp(1, 4),
        mode,
        solid_color: optional_color(args, "color", Rgba([230, 128, 64, 255]))?.0,
        shadow: optional_bool(args, "shadow", true),
        grid: optional_bool(args, "grid", optional_bool(args, "ground", false)),
        axes: optional_bool(args, "axes", false),
        pose: None,
        light: Vec3::new(-0.4, 0.8, 0.55),
    })
}

pub fn render_mesh(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let view = optional_str(args, "view").unwrap_or("perspective");
    let width = optional_u32(args, "width", optional_u32(args, "size", 640)).clamp(32, 4096);
    let height = optional_u32(args, "height", optional_u32(args, "size", 640)).clamp(32, 4096);
    let image = if view == "quad" {
        let tile_width = (width / 2).max(32);
        let tile_height = (height / 2).max(32);
        let mut canvas = RgbaImage::from_pixel(tile_width * 2, tile_height * 2, Rgba([16, 16, 20, 255]));
        for (index, (label, angles)) in [("perspective", (35.0, 25.0)), ("front", (0.0, 0.0)), ("right", (90.0, 0.0)), ("top", (0.0, 89.0))]
            .into_iter()
            .enumerate()
        {
            let options = render_options(args, tile_width, tile_height, angles.0, angles.1)?;
            let tile = render::render(&mesh, &options);
            let x = (index as u32 % 2) * tile_width;
            let y = (index as u32 / 2) * tile_height;
            image::imageops::overlay(&mut canvas, &tile, x as i64, y as i64);
            draw_text_block(
                &mut canvas,
                label,
                x as i64 + 9,
                y as i64 + 9,
                2,
                Rgba([0, 0, 0, 200]),
                1.0,
                0,
                "left",
            );
            draw_text_block(
                &mut canvas,
                label,
                x as i64 + 8,
                y as i64 + 8,
                2,
                Rgba([255, 255, 255, 235]),
                1.0,
                0,
                "left",
            );
        }
        canvas
    } else {
        let (default_yaw, default_pitch) = view_angles(view)?;
        let yaw = optional_f64(args, "yaw", default_yaw);
        let pitch = optional_f64(args, "pitch", default_pitch);
        let options = render_options(args, width, height, yaw, pitch)?;
        render::render(&mesh, &options)
    };
    if let Some(output) = optional_str(args, "output") {
        let output = paths::resolve_with(output, optional_str(args, "base"))?;
        crate::media::image_tools::save_image(&image, &output)?;
    }
    let png = crate::media::image_tools::encode_png(&image)?;
    Ok(ToolOutput::text(format!(
        "Rendered {} ({}x{}, view {view})",
        input.display(),
        image.width(),
        image.height()
    ))
    .with_structured(json!({
        "path": input.display().to_string(),
        "width": image.width(),
        "height": image.height(),
        "view": view,
    }))
    .with_image("image/png", png))
}

pub fn export(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let output = resolve_path(args, "output")?;
    let extension = output.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let _ = crate::media::history::snapshot(&output);
    if extension == "vox" {
        let resolution = optional_u32(args, "resolution", 128).clamp(4, 192);
        let grid = VoxelGrid::from_mesh(&mesh, resolution, true)?;
        grid.save_vox(&output)?;
        let mut result = ToolOutput::text(format!(
            "Saved {} (MagicaVoxel, {} voxels, grid {}x{}x{}) from {}",
            output.display(),
            grid.count(),
            grid.dims[0],
            grid.dims[1],
            grid.dims[2],
            input.display()
        ))
        .with_structured(json!({ "path": output.display().to_string(), "format": "vox", "voxels": grid.count() }));
        if let Some(preview) = mesh_preview(args, &grid.to_mesh())? {
            result.images.push(preview);
        }
        return Ok(result);
    }
    mesh_io::save(&mesh, &output, args)?;
    let mut result = ToolOutput::text(format!(
        "Saved {} ({} format, {} triangles) from {}",
        output.display(),
        extension,
        mesh.triangle_count(),
        input.display()
    ))
    .with_structured(json!({ "path": output.display().to_string(), "format": extension, "triangles": mesh.triangle_count() }));
    if let Some(preview) = mesh_preview(args, &mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

// ---------------------------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------------
// Blockbench-style modeling and model formats
// ---------------------------------------------------------------------------------------------

pub fn cube(args: &Value) -> Result<ToolOutput, String> {
    let path = resolve_path(args, "path")?;
    let (mesh, info) = crate::media::blockbench::cube(args)?;
    let notes = vec![
        format!("{} faces, {} UVs", mesh.faces.len(), mesh.texcoords.len()),
        if info["boxUv"].as_bool().unwrap_or(false) { "box UV".to_string() } else { "per-face UV".to_string() },
    ];
    save_mesh(args, &mesh, &path, &notes, info)
}

pub fn uv_assign(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let info = crate::media::blockbench::assign_face_uvs(&mut mesh, args)?;
    save_mesh(args, &mesh, &output, &["face UVs assigned".to_string()], info)
}

pub fn symmetry(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let axis = optional_str(args, "axis").unwrap_or("x");
    let center = args.get("center").and_then(Value::as_f64);
    let mirror_uv = optional_bool(args, "mirror_uv", true);
    let weld = optional_bool(args, "weld", false);
    let info = crate::media::blockbench::symmetry(&mut mesh, axis, center, mirror_uv, weld)?;
    save_mesh(args, &mesh, &output, &[format!("mirrored across {axis}")], info)
}

pub fn import_model(args: &Value) -> Result<ToolOutput, String> {
    let input = resolve_path(args, "path")?;
    let output = resolve_path(args, "output")?;
    let texture_dir = match optional_str(args, "texture_dir") {
        Some(directory) => paths::resolve_with(directory, optional_str(args, "base"))?,
        None => output.parent().unwrap_or(Path::new(".")).to_path_buf(),
    };
    let imported = crate::media::model_io::import(&input, &texture_dir)?;
    let mut mesh = imported.mesh;
    transform_args(&mut mesh, args);
    let textures: Vec<String> = imported.textures.iter().map(|path| path.display().to_string()).collect();
    let mut notes = imported.notes.clone();
    notes.push(format!("{} texture(s)", textures.len()));
    save_mesh(
        args,
        &mesh,
        &output,
        &notes,
        json!({ "kind": imported.kind, "textures": textures }),
    )
}

pub fn export_model(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let output = resolve_path(args, "output")?;
    let texture = match optional_str(args, "texture") {
        Some(texture) => Some(paths::resolve_with(texture, optional_str(args, "base"))?),
        None => None,
    };
    let texture_size = crate::media::blockbench::texture_size(args, texture.as_deref().and_then(|path| path.to_str()));
    let name = optional_str(args, "name").unwrap_or("easy-mcp");
    let extension = output.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let file_name = output.file_name().and_then(|value| value.to_str()).unwrap_or("");
    let requested = optional_str(args, "format").unwrap_or("auto");
    let info = if requested == "bbmodel" || (requested == "auto" && extension == "bbmodel") {
        crate::media::model_io::export_bbmodel(&mesh, &output, texture.as_deref(), texture_size, name)?
    } else if requested == "bedrock" || (requested == "auto" && file_name.ends_with(".geo.json")) {
        crate::media::model_io::export_bedrock(&mesh, &output, texture_size, name)?
    } else if requested == "java" || (requested == "auto" && extension == "json") {
        crate::media::model_io::export_java(&mesh, &output, texture.as_deref(), texture_size, name)?
    } else {
        return Err("export_model writes .json (Minecraft Java), .geo.json (Bedrock) or .bbmodel - or pass format".into());
    };
    let format_name = info.get("format").and_then(Value::as_str).unwrap_or("model").to_string();
    let mut result = ToolOutput::text(format!("Saved {} ({format_name}) from {}", output.display(), input.display())).with_structured(info);
    if let Some(preview) = mesh_preview(args, &mesh)? {
        result.images.push(preview);
    }
    Ok(result)
}

/// Most pixels one turntable may hold: a frame is four bytes per pixel, so this is a
/// few hundred megabytes at most instead of the gigabyte a 240-frame 1024 render would take.
const MAX_TURNTABLE_PIXELS: u64 = 64_000_000;

fn check_turntable_size(frames: u32, size: u32) -> Result<(), String> {
    let total_pixels = frames as u64 * size as u64 * size as u64;
    if total_pixels > MAX_TURNTABLE_PIXELS {
        return Err(format!(
            "{frames} frames at {size}x{size} is {total_pixels} pixels - too large to buffer (at most {MAX_TURNTABLE_PIXELS}); use fewer frames or a smaller size"
        ));
    }
    Ok(())
}

pub fn turntable(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let output = resolve_path(args, "output")?;
    let frames = optional_u32(args, "frames", 24).clamp(2, 240);
    let size = optional_u32(args, "size", 384).clamp(64, 1024);
    check_turntable_size(frames, size)?;
    let delay = optional_u32(args, "delay_ms", 80).clamp(10, 5000);
    let pitch = optional_f64(args, "pitch", 20.0);
    let start = optional_f64(args, "start", 35.0);
    let clockwise = optional_bool(args, "clockwise", true);
    let mut gif_frames = Vec::with_capacity(frames as usize);
    for index in 0..frames {
        let step = 360.0 * index as f64 / frames as f64;
        let yaw = start + if clockwise { step } else { -step };
        let options = render_options(args, size, size, yaw, pitch)?;
        gif_frames.push((render::render(&mesh, &options), delay));
    }
    let _ = crate::media::history::snapshot(&output);
    crate::media::image_tools::write_gif(&gif_frames, &output, true)?;
    let bytes = std::fs::read(&output).map_err(|error| format!("could not read back {}: {error}", output.display()))?;
    let mut result = ToolOutput::text(format!("Saved {} ({frames} frames, {size}x{size}) from {}", output.display(), input.display()))
        .with_structured(json!({ "path": output.display().to_string(), "frames": frames, "width": size, "height": size }));
    // A long animation at a high size is megabytes of base64; the file is there when it is
    // too big to be worth carrying through the conversation.
    if bytes.len() <= 2 * 1024 * 1024 {
        result = result.with_image("image/gif", bytes);
    } else {
        result.text.push_str(" - too large to show inline, open the file");
    }
    Ok(result)
}

// ---------------------------------------------------------------------------------------------
// Selection-aware queries, alignment, revoxel and history
// ---------------------------------------------------------------------------------------------

/// `pairs` for mesh_align: [[from, to], ...] or [{from, to}, ...].
fn parse_pairs(value: &Value) -> Result<Vec<([f64; 3], [f64; 3])>, String> {
    let items = value.as_array().ok_or("pairs must be an array")?;
    items
        .iter()
        .map(|item| {
            let (from, to) = if let Some(pair) = item.as_array().filter(|pair| pair.len() == 2) {
                (Vec3::from_json(&pair[0], Vec3::default()), Vec3::from_json(&pair[1], Vec3::default()))
            } else if let Some(object) = item.as_object() {
                (
                    Vec3::from_json(object.get("from").ok_or("a pair needs from")?, Vec3::default()),
                    Vec3::from_json(object.get("to").ok_or("a pair needs to")?, Vec3::default()),
                )
            } else {
                return Err("each pair is [[x, y, z], [x, y, z]] or {from, to}".to_string());
            };
            Ok(([from.x, from.y, from.z], [to.x, to.y, to.z]))
        })
        .collect()
}

pub fn align(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut mesh) = load_mesh(args)?;
    let output = output_or_input(args, &input)?;
    let pairs = parse_pairs(args.get("pairs").ok_or("align needs pairs")?)?;
    let info = mesh.align_points(&pairs)?;
    save_mesh(args, &mesh, &output, &[format!("{} point pair(s) aligned", pairs.len())], info)
}

pub fn uv_pick(args: &Value) -> Result<ToolOutput, String> {
    let (input, mesh) = load_mesh(args)?;
    let u = args.get("u").and_then(Value::as_f64).ok_or("uv_pick needs u")?;
    let v = args.get("v").and_then(Value::as_f64).ok_or("uv_pick needs v")?;
    let hit = crate::media::uv::pick(&mesh, u, v)
        .ok_or_else(|| format!("no face of {} covers UV ({u}, {v})", input.display()))?;
    let face = hit["face"].as_u64().unwrap_or(0);
    let point: Vec<f64> = hit["point"].as_array().map(|items| items.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
    Ok(ToolOutput::text(format!(
        "UV ({u:.4}, {v:.4}) is on face {face} at the 3D point ({:.4}, {:.4}, {:.4})",
        point.first().copied().unwrap_or(0.0),
        point.get(1).copied().unwrap_or(0.0),
        point.get(2).copied().unwrap_or(0.0)
    ))
    .with_structured(hit))
}

pub fn uv_project(args: &Value) -> Result<ToolOutput, String> {
    let (_, mesh) = load_mesh(args)?;
    let face = args.get("face").and_then(Value::as_u64).ok_or("uv_project needs face")? as usize;
    let point = Vec3::from_json(args.get("point").ok_or("uv_project needs point")?, Vec3::default());
    let uv = crate::media::uv::project_point(&mesh, face, [point.x, point.y, point.z])
        .ok_or_else(|| format!("face {face} is out of range or has no UVs"))?;
    Ok(ToolOutput::text(format!("face {face} -> UV ({:.4}, {:.4})", uv[0], uv[1])).with_structured(json!({ "face": face, "uv": uv })))
}

pub fn revoxel(args: &Value) -> Result<ToolOutput, String> {
    let input = resolve_path(args, "path")?;
    let output = resolve_path(args, "output")?;
    let extension = input.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let is_voxels_json = input.to_string_lossy().ends_with(".voxels.json");
    let grid = if extension == "vox" {
        VoxelGrid::load_vox(&input)?
    } else if is_voxels_json {
        VoxelGrid::load_json(&input)?
    } else {
        // Any mesh can be revoxelized: it is voxelized at `resolution` first.
        let mesh = mesh_io::load_with(&input, args)?;
        let resolution = optional_u32(args, "resolution", 64).clamp(4, 192);
        VoxelGrid::from_mesh(&mesh, resolution, true)?
    };
    if grid.count() == 0 {
        return Err("the voxel model is empty".into());
    }
    let style = optional_str(args, "style").unwrap_or("quads");
    let merge = optional_bool(args, "merge", true);
    let margin = optional_f64(args, "uv_margin", 0.02);
    let (mesh, stats) = crate::media::voxel::revoxel(&grid, style, merge, margin)?;
    save_mesh(args, &mesh, &output, &[format!("{} voxels rebuilt as {style}", grid.count())], stats)
}

pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    match name {
        "mesh_primitive" => primitive(args),
        "mesh_cube" => cube(args),
        "mesh_uv_assign" => uv_assign(args),
        "mesh_symmetry" => symmetry(args),
        "mesh_import_model" => import_model(args),
        "mesh_export_model" => export_model(args),
        "mesh_turntable" => turntable(args),
        "mesh_extrude" => extrude(args),
        "mesh_lathe" => lathe(args),
        "mesh_array" => array(args),
        "mesh_from_image" => from_image(args),
        "mesh_transform" => transform(args),
        "mesh_merge" => merge_meshes(args),
        "mesh_material" => material(args),
        "mesh_uv_unwrap" => uv_unwrap(args),
        "mesh_uv_transform" => uv_transform(args),
        "mesh_uv_pack" => uv_pack(args),
        "mesh_uv_layout" => uv_layout(args),
        "mesh_texture" => texture(args),
        "mesh_weld" => weld(args),
        "mesh_triangulate" => triangulate(args),
        "mesh_smooth" => smooth(args),
        "mesh_subdivide" => subdivide(args),
        "mesh_info" => info(args),
        "mesh_voxelize" => voxelize(args),
        "mesh_from_voxels" => from_voxels(args),
        "mesh_boolean" => boolean(args),
        "mesh_split" => split(args),
        "mesh_repair" => repair(args),
        "mesh_remove" => remove_faces(args),
        "mesh_decimate" => decimate(args),
        "mesh_render" => render_mesh(args),
        "mesh_export" => export(args),
        "mesh_align" => align(args),
        "mesh_uv_pick" => uv_pick(args),
        "mesh_uv_project" => uv_project(args),
        "mesh_revoxel" => revoxel(args),
        "mc_export_bundle" | "mc_model_lint" | "mc_display_pose" => crate::media::mc::execute(name, args),
        other => Err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_accept_objects_and_six_numbers() {
        let (low, high) = parse_bounds(&json!({ "min": [1, 2, 3], "max": [-1, 0, 5] })).unwrap();
        assert_eq!((low.x, low.y, low.z), (-1.0, 0.0, 3.0));
        assert_eq!((high.x, high.y, high.z), (1.0, 2.0, 5.0));
        let (low, high) = parse_bounds(&json!([0, 0, 0, 1, 1, 1])).unwrap();
        assert_eq!((low.x, high.z), (0.0, 1.0));
        assert!(parse_bounds(&json!([1, 2])).is_err());
    }

    #[test]
    fn a_cube_face_points_along_an_axis() {
        let cube = crate::media::mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        let directions: Vec<&str> = cube.faces.iter().map(|face| face_direction(&cube, face)).collect();
        assert_eq!(directions.len(), 6);
        for wanted in ["north", "south", "east", "west", "up", "down"] {
            assert!(directions.contains(&wanted), "{wanted} missing from {directions:?}");
        }
    }

    #[test]
    fn mirroring_and_negative_scale_flip_the_winding() {
        let cube = || crate::media::mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        // A reflection turns the mesh inside out unless the winding is flipped back.
        let mut mirrored = cube();
        transform_mesh(&mut mirrored, &json!({ "mirror": "x" })).unwrap();
        assert!(mirrored.is_watertight());
        assert!((mirrored.volume() - 8.0).abs() < 1e-9, "{}", mirrored.volume());
        // The same for an odd number of negative scale axes...
        let mut scaled = cube();
        transform_mesh(&mut scaled, &json!({ "scale": [-1, 1, 1] })).unwrap();
        assert!((scaled.volume() - 8.0).abs() < 1e-9, "{}", scaled.volume());
        // ...while mirror plus a negative scale is a rotation, not a reflection.
        let mut rotated = cube();
        transform_mesh(&mut rotated, &json!({ "mirror": "x", "scale": [-1, 1, 1] })).unwrap();
        assert!((rotated.volume() - 8.0).abs() < 1e-9, "{}", rotated.volume());
    }

    #[test]
    fn a_negative_size_is_a_reflection_too() {
        let mut cube = crate::media::mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        transform_mesh(&mut cube, &json!({ "size": -3.0 })).unwrap();
        assert!(cube.volume() > 0.0, "{}", cube.volume());
        assert!((cube.bounds().size().x - 3.0).abs() < 1e-9);
        // The explicit flip is still honored after the correction.
        let mut flipped = crate::media::mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        transform_mesh(&mut flipped, &json!({ "size": -3.0, "flip_normals": true })).unwrap();
        assert!(flipped.volume() < 0.0, "{}", flipped.volume());
    }

    #[test]
    fn an_inverted_empty_filter_selects_nothing() {
        let cube = crate::media::mesh::cube(Vec3::splat(1.0), [1, 2, 3, 255]);
        let filter = crate::media::select::FaceFilter::from_args(&json!({ "invert": true })).unwrap();
        assert!(filter_faces(&filter, &cube).is_empty());
        let filter = crate::media::select::FaceFilter::from_args(&json!({})).unwrap();
        assert_eq!(filter_faces(&filter, &cube).len(), cube.faces.len());
    }

    #[test]
    fn split_templates_must_name_each_part() {
        assert!(validate_split_template("part_{index}.obj").is_ok());
        assert!(validate_split_template("{name}.obj").is_ok());
        assert!(validate_split_template("one_file.obj").is_err());
        let mut used = std::collections::HashSet::new();
        assert_eq!(unique_part_name(&mut used, "part"), "part");
        assert_eq!(unique_part_name(&mut used, "part"), "part_2");
        assert_eq!(unique_part_name(&mut used, "part"), "part_3");
    }

    #[test]
    fn a_turntable_is_capped_by_total_pixels() {
        assert!(check_turntable_size(24, 384).is_ok());
        assert!(check_turntable_size(240, 1024).is_err());
    }

    /// A scratch workspace and state folder, so tool-level tests never touch the user's config.
    fn scratch(name: &str) -> (std::path::PathBuf, crate::config::TestConfigBase) {
        let root = std::env::temp_dir().join(format!("easy_mcp_tools_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("easy-mcp")).unwrap();
        let workspace = root.to_string_lossy().replace('\\', "/");
        std::fs::write(
            root.join("easy-mcp").join("config.json"),
            format!(r#"{{ "workspace": "{workspace}", "allowedRoots": ["{workspace}"] }}"#),
        )
        .unwrap();
        let config = crate::config::use_test_config_base(root.clone());
        (root, config)
    }

    #[test]
    fn material_replace_keeps_names_and_textures() {
        let (root, _config) = scratch("material_replace");
        let path = root.join("model.obj");
        let mut mesh = crate::media::mesh::cube(Vec3::splat(1.0), [10, 20, 30, 255]);
        mesh.materials[0].name = "body".into();
        mesh.materials[0].texture = Some("skin.png".into());
        mesh_io::save(&mesh, &path, &json!({})).unwrap();
        material(&json!({ "path": path.to_string_lossy(), "action": "replace", "from": "#0a141e", "to": "#ff0000" })).unwrap();
        let loaded = mesh_io::load(&path).unwrap();
        assert_eq!(loaded.materials.len(), 1);
        assert_eq!(loaded.materials[0].name, "body");
        assert!(loaded.materials[0].texture.is_some());
        assert_eq!(loaded.materials[0].color, [255, 0, 0, 255]);
        // A from color that matches nothing leaves the materials (and the file) alone.
        material(&json!({ "path": path.to_string_lossy(), "action": "replace", "from": "#123456", "to": "#00ff00" })).unwrap();
        let loaded = mesh_io::load(&path).unwrap();
        assert_eq!(loaded.materials[0].color, [255, 0, 0, 255]);
        assert_eq!(loaded.materials[0].name, "body");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decimate_rejects_a_zero_target() {
        let (root, _config) = scratch("decimate_zero");
        let path = root.join("cube.obj");
        mesh_io::save(&crate::media::mesh::cube(Vec3::splat(1.0), [1, 2, 3, 255]), &path, &json!({})).unwrap();
        let error = decimate(&json!({ "path": path.to_string_lossy(), "triangles": 0 })).unwrap_err();
        assert!(error.contains("at least 1"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uv_edits_snapshot_the_previous_file() {
        let (root, _config) = scratch("uv_history");
        let path = root.join("cube.obj");
        let mut cube = crate::media::mesh::cube(Vec3::splat(1.0), [1, 2, 3, 255]);
        crate::media::uv::unwrap(&mut cube, &Default::default()).unwrap();
        mesh_io::save(&cube, &path, &json!({})).unwrap();
        let args = json!({ "path": path.to_string_lossy(), "action": "transform", "offset": [0.1, 0.1] });
        uv_transform(&args).unwrap();
        assert!(!crate::media::history::list(&path, 10).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
