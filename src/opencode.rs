//! Connecting this server to OpenCode: one `mcp.servers.<part>` entry per part of the catalog
//! (`github`, `draw_image`, `3dmodel`), so the agent can be given or denied each part separately.
//!
//! Each entry is a remote server pointing at the TUI's localhost endpoint. The config files are
//! edited directly: the `opencode` CLI can add a remote server, but it cannot turn OAuth off,
//! which a loopback endpoint without an authorization server needs.
//!
//! OpenCode reads several files, lowest precedence first: the global
//! `~/.config/opencode/opencode.json(c)`, then every project `opencode.json(c)` from the
//! filesystem root down to the working directory, then every `.opencode/opencode.json(c)` in the
//! same order (so `.opencode` overrides a direct config), and finally the system config
//! (`%ProgramData%\opencode` on Windows, `/etc/opencode` elsewhere), which we only read.
//! Both JSON and JSONC are accepted (comments and trailing commas included), and an edit keeps
//! the file's comments: only the changed member is rewritten.
//!
//! A `.bak` backup is kept, only entries that are ours (or the old stdio ones) are ever
//! rewritten, and the atomic replacement keeps the original file's permissions and ACL.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::config::Part;

/// Where a command reads or writes OpenCode's configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Connect: the file that already defines the entry (or the global one); disconnect: everywhere.
    Auto,
    /// Only the nearest project config (`opencode.json(c)` or `.opencode/opencode.json(c)`).
    Project,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connected,
    Disabled,
    Absent,
    /// Configured, but pointing at another build.
    Elsewhere(String),
    /// Could not tell - the config is not readable or not valid JSONC.
    Unknown(String),
}

/// The endpoint one part is served on - the TUI's port, one path per part.
pub fn url(port: u16, part: Part) -> String {
    format!("http://127.0.0.1:{port}/{}", part.id())
}

// ---------------------------------------------------------------------------------------------
// Where OpenCode's configuration lives
// ---------------------------------------------------------------------------------------------

/// One config file OpenCode reads, in precedence order (lowest first).
#[derive(Clone, Debug)]
struct Source {
    path: PathBuf,
    writable: bool,
}

/// `%USERPROFILE%\.config\opencode` on Windows, `~/.config/opencode` elsewhere.
fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".config")))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("opencode"))
}

/// The global config file: the existing one, or the `.json` path to create.
fn global_config_file() -> Option<PathBuf> {
    let dir = config_dir()?;
    Some(existing_config(&dir).unwrap_or_else(|| dir.join("opencode.json")))
}

/// The config file OpenCode would read from `dir`, if any: `opencode.json` first, then `.jsonc`.
fn existing_config(dir: &Path) -> Option<PathBuf> {
    ["opencode.json", "opencode.jsonc"].into_iter().map(|name| dir.join(name)).find(|path| path.exists())
}

/// The system config directory: machine-wide settings, read-only for us.
fn system_config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("ProgramData").map(|base| PathBuf::from(base).join("opencode"))
    } else {
        Some(PathBuf::from("/etc/opencode"))
    }
}

/// Every directory from the filesystem root down to `start`, so merge order is farthest first.
fn project_dirs(start: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = start.ancestors().map(Path::to_path_buf).collect();
    dirs.reverse();
    dirs
}

/// The project config files in OpenCode's merge order: direct files farthest to closest, then
/// `.opencode` files farthest to closest.
fn project_sources_in(start: &Path) -> Vec<Source> {
    let mut direct = Vec::new();
    let mut dot = Vec::new();
    for dir in project_dirs(start) {
        if let Some(path) = existing_config(&dir) {
            direct.push(Source { path, writable: true });
        }
        if let Some(path) = existing_config(&dir.join(".opencode")) {
            dot.push(Source { path, writable: true });
        }
    }
    direct.extend(dot);
    direct
}

/// The file a project-scoped command writes: the highest-precedence project config, or the
/// `opencode.json` of the working directory when the project has none yet.
fn project_target(start: &Path) -> PathBuf {
    project_sources_in(start).pop().map(|source| source.path).unwrap_or_else(|| start.join("opencode.json"))
}

fn sources_in(global: Option<PathBuf>, project_start: &Path, system: Option<PathBuf>) -> Vec<Source> {
    let mut sources = Vec::new();
    if let Some(global) = global {
        sources.push(Source { path: global, writable: true });
    }
    sources.extend(project_sources_in(project_start));
    if let Some(system) = system.filter(|path| path.exists()) {
        sources.push(Source { path: system, writable: false });
    }
    sources
}

fn sources() -> Vec<Source> {
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    sources_in(global_config_file(), &project, system_config_dir())
}

// ---------------------------------------------------------------------------------------------
// Reading and reporting
// ---------------------------------------------------------------------------------------------

/// Every part at once, from the effective (highest-precedence) entry of each.
pub fn statuses(port: u16) -> Vec<(Part, Connection)> {
    statuses_in(port, &sources())
}

fn statuses_in(port: u16, sources: &[Source]) -> Vec<(Part, Connection)> {
    Part::ALL
        .into_iter()
        .map(|part| {
            let connection = match effective_entry(part, sources) {
                Ok(Some((_, entry))) => status_of(&entry, port, part),
                Ok(None) => Connection::Absent,
                Err(message) => Connection::Unknown(message),
            };
            (part, connection)
        })
        .collect()
}

/// The entry OpenCode would use for `part`: the one from the highest-precedence file that
/// defines it. An unreadable or broken file above valid entries hides them (it could define
/// anything), so it is an error, not "absent".
fn effective_entry(part: Part, sources: &[Source]) -> Result<Option<(Source, Value)>, String> {
    let mut found: Option<(Source, Value)> = None;
    let mut broken: Option<String> = None;
    for source in sources {
        match read_config(&source.path) {
            Ok(Some(value)) => {
                if let Some(entry) = value.pointer(&format!("/mcp/servers/{}", part.id())) {
                    found = Some((source.clone(), entry.clone()));
                    broken = None;
                }
            }
            Ok(None) => {}
            Err(message) => {
                // A broken file could override everything below it.
                found = None;
                broken = Some(message);
            }
        }
    }
    match broken {
        Some(message) => Err(message),
        None => Ok(found),
    }
}

fn status_of(entry: &Value, port: u16, part: Part) -> Connection {
    if entry.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
        return Connection::Disabled;
    }
    if entry.get("type").and_then(Value::as_str) == Some("local") {
        return Connection::Elsewhere("registered as a local server - press c to update".into());
    }
    let configured = entry.get("url").and_then(Value::as_str).unwrap_or("");
    if configured.trim_end_matches('/') != url(port, part) {
        return Connection::Elsewhere(if configured.is_empty() { "no url".into() } else { configured.to_string() });
    }
    Connection::Connected
}

/// The status of one part in one config text (JSON or JSONC).
#[cfg(test)]
fn status_from(text: &str, port: u16, part: Part) -> Connection {
    match parse_jsonc(text) {
        Ok(value) => value.pointer(&format!("/mcp/servers/{}", part.id())).map(|entry| status_of(entry, port, part)).unwrap_or(Connection::Absent),
        Err(message) => Connection::Unknown(message),
    }
}

/// The parsed document of one config file: `None` when it does not exist.
fn read_config(path: &Path) -> Result<Option<Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_jsonc(&text).map(Some).map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

// ---------------------------------------------------------------------------------------------
// Connecting and disconnecting
// ---------------------------------------------------------------------------------------------

/// Registers one part, or every part when none is named.
pub fn connect(port: u16, part: Option<Part>, target: Target) -> Result<String, String> {
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    connect_in(port, part, target, &sources(), &project)
}

fn connect_in(port: u16, part: Option<Part>, target: Target, sources: &[Source], project: &Path) -> Result<String, String> {
    let parts: Vec<Part> = part.map(|part| vec![part]).unwrap_or_else(|| Part::ALL.to_vec());
    let mut done = Vec::new();
    for part in parts {
        let path = match target {
            Target::Project => project_target(project),
            Target::Auto => match effective_entry(part, sources)? {
                Some((source, entry)) if is_easy_mcp(&entry, part) || is_legacy_stdio(&entry, part) => {
                    if !source.writable {
                        return Err(format!(
                            "{} defines the {} entry but is read-only (system/managed config) - remove it there or rename it",
                            source.path.display(),
                            part.id()
                        ));
                    }
                    source.path
                }
                Some((source, entry)) => {
                    return Err(format!(
                        "OpenCode's {} entry in {} is not this Easy MCP endpoint ({}); refusing to overwrite it - rename or remove it first",
                        part.id(),
                        source.path.display(),
                        describe(&entry)
                    ))
                }
                None => global_config_file().ok_or("no home folder to find OpenCode's config in")?,
            },
        };
        edit_file(&path, |servers| register(servers, part, port))?;
        done.push(part.id());
    }
    Ok(format!("registered in OpenCode's config: {}", done.join(", ")))
}

/// Removes one part's entries, or every part's when none is named - and only the entries that
/// are ours, so a `github` server the user configured for something else is left alone.
pub fn disconnect(part: Option<Part>, target: Target) -> Result<String, String> {
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    disconnect_in(part, target, &sources(), &project)
}

fn disconnect_in(part: Option<Part>, target: Target, sources: &[Source], project: &Path) -> Result<String, String> {
    let parts: Vec<Part> = part.map(|part| vec![part]).unwrap_or_else(|| Part::ALL.to_vec());
    let files: Vec<Source> = match target {
        Target::Project => project_sources_in(project),
        Target::Auto => sources.to_vec(),
    };
    let mut removed: Vec<String> = Vec::new();
    for source in files.into_iter().filter(|source| source.writable) {
        let Ok(Some(value)) = read_config(&source.path) else { continue };
        let ours: Vec<Part> = parts
            .iter()
            .copied()
            .filter(|part| value.pointer(&format!("/mcp/servers/{}", part.id())).is_some_and(|entry| is_easy_mcp(entry, *part)))
            .collect();
        if ours.is_empty() {
            continue;
        }
        let removed_here = edit_file(&source.path, |servers| {
            let mut here = Vec::new();
            for part in &ours {
                if servers.get(part.id()).is_some_and(|entry| is_easy_mcp(entry, *part)) && servers.remove(part.id()).is_some() {
                    here.push(part.id());
                }
            }
            Ok(here)
        })?;
        removed.extend(removed_here.iter().map(|id| format!("{id} ({})", source.path.display())));
    }
    if removed.is_empty() {
        Ok("was not registered".into())
    } else {
        Ok(format!("removed from OpenCode's config: {}", removed.join(", ")))
    }
}

/// Writes this part's remote entry. Fields the user owns (headers, timeouts, `protocol`, `pool`,
/// `codemode`, a `disabled` flag) stay; the fields only the old stdio server used are dropped.
fn register(servers: &mut Map<String, Value>, part: Part, port: u16) -> Result<(), String> {
    if let Some(entry) = servers.get(part.id()) {
        if !(is_easy_mcp(entry, part) || is_legacy_stdio(entry, part)) {
            return Err(format!(
                "the mcp.servers.{} entry is not this Easy MCP endpoint ({}); refusing to overwrite it - rename or remove it first",
                part.id(),
                describe(entry)
            ));
        }
    }
    let wanted = url(port, part);
    match servers.get_mut(part.id()).and_then(Value::as_object_mut) {
        Some(entry) => {
            entry.insert("type".into(), json!("remote"));
            entry.insert("url".into(), json!(wanted));
            // A loopback endpoint has no authorization server: OAuth off, or OpenCode
            // would try to discover one.
            entry.insert("oauth".into(), json!(false));
            entry.remove("command");
            entry.remove("environment");
        }
        None => {
            servers.insert(part.id().to_string(), json!({ "type": "remote", "url": wanted, "oauth": false }));
        }
    }
    Ok(())
}

/// A short human description of a server entry, for the refusal message.
fn describe(entry: &Value) -> String {
    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("no type");
    if let Some(url) = entry.get("url").and_then(Value::as_str) {
        format!("{kind}, url {url}")
    } else if let Some(command) = entry.get("command").and_then(Value::as_array) {
        let command: Vec<&str> = command.iter().filter_map(Value::as_str).collect();
        format!("{kind}, command {}", command.join(" "))
    } else {
        kind.to_string()
    }
}

/// The stdio entry earlier builds wrote: a local command pointing at this app's executable,
/// with the part it serves as an argument.
fn is_legacy_stdio(entry: &Value, part: Part) -> bool {
    if entry.get("type").and_then(Value::as_str) != Some("local") {
        return false;
    }
    let Some(command) = entry.get("command").and_then(Value::as_array) else { return false };
    let Some(program) = command.first().and_then(Value::as_str) else { return false };
    let name = Path::new(program).file_name().and_then(|name| name.to_str()).unwrap_or("").to_ascii_lowercase();
    let ours = matches!(name.as_str(), "github-mcp.exe" | "easy-mcp.exe" | "github-mcp" | "easy-mcp");
    ours && command.iter().skip(1).any(|argument| argument.as_str() == Some(part.id()))
}

/// Whether an entry points at this part's loopback endpoint on this exact port.
#[cfg(test)]
fn is_ours(entry: &Value, port: u16, part: Part) -> bool {
    let Some(configured) = entry.get("url").and_then(Value::as_str) else { return false };
    let configured = configured.trim_end_matches('/');
    let expected = url(port, part);
    configured == expected || configured == expected.replacen("127.0.0.1", "localhost", 1)
}

/// Whether an entry is clearly an Easy MCP endpoint for this part on any port (a stale port is
/// still ours to update), or the old stdio entry. A foreign server with our name is not.
fn is_easy_mcp(entry: &Value, part: Part) -> bool {
    if is_legacy_stdio(entry, part) {
        return true;
    }
    let Some(configured) = entry.get("url").and_then(Value::as_str) else { return false };
    let configured = configured.trim_end_matches('/');
    let path = format!("/{}", part.id());
    let Some(rest) = configured.strip_suffix(&path) else { return false };
    rest.starts_with("http://127.0.0.1:") || rest.starts_with("http://localhost:")
}

// ---------------------------------------------------------------------------------------------
// Editing a config file
// ---------------------------------------------------------------------------------------------

/// Edits `mcp.servers` of one config file, keeping every other key and every comment. Returns
/// what `edit` said about the map (e.g. which entries it removed); an edit that refuses leaves
/// the file untouched.
fn edit_file<T>(path: &Path, edit: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>) -> Result<T, String> {
    // A missing file is a fresh start; any other read error must not be mistaken for one and
    // overwritten (a locked or unreadable config would lose every other server in it).
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    let mut value = parse_jsonc(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let root = value.as_object_mut().ok_or_else(|| format!("{}: the config is not a JSON object", path.display()))?;
    let mcp = root.entry("mcp").or_insert_with(|| json!({}));
    let mcp = mcp.as_object_mut().ok_or_else(|| format!("{}: `mcp` in the config is not an object", path.display()))?;
    let servers = mcp.entry("servers").or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().ok_or_else(|| format!("{}: `mcp.servers` in the config is not an object", path.display()))?;
    let before = servers.clone();
    let edited = edit(servers)?;
    let after = servers.clone();
    let mut new_text = text.clone();
    let mut changed = false;
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        if let Some(next) = remove_key(&new_text, key.as_str())? {
            new_text = next;
            changed = true;
        }
    }
    for (key, entry) in &after {
        if before.get(key) == Some(entry) {
            continue;
        }
        let next = set_key(&new_text, key.as_str(), entry)?;
        if next != new_text {
            new_text = next;
            changed = true;
        }
    }
    if !changed {
        return Ok(edited);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    if path.exists() {
        let backup = path.with_file_name(format!("{}.bak", path.file_name().unwrap_or_default().to_string_lossy()));
        std::fs::copy(path, &backup).map_err(|error| format!("could not back up {}: {error}", path.display()))?;
    }
    write_atomically(path, &new_text).map_err(|error| format!("could not write {}: {error}", path.display()))?;
    Ok(edited)
}

/// Replaces `path` in one step: the text goes to a sibling temp file, is flushed to disk, and is
/// only then renamed over the config - a reader (or a crash) never sees half a file. The
/// original's permissions (and, on Windows, its ACL) are kept by the rename helper.
fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    // The process id keeps two running instances from sharing one temp file.
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        crate::config::replace_file(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

// ---------------------------------------------------------------------------------------------
// JSONC: parsing, and editing that keeps comments
// ---------------------------------------------------------------------------------------------

/// Parses a config text that may be JSONC: comments and trailing commas are allowed.
fn parse_jsonc(text: &str) -> Result<Value, String> {
    let text = text.trim_start_matches('\u{feff}');
    let source = if text.trim().is_empty() { "{}" } else { text };
    serde_json::from_str(&strip_jsonc(source)).map_err(|error| format!("not valid JSON or JSONC: {error}"))
}

/// The text without comments and trailing commas, so serde_json can read it. String contents
/// are copied untouched (`"//"` is not a comment), and only ASCII markers are interpreted, so
/// multi-byte UTF-8 text passes through unchanged.
fn strip_jsonc(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut at = 0;
    let mut in_string = false;
    while at < bytes.len() {
        let byte = bytes[at];
        if in_string {
            match byte {
                b'\\' => at = (at + 2).min(bytes.len()),
                b'"' => {
                    in_string = false;
                    at += 1;
                }
                _ => at += 1,
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                at += 1;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                out.push_str(&text[start..at]);
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
                start = at;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                out.push_str(&text[start..at]);
                at += 2;
                while at + 1 < bytes.len() && !(bytes[at] == b'*' && bytes[at + 1] == b'/') {
                    at += 1;
                }
                at = (at + 2).min(bytes.len());
                start = at;
            }
            _ => at += 1,
        }
    }
    out.push_str(&text[start..]);
    remove_trailing_commas(&out)
}

fn remove_trailing_commas(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut at = 0;
    let mut in_string = false;
    while at < bytes.len() {
        let byte = bytes[at];
        if in_string {
            match byte {
                b'\\' => at = (at + 2).min(bytes.len()),
                b'"' => {
                    in_string = false;
                    at += 1;
                }
                _ => at += 1,
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                at += 1;
            }
            b',' => {
                let mut next = at + 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                if matches!(bytes.get(next), Some(b'}') | Some(b']')) {
                    out.push_str(&text[start..at]);
                    start = at + 1;
                }
                at += 1;
            }
            _ => at += 1,
        }
    }
    out.push_str(&text[start..]);
    out
}

/// The next non-trivia byte between `at` and `end`, with its position.
fn next_token(text: &str, mut at: usize, end: usize) -> Option<(usize, u8)> {
    let bytes = text.as_bytes();
    while at < end {
        match bytes[at] {
            b' ' | b'\t' | b'\r' | b'\n' => at += 1,
            b'/' if at + 1 < end && bytes[at + 1] == b'/' => {
                at += 2;
                while at < end && bytes[at] != b'\n' {
                    at += 1;
                }
            }
            b'/' if at + 1 < end && bytes[at + 1] == b'*' => {
                at += 2;
                while at + 1 < end && !(bytes[at] == b'*' && bytes[at + 1] == b'/') {
                    at += 1;
                }
                at = (at + 2).min(end);
            }
            _ => return Some((at, bytes[at])),
        }
    }
    None
}

/// One object of a config text, with the byte spans an edit needs.
#[derive(Clone, Debug)]
struct ObjectNode {
    open: usize,
    close: usize,
    members: Vec<MemberNode>,
}

#[derive(Clone, Debug)]
struct MemberNode {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
    object: Option<ObjectNode>,
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Parser { text, bytes: text.as_bytes(), at: 0 }
    }

    fn skip_trivia(&mut self) {
        self.at = next_token(self.text, self.at, self.bytes.len()).map(|(at, _)| at).unwrap_or(self.bytes.len());
    }

    fn parse_document(&mut self) -> Result<ObjectNode, String> {
        let object = self.parse_object()?;
        self.skip_trivia();
        if self.at != self.bytes.len() {
            return Err("trailing text after the root object".into());
        }
        Ok(object)
    }

    fn parse_object(&mut self) -> Result<ObjectNode, String> {
        self.skip_trivia();
        if self.bytes.get(self.at) != Some(&b'{') {
            return Err(format!("expected the root object at byte {}", self.at));
        }
        let open = self.at;
        self.at += 1;
        let mut members = Vec::new();
        loop {
            self.skip_trivia();
            match self.bytes.get(self.at) {
                Some(b'}') => {
                    let close = self.at;
                    self.at += 1;
                    return Ok(ObjectNode { open, close, members });
                }
                None => return Err("unclosed object".into()),
                _ => {}
            }
            if !members.is_empty() {
                self.expect(b',')?;
                self.skip_trivia();
                if self.bytes.get(self.at) == Some(&b'}') {
                    let close = self.at;
                    self.at += 1;
                    return Ok(ObjectNode { open, close, members });
                }
            }
            let key_start = {
                self.skip_trivia();
                self.at
            };
            let key = self.parse_string()?;
            self.expect(b':')?;
            self.skip_trivia();
            let value_start = self.at;
            let object = self.parse_value()?;
            let value_end = self.at;
            members.push(MemberNode { key, key_start, value_start, value_end, object });
        }
    }

    fn parse_value(&mut self) -> Result<Option<ObjectNode>, String> {
        self.skip_trivia();
        match self.bytes.get(self.at) {
            Some(b'{') => Ok(Some(self.parse_object()?)),
            Some(b'[') => {
                self.parse_array()?;
                Ok(None)
            }
            Some(b'"') => {
                self.parse_string()?;
                Ok(None)
            }
            Some(b't') => self.expect_word("true").map(|_| None),
            Some(b'f') => self.expect_word("false").map(|_| None),
            Some(b'n') => self.expect_word("null").map(|_| None),
            Some(_) => self.parse_number().map(|_| None),
            None => Err("unexpected end of the config".into()),
        }
    }

    fn parse_array(&mut self) -> Result<(), String> {
        self.expect(b'[')?;
        let mut first = true;
        loop {
            self.skip_trivia();
            match self.bytes.get(self.at) {
                Some(b']') => {
                    self.at += 1;
                    return Ok(());
                }
                None => return Err("unclosed array".into()),
                _ => {}
            }
            if !first {
                self.expect(b',')?;
                self.skip_trivia();
                if self.bytes.get(self.at) == Some(&b']') {
                    self.at += 1;
                    return Ok(());
                }
            }
            first = false;
            self.parse_value()?;
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.skip_trivia();
        if self.bytes.get(self.at) != Some(&b'"') {
            return Err(format!("expected a string at byte {}", self.at));
        }
        let start = self.at;
        self.at += 1;
        while let Some(byte) = self.bytes.get(self.at).copied() {
            match byte {
                b'\\' => self.at = (self.at + 2).min(self.bytes.len()),
                b'"' => {
                    self.at += 1;
                    return serde_json::from_str(&self.text[start..self.at]).map_err(|error| format!("bad string: {error}"));
                }
                _ => self.at += 1,
            }
        }
        Err("unclosed string".into())
    }

    fn expect(&mut self, want: u8) -> Result<(), String> {
        self.skip_trivia();
        if self.bytes.get(self.at) == Some(&want) {
            self.at += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at byte {}", want as char, self.at))
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<(), String> {
        if self.text[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(())
        } else {
            Err(format!("expected {word} at byte {}", self.at))
        }
    }

    fn parse_number(&mut self) -> Result<(), String> {
        let start = self.at;
        while let Some(byte) = self.bytes.get(self.at).copied() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.') {
                self.at += 1;
            } else {
                break;
            }
        }
        if self.at == start {
            return Err(format!("unexpected character at byte {}", self.at));
        }
        serde_json::from_str::<Value>(&self.text[start..self.at]).map(|_| ()).map_err(|error| format!("bad value: {error}"))
    }
}

fn parse_document(text: &str) -> Result<ObjectNode, String> {
    Parser::new(text).parse_document()
}

fn object_at<'a>(node: &'a ObjectNode, path: &[&str]) -> Option<&'a ObjectNode> {
    let mut current = node;
    for segment in path {
        let member = current.members.iter().find(|member| member.key == *segment)?;
        current = member.object.as_ref()?;
    }
    Some(current)
}

/// The indentation of the line `position` is on, when only whitespace precedes it there.
fn line_indent(text: &str, position: usize) -> Option<String> {
    let start = text[..position].rfind('\n').map(|index| index + 1).unwrap_or(0);
    let prefix = &text[start..position];
    prefix.chars().all(|character| character == ' ' || character == '\t').then(|| prefix.to_string())
}

/// A pretty value whose continuation lines are indented to `indent`.
fn pretty_value(value: &Value, indent: &str) -> String {
    let pretty = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into());
    let mut lines = pretty.lines();
    let mut out = String::from(lines.next().unwrap_or("null"));
    for line in lines {
        out.push('\n');
        out.push_str(indent);
        out.push_str(line);
    }
    out
}

/// Ensures `path` exists as an object, inserting `{}` for every missing segment. Existing text
/// (and comments) stays untouched.
fn ensure_object(text: &str, path: &[&str]) -> Result<String, String> {
    let mut text = if text.trim().is_empty() { "{}\n".to_string() } else { text.to_string() };
    for depth in 1..=path.len() {
        let root = parse_document(&text)?;
        if object_at(&root, &path[..depth]).is_some() {
            continue;
        }
        let parent = if depth == 1 { &root } else { object_at(&root, &path[..depth - 1]).ok_or("internal: the parent object is missing")? };
        text = insert_member(&text, parent, path[depth - 1], &json!({}))?;
    }
    Ok(text)
}

fn set_key(text: &str, key: &str, value: &Value) -> Result<String, String> {
    let text = ensure_object(text, &["mcp", "servers"])?;
    let root = parse_document(&text)?;
    let servers = object_at(&root, &["mcp", "servers"]).ok_or("internal: mcp.servers is missing")?;
    match replace_member_value(&text, servers, key, value) {
        Some(replaced) => Ok(replaced),
        None => insert_member(&text, servers, key, value),
    }
}

fn remove_key(text: &str, key: &str) -> Result<Option<String>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let root = parse_document(text)?;
    let Some(servers) = object_at(&root, &["mcp", "servers"]) else { return Ok(None) };
    Ok(remove_member(text, servers, key))
}

fn insert_member(text: &str, object: &ObjectNode, key: &str, value: &Value) -> Result<String, String> {
    let close = object.close;
    let close_indent = line_indent(text, close);
    let member_indent = object
        .members
        .first()
        .and_then(|member| line_indent(text, member.key_start))
        .or_else(|| close_indent.as_ref().map(|indent| format!("{indent}  ")))
        .unwrap_or_else(|| "  ".into());
    let key = serde_json::to_string(key).map_err(|error| error.to_string())?;
    let rendered = format!("{key}: {}", pretty_value(value, &member_indent));
    if let Some(last) = object.members.last() {
        let trailing_comma = next_token(text, last.value_end, close).is_some_and(|(_, byte)| byte == b',');
        let mut out = String::with_capacity(text.len() + rendered.len() + 8);
        out.push_str(&text[..last.value_end]);
        if !trailing_comma {
            out.push(',');
        }
        out.push_str(&text[last.value_end..close]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&member_indent);
        out.push_str(&rendered);
        if let Some(indent) = &close_indent {
            out.push('\n');
            out.push_str(indent);
        }
        out.push_str(&text[close..]);
        Ok(out)
    } else {
        let mut out = String::with_capacity(text.len() + rendered.len() + 8);
        out.push_str(&text[..object.open + 1]);
        match &close_indent {
            Some(indent) => {
                out.push('\n');
                out.push_str(&member_indent);
                out.push_str(&rendered);
                out.push('\n');
                out.push_str(indent);
            }
            None => {
                out.push(' ');
                out.push_str(&rendered);
                out.push(' ');
            }
        }
        out.push_str(&text[close..]);
        Ok(out)
    }
}

fn replace_member_value(text: &str, object: &ObjectNode, key: &str, value: &Value) -> Option<String> {
    let member = object.members.iter().find(|member| member.key == key)?;
    let indent = line_indent(text, member.key_start).unwrap_or_default();
    let rendered = pretty_value(value, &indent);
    Some(format!("{}{}{}", &text[..member.value_start], rendered, &text[member.value_end..]))
}

fn remove_member(text: &str, object: &ObjectNode, key: &str) -> Option<String> {
    let index = object.members.iter().position(|member| member.key == key)?;
    let member = &object.members[index];
    let mut start = member.key_start;
    let mut end = member.value_end;
    if let Some((comma, _)) = next_token(text, end, object.close) {
        if text.as_bytes()[comma] == b',' {
            end = comma + 1;
        }
    } else if index > 0 {
        // No comma after: remove the one that separated this member from the previous one.
        if let Some((comma, _)) = next_token(text, object.members[index - 1].value_end, start) {
            start = comma;
        }
    }
    // Take the whole line when the member was alone on it.
    let line_start = text[..start].rfind('\n').map(|at| at + 1).unwrap_or(0);
    if text[line_start..start].trim().is_empty() {
        start = line_start;
    }
    let line_end = text[end..].find('\n').map(|at| end + at + 1).unwrap_or(text.len());
    if text[end..line_end].trim().is_empty() {
        end = line_end;
    }
    Some(format!("{}{}", &text[..start], &text[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 7317;
    const OLD_EXE: &str = "C:/tools/github-mcp.exe";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("easy-mcp-opencode-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        dir
    }

    #[test]
    fn status_reads_the_part_entry() {
        assert_eq!(status_from("{}", PORT, Part::GitHub), Connection::Absent);
        let connected = r#"{"mcp":{"servers":{"github":{"type":"remote","url":"http://127.0.0.1:7317/github","oauth":false}}}}"#;
        assert_eq!(status_from(connected, PORT, Part::GitHub), Connection::Connected);
        // Another part's endpoint is not this entry's.
        let wrong_part = r#"{"mcp":{"servers":{"github":{"type":"remote","url":"http://127.0.0.1:7317/draw_image","oauth":false}}}}"#;
        assert!(matches!(status_from(wrong_part, PORT, Part::GitHub), Connection::Elsewhere(_)));
        // The stdio entry from before the endpoint existed.
        let stale = format!(r#"{{"mcp":{{"servers":{{"github":{{"type":"local","command":["{OLD_EXE}","serve","github"]}}}}}}}}"#);
        assert!(matches!(status_from(&stale, PORT, Part::GitHub), Connection::Elsewhere(_)));
        let disabled = r#"{"mcp":{"servers":{"github":{"type":"remote","url":"http://127.0.0.1:7317/github","disabled":true}}}}"#;
        assert_eq!(status_from(disabled, PORT, Part::GitHub), Connection::Disabled);
        let elsewhere = r#"{"mcp":{"servers":{"github":{"type":"remote","url":"http://127.0.0.1:9000/github"}}}}"#;
        assert!(matches!(status_from(elsewhere, PORT, Part::GitHub), Connection::Elsewhere(_)));
        // JSONC is a supported config format: comments and trailing commas are not an error.
        let commented = "{\n  // our server\n  \"mcp\": { \"servers\": { \"github\": { \"type\": \"remote\", \"url\": \"http://127.0.0.1:7317/github\", }, }, },\n}";
        assert_eq!(status_from(commented, PORT, Part::GitHub), Connection::Connected);
        assert_eq!(status_from("// a comment\n{}", PORT, Part::GitHub), Connection::Absent);
        assert!(matches!(status_from("{ not json", PORT, Part::GitHub), Connection::Unknown(_)));
    }

    #[test]
    fn connecting_keeps_unrelated_config() {
        let text = r#"{"$schema":"https://opencode.ai/config.json","model":"x","mcp":{"servers":{"other":{"type":"remote","url":"https://example.com/mcp"}}}}"#;
        let (value, _) = merged(text, |servers| {
            servers.insert(Part::GitHub.id().to_string(), json!({ "type": "remote", "url": url(PORT, Part::GitHub), "oauth": false }));
            Ok(())
        })
        .expect("merge");
        assert_eq!(value["model"], "x");
        assert_eq!(value["mcp"]["servers"]["other"]["type"], "remote");
        assert_eq!(value["mcp"]["servers"]["github"]["type"], "remote");
        assert_eq!(value["mcp"]["servers"]["github"]["url"], "http://127.0.0.1:7317/github");
        assert_eq!(value["mcp"]["servers"]["github"]["oauth"], false);
    }

    #[test]
    fn connecting_rewrites_a_stdio_entry_into_a_remote_one() {
        let text = format!(r#"{{"mcp":{{"servers":{{"3dmodel":{{"type":"local","command":["{OLD_EXE}","serve","3dmodel"],"environment":{{"A":"b"}},"disabled":true}}}}}}}}"#);
        // The closure's Ok is the merged result; an Err would have failed the merge.
        let (value, _) = merged(&text, |servers| register(servers, Part::Models, PORT)).expect("the legacy entry may be rewritten");
        let entry = &value["mcp"]["servers"]["3dmodel"];
        assert_eq!(entry["type"], "remote");
        assert_eq!(entry["url"], "http://127.0.0.1:7317/3dmodel");
        assert_eq!(entry["oauth"], false);
        // The stdio fields are gone, and the user's own flags survive.
        assert!(entry.get("command").is_none());
        assert!(entry.get("environment").is_none());
        assert_eq!(entry["disabled"], true);
    }

    #[test]
    fn connecting_keeps_the_v2_server_fields() {
        let mut servers = serde_json::from_value::<Map<String, Value>>(json!({
            "github": {
                "type": "remote",
                "url": "http://127.0.0.1:1/github",
                "oauth": false,
                "protocol": "legacy",
                "pool": false,
                "codemode": false,
                "timeout": { "execution": 600000 },
                "headers": { "X-Team": "platform" },
            }
        }))
        .expect("object");
        register(&mut servers, Part::GitHub, PORT).expect("a stale port is still ours");
        let entry = &servers["github"];
        // The endpoint is updated...
        assert_eq!(entry["url"], "http://127.0.0.1:7317/github");
        // ...and every V2 setting the user chose survives.
        assert_eq!(entry["protocol"], "legacy");
        assert_eq!(entry["pool"], false);
        assert_eq!(entry["codemode"], false);
        assert_eq!(entry["timeout"]["execution"], 600000);
        assert_eq!(entry["headers"]["X-Team"], "platform");
    }

    #[test]
    fn disconnecting_removes_only_our_entries() {
        let text = r#"{"mcp":{"servers":{"github":{"type":"remote","url":"http://127.0.0.1:7317/github"},"draw_image":{"type":"remote","url":"http://127.0.0.1:7317/draw_image"},"other":{"type":"remote","url":"https://example.com/mcp"}}}}"#;
        let (value, removed) = merged(text, |servers| {
            let mut removed = Vec::new();
            let part = Part::GitHub;
            if servers.get(part.id()).is_some_and(|entry| is_easy_mcp(entry, part)) && servers.remove(part.id()).is_some() {
                removed.push(part.id());
            }
            Ok(removed)
        })
        .expect("merge");
        assert_eq!(removed, vec!["github"]);
        assert!(value["mcp"]["servers"]["github"].is_null());
        assert_eq!(value["mcp"]["servers"]["draw_image"]["type"], "remote");
        assert_eq!(value["mcp"]["servers"]["other"]["type"], "remote");
    }

    #[test]
    fn a_foreign_server_with_our_name_is_not_ours() {
        let text = r#"{"mcp":{"servers":{"github":{"type":"remote","url":"https://api.githubcopilot.com/mcp/"}}}}"#;
        let value: Value = serde_json::from_str(text).expect("JSON");
        assert!(!value.pointer("/mcp/servers/github").is_some_and(|entry| is_easy_mcp(entry, Part::GitHub)));
    }

    #[test]
    fn only_the_exact_part_endpoint_is_connected() {
        assert!(is_ours(&json!({ "url": url(PORT, Part::GitHub) }), PORT, Part::GitHub));
        // The localhost spelling names the same loopback endpoint.
        assert!(is_ours(&json!({ "url": format!("http://localhost:{PORT}/github") }), PORT, Part::GitHub));
        // Another part, another port, a longer path or a foreign host is not this endpoint.
        assert!(!is_ours(&json!({ "url": url(PORT, Part::Models) }), PORT, Part::GitHub));
        assert!(!is_ours(&json!({ "url": url(PORT + 1, Part::GitHub) }), PORT, Part::GitHub));
        assert!(!is_ours(&json!({ "url": format!("{}/extra", url(PORT, Part::GitHub)) }), PORT, Part::GitHub));
        assert!(!is_ours(&json!({ "url": "https://api.githubcopilot.com/mcp/" }), PORT, Part::GitHub));
        assert!(!is_ours(&json!({}), PORT, Part::GitHub));
        // A stale port is still ours to update, but a foreign host is not.
        assert!(is_easy_mcp(&json!({ "url": "http://127.0.0.1:1/github" }), Part::GitHub));
        assert!(!is_easy_mcp(&json!({ "url": "https://api.githubcopilot.com/mcp/" }), Part::GitHub));
    }

    #[test]
    fn a_config_is_replaced_atomically() {
        let directory = scratch("atomic");
        let path = directory.join("opencode.json");
        std::fs::write(&path, "{}").expect("an existing config");
        write_atomically(&path, "{\"a\":1}\n").expect("the write");
        assert_eq!(std::fs::read_to_string(&path).expect("the config"), "{\"a\":1}\n");
        // No temp file is left behind.
        let leftovers: Vec<String> = std::fs::read_dir(&directory)
            .expect("the folder")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn project_configs_merge_in_documented_order() {
        let base = scratch("order");
        for dir in ["a", "a/b", "a/.opencode", "a/b/.opencode"] {
            std::fs::create_dir_all(base.join(dir)).expect("dir");
        }
        for file in ["a/opencode.json", "a/b/opencode.json", "a/.opencode/opencode.json", "a/b/.opencode/opencode.jsonc"] {
            std::fs::write(base.join(file), "{}").expect("config");
        }
        let names: Vec<String> = project_sources_in(&base.join("a/b"))
            .iter()
            .map(|source| source.path.strip_prefix(&base).expect("inside").to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            names,
            vec!["a/opencode.json", "a/b/opencode.json", "a/.opencode/opencode.json", "a/b/.opencode/opencode.jsonc"],
            "direct files farthest to closest, then .opencode files"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_highest_precedence_entry_wins() {
        let base = scratch("precedence");
        let project = base.join("project");
        std::fs::create_dir_all(project.join(".opencode")).expect("dir");
        let global = base.join("global/opencode.json");
        std::fs::create_dir_all(global.parent().expect("parent")).expect("dir");
        std::fs::write(&global, format!(r#"{{"mcp":{{"servers":{{"github":{{"type":"remote","url":"{}"}}}}}}}}"#, url(PORT, Part::GitHub))).expect("global");
        std::fs::write(project.join("opencode.json"), format!(r#"{{"mcp":{{"servers":{{"github":{{"type":"remote","url":"{}"}}}}}}}}"#, url(PORT + 1, Part::GitHub))).expect("project");
        // The closest .opencode config has the last word.
        std::fs::write(
            project.join(".opencode/opencode.jsonc"),
            format!("{{\n  // project override\n  \"mcp\": {{ \"servers\": {{ \"github\": {{ \"type\": \"remote\", \"url\": \"{}\" }} }} }}\n}}\n", url(PORT, Part::GitHub)),
        )
        .expect("dot config");
        let sources = sources_in(Some(global), &project, None);
        let statuses = statuses_in(PORT, &sources);
        assert_eq!(statuses.iter().find(|(part, _)| *part == Part::GitHub).map(|(_, connection)| connection.clone()), Some(Connection::Connected));
        // And without the .opencode file, the project entry overrides the global one.
        std::fs::remove_file(project.join(".opencode/opencode.jsonc")).expect("remove");
        let statuses = statuses_in(PORT, &sources_in(Some(base.join("global/opencode.json")), &project, None));
        assert!(matches!(
            statuses.iter().find(|(part, _)| *part == Part::GitHub).map(|(_, connection)| connection.clone()),
            Some(Connection::Elsewhere(_))
        ));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn connect_updates_the_entry_in_the_file_that_defines_it() {
        let base = scratch("connect");
        let project = base.join("project");
        std::fs::create_dir_all(&project).expect("dir");
        let global = base.join("global/opencode.json");
        std::fs::create_dir_all(global.parent().expect("parent")).expect("dir");
        std::fs::write(&global, format!(r#"{{"mcp":{{"servers":{{"github":{{"type":"remote","url":"{}"}}}}}}}}"#, url(2, Part::GitHub))).expect("global");
        let project_file = project.join("opencode.json");
        std::fs::write(&project_file, format!(r#"{{"mcp":{{"servers":{{"github":{{"type":"remote","url":"{}"}}}}}}}}"#, url(1, Part::GitHub))).expect("project");
        let sources = sources_in(Some(global.clone()), &project, None);
        connect_in(PORT, Some(Part::GitHub), Target::Auto, &sources, &project).expect("connect");
        // The project entry (which overrides the global one) was updated...
        let project_value = parse_jsonc(&std::fs::read_to_string(&project_file).expect("project")).expect("json");
        assert_eq!(project_value["mcp"]["servers"]["github"]["url"], url(PORT, Part::GitHub));
        // ...and the lower-precedence global entry was left alone.
        let global_value = parse_jsonc(&std::fs::read_to_string(&global).expect("global")).expect("json");
        assert_eq!(global_value["mcp"]["servers"]["github"]["url"], url(2, Part::GitHub));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn connect_refuses_a_foreign_entry() {
        let base = scratch("foreign");
        let project = base.join("project");
        std::fs::create_dir_all(&project).expect("dir");
        let global = base.join("global/opencode.json");
        std::fs::create_dir_all(global.parent().expect("parent")).expect("dir");
        std::fs::write(&global, r#"{"mcp":{"servers":{"github":{"type":"remote","url":"https://api.githubcopilot.com/mcp/"}}}}"#).expect("global");
        let sources = sources_in(Some(global), &project, None);
        let error = connect_in(PORT, Some(Part::GitHub), Target::Auto, &sources, &project).expect_err("foreign");
        assert!(error.contains("refusing to overwrite"), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn disconnect_removes_our_entries_from_every_file() {
        let base = scratch("disconnect");
        let project = base.join("project");
        std::fs::create_dir_all(&project).expect("dir");
        let global = base.join("global/opencode.json");
        std::fs::create_dir_all(global.parent().expect("parent")).expect("dir");
        let ours = format!(r#"{{"mcp":{{"servers":{{"github":{{"type":"remote","url":"{}"}},"other":{{"type":"remote","url":"https://example.com/mcp"}}}}}}}}"#, url(PORT, Part::GitHub));
        std::fs::write(&global, &ours).expect("global");
        std::fs::write(project.join("opencode.json"), &ours).expect("project");
        let sources = sources_in(Some(global.clone()), &project, None);
        disconnect_in(Some(Part::GitHub), Target::Auto, &sources, &project).expect("disconnect");
        let project_file = project.join("opencode.json");
        for path in [&global, &project_file] {
            let value = parse_jsonc(&std::fs::read_to_string(path).expect("config")).expect("json");
            assert!(value["mcp"]["servers"]["github"].is_null(), "{} still has it", path.display());
            assert_eq!(value["mcp"]["servers"]["other"]["type"], "remote", "{} lost a foreign entry", path.display());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_project_target_creates_the_nested_config() {
        let base = scratch("project-target");
        let project = base.join("project");
        std::fs::create_dir_all(&project).expect("dir");
        let sources = sources_in(None, &project, None);
        connect_in(PORT, Some(Part::Draw), Target::Project, &sources, &project).expect("connect");
        let value = parse_jsonc(&std::fs::read_to_string(project.join("opencode.json")).expect("created")).expect("json");
        assert_eq!(value["mcp"]["servers"]["draw_image"]["url"], url(PORT, Part::Draw));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn jsonc_comments_survive_editing() {
        let text = "{\n  // keep me\n  \"mcp\": {\n    \"servers\": {\n      // existing server\n      \"github\": { \"type\": \"remote\", \"url\": \"http://127.0.0.1:1/github\", \"disabled\": true, },\n    },\n  },\n}\n";
        let entry = json!({
            "type": "remote",
            "url": url(PORT, Part::GitHub),
            "oauth": false,
            "disabled": true,
            "protocol": "auto",
        });
        let edited = set_key(text, "github", &entry).expect("replace");
        assert!(edited.contains("// keep me"), "{edited}");
        assert!(edited.contains("// existing server"), "{edited}");
        let value = parse_jsonc(&edited).expect("still valid JSONC");
        assert_eq!(value["mcp"]["servers"]["github"]["url"], url(PORT, Part::GitHub));
        assert_eq!(value["mcp"]["servers"]["github"]["protocol"], "auto");
        // Inserting next to a commented member keeps the comments and the document valid.
        let added = set_key(&edited, "draw_image", &json!({ "type": "remote" })).expect("insert");
        assert!(added.contains("// existing server"), "{added}");
        let value = parse_jsonc(&added).expect("still valid JSONC");
        assert_eq!(value["mcp"]["servers"]["draw_image"]["type"], "remote");
        // Removal keeps the comments above, too.
        let removed = remove_key(&added, "github").expect("remove").expect("present");
        assert!(removed.contains("// keep me"), "{removed}");
        let value = parse_jsonc(&removed).expect("still valid JSONC");
        assert!(value["mcp"]["servers"]["github"].is_null());
    }

    #[test]
    fn creating_the_nested_path_keeps_the_file_valid() {
        let text = "{\n  // root comment\n  \"model\": \"x\",\n}\n";
        let with_path = ensure_object(text, &["mcp", "servers"]).expect("ensure");
        let edited = set_key(&with_path, "github", &json!({ "type": "remote" })).expect("set");
        let value = parse_jsonc(&edited).expect("valid JSONC");
        assert_eq!(value["model"], "x");
        assert_eq!(value["mcp"]["servers"]["github"]["type"], "remote");
        assert!(edited.contains("// root comment"), "{edited}");
    }

    #[test]
    fn an_empty_file_becomes_a_config() {
        let edited = set_key("", "github", &json!({ "type": "remote" })).expect("set");
        let value = parse_jsonc(&edited).expect("valid");
        assert_eq!(value["mcp"]["servers"]["github"]["type"], "remote");
    }

    /// The pure half of [`edit_file`], kept for the tests that only care about the merged value.
    fn merged<T>(text: &str, edit: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>) -> Result<(Value, T), String> {
        let mut value = parse_jsonc(text)?;
        let root = value.as_object_mut().ok_or("the config is not a JSON object")?;
        let mcp = root.entry("mcp").or_insert_with(|| json!({}));
        let mcp = mcp.as_object_mut().ok_or("`mcp` in the config is not an object")?;
        let servers = mcp.entry("servers").or_insert_with(|| json!({}));
        let servers = servers.as_object_mut().ok_or("`mcp.servers` in the config is not an object")?;
        let edited = edit(servers)?;
        Ok((value, edited))
    }
}
