//! Connecting this server to OpenCode: the `mcp.servers.github` entry of its global config.
//!
//! The CLI (`opencode mcp add ... --global`) is preferred when it is installed - it knows the
//! current schema and leaves unrelated config untouched. Without it the JSON file is edited
//! directly, which only works while it is plain JSON (no comments) and keeps a backup.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

pub const SERVER_NAME: &str = "github";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connected,
    Disabled,
    Absent,
    /// Configured, but pointing at another build.
    Elsewhere(String),
    /// Could not tell - the config has comments or is not readable.
    Unknown(String),
}

/// `%USERPROFILE%\.config\opencode` on Windows, `~/.config/opencode` elsewhere.
fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".config")))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("opencode"))
}

fn config_file() -> Option<PathBuf> {
    let dir = config_dir()?;
    for name in ["opencode.json", "opencode.jsonc"] {
        let path = dir.join(name);
        if path.exists() {
            return Some(path);
        }
    }
    Some(dir.join("opencode.json"))
}

fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.trim_end_matches('/').to_string();
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    }
}

pub fn status(exe: &Path) -> Connection {
    let Some(path) = config_file() else { return Connection::Unknown("no home folder".into()) };
    match std::fs::read_to_string(&path) {
        Err(_) => Connection::Absent,
        Ok(text) => status_from(&text, exe),
    }
}

fn status_from(text: &str, exe: &Path) -> Connection {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Connection::Unknown("config has comments or is not valid JSON".into());
    };
    let Some(entry) = value.pointer("/mcp/servers/github") else { return Connection::Absent };
    if entry.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
        return Connection::Disabled;
    }
    let command = entry.get("command").and_then(Value::as_array).cloned().unwrap_or_default();
    let program = command.first().and_then(Value::as_str).unwrap_or("");
    if !program.is_empty() && normalize(program) != normalize(&exe.to_string_lossy()) {
        return Connection::Elsewhere(program.to_string());
    }
    // Without `serve` the entry would open the TUI instead of speaking MCP.
    if command.get(1).and_then(Value::as_str) != Some("serve") {
        return Connection::Elsewhere("registered without `serve` - press c to update".into());
    }
    Connection::Connected
}

pub fn connect(exe: &Path) -> Result<String, String> {
    // `opencode mcp add` is the right tool for a fresh entry; an existing one is updated in
    // place, since `add` would refuse a name it already has.
    if matches!(status(exe), Connection::Absent) {
        if let Some(result) = cli_connect(exe) {
            return result;
        }
    }
    edit_config(|servers| {
        servers.insert(SERVER_NAME.to_string(), json!({ "type": "local", "command": [exe.to_string_lossy(), "serve"] }));
    })?;
    Ok(format!("registered in {}", config_file().map(|path| path.display().to_string()).unwrap_or_default()))
}

pub fn disconnect() -> Result<String, String> {
    let removed = edit_config(|servers| servers.remove(SERVER_NAME).is_some())?;
    if removed {
        Ok("removed from OpenCode's config".into())
    } else {
        Ok("was not registered".into())
    }
}

/// `opencode mcp add github --global -- <exe>`; `None` when there is no opencode on the machine.
fn cli_connect(exe: &Path) -> Option<Result<String, String>> {
    let mut command = if cfg!(windows) {
        // A globally installed CLI is an `opencode.cmd` shim, which only cmd can run.
        let mut command = Command::new("cmd.exe");
        command.args(["/C", "opencode", "mcp", "add", SERVER_NAME, "--global", "--"]);
        command
    } else {
        let mut command = Command::new("opencode");
        command.args(["mcp", "add", SERVER_NAME, "--global", "--"]);
        command
    };
    command.arg(exe);
    // `serve`: the MCP server is no longer what no argument starts.
    command.arg("serve");
    let output = command.output().ok()?;
    // "command not found" from the shell wrapper (9009 on cmd, 127 on sh) means there is no CLI
    // to use - the caller then edits the config file itself.
    if matches!(output.status.code(), Some(9009) | Some(127)) {
        return None;
    }
    Some(if output.status.success() {
        Ok("registered through `opencode mcp add`".into())
    } else {
        Err(format!(
            "opencode mcp add failed: {}{}",
            String::from_utf8_lossy(&output.stderr).trim(),
            String::from_utf8_lossy(&output.stdout).trim(),
        ))
    })
}

/// Edits `mcp.servers` of the global config, keeping every other key. Returns what `edit` said
/// about the map (e.g. whether it actually removed something).
fn edit_config<T>(edit: impl FnOnce(&mut Map<String, Value>) -> T) -> Result<T, String> {
    let path = config_file().ok_or("no home folder to find OpenCode's config in")?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let (value, edited) = merged(&text, edit).map_err(|error| format!("{}: {error}", path.display()))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    if path.exists() {
        let backup = path.with_file_name(format!("{}.bak", path.file_name().unwrap_or_default().to_string_lossy()));
        std::fs::copy(&path, &backup).map_err(|error| format!("could not back up {}: {error}", path.display()))?;
    }
    let text = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?;
    std::fs::write(&path, text + "\n").map_err(|error| format!("could not write {}: {error}", path.display()))?;
    Ok(edited)
}

/// The pure half of [`edit_config`]: parse, edit `mcp.servers`, hand back the whole document.
fn merged<T>(text: &str, edit: impl FnOnce(&mut Map<String, Value>) -> T) -> Result<(Value, T), String> {
    let source = if text.trim().is_empty() { "{}" } else { text };
    let mut value: Value = serde_json::from_str(source).map_err(|_| "not plain JSON (comments?) - use the opencode CLI or edit it by hand".to_string())?;
    let root = value.as_object_mut().ok_or("the config is not a JSON object")?;
    let mcp = root.entry("mcp").or_insert_with(|| json!({}));
    let mcp = mcp.as_object_mut().ok_or("`mcp` in the config is not an object")?;
    let servers = mcp.entry("servers").or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().ok_or("`mcp.servers` in the config is not an object")?;
    let edited = edit(servers);
    Ok((value, edited))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "C:/tools/github-mcp.exe";

    fn exe() -> &'static Path {
        Path::new(EXE)
    }

    #[test]
    fn status_reads_the_v2_entry() {
        assert_eq!(status_from("{}", exe()), Connection::Absent);
        let connected = r#"{"mcp":{"servers":{"github":{"type":"local","command":["C:\\tools\\github-mcp.exe","serve"]}}}}"#;
        assert_eq!(status_from(connected, exe()), Connection::Connected);
        // An entry without `serve` would open the TUI, not speak MCP.
        let stale = r#"{"mcp":{"servers":{"github":{"type":"local","command":["C:/tools/github-mcp.exe"]}}}}"#;
        assert!(matches!(status_from(stale, exe()), Connection::Elsewhere(_)));
        let disabled = r#"{"mcp":{"servers":{"github":{"type":"local","command":["C:/tools/github-mcp.exe","serve"],"disabled":true}}}}"#;
        assert_eq!(status_from(disabled, exe()), Connection::Disabled);
        let elsewhere = r#"{"mcp":{"servers":{"github":{"type":"local","command":["D:/other/github-mcp.exe","serve"]}}}}"#;
        assert!(matches!(status_from(elsewhere, exe()), Connection::Elsewhere(_)));
        assert!(matches!(status_from("// a comment\n{}", exe()), Connection::Unknown(_)));
    }

    #[test]
    fn connecting_keeps_unrelated_config() {
        let text = r#"{"$schema":"https://opencode.ai/config.json","model":"x","mcp":{"servers":{"other":{"type":"remote","url":"https://example.com/mcp"}}}}"#;
        let (value, _) = merged(text, |servers| {
            servers.insert(SERVER_NAME.to_string(), json!({ "type": "local", "command": [EXE, "serve"] }));
        })
        .expect("merge");
        assert_eq!(value["model"], "x");
        assert_eq!(value["mcp"]["servers"]["other"]["type"], "remote");
        assert_eq!(value["mcp"]["servers"]["github"]["command"][0], EXE);
        assert_eq!(value["mcp"]["servers"]["github"]["command"][1], "serve");
    }

    #[test]
    fn disconnecting_removes_only_our_entry() {
        let text = r#"{"mcp":{"servers":{"github":{"type":"local","command":["C:/tools/github-mcp.exe"]},"other":{"type":"remote","url":"https://example.com/mcp"}}}}"#;
        let (value, removed) = merged(text, |servers| servers.remove(SERVER_NAME).is_some()).expect("merge");
        assert!(removed);
        assert!(value["mcp"]["servers"]["github"].is_null());
        assert_eq!(value["mcp"]["servers"]["other"]["type"], "remote");
    }
}
