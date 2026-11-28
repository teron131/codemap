//! Signals payload for trees above the detailed-analysis limit, parsing only the `PARSE_LIMIT` largest eligible files. Coverage reports parsed versus eligible counts instead of claiming relationship or mention coverage.

use anyhow::Result;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::math_utils::describe_numbers;
use crate::path_utils::join;
use crate::source::extraction::{FileCategory, InventoryEntry};
use crate::source::scanner::{
    FileMetrics, SourceLanguage, is_entrypoint_basename, scan_files, source_language,
};
use crate::text_utils::compare_text;

use super::file_profile::file_profile_row;
use super::function_lengths::function_lengths_by_language;
use super::payload::{RankKey, compare_by_length, is_signal_path};
use super::schema::{DenseFileRow, TotalLabel};
use super::usage::{Occurrences, function_usage_rows};

/// Limits syntax parsing independently from final output budgeting.
const PARSE_LIMIT: usize = 100;

/// A function definition without its mention count, which this path does not collect.
#[derive(Serialize)]
struct FunctionRow {
    language: SourceLanguage,
    name: String,
    identifier: String,
    file: String,
    line: usize,
    lines: usize,
}

fn rank_key(row: &FunctionRow) -> RankKey<'_> {
    RankKey {
        lines: row.lines,
        mentions: 0,
        identifier: &row.identifier,
    }
}

#[derive(Serialize)]
struct FunctionMetric<'a> {
    name: &'a str,
    path: &'a str,
    line: usize,
    lines: usize,
}

pub fn build_lightweight_signal_payload(
    files: &[InventoryEntry],
    include_tests: bool,
    root: &str,
) -> Result<Map<String, Value>> {
    let mut ranked_files: Vec<&InventoryEntry> = files
        .iter()
        .filter(|entry| is_eligible(entry, include_tests))
        .collect();
    ranked_files.sort_by(|left, right| {
        right
            .size_lines
            .cmp(&left.size_lines)
            .then_with(|| compare_text(&left.path, &right.path))
    });
    let metrics_by_path = scan_largest(&ranked_files, root)?;
    let coverage = json!({
        "mode": "bounded",
        "eligibleFiles": ranked_files.len(),
        "parsedFiles": metrics_by_path.len(),
    });
    let dense_files: Vec<DenseFileRow> = ranked_files
        .iter()
        .map(|entry| dense_row(entry, metrics_by_path.get(&entry.path)))
        .collect();
    let scanned_files: Vec<FileMetrics> = metrics_by_path.into_values().collect();
    let python_functions = function_rows(&scanned_files, SourceLanguage::Python);
    let typescript_functions = function_rows(&scanned_files, SourceLanguage::TypeScript);
    let mut ranked_functions: Vec<&FunctionRow> = python_functions
        .iter()
        .chain(typescript_functions.iter())
        .collect();
    ranked_functions.sort_by(|left, right| compare_by_length(&rank_key(left), &rank_key(right)));
    let mut stats = Map::new();
    stats.insert("source".to_string(), json!("workingTree"));
    if !ranked_functions.is_empty() {
        let lines: Vec<f64> = ranked_functions
            .iter()
            .map(|row| row.lines as f64)
            .collect();
        stats.insert(
            "functions".to_string(),
            json!({ "lines": describe_numbers(&lines) }),
        );
    }
    let function_metrics: Vec<FunctionMetric> = ranked_functions
        .iter()
        .map(|row| FunctionMetric {
            name: &row.name,
            path: &row.file,
            line: row.line,
            lines: row.lines,
        })
        .collect();
    let entrypoint_like_files = ranked_files
        .iter()
        .filter(|entry| is_entrypoint_basename(&entry.path))
        .count();
    let mut payload = Map::new();
    payload.insert("stats".to_string(), Value::Object(stats));
    payload.insert("coverage".to_string(), coverage);
    payload.insert(
        "top".to_string(),
        json!({
            "functionMetrics": function_metrics,
            "functionsByMentions": [],
            "variablesByNameLength": [],
        }),
    );
    payload.insert(
        "relationships".to_string(),
        json!({
            "counts": {
                "python_import_edges": 0,
                "typescript_import_edges": 0,
                "entrypoint_like_files": entrypoint_like_files,
                "typescript_relative_imports": 0,
                "python_relative_imports": 0,
                "typescript_reexport_edges": 0,
                "python_inheritance_edges": 0,
            },
            "top_local_import_hubs": [],
            "top_inheritance_hubs": [],
        }),
    );
    payload.insert("files".to_string(), json!(dense_files));
    payload.insert(
        "lengths".to_string(),
        json!(function_lengths_by_language(&scanned_files)),
    );
    payload.insert("usage".to_string(), json!({ "bins": {} }));
    payload.insert(
        "functions".to_string(),
        json!({
            "byLength": { "python": python_functions, "typescript": typescript_functions },
            "byMentions": { "python": [], "typescript": [] },
        }),
    );
    payload.insert(
        "variables".to_string(),
        json!({
            "byMentions": { "python": [], "typescript": [] },
            "byNameLength": [],
        }),
    );
    Ok(payload)
}

fn is_eligible(entry: &InventoryEntry, include_tests: bool) -> bool {
    entry.file_category == FileCategory::Code
        && source_language(&entry.path).is_some()
        && is_signal_path(&entry.path, include_tests)
}

/// `total` counts lines here rather than declarations, as `total_label` records.
fn dense_row(entry: &InventoryEntry, metrics: Option<&FileMetrics>) -> DenseFileRow {
    let Some(metrics) = metrics else {
        return DenseFileRow {
            file: entry.path.clone(),
            total: entry.size_lines,
            lines: None,
            defines: None,
            imports_local: None,
            exports: None,
            reexports_local: None,
            extends: None,
            inherits: None,
            jsx_components: None,
            decorators: None,
            samples: None,
            total_label: Some(TotalLabel::Lines),
        };
    };
    DenseFileRow {
        total: entry.size_lines,
        total_label: Some(TotalLabel::Lines),
        lines: Some(entry.size_lines),
        ..DenseFileRow::from(&file_profile_row(metrics))
    }
}

/// Parses only the leading files, so callers pass them largest first.
fn scan_largest(files: &[&InventoryEntry], root: &str) -> Result<IndexMap<String, FileMetrics>> {
    let parsed = &files[..files.len().min(PARSE_LIMIT)];
    let paths: Vec<String> = parsed
        .iter()
        .map(|entry| join(&[root, &entry.path]))
        .collect();
    let scanned = scan_files(&paths, root)?;
    Ok(parsed
        .iter()
        .map(|entry| entry.path.clone())
        .zip(scanned)
        .collect())
}

fn function_rows(scanned_files: &[FileMetrics], language: SourceLanguage) -> Vec<FunctionRow> {
    // No mentions are counted on this path, so an empty count map leaves the ranking to length alone.
    let mut definitions = function_usage_rows(scanned_files, language, &Occurrences::new());
    definitions.sort_by(|left, right| compare_by_length(&left.into(), &right.into()));
    definitions
        .into_iter()
        .map(|row| FunctionRow {
            language,
            name: row.name,
            identifier: row.identifier,
            file: row.file,
            line: row.line,
            // Function rows always carry their span; only variable rows leave `lines` unset.
            lines: row.lines.unwrap_or(0),
        })
        .collect()
}
