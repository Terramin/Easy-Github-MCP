//! The GitHub side: the account token, REST calls with retries, and uploads.
//!
//! The token comes from `GITHUB_TOKEN` / `GH_TOKEN` when set, otherwise from the sign-in git
//! already keeps (Git Credential Manager on Windows). It is never printed or returned to the agent.

use std::time::Duration;

use serde_json::Value;

use crate::git::{quiet_git, run_with_timeout, GIT_LOCAL_TIMEOUT};

/// Attempts per call, counting the first one - rate-limit windows (any method) and transient
/// 5xx or transport failures (idempotent methods) are retried.
const MAX_ATTEMPTS: u32 = 3;
/// Longest a call may wait out a rate-limit window before giving up and saying when it resets.
const MAX_WAIT: Duration = Duration::from_secs(20);
/// The largest reply body read into memory. ureq's own 10 MiB limit would fail mid-parse with
/// an opaque error; this one says what happened.
const MAX_BODY: u64 = 64 * 1024 * 1024;
/// A refusal body is only shown truncated anyway, so never read a huge one.
const MAX_ERROR_BODY: u64 = 64 * 1024;

/// The environment variable holding a token, if one is set: it wins over the stored sign-in,
/// which is why signing out of the TUI cannot remove it.
pub fn environment_token_name() -> Option<&'static str> {
    ["GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .find(|name| std::env::var(name).is_ok_and(|value| !value.trim().is_empty()))
}

/// The account token, from the environment or from `git credential fill`.
pub fn token() -> Result<String, String> {
    if let Some(name) = environment_token_name() {
        return Ok(std::env::var(name).unwrap_or_default().trim().to_string());
    }
    stored_sign_in()
        .map(|(_, password)| password)
        .ok_or_else(|| "no GitHub token found: set GITHUB_TOKEN or sign in once with git".to_string())
}

/// The username and secret git's credential helper holds for github.com.
pub fn stored_sign_in() -> Option<(String, String)> {
    let mut command = quiet_git();
    command.args(["credential", "fill"]);
    let output = run_with_timeout(command, Some(b"protocol=https\nhost=github.com\n\n"), GIT_LOCAL_TIMEOUT).ok()?;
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
    let mut command = quiet_git();
    command.args(["credential", verb]);
    let output = run_with_timeout(command, Some(input.as_bytes()), GIT_LOCAL_TIMEOUT)?;
    if output.status.success() {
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

/// A GitHub REST call: retried on rate-limit refusals (429, or a 403 with the window empty) with
/// the documented backoff, honoring `retry-after` and `x-ratelimit-remaining`/`-reset` when
/// GitHub sends them. A 5xx or a transport error is retried only for an idempotent method.
pub fn api(token: &str, method: &str, path: &str, payload: Option<Value>) -> Result<Value, String> {
    with_retries(|otp| {
        perform(token, method, &format!("https://api.github.com{path}"), payload.clone().map(Body::Json), otp).and_then(parse_json)
    })
}

/// A REST call whose answer is plain text (job logs), not JSON. It follows the same retry policy
/// as [`api`]. The log download redirects to a signed storage URL on another host, and the
/// Authorization header is only kept for same-host redirects (see [`perform`]).
pub fn api_text(token: &str, path: &str) -> Result<String, String> {
    let url = format!("https://api.github.com{path}");
    with_retries(|otp| perform(token, "GET", &url, None, otp))
}

/// A JSON reply, or `Null` for an empty one (204 and the like).
fn parse_json(text: String) -> Result<Value, ApiError> {
    if text.trim().is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_str(&text).map_err(|error| ApiError::Fatal(format!("GitHub sent invalid JSON: {error}")))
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
/// MAX_WAIT - the shared retry policy of the REST calls, text downloads and uploads. A call that
/// needs a two-factor code gets one from the TUI (see otp) and is retried with it.
fn with_retries<T>(mut call: impl FnMut(Option<&str>) -> Result<T, ApiError>) -> Result<T, String> {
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
    with_retries(|otp| {
        perform(token, "POST", &url, Some(Body::Bytes { data: &data, content_type }), otp).and_then(parse_json)
    })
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

/// Reads a reply body up to `limit` bytes - and no further, so a runaway reply cannot fill
/// memory. Going over is an explicit error, not a truncated document.
fn read_capped(response: ureq::Response, limit: u64) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("GitHub reply unreadable: {error}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("GitHub sent a reply larger than the {limit} byte limit"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The first `limit` bytes of a refusal body, lossily decoded: GitHub puts its message at the
/// start, so an oversized body is truncated rather than thrown away.
fn read_capped_lossy(response: ureq::Response, limit: u64) -> String {
    use std::io::Read;
    let mut bytes = Vec::new();
    let _ = response.into_reader().take(limit).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The token only ever goes to the host that was asked for it: ureq's default is to drop the
/// Authorization header on any redirect, and `SameHost` keeps it only where it belongs. The
/// job-log download redirects to signed storage on another host, so it never sees the token;
/// an ordinary API redirect within api.github.com may keep it.
fn perform(
    token: &str,
    method: &str,
    url: &str,
    body: Option<Body<'_>>,
    otp: Option<&str>,
) -> Result<String, ApiError> {
    let agent = ureq::AgentBuilder::new()
        .user_agent(concat!("easy-mcp/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(120))
        .timeout_write(Duration::from_secs(120))
        .redirect_auth_headers(ureq::RedirectAuthHeaders::SameHost)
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
    // Repeating these changes nothing; POST and PATCH may already have run when the reply was
    // lost, so a failure there is reported instead of retried.
    let idempotent = matches!(method, "GET" | "PUT" | "DELETE");
    match outcome {
        Ok(response) => read_capped(response, MAX_BODY).map_err(ApiError::Fatal),
        Err(ureq::Error::Status(code, response)) => {
            // GitHub gates some operations behind a one-time code; the TUI asks the user for it.
            if code == 401 && response.header("x-github-otp").is_some() {
                return Err(ApiError::OtpRequired { message: format!("GitHub asks for a two-factor code to {url}") });
            }
            let after = header_wait(&response);
            let remaining = response.header("x-ratelimit-remaining").map(str::to_string);
            let reset = response.header("x-ratelimit-reset").and_then(|value| value.parse::<u64>().ok());
            // What the account behind the token would have to change: SAML SSO or permissions.
            let sso = response.header("x-github-sso").map(str::to_string);
            let permissions = response.header("x-accepted-github-permissions").map(str::to_string);
            let body = read_capped_lossy(response, MAX_ERROR_BODY);
            // The body is the useful part of a refusal; never let a token echoed in it through.
            let body = body.replace(token, "***");
            let limited = remaining.as_deref() == Some("0") || body.to_lowercase().contains("rate limit") || body.to_lowercase().contains("abuse");
            let message = match account_hint(code, sso.as_deref(), permissions.as_deref()) {
                Some(hint) => format!("{}\n{hint}", describe(code, &body, remaining.as_deref(), reset, url)),
                None => describe(code, &body, remaining.as_deref(), reset, url),
            };
            // A rate-limit refusal did not run the call, so any method may retry it; a 5xx may
            // have, so only an idempotent one is retried.
            if code == 429 || (code == 403 && limited) || (code >= 500 && idempotent) {
                Err(ApiError::Retry { message, after })
            } else {
                Err(ApiError::Fatal(message))
            }
        }
        Err(ureq::Error::Transport(error)) => {
            let message = format!("GitHub unreachable: {error}");
            if idempotent {
                Err(ApiError::Retry { message, after: None })
            } else {
                Err(ApiError::Fatal(message))
            }
        }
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
        401 => match environment_token_name() {
            Some(name) => format!("GitHub says the token is not valid (401) - it comes from {name}; replace it there"),
            None => "GitHub says the token is not valid (401) - sign in again in the TUI".to_string(),
        },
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

/// What the token's owner can do about a refusal - the account-level hints GitHub sends:
/// `X-GitHub-SSO` (the organization wants SAML SSO) and `X-Accepted-GitHub-Permissions`.
fn account_hint(code: u16, sso: Option<&str>, permissions: Option<&str>) -> Option<String> {
    if code != 403 && code != 404 {
        return None;
    }
    let mut hints: Vec<String> = Vec::new();
    if let Some(sso) = sso {
        if let Some(url) = sso.split("url=").nth(1) {
            hints.push(format!("the organization requires SAML SSO - authorize the token at {url} (the link lasts an hour)"));
        } else if sso.starts_with("partial-results") {
            hints.push(format!("some organizations require SAML SSO, so results are partial - authorize the token ({sso})"));
        } else {
            hints.push(format!("the organization may require SAML SSO - authorize the token ({sso})"));
        }
    }
    if let Some(permissions) = permissions {
        hints.push(format!("the token needs: {permissions}"));
    }
    if hints.is_empty() {
        None
    } else {
        Some(hints.join("\n"))
    }
}

/// The account the token belongs to. `login` is required in both /user responses, so its
/// absence is a failure worth telling, not an "unknown".
pub fn whoami() -> Result<String, String> {
    let token = token()?;
    let user = api(&token, "GET", "/user", None)?;
    user.get("login")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "GitHub did not say which account the token belongs to".to_string())
}

#[derive(Clone)]
pub struct RateLimit {
    pub remaining: u64,
    pub limit: u64,
    /// Local time the window resets, e.g. "21:40".
    pub reset: String,
}

/// The token's core quota. `/rate_limit` itself does not count against it. The documented
/// place is `resources.core`; the top-level `rate` object is being retired.
pub fn rate_limit() -> Result<RateLimit, String> {
    let token = token()?;
    let value = api(&token, "GET", "/rate_limit", None)?;
    let core = value.pointer("/resources/core").cloned().unwrap_or(Value::Null);
    Ok(RateLimit {
        remaining: core.get("remaining").and_then(Value::as_u64).unwrap_or(0),
        limit: core.get("limit").and_then(Value::as_u64).unwrap_or(0),
        reset: core.get("reset").and_then(Value::as_u64).map(clock).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_hints_come_from_the_headers() {
        let sso = "required; url=https://github.com/orgs/example/sso?authorization_request=abc";
        let hint = account_hint(403, Some(sso), Some("contents=read")).expect("a hint");
        assert!(hint.contains("SAML SSO"));
        assert!(hint.contains("authorization_request=abc"));
        assert!(hint.contains("contents=read"));

        let partial = account_hint(403, Some("partial-results; organizations=1,2"), None).expect("a hint");
        assert!(partial.contains("partial"));
        assert!(partial.contains("organizations=1,2"));

        assert!(account_hint(403, None, None).is_none());
        // Only the account-level refusals get these hints.
        assert!(account_hint(401, Some(sso), Some("contents=read")).is_none());
    }
}
