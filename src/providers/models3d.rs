//! The 3D models provider: mesh building, voxels, rendering and model export.
//!
//! The implementation lives in `media::mesh_tools`, on top of the mesh, render and IO modules
//! shared with the Images provider.

use serde_json::Value;

use crate::media;

use super::ToolOutput;

pub fn schema(name: &str) -> Value {
    media::schemas::schema(name)
}

pub fn output_schema(_name: &str) -> Option<Value> {
    None
}

pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    media::mesh_tools::execute(name, args)
}
