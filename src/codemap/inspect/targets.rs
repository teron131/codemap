//! Resolves an inspect target to the files it names or defines, widened by one import hop each way for graph emission.

use std::fs;
use std::path::Path;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::{
    expand_user, is_directory, is_outside_root, is_within_directory, join, relative, resolve,
};
use crate::source::extraction::InventoryEntry;
use crate::source::graph::GraphNode;
use crate::source::scanner::{FileMetrics, QualifiedName, is_member_of, qualified_name, scan_file};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectTargetKind {
    Directory,
    File,
}

pub fn inspect_path_target_kind(root: &str, target: &str) -> Option<InspectTargetKind> {
    let target_path = resolve(&[root, target]);
    let stats = fs::metadata(target_path).ok()?;
    if stats.is_dir() {
        return Some(InspectTargetKind::Directory);
    }
    stats.is_file().then_some(InspectTargetKind::File)
}

/// Rewrites a target naming an existing path inside `root` as its project-relative path, so `./src/a.ts`, `src/a.ts`, and the absolute path inspect the same file and `root` itself becomes `""`; symbol names and outside paths pass through.
pub fn normalize_target(root: &str, target: &str) -> String {
    let resolved = resolve(&[root, &expand_user(target)]);
    if !Path::new(&resolved).exists() {
        return target.to_string();
    }
    let relative = relative(root, &resolved);
    if is_outside_root(&relative) {
        return target.to_string();
    }
    relative
}

/// The inventoried files a path target names, none for a directory that holds none; `None` when the target is neither a directory nor an inventoried file, which leaves it to be read as a symbol.
pub fn path_target_files(
    root: &str,
    target: &str,
    files: &[InventoryEntry],
) -> Option<IndexSet<String>> {
    let files_by_path: IndexSet<String> = files.iter().map(|entry| entry.path.clone()).collect();
    if is_directory(&join(&[root, target])) {
        return Some(directory_file_paths(target, &files_by_path));
    }
    files_by_path
        .contains(target)
        .then(|| IndexSet::from([target.to_string()]))
}

fn directory_file_paths(target: &str, files_by_path: &IndexSet<String>) -> IndexSet<String> {
    files_by_path
        .iter()
        .filter(|file_path| is_within_directory(file_path, target))
        .cloned()
        .collect()
}

/// The files defining a symbol target. Caches every metrics record it scans into `file_metrics_by_path` (mutated) for the rest of the inspection.
pub fn symbol_file_paths(
    root: &str,
    target: &str,
    files: &[InventoryEntry],
    file_metrics_by_path: &mut IndexMap<String, FileMetrics>,
) -> anyhow::Result<IndexSet<String>> {
    let mut paths = IndexSet::new();
    let qualified = qualified_name(target);
    for inventory_entry in files {
        let rel_path = &inventory_entry.path;
        if !file_metrics_by_path.contains_key(rel_path) {
            let metrics = scan_file(&join(&[root, rel_path]), root)?;
            file_metrics_by_path.insert(rel_path.clone(), metrics);
        }
        let metrics = &file_metrics_by_path[rel_path];
        if metrics.function_names.iter().any(|name| name == target)
            || metrics.class_spans.iter().any(|span| span.name == target)
            || metrics.variable_names.iter().any(|name| name == target)
            || metrics.exported_names.iter().any(|name| name == target)
            || qualified
                .as_ref()
                .is_some_and(|qualified| defines_member(metrics, qualified))
        {
            paths.insert(rel_path.clone());
        }
    }
    Ok(paths)
}

fn defines_member(metrics: &FileMetrics, QualifiedName { owner, member }: &QualifiedName) -> bool {
    metrics
        .function_spans
        .iter()
        .map(|span| (&span.name, span.start_line))
        .chain(
            metrics
                .class_spans
                .iter()
                .map(|span| (&span.name, span.start_line)),
        )
        .any(|(name, start_line)| name == member && is_member_of(metrics, owner, start_line))
}

/// The target's files widened by one import hop each way; `None` when the target has no files.
pub fn emit_paths(
    target_files: &IndexSet<String>,
    import_map: &IndexMap<String, Vec<String>>,
) -> Option<IndexSet<String>> {
    if target_files.is_empty() {
        return None;
    }
    let mut paths = target_files.clone();
    for source_path in target_files {
        for target_path in import_map.get(source_path).into_iter().flatten() {
            paths.insert(target_path.clone());
        }
    }
    for (source_path, targets) in import_map {
        if targets
            .iter()
            .any(|target_path| target_files.contains(target_path))
        {
            paths.insert(source_path.clone());
        }
    }
    Some(paths)
}

/// A qualified name such as `Model.save` selects only the definitions of `save` that belong to `Model`, when any exist; otherwise case-insensitive exact matches on id, path, or name come before substring matches.
pub fn target_nodes(
    graph_nodes: &[GraphNode],
    target: &str,
    file_metrics_by_path: &IndexMap<String, FileMetrics>,
) -> Vec<GraphNode> {
    if let Some(qualified) = qualified_name(target) {
        let members: Vec<GraphNode> = graph_nodes
            .iter()
            .filter(|node| {
                node.name == qualified.member
                    && node.line_range.is_some_and(|(start, _)| {
                        file_metrics_by_path
                            .get(&node.file_path)
                            .is_some_and(|metrics| is_member_of(metrics, &qualified.owner, start))
                    })
            })
            .cloned()
            .collect();
        if !members.is_empty() {
            return members;
        }
    }
    let lowered = target.to_lowercase();
    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for node in graph_nodes {
        let values = [&node.id, &node.file_path, &node.name];
        if values.iter().any(|value| value.to_lowercase() == lowered) {
            exact.push(node.clone());
        } else if values
            .iter()
            .any(|value| value.to_lowercase().contains(&lowered))
        {
            partial.push(node.clone());
        }
    }
    exact.extend(partial);
    exact
}

pub fn node_label(node: &GraphNode) -> String {
    if node.r#type.is_definition() {
        let suffix = node
            .line_range
            .map_or(String::new(), |(start, _)| format!(":{start}"));
        return format!("{} in {}{}", node.name, node.file_path, suffix);
    }
    if node.file_path.is_empty() {
        node.id.clone()
    } else {
        node.file_path.clone()
    }
}
