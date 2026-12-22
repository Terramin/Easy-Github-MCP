//! The GitHub provider: repository, pull request, issue, release and Actions tools.
//!
//! The REST plumbing (token, retries, uploads) lives in `crate::github`; this module owns the
//! tool surface - schemas, execution and the text an agent reads back.

use serde_json::{json, Map, Value};

use crate::github;

use super::{arg, number, ToolOutput};

pub fn schema(name: &str) -> Value {
    match name {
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

/// The JSON shape a successful call returns as `structuredContent`, when it returns one.
pub fn output_schema(name: &str) -> Option<Value> {
    let schema = match name {
        "github_whoami" => json!({
            "type": "object",
            "properties": { "login": { "type": "string" } },
            "required": ["login"]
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

fn owner_repo(args: &Value) -> Result<(String, String), String> {
    let owner = arg(args, "owner")?;
    let repo = arg(args, "repo")?;
    check_name("owner", owner)?;
    check_name("repo", repo)?;
    Ok((owner.to_string(), repo.to_string()))
}

/// `limit`/`page` of a list call, clamped to what GitHub accepts. A page too large for a
/// `u32` is clamped, not truncated to a different number.
fn page_args(args: &Value) -> (u32, u32) {
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30).clamp(1, 100) as u32;
    let page = args.get("page").and_then(Value::as_u64).unwrap_or(1).max(1).min(u32::MAX as u64) as u32;
    (limit, page)
}

/// The `state` filter of the issue and pull request lists: only the three values GitHub knows,
/// so it cannot smuggle extra query parameters into the URL.
fn state_arg(args: &Value) -> Result<&'static str, String> {
    match args.get("state").and_then(Value::as_str).unwrap_or("open") {
        "open" => Ok("open"),
        "closed" => Ok("closed"),
        "all" => Ok("all"),
        other => Err(format!("state must be open, closed or all, not '{other}'")),
    }
}

fn encode_path(path: &str) -> String {
    path.split('/').map(github::encode).collect::<Vec<_>>().join("/")
}

/// A GitHub account or repository name: `[A-Za-z0-9._-]`. GitHub allows nothing else, and
/// anything else could change the URL - `#` drops the rest as a fragment, `?` starts a query,
/// `%` re-encodes what follows.
fn check_name(kind: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{kind} is empty"));
    }
    if !value.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')) {
        return Err(format!("{kind} '{value}' may only contain letters, digits, '.', '_' and '-'"));
    }
    if value == "." || value == ".." {
        return Err(format!("{kind} '{value}' is not allowed: dot segments change the URL"));
    }
    Ok(())
}

/// One URL path component (owner, repository, a branch segment): `encode` keeps `.` and `-`, so
/// an unchecked name could still walk the path (`..`) or be read as an option (`--upload-pack`).
/// Characters that could end or reshape the URL even before encoding (`%`, `#`, `?`) and
/// whitespace are refused too.
fn check_segment(kind: &str, value: &str) -> Result<(), String> {
    check_component(kind, value, false)
}

/// A file path segment: the same checks, except spaces - ordinary in file names, and every
/// segment is percent-encoded before it enters the URL.
fn check_file_segment(kind: &str, value: &str) -> Result<(), String> {
    check_component(kind, value, true)
}

fn check_component(kind: &str, value: &str, allow_space: bool) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{kind} is empty"));
    }
    if value.contains('/') || value.contains('\\') {
        return Err(format!("{kind} '{value}' must be one name, not a path"));
    }
    if value == "." || value == ".." {
        return Err(format!("{kind} '{value}' is not allowed: dot segments change the URL"));
    }
    if value.starts_with('-') {
        return Err(format!("{kind} '{value}' looks like an option: it must not start with '-'"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{kind} '{value}' contains a control character"));
    }
    if value.contains(['%', '#', '?']) {
        return Err(format!("{kind} '{value}' contains a character that would change the URL"));
    }
    if value.chars().any(|character| character.is_whitespace() && !(allow_space && character == ' ')) {
        return Err(format!("{kind} '{value}' contains whitespace"));
    }
    Ok(())
}

/// A slash-separated name (a branch or ref): every segment is checked on its own, so
/// `feature/x-1` passes while `a/../b` and `a//b` do not.
fn check_path(kind: &str, value: &str) -> Result<(), String> {
    check_path_with(kind, value, check_segment)
}

/// A file path: like [`check_path`], but spaces are allowed inside a segment.
fn check_file_path(kind: &str, value: &str) -> Result<(), String> {
    check_path_with(kind, value, check_file_segment)
}

fn check_path_with(kind: &str, value: &str, check: fn(&str, &str) -> Result<(), String>) -> Result<(), String> {
    if value.starts_with('/') || value.ends_with('/') {
        return Err(format!("{kind} '{value}' must be relative and must not end with '/'"));
    }
    for segment in value.split('/') {
        check(kind, segment)?;
    }
    Ok(())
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

pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    match name {
        "github_whoami" => {
            let login = github::whoami()?;
            Ok(ToolOutput { images: Vec::new(), text: format!("signed in as {login}"), structured: Some(json!({ "login": login })) })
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
    let head = arg(args, "head")?;
    let base = arg(args, "base")?;
    check_path("head", head)?;
    check_path("base", base)?;
    let mut payload = json!({
        "title": arg(args, "title")?,
        "head": head,
        "base": base,
    });
    if let Some(body) = args.get("body").and_then(Value::as_str) {
        payload["body"] = json!(body);
    }
    let token = github::token()?;
    let pr = github::api(&token, "POST", &format!("/repos/{owner}/{repo}/pulls"), Some(payload))?;
    let number = pr.get("number").and_then(Value::as_u64).unwrap_or(0);
    let url = pr.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput { images: Vec::new(),
        text: format!("opened pull request #{number}: {url}"),
        structured: Some(json!({ "id": number, "url": url, "state": pr.get("state") })),
    })
}

fn list_pull_requests(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let state = state_arg(args)?;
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
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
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
    let state = state_arg(args)?;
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
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(), text, structured: Some(json!({ "items": items, "page": page, "limit": limit })) })
}

fn list_workflow_runs(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let (limit, page) = page_args(args);
    let mut path = format!("/repos/{owner}/{repo}/actions/runs?per_page={limit}&page={page}");
    if let Some(branch) = args.get("branch").and_then(Value::as_str) {
        check_path("branch", branch)?;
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
    Ok(ToolOutput { images: Vec::new(), text, structured: Some(json!({ "items": items, "page": page, "limit": limit })) })
}

fn get_file(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let path = arg(args, "path")?;
    check_file_path("path", path)?;
    let reference = args.get("ref").and_then(Value::as_str);
    if let Some(reference) = reference {
        check_path("ref", reference)?;
    }
    let mut url = format!("/repos/{owner}/{repo}/contents/{}", encode_path(path));
    if let Some(reference) = reference {
        url.push_str(&format!("?ref={}", github::encode(reference)));
    }
    let token = github::token()?;
    let file = github::api(&token, "GET", &url, None)?;
    if file.get("type").and_then(Value::as_str) != Some("file") {
        return Err("that path is a directory or a submodule, not a file".into());
    }
    let mut content = file_content(&file).unwrap_or_default();
    // The contents API leaves `content` empty for files over 1 MB; the blob API still has them.
    let size = file.get("size").and_then(Value::as_u64).unwrap_or(0);
    let mut note = String::new();
    if needs_blob(&file) {
        // The sha is GitHub's own, but only a hex object id is ever put in the URL.
        if let Some(sha) = file.get("sha").and_then(Value::as_str).filter(|sha| !sha.is_empty() && sha.chars().all(|character| character.is_ascii_hexdigit())) {
            let blob = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/git/blobs/{sha}"), None)?;
            content = blob
                .get("content")
                .and_then(Value::as_str)
                .map(|encoded| String::from_utf8_lossy(&base64_decode(encoded)).to_string())
                .unwrap_or_default();
        }
        if content.is_empty() {
            note = format!("\n(GitHub returned no content for this {size} byte file)");
        }
    }
    let ref_label = reference.unwrap_or("default branch");
    Ok(ToolOutput { images: Vec::new(),
        text: format!("{path} ({ref_label})\n{content}{note}"),
        structured: Some(json!({ "path": path, "ref": ref_label, "content": content })),
    })
}

/// The decoded content of a contents-API reply, when GitHub sent one.
fn file_content(file: &Value) -> Option<String> {
    file.get("content")
        .and_then(Value::as_str)
        .map(|encoded| String::from_utf8_lossy(&base64_decode(encoded)).to_string())
}

/// Whether the contents API withheld the content of a real file (it does over 1 MB).
fn needs_blob(file: &Value) -> bool {
    let empty = file_content(file).is_none_or(|content| content.is_empty());
    empty && file.get("size").and_then(Value::as_u64).unwrap_or(0) > 0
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
    Ok(ToolOutput { images: Vec::new(), text, structured: Some(json!({ "items": items, "total": total, "page": page, "limit": limit })) })
}

fn comment(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let number = number(args, "number")?;
    let body = arg(args, "body")?;
    let token = github::token()?;
    let comment = github::api(&token, "POST", &format!("/repos/{owner}/{repo}/issues/{number}/comments"), Some(json!({ "body": body })))?;
    let url = comment.get("html_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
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
        Ok(ToolOutput { images: Vec::new(), text: format!("merged #{number} ({method}): {message}"), structured: Some(json!({ "merged": true, "message": message })) })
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
    Ok(ToolOutput { images: Vec::new(),
        text: format!("closed #{number}: {url}"),
        structured: Some(json!({ "id": number, "url": url, "state": "closed" })),
    })
}

fn create_release(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let tag = arg(args, "tag")?;
    check_path("tag", tag)?;
    let mut payload = json!({ "tag_name": tag });
    for (field, argument) in [("name", "title"), ("body", "body"), ("target_commitish", "target")] {
        if let Some(value) = args.get(argument).and_then(Value::as_str) {
            if argument == "target" {
                check_path("target", value)?;
            }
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
    Ok(ToolOutput { images: Vec::new(),
        text: format!("published release {tag}: {url}"),
        structured: Some(json!({ "id": release.get("id"), "url": url, "state": if release.get("draft").and_then(Value::as_bool).unwrap_or(false) { "draft" } else { "published" } })),
    })
}

fn upload_release_asset(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let release_id = number(args, "release_id")?;
    // Only a file inside the allowed roots may leave the machine.
    let path = crate::paths::resolve(arg(args, "path")?)?;
    let path_label = path.to_string_lossy().to_string();
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| path.file_name().and_then(|name| name.to_str()).unwrap_or(&path_label));
    let token = github::token()?;
    let asset = github::upload_release_asset(&token, &owner, &repo, release_id, name, &path_label)?;
    let url = asset.get("browser_download_url").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(ToolOutput::text(format!("uploaded {name}: {url}")).with_structured(json!({ "id": asset.get("id"), "url": url, "name": name })))
}

fn set_branch_protection(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let branch = arg(args, "branch")?;
    check_path("branch", branch)?;
    let reviews = args.get("reviews").and_then(Value::as_u64).unwrap_or(1).min(10);
    let force_push = args.get("allow_force_push").and_then(Value::as_bool).unwrap_or(false);
    let token = github::token()?;
    let protection_path = format!("/repos/{owner}/{repo}/branches/{}/protection", github::encode(branch));
    // The PUT replaces the whole protection: sending null for the status checks would
    // silently remove the ones already required. Read the current settings and keep them.
    let status_checks = match github::api(&token, "GET", &protection_path, None) {
        Ok(current) => preserved_status_checks(&current),
        // 404: the branch is not protected yet, so there is nothing to preserve.
        Err(error) if error.contains("not found") => Value::Null,
        Err(error) => return Err(format!("could not read the current protection, nothing was changed: {error}")),
    };
    let payload = json!({
        "required_status_checks": status_checks,
        "enforce_admins": args.get("enforce_admins").and_then(Value::as_bool).unwrap_or(false),
        "required_pull_request_reviews": if reviews > 0 { json!({ "required_approving_review_count": reviews }) } else { Value::Null },
        "restrictions": null,
        "required_linear_history": args.get("linear_history").and_then(Value::as_bool).unwrap_or(false),
        "allow_force_pushes": force_push,
        "allow_deletions": false,
    });
    github::api(&token, "PUT", &protection_path, Some(payload))?;
    Ok(ToolOutput { images: Vec::new(),
        text: format!(
            "protected {branch}: {reviews} required review(s), force pushes {}, admins {}",
            if force_push { "allowed" } else { "blocked" },
            if args.get("enforce_admins").and_then(Value::as_bool).unwrap_or(false) { "enforced" } else { "exempt" },
        ),
        structured: Some(json!({ "branch": branch, "protected": true })),
    })
}

/// The status-check settings of a GET protection reply, in the shape the PUT accepts: the
/// reply also carries read-only keys (`url`, ...) that do not belong in a request. Nothing
/// required means `null`, exactly as before.
fn preserved_status_checks(current: &Value) -> Value {
    let Some(checks) = current.get("required_status_checks").and_then(Value::as_object) else {
        return Value::Null;
    };
    let contexts = checks.get("contexts").and_then(Value::as_array).cloned().unwrap_or_default();
    let checks_list = checks.get("checks").and_then(Value::as_array).cloned().unwrap_or_default();
    if contexts.is_empty() && checks_list.is_empty() {
        return Value::Null;
    }
    let mut kept = Map::new();
    kept.insert("strict".to_string(), checks.get("strict").cloned().unwrap_or(Value::Bool(false)));
    // `checks` is the current form; `contexts` is its deprecated twin, and GitHub refuses a
    // request that carries both, so only one is sent.
    if !checks_list.is_empty() {
        kept.insert("checks".into(), Value::Array(checks_list));
    } else {
        kept.insert("contexts".into(), Value::Array(contexts));
    }
    Value::Object(kept)
}

fn remove_branch_protection(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let branch = arg(args, "branch")?;
    check_path("branch", branch)?;
    let token = github::token()?;
    // GitHub answers 204 with no body for this one.
    github::api(&token, "DELETE", &format!("/repos/{owner}/{repo}/branches/{}/protection", github::encode(branch)), None)?;
    Ok(ToolOutput { images: Vec::new(),
        text: format!("protection removed from {branch}"),
        structured: Some(json!({ "branch": branch, "protected": false })),
    })
}

fn delete_branch(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let branch = arg(args, "branch")?;
    check_path("branch", branch)?;
    let token = github::token()?;
    github::api(&token, "DELETE", &format!("/repos/{owner}/{repo}/git/refs/heads/{}", encode_path(branch)), None)?;
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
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
        Some(owner) => {
            check_name("owner", owner)?;
            // /orgs only knows organizations: naming your own account belongs to /user.
            let login = github::whoami()?;
            create_repository_path(Some(owner), &login)
        }
        None => create_repository_path(None, ""),
    };
    let value = github::api(&token, "POST", &path, Some(payload))?;
    let facts = repository_facts(&value);
    Ok(ToolOutput { images: Vec::new(),
        text: format!("created repository {}: {}", facts["name"].as_str().unwrap_or(""), facts["url"].as_str().unwrap_or("")),
        structured: Some(facts),
    })
}

/// Where a new repository is created: the signed-in account's own `/user/repos`, or an
/// organization's `/orgs/{owner}/repos`.
fn create_repository_path(owner: Option<&str>, login: &str) -> String {
    match owner {
        Some(owner) if !owner.eq_ignore_ascii_case(login) => format!("/orgs/{owner}/repos"),
        _ => "/user/repos".to_string(),
    }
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
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
        text: format!("topics of {owner}/{repo}: {}", if names.is_empty() { "(none)".to_string() } else { names.join(", ") }),
        structured: Some(json!({ "topics": names })),
    })
}

fn delete_repository(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let token = github::token()?;
    // Needs the delete_repo scope; GitHub says so in the error when it is missing.
    github::api(&token, "DELETE", &format!("/repos/{owner}/{repo}"), None)?;
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(), text, structured: Some(json!({ "items": items, "page": page, "limit": limit })) })
}

/// Reads every page of a list endpoint, 100 per page, until a short page or the reported
/// total is reached. The page cap is a safety net against an endpoint that never shrinks.
fn all_pages(mut fetch: impl FnMut(u32) -> Result<Value, String>, key: &str) -> Result<Vec<Value>, String> {
    const PAGE_SIZE: usize = 100;
    let mut items = Vec::new();
    for page in 1..=1000u32 {
        let value = fetch(page)?;
        let batch = value.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let total = value.get("total_count").and_then(Value::as_u64);
        items.extend(batch.iter().cloned());
        if batch.len() < PAGE_SIZE || total.is_some_and(|total| items.len() as u64 >= total) {
            return Ok(items);
        }
    }
    Ok(items)
}

fn get_workflow_run(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let run_id = number(args, "run_id")?;
    let token = github::token()?;
    let run = github::api(&token, "GET", &format!("/repos/{owner}/{repo}/actions/runs/{run_id}"), None)?;
    // One page holds at most 100 jobs; a big matrix run has more.
    let raw_jobs = all_pages(
        |page| {
            github::api(
                &token,
                "GET",
                &format!("/repos/{owner}/{repo}/actions/runs/{run_id}/jobs?per_page=100&page={page}"),
                None,
            )
        },
        "jobs",
    )?;
    let jobs: Vec<Value> = raw_jobs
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
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(), text, structured: Some(json!({ "items": items, "total": total, "page": page, "limit": limit })) })
}

fn trigger_workflow(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let workflow = arg(args, "workflow")?;
    let reference = arg(args, "ref")?;
    check_path("workflow", workflow)?;
    check_path("ref", reference)?;
    let mut payload = json!({ "ref": reference });
    if let Some(inputs) = args.get("inputs").and_then(Value::as_object) {
        payload["inputs"] = json!(inputs);
    }
    let token = github::token()?;
    // The workflow must allow workflow_dispatch; GitHub refuses otherwise.
    github::api(&token, "POST", &format!("/repos/{owner}/{repo}/actions/workflows/{}/dispatches", github::encode(workflow)), Some(payload))?;
    Ok(ToolOutput { images: Vec::new(),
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
    Ok(ToolOutput { images: Vec::new(),
        text: format!("rerun requested for {run_id}{}", if failed_only { " (failed jobs only)" } else { "" }),
        structured: Some(json!({ "rerun": true, "failed_only": failed_only })),
    })
}

fn cancel_workflow_run(args: &Value) -> Result<ToolOutput, String> {
    let (owner, repo) = owner_repo(args)?;
    let run_id = number(args, "run_id")?;
    let token = github::token()?;
    github::api(&token, "POST", &format!("/repos/{owner}/{repo}/actions/runs/{run_id}/cancel"), None)?;
    Ok(ToolOutput { images: Vec::new(),
        text: format!("cancellation requested for {run_id}"),
        structured: Some(json!({ "cancelled": true })),
    })
}

/// The repository a GitHub call would touch, for the allowlist.
pub fn touched_repo(name: &str, args: &Value) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_would_change_the_url_are_refused() {
        for bad in ["", ".", "..", "-x", "--upload-pack=evil", "a/b", "a\\b", "a\nb", "a\u{0}b"] {
            assert!(check_segment("repo", bad).is_err(), "{bad:?} should be refused");
        }
        for good in ["scanner", "my.repo-2", "owner_1", "user:branch"] {
            assert!(check_segment("repo", good).is_ok(), "{good:?} should pass");
        }
    }

    #[test]
    fn paths_and_branches_are_checked_segment_by_segment() {
        for good in ["src/main.rs", "feature/x-1", "v1.0.0", "release/2026.01"] {
            assert!(check_path("path", good).is_ok(), "{good:?} should pass");
        }
        for bad in ["../x", "a/../../b", "a/./b", "/etc/passwd", "a/", "a//b", "a/-b", "a/\u{7}b"] {
            assert!(check_path("path", bad).is_err(), "{bad:?} should be refused");
        }
        // Percent, fragment, query and whitespace could reshape the URL even before encoding.
        for bad in ["a%2Fb", "a#frag", "a?query", "a b"] {
            assert!(check_path("branch", bad).is_err(), "{bad:?} should be refused");
        }
        // A file path may hold a space, because every segment is encoded before the URL.
        assert!(check_file_path("path", "docs/my file.md").is_ok());
        assert!(check_file_path("path", "../secret").is_err());
    }

    #[test]
    fn account_and_repository_names_are_strict() {
        for good in ["Terramin", "easy-mcp", "my.repo_2", "owner1"] {
            assert!(check_name("repo", good).is_ok(), "{good:?} should pass");
        }
        // "#" would end the URL at the fragment: github_delete_branch would delete the repo.
        for bad in ["important#x", "a?b", "a%b", "a b", "a/b", "a\\b", ".", "..", "", "a\u{7}b"] {
            assert!(check_name("repo", bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn the_state_filter_is_one_of_three_words() {
        assert_eq!(state_arg(&json!({})).as_deref(), Ok("open"));
        assert_eq!(state_arg(&json!({ "state": "all" })).as_deref(), Ok("all"));
        assert!(state_arg(&json!({ "state": "open&per_page=1" })).is_err());
        assert!(state_arg(&json!({ "state": "merged" })).is_err());
    }

    #[test]
    fn a_page_too_large_for_u32_is_clamped() {
        let (limit, page) = page_args(&json!({ "limit": 500, "page": u64::MAX }));
        assert_eq!(limit, 100);
        assert_eq!(page, u32::MAX);
        let (_, page) = page_args(&json!({ "page": 0 }));
        assert_eq!(page, 1);
    }

    #[test]
    fn protection_keeps_the_status_checks_it_found() {
        let current = json!({
            "required_status_checks": { "url": "https://api.github.com/...", "strict": true, "contexts": ["ci"], "checks": [{ "context": "ci", "app_id": 1 }] },
        });
        assert_eq!(
            preserved_status_checks(&current),
            json!({ "strict": true, "checks": [{ "context": "ci", "app_id": 1 }] })
        );
        // The legacy `contexts` form is kept when that is all there is.
        assert_eq!(
            preserved_status_checks(&json!({ "required_status_checks": { "strict": false, "contexts": ["ci"] } })),
            json!({ "strict": false, "contexts": ["ci"] })
        );
        assert_eq!(preserved_status_checks(&json!({ "required_status_checks": null })), Value::Null);
        assert_eq!(preserved_status_checks(&json!({})), Value::Null);
        // A strict flag with nothing required is still nothing to send.
        assert_eq!(preserved_status_checks(&json!({ "required_status_checks": { "strict": true, "contexts": [] } })), Value::Null);
    }

    #[test]
    fn creating_a_repository_in_your_own_account_uses_user_repos() {
        assert_eq!(create_repository_path(None, "octocat"), "/user/repos");
        assert_eq!(create_repository_path(Some("octocat"), "octocat"), "/user/repos");
        // GitHub logins are case-insensitive.
        assert_eq!(create_repository_path(Some("OctoCat"), "octocat"), "/user/repos");
        assert_eq!(create_repository_path(Some("my-org"), "octocat"), "/orgs/my-org/repos");
    }

    #[test]
    fn every_page_of_a_list_is_read() {
        let mut calls = 0;
        let items = all_pages(
            |page| {
                calls += 1;
                let count = match page {
                    1 | 2 => 100,
                    _ => 5,
                };
                Ok(json!({ "jobs": (0..count).map(|index| json!({ "id": index })).collect::<Vec<_>>() }))
            },
            "jobs",
        )
        .expect("all pages");
        assert_eq!(items.len(), 205);
        assert_eq!(calls, 3);

        // A reported total stops the walk without one extra empty page.
        let mut calls = 0;
        let items = all_pages(
            |_| {
                calls += 1;
                Ok(json!({ "jobs": (0..100).map(|index| json!({ "id": index })).collect::<Vec<_>>(), "total_count": 100 }))
            },
            "jobs",
        )
        .expect("one page");
        assert_eq!(items.len(), 100);
        assert_eq!(calls, 1);
    }

    #[test]
    fn large_file_content_falls_back_to_the_blob_api() {
        // The contents API leaves content empty for files over 1 MB, but keeps the size and sha.
        let file = json!({ "type": "file", "size": 2_000_000, "sha": "abc123", "content": "" });
        assert_eq!(file_content(&file).as_deref(), Some(""));
        assert!(needs_blob(&file));
        let small = json!({ "type": "file", "size": 3, "sha": "abc123", "content": "aGk=" });
        assert!(!needs_blob(&small));
        assert_eq!(file_content(&small).as_deref(), Some("hi"));
    }
}
