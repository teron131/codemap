//! The working-tree source layer every capability reads: file discovery and per-file scanning, documentation reports, import extraction, and the working-tree graph.

pub mod docstrings;
pub mod extraction;
pub mod graph;
pub mod scanner;
