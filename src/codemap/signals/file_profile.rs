//! The per-file declaration profile: its row, the counter text `inspect` prints from it, and the rankings read from profile rows.

use std::sync::LazyLock;

use indexmap::IndexSet;

use crate::regex_utils::JsRegex;
use crate::source::scanner::FileMetrics;
use crate::text_utils::compare_text;

use super::schema::{DenseFileRow, FileCountRow, FileProfileRow, TotalLabel};

const HUB_LIMIT: usize = 3;

/// A path segment starting `test_`, or `.test.` or `_test.` anywhere in the path: `src/test_app.py`, `ui/button.test.tsx`, and `pkg/api_test.py` match, `src/contest.py` does not.
static TEST_FILE_NAME: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(^|\/)(test_|.*\.test\.|.*_test\.)", ""));
/// A path ending in `types`, `schema`, or `schemas` plus a `.ts`, `.tsx`, `.js`, `.jsx`, or `.py` suffix, with no word boundary before it: `api/schemas.py` and `src/types.ts` match, and so does `src/prototypes.ts`.
static CONTRACT_FILE_NAME: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(types|schema|schemas)\.(ts|tsx|js|jsx|py)$", ""));

pub fn file_profile_row(metrics: &FileMetrics) -> FileProfileRow {
    let total = metrics.defines
        + metrics.imports_local
        + metrics.exports
        + metrics.reexports_local
        + metrics.extends
        + metrics.inherits
        + metrics.decorators;
    FileProfileRow {
        file: metrics.rel_path.clone(),
        total,
        lines: metrics.lines,
        defines: metrics.defines,
        imports_local: metrics.imports_local,
        exports: metrics.exports,
        reexports_local: metrics.reexports_local,
        extends: metrics.extends,
        inherits: metrics.inherits,
        jsx_components: metrics.jsx_components,
        decorators: metrics.decorators,
        samples: metrics.samples.clone(),
    }
}

/// The counter text `inspect` prints for a file; the `signals` renderer's `dense_file_counters` must print the same from the row's payload form.
pub fn dense_file_counters(item: &DenseFileRow) -> String {
    let mut counters = vec![format!(
        "{}{}",
        dense_file_score_text(item),
        source_line_detail(item)
    )];
    append_known_counter(&mut counters, item.defines, "defines");
    append_known_counter(&mut counters, item.imports_local, "local_imports");
    append_known_counter(&mut counters, item.exports, "exports");
    append_known_counter(&mut counters, item.reexports_local, "reexports");
    append_known_counter(&mut counters, item.decorators, "decorators");
    counters.join(", ")
}

/// Absent counters, as in unparsed lightweight rows, are omitted rather than shown as zero.
fn append_known_counter(counters: &mut Vec<String>, value: Option<usize>, label: &str) {
    if let Some(value) = value {
        counters.push(format!("{label}={value}"));
    }
}

fn dense_file_score_text(item: &DenseFileRow) -> String {
    let label = if item.total_label == Some(TotalLabel::Lines) {
        "lines"
    } else {
        "declarations"
    };
    format!("{label}={}", item.total)
}

fn source_line_detail(item: &DenseFileRow) -> String {
    let lines = item.lines.unwrap_or(0);
    if lines > 0 {
        format!(", lines={lines}")
    } else {
        String::new()
    }
}

/// Orders files for the docstring-signals focus by a structural score, dropping files that score zero or below.
pub fn rank_signal_focus_files(
    file_profile_rows: &[FileProfileRow],
    entrypoints: &IndexSet<String>,
) -> Vec<String> {
    let mut entries: Vec<(&str, i64)> = file_profile_rows
        .iter()
        .map(|row| (row.file.as_str(), file_signal_score(row, entrypoints)))
        .filter(|(_, score)| *score > 0)
        .collect();
    entries.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then_with(|| compare_text(left.0, right.0))
    });
    entries
        .into_iter()
        .map(|(file, _)| file.to_string())
        .collect()
}

pub fn top_local_import_hubs(file_profile_rows: &[FileProfileRow]) -> Vec<FileCountRow> {
    top_file_counts(file_profile_rows, |row| row.imports_local)
}

pub fn top_inheritance_hubs(file_profile_rows: &[FileProfileRow]) -> Vec<FileCountRow> {
    top_file_counts(file_profile_rows, |row| row.extends + row.inherits)
}

fn top_file_counts(
    file_profile_rows: &[FileProfileRow],
    count: impl Fn(&FileProfileRow) -> usize,
) -> Vec<FileCountRow> {
    let mut rows: Vec<FileCountRow> = file_profile_rows
        .iter()
        .map(|row| FileCountRow {
            file: row.file.clone(),
            count: count(row),
        })
        .filter(|row| row.count > 0)
        .collect();
    rows.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| compare_text(&left.file, &right.file))
    });
    rows.truncate(HUB_LIMIT);
    rows
}

enum FileSignalRole {
    Entrypoint,
    TestSupport,
    ScriptHub,
    Barrel,
    Contracts,
    Hub,
    Integration,
    Module,
}

fn file_signal_role(row: &FileProfileRow, entrypoints: &IndexSet<String>) -> FileSignalRole {
    let file_path = row.file.as_str();
    let defines = row.defines;
    let imports_local = row.imports_local;
    let exports = row.exports;
    let reexports_local = row.reexports_local;
    let decorators = row.decorators;
    if entrypoints.contains(file_path) {
        return FileSignalRole::Entrypoint;
    }
    if TEST_FILE_NAME.test(file_path) {
        return FileSignalRole::TestSupport;
    }
    if file_path.ends_with(".py") && defines >= 8 {
        return FileSignalRole::ScriptHub;
    }
    if reexports_local > 0 && defines == 0 && imports_local == 0 {
        return FileSignalRole::Barrel;
    }
    if CONTRACT_FILE_NAME.test(file_path) {
        return FileSignalRole::Contracts;
    }
    if defines >= 6 || (defines >= 3 && imports_local >= 2) || decorators >= 2 {
        return FileSignalRole::Hub;
    }
    if exports >= 5 && imports_local == 0 && defines <= 1 {
        return FileSignalRole::Contracts;
    }
    if imports_local >= 3 {
        return FileSignalRole::Integration;
    }
    FileSignalRole::Module
}

fn file_signal_score(row: &FileProfileRow, entrypoints: &IndexSet<String>) -> i64 {
    let count = |value: usize| value as i64;
    let mut score = count(row.defines) * 5
        + count(row.imports_local) * 6
        + count(row.extends) * 3
        + count(row.inherits) * 3
        + count(row.decorators) * 2
        + count(row.exports);
    match file_signal_role(row, entrypoints) {
        FileSignalRole::Entrypoint => score += 30,
        FileSignalRole::Contracts => score -= 8,
        FileSignalRole::Barrel => score -= 12,
        FileSignalRole::TestSupport => score -= 10,
        _ => {}
    }
    score
}
