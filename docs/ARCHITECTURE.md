# Architecture

Easy MCP is one binary with one long-running role: a terminal UI that hosts the MCP endpoint the agent connects to. This document describes how the pieces fit, how the parts are served, and what lives where.

## One binary, one role

| Command | Role |
| --- | --- |
| `easy-mcp` / `easy-mcp tui` | The terminal UI: sign-in, permissions, allowlist, limits, MCP parts, activity. While it is open it serves the MCP endpoint on localhost |
| `easy-mcp connect [part] [--project]` / `disconnect [part] [--project]` | Registers this TUI's endpoint in the OpenCode config that defines the entry (or the global one), or removes it - one entry per part, or all of them; `--project` targets the project config |

There is no `serve` command and no background server: the TUI is the server while it runs.

## Process model

An MCP client could start one server process per connection, which ends in a zoo of servers. Instead the client connects to the TUI over the network: each part is a remote MCP entry pointing at a path on the TUI's localhost port. No Easy MCP process exists per connection - one TUI (a second TUI shares its endpoint) serves them all.

```mermaid
flowchart LR
    subgraph client[MCP client - OpenCode]
        G[github entry]
        D[draw_image entry]
        M[3dmodel entry]
    end
    T[TUI<br/>HTTP endpoint 127.0.0.1:7317<br/>one path per part]
    G -->|POST /github| T
    D -->|POST /draw_image| T
    M -->|POST /3dmodel| T
```

The entries are remote servers, so OpenCode can also pool one connection across directories. When the TUI is closed there is no endpoint at all and the entries fail until it runs again - deliberately: the TUI is also where permissions and confirmations live, so the agent has no business running without it.

## Parts and providers

The catalog is split along two axes:

- a **provider** is a family of tools with one module under `providers/` - GitHub, Git, Images, 3D models - and owns each tool's schema and execution (the media providers delegate the implementation to the shared `media/` tree);
- a **part** is what the client connects to - `github`, `draw_image`, `3dmodel` - a slice of providers registered as its own MCP entry, so it can be enabled or disabled on its own.

`config.rs` holds both: every `ToolSpec` has a category, a category belongs to a provider, and a provider belongs to a part. Each part is served on its own path, and the agent never sees another part's tools on that connection; a call to one is answered as unknown.

## Local files

Media tools and `git_push` resolve their path arguments through `paths.rs`: relative paths against `workspace` (the home folder by default), while `allowedRoots` restricts access when it is configured. An empty `allowedRoots` means no folder restriction at all - absolute/global paths work anywhere - except that Easy MCP's own state folders are always refused, so a tool cannot rewrite `config.json` and widen its own permissions. The check resolves the longest existing prefix through the filesystem, so a symlink or junction cannot lead a write outside a root. A path named inside an imported file (a texture, a material library) may not leave that file's folder, and may not point into the state folders either.

## The HTTP endpoint

`http.rs` hosts the endpoint from the TUI at startup:

- **Address.** `127.0.0.1:<port>`, port `7317` unless `config.json` says otherwise. Loopback only: other machines cannot reach it. Like any localhost service it has no authentication - a local process could also read the config - and the OpenCode entry sets `oauth: false`, since there is no authorization server to talk to.
- **Browsers are refused.** A web page must not drive the tools: a `Host` that is not this loopback endpoint is `403` (DNS rebinding), a foreign `Origin` is `403`, and a body that is not `application/json` is `415` (a cross-site form cannot send that without a preflight we never allow).
- **Claiming the port.** A second TUI fails to bind and simply uses the first one's endpoint; both read the same config file. The bind is the lock.
- **Requests.** `POST /github`, `/draw_image` or `/3dmodel` carries one JSON-RPC request and gets a JSON answer (Streamable HTTP without SSE). A notification gets `202 Accepted`; `GET`/`DELETE` get `405`; an unknown path `404`; a malformed one `400`. Bodies may be `Content-Length` or chunked, `Expect: 100-continue` is answered, and a request is bounded in size (2 MiB), time (30 seconds), header count and connections.
- **Sessions.** One `mcp::Session` per part, shared by its connections: it names the part it serves and keeps no per-client state - `initialize` answers carry a `Mcp-Session-Id`, consent is tracked per waiting call (bound to a unique id and the full arguments), and the client's capabilities only affect presentation. A long tool call never blocks another request.

### Threads

| Process | Threads |
| --- | --- |
| TUI | Draw/input loop, HTTP accept loop, one thread per HTTP request, plus short-lived workers for the account check, About loading and OpenCode actions |

Shared state is limited to the rate-limit window, the audit log (a file, appended under a process-wide lock), the OTP and folder-access handshake files (shared with the TUI through the config folder), the consent prompt queue, and the endpoint's status line and connection counter - each synchronized.

### Lifecycle

- The endpoint lives exactly as long as the TUI process that hosts it.
- A second TUI binds nothing and uses the first; when the first closes, the second takes the port over on its next retry.

## MCP protocol layer

`mcp.rs` answers each request from a `Session`, in two eras:

- **Legacy** - the `initialize` handshake and plain JSON-RPC results.
- **Modern (2026-07-28)** - `server/discover`, per-request `_meta` carrying the protocol version and client capabilities, `resultType` on every result, cache hints on cacheable results.

Every request is answered from the same catalog: `tools/list`, `tools/call`, `resources/list`, `resources/read`, `ping`. Notifications are ignored; unknown methods get a JSON-RPC error; unsupported modern versions get `-32022` with the supported list.

Before a tool runs, `call_tool` applies the policy in order:

1. **Part** - a tool of another part is not this connection's to run and is answered as unknown.
2. **Rate limit** - calls per minute, shared by all sessions; checked first so a call that keeps asking the user is still bounded.
3. **Mode** (`read-only`, `standard`, `full`, `custom`) - a disabled tool is refused, unless permission requests are on, in which case the user is asked for that one call.
4. **Repository allowlist** - the repository a call would touch must be allowed.
5. **Admin confirmation** - when on, admin tools ask the user first (unless the user just approved the call on request). The question goes to the TUI that hosts the endpoint (`mcp::pending_consent`/`answer_consent`), showing the tool and its key arguments; the call waits up to two minutes for allow or deny. The MCP client can never approve its own call: client-supplied confirmation payloads and capabilities are ignored for authorization.

Every call outcome (ok, denied, error, requested) is appended to the audit log - an unknown tool is a protocol error, not a call - and the config is re-read on every request, so TUI changes apply immediately.

```mermaid
sequenceDiagram
    participant C as MCP client
    participant H as TUI HTTP endpoint
    participant G as provider (GitHub)
    C->>H: POST /github tools/call
    H->>H: part, rate limit, mode, allowlist, confirmation
    H->>G: REST call or git push
    G-->>H: result
    H-->>C: JSON-RPC response
```

## TUI

The TUI (`tui.rs`) is an ordinary foreground process: Dashboard, Permissions, Repos, Paths, Activity, Settings.

- **Dashboard** - account, mode, tool counts per provider, connected parts, endpoint address, quota, allowlist, limits, paths.
- **Permissions** - the catalog grouped provider, category, tool; Enter folds a group, Space toggles a line, `f` folds everything, and toggling switches to custom mode.
- **Repos** - the GitHub allowlist, with the repository About editor.
- **Paths** - the folders the media tools may touch (`allowedRoots`) and the `workspace` they resolve against.
- **Activity** - a navigable table of the audit log with a scrollable detail of each call.
- **Settings** - mode, rate limit, confirmation, requests, the MCP parts (Up/Down selects, `c`/Enter connects or disconnects the selected one in the OpenCode config), TOTP key, sign-in.
- `?` opens a help overlay with every key of the current tab.

When GitHub asks for a one-time code mid-call, the server writes `otp-request-<id>.json` into the config folder and waits up to two minutes; the TUI shows the prompt, the user enters or generates the code (from the saved TOTP key), and `otp-answer-<id>.json` unblocks the call. Both files are removed afterwards, and leftovers are cleaned up: an expired question, an answer whose question is gone.

## State on disk

| Path | Contents |
| --- | --- |
| `%APPDATA%\easy-mcp\config.json` (`~/.config/easy-mcp` elsewhere) | Mode, enabled tools, allowlist, rate limit, confirmation flags, port, media roots and workspace |
| `%APPDATA%\easy-mcp\audit.jsonl` | One JSON line per agent attempt |
| `%APPDATA%\easy-mcp\otp-request-<id>.json`, `otp-answer-<id>.json` | The two-factor handshake between the server and the TUI: the question (`id`, `at`, `reason`, `expires`) and the code (`id`, `code`) |
| OS keychain | The TOTP key (never a file) |
| git's credential helper (Git Credential Manager on Windows) | The GitHub sign-in token (never returned to the agent) |
| `~/.config/opencode/opencode.json(c)`, project `opencode.json(c)`/`.opencode/opencode.json(c)` | The `mcp.servers.<part>` remote entries `connect` writes (JSON or JSONC, comments kept); project files override the global one |

## Shutdown invariants

1. The endpoint lives only inside a TUI: no server process survives it.
2. At most one TUI serves the port; a second one uses the first's endpoint.
3. The TUI always restores the terminal - on quit, on error, and on panic (ratatui's panic hook).

## Modules

| File | Responsibility |
| --- | --- |
| `main.rs` | Command dispatch |
| `http.rs` | The localhost MCP endpoint the TUI hosts: routing, HTTP, one session per part |
| `mcp.rs` | MCP on one request: eras, part scope, tools, resources, policy, confirmations |
| `config.rs` | Settings file, tool catalog, parts, providers, modes and tiers |
| `providers/mod.rs` | Dispatch to the provider that owns a tool; shared argument helpers |
| `providers/github.rs` | The GitHub tools: schemas, execution, allowlist targets |
| `providers/git.rs` | The Git tools: push today, working-copy tools next |
| `providers/images.rs` | The Images provider: dispatches `draw_*` tools to `media` |
| `providers/models3d.rs` | The 3D models provider: dispatches `mesh_*` tools to `media` |
| `media/` | The media implementation ported from draw-mcp: raster drawing, meshes, IO, rendering, schemas |
| `paths.rs` | The local-path policy: workspace resolution, allowed roots, state folder, embedded references |
| `git.rs` | The git plumbing shared by the Git provider and the GitHub sign-in: quiet git, push, remote URLs |
| `github.rs` | Token from the credential store, REST with retries, uploads |
| `opencode.rs` | Reading and editing OpenCode's per-part MCP registration |
| `otp.rs` | The two-factor request/answer handshake |
| `totp.rs` | TOTP key storage and code generation |
| `audit.rs` | The JSONL audit log |
| `tui.rs` | The terminal interface |
