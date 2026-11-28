//! Builds working-tree graph and scanner evidence used by inspection profiles.

use indexmap::{IndexMap, IndexSet};

use crate::number_utils::slice_index;
use crate::path_utils::join;
use crate::signals::{FileProfileRow, FunctionLengthItem, file_profile_row, ranked_lengths};
use crate::source::extraction::{InventoryEntry, scan_import_map};
use crate::source::graph::{GraphEdgeKind, GraphNode, GraphPayload, build_working_tree_graph};
use crate::source::scanner::{FileMetrics, scan_files};
use crate::text_utils::unique_strings;

use super::targets::{emit_paths, path_target_files, symbol_file_paths};

#[derive(Debug)]
pub struct VariableDefinitionRow {
    pub name: String,
    pub identifier: String,
    pub file: String,
    pub line: usize,
    pub module_level: bool,
}

// The share of the inventory a path target may hold and still have the rest of the tree scanned for imports alone. That pass pays only while most of the tree stays out of the full scan, and a larger target's import neighbors usually cover the tree: raising this slows inspecting a top-level package by up to a fifth, and lowering it gives up a two- to fourfold gain on feature directories.
const NEIGHBORHOOD_SCAN_MAX_SHARE: f64 = 0.25;

/// Scanner rows for the files one inspection emits, ranked once and filtered per rendered file.
#[derive(Debug)]
pub struct InspectMetrics {
    pub function_lengths: Vec<FunctionLengthItem>,
    pub file_profiles: Vec<FileProfileRow>,
    pub variable_definitions: Vec<VariableDefinitionRow>,
}

/// The working-tree evidence one inspection renders from.
pub struct InspectGraph {
    pub graph: GraphPayload,
    pub metrics: InspectMetrics,
    /// Keyed by project-relative path; holds at least every file the graph emits.
    pub file_metrics_by_path: IndexMap<String, FileMetrics>,
}

/// Takes a normalized target; `backend_files` stand in for files the scanner cannot parse.
pub fn working_tree_inspect_graph(
    root: &str,
    target: &str,
    inventory: &[InventoryEntry],
    backend_files: &[FileMetrics],
) -> anyhow::Result<InspectGraph> {
    let path_files = path_target_files(root, target, inventory);
    // Only a path target that names files bounds what gets emitted before anything is scanned: a symbol may be defined in any file, and a target without files emits them all.
    let neighborhood_only = path_files.as_ref().is_some_and(|path_files| {
        !path_files.is_empty()
            && path_files.len() as f64 <= inventory.len() as f64 * NEIGHBORHOOD_SCAN_MAX_SHARE
    });
    let mut import_result = scan_import_map(
        root,
        inventory,
        if neighborhood_only {
            path_files.as_ref()
        } else {
            None
        },
    )?;
    for metrics in backend_files {
        import_result
            .file_metrics
            .insert(metrics.rel_path.clone(), metrics.clone());
    }
    let target_files = match path_files {
        Some(path_files) => path_files,
        None => symbol_file_paths(root, target, inventory, &mut import_result.file_metrics)?,
    };
    let neighborhood = emit_paths(&target_files, &import_result.import_map);
    if let Some(neighborhood) = &neighborhood {
        let unscanned: Vec<String> = neighborhood
            .iter()
            .filter(|rel_path| !import_result.file_metrics.contains_key(*rel_path))
            .cloned()
            .collect();
        let scanned = scan_files(
            &unscanned
                .iter()
                .map(|rel_path| join(&[root, rel_path]))
                .collect::<Vec<_>>(),
            root,
        )?;
        for (rel_path, metrics) in unscanned.into_iter().zip(scanned) {
            import_result.file_metrics.insert(rel_path, metrics);
        }
    }
    let structure_files: Vec<InventoryEntry> = match &neighborhood {
        None => inventory.to_vec(),
        Some(neighborhood) => inventory
            .iter()
            .filter(|item| neighborhood.contains(&item.path))
            .cloned()
            .collect(),
    };
    let graph = build_working_tree_graph(root, inventory, &import_result, neighborhood.as_ref())?;
    let mut file_metrics_by_path = import_result.file_metrics;
    let metrics = metrics_for_files(root, &structure_files, &mut file_metrics_by_path)?;
    Ok(InspectGraph {
        graph,
        metrics,
        file_metrics_by_path,
    })
}

/// Returns `(incoming, outgoing)` imports that cross the boundary of `file_paths`, each formatted `source -> target`.
pub fn import_boundary_rows(
    graph: &GraphPayload,
    file_paths: &IndexSet<String>,
    limit: i64,
) -> (Vec<String>, Vec<String>) {
    let mut outgoing = Vec::new();
    let mut incoming = Vec::new();
    let nodes_by_id: IndexMap<&str, &GraphNode> = graph
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    for edge in &graph.edges {
        if edge.r#type != GraphEdgeKind::Imports {
            continue;
        }
        let source_file = nodes_by_id
            .get(edge.source.as_str())
            .map_or("", |node| node.file_path.as_str());
        let target_file = nodes_by_id
            .get(edge.target.as_str())
            .map_or("", |node| node.file_path.as_str());
        if file_paths.contains(source_file)
            && !target_file.is_empty()
            && !file_paths.contains(target_file)
        {
            outgoing.push(format!("{source_file} -> {target_file}"));
        } else if file_paths.contains(target_file)
            && !source_file.is_empty()
            && !file_paths.contains(source_file)
        {
            incoming.push(format!("{source_file} -> {target_file}"));
        }
    }
    let mut incoming = unique_strings(&incoming);
    let mut outgoing = unique_strings(&outgoing);
    incoming.truncate(slice_index(incoming.len(), limit));
    outgoing.truncate(slice_index(outgoing.len(), limit));
    (incoming, outgoing)
}

/// Scans the files missing from `file_metrics_by_path` without adding them to it, and fills a zero `lines` count from the inventory entry, mutating a cached record in place.
pub fn metrics_for_files(
    root: &str,
    files: &[InventoryEntry],
    file_metrics_by_path: &mut IndexMap<String, FileMetrics>,
) -> anyhow::Result<InspectMetrics> {
    let unscanned: Vec<&InventoryEntry> = files
        .iter()
        .filter(|item| !file_metrics_by_path.contains_key(&item.path))
        .collect();
    let mut scanned_now: IndexMap<String, FileMetrics> = unscanned
        .iter()
        .map(|item| item.path.clone())
        .zip(scan_files(
            &unscanned
                .iter()
                .map(|item| join(&[root, &item.path]))
                .collect::<Vec<_>>(),
            root,
        )?)
        .collect();
    for item in files {
        let metrics = file_metrics_by_path
            .get_mut(&item.path)
            .or_else(|| scanned_now.get_mut(&item.path))
            .expect("every file was scanned");
        if metrics.lines == 0 {
            metrics.lines = item.size_lines;
        }
    }
    let scanned = files.iter().map(|item| {
        file_metrics_by_path
            .get(&item.path)
            .unwrap_or_else(|| &scanned_now[&item.path])
    });
    Ok(InspectMetrics {
        function_lengths: ranked_lengths(
            scanned.clone().flat_map(|metrics| &metrics.function_spans),
        ),
        file_profiles: scanned.clone().map(file_profile_row).collect(),
        variable_definitions: scanned
            .flat_map(|metrics| {
                metrics
                    .variable_definitions
                    .iter()
                    .map(|variable| VariableDefinitionRow {
                        name: variable.name.clone(),
                        identifier: variable.identifier.clone(),
                        file: metrics.rel_path.clone(),
                        line: variable.start_line,
                        module_level: variable.module_level,
                    })
            })
            .collect(),
    })
}
