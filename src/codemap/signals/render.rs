//! Text rendering for `signals`, one Markdown section per payload section. Ranking headings state their sort criteria without judging the rows.
//!
//! It reads the same JSON document `--json` prints, so every read tolerates a missing or mistyped field: a non-array reads as no rows, a non-object as an empty row, and a missing or mistyped field as a fallback value, such as the ones `number_text`, `template_field`, and `text_or` print.

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

use crate::json_utils::{array_value, field, js_string, js_truthy, number_value, record_value};
use crate::number_utils::number_to_string;
use crate::source::extraction::backend_only_coverage_line;
use crate::text_utils::{js_trim, utf16_len};

use super::payload::{RankKey, compare_by_length, compare_by_mentions};
use super::schema::{Row, SignalSection};

pub fn render_signal_text(payload: &Map<String, Value>, section: SignalSection) -> String {
    let mut lines: Vec<String> = vec![signal_title(section).to_string(), String::new()];
    let freshness = field(payload, "freshness");
    if freshness.as_str() == Some("partial") {
        lines.push("backend: partial index".to_string());
        lines.push(String::new());
    } else if freshness.as_str() == Some("degraded") {
        lines.push("backend: unavailable".to_string());
        append_backend_reason(&mut lines, payload);
        lines.push(String::new());
    } else if field(payload, "backendStatus").as_str() == Some("skipped") {
        lines.push("backend: skipped".to_string());
        append_backend_reason(&mut lines, payload);
        lines.push(String::new());
    }
    let coverage = record_value(field(payload, "coverage"));
    if field(coverage, "mode").as_str() == Some("bounded") {
        lines.push(format!(
            "coverage: bounded working tree; parsed={}, eligible={}",
            number_text(field(coverage, "parsedFiles")),
            number_text(field(coverage, "eligibleFiles"))
        ));
        lines.push(String::new());
    }
    let backend_only_languages: Vec<String> = array_value(field(payload, "backendOnlyLanguages"))
        .iter()
        .map(js_string)
        .collect();
    if !backend_only_languages.is_empty() {
        lines.push(backend_only_coverage_line(&backend_only_languages));
        lines.push(String::new());
    }
    if payload.contains_key("stats") {
        append_signal_stats(&mut lines, record_value(field(payload, "stats")));
    }
    if section == SignalSection::Top {
        append_top(&mut lines, payload);
    } else if payload.contains_key("functionMetrics") {
        let function_metrics = rows_of(field(payload, "functionMetrics"));
        if !function_metrics.is_empty() {
            append_compact_signal_rows(
                &mut lines,
                &function_metric_ranking_title(&function_metrics),
                &function_metrics,
                function_metric_facts,
            );
            lines.push(String::new());
        }
    }
    if payload.contains_key("relationships") {
        append_relationships(&mut lines, record_value(field(payload, "relationships")));
    }
    if payload.contains_key("usage") {
        append_usage_bins(&mut lines, record_value(field(payload, "usage")));
    }
    if payload.contains_key("docstring_signals") {
        append_docstring_signals(
            &mut lines,
            record_value(field(payload, "docstring_signals")),
        );
    }
    if payload.contains_key("docstrings") {
        append_docstrings(&mut lines, record_value(field(payload, "docstrings")));
    }
    if payload.contains_key("functions") {
        append_function_signals(&mut lines, record_value(field(payload, "functions")));
    }
    if payload.contains_key("variables") {
        append_variable_signals(&mut lines, record_value(field(payload, "variables")));
    }
    if payload.contains_key("lengths") {
        append_lengths(&mut lines, record_value(field(payload, "lengths")));
    }
    if payload.contains_key("files") {
        append_files(&mut lines, &rows_of(field(payload, "files")));
    }
    format!("{}\n", lines.join("\n"))
}

fn signal_title(section: SignalSection) -> &'static str {
    match section {
        SignalSection::All => "# Ranked Source Metrics",
        SignalSection::Top => "# Ranked Source Metrics",
        SignalSection::Relationships => "# Relationship Signals",
        SignalSection::Files => "# File Profile Signals",
        SignalSection::Lengths => "# Function Lengths",
        SignalSection::Functions => "# Function Rankings",
        SignalSection::Variables => "# Variable Rankings",
        SignalSection::Usage => "# Usage Signals",
        SignalSection::DocstringSignals => "# Docstring Signals",
        SignalSection::Docstrings => "# Docstrings",
    }
}

fn append_backend_reason(lines: &mut Vec<String>, payload: &Map<String, Value>) {
    if let Some(reason) = field(payload, "backendReason").as_str()
        && !reason.is_empty()
    {
        lines.push(format!("backend reason: {reason}"));
    }
}

fn append_top(lines: &mut Vec<String>, top: &Map<String, Value>) {
    let function_metrics = rows_of(field(top, "functionMetrics"));
    let functions_by_mentions = rows_of(field(top, "functionsByMentions"));
    let variables_by_name_length = rows_of(field(top, "variablesByNameLength"));
    if function_metrics.is_empty()
        && functions_by_mentions.is_empty()
        && variables_by_name_length.is_empty()
    {
        lines.push("No ranked source rows.".to_string());
        lines.push(String::new());
        return;
    }
    append_compact_signal_rows(
        lines,
        &function_metric_ranking_title(&function_metrics),
        &function_metrics,
        function_metric_facts,
    );
    append_compact_signal_rows(
        lines,
        "Functions by Mentions (fewest, then shortest)",
        &functions_by_mentions,
        function_mention_facts,
    );
    append_compact_signal_rows(
        lines,
        "Variables by Name Length (longest, then fewest mentions)",
        &variables_by_name_length,
        variable_name_length_facts,
    );
    lines.push(String::new());
}

fn function_metric_ranking_title(rows: &[&Row]) -> String {
    let backend_rows = rows
        .iter()
        .filter(|row| row.contains_key("cognitive") || row.contains_key("cyclomatic"))
        .count();
    if backend_rows == 0 {
        return if rows.iter().any(|row| row.contains_key("mentions")) {
            "Function Metrics (length, then fewest mentions)"
        } else {
            "Function Metrics (length)"
        }
        .to_string();
    }
    if backend_rows == rows.len() {
        return "Function Metrics (cognitive, cyclomatic, then length)".to_string();
    }
    "Function Metrics (backend complexity, then working-tree length fallback)".to_string()
}

fn append_compact_signal_rows(
    lines: &mut Vec<String>,
    title: &str,
    rows: &[&Row],
    facts_for: fn(&Row) -> Vec<String>,
) {
    if rows.is_empty() {
        return;
    }
    lines.push(format!("## {title}"));
    for row in rows {
        lines.push(format!(
            "- {}: {}",
            signal_location(row),
            facts_for(row).join(", ")
        ));
    }
    lines.push(String::new());
}

fn function_metric_facts(row: &Row) -> Vec<String> {
    let mut facts = vec![];
    if row.contains_key("cognitive") {
        facts.push(format!(
            "cognitive={}",
            number_text(field(row, "cognitive"))
        ));
    }
    if row.contains_key("cyclomatic") {
        facts.push(format!(
            "cyclomatic={}",
            number_text(field(row, "cyclomatic"))
        ));
    }
    facts.push(format!("lines={}", number_text(field(row, "lines"))));
    append_positive_fact(&mut facts, row, "hiddenQuadratic", "hidden_quadratic");
    if row.contains_key("mentions") {
        facts.push(format!("mentions={}", number_text(field(row, "mentions"))));
    }
    if field(row, "exported") == &Value::Bool(true) {
        facts.push("exported".to_string());
    }
    facts
}

fn function_mention_facts(row: &Row) -> Vec<String> {
    vec![
        format!("lines={}", number_text(field(row, "lines"))),
        format!("mentions={}", number_text(field(row, "mentions"))),
    ]
}

fn variable_name_length_facts(row: &Row) -> Vec<String> {
    vec![
        format!("name_length={}", number_text(field(row, "nameLength"))),
        format!("mentions={}", number_text(field(row, "mentions"))),
    ]
}

fn signal_location(row: &Row) -> String {
    let path = text_or(field(row, "path"), "unknown");
    let line = number_value(field(row, "line"));
    let name = text_or(field(row, "name"), "unknown");
    let line_text = if line > 0.0 {
        format!(":{}", number_to_string(line))
    } else {
        String::new()
    };
    format!("{path}{line_text} {name}")
}

fn append_positive_fact(facts: &mut Vec<String>, row: &Row, key: &str, label: &str) {
    let value = number_value(field(row, key));
    if value > 0.0 {
        facts.push(format!("{label}={}", number_to_string(value)));
    }
}

fn append_relationships(lines: &mut Vec<String>, relationships: &Map<String, Value>) {
    let counts = record_value(field(relationships, "counts"));
    lines.push("## Relationships".to_string());
    for (key, label) in [
        ("python_import_edges", "Python import edges"),
        ("typescript_import_edges", "TypeScript import edges"),
        ("entrypoint_like_files", "Entrypoint-like files"),
        ("typescript_relative_imports", "TypeScript relative imports"),
        ("python_relative_imports", "Python relative imports"),
        ("typescript_reexport_edges", "TypeScript re-export edges"),
        ("python_inheritance_edges", "Python inheritance edges"),
    ] {
        lines.push(format!("- {label}: {}", text_or(field(counts, key), "0")));
    }
    append_file_count_rows(
        lines,
        "Top Local Import Hubs",
        &rows_of(field(relationships, "top_local_import_hubs")),
    );
    append_file_count_rows(
        lines,
        "Top Inheritance Hubs",
        &rows_of(field(relationships, "top_inheritance_hubs")),
    );
    lines.push(String::new());
}

fn append_usage_bins(lines: &mut Vec<String>, usage: &Map<String, Value>) {
    lines.push("## Usage Bins".to_string());
    let bins_by_metric = record_value(field(usage, "bins"));
    for key in [
        "python_functions",
        "python_variables",
        "typescript_functions",
        "typescript_variables",
    ] {
        let bins = bins_text(record_value(field(bins_by_metric, key)));
        let bins = if bins.is_empty() { "none" } else { &bins };
        lines.push(format!("- {key}: {bins}"));
    }
    lines.push(String::new());
}

fn append_function_signals(lines: &mut Vec<String>, payload: &Map<String, Value>) {
    let length_rows = ranked_rows(record_value(field(payload, "byLength")), compare_by_length);
    append_definition_rows(
        lines,
        if length_rows.iter().any(|row| row.contains_key("count")) {
            "Functions by Length (longest, then fewest mentions)"
        } else {
            "Functions by Length (longest)"
        },
        &length_rows,
    );
    lines.push(String::new());
    append_definition_rows(
        lines,
        "Functions by Mentions (fewest, then shortest)",
        &ranked_rows(
            record_value(field(payload, "byMentions")),
            compare_by_mentions,
        ),
    );
    lines.push(String::new());
}

fn append_variable_signals(lines: &mut Vec<String>, payload: &Map<String, Value>) {
    append_variable_name_length_rows(lines, &rows_of(field(payload, "byNameLength")));
    append_definition_rows(
        lines,
        "Variables by Mentions (fewest first)",
        &ranked_rows(
            record_value(field(payload, "byMentions")),
            compare_by_mentions,
        ),
    );
    lines.push(String::new());
}

fn append_variable_name_length_rows(lines: &mut Vec<String>, rows: &[&Row]) {
    if rows.is_empty() {
        return;
    }
    lines.push("## Variables by Name Length (longest, then fewest mentions)".to_string());
    for row in rows {
        let label = if is_nullish(row, "identifier") {
            template_field(row, "name")
        } else {
            template_field(row, "identifier")
        };
        lines.push(format!(
            "- {label}: name_length={}, mentions={}",
            utf16_len(&text_or(field(row, "name"), "")),
            number_text(field(row, "count"))
        ));
    }
    lines.push(String::new());
}

fn append_lengths(lines: &mut Vec<String>, lengths: &Map<String, Value>) {
    lines.push("## Function Lengths".to_string());
    for (key, label) in [("python", "Python"), ("typescript", "TypeScript")] {
        let section = record_value(field(lengths, key));
        let items = rows_of(field(section, "items"));
        if items.is_empty() {
            continue;
        }
        lines.push(format!("- {label}: {}", numeric_stats_text(section)));
        let bins = bins_text(record_value(field(section, "bins")));
        if !bins.is_empty() {
            lines.push(format!("  bins: {bins}"));
        }
        for item in items {
            lines.push(format!(
                "  - {}: {} lines",
                template_field(item, "identifier"),
                template_field(item, "count")
            ));
        }
    }
    lines.push(String::new());
}

fn append_signal_stats(lines: &mut Vec<String>, stats: &Map<String, Value>) {
    let groups = [
        ("function", record_value(field(stats, "functions"))),
        ("variable", record_value(field(stats, "variables"))),
    ];
    let mut rows: Vec<(String, &Map<String, Value>)> = vec![];
    for (group_label, group) in groups {
        for (metric, value) in group {
            let metric_stats = record_value(value);
            if !metric_stats.is_empty() {
                rows.push((
                    format!("{group_label} {}", spaced_words(metric)),
                    metric_stats,
                ));
            }
        }
    }
    if rows.is_empty() {
        return;
    }
    lines.push("## Statistics".to_string());
    for (label, metric_stats) in rows {
        lines.push(format!("- {label}: {}", numeric_stats_text(metric_stats)));
        let bins = bins_text(record_value(field(metric_stats, "bins")));
        if !bins.is_empty() {
            lines.push(format!("  bins: {bins}"));
        }
    }
    lines.push(String::new());
}

/// Spells a camelCase payload key as lowercase words, as in `nameLength` → `name length`.
fn spaced_words(key: &str) -> String {
    let mut words = String::new();
    for letter in key.chars() {
        if letter.is_ascii_uppercase() {
            words.push(' ');
            words.push(letter.to_ascii_lowercase());
        } else {
            words.push(letter);
        }
    }
    words
}

fn numeric_stats_text(stats: &Map<String, Value>) -> String {
    [
        "count", "mean", "std", "min", "p25", "p50", "p75", "p90", "max",
    ]
    .iter()
    .map(|key| format!("{key}={}", number_text(field(stats, key))))
    .collect::<Vec<_>>()
    .join(", ")
}

fn bins_text(bins: &Map<String, Value>) -> String {
    bins.iter()
        .map(|(label, count)| format!("{label}={}", number_text(count)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_files(lines: &mut Vec<String>, rows: &[&Row]) {
    lines.push("## File Profiles".to_string());
    for item in rows {
        lines.push(format!(
            "- {}: {}",
            template_field(item, "file"),
            dense_file_counters(item)
        ));
    }
    lines.push(String::new());
}

fn append_docstring_signals(lines: &mut Vec<String>, payload: &Map<String, Value>) {
    lines.push("## Docstring Coverage".to_string());
    let file_docstrings = record_value(field(payload, "file_docstrings"));
    lines.push(format!(
        "- files: {} considered ({} TypeScript, {} Python)",
        text_or(field(payload, "files_considered"), "0"),
        text_or(field(payload, "typescript_files_considered"), "0"),
        text_or(field(payload, "python_files_considered"), "0")
    ));
    lines.push(format!(
        "- file docstrings: {}/{}",
        text_or(field(file_docstrings, "present"), "0"),
        text_or(field(file_docstrings, "total"), "0")
    ));
    append_docstring_preview_rows(
        lines,
        "File Docstring Previews",
        &rows_of(field(payload, "file_docstring_previews")),
        false,
    );
    append_docstring_preview_rows(
        lines,
        "Likely Main Function Docstrings",
        &rows_of(field(payload, "likely_main_function_docstrings")),
        true,
    );
    lines.push(String::new());
}

fn append_docstrings(lines: &mut Vec<String>, payload: &Map<String, Value>) {
    lines.push("## Docstring Files".to_string());
    lines.push(format!(
        "- files: {} ({} TypeScript, {} Python)",
        text_or(field(payload, "files"), "0"),
        text_or(field(payload, "typescript_files"), "0"),
        text_or(field(payload, "python_files"), "0")
    ));
    lines.push(format!(
        "- definitions: {} functions, {} methods, {} classes",
        text_or(field(payload, "functions"), "0"),
        text_or(field(payload, "class_methods"), "0"),
        text_or(field(payload, "classes"), "0")
    ));
    let reports = rows_of(field(payload, "file_reports"));
    if reports.is_empty() {
        lines.push("- none".to_string());
        lines.push(String::new());
        return;
    }
    for report in reports {
        let file = text_or(field(report, "file"), "");
        let preview = preview_text(field(report, "file_docstring_preview"));
        lines.push(format!("- {file}: file={preview}"));
        append_definition_preview_children(lines, &rows_of(field(report, "functions")), "function");
        append_definition_preview_children(lines, &rows_of(field(report, "classes")), "class");
    }
    lines.push(String::new());
}

/// Merges `{ python, typescript }` row lists into one ranked list, tagging each row with its language; the payload ranks each language only on its own.
fn ranked_rows(
    by_language: &Map<String, Value>,
    compare: fn(&RankKey, &RankKey) -> Ordering,
) -> Vec<Row> {
    let mut rows = vec![];
    for language in ["python", "typescript"] {
        for row in array_value(field(by_language, language)) {
            rows.push(with_language(language, record_value(row)));
        }
    }
    rows.sort_by(|left, right| compare(&rank_key(left), &rank_key(right)));
    rows
}

fn rank_key(row: &Row) -> RankKey<'_> {
    let count = |key| field(row, key).as_u64().unwrap_or(0) as usize;
    RankKey {
        lines: count("lines"),
        mentions: count("count"),
        identifier: field(row, "identifier").as_str().unwrap_or_default(),
    }
}

/// The row behind a leading `language` key; a row that carries its own `language` keeps its value in that leading position.
fn with_language(language: &str, row: &Row) -> Row {
    let mut tagged = Map::new();
    tagged.insert("language".to_string(), json!(language));
    for (key, value) in row {
        tagged.insert(key.clone(), value.clone());
    }
    tagged
}

fn append_definition_rows(lines: &mut Vec<String>, title: &str, rows: &[Row]) {
    lines.push(format!("## {title}"));
    if rows.is_empty() {
        lines.push("- none".to_string());
        return;
    }
    for item in rows {
        let identifier = if js_truthy(field(item, "identifier")) {
            template_field(item, "identifier")
        } else {
            template_field(item, "name")
        };
        let mut details = if item.contains_key("lines") {
            vec![format!("{} lines", template_field(item, "lines"))]
        } else {
            vec![]
        };
        if item.contains_key("count") {
            details.push(mentions_text(field(item, "count")));
        }
        if item.contains_key("line") {
            details.push(format!("line {}", template_field(item, "line")));
        }
        if js_truthy(field(item, "exported")) {
            details.push("exported".to_string());
        }
        if js_truthy(field(item, "moduleLevel")) {
            details.push("module".to_string());
        }
        lines.push(format!("- {identifier}: {}", details.join(", ")));
    }
}

fn append_docstring_preview_rows(
    lines: &mut Vec<String>,
    title: &str,
    rows: &[&Row],
    include_line: bool,
) {
    lines.push(format!("### {title}"));
    if rows.is_empty() {
        lines.push("- none".to_string());
        return;
    }
    for item in rows {
        let file = text_or(field(item, "file"), "");
        let name = qualified_name(item);
        let line = if include_line && js_truthy(field(item, "line")) {
            format!(":{}", template_field(item, "line"))
        } else {
            String::new()
        };
        let label = if name.is_empty() {
            format!("{file}{line}")
        } else {
            format!("{file}{line} {name}")
        };
        let preview = if is_nullish(item, "docstring_preview") {
            field(item, "preview")
        } else {
            field(item, "docstring_preview")
        };
        lines.push(format!("- {label}: {}", preview_text(preview)));
    }
}

fn append_definition_preview_children(lines: &mut Vec<String>, rows: &[&Row], prefix: &str) {
    for row in rows {
        let name = qualified_name(row);
        let line = if js_truthy(field(row, "line")) {
            format!(":{}", template_field(row, "line"))
        } else {
            String::new()
        };
        lines.push(format!(
            "  - {prefix} {name}{line}: {}",
            preview_text(field(row, "docstring_preview"))
        ));
        if prefix == "class" {
            append_definition_preview_children(lines, &rows_of(field(row, "methods")), "method");
            append_definition_preview_children(
                lines,
                &rows_of(field(row, "nested_classes")),
                "class",
            );
        } else {
            append_definition_preview_children(
                lines,
                &rows_of(field(row, "nested_functions")),
                prefix,
            );
        }
    }
}

/// The row's `qualified_name`, or its `name` when that is null or absent, as `text_or` prints it and trimmed; empty when both are null or absent.
fn qualified_name(row: &Row) -> String {
    let value = if is_nullish(row, "qualified_name") {
        field(row, "name")
    } else {
        field(row, "qualified_name")
    };
    js_trim(&text_or(value, "")).to_string()
}

fn preview_text(value: &Value) -> String {
    let text = text_or(value, "");
    let text = js_trim(&text);
    if text.is_empty() {
        "none".to_string()
    } else {
        text.to_string()
    }
}

/// Must print what `file_profile::dense_file_counters` prints for the same row, which `inspect` shows from a typed row while this reads the payload's.
fn dense_file_counters(item: &Row) -> String {
    let mut counters = vec![format!(
        "{}{}",
        dense_file_score_text(item),
        source_line_detail(item)
    )];
    append_known_counter(&mut counters, item, "defines", "defines");
    append_known_counter(&mut counters, item, "imports_local", "local_imports");
    append_known_counter(&mut counters, item, "exports", "exports");
    append_known_counter(&mut counters, item, "reexports_local", "reexports");
    append_known_counter(&mut counters, item, "decorators", "decorators");
    counters.join(", ")
}

/// Absent counters, as in unparsed lightweight rows, are omitted rather than shown as zero.
fn append_known_counter(counters: &mut Vec<String>, item: &Row, key: &str, label: &str) {
    if item.contains_key(key) {
        counters.push(format!("{label}={}", number_text(field(item, key))));
    }
}

fn dense_file_score_text(item: &Row) -> String {
    let label = if field(item, "total_label").as_str() == Some("lines") {
        "lines"
    } else {
        "declarations"
    };
    format!("{label}={}", number_text(field(item, "total")))
}

fn source_line_detail(item: &Row) -> String {
    let lines = number_value(field(item, "lines"));
    if lines > 0.0 {
        format!(", lines={}", number_to_string(lines))
    } else {
        String::new()
    }
}

fn append_file_count_rows(lines: &mut Vec<String>, title: &str, rows: &[&Row]) {
    if rows.is_empty() {
        return;
    }
    lines.push(format!("### {title}"));
    for item in rows {
        lines.push(format!(
            "- {}: {}",
            template_field(item, "file"),
            template_field(item, "count")
        ));
    }
}

/// Formats global lexical occurrence counts without calling them references.
fn mentions_text(value: &Value) -> String {
    let count = number_value(value);
    let label = if count == 1.0 { "mention" } else { "mentions" };
    format!("{} {label}", number_to_string(count))
}

/// Array items read as rows; a non-object item reads as an empty row.
fn rows_of(value: &Value) -> Vec<&Row> {
    array_value(value).iter().map(record_value).collect()
}

/// The value coerced by `number_value` and printed by `number_to_string`, so a null or absent field prints `0` and text that is not a number `NaN`.
fn number_text(value: &Value) -> String {
    number_to_string(number_value(value))
}

/// The field as `js_string` prints it, so a null value prints `null`, and an absent key prints `undefined`.
fn template_field(record: &Row, key: &str) -> String {
    record
        .get(key)
        .map_or_else(|| "undefined".to_string(), js_string)
}

/// The value as `js_string` prints it, or `fallback` when it is null or absent.
fn text_or(value: &Value, fallback: &str) -> String {
    if value.is_null() {
        fallback.to_string()
    } else {
        js_string(value)
    }
}

fn is_nullish(record: &Row, key: &str) -> bool {
    field(record, key).is_null()
}
