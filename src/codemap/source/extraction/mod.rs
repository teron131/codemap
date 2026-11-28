//! Operation-local extraction: a mixed-file inventory, each file's imports resolved to inventoried files, and scanner-shaped records built from Codebase Memory definitions for the languages the scanner cannot parse.

mod backend_metrics;
mod import_map;
mod import_resolver;
mod inventory;
mod python_imports;
mod typescript_imports;

pub use backend_metrics::{
    BACKEND_DEFINITION_COLUMNS, backend_definitions_query, backend_file_metrics,
};
pub use import_map::{ImportScan, scan_import_map};
pub use import_resolver::ImportResolver;
pub use inventory::{
    CONFIG_BASENAMES, FileCategory, InventoryEntry, LANGUAGE_BY_SUFFIX, backend_only_coverage_line,
    backend_only_languages, build_inventory, category_for_path, language_for_path,
};
