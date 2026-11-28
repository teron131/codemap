//! Extracts TypeScript-family measurements, imports, exports, declarations, and call sites from one file's ast-grep matches, and owns the rules that produce them for each of the three grammars.

use std::sync::LazyLock;

use indexmap::IndexSet;
use serde_json::{Value, json};

use crate::ast_grep::{AstGrepMatch, AstGrepRule, ancestor, descendants, kinds, spread};
use crate::path_utils::extname;
use crate::regex_utils::JsRegex;

use super::metrics::{
    ClassSpan, FileMetrics, FunctionSpan, SourceCall, TypeScriptImport, TypeScriptImportKind,
    TypeScriptReexport, TypeScriptReexportBinding, add_sample, add_variable_definition,
    create_file_metrics, definition_identifier, source_line_count, span_lines,
};
use super::path_policy::is_entrypoint_basename;

/// Past this size a file gets only `TYPESCRIPT_SURFACE_RULES`: bundled and vendored scripts reach it, a full scan's match output would dwarf such a file, and its imports and exports still matter.
pub const MAX_FULL_SCAN_BYTES: usize = 256 * 1024;

struct FunctionScope {
    end: usize,
    caller: Option<String>,
}

const GRAMMARS: [&str; 3] = ["typescript", "tsx", "javascript"];

static FUNCTION_EXPRESSION: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "any": [
            { "kind": "arrow_function" },
            { "kind": "function_expression" },
            { "kind": "generator_function" },
        ],
    })
});
/// An identifier name, optionally a `#` private one, so computed, string, and numeric method names fail: `#count` and `run` match, `[Symbol.iterator]`, `"quoted"`, and `42` do not.
static PROPERTY_NAME: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200C}\u{200D}]*$",
        "u",
    )
});

pub static TYPESCRIPT_SCAN_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    GRAMMARS
        .iter()
        .flat_map(|grammar| rules(grammar, false))
        .collect()
});
pub static TYPESCRIPT_SURFACE_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    GRAMMARS
        .iter()
        .flat_map(|grammar| rules(grammar, true))
        .collect()
});
/// The rules behind a file's import and re-export targets, for a scan that needs those alone.
pub static TYPESCRIPT_IMPORT_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    TYPESCRIPT_SCAN_RULES
        .iter()
        .filter(|rule| {
            ["ts.import", "ts.require", "ts.export", "ts.export_source"].contains(&rule.id.as_str())
        })
        .cloned()
        .collect()
});

/// Builds one file's record from its source and the matches of `TYPESCRIPT_SCAN_RULES`, or of `TYPESCRIPT_SURFACE_RULES` for a file above `MAX_FULL_SCAN_BYTES`.
pub fn typescript_file_metrics(
    file_path: &str,
    rel_path: &str,
    source: &str,
    matches: &[AstGrepMatch],
) -> FileMetrics {
    let mut metrics = create_file_metrics(file_path, rel_path, &extname(file_path));
    metrics.lines = source_line_count(source);
    metrics.entrypoint_hint =
        is_entrypoint_basename(file_path) || source.contains("require.main === module");
    let counts_jsx = metrics.suffix == ".jsx" || metrics.suffix == ".tsx";
    // Matches arrive in source preorder, so a scope stack gives each call its innermost function.
    let mut scopes: Vec<FunctionScope> = vec![];
    let mut exported_names = IndexSet::new();
    for (index, found) in matches.iter().enumerate() {
        while scopes.last().is_some_and(|scope| found.start >= scope.end) {
            scopes.pop();
        }
        match found.rule.as_str() {
            "ts.import" => add_import(
                &mut metrics,
                &string_value(&found.name),
                TypeScriptImportKind::Import,
            ),
            "ts.require" => add_import(
                &mut metrics,
                &string_value(&found.name),
                TypeScriptImportKind::Require,
            ),
            "ts.export" => collect_export(&mut metrics, &mut exported_names, matches, index),
            "ts.class" => {
                metrics.class_spans.push(ClassSpan {
                    name: found.name.clone(),
                    span: span_lines(found),
                    start_line: found.start_line + 1,
                });
                metrics.defines += 1;
                add_sample(&mut metrics.samples, &found.name);
            }
            "ts.class_heritage" => {
                metrics.extends += 1;
                add_sample(&mut metrics.samples, &found.name);
            }
            "ts.function" => {
                scopes.push(FunctionScope {
                    end: found.end,
                    caller: Some(found.name.clone()),
                });
                add_function(&mut metrics, rel_path, &found.name, found);
            }
            "ts.method" => {
                let name = &found.name;
                scopes.push(FunctionScope {
                    end: found.end,
                    caller: Some(name.clone()),
                });
                // A method `PROPERTY_NAME` rejects still owns its calls but names no function.
                if PROPERTY_NAME.test(name) {
                    add_function(&mut metrics, rel_path, name, found);
                }
            }
            "ts.field_function" => {
                add_function(&mut metrics, rel_path, &found.name, found);
            }
            "ts.variable" | "ts.local_variable" => {
                let name = &found.name;
                metrics.variable_names.push(name.clone());
                add_variable_definition(
                    &mut metrics,
                    rel_path,
                    name,
                    found.start_line + 1,
                    found.rule == "ts.variable",
                );
                if found
                    .children
                    .iter()
                    .any(|&child| matches[child].rule == "ts.bound_function")
                {
                    add_function(&mut metrics, rel_path, name, found);
                }
            }
            "ts.bound_function" => {
                // A function expression initializing a variable or class field takes that binding's name.
                scopes.push(FunctionScope {
                    end: found.end,
                    caller: found.parent.map(|parent| matches[parent].name.clone()),
                });
            }
            "ts.function_expression" => {
                // An anonymous innermost function owns its calls without a caller name, so they are not attributed to an outer function.
                scopes.push(FunctionScope {
                    end: found.end,
                    caller: Some(found.name.clone()),
                });
            }
            "ts.callee" | "ts.callee_member" => {
                let caller = scopes.last().and_then(|scope| scope.caller.as_deref());
                let callee = if found.rule == "ts.callee" {
                    &found.text
                } else {
                    &found.name
                };
                if let Some(caller) = caller.filter(|caller| !caller.is_empty()) {
                    metrics.call_sites.push(SourceCall {
                        caller: caller.to_string(),
                        callee: callee.clone(),
                        line_number: found.start_line + 1,
                    });
                }
            }
            "ts.jsx" if counts_jsx => metrics.jsx_components += 1,
            _ => {}
        }
    }
    metrics.exported_names = exported_names.into_iter().collect();
    metrics
}

/// Each rule's direct-parent conditions stand in for a tree walk, so a match never borrows a node from a nested declaration; `surface` keeps only top-level imports and exports with their parts.
fn rules(grammar: &str, surface: bool) -> Vec<AstGrepRule> {
    let typed = grammar != "javascript";
    let field_kind = if typed {
        "public_field_definition"
    } else {
        "field_definition"
    };
    let field_name = if typed { "name" } else { "property" };
    let class_kinds: Vec<&str> = if typed {
        vec!["class_declaration", "abstract_class_declaration"]
    } else {
        vec!["class_declaration"]
    };
    let named_kinds: Vec<&str> = if typed {
        [
            class_kinds.as_slice(),
            &[
                "interface_declaration",
                "type_alias_declaration",
                "enum_declaration",
            ],
        ]
        .concat()
    } else {
        class_kinds.clone()
    };
    let export_statement = if surface {
        json!({ "kind": "export_statement", "inside": { "kind": "program" } })
    } else {
        json!({ "kind": "export_statement" })
    };
    let identifier_kinds = kinds(if typed {
        &["identifier", "type_identifier"]
    } else {
        &["identifier"]
    });
    let binding = json!({ "any": [{ "kind": "variable_declarator" }, { "kind": field_kind }], "field": "value" });
    let mut import =
        json!({ "kind": "import_statement", "has": { "field": "source", "pattern": "$NAME" } });
    if surface {
        import = spread(&import, json!({ "inside": { "kind": "program" } }));
    }
    let mut named_declarations = vec![
        json!({ "kind": "function_declaration" }),
        json!({ "kind": "generator_function_declaration" }),
    ];
    named_declarations.extend(kinds(&named_kinds));
    let mut named_rules: Vec<(&str, Value)> = vec![
        ("import", import),
        ("export", export_statement.clone()),
        (
            "export_source",
            json!({ "kind": "string", "inside": spread(&export_statement, json!({ "field": "source" })) }),
        ),
        (
            "export_clause",
            json!({ "kind": "export_clause", "inside": export_statement }),
        ),
        (
            "export_specifier",
            json!({
                "kind": "export_specifier",
                "inside": { "kind": "export_clause", "inside": export_statement },
            }),
        ),
        (
            "export_specifier_name",
            json!({
                "kind": "identifier",
                "inside": {
                    "kind": "export_specifier",
                    "inside": { "kind": "export_clause", "inside": export_statement },
                },
            }),
        ),
        (
            "export_namespace_name",
            json!({
                "kind": "identifier",
                "inside": { "kind": "namespace_export", "inside": export_statement },
            }),
        ),
        (
            "export_name",
            json!({
                "all": [
                    { "any": identifier_kinds },
                    {
                        "any": [
                            {
                                "inside": {
                                    "any": named_declarations,
                                    "field": "name",
                                    "inside": export_statement,
                                },
                            },
                            {
                                "inside": {
                                    "kind": "variable_declarator",
                                    "field": "name",
                                    "inside": {
                                        "any": [{ "kind": "lexical_declaration" }, { "kind": "variable_declaration" }],
                                        "inside": export_statement,
                                    },
                                },
                            },
                        ],
                    },
                ],
            }),
        ),
    ];
    if !surface {
        named_rules.extend([
            (
                "require",
                json!({
                    "kind": "call_expression",
                    "all": [
                        { "has": { "field": "function", "kind": "identifier", "regex": "^require$" } },
                        { "has": { "kind": "string", "stopBy": "end", "pattern": "$NAME" } },
                    ],
                }),
            ),
            (
                "class",
                json!({
                    "any": kinds(&class_kinds),
                    "has": { "field": "name", "pattern": "$NAME" },
                }),
            ),
            (
                "class_heritage",
                json!({
                    "kind": "class_heritage",
                    "inside": { "any": kinds(&class_kinds) },
                    "has": {
                        "any": identifier_kinds,
                        "stopBy": "end",
                        "pattern": "$NAME",
                    },
                }),
            ),
            (
                "function",
                json!({
                    "any": [{ "kind": "function_declaration" }, { "kind": "generator_function_declaration" }],
                    "has": { "field": "name", "pattern": "$NAME" },
                }),
            ),
            (
                "method",
                json!({ "kind": "method_definition", "has": { "field": "name", "pattern": "$NAME" } }),
            ),
            (
                "field_function",
                json!({
                    "kind": field_kind,
                    "all": [
                        { "has": spread(&json!({ "field": "value" }), FUNCTION_EXPRESSION.clone()) },
                        { "has": { "field": field_name, "pattern": "$NAME" } },
                    ],
                }),
            ),
            (
                "variable",
                json!({
                    "kind": "variable_declarator",
                    "all": [
                        { "has": { "field": "name", "kind": "identifier", "pattern": "$NAME" } },
                        { "not": { "inside": { "kind": "statement_block", "stopBy": "end" } } },
                    ],
                }),
            ),
            (
                "local_variable",
                json!({
                    "kind": "variable_declarator",
                    "all": [
                        { "has": { "field": "name", "kind": "identifier", "pattern": "$NAME" } },
                        { "inside": { "kind": "statement_block", "stopBy": "end" } },
                    ],
                }),
            ),
            // Nothing reads this rule's id: it matches only to be `ts.bound_function`'s parent, so a function bound by a destructuring pattern files its calls under the pattern's text, which names no function, instead of under an enclosing function.
            (
                "destructured_binding",
                json!({
                    "kind": "variable_declarator",
                    "all": [
                        { "has": { "field": "name", "pattern": "$NAME" } },
                        { "not": { "has": { "field": "name", "kind": "identifier" } } },
                        { "has": spread(&json!({ "field": "value" }), FUNCTION_EXPRESSION.clone()) },
                    ],
                }),
            ),
            (
                "bound_function",
                spread(&FUNCTION_EXPRESSION, json!({ "inside": binding })),
            ),
            (
                "function_expression",
                json!({
                    "all": [
                        *FUNCTION_EXPRESSION,
                        { "not": { "inside": binding } },
                        {
                            "any": [
                                { "has": { "field": "name", "pattern": "$NAME" } },
                                { "not": { "has": { "field": "name", "kind": "identifier" } } },
                            ],
                        },
                    ],
                }),
            ),
            (
                "callee",
                json!({ "kind": "identifier", "inside": { "kind": "call_expression", "field": "function" } }),
            ),
            (
                "callee_member",
                json!({
                    "kind": "member_expression",
                    "inside": { "kind": "call_expression", "field": "function" },
                    "has": { "field": "property", "pattern": "$NAME" },
                }),
            ),
        ]);
        if grammar != "typescript" {
            named_rules.push((
                "jsx",
                json!({ "kind": "jsx_opening_element", "inside": { "kind": "jsx_element" } }),
            ));
        }
    }
    named_rules
        .into_iter()
        .map(|(id, rule)| AstGrepRule::new(format!("ts.{id}"), grammar, rule))
        .collect()
}

/// Strips matching quotes, as in `'./a.js'` → `./a.js`.
fn string_value(text: &str) -> String {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && b"'\"`".contains(&bytes[0]) && bytes[bytes.len() - 1] == bytes[0] {
        return text[1..text.len() - 1].to_string();
    }
    text.to_string()
}

fn is_relative_specifier(target: &str) -> bool {
    target.starts_with("./") || target.starts_with("../")
}

fn add_import(metrics: &mut FileMetrics, target: &str, kind: TypeScriptImportKind) {
    if target.is_empty() {
        return;
    }
    metrics.typescript_imports.push(TypeScriptImport {
        target: target.to_string(),
        kind,
    });
    if is_relative_specifier(target) {
        metrics.imports_local += 1;
        add_sample(&mut metrics.samples, target);
    }
}

fn add_reexport(
    metrics: &mut FileMetrics,
    target: &str,
    bindings: Option<Vec<TypeScriptReexportBinding>>,
) {
    if target.is_empty() {
        return;
    }
    metrics.typescript_reexports.push(TypeScriptReexport {
        target: target.to_string(),
        bindings,
    });
    if is_relative_specifier(target) {
        metrics.reexports_local += 1;
        add_sample(&mut metrics.samples, target);
    }
}

/// `None` when the statement names no bindings, as with `export * from`; an empty clause gives an empty list.
fn reexport_bindings(
    matches: &[AstGrepMatch],
    statement: usize,
) -> Option<Vec<TypeScriptReexportBinding>> {
    let children = |index: usize, rule: &'static str| {
        matches[index]
            .children
            .iter()
            .copied()
            .filter(move |&child| matches[child].rule == rule)
    };
    if let Some(clause) = children(statement, "ts.export_clause").next() {
        return Some(
            children(clause, "ts.export_specifier")
                .filter_map(|specifier| {
                    let identifiers: Vec<&str> = children(specifier, "ts.export_specifier_name")
                        .map(|child| matches[child].text.as_str())
                        .collect();
                    Some(TypeScriptReexportBinding {
                        imported: Some(identifiers.first()?.to_string()),
                        exported: identifiers.last()?.to_string(),
                    })
                })
                .collect(),
        );
    }
    let exported = children(statement, "ts.export_namespace_name").next()?;
    Some(vec![TypeScriptReexportBinding {
        imported: None,
        exported: matches[exported].text.clone(),
    }])
}

fn add_function(metrics: &mut FileMetrics, rel_path: &str, name: &str, found: &AstGrepMatch) {
    if name.is_empty() {
        return;
    }
    metrics.function_names.push(name.to_string());
    metrics.function_spans.push(FunctionSpan {
        name: name.to_string(),
        identifier: definition_identifier(rel_path, name),
        span: span_lines(found),
        start_line: found.start_line + 1,
    });
    metrics.defines += 1;
    add_sample(&mut metrics.samples, name);
}

fn collect_export(
    metrics: &mut FileMetrics,
    names: &mut IndexSet<String>,
    matches: &[AstGrepMatch],
    statement: usize,
) {
    let bindings = reexport_bindings(matches, statement);
    metrics.exports += 1;
    let source = matches[statement]
        .children
        .iter()
        .find(|&&child| matches[child].rule == "ts.export_source")
        .map_or("", |&child| matches[child].text.as_str());
    for name in descendants(matches, statement, &["ts.export_name"]) {
        if !matches[name].text.is_empty()
            && ancestor(matches, name, &["ts.export"]) == Some(statement)
        {
            names.insert(matches[name].text.clone());
        }
    }
    for binding in bindings.iter().flatten() {
        if !binding.exported.is_empty() {
            names.insert(binding.exported.clone());
        }
    }
    add_reexport(metrics, &string_value(source), bindings);
}
