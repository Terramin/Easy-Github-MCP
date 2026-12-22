//! The media guides an agent can read through MCP resources: pixel art, 3D and the palettes.
//!
//! Easy MCP's own overview/tools/config resources are in `mcp.rs`; these are the extra pages the
//! Images and 3D models providers add.

use serde_json::{json, Value};

use crate::config::Part;
use crate::media::image_tools;

/// The resources this module serves, as (uri, name, description, the parts that want them).
pub const GUIDES: &[(&str, &str, &str, &[Part])] = &[
    ("easy-mcp://docs/pixel-art", "pixel-art", "A worked sprite: characters, palettes, outline, dithering, sheets and GIFs", &[Part::Draw]),
    ("easy-mcp://docs/3d", "3d", "From a primitive to a rendered preview, voxels, booleans and export", &[Part::Models]),
    ("easy-mcp://palettes", "palettes", "The named palettes and the characters they map to", &[Part::Draw, Part::Models]),
];

pub fn list(part: Part) -> Value {
    json!({ "resources": GUIDES.iter().filter(|(_, _, _, parts)| parts.contains(&part)).map(|(uri, name, description, _)| json!({
        "uri": uri,
        "name": name,
        "title": name,
        "description": description,
        "mimeType": "text/markdown",
    })).collect::<Vec<_>>() })
}

pub fn read(uri: &str, part: Part) -> Option<String> {
    let guide = GUIDES.iter().find(|(candidate, _, _, _)| *candidate == uri)?;
    if !guide.3.contains(&part) {
        return None;
    }
    Some(match uri {
        "easy-mcp://docs/pixel-art" => pixel_art(),
        "easy-mcp://docs/3d" => three_d(),
        "easy-mcp://palettes" => palettes(),
        _ => return None,
    })
}

fn pixel_art() -> String {
    r##"# Pixel art

`draw_pixel_art` turns rows of characters into a sprite. Characters are explained by the
palette: a built-in palette name (`pico8`, `gameboy`, `sweetie16`, `dawnbringer16`, `cga`,
`grayscale`, `bw` - characters `0-9a-f`), an array of colors (same characters), or an object
mapping any character to a color (`".": "transparent"` for holes).

```json
{
  "path": "art/hero.png",
  "rows": [
    "....RRRR....",
    "...RYYYYR...",
    "..RYYWWYYR..",
    "..RYKWWKYR..",
    "..RYYWWYYR..",
    "...RYYYYR...",
    "....RRRR...."
  ],
  "palette": { "R": "#3b1f1f", "Y": "#ffcd75", "W": "#ffffff", "K": "#1a1c2c", ".": "transparent" },
  "scale": 8,
  "outline": true,
  "preview": true
}
```

The image is exactly the grid's size before `scale`; `scale` is nearest-neighbour, so the result
stays crisp. `outline` adds a one-pixel ring (8-connected) around opaque pixels.

## A useful loop

1. Make the sprite (`draw_pixel_art`, `preview: true`).
2. Look at it at a readable size (`draw_preview` with `scale` and maybe `grid: true`).
3. Tweak: `draw_pixels` for individual edits, `draw_shapes` for geometry, `draw_text` for labels.
4. Stay in palette: `draw_palette_extract` reports the colors and whether they match a known
   palette; `draw_palette_apply` snaps every pixel to one; `draw_dither` adds texture.
5. Variations: `draw_color_replace` swaps colors, `draw_outline` thickens the silhouette.
6. Assemble: `draw_sprite_sheet` packs frames into a grid, `draw_animation` writes an animated GIF.

## Editing only part of an image

Drawing and editing tools take a selection: `region: [x, y, width, height]` limits the edit to a
rectangle (clipped to the image), `mask` narrows it by color (`{"color": "#ff0000", "tolerance": 8}`,
`{"hue": [100, 140]}`, or a plain `"#ff0000"`), `mask_from` reads a mask image (its visible pixels,
or white on black when it is opaque, resized to the image) and `mask_invert: true` flips the
result. They intersect, so one call can mean "the red pixels inside this box".

```json
{ "path": "art/hero.png", "region": [0, 0, 64, 64], "mask": { "hue": [90, 150] }, "effect": "sepia" }
```

`draw_shapes` accepts the selection at the top level and per shape; `draw_fill`, `draw_gradient`,
`draw_text`, `draw_effect`, `draw_stamp` and `draw_select_color` take it too, and `draw_inpaint`
needs one (it is what says which pixels to repair). `draw_select_color` reports the selected pixel
count, bounds and dominant colors, and can write the selection as a mask PNG (`mask_output`) for
a later `mask_from`.

## Scaling rules

Pixel art only survives **nearest** resampling. `draw_resize` defaults to bilinear for photos; pass
`"filter": "nearest"` for sprites, or use `draw_preview`'s `scale`, which is always nearest.
"##
    .to_string()
}

fn three_d() -> String {
    r##"# 3D

Meshes are polygon lists with per-face materials. Everything is Y-up and in arbitrary units.

## Formats and where files go

Every mesh tool reads whatever `path` holds, by extension: `.obj` (+ its `.mtl`), `.stl`, `.ply`,
`.vox`, and the model formats of `mesh_import_model`; tools with an `output` write in the format
its extension asks for (`.obj`, `.stl`, `.ply`, `.gltf`, `.glb`, or `.vox` through `mesh_export`).
So `mesh_info` on a `.obj` works even though its description only says "mesh".

Relative paths resolve against the `workspace`, and `allowedRoots` is the folder boundary when
it is configured. An empty `allowedRoots` does not confine writes to the workspace: every folder
is reachable then, and only Easy MCP's own state folder is excluded. Call `workspace_info` first
if you are unsure where that is - it returns the workspace, the allowed roots, live temporary
grants and the state folder that is never writable. A refusal names the workspace and every
allowed root.

Every mesh tool also takes `base`: a folder that every relative path argument of that call
resolves against (it must itself be inside an allowed root) - the main path, `output`,
`texture`, `texture_output`, `voxels_output` and `texture_root` alike - so one call can read and
write in a project folder without changing the global workspace. `texture_root` resolves an
OBJ's relative MTL textures when they are not next to the MTL, and it is checked against the
same path policy as every other path. `weld: false` turns off the coincident-vertex weld that
OBJ/STL/PLY imports do by default.

Every save first snapshots the previous file: `file_history` lists the kept versions (20) and
restores one (`restore` the n-th previous, or `restore_to` a listed index).

## Build and inspect

```json
{ "path": "models/crate.obj", "shape": "cube", "size": [2, 1, 1], "color": "#c98b4b" }
```

`mesh_render` with `view: "quad"` returns four labeled views in one image - do that after each
significant change instead of guessing from vertex counts. `mesh_info` reports bounds, volume,
surface area and watertightness.

## Looking at the result

`mesh_render` returns the image inline (and optionally saves it):

- `view`: `perspective`, `front`, `back`, `left`, `right`, `side`, `top`, `bottom`, or `quad`;
- `mode`: `material` (textures), `solid` (one color), `clay`, `normal`, `uv` (checker by UV),
  `depth`;
- framing: `yaw`, `pitch`, `zoom`, `orthographic`, `fov`;
- quality: `supersample` 1-4 (antialiasing), `smooth` (crease-aware), `texture_filter`;
- scene: `background`, `background2` (gradient), `shadow`, `ground`/`grid`, `axes`, `wireframe`.

Most other mesh tools take `preview: true` (and `preview_size`, 64-1024, default 384) to attach a
small render of their result, so a model can see what it just built without a second call;
`mesh_split` and `mesh_turntable` do not take a preview. The preview is optionally
rotatable: `preview_yaw` and `preview_pitch` set the camera, and `preview_views: 4` renders four
sides side by side as one filmstrip. Animated GIFs from `draw_animation` can be returned inline
with `preview: true` too.

## Sculpt without a modeling package

- `mesh_primitive` covers the usual solids; `mesh_extrude` turns a 2D polygon into a solid,
  `mesh_lathe` revolves a profile (`start_angle` rotates the first segment - a hexagon can be
  turned 30° to sit flat), and `mesh_array` repeats a shape in a line or a circle. With `uv_offset`
  every copy's UVs shift further (`[0.125, 0]` moves the second copy one socket over), and
  `color_from`/`color_to` ramp the material color across the copies.
- `mesh_transform` moves/rotates/scales, recenters (`center`) or normalizes (`size`).
- `mesh_align` fits the mesh onto target points: `pairs: [[[x,y,z],[x,y,z]], ...]` gives a least-squares
  rigid transform with uniform scale (it reports the scale, rotation, translation and RMS error).
- `mesh_merge` combines parts, each with its own `transforms[index]` ({position, rotation, scale})
  before merging; material names survive, and two different materials with the same name get a
  numeric suffix instead of collapsing.
- `mesh_split` cuts a mesh into separate files by `material` (default) or `loose` connected piece,
  so each gem can be edited on its own: `{"path": "scanner.obj", "by": "material"}`.
- `mesh_revoxel` rebuilds a voxel model (`.vox`, `.voxels.json` or any mesh, voxelized first) as a
  clean mesh: `style` `cubes` (a box per voxel), `quads` (the surface, greedily merged when
  `merge` is on) or `triangles`, with one material per palette color and a packed UV layout.
- `mesh_boolean` with `union`, `difference` or `intersect` cuts shapes at a voxel resolution
  (raise `resolution` for crisper edges, lower it for speed).
- `mesh_smooth` relaxes noise; `mesh_subdivide` rounds faceted models (it drops UVs - unwrap after).
- `mesh_remove` deletes faces by `material`, `bounds`, `uv` region or `direction` (`invert: true`
  keeps only the matches) - stripping a part without writing files.
- `mesh_decimate` lowers the triangle count (`ratio` or an exact `triangles` target) by vertex
  clustering; materials and UVs survive, fine detail does not.
- `mesh_weld` merges coincident vertices; `mesh_triangulate` turns quads into triangles.
- `mesh_repair` is the cleanup pass for an imported model: it welds, drops degenerate and
  duplicate faces, closes holes (`max_hole` limits their size) and turns each piece outward -
  then `mesh_info` can report `watertight: true`.

## UVs and textures

A mesh needs UV coordinates before a texture can be mapped onto it:

1. **Unwrap** with `mesh_uv_unwrap`: `box` (default, six-sided), `planar`, `cylinder`, `sphere`, or
   `smart` (islands split by a crease angle). Islands are packed into a non-overlapping 0..1 atlas
   by default (`margin` controls the gap, `pack: false` lets projections overlap for tiling
   textures). `layout: true` returns a picture of the layout, and `mesh_uv_layout` does that alone -
   with `texture: true` it draws the islands over the material's texture when every used material
   shares one image.
2. **Adjust** with `mesh_uv_transform`: `action: "transform"` (default) offsets, scales,
   rotates around the center or flips u/v; `action: "fit"` stretches the selection into `rect`;
   `action: "relax"` smooths it (`iterations`, `strength`); `action: "project"` re-projects it
   (`mode` planar/box/cylindrical/sphere/radial, `axis`). The same face selectors as `mesh_remove`
   (`material`, `bounds`, `uv`, `direction`, `faces`, `invert`) pick what is edited.
   After edits, `mesh_uv_pack` shelf-packs the existing islands back into 0..1 with one uniform
   scale (no reprojection), so nothing overlaps or leaves the square.
   `mesh_uv_pick` answers what is under a UV coordinate (face, 3D point, barycentric weights) and
   `mesh_uv_project` the UV of a 3D point on a face.
3. **Texture** with `mesh_texture`:
   - `action: "apply"` uses an existing image (`texture`), with an optional `tint` and `material`
     filter;
   - `action: "procedural"` generates a pattern (`checker`, `stripes`, `gradient`, `noise`,
     `bricks`, `dots`, `grid`, `uv_checker`) and applies it;
   - `action: "bake"` samples the texture at every face and turns it into material colors (handy
     before voxelizing or exporting STL);
   - `action: "list"` reports every material in use: texture path, whether the file exists, its
     size and how many faces it covers;
   - `action: "replace"` points the selected materials at another texture path without copying;
   - `action: "extract"` copies the textures to a folder (`texture_output`, default
     `<mesh>_textures`) and with `rewrite: true` points the materials at the copies;
   - `action: "atlas"` packs every material's texture into one atlas (a solid tile for
     untextured materials), remaps the UVs into their tiles and saves the atlas
     (`texture_output`, default `<mesh>_atlas.png`) - one texture for the whole model;
   - `action: "multi"` textures several materials in one call: `textures` is `{material: texture}`
     or `[{material, texture, tint}]`; `action: "merge"` merges materials that share a `name` or a
     `texture` (`by`);
   - `action: "clear"` or `"tint"` do what they say.
4. **Look at it**: `mesh_render` samples the textures (nearest by default, `texture_filter:
   "linear"` for smooth). A `uv_checker` texture is the classic way to spot stretching.
5. **Export**: OBJ keeps `vt` and writes `map_Kd`, PLY keeps s/t, glTF/GLB embed the image. STL
   and VOX cannot carry textures - bake first if the color matters.

`mesh_uv_assign` remaps selected faces onto a rectangle; `directions` picks the sides, `material`
(name or index) limits it to one material, and old texcoords are compacted first, so an in-place
edit never leaves faces pointing at stale `vt` entries. `mesh_material` with `action: "rename"`
renames materials (`map: {old: new}` or `from`/`to`).

### UV conventions

- A UV rectangle (`uv`, `faces`, `assign`) is in **texture pixels**, origin **top-left**, y down:
  `[x, y, width, height]`.
- Internally UVs are 0..1 with v down (the image convention).
- OBJ stores v **up**: export writes `1 - v`, import flips it back. A top-down Minecraft texture
  sheet wants `flip_v: true` on export instead.

## Voxels and pixel art

- `mesh_voxelize` turns any mesh into a solid voxel model; save `.voxels.json` to keep editing,
  `.vox` for MagicaVoxel, or a mesh extension for the merged surface.
- `mesh_from_voxels` turns voxels back into a mesh; `layers` accepts stacked character grids
  (bottom to top, each layer a list of z rows), which is a convenient way to write voxel art by hand.
- `mesh_from_image` bridges 2D to 3D: `heightmap` for terrain from brightness, `extrude` for a
  pixel-art relief, `pixel` for one voxel per pixel. `pixel_size` is the world size of a pixel.

## Export

`mesh_export` writes OBJ (+MTL), binary/ASCII STL, PLY, glTF, GLB, or `.vox` (voxelized at
`resolution`). OBJ and glTF keep colors; STL does not. MagicaVoxel files can also be imported
back by any mesh tool - glTF/GLB are export-only for now.

OBJ-specific options (of `mesh_export`, and of any mesh tool that writes `.obj`):

- `mtllib` - the name written after `mtllib`; a resource location such as
  `arcaneresearch:item/scanner` is written verbatim.
- `write_mtl: false` - do not write the `.mtl` file at all.
- `texture_path` - the `map_Kd` name for every textured material, written verbatim and copied
  nowhere (made for resource locations).
- `copy_textures: false` - keep the texture names but copy nothing next to the OBJ.
- `normals`: `flat` (one vn per face) or `smooth` (one per vertex); imported normals are not kept,
  so the default `none` writes `f v/vt` only.
- `dedupe_uv` (default true) - drop duplicate and unused `vt`.
- `flip_v: true` - write v unchanged (see the UV conventions above).

## A Minecraft OBJ workflow

A thaumometer-style model (`scanner.obj` + `scanner.mtl` + `scanner.json`) round-trips like this:

1. **Look first**: `mesh_info` on `scanner.obj` shows materials by name, their textures, faces,
   UV ranges and bounds; `mesh_render` with `texture_filter: "nearest"` shows the texture.
2. **Split what you need**: `mesh_split` with `by: "material"` (or `"loose"`) writes one file per
   gem/socket, keeping each material's name.
3. **Edit one part**: `mesh_uv_assign` with `material` (name or index) and the socket's `uv`
   rectangle - it compacts old texcoords, so repeated in-place edits stay consistent.
4. **Put it back**: `mesh_merge` (names survive) or `mesh_array` with `uv_offset` for repeating
   sockets.
5. **Export for Minecraft**: `mesh_export` with `flip_v: true`, `normals: "flat"`,
   `texture_path: "arcaneresearch:item/scanner"` and `mtllib: "scanner.mtl"`.

## Minecraft integration

- `mc_export_bundle` writes the whole resource-pack layout in one call:
  `assets/<namespace>/models/item/<name>.json`, `textures/item/<name>.png`, and for an OBJ also
  the `.obj`/`.mtl` with the resource location in `mtllib`/`map_Kd`, flat normals and flipped v.
  Files that already exist are refused unless `overwrite: true`.
- `mc_model_lint` checks an OBJ against its model json: uncovered material names, missing or
  dangling textures, `texture_size` mismatches and UVs outside 0..1, each with a severity.
- `mc_display_pose` renders a model through the `display` transforms of its json - how it looks
  in the GUI, in the hand or on the ground - one pose or a labeled grid of all of them.

## Meta tools

- `tools_guide` - a summary of every tool: part, provider, category, tier, what it does and its
  arguments. Narrow it with `part`, `category` and `tier`; `detail: "brief"` skips the arguments.
- `access_request` - asks the user, through the TUI, to allow one folder for a while when a path
  is outside the allowed roots; the grant then counts as a root until it expires.
- `batch` - runs several media calls in one request (`calls: [{tool, arguments}, ...]`), each
  still checked against the mode. The way to keep a long pipeline under the rate limit.

## Long pipelines

Every tool call counts against the user's rate limit (30/minute by default). Do more per call:
`mesh_split` writes many files at once, `mesh_array` makes all copies with per-copy UV/color
variation, `mesh_merge` combines a list, and `preview_views` shows several angles in one render.
"##
    .to_string()
}

fn palettes() -> String {
    let mut text = String::from(
        "# Built-in palettes\n\nPass the name to any `palette` argument. In pixel-art character grids the characters are `0-9a-f` in order.\n\n",
    );
    for name in image_tools::palette_names() {
        if let Some(colors) = image_tools::named_palette(name) {
            text.push_str(&format!("## {name} ({} colors)\n\n", colors.len()));
            for (index, color) in colors.iter().enumerate() {
                let character = "0123456789abcdef".chars().nth(index).unwrap_or('?');
                text.push_str(&format!("- `{character}` {}\n", image_tools::color_to_hex(*color)));
            }
            text.push('\n');
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_guide_reads_for_its_parts() {
        for (uri, _, _, parts) in GUIDES {
            for part in *parts {
                assert!(read(uri, *part).is_some(), "{uri} for {part:?}");
            }
        }
        assert!(read("easy-mcp://docs/nope", Part::Draw).is_none());
        // The 3D guide is not for the image part.
        assert!(read("easy-mcp://docs/3d", Part::Draw).is_none());
        assert!(list(Part::Draw).to_string().contains("pixel-art"));
        assert!(!list(Part::Models).to_string().contains("pixel-art"));
    }
}
