//! Computes only the requested working-tree signal sections from one scan of the discovered files.

use anyhow::Result;
use indexmap::IndexSet;
use serde::Serialize;

use crate::source::docstrings::{DocstringSignals, build_docstring_signals};
use crate::source::scanner::{FileMetrics, SourceLanguage, scan_files, source_language};
use crate::text_utils::compare_text;

use super::file_profile::{
    file_profile_row, rank_signal_focus_files, top_inheritance_hubs, top_local_import_hubs,
};
use super::function_lengths::function_lengths_by_language;
use super::schema::{
    ByLanguage, FileCountRow, FileProfileRow, FunctionLengthSection, UsageSection,
};
use super::usage::build_usage_section;

/// A section is absent when it was not requested.
#[derive(Debug, Clone, Default)]
pub struct SignalSections {
    pub relationships: Option<RelationshipsSection>,
    pub usage: Option<UsageSection>,
    pub function_lengths: Option<ByLanguage<FunctionLengthSection>>,
    pub file_profiles: Option<Vec<FileProfileRow>>,
    pub docstring_signals: Option<DocstringSignals>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComputedSection {
    Relationships,
    Usage,
    FunctionLengths,
    FileProfiles,
    DocstringSignals,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelationshipsSection {
    pub counts: RelationshipCounts,
    pub entrypoint_like_files: Vec<String>,
    pub top_local_import_hubs: Vec<FileCountRow>,
    pub top_inheritance_hubs: Vec<FileCountRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelationshipCounts {
    pub module_agents_files: usize,
    pub typescript_import_edges: usize,
    pub typescript_relative_imports: usize,
    pub typescript_reexport_edges: usize,
    pub typescript_local_reexports: usize,
    pub typescript_extends_edges: usize,
    pub python_import_edges: usize,
    pub python_relative_imports: usize,
    pub python_inheritance_edges: usize,
    pub entrypoint_like_files: usize,
}

const DOCSTRING_SIGNAL_FILE_LIMIT: usize = 3;
const DOCSTRING_SIGNAL_FUNCTION_LIMIT: usize = 6;

pub fn build_signal_sections(
    root: &str,
    names: &[ComputedSection],
    files: &[String],
) -> Result<SignalSections> {
    let selected: IndexSet<ComputedSection> = names.iter().copied().collect();
    let scanned_files = scan_files(files, root)?;
    let needs_profiles = selected.contains(&ComputedSection::Relationships)
        || selected.contains(&ComputedSection::FileProfiles)
        || selected.contains(&ComputedSection::DocstringSignals);
    let mut file_profile_rows: Vec<FileProfileRow> = if needs_profiles {
        scanned_files.iter().map(file_profile_row).collect()
    } else {
        vec![]
    };
    file_profile_rows.sort_by(|left, right| {
        right
            .total
            .cmp(&left.total)
            .then_with(|| compare_text(&left.file, &right.file))
    });
    let entrypoints: IndexSet<String> = scanned_files
        .iter()
        .filter(|metrics| metrics.entrypoint_hint)
        .map(|metrics| metrics.rel_path.clone())
        .collect();
    let mut sections = SignalSections::default();
    if selected.contains(&ComputedSection::Relationships) {
        sections.relationships = Some(build_relationships_section(
            files,
            &scanned_files,
            &file_profile_rows,
            &entrypoints,
        ));
    }
    if selected.contains(&ComputedSection::DocstringSignals) {
        let ranked_files: Vec<String> = rank_signal_focus_files(&file_profile_rows, &entrypoints)
            .into_iter()
            .filter(|file_path| source_language(file_path).is_some())
            .collect();
        sections.docstring_signals = Some(build_docstring_signal_section(root, &ranked_files)?);
    }
    if selected.contains(&ComputedSection::FileProfiles) {
        sections.file_profiles = Some(file_profile_rows);
    }
    if selected.contains(&ComputedSection::Usage) {
        sections.usage = Some(build_usage_section(files, &scanned_files));
    }
    if selected.contains(&ComputedSection::FunctionLengths) {
        sections.function_lengths = Some(function_lengths_by_language(&scanned_files));
    }
    Ok(sections)
}

fn build_relationships_section(
    files: &[String],
    scanned_files: &[FileMetrics],
    file_profile_rows: &[FileProfileRow],
    entrypoints: &IndexSet<String>,
) -> RelationshipsSection {
    // Only `imports_local` needs the language split: `extends` is counted in TypeScript files alone and `inherits` in Python files alone.
    let typescript_files: Vec<&FileMetrics> = scanned_files
        .iter()
        .filter(|metrics| metrics.is_language(SourceLanguage::TypeScript))
        .collect();
    let python_files: Vec<&FileMetrics> = scanned_files
        .iter()
        .filter(|metrics| metrics.is_language(SourceLanguage::Python))
        .collect();
    let all_files: Vec<&FileMetrics> = scanned_files.iter().collect();
    let mut entrypoint_like_files: Vec<String> = entrypoints.iter().cloned().collect();
    entrypoint_like_files.sort_by(|left, right| compare_text(left, right));
    RelationshipsSection {
        counts: RelationshipCounts {
            module_agents_files: files
                .iter()
                .filter(|file_path| file_path.ends_with("AGENTS.md"))
                .count(),
            typescript_import_edges: sum_of(&all_files, |metrics| metrics.typescript_imports.len()),
            typescript_relative_imports: sum_of(&typescript_files, |metrics| metrics.imports_local),
            typescript_reexport_edges: sum_of(&all_files, |metrics| {
                metrics.typescript_reexports.len()
            }),
            typescript_local_reexports: sum_of(&all_files, |metrics| metrics.reexports_local),
            typescript_extends_edges: sum_of(&all_files, |metrics| metrics.extends),
            python_import_edges: sum_of(&all_files, |metrics| metrics.python_import_targets.len()),
            python_relative_imports: sum_of(&python_files, |metrics| metrics.imports_local),
            python_inheritance_edges: sum_of(&all_files, |metrics| metrics.inherits),
            entrypoint_like_files: entrypoints.len(),
        },
        entrypoint_like_files,
        top_local_import_hubs: top_local_import_hubs(file_profile_rows),
        top_inheritance_hubs: top_inheritance_hubs(file_profile_rows),
    }
}

fn build_docstring_signal_section(root: &str, ranked_files: &[String]) -> Result<DocstringSignals> {
    let focus_files = &ranked_files[..ranked_files.len().min(DOCSTRING_SIGNAL_FILE_LIMIT)];
    build_docstring_signals(
        root,
        focus_files,
        DOCSTRING_SIGNAL_FILE_LIMIT,
        DOCSTRING_SIGNAL_FUNCTION_LIMIT,
    )
}

fn sum_of(scanned_files: &[&FileMetrics], count: impl Fn(&FileMetrics) -> usize) -> usize {
    scanned_files.iter().map(|metrics| count(metrics)).sum()
}
