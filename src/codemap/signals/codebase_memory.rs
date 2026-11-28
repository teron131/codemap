//! Codebase Memory function metrics for `top` and `all`: one query ranked in the backend, each row checked against the working tree, and the merge with working-tree rows.

use std::cmp::Ordering;
use std::path::Path;

use indexmap::IndexSet;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::codebase_memory::{
    CodebaseMemoryProjectStatus, codebase_memory_failure_reason, codebase_memory_query_rows,
    codebase_memory_query_with_status,
};
use crate::json_utils::{
    array_value, field, js_number_value, nonblank_string, number_value, serialize_js_number,
};
use crate::number_utils::numeric_order;
use crate::path_utils::join;
use crate::source::extraction::backend_only_languages;
use crate::source::scanner::is_ignored_path;
use crate::text_utils::compare_text;

use super::payload::is_signal_path;
use super::schema::{Row, SignalSection};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Freshness {
    Fresh,
    Partial,
    Degraded,
}

impl Freshness {
    fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Partial => "partial",
            Self::Degraded => "degraded",
        }
    }
}

struct BackendFunctionMetrics {
    freshness: Freshness,
    reason: Option<String>,
    rows: Vec<FunctionMetricRow>,
}

/// The metrics stay `f64` because the backend may report fractional values; each serializes through `js_number_value`, so a whole value prints as an integer.
#[derive(Serialize)]
struct FunctionMetricRow {
    name: String,
    path: String,
    #[serde(serialize_with = "serialize_js_number")]
    line: f64,
    #[serde(serialize_with = "serialize_js_number")]
    lines: f64,
    #[serde(serialize_with = "serialize_js_number")]
    cognitive: f64,
    #[serde(serialize_with = "serialize_js_number")]
    cyclomatic: f64,
    #[serde(
        rename = "hiddenQuadratic",
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_optional_js_number"
    )]
    hidden_quadratic: Option<f64>,
}

const BACKEND_FUNCTION_METRICS_COLUMNS: [&str; 8] = [
    "name",
    "file_path",
    "start_line",
    "end_line",
    "lines",
    "complexity",
    "cognitive",
    "linear_scan_in_loop",
];
const BACKEND_FUNCTION_METRICS_LIMIT: usize = 100;
const BACKEND_FUNCTION_METRICS_FILE_LIMIT: usize = 10_000;

/// `top` fills backend rows out with distinct working-tree rows, while `all` carries backend rows alone; a bounded payload with more than `BACKEND_FUNCTION_METRICS_FILE_LIMIT` eligible files skips the backend.
/// Backend rows cover every language Codebase Memory indexes; `backendOnlyLanguages` names the ones among them the working-tree scanner cannot parse, and is absent when there are none.
pub fn add_backend_function_metrics(
    mut payload: Map<String, Value>,
    section: SignalSection,
    root: &str,
    include_tests: bool,
) -> anyhow::Result<Map<String, Value>> {
    if section != SignalSection::Top && section != SignalSection::All {
        return Ok(payload);
    }
    let coverage = field(&payload, "coverage");
    if numeric_field(&coverage["eligibleFiles"]) > BACKEND_FUNCTION_METRICS_FILE_LIMIT as f64 {
        payload.insert("backendStatus".to_string(), json!("skipped"));
        payload.insert(
            "backendReason".to_string(),
            json!(format!(
                "eligible source files exceed {BACKEND_FUNCTION_METRICS_FILE_LIMIT}"
            )),
        );
        return Ok(payload);
    }
    let backend = backend_function_metrics(root, include_tests)?;
    let paths: Vec<String> = backend.rows.iter().map(|row| row.path.clone()).collect();
    let languages = backend_only_languages(&paths);
    let mut function_metrics = backend
        .rows
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<Value>, _>>()?;
    if section == SignalSection::Top {
        function_metrics.extend(
            local_fallback_rows(&backend, array_value(field(&payload, "functionMetrics")))
                .into_iter()
                .cloned(),
        );
    }
    payload.insert("freshness".to_string(), json!(backend.freshness.as_str()));
    if let Some(reason) = backend.reason {
        payload.insert("backendReason".to_string(), json!(reason));
    }
    if !languages.is_empty() {
        payload.insert("backendOnlyLanguages".to_string(), json!(languages));
    }
    payload.insert(
        "functionMetrics".to_string(),
        Value::Array(function_metrics),
    );
    Ok(payload)
}

/// The working-tree rows that fill filtered, partial, or degraded backend rows, skipping functions already listed.
fn local_fallback_rows<'a>(
    backend: &BackendFunctionMetrics,
    local_rows: &'a [Value],
) -> Vec<&'a Value> {
    if backend.freshness == Freshness::Fresh && backend.rows.len() >= BACKEND_FUNCTION_METRICS_LIMIT
    {
        return vec![];
    }
    let mut seen: IndexSet<String> = backend
        .rows
        .iter()
        .map(|row| function_metric_key(&row.path, &row.name))
        .collect();
    let mut rows = vec![];
    for value in local_rows {
        let Value::Object(row) = value else {
            continue;
        };
        let text = |key| field(row, key).as_str().unwrap_or_default();
        if seen.insert(function_metric_key(text("path"), text("name"))) {
            rows.push(value);
        }
    }
    rows
}

fn function_metric_key(path: &str, name: &str) -> String {
    format!("{path}\0{name}")
}

fn backend_function_metrics(
    root: &str,
    include_tests: bool,
) -> anyhow::Result<BackendFunctionMetrics> {
    let result = codebase_memory_query_with_status(
        root,
        &function_metrics_query(include_tests),
        Some(BACKEND_FUNCTION_METRICS_LIMIT as i64),
    )?;
    let Some(result) = result else {
        return Ok(BackendFunctionMetrics {
            freshness: Freshness::Degraded,
            reason: codebase_memory_failure_reason(root),
            rows: vec![],
        });
    };
    let Some(query_rows) =
        codebase_memory_query_rows(&result.value, &BACKEND_FUNCTION_METRICS_COLUMNS)
    else {
        return Ok(BackendFunctionMetrics {
            freshness: Freshness::Degraded,
            reason: Some(
                "Codebase Memory returned an unknown function-metrics payload.".to_string(),
            ),
            rows: vec![],
        });
    };
    let mut rows: Vec<FunctionMetricRow> = query_rows
        .iter()
        .filter_map(|row| function_metric_row(root, row, include_tests))
        .collect();
    rows.sort_by(compare_function_metrics);
    Ok(BackendFunctionMetrics {
        freshness: if result.status == CodebaseMemoryProjectStatus::Partial {
            Freshness::Partial
        } else {
            Freshness::Fresh
        },
        reason: None,
        rows,
    })
}

/// Ranks functions and methods in the backend so its row limit keeps the true top rows; the backend orders by returned aliases only, so metrics are coalesced in `RETURN`.
fn function_metrics_query(include_tests: bool) -> String {
    let mut parts = vec!["MATCH (f:Function|Method)"];
    if !include_tests {
        parts.push("WHERE f.is_test = false");
    }
    parts.push("RETURN f.name AS name, f.file_path AS file_path, f.start_line AS start_line, f.end_line AS end_line, coalesce(f.lines, 0) AS lines, coalesce(f.complexity, 0) AS complexity, coalesce(f.cognitive, 0) AS cognitive, f.linear_scan_in_loop AS linear_scan_in_loop");
    parts.push("ORDER BY cognitive DESC, complexity DESC, lines DESC, file_path, name");
    parts.join(" ")
}

/// Types one backend function row after verifying its current source path.
fn function_metric_row(root: &str, row: &Row, include_tests: bool) -> Option<FunctionMetricRow> {
    let name = nonblank_string(field(row, "name"))?;
    let file_path = nonblank_string(field(row, "file_path"))?;
    if !Path::new(&join(&[root, file_path])).exists() {
        return None;
    }
    if is_ignored_path(file_path) || !is_signal_path(file_path, include_tests) {
        return None;
    }
    let line = numeric_field(field(row, "start_line"));
    let lines = numeric_field(field(row, "lines"));
    let hidden_quadratic = numeric_field(field(row, "linear_scan_in_loop"));
    Some(FunctionMetricRow {
        name: name.to_string(),
        path: file_path.to_string(),
        line,
        // The backend leaves `lines` at 0 for some definitions it still bounds, such as Rust methods.
        lines: if lines != 0.0 {
            lines
        } else {
            (numeric_field(field(row, "end_line")) - line + 1.0).max(0.0)
        },
        cognitive: numeric_field(field(row, "cognitive")),
        cyclomatic: numeric_field(field(row, "complexity")),
        hidden_quadratic: (hidden_quadratic > 0.0).then_some(hidden_quadratic),
    })
}

fn compare_function_metrics(left: &FunctionMetricRow, right: &FunctionMetricRow) -> Ordering {
    numeric_order(right.cognitive, left.cognitive)
        .then_with(|| numeric_order(right.cyclomatic, left.cyclomatic))
        .then_with(|| numeric_order(right.lines, left.lines))
        .then_with(|| compare_text(&left.path, &right.path))
        .then_with(|| compare_text(&left.name, &right.name))
}

/// Coerces as `number_value` does, so numeric strings count, and turns negative and non-finite results into 0.
fn numeric_field(value: &Value) -> f64 {
    let parsed = number_value(value);
    if parsed.is_finite() && parsed >= 0.0 {
        parsed
    } else {
        0.0
    }
}

fn serialize_optional_js_number<S: Serializer>(
    value: &Option<f64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.map(js_number_value).serialize(serializer)
}
