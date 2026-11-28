//! `backend` diagnostics and the `index` refresh. Every command rebuilds the project index first, prints compact text unless `--json`, and appends the backend's failure reason on error.

use std::sync::LazyLock;

use clap::{ArgMatches, Command};
use serde_json::{Map, Value};

use super::options::{
    add_project_root_argument, command_root, flag_option, integer_option, new_command,
    string_option, string_values, value_option, variadic_argument,
};
use super::output::json_line;
use crate::codebase_memory::{
    CodebaseMemoryChangeOptions, CodebaseMemoryStatusResult, codebase_memory_changes,
    codebase_memory_failure_reason, codebase_memory_index, codebase_memory_projects,
    codebase_memory_query, codebase_memory_schema, codebase_memory_status, is_permission_denial,
    symbol_name,
};
use crate::json_utils::{
    array_value, field, nonempty_string, number_field, number_value, record_value,
};
use crate::number_utils::{number_to_string, to_fixed};
use crate::path_utils::canonical_path;
use crate::regex_utils::JsRegex;
use crate::text_utils::{js_trim, unique_strings};

static MUTATING_CYPHER: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"\b(CREATE|MERGE|DELETE|DETACH|SET|REMOVE|DROP|LOAD\s+CSV)\b",
        "i",
    )
});
// A `test/.work/` directory with either slash anywhere in a path: `/repo/test/.work/case` matches, `/repo/test/.workspace/` does not.
static TEST_WORK_ROOT: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"[/\\]test[/\\]\.work[/\\]", ""));

pub fn add_backend_parsers(program: Command) -> Command {
    let backend = new_command("backend")
        .about("Inspect the Codebase Memory backend used by Codemap.")
        // `backend` has no action of its own, so without a subcommand it prints its help to stderr and exits 2.
        .arg_required_else_help(true)
        .subcommand_required(true);

    let backend_projects =
        new_command("projects").about("Index this root, then list Codebase Memory projects.");
    let backend_status =
        new_command("status").about("Index first, then print Codebase Memory backend status.");
    let backend_schema =
        new_command("schema").about("Index first, then print Codebase Memory graph schema.");
    let backend_query = new_command("query")
        .about("Run a read-oriented Codebase Memory Cypher query.")
        .arg(variadic_argument("query", true, "Cypher query text."))
        .arg(integer_option(
            "maxRows",
            "max-rows",
            "Maximum rows returned by Codebase Memory.",
        ))
        .arg(flag_option("json", "json", "Print raw JSON output."));
    let backend_changes = new_command("changes")
        .about("Run Codebase Memory changed-code impact analysis.")
        .arg(value_option(
            "scope",
            "scope",
            "scope",
            "Optional project scope for change analysis.",
        ))
        .arg(integer_option("depth", "depth", "Impact trace depth."))
        .arg(
            value_option("baseBranch", "base-branch", "branch", "Git base branch.")
                .default_value("main"),
        )
        .arg(value_option(
            "since",
            "since",
            "ref",
            "Git ref or date to compare from.",
        ))
        .arg(flag_option("json", "json", "Print raw JSON output."));

    program.subcommand(
        backend
            .subcommand(add_project_root_argument(backend_projects))
            .subcommand(add_project_root_argument(backend_status))
            .subcommand(add_project_root_argument(backend_schema))
            .subcommand(add_project_root_argument(backend_query))
            .subcommand(add_project_root_argument(backend_changes)),
    )
}

pub fn add_index_parser(program: Command) -> Command {
    let index = new_command("index").about("Refresh Codebase Memory and print index timing.");
    program.subcommand(add_project_root_argument(index))
}

pub fn backend_projects_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    if let Some(result) = codebase_memory_projects(&root)? {
        crate::outln!("{}", render_backend_projects(&result, &root));
        return Ok(0);
    }
    crate::outln!(
        "{}",
        backend_failure_message(&root, "Could not read Codebase Memory projects.")
    );
    Ok(1)
}

pub fn backend_status_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    if let Some(result) = codebase_memory_status(&root)? {
        crate::outln!("{}", render_backend_status(&result));
        return Ok(0);
    }
    crate::outln!(
        "{}",
        backend_failure_message(&root, "Could not read Codebase Memory status.")
    );
    Ok(1)
}

pub fn backend_schema_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    if let Some(result) = codebase_memory_schema(&root)? {
        crate::outln!("{}", render_backend_schema(&result));
        return Ok(0);
    }
    crate::outln!(
        "{}",
        backend_failure_message(&root, "Could not read Codebase Memory schema.")
    );
    Ok(1)
}

pub fn backend_query_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let joined = string_values(matches, "query").join(" ");
    let query_text = js_trim(&joined);
    if query_text.is_empty() {
        crate::outln!("Backend query requires Cypher text.");
        return Ok(2);
    }
    if mutates_graph(query_text) {
        crate::outln!(
            "Backend query accepts read-oriented Cypher only; refusing a mutating graph query."
        );
        return Ok(2);
    }
    let root = command_root(matches, ancestors)?;
    let max_rows = matches.get_one::<i64>("maxRows").copied();
    if let Some(result) = codebase_memory_query(&root, query_text, max_rows)? {
        if matches.get_flag("json") {
            json_line(&result)?;
        } else {
            crate::outln!("{}", render_query_rows(&result));
        }
        return Ok(0);
    }
    crate::outln!(
        "{}",
        backend_failure_message(&root, "Could not run Codebase Memory query.")
    );
    Ok(1)
}

pub fn backend_changes_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    let options = CodebaseMemoryChangeOptions {
        scope: string_option(matches, "scope"),
        depth: matches.get_one::<i64>("depth").copied(),
        base_branch: matches
            .get_one::<String>("baseBranch")
            .expect("--base-branch has a default")
            .clone(),
        since: string_option(matches, "since"),
    };
    if let Some(result) = codebase_memory_changes(&root, &options)? {
        if matches.get_flag("json") {
            json_line(&result)?;
        } else {
            crate::outln!("{}", render_backend_changes(&result));
        }
        return Ok(0);
    }
    crate::outln!(
        "{}",
        backend_failure_message(&root, "Could not read Codebase Memory change impact.")
    );
    Ok(1)
}

pub fn index_action(matches: &ArgMatches, ancestors: &[Option<String>]) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    if let Some(result) = codebase_memory_index(&root)? {
        let elapsed = if result.elapsed_ms < 1000.0 {
            format!("{} ms", to_fixed(result.elapsed_ms, 1))
        } else {
            format!("{} s", to_fixed(result.elapsed_ms / 1000.0, 2))
        };
        crate::outln!(
            "{}",
            [
                "Codebase Memory refresh complete".to_string(),
                format!("elapsed: {elapsed}"),
                render_backend_status(&result.status),
            ]
            .join("\n")
        );
        return Ok(0);
    }
    crate::outln!(
        "{}",
        backend_failure_message(&root, "Could not refresh Codebase Memory.")
    );
    Ok(1)
}

fn backend_failure_message(root: &str, summary: &str) -> String {
    let mut lines = vec![summary.to_string()];
    if let Some(reason) = codebase_memory_failure_reason(root) {
        lines.extend(backend_reason_lines(&reason));
    }
    lines.join("\n")
}

/// The reason a backend operation failed, followed by the sandbox remedy when the system denied the backend a file or socket.
pub fn backend_reason_lines(reason: &str) -> Vec<String> {
    let mut lines = vec![format!("reason: {reason}")];
    if is_permission_denial(reason) {
        lines.push("The system denied the backend a file or socket it needs; inside an agent's command sandbox, rerun codemap outside the sandbox.".to_string());
    }
    lines
}

/// Keyword screen, not a Cypher parse: a keyword anywhere, even inside a string literal such as `'create'`, refuses the query.
fn mutates_graph(query: &str) -> bool {
    MUTATING_CYPHER.test(query)
}

fn render_backend_status(result: &CodebaseMemoryStatusResult) -> String {
    let mut lines = vec![
        format!("Codebase Memory index: {}", result.project_name),
        format!("status: {}", result.status.as_str()),
        format!("nodes: {}", count_text(result.nodes)),
        format!("edges: {}", count_text(result.edges)),
    ];
    if let (Some(node_labels), Some(edge_types)) =
        (result.schema_node_labels, result.schema_edge_types)
    {
        lines.push(format!(
            "schema: {node_labels} node labels, {edge_types} edge types"
        ));
    }
    lines.join("\n")
}

fn count_text(count: Option<f64>) -> String {
    count.map_or_else(|| "unknown".to_string(), number_to_string)
}

/// Lists the active root first and hides projects rooted in a `test/.work/` directory, counting them as hidden work.
fn render_backend_projects(records: &[Map<String, Value>], current_root: &str) -> String {
    let projects: Vec<BackendProject> = records.iter().filter_map(project_record).collect();
    let current_root_path = canonical_path(current_root);
    let current_index = projects.iter().position(|project| {
        project
            .root
            .as_deref()
            .is_some_and(|root| canonical_path(root) == current_root_path)
    });
    let other_projects: Vec<&BackendProject> = projects
        .iter()
        .enumerate()
        .filter(|(index, project)| {
            Some(*index) != current_index
                && project
                    .root
                    .as_deref()
                    .is_none_or(|root| !TEST_WORK_ROOT.test(root))
        })
        .map(|(_, project)| project)
        .collect();
    let hidden_work = projects.len() - other_projects.len() - usize::from(current_index.is_some());
    let mut lines = vec![format!(
        "Codebase Memory projects: {}{}",
        projects.len(),
        if hidden_work > 0 {
            format!(" (hidden work: {hidden_work})")
        } else {
            String::new()
        }
    )];
    if let Some(index) = current_index {
        lines.push(format!("current: {}", project_row(&projects[index])));
    }
    if !other_projects.is_empty() {
        lines.push("other projects:".to_string());
        lines.extend(
            other_projects
                .iter()
                .map(|project| format!("- {}", project_row(project))),
        );
    }
    lines.join("\n")
}

struct BackendProject {
    name: String,
    root: Option<String>,
    nodes: Option<f64>,
    edges: Option<f64>,
}

fn project_record(project: &Map<String, Value>) -> Option<BackendProject> {
    let name = nonempty_string(field(project, "name"))?;
    Some(BackendProject {
        name: name.to_string(),
        root: nonempty_string(field(project, "root_path")).map(str::to_string),
        nodes: number_field(field(project, "nodes")),
        edges: number_field(field(project, "edges")),
    })
}

fn project_row(project: &BackendProject) -> String {
    let detail: Vec<String> = [
        project.root.clone(),
        project
            .nodes
            .map(|nodes| format!("nodes={}", number_to_string(nodes))),
        project
            .edges
            .map(|edges| format!("edges={}", number_to_string(edges))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if detail.is_empty() {
        project.name.clone()
    } else {
        format!("{} ({})", project.name, detail.join(", "))
    }
}

fn render_backend_schema(value: &Value) -> String {
    let record = record_value(value);
    let node_labels = array_value(field(record, "node_labels"));
    let edge_types = array_value(field(record, "edge_types"));
    let mut lines = vec![format!(
        "Codebase Memory schema: {} node labels, {} edge types",
        node_labels.len(),
        edge_types.len()
    )];
    lines.extend(
        node_labels
            .iter()
            .map(|item| format!("- node: {}", schema_row(item))),
    );
    lines.extend(
        edge_types
            .iter()
            .map(|item| format!("- edge: {}", schema_row(item))),
    );
    lines.join("\n")
}

fn schema_row(value: &Value) -> String {
    if let Value::String(text) = value {
        return text.clone();
    }
    let record = record_value(value);
    let name = nonempty_string(field(record, "label"))
        .or_else(|| nonempty_string(field(record, "type")))
        .unwrap_or("unknown");
    match number_field(field(record, "count")) {
        None => name.to_string(),
        Some(count) => format!("{name} ({})", number_to_string(count)),
    }
}

fn render_query_rows(value: &Value) -> String {
    let record = record_value(value);
    let rows = if array_value(field(record, "rows")).is_empty() {
        array_value(field(record, "results"))
    } else {
        array_value(field(record, "rows"))
    };
    let total = number_field(field(record, "total")).unwrap_or(rows.len() as f64);
    let rendered_rows = unique_strings(&rows.iter().map(row_value_text).collect::<Vec<String>>());
    let hidden_duplicates = rows.len() - rendered_rows.len();
    let mut lines = vec![format!(
        "Codebase Memory query rows: {}{}",
        number_to_string(total),
        if hidden_duplicates > 0 {
            format!(" (hidden duplicates: {hidden_duplicates})")
        } else {
            String::new()
        }
    )];
    lines.extend(rendered_rows.iter().map(|row| format!("- {row}")));
    if rendered_rows.is_empty() {
        lines.push("  none".to_string());
    }
    lines.join("\n")
}

/// Joins cells with ` | ` and decodes JSON-encoded string cells: `["run", '["src/a.ts"]']` → `run | src/a.ts`.
fn row_value_text(value: &Value) -> String {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => return scalar_row_text(value),
        _ => {}
    }
    match array_value(value) {
        [single] => row_value_text(single),
        values if values.len() > 1 => values
            .iter()
            .map(row_value_text)
            .collect::<Vec<_>>()
            .join(" | "),
        _ => value.to_string(),
    }
}

fn scalar_row_text(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text,
        Value::Number(_) => return number_to_string(number_value(value)),
        other => return other.to_string(),
    };
    let trimmed = js_trim(text);
    if !trimmed.starts_with('[') && !trimmed.starts_with('{') {
        return text.clone();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(parsed) => row_value_text(&parsed),
        Err(_) => text.clone(),
    }
}

fn render_backend_changes(value: &Value) -> String {
    let record = record_value(value);
    let mut lines = vec!["Codebase Memory changed-code impact:".to_string()];
    let changed_files: Vec<&str> = array_value(field(record, "changed_files"))
        .iter()
        .filter_map(Value::as_str)
        .filter(|item| !item.is_empty())
        .collect();
    let impacted_symbols = array_value(field(record, "impacted"));
    if changed_files.is_empty() && impacted_symbols.is_empty() {
        lines.push("none".to_string());
        return lines.join("\n");
    }
    if !changed_files.is_empty() {
        lines.push(format!(
            "changed files: {}",
            number_to_string(
                number_field(field(record, "changed_total")).unwrap_or(changed_files.len() as f64)
            )
        ));
        append_rows(&mut lines, &changed_files, |item| item.to_string());
        if field(record, "changed_has_more") == &Value::Bool(true) {
            lines.push("- ...".to_string());
        }
    }
    if !impacted_symbols.is_empty() {
        lines.push(format!(
            "impacted symbols: {}",
            number_to_string(
                number_field(field(record, "impacted_total"))
                    .unwrap_or(impacted_symbols.len() as f64)
            )
        ));
        append_rows(&mut lines, impacted_symbols, symbol_impact_row);
        if field(record, "impacted_has_more") == &Value::Bool(true) {
            lines.push("- ...".to_string());
        }
    }
    lines.join("\n")
}

fn append_rows<T>(lines: &mut Vec<String>, rows: &[T], render: impl Fn(&T) -> String) {
    for row in rows {
        lines.push(format!("- {}", render(row)));
    }
}

fn symbol_impact_row(value: &Value) -> String {
    let record = record_value(value);
    let name = match nonempty_string(field(record, "qn")) {
        None => value.to_string(),
        Some(qualified_name) => symbol_name(qualified_name).to_string(),
    };
    let detail: Vec<&str> = [
        nonempty_string(field(record, "label")),
        nonempty_string(field(record, "file")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if detail.is_empty() {
        name
    } else {
        format!("{name} ({})", detail.join(", "))
    }
}
