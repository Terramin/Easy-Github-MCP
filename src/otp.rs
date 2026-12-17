//! The two-factor code handshake between the MCP server - which GitHub asks mid-call - and the
//! TUI, where the user types the code. They are separate processes, so two small files in the
//! config folder carry the question and the answer:
//!
//! - `otp-request-<id>.json`  `{ id, at, reason }`  written by the server;
//! - `otp-answer-<id>.json`   `{ id, code }`        written by the TUI.
//!
//! The code is short-lived and the files are removed as soon as the exchange is over. The
//! `_in` functions take the folder so the handshake can be tested without touching the real one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config;

/// How long the agent's call waits for the code before giving up.
const WAIT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(300);
const REQUEST_PREFIX: &str = "otp-request-";
const ANSWER_PREFIX: &str = "otp-answer-";

#[derive(Clone)]
pub struct Request {
    pub id: String,
    pub at: String,
    pub reason: String,
}

fn request_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{REQUEST_PREFIX}{id}.json"))
}

fn answer_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{ANSWER_PREFIX}{id}.json"))
}

fn read_request(path: &Path) -> Option<Request> {
    let value: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some(Request {
        id: value.get("id")?.as_str()?.to_string(),
        at: value.get("at").and_then(Value::as_str).unwrap_or("").to_string(),
        reason: value.get("reason").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

fn pending_in(dir: &Path) -> Option<Request> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut requests: Vec<Request> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(REQUEST_PREFIX))
        .filter_map(|entry| read_request(&entry.path()))
        .collect();
    requests.sort_by(|a, b| a.at.cmp(&b.at));
    requests.into_iter().next()
}

/// What the TUI should ask for right now, if a server is waiting for a code.
pub fn pending() -> Option<Request> {
    pending_in(&config::config_dir())
}

fn answer_in(dir: &Path, id: &str, code: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = answer_path(dir, id);
    std::fs::write(&path, json!({ "id": id, "code": code.trim() }).to_string())
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// The TUI's half: hand the typed code to the waiting server.
pub fn answer(id: &str, code: &str) -> Result<(), String> {
    answer_in(&config::config_dir(), id, code)
}

fn request_code_in(dir: &Path, reason: &str) -> Result<String, String> {
    let id = format!("{}-{}", std::process::id(), chrono::Local::now().timestamp_millis());
    std::fs::create_dir_all(dir).map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let path = request_path(dir, &id);
    let question = json!({ "id": id, "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), "reason": reason });
    std::fs::write(&path, question.to_string()).map_err(|error| format!("could not write {}: {error}", path.display()))?;
    let answer = answer_path(dir, &id);
    let started = Instant::now();
    let outcome = loop {
        if started.elapsed() > WAIT {
            break Err("no one entered the one-time code in the TUI within two minutes".to_string());
        }
        std::thread::sleep(POLL);
        let Ok(text) = std::fs::read_to_string(&answer) else { continue };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
        if value.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            continue;
        }
        let code = value.get("code").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if code.is_empty() {
            break Err("the one-time code was cancelled".to_string());
        }
        break Ok(code);
    };
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&answer);
    outcome
}

/// The server's half: publish the question and wait for the TUI's answer.
pub fn request_code(reason: &str) -> Result<String, String> {
    request_code_in(&config::config_dir(), reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_handshake_works() {
        let dir = std::env::temp_dir().join(format!("github-mcp-otp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let server_dir = dir.clone();
        let waiting = std::thread::spawn(move || request_code_in(&server_dir, "test reason"));
        let request = loop {
            if let Some(request) = pending_in(&dir) {
                break request;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(request.reason.contains("test reason"));
        answer_in(&dir, &request.id, " 123456 ").expect("answer");
        assert_eq!(waiting.join().expect("server thread").expect("code"), "123456");
        assert!(pending_in(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
