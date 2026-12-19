# github-mcp

A stdio MCP server (Rust) that lets an agent work with GitHub, plus a terminal UI that decides
what it may do. The token comes from `GITHUB_TOKEN` / `GH_TOKEN` when set, otherwise from the
sign-in git already keeps (Git Credential Manager on Windows) - it is never returned to the agent.

![The TUI on the Permissions tab](docs/preview.png)

## Build

```
cargo build --release
```

The binary lands in `target/release/github-mcp` (`github-mcp.exe` on Windows).

Two roles from one binary:

- `github-mcp` (or `github-mcp tui`) - the terminal interface for the sign-in, permissions,
  allowlist and limits;
- `github-mcp serve` - the MCP server on stdin/stdout (what a client starts; `connect` registers
  it with `serve`);
- `github-mcp tray` - a notification-area icon (Windows) with "Open TUI" and "Quit" - the TUI's
  Settings can start it detached, so it outlives the terminal;
- `github-mcp connect` / `github-mcp disconnect` - register this binary in OpenCode's global
  config, or take it out again (the TUI's `c` key does the same).

## The TUI

```
github-mcp
```

| Tab | What it holds |
| --- | --- |
| Dashboard | Account, active mode, OpenCode connection, GitHub API quota left, allowlist size, rate limit, paths |
| Permissions | Tools grouped by category (Account, Reading, Pull requests, Issues, Releases, Repository admin, Git); Space toggles a tool or a whole category, `m` cycles modes |
| Repos | The allowlist the agent may touch (empty = all); `a` adds, `d` removes |
| Activity | The audit tail: every allowed, denied and failed call |
| Running | The other github-mcp processes (MCP servers, TUIs, trays) - `k` stops the selected one, even a detached daemon |
| Settings | Mode, rate limit, confirmation (`x`), permission requests (`p`), TOTP key (`k`/`d`), OpenCode connect (`c`), tray (`y`), token change (`t`), sign-out (`l`), refresh (`r`) |

Modes are presets over the tool list:

- **read-only** - only tools that read (whoami, lists, PR details);
- **standard** (default) - read and write (push, open PR, comment);
- **full** - also admin (merge, close);
- **custom** - a hand-picked list; toggling any tool switches to it.

Everything lives in `%APPDATA%\github-mcp\` (`~/.config/github-mcp` elsewhere): `config.json`
edited by the TUI, and `audit.jsonl` with one line per agent call. The server re-reads the config
on every call, so changes apply to a running agent immediately.

When GitHub asks for a **two-factor code** in the middle of a call, the TUI is the only place it
can be entered: the server leaves the question in the config folder, the TUI shows a prompt (`o`
to enter it) and passes the code back to the waiting call. Save your TOTP key once (`k` in
Settings - it goes to the OS keychain, never a config file; paste either the bare base32 secret or
a whole `otpauth://` URI, its digits/period are honored, SHA1 only) and Enter in that prompt
generates and sends the code, no phone needed; without a key, type the code by hand. The server's
git children are kept non-interactive on purpose (`GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`),
so neither git nor the credential manager can open a prompt of its own outside the TUI.

## Register it in OpenCode

The easy way: press `c` in the TUI (or run `github-mcp connect`). That writes the server into
OpenCode's global config (`~/.config/opencode/opencode.json`, under `mcp.servers.github`) - via the
`opencode` CLI when it is installed, otherwise by editing the JSON directly (a `.bak` backup is
kept). OpenCode reloads config live; `github-mcp disconnect` removes it again.

By hand, in `opencode.json`:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "github": {
        "type": "local",
        "command": ["D:/Table/BackupFile/Sync/development/Projects/github_mcp/target/release/github-mcp.exe", "serve"]
      }
    }
  }
}
```

## Tools

| Tool | Tier | What it does |
| --- | --- | --- |
| `github_whoami` | read | Which account the stored sign-in belongs to. |
| `github_list_pull_requests` | read | Lists a repository's pull requests. |
| `github_get_pull_request` | read | One pull request: state, branches, author, mergeability. |
| `github_list_issues` | read | Lists a repository's issues (pull requests filtered out). |
| `github_list_branches` | read | Lists branches with their head commit. |
| `github_list_workflow_runs` | read | Lists recent GitHub Actions runs. |
| `github_get_file` | read | Reads one file of a repository, at any ref. |
| `github_search_code` | read | Searches code inside one repository. |
| `git_push` | write | Pushes a branch with the system git; force only as `--force-with-lease`, never plain `--force`. |
| `github_create_pull_request` | write | Opens a pull request; `head` may be `user:branch` for a fork. |
| `github_comment` | write | Comments on an issue or pull request. |
| `github_create_issue` | write | Opens an issue. |
| `github_reply_to_review_comment` | write | Answers a pull request review comment. |
| `github_merge_pull_request` | admin | Merges a pull request (merge/squash/rebase). |
| `github_close_pull_request` | admin | Closes a pull request. |
| `github_create_release` | admin | Publishes a release (draft/prerelease optional). |
| `github_upload_release_asset` | write | Attaches a local file to a release. |
| `github_set_branch_protection` | admin | Protects a branch: required reviews, admin enforcement, linear history, force-push rules. |
| `github_remove_branch_protection` | admin | Removes a branch's protection. |
| `github_delete_branch` | admin | Deletes a branch. |
| `github_get_repository` | read | One repository's settings and stats. |
| `github_create_repository` | write | Creates a repository (private unless asked otherwise). |
| `github_update_repository` | admin | Changes settings, visibility, archive state, features or the default branch. |
| `github_set_repository_topics` | write | Replaces the repository's topics. |
| `github_delete_repository` | admin | Deletes a repository. |

List tools take `limit` (1-100, default 30) and `page`. Each call is checked against the mode, the
repository allowlist and the rate limit before it runs, and recorded in the audit log. A tool the
mode disabled can still be **requested**: the agent asks, and the user allows that one call or
refuses (turn requests off with `p` in the TUI). With **confirmation** on (the TUI's `x`), admin
tools first ask the user through the client - a legacy client gets an `elicitation/create`
question, a 2026-07-28 client an `input_required` result it retries with the answer - and only run
if the user confirms.

## Protocol notes

Dual-era: a 2026-07-28 client is served through `server/discover` and per-request `_meta`
(version and capabilities travel with every request; results carry `resultType`), while an
older client keeps the `initialize` handshake. Tools and resources are the primitives
(`initialize`, `server/discover`, `ping`, `tools/list`, `tools/call`, `resources/list`,
`resources/read`); notifications are ignored, unknown methods get a JSON-RPC error, unsupported
modern versions a `-32022` with the supported list. Tool results carry `annotations`
(readOnly/destructive/idempotent/openWorld hints) and, where it makes sense, an
`outputSchema` with matching `structuredContent`.

The agent's own documentation is exposed as resources, generated from the same catalog the
server answers with: `github-mcp://docs/overview`, `github-mcp://docs/tools` and
`github-mcp://docs/config`.

## License

GPL-3.0-only - see [LICENSE](LICENSE).
