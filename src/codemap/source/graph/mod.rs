//! Working-tree graph construction, per-file structure, and the file-count limit above which commands skip detailed analysis; nothing analyzed is persisted.

mod builder;
mod schema;
mod structure;
mod working_tree;

pub use schema::{GraphEdge, GraphEdgeKind, GraphNode, GraphNodeKind, GraphPayload};
pub use structure::structure_for_file;
pub use working_tree::{
    DETAILED_ANALYSIS_FILE_LIMIT, build_working_tree_graph, edge_relationship_label,
    inventory_file_nodes, related_edges, working_tree_graph,
};
