//! The Git provider: work on a local working copy with the system git.
//!
//! GitHub's remote API is another provider; this one only runs git on this machine, so its
//! tools are the ones that make sense for a repository folder - push today, and status,
//! branches, commits and diffs as they are added. The git plumbing itself is in `crate::git`,
//! shared with the GitHub sign-in.

use serde_json::{json, Value};

use super::{arg, ToolOutput};

pub fn schema(name: &str) -> Value {
    match name {
        "git_push" => json!({
            "type": "object",
            "properties": {
                "directory": { "type": "string", "description": "Repository folder to run git in (inside the allowed roots)." },
                "remote": { "type": "string", "description": "Remote name, e.g. origin or fork. Defaults to git's own choice." },
                "branch": { "type": "string", "description": "Branch to push. Defaults to the current one." },
                "set_upstream": { "type": "boolean", "description": "Also track the pushed branch (-u)." },
                "force_with_lease": { "type": "boolean", "description": "Force push, but only over what we last fetched (--force-with-lease). Plain --force is never used." }
            },
            "required": ["directory"]
        }),
        _ => json!({ "type": "object", "properties": {} }),
    }
}

pub fn output_schema(name: &str) -> Option<Value> {
    match name {
        "git_push" => Some(json!({
            "type": "object",
            "properties": { "ok": { "type": "boolean" }, "output": { "type": "string" } },
            "required": ["ok", "output"]
        })),
        _ => None,
    }
}

/// The repository folder, resolved exactly as execution resolves it: against the workspace and
/// inside the allowed roots. The repository allowlist judges this same answer, not the raw
/// argument (which could point elsewhere through `..` or a symlink).
pub fn push_directory(args: &Value) -> Result<std::path::PathBuf, String> {
    // The same local-folder policy as the media tools: allowedRoots/workspace applies.
    crate::paths::resolve(arg(args, "directory")?)
}

pub fn execute(name: &str, args: &Value) -> Result<ToolOutput, String> {
    match name {
        "git_push" => {
            let directory = push_directory(args)?;
            let directory = directory.to_string_lossy().to_string();
            let remote = args.get("remote").and_then(Value::as_str);
            let branch = args.get("branch").and_then(Value::as_str);
            let set_upstream = args.get("set_upstream").and_then(Value::as_bool).unwrap_or(false);
            let force_with_lease = args.get("force_with_lease").and_then(Value::as_bool).unwrap_or(false);
            let output = crate::git::push(&directory, remote, branch, set_upstream, force_with_lease)?;
            Ok(ToolOutput::text(output.clone()).with_structured(json!({ "ok": true, "output": output })))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_directory_is_refused_before_resolving() {
        // The argument is checked first, so this never reaches the filesystem or the config.
        let error = push_directory(&json!({ "directory": "   " })).expect_err("empty directory");
        assert!(error.contains("directory"), "{error}");
        assert!(push_directory(&json!({})).is_err());
    }
}
