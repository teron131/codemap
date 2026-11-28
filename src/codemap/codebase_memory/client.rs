//! Owns one fresh backend snapshot and one backend session per project operation, and attributes backend failures to its lifecycle.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use super::cache::{ProjectLock, acquire_project_lock, project_lock_path, release_project_lock};
use super::transport::{BackendSession, CodebaseMemoryToolResult};
use crate::json_utils::{field, nonblank_string, number_field, record_value};
use crate::path_utils::canonical_path;
use crate::regex_utils::JsRegex;

#[derive(Clone, Debug)]
pub struct CodebaseMemoryReadyProject {
    pub name: String,
    pub nodes: Option<f64>,
    pub edges: Option<f64>,
    pub status: CodebaseMemoryProjectStatus,
}

/// `Partial` when indexing skipped files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodebaseMemoryProjectStatus {
    Ready,
    Partial,
}

impl CodebaseMemoryProjectStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CodebaseMemoryProjectStatus::Ready => "ready",
            CodebaseMemoryProjectStatus::Partial => "partial",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ProjectDetail {
    Identity,
    Stats,
}

impl ProjectDetail {
    fn as_str(self) -> &'static str {
        match self {
            ProjectDetail::Identity => "identity",
            ProjectDetail::Stats => "stats",
        }
    }
}

struct ActiveOperation {
    lock: ProjectLock,
    project: Option<CodebaseMemoryReadyProject>,
    root: String,
    session: BackendSession,
}

/// The refreshed project, or why the refresh failed.
type RefreshResult = Result<CodebaseMemoryReadyProject, String>;

const DEFAULT_INDEX_MODE: &str = "full";
const INDEX_REQUEST_TIMEOUT_MS: u64 = 120_000;
const READY_INDEX_STATUSES: [&str; 4] = ["complete", "completed", "indexed", "ready"];
const PROJECTS_PAGE_LIMIT: usize = 500;
// Permission denials as the backend and the OS word them: `chmod 0700 failed (errno 1)` and `socket_bind failed with EPERM` match, a timeout or `spawn … ENOENT` does not.
static PERMISSION_DENIED: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"\b(?:EPERM|EACCES)\b|operation not permitted|permission denied|\berrno (?:1|13)\b",
        "i",
    )
});
static ACTIVE_OPERATIONS: Mutex<Vec<ActiveOperation>> = Mutex::new(Vec::new());
static FAILURE_REASONS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static REACHED_BACKEND: AtomicBool = AtomicBool::new(false);
static FIRST_OUTAGE_REASON: Mutex<Option<String>> = Mutex::new(None);

/// Off for `CODEMAP_CODEBASE_MEMORY` values `0`, `false`, and `off`.
pub(crate) fn is_enabled() -> bool {
    let value = std::env::var_os("CODEMAP_CODEBASE_MEMORY");
    !matches!(
        value.as_ref().and_then(|value| value.to_str()),
        Some("0" | "false" | "off")
    )
}

/// Runs one operation against a clean index while serializing the same repository across processes.
///
/// Returns None when the backend is disabled, the lock is unavailable, or the refresh fails, recording why for `codebase_memory_failure_reason`. Nested calls for the same root reuse the active snapshot, and the lock is released when `operation` returns. Errors are the operation's own, or a cache root that cannot be chosen.
pub fn with_fresh_codebase_memory_project<T>(
    root: &str,
    operation: impl FnOnce(&CodebaseMemoryReadyProject) -> anyhow::Result<T>,
) -> anyhow::Result<Option<T>> {
    let resolved_root = canonical_path(root);
    if !is_enabled() {
        failure_reasons().insert(
            resolved_root,
            "Codebase Memory integration is disabled.".to_string(),
        );
        return Ok(None);
    }
    failure_reasons().remove(&resolved_root);
    let lock_path = project_lock_path(&resolved_root)?;
    let active_project = active_operations()
        .iter()
        .find(|active| active.lock.path == lock_path)
        .and_then(|active| active.project.clone());
    if let Some(project) = active_project {
        return operation(&project).map(Some);
    }
    let Some(lock) = acquire_project_lock(&lock_path) else {
        record_outage(
            &resolved_root,
            format!("Could not acquire the operational cache lock at {lock_path}."),
        );
        return Ok(None);
    };
    let session = BackendSession::new(Some(&lock)).inspect_err(|_| release_project_lock(&lock))?;
    active_operations().push(ActiveOperation {
        lock,
        project: None,
        root: resolved_root.clone(),
        session,
    });
    let outcome = run_refreshed_operation(&resolved_root, operation);
    let active = active_operations()
        .pop()
        .expect("this operation pushed itself");
    active.session.close();
    release_project_lock(&active.lock);
    outcome
}

/// The latest failure recorded for `root`; each new operation and each successful call for that root clears it.
pub fn codebase_memory_failure_reason(root: &str) -> Option<String> {
    failure_reasons().get(&canonical_path(root)).cloned()
}

/// The first reason no operation in this process reached the backend; None once one did, when none tried, or when the integration is disabled.
pub fn codebase_memory_outage() -> Option<String> {
    if REACHED_BACKEND.load(Ordering::Relaxed) {
        return None;
    }
    lock_state(&FIRST_OUTAGE_REASON).clone()
}

/// True when the operating system refused the backend a file or socket, as an agent's command sandbox refuses its daemon directory and Unix socket.
pub fn is_permission_denial(reason: &str) -> bool {
    PERMISSION_DENIED.test(reason)
}

fn run_refreshed_operation<T>(
    root: &str,
    operation: impl FnOnce(&CodebaseMemoryReadyProject) -> anyhow::Result<T>,
) -> anyhow::Result<Option<T>> {
    let project = match refresh_project(root)? {
        Ok(project) => project,
        Err(reason) => {
            record_outage(root, reason);
            return Ok(None);
        }
    };
    REACHED_BACKEND.store(true, Ordering::Relaxed);
    if let Some(active) = active_operations().last_mut() {
        active.project = Some(project.clone());
    }
    operation(&project).map(Some)
}

fn refresh_project(root: &str) -> anyhow::Result<RefreshResult> {
    if let Err(reason) = delete_existing_project(root)? {
        return Ok(Err(reason));
    }
    let mode = std::env::var_os("CODEMAP_CODEBASE_MEMORY_INDEX_MODE").map_or_else(
        || DEFAULT_INDEX_MODE.to_string(),
        |mode| mode.to_string_lossy().into_owned(),
    );
    let index_result = call_codebase_memory_tool(
        "index_repository",
        &tool_arguments(json!({
            "repo_path": root,
            "mode": mode,
            "persistence": false,
        })),
        Some(INDEX_REQUEST_TIMEOUT_MS),
    )?;
    let indexed_value = match index_result {
        Ok(value) => value,
        Err(reason) => {
            return Ok(Err(format!(
                "Index refresh failed: {}",
                readable_tool_reason(&reason)
            )));
        }
    };
    let indexed = record_value(&indexed_value);
    let project_name = nonblank_string(field(indexed, "project"));
    let index_status = nonblank_string(field(indexed, "status"));
    let (Some(project_name), Some(index_status)) = (project_name, index_status) else {
        return Ok(Err(index_status_failure(index_status)));
    };
    if !READY_INDEX_STATUSES.contains(&index_status.to_lowercase().as_str()) {
        return Ok(Err(index_status_failure(Some(index_status))));
    }
    let skipped_files = number_field(field(indexed, "skipped_count"))
        .filter(|count| *count >= 0.0)
        .unwrap_or(0.0);
    Ok(Ok(CodebaseMemoryReadyProject {
        name: project_name.to_string(),
        nodes: number_field(field(indexed, "nodes")),
        edges: number_field(field(indexed, "edges")),
        status: if skipped_files > 0.0 {
            CodebaseMemoryProjectStatus::Partial
        } else {
            CodebaseMemoryProjectStatus::Ready
        },
    }))
}

fn index_status_failure(index_status: Option<&str>) -> String {
    match index_status {
        None => "Index refresh returned no status.".to_string(),
        Some(status) => format!("Index refresh returned status {status}."),
    }
}

/// Calls the backend through the active project operation's session and attributes failures to that operation; outside an operation, the call gets a session of its own, and building that session is the only error. A `None` timeout takes the default request timeout.
pub fn call_codebase_memory_tool(
    name: &str,
    args: &Map<String, Value>,
    timeout_ms: Option<u64>,
) -> anyhow::Result<CodebaseMemoryToolResult> {
    if !is_enabled() {
        return Ok(Err("disabled".to_string()));
    }
    let mut active_operations = active_operations();
    let Some(active) = active_operations.last_mut() else {
        drop(active_operations);
        let mut session = BackendSession::new(None)?;
        let result = session.call_tool(name, args, timeout_ms);
        session.close();
        return Ok(result);
    };
    let result = active.session.call_tool(name, args, timeout_ms);
    match &result {
        Ok(_) => {
            failure_reasons().remove(&active.root);
        }
        Err(reason) => {
            failure_reasons().insert(active.root.clone(), readable_tool_reason(reason));
        }
    }
    Ok(result)
}

/// Every indexed project, read page by page because the backend returns at most 500 per call, or why reading failed.
///
/// `Stats` adds node and edge counts at extra cost.
pub(super) fn list_projects(
    detail: ProjectDetail,
) -> anyhow::Result<Result<Vec<Map<String, Value>>, String>> {
    let mut projects: Vec<Map<String, Value>> = Vec::new();
    loop {
        let mut arguments = tool_arguments(json!({
            "detail": detail.as_str(),
            "limit": PROJECTS_PAGE_LIMIT,
            "offset": projects.len(),
        }));
        if matches!(detail, ProjectDetail::Identity) {
            // Without it the backend also looks up every project's Git branch, which takes far longer than the listing and which an identity listing's reader never uses.
            arguments.insert("metadata_only".to_string(), Value::Bool(true));
        }
        let result = call_codebase_memory_tool("list_projects", &arguments, None)?;
        let value = match result {
            Ok(value) => value,
            Err(reason) => return Ok(Err(readable_tool_reason(&reason))),
        };
        let page = record_value(&value);
        let Some(page_projects) = field(page, "projects").as_array() else {
            return Ok(Err("invalid projects payload.".to_string()));
        };
        projects.extend(
            page_projects
                .iter()
                .map(|project| record_value(project).clone()),
        );
        if field(page, "has_more") != &Value::Bool(true) || page_projects.is_empty() {
            return Ok(Ok(projects));
        }
    }
}

/// Clears the current root's operational cache so deleted symbols cannot survive a full index.
///
/// Matches the exact root path rather than passing the root to `delete_project`, which resolves a directory to the indexed project that contains it and would delete a parent repository's index.
fn delete_existing_project(root: &str) -> anyhow::Result<Result<(), String>> {
    let projects = match list_projects(ProjectDetail::Identity)? {
        Ok(projects) => projects,
        Err(reason) => return Ok(Err(format!("Could not list existing projects: {reason}"))),
    };
    let resolved_root = canonical_path(root);
    let existing = projects.iter().find(|project| {
        nonblank_string(field(project, "root_path"))
            .is_some_and(|project_root| canonical_path(project_root) == resolved_root)
    });
    let Some(existing) = existing else {
        return Ok(Ok(()));
    };
    let Some(project_name) = nonblank_string(field(existing, "name")) else {
        return Ok(Err(
            "Could not delete existing project: missing project name.".to_string(),
        ));
    };
    let delete_result = call_codebase_memory_tool(
        "delete_project",
        &tool_arguments(json!({ "project": project_name })),
        None,
    )?;
    Ok(match delete_result {
        Err(reason) => Err(format!(
            "Could not delete existing project: {}",
            readable_tool_reason(&reason)
        )),
        Ok(value) if nonblank_string(field(record_value(&value), "status")) == Some("deleted") => {
            Ok(())
        }
        Ok(_) => Err("Could not delete existing project: invalid deletion response.".to_string()),
    })
}

/// Shortens JSON-encoded failures to their hint, as in `{"outcome":"timeout","hint":"retry"}` → `timeout: retry`; other reasons pass through.
fn readable_tool_reason(reason: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<Value>(reason) {
        let payload = record_value(&parsed);
        let outcome = nonblank_string(field(payload, "outcome"));
        if let Some(hint) = nonblank_string(field(payload, "hint")) {
            return match outcome {
                None => hint.to_string(),
                Some(outcome) => format!("{outcome}: {hint}"),
            };
        }
    }
    reason.to_string()
}

/// The arguments object of a `json!` object literal.
pub fn tool_arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(arguments) => arguments,
        _ => unreachable!("tool arguments are written as an object literal"),
    }
}

fn record_outage(root: &str, reason: String) {
    let mut first_outage = lock_state(&FIRST_OUTAGE_REASON);
    if first_outage.is_none() {
        *first_outage = Some(reason.clone());
    }
    failure_reasons().insert(root.to_string(), reason);
}

fn active_operations() -> MutexGuard<'static, Vec<ActiveOperation>> {
    lock_state(&ACTIVE_OPERATIONS)
}

fn failure_reasons() -> MutexGuard<'static, HashMap<String, String>> {
    lock_state(&*FAILURE_REASONS)
}

fn lock_state<T>(state: &'static Mutex<T>) -> MutexGuard<'static, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}
