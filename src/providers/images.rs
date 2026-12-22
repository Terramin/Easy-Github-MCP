//! The Images provider: raster drawing, pixel art and image files.
//!
//! The implementation lives in `media::image_tools`, shared with the 3D provider wherever a
//! mesh is rendered or textured through the same raster code.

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
    media::image_tools::execute(name, args)
}
