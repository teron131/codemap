//! Working-tree fallback for `search --graph`, scoring local graph nodes under the backend lane's filters.

use std::collections::HashMap;

use indexmap::{IndexMap, IndexSet};

use super::filters::GraphSearchFilters;
use crate::number_utils::slice_index;
use crate::source::graph::{GraphEdge, GraphNode, GraphPayload, edge_relationship_label};
use crate::source::scanner::is_test_path;
use crate::text_utils::{compare_text, utf16_len};

struct GraphSearchIndex<'g> {
    edges_by_node: IndexMap<&'g str, Vec<&'g GraphEdge>>,
    nodes_by_id: HashMap<&'g str, &'g GraphNode>,
}

/// A whole-query substring outranks term matches, and terms count more in a node's own fields than in its first 20 edges.
fn graph_matches<'g>(
    graph: &'g GraphPayload,
    search_text: &str,
    limit: i64,
    filters: &GraphSearchFilters,
    include_tests: bool,
    index: &GraphSearchIndex<'g>,
) -> Vec<&'g GraphNode> {
    let lowered_search = search_text.to_lowercase();
    let cleaned_search: String = search_text
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    // The cleaned text holds only ASCII letters, digits, and spaces, so splitting at spaces equals splitting at whitespace runs.
    let terms: Vec<&str> = cleaned_search
        .split(' ')
        .filter(|term| term.len() > 1)
        .collect();
    let mut scored: Vec<(usize, &GraphNode)> = Vec::new();
    for node in &graph.nodes {
        let related: &[&GraphEdge] = index
            .edges_by_node
            .get(node.id.as_str())
            .map_or(&[], Vec::as_slice);
        if !graph_node_matches_filters(node, related, filters, include_tests) {
            continue;
        }
        let node_haystack = [
            node.id.as_str(),
            node.name.as_str(),
            node.file_path.as_str(),
            node.summary.as_str(),
            &node.tags.join(" "),
        ]
        .join(" ")
        .to_lowercase();
        let edge_haystack = related
            .iter()
            .take(20)
            .map(|edge| graph_edge_text(edge))
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let haystack = format!("{node_haystack} {edge_haystack}");
        if haystack.contains(&lowered_search) {
            scored.push((100 + utf16_len(&lowered_search), node));
            continue;
        }
        if !terms.is_empty() && terms.iter().all(|term| haystack.contains(term)) {
            let node_hits = terms
                .iter()
                .filter(|term| node_haystack.contains(*term))
                .count();
            let edge_hits = terms
                .iter()
                .filter(|term| edge_haystack.contains(*term))
                .count();
            scored.push((node_hits * 20 + edge_hits * 5, node));
        }
    }
    scored.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| compare_text(&left.1.file_path, &right.1.file_path))
            .then_with(|| compare_text(&left.1.id, &right.1.id))
    });
    let offset = filters.offset.unwrap_or(0).max(0);
    let start = (offset as usize).min(scored.len());
    let end = slice_index(scored.len(), offset.saturating_add(limit));
    if start >= end {
        return vec![];
    }
    scored[start..end].iter().map(|(_, node)| *node).collect()
}

/// Shows the ranked matches from `--offset`, a negative one read as 0, up to `offset + limit`, an end that counts back from the last match when negative.
pub fn graph_match_lines(
    graph: &GraphPayload,
    search_text: &str,
    limit: i64,
    filters: &GraphSearchFilters,
    include_tests: bool,
) -> Vec<String> {
    let mut lines = vec![String::new(), "Relationship matches:".to_string()];
    let index = build_graph_search_index(graph);
    let matches = graph_matches(graph, search_text, limit, filters, include_tests, &index);
    if matches.is_empty() {
        lines.push("  none".to_string());
        return lines;
    }
    for node in matches {
        let label = graph_node_label(node);
        lines.push(format!("  - {label}: {}", graph_node_summary(node, &label)));
        let hops = index
            .edges_by_node
            .get(node.id.as_str())
            .map_or(&[][..], Vec::as_slice);
        for edge in hops.iter().take(5) {
            lines.push(format!(
                "      {}",
                graph_edge_label(edge, node, &index.nodes_by_id)
            ));
        }
    }
    lines
}

fn graph_node_matches_filters(
    node: &GraphNode,
    related: &[&GraphEdge],
    filters: &GraphSearchFilters,
    include_tests: bool,
) -> bool {
    let degree = related.len() as i64;
    (include_tests || !is_test_path(&node.file_path))
        && graph_node_matches_label(node, filters.label.as_deref())
        && filters.matches_names(&node.name, &graph_node_qualified_name(node))
        && filters
            .file_pattern
            .as_ref()
            .is_none_or(|filter| filter.matches(&node.file_path))
        && filters.relationship.as_ref().is_none_or(|relationship| {
            related
                .iter()
                .any(|edge| edge.r#type.as_str() == relationship)
        })
        && filters.min_degree.is_none_or(|min| degree >= min)
        && filters.max_degree.is_none_or(|max| degree <= max)
        && (!filters.exclude_entry_points || !node.tags.iter().any(|tag| tag.starts_with("entry-")))
}

/// Checks Codebase Memory-style label names against local graph node types.
fn graph_node_matches_label(node: &GraphNode, label: Option<&str>) -> bool {
    let Some(label) = label else {
        return true;
    };
    label.to_lowercase() == node.r#type.as_str()
}

/// Local stand-in for backend qualified names, such as `src/app.ts:run`, so `--qn-pattern` still filters.
fn graph_node_qualified_name(node: &GraphNode) -> String {
    [node.file_path.as_str(), node.name.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(":")
}

fn graph_node_summary<'n>(node: &'n GraphNode, label: &str) -> &'n str {
    node.summary
        .strip_prefix(&format!("{label}: "))
        .unwrap_or(&node.summary)
}

fn graph_node_label(node: &GraphNode) -> String {
    let name = &node.name;
    let file_path = &node.file_path;
    if node.r#type.is_definition() && !name.is_empty() && !file_path.is_empty() {
        return format!("{name} in {file_path}");
    }
    [file_path, name, &node.id]
        .into_iter()
        .find(|value| !value.is_empty())
        .unwrap_or(&node.id)
        .clone()
}

fn graph_edge_label(
    edge: &GraphEdge,
    node: &GraphNode,
    nodes_by_id: &HashMap<&str, &GraphNode>,
) -> String {
    let node_id = node.id.as_str();
    let other_id = if edge.source == node_id {
        &edge.target
    } else {
        &edge.source
    };
    let other_label = nodes_by_id
        .get(other_id.as_str())
        .map_or_else(|| other_id.clone(), |other| graph_node_label(other));
    format!("{}: {other_label}", edge_relationship_label(edge, node_id))
}

fn build_graph_search_index(graph: &GraphPayload) -> GraphSearchIndex<'_> {
    let mut edges_by_node: IndexMap<&str, Vec<&GraphEdge>> = IndexMap::new();
    for edge in &graph.edges {
        for node_id in IndexSet::from([edge.source.as_str(), edge.target.as_str()]) {
            edges_by_node.entry(node_id).or_default().push(edge);
        }
    }
    GraphSearchIndex {
        edges_by_node,
        nodes_by_id: graph
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node))
            .collect(),
    }
}

fn graph_edge_text(edge: &GraphEdge) -> String {
    format!("{} {} {}", edge.source, edge.r#type.as_str(), edge.target)
}
