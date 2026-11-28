//! File discovery, path policy, and per-file syntax scanning shared by every capability.

mod constants;
mod discovery;
mod membership;
mod metrics;
mod path_policy;
mod python;
mod scan_file;
mod typescript;

pub use constants::{
    ENTRYPOINT_BASENAMES, IGNORED_DIR_NAMES, ROOT_IGNORED_DIR_NAMES, SourceLanguage,
    TYPESCRIPT_LANGUAGE_BY_SUFFIX, UNPARSED_SOURCE_SUFFIXES, source_language,
};
pub use discovery::{discover_files, relative_path};
pub use membership::{QualifiedName, is_member_of, qualified_name};
pub use metrics::{
    ClassSpan, FileImports, FileMetrics, FunctionSpan, PythonImport, SourceCall,
    TypeScriptImportKind, create_file_metrics, definition_identifier, source_line_count,
};
pub use path_policy::{
    is_entrypoint_basename, is_generated_path, is_ignored_path, is_supported_source_path,
    is_test_path,
};
pub use scan_file::{scan_file, scan_files, scan_imports};
