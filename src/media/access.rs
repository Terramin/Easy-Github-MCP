//! Folder access requests: the agent asks, the user allows one folder for a while.
//!
//! The MCP server and the TUI are separate processes, so - like the one-time code handshake in
//! `otp` - two small files in the config folder carry the question and the answer:
//!
//! - `access-request-<id>.json`  `{ id, folder, reason, at, expires }`  written by the server;
//! - `access-answer-<id>.json`   `{ id, granted, minutes }`            written by the TUI.
//!
//! A granted folder is recorded in `access-grants.json` in the state folder, and `paths` treats
//! every unexpired grant as an additional allowed root. The folder is canonicalized before it
//! is written, so the prompt shows - and the grant covers - the real target of a junction or
//! symlink; entries that are relative, empty or inside Easy MCP's state folders are ignored.
//! Expired grants are dropped (and the file rewritten under a lock) the next time it is read,
//! so a grant never outlives its minutes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config;
use crate::providers::ToolOutput;

/// How long the agent's call waits for the user's answer.
const WAIT: Duration = Duration::from_secs(120);
/// The wait between checks of the answer file: short at first, backing off to the cap.
const POLL_START: Duration = Duration::from_millis(50);
const POLL_MAX: Duration = Duration::from_millis(250);
const REQUEST_PREFIX: &str = "access-request-";
const ANSWER_PREFIX: &str = "access-answer-";
#[cfg_attr(test, allow(dead_code))] // tests always hand in an explicit grant file
const GRANTS_FILE: &str = "access-grants.json";

/// How long a grant lasts unless the user says otherwise in the TUI.
pub const DEFAULT_MINUTES: u64 = 10;
/// The longest grant the user can pick - a day.
pub const MAX_MINUTES: u64 = 1440;

/// The schema of the `access_request` tool.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "folder": {
                "type": "string",
                "description": "The folder to allow, absolute or relative to the workspace. It is resolved to its real folder (links and `..` included) - no allowlist check - because the user decides; the prompt shows the real target.",
            },
            "reason": { "type": "string", "description": "Why the folder is needed; shown in the TUI prompt." },
        },
        "required": ["folder"],
    })
}

#[derive(Clone)]
pub struct Request {
    pub id: String,
    pub folder: String,
    pub reason: String,
    pub at: String,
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
        folder: value.get("folder").and_then(Value::as_str).unwrap_or("").to_string(),
        reason: value.get("reason").and_then(Value::as_str).unwrap_or("").to_string(),
        at: value.get("at").and_then(Value::as_str).unwrap_or("").to_string(),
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

/// What the TUI should ask for right now, if a server is waiting for an answer.
pub fn pending() -> Option<Request> {
    pending_in(&config::config_dir())
}

/// Opens a handshake file only its user can read: a folder grant is a permission while it sits
/// on disk. Unix gets mode 0600; Windows inherits the user's own profile ACL.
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

fn answer_in(dir: &Path, id: &str, granted: bool, minutes: u64) -> Result<(), String> {
    if !valid_id(id) {
        return Err(format!("not an access request id: '{id}'"));
    }
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = answer_path(dir, id);
    // create_new: a second TUI (or a second key press) must not overwrite the answer the
    // server is about to read. An answer already on disk is that second press - nothing to do.
    let mut file = match private_file(&path, true) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(format!("could not answer {}: {error}", path.display())),
    };
    use std::io::Write;
    let minutes = minutes.clamp(1, MAX_MINUTES);
    write!(file, "{}", json!({ "id": id, "granted": granted, "minutes": minutes }))
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;
    file.sync_all().map_err(|error| format!("could not flush {}: {error}", path.display()))
}

/// The TUI's half: allow (with a duration) or deny the waiting request.
pub fn answer(id: &str, granted: bool, minutes: u64) -> Result<(), String> {
    answer_in(&config::config_dir(), id, granted, minutes)
}

/// The folder a request names, resolved the way a later tool path would be: against the
/// workspace, with `~` expanded and `.`/`..` folded away. No allowlist check - asking is how a
/// caller gets past it - but an ambiguous drive-relative path is refused, since a grant for it
/// could mean different folders depending on the drive's own working directory, and the
/// longest existing prefix is resolved by the filesystem so a junction is shown (and granted)
/// as the real folder it points at.
fn resolve_folder(config: &config::Config, input: &str) -> Result<PathBuf, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("path is empty".into());
    }
    let expanded = crate::paths::expand_home(text);
    let base = crate::paths::workspace_root(config);
    let joined = if expanded.is_absolute() { expanded } else { base.join(expanded) };
    if crate::paths::is_drive_relative(&joined) {
        return Err(format!("'{}' is drive-relative - use a full path like C:\\folder", joined.display()));
    }
    crate::paths::real(&crate::paths::normalize(&joined))
}

/// A folder that may be shown to the user and written into the grant file: absolute, non-empty,
/// really this folder (junctions and `..` resolved), and never inside Easy MCP's state folders.
fn grantable_folder(folder: &Path) -> Result<PathBuf, String> {
    if folder.as_os_str().is_empty() {
        return Err("the folder to allow is empty".into());
    }
    if !folder.is_absolute() {
        return Err(format!("'{}' is not an absolute folder", folder.display()));
    }
    if crate::paths::is_drive_relative(folder) {
        return Err(format!("'{}' is drive-relative - use a full path like C:\\folder", folder.display()));
    }
    let real = crate::paths::real(folder)?;
    if crate::paths::is_state_path(&real) {
        return Err(format!("'{}' is Easy MCP's own state folder - it cannot be granted", real.display()));
    }
    Ok(real)
}

/// The server's half of the handshake for an already resolved folder: publish the question,
/// wait for the answer, and record the grant. Returns how many minutes were granted. The folder
/// is canonicalized first, so the prompt the user approves and the grant that is written name
/// the same real target.
fn ask(dir: &Path, grants: &Path, folder: &Path, reason: &str) -> Result<u64, String> {
    let folder = grantable_folder(folder)?;
    // The endpoint answers many requests at once: the counter keeps two requests from one
    // process and one millisecond apart.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = format!("{}-{}-{}", std::process::id(), chrono::Local::now().timestamp_millis(), NEXT.fetch_add(1, Ordering::Relaxed));
    std::fs::create_dir_all(dir).map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let path = request_path(dir, &id);
    let question = json!({
        "id": id,
        "folder": folder.display().to_string(),
        "reason": reason,
        "at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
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
            break Err("no one answered the folder access request in the TUI within two minutes".to_string());
        }
        std::thread::sleep(poll);
        poll = (poll * 2).min(POLL_MAX);
        let Ok(text) = std::fs::read_to_string(&answer) else { continue };
        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
        if value.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            continue;
        }
        let granted = value.get("granted").and_then(Value::as_bool).unwrap_or(false);
        let minutes = value.get("minutes").and_then(Value::as_u64).unwrap_or(DEFAULT_MINUTES).clamp(1, MAX_MINUTES);
        if !granted {
            break Err(format!("the user denied access to {}", folder.display()));
        }
        break Ok(minutes);
    };
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&answer);
    let minutes = outcome?;
    record_grant_to(grants, &folder, minutes)?;
    Ok(minutes)
}

/// The `access_request` tool: ask the user to allow one folder for a while.
pub fn request(args: &Value) -> Result<ToolOutput, String> {
    let config = config::load();
    let folder = resolve_folder(&config, args.get("folder").and_then(Value::as_str).unwrap_or_default())?;
    // Already inside a root (or a live grant): nothing to ask the user.
    if crate::paths::is_allowed(&folder) {
        return Ok(ToolOutput::text(format!("{} is already inside an allowed folder - no request needed", folder.display()))
            .with_structured(json!({ "folder": folder.display().to_string(), "granted": true, "already": true })));
    }
    let reason = args.get("reason").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let minutes = ask(&config::config_dir(), &grants_path(), &folder, &reason)?;
    Ok(ToolOutput::text(format!(
        "Access to {} granted for {minutes} minutes. It counts as an allowed root until the grant expires.",
        folder.display()
    ))
    .with_structured(json!({
        "folder": folder.display().to_string(),
        "minutes": minutes,
        "expires": now_millis() + minutes * 60_000,
    })))
}

// ---------------------------------------------------------------------------------------------
// Grants: the folders that stay allowed until their minutes run out.
// ---------------------------------------------------------------------------------------------

/// One entry of `access-grants.json`.
#[derive(Clone)]
struct Grant {
    folder: String,
    minutes: u64,
    expires: u64,
}

/// Serializes this process's readers and writers of the grant file.
static GRANTS_LOCK: Mutex<()> = Mutex::new(());

fn lock_grants() -> std::sync::MutexGuard<'static, ()> {
    GRANTS_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
static TEST_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
#[cfg(test)]
static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Held by a test that points the grant file at a scratch path; clears it again on drop.
#[cfg(test)]
pub struct TestPathGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for TestPathGuard {
    fn drop(&mut self) {
        *TEST_PATH.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

/// Tests must not touch the user's real grant file; point it at a scratch file. The returned
/// guard keeps the override (and every test using it) locked until the test ends.
#[cfg(test)]
pub fn use_test_path(path: PathBuf) -> TestPathGuard {
    let lock = TEST_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *TEST_PATH.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
    TestPathGuard { _lock: lock }
}

#[cfg(test)]
fn grants_path() -> PathBuf {
    if let Some(path) = TEST_PATH.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone() {
        return path;
    }
    // No override: still never the user's real state folder from a test.
    std::env::temp_dir().join(format!("easy-mcp-access-default-{}.json", std::process::id()))
}

#[cfg(not(test))]
fn grants_path() -> PathBuf {
    config::config_dir().join(GRANTS_FILE)
}

/// The grant entries as written: absolute, real folders only, never the state folder. A
/// relative, empty or state-folder entry is dropped instead of becoming a root.
fn read_grants(path: &Path) -> Vec<Grant> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    // The file is `{ "grants": [...] }`; a bare array is read too, so an older file still works.
    let entries = value.get("grants").and_then(Value::as_array).or_else(|| value.as_array());
    entries
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let folder = entry.get("folder").and_then(Value::as_str)?;
                    let folder = grantable_folder(Path::new(folder)).ok()?;
                    Some(Grant {
                        folder: folder.display().to_string(),
                        minutes: entry.get("minutes").and_then(Value::as_u64).unwrap_or(DEFAULT_MINUTES),
                        expires: entry.get("expires").and_then(Value::as_u64).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The sibling lock file, held until the returned file is dropped: grants are read, merged
/// and renamed under it, so two processes (or two TUI windows) cannot lose each other's grant.
fn lock_grants_file(path: &Path) -> Result<std::fs::File, String> {
    let lock = path.with_extension("lock");
    if let Some(parent) = lock.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock)
        .map_err(|error| format!("could not open {}: {error}", lock.display()))?;
    file.lock().map_err(|error| format!("could not lock {}: {error}", lock.display()))?;
    Ok(file)
}

/// Written whole or not at all: a reader must never see a truncated grant file (that would
/// silently drop every grant). The text is flushed to disk before the rename, and the
/// temporary name carries the process id.
fn write_grants(path: &Path, grants: &[Grant]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let entries: Vec<Value> = grants
        .iter()
        .map(|grant| json!({ "folder": grant.folder, "minutes": grant.minutes, "expires": grant.expires }))
        .collect();
    let text = json!({ "grants": entries }).to_string();
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = std::fs::File::create(&temporary).map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
    file.write_all(text.as_bytes()).map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
    file.sync_all().map_err(|error| format!("could not flush {}: {error}", temporary.display()))?;
    drop(file);
    std::fs::rename(&temporary, path).map_err(|error| format!("could not replace {}: {error}", path.display()))
}

fn record_grant_to(path: &Path, folder: &Path, minutes: u64) -> Result<(), String> {
    let folder = grantable_folder(folder)?;
    let minutes = minutes.clamp(1, MAX_MINUTES);
    let _guard = lock_grants();
    let _lock = lock_grants_file(path)?;
    let now = now_millis();
    let mut grants = read_grants(path);
    grants.retain(|grant| {
        if grant.expires <= now {
            return false;
        }
        // Asking again for the same folder replaces the old grant instead of piling up.
        let recorded = Path::new(&grant.folder);
        !(crate::paths::is_within(recorded, &folder) && crate::paths::is_within(&folder, recorded))
    });
    grants.push(Grant { folder: folder.display().to_string(), minutes, expires: now + minutes * 60_000 });
    write_grants(path, &grants)
}

/// Record one granted folder - the request flow does this; tests call it directly.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn record_grant(folder: &Path, minutes: u64) -> Result<(), String> {
    record_grant_to(&grants_path(), folder, minutes)
}

fn active_grants_in(path: &Path) -> Vec<PathBuf> {
    let _guard = lock_grants();
    let Ok(_lock) = lock_grants_file(path) else { return Vec::new() };
    let grants = read_grants(path);
    let now = now_millis();
    let active: Vec<Grant> = grants.iter().filter(|grant| grant.expires > now).cloned().collect();
    if active.len() != grants.len() {
        // Rewrite so the file does not grow with grants that are already over - under the
        // same lock, so a grant another process just recorded is not dropped.
        let _ = write_grants(path, &active);
    }
    active.into_iter().map(|grant| PathBuf::from(grant.folder)).collect()
}

/// The folders a grant still allows; expired entries are dropped on the way.
pub fn active_grants() -> Vec<PathBuf> {
    active_grants_in(&grants_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("easy-mcp-access-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_access_handshake_grants_a_folder() {
        let dir = scratch("grant");
        std::fs::create_dir_all(&dir).expect("test folder");
        let _state_override = config::use_test_config_base(dir.clone());
        let folder = dir.join("allowed");
        std::fs::create_dir_all(&folder).expect("test folder");
        let state = dir.join("state");
        let grants = dir.join("grants.json");
        let (thread_state, thread_grants, thread_folder) = (state.clone(), grants.clone(), folder.clone());
        let waiting = std::thread::spawn(move || ask(&thread_state, &thread_grants, &thread_folder, "test reason"));
        let deadline = Instant::now() + Duration::from_secs(10);
        let request = loop {
            if let Some(request) = pending_in(&state) {
                break request;
            }
            assert!(deadline > Instant::now(), "the request never appeared");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(request.reason.contains("test reason"));
        assert_eq!(Path::new(&request.folder), crate::paths::real(&folder).expect("real folder"), "the prompt shows the real target");
        answer_in(&state, &request.id, true, 5).expect("answer");
        assert_eq!(waiting.join().expect("server thread").expect("granted"), 5);
        // Grants are stored as real paths (Windows may spell the temp folder differently).
        let real_folder = crate::paths::real(&folder).expect("real folder");
        assert!(active_grants_in(&grants).iter().any(|path| path == &real_folder), "{:?}", active_grants_in(&grants));
        assert!(pending_in(&state).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_denied_request_grants_nothing() {
        let dir = scratch("deny");
        std::fs::create_dir_all(&dir).expect("test folder");
        let _state_override = config::use_test_config_base(dir.clone());
        let folder = dir.join("denied");
        std::fs::create_dir_all(&folder).expect("test folder");
        let state = dir.join("state");
        let grants = dir.join("grants.json");
        let (thread_state, thread_grants, thread_folder) = (state.clone(), grants.clone(), folder.clone());
        let waiting = std::thread::spawn(move || ask(&thread_state, &thread_grants, &thread_folder, ""));
        let deadline = Instant::now() + Duration::from_secs(10);
        let request = loop {
            if let Some(request) = pending_in(&state) {
                break request;
            }
            assert!(deadline > Instant::now(), "the request never appeared");
            std::thread::sleep(Duration::from_millis(50));
        };
        answer_in(&state, &request.id, false, 0).expect("answer");
        let error = waiting.join().expect("server thread").expect_err("denied");
        assert!(error.contains("denied"), "{error}");
        assert!(active_grants_in(&grants).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_grants_are_dropped_and_rewritten() {
        let dir = scratch("expired");
        std::fs::create_dir_all(&dir).expect("test folder");
        let _state_override = config::use_test_config_base(dir.clone());
        let path = dir.join("grants.json");
        let old = dir.join("old");
        std::fs::write(
            &path,
            json!({ "grants": [{ "folder": old.display().to_string(), "minutes": 1, "expires": 1 }] }).to_string(),
        )
        .expect("write");
        assert!(active_grants_in(&path).is_empty());
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read back")).expect("json");
        assert_eq!(value["grants"].as_array().map(Vec::len), Some(0), "the expired entry is gone from the file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_resolves_against_the_workspace() {
        let dir = scratch("resolve");
        std::fs::create_dir_all(&dir).expect("test folder");
        let _state = config::use_test_config_base(dir.clone());
        let base = dir.join("workspace");
        std::fs::create_dir_all(&base).expect("test folder");
        let config = config::Config { workspace: Some(base.display().to_string()), ..config::Config::default() };
        assert_eq!(resolve_folder(&config, " art ").expect("resolve"), crate::paths::real(&base.join("art")).expect("real"));
        // `..` is folded by the filesystem answer, not kept as text.
        assert_eq!(resolve_folder(&config, "art/../art").expect("resolve"), crate::paths::real(&base.join("art")).expect("real"));
        if let Some(home) = crate::paths::home_dir() {
            assert_eq!(resolve_folder(&config, "~/art").expect("resolve"), home.join("art"));
        }
        assert!(resolve_folder(&config, "   ").is_err());
        #[cfg(windows)]
        assert!(resolve_folder(&config, "C:folder").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grants_must_be_absolute_real_and_outside_the_state_folder() {
        let dir = scratch("validate");
        let allowed = dir.join("allowed");
        std::fs::create_dir_all(&allowed).expect("test folder");
        let _state = config::use_test_config_base(dir.clone());
        assert!(grantable_folder(&allowed).is_ok());
        assert!(grantable_folder(Path::new("relative/folder")).is_err());
        assert!(grantable_folder(Path::new("")).is_err());
        let state = config::config_dir();
        let error = grantable_folder(&state).expect_err("state cannot be granted");
        assert!(error.contains("state folder"), "{error}");
        // A file that lists bad entries only keeps the good ones.
        let path = dir.join("grants.json");
        std::fs::write(
            &path,
            json!({ "grants": [
                { "folder": "relative/folder", "minutes": 5, "expires": u64::MAX },
                { "folder": "", "minutes": 5, "expires": u64::MAX },
                { "folder": state.display().to_string(), "minutes": 5, "expires": u64::MAX },
                { "folder": allowed.display().to_string(), "minutes": 5, "expires": u64::MAX }
            ] })
            .to_string(),
        )
        .expect("write");
        let active = active_grants_in(&path);
        assert_eq!(active.len(), 1, "{active:?}");
        assert_eq!(active[0], crate::paths::real(&allowed).expect("real"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
