//! The media tool implementations, shared by the Images and 3D models providers: raster
//! drawing, mesh building, rendering, voxels and the file formats both sides write.
//!
//! Ported from the standalone draw-mcp server; its own config, MCP layer and TUI are not
//! duplicated here - Easy MCP already has them.

// The media tree keeps the shape of the implementation it was ported from: splitting the
// functions with long argument lists or naming every complex type would only churn it.
#![allow(clippy::too_many_arguments, clippy::type_complexity, clippy::needless_range_loop)]

pub mod access;
pub mod batch;
pub mod blockbench;
pub mod docs;
pub mod history;
pub mod image_tools;
pub mod mask;
pub mod mc;
pub mod mesh;
pub mod mesh_io;
pub mod mesh_tools;
pub mod model_io;
// The local-path policy lives at the crate root now: the git and GitHub tools use it too.
pub(crate) use crate::paths;
pub mod profile;
pub mod render;
pub mod schemas;
pub mod select;
pub mod uv;
pub mod vecmath;
pub mod voxel;
