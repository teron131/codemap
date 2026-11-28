//! Renders the summary as Markdown in a fixed order: overview, structure, most-called symbols, clusters, then public API.

use std::cmp::Reverse;
use std::sync::LazyLock;

use crate::number_utils::to_fixed;
use crate::path_utils::{basename, dirname, relative};
use crate::regex_utils::JsRegex;
use crate::source::extraction::backend_only_coverage_line;
use crate::text_utils::{js_trim, unique_strings};

use super::architecture::module_stem;
use super::schema::{
    ClusterSummary, LanguageSummary, MostCalledSymbol, PublicSurface, ReadmeSection,
    RepositorySummary, StructuralOutline, StructuralRole, StructuralRoleKind,
};
use super::structural_reference::render_structural_reference;

struct PublicApiNode {
    label: String,
    description: Option<String>,
    exports: Vec<String>,
    inline_modules: Vec<String>,
    children: Vec<PublicApiNode>,
}

/// One selected surface; `parent` and `children` are indices into the same node list.
struct PublicSurfaceNode<'s> {
    surface: &'s PublicSurface,
    scope: String,
    parent: Option<usize>,
    children: Vec<usize>,
}

const PUBLIC_API_LEVELS: usize = 3;

static WHITESPACE_RUN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+", "g"));
static TRAILING_PERIOD: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.$", ""));

pub fn render_summary_text(summary: &RepositorySummary) -> String {
    let mut lines = vec![format!("# {}", summary.project)];
    append_overview(&mut lines, &summary.readme, &summary.languages);
    if !summary.backend_only_languages.is_empty() {
        lines.push(backend_only_coverage_line(&summary.backend_only_languages));
    }
    append_structure(
        &mut lines,
        &summary.structural_roles,
        &summary.structural_outlines,
    );
    append_most_called(&mut lines, &summary.most_called);
    append_clusters(&mut lines, &summary.clusters);
    if let Some(outage) = &summary.backend_outage {
        let reason = outage.reason.as_deref().map(|reason| {
            TRAILING_PERIOD.replace(js_trim(&WHITESPACE_RUN.replace(reason, " ")), "")
        });
        let explanation = match reason {
            Some(reason) if !reason.is_empty() => format!(" Reason: {reason}."),
            _ => String::new(),
        };
        lines.push(String::new());
        lines.push(format!(
            "_Codebase Memory unavailable; most-called symbols and clusters omitted.{explanation}_"
        ));
    }
    append_public_api(&mut lines, &summary.public_surfaces);
    format!("{}\n", lines.join("\n"))
}

fn append_structure(
    lines: &mut Vec<String>,
    roles: &[StructuralRole],
    outlines: &[StructuralOutline],
) {
    if roles.is_empty() && outlines.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push("## Structural Signals — role · imports".to_string());
    for role in roles {
        let boundary = &role.boundary;
        let related = role
            .related
            .iter()
            .map(render_structural_reference)
            .collect::<Vec<_>>()
            .join(", ");
        let imported_by = |share: Option<f64>| match share {
            None => String::new(),
            Some(share) => format!(" · imported by {} of modules", format_percent(share)),
        };
        lines.push(match role.kind {
            StructuralRoleKind::Entry => format!("- entry · {boundary} → {related}"),
            StructuralRoleKind::Coordination => format!("- coordination · {boundary} → {related}"),
            StructuralRoleKind::Core { share } => {
                format!("- core · {boundary} ↔ {related}{}", imported_by(share))
            }
            StructuralRoleKind::Foundation { share } => {
                format!(
                    "- foundation · {related} → {boundary}{}",
                    imported_by(share)
                )
            }
        });
    }
    for outline in outlines {
        lines.push(format!("- inside {}", outline.boundary));
        let direct_items: Vec<_> = outline
            .items
            .iter()
            .filter(|item| !item.is_group())
            .collect();
        let mut rendered_children: Vec<String> = Vec::new();
        if !direct_items.is_empty() {
            rendered_children.push(
                direct_items
                    .into_iter()
                    .map(render_structural_reference)
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        for group in outline.items.iter().filter(|item| item.is_group()) {
            rendered_children.push(render_structural_reference(group));
        }
        for (index, child) in rendered_children.iter().enumerate() {
            let branch = if index == rendered_children.len() - 1 {
                "└─"
            } else {
                "├─"
            };
            lines.push(format!("  {branch} {child}"));
        }
    }
}

fn append_overview(
    lines: &mut Vec<String>,
    sections: &[ReadmeSection],
    languages: &[LanguageSummary],
) {
    if sections.is_empty() && languages.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push("## Overview".to_string());
    let outline: Vec<_> = sections.iter().filter(|item| item.level > 0).collect();
    if !outline.is_empty() {
        lines.push(String::new());
        lines.push("### README Outline".to_string());
        for section in outline {
            lines.push(format!(
                "{}- {}",
                "  ".repeat(section.level.saturating_sub(1)),
                section.title
            ));
        }
    }
    for section in sections.iter().filter(|item| !item.content.is_empty()) {
        lines.push(String::new());
        lines.push(format!("### {}", section.title));
        lines.extend(section.content.iter().cloned());
    }
    if !languages.is_empty() {
        lines.push(String::new());
        lines.push("### Languages".to_string());
        lines.push(
            languages
                .iter()
                .map(|language| format!("{} {}", language.name, format_percent(language.share)))
                .collect::<Vec<_>>()
                .join(" · "),
        );
    }
}

fn append_public_api(lines: &mut Vec<String>, surfaces: &[PublicSurface]) {
    if surfaces.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push(
        "## Public API — selected by shallowest entry, most importers, most modules exposed"
            .to_string(),
    );
    lines.push("Defining exports shown where clear.".to_string());
    for node in public_api_tree(surfaces) {
        lines.push(render_public_api_node(&node));
        append_public_api_children(lines, &node, "");
    }
}

/// Nests the selected surfaces without collecting additional API entries.
fn public_api_tree(surfaces: &[PublicSurface]) -> Vec<PublicApiNode> {
    let mut surface_nodes: Vec<PublicSurfaceNode> = surfaces
        .iter()
        .map(|surface| PublicSurfaceNode {
            surface,
            scope: public_surface_scope(&surface.file),
            parent: None,
            children: Vec::new(),
        })
        .collect();
    for index in 0..surface_nodes.len() {
        let scope = &surface_nodes[index].scope;
        // Every candidate scope is a prefix of `scope`, so the longest by bytes is the nearest ancestor; `min_by_key` keeps the first of equal scopes.
        let parent = (0..surface_nodes.len())
            .filter(|&candidate| {
                candidate != index
                    && scope.starts_with(&format!("{}/", surface_nodes[candidate].scope))
            })
            .min_by_key(|&candidate| Reverse(surface_nodes[candidate].scope.len()));
        if let Some(parent) = parent {
            surface_nodes[index].parent = Some(parent);
            surface_nodes[parent].children.push(index);
        }
    }
    surface_nodes
        .iter()
        .filter(|node| node.parent.is_none())
        .map(|node| {
            let mut root = public_api_node(&node.surface.file, node.surface.description.clone());
            populate_public_api_node(&mut root, &surface_nodes, node, 1);
            root
        })
        .collect()
}

fn populate_public_api_node(
    target_node: &mut PublicApiNode,
    surface_nodes: &[PublicSurfaceNode],
    surface_node: &PublicSurfaceNode,
    depth: usize,
) {
    for module in &surface_node.surface.modules {
        let (node, _) = insert_public_api_path(target_node, &module.label, depth);
        node.exports =
            unique_strings(&[node.exports.as_slice(), module.exports.as_slice()].concat());
    }
    for &child_index in &surface_node.children {
        let child = &surface_nodes[child_index];
        let relative = relative_public_surface_path(&surface_node.scope, child);
        let (node, inserted_depth) = insert_public_api_path(target_node, &relative, depth);
        if node.description.is_none() {
            node.description = child.surface.description.clone();
        }
        populate_public_api_node(node, surface_nodes, child, inserted_depth);
    }
}

/// Uses directory names for package entries and module stems for nested source files: below the `src` scope, `src/api/index.ts` → `api` and `src/api/routes.ts` → `api/routes`.
fn relative_public_surface_path(parent_scope: &str, child: &PublicSurfaceNode) -> String {
    let relative = relative(parent_scope, &child.scope);
    if child.scope != child.surface.file {
        return relative;
    }
    let dirname = dirname(&relative);
    let basename = basename(&relative, None);
    let stem = module_stem(&basename);
    if dirname == "." {
        stem
    } else {
        format!("{dirname}/{stem}")
    }
}

static SCOPED_PACKAGE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^@[^/]+\/", ""));

/// Inserts `value` as one nested node per `/` segment, joining the segments past `PUBLIC_API_LEVELS` into the deepest one: below a depth-1 node, `a/b/c/d` → `a` › `b/c/d`. A value starting `@/` or `@scope/` stays one node whole, and one inserted at the level limit becomes an inline module of `parent` instead.
fn insert_public_api_path<'n>(
    parent: &'n mut PublicApiNode,
    value: &str,
    parent_depth: usize,
) -> (&'n mut PublicApiNode, usize) {
    if parent_depth >= PUBLIC_API_LEVELS {
        if !parent.inline_modules.iter().any(|module| module == value) {
            parent.inline_modules.push(value.to_string());
        }
        return (parent, parent_depth);
    }
    let remaining_levels = PUBLIC_API_LEVELS - parent_depth;
    let raw_parts: Vec<&str> = if value.starts_with("@/") || SCOPED_PACKAGE.test(value) {
        vec![value]
    } else {
        value.split('/').collect()
    };
    let parts: Vec<String> = raw_parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(String::from)
        .collect();
    let displayed_parts = if parts.len() <= remaining_levels {
        parts
    } else {
        let mut displayed = parts[..remaining_levels - 1].to_vec();
        displayed.push(parts[remaining_levels - 1..].join("/"));
        displayed
    };
    let mut node = parent;
    let mut depth = parent_depth;
    for label in displayed_parts {
        let position = match node
            .children
            .iter()
            .position(|candidate| candidate.label == label)
        {
            Some(position) => position,
            None => {
                node.children.push(public_api_node(&label, None));
                node.children.len() - 1
            }
        };
        node = &mut node.children[position];
        depth += 1;
    }
    (node, depth)
}

fn public_api_node(label: &str, description: Option<String>) -> PublicApiNode {
    PublicApiNode {
        label: label.to_string(),
        description,
        exports: Vec::new(),
        inline_modules: Vec::new(),
        children: Vec::new(),
    }
}

/// An `index` file with one suffix, optionally after `.d`, or `__init__.py`: `index.ts` and `index.d.ts` match, `index.test.ts` does not.
static PACKAGE_ENTRY_FILE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(?:index(?:\.d)?\.[^.]+|__init__\.py)$", ""));

/// Treats conventional package entry files as the scope they publicly represent.
fn public_surface_scope(file: &str) -> String {
    let basename = basename(file, None);
    if PACKAGE_ENTRY_FILE.test(&basename) {
        dirname(file)
    } else {
        file.to_string()
    }
}

fn render_public_api_node(node: &PublicApiNode) -> String {
    let mut details: Vec<String> = Vec::new();
    if let Some(description) = &node.description {
        details.push(WHITESPACE_RUN.replace(description, " "));
    }
    if !node.inline_modules.is_empty() {
        details.push(format!("modules: {}", node.inline_modules.join(", ")));
    }
    let detail_suffix = if details.is_empty() {
        String::new()
    } else {
        format!(" — {}", details.join("; "))
    };
    let export_names = if node.exports.is_empty() {
        String::new()
    } else {
        format!(": {}", node.exports.join(", "))
    };
    format!("{}{export_names}{detail_suffix}", node.label)
}

/// Adds explicit tree branches so hierarchy survives plain-text and Markdown viewing.
fn append_public_api_children(lines: &mut Vec<String>, parent: &PublicApiNode, prefix: &str) {
    for (index, child) in parent.children.iter().enumerate() {
        let is_last = index == parent.children.len() - 1;
        lines.push(format!(
            "{prefix}{} {}",
            if is_last { "└─" } else { "├─" },
            render_public_api_node(child)
        ));
        append_public_api_children(
            lines,
            child,
            &format!("{prefix}{}", if is_last { "   " } else { "│  " }),
        );
    }
}

fn append_most_called(lines: &mut Vec<String>, symbols: &[MostCalledSymbol]) {
    if symbols.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push("## Most Called — symbol · location · share of all calls".to_string());
    for symbol in symbols {
        let location = symbol.file.as_deref().unwrap_or("—");
        let share = match symbol.call_share {
            None => "frequent".to_string(),
            Some(call_share) => format_percent(call_share),
        };
        let description = match &symbol.description {
            None => String::new(),
            Some(description) => format!(" · {description}"),
        };
        lines.push(format!(
            "- {} · {location} · {share}{description}",
            symbol.name
        ));
    }
}

fn append_clusters(lines: &mut Vec<String>, clusters: &[ClusterSummary]) {
    if clusters.is_empty() {
        return;
    }
    lines.push(String::new());
    lines.push("## Clusters — label · share of symbols · internal calls".to_string());
    for cluster in clusters {
        let symbol_share = cluster.symbol_share.map_or("—".to_string(), format_percent);
        let internal_calls = cluster
            .internal_call_share
            .map_or("—".to_string(), format_percent);
        lines.push(format!(
            "- {} · {symbol_share} · {internal_calls}",
            cluster.label
        ));
        let detail = match &cluster.description {
            Some(description) => description.clone(),
            None => cluster.top_nodes.join(", "),
        };
        if !detail.is_empty() {
            lines.push(format!("  └─ {detail}"));
        }
    }
}

/// Shows at most one decimal, as in `0.123` → `12.3%`, with `100%` from 99.95% up and `<0.1%` for tiny positive ratios.
fn format_percent(ratio: f64) -> String {
    let percentage = ratio * 100.0;
    if percentage >= 99.95 {
        return "100%".to_string();
    }
    if percentage > 0.0 && percentage < 0.1 {
        return "<0.1%".to_string();
    }
    let fixed = to_fixed(percentage, 1);
    format!("{}%", fixed.strip_suffix(".0").unwrap_or(&fixed))
}
