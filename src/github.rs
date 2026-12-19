//! The GitHub side: the account token, REST calls with retries, and git pushes.
//!
//! The token comes from `GITHUB_TOKEN` / `GH_TOKEN` when set, otherwise from the sign-in git
//! already keeps (Git Credential Manager on Windows). It is never printed or returned to the agent.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

/// Attempts per call, counting the first one - transient 5xx and rate-limit windows are retried.
const MAX_ATTEMPTS: u32 = 3;
/// Longest a call may wait out a rate-limit window before giving up and saying when it resets.
const MAX_WAIT: Duration = Duration::from_secs(20);

/// git with its credential helper kept quiet: GCM is told never to open its own window or
/// browser. Anything interactive - a one-time code, a sign-in - belongs to the TUI, never to a
/// hidden child process of the MCP server.
fn quiet_git() -> Command {
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never");
    command
}

/// The account token, from the environment or from `git credential fill`.
pub fn token() -> Result<String, String> {
    for name in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                return Ok(value.to_string());
            }
        }
    }
    stored_sign_in()
        .map(|(_, password)| password)
        .ok_or_else(|| "no GitHub token found: set GITHUB_TOKEN or sign in once with git".to_string())
}

/// The username and secret git's credential helper holds for github.com.
pub fn stored_sign_in() -> Option<(String, String)> {
    let mut child = quiet_git()
        .args(["credential", "fill"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(b"protocol=https\nhost=github.com\n\n").ok()?;
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let username = text.lines().find_map(|line| line.strip_prefix("username=").map(str::to_string));
    let password = text.lines().find_map(|line| line.strip_prefix("password=").map(str::to_string));
    Some((username?, password?))
}

/// Teach git's credential helper a sign-in (`approve`) or forget one (`reject`). The token goes
/// into Credential Manager, never into a file we own.
pub fn credential(verb: &str, username: &str, password: Option<&str>) -> Result<(), String> {
    if verb != "approve" && verb != "reject" {
        return Err(format!("unsupported credential action {verb}"));
    }
    let mut input = format!("protocol=https\nhost=github.com\nusername={username}\n");
    if let Some(password) = password {
        input.push_str(&format!("password={password}\n"));
    }
    input.push('\n');
    let mut child = quiet_git()
        .args(["credential", verb])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("could not run git: {error}"))?;
    child
        .stdin
        .take()
        .ok_or("git has no stdin")?
        .write_all(input.as_bytes())
        .map_err(|error| format!("could not talk to git: {error}"))?;
    let status = child.wait().map_err(|error| format!("git did not finish: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git credential {verb} failed"))
    }
}

/// What went wrong with one HTTP attempt. Retryable ones carry how long to wait, when GitHub said.
enum ApiError {
    Fatal(String),
    Retry { message: String, after: Option<Duration> },
    /// GitHub wants a two-factor code before this operation may run.
    OtpRequired { message: String },
}

impl ApiError {
    fn message(self) -> String {
        match self {
            ApiError::Fatal(message) | ApiError::Retry { message, .. } | ApiError::OtpRequired { message } => message,
        }
    }
}

/// A GitHub REST call: retried on 5xx, 429 and rate-limit refusals with the documented backoff,
/// honoring `retry-after` and `x-ratelimit-remaining`/`-reset` when GitHub sends them.
pub fn api(token: &str, method: &str, path: &str, payload: Option<Value>) -> Result<Value, String> {
    with_retries(|otp| perform(token, method, &format!("https://api.github.com{path}"), payload.clone().map(Body::Json), otp))
}

/// A REST call whose answer is plain text (job logs), not JSON. The log download redirects to a
/// signed storage URL, which must not receive our Authorization header, so it is never forwarded.
pub fn api_text(token: &str, path: &str) -> Result<String, String> {
    let url = format!("https://api.github.com{path}");
    let agent = ureq::AgentBuilder::new()
        .user_agent(concat!("github-mcp/", env!("CARGO_PKG_VERSION")))
        .redirect_auth_headers(ureq::RedirectAuthHeaders::Never)
        .build();
    let outcome = agent
        .get(&url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call();
    match outcome {
        Ok(response) => response.into_string().map_err(|error| format!("GitHub reply unreadable: {error}")),
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default().replace(token, "***");
            Err(format!("GitHub API {code}: {}", body.chars().take(300).collect::<String>()))
        }
        Err(ureq::Error::Transport(error)) => Err(format!("GitHub unreachable: {error}")),
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(400 * 2u64.pow(attempt.saturating_sub(1)))
}

/// What goes into a request: a JSON document for the REST API, raw bytes for uploads.
enum Body<'a> {
    Json(Value),
    Bytes { data: &'a [u8], content_type: &'static str },
}

/// Runs one call until it succeeds, is no longer worth retrying, or asks for a wait longer than
/// MAX_WAIT - the shared retry policy of the REST calls and the uploads. A call that needs a
/// two-factor code gets one from the TUI (see otp) and is retried with it.
fn with_retries(mut call: impl FnMut(Option<&str>) -> Result<Value, ApiError>) -> Result<Value, String> {
    let mut attempt = 0;
    let mut otp: Option<String> = None;
    let mut otp_asks = 0;
    loop {
        attempt += 1;
        match call(otp.as_deref()) {
            Ok(value) => return Ok(value),
            Err(ApiError::OtpRequired { message }) => {
                otp_asks += 1;
                if otp_asks > 3 {
                    return Err(format!("{message} (the one-time code was not accepted)"));
                }
                otp = Some(crate::otp::request_code(&message)?);
            }
            Err(failure @ ApiError::Retry { after, .. }) => {
                let wait = after.unwrap_or_else(|| backoff(attempt));
                if attempt >= MAX_ATTEMPTS || wait > MAX_WAIT {
                    return Err(failure.message());
                }
                std::thread::sleep(wait);
            }
            Err(failure) => return Err(failure.message()),
        }
    }
}

/// Attach a local file to a release. Uploads go to uploads.github.com, not the API host, and carry
/// the file as the raw body.
pub fn upload_release_asset(token: &str, owner: &str, repo: &str, release_id: u64, name: &str, path: &str) -> Result<Value, String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("could not read {path}: {error}"))?;
    // The whole file is held in memory for the upload; refuse what would not fit comfortably.
    if metadata.len() > 512 * 1024 * 1024 {
        return Err(format!("{path} is {} bytes - assets over 512 MiB are not supported", metadata.len()));
    }
    let data = std::fs::read(path).map_err(|error| format!("could not read {path}: {error}"))?;
    let content_type = content_type(path);
    let url = format!(
        "https://uploads.github.com/repos/{owner}/{repo}/releases/{release_id}/assets?name={}",
        encode(name),
    );
    with_retries(|otp| perform(token, "POST", &url, Some(Body::Bytes { data: &data, content_type }), otp))
}

fn content_type(path: &str) -> &'static str {
    let extension = path.rsplit('.').next().unwrap_or("").to_lowercase();
    match extension.as_str() {
        "apk" => "application/vnd.android.package-archive",
        "zip" => "application/zip",
        "exe" => "application/vnd.microsoft.portable-executable",
        "msi" => "application/x-msi",
        "dmg" => "application/x-apple-diskimage",
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Percent-encoding for query values and path segments (RFC 3986 unreserved set kept).
pub fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn perform(token: &str, method: &str, url: &str, body: Option<Body<'_>>, otp: Option<&str>) -> Result<Value, ApiError> {
    let agent = ureq::AgentBuilder::new()
        .user_agent(concat!("github-mcp/", env!("CARGO_PKG_VERSION")))
        .build();
    let mut request = match method {
        "GET" => agent.get(url),
        "POST" => agent.post(url),
        "PATCH" => agent.patch(url),
        "PUT" => agent.put(url),
        "DELETE" => agent.delete(url),
        other => return Err(ApiError::Fatal(format!("unsupported method {other}"))),
    }
    .set("Authorization", &format!("Bearer {token}"))
    .set("Accept", "application/vnd.github+json")
    .set("X-GitHub-Api-Version", "2022-11-28");
    // A two-factor code from an earlier refusal of this same call (see with_retries).
    if let Some(code) = otp {
        request = request.set("X-GitHub-OTP", code);
    }
    let outcome = match body {
        Some(Body::Json(payload)) => request.send_json(payload),
        Some(Body::Bytes { data, content_type }) => request.set("Content-Type", content_type).send_bytes(data),
        None => request.call(),
    };
    match outcome {
        Ok(response) => response
            .into_string()
            .map_err(|error| ApiError::Fatal(format!("GitHub reply unreadable: {error}")))
            .and_then(|text| {
                if text.trim().is_empty() {
                    Ok(Value::Null)
                } else {
                    serde_json::from_str(&text).map_err(|error| ApiError::Fatal(format!("GitHub sent invalid JSON: {error}")))
                }
            }),
        Err(ureq::Error::Status(code, response)) => {
            // GitHub gates some operations behind a one-time code; the TUI asks the user for it.
            if code == 401 && response.header("x-github-otp").is_some() {
                return Err(ApiError::OtpRequired { message: format!("GitHub asks for a two-factor code to {url}") });
            }
            let after = header_wait(&response);
            let remaining = response.header("x-ratelimit-remaining").map(str::to_string);
            let reset = response.header("x-ratelimit-reset").and_then(|value| value.parse::<u64>().ok());
            let body = response.into_string().unwrap_or_default();
            // The body is the useful part of a refusal; never let a token echoed in it through.
            let body = body.replace(token, "***");
            let limited = remaining.as_deref() == Some("0") || body.to_lowercase().contains("rate limit") || body.to_lowercase().contains("abuse");
            let message = describe(code, &body, remaining.as_deref(), reset, url);
            if code >= 500 || code == 429 || (code == 403 && limited) {
                Err(ApiError::Retry { message, after })
            } else {
                Err(ApiError::Fatal(message))
            }
        }
        Err(ureq::Error::Transport(error)) => Err(ApiError::Retry { message: format!("GitHub unreachable: {error}"), after: None }),
    }
}

/// How long GitHub asked us to wait, if it said: `retry-after`, or the rate-limit reset once the
/// window is empty.
fn header_wait(response: &ureq::Response) -> Option<Duration> {
    if let Some(seconds) = response.header("retry-after").and_then(|value| value.parse::<u64>().ok()) {
        return Some(Duration::from_secs(seconds));
    }
    let remaining = response.header("x-ratelimit-remaining").and_then(|value| value.parse::<u64>().ok())?;
    let reset = response.header("x-ratelimit-reset").and_then(|value| value.parse::<u64>().ok())?;
    if remaining > 0 {
        return None;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(reset.saturating_sub(now).max(1)))
}

fn clock(epoch: u64) -> String {
    chrono::DateTime::from_timestamp(epoch as i64, 0)
        .map(|at| at.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

fn describe(code: u16, body: &str, remaining: Option<&str>, reset: Option<u64>, path: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .map(|value| {
            let mut text = value.get("message").and_then(Value::as_str).unwrap_or("").to_string();
            let errors = value
                .get("errors")
                .and_then(Value::as_array)
                .map(|errors| errors.iter().filter_map(|error| error.get("message").and_then(Value::as_str)).collect::<Vec<_>>().join("; "))
                .unwrap_or_default();
            if !errors.is_empty() {
                text = format!("{text} ({errors})");
            }
            text
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| body.chars().take(200).collect());
    match code {
        401 => "GitHub says the token is not valid (401) - sign in again in the TUI".to_string(),
        // 403 is either a permission problem or a rate limit; the headers say which.
        403 if remaining == Some("0") => format!(
            "GitHub rate limit exhausted until {}{}",
            reset.map(clock).unwrap_or_else(|| "?".into()),
            if detail.is_empty() { String::new() } else { format!(" ({detail})") },
        ),
        404 => format!("not found, or the token cannot see it: {path}"),
        _ => format!("GitHub API {code}: {detail}"),
    }
}

pub fn whoami() -> Result<String, String> {
    let token = token()?;
    let user = api(&token, "GET", "/user", None)?;
    Ok(user.get("login").and_then(Value::as_str).unwrap_or("unknown").to_string())
}

#[derive(Clone)]
pub struct RateLimit {
    pub remaining: u64,
    pub limit: u64,
    /// Local time the window resets, e.g. "21:40".
    pub reset: String,
}

/// The token's core quota. `/rate_limit` itself does not count against it.
pub fn rate_limit() -> Result<RateLimit, String> {
    let token = token()?;
    let value = api(&token, "GET", "/rate_limit", None)?;
    let core = value.get("rate").cloned().unwrap_or(Value::Null);
    Ok(RateLimit {
        remaining: core.get("remaining").and_then(Value::as_u64).unwrap_or(0),
        limit: core.get("limit").and_then(Value::as_u64).unwrap_or(0),
        reset: core.get("reset").and_then(Value::as_u64).map(clock).unwrap_or_default(),
    })
}

pub fn git_push(directory: &str, remote: Option<&str>, branch: Option<&str>, set_upstream: bool, force_with_lease: bool) -> Result<String, String> {
    let mut command = quiet_git();
    command.arg("-C").arg(directory).arg("push");
    if set_upstream {
        command.arg("-u");
    }
    // Only the guarded form of force: a lease refuses to overwrite work that arrived since our
    // last fetch, where a plain --force would silently discard it. Plain --force is never passed.
    if force_with_lease {
        command.arg("--force-with-lease");
    }
    if let Some(remote) = remote {
        command.arg(remote);
    }
    if let Some(branch) = branch {
        command.arg(branch);
    }
    let output = command.output().map_err(|error| format!("could not run git: {error}"))?;
    let text = strip_url_credentials(
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)).trim(),
    );
    if output.status.success() {
        Ok(format!("git push ok\n{text}"))
    } else {
        Err(format!("git push failed\n{text}"))
    }
}

/// Credentials embedded in a URL git echoed back (`https://user:token@host/...`) are masked.
pub fn strip_url_credentials(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (before, after) = rest.split_at(scheme_end + 3);
        result.push_str(before);
        match after.find('@') {
            Some(at) if !after[..at].contains(|c: char| c == '/' || c.is_whitespace()) => {
                result.push_str("***@");
                rest = &after[at + 1..];
            }
            _ => rest = after,
        }
    }
    result.push_str(rest);
    result
}

/// `owner/repo` of a remote, read from the repository itself - the allowlist has to cover a push,
/// not just the tools that name a repository in their arguments.
pub fn remote_repo(directory: &str, remote: &str) -> Option<String> {
    let output = quiet_git()
        .arg("-C")
        .arg(directory)
        .args(["remote", "get-url", remote])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    repo_from_url(String::from_utf8_lossy(&output.stdout).trim())
}

/// `owner/repo` out of any github.com URL - https, ssh or scp-like.
pub fn repo_from_url(url: &str) -> Option<String> {
    let rest = url.split("github.com").nth(1)?;
    let rest = rest.trim_start_matches(['/', ':']);
    let mut parts = rest.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim().trim_end_matches(".git");
    if owner.is_empty() || repo.is_empty() {
        None
    } else {
        Some(format!("{owner}/{repo}"))
    }
}
