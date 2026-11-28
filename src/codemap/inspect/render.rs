//! Working-tree `inspect` profiles from the local graph, or path-only ones above the detailed-analysis limit.

use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::join;
use crate::regex_utils::JsRegex;
use crate::source::docstrings::{SymbolDocstringKind, docstring_for_symbol};
use crate::source::extraction::{
    backend_only_coverage_line, backend_only_languages, build_inventory,
};
use crate::source::graph::{
    DETAILED_ANALYSIS_FILE_LIMIT, GraphEdge, GraphEdgeKind, GraphNode, GraphNodeKind, GraphPayload,
    edge_relationship_label, inventory_file_nodes, related_edges,
};
use crate::source::scanner::FileMetrics;
use crate::text_utils::{js_trim, split_lines};

use super::graph::{InspectGraph, working_tree_inspect_graph};
use super::likely_entries::{LikelyEntry, build_likely_entries, build_path_ranked_likely_entries};
use super::profiles::{
    append_file_profile, append_likely_entry_context, append_list_section, append_symbol_profile,
    render_directory_profile, render_lightweight_directory_inspection,
    render_lightweight_file_inspection, render_variable_profile,
};
use super::targets::{
    InspectTargetKind, inspect_path_target_kind, node_label, normalize_target, target_nodes,
};

// A line opening with three or more backticks or tildes; group 1 captures the fence and group 2 the rest of the line, so `~~~python` gives `~~~` and `python`.
static FENCE_MARKER: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^(`{3,}|~{3,})(.*)$", ""));

/// `None` when the target matches nothing, leaving the no-match message to the command. `backend_files` carry Codebase Memory definitions for files the scanner cannot parse; above the detailed-analysis limit they are not used.
pub fn render_working_tree_inspection(
    root: &str,
    raw_target: &str,
    limit: i64,
    backend_files: &[FileMetrics],
) -> anyhow::Result<Option<String>> {
    let target = normalize_target(root, raw_target);
    let discovered = build_inventory(root, None)?;
    let discovered_paths: IndexSet<&str> =
        discovered.iter().map(|entry| entry.path.as_str()).collect();
    // A file Codebase Memory describes is inspectable even when discovery does not list its suffix.
    let extra_paths: Vec<String> = backend_files
        .iter()
        .filter(|file| !discovered_paths.contains(file.rel_path.as_str()))
        .map(|file| file.path.clone())
        .collect();
    let mut inventory = discovered;
    inventory.extend(build_inventory(root, Some(&extra_paths))?);
    let path_target_kind = inspect_path_target_kind(root, &target);
    if let Some(kind) = path_target_kind
        && inventory.len() > DETAILED_ANALYSIS_FILE_LIMIT
    {
        let inspection = match kind {
            InspectTargetKind::Directory => Some(render_lightweight_directory_inspection(
                &target, &inventory, limit,
            )),
            InspectTargetKind::File => render_lightweight_file_inspection(
                root,
                &target,
                &inventory,
                limit,
                &likely_entries_by_file(build_path_ranked_likely_entries(&inventory_file_nodes(
                    &inventory,
                ))),
            )?,
        };
        if inspection.is_some() {
            return Ok(inspection);
        }
    }
    let inspected = working_tree_inspect_graph(root, &target, &inventory, backend_files)?;
    let likely_entries = likely_entries_by_file(build_likely_entries(
        &inspected.graph.nodes,
        &inspected.graph.edges,
    ));
    let backend_only_paths: Vec<String> = backend_files
        .iter()
        .map(|file| file.rel_path.clone())
        .collect();
    render_inspection(
        root,
        &target,
        limit,
        &inspected,
        &likely_entries,
        &backend_only_paths,
    )
}

fn likely_entries_by_file(entries: Vec<LikelyEntry>) -> IndexMap<String, LikelyEntry> {
    entries
        .into_iter()
        .map(|entry| (entry.file.clone(), entry))
        .collect()
}

fn edge_endpoint(
    edge: &GraphEdge,
    node_id: &str,
    nodes_by_id: &IndexMap<&str, &GraphNode>,
) -> String {
    let other_id = if edge.source == node_id {
        &edge.target
    } else {
        &edge.source
    };
    let label = match nodes_by_id.get(other_id.as_str()) {
        Some(other) => node_label(other),
        None => other_id.clone(),
    };
    format!("{}: {label}", edge_relationship_label(edge, node_id))
}

fn append_related_sections(
    lines: &mut Vec<String>,
    graph: &GraphPayload,
    node: &GraphNode,
    nodes_by_id: &IndexMap<&str, &GraphNode>,
    limit: i64,
) {
    let mut import_edges = Vec::new();
    let mut contained_nodes: Vec<&GraphNode> = Vec::new();
    let mut call_edges = Vec::new();
    for edge in related_edges(graph, &node.id) {
        match edge.r#type {
            GraphEdgeKind::Imports => import_edges.push(edge),
            GraphEdgeKind::Contains => {
                if edge.source == node.id
                    && let Some(child) = nodes_by_id.get(edge.target.as_str())
                {
                    contained_nodes.push(child);
                }
            }
            GraphEdgeKind::Calls => call_edges.push(edge),
        }
    }
    let imports: Vec<String> = import_edges
        .iter()
        .map(|edge| edge_endpoint(edge, &node.id, nodes_by_id))
        .collect();
    append_list_section(lines, "Imports", &imports, limit);
    let labels = |keep: &dyn Fn(&GraphNode) -> bool| -> Vec<String> {
        contained_nodes
            .iter()
            .filter(|child| keep(child))
            .map(|child| node_label(child))
            .collect()
    };
    if node.r#type == GraphNodeKind::File {
        append_list_section(
            lines,
            "Classes In File",
            &labels(&|child| child.r#type == GraphNodeKind::Class),
            limit,
        );
        append_list_section(
            lines,
            "Contains",
            &labels(&|child| child.r#type != GraphNodeKind::Class),
            limit,
        );
    } else {
        append_list_section(lines, "Contains", &labels(&|_| true), limit);
    }
    let calls: Vec<String> = call_edges
        .iter()
        .map(|edge| edge_endpoint(edge, &node.id, nodes_by_id))
        .collect();
    append_list_section(lines, "Calls", &calls, limit);
}

fn render_inspection(
    root: &str,
    target: &str,
    limit: i64,
    InspectGraph {
        graph,
        metrics,
        file_metrics_by_path,
    }: &InspectGraph,
    likely_entries: &IndexMap<String, LikelyEntry>,
    backend_only_paths: &[String],
) -> anyhow::Result<Option<String>> {
    if let Some(directory_profile) = render_directory_profile(root, graph, metrics, target, limit) {
        return Ok(Some(directory_profile));
    }

    let candidates = target_nodes(&graph.nodes, target, file_metrics_by_path);
    let Some(node) = candidates.first() else {
        return Ok(render_variable_profile(target, metrics, limit));
    };
    let nodes_by_id: IndexMap<&str, &GraphNode> = graph
        .nodes
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect();
    let rel_path = &node.file_path;
    let mut lines = vec![
        format!("# {}", node_label(node)),
        String::new(),
        js_trim(&node.summary).to_string(),
    ];
    if backend_only_paths.contains(rel_path) {
        lines.push(backend_only_coverage_line(&backend_only_languages(
            std::slice::from_ref(rel_path),
        )));
    }

    append_likely_entry_context(&mut lines, likely_entries.get(rel_path));
    append_symbol_profile(&mut lines, node);
    append_docstring_section(&mut lines, root, node)?;
    append_related_sections(&mut lines, graph, node, &nodes_by_id, limit);
    if !rel_path.is_empty() {
        // The whole-file inventory would dominate function answers in large files; file inspection still shows it.
        append_file_profile(
            &mut lines,
            metrics,
            rel_path,
            limit,
            node.r#type != GraphNodeKind::Function,
        );
    }

    if node.r#type.is_definition() {
        let others: Vec<String> = candidates[1..].iter().map(node_label).collect();
        append_list_section(
            &mut lines,
            "Other Matches",
            &others,
            limit.saturating_sub(1),
        );
    }
    Ok(Some(js_trim(&lines.join("\n")).to_string()))
}

fn append_docstring_section(
    lines: &mut Vec<String>,
    root: &str,
    node: &GraphNode,
) -> anyhow::Result<()> {
    let Some(docstring) = docstring_for_node(root, node)? else {
        return Ok(());
    };
    lines.push(String::new());
    lines.push("## Docstring".to_string());
    lines.extend(compact_docstring_lines(&docstring));
    Ok(())
}

fn docstring_for_node(root: &str, node: &GraphNode) -> anyhow::Result<Option<String>> {
    let rel_path = &node.file_path;
    let kind = match node.r#type {
        GraphNodeKind::Class => SymbolDocstringKind::Class,
        GraphNodeKind::Function => SymbolDocstringKind::Function,
        GraphNodeKind::File
        | GraphNodeKind::Document
        | GraphNodeKind::Config
        | GraphNodeKind::Pipeline
        | GraphNodeKind::Resource
        | GraphNodeKind::Service
        | GraphNodeKind::Schema
        | GraphNodeKind::Table => return Ok(None),
    };
    if rel_path.is_empty() {
        return Ok(None);
    }
    docstring_for_symbol(
        &join(&[root, rel_path]),
        rel_path,
        kind,
        &node.name,
        node.line_range.map_or(0, |(start, _)| start),
    )
}

/// Keeps inspected docstrings compact and closes example fences before subsequent profile sections.
fn compact_docstring_lines(docstring: &str) -> Vec<String> {
    let lines: Vec<&str> = split_lines(docstring)
        .into_iter()
        .map(js_trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut shown: Vec<String> = lines.iter().take(8).map(|line| line.to_string()).collect();
    if lines.len() > shown.len() {
        shown.push("...".to_string());
    }
    let mut open_fence: Option<String> = None;
    for line in &shown {
        let Some(marker) = FENCE_MARKER.exec(line) else {
            continue;
        };
        let fence = marker.group(1).unwrap_or("");
        match &open_fence {
            None => open_fence = Some(fence.to_string()),
            Some(open) => {
                if fence.chars().next() == open.chars().next()
                    && fence.len() >= open.len()
                    && js_trim(marker.group(2).unwrap_or("")).is_empty()
                {
                    open_fence = None;
                }
            }
        }
    }
    if let Some(open) = open_fence {
        shown.push(open);
    }
    shown
}
