//! Each scan worker reads one file and derives its language metrics from the same source snapshot as its syntax matches.

use std::fs;
use std::sync::LazyLock;

use anyhow::Result;

use crate::ast_grep::{AstGrepRuleError, SyntaxRules, map_files};
use crate::path_utils::extname;

use super::constants::{SourceLanguage, source_language};
use super::discovery::relative_path;
use super::metrics::{FileImports, FileMetrics, create_file_metrics};
use super::python::{PYTHON_IMPORT_RULES, PYTHON_SCAN_RULES, python_file_metrics};
use super::typescript::{
    MAX_FULL_SCAN_BYTES, TYPESCRIPT_IMPORT_RULES, TYPESCRIPT_SCAN_RULES, TYPESCRIPT_SURFACE_RULES,
    typescript_file_metrics,
};

type CompiledRules = Result<SyntaxRules, AstGrepRuleError>;

static FULL: LazyLock<CompiledRules> = LazyLock::new(|| {
    SyntaxRules::compile(
        &[
            PYTHON_SCAN_RULES.as_slice(),
            TYPESCRIPT_SCAN_RULES.as_slice(),
        ]
        .concat(),
    )
});
static IMPORTS: LazyLock<CompiledRules> = LazyLock::new(|| {
    SyntaxRules::compile(
        &[
            PYTHON_IMPORT_RULES.as_slice(),
            TYPESCRIPT_IMPORT_RULES.as_slice(),
        ]
        .concat(),
    )
});
static SURFACE: LazyLock<CompiledRules> =
    LazyLock::new(|| SyntaxRules::compile(&TYPESCRIPT_SURFACE_RULES));

/// One record per path, in order. Unsupported suffixes and unreadable files return empty metrics rather than failing, so callers can walk a mixed tree without pre-filtering by language. A TypeScript-family file above `MAX_FULL_SCAN_BYTES` records only its top-level imports and exports.
pub fn scan_files(file_paths: &[String], display_root: &str) -> Result<Vec<FileMetrics>> {
    scan(file_paths, display_root, &FULL)
}

/// `scan_files` for a caller that reads only imports: the same import facts per path, from the few rules that match them, so a whole tree costs a fraction of its full scan.
pub fn scan_imports(file_paths: &[String], display_root: &str) -> Result<Vec<FileImports>> {
    scan(file_paths, display_root, &IMPORTS)
}

pub fn scan_file(file_path: &str, display_root: &str) -> Result<FileMetrics> {
    let mut records = scan_files(&[file_path.to_string()], display_root)?;
    Ok(records.remove(0))
}

fn scan(
    file_paths: &[String],
    display_root: &str,
    rules: &LazyLock<CompiledRules>,
) -> Result<Vec<FileMetrics>> {
    map_files(file_paths, |file| {
        let relative = relative_path(file, display_root);
        let empty = || create_file_metrics(file, &relative, &extname(file));
        let Some(language) = source_language(file) else {
            return Ok(empty());
        };
        let Ok(bytes) = fs::read(file) else {
            return Ok(empty());
        };
        let rules = if language == SourceLanguage::TypeScript && bytes.len() > MAX_FULL_SCAN_BYTES {
            &SURFACE
        } else {
            rules
        };
        // Invalid UTF-8 still contributes its lossy line counts.
        let (source, matches) = rules
            .as_ref()
            .map_err(Clone::clone)?
            .linked_matches(file, &bytes);
        Ok(match language {
            SourceLanguage::Python => python_file_metrics(file, &relative, &source, &matches),
            SourceLanguage::TypeScript => {
                typescript_file_metrics(file, &relative, &source, &matches)
            }
        })
    })
    .into_iter()
    .collect()
}
