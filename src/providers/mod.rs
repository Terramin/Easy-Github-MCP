//! Tool providers: each module owns one family's schemas and execution, so the protocol layer
//! (`mcp`) and the catalog (`config`) stay ignorant of who implements what.
//!
//! A provider is one module with the same three functions (`schema`, `output_schema`,
//! `execute`), listed in the dispatch matches below. The TUI picks it up from the catalog in
//! `config` without changes.

use serde_json::{json, Value};

pub mod git;
pub mod github;
pub mod images;
pub mod models3d;

/// A picture a tool returns inline, so the model can look at what it made.
#[derive(Debug)]
pub struct InlineImage {
    pub mime: String,
    pub data: Vec<u8>,
}

/// What a tool call produced: the text the agent reads, optionally the same facts as JSON for
/// the result's `structuredContent`, and pictures as image content blocks.
#[derive(Debug)]
pub struct ToolOutput {
    pub text: String,
    pub structured: Option<Value>,
    pub images: Vec<InlineImage>,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> ToolOutput {
        ToolOutput { text: text.into(), structured: None, images: Vec::new() }
    }

    pub fn with_structured(mut self, value: Value) -> ToolOutput {
        self.structured = Some(value);
        self
    }

    pub fn with_image(mut self, mime: &str, data: Vec<u8>) -> ToolOutput {
        self.images.push(InlineImage { mime: mime.to_string(), data });
        self
    }
}

/// Which provider owns a tool - from the catalog, so a tool and its provider cannot disagree.
fn provider(name: &str) -> Option<crate::config::Provider> {
    crate::config::tool_spec(name).map(|tool| tool.category.provider())
}

/// The input schema a tool advertises.
pub fn schema(name: &str) -> Value {
    use crate::config::Provider;
    // Meta tools live outside the provider modules: they describe the catalog itself.
    if name == "tools_guide" {
        return crate::tools_guide::schema();
    }
    match provider(name) {
        Some(Provider::GitHub) => github::schema(name),
        Some(Provider::Git) => git::schema(name),
        Some(Provider::Images) => images::schema(name),
        Some(Provider::Models3D) => models3d::schema(name),
        None => json!({ "type": "object", "properties": {} }),
    }
}

/// The JSON shape a successful call returns as `structuredContent`, when it returns one.
pub fn output_schema(name: &str) -> Option<Value> {
    use crate::config::Provider;
    match provider(name) {
        Some(Provider::GitHub) => github::output_schema(name),
        Some(Provider::Git) => git::output_schema(name),
        Some(Provider::Images) => images::output_schema(name),
        Some(Provider::Models3D) => models3d::output_schema(name),
        None => None,
    }
}

/// Runs one tool. The name is already known to the catalog - the policy layer checked it.
pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    use crate::config::Provider;
    if name == "tools_guide" {
        return crate::tools_guide::overview(args);
    }
    match provider(name) {
        Some(Provider::GitHub) => github::execute(name, args),
        Some(Provider::Git) => git::execute(name, args),
        Some(Provider::Images) => images::execute(name, args),
        Some(Provider::Models3D) => models3d::execute(name, args),
        None => Err(format!("unknown tool: {name}")),
    }
}

/// The repository a call would touch, when the allowlist has to judge it. Providers that work on
/// local paths add their own target here when their tools arrive.
pub fn touched_repo(name: &str, args: &Value) -> Option<String> {
    if name == "git_push" {
        // The folder exactly as execution resolves it (workspace + allowed roots), so the
        // allowlist cannot judge one path while git pushes another.
        let directory = git::push_directory(args).ok()?;
        let directory = directory.to_string_lossy().to_string();
        let remote = args.get("remote").and_then(Value::as_str);
        let branch = args.get("branch").and_then(Value::as_str);
        // The remote the push will actually use - not always origin.
        let remote = crate::git::push_remote(&directory, remote, branch)?;
        // git pushes to every push URL: all of them must name the same GitHub repository,
        // or one allowlist entry cannot cover the push.
        return crate::git::push_repo(&directory, &remote);
    }
    github::touched_repo(name, args)
}

/// Whether this part serves any media tool - then the media guides are worth listing.
fn serves_media(part: crate::config::Part) -> bool {
    use crate::config::Provider;
    part.tools().any(|tool| matches!(tool.provider(), Provider::Images | Provider::Models3D))
}

/// The extra documentation resources the providers of this part add.
pub fn resources(part: crate::config::Part) -> Vec<Value> {
    if serves_media(part) {
        crate::media::docs::list(part)["resources"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// Reads one of those resources, when this part serves it.
pub fn read_resource(uri: &str, part: crate::config::Part) -> Option<String> {
    if serves_media(part) {
        crate::media::docs::read(uri, part)
    } else {
        None
    }
}

/// The first missing argument is the error every provider reports.
pub(crate) fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("missing argument: {name}"))
}

pub(crate) fn number(args: &Value, name: &str) -> Result<u64, String> {
    args.get(name).and_then(Value::as_u64).ok_or_else(|| format!("missing argument: {name}"))
}
