//! A small software rasterizer for mesh previews.
//!
//! Perspective or orthographic camera, z-buffered triangles, flat or smooth shading, textures,
//! several diagnostic render modes, supersampled antialiasing, a soft contact shadow, a ground
//! grid and an axis gizmo. Everything is CPU-side and dependency-free beyond `image`.

use std::collections::HashMap;

use image::imageops::FilterType;
use image::{Rgba, RgbaImage};

use crate::media::mesh::Mesh;
use crate::media::vecmath::Vec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    /// Material colors and textures.
    Material,
    /// One color for the whole model.
    Solid,
    /// Neutral clay, good for judging shape.
    Clay,
    /// World-space normals as RGB.
    Normal,
    /// A UV checker, to see stretching.
    Uv,
    /// Near is bright, far is dark.
    Depth,
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub width: u32,
    pub height: u32,
    pub yaw: f64,
    pub pitch: f64,
    pub zoom: f64,
    pub orthographic: bool,
    pub fov: f64,
    pub background: [u8; 4],
    /// When set, the background is a vertical gradient from `background` to this.
    pub background2: Option<[u8; 4]>,
    pub wireframe: bool,
    pub smooth: bool,
    pub linear_texture: bool,
    /// 1 = off, 2-4 = render bigger and average down.
    pub supersample: u32,
    pub mode: RenderMode,
    pub solid_color: [u8; 4],
    /// A soft contact shadow under the model.
    pub shadow: bool,
    /// A ground grid, depth-tested against the model.
    pub grid: bool,
    /// A small XYZ gizmo in the corner.
    pub axes: bool,
    pub light: Vec3,
    /// A 4x4 affine transform applied to every position before the camera looks at the model -
    /// Minecraft display poses arrive this way. Row-major, translation in the last column.
    pub pose: Option<[[f64; 4]; 4]>,
}

impl Default for RenderOptions {
    fn default() -> RenderOptions {
        RenderOptions {
            width: 512,
            height: 512,
            yaw: 35.0,
            pitch: 25.0,
            zoom: 1.0,
            orthographic: false,
            fov: 45.0,
            background: [24, 24, 32, 255],
            background2: None,
            wireframe: false,
            smooth: true,
            linear_texture: false,
            supersample: 1,
            mode: RenderMode::Material,
            solid_color: [230, 128, 64, 255],
            shadow: false,
            grid: false,
            axes: false,
            light: Vec3::new(-0.4, 0.8, 0.55),
            pose: None,
        }
    }
}

/// Apply a row-major 4x4 affine matrix to a point: `p' = M * [p, 1]` (with the w divide kept
/// for the rare non-affine matrix).
pub fn transform_point(matrix: &[[f64; 4]; 4], point: Vec3) -> Vec3 {
    let x = matrix[0][0] * point.x + matrix[0][1] * point.y + matrix[0][2] * point.z + matrix[0][3];
    let y = matrix[1][0] * point.x + matrix[1][1] * point.y + matrix[1][2] * point.z + matrix[1][3];
    let z = matrix[2][0] * point.x + matrix[2][1] * point.y + matrix[2][2] * point.z + matrix[2][3];
    let w = matrix[3][0] * point.x + matrix[3][1] * point.y + matrix[3][2] * point.z + matrix[3][3];
    if (w - 1.0).abs() > 1e-12 && w.abs() > 1e-12 {
        Vec3::new(x / w, y / w, z / w)
    } else {
        Vec3::new(x, y, z)
    }
}

fn edge(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

fn lerp_color(a: [u8; 4], b: [u8; 4], t: f64) -> Rgba<u8> {
    let t = t.clamp(0.0, 1.0);
    let mut color = [0u8; 4];
    for channel in 0..4 {
        color[channel] = (a[channel] as f64 + (b[channel] as f64 - a[channel] as f64) * t).round() as u8;
    }
    Rgba(color)
}

fn background_canvas(width: u32, height: u32, top: [u8; 4], bottom: Option<[u8; 4]>) -> RgbaImage {
    match bottom {
        None => RgbaImage::from_pixel(width, height, Rgba(top)),
        Some(bottom) => {
            let mut image = RgbaImage::new(width, height);
            for y in 0..height {
                let color = lerp_color(top, bottom, y as f64 / height.max(2) as f64);
                for x in 0..width {
                    image.put_pixel(x, y, color);
                }
            }
            image
        }
    }
}

struct RasterContext {
    options: RenderOptions,
    light: Vec3,
    toward_eye: Vec3,
    near: f64,
    depth_range: (f64, f64),
}

pub fn render(mesh: &Mesh, options: &RenderOptions) -> RgbaImage {
    let mut supersample = options.supersample.clamp(1, 4);
    // Do not let a big canvas plus supersampling allocate gigabytes.
    while supersample > 1 && (options.width as u64) * (options.height as u64) * (supersample as u64) * (supersample as u64) > 8_000_000 {
        supersample -= 1;
    }
    let width = options.width.clamp(16, 4096) * supersample;
    let height = options.height.clamp(16, 4096) * supersample;
    // A pose moves the mesh itself, so normals, shadow and grid all agree with what is drawn.
    let source_bounds = mesh.bounds();
    let posed;
    let mesh = match &options.pose {
        Some(matrix) => {
            posed = {
                let mut copy = mesh.clone();
                for position in &mut copy.positions {
                    *position = transform_point(matrix, *position);
                }
                copy
            };
            &posed
        }
        None => mesh,
    };
    let bounds = mesh.bounds();
    let mut image = background_canvas(width, height, options.background, options.background2);
    if bounds.is_empty() {
        return downsample(image, options.width, options.height);
    }
    let (center, radius) = if options.pose.is_some() {
        // The camera stays on the model's own frame, so a pose's translation is visible, but
        // its radius grows to keep the posed model fully in view.
        let center = source_bounds.center();
        let mut radius: f64 = 0.0;
        for x in [bounds.min.x, bounds.max.x] {
            for y in [bounds.min.y, bounds.max.y] {
                for z in [bounds.min.z, bounds.max.z] {
                    radius = radius.max((Vec3::new(x, y, z) - center).length());
                }
            }
        }
        (center, radius.max(1e-6))
    } else {
        (bounds.center(), (bounds.size().length() * 0.5).max(1e-6))
    };
    let pitch = options.pitch.to_radians();
    let yaw = options.yaw.to_radians();
    let direction = Vec3::new(pitch.cos() * yaw.sin(), pitch.sin(), pitch.cos() * yaw.cos());
    let forward = -direction;
    let world_up = if pitch.abs() > 1.5 { Vec3::new(0.0, 0.0, -1.0) } else { Vec3::new(0.0, 1.0, 0.0) };
    let right = forward.cross(world_up).normalized();
    let up = right.cross(forward).normalized();
    let fov = options.fov.to_radians().clamp(10f64.to_radians(), 120f64.to_radians());
    let focal = 1.0 / (fov / 2.0).tan();
    let zoom = options.zoom.clamp(0.05, 20.0);
    let half_height = radius * 1.25 / zoom;
    let distance = radius / (fov / 2.0).sin() * 1.2 / zoom;
    let eye = center - forward * distance;
    let near = (radius * 0.01).max(1e-6);
    let aspect = width as f64 / height as f64;
    let view = |point: Vec3| -> Vec3 {
        let offset = point - eye;
        Vec3::new(offset.dot(right), offset.dot(up), offset.dot(forward))
    };
    let project = |point: Vec3| -> (f64, f64, f64) {
        let (ndc_x, ndc_y) = if options.orthographic {
            (point.x / (half_height * aspect), point.y / half_height)
        } else {
            (point.x * focal / (aspect * point.z), point.y * focal / point.z)
        };
        (
            (ndc_x * 0.5 + 0.5) * width as f64,
            (0.5 - ndc_y * 0.5) * height as f64,
            point.z,
        )
    };

    if options.shadow {
        draw_shadow(&mut image, bounds, &project);
    }

    let mut depth = vec![f64::INFINITY; (width * height) as usize];
    let normals = mesh.vertex_normals();
    let light = options.light.normalized();
    let toward_eye = -forward;
    let camera_distance = (center - eye).length();
    let context = RasterContext {
        options: options.clone(),
        light,
        toward_eye,
        near,
        depth_range: ((camera_distance - radius).max(near), camera_distance + radius),
    };
    let mut edges: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let mut textures: HashMap<usize, RgbaImage> = HashMap::new();
    for (index, material) in mesh.materials.iter().enumerate() {
        if let Some(path) = &material.texture {
            if let Ok(texture) = image::open(path) {
                textures.insert(index, texture.to_rgba8());
            }
        }
    }

    for triangle_view in mesh.triangle_views() {
        let material = triangle_view.material;
        let triangle = triangle_view.indices;
        let world = [
            mesh.positions[triangle[0] as usize],
            mesh.positions[triangle[1] as usize],
            mesh.positions[triangle[2] as usize],
        ];
        let normal = (world[1] - world[0]).cross(world[2] - world[0]).normalized();
        let shading_normals = if options.mode == RenderMode::Normal {
            // Diagnostics should show the actual face orientation, not a smoothed guess.
            [normal, normal, normal]
        } else if options.smooth {
            // Crease-aware smoothing: at a hard edge the averaged vertex normal points
            // diagonally, which would round off a cube. Fall back to the face normal there.
            let mut list = [normals[triangle[0] as usize], normals[triangle[1] as usize], normals[triangle[2] as usize]];
            for entry in &mut list {
                if entry.dot(normal) < 0.7 {
                    *entry = normal;
                }
            }
            list
        } else {
            [normal, normal, normal]
        };
        let viewed = [view(world[0]), view(world[1]), view(world[2])];
        // Clip against the near plane, then fan-triangulate.
        let clipped = clip_near(&viewed, near);
        if clipped.len() < 3 {
            continue;
        }
        let color = mesh.material_color(material);
        let texture = textures.get(&material);
        // After clipping the corner order no longer matches the original UVs, so only use
        // them when the triangle survived unchanged.
        let uvs = if clipped.len() == 3 { triangle_view.texcoords } else { [None; 3] };
        for index in 1..clipped.len() - 1 {
            let points = [clipped[0], clipped[index], clipped[index + 1]];
            let screen = [project(points[0]), project(points[1]), project(points[2])];
            if options.wireframe {
                for (a, b) in [(0, 1), (1, 2), (2, 0)] {
                    edges.push(((screen[a].0, screen[a].1), (screen[b].0, screen[b].1)));
                }
            }
            rasterize(&mut image, &mut depth, screen, shading_normals, uvs, texture, color, &context);
        }
    }
    if options.grid {
        draw_ground_grid(&mut image, &depth, bounds.min.y, center, radius, &project);
    }
    let mut image = downsample(image, options.width, options.height);
    if options.axes {
        draw_axes(&mut image, right, up);
    }
    if options.wireframe {
        for ((x0, y0), (x1, y1)) in edges {
            draw_edge(
                &mut image,
                x0 / supersample as f64,
                y0 / supersample as f64,
                x1 / supersample as f64,
                y1 / supersample as f64,
            );
        }
    }
    image
}

fn downsample(image: RgbaImage, width: u32, height: u32) -> RgbaImage {
    if image.width() == width && image.height() == height {
        return image;
    }
    image::imageops::resize(&image, width, height, FilterType::Triangle)
}

fn clip_near(points: &[Vec3; 3], near: f64) -> Vec<Vec3> {
    let mut output = Vec::with_capacity(4);
    let inside = |point: &Vec3| point.z >= near;
    for index in 0..3 {
        let current = points[index];
        let next = points[(index + 1) % 3];
        let current_inside = inside(&current);
        let next_inside = inside(&next);
        if current_inside {
            output.push(current);
        }
        if current_inside != next_inside {
            let t = (near - current.z) / (next.z - current.z);
            output.push(current.lerp(next, t));
        }
    }
    output
}

#[allow(clippy::too_many_arguments)]
fn rasterize(
    image: &mut RgbaImage,
    depth: &mut [f64],
    screen: [(f64, f64, f64); 3],
    normals: [Vec3; 3],
    uvs: [Option<[f64; 2]>; 3],
    texture: Option<&RgbaImage>,
    color: [u8; 4],
    context: &RasterContext,
) {
    let [p0, p1, p2] = screen;
    let area = edge((p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1));
    if area.abs() < 1e-9 {
        return;
    }
    let width = image.width() as i64;
    let height = image.height() as i64;
    let min_x = p0.0.min(p1.0).min(p2.0).floor().max(0.0) as i64;
    let max_x = p0.0.max(p1.0).max(p2.0).ceil().min(width as f64 - 1.0) as i64;
    let min_y = p0.1.min(p1.1).min(p2.1).floor().max(0.0) as i64;
    let max_y = p0.1.max(p1.1).max(p2.1).ceil().min(height as f64 - 1.0) as i64;
    if min_x > max_x || min_y > max_y {
        return;
    }
    let options = &context.options;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let point = (x as f64 + 0.5, y as f64 + 0.5);
            let w0 = edge((p1.0, p1.1), (p2.0, p2.1), point);
            let w1 = edge((p2.0, p2.1), (p0.0, p0.1), point);
            let w2 = edge((p0.0, p0.1), (p1.0, p1.1), point);
            let (b0, b1, b2) = if area > 0.0 {
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                (w0 / area, w1 / area, w2 / area)
            } else {
                if w0 > 0.0 || w1 > 0.0 || w2 > 0.0 {
                    continue;
                }
                (w0 / area, w1 / area, w2 / area)
            };
            let (z, inv) = if options.orthographic {
                (b0 * p0.2 + b1 * p1.2 + b2 * p2.2, 1.0)
            } else {
                let inv = b0 / p0.2 + b1 / p1.2 + b2 / p2.2;
                if inv.abs() < 1e-12 {
                    continue;
                }
                (1.0 / inv, inv)
            };
            if z <= context.near {
                continue;
            }
            let index = (y * width + x) as usize;
            if z >= depth[index] {
                continue;
            }
            let mut normal = (normals[0] * b0 + normals[1] * b1 + normals[2] * b2).normalized();
            if normal.length() < 1e-9 {
                normal = normals[0];
            }
            if normal.dot(context.toward_eye) < 0.0 {
                normal = -normal;
            }
            let uv = || -> Option<[f64; 2]> {
                let [Some(uv0), Some(uv1), Some(uv2)] = uvs else { return None };
                if options.orthographic {
                    Some([
                        b0 * uv0[0] + b1 * uv1[0] + b2 * uv2[0],
                        b0 * uv0[1] + b1 * uv1[1] + b2 * uv2[1],
                    ])
                } else {
                    Some([
                        (b0 * uv0[0] / p0.2 + b1 * uv1[0] / p1.2 + b2 * uv2[0] / p2.2) / inv,
                        (b0 * uv0[1] / p0.2 + b1 * uv1[1] / p1.2 + b2 * uv2[1] / p2.2) / inv,
                    ])
                }
            };
            let base = match options.mode {
                RenderMode::Material => match (texture, uv()) {
                    (Some(texture), Some(uv)) => {
                        let texel = sample_texture(texture, uv, options.linear_texture);
                        [
                            (texel[0] as u32 * color[0] as u32 / 255) as u8,
                            (texel[1] as u32 * color[1] as u32 / 255) as u8,
                            (texel[2] as u32 * color[2] as u32 / 255) as u8,
                            (texel[3] as u32 * color[3] as u32 / 255) as u8,
                        ]
                    }
                    _ => color,
                },
                RenderMode::Solid => options.solid_color,
                RenderMode::Clay => [205, 200, 192, 255],
                RenderMode::Normal => [
                    ((normal.x * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8,
                    ((normal.y * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8,
                    ((normal.z * 0.5 + 0.5) * 255.0).clamp(0.0, 255.0) as u8,
                    255,
                ],
                RenderMode::Uv => match uv() {
                    Some(uv) => {
                        let checker = (((uv[0] * 8.0).floor() + (uv[1] * 8.0).floor()) as i64).rem_euclid(2);
                        if checker == 0 {
                            [235, 235, 235, 255]
                        } else {
                            [70, 120, 200, 255]
                        }
                    }
                    None => [255, 0, 255, 255],
                },
                RenderMode::Depth => {
                    let (start, end) = context.depth_range;
                    let t = ((z - start) / (end - start).max(1e-9)).clamp(0.0, 1.0);
                    let value = ((1.0 - t) * 255.0) as u8;
                    [value, value, value, 255]
                }
            };
            let source_alpha = base[3] as f64 / 255.0;
            if source_alpha <= 0.0 {
                // A fully transparent texel is a hole: it must neither paint the pixel nor
                // hide whatever is behind it.
                continue;
            }
            // Only an opaque surface occludes; a translucent one blends with what was drawn
            // before it instead of writing a depth that would hide the geometry behind.
            if source_alpha >= 1.0 {
                depth[index] = z;
            }
            let shaded = if matches!(options.mode, RenderMode::Material | RenderMode::Solid | RenderMode::Clay) {
                let diffuse = normal.dot(context.light).max(0.0);
                let rim = (1.0 - normal.dot(context.toward_eye).abs()).clamp(0.0, 1.0).powf(2.0) * 0.18;
                let brightness = (0.4 + 0.66 * diffuse + rim).clamp(0.18, 1.35);
                [
                    (base[0] as f64 * brightness).clamp(0.0, 255.0) as u8,
                    (base[1] as f64 * brightness).clamp(0.0, 255.0) as u8,
                    (base[2] as f64 * brightness).clamp(0.0, 255.0) as u8,
                ]
            } else {
                [base[0], base[1], base[2]]
            };
            let pixel = image.get_pixel_mut(x as u32, y as u32);
            let background = *pixel;
            let out_alpha = source_alpha + (background[3] as f64 / 255.0) * (1.0 - source_alpha);
            if out_alpha <= 0.0 {
                continue;
            }
            let mut result = [0u8; 4];
            for channel in 0..3 {
                result[channel] = ((shaded[channel] as f64 * source_alpha
                    + background[channel] as f64 * (background[3] as f64 / 255.0) * (1.0 - source_alpha))
                    / out_alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            result[3] = (out_alpha * 255.0).round() as u8;
            *pixel = Rgba(result);
        }
    }
}

fn sample_texture(image: &RgbaImage, uv: [f64; 2], linear: bool) -> Rgba<u8> {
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

fn draw_shadow(image: &mut RgbaImage, bounds: crate::media::vecmath::Aabb, project: &impl Fn(Vec3) -> (f64, f64, f64)) {
    let y = bounds.min.y;
    let corners = [
        Vec3::new(bounds.min.x, y, bounds.min.z),
        Vec3::new(bounds.max.x, y, bounds.min.z),
        Vec3::new(bounds.max.x, y, bounds.max.z),
        Vec3::new(bounds.min.x, y, bounds.max.z),
    ];
    let mut screen = Vec::with_capacity(4);
    for corner in corners {
        let projected = project(corner);
        if projected.2 <= 1e-6 {
            return;
        }
        screen.push(projected);
    }
    let left = screen.iter().map(|point| point.0).fold(f64::INFINITY, f64::min);
    let right = screen.iter().map(|point| point.0).fold(f64::NEG_INFINITY, f64::max);
    let top = screen.iter().map(|point| point.1).fold(f64::INFINITY, f64::min);
    let bottom = screen.iter().map(|point| point.1).fold(f64::NEG_INFINITY, f64::max);
    if !(left.is_finite() && right.is_finite() && top.is_finite() && bottom.is_finite()) {
        return;
    }
    let center_x = (left + right) / 2.0;
    let center_y = (top + bottom) / 2.0;
    let radius_x = ((right - left) / 2.0 * 0.85).max(6.0);
    let radius_y = ((bottom - top) / 2.0 * 0.5).max(4.0);
    // A projected corner can be far outside the canvas (or enormous at a grazing
    // angle): the loop itself is clamped, so only pixels that exist are visited.
    let min_x = left.max(0.0).floor() as i64;
    let max_x = right.min(image.width() as f64 - 1.0).ceil() as i64;
    let min_y = top.max(0.0).floor() as i64;
    let max_y = bottom.min(image.height() as f64 - 1.0).ceil() as i64;
    if min_x > max_x || min_y > max_y {
        return;
    }
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dx = (x as f64 - center_x) / radius_x;
            let dy = (y as f64 - center_y) / radius_y;
            let distance = dx * dx + dy * dy;
            if distance > 1.0 {
                continue;
            }
            let alpha = (1.0 - distance).powf(1.5) * 0.45;
            let pixel = image.get_pixel_mut(x as u32, y as u32);
            let background_alpha = pixel[3] as f64 / 255.0;
            let out_alpha = alpha + background_alpha * (1.0 - alpha);
            if out_alpha <= 0.0 {
                continue;
            }
            for channel in 0..3 {
                pixel[channel] = ((pixel[channel] as f64 * background_alpha * (1.0 - alpha)) / out_alpha).round() as u8;
            }
            pixel[3] = (out_alpha * 255.0).round() as u8;
        }
    }
}

fn draw_ground_grid(
    image: &mut RgbaImage,
    depth: &[f64],
    ground_y: f64,
    center: Vec3,
    radius: f64,
    project: &impl Fn(Vec3) -> (f64, f64, f64),
) {
    let extent = radius * 4.0;
    let step = (extent / 8.0).max(1e-6);
    let color = Rgba([130, 150, 190, 70]);
    let axis_color = Rgba([170, 190, 230, 110]);
    let mut offset = -extent;
    while offset <= extent + 1e-9 {
        let along_x = (Vec3::new(center.x - extent, ground_y, center.z + offset), Vec3::new(center.x + extent, ground_y, center.z + offset));
        let along_z = (Vec3::new(center.x + offset, ground_y, center.z - extent), Vec3::new(center.x + offset, ground_y, center.z + extent));
        let is_axis = offset.abs() < step * 0.25;
        draw_ground_line(image, depth, along_x.0, along_x.1, project, if is_axis { axis_color } else { color });
        draw_ground_line(image, depth, along_z.0, along_z.1, project, if is_axis { axis_color } else { color });
        offset += step;
    }
}

fn draw_ground_line(
    image: &mut RgbaImage,
    depth: &[f64],
    start: Vec3,
    end: Vec3,
    project: &impl Fn(Vec3) -> (f64, f64, f64),
    color: Rgba<u8>,
) {
    const STEPS: usize = 96;
    let mut previous: Option<(f64, f64, f64)> = None;
    for step in 0..=STEPS {
        let point = start.lerp(end, step as f64 / STEPS as f64);
        let projected = project(point);
        if projected.2 <= 1e-6 {
            previous = None;
            continue;
        }
        if let Some(previous) = previous {
            draw_depth_segment(image, depth, previous, projected, color);
        }
        previous = Some(projected);
    }
}

fn draw_depth_segment(image: &mut RgbaImage, depth: &[f64], a: (f64, f64, f64), b: (f64, f64, f64), color: Rgba<u8>) {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as usize;
    for step in 0..=steps {
        let t = step as f64 / steps as f64;
        let x = a.0 + dx * t;
        let y = a.1 + dy * t;
        let z = a.2 + (b.2 - a.2) * t;
        if x < 0.0 || y < 0.0 || x >= image.width() as f64 || y >= image.height() as f64 {
            continue;
        }
        let index = y as usize * image.width() as usize + x as usize;
        if z >= depth.get(index).copied().unwrap_or(f64::INFINITY) {
            continue;
        }
        let pixel = image.get_pixel_mut(x as u32, y as u32);
        let alpha = color[3] as f64 / 255.0;
        for channel in 0..3 {
            pixel[channel] = (pixel[channel] as f64 * (1.0 - alpha) + color[channel] as f64 * alpha).round() as u8;
        }
        pixel[3] = pixel[3].max(color[3]);
    }
}

fn draw_axes(image: &mut RgbaImage, right: Vec3, up: Vec3) {
    let origin = (36.0, image.height() as f64 - 36.0);
    let length = 26.0;
    for (axis, color, label) in [
        (Vec3::new(1.0, 0.0, 0.0), Rgba([255, 90, 90, 255]), "X"),
        (Vec3::new(0.0, 1.0, 0.0), Rgba([110, 255, 130, 255]), "Y"),
        (Vec3::new(0.0, 0.0, 1.0), Rgba([100, 150, 255, 255]), "Z"),
    ] {
        let end = (origin.0 + axis.dot(right) * length, origin.1 - axis.dot(up) * length);
        crate::media::image_tools::draw_line(
            image,
            origin.0 as i64,
            origin.1 as i64,
            end.0 as i64,
            end.1 as i64,
            color,
            2.0,
            1.0,
        );
        crate::media::image_tools::draw_text_block(image, label, end.0 as i64 + 2, end.1 as i64 - 4, 1, color, 1.0, 0, "left");
    }
}

fn draw_edge(image: &mut RgbaImage, x0: f64, y0: f64, x1: f64, y1: f64) {
    let (mut x0, mut y0, x1, y1) = (x0.round() as i64, y0.round() as i64, x1.round() as i64, y1.round() as i64);
    let dx = (x1 - x0).abs();
    let step_x = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let step_y = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;
    loop {
        if x0 >= 0 && y0 >= 0 && x0 < image.width() as i64 && y0 < image.height() as i64 {
            let pixel = image.get_pixel_mut(x0 as u32, y0 as u32);
            *pixel = Rgba([
                (pixel[0] as u32 + 20).min(255) as u8,
                (pixel[1] as u32 + 20).min(255) as u8,
                (pixel[2] as u32 + 20).min(255) as u8,
                pixel[3],
            ]);
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let doubled = 2 * error;
        if doubled >= dy {
            error += dy;
            x0 += step_x;
        }
        if doubled <= dx {
            error += dx;
            y0 += step_y;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_cube() {
        let cube = crate::media::mesh::cube(Vec3::splat(1.0), [255, 80, 40, 255]);
        let image = render(&cube, &RenderOptions { width: 64, height: 64, ..RenderOptions::default() });
        let lit = image.pixels().filter(|pixel| pixel[0] > 60).count();
        assert!(lit > 100, "only {lit} lit pixels");
    }

    #[test]
    fn diagnostic_modes_draw_something() {
        let sphere = crate::media::mesh::uv_sphere(1.0, 16, 8, [200, 200, 200, 255]);
        for mode in [RenderMode::Normal, RenderMode::Uv, RenderMode::Depth, RenderMode::Clay, RenderMode::Solid] {
            let options = RenderOptions { width: 48, height: 48, mode, supersample: 2, shadow: true, grid: true, axes: true, ..RenderOptions::default() };
            let image = render(&sphere, &options);
            assert_eq!(image.dimensions(), (48, 48));
            assert!(image.pixels().any(|pixel| pixel[3] > 0));
        }
    }

    #[test]
    fn a_transparent_texel_blends_with_the_background() {
        let texture_path = std::env::temp_dir().join(format!("easy_mcp_render_alpha_{}.png", std::process::id()));
        let texture = RgbaImage::from_pixel(4, 4, Rgba([255, 0, 255, 0]));
        crate::media::image_tools::save_image(&texture, &texture_path).unwrap();
        let mut mesh = Mesh::new();
        mesh.materials[0].color = [255, 0, 0, 255];
        let texture_name = texture_path.to_string_lossy().to_string();
        let glass = mesh.add_material_named("glass", [255, 255, 255, 255], Some(texture_name.as_str()));
        let add_quad = |mesh: &mut Mesh, z: f64, textured: bool| {
            let start = mesh.positions.len() as u32;
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                mesh.add_vertex(Vec3::new(x, y, z));
            }
            if textured {
                let uv = mesh.texcoords.len() as u32;
                for corner in [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] {
                    mesh.texcoords.push(corner);
                }
                mesh.add_face_uv(vec![start, start + 1, start + 2, start + 3], vec![uv, uv + 1, uv + 2, uv + 3], glass);
            } else {
                mesh.add_face(vec![start, start + 1, start + 2, start + 3], 0);
            }
        };
        let options = RenderOptions {
            width: 32,
            height: 32,
            yaw: 0.0,
            pitch: 0.0,
            orthographic: true,
            smooth: false,
            background: [0, 0, 255, 255],
            ..RenderOptions::default()
        };
        // Alone, the empty texel leaves the background untouched...
        let mut alone = mesh.clone();
        add_quad(&mut alone, 0.5, true);
        let image = render(&alone, &options);
        assert_eq!(*image.get_pixel(16, 16), Rgba([0, 0, 255, 255]), "a transparent texel must blend with the background");
        // ...and in front of a red quad it must not hide it, or it was treated as opaque.
        add_quad(&mut mesh, 0.5, true);
        add_quad(&mut mesh, -0.5, false);
        let image = render(&mesh, &options);
        // What the red quad alone looks like (the shading is not this test's subject).
        let mut behind = Mesh::new();
        behind.materials[0].color = [255, 0, 0, 255];
        add_quad(&mut behind, -0.5, false);
        let expected = *render(&behind, &options).get_pixel(16, 16);
        assert_eq!(*image.get_pixel(16, 16), expected, "the red quad behind the empty texture must show unchanged");
        let _ = std::fs::remove_file(texture_path);
    }

    #[test]
    fn a_pose_moves_the_model() {
        let cube = crate::media::mesh::cube(Vec3::new(2.0, 1.0, 0.5), [255, 80, 40, 255]);
        let plain = render(&cube, &RenderOptions { width: 48, height: 48, ..RenderOptions::default() });
        // Quarter turn around Z: the wide cube stands up.
        let pose = [[0.0, -1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let posed = render(&cube, &RenderOptions { width: 48, height: 48, pose: Some(pose), ..RenderOptions::default() });
        assert!(plain.pixels().any(|pixel| pixel[0] > 60));
        assert!(posed.pixels().any(|pixel| pixel[0] > 60));
        assert_ne!(plain.as_raw(), posed.as_raw());
        // A translation is visible rather than cancelling against the camera.
        let shift = [[1.0, 0.0, 0.0, 0.5], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let shifted = render(&cube, &RenderOptions { width: 48, height: 48, pose: Some(shift), ..RenderOptions::default() });
        assert_ne!(plain.as_raw(), shifted.as_raw());
        assert_eq!(transform_point(&pose, Vec3::new(1.0, 0.0, 3.0)), Vec3::new(0.0, 1.0, 3.0));
    }
}
