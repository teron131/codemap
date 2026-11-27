/** Owns one fresh backend snapshot and one backend session per project operation, and attributes backend failures to its lifecycle. */
import { nonblankString, numberField, recordValue } from "../json-utils.js";
import { canonicalPath } from "../path-utils.js";
import {
  acquireProjectLock,
  type CodebaseMemoryLock,
  projectLockPath,
  releaseProjectLock,
} from "./cache.js";
import {
  BackendSession,
  type CodebaseMemoryToolOptions,
  type CodebaseMemoryToolResult,
} from "./transport.js";

export type CodebaseMemoryReadyProject = {
  name: string;
  nodes: number | null;
  edges: number | null;
  status: "ready" | "partial";
};

type ActiveCodebaseMemoryOperation = {
  lock: CodebaseMemoryLock;
  project: CodebaseMemoryReadyProject | null;
  root: string;
  session: BackendSession;
};

type CodebaseMemoryRefreshResult =
  | { ok: true; project: CodebaseMemoryReadyProject }
  | { ok: false; reason: string };

const DEFAULT_INDEX_MODE = "full";
const INDEX_REQUEST_TIMEOUT_MS = 120_000;
const READY_INDEX_STATUSES = new Set(["complete", "completed", "indexed", "ready"]);
const PROJECTS_PAGE_LIMIT = 500;
// Permission denials as the backend and the OS word them: `chmod 0700 failed (errno 1)` and `socket_bind failed with EPERM` match, a timeout or `spawn … ENOENT` does not.
const PERMISSION_DENIED_RE =
  /\b(?:EPERM|EACCES)\b|operation not permitted|permission denied|\berrno (?:1|13)\b/i;
const activeOperations: ActiveCodebaseMemoryOperation[] = [];
const failureReasons = new Map<string, string>();
let reachedBackend = false;
let firstUnreachedReason: string | null = null;

/** Off for `CODEMAP_CODEBASE_MEMORY` values `0`, `false`, and `off`, and off by default under Vitest so tests reach a backend only when they opt in. */
function codebaseMemoryEnabled(): boolean {
  const value = process.env.CODEMAP_CODEBASE_MEMORY;
  if (process.env.VITEST === "true" && value === undefined) {
    return false;
  }
  return value !== "0" && value !== "false" && value !== "off";
}

/**
 * Runs one operation against a clean index while serializing the same repository across processes.
 *
 * Returns null when the backend is disabled, the lock is unavailable, or the refresh fails, recording why for `codebaseMemoryFailureReason`. Nested calls for the same root reuse the active snapshot, and `operation` must be synchronous because the lock is released when it returns.
 */
export function withFreshCodebaseMemoryProject<T>(
  root: string,
  operation: (project: CodebaseMemoryReadyProject) => T,
): T | null {
  if (!codebaseMemoryEnabled()) {
    failureReasons.set(canonicalPath(root), "Codebase Memory integration is disabled.");
    return null;
  }
  const resolvedRoot = canonicalPath(root);
  failureReasons.delete(resolvedRoot);
  const lockPath = projectLockPath(resolvedRoot);
  const activeOperation = activeOperations.find((active) => active.lock.path === lockPath);
  if (activeOperation !== undefined && activeOperation.project !== null) {
    return runSynchronousProjectOperation(activeOperation.project, operation);
  }
  const lock = acquireProjectLock(lockPath);
  if (lock === null) {
    const reason = `Could not acquire the operational cache lock at ${lockPath}.`;
    failureReasons.set(resolvedRoot, reason);
    firstUnreachedReason ??= reason;
    return null;
  }
  const active: ActiveCodebaseMemoryOperation = {
    lock,
    project: null,
    root: resolvedRoot,
    session: new BackendSession(lock),
  };
  activeOperations.push(active);
  try {
    const refresh = refreshProject(resolvedRoot);
    if (!refresh.ok) {
      failureReasons.set(resolvedRoot, refresh.reason);
      firstUnreachedReason ??= refresh.reason;
      return null;
    }
    reachedBackend = true;
    const project = refresh.project;
    active.project = project;
    return runSynchronousProjectOperation(project, operation);
  } finally {
    activeOperations.pop();
    active.session.close();
    releaseProjectLock(lock.path, lock.token);
  }
}

/** The latest failure recorded for `root`; each new operation and each successful call for that root clears it. */
export function codebaseMemoryFailureReason(root: string): string | null {
  return failureReasons.get(canonicalPath(root)) ?? null;
}

/** The first reason no operation in this process reached the backend; null once one did, when none tried, or when the integration is disabled. */
export function codebaseMemoryOutage(): string | null {
  return reachedBackend ? null : firstUnreachedReason;
}

/** True when the operating system refused the backend a file or socket, as an agent's command sandbox refuses its daemon directory and Unix socket. */
export function isPermissionDenial(reason: string): boolean {
  return PERMISSION_DENIED_RE.test(reason);
}

function runSynchronousProjectOperation<T>(
  project: CodebaseMemoryReadyProject,
  operation: (project: CodebaseMemoryReadyProject) => T,
): T {
  if (operation.constructor.name === "AsyncFunction") {
    throw new TypeError(
      "Codebase Memory project operations must be synchronous while the cache lock is held.",
    );
  }
  const value = operation(project);
  if (isPromiseLike(value)) {
    throw new TypeError(
      "Codebase Memory project operations must be synchronous while the cache lock is held.",
    );
  }
  return value;
}

function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    "then" in value &&
    typeof value.then === "function"
  );
}

function refreshProject(root: string): CodebaseMemoryRefreshResult {
  const deletion = deleteExistingProject(root);
  if (!deletion.ok) {
    return deletion;
  }
  const indexResult = callCodebaseMemoryTool(
    "index_repository",
    {
      repo_path: root,
      mode: process.env.CODEMAP_CODEBASE_MEMORY_INDEX_MODE ?? DEFAULT_INDEX_MODE,
      persistence: false,
    },
    {
      timeoutMs: INDEX_REQUEST_TIMEOUT_MS,
    },
  );
  if (!indexResult.ok) {
    return { ok: false, reason: `Index refresh failed: ${readableToolReason(indexResult.reason)}` };
  }
  const indexed = recordValue(indexResult.value);
  const projectName = nonblankString(indexed.project);
  const indexStatus = nonblankString(indexed.status);
  if (
    projectName === null ||
    indexStatus === null ||
    !READY_INDEX_STATUSES.has(indexStatus.toLowerCase())
  ) {
    return {
      ok: false,
      reason: `Index refresh returned ${indexStatus === null ? "no status" : `status ${indexStatus}`}.`,
    };
  }
  const skippedFiles =
    typeof indexed.skipped_count === "number" && indexed.skipped_count >= 0
      ? indexed.skipped_count
      : 0;
  return {
    ok: true,
    project: {
      name: projectName,
      nodes: numberField(indexed.nodes),
      edges: numberField(indexed.edges),
      status: skippedFiles > 0 ? "partial" : "ready",
    },
  };
}

/** Calls the backend through the active project operation's session and attributes failures to that operation; outside an operation, the call gets a session of its own. */
export function callCodebaseMemoryTool(
  name: string,
  args: Record<string, unknown>,
  options: CodebaseMemoryToolOptions = {},
): CodebaseMemoryToolResult {
  if (!codebaseMemoryEnabled()) {
    return { ok: false, reason: "disabled" };
  }
  const active = activeOperations.at(-1);
  if (active === undefined) {
    const session = new BackendSession();
    try {
      return session.callTool(name, args, options);
    } finally {
      session.close();
    }
  }
  const result = active.session.callTool(name, args, options);
  if (result.ok) {
    failureReasons.delete(active.root);
  } else {
    failureReasons.set(active.root, readableToolReason(result.reason));
  }
  return result;
}

/**
 * Every indexed project, read page by page because the backend returns at most 500 per call.
 *
 * `stats` adds node and edge counts at extra cost.
 */
export function listCodebaseMemoryProjects(
  detail: "identity" | "stats",
): { ok: true; projects: Record<string, unknown>[] } | { ok: false; reason: string } {
  const projects: Record<string, unknown>[] = [];
  for (;;) {
    const result = callCodebaseMemoryTool("list_projects", {
      detail,
      limit: PROJECTS_PAGE_LIMIT,
      offset: projects.length,
    });
    if (!result.ok) {
      return { ok: false, reason: readableToolReason(result.reason) };
    }
    const page = recordValue(result.value);
    if (!Array.isArray(page.projects)) {
      return { ok: false, reason: "invalid projects payload." };
    }
    projects.push(...page.projects.map(recordValue));
    if (page.has_more !== true || page.projects.length === 0) {
      return { ok: true, projects };
    }
  }
}

/**
 * Clears the current root's operational cache so deleted symbols cannot survive a full index.
 *
 * Matches the exact root path rather than passing the root to `delete_project`, which resolves a directory to the indexed project that contains it and would delete a parent repository's index.
 */
function deleteExistingProject(root: string): { ok: true } | { ok: false; reason: string } {
  const listing = listCodebaseMemoryProjects("identity");
  if (!listing.ok) {
    return { ok: false, reason: `Could not list existing projects: ${listing.reason}` };
  }
  const resolvedRoot = canonicalPath(root);
  const existing = listing.projects.find((project) => {
    const projectRoot = nonblankString(project.root_path);
    return projectRoot !== null && canonicalPath(projectRoot) === resolvedRoot;
  });
  if (existing === undefined) {
    return { ok: true };
  }
  const projectName = nonblankString(existing.name);
  if (projectName === null) {
    return { ok: false, reason: "Could not delete existing project: missing project name." };
  }
  const deleteResult = callCodebaseMemoryTool("delete_project", {
    project: projectName,
  });
  if (!deleteResult.ok) {
    return {
      ok: false,
      reason: `Could not delete existing project: ${readableToolReason(deleteResult.reason)}`,
    };
  }
  return nonblankString(recordValue(deleteResult.value).status) === "deleted"
    ? { ok: true }
    : { ok: false, reason: "Could not delete existing project: invalid deletion response." };
}

/** Shortens JSON-encoded failures to their hint, as in `{"outcome":"timeout","hint":"retry"}` → `timeout: retry`; other reasons pass through. */
function readableToolReason(reason: string): string {
  try {
    const payload = recordValue(JSON.parse(reason));
    const hint = nonblankString(payload.hint);
    const outcome = nonblankString(payload.outcome);
    if (hint !== null) {
      return outcome === null ? hint : `${outcome}: ${hint}`;
    }
  } catch {}
  return reason;
}
