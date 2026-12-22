# Easy MCP

An MCP server (Rust) that gives an agent easy, permissioned access to its tools, plus a terminal
UI that decides what it may do. Its providers are GitHub and git, image drawing and editing, and
3D models. The GitHub token comes from `GITHUB_TOKEN` / `GH_TOKEN` when set, otherwise from the
sign-in git already keeps (Git Credential Manager on Windows) - it is never returned to the agent.

The TUI is the server: while it runs it serves the MCP endpoint on localhost, so the agent talks
to it directly and no `serve` process piles up. How the pieces fit - the endpoint, parts,
providers, threading - is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

![The TUI on the Permissions tab](docs/preview.png)

## Build

```
cargo build --release
```

The binary lands in `target/release/easy-mcp` (`easy-mcp.exe` on Windows).

One long-running role:

- `easy-mcp` (or `easy-mcp tui`) - the terminal interface for the sign-in, permissions,
  allowlist, limits and MCP parts. While it is open it serves the MCP endpoint on
  `http://127.0.0.1:7317` (one path per part; the port is `port` in `config.json`).

And the registration helpers:

- `easy-mcp connect [part] [--project]` / `easy-mcp disconnect [part] [--project]` - write or
  remove the remote MCP entries in OpenCode's config (no part = every part; `--project` uses the
  project config instead of the global one; the TUI's `c` key does the same for the effective
  config).

## Parts

The catalog is served in parts, each a separate MCP entry in the client, so one can be disabled
without the others:

| Part | Providers | Today |
| --- | --- | --- |
| `github` | GitHub, Git | repositories, pull requests, issues, releases, Actions, git push |
| `draw_image` | Images | image drawing and editing, pixel art, palettes, format conversion, inline previews |
| `3dmodel` | 3D models | mesh primitives and modelling, voxels, UVs and textures, renders, OBJ/STL/PLY/glTF/GLB/VOX export |

The agent connects to `POST /github`, `/draw_image` or `/3dmodel`; each entry only advertises its own
part's tools, and a tool of another part is refused even if the agent asks for it by name. The
TUI must be running for any of them - it is the server.

## The TUI

```
easy-mcp
```

| Tab | What it holds |
| --- | --- |
| Dashboard | Account, active mode, tool counts per provider, MCP parts connected, endpoint address, GitHub API quota left, allowlist, rate limit, paths |
| Permissions | Tools grouped by provider, then category (GitHub: Account, Reading, Pull requests, Issues, Releases, Repository admin, CI/CD; Git; Images: Canvas & pixels, Pixel art, Image editing, Analysis, Files; 3D models: Meshes, UV & textures, Voxels, Rendering, Model files); Enter folds a group, Space toggles a tool, a category or a provider, `f` folds everything, `m` cycles modes |
| Repos | The GitHub allowlist the agent may touch (empty = all); `a` adds, `d` removes, `e` edits the repository's About |
| Paths | Where relative paths resolve (`workspace`, defaults to the home folder) and which folders are allowed: `allowedRoots` empty = any folder is allowed (except Easy MCP's state folder); set roots to restrict access; `a` adds a root, `d` removes, `w` sets the workspace |
| Activity | The audit tail: every allowed, denied and failed call |
| Settings | Mode, rate limit, confirmation (`x`), permission requests (`p`), MCP parts (Up/Down, `c`/Enter), TOTP key (`k`/`d`), token change (`t`), sign-out (`l`), refresh (`r`) |

`?` opens a help overlay with every key of the current tab.

Modes are presets over the tool list:

- **read-only** - only tools that read (whoami, lists, PR details);
- **standard** (default) - read and write (push, open PR, comment);
- **full** - also admin (merge, close);
- **custom** - a hand-picked list; toggling any tool switches to it.

Everything lives in `%APPDATA%\easy-mcp\` (`~/.config/easy-mcp` elsewhere): `config.json`
edited by the TUI, `audit.jsonl` with one line per agent call (rotated to `audit.jsonl.1` at
4 MiB), the temporary folder-access grants and OTP handshake files, and `history/` with the
last versions of saved media files. The server re-reads the config on every call, so changes
apply to a running agent immediately. `config.json` and `audit.jsonl` from the pre-rename
`github-mcp` folder are copied over once, and both state folders are off-limits to the agent.

When GitHub asks for a **two-factor code** in the middle of a call, the TUI is the only place it
can be entered: the server writes the question to `otp-request-<id>.json` in the config folder
and waits up to two minutes, the TUI shows a prompt (`o` to enter it) and writes the code to
`otp-answer-<id>.json` (owner-only permissions: mode 0600 on Unix). Both files are removed when
the exchange ends; an expired question and an answer no one is waiting for are cleaned up too.
Save your TOTP key once (`k` in Settings - it goes to the OS keychain, never a config file; paste
either the bare base32 secret or a whole `otpauth://` URI, its digits/period are honored, SHA1
only) and Enter in that prompt
generates and sends the code, no phone needed; without a key, type the code by hand. The server's
git children are kept non-interactive on purpose: `GIT_TERMINAL_PROMPT=0` stops git from asking
on the terminal, `GCM_INTERACTIVE=never` stops Git Credential Manager from prompting, and
`GIT_SSH_COMMAND` gets `-o BatchMode=yes` (unless you set your own `GIT_SSH_COMMAND` or `GIT_SSH`)
so ssh cannot ask for a passphrase or a host key. A sign-in or one-time code therefore only
happens in the TUI.

## Register it in OpenCode

The easy way: press `c` in the TUI (on the Dashboard for every part, in Settings for the selected
one) or run `easy-mcp connect`. That writes one remote entry per part under `mcp.servers.<part>`
in the OpenCode config that already defines the entry - or in the global config
(`~/.config/opencode/opencode.json(c)`) when none does - with a `.bak` backup. Project configs
(`opencode.json(c)` and `.opencode/opencode.json(c)` from the working directory upward) take
precedence over the global one, so the entry is updated where OpenCode reads it; `--project`
targets the project config explicitly. Both JSON and JSONC are supported, and edits keep the
file's comments. OpenCode reloads config live; `easy-mcp disconnect` removes our entries from
every config file again.

By hand, in `opencode.json` (or `opencode.jsonc`):

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "github": {
        "type": "remote",
        "url": "http://127.0.0.1:7317/github",
        "oauth": false
      },
      "draw_image": {
        "type": "remote",
        "url": "http://127.0.0.1:7317/draw_image",
        "oauth": false
      },
      "3dmodel": {
        "type": "remote",
        "url": "http://127.0.0.1:7317/3dmodel",
        "oauth": false
      }
    }
  }
}
```

`oauth` is off because the endpoint is loopback-only and has no authorization server. Other V2
server fields (`protocol`, `pool`, `timeout`, `headers`, `codemode`, `disabled`) are left exactly
as you set them.

## Tools

Each tool belongs to a provider and a category; the tier says how much it can change.

| Provider | Tool | Tier | What it does |
| --- | --- | --- | --- |
| GitHub | `github_whoami` | read | Which account the stored sign-in belongs to. |
| GitHub | `github_list_pull_requests` | read | Lists a repository's pull requests. |
| GitHub | `github_get_pull_request` | read | One pull request: state, branches, author, mergeability. |
| GitHub | `github_list_issues` | read | Lists a repository's issues (pull requests filtered out). |
| GitHub | `github_list_branches` | read | Lists branches with their head commit. |
| GitHub | `github_list_workflow_runs` | read | Lists recent GitHub Actions runs. |
| GitHub | `github_get_file` | read | Reads one file of a repository, at any ref. |
| GitHub | `github_search_code` | read | Searches code inside one repository. |
| GitHub | `github_create_pull_request` | write | Opens a pull request; `head` may be `user:branch` for a fork. |
| GitHub | `github_comment` | write | Comments on an issue or pull request. |
| GitHub | `github_create_issue` | write | Opens an issue. |
| GitHub | `github_reply_to_review_comment` | write | Answers a pull request review comment. |
| GitHub | `github_merge_pull_request` | admin | Merges a pull request (merge/squash/rebase). |
| GitHub | `github_close_pull_request` | admin | Closes a pull request. |
| GitHub | `github_create_release` | admin | Publishes a release (draft/prerelease optional). |
| GitHub | `github_upload_release_asset` | admin | Attaches a local file to a release. |
| GitHub | `github_set_branch_protection` | admin | Protects a branch: required reviews, admin enforcement, linear history, force-push rules; existing required status checks are kept. |
| GitHub | `github_remove_branch_protection` | admin | Removes a branch's protection. |
| GitHub | `github_delete_branch` | admin | Deletes a branch. |
| GitHub | `github_get_repository` | read | One repository's settings and stats. |
| GitHub | `github_create_repository` | write | Creates a repository (private unless asked otherwise). |
| GitHub | `github_update_repository` | admin | Changes settings, visibility, archive state, features or the default branch. |
| GitHub | `github_set_repository_topics` | write | Replaces the repository's topics. |
| GitHub | `github_delete_repository` | admin | Deletes a repository. |
| GitHub | `github_list_workflows` | read | Lists a repository's Actions workflows. |
| GitHub | `github_get_workflow_run` | read | One workflow run with its jobs. |
| GitHub | `github_get_job_logs` | read | The tail of a job's log. |
| GitHub | `github_list_artifacts` | read | Lists a repository's workflow artifacts. |
| GitHub | `github_trigger_workflow` | write | Starts a workflow on a branch. |
| GitHub | `github_rerun_workflow` | write | Reruns a workflow run (optionally only its failed jobs). |
| GitHub | `github_cancel_workflow_run` | write | Cancels a running workflow. |
| Git | `git_push` | write | Pushes a branch with the system git; force only as `--force-with-lease`, never plain `--force`. |

Most list tools take `limit` (1-100, default 30) and `page`. The media providers add `draw_*` (images) and `mesh_*` (3D) tools, file tools included, documented by the server itself: read the `easy-mcp://docs/tools` resource, or the `easy-mcp://docs/pixel-art`, `easy-mcp://docs/3d` and `easy-mcp://palettes` guides. Media and git paths resolve relative paths against `workspace` (defaults to the home folder, not the exe folder), and `~` expands to the home folder. Global/absolute input and output paths work normally; when `allowedRoots` is empty there is no folder restriction except Easy MCP's own state folder, and setting `allowedRoots` limits access to those folders (`workspace_info` reports the effective policy). Media tools also take an optional `base` per call: a folder inside the allowed roots that this call's relative paths resolve against instead of the workspace.

Each call is checked against the part, the rate limit, the mode, the repository allowlist and -
for admin tools - confirmation before it runs, and recorded in the audit log.
A tool the mode disabled can still be **requested**: the agent asks, and the user allows that one
call or refuses (turn requests off with `p` in the TUI). With **confirmation** on (the TUI's `x`),
admin tools first ask the user in the TUI - the call waits until the user allows or denies it
(two minutes at most) - and only run if the user confirms. The client cannot approve its own call.

## Protocol notes

Dual-era: a 2026-07-28 client is served through `server/discover` and per-request `_meta`
(version and capabilities travel with every request; results carry `resultType`), while an
older client keeps the `initialize` handshake - which echoes the requested version when it is
supported and returns a `Mcp-Session-Id`. Tools and resources are the primitives
(`initialize`, `server/discover`, `ping`, `tools/list`, `tools/call`, `resources/list`,
`resources/read`); notifications are ignored, unknown methods get a JSON-RPC error, unsupported
modern versions a `-32022` with the supported list. Tool definitions carry `annotations`
(readOnly/destructive/idempotent/openWorld hints) and, where it makes sense, an
`outputSchema`; a result with structured data carries the matching `structuredContent`, and
inline images travel as MCP `image` content blocks. The endpoint takes Streamable HTTP requests
of at most 2 MiB within a 30-second request deadline, on at most 16 connections at once.

The agent's own documentation is exposed as resources: the tools reference
(`easy-mcp://docs/tools`) is generated from the same catalog and schemas the server answers with,
while `easy-mcp://docs/overview` and `easy-mcp://docs/config` explain the modes and the settings
file. The media providers add `easy-mcp://docs/pixel-art`, `easy-mcp://docs/3d` and
`easy-mcp://palettes`.

## License

GPL-3.0-only - see [LICENSE](LICENSE).
