//! Working-tree graph shapes shared by graph search fallback and inspection.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// `type:path` for a file node and `type:path:name` for a definition, where `type` is the node kind's `as_str` text.
    pub id: String,
    pub r#type: GraphNodeKind,
    pub name: String,
    pub file_path: String,
    /// First and last line of a function or class; absent on file nodes.
    pub line_range: Option<(usize, usize)>,
    pub summary: String,
    pub tags: Vec<String>,
}

/// Every kind but `Function` and `Class` is a file node, named for what the file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphNodeKind {
    File,
    Document,
    Config,
    Pipeline,
    Resource,
    Service,
    Schema,
    Table,
    Function,
    Class,
}

impl GraphNodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Document => "document",
            Self::Config => "config",
            Self::Pipeline => "pipeline",
            Self::Resource => "resource",
            Self::Service => "service",
            Self::Schema => "schema",
            Self::Table => "table",
            Self::Function => "function",
            Self::Class => "class",
        }
    }

    pub fn is_definition(self) -> bool {
        match self {
            Self::Function | Self::Class => true,
            Self::File
            | Self::Document
            | Self::Config
            | Self::Pipeline
            | Self::Resource
            | Self::Service
            | Self::Schema
            | Self::Table => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub r#type: GraphEdgeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphEdgeKind {
    Imports,
    Contains,
    Calls,
}

impl GraphEdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Imports => "imports",
            Self::Contains => "contains",
            Self::Calls => "calls",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphPayload {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}
