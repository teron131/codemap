//! Builds graph nodes and edges from scan, import, and structure evidence.

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::basename;
use crate::text_utils::compare_text;

use super::super::extraction::{FileCategory, InventoryEntry};
use super::super::scanner::{ENTRYPOINT_BASENAMES, is_test_path};
use super::schema::{GraphEdge, GraphEdgeKind, GraphNode, GraphNodeKind};
use super::structure::{DefinitionSpan, StructureEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefinitionKind {
    Function,
    Class,
}

impl DefinitionKind {
    fn node_kind(self) -> GraphNodeKind {
        match self {
            Self::Function => GraphNodeKind::Function,
            Self::Class => GraphNodeKind::Class,
        }
    }
}

fn classify_tags(inventory_entry: &InventoryEntry) -> Vec<String> {
    let file_path = &inventory_entry.path;
    let mut tags: IndexSet<String> = IndexSet::from([
        inventory_entry.file_category.as_str().to_string(),
        inventory_entry.language.clone(),
    ]);
    let lower = file_path.to_lowercase();
    let name = basename(file_path, None);
    let name_lower = name.to_lowercase();
    if is_test_path(file_path) {
        tags.insert("test".to_string());
    }
    if name == "README.md" || name == "readme.md" {
        tags.insert("entry-documentation".to_string());
    }
    if name == "package.json"
        || name == "pyproject.toml"
        || name == "go.mod"
        || name == "Cargo.toml"
    {
        tags.insert("project-manifest".to_string());
    }
    if name == "Dockerfile" || name == "docker-compose.yml" || lower.contains(".github/workflows/")
    {
        tags.insert("infrastructure".to_string());
    }
    if ENTRYPOINT_BASENAMES.contains(name_lower.as_str()) {
        tags.insert("entry-candidate".to_string());
    }
    let mut tags: Vec<String> = tags
        .into_iter()
        .filter(|tag| !tag.is_empty() && tag != "unknown")
        .collect();
    tags.sort_by(|left, right| compare_text(left, right));
    tags
}

fn node_type_for_file(inventory_entry: &InventoryEntry) -> GraphNodeKind {
    let language = inventory_entry.language.as_str();
    let file_path = inventory_entry.path.to_lowercase();
    match inventory_entry.file_category {
        FileCategory::Docs => GraphNodeKind::Document,
        FileCategory::Config => GraphNodeKind::Config,
        FileCategory::Infra => {
            if file_path.contains(".github/workflows/") || file_path.contains("jenkinsfile") {
                GraphNodeKind::Pipeline
            } else if file_path.ends_with(".tf") || file_path.ends_with(".tfvars") {
                GraphNodeKind::Resource
            } else {
                GraphNodeKind::Service
            }
        }
        FileCategory::Data => {
            if language == "graphql" || language == "protobuf" || language == "prisma" {
                GraphNodeKind::Schema
            } else if language == "sql" {
                GraphNodeKind::Table
            } else {
                GraphNodeKind::File
            }
        }
        FileCategory::Code => GraphNodeKind::File,
    }
}

fn file_summary(
    inventory_entry: &InventoryEntry,
    structure: Option<&StructureEntry>,
    import_targets: &[String],
) -> String {
    let mut bits = vec![
        format!(
            "{} file in {}",
            inventory_entry.file_category.as_str(),
            inventory_entry.language
        ),
        format!("{} lines", inventory_entry.size_lines),
    ];
    let counts: Vec<String> = structure
        .map(|structure| {
            [
                (structure.functions.len(), "functions"),
                (structure.classes.len(), "classes"),
            ]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, label)| format!("{count} {label}"))
            .collect()
        })
        .unwrap_or_default();
    if !counts.is_empty() {
        bits.push(counts.join(", "));
    }
    if !import_targets.is_empty() {
        bits.push(format!("imports {} project files", import_targets.len()));
    }
    format!("{}: {}.", inventory_entry.path, bits.join("; "))
}

fn add_edge(
    edges: &mut Vec<GraphEdge>,
    seen: &mut IndexSet<String>,
    source: &str,
    target: &str,
    edge_type: GraphEdgeKind,
) {
    let key = format!("{source}\0{target}\0{}", edge_type.as_str());
    if !seen.insert(key) {
        return;
    }
    edges.push(GraphEdge {
        source: source.to_string(),
        target: target.to_string(),
        r#type: edge_type,
    });
}

pub fn file_node(
    inventory_entry: &InventoryEntry,
    file_structure: Option<&StructureEntry>,
    import_targets: &[String],
) -> GraphNode {
    let rel_path = inventory_entry.path.as_str();
    let node_type = node_type_for_file(inventory_entry);
    GraphNode {
        id: format!("{}:{rel_path}", node_type.as_str()),
        r#type: node_type,
        name: basename(rel_path, None),
        file_path: rel_path.to_string(),
        line_range: None,
        summary: file_summary(inventory_entry, file_structure, import_targets),
        tags: classify_tags(inventory_entry),
    }
}

fn definition_node_id(kind: DefinitionKind, rel_path: &str, name: &str) -> String {
    format!("{}:{rel_path}:{name}", kind.node_kind().as_str())
}

fn definition_node(kind: DefinitionKind, rel_path: &str, definition: &DefinitionSpan) -> GraphNode {
    let node_kind = kind.node_kind();
    GraphNode {
        id: definition_node_id(kind, rel_path, &definition.name),
        r#type: node_kind,
        name: definition.name.clone(),
        file_path: rel_path.to_string(),
        line_range: Some((definition.start_line, definition.end_line)),
        summary: match kind {
            DefinitionKind::Function => format!("{} in {rel_path}.", definition.name),
            DefinitionKind::Class => format!("{} class in {rel_path}.", definition.name),
        },
        tags: vec![node_kind.as_str().to_string()],
    }
}

/// Builds file, definition, import, containment, and same-file call relationships.
///
/// Every extracted function and class becomes a node so exact symbol inspection can resolve short private definitions as well as large public ones.
/// Structure entries name the emitted files, each of which must be in `files`; the complete inventory still resolves import targets outside that emitted set.
pub fn build_nodes_and_edges(
    files: &[InventoryEntry],
    structures: &[StructureEntry],
    import_map: &IndexMap<String, Vec<String>>,
) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    let files_by_path: IndexMap<&str, &InventoryEntry> = files
        .iter()
        .map(|inventory_entry| (inventory_entry.path.as_str(), inventory_entry))
        .collect();
    let mut nodes: Vec<GraphNode> = vec![];
    let mut edges: Vec<GraphEdge> = vec![];
    let mut seen_edges: IndexSet<String> = IndexSet::new();
    let mut function_node_ids: IndexSet<String> = IndexSet::new();

    let mut sorted_structures: Vec<&StructureEntry> = structures.iter().collect();
    sorted_structures.sort_by(|left, right| compare_text(&left.path, &right.path));
    for structure in sorted_structures {
        let rel_path = structure.path.as_str();
        let inventory_entry = files_by_path[rel_path];
        let import_targets: &[String] = import_map.get(rel_path).map_or(&[], Vec::as_slice);
        let node = file_node(inventory_entry, Some(structure), import_targets);
        let node_id = node.id.clone();
        nodes.push(node);
        for target in import_targets {
            if let Some(target_entry) = files_by_path.get(target.as_str()) {
                add_edge(
                    &mut edges,
                    &mut seen_edges,
                    &node_id,
                    &format!("{}:{target}", node_type_for_file(target_entry).as_str()),
                    GraphEdgeKind::Imports,
                );
            }
        }
        for (kind, definitions) in [
            (DefinitionKind::Function, &structure.functions),
            (DefinitionKind::Class, &structure.classes),
        ] {
            for definition in definitions {
                let child = definition_node(kind, rel_path, definition);
                if kind == DefinitionKind::Function {
                    function_node_ids.insert(child.id.clone());
                }
                let child_id = child.id.clone();
                nodes.push(child);
                add_edge(
                    &mut edges,
                    &mut seen_edges,
                    &node_id,
                    &child_id,
                    GraphEdgeKind::Contains,
                );
            }
        }
    }

    for structure in structures {
        for call in &structure.call_graph {
            let source =
                definition_node_id(DefinitionKind::Function, &structure.path, &call.caller);
            let target =
                definition_node_id(DefinitionKind::Function, &structure.path, &call.callee);
            if function_node_ids.contains(&source) && function_node_ids.contains(&target) {
                add_edge(
                    &mut edges,
                    &mut seen_edges,
                    &source,
                    &target,
                    GraphEdgeKind::Calls,
                );
            }
        }
    }
    (nodes, edges)
}
