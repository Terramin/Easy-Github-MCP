//! The terminal UI: sign-in, what the agent may do, where, and how often. It edits the same
//! config the MCP server reads on every call, so changes apply to a running agent immediately.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Gauge, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use crate::audit::{self, AuditEntry};
use crate::config::{self, Category, Config, Mode, Part, Provider, Tier, TOOLS};
use crate::github;
use crate::opencode::{self, Connection};

// The app's own palette (see the hibiki renderer's globals.css), so the TUI reads as part of it.
const ACCENT: Color = Color::Rgb(244, 114, 182);
const MUTED: Color = Color::Rgb(113, 113, 122);
const FRAME: Color = Color::Rgb(63, 63, 70);
const READ: Color = Color::Rgb(103, 232, 249);
const WRITE: Color = Color::Rgb(253, 224, 71);
const ADMIN: Color = Color::Rgb(251, 113, 133);
const OK: Color = Color::Rgb(52, 211, 153);
const WARN: Color = Color::Rgb(250, 204, 21);
const BAD: Color = Color::Rgb(248, 113, 113);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Permissions,
    Repos,
    Paths,
    Activity,
    Settings,
}

impl Tab {
    const ALL: [Tab; 6] = [Tab::Dashboard, Tab::Permissions, Tab::Repos, Tab::Paths, Tab::Activity, Tab::Settings];

    fn title(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dashboard",
            Tab::Permissions => "Permissions",
            Tab::Repos => "Repos",
            Tab::Paths => "Paths",
            Tab::Activity => "Activity",
            Tab::Settings => "Settings",
        }
    }
}

/// Which half of the Activity tab takes the arrow keys: the table of calls, or the detail of
/// the selected one (Enter switches).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivityFocus {
    Table,
    Detail,
}

/// The detail pane under the table: its height, and what is visible inside its border.
const ACTIVITY_DETAIL_HEIGHT: u16 = 6;
const ACTIVITY_DETAIL_LINES: usize = ACTIVITY_DETAIL_HEIGHT as usize - 2;

/// A destructive action waiting for its second key press: removing the last repository or root
/// widens access, and clearing the history or forgetting the TOTP key loses something for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Confirm {
    RemoveLastRepo,
    RemoveLastRoot,
    ClearActivity,
    ForgetTotp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Token,
    Repo,
    /// A folder the media tools may write to (`allowedRoots`).
    Root,
    /// The base folder for relative media paths.
    Workspace,
    /// A GitHub one-time code, asked for by the MCP server mid-call (see otp).
    Otp,
    /// The base32 TOTP secret (see totp).
    Totp,
}

/// One line of the permissions list: a provider header, a category header, or a tool.
#[derive(Clone, Copy)]
enum PermissionRow {
    Provider(Provider),
    Category(Category),
    Tool(&'static config::ToolSpec),
}

struct InputField {
    kind: InputKind,
    text: String,
    /// For a one-time code: the request it was opened for, so a code typed for an expired one
    /// is never sent as the answer to a newer one.
    for_request: Option<String>,
}

impl InputField {
    fn new(kind: InputKind, text: impl Into<String>) -> InputField {
        InputField { kind, text: text.into(), for_request: None }
    }

    fn for_otp(request: &crate::otp::Request) -> InputField {
        InputField { kind: InputKind::Otp, text: String::new(), for_request: Some(request.id.clone()) }
    }
}

/// The About of one repository - description, homepage, topics - edited in place on the Repos tab.
struct AboutEditor {
    repo: String,
    /// Description, homepage, topics (comma separated).
    fields: [String; 3],
    active: usize,
    loading: bool,
}

struct App {
    tab: Tab,
    config: Config,
    account: Option<String>,
    rate: Option<String>,
    account_rx: Option<Receiver<Result<AccountUpdate, String>>>,
    /// Each MCP part and how it stands in OpenCode's config; the Settings tab selects among
    /// them and `c` connects or disconnects the selected one.
    parts: Vec<(Part, Connection)>,
    action_rx: Option<Receiver<Result<String, String>>>,
    selected: usize,
    input: Option<InputField>,
    activity: Vec<AuditEntry>,
    activity_at: Instant,
    activity_focus: ActivityFocus,
    activity_detail_scroll: u16,
    /// The repository About being edited (Repos tab), and the load in flight.
    about: Option<AboutEditor>,
    about_rx: Option<Receiver<Result<[String; 3], String>>>,
    /// A server waiting for a two-factor code (see otp).
    otp: Option<crate::otp::Request>,
    /// A folder access request waiting for an answer (see media::access).
    access: Option<crate::media::access::Request>,
    /// How many minutes `y` grants to an access request.
    access_minutes: u64,
    /// A consent question from the MCP server (see mcp::pending_consent).
    consent: Option<crate::mcp::ConsentPrompt>,
    /// The sign-out runs git on a worker (a credential helper can stall).
    logout_rx: Option<Receiver<Result<String, String>>>,
    /// The stored TOTP key, if any - then the code for a waiting call is generated here.
    totp: Option<crate::totp::Key>,
    /// Groups folded in the Permissions tab; empty means everything is expanded.
    folded_providers: Vec<Provider>,
    folded_categories: Vec<Category>,
    /// The Help overlay is open.
    help: bool,
    /// A destructive action that was asked about and waits for the same key again.
    confirm: Option<Confirm>,
    status: String,
    quit: bool,
}

/// What the background sign-in check brings back: who we are, and the API quota left.
struct AccountUpdate {
    account: String,
    rate: Option<String>,
}

impl App {
    fn new() -> App {
        let config = config::load();
        // A config that could not be read or parsed leaves the app restricted: say why, so the
        // user does not mistake it for the saved settings.
        let problem = config
            .problem()
            .map(|reason| format!("config problem: {reason} - running with restricted settings"))
            .unwrap_or_default();
        let mut app = App {
            tab: Tab::Dashboard,
            parts: opencode::statuses(config.port),
            config,
            account: None,
            rate: None,
            account_rx: None,
            action_rx: None,
            selected: 0,
            input: None,
            activity: audit::tail(200),
            activity_at: Instant::now(),
            activity_focus: ActivityFocus::Table,
            activity_detail_scroll: 0,
            about: None,
            about_rx: None,
            otp: None,
            access: None,
            access_minutes: crate::media::access::DEFAULT_MINUTES,
            consent: None,
            logout_rx: None,
            totp: crate::totp::stored(),
            folded_providers: Vec::new(),
            folded_categories: Vec::new(),
            help: false,
            confirm: None,
            status: problem,
            quit: false,
        };
        app.refresh_account();
        app
    }

    /// The two-step pattern for destructive keys: the first press asks and returns false, a
    /// second press of the same action goes ahead. Any other key drops the question
    /// (see `handle_key`), so it never lingers into an unrelated action.
    fn confirmed(&mut self, action: Confirm, question: &str) -> bool {
        if self.confirm == Some(action) {
            self.confirm = None;
            true
        } else {
            self.confirm = Some(action);
            self.status = question.into();
            false
        }
    }

    /// The account check is a network round-trip; keep it off the draw loop.
    fn refresh_account(&mut self) {
        self.account = None;
        self.rate = None;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = github::whoami().map(|login| {
                let rate = github::rate_limit().ok().map(|rate| format!("{} of {} left, resets {}", rate.remaining, rate.limit, rate.reset));
                AccountUpdate { account: format!("signed in as {login}{}", account_source()), rate }
            });
            let _ = sender.send(result);
        });
        self.account_rx = Some(receiver);
    }

    fn poll_account(&mut self) {
        let Some(receiver) = self.account_rx.take() else { return };
        match receiver.try_recv() {
            Ok(Ok(update)) => {
                self.account = Some(update.account);
                self.rate = update.rate;
            }
            Ok(Err(message)) => {
                self.account = Some(format!("not signed in ({message})"));
                self.rate = Some("no quota without a sign-in".into());
            }
            Err(TryRecvError::Empty) => self.account_rx = Some(receiver),
            // The worker died without sending: say so instead of "checking..." forever.
            Err(TryRecvError::Disconnected) => {
                self.account = Some("the sign-in check ended without a result".into());
                self.rate = Some("the quota check ended without a result".into());
            }
        }
    }

    fn list_len(&self) -> usize {
        match self.tab {
            Tab::Permissions => self.permission_rows().len(),
            Tab::Repos => self.config.allowed_repos.len(),
            Tab::Paths => self.config.allowed_roots.len(),
            Tab::Activity => self.activity.len(),
            Tab::Settings => self.parts.len(),
            _ => 0,
        }
    }

    /// The Permissions tree, honoring what is folded: a provider header is always shown, its
    /// categories and tools only when it is open, and a category's tools only when it is open.
    fn permission_rows(&self) -> Vec<PermissionRow> {
        let mut rows = Vec::new();
        for provider in Provider::ALL {
            rows.push(PermissionRow::Provider(provider));
            if self.folded_providers.contains(&provider) {
                continue;
            }
            for category in provider.categories() {
                rows.push(PermissionRow::Category(category));
                if self.folded_categories.contains(&category) {
                    continue;
                }
                rows.extend(TOOLS.iter().filter(|tool| tool.category == category).map(PermissionRow::Tool));
            }
        }
        rows
    }

    /// Enter on a group line opens or closes it; on a tool it toggles the tool, like Space.
    fn fold_selected(&mut self) {
        match self.permission_rows().get(self.selected) {
            Some(PermissionRow::Provider(provider)) => {
                if let Some(index) = self.folded_providers.iter().position(|folded| folded == provider) {
                    self.folded_providers.remove(index);
                } else {
                    self.folded_providers.push(*provider);
                }
            }
            Some(PermissionRow::Category(category)) => {
                if let Some(index) = self.folded_categories.iter().position(|folded| folded == category) {
                    self.folded_categories.remove(index);
                } else {
                    self.folded_categories.push(*category);
                }
            }
            Some(PermissionRow::Tool(_)) => self.toggle_permission(),
            None => {}
        }
    }

    /// `f` on the Permissions tab: fold everything, or open everything when it already is.
    fn fold_all(&mut self) {
        let everything_folded = self.folded_providers.len() == Provider::ALL.len()
            && self.folded_categories.len() == Category::ALL.len();
        self.folded_providers = if everything_folded { Vec::new() } else { Provider::ALL.to_vec() };
        self.folded_categories = if everything_folded { Vec::new() } else { Category::ALL.to_vec() };
        self.selected = self.selected.min(self.permission_rows().len().saturating_sub(1));
    }

    /// The activity entry under the cursor: the list is shown newest first.
    fn selected_entry(&self) -> Option<&AuditEntry> {
        self.activity.iter().rev().nth(self.selected)
    }

    /// Keeps the selection on the same entry while new calls arrive, and drops the detail
    /// scroll when the entry under it changed.
    fn refresh_activity(&mut self) {
        let selected = self.selected_entry().cloned();
        self.activity = audit::tail(200);
        self.activity_at = Instant::now();
        self.selected = selected
            .clone()
            .and_then(|entry| self.activity.iter().rev().position(|candidate| *candidate == entry))
            .unwrap_or_else(|| self.selected.min(self.activity.len().saturating_sub(1)));
        if self.selected_entry().cloned() != selected {
            self.activity_detail_scroll = 0;
        }
    }

    /// The activity's detail wraps inside the tab panel and the detail border, so it is four
    /// columns narrower than the frame; the handler needs the same width the drawing uses.
    fn activity_wrap_width(frame_width: u16) -> usize {
        frame_width.saturating_sub(4) as usize
    }

    /// How far the selected entry's detail can be scrolled before its last line is at the top.
    /// The height comes from the Paragraph widget itself, so it matches what is drawn exactly.
    fn activity_detail_max(&self, frame_width: u16) -> usize {
        let width = Self::activity_wrap_width(frame_width) as u16;
        self.selected_entry()
            .map(|entry| {
                Paragraph::new(sanitized(&entry.detail))
                    .wrap(Wrap { trim: false })
                    .line_count(width)
                    .saturating_sub(ACTIVITY_DETAIL_LINES)
            })
            .unwrap_or(0)
    }

    /// Up/Down (or PageUp/PageDown) in the Activity tab: moves the table's selection, or
    /// scrolls the selected detail when it has the focus.
    fn scroll_activity(&mut self, delta: isize, page: bool, frame_width: u16) {
        match self.activity_focus {
            ActivityFocus::Table => {
                self.move_selection(delta * if page { 10 } else { 1 });
                self.activity_detail_scroll = 0;
            }
            ActivityFocus::Detail => {
                let step = if page { ACTIVITY_DETAIL_LINES } else { 1 } as isize;
                let max = self.activity_detail_max(frame_width) as isize;
                self.activity_detail_scroll = (self.activity_detail_scroll as isize + delta * step).clamp(0, max) as u16;
            }
        }
    }

    /// Home/End in the Activity tab: the first or last row, or the top or bottom of the detail.
    fn activity_edge(&mut self, end: bool, frame_width: u16) {
        match self.activity_focus {
            ActivityFocus::Table => self.selected = if end { self.activity.len().saturating_sub(1) } else { 0 },
            ActivityFocus::Detail => self.activity_detail_scroll = if end { self.activity_detail_max(frame_width) as u16 } else { 0 },
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.list_len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = ((self.selected as isize + delta).clamp(0, len as isize - 1)) as usize;
    }

    fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.selected = 0;
        self.activity_focus = ActivityFocus::Table;
        self.activity_detail_scroll = 0;
    }

    /// Loads one repository's About for editing, from the Repos tab's selection.
    fn start_about_editor(&mut self) {
        let Some(repo) = self.config.allowed_repos.get(self.selected).cloned() else {
            self.status = "add a repository first".into();
            return;
        };
        let Some((owner, name)) = repo.split_once('/').map(|(owner, name)| (owner.to_string(), name.to_string())) else {
            self.status = format!("{repo} is not owner/repo");
            return;
        };
        self.about = Some(AboutEditor { repo, fields: std::array::from_fn(|_| String::new()), active: 0, loading: true });
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| {
                let token = github::token()?;
                let value = github::api(&token, "GET", &format!("/repos/{owner}/{name}"), None)?;
                let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_string();
                let topics = value
                    .get("topics")
                    .and_then(serde_json::Value::as_array)
                    .map(|items| items.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                Ok([text("description"), text("homepage"), topics])
            })();
            let _ = sender.send(result);
        });
        self.about_rx = Some(receiver);
    }

    fn poll_about(&mut self) {
        let Some(receiver) = self.about_rx.take() else { return };
        match receiver.try_recv() {
            Ok(Ok(values)) => {
                if let Some(about) = &mut self.about {
                    about.fields = values;
                    about.loading = false;
                }
            }
            Ok(Err(error)) => {
                self.status = error;
                self.about = None;
            }
            Err(TryRecvError::Empty) => self.about_rx = Some(receiver),
            // The worker died without sending: stop the "loading..." state instead of
            // leaving the editor stuck in it forever.
            Err(TryRecvError::Disconnected) => {
                if let Some(about) = &mut self.about {
                    about.loading = false;
                }
                self.status = "the About load ended without a result".into();
            }
        }
    }

    /// Writes the edited About back: description and homepage on the repository, topics on
    /// theirs (it is a separate endpoint).
    fn save_about(&mut self) {
        // One action at a time: a second would drop the first's receiver (and its result).
        if self.action_rx.is_some() {
            self.status = "waiting for the previous action to finish".into();
            return;
        }
        let Some(about) = self.about.take() else { return };
        let Some((owner, name)) = about.repo.split_once('/').map(|(owner, name)| (owner.to_string(), name.to_string())) else { return };
        let [description, homepage, topics] = about.fields;
        let topics: Vec<String> = topics.split(',').map(str::trim).filter(|topic| !topic.is_empty()).map(str::to_string).collect();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| {
                let token = github::token()?;
                github::api(&token, "PATCH", &format!("/repos/{owner}/{name}"), Some(serde_json::json!({ "description": description, "homepage": homepage })))?;
                github::api(&token, "PUT", &format!("/repos/{owner}/{name}/topics"), Some(serde_json::json!({ "names": topics })))?;
                Ok(format!("About of {owner}/{name} saved"))
            })();
            let _ = sender.send(result);
        });
        self.action_rx = Some(receiver);
        self.status = "saving the About...".into();
    }

    fn save(&mut self) {
        if let Err(error) = config::save(&self.config) {
            self.status = error;
        }
    }

    /// A mode is a preset over the tool list; custom is the list itself, so toggling anything
    /// starts from what the preset allowed and continues as a hand-picked set.
    fn cycle_mode(&mut self) {
        let index = Mode::ALL.iter().position(|mode| *mode == self.config.mode).unwrap_or(0);
        let next = Mode::ALL[(index + 1) % Mode::ALL.len()];
        if next == Mode::Custom && self.config.enabled.is_empty() {
            self.config.enabled = Config::preset(self.config.mode);
        }
        if next != Mode::Custom {
            self.config.enabled = Config::preset(next);
        }
        self.config.mode = next;
        self.status = format!("mode: {next}");
        self.save();
    }

    /// Toggles the selected line: one tool, or every tool of a category or provider at once.
    /// Either way the mode becomes custom, since the result is a hand-picked list - but a group
    /// toggle never grants more than the current mode allowed, and says how many it left out.
    fn toggle_permission(&mut self) {
        let rows = self.permission_rows();
        let Some(row) = rows.get(self.selected) else { return };
        let previous = self.config.mode;
        let mut enabled = self.config.effective();
        let (label, members, turn_on, group) = match row {
            PermissionRow::Tool(tool) => {
                let turn_on = !enabled.iter().any(|name| name.as_str() == tool.name);
                (tool.name.to_string(), vec![*tool], turn_on, false)
            }
            PermissionRow::Category(category) => {
                let members: Vec<&'static config::ToolSpec> = TOOLS.iter().filter(|tool| tool.category == *category).collect();
                let all_on = members.iter().all(|tool| enabled.iter().any(|enabled| enabled.as_str() == tool.name));
                (category.label().to_string(), members, !all_on, true)
            }
            PermissionRow::Provider(provider) => {
                let members: Vec<&'static config::ToolSpec> = TOOLS.iter().filter(|tool| tool.provider() == *provider).collect();
                if members.is_empty() {
                    self.status = format!("{} has no tools yet", provider.label());
                    return;
                }
                let all_on = members.iter().all(|tool| enabled.iter().any(|enabled| enabled.as_str() == tool.name));
                (provider.label().to_string(), members, !all_on, true)
            }
        };
        let mut skipped = 0;
        if turn_on {
            let (allowed, left_out) = if group {
                group_on(previous, &members)
            } else {
                (members.iter().map(|tool| tool.name).collect::<Vec<_>>(), 0)
            };
            skipped = left_out;
            for name in allowed {
                if !enabled.iter().any(|enabled| enabled.as_str() == name) {
                    enabled.push(name.to_string());
                }
            }
        } else {
            enabled.retain(|name| !members.iter().any(|tool| tool.name == name.as_str()));
        }
        self.config.mode = Mode::Custom;
        self.config.enabled = enabled;
        self.status = if turn_on && skipped > 0 {
            format!("{label} enabled - {skipped} tools skipped, {previous} mode does not allow them")
        } else {
            format!("{label} {}", if turn_on { "enabled" } else { "disabled" })
        };
        self.save();
    }

    fn add_repo(&mut self, repo: &str) {
        let repo = repo.trim();
        let valid = matches!(repo.split_once('/'), Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/'))
            && !repo.chars().any(char::is_whitespace);
        if !valid {
            self.status = "a repository looks like owner/repo".into();
            return;
        }
        if !self.config.allowed_repos.iter().any(|allowed| allowed.eq_ignore_ascii_case(repo)) {
            self.config.allowed_repos.push(repo.to_string());
            self.save();
        }
        self.status = format!("allowed: {repo}");
    }

    fn remove_repo(&mut self) {
        if self.selected >= self.config.allowed_repos.len() {
            return;
        }
        // The last repository is the whole allowlist: removing it lets the agent touch every
        // repository, so it is asked twice.
        if self.config.allowed_repos.len() == 1
            && !self.confirmed(Confirm::RemoveLastRepo, "this is the last repository - removing it allows every repository; press d again")
        {
            return;
        }
        self.confirm = None;
        let removed = self.config.allowed_repos.remove(self.selected);
        self.selected = self.selected.saturating_sub(1);
        self.status = format!("removed: {removed}");
        self.save();
    }

    /// A folder the media tools may write to. With no roots there is no folder restriction
    /// (except the state folder), so adding the first one narrows what is allowed - a
    /// deliberate act.
    fn add_root(&mut self, root: &str) {
        let root = root.trim();
        if root.is_empty() {
            self.status = "a root is a folder path".into();
            return;
        }
        if !self.config.allowed_roots.iter().any(|allowed| allowed.eq_ignore_ascii_case(root)) {
            self.config.allowed_roots.push(root.to_string());
            self.save();
        }
        self.status = format!("media tools may write under: {root}");
    }

    fn remove_root(&mut self) {
        if self.selected >= self.config.allowed_roots.len() {
            return;
        }
        // No roots means no folder restriction (only the state folder stays refused), so
        // removing the last one widens access: ask twice, like the last repository.
        if self.config.allowed_roots.len() == 1
            && !self.confirmed(
                Confirm::RemoveLastRoot,
                "this is the last root - removing it allows every folder except the state folder; press d again",
            )
        {
            return;
        }
        self.confirm = None;
        let removed = self.config.allowed_roots.remove(self.selected);
        self.selected = self.selected.saturating_sub(1);
        self.status = format!("removed: {removed}");
        self.save();
    }

    /// The base folder relative media paths resolve against; empty goes back to the default
    /// (the home folder). A drive-relative path ("C:folder") is refused: what it means depends
    /// on that drive's own working directory, so it cannot be checked against the roots.
    fn set_workspace(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() && crate::paths::is_drive_relative(std::path::Path::new(text)) {
            self.status = format!("'{text}' is drive-relative - use a full path like C:\\folder");
            return;
        }
        self.config.workspace = if text.is_empty() { None } else { Some(text.to_string()) };
        let resolved = crate::paths::workspace_root(&self.config).display().to_string();
        self.status = match &self.config.workspace {
            Some(path) => format!("workspace: {path}"),
            None => format!("workspace: default ({resolved})"),
        };
        self.save();
    }

    fn adjust_rate_limit(&mut self, delta: i64) {
        let next = (self.config.rate_limit_per_minute as i64 + delta).clamp(1, 600);
        self.config.rate_limit_per_minute = next as u32;
        self.status = format!("rate limit: {next}/minute");
        self.save();
    }

    /// Register a part with OpenCode, or take it out again. No part means every part - the
    /// Dashboard's single `c`.
    fn start_opencode_action(&mut self, part: Option<Part>) {
        // One action at a time: a second one would drop the first's receiver (and its result).
        if self.action_rx.is_some() {
            self.status = "waiting for the previous action to finish".into();
            return;
        }
        let (target, disconnect) = match part {
            Some(part) => {
                let connection = self.parts.iter().find(|(candidate, _)| *candidate == part).map(|(_, connection)| connection.clone());
                (Some(part), matches!(connection, Some(Connection::Connected)))
            }
            None => {
                let any = self.parts.iter().any(|(_, connection)| matches!(connection, Connection::Connected));
                (None, any)
            }
        };
        let port = self.config.port;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = if disconnect {
                opencode::disconnect(target, opencode::Target::Auto)
            } else {
                opencode::connect(port, target, opencode::Target::Auto)
            };
            let _ = sender.send(result);
        });
        self.action_rx = Some(receiver);
        let what = target.map(|part| part.id().to_string()).unwrap_or_else(|| "every part".into());
        self.status = format!("{} {what}...", if disconnect { "disconnecting" } else { "connecting" });
    }

    fn poll_action(&mut self) {
        let Some(receiver) = self.action_rx.take() else { return };
        match receiver.try_recv() {
            Ok(Ok(message)) => {
                self.status = message;
                self.parts = opencode::statuses(self.config.port);
            }
            Ok(Err(error)) => self.status = error,
            Err(TryRecvError::Empty) => self.action_rx = Some(receiver),
            Err(TryRecvError::Disconnected) => self.status = "the background action ended without a result".into(),
        }
    }

    /// A server may be waiting for a two-factor code: surface its question, and drop it once it
    /// is gone (answered, timed out, or the server died).
    fn poll_otp(&mut self) {
        let pending = crate::otp::pending();
        match (&self.otp, pending) {
            (_, None) => {
                self.otp = None;
                if matches!(&self.input, Some(InputField { kind: InputKind::Otp, .. })) {
                    self.input = None;
                }
            }
            (Some(current), Some(request)) if current.id == request.id => {}
            (_, Some(request)) => {
                let id = request.id.clone();
                self.otp = Some(request);
                match &mut self.input {
                    // The field was opened for an older request: retarget it and drop its text,
                    // so a stale code cannot answer the new request.
                    Some(field) if field.kind == InputKind::Otp => {
                        field.for_request = Some(id);
                        field.text.clear();
                    }
                    Some(_) => {}
                    // Never steal keys from a field (or the About editor or help) the user is
                    // in; 'o' reopens it.
                    None if !self.help && self.about.is_none() => {
                        self.input = self.otp.as_ref().map(InputField::for_otp);
                    }
                    None => {}
                }
            }
        }
    }

    /// A server may be waiting for permission to touch one folder: surface its question, and
    /// drop it once it is gone (answered, timed out, or the server died). `pending` also clears
    /// expired request files.
    fn poll_access(&mut self) {
        self.access = crate::media::access::pending();
    }

    /// A server may be waiting for a yes/no on a tool call: surface it, and forget it once it
    /// is gone (answered elsewhere, timed out, or the server died) so a stale prompt never
    /// lingers.
    fn poll_consent(&mut self) {
        self.consent = crate::mcp::pending_consent();
    }

    fn submit_input(&mut self) {
        let Some(field) = self.input.take() else { return };
        match field.kind {
            InputKind::Repo => self.add_repo(&field.text),
            InputKind::Root => self.add_root(&field.text),
            InputKind::Workspace => self.set_workspace(&field.text),
            InputKind::Token => self.submit_token(field.text),
            InputKind::Otp => {
                let Some(request) = self.otp.clone() else { return };
                if field.for_request.as_deref() != Some(request.id.as_str()) {
                    self.status = "that one-time request is gone - the code was not sent".into();
                    return;
                }
                let typed = field.text.trim().to_string();
                // An empty field means "use the saved TOTP key": one Enter answers the call.
                let code = if typed.is_empty() {
                    match self.totp.as_ref().map(|key| key.code(crate::totp::now())) {
                        Some(Ok(code)) => code,
                        Some(Err(error)) => {
                            self.status = error;
                            return;
                        }
                        None => {
                            self.status = "no TOTP key saved - type the code".into();
                            return;
                        }
                    }
                } else {
                    typed
                };
                match crate::otp::answer(&request.id, &code) {
                    Ok(()) => self.status = "one-time code sent to the waiting call".into(),
                    Err(error) => self.status = error,
                }
            }
            InputKind::Totp => match crate::totp::store(&field.text) {
                Ok(key) => {
                    self.totp = Some(key);
                    self.status = "TOTP key saved".into();
                }
                Err(error) => self.status = error,
            },
        }
    }

    /// The pasted token is checked against GitHub, then swapped into Credential Manager - the old
    /// sign-in is removed only once the new one works.
    fn submit_token(&mut self, token: String) {
        let token = token.trim().to_string();
        if token.is_empty() {
            return;
        }
        // One check at a time: a second would drop the first's receiver and its result.
        if self.account_rx.is_some() {
            self.status = "waiting for the previous account check to finish".into();
            return;
        }
        self.status = "checking the token...".into();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| {
                let user = github::api(&token, "GET", "/user", None)?;
                let login = user
                    .get("login")
                    .and_then(serde_json::Value::as_str)
                    .ok_or("GitHub did not say which account the token belongs to")?
                    .to_string();
                let previous = github::stored_sign_in();
                github::credential("approve", &login, Some(&token))?;
                // Only now that the new sign-in works is the old account removed; approving the
                // same account already replaced its secret, and rejecting it would erase it.
                if let Some((username, _)) = previous {
                    if username != login {
                        github::credential("reject", &username, None)?;
                    }
                }
                Ok(AccountUpdate {
                    account: format!("signed in as {login}{}", account_source()),
                    rate: github::rate_limit().ok().map(|rate| format!("{} of {} left, resets {}", rate.remaining, rate.limit, rate.reset)),
                })
            })();
            let _ = sender.send(result);
        });
        self.account_rx = Some(receiver);
    }

    fn logout(&mut self) {
        // An environment token is not ours to remove, and it keeps winning over the stored one.
        if let Some(name) = github::environment_token_name() {
            self.status = format!("{name} is set in the environment - the server keeps using it; unset it to sign out");
            return;
        }
        if self.logout_rx.is_some() {
            self.status = "waiting for the previous sign-out to finish".into();
            return;
        }
        // Reading and rejecting the stored sign-in runs git's credential helper, which can
        // stall: it goes to a worker, never the draw loop.
        self.status = "signing out...".into();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = match github::stored_sign_in() {
                Some((username, _)) => github::credential("reject", &username, None).map(|()| format!("signed out of {username}")),
                None => Ok("nothing stored to sign out from".to_string()),
            };
            let _ = sender.send(result);
        });
        self.logout_rx = Some(receiver);
    }

    fn poll_logout(&mut self) {
        let Some(receiver) = self.logout_rx.take() else { return };
        match receiver.try_recv() {
            Ok(Ok(message)) => {
                let signed_out = message.starts_with("signed out");
                self.status = message;
                if signed_out {
                    self.refresh_account();
                }
            }
            Ok(Err(error)) => self.status = error,
            Err(TryRecvError::Empty) => self.logout_rx = Some(receiver),
            Err(TryRecvError::Disconnected) => self.status = "the sign-out ended without a result".into(),
        }
    }
}

pub fn run() -> Result<(), String> {
    let mut terminal = ratatui::try_init().map_err(|error| format!("could not start the terminal UI: {error}"))?;
    // ratatui installed a restore-on-panic hook. Keep it for the UI thread only: a panic in an
    // HTTP worker must not tear down the screen the TUI is still drawing on.
    let ui_thread = std::thread::current().id();
    let restore_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == ui_thread {
            let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
            restore_hook(info);
        } else {
            eprintln!("easy-mcp worker panicked: {info}");
        }
    }));
    // Bracketed paste hands a pasted URL or secret over as one event instead of a key storm.
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste);
    // While this TUI is open it serves the MCP endpoint the agent connects to.
    crate::http::host();
    let mut app = App::new();
    let outcome = event_loop(&mut terminal, &mut app);
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
    ratatui::restore();
    outcome
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<(), String> {
    // The Activity detail's scrolling depends on how wide the last frame was.
    let mut frame_width = 80u16;
    while !app.quit {
        terminal
            .draw(|frame| {
                frame_width = frame.area().width;
                draw(frame, app);
            })
            .map_err(|error| error.to_string())?;
        if event::poll(Duration::from_millis(150)).map_err(|error| error.to_string())? {
            match event::read().map_err(|error| error.to_string())? {
                Event::Key(key) if key.kind == KeyEventKind::Press => handle_key(app, key, frame_width),
                Event::Paste(text) => handle_paste(app, &text),
                _ => {}
            }
        }
        app.poll_account();
        app.poll_action();
        app.poll_about();
        app.poll_otp();
        app.poll_access();
        app.poll_consent();
        app.poll_logout();
        if app.tab == Tab::Activity && app.activity_at.elapsed() >= Duration::from_secs(1) {
            app.refresh_activity();
        }
    }
    Ok(())
}

fn handle_key(app: &mut App, key: KeyEvent, frame_width: u16) {
    // Ctrl+C quits from anywhere, including a text field - the terminal convention.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.quit = true;
        return;
    }
    // A consent question from the server is modal: y allows, n denies, and every other key is
    // consumed so nothing acts behind it.
    if let Some(consent) = app.consent.clone() {
        match key.code {
            KeyCode::Char('y') => {
                crate::mcp::answer_consent(consent.id, true);
                app.consent = None;
            }
            KeyCode::Char('n') => {
                crate::mcp::answer_consent(consent.id, false);
                app.consent = None;
            }
            _ => {}
        }
        return;
    }
    if app.input.is_some() {
        handle_input_key(app, key);
        return;
    }
    // The About editor takes raw text (q is a letter there), so it sees keys before the shortcuts.
    if app.about.is_some() {
        handle_about_key(app, key);
        return;
    }
    // The help overlay is modal: it closes on ? or Esc, and nothing else acts behind it.
    if app.help {
        match key.code {
            KeyCode::Esc | KeyCode::Char('?') => app.help = false,
            KeyCode::Char('q') => app.quit = true,
            _ => {}
        }
        return;
    }
    // A folder access request is answered with one key: allow for the shown minutes, or deny.
    // While it waits every key belongs to it - q still quits, nothing acts behind it.
    if app.access.is_some() {
        match key.code {
            KeyCode::Char('y') => {
                if let Some(request) = app.access.take() {
                    match crate::media::access::answer(&request.id, true, app.access_minutes) {
                        Ok(()) => app.status = format!("access to {} allowed for {} minutes", request.folder, app.access_minutes),
                        Err(error) => {
                            app.status = error;
                            app.access = Some(request);
                        }
                    }
                }
            }
            KeyCode::Char('n') => {
                if let Some(request) = app.access.take() {
                    match crate::media::access::answer(&request.id, false, 0) {
                        Ok(()) => app.status = format!("access to {} denied", request.folder),
                        Err(error) => {
                            app.status = error;
                            app.access = Some(request);
                        }
                    }
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                app.access_minutes = (app.access_minutes + 5).min(crate::media::access::MAX_MINUTES);
            }
            KeyCode::Char('-') => {
                app.access_minutes = app.access_minutes.saturating_sub(5).max(1);
            }
            KeyCode::Char('q') => app.quit = true,
            _ => {}
        }
        return;
    }
    // A pending confirmation survives only the key that would confirm it: any other key starts
    // over, so a question never lingers into an unrelated action.
    if !matches!(key.code, KeyCode::Delete | KeyCode::Char('d')) {
        app.confirm = None;
    }
    match key.code {
        KeyCode::Char('?') => app.help = true,
        KeyCode::Char('q') | KeyCode::Esc => app.quit = true,
        KeyCode::Tab => next_tab(app, 1),
        KeyCode::BackTab => next_tab(app, -1),
        KeyCode::Char(digit @ '1'..='9') if (digit as usize - '1' as usize) < Tab::ALL.len() => {
            app.set_tab(Tab::ALL[digit as usize - '1' as usize])
        }
        KeyCode::Up if app.tab == Tab::Activity => app.scroll_activity(-1, false, frame_width),
        KeyCode::Down if app.tab == Tab::Activity => app.scroll_activity(1, false, frame_width),
        KeyCode::PageUp if app.tab == Tab::Activity => app.scroll_activity(-1, true, frame_width),
        KeyCode::PageDown if app.tab == Tab::Activity => app.scroll_activity(1, true, frame_width),
        KeyCode::Home if app.tab == Tab::Activity => app.activity_edge(false, frame_width),
        KeyCode::End if app.tab == Tab::Activity => app.activity_edge(true, frame_width),
        KeyCode::Up => app.move_selection(-1),
        KeyCode::Down => app.move_selection(1),
        KeyCode::Enter => match app.tab {
            Tab::Permissions => app.fold_selected(),
            Tab::Repos => app.input = Some(InputField::new(InputKind::Repo, String::new())),
            Tab::Paths => app.input = Some(InputField::new(InputKind::Root, String::new())),
            Tab::Activity => {
                app.activity_focus = match app.activity_focus {
                    ActivityFocus::Table => ActivityFocus::Detail,
                    ActivityFocus::Detail => ActivityFocus::Table,
                }
            }
            Tab::Settings => {
                let part = app.parts.get(app.selected).map(|(part, _)| *part);
                app.start_opencode_action(part);
            }
            _ => {}
        },
        KeyCode::Char(' ') if app.tab == Tab::Permissions => app.toggle_permission(),
        KeyCode::Char(' ') if app.tab == Tab::Activity => {
            app.activity_focus = match app.activity_focus {
                ActivityFocus::Table => ActivityFocus::Detail,
                ActivityFocus::Detail => ActivityFocus::Table,
            }
        }
        KeyCode::Char('o') if app.otp.is_some() && app.input.is_none() => {
            if let Some(request) = &app.otp {
                app.input = Some(InputField::for_otp(request));
            }
        }
        KeyCode::Char('m') if matches!(app.tab, Tab::Permissions | Tab::Settings) => app.cycle_mode(),
        KeyCode::Char('f') if app.tab == Tab::Permissions => app.fold_all(),
        // On the Dashboard `c` is the one switch for every part; in Settings it toggles the
        // selected part, so image generation can be off while GitHub stays on.
        KeyCode::Char('c') if app.tab == Tab::Dashboard => app.start_opencode_action(None),
        KeyCode::Char('c') if app.tab == Tab::Settings => {
            let part = app.parts.get(app.selected).map(|(part, _)| *part);
            app.start_opencode_action(part);
        }
        KeyCode::Char('a') if app.tab == Tab::Repos => app.input = Some(InputField::new(InputKind::Repo, String::new())),
        KeyCode::Char('a') if app.tab == Tab::Paths => app.input = Some(InputField::new(InputKind::Root, String::new())),
        KeyCode::Char('w') if app.tab == Tab::Paths => {
            app.input = Some(InputField::new(InputKind::Workspace, String::new()))
        }
        KeyCode::Char('e') if app.tab == Tab::Repos => app.start_about_editor(),
        KeyCode::Delete | KeyCode::Char('d') if app.tab == Tab::Repos => app.remove_repo(),
        KeyCode::Delete | KeyCode::Char('d') if app.tab == Tab::Paths => app.remove_root(),
        KeyCode::Delete | KeyCode::Char('d') if app.tab == Tab::Activity => {
            if app.confirmed(Confirm::ClearActivity, "press d again to clear the activity history") {
                app.status = match audit::clear() {
                    Ok(()) => "activity history cleared".into(),
                    Err(error) => error,
                };
                app.refresh_activity();
            }
        }
        KeyCode::Char('t') if app.tab == Tab::Settings => app.input = Some(InputField::new(InputKind::Token, String::new())),
        KeyCode::Char('l') if app.tab == Tab::Settings => app.logout(),
        KeyCode::Char('r') if matches!(app.tab, Tab::Dashboard | Tab::Settings) => app.refresh_account(),
        KeyCode::Char('+') | KeyCode::Char('=') if app.tab == Tab::Settings => app.adjust_rate_limit(5),
        KeyCode::Char('-') if app.tab == Tab::Settings => app.adjust_rate_limit(-5),
        KeyCode::Char('x') if app.tab == Tab::Settings => {
            app.config.confirm_admin = !app.config.confirm_admin;
            app.status = format!("confirmation {}", if app.config.confirm_admin { "on" } else { "off" });
            app.save();
        }
        KeyCode::Char('p') if app.tab == Tab::Settings => {
            app.config.allow_requests = !app.config.allow_requests;
            app.status = format!("permission requests {}", if app.config.allow_requests { "on" } else { "off" });
            app.save();
        }
        KeyCode::Char('k') if app.tab == Tab::Settings => app.input = Some(InputField::new(InputKind::Totp, String::new())),
        KeyCode::Char('d') if app.tab == Tab::Settings => {
            if app.totp.is_none() {
                app.status = "no TOTP key saved".into();
            } else if app.confirmed(Confirm::ForgetTotp, "press d again to forget the TOTP key") {
                match crate::totp::forget() {
                    Ok(()) => {
                        app.totp = None;
                        app.status = "TOTP key removed".into();
                    }
                    Err(error) => app.status = error,
                }
            }
        }
        _ => {}
    }
}

fn next_tab(app: &mut App, delta: isize) {
    let index = Tab::ALL.iter().position(|tab| *tab == app.tab).unwrap_or(0) as isize;
    let len = Tab::ALL.len() as isize;
    app.set_tab(Tab::ALL[(index + delta).rem_euclid(len) as usize]);
}

fn handle_input_key(app: &mut App, key: KeyEvent) {
    // Typing in a field abandons any pending confirmation.
    app.confirm = None;
    enum Action {
        Cancel,
        Submit,
        Push(char),
        Pop,
    }
    let action = match key.code {
        KeyCode::Esc => Action::Cancel,
        KeyCode::Enter => Action::Submit,
        KeyCode::Backspace => Action::Pop,
        // A modifier means a shortcut (Ctrl+V pastes, Ctrl+A selects), not a letter to type.
        KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) => Action::Push(character),
        _ => return,
    };
    match action {
        Action::Cancel => {
            // Esc is a refusal: tell a waiting call so it does not hang until its timeout.
            if let Some(field) = &app.input {
                if field.kind == InputKind::Otp {
                    if let Some(request) = &app.otp {
                        if field.for_request.as_deref() == Some(request.id.as_str()) {
                            let _ = crate::otp::answer(&request.id, "");
                        }
                    }
                }
            }
            app.input = None;
        }
        Action::Submit => app.submit_input(),
        Action::Push(character) => {
            if let Some(field) = &mut app.input {
                field.text.push(character);
            }
        }
        Action::Pop => {
            if let Some(field) = &mut app.input {
                field.text.pop();
            }
        }
    }
}

/// Pasted text goes into whatever field is open, exactly as if it was typed - the whole point
/// for an otpauth URI, long enough that key-by-key entry would be a chore. Every field here is
/// one line (a token, a path, a name), so control characters - a CRLF pasted along with a
/// token - are dropped instead of reaching an Authorization header or the config.
fn handle_paste(app: &mut App, text: &str) {
    let text = paste_text(text);
    if let Some(field) = &mut app.input {
        field.text.push_str(&text);
    } else if let Some(about) = &mut app.about {
        if !about.loading {
            about.fields[about.active].push_str(&text);
        }
    }
}

/// One line of pasted text: control characters (CR, LF, tab, escapes) removed, edges trimmed.
fn paste_text(text: &str) -> String {
    let one_line: String = text.chars().filter(|character| !character.is_control()).collect();
    one_line.trim().to_string()
}

/// Keys inside the About editor: Tab/arrows switch field, Enter saves, Esc drops it.
fn handle_about_key(app: &mut App, key: KeyEvent) {
    let Some(about) = &app.about else { return };
    // While the current About is loading, only Esc works: typing would be overwritten by the
    // server's answer, and Enter would save empty fields over the real metadata.
    if about.loading {
        if key.code == KeyCode::Esc {
            app.about = None;
        }
        return;
    }
    match key.code {
        KeyCode::Esc => app.about = None,
        KeyCode::Up | KeyCode::BackTab => {
            let about = app.about.as_mut().expect("checked");
            about.active = (about.active + 2) % 3;
        }
        KeyCode::Down | KeyCode::Tab => {
            let about = app.about.as_mut().expect("checked");
            about.active = (about.active + 1) % 3;
        }
        KeyCode::Backspace => {
            let about = app.about.as_mut().expect("checked");
            about.fields[about.active].pop();
        }
        KeyCode::Char(character) => {
            let about = app.about.as_mut().expect("checked");
            about.fields[about.active].push(character);
        }
        KeyCode::Enter => app.save_about(),
        _ => {}
    }
}

fn draw(frame: &mut Frame, app: &App) {
    let [header, body, footer] = Layout::vertical([Constraint::Length(2), Constraint::Min(0), Constraint::Length(2)]).areas(frame.area());
    draw_header(frame, app, header);
    match app.tab {
        Tab::Dashboard => draw_dashboard(frame, app, body),
        Tab::Permissions => draw_permissions(frame, app, body),
        Tab::Repos => draw_repos(frame, app, body),
        Tab::Paths => draw_paths(frame, app, body),
        Tab::Activity => draw_activity(frame, app, body),
        Tab::Settings => draw_settings(frame, app, body),
    }
    draw_footer(frame, app, footer);
    if app.help {
        draw_help(frame, app);
    }
    draw_consent(frame, app);
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let [title_line, tabs_line] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
    let account = sanitized(&app.account.clone().unwrap_or_else(|| "checking the sign-in...".into()));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("● ", Style::default().fg(ACCENT)),
            Span::styled("Easy MCP", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::raw("   "),
            Span::styled(account, Style::default().fg(Color::Gray)),
        ])),
        title_line,
    );
    let mut spans = Vec::new();
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let style = if *tab == app.tab {
            Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(MUTED)
        };
        spans.push(Span::styled(format!(" {} {} ", index + 1, tab.title()), style));
        spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), tabs_line);
}

fn panel(title: &str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(FRAME))
        .title(Span::styled(format!(" {title} "), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)))
}

/// The four modes as chips, the active one filled - the same control on Permissions and Settings.
fn mode_chips(active: Mode) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for mode in Mode::ALL {
        let style = if mode == active {
            Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(MUTED)
        };
        spans.push(Span::styled(format!(" {mode} "), style));
        spans.push(Span::raw(" "));
    }
    spans
}

/// Whether a mode's preset allows a tier - the ceiling a group toggle respects. Custom is the
/// hand-picked list itself, so a group toggle there is the user choosing tools explicitly.
fn mode_allows(mode: Mode, tier: Tier) -> bool {
    match mode {
        Mode::ReadOnly => tier == Tier::Read,
        Mode::Standard => tier != Tier::Admin,
        Mode::Full | Mode::Custom => true,
    }
}

/// The members a group toggle may turn on, and how many the mode's ceiling keeps out.
fn group_on(mode: Mode, members: &[&'static config::ToolSpec]) -> (Vec<&'static str>, usize) {
    let mut on = Vec::new();
    let mut skipped = 0;
    for tool in members {
        if mode_allows(mode, tool.tier) {
            on.push(tool.name);
        } else {
            skipped += 1;
        }
    }
    (on, skipped)
}

/// The connection of one part as (text, color) - the Settings rows.
fn connection_text(connection: &Connection) -> (String, Color) {
    match connection {
        Connection::Connected => ("connected".into(), OK),
        Connection::Disabled => ("disabled in the config".into(), WARN),
        Connection::Absent => ("not connected".into(), MUTED),
        Connection::Elsewhere(what) if what.contains('\\') => (format!("connected to another build: {}", elide_path(what)), WARN),
        Connection::Elsewhere(what) => (what.clone(), WARN),
        Connection::Unknown(reason) => (format!("unknown state ({reason})"), WARN),
    }
}

/// All parts at once, for the Dashboard: how many are registered in the client.
fn parts_line(parts: &[(Part, Connection)]) -> (String, Option<String>, Color) {
    let connected: Vec<&str> = parts
        .iter()
        .filter(|(_, connection)| matches!(connection, Connection::Connected))
        .map(|(part, _)| part.id())
        .collect();
    let total = parts.len();
    if connected.is_empty() {
        ("not connected".into(), None, MUTED)
    } else if connected.len() == total {
        (format!("all {total} parts connected"), None, OK)
    } else {
        (format!("{} of {total} parts connected", connected.len()), Some(connected.join(", ")), WARN)
    }
}

/// Where the token comes from - an environment token is not the stored sign-in, and signing out
/// of the TUI cannot remove it.
fn account_source() -> String {
    match github::environment_token_name() {
        Some(name) => format!(" ({name})"),
        None => " (stored sign-in)".to_string(),
    }
}

/// Keeps the end of a path - the file name - and folds the rest away.
fn elide_path(path: &str) -> String {
    const KEEP: usize = 52;
    let characters: Vec<char> = path.chars().collect();
    if characters.len() <= KEEP {
        return path.to_string();
    }
    format!("…{}", characters[characters.len() - KEEP..].iter().collect::<String>())
}

/// Text that came from a tool or the network is drawn by ratatui as-is; an ANSI escape or
/// other control character would act on the terminal. Keep printable text, newlines and tabs.
fn sanitized(text: &str) -> String {
    text.chars().filter(|character| !character.is_control() || matches!(character, '\n' | '\t')).collect()
}

/// A row of `[key] label` hints for the footer.
fn hint(parts: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, label) in parts {
        spans.push(Span::styled(format!(" {key} "), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(format!("{label}  "), Style::default().fg(MUTED)));
    }
    Line::from(spans)
}

fn draw_dashboard(frame: &mut Frame, app: &App, area: Rect) {
    let enabled = app.config.effective().len();
    let block = panel("Dashboard");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (connection, connection_detail, connection_color) = parts_line(&app.parts);
    let key = |text: &'static str| Span::styled(format!("{text:<13}"), Style::default().fg(MUTED));
    let providers = Provider::ALL
        .iter()
        .map(|provider| format!("{} {}", provider.label(), TOOLS.iter().filter(|tool| tool.provider() == *provider).count()))
        .collect::<Vec<_>>()
        .join(" · ");
    let lines = vec![
        Line::from(vec![key("Account"), Span::styled(sanitized(&app.account.clone().unwrap_or_else(|| "checking...".into())), Style::default().fg(Color::Gray))]),
        Line::from(vec![key("Mode"), Span::styled(app.config.mode.to_string(), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))]),
        Line::from(vec![key("Tools"), Span::raw(providers)]),
        Line::from(vec![
            key("OpenCode"),
            Span::styled(connection, Style::default().fg(connection_color)),
            Span::styled(connection_detail.map(|detail| format!("  {detail}")).unwrap_or_default(), Style::default().fg(MUTED)),
        ]),
        Line::from(vec![key("Endpoint"), Span::styled(crate::http::state(), Style::default().fg(MUTED))]),
        Line::from(vec![key("API quota"), Span::raw(sanitized(&app.rate.clone().unwrap_or_else(|| "checking...".into())))]),
        Line::from(""),
        Line::from(vec![key("Repos"), Span::raw(if app.config.allowed_repos.is_empty() { "all repositories".to_string() } else { app.config.allowed_repos.iter().map(|repo| sanitized(repo)).collect::<Vec<_>>().join(", ") })]),
        Line::from(vec![key("Rate limit"), Span::raw(format!("{} calls/minute", app.config.rate_limit_per_minute))]),
        Line::from(""),
        Line::from(vec![key("Config"), Span::styled(config::config_path().display().to_string(), Style::default().fg(MUTED))]),
        Line::from(vec![key("Audit"), Span::styled(audit::audit_path().display().to_string(), Style::default().fg(MUTED))]),
    ];
    let [lines_area, gauge_area] = Layout::vertical([Constraint::Length(12), Constraint::Length(3)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), lines_area);
    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(ACCENT).bg(Color::Rgb(39, 39, 45)))
        .ratio(enabled as f64 / TOOLS.len() as f64)
        .label(format!(" {enabled}/{} tools enabled ", TOOLS.len()));
    frame.render_widget(gauge, gauge_area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 }));
}

fn draw_permissions(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Permissions");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [mode_area, list_area] = Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
    frame.render_widget(
        Paragraph::new(vec![Line::from(mode_chips(app.config.mode)), Line::from(Span::styled("toggling a tool, a category or a provider switches to custom mode", Style::default().fg(MUTED)))]),
        mode_area,
    );
    let items: Vec<ListItem> = app
        .permission_rows()
        .iter()
        .map(|row| match row {
            PermissionRow::Provider(provider) => {
                let members: Vec<&config::ToolSpec> = TOOLS.iter().filter(|tool| tool.provider() == *provider).collect();
                let on = members.iter().filter(|tool| app.config.allows(tool.name, tool.tier)).count();
                let (mark, color) = if members.is_empty() {
                    ("[ ]", MUTED)
                } else if on == members.len() {
                    ("[x]", OK)
                } else if on == 0 {
                    ("[ ]", MUTED)
                } else {
                    ("[-]", WARN)
                };
                let fold = if app.folded_providers.contains(provider) { "▸" } else { "▾" };
                let count = if members.is_empty() { "no tools yet".to_string() } else { format!("{on}/{}", members.len()) };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{fold} "), Style::default().fg(MUTED)),
                    Span::styled(format!("{mark} "), Style::default().fg(color)),
                    Span::styled(provider.label().to_uppercase(), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
                    Span::styled(format!("  {count}"), Style::default().fg(MUTED)),
                    Span::styled(format!("   {}", provider.summary()), Style::default().fg(MUTED)),
                ]))
            }
            PermissionRow::Category(category) => {
                let members: Vec<&config::ToolSpec> = TOOLS.iter().filter(|tool| tool.category == *category).collect();
                let on = members.iter().filter(|tool| app.config.allows(tool.name, tool.tier)).count();
                let (mark, color) = if on == members.len() {
                    ("[x]", OK)
                } else if on == 0 {
                    ("[ ]", MUTED)
                } else {
                    ("[-]", WARN)
                };
                let fold = if app.folded_categories.contains(category) { "▸" } else { "▾" };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("  {fold} "), Style::default().fg(MUTED)),
                    Span::styled(format!("{mark} "), Style::default().fg(color)),
                    Span::styled(category.label().to_uppercase(), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
                    Span::styled(format!("  {on}/{}", members.len()), Style::default().fg(MUTED)),
                ]))
            }
            PermissionRow::Tool(tool) => {
                let on = app.config.allows(tool.name, tool.tier);
                let tier_color = match tool.tier {
                    Tier::Read => READ,
                    Tier::Write => WRITE,
                    Tier::Admin => ADMIN,
                };
                ListItem::new(Line::from(vec![
                    Span::styled(if on { "     [x] " } else { "     [ ] " }, if on { Style::default().fg(OK) } else { Style::default().fg(MUTED) }),
                    Span::styled(format!("{:<32}", tool.name), Style::default().add_modifier(Modifier::BOLD)),
                    Span::styled(format!("{:<7}", tool.tier.label()), Style::default().fg(tier_color)),
                    Span::styled(tool.summary, Style::default().fg(MUTED)),
                ]))
            }
        })
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().bg(Color::Rgb(39, 39, 45)).add_modifier(Modifier::BOLD))
        .highlight_symbol(">");
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, list_area, &mut state);
}

fn draw_repos(frame: &mut Frame, app: &App, area: Rect) {
    if let Some(about) = &app.about {
        draw_about(frame, area, about);
        return;
    }
    let block = panel("GitHub repositories - the agent may only touch these (empty = all)");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let input_height = if app.input.is_some() { 1 } else { 0 };
    let [list_area, input_area] = Layout::vertical([Constraint::Min(0), Constraint::Length(2 + input_height)]).areas(inner);
    if app.config.allowed_repos.is_empty() {
        let empty = Paragraph::new(Span::styled("No allowlist: every repository the account can reach.", Style::default().fg(MUTED)))
            .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(empty, list_area);
    } else {
        let items: Vec<ListItem> = app.config.allowed_repos.iter().map(|repo| ListItem::new(sanitized(repo))).collect();
        let list = List::new(items)
            .highlight_style(Style::default().bg(Color::Rgb(39, 39, 45)).add_modifier(Modifier::BOLD))
            .highlight_symbol(">");
        let mut state = ListState::default().with_selected(Some(app.selected));
        frame.render_stateful_widget(list, list_area, &mut state);
    }
    let mut input_lines = vec![hint(&[("a", "add"), ("d", "remove")])];
    if let Some(field) = &app.input {
        if field.kind == InputKind::Repo {
            input_lines.push(Line::from(vec![
                Span::styled("owner/repo: ", Style::default().fg(MUTED)),
                Span::styled(format!("{}_", field.text), Style::default().fg(ACCENT)),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(input_lines), input_area);
}

/// The local side of the allowlist: folders the media tools may write to, and the workspace
/// relative paths resolve against.
fn draw_paths(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Paths - workspace for relative paths (default: the home folder); allowedRoots restrict access (empty = no folder restriction except the state folder)");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let input_height = if app.input.is_some() { 1 } else { 0 };
    let [list_area, info_area] = Layout::vertical([Constraint::Min(0), Constraint::Length(4 + input_height)]).areas(inner);
    if app.config.allowed_roots.is_empty() {
        let empty = Paragraph::new(Span::styled(
            "No roots: any folder is allowed (except Easy MCP's state folder). Global absolute paths work.",
            Style::default().fg(MUTED),
        ))
        .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(empty, list_area);
    } else {
        let items: Vec<ListItem> = app.config.allowed_roots.iter().map(|root| ListItem::new(sanitized(root))).collect();
        let list = List::new(items)
            .highlight_style(Style::default().bg(Color::Rgb(39, 39, 45)).add_modifier(Modifier::BOLD))
            .highlight_symbol(">");
        let mut state = ListState::default().with_selected(Some(app.selected));
        frame.render_stateful_widget(list, list_area, &mut state);
    }
    let default_workspace = crate::paths::workspace_root(&app.config).display().to_string();
    let workspace_label = sanitized(
        &app.config
            .workspace
            .clone()
            .unwrap_or_else(|| format!("{default_workspace}  (default)")),
    );
    let mut lines = vec![
        Line::from(vec![
            Span::styled("workspace  ", Style::default().fg(MUTED)),
            Span::styled(workspace_label, Style::default().fg(WRITE)),
            Span::styled(
                if std::env::var_os("EASY_MCP_WORKSPACE").is_some_and(|value| !value.is_empty()) {
                    "   EASY_MCP_WORKSPACE overrides it"
                } else {
                    "   w changes it (empty = the default home folder)"
                },
                Style::default().fg(MUTED),
            ),
        ]),
        Line::from(""),
        hint(&[("a", "add root"), ("d", "remove"), ("w", "workspace")]),
    ];
    if let Some(field) = &app.input {
        let label = match field.kind {
            InputKind::Root => "folder: ",
            InputKind::Workspace => "workspace: ",
            _ => "",
        };
        lines.push(Line::from(vec![
            Span::styled(label, Style::default().fg(MUTED)),
            Span::styled(format!("{}_", field.text), Style::default().fg(ACCENT)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), info_area);
}

fn draw_about(frame: &mut Frame, area: Rect, about: &AboutEditor) {
    let block = panel(&format!("About {}", sanitized(&about.repo)));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if about.loading {
        frame.render_widget(Paragraph::new(Span::styled("loading the current About...", Style::default().fg(MUTED))), inner);
        return;
    }
    let labels = ["Description", "Homepage", "Topics (comma separated)"];
    let mut lines: Vec<Line> = (0..3)
        .map(|index| {
            let active = index == about.active;
            Line::from(vec![
                Span::styled(
                    format!("{:>12}  ", labels[index]),
                    Style::default().fg(if active { ACCENT } else { MUTED }).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if active { format!("{}_", sanitized(&about.fields[index])) } else { sanitized(&about.fields[index]) },
                    Style::default().fg(if active { Color::White } else { MUTED }),
                ),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(hint(&[("Tab", "field"), ("Enter", "save"), ("Esc", "cancel")]));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_activity(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel(&format!("Activity - last {} calls, newest first", app.activity.len()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if app.activity.is_empty() {
        let empty = Paragraph::new(Span::styled("Nothing yet - the agent's calls appear here as they happen.", Style::default().fg(MUTED)))
            .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(empty, inner);
        return;
    }
    let [table_area, detail_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(ACTIVITY_DETAIL_HEIGHT)]).areas(inner);
    let rows: Vec<Row> = app
        .activity
        .iter()
        .rev()
        .map(|entry| {
            let color = match entry.outcome.as_str() {
                "ok" => OK,
                "requested" => READ,
                "denied" => WARN,
                _ => BAD,
            };
            Row::new(vec![
                Cell::from(entry.at.clone()),
                Cell::from(Span::styled(entry.outcome.clone(), Style::default().fg(color).add_modifier(Modifier::BOLD))),
                Cell::from(entry.tool.clone()),
                Cell::from(sanitized(entry.detail.lines().next().unwrap_or(""))),
            ])
        })
        .collect();
    let header = Row::new(["Time", "Outcome", "Tool", "Detail (Enter: full text)"])
        .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
    let widths = [
        Constraint::Length(19),
        Constraint::Length(7),
        Constraint::Length(32),
        Constraint::Min(10),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::default().bg(Color::Rgb(39, 39, 45)).add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");
    let mut state = TableState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(table, table_area, &mut state);

    let focused = app.activity_focus == ActivityFocus::Detail;
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused { ACCENT } else { FRAME }))
        .title(Span::styled(
            if focused { " Detail - Up/Down scrolls, Enter back to the table " } else { " Detail - Enter to scroll it " },
            Style::default().fg(if focused { ACCENT } else { MUTED }),
        ));
    let detail = app.selected_entry().map(|entry| sanitized(&entry.detail)).unwrap_or_default();
    let paragraph = Paragraph::new(detail)
        .wrap(Wrap { trim: false })
        .scroll((app.activity_detail_scroll, 0))
        .block(block);
    frame.render_widget(paragraph, detail_area);
}

fn draw_settings(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Settings");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let label = |text: &'static str| Span::styled(format!("{text:<12}"), Style::default().fg(MUTED));
    let section = |text: &'static str| Line::from(Span::styled(text, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
    let key = |text: &'static str| Span::styled(text, Style::default().add_modifier(Modifier::BOLD));
    let mut lines = vec![
        section("Agent access"),
        Line::from(vec![Span::raw("  "), label("Mode")].into_iter().chain(mode_chips(app.config.mode)).collect::<Vec<_>>()),
        Line::from(vec![
            Span::raw("  "),
            label("Rate limit"),
            Span::styled(format!("- {} +", app.config.rate_limit_per_minute), Style::default().fg(WRITE)),
            Span::styled("   calls/minute", Style::default().fg(MUTED)),
        ]),
        Line::from(vec![
            Span::raw("  "),
            label("Confirm"),
            Span::styled(if app.config.confirm_admin { "on" } else { "off" }, Style::default().fg(WRITE)),
            Span::styled("   x toggles - admin tools ask the user first", Style::default().fg(MUTED)),
        ]),
        Line::from(vec![
            Span::raw("  "),
            label("Requests"),
            Span::styled(if app.config.allow_requests { "on" } else { "off" }, Style::default().fg(WRITE)),
            Span::styled("   p toggles - the agent may ask for a disabled tool", Style::default().fg(MUTED)),
        ]),
        Line::from(""),
        section("MCP parts - Up/Down selects, c or Enter connects or disconnects"),
    ];
    // Each part is its own MCP entry in the client: one can be off without the others.
    for (index, (part, connection)) in app.parts.iter().enumerate() {
        let (text, color) = connection_text(connection);
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(if index == app.selected { "> " } else { "  " }, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{:<7}", part.id()), Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(text, Style::default().fg(color)),
            Span::styled(format!("   {}", part.summary()), Style::default().fg(MUTED)),
        ]));
    }
    lines.extend([
        Line::from(""),
        section("GitHub"),
        Line::from(vec![
            Span::raw("  "),
            label("Two-factor"),
            Span::styled(if app.totp.is_some() { "set" } else { "not set" }, Style::default().fg(WRITE)),
            Span::styled("   k sets a base32 secret, d forgets it", Style::default().fg(MUTED)),
        ]),
        Line::from(""),
        section("GitHub sign-in"),
        Line::from(vec![Span::raw("  "), label("Account"), Span::styled(sanitized(&app.account.clone().unwrap_or_else(|| "checking...".into())), Style::default().fg(Color::Gray))]),
        Line::from(vec![
            Span::raw("  "),
            label("Actions"),
            key("t"), Span::styled(" change token   ", Style::default().fg(MUTED)),
            key("l"), Span::styled(" sign out   ", Style::default().fg(MUTED)),
            key("r"), Span::styled(" refresh", Style::default().fg(MUTED)),
        ]),
    ]);
    if let Some(field) = &app.input {
        if matches!(field.kind, InputKind::Token | InputKind::Totp) {
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::raw("  "),
                label(if field.kind == InputKind::Token { "New token" } else { "TOTP key" }),
                Span::styled("•".repeat(field.text.chars().count()), Style::default().fg(ACCENT)),
                Span::styled("_", Style::default().fg(ACCENT)),
                Span::styled("   Enter saves, Esc cancels", Style::default().fg(MUTED)),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let line = if let Some(InputField { kind: InputKind::Otp, text, .. }) = &app.input {
        let typed = !text.trim().is_empty();
        // An empty field offers the code from the saved TOTP key: Enter sends it as is.
        let generated = if typed {
            None
        } else {
            let now = crate::totp::now();
            app.totp.as_ref().and_then(|key| key.code(now).ok().map(|code| format!("{code} ({}s)", key.seconds_left(now))))
        };
        let what = if typed {
            format!("{text}_")
        } else if let Some(generated) = generated {
            format!("press Enter to send {generated}, or type a code")
        } else {
            "type the code, Enter sends it".to_string()
        };
        Line::from(vec![
            Span::styled(" GitHub one-time code: ", Style::default().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::styled(what, Style::default().fg(ACCENT)),
            Span::styled("   Esc closes", Style::default().fg(MUTED)),
        ])
    } else if let Some(request) = &app.access {
        // A server is waiting for permission to touch one folder: the user decides here,
        // with the folder and the agent's reason in sight.
        let mut line = vec![
            Span::styled(" Folder access requested: ", Style::default().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::styled(sanitized(&request.folder), Style::default().fg(ACCENT)),
        ];
        if !request.reason.is_empty() {
            line.push(Span::styled(format!(" ({})", sanitized(&request.reason)), Style::default().fg(MUTED)));
        }
        line.push(Span::styled(" - press ", Style::default().fg(WARN)));
        line.push(Span::styled("y", Style::default().fg(WARN).add_modifier(Modifier::BOLD)));
        line.push(Span::styled(format!(" to allow {} min", app.access_minutes), Style::default().fg(WARN)));
        line.push(Span::styled(" (+/-), ", Style::default().fg(MUTED)));
        line.push(Span::styled("n", Style::default().fg(WARN).add_modifier(Modifier::BOLD)));
        line.push(Span::styled(" to deny", Style::default().fg(WARN)));
        Line::from(line)
    } else if let Some(request) = &app.otp {
        // A server is waiting for the code: it is entered here, not in the chat client. The
        // reason travels with the request, so the user sees what GitHub is asking about.
        let mut line = vec![Span::styled(" GitHub is waiting for a one-time code", Style::default().fg(WARN))];
        if !request.reason.is_empty() {
            line.push(Span::styled(format!(" ({})", sanitized(&request.reason)), Style::default().fg(MUTED)));
        }
        line.push(Span::styled(" - press ", Style::default().fg(WARN)));
        line.push(Span::styled("o", Style::default().fg(WARN).add_modifier(Modifier::BOLD)));
        line.push(Span::styled(" to enter it", Style::default().fg(WARN)));
        Line::from(line)
    } else if app.input.is_some() {
        hint(&[("Enter", "save"), ("Esc", "cancel")])
    } else {
        match app.tab {
            Tab::Dashboard => hint(&[("Tab", "tabs"), ("1-6", "jump"), ("c", "connect"), ("r", "refresh"), ("?", "help"), ("q", "quit")]),
            Tab::Permissions => hint(&[("Up/Down", "select"), ("Enter", "fold"), ("Space", "toggle"), ("f", "fold all"), ("m", "mode"), ("q", "quit")]),
            Tab::Repos => hint(&[("Up/Down", "select"), ("a", "add"), ("d", "remove"), ("e", "about"), ("q", "quit")]),
            Tab::Paths => hint(&[("Up/Down", "select"), ("a", "add root"), ("d", "remove"), ("w", "workspace"), ("q", "quit")]),
            Tab::Activity => hint(&[("Up/Down", "rows"), ("PgUp/PgDn", "page"), ("Enter", "table/detail"), ("d", "clear"), ("q", "quit")]),
            Tab::Settings => hint(&[("m", "mode"), ("+/-", "limit"), ("x", "confirm"), ("p", "requests"), ("c/Enter", "part"), ("k", "totp"), ("t", "token"), ("l", "sign out"), ("q", "quit")]),
        }
    };
    let lines = vec![line, Line::from(Span::styled(sanitized(&app.status), Style::default().fg(ACCENT)))];
    frame.render_widget(Paragraph::new(lines), area);
}

/// A centered rectangle of at most `width` x `height`, for the help overlay.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect { x: area.x + (area.width - width) / 2, y: area.y + (area.height - height) / 2, width, height }
}

/// Every key of the current tab, plus the global ones - what `?` shows.
fn tab_keys(tab: Tab) -> Vec<(&'static str, &'static str)> {
    let mut keys = match tab {
        Tab::Dashboard => vec![("c", "connect or disconnect every MCP part"), ("r", "refresh the account and quota")],
        Tab::Permissions => vec![
            ("Up/Down", "select a line"),
            ("Enter", "fold or unfold a group (on a tool: toggle)"),
            ("Space", "enable or disable the line - a tool, a category or a provider"),
            ("f", "fold everything, or open everything when it is folded"),
            ("m", "cycle the mode"),
        ],
        Tab::Repos => vec![("a / Enter", "add a GitHub repository"), ("d", "remove the selected one"), ("e", "edit its About")],
        Tab::Paths => vec![("a / Enter", "add a media root"), ("d", "remove the selected root"), ("w", "set the workspace")],
        Tab::Activity => vec![("Up/Down", "move the selection"), ("PgUp/PgDn", "page"), ("Enter", "table or detail"), ("d", "clear the history")],
        Tab::Settings => vec![
            ("Up/Down", "select an MCP part"),
            ("c / Enter", "connect or disconnect it"),
            ("m", "cycle the mode"),
            ("+ / -", "rate limit"),
            ("x / p", "admin confirmation, permission requests"),
            ("k / d", "set or forget the TOTP key"),
            ("t / l / r", "change token, sign out, refresh"),
        ],
    };
    keys.extend([
        ("Tab", "next tab (Shift-Tab: previous)"),
        ("1-6", "jump to a tab"),
        ("?", "this help"),
        ("q / Esc", "quit"),
    ]);
    keys
}

fn draw_help(frame: &mut Frame, app: &App) {
    let area = centered(frame.area(), 84, 20);
    frame.render_widget(ratatui::widgets::Clear, area);
    let mut lines = vec![Line::from("")];
    for (key, what) in tab_keys(app.tab) {
        lines.push(Line::from(vec![
            Span::styled(format!("  {key:<10}"), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(what, Style::default().fg(Color::Gray)),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("  ? or Esc closes this help", Style::default().fg(MUTED))));
    frame.render_widget(Paragraph::new(lines).block(panel(&format!("Help - {}", app.tab.title()))), area);
}

/// A consent question from the server, over everything else: the tool it wants to run and a
/// summary of the call, answered with y or n.
fn draw_consent(frame: &mut Frame, app: &App) {
    let Some(consent) = &app.consent else { return };
    let area = centered(frame.area(), 90, 12);
    frame.render_widget(ratatui::widgets::Clear, area);
    let lines = vec![
        Line::from(vec![
            Span::styled("The agent asks to run ", Style::default().fg(WARN)),
            Span::styled(sanitized(&consent.tool), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(""),
        Line::from(Span::styled(sanitized(&consent.summary), Style::default().fg(Color::Gray))),
        Line::from(""),
        hint(&[("y", "allow"), ("n", "deny")]),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel("Permission")), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app_on(tab: Tab, mode: Mode) -> App {
        App {
            tab,
            config: Config { mode, ..Config::default() },
            account: Some("signed in as tester".into()),
            rate: None,
            account_rx: None,
            parts: Part::ALL.into_iter().map(|part| (part, Connection::Absent)).collect(),
            action_rx: None,
            selected: 0,
            input: None,
            activity: Vec::new(),
            activity_at: Instant::now(),
            activity_focus: ActivityFocus::Table,
            activity_detail_scroll: 0,
            about: None,
            about_rx: None,
            otp: None,
            access: None,
            access_minutes: crate::media::access::DEFAULT_MINUTES,
            consent: None,
            logout_rx: None,
            totp: None,
            folded_providers: Vec::new(),
            folded_categories: Vec::new(),
            help: false,
            confirm: None,
            status: String::new(),
            quit: false,
        }
    }

    fn rendered(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(140, 32)).expect("test terminal");
        terminal.draw(|frame| draw(frame, app)).expect("draw");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn every_tab_draws_its_content() {
        let dashboard = rendered(&app_on(Tab::Dashboard, Mode::Standard));
        assert!(dashboard.contains("Account"));
        assert!(dashboard.contains("signed in as tester"));
        assert!(dashboard.contains("OpenCode"));

        let permissions = rendered(&app_on(Tab::Permissions, Mode::ReadOnly));
        assert!(permissions.contains("GITHUB"));
        assert!(permissions.contains("ACCOUNT"));
        assert!(permissions.contains("PULL REQUESTS"));
        assert!(permissions.contains("github_whoami"));
        assert!(permissions.contains("[x]"));
        // Admin tools stay off in read-only mode.
        assert!(permissions.contains("[ ]"));
        assert!(permissions.contains("github_merge_pull_request"));

        // The media providers are listed too: the Images header, and its tools when scrolled to.
        let mut app = app_on(Tab::Permissions, Mode::ReadOnly);
        let rows = app.permission_rows();
        app.selected = rows.iter().position(|row| matches!(row, PermissionRow::Provider(Provider::Images))).expect("an Images header");
        assert!(rendered(&app).contains("IMAGES"));
        app.selected = rows.iter().position(|row| matches!(row, PermissionRow::Tool(tool) if tool.name == "draw_create")).expect("draw_create");
        assert!(rendered(&app).contains("draw_create"));
        // Permissions are grouped as finely as GitHub's: one category per kind of work.
        for label in ["Canvas & pixels", "Pixel art", "Image editing", "Analysis", "Files", "Meshes", "UV & textures", "Voxels", "Rendering", "Model files"] {
            assert!(
                rows.iter().any(|row| matches!(row, PermissionRow::Category(category) if category.label() == label)),
                "{label} is missing from the permissions tree"
            );
        }

        let repos = rendered(&app_on(Tab::Repos, Mode::Standard));
        assert!(repos.contains("No allowlist"));

        let paths = rendered(&app_on(Tab::Paths, Mode::Standard));
        assert!(paths.contains("No roots"));
        assert!(paths.contains("workspace"));

        let activity = rendered(&app_on(Tab::Activity, Mode::Standard));
        assert!(activity.contains("Nothing yet"));

        let settings = rendered(&app_on(Tab::Settings, Mode::Standard));
        assert!(settings.contains("Rate limit"));
        assert!(settings.contains("change token"));
        assert!(settings.contains("MCP parts"));
        assert!(settings.contains("github"));
        assert!(settings.contains("draw_image"));
        assert!(settings.contains("3dmodel"));
    }

    fn entries() -> Vec<AuditEntry> {
        vec![
            AuditEntry { at: "2026-12-21 10:00:00".into(), tool: "github_whoami".into(), outcome: "ok".into(), detail: "signed in as tester".into() },
            AuditEntry { at: "2026-12-21 10:00:01".into(), tool: "git_push".into(), outcome: "denied".into(), detail: "repository x/y is not on the allowlist".into() },
        ]
    }

    #[test]
    fn the_activity_tab_is_a_navigable_table() {
        let mut app = app_on(Tab::Activity, Mode::Standard);
        app.activity = entries();
        let screen = rendered(&app);
        assert!(screen.contains("Outcome"));
        assert!(screen.contains("github_whoami"));
        assert!(screen.contains("git_push"));

        // Down selects the older call (the table is newest first); the detail follows it.
        app.selected = 0;
        app.move_selection(1);
        assert_eq!(app.selected, 1);
        assert_eq!(app.selected_entry().map(|entry| entry.tool.as_str()), Some("github_whoami"));

        // Enter hands the keys to the detail, and its scroll follows the wrapped text.
        app.activity_focus = ActivityFocus::Detail;
        app.activity = vec![AuditEntry { at: "now".into(), tool: "t".into(), outcome: "ok".into(), detail: "x".repeat(600) }];
        app.selected = 0;
        app.scroll_activity(1, true, 80);
        assert!(app.activity_detail_scroll > 0);
        app.activity_edge(true, 80);
        let bottom = app.activity_detail_scroll;
        app.scroll_activity(1, true, 80);
        assert_eq!(app.activity_detail_scroll, bottom, "the scroll stops at the end of the detail");
    }

    #[test]
    fn a_group_toggle_respects_the_mode_ceiling() {
        let members: Vec<&config::ToolSpec> = TOOLS.iter().filter(|tool| tool.provider() == Provider::GitHub).collect();
        // Read-only hands out reads only, even from a whole provider.
        let (on, skipped) = group_on(Mode::ReadOnly, &members);
        assert!(on.iter().all(|name| config::tool_spec(name).expect("a known tool").tier == Tier::Read));
        assert!(skipped > 0, "the write and admin tools were left out");
        assert!(on.len() + skipped == members.len());
        // Standard keeps admin out; full takes everything.
        let (on, skipped) = group_on(Mode::Standard, &members);
        assert!(on.iter().all(|name| config::tool_spec(name).expect("a known tool").tier != Tier::Admin));
        assert!(skipped > 0);
        let (on, skipped) = group_on(Mode::Full, &members);
        assert_eq!(on.len(), members.len());
        assert_eq!(skipped, 0);
    }

    #[test]
    fn a_pending_confirmation_needs_the_same_action_twice() {
        let mut app = app_on(Tab::Repos, Mode::Standard);
        assert!(!app.confirmed(Confirm::ClearActivity, "clear?"));
        assert_eq!(app.confirm, Some(Confirm::ClearActivity));
        assert!(app.confirmed(Confirm::ClearActivity, "clear?"));
        assert_eq!(app.confirm, None);
        // A different action does not confirm the pending one.
        assert!(!app.confirmed(Confirm::ForgetTotp, "forget?"));
        assert!(!app.confirmed(Confirm::ClearActivity, "clear?"));
        assert!(app.confirmed(Confirm::ClearActivity, "clear?"));
    }

    #[test]
    fn removing_the_last_repository_asks_first() {
        let mut app = app_on(Tab::Repos, Mode::Standard);
        app.config.allowed_repos = vec!["owner/repo".into()];
        app.remove_repo();
        assert_eq!(app.config.allowed_repos, vec!["owner/repo".to_string()], "the first press only asks");
        assert_eq!(app.confirm, Some(Confirm::RemoveLastRepo));
        assert!(app.status.contains("last repository"), "{}", app.status);
    }

    #[test]
    fn removing_the_last_root_asks_first() {
        let mut app = app_on(Tab::Paths, Mode::Standard);
        app.config.allowed_roots = vec!["C:/tmp/art".into()];
        app.remove_root();
        assert_eq!(app.config.allowed_roots, vec!["C:/tmp/art".to_string()], "the first press only asks");
        assert_eq!(app.confirm, Some(Confirm::RemoveLastRoot));
        assert!(app.status.contains("last root"), "{}", app.status);
        // The second press goes ahead.
        app.remove_root();
        assert!(app.config.allowed_roots.is_empty());
        assert_eq!(app.confirm, None);
    }

    #[test]
    fn an_access_request_takes_every_key() {
        let mut app = app_on(Tab::Repos, Mode::Standard);
        app.config.allowed_repos = vec!["owner/repo".into()];
        app.access = Some(crate::media::access::Request {
            id: "1".into(),
            folder: "D:/art".into(),
            reason: "textures".into(),
            at: "now".into(),
            expires: u64::MAX,
        });
        // d would remove the repository on the Repos tab, m would change the mode: neither acts.
        for key in ['d', 'm', 'c'] {
            handle_key(&mut app, KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE), 80);
        }
        handle_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 80);
        assert_eq!(app.config.allowed_repos, vec!["owner/repo".to_string()]);
        assert_eq!(app.confirm, None);
        assert!(!app.quit);
    }

    #[test]
    fn a_consent_prompt_is_modal_and_y_or_n_answers_it() {
        let mut app = app_on(Tab::Repos, Mode::Standard);
        app.config.allowed_repos = vec!["owner/repo".into()];
        app.consent = Some(crate::mcp::ConsentPrompt { id: u64::MAX, tool: "github_delete_repository".into(), summary: "delete owner/repo".into() });
        let screen = rendered(&app);
        assert!(screen.contains("github_delete_repository"));
        assert!(screen.contains("delete owner/repo"));
        // Nothing acts behind it, not even d on the Repos tab.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), 80);
        assert_eq!(app.config.allowed_repos, vec!["owner/repo".to_string()]);
        assert_eq!(app.confirm, None);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), 80);
        assert!(app.consent.is_none());
    }

    #[test]
    fn pasted_text_is_one_line() {
        let mut app = app_on(Tab::Settings, Mode::Standard);
        app.input = Some(InputField::new(InputKind::Token, String::new()));
        handle_paste(&mut app, "  ghp_token\r\nwith\u{1b}more  ");
        let field = app.input.as_ref().expect("the field");
        assert_eq!(field.text, "ghp_tokenwithmore");
        // A path field keeps its spaces, but no line breaks.
        let mut app = app_on(Tab::Paths, Mode::Standard);
        app.input = Some(InputField::new(InputKind::Workspace, String::new()));
        handle_paste(&mut app, "C:/my folder\r\n");
        assert_eq!(app.input.as_ref().expect("the field").text, "C:/my folder");
    }

    #[test]
    fn a_second_action_does_not_drop_the_first() {
        let mut app = app_on(Tab::Settings, Mode::Standard);
        // A sign-in check in flight: a new token is not started over it.
        let (sender, receiver) = mpsc::channel::<Result<AccountUpdate, String>>();
        app.account_rx = Some(receiver);
        app.submit_token("ghp_x".into());
        assert!(app.status.contains("waiting for the previous account check"), "{}", app.status);
        drop(sender);
        // The About save is not started over an action in flight either.
        let (sender, receiver) = mpsc::channel::<Result<String, String>>();
        app.action_rx = Some(receiver);
        app.about = Some(AboutEditor { repo: "o/r".into(), fields: Default::default(), active: 0, loading: false });
        app.save_about();
        assert!(app.about.is_some(), "the editor stays open");
        assert!(app.status.contains("waiting for the previous action"), "{}", app.status);
        drop(sender);
    }

    #[test]
    fn tool_output_is_stripped_of_terminal_escapes() {
        assert_eq!(sanitized("a\u{1b}[31mred\u{7}\nline\tend"), "a[31mred\nline\tend");
        let mut app = app_on(Tab::Activity, Mode::Standard);
        app.activity = vec![AuditEntry {
            at: "now".into(),
            tool: "github_get_file".into(),
            outcome: "ok".into(),
            detail: "\u{1b}[2Jwiped".into(),
        }];
        let screen = rendered(&app);
        assert!(screen.contains("wiped"));
        assert!(!screen.contains('\u{1b}'));
    }

    #[test]
    fn a_dead_worker_ends_its_stuck_state() {
        let mut app = app_on(Tab::Dashboard, Mode::Standard);
        // poll_account: a receiver whose sender is gone must not leave "checking..." forever.
        let (sender, receiver) = mpsc::channel::<Result<AccountUpdate, String>>();
        drop(sender);
        app.account_rx = Some(receiver);
        app.poll_account();
        assert!(app.account.as_deref().unwrap_or("").contains("ended without a result"));
        assert!(app.rate.is_some());
        // poll_about: the editor stops loading.
        let (sender, receiver) = mpsc::channel::<Result<[String; 3], String>>();
        drop(sender);
        app.about = Some(AboutEditor { repo: "o/r".into(), fields: Default::default(), active: 0, loading: true });
        app.about_rx = Some(receiver);
        app.poll_about();
        assert!(!app.about.as_ref().expect("the editor").loading);
        assert!(app.status.contains("ended without a result"));
    }

    #[test]
    #[cfg(windows)]
    fn a_drive_relative_workspace_is_refused() {
        let mut app = app_on(Tab::Paths, Mode::Standard);
        app.set_workspace("C:folder");
        assert_eq!(app.config.workspace, None, "the ambiguous path was not saved");
        assert!(app.status.contains("drive-relative"), "{}", app.status);
    }

    #[test]
    fn the_token_field_is_masked() {
        let mut app = app_on(Tab::Settings, Mode::Standard);
        app.input = Some(InputField::new(InputKind::Token, "ghp_supersecret"));
        let screen = rendered(&app);
        assert!(!screen.contains("supersecret"));
        assert!(screen.contains('•'));
    }

    #[test]
    fn a_waiting_one_time_code_is_asked_for_in_the_tui() {        let mut app = app_on(Tab::Dashboard, Mode::Standard);
        app.otp = Some(crate::otp::Request { id: "1".into(), at: "now".into(), reason: "test".into(), expires: u64::MAX });
        let screen = rendered(&app);
        assert!(screen.contains("one-time code"));
        app.input = Some(InputField::new(InputKind::Otp, "123456"));
        let screen = rendered(&app);
        assert!(screen.contains("123456"));
        // With a saved TOTP key the code is generated and Enter sends it.
        app.totp = Some(crate::totp::Key::parse("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap());
        app.input = Some(InputField::new(InputKind::Otp, String::new()));
        let screen = rendered(&app);
        assert!(screen.contains("press Enter to send"));
    }

    #[test]
    fn a_pending_access_request_is_shown_and_its_minutes_adjust() {
        let mut app = app_on(Tab::Dashboard, Mode::Standard);
        app.access = Some(crate::media::access::Request {
            id: "1".into(),
            folder: "D:/art".into(),
            reason: "textures".into(),
            at: "now".into(),
            expires: u64::MAX,
        });
        let screen = rendered(&app);
        assert!(screen.contains("D:/art"));
        assert!(screen.contains("textures"));
        assert!(screen.contains("allow"));
        assert!(screen.contains("deny"));
        // + / - change the duration without writing an answer.
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE), 80);
        assert_eq!(app.access_minutes, crate::media::access::DEFAULT_MINUTES + 5);
        handle_key(&mut app, KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE), 80);
        assert_eq!(app.access_minutes, crate::media::access::DEFAULT_MINUTES);
    }

    #[test]
    fn long_paths_fold_from_the_left() {
        assert_eq!(elide_path("C:/x/easy-mcp.exe"), "C:/x/easy-mcp.exe");
        let long = "D:\\Table\\BackupFile\\Sync\\development\\Projects\\github_mcp\\target\\release\\easy-mcp.exe";
        let elided = elide_path(long);
        assert!(elided.starts_with('…'));
        assert!(elided.ends_with("easy-mcp.exe"));
        assert_eq!(elided.chars().count(), 53);
    }

    #[test]
    fn the_about_editor_draws_its_fields() {
        let mut app = app_on(Tab::Repos, Mode::Standard);
        app.about = Some(AboutEditor {
            repo: "Terramin/Easy-Github-MCP".into(),
            fields: ["a description".into(), "https://example.com".into(), "rust, mcp".into()],
            active: 1,
            loading: false,
        });
        let screen = rendered(&app);
        assert!(screen.contains("About Terramin/Easy-Github-MCP"));
        assert!(screen.contains("Description"));
        assert!(screen.contains("https://example.com_"));
        assert!(screen.contains("rust, mcp"));
    }

    #[test]
    fn folding_hides_and_shows_tools() {
        let mut app = app_on(Tab::Permissions, Mode::Standard);
        let has_draw_create = |app: &App| app.permission_rows().iter().any(|row| matches!(row, PermissionRow::Tool(tool) if tool.name == "draw_create"));
        let rows = app.permission_rows();
        app.selected = rows.iter().position(|row| matches!(row, PermissionRow::Provider(Provider::Images))).expect("Images");
        assert!(has_draw_create(&app));
        app.fold_selected();
        assert!(!has_draw_create(&app), "a folded provider hides its tools");
        app.fold_selected();
        assert!(has_draw_create(&app));
        // `f` folds everything down to the provider headers, and opens it all again.
        app.fold_all();
        assert_eq!(app.permission_rows().len(), Provider::ALL.len());
        app.fold_all();
        assert!(app.permission_rows().len() > Provider::ALL.len());
    }

    #[test]
    fn the_paths_tab_shows_roots_and_workspace() {
        let mut app = app_on(Tab::Paths, Mode::Standard);
        app.config.allowed_roots = vec!["C:/tmp/art".into()];
        app.config.workspace = Some("C:/tmp/work".into());
        app.input = Some(InputField::new(InputKind::Root, "D:/more"));
        let screen = rendered(&app);
        assert!(screen.contains("C:/tmp/art"));
        assert!(screen.contains("C:/tmp/work"));
        assert!(screen.contains("D:/more"));
    }

    #[test]
    fn help_lists_the_tab_keys() {
        let mut app = app_on(Tab::Permissions, Mode::Standard);
        app.help = true;
        let screen = rendered(&app);
        assert!(screen.contains("Help"));
        assert!(screen.contains("fold"));
        assert!(screen.contains("this help"));
    }

    fn css(color: Color, fallback: &str) -> String {
        match color {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            Color::Black => "#000000".into(),
            Color::Red => "#e5484d".into(),
            Color::Green => "#46a758".into(),
            Color::Yellow => "#f5d90a".into(),
            Color::Magenta => "#d6409f".into(),
            Color::Cyan => "#00a2c7".into(),
            Color::White => "#ffffff".into(),
            Color::Gray => "#8b8b93".into(),
            Color::DarkGray => "#3f3f46".into(),
            _ => fallback.into(),
        }
    }

    fn escape_html(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    fn push_run(html: &mut String, text: &str, fg: &str, bg: &str) {
        if text.is_empty() {
            return;
        }
        let mut style = format!("color:{fg}");
        if !bg.is_empty() {
            style.push_str(&format!(";background:{bg}"));
        }
        html.push_str(&format!("<span style=\"{style}\">{}</span>", escape_html(text)));
    }

    /// The exact frame the TUI would draw, as an HTML page - what the README screenshot is made
    /// from. Cell colors and glyphs come straight from the terminal buffer.
    fn frame_as_html(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        terminal.draw(|frame| draw(frame, app)).expect("draw");
        let buffer = terminal.backend().buffer();
        let mut html = String::from(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>easy-mcp TUI</title>\
             <style>html,body{margin:0;background:#0c0c0f}pre{display:inline-block;margin:0;padding:20px 24px;\
             font:15px/1.25 Consolas,'Cascadia Mono','Courier New',monospace;color:#e4e4e7}</style>\
             </head><body><pre>",
        );
        for y in 0..height {
            let mut text = String::new();
            let mut fg = String::new();
            let mut bg = String::new();
            for x in 0..width {
                let cell = &buffer.content()[(y * width + x) as usize];
                let cell_fg = css(cell.fg, "#e4e4e7");
                let cell_bg = css(cell.bg, "");
                if fg.is_empty() {
                    fg = cell_fg;
                    bg = cell_bg;
                } else if fg != cell_fg || bg != cell_bg {
                    push_run(&mut html, &text, &fg, &bg);
                    text.clear();
                    fg = cell_fg;
                    bg = cell_bg;
                }
                text.push_str(cell.symbol());
            }
            push_run(&mut html, &text, &fg, &bg);
            html.push('\n');
        }
        html.push_str("</pre></body></html>");
        html
    }

    /// Dev aid, not an assertion: `EASY_MCP_PREVIEW=<path> cargo test preview_dump` writes the
    /// selected tab as HTML (`EASY_MCP_PREVIEW_TAB`, default Permissions; `EASY_MCP_PREVIEW_HELP=1`
    /// opens the help overlay) - what the README's screenshot is taken from. Silent without the
    /// variable.
    #[test]
    fn preview_dump() {
        let Ok(path) = std::env::var("EASY_MCP_PREVIEW") else { return };
        let tab = match std::env::var("EASY_MCP_PREVIEW_TAB").unwrap_or_default().as_str() {
            "dashboard" => Tab::Dashboard,
            "repos" => Tab::Repos,
            "paths" => Tab::Paths,
            "activity" => Tab::Activity,
            "settings" => Tab::Settings,
            _ => Tab::Permissions,
        };
        let mut app = app_on(tab, Mode::Standard);
        app.account = Some("signed in as Terramin".into());
        app.rate = Some("4820 of 5000 left, resets 21:40".into());
        app.parts = Part::ALL.into_iter().map(|part| (part, Connection::Connected)).collect();
        app.config.allowed_repos = vec!["Terramin/Easy-Github-MCP".into()];
        app.config.allowed_roots = vec!["D:/Table/art".into()];
        app.config.workspace = Some("D:/Table/BackupFile/Sync/development/Projects/github_mcp".into());
        app.help = std::env::var("EASY_MCP_PREVIEW_HELP").is_ok();
        std::fs::write(&path, frame_as_html(&app, 116, 42)).expect("write preview");
    }
}
