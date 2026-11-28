//! `inspect` lanes: Codebase Memory for unambiguous symbols, the working tree for paths and fallback.

mod codebase_memory;
mod graph;
mod likely_entries;
mod profiles;
mod render;
mod targets;

pub use codebase_memory::{
    backend_file_definitions, codebase_memory_inspect, render_codebase_memory_inspection,
};
pub use render::render_working_tree_inspection;
pub use targets::inspect_path_target_kind;
