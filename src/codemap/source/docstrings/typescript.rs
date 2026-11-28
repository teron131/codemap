//! Builds TypeScript-family documentation reports from one file's ast-grep matches, pairing each declaration with the comment group that leads it, and owns the rules that produce those matches for each of the three grammars.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{Value, json};

use crate::ast_grep::{AstGrepMatch, AstGrepRule, kinds, spread};
use crate::regex_utils::JsRegex;
use crate::text_utils::{is_js_whitespace, js_trim, js_trim_start, split_lines, utf16_slice};

use super::models::{ClassReport, FileReport, FunctionReport};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclarationKind {
    Class,
    Function,
}

/// `matched` and `signature` index the file's matches; `children` index the file's declarations.
struct Declaration {
    matched: usize,
    signature: Option<usize>,
    kind: DeclarationKind,
    docstring: Option<String>,
    children: Vec<usize>,
}

struct Comment {
    text: String,
    block: bool,
}

const GRAMMARS: [&str; 3] = ["typescript", "tsx", "javascript"];
const FUNCTION_EXPRESSION_KINDS: [&str; 3] = [
    "arrow_function",
    "function_expression",
    "generator_function",
];
const DECLARATION_RULES: [&str; 5] = [
    "tsdoc.class",
    "tsdoc.function",
    "tsdoc.variable",
    "tsdoc.variable_function",
    "tsdoc.field_function",
];

static HASH_BANG: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^#![^\r\n]*", ""));
static WHITESPACE_RUN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+", "g"));
static RETURN_COLON: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^:\s*", ""));
static COMMENT_OPEN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\/\*\*?", ""));
static COMMENT_CLOSE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\*\/$", ""));
static LINE_MARKER: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^(?:\/\/|\*)\s?", ""));
static REFERENCE_DIRECTIVE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^\/?\s*<reference\b", ""));

pub static TYPESCRIPT_DOCSTRING_RULES: LazyLock<Vec<AstGrepRule>> = LazyLock::new(|| {
    GRAMMARS
        .iter()
        .flat_map(|grammar| docstring_rules(grammar))
        .collect()
});

/// A variable or field reports as a function when it holds one, and a non-function variable reports too when a block comment documents it. Any syntax error yields `parse_error` and no declarations.
pub fn typescript_file_report(
    report: FileReport,
    source: &str,
    matches: &[AstGrepMatch],
) -> FileReport {
    if matches.iter().any(|found| found.rule == "tsdoc.invalid") {
        return FileReport {
            parse_error: Some("invalid syntax".to_string()),
            ..report
        };
    }
    let bytes = source.as_bytes();
    let lines = split_lines(source);
    let comments: Vec<&AstGrepMatch> = matches
        .iter()
        .filter(|found| found.rule == "tsdoc.comment")
        .collect();
    let mut top_level: Vec<usize> = vec![];
    let mut declarations: Vec<Declaration> = vec![];
    let mut declaration_by_match: HashMap<usize, usize> = HashMap::new();
    for (index, found) in matches.iter().enumerate() {
        if !DECLARATION_RULES.contains(&found.rule.as_str()) {
            continue;
        }
        let comment = declaration_comment(
            &matches[anchor_for(matches, index)],
            bytes,
            &lines,
            &comments,
        );
        let mut signature = Some(index);
        if found.rule == "tsdoc.variable"
            || found.rule == "tsdoc.variable_function"
            || found.rule == "tsdoc.field_function"
        {
            signature = found
                .children
                .iter()
                .copied()
                .find(|&child| matches[child].rule == "tsdoc.value_function");
            if signature.is_none() && !comment.as_ref().is_some_and(|comment| comment.block) {
                continue;
            }
        }
        let declaration = declarations.len();
        declarations.push(Declaration {
            matched: index,
            signature,
            kind: if found.rule == "tsdoc.class" {
                DeclarationKind::Class
            } else {
                DeclarationKind::Function
            },
            docstring: comment.map(|comment| comment.text),
            children: vec![],
        });
        declaration_by_match.insert(index, declaration);
        // Skipped declarations own nothing, so a member nests under the nearest reported ancestor.
        let mut owner = found.parent;
        while let Some(parent) = owner
            && !declaration_by_match.contains_key(&parent)
        {
            owner = matches[parent].parent;
        }
        match owner {
            None => top_level.push(declaration),
            Some(parent) => declarations[declaration_by_match[&parent]]
                .children
                .push(declaration),
        }
    }
    let functions = top_level
        .iter()
        .filter(|&&item| declarations[item].kind == DeclarationKind::Function)
        .map(|&item| function_report(matches, &declarations, item))
        .collect();
    let classes = top_level
        .iter()
        .filter(|&&item| declarations[item].kind == DeclarationKind::Class)
        .map(|&item| class_report(matches, &declarations, item))
        .collect();
    FileReport {
        file_docstring: file_comment(source, bytes, &comments),
        functions,
        classes,
        ..report
    }
}

fn docstring_rules(grammar: &str) -> Vec<AstGrepRule> {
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
    let mut function_kinds = vec![
        "function_declaration",
        "generator_function_declaration",
        "method_definition",
    ];
    if typed {
        function_kinds.extend(["function_signature", "abstract_method_signature"]);
    }
    let function_value =
        json!({ "has": { "field": "value", "any": kinds(&FUNCTION_EXPRESSION_KINDS) } });
    let mut signature_kinds = function_kinds.clone();
    signature_kinds.extend(FUNCTION_EXPRESSION_KINDS);
    if typed {
        signature_kinds.push("method_signature");
    }
    let signature_parent = |field: &str| json!({ "any": kinds(&signature_kinds), "field": field });
    let named = |field: &str| json!({ "has": { "field": field, "pattern": "$NAME" } });
    let value_parent = json!({ "any": [{ "kind": "variable_declarator" }, { "kind": field_kind }], "field": "value" });

    let mut missing_kinds = vec![
        "identifier",
        "property_identifier",
        "statement_block",
        "optional_chain",
        "empty_statement",
    ];
    if typed {
        missing_kinds.push("type_identifier");
    }
    let mut unclosed_kinds = vec![
        "statement_block",
        "class_body",
        "object",
        "object_pattern",
        "array",
        "array_pattern",
        "arguments",
        "formal_parameters",
        "parenthesized_expression",
        "switch_body",
        "named_imports",
        "export_clause",
    ];
    if typed {
        unclosed_kinds.extend([
            "object_type",
            "interface_body",
            "enum_body",
            "type_arguments",
            "type_parameters",
        ]);
    } else {
        unclosed_kinds.push("jsx_expression");
    }
    let mut function_any = kinds(&function_kinds);
    if typed {
        function_any
            .push(json!({ "kind": "method_signature", "inside": { "kind": "class_body" } }));
    }
    let mut export_any = kinds(&[class_kinds.as_slice(), function_kinds.as_slice()].concat());
    export_any.extend([
        json!({ "kind": "lexical_declaration" }),
        json!({ "kind": "variable_declaration" }),
    ]);

    let mut rules: Vec<(&str, Value)> = vec![
        // Error recovery can insert a missing token without an ERROR node. A missing named token is a zero-width node, and a missing closing delimiter leaves its node unclosed; other missing anonymous tokens, such as `;`, go unnoticed because kind matchers cannot name them.
        (
            "invalid",
            json!({
                "any": [
                    { "kind": "ERROR" },
                    { "any": kinds(&missing_kinds), "regex": "^$" },
                    { "any": kinds(&unclosed_kinds), "not": { "regex": r"[)\]}>]$" } },
                    { "kind": "template_string", "not": { "regex": "`$" } },
                    { "kind": "string", "not": { "regex": r#"["']$"# } },
                ],
            }),
        ),
        ("comment", json!({ "kind": "comment" })),
        (
            "class",
            spread(&json!({ "any": kinds(&class_kinds) }), named("name")),
        ),
        (
            "function",
            spread(&json!({ "any": function_any }), named("name")),
        ),
        (
            "variable",
            json!({ "kind": "variable_declarator", "all": [named("name"), { "not": function_value }] }),
        ),
        (
            "variable_function",
            json!({ "kind": "variable_declarator", "all": [named("name"), function_value] }),
        ),
        (
            "field_function",
            json!({ "kind": field_kind, "all": [named(field_name), function_value] }),
        ),
        (
            "value_function",
            json!({ "any": kinds(&FUNCTION_EXPRESSION_KINDS), "inside": value_parent }),
        ),
        // Callbacks and other unbound functions report nothing, but holding their own parameters and return types keeps those off the enclosing declaration.
        (
            "nested_function",
            json!({ "any": kinds(&FUNCTION_EXPRESSION_KINDS), "not": { "inside": value_parent } }),
        ),
        (
            "parameters",
            json!({ "kind": "formal_parameters", "inside": signature_parent("parameters") }),
        ),
        (
            "parameter",
            json!({ "kind": "identifier", "inside": { "kind": "arrow_function", "field": "parameter" } }),
        ),
        // The export or declaration list that a documenting comment precedes instead of the declaration itself.
        (
            "declaration_list",
            json!({ "any": [{ "kind": "lexical_declaration" }, { "kind": "variable_declaration" }] }),
        ),
        (
            "export",
            json!({ "kind": "export_statement", "has": { "any": export_any } }),
        ),
    ];
    if typed {
        rules.push((
            "return_type",
            json!({
                "any": kinds(&["type_annotation", "asserts_annotation", "type_predicate_annotation"]),
                "inside": signature_parent("return_type"),
            }),
        ));
    }
    rules
        .into_iter()
        .map(|(id, rule)| AstGrepRule::new(format!("tsdoc.{id}"), grammar, rule))
        .collect()
}

/// Climbs from a declaration through the declaration list and export that directly hold it, where a leading comment sits.
fn anchor_for(matches: &[AstGrepMatch], index: usize) -> usize {
    let mut anchor = index;
    while let Some(parent) = matches[anchor].parent
        && (matches[parent].rule == "tsdoc.declaration_list"
            || matches[parent].rule == "tsdoc.export")
    {
        anchor = parent;
    }
    anchor
}

fn function_report(
    matches: &[AstGrepMatch],
    declarations: &[Declaration],
    index: usize,
) -> FunctionReport {
    let declaration = &declarations[index];
    let parts: &[usize] = declaration
        .signature
        .map_or(&[], |signature| &matches[signature].children);
    let part = |rule: &str| {
        parts
            .iter()
            .map(|&child| &matches[child])
            .find(|child| child.rule == rule)
    };
    let params = match (part("tsdoc.parameters"), part("tsdoc.parameter")) {
        (Some(parameters), _) => utf16_slice(&parameters.text, 1, Some(-1)),
        (None, Some(single)) => single.text.clone(),
        (None, None) => String::new(),
    };
    // The parameter list loses its parentheses and collapses whitespace runs: `(a: string,\n  b: number)` → `a: string, b: number`.
    let inputs = js_trim(&WHITESPACE_RUN.replace(&params, " ")).to_string();
    let matched = &matches[declaration.matched];
    FunctionReport {
        name: matched.name.clone(),
        line: matched.start_line + 1,
        inputs: if inputs.is_empty() {
            "none".to_string()
        } else {
            inputs
        },
        outputs: part("tsdoc.return_type").map_or_else(
            || "unannotated".to_string(),
            |found| RETURN_COLON.replace(&found.text, ""),
        ),
        docstring: declaration.docstring.clone(),
        nested_functions: declaration
            .children
            .iter()
            .filter(|&&child| declarations[child].kind == DeclarationKind::Function)
            .map(|&child| function_report(matches, declarations, child))
            .collect(),
    }
}

fn class_report(
    matches: &[AstGrepMatch],
    declarations: &[Declaration],
    index: usize,
) -> ClassReport {
    let declaration = &declarations[index];
    let matched = &matches[declaration.matched];
    ClassReport {
        name: matched.name.clone(),
        line: matched.start_line + 1,
        docstring: declaration.docstring.clone(),
        methods: declaration
            .children
            .iter()
            .filter(|&&child| declarations[child].kind == DeclarationKind::Function)
            .map(|&child| function_report(matches, declarations, child))
            .collect(),
        nested_classes: declaration
            .children
            .iter()
            .filter(|&&child| declarations[child].kind == DeclarationKind::Class)
            .map(|&child| class_report(matches, declarations, child))
            .collect(),
    }
}

/// Collects the comments directly above a declaration: each starts its own line, so a previous statement's trailing comment is never borrowed, and only whitespace without a blank line separates it from what follows. A block comment ends the climb, so `//` lines stack only below the nearest one.
fn declaration_comment(
    anchor: &AstGrepMatch,
    bytes: &[u8],
    lines: &[&str],
    comments: &[&AstGrepMatch],
) -> Option<Comment> {
    let mut group: Vec<&AstGrepMatch> = vec![];
    let mut next = anchor;
    let mut index = comments
        .iter()
        .rposition(|comment| comment.end <= anchor.start);
    while let Some(position) = index {
        let previous = comments[position];
        if next.start_line as i64 - previous.end_line as i64 > 1
            || !whitespace_between(bytes, previous.end, next.start)
        {
            break;
        }
        let first_line = split_lines(&previous.text).first().copied().unwrap_or("");
        if !js_trim_start(lines.get(previous.start_line).copied().unwrap_or(""))
            .starts_with(first_line)
        {
            break;
        }
        group.insert(0, previous);
        if previous.text.starts_with("/*") {
            break;
        }
        next = previous;
        index = position.checked_sub(1);
    }
    if group.is_empty() {
        return None;
    }
    Some(Comment {
        text: group
            .iter()
            .map(|comment| clean_comment(&comment.text))
            .collect::<Vec<_>>()
            .join("\n"),
        block: group.iter().any(|comment| comment.text.starts_with("/*")),
    })
}

/// Keeps tool directives out of file intent while preserving the first meaningful comment group; only comments before the first statement count.
fn file_comment(source: &str, bytes: &[u8], comments: &[&AstGrepMatch]) -> Option<String> {
    let mut cursor = HASH_BANG
        .exec(source)
        .map_or(0, |hash_bang| hash_bang.as_str().len());
    let mut index = 0;
    while index < comments.len() {
        let node = comments[index];
        if !whitespace_between(bytes, cursor, node.start) {
            return None;
        }
        let mut group = vec![node];
        if node.text.starts_with("//") {
            while let Some(following) = comments.get(index + 1)
                && following.text.starts_with("//")
                && following.start_line == comments[index].end_line + 1
                && whitespace_between(bytes, comments[index].end, following.start)
            {
                index += 1;
                group.push(comments[index]);
            }
        }
        let comment = group
            .iter()
            .map(|item| clean_comment(&item.text))
            .collect::<Vec<_>>()
            .join("\n");
        if !comment.is_empty() && !is_ignorable_file_comment(&comment) {
            return Some(comment);
        }
        cursor = comments[index].end;
        index += 1;
    }
    None
}

/// Stops at the first character that is not whitespace, so a declaration costs nothing for the code between it and the nearest earlier comment; bytes that are not UTF-8 count as such a character.
fn whitespace_between(bytes: &[u8], start: usize, end: usize) -> bool {
    let clamp = |offset: usize| offset.min(bytes.len());
    start <= end
        && bytes[clamp(start)..clamp(end)]
            .utf8_chunks()
            .all(|chunk| chunk.invalid().is_empty() && chunk.valid().chars().all(is_js_whitespace))
}

/// Strips comment markers and drops blank lines, so paragraph breaks do not survive: `/**\n * Loads.\n *\n * More.\n */` → `Loads.\nMore.`.
fn clean_comment(text: &str) -> String {
    let stripped = COMMENT_CLOSE.replace(&COMMENT_OPEN.replace(text, ""), "");
    split_lines(&stripped)
        .into_iter()
        .map(|line| js_trim(&LINE_MARKER.replace(js_trim(line), "")).to_string())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_ignorable_file_comment(comment: &str) -> bool {
    let lowered = js_trim(comment).to_lowercase();
    lowered.starts_with("eslint-")
        || lowered.starts_with("@ts-")
        || lowered.starts_with("biome-ignore")
        || REFERENCE_DIRECTIVE.test(&lowered)
        || lowered.starts_with("oxlint-")
}
