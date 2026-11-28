//! Fills the scanner's per-file record from Codebase Memory definitions for files the working-tree scanner cannot parse, so summary and inspection read every language through one shape. Only definition names, kinds, and line spans are filled: imports, exports, calls, and documentation stay empty.

use std::path::Path;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::json_utils::{field, js_string, nonblank_string, number_value};
use crate::path_utils::{extname, join};
use crate::regex_utils::JsRegex;

use super::super::scanner::{
    ClassSpan, FileMetrics, FunctionSpan, SourceLanguage, create_file_metrics,
    definition_identifier, is_generated_path, is_ignored_path, is_supported_source_path,
    is_test_path,
};
use super::inventory::{FileCategory, category_for_path};

pub const BACKEND_DEFINITION_COLUMNS: [&str; 6] = [
    "label",
    "name",
    "file_path",
    "start_line",
    "end_line",
    "is_test",
];

/// A quoted `Function` or `Method` inside the label text, which the backend returns as a JSON list in a string: `["Method"]` matches, `["Class"]` does not.
static FUNCTION_LABEL: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r#""(?:Function|Method)""#, ""));

/// Selects definitions outside the scanner's suffixes, so a Python or TypeScript project returns no rows; `file` narrows to one project-relative path, `None` to the whole project.
pub fn backend_definitions_query(file: Option<&str>) -> String {
    let scanned: Vec<String> = SourceLanguage::ALL
        .iter()
        .flat_map(|language| language.suffixes())
        .map(|suffix| format!("d.file_path ENDS WITH '{suffix}'"))
        .collect();
    let mut conditions = vec![format!("NOT ({})", scanned.join(" OR "))];
    if let Some(file) = file {
        conditions.push(format!(
            "d.file_path = {}",
            serde_json::to_string(file).expect("a string always serializes")
        ));
    }
    [
        "MATCH (d:Function|Method|Class|Struct|Enum|Interface|Type)".to_string(),
        format!("WHERE {}", conditions.join(" AND ")),
        "RETURN labels(d) AS label, d.name AS name, d.file_path AS file_path, d.start_line AS start_line, d.end_line AS end_line, d.is_test AS is_test".to_string(),
    ]
    .join(" ")
}

/// One record per file, in first-seen order; rows under ignored, generated, or non-code paths, in files the scanner parses or that do not exist (the backend names pseudo-files such as `<python-builtins>`), or without a name or start line are dropped, as are test definitions unless `include_tests`.
pub fn backend_file_metrics(
    root: &str,
    rows: &[Map<String, Value>],
    include_tests: bool,
) -> Vec<FileMetrics> {
    let mut metrics_by_path: IndexMap<String, FileMetrics> = IndexMap::new();
    for row in rows {
        let name = nonblank_string(field(row, "name"));
        let rel_path = nonblank_string(field(row, "file_path"));
        let start_line = number_value(field(row, "start_line"));
        let (Some(name), Some(rel_path)) = (name, rel_path) else {
            continue;
        };
        if start_line.is_nan()
            || start_line < 1.0
            || is_supported_source_path(rel_path)
            || is_ignored_path(rel_path)
            || is_generated_path(rel_path)
            || category_for_path(rel_path) != FileCategory::Code
            || (!include_tests
                && (is_test_path(rel_path) || js_string(field(row, "is_test")) == "true"))
            || !Path::new(&join(&[root, rel_path])).exists()
        {
            continue;
        }
        let metrics = metrics_by_path
            .entry(rel_path.to_string())
            .or_insert_with(|| {
                create_file_metrics(&join(&[root, rel_path]), rel_path, &extname(rel_path))
            });
        let span = (number_value(field(row, "end_line")) - start_line + 1.0).max(1.0);
        metrics.defines += 1;
        if FUNCTION_LABEL.test(&js_string(field(row, "label"))) {
            metrics.function_names.push(name.to_string());
            metrics.function_spans.push(FunctionSpan {
                name: name.to_string(),
                identifier: definition_identifier(rel_path, name),
                span: span as usize,
                start_line: start_line as usize,
            });
        } else {
            metrics.class_spans.push(ClassSpan {
                name: name.to_string(),
                span: span as usize,
                start_line: start_line as usize,
            });
        }
    }
    metrics_by_path.into_values().collect()
}
