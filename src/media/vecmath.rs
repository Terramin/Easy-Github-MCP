//! Small vector and bounding-box math shared by the 3D code.

use std::ops::{Add, Div, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const fn new(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3 { x, y, z }
    }

    pub const fn splat(value: f64) -> Vec3 {
        Vec3::new(value, value, value)
    }

    pub fn from_json(value: &serde_json::Value, default: Vec3) -> Vec3 {
        match value {
            // A 2D point is a valid Vec3 too: z comes from a third item when present, or the
            // default (so [x, y] works for offsets, UVs and scales).
            serde_json::Value::Array(items) if items.len() >= 2 => Vec3::new(
                items[0].as_f64().unwrap_or(default.x),
                items[1].as_f64().unwrap_or(default.y),
                items.get(2).and_then(serde_json::Value::as_f64).unwrap_or(default.z),
            ),
            serde_json::Value::Number(number) => Vec3::splat(number.as_f64().unwrap_or(default.x)),
            _ => default,
        }
    }

    pub fn dot(self, other: Vec3) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn cross(self, other: Vec3) -> Vec3 {
        Vec3::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    pub fn normalized(self) -> Vec3 {
        let length = self.length();
        if length > 1e-12 {
            self / length
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        }
    }

    pub fn min(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x.min(other.x), self.y.min(other.y), self.z.min(other.z))
    }

    pub fn max(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x.max(other.x), self.y.max(other.y), self.z.max(other.z))
    }

    pub fn lerp(self, other: Vec3, t: f64) -> Vec3 {
        self + (other - self) * t
    }

    pub fn component_mul(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x * other.x, self.y * other.y, self.z * other.z)
    }

    pub fn axis(self, axis: usize) -> f64 {
        match axis {
            0 => self.x,
            1 => self.y,
            _ => self.z,
        }
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

impl Mul<f64> for Vec3 {
    type Output = Vec3;
    fn mul(self, factor: f64) -> Vec3 {
        Vec3::new(self.x * factor, self.y * factor, self.z * factor)
    }
}

impl Div<f64> for Vec3 {
    type Output = Vec3;
    fn div(self, divisor: f64) -> Vec3 {
        Vec3::new(self.x / divisor, self.y / divisor, self.z / divisor)
    }
}

impl Mul<Vec3> for Vec3 {
    type Output = Vec3;
    fn mul(self, other: Vec3) -> Vec3 {
        self.component_mul(other)
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        Vec3::new(-self.x, -self.y, -self.z)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub fn empty() -> Aabb {
        Aabb { min: Vec3::splat(f64::INFINITY), max: Vec3::splat(f64::NEG_INFINITY) }
    }

    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Aabb {
        let mut bounds = Aabb::empty();
        for point in points {
            bounds = bounds.expand(point);
        }
        bounds
    }

    pub fn expand(self, point: Vec3) -> Aabb {
        Aabb { min: self.min.min(point), max: self.max.max(point) }
    }

    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    pub fn size(self) -> Vec3 {
        self.max - self.min
    }

    pub fn is_empty(self) -> bool {
        self.min.x > self.max.x
    }
}

/// Rotate a point by Euler angles in degrees, applied X then Y then Z.
pub fn rotate_euler(point: Vec3, degrees: Vec3) -> Vec3 {
    let (sx, cx) = degrees.x.to_radians().sin_cos();
    let (sy, cy) = degrees.y.to_radians().sin_cos();
    let (sz, cz) = degrees.z.to_radians().sin_cos();
    // X
    let p = Vec3::new(point.x, point.y * cx - point.z * sx, point.y * sx + point.z * cx);
    // Y
    let p = Vec3::new(p.x * cy + p.z * sy, p.y, -p.x * sy + p.z * cy);
    // Z
    Vec3::new(p.x * cz - p.y * sz, p.x * sz + p.y * cz, p.z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn from_json_reads_two_and_three_element_arrays() {
        assert_eq!(Vec3::from_json(&json!([1.0, 2.0]), Vec3::splat(9.0)), Vec3::new(1.0, 2.0, 9.0));
        assert_eq!(Vec3::from_json(&json!([1.0, 2.0, 3.0]), Vec3::splat(9.0)), Vec3::new(1.0, 2.0, 3.0));
        // A missing or non-numeric third item falls back to the default z.
        assert_eq!(Vec3::from_json(&json!([1.0, 2.0, null]), Vec3::splat(9.0)), Vec3::new(1.0, 2.0, 9.0));
        assert_eq!(Vec3::from_json(&json!(4.0), Vec3::default()), Vec3::splat(4.0));
        assert_eq!(Vec3::from_json(&json!("nope"), Vec3::splat(5.0)), Vec3::splat(5.0));
    }
}
