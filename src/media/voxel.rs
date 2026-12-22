//! Voxel models: solid voxelization of meshes, boolean operations, greedy surface extraction,
//! image-to-voxel conversion and MagicaVoxel export.
//!
//! Voxels are a dense 3D grid of optional RGBA cells. Booleans are done on that grid (robust and
//! resolution-controlled), and the result turns back into a mesh by emitting only the faces that
//! border empty space, merged greedily into large quads.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use image::RgbaImage;
use serde_json::{json, Value};

use crate::media::mesh::Mesh;
use crate::media::uv;
use crate::media::vecmath::{Aabb, Vec3};

#[derive(Clone, Debug)]
pub struct VoxelGrid {
    pub origin: Vec3,
    pub cell: f64,
    pub dims: [usize; 3],
    pub cells: Vec<Option<[u8; 4]>>,
}

/// Most cells one grid may have - a document is not a dump of a whole disk, and the grid is
/// allocated densely.
pub const MAX_CELLS: usize = 24_000_000;

impl VoxelGrid {
    /// Allocate a dense grid. This is the one place the cell cap is enforced, so every
    /// constructor (layers, JSON, .vox, booleans) is covered.
    pub fn new(origin: Vec3, cell: f64, dims: [usize; 3]) -> Result<VoxelGrid, String> {
        let total = dims[0].saturating_mul(dims[1]).saturating_mul(dims[2]);
        if total > MAX_CELLS {
            return Err(format!("the voxel grid {dims:?} has {total} cells (at most {MAX_CELLS})"));
        }
        Ok(VoxelGrid { origin, cell, dims, cells: vec![None; total] })
    }

    pub fn count(&self) -> usize {
        self.cells.iter().filter(|cell| cell.is_some()).count()
    }

    fn index(&self, x: usize, y: usize, z: usize) -> usize {
        x + self.dims[0] * (y + self.dims[1] * z)
    }

    pub fn get(&self, x: usize, y: usize, z: usize) -> Option<[u8; 4]> {
        if x >= self.dims[0] || y >= self.dims[1] || z >= self.dims[2] {
            return None;
        }
        self.cells[self.index(x, y, z)]
    }

    pub fn set(&mut self, x: usize, y: usize, z: usize, color: Option<[u8; 4]>) {
        if x < self.dims[0] && y < self.dims[1] && z < self.dims[2] {
            let index = self.index(x, y, z);
            self.cells[index] = color;
        }
    }

    pub fn bounds(&self) -> Aabb {
        let size = Vec3::new(self.dims[0] as f64, self.dims[1] as f64, self.dims[2] as f64) * self.cell;
        Aabb { min: self.origin, max: self.origin + size }
    }

    /// Sample the grid at a world point (nearest cell).
    pub fn sample(&self, point: Vec3) -> Option<[u8; 4]> {
        let local = (point - self.origin) * (1.0 / self.cell);
        let (x, y, z) = (local.x.floor() as i64, local.y.floor() as i64, local.z.floor() as i64);
        if x < 0 || y < 0 || z < 0 {
            return None;
        }
        self.get(x as usize, y as usize, z as usize)
    }

    /// Rasterize a mesh into a voxel grid. `solid` also fills the interior (after a flood fill
    /// of the outside), which is what boolean operations need.
    pub fn from_mesh(mesh: &Mesh, resolution: u32, solid: bool) -> Result<VoxelGrid, String> {
        let bounds = mesh.bounds();
        if bounds.is_empty() {
            return Err("the mesh has no vertices".into());
        }
        let extent = bounds.size();
        let longest = extent.x.max(extent.y).max(extent.z).max(1e-9);
        let resolution = resolution.clamp(4, 192);
        let cell = longest / resolution as f64;
        let dims = [
            ((extent.x + cell * 2.0) / cell).ceil().max(1.0) as usize,
            ((extent.y + cell * 2.0) / cell).ceil().max(1.0) as usize,
            ((extent.z + cell * 2.0) / cell).ceil().max(1.0) as usize,
        ];
        if dims[0].saturating_mul(dims[1]).saturating_mul(dims[2]) > MAX_CELLS {
            return Err("the voxel grid would be too large - lower the resolution".into());
        }
        let origin = bounds.min - Vec3::splat(cell);
        let mut grid = VoxelGrid::new(origin, cell, dims)?;
        let threshold = cell * 0.75;
        for (material, triangle) in mesh.triangles() {
            let a = mesh.positions[triangle[0] as usize];
            let b = mesh.positions[triangle[1] as usize];
            let c = mesh.positions[triangle[2] as usize];
            if (b - a).cross(c - a).length() < 1e-12 {
                continue;
            }
            let color = mesh.material_color(material);
            let min = a.min(b).min(c) - Vec3::splat(cell);
            let max = a.max(b).max(c) + Vec3::splat(cell);
            let to_index = |value: f64, axis: usize| -> i64 {
                let origin = [origin.x, origin.y, origin.z][axis];
                ((value - origin) / cell).floor() as i64
            };
            let (x0, x1) = (to_index(min.x, 0), to_index(max.x, 0));
            let (y0, y1) = (to_index(min.y, 1), to_index(max.y, 1));
            let (z0, z1) = (to_index(min.z, 2), to_index(max.z, 2));
            for z in z0.max(0)..=z1.min(dims[2] as i64 - 1) {
                for y in y0.max(0)..=y1.min(dims[1] as i64 - 1) {
                    for x in x0.max(0)..=x1.min(dims[0] as i64 - 1) {
                        let center = origin + Vec3::new(x as f64 + 0.5, y as f64 + 0.5, z as f64 + 0.5) * cell;
                        if point_triangle_distance(center, a, b, c) <= threshold {
                            grid.set(x as usize, y as usize, z as usize, Some(color));
                        }
                    }
                }
            }
        }
        if grid.count() == 0 {
            return Err("the mesh did not hit any voxel - try a higher resolution".into());
        }
        if solid {
            grid.fill_interior(mesh.dominant_color());
        }
        Ok(grid)
    }

    /// Mark every empty voxel that the outside cannot reach as solid.
    fn fill_interior(&mut self, interior_color: [u8; 4]) {
        let [nx, ny, nz] = self.dims;
        // The rasterized surface can have one-voxel cracks (a triangle touching a cell only at a
        // corner). Thickening it by one before the flood keeps those from leaking the interior.
        let mut barrier = vec![false; self.cells.len()];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if self.cells[self.index(x, y, z)].is_none() {
                        continue;
                    }
                    for dz in -1i64..=1 {
                        for dy in -1i64..=1 {
                            for dx in -1i64..=1 {
                                let (px, py, pz) = (x as i64 + dx, y as i64 + dy, z as i64 + dz);
                                if px >= 0 && py >= 0 && pz >= 0 && px < nx as i64 && py < ny as i64 && pz < nz as i64 {
                                    barrier[self.index(px as usize, py as usize, pz as usize)] = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut outside = vec![false; self.cells.len()];
        let mut queue = VecDeque::new();
        let seed = |x: usize, y: usize, z: usize, outside: &mut Vec<bool>, queue: &mut VecDeque<(usize, usize, usize)>| {
            let index = self.index(x, y, z);
            if !outside[index] && !barrier[index] {
                outside[index] = true;
                queue.push_back((x, y, z));
            }
        };
        for z in 0..nz {
            for y in 0..ny {
                seed(0, y, z, &mut outside, &mut queue);
                seed(nx - 1, y, z, &mut outside, &mut queue);
            }
        }
        for z in 0..nz {
            for x in 0..nx {
                seed(x, 0, z, &mut outside, &mut queue);
                seed(x, ny - 1, z, &mut outside, &mut queue);
            }
        }
        for y in 0..ny {
            for x in 0..nx {
                seed(x, y, 0, &mut outside, &mut queue);
                seed(x, y, nz - 1, &mut outside, &mut queue);
            }
        }
        while let Some((x, y, z)) = queue.pop_front() {
            // 26-connectivity: a 6-connected flood can slip through the diagonal gaps between
            // voxels of a one-voxel-thick surface and wrongly mark the interior as outside.
            for dz in -1i64..=1 {
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        if dx == 0 && dy == 0 && dz == 0 {
                            continue;
                        }
                        let (nx2, ny2, nz2) = (x as i64 + dx, y as i64 + dy, z as i64 + dz);
                        if nx2 < 0 || ny2 < 0 || nz2 < 0 || nx2 >= nx as i64 || ny2 >= ny as i64 || nz2 >= nz as i64 {
                            continue;
                        }
                        let (nx2, ny2, nz2) = (nx2 as usize, ny2 as usize, nz2 as usize);
                        let index = self.index(nx2, ny2, nz2);
                        if !outside[index] && !barrier[index] {
                            outside[index] = true;
                            queue.push_back((nx2, ny2, nz2));
                        }
                    }
                }
            }
        }
        for (index, cell) in self.cells.iter_mut().enumerate() {
            if cell.is_none() && !outside[index] {
                *cell = Some(interior_color);
            }
        }
    }

    /// Extract the visible surface as a mesh, merging coplanar same-color faces into quads.
    pub fn to_mesh(&self) -> Mesh {
        let mut mesh = Mesh::new();
        mesh.materials.clear();
        let dims = self.dims;
        // Which slices along each axis hold anything. A grid that is large but almost empty
        // (a long thin line, say) then costs its voxels, not one pass per dimension.
        let mut occupied: [Vec<bool>; 3] = [vec![false; dims[0]], vec![false; dims[1]], vec![false; dims[2]]];
        for z in 0..dims[2] {
            for y in 0..dims[1] {
                for x in 0..dims[0] {
                    if self.cells[self.index(x, y, z)].is_some() {
                        occupied[0][x] = true;
                        occupied[1][y] = true;
                        occupied[2][z] = true;
                    }
                }
            }
        }
        for axis in 0..3 {
            let u = (axis + 1) % 3;
            let v = (axis + 2) % 3;
            let (du, dv) = (dims[u], dims[v]);
            for direction in [-1i64, 1] {
                for slice in 0..dims[axis] {
                    if !occupied[axis][slice] {
                        continue;
                    }
                    let mut mask: Vec<Option<[u8; 4]>> = vec![None; du * dv];
                    for j in 0..dv {
                        for i in 0..du {
                            let mut position = [0usize; 3];
                            position[axis] = slice;
                            position[u] = i;
                            position[v] = j;
                            if let Some(color) = self.get(position[0], position[1], position[2]) {
                                let neighbor = slice as i64 + direction;
                                let empty = neighbor < 0
                                    || neighbor >= dims[axis] as i64
                                    || {
                                        let mut neighbor_position = position;
                                        neighbor_position[axis] = neighbor as usize;
                                        self.get(neighbor_position[0], neighbor_position[1], neighbor_position[2]).is_none()
                                    };
                                if empty {
                                    mask[j * du + i] = Some(color);
                                }
                            }
                        }
                    }
                    for j in 0..dv {
                        let mut i = 0;
                        while i < du {
                            let Some(color) = mask[j * du + i] else {
                                i += 1;
                                continue;
                            };
                            let mut width = 1;
                            while i + width < du && mask[j * du + i + width] == Some(color) {
                                width += 1;
                            }
                            let mut height = 1;
                            'grow: while j + height < dv {
                                for k in 0..width {
                                    if mask[(j + height) * du + i + k] != Some(color) {
                                        break 'grow;
                                    }
                                }
                                height += 1;
                            }
                            let plane = if direction > 0 { slice + 1 } else { slice } as f64;
                            let mut base = [0f64; 3];
                            base[axis] = plane;
                            base[u] = i as f64;
                            base[v] = j as f64;
                            let corner = |a: f64, b: f64| {
                                let mut point = base;
                                point[u] += a;
                                point[v] += b;
                                self.origin + Vec3::new(point[0], point[1], point[2]) * self.cell
                            };
                            let corners = if direction > 0 {
                                [corner(0.0, 0.0), corner(width as f64, 0.0), corner(width as f64, height as f64), corner(0.0, height as f64)]
                            } else {
                                [corner(0.0, 0.0), corner(0.0, height as f64), corner(width as f64, height as f64), corner(width as f64, 0.0)]
                            };
                            let material = mesh.add_material(color);
                            let indices: Vec<u32> = corners.iter().map(|point| mesh.add_vertex(*point)).collect();
                            mesh.add_face(indices, material);
                            for y in 0..height {
                                for x in 0..width {
                                    mask[(j + y) * du + i + x] = None;
                                }
                            }
                            i += width;
                        }
                    }
                }
            }
        }
        mesh
    }

    /// Union, difference or intersection with another grid, resampled onto a shared lattice.
    pub fn boolean(&self, other: &VoxelGrid, operation: &str) -> Result<VoxelGrid, String> {
        let min = self.bounds().min.min(other.bounds().min);
        let max = self.bounds().max.max(other.bounds().max);
        let cell = self.cell.max(other.cell);
        let size = max - min + Vec3::splat(cell * 2.0);
        let dims = [
            (size.x / cell).ceil() as usize,
            (size.y / cell).ceil() as usize,
            (size.z / cell).ceil() as usize,
        ];
        if dims[0].saturating_mul(dims[1]).saturating_mul(dims[2]) > MAX_CELLS {
            return Err("the boolean voxel grid would be too large - lower the resolution".into());
        }
        let origin = min - Vec3::splat(cell);
        let mut output = VoxelGrid::new(origin, cell, dims)?;
        for z in 0..dims[2] {
            for y in 0..dims[1] {
                for x in 0..dims[0] {
                    let center = origin + Vec3::new(x as f64 + 0.5, y as f64 + 0.5, z as f64 + 0.5) * cell;
                    let a = self.sample(center);
                    let b = other.sample(center);
                    let value = match operation {
                        "union" => a.or(b),
                        "difference" | "subtract" => {
                            if b.is_some() {
                                None
                            } else {
                                a
                            }
                        }
                        "intersect" | "intersection" => {
                            if b.is_some() {
                                a
                            } else {
                                None
                            }
                        }
                        other => return Err(format!("unknown boolean operation '{other}' (union, difference, intersect)")),
                    };
                    if let Some(color) = value {
                        output.set(x, y, z, Some(color));
                    }
                }
            }
        }
        if output.count() == 0 {
            return Err("the boolean result is empty - do the shapes overlap?".into());
        }
        Ok(output)
    }

    /// A sparse JSON document: the palette plus one entry per voxel.
    pub fn to_json(&self) -> Value {
        let mut palette: Vec<[u8; 4]> = Vec::new();
        let mut lookup: HashMap<[u8; 4], usize> = HashMap::new();
        let mut voxels = Vec::new();
        for z in 0..self.dims[2] {
            for y in 0..self.dims[1] {
                for x in 0..self.dims[0] {
                    if let Some(color) = self.get(x, y, z) {
                        let index = *lookup.entry(color).or_insert_with(|| {
                            palette.push(color);
                            palette.len() - 1
                        });
                        voxels.push(json!([x, y, z, index]));
                    }
                }
            }
        }
        json!({
            "format": "draw-mcp-voxels",
            "version": 1,
            "origin": [self.origin.x, self.origin.y, self.origin.z],
            "cell": self.cell,
            "dims": self.dims,
            "palette": palette.iter().map(|color| hex(*color)).collect::<Vec<_>>(),
            "voxels": voxels,
        })
    }

    pub fn from_json(value: &Value) -> Result<VoxelGrid, String> {
        let dims_value = value.get("dims").and_then(Value::as_array).ok_or("voxel document needs dims")?;
        if dims_value.len() < 3 {
            return Err("dims needs three numbers".into());
        }
        // Floats are not dimensions: silently flooring 2.5 to 1 would build the wrong grid.
        let dimension = |index: usize| -> Result<usize, String> {
            let value = dims_value[index]
                .as_u64()
                .ok_or_else(|| format!("dims[{index}] must be a non-negative integer, not {}", dims_value[index]))?;
            usize::try_from(value).map_err(|_| format!("dims[{index}] is too large: {value}"))
        };
        let dims = [dimension(0)?, dimension(1)?, dimension(2)?];
        // A document from disk is untrusted: refuse huge dense grids before allocating them.
        if dims[0].saturating_mul(dims[1]).saturating_mul(dims[2]) > MAX_CELLS {
            return Err(format!("dims {dims:?} is too large (at most {MAX_CELLS} cells)"));
        }
        let origin = value.get("origin").map(|value| Vec3::from_json(value, Vec3::default())).unwrap_or_default();
        let cell = value.get("cell").and_then(Value::as_f64).unwrap_or(1.0);
        if !cell.is_finite() || cell <= 0.0 {
            return Err(format!("cell must be a positive number, not {cell}"));
        }
        let mut palette = Vec::new();
        if let Some(colors) = value.get("palette").and_then(Value::as_array) {
            for color in colors {
                palette.push(match color {
                    Value::String(text) => crate::media::image_tools::parse_color_str(text)?.0,
                    other => crate::media::image_tools::parse_color(other)?.0,
                });
            }
        }
        let mut grid = VoxelGrid::new(origin, cell, dims)?;
        if let Some(voxels) = value.get("voxels").and_then(Value::as_array) {
            for voxel in voxels {
                let items = voxel.as_array().ok_or("each voxel must be [x, y, z, paletteIndex]")?;
                if items.len() < 4 {
                    continue;
                }
                let (x, y, z) = (
                    items[0].as_u64().unwrap_or(0) as usize,
                    items[1].as_u64().unwrap_or(0) as usize,
                    items[2].as_u64().unwrap_or(0) as usize,
                );
                let color = palette.get(items[3].as_u64().unwrap_or(0) as usize).copied().unwrap_or([255, 255, 255, 255]);
                grid.set(x, y, z, Some(color));
            }
        }
        Ok(grid)
    }

    pub fn load_json(path: &Path) -> Result<VoxelGrid, String> {
        let text = std::fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
        let value: Value = serde_json::from_str(&text).map_err(|error| format!("{} is not valid JSON: {error}", path.display()))?;
        VoxelGrid::from_json(&value)
    }

    pub fn save_json(&self, path: &Path) -> Result<(), String> {
        crate::media::paths::ensure_parent(path)?;
        let text = serde_json::to_string_pretty(&self.to_json()).map_err(|error| error.to_string())?;
        std::fs::write(path, text + "\n").map_err(|error| format!("could not write {}: {error}", path.display()))
    }

    /// Build a voxel grid from stacked character layers: one string per X row, one layer per Y.
    pub fn from_layers(layers: &[Vec<String>], palette: &HashMap<char, Option<[u8; 4]>>, cell: f64) -> Result<VoxelGrid, String> {
        let depth = layers.iter().map(Vec::len).max().unwrap_or(0);
        let width = layers.iter().flat_map(|layer| layer.iter()).map(|row| row.chars().count()).max().unwrap_or(0);
        if width == 0 || depth == 0 || layers.is_empty() {
            return Err("layers is empty".into());
        }
        let mut grid = VoxelGrid::new(Vec3::default(), cell, [width, layers.len(), depth])?;
        for (y, layer) in layers.iter().enumerate() {
            for (z, row) in layer.iter().enumerate() {
                for (x, character) in row.chars().enumerate() {
                    if let Some(color) = palette.get(&character).copied().flatten() {
                        grid.set(x, y, z, Some(color));
                    }
                }
            }
        }
        Ok(grid)
    }

    /// Turn an image into voxels: one column per pixel, extruded to a depth or a brightness height.
    pub fn from_image(
        image: &RgbaImage,
        mode: &str,
        cell: f64,
        depth: u32,
        max_height: u32,
        threshold: u8,
        flip_y: bool,
    ) -> Result<VoxelGrid, String> {
        let width = image.width() as usize;
        let height = image.height() as usize;
        let max_height = max_height.clamp(1, 512);
        let depth = depth.clamp(1, 512);
        let mode = match mode {
            "extrude" | "heightmap" | "pixel" => mode,
            other => return Err(format!("unknown voxel image mode '{other}' (extrude, heightmap, pixel)")),
        };
        let vertical = match mode {
            "heightmap" => max_height as usize,
            "pixel" => 1,
            _ => depth as usize,
        };
        // Checked before the dense grid is allocated: a big image times a tall column is
        // easily gigabytes.
        if width.saturating_mul(vertical).saturating_mul(height) > MAX_CELLS {
            return Err(format!(
                "the voxel grid would have {} cells ({}x{}x{}) - at most {MAX_CELLS}: lower depth/max_height or use a smaller image",
                width.saturating_mul(vertical).saturating_mul(height),
                width,
                vertical,
                height
            ));
        }
        let mut grid = VoxelGrid::new(Vec3::default(), cell, [width, vertical, height])?;
        for y in 0..height {
            for x in 0..width {
                let pixel = *image.get_pixel(x as u32, y as u32);
                if pixel[3] < threshold {
                    continue;
                }
                let luminance = (0.2126 * pixel[0] as f64 + 0.7152 * pixel[1] as f64 + 0.0722 * pixel[2] as f64) / 255.0;
                let column = match mode {
                    "heightmap" => (1.0 + luminance * (max_height - 1) as f64).round() as u32,
                    "pixel" => 1,
                    _ => depth,
                };
                let z = if flip_y { height - 1 - y } else { y };
                for level in 0..column {
                    grid.set(x, level as usize, z, Some(pixel.0));
                }
            }
        }
        Ok(grid)
    }

    /// Write a MagicaVoxel .vox file (up to 256 voxels per axis and 255 palette colors).
    /// MagicaVoxel is Z-up while Easy MCP is Y-up, so Y and Z swap on the way out.
    pub fn to_vox_bytes(&self) -> Result<Vec<u8>, String> {
        let vox_dims = [self.dims[0], self.dims[2], self.dims[1]];
        if vox_dims.iter().any(|dim| *dim > 256) {
            return Err(format!("MagicaVoxel holds at most 256 cells per axis, this grid is {:?}", self.dims));
        }
        let mut palette: Vec<[u8; 4]> = Vec::new();
        let mut lookup: HashMap<[u8; 4], u8> = HashMap::new();
        let mut voxels: Vec<(u8, u8, u8, u8)> = Vec::new();
        for z in 0..self.dims[2] {
            for y in 0..self.dims[1] {
                for x in 0..self.dims[0] {
                    if let Some(color) = self.get(x, y, z) {
                        let index = *lookup.entry(color).or_insert_with(|| {
                            palette.push(color);
                            palette.len() as u8
                        });
                        // (x, y, z) in Y-up becomes (x, z, y) in Z-up.
                        voxels.push((x as u8, z as u8, y as u8, index));
                    }
                }
            }
        }
        if palette.len() > 255 {
            return Err(format!("MagicaVoxel holds at most 255 colors, this model uses {}", palette.len()));
        }
        let size_content = {
            let mut content = Vec::new();
            for dim in vox_dims {
                content.extend_from_slice(&(dim as u32).to_le_bytes());
            }
            content
        };
        let xyzi_content = {
            let mut content = Vec::new();
            content.extend_from_slice(&(voxels.len() as u32).to_le_bytes());
            for (x, y, z, index) in &voxels {
                content.extend_from_slice(&[*x, *y, *z, *index]);
            }
            content
        };
        let rgba_content = {
            let mut content = Vec::new();
            for index in 0..256 {
                let color = palette.get(index).copied().unwrap_or(if index == 0 { [0, 0, 0, 0] } else { [0, 0, 0, 255] });
                content.extend_from_slice(&[color[0], color[1], color[2], color[3]]);
            }
            content
        };
        let chunk = |id: &[u8; 4], content: &[u8], children: &[u8]| {
            let mut bytes = Vec::with_capacity(12 + content.len() + children.len());
            bytes.extend_from_slice(id);
            bytes.extend_from_slice(&(content.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&(children.len() as u32).to_le_bytes());
            bytes.extend_from_slice(content);
            bytes.extend_from_slice(children);
            bytes
        };
        let mut children = Vec::new();
        children.extend_from_slice(&chunk(b"SIZE", &size_content, &[]));
        children.extend_from_slice(&chunk(b"XYZI", &xyzi_content, &[]));
        children.extend_from_slice(&chunk(b"RGBA", &rgba_content, &[]));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"VOX ");
        bytes.extend_from_slice(&150u32.to_le_bytes());
        bytes.extend_from_slice(&chunk(b"MAIN", &[], &children));
        Ok(bytes)
    }

    pub fn save_vox(&self, path: &Path) -> Result<(), String> {
        let bytes = self.to_vox_bytes()?;
        crate::media::paths::ensure_parent(path)?;
        std::fs::write(path, bytes).map_err(|error| format!("could not write {}: {error}", path.display()))
    }

    /// Read a MagicaVoxel .vox file (its first model).
    pub fn from_vox_bytes(bytes: &[u8]) -> Result<VoxelGrid, String> {
        if bytes.len() < 8 || &bytes[0..4] != b"VOX " {
            return Err("not a MagicaVoxel .vox file".into());
        }
        let mut size: Option<[u32; 3]> = None;
        let mut entries: Vec<(u8, u8, u8, u8)> = Vec::new();
        let mut palette: Option<Vec<[u8; 4]>> = None;
        let mut offset = 8usize;
        while offset + 12 <= bytes.len() {
            let id = &bytes[offset..offset + 4];
            let content_size = u32::from_le_bytes([bytes[offset + 4], bytes[offset + 5], bytes[offset + 6], bytes[offset + 7]]) as usize;
            let children_size = u32::from_le_bytes([bytes[offset + 8], bytes[offset + 9], bytes[offset + 10], bytes[offset + 11]]) as usize;
            let content_start = offset + 12;
            let content_end = content_start.saturating_add(content_size);
            if content_end > bytes.len() {
                break;
            }
            match id {
                b"MAIN" => {
                    // MAIN has no content; its children start right after the header.
                    offset = content_start;
                    continue;
                }
                b"SIZE" if content_size >= 12 && size.is_none() => {
                    let read = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                    size = Some([read(content_start), read(content_start + 4), read(content_start + 8)]);
                }
                b"XYZI" if content_size >= 4 && entries.is_empty() => {
                    // The count is untrusted: a chunk can only hold as many entries as its
                    // own size allows, so a huge count cannot spin for billions of rounds.
                    let declared = u32::from_le_bytes([
                        bytes[content_start],
                        bytes[content_start + 1],
                        bytes[content_start + 2],
                        bytes[content_start + 3],
                    ]) as usize;
                    let count = declared.min((content_size - 4) / 4);
                    for index in 0..count {
                        let base = content_start + 4 + index * 4;
                        if base + 4 <= content_end {
                            entries.push((bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]));
                        }
                    }
                }
                b"RGBA" if content_size >= 1024 && palette.is_none() => {
                    let mut colors = Vec::with_capacity(256);
                    for index in 0..256 {
                        let base = content_start + index * 4;
                        colors.push([bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]]);
                    }
                    palette = Some(colors);
                }
                _ => {}
            }
            offset = content_end + children_size;
        }
        let size = size.ok_or("the .vox file has no SIZE chunk")?;
        if entries.is_empty() {
            return Err("the .vox file has no voxels".into());
        }
        // MagicaVoxel is Z-up: (x, y, z) comes back as (x, z, y). The format itself holds at
        // most 256 cells per axis, so a SIZE chunk claiming more is refused before the dense
        // allocation (the product alone would let [24_000_000, 1, 1] through).
        let dims = [size[0] as usize, size[2] as usize, size[1] as usize];
        if dims.iter().any(|dim| *dim == 0 || *dim > 256) {
            return Err(format!("the .vox model is {:?} - MagicaVoxel allows 1 to 256 cells per axis", dims));
        }
        let center = Vec3::new(dims[0] as f64, dims[1] as f64, dims[2] as f64) * -0.5;
        let mut grid = VoxelGrid::new(center, 1.0, dims)?;
        for (x, y, z, index) in entries {
            let color = if index == 0 {
                [255, 255, 255, 255]
            } else {
                palette
                    .as_ref()
                    .and_then(|colors| colors.get(index as usize - 1))
                    .copied()
                    .unwrap_or([255, 255, 255, 255])
            };
            grid.set(x as usize, z as usize, y as usize, Some(color));
        }
        Ok(grid)
    }

    pub fn load_vox(path: &Path) -> Result<VoxelGrid, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
        VoxelGrid::from_vox_bytes(&bytes)
    }
}

pub fn hex(color: [u8; 4]) -> String {
    if color[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", color[0], color[1], color[2], color[3])
    }
}

/// Dominant-axis box projection: which two axes become u/v, and their signs. The same math as
/// `uv`'s private projection, so a revoxelized model unwraps like the rest of the app.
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

/// One material per color, named after its hex value.
fn voxel_material(mesh: &mut Mesh, colors: &mut HashMap<[u8; 4], usize>, color: [u8; 4]) -> usize {
    if let Some(index) = colors.get(&color) {
        return *index;
    }
    let index = mesh.add_material_named(&hex(color), color, None);
    colors.insert(color, index);
    index
}

/// Append one axis-aligned quad (or its two triangles) on the voxel lattice. Vertices are shared
/// inside a projection group (the same side direction) and split between groups, which is both a
/// seam for the UV layout and what makes `uv::pack` see real islands.
fn push_quad(
    mesh: &mut Mesh,
    lookup: &mut HashMap<(i64, i64, i64, usize), u32>,
    colors: &mut HashMap<[u8; 4], usize>,
    axis: usize,
    direction: i64,
    slice: usize,
    u: usize,
    v: usize,
    width: usize,
    height: usize,
    color: [u8; 4],
    triangles: bool,
) {
    let u_axis = (axis + 1) % 3;
    let v_axis = (axis + 2) % 3;
    let mut normal = Vec3::default();
    match axis {
        0 => normal.x = direction as f64,
        1 => normal.y = direction as f64,
        _ => normal.z = direction as f64,
    }
    let (project_u, project_v, u_sign, v_sign) = box_projection(normal);
    let group = axis * 2 + if direction > 0 { 0 } else { 1 };
    let mut base = [0f64; 3];
    base[axis] = if direction > 0 { slice as f64 + 1.0 } else { slice as f64 };
    base[u_axis] = u as f64;
    base[v_axis] = v as f64;
    let corner = |a: f64, b: f64| {
        let mut point = base;
        point[u_axis] += a;
        point[v_axis] += b;
        point
    };
    let corners = if direction > 0 {
        [corner(0.0, 0.0), corner(width as f64, 0.0), corner(width as f64, height as f64), corner(0.0, height as f64)]
    } else {
        [corner(0.0, 0.0), corner(0.0, height as f64), corner(width as f64, height as f64), corner(width as f64, 0.0)]
    };
    let material = voxel_material(mesh, colors, color);
    let mut indices = Vec::with_capacity(4);
    let mut texcoords = Vec::with_capacity(4);
    for point in corners {
        let key = (point[0] as i64, point[1] as i64, point[2] as i64, group);
        let index = *lookup.entry(key).or_insert_with(|| {
            mesh.positions.push(Vec3::new(point[0], point[1], point[2]));
            (mesh.positions.len() - 1) as u32
        });
        indices.push(index);
        mesh.texcoords.push([point[project_u] * u_sign, point[project_v] * v_sign]);
        texcoords.push((mesh.texcoords.len() - 1) as u32);
    }
    if triangles {
        mesh.add_face_uv(vec![indices[0], indices[1], indices[2]], vec![texcoords[0], texcoords[1], texcoords[2]], material);
        mesh.add_face_uv(vec![indices[0], indices[2], indices[3]], vec![texcoords[0], texcoords[2], texcoords[3]], material);
    } else {
        mesh.add_face_uv(indices, texcoords, material);
    }
}

/// The exposed surface of the grid, greedy-merged per color when `merge` is set.
fn surface_into_mesh(
    grid: &VoxelGrid,
    merge: bool,
    triangles: bool,
    mesh: &mut Mesh,
    lookup: &mut HashMap<(i64, i64, i64, usize), u32>,
    colors: &mut HashMap<[u8; 4], usize>,
) {
    let dims = grid.dims;
    for axis in 0..3 {
        let u = (axis + 1) % 3;
        let v = (axis + 2) % 3;
        let (du, dv) = (dims[u], dims[v]);
        for direction in [-1i64, 1] {
            for slice in 0..dims[axis] {
                let mut mask: Vec<Option<[u8; 4]>> = vec![None; du * dv];
                for j in 0..dv {
                    for i in 0..du {
                        let mut position = [0usize; 3];
                        position[axis] = slice;
                        position[u] = i;
                        position[v] = j;
                        if let Some(color) = grid.get(position[0], position[1], position[2]) {
                            let neighbor = slice as i64 + direction;
                            let exposed = neighbor < 0
                                || neighbor >= dims[axis] as i64
                                || {
                                    let mut neighbor_position = position;
                                    neighbor_position[axis] = neighbor as usize;
                                    grid.get(neighbor_position[0], neighbor_position[1], neighbor_position[2]).is_none()
                                };
                            if exposed {
                                mask[j * du + i] = Some(color);
                            }
                        }
                    }
                }
                for j in 0..dv {
                    let mut i = 0;
                    while i < du {
                        let Some(color) = mask[j * du + i] else {
                            i += 1;
                            continue;
                        };
                        let mut width = 1;
                        let mut height = 1;
                        if merge {
                            while i + width < du && mask[j * du + i + width] == Some(color) {
                                width += 1;
                            }
                            'grow: while j + height < dv {
                                for k in 0..width {
                                    if mask[(j + height) * du + i + k] != Some(color) {
                                        break 'grow;
                                    }
                                }
                                height += 1;
                            }
                        }
                        push_quad(mesh, lookup, colors, axis, direction, slice, i, j, width, height, color, triangles);
                        for y in 0..height {
                            for x in 0..width {
                                mask[(j + y) * du + i + x] = None;
                            }
                        }
                        i += width;
                    }
                }
            }
        }
    }
}

/// One full box per solid voxel, interior faces included (the "cubes" style).
fn cubes_into_mesh(
    grid: &VoxelGrid,
    mesh: &mut Mesh,
    lookup: &mut HashMap<(i64, i64, i64, usize), u32>,
    colors: &mut HashMap<[u8; 4], usize>,
) {
    for z in 0..grid.dims[2] {
        for y in 0..grid.dims[1] {
            for x in 0..grid.dims[0] {
                let Some(color) = grid.get(x, y, z) else { continue };
                let cell = [x, y, z];
                for axis in 0..3 {
                    let u = (axis + 1) % 3;
                    let v = (axis + 2) % 3;
                    for direction in [-1i64, 1] {
                        push_quad(mesh, lookup, colors, axis, direction, cell[axis], cell[u], cell[v], 1, 1, color, false);
                    }
                }
            }
        }
    }
}

/// Turn a voxel model back into a normal mesh with a box-projected, packed UV layout.
///
/// `style` is "cubes" (a box per voxel), "quads" (the exposed surface) or "triangles" (the same
/// surface split into triangles). For the surface styles `merge` greedy-merges coplanar faces of
/// the same color, and `uv_margin` is the gap the shelf packer leaves between islands.
pub fn revoxel(grid: &VoxelGrid, style: &str, merge: bool, uv_margin: f64) -> Result<(Mesh, Value), String> {
    let mut mesh = Mesh::new();
    mesh.materials.clear();
    let mut lookup: HashMap<(i64, i64, i64, usize), u32> = HashMap::new();
    let mut colors: HashMap<[u8; 4], usize> = HashMap::new();
    match style {
        "cubes" => cubes_into_mesh(grid, &mut mesh, &mut lookup, &mut colors),
        "quads" => surface_into_mesh(grid, merge, false, &mut mesh, &mut lookup, &mut colors),
        "triangles" => surface_into_mesh(grid, merge, true, &mut mesh, &mut lookup, &mut colors),
        other => return Err(format!("unknown revoxel style '{other}' (cubes, quads, triangles)")),
    }
    if mesh.faces.is_empty() {
        return Err("the voxel grid is empty".into());
    }
    // The lattice coordinates become world space only after the quads are built.
    for position in &mut mesh.positions {
        *position = *position * grid.cell + grid.origin;
    }
    let packed = uv::pack(&mut mesh, uv_margin)?;
    if style != "cubes" {
        // The projection seams split vertices so the islands pack separately; welding them back
        // makes the surface closed again. UVs are per corner, so the packed layout survives.
        let extent = mesh.bounds().size();
        let tolerance = (extent.x.max(extent.y).max(extent.z).max(1.0) * 1e-9).min(1e-6);
        mesh.weld(tolerance);
    }
    let stats = json!({
        "style": style,
        "merge": merge,
        "faces": mesh.faces.len(),
        "triangles": mesh.triangle_count(),
        "vertices": mesh.positions.len(),
        "materials": mesh.materials.len(),
        "islands": packed.get("islands").cloned().unwrap_or(Value::Null),
        "texcoords": mesh.texcoords.len(),
    });
    Ok((mesh, stats))
}

fn point_triangle_distance(point: Vec3, a: Vec3, b: Vec3, c: Vec3) -> f64 {
    let ab = b - a;
    let ac = c - a;
    let ap = point - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (point - a).length();
    }
    let bp = point - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (point - b).length();
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (point - (a + ab * v)).length();
    }
    let cp = point - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (point - c).length();
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (point - (a + ac * w)).length();
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (point - (b + (c - b) * w)).length();
    }
    let denominator = 1.0 / (va + vb + vc);
    let v = vb * denominator;
    let w = vc * denominator;
    (point - (a + ab * v + ac * w)).length()
}

/// Palette characters for the LLM-friendly layer format.
pub fn layer_palette(value: &Value) -> Result<HashMap<char, Option<[u8; 4]>>, String> {
    let mut palette = HashMap::new();
    match value {
        Value::String(name) => {
            let colors = crate::media::image_tools::named_palette(name).ok_or_else(|| format!("unknown palette '{name}'"))?;
            let characters = "0123456789abcdef".chars().collect::<Vec<_>>();
            for (index, color) in colors.iter().enumerate() {
                palette.insert(characters[index], Some(color.0));
            }
            palette.insert('.', None);
            palette.insert(' ', None);
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                if let Some(character) = key.chars().next() {
                    let color = if value.is_null() || value.as_str() == Some(".") || value.as_str() == Some("transparent") {
                        None
                    } else {
                        Some(crate::media::image_tools::parse_color(value)?.0)
                    };
                    palette.insert(character, color);
                }
            }
            palette.entry('.').or_insert(None);
            palette.entry(' ').or_insert(None);
        }
        _ => return Err("palette must be a name or an object mapping characters to colors".into()),
    }
    Ok(palette)
}

/// Layers may be an array of arrays of strings, or one array of strings per layer.
pub fn parse_layers(value: &Value) -> Result<Vec<Vec<String>>, String> {
    let layers = value.as_array().ok_or("layers must be an array")?;
    let mut parsed = Vec::new();
    for layer in layers {
        match layer {
            Value::Array(rows) => parsed.push(
                rows.iter()
                    .map(|row| row.as_str().map(str::to_string).ok_or_else(|| "each layer row must be a string".to_string()))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Value::String(block) => parsed.push(block.lines().map(|line| line.trim_end().to_string()).collect()),
            _ => return Err("each layer must be an array of strings or a multi-line string".into()),
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubes_voxelize_and_round_trip() {
        let cube = crate::media::mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let grid = VoxelGrid::from_mesh(&cube, 16, true).unwrap();
        assert!(grid.count() > 16 * 16 * 16 / 2);
        let mesh = grid.to_mesh();
        assert!(!mesh.faces.is_empty());
        let bounds = mesh.bounds();
        assert!((bounds.size().x - 2.0).abs() < 0.5);
        let json = grid.to_json();
        let back = VoxelGrid::from_json(&json).unwrap();
        assert_eq!(back.count(), grid.count());
    }

    #[test]
    fn boolean_difference_carves() {
        let outer = crate::media::mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let inner = crate::media::mesh::cube(Vec3::splat(1.0), [0, 255, 0, 255]);
        let a = VoxelGrid::from_mesh(&outer, 24, true).unwrap();
        let b = VoxelGrid::from_mesh(&inner, 24, true).unwrap();
        let difference = a.boolean(&b, "difference").unwrap();
        let intersection = a.boolean(&b, "intersect").unwrap();
        assert!(difference.count() < a.count());
        assert!(intersection.count() > 0);
        assert!(intersection.count() < difference.count());
    }

    #[test]
    fn layers_build_a_grid() {
        let layers = vec![vec!["##".to_string(), "#.".to_string()]];
        let mut palette = HashMap::new();
        palette.insert('#', Some([255, 0, 0, 255]));
        let grid = VoxelGrid::from_layers(&layers, &palette, 1.0).unwrap();
        assert_eq!(grid.dims, [2, 1, 2]);
        assert_eq!(grid.count(), 3);
    }

    #[test]
    fn from_image_refuses_an_oversized_grid() {
        // 300 * 300 * 512 cells is well past MAX_CELLS, and the guard runs before allocating.
        let image = RgbaImage::from_pixel(300, 300, image::Rgba([255, 0, 0, 255]));
        assert!(VoxelGrid::from_image(&image, "extrude", 1.0, 512, 16, 1, false).is_err());
    }

    #[test]
    fn from_image_extrudes_and_heightmaps() {
        let mut image = RgbaImage::new(2, 2);
        image.put_pixel(0, 0, image::Rgba([255, 255, 255, 255]));
        image.put_pixel(1, 0, image::Rgba([0, 0, 0, 255]));
        image.put_pixel(0, 1, image::Rgba([255, 255, 255, 0]));
        let extruded = VoxelGrid::from_image(&image, "extrude", 1.0, 3, 4, 1, false).unwrap();
        assert_eq!(extruded.dims, [2, 3, 2]);
        // The transparent pixel stays empty; the two opaque ones become 3-tall columns.
        assert_eq!(extruded.count(), 6);
        let heightmap = VoxelGrid::from_image(&image, "heightmap", 1.0, 1, 4, 1, true).unwrap();
        assert_eq!(heightmap.dims, [2, 4, 2]);
        // White is the full height, black the minimum, and flip_y swaps the rows.
        assert_eq!(heightmap.get(0, 3, 1), Some([255, 255, 255, 255]));
        assert_eq!(heightmap.get(1, 0, 1), Some([0, 0, 0, 255]));
        assert_eq!(heightmap.get(1, 1, 1), None);
    }

    #[test]
    fn vox_swaps_y_and_z() {
        let mut grid = VoxelGrid::new(Vec3::default(), 1.0, [4, 2, 3]).unwrap();
        grid.set(0, 1, 2, Some([255, 0, 0, 255]));
        let bytes = grid.to_vox_bytes().unwrap();
        assert_eq!(&bytes[0..4], b"VOX ");
        let size = bytes.windows(4).position(|window| window == b"SIZE").unwrap();
        let content = &bytes[size + 12..size + 24];
        let dims: Vec<u32> = (0..3)
            .map(|axis| u32::from_le_bytes([content[axis * 4], content[axis * 4 + 1], content[axis * 4 + 2], content[axis * 4 + 3]]))
            .collect();
        assert_eq!(dims, vec![4, 3, 2]);
        let xyzi = bytes.windows(4).position(|window| window == b"XYZI").unwrap();
        let count = u32::from_le_bytes([bytes[xyzi + 12], bytes[xyzi + 13], bytes[xyzi + 14], bytes[xyzi + 15]]);
        assert_eq!(count, 1);
        assert_eq!(&bytes[xyzi + 16..xyzi + 20], &[0, 2, 1, 1]);
        let back = VoxelGrid::from_vox_bytes(&bytes).unwrap();
        assert_eq!(back.dims, [4, 2, 3]);
        assert_eq!(back.count(), 1);
        assert_eq!(back.get(0, 1, 2), Some([255, 0, 0, 255]));
    }

    fn solid_cube_grid() -> VoxelGrid {
        let mut grid = VoxelGrid::new(Vec3::default(), 1.0, [2, 2, 2]).unwrap();
        for z in 0..2 {
            for y in 0..2 {
                for x in 0..2 {
                    grid.set(x, y, z, Some([255, 0, 0, 255]));
                }
            }
        }
        grid
    }

    fn all_uvs_inside(mesh: &Mesh) -> bool {
        mesh.faces.iter().all(|face| {
            face.texcoords.as_ref().is_some_and(|uvs| {
                uvs.iter()
                    .all(|index| mesh.texcoords.get(*index as usize).is_some_and(|uv| uv[0] >= 0.0 && uv[0] <= 1.0 && uv[1] >= 0.0 && uv[1] <= 1.0))
            })
        })
    }

    #[test]
    fn revoxel_styles() {
        let grid = solid_cube_grid();
        let (merged, stats) = revoxel(&grid, "quads", true, 0.01).unwrap();
        assert_eq!(merged.faces.len(), 6);
        assert_eq!(stats["faces"], 6);
        assert_eq!(stats["materials"], 1);
        assert_eq!(stats["islands"], 6);
        assert!(all_uvs_inside(&merged));

        let (faces, _) = revoxel(&grid, "quads", false, 0.01).unwrap();
        assert_eq!(faces.faces.len(), 24);
        assert!(all_uvs_inside(&faces));

        let (cubes, stats) = revoxel(&grid, "cubes", false, 0.01).unwrap();
        assert_eq!(cubes.faces.len(), 48);
        assert_eq!(stats["faces"], 48);
        assert_eq!(stats["materials"], 1);
        assert!(all_uvs_inside(&cubes));

        let (triangles, stats) = revoxel(&grid, "triangles", false, 0.01).unwrap();
        assert!(triangles.faces.iter().all(|face| face.indices.len() == 3));
        assert_eq!(triangles.faces.len(), 48);
        assert_eq!(stats["triangles"], 48);
        assert!(all_uvs_inside(&triangles));

        assert!(revoxel(&grid, "blobs", false, 0.01).is_err());
        let empty = VoxelGrid::new(Vec3::default(), 1.0, [2, 2, 2]).unwrap();
        assert!(revoxel(&empty, "quads", true, 0.01).is_err());
    }

    #[test]
    fn revoxel_makes_one_material_per_color() {
        let mut grid = solid_cube_grid();
        grid.set(0, 0, 0, Some([0, 255, 0, 128]));
        let (mesh, stats) = revoxel(&grid, "quads", false, 0.0).unwrap();
        assert_eq!(stats["materials"], 2);
        assert!(mesh.materials.iter().any(|material| material.name == hex([255, 0, 0, 255])));
        assert!(mesh.materials.iter().any(|material| material.name == hex([0, 255, 0, 128])));
        assert!(mesh.materials.iter().all(|material| material.texture.is_none()));
    }

    #[test]
    fn new_refuses_an_oversized_grid() {
        // One huge axis is refused even though the product is exactly at the limit.
        assert!(VoxelGrid::new(Vec3::default(), 1.0, [MAX_CELLS + 1, 1, 1]).is_err());
        assert!(VoxelGrid::new(Vec3::default(), 1.0, [2, 2, 2]).is_ok());
    }

    #[test]
    fn from_layers_refuses_an_oversized_grid() {
        // 5_000_000 x 1 x 5 cells is past MAX_CELLS; the guard runs before the dense grid.
        let layers = vec![vec!["x".repeat(5_000_000); 5]];
        let palette = HashMap::new();
        assert!(VoxelGrid::from_layers(&layers, &palette, 1.0).is_err());
    }

    #[test]
    fn vox_refuses_more_than_256_per_axis() {
        let mut grid = VoxelGrid::new(Vec3::default(), 1.0, [4, 2, 3]).unwrap();
        grid.set(0, 1, 2, Some([255, 0, 0, 255]));
        let mut bytes = grid.to_vox_bytes().unwrap();
        let position = bytes.windows(4).position(|window| window == b"SIZE").unwrap();
        bytes[position + 12..position + 16].copy_from_slice(&1000u32.to_le_bytes());
        assert!(VoxelGrid::from_vox_bytes(&bytes).is_err());
    }

    #[test]
    fn vox_xyzi_count_is_bounded_by_the_chunk() {
        let mut grid = VoxelGrid::new(Vec3::default(), 1.0, [4, 2, 3]).unwrap();
        grid.set(0, 1, 2, Some([255, 0, 0, 255]));
        let mut bytes = grid.to_vox_bytes().unwrap();
        let position = bytes.windows(4).position(|window| window == b"XYZI").unwrap();
        // A lying count must not make the reader spin four billion times.
        bytes[position + 12..position + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        let loaded = VoxelGrid::from_vox_bytes(&bytes).unwrap();
        assert_eq!(loaded.count(), 1);
    }

    #[test]
    fn from_json_rejects_float_dims_and_bad_cells() {
        assert!(VoxelGrid::from_json(&json!({ "dims": [2.5, 1, 1] })).is_err());
        assert!(VoxelGrid::from_json(&json!({ "dims": [1, 1, 1], "cell": 0 })).is_err());
        assert!(VoxelGrid::from_json(&json!({ "dims": [1, 1, 1], "cell": -1 })).is_err());
        assert!(VoxelGrid::from_json(&json!({ "dims": [1, 1, 1], "cell": 2 })).is_ok());
    }

    #[test]
    fn from_image_rejects_an_unknown_mode() {
        let image = RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        assert!(VoxelGrid::from_image(&image, "blob", 1.0, 1, 1, 1, false).is_err());
    }

    #[test]
    fn to_mesh_skips_empty_slices_but_keeps_every_face() {
        let mut grid = VoxelGrid::new(Vec3::default(), 1.0, [10_000, 1, 1]).unwrap();
        grid.set(5_000, 0, 0, Some([255, 0, 0, 255]));
        let mesh = grid.to_mesh();
        // A lone voxel shows all six sides.
        assert_eq!(mesh.faces.len(), 6);
    }
}
