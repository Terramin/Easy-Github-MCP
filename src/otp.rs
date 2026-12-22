//! The two-factor code handshake between the MCP server - which GitHub asks mid-call - and the
//! TUI, where the user types the code. They are separate processes, so two small files in the
//! config folder carry the question and the answer:
//!
//! - `otp-request-<id>.json`  `{ id, at, reason, expires }`  written by the server;
//! - `otp-answer-<id>.json`   `{ id, code }`                  written by the TUI.
//!
//! The code is short-lived and the files are removed as soon as the exchange is over; a request
//! past its `expires` and an answer whose request is gone are cleaned up as leftovers. The `_in`
//! functions take the folder so the handshake can be tested without touching the real one.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config;

/// How long the agent's call waits for the code before giving up.
const WAIT: Duration = Duration::from_secs(120);
/// The first poll interval; it doubles up to [`POLL_MAX`]. Most answers come quickly, so the
/// wait starts responsive and settles into a cheap poll.
const POLL_START: Duration = Duration::from_millis(50);
const POLL_MAX: Duration = Duration::from_millis(250);
const REQUEST_PREFIX: &str = "otp-request-";
const ANSWER_PREFIX: &str = "otp-answer-";

#[derive(Clone)]
pub struct Request {
    pub id: String,
    pub at: String,
    pub reason: String,
    /// Epoch millis after which no server is waiting for this answer anymore.
    pub expires: u64,
}

/// Grace for a request file written before `expires` existed: its age stands in for it.
const STALE: Duration = Duration::from_secs(WAIT.as_secs() + 60);

/// Ids name files in the config folder: only what this module generates, never a path.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn request_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{REQUEST_PREFIX}{id}.json"))
}

fn answer_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{ANSWER_PREFIX}{id}.json"))
}

fn read_request(path: &Path) -> Option<Request> {
    let value: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    // Files from before `expires` existed fall back to their own age.
    let modified = path
        .metadata()
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let id = value.get("id")?.as_str()?.to_string();
    if !valid_id(&id) {
        return None;
    }
    // The file name and the id inside must agree, or an answer would be filed under another id.
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let file_id = name.strip_prefix(REQUEST_PREFIX).and_then(|rest| rest.strip_suffix(".json")).unwrap_or_default();
    if file_id != id {
        return None;
    }
    Some(Request {
        id,
        at: value.get("at").and_then(Value::as_str).unwrap_or("").to_string(),
        reason: value.get("reason").and_then(Value::as_str).unwrap_or("").to_string(),
        expires: value.get("expires").and_then(Value::as_u64).unwrap_or(modified + STALE.as_millis() as u64),
    })
}

fn pending_in(dir: &Path) -> Option<Request> {
    let entries = std::fs::read_dir(dir).ok()?;
    let now = now_millis();
    let mut requests: Vec<Request> = Vec::new();
    let mut answers: Vec<PathBuf> = Vec::new();
    // Every request still on disk, expired or not: an answer for one of them may be in flight.
    let mut known: Vec<String> = Vec::new();
    for entry in entries.filter_map(|entry| entry.ok()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(REQUEST_PREFIX) {
            let path = entry.path();
            if let Some(request) = read_request(&path) {
                known.push(request.id.clone());
                if request.expires > now {
                    requests.push(request);
                } else {
                    // Nobody is waiting for this answer anymore: the server died or gave up.
                    // Clear it so the prompt does not hang around forever.
                    let _ = std::fs::remove_file(&path);
                }
            }
        } else if name.starts_with(ANSWER_PREFIX) {
            answers.push(entry.path());
        }
    }
    // An answer whose question is gone is a leftover too - the server was killed after the TUI
    // answered, or answered after it gave up. No server will ever read it.
    for answer in answers {
        let name = answer.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let id = name.strip_prefix(ANSWER_PREFIX).and_then(|rest| rest.strip_suffix(".json")).unwrap_or_default();
        if !known.iter().any(|known_id| known_id.as_str() == id) {
            let _ = std::fs::remove_file(&answer);
        }
    }
    requests.sort_by(|a, b| a.at.cmp(&b.at));
    requests.into_iter().next()
}

/// What the TUI should ask for right now, if a server is waiting for a code.
pub fn pending() -> Option<Request> {
    pending_in(&config::config_dir())
}

/// Opens a handshake file only its user can read: the one-time code is a credential while it
/// sits on disk. Unix gets mode 0600; Windows inherits the user's own profile ACL.
fn private_file(path: &Path, create_new: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if create_new {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn answer_in(dir: &Path, id: &str, code: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err(format!("not a one-time request id: '{id}'"));
    }
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = answer_path(dir, id);
    // create_new: a second TUI (or a second Enter) must not overwrite the answer the server
    // is about to read. An answer already on disk is that second press - nothing to do.
    let mut file = match private_file(&path, true) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(format!("could not answer {}: {error}", path.display())),
    };
    use std::io::Write;
    write!(file, "{}", json!({ "id": id, "code": code.trim() })).map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// The TUI's half: hand the typed code to the waiting server.
pub fn answer(id: &str, code: &str) -> Result<(), String> {
    answer_in(&config::config_dir(), id, code)
}

fn request_code_in(dir: &Path, reason: &str) -> Result<String, String> {
    // The endpoint answers many requests at once: the counter keeps two requests from one
    // process and one millisecond apart.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!(
        "{}-{}-{}",
        std::process::id(),
        chrono::Local::now().timestamp_millis(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    std::fs::create_dir_all(dir).map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let path = request_path(dir, &id);
    let question = json!({
        "id": id,
        "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "reason": reason,
        // No server waits longer than WAIT, so the question expires with it.
        "expires": now_millis() + WAIT.as_millis() as u64,
    });
    {
        use std::io::Write;
        let mut file = private_file(&path, false).map_err(|error| format!("could not write {}: {error}", path.display()))?;
        write!(file, "{question}").map_err(|error| format!("could not write {}: {error}", path.display()))?;
    }
    let answer = answer_path(dir, &id);
    let started = Instant::now();
    let mut poll = POLL_START;
    let outcome = loop {
        if started.elapsed() > WAIT {
            break Err("no one entered the one-time code in the TUI within two minutes".to_string());
        }
        std::thread::sleep(poll);
        poll = (poll * 2).min(POLL_MAX);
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
        let dir = std::env::temp_dir().join(format!("easy-mcp-otp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let server_dir = dir.clone();
        let waiting = std::thread::spawn(move || request_code_in(&server_dir, "test reason"));
        let deadline = Instant::now() + Duration::from_secs(10);
        let request = loop {
            if let Some(request) = pending_in(&dir) {
                break request;
            }
            assert!(deadline > Instant::now(), "the request never appeared");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(request.reason.contains("test reason"));
        answer_in(&dir, &request.id, " 123456 ").expect("answer");
        assert_eq!(waiting.join().expect("server thread").expect("code"), "123456");
        assert!(pending_in(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_answer_keeps_the_first() {
        let dir = std::env::temp_dir().join(format!("easy-mcp-otp-second-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // A second Enter must not overwrite the answer the server is about to read.
        answer_in(&dir, "1-2-3", "123456").expect("first answer");
        answer_in(&dir, "1-2-3", "654321").expect("a second answer is a no-op, not an error");
        let text = std::fs::read_to_string(dir.join("otp-answer-1-2-3.json")).expect("answer file");
        assert!(text.contains("123456") && !text.contains("654321"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn handshake_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("easy-mcp-otp-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        answer_in(&dir, "1-2-3", "123456").expect("answer");
        let mode = std::fs::metadata(dir.join("otp-answer-1-2-3.json")).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the code is a credential");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn orphaned_answers_are_cleaned_and_ids_are_checked() {
        let dir = std::env::temp_dir().join(format!("easy-mcp-otp-orphan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        // An answer without a question: nobody will ever read it.
        let orphan = dir.join("otp-answer-1-2-3.json");
        std::fs::write(&orphan, r#"{"id":"1-2-3","code":"123456"}"#).expect("orphan");
        // An id that would leave the folder is refused before a path is built.
        assert!(answer_in(&dir, "../escape", "123456").is_err());
        assert!(pending_in(&dir).is_none());
        assert!(!orphan.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

