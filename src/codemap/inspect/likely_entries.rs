//! Ranks up to eight likely navigation starts for inspect from import centrality and path conventions. Without a detailed graph, path conventions alone decide.

use indexmap::IndexMap;

use crate::path_utils::{basename, path_depth};
use crate::source::extraction::FileCategory;
use crate::source::graph::{GraphEdge, GraphEdgeKind, GraphNode};
use crate::source::scanner::is_generated_path;
use crate::text_utils::compare_text;

#[derive(Debug)]
pub struct LikelyEntry {
    pub file: String,
    pub role: LikelyEntryRole,
    pub description: String,
}

#[derive(Debug, Clone, Copy)]
pub struct LikelyEntryRole {
    pub label: &'static str,
    pub reason: &'static str,
}

pub fn build_likely_entries(nodes: &[GraphNode], edges: &[GraphEdge]) -> Vec<LikelyEntry> {
    let candidates = likely_entry_candidates(nodes);
    let import_edges: Vec<&GraphEdge> = edges
        .iter()
        .filter(|edge| edge.r#type == GraphEdgeKind::Imports)
        .collect();
    let fan_in = count_by(&import_edges, |edge| &edge.target);
    let fan_out = count_by(&import_edges, |edge| &edge.source);
    let mut scored: Vec<(&GraphNode, i64)> = candidates
        .into_iter()
        .map(|node| (node, likely_entry_score(node, &fan_in, &fan_out)))
        .collect();
    scored.sort_by(|(left, left_score), (right, right_score)| {
        right_score
            .cmp(left_score)
            .then_with(|| path_depth(&left.file_path).cmp(&path_depth(&right.file_path)))
            .then_with(|| compare_text(&left.file_path, &right.file_path))
    });
    let scored: Vec<&GraphNode> = scored.into_iter().map(|(node, _)| node).collect();
    select_likely_entries_with_surface_cap(&scored, 8)
        .into_iter()
        .map(|node| {
            likely_entry_row(
                node,
                likely_entry_description(node, &fan_in, &fan_out),
                count(&fan_in, &node.id) + count(&fan_out, &node.id),
            )
        })
        .collect()
}

pub fn build_path_ranked_likely_entries(nodes: &[GraphNode]) -> Vec<LikelyEntry> {
    let mut scored = likely_entry_candidates(nodes);
    scored.sort_by(|left, right| {
        path_role_rank(&left.file_path)
            .cmp(&path_role_rank(&right.file_path))
            .then_with(|| entry_candidate_rank(left).cmp(&entry_candidate_rank(right)))
            .then_with(|| path_depth(&left.file_path).cmp(&path_depth(&right.file_path)))
            .then_with(|| compare_text(&left.file_path, &right.file_path))
    });
    scored
        .into_iter()
        .take(8)
        .map(|node| {
            likely_entry_row(
                node,
                "Fallback entry candidate; detailed graph skipped.".to_string(),
                0,
            )
        })
        .collect()
}

/// Selects source-file candidates while preserving a fallback when filters empty out.
fn likely_entry_candidates(nodes: &[GraphNode]) -> Vec<&GraphNode> {
    let file_nodes: Vec<&GraphNode> = nodes
        .iter()
        .filter(|node| !node.file_path.is_empty() && !node.r#type.is_definition())
        .collect();
    let code_nodes: Vec<&GraphNode> = file_nodes
        .iter()
        .copied()
        .filter(|node| has_tag(node, FileCategory::Code.as_str()))
        .collect();
    let production_code_nodes: Vec<&GraphNode> = code_nodes
        .iter()
        .copied()
        .filter(|node| !has_tag(node, "test"))
        .collect();
    let base_candidates = if !production_code_nodes.is_empty() {
        production_code_nodes
    } else if !code_nodes.is_empty() {
        code_nodes
    } else {
        file_nodes
    };
    let generated_filtered_candidates: Vec<&GraphNode> = base_candidates
        .iter()
        .copied()
        .filter(|node| !is_generated_path(&node.file_path))
        .collect();
    if generated_filtered_candidates.is_empty() {
        base_candidates
    } else {
        generated_filtered_candidates
    }
}

fn likely_entry_row(
    node: &GraphNode,
    description: String,
    relationship_count: usize,
) -> LikelyEntry {
    LikelyEntry {
        file: node.file_path.clone(),
        role: likely_entry_role(node, relationship_count),
        description,
    }
}

fn likely_entry_description(
    node: &GraphNode,
    fan_in: &IndexMap<String, usize>,
    fan_out: &IndexMap<String, usize>,
) -> String {
    let incoming = count(fan_in, &node.id);
    let outgoing = count(fan_out, &node.id);
    if incoming == 0 && outgoing == 0 {
        return "Source file selected without import relationship edges.".to_string();
    }
    if incoming + outgoing <= 1 {
        return format!(
            "Low-relationship source file with {} and {}.",
            import_edge_count_text(incoming, "incoming"),
            import_edge_count_text(outgoing, "outgoing")
        );
    }
    format!("Source file with {incoming} incoming and {outgoing} outgoing import edges.")
}

fn import_edge_count_text(count: usize, direction: &str) -> String {
    format!(
        "{count} {direction} import {}",
        if count == 1 { "edge" } else { "edges" }
    )
}

/// Defers package surfaces beyond the first two, so barrels cannot crowd out implementation files.
fn select_likely_entries_with_surface_cap<'a>(
    nodes: &[&'a GraphNode],
    limit: usize,
) -> Vec<&'a GraphNode> {
    let mut selected = Vec::new();
    let mut deferred_package_surfaces = Vec::new();
    let mut package_surfaces = 0;
    for &node in nodes {
        if is_package_surface_path(&node.file_path) && package_surfaces >= 2 {
            deferred_package_surfaces.push(node);
            continue;
        }
        selected.push(node);
        if is_package_surface_path(&node.file_path) {
            package_surfaces += 1;
        }
        if selected.len() >= limit {
            return selected;
        }
    }
    for node in deferred_package_surfaces {
        selected.push(node);
        if selected.len() >= limit {
            break;
        }
    }
    selected
}

/// Scores normal graph entries for navigation usefulness, not only import volume.
fn likely_entry_score(
    node: &GraphNode,
    fan_in: &IndexMap<String, usize>,
    fan_out: &IndexMap<String, usize>,
) -> i64 {
    let incoming = count(fan_in, &node.id) as i64;
    let outgoing = count(fan_out, &node.id) as i64;
    let file_path = &node.file_path;
    let centrality = incoming + outgoing;
    let mut score = centrality.min(120);
    if has_tag(node, "entry-candidate") {
        score += if is_shallow_entrypoint(file_path) {
            80
        } else {
            12
        };
    }
    if is_package_surface_path(file_path) && !is_support_api_path(file_path) {
        score += 45 + centrality.min(30);
    }
    if is_implementation_surface_path(file_path) {
        score += 28;
    }
    score -= utility_surface_penalty(file_path);
    if is_deep_tool_entrypoint(file_path) {
        score -= 24;
    }
    if is_support_api_path(file_path) {
        score -= 80;
    }
    score
}

/// Checks whether an entry-candidate filename is near an actual package/app root.
fn is_shallow_entrypoint(file_path: &str) -> bool {
    let parts: Vec<&str> = file_path.split('/').collect();
    let name = lower_basename(file_path);
    if parts.len() <= 3 {
        return true;
    }
    if name == "__main__.py" {
        return parts.len() <= 5;
    }
    parts.contains(&"src") && parts.len() <= 5
}

fn is_package_surface_path(file_path: &str) -> bool {
    let name = lower_basename(file_path);
    name == "__init__.py" || name == "index.ts" || name == "index.js"
}

fn is_implementation_surface_path(file_path: &str) -> bool {
    let name = lower_basename(file_path);
    [
        "factory.py",
        "main.py",
        "run.py",
        "runner.py",
        "server.py",
        "cli.py",
    ]
    .contains(&name.as_str())
}

/// Penalizes broad support files that are often contracts rather than starts.
fn utility_surface_penalty(file_path: &str) -> i64 {
    let name = lower_basename(file_path);
    if [
        "types.py",
        "types.ts",
        "exceptions.py",
        "constants.py",
        "constants.ts",
        "base.py",
        "base.ts",
        "utils.py",
        "utils.ts",
    ]
    .contains(&name.as_str())
    {
        return 60;
    }
    if file_path.contains("/utils/") || file_path.contains("/load/import_map.") {
        return 120;
    }
    0
}

/// Checks for deep app files that are usually plugin/tool examples.
fn is_deep_tool_entrypoint(file_path: &str) -> bool {
    let name = lower_basename(file_path);
    name == "app.py" && file_path.split('/').count() > 4
}

/// Checks for internal API helper packages that should not dominate entry lists.
fn is_support_api_path(file_path: &str) -> bool {
    file_path.contains("/_api/")
}

fn likely_entry_role(node: &GraphNode, relationship_count: usize) -> LikelyEntryRole {
    let file_path = &node.file_path;
    if is_support_api_path(file_path) {
        return LikelyEntryRole {
            label: "support source",
            reason: "support path retained by relationship evidence",
        };
    }
    if is_package_surface_path(file_path) {
        return LikelyEntryRole {
            label: "package surface",
            reason: "public index or package initializer",
        };
    }
    if is_cli_entry_path(file_path) {
        return LikelyEntryRole {
            label: "cli entry",
            reason: "conventional CLI path or filename",
        };
    }
    if is_server_entry_path(file_path) {
        return LikelyEntryRole {
            label: "server entry",
            reason: "conventional server or gateway filename",
        };
    }
    if is_implementation_surface_path(file_path) {
        return LikelyEntryRole {
            label: "implementation surface",
            reason: "workflow-owning implementation filename",
        };
    }
    if has_tag(node, "entry-candidate") {
        return LikelyEntryRole {
            label: "entry file",
            reason: "conventional app, main, or index filename",
        };
    }
    if utility_surface_penalty(file_path) > 0 {
        return LikelyEntryRole {
            label: "support source",
            reason: "support path retained by relationship evidence",
        };
    }
    if relationship_count <= 1 {
        return LikelyEntryRole {
            label: "source file",
            reason: "selected by source/path evidence",
        };
    }
    LikelyEntryRole {
        label: "high-centrality source",
        reason: "selected by import relationship evidence",
    }
}

fn is_cli_entry_path(file_path: &str) -> bool {
    let name = lower_basename(file_path);
    ["cli.py", "cli.ts", "cli.js", "run-main.ts", "run-main.js"].contains(&name.as_str())
        || file_path.split('/').any(|part| part == "cli")
}

fn is_server_entry_path(file_path: &str) -> bool {
    let name = lower_basename(file_path);
    ["server.py", "server.ts", "server.js"].contains(&name.as_str())
        && file_path
            .split('/')
            .any(|part| ["server", "gateway"].contains(&part))
}

fn entry_candidate_rank(node: &GraphNode) -> u8 {
    if has_tag(node, "entry-candidate") {
        0
    } else {
        1
    }
}

/// Ranks likely application roots before broad plugin, extension, and test catalogs.
fn path_role_rank(file_path: &str) -> u8 {
    let parts: Vec<&str> = file_path.split('/').collect();
    let root = parts[0];
    if file_path == "src/index.ts" || file_path == "src/index.js" {
        return 0;
    }
    if root == "src" && parts.contains(&"cli") {
        return cli_path_rank(file_path);
    }
    if root == "src"
        && parts
            .iter()
            .any(|part| ["server", "gateway", "app"].contains(part))
    {
        return server_path_rank(file_path);
    }
    if ["app", "apps", "ui", "packages", "libs"].contains(&root) {
        return 3;
    }
    if root == "src" {
        return 4;
    }
    if ["bin", "cli", "server"].contains(&root) {
        return 5;
    }
    if ["extensions", "plugins", "examples", "test", "tests"].contains(&root) {
        return 7;
    }
    6
}

fn cli_path_rank(file_path: &str) -> u8 {
    let name = lower_basename(file_path);
    if [
        "cli.ts",
        "cli.js",
        "index.ts",
        "index.js",
        "main.ts",
        "main.js",
        "run-main.ts",
        "run-main.js",
    ]
    .contains(&name.as_str())
    {
        return 1;
    }
    4
}

fn server_path_rank(file_path: &str) -> u8 {
    let name = lower_basename(file_path);
    if [
        "app.ts",
        "app.js",
        "index.ts",
        "index.js",
        "main.ts",
        "main.js",
        "server.ts",
        "server.js",
    ]
    .contains(&name.as_str())
    {
        return 2;
    }
    4
}

fn count_by<'a, T>(items: &[T], key_for: impl Fn(&T) -> &'a String) -> IndexMap<String, usize> {
    let mut counts = IndexMap::new();
    for item in items {
        *counts.entry(key_for(item).clone()).or_insert(0) += 1;
    }
    counts
}

fn count(counts: &IndexMap<String, usize>, key: &str) -> usize {
    counts.get(key).copied().unwrap_or(0)
}

fn has_tag(node: &GraphNode, tag: &str) -> bool {
    node.tags.iter().any(|value| value == tag)
}

fn lower_basename(file_path: &str) -> String {
    basename(file_path, None).to_lowercase()
}
