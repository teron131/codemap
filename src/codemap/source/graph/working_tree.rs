//! Assembles the working-tree graph from an inventory and its import scan, either built here for the whole tree or supplied by a caller that already holds them, and answers the edge questions inspection and graph search share.

use indexmap::IndexSet;

use super::super::extraction::{ImportScan, InventoryEntry, build_inventory, scan_import_map};
use super::builder::{build_nodes_and_edges, file_node};
use super::schema::{GraphEdge, GraphEdgeKind, GraphNode, GraphPayload};
use super::structure::{StructureEntry, structure_for_file};

/// File count above which commands skip the detailed working-tree graph and answer from the inventory alone.
pub const DETAILED_ANALYSIS_FILE_LIMIT: usize = 5_000;

pub fn related_edges<'a>(
    graph: &'a GraphPayload,
    node_id: &'a str,
) -> impl Iterator<Item = &'a GraphEdge> {
    graph
        .edges
        .iter()
        .filter(move |edge| edge.source == node_id || edge.target == node_id)
}

/// Labels an edge from `node_id`'s side, so an `imports` edge reads `imported by` from its target.
pub fn edge_relationship_label(edge: &GraphEdge, node_id: &str) -> &'static str {
    let (out_label, in_label) = match edge.r#type {
        GraphEdgeKind::Imports => ("imports", "imported by"),
        GraphEdgeKind::Calls => ("calls", "called by"),
        GraphEdgeKind::Contains => ("contains", "in"),
    };
    if edge.source == node_id {
        out_label
    } else {
        in_label
    }
}

/// Scans and resolves imports for the whole tree; callers already holding an inventory use `build_working_tree_graph`.
pub fn working_tree_graph(root: &str) -> anyhow::Result<GraphPayload> {
    let inventory = build_inventory(root, None)?;
    let import_result = scan_import_map(root, &inventory, None)?;
    build_working_tree_graph(root, &inventory, &import_result, None)
}

/// Projects inventory rows to file nodes for path-ranked entry evidence when detailed graphing is skipped.
pub fn inventory_file_nodes(inventory: &[InventoryEntry]) -> Vec<GraphNode> {
    inventory
        .iter()
        .map(|entry| file_node(entry, None, &[]))
        .collect()
}

/// `emit_paths` limits which files get nodes, while import edges still point into the whole `inventory`.
pub fn build_working_tree_graph(
    root: &str,
    inventory: &[InventoryEntry],
    import_result: &ImportScan,
    emit_paths: Option<&IndexSet<String>>,
) -> anyhow::Result<GraphPayload> {
    let files = inventory
        .iter()
        .filter(|item| emit_paths.is_none_or(|emit_paths| emit_paths.contains(&item.path)));
    let structures = files
        .map(|entry| structure_for_file(root, entry, &import_result.file_metrics))
        .collect::<anyhow::Result<Vec<StructureEntry>>>()?;
    let (nodes, edges) = build_nodes_and_edges(inventory, &structures, &import_result.import_map);
    Ok(GraphPayload { nodes, edges })
}
