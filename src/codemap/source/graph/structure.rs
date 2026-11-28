//! Projects the shared source scan into graph structure without reparsing definitions or call text.

use crate::path_utils::join;
use indexmap::IndexMap;

use super::super::extraction::InventoryEntry;
use super::super::scanner::{FileMetrics, SourceCall, scan_file};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionSpan {
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureEntry {
    pub path: String,
    pub functions: Vec<DefinitionSpan>,
    pub classes: Vec<DefinitionSpan>,
    pub call_graph: Vec<SourceCall>,
}

/// Builds file-local graph facts, scanning the file only when `metrics_by_path` lacks it.
pub fn structure_for_file(
    root: &str,
    entry: &InventoryEntry,
    metrics_by_path: &IndexMap<String, FileMetrics>,
) -> anyhow::Result<StructureEntry> {
    let scanned;
    let metrics = match metrics_by_path.get(&entry.path) {
        Some(metrics) => metrics,
        None => {
            scanned = scan_file(&join(&[root, &entry.path]), root)?;
            &scanned
        }
    };
    let definition = |name: &str, start_line: usize, span: usize| DefinitionSpan {
        name: name.to_string(),
        start_line,
        end_line: start_line + span - 1,
    };
    Ok(StructureEntry {
        path: entry.path.clone(),
        functions: metrics
            .function_spans
            .iter()
            .map(|span| definition(&span.name, span.start_line, span.span))
            .collect(),
        classes: metrics
            .class_spans
            .iter()
            .map(|span| definition(&span.name, span.start_line, span.span))
            .collect(),
        call_graph: metrics.call_sites.clone(),
    })
}
