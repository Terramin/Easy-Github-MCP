//! One line per agent attempt - allowed, denied or failed - kept in a JSONL file the TUI tails.

use std::io::Write;
use std::path::PathBuf;

use serde_json::Value;

use crate::config;

pub fn audit_path() -> PathBuf {
    config::config_dir().join("audit.jsonl")
}

pub fn record(tool: &str, outcome: &str, detail: &str) {
    let entry = serde_json::json!({
        "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "tool": tool,
        "outcome": outcome,
        // Long tool output is not the point of the log; the first line of it is.
        "detail": detail.chars().take(300).collect::<String>(),
    });
    let path = audit_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{entry}");
    }
}

/// Empties the audit log - the Activity tab's history. Servers keep appending afterwards.
pub fn clear() -> Result<(), String> {
    let path = audit_path();
    if path.exists() {
        std::fs::write(&path, "").map_err(|error| format!("could not clear {}: {error}", path.display()))?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct AuditEntry {
    pub at: String,
    pub tool: String,
    pub outcome: String,
    pub detail: String,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The last `limit` entries, oldest first.
pub fn tail(limit: usize) -> Vec<AuditEntry> {
    let Ok(contents) = std::fs::read_to_string(audit_path()) else { return Vec::new() };
    let lines: Vec<&str> = contents.lines().collect();
    lines[lines.len().saturating_sub(limit)..]
        .iter()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            Some(AuditEntry {
                at: text(&value, "at"),
                tool: text(&value, "tool"),
                outcome: text(&value, "outcome"),
                detail: text(&value, "detail"),
            })
        })
        .collect()
}
