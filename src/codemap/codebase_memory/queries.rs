//! The backend operations behind the `backend` and `index` commands, the retried Cypher query that inspect and signals run, and the reader that turns a query payload into rows.

use std::sync::LazyLock;
use std::time::Instant;

use serde_json::{Map, Value, json};

use super::client::{
    CodebaseMemoryProjectStatus, ProjectDetail, call_codebase_memory_tool, list_projects,
    tool_arguments, with_fresh_codebase_memory_project,
};
use super::supervisor::MISSING_TOOL_RESPONSE;
use super::transport::row_record;
use crate::json_utils::{array_value, field, record_value};
use crate::regex_utils::JsRegex;

#[derive(Debug)]
pub struct CodebaseMemoryStatusResult {
    pub project_name: String,
    pub status: CodebaseMemoryProjectStatus,
    pub nodes: Option<f64>,
    pub edges: Option<f64>,
    pub schema_node_labels: Option<usize>,
    pub schema_edge_types: Option<usize>,
}

#[derive(Debug)]
pub struct CodebaseMemoryIndexResult {
    pub status: CodebaseMemoryStatusResult,
    pub elapsed_ms: f64,
}

#[derive(Debug)]
pub struct CodebaseMemoryChangeOptions {
    pub scope: Option<String>,
    pub depth: Option<i64>,
    pub base_branch: String,
    pub since: Option<String>,
}

#[derive(Debug)]
pub struct CodebaseMemoryProjectQueryResult {
    pub status: CodebaseMemoryProjectStatus,
    pub value: Value,
}

const QUERY_REQUEST_TIMEOUT_MS: u64 = 30_000;
/// The backend's ceiling for changed files and impacted symbols, which default to 20 and 200; Codemap's output budget bounds what is printed.
const CHANGE_ROW_LIMIT: u64 = 5_000;
static RETRYABLE_QUERY_FAILURE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"\b(?:ETIMEDOUT|timed out|timeout)\b", "i"));

pub fn codebase_memory_projects(root: &str) -> anyhow::Result<Option<Vec<Map<String, Value>>>> {
    let listing =
        with_fresh_codebase_memory_project(
            root,
            |_| Ok(list_projects(ProjectDetail::Stats)?.ok()),
        )?;
    Ok(listing.flatten())
}

pub fn codebase_memory_schema(root: &str) -> anyhow::Result<Option<Value>> {
    let schema = with_fresh_codebase_memory_project(root, |project| {
        let result = call_codebase_memory_tool(
            "get_graph_schema",
            &tool_arguments(json!({ "project": project.name })),
            None,
        )?;
        Ok(result.ok())
    })?;
    Ok(present(schema.flatten()))
}

/// Runs `query` as given; refusing mutating Cypher is left to the `backend query` command.
pub fn codebase_memory_query(
    root: &str,
    query: &str,
    max_rows: Option<i64>,
) -> anyhow::Result<Option<Value>> {
    let result = codebase_memory_query_with_status(root, query, max_rows)?;
    Ok(present(result.map(|result| result.value)))
}

/// Retries once when the backend times out or returns no response; `status` is `Partial` when indexing skipped files.
pub fn codebase_memory_query_with_status(
    root: &str,
    query: &str,
    max_rows: Option<i64>,
) -> anyhow::Result<Option<CodebaseMemoryProjectQueryResult>> {
    let result = with_fresh_codebase_memory_project(root, |project| {
        let mut args = tool_arguments(json!({ "project": project.name, "query": query }));
        if let Some(max_rows) = max_rows {
            args.insert("max_rows".to_string(), json!(max_rows));
        }
        let mut result =
            call_codebase_memory_tool("query_graph", &args, Some(QUERY_REQUEST_TIMEOUT_MS))?;
        if let Err(reason) = &result
            && (reason == MISSING_TOOL_RESPONSE || RETRYABLE_QUERY_FAILURE.test(reason))
        {
            result =
                call_codebase_memory_tool("query_graph", &args, Some(QUERY_REQUEST_TIMEOUT_MS))?;
        }
        Ok(result.ok().map(|value| CodebaseMemoryProjectQueryResult {
            status: project.status,
            value,
        }))
    })?;
    Ok(result.flatten())
}

/// None when the payload is not tabular or lacks a required column, so callers can tell a backend mismatch from an empty result.
///
/// An array row takes one field per column, leaving out the columns past its last cell, and is kept even when that leaves it empty; an object row passes through and is kept only when it has a field.
pub fn codebase_memory_query_rows(
    value: &Value,
    required_columns: &[&str],
) -> Option<Vec<Map<String, Value>>> {
    let payload = record_value(value);
    let (Value::Array(columns), Value::Array(rows)) =
        (field(payload, "columns"), field(payload, "rows"))
    else {
        return None;
    };
    let columns: Vec<&str> = columns.iter().filter_map(Value::as_str).collect();
    if required_columns
        .iter()
        .any(|column| !columns.contains(column))
    {
        return None;
    }
    Some(
        rows.iter()
            .filter_map(|row| match row {
                Value::Array(cells) if !columns.is_empty() => Some(row_record(&columns, cells)),
                _ => Some(record_value(row).clone()).filter(|record| !record.is_empty()),
            })
            .collect(),
    )
}

pub fn codebase_memory_changes(
    root: &str,
    options: &CodebaseMemoryChangeOptions,
) -> anyhow::Result<Option<Value>> {
    let changes = with_fresh_codebase_memory_project(root, |project| {
        let mut args = tool_arguments(json!({
            "project": project.name,
            "changed_limit": CHANGE_ROW_LIMIT,
            "limit": CHANGE_ROW_LIMIT,
        }));
        if let Some(scope) = &options.scope {
            args.insert("scope".to_string(), json!(scope));
        }
        if let Some(depth) = options.depth {
            args.insert("depth".to_string(), json!(depth));
        }
        args.insert("base_branch".to_string(), json!(options.base_branch));
        if let Some(since) = &options.since {
            args.insert("since".to_string(), json!(since));
        }
        let result = call_codebase_memory_tool("detect_changes", &args, None)?;
        Ok(result.ok())
    })?;
    Ok(present(changes.flatten()))
}

pub fn codebase_memory_status(root: &str) -> anyhow::Result<Option<CodebaseMemoryStatusResult>> {
    with_fresh_codebase_memory_project(root, |project| {
        let schema_result = call_codebase_memory_tool(
            "get_graph_schema",
            &tool_arguments(json!({ "project": project.name })),
            None,
        )?;
        let schema = schema_result.as_ref().ok().map(record_value);
        Ok(CodebaseMemoryStatusResult {
            project_name: project.name.clone(),
            status: project.status,
            nodes: project.nodes,
            edges: project.edges,
            schema_node_labels: schema
                .map(|schema| array_value(field(schema, "node_labels")).len()),
            schema_edge_types: schema.map(|schema| array_value(field(schema, "edge_types")).len()),
        })
    })
}

/// Times `codebase_memory_status`, whose fresh-index setup is the refresh being measured.
pub fn codebase_memory_index(root: &str) -> anyhow::Result<Option<CodebaseMemoryIndexResult>> {
    let start = Instant::now();
    let Some(status) = codebase_memory_status(root)? else {
        return Ok(None);
    };
    Ok(Some(CodebaseMemoryIndexResult {
        status,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    }))
}

/// A JSON `null` payload reads as a failure, because it is indistinguishable from the null a failed operation returns.
fn present(value: Option<Value>) -> Option<Value> {
    value.filter(|value| !value.is_null())
}
