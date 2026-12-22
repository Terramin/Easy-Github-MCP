//! Profile-based 3D shapes: polygon extrusion and lathe (revolve).

use crate::media::mesh::Mesh;
use crate::media::vecmath::Vec3;

fn signed_area(points: &[(f64, f64)]) -> f64 {
    let mut area = 0.0;
    for index in 0..points.len() {
        let (x0, y0) = points[index];
        let (x1, y1) = points[(index + 1) % points.len()];
        area += x0 * y1 - x1 * y0;
    }
    area * 0.5
}

fn orientation(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

fn point_in_triangle(p: (f64, f64), a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let d1 = orientation(a, b, p);
    let d2 = orientation(b, c, p);
    let d3 = orientation(c, a, p);
    let has_negative = d1 < -1e-12 || d2 < -1e-12 || d3 < -1e-12;
    let has_positive = d1 > 1e-12 || d2 > 1e-12 || d3 > 1e-12;
    !(has_negative && has_positive)
}

/// Ear-clipping triangulation of a simple polygon (concave is fine). Indices point into
/// `points`; the triangles are counter-clockwise.
pub fn triangulate_polygon(points: &[(f64, f64)]) -> Vec<[usize; 3]> {
    if points.len() < 3 {
        return Vec::new();
    }
    let mut indices: Vec<usize> = (0..points.len()).collect();
    if signed_area(points) < 0.0 {
        indices.reverse();
    }
    let mut triangles = Vec::new();
    let mut guard = 0;
    while indices.len() > 3 && guard < points.len() * points.len() {
        guard += 1;
        let mut clipped = false;
        for position in 0..indices.len() {
            let count = indices.len();
            let (a, b, c) = (
                indices[(position + count - 1) % count],
                indices[position],
                indices[(position + 1) % count],
            );
            if orientation(points[a], points[b], points[c]) <= 1e-12 {
                continue;
            }
            let contains = indices.iter().any(|index| {
                *index != a && *index != b && *index != c && point_in_triangle(points[*index], points[a], points[b], points[c])
            });
            if contains {
                continue;
            }
            triangles.push([a, b, c]);
            indices.remove(position);
            clipped = true;
            break;
        }
        if !clipped {
            break;
        }
    }
    if indices.len() == 3 {
        triangles.push([indices[0], indices[1], indices[2]]);
    } else if indices.len() > 3 {
        // Self-intersecting or degenerate input: fall back to a fan.
        for index in 1..indices.len() - 1 {
            triangles.push([indices[0], indices[index], indices[index + 1]]);
        }
    }
    triangles
}

/// Extrude a 2D profile (x, y) along z into a solid.
pub fn extrude_profile(points: &[(f64, f64)], depth: f64, center: bool, caps: bool, color: [u8; 4]) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    if points.len() < 3 {
        return mesh;
    }
    let depth = depth.abs().max(1e-9);
    let z0 = if center { -depth * 0.5 } else { 0.0 };
    let z1 = z0 + depth;
    let front: Vec<u32> = points.iter().map(|(x, y)| mesh.add_vertex(Vec3::new(*x, *y, z1))).collect();
    let back: Vec<u32> = points.iter().map(|(x, y)| mesh.add_vertex(Vec3::new(*x, *y, z0))).collect();
    if caps {
        for [a, b, c] in triangulate_polygon(points) {
            mesh.add_triangle(front[a], front[b], front[c], 0);
            mesh.add_triangle(back[c], back[b], back[a], 0);
        }
    }
    for index in 0..points.len() {
        let next = (index + 1) % points.len();
        mesh.add_quad(front[index], back[index], back[next], front[next], 0);
    }
    if mesh.volume() < 0.0 {
        mesh.flip_normals();
    }
    mesh
}

/// Revolve a profile of (radius, y) points around the Y axis, starting at `start_angle` degrees.
pub fn lathe_profile(profile: &[(f64, f64)], segments: usize, caps: bool, color: [u8; 4], start_angle: f64) -> Mesh {
    let mut mesh = Mesh::with_color(color);
    if profile.len() < 2 {
        return mesh;
    }
    let segments = segments.clamp(3, 512);
    let start = start_angle.to_radians();
    // A ring of one vertex means the profile touched the axis there (a pole).
    let mut rings: Vec<Vec<u32>> = Vec::new();
    for (radius, y) in profile {
        if radius.abs() < 1e-9 {
            rings.push(vec![mesh.add_vertex(Vec3::new(0.0, *y, 0.0))]);
        } else {
            let mut row = Vec::with_capacity(segments);
            for segment in 0..segments {
                let angle = start + 2.0 * std::f64::consts::PI * segment as f64 / segments as f64;
                row.push(mesh.add_vertex(Vec3::new(radius * angle.cos(), *y, radius * angle.sin())));
            }
            rings.push(row);
        }
    }
    for ring in 0..rings.len() - 1 {
        let lower = &rings[ring];
        let upper = &rings[ring + 1];
        for segment in 0..segments {
            let next = (segment + 1) % segments;
            match (lower.len(), upper.len()) {
                (1, 1) => {}
                (1, _) => {
                    mesh.add_triangle(lower[0], upper[segment], upper[next], 0);
                }
                (_, 1) => {
                    mesh.add_triangle(lower[next], lower[segment], upper[0], 0);
                }
                _ => {
                    mesh.add_quad(lower[segment], upper[segment], upper[next], lower[next], 0);
                }
            }
        }
    }
    if caps {
        for (ring, direction) in [(0usize, -1.0), (rings.len() - 1, 1.0)] {
            if rings[ring].len() > 1 {
                let y = profile[ring].1;
                let center = mesh.add_vertex(Vec3::new(0.0, y, 0.0));
                let row = rings[ring].clone();
                for segment in 0..segments {
                    let next = (segment + 1) % segments;
                    if direction < 0.0 {
                        mesh.add_triangle(center, row[segment], row[next], 0);
                    } else {
                        mesh.add_triangle(center, row[next], row[segment], 0);
                    }
                }
            }
        }
    }
    if mesh.volume() < 0.0 {
        mesh.flip_normals();
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concave_polygon_triangulates() {
        // An L shape.
        let points = [(0.0, 0.0), (2.0, 0.0), (2.0, 1.0), (1.0, 1.0), (1.0, 2.0), (0.0, 2.0)];
        let triangles = triangulate_polygon(&points);
        assert_eq!(triangles.len(), points.len() - 2);
    }

    #[test]
    fn extrusion_is_a_closed_solid() {
        let mesh = extrude_profile(&[(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 2.0)], 1.0, true, true, [255, 0, 0, 255]);
        assert!(mesh.is_watertight());
        assert!((mesh.volume() - 4.0).abs() < 1e-6);
    }

    #[test]
    fn lathe_of_a_cylinder_has_volume() {
        let mesh = lathe_profile(&[(0.0, -1.0), (1.0, -1.0), (1.0, 1.0), (0.0, 1.0)], 16, false, [0, 255, 0, 255], 0.0);
        assert!(mesh.volume() > 5.0);
    }
}
