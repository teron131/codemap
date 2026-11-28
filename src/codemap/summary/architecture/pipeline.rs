//! Builds one repository summary from working-tree documentation and Codebase Memory structure. The local skeleton and public API survive when the backend is unavailable; languages the working-tree scanner cannot parse appear only through the backend.

use crate::codebase_memory::codebase_memory_failure_reason;
use crate::path_utils::basename;
use crate::source::extraction::{backend_file_metrics, backend_only_languages};
use crate::summary::schema::{BackendOutage, RepositorySummary};

use super::exports::public_export_surfaces;
use super::packages::source_packages;
use super::readme::readme_summary;
use super::relationships::{
    cluster_summaries, fetch_backend_evidence, most_called_symbols, working_tree_relationship_rows,
};
use super::source_context::{
    backend_source_files, build_source_context, language_summaries, with_backend_files,
};
use super::structure::structural_summary;

pub fn build_repository_summary(root: &str) -> anyhow::Result<RepositorySummary> {
    let scanned = build_source_context(root)?;
    let evidence = fetch_backend_evidence(root, scanned.files.len())?;
    let backend_definitions = evidence
        .as_ref()
        .map_or(&[][..], |evidence| evidence.backend_definitions.as_slice());
    let backend_files = backend_source_files(
        &scanned.files,
        &backend_file_metrics(root, backend_definitions, false),
    )?;
    let backend_paths: Vec<String> = backend_files
        .iter()
        .map(|metrics| metrics.rel_path.clone())
        .collect();
    let source = with_backend_files(scanned, backend_files);
    let working_tree_relationships = working_tree_relationship_rows(&source);
    let packages = source_packages(&source);
    let structural = structural_summary(
        evidence
            .as_ref()
            .map_or(&[][..], |evidence| evidence.relationships.as_slice()),
        &source,
        &packages,
        &working_tree_relationships,
    );
    let (most_called, clusters, backend_outage) = match &evidence {
        Some(evidence) => (
            most_called_symbols(&evidence.architecture, &source)?,
            cluster_summaries(&evidence.architecture, &source)?,
            None,
        ),
        None => (
            Vec::new(),
            Vec::new(),
            Some(BackendOutage {
                reason: codebase_memory_failure_reason(root),
            }),
        ),
    };
    Ok(RepositorySummary {
        project: basename(root, None),
        readme: readme_summary(root)?,
        languages: language_summaries(&source)?,
        backend_only_languages: backend_only_languages(&backend_paths),
        public_surfaces: public_export_surfaces(
            &source,
            &packages,
            &structural,
            &working_tree_relationships,
        )?,
        structural_roles: structural.roles,
        structural_outlines: structural.outlines,
        most_called,
        clusters,
        backend_outage,
    })
}
