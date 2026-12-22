//! Where relative paths point and which folders the agent may touch.
//!
//! Relative paths resolve against the workspace: `EASY_MCP_WORKSPACE` when it is set,
//! otherwise the configured `workspace`, and the home folder when neither is set (the
//! process's working directory only when no home folder is known). The text is trimmed and a
//! leading `~` expands to the home folder.
//!
//! `allowedRoots` is the folder boundary. When it is empty there is no folder restriction at
//! all: any absolute path works and the workspace is merely where relative paths land. When it
//! is non-empty a path must resolve inside one of the roots, or it is refused before any file
//! is opened; a folder the user granted through an access request counts as a root until the
//! grant expires. Easy MCP's own state folders - the config folder and the pre-rename
//! `github-mcp` folder - are never allowed, whatever the roots say: a tool that could rewrite
//! `config.json` or `access-grants.json` would widen its own permissions.
//!
//! [`resolve_with`] is the per-call way for the agent to pick a folder: an optional `base`
//! argument says where a relative path is read or written, instead of the workspace. The base
//! is resolved and checked like any other path first, so it cannot point the call outside the
//! roots; an absolute path argument ignores the base.

use std::path::{Component, Path, PathBuf};

use crate::config::{self, Config};

/// The home folder `~` expands to: `USERPROFILE` on Windows, `HOME` elsewhere.
pub fn home_dir() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) { &["USERPROFILE", "HOME"] } else { &["HOME", "USERPROFILE"] };
    names
        .iter()
        .find_map(|name| std::env::var_os(name).map(PathBuf::from).filter(|path| !path.as_os_str().is_empty()))
}

/// Trims a path text and expands a leading `~` (or `~/...`) to the home folder. Anything else
/// is kept exactly as written, so a path that merely contains a tilde is not touched.
pub fn expand_home(text: &str) -> PathBuf {
    let text = text.trim();
    let rest = if text == "~" {
        Some("")
    } else if let Some(rest) = text.strip_prefix("~/") {
        Some(rest)
    } else if cfg!(windows) {
        // A backslash is a separator only on Windows.
        text.strip_prefix("~\\")
    } else {
        None
    };
    match rest.and_then(|rest| home_dir().map(|home| (rest, home))) {
        Some((rest, home)) => home.join(rest),
        None => PathBuf::from(text),
    }
}

/// The process's working directory - a last-resort fallback when no home folder is known.
fn process_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn workspace_root(config: &Config) -> PathBuf {
    workspace_root_in(config, std::env::var_os("EASY_MCP_WORKSPACE").map(PathBuf::from).as_deref())
}

/// The testable half of [`workspace_root`]: the environment override is handed in instead of
/// read. `EASY_MCP_WORKSPACE` wins over the configured workspace; a relative result resolves
/// against the process directory. With nothing configured the home folder is the default, so
/// relative outputs do not land next to the executable.
fn workspace_root_in(config: &Config, environment: Option<&Path>) -> PathBuf {
    // An empty (or blank) override is not a workspace: it falls through to the configured one.
    let configured = environment
        .filter(|path| !path.to_string_lossy().trim().is_empty())
        .map(Path::to_path_buf)
        // A blank configured workspace is unset, exactly like a blank override.
        .or_else(|| config.workspace.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(PathBuf::from));
    match configured {
        Some(path) => {
            let path = expand_home(&path.to_string_lossy());
            if path.is_absolute() {
                path
            } else {
                process_dir().join(path)
            }
        }
        None => home_dir().unwrap_or_else(process_dir),
    }
}

/// Resolve a tool's path argument against the workspace and enforce the allowlist.
pub fn resolve(input: &str) -> Result<PathBuf, String> {
    resolve_in(input, &config::load())
}

/// The configured restriction roots, resolved. Empty means no folder restriction is configured:
/// absolute (global) paths work anywhere except the state folders, and the workspace is only
/// the default location for relative paths.
pub fn allowed_roots(config: &Config) -> Vec<PathBuf> {
    let base = workspace_root(config);
    config
        .allowed_roots
        .iter()
        .map(|root| {
            let root = expand_home(root);
            if root.is_absolute() {
                root
            } else {
                base.join(root)
            }
        })
        .collect()
}

/// The testable half of [`resolve`], with the settings handed in.
pub fn resolve_in(input: &str, config: &Config) -> Result<PathBuf, String> {
    if input.trim().is_empty() {
        return Err("path is empty".into());
    }
    let base = workspace_root(config);
    let raw = expand_home(input);
    let joined = if raw.is_absolute() { raw } else { base.join(raw) };
    if is_drive_relative(&joined) {
        return Err(format!("'{}' is drive-relative - use a full path like C:\\folder", joined.display()));
    }
    // The filesystem's answer, not the string's: a symlink or junction inside a root must not
    // lead the check (or the write) outside it. A broken link is an explicit error, never a
    // path kept lexically.
    let target = real(&joined)?;
    if is_state_path(&target) {
        return Err(state_message(&target));
    }
    // An invalid config allows no folder at all - not even the workspace.
    if let Some(problem) = config.problem() {
        return Err(format!(
            "the config in {} could not be trusted ({problem}) - fix it before any folder is used",
            config::config_path().display()
        ));
    }
    let configured = allowed_roots(config);
    if configured.is_empty() {
        // No configured restriction: global/absolute input and output paths work normally.
        // The workspace only decides where a relative path lands. The state folders stay forbidden.
        return Ok(target);
    }
    // A folder the user allowed through an access request is a root too, until it expires.
    let mut roots = configured;
    roots.extend(crate::media::access::active_grants());
    let mut allowed = false;
    let mut unusable: Vec<String> = Vec::new();
    for root in &roots {
        // A root that cannot be resolved matches nothing - but it does not turn the restriction
        // off either: the list stays a boundary, exactly as `is_allowed_in` treats it.
        match real(root) {
            Ok(root) => {
                if is_within(&target, &root) {
                    allowed = true;
                    break;
                }
            }
            Err(error) => unusable.push(format!("{} ({error})", root.display())),
        }
    }
    if !allowed {
        // Name the boundary that actually applies, so the caller can correct the path
        // instead of guessing what is allowed.
        let list = roots.iter().map(|root| root.display().to_string()).collect::<Vec<_>>().join(", ");
        let mut message = format!(
            "'{}' is outside the folders Easy MCP may touch.\nworkspace: {}\nallowed roots: {list}\n(set allowedRoots or workspace in {})",
            target.display(),
            base.display(),
            config::config_path().display()
        );
        if !unusable.is_empty() {
            message.push_str(&format!("\nsome roots cannot be used: {}", unusable.join(", ")));
        }
        return Err(message);
    }
    Ok(target)
}

/// Resolve a tool's path argument with an optional per-call base folder: the agent can choose
/// where this call reads and writes. A relative `input` is joined to `base` instead of the
/// workspace; an absolute `input` ignores `base`.
pub fn resolve_with(input: &str, base: Option<&str>) -> Result<PathBuf, String> {
    resolve_with_in(input, base, &config::load())
}

/// The testable half of [`resolve_with`], with the settings handed in.
fn resolve_with_in(input: &str, base: Option<&str>, config: &Config) -> Result<PathBuf, String> {
    if input.trim().is_empty() {
        return Err("path is empty".into());
    }
    // Expand before deciding whether the input is absolute: `~/x` is absolute once expanded
    // and must ignore the base, not be joined to it as a literal `~` folder.
    let raw = expand_home(input);
    // Only a relative input follows the base; a drive-relative one is ambiguous and goes to
    // resolve_in, which refuses it with its own message.
    let Some(base) = base.filter(|_| !raw.is_absolute() && !is_drive_relative(&raw)) else {
        return resolve_in(input, config);
    };
    // The base is a path argument like any other: it must itself land inside the boundary,
    // or the call would use it to step outside.
    let base = resolve_in(base, config).map_err(|error| format!("base folder: {error}"))?;
    resolve_in(&base.join(&raw).to_string_lossy(), config)
}

/// Whether an absolute path is one a tool may touch: inside an allowed root (an access grant
/// included) or, with no roots configured, anywhere outside the state folders. For callers that
/// already resolved the path and only need the verdict.
pub fn is_allowed(path: &Path) -> bool {
    is_allowed_in(path, &config::load())
}

/// The testable half of [`is_allowed`], with the settings handed in.
fn is_allowed_in(path: &Path, config: &Config) -> bool {
    if !path.is_absolute() || is_drive_relative(path) {
        return false;
    }
    let Ok(target) = real(path) else { return false };
    if is_state_path(&target) || config.problem().is_some() {
        return false;
    }
    let configured = allowed_roots(config);
    if configured.is_empty() {
        return true;
    }
    // Same rule as `resolve_in`: an unusable root matches nothing, but it does not lift the
    // restriction either.
    configured
        .into_iter()
        .chain(crate::media::access::active_grants())
        .any(|root| real(&root).is_ok_and(|root| is_within(&target, &root)))
}

/// Whether `path` is inside one of Easy MCP's state folders (the current config folder or the
/// pre-rename `github-mcp` one). The folders are resolved like any other path; one that cannot
/// be resolved is still compared lexically, so a broken link does not silently unprotect it.
pub(crate) fn is_state_path(path: &Path) -> bool {
    config::state_dirs()
        .into_iter()
        .map(|dir| real(&dir).unwrap_or_else(|_| normalize(&dir)))
        .any(|state| is_within(path, &state))
}

/// The refusal for a path inside a state folder, naming every protected folder.
fn state_message(path: &Path) -> String {
    let dirs = config::state_dirs().iter().map(|dir| dir.display().to_string()).collect::<Vec<_>>().join(", ");
    format!("'{}' is Easy MCP's own state folder ({dirs}) - the agent may not touch it", path.display())
}

/// True for a path with a drive prefix but no root ("C:folder"): what `..` means there depends
/// on the drive's own working directory, so it cannot be checked safely.
pub fn is_drive_relative(path: &Path) -> bool {
    let mut has_prefix = false;
    let mut has_root = false;
    for component in path.components() {
        match component {
            Component::Prefix(_) => has_prefix = true,
            Component::RootDir => has_root = true,
            _ => {}
        }
    }
    has_prefix && !has_root
}

/// The path with its longest existing prefix resolved by the filesystem (symlinks, junctions
/// and `..` included) and the rest appended lexically - it also works for files that do not
/// exist yet.
///
/// A prefix that exists only as a link to a missing target is an error, not something to keep
/// lexically: `exists()` says no for a dangling link, but a later open would still follow it -
/// possibly out of an allowed root. `symlink_metadata` sees the link itself, so the two cases
/// are told apart.
pub(crate) fn real(path: &Path) -> Result<PathBuf, String> {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => match (existing.file_name(), existing.parent()) {
                (Some(name), Some(parent)) => {
                    rest.push(name.to_os_string());
                    existing = parent.to_path_buf();
                }
                // Nothing of the path exists: keep it lexical, like before.
                _ => {
                    existing = PathBuf::new();
                    break;
                }
            },
            Err(error) => return Err(format!("could not inspect {}: {error}", existing.display())),
        }
    }
    let mut resolved = if existing.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        // symlink_metadata saw this prefix, so a failure here means a broken (or unreadable)
        // link or folder. Refuse rather than fall through to the lexical path.
        strip_verbatim(
            std::fs::canonicalize(&existing).map_err(|error| format!("could not resolve {}: {error}", existing.display()))?,
        )
    };
    for part in rest.iter().rev() {
        resolved.push(part);
    }
    Ok(normalize(&resolved))
}

/// `canonicalize` answers with a `\\?\` verbatim path on Windows; comparisons here are plain
/// paths, so the marker is dropped (and UNC paths keep their `\\server` form).
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// Lexical normalization: drop `.`, resolve `..` against preceding components. No filesystem
/// access, so it also works for files that do not exist yet.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// True when `path` is `root` itself or lives under it, compared component by component after
/// lexical `..` folding. An empty root matches nothing (it used to match every absolute path on
/// Unix). Separators are whatever the platform's own path parser says - a backslash is a
/// separator only on Windows, so on Unix `root\..\evil` is one file name, not an escape.
/// Windows compares ASCII case-insensitively and never Unicode-folds: the KELVIN SIGN is not a
/// `k`, so two names that only a Unicode lowercase would equate stay distinct (fail closed).
pub fn is_within(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let path = normalize(path);
    let root = normalize(root);
    // "." (or "a/..") folds to nothing: it is not a root that contains everything.
    if root.as_os_str().is_empty() {
        return false;
    }
    let mut path_components = path.components();
    for root_component in root.components() {
        match path_components.next() {
            Some(path_component) if same_component(root_component, path_component) => {}
            _ => return false,
        }
    }
    true
}

/// One path component compared the way the platform compares names.
fn same_component(left: Component<'_>, right: Component<'_>) -> bool {
    let (left, right) = (left.as_os_str(), right.as_os_str());
    if !cfg!(windows) {
        return left == right;
    }
    match (left.to_str(), right.to_str()) {
        (Some(left), Some(right)) if left.is_ascii() && right.is_ascii() => left.eq_ignore_ascii_case(right),
        // Non-ASCII names are only equal exactly - see the Unicode note on `is_within`.
        _ => left == right,
    }
}

/// A path named inside an imported file (a texture, a material library): it may be relative to
/// the folder that names it, but it may not leave that folder - an OBJ that says
/// `../../secret.png` gets nothing - and it may never reach Easy MCP's state folders, even when
/// the naming folder is their parent. Returns None instead of an error: a broken texture is not
/// worth failing the whole model over.
pub fn reference(directory: &Path, name: &str) -> Option<PathBuf> {
    let raw = Path::new(name);
    let joined = if raw.is_absolute() { raw.to_path_buf() } else { directory.join(raw) };
    // The filesystem's answer for both sides: a link that leaves the folder - or dangles -
    // gets nothing, instead of a lexical path a later open would follow elsewhere.
    let folder = real(directory).ok()?;
    let target = real(&joined).ok()?;
    // Both sides: a walk starting in a state folder is refused, and one that steps into a
    // state folder from an allowed parent is refused too.
    if is_state_path(&folder) || is_state_path(&target) {
        return None;
    }
    is_within(&target, &folder).then_some(target)
}

/// Create the parent folder of an output file.
pub fn ensure_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
    }
    Ok(())
}

/// Where paths land, as the structured data behind `workspace_info`: the tool layer formats
/// these facts instead of recomputing them (and disagreeing with [`resolve_in`]).
pub fn summary(config: &Config) -> serde_json::Value {
    let workspace = workspace_root(config);
    let configured = allowed_roots(config);
    // An invalid config is never unrestricted, even though its root list reads as empty.
    let unrestricted = configured.is_empty() && config.problem.is_none();
    let roots: Vec<String> = configured.iter().map(|root| root.display().to_string()).collect();
    // Grants only add access when a restriction is configured; otherwise every folder is already allowed.
    let grants: Vec<String> = if unrestricted {
        Vec::new()
    } else {
        crate::media::access::active_grants().iter().map(|grant| grant.display().to_string()).collect()
    };
    let state = config::config_dir();
    let state_folders: Vec<String> = config::state_dirs().iter().map(|dir| dir.display().to_string()).collect();
    serde_json::json!({
        "workspace": workspace.display().to_string(),
        "workspaceDefault": config.workspace.as_deref().is_none() && std::env::var_os("EASY_MCP_WORKSPACE").map(|v| v.to_string_lossy().trim().to_string()).filter(|v| !v.is_empty()).is_none(),
        "allowedRoots": roots,
        "configuredRoots": config.allowed_roots,
        "unrestricted": unrestricted,
        "configProblem": config.problem,
        "grants": grants,
        "stateFolder": state.display().to_string(),
        "stateFolders": state_folders,
        "processDirectory": process_dir().display().to_string(),
        "port": config.port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// These tests share process-wide state (the grant-file override), so they take turns.
    /// The state-folder override is per thread, and is still covered by the same lock.
    static LOCK: Mutex<()> = Mutex::new(());

    fn test_lock() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Points the state folder at a scratch base for this test; the guard resets it on drop.
    fn state_base(name: &str) -> (PathBuf, config::TestConfigBase) {
        let base = std::env::temp_dir().join(format!("easy-mcp-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("test state folder");
        let guard = config::use_test_config_base(base.clone());
        (base, guard)
    }

    #[test]
    fn dot_dot_is_normalized() {
        let _guard = test_lock();
        assert_eq!(normalize(Path::new("a/b/../c")), PathBuf::from("a/c"));
        assert_eq!(normalize(Path::new("a/../../c")), PathBuf::from("../c"));
        assert_eq!(normalize(Path::new("C:/x/../../y")), PathBuf::from("C:/y"));
    }

    #[test]
    fn containment_is_by_component() {
        let _guard = test_lock();
        assert!(is_within(Path::new("C:/art/x.png"), Path::new("C:/art")));
        assert!(is_within(Path::new("C:/art"), Path::new("C:/art")));
        assert!(!is_within(Path::new("C:/article/x.png"), Path::new("C:/art")));
        // An empty root used to match every absolute Unix path; it matches nothing now.
        assert!(!is_within(Path::new("/etc/passwd"), Path::new("")));
        assert!(!is_within(Path::new("C:/x"), Path::new("")));
        assert!(!is_within(Path::new("C:/x"), Path::new(".")), "a folded-away root matches nothing");
        // `..` cannot step out of the root.
        assert!(!is_within(Path::new("C:/art/../secret"), Path::new("C:/art")));
        // On Unix a backslash is a file-name character, not a separator: this is one folder
        // named `art\..\evil`, not a way out of `art`.
        #[cfg(unix)]
        assert!(!is_within(Path::new("/tmp/art\\..\\evil"), Path::new("/tmp/art")));
        #[cfg(windows)]
        {
            assert!(is_within(Path::new("C:/ART/x.png"), Path::new("c:/art")), "Windows names are ASCII case-insensitive");
            // Unicode lowercase would equate these two distinct names.
            assert!(!is_within(Path::new("C:/art/\u{212A}"), Path::new("C:/art/k")), "no Unicode case folding");
        }
    }

    #[test]
    fn configured_roots_are_a_boundary_and_global_paths_work_by_default() {
        let _guard = test_lock();
        let (base, _state) = state_base("roots");
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        std::fs::create_dir_all(&allowed).expect("test folder");
        std::fs::create_dir_all(&outside).expect("test folder");
        let config = Config {
            workspace: Some(base.to_string_lossy().to_string()),
            allowed_roots: vec![allowed.to_string_lossy().to_string()],
            ..Config::default()
        };
        assert!(resolve_in("allowed/art.png", &config).is_ok());
        assert!(resolve_in("outside/x.png", &config).is_err());
        // An absolute/global path outside the configured roots is refused when roots are set.
        assert!(resolve_in(&outside.join("x.png").to_string_lossy(), &config).is_err());
        // With no configured roots, global absolute paths work (only the state folder is forbidden).
        let unrestricted = Config { workspace: Some(allowed.to_string_lossy().to_string()), allowed_roots: Vec::new(), ..Config::default() };
        assert!(resolve_in("art.png", &unrestricted).is_ok(), "relative path resolves against workspace");
        assert_eq!(
            resolve_in("art.png", &unrestricted).unwrap(),
            real(&allowed).unwrap().join("art.png"),
            "relative path lands in workspace, not next to the exe"
        );
        assert!(resolve_in(&outside.join("x.png").to_string_lossy(), &unrestricted).is_ok(), "global absolute path is allowed");
        // Drive-relative paths are ambiguous.
        #[cfg(windows)]
        assert!(resolve_in("C:folder/x.png", &unrestricted).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_refusal_names_the_workspace_and_roots() {
        let _guard = test_lock();
        let (base, _state) = state_base("refusal");
        let allowed = base.join("разрешено");
        let outside = base.join("снаружи");
        std::fs::create_dir_all(&allowed).expect("test folder");
        std::fs::create_dir_all(&outside).expect("test folder");
        let config = Config {
            workspace: Some(base.to_string_lossy().to_string()),
            allowed_roots: vec![allowed.to_string_lossy().to_string()],
            ..Config::default()
        };
        let error = resolve_in(&outside.join("x.png").to_string_lossy(), &config).expect_err("outside the root");
        // The message says what the boundary actually is, in readable Cyrillic.
        assert!(error.contains("workspace"), "{error}");
        assert!(error.contains("allowed roots"), "{error}");
        assert!(error.contains("разрешено"), "{error}");
        assert!(error.contains("снаружи"), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn an_unusable_root_restricts_in_both_checks() {
        let _guard = test_lock();
        let (base, _state) = state_base("unusable");
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).expect("test folder");
        let broken = base.join("broken-root");
        std::os::unix::fs::symlink(base.join("missing"), &broken).expect("dangling link");
        let config = Config { allowed_roots: vec![broken.to_string_lossy().to_string()], ..Config::default() };
        let target = outside.join("x.png").to_string_lossy().to_string();
        // `resolve_in` used to error on the root while `is_allowed_in` skipped it; both must
        // stay restrictive instead of turning the boundary off.
        let error = resolve_in(&target, &config).expect_err("a broken root does not turn the boundary off");
        assert!(error.contains("cannot be used"), "{error}");
        assert!(!is_allowed_in(Path::new(&target), &config), "the two checks agree");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_state_folders_are_never_allowed() {
        let _guard = test_lock();
        let (base, _state) = state_base("state");
        // Their parent is allowed, so only the state rule can refuse them.
        let config = Config { allowed_roots: vec![base.to_string_lossy().to_string()], ..Config::default() };
        for folder in config::state_dirs() {
            let target = folder.join("config.json");
            let error = resolve_in(&target.to_string_lossy(), &config).expect_err("the state folder must be refused");
            assert!(error.contains("state folder"), "{error}");
            assert!(!is_allowed_in(&target, &config), "{}", target.display());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_invalid_config_allows_no_folder() {
        let _guard = test_lock();
        let (base, _state) = state_base("invalid");
        let allowed = base.join("allowed");
        std::fs::create_dir_all(&allowed).expect("test folder");
        let config = Config { problem: Some("allowedRoots must be an array".into()), ..Config::default() };
        let target = allowed.join("art.png");
        let error = resolve_in(&target.to_string_lossy(), &config).expect_err("an invalid config is restrictive");
        assert!(error.contains("could not be trusted"), "{error}");
        assert!(!is_allowed_in(&target, &config));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_embedded_reference_stays_in_its_folder() {
        let _guard = test_lock();
        let (base, _state) = state_base("reference");
        let folder = Path::new("C:/models/crate");
        assert_eq!(reference(folder, "texture.png"), Some(PathBuf::from("C:/models/crate/texture.png")));
        assert_eq!(reference(folder, "tex/a.png"), Some(PathBuf::from("C:/models/crate/tex/a.png")));
        assert_eq!(reference(folder, "../secret.png"), None);
        assert_eq!(reference(folder, "C:/Windows/win.ini"), None);
        // The state folder is off limits even when it is the naming folder or a sibling.
        let state = config::config_dir();
        assert_eq!(reference(&state, "config.json"), None);
        assert_eq!(reference(&state.join("history"), "../../config.json"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Creates a directory link: a symlink, or a junction on Windows when the symlink
    /// privilege is missing. The error is the OS's own refusal when neither is possible.
    fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            match std::os::windows::fs::symlink_dir(target, link) {
                Ok(()) => Ok(()),
                Err(first) => {
                    let status = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).status();
                    match status {
                        Ok(status) if status.success() => Ok(()),
                        _ => Err(first),
                    }
                }
            }
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (target, link);
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        }
    }

    /// Creates the link or fails the test with a real reason. A missing privilege is the one
    /// case that only skips (and says so) - it used to return silently on any error.
    fn require_dir_link(target: &Path, link: &Path) -> bool {
        match link_dir(target, link) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(1314) => {
                eprintln!("skipping: this system refuses directory links without a privilege ({error})");
                false
            }
            Err(error) => panic!("could not create the test link {}: {error}", link.display()),
        }
    }

    #[test]
    fn a_dangling_link_is_refused_instead_of_falling_through() {
        let _guard = test_lock();
        let (base, _state) = state_base("links");
        let root = base.join("root");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).expect("test folder");
        std::fs::create_dir_all(&outside).expect("test folder");
        let link = root.join("escape");
        // A link inside the root pointing outside, at something that does not exist:
        // `exists()` says no, but a write would still follow it out of the root.
        if !require_dir_link(&outside.join("missing"), &link) {
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        let config = Config { workspace: Some(root.to_string_lossy().to_string()), allowed_roots: Vec::new(), ..Config::default() };
        let error = resolve_in("escape/file.png", &config).expect_err("a dangling link must not be kept lexically");
        assert!(error.contains("escape"), "the error names the link: {error}");
        assert_eq!(reference(&root, "escape/file.png"), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_drive_relative_path_is_recognized() {
        let _guard = test_lock();
        assert!(!is_drive_relative(Path::new("folder/x.png")));
        assert!(!is_drive_relative(Path::new("C:\\folder\\x.png")));
        #[cfg(windows)]
        assert!(is_drive_relative(Path::new("C:folder\\x.png")));
    }

    #[test]
    fn the_workspace_text_is_trimmed_expanded_and_overridden() {
        let _guard = test_lock();
        if let Some(home) = home_dir() {
            let config = Config { workspace: Some("  ~/work  ".into()), ..Config::default() };
            assert_eq!(workspace_root_in(&config, None), home.join("work"));
            // The environment override is expanded the same way.
            assert_eq!(workspace_root_in(&config, Some(Path::new("~/other"))), home.join("other"));
            // A blank configured workspace is unset, not the process directory.
            assert_eq!(workspace_root_in(&Config { workspace: Some("   ".into()), ..Config::default() }, None), home);
        }
        let base = std::env::temp_dir().join("easy-mcp-paths-workspace");
        let config = Config { workspace: Some(format!("  {}  ", base.display())), ..Config::default() };
        assert_eq!(workspace_root_in(&config, None), base);
        // EASY_MCP_WORKSPACE wins over the configured workspace; an empty one does not.
        let other = std::env::temp_dir().join("easy-mcp-paths-environment");
        assert_eq!(workspace_root_in(&config, Some(other.as_path())), other);
        assert_eq!(workspace_root_in(&config, Some(Path::new(""))), base);
        assert_eq!(workspace_root_in(&config, Some(Path::new("   "))), base);
        // A relative override resolves against the process directory, like a relative workspace.
        assert_eq!(workspace_root_in(&Config::default(), Some(Path::new("relative"))), process_dir().join("relative"));
        // A tilde inside a path is not a home marker.
        assert_eq!(expand_home("a/~/b"), PathBuf::from("a/~/b"));
    }

    #[test]
    fn the_summary_carries_where_paths_land() {
        let _guard = test_lock();
        let (base, _state) = state_base("summary");
        let workspace = base.join("workspace");
        let config = Config { workspace: Some(workspace.display().to_string()), allowed_roots: vec!["art".into()], ..Config::default() };
        let summary = summary(&config);
        for key in ["workspace", "allowedRoots", "configuredRoots", "grants", "stateFolder", "stateFolders", "configProblem", "processDirectory", "port"] {
            assert!(summary.get(key).is_some(), "{key} is missing from the summary");
        }
        assert_eq!(summary["workspace"], workspace_root(&config).display().to_string());
        assert_eq!(summary["configuredRoots"], serde_json::json!(["art"]));
        assert_eq!(summary["allowedRoots"], serde_json::json!([workspace_root(&config).join("art").display().to_string()]));
        assert_eq!(summary["unrestricted"], false);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_granted_folder_is_an_additional_root_but_never_the_state_folder() {
        let _guard = test_lock();
        let (base, _state) = state_base("grant");
        let workspace = base.join("workspace");
        let granted = base.join("granted");
        std::fs::create_dir_all(&workspace).expect("test folder");
        std::fs::create_dir_all(&granted).expect("test folder");
        // Keep the grant file out of the real state folder.
        let _grants = crate::media::access::use_test_path(base.join("access-grants.json"));
        // Grants matter when a restriction is configured.
        let config = Config {
            workspace: Some(workspace.to_string_lossy().to_string()),
            allowed_roots: vec![workspace.to_string_lossy().to_string()],
            ..Config::default()
        };
        let target = granted.join("art.png").to_string_lossy().to_string();
        assert!(resolve_in(&target, &config).is_err(), "outside the allowed roots before the grant");
        crate::media::access::record_grant(&granted, 5).expect("record the grant");
        assert!(resolve_in(&target, &config).is_ok(), "the grant is an allowed root");
        // A grant for the state folder is refused when it is recorded...
        let state = config::config_dir();
        let error = crate::media::access::record_grant(&state, 5).expect_err("the state folder cannot be granted");
        assert!(error.contains("state folder"), "{error}");
        // ...and the state folder stays forbidden in any case.
        let error = resolve_in(&state.join("config.json").to_string_lossy(), &config).expect_err("the state folder stays forbidden");
        assert!(error.contains("state folder"), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_base_folder_lets_the_agent_pick_where_a_call_writes() {
        let _guard = test_lock();
        let (base, _state) = state_base("base");
        let allowed = base.join("allowed");
        let inner = allowed.join("inner");
        let outside = base.join("outside");
        std::fs::create_dir_all(&inner).expect("test folder");
        std::fs::create_dir_all(&outside).expect("test folder");
        let config = Config {
            workspace: Some(base.to_string_lossy().to_string()),
            allowed_roots: vec![allowed.to_string_lossy().to_string()],
            ..Config::default()
        };
        let (inner_text, outside_text) = (inner.to_string_lossy().to_string(), outside.to_string_lossy().to_string());

        // A base inside an allowed root: the relative input lands there, not in the workspace.
        let target = resolve_with_in("art.png", Some(inner_text.as_str()), &config).expect("base inside a root");
        assert_eq!(target, real(&inner).expect("inner").join("art.png"));
        // A relative base is resolved like any path first.
        assert_eq!(resolve_with_in("art.png", Some("allowed/inner"), &config).expect("relative base"), target);
        // A base outside every root is refused before it is used.
        let error = resolve_with_in("art.png", Some(outside_text.as_str()), &config).expect_err("base outside the roots");
        assert!(error.contains("base folder"), "{error}");
        // An absolute input ignores the base - even a refused one.
        let absolute = inner.join("absolute.png").to_string_lossy().to_string();
        assert_eq!(
            resolve_with_in(&absolute, Some(outside_text.as_str()), &config).expect("absolute input"),
            real(&inner).expect("inner").join("absolute.png")
        );
        // A home input is absolute after expansion, so it ignores the base too (it used to be
        // joined to the base as a literal `~` folder).
        if let Some(home) = home_dir() {
            let home_config = Config { allowed_roots: vec![home.to_string_lossy().to_string()], ..Config::default() };
            assert_eq!(
                resolve_with_in("~/art.png", Some(allowed.to_string_lossy().as_ref()), &home_config).expect("home input"),
                real(&home).expect("home").join("art.png")
            );
        }
        // With no base the input resolves against the workspace, as before.
        let workspace_only = Config { workspace: Some(allowed.to_string_lossy().to_string()), allowed_roots: Vec::new(), ..Config::default() };
        assert_eq!(
            resolve_with_in("art.png", None, &workspace_only).expect("workspace"),
            real(&allowed).expect("allowed").join("art.png")
        );
        // An empty input is refused with or without a base.
        assert!(resolve_with_in("  ", Some(inner_text.as_str()), &config).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_already_absolute_path_gets_the_same_verdict() {
        let _guard = test_lock();
        let (base, _state) = state_base("allowed");
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        std::fs::create_dir_all(&allowed).expect("test folder");
        std::fs::create_dir_all(&outside).expect("test folder");
        let config = Config {
            workspace: Some(base.to_string_lossy().to_string()),
            allowed_roots: vec![allowed.to_string_lossy().to_string()],
            ..Config::default()
        };
        assert!(is_allowed_in(&allowed.join("art.png"), &config));
        assert!(!is_allowed_in(&outside.join("art.png"), &config));
        assert!(!is_allowed_in(Path::new("relative.png"), &config), "a relative path has no verdict");
        // The state folder stays forbidden even under an allowed parent.
        let parent = config::config_dir().parent().map(Path::to_path_buf).unwrap_or_default();
        let state_config = Config { allowed_roots: vec![parent.to_string_lossy().to_string()], ..Config::default() };
        assert!(!is_allowed_in(&config::config_dir().join("config.json"), &state_config));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_parent_creates_any_output_folder() {
        let _guard = test_lock();
        let base = std::env::temp_dir().join(format!("easy-mcp-paths-parent-{}", std::process::id()));
        let output = base.join("a").join("b").join("c.png");
        ensure_parent(&output).expect("create the folder");
        assert!(output.parent().expect("parent").is_dir());
        // A bare file name has no folder to create.
        ensure_parent(Path::new("c.png")).expect("no parent");
        let _ = std::fs::remove_dir_all(&base);
    }
}
