//! The Markdown sections every inspect profile is built from, and the profiles that center on no single graph node: directory and variable profiles, and the lightweight file and directory profiles above the detailed-analysis limit.

use indexmap::{IndexMap, IndexSet};

use crate::number_utils::slice_index;
use crate::path_utils::{is_directory, is_within_directory, join};
use crate::signals::{FileProfileRow, dense_file_counters};
use crate::source::extraction::InventoryEntry;
use crate::source::graph::{
    DETAILED_ANALYSIS_FILE_LIMIT, GraphNode, GraphNodeKind, GraphPayload, structure_for_file,
};
use crate::source::scanner::{FileMetrics, scan_file};
use crate::text_utils::{compare_text, js_trim, unique_strings};

use super::graph::{InspectMetrics, import_boundary_rows, metrics_for_files};
use super::likely_entries::LikelyEntry;

/// Takes a normalized file target; `None` when the inventory does not hold it.
pub fn render_lightweight_file_inspection(
    root: &str,
    rel_target: &str,
    files: &[InventoryEntry],
    limit: i64,
    likely_entries: &IndexMap<String, LikelyEntry>,
) -> anyhow::Result<Option<String>> {
    let Some(inventory_entry) = files.iter().find(|entry| entry.path == rel_target) else {
        return Ok(None);
    };
    let file_path = join(&[root, rel_target]);
    let metrics = scan_file(&file_path, root)?;
    let mut metrics_by_path = IndexMap::from([(rel_target.to_string(), metrics.clone())]);
    let structure = structure_for_file(root, inventory_entry, &metrics_by_path)?;
    let function_count = structure.functions.len();
    let class_count = structure.classes.len();
    let mut lines = vec![
        format!("# {rel_target}"),
        String::new(),
        format!(
            "{rel_target}: {} file in {}; {} lines; {function_count} functions, {class_count} classes.",
            inventory_entry.file_category.as_str(),
            inventory_entry.language,
            inventory_entry.size_lines
        ),
        format!(
            "Fallback: detailed graph skipped above {DETAILED_ANALYSIS_FILE_LIMIT} files; incoming imports not computed."
        ),
    ];
    append_likely_entry_context(&mut lines, likely_entries.get(rel_target));
    append_list_section(
        &mut lines,
        "Imports From File",
        &file_import_specs(&metrics),
        limit,
    );
    let contains: Vec<String> = structure
        .functions
        .iter()
        .map(|item| format!("{} in {rel_target}:{}", item.name, item.start_line))
        .chain(
            structure
                .classes
                .iter()
                .map(|item| format!("{} class in {rel_target}:{}", item.name, item.start_line)),
        )
        .collect();
    append_list_section(&mut lines, "Contains", &contains, limit);
    let file_metrics = metrics_for_files(
        root,
        std::slice::from_ref(inventory_entry),
        &mut metrics_by_path,
    )?;
    append_file_profile(&mut lines, &file_metrics, rel_target, limit, true);
    Ok(Some(js_trim(&lines.join("\n")).to_string()))
}

/// Takes a normalized directory target.
pub fn render_lightweight_directory_inspection(
    rel_target: &str,
    files: &[InventoryEntry],
    limit: i64,
) -> String {
    let mut rows: Vec<&InventoryEntry> = files
        .iter()
        .filter(|entry| is_within_directory(&entry.path, rel_target))
        .collect();
    let mut lines = vec![
        format!("# {}/", display_directory(rel_target)),
        String::new(),
        format!("Directory profile: {} scanned files.", rows.len()),
        format!("Fallback: detailed graph skipped above {DETAILED_ANALYSIS_FILE_LIMIT} files."),
    ];
    rows.sort_by(|left, right| {
        right
            .size_lines
            .cmp(&left.size_lines)
            .then_with(|| compare_text(&left.path, &right.path))
    });
    let largest: Vec<String> = rows
        .iter()
        .map(|item| {
            format!(
                "{}: {} lines, {}, {}",
                item.path,
                item.size_lines,
                item.language,
                item.file_category.as_str()
            )
        })
        .collect();
    append_list_section(&mut lines, "Largest Files", &largest, limit);
    js_trim(&lines.join("\n")).to_string()
}

/// Omits the section entirely when `rows` is empty and marks rows beyond `limit` with `- ...`.
pub fn append_list_section(lines: &mut Vec<String>, title: &str, rows: &[String], limit: i64) {
    if rows.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push(format!("## {title}"));
    for row in &rows[..slice_index(rows.len(), limit)] {
        lines.push(format!("- {row}"));
    }
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) > limit {
        lines.push("- ...".to_string());
    }
}

pub fn append_likely_entry_context(lines: &mut Vec<String>, entry: Option<&LikelyEntry>) {
    let Some(entry) = entry else {
        return;
    };
    lines.push(String::new());
    lines.push("## Navigation Context".to_string());
    lines.push(format!("- role: {}", entry.role.label));
    lines.push(format!("- why: {}", entry.role.reason));
    lines.push(format!("- evidence: {}", entry.description));
}

pub fn append_file_profile(
    lines: &mut Vec<String>,
    metrics: &InspectMetrics,
    rel_path: &str,
    limit: i64,
    include_functions: bool,
) {
    if include_functions {
        let identifier_prefix = format!("{rel_path}::");
        let rows: Vec<String> = metrics
            .function_lengths
            .iter()
            .filter(|item| item.identifier.starts_with(&identifier_prefix))
            .map(|item| format!("{}: {} lines", item.identifier, item.count))
            .collect();
        append_list_section(lines, "Functions In File", &rows, limit);
    }
    append_file_profile_row(
        lines,
        metrics
            .file_profiles
            .iter()
            .find(|item| item.file == rel_path),
    );
}

fn append_file_profile_row(lines: &mut Vec<String>, profile: Option<&FileProfileRow>) {
    let Some(profile) = profile else {
        return;
    };
    let samples = profile.samples.join(", ");
    lines.push(String::new());
    lines.push("## File Profile".to_string());
    lines.push(format!("- {}", dense_file_counters(&profile.into())));
    if !samples.is_empty() {
        lines.push(format!("- samples: {samples}"));
    }
}

pub fn append_symbol_profile(lines: &mut Vec<String>, node: &GraphNode) {
    let heading = match node.r#type {
        GraphNodeKind::Function => "Function",
        GraphNodeKind::Class => "Class",
        GraphNodeKind::File
        | GraphNodeKind::Document
        | GraphNodeKind::Config
        | GraphNodeKind::Pipeline
        | GraphNodeKind::Resource
        | GraphNodeKind::Service
        | GraphNodeKind::Schema
        | GraphNodeKind::Table => return,
    };
    let mut parts = vec![format!("file: {}", node.file_path)];
    if let Some((start, end)) = node.line_range {
        parts.push(format!("lines: {start}-{end}"));
    }
    lines.push(String::new());
    lines.push(format!("## {heading} Profile"));
    lines.push(format!("- {}", parts.join(", ")));
}

pub fn render_variable_profile(
    target: &str,
    metrics: &InspectMetrics,
    limit: i64,
) -> Option<String> {
    let target_suffix = format!("::{target}");
    let rows: Vec<_> = metrics
        .variable_definitions
        .iter()
        .filter(|item| item.name == target || item.identifier.ends_with(&target_suffix))
        .collect();
    if rows.is_empty() {
        return None;
    }
    let mut lines = vec![
        format!("# {target}"),
        String::new(),
        "Variable profile.".to_string(),
    ];
    let definitions: Vec<String> = rows
        .iter()
        .map(|item| {
            format!(
                "{}: line {}, {}",
                item.identifier,
                item.line,
                if item.module_level { "module" } else { "local" }
            )
        })
        .collect();
    append_list_section(&mut lines, "Definitions", &definitions, limit);
    let row_files: IndexSet<&str> = rows.iter().map(|item| item.file.as_str()).collect();
    append_file_profile_row(
        &mut lines,
        metrics
            .file_profiles
            .iter()
            .find(|row| row_files.contains(row.file.as_str())),
    );
    Some(js_trim(&lines.join("\n")).to_string())
}

/// Takes a normalized target; `None` when it is not a directory, so the caller can try symbol profiles.
pub fn render_directory_profile(
    root: &str,
    graph: &GraphPayload,
    metrics: &InspectMetrics,
    target: &str,
    limit: i64,
) -> Option<String> {
    if !is_directory(&join(&[root, target])) {
        return None;
    }
    let mut rows: Vec<&FileProfileRow> = metrics
        .file_profiles
        .iter()
        .filter(|item| is_within_directory(&item.file, target))
        .collect();
    let total_defines: usize = rows.iter().map(|item| item.defines).sum();
    let total_imports: usize = rows.iter().map(|item| item.imports_local).sum();
    let mut lines = vec![
        format!("# {}/", display_directory(target)),
        String::new(),
        format!(
            "Directory profile: {} scanned files; defines {total_defines}; local imports {total_imports}.",
            rows.len()
        ),
    ];
    let mut dense = rows.clone();
    dense.sort_by(|left, right| {
        right
            .total
            .cmp(&left.total)
            .then_with(|| compare_text(&left.file, &right.file))
    });
    let dense_rows: Vec<String> = dense
        .iter()
        .map(|item| format!("{}: {}", item.file, dense_file_counters(&(*item).into())))
        .collect();
    append_list_section(&mut lines, "Dense Files", &dense_rows, limit);
    let file_set: IndexSet<String> = rows.iter().map(|item| item.file.clone()).collect();
    let (incoming, outgoing) = import_boundary_rows(graph, &file_set, limit);
    append_list_section(&mut lines, "Incoming Imports", &incoming, limit);
    append_list_section(&mut lines, "Outgoing Imports", &outgoing, limit);
    rows.sort_by(|left, right| compare_text(&left.file, &right.file));
    let files: Vec<String> = rows.iter().map(|item| item.file.clone()).collect();
    append_list_section(&mut lines, "Files", &files, limit);
    Some(js_trim(&lines.join("\n")).to_string())
}

/// The root directory, normalized to `""`, prints as `.`.
fn display_directory(target: &str) -> &str {
    if target.is_empty() { "." } else { target }
}

/// Unresolved import specifiers, since the lightweight profile skips import resolution.
fn file_import_specs(metrics: &FileMetrics) -> Vec<String> {
    let specs: Vec<String> = metrics
        .python_import_targets
        .iter()
        .cloned()
        .chain(
            metrics
                .typescript_imports
                .iter()
                .map(|item| item.target.clone()),
        )
        .chain(
            metrics
                .typescript_reexports
                .iter()
                .map(|reexport| format!("re-export {}", reexport.target)),
        )
        .collect();
    unique_strings(&specs)
}
