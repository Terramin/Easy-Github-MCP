//! UV unwrapping, UV editing, texture generation/sampling and baking.
//!
//! UVs are stored per face corner (`Mesh::texcoords` + `Face::texcoords`), so seams are free:
//! two faces sharing a vertex can still use different coordinates. The convention is image
//! style - u to the right, v downward - matching glTF and how textures are sampled here.

use std::collections::{HashMap, VecDeque};

use image::{Rgba, RgbaImage};
use serde_json::{json, Value};

use crate::media::mesh::Mesh;
use crate::media::vecmath::Vec3;

pub struct UnwrapOptions {
    pub mode: String,
    pub axis: String,
    pub angle: f64,
    pub margin: f64,
    pub scale: f64,
    pub rotate: f64,
    pub pack: bool,
}

impl Default for UnwrapOptions {
    fn default() -> UnwrapOptions {
        UnwrapOptions { mode: "box".into(), axis: "z".into(), angle: 66.0, margin: 0.02, scale: 1.0, rotate: 0.0, pack: true }
    }
}

fn face_normal(mesh: &Mesh, face: usize) -> Vec3 {
    let indices = &mesh.faces[face].indices;
    if indices.len() < 3 {
        return Vec3::new(0.0, 1.0, 0.0);
    }
    let a = mesh.positions[indices[0] as usize];
    let b = mesh.positions[indices[1] as usize];
    let c = mesh.positions[indices[2] as usize];
    (b - a).cross(c - a).normalized()
}

fn planar_uv(point: Vec3, axis: &str) -> [f64; 2] {
    match axis {
        "x" => [point.z, -point.y],
        "y" => [point.x, point.z],
        _ => [point.x, -point.y],
    }
}

/// Dominant-axis cube projection: which two world axes become u/v, and their signs.
fn box_projection(normal: Vec3) -> (usize, usize, f64, f64) {
    let absolute = [normal.x.abs(), normal.y.abs(), normal.z.abs()];
    let axis = if absolute[0] >= absolute[1] && absolute[0] >= absolute[2] {
        0
    } else if absolute[1] >= absolute[2] {
        1
    } else {
        2
    };
    match axis {
        0 => {
            if normal.x >= 0.0 {
                (2, 1, -1.0, -1.0)
            } else {
                (2, 1, 1.0, -1.0)
            }
        }
        1 => {
            if normal.y >= 0.0 {
                (0, 2, 1.0, 1.0)
            } else {
                (0, 2, 1.0, -1.0)
            }
        }
        _ => {
            if normal.z >= 0.0 {
                (0, 1, 1.0, -1.0)
            } else {
                (0, 1, -1.0, -1.0)
            }
        }
    }
}

fn coordinate(point: Vec3, axis: usize) -> f64 {
    match axis {
        0 => point.x,
        1 => point.y,
        _ => point.z,
    }
}

/// Group faces into islands that are connected across edges gentler than `angle` degrees.
fn angle_islands(mesh: &Mesh, angle: f64) -> Vec<usize> {
    let threshold = angle.clamp(1.0, 179.0).to_radians().cos();
    let normals: Vec<Vec3> = (0..mesh.faces.len()).map(|face| face_normal(mesh, face)).collect();
    let mut edge_faces: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for (face_index, face) in mesh.faces.iter().enumerate() {
        for index in 0..face.indices.len() {
            let a = face.indices[index];
            let b = face.indices[(index + 1) % face.indices.len()];
            if a == b {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            edge_faces.entry(key).or_default().push(face_index);
        }
    }
    let mut islands = vec![usize::MAX; mesh.faces.len()];
    let mut next = 0usize;
    for start in 0..mesh.faces.len() {
        if islands[start] != usize::MAX {
            continue;
        }
        islands[start] = next;
        let mut queue = VecDeque::from([start]);
        while let Some(face) = queue.pop_front() {
            for index in 0..mesh.faces[face].indices.len() {
                let a = mesh.faces[face].indices[index];
                let b = mesh.faces[face].indices[(index + 1) % mesh.faces[face].indices.len()];
                let key = if a < b { (a, b) } else { (b, a) };
                let Some(neighbors) = edge_faces.get(&key) else { continue };
                for neighbor in neighbors {
                    if islands[*neighbor] == usize::MAX && normals[face].dot(normals[*neighbor]) >= threshold {
                        islands[*neighbor] = next;
                        queue.push_back(*neighbor);
                    }
                }
            }
        }
        next += 1;
    }
    islands
}

/// Shelf-pack island rectangles `(min_u, min_v, max_u, max_v)` into a square atlas with one
/// uniform scale. Returns each island's offset and the scale factor.
fn shelf_pack(bounds: &[(f64, f64, f64, f64)], margin: f64) -> (Vec<(f64, f64)>, f64) {
    let margin = margin.max(0.0);
    let mut order: Vec<usize> = (0..bounds.len()).collect();
    order.sort_by(|a, b| {
        let height_a = bounds[*a].3 - bounds[*a].1;
        let height_b = bounds[*b].3 - bounds[*b].1;
        height_b.partial_cmp(&height_a).unwrap_or(std::cmp::Ordering::Equal)
    });
    let total_area: f64 = bounds.iter().map(|b| (b.2 - b.0 + margin) * (b.3 - b.1 + margin)).sum();
    let widest = bounds.iter().map(|b| b.2 - b.0).fold(0.0, f64::max);
    let atlas_width = (total_area.sqrt() * 1.1).max(widest + margin * 2.0).max(1e-9);
    let mut offsets = vec![(0.0, 0.0); bounds.len()];
    let mut x = margin;
    let mut y = margin;
    let mut row_height = 0.0;
    for island in order {
        let width = bounds[island].2 - bounds[island].0;
        let height = bounds[island].3 - bounds[island].1;
        if x > margin && x + width + margin > atlas_width {
            x = margin;
            y += row_height + margin;
            row_height = 0.0;
        }
        offsets[island] = (x, y);
        x += width + margin;
        row_height = row_height.max(height);
    }
    let atlas_height = y + row_height + margin;
    let factor = 1.0 / atlas_width.max(atlas_height).max(1e-9);
    (offsets, factor)
}

pub fn unwrap(mesh: &mut Mesh, options: &UnwrapOptions) -> Result<Value, String> {
    if mesh.faces.is_empty() {
        return Err("the mesh has no faces to unwrap".into());
    }
    let bounds = mesh.bounds();
    let center = bounds.center();
    let radius = (bounds.size().length() * 0.5).max(1e-9);
    let mode = options.mode.as_str();
    if !matches!(options.axis.as_str(), "x" | "y" | "z") {
        return Err(format!("unknown projection axis '{}' (x, y, z)", options.axis));
    }
    let groups: Vec<usize> = match mode {
        "planar" => vec![0; mesh.faces.len()],
        "box" => (0..mesh.faces.len())
            .map(|face| {
                let normal = face_normal(mesh, face);
                let absolute = [normal.x.abs(), normal.y.abs(), normal.z.abs()];
                let axis = if absolute[0] >= absolute[1] && absolute[0] >= absolute[2] {
                    0
                } else if absolute[1] >= absolute[2] {
                    1
                } else {
                    2
                };
                let value = coordinate(normal, axis);
                axis * 2 + if value >= 0.0 { 0 } else { 1 }
            })
            .collect(),
        "cylinder" | "sphere" => vec![0; mesh.faces.len()],
        "smart" | "angle" => angle_islands(mesh, options.angle),
        other => return Err(format!("unknown unwrap mode '{other}' (planar, box, cylinder, sphere, smart)")),
    };
    // Dense island ids: some projections may be unused.
    let mut remap: HashMap<usize, usize> = HashMap::new();
    let groups: Vec<usize> = groups
        .into_iter()
        .map(|group| {
            let next = remap.len();
            *remap.entry(group).or_insert(next)
        })
        .collect();
    let island_count = remap.len();
    let mut island_basis: Vec<(Vec3, Vec3)> = vec![(Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0)); island_count];
    if mode == "smart" || mode == "angle" {
        // Average normal per island, then a tangent frame around it.
        let mut sums = vec![Vec3::default(); island_count];
        for (face, group) in groups.iter().enumerate() {
            sums[*group] = sums[*group] + face_normal(mesh, face);
        }
        for (group, sum) in sums.iter().enumerate() {
            let normal = sum.normalized();
            let reference = if normal.y.abs() < 0.9 { Vec3::new(0.0, 1.0, 0.0) } else { Vec3::new(1.0, 0.0, 0.0) };
            let tangent = reference.cross(normal).normalized();
            let bitangent = normal.cross(tangent);
            island_basis[group] = (tangent, bitangent);
        }
    }
    let height = bounds.size().y.max(1e-9);
    let mut face_uvs: Vec<Vec<[f64; 2]>> = Vec::with_capacity(mesh.faces.len());
    for (face_index, face) in mesh.faces.iter().enumerate() {
        let normal = face_normal(mesh, face_index);
        let group = groups[face_index];
        let mut uvs = Vec::with_capacity(face.indices.len());
        for index in &face.indices {
            let point = mesh.positions[*index as usize] - center;
            let uv = match mode {
                "planar" => planar_uv(point, &options.axis),
                "box" => {
                    let (u_axis, v_axis, u_sign, v_sign) = box_projection(normal);
                    [coordinate(point, u_axis) * u_sign, coordinate(point, v_axis) * v_sign]
                }
                "cylinder" => [
                    point.z.atan2(point.x) / (2.0 * std::f64::consts::PI) + 0.5,
                    (height * 0.5 - point.y) / height,
                ],
                "sphere" => [
                    point.z.atan2(point.x) / (2.0 * std::f64::consts::PI) + 0.5,
                    (point.y / radius).clamp(-1.0, 1.0).acos() / std::f64::consts::PI,
                ],
                _ => {
                    let (tangent, bitangent) = island_basis[group];
                    [point.dot(tangent), -point.dot(bitangent)]
                }
            };
            uvs.push(uv);
        }
        // A face crossing the cylinder/sphere seam gets u values 1 apart; make it continuous.
        if (mode == "cylinder" || mode == "sphere") && !uvs.is_empty() {
            let min = uvs.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min);
            let max = uvs.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max);
            if max - min > 0.5 {
                for uv in &mut uvs {
                    if uv[0] < 0.5 {
                        uv[0] += 1.0;
                    }
                }
            }
        }
        if options.scale > 0.0 {
            for uv in &mut uvs {
                uv[0] *= options.scale;
                uv[1] *= options.scale;
            }
        }
        face_uvs.push(uvs);
    }
    if options.rotate.abs() > 1e-9 {
        let (sin, cos) = options.rotate.to_radians().sin_cos();
        for uvs in &mut face_uvs {
            for uv in uvs {
                let (u, v) = (uv[0], uv[1]);
                uv[0] = u * cos - v * sin;
                uv[1] = u * sin + v * cos;
            }
        }
    }
    // Bounds per island.
    let mut island_bounds = vec![(f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY); island_count];
    for (face, group) in groups.iter().enumerate() {
        for uv in &face_uvs[face] {
            let bounds = &mut island_bounds[*group];
            bounds.0 = bounds.0.min(uv[0]);
            bounds.1 = bounds.1.min(uv[1]);
            bounds.2 = bounds.2.max(uv[0]);
            bounds.3 = bounds.3.max(uv[1]);
        }
    }
    let margin = options.margin.max(0.0);
    if options.pack {
        // Shelf-pack the islands into a square atlas, keeping one uniform scale for all.
        let (offsets, factor) = shelf_pack(&island_bounds, margin);
        for (face, group) in groups.iter().enumerate() {
            let bounds = island_bounds[*group];
            let offset = offsets[*group];
            for uv in &mut face_uvs[face] {
                uv[0] = (uv[0] - bounds.0 + offset.0) * factor;
                uv[1] = (uv[1] - bounds.1 + offset.1) * factor;
            }
        }
    } else {
        for (face, group) in groups.iter().enumerate() {
            let bounds = island_bounds[*group];
            let width = (bounds.2 - bounds.0).max(1e-9);
            let height = (bounds.3 - bounds.1).max(1e-9);
            let factor = 1.0 / width.max(height);
            for uv in &mut face_uvs[face] {
                uv[0] = (uv[0] - bounds.0) * factor;
                uv[1] = (uv[1] - bounds.1) * factor;
            }
        }
    }
    // Store, deduplicating identical coordinates.
    let mut texcoords: Vec<[f64; 2]> = Vec::new();
    let mut lookup: HashMap<(i64, i64), u32> = HashMap::new();
    let mut index_lists: Vec<Vec<u32>> = Vec::with_capacity(face_uvs.len());
    for uvs in &face_uvs {
        let mut indices = Vec::with_capacity(uvs.len());
        for uv in uvs {
            let key = ((uv[0] * 1_000_000.0).round() as i64, (uv[1] * 1_000_000.0).round() as i64);
            let index = *lookup.entry(key).or_insert_with(|| {
                texcoords.push(*uv);
                (texcoords.len() - 1) as u32
            });
            indices.push(index);
        }
        index_lists.push(indices);
    }
    mesh.texcoords = texcoords;
    for (face, indices) in mesh.faces.iter_mut().zip(index_lists) {
        face.texcoords = Some(indices);
    }
    let all: Vec<[f64; 2]> = mesh.texcoords.clone();
    let min_u = all.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min);
    let min_v = all.iter().map(|uv| uv[1]).fold(f64::INFINITY, f64::min);
    let max_u = all.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max);
    let max_v = all.iter().map(|uv| uv[1]).fold(f64::NEG_INFINITY, f64::max);
    Ok(json!({
        "mode": mode,
        "islands": island_count,
        "texcoords": mesh.texcoords.len(),
        "faces": mesh.faces.len(),
        "bounds": { "min": [min_u, min_v], "max": [max_u, max_v] },
    }))
}

/// Repack the existing UV islands into the unit square without reprojecting them: every
/// connected piece of the mesh is one island, and all islands share one uniform scale.
pub fn pack(mesh: &mut Mesh, margin: f64) -> Result<Value, String> {
    if mesh.texcoords.is_empty() {
        return Err("the mesh has no UVs - run mesh_uv_unwrap first".into());
    }
    let groups = mesh.connected_faces();
    let mut island_of = vec![usize::MAX; mesh.faces.len()];
    for (island, faces) in groups.iter().enumerate() {
        for face in faces {
            island_of[*face] = island;
        }
    }
    let mut bounds = vec![(f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY); groups.len()];
    for (face_index, face) in mesh.faces.iter().enumerate() {
        let Some(uvs) = &face.texcoords else { continue };
        for uv in uvs {
            let Some(value) = mesh.texcoords.get(*uv as usize) else { continue };
            let entry = &mut bounds[island_of[face_index]];
            entry.0 = entry.0.min(value[0]);
            entry.1 = entry.1.min(value[1]);
            entry.2 = entry.2.max(value[0]);
            entry.3 = entry.3.max(value[1]);
        }
    }
    let usable: Vec<usize> = (0..groups.len()).filter(|island| bounds[*island].0.is_finite()).collect();
    let rects: Vec<(f64, f64, f64, f64)> = usable.iter().map(|island| bounds[*island]).collect();
    let (offsets, factor) = shelf_pack(&rects, margin);
    let mut offset_of = vec![(0.0, 0.0); groups.len()];
    for (slot, island) in usable.iter().enumerate() {
        offset_of[*island] = offsets[slot];
    }
    // Corners are rewritten into a fresh list: two islands may share an old texcoord index, and
    // each has to move with its own island.
    let old = mesh.texcoords.clone();
    let mut texcoords: Vec<[f64; 2]> = Vec::new();
    let mut lookup: HashMap<(i64, i64), u32> = HashMap::new();
    let mut preserved: HashMap<u32, u32> = HashMap::new();
    for (face_index, face) in mesh.faces.iter_mut().enumerate() {
        let Some(uvs) = &mut face.texcoords else { continue };
        let island = island_of[face_index];
        let (min_u, min_v, _, _) = bounds[island];
        let (offset_u, offset_v) = offset_of[island];
        for uv in uvs.iter_mut() {
            let value = old.get(*uv as usize).copied().unwrap_or([0.0, 0.0]);
            if !min_u.is_finite() || !value[0].is_finite() || !value[1].is_finite() {
                // An island (or corner) without usable coordinates is not packed: keep its
                // old value, so the face still points at the texcoord it had.
                let key = *uv;
                let index = *preserved.entry(key).or_insert_with(|| {
                    texcoords.push(value);
                    (texcoords.len() - 1) as u32
                });
                *uv = index;
                continue;
            }
            let mapped = [(value[0] - min_u + offset_u) * factor, (value[1] - min_v + offset_v) * factor];
            let key = ((mapped[0] * 1_000_000.0).round() as i64, (mapped[1] * 1_000_000.0).round() as i64);
            *uv = *lookup.entry(key).or_insert_with(|| {
                texcoords.push(mapped);
                (texcoords.len() - 1) as u32
            });
        }
    }
    mesh.texcoords = texcoords;
    Ok(json!({
        "islands": usable.len(),
        "texcoords": mesh.texcoords.len(),
        "bounds": { "min": [0.0, 0.0], "max": [1.0, 1.0] },
    }))
}

// ---------------------------------------------------------------------------------------------
// Per-face UV editing
// ---------------------------------------------------------------------------------------------

/// Validate a face list and drop repeats, so one operation never visits a face twice.
fn selected_faces(mesh: &Mesh, faces: &[usize]) -> Result<Vec<usize>, String> {
    if faces.is_empty() {
        return Err("no faces selected".into());
    }
    let mut seen = vec![false; mesh.faces.len()];
    let mut list = Vec::with_capacity(faces.len());
    for face in faces {
        if *face >= mesh.faces.len() {
            return Err(format!("face {face} is out of range (the mesh has {} faces)", mesh.faces.len()));
        }
        if !seen[*face] {
            seen[*face] = true;
            list.push(*face);
        }
    }
    Ok(list)
}

/// Reorder a point so the chosen axis becomes y - the frame the cylinder/sphere math assumes.
fn reaxis(point: Vec3, axis: &str) -> Vec3 {
    match axis {
        "x" => Vec3::new(point.z, point.x, point.y),
        "z" => Vec3::new(point.y, point.z, point.x),
        _ => point,
    }
}

/// Bounds of the UVs of just these faces, when they have any.
fn selected_uv_bounds(mesh: &Mesh, faces: &[usize]) -> Option<([f64; 2], [f64; 2])> {
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for face in faces {
        let Some(uvs) = mesh.faces.get(*face).and_then(|face| face.texcoords.as_ref()) else { continue };
        for index in uvs {
            let Some(uv) = mesh.texcoords.get(*index as usize) else { continue };
            min[0] = min[0].min(uv[0]);
            min[1] = min[1].min(uv[1]);
            max[0] = max[0].max(uv[0]);
            max[1] = max[1].max(uv[1]);
        }
    }
    if min[0].is_finite() {
        Some((min, max))
    } else {
        None
    }
}

/// Project only the given faces with the unwrap math, leaving every other face's UVs alone.
/// `mode` is planar, box, cylindrical (or radial) or sphere; `axis` is x, y or z (the cylinder's
/// length / the sphere's pole for cylindrical and sphere, the view axis for planar).
pub fn project(mesh: &mut Mesh, faces: &[usize], mode: &str, axis: &str) -> Result<Value, String> {
    let mode = match mode {
        "cylinder" | "radial" => "cylindrical",
        "planar" | "box" | "cylindrical" | "sphere" => mode,
        other => return Err(format!("unknown projection mode '{other}' (planar, box, cylindrical, sphere, radial)")),
    };
    let axis = match axis {
        "x" | "y" | "z" => axis,
        other => return Err(format!("unknown projection axis '{other}' (x, y, z)")),
    };
    let list = selected_faces(mesh, faces)?;
    let bounds = mesh.bounds();
    let center = bounds.center();
    let size = bounds.size();
    let radius = (size.length() * 0.5).max(1e-9);
    let height = reaxis(size, axis).y.max(1e-9);
    let mut projected = 0usize;
    for face_index in list {
        let indices = mesh.faces[face_index].indices.clone();
        if indices.len() < 3 {
            continue;
        }
        let normal = face_normal(mesh, face_index);
        let mut uvs = Vec::with_capacity(indices.len());
        for index in &indices {
            let point = mesh.positions.get(*index as usize).copied().unwrap_or_default() - center;
            let uv = match mode {
                "planar" => planar_uv(point, axis),
                "box" => {
                    let (u_axis, v_axis, u_sign, v_sign) = box_projection(normal);
                    [coordinate(point, u_axis) * u_sign, coordinate(point, v_axis) * v_sign]
                }
                "cylindrical" => {
                    let point = reaxis(point, axis);
                    [point.z.atan2(point.x) / (2.0 * std::f64::consts::PI) + 0.5, (height * 0.5 - point.y) / height]
                }
                _ => {
                    let point = reaxis(point, axis);
                    [point.z.atan2(point.x) / (2.0 * std::f64::consts::PI) + 0.5, (point.y / radius).clamp(-1.0, 1.0).acos() / std::f64::consts::PI]
                }
            };
            uvs.push(uv);
        }
        // A face crossing the cylinder/sphere seam gets u values 1 apart; make it continuous.
        if (mode == "cylindrical" || mode == "sphere") && !uvs.is_empty() {
            let min = uvs.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min);
            let max = uvs.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max);
            if max - min > 0.5 {
                for uv in &mut uvs {
                    if uv[0] < 0.5 {
                        uv[0] += 1.0;
                    }
                }
            }
        }
        let assigned: Vec<u32> = uvs
            .into_iter()
            .map(|uv| {
                mesh.texcoords.push(uv);
                (mesh.texcoords.len() - 1) as u32
            })
            .collect();
        mesh.faces[face_index].texcoords = Some(assigned);
        projected += 1;
    }
    mesh.compact_texcoords();
    let bounds = match selected_uv_bounds(mesh, faces) {
        Some((min, max)) => json!({ "min": min, "max": max }),
        None => Value::Null,
    };
    Ok(json!({ "mode": mode, "axis": axis, "faces": projected, "texcoords": mesh.texcoords.len(), "bounds": bounds }))
}

/// The pixel size of the first material texture that can be read.
fn texture_size(mesh: &Mesh) -> Option<(u32, u32)> {
    mesh.materials
        .iter()
        .filter_map(|material| material.texture.as_deref())
        .find_map(|path| image::open(path).ok().map(|image| image.to_rgba8().dimensions()))
}

/// Scale and move the selected faces' UVs so their bounding box fills the unit square, or the
/// given [x, y, width, height] rectangle (pixels when the mesh has a readable texture, otherwise
/// normalized coordinates).
pub fn fit(mesh: &mut Mesh, faces: &[usize], rect: Option<[f64; 4]>) -> Result<Value, String> {
    let list = selected_faces(mesh, faces)?;
    let mut corners: Vec<(usize, usize)> = Vec::new();
    let (mut min_u, mut min_v) = (f64::INFINITY, f64::INFINITY);
    let (mut max_u, mut max_v) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for face_index in &list {
        let Some(uvs) = &mesh.faces[*face_index].texcoords else { continue };
        for (corner, index) in uvs.iter().enumerate() {
            let Some(uv) = mesh.texcoords.get(*index as usize) else { continue };
            corners.push((*face_index, corner));
            min_u = min_u.min(uv[0]);
            min_v = min_v.min(uv[1]);
            max_u = max_u.max(uv[0]);
            max_v = max_v.max(uv[1]);
        }
    }
    if corners.is_empty() {
        return Err("the selected faces have no UVs - unwrap or project them first".into());
    }
    let [target_x, target_y, target_w, target_h] = match rect {
        Some([x, y, width, height]) => {
            if ![x, y, width, height].iter().all(|value| value.is_finite()) || width <= 0.0 || height <= 0.0 {
                return Err("rect must be [x, y, width, height] with a positive width and height".into());
            }
            match texture_size(mesh) {
                Some((texture_w, texture_h)) if texture_w > 0 && texture_h > 0 => {
                    [x / texture_w as f64, y / texture_h as f64, width / texture_w as f64, height / texture_h as f64]
                }
                _ => [x, y, width, height],
            }
        }
        None => [0.0, 0.0, 1.0, 1.0],
    };
    let span_u = max_u - min_u;
    let span_v = max_v - min_v;
    let scale_u = if span_u > 1e-12 { target_w / span_u } else { 1.0 };
    let scale_v = if span_v > 1e-12 { target_h / span_v } else { 1.0 };
    // Corners get fresh texcoords: a corner index may be shared with an unselected face, which
    // must not move. compact_texcoords then merges whatever ended up identical again.
    let mut moved: HashMap<u32, u32> = HashMap::new();
    for (face_index, corner) in corners {
        let old = mesh.faces[face_index].texcoords.as_ref().and_then(|uvs| uvs.get(corner)).copied().unwrap_or(u32::MAX);
        let Some(uv) = mesh.texcoords.get(old as usize).copied() else { continue };
        let fresh = match moved.get(&old) {
            Some(fresh) => *fresh,
            None => {
                mesh.texcoords.push([target_x + (uv[0] - min_u) * scale_u, target_y + (uv[1] - min_v) * scale_v]);
                let fresh = (mesh.texcoords.len() - 1) as u32;
                moved.insert(old, fresh);
                fresh
            }
        };
        if let Some(slot) = mesh.faces[face_index].texcoords.as_mut().and_then(|uvs| uvs.get_mut(corner)) {
            *slot = fresh;
        }
    }
    mesh.compact_texcoords();
    let bounds = match selected_uv_bounds(mesh, &list) {
        Some((min, max)) => json!({ "min": min, "max": max }),
        None => Value::Null,
    };
    Ok(json!({
        "faces": list.len(),
        "texcoords": mesh.texcoords.len(),
        "rect": [target_x, target_y, target_w, target_h],
        "bounds": bounds,
    }))
}

/// Laplacian smoothing on the UV graph of the selected faces: every corner moves toward the
/// average of the corners it shares an edge with.
pub fn relax(mesh: &mut Mesh, faces: &[usize], iterations: usize, strength: f64) -> Result<Value, String> {
    let list = selected_faces(mesh, faces)?;
    let mut node_of: HashMap<u32, usize> = HashMap::new();
    let mut nodes: Vec<u32> = Vec::new();
    for face_index in &list {
        let Some(uvs) = &mesh.faces[*face_index].texcoords else { continue };
        for index in uvs {
            if mesh.texcoords.get(*index as usize).is_some() && !node_of.contains_key(index) {
                node_of.insert(*index, nodes.len());
                nodes.push(*index);
            }
        }
    }
    if nodes.is_empty() {
        return Err("the selected faces have no UVs - unwrap or project them first".into());
    }
    let mut neighbours: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for face_index in &list {
        let Some(uvs) = &mesh.faces[*face_index].texcoords else { continue };
        let count = uvs.len();
        for corner in 0..count {
            let a = uvs[corner];
            let b = uvs[(corner + 1) % count];
            if let (Some(&a), Some(&b)) = (node_of.get(&a), node_of.get(&b)) {
                if a != b {
                    neighbours[a].push(b);
                    neighbours[b].push(a);
                }
            }
        }
    }
    for adjacent in &mut neighbours {
        adjacent.sort_unstable();
        adjacent.dedup();
    }
    let strength = strength.clamp(0.0, 1.0);
    let mut values: Vec<[f64; 2]> = nodes.iter().map(|index| mesh.texcoords[*index as usize]).collect();
    if iterations > 0 && strength > 0.0 {
        for _ in 0..iterations {
            let old = values.clone();
            for (node, adjacent) in neighbours.iter().enumerate() {
                if adjacent.is_empty() {
                    continue;
                }
                let mut sum = [0.0, 0.0];
                for neighbour in adjacent {
                    sum[0] += old[*neighbour][0];
                    sum[1] += old[*neighbour][1];
                }
                let count = adjacent.len() as f64;
                values[node][0] = old[node][0] + (sum[0] / count - old[node][0]) * strength;
                values[node][1] = old[node][1] + (sum[1] / count - old[node][1]) * strength;
            }
        }
        let mut remap: HashMap<u32, u32> = HashMap::new();
        for (node, old) in nodes.iter().enumerate() {
            mesh.texcoords.push(values[node]);
            remap.insert(*old, (mesh.texcoords.len() - 1) as u32);
        }
        for face_index in &list {
            if let Some(uvs) = &mut mesh.faces[*face_index].texcoords {
                for index in uvs.iter_mut() {
                    if let Some(fresh) = remap.get(index) {
                        *index = *fresh;
                    }
                }
            }
        }
        mesh.compact_texcoords();
    }
    let bounds = match selected_uv_bounds(mesh, &list) {
        Some((min, max)) => json!({ "min": min, "max": max }),
        None => Value::Null,
    };
    Ok(json!({
        "faces": list.len(),
        "corners": nodes.len(),
        "iterations": iterations,
        "strength": strength,
        "texcoords": mesh.texcoords.len(),
        "bounds": bounds,
    }))
}

fn barycentric_2d(a: [f64; 2], b: [f64; 2], c: [f64; 2], point: [f64; 2]) -> Option<(f64, f64, f64)> {
    let denominator = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
    if denominator.abs() < 1e-15 {
        return None;
    }
    let w1 = ((point[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (point[1] - a[1])) / denominator;
    let w2 = ((b[0] - a[0]) * (point[1] - a[1]) - (point[0] - a[0]) * (b[1] - a[1])) / denominator;
    Some((1.0 - w1 - w2, w1, w2))
}

/// The face whose UV triangle contains (u, v), with the interpolated 3D point and weights.
pub fn pick(mesh: &Mesh, u: f64, v: f64) -> Option<Value> {
    for (face_index, face) in mesh.faces.iter().enumerate() {
        if face.indices.len() < 3 {
            continue;
        }
        let Some(uv_indices) = &face.texcoords else { continue };
        if uv_indices.len() != face.indices.len() {
            continue;
        }
        for corner in 1..face.indices.len() - 1 {
            let corners = [0, corner, corner + 1];
            let mut uvs = [[0.0; 2]; 3];
            let mut points = [Vec3::default(); 3];
            let mut complete = true;
            for (slot, index) in corners.iter().enumerate() {
                match (mesh.texcoords.get(uv_indices[*index] as usize), mesh.positions.get(face.indices[*index] as usize)) {
                    (Some(uv), Some(point)) => {
                        uvs[slot] = *uv;
                        points[slot] = *point;
                    }
                    _ => {
                        complete = false;
                        break;
                    }
                }
            }
            if !complete {
                continue;
            }
            let Some((w0, w1, w2)) = barycentric_2d(uvs[0], uvs[1], uvs[2], [u, v]) else { continue };
            if w0 >= -1e-9 && w1 >= -1e-9 && w2 >= -1e-9 {
                let point = points[0] * w0 + points[1] * w1 + points[2] * w2;
                return Some(json!({
                    "face": face_index,
                    "triangle": corner - 1,
                    "point": [point.x, point.y, point.z],
                    "barycentric": [w0, w1, w2],
                    "uv": [u, v],
                }));
            }
        }
    }
    None
}

/// The UV of a 3D point via barycentric coordinates on the face's first triangle.
pub fn project_point(mesh: &Mesh, face: usize, point: [f64; 3]) -> Option<[f64; 2]> {
    let data = mesh.faces.get(face)?;
    if data.indices.len() < 3 {
        return None;
    }
    let uv_indices = data.texcoords.as_ref()?;
    let uvs = [
        *mesh.texcoords.get(*uv_indices.first()? as usize)?,
        *mesh.texcoords.get(*uv_indices.get(1)? as usize)?,
        *mesh.texcoords.get(*uv_indices.get(2)? as usize)?,
    ];
    let points = [
        *mesh.positions.get(data.indices[0] as usize)?,
        *mesh.positions.get(data.indices[1] as usize)?,
        *mesh.positions.get(data.indices[2] as usize)?,
    ];
    let target = Vec3::new(point[0], point[1], point[2]);
    let edge0 = points[1] - points[0];
    let edge1 = points[2] - points[0];
    let offset = target - points[0];
    let d00 = edge0.dot(edge0);
    let d01 = edge0.dot(edge1);
    let d11 = edge1.dot(edge1);
    let d20 = offset.dot(edge0);
    let d21 = offset.dot(edge1);
    let denominator = d00 * d11 - d01 * d01;
    if denominator.abs() < 1e-15 {
        return None;
    }
    let w1 = (d11 * d20 - d01 * d21) / denominator;
    let w2 = (d00 * d21 - d01 * d20) / denominator;
    let w0 = 1.0 - w1 - w2;
    Some([uvs[0][0] * w0 + uvs[1][0] * w1 + uvs[2][0] * w2, uvs[0][1] * w0 + uvs[1][1] * w1 + uvs[2][1] * w2])
}

/// Apply offset/scale/rotate/flip to only the given faces' corners. A texcoord shared with an
/// unselected face is duplicated first (like `fit` does), so the unselected neighbour never
/// moves.
pub fn transform(mesh: &mut Mesh, faces: &[usize], args: &Value) -> Result<Value, String> {
    if mesh.texcoords.is_empty() {
        return Err("the mesh has no UVs - run mesh_uv_unwrap first".into());
    }
    let list = selected_faces(mesh, faces)?;
    let offset = args
        .get("offset")
        .map(|value| Vec3::from_json(value, Vec3::default()))
        .map(|value| [value.x, value.y])
        .unwrap_or([0.0, 0.0]);
    let scale = args
        .get("scale")
        .map(|value| Vec3::from_json(value, Vec3::splat(1.0)))
        .map(|value| [value.x, value.y])
        .unwrap_or([1.0, 1.0]);
    let rotate = args.get("rotate").and_then(Value::as_f64).unwrap_or(0.0);
    let flip = args.get("flip").and_then(Value::as_str).unwrap_or("");
    if !matches!(flip, "" | "u" | "v" | "both") {
        return Err(format!("flip must be u, v or both, not '{flip}'"));
    }
    let (sin, cos) = rotate.to_radians().sin_cos();
    let apply = |uv: &mut [f64; 2]| {
        uv[0] *= scale[0];
        uv[1] *= scale[1];
        if rotate.abs() > 1e-9 {
            let (u, v) = (uv[0] - 0.5, uv[1] - 0.5);
            uv[0] = u * cos - v * sin + 0.5;
            uv[1] = u * sin + v * cos + 0.5;
        }
        uv[0] += offset[0];
        uv[1] += offset[1];
        if flip == "u" || flip == "both" {
            uv[0] = 1.0 - uv[0];
        }
        if flip == "v" || flip == "both" {
            uv[1] = 1.0 - uv[1];
        }
    };
    let mut moved: HashMap<u32, u32> = HashMap::new();
    for face_index in list {
        let Some(corners) = mesh.faces[face_index].texcoords.clone() else { continue };
        for (corner, old) in corners.iter().enumerate() {
            let fresh = match moved.get(old) {
                Some(fresh) => *fresh,
                None => {
                    let Some(mut uv) = mesh.texcoords.get(*old as usize).copied() else { continue };
                    apply(&mut uv);
                    mesh.texcoords.push(uv);
                    let fresh = (mesh.texcoords.len() - 1) as u32;
                    moved.insert(*old, fresh);
                    fresh
                }
            };
            if let Some(slot) = mesh.faces[face_index].texcoords.as_mut().and_then(|uvs| uvs.get_mut(corner)) {
                *slot = fresh;
            }
        }
    }
    mesh.compact_texcoords();
    Ok(info(mesh))
}

pub fn info(mesh: &Mesh) -> Value {
    let textured = mesh.materials.iter().filter(|material| material.texture.is_some()).count();
    let faces_with_uvs = mesh.faces.iter().filter(|face| face.texcoords.is_some()).count();
    let bounds = if mesh.texcoords.is_empty() {
        Value::Null
    } else {
        json!({
            "min": [
                mesh.texcoords.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min),
                mesh.texcoords.iter().map(|uv| uv[1]).fold(f64::INFINITY, f64::min)
            ],
            "max": [
                mesh.texcoords.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max),
                mesh.texcoords.iter().map(|uv| uv[1]).fold(f64::NEG_INFINITY, f64::max)
            ]
        })
    };
    json!({
        "hasUVs": !mesh.texcoords.is_empty(),
        "texcoords": mesh.texcoords.len(),
        "facesWithUVs": faces_with_uvs,
        "faces": mesh.faces.len(),
        "texturedMaterials": textured,
        "bounds": bounds,
    })
}

/// Draw the UV layout (islands, seams) on a square canvas.
pub fn layout(mesh: &Mesh, size: u32, background: Rgba<u8>) -> Result<RgbaImage, String> {
    layout_with(mesh, size, background, None)
}

/// The same layout over a texture, so the UV islands can be judged against what is actually
/// sampled - the texture is stretched to the atlas square, as UV 0..1 covers it.
pub fn layout_with(mesh: &Mesh, size: u32, background: Rgba<u8>, texture: Option<&RgbaImage>) -> Result<RgbaImage, String> {
    if mesh.texcoords.is_empty() {
        return Err("the mesh has no UVs - run mesh_uv_unwrap first".into());
    }
    let size = size.clamp(64, 4096);
    let mut image = match texture {
        Some(texture) => image::imageops::resize(texture, size, size, image::imageops::FilterType::Triangle),
        None => {
            let mut image = RgbaImage::from_pixel(size, size, background);
            // A subtle checker so distortion is easier to see.
            let cell = (size / 16).max(4);
            let shade = Rgba([background[0].saturating_add(10), background[1].saturating_add(10), background[2].saturating_add(10), 255]);
            for y in (0..size).step_by(cell as usize) {
                for x in (0..size).step_by(cell as usize) {
                    if ((x / cell) + (y / cell)).is_multiple_of(2) {
                        for py in y..(y + cell).min(size) {
                            for px in x..(x + cell).min(size) {
                                image.put_pixel(px, py, shade);
                            }
                        }
                    }
                }
            }
            image
        }
    };
    let grid = Rgba([255, 255, 255, 28]);
    for step in 1..10 {
        let at = size * step / 10;
        crate::media::image_tools::draw_line(&mut image, at as i64, 0, at as i64, size as i64 - 1, grid, 1.0, 1.0);
        crate::media::image_tools::draw_line(&mut image, 0, at as i64, size as i64 - 1, at as i64, grid, 1.0, 1.0);
    }
    crate::media::image_tools::draw_line(&mut image, 0, 0, size as i64 - 1, 0, Rgba([255, 255, 255, 80]), 1.0, 1.0);
    crate::media::image_tools::draw_line(&mut image, 0, size as i64 - 1, size as i64 - 1, size as i64 - 1, Rgba([255, 255, 255, 80]), 1.0, 1.0);
    for face in &mesh.faces {
        let Some(uvs) = &face.texcoords else { continue };
        let points: Vec<(f64, f64)> = uvs
            .iter()
            .filter_map(|index| mesh.texcoords.get(*index as usize))
            .map(|uv| (uv[0].clamp(0.0, 1.0) * size as f64, uv[1].clamp(0.0, 1.0) * size as f64))
            .collect();
        if points.len() < 3 {
            continue;
        }
        let color = mesh.material_color(face.material);
        let fill = Rgba([color[0], color[1], color[2], 70]);
        let stroke = Rgba([color[0].max(120), color[1].max(120), color[2].max(120), 255]);
        crate::media::image_tools::fill_polygon(&mut image, &points, fill, 1.0);
        for index in 0..points.len() {
            let a = points[index];
            let b = points[(index + 1) % points.len()];
            crate::media::image_tools::draw_line(
                &mut image,
                a.0.round() as i64,
                a.1.round() as i64,
                b.0.round() as i64,
                b.1.round() as i64,
                stroke,
                1.0,
                1.0,
            );
        }
    }
    Ok(image)
}

// ---------------------------------------------------------------------------------------------
// Procedural textures
// ---------------------------------------------------------------------------------------------

fn lerp_color(a: Rgba<u8>, b: Rgba<u8>, t: f64) -> Rgba<u8> {
    let t = t.clamp(0.0, 1.0);
    let mut color = [0u8; 4];
    for channel in 0..4 {
        color[channel] = (a[channel] as f64 + (b[channel] as f64 - a[channel] as f64) * t).round().clamp(0.0, 255.0) as u8;
    }
    Rgba(color)
}

fn hash2(x: i64, y: i64, seed: u32) -> f64 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca6b) ^ seed.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h as f64 / u32::MAX as f64
}

fn value_noise(x: f64, y: f64, seed: u32) -> f64 {
    let x0 = x.floor();
    let y0 = y.floor();
    let fx = x - x0;
    let fy = y - y0;
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);
    let (ix, iy) = (x0 as i64, y0 as i64);
    let top = hash2(ix, iy, seed) * (1.0 - sx) + hash2(ix + 1, iy, seed) * sx;
    let bottom = hash2(ix, iy + 1, seed) * (1.0 - sx) + hash2(ix + 1, iy + 1, seed) * sx;
    top * (1.0 - sy) + bottom * sy
}

fn fbm(x: f64, y: f64, octaves: u32, seed: u32) -> f64 {
    let mut sum = 0.0;
    let mut amplitude = 0.5;
    let mut frequency = 1.0;
    let mut total = 0.0;
    for octave in 0..octaves.max(1) {
        sum += value_noise(x * frequency, y * frequency, seed + octave) * amplitude;
        total += amplitude;
        amplitude *= 0.5;
        frequency *= 2.0;
    }
    sum / total.max(1e-9)
}

pub fn procedural_texture(args: &Value) -> Result<(RgbaImage, String), String> {
    let size = args.get("size").and_then(Value::as_u64).unwrap_or(256).clamp(4, 2048) as u32;
    let pattern = args.get("pattern").and_then(Value::as_str).unwrap_or("checker");
    let color1 = match args.get("color1") {
        Some(value) => crate::media::image_tools::parse_color(value)?,
        None => Rgba([255, 255, 255, 255]),
    };
    let color2 = match args.get("color2") {
        Some(value) => crate::media::image_tools::parse_color(value)?,
        None => Rgba([24, 24, 32, 255]),
    };
    let cell = args.get("cell").and_then(Value::as_u64).unwrap_or(16).clamp(1, 1024) as u32;
    let angle = args.get("angle").and_then(Value::as_f64).unwrap_or(0.0).to_radians();
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(7) as u32;
    let mut image = RgbaImage::new(size, size);
    for y in 0..size {
        for x in 0..size {
            let fx = x as f64;
            let fy = y as f64;
            let color = match pattern {
                "checker" | "checkerboard" => {
                    if ((x / cell) + (y / cell)).is_multiple_of(2) {
                        color1
                    } else {
                        color2
                    }
                }
                "stripes" | "stripes_diagonal" => {
                    let projected = fx * angle.cos() + fy * angle.sin();
                    if (projected / cell as f64).floor() as i64 % 2 == 0 {
                        color1
                    } else {
                        color2
                    }
                }
                "gradient" => lerp_color(color1, color2, fx / (size - 1).max(1) as f64),
                "gradient_vertical" => lerp_color(color1, color2, fy / (size - 1).max(1) as f64),
                "noise" => {
                    let value = fbm(fx / cell as f64, fy / cell as f64, 4, seed);
                    lerp_color(color1, color2, value)
                }
                "bricks" => {
                    let brick_width = cell as f64 * 2.0;
                    let brick_height = cell as f64;
                    let row = (fy / brick_height).floor() as i64;
                    let offset = if row % 2 == 0 { 0.0 } else { brick_width * 0.5 };
                    let local_x = (fx + offset) % brick_width;
                    let local_y = fy % brick_height;
                    let mortar = (cell as f64 * 0.12).max(1.0);
                    if local_x < mortar || local_y < mortar {
                        color2
                    } else {
                        // Slightly vary each brick.
                        let tint = hash2((fx / brick_width) as i64 + row, row, seed) * 0.25;
                        lerp_color(color1, Rgba([255, 255, 255, color1[3]]), tint)
                    }
                }
                "dots" => {
                    let cx = (x % cell) as f64 - cell as f64 / 2.0;
                    let cy = (y % cell) as f64 - cell as f64 / 2.0;
                    if (cx * cx + cy * cy).sqrt() < cell as f64 * 0.3 {
                        color1
                    } else {
                        color2
                    }
                }
                "grid" => {
                    let line = (cell as f64 * 0.12).max(1.0);
                    if ((x % cell) as f64) < line || ((y % cell) as f64) < line {
                        color1
                    } else {
                        color2
                    }
                }
                "uv_checker" | "uv" => {
                    let checker = ((x / cell) + (y / cell)).is_multiple_of(2);
                    let tint = hash2((x / cell) as i64, (y / cell) as i64, seed);
                    let base = if checker {
                        Rgba([(80.0 + tint * 175.0) as u8, 60, 60, 255])
                    } else {
                        Rgba([60, (80.0 + tint * 175.0) as u8, 60, 255])
                    };
                    if ((x % cell) as f64) < 1.0 || ((y % cell) as f64) < 1.0 {
                        Rgba([255, 255, 255, 255])
                    } else {
                        base
                    }
                }
                other => return Err(format!("unknown texture pattern '{other}' (checker, stripes, gradient, noise, bricks, dots, grid, uv_checker)")),
            };
            image.put_pixel(x, y, color);
        }
    }
    Ok((image, format!("{pattern} texture {size}x{size}, cell {cell}")))
}

// ---------------------------------------------------------------------------------------------
// Sampling and baking
// ---------------------------------------------------------------------------------------------

/// Sample a texture with wrap-around. v is image-style (downward).
pub fn sample(image: &RgbaImage, uv: [f64; 2], linear: bool) -> Rgba<u8> {
    let width = image.width() as i64;
    let height = image.height() as i64;
    if width == 0 || height == 0 {
        return Rgba([255, 255, 255, 255]);
    }
    let wrap = |value: i64, size: i64| value.rem_euclid(size) as u32;
    let x = uv[0].rem_euclid(1.0) * width as f64 - 0.5;
    let y = uv[1].rem_euclid(1.0) * height as f64 - 0.5;
    if !linear {
        return *image.get_pixel(wrap(x.round() as i64, width), wrap(y.round() as i64, height));
    }
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let mut result = [0f64; 4];
    for (dx, dy, weight) in [
        (0i64, 0i64, (1.0 - fx) * (1.0 - fy)),
        (1, 0, fx * (1.0 - fy)),
        (0, 1, (1.0 - fx) * fy),
        (1, 1, fx * fy),
    ] {
        let pixel = image.get_pixel(wrap(x0 as i64 + dx, width), wrap(y0 as i64 + dy, height));
        for channel in 0..4 {
            result[channel] += pixel[channel] as f64 * weight;
        }
    }
    Rgba([
        result[0].round().clamp(0.0, 255.0) as u8,
        result[1].round().clamp(0.0, 255.0) as u8,
        result[2].round().clamp(0.0, 255.0) as u8,
        result[3].round().clamp(0.0, 255.0) as u8,
    ])
}

fn face_centroid_uv(mesh: &Mesh, face: usize) -> Option<[f64; 2]> {
    let uvs = mesh.faces[face].texcoords.as_ref()?;
    let mut collected: Vec<[f64; 2]> = uvs
        .iter()
        .filter_map(|index| mesh.texcoords.get(*index as usize).copied())
        .collect();
    if collected.is_empty() {
        return None;
    }
    // Keep a face that crosses the seam together before averaging.
    let min_u = collected.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min);
    let max_u = collected.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max);
    if max_u - min_u > 0.5 {
        for uv in &mut collected {
            if uv[0] < 0.5 {
                uv[0] += 1.0;
            }
        }
    }
    let count = collected.len() as f64;
    let mut sum = [0.0, 0.0];
    for uv in &collected {
        sum[0] += uv[0];
        sum[1] += uv[1];
    }
    Some([sum[0] / count, sum[1] / count])
}

/// Replace each textured face's color with the texture color under its UV centroid and drop the
/// texture (the baked colors are the new materials). Returns how many faces were baked.
pub fn bake(mesh: &mut Mesh, linear: bool) -> Result<usize, String> {
    let mut textures: HashMap<String, RgbaImage> = HashMap::new();
    let mut baked_colors: Vec<Option<[u8; 4]>> = vec![None; mesh.faces.len()];
    for (face_index, face) in mesh.faces.iter().enumerate() {
        let Some(material) = mesh.materials.get(face.material) else { continue };
        let Some(texture_path) = material.texture.clone() else { continue };
        let Some(uv) = face_centroid_uv(mesh, face_index) else { continue };
        if !textures.contains_key(&texture_path) {
            let image = image::open(&texture_path)
                .map_err(|error| format!("could not read texture {texture_path}: {error}"))?
                .to_rgba8();
            textures.insert(texture_path.clone(), image);
        }
        let texture = &textures[&texture_path];
        let texel = sample(texture, uv, linear);
        let tint = material.color;
        baked_colors[face_index] = Some([
            (texel[0] as u32 * tint[0] as u32 / 255) as u8,
            (texel[1] as u32 * tint[1] as u32 / 255) as u8,
            (texel[2] as u32 * tint[2] as u32 / 255) as u8,
            (texel[3] as u32 * tint[3] as u32 / 255) as u8,
        ]);
    }
    let count = baked_colors.iter().filter(|color| color.is_some()).count();
    if count == 0 {
        return Err("nothing to bake: assign a texture to a material with UVs first".into());
    }
    let mut colors: Vec<[u8; 4]> = mesh.faces.iter().map(|face| mesh.material_color(face.material)).collect();
    for (index, color) in baked_colors.into_iter().enumerate() {
        if let Some(color) = color {
            colors[index] = color;
        }
    }
    mesh.materials.clear();
    let indices: Vec<usize> = colors.into_iter().map(|color| mesh.add_material(color)).collect();
    for (face, index) in mesh.faces.iter_mut().zip(indices) {
        face.material = index;
    }
    Ok(count)
}

/// Small helper for the tool layer: set a texture on materials.
pub fn assign_texture(mesh: &mut Mesh, texture: &str, tint: Option<[u8; 4]>, only: Option<&str>) -> Result<usize, String> {
    if mesh.texcoords.is_empty() {
        return Err("the mesh has no UVs - run mesh_uv_unwrap before texturing".into());
    }
    let mut count = 0;
    for (index, material) in mesh.materials.iter_mut().enumerate() {
        let matches = match only {
            Some(name) => material.name == name || name.parse::<usize>().ok() == Some(index),
            None => true,
        };
        if matches {
            material.texture = Some(texture.to_string());
            // The texture is the color unless a tint was asked for; a leftover primitive
            // color would otherwise silently darken it.
            material.color = tint.unwrap_or([255, 255, 255, 255]);
            count += 1;
        }
    }
    if count == 0 {
        return Err(format!("no material matched '{}'", only.unwrap_or("")));
    }
    Ok(count)
}

/// The texture every used material shares, when there is exactly one - what a UV layout can be
/// drawn over.
pub fn shared_texture(mesh: &Mesh) -> Option<RgbaImage> {
    let mut shared: Option<&str> = None;
    for (index, material) in mesh.materials.iter().enumerate() {
        if !mesh.faces.iter().any(|face| face.material == index) {
            continue;
        }
        let texture = material.texture.as_deref()?;
        match shared {
            Some(first) if first != texture => return None,
            _ => shared = Some(texture),
        }
    }
    image::open(shared?).ok().map(|image| image.to_rgba8())
}

/// Pack the texture of every used material into one atlas and remap the faces' UVs into their
/// tile. A material without a texture gets a solid tile of its color. The caller saves the
/// image and points the materials at it.
pub fn atlas(mesh: &mut Mesh, padding: u32, max_size: u32) -> Result<(RgbaImage, Value), String> {
    let used: Vec<usize> = mesh
        .materials
        .iter()
        .enumerate()
        .filter(|(index, _)| mesh.faces.iter().any(|face| face.material == *index))
        .map(|(index, _)| index)
        .collect();
    if used.is_empty() {
        return Err("no material is used by a face".into());
    }
    let mut sources: HashMap<usize, RgbaImage> = HashMap::new();
    for &index in &used {
        let material = &mesh.materials[index];
        let image = material
            .texture
            .as_ref()
            .and_then(|path| image::open(path).ok())
            .map(|image| image.to_rgba8())
            .unwrap_or_else(|| RgbaImage::from_pixel(1, 1, Rgba(material.color)));
        sources.insert(index, image);
    }
    let tile = sources.values().map(|image| image.width().max(image.height())).max().unwrap_or(1);
    let columns = (used.len() as f64).sqrt().ceil() as u32;
    let rows = (used.len() as u32).div_ceil(columns.max(1));
    let cell = tile.saturating_add(padding * 2);
    let (width, height) = (columns * cell, rows * cell);
    if width > max_size || height > max_size {
        return Err(format!(
            "the atlas would be {width}x{height} - raise size (currently {max_size}) or lower padding"
        ));
    }
    let mut atlas = RgbaImage::new(width, height);
    let old = mesh.texcoords.clone();
    let mut fresh: Vec<[f64; 2]> = Vec::new();
    let mut lookup: HashMap<(i64, i64), u32> = HashMap::new();
    let mut tiles = serde_json::Map::new();
    for (slot, &index) in used.iter().enumerate() {
        let column = slot as u32 % columns;
        let row = slot as u32 / columns;
        let origin = (column * cell + padding, row * cell + padding);
        let source = &sources[&index];
        image::imageops::overlay(&mut atlas, source, origin.0 as i64, origin.1 as i64);
        tiles.insert(
            mesh.materials[index].name.clone(),
            json!({ "origin": [origin.0, origin.1], "size": [source.width(), source.height()] }),
        );
        for face in mesh.faces.iter_mut() {
            if face.material != index {
                continue;
            }
            let Some(uvs) = &mut face.texcoords else { continue };
            for uv in uvs.iter_mut() {
                let value = old.get(*uv as usize).copied().unwrap_or([0.0, 0.0]);
                let mapped = [
                    (origin.0 as f64 + value[0] * source.width() as f64) / width as f64,
                    (origin.1 as f64 + value[1] * source.height() as f64) / height as f64,
                ];
                let key = ((mapped[0] * 1_000_000.0).round() as i64, (mapped[1] * 1_000_000.0).round() as i64);
                *uv = *lookup.entry(key).or_insert_with(|| {
                    fresh.push(mapped);
                    (fresh.len() - 1) as u32
                });
            }
        }
    }
    mesh.texcoords = fresh;
    Ok((atlas, json!({ "materials": used.len(), "size": [width, height], "tile": tile, "tiles": tiles })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::mesh;

    #[test]
    fn box_unwrap_fills_every_corner() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let stats = unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        assert!(!cube.texcoords.is_empty());
        for face in &cube.faces {
            let uvs = face.texcoords.as_ref().expect("every face has UVs");
            assert_eq!(uvs.len(), face.indices.len());
        }
        assert!(cube.texcoords.iter().all(|uv| (-0.001..=1.001).contains(&uv[0]) && (-0.001..=1.001).contains(&uv[1])));
        assert!(stats["islands"].as_u64().unwrap() >= 1);
    }

    #[test]
    fn cylinder_faces_do_not_span_the_seam() {
        // Caps off: every face is a side quad of one segment, so a face spanning the seam
        // would be obvious.
        let mut cylinder = mesh::cylinder(1.0, 2.0, 16, false, [200, 100, 50, 255]);
        unwrap(&mut cylinder, &UnwrapOptions { mode: "cylinder".into(), ..UnwrapOptions::default() }).unwrap();
        for face in &cylinder.faces {
            let uvs: Vec<[f64; 2]> = face
                .texcoords
                .as_ref()
                .unwrap()
                .iter()
                .map(|index| cylinder.texcoords[*index as usize])
                .collect();
            let min = uvs.iter().map(|uv| uv[0]).fold(f64::INFINITY, f64::min);
            let max = uvs.iter().map(|uv| uv[0]).fold(f64::NEG_INFINITY, f64::max);
            assert!(max - min < 0.5, "face spans {min}..{max}");
        }
    }

    #[test]
    fn smart_unwrap_splits_by_angle() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let stats = unwrap(&mut cube, &UnwrapOptions { mode: "smart".into(), angle: 45.0, ..UnwrapOptions::default() }).unwrap();
        assert!(stats["islands"].as_u64().unwrap() >= 6);
    }

    #[test]
    fn every_procedural_pattern_draws() {
        for pattern in [
            "checker", "stripes", "gradient", "gradient_vertical", "noise", "bricks", "dots", "grid", "uv_checker",
        ] {
            let (image, description) = procedural_texture(&serde_json::json!({ "pattern": pattern, "size": 32, "cell": 4 })).unwrap();
            assert_eq!(image.dimensions(), (32, 32));
            assert!(description.contains(pattern));
            assert!(image.pixels().any(|pixel| pixel[3] > 0));
        }
    }

    #[test]
    fn assign_and_bake_a_texture() {
        let path = std::env::temp_dir().join(format!("easy_mcp_bake_{}.png", std::process::id()));
        let mut texture = RgbaImage::new(2, 2);
        for pixel in texture.pixels_mut() {
            *pixel = Rgba([10, 200, 30, 255]);
        }
        crate::media::image_tools::save_image(&texture, &path).unwrap();
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 255, 255, 255]);
        unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        let assigned = assign_texture(&mut cube, &path.to_string_lossy(), None, None).unwrap();
        assert!(assigned >= 1);
        let baked = bake(&mut cube, false).unwrap();
        assert_eq!(baked, cube.faces.len());
        assert!(cube.materials.iter().all(|material| material.color == [10, 200, 30, 255]));
        assert!(cube.materials.iter().all(|material| material.texture.is_none()));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn layout_marks_the_islands() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 80, 40, 255]);
        unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        let background = Rgba([10, 10, 10, 255]);
        let image = layout(&cube, 128, background).unwrap();
        assert_eq!(image.dimensions(), (128, 128));
        assert!(image.pixels().any(|pixel| *pixel != background));
    }
}

#[cfg(test)]
mod pack_tests {
    use super::*;
    use crate::media::mesh;
    use crate::media::vecmath::Vec3;

    #[test]
    fn packing_keeps_uvs_in_the_unit_square() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        // Push every UV out of range first.
        for uv in &mut cube.texcoords {
            uv[0] = uv[0] * 3.0 - 1.0;
            uv[1] = uv[1] * 3.0 - 1.0;
        }
        let stats = pack(&mut cube, 0.02).unwrap();
        assert!(stats["islands"].as_u64().unwrap() >= 1);
        assert!(cube.texcoords.iter().all(|uv| (-0.001..=1.001).contains(&uv[0]) && (-0.001..=1.001).contains(&uv[1])));
    }

    #[test]
    fn an_unpackable_island_keeps_its_texcoords() {
        let mut mesh = Mesh::new();
        mesh.positions = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(3.0, 0.0, 0.0),
            Vec3::new(2.0, 1.0, 0.0),
        ];
        // The second island's UVs are not finite, so it cannot be packed.
        mesh.texcoords = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [f64::NAN, 0.5]];
        mesh.add_face_uv(vec![0, 1, 2], vec![0, 1, 2], 0);
        mesh.add_face_uv(vec![3, 4, 5], vec![3, 3, 3], 0);
        pack(&mut mesh, 0.02).unwrap();
        let indices = mesh.faces[1].texcoords.as_ref().unwrap();
        for index in indices {
            let uv = mesh.texcoords[*index as usize];
            // Still the old value, not some packed entry it was renumbered onto.
            assert!(uv[0].is_nan() && uv[1] == 0.5, "{uv:?}");
        }
    }
}

#[cfg(test)]
mod texture_tests {
    use super::*;
    use crate::media::vecmath::Vec3;

    fn two_material_mesh(texture: &str) -> Mesh {
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::default(), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(1.0, 1.0, 0.0)];
        let a = mesh.add_material_full([255, 0, 0, 255], Some(texture));
        let b = mesh.add_material_full([0, 0, 255, 255], None);
        mesh.texcoords = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        mesh.add_face_uv(vec![0, 1, 2], vec![0, 1, 2], a);
        mesh.add_face_uv(vec![1, 3, 2], vec![1, 3, 2], b);
        mesh
    }

    #[test]
    fn an_atlas_remaps_every_face_into_its_tile() {
        let dir = std::env::temp_dir();
        let texture = dir.join(format!("easy_mcp_atlas_tex_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(8, 8, Rgba([10, 200, 30, 255])), &texture).unwrap();
        let mut mesh = two_material_mesh(&texture.to_string_lossy());
        let (image, stats) = atlas(&mut mesh, 2, 512).unwrap();
        assert_eq!(stats["materials"], 2);
        assert!(image.width() <= 512 && image.height() <= 512);
        assert!(mesh.texcoords.iter().all(|uv| (0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1])));
        assert_eq!(stats["tiles"].as_object().unwrap().len(), 2);
        let _ = std::fs::remove_file(texture);
    }

    #[test]
    fn a_shared_texture_needs_one_readable_texture() {
        let dir = std::env::temp_dir();
        let texture = dir.join(format!("easy_mcp_shared_tex_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255])), &texture).unwrap();
        let mut mesh = two_material_mesh(&texture.to_string_lossy());
        // One textured material and one without: nothing is shared.
        assert!(shared_texture(&mesh).is_none());
        for material in &mut mesh.materials {
            material.texture = Some(texture.to_string_lossy().into_owned());
        }
        assert!(shared_texture(&mesh).is_some());
        mesh.materials[mesh.faces[0].material].texture = Some("elsewhere.png".into());
        assert!(shared_texture(&mesh).is_none());
        let _ = std::fs::remove_file(texture);
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::media::mesh;

    fn cube_with_uvs() -> Mesh {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 255, 255, 255]);
        unwrap(&mut cube, &UnwrapOptions::default()).unwrap();
        cube
    }

    fn face_uvs(mesh: &Mesh, face: usize) -> Vec<[f64; 2]> {
        mesh.faces[face]
            .texcoords
            .as_ref()
            .map(|uvs| uvs.iter().filter_map(|index| mesh.texcoords.get(*index as usize).copied()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn project_only_touches_the_given_faces() {
        let mut cube = cube_with_uvs();
        let untouched: Vec<Vec<[f64; 2]>> = (1..cube.faces.len()).map(|face| face_uvs(&cube, face)).collect();
        let stats = project(&mut cube, &[0], "planar", "z").unwrap();
        assert_eq!(stats["faces"].as_u64().unwrap(), 1);
        for (face, expected) in (1..cube.faces.len()).zip(untouched) {
            assert_eq!(face_uvs(&cube, face), expected, "face {face} changed");
        }
    }

    #[test]
    fn every_projection_mode_assigns_uvs() {
        for (mode, axis) in [("planar", "z"), ("box", "z"), ("cylindrical", "y"), ("cylinder", "y"), ("sphere", "y"), ("radial", "x")] {
            let mut cube = mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
            let all: Vec<usize> = (0..cube.faces.len()).collect();
            let stats = project(&mut cube, &all, mode, axis).unwrap();
            assert_eq!(stats["faces"].as_u64().unwrap() as usize, all.len(), "{mode}");
            assert!(cube.faces.iter().all(|face| face.texcoords.as_ref().is_some_and(|uvs| uvs.len() == face.indices.len())));
            assert!(cube.texcoords.iter().all(|uv| uv[0].is_finite() && uv[1].is_finite()));
        }
    }

    #[test]
    fn radial_is_cylindrical_around_the_axis() {
        let all: Vec<usize> = (0..6).collect();
        let mut a = mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        let mut b = a.clone();
        project(&mut a, &all, "cylindrical", "x").unwrap();
        project(&mut b, &all, "radial", "x").unwrap();
        assert_eq!(a.texcoords, b.texcoords);
    }

    #[test]
    fn invalid_projections_are_errors() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        assert!(project(&mut cube, &[0], "fisheye", "z").is_err());
        assert!(project(&mut cube, &[0], "planar", "w").is_err());
        assert!(project(&mut cube, &[99], "planar", "z").is_err());
        assert!(project(&mut cube, &[], "planar", "z").is_err());
    }

    #[test]
    fn fit_fills_the_unit_square_and_the_rect() {
        let mut cube = cube_with_uvs();
        for uv in &mut cube.texcoords {
            uv[0] = uv[0] * 3.0 + 2.0;
            uv[1] = uv[1] * 0.5 - 1.0;
        }
        let all: Vec<usize> = (0..cube.faces.len()).collect();
        fit(&mut cube, &all, None).unwrap();
        let (min, max) = selected_uv_bounds(&cube, &all).unwrap();
        assert!((min[0] - 0.0).abs() < 1e-9 && (min[1] - 0.0).abs() < 1e-9, "{min:?}");
        assert!((max[0] - 1.0).abs() < 1e-9 && (max[1] - 1.0).abs() < 1e-9, "{max:?}");
        // A pixel rect is divided by the texture size when a texture can be read.
        let texture = std::env::temp_dir().join(format!("easy_mcp_fit_tex_{}.png", std::process::id()));
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 8, Rgba([1, 2, 3, 255])), &texture).unwrap();
        cube.materials[0].texture = Some(texture.to_string_lossy().into_owned());
        fit(&mut cube, &all, Some([0.0, 0.0, 2.0, 4.0])).unwrap();
        let (min, max) = selected_uv_bounds(&cube, &all).unwrap();
        assert!((min[0] - 0.0).abs() < 1e-9 && (min[1] - 0.0).abs() < 1e-9, "{min:?}");
        assert!((max[0] - 0.5).abs() < 1e-9 && (max[1] - 0.5).abs() < 1e-9, "{max:?}");
        let _ = std::fs::remove_file(texture);
    }

    #[test]
    fn fit_leaves_unselected_faces_alone() {
        let mut cube = cube_with_uvs();
        let expected = face_uvs(&cube, 1);
        fit(&mut cube, &[0], None).unwrap();
        assert_eq!(face_uvs(&cube, 1), expected);
    }

    #[test]
    fn transform_only_touches_the_given_faces() {
        let mut cube = cube_with_uvs();
        let before: Vec<Vec<[f64; 2]>> = (0..cube.faces.len()).map(|face| face_uvs(&cube, face)).collect();
        transform(&mut cube, &[0], &serde_json::json!({ "offset": [0.25, 0.25] })).unwrap();
        assert_ne!(face_uvs(&cube, 0), before[0], "the selected face did not move");
        for face in 1..cube.faces.len() {
            assert_eq!(face_uvs(&cube, face), before[face], "face {face} changed");
        }
        // The whole mesh still transforms when every face is selected.
        let all: Vec<usize> = (0..cube.faces.len()).collect();
        transform(&mut cube, &all, &serde_json::json!({ "scale": [2.0, 2.0] })).unwrap();
        assert!(cube.texcoords.iter().all(|uv| uv[0].abs() <= 2.5 && uv[1].abs() <= 2.5));
        assert!(transform(&mut cube, &[0], &serde_json::json!({ "flip": "diagonal" })).is_err());
    }

    #[test]
    fn fit_needs_uvs() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        assert!(fit(&mut cube, &[0], None).is_err());
    }

    #[test]
    fn relax_pulls_outliers_toward_their_neighbours() {
        let mut plane = mesh::plane(1.0, 1.0, 2, 2, [1, 2, 3, 255]);
        unwrap(&mut plane, &UnwrapOptions { mode: "planar".into(), ..UnwrapOptions::default() }).unwrap();
        // One corner far away: relaxing must pull it back toward the rest.
        let corner = plane.faces[0].texcoords.as_ref().unwrap()[0] as usize;
        plane.texcoords[corner] = [5.0, 5.0];
        let all: Vec<usize> = (0..plane.faces.len()).collect();
        let stats = relax(&mut plane, &all, 4, 0.5).unwrap();
        assert_eq!(stats["iterations"].as_u64().unwrap(), 4);
        assert!(plane.texcoords.iter().all(|uv| uv[0] < 5.0 && uv[1] < 5.0), "the outlier did not move");
    }

    #[test]
    fn relax_only_touches_selected_faces() {
        let mut plane = mesh::plane(1.0, 1.0, 2, 2, [1, 2, 3, 255]);
        unwrap(&mut plane, &UnwrapOptions::default()).unwrap();
        let expected = face_uvs(&plane, 0);
        relax(&mut plane, &[1], 2, 0.5).unwrap();
        assert_eq!(face_uvs(&plane, 0), expected);
    }

    #[test]
    fn relax_with_zero_iterations_changes_nothing() {
        let mut plane = mesh::plane(1.0, 1.0, 2, 2, [1, 2, 3, 255]);
        unwrap(&mut plane, &UnwrapOptions::default()).unwrap();
        let before = plane.texcoords.clone();
        relax(&mut plane, &[0, 1], 0, 0.5).unwrap();
        assert_eq!(plane.texcoords, before);
    }

    #[test]
    fn pick_finds_the_uv_triangle_and_interpolates_the_point() {
        let mut quad = Mesh::new();
        quad.positions = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        ];
        quad.texcoords = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        quad.add_face_uv(vec![0, 1, 2, 3], vec![0, 1, 2, 3], 0);
        let hit = pick(&quad, 0.5, 0.25).expect("inside the first triangle");
        assert_eq!(hit["face"].as_u64().unwrap(), 0);
        let point = hit["point"].as_array().unwrap();
        assert!((point[0].as_f64().unwrap() - 0.5).abs() < 1e-9);
        assert!((point[1].as_f64().unwrap() - 0.25).abs() < 1e-9);
        let weights: f64 = hit["barycentric"].as_array().unwrap().iter().map(|weight| weight.as_f64().unwrap()).sum();
        assert!((weights - 1.0).abs() < 1e-9);
        assert!(pick(&quad, 2.0, 0.5).is_none());
    }

    #[test]
    fn project_point_uses_the_first_triangle() {
        let mut triangle = Mesh::new();
        triangle.positions = vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)];
        triangle.texcoords = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        triangle.add_face_uv(vec![0, 1, 2], vec![0, 1, 2], 0);
        let uv = project_point(&triangle, 0, [0.25, 0.25, 0.0]).unwrap();
        assert!((uv[0] - 0.25).abs() < 1e-9 && (uv[1] - 0.25).abs() < 1e-9);
        // Off the plane, the point is projected onto it.
        let lifted = project_point(&triangle, 0, [0.25, 0.25, 1.0]).unwrap();
        assert!((lifted[0] - uv[0]).abs() < 1e-9 && (lifted[1] - uv[1]).abs() < 1e-9);
        assert!(project_point(&triangle, 9, [0.0, 0.0, 0.0]).is_none());
    }
}
