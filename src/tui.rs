//! The terminal UI: sign-in, what the agent may do, where, and how often. It edits the same
//! config the MCP server reads on every call, so changes apply to a running agent immediately.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Gauge, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

use crate::audit::{self, AuditEntry};
use crate::config::{self, Category, Config, Mode, Tier, TOOLS};
use crate::github;
use crate::opencode::{self, Connection};
use crate::processes;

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
    Activity,
    Running,
    Settings,
}

impl Tab {
    const ALL: [Tab; 6] = [Tab::Dashboard, Tab::Permissions, Tab::Repos, Tab::Activity, Tab::Running, Tab::Settings];

    fn title(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dashboard",
            Tab::Permissions => "Permissions",
            Tab::Repos => "Repos",
            Tab::Activity => "Activity",
            Tab::Running => "Running",
            Tab::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Token,
    Repo,
    /// A GitHub one-time code, asked for by the MCP server mid-call (see otp).
    Otp,
    /// The base32 TOTP secret (see totp).
    Totp,
}

/// One line of the permissions list: a category header or a tool under it.
#[derive(Clone, Copy)]
enum PermissionRow {
    Category(Category),
    Tool(&'static config::ToolSpec),
}

fn permission_rows() -> Vec<PermissionRow> {
    let mut rows = Vec::new();
    for category in Category::ALL {
        rows.push(PermissionRow::Category(category));
        for tool in TOOLS.iter().filter(|tool| tool.category == category) {
            rows.push(PermissionRow::Tool(tool));
        }
    }
    rows
}

struct InputField {
    kind: InputKind,
    text: String,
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
    connection: Connection,
    action_rx: Option<Receiver<Result<String, String>>>,
    selected: usize,
    input: Option<InputField>,
    activity: Vec<AuditEntry>,
    activity_at: Instant,
    /// The other github-mcp processes, for the Running tab.
    instances: Vec<processes::Instance>,
    instances_at: Instant,
    /// The repository About being edited (Repos tab), and the load in flight.
    about: Option<AboutEditor>,
    about_rx: Option<Receiver<Result<[String; 3], String>>>,
    /// A server waiting for a two-factor code (see otp).
    otp: Option<crate::otp::Request>,
    /// The stored TOTP key, if any - then the code for a waiting call is generated here.
    totp: Option<crate::totp::Key>,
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
        let mut app = App {
            tab: Tab::Dashboard,
            config: config::load(),
            account: None,
            rate: None,
            account_rx: None,
            connection: opencode::status(&std::env::current_exe().unwrap_or_default()),
            action_rx: None,
            selected: 0,
            input: None,
            activity: audit::tail(200),
            activity_at: Instant::now(),
            instances: Vec::new(),
            instances_at: Instant::now(),
            about: None,
            about_rx: None,
            otp: None,
            totp: crate::totp::stored(),
            status: String::new(),
            quit: false,
        };
        app.refresh_account();
        app
    }

    /// The account check is a network round-trip; keep it off the draw loop.
    fn refresh_account(&mut self) {
        self.account = None;
        self.rate = None;
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = github::whoami().map(|login| {
                let rate = github::rate_limit().ok().map(|rate| format!("{} of {} left, resets {}", rate.remaining, rate.limit, rate.reset));
                AccountUpdate { account: format!("signed in as {login}"), rate }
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
            Ok(Err(message)) => self.account = Some(format!("not signed in ({message})")),
            Err(TryRecvError::Empty) => self.account_rx = Some(receiver),
            Err(TryRecvError::Disconnected) => {}
        }
    }

    fn list_len(&self) -> usize {
        match self.tab {
            Tab::Permissions => permission_rows().len(),
            Tab::Repos => self.config.allowed_repos.len(),
            Tab::Running => self.instances.len(),
            _ => 0,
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
        if tab == Tab::Running {
            self.refresh_instances();
        }
    }

    /// The other github-mcp processes (MCP servers a client started, other TUIs, trays).
    fn refresh_instances(&mut self) {
        self.instances = processes::instances();
        self.selected = self.selected.min(self.instances.len().saturating_sub(1));
        self.instances_at = Instant::now();
    }

    fn stop_instance(&mut self) {
        let Some(instance) = self.instances.get(self.selected) else { return };
        if instance.is_self {
            self.status = "that is this TUI - press q to quit it".into();
            return;
        }
        self.status = match processes::stop(instance.pid) {
            Ok(message) => message,
            Err(error) => error,
        };
        self.refresh_instances();
    }

    /// A tray icon detached from this terminal: it outlives the TUI.
    fn start_tray(&mut self) {
        let exe = std::env::current_exe().unwrap_or_default();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            self.status = match std::process::Command::new(exe).arg("tray").creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW).spawn() {
                Ok(_) => "tray icon started - it keeps running after this TUI closes".into(),
                Err(error) => format!("could not start the tray: {error}"),
            };
        }
        #[cfg(not(windows))]
        {
            let _ = exe;
            self.status = "the tray is a Windows feature".into();
        }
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
            Err(TryRecvError::Disconnected) => {}
        }
    }

    /// Writes the edited About back: description and homepage on the repository, topics on
    /// theirs (it is a separate endpoint).
    fn save_about(&mut self) {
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

    /// Toggles the selected line: one tool, or every tool of a category at once. Either way the
    /// mode becomes custom, since the result is a hand-picked list.
    fn toggle_permission(&mut self) {
        let rows = permission_rows();
        let Some(row) = rows.get(self.selected) else { return };
        let mut enabled = self.config.effective();
        let (label, turn_on) = match row {
            PermissionRow::Tool(tool) => {
                let turn_on = !enabled.iter().any(|name| name == tool.name);
                if turn_on {
                    enabled.push(tool.name.to_string());
                } else {
                    enabled.retain(|name| name != tool.name);
                }
                (tool.name.to_string(), turn_on)
            }
            PermissionRow::Category(category) => {
                let members: Vec<&str> = TOOLS.iter().filter(|tool| tool.category == *category).map(|tool| tool.name).collect();
                let all_on = members.iter().all(|name| enabled.iter().any(|enabled| enabled == name));
                if all_on {
                    enabled.retain(|name| !members.contains(&name.as_str()));
                } else {
                    for name in &members {
                        if !enabled.iter().any(|enabled| enabled == name) {
                            enabled.push(name.to_string());
                        }
                    }
                }
                (category.label().to_string(), !all_on)
            }
        };
        self.config.mode = Mode::Custom;
        self.config.enabled = enabled;
        self.status = format!("{label} {}", if turn_on { "enabled" } else { "disabled" });
        self.save();
    }

    fn add_repo(&mut self, repo: &str) {
        let repo = repo.trim();
        let valid = repo.split('/').count() == 2 && !repo.chars().any(char::is_whitespace);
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
        if self.selected < self.config.allowed_repos.len() {
            let removed = self.config.allowed_repos.remove(self.selected);
            self.selected = self.selected.saturating_sub(1);
            self.status = format!("removed: {removed}");
            self.save();
        }
    }

    fn adjust_rate_limit(&mut self, delta: i64) {
        let next = (self.config.rate_limit_per_minute as i64 + delta).clamp(1, 600);
        self.config.rate_limit_per_minute = next as u32;
        self.status = format!("rate limit: {next}/minute");
        self.save();
    }

    /// Register this binary with OpenCode, or take it out again when it is already in.
    fn start_opencode_action(&mut self) {
        let exe = std::env::current_exe().unwrap_or_default();
        let disconnect = matches!(self.connection, Connection::Connected);
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = if disconnect { opencode::disconnect() } else { opencode::connect(&exe) };
            let _ = sender.send(result);
        });
        self.action_rx = Some(receiver);
        self.status = if disconnect { "disconnecting from OpenCode...".into() } else { "connecting to OpenCode...".into() };
    }

    fn poll_action(&mut self) {
        let Some(receiver) = self.action_rx.take() else { return };
        match receiver.try_recv() {
            Ok(Ok(message)) => {
                self.status = message;
                self.connection = opencode::status(&std::env::current_exe().unwrap_or_default());
            }
            Ok(Err(error)) => self.status = error,
            Err(TryRecvError::Empty) => self.action_rx = Some(receiver),
            Err(TryRecvError::Disconnected) => {}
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
                self.otp = Some(request);
                // Never steal keys from a field (or the About editor) the user is in; 'o' reopens it.
                if self.input.is_none() && self.about.is_none() {
                    self.input = Some(InputField { kind: InputKind::Otp, text: String::new() });
                }
            }
        }
    }

    fn submit_input(&mut self) {
        let Some(field) = self.input.take() else { return };
        match field.kind {
            InputKind::Repo => self.add_repo(&field.text),
            InputKind::Token => self.submit_token(field.text),
            InputKind::Otp => {
                let Some(request) = self.otp.clone() else { return };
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
        self.status = "checking the token...".into();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| {
                let user = github::api(&token, "GET", "/user", None)?;
                let login = user.get("login").and_then(serde_json::Value::as_str).unwrap_or("unknown").to_string();
                if let Some((username, _)) = github::stored_sign_in() {
                    github::credential("reject", &username, None)?;
                }
                github::credential("approve", &login, Some(&token))?;
                Ok(AccountUpdate { account: format!("signed in as {login}"), rate: None })
            })();
            let _ = sender.send(result);
        });
        self.account_rx = Some(receiver);
    }

    fn logout(&mut self) {
        match github::stored_sign_in() {
            Some((username, _)) => match github::credential("reject", &username, None) {
                Ok(()) => {
                    self.status = format!("signed out of {username}");
                    self.refresh_account();
                }
                Err(error) => self.status = error,
            },
            None => self.status = "nothing stored to sign out from".into(),
        }
    }
}

pub fn run() -> Result<(), String> {
    let mut terminal = ratatui::try_init().map_err(|error| format!("could not start the terminal UI: {error}"))?;
    // Bracketed paste hands a pasted URL or secret over as one event instead of a key storm.
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste);
    let mut app = App::new();
    let outcome = event_loop(&mut terminal, &mut app);
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
    ratatui::restore();
    outcome
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<(), String> {
    while !app.quit {
        terminal.draw(|frame| draw(frame, app)).map_err(|error| error.to_string())?;
        if event::poll(Duration::from_millis(150)).map_err(|error| error.to_string())? {
            match event::read().map_err(|error| error.to_string())? {
                Event::Key(key) if key.kind == KeyEventKind::Press => handle_key(app, key),
                Event::Paste(text) => handle_paste(app, &text),
                _ => {}
            }
        }
        app.poll_account();
        app.poll_action();
        app.poll_about();
        app.poll_otp();
        if app.tab == Tab::Activity && app.activity_at.elapsed() >= Duration::from_secs(1) {
            app.activity = audit::tail(200);
            app.activity_at = Instant::now();
        }
        if app.tab == Tab::Running && app.instances_at.elapsed() >= Duration::from_secs(1) {
            app.refresh_instances();
        }
    }
    Ok(())
}

fn handle_key(app: &mut App, key: KeyEvent) {
    if app.input.is_some() {
        handle_input_key(app, key);
        return;
    }
    // The About editor takes raw text (q is a letter there), so it sees keys before the shortcuts.
    if app.about.is_some() {
        handle_about_key(app, key);
        return;
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => app.quit = true,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => app.quit = true,
        KeyCode::Tab => next_tab(app, 1),
        KeyCode::BackTab => next_tab(app, -1),
        KeyCode::Char(digit @ '1'..='6') => app.set_tab(Tab::ALL[digit as usize - '1' as usize]),
        KeyCode::Up => app.move_selection(-1),
        KeyCode::Down => app.move_selection(1),
        KeyCode::Enter | KeyCode::Char(' ') => match app.tab {
            Tab::Permissions => app.toggle_permission(),
            Tab::Repos => app.input = Some(InputField { kind: InputKind::Repo, text: String::new() }),
            Tab::Running => app.stop_instance(),
            _ => {}
        },
        KeyCode::Char('k') if app.tab == Tab::Running => app.stop_instance(),
        KeyCode::Char('y') if app.tab == Tab::Settings => app.start_tray(),
        KeyCode::Char('o') if app.otp.is_some() && app.input.is_none() => {
            app.input = Some(InputField { kind: InputKind::Otp, text: String::new() });
        }
        KeyCode::Char('m') if matches!(app.tab, Tab::Permissions | Tab::Settings) => app.cycle_mode(),
        KeyCode::Char('c') if matches!(app.tab, Tab::Dashboard | Tab::Settings) => app.start_opencode_action(),
        KeyCode::Char('a') if app.tab == Tab::Repos => app.input = Some(InputField { kind: InputKind::Repo, text: String::new() }),
        KeyCode::Char('e') if app.tab == Tab::Repos => app.start_about_editor(),
        KeyCode::Delete | KeyCode::Char('d') if app.tab == Tab::Repos => app.remove_repo(),
        KeyCode::Delete | KeyCode::Char('d') if app.tab == Tab::Activity => {
            app.status = match audit::clear() {
                Ok(()) => "activity history cleared".into(),
                Err(error) => error,
            };
            app.activity = audit::tail(200);
        }
        KeyCode::Char('t') if app.tab == Tab::Settings => app.input = Some(InputField { kind: InputKind::Token, text: String::new() }),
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
        KeyCode::Char('k') if app.tab == Tab::Settings => app.input = Some(InputField { kind: InputKind::Totp, text: String::new() }),
        KeyCode::Char('d') if app.tab == Tab::Settings => match crate::totp::forget() {
            Ok(()) => {
                app.totp = None;
                app.status = "TOTP key removed".into();
            }
            Err(error) => app.status = error,
        },
        _ => {}
    }
}

fn next_tab(app: &mut App, delta: isize) {
    let index = Tab::ALL.iter().position(|tab| *tab == app.tab).unwrap_or(0) as isize;
    let len = Tab::ALL.len() as isize;
    app.set_tab(Tab::ALL[(index + delta).rem_euclid(len) as usize]);
}

fn handle_input_key(app: &mut App, key: KeyEvent) {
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
        KeyCode::Char(character) => Action::Push(character),
        _ => return,
    };
    match action {
        Action::Cancel => app.input = None,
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
/// for an otpauth URI, long enough that key-by-key entry would be a chore.
fn handle_paste(app: &mut App, text: &str) {
    if let Some(field) = &mut app.input {
        field.text.push_str(text.trim());
    } else if let Some(about) = &mut app.about {
        about.fields[about.active].push_str(text.trim());
    }
}

/// Keys inside the About editor: Tab/arrows switch field, Enter saves, Esc drops it.
fn handle_about_key(app: &mut App, key: KeyEvent) {
    if app.about.is_none() {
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
        Tab::Activity => draw_activity(frame, app, body),
        Tab::Running => draw_running(frame, app, body),
        Tab::Settings => draw_settings(frame, app, body),
    }
    draw_footer(frame, app, footer);
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let [title_line, tabs_line] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
    let account = app.account.clone().unwrap_or_else(|| "checking the sign-in...".into());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("● ", Style::default().fg(ACCENT)),
            Span::styled("github-mcp", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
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

/// The connection as (headline, detail, color). The detail holds what does not fit on the
/// headline: a path, elided from the left because the file name is the part that matters.
fn connection_line(connection: &Connection) -> (String, Option<String>, Color) {
    match connection {
        Connection::Connected => ("connected".into(), None, OK),
        Connection::Disabled => ("disabled in OpenCode's config".into(), None, WARN),
        Connection::Absent => ("not connected".into(), None, MUTED),
        Connection::Elsewhere(what) if what.contains(['\\', '/']) => ("connected to another build".into(), Some(elide_path(what)), WARN),
        Connection::Elsewhere(what) => (what.clone(), None, WARN),
        Connection::Unknown(reason) => ("unknown state".into(), Some(reason.clone()), WARN),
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
    let (connection, connection_detail, connection_color) = connection_line(&app.connection);
    let key = |text: &'static str| Span::styled(format!("{text:<13}"), Style::default().fg(MUTED));
    let lines = vec![
        Line::from(vec![key("Account"), Span::styled(app.account.clone().unwrap_or_else(|| "checking...".into()), Style::default().fg(Color::Gray))]),
        Line::from(vec![key("Mode"), Span::styled(app.config.mode.to_string(), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))]),
        Line::from(vec![
            key("OpenCode"),
            Span::styled(connection, Style::default().fg(connection_color)),
            Span::styled(connection_detail.map(|detail| format!("  {detail}")).unwrap_or_default(), Style::default().fg(MUTED)),
        ]),
        Line::from(vec![key("API quota"), Span::raw(app.rate.clone().unwrap_or_else(|| "checking...".into()))]),
        Line::from(""),
        Line::from(vec![key("Repos"), Span::raw(if app.config.allowed_repos.is_empty() { "all repositories".to_string() } else { app.config.allowed_repos.join(", ") })]),
        Line::from(vec![key("Rate limit"), Span::raw(format!("{} calls/minute", app.config.rate_limit_per_minute))]),
        Line::from(""),
        Line::from(vec![key("Config"), Span::styled(config::config_path().display().to_string(), Style::default().fg(MUTED))]),
        Line::from(vec![key("Audit"), Span::styled(audit::audit_path().display().to_string(), Style::default().fg(MUTED))]),
    ];
    let [lines_area, gauge_area] = Layout::vertical([Constraint::Length(10), Constraint::Length(3)]).areas(inner);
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
        Paragraph::new(vec![Line::from(mode_chips(app.config.mode)), Line::from(Span::styled("toggling a tool or a category switches to custom mode", Style::default().fg(MUTED)))]),
        mode_area,
    );
    let items: Vec<ListItem> = permission_rows()
        .iter()
        .map(|row| match row {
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
                ListItem::new(Line::from(vec![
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
                    Span::styled(if on { "   [x] " } else { "   [ ] " }, if on { Style::default().fg(OK) } else { Style::default().fg(MUTED) }),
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
    let block = panel("Repos - the agent may only touch these (empty = all)");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let input_height = if app.input.is_some() { 1 } else { 0 };
    let [list_area, input_area] = Layout::vertical([Constraint::Min(0), Constraint::Length(2 + input_height)]).areas(inner);
    if app.config.allowed_repos.is_empty() {
        let empty = Paragraph::new(Span::styled("No allowlist: every repository the account can reach.", Style::default().fg(MUTED)))
            .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(empty, list_area);
    } else {
        let items: Vec<ListItem> = app.config.allowed_repos.iter().map(|repo| ListItem::new(repo.clone())).collect();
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

fn draw_about(frame: &mut Frame, area: Rect, about: &AboutEditor) {
    let block = panel(&format!("About {}", about.repo));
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
                    if active { format!("{}_", about.fields[index]) } else { about.fields[index].clone() },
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
    let lines: Vec<Line> = app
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
            Line::from(vec![
                Span::styled(format!(" {} ", entry.at), Style::default().fg(MUTED)),
                Span::styled(format!(" {:<6} ", entry.outcome), Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Span::styled(format!("{:<32}", entry.tool), Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(entry.detail.clone(), Style::default().fg(MUTED)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_running(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Running - other github-mcp processes (k stops the selected one)");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if app.instances.is_empty() {
        let empty = Paragraph::new(Span::styled("No other github-mcp processes are running.", Style::default().fg(MUTED)))
            .alignment(ratatui::layout::Alignment::Center);
        frame.render_widget(empty, inner);
        return;
    }
    let items: Vec<ListItem> = app
        .instances
        .iter()
        .map(|instance| {
            let kind = if instance.is_self {
                "tui (this)"
            } else if instance.command.contains("serve") {
                "mcp server"
            } else if instance.command.contains("tray") {
                "tray"
            } else {
                "tui"
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!(" {:>7} ", instance.pid), Style::default().fg(READ).add_modifier(Modifier::BOLD)),
                Span::styled(format!("{:<11}", kind), Style::default().fg(ACCENT)),
                Span::styled(format!("{}  ", instance.started), Style::default().fg(MUTED)),
                Span::styled(instance.command.clone(), Style::default().fg(MUTED)),
            ]))
        })
        .collect();
    let list = List::new(items)
        .highlight_style(Style::default().bg(Color::Rgb(39, 39, 45)).add_modifier(Modifier::BOLD))
        .highlight_symbol(">");
    let mut state = ListState::default().with_selected(Some(app.selected));
    frame.render_stateful_widget(list, inner, &mut state);
}

fn draw_settings(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel("Settings");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (connection, connection_detail, connection_color) = connection_line(&app.connection);
    let label = |text: &'static str| Span::styled(format!("{text:<12}"), Style::default().fg(MUTED));
    let section = |text: &'static str| Line::from(Span::styled(text, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)));
    let key = |text: &'static str| Span::styled(text, Style::default().add_modifier(Modifier::BOLD));
    let action = if matches!(app.connection, Connection::Connected) { "c disconnects" } else { "c connects" };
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
        section("Two-factor"),
        Line::from(vec![
            Span::raw("  "),
            label("TOTP key"),
            Span::styled(if app.totp.is_some() { "set" } else { "not set" }, Style::default().fg(WRITE)),
            Span::styled("   k sets a base32 secret, d forgets it", Style::default().fg(MUTED)),
        ]),
        Line::from(""),
        section("OpenCode"),
        Line::from(vec![
            Span::raw("  "),
            label("github MCP"),
            Span::styled(connection, Style::default().fg(connection_color)),
            Span::styled(connection_detail.map(|detail| format!("  {detail}")).unwrap_or_default(), Style::default().fg(MUTED)),
            Span::styled(format!("   {action}"), Style::default().fg(MUTED)),
        ]),
        Line::from(vec![
            Span::raw("  "),
            label("Tray"),
            Span::styled("y", Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(" puts an icon in the notification area (keeps running after quit)", Style::default().fg(MUTED)),
        ]),
        Line::from(""),
        section("Sign-in"),
        Line::from(vec![Span::raw("  "), label("Account"), Span::styled(app.account.clone().unwrap_or_else(|| "checking...".into()), Style::default().fg(Color::Gray))]),
        Line::from(vec![
            Span::raw("  "),
            label("Actions"),
            key("t"), Span::styled(" change token   ", Style::default().fg(MUTED)),
            key("l"), Span::styled(" sign out   ", Style::default().fg(MUTED)),
            key("r"), Span::styled(" refresh", Style::default().fg(MUTED)),
        ]),
    ];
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
    let line = if let Some(InputField { kind: InputKind::Otp, text }) = &app.input {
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
    } else if let Some(request) = &app.otp {
        // A server is waiting for the code: it is entered here, not in the chat client. The
        // reason travels with the request, so the user sees what GitHub is asking about.
        let mut line = vec![Span::styled(" GitHub is waiting for a one-time code", Style::default().fg(WARN))];
        if !request.reason.is_empty() {
            line.push(Span::styled(format!(" ({})", request.reason), Style::default().fg(MUTED)));
        }
        line.push(Span::styled(" - press ", Style::default().fg(WARN)));
        line.push(Span::styled("o", Style::default().fg(WARN).add_modifier(Modifier::BOLD)));
        line.push(Span::styled(" to enter it", Style::default().fg(WARN)));
        Line::from(line)
    } else if app.input.is_some() {
        hint(&[("Enter", "save"), ("Esc", "cancel")])
    } else {
        match app.tab {
            Tab::Dashboard => hint(&[("Tab", "tabs"), ("1-5", "jump"), ("c", "opencode"), ("r", "refresh"), ("q", "quit")]),
            Tab::Permissions => hint(&[("Up/Down", "select"), ("Space", "toggle"), ("m", "mode"), ("q", "quit")]),
            Tab::Repos => hint(&[("Up/Down", "select"), ("a", "add"), ("d", "remove"), ("e", "about"), ("q", "quit")]),
            Tab::Activity => hint(&[("d", "clear history"), ("Tab", "tabs"), ("q", "quit")]),
            Tab::Running => hint(&[("k", "stop"), ("Tab", "tabs"), ("q", "quit")]),
            Tab::Settings => hint(&[("m", "mode"), ("+/-", "limit"), ("x", "confirm"), ("p", "requests"), ("k", "totp"), ("y", "tray"), ("t", "token"), ("l", "sign out"), ("c", "opencode"), ("q", "quit")]),
        }
    };
    let lines = vec![line, Line::from(Span::styled(app.status.clone(), Style::default().fg(ACCENT)))];
    frame.render_widget(Paragraph::new(lines), area);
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
            connection: Connection::Absent,
            action_rx: None,
            selected: 0,
            input: None,
            activity: Vec::new(),
            activity_at: Instant::now(),
            instances: Vec::new(),
            instances_at: Instant::now(),
            about: None,
            about_rx: None,
            otp: None,
            totp: None,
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
        assert!(permissions.contains("ACCOUNT"));
        assert!(permissions.contains("PULL REQUESTS"));
        assert!(permissions.contains("github_whoami"));
        assert!(permissions.contains("[x]"));
        // Admin tools stay off in read-only mode.
        assert!(permissions.contains("[ ]"));
        assert!(permissions.contains("github_merge_pull_request"));

        let repos = rendered(&app_on(Tab::Repos, Mode::Standard));
        assert!(repos.contains("No allowlist"));

        let activity = rendered(&app_on(Tab::Activity, Mode::Standard));
        assert!(activity.contains("Nothing yet"));

        let running = rendered(&app_on(Tab::Running, Mode::Standard));
        assert!(running.contains("No other github-mcp processes"));

        let settings = rendered(&app_on(Tab::Settings, Mode::Standard));
        assert!(settings.contains("Rate limit"));
        assert!(settings.contains("change token"));
    }

    #[test]
    fn the_token_field_is_masked() {
        let mut app = app_on(Tab::Settings, Mode::Standard);
        app.input = Some(InputField { kind: InputKind::Token, text: "ghp_supersecret".into() });
        let screen = rendered(&app);
        assert!(!screen.contains("supersecret"));
        assert!(screen.contains('•'));
    }

    #[test]
    fn a_waiting_one_time_code_is_asked_for_in_the_tui() {        let mut app = app_on(Tab::Dashboard, Mode::Standard);
        app.otp = Some(crate::otp::Request { id: "1".into(), at: "now".into(), reason: "test".into() });
        let screen = rendered(&app);
        assert!(screen.contains("one-time code"));
        app.input = Some(InputField { kind: InputKind::Otp, text: "123456".into() });
        let screen = rendered(&app);
        assert!(screen.contains("123456"));
        // With a saved TOTP key the code is generated and Enter sends it.
        app.totp = Some(crate::totp::Key::parse("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap());
        app.input = Some(InputField { kind: InputKind::Otp, text: String::new() });
        let screen = rendered(&app);
        assert!(screen.contains("press Enter to send"));
    }

    #[test]
    fn long_paths_fold_from_the_left() {
        assert_eq!(elide_path("C:/x/github-mcp.exe"), "C:/x/github-mcp.exe");
        let long = "D:\\Table\\BackupFile\\Sync\\development\\Projects\\github_mcp\\target\\release\\github-mcp.exe";
        let elided = elide_path(long);
        assert!(elided.starts_with('…'));
        assert!(elided.ends_with("github-mcp.exe"));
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
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>github-mcp TUI</title>\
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

    /// Dev aid, not an assertion: `GITHUB_MCP_PREVIEW=<path> cargo test preview_dump` writes the
    /// Permissions tab as HTML, which is what the README's screenshot is taken from. Silent
    /// without the variable.
    #[test]
    fn preview_dump() {
        let Ok(path) = std::env::var("GITHUB_MCP_PREVIEW") else { return };
        let mut app = app_on(Tab::Permissions, Mode::Standard);
        app.account = Some("signed in as Terramin".into());
        app.rate = Some("4820 of 5000 left, resets 21:40".into());
        std::fs::write(&path, frame_as_html(&app, 116, 42)).expect("write preview");
    }
}
