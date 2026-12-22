//! Masks and regions for image edits.
//!
//! A [`Mask`] is a per-pixel yes/no grid the size of an image. The drawing tools accept one
//! through the optional `region`, `mask` and `mask_from` arguments, so an edit can be restricted
//! to a rectangle, a color selection or a separately painted mask image (or the intersection of
//! all of them). Everything here is pure: no files are written, and a mask only reads an image
//! when it is built from one.

use image::{Rgba, RgbaImage};
use serde_json::Value;

use crate::media::image_tools::{load_image, parse_color};

/// The most pixels a mask allocated on its own may take. An image mask is already bounded by
/// its image; this cap only stops a huge hand-written `region` from asking for gigabytes.
const MAX_MASK_PIXELS: u64 = 64 * 1024 * 1024;

/// A yes/no grid over an image's pixels.
///
/// A mask always has a width and height; `bits` is row-major. Building one above the pixel cap
/// is an error, never a silently empty selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mask {
    width: u32,
    height: u32,
    bits: Vec<bool>,
}

impl Mask {
    /// An all-false mask of the given size. Over the cap it is an error: an empty mask would
    /// silently select nothing and every edit would quietly do nothing.
    fn empty(width: u32, height: u32) -> Result<Mask, String> {
        let length = (width as u64)
            .checked_mul(height as u64)
            .ok_or_else(|| format!("a {width}x{height} mask is too large"))?;
        if length > MAX_MASK_PIXELS {
            return Err(format!(
                "a {width}x{height} mask is {length} pixels - the cap is {MAX_MASK_PIXELS} (the image is too large to select from)"
            ));
        }
        Ok(Mask {
            width,
            height,
            bits: vec![false; length as usize],
        })
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?;
        if index < self.bits.len() {
            Some(index)
        } else {
            None
        }
    }

    fn set(&mut self, x: u32, y: u32, value: bool) {
        if let Some(index) = self.index(x, y) {
            self.bits[index] = value;
        }
    }

    /// A rectangle `[x, y, width, height]`, clipped to the mask. Negative coordinates and
    /// rectangles reaching past the edge are fine; an empty or negative size selects nothing.
    pub fn rect(width: u32, height: u32, area: [i64; 4]) -> Result<Mask, String> {
        let mut mask = Mask::empty(width, height)?;
        let [x, y, w, h] = area;
        if w <= 0 || h <= 0 || width == 0 || height == 0 || mask.bits.is_empty() {
            return Ok(mask);
        }
        let x0 = x.max(0).min(width as i64);
        let y0 = y.max(0).min(height as i64);
        let x1 = x.saturating_add(w).max(0).min(width as i64);
        let y1 = y.saturating_add(h).max(0).min(height as i64);
        for py in y0..y1 {
            for px in x0..x1 {
                mask.set(px as u32, py as u32, true);
            }
        }
        Ok(mask)
    }

    /// Every pixel with some alpha - the usual "what is drawn here" mask.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_image(image: &RgbaImage) -> Result<Mask, String> {
        Mask::from_predicate(image, |pixel| pixel[3] > 0)
    }

    /// Every pixel whose color satisfies the predicate.
    pub fn from_predicate(image: &RgbaImage, predicate: impl Fn(Rgba<u8>) -> bool) -> Result<Mask, String> {
        let mut mask = Mask::empty(image.width(), image.height())?;
        for (x, y, pixel) in image.enumerate_pixels() {
            if predicate(*pixel) {
                mask.set(x, y, true);
            }
        }
        Ok(mask)
    }

    /// Narrow `self` to the pixels that match a color spec: a hex/named color with
    /// `tolerance`, `hue`, `saturation`, `lightness` and/or `alpha` ranges (all in one object
    /// are ANDed together). A bare color string or `[r, g, b, a]` array is also accepted.
    pub fn color(&self, image: &RgbaImage, spec: &Value) -> Result<Mask, String> {
        if image.width() != self.width || image.height() != self.height {
            return Err(format!(
                "the mask is {}x{} but the image is {}x{}",
                self.width,
                self.height,
                image.width(),
                image.height()
            ));
        }
        let spec = ColorSpec::parse(spec)?;
        let mut selected = Mask::empty(self.width, self.height)?;
        if self.bits.is_empty() {
            return Ok(selected);
        }
        for y in 0..self.height {
            for x in 0..self.width {
                if self.contains(x, y) && spec.matches(*image.get_pixel(x, y)) {
                    selected.set(x, y, true);
                }
            }
        }
        Ok(selected)
    }

    pub fn contains(&self, x: u32, y: u32) -> bool {
        self.index(x, y)
            .map(|index| self.bits[index])
            .unwrap_or(false)
    }

    /// The tight bounding box of the selected pixels as `[x, y, width, height]`, if any.
    pub fn bounds(&self) -> Option<[u32; 4]> {
        let mut min = (u32::MAX, u32::MAX);
        let mut max = (0u32, 0u32);
        let mut any = false;
        for (index, selected) in self.bits.iter().enumerate() {
            if !selected {
                continue;
            }
            any = true;
            let x = (index % self.width as usize) as u32;
            let y = (index / self.width as usize) as u32;
            min = (min.0.min(x), min.1.min(y));
            max = (max.0.max(x), max.1.max(y));
        }
        any.then(|| [min.0, min.1, max.0 - min.0 + 1, max.1 - min.1 + 1])
    }

    pub fn count(&self) -> usize {
        self.bits.iter().filter(|selected| **selected).count()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        !self.bits.iter().any(|selected| *selected)
    }

    /// Pixels selected by both masks; a pixel outside `other` is not selected.
    pub fn intersect(&self, other: &Mask) -> Result<Mask, String> {
        let mut result = Mask::empty(self.width, self.height)?;
        if self.bits.is_empty() {
            return Ok(result);
        }
        for y in 0..self.height {
            for x in 0..self.width {
                if self.contains(x, y) && other.contains(x, y) {
                    result.set(x, y, true);
                }
            }
        }
        Ok(result)
    }

    /// The complement of the mask.
    pub fn invert(&self) -> Mask {
        Mask {
            width: self.width,
            height: self.height,
            bits: self.bits.iter().map(|selected| !selected).collect(),
        }
    }

    /// Read the optional selection arguments of a tool call:
    ///
    /// - `region`: `[x, y, width, height]` (or `{x, y, width, height}`)
    /// - `mask`: a color spec for [`Mask::color`]
    /// - `mask_from`: a path to a mask image (alpha, or white/black when it is opaque)
    ///
    /// All of them intersect. `None` means no selection was asked for, so the caller draws
    /// everywhere - exactly the behavior before masks existed.
    pub fn from_args(image: &RgbaImage, args: &Value) -> Result<Option<Mask>, String> {
        let width = image.width();
        let height = image.height();
        let mut mask: Option<Mask> = None;
        if let Some(region) = args.get("region").filter(|value| !value.is_null()) {
            let area = parse_region(region)?;
            mask = Some(Mask::rect(width, height, area)?);
        }
        if let Some(spec) = args.get("mask").filter(|value| !value.is_null()) {
            let base = match mask.take() {
                Some(base) => base,
                None => Mask::rect(width, height, [0, 0, width as i64, height as i64])?,
            };
            mask = Some(base.color(image, spec)?);
        }
        if let Some(path) = args
            .get("mask_from")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            let (_, mask_image) = load_image(path)?;
            let loaded = mask_image_at(&mask_image, width, height)?;
            mask = Some(match mask {
                Some(existing) => existing.intersect(&loaded)?,
                None => loaded,
            });
        }
        if args.get("mask_invert").and_then(Value::as_bool).unwrap_or(false) {
            mask = mask.map(|mask| mask.invert());
        }
        Ok(mask)
    }
}

/// Turn a mask image into a mask of the target size.
///
/// An image with transparency selects its visible pixels (alpha); an opaque one selects the
/// light pixels, so a plain black-and-white mask works too. A differently sized mask is
/// resampled nearest-neighbour.
fn mask_image_at(mask_image: &RgbaImage, width: u32, height: u32) -> Result<Mask, String> {
    let mut mask = Mask::empty(width, height)?;
    if width == 0
        || height == 0
        || mask_image.width() == 0
        || mask_image.height() == 0
        || mask.bits.is_empty()
    {
        return Ok(mask);
    }
    let use_alpha = mask_image.pixels().any(|pixel| pixel[3] < 255);
    for y in 0..height {
        for x in 0..width {
            let source_x = ((x as u64 * mask_image.width() as u64) / width as u64) as u32;
            let source_y = ((y as u64 * mask_image.height() as u64) / height as u64) as u32;
            let pixel = *mask_image.get_pixel(
                source_x.min(mask_image.width() - 1),
                source_y.min(mask_image.height() - 1),
            );
            let selected = if use_alpha {
                pixel[3] > 0
            } else {
                0.2126 * pixel[0] as f64 + 0.7152 * pixel[1] as f64 + 0.0722 * pixel[2] as f64
                    >= 128.0
            };
            if selected {
                mask.set(x, y, true);
            }
        }
    }
    Ok(mask)
}

fn parse_region(value: &Value) -> Result<[i64; 4], String> {
    let number = |value: &Value, what: &str| -> Result<i64, String> {
        value
            .as_i64()
            .or_else(|| value.as_f64().map(|number| number.round() as i64))
            .ok_or_else(|| format!("{what} must be a number"))
    };
    match value {
        Value::Array(items) if items.len() >= 4 => Ok([
            number(&items[0], "region x")?,
            number(&items[1], "region y")?,
            number(&items[2], "region width")?,
            number(&items[3], "region height")?,
        ]),
        Value::Object(map) => {
            let get = |key: &str| {
                map.get(key)
                    .map(|value| number(value, &format!("region {key}")))
                    .unwrap_or_else(|| Err(format!("region needs '{key}'")))
            };
            Ok([get("x")?, get("y")?, get("width")?, get("height")?])
        }
        _ => Err("region must be [x, y, width, height] or {x, y, width, height}".into()),
    }
}

// ---------------------------------------------------------------------------------------------
// Color selection
// ---------------------------------------------------------------------------------------------

struct ColorSpec {
    color: Option<Rgba<u8>>,
    tolerance: u8,
    hue: Option<(f64, f64)>,
    saturation: Option<(f64, f64)>,
    lightness: Option<(f64, f64)>,
    alpha: Option<(f64, f64)>,
}

impl ColorSpec {
    fn parse(spec: &Value) -> Result<ColorSpec, String> {
        let mut parsed = ColorSpec {
            color: None,
            tolerance: 0,
            hue: None,
            saturation: None,
            lightness: None,
            alpha: None,
        };
        let map = match spec {
            Value::Object(map) => map,
            // A bare color string or [r, g, b, a] array is a complete spec.
            _ => {
                parsed.color = Some(parse_color(spec)?);
                return Ok(parsed);
            }
        };
        if let Some(color) = map.get("color").filter(|value| !value.is_null()) {
            parsed.color = Some(parse_color(color)?);
        } else if map.contains_key("hex")
            || (map.contains_key("r") && map.contains_key("g") && map.contains_key("b"))
        {
            parsed.color = Some(parse_color(spec)?);
        }
        if let Some(tolerance) = map.get("tolerance").and_then(Value::as_f64) {
            parsed.tolerance = tolerance.round().clamp(0.0, 255.0) as u8;
        }
        if let Some(value) = map.get("hue").filter(|value| !value.is_null()) {
            let (min, max) = parse_range(value, "hue")?;
            // A range that spans a full turn keeps every hue; shorter ranges wrap at 360.
            parsed.hue = Some(if (max - min).abs() >= 360.0 {
                (0.0, 360.0)
            } else {
                (min.rem_euclid(360.0), max.rem_euclid(360.0))
            });
        }
        if let Some(value) = map.get("saturation").filter(|value| !value.is_null()) {
            let (min, max) = parse_range(value, "saturation")?;
            let (min, max) = (unit(min), unit(max));
            parsed.saturation = Some((min.min(max), min.max(max)));
        }
        if let Some(value) = map.get("lightness").filter(|value| !value.is_null()) {
            let (min, max) = parse_range(value, "lightness")?;
            let (min, max) = (unit(min), unit(max));
            parsed.lightness = Some((min.min(max), min.max(max)));
        }
        if let Some(value) = map.get("alpha").filter(|value| !value.is_null()) {
            let (min, max) = parse_range(value, "alpha")?;
            let (min, max) = (alpha_value(min), alpha_value(max));
            parsed.alpha = Some((min.min(max), min.max(max)));
        }
        Ok(parsed)
    }

    fn matches(&self, pixel: Rgba<u8>) -> bool {
        let (hue, saturation, lightness) = rgb_to_hsl(pixel);
        if let Some((min, max)) = self.hue {
            // Hue is meaningless for grays (their saturation is 0), so a hue filter skips them.
            if saturation <= 1e-9 {
                return false;
            }
            let inside = if min <= max {
                hue >= min && hue <= max
            } else {
                hue >= min || hue <= max
            };
            if !inside {
                return false;
            }
        }
        if let Some((min, max)) = self.saturation {
            if saturation < min || saturation > max {
                return false;
            }
        }
        if let Some((min, max)) = self.lightness {
            if lightness < min || lightness > max {
                return false;
            }
        }
        if let Some((min, max)) = self.alpha {
            let alpha = pixel[3] as f64;
            if alpha < min || alpha > max {
                return false;
            }
        }
        match self.color {
            Some(color) => color_matches(pixel, color, self.tolerance),
            None => true,
        }
    }
}

fn parse_range(value: &Value, what: &str) -> Result<(f64, f64), String> {
    match value {
        Value::Number(number) => {
            let number = number
                .as_f64()
                .ok_or_else(|| format!("{what} must be a number"))?;
            Ok((number, number))
        }
        Value::Array(items) if !items.is_empty() => {
            let first = items[0]
                .as_f64()
                .ok_or_else(|| format!("{what} range must hold numbers"))?;
            let second = items.get(1).and_then(Value::as_f64).unwrap_or(first);
            Ok((first, second))
        }
        Value::Object(map) => {
            let min = map.get("min").and_then(Value::as_f64).unwrap_or(0.0);
            let max = map.get("max").and_then(Value::as_f64).unwrap_or(min);
            Ok((min, max))
        }
        _ => Err(format!(
            "{what} must be a number, [min, max] or {{min, max}}"
        )),
    }
}

/// Saturation/lightness accept 0..1, 0..100 or 0..255 - whichever the number obviously means.
fn unit(value: f64) -> f64 {
    if value <= 1.0 {
        value
    } else if value <= 100.0 {
        value / 100.0
    } else {
        (value / 255.0).min(1.0)
    }
}

/// Alpha accepts 0..1 (a fraction) or 0..255.
fn alpha_value(value: f64) -> f64 {
    if value <= 1.0 {
        value * 255.0
    } else {
        value.min(255.0)
    }
}

fn color_matches(pixel: Rgba<u8>, target: Rgba<u8>, tolerance: u8) -> bool {
    if pixel[3] == 0 && target[3] == 0 {
        return true;
    }
    let rgb = (0..3).all(|channel| pixel[channel].abs_diff(target[channel]) <= tolerance);
    if target[3] != 255 {
        rgb && pixel[3].abs_diff(target[3]) <= tolerance
    } else {
        rgb
    }
}

/// RGB to HSL: hue in degrees, saturation and lightness in 0..1.
fn rgb_to_hsl(pixel: Rgba<u8>) -> (f64, f64, f64) {
    let (r, g, b) = (
        pixel[0] as f64 / 255.0,
        pixel[1] as f64 / 255.0,
        pixel[2] as f64 / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    let hue = if delta <= 1e-9 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / delta) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    let saturation = if delta <= 1e-9 {
        0.0
    } else {
        delta / (1.0 - (2.0 * lightness - 1.0).abs())
    };
    (
        hue.rem_euclid(360.0),
        saturation.clamp(0.0, 1.0),
        lightness.clamp(0.0, 1.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;
    use serde_json::json;

    fn pixels() -> RgbaImage {
        let mut image = RgbaImage::new(3, 2);
        image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        image.put_pixel(1, 0, Rgba([250, 5, 5, 255]));
        image.put_pixel(2, 0, Rgba([0, 255, 0, 255]));
        image.put_pixel(0, 1, Rgba([0, 0, 255, 255]));
        image.put_pixel(1, 1, Rgba([128, 128, 128, 128]));
        image.put_pixel(2, 1, Rgba([0, 0, 0, 0]));
        image
    }

    #[test]
    fn rect_is_clipped_and_counted() {
        let mask = Mask::rect(4, 4, [1, 1, 2, 2]).unwrap();
        assert_eq!(mask.count(), 4);
        assert_eq!(mask.bounds(), Some([1, 1, 2, 2]));
        assert!(mask.contains(1, 1));
        assert!(!mask.contains(0, 0));
        // Sticking out of the canvas selects only the visible part.
        let clipped = Mask::rect(4, 4, [-1, -1, 3, 3]).unwrap();
        assert_eq!(clipped.count(), 4);
        assert_eq!(clipped.bounds(), Some([0, 0, 2, 2]));
        // Empty and negative sizes select nothing.
        assert!(Mask::rect(4, 4, [1, 1, 0, 2]).unwrap().is_empty());
        assert!(Mask::rect(4, 4, [1, 1, -3, 2]).unwrap().is_empty());
        assert_eq!(Mask::rect(4, 4, [1, 1, 2, 2]).unwrap().bounds(), Some([1, 1, 2, 2]));
    }

    #[test]
    fn from_image_keeps_visible_pixels() {
        let image = pixels();
        let mask = Mask::from_image(&image).unwrap();
        assert_eq!(mask.count(), 5);
        assert!(!mask.contains(2, 1));
    }

    #[test]
    fn from_predicate_selects_by_color() {
        let image = pixels();
        let mask = Mask::from_predicate(&image, |pixel| pixel[0] > 200).unwrap();
        assert_eq!(mask.count(), 2);
        assert!(mask.contains(0, 0));
        assert!(mask.contains(1, 0));
    }

    #[test]
    fn color_selects_hex_with_tolerance() {
        let image = pixels();
        let base = Mask::from_predicate(&image, |_| true).unwrap();
        let exact = base.color(&image, &json!({ "color": "#ff0000" })).unwrap();
        assert_eq!(exact.count(), 1);
        let tolerant = base
            .color(&image, &json!({ "color": "#ff0000", "tolerance": 10 }))
            .unwrap();
        assert_eq!(tolerant.count(), 2);
    }

    #[test]
    fn color_selects_hue_and_alpha_ranges() {
        let image = pixels();
        let base = Mask::from_predicate(&image, |_| true).unwrap();
        // Green is hue 120; reds/blue are not.
        let green = base.color(&image, &json!({ "hue": [100, 140] })).unwrap();
        assert_eq!(green.count(), 1);
        assert!(green.contains(2, 0));
        // A wrapping hue range includes both ends.
        let reds = base.color(&image, &json!({ "hue": [350, 10] })).unwrap();
        assert_eq!(reds.count(), 2);
        // The half-transparent gray is the only pixel in the alpha range.
        let translucent = base.color(&image, &json!({ "alpha": [100, 200] })).unwrap();
        assert_eq!(translucent.count(), 1);
        assert!(translucent.contains(1, 1));
    }

    #[test]
    fn intersect_and_invert_combine_masks() {
        let left = Mask::rect(4, 4, [0, 0, 2, 4]).unwrap();
        let top = Mask::rect(4, 4, [0, 0, 4, 2]).unwrap();
        let corner = left.intersect(&top).unwrap();
        assert_eq!(corner.count(), 4);
        assert_eq!(corner.bounds(), Some([0, 0, 2, 2]));
        let inverted = corner.invert();
        assert_eq!(inverted.count(), 12);
        assert!(!inverted.contains(0, 0));
        assert!(inverted.contains(3, 3));
    }

    #[test]
    fn a_mask_image_reads_alpha_or_lightness() {
        // An opaque black-and-white mask selects the light pixels.
        let mut opaque = RgbaImage::from_pixel(2, 1, Rgba([0, 0, 0, 255]));
        opaque.put_pixel(1, 0, Rgba([255, 255, 255, 255]));
        let mask = mask_image_at(&opaque, 2, 1).unwrap();
        assert!(!mask.contains(0, 0));
        assert!(mask.contains(1, 0));
        // With transparency, visible pixels are the selection.
        let mut alpha = RgbaImage::new(2, 1);
        alpha.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        let mask = mask_image_at(&alpha, 2, 1).unwrap();
        assert!(mask.contains(0, 0));
        assert!(!mask.contains(1, 0));
        // A differently sized mask image is resampled nearest-neighbour.
        let mask = mask_image_at(&opaque, 4, 2).unwrap();
        assert!(!mask.contains(0, 0));
        assert!(mask.contains(2, 0));
    }

    #[test]
    fn from_args_reads_region_mask_and_none() {
        let image = pixels();
        assert!(Mask::from_args(&image, &json!({})).unwrap().is_none());
        let region = Mask::from_args(&image, &json!({ "region": [1, 0, 2, 1] }))
            .unwrap()
            .unwrap();
        assert_eq!(region.bounds(), Some([1, 0, 2, 1]));
        // A mask without a region starts from the whole image.
        let hue = Mask::from_args(&image, &json!({ "mask": { "hue": [100, 140] } }))
            .unwrap()
            .unwrap();
        assert_eq!(hue.count(), 1);
        // Region and color intersect.
        let combined = Mask::from_args(
            &image,
            &json!({ "region": [0, 0, 2, 2], "mask": { "color": "#ff0000" } }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(combined.count(), 1);
        assert!(combined.contains(0, 0));
        // The object form of a region is accepted too.
        let object = Mask::from_args(
            &image,
            &json!({ "region": { "x": 2, "y": 0, "width": 1, "height": 1 } }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(object.bounds(), Some([2, 0, 1, 1]));
    }

    #[test]
    fn a_mask_cannot_be_applied_to_a_different_image_size() {
        let image = pixels();
        let mask = Mask::rect(10, 10, [0, 0, 5, 5]).unwrap();
        assert!(mask.color(&image, &json!({ "hue": [0, 360] })).is_err());
    }

    #[test]
    fn an_oversized_mask_is_an_error_not_an_empty_selection() {
        // 65536 x 65536 is 4 G pixels - over the cap, and refused before allocating anything.
        let error = Mask::rect(1 << 16, 1 << 16, [0, 0, 10, 10]).expect_err("over the cap");
        assert!(error.contains("cap"), "{error}");
        // A mask that fits still works.
        assert!(Mask::rect(1024, 1024, [0, 0, 10, 10]).is_ok());
    }
}
