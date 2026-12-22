//! Image tools: raster canvases, drawing primitives, pixel art, palettes and file formats.
//!
//! Everything is an RGBA8 image. Pixel-art tools simply treat that image as a grid of hard
//! pixels (no antialiasing unless a filter asks for it), which is what makes nearest-neighbour
//! scaling, palette mapping and outlines behave the way a sprite artist expects.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use font8x8::{UnicodeFonts, BASIC_FONTS};
use image::codecs::gif::{GifEncoder, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{Delay, DynamicImage, ExtendedColorType, Frame, ImageEncoder, ImageFormat, Rgba, RgbaImage};
use serde_json::{json, Value};

use crate::media::mask::Mask;
use crate::media::paths;
use crate::providers::ToolOutput;

// ---------------------------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------------------------

pub fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).ok_or_else(|| format!("missing '{key}'"))
}

pub fn optional_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

pub fn required_f64(args: &Value, key: &str) -> Result<f64, String> {
    args.get(key).and_then(Value::as_f64).ok_or_else(|| format!("missing number '{key}'"))
}

pub fn optional_f64(args: &Value, key: &str, default: f64) -> f64 {
    args.get(key).and_then(Value::as_f64).unwrap_or(default)
}

pub fn optional_i64(args: &Value, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}

pub fn required_i64(args: &Value, key: &str) -> Result<i64, String> {
    args.get(key).and_then(Value::as_i64).ok_or_else(|| format!("missing integer '{key}'"))
}

pub fn optional_u32(args: &Value, key: &str, default: u32) -> u32 {
    args.get(key).and_then(Value::as_u64).map(|value| value.min(u32::MAX as u64) as u32).unwrap_or(default)
}

pub fn required_u32(args: &Value, key: &str) -> Result<u32, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|value| value.min(u32::MAX as u64) as u32)
        .ok_or_else(|| format!("missing integer '{key}'"))
}

pub fn optional_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub fn optional_color(args: &Value, key: &str, default: Rgba<u8>) -> Result<Rgba<u8>, String> {
    match args.get(key) {
        Some(value) if !value.is_null() => parse_color(value),
        _ => Ok(default),
    }
}

pub fn required_color(args: &Value, key: &str) -> Result<Rgba<u8>, String> {
    args.get(key).map(parse_color).transpose()?.ok_or_else(|| format!("missing color '{key}'"))
}

/// One of `allowed`, or an error naming the choices: an unknown enum value must not quietly
/// fall back to the first variant.
fn one_of<'a>(what: &str, value: &'a str, allowed: &[&str]) -> Result<&'a str, String> {
    if allowed.contains(&value) {
        Ok(value)
    } else {
        Err(format!("unknown {what} '{value}' ({})", allowed.join(", ")))
    }
}

// ---------------------------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------------------------

pub fn parse_color(value: &Value) -> Result<Rgba<u8>, String> {
    match value {
        Value::String(text) => parse_color_str(text),
        Value::Array(items) => {
            let channel = |index: usize, default: u8| {
                items
                    .get(index)
                    .and_then(Value::as_f64)
                    .map(|value| value.clamp(0.0, 255.0).round() as u8)
                    .unwrap_or(default)
            };
            if items.len() >= 3 {
                Ok(Rgba([channel(0, 0), channel(1, 0), channel(2, 0), channel(3, 255)]))
            } else {
                Err("a color array needs at least [r, g, b]".into())
            }
        }
        Value::Object(map) => {
            if let Some(hex) = map.get("hex").and_then(Value::as_str) {
                return parse_color_str(hex);
            }
            let channel = |key: &str, default: u8| {
                map.get(key)
                    .and_then(Value::as_f64)
                    .map(|value| value.clamp(0.0, 255.0).round() as u8)
                    .unwrap_or(default)
            };
            if map.contains_key("r") && map.contains_key("g") && map.contains_key("b") {
                Ok(Rgba([channel("r", 0), channel("g", 0), channel("b", 0), channel("a", 255)]))
            } else {
                Err("a color object needs {r, g, b, a} or {\"hex\": \"#rrggbb\"}".into())
            }
        }
        _ => Err("color must be a string like \"#ff8800\", an array [r,g,b,a] or an object {r,g,b,a}".into()),
    }
}

pub fn parse_color_str(text: &str) -> Result<Rgba<u8>, String> {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    let named = match lower.as_str() {
        "transparent" | "none" => Some([0, 0, 0, 0]),
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([255, 0, 0, 255]),
        "green" => Some([0, 128, 0, 255]),
        "lime" => Some([0, 255, 0, 255]),
        "blue" => Some([0, 0, 255, 255]),
        "yellow" => Some([255, 255, 0, 255]),
        "cyan" | "aqua" => Some([0, 255, 255, 255]),
        "magenta" | "fuchsia" => Some([255, 0, 255, 255]),
        "gray" | "grey" => Some([128, 128, 128, 255]),
        "silver" => Some([192, 192, 192, 255]),
        "orange" => Some([255, 165, 0, 255]),
        "purple" => Some([128, 0, 128, 255]),
        "pink" => Some([255, 192, 203, 255]),
        "brown" => Some([165, 42, 42, 255]),
        "navy" => Some([0, 0, 128, 255]),
        "teal" => Some([0, 128, 128, 255]),
        "olive" => Some([128, 128, 0, 255]),
        "maroon" => Some([128, 0, 0, 255]),
        "gold" => Some([255, 215, 0, 255]),
        _ => None,
    };
    if let Some(color) = named {
        return Ok(Rgba(color));
    }
    if let Some(hex) = trimmed.strip_prefix('#') {
        let hex = hex.trim();
        let digits: Vec<u8> = hex
            .chars()
            .map(|character| character.to_digit(16).map(|digit| digit as u8).ok_or_else(|| format!("bad hex digit '{character}' in {text}")))
            .collect::<Result<_, _>>()?;
        return match digits.len() {
            3 => Ok(Rgba([digits[0] * 17, digits[1] * 17, digits[2] * 17, 255])),
            4 => Ok(Rgba([digits[0] * 17, digits[1] * 17, digits[2] * 17, digits[3] * 17])),
            6 => Ok(Rgba([digits[0] * 16 + digits[1], digits[2] * 16 + digits[3], digits[4] * 16 + digits[5], 255])),
            8 => Ok(Rgba([
                digits[0] * 16 + digits[1],
                digits[2] * 16 + digits[3],
                digits[4] * 16 + digits[5],
                digits[6] * 16 + digits[7],
            ])),
            _ => Err(format!("hex colors are #rgb, #rgba, #rrggbb or #rrggbbaa, not {text}")),
        };
    }
    if lower.starts_with("rgb") {
        if let (Some(open), Some(close)) = (trimmed.find('('), trimmed.rfind(')')) {
            let parts: Vec<f64> = trimmed[open + 1..close]
                .split([',', '/', ' '])
                .filter(|part| !part.trim().is_empty())
                .filter_map(|part| part.trim().parse::<f64>().ok())
                .collect();
            if parts.len() >= 3 {
                if parts.iter().any(|part| !part.is_finite()) {
                    return Err(format!("rgb() channels must be finite numbers, not {text}"));
                }
                // rgba() alpha may be 0..1 or 0..255; the scale is picked by the value itself.
                let alpha = if parts.len() >= 4 {
                    if parts[3] <= 1.0 {
                        parts[3] * 255.0
                    } else {
                        parts[3]
                    }
                } else {
                    255.0
                };
                // Round, not truncate: 0.9 is closer to 1 than to 0.
                let channel = |value: f64| value.clamp(0.0, 255.0).round() as u8;
                return Ok(Rgba([
                    channel(parts[0]),
                    channel(parts[1]),
                    channel(parts[2]),
                    channel(alpha),
                ]));
            }
        }
    }
    Err(format!("unknown color '{text}' - use a hex value like #ff8800"))
}

pub fn color_to_hex(color: Rgba<u8>) -> String {
    if color[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", color[0], color[1], color[2], color[3])
    }
}

// ---------------------------------------------------------------------------------------------
// Named palettes
// ---------------------------------------------------------------------------------------------

const PICO8: &[[u8; 4]] = &[
    [0, 0, 0, 255],
    [29, 43, 83, 255],
    [126, 37, 83, 255],
    [0, 135, 81, 255],
    [171, 82, 54, 255],
    [95, 87, 79, 255],
    [194, 195, 199, 255],
    [255, 241, 232, 255],
    [255, 0, 77, 255],
    [255, 163, 0, 255],
    [255, 236, 39, 255],
    [0, 228, 54, 255],
    [41, 173, 255, 255],
    [131, 118, 156, 255],
    [255, 119, 168, 255],
    [255, 204, 170, 255],
];

const GAMEBOY: &[[u8; 4]] = &[[15, 56, 15, 255], [48, 98, 48, 255], [139, 172, 15, 255], [155, 188, 15, 255]];

const SWEETIE16: &[[u8; 4]] = &[
    [26, 28, 44, 255],
    [93, 39, 93, 255],
    [177, 62, 83, 255],
    [239, 125, 87, 255],
    [255, 205, 117, 255],
    [167, 240, 112, 255],
    [56, 183, 100, 255],
    [37, 113, 121, 255],
    [41, 54, 111, 255],
    [59, 93, 201, 255],
    [65, 166, 246, 255],
    [115, 239, 247, 255],
    [244, 244, 244, 255],
    [148, 176, 194, 255],
    [86, 108, 134, 255],
    [51, 60, 87, 255],
];

const DAWNBRINGER16: &[[u8; 4]] = &[
    [20, 12, 28, 255],
    [68, 36, 52, 255],
    [48, 52, 109, 255],
    [78, 74, 78, 255],
    [133, 76, 48, 255],
    [52, 101, 36, 255],
    [208, 70, 72, 255],
    [117, 113, 97, 255],
    [89, 125, 206, 255],
    [210, 125, 44, 255],
    [133, 149, 161, 255],
    [109, 170, 44, 255],
    [210, 170, 153, 255],
    [109, 194, 202, 255],
    [218, 212, 94, 255],
    [222, 238, 214, 255],
];

const CGA16: &[[u8; 4]] = &[
    [0, 0, 0, 255],
    [0, 0, 170, 255],
    [0, 170, 0, 255],
    [0, 170, 170, 255],
    [170, 0, 0, 255],
    [170, 0, 170, 255],
    [170, 85, 0, 255],
    [170, 170, 170, 255],
    [85, 85, 85, 255],
    [85, 85, 255, 255],
    [85, 255, 85, 255],
    [85, 255, 255, 255],
    [255, 85, 85, 255],
    [255, 85, 255, 255],
    [255, 255, 85, 255],
    [255, 255, 255, 255],
];

const GRAYSCALE8: &[[u8; 4]] = &[
    [0, 0, 0, 255],
    [36, 36, 36, 255],
    [73, 73, 73, 255],
    [109, 109, 109, 255],
    [146, 146, 146, 255],
    [182, 182, 182, 255],
    [219, 219, 219, 255],
    [255, 255, 255, 255],
];

const BW: &[[u8; 4]] = &[[0, 0, 0, 255], [255, 255, 255, 255]];

pub fn named_palette(name: &str) -> Option<Vec<Rgba<u8>>> {
    let colors: &[[u8; 4]] = match name.trim().to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
        "pico8" | "pico" => PICO8,
        "gameboy" | "gb" | "dmg" => GAMEBOY,
        "sweetie16" | "sweetie" => SWEETIE16,
        "dawnbringer16" | "db16" | "dawnbringer" => DAWNBRINGER16,
        "cga" | "cga16" => CGA16,
        "grayscale" | "greyscale" | "gray" | "grey" => GRAYSCALE8,
        "bw" | "blackandwhite" | "1bit" => BW,
        _ => return None,
    };
    Some(colors.iter().map(|color| Rgba(*color)).collect())
}

pub fn palette_names() -> Vec<&'static str> {
    vec!["pico8", "gameboy", "sweetie16", "dawnbringer16", "cga", "grayscale", "bw"]
}

fn parse_palette(value: &Value) -> Result<Vec<Rgba<u8>>, String> {
    match value {
        Value::String(name) => named_palette(name).ok_or_else(|| {
            format!("unknown palette '{name}' - built-in palettes are {}", palette_names().join(", "))
        }),
        Value::Array(items) => items.iter().map(parse_color).collect(),
        _ => Err("palette must be a name like \"pico8\" or an array of colors".into()),
    }
}

// ---------------------------------------------------------------------------------------------
// File IO
// ---------------------------------------------------------------------------------------------

pub fn load_image(input: &str) -> Result<(PathBuf, RgbaImage), String> {
    let path = paths::resolve(input)?;
    let image = image::open(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?
        .to_rgba8();
    Ok((path, image))
}

pub fn output_path(args: &Value, input: &Path) -> Result<PathBuf, String> {
    match optional_str(args, "output") {
        Some(output) => paths::resolve(output),
        None => Ok(input.to_path_buf()),
    }
}

pub fn save_image(image: &RgbaImage, path: &Path) -> Result<(), String> {
    // Keep the previous version of the file so it can be restored later; a failed backup
    // must not fail the save.
    let _ = crate::media::history::snapshot(path).ok();
    paths::ensure_parent(path)?;
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    if extension == "ico" {
        if image.width() > 256 || image.height() > 256 {
            return Err("an .ico holds at most 256x256 - use draw_icon to build a multi-size icon".into());
        }
        let png = encode_png(image)?;
        return write_ico(&[(image.width(), image.height(), png)], path);
    }
    let result = match extension.as_str() {
        "png" => image.save_with_format(path, ImageFormat::Png),
        "jpg" | "jpeg" => {
            let rgb = DynamicImage::ImageRgba8(image.clone()).to_rgb8();
            rgb.save_with_format(path, ImageFormat::Jpeg)
        }
        "gif" => {
            let file = std::fs::File::create(path).map_err(|error| format!("could not create {}: {error}", path.display()))?;
            let mut encoder = GifEncoder::new(file);
            let _ = encoder.set_repeat(Repeat::Infinite);
            encoder
                .encode_frame(Frame::from_parts(image.clone(), 0, 0, Delay::from_numer_denom_ms(100, 1)))
                .map_err(|error| image::ImageError::IoError(std::io::Error::other(error.to_string())))
        }
        "bmp" => image.save_with_format(path, ImageFormat::Bmp),
        "tif" | "tiff" => image.save_with_format(path, ImageFormat::Tiff),
        "webp" => image.save_with_format(path, ImageFormat::WebP),
        other => return Err(format!("unsupported image extension '.{other}' (png, jpg, gif, bmp, ico, tif, webp)")),
    };
    result.map_err(|error| format!("could not write {}: {error}", path.display()))
}

pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(image.as_raw(), image.width(), image.height(), ExtendedColorType::Rgba8)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// A Windows .ico: a directory of PNG-compressed entries (one per size).
fn write_ico(entries: &[(u32, u32, Vec<u8>)], path: &Path) -> Result<(), String> {
    if entries.is_empty() {
        return Err("an .ico needs at least one entry".into());
    }
    // The directory stores the count in a u16 and one byte per side.
    if entries.len() > u16::MAX as usize {
        return Err(format!("{} icon entries - an .ico holds at most {}", entries.len(), u16::MAX));
    }
    if let Some((width, height, _)) = entries.iter().find(|(width, height, _)| *width == 0 || *height == 0 || *width > 256 || *height > 256) {
        return Err(format!("icon entry {width}x{height} is outside 1..256"));
    }
    ico_output(path)?;
    let mut header = Vec::with_capacity(6 + entries.len() * 16);
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut offset = 6 + entries.len() * 16;
    let mut data = Vec::new();
    for (width, height, png) in entries {
        header.push(if *width >= 256 { 0 } else { *width as u8 });
        header.push(if *height >= 256 { 0 } else { *height as u8 });
        header.push(0); // palette count
        header.push(0); // reserved
        header.extend_from_slice(&1u16.to_le_bytes()); // planes
        header.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        header.extend_from_slice(&(png.len() as u32).to_le_bytes());
        header.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += png.len();
        data.extend_from_slice(png);
    }
    header.extend_from_slice(&data);
    paths::ensure_parent(path)?;
    std::fs::write(path, header).map_err(|error| format!("could not write {}: {error}", path.display()))
}

// ---------------------------------------------------------------------------------------------
// Blending and primitives
// ---------------------------------------------------------------------------------------------

fn blend_pixel(image: &mut RgbaImage, x: i64, y: i64, color: Rgba<u8>, opacity: f32) {
    if x < 0 || y < 0 || x >= image.width() as i64 || y >= image.height() as i64 {
        return;
    }
    let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
    let source_alpha = (color[3] as f32 / 255.0) * opacity;
    if source_alpha <= 0.0 {
        return;
    }
    let pixel = image.get_pixel_mut(x as u32, y as u32);
    if source_alpha >= 1.0 {
        *pixel = color;
        return;
    }
    let destination_alpha = pixel[3] as f32 / 255.0;
    let out_alpha = source_alpha + destination_alpha * (1.0 - source_alpha);
    if out_alpha <= 0.0 {
        *pixel = Rgba([0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let value = (color[channel] as f32 * source_alpha + pixel[channel] as f32 * destination_alpha * (1.0 - source_alpha)) / out_alpha;
        pixel[channel] = value.round().clamp(0.0, 255.0) as u8;
    }
    pixel[3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Put back every pixel outside `mask`, so an operation drawn on a scratch copy is clipped to
/// the selection with exactly the original pixels elsewhere.
fn restore_outside(image: &mut RgbaImage, original: &RgbaImage, mask: &Mask) {
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        if !mask.contains(x, y) {
            *pixel = *original.get_pixel(x, y);
        }
    }
}

fn bresenham(x0: i64, y0: i64, x1: i64, y1: i64, mut plot: impl FnMut(i64, i64)) {
    let dx = (x1 - x0).abs();
    let step_x = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let step_y = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;
    let (mut x, mut y) = (x0, y0);
    loop {
        plot(x, y);
        if x == x1 && y == y1 {
            break;
        }
        let doubled = 2 * error;
        if doubled >= dy {
            error += dy;
            x += step_x;
        }
        if doubled <= dx {
            error += dx;
            y += step_y;
        }
    }
}

/// Paint every pixel whose center is within `radius` of the segment - a thick line is one
/// capsule, so the work is the clipped bounding box instead of one disc per Bresenham point.
fn draw_capsule(image: &mut RgbaImage, x0: f64, y0: f64, x1: f64, y1: f64, radius: f64, color: Rgba<u8>, opacity: f32) {
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() || !radius.is_finite() {
        return;
    }
    let radius = radius.clamp(0.0, MAX_RADIUS);
    // Clip the bounding box to the canvas: a huge radius must not mean a huge loop.
    let box_x0 = ((x0.min(x1) - radius).floor() as i64).max(0);
    let box_x1 = ((x0.max(x1) + radius).ceil() as i64).min(image.width() as i64 - 1);
    let box_y0 = ((y0.min(y1) - radius).floor() as i64).max(0);
    let box_y1 = ((y0.max(y1) + radius).ceil() as i64).min(image.height() as i64 - 1);
    if box_x0 > box_x1 || box_y0 > box_y1 {
        return;
    }
    let (dx, dy) = (x1 - x0, y1 - y0);
    let length_squared = dx * dx + dy * dy;
    let radius_squared = radius * radius;
    for y in box_y0..=box_y1 {
        for x in box_x0..=box_x1 {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            let t = if length_squared > 0.0 {
                (((px - x0) * dx + (py - y0) * dy) / length_squared).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (nearest_x, nearest_y) = (x0 + t * dx, y0 + t * dy);
            let (edge_x, edge_y) = (px - nearest_x, py - nearest_y);
            if edge_x * edge_x + edge_y * edge_y <= radius_squared {
                blend_pixel(image, x, y, color, opacity);
            }
        }
    }
}

/// Clip a segment to the canvas rectangle (Liang-Barsky), so a line with huge coordinates walks
/// only the visible part instead of every step between its endpoints.
fn clip_line(image: &RgbaImage, x0: i64, y0: i64, x1: i64, y1: i64) -> Option<(i64, i64, i64, i64)> {
    let (right, bottom) = (image.width() as f64, image.height() as f64);
    let (fx0, fy0) = (x0 as f64, y0 as f64);
    let (dx, dy) = (x1 as f64 - fx0, y1 as f64 - fy0);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, fx0), (dx, right - fx0), (-dy, fy0), (dy, bottom - fy0)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let r = q / p;
        if p < 0.0 {
            if r > t1 {
                return None;
            }
            t0 = t0.max(r);
        } else {
            if r < t0 {
                return None;
            }
            t1 = t1.min(r);
        }
    }
    let round = |value: f64| value.round() as i64;
    Some((round(fx0 + t0 * dx), round(fy0 + t0 * dy), round(fx0 + t1 * dx), round(fy0 + t1 * dy)))
}

pub fn draw_line(image: &mut RgbaImage, x0: i64, y0: i64, x1: i64, y1: i64, color: Rgba<u8>, width: f64, opacity: f32) {
    let width = if width.is_finite() { width.clamp(1.0, MAX_RADIUS * 2.0) } else { 1.0 };
    let Some((x0, y0, x1, y1)) = clip_line(image, x0, y0, x1, y1) else { return };
    if width <= 1.0 {
        bresenham(x0, y0, x1, y1, |x, y| blend_pixel(image, x, y, color, opacity));
    } else {
        // Bresenham points are pixel centers at +0.5; a capsule of half the width covers the
        // same thickness as the old per-point disc without its quadratic cost.
        draw_capsule(
            image,
            x0 as f64 + 0.5,
            y0 as f64 + 0.5,
            x1 as f64 + 0.5,
            y1 as f64 + 0.5,
            width * 0.5,
            color,
            opacity,
        );
    }
}

pub fn fill_rect(image: &mut RgbaImage, x: i64, y: i64, width: i64, height: i64, color: Rgba<u8>, opacity: f32) {
    if width <= 0 || height <= 0 {
        return;
    }
    // Clip first: blend_pixel would skip the outside pixels anyway, one by one.
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(width).min(image.width() as i64);
    let y1 = y.saturating_add(height).min(image.height() as i64);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_pixel(image, px, py, color, opacity);
        }
    }
}

pub fn fill_ellipse(image: &mut RgbaImage, cx: f64, cy: f64, rx: f64, ry: f64, color: Rgba<u8>, opacity: f32) {
    if !cx.is_finite() || !cy.is_finite() || !rx.is_finite() || !ry.is_finite() || rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let (rx, ry) = (rx.min(MAX_RADIUS), ry.min(MAX_RADIUS));
    let y0 = ((cy - ry).floor() as i64).max(0);
    let y1 = ((cy + ry).ceil() as i64).min(image.height() as i64 - 1);
    for y in y0..=y1 {
        let dy = (y as f64 + 0.5 - cy) / ry;
        if !dy.is_finite() || dy.abs() > 1.0 {
            continue;
        }
        let span = rx * (1.0 - dy * dy).max(0.0).sqrt();
        let x0 = ((cx - span).floor() as i64).max(0);
        let x1 = ((cx + span).ceil() as i64).min(image.width() as i64 - 1);
        for x in x0..=x1 {
            let dx = (x as f64 + 0.5 - cx) / rx;
            if dx * dx + dy * dy <= 1.0 {
                blend_pixel(image, x, y, color, opacity);
            }
        }
    }
}

/// The half-width of an ellipse row `dy` from its center, if the row crosses it.
fn ellipse_half_width(rx: f64, ry: f64, dy: f64) -> Option<f64> {
    if ry <= 0.0 || ry.is_nan() || dy.abs() > ry {
        return None;
    }
    let ratio = dy / ry;
    Some(rx * (1.0 - ratio * ratio).max(0.0).sqrt())
}

/// How many points a one-pixel ellipse outline needs: about two per pixel of its perimeter
/// (Ramanujan's approximation), so a large ellipse stays a solid line instead of dots.
fn ellipse_steps(rx: f64, ry: f64) -> usize {
    let perimeter = std::f64::consts::PI * (3.0 * (rx + ry) - ((3.0 * rx + ry) * (rx + 3.0 * ry)).sqrt());
    (perimeter * 2.0).ceil().clamp(24.0, 1_000_000.0) as usize
}

pub fn stroke_ellipse(image: &mut RgbaImage, cx: f64, cy: f64, rx: f64, ry: f64, color: Rgba<u8>, width: f64, opacity: f32) {
    if !cx.is_finite() || !cy.is_finite() || !rx.is_finite() || !ry.is_finite() || rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let (rx, ry) = (rx.min(MAX_RADIUS), ry.min(MAX_RADIUS));
    let width = if width.is_finite() { width.clamp(1.0, MAX_RADIUS * 2.0) } else { 1.0 };
    let radius = (width - 1.0) * 0.5;
    if radius <= 0.0 {
        // One pixel wide: walk the perimeter and connect consecutive points, so no step is
        // skipped however large the ellipse is.
        let steps = ellipse_steps(rx, ry);
        let point = |step: usize| {
            let angle = 2.0 * std::f64::consts::PI * step as f64 / steps as f64;
            (cx + rx * angle.cos(), cy + ry * angle.sin())
        };
        let mut previous = point(0);
        for step in 1..=steps {
            let current = point(step);
            draw_line(
                image,
                previous.0.round() as i64,
                previous.1.round() as i64,
                current.0.round() as i64,
                current.1.round() as i64,
                color,
                1.0,
                opacity,
            );
            previous = current;
        }
        return;
    }
    // A thick stroke is the band between the outer and the inner ellipse: one pass over the
    // rows instead of a disc at every perimeter point.
    let half = width * 0.5;
    let (outer_x, outer_y) = (rx + half, ry + half);
    let (inner_x, inner_y) = ((rx - half).max(0.0), (ry - half).max(0.0));
    let y0 = ((cy - outer_y).floor() as i64).max(0);
    let y1 = ((cy + outer_y).ceil() as i64).min(image.height() as i64 - 1);
    for y in y0..=y1 {
        let dy = y as f64 + 0.5 - cy;
        let Some(outer) = ellipse_half_width(outer_x, outer_y, dy) else { continue };
        let inner = ellipse_half_width(inner_x, inner_y, dy);
        let x0 = ((cx - outer).floor() as i64).max(0);
        let x1 = ((cx + outer).ceil() as i64).min(image.width() as i64 - 1);
        for x in x0..=x1 {
            let dx = (x as f64 + 0.5 - cx).abs();
            if dx > outer {
                continue;
            }
            if inner.is_some_and(|inner| dx < inner) {
                continue;
            }
            blend_pixel(image, x, y, color, opacity);
        }
    }
}

pub fn fill_polygon(image: &mut RgbaImage, points: &[(f64, f64)], color: Rgba<u8>, opacity: f32) {
    if points.len() < 3 || points.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return;
    }
    // Clip the scanline range to the canvas.
    let min_y = (points.iter().map(|(_, y)| *y).fold(f64::INFINITY, f64::min).floor() as i64).max(0);
    let max_y = (points.iter().map(|(_, y)| *y).fold(f64::NEG_INFINITY, f64::max).ceil() as i64)
        .min(image.height() as i64 - 1);
    for y in min_y..=max_y {
        let scan = y as f64 + 0.5;
        let mut crossings: Vec<f64> = Vec::new();
        for index in 0..points.len() {
            let (x0, y0) = points[index];
            let (x1, y1) = points[(index + 1) % points.len()];
            if (y0 <= scan && y1 > scan) || (y1 <= scan && y0 > scan) {
                let t = (scan - y0) / (y1 - y0);
                crossings.push(x0 + t * (x1 - x0));
            }
        }
        crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        for pair in crossings.as_chunks::<2>().0 {
            if !pair[0].is_finite() || !pair[1].is_finite() {
                continue;
            }
            let start = (pair[0].ceil() as i64).max(0);
            let end = (pair[1].floor() as i64).min(image.width() as i64 - 1);
            for x in start..=end {
                blend_pixel(image, x, y, color, opacity);
            }
        }
    }
}

fn draw_polyline(image: &mut RgbaImage, points: &[(f64, f64)], color: Rgba<u8>, width: f64, opacity: f32, close: bool) {
    if points.len() < 2 {
        return;
    }
    for index in 0..points.len().saturating_sub(1) {
        draw_line(
            image,
            points[index].0.round() as i64,
            points[index].1.round() as i64,
            points[index + 1].0.round() as i64,
            points[index + 1].1.round() as i64,
            color,
            width,
            opacity,
        );
    }
    if close {
        let last = points[points.len() - 1];
        let first = points[0];
        draw_line(image, last.0.round() as i64, last.1.round() as i64, first.0.round() as i64, first.1.round() as i64, color, width, opacity);
    }
}

fn rounded_rect_distance(x: f64, y: f64, x0: f64, y0: f64, width: f64, height: f64, radius: f64) -> f64 {
    let half = (width * 0.5, height * 0.5);
    let center = (x0 + half.0, y0 + half.1);
    let radius = radius.max(0.0).min(half.0).min(half.1);
    let qx = (x - center.0).abs() - (half.0 - radius);
    let qy = (y - center.1).abs() - (half.1 - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - radius
}

pub fn draw_round_rect(
    image: &mut RgbaImage,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    radius: f64,
    fill: Option<Rgba<u8>>,
    stroke: Option<Rgba<u8>>,
    stroke_width: f64,
    opacity: f32,
) {
    if width <= 0.0 || height <= 0.0 || !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() || !radius.is_finite() {
        return;
    }
    let x0 = (x.floor() as i64).max(0);
    let y0 = (y.floor() as i64).max(0);
    let x1 = ((x + width).ceil() as i64).min(image.width() as i64 - 1);
    let y1 = ((y + height).ceil() as i64).min(image.height() as i64 - 1);
    if x0 > x1 || y0 > y1 {
        return;
    }
    for py in y0..=y1 {
        for px in x0..=x1 {
            let distance = rounded_rect_distance(px as f64 + 0.5, py as f64 + 0.5, x, y, width, height, radius);
            if distance <= 0.0 {
                if let Some(fill) = fill {
                    blend_pixel(image, px, py, fill, opacity);
                }
            }
            if let Some(stroke) = stroke {
                if distance.abs() <= stroke_width.max(1.0) * 0.5 + 0.25 && distance <= 0.5 {
                    blend_pixel(image, px, py, stroke, opacity);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_block(
    image: &mut RgbaImage,
    text: &str,
    x: i64,
    y: i64,
    scale: i64,
    color: Rgba<u8>,
    opacity: f32,
    spacing: i64,
    align: &str,
) -> (i64, i64) {
    let scale = scale.max(1);
    let lines: Vec<&str> = text.split('\n').collect();
    // Saturating math throughout: x, y, spacing and the line count all come straight from the
    // arguments, and an extreme value must not wrap the layout into negative coordinates.
    let glyph = 8i64.saturating_mul(scale);
    let widest = lines.iter().map(|line| (line.chars().count() as i64).saturating_mul(glyph)).max().unwrap_or(0);
    let line_step = glyph.saturating_add(spacing);
    for (line_index, line) in lines.iter().enumerate() {
        let line_width = (line.chars().count() as i64).saturating_mul(glyph);
        let start_x = aligned_left(x, line_width, align);
        for (char_index, character) in line.chars().enumerate() {
            if let Some(glyph_bits) = BASIC_FONTS.get(character) {
                for (row, bits) in glyph_bits.iter().enumerate() {
                    for column in 0..8 {
                        if bits & (1 << column) != 0 {
                            fill_rect(
                                image,
                                start_x
                                    .saturating_add((char_index as i64).saturating_mul(glyph))
                                    .saturating_add((column as i64).saturating_mul(scale)),
                                y.saturating_add((line_index as i64).saturating_mul(line_step))
                                    .saturating_add((row as i64).saturating_mul(scale)),
                                scale,
                                scale,
                                color,
                                opacity,
                            );
                        }
                    }
                }
            }
        }
    }
    // The trailing line spacing is not part of the block: height ends with the last glyph row.
    let height = glyph
        .saturating_mul(lines.len() as i64)
        .saturating_add(spacing.saturating_mul(lines.len().saturating_sub(1) as i64));
    (widest.max(0), height.max(0))
}

fn parse_points(value: &Value) -> Result<Vec<(f64, f64)>, String> {
    let items = value.as_array().ok_or("points must be an array of [x, y] or {x, y}")?;
    items
        .iter()
        .map(|item| match item {
            Value::Array(pair) if pair.len() >= 2 => Ok((
                pair[0].as_f64().ok_or("point x must be a number")?,
                pair[1].as_f64().ok_or("point y must be a number")?,
            )),
            Value::Object(map) => Ok((
                map.get("x").and_then(Value::as_f64).ok_or("point needs x")?,
                map.get("y").and_then(Value::as_f64).ok_or("point needs y")?,
            )),
            _ => Err("each point must be [x, y] or {x, y}".to_string()),
        })
        .collect()
}

/// Reject non-finite numbers anywhere in an argument tree: NaN or infinity would poison every
/// loop bound it touches.
fn ensure_finite(value: &Value, what: &str) -> Result<(), String> {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if !float.is_finite() => Err(format!("{what} must be finite numbers")),
            _ => Ok(()),
        },
        Value::Array(items) => items.iter().try_for_each(|item| ensure_finite(item, what)),
        Value::Object(map) => map.values().try_for_each(|item| ensure_finite(item, what)),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------------
// Finishing a tool call
// ---------------------------------------------------------------------------------------------

fn merge_structured(mut structured: Value, extra: Value) -> Value {
    if let (Some(target), Some(source)) = (structured.as_object_mut(), extra.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    structured
}

/// The hard cap for any raster this module allocates: width * height in pixels (64 MP, the
/// 256 MB an RGBA canvas at the cap takes).
const MAX_CANVAS_PIXELS: u64 = 64 * 1024 * 1024;

/// The widest radius a primitive honours - a larger disc simply covers the canvas.
const MAX_RADIUS: f64 = 16384.0;

/// Packing tools (sprite sheets, animations) hold every frame at once, so they need their own
/// caps on top of the single-canvas one: a thousand small frames are fine, a thousand 64 MP
/// frames are not.
const MAX_PACKED_FRAMES: usize = 1024;
const MAX_PACKED_PIXELS: u64 = MAX_CANVAS_PIXELS;

/// Validate a canvas size with u64 math before allocating it, so a `width * scale` product can
/// never wrap a u32, and enforce the hard pixel cap.
fn checked_canvas(width: u64, height: u64) -> Result<(u32, u32), String> {
    if width == 0 || height == 0 {
        return Err("the canvas would be empty".into());
    }
    if width > u32::MAX as u64 || height > u32::MAX as u64 {
        return Err(format!("the canvas {width}x{height} is too large"));
    }
    let pixels = width.checked_mul(height).ok_or_else(|| format!("the canvas {width}x{height} is too large"))?;
    if pixels > MAX_CANVAS_PIXELS {
        return Err(format!(
            "the canvas {width}x{height} is {pixels} pixels - the cap is {MAX_CANVAS_PIXELS} (lower the size or scale)"
        ));
    }
    Ok((width as u32, height as u32))
}

fn fit_preview(image: &RgbaImage, max: u32) -> RgbaImage {
    let longest = image.width().max(image.height());
    if longest <= max {
        return image.clone();
    }
    let scale = max as f64 / longest as f64;
    let width = ((image.width() as f64 * scale).round() as u32).max(1);
    let height = ((image.height() as f64 * scale).round() as u32).max(1);
    image::imageops::resize(image, width, height, FilterType::Lanczos3)
}

fn checkerboard(width: u32, height: u32, cell: u32) -> RgbaImage {
    let cell = cell.max(1);
    let mut image = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let even = ((x / cell) + (y / cell)).is_multiple_of(2);
            image.put_pixel(x, y, if even { Rgba([220, 220, 220, 255]) } else { Rgba([170, 170, 170, 255]) });
        }
    }
    image
}

pub fn finish(args: &Value, path: &Path, image: &RgbaImage, notes: &[String], extra: Value) -> Result<ToolOutput, String> {
    let mut text = format!("Saved {} ({}x{})", path.display(), image.width(), image.height());
    if !notes.is_empty() {
        text.push_str(" - ");
        text.push_str(&notes.join("; "));
    }
    let structured = merge_structured(
        json!({ "path": path.display().to_string(), "width": image.width(), "height": image.height() }),
        extra,
    );
    let mut output = ToolOutput::text(text).with_structured(structured);
    if optional_bool(args, "preview", false) {
        let max = optional_u32(args, "preview_size", 512).clamp(16, 2048);
        let preview = fit_preview(image, max);
        output = output.with_image("image/png", encode_png(&preview)?);
    }
    Ok(output)
}

// ---------------------------------------------------------------------------------------------
// Canvas tools
// ---------------------------------------------------------------------------------------------

pub fn create(args: &Value) -> Result<ToolOutput, String> {
    let path = paths::resolve(required_str(args, "path")?)?;
    let width = required_u32(args, "width")?.clamp(1, 8192);
    let height = required_u32(args, "height")?.clamp(1, 8192);
    let background = optional_color(args, "background", Rgba([0, 0, 0, 0]))?;
    let image = RgbaImage::from_pixel(width, height, background);
    save_image(&image, &path)?;
    finish(args, &path, &image, &[format!("background {}", color_to_hex(background))], Value::Null)
}

pub fn pixels(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let opacity = optional_f64(args, "opacity", 1.0) as f32;
    let mut count = 0usize;
    if let Some(points) = args.get("points").and_then(Value::as_array) {
        for point in points {
            let (x, y, color) = match point {
                Value::Object(map) => (
                    map.get("x").and_then(Value::as_i64).ok_or("point needs x")?,
                    map.get("y").and_then(Value::as_i64).ok_or("point needs y")?,
                    map.get("color").map(parse_color).transpose()?.ok_or("point needs a color")?,
                ),
                Value::Array(items) if items.len() >= 3 => (
                    items[0].as_i64().ok_or("point x must be an integer")?,
                    items[1].as_i64().ok_or("point y must be an integer")?,
                    parse_color(&items[2])?,
                ),
                _ => return Err("each point must be {x, y, color} or [x, y, color]".into()),
            };
            blend_pixel(&mut image, x, y, color, opacity);
            count += 1;
        }
    }
    if let Some(rectangles) = args.get("rects").and_then(Value::as_array) {
        for rectangle in rectangles {
            let color = rectangle.get("color").map(parse_color).transpose()?.ok_or("rect needs a color")?;
            fill_rect(
                &mut image,
                rectangle.get("x").and_then(Value::as_i64).unwrap_or(0),
                rectangle.get("y").and_then(Value::as_i64).unwrap_or(0),
                rectangle.get("width").and_then(Value::as_i64).ok_or("rect needs width")?,
                rectangle.get("height").and_then(Value::as_i64).ok_or("rect needs height")?,
                color,
                opacity,
            );
            count += 1;
        }
    }
    if count == 0 {
        return Err("nothing to draw: pass points and/or rects".into());
    }
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{count} paint operations")], Value::Null)
}

pub fn shapes(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let items = args.get("shapes").and_then(Value::as_array).ok_or("shapes must be an array of shape objects")?;
    if items.is_empty() {
        return Err("shapes is empty".into());
    }
    let top_mask = Mask::from_args(&image, args)?;
    for shape in items {
        // Each shape may also carry its own region/mask; both narrow the drawing.
        let shape_mask = Mask::from_args(&image, shape)?;
        let mask = match (&top_mask, &shape_mask) {
            (Some(top), Some(shape_region)) => Some(top.intersect(shape_region)?),
            (Some(top), None) => Some(top.clone()),
            (None, Some(shape_region)) => Some(shape_region.clone()),
            (None, None) => None,
        };
        let original = mask.as_ref().map(|_| image.clone());
        draw_shape(&mut image, shape)?;
        if let (Some(mask), Some(original)) = (&mask, original) {
            restore_outside(&mut image, &original, mask);
        }
    }
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{} shapes", items.len())], Value::Null)
}

fn shape_fill(shape: &Value) -> Result<Option<Rgba<u8>>, String> {
    if let Some(value) = shape.get("fill").or_else(|| shape.get("color")) {
        if !value.is_null() {
            return parse_color(value).map(Some);
        }
    }
    Ok(None)
}

fn shape_stroke(shape: &Value) -> Result<Option<Rgba<u8>>, String> {
    match shape.get("stroke") {
        Some(value) if !value.is_null() => parse_color(value).map(Some),
        _ => Ok(None),
    }
}

fn draw_shape(image: &mut RgbaImage, shape: &Value) -> Result<(), String> {
    ensure_finite(shape, "shape")?;
    let kind = required_str(shape, "type")?;
    let opacity = optional_f64(shape, "opacity", 1.0) as f32;
    let stroke_width = optional_f64(shape, "stroke_width", 1.0);
    match kind {
        "line" => {
            let color = required_color(shape, "color")?;
            draw_line(
                image,
                required_i64(shape, "x1")?,
                required_i64(shape, "y1")?,
                required_i64(shape, "x2")?,
                required_i64(shape, "y2")?,
                color,
                optional_f64(shape, "width", 1.0),
                opacity,
            );
        }
        "rect" | "rectangle" => {
            let (x, y) = (required_i64(shape, "x")?, required_i64(shape, "y")?);
            let (width, height) = (required_i64(shape, "width")?, required_i64(shape, "height")?);
            let radius = optional_f64(shape, "radius", 0.0);
            draw_round_rect(
                image,
                x as f64,
                y as f64,
                width as f64,
                height as f64,
                radius,
                shape_fill(shape)?,
                shape_stroke(shape)?,
                stroke_width,
                opacity,
            );
        }
        "ellipse" | "circle" => {
            let (cx, cy, rx, ry) = if kind == "circle" {
                let radius = optional_f64(shape, "radius", 0.0);
                (required_f64(shape, "cx")?, required_f64(shape, "cy")?, radius, radius)
            } else if shape.get("cx").is_some() {
                let rx = required_f64(shape, "rx")?;
                (
                    required_f64(shape, "cx")?,
                    required_f64(shape, "cy")?,
                    rx,
                    shape.get("ry").and_then(Value::as_f64).unwrap_or(rx),
                )
            } else {
                let x = required_f64(shape, "x")?;
                let y = required_f64(shape, "y")?;
                let width = required_f64(shape, "width")?;
                let height = required_f64(shape, "height")?;
                (x + width / 2.0, y + height / 2.0, width / 2.0, height / 2.0)
            };
            if let Some(fill) = shape_fill(shape)? {
                fill_ellipse(image, cx, cy, rx, ry, fill, opacity);
            }
            if let Some(stroke) = shape_stroke(shape)? {
                stroke_ellipse(image, cx, cy, rx, ry, stroke, stroke_width, opacity);
            }
        }
        "polygon" | "triangle" => {
            let points = if kind == "triangle" && shape.get("points").is_none() {
                vec![
                    (required_f64(shape, "x1")?, required_f64(shape, "y1")?),
                    (required_f64(shape, "x2")?, required_f64(shape, "y2")?),
                    (required_f64(shape, "x3")?, required_f64(shape, "y3")?),
                ]
            } else {
                parse_points(shape.get("points").ok_or("polygon needs points")?)?
            };
            if let Some(fill) = shape_fill(shape)? {
                fill_polygon(image, &points, fill, opacity);
            }
            if let Some(stroke) = shape_stroke(shape)? {
                draw_polyline(image, &points, stroke, stroke_width, opacity, true);
            }
        }
        "polyline" => {
            let color = required_color(shape, "color")?;
            let points = parse_points(shape.get("points").ok_or("polyline needs points")?)?;
            draw_polyline(image, &points, color, optional_f64(shape, "width", 1.0), opacity, false);
        }
        other => return Err(format!("unknown shape '{other}' (line, rect, ellipse, circle, polygon, triangle, polyline)")),
    }
    Ok(())
}

fn pixel_matches(a: Rgba<u8>, b: Rgba<u8>, tolerance: u8) -> bool {
    if a[3] == 0 && b[3] == 0 {
        return true;
    }
    (0..4).all(|channel| a[channel].abs_diff(b[channel]) <= tolerance)
}

/// Span flood fill of the region matching `start` (within `tolerance`) around `x, y`.
///
/// A pixel belongs to the fill when it matches the start color *and* is not already the target:
/// with a tolerance the seed can be close to the new color while the region is not done, and
/// treating a written pixel as still matching would loop forever. Returns the changed count.
fn flood_fill(
    image: &mut RgbaImage,
    x: i64,
    y: i64,
    start: Rgba<u8>,
    color: Rgba<u8>,
    tolerance: u8,
    allowed: impl Fn(i64, i64) -> bool,
) -> usize {
    let width = image.width() as i64;
    let height = image.height() as i64;
    let member = |image: &RgbaImage, x: i64, y: i64| -> bool {
        let pixel = *image.get_pixel(x as u32, y as u32);
        pixel_matches(pixel, start, tolerance) && pixel != color
    };
    let mut changed = 0usize;
    let mut stack = vec![(x, y)];
    while let Some((x, y)) = stack.pop() {
        if !allowed(x, y) || !member(image, x, y) {
            continue;
        }
        let mut left = x;
        while left > 0 && allowed(left - 1, y) && member(image, left - 1, y) {
            left -= 1;
        }
        let mut right = x;
        while right + 1 < width && allowed(right + 1, y) && member(image, right + 1, y) {
            right += 1;
        }
        let mut span_up = true;
        let mut span_down = true;
        for px in left..=right {
            if *image.get_pixel(px as u32, y as u32) != color {
                image.put_pixel(px as u32, y as u32, color);
                changed += 1;
            }
            if y > 0 && allowed(px, y - 1) {
                let up = member(image, px, y - 1);
                if up && span_up {
                    stack.push((px, y - 1));
                    span_up = false;
                } else if !up {
                    span_up = true;
                }
            }
            if y + 1 < height && allowed(px, y + 1) {
                let down = member(image, px, y + 1);
                if down && span_down {
                    stack.push((px, y + 1));
                    span_down = false;
                } else if !down {
                    span_down = true;
                }
            }
        }
    }
    changed
}

pub fn fill(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let color = required_color(args, "color")?;
    let tolerance = optional_u32(args, "tolerance", 0).min(255) as u8;
    let mode = one_of("fill mode", optional_str(args, "mode").unwrap_or("flood"), &["flood", "global"])?;
    let width = image.width() as i64;
    let height = image.height() as i64;
    let mask = Mask::from_args(&image, args)?;
    let allowed = |x: i64, y: i64| -> bool {
        x >= 0 && y >= 0 && x < width && y < height && mask.as_ref().is_none_or(|mask| mask.contains(x as u32, y as u32))
    };
    let start = args
        .get("from")
        .map(parse_color)
        .transpose()?
        .or_else(|| {
            let x = optional_i64(args, "x", -1);
            let y = optional_i64(args, "y", -1);
            if x >= 0 && y >= 0 && x < width && y < height {
                Some(*image.get_pixel(x as u32, y as u32))
            } else {
                None
            }
        })
        .ok_or("flood fill needs x and y (the starting pixel), or an explicit 'from' color")?;
    let mut changed = 0usize;
    if mode == "global" {
        for y in 0..height {
            for x in 0..width {
                if !allowed(x, y) {
                    continue;
                }
                let pixel = image.get_pixel_mut(x as u32, y as u32);
                if pixel_matches(*pixel, start, tolerance) && *pixel != color {
                    *pixel = color;
                    changed += 1;
                }
            }
        }
    } else {
        let x = optional_i64(args, "x", -1);
        let y = optional_i64(args, "y", -1);
        if x < 0 || y < 0 || x >= width || y >= height {
            return Err("flood fill needs x and y inside the image".into());
        }
        if !allowed(x, y) {
            save_image(&image, &output)?;
            return finish(args, &output, &image, &["the start pixel is outside the mask".to_string()], Value::Null);
        }
        changed = flood_fill(&mut image, x, y, start, color, tolerance, allowed);
    }
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{changed} pixels filled")], Value::Null)
}

fn parse_stops(args: &Value) -> Result<Vec<(f64, Rgba<u8>)>, String> {
    if let Some(stops) = args.get("stops").and_then(Value::as_array) {
        if stops.is_empty() {
            return Err("stops is empty".into());
        }
        let mut parsed = Vec::new();
        for (index, stop) in stops.iter().enumerate() {
            let (position, color) = match stop {
                Value::Object(map) => (
                    map.get("position").and_then(Value::as_f64).unwrap_or(index as f64 / (stops.len().max(2) - 1) as f64),
                    map.get("color").map(parse_color).transpose()?.ok_or("stop needs a color")?,
                ),
                Value::Array(items) if items.len() >= 2 => (
                    items[0].as_f64().ok_or("stop position must be a number")?,
                    parse_color(&items[1])?,
                ),
                _ => return Err("each stop must be {position, color} or [position, color]".into()),
            };
            if !position.is_finite() {
                return Err("stop positions must be finite numbers between 0 and 1".into());
            }
            parsed.push((position.clamp(0.0, 1.0), color));
        }
        parsed.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        return Ok(parsed);
    }
    let from = optional_color(args, "from", Rgba([0, 0, 0, 255]))?;
    let to = optional_color(args, "to", Rgba([255, 255, 255, 255]))?;
    Ok(vec![(0.0, from), (1.0, to)])
}

fn sample_stops(stops: &[(f64, Rgba<u8>)], t: f64) -> Rgba<u8> {
    let t = t.clamp(0.0, 1.0);
    if stops.len() == 1 {
        return stops[0].1;
    }
    // Before the first stop the gradient holds its first color (the loop below would fall
    // through to the last one).
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let (start, start_color) = pair[0];
        let (end, end_color) = pair[1];
        if t >= start && t <= end {
            let local = if end > start { (t - start) / (end - start) } else { 0.0 };
            let mut color = [0u8; 4];
            for channel in 0..4 {
                color[channel] = (start_color[channel] as f64 + (end_color[channel] as f64 - start_color[channel] as f64) * local)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            return Rgba(color);
        }
    }
    stops[stops.len() - 1].1
}

/// The paint region of a gradient: x, y, width and height are independent, and an omitted one
/// extends to the image edge (so the defaults come from the image). The result is clipped to it.
fn gradient_region(args: &Value, image: &RgbaImage) -> Result<(i64, i64, i64, i64), String> {
    let x = args.get("x").and_then(Value::as_i64).unwrap_or(0);
    let y = args.get("y").and_then(Value::as_i64).unwrap_or(0);
    let width = args.get("width").and_then(Value::as_i64).unwrap_or((image.width() as i64).saturating_sub(x));
    let height = args.get("height").and_then(Value::as_i64).unwrap_or((image.height() as i64).saturating_sub(y));
    if width <= 0 || height <= 0 {
        return Err("the gradient region is empty - width and height must be positive".into());
    }
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(width).min(image.width() as i64);
    let y1 = y.saturating_add(height).min(image.height() as i64);
    if x1 <= x0 || y1 <= y0 {
        return Err(format!(
            "the gradient region {x},{y} {width}x{height} lies outside the {}x{} image",
            image.width(),
            image.height()
        ));
    }
    Ok((x0, y0, x1 - x0, y1 - y0))
}

pub fn gradient(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let stops = parse_stops(args)?;
    let kind = one_of("gradient kind", optional_str(args, "kind").unwrap_or("linear"), &["linear", "radial"])?;
    let opacity = optional_f64(args, "opacity", 1.0);
    if !opacity.is_finite() {
        return Err("opacity must be a finite number between 0 and 1".into());
    }
    let opacity = opacity.clamp(0.0, 1.0) as f32;
    // Each region key stands on its own; the rest come from the image.
    let (rx, ry, rw, rh) = gradient_region(args, &image)?;
    let mask = Mask::from_args(&image, args)?;
    let allowed = |x: i64, y: i64| mask.as_ref().is_none_or(|mask| mask.contains(x as u32, y as u32));
    let finite = |value: f64, name: &str| {
        if value.is_finite() {
            Ok(value)
        } else {
            Err(format!("{name} must be a finite number"))
        }
    };
    if kind == "radial" {
        let cx = finite(optional_f64(args, "cx", rx as f64 + rw as f64 / 2.0), "cx")?;
        let cy = finite(optional_f64(args, "cy", ry as f64 + rh as f64 / 2.0), "cy")?;
        let radius = finite(optional_f64(args, "radius", (rw.max(rh) as f64) / 2.0), "radius")?.max(0.001);
        let inner = finite(optional_f64(args, "inner_radius", 0.0), "inner_radius")?.clamp(0.0, radius);
        let span = radius - inner;
        for y in ry..ry + rh {
            for x in rx..rx + rw {
                if !allowed(x, y) {
                    continue;
                }
                let distance = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                let t = if span.abs() < 1e-9 {
                    if distance <= inner { 0.0 } else { 1.0 }
                } else {
                    ((distance - inner) / span).clamp(0.0, 1.0)
                };
                blend_pixel(&mut image, x, y, sample_stops(&stops, t), opacity);
            }
        }
    } else {
        let x1 = finite(optional_f64(args, "x1", rx as f64), "x1")?;
        let y1 = finite(optional_f64(args, "y1", ry as f64), "y1")?;
        let x2 = finite(optional_f64(args, "x2", (rx + rw) as f64), "x2")?;
        let y2 = finite(optional_f64(args, "y2", (ry + rh) as f64), "y2")?;
        let dx = x2 - x1;
        let dy = y2 - y1;
        let length = dx.hypot(dy);
        if !length.is_finite() || length <= 1e-9 {
            return Err("gradient endpoints are the same point (or not finite)".into());
        }
        // Unit direction and length, so huge coordinates cannot overflow the projection.
        let (ux, uy) = (dx / length, dy / length);
        for y in ry..ry + rh {
            for x in rx..rx + rw {
                if !allowed(x, y) {
                    continue;
                }
                let t = (((x as f64 + 0.5 - x1) * ux + (y as f64 + 0.5 - y1) * uy) / length).clamp(0.0, 1.0);
                blend_pixel(&mut image, x, y, sample_stops(&stops, t), opacity);
            }
        }
    }
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{kind} gradient")], Value::Null)
}

pub fn text(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let content = required_str(args, "text")?;
    let x = optional_i64(args, "x", 0);
    let y = optional_i64(args, "y", 0);
    let scale = optional_i64(args, "scale", 1).clamp(1, 64);
    let color = optional_color(args, "color", Rgba([255, 255, 255, 255]))?;
    let opacity = optional_f64(args, "opacity", 1.0) as f32;
    let spacing = optional_i64(args, "line_spacing", 2);
    let align = one_of("text alignment", optional_str(args, "align").unwrap_or("left"), &["left", "center", "right"])?;
    let mask = Mask::from_args(&image, args)?;
    let original = mask.as_ref().map(|_| image.clone());
    if let Some(background) = args.get("background").filter(|value| !value.is_null()) {
        let background = parse_color(background)?;
        let (width, height) = measure_text(content, scale, spacing);
        let padding = optional_i64(args, "padding", 2).max(0);
        // The box follows the same anchor the text does, or a right-aligned label would sit
        // in a box sticking out to its right.
        let left = aligned_left(x, width, align);
        fill_rect(
            &mut image,
            left.saturating_sub(padding),
            y.saturating_sub(padding),
            width.saturating_add(padding.saturating_mul(2)),
            height.saturating_add(padding.saturating_mul(2)),
            background,
            opacity,
        );
    }
    let (width, height) = draw_text_block(&mut image, content, x, y, scale, color, opacity, spacing, align);
    if let (Some(mask), Some(original)) = (&mask, original) {
        restore_outside(&mut image, &original, mask);
    }
    save_image(&image, &output)?;
    finish(
        args,
        &output,
        &image,
        &[format!("text {width}x{height}px")],
        json!({ "textWidth": width, "textHeight": height }),
    )
}

/// The left edge of an aligned block of `width` anchored at `x`.
fn aligned_left(x: i64, width: i64, align: &str) -> i64 {
    match align {
        "center" => x.saturating_sub(width / 2),
        "right" => x.saturating_sub(width),
        _ => x,
    }
}

fn measure_text(text: &str, scale: i64, spacing: i64) -> (i64, i64) {
    let lines: Vec<&str> = text.split('\n').collect();
    let glyph = 8i64.saturating_mul(scale.max(1));
    let width = lines.iter().map(|line| (line.chars().count() as i64).saturating_mul(glyph)).max().unwrap_or(0);
    // No trailing line spacing: the height ends with the last glyph row.
    let height = glyph
        .saturating_mul(lines.len() as i64)
        .saturating_add(spacing.saturating_mul(lines.len().saturating_sub(1) as i64));
    (width.max(0), height.max(0))
}

// ---------------------------------------------------------------------------------------------
// Pixel art
// ---------------------------------------------------------------------------------------------

fn palette_map(value: &Value) -> Result<HashMap<char, Rgba<u8>>, String> {
    let mut map = HashMap::new();
    match value {
        Value::String(name) => {
            let palette = named_palette(name).ok_or_else(|| format!("unknown palette '{name}'"))?;
            let characters: Vec<char> = "0123456789abcdef".chars().collect();
            for (index, color) in palette.iter().enumerate().take(characters.len()) {
                map.insert(characters[index], *color);
            }
        }
        Value::Array(colors) => {
            let characters: Vec<char> = "0123456789abcdef".chars().collect();
            for (index, value) in colors.iter().enumerate().take(characters.len()) {
                map.insert(characters[index], parse_color(value)?);
            }
        }
        Value::Object(entries) => {
            for (key, value) in entries {
                if let Some(character) = key.chars().next() {
                    map.insert(character, parse_color(value)?);
                }
            }
        }
        _ => return Err("palette must be a name, an array of colors, or an object mapping characters to colors".into()),
    }
    Ok(map)
}

fn art_rows(value: &Value) -> Result<Vec<String>, String> {
    match value {
        // Exactly as written: empty rows (a trailing newline included) and trailing spaces are
        // part of the grid (a trailing space may be a palette character), so they are neither
        // trimmed nor dropped - split instead of lines(), which swallows the last empty row.
        Value::String(text) => Ok(text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
            .collect()),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or_else(|| "each row must be a string".to_string()))
            .collect(),
        _ => Err("rows must be an array of strings (or one multi-line string)".into()),
    }
}

pub fn pixel_art(args: &Value) -> Result<ToolOutput, String> {
    let path = paths::resolve(required_str(args, "path")?)?;
    let rows = art_rows(args.get("rows").ok_or("missing rows")?)?;
    if rows.is_empty() {
        return Err("rows is empty".into());
    }
    let palette = palette_map(args.get("palette").ok_or("missing palette")?)?;
    let background_char = optional_str(args, "background").and_then(|text| text.chars().next()).unwrap_or('.');
    let width = rows.iter().map(|row| row.chars().count()).max().unwrap_or(0) as u32;
    let height = rows.len() as u32;
    if width == 0 || width > 8192 || height > 8192 {
        return Err("the sprite is empty or larger than 8192 pixels".into());
    }
    let mut image = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));
    for (y, row) in rows.iter().enumerate() {
        for (x, character) in row.chars().enumerate() {
            if let Some(color) = palette.get(&character) {
                image.put_pixel(x as u32, y as u32, *color);
            } else if character != background_char {
                return Err(format!("row {y} uses '{character}', which is not in the palette (background is '{background_char}')"));
            }
        }
    }
    let color_count = {
        let mut set = HashSet::new();
        for pixel in image.pixels() {
            if pixel[3] > 0 {
                set.insert(*pixel);
            }
        }
        set.len()
    };
    if optional_bool(args, "outline", false) {
        let outline = optional_color(args, "outline_color", Rgba([0, 0, 0, 255]))?;
        add_outline(&mut image, outline, 1, true, false);
    }
    let scale = optional_u32(args, "scale", 1).clamp(1, 64);
    if scale > 1 {
        let (scaled_width, scaled_height) = checked_canvas(width as u64 * scale as u64, height as u64 * scale as u64)?;
        image = image::imageops::resize(&image, scaled_width, scaled_height, FilterType::Nearest);
    }
    save_image(&image, &path)?;
    finish(
        args,
        &path,
        &image,
        &[format!("{color_count} colors, {width}x{height} sprite at {scale}x")],
        json!({ "spriteWidth": width, "spriteHeight": height, "colors": color_count }),
    )
}

fn add_outline(image: &mut RgbaImage, color: Rgba<u8>, thickness: u32, diagonal: bool, inside: bool) {
    let width = image.width() as i64;
    let height = image.height() as i64;
    let neighbors: &[(i64, i64)] = if diagonal {
        &[(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)]
    } else {
        &[(-1, 0), (1, 0), (0, -1), (0, 1)]
    };
    // One bool per pixel instead of a hash entry per opaque pixel: a full 64 MP canvas would
    // take gigabytes as a HashSet.
    let index = |x: i64, y: i64| (y as usize) * width as usize + x as usize;
    let in_bounds = |x: i64, y: i64| x >= 0 && y >= 0 && x < width && y < height;
    let mut solid = vec![false; (width as usize).saturating_mul(height as usize)];
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel[3] > 0 {
            solid[index(x as i64, y as i64)] = true;
        }
    }
    // The ring of one pass, marked first and painted second (painting while scanning would
    // change the neighbours of later pixels in the same pass).
    let mut ring = vec![false; solid.len()];
    for _ in 0..thickness.max(1) {
        let mut found = false;
        for y in 0..height {
            for x in 0..width {
                let position = index(x, y);
                let edge = if inside {
                    solid[position]
                        && neighbors.iter().any(|(dx, dy)| !in_bounds(x + dx, y + dy) || !solid[index(x + dx, y + dy)])
                } else {
                    !solid[position]
                        && neighbors.iter().any(|(dx, dy)| in_bounds(x + dx, y + dy) && solid[index(x + dx, y + dy)])
                };
                if edge {
                    ring[position] = true;
                    found = true;
                }
            }
        }
        if !found {
            break;
        }
        for y in 0..height {
            for x in 0..width {
                let position = index(x, y);
                if ring[position] {
                    image.put_pixel(x as u32, y as u32, color);
                    // Inside peels the edge off; outside grows the silhouette.
                    solid[position] = !inside;
                    ring[position] = false;
                }
            }
        }
    }
}

pub fn outline(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let color = optional_color(args, "color", Rgba([0, 0, 0, 255]))?;
    let thickness = optional_u32(args, "thickness", 1).clamp(1, 32);
    let diagonal = optional_bool(args, "diagonal", false);
    let inside = one_of("outline mode", optional_str(args, "mode").unwrap_or("outside"), &["outside", "inside"])? == "inside";
    add_outline(&mut image, color, thickness, diagonal, inside);
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{thickness}px {} outline", if inside { "inside" } else { "outside" })], Value::Null)
}

pub fn color_replace(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let replacements = args
        .get("replacements")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![json!({ "from": args.get("from"), "to": args.get("to"), "tolerance": args.get("tolerance") })]);
    let mut parsed = Vec::with_capacity(replacements.len());
    for replacement in &replacements {
        let from = replacement.get("from").map(parse_color).transpose()?.ok_or("replacement needs 'from'")?;
        let to = replacement.get("to").map(parse_color).transpose()?.ok_or("replacement needs 'to'")?;
        let tolerance = replacement.get("tolerance").and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
        parsed.push((from, to, tolerance));
    }
    let changed = replace_colors(&mut image, &parsed);
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{changed} pixels replaced")], Value::Null)
}

/// Apply every replacement against a snapshot of the original pixels: otherwise red -> green
/// followed by green -> blue would turn the red pixels blue, a cascade nobody asked for.
fn replace_colors(image: &mut RgbaImage, replacements: &[(Rgba<u8>, Rgba<u8>, u8)]) -> usize {
    let original = image.clone();
    let mut changed = 0usize;
    for (from, to, tolerance) in replacements {
        for (pixel, source) in image.pixels_mut().zip(original.pixels()) {
            if pixel_matches(*source, *from, *tolerance) && *pixel != *to {
                *pixel = *to;
                changed += 1;
            }
        }
    }
    changed
}

pub fn palette_extract(args: &Value) -> Result<ToolOutput, String> {
    let (_, image) = load_image(required_str(args, "path")?)?;
    let count = optional_u32(args, "count", 16).clamp(1, 256) as usize;
    let top = optional_u32(args, "top", 8).clamp(1, 64) as usize;
    let palette = median_cut(&image, count);
    let detected = detect_palette(&image);
    let entries: Vec<Value> = palette
        .iter()
        .take(top)
        .map(|color| {
            let count = image.pixels().filter(|pixel| pixel[3] > 0 && pixel.0[0..3] == color.0[0..3]).count();
            json!({ "color": color_to_hex(*color), "pixels": count })
        })
        .collect();
    let mut text = format!("{} colors", palette.len());
    if !palette.is_empty() {
        text.push_str(": ");
        text.push_str(&palette.iter().take(top).map(|color| color_to_hex(*color)).collect::<Vec<_>>().join(", "));
        if palette.len() > top {
            text.push_str(", ...");
        }
    }
    if let Some(name) = &detected {
        text.push_str(&format!(" - matches the {name} palette"));
    }
    let structured = json!({
        "palette": palette.iter().map(|color| color_to_hex(*color)).collect::<Vec<_>>(),
        "total": palette.len(),
        "colors": entries,
        "detected": detected,
    });
    Ok(ToolOutput::text(text).with_structured(structured))
}

/// If every opaque pixel of the image is in one of the built-in palettes, say which.
pub fn detect_palette(image: &RgbaImage) -> Option<String> {
    let mut colors = HashSet::new();
    for pixel in image.pixels() {
        if pixel[3] > 0 {
            colors.insert([pixel[0], pixel[1], pixel[2]]);
        }
    }
    if colors.is_empty() || colors.len() > 64 {
        return None;
    }
    for name in ["bw", "gameboy", "grayscale", "cga", "sweetie16", "dawnbringer16", "pico8"] {
        if let Some(palette) = named_palette(name) {
            let palette_set: HashSet<[u8; 3]> = palette.iter().map(|color| [color[0], color[1], color[2]]).collect();
            if colors.iter().all(|color| palette_set.contains(color)) {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn median_cut(image: &RgbaImage, count: usize) -> Vec<Rgba<u8>> {
    let mut histogram: HashMap<[u8; 4], u64> = HashMap::new();
    for pixel in image.pixels() {
        if pixel[3] > 0 {
            *histogram.entry([pixel[0], pixel[1], pixel[2], pixel[3]]).or_default() += 1;
        }
    }
    if histogram.is_empty() {
        return vec![Rgba([0, 0, 0, 0])];
    }
    if histogram.len() <= count {
        let mut colors: Vec<([u8; 4], u64)> = histogram.into_iter().collect();
        colors.sort_by_key(|(_, weight)| std::cmp::Reverse(*weight));
        return colors.into_iter().map(|(color, _)| Rgba(color)).collect();
    }
    let mut boxes: Vec<Vec<([u8; 4], u64)>> = vec![histogram.into_iter().collect()];
    while boxes.len() < count {
        // Split the box with the largest weighted color range.
        let mut best: Option<(usize, usize, u64)> = None;
        for (index, entries) in boxes.iter().enumerate() {
            if entries.len() < 2 {
                continue;
            }
            let mut ranges = [(0u8, 0u8); 4];
            for channel in 0..4 {
                let min = entries.iter().map(|(color, _)| color[channel]).min().unwrap_or(0);
                let max = entries.iter().map(|(color, _)| color[channel]).max().unwrap_or(0);
                ranges[channel] = (min, max);
            }
            let (channel, range) = ranges
                .iter()
                .enumerate()
                .map(|(channel, (min, max))| (channel, (*max as u64).saturating_sub(*min as u64)))
                .max_by_key(|(_, range)| *range)
                .unwrap_or((0, 0));
            if range > 0 && best.map(|(_, _, best_range)| range > best_range).unwrap_or(true) {
                best = Some((index, channel, range));
            }
        }
        let Some((index, channel, _)) = best else { break };
        let mut entries = boxes.remove(index);
        entries.sort_by_key(|(color, _)| color[channel]);
        let total: u64 = entries.iter().map(|(_, weight)| *weight).sum();
        let mut running = 0u64;
        let mut split = entries.len() / 2;
        for (position, (_, weight)) in entries.iter().enumerate() {
            running += *weight;
            if running * 2 >= total {
                split = (position + 1).min(entries.len() - 1);
                break;
            }
        }
        let right = entries.split_off(split);
        boxes.push(entries);
        boxes.push(right);
    }
    let mut palette: Vec<(Rgba<u8>, u64)> = boxes
        .into_iter()
        .filter(|entries| !entries.is_empty())
        .map(|entries| {
            let total: u64 = entries.iter().map(|(_, weight)| *weight).sum();
            let mut sums = [0f64; 4];
            for (color, weight) in &entries {
                for channel in 0..4 {
                    sums[channel] += color[channel] as f64 * *weight as f64;
                }
            }
            let divisor = total.max(1) as f64;
            (Rgba([
                (sums[0] / divisor).round() as u8,
                (sums[1] / divisor).round() as u8,
                (sums[2] / divisor).round() as u8,
                (sums[3] / divisor).round() as u8,
            ]), total)
        })
        .collect();
    palette.sort_by_key(|(_, weight)| std::cmp::Reverse(*weight));
    palette.into_iter().map(|(color, _)| color).collect()
}

fn nearest_color(palette: &[Rgba<u8>], color: Rgba<u8>) -> Rgba<u8> {
    palette
        .iter()
        .min_by_key(|candidate| {
            let dr = candidate[0] as i32 - color[0] as i32;
            let dg = candidate[1] as i32 - color[1] as i32;
            let db = candidate[2] as i32 - color[2] as i32;
            // Weighted RGB distance, closer to how the eye judges color.
            dr * dr * 3 + dg * dg * 4 + db * db * 2
        })
        .copied()
        .unwrap_or(color)
}

pub fn palette_apply(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let palette = parse_palette(args.get("palette").ok_or("missing palette")?)?;
    if palette.is_empty() {
        return Err("the palette is empty".into());
    }
    let threshold = optional_u32(args, "alpha_threshold", 1).min(255) as u8;
    let keep_alpha = optional_bool(args, "keep_alpha", true);
    let mut changed = 0usize;
    for pixel in image.pixels_mut() {
        if pixel[3] < threshold {
            *pixel = Rgba([0, 0, 0, 0]);
            continue;
        }
        let original = *pixel;
        let mapped = nearest_color(&palette, original);
        *pixel = if keep_alpha { Rgba([mapped[0], mapped[1], mapped[2], original[3]]) } else { mapped };
        if mapped.0[0..3] != original.0[0..3] {
            changed += 1;
        }
    }
    save_image(&image, &output)?;
    finish(
        args,
        &output,
        &image,
        &[format!("mapped onto {} colors, {changed} pixels changed", palette.len())],
        json!({ "palette": palette.iter().map(|color| color_to_hex(*color)).collect::<Vec<_>>() }),
    )
}

pub fn dither(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let palette = match args.get("palette") {
        Some(value) => parse_palette(value)?,
        None => named_palette("bw").unwrap_or_default(),
    };
    if palette.is_empty() {
        return Err("the palette is empty".into());
    }
    let algorithm = optional_str(args, "algorithm").unwrap_or("floyd");
    let strength = optional_f64(args, "strength", 1.0).clamp(0.0, 1.0);
    match algorithm {
        "ordered" | "bayer" => {
            let matrix_size = match optional_u32(args, "matrix", 4) {
                4 => 4,
                8 => 8,
                other => return Err(format!("the Bayer matrix is 4 or 8, not {other}")),
            };
            let matrix = bayer_matrix(matrix_size);
            let divisor = (matrix_size * matrix_size) as f64;
            let spread = optional_f64(args, "spread", 64.0) * strength;
            for y in 0..image.height() {
                for x in 0..image.width() {
                    let pixel = *image.get_pixel(x, y);
                    if pixel[3] == 0 {
                        continue;
                    }
                    let threshold = matrix[(y as usize % matrix_size) * matrix_size + (x as usize % matrix_size)] as f64 / divisor - 0.5;
                    let offset = threshold * spread;
                    let adjusted = Rgba([
                        (pixel[0] as f64 + offset).clamp(0.0, 255.0) as u8,
                        (pixel[1] as f64 + offset).clamp(0.0, 255.0) as u8,
                        (pixel[2] as f64 + offset).clamp(0.0, 255.0) as u8,
                        pixel[3],
                    ]);
                    let mapped = nearest_color(&palette, adjusted);
                    image.put_pixel(x, y, Rgba([mapped[0], mapped[1], mapped[2], pixel[3]]));
                }
            }
        }
        "atkinson" | "floyd" | "floydsteinberg" | "floyd-steinberg" => {
            diffuse_dither(&mut image, &palette, algorithm == "atkinson", strength);
        }
        "none" => {
            for pixel in image.pixels_mut() {
                if pixel[3] == 0 {
                    continue;
                }
                let mapped = nearest_color(&palette, *pixel);
                *pixel = Rgba([mapped[0], mapped[1], mapped[2], pixel[3]]);
            }
        }
        other => return Err(format!("unknown dithering algorithm '{other}' (floyd, atkinson, ordered, none)")),
    }
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("{algorithm} dithering to {} colors", palette.len())], Value::Null)
}

/// Floyd-Steinberg or Atkinson error diffusion onto `palette`.
///
/// Only the rows the taps still reach are kept: two for Floyd-Steinberg, three for Atkinson's
/// (0, 2) tap. A full per-pixel error plane would be 24 bytes a pixel on top of the image.
fn diffuse_dither(image: &mut RgbaImage, palette: &[Rgba<u8>], atkinson: bool, strength: f64) {
    let width = image.width() as i64;
    let height = image.height() as i64;
    let taps: &[(i64, i64, f64)] = if atkinson {
        &[(1, 0, 1.0 / 8.0), (2, 0, 1.0 / 8.0), (-1, 1, 1.0 / 8.0), (0, 1, 1.0 / 8.0), (1, 1, 1.0 / 8.0), (0, 2, 1.0 / 8.0)]
    } else {
        &[(1, 0, 7.0 / 16.0), (-1, 1, 3.0 / 16.0), (0, 1, 5.0 / 16.0), (1, 1, 1.0 / 16.0)]
    };
    let row_count = taps.iter().map(|(_, dy, _)| *dy as usize).max().unwrap_or(0) + 1;
    let mut errors = vec![vec![[0f64; 3]; width as usize]; row_count];
    for y in 0..height {
        let current = y as usize % row_count;
        for x in 0..width {
            let pixel = *image.get_pixel(x as u32, y as u32);
            if pixel[3] == 0 {
                continue;
            }
            let error = errors[current][x as usize];
            let adjusted = Rgba([
                (pixel[0] as f64 + error[0]).clamp(0.0, 255.0) as u8,
                (pixel[1] as f64 + error[1]).clamp(0.0, 255.0) as u8,
                (pixel[2] as f64 + error[2]).clamp(0.0, 255.0) as u8,
                pixel[3],
            ]);
            let mapped = nearest_color(palette, adjusted);
            image.put_pixel(x as u32, y as u32, Rgba([mapped[0], mapped[1], mapped[2], pixel[3]]));
            let diff = [
                (adjusted[0] as f64 - mapped[0] as f64) * strength,
                (adjusted[1] as f64 - mapped[1] as f64) * strength,
                (adjusted[2] as f64 - mapped[2] as f64) * strength,
            ];
            for (dx, dy, weight) in taps {
                let nx = x + dx;
                let ny = y + dy;
                if nx >= 0 && ny >= 0 && nx < width && ny < height {
                    let target = &mut errors[ny as usize % row_count][nx as usize];
                    for channel in 0..3 {
                        target[channel] += diff[channel] * weight;
                    }
                }
            }
        }
        // This row is fully consumed; its buffer becomes the row `y + row_count`.
        errors[current].fill([0.0; 3]);
    }
}

fn bayer_matrix(size: usize) -> Vec<usize> {
    let mut matrix = vec![0usize];
    let mut current = 1;
    while current < size {
        let stride = current * 2;
        let mut next = vec![0usize; stride * stride];
        for y in 0..current {
            for x in 0..current {
                let value = matrix[y * current + x] * 4;
                next[(y * 2) * stride + x * 2] = value;
                next[(y * 2) * stride + x * 2 + 1] = value + 2;
                next[(y * 2 + 1) * stride + x * 2] = value + 3;
                next[(y * 2 + 1) * stride + x * 2 + 1] = value + 1;
            }
        }
        matrix = next;
        current = stride;
    }
    matrix
}

// ---------------------------------------------------------------------------------------------
// Image editing
// ---------------------------------------------------------------------------------------------

fn filter_from_name(name: &str) -> FilterType {
    match name {
        "nearest" | "pixel" => FilterType::Nearest,
        "bilinear" | "linear" => FilterType::Triangle,
        "lanczos" | "lanczos3" => FilterType::Lanczos3,
        "catmullrom" | "cubic" => FilterType::CatmullRom,
        "gaussian" => FilterType::Gaussian,
        _ => FilterType::Triangle,
    }
}

/// One whole-pixel dimension argument: absent is `None`, but a value that is not a
/// non-negative integer is an error instead of being silently ignored or truncated.
fn optional_dimension(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a whole number of pixels, not {value}")),
    }
}

/// The target size of a resize call, validated with u64 math: nothing is truncated and the
/// 64 MP canvas cap applies to the result like it does everywhere else.
fn resize_size(image: &RgbaImage, args: &Value) -> Result<(u32, u32), String> {
    let (width, height) = match (optional_dimension(args, "width")?, optional_dimension(args, "height")?) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) => {
            let ratio = image.height() as f64 / image.width() as f64;
            (width, (width as f64 * ratio).round().max(1.0) as u64)
        }
        (None, Some(height)) => {
            let ratio = image.width() as f64 / image.height() as f64;
            ((height as f64 * ratio).round().max(1.0) as u64, height)
        }
        (None, None) => {
            let scale = args.get("scale").ok_or("resize needs width, height or scale")?;
            let scale = scale.as_f64().ok_or("'scale' must be a number")?;
            if !scale.is_finite() || scale <= 0.0 {
                return Err(format!("'scale' must be a positive number, not {scale}"));
            }
            (
                (image.width() as f64 * scale).round().max(1.0) as u64,
                (image.height() as f64 * scale).round().max(1.0) as u64,
            )
        }
    };
    checked_canvas(width, height)
}

pub fn resize(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let (width, height) = resize_size(&image, args)?;
    let filter = filter_from_name(optional_str(args, "filter").unwrap_or("bilinear"));
    let resized = image::imageops::resize(&image, width, height, filter);
    save_image(&resized, &output)?;
    finish(args, &output, &resized, &[format!("from {}x{}", image.width(), image.height())], Value::Null)
}

/// The crop rectangle, checked against the image: a rectangle that sticks out (or a negative
/// edge) is an error, not silently clamped to a 1x1 crop.
fn crop_area(image_width: u32, image_height: u32, x: i64, y: i64, width: i64, height: i64) -> Result<(u32, u32, u32, u32), String> {
    if width <= 0 || height <= 0 {
        return Err(format!("crop width and height must be positive, not {width}x{height}"));
    }
    let right = x.checked_add(width).ok_or("the crop rectangle is too large")?;
    let bottom = y.checked_add(height).ok_or("the crop rectangle is too large")?;
    if x < 0 || y < 0 || right > image_width as i64 || bottom > image_height as i64 {
        return Err(format!(
            "the crop {width}x{height} at {x},{y} does not fit the {image_width}x{image_height} image"
        ));
    }
    Ok((x as u32, y as u32, width as u32, height as u32))
}

pub fn crop(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let (x, y, width, height) = crop_area(
        image.width(),
        image.height(),
        required_i64(args, "x")?,
        required_i64(args, "y")?,
        required_i64(args, "width")?,
        required_i64(args, "height")?,
    )?;
    let cropped = image::imageops::crop_imm(&image, x, y, width, height).to_image();
    save_image(&cropped, &output)?;
    finish(args, &output, &cropped, &[format!("cropped at {x},{y}")], Value::Null)
}

pub fn rotate(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let degrees = required_f64(args, "degrees")?;
    let normalized = degrees.rem_euclid(360.0);
    let exact = (normalized / 90.0).round() as i64 % 4;
    let rotated = if (normalized - exact as f64 * 90.0).abs() < 1e-6 {
        match exact {
            1 => image::imageops::rotate90(&image), // 90 clockwise
            2 => image::imageops::rotate180(&image),
            3 => image::imageops::rotate270(&image), // 270 clockwise
            _ => image.clone(),
        }
    } else {
        let expand = optional_bool(args, "expand", true);
        let background = optional_color(args, "background", Rgba([0, 0, 0, 0]))?;
        let filter = filter_from_name(optional_str(args, "filter").unwrap_or("bilinear"));
        rotate_arbitrary(&image, degrees, expand, background, filter)?
    };
    save_image(&rotated, &output)?;
    finish(args, &output, &rotated, &[format!("{degrees} degrees")], Value::Null)
}

fn rotate_arbitrary(image: &RgbaImage, degrees: f64, expand: bool, background: Rgba<u8>, filter: FilterType) -> Result<RgbaImage, String> {
    if !degrees.is_finite() {
        return Err("degrees must be a finite number".into());
    }
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    let (width, height) = (image.width() as f64, image.height() as f64);
    let (out_width, out_height) = if expand {
        // The rotated bounding box, validated before it is allocated: a canvas cap instead of
        // a saturating cast to u32.
        let w = (width * cos.abs() + height * sin.abs()).ceil().max(1.0);
        let h = (width * sin.abs() + height * cos.abs()).ceil().max(1.0);
        checked_canvas(w as u64, h as u64)?
    } else {
        (image.width(), image.height())
    };
    let source_cx = width / 2.0;
    let source_cy = height / 2.0;
    let target_cx = out_width as f64 / 2.0;
    let target_cy = out_height as f64 / 2.0;
    let mut output = RgbaImage::from_pixel(out_width, out_height, background);
    let sample = |x: f64, y: f64| -> Rgba<u8> {
        match filter {
            FilterType::Nearest => {
                let sx = x.floor() as i64;
                let sy = y.floor() as i64;
                if sx < 0 || sy < 0 || sx >= image.width() as i64 || sy >= image.height() as i64 {
                    background
                } else {
                    *image.get_pixel(sx as u32, sy as u32)
                }
            }
            _ => {
                let x0 = x.floor() as i64;
                let y0 = y.floor() as i64;
                let fx = x - x0 as f64;
                let fy = y - y0 as f64;
                let fetch = |px: i64, py: i64| -> [f64; 4] {
                    if px < 0 || py < 0 || px >= image.width() as i64 || py >= image.height() as i64 {
                        [background[0] as f64, background[1] as f64, background[2] as f64, background[3] as f64]
                    } else {
                        let pixel = image.get_pixel(px as u32, py as u32);
                        [pixel[0] as f64, pixel[1] as f64, pixel[2] as f64, pixel[3] as f64]
                    }
                };
                let c00 = fetch(x0, y0);
                let c10 = fetch(x0 + 1, y0);
                let c01 = fetch(x0, y0 + 1);
                let c11 = fetch(x0 + 1, y0 + 1);
                let mut color = [0u8; 4];
                for channel in 0..4 {
                    let top = c00[channel] * (1.0 - fx) + c10[channel] * fx;
                    let bottom = c01[channel] * (1.0 - fx) + c11[channel] * fx;
                    color[channel] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
                }
                Rgba(color)
            }
        }
    };
    for y in 0..out_height {
        for x in 0..out_width {
            let dx = x as f64 + 0.5 - target_cx;
            let dy = y as f64 + 0.5 - target_cy;
            let sx = dx * cos + dy * sin + source_cx;
            let sy = -dx * sin + dy * cos + source_cy;
            output.put_pixel(x, y, sample(sx, sy));
        }
    }
    Ok(output)
}

fn flip_image(image: &RgbaImage, direction: &str) -> Result<RgbaImage, String> {
    Ok(match one_of("flip direction", direction, &["horizontal", "vertical", "both"])? {
        "vertical" => image::imageops::flip_vertical(image),
        "both" => image::imageops::flip_vertical(&image::imageops::flip_horizontal(image)),
        _ => image::imageops::flip_horizontal(image),
    })
}

pub fn flip(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let direction = optional_str(args, "direction").unwrap_or("horizontal");
    let flipped = flip_image(&image, direction)?;
    save_image(&flipped, &output)?;
    finish(args, &output, &flipped, &[format!("flipped {direction}")], Value::Null)
}

fn blend_channel(mode: &str, base: f64, overlay: f64) -> f64 {
    match mode {
        "multiply" => base * overlay / 255.0,
        "screen" => 255.0 - (255.0 - base) * (255.0 - overlay) / 255.0,
        "overlay" => {
            if base < 128.0 {
                2.0 * base * overlay / 255.0
            } else {
                255.0 - 2.0 * (255.0 - base) * (255.0 - overlay) / 255.0
            }
        }
        "add" => (base + overlay).min(255.0),
        "subtract" => (base - overlay).max(0.0),
        "difference" => (base - overlay).abs(),
        "darken" => base.min(overlay),
        "lighten" => base.max(overlay),
        _ => overlay,
    }
}

fn map_rgb(image: &RgbaImage, map: impl Fn(f64, f64, f64) -> (f64, f64, f64)) -> RgbaImage {
    let mut output = image.clone();
    for pixel in output.pixels_mut() {
        if pixel[3] == 0 {
            continue;
        }
        let (r, g, b) = map(pixel[0] as f64, pixel[1] as f64, pixel[2] as f64);
        pixel[0] = r.round().clamp(0.0, 255.0) as u8;
        pixel[1] = g.round().clamp(0.0, 255.0) as u8;
        pixel[2] = b.round().clamp(0.0, 255.0) as u8;
    }
    output
}

fn box_blur(image: &RgbaImage, radius: u32) -> RgbaImage {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let radius = radius.max(1) as usize;
    // Premultiplied color so transparent pixels do not darken their neighbours.
    let mut source: Vec<[f32; 4]> = image
        .pixels()
        .map(|pixel| {
            let alpha = pixel[3] as f32;
            [
                pixel[0] as f32 * alpha / 255.0,
                pixel[1] as f32 * alpha / 255.0,
                pixel[2] as f32 * alpha / 255.0,
                alpha,
            ]
        })
        .collect();
    // One line at a time instead of a second full-size buffer: at 64 MP a [f32; 4] plane is a
    // gigabyte, and the line is written back only after the whole line is read.
    let mut line = vec![[0f32; 4]; width.max(height)];
    for horizontal in [true, false] {
        let (lines, length) = if horizontal { (height, width) } else { (width, height) };
        for line_index in 0..lines {
            let at = |position: usize| if horizontal { line_index * width + position } else { position * width + line_index };
            let clamp = |position: i64| position.clamp(0, length as i64 - 1) as usize;
            let mut sum = [0f32; 4];
            let mut count = 0f32;
            for offset in -(radius as i64)..=(radius as i64) {
                let entry = source[at(clamp(offset))];
                for channel in 0..4 {
                    sum[channel] += entry[channel];
                }
                count += 1.0;
            }
            for position in 0..length {
                line[position] = [sum[0] / count, sum[1] / count, sum[2] / count, sum[3] / count];
                let remove = source[at(clamp(position as i64 - radius as i64))];
                let add = source[at(clamp(position as i64 + radius as i64 + 1))];
                for channel in 0..4 {
                    sum[channel] += add[channel] - remove[channel];
                }
            }
            for position in 0..length {
                source[at(position)] = line[position];
            }
        }
    }
    let mut output = RgbaImage::new(image.width(), image.height());
    for (index, pixel) in output.pixels_mut().enumerate() {
        let value = source[index];
        let alpha = value[3];
        pixel[3] = alpha.round().clamp(0.0, 255.0) as u8;
        if alpha > 0.0 {
            for channel in 0..3 {
                pixel[channel] = (value[channel] * 255.0 / alpha).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    output
}

fn convolve_luminance(image: &RgbaImage, kernel: &[[f64; 3]; 3], offset: f64) -> RgbaImage {
    let (width, height) = (image.width() as i64, image.height() as i64);
    let mut output = image.clone();
    let luminance = |x: i64, y: i64| -> f64 {
        if x < 0 || y < 0 || x >= width || y >= height {
            return 0.0;
        }
        let pixel = image.get_pixel(x as u32, y as u32);
        (0.2126 * pixel[0] as f64 + 0.7152 * pixel[1] as f64 + 0.0722 * pixel[2] as f64) * (pixel[3] as f64 / 255.0)
    };
    for y in 0..height {
        for x in 0..width {
            let mut sum = offset;
            for (ky, row) in kernel.iter().enumerate() {
                for (kx, weight) in row.iter().enumerate() {
                    sum += weight * luminance(x + kx as i64 - 1, y + ky as i64 - 1);
                }
            }
            let pixel = output.get_pixel_mut(x as u32, y as u32);
            let value = sum.round().clamp(0.0, 255.0) as u8;
            pixel[0] = value;
            pixel[1] = value;
            pixel[2] = value;
        }
    }
    output
}

fn sobel_edges(image: &RgbaImage) -> RgbaImage {
    let (width, height) = (image.width() as i64, image.height() as i64);
    let mut output = image.clone();
    let luminance = |x: i64, y: i64| -> f64 {
        if x < 0 || y < 0 || x >= width || y >= height {
            return 0.0;
        }
        let pixel = image.get_pixel(x as u32, y as u32);
        0.2126 * pixel[0] as f64 + 0.7152 * pixel[1] as f64 + 0.0722 * pixel[2] as f64
    };
    const GX: [[f64; 3]; 3] = [[-1.0, 0.0, 1.0], [-2.0, 0.0, 2.0], [-1.0, 0.0, 1.0]];
    const GY: [[f64; 3]; 3] = [[-1.0, -2.0, -1.0], [0.0, 0.0, 0.0], [1.0, 2.0, 1.0]];
    for y in 0..height {
        for x in 0..width {
            let mut gx = 0.0;
            let mut gy = 0.0;
            for ky in 0..3 {
                for kx in 0..3 {
                    let value = luminance(x + kx as i64 - 1, y + ky as i64 - 1);
                    gx += value * GX[ky][kx];
                    gy += value * GY[ky][kx];
                }
            }
            let magnitude = (gx * gx + gy * gy).sqrt().clamp(0.0, 255.0) as u8;
            let pixel = output.get_pixel_mut(x as u32, y as u32);
            pixel[0] = magnitude;
            pixel[1] = magnitude;
            pixel[2] = magnitude;
        }
    }
    output
}

fn rgb_to_hsv(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let hue = if delta <= 1e-9 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / delta) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    let saturation = if max <= 1e-9 { 0.0 } else { delta / max };
    (hue.rem_euclid(360.0), saturation, max)
}

fn hsv_to_rgb(hue: f64, saturation: f64, value: f64) -> (f64, f64, f64) {
    let c = value * saturation;
    let h = hue.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = value - c;
    ((r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0)
}

fn hue_rotate(image: &RgbaImage, degrees: f64) -> RgbaImage {
    map_rgb(image, |r, g, b| {
        let (hue, saturation, value) = rgb_to_hsv(r, g, b);
        hsv_to_rgb(hue + degrees, saturation, value)
    })
}

fn pixelate(image: &RgbaImage, block: u32) -> RgbaImage {
    let block = block.max(1);
    let mut output = image.clone();
    for by in (0..image.height()).step_by(block as usize) {
        for bx in (0..image.width()).step_by(block as usize) {
            let mut sum = [0f64; 4];
            let mut count = 0f64;
            for y in by..(by + block).min(image.height()) {
                for x in bx..(bx + block).min(image.width()) {
                    let pixel = image.get_pixel(x, y);
                    let alpha = pixel[3] as f64;
                    sum[0] += pixel[0] as f64 * alpha;
                    sum[1] += pixel[1] as f64 * alpha;
                    sum[2] += pixel[2] as f64 * alpha;
                    sum[3] += alpha;
                    count += 1.0;
                }
            }
            let average = if sum[3] > 0.0 {
                Rgba([
                    (sum[0] / sum[3]).round() as u8,
                    (sum[1] / sum[3]).round() as u8,
                    (sum[2] / sum[3]).round() as u8,
                    (sum[3] / count).round() as u8,
                ])
            } else {
                Rgba([0, 0, 0, 0])
            };
            for y in by..(by + block).min(image.height()) {
                for x in bx..(bx + block).min(image.width()) {
                    output.put_pixel(x, y, average);
                }
            }
        }
    }
    output
}

fn noise(image: &RgbaImage, amount: f64, match_luminance: bool) -> RgbaImage {
    let seed = 0x9e37u32;
    // With `match`, the amplitude follows the local brightness of the base image: dark areas
    // stay calm, bright areas get the full amount (instead of uniform white noise everywhere).
    let local_luminance = |x: u32, y: u32| -> f64 {
        let mut sum = 0.0;
        let mut count = 0.0;
        for dy in -1i64..=1 {
            for dx in -1i64..=1 {
                let nx = x as i64 + dx;
                let ny = y as i64 + dy;
                if nx < 0 || ny < 0 || nx >= image.width() as i64 || ny >= image.height() as i64 {
                    continue;
                }
                let pixel = image.get_pixel(nx as u32, ny as u32);
                sum += 0.2126 * pixel[0] as f64 + 0.7152 * pixel[1] as f64 + 0.0722 * pixel[2] as f64;
                count += 1.0;
            }
        }
        if count > 0.0 {
            sum / count
        } else {
            0.0
        }
    };
    let mut output = image.clone();
    for (x, y, pixel) in output.enumerate_pixels_mut() {
        if pixel[3] == 0 {
            continue;
        }
        let hash = |value: u32| {
            let mut h = value.wrapping_mul(0x9e37_79b1) ^ seed;
            h ^= h >> 15;
            h = h.wrapping_mul(0x85eb_ca6b);
            h ^= h >> 13;
            h
        };
        let random = (hash(x.wrapping_add(hash(y))) as f64 / u32::MAX as f64) * 2.0 - 1.0;
        let amplitude = if match_luminance { amount * (local_luminance(x, y) / 255.0) } else { amount };
        let delta = random * amplitude;
        for channel in 0..3 {
            pixel[channel] = (pixel[channel] as f64 + delta).round().clamp(0.0, 255.0) as u8;
        }
    }
    output
}

pub fn effect(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let name = optional_str(args, "effect").unwrap_or("blur");
    let amount = args.get("amount").and_then(Value::as_f64);
    let radius = optional_u32(args, "radius", 2).clamp(1, 128);
    let match_luminance = optional_bool(args, "match", false);
    let mask = Mask::from_args(&image, args)?;
    let mut result = match name {
        "blur" => box_blur(&image, radius),
        "sharpen" => {
            let blurred = box_blur(&image, radius.max(1));
            let strength = amount.unwrap_or(1.0).clamp(0.0, 4.0);
            let mut output = image.clone();
            for (pixel, blur) in output.pixels_mut().zip(blurred.pixels()) {
                if pixel[3] == 0 {
                    continue;
                }
                for channel in 0..3 {
                    pixel[channel] = (pixel[channel] as f64 + strength * (pixel[channel] as f64 - blur[channel] as f64))
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            }
            output
        }
        "emboss" => convolve_luminance(&image, &[[-2.0, -1.0, 0.0], [-1.0, 1.0, 1.0], [0.0, 1.0, 2.0]], 128.0),
        "edge" => sobel_edges(&image),
        "grayscale" => map_rgb(&image, |r, g, b| {
            let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            (luminance, luminance, luminance)
        }),
        "invert" => map_rgb(&image, |r, g, b| (255.0 - r, 255.0 - g, 255.0 - b)),
        "sepia" => map_rgb(&image, |r, g, b| {
            (
                0.393 * r + 0.769 * g + 0.189 * b,
                0.349 * r + 0.686 * g + 0.168 * b,
                0.272 * r + 0.534 * g + 0.131 * b,
            )
        }),
        "posterize" => {
            let levels = amount.unwrap_or(4.0).clamp(2.0, 64.0);
            map_rgb(&image, move |r, g, b| {
                let quantize = |value: f64| (value / 255.0 * (levels - 1.0)).round() / (levels - 1.0) * 255.0;
                (quantize(r), quantize(g), quantize(b))
            })
        }
        "threshold" => {
            let level = amount.unwrap_or(128.0).clamp(0.0, 255.0);
            map_rgb(&image, move |r, g, b| {
                let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let value = if luminance >= level { 255.0 } else { 0.0 };
                (value, value, value)
            })
        }
        "brightness" => {
            let delta = amount.unwrap_or(32.0);
            map_rgb(&image, move |r, g, b| (r + delta, g + delta, b + delta))
        }
        "contrast" => {
            let factor = 1.0 + amount.unwrap_or(0.5);
            map_rgb(&image, move |r, g, b| {
                ((r - 128.0) * factor + 128.0, (g - 128.0) * factor + 128.0, (b - 128.0) * factor + 128.0)
            })
        }
        "saturation" => {
            let factor = amount.unwrap_or(1.5).max(0.0);
            map_rgb(&image, move |r, g, b| {
                let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                (
                    luminance + (r - luminance) * factor,
                    luminance + (g - luminance) * factor,
                    luminance + (b - luminance) * factor,
                )
            })
        }
        "hue" => hue_rotate(&image, amount.unwrap_or(90.0)),
        "noise" => noise(&image, amount.unwrap_or(24.0), match_luminance),
        "pixelate" => pixelate(&image, radius),
        other => {
            return Err(format!(
                "unknown effect '{other}' (blur, sharpen, emboss, edge, grayscale, invert, sepia, posterize, threshold, brightness, contrast, saturation, hue, noise, pixelate)"
            ))
        }
    };
    if let Some(mask) = &mask {
        for (x, y, pixel) in result.enumerate_pixels_mut() {
            if !mask.contains(x, y) {
                *pixel = *image.get_pixel(x, y);
            }
        }
    }
    save_image(&result, &output)?;
    finish(args, &output, &result, &[format!("{name} effect")], Value::Null)
}

pub fn composite(args: &Value) -> Result<ToolOutput, String> {    let (base_input, mut base) = load_image(required_str(args, "base")?)?;
    let output = output_path(args, &base_input)?;
    let (_, overlay) = load_image(required_str(args, "overlay")?)?;
    let x = optional_i64(args, "x", 0);
    let y = optional_i64(args, "y", 0);
    let opacity = optional_f64(args, "opacity", 1.0).clamp(0.0, 1.0);
    let mode = one_of(
        "blend mode",
        optional_str(args, "blend").unwrap_or("normal"),
        &["normal", "multiply", "screen", "overlay", "add", "subtract", "difference", "darken", "lighten"],
    )?;
    for oy in 0..overlay.height() as i64 {
        for ox in 0..overlay.width() as i64 {
            let source = *overlay.get_pixel(ox as u32, oy as u32);
            if source[3] == 0 {
                continue;
            }
            let (tx, ty) = (x + ox, y + oy);
            if tx < 0 || ty < 0 || tx >= base.width() as i64 || ty >= base.height() as i64 {
                continue;
            }
            let destination = *base.get_pixel(tx as u32, ty as u32);
            let mut blended = source;
            for channel in 0..3 {
                blended[channel] = blend_channel(mode, destination[channel] as f64, source[channel] as f64)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            blend_pixel(&mut base, tx, ty, blended, opacity as f32);
        }
    }
    save_image(&base, &output)?;
    finish(args, &output, &base, &[format!("{mode} composite")], Value::Null)
}

// ---------------------------------------------------------------------------------------------
// Stamping, inpainting and comparison
// ---------------------------------------------------------------------------------------------

fn image_arg<'a>(args: &'a Value, keys: &[&str]) -> Result<&'a str, String> {
    for key in keys {
        if let Some(value) = optional_str(args, key) {
            return Ok(value);
        }
    }
    Err(format!("missing '{}'", keys.first().copied().unwrap_or("path")))
}

/// Paste `sprite` at `x, y`, scaled and rotated with nearest-neighbour sampling (a sprite stays
/// crisp), optionally flipped and clipped by a mask. The sprite's rotated bounding box starts
/// at `x, y`.
#[allow(clippy::too_many_arguments)]
fn stamp_onto(
    base: &mut RgbaImage,
    sprite: &RgbaImage,
    x: i64,
    y: i64,
    scale: f64,
    degrees: f64,
    flip_x: bool,
    flip_y: bool,
    opacity: f32,
    mask: Option<&Mask>,
) {
    if sprite.width() == 0 || sprite.height() == 0 || !scale.is_finite() || scale <= 0.0 || !degrees.is_finite() {
        return;
    }
    let scaled_width = sprite.width() as f64 * scale;
    let scaled_height = sprite.height() as f64 * scale;
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    let half = (scaled_width / 2.0, scaled_height / 2.0);
    let corners = [(-half.0, -half.1), (half.0, -half.1), (half.0, half.1), (-half.0, half.1)];
    let mut min = (f64::INFINITY, f64::INFINITY);
    let mut max = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (corner_x, corner_y) in corners {
        let rotated_x = corner_x * cos - corner_y * sin;
        let rotated_y = corner_x * sin + corner_y * cos;
        min = (min.0.min(rotated_x), min.1.min(rotated_y));
        max = (max.0.max(rotated_x), max.1.max(rotated_y));
    }
    // A floating-point hair over an exact size (cos 90° is 6e-17, not 0) must not add a pixel.
    let box_width = (max.0 - min.0 - 1e-9).ceil().max(1.0);
    let box_height = (max.1 - min.1 - 1e-9).ceil().max(1.0);
    let center = (x as f64 + box_width / 2.0, y as f64 + box_height / 2.0);
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(box_width as i64).min(base.width() as i64);
    let y1 = y.saturating_add(box_height as i64).min(base.height() as i64);
    let sprite_width = sprite.width() as f64;
    let sprite_height = sprite.height() as f64;
    for py in y0..y1 {
        for px in x0..x1 {
            if let Some(mask) = mask {
                if !mask.contains(px as u32, py as u32) {
                    continue;
                }
            }
            let dx = px as f64 + 0.5 - center.0;
            let dy = py as f64 + 0.5 - center.1;
            // Walk backwards through the transform to find the sprite pixel under this one.
            let rotated_x = dx * cos + dy * sin;
            let rotated_y = -dx * sin + dy * cos;
            let sample_x = rotated_x / scale + sprite_width / 2.0;
            let sample_y = rotated_y / scale + sprite_height / 2.0;
            if sample_x < 0.0 || sample_y < 0.0 || sample_x >= sprite_width || sample_y >= sprite_height {
                continue;
            }
            let mut source_x = sample_x.floor() as i64;
            let mut source_y = sample_y.floor() as i64;
            if flip_x {
                source_x = sprite.width() as i64 - 1 - source_x;
            }
            if flip_y {
                source_y = sprite.height() as i64 - 1 - source_y;
            }
            if source_x < 0 || source_y < 0 || source_x >= sprite.width() as i64 || source_y >= sprite.height() as i64 {
                continue;
            }
            let color = *sprite.get_pixel(source_x as u32, source_y as u32);
            if color[3] == 0 {
                continue;
            }
            blend_pixel(base, px, py, color, opacity);
        }
    }
}

pub fn stamp(args: &Value) -> Result<ToolOutput, String> {
    let (input, mut image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let (_, sprite) = load_image(image_arg(args, &["sprite", "stamp", "overlay", "source"])?)?;
    let x = optional_i64(args, "x", 0);
    let y = optional_i64(args, "y", 0);
    let scale = optional_f64(args, "scale", 1.0).clamp(0.0001, 256.0);
    let degrees = args.get("rotation").or_else(|| args.get("degrees")).and_then(Value::as_f64).unwrap_or(0.0);
    let (flip_x, flip_y) = match args.get("flip") {
        Some(Value::Bool(value)) => (*value, false),
        Some(Value::String(direction)) => match direction.as_str() {
            "vertical" => (false, true),
            "both" => (true, true),
            _ => (true, false),
        },
        _ => (optional_bool(args, "flip_x", false), optional_bool(args, "flip_y", false)),
    };
    let opacity = optional_f64(args, "opacity", 1.0).clamp(0.0, 1.0) as f32;
    let mask = Mask::from_args(&image, args)?;
    stamp_onto(&mut image, &sprite, x, y, scale, degrees, flip_x, flip_y, opacity, mask.as_ref());
    save_image(&image, &output)?;
    finish(args, &output, &image, &[format!("stamped sprite at {x},{y}")], Value::Null)
}

/// Fill the masked pixels by diffusion from the known border, or copy them from `source`.
fn inpaint_image(image: &RgbaImage, mask: &Mask, source: Option<&RgbaImage>, iterations: u32) -> RgbaImage {
    let mut output = image.clone();
    if let Some(source) = source {
        for y in 0..image.height() {
            for x in 0..image.width() {
                if mask.contains(x, y) && x < source.width() && y < source.height() {
                    output.put_pixel(x, y, *source.get_pixel(x, y));
                }
            }
        }
        return output;
    }
    let width = image.width() as i64;
    let height = image.height() as i64;
    // A mask covering everything has no border: fall back to the image average.
    let mut average = [0f64; 4];
    let mut average_count = 0f64;
    for (x, y, pixel) in image.enumerate_pixels() {
        if mask.contains(x, y) {
            continue;
        }
        for channel in 0..4 {
            average[channel] += pixel[channel] as f64;
        }
        average_count += 1.0;
    }
    if average_count == 0.0 {
        for pixel in image.pixels() {
            for channel in 0..4 {
                average[channel] += pixel[channel] as f64;
            }
            average_count += 1.0;
        }
    }
    for channel in &mut average {
        *channel = if average_count > 0.0 { *channel / average_count } else { 0.0 };
    }
    // Seed every hole pixel from its known neighbours (or the average) before diffusing.
    for y in 0..height {
        for x in 0..width {
            if !mask.contains(x as u32, y as u32) {
                continue;
            }
            let mut sum = [0f64; 4];
            let mut count = 0f64;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= width || ny >= height || mask.contains(nx as u32, ny as u32) {
                        continue;
                    }
                    let pixel = image.get_pixel(nx as u32, ny as u32);
                    for channel in 0..4 {
                        sum[channel] += pixel[channel] as f64;
                    }
                    count += 1.0;
                }
            }
            let values = if count > 0.0 {
                [sum[0] / count, sum[1] / count, sum[2] / count, sum[3] / count]
            } else {
                average
            };
            output.put_pixel(
                x as u32,
                y as u32,
                Rgba([
                    values[0].round().clamp(0.0, 255.0) as u8,
                    values[1].round().clamp(0.0, 255.0) as u8,
                    values[2].round().clamp(0.0, 255.0) as u8,
                    values[3].round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    // Jacobi-style averaging: each pass smooths the hole a little further in from its border.
    for _ in 0..iterations {
        let previous = output.clone();
        for y in 0..height {
            for x in 0..width {
                if !mask.contains(x as u32, y as u32) {
                    continue;
                }
                let mut sum = [0f64; 4];
                let mut count = 0f64;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let (nx, ny) = (x + dx, y + dy);
                        if nx < 0 || ny < 0 || nx >= width || ny >= height {
                            continue;
                        }
                        let pixel = previous.get_pixel(nx as u32, ny as u32);
                        for channel in 0..4 {
                            sum[channel] += pixel[channel] as f64;
                        }
                        count += 1.0;
                    }
                }
                if count > 0.0 {
                    output.put_pixel(
                        x as u32,
                        y as u32,
                        Rgba([
                            (sum[0] / count).round().clamp(0.0, 255.0) as u8,
                            (sum[1] / count).round().clamp(0.0, 255.0) as u8,
                            (sum[2] / count).round().clamp(0.0, 255.0) as u8,
                            (sum[3] / count).round().clamp(0.0, 255.0) as u8,
                        ]),
                    );
                }
            }
        }
    }
    output
}

pub fn inpaint(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = output_path(args, &input)?;
    let mask = Mask::from_args(&image, args)?.ok_or("inpaint needs a region, mask or mask_from")?;
    let iterations = optional_u32(args, "iterations", 64).min(1024);
    let source = match optional_str(args, "source") {
        Some(path) => Some(load_image(path)?.1),
        None => None,
    };
    let result = inpaint_image(&image, &mask, source.as_ref(), iterations);
    save_image(&result, &output)?;
    finish(
        args,
        &output,
        &result,
        &[format!("inpainted {} pixels", mask.count())],
        json!({ "pixels": mask.count(), "iterations": iterations, "fromSource": source.is_some() }),
    )
}

/// Pixel count, bounds and dominant colors of a mask over an image.
fn color_statistics(image: &RgbaImage, mask: &Mask, top: usize) -> (usize, Option<[u32; 4]>, Vec<([u8; 4], u64)>) {
    let mut histogram: HashMap<[u8; 4], u64> = HashMap::new();
    let mut pixels = 0usize;
    for y in 0..image.height() {
        for x in 0..image.width() {
            if !mask.contains(x, y) {
                continue;
            }
            pixels += 1;
            *histogram.entry(image.get_pixel(x, y).0).or_default() += 1;
        }
    }
    let mut colors: Vec<([u8; 4], u64)> = histogram.into_iter().collect();
    colors.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    colors.truncate(top.max(1));
    (pixels, mask.bounds(), colors)
}

pub fn select_color(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let mask = match Mask::from_args(&image, args)? {
        Some(mask) => mask,
        None => {
            // No region/mask wrapper: the top-level color criteria are the spec.
            let base = Mask::from_predicate(&image, |_| true)?;
            base.color(&image, args.get("mask").unwrap_or(args))?
        }
    };
    let top = optional_u32(args, "top", 8).clamp(1, 64) as usize;
    let (pixels, bounds, colors) = color_statistics(&image, &mask, top);
    let mut mask_output = Value::Null;
    if let Some(path) = optional_str(args, "mask_output").or_else(|| optional_str(args, "output_mask")) {
        let path = paths::resolve(path)?;
        let mut mask_image = RgbaImage::new(image.width(), image.height());
        for (x, y, pixel) in mask_image.enumerate_pixels_mut() {
            if mask.contains(x, y) {
                *pixel = Rgba([255, 255, 255, 255]);
            }
        }
        save_image(&mask_image, &path)?;
        mask_output = json!(path.display().to_string());
    }
    let structured = json!({
        "path": input.display().to_string(),
        "width": image.width(),
        "height": image.height(),
        "pixels": pixels,
        "bounds": bounds.map(|[x, y, width, height]| json!({ "x": x, "y": y, "width": width, "height": height })).unwrap_or(Value::Null),
        "dominantColors": colors.iter().map(|(color, count)| json!({ "color": color_to_hex(Rgba(*color)), "pixels": count })).collect::<Vec<_>>(),
        "mask": mask_output,
    });
    Ok(ToolOutput::text(format!("{pixels} pixels selected in {}", input.display())).with_structured(structured))
}

struct DiffStats {
    mean: [f64; 4],
    max: [u8; 4],
    changed: u64,
    compared: u64,
}

fn diff_images(a: &RgbaImage, b: &RgbaImage, tolerance: u8) -> DiffStats {
    let width = a.width().min(b.width());
    let height = a.height().min(b.height());
    let mut sum = [0f64; 4];
    let mut max = [0u8; 4];
    let mut changed = 0u64;
    for y in 0..height {
        for x in 0..width {
            let (pixel_a, pixel_b) = (a.get_pixel(x, y), b.get_pixel(x, y));
            let mut pixel_changed = false;
            for channel in 0..4 {
                let difference = pixel_a[channel].abs_diff(pixel_b[channel]);
                sum[channel] += difference as f64;
                max[channel] = max[channel].max(difference);
                if difference > tolerance {
                    pixel_changed = true;
                }
            }
            if pixel_changed {
                changed += 1;
            }
        }
    }
    let compared = width as u64 * height as u64;
    let mean = if compared > 0 {
        [sum[0] / compared as f64, sum[1] / compared as f64, sum[2] / compared as f64, sum[3] / compared as f64]
    } else {
        [0.0; 4]
    };
    DiffStats { mean, max, changed, compared }
}

/// A changed pixel is red (brighter for a bigger difference); unchanged pixels stay transparent.
fn diff_visual(a: &RgbaImage, b: &RgbaImage, tolerance: u8) -> RgbaImage {
    let width = a.width().min(b.width());
    let height = a.height().min(b.height());
    let mut output = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let (pixel_a, pixel_b) = (a.get_pixel(x, y), b.get_pixel(x, y));
            let difference = (0..4).map(|channel| pixel_a[channel].abs_diff(pixel_b[channel])).max().unwrap_or(0);
            if difference > tolerance {
                output.put_pixel(x, y, Rgba([255, 255u8.saturating_sub(difference), 255u8.saturating_sub(difference), 255]));
            }
        }
    }
    output
}

pub fn diff(args: &Value) -> Result<ToolOutput, String> {
    let (path_a, a) = load_image(image_arg(args, &["a", "first", "base", "path"])?)?;
    let (path_b, b) = load_image(image_arg(args, &["b", "second", "other", "compare"])?)?;
    let tolerance = optional_u32(args, "tolerance", 0).min(255) as u8;
    let stats = diff_images(&a, &b, tolerance);
    let mut visualization = Value::Null;
    if let Some(path) = optional_str(args, "output") {
        let path = paths::resolve(path)?;
        save_image(&diff_visual(&a, &b, tolerance), &path)?;
        visualization = json!(path.display().to_string());
    }
    let average = stats.mean.iter().sum::<f64>() / 4.0;
    let percent = if stats.compared > 0 { stats.changed as f64 * 100.0 / stats.compared as f64 } else { 0.0 };
    let structured = json!({
        "a": path_a.display().to_string(),
        "b": path_b.display().to_string(),
        "sameSize": a.width() == b.width() && a.height() == b.height(),
        "comparedPixels": stats.compared,
        "changedPixels": stats.changed,
        "changedPercent": (percent * 100.0).round() / 100.0,
        "meanDifference": (average * 100.0).round() / 100.0,
        "mean": stats.mean,
        "max": stats.max,
        "channels": {
            "r": { "mean": stats.mean[0], "max": stats.max[0] },
            "g": { "mean": stats.mean[1], "max": stats.max[1] },
            "b": { "mean": stats.mean[2], "max": stats.max[2] },
            "a": { "mean": stats.mean[3], "max": stats.max[3] },
        },
        "visualization": visualization,
    });
    Ok(ToolOutput::text(format!(
        "{} changed pixels ({percent:.2}%), mean difference {average:.2}",
        stats.changed
    ))
    .with_structured(structured))
}

pub fn analyze(args: &Value) -> Result<ToolOutput, String> {
    let (path, image) = load_image(required_str(args, "path")?)?;
    let top = optional_u32(args, "top", 8).clamp(1, 64) as usize;
    let mut histogram: HashMap<[u8; 4], u64> = HashMap::new();
    let mut opaque = 0u64;
    let mut translucent = 0u64;
    let mut transparent = 0u64;
    let mut min = (u32::MAX, u32::MAX);
    let mut max = (0u32, 0u32);
    let mut sum = [0f64; 3];
    for y in 0..image.height() {
        for x in 0..image.width() {
            let pixel = *image.get_pixel(x, y);
            *histogram.entry([pixel[0], pixel[1], pixel[2], pixel[3]]).or_default() += 1;
            match pixel[3] {
                0 => transparent += 1,
                255 => opaque += 1,
                _ => translucent += 1,
            }
            if pixel[3] > 0 {
                min = (min.0.min(x), min.1.min(y));
                max = (max.0.max(x), max.1.max(y));
                for channel in 0..3 {
                    sum[channel] += pixel[channel] as f64 * (pixel[3] as f64 / 255.0);
                }
            }
        }
    }
    let visible = opaque + translucent;
    let mut colors: Vec<([u8; 4], u64)> = histogram.into_iter().collect();
    colors.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let detected = detect_palette(&image);
    let average = if visible > 0 {
        [sum[0] / visible as f64, sum[1] / visible as f64, sum[2] / visible as f64]
    } else {
        [0.0, 0.0, 0.0]
    };
    let top_colors: Vec<Value> = colors
        .iter()
        .take(top)
        .map(|(color, count)| {
            json!({
                "color": color_to_hex(Rgba(*color)),
                "pixels": count,
                "percent": (*count as f64 / (image.width() as f64 * image.height() as f64) * 100.0 * 100.0).round() / 100.0,
            })
        })
        .collect();
    let bbox = if visible > 0 {
        json!({ "x": min.0, "y": min.1, "width": max.0 - min.0 + 1, "height": max.1 - min.1 + 1 })
    } else {
        Value::Null
    };
    let structured = json!({
        "path": path.display().to_string(),
        "width": image.width(),
        "height": image.height(),
        "uniqueColors": colors.len(),
        "opaquePixels": opaque,
        "translucentPixels": translucent,
        "transparentPixels": transparent,
        "boundingBox": bbox,
        "averageColor": format!("#{:02x}{:02x}{:02x}", average[0].round() as u8, average[1].round() as u8, average[2].round() as u8),
        "detectedPalette": detected,
        "topColors": top_colors,
    });
    let mut text = format!(
        "{}: {}x{}, {} unique colors, {:.1}% opaque",
        path.display(),
        image.width(),
        image.height(),
        colors.len(),
        // u64: a decoded image may be wider than u32 pixels squared.
        if image.width() as u64 * image.height() as u64 > 0 {
            (opaque as f64 + translucent as f64) * 100.0 / (image.width() as u64 * image.height() as u64) as f64
        } else {
            0.0
        }
    );
    if let Some(name) = &detected {
        text.push_str(&format!(", {name} palette"));
    }
    Ok(ToolOutput::text(text).with_structured(structured))
}

pub fn preview(args: &Value) -> Result<ToolOutput, String> {
    let (path, image) = load_image(required_str(args, "path")?)?;
    let scale = optional_u32(args, "scale", 1).clamp(1, 32);
    let max = optional_u32(args, "max_size", 1024).clamp(16, 4096);
    // Decide the shown size before allocating: the upscaled size, fitted into max_size.
    let desired_width = image.width() as u64 * scale as u64;
    let desired_height = image.height() as u64 * scale as u64;
    let longest = desired_width.max(desired_height);
    let (target_width, target_height) = if longest > max as u64 {
        let factor = max as f64 / longest as f64;
        ((desired_width as f64 * factor).round().max(1.0) as u64, (desired_height as f64 * factor).round().max(1.0) as u64)
    } else {
        (desired_width, desired_height)
    };
    let (target_width, target_height) = checked_canvas(target_width, target_height)?;
    // One resize straight to the target: no width * scale intermediate.
    let filter = if target_width >= image.width() && target_height >= image.height() {
        FilterType::Nearest
    } else {
        FilterType::Lanczos3
    };
    let mut shown = image::imageops::resize(&image, target_width, target_height, filter);
    let grid = optional_bool(args, "grid", false);
    if grid {
        let step = if scale > 1 { scale } else { 8 };
        let line = Rgba([255, 255, 255, 48]);
        for x in (step..shown.width()).step_by(step as usize) {
            for y in 0..shown.height() {
                let pixel = shown.get_pixel_mut(x, y);
                *pixel = Rgba([pixel[0] / 2 + line[0] / 2, pixel[1] / 2 + line[1] / 2, pixel[2] / 2 + line[2] / 2, pixel[3].max(96)]);
            }
        }
        for y in (step..shown.height()).step_by(step as usize) {
            for x in 0..shown.width() {
                let pixel = shown.get_pixel_mut(x, y);
                *pixel = Rgba([pixel[0] / 2 + line[0] / 2, pixel[1] / 2 + line[1] / 2, pixel[2] / 2 + line[2] / 2, pixel[3].max(96)]);
            }
        }
    }
    if let Some(background) = args.get("background").filter(|value| !value.is_null()) {
        let background = parse_color(background)?;
        let mut canvas = RgbaImage::from_pixel(shown.width(), shown.height(), background);
        image::imageops::overlay(&mut canvas, &shown, 0, 0);
        shown = canvas;
    } else if optional_bool(args, "checker", false) {
        let mut canvas = checkerboard(shown.width(), shown.height(), 8);
        image::imageops::overlay(&mut canvas, &shown, 0, 0);
        shown = canvas;
    }
    let png = encode_png(&shown)?;
    Ok(ToolOutput::text(format!(
        "{} ({}x{}), shown at {}x{}",
        path.display(),
        image.width(),
        image.height(),
        shown.width(),
        shown.height()
    ))
    .with_structured(json!({ "path": path.display().to_string(), "width": image.width(), "height": image.height() }))
    .with_image("image/png", png))
}

/// The extensions `save_image` can actually write - one list, so convert cannot accept a format
/// the writer does not have.
fn writable_extension(extension: &str) -> bool {
    matches!(extension, "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "webp")
}

/// One extension as a format, refusing what `save_image` cannot write (the image crate knows
/// more formats than this server does).
fn supported_format(extension: &str) -> Result<ImageFormat, String> {
    let extension = extension.trim_start_matches('.').to_ascii_lowercase();
    if !writable_extension(&extension) {
        return Err(format!("'.{extension}' is not a supported image extension (png, jpg, gif, bmp, ico, tif, webp)"));
    }
    ImageFormat::from_extension(&extension).ok_or_else(|| format!("unsupported image format: {extension}"))
}

/// The format of a convert call: the output extension decides, and a `format` that names a
/// different format is an error (aliases like jpg/jpeg and tif/tiff agree).
fn convert_format(requested: Option<&str>, extension: &str) -> Result<ImageFormat, String> {
    let by_extension = supported_format(extension)?;
    if let Some(format) = requested {
        match supported_format(format) {
            Ok(named) if named == by_extension => {}
            Ok(_) => {
                return Err(format!("format '{format}' and output extension '.{extension}' disagree - drop one or make them match"))
            }
            Err(error) => return Err(error),
        }
    }
    Ok(by_extension)
}

pub fn convert(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let requested = optional_str(args, "format").map(|format| format.trim_start_matches('.').to_ascii_lowercase());
    let output = match optional_str(args, "output") {
        Some(output) => paths::resolve(output)?,
        None => match &requested {
            Some(format) => {
                // A format is an extension, not a path fragment: with_extension would happily take
                // "png/../../evil.png" and leave the allowed roots without another check.
                supported_format(format)?;
                paths::resolve(&input.with_extension(format).to_string_lossy())?
            }
            None => return Err("convert needs output or format".into()),
        },
    };
    // The output extension decides the format; a `format` that disagrees is a typo, not an order.
    let extension = output.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let by_extension = convert_format(requested.as_deref(), &extension)
        .map_err(|error| format!("output '{}': {error}", output.display()))?;
    if by_extension == ImageFormat::Jpeg {
        if let Some(quality) = args.get("quality").and_then(Value::as_u64) {
            // The quality path writes the bytes itself, so it must take the snapshot save_image
            // would have taken - an overwritten file stays restorable.
            let _ = crate::media::history::snapshot(&output).ok();
            paths::ensure_parent(&output)?;
            let rgb = DynamicImage::ImageRgba8(image.clone()).to_rgb8();
            let mut bytes = Vec::new();
            JpegEncoder::new_with_quality(&mut bytes, quality.clamp(1, 100) as u8)
                .write_image(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8)
                .map_err(|error| error.to_string())?;
            std::fs::write(&output, bytes).map_err(|error| format!("could not write {}: {error}", output.display()))?;
            return finish(args, &output, &image, &[format!("jpeg quality {quality}")], Value::Null);
        }
    }
    save_image(&image, &output)?;
    finish(
        args,
        &output,
        &image,
        &[format!("converted from {}", input.extension().and_then(|value| value.to_str()).unwrap_or("?"))],
        Value::Null,
    )
}

/// The ICO entries the caller asked for: whole sizes 1..=256, deduplicated, at most 16. An
/// empty list used to write a header-only file that still reported success.
fn icon_sizes(args: &Value) -> Result<Vec<u32>, String> {
    let Some(value) = args.get("sizes").filter(|value| !value.is_null()) else {
        return Ok(vec![16, 24, 32, 48, 64, 128, 256]);
    };
    let items = value.as_array().ok_or("sizes must be an array of integers")?;
    let mut sizes: Vec<u32> = Vec::new();
    for item in items {
        let size = item.as_u64().ok_or_else(|| format!("icon size {item} is not a whole number"))?;
        if !(1..=256).contains(&size) {
            return Err(format!("icon size {size} is outside 1..256"));
        }
        if !sizes.contains(&(size as u32)) {
            sizes.push(size as u32);
        }
    }
    if sizes.is_empty() {
        return Err("sizes is empty - give at least one size between 1 and 256".into());
    }
    if sizes.len() > 16 {
        return Err(format!("{} icon sizes - at most 16 fit in one .ico", sizes.len()));
    }
    Ok(sizes)
}

/// The output of an ICO writer: only an .ico path may receive ICO bytes.
fn ico_output(output: &Path) -> Result<(), String> {
    let extension = output.extension().and_then(|value| value.to_str()).unwrap_or("");
    if !extension.eq_ignore_ascii_case("ico") {
        return Err(format!("an .ico needs an .ico path, not '{}'", output.display()));
    }
    Ok(())
}

pub fn icon(args: &Value) -> Result<ToolOutput, String> {
    let (input, image) = load_image(required_str(args, "path")?)?;
    let output = match optional_str(args, "output") {
        Some(output) => paths::resolve(output)?,
        None => input.with_extension("ico"),
    };
    ico_output(&output)?;
    let sizes = icon_sizes(args)?;
    let filter = filter_from_name(optional_str(args, "filter").unwrap_or("lanczos3"));
    let mut entries = Vec::new();
    for size in &sizes {
        let resized = image::imageops::resize(&image, *size, *size, filter);
        entries.push((*size, *size, encode_png(&resized)?));
    }
    write_ico(&entries, &output)?;
    finish(
        args,
        &output,
        &image,
        &[format!(
            "{} icon sizes: {} (source {}x{})",
            sizes.len(),
            sizes.iter().map(|size| size.to_string()).collect::<Vec<_>>().join(", "),
            image.width(),
            image.height()
        )],
        json!({ "sizes": sizes }),
    )
}

pub fn sprite_sheet(args: &Value) -> Result<ToolOutput, String> {
    let action = one_of("sprite sheet action", optional_str(args, "action").unwrap_or("pack"), &["pack", "slice"])?;
    if action == "slice" {
        return slice_sheet(args);
    }
    let frames = args.get("frames").and_then(Value::as_array).ok_or("pack needs a frames array of image paths")?;
    if frames.is_empty() {
        return Err("frames is empty".into());
    }
    if frames.len() > MAX_PACKED_FRAMES {
        return Err(format!("{} frames - at most {MAX_PACKED_FRAMES} fit in one sheet", frames.len()));
    }
    let output = paths::resolve(required_str(args, "output")?)?;
    // Load with a running pixel total: every frame stays in memory until the sheet is built.
    let mut loaded: Vec<RgbaImage> = Vec::with_capacity(frames.len());
    let mut total_pixels = 0u64;
    for frame in frames {
        let path = frame.as_str().ok_or("each frame must be a path")?;
        let (_, image) = load_image(path)?;
        total_pixels = total_pixels.saturating_add(image.width() as u64 * image.height() as u64);
        if total_pixels > MAX_PACKED_PIXELS {
            return Err(format!("the frames total more than {MAX_PACKED_PIXELS} pixels - split the sheet"));
        }
        loaded.push(image);
    }
    let cell_width = optional_u32(args, "cell_width", loaded.iter().map(RgbaImage::width).max().unwrap_or(1)).max(1);
    let cell_height = optional_u32(args, "cell_height", loaded.iter().map(RgbaImage::height).max().unwrap_or(1)).max(1);
    let columns = optional_u32(args, "columns", (loaded.len() as f64).sqrt().ceil().max(1.0) as u32).max(1);
    let rows = (loaded.len() as u32).div_ceil(columns);
    let padding = optional_u32(args, "padding", 0);
    let background = optional_color(args, "background", Rgba([0, 0, 0, 0]))?;
    let width = columns as u64 * cell_width as u64 + columns.saturating_sub(1) as u64 * padding as u64;
    let height = rows as u64 * cell_height as u64 + rows.saturating_sub(1) as u64 * padding as u64;
    let (width, height) = checked_canvas(width, height)?;
    let mut sheet = RgbaImage::from_pixel(width, height, background);
    let mut rects = Vec::new();
    for (index, frame) in loaded.iter().enumerate() {
        let column = index as u32 % columns;
        let row = index as u32 / columns;
        // Saturating math: a frame larger than its cell is centered at 0, never wrapped.
        let x = column
            .saturating_mul(cell_width.saturating_add(padding))
            .saturating_add(cell_width.saturating_sub(frame.width()) / 2);
        let y = row
            .saturating_mul(cell_height.saturating_add(padding))
            .saturating_add(cell_height.saturating_sub(frame.height()) / 2);
        image::imageops::overlay(&mut sheet, frame, x as i64, y as i64);
        rects.push(json!({ "index": index, "x": x, "y": y, "width": frame.width(), "height": frame.height() }));
    }
    save_image(&sheet, &output)?;
    finish(
        args,
        &output,
        &sheet,
        &[format!("{} frames, {columns}x{rows} cells", loaded.len())],
        json!({ "frames": rects, "columns": columns, "rows": rows, "cellWidth": cell_width, "cellHeight": cell_height }),
    )
}

fn slice_sheet(args: &Value) -> Result<ToolOutput, String> {
    // Slice writes one file per frame, so a single `output` path has nothing to name - it used
    // to be accepted and ignored.
    if args.get("output").is_some_and(|value| !value.is_null()) {
        return Err("slice writes one file per frame - use output_prefix, not output".into());
    }
    let (input, sheet) = load_image(required_str(args, "path")?)?;
    let cell_width = required_u32(args, "cell_width")?.max(1);
    let cell_height = required_u32(args, "cell_height")?.max(1);
    let columns = optional_u32(args, "columns", sheet.width() / cell_width).max(1);
    let rows = optional_u32(args, "rows", sheet.height() / cell_height).max(1);
    // u64 so two huge requested counts cannot wrap a u32.
    let available = (columns as u64 * rows as u64).min(u32::MAX as u64) as u32;
    let count = optional_u32(args, "count", available).min(available);
    let padding = optional_u32(args, "padding", 0);
    let prefix = optional_str(args, "output_prefix").unwrap_or("frame");
    let directory = PathBuf::from(prefix).parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = PathBuf::from(prefix).file_name().and_then(|name| name.to_str()).unwrap_or("frame").to_string();
    let mut written = Vec::new();
    for index in 0..count {
        let column = index % columns;
        let row = index / columns;
        let x = column.saturating_mul(cell_width.saturating_add(padding));
        let y = row.saturating_mul(cell_height.saturating_add(padding));
        if x.saturating_add(cell_width) > sheet.width() || y.saturating_add(cell_height) > sheet.height() {
            break;
        }
        let frame = image::imageops::crop_imm(&sheet, x, y, cell_width, cell_height).to_image();
        let path = if directory.as_os_str().is_empty() {
            PathBuf::from(format!("{stem}_{index:03}.png"))
        } else {
            directory.join(format!("{stem}_{index:03}.png"))
        };
        let path = paths::resolve(&path.display().to_string())?;
        save_image(&frame, &path)?;
        written.push(path);
    }
    let structured = json!({ "frames": written.iter().map(|path| path.display().to_string()).collect::<Vec<_>>() });
    let mut output = ToolOutput::text(format!("Wrote {} frames from {}", written.len(), input.display())).with_structured(structured);
    if optional_bool(args, "preview", false) {
        output = output.with_image("image/png", encode_png(&fit_preview(&sheet, optional_u32(args, "preview_size", 512).clamp(16, 2048)))?);
    }
    Ok(output)
}

pub fn write_gif(frames: &[(RgbaImage, u32)], path: &Path, loop_forever: bool) -> Result<(), String> {
    paths::ensure_parent(path)?;
    let file = std::fs::File::create(path).map_err(|error| format!("could not create {}: {error}", path.display()))?;
    let mut encoder = GifEncoder::new(file);
    if loop_forever {
        let _ = encoder.set_repeat(Repeat::Infinite);
    }
    for (image, delay) in frames {
        encoder
            .encode_frame(Frame::from_parts(image.clone(), 0, 0, Delay::from_numer_denom_ms(*delay, 1)))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn animation(args: &Value) -> Result<ToolOutput, String> {
    let output = paths::resolve(required_str(args, "output")?)?;
    // The bytes are always a GIF, whatever the extension says - writing them into a .png
    // produced a file no viewer could open.
    let extension = output.extension().and_then(|value| value.to_str()).unwrap_or("");
    if !extension.eq_ignore_ascii_case("gif") {
        return Err(format!("draw_animation writes an animated GIF - '{}' is not a .gif path", output.display()));
    }
    let frames = args.get("frames").and_then(Value::as_array).ok_or("animation needs a frames array")?;
    if frames.is_empty() {
        return Err("frames is empty".into());
    }
    if frames.len() > MAX_PACKED_FRAMES {
        return Err(format!("{} frames - at most {MAX_PACKED_FRAMES} fit in one animation", frames.len()));
    }
    let default_delay = optional_u32(args, "delay_ms", 100);
    let background = optional_color(args, "background", Rgba([0, 0, 0, 0]))?;
    let mut loaded = Vec::new();
    let mut total_pixels = 0u64;
    for frame in frames {
        let (path, delay) = match frame {
            Value::String(path) => (path.as_str(), default_delay),
            Value::Object(map) => (
                map.get("path").and_then(Value::as_str).ok_or("frame needs a path")?,
                map.get("delay_ms").and_then(Value::as_u64).map(|value| value as u32).unwrap_or(default_delay),
            ),
            _ => return Err("each frame must be a path or {path, delay_ms}".into()),
        };
        let (_, image) = load_image(path)?;
        total_pixels = total_pixels.saturating_add(image.width() as u64 * image.height() as u64);
        if total_pixels > MAX_PACKED_PIXELS {
            return Err(format!("the frames total more than {MAX_PACKED_PIXELS} pixels - use fewer or smaller frames"));
        }
        loaded.push((image, delay));
    }
    let width = loaded.iter().map(|(image, _)| image.width()).max().unwrap_or(1);
    let height = loaded.iter().map(|(image, _)| image.height()).max().unwrap_or(1);
    let (width, height) = checked_canvas(width as u64, height as u64)?;
    // Every frame becomes a full canvas, so the frame count multiplies the canvas size.
    if (width as u64 * height as u64).saturating_mul(loaded.len() as u64) > MAX_PACKED_PIXELS {
        return Err(format!(
            "{} frames of {width}x{height} would take too much memory - lower the frame count or sizes",
            loaded.len()
        ));
    }
    let frame_count = loaded.len();
    let mut gif_frames = Vec::with_capacity(frame_count);
    // Consume the originals as the canvases are made: only one copy of each frame is held.
    for (image, delay) in loaded {
        let mut canvas = RgbaImage::from_pixel(width, height, background);
        image::imageops::overlay(&mut canvas, &image, ((width - image.width()) / 2) as i64, ((height - image.height()) / 2) as i64);
        gif_frames.push((canvas, delay));
    }
    write_gif(&gif_frames, &output, optional_bool(args, "loop", true))?;
    let mut result = ToolOutput::text(format!("Saved {} ({frame_count} frames, {width}x{height})", output.display())).with_structured(json!({
        "path": output.display().to_string(),
        "frames": frame_count,
        "width": width,
        "height": height,
    }));
    if optional_bool(args, "preview", false) {
        let bytes = std::fs::read(&output).map_err(|error| format!("could not read back {}: {error}", output.display()))?;
        result = result.with_image("image/gif", bytes);
    }
    Ok(result)
}

pub fn list_files(args: &Value) -> Result<ToolOutput, String> {
    let root = match optional_str(args, "path") {
        Some(path) => paths::resolve(path)?,
        None => paths::resolve(".")?,
    };
    let depth = optional_u32(args, "depth", 3).min(10);
    let limit = optional_u32(args, "limit", 200).clamp(1, 2000) as usize;
    let mut entries = Vec::new();
    walk_files(&root, &root, 0, depth, limit, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let lines: Vec<String> = entries
        .iter()
        .map(|(path, size, detail)| format!("{path} ({size} bytes{})", detail.as_ref().map(|detail| format!(", {detail}")).unwrap_or_default()))
        .collect();
    let structured = json!({
        "root": root.display().to_string(),
        "files": entries.iter().map(|(path, size, detail)| json!({ "path": path, "bytes": size, "detail": detail })).collect::<Vec<_>>()
    });
    Ok(ToolOutput::text(if lines.is_empty() { "No image or mesh files found.".to_string() } else { lines.join("\n") }).with_structured(structured))
}

fn walk_files(
    root: &Path,
    directory: &Path,
    level: u32,
    depth: u32,
    limit: usize,
    entries: &mut Vec<(String, u64, Option<String>)>,
) -> Result<(), String> {
    if level > depth || entries.len() >= limit {
        return Ok(());
    }
    let read = match std::fs::read_dir(directory) {
        Ok(read) => read,
        // An empty answer and an unreadable folder are different things: say so at the top.
        Err(error) if level == 0 => return Err(format!("could not list {}: {error}", directory.display())),
        Err(_) => return Ok(()),
    };
    let mut children: Vec<PathBuf> = read.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect();
    children.sort();
    for child in children {
        if entries.len() >= limit {
            return Ok(());
        }
        let name = child.file_name().and_then(|name| name.to_str()).unwrap_or("");
        if name.starts_with('.') || matches!(name, "target" | "node_modules" | "__pycache__") {
            continue;
        }
        // Never follow a link: it could point outside the allowed roots, and the walk would
        // list what it finds there.
        let metadata = match child.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            walk_files(root, &child, level + 1, depth, limit, entries)?;
            continue;
        }
        let extension = child.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
        let file_name = child.file_name().and_then(|value| value.to_str()).unwrap_or("");
        const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "ico", "tif", "tiff", "webp"];
        const MESH_EXTENSIONS: &[&str] = &["obj", "stl", "ply", "gltf", "glb", "vox"];
        let is_voxels = file_name.ends_with(".voxels.json");
        if !IMAGE_EXTENSIONS.contains(&extension.as_str()) && !MESH_EXTENSIONS.contains(&extension.as_str()) && !is_voxels {
            continue;
        }
        let size = child.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        let detail = if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
            image::image_dimensions(&child).ok().map(|(width, height)| format!("{width}x{height} {extension}"))
        } else if is_voxels {
            Some("voxel model".to_string())
        } else {
            Some(format!("{extension} mesh"))
        };
        let relative = child.strip_prefix(root).unwrap_or(&child).display().to_string();
        entries.push((relative, size, detail));
    }
    Ok(())
}

pub fn delete(args: &Value) -> Result<ToolOutput, String> {
    let path = paths::resolve(required_str(args, "path")?)?;
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    if path.is_dir() {
        return Err("draw_delete removes files, not folders".into());
    }
    std::fs::remove_file(&path).map_err(|error| format!("could not delete {}: {error}", path.display()))?;
    Ok(ToolOutput::text(format!("Deleted {}", path.display())).with_structured(json!({ "path": path.display().to_string(), "deleted": true })))
}

/// Where paths land and which folders are writable - so a caller can check instead of guessing.
pub fn workspace_info() -> Result<ToolOutput, String> {
    let config = crate::config::load();
    // One source of truth with the sandbox itself (paths.rs), so the tool cannot disagree.
    let summary = paths::summary(&config);
    let roots = summary["allowedRoots"].as_array().cloned().unwrap_or_default();
    let boundary = if config.allowed_roots.is_empty() {
        "allowedRoots is empty, so only the state folder is excluded"
    } else {
        "from allowedRoots"
    };
    let text = format!(
        "workspace: {}\nallowed roots ({boundary}): {}\ntemporary grants: {}\nstate folder (never writable): {}\nprocess directory: {}\nendpoint port: {}",
        summary["workspace"].as_str().unwrap_or(""),
        roots.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        summary["grants"].as_array().map(|grants| grants.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
        summary["stateFolder"].as_str().unwrap_or(""),
        summary["processDirectory"].as_str().unwrap_or(""),
        config.port
    );
    Ok(ToolOutput::text(text).with_structured(summary))
}

/// List or restore earlier versions of a saved file (the snapshot every save takes first).
pub fn file_history(args: &Value) -> Result<ToolOutput, String> {
    let path = paths::resolve_with(required_str(args, "path")?, optional_str(args, "base"))?;
    let action = optional_str(args, "action").unwrap_or("list");
    match action {
        "list" => {
            let limit = optional_u32(args, "limit", 20) as usize;
            let versions = crate::media::history::list(&path, limit);
            Ok(ToolOutput::text(format!("{} version(s) of {}", versions.len(), path.display()))
                .with_structured(json!({ "path": path.display().to_string(), "versions": versions })))
        }
        "restore" => {
            let steps = optional_u32(args, "steps", 1) as usize;
            let message = crate::media::history::restore(&path, steps)?;
            Ok(ToolOutput::text(message.clone())
                .with_structured(json!({ "path": path.display().to_string(), "steps": steps, "message": message })))
        }
        "restore_to" => {
            let index = args.get("index").and_then(Value::as_u64).ok_or("restore_to needs index")? as usize;
            let message = crate::media::history::restore_to(&path, index)?;
            Ok(ToolOutput::text(message.clone())
                .with_structured(json!({ "path": path.display().to_string(), "index": index, "message": message })))
        }
        other => Err(format!("unknown history action '{other}' (list, restore, restore_to)")),
    }
}

// ---------------------------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------------------------

pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    match name {
        "draw_create" => create(args),
        "draw_pixels" => pixels(args),
        "draw_pixel_art" => pixel_art(args),
        "draw_shapes" => shapes(args),
        "draw_fill" => fill(args),
        "draw_gradient" => gradient(args),
        "draw_text" => text(args),
        "draw_resize" => resize(args),
        "draw_crop" => crop(args),
        "draw_rotate" => rotate(args),
        "draw_flip" => flip(args),
        "draw_composite" => composite(args),
        "draw_stamp" => stamp(args),
        "draw_inpaint" => inpaint(args),
        "draw_select_color" => select_color(args),
        "draw_diff" => diff(args),
        "draw_outline" => outline(args),
        "draw_dither" => dither(args),
        "draw_palette_extract" => palette_extract(args),
        "draw_palette_apply" => palette_apply(args),
        "draw_color_replace" => color_replace(args),
        "draw_analyze" => analyze(args),
        "draw_preview" => preview(args),
        "draw_convert" => convert(args),
        "draw_effect" => effect(args),
        "draw_icon" => icon(args),
        "draw_sprite_sheet" => sprite_sheet(args),
        "draw_animation" => animation(args),
        "draw_list_files" => list_files(args),
        "draw_delete" => delete(args),
        "workspace_info" => workspace_info(),
        "file_history" => file_history(args),
        other => Err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors() {
        assert_eq!(parse_color_str("#ff0000").unwrap(), Rgba([255, 0, 0, 255]));
        assert_eq!(parse_color_str("#0f08").unwrap(), Rgba([0, 255, 0, 136]));
        assert_eq!(parse_color_str("transparent").unwrap(), Rgba([0, 0, 0, 0]));
        assert!(parse_color_str("pico8").is_err());
    }

    #[test]
    fn palette_maps_characters() {
        let map = palette_map(&json!("pico8")).unwrap();
        assert_eq!(map[&'0'], Rgba([0, 0, 0, 255]));
        assert_eq!(map[&'f'], Rgba([255, 204, 170, 255]));
    }

    #[test]
    fn bayer_matrix_is_nested() {
        let matrix = bayer_matrix(4);
        assert_eq!(matrix.len(), 16);
        assert_eq!(matrix.iter().max(), Some(&15));
    }

    #[test]
    fn median_cut_respects_count() {
        let mut image = RgbaImage::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                image.put_pixel(x, y, Rgba([(x * 4) as u8, (y * 4) as u8, 128, 255]));
            }
        }
        let palette = median_cut(&image, 8);
        assert!(palette.len() <= 8);
        assert!(!palette.is_empty());
    }

    #[test]
    fn canvas_sizes_are_checked_with_u64_math() {
        assert_eq!(checked_canvas(10, 10).unwrap(), (10, 10));
        assert!(checked_canvas(0, 10).is_err());
        assert!(checked_canvas(u32::MAX as u64 + 1, 1).is_err());
        // The area cap refuses what a u32 width * height would have wrapped.
        assert!(checked_canvas(8192, 8192 * 64).is_err());
        assert!(checked_canvas(u32::MAX as u64, u32::MAX as u64).is_err());
    }

    #[test]
    fn art_rows_keep_empty_rows_and_trailing_spaces() {
        assert_eq!(art_rows(&json!("RR\n\nR R ")).unwrap(), vec!["RR", "", "R R "]);
        assert_eq!(art_rows(&json!(["RR", ""])).unwrap(), vec!["RR", ""]);
        assert!(art_rows(&json!([1])).is_err());
    }

    #[test]
    fn an_inside_outline_honours_its_thickness() {
        let mut image = RgbaImage::from_pixel(7, 7, Rgba([0, 0, 0, 0]));
        fill_rect(&mut image, 1, 1, 5, 5, Rgba([255, 255, 255, 255]), 1.0);
        add_outline(&mut image, Rgba([255, 0, 0, 255]), 2, false, true);
        // Two rings of the 5x5 block are red; the middle pixel is untouched.
        assert_eq!(*image.get_pixel(1, 1), Rgba([255, 0, 0, 255]));
        assert_eq!(*image.get_pixel(2, 2), Rgba([255, 0, 0, 255]));
        assert_eq!(*image.get_pixel(3, 3), Rgba([255, 255, 255, 255]));
    }

    #[test]
    fn gradient_region_keys_are_independent() {
        let image = RgbaImage::new(100, 50);
        assert_eq!(gradient_region(&json!({}), &image).unwrap(), (0, 0, 100, 50));
        assert_eq!(gradient_region(&json!({ "x": 10 }), &image).unwrap(), (10, 0, 90, 50));
        assert_eq!(gradient_region(&json!({ "width": 20 }), &image).unwrap(), (0, 0, 20, 50));
        assert_eq!(gradient_region(&json!({ "y": 5, "height": 10 }), &image).unwrap(), (0, 5, 100, 10));
        // A region sticking out of the image is clipped, not read past the edge.
        assert_eq!(gradient_region(&json!({ "x": 90, "y": 40, "width": 100, "height": 100 }), &image).unwrap(), (90, 40, 10, 10));
        assert!(gradient_region(&json!({ "x": 200 }), &image).is_err());
        assert!(gradient_region(&json!({ "width": 0 }), &image).is_err());
    }

    #[test]
    fn huge_primitives_stay_inside_the_canvas() {
        let mut image = RgbaImage::new(8, 8);
        let white = Rgba([255, 255, 255, 255]);
        fill_ellipse(&mut image, 4.0, 4.0, 1e18, 1e18, white, 1.0);
        fill_polygon(&mut image, &[(1e18, 1e18), (-1e18, 1e18), (-1e18, -1e18), (1e18, -1e18)], white, 1.0);
        draw_line(&mut image, 0, 0, 7, 7, white, 1e18, 1.0);
        // The clipped loops terminate (instead of walking the radius) and paint the canvas.
        assert!(image.pixels().any(|pixel| pixel[3] > 0));
    }

    #[test]
    fn lines_are_clipped_to_the_canvas() {
        let image = RgbaImage::new(10, 10);
        assert_eq!(clip_line(&image, 2, 2, 5, 5), Some((2, 2, 5, 5)));
        // A segment far wider than the canvas keeps only the visible part.
        assert_eq!(clip_line(&image, -1_000_000, 5, 1_000_000, 5), Some((0, 5, 10, 5)));
        assert_eq!(clip_line(&image, 20, 20, 30, 30), None);
    }

    #[test]
    fn convert_format_follows_the_extension() {
        assert_eq!(convert_format(None, "png").unwrap(), ImageFormat::Png);
        // Aliases agree; a different format does not.
        assert_eq!(convert_format(Some("jpeg"), "jpg").unwrap(), ImageFormat::Jpeg);
        assert_eq!(convert_format(Some("tif"), "tiff").unwrap(), ImageFormat::Tiff);
        assert!(convert_format(Some("png"), "webp").is_err());
        assert!(convert_format(Some("nope"), "png").is_err());
        assert!(convert_format(None, "nope").is_err());
        // The image crate knows more formats than save_image can write: convert must not
        // accept one and then fail (or write the wrong bytes) later.
        assert!(convert_format(None, "tga").is_err());
        assert!(convert_format(Some("tga"), "png").is_err());
        assert!(convert_format(None, "hdr").is_err());
    }

    #[test]
    fn a_mask_clips_writes_to_its_region() {
        let original = RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255]));
        let mut image = original.clone();
        fill_rect(&mut image, 0, 0, 4, 4, Rgba([255, 255, 255, 255]), 1.0);
        let mask = Mask::rect(4, 4, [1, 1, 2, 2]).unwrap();
        restore_outside(&mut image, &original, &mask);
        assert_eq!(*image.get_pixel(0, 0), Rgba([1, 2, 3, 255]));
        assert_eq!(*image.get_pixel(1, 1), Rgba([255, 255, 255, 255]));
        assert_eq!(*image.get_pixel(2, 2), Rgba([255, 255, 255, 255]));
        assert_eq!(*image.get_pixel(3, 3), Rgba([1, 2, 3, 255]));
    }

    fn checker_sprite() -> RgbaImage {
        let mut sprite = RgbaImage::new(2, 2);
        sprite.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        sprite.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
        sprite.put_pixel(0, 1, Rgba([0, 0, 255, 255]));
        sprite.put_pixel(1, 1, Rgba([255, 255, 255, 255]));
        sprite
    }

    #[test]
    fn stamp_pastes_scales_flips_and_clips() {
        let sprite = checker_sprite();
        let mut base = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
        stamp_onto(&mut base, &sprite, 1, 1, 1.0, 0.0, false, false, 1.0, None);
        assert_eq!(*base.get_pixel(1, 1), Rgba([255, 0, 0, 255]));
        assert_eq!(*base.get_pixel(2, 1), Rgba([0, 255, 0, 255]));
        assert_eq!(*base.get_pixel(1, 2), Rgba([0, 0, 255, 255]));
        // A horizontal flip swaps the top row.
        let mut flipped = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
        stamp_onto(&mut flipped, &sprite, 1, 1, 1.0, 0.0, true, false, 1.0, None);
        assert_eq!(*flipped.get_pixel(1, 1), Rgba([0, 255, 0, 255]));
        // Scale 2 fills 2x2 blocks, still nearest-neighbour.
        let mut scaled = RgbaImage::from_pixel(6, 6, Rgba([0, 0, 0, 255]));
        stamp_onto(&mut scaled, &sprite, 0, 0, 2.0, 0.0, false, false, 1.0, None);
        assert_eq!(*scaled.get_pixel(1, 1), Rgba([255, 0, 0, 255]));
        assert_eq!(*scaled.get_pixel(2, 0), Rgba([0, 255, 0, 255]));
        // A region blocks writes outside it.
        let mut clipped = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
        let mask = Mask::rect(4, 4, [2, 1, 1, 1]).unwrap();
        stamp_onto(&mut clipped, &sprite, 1, 1, 1.0, 0.0, false, false, 1.0, Some(&mask));
        assert_eq!(*clipped.get_pixel(1, 1), Rgba([0, 0, 0, 255]));
        assert_eq!(*clipped.get_pixel(2, 1), Rgba([0, 255, 0, 255]));
    }

    #[test]
    fn stamp_rotates_a_line_by_nearest_neighbour() {
        let mut sprite = RgbaImage::new(3, 1);
        for x in 0..3 {
            sprite.put_pixel(x, 0, Rgba([255, 0, 0, 255]));
        }
        let mut base = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
        stamp_onto(&mut base, &sprite, 0, 0, 1.0, 90.0, false, false, 1.0, None);
        // A 3x1 line becomes a 1x3 column.
        for y in 0..3 {
            assert_eq!(*base.get_pixel(0, y), Rgba([255, 0, 0, 255]), "row {y}");
        }
        assert_eq!(*base.get_pixel(1, 1), Rgba([0, 0, 0, 255]));
    }

    #[test]
    fn inpaint_diffuses_the_border_into_the_hole() {
        let mut image = RgbaImage::from_pixel(7, 7, Rgba([255, 255, 255, 255]));
        for y in 2..5 {
            for x in 2..5 {
                image.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
        let mask = Mask::rect(7, 7, [2, 2, 3, 3]).unwrap();
        let filled = inpaint_image(&image, &mask, None, 64);
        let center = *filled.get_pixel(3, 3);
        assert!(center[0] > 240, "the white border should diffuse in, got {center:?}");
        // Outside the mask nothing moved.
        assert_eq!(*filled.get_pixel(0, 0), Rgba([255, 255, 255, 255]));
    }

    #[test]
    fn inpaint_can_copy_from_a_source() {
        let image = RgbaImage::from_pixel(5, 5, Rgba([255, 255, 255, 255]));
        let source = RgbaImage::from_pixel(5, 5, Rgba([255, 0, 0, 255]));
        let mask = Mask::rect(5, 5, [1, 1, 2, 2]).unwrap();
        let filled = inpaint_image(&image, &mask, Some(&source), 0);
        assert_eq!(*filled.get_pixel(1, 1), Rgba([255, 0, 0, 255]));
        assert_eq!(*filled.get_pixel(0, 0), Rgba([255, 255, 255, 255]));
    }

    #[test]
    fn select_color_counts_bounds_and_dominant_colors() {
        let mut image = RgbaImage::from_pixel(4, 2, Rgba([0, 0, 255, 255]));
        image.put_pixel(1, 0, Rgba([255, 0, 0, 255]));
        image.put_pixel(2, 0, Rgba([255, 0, 0, 255]));
        let mask = Mask::from_predicate(&image, |_| true).unwrap().color(&image, &json!({ "color": "#ff0000" })).unwrap();
        let (pixels, bounds, colors) = color_statistics(&image, &mask, 4);
        assert_eq!(pixels, 2);
        assert_eq!(bounds, Some([1, 0, 2, 1]));
        assert_eq!(colors[0].0, [255, 0, 0, 255]);
        assert_eq!(colors[0].1, 2);
    }

    #[test]
    fn diff_reports_channels_and_changed_pixels() {
        let a = RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255]));
        let mut b = a.clone();
        b.put_pixel(1, 1, Rgba([10, 20, 40, 255]));
        let stats = diff_images(&a, &b, 0);
        assert_eq!(stats.compared, 4);
        assert_eq!(stats.changed, 1);
        assert_eq!(stats.max[2], 10);
        assert_eq!(stats.max[0], 0);
        assert!((stats.mean[2] - 2.5).abs() < 1e-9);
        // A tolerance above the difference hides it.
        assert_eq!(diff_images(&a, &b, 16).changed, 0);
        let visual = diff_visual(&a, &b, 0);
        assert_eq!(visual.get_pixel(1, 1)[3], 255);
        assert_eq!(visual.get_pixel(0, 0)[3], 0);
    }

    #[test]
    fn rgb_channels_are_rounded_and_the_alpha_scale_is_detected() {
        // 0.9 truncates to 0 but rounds to 1.
        assert_eq!(parse_color_str("rgb(0.9, 127.5, 254.6)").unwrap(), Rgba([1, 128, 255, 255]));
        // A fourth component up to 1 is a fraction, above it is 0..255.
        assert_eq!(parse_color_str("rgba(10, 20, 30, 0.5)").unwrap(), Rgba([10, 20, 30, 128]));
        assert_eq!(parse_color_str("rgba(10, 20, 30, 128)").unwrap(), Rgba([10, 20, 30, 128]));
        // NaN would become 0 through a cast; it is refused instead.
        assert!(parse_color_str("rgb(NaN, 0, 0)").is_err());
        assert!(parse_color_str("rgb(inf, 0, 0)").is_err());
    }

    #[test]
    fn a_gradient_before_its_first_stop_holds_that_stop() {
        let stops = vec![(0.5, Rgba([255, 0, 0, 255])), (1.0, Rgba([0, 0, 255, 255]))];
        assert_eq!(sample_stops(&stops, 0.0), Rgba([255, 0, 0, 255]));
        assert_eq!(sample_stops(&stops, 0.5), Rgba([255, 0, 0, 255]));
        assert_eq!(sample_stops(&stops, 0.75), Rgba([128, 0, 128, 255]));
        assert_eq!(sample_stops(&stops, 1.0), Rgba([0, 0, 255, 255]));
        // One stop is that color everywhere.
        assert_eq!(sample_stops(&[(0.3, Rgba([1, 2, 3, 4]))], 0.0), Rgba([1, 2, 3, 4]));
    }

    #[test]
    fn a_thick_line_is_a_solid_capsule() {
        let white = Rgba([255, 255, 255, 255]);
        let mut image = RgbaImage::new(20, 20);
        draw_line(&mut image, 5, 10, 14, 10, white, 5.0, 1.0);
        // No gaps between the Bresenham steps: one capsule, not discs.
        for x in 6..=13 {
            assert_eq!(image.get_pixel(x, 10)[3], 255, "center {x}");
            assert_eq!(image.get_pixel(x, 8)[3], 255, "top edge {x}");
            assert_eq!(image.get_pixel(x, 12)[3], 255, "bottom edge {x}");
        }
        // The stroke is round at the ends and no thicker than its width.
        assert_eq!(image.get_pixel(10, 7)[3], 0);
        assert_eq!(image.get_pixel(2, 10)[3], 0);
        assert_eq!(image.get_pixel(5, 10)[3], 255);
        // A zero-length thick line is a disc.
        let mut dot = RgbaImage::new(9, 9);
        draw_line(&mut dot, 4, 4, 4, 4, white, 5.0, 1.0);
        assert_eq!(dot.get_pixel(4, 4)[3], 255);
        assert_eq!(dot.get_pixel(4, 2)[3], 255);
        assert_eq!(dot.get_pixel(4, 1)[3], 0);
    }

    #[test]
    fn a_large_ellipse_outline_is_not_dotted() {
        // Steps are derived from the perimeter; a radius this big was beyond the old 4096 cap.
        assert!(ellipse_steps(16000.0, 16000.0) > 100_000);
        let side = 2100u32;
        let mut image = RgbaImage::new(side, side);
        let center = side as f64 / 2.0;
        let radius = 1000.0;
        stroke_ellipse(&mut image, center, center, radius, radius, Rgba([255, 255, 255, 255]), 1.0, 1.0);
        let painted_near = |x: u32, y: u32| {
            let x0 = x.saturating_sub(1);
            let y0 = y.saturating_sub(1);
            (x0..=(x + 1).min(side - 1)).any(|px| (y0..=(y + 1).min(side - 1)).any(|py| image.get_pixel(px, py)[3] > 0))
        };
        let mut missing = 0;
        for step in 0..2000 {
            let angle = 2.0 * std::f64::consts::PI * step as f64 / 2000.0;
            let x = (center + radius * angle.cos()).round().clamp(0.0, (side - 1) as f64) as u32;
            let y = (center + radius * angle.sin()).round().clamp(0.0, (side - 1) as f64) as u32;
            if !painted_near(x, y) {
                missing += 1;
            }
        }
        assert_eq!(missing, 0, "the outline has holes");
        // A thick stroke fills the band: the point on the ring and its inner/outer neighbours.
        let mut thick = RgbaImage::new(side, side);
        stroke_ellipse(&mut thick, center, center, radius, radius, Rgba([255, 255, 255, 255]), 9.0, 1.0);
        assert_eq!(thick.get_pixel(side / 2 + 1000, side / 2)[3], 255);
        assert_eq!(thick.get_pixel(side / 2 + 996, side / 2)[3], 255);
        assert_eq!(thick.get_pixel(side / 2 + 1006, side / 2)[3], 0);
        // A flat ellipse is stroked along its whole outline, and stays hollow.
        let mut flat = RgbaImage::new(side, side);
        stroke_ellipse(&mut flat, center, center, 800.0, 200.0, Rgba([255, 255, 255, 255]), 5.0, 1.0);
        let middle = side / 2;
        assert_eq!(flat.get_pixel(middle + 800, middle)[3], 255, "right end");
        assert_eq!(flat.get_pixel(middle, middle - 200)[3], 255, "top");
        assert_eq!(flat.get_pixel(middle, middle)[3], 0, "hollow");
    }

    #[test]
    fn text_height_has_no_trailing_line_spacing() {
        assert_eq!(measure_text("A", 1, 2), (8, 8));
        assert_eq!(measure_text("A\nB", 1, 2), (8, 18));
        assert_eq!(measure_text("AB", 2, 5), (32, 16));
        // Extreme spacing saturates instead of wrapping.
        assert_eq!(measure_text("A\nB", 64, i64::MAX).1, i64::MAX);
        let mut image = RgbaImage::new(40, 40);
        let (_, height) = draw_text_block(&mut image, "A\nB", 0, 0, 1, Rgba([255, 255, 255, 255]), 1.0, 2, "left");
        assert_eq!(height, 18);
    }

    #[test]
    fn aligned_text_starts_at_the_same_left_edge_as_its_box() {
        assert_eq!(aligned_left(100, 40, "left"), 100);
        assert_eq!(aligned_left(100, 40, "center"), 80);
        assert_eq!(aligned_left(100, 40, "right"), 60);
        // Extreme anchors saturate.
        assert_eq!(aligned_left(i64::MIN, i64::MAX, "right"), i64::MIN);
    }

    #[test]
    fn resize_sizes_are_validated_not_truncated() {
        let image = RgbaImage::new(100, 50);
        assert_eq!(resize_size(&image, &json!({ "width": 200 })).unwrap(), (200, 100));
        assert_eq!(resize_size(&image, &json!({ "height": 25 })).unwrap(), (50, 25));
        assert_eq!(resize_size(&image, &json!({ "scale": 2 })).unwrap(), (200, 100));
        // A fractional or negative dimension is an error, not silently ignored.
        assert!(resize_size(&image, &json!({ "width": 10.5 })).is_err());
        assert!(resize_size(&image, &json!({ "height": -1 })).is_err());
        assert!(resize_size(&image, &json!({ "scale": 0 })).is_err());
        assert!(resize_size(&image, &json!({ "scale": 1e18 })).is_err());
        // The 64 MP cap applies to the product, so nothing wraps a u32.
        assert!(resize_size(&image, &json!({ "width": 4_294_967_297u64, "height": 2 })).is_err());
        // 8192x8192 is exactly the cap; one more row is over it.
        assert_eq!(resize_size(&image, &json!({ "width": 8192, "height": 8192 })).unwrap(), (8192, 8192));
        assert!(resize_size(&image, &json!({ "width": 8192, "height": 8193 })).is_err());
        assert!(resize_size(&image, &json!({})).is_err());
    }

    #[test]
    fn crops_are_rejected_instead_of_clamped() {
        assert_eq!(crop_area(10, 10, 2, 2, 3, 3).unwrap(), (2, 2, 3, 3));
        assert_eq!(crop_area(10, 10, 0, 0, 10, 10).unwrap(), (0, 0, 10, 10));
        assert!(crop_area(10, 10, -1, 0, 2, 2).is_err());
        assert!(crop_area(10, 10, 9, 9, 2, 2).is_err());
        assert!(crop_area(10, 10, 0, 0, 0, 2).is_err());
        assert!(crop_area(10, 10, 0, 0, 2, -2).is_err());
        assert!(crop_area(10, 10, i64::MAX, 0, 2, 2).is_err());
    }

    #[test]
    fn rotating_with_expand_is_capped() {
        // A 16384x1 strip at 45 degrees needs a ~11586 square - over the 64 MP cap, refused
        // before allocating it.
        let strip = RgbaImage::new(16384, 1);
        assert!(rotate_arbitrary(&strip, 45.0, true, Rgba([0, 0, 0, 0]), FilterType::Nearest).is_err());
        // Without expand the canvas keeps its size, and a small rotation works.
        assert!(rotate_arbitrary(&strip, 45.0, false, Rgba([0, 0, 0, 0]), FilterType::Nearest).is_ok());
        let small = RgbaImage::new(10, 10);
        assert!(rotate_arbitrary(&small, 45.0, true, Rgba([0, 0, 0, 0]), FilterType::Nearest).is_ok());
        assert!(rotate_arbitrary(&small, f64::NAN, true, Rgba([0, 0, 0, 0]), FilterType::Nearest).is_err());
    }

    #[test]
    fn unknown_enum_values_are_refused() {
        assert_eq!(one_of("mode", "flood", &["flood", "global"]).unwrap(), "flood");
        let error = one_of("mode", "flud", &["flood", "global"]).expect_err("typo");
        assert!(error.contains("flud") && error.contains("flood"), "{error}");
        let image = RgbaImage::new(2, 2);
        assert!(flip_image(&image, "sideways").is_err());
        assert_eq!(flip_image(&image, "both").unwrap().dimensions(), (2, 2));
    }

    #[test]
    fn error_diffusion_spreads_a_flat_gray() {
        let palette = named_palette("bw").unwrap();
        let mut image = RgbaImage::from_pixel(8, 8, Rgba([128, 128, 128, 255]));
        diffuse_dither(&mut image, &palette, false, 1.0);
        let dark = image.pixels().filter(|pixel| pixel[0] == 0).count();
        let light = image.pixels().filter(|pixel| pixel[0] == 255).count();
        assert_eq!(dark + light, 64, "every pixel snaps to the palette");
        assert!(dark > 0 && light > 0, "the error spreads instead of one uniform color");
        // Atkinson also uses the (0, 2) tap - its third row buffer must not lose errors.
        let mut atkinson = RgbaImage::from_pixel(8, 8, Rgba([128, 128, 128, 255]));
        diffuse_dither(&mut atkinson, &palette, true, 1.0);
        assert!(atkinson.pixels().all(|pixel| pixel[0] == 0 || pixel[0] == 255));
        assert!(atkinson.pixels().any(|pixel| pixel[0] == 255));
    }

    #[test]
    fn box_blur_averages_without_darkening_transparent_neighbours() {
        let mut image = RgbaImage::from_pixel(5, 5, Rgba([0, 0, 0, 255]));
        image.put_pixel(2, 2, Rgba([255, 255, 255, 255]));
        let blurred = box_blur(&image, 1);
        assert!(blurred.get_pixel(2, 2)[0] < 255);
        assert!(blurred.get_pixel(1, 2)[0] > 0);
        // Alpha stays opaque everywhere.
        assert!(blurred.pixels().all(|pixel| pixel[3] == 255));
        // A transparent neighbour lowers the alpha but not the color: premultiplied averaging
        // keeps the white from turning gray.
        let mut transparent = RgbaImage::new(5, 5);
        transparent.put_pixel(2, 2, Rgba([255, 255, 255, 255]));
        let blurred = box_blur(&transparent, 1);
        let center = *blurred.get_pixel(2, 2);
        assert_eq!([center[0], center[1], center[2]], [255, 255, 255]);
        assert!(center[3] > 0 && center[3] < 255, "the alpha spreads: {center:?}");
        assert_eq!(blurred.get_pixel(0, 0)[3], 0);
    }

    #[test]
    fn color_replacements_do_not_cascade() {
        let mut image = RgbaImage::from_pixel(3, 1, Rgba([255, 0, 0, 255]));
        image.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
        image.put_pixel(2, 0, Rgba([0, 0, 255, 255]));
        let changed = replace_colors(
            &mut image,
            &[
                (Rgba([255, 0, 0, 255]), Rgba([0, 255, 0, 255]), 0),
                (Rgba([0, 255, 0, 255]), Rgba([0, 0, 255, 255]), 0),
            ],
        );
        // The red pixel became green and stayed green; the original green became blue.
        assert_eq!(*image.get_pixel(0, 0), Rgba([0, 255, 0, 255]));
        assert_eq!(*image.get_pixel(1, 0), Rgba([0, 0, 255, 255]));
        assert_eq!(*image.get_pixel(2, 0), Rgba([0, 0, 255, 255]));
        assert_eq!(changed, 2);
    }

    #[test]
    fn a_tolerant_fill_still_recolors_when_the_seed_is_close_to_the_target() {
        let mut image = RgbaImage::from_pixel(3, 1, Rgba([100, 100, 100, 255]));
        image.put_pixel(1, 0, Rgba([90, 90, 90, 255]));
        image.put_pixel(2, 0, Rgba([10, 10, 10, 255]));
        // The seed (100) is within tolerance 10 of the target (105), but the 90 pixel is not
        // already the target and must still be filled - the old early-out skipped it.
        let changed = flood_fill(
            &mut image,
            0,
            0,
            Rgba([100, 100, 100, 255]),
            Rgba([105, 105, 105, 255]),
            10,
            |_, _| true,
        );
        assert_eq!(changed, 2);
        assert_eq!(*image.get_pixel(0, 0), Rgba([105, 105, 105, 255]));
        assert_eq!(*image.get_pixel(1, 0), Rgba([105, 105, 105, 255]));
        assert_eq!(*image.get_pixel(2, 0), Rgba([10, 10, 10, 255]));
        // A region that is entirely the target changes nothing.
        let mut done = RgbaImage::from_pixel(2, 2, Rgba([105, 105, 105, 255]));
        assert_eq!(flood_fill(&mut done, 0, 0, Rgba([100, 100, 100, 255]), Rgba([105, 105, 105, 255]), 10, |_, _| true), 0);
    }

    #[test]
    fn a_trailing_newline_keeps_its_empty_row() {
        assert_eq!(art_rows(&json!("RR\n")).unwrap(), vec!["RR", ""]);
        assert_eq!(art_rows(&json!("RR\r\nBB\r\n")).unwrap(), vec!["RR", "BB", ""]);
        assert_eq!(art_rows(&json!("RR")).unwrap(), vec!["RR"]);
    }

    #[test]
    fn icon_sizes_are_validated() {
        assert_eq!(icon_sizes(&json!({})).unwrap(), vec![16, 24, 32, 48, 64, 128, 256]);
        assert_eq!(icon_sizes(&json!({ "sizes": [32, 16, 32] })).unwrap(), vec![32, 16]);
        assert!(icon_sizes(&json!({ "sizes": [] })).is_err());
        assert!(icon_sizes(&json!({ "sizes": [0] })).is_err());
        assert!(icon_sizes(&json!({ "sizes": [257] })).is_err());
        assert!(icon_sizes(&json!({ "sizes": [16.5] })).is_err());
        assert!(icon_sizes(&json!({ "sizes": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17] })).is_err());
        // An .ico path is the only thing ICO bytes may go to.
        assert!(ico_output(Path::new("icon.ico")).is_ok());
        assert!(ico_output(Path::new("icon.ICO")).is_ok());
        assert!(ico_output(Path::new("icon.png")).is_err());
        // A header-only ICO is refused instead of reported as a success.
        assert!(write_ico(&[], Path::new("icon.ico")).is_err());
    }

    #[test]
    fn noise_match_scales_with_local_luminance() {
        let dark = RgbaImage::from_pixel(8, 8, Rgba([10, 10, 10, 255]));
        let bright = RgbaImage::from_pixel(8, 8, Rgba([245, 245, 245, 255]));
        let dark_noise = noise(&dark, 64.0, true);
        let bright_noise = noise(&bright, 64.0, true);
        let deviation = |original: &RgbaImage, noisy: &RgbaImage| {
            original
                .pixels()
                .zip(noisy.pixels())
                .map(|(before, after)| (after[0] as i64 - before[0] as i64).unsigned_abs())
                .sum::<u64>()
        };
        assert!(deviation(&bright, &bright_noise) > deviation(&dark, &dark_noise));
        // Without match the amplitude is the same everywhere.
        let uniform_dark = noise(&dark, 10.0, false);
        let uniform_bright = noise(&bright, 10.0, false);
        let dark_delta: i64 = uniform_dark.pixels().map(|pixel| pixel[0] as i64 - 10).sum();
        let bright_delta: i64 = uniform_bright.pixels().map(|pixel| pixel[0] as i64 - 245).sum();
        assert_eq!(dark_delta, bright_delta);
    }
}
