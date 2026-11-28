//! Outlines a directory's files and subdirectories in the fewest rendered bytes, collapsing wide levels into counted groups.

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::relative;
use crate::summary::schema::{StructuralOutline, StructuralReference};
use crate::summary::structural_reference::{
    explicit_reference, grouped_reference, render_structural_reference,
};
use crate::text_utils::compare_text;

use super::packages::is_conventional_surface;
use super::source_context::SourceContext;

/// A directory to outline: `label` names it in the output, `root` is its project-relative path.
#[derive(Debug, Clone, PartialEq)]
pub struct OutlineDirectory {
    pub label: String,
    pub root: String,
}

/// Keeps only directories whose outline has a counted group; one that lists a few plain files adds nothing to the role rows.
pub fn structural_outlines(
    source: &SourceContext,
    directories: &[OutlineDirectory],
) -> Vec<StructuralOutline> {
    let mut outlines: Vec<StructuralOutline> = directories
        .iter()
        .map(|directory| StructuralOutline {
            boundary: directory.label.clone(),
            items: structural_outline_items(source, &directory.root),
        })
        .filter(|outline| outline.items.iter().any(StructuralReference::is_group))
        .collect();
    outlines.sort_by(|left, right| compare_text(&left.boundary, &right.boundary));
    outlines
}

/// Chooses the shortest hierarchical path description while preserving root-level files.
fn structural_outline_items(source: &SourceContext, root: &str) -> Vec<StructuralReference> {
    let mut tree = StructuralPathTree::default();
    let prefix = format!("{root}/");
    for metrics in &source.files {
        if !metrics.rel_path.starts_with(&prefix) {
            continue;
        }
        let relative = relative(root, &metrics.rel_path);
        let mut parts: Vec<&str> = relative
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let Some(file) = parts.pop() else {
            continue;
        };
        let mut node = &mut tree;
        for part in parts {
            node = node.children.entry(part.to_string()).or_default();
        }
        if !is_conventional_surface(&metrics.rel_path) {
            node.files.insert(file.to_string());
        }
    }
    summarize_structural_root(&tree)
}

#[derive(Default)]
struct StructuralPathTree {
    files: IndexSet<String>,
    children: IndexMap<String, StructuralPathTree>,
}

/// Keeps direct files while optionally collapsing a wide set of child directories.
fn summarize_structural_root(tree: &StructuralPathTree) -> Vec<StructuralReference> {
    let direct: Vec<StructuralReference> = sorted_text(tree.files.iter())
        .iter()
        .map(|file| explicit_reference(file))
        .collect();
    let child_names = sorted_text(tree.children.keys());
    let expanded: Vec<StructuralReference> = child_names
        .iter()
        .flat_map(|child| summarize_structural_directory(&tree.children[child], child))
        .collect();
    if child_names.len() > 3 {
        let collapsed = grouped_reference("*/", &child_names);
        if structural_reference_bytes(std::slice::from_ref(&collapsed))
            < structural_reference_bytes(&expanded)
        {
            return [direct, vec![collapsed]].concat();
        }
    }
    let mut references = [direct, expanded].concat();
    references.sort_by(|left, right| compare_text(left.label(), right.label()));
    references
}

/// Recursively expands a directory only while doing so costs less than one counted group.
fn summarize_structural_directory(
    tree: &StructuralPathTree,
    prefix: &str,
) -> Vec<StructuralReference> {
    let direct: Vec<StructuralReference> = sorted_text(tree.files.iter())
        .iter()
        .map(|file| explicit_reference(&format!("{prefix}/{file}")))
        .collect();
    let child_names = sorted_text(tree.children.keys());
    let nested: Vec<StructuralReference> = child_names
        .iter()
        .flat_map(|child| {
            summarize_structural_directory(&tree.children[child], &format!("{prefix}/{child}"))
        })
        .collect();
    let mut expanded = [direct, nested].concat();
    expanded.sort_by(|left, right| compare_text(left.label(), right.label()));
    let members = sorted_text(tree.files.iter().chain(&child_names));
    if members.len() > 3 {
        let collapsed = grouped_reference(&format!("{prefix}/*"), &members);
        if structural_reference_bytes(std::slice::from_ref(&collapsed))
            < structural_reference_bytes(&expanded)
        {
            return vec![collapsed];
        }
    }
    if expanded.is_empty() {
        vec![explicit_reference(prefix)]
    } else {
        expanded
    }
}

fn sorted_text<'a>(values: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut sorted: Vec<String> = values.cloned().collect();
    sorted.sort_by(|left, right| compare_text(left, right));
    sorted
}

/// Measures the exact rendered payload used to choose between path representations.
fn structural_reference_bytes(references: &[StructuralReference]) -> usize {
    references
        .iter()
        .map(render_structural_reference)
        .collect::<Vec<_>>()
        .join(", ")
        .len()
}
