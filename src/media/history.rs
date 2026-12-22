//! An undo history for media files: a copy is kept before a model or image is overwritten, so
//! an earlier version can be restored later.
//!
//! Nothing here knows about formats - a snapshot is the file's bytes and its extension - so a
//! `.obj`, `.mtl`, `.json`, `.vox` or `.png` all work the same way. Entries live in the state
//! folder under `history/<sanitized key>/`, one folder per file, newest 20 kept. The key hashes
//! the file's real path (so Windows case variants share one history), snapshots are serialized
//! with a lock file in the history root, and a history whose file has been deleted is removed
//! after [`RETENTION`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

/// Snapshots kept per file; older ones are pruned.
pub const KEEP: usize = 20;

/// How long the history of a file that no longer exists is kept before it is cleaned up.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The file in each history folder that remembers which real file it belongs to, so the
/// history of a deleted file can be recognized and aged out.
const SOURCE: &str = "source";

/// The root of the history store: the state folder's `history`, or the test override.
pub fn history_root() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = test_path() {
        return path;
    }
    #[cfg(test)]
    return std::env::temp_dir().join(format!("easy-mcp-history-default-{}", std::process::id()));
    #[cfg(not(test))]
    crate::config::config_dir().join("history")
}

// Tests must not write into the user's real state folder; they point history at a scratch
// dir. It is per thread, so a test running in parallel cannot see another's override.
#[cfg(test)]
thread_local! {
    static TEST_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn test_path() -> Option<PathBuf> {
    TEST_PATH.with(|value| value.borrow().clone())
}

#[cfg(test)]
pub fn use_test_path(path: PathBuf) {
    TEST_PATH.with(|value| *value.borrow_mut() = Some(path));
}

/// One lock for the whole store (a lock file in its root): snapshots, pruning and restores of
/// one folder never interleave with another process doing the same. File locks are released
/// when the returned file is dropped.
fn lock_history(root: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(root).map_err(|error| format!("could not create {}: {error}", root.display()))?;
    let lock = root.join(".lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock)
        .map_err(|error| format!("could not open {}: {error}", lock.display()))?;
    file.lock().map_err(|error| format!("could not lock {}: {error}", lock.display()))?;
    Ok(file)
}

/// FNV-1a, enough to tell two equal file names in different folders apart.
fn hash(text: &str) -> u64 {
    let mut value: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        value ^= *byte as u64;
        value = value.wrapping_mul(0x0000_0100_0000_01b3);
    }
    value
}

/// A folder name for one file: a readable stem plus a hash of the whole path, so histories of
/// same-named files never mix and the name stays filesystem-safe. The path is resolved first:
/// on Windows `C:\Art\A.png` and `c:\art\a.png` are one file and must share one history.
fn key(path: &Path) -> String {
    let resolved = crate::paths::real(path).unwrap_or_else(|_| crate::paths::normalize(path));
    let stem = resolved.file_stem().and_then(|value| value.to_str()).unwrap_or("file");
    let cleaned: String = stem
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() || character == '-' || character == '_' { character } else { '_' })
        .take(40)
        .collect();
    let cleaned = cleaned.trim_matches('_');
    let cleaned = if cleaned.is_empty() { "file" } else { cleaned };
    format!("{cleaned}_{:016x}", hash(&resolved.to_string_lossy()))
}

fn folder(path: &Path) -> PathBuf {
    history_root().join(key(path))
}

fn extension(path: &Path) -> String {
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let cleaned: String = extension.chars().filter(|character| character.is_ascii_alphanumeric()).take(10).collect();
    if cleaned.is_empty() {
        "dat".into()
    } else {
        cleaned
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A millisecond stamp plus a process counter: sortable as text, unique within one process.
fn stamp() -> (i64, u64) {
    (chrono::Utc::now().timestamp_millis(), COUNTER.fetch_add(1, Ordering::Relaxed) % 10_000)
}

struct Entry {
    index: usize,
    timestamp: i64,
    counter: u64,
    bytes: u64,
    path: PathBuf,
}

fn parse_entry(path: &Path) -> Option<(i64, u64)> {
    let name = path.file_name()?.to_str()?;
    let stem = name.split('.').next()?;
    let (stamp, counter) = stem.split_once('-')?;
    Some((stamp.parse().ok()?, counter.parse().ok()?))
}

/// Every snapshot of one file, newest first, with its index filled in.
fn entries(path: &Path) -> Vec<Entry> {
    let folder = folder(path);
    if !folder.is_dir() {
        return Vec::new();
    }
    let root = history_root();
    let Ok(_lock) = lock_history(&root) else { return Vec::new() };
    // Reading is also when an expired history of a deleted file is cleaned up.
    prune_deleted(&root, RETENTION);
    entries_in(&folder)
}

/// The unlocked half of [`entries`]: the caller holds the history lock.
fn entries_in(folder: &Path) -> Vec<Entry> {
    let Ok(items) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut list: Vec<Entry> = items
        .flatten()
        .filter_map(|item| {
            let file = item.path();
            if !file.is_file() {
                return None;
            }
            let (timestamp, counter) = parse_entry(&file)?;
            let bytes = item.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            Some(Entry { index: 0, timestamp, counter, bytes, path: file })
        })
        .collect();
    list.sort_by_key(|entry| std::cmp::Reverse((entry.timestamp, entry.counter)));
    for (index, entry) in list.iter_mut().enumerate() {
        entry.index = index;
    }
    list
}

/// Keeps the newest [`KEEP`] snapshots of one folder. The caller holds the history lock.
fn prune(folder: &Path) {
    let Ok(items) = std::fs::read_dir(folder) else { return };
    let mut files: Vec<(i64, u64, PathBuf)> = items
        .flatten()
        .filter_map(|item| {
            let file = item.path();
            let (timestamp, counter) = parse_entry(&file)?;
            Some((timestamp, counter, file))
        })
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse((file.0, file.1)));
    for (_, _, file) in files.into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(file);
    }
}

/// Remembers which real file a history folder belongs to (the key alone is a hash).
fn remember_source(folder: &Path, path: &Path) {
    let source = folder.join(SOURCE);
    let text = path.display().to_string();
    if std::fs::read_to_string(&source).ok().as_deref() != Some(text.as_str()) {
        let _ = std::fs::write(&source, text);
    }
}

/// Removes history folders whose file has been gone for longer than `retention`. The caller
/// holds the history lock, so a snapshot cannot run in between the check and the removal.
fn prune_deleted(root: &Path, retention: Duration) {
    let Ok(items) = std::fs::read_dir(root) else { return };
    let now = std::time::SystemTime::now();
    for item in items.flatten() {
        let folder = item.path();
        if !folder.is_dir() {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(folder.join(SOURCE)) else { continue };
        let source = PathBuf::from(source.trim());
        if source.as_os_str().is_empty() || source.exists() {
            continue;
        }
        let age = item
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .unwrap_or_default();
        if age >= retention {
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
}

/// Copy `path` into the history before it is overwritten. A missing file is not an error:
/// there is simply nothing to keep.
pub fn snapshot(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let folder = folder(path);
    let root = history_root();
    let _lock = lock_history(&root)?;
    // Retention for files that no longer exist; the current file exists, so its own folder
    // is never a candidate.
    prune_deleted(&root, RETENTION);
    let bytes = std::fs::read(path).map_err(|error| format!("could not read {} for history: {error}", path.display()))?;
    std::fs::create_dir_all(&folder).map_err(|error| format!("could not create {}: {error}", folder.display()))?;
    remember_source(&folder, path);
    // Nothing changed since the last snapshot: storing the same bytes again would only push
    // the real older versions out of the kept window.
    if let Some(newest) = entries_in(&folder).first() {
        if std::fs::read(&newest.path).ok().as_deref() == Some(bytes.as_slice()) {
            return Ok(());
        }
    }
    let (timestamp, mut counter) = stamp();
    let target = loop {
        let candidate = folder.join(format!("{timestamp:013}-{counter:04}.{}", extension(path)));
        if !candidate.exists() {
            break candidate;
        }
        counter = (counter + 1) % 10_000;
    };
    std::fs::write(&target, bytes).map_err(|error| format!("could not write {}: {error}", target.display()))?;
    prune(&folder);
    Ok(())
}

/// The snapshots of `path`, newest first: index, timestamp (milliseconds), bytes and file.
pub fn list(path: &Path, limit: usize) -> Vec<Value> {
    entries(path)
        .into_iter()
        .take(limit)
        .map(|entry| {
            json!({
                "index": entry.index,
                "timestamp": entry.timestamp,
                "at": chrono::DateTime::<chrono::Utc>::from_timestamp_millis(entry.timestamp)
                    .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_default(),
                "bytes": entry.bytes,
                "file": entry.path.display().to_string(),
            })
        })
        .collect()
}

/// Put back the `steps`-th previous version (1 is the newest snapshot). The current file is
/// snapshotted first, so a restore can itself be undone.
pub fn restore(path: &Path, steps: usize) -> Result<String, String> {
    if steps == 0 {
        return Err("steps starts at 1 (the newest snapshot)".into());
    }
    restore_entry(path, steps - 1, &format!("{steps} step(s) back"))
}

/// Put back one specific listed version (0 is the newest; the index from [`list`]).
pub fn restore_to(path: &Path, index: usize) -> Result<String, String> {
    restore_entry(path, index, &format!("index {index}"))
}

fn restore_entry(path: &Path, index: usize, label: &str) -> Result<String, String> {
    let entries = entries(path);
    let entry = entries
        .get(index)
        .ok_or_else(|| format!("{} has no history entry at {label} ({} kept)", path.display(), entries.len()))?;
    // Read before snapshotting: keeping the current file can prune the oldest entry, and that
    // may be the one being restored.
    let bytes = std::fs::read(&entry.path).map_err(|error| format!("could not read {}: {error}", entry.path.display()))?;
    let source = entry.path.display().to_string();
    snapshot(path)?;
    crate::media::paths::ensure_parent(path)?;
    std::fs::write(path, bytes).map_err(|error| format!("could not write {}: {error}", path.display()))?;
    Ok(format!("Restored {} from {} ({label})", path.display(), source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use image::{Rgba, RgbaImage};

    /// The test path is process-global, so these tests take turns.
    static LOCK: Mutex<()> = Mutex::new(());

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!("easy_mcp_history_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        use_test_path(directory.join("history"));
        directory
    }

    #[test]
    fn a_png_round_trips_through_snapshot_and_restore() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("png");
        let path = directory.join("sprite.png");
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255])), &path).unwrap();
        let original = std::fs::read(&path).unwrap();
        snapshot(&path).unwrap();
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(4, 4, Rgba([200, 0, 0, 128])), &path).unwrap();
        let newer = std::fs::read(&path).unwrap();
        let listed = list(&path, 10);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0]["index"], 0);
        assert_eq!(listed[0]["bytes"], original.len() as u64);
        restore(&path, 1).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        // Restoring kept the version it replaced, so it can be put back too.
        restore_to(&path, 0).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), newer);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn model_and_image_history_stay_separate_per_file() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("mixed");
        let model = directory.join("thing.obj");
        std::fs::write(&model, "v 0 0 0\n").unwrap();
        snapshot(&model).unwrap();
        std::fs::write(&model, "v 1 0 0\n").unwrap();
        let texture = directory.join("thing.png");
        crate::media::image_tools::save_image(&RgbaImage::from_pixel(2, 2, Rgba([1, 2, 3, 255])), &texture).unwrap();
        snapshot(&texture).unwrap();
        assert_eq!(list(&model, 10).len(), 1);
        assert_eq!(list(&texture, 10).len(), 1);
        // Same file name in another folder: its own history, not the first file's.
        let other_folder = directory.join("other");
        std::fs::create_dir_all(&other_folder).unwrap();
        let other = other_folder.join("thing.obj");
        std::fs::write(&other, "v 9 9 9\n").unwrap();
        snapshot(&other).unwrap();
        assert_eq!(list(&other, 10).len(), 1);
        assert_eq!(list(&model, 10).len(), 1);
        restore(&model, 1).unwrap();
        assert_eq!(std::fs::read_to_string(&model).unwrap(), "v 0 0 0\n");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn pruning_keeps_the_newest_twenty() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("prune");
        let path = directory.join("thing.json");
        for index in 0..25 {
            std::fs::write(&path, format!("version {index}")).unwrap();
            snapshot(&path).unwrap();
        }
        assert_eq!(list(&path, 100).len(), KEEP);
        // Index 19 is the oldest kept snapshot: version 5 (0..24 minus the first five).
        restore(&path, KEEP).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "version 5");
        assert_eq!(list(&path, 100).len(), KEEP);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn the_history_of_a_deleted_file_is_retained_then_removed() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("retention");
        let path = directory.join("gone.png");
        std::fs::write(&path, "bytes").unwrap();
        snapshot(&path).unwrap();
        let stored = folder(&path);
        assert!(stored.is_dir(), "the snapshot folder exists");
        std::fs::remove_file(&path).unwrap();
        // Within the retention window nothing is removed.
        let root = history_root();
        let lock = lock_history(&root).unwrap();
        prune_deleted(&root, RETENTION);
        drop(lock);
        assert!(stored.is_dir(), "a recent history of a deleted file is kept");
        // Once the retention is over, the folder is cleaned up.
        let lock = lock_history(&root).unwrap();
        prune_deleted(&root, Duration::ZERO);
        drop(lock);
        assert!(!stored.exists(), "the expired history is gone");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[test]
    fn one_file_has_one_history_whatever_the_case() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("case");
        let path = directory.join("Thing.obj");
        std::fs::write(&path, "v 0 0 0\n").unwrap();
        let other = directory.join("thing.OBJ");
        assert_eq!(key(&path), key(&other), "Windows names are case-insensitive");
        let _ = std::fs::remove_dir_all(directory);
    }
}
