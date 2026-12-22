//! One line per agent attempt - allowed, denied or failed - kept in a JSONL file the TUI tails.
//!
//! A line never carries raw tool output or whole arguments: control characters are stripped,
//! detail is cut short, and only a few named arguments are kept, with anything that looks like
//! a credential redacted. The file is capped: past [`MAX_BYTES`] it is rotated to `<name>.1`.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::config;

/// The broker serves every client on its own thread; one line must not interleave with another.
static APPEND: Mutex<()> = Mutex::new(());

/// A log past this size is rotated before the next line: activity history is for recent work,
/// and an agent running for weeks must not grow it without bound.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// How much of one detail line is kept.
const DETAIL_LIMIT: usize = 300;
/// How much of the argument summary is kept.
const ARG_LIMIT: usize = 200;

pub fn audit_path() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = test_path() {
        return path;
    }
    config::config_dir().join("audit.jsonl")
}

/// Tests must not append to the user's real audit log; they point it at a scratch file.
#[cfg(test)]
static TEST_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
fn test_path() -> Option<PathBuf> {
    TEST_PATH.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

#[cfg(test)]
pub fn use_test_path(path: PathBuf) {
    *TEST_PATH.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
}

/// One line of printable text: a newline or an escape sequence from tool output becomes a
/// space, and the text is cut to `limit` chars.
fn clean(text: &str, limit: usize) -> String {
    let out: String = text
        .chars()
        .take(limit)
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect();
    out.trim().to_string()
}

/// The arguments worth keeping: enough to say which repository, branch or file a call was
/// about, without recording whole file contents or prompts.
const ARG_KEYS: &[&str] = &[
    "owner", "repo", "repository", "branch", "file", "path", "folder", "url", "number", "title", "name", "query", "workflow", "tag",
    "release", "calls",
];

/// Whether an argument value must not reach the log.
fn sensitive(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["token", "secret", "password", "key", "authorization", "credential", "code"].iter().any(|word| key.contains(word))
}

/// A short, redacted summary of a call's arguments.
pub fn argument_subset(args: &Value) -> String {
    let Some(object) = args.as_object() else { return String::new() };
    // The named arguments first, then any credential-like field the call carries: it is
    // recorded as redacted rather than silently left out.
    let mut keys: Vec<&str> = ARG_KEYS.to_vec();
    for key in object.keys() {
        if sensitive(key) && !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for key in keys {
        let Some(value) = object.get(key) else { continue };
        let text = if sensitive(key) {
            "[redacted]".to_string()
        } else {
            match value {
                Value::String(text) => clean(text, 60),
                Value::Number(number) => number.to_string(),
                Value::Bool(flag) => flag.to_string(),
                Value::Array(items) => format!("[{} items]", items.len()),
                Value::Object(_) => "[object]".to_string(),
                Value::Null => continue,
            }
        };
        if !text.is_empty() {
            parts.push(format!("{key}={text}"));
        }
        if parts.len() >= 8 {
            break;
        }
    }
    clean(&parts.join(", "), ARG_LIMIT)
}

/// Records one event that has no arguments to summarize.
#[allow(dead_code)]
pub fn record(tool: &str, outcome: &str, detail: &str) {
    record_to(&audit_path(), tool, outcome, detail, None, None);
}

/// Records one tool call with its redacted arguments and where the approval came from
/// (`user`, `policy`, `batch`, ...).
pub fn record_call(tool: &str, outcome: &str, detail: &str, args: &Value, approval: Option<&str>) {
    record_to(&audit_path(), tool, outcome, detail, Some(args), approval);
}

fn record_to(path: &Path, tool: &str, outcome: &str, detail: &str, args: Option<&Value>, approval: Option<&str>) {
    let mut entry = json!({
        "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "tool": clean(tool, 80),
        "outcome": clean(outcome, 40),
        // Long tool output is not the point of the log; the first part of it is.
        "detail": clean(detail, DETAIL_LIMIT),
    });
    if let Some(args) = args {
        entry["args"] = json!(argument_subset(args));
    }
    if let Some(approval) = approval {
        entry["approval"] = json!(clean(approval, 40));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // One write of the whole line: an append-mode handle places it at the end, so the TUI
    // appending from another process cannot interleave with it. The mutex orders this
    // process's own threads; the OS append is what orders the processes.
    let line = format!("{entry}\n");
    let _guard = APPEND.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    rotate_if_needed(path);
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Keeps the log bounded by moving a full one aside; the next line starts a fresh file. A
/// failure (another process holding the file open) leaves the append working, just uncapped.
fn rotate_if_needed(path: &Path) {
    let Ok(metadata) = std::fs::metadata(path) else { return };
    if metadata.len() < MAX_BYTES {
        return;
    }
    let rotated = path.with_extension("jsonl.1");
    let _ = std::fs::remove_file(&rotated);
    let _ = std::fs::rename(path, rotated);
}

/// Empties the audit log - the Activity tab's history. Servers keep appending afterwards.
///
/// The mutex serializes this process's own threads only; another Easy MCP process appends
/// without sharing it. Truncating is still what races safely with an append: the OS places an
/// appended line at the end, so the file never holds a half line. A line appended in the instant
/// between may be cleared with the rest - which is what clearing means.
pub fn clear() -> Result<(), String> {
    let path = audit_path();
    let _guard = APPEND.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if path.exists() {
        std::fs::write(&path, "").map_err(|error| format!("could not clear {}: {error}", path.display()))?;
    }
    // The rotated history is part of what the Activity tab shows; clear it too.
    let _ = std::fs::remove_file(path.with_extension("jsonl.1"));
    Ok(())
}

#[derive(Clone, PartialEq)]
pub struct AuditEntry {
    pub at: String,
    pub tool: String,
    pub outcome: String,
    pub detail: String,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn parse_entry(line: &str) -> Option<AuditEntry> {
    let value: Value = serde_json::from_str(line).ok()?;
    Some(AuditEntry {
        at: text(&value, "at"),
        tool: text(&value, "tool"),
        outcome: text(&value, "outcome"),
        detail: text(&value, "detail"),
    })
}

/// The last `limit` entries, oldest first. Only the end of the file is read: the log grows
/// without bound, while the Activity tab wants the recent part.
pub fn tail(limit: usize) -> Vec<AuditEntry> {
    tail_from(&audit_path(), limit)
}

/// The testable half: the file is handed in instead of read from the config folder.
fn tail_from(path: &Path, limit: usize) -> Vec<AuditEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(mut file) = std::fs::File::open(path) else { return Vec::new() };
    let Ok(length) = file.metadata().map(|metadata| metadata.len()) else { return Vec::new() };
    // Room for a generous line per entry; doubled until enough entries were found.
    let mut chunk = (limit as u64).saturating_mul(512).max(64 * 1024).min(length.max(1));
    loop {
        let start = length.saturating_sub(chunk);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return Vec::new();
        }
        // At most the chunk: the file may grow while it is being read (a busy agent appends),
        // and reading to EOF would then pull in more than the window this pass planned for.
        let mut bytes = Vec::new();
        if std::io::Read::take(&mut file, chunk).read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text.lines().collect();
        // The chunk may start in the middle of a line; that fragment is not an entry.
        if start > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        let entries: Vec<AuditEntry> = lines
            .iter()
            .rev()
            .filter_map(|line| parse_entry(line))
            .take(limit)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if entries.len() >= limit || start == 0 {
            return entries;
        }
        chunk = chunk.saturating_mul(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("easy-mcp-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        dir
    }

    #[test]
    fn a_record_is_one_clean_redacted_line() {
        let dir = scratch("clean");
        let path = dir.join("audit.jsonl");
        record_to(
            &path,
            "github_merge_pull_request",
            "ok",
            "merged\n\u{1b}[31mred",
            Some(&json!({ "owner": "o", "repo": "r", "token": "super-secret", "body": "not kept" })),
            Some("user"),
        );
        let text = std::fs::read_to_string(&path).expect("log");
        assert_eq!(text.lines().count(), 1, "one entry is one line");
        let entry: Value = serde_json::from_str(text.trim()).expect("json");
        let detail = entry["detail"].as_str().expect("detail");
        assert!(!detail.contains('\n') && !detail.contains('\u{1b}'), "{detail:?}");
        let args = entry["args"].as_str().expect("args");
        assert!(args.contains("owner=o") && args.contains("repo=r"), "{args}");
        assert!(args.contains("token=[redacted]"), "{args}");
        assert!(!args.contains("super-secret") && !args.contains("not kept"), "{args}");
        assert_eq!(entry["approval"], "user");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_log_rotates_instead_of_growing() {
        let dir = scratch("rotate");
        let path = dir.join("audit.jsonl");
        std::fs::write(&path, vec![b'x'; MAX_BYTES as usize]).expect("a full log");
        record_to(&path, "a_tool", "ok", "after rotation", None, None);
        assert!(path.with_extension("jsonl.1").exists(), "the full log was moved aside");
        let text = std::fs::read_to_string(&path).expect("new log");
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("after rotation"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_returns_the_last_entries_oldest_first() {
        let dir = scratch("tail");
        let path = dir.join("audit.jsonl");
        for index in 0..5 {
            record_to(&path, "a_tool", "ok", &format!("entry {index}"), None, None);
        }
        let entries = tail_from(&path, 2);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].detail.contains("entry 3"), "{:?}", entries[0].detail);
        assert!(entries[1].detail.contains("entry 4"), "{:?}", entries[1].detail);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
