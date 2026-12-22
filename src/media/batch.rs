//! Batched tool calls: several media tool calls in one MCP request.
//!
//! One outer call runs every inner tool in order through the same provider dispatch a single
//! call would use. The batch is checked once by the MCP policy layer (part, mode, rate limit);
//! inside it, each tool is checked against the same part, the catalog and the mode again - a
//! batch must never become a way around the permissions. The rate limit is not checked again:
//! the whole batch is one request, and it was already counted as one. Every inner call is
//! audited on its own, so the log does not hide what the batch did behind one outer entry.

use std::time::Instant;

use serde_json::{json, Value};

use crate::audit;
use crate::config::{self, Config, Part, Provider};
use crate::providers::{self, ToolOutput};

/// The longest text kept per call in the combined answer.
const TEXT_LIMIT: usize = 2000;
/// A batch is one request; this keeps a runaway list from running for minutes.
const MAX_CALLS: usize = 32;

/// The schema of the `batch` tool.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "calls": {
                "type": "array",
                "description": "The tool calls to run, in order.",
                "items": {
                    "type": "object",
                    "properties": {
                        "tool": { "type": "string", "description": "A media tool of this Easy MCP part (draw_* or mesh_*)." },
                        "arguments": { "type": "object", "description": "Its arguments, exactly as for a single call." },
                    },
                    "required": ["tool"],
                },
            },
            "stop_on_error": {
                "type": "boolean",
                "description": "Stop at the first failed call instead of running the rest (default true).",
            },
        },
        "required": ["calls"],
    })
}

/// One inner call, parsed and checked.
struct Call {
    tool: String,
    arguments: Value,
}

/// Reads `calls` and `stop_on_error`, and checks the shape only - policy comes next.
fn calls(args: &Value) -> Result<(Vec<Call>, bool), String> {
    let items = args
        .get("calls")
        .and_then(Value::as_array)
        .ok_or("missing argument: calls (an array of {tool, arguments})")?;
    if items.is_empty() {
        return Err("calls is empty - nothing to run".into());
    }
    if items.len() > MAX_CALLS {
        return Err(format!("too many calls in one batch ({} > {MAX_CALLS})", items.len()));
    }
    let stop_on_error = args.get("stop_on_error").and_then(Value::as_bool).unwrap_or(true);
    let mut parsed = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let tool = item
            .get("tool")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| format!("calls[{index}] has no tool name"))?;
        let arguments = match item.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(value @ Value::Object(_)) => value.clone(),
            Some(_) => return Err(format!("calls[{index}].arguments must be an object")),
        };
        parsed.push(Call { tool: tool.to_string(), arguments });
    }
    Ok((parsed, stop_on_error))
}

/// Whether the catalog says this is a media tool of this connection's part. The outer call's
/// part is the boundary here too: a Draw batch cannot run a 3D model tool (or the other way
/// round), a github or git tool is never accepted, and the batch itself cannot call itself.
fn media_tool(name: &str, part: Part) -> Result<&'static config::ToolSpec, String> {
    if name == "batch" {
        return Err("batch cannot call itself".into());
    }
    let spec = config::tool_spec(name).ok_or_else(|| format!("unknown tool: {name}"))?;
    if !part.allows(name) || !matches!(spec.provider(), Provider::Images | Provider::Models3D) {
        return Err(format!("{name} is not a media tool of this Easy MCP part - a batch runs draw_* and mesh_* tools only"));
    }
    Ok(spec)
}

/// Every call is checked before the first one runs: a batch that names a disabled tool must
/// not have half of its side effects already on disk.
fn check(calls: &[Call], config: &Config, part: Part) -> Result<(), String> {
    for call in calls {
        let spec = media_tool(&call.tool, part)?;
        if !config.allows(spec.name, spec.tier) {
            return Err(format!(
                "'{}' is disabled in the current Easy MCP mode ({}) - enable it in the TUI (`easy-mcp tui`)",
                spec.name, config.mode
            ));
        }
        // A batch has no way to ask the user, so an admin tool that would ask outside one is
        // refused instead of run silently.
        if spec.tier == crate::config::Tier::Admin && config.confirm_admin {
            return Err(format!("'{}' is an admin tool and confirmation is on - call it directly, not inside a batch", spec.name));
        }
    }
    Ok(())
}

fn truncate(text: &str) -> String {
    if text.chars().count() <= TEXT_LIMIT {
        return text.to_string();
    }
    format!("{}… (truncated)", text.chars().take(TEXT_LIMIT).collect::<String>())
}

/// The `batch` tool: run several media tool calls in one request, inside the part that serves
/// the outer call.
pub fn run(part: Part, args: &Value) -> Result<ToolOutput, String> {
    run_with(part, args, &config::load())
}

/// The testable half: the settings are handed in instead of read from disk.
fn run_with(part: Part, args: &Value, config: &Config) -> Result<ToolOutput, String> {
    let (calls, stop_on_error) = calls(args)?;
    check(&calls, config, part)?;
    let mut results: Vec<Value> = Vec::new();
    let mut failed = 0u64;
    let mut stopped = false;
    for (index, call) in calls.iter().enumerate() {
        let started = Instant::now();
        let outcome = providers::execute(&call.tool, &call.arguments);
        let elapsed = started.elapsed().as_millis();
        match &outcome {
            Ok(output) => audit::record_call(&call.tool, "ok", &format!("{} ({elapsed} ms)", output.text.lines().next().unwrap_or("")), &call.arguments, Some("batch")),
            Err(message) => audit::record_call(&call.tool, "error", &format!("{message} ({elapsed} ms)"), &call.arguments, Some("batch")),
        }
        let (ok, text) = match outcome {
            Ok(output) => (true, truncate(&output.text)),
            Err(message) => (false, truncate(&message)),
        };
        if !ok {
            failed += 1;
        }
        results.push(json!({ "tool": call.tool, "ok": ok, "text": text }));
        if !ok && stop_on_error {
            stopped = index + 1 < calls.len();
            break;
        }
    }
    let mut text = format!(
        "{} of {} calls ran, {failed} failed{}",
        results.len(),
        calls.len(),
        if stopped { " - stopped at the first error" } else { "" }
    );
    for result in &results {
        let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
        let tool = result.get("tool").and_then(Value::as_str).unwrap_or("");
        let output = result.get("text").and_then(Value::as_str).unwrap_or("");
        text.push_str(&format!("\n\n[{}] {tool}\n{output}", if ok { "ok" } else { "failed" }));
    }
    Ok(ToolOutput::text(text).with_structured(json!({ "results": results, "failed": failed })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;

    #[test]
    fn parsing_checks_the_call_list() {
        assert!(calls(&json!({})).is_err(), "calls is required");
        assert!(calls(&json!({ "calls": [] })).is_err(), "an empty batch is a mistake");
        assert!(calls(&json!({ "calls": [{}] })).is_err(), "every call needs a tool");
        assert!(calls(&json!({ "calls": [{ "tool": "draw_crop", "arguments": 3 }] })).is_err());
        assert!(calls(&json!({ "calls": [{ "tool": "draw_crop" }], "stop_on_error": "no" })).is_ok());

        let (list, stop) = calls(&json!({
            "calls": [{ "tool": "draw_crop" }, { "tool": "workspace_info", "arguments": { "a": 1 } }]
        }))
        .expect("parse");
        assert!(stop, "stop_on_error defaults to true");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].arguments, json!({}));
        assert_eq!(list[1].arguments, json!({ "a": 1 }));
        let (_, stop) = calls(&json!({ "calls": [{ "tool": "draw_crop" }], "stop_on_error": false })).expect("parse");
        assert!(!stop);
    }

    /// The inner calls are audited; keep them out of the user's real log.
    fn scratch_audit() {
        audit::use_test_path(std::env::temp_dir().join(format!("easy-mcp-batch-audit-{}.jsonl", std::process::id())));
    }

    #[test]
    fn only_media_tools_of_this_part_and_mode_are_batched() {
        let config = Config::default();
        assert!(run_with(Part::Draw, &json!({ "calls": [{ "tool": "no_such_tool" }] }), &config).is_err());
        assert!(run_with(Part::Draw, &json!({ "calls": [{ "tool": "github_whoami" }] }), &config).is_err(), "github tools are not media");
        assert!(run_with(Part::Draw, &json!({ "calls": [{ "tool": "batch" }] }), &config).is_err(), "no recursion");
        // The outer call's part is the boundary: a Draw batch cannot run a 3D model tool.
        assert!(run_with(Part::Draw, &json!({ "calls": [{ "tool": "mesh_primitive" }] }), &config).is_err(), "another part's tool");
        assert!(run_with(Part::Models, &json!({ "calls": [{ "tool": "draw_crop" }] }), &config).is_err(), "another part's tool");
        // Read-only mode blocks the write tool before anything runs.
        let read_only = Config { mode: Mode::ReadOnly, ..Config::default() };
        let error = run_with(Part::Draw, &json!({ "calls": [{ "tool": "draw_crop" }] }), &read_only).expect_err("disabled");
        assert!(error.contains("read-only"), "{error}");
        // An admin tool that would ask the user outside a batch is not run silently inside one.
        let full_confirm = Config { mode: Mode::Full, confirm_admin: true, ..Config::default() };
        let error = run_with(Part::Draw, &json!({ "calls": [{ "tool": "draw_delete", "arguments": { "path": "x" } }] }), &full_confirm)
            .expect_err("admin tool");
        assert!(error.contains("confirmation"), "{error}");
    }

    #[test]
    fn a_stopped_run_stops_at_the_first_error() {
        scratch_audit();
        let config = Config::default();
        // draw_crop fails on the missing path argument - no file is touched.
        let output = run_with(Part::Draw, &json!({ "calls": [{ "tool": "draw_crop" }, { "tool": "draw_crop" }] }), &config).expect("run");
        let structured = output.structured.expect("structuredContent");
        assert_eq!(structured["failed"], 1);
        assert_eq!(structured["results"].as_array().map(Vec::len), Some(1));
        assert!(output.text.contains("stopped at the first error"), "{}", output.text);

        // Without stop_on_error both calls run.
        let output = run_with(
            Part::Draw,
            &json!({ "calls": [{ "tool": "draw_crop" }, { "tool": "draw_crop" }], "stop_on_error": false }),
            &config,
        )
        .expect("run");
        let structured = output.structured.expect("structuredContent");
        assert_eq!(structured["failed"], 2);
        assert_eq!(structured["results"].as_array().map(Vec::len), Some(2));
        assert!(!output.text.contains("stopped"), "{}", output.text);
    }

    #[test]
    fn long_text_is_truncated() {
        let long = "x".repeat(TEXT_LIMIT + 10);
        let short = truncate(&long);
        assert!(short.ends_with("(truncated)"));
        assert_eq!(short.chars().filter(|character| *character == 'x').count(), TEXT_LIMIT);
        assert_eq!(truncate("tiny"), "tiny");
    }
}
