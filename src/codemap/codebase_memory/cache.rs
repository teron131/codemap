//! Owns operational cache placement and cross-process project locks, including stale-owner recovery.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::bail;
use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::unistd::{AccessFlags, Pid, access, getuid};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::json_utils::{js_number_value, record_value};
use crate::path_utils;
use crate::text_utils::read_text_lossy;

struct LockOwner {
    pid: f64,
    token: String,
    recover_after: Option<f64>,
}

#[derive(Debug)]
pub struct ProjectLock {
    pub path: String,
    pub token: String,
}

const LOCK_WAIT_TIMEOUT_MS: f64 = 180_000.0;
const LOCK_RETRY_MS: u64 = 50;
const INCOMPLETE_LOCK_GRACE_MS: f64 = 30_000.0;
pub const CHILD_RECOVERY_GRACE_MS: f64 = 5_000.0;

/// Blocks the thread for up to three minutes, clearing stale owners while it waits; None on timeout or any filesystem error.
pub fn acquire_project_lock(lock_path: &str) -> Option<ProjectLock> {
    if DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path_utils::dirname(lock_path))
        .is_err()
    {
        return None;
    }
    let deadline = now_ms() + LOCK_WAIT_TIMEOUT_MS;
    while now_ms() <= deadline {
        let token = uuid::Uuid::new_v4().to_string();
        let owner = json!({ "pid": std::process::id(), "token": token, "recoverAfter": null });
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(lock_path)
        {
            Ok(mut file) => {
                if file.write_all(owner.to_string().as_bytes()).is_err() {
                    drop(file);
                    let _ = fs::remove_file(lock_path);
                    return None;
                }
                return Some(ProjectLock {
                    path: lock_path.to_string(),
                    token,
                });
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                clear_stale_project_lock(lock_path);
                thread::sleep(Duration::from_millis(LOCK_RETRY_MS));
            }
            Err(_) => return None,
        }
    }
    None
}

/// Holds the `.recovery` directory across the staleness check and unlink, so two waiters cannot both judge a lock stale and one delete the lock the other just acquired.
fn clear_stale_project_lock(lock_path: &str) {
    let recovery_path = format!("{lock_path}.recovery");
    if !claim_recovery_directory(&recovery_path) {
        return;
    }
    if project_lock_is_stale(lock_path) {
        let _ = fs::remove_file(lock_path);
    }
    let _ = fs::remove_dir(&recovery_path);
}

/// Takes over a claim older than `INCOMPLETE_LOCK_GRACE_MS`, which a crashed claimant left behind.
fn claim_recovery_directory(recovery_path: &str) -> bool {
    match fs::create_dir(recovery_path) {
        Ok(()) => return true,
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return false,
        Err(_) => {}
    }
    let Ok(metadata) = fs::metadata(recovery_path) else {
        return false;
    };
    if now_ms() - mtime_ms(&metadata) >= INCOMPLETE_LOCK_GRACE_MS {
        return fs::remove_dir(recovery_path).is_ok() && fs::create_dir(recovery_path).is_ok();
    }
    false
}

/// Checks whether a lock owner is gone or an incomplete lock has aged past its write window. A lock naming this process counts as stale, because same-process operations reuse an active lock instead of reacquiring it.
fn project_lock_is_stale(lock_path: &str) -> bool {
    let Ok(metadata) = fs::metadata(lock_path) else {
        return false;
    };
    let modified_at = mtime_ms(&metadata);
    let Some(owner) = read_lock_json(lock_path)
        .ok()
        .and_then(|value| lock_owner(&value))
    else {
        return now_ms() - modified_at >= INCOMPLETE_LOCK_GRACE_MS;
    };
    if owner.pid == f64::from(std::process::id()) {
        return true;
    }
    // A pid outside the 32-bit range is refused by `kill` before any signal is sent, which is not ESRCH.
    let Ok(pid) = i32::try_from(owner.pid as i64) else {
        return false;
    };
    match kill(Pid::from_raw(pid), None) {
        Ok(()) => false,
        Err(errno) => {
            errno == Errno::ESRCH
                && owner
                    .recover_after
                    .is_none_or(|recover_after| now_ms() >= recover_after)
        }
    }
}

/// Rejects non-positive pids, which `kill(pid, 0)` would read as a process group rather than the owner.
fn lock_owner(value: &Value) -> Option<LockOwner> {
    let record = value.as_object()?;
    let pid = record.get("pid")?.as_f64()?;
    let token = record.get("token")?.as_str()?;
    if pid.fract() != 0.0 || pid <= 0.0 || token.is_empty() {
        return None;
    }
    let recover_after = match record.get("recoverAfter") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => number.as_f64(),
        Some(_) => return None,
    };
    Some(LockOwner {
        pid,
        token: token.to_string(),
        recover_after,
    })
}

fn claim_transfer_recovery(recovery_path: &str) -> bool {
    let deadline = now_ms() + CHILD_RECOVERY_GRACE_MS;
    while now_ms() <= deadline {
        if claim_recovery_directory(recovery_path) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

/// Rewrites the owner only while the token still matches; `recover_after` keeps the lock from reading as stale before that time even if `pid` has died.
///
/// `pid` is a number as the supervisor's argument parses it, so a non-numeric argument writes `null`.
pub fn transfer_project_lock(lock: &ProjectLock, pid: f64, recover_after: Option<f64>) -> bool {
    let recovery_path = format!("{}.recovery", lock.path);
    if !claim_transfer_recovery(&recovery_path) {
        return false;
    }
    let transferred = read_lock_json(&lock.path).is_ok_and(|owner| {
        record_value(&owner).get("token").and_then(Value::as_str) == Some(&lock.token)
            && fs::write(
                &lock.path,
                json!({
                    "pid": js_number_value(pid),
                    "token": lock.token,
                    "recoverAfter": recover_after.map(js_number_value),
                })
                .to_string(),
            )
            .is_ok()
    });
    // The sentinel can already be absent after interrupted recovery.
    let _ = fs::remove_dir(&recovery_path);
    transferred
}

/// Releases a lock only when this operation still owns its token.
pub fn release_project_lock(lock: &ProjectLock) {
    let Some(owner) = read_lock_json(&lock.path)
        .ok()
        .and_then(|value| lock_owner(&value))
    else {
        return;
    };
    if owner.token == lock.token && owner.pid == f64::from(std::process::id()) {
        let _ = fs::remove_file(&lock.path);
    }
}

/// Hashes `root` as given, so callers pass `canonical_path(root)` to share one lock across path aliases.
pub fn project_lock_path(root: &str) -> anyhow::Result<String> {
    let root_hash: String = Sha256::digest(root.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(path_utils::join(&[
        &cache_root()?,
        "codemap-locks",
        &format!("{root_hash}.lock"),
    ]))
}

/// Prefers `CBM_CACHE_DIR`, then the user cache, then a per-user temporary cache when the user cache is unwritable; choosing the default or fallback creates that directory. Fails when the temporary cache already exists and is not this user's private directory.
pub fn cache_root() -> anyhow::Result<String> {
    if let Some(directory) = std::env::var_os("CBM_CACHE_DIR").filter(|value| !value.is_empty()) {
        return Ok(path_utils::resolve(&[&directory.to_string_lossy()]));
    }
    let default_root =
        path_utils::join(&[&path_utils::home_dir(), ".cache", "codebase-memory-mcp"]);
    if ensure_writable_directory(&default_root) {
        return Ok(default_root);
    }
    let uid = getuid();
    let fallback_root =
        path_utils::join(&[&tmp_dir(), &format!("codemap-{uid}-codebase-memory-mcp")]);
    ensure_writable_directory(&fallback_root);
    // In a shared temporary directory another user can create this predictable name first, as their own directory or as a link, and then read or redirect everything written under it.
    match fs::symlink_metadata(&fallback_root) {
        Ok(stats)
            if !stats.is_dir() || stats.uid() != uid.as_raw() || stats.mode() & 0o022 != 0 =>
        {
            bail!(
                "Codebase Memory's temporary cache {fallback_root} belongs to another user or is writable by others; remove it or set CBM_CACHE_DIR."
            )
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => bail!("{error}, lstat '{fallback_root}'"),
    }
    Ok(fallback_root)
}

fn ensure_writable_directory(directory: &str) -> bool {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .is_ok()
        && access(directory, AccessFlags::W_OK).is_ok()
}

fn read_lock_json(lock_path: &str) -> anyhow::Result<Value> {
    Ok(serde_json::from_str(&read_text_lossy(Path::new(
        lock_path,
    ))?)?)
}

/// Whole milliseconds since the Unix epoch.
pub(super) fn now_ms() -> f64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    elapsed.as_millis() as f64
}

fn mtime_ms(metadata: &fs::Metadata) -> f64 {
    metadata.mtime() as f64 * 1000.0 + metadata.mtime_nsec() as f64 / 1_000_000.0
}

/// The first non-empty `TMPDIR`, `TMP`, or `TEMP`, else `/tmp`, without a trailing slash; `std::env::temp_dir` would read only `TMPDIR`.
fn tmp_dir() -> String {
    let directory = ["TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(|key| std::env::var_os(key).filter(|value| !value.is_empty()))
        .map_or_else(
            || "/tmp".to_string(),
            |value| value.to_string_lossy().into_owned(),
        );
    match directory.strip_suffix('/') {
        Some(trimmed) if directory.len() > 1 => trimmed.to_string(),
        _ => directory,
    }
}
