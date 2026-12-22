//! Triangle/polygon meshes: the data model, procedural primitives and geometry operations.
//!
//! A mesh is a flat vertex list plus polygon faces, each face referencing one material. This is
//! deliberately close to OBJ, so importing and exporting lose as little as possible, and every
//! operation (transform, merge, voxelize, render) works on the same in-memory shape.

use std::collections::HashMap;

use crate::media::vecmath::{rotate_euler, Aabb, Vec3};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Material {
    pub name: String,
    pub color: [u8; 4],
    /// Path to an image used as the base color map, in UV space.
    pub texture: Option<String>,
}

impl Material {
    pub fn new(name: impl Into<String>, color: [u8; 4]) -> Material {
        Material { name: name.into(), color, texture: None }
    }

    pub fn textured(name: impl Into<String>, color: [u8; 4], texture: impl Into<String>) -> Material {
        Material { name: name.into(), color, texture: Some(texture.into()) }
    }
}

#[derive(Clone, Debug)]
pub struct Face {
    pub indices: Vec<u32>,
    /// Per-corner indices into `Mesh::texcoords`, when the face is textured.
    pub texcoords: Option<Vec<u32>>,
    pub material: usize,
}

/// One triangle of a face, with the UV of each corner resolved (when present).
#[derive(Clone, Copy, Debug)]
pub struct TriangleView {
    pub material: usize,
    pub indices: [u32; 3],
    pub texcoords: [Option<[f64; 2]>; 3],
}

#[derive(Clone, Debug)]
pub struct Mesh {
    pub positions: Vec<Vec3>,
    /// Texture coordinates, one per corner use. v grows downward (image convention).
    pub texcoords: Vec<[f64; 2]>,
    pub faces: Vec<Face>,
    pub materials: Vec<Material>,
}

impl Default for Mesh {
    fn default() -> Mesh {
        Mesh::new()
    }
}

impl Mesh {
    pub fn new() -> Mesh {
        Mesh {
            positions: Vec::new(),
            texcoords: Vec::new(),
            faces: Vec::new(),
            materials: vec![Material::new("default", [200, 200, 200, 255])],
        }
    }

    pub fn with_color(color: [u8; 4]) -> Mesh {
        Mesh {
            positions: Vec::new(),
            texcoords: Vec::new(),
            faces: Vec::new(),
            materials: vec![Material::new("default", color)],
        }
    }

    pub fn add_material(&mut self, color: [u8; 4]) -> usize {
        self.add_material_full(color, None)
    }

    pub fn add_material_full(&mut self, color: [u8; 4], texture: Option<&str>) -> usize {
        if let Some(index) = self
            .materials
            .iter()
            .position(|material| material.color == color && material.texture.as_deref() == texture)
        {
            return index;
        }
        let index = self.materials.len();
        let name = format!("mat{index}");
        self.materials.push(match texture {
            Some(texture) => Material::textured(name, color, texture),
            None => Material::new(name, color),
        });
        index
    }

    /// Add a material under an imported name: the same name with the same look is the same
    /// material, which is what keeps `usemtl body` stable across an OBJ round trip and a merge.
    /// A name that already exists with a different color or texture gets a numeric suffix, so
    /// merging copies never silently collapses them into one.
    pub fn add_material_named(&mut self, name: &str, color: [u8; 4], texture: Option<&str>) -> usize {
        if let Some(index) = self
            .materials
            .iter()
            .position(|material| material.name == name && material.color == color && material.texture.as_deref() == texture)
        {
            return index;
        }
        let name = self.unique_material_name(name);
        let index = self.materials.len();
        self.materials.push(match texture {
            Some(texture) => Material::textured(name, color, texture),
            None => Material::new(name, color),
        });
        index
    }

    fn unique_material_name(&self, name: &str) -> String {
        if !self.materials.iter().any(|material| material.name == name) {
            return name.to_string();
        }
        let mut suffix = 2;
        loop {
            let candidate = format!("{name}_{suffix}");
            if !self.materials.iter().any(|material| material.name == candidate) {
                return candidate;
            }
            suffix += 1;
        }
    }

    pub fn add_vertex(&mut self, position: Vec3) -> u32 {
        self.positions.push(position);
        (self.positions.len() - 1) as u32
    }

    pub fn add_face(&mut self, indices: Vec<u32>, material: usize) {
        if indices.len() >= 3 {
            self.faces.push(Face { indices, texcoords: None, material });
        }
    }

    pub fn add_face_uv(&mut self, indices: Vec<u32>, texcoords: Vec<u32>, material: usize) {
        if indices.len() >= 3 && texcoords.len() == indices.len() {
            self.faces.push(Face { indices, texcoords: Some(texcoords), material });
        }
    }

    pub fn add_triangle(&mut self, a: u32, b: u32, c: u32, material: usize) {
        self.faces.push(Face { indices: vec![a, b, c], texcoords: None, material });
    }

    pub fn add_quad(&mut self, a: u32, b: u32, c: u32, d: u32, material: usize) {
        self.faces.push(Face { indices: vec![a, b, c, d], texcoords: None, material });
    }

    /// Every face split into triangles, keeping its material.
    pub fn triangles(&self) -> Vec<(usize, [u32; 3])> {
        let mut triangles = Vec::new();
        for face in &self.faces {
            if face.indices.len() < 3 {
                continue;
            }
            // Fan from the first vertex: (i0, i1, i2), (i0, i2, i3), ... Using consecutive
            // windows instead would split a quad along one of its edges, not its diagonal.
            for index in 1..face.indices.len() - 1 {
                triangles.push((face.material, [face.indices[0], face.indices[index], face.indices[index + 1]]));
            }
        }
        triangles
    }

    pub fn triangle_count(&self) -> usize {
        self.faces.iter().map(|face| face.indices.len().saturating_sub(2)).sum()
    }

    /// Triangles with their per-corner UVs, for texturing and UV-aware export.
    pub fn triangle_views(&self) -> Vec<TriangleView> {
        let mut views = Vec::with_capacity(self.triangle_count());
        for face in &self.faces {
            if face.indices.len() < 3 {
                continue;
            }
            for index in 1..face.indices.len() - 1 {
                let corners = [0, index, index + 1];
                let texcoords = std::array::from_fn(|corner| {
                    face.texcoords
                        .as_ref()
                        .and_then(|uvs| uvs.get(corners[corner]))
                        .and_then(|uv| self.texcoords.get(*uv as usize))
                        .copied()
                });
                views.push(TriangleView {
                    material: face.material,
                    indices: [face.indices[0], face.indices[index], face.indices[index + 1]],
                    texcoords,
                });
            }
        }
        views
    }

    pub fn bounds(&self) -> Aabb {
        Aabb::from_points(self.positions.iter().copied())
    }

    pub fn material_color(&self, material: usize) -> [u8; 4] {
        self.materials.get(material).map(|material| material.color).unwrap_or([200, 200, 200, 255])
    }

    pub fn dominant_color(&self) -> [u8; 4] {
        let mut counts: HashMap<[u8; 4], usize> = HashMap::new();
        for face in &self.faces {
            *counts.entry(self.material_color(face.material)).or_default() += face.indices.len().saturating_sub(2).max(1);
        }
        counts.into_iter().max_by_key(|(_, count)| *count).map(|(color, _)| color).unwrap_or([200, 200, 200, 255])
    }

    /// Apply scale, then Euler rotation (degrees), then translation.
    pub fn transform(&mut self, translate: Vec3, rotate: Vec3, scale: Vec3) {
        for position in &mut self.positions {
            let scaled = position.component_mul(scale);
            *position = rotate_euler(scaled, rotate) + translate;
        }
    }

    /// Apply an arbitrary 4x4 matrix (row-major, positions as w = 1), dividing by w when the
    /// matrix is projective.
    pub fn transform_affine(&mut self, matrix: [[f64; 4]; 4]) {
        for position in &mut self.positions {
            let (x, y, z) = (position.x, position.y, position.z);
            let mut out = [
                matrix[0][0] * x + matrix[0][1] * y + matrix[0][2] * z + matrix[0][3],
                matrix[1][0] * x + matrix[1][1] * y + matrix[1][2] * z + matrix[1][3],
                matrix[2][0] * x + matrix[2][1] * y + matrix[2][2] * z + matrix[2][3],
                matrix[3][0] * x + matrix[3][1] * y + matrix[3][2] * z + matrix[3][3],
            ];
            if (out[3] - 1.0).abs() > 1e-12 && out[3].abs() > 1e-12 {
                out[0] /= out[3];
                out[1] /= out[3];
                out[2] /= out[3];
            }
            *position = Vec3::new(out[0], out[1], out[2]);
        }
    }

    /// Least-squares rigid alignment with a uniform scale (Horn's quaternion method): find the
    /// scale, rotation and translation that map the pair sources onto their targets and apply it
    /// to the whole mesh. Returns the transform and the RMS error over the pairs.
    pub fn align_points(&mut self, pairs: &[([f64; 3], [f64; 3])]) -> Result<serde_json::Value, String> {
        if pairs.len() < 3 {
            return Err("alignment needs at least 3 point pairs".into());
        }
        let source: Vec<Vec3> = pairs.iter().map(|(from, _)| Vec3::new(from[0], from[1], from[2])).collect();
        let target: Vec<Vec3> = pairs.iter().map(|(_, to)| Vec3::new(to[0], to[1], to[2])).collect();
        let source_center = centroid(&source);
        let target_center = centroid(&target);
        let centered_source: Vec<Vec3> = source.iter().map(|point| *point - source_center).collect();
        let centered_target: Vec<Vec3> = target.iter().map(|point| *point - target_center).collect();
        // Cross-covariance S = sum source * target^T.
        let mut s = [[0.0f64; 3]; 3];
        for (from, to) in centered_source.iter().zip(&centered_target) {
            for row in 0..3 {
                for column in 0..3 {
                    s[row][column] += from.axis(row) * to.axis(column);
                }
            }
        }
        let (sxx, sxy, sxz) = (s[0][0], s[0][1], s[0][2]);
        let (syx, syy, syz) = (s[1][0], s[1][1], s[1][2]);
        let (szx, szy, szz) = (s[2][0], s[2][1], s[2][2]);
        let n = [
            [sxx + syy + szz, syz - szy, szx - sxz, sxy - syx],
            [syz - szy, sxx - syy - szz, sxy + syx, szx + sxz],
            [szx - sxz, sxy + syx, -sxx + syy - szz, syz + szy],
            [sxy - syx, szx + sxz, syz + szy, -sxx - syy + szz],
        ];
        let (values, vectors) = jacobi_eigen(n);
        let mut best = 0;
        for index in 1..4 {
            if values[index] > values[best] {
                best = index;
            }
        }
        let mut quaternion = [vectors[0][best], vectors[1][best], vectors[2][best], vectors[3][best]];
        let length = (quaternion[0] * quaternion[0] + quaternion[1] * quaternion[1] + quaternion[2] * quaternion[2] + quaternion[3] * quaternion[3]).sqrt();
        if length < 1e-12 {
            return Err("the point pairs are degenerate".into());
        }
        for value in &mut quaternion {
            *value /= length;
        }
        let rotation = quaternion_matrix(quaternion);
        let mut numerator = 0.0;
        let mut denominator = 0.0;
        for (from, to) in centered_source.iter().zip(&centered_target) {
            numerator += rotate_matrix(*from, rotation).dot(*to);
            denominator += from.dot(*from);
        }
        if denominator < 1e-12 {
            return Err("the source points are all the same - give spread-out points".into());
        }
        let scale = numerator / denominator;
        if !scale.is_finite() {
            return Err("the alignment is degenerate".into());
        }
        let translation = target_center - rotate_matrix(source_center, rotation) * scale;
        let matrix = [
            [rotation[0][0] * scale, rotation[0][1] * scale, rotation[0][2] * scale, translation.x],
            [rotation[1][0] * scale, rotation[1][1] * scale, rotation[1][2] * scale, translation.y],
            [rotation[2][0] * scale, rotation[2][1] * scale, rotation[2][2] * scale, translation.z],
            [0.0, 0.0, 0.0, 1.0],
        ];
        self.transform_affine(matrix);
        let mut squared_error = 0.0;
        for (from, to) in pairs {
            let point = Vec3::new(from[0], from[1], from[2]);
            let moved = rotate_matrix(point, rotation) * scale + translation;
            let target = Vec3::new(to[0], to[1], to[2]);
            squared_error += (moved - target).dot(moved - target);
        }
        let rms = (squared_error / pairs.len() as f64).sqrt();
        Ok(serde_json::json!({
            "pairs": pairs.len(),
            "scale": scale,
            "rotation": rotation,
            "translation": [translation.x, translation.y, translation.z],
            "rms": rms,
        }))
    }

    pub fn center_at_origin(&mut self) {
        let center = self.bounds().center();
        for position in &mut self.positions {
            *position = *position - center;
        }
    }

    /// Uniformly scale so the largest bounding-box side is `size`.
    pub fn normalize_size(&mut self, size: f64) {
        let extent = self.bounds().size();
        let largest = extent.x.max(extent.y).max(extent.z);
        if largest > 1e-12 {
            let factor = size / largest;
            for position in &mut self.positions {
                *position = *position * factor;
            }
        }
    }

    /// Append another mesh, remapping its material and texcoord indices into ours.
    pub fn merge(&mut self, other: &Mesh) {
        let offset = self.positions.len() as u32;
        let texcoord_offset = self.texcoords.len() as u32;
        self.positions.extend_from_slice(&other.positions);
        self.texcoords.extend_from_slice(&other.texcoords);
        let mut material_map = Vec::with_capacity(other.materials.len());
        for material in &other.materials {
            let index = self.add_material_named(&material.name, material.color, material.texture.as_deref());
            material_map.push(index);
        }
        for face in &other.faces {
            self.faces.push(Face {
                indices: face.indices.iter().map(|index| index + offset).collect(),
                texcoords: face.texcoords.as_ref().map(|uvs| uvs.iter().map(|index| index + texcoord_offset).collect()),
                material: *material_map.get(face.material).unwrap_or(&0),
            });
        }
    }

    /// Drop unused texcoords and collapse identical ones (same value, same index). Every face
    /// reference is remapped, so this is safe in place - it is what keeps repeated UV edits from
    /// growing the texcoord list. Returns how many entries were removed.
    pub fn compact_texcoords(&mut self) -> usize {
        let canonical = |value: f64| if value == 0.0 { 0.0 } else { value };
        let mut used = vec![false; self.texcoords.len()];
        for face in &self.faces {
            if let Some(uvs) = &face.texcoords {
                for uv in uvs {
                    if let Some(flag) = used.get_mut(*uv as usize) {
                        *flag = true;
                    }
                }
            }
        }
        let mut seen: HashMap<(u64, u64), u32> = HashMap::new();
        let mut kept: Vec<[f64; 2]> = Vec::new();
        let mut remap = vec![u32::MAX; self.texcoords.len()];
        for (index, uv) in self.texcoords.iter().enumerate() {
            if !used[index] {
                continue;
            }
            let key = (canonical(uv[0]).to_bits(), canonical(uv[1]).to_bits());
            let target = *seen.entry(key).or_insert_with(|| {
                kept.push(*uv);
                (kept.len() - 1) as u32
            });
            remap[index] = target;
        }
        for face in &mut self.faces {
            if let Some(uvs) = &mut face.texcoords {
                for uv in uvs.iter_mut() {
                    *uv = remap.get(*uv as usize).copied().unwrap_or(0);
                }
            }
        }
        let removed = self.texcoords.len() - kept.len();
        self.texcoords = kept;
        if self.texcoords.is_empty() {
            for face in &mut self.faces {
                face.texcoords = None;
            }
        }
        removed
    }

    /// Turn connected pieces of the mesh into grouped face lists (faces sharing a vertex).
    pub fn connected_faces(&self) -> Vec<Vec<usize>> {
        let mut vertex_faces: HashMap<u32, Vec<usize>> = HashMap::new();
        for (index, face) in self.faces.iter().enumerate() {
            for vertex in &face.indices {
                vertex_faces.entry(*vertex).or_default().push(index);
            }
        }
        let mut seen = vec![false; self.faces.len()];
        let mut groups = Vec::new();
        for start in 0..self.faces.len() {
            if seen[start] {
                continue;
            }
            let mut stack = vec![start];
            seen[start] = true;
            let mut group = Vec::new();
            while let Some(face) = stack.pop() {
                group.push(face);
                for vertex in &self.faces[face].indices {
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

    /// How many triangles a vertex-clustering pass at this cell size would leave.
    fn clustered_triangles(&self, cell: f64) -> usize {
        let key = |position: Vec3| {
            ((position.x / cell).floor() as i64, (position.y / cell).floor() as i64, (position.z / cell).floor() as i64)
        };
        let mut map: HashMap<(i64, i64, i64), u32> = HashMap::new();
        let mut next = 0u32;
        let remap: Vec<u32> = self
            .positions
            .iter()
            .map(|position| {
                *map.entry(key(*position)).or_insert_with(|| {
                    let index = next;
                    next += 1;
                    index
                })
            })
            .collect();
        let mut count = 0usize;
        for face in &self.faces {
            let mut corners = 0usize;
            let mut last: Option<u32> = None;
            let mut first: Option<u32> = None;
            for index in &face.indices {
                let mapped = remap[*index as usize];
                if Some(mapped) != last {
                    corners += 1;
                    last = Some(mapped);
                    first.get_or_insert(mapped);
                }
            }
            if corners > 1 && last == first {
                corners -= 1;
            }
            count += corners.saturating_sub(2);
        }
        count
    }

    /// Simplify by clustering vertices into a grid and picking the finest cell that still meets
    /// `target_triangles`. Fast (a few linear passes) and keeps materials and per-corner UVs;
    /// it is a game-asset simplifier, not a feature-preserving one. Returns triangles removed.
    pub fn decimate(&mut self, target_triangles: usize) -> usize {
        let before = self.triangle_count();
        if before <= target_triangles {
            return 0;
        }
        let size = self.bounds().size();
        let diagonal = (size.x * size.x + size.y * size.y + size.z * size.z).sqrt().max(1e-9);
        let mut low = diagonal / 1000.0;
        let mut high = diagonal;
        for _ in 0..24 {
            let mid = (low + high) / 2.0;
            if self.clustered_triangles(mid) > target_triangles {
                low = mid;
            } else {
                high = mid;
            }
        }
        // Cluster at the finest cell that met the target, averaging the vertices per cell.
        let cell = high;
        let key = |position: Vec3| {
            ((position.x / cell).floor() as i64, (position.y / cell).floor() as i64, (position.z / cell).floor() as i64)
        };
        let mut numbers: HashMap<(i64, i64, i64), u32> = HashMap::new();
        let mut sums: Vec<Vec3> = Vec::new();
        let mut counts: Vec<usize> = Vec::new();
        let mut remap = vec![0u32; self.positions.len()];
        for (index, position) in self.positions.iter().enumerate() {
            let slot = *numbers.entry(key(*position)).or_insert_with(|| {
                sums.push(Vec3::default());
                counts.push(0);
                (sums.len() - 1) as u32
            });
            sums[slot as usize] = sums[slot as usize] + *position;
            counts[slot as usize] += 1;
            remap[index] = slot;
        }
        self.positions = sums.iter().zip(&counts).map(|(sum, count)| *sum * (1.0 / *count as f64)).collect();
        for face in &mut self.faces {
            let mut indices = Vec::with_capacity(face.indices.len());
            let mut uvs = face.texcoords.as_ref().map(|_| Vec::with_capacity(face.indices.len()));
            for (corner, index) in face.indices.iter().enumerate() {
                let mapped = remap[*index as usize];
                if indices.last() == Some(&mapped) {
                    continue;
                }
                indices.push(mapped);
                if let (Some(old), Some(new)) = (&face.texcoords, &mut uvs) {
                    new.push(old[corner]);
                }
            }
            if indices.len() > 1 && indices.first() == indices.last() {
                indices.pop();
                if let Some(new) = &mut uvs {
                    new.pop();
                }
            }
            face.indices = indices;
            face.texcoords = uvs;
        }
        self.remove_degenerate();
        self.remove_duplicate_faces();
        self.compact_positions();
        before - self.triangle_count()
    }

    /// Drop vertices no face references and renumber the rest. Returns the count removed.
    pub fn compact_positions(&mut self) -> usize {
        let mut used = vec![false; self.positions.len()];
        for face in &self.faces {
            for index in &face.indices {
                if let Some(flag) = used.get_mut(*index as usize) {
                    *flag = true;
                }
            }
        }
        let mut remap = vec![u32::MAX; self.positions.len()];
        let mut kept = Vec::new();
        for (index, position) in self.positions.iter().enumerate() {
            if used[index] {
                remap[index] = kept.len() as u32;
                kept.push(*position);
            }
        }
        for face in &mut self.faces {
            for index in &mut face.indices {
                *index = remap.get(*index as usize).copied().unwrap_or(0);
            }
        }
        let removed = self.positions.len() - kept.len();
        self.positions = kept;
        removed
    }

    /// Weld vertices closer than `tolerance`, dropping degenerate faces.
    ///
    /// Vertices are hashed into tolerance-sized cells and only merged when the actual distance to
    /// the kept vertex is `<= tolerance`. Checking the 27 neighbouring cells is what makes points
    /// either side of a cell boundary still merge, while points in the same cell that are farther
    /// apart than the tolerance stay separate.
    pub fn weld(&mut self, tolerance: f64) {
        let tolerance = if tolerance.is_finite() { tolerance.max(1e-9) } else { 1e-9 };
        let cell_of = |position: Vec3| {
            ((position.x / tolerance).floor() as i64, (position.y / tolerance).floor() as i64, (position.z / tolerance).floor() as i64)
        };
        let mut cells: HashMap<(i64, i64, i64), Vec<u32>> = HashMap::new();
        let mut remap = vec![0u32; self.positions.len()];
        let mut positions: Vec<Vec3> = Vec::new();
        for (index, position) in self.positions.iter().enumerate() {
            let (cx, cy, cz) = cell_of(*position);
            let mut closest: Option<(f64, u32)> = None;
            for dz in -1i64..=1 {
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        for candidate in cells.get(&(cx.saturating_add(dx), cy.saturating_add(dy), cz.saturating_add(dz))).into_iter().flatten() {
                            let distance = (*position - positions[*candidate as usize]).length();
                            if distance <= tolerance && closest.is_none_or(|(best, _)| distance < best) {
                                closest = Some((distance, *candidate));
                            }
                        }
                    }
                }
            }
            let target = match closest {
                Some((_, target)) => target,
                None => {
                    positions.push(*position);
                    let target = (positions.len() - 1) as u32;
                    cells.entry((cx, cy, cz)).or_default().push(target);
                    target
                }
            };
            remap[index] = target;
        }
        self.positions = positions;
        for face in &mut self.faces {
            let mut indices = Vec::with_capacity(face.indices.len());
            // Texcoord indices are per corner, so they must be filtered exactly like the
            // position indices or they stop lining up.
            let mut texcoords = face.texcoords.as_ref().map(|_| Vec::with_capacity(face.indices.len()));
            for (corner, index) in face.indices.iter().enumerate() {
                let mapped = remap[*index as usize];
                if indices.last() != Some(&mapped) {
                    indices.push(mapped);
                    if let (Some(original), Some(filtered)) = (&face.texcoords, &mut texcoords) {
                        if let Some(texcoord) = original.get(corner) {
                            filtered.push(*texcoord);
                        }
                    }
                }
            }
            if indices.len() > 2 && indices.first() == indices.last() {
                indices.pop();
                if let Some(filtered) = &mut texcoords {
                    filtered.pop();
                }
            }
            face.indices = indices;
            face.texcoords = texcoords.filter(|filtered| filtered.len() >= 3);
        }
        self.faces.retain(|face| face.indices.len() >= 3);
    }

    /// Split every face into triangles, keeping materials and per-corner UVs.
    pub fn triangulate(&mut self) {
        let mut faces = Vec::with_capacity(self.triangle_count());
        for face in &self.faces {
            if face.indices.len() < 3 {
                continue;
            }
            for index in 1..face.indices.len() - 1 {
                faces.push(Face {
                    indices: vec![face.indices[0], face.indices[index], face.indices[index + 1]],
                    texcoords: face.texcoords.as_ref().map(|uvs| vec![uvs[0], uvs[index], uvs[index + 1]]),
                    material: face.material,
                });
            }
        }
        self.faces = faces;
    }

    /// Reverse the winding (and corner order) of every face, turning the normals inside out.
    pub fn flip_normals(&mut self) {
        for face in &mut self.faces {
            face.indices.reverse();
            if let Some(uvs) = &mut face.texcoords {
                uvs.reverse();
            }
        }
    }

    /// Drop faces with fewer than three distinct vertices or no area at all. Returns the count.
    pub fn remove_degenerate(&mut self) -> usize {
        let before = self.faces.len();
        let Mesh { faces, positions, .. } = self;
        faces.retain(|face| {
            if face.indices.len() < 3 {
                return false;
            }
            let unique: std::collections::HashSet<u32> = face.indices.iter().copied().collect();
            if unique.len() < 3 {
                return false;
            }
            (1..face.indices.len() - 1).any(|index| {
                let at = |corner: usize| positions.get(face.indices[corner] as usize).copied().unwrap_or_default();
                let (a, b, c) = (at(0), at(index), at(index + 1));
                (b - a).cross(c - a).length() > 1e-12
            })
        });
        before - self.faces.len()
    }

    /// Drop faces whose vertex set repeats an earlier face's. Returns the count.
    pub fn remove_duplicate_faces(&mut self) -> usize {
        let before = self.faces.len();
        let mut seen: std::collections::HashSet<Vec<u32>> = std::collections::HashSet::new();
        self.faces.retain(|face| {
            let mut key = face.indices.clone();
            key.sort_unstable();
            seen.insert(key)
        });
        before - self.faces.len()
    }

    /// Fill boundary loops up to `max_edges` long with a single polygon each - the opposite
    /// winding of the faces around the hole. Returns how many holes were closed.
    pub fn fill_holes(&mut self, max_edges: usize) -> usize {
        use std::collections::HashSet;
        let mut counts: HashMap<(u32, u32), usize> = HashMap::new();
        for face in &self.faces {
            for corner in 0..face.indices.len() {
                let a = face.indices[corner];
                let b = face.indices[(corner + 1) % face.indices.len()];
                if a != b {
                    *counts.entry((a.min(b), a.max(b))).or_default() += 1;
                }
            }
        }
        // The boundary as directed edges (the winding the existing faces use), plus the
        // material of the face that owns each one.
        let mut remaining: HashSet<(u32, u32)> = HashSet::new();
        let mut material: HashMap<(u32, u32), usize> = HashMap::new();
        for face in &self.faces {
            for corner in 0..face.indices.len() {
                let a = face.indices[corner];
                let b = face.indices[(corner + 1) % face.indices.len()];
                if a != b && counts.get(&(a.min(b), a.max(b))) == Some(&1) {
                    remaining.insert((a, b));
                    material.entry((a, b)).or_insert(face.material);
                }
            }
        }
        let mut filled = 0;
        while let Some(&start) = remaining.iter().next() {
            remaining.remove(&start);
            let mut loop_vertices = vec![start.0, start.1];
            let mut current = start.1;
            while current != start.0 {
                let Some(&next) = remaining.iter().find(|(from, _)| *from == current) else { break };
                remaining.remove(&next);
                current = next.1;
                loop_vertices.push(current);
            }
            if current != start.0 {
                continue; // an open chain, not a hole
            }
            loop_vertices.pop(); // the repeated first vertex
            if loop_vertices.len() < 3 || loop_vertices.len() > max_edges {
                continue;
            }
            // The walk follows the neighbours' winding, so the patch is reversed.
            loop_vertices.reverse();
            self.faces.push(Face {
                indices: loop_vertices,
                texcoords: None,
                material: material.get(&start).copied().unwrap_or(0),
            });
            filled += 1;
        }
        filled
    }

    /// Flip each connected piece whose signed volume is negative, so all normals face out.
    /// Returns how many faces were flipped.
    ///
    /// Faces are first made consistent with their neighbours across shared edges (a breadth-first
    /// walk), because a piece with mixed winding can still have a positive signed volume and the
    /// per-component flip alone would leave it tangled.
    pub fn orient_outward(&mut self) -> usize {
        let face_count = self.faces.len();
        // Undirected edge -> (face, whether that face walks it from low to high).
        let mut edge_faces: HashMap<(u32, u32), Vec<(usize, bool)>> = HashMap::new();
        for (face_index, face) in self.faces.iter().enumerate() {
            let count = face.indices.len();
            if count < 3 {
                continue;
            }
            for corner in 0..count {
                let a = face.indices[corner];
                let b = face.indices[(corner + 1) % count];
                if a == b {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                edge_faces.entry(key).or_default().push((face_index, a < b));
            }
        }
        let mut flip = vec![false; face_count];
        let mut visited = vec![false; face_count];
        let mut components: Vec<Vec<usize>> = Vec::new();
        for start in 0..face_count {
            if visited[start] || self.faces[start].indices.len() < 3 {
                continue;
            }
            visited[start] = true;
            let mut stack = vec![start];
            let mut component = vec![start];
            while let Some(face) = stack.pop() {
                let count = self.faces[face].indices.len();
                for corner in 0..count {
                    let a = self.faces[face].indices[corner];
                    let b = self.faces[face].indices[(corner + 1) % count];
                    if a == b {
                        continue;
                    }
                    let key = if a < b { (a, b) } else { (b, a) };
                    let Some(neighbours) = edge_faces.get(&key) else { continue };
                    for (neighbour, forward) in neighbours {
                        if visited[*neighbour] {
                            continue;
                        }
                        // Two neighbours are consistent when they walk the shared edge in
                        // opposite directions; the same direction means one must be flipped.
                        let face_forward = (a < b) != flip[face];
                        flip[*neighbour] = face_forward == *forward;
                        visited[*neighbour] = true;
                        stack.push(*neighbour);
                        component.push(*neighbour);
                    }
                }
            }
            components.push(component);
        }
        for component in &components {
            let mut volume = 0.0;
            for face in component {
                let indices = &self.faces[*face].indices;
                let order: Vec<u32> = if flip[*face] { indices.iter().rev().copied().collect() } else { indices.clone() };
                for index in 1..order.len().saturating_sub(1) {
                    let at = |corner: usize| self.positions.get(order[corner] as usize).copied().unwrap_or_default();
                    volume += at(0).dot(at(index).cross(at(index + 1))) / 6.0;
                }
            }
            if volume < 0.0 {
                for face in component {
                    flip[*face] = !flip[*face];
                }
            }
        }
        let mut flipped = 0;
        for (face, flip) in self.faces.iter_mut().zip(flip) {
            if flip {
                face.indices.reverse();
                if let Some(uvs) = &mut face.texcoords {
                    uvs.reverse();
                }
                flipped += 1;
            }
        }
        flipped
    }

    pub fn surface_area(&self) -> f64 {
        self.triangles()
            .iter()
            .filter_map(|(_, triangle)| {
                let a = *self.positions.get(triangle[0] as usize)?;
                let b = *self.positions.get(triangle[1] as usize)?;
                let c = *self.positions.get(triangle[2] as usize)?;
                Some((b - a).cross(c - a).length() * 0.5)
            })
            .sum()
    }

    /// Signed volume via the divergence theorem; positive for outward-facing triangles.
    pub fn volume(&self) -> f64 {
        self.triangles()
            .iter()
            .filter_map(|(_, triangle)| {
                let a = *self.positions.get(triangle[0] as usize)?;
                let b = *self.positions.get(triangle[1] as usize)?;
                let c = *self.positions.get(triangle[2] as usize)?;
                Some(a.dot(b.cross(c)) / 6.0)
            })
            .sum()
    }

    /// True when every undirected edge is shared by exactly two triangles.
    pub fn is_watertight(&self) -> bool {
        let mut edges: HashMap<(u32, u32), usize> = HashMap::new();
        for (_, triangle) in self.triangles() {
            for (a, b) in [(triangle[0], triangle[1]), (triangle[1], triangle[2]), (triangle[2], triangle[0])] {
                if a == b {
                    return false;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                *edges.entry(key).or_default() += 1;
            }
        }
        !edges.is_empty() && edges.values().all(|count| *count == 2)
    }

    /// Smooth normals per vertex, for nicer rendering and glTF export.
    pub fn vertex_normals(&self) -> Vec<Vec3> {
        let mut normals = vec![Vec3::default(); self.positions.len()];
        for (_, triangle) in self.triangles() {
            let a = self.positions[triangle[0] as usize];
            let b = self.positions[triangle[1] as usize];
            let c = self.positions[triangle[2] as usize];
            let normal = (b - a).cross(c - a);
            for index in triangle {
                normals[index as usize] = normals[index as usize] + normal;
            }
        }
        for normal in &mut normals {
            *normal = normal.normalized();
        }
        normals
    }

    /// Loop subdivision, applied to the triangulated mesh. Materials are inherited by the
    /// four children of every original triangle. Returns true when UVs had to be dropped
    /// (unwrap again after subdividing).
    pub fn subdivide(&mut self, levels: usize) -> bool {
        if levels == 0 {
            return false;
        }
        let had_uvs = self.faces.iter().any(|face| face.texcoords.is_some());
        for _ in 0..levels {
            self.loop_once();
        }
        if had_uvs {
            self.texcoords.clear();
            for face in &mut self.faces {
                face.texcoords = None;
            }
        }
        had_uvs
    }

    fn loop_once(&mut self) {
        let triangles = self.triangles();
        let mut edge_opposites: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        let mut neighbors: Vec<Vec<u32>> = vec![Vec::new(); self.positions.len()];
        for (_, triangle) in &triangles {
            for i in 0..3 {
                let a = triangle[i];
                let b = triangle[(i + 1) % 3];
                let opposite = triangle[(i + 2) % 3];
                let key = if a < b { (a, b) } else { (b, a) };
                edge_opposites.entry(key).or_default().push(opposite);
                if !neighbors[a as usize].contains(&b) {
                    neighbors[a as usize].push(b);
                }
                if !neighbors[b as usize].contains(&a) {
                    neighbors[b as usize].push(a);
                }
            }
        }
        let old_positions = self.positions.clone();
        // A vertex on an open boundary follows the boundary curve with the (1/8, 3/4, 1/8)
        // stencil; the interior beta rule would pull the open edge inward and shrink it.
        let mut boundary_neighbors: HashMap<u32, Vec<u32>> = HashMap::new();
        for (edge, opposites) in &edge_opposites {
            if opposites.len() == 1 {
                boundary_neighbors.entry(edge.0).or_default().push(edge.1);
                boundary_neighbors.entry(edge.1).or_default().push(edge.0);
            }
        }
        let mut new_positions = Vec::with_capacity(old_positions.len() + edge_opposites.len());
        for (index, position) in old_positions.iter().enumerate() {
            let adjacent = &neighbors[index];
            let n = adjacent.len();
            if n == 0 {
                new_positions.push(*position);
                continue;
            }
            if let Some(along) = boundary_neighbors.get(&(index as u32)) {
                if along.len() == 2 {
                    let (previous, next) = (old_positions[along[0] as usize], old_positions[along[1] as usize]);
                    new_positions.push(previous * 0.125 + *position * 0.75 + next * 0.125);
                    continue;
                }
            }
            // Loop's beta: (1/n) * (5/8 - (3/8 + 1/4*cos(2*pi/n))^2).
            let beta = (5.0 / 8.0 - (3.0 / 8.0 + (2.0 * std::f64::consts::PI / n as f64).cos() / 4.0).powi(2)) / n as f64;
            let mut sum = Vec3::default();
            for neighbor in adjacent {
                sum = sum + old_positions[*neighbor as usize];
            }
            new_positions.push(*position * (1.0 - n as f64 * beta) + sum * beta);
        }
        let mut edge_vertices: HashMap<(u32, u32), u32> = HashMap::new();
        let mut sorted_edges: Vec<((u32, u32), Vec<u32>)> = edge_opposites.into_iter().collect();
        sorted_edges.sort_by_key(|(edge, _)| *edge);
        for (edge, opposites) in sorted_edges {
            let a = old_positions[edge.0 as usize];
            let b = old_positions[edge.1 as usize];
            let position = if opposites.len() == 2 {
                let c = old_positions[opposites[0] as usize];
                let d = old_positions[opposites[1] as usize];
                (a + b) * (3.0 / 8.0) + (c + d) * (1.0 / 8.0)
            } else {
                (a + b) * 0.5
            };
            let index = new_positions.len() as u32;
            new_positions.push(position);
            edge_vertices.insert(edge, index);
        }
        let mut new_faces = Vec::with_capacity(triangles.len() * 4);
        for (material, triangle) in triangles {
            let midpoint = |a: u32, b: u32| -> u32 {
                let key = if a < b { (a, b) } else { (b, a) };
                edge_vertices[&key]
            };
            let ab = midpoint(triangle[0], triangle[1]);
            let bc = midpoint(triangle[1], triangle[2]);
            let ca = midpoint(triangle[2], triangle[0]);
            for indices in [
                [triangle[0], ab, ca],
                [triangle[1], bc, ab],
                [triangle[2], ca, bc],
                [ab, bc, ca],
            ] {
                new_faces.push(Face { indices: indices.to_vec(), texcoords: None, material });
            }
        }
        self.positions = new_positions;
        self.faces = new_faces;
    }

    /// Laplacian smoothing: each pass moves vertices toward the average of their neighbors.
    pub fn smooth(&mut self, iterations: usize, factor: f64, keep_boundary: bool) {
        let triangles = self.triangles();
        let mut neighbors: Vec<Vec<u32>> = vec![Vec::new(); self.positions.len()];
        let mut edge_counts: HashMap<(u32, u32), usize> = HashMap::new();
        for (_, triangle) in &triangles {
            for i in 0..3 {
                let a = triangle[i];
                let b = triangle[(i + 1) % 3];
                let key = if a < b { (a, b) } else { (b, a) };
                *edge_counts.entry(key).or_default() += 1;
                if !neighbors[a as usize].contains(&b) {
                    neighbors[a as usize].push(b);
                }
                if !neighbors[b as usize].contains(&a) {
                    neighbors[b as usize].push(a);
                }
            }
        }
        let boundary: Vec<bool> = (0..self.positions.len())
            .map(|index| {
                neighbors[index].iter().any(|neighbor| {
                    let key = if (index as u32) < *neighbor { (index as u32, *neighbor) } else { (*neighbor, index as u32) };
                    edge_counts.get(&key).copied().unwrap_or(0) == 1
                })
            })
            .collect();
        let factor = factor.clamp(0.0, 1.0);
        for _ in 0..iterations.max(1) {
            let old = self.positions.clone();
            for (index, adjacent) in neighbors.iter().enumerate() {
                if adjacent.is_empty() || (keep_boundary && boundary[index]) {
                    continue;
                }
                let mut sum = Vec3::default();
                for neighbor in adjacent {
                    sum = sum + old[*neighbor as usize];
                }
                let average = sum * (1.0 / adjacent.len() as f64);
                self.positions[index] = old[index].lerp(average, factor);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Small linear algebra helpers for point alignment
// ---------------------------------------------------------------------------------------------

fn centroid(points: &[Vec3]) -> Vec3 {
    let mut sum = Vec3::default();
    for point in points {
        sum = sum + *point;
    }
    sum * (1.0 / points.len().max(1) as f64)
}

fn rotate_matrix(point: Vec3, matrix: [[f64; 3]; 3]) -> Vec3 {
    Vec3::new(
        matrix[0][0] * point.x + matrix[0][1] * point.y + matrix[0][2] * point.z,
        matrix[1][0] * point.x + matrix[1][1] * point.y + matrix[1][2] * point.z,
        matrix[2][0] * point.x + matrix[2][1] * point.y + matrix[2][2] * point.z,
    )
}

/// Rotation matrix of a unit quaternion (w, x, y, z).
fn quaternion_matrix(quaternion: [f64; 4]) -> [[f64; 3]; 3] {
    let (w, x, y, z) = (quaternion[0], quaternion[1], quaternion[2], quaternion[3]);
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
        [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
        [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
    ]
}

/// Jacobi eigen-decomposition of a symmetric 4x4 matrix: (eigenvalues, eigenvectors as columns).
fn jacobi_eigen(mut matrix: [[f64; 4]; 4]) -> ([f64; 4], [[f64; 4]; 4]) {
    let mut vectors = [[0.0; 4]; 4];
    for index in 0..4 {
        vectors[index][index] = 1.0;
    }
    for _ in 0..64 {
        let mut off_diagonal = 0.0;
        for row in 0..4 {
            for column in row + 1..4 {
                off_diagonal += matrix[row][column] * matrix[row][column];
            }
        }
        if off_diagonal < 1e-30 {
            break;
        }
        for p in 0..3 {
            for q in p + 1..4 {
                if matrix[p][q].abs() < 1e-18 {
                    continue;
                }
                let theta = (matrix[q][q] - matrix[p][p]) / (2.0 * matrix[p][q]);
                let t = if theta >= 0.0 {
                    1.0 / (theta + (theta * theta + 1.0).sqrt())
                } else {
                    -1.0 / (-theta + (theta * theta + 1.0).sqrt())
                };
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for k in 0..4 {
                    if k != p && k != q {
                        let kp = matrix[k][p];
                        let kq = matrix[k][q];
                        matrix[k][p] = c * kp - s * kq;
                        matrix[k][q] = s * kp + c * kq;
                        matrix[p][k] = matrix[k][p];
                        matrix[q][k] = matrix[k][q];
                    }
                }
                let (pp, qq, pq) = (matrix[p][p], matrix[q][q], matrix[p][q]);
                matrix[p][p] = c * c * pp - 2.0 * s * c * pq + s * s * qq;
                matrix[q][q] = s * s * pp + 2.0 * s * c * pq + c * c * qq;
                matrix[p][q] = 0.0;
                matrix[q][p] = 0.0;
                for k in 0..4 {
                    let kp = vectors[k][p];
                    let kq = vectors[k][q];
                    vectors[k][p] = c * kp - s * kq;
                    vectors[k][q] = s * kp + c * kq;
                }
            }
        }
    }
    ([matrix[0][0], matrix[1][1], matrix[2][2], matrix[3][3]], vectors)
}

// ---------------------------------------------------------------------------------------------
// Procedural primitives
// ---------------------------------------------------------------------------------------------

fn ring_vertex(mesh: &mut Mesh, radius: f64, y: f64, theta: f64) -> u32 {
    mesh.add_vertex(Vec3::new(radius * theta.cos(), y, radius * theta.sin()))
}

pub fn cube(size: Vec3, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let half = size * 0.5;
    let corners = [
        Vec3::new(-half.x, -half.y, -half.z),
        Vec3::new(half.x, -half.y, -half.z),
        Vec3::new(half.x, half.y, -half.z),
        Vec3::new(-half.x, half.y, -half.z),
        Vec3::new(-half.x, -half.y, half.z),
        Vec3::new(half.x, -half.y, half.z),
        Vec3::new(half.x, half.y, half.z),
        Vec3::new(-half.x, half.y, half.z),
    ];
    for corner in corners {
        mesh.add_vertex(corner);
    }
    for quad in [[0, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]] {
        mesh.add_quad(quad[0], quad[1], quad[2], quad[3], 0);
    }
    mesh
}

pub fn plane(width: f64, depth: f64, segments_x: usize, segments_z: usize, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let sx = segments_x.max(1);
    let sz = segments_z.max(1);
    for z in 0..=sz {
        for x in 0..=sx {
            mesh.add_vertex(Vec3::new(
                (x as f64 / sx as f64 - 0.5) * width,
                0.0,
                (z as f64 / sz as f64 - 0.5) * depth,
            ));
        }
    }
    let stride = sx + 1;
    for z in 0..sz {
        for x in 0..sx {
            let a = (z * stride + x) as u32;
            let b = (z * stride + x + 1) as u32;
            let c = ((z + 1) * stride + x + 1) as u32;
            let d = ((z + 1) * stride + x) as u32;
            // Counter-clockwise seen from +Y, so the face normal points up.
            mesh.add_quad(a, d, c, b, 0);
        }
    }
    mesh
}

pub fn uv_sphere(radius: f64, segments: usize, rings: usize, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let segments = segments.max(3);
    let rings = rings.max(2);
    let top = mesh.add_vertex(Vec3::new(0.0, radius, 0.0));
    let mut grid: Vec<Vec<u32>> = Vec::new();
    for ring in 1..rings {
        let phi = std::f64::consts::PI * ring as f64 / rings as f64;
        let y = radius * phi.cos();
        let ring_radius = radius * phi.sin();
        let mut row = Vec::with_capacity(segments);
        for segment in 0..segments {
            let theta = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
            row.push(mesh.add_vertex(Vec3::new(ring_radius * theta.cos(), y, ring_radius * theta.sin())));
        }
        grid.push(row);
    }
    let bottom = mesh.add_vertex(Vec3::new(0.0, -radius, 0.0));
    for segment in 0..segments {
        let next = (segment + 1) % segments;
        mesh.add_triangle(top, grid[0][next], grid[0][segment], 0);
        let last = grid.len() - 1;
        mesh.add_triangle(bottom, grid[last][segment], grid[last][next], 0);
    }
    for ring in 0..grid.len() - 1 {
        for segment in 0..segments {
            let next = (segment + 1) % segments;
            mesh.add_quad(grid[ring][segment], grid[ring][next], grid[ring + 1][next], grid[ring + 1][segment], 0);
        }
    }
    mesh
}

pub fn icosphere(radius: f64, subdivisions: usize, color: [u8; 4]) -> Mesh {
    let t = (1.0 + 5.0f64.sqrt()) / 2.0;
    let mut positions = vec![
        Vec3::new(-1.0, t, 0.0),
        Vec3::new(1.0, t, 0.0),
        Vec3::new(-1.0, -t, 0.0),
        Vec3::new(1.0, -t, 0.0),
        Vec3::new(0.0, -1.0, t),
        Vec3::new(0.0, 1.0, t),
        Vec3::new(0.0, -1.0, -t),
        Vec3::new(0.0, 1.0, -t),
        Vec3::new(t, 0.0, -1.0),
        Vec3::new(t, 0.0, 1.0),
        Vec3::new(-t, 0.0, -1.0),
        Vec3::new(-t, 0.0, 1.0),
    ];
    for position in &mut positions {
        *position = position.normalized();
    }
    let mut faces: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for _ in 0..subdivisions {
        let mut cache: HashMap<(u32, u32), u32> = HashMap::new();
        let mut next_faces = Vec::with_capacity(faces.len() * 4);
        for face in &faces {
            let mut midpoint = |a: u32, b: u32, positions: &mut Vec<Vec3>| -> u32 {
                let key = if a < b { (a, b) } else { (b, a) };
                if let Some(index) = cache.get(&key) {
                    return *index;
                }
                let middle = (positions[a as usize] + positions[b as usize]).normalized();
                positions.push(middle);
                let index = (positions.len() - 1) as u32;
                cache.insert(key, index);
                index
            };
            let ab = midpoint(face[0], face[1], &mut positions);
            let bc = midpoint(face[1], face[2], &mut positions);
            let ca = midpoint(face[2], face[0], &mut positions);
            next_faces.push([face[0], ab, ca]);
            next_faces.push([face[1], bc, ab]);
            next_faces.push([face[2], ca, bc]);
            next_faces.push([ab, bc, ca]);
        }
        faces = next_faces;
    }
    let mut mesh = Mesh::with_color(color);
    for position in positions {
        mesh.add_vertex(position * radius);
    }
    for face in faces {
        mesh.add_triangle(face[0], face[1], face[2], 0);
    }
    mesh
}

pub fn cylinder(radius: f64, height: f64, segments: usize, caps: bool, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let segments = segments.max(3);
    let half = height * 0.5;
    let mut bottom = Vec::with_capacity(segments);
    let mut top = Vec::with_capacity(segments);
    for segment in 0..segments {
        let theta = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
        bottom.push(ring_vertex(&mut mesh, radius, -half, theta));
        top.push(ring_vertex(&mut mesh, radius, half, theta));
    }
    for segment in 0..segments {
        let next = (segment + 1) % segments;
        mesh.add_quad(bottom[segment], top[segment], top[next], bottom[next], 0);
    }
    if caps {
        let bottom_center = mesh.add_vertex(Vec3::new(0.0, -half, 0.0));
        let top_center = mesh.add_vertex(Vec3::new(0.0, half, 0.0));
        for segment in 0..segments {
            let next = (segment + 1) % segments;
            mesh.add_triangle(bottom_center, bottom[segment], bottom[next], 0);
            mesh.add_triangle(top_center, top[next], top[segment], 0);
        }
    }
    mesh
}

pub fn cone(radius: f64, height: f64, segments: usize, caps: bool, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let segments = segments.max(3);
    let half = height * 0.5;
    let apex = mesh.add_vertex(Vec3::new(0.0, half, 0.0));
    let mut bottom = Vec::with_capacity(segments);
    for segment in 0..segments {
        let theta = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
        bottom.push(ring_vertex(&mut mesh, radius, -half, theta));
    }
    for segment in 0..segments {
        let next = (segment + 1) % segments;
        mesh.add_triangle(apex, bottom[next], bottom[segment], 0);
    }
    if caps {
        let center = mesh.add_vertex(Vec3::new(0.0, -half, 0.0));
        for segment in 0..segments {
            let next = (segment + 1) % segments;
            mesh.add_triangle(center, bottom[segment], bottom[next], 0);
        }
    }
    mesh
}

pub fn torus(major: f64, minor: f64, segments: usize, sides: usize, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let segments = segments.max(3);
    let sides = sides.max(3);
    let mut grid: Vec<Vec<u32>> = Vec::new();
    for segment in 0..segments {
        let u = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
        let mut row = Vec::with_capacity(sides);
        for side in 0..sides {
            let v = 2.0 * std::f64::consts::PI * side as f64 / sides as f64;
            let ring = major + minor * v.cos();
            row.push(mesh.add_vertex(Vec3::new(ring * u.cos(), minor * v.sin(), ring * u.sin())));
        }
        grid.push(row);
    }
    for segment in 0..segments {
        let next_segment = (segment + 1) % segments;
        for side in 0..sides {
            let next_side = (side + 1) % sides;
            mesh.add_quad(grid[segment][side], grid[segment][next_side], grid[next_segment][next_side], grid[next_segment][side], 0);
        }
    }
    mesh
}

pub fn capsule(radius: f64, height: f64, segments: usize, rings: usize, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let segments = segments.max(3);
    let cap_rings = rings.max(2);
    let half = height * 0.5;
    let mut ring_rows: Vec<Vec<u32>> = Vec::new();
    let top = mesh.add_vertex(Vec3::new(0.0, half + radius, 0.0));
    // Top hemisphere: from just below the pole to the equator at y = half.
    for ring in 1..=cap_rings {
        let phi = std::f64::consts::FRAC_PI_2 * ring as f64 / cap_rings as f64;
        let y = half + radius * phi.cos();
        let ring_radius = radius * phi.sin();
        let mut row = Vec::with_capacity(segments);
        for segment in 0..segments {
            let theta = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
            row.push(mesh.add_vertex(Vec3::new(ring_radius * theta.cos(), y, ring_radius * theta.sin())));
        }
        ring_rows.push(row);
    }
    // Bottom hemisphere: equator at y = -half down toward the pole. The pole itself is a
    // single vertex, so no zero-radius ring is emitted (it would only make degenerate faces).
    for ring in 0..cap_rings {
        let phi = std::f64::consts::FRAC_PI_2 * (cap_rings - ring) as f64 / cap_rings as f64;
        let y = -half - radius * phi.cos();
        let ring_radius = radius * phi.sin();
        let mut row = Vec::with_capacity(segments);
        for segment in 0..segments {
            let theta = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
            row.push(mesh.add_vertex(Vec3::new(ring_radius * theta.cos(), y, ring_radius * theta.sin())));
        }
        ring_rows.push(row);
    }
    let bottom = mesh.add_vertex(Vec3::new(0.0, -half - radius, 0.0));
    for segment in 0..segments {
        let next = (segment + 1) % segments;
        mesh.add_triangle(top, ring_rows[0][next], ring_rows[0][segment], 0);
        mesh.add_triangle(bottom, ring_rows[ring_rows.len() - 1][segment], ring_rows[ring_rows.len() - 1][next], 0);
    }
    for ring in 0..ring_rows.len() - 1 {
        for segment in 0..segments {
            let next = (segment + 1) % segments;
            mesh.add_quad(ring_rows[ring][segment], ring_rows[ring][next], ring_rows[ring + 1][next], ring_rows[ring + 1][segment], 0);
        }
    }
    mesh
}

pub fn torus_knot(p: usize, q: usize, radius: f64, tube: f64, segments: usize, sides: usize, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    let segments = segments.max(8);
    let sides = sides.max(3);
    let curve = |t: f64| -> Vec3 {
        let r = 2.0 + (q as f64 * t).cos();
        Vec3::new(r * (p as f64 * t).cos(), (q as f64 * t).sin(), r * (p as f64 * t).sin()) * (radius / 3.0)
    };
    let mut grid: Vec<Vec<u32>> = Vec::new();
    for segment in 0..segments {
        let t = 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
        let center = curve(t);
        let tangent = (curve(t + 0.001) - curve(t - 0.001)).normalized();
        let up = Vec3::new(0.0, 1.0, 0.0);
        let normal = tangent.cross(up).normalized();
        let binormal = tangent.cross(normal).normalized();
        let mut row = Vec::with_capacity(sides);
        for side in 0..sides {
            let angle = 2.0 * std::f64::consts::PI * side as f64 / sides as f64;
            let offset = normal * (angle.cos() * tube) + binormal * (angle.sin() * tube);
            row.push(mesh.add_vertex(center + offset));
        }
        grid.push(row);
    }
    for segment in 0..segments {
        let next_segment = (segment + 1) % segments;
        for side in 0..sides {
            let next_side = (side + 1) % sides;
            mesh.add_quad(grid[segment][side], grid[segment][next_side], grid[next_segment][next_side], grid[next_segment][side], 0);
        }
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hole_is_filled_and_the_normals_turned_outward() {
        let mut cube = crate::media::mesh::cube(Vec3::splat(1.0), [1, 2, 3, 255]);
        cube.faces.pop();
        assert!(!cube.is_watertight());
        assert_eq!(cube.fill_holes(8), 1);
        assert!(cube.is_watertight());
        assert!(cube.volume() > 0.0);
        cube.flip_normals();
        assert!(cube.volume() < 0.0);
        assert!(cube.orient_outward() > 0);
        assert!(cube.volume() > 0.0);
    }

    #[test]
    fn duplicate_and_degenerate_faces_are_dropped() {
        let mut cube = crate::media::mesh::cube(Vec3::splat(1.0), [9, 9, 9, 255]);
        let face = cube.faces[0].clone();
        cube.faces.push(face);
        cube.faces.push(Face { indices: vec![0, 1, 1], texcoords: None, material: 0 });
        assert_eq!(cube.remove_duplicate_faces(), 1);
        assert_eq!(cube.remove_degenerate(), 1);
    }

    #[test]
    fn primitives_are_watertight_with_positive_volume() {
        use std::f64::consts::PI;
        let color = [200, 100, 50, 255];
        // (name, mesh, analytic volume when the shape is a closed solid)
        let cases: Vec<(&str, Mesh, Option<f64>)> = vec![
            ("cube", cube(Vec3::splat(2.0), color), Some(8.0)),
            ("icosphere", icosphere(1.0, 3, color), Some(4.0 / 3.0 * PI)),
            ("uv_sphere", uv_sphere(1.0, 32, 16, color), Some(4.0 / 3.0 * PI)),
            ("cylinder", cylinder(1.0, 2.0, 64, true, color), Some(PI * 2.0)),
            ("cone", cone(1.0, 2.0, 64, true, color), Some(PI * 2.0 / 3.0)),
            ("torus", torus(1.0, 0.25, 48, 24, color), Some(2.0 * PI * PI * 0.25 * 0.25)),
            ("capsule", capsule(1.0, 2.0, 32, 8, color), Some(PI * 2.0 + 4.0 / 3.0 * PI)),
            ("torus_knot", torus_knot(2, 3, 1.5, 0.15, 96, 12, color), None),
        ];
        for (name, mesh, analytic) in cases {
            assert!(mesh.is_watertight(), "{name} is not watertight");
            let volume = mesh.volume();
            assert!(volume > 0.0, "{name} has volume {volume} (inward winding?)");
            if let Some(analytic) = analytic {
                let error = (volume - analytic).abs() / analytic;
                assert!(error < 0.05, "{name}: volume {volume:.4} vs analytic {analytic:.4} ({:.1}% off)", error * 100.0);
            }
        }
    }

    #[test]
    fn capsule_has_no_degenerate_faces() {
        let mesh = capsule(1.0, 2.0, 16, 4, [1, 2, 3, 255]);
        let mut edges: HashMap<(u32, u32), usize> = HashMap::new();
        for (_, triangle) in mesh.triangles() {
            for (a, b) in [(triangle[0], triangle[1]), (triangle[1], triangle[2]), (triangle[2], triangle[0])] {
                assert_ne!(a, b, "a triangle repeats a vertex");
                let key = if a < b { (a, b) } else { (b, a) };
                *edges.entry(key).or_default() += 1;
            }
        }
        assert!(!edges.is_empty() && edges.values().all(|count| *count == 2), "the capsule is not watertight");
        // No zero-radius ring: no face may repeat the same position under different indices.
        for face in &mesh.faces {
            let points: std::collections::HashSet<(u64, u64, u64)> = face
                .indices
                .iter()
                .map(|index| {
                    let position = mesh.positions[*index as usize];
                    (position.x.to_bits(), position.y.to_bits(), position.z.to_bits())
                })
                .collect();
            assert_eq!(points.len(), face.indices.len(), "a face repeats a position: {face:?}");
        }
    }

    #[test]
    fn weld_merges_points_across_cell_boundaries() {
        // 0.9 apart, but on opposite sides of a tolerance-sized cell boundary.
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::new(0.9, 0.0, 0.0), Vec3::new(1.8, 0.0, 0.0)];
        mesh.weld(1.0);
        assert_eq!(mesh.positions.len(), 1);
    }

    #[test]
    fn weld_keeps_points_farther_apart_than_the_tolerance() {
        // Both round into the same cell under the old rounded-key scheme, but they are
        // sqrt(3) * 0.98 apart - far more than the tolerance.
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::splat(0.51), Vec3::splat(1.49)];
        mesh.weld(1.0);
        assert_eq!(mesh.positions.len(), 2);
    }

    #[test]
    fn weld_does_not_chain_beyond_the_tolerance() {
        // 0 and 0.9 merge; 1.8 is 1.8 from the kept vertex, so it must stay.
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::default(), Vec3::new(0.9, 0.0, 0.0), Vec3::new(1.8, 0.0, 0.0)];
        mesh.weld(1.0);
        assert_eq!(mesh.positions.len(), 2);
    }

    #[test]
    fn orient_outward_repairs_a_mixed_winding_component() {
        let mut cube = crate::media::mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        // One inward face: the component is still mostly outward, so the volume sign alone
        // would not notice.
        cube.faces[0].indices.reverse();
        assert!(cube.volume() > 0.0);
        assert!(cube.orient_outward() > 0);
        assert!(cube.is_watertight());
        assert!((cube.volume() - 8.0).abs() < 1e-9);
    }

    #[test]
    fn orient_outward_flips_a_fully_inverted_component() {
        let mut cube = crate::media::mesh::cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        cube.flip_normals();
        assert!(cube.volume() < 0.0);
        let faces = cube.faces.len();
        assert_eq!(cube.orient_outward(), faces);
        assert!((cube.volume() - 8.0).abs() < 1e-9);
    }

    #[test]
    fn subdividing_zero_levels_changes_nothing() {
        let mut sphere = uv_sphere(1.0, 8, 4, [1, 2, 3, 255]);
        let positions = sphere.positions.clone();
        let triangles = sphere.triangle_count();
        assert!(!sphere.subdivide(0));
        assert_eq!(sphere.positions, positions);
        assert_eq!(sphere.triangle_count(), triangles);
    }

    #[test]
    fn subdivision_keeps_boundary_vertices_on_the_boundary() {
        // A vertex in the middle of the open edge must not be pulled inward by the
        // interior beta stencil.
        let mut sheet = plane(2.0, 2.0, 4, 4, [1, 2, 3, 255]);
        let boundary = sheet
            .positions
            .iter()
            .position(|position| position.x.abs() < 1e-12 && (position.z + 1.0).abs() < 1e-12)
            .expect("the midpoint of the back edge");
        sheet.subdivide(1);
        let moved = sheet.positions[boundary];
        assert!(moved.x.abs() < 1e-12, "{moved:?}");
        assert!((moved.z + 1.0).abs() < 1e-12, "{moved:?}");
    }

    #[test]
    fn volume_and_area_ignore_out_of_range_faces() {
        let mut mesh = Mesh::new();
        mesh.positions = vec![Vec3::default(), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)];
        mesh.add_triangle(0, 1, 2, 0);
        mesh.add_triangle(0, 1, 99, 0);
        assert!(mesh.volume().is_finite());
        assert!(mesh.surface_area().is_finite());
        assert!((mesh.surface_area() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn affine_transform_applies_row_major_matrices() {
        let mut cube = cube(Vec3::splat(2.0), [1, 2, 3, 255]);
        // Translation.
        cube.transform_affine([[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 2.0], [0.0, 0.0, 1.0, 3.0], [0.0, 0.0, 0.0, 1.0]]);
        let bounds = cube.bounds();
        assert!((bounds.min - Vec3::new(0.0, 1.0, 2.0)).length() < 1e-12, "{:?}", bounds.min);
        assert!((bounds.max - Vec3::new(2.0, 3.0, 4.0)).length() < 1e-12, "{:?}", bounds.max);
        // 90 degrees around z: (x, y) -> (-y, x).
        cube.transform_affine([[0.0, -1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
        let bounds = cube.bounds();
        assert!((bounds.min - Vec3::new(-3.0, 0.0, 2.0)).length() < 1e-12, "{:?}", bounds.min);
        assert!((bounds.max - Vec3::new(-1.0, 2.0, 4.0)).length() < 1e-12, "{:?}", bounds.max);
    }

    #[test]
    fn align_points_recovers_a_known_transform() {
        let mut mesh = Mesh::new();
        mesh.positions = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 2.0, 0.0),
            Vec3::new(0.0, 0.0, 3.0),
            Vec3::new(1.0, 1.0, 1.0),
        ];
        let scale = 1.5;
        let angles = Vec3::new(15.0, -25.0, 40.0);
        let translation = Vec3::new(1.0, -2.0, 0.5);
        let target: Vec<[f64; 3]> = mesh
            .positions
            .iter()
            .map(|point| {
                let moved = rotate_euler(*point, angles) * scale + translation;
                [moved.x, moved.y, moved.z]
            })
            .collect();
        let pairs: Vec<([f64; 3], [f64; 3])> = mesh
            .positions
            .iter()
            .zip(&target)
            .map(|(point, to)| ([point.x, point.y, point.z], *to))
            .collect();
        let stats = mesh.align_points(&pairs).unwrap();
        assert!((stats["scale"].as_f64().unwrap() - scale).abs() < 1e-9, "{stats}");
        assert!(stats["rms"].as_f64().unwrap() < 1e-9, "{stats}");
        for (position, target) in mesh.positions.iter().zip(&target) {
            assert!((*position - Vec3::new(target[0], target[1], target[2])).length() < 1e-9, "{position:?} vs {target:?}");
        }
    }

    #[test]
    fn align_points_needs_enough_spread_out_pairs() {
        let mut mesh = cube(Vec3::splat(1.0), [1, 2, 3, 255]);
        assert!(mesh.align_points(&[([0.0; 3], [0.0; 3])]).is_err());
        // Three copies of one source cannot define a scale.
        let same = [([1.0, 1.0, 1.0], [0.0, 0.0, 0.0]); 3];
        assert!(mesh.align_points(&same).is_err());
    }
}

#[cfg(test)]
mod decimate_tests {
    #[test]
    fn decimation_meets_the_target_and_keeps_indices_valid() {
        let mut sphere = crate::media::mesh::uv_sphere(1.0, 32, 16, [200, 100, 50, 255]);
        let before = sphere.triangle_count();
        assert!(before > 100, "{before}");
        sphere.decimate(100);
        assert!(sphere.triangle_count() <= 100, "{}", sphere.triangle_count());
        assert!(!sphere.faces.is_empty());
        assert!(sphere.faces.iter().all(|face| face.indices.iter().all(|index| (*index as usize) < sphere.positions.len())));
    }
}

#[cfg(test)]
mod plane_tests {
    use super::*;

    #[test]
    fn a_plane_faces_up() {
        let plane = plane(2.0, 2.0, 2, 2, [200, 200, 200, 255]);
        let face = &plane.faces[0];
        let a = plane.positions[face.indices[0] as usize];
        let b = plane.positions[face.indices[1] as usize];
        let c = plane.positions[face.indices[2] as usize];
        let normal = (b - a).cross(c - a);
        // +Y, so the visible side is above the ground plane.
        assert!(normal.y > 0.0, "normal {normal:?}");
    }
}
