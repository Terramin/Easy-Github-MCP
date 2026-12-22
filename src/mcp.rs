//! The MCP layer: JSON-RPC requests answered from the tool catalog.
//!
//! Dual-era: it answers the legacy `initialize` handshake (2025-11-25 and earlier) and the
//! per-request world of 2026-07-28, where every request carries its protocol version and
//! capabilities in `_meta` and `server/discover` announces the server. Confirmations are asked
//! in the TUI, never in the client: a call that needs one registers a prompt ([`pending_consent`])
//! and waits for the user's answer ([`answer_consent`]). The transport (HTTP, hosted by the TUI)
//! lives in `http.rs`: this module only turns one request into one answer.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::audit;
use crate::config::{self, Config, Part, Tier};
use crate::providers::{self, ToolOutput};

/// The modern revision this server speaks; legacy versions are served through `initialize`.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// The spec's UnsupportedProtocolVersion (-32022): a modern error, so clients retry, not fall back.
const UNSUPPORTED_VERSION: i64 = -32022;

/// What the agent is told about this server: which part of Easy MCP it is talking to, and the
/// rules every part plays by.
fn instructions(scope: Part) -> String {
    let part = format!("This connection is the '{}' part of Easy MCP: {}.", scope.id(), scope.summary());
    format!(
        "Easy MCP gives an agent tools to work with real services and repositories. {part} \
         Read before you write: fetch a pull request before merging or closing it. The repository and folder allowlists are a hard boundary. \
         Admin actions may ask the user for confirmation in the Easy MCP TUI - never answer it yourself. \
         A tool the mode disabled can still be requested: the user decides per call. \
         The full reference is in the resources easy-mcp://docs/overview, easy-mcp://docs/tools and easy-mcp://docs/config."
    )
}

/// When the last calls happened, for the per-minute limit.
static RATE_WINDOW: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    Legacy,
    Modern,
}

/// What one request gets back: an answer, nothing (a notification), or an error whose HTTP
/// status the transport cares about (400 for a bad version or params, 404 for a bad method).
pub enum Answer {
    Ok(Value),
    Accepted,
    Rejected(u16, Value),
}

/// One MCP endpoint for a part, kept for the life of the process.
///
/// Every HTTP request of the part shares it, and it holds no per-client state: a confirmation
/// waits in the process-wide TUI queue (see [`pending_consent`]) and is bound to the one call
/// that asked it, so nothing a client sends can approve another call.
pub struct Session {
    part: Part,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Session {
    pub fn new(part: Part) -> Session {
        Session { part }
    }

    /// Answers one JSON-RPC request. A notification gets nothing back.
    pub fn request(&self, request: &Value) -> Answer {
        self.request_with(request, &config::load())
    }

    /// The testable half: the settings are handed in instead of read from disk.
    fn request_with(&self, request: &Value, config: &Config) -> Answer {
        let Some(object) = request.as_object() else {
            return Answer::Rejected(400, error(Value::Null, -32600, "Invalid Request: expected one JSON-RPC object (batches are not supported)"));
        };
        // The envelope is validated before the id decides what to do with the answer: only a
        // well-formed notification is silently accepted, an invalid one still gets its error.
        let id = object.get("id").cloned();
        if !matches!(id, None | Some(Value::String(_)) | Some(Value::Number(_))) {
            return Answer::Rejected(400, error(Value::Null, -32600, "Invalid Request: id must be a string or a number"));
        }
        let id = id.unwrap_or(Value::Null);
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Answer::Rejected(400, error(id, -32600, "Invalid Request: jsonrpc must be \"2.0\""));
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Answer::Rejected(400, error(id, -32600, "Invalid Request: method must be a string"));
        };
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        if !params.is_null() && !params.is_object() {
            return Answer::Rejected(400, error(id, -32602, "Invalid params: must be an object"));
        }
        // A notification carries no id: there is nobody to answer, so it is dropped now that
        // the envelope is known to be well formed.
        if id.is_null() {
            return Answer::Accepted;
        }
        let meta = params.get("_meta");
        // Only the reserved version key claims the modern revision: `_meta` also carries
        // progressToken and vendor fields on ordinary legacy requests. `initialize` is the
        // legacy handshake, so it never becomes modern, whatever its `_meta` says.
        let version = if method == "initialize" {
            None
        } else {
            meta.and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"))
        };
        let era = match version {
            Some(version) => match version.as_str() {
                Some(PROTOCOL_VERSION) => Era::Modern,
                Some(other) => {
                    // A modern client asked with a version we do not speak; it retries from the list.
                    return Answer::Rejected(
                        400,
                        error_with_data(id, UNSUPPORTED_VERSION, "Unsupported protocol version", json!({ "supported": [PROTOCOL_VERSION], "requested": other })),
                    );
                }
                None => {
                    return Answer::Rejected(400, error(id, -32602, "Invalid params: io.modelcontextprotocol/protocolVersion must be a string"));
                }
            },
            None => Era::Legacy,
        };
        // The modern revision requires the capabilities field, but what the client claims there
        // is presentation only: it never decides whether a call may run or be confirmed.
        if era == Era::Modern && meta.and_then(|meta| meta.get("io.modelcontextprotocol/clientCapabilities")).is_none() {
            return Answer::Rejected(400, error(id, -32602, "Invalid params: _meta needs io.modelcontextprotocol/clientCapabilities"));
        }
        let method = method.to_string();
        match method.as_str() {
            // Also answered to a legacy probe without `_meta`: a DiscoverResult is what tells
            // the client this server speaks the modern revision.
            "server/discover" => Answer::Ok(reply(id, discover_result(self.part), era)),
            "initialize" => Answer::Ok(reply(id, initialize_result(&params, self.part), Era::Legacy)),
            "ping" => Answer::Ok(reply(id, json!({}), era)),
            "tools/list" => Answer::Ok(reply(id, cacheable(json!({ "tools": tools(self.part) }), era), era)),
            "tools/call" => match call_tool(&params, self.part, config) {
                Ok(result) => Answer::Ok(reply(id, result, era)),
                // A protocol error (unknown tool), not a failed call: no result to report.
                Err((code, message)) => Answer::Ok(error(id, code, &message)),
            },
            "resources/list" => Answer::Ok(reply(id, cacheable(docs_list(self.part), era), era)),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or_default().to_string();
                match docs_read(&uri, self.part) {
                    // The content follows the resource's own mimeType: Markdown for all docs.
                    Some(text) => Answer::Ok(reply(id, cacheable(json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": text }] }), era), era)),
                    // The modern revision renamed the old resource-not-found code to -32602.
                    None if era == Era::Modern => Answer::Ok(error(id, -32602, &format!("unknown resource: {uri}"))),
                    None => Answer::Ok(error(id, -32002, &format!("unknown resource: {uri}"))),
                }
            }
            other => {
                let value = error(id, -32601, &format!("method not found: {other}"));
                // The modern transport maps an unknown method to 404; legacy JSON-RPC keeps 200.
                if era == Era::Modern {
                    Answer::Rejected(404, value)
                } else {
                    Answer::Ok(value)
                }
            }
        }
    }
}

fn server_info() -> Value {
    json!({ "name": "easy-mcp", "version": env!("CARGO_PKG_VERSION") })
}

fn reply(id: Value, mut result: Value, era: Era) -> Value {
    if era == Era::Modern {
        // Every modern result says what kind it is.
        if result.get("resultType").is_none() {
            result["resultType"] = json!("complete");
        }
        result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
    }
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn error_with_data(id: Value, code: i64, message: &str, data: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message, "data": data } })
}

fn discover_result(scope: Part) -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": [PROTOCOL_VERSION],
        "capabilities": { "tools": {}, "resources": {} },
        "_meta": { "io.modelcontextprotocol/serverInfo": server_info() },
        "instructions": instructions(scope),
        // A cacheable modern result must say how fresh it is (see the spec's Caching utility).
        "ttlMs": 0,
        "cacheScope": "private",
    })
}

/// Caching hints for the other cacheable modern results (`tools/list`, `resources/list`,
/// `resources/read`): zero freshness - the config under them changes between calls - and private
/// scope, since these stdio results belong to one user. Legacy results carry no such fields.
fn cacheable(mut result: Value, era: Era) -> Value {
    if era == Era::Modern {
        result["ttlMs"] = json!(0);
        result["cacheScope"] = json!("private");
    }
    result
}

/// The legacy revisions this server answers in the `initialize` handshake, newest first.
const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

/// Whether this server speaks `version`: the modern revision or one of the legacy ones.
pub fn is_supported_version(version: &str) -> bool {
    version == PROTOCOL_VERSION || LEGACY_VERSIONS.contains(&version)
}

fn initialize_result(params: &Value, scope: Part) -> Value {
    // If the server supports the requested version it answers with that one - the modern
    // revision included, since it is listed as supported - otherwise with the latest legacy
    // one (see the legacy lifecycle's version negotiation).
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = requested.filter(|version| is_supported_version(version)).unwrap_or(LEGACY_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {}, "resources": {} },
        "serverInfo": server_info(),
        "instructions": instructions(scope),
    })
}

/// The input schema of a tool. The media maintenance tools (`access_request`, `batch`) live in
/// their own media modules; every other tool is dispatched to its provider.
fn tool_schema(name: &str) -> Value {
    match name {
        "access_request" => crate::media::access::schema(),
        "batch" => crate::media::batch::schema(),
        other => providers::schema(other),
    }
}

fn tools(scope: Part) -> Value {
    Value::Array(
        scope
            .tools()
            .map(|tool| {
                let mut entry = json!({
                    "name": tool.name,
                    "description": tool.summary,
                    "inputSchema": tool_schema(tool.name),
                    // What a host needs to present the tool responsibly, instead of only our own mode.
                    "annotations": {
                        "readOnlyHint": tool.read_only,
                        "destructiveHint": tool.destructive,
                        "idempotentHint": tool.idempotent,
                        "openWorldHint": tool.open_world,
                    },
                });
                if let Some(output) = providers::output_schema(tool.name) {
                    entry["outputSchema"] = output;
                }
                entry
            })
            .collect(),
    )
}


fn tool_result(outcome: Result<ToolOutput, String>) -> Value {
    match outcome {
        Ok(output) => {
            let mut content = vec![json!({ "type": "text", "text": output.text })];
            // Inline pictures (media tools) travel as image content blocks, base64 as the spec asks.
            for image in &output.images {
                content.push(json!({
                    "type": "image",
                    "data": base64::engine::general_purpose::STANDARD.encode(&image.data),
                    "mimeType": image.mime,
                }));
            }
            let mut result = json!({ "content": content });
            if let Some(structured) = output.structured {
                result["structuredContent"] = structured;
            }
            result
        }
        Err(message) => json!({ "content": [{ "type": "text", "text": message }], "isError": true }),
    }
}

/// Runs one tool under the policy. `Err` is a protocol error (an unknown tool), not a failed
/// call - those come back inside the result as `isError`.
fn call_tool(params: &Value, part: Part, config: &Config) -> Result<Value, (i64, String)> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let Some(spec) = config::tool_spec(&name) else {
        return Err((-32602, format!("Unknown tool: {name}")));
    };
    // A tool of another part is not this connection's to run, even if the agent guesses its name.
    if !part.allows(&name) {
        return Err((-32602, format!("Unknown tool: {name}")));
    }
    // Before any dialog: a call that keeps asking the user must still be limited.
    if !rate_limit_ok(config.rate_limit_per_minute) {
        let reason = format!("rate limit reached ({} calls/minute) - try again shortly or raise it in the TUI", config.rate_limit_per_minute);
        audit::record_call(&name, "denied", "rate limit reached", &args, Some("policy"));
        return Ok(tool_result(Err(reason)));
    }
    let mut approved_by_request = false;
    if !config.allows(spec.name, spec.tier) {
        if !config.allow_requests {
            let reason = format!("'{name}' is disabled in the current Easy MCP mode ({}) - enable it in the TUI (`easy-mcp tui`)", config.mode);
            audit::record_call(&name, "denied", &reason, &args, Some("policy"));
            return Ok(tool_result(Err(reason)));
        }
        // The agent may ask for what the mode disabled; the user decides per call instead of
        // having to leave the conversation to flip a switch.
        match confirm(&name, &args) {
            Confirmation::Proceed => {
                approved_by_request = true;
                audit::record_call(&name, "approved", "allowed by the user for one call", &args, Some("user"));
            }
            Confirmation::Respond(value) => return Ok(value),
        }
    }
    if let Some(reason) = repo_denial(config, &name, &args) {
        audit::record_call(&name, "denied", &reason, &args, Some("policy"));
        return Ok(tool_result(Err(reason)));
    }
    // Admin tools can be made to ask the user first, in the TUI. A call the user just approved
    // on request needs no second ask.
    if spec.tier == Tier::Admin && config.confirm_admin && !approved_by_request {
        match confirm(&name, &args) {
            Confirmation::Proceed => {}
            Confirmation::Respond(value) => return Ok(value),
        }
    }
    // The media maintenance tools are not part of a provider's drawing dispatch.
    let outcome = match name.as_str() {
        "access_request" => crate::media::access::request(&args),
        "batch" => crate::media::batch::run(part, &args),
        _ => providers::execute(&name, &args),
    };
    let approval = if approved_by_request { "user" } else { "policy" };
    match &outcome {
        Ok(output) => audit::record_call(&name, "ok", output.text.lines().next().unwrap_or(""), &args, Some(approval)),
        Err(message) => audit::record_call(&name, "error", message, &args, Some(approval)),
    }
    Ok(tool_result(outcome))
}

enum Confirmation {
    Proceed,
    Respond(Value),
}

/// Asks the user in the TUI and waits for the answer. The MCP client is never asked and its
/// input can never approve anything: only [`answer_consent`] resolves the waiting prompt.
fn confirm(tool: &str, args: &Value) -> Confirmation {
    confirm_with(tool, args, CONSENT_WAIT)
}

/// The testable half: the wait is handed in so a test does not sit out two minutes.
fn confirm_with(tool: &str, args: &Value, wait: Duration) -> Confirmation {
    match ask_user(tool, args, wait) {
        Some(true) => Confirmation::Proceed,
        Some(false) => {
            let reason = "the user denied this action";
            audit::record_call(tool, "denied", reason, args, Some("user"));
            Confirmation::Respond(tool_result(Err(reason.into())))
        }
        None => {
            let reason = "no answer from the user within two minutes - the action was not run";
            audit::record_call(tool, "denied", reason, args, Some("none"));
            Confirmation::Respond(tool_result(Err(reason.into())))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Consent: a confirmation only the user's TUI can answer.
// ---------------------------------------------------------------------------------------------

/// How long a tool call waits for the user's answer in the TUI.
const CONSENT_WAIT: Duration = Duration::from_secs(120);

/// A confirmation waiting for the user: what the TUI shows and the id it answers with.
#[derive(Clone)]
pub struct ConsentPrompt {
    pub id: u64,
    pub tool: String,
    pub summary: String,
}

/// One waiting call, kept until it is answered or times out.
struct Waiting {
    prompt: ConsentPrompt,
    registered: Instant,
    /// `None` while the user has not decided yet.
    answer: Option<bool>,
}

/// Confirmations are process-wide: the TUI hosts the HTTP endpoint, so every part's requests
/// reach the same user. The TUI polls [`pending_consent`] and calls [`answer_consent`]; nothing
/// an MCP client sends can reach this queue.
static CONSENT: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());
static CONSENT_CHANGED: Condvar = Condvar::new();
static NEXT_CONSENT: AtomicU64 = AtomicU64::new(1);

/// The confirmation the TUI should show right now, if any: the oldest unanswered one.
/// Prompts whose call already gave up are withdrawn here.
pub fn pending_consent() -> Option<ConsentPrompt> {
    let mut waiting = lock(&CONSENT);
    let now = Instant::now();
    // A little past the wait: a live handler removes its own entry, so anything older was
    // abandoned (a panicked thread, say) and is dropped here instead of lingering forever.
    waiting.retain(|entry| now.duration_since(entry.registered) < CONSENT_WAIT + Duration::from_secs(5));
    waiting.iter().filter(|entry| entry.answer.is_none()).min_by_key(|entry| entry.prompt.id).map(|entry| entry.prompt.clone())
}

/// The TUI's answer to one prompt. Unknown, expired or already answered ids are ignored, so a
/// stale key press can never approve a later call.
pub fn answer_consent(id: u64, allow: bool) {
    let mut waiting = lock(&CONSENT);
    if let Some(entry) = waiting.iter_mut().find(|entry| entry.prompt.id == id && entry.answer.is_none()) {
        entry.answer = Some(allow);
        CONSENT_CHANGED.notify_all();
    }
}

/// Registers the prompt and waits for the TUI: `Some(true)` allows, `Some(false)` denies and
/// `None` means nobody answered in time. The entry is withdrawn on every exit path.
fn ask_user(tool: &str, args: &Value, wait: Duration) -> Option<bool> {
    let id = NEXT_CONSENT.fetch_add(1, Ordering::Relaxed);
    let prompt = ConsentPrompt { id, tool: tool.to_string(), summary: consent_summary(tool, args) };
    let deadline = Instant::now() + wait;
    let mut waiting = lock(&CONSENT);
    waiting.push(Waiting { prompt, registered: Instant::now(), answer: None });
    loop {
        let position = waiting.iter().position(|entry| entry.prompt.id == id)?;
        if let Some(answer) = waiting[position].answer {
            waiting.remove(position);
            return Some(answer);
        }
        let now = Instant::now();
        if now >= deadline {
            waiting.remove(position);
            return None;
        }
        let (guard, _) = CONSENT_CHANGED.wait_timeout(waiting, deadline.saturating_duration_since(now)).unwrap_or_else(|poisoned| poisoned.into_inner());
        waiting = guard;
    }
}

/// One readable line for the TUI: the tool plus the arguments that say what it would touch.
fn consent_summary(tool: &str, args: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(object) = args.as_object() {
        let scalar = |value: &Value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        };
        let owner = object.get("owner").and_then(Value::as_str);
        if let (Some(owner), Some(repo)) = (owner, object.get("repo").and_then(Value::as_str)) {
            parts.push(format!("repo={owner}/{repo}"));
        }
        for key in ["repository", "repo", "branch", "file", "path", "folder", "number", "title", "url", "query", "workflow", "tag", "name"] {
            if key == "repo" && parts.iter().any(|part| part.starts_with("repo=")) {
                continue;
            }
            let Some(value) = object.get(key) else { continue };
            if let Some(text) = scalar(value) {
                parts.push(format!("{key}={}", one_line(&text, 80)));
            }
        }
        if let Some(calls) = object.get("calls").and_then(Value::as_array) {
            parts.push(format!("calls={}", calls.len()));
        }
        // Nothing recognizable: the first few scalar fields still say what the call is about.
        if parts.is_empty() {
            for (key, value) in object.iter().take(3) {
                if let Some(text) = scalar(value) {
                    parts.push(format!("{key}={}", one_line(&text, 60)));
                }
            }
        }
    }
    let line = if parts.is_empty() { tool.to_string() } else { format!("{tool}: {}", parts.join(", ")) };
    one_line(&line, 240)
}

/// Printable text on one line, cut to `limit` chars: arguments can carry newlines and escape
/// sequences, and the TUI draws this as a single line.
fn one_line(text: &str, limit: usize) -> String {
    let mut out: String = text
        .chars()
        .take(limit)
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect();
    if text.chars().count() > limit {
        out.push('…');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The repository a call would touch, when the allowlist has to judge it.
fn repo_denial(config: &Config, name: &str, args: &Value) -> Option<String> {
    if config.allowed_repos.is_empty() {
        return None; // nothing restricted
    }
    match providers::touched_repo(name, args) {
        Some(repo) if config.repo_allowed(&repo) => None,
        Some(repo) => Some(format!("repository {repo} is not on the allowlist (easy-mcp TUI -> Repos)")),
        // A push or a creation whose target cannot be read could touch anything.
        None if matches!(name, "git_push" | "github_create_repository") => Some(format!(
            "could not tell which GitHub repository this {name} targets, and an allowlist is set - name the owner"
        )),
        None => None,
    }
}

fn rate_limit_ok(limit: u32) -> bool {
    let mut window = RATE_WINDOW.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = Instant::now();
    while window.front().is_some_and(|at| now.duration_since(*at).as_secs() >= 60) {
        window.pop_front();
    }
    if window.len() >= limit as usize {
        return false;
    }
    window.push_back(now);
    true
}




// ---------------------------------------------------------------------------------------------
// Documentation for the agent, served as MCP resources (easy-mcp://docs/...).
// ---------------------------------------------------------------------------------------------

const DOCS: &[(&str, &str, &str)] = &[
    ("easy-mcp://docs/overview", "overview", "How Easy MCP works: parts, modes, confirmation, allowlist, limits"),
    ("easy-mcp://docs/tools", "tools", "Every tool with its tier and arguments"),
    ("easy-mcp://docs/config", "config", "The settings file the TUI edits"),
];

fn docs_list(part: Part) -> Value {
    let mut resources: Vec<Value> = DOCS.iter().map(|(uri, name, description)| json!({
        "uri": uri,
        "name": name,
        "title": name,
        "description": description,
        "mimeType": "text/markdown",
    })).collect();
    resources.extend(providers::resources(part));
    json!({ "resources": resources })
}

fn docs_read(uri: &str, scope: Part) -> Option<String> {
    match uri {
        "easy-mcp://docs/overview" => Some(overview_doc(scope)),
        "easy-mcp://docs/tools" => Some(tools_doc(scope)),
        "easy-mcp://docs/config" => Some(config_doc()),
        other => providers::read_resource(other, scope),
    }
}

fn overview_doc(scope: Part) -> String {
    let served = format!("the `{}` part ({})", scope.id(), scope.summary());
    let parts = Part::ALL
        .iter()
        .map(|part| format!("- `{}` - {}", part.id(), part.summary()))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "# Easy MCP\n\n\
         An MCP server for the tools an agent needs - GitHub, git, image generation and 3D models -\n\
         with a terminal UI that decides what it may do.\n\n\
         ## Parts\n\n\
         The client connects to parts of the server, each as its own MCP entry, so one can be\n\
         disabled without the others:\n\n\
         {parts}\n\n\
         This connection serves {served}.\n\n\
         ## Modes\n\n\
         - `read-only` - only tools that read;\n\
         - `standard` (default) - read and write;\n\
         - `full` - also admin (merge, close, release, branch protection, delete branch);\n\
         - `custom` - a hand-picked tool list.\n\n\
         Every call is checked against the mode, the repository allowlist and a per-minute rate limit,\n\
         and recorded in the audit log. A tool the mode disabled can still be requested - the agent\n\
         asks, and the user allows that one call or refuses. Admin tools can be made to ask for\n\
         confirmation as well - the Easy MCP TUI asks the user, and only the user's answer counts:\n\
         never answer for them.\n\n\
         ## GitHub account\n\n\
         The token comes from `GITHUB_TOKEN` or `GH_TOKEN` when set, otherwise from the sign-in git\n\
         already keeps. `github_whoami` names the account it belongs to, and the quota shown in the TUI\n\
         is that token's core REST quota (`GET /rate_limit` itself does not spend it). A 403 can be the\n\
         rate limit, a missing token permission or an organization's SAML SSO - the error says which.\n\n\
         ## Files\n\n\
         - config: `{}`\n\
         - audit log: `{}`\n\n\
         ## More\n\n\
         Read `easy-mcp://docs/tools` for the tool reference and `easy-mcp://docs/config` for the settings.\n",
        config::config_path().display(),
        audit::audit_path().display(),
    )
}

/// Generated from the same catalog and schemas the server answers with, so it cannot drift.
fn tools_doc(scope: Part) -> String {
    let mut doc = String::from(
        "# Tools\n\nEach tool also says its tier: read tools only look, write tools change something, admin tools can destroy things and may ask for confirmation.\n",
    );
    for tool in scope.tools() {
        doc.push_str(&format!(
            "\n## `{}` ({} · {}, {})\n\n{}\n",
            tool.name,
            tool.provider().label(),
            tool.category.label(),
            tool.tier.label(),
            tool.summary,
        ));
        let schema = tool_schema(tool.name);
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (name, property) in properties {
                let description = property
                    .get("description")
                    .and_then(Value::as_str)
                    .or_else(|| property.get("type").and_then(Value::as_str))
                    .unwrap_or("");
                let mark = if required.contains(&name.as_str()) { " (required)" } else { "" };
                doc.push_str(&format!("- `{name}`{mark} - {description}\n"));
            }
        }
    }
    doc
}

fn config_doc() -> String {
    let current = config::load();
    format!(
        "# config.json\n\nEdited by the TUI (`easy-mcp tui`); the server re-reads it on every call.\n\n\
         Location: `{}`\n\n```json\n{}\n```\n\n\
         - `mode` - read-only | standard | full | custom\n\
         - `enabled` - the tool list used in custom mode\n\
         - `allowedRepos` - `owner/repo` entries the agent may touch (empty = all)\n\
         - `rateLimitPerMinute` - tool calls per minute\n\
         - `confirmAdmin` - ask the user before admin tools run\n\
         - `allowRequests` - let the agent ask for a tool its mode disabled\n\
         - `port` - the localhost port the TUI serves the MCP endpoint on (restart the TUI after changing it)\n\
         - `allowedRoots` - folders the media and git tools may touch (empty = no folder restriction except Easy MCP's state folder; the workspace is only the base for relative paths)\n\
         - `workspace` - base folder for relative media and git paths (empty = the home folder; `EASY_MCP_WORKSPACE` overrides it, and `~` means the home folder)\n",
        config::config_path().display(),
        serde_json::to_string_pretty(&current.to_json()).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;
    use serde_json::json;

    /// One modern tools/call, with `extra` merged into its params.
    fn call(name: &str, arguments: Value, extra: Value) -> Value {
        let mut params = json!({
            "name": name,
            "arguments": arguments,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": { "elicitation": {} },
            },
        });
        if let (Some(target), Some(source)) = (params.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params })
    }

    fn answer(session: &Session, config: &Config, request: &Value) -> Value {
        match session.request_with(request, config) {
            Answer::Ok(value) => value,
            Answer::Rejected(_, value) => value,
            Answer::Accepted => panic!("expected an answer"),
        }
    }

    #[test]
    fn a_part_only_runs_its_own_tools() {
        let config = Config::default();
        let draw = Session::new(Part::Draw);
        assert_eq!(answer(&draw, &config, &call("github_whoami", json!({}), json!({})))["error"]["code"], -32602);
        let github = Session::new(Part::GitHub);
        assert_eq!(answer(&github, &config, &call("no_such_tool", json!({}), json!({})))["error"]["code"], -32602);
    }

    #[test]
    fn the_discover_probe_announces_the_modern_revision() {
        // OpenCode probes every server with server/discover before choosing the protocol era;
        // the answer must be a modern DiscoverResult even when the probe carries no `_meta`.
        let session = Session::new(Part::Draw);
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {} });
        let answer = answer(&session, &Config::default(), &request);
        let result = &answer["result"];
        assert_eq!(result["resultType"], "complete");
        assert!(
            result["supportedVersions"].as_array().is_some_and(|versions| versions.iter().any(|version| version == PROTOCOL_VERSION)),
            "the modern revision is announced: {result}"
        );
        assert!(result["capabilities"].get("tools").is_some());
        assert!(result["instructions"].as_str().is_some_and(|text| !text.is_empty()));
        assert_eq!(result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "easy-mcp");
    }

    #[test]
    fn every_catalog_tool_is_listed_by_its_parts() {
        for part in Part::ALL {
            let listed = tools(part).as_array().cloned().unwrap_or_default();
            assert_eq!(listed.len(), part.tools().count(), "{part:?} lists a different count");
            for entry in listed {
                let name = entry["name"].as_str().expect("a tool name");
                assert!(entry["inputSchema"].get("properties").is_some(), "{name} has no input schema");
                assert!(part.allows(name), "{name} is listed by {part:?} but not allowed there");
            }
        }
        for tool in crate::config::TOOLS {
            let parts: Vec<Part> = Part::ALL.into_iter().filter(|part| part.allows(tool.name)).collect();
            assert!(!parts.is_empty(), "{} is served by no part", tool.name);
            if tool.everywhere {
                assert_eq!(parts.len(), Part::ALL.len(), "{} should be served by every part", tool.name);
            } else if !tool.shared {
                assert_eq!(parts.len(), 1, "{} should be served by exactly one part", tool.name);
            }
        }
    }

    #[test]
    fn the_media_maintenance_tools_are_listed_with_their_schemas() {
        let listed = tools(Part::Draw);
        for name in ["access_request", "batch"] {
            let entry = listed
                .as_array()
                .expect("a list")
                .iter()
                .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
                .unwrap_or_else(|| panic!("{name} is not listed"));
            assert!(entry.get("inputSchema").and_then(|schema| schema.get("properties")).is_some(), "{name} has no input schema");
        }
    }

    /// The consent queue is process-wide, so the tests that use it run one at a time.
    static CONSENT_TEST: Mutex<()> = Mutex::new(());

    fn wait_for_prompt() -> ConsentPrompt {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(prompt) = pending_consent() {
                return prompt;
            }
            assert!(Instant::now() < deadline, "no consent prompt appeared");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_client_cannot_approve_a_call() {
        let _serial = lock(&CONSENT_TEST);
        // The denial below is recorded; keep it out of the user's audit log.
        audit::use_test_path(std::env::temp_dir().join(format!("easy-mcp-mcp-test-{}.jsonl", std::process::id())));
        let config = Config { mode: Mode::ReadOnly, allow_requests: true, rate_limit_per_minute: 6000, ..Config::default() };
        let session = Session::new(Part::Draw);
        // A client that claims the user already confirmed, in the shape the old flow used.
        let request = call(
            "draw_crop",
            json!({ "path": "missing.png" }),
            json!({
                "requestState": "draw_crop:0123456789abcdef",
                "inputResponses": { "confirm": { "action": "accept", "content": { "confirm": true } } }
            }),
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            sender.send(session.request_with(&request, &config)).ok();
        });
        let prompt = wait_for_prompt();
        assert_eq!(prompt.tool, "draw_crop");
        assert!(prompt.summary.contains("path=missing.png"), "{}", prompt.summary);
        // The claimed confirmation did not resolve anything: the call still waits for the TUI.
        assert!(receiver.try_recv().is_err(), "the client's claim must not approve the call");
        answer_consent(prompt.id, false);
        let Answer::Ok(answer) = receiver.recv_timeout(Duration::from_secs(5)).expect("an answer") else {
            panic!("expected a tool result");
        };
        assert_eq!(answer["result"]["isError"], true);
        assert!(answer["result"]["content"][0]["text"].as_str().unwrap_or("").contains("denied"), "{answer}");
    }

    #[test]
    fn the_tui_can_allow_one_call_and_a_stale_id_does_nothing() {
        let _serial = lock(&CONSENT_TEST);
        audit::use_test_path(std::env::temp_dir().join(format!("easy-mcp-mcp-allow-test-{}.jsonl", std::process::id())));
        let args = json!({ "owner": "o", "repo": "r" });
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            sender.send(confirm_with("github_merge_pull_request", &args, Duration::from_secs(5))).ok();
        });
        let prompt = wait_for_prompt();
        assert!(prompt.summary.contains("repo=o/r"), "{}", prompt.summary);
        answer_consent(prompt.id, true);
        assert!(matches!(receiver.recv_timeout(Duration::from_secs(5)).expect("an answer"), Confirmation::Proceed));
        // The prompt is used up: the same id cannot approve another call later.
        answer_consent(prompt.id, true);
        assert!(pending_consent().is_none());
    }

    #[test]
    fn an_unanswered_confirmation_times_out() {
        let _serial = lock(&CONSENT_TEST);
        audit::use_test_path(std::env::temp_dir().join(format!("easy-mcp-mcp-timeout-test-{}.jsonl", std::process::id())));
        let outcome = confirm_with("a_tool", &json!({ "branch": "main" }), Duration::from_millis(30));
        assert!(matches!(outcome, Confirmation::Respond(value) if value["isError"] == true));
        assert!(pending_consent().is_none(), "the prompt is withdrawn on timeout");
        // An answer for a prompt that is gone is ignored, not queued for the next one.
        answer_consent(1, true);
        assert!(pending_consent().is_none());
    }

    #[test]
    fn an_invalid_notification_is_an_error_not_silence() {
        let session = Session::new(Part::GitHub);
        let invalid = json!({ "jsonrpc": "2.0" });
        match session.request_with(&invalid, &Config::default()) {
            Answer::Rejected(400, value) => assert_eq!(value["error"]["code"], -32600),
            _ => panic!("an invalid notification must be answered with Invalid Request"),
        }
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(matches!(session.request_with(&notification, &Config::default()), Answer::Accepted));
    }

    #[test]
    fn initialize_is_always_legacy() {
        let session = Session::new(Part::GitHub);
        // Even a `_meta` naming the modern revision does not turn the handshake modern.
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "_meta": { "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION },
            }
        });
        let reply = answer(&session, &Config::default(), &request);
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        // A legacy result: no modern resultType or serverInfo `_meta`.
        assert!(reply["result"].get("resultType").is_none());
        assert!(reply["result"].get("_meta").is_none());
    }

    #[test]
    fn initialize_echoes_a_supported_version() {
        let session = Session::new(Part::GitHub);
        for version in [PROTOCOL_VERSION, "2025-11-25", "2025-03-26"] {
            let request = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": version },
            });
            assert_eq!(answer(&session, &Config::default(), &request)["result"]["protocolVersion"], version);
        }
        // A version we do not speak falls back to the newest legacy one.
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "1999-01-01" },
        });
        assert_eq!(answer(&session, &Config::default(), &request)["result"]["protocolVersion"], LEGACY_VERSIONS[0]);
    }

    #[test]
    fn unrelated_meta_keys_do_not_claim_the_modern_era() {
        let session = Session::new(Part::GitHub);
        // progressToken and vendor metadata are ordinary `_meta` fields, not a version claim.
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ping",
            "params": { "_meta": { "progressToken": 7, "com.example/vendor": { "a": 1 } } }
        });
        let reply = answer(&session, &Config::default(), &request);
        assert_eq!(reply["result"], json!({}));
        assert!(reply["result"].get("resultType").is_none());
    }

    #[test]
    fn supported_versions_are_the_modern_one_and_the_legacy_ones() {
        assert!(is_supported_version(PROTOCOL_VERSION));
        for version in LEGACY_VERSIONS {
            assert!(is_supported_version(version), "{version} should be supported");
        }
        assert!(!is_supported_version("1999-01-01"));
    }

}