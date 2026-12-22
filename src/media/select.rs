//! Face selection shared by the mesh tools that edit only part of a mesh.
//!
//! Every selector is optional and the ones that are given must all match (UV editing tools
//! commonly combine "the top faces" with "of this material"). `invert` flips the final answer,
//! which is how a tool turns "keep these" into "remove these".

use serde_json::Value;

use crate::media::mesh::Mesh;
use crate::media::vecmath::Vec3;

/// Which faces of a mesh a tool should touch.
#[derive(Clone, Debug, Default)]
pub struct FaceFilter {
    pub material: Option<String>,
    pub bounds: Option<(Vec3, Vec3)>,
    pub uv: Option<[f64; 4]>,
    pub direction: Option<String>,
    pub faces: Option<Vec<usize>>,
    pub invert: bool,
}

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
        return Err("bounds must be {min, max} or six numbers [minx, miny, minz, maxx, maxy, maxz]".into());
    };
    Ok((
        Vec3::new(min.x.min(max.x), min.y.min(max.y), min.z.min(max.z)),
        Vec3::new(min.x.max(max.x), min.y.max(max.y), min.z.max(max.z)),
    ))
}

fn parse_uv(value: &Value) -> Result<[f64; 4], String> {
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

/// The area-weighted normal of a polygon face (Newell's fan sum, so quads and n-gons work).
fn face_normal(mesh: &Mesh, face: usize) -> Vec3 {
    let indices = &mesh.faces[face].indices;
    if indices.len() < 3 {
        return Vec3::default();
    }
    let first = mesh.positions.get(indices[0] as usize).copied().unwrap_or_default();
    let mut normal = Vec3::default();
    for corner in 1..indices.len() - 1 {
        let b = mesh.positions.get(indices[corner] as usize).copied().unwrap_or_default();
        let c = mesh.positions.get(indices[corner + 1] as usize).copied().unwrap_or_default();
        normal = normal + (b - first).cross(c - first);
    }
    normal
}

/// The Minecraft/Blockbench direction a normal points in.
fn direction_name(normal: Vec3) -> &'static str {
    let (x, y, z) = (normal.x.abs(), normal.y.abs(), normal.z.abs());
    if x >= y && x >= z {
        if normal.x >= 0.0 {
            "east"
        } else {
            "west"
        }
    } else if y >= x && y >= z {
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

fn face_centroid(mesh: &Mesh, face: usize) -> Vec3 {
    let indices = &mesh.faces[face].indices;
    let mut centroid = Vec3::default();
    for index in indices {
        centroid = centroid + mesh.positions.get(*index as usize).copied().unwrap_or_default();
    }
    centroid * (1.0 / indices.len().max(1) as f64)
}

fn face_uv_bounds(mesh: &Mesh, face: usize) -> Option<([f64; 2], [f64; 2])> {
    let uvs = mesh.faces[face].texcoords.as_ref()?;
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for index in uvs {
        let Some(uv) = mesh.texcoords.get(*index as usize) else { continue };
        min[0] = min[0].min(uv[0]);
        min[1] = min[1].min(uv[1]);
        max[0] = max[0].max(uv[0]);
        max[1] = max[1].max(uv[1]);
    }
    if min[0].is_finite() {
        Some((min, max))
    } else {
        None
    }
}

impl FaceFilter {
    /// Read a filter from tool arguments. Unknown keys are ignored, so the same arguments object
    /// can carry a path and output next to the selectors.
    pub fn from_args(args: &Value) -> Result<FaceFilter, String> {
        let material = args.get("material").and_then(|value| match value {
            Value::String(name) => Some(name.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        });
        let bounds = args.get("bounds").filter(|value| !value.is_null()).map(parse_bounds).transpose()?;
        let uv = args.get("uv").filter(|value| !value.is_null()).map(parse_uv).transpose()?;
        let direction = match args.get("direction").and_then(Value::as_str) {
            Some(direction) => {
                let direction = direction.to_ascii_lowercase();
                if !matches!(direction.as_str(), "north" | "south" | "east" | "west" | "up" | "down") {
                    return Err(format!("unknown direction '{direction}' (north, south, east, west, up, down)"));
                }
                Some(direction)
            }
            None => None,
        };
        let faces = match args.get("faces") {
            Some(Value::Array(items)) => {
                let mut faces = Vec::with_capacity(items.len());
                for item in items {
                    let index = item.as_u64().ok_or_else(|| "faces must be a list of face indices".to_string())?;
                    faces.push(index as usize);
                }
                Some(faces)
            }
            Some(_) => return Err("faces must be a list of face indices".into()),
            None => None,
        };
        let invert = args.get("invert").and_then(Value::as_bool).unwrap_or(false);
        Ok(FaceFilter { material, bounds, uv, direction, faces, invert })
    }

    /// True when no selector is set, so the filter would match every face.
    pub fn is_empty(&self) -> bool {
        self.material.is_none() && self.bounds.is_none() && self.uv.is_none() && self.direction.is_none() && self.faces.is_none()
    }

    fn matches_any(&self, mesh: &Mesh, face: usize) -> bool {
        if mesh.faces.get(face).is_none() {
            return false;
        }
        if let Some(material) = &self.material {
            let by_name = mesh.materials.get(mesh.faces[face].material).is_some_and(|entry| &entry.name == material);
            let by_index = material.parse::<usize>().ok() == Some(mesh.faces[face].material);
            if !by_name && !by_index {
                return false;
            }
        }
        if let Some((low, high)) = self.bounds {
            let centroid = face_centroid(mesh, face);
            if (0..3).any(|axis| centroid.axis(axis) < low.axis(axis) || centroid.axis(axis) > high.axis(axis)) {
                return false;
            }
        }
        if let Some([u0, v0, u1, v1]) = self.uv {
            let Some((min, max)) = face_uv_bounds(mesh, face) else { return false };
            if max[0] < u0 || min[0] > u1 || max[1] < v0 || min[1] > v1 {
                return false;
            }
        }
        if let Some(direction) = &self.direction {
            if direction_name(face_normal(mesh, face)) != direction {
                return false;
            }
        }
        if let Some(faces) = &self.faces {
            if !faces.contains(&face) {
                return false;
            }
        }
        true
    }

    /// Whether one face passes the filter (with `invert` applied).
    pub fn matches(&self, mesh: &Mesh, face: usize) -> bool {
        if face >= mesh.faces.len() {
            return false;
        }
        self.matches_any(mesh, face) != self.invert
    }

    /// Every face index that passes the filter, in mesh order.
    pub fn select(&self, mesh: &Mesh) -> Vec<usize> {
        (0..mesh.faces.len()).filter(|face| self.matches(mesh, *face)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::mesh;
    use serde_json::json;

    fn uv_cube() -> Mesh {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 255, 255, 255]);
        cube.texcoords = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        for face in &mut cube.faces {
            face.texcoords = Some(vec![0, 1, 2, 3]);
        }
        cube
    }

    #[test]
    fn an_empty_filter_matches_everything() {
        let cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let filter = FaceFilter::from_args(&json!({})).unwrap();
        assert!(filter.is_empty());
        assert_eq!(filter.select(&cube).len(), cube.faces.len());
    }

    #[test]
    fn direction_selects_one_side_of_a_cube() {
        let cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        for direction in ["north", "south", "east", "west", "up", "down"] {
            let filter = FaceFilter::from_args(&json!({ "direction": direction })).unwrap();
            assert_eq!(filter.select(&cube).len(), 1, "{direction}");
        }
        let filter = FaceFilter::from_args(&json!({ "direction": "up", "invert": true })).unwrap();
        assert_eq!(filter.select(&cube).len(), 5);
    }

    #[test]
    fn material_matches_by_name_and_index() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let blue = cube.add_material([0, 0, 255, 255]);
        cube.faces[0].material = blue;
        let name = cube.materials[blue].name.clone();
        assert_eq!(FaceFilter::from_args(&json!({ "material": name })).unwrap().select(&cube), vec![0]);
        assert_eq!(FaceFilter::from_args(&json!({ "material": blue })).unwrap().select(&cube), vec![0]);
        // The default material owns the other five faces.
        assert_eq!(FaceFilter::from_args(&json!({ "material": "default" })).unwrap().select(&cube).len(), 5);
    }

    #[test]
    fn bounds_keep_faces_by_centroid() {
        let cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        // The top face's centroid is (0, 1, 0).
        let filter = FaceFilter::from_args(&json!({ "bounds": { "min": [-2, 0.5, -2], "max": [2, 2, 2] } })).unwrap();
        assert_eq!(filter.select(&cube), vec![4]);
        // Six numbers work too, in any order.
        let filter = FaceFilter::from_args(&json!({ "bounds": [2, 2, 2, -2, 0.5, -2] })).unwrap();
        assert_eq!(filter.select(&cube), vec![4]);
        assert!(FaceFilter::from_args(&json!({ "bounds": [1, 2] })).is_err());
    }

    #[test]
    fn uv_bounds_overlap_the_face_region() {
        let mut cube = uv_cube();
        cube.texcoords.extend([[2.0, 2.0], [3.0, 2.0], [3.0, 3.0], [2.0, 3.0]]);
        cube.faces[0].texcoords = Some(vec![4, 5, 6, 7]);
        let filter = FaceFilter::from_args(&json!({ "uv": [0.25, 0.25, 0.75, 0.75] })).unwrap();
        assert_eq!(filter.select(&cube).len(), 5);
        let filter = FaceFilter::from_args(&json!({ "uv": [2.5, 2.5, 1.5, 1.5] })).unwrap();
        assert_eq!(filter.select(&cube), vec![0]);
        // A face without UVs never matches a UV selector.
        cube.faces[0].texcoords = None;
        assert_eq!(FaceFilter::from_args(&json!({ "uv": [1.5, 1.5, 2.5, 2.5] })).unwrap().select(&cube), Vec::<usize>::new());
    }

    #[test]
    fn an_explicit_face_list_selects_exactly_those() {
        let cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let filter = FaceFilter::from_args(&json!({ "faces": [0, 2, 4] })).unwrap();
        assert_eq!(filter.select(&cube), vec![0, 2, 4]);
        assert!(FaceFilter::from_args(&json!({ "faces": "all" })).is_err());
    }

    #[test]
    fn selectors_combine_and_invert() {
        let mut cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let blue = cube.add_material([0, 0, 255, 255]);
        cube.faces[4].material = blue;
        let filter = FaceFilter::from_args(&json!({ "direction": "up", "material": blue })).unwrap();
        assert_eq!(filter.select(&cube), vec![4]);
        let filter = FaceFilter::from_args(&json!({ "direction": "up", "material": "default" })).unwrap();
        assert!(filter.select(&cube).is_empty());
        let filter = FaceFilter::from_args(&json!({ "faces": [1], "invert": true })).unwrap();
        assert_eq!(filter.select(&cube).len(), 5);
    }

    #[test]
    fn bad_directions_are_rejected() {
        assert!(FaceFilter::from_args(&json!({ "direction": "sideways" })).is_err());
    }

    #[test]
    fn out_of_range_faces_never_match_even_inverted() {
        let cube = mesh::cube(Vec3::splat(2.0), [255, 0, 0, 255]);
        let filter = FaceFilter::from_args(&json!({ "direction": "up", "invert": true })).unwrap();
        assert!(!filter.matches(&cube, 99));
        assert_eq!(filter.select(&cube).len(), 5);
        // An empty but inverted filter matches nothing.
        let inverted = FaceFilter::from_args(&json!({ "invert": true })).unwrap();
        assert!(inverted.is_empty());
        assert!(inverted.select(&cube).is_empty());
    }
}
