//! Extracts Python measurements, imports, declarations, and call sites from one file's ast-grep matches. Each rule names one fact, and ownership comes from byte-range nesting.

use std::sync::LazyLock;

use serde_json::{Value, json};

use crate::ast_grep::{AstGrepMatch, AstGrepRule, ancestor, descendants, kinds, spread};
use crate::path_utils::extname;
use crate::regex_utils::JsRegex;
use crate::text_utils::{utf16_len, utf16_slice};

use super::metrics::{
    ClassSpan, FileMetrics, FunctionSpan, PythonImport, SourceCall, add_sample,
    add_variable_definition, create_file_metrics, definition_identifier, source_line_count,
    span_lines,
};
use super::path_policy::is_entrypoint_basename;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Function,
    Class,
}

struct DefinitionScope {
    name: String,
    kind: ScopeKind,
    end: usize,
    body_start: usize,
}

const DESTRUCTURING_PATTERNS: [&str; 4] = [
    "pattern_list",
    "tuple_pattern",
    "list_pattern",
    "list_splat_pattern",
];
// Destructuring deeper than this many nested patterns, as in `(a, (b, (c, (d, (e,))))) = x`, loses its innermost names.
const DESTRUCTURING_DEPTH: usize = 4;
// Every expression kind the grammar allows in a class's argument list except keyword arguments and comments, which name no base.
const BASE_KINDS: [&str; 33] = [
    "identifier",
    "attribute",
    "subscript",
    "call",
    "string",
    "concatenated_string",
    "integer",
    "float",
    "true",
    "false",
    "none",
    "ellipsis",
    "binary_operator",
    "unary_operator",
    "not_operator",
    "boolean_operator",
    "comparison_operator",
    "conditional_expression",
    "lambda",
    "named_expression",
    "await",
    "list",
    "list_comprehension",
    "dictionary",
    "dictionary_comprehension",
    "set",
    "set_comprehension",
    "tuple",
    "parenthesized_expression",
    "generator_expression",
    "list_splat",
    "dictionary_splat",
    "parenthesized_list_splat",
];

static IMPORT_PARENT: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "any": [{ "inside": { "kind": "import_statement" } }, { "inside": { "kind": "import_from_statement" } }],
    })
});
static ASSIGNMENT: LazyLock<Value> = LazyLock::new(
    || json!({ "any": [{ "kind": "assignment" }, { "kind": "augmented_assignment" }] }),
);

static LEADING_DOTS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\.+", ""));
/// `__name__` compared with a quoted `__main__` in either order, the two quotes matching: `'__main__' == __name__` matches, `__name__ == "__main__'` does not.
static MAIN_GUARD: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r#"^(?:__name__\s*==\s*(["'])__main__\1|(["'])__main__\2\s*==\s*__name__)$"#,
        "",
    )
});
/// A string literal's letter prefix and opening quote, triple quotes tried first: `rb'''x'''` → prefix `rb`, quote `'''`.
static STRING_QUOTES: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r#"^([A-Za-z]*)("""|'''|"|')"#, ""));
static BYTES_OR_FORMAT_PREFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("[bf]", "i"));

/// Matches an identifier bound by an assignment target, directly or through up to `DESTRUCTURING_DEPTH` nested patterns.
fn binding_target() -> Value {
    let mut target = json!({ "inside": spread(&ASSIGNMENT, json!({ "field": "left" })) });
    let mut levels = vec![target.clone()];
    for _ in 0..DESTRUCTURING_DEPTH {
        target =
            json!({ "inside": spread(&json!({ "any": kinds(&DESTRUCTURING_PATTERNS) }), target) });
        levels.push(target.clone());
    }
    json!({ "any": levels })
}

pub static PYTHON_SCAN_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    let rules: Vec<(&str, Value)> = vec![
        ("import", json!({ "kind": "import_statement" })),
        (
            "import_from",
            json!({ "kind": "import_from_statement", "has": { "field": "module_name", "pattern": "$NAME" } }),
        ),
        (
            "import_name",
            json!({
                "kind": "dotted_name",
                "all": [
                    *IMPORT_PARENT,
                    { "not": { "inside": { "kind": "import_from_statement", "field": "module_name" } } },
                ],
            }),
        ),
        (
            "import_alias",
            json!({
                "kind": "aliased_import",
                "all": [*IMPORT_PARENT, { "has": { "field": "name", "pattern": "$NAME" } }],
            }),
        ),
        (
            "import_wildcard",
            json!({ "kind": "wildcard_import", "inside": { "kind": "import_from_statement" } }),
        ),
        (
            "function",
            json!({ "kind": "function_definition", "has": { "field": "name", "pattern": "$NAME" } }),
        ),
        (
            "parameters",
            json!({ "kind": "parameters", "inside": { "kind": "function_definition", "field": "parameters" } }),
        ),
        (
            "return_type",
            json!({ "kind": "type", "inside": { "kind": "function_definition", "field": "return_type" } }),
        ),
        (
            "class",
            json!({ "kind": "class_definition", "has": { "field": "name", "pattern": "$NAME" } }),
        ),
        (
            "base",
            json!({
                "any": kinds(&BASE_KINDS),
                "inside": {
                    "kind": "argument_list",
                    "inside": { "kind": "class_definition", "field": "superclasses" },
                },
            }),
        ),
        (
            "decorator",
            json!({ "kind": "decorator", "inside": { "kind": "decorated_definition" } }),
        ),
        ("assignment", ASSIGNMENT.clone()),
        (
            "binder",
            spread(&json!({ "kind": "identifier" }), binding_target()),
        ),
        (
            "export_name",
            json!({
                "kind": "string",
                "inside": {
                    "any": [{ "kind": "list" }, { "kind": "tuple" }, { "kind": "set" }],
                    "inside": spread(
                        &ASSIGNMENT,
                        json!({ "field": "right", "has": { "field": "left", "regex": "^__all__$" } }),
                    ),
                },
            }),
        ),
        (
            "callee",
            json!({ "kind": "identifier", "inside": { "kind": "call", "field": "function" } }),
        ),
        (
            "callee_attribute",
            json!({
                "kind": "attribute",
                "inside": { "kind": "call", "field": "function" },
                "has": { "field": "attribute", "pattern": "$NAME" },
            }),
        ),
        (
            "main_guard",
            json!({ "kind": "comparison_operator", "regex": "__main__" }),
        ),
    ];
    rules
        .into_iter()
        .map(|(id, rule)| AstGrepRule::new(format!("python.{id}"), "python", rule))
        .collect()
});

/// The rules `collect_import` reads, for a scan that needs each file's imports alone.
pub static PYTHON_IMPORT_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    PYTHON_SCAN_RULES
        .iter()
        .filter(|rule| {
            [
                "python.import",
                "python.import_from",
                "python.import_name",
                "python.import_alias",
                "python.import_wildcard",
            ]
            .contains(&rule.id.as_str())
        })
        .cloned()
        .collect()
});

/// Builds one file's record from its source and the matches of `PYTHON_SCAN_RULES`.
pub fn python_file_metrics(
    file_path: &str,
    rel_path: &str,
    source: &str,
    matches: &[AstGrepMatch],
) -> FileMetrics {
    let mut metrics = create_file_metrics(file_path, rel_path, &extname(file_path));
    metrics.lines = source_line_count(source);
    metrics.entrypoint_hint = is_entrypoint_basename(file_path);
    // Matches arrive in source preorder, so an open-range stack gives each match its enclosing definitions.
    let mut scopes: Vec<DefinitionScope> = vec![];
    for (index, found) in matches.iter().enumerate() {
        while scopes.last().is_some_and(|scope| found.start >= scope.end) {
            scopes.pop();
        }
        match found.rule.as_str() {
            "python.import" | "python.import_from" => collect_import(&mut metrics, matches, index),
            "python.function" => {
                let name = &found.name;
                metrics.function_names.push(name.clone());
                let qualified: Vec<&str> = scopes
                    .iter()
                    .map(|scope| scope.name.as_str())
                    .chain([name.as_str()])
                    .collect();
                metrics.function_spans.push(FunctionSpan {
                    name: name.clone(),
                    identifier: definition_identifier(rel_path, &qualified.join(".")),
                    span: span_lines(found),
                    start_line: found.start_line + 1,
                });
                if scopes.is_empty() {
                    metrics.defines += 1;
                }
                scopes.push(DefinitionScope {
                    name: name.clone(),
                    kind: ScopeKind::Function,
                    end: found.end,
                    // Parameter defaults and the return annotation run before the body, so calls there belong to an outer function.
                    body_start: found
                        .children
                        .iter()
                        .map(|&child| &matches[child])
                        .filter(|child| {
                            child.rule == "python.parameters" || child.rule == "python.return_type"
                        })
                        .map(|child| child.end)
                        .fold(found.start, usize::max),
                });
                add_sample(&mut metrics.samples, name);
            }
            "python.class" => {
                let name = &found.name;
                metrics.defines += 1;
                metrics.class_spans.push(ClassSpan {
                    name: name.clone(),
                    span: span_lines(found),
                    start_line: found.start_line + 1,
                });
                for &child in &found.children {
                    let base = &matches[child];
                    if base.rule == "python.base" {
                        metrics.inherits += 1;
                        add_sample(&mut metrics.samples, &base.text);
                    }
                }
                scopes.push(DefinitionScope {
                    name: name.clone(),
                    kind: ScopeKind::Class,
                    end: found.end,
                    body_start: found.end,
                });
                add_sample(&mut metrics.samples, name);
            }
            "python.decorator" => metrics.decorators += 1,
            "python.assignment" => {
                let names: Vec<String> = owned_by(matches, index, "python.binder")
                    .into_iter()
                    .map(|binder| matches[binder].text.clone())
                    .collect();
                metrics.variable_names.extend(names.iter().cloned());
                if scopes.is_empty() {
                    for name in &names {
                        add_variable_definition(
                            &mut metrics,
                            rel_path,
                            name,
                            found.start_line + 1,
                            true,
                        );
                    }
                }
                let exported = literal_export_names(matches, index);
                metrics.exported_names.extend(exported);
            }
            "python.callee" | "python.callee_attribute" => {
                let owner = scopes.iter().rev().find(|scope| {
                    scope.kind == ScopeKind::Function
                        && scope.body_start <= found.start
                        && scope.end >= found.end
                });
                let callee = if found.rule == "python.callee" {
                    &found.text
                } else {
                    &found.name
                };
                if let Some(owner) = owner {
                    metrics.call_sites.push(SourceCall {
                        caller: owner.name.clone(),
                        callee: callee.clone(),
                        line_number: found.start_line + 1,
                    });
                }
            }
            "python.main_guard" => {
                metrics.entrypoint_hint = metrics.entrypoint_hint || MAIN_GUARD.test(&found.text);
            }
            _ => {}
        }
    }
    metrics
}

/// Preserves import names and relative levels before project-specific module resolution: the module of `from ..pkg.mod import x` records level 2 and module `pkg.mod`.
fn collect_import(metrics: &mut FileMetrics, matches: &[AstGrepMatch], statement: usize) {
    let statement = &matches[statement];
    let mut names: Vec<String> = vec![];
    for &child in &statement.children {
        let child = &matches[child];
        match child.rule.as_str() {
            "python.import_name" => names.push(child.text.clone()),
            "python.import_alias" => names.push(child.name.clone()),
            "python.import_wildcard" => names.push("*".to_string()),
            _ => {}
        }
    }
    let record = if statement.rule == "python.import" {
        metrics.python_import_targets.extend(names.iter().cloned());
        PythonImport::Import { names }
    } else {
        let raw = &statement.name;
        let level = LEADING_DOTS
            .exec(raw)
            .map_or(0, |dots| utf16_len(dots.as_str()));
        for name in &names {
            let target = if raw.is_empty() { name } else { raw };
            metrics.python_import_targets.push(target.clone());
            if level > 0 {
                metrics.imports_local += 1;
                add_sample(&mut metrics.samples, target);
            }
        }
        PythonImport::From {
            level,
            module: utf16_slice(raw, level as isize, None),
            names,
        }
    };
    metrics.python_imports.push(record);
}

/// Matches of `rule` whose nearest enclosing assignment is `assignment`, so a chained or nested assignment keeps its own names.
fn owned_by(matches: &[AstGrepMatch], assignment: usize, rule: &str) -> Vec<usize> {
    descendants(matches, assignment, &[rule])
        .into_iter()
        .filter(|&found| ancestor(matches, found, &["python.assignment"]) == Some(assignment))
        .collect()
}

/// Reads static `__all__` members without evaluating expressions: each string loses its prefix and quotes, as in `r"name"` → `name`, and a bytes or f-string is skipped.
fn literal_export_names(matches: &[AstGrepMatch], assignment: usize) -> Vec<String> {
    let mut names = vec![];
    for item in owned_by(matches, assignment, "python.export_name") {
        let text = &matches[item].text;
        let Some(quotes) = STRING_QUOTES.exec(text) else {
            continue;
        };
        let prefix = quotes.group(1).unwrap_or_default();
        let quote = quotes.group(2).unwrap_or_default();
        if !BYTES_OR_FORMAT_PREFIX.test(prefix) && text.ends_with(quote) {
            names.push(utf16_slice(
                text,
                utf16_len(quotes.as_str()) as isize,
                Some(-(utf16_len(quote) as isize)),
            ));
        }
    }
    names
}
