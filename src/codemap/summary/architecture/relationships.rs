//! Acquires internal relationship evidence and projects its most-called symbols and clusters.

use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};

use crate::codebase_memory::{
    call_codebase_memory_tool, codebase_memory_query_rows, symbol_name, tool_arguments,
    with_fresh_codebase_memory_project,
};
use crate::json_utils::{array_value, field, nonempty_string, number_field, record_value};
use crate::number_utils::to_number;
use crate::regex_utils::JsRegex;
use crate::source::extraction::{BACKEND_DEFINITION_COLUMNS, backend_definitions_query};
use crate::source::scanner::is_test_path;
use crate::summary::schema::{ClusterSummary, MostCalledSymbol};
use crate::text_utils::{js_trim, unique_strings};

use super::source_context::{
    SourceContext, SourceSymbol, resolve_source_symbol, symbol_description,
};

/// One file-to-file relationship: `weight` counts the import or call edges between the two files.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationshipRow {
    pub source: String,
    pub target: String,
    pub weight: f64,
}

type Architecture = Map<String, Value>;

pub struct BackendEvidence {
    pub architecture: Architecture,
    pub relationships: Vec<RelationshipRow>,
    /// Definition rows for files the working-tree scanner cannot parse, as `backend_file_metrics` reads them.
    pub backend_definitions: Vec<Map<String, Value>>,
}

// Codebase Memory's names for the languages the working-tree scanner parses.
const SCANNED_LANGUAGES: [&str; 3] = ["Python", "TypeScript", "JavaScript"];

// Bounds one query; past it the unparsed languages lose the location of some symbols, never a whole section.
const BACKEND_DEFINITION_LIMIT: u64 = 50_000;

const IMPORT_RELATIONSHIPS_QUERY: &str = "MATCH (a:File)-[r:IMPORTS]->(b:Module) RETURN a.file_path AS source, b.file_path AS target, count(r) AS weight";
const CALL_RELATIONSHIPS_QUERY: &str = "MATCH (a)-[r:CALLS]->(b) RETURN a.file_path AS source, b.file_path AS target, count(r) AS weight";

/// None when the backend is unavailable or reports an empty architecture; a relationship or definition query that fails contributes no rows. `scanned_file_count` counts the files the working-tree scanner parsed.
pub fn fetch_backend_evidence(
    root: &str,
    scanned_file_count: usize,
) -> anyhow::Result<Option<BackendEvidence>> {
    let evidence = with_fresh_codebase_memory_project(root, |project| {
        let architecture_result = call_codebase_memory_tool(
            "get_architecture",
            &tool_arguments(json!({ "project": project.name, "aspects": ["all"] })),
            None,
        )?;
        let architecture_value = match architecture_result {
            Ok(value) if has_relationship_evidence(&value) => value,
            _ => return Ok(None),
        };
        let definitions_result = if indexes_unscanned_language(&architecture_value) {
            Some(call_codebase_memory_tool(
                "query_graph",
                &tool_arguments(json!({
                    "project": project.name,
                    "query": backend_definitions_query(None),
                    "max_rows": BACKEND_DEFINITION_LIMIT,
                })),
                None,
            )?)
        } else {
            None
        };
        let backend_definitions = match definitions_result {
            Some(Ok(value)) => {
                codebase_memory_query_rows(&value, &BACKEND_DEFINITION_COLUMNS).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        // Distinct `file_path` values, where all rows missing the field count as one more value and all rows holding `null` as another.
        let backend_file_paths: IndexSet<Option<String>> = backend_definitions
            .iter()
            .map(|row| row.get("file_path").map(Value::to_string))
            .collect();
        let file_count = (scanned_file_count + backend_file_paths.len()) as u64;
        let mut relationships = Vec::new();
        for query in [IMPORT_RELATIONSHIPS_QUERY, CALL_RELATIONSHIPS_QUERY] {
            let result = call_codebase_memory_tool(
                "query_graph",
                &tool_arguments(json!({
                    "project": project.name,
                    "query": query,
                    "max_rows": 1.max(file_count.pow(2)),
                })),
                None,
            )?;
            let rows = match result {
                Ok(value) => codebase_memory_query_rows(&value, &["source", "target", "weight"])
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            relationships.extend(rows.iter().filter_map(relationship_row));
        }
        Ok(Some(BackendEvidence {
            architecture: record_value(&architecture_value).clone(),
            relationships,
            backend_definitions,
        }))
    })?;
    Ok(evidence.flatten())
}

/// Drops rows without both file paths; the backend returns `count(r)` as a number or a numeric string, and anything else counts once.
fn relationship_row(row: &Map<String, Value>) -> Option<RelationshipRow> {
    let source = nonempty_string(field(row, "source"))?;
    let target = nonempty_string(field(row, "target"))?;
    let weight = match field(row, "weight") {
        Value::String(text) if !js_trim(text).is_empty() => Some(to_number(text)),
        value => value.as_f64(),
    };
    Some(RelationshipRow {
        source: source.to_string(),
        target: target.to_string(),
        weight: weight.filter(|weight| weight.is_finite()).unwrap_or(1.0),
    })
}

/// One row per resolved import in the working tree, from the source scan summary already holds.
pub fn working_tree_relationship_rows(source: &SourceContext) -> Vec<RelationshipRow> {
    let mut relationships = Vec::new();
    for metrics in &source.files {
        for target in source.resolver.targets(metrics) {
            relationships.push(RelationshipRow {
                source: metrics.rel_path.clone(),
                target,
                weight: 1.0,
            });
        }
    }
    relationships
}

/// Rejects successful-but-empty architecture payloads.
fn has_relationship_evidence(value: &Value) -> bool {
    let record = record_value(value);
    if nonempty_string(field(record, "project")).is_none() {
        return false;
    }
    ["node_labels", "edge_types", "hotspots", "clusters"]
        .into_iter()
        .any(|key| !table_rows(field(record, key)).is_empty())
}

const CLUSTER_NODE_CAP: f64 = 8_000.0;
const GENERIC_CLUSTER_LABELS: [&str; 4] = ["app", "lib", "packages", "src"];
const GENERIC_BACKEND_NAMES: &[&str] = &[
    "all",
    "any",
    "append",
    "cat",
    "bool",
    "clear",
    "close",
    "connect",
    "concat",
    "describe",
    "dict",
    "eval",
    "execute",
    "expect",
    "exists",
    "fetch",
    "filter",
    "float",
    "from",
    "get",
    "handler",
    "html",
    "int",
    "isInstance",
    "items",
    "it",
    "json",
    "keys",
    "len",
    "list",
    "lower",
    "map",
    "max",
    "min",
    "open",
    "pop",
    "print",
    "range",
    "read",
    "read_text",
    "reject",
    "reshape",
    "resolve",
    "run",
    "send",
    "set",
    "sleep",
    "str",
    "sum",
    "test",
    "to",
    "transpose",
    "tuple",
    "unsqueeze",
    "update",
    "upper",
    "values",
    "write",
    "write_text",
    "yield",
];

/// Reads the backend's `hotspots`, dropping generic names; `call_share` is a symbol's fan-in as a fraction of all call edges.
pub fn most_called_symbols(
    architecture: &Architecture,
    source: &SourceContext,
) -> anyhow::Result<Vec<MostCalledSymbol>> {
    let call_edges = named_count(field(architecture, "edge_types"), "type", "CALLS");
    let mut symbols = Vec::new();
    for row in table_rows(field(architecture, "hotspots")) {
        let Some(qualified_name) = nonempty_string(field(row, "qn")) else {
            continue;
        };
        let name = symbol_name(qualified_name);
        if generic_backend_name(name) {
            continue;
        }
        let fan_in = number_field(field(row, "fan_in"));
        let symbol = resolve_source_symbol(source, name, Some(qualified_name));
        symbols.push(MostCalledSymbol {
            name: name.to_string(),
            file: symbol.map(|symbol| symbol.file.clone()),
            description: symbol
                .map(|symbol| symbol_description(source, symbol))
                .transpose()?
                .flatten(),
            call_share: match fan_in {
                Some(fan_in) if call_edges > 0.0 => Some(fan_in / call_edges),
                _ => None,
            },
        });
    }
    Ok(symbols)
}

struct ResolvedNode<'s> {
    symbol: &'s SourceSymbol,
    description: Option<String>,
}

/// `symbol_share` is members over analyzed functions, methods, and classes, and `internal_call_share` is the backend's cohesion; both are fractions.
pub fn cluster_summaries(
    architecture: &Architecture,
    source: &SourceContext,
) -> anyhow::Result<Vec<ClusterSummary>> {
    let node_labels = field(architecture, "node_labels");
    let analyzed_symbols = CLUSTER_NODE_CAP.min(
        named_count(node_labels, "label", "Function")
            + named_count(node_labels, "label", "Method")
            + named_count(node_labels, "label", "Class"),
    );
    let clusters = table_rows(field(architecture, "clusters"))
        .into_iter()
        .filter(|row| {
            nonempty_string(field(row, "label")).is_none_or(|label| !is_test_path(label))
        });
    let mut cluster_candidates: Vec<(ClusterSummary, String)> = Vec::new();
    for row in clusters {
        let names: Vec<String> = array_value(field(row, "top_nodes"))
            .iter()
            .filter_map(nonempty_string)
            .filter(|value| !generic_backend_name(value))
            .map(str::to_string)
            .collect();
        let top_nodes = unique_strings(&names);
        let mut resolved_nodes: Vec<ResolvedNode> = Vec::new();
        for name in &top_nodes {
            let Some(symbol) = resolve_source_symbol(source, name, None) else {
                continue;
            };
            resolved_nodes.push(ResolvedNode {
                symbol,
                description: symbol_description(source, symbol)?,
            });
        }
        let Some(first_node) = resolved_nodes.first() else {
            continue;
        };
        let anchor = resolved_nodes
            .iter()
            .find(|item| item.description.is_some())
            .unwrap_or(first_node);
        let members = number_field(field(row, "members"));
        let cohesion = number_field(field(row, "cohesion"));
        let files: Vec<&str> = resolved_nodes
            .iter()
            .map(|item| item.symbol.file.as_str())
            .collect();
        let shared_owner = common_owner_path(&files);
        let backend_label = nonempty_string(field(row, "label"));
        let anchor_name = anchor.symbol.name.clone();
        let label = shared_owner
            .or_else(|| {
                backend_label
                    .filter(|label| !project_wide_cluster_label(label, &source.root))
                    .map(str::to_string)
            })
            .unwrap_or_else(|| anchor_name.clone());
        cluster_candidates.push((
            ClusterSummary {
                label,
                description: anchor.description.clone(),
                symbol_share: match members {
                    Some(members) if analyzed_symbols > 0.0 => Some(members / analyzed_symbols),
                    _ => None,
                },
                internal_call_share: cohesion,
                top_nodes: resolved_nodes
                    .iter()
                    .map(|item| item.symbol.name.clone())
                    .collect(),
            },
            anchor_name,
        ));
    }
    let mut label_counts: IndexMap<String, usize> = IndexMap::new();
    for (cluster, _) in &cluster_candidates {
        *label_counts.entry(cluster.label.clone()).or_insert(0) += 1;
    }
    Ok(cluster_candidates
        .into_iter()
        .map(|(cluster, anchor_name)| {
            let label = if label_counts[&cluster.label] > 1
                || GENERIC_CLUSTER_LABELS.contains(&cluster.label.to_lowercase().as_str())
            {
                format!("{} — {anchor_name}", cluster.label)
            } else {
                cluster.label.clone()
            };
            ClusterSummary { label, ..cluster }
        })
        .collect())
}

/// Finds the deepest directory shared by resolved cluster symbols, of which there must be at least one; None unless it is at least two segments deep, so a bare `src` never labels a cluster.
fn common_owner_path(files: &[&str]) -> Option<String> {
    let directories: Vec<Vec<&str>> = files
        .iter()
        .map(|file| {
            let parts: Vec<&str> = file.split('/').collect();
            parts[..parts.len() - 1].to_vec()
        })
        .collect();
    let mut common_parts: Vec<&str> = Vec::new();
    for index in 0.. {
        let Some(part) = directories[0].get(index) else {
            break;
        };
        if directories
            .iter()
            .any(|directory| directory.get(index) != Some(part))
        {
            break;
        }
        common_parts.push(part);
    }
    (common_parts.len() > 1).then(|| common_parts.join("/"))
}

/// False only when the backend lists its indexed languages and the scanner parses all of them: each backend call starts a process, so such a project skips the definitions query.
fn indexes_unscanned_language(architecture: &Value) -> bool {
    let languages = table_rows(field(record_value(architecture), "languages"));
    languages.is_empty()
        || languages.iter().any(|row| {
            !SCANNED_LANGUAGES.contains(&nonempty_string(field(row, "language")).unwrap_or(""))
        })
}

fn named_count(value: &Value, name_key: &str, expected_name: &str) -> f64 {
    table_rows(value)
        .into_iter()
        .find(|item| nonempty_string(field(item, name_key)) == Some(expected_name))
        .and_then(|row| number_field(field(row, "count")))
        .unwrap_or(0.0)
}

/// Rows of an architecture table, which the transport has expanded into records.
fn table_rows(value: &Value) -> Vec<&Map<String, Value>> {
    array_value(field(record_value(value), "rows"))
        .iter()
        .map(record_value)
        .collect()
}

static QUALIFIER_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+\(.*", ""));

/// True for names that do not explain repository structure, judged on the last dotted segment once any ` (…)` qualifier is dropped: `pkg.utils.get (method)` → `get`, which is generic, as is any name starting `#`.
fn generic_backend_name(value: &str) -> bool {
    let stripped = QUALIFIER_SUFFIX.replace(value, "");
    let name = stripped.split('.').next_back().unwrap_or(value);
    name.starts_with('#') || GENERIC_BACKEND_NAMES.contains(&name)
}

static PATH_SEPARATORS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[\\/]+", ""));
static LEADING_DOTS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\.+", ""));

/// Detects backend labels derived from the repository path rather than a source owner; under `/work/acme/api` those are `api`, `acme-api`, and `work-acme-api`.
fn project_wide_cluster_label(label: &str, root: &str) -> bool {
    let parts: Vec<String> = PATH_SEPARATORS
        .split(root, None)
        .into_iter()
        .map(|part| LEADING_DOTS.replace(&part.to_lowercase(), ""))
        .filter(|part| !part.is_empty())
        .collect();
    let label = label.to_lowercase();
    (0..parts.len()).any(|index| parts[index..].join("-") == label)
}
