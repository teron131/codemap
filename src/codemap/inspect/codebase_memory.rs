//! Backend `inspect` lane for exactly one matching graph symbol whose source the backend returns. Other targets fall back to the working tree.

use std::sync::LazyLock;

use indexmap::IndexSet;
use serde_json::{Map, Value, json};

use crate::codebase_memory::{
    call_codebase_memory_tool, codebase_memory_query_rows, codebase_memory_query_with_status,
    line_location, symbol_name, tool_arguments, with_fresh_codebase_memory_project,
};
use crate::json_utils::{array_value, field, nonempty_string, number_field, record_value};
use crate::number_utils::{number_to_string, slice_index, to_number};
use crate::path_utils::{canonical_path, is_absolute, relative};
use crate::regex_utils::JsRegex;
use crate::source::extraction::{
    BACKEND_DEFINITION_COLUMNS, FileCategory, backend_definitions_query, backend_file_metrics,
    category_for_path,
};
use crate::source::scanner::{FileMetrics, is_supported_source_path};
use crate::text_utils::{js_trim, js_trim_end};

use super::targets::{InspectTargetKind, inspect_path_target_kind, normalize_target};

#[derive(Debug)]
pub struct CodebaseMemoryInspectResult {
    pub name: String,
    pub file_path: Option<String>,
    pub start_line: Option<f64>,
    pub end_line: Option<f64>,
    pub metric_facts: Vec<String>,
    pub signature: Option<String>,
    pub source: String,
    pub callers: Vec<String>,
    pub callees: Vec<String>,
}

const TRACE_DEPTH: i64 = 2;
/// The backend's own ceiling; Codemap's `--limit` bounds what is printed.
const TRACE_ROW_LIMIT: i64 = 5_000;
const FILE_DEFINITION_LIMIT: i64 = 5_000;
const NODE_PROPERTY_COLUMNS: [&str; 5] = [
    "signature",
    "return_type",
    "complexity",
    "cognitive",
    "lines",
];

static SIGNATURE_WHITESPACE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(?:\\n|\s)+", "g"));
static OPEN_PAREN_SPACE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\(\s+", "g"));
static CLOSE_PAREN_SPACE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+\)", "g"));
static TRAILING_COMMA: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r",\s*\)", "g"));
static WHITESPACE_RUN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+", "g"));
static HOP_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+\(.*", ""));
static TYPESCRIPT_FILE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.[cm]?tsx?$", ""));

/// Empty unless the target is one code file the working-tree scanner cannot parse; also empty when the backend is unavailable, so the file still renders without its definitions.
pub fn backend_file_definitions(root: &str, raw_target: &str) -> anyhow::Result<Vec<FileMetrics>> {
    let target = normalize_target(root, raw_target);
    if inspect_path_target_kind(root, &target) != Some(InspectTargetKind::File)
        || is_supported_source_path(&target)
        || category_for_path(&target) != FileCategory::Code
    {
        return Ok(Vec::new());
    }
    let result = codebase_memory_query_with_status(
        root,
        &backend_definitions_query(Some(&target)),
        Some(FILE_DEFINITION_LIMIT),
    )?;
    let rows = result
        .and_then(|result| codebase_memory_query_rows(&result.value, &BACKEND_DEFINITION_COLUMNS));
    Ok(backend_file_metrics(root, &rows.unwrap_or_default(), true))
}

pub fn codebase_memory_inspect(
    root: &str,
    target: &str,
    limit: i64,
) -> anyhow::Result<Option<CodebaseMemoryInspectResult>> {
    if target.contains('/') || target.contains('\\') {
        return Ok(None);
    }
    let result = with_fresh_codebase_memory_project(root, |project| {
        let search_result = call_codebase_memory_tool(
            "search_graph",
            &tool_arguments(json!({
                "project": project.name,
                "query": target,
                "limit": limit,
            })),
            None,
        )?;
        let Ok(search_value) = search_result else {
            return Ok(None);
        };
        let Some(qualified_name) = unique_qualified_name(&search_value, target) else {
            return Ok(None);
        };
        let snippet_result = call_codebase_memory_tool(
            "get_code_snippet",
            &tool_arguments(json!({
                "project": project.name,
                "qualified_name": qualified_name,
                "source_mode": "full",
            })),
            None,
        )?;
        let snippet = match &snippet_result {
            Ok(value) => record_value(value).clone(),
            Err(_) => Map::new(),
        };
        let Some(source) = nonempty_string(field(&snippet, "source")) else {
            return Ok(None);
        };
        let node_result = call_codebase_memory_tool(
            "query_graph",
            &tool_arguments(json!({
                "project": project.name,
                "query": node_properties_query(&qualified_name),
            })),
            None,
        )?;
        let node_rows = match &node_result {
            Ok(value) => codebase_memory_query_rows(value, &NODE_PROPERTY_COLUMNS),
            Err(_) => None,
        };
        let node = node_rows
            .and_then(|rows| rows.into_iter().next())
            .unwrap_or_default();
        let trace_result = call_codebase_memory_tool(
            "trace_path",
            &tool_arguments(json!({
                "project": project.name,
                "function_name": qualified_name,
                "mode": "calls",
                "direction": "both",
                "depth": TRACE_DEPTH,
                "limit": TRACE_ROW_LIMIT,
                "risk_labels": false,
            })),
            None,
        )?;
        let trace = match &trace_result {
            Ok(value) => record_value(value).clone(),
            Err(_) => Map::new(),
        };
        let name = nonempty_string(field(&snippet, "name"))
            .unwrap_or(target)
            .to_string();
        let excluded_names = excluded_trace_names(&[name.clone(), qualified_name.clone()]);
        Ok(Some(CodebaseMemoryInspectResult {
            file_path: display_file_path(nonempty_string(field(&snippet, "file_path")), root),
            start_line: number_field(field(&snippet, "start_line")),
            end_line: number_field(field(&snippet, "end_line")),
            metric_facts: metric_facts(
                &node,
                field(&snippet, "callers"),
                field(&snippet, "callees"),
            ),
            signature: signature_text(&node, &name),
            source: source.to_string(),
            callers: trace_rows(
                field(record_value(field(&trace, "callers")), "rows"),
                &excluded_names,
            ),
            callees: trace_rows(
                field(record_value(field(&trace, "callees")), "rows"),
                &excluded_names,
            ),
            name,
        }))
    })?;
    Ok(result.flatten())
}

/// Node properties the snippet leaves out; the qualified name is quoted as a Cypher string literal, whose escapes match JSON's.
fn node_properties_query(qualified_name: &str) -> String {
    format!(
        "MATCH (n) WHERE n.qualified_name = {} RETURN n.signature AS signature, n.return_type AS return_type, n.complexity AS complexity, n.cognitive AS cognitive, n.lines AS lines",
        serde_json::to_string(qualified_name).expect("a string always serializes")
    )
}

/// `None` unless exactly one qualified name matches the target by full name or `.target` suffix.
fn unique_qualified_name(value: &Value, target: &str) -> Option<String> {
    let suffix = format!(".{target}");
    let matches: IndexSet<&str> = array_value(field(record_value(value), "rows"))
        .iter()
        .filter_map(|row| nonempty_string(field(record_value(row), "qn")))
        .filter(|qualified_name| *qualified_name == target || qualified_name.ends_with(&suffix))
        .collect();
    if matches.len() == 1 {
        matches.first().map(|name| (*name).to_string())
    } else {
        None
    }
}

/// The backend stores cyclomatic complexity as `complexity` and returns metrics as numeric strings.
fn metric_facts(node: &Map<String, Value>, callers: &Value, callees: &Value) -> Vec<String> {
    [
        ("cyclomatic", field(node, "complexity")),
        ("cognitive", field(node, "cognitive")),
        ("lines", field(node, "lines")),
        ("callers", callers),
        ("callees", callees),
    ]
    .into_iter()
    .filter_map(|(name, value)| {
        let number = match value {
            Value::String(text) if !text.is_empty() => to_number(text),
            Value::Number(number) => number.as_f64()?,
            _ => return None,
        };
        number
            .is_finite()
            .then(|| format!("{name}={}", number_to_string(number)))
    })
    .collect()
}

/// Appends the return type unless the signature already ends with it, as in `(root)` with `str` → `run(root) -> str`.
fn signature_text(node: &Map<String, Value>, name: &str) -> Option<String> {
    let signature = nonempty_string(field(node, "signature"))?;
    let full_signature = match nonempty_string(field(node, "return_type")) {
        Some(return_type) if !signature_already_includes_return_type(signature, return_type) => {
            let separator = if return_type.starts_with(':') {
                ""
            } else if return_type.starts_with("->") {
                " "
            } else {
                " -> "
            };
            format!("{signature}{separator}{return_type}")
        }
        _ => signature.to_string(),
    };
    Some(compact_signature(&full_signature, name))
}

/// Collapses whitespace, including the escaped `\n` the backend stores, and a trailing comma, and prepends a missing name, as in `(\n  a,\n  b,\n)` → `run(a, b)`.
fn compact_signature(signature: &str, name: &str) -> String {
    let text = SIGNATURE_WHITESPACE.replace(signature, " ");
    let text = OPEN_PAREN_SPACE.replace(&text, "(");
    let text = CLOSE_PAREN_SPACE.replace(&text, ")");
    let text = TRAILING_COMMA.replace(&text, ")");
    let text = js_trim(&text);
    if text.starts_with('(') {
        format!("{name}{text}")
    } else {
        text.to_string()
    }
}

fn signature_already_includes_return_type(signature: &str, return_type: &str) -> bool {
    let normalized = WHITESPACE_RUN.replace(signature, " ");
    let normalized = js_trim(&normalized);
    let normalized_return = WHITESPACE_RUN.replace(return_type, " ");
    let normalized_return = js_trim(&normalized_return);
    if normalized_return.starts_with(':') || normalized_return.starts_with("->") {
        return normalized.ends_with(normalized_return);
    }
    normalized.ends_with(&format!("-> {normalized_return}"))
        || normalized.ends_with(&format!(": {normalized_return}"))
}

fn trace_rows(value: &Value, excluded: &IndexSet<String>) -> Vec<String> {
    unique_trace_rows(
        array_value(value)
            .iter()
            .filter_map(|item| {
                let record = record_value(item);
                let name = nonempty_string(field(record, "name"))?;
                let qualified_name = nonempty_string(field(record, "qn"));
                if excluded.contains(name)
                    || qualified_name
                        .is_some_and(|qualified_name| excluded.contains(qualified_name))
                {
                    return None;
                }
                Some(match number_field(field(record, "hop")) {
                    Some(hop) if hop > 1.0 => format!("{name} (hop {})", number_to_string(hop)),
                    _ => name.to_string(),
                })
            })
            .collect(),
    )
}

/// Deduplicates rows by name, the row with any ` (hop N)` suffix cut (`save (hop 2)` → `save`), keeping each name's first row and the rows' nearest-hop order.
fn unique_trace_rows(rows: Vec<String>) -> Vec<String> {
    let mut seen = IndexSet::new();
    let mut unique = Vec::new();
    for row in rows {
        let key = HOP_SUFFIX.replace(&row, "");
        if !seen.insert(key) {
            continue;
        }
        unique.push(row);
    }
    unique
}

fn excluded_trace_names(names: &[String]) -> IndexSet<String> {
    let mut excluded = IndexSet::new();
    for name in names {
        excluded.insert(name.clone());
        let short = symbol_name(name);
        if !short.is_empty() {
            excluded.insert(short.to_string());
        }
    }
    excluded
}

fn display_file_path(value: Option<&str>, root: &str) -> Option<String> {
    let value = value?;
    if is_absolute(value) {
        return Some(relative(&canonical_path(root), &canonical_path(value)));
    }
    Some(value.to_string())
}

pub fn render_codebase_memory_inspection(
    result: &CodebaseMemoryInspectResult,
    limit: i64,
) -> String {
    let mut lines = vec![format!("# Inspect: {}", result.name), String::new()];
    if let Some(file_path) = &result.file_path {
        lines.push(format!(
            "Source: {}",
            line_location(file_path, result.start_line, result.end_line)
        ));
    }
    if !result.metric_facts.is_empty() {
        lines.push(format!("Metrics: {}", result.metric_facts.join(", ")));
    }
    append_code(&mut lines, result, limit);
    append_trace(&mut lines, result, limit);
    js_trim(&lines.join("\n")).to_string()
}

fn append_code(lines: &mut Vec<String>, result: &CodebaseMemoryInspectResult, limit: i64) {
    lines.push(String::new());
    lines.push("## Code".to_string());
    if let Some(signature) = &result.signature {
        lines.push(format!("Signature: {signature}"));
    }
    let source_lines: Vec<&str> = js_trim_end(&result.source).split('\n').collect();
    let shown_lines =
        &source_lines[..slice_index(source_lines.len(), (limit.saturating_mul(4)).max(12))];
    lines.push(String::new());
    lines.push(format!(
        "```{}",
        code_fence_language(result.file_path.as_deref())
    ));
    lines.extend(shown_lines.iter().map(|line| line.to_string()));
    if source_lines.len() > shown_lines.len() {
        lines.push(format!(
            "// ... {} more lines",
            source_lines.len() - shown_lines.len()
        ));
    }
    lines.push("```".to_string());
}

fn append_trace(lines: &mut Vec<String>, result: &CodebaseMemoryInspectResult, limit: i64) {
    let callers = &result.callers[..slice_index(result.callers.len(), limit)];
    let callees = &result.callees[..slice_index(result.callees.len(), limit)];
    if callers.is_empty() && callees.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push("## Calls".to_string());
    if !callers.is_empty() {
        lines.push(format!(
            "Callers within {TRACE_DEPTH} hops: {}",
            result.callers.len()
        ));
        lines.extend(callers.iter().map(|item| format!("- {item}")));
    }
    if !callees.is_empty() {
        lines.push(format!(
            "Callees within {TRACE_DEPTH} hops: {}",
            result.callees.len()
        ));
        lines.extend(callees.iter().map(|item| format!("- {item}")));
    }
}

fn code_fence_language(file_path: Option<&str>) -> &'static str {
    let Some(file_path) = file_path else {
        return "";
    };
    if TYPESCRIPT_FILE.test(file_path) {
        return "ts";
    }
    if file_path.ends_with(".py") {
        return "py";
    }
    if file_path.ends_with(".json") {
        return "json";
    }
    ""
}
