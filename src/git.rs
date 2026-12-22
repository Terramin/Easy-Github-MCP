//! The git plumbing shared by the Git provider and the GitHub sign-in: running git quietly,
//! pushing, and reading which repository a remote points at.
//!
//! Nothing here talks to the network itself - git does, with the credentials the machine
//! already has. Interactive prompts are kept off on purpose (see [`quiet_git`]).

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// How long one git child may run before the watchdog stops it. A credential helper, hook or
/// ssh that stalls must not block a request thread or the TUI forever.
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Local git reads (config, refs, remotes, credentials) should answer at once.
pub(crate) const GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(30);

/// git with its credential helper kept quiet: GCM is told never to open its own window or
/// browser, and ssh to fail instead of asking. Anything interactive - a one-time code, a
/// sign-in - belongs to the TUI, never to a hidden child process.
pub(crate) fn quiet_git() -> Command {
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never");
    // ssh would otherwise ask for a passphrase or a host key on its own terminal. A command
    // the user configured (GIT_SSH_COMMAND, or GIT_SSH) is theirs to keep.
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    command
}

/// Runs one git command to completion with a watchdog: past `timeout` the child is killed, so
/// a stalled credential helper or hook cannot hang the caller forever. `input` is written to
/// the child's stdin (closed afterwards); without it stdin is null, so git never waits on the
/// terminal. Output is read on its own threads, so a child filling a pipe cannot deadlock.
pub(crate) fn run_with_timeout(mut command: Command, input: Option<&[u8]>, timeout: Duration) -> Result<Output, String> {
    use std::io::Write;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().map_err(|error| format!("could not run git: {error}"))?;
    if let Some(input) = input {
        if let Some(mut stdin) = child.stdin.take() {
            // The input is small (a credential request), so it fits the pipe buffer and this
            // cannot block on a child that is not reading yet.
            let _ = stdin.write_all(input);
        }
    }
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                bytes
            })
        })
    };
    let stdout = reader(child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>));
    let stderr = reader(child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|error| format!("git did not finish: {error}"))? {
            Some(status) => break status,
            None if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                // The reader threads are left alone: a grandchild (a hook, a helper) may hold
                // the pipe open, and joining would wait for it - the very hang this prevents.
                return Err(format!("git did not finish within {} seconds and was stopped", timeout.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    let stdout = stdout.and_then(|thread| thread.join().ok()).unwrap_or_default();
    let stderr = stderr.and_then(|thread| thread.join().ok()).unwrap_or_default();
    Ok(Output { status, stdout, stderr })
}

fn git_config(directory: &str, key: &str) -> Option<String> {
    let mut command = quiet_git();
    command.arg("-C").arg(directory).args(["config", "--get", key]);
    let output = run_with_timeout(command, None, GIT_LOCAL_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn current_branch(directory: &str) -> Option<String> {
    let mut command = quiet_git();
    command.arg("-C").arg(directory).args(["symbolic-ref", "--short", "HEAD"]);
    let output = run_with_timeout(command, None, GIT_LOCAL_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() {
        None
    } else {
        Some(branch)
    }
}

/// The remote a push would go to: the named one, else git's own choice for the branch
/// (`branch.<name>.pushRemote`, then `remote.pushDefault`, then `branch.<name>.remote`, then
/// origin) - the same resolution the allowlist and the push itself must use. `.` is kept as
/// the answer, not skipped: it means the current repository, and the push refuses it rather
/// than judging one remote while git pushes to another.
pub fn push_remote(directory: &str, remote: Option<&str>, branch: Option<&str>) -> Option<String> {
    if let Some(remote) = remote {
        return Some(remote.to_string());
    }
    let branch = match branch {
        Some(branch) => Some(branch.to_string()),
        None => current_branch(directory),
    };
    Some(push_remote_with(branch.as_deref(), |key| git_config(directory, key)))
}

/// The testable half of [`push_remote`]: git's order for `git push`, with the config lookup
/// handed in.
fn push_remote_with(branch: Option<&str>, mut config: impl FnMut(&str) -> Option<String>) -> String {
    if let Some(branch) = branch {
        if let Some(value) = config(&format!("branch.{branch}.pushRemote")) {
            return value;
        }
    }
    if let Some(value) = config("remote.pushDefault") {
        return value;
    }
    if let Some(branch) = branch {
        if let Some(value) = config(&format!("branch.{branch}.remote")) {
            return value;
        }
    }
    "origin".into()
}

/// A plain git name: no option-like leading dash or plus (which would smuggle `--force` or
/// `+refspec` in as a branch), no whitespace or refspec punctuation. A `+` inside the name is
/// an ordinary character.
fn plain_git_name(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.starts_with('+')
        && !value.contains("..")
        && !value.contains("@{")
        && !value.chars().any(|character| character.is_whitespace() || "~^:?*[\\".contains(character))
}

/// Pushes with the system git. Force is only ever the guarded `--force-with-lease`.
pub fn push(directory: &str, remote: Option<&str>, branch: Option<&str>, set_upstream: bool, force_with_lease: bool) -> Result<String, String> {
    for (value, what) in [(remote, "remote"), (branch, "branch")] {
        if let Some(value) = value {
            if !plain_git_name(value) {
                return Err(format!("{what} is not a plain git name: '{value}'"));
            }
        }
    }
    let resolved = push_remote(directory, remote, branch);
    // "." is the current repository: `git push` would write into this working copy itself,
    // not to a remote. The allowlist cannot judge it either, so it is refused outright.
    if resolved.as_deref() == Some(".") {
        return Err("remote '.' is the current repository itself - name a real remote to push to".into());
    }
    let mut command = quiet_git();
    command.arg("-C").arg(directory).arg("push");
    if set_upstream {
        command.arg("-u");
    }
    // Only the guarded form of force: a lease refuses to overwrite work that arrived since our
    // last fetch, where a plain --force would silently discard it. Plain --force is never passed.
    if force_with_lease {
        command.arg("--force-with-lease");
    }
    if let Some(remote) = remote {
        command.arg(remote);
    } else {
        // Pass git's own choice explicitly: the push must land where the allowlist looked,
        // never somewhere git re-resolves differently.
        command.arg(resolved.as_deref().unwrap_or("origin"));
    }
    if let Some(branch) = branch {
        command.arg(branch);
    }
    let output = run_with_timeout(command, None, GIT_TIMEOUT)?;
    let text = strip_url_credentials(
        format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)).trim(),
    );
    if output.status.success() {
        Ok(format!("git push ok\n{text}"))
    } else {
        Err(format!("git push failed\n{text}"))
    }
}

/// Credentials embedded in a URL git echoed back (`https://user:token@host/...`) are masked.
pub fn strip_url_credentials(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (before, after) = rest.split_at(scheme_end + 3);
        result.push_str(before);
        match after.find('@') {
            Some(at) if !after[..at].contains(|c: char| c == '/' || c.is_whitespace()) => {
                result.push_str("***@");
                rest = &after[at + 1..];
            }
            _ => rest = after,
        }
    }
    result.push_str(rest);
    result
}

/// Every push URL of a remote, in git's order. A remote can have several `pushurl`s and git
/// pushes to all of them, so an allowlist that judged only the first would miss the rest.
pub fn remote_push_urls(directory: &str, remote: &str) -> Option<Vec<String>> {
    let mut command = quiet_git();
    command.arg("-C").arg(directory).args(["remote", "get-url", "--push", "--all", remote]);
    let output = run_with_timeout(command, None, GIT_LOCAL_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    let urls: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if urls.is_empty() {
        None
    } else {
        Some(urls)
    }
}

/// The repository a push would touch: every push URL of the remote (or the URL itself when
/// the remote is one) must name the same GitHub repository. `None` when a URL is not GitHub
/// or they disagree - one allowlist entry cannot cover that, and a push writes to all of them.
pub fn push_repo(directory: &str, remote: &str) -> Option<String> {
    let urls = if repo_from_url(remote).is_some() {
        vec![remote.to_string()]
    } else {
        remote_push_urls(directory, remote)?
    };
    push_repo_from_urls(&urls)
}

/// The testable half of [`push_repo`]: each URL must map to GitHub, and all must agree on the
/// repository - otherwise the answer is `None`.
fn push_repo_from_urls(urls: &[String]) -> Option<String> {
    let mut repo: Option<String> = None;
    for url in urls {
        let named = repo_from_url(url)?;
        match &repo {
            Some(known) if !known.eq_ignore_ascii_case(&named) => return None,
            Some(_) => {}
            None => repo = Some(named),
        }
    }
    repo
}

/// `owner/repo` out of any github.com URL - https, ssh or scp-like. The authority is parsed
/// first, so a path that merely contains `github.com` is not a GitHub URL. Only the plain
/// `/owner/repo` form is accepted: extra or dot segments could make the URL git uses differ
/// from the repository the allowlist sees.
pub fn repo_from_url(url: &str) -> Option<String> {
    const HOST: &str = "github.com";
    let url = url.trim();
    let path = if let Some(scheme) = url.find("://") {
        let after = &url[scheme + 3..];
        let end = after.find('/').unwrap_or(after.len());
        let authority = &after[..end];
        // userinfo@host:port - the host is what DNS resolves, not the user or the port.
        let host = authority.rsplit('@').next()?;
        let host = host.split(':').next()?;
        if !host.eq_ignore_ascii_case(HOST) {
            return None;
        }
        &after[end..]
    } else {
        // scp-like: [user@]host:owner/repo
        let rest = match url.find('@') {
            Some(at) => &url[at + 1..],
            None => url,
        };
        let colon = rest.find(':')?;
        if !rest[..colon].eq_ignore_ascii_case(HOST) {
            return None;
        }
        &rest[colon..]
    };
    let segments: Vec<&str> = path.trim_start_matches(['/', ':']).split('/').filter(|segment| !segment.is_empty()).collect();
    if segments.len() != 2 {
        return None;
    }
    let repo = segments[1].strip_suffix(".git").unwrap_or(segments[1]);
    let valid = |part: &str| {
        part != "." && part != ".." && part.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    };
    if !valid(segments[0]) || !valid(repo) {
        return None;
    }
    Some(format!("{}/{}", segments[0], repo))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_lose_their_credentials() {
        assert_eq!(strip_url_credentials("https://user:secret@github.com/x/y.git"), "https://***@github.com/x/y.git");
        assert_eq!(strip_url_credentials("nothing to hide"), "nothing to hide");
    }

    #[test]
    fn a_remote_url_names_its_repository() {
        assert_eq!(repo_from_url("https://github.com/Terramin/easy-mcp.git").as_deref(), Some("Terramin/easy-mcp"));
        assert_eq!(repo_from_url("git@github.com:Terramin/easy-mcp.git").as_deref(), Some("Terramin/easy-mcp"));
        assert_eq!(repo_from_url("ssh://git@github.com/Terramin/easy-mcp"), Some("Terramin/easy-mcp".into()));
        assert_eq!(repo_from_url("https://gitlab.com/x/y.git"), None);
        // The host must be the host, not a substring of another one.
        assert_eq!(repo_from_url("https://notgithub.com/x/y.git"), None);
        assert_eq!(repo_from_url("git@github.com-work:x/y.git"), None);
        // A port belongs to the address, not to the path.
        assert_eq!(repo_from_url("https://github.com:8443/Terramin/easy-mcp.git"), Some("Terramin/easy-mcp".into()));
        assert_eq!(repo_from_url("ssh://git@github.com:22/Terramin/easy-mcp.git"), Some("Terramin/easy-mcp".into()));
        // github.com in the path of another host is not the host.
        assert_eq!(repo_from_url("https://evil.example/github.com/x/y.git"), None);
        assert_eq!(repo_from_url("https://github.com.evil.example/x/y.git"), None);
        // Extra or dot segments would make git's URL differ from the repository we report.
        assert_eq!(repo_from_url("https://github.com/allowed/repo/../../evil/x.git"), None);
        assert_eq!(repo_from_url("https://github.com/x/%2e%2e/y.git"), None);
        assert_eq!(repo_from_url("https://github.com/x/y.git?token=1"), None);
        assert_eq!(repo_from_url("https://github.com/x"), None);
        // A trailing slash is still the same repository.
        assert_eq!(repo_from_url("https://github.com/Terramin/easy-mcp/"), Some("Terramin/easy-mcp".into()));
    }

    #[test]
    fn the_push_remote_resolution_keeps_dot() {
        let none = |_: &str| None;
        assert_eq!(push_remote_with(None, none), "origin");
        // branch.<name>.pushRemote wins over everything else.
        let config = |key: &str| match key {
            "branch.main.pushRemote" => Some("fork".to_string()),
            "remote.pushDefault" => Some("backup".to_string()),
            "branch.main.remote" => Some("upstream".to_string()),
            _ => None,
        };
        assert_eq!(push_remote_with(Some("main"), config), "fork");
        // remote.pushDefault beats branch.<name>.remote.
        let config = |key: &str| match key {
            "remote.pushDefault" => Some("backup".to_string()),
            "branch.main.remote" => Some("upstream".to_string()),
            _ => None,
        };
        assert_eq!(push_remote_with(Some("main"), config), "backup");
        // "." is a real answer - the push refuses it instead of silently using origin.
        let config = |key: &str| if key == "branch.main.remote" { Some(".".to_string()) } else { None };
        assert_eq!(push_remote_with(Some("main"), config), ".");
    }

    #[test]
    fn a_push_url_that_is_not_github_is_not_trusted() {
        // One remote, one repository: the allowlist can judge it.
        let urls = vec!["https://github.com/x/y.git".to_string()];
        assert_eq!(push_repo_from_urls(&urls).as_deref(), Some("x/y"));
        // Two push URLs to the same repository are still one repository.
        let urls = vec!["https://github.com/x/y.git".to_string(), "git@github.com:x/y.git".to_string()];
        assert_eq!(push_repo_from_urls(&urls).as_deref(), Some("x/y"));
        // Different repositories behind one remote: no single allowlist entry covers a push.
        let urls = vec!["https://github.com/x/y.git".to_string(), "https://github.com/x/other.git".to_string()];
        assert_eq!(push_repo_from_urls(&urls), None);
        // A non-GitHub URL makes the whole push unjudgeable.
        let urls = vec!["https://github.com/x/y.git".to_string(), "https://gitlab.com/x/y.git".to_string()];
        assert_eq!(push_repo_from_urls(&urls), None);
    }

    #[test]
    fn a_hung_git_child_is_stopped() {
        let command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "ping -n 20 127.0.0.1 >nul"]);
            command
        } else {
            let mut command = Command::new("sleep");
            command.arg("20");
            command
        };
        let started = Instant::now();
        let error = run_with_timeout(command, None, Duration::from_millis(300)).expect_err("the watchdog stops it");
        assert!(error.contains("did not finish"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10), "it returned promptly");
    }

    #[test]
    fn a_finished_git_child_keeps_its_output() {
        let command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "echo hi"]);
            command
        } else {
            let mut command = Command::new("echo");
            command.arg("hi");
            command
        };
        let output = run_with_timeout(command, None, Duration::from_secs(10)).expect("it runs");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("hi"));
    }

    #[test]
    fn option_like_names_are_refused() {
        assert!(plain_git_name("origin"));
        assert!(plain_git_name("feature/x"));
        assert!(plain_git_name("feature+fix"));
        assert!(!plain_git_name("--force"));
        assert!(!plain_git_name("--mirror"));
        assert!(!plain_git_name("+main:other"));
        assert!(!plain_git_name("a b"));
        assert!(!plain_git_name("HEAD..main"));
    }
}
