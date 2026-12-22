//! The MCP endpoint the TUI hosts: a plain HTTP server on localhost, one path per part.
//!
//! It replaces the per-connection stdio processes an MCP client would otherwise spawn: the
//! agent talks to the TUI directly over the Streamable HTTP transport (JSON answers, no SSE),
//! so there is exactly one Easy MCP process - the TUI - and no `serve` processes pile up.
//! One server per user: a second TUI fails to bind the port and simply uses the first one's,
//! which reads the same config file.
//!
//! The endpoint is loopback-only and unauthenticated, so it is also guarded like one: a
//! browser Origin that is not ours is refused, the Host must be a loopback name (DNS
//! rebinding), the body must be JSON (no simple cross-site POST), and requests are bounded
//! in size and number.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::config::{self, Part};
use crate::mcp::{is_supported_version, Answer, Session, PROTOCOL_VERSION};

/// Requests are tool arguments at most; more is not a conversation. Kept modest because every
/// connection may hold one, and the body is read incrementally into a buffer this small.
const MAX_BODY: usize = 2 * 1024 * 1024;
/// Longest request or header line accepted - a conversation has no business with more.
const MAX_LINE: usize = 16 * 1024;
/// Most header fields accepted per request.
const MAX_HEADERS: usize = 64;
/// Most requests handled at once. Loopback has no real crowd, but a runaway client must not
/// spawn threads - or hold memory - without end.
const MAX_CONNECTIONS: usize = 16;
/// The whole request (request line, headers and body) must arrive within this. Without it a
/// client trickling one byte now and then would hold a worker thread forever.
const REQUEST_DEADLINE: Duration = Duration::from_secs(30);

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// What the endpoint is doing, for the TUI to show (empty until the first try).
static STATE: Mutex<String> = Mutex::new(String::new());

pub fn state() -> String {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

fn set_state(text: String) {
    *STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = text;
}

/// Starts the endpoint unless another TUI already serves the port. Never blocks the caller.
pub fn host() {
    thread::spawn(|| {
        let port = config::load().port;
        loop {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => {
                    set_state(format!("serving on http://127.0.0.1:{port}"));
                    serve(listener);
                }
                // Another TUI (or an unrelated app) has the port; retry until it frees up.
                Err(_) => set_state(format!("http://127.0.0.1:{port} is served by another Easy MCP TUI or app")),
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

/// Accepts connections forever, each on its own thread (bounded by [`MAX_CONNECTIONS`]).
fn serve(listener: TcpListener) {
    let endpoints: Arc<Vec<(Part, Session)>> = Arc::new(Part::ALL.into_iter().map(|part| (part, Session::new(part))).collect());
    loop {
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            // A persistent error (out of descriptors) must not turn into a busy loop.
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
            let _ = respond(&mut stream, "503 Service Unavailable", &[], "");
            continue;
        }
        let endpoints = Arc::clone(&endpoints);
        let spawned = thread::Builder::new().spawn(move || {
            let _guard = Active;
            let _ = handle(stream, &endpoints);
        });
        if spawned.is_err() {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Keeps the connection count honest however the request thread ends.
struct Active;

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One HTTP request: POST <part path> carries one JSON-RPC request, everything else is refused.
///
/// The request must arrive within [`REQUEST_DEADLINE`] and the body within [`MAX_BODY`], read
/// in small pieces, so a slow or oversized client cannot pin a thread or the memory behind it.
fn handle(mut stream: TcpStream, endpoints: &[(Part, Session)]) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let deadline = Deadline::after(REQUEST_DEADLINE);
    let mut reader = BufReader::new(stream.try_clone()?);

    let request_line = match read_line(&mut reader, &deadline) {
        Ok(line) => line,
        Err(ReadError::Timeout) => return respond(&mut stream, "408 Request Timeout", &[], ""),
        Err(_) => return respond(&mut stream, "414 URI Too Long", &[], ""),
    };
    if request_line.is_empty() {
        return Ok(());
    }
    let mut words = request_line.split_whitespace();
    let method = words.next().unwrap_or_default().to_string();
    let path = words.next().unwrap_or_default().split('?').next().unwrap_or_default().to_string();

    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let line = match read_line(&mut reader, &deadline) {
            Ok(line) => line,
            Err(ReadError::Timeout) => return respond(&mut stream, "408 Request Timeout", &[], ""),
            Err(_) => return respond(&mut stream, "431 Request Header Fields Too Large", &[], ""),
        };
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return respond(&mut stream, "431 Request Header Fields Too Large", &[], "");
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let header = |name: &str| headers.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str());
    let port = stream.local_addr().map(|address| address.port()).unwrap_or_default();

    // DNS rebinding: the Host must name this loopback endpoint, whatever the socket says.
    match header("host") {
        Some(host) if loopback_authority(host, port) => {}
        Some(_) => return respond(&mut stream, "403 Forbidden", &[], ""),
        None => return respond(&mut stream, "400 Bad Request", &[], ""),
    }
    // Cross-site browsers: an Origin is only fine when it is this same loopback endpoint.
    if let Some(origin) = header("origin") {
        if !origin_allowed(origin, port) {
            return respond(&mut stream, "403 Forbidden", &[], "");
        }
    }

    let Some(endpoint) = endpoints.iter().find(|(part, _)| path.strip_prefix('/') == Some(part.id())) else {
        return respond(&mut stream, "404 Not Found", &[], "");
    };
    if method != "POST" {
        // No SSE stream and nothing to delete: the part is stateless beyond this process.
        return respond(&mut stream, "405 Method Not Allowed", &["Allow: POST"], "");
    }

    // Request framing: chunked or a length, never both (that is request smuggling), never a
    // duplicate length.
    let lengths: Vec<&str> = headers.iter().filter(|(field, _)| field == "content-length").map(|(_, value)| value.as_str()).collect();
    if lengths.len() > 1 {
        return respond(&mut stream, "400 Bad Request", &[], "");
    }
    let chunked = header("transfer-encoding").map(|value| value.to_ascii_lowercase()).unwrap_or_default();
    if !chunked.is_empty() && !lengths.is_empty() {
        return respond(&mut stream, "400 Bad Request", &[], "");
    }
    if !chunked.is_empty() && !chunked.ends_with("chunked") {
        return respond(&mut stream, "501 Not Implemented", &[], "");
    }
    let content_length = match lengths.first() {
        Some(text) => match text.parse::<usize>() {
            Ok(length) => length,
            Err(_) => return respond(&mut stream, "400 Bad Request", &[], ""),
        },
        None => 0,
    };
    // A client may wait for this before sending the body.
    let expects_continue = header("expect").is_some_and(|expect| expect.eq_ignore_ascii_case("100-continue"));
    if content_length > MAX_BODY {
        // Read and drop what the client is already sending, so it can finish and read this
        // answer instead of seeing a reset connection. With Expect: 100-continue it has not sent.
        if !expects_continue {
            drain(&mut reader, content_length.min(MAX_DRAIN));
        }
        return respond(&mut stream, "413 Payload Too Large", &[], "");
    }
    if expects_continue {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        stream.flush()?;
    }
    let body = if chunked.ends_with("chunked") {
        match read_chunked(&mut reader, &deadline) {
            Ok(body) => body,
            Err(BodyError::TooLarge) => {
                drain(&mut reader, MAX_DRAIN);
                return respond(&mut stream, "413 Payload Too Large", &[], "");
            }
            Err(BodyError::Timeout) => return respond(&mut stream, "408 Request Timeout", &[], ""),
            // A read error or bad framing is the client's fault: answer it instead of closing.
            Err(BodyError::Malformed) => return respond(&mut stream, "400 Bad Request", &[], ""),
        }
    } else {
        match read_body(&mut reader, content_length, &deadline) {
            Ok(body) => body,
            Err(BodyError::Timeout) => return respond(&mut stream, "408 Request Timeout", &[], ""),
            Err(_) => return respond(&mut stream, "400 Bad Request", &[], ""),
        }
    };
    if !body.is_empty() {
        let content_type = header("content-type").unwrap_or("");
        if !content_type.to_ascii_lowercase().starts_with("application/json") {
            // Also what makes a browser preflight a cross-site POST, which we never allow.
            return respond(&mut stream, "415 Unsupported Media Type", &[], "");
        }
    }
    if let Some(accept) = header("accept") {
        let accept = accept.to_ascii_lowercase();
        if !accept.contains("application/json") && !accept.contains("*/*") && !accept.contains("application/*") {
            return respond(&mut stream, "406 Not Acceptable", &[], "");
        }
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            let error = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } });
            return respond_json(&mut stream, "400 Bad Request", &error);
        }
    };
    // The transport's standard headers, when present, must agree with the body.
    if let Some(reason) = header_mismatch(&headers, &request) {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let error = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32020, "message": format!("Header mismatch: {reason}") } });
        return respond_json(&mut stream, "400 Bad Request", &error);
    }
    match endpoint.1.request(&request) {
        Answer::Ok(answer) => {
            // The legacy handshake is where a session id is assigned. This endpoint keeps no
            // per-client state, so the id only satisfies clients that expect one; it is not a
            // bearer token and nothing can be hijacked with it.
            if request.get("method").and_then(Value::as_str) == Some("initialize") {
                let session = session_id();
                return respond(
                    &mut stream,
                    "200 OK",
                    &["Content-Type: application/json", &format!("Mcp-Session-Id: {session}")],
                    &answer.to_string(),
                );
            }
            respond_json(&mut stream, "200 OK", &answer)
        }
        // A notification: accepted, nothing to say back.
        Answer::Accepted => respond(&mut stream, "202 Accepted", &[], ""),
        Answer::Rejected(status, answer) => {
            let status = match status {
                400 => "400 Bad Request",
                404 => "404 Not Found",
                _ => "200 OK",
            };
            respond_json(&mut stream, status, &answer)
        }
    }
}

/// Assigns the session id the legacy handshake returns. Unique per answer, from the process
/// id, the clock and a counter - enough to tell clients apart, not a secret.
fn session_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_millis()).unwrap_or(0);
    format!("easy-mcp-{}-{millis}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The one deadline of a request: after it, nothing more is read for it.
struct Deadline {
    at: Instant,
}

impl Deadline {
    fn after(limit: Duration) -> Deadline {
        Deadline { at: Instant::now() + limit }
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.at
    }
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
}

/// Why a line could not be read: the deadline passed, the line is too long, or the socket
/// failed.
#[derive(Debug)]
enum ReadError {
    Timeout,
    TooLong,
    Io,
}

/// One line, capped so a header without an end cannot eat memory, and bounded by the request
/// deadline so a client sending a byte at a time cannot keep it waiting.
fn read_line(reader: &mut impl BufRead, deadline: &Deadline) -> Result<String, ReadError> {
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        // Per byte, so a client trickling one byte at a time cannot stretch a line past the
        // request deadline; the socket timeout covers one that goes silent entirely.
        if deadline.expired() {
            return Err(ReadError::Timeout);
        }
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if is_timeout(&error) => return Err(ReadError::Timeout),
            Err(_) => return Err(ReadError::Io),
        }
        if byte[0] == b'\n' {
            break;
        }
        if bytes.len() >= MAX_LINE {
            return Err(ReadError::TooLong);
        }
        bytes.push(byte[0]);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

/// Why a body could not be read: bad framing (400), more than [`MAX_BODY`] (413) or the
/// request deadline (408).
enum BodyError {
    Malformed,
    TooLarge,
    Timeout,
}

/// Reads exactly `length` bytes in small pieces: the buffer starts small and grows with what
/// actually arrived, so a declared length is never trusted with an allocation.
fn read_body(reader: &mut BufReader<TcpStream>, length: usize, deadline: &Deadline) -> Result<Vec<u8>, BodyError> {
    let mut body = Vec::with_capacity(length.min(64 * 1024));
    let mut buffer = [0u8; 16 * 1024];
    let mut left = length;
    while left > 0 {
        if deadline.expired() {
            return Err(BodyError::Timeout);
        }
        let want = buffer.len().min(left);
        match reader.read(&mut buffer[..want]) {
            Ok(0) => return Err(BodyError::Malformed),
            Ok(read) => {
                body.extend_from_slice(&buffer[..read]);
                left -= read;
            }
            Err(error) if is_timeout(&error) => return Err(BodyError::Timeout),
            Err(_) => return Err(BodyError::Malformed),
        }
    }
    Ok(body)
}

/// Bytes read and dropped before an early error answer: enough for a client to finish a body it
/// already started sending, so it can read the answer instead of seeing a reset connection.
const MAX_DRAIN: usize = 2 * MAX_BODY;

/// Reads and drops at most `limit` bytes, waiting only briefly for a client that stopped.
fn drain(reader: &mut BufReader<TcpStream>, limit: usize) {
    let _ = reader.get_ref().set_read_timeout(Some(Duration::from_millis(200)));
    let mut left = limit;
    let mut buffer = [0u8; 16 * 1024];
    while left > 0 {
        let want = buffer.len().min(left);
        match reader.read(&mut buffer[..want]) {
            Ok(0) | Err(_) => break,
            Ok(read) => left -= read,
        }
    }
}

fn read_chunked(reader: &mut impl BufRead, deadline: &Deadline) -> Result<Vec<u8>, BodyError> {
    let line_error = |error: ReadError| match error {
        ReadError::Timeout => BodyError::Timeout,
        _ => BodyError::Malformed,
    };
    let mut body = Vec::new();
    loop {
        let line = read_line(reader, deadline).map_err(line_error)?;
        let size = usize::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16)
            .map_err(|_| BodyError::Malformed)?;
        if size == 0 {
            // The trailer section ends with an empty line.
            while !read_line(reader, deadline).map_err(line_error)?.is_empty() {}
            return Ok(body);
        }
        // Checked, so a huge chunk size cannot wrap around into a small allocation.
        let total = body.len().checked_add(size).filter(|total| *total <= MAX_BODY).ok_or(BodyError::TooLarge)?;
        body.resize(total, 0);
        let mut left = size;
        while left > 0 {
            if deadline.expired() {
                return Err(BodyError::Timeout);
            }
            match reader.read(&mut body[total - left..]) {
                Ok(0) => return Err(BodyError::Malformed),
                Ok(read) => left -= read,
                Err(error) if is_timeout(&error) => return Err(BodyError::Timeout),
                Err(_) => return Err(BodyError::Malformed),
            }
        }
        read_line(reader, deadline).map_err(line_error)?;
    }
}

/// Whether an authority (`host:port`) names this loopback endpoint.
fn loopback_authority(value: &str, port: u16) -> bool {
    let value = value.trim();
    let (host, found) = match value.rsplit_once(':') {
        Some((host, found)) => (host.trim_start_matches('[').trim_end_matches(']'), found),
        None => (value, ""),
    };
    let host_ok = host.eq_ignore_ascii_case("127.0.0.1") || host.eq_ignore_ascii_case("localhost") || host == "::1";
    host_ok && found.parse::<u16>() == Ok(port)
}

fn origin_allowed(origin: &str, port: u16) -> bool {
    let authority = origin.split_once("://").map(|(_, rest)| rest).unwrap_or(origin);
    loopback_authority(authority, port)
}

/// The transport's standard headers (2026-07-28) repeat what the body says; a disagreement or
/// a missing required header is a HeaderMismatch. A legacy request may still send the version
/// header, but it is not held to the modern method and name headers.
fn header_mismatch(headers: &[(String, String)], request: &Value) -> Option<String> {
    let header = |name: &str| headers.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str());
    let params = request.get("params");
    let meta = params.and_then(|params| params.get("_meta"));
    let body_version = meta.and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion")).and_then(Value::as_str);
    let body_method = request.get("method").and_then(Value::as_str).unwrap_or_default();
    // A 2026-07-28 request carries its version in the body and must repeat it in the headers.
    // `initialize` is the legacy handshake even when its `_meta` names the modern revision.
    let modern = body_version == Some(PROTOCOL_VERSION) && body_method != "initialize";
    match (header("mcp-protocol-version"), body_version) {
        (Some(version), Some(body)) if header_text(version) != body => {
            return Some(format!("MCP-Protocol-Version is {version} but the body says {body}"));
        }
        // A legacy client may send the header although its body carries no version.
        (Some(version), None) if !is_supported_version(&header_text(version)) => {
            return Some(format!("MCP-Protocol-Version is {version}, which this server does not speak"));
        }
        (None, Some(body)) if modern => {
            return Some(format!("MCP-Protocol-Version is required for {body} requests"));
        }
        _ => {}
    }
    match header("mcp-method") {
        Some(method) if header_text(method) != body_method => {
            return Some(format!("Mcp-Method is {method} but the body says {body_method}"));
        }
        None if modern => return Some(format!("Mcp-Method is required for {body_method} requests")),
        _ => {}
    }
    if matches!(body_method, "tools/call" | "resources/read") {
        let body_name = params
            .and_then(|params| params.get("name").or_else(|| params.get("uri")))
            .and_then(Value::as_str)
            .unwrap_or_default();
        match header("mcp-name") {
            Some(name) if header_text(name) != body_name => {
                return Some(format!("Mcp-Name is {name} but the body says {body_name}"));
            }
            None if modern => return Some(format!("Mcp-Name is required for {body_method} requests")),
            _ => {}
        }
    }
    None
}

/// A header value as the spec sends it: a `=?base64?X?=` wrapped value is decoded, anything
/// else is literal. An undecodable wrapper stays literal, so a lie still fails the comparison.
fn header_text(value: &str) -> String {
    let decoded = value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
        .and_then(|encoded| {
            // Padded or not: either spelling is unambiguous for a whole value.
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
                .ok()
        })
        .and_then(|bytes| String::from_utf8(bytes).ok());
    decoded.unwrap_or_else(|| value.to_string())
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[&str], body: &str) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for header in headers {
        head.push_str(header);
        head.push_str("\r\n");
    }
    stream.write_all(head.as_bytes())?;
    stream.write_all(b"\r\n")?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn respond_json(stream: &mut TcpStream, status: &str, body: &Value) -> std::io::Result<()> {
    respond(stream, status, &["Content-Type: application/json"], &body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A real round trip over the socket: each part answers from its own session.
    #[test]
    fn each_part_answers_on_its_own_path() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));

        let call = |path: &str, request: Value| -> Value {
            ureq::post(&format!("http://127.0.0.1:{port}{path}"))
                .send_json(request)
                .expect("an answer")
                .into_json()
                .expect("JSON")
        };
        let github = call("/github", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        let github = github["result"]["tools"].as_array().expect("tools");
        assert!(github.iter().any(|tool| tool["name"] == "github_whoami"));
        assert!(!github.iter().any(|tool| tool["name"] == "draw_create"), "the parts do not mix");
        let draw = call("/draw_image", json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
        let draw = draw["result"]["tools"].as_array().expect("tools");
        assert!(draw.iter().any(|tool| tool["name"] == "draw_create"));
        assert!(!draw.iter().any(|tool| tool["name"] == "github_whoami"), "the parts do not mix");
        let models = call("/3dmodel", json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }));
        let models = models["result"]["tools"].as_array().expect("tools");
        assert!(models.iter().any(|tool| tool["name"] == "mesh_primitive"));
        assert!(!models.iter().any(|tool| tool["name"] == "draw_create"), "the parts do not mix");
        // A part that is not served has no endpoint.
        let unknown = ureq::post(&format!("http://127.0.0.1:{port}/nope"))
            .send_json(json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }));
        assert!(unknown.is_err());
    }

    #[test]
    fn a_foreign_origin_is_refused() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        let refused = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("Origin", "https://evil.example")
            .send_json(request.clone());
        assert!(matches!(refused, Err(ureq::Error::Status(403, _))));
        // Our own origin is what a same-site page would send, and is allowed.
        let allowed = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("Origin", &format!("http://127.0.0.1:{port}"))
            .send_json(request);
        assert!(allowed.is_ok());
    }

    #[test]
    fn a_plain_text_body_is_refused() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        // Exactly the cross-site simple request a browser could make without a preflight.
        let refused = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("Content-Type", "text/plain")
            .send_string(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
        assert!(matches!(refused, Err(ureq::Error::Status(415, _))));
    }

    #[test]
    fn a_mismatched_header_is_refused() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": { "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            } }
        });
        let refused = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("MCP-Protocol-Version", "2025-11-25")
            .send_json(request);
        match refused {
            Err(ureq::Error::Status(400, response)) => {
                let body: Value = response.into_json().expect("JSON");
                assert_eq!(body["error"]["code"], -32020);
            }
            other => panic!("expected a 400 HeaderMismatch, got {other:?}"),
        }
    }

    /// One modern request body, with the client capabilities the modern era requires.
    fn modern(method: &str, params: Value) -> Value {
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
    }

    #[test]
    fn a_modern_request_needs_its_transport_headers() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let refused = ureq::post(&format!("http://127.0.0.1:{port}/github")).send_json(modern("tools/list", json!({})));
        match refused {
            Err(ureq::Error::Status(400, response)) => {
                let body: Value = response.into_json().expect("JSON");
                assert_eq!(body["error"]["code"], -32020);
            }
            other => panic!("expected a 400 HeaderMismatch, got {other:?}"),
        }
    }

    #[test]
    fn a_modern_request_with_its_headers_is_answered() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let answered = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("MCP-Protocol-Version", PROTOCOL_VERSION)
            .set("Mcp-Method", "tools/list")
            .send_json(modern("tools/list", json!({})))
            .expect("an answer")
            .into_json::<Value>()
            .expect("JSON");
        assert!(answered["result"]["tools"].is_array());
    }

    #[test]
    fn a_legacy_version_header_is_accepted() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
        let answered = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("MCP-Protocol-Version", "2025-06-18")
            .send_json(request.clone())
            .expect("an answer")
            .into_json::<Value>()
            .expect("JSON");
        assert_eq!(answered["result"], json!({}));
        // A version we never spoke is still refused.
        let refused = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("MCP-Protocol-Version", "1999-01-01")
            .send_json(request);
        assert!(matches!(refused, Err(ureq::Error::Status(400, _))));
    }

    #[test]
    fn a_base64_name_header_is_decoded_before_comparing() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let uri = "easy-mcp://docs/overview";
        let name = base64::engine::general_purpose::STANDARD.encode(uri);
        let answered = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .set("MCP-Protocol-Version", PROTOCOL_VERSION)
            .set("Mcp-Method", "resources/read")
            .set("Mcp-Name", &format!("=?base64?{name}?="))
            .send_json(modern("resources/read", json!({ "uri": uri })))
            .expect("an answer")
            .into_json::<Value>()
            .expect("JSON");
        assert_eq!(answered["result"]["contents"][0]["uri"], uri);
    }

    #[test]
    fn a_header_value_is_decoded_only_when_it_is_a_base64_wrapper() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("a name");
        assert_eq!(header_text(&format!("=?base64?{encoded}?=")), "a name");
        assert_eq!(header_text("plain"), "plain");
        assert_eq!(header_text("=?base64?not base64?="), "=?base64?not base64?=");
    }

    /// Sends raw bytes to a fresh endpoint (half-closing after them) and returns the response.
    fn raw_round_trip(request: &str) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("a connection");
        stream.write_all(request.replace("{port}", &port.to_string()).as_bytes()).expect("the request");
        stream.shutdown(std::net::Shutdown::Write).expect("half close");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("the response");
        response
    }

    #[test]
    fn a_short_body_is_answered_with_400() {
        let response = raw_round_trip(
            "POST /github HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"jsonrpc\"",
        );
        assert!(response.starts_with("HTTP/1.1 400 Bad Request"), "got {response:?}");
    }

    #[test]
    fn an_oversized_body_is_answered_with_413() {
        let response = raw_round_trip(
            "POST /github HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 9000000\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"), "got {response:?}");
    }

    #[test]
    fn an_oversized_chunk_is_answered_with_413() {
        let response = raw_round_trip(
            "POST /github HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n900000\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"), "got {response:?}");
    }

    #[test]
    fn a_read_past_the_request_deadline_is_a_timeout() {
        let deadline = Deadline::after(Duration::ZERO);
        let mut reader = std::io::BufReader::new(std::io::Cursor::new(b"GET / HTTP/1.1\r\n".to_vec()));
        assert!(matches!(read_line(&mut reader, &deadline), Err(ReadError::Timeout)));
        // Inside the deadline the same line reads fine.
        let deadline = Deadline::after(Duration::from_secs(5));
        let mut reader = std::io::BufReader::new(std::io::Cursor::new(b"GET / HTTP/1.1\r\n".to_vec()));
        assert_eq!(read_line(&mut reader, &deadline).expect("a line"), "GET / HTTP/1.1");
    }

    #[test]
    fn an_initialize_answer_names_a_session() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let port = listener.local_addr().expect("the address").port();
        std::thread::spawn(move || serve(listener));
        let response = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .send_json(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }))
            .expect("an answer");
        assert!(response.header("Mcp-Session-Id").is_some(), "initialize names the session");
        // An ordinary answer carries no session header: there is no session state to join.
        let ping = ureq::post(&format!("http://127.0.0.1:{port}/github"))
            .send_json(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
            .expect("an answer");
        assert!(ping.header("Mcp-Session-Id").is_none());
    }

    /// Dev aid, not an assertion: `cargo test serve_for_a_manual_check -- --ignored` keeps an
    /// endpoint on 127.0.0.1:7318 for a minute, so a real client can be pointed at it.
    #[test]
    #[ignore]
    fn serve_for_a_manual_check() {
        let listener = TcpListener::bind(("127.0.0.1", 7318)).expect("port 7318 is free");
        std::thread::spawn(|| serve(listener));
        std::thread::sleep(Duration::from_secs(60));
    }
}
