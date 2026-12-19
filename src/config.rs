//! Shared settings: what the agent may do, where, and how often. The MCP server re-reads the file
//! on every tool call, so changes made in the TUI apply to a running agent session immediately.

use std::fmt;
use std::path::PathBuf;

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    ReadOnly,
    Standard,
    Full,
    Custom,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::ReadOnly, Mode::Standard, Mode::Full, Mode::Custom];

    pub fn id(self) -> &'static str {
        match self {
            Mode::ReadOnly => "read-only",
            Mode::Standard => "standard",
            Mode::Full => "full",
            Mode::Custom => "custom",
        }
    }

    pub fn from_id(id: &str) -> Mode {
        match id {
            "read-only" => Mode::ReadOnly,
            "full" => Mode::Full,
            "custom" => Mode::Custom,
            _ => Mode::Standard,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.id())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Read,
    Write,
    Admin,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Read => "read",
            Tier::Write => "write",
            Tier::Admin => "admin",
        }
    }
}

/// What a tool is for - the groups the TUI's permissions list and the docs are laid out in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Account,
    Reading,
    PullRequests,
    Issues,
    Releases,
    Repository,
    Actions,
    Git,
}

impl Category {
    pub const ALL: [Category; 8] = [
        Category::Account,
        Category::Reading,
        Category::PullRequests,
        Category::Issues,
        Category::Releases,
        Category::Repository,
        Category::Actions,
        Category::Git,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Account => "Account",
            Category::Reading => "Reading",
            Category::PullRequests => "Pull requests",
            Category::Issues => "Issues",
            Category::Releases => "Releases",
            Category::Repository => "Repository admin",
            Category::Actions => "CI/CD (Actions)",
            Category::Git => "Git",
        }
    }
}

/// One tool, and what a host needs to know to present it responsibly: how much it can change
/// (`tier`, `destructive`) and whether it only reads (`read_only`), can be repeated safely
/// (`idempotent`) or reaches outside this machine (`open_world`).
pub struct ToolSpec {
    pub category: Category,
    pub name: &'static str,
    pub tier: Tier,
    pub summary: &'static str,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    pub open_world: bool,
}

const fn tool(category: Category, name: &'static str, tier: Tier, summary: &'static str, destructive: bool, idempotent: bool) -> ToolSpec {
    ToolSpec { category, name, tier, summary, read_only: false, destructive, idempotent, open_world: true }
}

const fn read(category: Category, name: &'static str, summary: &'static str) -> ToolSpec {
    ToolSpec { category, name, tier: Tier::Read, summary, read_only: true, destructive: false, idempotent: true, open_world: true }
}

/// Every tool this server offers, and the least a mode must allow for it to run.
pub const TOOLS: &[ToolSpec] = &[
    read(Category::Account, "github_whoami", "which account the sign-in belongs to"),
    read(Category::Reading, "github_list_pull_requests", "list a repository's pull requests"),
    read(Category::Reading, "github_get_pull_request", "one pull request with its branches and state"),
    read(Category::Reading, "github_list_issues", "list a repository's issues"),
    read(Category::Reading, "github_list_branches", "list a repository's branches"),
    read(Category::Reading, "github_list_workflow_runs", "list recent GitHub Actions runs"),
    read(Category::Reading, "github_get_file", "read one file from a repository"),
    read(Category::Reading, "github_search_code", "search code inside one repository"),
    tool(Category::Git, "git_push", Tier::Write, "push a branch with the system git", false, false),
    tool(Category::PullRequests, "github_create_pull_request", Tier::Write, "open a pull request", false, false),
    tool(Category::PullRequests, "github_comment", Tier::Write, "comment on an issue or pull request", false, false),
    tool(Category::Issues, "github_create_issue", Tier::Write, "open an issue", false, false),
    tool(Category::PullRequests, "github_reply_to_review_comment", Tier::Write, "answer a pull request review comment", false, false),
    tool(Category::PullRequests, "github_merge_pull_request", Tier::Admin, "merge a pull request", true, false),
    tool(Category::PullRequests, "github_close_pull_request", Tier::Admin, "close a pull request", true, false),
    tool(Category::Releases, "github_create_release", Tier::Admin, "publish a release", true, false),
    tool(Category::Releases, "github_upload_release_asset", Tier::Write, "attach a file to a release", false, false),
    tool(Category::Repository, "github_set_branch_protection", Tier::Admin, "protect a branch: reviews, checks, force-push rules", true, true),
    tool(Category::Repository, "github_remove_branch_protection", Tier::Admin, "remove a branch's protection", true, true),
    tool(Category::Repository, "github_delete_branch", Tier::Admin, "delete a branch", true, true),
    read(Category::Repository, "github_get_repository", "one repository's settings and stats"),
    tool(Category::Repository, "github_create_repository", Tier::Write, "create a repository", false, false),
    tool(Category::Repository, "github_update_repository", Tier::Admin, "change a repository's settings, visibility or archive state", true, true),
    tool(Category::Repository, "github_set_repository_topics", Tier::Write, "replace a repository's topics", false, true),
    tool(Category::Repository, "github_delete_repository", Tier::Admin, "delete a repository", true, true),
    read(Category::Actions, "github_list_workflows", "list a repository's GitHub Actions workflows"),
    read(Category::Actions, "github_get_workflow_run", "one workflow run with its jobs"),
    read(Category::Actions, "github_get_job_logs", "the tail of a job's log"),
    read(Category::Actions, "github_list_artifacts", "list a repository's workflow artifacts"),
    tool(Category::Actions, "github_trigger_workflow", Tier::Write, "start a workflow on a branch", false, false),
    tool(Category::Actions, "github_rerun_workflow", Tier::Write, "rerun a workflow run (optionally only its failed jobs)", false, false),
    tool(Category::Actions, "github_cancel_workflow_run", Tier::Write, "cancel a running workflow", false, true),
];

pub fn tool_spec(name: &str) -> Option<&'static ToolSpec> {
    TOOLS.iter().find(|tool| tool.name == name)
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    /// The tools the agent may call; authoritative only in custom mode.
    pub enabled: Vec<String>,
    /// Repositories (`owner/repo`) the agent may touch; empty means all of them.
    pub allowed_repos: Vec<String>,
    pub rate_limit_per_minute: u32,
    /// Ask the user (through the MCP client) before admin tools run.
    pub confirm_admin: bool,
    /// Let the agent ask for a tool its mode disabled - the user decides per call.
    pub allow_requests: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { mode: Mode::Standard, enabled: Vec::new(), allowed_repos: Vec::new(), rate_limit_per_minute: 30, confirm_admin: true, allow_requests: true }
    }
}

impl Config {
    pub fn allows(&self, name: &str, tier: Tier) -> bool {
        match self.mode {
            Mode::ReadOnly => tier == Tier::Read,
            Mode::Standard => tier != Tier::Admin,
            Mode::Full => true,
            Mode::Custom => self.enabled.iter().any(|tool| tool == name),
        }
    }

    /// Every tool a mode enables, in catalog order - what the TUI toggles start from.
    pub fn preset(mode: Mode) -> Vec<String> {
        TOOLS
            .iter()
            .filter(|tool| match mode {
                Mode::ReadOnly => tool.tier == Tier::Read,
                Mode::Standard => tool.tier != Tier::Admin,
                Mode::Full => true,
                Mode::Custom => false,
            })
            .map(|tool| tool.name.to_string())
            .collect()
    }

    /// The tools allowed right now, for the TUI to toggle as one set.
    pub fn effective(&self) -> Vec<String> {
        TOOLS.iter().filter(|tool| self.allows(tool.name, tool.tier)).map(|tool| tool.name.to_string()).collect()
    }

    pub fn repo_allowed(&self, repo: &str) -> bool {
        self.allowed_repos.is_empty() || self.allowed_repos.iter().any(|allowed| allowed.eq_ignore_ascii_case(repo))
    }

    pub fn from_json(value: &Value) -> Config {
        let strings = |key: &str| -> Vec<String> {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default()
        };
        Config {
            mode: Mode::from_id(value.get("mode").and_then(Value::as_str).unwrap_or("standard")),
            enabled: strings("enabled"),
            allowed_repos: strings("allowedRepos"),
            rate_limit_per_minute: value
                .get("rateLimitPerMinute")
                .and_then(Value::as_u64)
                .map(|limit| limit.clamp(1, 600) as u32)
                .unwrap_or(30),
            confirm_admin: value.get("confirmAdmin").and_then(Value::as_bool).unwrap_or(true),
            allow_requests: value.get("allowRequests").and_then(Value::as_bool).unwrap_or(true),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode.id(),
            "enabled": self.enabled,
            "allowedRepos": self.allowed_repos,
            "rateLimitPerMinute": self.rate_limit_per_minute,
            "confirmAdmin": self.confirm_admin,
            "allowRequests": self.allow_requests,
        })
    }
}

/// `%APPDATA%\github-mcp` on Windows, `~/.config/github-mcp` elsewhere.
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("github-mcp")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// Missing or unreadable file: the defaults, which allow read and write but no admin actions.
pub fn load() -> Config {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|value| Config::from_json(&value))
        .unwrap_or_default()
}

pub fn save(config: &Config) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&config.to_json()).map_err(|error| error.to_string())?;
    std::fs::write(&path, text + "\n").map_err(|error| format!("could not write {}: {error}", path.display()))
}
