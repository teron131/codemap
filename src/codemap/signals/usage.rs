//! Builds the `usage` section from mention counts of defined names. Mentions are identifier tokens across every file of the language, not resolved references.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

use crate::math_utils::describe_numbers;
use crate::regex_utils::JsRegex;
use crate::source::scanner::{FileMetrics, SourceLanguage, source_language};
use crate::text_utils::{compare_text, read_text_lossy};

use super::function_lengths::unique_function_spans;
use super::schema::{DefinitionRow, NameFrequencyRow, UsageBins, UsageSection, UsageTables};

static IDENTIFIER: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"\b[A-Za-z_][A-Za-z0-9_]*\b", "g"));

/// Mention counts by identifier text.
pub type Occurrences = HashMap<String, usize>;

struct UsageLanguageRows {
    function_rows: Vec<NameFrequencyRow>,
    variable_rows: Vec<NameFrequencyRow>,
    function_definitions: Vec<DefinitionRow>,
    variable_definitions: Vec<DefinitionRow>,
}

fn metric_names(
    scanned_files: &[FileMetrics],
    language: SourceLanguage,
    names_of: impl Fn(&FileMetrics) -> &[String],
) -> Vec<String> {
    let mut names = vec![];
    for metrics in scanned_files {
        if metrics.is_language(language) {
            names.extend_from_slice(names_of(metrics));
        }
    }
    names
}

pub fn build_usage_section(all_files: &[String], scanned_files: &[FileMetrics]) -> UsageSection {
    let python = build_language_usage_rows(all_files, scanned_files, SourceLanguage::Python);
    let typescript =
        build_language_usage_rows(all_files, scanned_files, SourceLanguage::TypeScript);
    UsageSection {
        bins: UsageBins {
            typescript_functions: usage_bins(&typescript.function_rows),
            typescript_variables: usage_bins(&typescript.variable_rows),
            python_functions: usage_bins(&python.function_rows),
            python_variables: usage_bins(&python.variable_rows),
        },
        tables: UsageTables {
            typescript_function_definitions: typescript.function_definitions,
            typescript_variable_definitions: typescript.variable_definitions,
            python_function_definitions: python.function_definitions,
            python_variable_definitions: python.variable_definitions,
        },
    }
}

fn build_language_usage_rows(
    all_files: &[String],
    scanned_files: &[FileMetrics],
    language: SourceLanguage,
) -> UsageLanguageRows {
    let files: Vec<&String> = all_files
        .iter()
        .filter(|file_path| source_language(file_path) == Some(language))
        .collect();
    let occurrences = count_identifier_occurrences(&files);
    let function_rows = usage_rows(
        &metric_names(scanned_files, language, |metrics| &metrics.function_names),
        &occurrences,
    );
    let variable_rows = usage_rows(
        &metric_names(scanned_files, language, |metrics| &metrics.variable_names),
        &occurrences,
    );
    UsageLanguageRows {
        function_rows,
        variable_rows,
        function_definitions: function_usage_rows(scanned_files, language, &occurrences),
        variable_definitions: variable_usage_rows(scanned_files, language, &occurrences),
    }
}

fn usage_bins(rows: &[NameFrequencyRow]) -> IndexMap<String, usize> {
    let counts: Vec<f64> = rows.iter().map(|row| row.count as f64).collect();
    describe_numbers(&counts).bins
}

/// Counts every identifier-shaped token, including those inside comments and strings; unreadable files are skipped.
fn count_identifier_occurrences(files: &[&String]) -> Occurrences {
    // The counts are sums, so files are counted across threads and added up in whatever order they finish.
    files
        .par_iter()
        .fold(Occurrences::new, |mut counter, file_path| {
            if let Ok(source) = read_text_lossy(Path::new(file_path.as_str())) {
                for found in IDENTIFIER.match_all(&source) {
                    *counter.entry(found.as_str().to_string()).or_insert(0) += 1;
                }
            }
            counter
        })
        .reduce(Occurrences::new, |mut total, counter| {
            for (name, count) in counter {
                *total.entry(name).or_insert(0) += count;
            }
            total
        })
}

fn usage_rows(names: &[String], occurrences: &Occurrences) -> Vec<NameFrequencyRow> {
    let mut unique_names: Vec<&String> = names
        .iter()
        .filter(|name| !name.is_empty())
        .collect::<IndexSet<_>>()
        .into_iter()
        .collect();
    unique_names.sort_by(|left, right| compare_text(left, right));
    unique_names
        .into_iter()
        .map(|name| NameFrequencyRow {
            name: name.clone(),
            count: occurrences.get(name).copied().unwrap_or(0),
        })
        .collect()
}

/// Sorted fewest mentions first, then by identifier.
pub fn function_usage_rows(
    scanned_files: &[FileMetrics],
    language: SourceLanguage,
    occurrences: &Occurrences,
) -> Vec<DefinitionRow> {
    let mut rows = vec![];
    for metrics in scanned_files {
        if !metrics.is_language(language) {
            continue;
        }
        let exported_names: HashSet<&String> = metrics.exported_names.iter().collect();
        for span in unique_function_spans(&metrics.function_spans) {
            let count = occurrences.get(&span.name).copied().unwrap_or(0);
            rows.push(DefinitionRow {
                exported: exported_names.contains(&span.name),
                name: span.name.clone(),
                identifier: span.identifier.clone(),
                file: metrics.rel_path.clone(),
                count,
                line: span.start_line,
                lines: Some(span.span),
                module_level: None,
            });
        }
    }
    sort_by_mentions(&mut rows);
    rows
}

/// Sorted fewest mentions first, then by identifier.
fn variable_usage_rows(
    scanned_files: &[FileMetrics],
    language: SourceLanguage,
    occurrences: &Occurrences,
) -> Vec<DefinitionRow> {
    let mut rows = vec![];
    let mut seen = HashSet::new();
    for metrics in scanned_files {
        if !metrics.is_language(language) {
            continue;
        }
        let exported_names: HashSet<&String> = metrics.exported_names.iter().collect();
        for variable in &metrics.variable_definitions {
            if !seen.insert(variable.identifier.as_str()) {
                continue;
            }
            let name = &variable.name;
            rows.push(DefinitionRow {
                name: name.clone(),
                identifier: variable.identifier.clone(),
                file: metrics.rel_path.clone(),
                count: occurrences.get(name).copied().unwrap_or(0),
                line: variable.start_line,
                lines: None,
                module_level: Some(variable.module_level),
                exported: exported_names.contains(name),
            });
        }
    }
    sort_by_mentions(&mut rows);
    rows
}

fn sort_by_mentions(rows: &mut [DefinitionRow]) {
    rows.sort_by(|left, right| {
        left.count
            .cmp(&right.count)
            .then_with(|| compare_text(&left.identifier, &right.identifier))
    });
}
