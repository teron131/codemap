//! Codebase Memory code, graph, and semantic search lanes. Each printer prints nothing when the backend has no usable answer, so the caller can fall back; the graph and semantic printers also return why, for the caller's fallback line.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::filters::GraphSearchFilters;
use super::ripgrep::ripgrep_rules_out_ordered_words;
use crate::codebase_memory::{
    call_codebase_memory_tool, is_enabled, line_location, symbol_name, tool_arguments,
    with_fresh_codebase_memory_project,
};
use crate::json_utils::{
    array_value, field, nonblank_string, nonempty_string, number_field, record_value,
};
use crate::number_utils::{number_to_string, slice_index, to_fixed, to_number};
use crate::regex_utils::JsRegex;
use crate::text_utils::{js_trim, split_lines};

/// One backend match, parsed from a `search_code` or `search_graph` table row.
struct SearchRow {
    name: String,
    qualified_name: String,
    label: Option<String>,
    file_path: Option<String>,
    start_line: Option<f64>,
    end_line: Option<f64>,
    /// Semantic similarity; ranked graph search reports a BM25 cost instead, which is not shown.
    score: Option<f64>,
    context: Option<String>,
}

struct SearchRowSelection<'r> {
    all_rows: &'r [SearchRow],
    visible_rows: Vec<&'r SearchRow>,
}

struct SearchTable {
    rows: Vec<SearchRow>,
    has_more: bool,
}

struct CodeSearchResult {
    table: SearchTable,
    grep_matches: Option<f64>,
}

struct GraphSearchResult {
    table: SearchTable,
    mode: Option<String>,
}

#[derive(Clone, Copy)]
enum AnswerLane {
    Graph,
    Semantic,
}

impl AnswerLane {
    fn as_str(self) -> &'static str {
        match self {
            AnswerLane::Graph => "graph",
            AnswerLane::Semantic => "semantic",
        }
    }
}

const MIN_SEMANTIC_SCORE: f64 = 0.5;
const BACKEND_SEARCH_CANDIDATE_LIMIT: i64 = 100;

static LINE_SPAN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^(\d+)-(\d+)$", ""));
static WHITESPACE_RUN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+", ""));
static TEST_PATH: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"(^|[./_-])(__tests__|tests|specs|e2e|test-support|test_support)([./_-]|$)|(^|[./_-])test_[^/]*|[._-](test|spec|suite)\.[cm]?[jt]sx?$|[._-]test-support[._-]",
        "i",
    )
});
// Case-sensitive so camelCase `testParser` counts while words like `testament` do not.
static CAMEL_CASE_TEST: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(^|[._-])[Tt]est[A-Z_]", ""));

/// Ranked graph search ignores these, and its rows carry no degrees or edges to check them against.
fn structural_graph_flags(filters: &GraphSearchFilters) -> Vec<&'static str> {
    [
        (filters.relationship.is_some(), "--relationship"),
        (filters.min_degree.is_some(), "--min-degree"),
        (filters.max_degree.is_some(), "--max-degree"),
        (filters.exclude_entry_points, "--exclude-entry-points"),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .map(|(_, flag)| flag)
    .collect()
}

fn fetch_code_matches(
    root: &str,
    search_text: &str,
    limit: i64,
) -> anyhow::Result<Option<CodeSearchResult>> {
    let result = with_fresh_codebase_memory_project(root, |project| {
        let result = call_codebase_memory_tool(
            "search_code",
            &tool_arguments(json!({
                "project": project.name,
                "pattern": search_text,
                "limit": limit,
                "context": 1,
            })),
            None,
        )?;
        let Ok(value) = result else {
            return Ok(None);
        };
        let record = record_value(&value);
        Ok(Some(CodeSearchResult {
            table: search_table(record),
            grep_matches: number_field(field(record, "total_grep_matches")),
        }))
    })?;
    Ok(result.flatten())
}

fn fetch_graph_matches(
    root: &str,
    search_text: &str,
    limit: i64,
    filters: &GraphSearchFilters,
) -> anyhow::Result<Option<GraphSearchResult>> {
    let result = with_fresh_codebase_memory_project(root, |project| {
        let mut args = tool_arguments(json!({ "project": project.name, "query": search_text }));
        if let Some(label) = &filters.label {
            args.insert("label".to_string(), json!(label));
        }
        if let Some(file_pattern) = &filters.file_pattern {
            args.insert("file_pattern".to_string(), json!(file_pattern.pattern));
        }
        if let Some(offset) = filters.offset {
            args.insert("offset".to_string(), json!(offset));
        }
        args.insert("limit".to_string(), json!(limit));
        let result = call_codebase_memory_tool("search_graph", &args, None)?;
        let Ok(value) = result else {
            return Ok(None);
        };
        let record = record_value(&value);
        Ok(Some(GraphSearchResult {
            table: search_table(record),
            mode: nonempty_string(field(record, "search_mode")).map(str::to_string),
        }))
    })?;
    Ok(result.flatten())
}

fn fetch_semantic_matches(
    root: &str,
    search_text: &str,
    limit: i64,
) -> anyhow::Result<Option<SearchTable>> {
    let result = with_fresh_codebase_memory_project(root, |project| {
        let result = call_codebase_memory_tool(
            "search_graph",
            &tool_arguments(json!({
                "project": project.name,
                "semantic_query": semantic_terms(search_text),
                "semantic_limit": limit,
            })),
            None,
        )?;
        let Ok(value) = result else {
            return Ok(None);
        };
        let record = record_value(&value);
        let rows = search_table(record_value(field(record, "semantic")))
            .rows
            .into_iter()
            .filter(|row| row.score.is_some_and(|score| score >= MIN_SEMANTIC_SCORE))
            .collect();
        Ok(Some(SearchTable {
            rows,
            has_more: field(record, "semantic_has_more") == &Value::Bool(true),
        }))
    })?;
    Ok(result.flatten())
}

fn search_table(record: &Map<String, Value>) -> SearchTable {
    SearchTable {
        rows: array_value(field(record, "rows"))
            .iter()
            .filter_map(search_row)
            .collect(),
        has_more: field(record, "has_more") == &Value::Bool(true),
    }
}

fn search_row(value: &Value) -> Option<SearchRow> {
    let row = record_value(value);
    let qualified_name = nonblank_string(field(row, "qn"))?;
    let (start_line, end_line) = line_span(field(row, "lines"));
    Some(SearchRow {
        name: symbol_name(qualified_name).to_string(),
        qualified_name: qualified_name.to_string(),
        label: nonempty_string(field(row, "label")).map(str::to_string),
        file_path: nonempty_string(field(row, "file")).map(str::to_string),
        start_line,
        end_line,
        score: number_field(field(row, "score")),
        context: nonempty_string(field(record_value(field(row, "context")), "context"))
            .map(str::to_string),
    })
}

/// Reads the backend's inclusive line range: `"212-219"` → `(212, 219)`; anything else is unknown.
fn line_span(value: &Value) -> (Option<f64>, Option<f64>) {
    let Some(found) = value.as_str().and_then(|text| LINE_SPAN.exec(text)) else {
        return (None, None);
    };
    let number = |group| found.group(group).map(to_number);
    (number(1), number(2))
}

fn semantic_terms(search_text: &str) -> Vec<String> {
    let terms: Vec<String> = WHITESPACE_RUN
        .split(search_text, None)
        .into_iter()
        .filter(|term| !term.is_empty())
        .take(8)
        .map(str::to_string)
        .collect();
    if terms.is_empty() {
        vec![search_text.to_string()]
    } else {
        terms
    }
}

/// Prints backend code matches and returns true, or prints nothing and returns false so the working tree answers.
pub fn print_codebase_memory_code_search(
    root: &str,
    search_text: &str,
    limit: i64,
    include_tests: bool,
) -> anyhow::Result<bool> {
    // `search_code` reads a pattern as its words in order on one line, case-sensitively, in indexed files, which are files Git tracks or would add; with no such line the call would rebuild the index only to return nothing.
    if !is_enabled() || ripgrep_rules_out_ordered_words(root, search_text) {
        return Ok(false);
    }
    let Some(result) =
        fetch_code_matches(root, search_text, backend_fetch_limit(limit, include_tests))?
    else {
        return Ok(false);
    };
    let selection = search_row_selection(&result.table.rows, include_tests);
    if selection.visible_rows.is_empty() {
        return Ok(false);
    }
    let shown = &selection.visible_rows[..slice_index(selection.visible_rows.len(), limit)];
    let mut lines = vec![format!("results: {}", shown.len())];
    lines.extend(hidden_test_lines(&selection));
    if let Some(grep_matches) = result.grep_matches {
        lines.push(format!("grep matches: {}", number_to_string(grep_matches)));
    }
    append_search_rows(
        &mut lines,
        shown,
        result.table.has_more || selection.visible_rows.len() > shown.len(),
    );
    crate::outln!("\nCodebase Memory code matches:");
    crate::outln!("{}", lines.join("\n"));
    Ok(true)
}

/// Prints backend graph matches and returns None, or prints nothing and returns why the working-tree graph answers instead.
pub fn print_codebase_memory_graph_search(
    root: &str,
    search_text: &str,
    limit: i64,
    filters: &GraphSearchFilters,
    include_tests: bool,
) -> anyhow::Result<Option<String>> {
    let structural_flags = structural_graph_flags(filters);
    if !structural_flags.is_empty() {
        return Ok(Some(format!(
            "Codebase Memory ranked graph search cannot apply {}",
            structural_flags.join(", ")
        )));
    }
    let Some(result) = fetch_graph_matches(
        root,
        search_text,
        backend_fetch_limit(limit, include_tests),
        filters,
    )?
    else {
        return Ok(Some("Codebase Memory is unavailable".to_string()));
    };
    let selection = search_row_selection(&result.table.rows, include_tests);
    let filtered_rows: Vec<&SearchRow> = selection
        .visible_rows
        .iter()
        .copied()
        .filter(|row| filters.matches_names(&row.name, &row.qualified_name))
        .collect();
    if filtered_rows.is_empty() {
        return Ok(Some(no_answer_reason(AnswerLane::Graph, &selection)));
    }
    let shown = &filtered_rows[..slice_index(filtered_rows.len(), limit)];
    let mut lines = vec![
        format!("mode: {}", result.mode.as_deref().unwrap_or("graph")),
        format!("results: {}", shown.len()),
    ];
    lines.extend(hidden_test_lines(&selection));
    let hidden_filter_rows = selection.visible_rows.len() - filtered_rows.len();
    if hidden_filter_rows > 0 {
        lines.push(format!("hidden filtered: {hidden_filter_rows}"));
    }
    append_search_rows(
        &mut lines,
        shown,
        result.table.has_more || filtered_rows.len() > shown.len(),
    );
    crate::outln!("\nCodebase Memory graph matches:");
    crate::outln!("{}", lines.join("\n"));
    Ok(None)
}

/// Prints backend semantic matches and returns None, or prints nothing and returns why the working-tree search answers instead.
pub fn print_codebase_memory_semantic_search(
    root: &str,
    search_text: &str,
    limit: i64,
    include_tests: bool,
) -> anyhow::Result<Option<String>> {
    let Some(result) =
        fetch_semantic_matches(root, search_text, backend_fetch_limit(limit, include_tests))?
    else {
        return Ok(Some("Codebase Memory is unavailable".to_string()));
    };
    let selection = search_row_selection(&result.rows, include_tests);
    if selection.visible_rows.is_empty() {
        return Ok(Some(no_answer_reason(AnswerLane::Semantic, &selection)));
    }
    let shown = &selection.visible_rows[..slice_index(selection.visible_rows.len(), limit)];
    let mut lines = vec![
        "mode: semantic".to_string(),
        format!("semantic results: {}", shown.len()),
    ];
    lines.extend(hidden_test_lines(&selection));
    append_search_rows(
        &mut lines,
        shown,
        result.has_more || selection.visible_rows.len() > shown.len(),
    );
    crate::outln!("\nCodebase Memory semantic matches:");
    crate::outln!("{}", lines.join("\n"));
    Ok(None)
}

/// Names an answer made only of hidden test rows, since `--include-tests` would show it.
fn no_answer_reason(lane: AnswerLane, selection: &SearchRowSelection) -> String {
    let lane = lane.as_str();
    if selection.visible_rows.is_empty() && !selection.all_rows.is_empty() {
        format!(
            "Codebase Memory {lane} search matched only tests, which are hidden (use --include-tests)"
        )
    } else {
        format!("Codebase Memory {lane} search returned no answer")
    }
}

fn hidden_test_lines(selection: &SearchRowSelection) -> Vec<String> {
    let hidden_rows = selection.all_rows.len() - selection.visible_rows.len();
    if hidden_rows > 0 {
        vec![format!("hidden tests: {hidden_rows} (use --include-tests)")]
    } else {
        vec![]
    }
}

fn append_search_rows(lines: &mut Vec<String>, shown: &[&SearchRow], has_more: bool) {
    lines.extend(shown.iter().map(|row| render_search_row(row)));
    if has_more {
        lines.push("- ...".to_string());
    }
}

fn search_row_selection(rows: &[SearchRow], include_tests: bool) -> SearchRowSelection<'_> {
    SearchRowSelection {
        all_rows: rows,
        visible_rows: rows
            .iter()
            .filter(|row| include_tests || !test_like_search_row(row))
            .collect(),
    }
}

fn render_search_row(row: &SearchRow) -> String {
    let location = row
        .file_path
        .as_ref()
        .map(|file_path| line_location(file_path, row.start_line, row.end_line));
    let detail: Vec<String> = [
        location,
        row.label.clone(),
        row.score
            .map(|score| format!("score={}", format_score(score))),
    ]
    .into_iter()
    .flatten()
    .collect();
    let line = if detail.is_empty() {
        format!("- {}", row.name)
    } else {
        format!("- {} ({})", row.name, detail.join(", "))
    };
    let context_line = row.context.as_deref().and_then(|context| {
        split_lines(js_trim(context))
            .into_iter()
            .find(|segment| !segment.is_empty())
    });
    match context_line {
        None => line,
        Some(context_line) => format!("{line} — {}", js_trim(context_line)),
    }
}

/// Tests the name, qualified name, and path together: `tests/test_cli.py` and `src/app.spec.ts` count, while `src/latest.ts` does not.
fn test_like_search_row(row: &SearchRow) -> bool {
    let text = [
        Some(row.name.as_str()),
        Some(row.qualified_name.as_str()),
        row.file_path.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    TEST_PATH.test(&text) || CAMEL_CASE_TEST.test(&text)
}

/// Over-fetches backend rows so default test suppression can still fill the limit.
fn backend_fetch_limit(limit: i64, include_tests: bool) -> i64 {
    if include_tests {
        limit
    } else {
        limit.max(BACKEND_SEARCH_CANDIDATE_LIMIT)
    }
}

/// Rounds to three decimals and drops trailing zeros: `0.5` → `0.5`, `0.123456` → `0.123`, `1` → `1`.
fn format_score(value: f64) -> String {
    let fixed = to_fixed(value, 3);
    let trimmed = fixed.trim_end_matches('0');
    trimmed.strip_suffix('.').unwrap_or(trimmed).to_string()
}
