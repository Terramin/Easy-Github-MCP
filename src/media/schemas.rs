//! JSON Schemas for every tool. They are what an MCP client hands to the model, so the
//! descriptions carry the details a caller cannot guess (coordinate origin, defaults, formats).

use serde_json::{json, Map, Value};

fn object(properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let map: Map<String, Value> = properties.into_iter().map(|(key, value)| (key.to_string(), value)).collect();
    json!({ "type": "object", "properties": map, "required": required })
}

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn boolean(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn integer(description: &str, min: i64, max: i64) -> Value {
    json!({ "type": "integer", "minimum": min, "maximum": max, "description": description })
}

fn number(description: &str) -> Value {
    json!({ "type": "number", "description": description })
}

fn enumeration(values: &[&str], description: &str) -> Value {
    json!({ "type": "string", "enum": values, "description": description })
}

fn color(description: &str) -> Value {
    json!({
        "oneOf": [
            { "type": "string", "description": "#rgb, #rrggbb, #rrggbbaa, a named color or \"transparent\"" },
            { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 4, "description": "[r, g, b] or [r, g, b, a], 0-255" },
            { "type": "object", "description": "{r, g, b, a} or {\"hex\": \"#rrggbb\"}" }
        ],
        "description": description
    })
}

fn vector(description: &str) -> Value {
    json!({
        "oneOf": [
            { "type": "number" },
            { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 3 }
        ],
        "description": description
    })
}

fn path_in(description: &str) -> Value {
    string(description)
}

fn output() -> Value {
    string("Where to write the result. Defaults to the input path (the image or mesh is overwritten).")
}

fn preview() -> Value {
    boolean("Include a small inline PNG preview of the result in the tool response (default false).")
}

fn preview_size() -> Value {
    integer("Longest side of the inline preview in pixels (default 384).", 64, 1024)
}

fn draw_preview_size() -> Value {
    integer("Longest side of the inline preview in pixels (default 512).", 16, 2048)
}

/// A hue/saturation/lightness/alpha range: one number (exact), [min, max] or {min, max}.
fn color_range(description: &str) -> Value {
    json!({
        "oneOf": [
            { "type": "number" },
            { "type": "array", "items": { "type": "number" }, "minItems": 1, "maxItems": 2 },
            { "type": "object", "properties": { "min": { "type": "number" }, "max": { "type": "number" } } }
        ],
        "description": description
    })
}

/// The `mask` color spec `mask::ColorSpec` reads: a bare color, or an object of color plus
/// ranges (all given criteria are ANDed).
fn mask_spec() -> Value {
    json!({
        "oneOf": [
            { "type": "string", "description": "A color like \"#ff0000\" or \"red\"." },
            { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 4, "description": "[r, g, b] or [r, g, b, a]." },
            {
                "type": "object",
                "properties": {
                    "color": color("Color to match."),
                    "hex": { "type": "string", "description": "Color as hex, instead of color." },
                    "r": { "type": "number" }, "g": { "type": "number" }, "b": { "type": "number" }, "a": { "type": "number" },
                    "tolerance": { "type": "integer", "minimum": 0, "maximum": 255, "description": "Per-channel tolerance, default 0." },
                    "hue": color_range("Hue range in degrees."),
                    "saturation": color_range("Saturation range (0-1, 0-100 or 0-255)."),
                    "lightness": color_range("Lightness range (0-1, 0-100 or 0-255)."),
                    "alpha": color_range("Alpha range (0-1 or 0-255).")
                }
            }
        ],
        "description": "Select pixels by color: a color, or {color, tolerance, hue, saturation, lightness, alpha}."
    })
}

/// The selection arguments `mask::Mask::from_args` reads: all of them intersect, so a call can
/// say "the red pixels inside this box". No selection means the whole image.
fn region_selection() -> Vec<(&'static str, Value)> {
    vec![
        (
            "region",
            json!({
                "oneOf": [
                    { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4 },
                    { "type": "object", "properties": {
                        "x": { "type": "integer" }, "y": { "type": "integer" },
                        "width": { "type": "integer" }, "height": { "type": "integer" }
                    }, "required": ["x", "y", "width", "height"] }
                ],
                "description": "Only edit inside [x, y, width, height] (clipped to the image)."
            }),
        ),
        ("mask", mask_spec()),
        ("mask_from", string("Path to a mask image: its visible pixels (alpha, or white on black when opaque) select what is edited; resized to the image.")),
        ("mask_invert", boolean("Edit everything outside the selection instead.")),
    ]
}

fn position() -> Value {
    vector("Translation [x, y, z].")
}

fn rotation() -> Value {
    vector("Euler rotation in degrees [x, y, z], applied X then Y then Z.")
}

fn scale() -> Value {
    vector("Scale [x, y, z] or one number.")
}

/// The OBJ writer options every mesh tool that saves a mesh accepts: `mesh_io::save` reads them
/// from the same argument object, so one list keeps the schemas and the writer together.
fn obj_export_options() -> Vec<(&'static str, Value)> {
    vec![
        ("mtllib", string("OBJ: the name written after mtllib (default <output>.mtl). A resource location like arcaneresearch:item/scanner is written verbatim.")),
        ("write_mtl", boolean("OBJ: also write the .mtl file next to the output (default true).")),
        ("texture_path", string("OBJ: the map_Kd name for every textured material, written verbatim and not copied (e.g. arcaneresearch:item/scanner).")),
        ("copy_textures", boolean("OBJ: copy texture files next to the output (default true, ignored when texture_path is set).")),
        ("normals", enumeration(&["none", "flat", "smooth"], "OBJ: write vn normals - none (default), one per face, or one per vertex.")),
        ("dedupe_uv", boolean("OBJ: drop duplicate and unused vt entries (default true).")),
        ("flip_v", boolean("OBJ: write v unchanged instead of 1-v (for Minecraft-style top-down textures).")),
    ]
}

pub fn schema(name: &str) -> Value {
    let mut value = match name {
        // -------------------------------------------------------------------------------------
        // Canvas and pixels
        // -------------------------------------------------------------------------------------
        "draw_create" => object(
            vec![
                ("path", string("Output path, e.g. sprite.png (png, jpg, gif, bmp, ico, tif, webp).")),
                ("width", integer("Canvas width in pixels.", 1, 8192)),
                ("height", integer("Canvas height in pixels.", 1, 8192)),
                ("background", color("Starting color. Transparent when omitted.")),
                ("preview", preview()),
            ],
            &["path", "width", "height"],
        ),
        "draw_pixels" => object(
            vec![
                ("path", path_in("Image to paint on.")),
                (
                    "points",
                    json!({
                        "type": "array",
                        "description": "Pixels to set: {x, y, color} or [x, y, color].",
                        "items": { "oneOf": [
                            { "type": "object", "properties": { "x": { "type": "integer" }, "y": { "type": "integer" }, "color": color("Pixel color.") }, "required": ["x", "y", "color"] },
                            { "type": "array", "minItems": 3, "maxItems": 3 }
                        ] }
                    }),
                ),
                (
                    "rects",
                    json!({
                        "type": "array",
                        "description": "Rectangles to fill: {x, y, width, height, color}.",
                        "items": { "type": "object", "properties": {
                            "x": { "type": "integer" }, "y": { "type": "integer" },
                            "width": { "type": "integer" }, "height": { "type": "integer" },
                            "color": color("Fill color.")
                        }, "required": ["width", "height", "color"] }
                    }),
                ),
                ("opacity", number("0-1, default 1.")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_pixel_art" => object(
            vec![
                ("path", string("Output image path.")),
                (
                    "rows",
                    json!({
                        "oneOf": [
                            { "type": "array", "items": { "type": "string" }, "description": "One string per pixel row, e.g. [\"..RR..\", \".R..R.\"]" },
                            { "type": "string", "description": "All rows in one multi-line string. Empty rows and trailing spaces are kept as written." }
                        ],
                        "description": "The sprite, one character per pixel. Characters are looked up in the palette."
                    }),
                ),
                (
                    "palette",
                    json!({
                        "oneOf": [
                            { "type": "string", "description": "A built-in palette name: pico8, gameboy, sweetie16, dawnbringer16, cga, grayscale, bw (characters 0-9a-f)." },
                            { "type": "array", "description": "Colors, mapped to characters 0-9a-f in order." },
                            { "type": "object", "description": "Character -> color, e.g. {\"R\": \"#ff0044\", \".\": \"transparent\"}." }
                        ],
                        "description": "What each character means."
                    }),
                ),
                ("background", string("Character treated as transparent, default '.'.")),
                ("scale", integer("Nearest-neighbour upscale factor, default 1.", 1, 64)),
                ("outline", boolean("Add a one-pixel outline around the sprite.")),
                ("outline_color", color("Outline color, default black.")),
                ("preview", preview()),
            ],
            &["path", "rows", "palette"],
        ),
        "draw_shapes" => {
            let mut properties = vec![
                ("path", path_in("Image to draw on.")),
                (
                    "shapes",
                    json!({
                        "type": "array",
                        "description": "Shapes drawn in order. Types: line {x1,y1,x2,y2,color,width}; rect {x,y,width,height,radius,fill,stroke,stroke_width}; ellipse {x,y,width,height,fill,stroke} or {cx,cy,rx,ry}; circle {cx,cy,radius}; polygon/triangle {points:[[x,y],...],fill,stroke}; polyline {points,color,width}. Every shape also takes opacity and its own region/mask.",
                        "items": { "type": "object", "properties": { "type": { "type": "string" } }, "required": ["type"] }
                    }),
                ),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path", "shapes"])
        }
        "draw_fill" => {
            let mut properties = vec![
                ("path", path_in("Image to fill.")),
                ("x", integer("Start pixel x (flood fill).", -100000, 100000)),
                ("y", integer("Start pixel y (flood fill).", -100000, 100000)),
                ("from", color("The color to replace. Defaults to the pixel at x,y.")),
                ("color", color("The new color.")),
                ("tolerance", integer("0-255 channel tolerance, default 0.", 0, 255)),
                ("mode", enumeration(&["flood", "global"], "flood (default) fills the connected region; global replaces every matching pixel.")),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path", "color"])
        }
        "draw_gradient" => {
            let mut properties = vec![
                ("path", path_in("Image to paint on.")),
                ("kind", enumeration(&["linear", "radial"], "Gradient type, default linear.")),
                (
                    "stops",
                    json!({
                        "type": "array",
                        "description": "Optional color stops: {position: 0..1, color} or [position, color]. Overrides from/to.",
                        "items": { "oneOf": [
                            { "type": "object", "properties": { "position": { "type": "number" }, "color": color("Stop color.") }, "required": ["color"] },
                            { "type": "array", "minItems": 2, "maxItems": 2 }
                        ] }
                    }),
                ),
                ("from", color("First color when stops is omitted (default black).")),
                ("to", color("Last color when stops is omitted (default white).")),
                ("x1", number("Linear start x (default: the region's left edge).")),
                ("y1", number("Linear start y (default: the region's top edge).")),
                ("x2", number("Linear end x (default: the region's right edge).")),
                ("y2", number("Linear end y (default: the region's bottom edge).")),
                ("cx", number("Radial center x (default: the region's center).")),
                ("cy", number("Radial center y (default: the region's center).")),
                ("radius", number("Radial radius (default half the region's longest side).")),
                ("inner_radius", number("Radial inner radius, for rings.")),
                ("x", integer("Region left edge, default 0. Each region key stands on its own.", -100000, 100000)),
                ("y", integer("Region top edge, default 0.", -100000, 100000)),
                ("width", integer("Region width, default the rest of the image width.", 1, 8192)),
                ("height", integer("Region height, default the rest of the image height.", 1, 8192)),
                ("opacity", number("0-1, default 1.")),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path"])
        }
        "draw_text" => {
            let mut properties = vec![
                ("path", path_in("Image to draw on.")),
                ("text", string("Text to draw. \\n starts a new line.")),
                ("x", integer("Anchor x, default 0.", -100000, 100000)),
                ("y", integer("Anchor y, default 0.", -100000, 100000)),
                ("scale", integer("Pixel font scale, default 1.", 1, 64)),
                ("color", color("Text color, default white.")),
                ("opacity", number("0-1, default 1.")),
                ("line_spacing", integer("Extra pixels between lines, default 2.", 0, 1024)),
                ("align", enumeration(&["left", "center", "right"], "How x is interpreted.")),
                ("background", color("Optional background box behind the text.")),
                ("padding", integer("Background padding, default 2.", 0, 1024)),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path", "text"])
        }

        // -------------------------------------------------------------------------------------
        // Pixel art
        // -------------------------------------------------------------------------------------
        "draw_outline" => object(
            vec![
                ("path", path_in("Image to outline.")),
                ("color", color("Outline color, default black.")),
                ("thickness", integer("Pixels, default 1.", 1, 32)),
                ("mode", enumeration(&["outside", "inside"], "Grow the outline outside (default), or paint thickness rings inward from the edge.")),
                ("diagonal", boolean("Also count diagonal neighbours.")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_dither" => object(
            vec![
                ("path", path_in("Image to dither.")),
                (
                    "palette",
                    json!({
                        "oneOf": [{ "type": "string" }, { "type": "array" }],
                        "description": "Target palette: a built-in name or an array of colors. Default bw."
                    }),
                ),
                ("algorithm", enumeration(&["floyd", "atkinson", "ordered", "none"], "Error diffusion (default floyd), ordered Bayer, or plain nearest-color mapping.")),
                ("matrix", integer("Bayer matrix size: 4 (default) or 8.", 4, 8)),
                ("strength", number("0-1 error diffusion strength, default 1.")),
                ("spread", number("Ordered dithering spread, default 64.")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_palette_extract" => object(
            vec![
                ("path", path_in("Image to analyze.")),
                ("count", integer("Maximum palette size, default 16.", 1, 256)),
                ("top", integer("How many entries to include in the text summary, default 8.", 1, 64)),
            ],
            &["path"],
        ),
        "draw_palette_apply" => object(
            vec![
                ("path", path_in("Image to remap.")),
                (
                    "palette",
                    json!({
                        "oneOf": [{ "type": "string" }, { "type": "array" }],
                        "description": "Target palette: a built-in name or an array of colors."
                    }),
                ),
                ("alpha_threshold", integer("Pixels below this alpha become transparent, default 1.", 0, 255)),
                ("keep_alpha", boolean("Keep each pixel's original alpha (default true).")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path", "palette"],
        ),
        "draw_color_replace" => object(
            vec![
                ("path", path_in("Image to edit.")),
                (
                    "replacements",
                    json!({
                        "type": "array",
                        "description": "Replacements: {from, to, tolerance}. When omitted, the top-level from/to are used.",
                        "items": { "type": "object", "properties": {
                            "from": color("Old color."), "to": color("New color."), "tolerance": { "type": "integer", "minimum": 0, "maximum": 255 }
                        }, "required": ["from", "to"] }
                    }),
                ),
                ("from", color("Old color when replacements is omitted.")),
                ("to", color("New color when replacements is omitted.")),
                ("tolerance", integer("0-255 channel tolerance.", 0, 255)),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_sprite_sheet" => object(
            vec![
                ("action", enumeration(&["pack", "slice"], "pack (default) builds a sheet from frames; slice cuts a sheet into frames.")),
                (
                    "frames",
                    json!({ "type": "array", "items": { "type": "string" }, "description": "pack: image paths, in order." }),
                ),
                ("output", string("pack: sheet path. slice writes one file per frame, so it takes output_prefix instead.")),
                ("columns", integer("pack/slice: cells per row.", 1, 1024)),
                ("cell_width", integer("Cell width. pack: defaults to the widest frame; slice: required.", 1, 8192)),
                ("cell_height", integer("Cell height. pack: defaults to the tallest frame; slice: required.", 1, 8192)),
                ("padding", integer("Pixels between cells, default 0.", 0, 256)),
                ("background", color("pack: color between frames, transparent by default.")),
                ("path", path_in("slice: the sheet image.")),
                ("rows", integer("slice: cells per column.", 1, 1024)),
                ("count", integer("slice: how many frames to cut.", 1, 100000)),
                ("output_prefix", string("slice: prefix for frame files, e.g. frames/frame (writes frames/frame_000.png).")),
                ("preview", preview()),
            ],
            &[],
        ),
        "draw_animation" => object(
            vec![
                ("output", string("GIF output path (must end in .gif).")),
                (
                    "frames",
                    json!({
                        "type": "array",
                        "description": "Frame paths, or {path, delay_ms} objects.",
                        "items": { "oneOf": [{ "type": "string" }, { "type": "object", "properties": { "path": { "type": "string" }, "delay_ms": { "type": "integer" } }, "required": ["path"] }] }
                    }),
                ),
                ("delay_ms", integer("Delay per frame when the frame does not set one, default 100.", 10, 60000)),
                ("loop", boolean("Loop forever, default true.")),
                ("background", color("Color behind frames of different sizes, transparent by default.")),
                ("preview", boolean("Return the finished GIF inline.")),
            ],
            &["output", "frames"],
        ),

        // -------------------------------------------------------------------------------------
        // Image editing
        // -------------------------------------------------------------------------------------
        "draw_resize" => object(
            vec![
                ("path", path_in("Image to resize.")),
                ("width", integer("Target width. Omit one side to keep the aspect ratio.", 1, 16384)),
                ("height", integer("Target height.", 1, 16384)),
                ("scale", number("Multiplier when width and height are omitted.")),
                ("filter", enumeration(&["nearest", "bilinear", "lanczos3", "catmullrom", "gaussian"], "Resampling filter, default bilinear. Use nearest for pixel art.")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_crop" => object(
            vec![
                ("path", path_in("Image to crop.")),
                ("x", integer("Left edge.", 0, 8192)),
                ("y", integer("Top edge.", 0, 8192)),
                ("width", integer("Crop width.", 1, 8192)),
                ("height", integer("Crop height.", 1, 8192)),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path", "x", "y", "width", "height"],
        ),
        "draw_rotate" => object(
            vec![
                ("path", path_in("Image to rotate.")),
                ("degrees", number("Clockwise rotation in degrees.")),
                ("expand", boolean("Grow the canvas to fit (default true).")),
                ("background", color("Color of the new corners, transparent by default.")),
                ("filter", enumeration(&["nearest", "bilinear"], "Sampling for non-90-degree angles, default bilinear.")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path", "degrees"],
        ),
        "draw_flip" => object(
            vec![
                ("path", path_in("Image to flip.")),
                ("direction", enumeration(&["horizontal", "vertical", "both"], "Default horizontal.")),
                ("output", output()),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_composite" => object(
            vec![
                ("base", path_in("Background image.")),
                ("overlay", path_in("Image pasted on top.")),
                ("x", integer("Left position of the overlay, default 0.", -100000, 100000)),
                ("y", integer("Top position of the overlay, default 0.", -100000, 100000)),
                ("opacity", number("0-1, default 1.")),
                (
                    "blend",
                    enumeration(
                        &["normal", "multiply", "screen", "overlay", "add", "subtract", "difference", "darken", "lighten"],
                        "Blend mode, default normal."
                    ),
                ),
                ("output", string("Where to save. Defaults to overwriting the base image.")),
                ("preview", preview()),
            ],
            &["base", "overlay"],
        ),
        "draw_stamp" => {
            let mut properties = vec![
                ("path", path_in("Image to stamp onto.")),
                ("sprite", path_in("Sprite image to paste (stamp, overlay and source are aliases).")),
                ("x", integer("Left edge of the sprite's rotated bounding box, default 0.", -100000, 100000)),
                ("y", integer("Top edge of the sprite's rotated bounding box, default 0.", -100000, 100000)),
                ("scale", number("Sprite scale factor, default 1 (0.0001-256).")),
                ("rotation", number("Rotation in degrees clockwise (`degrees` is an alias).")),
                (
                    "flip",
                    json!({
                        "oneOf": [{ "type": "boolean" }, { "type": "string", "enum": ["horizontal", "vertical", "both"] }],
                        "description": "Mirror the sprite: true/\"horizontal\", \"vertical\" or \"both\"."
                    }),
                ),
                ("flip_x", boolean("Mirror horizontally (when flip is not given).")),
                ("flip_y", boolean("Mirror vertically (when flip is not given).")),
                ("opacity", number("0-1, default 1.")),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path", "sprite"])
        }
        "draw_inpaint" => {
            let mut properties = vec![
                ("path", path_in("Image to repair. Give a region, mask or mask_from - that is what says which pixels to inpaint.")),
                ("iterations", integer("Diffusion passes, default 64.", 0, 1024)),
                ("source", path_in("Copy the selected pixels from this image instead of diffusing.")),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path"])
        }
        "draw_convert" => object(
            vec![
                ("path", path_in("Image to convert.")),
                ("output", string("Target path. Its extension picks the format.")),
                ("format", string("Format when output is omitted, e.g. png, jpeg, gif, bmp, ico, tiff, webp. When output is given it must agree with the extension.")),
                ("quality", integer("JPEG quality 1-100.", 1, 100)),
                ("preview", preview()),
            ],
            &["path"],
        ),
        "draw_effect" => {
            let mut properties = vec![
                ("path", path_in("Image to process.")),
                (
                    "effect",
                    enumeration(
                        &[
                            "blur", "sharpen", "emboss", "edge", "grayscale", "invert", "sepia", "posterize", "threshold", "brightness",
                            "contrast", "saturation", "hue", "noise", "pixelate",
                        ],
                        "What to do.",
                    ),
                ),
                ("radius", integer("Blur/sharpen/pixelate radius or block size, default 2.", 1, 128)),
                (
                    "amount",
                    number("Strength: blur radius is separate; sharpen 1, posterize 4, threshold 128, brightness 32, contrast 0.5, saturation 1.5, hue degrees 90, noise 24."),
                ),
                ("match", boolean("noise: scale the amplitude with the local brightness (dark areas stay calm), default false.")),
                ("output", output()),
                ("preview", preview()),
            ];
            properties.extend(region_selection());
            object(properties, &["path", "effect"])
        }
        "draw_icon" => object(
            vec![
                ("path", path_in("Source image (square works best).")),
                ("output", string("ICO path (must end in .ico). Defaults to the source name with .ico.")),
                (
                    "sizes",
                    json!({
                        "type": "array",
                        "items": { "type": "integer", "minimum": 1, "maximum": 256 },
                        "minItems": 1,
                        "maxItems": 16,
                        "description": "Sizes to embed (default 16, 24, 32, 48, 64, 128, 256), at most 16 unique sizes."
                    }),
                ),
                ("filter", enumeration(&["nearest", "bilinear", "lanczos3", "catmullrom", "gaussian"], "Resampling filter, default lanczos3.")),
                ("preview", preview()),
            ],
            &["path"],
        ),

        // -------------------------------------------------------------------------------------
        // Analysis and files
        // -------------------------------------------------------------------------------------
        "draw_analyze" => object(
            vec![
                ("path", path_in("Image to inspect.")),
                ("top", integer("How many dominant colors to list, default 8.", 1, 64)),
            ],
            &["path"],
        ),
        "draw_select_color" => {
            // The color criteria are `mask` itself: with a region/mask wrapper the wrapper
            // narrows and `mask` is the color spec; without one, top-level criteria are read.
            let mut properties = vec![
                ("path", path_in("Image to inspect.")),
                ("color", color("Color to select when no region/mask wrapper is given.")),
                ("tolerance", integer("0-255 channel tolerance, default 0.", 0, 255)),
                ("hue", color_range("Hue range in degrees.")),
                ("saturation", color_range("Saturation range (0-1, 0-100 or 0-255).")),
                ("lightness", color_range("Lightness range (0-1, 0-100 or 0-255).")),
                ("alpha", color_range("Alpha range (0-1 or 0-255).")),
                ("top", integer("How many dominant colors to list, default 8.", 1, 64)),
                ("mask_output", string("Optional path to write the selection as a black-and-white PNG (`output_mask` is an alias).")),
            ];
            properties.extend(region_selection());
            object(properties, &["path"])
        }
        "draw_diff" => object(
            vec![
                ("a", path_in("First image (first, base and path are aliases).")),
                ("b", path_in("Second image (second, other and compare are aliases).")),
                ("tolerance", integer("Channel difference under which a pixel counts as unchanged, default 0.", 0, 255)),
                ("output", string("Optional path for a red-on-transparent difference image.")),
            ],
            &["a", "b"],
        ),
        "draw_preview" => object(
            vec![
                ("path", path_in("Image to show.")),
                ("scale", integer("Nearest-neighbour upscale before showing, default 1 (great for pixel art).", 1, 32)),
                ("grid", boolean("Draw a pixel grid over the preview.")),
                ("background", color("Composite the image over this color instead of keeping transparency.")),
                ("checker", boolean("Composite over a checkerboard so transparency is visible.")),
                ("max_size", integer("Longest side of the returned image, default 1024.", 16, 4096)),
            ],
            &["path"],
        ),
        "draw_list_files" => object(
            vec![
                ("path", string("Folder to list, relative to the workspace. Defaults to the workspace root.")),
                ("depth", integer("How deep to recurse, default 3.", 0, 10)),
                ("limit", integer("Maximum entries, default 200.", 1, 2000)),
            ],
            &[],
        ),
        "draw_delete" => object(vec![("path", path_in("File to delete."))], &["path"]),
        "workspace_info" => object(vec![], &[]),
        "access_request" => crate::media::access::schema(),
        "batch" => crate::media::batch::schema(),
        "file_history" => object(
            vec![
                ("path", path_in("File whose saved versions to look at.")),
                ("action", enumeration(&["list", "restore", "restore_to"], "list (default), restore the n-th previous version, or restore_to a listed index.")),
                ("limit", integer("list: how many versions to return, default 20.", 1, 100)),
                ("steps", integer("restore: how many versions back, default 1.", 1, 20)),
                ("index", integer("restore_to: the index from list.", 0, 1000)),
                ("base", string("Folder that relative paths resolve against, inside an allowed root.")),
            ],
            &["path"],
        ),

        // -------------------------------------------------------------------------------------
        // 3D
        // -------------------------------------------------------------------------------------
        "mesh_primitive" => object(
            vec![
                ("path", string("Output mesh path (.obj, .stl, .ply, .gltf, .glb).")),
                (
                    "shape",
                    enumeration(
                        &["cube", "plane", "sphere", "icosphere", "cylinder", "cone", "torus", "capsule", "torus_knot"],
                        "What to build.",
                    ),
                ),
                ("size", vector("Cube size [x, y, z] or plane size (x = width, z = depth).")),
                ("radius", number("Sphere/cylinder/cone/capsule radius, default 0.5.")),
                ("height", number("Cylinder/cone/capsule height, default 1.")),
                ("segments", integer("Around-the-axis segments, default 32.", 3, 256)),
                ("rings", integer("Sphere/capsule rings, default 16.", 2, 256)),
                ("sides", integer("Torus tube sides, default 12.", 3, 256)),
                ("subdivisions", integer("Icosphere subdivisions, default 2.", 0, 5)),
                ("major_radius", number("Torus ring radius, default 0.5.")),
                ("minor_radius", number("Torus tube radius, default 0.2.")),
                ("tube", number("Torus knot tube radius, default 0.1.")),
                ("p", integer("Torus knot p, default 2.", 1, 16)),
                ("q", integer("Torus knot q, default 3.", 1, 16)),
                ("caps", boolean("Cap cylinders and cones (default true).")),
                ("color", color("Material color, default #c8c8c8.")),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
            ],
            &["path", "shape"],
        ),
        "mesh_cube" => object(
            vec![
                ("path", string("Output mesh path.")),
                ("from", vector("Minimum corner, default [0, 0, 0].")),
                ("to", vector("Maximum corner, default [1, 1, 1].")),
                ("origin", vector("Rotation pivot, default the cube center.")),
                ("pivot", vector("Alias of origin.")),
                ("rotation", rotation()),
                ("inflate", number("Expand every side by this much.")),
                ("mirror", boolean("Mirror the texture on every face.")),
                (
                    "box_uv",
                    json!({
                        "oneOf": [
                            { "type": "boolean" },
                            { "type": "object", "properties": { "offset": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 } } }
                        ],
                        "description": "Use the classic Minecraft box UV net (optionally with an offset)."
                    }),
                ),
                ("uv_offset", vector("Box UV offset in texture pixels, [u, v].")),
                (
                    "faces",
                    json!({
                        "type": "object",
                        "description": "Per-face UV rectangles: north/south/east/west/up/down -> [x, y, width, height] or {x, y, width, height, rotation, flip_u, flip_v}."
                    }),
                ),
                ("texture", string("Texture image path.")),
                ("texture_width", integer("Texture width in pixels (default: the texture's, or 64).", 1, 8192)),
                ("texture_height", integer("Texture height in pixels.", 1, 8192)),
                ("color", color("Material tint. White by default when a texture is set.")),
            ],
            &["path"],
        ),
        "mesh_uv_assign" => object(
            vec![
                ("path", path_in("Mesh to edit.")),
                ("output", output()),
                (
                    "directions",
                    json!({ "type": "array", "items": { "enum": ["north", "south", "east", "west", "up", "down", "all"] }, "description": "Which faces to remap (default [\"all\"])." }),
                ),
                ("uv", json!({ "oneOf": [{ "type": "array", "minItems": 4, "maxItems": 4 }, { "type": "object" }], "description": "Texture rectangle [x, y, width, height] or {x, y, width, height, rotation, flip_u, flip_v}." })),
                ("faces", json!({ "type": "object", "description": "Per-direction rectangles, overriding uv: north/south/east/west/up/down -> rectangle." })),
                ("texture", string("Texture image to assign to the remapped faces.")),
                ("material", string("Only faces of this material (name or index).")),
                ("tint", color("Material color for those faces (white by default).")),
                ("texture_width", integer("Texture width in pixels.", 1, 8192)),
                ("texture_height", integer("Texture height in pixels.", 1, 8192)),
            ],
            &["path"],
        ),
        "mesh_symmetry" => object(
            vec![
                ("path", path_in("Mesh to mirror.")),
                ("output", output()),
                ("axis", enumeration(&["x", "y", "z"], "Mirror axis, default x.")),
                ("center", number("Coordinate of the mirror plane (default: the mesh center on that axis).")),
                ("mirror_uv", boolean("Mirror UVs on the copy (default true).")),
                ("weld", boolean("Merge vertices on the mirror plane after combining.")),
            ],
            &["path"],
        ),
        "mesh_import_model" => object(
            vec![
                ("path", string("Minecraft Java model (.json), Bedrock geometry (.geo.json) or .bbmodel.")),
                ("output", string("Output mesh path.")),
                ("texture_dir", string("Where embedded bbmodel textures are written (default: next to the output).")),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
            ],
            &["path", "output"],
        ),
        "mesh_export_model" => object(
            vec![
                ("path", path_in("Mesh to export.")),
                ("output", string("Target .json (Java), .geo.json (Bedrock) or .bbmodel.")),
                ("format", enumeration(&["auto", "java", "bedrock", "bbmodel"], "Override the format guessed from the extension.")),
                ("texture", string("Texture image to reference/embed.")),
                ("texture_width", integer("Texture width in pixels.", 1, 8192)),
                ("texture_height", integer("Texture height in pixels.", 1, 8192)),
                ("name", string("Model name/identifier, default easy-mcp.")),
            ],
            &["path", "output"],
        ),
        "mc_export_bundle" => object(
            vec![
                ("path", path_in("Mesh to bundle.")),
                ("output", string("Resource-pack root folder.")),
                ("namespace", string("Asset namespace, default minecraft.")),
                ("name", string("Item name, default the mesh's file stem.")),
                ("texture", string("Texture image for the item.")),
                ("model", string("Existing Minecraft model json to write back instead of generating one.")),
                ("overwrite", boolean("Replace files that already exist (default false).")),
            ],
            &["path", "output"],
        ),
        "mc_model_lint" => object(
            vec![
                ("path", path_in("OBJ mesh to check.")),
                ("model", string("The Minecraft model json.")),
                ("texture_root", string("Extra folder to resolve the model's textures in.")),
            ],
            &["path", "model"],
        ),
        "mc_display_pose" => object(
            vec![
                ("path", path_in("Mesh to render.")),
                ("model", string("The Minecraft model json with display transforms.")),
                ("view", string("One pose name, or all to render every pose.")),
                ("poses", string("Comma-separated pose names (or an array), when view is not given.")),
                ("width", integer("Image width, default 384.", 64, 2048)),
                ("height", integer("Image height, default 384.", 64, 2048)),
                ("size", integer("Square shorthand for width and height.", 64, 2048)),
                ("background", color("Background color.")),
                ("yaw", number("Camera yaw in degrees, default 35.")),
                ("pitch", number("Camera pitch in degrees, default 25.")),
                ("zoom", number("Zoom factor, default 1.")),
                ("orthographic", boolean("Use an orthographic camera.")),
                ("supersample", integer("Antialiasing: 1 (off), 2 (default), 3 or 4.", 1, 4)),
            ],
            &["path", "model"],
        ),
        "mesh_turntable" => object(
            vec![
                ("path", path_in("Mesh to spin.")),
                ("output", string("GIF output path.")),
                ("frames", integer("Number of frames, default 24.", 2, 240)),
                ("size", integer("Square image size, default 384.", 64, 1024)),
                ("delay_ms", integer("Delay per frame, default 80.", 10, 5000)),
                ("pitch", number("Camera pitch in degrees, default 20.")),
                ("start", number("Starting yaw in degrees, default 35.")),
                ("clockwise", boolean("Spin clockwise (default true).")),
                ("background", color("Background color.")),
                ("mode", enumeration(&["material", "solid", "clay", "normal", "uv", "depth"], "Render mode.")),
                ("color", color("solid mode color.")),
                ("wireframe", boolean("Overlay triangle edges.")),
                ("smooth", boolean("Crease-aware smooth shading (default true).")),
                ("texture_filter", enumeration(&["nearest", "linear"], "Texture sampling, default nearest.")),
                ("orthographic", boolean("Use an orthographic camera.")),
                ("zoom", number("Zoom factor, default 1.")),
            ],
            &["path", "output"],
        ),
        "mesh_extrude" => object(
            vec![
                ("path", string("Output mesh path.")),
                (
                    "points",
                    json!({ "type": "array", "description": "2D profile in order, [x, y] or {x, y}. Concave polygons are triangulated.", "items": { "oneOf": [{ "type": "array", "minItems": 2, "maxItems": 2 }, { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" } }, "required": ["x", "y"] }] } }),
                ),
                ("depth", number("Extrusion depth along z, default 1.")),
                ("center", boolean("Center the extrusion on z (default true).")),
                ("caps", boolean("Close both ends (default true).")),
                ("color", color("Material color.")),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
            ],
            &["path", "points"],
        ),
        "mesh_lathe" => object(
            vec![
                ("path", string("Output mesh path.")),
                (
                    "profile",
                    json!({ "type": "array", "description": "Profile points [radius, y] from bottom to top; radius 0 touches the axis.", "items": { "oneOf": [{ "type": "array", "minItems": 2, "maxItems": 2 }, { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" } }, "required": ["x", "y"] }] } }),
                ),
                ("segments", integer("Segments around the axis, default 32.", 3, 512)),
                ("start_angle", number("Rotate the first segment by this many degrees (e.g. 30 for a hexagonal prism seen flat-on).")),
                ("caps", boolean("Close the ends when the profile does not touch the axis (default true).")),
                ("color", color("Material color.")),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
            ],
            &["path", "profile"],
        ),
        "mesh_array" => object(
            vec![
                ("path", path_in("Mesh to duplicate.")),
                ("output", output()),
                ("count", integer("Number of copies, default 3.", 1, 1000)),
                ("kind", enumeration(&["linear", "radial"], "Linear (default) or radial.")),
                ("offset", vector("linear: offset between copies, default [1, 0, 0].")),
                ("axis", enumeration(&["x", "y", "z"], "radial: rotation axis, default y.")),
                ("angle", number("radial: degrees between copies, default 360/count.")),
                ("center", boolean("radial: rotate around the mesh center instead of the origin (default false - the origin is what arranges the copies in a circle).")),
                ("uv_offset", vector("Shift the UVs of each copy by this much more than the previous one, [u, v] (e.g. a different socket per gem).")),
                ("color_from", color("First copy's material color; together with color_to it makes a gradient across the copies.")),
                ("color_to", color("Last copy's material color.")),
            ],
            &["path"],
        ),
        "mesh_from_image" => object(
            vec![
                ("path", path_in("Source image.")),
                ("output", string("Output mesh path.")),
                (
                    "mode",
                    enumeration(
                        &["extrude", "heightmap", "pixel"],
                        "extrude: every opaque pixel becomes a column of `depth`; heightmap: brightness sets the column height; pixel: one voxel per pixel.",
                    ),
                ),
                ("pixel_size", number("World size of one pixel/voxel, default 1.")),
                ("depth", integer("Column depth for extrude, default 1.", 1, 512)),
                ("max_height", integer("Tallest column for heightmap, default 16.", 1, 512)),
                ("threshold", integer("Pixels with alpha below this are skipped, default 1.", 0, 255)),
                ("flip_y", boolean("Flip the image vertically when mapping rows to Z.")),
                ("voxels_output", string("Optional path to also save the voxel model (.voxels.json).")),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
            ],
            &["path", "output"],
        ),
        "mesh_transform" => object(
            vec![
                ("path", path_in("Mesh to transform.")),
                ("output", output()),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
                ("center", boolean("Recenter the mesh on the origin before transforming.")),
                ("size", number("Normalize so the longest side has this size.")),
                ("mirror", enumeration(&["x", "y", "z"], "Mirror across this axis.")),
                ("flip_normals", boolean("Reverse the winding of every face.")),
            ],
            &["path"],
        ),
        "mesh_align" => object(
            vec![
                ("path", path_in("Mesh to align.")),
                ("output", output()),
                (
                    "pairs",
                    json!({
                        "type": "array",
                        "description": "Point correspondences [[from, to], ...] or [{from, to}, ...]; the least-squares rigid transform with uniform scale is applied.",
                        "items": { "oneOf": [
                            { "type": "array", "minItems": 2, "maxItems": 2 },
                            { "type": "object", "properties": { "from": { "type": "array" }, "to": { "type": "array" } }, "required": ["from", "to"] }
                        ] }
                    }),
                ),
            ],
            &["path", "pairs"],
        ),
        "mesh_merge" => object(
            vec![
                ("paths", json!({ "type": "array", "items": { "type": "string" }, "description": "Meshes to combine, in order." })),
                (
                    "transforms",
                    json!({
                        "type": "array",
                        "description": "Optional per-path transform {position, rotation, scale}, applied before merging.",
                        "items": { "type": ["object", "null"] }
                    }),
                ),
                ("output", string("Output mesh path.")),
            ],
            &["paths", "output"],
        ),
        "mesh_material" => object(
            vec![
                ("path", path_in("Mesh to recolor.")),
                ("output", output()),
                ("action", enumeration(&["set", "replace", "gradient", "rename"], "What to do with the colors, default set. rename changes material names.")),
                ("color", color("set: the new color.")),
                ("from", color("replace/gradient: the old color / the start color; rename: the old name.")),
                ("to", color("replace/gradient: the new color / the end color; rename: the new name.")),
                ("map", json!({ "type": "object", "description": "rename: {old name: new name}." })),
                ("tolerance", integer("replace: 0-255 channel tolerance.", 0, 255)),
                ("axis", enumeration(&["x", "y", "z"], "gradient: axis to run along, default y.")),
            ],
            &["path"],
        ),
        "mesh_smooth" => object(
            vec![
                ("path", path_in("Mesh to smooth.")),
                ("output", output()),
                ("iterations", integer("Smoothing passes, default 2.", 1, 50)),
                ("factor", number("How far each pass moves toward the neighbour average, 0-1, default 0.5.")),
                ("keep_boundary", boolean("Leave open borders in place (default true).")),
            ],
            &["path"],
        ),
        "mesh_subdivide" => object(
            vec![
                ("path", path_in("Mesh to subdivide.")),
                ("output", output()),
                ("levels", integer("Loop subdivision levels, default 1 (0 is a no-op). UVs are dropped - unwrap again afterwards.", 0, 3)),
            ],
            &["path"],
        ),
        "mesh_info" => object(vec![("path", path_in("Mesh to inspect."))], &["path"]),
        "mesh_voxelize" => object(
            vec![
                ("path", path_in("Mesh to voxelize.")),
                ("output", string("Output path: .voxels.json, .vox (MagicaVoxel) or any mesh extension.")),
                ("resolution", integer("Voxels along the longest side, default 64.", 4, 192)),
                ("solid", boolean("Fill the interior, not just the surface (default true).")),
            ],
            &["path", "output"],
        ),
        "mesh_from_voxels" => object(
            vec![
                ("output", string("Output mesh path.")),
                ("path", string("A .voxels.json file from mesh_voxelize.")),
                (
                    "layers",
                    json!({
                        "type": "array",
                        "description": "Instead of path: layers from bottom to top, each an array of rows (z) of palette characters (x), or a multi-line string.",
                        "items": { "oneOf": [{ "type": "array", "items": { "type": "string" } }, { "type": "string" }] }
                    }),
                ),
                ("palette", json!({ "oneOf": [{ "type": "string" }, { "type": "object" }], "description": "layers: a palette name or {character: color}; '.' and ' ' are empty." })),
                ("cell", number("World size of one voxel, default 1.")),
                ("position", position()),
                ("rotation", rotation()),
                ("scale", scale()),
            ],
            &["output"],
        ),
        "mesh_revoxel" => object(
            vec![
                ("path", path_in("Voxel model (.vox, .voxels.json) or any mesh to voxelize first.")),
                ("output", string("Output mesh path.")),
                (
                    "style",
                    enumeration(
                        &["cubes", "quads", "triangles"],
                        "cubes: one box per voxel; quads: the surface (merged into big quads when merge is on); triangles: the surface as triangles. Default quads.",
                    ),
                ),
                ("merge", boolean("quads: merge coplanar faces of one color (default true).")),
                ("uv_margin", number("Gap between UV islands, default 0.02.")),
                ("resolution", integer("Voxels along the longest side when a mesh is given, default 64.", 4, 192)),
            ],
            &["path", "output"],
        ),
        "mesh_boolean" => object(
            vec![
                ("a", path_in("First mesh.")),
                ("b", path_in("Second mesh.")),
                ("operation", enumeration(&["union", "difference", "intersect"], "Default difference (a minus b).")),
                ("resolution", integer("Voxel resolution used for the operation, default 64.", 8, 160)),
                ("output", string("Output mesh path.")),
            ],
            &["a", "b", "output"],
        ),
        "mesh_split" => object(
            vec![
                ("path", path_in("Mesh to split.")),
                (
                    "output",
                    string("Path template for the parts: {index} and {name} are replaced (default: next to the input as <stem>_<index>_<name>.<ext>)."),
                ),
                ("by", enumeration(&["material", "loose"], "material (default) splits per material, loose per connected piece.")),
            ],
            &["path"],
        ),
        "mesh_repair" => object(
            vec![
                ("path", path_in("Mesh to repair.")),
                ("output", output()),
                ("weld", boolean("Merge coincident vertices (default true).")),
                ("tolerance", number("Weld distance (default 1e-6 of the mesh size).")),
                ("remove_degenerate", boolean("Drop faces with no area (default true).")),
                ("remove_duplicates", boolean("Drop repeated faces (default true).")),
                ("fill_holes", boolean("Close boundary loops (default true).")),
                ("max_hole", integer("Only close holes with at most this many edges, default 64.", 3, 4096)),
                ("fix_normals", boolean("Turn each piece so its normals face outward (default true).")),
            ],
            &["path"],
        ),
        "mesh_remove" => object(
            vec![
                ("path", path_in("Mesh to edit.")),
                ("output", output()),
                ("material", string("Only faces of this material (name or index).")),
                (
                    "bounds",
                    json!({
                        "type": "object",
                        "description": "Only faces whose centroid is inside this box.",
                        "properties": {
                            "min": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                            "max": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }
                        },
                        "required": ["min", "max"]
                    }),
                ),
                (
                    "uv",
                    json!({ "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "Only faces whose UV bounds overlap this [u0, v0, u1, v1] rectangle (0..1)." }),
                ),
                ("direction", enumeration(&["north", "south", "east", "west", "up", "down"], "Only faces pointing this way.")),
                ("invert", boolean("Keep the matching faces instead of removing them.")),
            ],
            &["path"],
        ),
        "mesh_decimate" => object(
            vec![
                ("path", path_in("Mesh to simplify.")),
                ("output", output()),
                ("ratio", number("Keep this fraction of the triangles (0.01-1, default 0.5) unless triangles is given.")),
                ("triangles", integer("Exact target triangle count.", 1, 10000000)),
            ],
            &["path"],
        ),
        "mesh_uv_unwrap" => object(
            vec![
                ("path", path_in("Mesh to unwrap.")),
                ("output", output()),
                (
                    "mode",
                    enumeration(
                        &["box", "planar", "cylinder", "sphere", "smart"],
                        "box (default, six-sided), planar, cylinder, sphere, or smart (split by crease angle).",
                    ),
                ),
                ("axis", enumeration(&["x", "y", "z"], "planar: projection axis, default z.")),
                ("angle", number("smart: crease angle in degrees, default 66.")),
                ("margin", number("Space between islands as a fraction of the atlas, default 0.02.")),
                ("scale", number("Texture repeats per world unit, default 1.")),
                ("rotate", number("Rotate the UVs by degrees.")),
                ("pack", boolean("Pack islands into a non-overlapping atlas (default true).")),
                ("layout", boolean("Include the UV layout as an inline image.")),
                ("layout_size", integer("Size of that layout image, default 768.", 64, 4096)),
            ],
            &["path"],
        ),
        "mesh_uv_transform" => object(
            vec![
                ("path", path_in("Mesh whose UVs to edit.")),
                ("output", output()),
                (
                    "action",
                    enumeration(
                        &["transform", "fit", "relax", "project"],
                        "transform (default): offset/scale/rotate/flip; fit: stretch the selection into rect; relax: smooth it; project: re-project it.",
                    ),
                ),
                ("offset", vector("transform: UV offset [u, v].")),
                ("scale", vector("transform: UV scale [u, v] or one number.")),
                ("rotate", number("transform: rotate UVs around (0.5, 0.5) by degrees.")),
                ("flip", enumeration(&["u", "v", "both"], "transform: mirror UVs.")),
                (
                    "rect",
                    json!({ "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "fit: target [x, y, width, height] in texture pixels (default: the unit square)." }),
                ),
                ("mode", enumeration(&["planar", "box", "cylindrical", "sphere", "radial"], "project: projection, default planar.")),
                ("axis", enumeration(&["x", "y", "z"], "project: axis, default z.")),
                ("iterations", integer("relax: passes, default 10.", 1, 200)),
                ("strength", number("relax: 0-1 step per pass, default 0.5.")),
                ("material", string("Only faces of this material (name or index).")),
                (
                    "bounds",
                    json!({
                        "type": "object",
                        "description": "Only faces whose centroid is inside this box.",
                        "properties": {
                            "min": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 },
                            "max": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3 }
                        },
                        "required": ["min", "max"]
                    }),
                ),
                (
                    "uv",
                    json!({ "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "Only faces whose UV bounds overlap this [u0, v0, u1, v1] rectangle." }),
                ),
                ("direction", enumeration(&["north", "south", "east", "west", "up", "down"], "Only faces pointing this way.")),
                ("faces", json!({ "type": "array", "items": { "type": "integer" }, "description": "Only these face indices." })),
                ("invert", boolean("Keep the faces that do not match the selector.")),
            ],
            &["path"],
        ),
        "mesh_uv_pick" => object(
            vec![("path", path_in("Mesh with UVs.")), ("u", number("U coordinate, 0..1.")), ("v", number("V coordinate, 0..1."))],
            &["path", "u", "v"],
        ),
        "mesh_uv_project" => object(
            vec![
                ("path", path_in("Mesh with UVs.")),
                ("face", integer("Face index.", 0, 10000000)),
                ("point", vector("3D point on that face.")),
            ],
            &["path", "face", "point"],
        ),
        "mesh_uv_pack" => object(
            vec![
                ("path", path_in("Mesh whose UV islands to repack.")),
                ("output", output()),
                ("margin", number("Gap between islands, default 0.02.")),
                ("layout", boolean("Include the UV layout as an inline image.")),
                ("layout_size", integer("Size of that layout image, default 768.", 64, 4096)),
            ],
            &["path"],
        ),
        "mesh_uv_layout" => object(
            vec![
                ("path", path_in("Mesh with UVs.")),
                ("size", integer("Image size, default 1024.", 64, 4096)),
                ("background", color("Background color, default #101016.")),
                ("texture", boolean("Draw the layout over the material's texture (when all used materials share one).")),
                ("output", string("Optional path to also save the layout PNG.")),
            ],
            &["path"],
        ),
        "mesh_texture" => object(
            vec![
                ("path", path_in("Mesh to texture.")),
                ("output", output()),
                ("action", enumeration(&["apply", "procedural", "bake", "clear", "tint", "list", "replace", "extract", "atlas", "multi", "merge"], "Default apply.")),
                ("texture", string("apply: image file to use as the texture; replace: the new texture path.")),
                ("textures", json!({ "oneOf": [{ "type": "object" }, { "type": "array" }], "description": "multi: {material: texture} or [{material, texture, tint}] - several materials textured in one call." })),
                ("by", enumeration(&["name", "texture"], "merge: group materials by name (default) or by texture.")),
                ("material", string("Only this material (name or index).")),
                ("tint", color("Color multiplied with the texture (apply/procedural); the target color for tint.")),
                ("texture_output", string("procedural: where to save the generated texture (default <mesh>_texture.png); extract: the folder for the copies (default <mesh>_textures); atlas: the atlas PNG path (default <mesh>_atlas.png).")),
                ("rewrite", boolean("extract: point the materials at the extracted copies.")),
                ("padding", integer("atlas: pixels between tiles, default 2.", 0, 64)),
                (
                    "pattern",
                    enumeration(
                        &["checker", "stripes", "gradient", "gradient_vertical", "noise", "bricks", "dots", "grid", "uv_checker"],
                        "procedural: what to draw, default checker.",
                    ),
                ),
                ("color1", color("procedural: first color.")),
                ("color2", color("procedural: second color.")),
                ("size", integer("procedural: texture size, default 256.", 4, 2048)),
                ("cell", integer("procedural: cell size, default 16.", 1, 1024)),
                ("angle", number("procedural: stripe angle in degrees.")),
                ("seed", integer("procedural: noise seed.", 0, 1000000)),
                ("texture_filter", enumeration(&["nearest", "linear"], "bake: how to sample the texture, default nearest.")),
                ("mode", enumeration(&["multiply", "set"], "tint: multiply the existing colors (default) or set them.")),
            ],
            &["path"],
        ),
        "mesh_weld" => object(
            vec![
                ("path", path_in("Mesh to clean up.")),
                ("output", output()),
                ("tolerance", number("Distance under which vertices merge (default: 1e-6 of the mesh size).")),
            ],
            &["path"],
        ),
        "mesh_triangulate" => object(
            vec![("path", path_in("Mesh to triangulate.")), ("output", output())],
            &["path"],
        ),
        "mesh_render" => object(
            vec![
                ("path", path_in("Mesh to render.")),
                (
                    "view",
                    enumeration(
                        &["perspective", "front", "back", "left", "right", "side", "top", "bottom", "quad"],
                        "Camera preset, default perspective. quad renders four labeled views.",
                    ),
                ),
                ("yaw", number("Camera yaw in degrees, overrides the view preset.")),
                ("pitch", number("Camera pitch in degrees, overrides the view preset.")),
                ("zoom", number("Zoom factor, default 1.")),
                ("width", integer("Image width, default 640.", 32, 4096)),
                ("height", integer("Image height, default 640.", 32, 4096)),
                ("size", integer("Square shorthand for width and height.", 32, 4096)),
                ("orthographic", boolean("Use an orthographic camera instead of perspective.")),
                ("fov", number("Vertical field of view in degrees, default 45.")),
                ("background", color("Background color, default #181820.")),
                ("background2", color("Second background color for a vertical gradient.")),
                (
                    "mode",
                    enumeration(
                        &["material", "solid", "clay", "normal", "uv", "depth"],
                        "material (default), solid, clay, normal, uv checker, or depth.",
                    ),
                ),
                ("color", color("solid mode color.")),
                ("supersample", integer("Antialiasing: 1 (off), 2 (default), 3 or 4.", 1, 4)),
                ("shadow", boolean("Soft contact shadow (default true).")),
                ("ground", boolean("Ground grid under the model.")),
                ("grid", boolean("Ground grid (same as ground).")),
                ("axes", boolean("XYZ gizmo in the corner.")),
                ("wireframe", boolean("Overlay the triangle edges.")),
                ("smooth", boolean("Smooth (per-vertex) shading, default true.")),
                ("texture_filter", enumeration(&["nearest", "linear"], "Texture sampling, default nearest.")),
                ("output", string("Optional path to also save the PNG.")),
            ],
            &["path"],
        ),
        "mesh_export" => {
            let mut properties = vec![
                ("path", path_in("Mesh to convert.")),
                ("output", string("Target path: .obj, .stl, .ply, .gltf, .glb or .vox (MagicaVoxel).")),
                ("resolution", integer("Resolution when exporting .vox, default 128.", 4, 192)),
                ("stl_ascii", boolean("Write an ASCII STL instead of binary.")),
            ];
            properties.extend(obj_export_options());
            object(properties, &["path", "output"])
        }
        other => json!({ "type": "object", "description": format!("unknown tool {other}") }),
    };
    // Every mesh tool that touches a file can attach a small render of the result. The ones
    // that already return an image, write many files or make a GIF do not take a preview.
    if name.starts_with("mesh_") && !matches!(name, "mesh_render" | "mesh_uv_layout" | "mesh_split" | "mesh_turntable") {
        if let Some(properties) = value.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert("preview".to_string(), preview());
            properties.insert("preview_size".to_string(), preview_size());
            properties.insert("preview_yaw".to_string(), number("Preview camera yaw in degrees, default 35."));
            properties.insert("preview_pitch".to_string(), number("Preview camera pitch in degrees, default 25."));
            properties.insert(
                "preview_views".to_string(),
                integer("Render this many views around the model side by side (a filmstrip), default 1.", 1, 12),
            );
        }
    }
    // Every mesh tool that saves a mesh accepts the OBJ writer options, not just mesh_export.
    // Most write to `output`; the four builders write their mesh straight to `path`.
    if name.starts_with("mesh_") && !matches!(name, "mesh_render" | "mesh_uv_layout" | "mesh_export_model" | "mesh_turntable") {
        if let Some(properties) = value.get_mut("properties").and_then(Value::as_object_mut) {
            let saves_mesh = properties.contains_key("output")
                || matches!(name, "mesh_primitive" | "mesh_cube" | "mesh_extrude" | "mesh_lathe");
            if saves_mesh {
                for (key, option) in obj_export_options() {
                    properties.insert(key.to_string(), option);
                }
            }
        }
    }
    // The agent picks where a call reads and writes: `base` is checked first, then the usual
    // workspace policy. Import options are only offered where a mesh is loaded.
    if name.starts_with("mesh_") {
        if let Some(properties) = value.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert(
                "base".to_string(),
                string("Folder that relative paths in this call resolve against (it must itself be inside an allowed root). Defaults to the workspace."),
            );
            if properties.contains_key("path") || properties.contains_key("a") || properties.contains_key("b") {
                properties.insert(
                    "texture_root".to_string(),
                    string("Folder for an OBJ's relative MTL textures when they are not next to the MTL (still confined to that root)."),
                );
                properties.insert("weld".to_string(), boolean("Weld coincident vertices on OBJ/STL/PLY import (default true)."));
            }
        }
    }
    // Draw tools that attach a preview also document its size. draw_animation returns the whole
    // GIF instead, so it has no size to set.
    if !name.starts_with("mesh_") {
        if let Some(properties) = value.get_mut("properties").and_then(Value::as_object_mut) {
            if properties.contains_key("preview") && name != "draw_animation" {
                properties.insert("preview_size".to_string(), draw_preview_size());
            }
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_media_tool_has_a_schema() {
        // The GitHub tools have their own schemas in the GitHub provider; this catalog is the
        // media one.
        for tool in crate::config::TOOLS
            .iter()
            .filter(|tool| matches!(tool.provider(), crate::config::Provider::Images | crate::config::Provider::Models3D))
        {
            let schema = schema(tool.name);
            assert_eq!(schema["type"], "object", "{} has no object schema", tool.name);
            assert!(schema.get("properties").is_some(), "{} has no properties", tool.name);
        }
    }

    #[test]
    fn previews_document_their_size() {
        // A mesh preview is 384 by default and capped at 1024; a draw preview goes to 2048.
        let mesh = schema("mesh_primitive");
        let size = &mesh["properties"]["preview_size"];
        assert_eq!(size["minimum"], 64);
        assert_eq!(size["maximum"], 1024);
        assert!(size["description"].as_str().unwrap_or("").contains("384"));
        let draw = schema("draw_create");
        let size = &draw["properties"]["preview_size"];
        assert_eq!(size["minimum"], 16);
        assert_eq!(size["maximum"], 2048);
        assert!(size["description"].as_str().unwrap_or("").contains("512"));
        // Draw tools without a preview do not advertise a size.
        assert!(schema("draw_analyze")["properties"].get("preview_size").is_none());
        // draw_animation returns the whole GIF, so there is no size to set.
        assert!(schema("draw_animation")["properties"].get("preview_size").is_none());
    }

    #[test]
    fn the_tools_that_cannot_preview_do_not_offer_one() {
        for name in ["mesh_render", "mesh_uv_layout", "mesh_split", "mesh_turntable"] {
            assert!(schema(name)["properties"].get("preview").is_none(), "{name}");
        }
        assert!(schema("mesh_primitive")["properties"].get("preview").is_some());
    }

    #[test]
    fn obj_options_are_on_every_mesh_schema_that_saves() {
        for name in ["mesh_export", "mesh_primitive", "mesh_cube", "mesh_merge", "mesh_transform", "mesh_split", "mesh_import_model", "mesh_voxelize"] {
            assert!(schema(name)["properties"].get("flip_v").is_some(), "{name} should take OBJ options");
        }
        for name in ["mesh_render", "mesh_uv_layout", "mesh_export_model", "mesh_turntable", "mesh_info"] {
            assert!(schema(name)["properties"].get("flip_v").is_none(), "{name} should not");
        }
    }

    #[test]
    fn the_dispatched_tools_outside_the_catalog_still_have_schemas() {
        // draw_stamp, draw_inpaint, draw_select_color and draw_diff are implemented and
        // dispatched; until the catalog lists them this is the only place they are described.
        for name in ["draw_stamp", "draw_inpaint", "draw_select_color", "draw_diff"] {
            let schema = schema(name);
            assert_eq!(schema["type"], "object", "{name}");
            assert!(
                schema["properties"].as_object().is_some_and(|properties| !properties.is_empty()),
                "{name} has no properties"
            );
        }
    }

    #[test]
    fn mask_wrappers_are_advertised_where_the_code_reads_them() {
        for name in [
            "draw_shapes", "draw_fill", "draw_gradient", "draw_text", "draw_effect", "draw_stamp", "draw_inpaint", "draw_select_color",
        ] {
            for key in ["region", "mask", "mask_from", "mask_invert"] {
                assert!(schema(name)["properties"].get(key).is_some(), "{name} does not advertise {key}");
            }
        }
    }

    #[test]
    fn advertised_arguments_match_the_code() {
        // palette_extract reads `top`: it truncates the summary.
        assert!(schema("draw_palette_extract")["properties"].get("top").is_some());
        // effect reads `match` for noise.
        assert!(schema("draw_effect")["properties"].get("match").is_some());
        // icon caps the entry list.
        assert_eq!(schema("draw_icon")["properties"]["sizes"]["maxItems"], 16);
    }

    #[test]
    fn mesh_array_center_says_the_default_is_false() {
        let description = schema("mesh_array")["properties"]["center"]["description"].as_str().unwrap_or("").to_string();
        assert!(description.contains("default false"), "{description}");
    }
}
