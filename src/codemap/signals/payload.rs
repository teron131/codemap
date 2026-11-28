//! Shapes the working-tree signal sections into the payload both `--json` and text output render. It filters test and generated rows and fixes each ranking's order on typed rows, which become JSON only as they enter the payload.

use std::cmp::Ordering;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::math_utils::{NumericStats, describe_numbers};
use crate::source::scanner::{SourceLanguage, is_generated_path, is_test_path};
use crate::text_utils::{compare_text, utf16_len};

use super::build::SignalSections;
use super::schema::{
    ByLanguage, DefinitionRow, FileProfileRow, FunctionLengthItem, FunctionLengthSection,
    SignalSection,
};

pub fn build_signal_payload(sections: &SignalSections, include_tests: bool) -> Map<String, Value> {
    let file_rows: Vec<&FileProfileRow> = file_scoped(
        sections.file_profiles.as_deref().unwrap_or(&[]),
        include_tests,
        |row| &row.file,
    )
    .into_iter()
    .filter(|row| is_structural_file_row(row))
    .collect();
    let tables = sections.usage.as_ref().map(|usage| &usage.tables);
    let functions = scoped_definitions(
        tables.map_or((&[], &[]), |tables| {
            (
                tables.python_function_definitions.as_slice(),
                tables.typescript_function_definitions.as_slice(),
            )
        }),
        include_tests,
    );
    let variables = scoped_definitions(
        tables.map_or((&[], &[]), |tables| {
            (
                tables.python_variable_definitions.as_slice(),
                tables.typescript_variable_definitions.as_slice(),
            )
        }),
        include_tests,
    );
    let functions_by_length = functions.map(|rows| ranked(rows, compare_by_length));
    let functions_by_mentions = functions.map(|rows| ranked(rows, compare_by_mentions));
    let variables_by_mentions = variables.map(|rows| ranked(rows, compare_by_mentions));
    let mut variable_rows = language_rows(&variables);
    variable_rows.sort_by(|left, right| compare_by_name_length(left.row, right.row));
    let function_rows = language_rows(&functions_by_mentions);
    let mut function_rows_by_length = language_rows(&functions_by_length);
    function_rows_by_length
        .sort_by(|left, right| compare_by_length(&left.row.into(), &right.row.into()));
    let mut function_rows_by_mentions = function_rows.clone();
    function_rows_by_mentions
        .sort_by(|left, right| compare_by_mentions(&left.row.into(), &right.row.into()));

    let mut payload = Map::new();
    payload.insert(
        "relationships".to_string(),
        sections
            .relationships
            .as_ref()
            .map_or_else(|| json!({}), to_value),
    );
    payload.insert("files".to_string(), to_value(&file_rows));
    let lengths = sections.function_lengths.as_ref();
    payload.insert(
        "lengths".to_string(),
        json!({
            "python": length_section(lengths.map(|lengths| &lengths.python), include_tests),
            "typescript": length_section(lengths.map(|lengths| &lengths.typescript), include_tests),
        }),
    );
    payload.insert(
        "usage".to_string(),
        json!({
            "bins": sections.usage.as_ref().map_or_else(|| json!({}), |usage| to_value(&usage.bins)),
        }),
    );
    payload.insert(
        "functions".to_string(),
        json!({
            "byLength": functions_by_length,
            "byMentions": functions_by_mentions,
        }),
    );
    payload.insert(
        "variables".to_string(),
        json!({
            "byMentions": variables_by_mentions,
            "byNameLength": variable_rows,
        }),
    );
    if let Some(docstring_signals) = &sections.docstring_signals {
        payload.insert("docstring_signals".to_string(), to_value(docstring_signals));
    }

    let mut stats = Map::new();
    stats.insert("source".to_string(), json!("workingTree"));
    if !function_rows.is_empty() {
        stats.insert(
            "functions".to_string(),
            json!({
                "lines": stats_value(function_rows.iter().map(|row| row.row.lines.unwrap_or(0) as f64)),
                "mentions": stats_value(function_rows.iter().map(|row| row.row.count as f64)),
            }),
        );
    }
    if !variable_rows.is_empty() {
        stats.insert(
            "variables".to_string(),
            json!({
                "nameLength": stats_value(variable_rows.iter().map(|row| utf16_len(&row.row.name) as f64)),
                "mentions": stats_value(variable_rows.iter().map(|row| row.row.count as f64)),
            }),
        );
    }
    let mut top = Map::new();
    top.insert(
        "functionMetrics".to_string(),
        to_value(&compact_function_rows(&function_rows_by_length)),
    );
    top.insert(
        "functionsByMentions".to_string(),
        to_value(&compact_function_rows(&function_rows_by_mentions)),
    );
    top.insert(
        "variablesByNameLength".to_string(),
        to_value(&compact_variable_name_length_rows(&variable_rows)),
    );
    let mut result = Map::new();
    result.insert("stats".to_string(), Value::Object(stats));
    result.insert("top".to_string(), Value::Object(top));
    result.extend(payload);
    result
}

/// Python then TypeScript definition rows, both empty when the usage section was not built.
type DefinitionTables<'a> = (&'a [DefinitionRow], &'a [DefinitionRow]);

fn scoped_definitions(
    (python, typescript): DefinitionTables<'_>,
    include_tests: bool,
) -> ByLanguage<Vec<&DefinitionRow>> {
    ByLanguage {
        python: file_scoped(python, include_tests, |row| &row.file),
        typescript: file_scoped(typescript, include_tests, |row| &row.file),
    }
}

/// Serializes as the definition's own keys behind a leading `language` key.
#[derive(Clone, Copy, Serialize)]
struct LanguageRow<'a> {
    language: SourceLanguage,
    #[serde(flatten)]
    row: &'a DefinitionRow,
}

/// Either function ranking projected to the same location and measurement contract.
#[derive(Serialize)]
struct CompactFunctionRow<'a> {
    name: &'a str,
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    lines: usize,
    mentions: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    exported: bool,
}

#[derive(Serialize)]
struct CompactVariableRow<'a> {
    name: &'a str,
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(rename = "nameLength")]
    name_length: usize,
    mentions: usize,
}

fn is_structural_file_row(row: &FileProfileRow) -> bool {
    let file_path = &row.file;
    if file_path.is_empty() || file_path.ends_with("__init__.py") || row.total == 0 {
        return false;
    }
    SourceLanguage::ALL
        .iter()
        .flat_map(|language| language.suffixes())
        .any(|suffix| file_path.ends_with(suffix))
}

/// Recomputes statistics after filtering, so they describe only the rows that survive test and generated filtering.
fn length_section(
    section: Option<&FunctionLengthSection<FunctionLengthItem>>,
    include_tests: bool,
) -> FunctionLengthSection<&FunctionLengthItem> {
    let items = file_scoped(
        section.map_or(&[][..], |section| &section.items),
        include_tests,
        function_length_file,
    );
    let counts: Vec<f64> = items.iter().map(|item| item.count as f64).collect();
    FunctionLengthSection {
        stats: describe_numbers(&counts),
        items,
    }
}

fn file_scoped<T>(rows: &[T], include_tests: bool, file_of: impl Fn(&T) -> &str) -> Vec<&T> {
    rows.iter()
        .filter(|row| is_signal_path(file_of(row), include_tests))
        .collect()
}

/// Whether rows for `path` belong in signals: never a generated file, and a test file only with `include_tests`.
pub fn is_signal_path(path: &str, include_tests: bool) -> bool {
    !is_generated_path(path) && (include_tests || !is_test_path(path))
}

/// The file part of the `path::name` identifier: `src/app.ts::run` → `src/app.ts`.
fn function_length_file(item: &FunctionLengthItem) -> &str {
    item.identifier
        .split_once("::")
        .map_or(item.identifier.as_str(), |(file_path, _)| file_path)
}

fn compact_function_rows<'a>(rows: &[LanguageRow<'a>]) -> Vec<CompactFunctionRow<'a>> {
    rows.iter()
        .map(|LanguageRow { row, .. }| CompactFunctionRow {
            name: &row.name,
            path: &row.file,
            line: positive_line(row.line),
            lines: row.lines.unwrap_or(0),
            mentions: row.count,
            exported: row.exported,
        })
        .collect()
}

fn compact_variable_name_length_rows<'a>(rows: &[LanguageRow<'a>]) -> Vec<CompactVariableRow<'a>> {
    rows.iter()
        .map(|LanguageRow { row, .. }| CompactVariableRow {
            name: &row.name,
            path: &row.file,
            line: positive_line(row.line),
            name_length: utf16_len(&row.name),
            mentions: row.count,
        })
        .collect()
}

/// Python rows then TypeScript rows, each tagged with its language.
fn language_rows<'a>(rows: &ByLanguage<Vec<&'a DefinitionRow>>) -> Vec<LanguageRow<'a>> {
    let python = rows.python.iter().map(|row| LanguageRow {
        language: SourceLanguage::Python,
        row,
    });
    let typescript = rows.typescript.iter().map(|row| LanguageRow {
        language: SourceLanguage::TypeScript,
        row,
    });
    python.chain(typescript).collect()
}

fn ranked<'a>(
    rows: &[&'a DefinitionRow],
    compare: fn(&RankKey, &RankKey) -> Ordering,
) -> Vec<&'a DefinitionRow> {
    let mut sorted = rows.to_vec();
    sorted.sort_by(|left, right| compare(&RankKey::from(*left), &RankKey::from(*right)));
    sorted
}

/// What the length and mention rankings order a definition by. Each row form builds one, so the per-language lists here, the large-tree list, and the list the text renderer merges across languages all follow the same order.
pub struct RankKey<'a> {
    /// Zero for a definition without a length, such as a variable.
    pub lines: usize,
    /// Zero where mentions were not counted.
    pub mentions: usize,
    pub identifier: &'a str,
}

impl<'a> From<&'a DefinitionRow> for RankKey<'a> {
    fn from(row: &'a DefinitionRow) -> Self {
        Self {
            lines: row.lines.unwrap_or(0),
            mentions: row.count,
            identifier: &row.identifier,
        }
    }
}

/// Longest first, then fewest mentions.
pub fn compare_by_length(left: &RankKey, right: &RankKey) -> Ordering {
    right
        .lines
        .cmp(&left.lines)
        .then_with(|| left.mentions.cmp(&right.mentions))
        .then_with(|| compare_text(left.identifier, right.identifier))
}

/// Fewest mentions first, then shortest.
pub fn compare_by_mentions(left: &RankKey, right: &RankKey) -> Ordering {
    left.mentions
        .cmp(&right.mentions)
        .then_with(|| left.lines.cmp(&right.lines))
        .then_with(|| compare_text(left.identifier, right.identifier))
}

/// Longest name first, then fewest mentions.
fn compare_by_name_length(left: &DefinitionRow, right: &DefinitionRow) -> Ordering {
    utf16_len(&right.name)
        .cmp(&utf16_len(&left.name))
        .then_with(|| left.count.cmp(&right.count))
        .then_with(|| compare_text(&left.identifier, &right.identifier))
}

/// `top` flattens `stats`, `coverage`, and the top rows into one object, `all` returns everything but `top`, and other sections return `coverage` beside that one section.
pub fn select_payload_section(
    mut payload: Map<String, Value>,
    section: SignalSection,
) -> Map<String, Value> {
    if section == SignalSection::All {
        payload.shift_remove("top");
        return payload;
    }
    let mut selected = Map::new();
    let mut take_object = |key: &str| {
        if let Some(Value::Object(record)) = payload.shift_remove(key)
            && !record.is_empty()
        {
            selected.insert(key.to_owned(), Value::Object(record));
        }
    };
    if section == SignalSection::Top {
        take_object("stats");
    }
    take_object("coverage");
    if section == SignalSection::Top {
        if let Some(Value::Object(top)) = payload.shift_remove("top") {
            selected.extend(top);
        }
    } else {
        let key = if section == SignalSection::DocstringSignals {
            "docstring_signals"
        } else {
            section.as_str()
        };
        let row = payload
            .shift_remove(key)
            .filter(|value| !value.is_null())
            .unwrap_or_else(|| json!({}));
        selected.insert(key.to_owned(), row);
    }
    selected
}

fn positive_line(line: usize) -> Option<usize> {
    (line > 0).then_some(line)
}

fn stats_value(values: impl Iterator<Item = f64>) -> NumericStats {
    describe_numbers(&values.collect::<Vec<_>>())
}

fn to_value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("signal rows serialize to JSON")
}
