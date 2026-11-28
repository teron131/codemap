//! Builds Python documentation reports from one file's ast-grep matches without evaluating inspected source.

use std::sync::LazyLock;

use serde_json::{Value, json};

use crate::ast_grep::{AstGrepMatch, AstGrepRule, kinds};
use crate::regex_utils::JsRegex;
use crate::text_utils::{js_trim, js_trim_end, utf16_len, utf16_slice};

use super::models::{ClassReport, FileReport, FunctionReport};

static DEFAULT_ASSIGNMENT: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\s*=\s*", ""));
/// A string literal's letter prefix and opening quote, triple quotes tried first: `rb'''x'''` → prefix `rb`, quote `'''`.
static STRING_QUOTES: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r#"^([A-Za-z]*)("""|'''|"|')"#, ""));
static PLAIN_STRING_PREFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("^[ru]?$", "i"));
static CRLF: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\r\n", "g"));
static LEADING_INDENT: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^[ \t]*", ""));

pub static PYTHON_DOCSTRING_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    let definition =
        json!({ "any": [{ "kind": "function_definition" }, { "kind": "class_definition" }] });
    let parameter_parent = json!({ "kind": "parameters", "inside": { "kind": "function_definition", "field": "parameters" } });
    let mut docstring_parent = definition.clone();
    docstring_parent["field"] = json!("body");
    let rules: Vec<(&str, Value, Option<Value>)> = vec![
        // Error recovery can insert a missing token without an ERROR node. A missing named token is a zero-width node, and a missing closing bracket leaves its bracketed node unclosed; other missing anonymous tokens, such as `:`, go unnoticed because kind matchers cannot name them.
        (
            "invalid",
            json!({
                "any": [
                    { "kind": "ERROR" },
                    {
                        "any": kinds(&["block", "identifier", "string_start", "string_end"]),
                        "regex": "^$",
                    },
                    {
                        "any": kinds(&[
                            "parameters",
                            "argument_list",
                            "parenthesized_expression",
                            "generator_expression",
                            "tuple",
                            "list",
                            "list_comprehension",
                            "subscript",
                            "dictionary",
                            "dictionary_comprehension",
                            "set",
                            "set_comprehension",
                        ]),
                        "not": { "regex": r"[)\]}]$" },
                    },
                ],
            }),
            None,
        ),
        (
            "function",
            json!({ "kind": "function_definition", "has": { "field": "name", "pattern": "$NAME" } }),
            None,
        ),
        (
            "class",
            json!({ "kind": "class_definition", "has": { "field": "name", "pattern": "$NAME" } }),
            None,
        ),
        (
            "parameter",
            json!({
                "any": kinds(&[
                    "identifier",
                    "list_splat_pattern",
                    "dictionary_splat_pattern",
                    "keyword_separator",
                    "positional_separator",
                    "tuple_pattern",
                ]),
                "inside": parameter_parent,
            }),
            None,
        ),
        (
            "typed_parameter",
            json!({ "kind": "typed_parameter", "inside": parameter_parent }),
            None,
        ),
        (
            "default_parameter",
            json!({ "kind": "default_parameter", "inside": parameter_parent }),
            None,
        ),
        (
            "typed_default_parameter",
            json!({ "kind": "typed_default_parameter", "inside": parameter_parent }),
            None,
        ),
        (
            "parameter_name",
            json!({
                "any": [
                    {
                        "any": kinds(&["identifier", "list_splat_pattern", "dictionary_splat_pattern"]),
                        "inside": { "kind": "typed_parameter" },
                    },
                    {
                        "kind": "identifier",
                        "inside": {
                            "any": [{ "kind": "default_parameter" }, { "kind": "typed_default_parameter" }],
                            "field": "name",
                        },
                    },
                ],
            }),
            None,
        ),
        (
            "parameter_type",
            json!({
                "kind": "type",
                "inside": {
                    "any": [{ "kind": "typed_parameter" }, { "kind": "typed_default_parameter" }],
                    "field": "type",
                },
            }),
            None,
        ),
        (
            "return_type",
            json!({ "kind": "type", "inside": { "kind": "function_definition", "field": "return_type" } }),
            None,
        ),
        (
            "docstring_part",
            json!({
                "kind": "string",
                "any": [
                    { "inside": { "matches": "docstring_statement" } },
                    { "inside": { "kind": "concatenated_string", "inside": { "matches": "docstring_statement" } } },
                ],
            }),
            Some(json!({
                "docstring_statement": {
                    "kind": "expression_statement",
                    // A named non-comment predecessor rules out a docstring immediately. Counting filtered siblings instead rescans the entire body for every attribute string.
                    "all": [
                        { "not": { "follows": { "all": [{ "pattern": "$_" }, { "not": { "kind": "comment" } }], "stopBy": "end" } } },
                        { "not": { "has": { "nthChild": 2 } } },
                    ],
                    "any": [
                        { "inside": { "kind": "block", "inside": docstring_parent } },
                        { "inside": { "kind": "module" } },
                    ],
                },
            })),
        ),
    ];
    rules
        .into_iter()
        .map(|(id, rule, utils)| AstGrepRule {
            utils,
            ..AstGrepRule::new(format!("pydoc.{id}"), "python", rule)
        })
        .collect()
});

/// Reports parser recovery explicitly instead of presenting incomplete documentation as complete.
pub fn python_file_report(report: FileReport, matches: &[AstGrepMatch]) -> FileReport {
    if matches.iter().any(|found| found.rule == "pydoc.invalid") {
        return FileReport {
            parse_error: Some("invalid syntax".to_string()),
            ..report
        };
    }
    let top_level: Vec<usize> = (0..matches.len())
        .filter(|&index| matches[index].parent.is_none())
        .collect();
    FileReport {
        file_docstring: docstring(matches, &top_level),
        functions: top_level
            .iter()
            .filter(|&&index| matches[index].rule == "pydoc.function")
            .map(|&index| function_report(matches, index))
            .collect(),
        classes: top_level
            .iter()
            .filter(|&&index| matches[index].rule == "pydoc.class")
            .map(|&index| class_report(matches, index))
            .collect(),
        ..report
    }
}

/// Definitions nest by range, which keeps declaration ownership tied to syntax parents, including decorated and conditionally defined members.
fn function_report(matches: &[AstGrepMatch], index: usize) -> FunctionReport {
    let definition = &matches[index];
    let children = &definition.children;
    let inputs = children
        .iter()
        .filter_map(|&child| format_parameter(matches, child))
        .collect::<Vec<_>>()
        .join(", ");
    FunctionReport {
        name: definition.name.clone(),
        line: definition.start_line + 1,
        inputs: if inputs.is_empty() {
            "none".to_string()
        } else {
            inputs
        },
        outputs: children
            .iter()
            .find(|&&child| matches[child].rule == "pydoc.return_type")
            .map_or_else(
                || "unannotated".to_string(),
                |&child| matches[child].text.clone(),
            ),
        docstring: docstring(matches, children),
        nested_functions: children
            .iter()
            .filter(|&&child| matches[child].rule == "pydoc.function")
            .map(|&child| function_report(matches, child))
            .collect(),
    }
}

fn class_report(matches: &[AstGrepMatch], index: usize) -> ClassReport {
    let definition = &matches[index];
    let children = &definition.children;
    ClassReport {
        name: definition.name.clone(),
        line: definition.start_line + 1,
        docstring: docstring(matches, children),
        methods: children
            .iter()
            .filter(|&&child| matches[child].rule == "pydoc.function")
            .map(|&child| function_report(matches, child))
            .collect(),
        nested_classes: children
            .iter()
            .filter(|&&child| matches[child].rule == "pydoc.class")
            .map(|&child| class_report(matches, child))
            .collect(),
    }
}

/// Formats syntax fields separately so annotation and default delimiters cannot be mistaken for argument separators; `None` for a match that is not a parameter.
fn format_parameter(matches: &[AstGrepMatch], index: usize) -> Option<String> {
    let parameter = &matches[index];
    let part = |rule: &str| {
        parameter
            .children
            .iter()
            .map(|&child| &matches[child])
            .find(|child| child.rule == rule)
    };
    fn text(found: Option<&AstGrepMatch>) -> &str {
        found.map_or("", |found| found.text.as_str())
    }
    match parameter.rule.as_str() {
        "pydoc.parameter" => Some(parameter.text.clone()),
        "pydoc.typed_parameter" => Some(format!(
            "{}: {}",
            text(part("pydoc.parameter_name")),
            text(part("pydoc.parameter_type"))
        )),
        "pydoc.default_parameter" => {
            let name = part("pydoc.parameter_name");
            Some(format!(
                "{} = {}",
                text(name),
                default_value(parameter, name)
            ))
        }
        "pydoc.typed_default_parameter" => {
            let annotation = part("pydoc.parameter_type");
            Some(format!(
                "{}: {} = {}",
                text(part("pydoc.parameter_name")),
                text(annotation),
                default_value(parameter, annotation)
            ))
        }
        _ => None,
    }
}

/// The default is the parameter's text after the part before `=`: `a: int = 1` with the annotation `int` → `1`. Offsets are bytes, so the slice runs on UTF-8.
fn default_value(parameter: &AstGrepMatch, before: Option<&AstGrepMatch>) -> String {
    let offset = before.map_or(parameter.start, |before| before.end) - parameter.start;
    let bytes = parameter.text.as_bytes();
    let tail = String::from_utf8_lossy(&bytes[offset.min(bytes.len())..]);
    DEFAULT_ASSIGNMENT.replace(&tail, "")
}

/// Reads only a leading constant string statement, joining its parts with each part's prefix and quotes stripped and escapes left as written, as in `r"""Doc."""` → `Doc.`; `None` without one or when any part has a prefix other than `r` or `u`, which excludes bytes and interpolation.
fn docstring(matches: &[AstGrepMatch], siblings: &[usize]) -> Option<String> {
    let literals: Vec<&AstGrepMatch> = siblings
        .iter()
        .map(|&index| &matches[index])
        .filter(|found| found.rule == "pydoc.docstring_part")
        .collect();
    if literals.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = vec![];
    for literal in literals {
        let quotes = STRING_QUOTES.exec(&literal.text)?;
        let prefix = quotes.group(1).unwrap_or("");
        let quote = quotes.group(2).unwrap_or("");
        if !PLAIN_STRING_PREFIX.test(prefix) || !literal.text.ends_with(quote) {
            return None;
        }
        parts.push(utf16_slice(
            &literal.text,
            utf16_len(quotes.as_str()) as isize,
            Some(-(utf16_len(quote) as isize)),
        ));
    }
    Some(clean_docstring(&parts.join("")))
}

/// Trims blank edge lines and the indentation shared by every non-blank line: `"\n    a\n      b\n"` → `"a\n  b"`.
fn clean_docstring(value: &str) -> String {
    let normalized = CRLF.replace(value, "\n");
    let mut lines: Vec<&str> = normalized
        .split('\n')
        .skip_while(|line| js_trim(line).is_empty())
        .collect();
    while lines.last().is_some_and(|line| js_trim(line).is_empty()) {
        lines.pop();
    }
    let margin = lines
        .iter()
        .filter(|line| !js_trim(line).is_empty())
        .map(|line| {
            LEADING_INDENT
                .exec(line)
                .map_or(0, |found| utf16_len(found.as_str()))
        })
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| js_trim_end(&utf16_slice(line, margin as isize, None)).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}
