//! `search` lanes: working-tree paths, definitions, exact text, and term coverage; Codebase Memory code, graph, and semantic search; and explicit ast-grep matching.

mod codebase_memory;
mod filters;
mod graph;
mod lanes;
mod ripgrep;
mod source;
mod structural;
mod structural_targets;
mod term_coverage;

pub use filters::{GlobFilter, GraphSearchFilters, TextFilter};
pub use lanes::{SearchLane, SearchRequest, print_search};
pub use structural::{SyntaxMatch, SyntaxSearch, call_matches, search_rule_matches};
pub use structural_targets::{resolve_project_path, resolve_target_paths};
