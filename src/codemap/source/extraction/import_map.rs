//! Maps each inventoried file to the inventoried files it imports, scanning each source file once and keeping the full records for reuse.

use anyhow::Result;
use indexmap::{IndexMap, IndexSet};

use crate::path_utils::join;

use super::super::scanner::{FileImports, FileMetrics, scan_files, scan_imports, source_language};
use super::import_resolver::ImportResolver;
use super::inventory::InventoryEntry;

/// Import edges and operation-local source evidence reused by graph construction.
///
/// Parsed source facts belong to this operation and never persist across commands.
#[derive(Debug, Clone)]
pub struct ImportScan {
    pub import_map: IndexMap<String, Vec<String>>,
    pub file_metrics: IndexMap<String, FileMetrics>,
}

/// `metrics_for` limits `file_metrics`, and the full scan behind it, to those files, leaving every other file an imports-only scan; `import_map` is the same either way.
pub fn scan_import_map(
    root: &str,
    files: &[InventoryEntry],
    metrics_for: Option<&IndexSet<String>>,
) -> Result<ImportScan> {
    let paths: Vec<String> = files.iter().map(|entry| entry.path.clone()).collect();
    let file_metrics = scan_by_path(
        root,
        &match metrics_for {
            None => paths.clone(),
            Some(metrics_for) => paths
                .iter()
                .filter(|rel_path| metrics_for.contains(*rel_path))
                .cloned()
                .collect(),
        },
        scan_files,
    )?;
    let imports_only: IndexMap<String, FileImports> = match metrics_for {
        None => IndexMap::new(),
        Some(metrics_for) => scan_by_path(
            root,
            &paths
                .iter()
                .filter(|rel_path| !metrics_for.contains(*rel_path))
                .cloned()
                .collect::<Vec<_>>(),
            scan_imports,
        )?,
    };
    let resolver = ImportResolver::new(root, paths.iter().cloned().collect())?;
    let mut import_map: IndexMap<String, Vec<String>> = IndexMap::new();
    for rel_path in &paths {
        let file_imports = imports_only
            .get(rel_path)
            .or_else(|| file_metrics.get(rel_path));
        import_map.insert(
            rel_path.clone(),
            file_imports.map_or_else(Vec::new, |file_imports| resolver.targets(file_imports)),
        );
    }
    Ok(ImportScan {
        import_map,
        file_metrics,
    })
}

fn scan_by_path(
    root: &str,
    rel_paths: &[String],
    scan: fn(&[String], &str) -> Result<Vec<FileMetrics>>,
) -> Result<IndexMap<String, FileMetrics>> {
    let source_paths: Vec<&String> = rel_paths
        .iter()
        .filter(|rel_path| source_language(rel_path).is_some())
        .collect();
    let scanned = scan(
        &source_paths
            .iter()
            .map(|rel_path| join(&[root, rel_path]))
            .collect::<Vec<_>>(),
        root,
    )?;
    Ok(source_paths.into_iter().cloned().zip(scanned).collect())
}
