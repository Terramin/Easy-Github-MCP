//! The stdio MCP server: newline-delimited JSON-RPC 2.0 over stdin/stdout.
//!
//! Dual-era: it answers the legacy `initialize` handshake (2025-11-25 and earlier) and the
//! per-request world of 2026-07-28, where every request carries its protocol version and
//! capabilities in `_meta`, `server/discover` announces the server, and confirmations come back
//! as multi round-trip `input_required` results.

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::sync::Mutex;
use std::time::Instant;

use serde_json::{json, Map, Value};

use crate::audit;
use crate::config::{self, Config, Tier};
use crate::github;

/// The modern revision this server speaks; legacy versions are served through `initialize`.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// The spec's UnsupportedProtocolVersion (-32022): a modern error, so clients retry, not fall back.
const UNSUPPORTED_VERSION: i64 = -32022;

const INSTRUCTIONS: &str = "github-mcp works on real GitHub repositories. Read before you write: fetch a pull request before merging or closing it. The repository allowlist is a hard boundary. Admin actions may ask the user for confirmation - relay the question honestly and never answer it yourself. A tool the mode disabled can still be requested: the user decides per call. The full reference is in the resources github-mcp://docs/overview, github-mcp://docs/tools and github-mcp://docs/config.";

/// When the last calls happened, for the per-minute limit.
static RATE_WINDOW: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    Legacy,
    Modern,
}

pub fn serve() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    // Capabilities of a legacy handshake; modern requests carry their own in `_meta`.
    let mut legacy_capabilities = Value::Null;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(line) else { continue };
        // Notifications carry no id and are never answered; only requests are.
        let Some(id) = request.get("id").cloned() else { continue };
        let method = request.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let meta = params.get("_meta");
        let version = meta.and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion")).and_then(Value::as_str);
        let era = match version {
            Some(PROTOCOL_VERSION) => Era::Modern,
            Some(other) => {
                // A modern client asked with a version we do not speak; it retries from the list.
                let response = json!({ "jsonrpc": "2.0", "id": id, "error": {
                    "code": UNSUPPORTED_VERSION,
                    "message": "Unsupported protocol version",
                    "data": { "supported": [PROTOCOL_VERSION], "requested": other },
                } });
                let _ = writeln!(writer, "{response}");
                let _ = writer.flush();
                continue;
            }
            None => Era::Legacy,
        };
        let capabilities = if era == Era::Modern {
            meta.and_then(|meta| meta.get("io.modelcontextprotocol/clientCapabilities")).cloned().unwrap_or(Value::Null)
        } else {
            legacy_capabilities.clone()
        };
        let response = match method.as_str() {
            // Also answered to a legacy probe without `_meta`: a DiscoverResult is what tells
            // the client this server speaks the modern revision.
            "server/discover" => Some(reply(id, discover_result(), era)),
            "initialize" => {
                legacy_capabilities = params.get("capabilities").cloned().unwrap_or(Value::Null);
                Some(reply(id, initialize_result(&params), Era::Legacy))
            }
            "ping" => Some(reply(id, json!({}), era)),
            "tools/list" => Some(reply(id, cacheable(json!({ "tools": tools() }), era), era)),
            "tools/call" => Some(reply(id, call_tool(&params, era, &capabilities, &mut reader, &mut writer), era)),
            "resources/list" => Some(reply(id, cacheable(docs_list(), era), era)),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default().to_string();
                match docs_read(&uri) {
                    // The content follows the resource's own mimeType: Markdown for all docs.
                    Some(text) => Some(reply(id, cacheable(json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": text }] }), era), era)),
                    None => Some(error(id, -32602, &format!("unknown resource: {uri}"))),
                }
            }
            other => Some(error(id, -32601, &format!("method not found: {other}"))),
        };
        if let Some(response) = response {
            let _ = writeln!(writer, "{response}");
            let _ = writer.flush();
        }
    }
}

fn server_info() -> Value {
    json!({ "name": "github-mcp", "version": env!("CARGO_PKG_VERSION") })
}

fn reply(id: Value, mut result: Value, era: Era) -> Value {
    if era == Era::Modern {
        // Every modern result says what kind it is; input_required results set their own.
        if result.get("resultType").is_none() {
            result["resultType"] = json!("complete");
        }
        result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
    }
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn discover_result() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": [PROTOCOL_VERSION],
        "capabilities": { "tools": {}, "resources": {} },
        "_meta": { "io.modelcontextprotocol/serverInfo": server_info() },
        "instructions": INSTRUCTIONS,
        // A cacheable modern result must say how fresh it is (see the spec's Caching utility).
        "ttlMs": 0,
        "cacheScope": "private",
    })
}

/// Caching hints for the other cacheable modern results (`tools/list`, `resources/list`,
/// `resources/read`): zero freshness - the config under them changes between calls - and private
/// scope, since these stdio results belong to one user. Legacy results carry no such fields.
fn cacheable(mut result: Value, era: Era) -> Value {
    if era == Era::Modern {
        result["ttlMs"] = json!(0);
        result["cacheScope"] = json!("private");
    }
    result
}

fn initialize_result(params: &Value) -> Value {
    // The legacy handshake names one version and we answer in it: everything this server uses
    // (tools and resources, no sessions beyond the process) exists unchanged in every legacy revision.
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    json!({
        "protocolVersion": requested.unwrap_or(PROTOCOL_VERSION),
        "capabilities": { "tools": {}, "resources": {} },
        "serverInfo": server_info(),
        "instructions": INSTRUCTIONS,
    })
}

fn tools() -> Value {
    Value::Array(
        config::TOOLS
            .iter()
            .map(|tool| {
                let mut entry = json!({
                    "name": tool.name,
                    "description": tool.summary,
                    "inputSchema": schema(tool.name),
                    // What a host needs to present the tool responsibly, instead of only our own mode.
                    "annotations": {
                        "readOnlyHint": tool.read_only,
                        "destructiveHint": tool.destructive,
                        "idempotentHint": tool.idempotent,
                        "openWorldHint": tool.open_world,
                    },
                });
                if let Some(output) = output_schema(tool.name) {
                    entry["outputSchema"] = output;
                }
                entry
            })
            .collect(),
    )
}

fn schema(name: &str) -> Value {
    match name {
        "git_push" => json!({
            "type": "object",
            "properties": {
                "directory": { "type": "string", "description": "Repository folder to run git in." },
                "remote": { "type": "string", "description": "Remote name, e.g. origin or fork. Defaults to git's own choice." },
                "branch": { "type": "string", "description": "Branch to push. Defaults to the current one." },
                "set_upstream": { "type": "boolean", "description": "Also track the pushed branch (-u)." },
                "force_with_lease": { "type": "boolean", "description": "Force push, but only over what we last fetched (--force-with-lease). Plain --force is never used." }
            },
            "required": ["directory"]
        }),
        "github_create_pull_request" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string", "description": "Owner of the repository the pull request lands in." },
                "repo": { "type": "string" },
                "title": { "type": "string" },
                "head": { "type": "string", "description": "Branch with the changes; \"user:branch\" when it lives in a fork." },
                "base": { "type": "string", "description": "Branch to merge into, e.g. main." },
                "body": { "type": "string" }
            },
            "required": ["owner", "repo", "title", "head", "base"]
        }),
        "github_list_pull_requests" | "github_list_issues" | "github_list_branches" | "github_list_workflow_runs" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "state": { "type": "string", "enum": ["open", "closed", "all"], "description": "Issues and pull requests only. Defaults to open." },
                "branch": { "type": "string", "description": "Workflow runs only: filter by branch." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Items per page. Defaults to 30." },
                "page": { "type": "integer", "minimum": 1, "description": "1-based page. Defaults to 1." }
            },
            "required": ["owner", "repo"]
        }),
        "github_get_pull_request" | "github_close_pull_request" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "number": { "type": "integer", "description": "Pull request number." }
            },
            "required": ["owner", "repo", "number"]
        }),
        "github_comment" | "github_create_issue" | "github_create_release" | "github_reply_to_review_comment" | "github_merge_pull_request" | "github_get_file" | "github_search_code" => match name {
            "github_comment" => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "number": { "type": "integer", "description": "Issue or pull request number." },
                    "body": { "type": "string" }
                },
                "required": ["owner", "repo", "number", "body"]
            }),
            "github_create_issue" => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "labels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["owner", "repo", "title"]
            }),
            "github_create_release" => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "tag": { "type": "string", "description": "Tag to release; created at the target if it does not exist." },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "target": { "type": "string", "description": "Commit or branch for a new tag. Defaults to the default branch." },
                    "draft": { "type": "boolean" },
                    "prerelease": { "type": "boolean" }
                },
                "required": ["owner", "repo", "tag"]
            }),
            "github_reply_to_review_comment" => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "comment_id": { "type": "integer", "description": "The id of the review comment to answer." },
                    "body": { "type": "string" }
                },
                "required": ["owner", "repo", "comment_id", "body"]
            }),
            "github_merge_pull_request" => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "number": { "type": "integer" },
                    "method": { "type": "string", "enum": ["merge", "squash", "rebase"], "description": "Defaults to merge." }
                },
                "required": ["owner", "repo", "number"]
            }),
            "github_get_file" => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "path": { "type": "string", "description": "File path inside the repository, e.g. src/main.rs." },
                    "ref": { "type": "string", "description": "Branch, tag or commit. Defaults to the default branch." }
                },
                "required": ["owner", "repo", "path"]
            }),
            _ => json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "query": { "type": "string", "description": "Search terms, GitHub code-search syntax." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Items per page. Defaults to 30." },
                    "page": { "type": "integer", "minimum": 1, "description": "1-based page. Defaults to 1." }
                },
                "required": ["owner", "repo", "query"]
            }),
        },
        "github_upload_release_asset" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "release_id": { "type": "integer", "description": "The numeric id of the release (from github_create_release or the releases API)." },
                "path": { "type": "string", "description": "Local file to upload." },
                "name": { "type": "string", "description": "Asset name on the release. Defaults to the file's own name." }
            },
            "required": ["owner", "repo", "release_id", "path"]
        }),
        "github_set_branch_protection" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "branch": { "type": "string" },
                "reviews": { "type": "integer", "minimum": 0, "maximum": 10, "description": "Approving reviews required (0 disables the review rule). Defaults to 1." },
                "enforce_admins": { "type": "boolean", "description": "Apply the rules to admins too. Defaults to false." },
                "linear_history": { "type": "boolean", "description": "Require a linear history. Defaults to false." },
                "allow_force_push": { "type": "boolean", "description": "Keep allowing force pushes. Defaults to false (blocked)." }
            },
            "required": ["owner", "repo", "branch"]
        }),
        "github_remove_branch_protection" | "github_delete_branch" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "branch": { "type": "string" }
            },
            "required": ["owner", "repo", "branch"]
        }),
        "github_get_repository" | "github_delete_repository" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" }
            },
            "required": ["owner", "repo"]
        }),
        "github_create_repository" => json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "owner": { "type": "string", "description": "Account or organisation to create it under. Defaults to the signed-in user." },
                "description": { "type": "string" },
                "private": { "type": "boolean", "description": "Defaults to true - a repository is only made public when asked." },
                "auto_init": { "type": "boolean", "description": "Start it with a README commit." }
            },
            "required": ["name"]
        }),
        "github_update_repository" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "description": { "type": "string" },
                "homepage": { "type": "string" },
                "private": { "type": "boolean", "description": "true makes it private, false makes it public." },
                "archived": { "type": "boolean", "description": "true archives it (read-only), false unarchives it." },
                "default_branch": { "type": "string" },
                "has_issues": { "type": "boolean" },
                "has_wiki": { "type": "boolean" },
                "has_discussions": { "type": "boolean" },
                "has_projects": { "type": "boolean" }
            },
            "required": ["owner", "repo"]
        }),
        "github_set_repository_topics" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "topics": { "type": "array", "items": { "type": "string" }, "description": "The full new list; an empty array clears them." }
            },
            "required": ["owner", "repo", "topics"]
        }),
        "github_list_workflows" | "github_list_artifacts" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Items per page. Defaults to 30." },
                "page": { "type": "integer", "minimum": 1, "description": "1-based page. Defaults to 1." }
            },
            "required": ["owner", "repo"]
        }),
        "github_get_workflow_run" | "github_cancel_workflow_run" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "run_id": { "type": "integer", "description": "Workflow run id (from github_list_workflow_runs)." }
            },
            "required": ["owner", "repo", "run_id"]
        }),
        "github_get_job_logs" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "job_id": { "type": "integer", "description": "Job id (from github_get_workflow_run)." },
                "lines": { "type": "integer", "minimum": 10, "maximum": 2000, "description": "How many of the last log lines to return. Defaults to 200." }
            },
            "required": ["owner", "repo", "job_id"]
        }),
        "github_trigger_workflow" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "workflow": { "type": "string", "description": "Workflow id or file name, e.g. release.yml." },
                "ref": { "type": "string", "description": "Branch or tag to run it on." },
                "inputs": { "type": "object", "additionalProperties": { "type": "string" }, "description": "workflow_dispatch inputs." }
            },
            "required": ["owner", "repo", "workflow", "ref"]
        }),
        "github_rerun_workflow" => json!({
            "type": "object",
            "properties": {
                "owner": { "type": "string" },
                "repo": { "type": "string" },
                "run_id": { "type": "integer" },
                "failed_only": { "type": "boolean", "description": "Rerun only the failed jobs." }
            },
            "required": ["owner", "repo", "run_id"]
        }),
        _ => json!({ "type": "object", "properties": {} }),
    }
}

// -- continued below --

/// The JSON shape a successful call returns as `structuredContent`, when it returns one.
fn output_schema(name: &str) -> Option<Value> {
    let schema = match name {
        "github_whoami" => json!({
            "type": "object",
            "properties": { "login": { "type": "string" } },
            "required": ["login"]
        }),
        "git_push" => json!({
            "type": "object",
            "properties": { "ok": { "type": "boolean" }, "output": { "type": "string" } },
            "required": ["ok", "output"]
        }),
        "github_list_pull_requests" | "github_list_issues" | "github_list_branches" | "github_list_workflow_runs" | "github_search_code" | "github_list_workflows" | "github_list_artifacts" => json!({
            "type": "object",
            "properties": {
                "items": { "type": "array", "items": { "type": "object" } },
                "page": { "type": "integer" },
                "limit": { "type": "integer" },
                "total": { "type": "integer" }
            },
            "required": ["items"]
        }),
        "github_get_pull_request" => json!({
            "type": "object",
            "properties": {
                "number": { "type": "integer" },
                "title": { "type": "string" },
                "state": { "type": "string" },
                "url": { "type": "string" },
                "mergeable": { "type": ["boolean", "null"] }
            },
            "required": ["number", "title", "state", "url"]
        }),
        "github_get_file" => json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "ref": { "type": "string" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"]
        }),
        "github_merge_pull_request" => json!({
            "type": "object",
            "properties": { "merged": { "type": "boolean" }, "message": { "type": "string" } },
            "required": ["merged", "message"]
        }),
        "github_create_pull_request" | "github_create_issue" | "github_comment" | "github_reply_to_review_comment" | "github_close_pull_request" | "github_create_release" => json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer" },
                "url": { "type": "string" },
                "state": { "type": "string" }
            },
            "required": ["url"]
        }),
        "github_upload_release_asset" => json!({
            "type": "object",
            "properties": { "id": { "type": "integer" }, "url": { "type": "string" }, "name": { "type": "string" } },
            "required": ["url"]
        }),
        "github_set_branch_protection" | "github_remove_branch_protection" => json!({
            "type": "object",
            "properties": { "branch": { "type": "string" }, "protected": { "type": "boolean" } },
            "required": ["branch", "protected"]
        }),
        "github_delete_branch" => json!({
            "type": "object",
            "properties": { "branch": { "type": "string" }, "deleted": { "type": "boolean" } },
            "required": ["deleted"]
        }),
        "github_create_repository" | "github_get_repository" | "github_update_repository" => json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "url": { "type": "string" },
                "visibility": { "type": "string" },
                "archived": { "type": "boolean" },
                "defaultBranch": { "type": "string" },
                "topics": { "type": "array", "items": { "type": "string" } },
                "changes": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["url"]
        }),
        "github_set_repository_topics" => json!({
            "type": "object",
            "properties": { "topics": { "type": "array", "items": { "type": "string" } } },
            "required": ["topics"]
        }),
        "github_delete_repository" => json!({
            "type": "object",
            "properties": { "deleted": { "type": "boolean" } },
            "required": ["deleted"]
        }),
        "github_get_workflow_run" => json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer" },
                "name": { "type": "string" },
                "status": { "type": "string" },
                "conclusion": { "type": ["string", "null"] },
                "url": { "type": "string" },
                "jobs": { "type": "array", "items": { "type": "object" } }
            },
            "required": ["id", "status", "url"]
        }),
        "github_get_job_logs" => json!({
            "type": "object",
            "properties": {
                "job_id": { "type": "integer" },
                "tail": { "type": "string" }
            },
            "required": ["job_id", "tail"]
        }),
        "github_trigger_workflow" => json!({
            "type": "object",
            "properties": {
                "dispatched": { "type": "boolean" },
                "workflow": { "type": "string" },
                "ref": { "type": "string" }
            },
            "required": ["dispatched"]
        }),
        "github_rerun_workflow" => json!({
            "type": "object",
            "properties": {
                "rerun": { "type": "boolean" },
                "failed_only": { "type": "boolean" }
            },
            "required": ["rerun"]
        }),
        "github_cancel_workflow_run" => json!({
            "type": "object",
            "properties": { "cancelled": { "type": "boolean" } },
            "required": ["cancelled"]
        }),
        _ => return None,
    };
    Some(schema)
}

struct ToolOutput {
    text: String,
    structured: Option<Value>,
}

fn tool_result(outcome: Result<ToolOutput, String>) -> Value {
    match outcome {
        Ok(output) => {
            let mut result = json!({ "content": [{ "type": "text", "text": output.text }] });
            if let Some(structured) = output.structured {
                result["structuredContent"] = structured;
            }
            result
        }
        Err(message) => json!({ "content": [{ "type": "text", "text": message }], "isError": true }),
    }
}

fn call_tool(params: &Value, era: Era, capabilities: &Value, reader: &mut impl BufRead, writer: &mut impl Write) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let Some(spec) = config::tool_spec(&name) else {
        return tool_result(Err(format!("unknown tool: {name}")));
    };
    let config = config::load();
    let mut approved_by_request = false;
    if !config.allows(spec.name, spec.tier) {
        if !config.allow_requests {
            let reason = format!("'{name}' is disabled in the current github-mcp mode ({}) - enable it in the TUI (`github-mcp tui`)", config.mode);
            audit::record(&name, "denied", &reason);
            return tool_result(Err(reason));
        }
        // The agent may ask for what the mode disabled; the user decides per call instead of
        // having to leave the conversation to flip a switch.
        let message = format!(
            "The agent asks to use '{name}' ({} tool), which is off in the current github-mcp mode ({}). Allow this one call?",
            spec.tier.label(),
            config.mode,
        );
        match confirm(&name, &args, params, era, capabilities, reader, writer, &message) {
            Confirmation::Proceed => {
                approved_by_request = true;
                audit::record(&name, "requested", "allowed by the user for one call");
            }
            Confirmation::Respond(value) => return value,
        }
    }
    if let Some(reason) = repo_denial(&config, &name, &args) {
        audit::record(&name, "denied", &reason);
        return tool_result(Err(reason));
    }
    if !rate_limit_ok(config.rate_limit_per_minute) {
        let reason = format!("rate limit reached ({} calls/minute) - try again shortly or raise it in the TUI", config.rate_limit_per_minute);
        audit::record(&name, "denied", "rate limit reached");
        return tool_result(Err(reason));
    }
    // Admin tools can be made to ask the user first. The question runs through the client: a
    // modern one gets an input_required result and retries with the answer; a legacy one is asked
    // over the open stdio connection. A call the user just approved on request needs no second ask.
    if spec.tier == Tier::Admin && config.confirm_admin && !approved_by_request {
        let message = format!("The agent wants to run {name}. Allow it?");
        match confirm(&name, &args, params, era, capabilities, reader, writer, &message) {
            Confirmation::Proceed => {}
            Confirmation::Respond(value) => return value,
        }
    }
    let outcome = execute(&name, &args);
    match &outcome {
        Ok(output) => audit::record(&name, "ok", output.text.lines().next().unwrap_or("")),
        Err(message) => audit::record(&name, "error", message),
    }
    tool_result(outcome)
}

enum Confirmation {
    Proceed,
    Respond(Value),
}

fn confirm(tool: &str, args: &Value, params: &Value, era: Era, capabilities: &Value, reader: &mut impl BufRead, writer: &mut impl Write, message: &str) -> Confirmation {
    let state = request_state(tool, args);
    // A retry of a call we asked about: the client echoes our opaque state and the user's answer.
    // (Opaque to the client, so it is never parsed - only compared with what we would issue now.)
    if let Some(responses) = params.get("inputResponses") {
        let echoed = params.get("requestState").and_then(Value::as_str).unwrap_or_default();
        if echoed != state {
            // Not the question this answer belongs to (or edited on the way): ask again instead
            // of trusting it. Tampering can therefore only make the confirmation repeat.
            return ask(tool, &message, &state, era, capabilities, reader, writer);
        }
        let accepted = responses
            .get("confirm")
            .map(|response| {
                response.get("action").and_then(Value::as_str) == Some("accept")
                    && response.pointer("/content/confirm").and_then(Value::as_bool).unwrap_or(false)
            })
            .unwrap_or(false);
        if accepted {
            return Confirmation::Proceed;
        }
        let reason = "the user did not confirm this action";
        audit::record(tool, "denied", reason);
        return Confirmation::Respond(tool_result(Err(reason.into())));
    }
    ask(tool, &message, &state, era, capabilities, reader, writer)
}

fn ask(tool: &str, message: &str, state: &str, era: Era, capabilities: &Value, reader: &mut impl BufRead, writer: &mut impl Write) -> Confirmation {
    if capabilities.get("elicitation").is_none() {
        let reason = "confirmation is on, but this client cannot ask the user (no elicitation support) - turn it off in the TUI or use a client that can";
        audit::record(tool, "denied", reason);
        return Confirmation::Respond(tool_result(Err(reason.into())));
    }
    if era == Era::Modern {
        return Confirmation::Respond(input_required_result(message, state));
    }
    match elicit_legacy(reader, writer, message) {
        Ok(true) => Confirmation::Proceed,
        Ok(false) => {
            let reason = "the user did not confirm this action";
            audit::record(tool, "denied", reason);
            Confirmation::Respond(tool_result(Err(reason.into())))
        }
        Err(error) => {
            audit::record(tool, "error", &error);
            Confirmation::Respond(tool_result(Err(error)))
        }
    }
}

fn requested_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "confirm": { "type": "boolean", "title": "Confirm", "description": "Run this action?" } },
        "required": ["confirm"]
    })
}

fn input_required_result(message: &str, state: &str) -> Value {
    json!({
        "resultType": "input_required",
        "inputRequests": {
            "confirm": {
                "method": "elicitation/create",
                "params": { "mode": "form", "message": message, "requestedSchema": requested_schema() },
            }
        },
        "requestState": state,
    })
}

/// An opaque, verifiable marker for one question: the tool and a digest of its arguments.
/// Not a secret - tampering can only make the question repeat - so no key is needed.
fn request_state(tool: &str, args: &Value) -> String {
    let text = format!("{tool}:{args}");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{tool}:{hash:016x}")
}

/// The legacy way of asking: a server-to-client `elicitation/create` request on the same pipe.
/// While waiting, pings are answered and anything else is declined, so the client is never left
/// hanging on a message we cannot serve mid-confirmation.
fn elicit_legacy(reader: &mut impl BufRead, writer: &mut impl Write, message: &str) -> Result<bool, String> {
    let id = json!("github-mcp-confirm-1");
    let request = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "elicitation/create",
        "params": { "mode": "form", "message": message, "requestedSchema": requested_schema() },
    });
    writeln!(writer, "{request}").map_err(|error| format!("could not ask the client: {error}"))?;
    writer.flush().map_err(|error| format!("could not ask the client: {error}"))?;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).map_err(|error| error.to_string())? == 0 {
            return Err("the client closed the connection while confirming".into());
        }
        let Ok(incoming) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if incoming.get("id") == Some(&id) {
            if let Some(error) = incoming.get("error") {
                return Err(format!("the client could not ask the user: {error}"));
            }
            let result = incoming.get("result").cloned().unwrap_or(Value::Null);
            let accepted = result.get("action").and_then(Value::as_str) == Some("accept")
                && result.pointer("/content/confirm").and_then(Value::as_bool).unwrap_or(false);
            return Ok(accepted);
        }
        // A request from the client while we wait: answer pings, decline the rest.
        if incoming.get("method").is_some() {
            if let Some(other_id) = incoming.get("id") {
                let response = if incoming.get("method").and_then(Value::as_str) == Some("ping") {
                    json!({ "jsonrpc": "2.0", "id": other_id, "result": {} })
                } else {
                    json!({ "jsonrpc": "2.0", "id": other_id, "error": { "code": -32600, "message": "busy confirming a tool call" } })
                };
                let _ = writeln!(writer, "{response}");
                let _ = writer.flush();
            }
        }
    }
}

/// The repository a call would touch, when the allowlist has to judge it.
fn repo_denial(config: &Config, name: &str, args: &Value) -> Option<String> {
    if config.allowed_repos.is_empty() {
        return None; // nothing restricted
    }
    match touched_repo(name, args) {
        Some(repo) if config.repo_allowed(&repo) => None,
        Some(repo) => Some(format!("repository {repo} is not on the allowlist (github-mcp TUI -> Repos)")),
        // A push or a creation whose target cannot be read could touch anything.
        None if matches!(name, "git_push" | "github_create_repository") => Some(format!(
            "could not tell which GitHub repository this {name} targets, and an allowlist is set - name the owner"
        )),
        None => None,
    }
}

fn touched_repo(name: &str, args: &Value) -> Option<String> {
    if name == "git_push" {
        let directory = args.get("directory").and_then(Value::as_str)?;
        let remote = args.get("remote").and_then(Value::as_str).unwrap_or("origin");
        return github::remote_repo(directory, remote);
    }
    if name == "github_create_repository" {
        // The repository does not exist yet: the allowlist can only judge it when the owner is named.
        let owner = args.get("owner").and_then(Value::as_str)?;
        let repo = args.get("name").and_then(Value::as_str)?;
        return Some(format!("{owner}/{repo}"));
    }
    let owner = args.get("owner").and_then(Value::as_str)?;
    let repo = args.get("repo").and_then(Value::as_str)?;
    Some(format!("{owner}/{repo}"))
}

fn rate_limit_ok(limit: u32) -> bool {
    let mut window = RATE_WINDOW.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = Instant::now();
    while window.front().is_some_and(|at| now.duration_since(*at).as_secs() >= 60) {
        window.pop_front();
    }
    if window.len() >= limit as usize {
        return false;
    }
    window.push_back(now);
    true
}

fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("missing argument: {name}"))
}

fn number(args: &Value, name: &str) -> Result<u64, String> {
    args.get(name).and_then(Value::as_u64).ok_or_else(|| format!("missing argument: {name}"))
}

fn owner_repo(args: &Value) -> Result<(String, String), String> {
    Ok((arg(args, "owner")?.to_string(), arg(args, "repo")?.to_string()))
}

/// `limit`/`page` of a list call, clamped to what GitHub accepts.
fn page_args(args: &Value) -> (u32, u32) {
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30).clamp(1, 100) as u32;
    let page = args.get("page").and_then(Value::as_u64).unwrap_or(1).max(1) as u32;
    (limit, page)
}

fn encode_path(path: &str) -> String {
    path.split('/').map(github::encode).collect::<Vec<_>>().join("/")
}

/// Enough base64 for the contents API - no crate for twenty lines.
fn base64_decode(input: &str) -> Vec<u8> {
    fn sextet(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
            b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in input.bytes() {
        let Some(value) = sextet(byte) else { continue };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
        }
    }
    output
}

fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    match name {
        "github_whoami" => {
            let login = github::whoami()?;
            Ok(ToolOutput { text: format!("signed in as {login}"), structured: Some(json!({ "login": login })) })
        }
        "git_push" => {
            let directory = arg(args, "directory")?;
            let remote = args.get("remote").and_then(Value::as_str);
            let branch = args.get("branch").and_then(Value::as_str);
            let set_upstream = args.get("set_upstream").and_then(Value::as_bool).unwrap_or(false);
            let force_with_lease = args.get("force_with_lease").and_then(Value::as_bool).unwrap_or(false);
            let output = github::git_push(directory, remote, branch, set_upstream, force_with_lease)?;
            Ok(ToolOutput { text: output.clone(), structured: Some(json!({ "ok": true, "output": output })) })
        }
        "github_create_pull_request" => create_pull_request(args),
        "github_list_pull_requests" => list_pull_requests(args),
        "github_get_pull_request" => get_pull_request(args),
        "github_list_issues" => list_issues(args),
        "github_list_branches" => list_branches(args),
        "github_list_workflow_runs" => list_workflow_runs(args),
        "github_get_file" => get_file(args),
        "github_search_code" => search_code(args),
        "github_comment" => comment(args),
        "github_create_issue" => create_issue(args),
        "github_reply_to_review_comment" => reply_to_review_comment(args),
        "github_merge_pull_request" => merge_pull_request(args),
        "github_close_pull_request" => close_pull_request(args),
        "github_create_release" => create_release(args),
        "github_upload_release_asset" => upload_release_asset(args),
        "github_set_branch_protection" => set_branch_protection(args),
        "github_remove_branch_protection" => remove_branch_protection(args),
        "github_delete_branch" => delete_branch(args),
        "github_get_repository" => get_repository(args),
        "github_create_repository" => create_repository(args),
        "github_update_repository" => update_repository(args),
        "github_set_repository_topics" => set_repository_topics(args),
        "github_delete_repository" => delete_repository(args),
        "github_list_workflows" => list_workflows(args),
        "github_get_workflow_run" => get_workflow_run(args),
        "github_get_job_logs" => get_job_logs(args),
        "github_list_artifacts" => list_artifacts(args),
        "github_trigger_workflow" => trigger_workflow(args),
        "github_rerun_workflow" => rerun_workflow(args),
        "github_cancel_workflow_run" => cancel_workflow_run(args),
        other => Err(format!("unknown tool: {other}")),
    }
}

fn numbered(items: &[Value], empty: &str) -> String {
    if items.is_empty() {
        return empty.to_string();
    }
    items
        .iter()
        .map(|item| {
            format!(
                "#{} {} [{}] {}",
                item["number"].as_u64().unwrap_or(0),
                item["title"].as_str().unwrap_or(""),
                item["state"].as_str().unwrap_or(""),
                item["url"].as_str().unwrap_or(""),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn create_pull_request(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let mut payload = json!({
        "title": arg(args, "title")?,
        "head": arg(args, "head")?,
        "base": arg(args, "base")?,
    });
    if let Some(body) = args.get("body").and_then(Value::as_str) {
        payload["body"] = json!(body);
    }
    let token = github::token()?;
    let pr = github::api(&token, "POST", &format!("/repos/{owner}/{repo}/pulls"), Some(payload))?;
    let number = pr.get("number").and_then(Value::as_u64).unwrap_or(0);
    let url = pr.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput {
        text: format!("opened pull request #{number}: {url}"),
        structured: Some(json!({ "id": number, "url": url, "state": pr.get("state") })),
    })
}

fn list_pull_requests(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let state = args.get("state").and_then(Value::as_str).unwrap_or("open");
    let token = github::token()?;
    let prs = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/pulls?state={state}&per_page={limit}&page={page}"), None)?;
    let items: Vec<Value> = prs
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|pr| {
            json!({
                "number": pr.get("number"),
                "title": pr.get("title"),
                "state": pr.get("state"),
                "draft": pr.get("draft"),
                "url": pr.get("html_url"),
            })
        })
        .collect();
    Ok(ToolOutput {
        text: numbered(&items, &format!("no {state} pull requests")),
        structured: Some(json!({ "items": items, "page": page, "limit": limit })),
    })
}

fn get_pull_request(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let number = number(args, "number")?;
    let token = github::token()?;
    let pr = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/pulls/{number}"), None)?;
    let text = |key: &str| pr.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let nested = |outer: &str, inner: &str| {
        pr.get(outer).and_then(|value| value.get(inner)).and_then(Value::as_str).unwrap_or("").to_string()
    };
    let merged = pr.get("merged").and_then(Value::as_bool).unwrap_or(false);
    let state = if merged { "merged".to_string() } else { text("state") };
    let draft = if pr.get("draft").and_then(Value::as_bool).unwrap_or(false) { ", draft" } else { "" };
    let mergeable = pr.get("mergeable").and_then(Value::as_bool);
    let note = if mergeable == Some(false) { "\nnote: not mergeable as is" } else { "" };
    Ok(ToolOutput {
        text: format!(
            "#{number} {} [{state}{draft}]\n{} -> {}\nby {}{note}\n{}",
            text("title"),
            nested("head", "label"),
            nested("base", "label"),
            nested("user", "login"),
            text("html_url"),
        ),
        structured: Some(json!({ "number": number, "title": text("title"), "state": state, "url": text("html_url"), "mergeable": mergeable })),
    })
}

fn list_issues(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let state = args.get("state").and_then(Value::as_str).unwrap_or("open");
    let token = github::token()?;
    let issues = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/issues?state={state}&per_page={limit}&page={page}"), None)?;
    // The issues endpoint also returns pull requests; they are not issues here.
    let items: Vec<Value> = issues
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|issue| issue.get("pull_request").is_none())
        .map(|issue| {
            json!({
                "number": issue.get("number"),
                "title": issue.get("title"),
                "state": issue.get("state"),
                "url": issue.get("html_url"),
            })
        })
        .collect();
    Ok(ToolOutput {
        text: numbered(&items, &format!("no {state} issues")),
        structured: Some(json!({ "items": items, "page": page, "limit": limit })),
    })
}

fn list_branches(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let token = github::token()?;
    let branches = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/branches?per_page={limit}&page={page}"), None)?;
    let items: Vec<Value> = branches
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|branch| {
            json!({
                "name": branch.get("name"),
                "sha": branch.pointer("/commit/sha"),
                "protected": branch.get("protected"),
            })
        })
        .collect();
    let text = if items.is_empty() {
        "no branches".to_string()
    } else {
        items
            .iter()
            .map(|branch| {
                let sha = branch["sha"].as_str().unwrap_or("");
                format!(
                    "{} {} {}",
                    branch["name"].as_str().unwrap_or(""),
                    sha.get(..7).unwrap_or(sha),
                    if branch["protected"].as_bool().unwrap_or(false) { "[protected]" } else { "" },
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(ToolOutput { text, structured: Some(json!({ "items": items, "page": page, "limit": limit })) })
}

fn list_workflow_runs(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let mut path = format!("/repos/{owner}/{repo}/actions/runs?per_page={limit}&page={page}");
    if let Some(branch) = args.get("branch").and_then(Value::as_str) {
        path.push_str(&format!("&branch={}", github::encode(branch)));
    }
    let token = github::token()?;
    let runs = github::api(&token, "GET", &path, None)?;
    let items: Vec<Value> = runs
        .get("workflow_runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|run| {
            json!({
                "id": run.get("id"),
                "name": run.get("name"),
                "status": run.get("status"),
                "conclusion": run.get("conclusion"),
                "branch": run.get("head_branch"),
                "event": run.get("event"),
                "url": run.get("html_url"),
            })
        })
        .collect();
    let text = if items.is_empty() {
        "no workflow runs".to_string()
    } else {
        items
            .iter()
            .map(|run| {
                let conclusion = run["conclusion"].as_str().unwrap_or("-");
                format!(
                    "{} {} [{}/{}] {} {}",
                    run["id"].as_u64().unwrap_or(0),
                    run["name"].as_str().unwrap_or(""),
                    run["status"].as_str().unwrap_or(""),
                    conclusion,
                    run["branch"].as_str().unwrap_or(""),
                    run["url"].as_str().unwrap_or(""),
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(ToolOutput { text, structured: Some(json!({ "items": items, "page": page, "limit": limit })) })
}

fn get_file(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let path = arg(args, "path")?;
    let reference = args.get("ref").and_then(Value::as_str);
    let mut url = format!("/repos/{owner}/{repo}/contents/{}", encode_path(path));
    if let Some(reference) = reference {
        url.push_str(&format!("?ref={}", github::encode(reference)));
    }
    let token = github::token()?;
    let file = github::api(&token, "GET", &url, None)?;
    if file.get("type").and_then(Value::as_str) != Some("file") {
        return Err("that path is a directory or a submodule, not a file".into());
    }
    let content = file
        .get("content")
        .and_then(Value::as_str)
        .map(|encoded| String::from_utf8_lossy(&base64_decode(encoded)).to_string())
        .unwrap_or_default();
    let ref_label = reference.unwrap_or("default branch");
    Ok(ToolOutput {
        text: format!("{path} ({ref_label})\n{content}"),
        structured: Some(json!({ "path": path, "ref": ref_label, "content": content })),
    })
}

fn search_code(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let query = arg(args, "query")?;
    let (limit, page) = page_args(args);
    let scoped = format!("{query} repo:{owner}/{repo}");
    let token = github::token()?;
    let found = github::api(&token, "GET", &format!("/search/code?q={}&per_page={limit}&page={page}", github::encode(&scoped)), None)?;
    let total = found.get("total_count").and_then(Value::as_u64).unwrap_or(0);
    let items: Vec<Value> = found
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|item| json!({ "path": item.get("path"), "url": item.get("html_url") }))
        .collect();
    let text = if items.is_empty() {
        format!("no matches for {query}")
    } else {
        format!(
            "{total} matches\n{}",
            items
                .iter()
                .map(|item| format!("{} {}", item["path"].as_str().unwrap_or(""), item["url"].as_str().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    Ok(ToolOutput { text, structured: Some(json!({ "items": items, "total": total, "page": page, "limit": limit })) })
}

fn comment(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let number = number(args, "number")?;
    let body = arg(args, "body")?;
    let token = github::token()?;
    let comment = github::api(&token, "POST", &format!("/repos/{owner}/{repo}/issues/{number}/comments"), Some(json!({ "body": body })))?;
    let url = comment.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput {
        text: format!("commented: {url}"),
        structured: Some(json!({ "id": comment.get("id"), "url": url })),
    })
}

fn create_issue(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let mut payload = json!({ "title": arg(args, "title")? });
    if let Some(body) = args.get("body").and_then(Value::as_str) {
        payload["body"] = json!(body);
    }
    if let Some(labels) = args.get("labels").and_then(Value::as_array) {
        payload["labels"] = json!(labels);
    }
    let token = github::token()?;
    let issue = github::api(&token, "POST", &format!("/repos/{owner}/{repo}/issues"), Some(payload))?;
    let number = issue.get("number").and_then(Value::as_u64).unwrap_or(0);
    let url = issue.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput {
        text: format!("opened issue #{number}: {url}"),
        structured: Some(json!({ "id": number, "url": url, "state": issue.get("state") })),
    })
}

fn reply_to_review_comment(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let comment_id = number(args, "comment_id")?;
    let body = arg(args, "body")?;
    let token = github::token()?;
    let reply = github::api(
        &token,
        "POST",
        &format!("/repos/{owner}/{repo}/pulls/comments/{comment_id}/replies"),
        Some(json!({ "body": body })),
    )?;
    let url = reply.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput {
        text: format!("replied: {url}"),
        structured: Some(json!({ "id": reply.get("id"), "url": url })),
    })
}

fn merge_pull_request(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let number = number(args, "number")?;
    let method = args.get("method").and_then(Value::as_str).unwrap_or("merge");
    let token = github::token()?;
    let result = github::api(&token, "PUT", &format!("/repos/{owner}/{repo}/pulls/{number}/merge"), Some(json!({ "merge_method": method })))?;
    let message = result.get("message").and_then(Value::as_str).unwrap_or("").to_string();
    if result.get("merged").and_then(Value::as_bool).unwrap_or(false) {
        Ok(ToolOutput { text: format!("merged #{number} ({method}): {message}"), structured: Some(json!({ "merged": true, "message": message })) })
    } else {
        Err(format!("not merged: {message}"))
    }
}

fn close_pull_request(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let number = number(args, "number")?;
    let token = github::token()?;
    let pr = github::api(&token, "PATCH", &format!("/repos/{owner}/{repo}/pulls/{number}"), Some(json!({ "state": "closed" })))?;
    let url = pr.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput {
        text: format!("closed #{number}: {url}"),
        structured: Some(json!({ "id": number, "url": url, "state": "closed" })),
    })
}

fn create_release(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let mut payload = json!({ "tag_name": arg(args, "tag")? });
    for (field, argument) in [("name", "title"), ("body", "body"), ("target_commitish", "target")] {
        if let Some(value) = args.get(argument).and_then(Value::as_str) {
            payload[field] = json!(value);
        }
    }
    for flag in ["draft", "prerelease"] {
        if let Some(value) = args.get(flag).and_then(Value::as_bool) {
            payload[flag] = json!(value);
        }
    }
    let token = github::token()?;
    let release = github::api(&token, "POST", &format!("/repos/{owner}/{repo}/releases"), Some(payload))?;
    let url = release.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    let tag = release.get("tag_name").and_then(Value::as_str).unwrap_or("");
    Ok(ToolOutput {
        text: format!("published release {tag}: {url}"),
        structured: Some(json!({ "id": release.get("id"), "url": url, "state": if release.get("draft").and_then(Value::as_bool).unwrap_or(false) { "draft" } else { "published" } })),
    })
}

fn upload_release_asset(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let release_id = number(args, "release_id")?;
    let path = arg(args, "path")?;
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| path.rsplit(['/', '\\']).next().unwrap_or(path));
    let token = github::token()?;
    let asset = github::upload_release_asset(&token, &owner, &repo, release_id, name, path)?;
    let url = asset.get("browser_download_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput {
        text: format!("uploaded {name}: {url}"),
        structured: Some(json!({ "id": asset.get("id"), "url": url, "name": name })),
    })
}

fn set_branch_protection(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let branch = arg(args, "branch")?;
    let reviews = args.get("reviews").and_then(Value::as_u64).unwrap_or(1).min(10);
    let force_push = args.get("allow_force_push").and_then(Value::as_bool).unwrap_or(false);
    let payload = json!({
        "required_status_checks": null,
        "enforce_admins": args.get("enforce_admins").and_then(Value::as_bool).unwrap_or(false),
        "required_pull_request_reviews": if reviews > 0 { json!({ "required_approving_review_count": reviews }) } else { Value::Null },
        "restrictions": null,
        "required_linear_history": args.get("linear_history").and_then(Value::as_bool).unwrap_or(false),
        "allow_force_pushes": force_push,
        "allow_deletions": false,
    });
    let token = github::token()?;
    github::api(&token, "PUT", &format!("/repos/{owner}/{repo}/branches/{}/protection", github::encode(branch)), Some(payload))?;
    Ok(ToolOutput {
        text: format!(
            "protected {branch}: {reviews} required review(s), force pushes {}, admins {}",
            if force_push { "allowed" } else { "blocked" },
            if args.get("enforce_admins").and_then(Value::as_bool).unwrap_or(false) { "enforced" } else { "exempt" },
        ),
        structured: Some(json!({ "branch": branch, "protected": true })),
    })
}

fn remove_branch_protection(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let branch = arg(args, "branch")?;
    let token = github::token()?;
    // GitHub answers 204 with no body for this one.
    github::api(&token, "DELETE", &format!("/repos/{owner}/{repo}/branches/{}/protection", github::encode(branch)), None)?;
    Ok(ToolOutput {
        text: format!("protection removed from {branch}"),
        structured: Some(json!({ "branch": branch, "protected": false })),
    })
}

fn delete_branch(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let branch = arg(args, "branch")?;
    let token = github::token()?;
    github::api(&token, "DELETE", &format!("/repos/{owner}/{repo}/git/refs/heads/{}", encode_path(branch)), None)?;
    Ok(ToolOutput {
        text: format!("deleted branch {branch}"),
        structured: Some(json!({ "branch": branch, "deleted": true })),
    })
}

fn repository_facts(value: &Value) -> Value {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    json!({
        "name": text("full_name"),
        "url": text("html_url"),
        "visibility": text("visibility"),
        "archived": value.get("archived").and_then(Value::as_bool).unwrap_or(false),
        "defaultBranch": text("default_branch"),
        "topics": value.get("topics").and_then(Value::as_array).cloned().unwrap_or_default(),
    })
}

fn get_repository(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let token = github::token()?;
    let value = github::api(&token, "GET", &format!("/repos/{owner}/{repo}"), None)?;
    let facts = repository_facts(&value);
    let description = value.get("description").and_then(Value::as_str).unwrap_or("");
    let stars = value.get("stargazers_count").and_then(Value::as_u64).unwrap_or(0);
    let forks = value.get("forks_count").and_then(Value::as_u64).unwrap_or(0);
    let topics: Vec<&str> = facts["topics"].as_array().map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    Ok(ToolOutput {
        text: format!(
            "{owner}/{repo} [{}]{} - {description}\nstars {stars} · forks {forks} · default branch {}\ntopics: {}\n{}",
            facts["visibility"].as_str().unwrap_or(""),
            if facts["archived"].as_bool().unwrap_or(false) { " archived" } else { "" },
            facts["defaultBranch"].as_str().unwrap_or(""),
            if topics.is_empty() { "(none)".to_string() } else { topics.join(", ") },
            facts["url"].as_str().unwrap_or(""),
        ),
        structured: Some(facts),
    })
}

fn create_repository(args: &Value) -> Result<ToolOutput, String> {
    let mut payload = json!({
        "name": arg(args, "name")?,
        // A repository becomes public only when the caller asks for it.
        "private": args.get("private").and_then(Value::as_bool).unwrap_or(true),
    });
    if let Some(description) = args.get("description").and_then(Value::as_str) {
        payload["description"] = json!(description);
    }
    if let Some(auto_init) = args.get("auto_init").and_then(Value::as_bool) {
        payload["auto_init"] = json!(auto_init);
    }
    let token = github::token()?;
    let path = match args.get("owner").and_then(Value::as_str) {
        Some(owner) => format!("/orgs/{owner}/repos"),
        None => "/user/repos".to_string(),
    };
    let value = github::api(&token, "POST", &path, Some(payload))?;
    let facts = repository_facts(&value);
    Ok(ToolOutput {
        text: format!("created repository {}: {}", facts["name"].as_str().unwrap_or(""), facts["url"].as_str().unwrap_or("")),
        structured: Some(facts),
    })
}

fn update_repository(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let mut payload = Map::new();
    let mut changes = Vec::new();
    for (field, argument) in [("description", "description"), ("homepage", "homepage"), ("default_branch", "default_branch")] {
        if let Some(value) = args.get(argument).and_then(Value::as_str) {
            payload.insert(field.to_string(), json!(value));
            changes.push(format!("{field} = {value}"));
        }
    }
    for field in ["private", "archived", "has_issues", "has_wiki", "has_discussions", "has_projects"] {
        if let Some(value) = args.get(field).and_then(Value::as_bool) {
            payload.insert(field.to_string(), json!(value));
            changes.push(format!("{field} = {value}"));
        }
    }
    if payload.is_empty() {
        return Err("nothing to change - pass at least one setting".into());
    }
    let token = github::token()?;
    let value = github::api(&token, "PATCH", &format!("/repos/{owner}/{repo}"), Some(Value::Object(payload)))?;
    let facts = repository_facts(&value);
    Ok(ToolOutput {
        text: format!("updated {owner}/{repo}: {}\n{}", changes.join(", "), facts["url"].as_str().unwrap_or("")),
        structured: Some(json!({ "url": facts["url"], "changes": changes })),
    })
}

fn set_repository_topics(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let Some(topics) = args.get("topics").and_then(Value::as_array) else {
        return Err("missing argument: topics".into());
    };
    let topics: Vec<&str> = topics.iter().filter_map(Value::as_str).collect();
    let token = github::token()?;
    let value = github::api(&token, "PUT", &format!("/repos/{owner}/{repo}/topics"), Some(json!({ "names": topics })))?;
    let names: Vec<String> = value.get("names").and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    Ok(ToolOutput {
        text: format!("topics of {owner}/{repo}: {}", if names.is_empty() { "(none)".to_string() } else { names.join(", ") }),
        structured: Some(json!({ "topics": names })),
    })
}

fn delete_repository(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let token = github::token()?;
    // Needs the delete_repo scope; GitHub says so in the error when it is missing.
    github::api(&token, "DELETE", &format!("/repos/{owner}/{repo}"), None)?;
    Ok(ToolOutput {
        text: format!("deleted repository {owner}/{repo}"),
        structured: Some(json!({ "deleted": true })),
    })
}

fn list_workflows(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let token = github::token()?;
    let value = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/actions/workflows?per_page={limit}&page={page}"), None)?;
    let items: Vec<Value> = value
        .get("workflows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|workflow| {
            json!({
                "id": workflow.get("id"),
                "name": workflow.get("name"),
                "state": workflow.get("state"),
                "path": workflow.get("path"),
            })
        })
        .collect();
    let text = if items.is_empty() {
        "no workflows".to_string()
    } else {
        items
            .iter()
            .map(|workflow| {
                format!(
                    "{} {} [{}] {}",
                    workflow["id"].as_u64().unwrap_or(0),
                    workflow["name"].as_str().unwrap_or(""),
                    workflow["state"].as_str().unwrap_or(""),
                    workflow["path"].as_str().unwrap_or(""),
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(ToolOutput { text, structured: Some(json!({ "items": items, "page": page, "limit": limit })) })
}

fn get_workflow_run(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let run_id = number(args, "run_id")?;
    let token = github::token()?;
    let run = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/actions/runs/{run_id}"), None)?;
    let jobs_value = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/actions/runs/{run_id}/jobs?per_page=100"), None)?;
    let jobs: Vec<Value> = jobs_value
        .get("jobs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|job| {
            json!({
                "id": job.get("id"),
                "name": job.get("name"),
                "status": job.get("status"),
                "conclusion": job.get("conclusion"),
            })
        })
        .collect();
    let text = |key: &str| run.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let conclusion = text("conclusion");
    let mut body = format!(
        "#{run_id} {} [{}{}] on {}\n{}",
        text("name"),
        text("status"),
        if conclusion.is_empty() { String::new() } else { format!("/{conclusion}") },
        text("head_branch"),
        text("html_url"),
    );
    for job in &jobs {
        body.push_str(&format!(
            "\n  {} {:<40} {}",
            job["id"].as_u64().unwrap_or(0),
            job["name"].as_str().unwrap_or(""),
            job["conclusion"].as_str().or_else(|| job["status"].as_str()).unwrap_or(""),
        ));
    }
    Ok(ToolOutput {
        text: body,
        structured: Some(json!({ "id": run_id, "name": text("name"), "status": text("status"), "conclusion": run.get("conclusion"), "url": text("html_url"), "jobs": jobs })),
    })
}

fn get_job_logs(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let job_id = number(args, "job_id")?;
    let wanted = args.get("lines").and_then(Value::as_u64).unwrap_or(200).clamp(10, 2000) as usize;
    let token = github::token()?;
    let log = github::api_text(&token, &format!("/repos/{owner}/{repo}/actions/jobs/{job_id}/logs"))?;
    let all: Vec<&str> = log.lines().collect();
    let tail = all[all.len().saturating_sub(wanted)..].join("\n");
    Ok(ToolOutput {
        text: format!("job {job_id}: last {} of {} lines\n{tail}", all.len().min(wanted), all.len()),
        structured: Some(json!({ "job_id": job_id, "tail": tail })),
    })
}

fn list_artifacts(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let token = github::token()?;
    let value = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/actions/artifacts?per_page={limit}&page={page}"), None)?;
    let items: Vec<Value> = value
        .get("artifacts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|artifact| {
            json!({
                "id": artifact.get("id"),
                "name": artifact.get("name"),
                "size": artifact.get("size_in_bytes"),
                "expired": artifact.get("expired"),
                "url": artifact.get("archive_download_url"),
            })
        })
        .collect();
    let text = if items.is_empty() {
        "no artifacts".to_string()
    } else {
        items
            .iter()
            .map(|artifact| {
                format!(
                    "{} {} ({} KB){}",
                    artifact["id"].as_u64().unwrap_or(0),
                    artifact["name"].as_str().unwrap_or(""),
                    artifact["size"].as_u64().unwrap_or(0) / 1024,
                    if artifact["expired"].as_bool().unwrap_or(false) { " expired" } else { "" },
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let total = value.get("total_count").and_then(Value::as_u64).unwrap_or(0);
    Ok(ToolOutput { text, structured: Some(json!({ "items": items, "total": total, "page": page, "limit": limit })) })
}

fn trigger_workflow(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let workflow = arg(args, "workflow")?;
    let reference = arg(args, "ref")?;
    let mut payload = json!({ "ref": reference });
    if let Some(inputs) = args.get("inputs").and_then(Value::as_object) {
        payload["inputs"] = json!(inputs);
    }
    let token = github::token()?;
    // The workflow must allow workflow_dispatch; GitHub refuses otherwise.
    github::api(&token, "POST", &format!("/repos/{owner}/{repo}/actions/workflows/{}/dispatches", github::encode(workflow)), Some(payload))?;
    Ok(ToolOutput {
        text: format!("dispatched {workflow} on {reference}"),
        structured: Some(json!({ "dispatched": true, "workflow": workflow, "ref": reference })),
    })
}

fn rerun_workflow(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let run_id = number(args, "run_id")?;
    let failed_only = args.get("failed_only").and_then(Value::as_bool).unwrap_or(false);
    let token = github::token()?;
    let action = if failed_only { "rerun-failed-jobs" } else { "rerun" };
    github::api(&token, "POST", &format!("/repos/{owner}/{repo}/actions/runs/{run_id}/{action}"), None)?;
    Ok(ToolOutput {
        text: format!("rerun requested for {run_id}{}", if failed_only { " (failed jobs only)" } else { "" }),
        structured: Some(json!({ "rerun": true, "failed_only": failed_only })),
    })
}

fn cancel_workflow_run(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let run_id = number(args, "run_id")?;
    let token = github::token()?;
    github::api(&token, "POST", &format!("/repos/{owner}/{repo}/actions/runs/{run_id}/cancel"), None)?;
    Ok(ToolOutput {
        text: format!("cancellation requested for {run_id}"),
        structured: Some(json!({ "cancelled": true })),
    })
}

// ---------------------------------------------------------------------------------------------
// Documentation for the agent, served as MCP resources (github-mcp://docs/...).
// ---------------------------------------------------------------------------------------------

const DOCS: &[(&str, &str, &str)] = &[
    ("github-mcp://docs/overview", "overview", "How github-mcp works: modes, confirmation, allowlist, limits"),
    ("github-mcp://docs/tools", "tools", "Every tool with its tier and arguments"),
    ("github-mcp://docs/config", "config", "The settings file the TUI edits"),
];

fn docs_list() -> Value {
    json!({ "resources": DOCS.iter().map(|(uri, name, description)| json!({
        "uri": uri,
        "name": name,
        "title": name,
        "description": description,
        "mimeType": "text/markdown",
    })).collect::<Vec<_>>() })
}

fn docs_read(uri: &str) -> Option<String> {
    match uri {
        "github-mcp://docs/overview" => Some(overview_doc()),
        "github-mcp://docs/tools" => Some(tools_doc()),
        "github-mcp://docs/config" => Some(config_doc()),
        _ => None,
    }
}

fn overview_doc() -> String {
    format!(
        "# github-mcp\n\nAn MCP server that works on real GitHub repositories with the signed-in account.\n\n\
         ## Modes\n\n\
         - `read-only` - only tools that read;\n\
         - `standard` (default) - read and write;\n\
         - `full` - also admin (merge, close, release, branch protection, delete branch);\n\
         - `custom` - a hand-picked tool list.\n\n\
         Every call is checked against the mode, the repository allowlist and a per-minute rate limit,\n\
         and recorded in the audit log. A tool the mode disabled can still be requested - the agent\n\
         asks, and the user allows that one call or refuses. Admin tools can be made to ask for\n\
         confirmation as well - relay the question honestly, never answer it yourself.\n\n\
         ## Files\n\n\
         - config: `{}`\n\
         - audit log: `{}`\n\n\
         ## More\n\n\
         Read `github-mcp://docs/tools` for the tool reference and `github-mcp://docs/config` for the settings.\n",
        config::config_path().display(),
        audit::audit_path().display(),
    )
}

/// Generated from the same catalog and schemas the server answers with, so it cannot drift.
fn tools_doc() -> String {
    let mut doc = String::from(
        "# Tools\n\nEach tool also says its tier: read tools only look, write tools change a repository, admin tools can destroy things and may ask for confirmation.\n",
    );
    for tool in config::TOOLS {
        doc.push_str(&format!("\n## `{}` ({}, {})\n\n{}\n", tool.name, tool.category.label(), tool.tier.label(), tool.summary));
        let schema = schema(tool.name);
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (name, property) in properties {
                let description = property
                    .get("description")
                    .and_then(Value::as_str)
                    .or_else(|| property.get("type").and_then(Value::as_str))
                    .unwrap_or("");
                let mark = if required.contains(&name.as_str()) { " (required)" } else { "" };
                doc.push_str(&format!("- `{name}`{mark} - {description}\n"));
            }
        }
    }
    doc
}

fn config_doc() -> String {
    let current = config::load();
    format!(
        "# config.json\n\nEdited by the TUI (`github-mcp tui`); the server re-reads it on every call.\n\n\
         Location: `{}`\n\n```json\n{}\n```\n\n\
         - `mode` - read-only | standard | full | custom\n\
         - `enabled` - the tool list used in custom mode\n\
         - `allowedRepos` - `owner/repo` entries the agent may touch (empty = all)\n\
         - `rateLimitPerMinute` - tool calls per minute\n\
         - `confirmAdmin` - ask the user before admin tools run\n\
         - `allowRequests` - let the agent ask for a tool its mode disabled\n",
        config::config_path().display(),
        serde_json::to_string_pretty(&current.to_json()).unwrap_or_default(),
    )
}



