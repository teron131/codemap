//! Derives the summary skeleton: package or feature boundaries, one winner per structural role, and which boundaries get an outline.

use std::borrow::Cow;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use crate::number_utils::numeric_order;
use crate::path_utils::{basename, dirname, is_within_directory, path_depth, relative};
use crate::regex_utils::JsRegex;
use crate::summary::schema::{
    StructuralOutline, StructuralReference, StructuralRole, StructuralRoleKind,
};
use crate::summary::structural_reference::{explicit_reference, grouped_reference};
use crate::text_utils::compare_text;

use super::outlines::{OutlineDirectory, structural_outlines};
use super::packages::{SourcePackage, declared_surfaces, is_conventional_surface};
use super::relationships::RelationshipRow;
use super::source_context::SourceContext;

/// `id` is the boundary's entry file when it has one, and a `package:` or `module:` key otherwise; `package` marks a package boundary, whose `root` is its package's root.
#[derive(Debug)]
struct StructuralBoundary {
    id: String,
    label: String,
    root: String,
    declared: bool,
    package: bool,
}

struct BoundaryEdge<'b> {
    source: &'b StructuralBoundary,
    target: &'b StructuralBoundary,
    weight: f64,
}

#[derive(Clone, Copy)]
enum Endpoint {
    Source,
    Target,
}

impl<'b> BoundaryEdge<'b> {
    fn endpoint(&self, endpoint: Endpoint) -> &'b StructuralBoundary {
        match endpoint {
            Endpoint::Source => self.source,
            Endpoint::Target => self.target,
        }
    }
}

pub struct StructuralSummary {
    pub roles: Vec<StructuralRole>,
    pub outlines: Vec<StructuralOutline>,
}

/// Picks at most one boundary per structural role.
///
/// 1. Aggregate backend and working-tree imports, plus dependencies between in-repo packages, into cross-boundary edges.
/// 2. Entry: the declared boundary with the widest two-hop reach.
/// 3. Coordination: the boundary importing the most others, at least two, unless that repeats the entry.
/// 4. Foundation: the boundary imported by the most others, at least two; when it is also the coordinator, the two merge into one core role.
///
/// A tie that relationship weight cannot break leaves its role out.
pub fn structural_summary(
    backend_relationships: &[RelationshipRow],
    source: &SourceContext,
    packages: &[SourcePackage],
    working_tree_relationships: &[RelationshipRow],
) -> StructuralSummary {
    let primary_root = primary_source_root(source);
    let boundaries = structural_boundaries(source, packages, primary_root.as_deref());
    let relationships: Vec<&RelationshipRow> = backend_relationships
        .iter()
        .chain(working_tree_relationships)
        .collect();
    let edges = boundary_edges(&relationships, source, &boundaries, packages);
    if edges.is_empty() {
        return StructuralSummary {
            roles: Vec::new(),
            outlines: Vec::new(),
        };
    }

    let outgoing = grouped_boundary_edges(&edges, Endpoint::Source);
    let incoming = grouped_boundary_edges(&edges, Endpoint::Target);
    let connected_boundaries: IndexSet<&str> = edges
        .iter()
        .flat_map(|edge| [edge.source.id.as_str(), edge.target.id.as_str()])
        .collect();
    let mut roles: Vec<StructuralRole> = Vec::new();

    let no_edges: Vec<&BoundaryEdge> = Vec::new();
    let outgoing_of = |id: &str| outgoing.get(id).unwrap_or(&no_edges);
    let entry_reach: Vec<(&StructuralBoundary, IndexSet<&str>, f64)> = boundaries
        .iter()
        .filter(|boundary| boundary.declared && !outgoing_of(&boundary.id).is_empty())
        .map(|boundary| {
            (
                boundary,
                two_hop_reach(boundary, &outgoing),
                edge_weight(outgoing_of(&boundary.id)),
            )
        })
        .collect();
    let entry = unique_role_winner(
        &entry_reach,
        |candidate| candidate.1.len() as f64,
        |candidate| candidate.2,
    );
    if let Some((boundary, _, _)) = entry {
        roles.push(StructuralRole {
            kind: StructuralRoleKind::Entry,
            boundary: boundary.label.clone(),
            related: related_references(outgoing_of(&boundary.id), Endpoint::Target),
        });
    }

    let coordinators: Vec<(&StructuralBoundary, &Vec<&BoundaryEdge>, f64)> = outgoing
        .values()
        .filter(|edges| edges.len() >= 2)
        .map(|edges| (edges[0].source, edges, edge_weight(edges)))
        .collect();
    let coordinator = unique_role_winner(
        &coordinators,
        |candidate| candidate.1.len() as f64,
        |candidate| candidate.2,
    );
    if let Some((boundary, edges, _)) = coordinator {
        let boundary = boundary.label.clone();
        let related = related_references(edges, Endpoint::Target);
        if !roles
            .iter()
            .any(|role| role.boundary == boundary && role.related == related)
        {
            roles.push(StructuralRole {
                kind: StructuralRoleKind::Coordination,
                boundary,
                related,
            });
        }
    }

    let foundations: Vec<(&StructuralBoundary, &Vec<&BoundaryEdge>, f64)> = incoming
        .values()
        .filter(|edges| edges.len() >= 2)
        .map(|edges| (edges[0].target, edges, edge_weight(edges)))
        .collect();
    let foundation = unique_role_winner(
        &foundations,
        |candidate| candidate.1.len() as f64,
        |candidate| candidate.2,
    );
    if let Some((boundary, edges, _)) = foundation {
        let boundary = boundary.label.clone();
        let related = related_references(edges, Endpoint::Source);
        let share = (connected_boundaries.len() > 1)
            .then(|| edges.len() as f64 / (connected_boundaries.len() - 1) as f64);
        let coordination = roles.iter_mut().find(|role| {
            matches!(role.kind, StructuralRoleKind::Coordination) && role.boundary == boundary
        });
        if let Some(coordination) = coordination {
            coordination.kind = StructuralRoleKind::Core { share };
            let mut combined = coordination.related.clone();
            combined.extend(related);
            coordination.related = unique_structural_references(combined);
        } else {
            roles.push(StructuralRole {
                kind: StructuralRoleKind::Foundation { share },
                boundary,
                related,
            });
        }
    }
    let outlined = outlined_boundaries(&boundaries, &roles, primary_root.as_deref());
    StructuralSummary {
        outlines: structural_outlines(source, &outlined),
        roles,
    }
}

/// The largest of `values` and 0, or NaN when any value is NaN, so a NaN breadth or weight leaves no role winner.
fn js_max(values: impl Iterator<Item = f64>) -> f64 {
    values.fold(0.0, |maximum, value| {
        if maximum.is_nan() || value.is_nan() {
            f64::NAN
        } else {
            maximum.max(value)
        }
    })
}

/// Returns one unambiguous role winner by breadth, then relationship weight.
fn unique_role_winner<T>(
    candidates: &[T],
    breadth: impl Fn(&T) -> f64,
    weight: impl Fn(&T) -> f64,
) -> Option<&T> {
    let max_breadth = js_max(candidates.iter().map(&breadth));
    let broadest: Vec<&T> = candidates
        .iter()
        .filter(|candidate| breadth(candidate) == max_breadth)
        .collect();
    let max_weight = js_max(broadest.iter().map(|candidate| weight(candidate)));
    let winners: Vec<&T> = broadest
        .into_iter()
        .filter(|candidate| weight(candidate) == max_weight)
        .collect();
    if winners.len() == 1 {
        Some(winners[0])
    } else {
        None
    }
}

/// Prefers a top-level Python package holding a strict majority of files, otherwise the deepest directory holding one.
fn primary_source_root(source: &SourceContext) -> Option<String> {
    if source.files.is_empty() {
        return None;
    }
    let half = source.files.len() as f64 / 2.0;
    let paths = || source.files.iter().map(|file| file.rel_path.as_str());
    let init_dirs: IndexSet<String> = paths()
        .filter(|file| basename(file, None) == "__init__.py")
        .map(dirname)
        .collect();
    let mut package_counts: IndexMap<&str, usize> = init_dirs
        .iter()
        .filter(|root| !init_dirs.contains(&dirname(root)))
        .map(|root| (root.as_str(), 0))
        .collect();
    if !package_counts.is_empty() {
        for file in paths() {
            // With package roots at pkg and pkg/gap/sub, pkg/gap/sub/a.py counts toward both.
            for ancestor in file
                .match_indices('/')
                .map(|(end, _)| &file[..end])
                .chain(std::iter::once(file))
            {
                if let Some(count) = package_counts.get_mut(ancestor) {
                    *count += 1;
                }
            }
        }
    }
    let mut top_package_roots: Vec<_> = package_counts
        .into_iter()
        .filter(|(_, count)| *count as f64 > half)
        .collect();
    top_package_roots.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then_with(|| path_depth(left.0).cmp(&path_depth(right.0)))
            .then_with(|| compare_text(left.0, right.0))
    });
    if let Some((root, _)) = top_package_roots.first() {
        return Some((*root).to_owned());
    }
    let mut counts: IndexMap<String, usize> = IndexMap::new();
    for file in paths() {
        let directory = dirname(file);
        let parts: Vec<&str> = directory
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        for length in 1..=parts.len() {
            *counts.entry(parts[..length].join("/")).or_insert(0) += 1;
        }
    }
    let mut majority: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(_, count)| *count as f64 > half)
        .collect();
    majority.sort_by(|left, right| {
        path_depth(&right.0)
            .cmp(&path_depth(&left.0))
            .then_with(|| right.1.cmp(&left.1))
            .then_with(|| compare_text(&left.0, &right.0))
    });
    majority.into_iter().next().map(|(root, _)| root)
}

/// Chooses package boundaries for workspaces and feature boundaries for one-package repositories.
fn structural_boundaries(
    source: &SourceContext,
    packages: &[SourcePackage],
    primary_root: Option<&str>,
) -> Vec<StructuralBoundary> {
    if packages.len() > 1 {
        let mut boundaries: Vec<StructuralBoundary> = packages
            .iter()
            .map(|package| StructuralBoundary {
                id: format!(
                    "package:{}",
                    if package.root.is_empty() {
                        "."
                    } else {
                        &package.root
                    }
                ),
                label: if !package.root.is_empty() {
                    package.root.clone()
                } else {
                    package
                        .names
                        .first()
                        .filter(|name| !name.is_empty())
                        .cloned()
                        .unwrap_or_else(|| ".".to_string())
                },
                root: package.root.clone(),
                declared: package.root.is_empty() && package.declared,
                package: true,
            })
            .collect();
        sort_deepest_first(&mut boundaries);
        return boundaries;
    }

    let Some(primary_root) = primary_root else {
        return Vec::new();
    };
    let declared_surfaces = declared_surfaces(packages);
    let prefix = format!("{primary_root}/");
    let mut child_roots: IndexSet<String> = IndexSet::new();
    let mut owns_root_files = false;
    for file in source.files_by_path.keys() {
        if file == primary_root {
            owns_root_files = true;
            continue;
        }
        let Some(suffix) = file.strip_prefix(&prefix) else {
            continue;
        };
        // An inventory path under pkg is already relative after removing pkg/. Backend paths such as pkg/../pkg/a.rs still need normalization.
        let relative_path = if suffix
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
        {
            Cow::Borrowed(suffix)
        } else {
            Cow::Owned(relative(primary_root, file))
        };
        let mut pieces = relative_path.split('/');
        let child = pieces.next().unwrap_or("");
        let nested = pieces.next();
        if !child.is_empty() && nested.is_some() {
            child_roots.insert(format!("{primary_root}/{child}"));
        } else {
            owns_root_files = true;
        }
    }
    let mut roots: Vec<String> = child_roots.into_iter().collect();
    if owns_root_files {
        roots.push(primary_root.to_string());
    }
    let mut boundaries: Vec<StructuralBoundary> = roots
        .into_iter()
        .map(|root| {
            let surface = source
                .files
                .iter()
                .find(|metrics| {
                    dirname(&metrics.rel_path) == root && is_conventional_surface(&metrics.rel_path)
                })
                .map(|metrics| metrics.rel_path.clone());
            StructuralBoundary {
                id: surface.unwrap_or_else(|| format!("module:{root}")),
                label: root.clone(),
                declared: declared_surfaces
                    .iter()
                    .any(|file| is_within_directory(file, &root)),
                root,
                package: false,
            }
        })
        .collect();
    sort_deepest_first(&mut boundaries);
    boundaries
}

fn sort_deepest_first(boundaries: &mut [StructuralBoundary]) {
    boundaries.sort_by(|left, right| {
        path_depth(&right.root)
            .cmp(&path_depth(&left.root))
            .then_with(|| compare_text(&left.id, &right.id))
    });
}

/// Aggregates file-level imports and in-repo package dependencies into weighted cross-boundary edges.
fn boundary_edges<'b>(
    relationships: &[&RelationshipRow],
    source: &SourceContext,
    boundaries: &'b [StructuralBoundary],
    packages: &[SourcePackage],
) -> Vec<BoundaryEdge<'b>> {
    let mut edges_by_pair: IndexMap<String, BoundaryEdge<'b>> = IndexMap::new();
    for row in relationships {
        if !source.files_by_path.contains_key(&row.source)
            || !source.files_by_path.contains_key(&row.target)
        {
            continue;
        }
        let (Some(source_boundary), Some(target_boundary)) = (
            owning_boundary(&row.source, boundaries),
            owning_boundary(&row.target, boundaries),
        ) else {
            continue;
        };
        if std::ptr::eq(source_boundary, target_boundary) {
            continue;
        }
        add_boundary_weight(
            &mut edges_by_pair,
            source_boundary,
            target_boundary,
            row.weight,
        );
    }
    let mut packages_by_name: IndexMap<String, &SourcePackage> = IndexMap::new();
    for package in packages {
        for name in &package.names {
            packages_by_name.insert(normalized_package_name(name), package);
        }
    }
    for package in packages {
        let Some(source_boundary) = boundaries
            .iter()
            .find(|boundary| boundary.package && boundary.root == package.root)
        else {
            continue;
        };
        for dependency in &package.dependencies {
            let Some(target_package) = packages_by_name.get(&normalized_package_name(dependency))
            else {
                continue;
            };
            let target_boundary = boundaries
                .iter()
                .find(|boundary| boundary.package && boundary.root == target_package.root);
            if let Some(target_boundary) = target_boundary
                && !std::ptr::eq(target_boundary, source_boundary)
            {
                add_boundary_weight(&mut edges_by_pair, source_boundary, target_boundary, 1.0);
            }
        }
    }
    let mut edges: Vec<BoundaryEdge<'b>> = edges_by_pair.into_values().collect();
    edges.sort_by(|left, right| {
        numeric_order(right.weight, left.weight)
            .then_with(|| compare_text(&left.source.label, &right.source.label))
            .then_with(|| compare_text(&left.target.label, &right.target.label))
    });
    edges
}

fn add_boundary_weight<'b>(
    edges_by_pair: &mut IndexMap<String, BoundaryEdge<'b>>,
    source: &'b StructuralBoundary,
    target: &'b StructuralBoundary,
    weight: f64,
) {
    let key = format!("{}\0{}", source.id, target.id);
    let existing = edges_by_pair.get(&key).map_or(0.0, |edge| edge.weight);
    edges_by_pair.insert(
        key,
        BoundaryEdge {
            source,
            target,
            weight: existing + weight,
        },
    );
}

/// Maps a source file to the deepest boundary that contains it, relying on `boundaries` arriving deepest first.
fn owning_boundary<'b>(
    file: &str,
    boundaries: &'b [StructuralBoundary],
) -> Option<&'b StructuralBoundary> {
    boundaries
        .iter()
        .find(|boundary| is_within_directory(file, &boundary.root))
}

/// Groups boundary edges by the chosen endpoint while retaining importance order.
fn grouped_boundary_edges<'e, 'b>(
    edges: &'e [BoundaryEdge<'b>],
    endpoint: Endpoint,
) -> IndexMap<String, Vec<&'e BoundaryEdge<'b>>> {
    let mut grouped: IndexMap<String, Vec<&BoundaryEdge>> = IndexMap::new();
    for edge in edges {
        grouped
            .entry(edge.endpoint(endpoint).id.clone())
            .or_default()
            .push(edge);
    }
    grouped
}

/// Totals graph relationship strength only to resolve equal module reach.
fn edge_weight(edges: &[&BoundaryEdge]) -> f64 {
    edges.iter().fold(0.0, |total, edge| total + edge.weight)
}

/// Measures the distinct module territory exposed by an entry in two graph steps.
fn two_hop_reach<'a>(
    boundary: &StructuralBoundary,
    outgoing: &'a IndexMap<String, Vec<&BoundaryEdge>>,
) -> IndexSet<&'a str> {
    let mut reached = IndexSet::new();
    for edge in outgoing.get(&boundary.id).into_iter().flatten() {
        reached.insert(edge.target.id.as_str());
        for nested in outgoing.get(&edge.target.id).into_iter().flatten() {
            reached.insert(nested.target.id.as_str());
        }
    }
    reached
}

/// Lists opposite boundaries while compacting one dominant repeated parent path.
fn related_references(edges: &[&BoundaryEdge], endpoint: Endpoint) -> Vec<StructuralReference> {
    let package_edges: Vec<&BoundaryEdge> = edges
        .iter()
        .copied()
        .filter(|edge| edge.endpoint(endpoint).package)
        .collect();
    let mut by_parent: IndexMap<String, Vec<&BoundaryEdge>> = IndexMap::new();
    for edge in &package_edges {
        let root = &edge.endpoint(endpoint).root;
        let parent = dirname(root);
        if parent == "." {
            continue;
        }
        by_parent.entry(parent).or_default().push(edge);
    }
    let mut families: Vec<(&String, &Vec<&BoundaryEdge>)> = by_parent
        .iter()
        .filter(|(parent, sibling_edges)| {
            sibling_edges.len() > 3
                && sibling_edges.len() > package_edges.len() - sibling_edges.len()
                && (matches!(endpoint, Endpoint::Source) || path_depth(parent) >= 2)
        })
        .collect();
    families.sort_by(|left, right| {
        right
            .1
            .len()
            .cmp(&left.1.len())
            .then_with(|| compare_text(left.0, right.0))
    });
    let Some((parent, family_edges)) = families.first() else {
        return edges
            .iter()
            .map(|edge| explicit_reference(&edge.endpoint(endpoint).label))
            .collect();
    };
    let group_label = format!("{parent}/*");
    let mut references: Vec<StructuralReference> = Vec::new();
    for edge in edges {
        if family_edges
            .iter()
            .any(|member| std::ptr::eq(*member, *edge))
        {
            if !references
                .iter()
                .any(|reference| reference.label() == group_label)
            {
                let mut members: Vec<String> = family_edges
                    .iter()
                    .map(|item| relative(parent, &item.endpoint(endpoint).label))
                    .collect();
                members.sort_by(|left, right| compare_text(left, right));
                references.push(grouped_reference(&group_label, &members));
            }
        } else {
            references.push(explicit_reference(&edge.endpoint(endpoint).label));
        }
    }
    references
}

/// Outlines only feature boundaries a role names, never the primary root itself; package workspaces get none.
fn outlined_boundaries(
    boundaries: &[StructuralBoundary],
    roles: &[StructuralRole],
    primary_root: Option<&str>,
) -> Vec<OutlineDirectory> {
    if boundaries.iter().any(|boundary| boundary.package) {
        return Vec::new();
    }
    let selected_labels: IndexSet<&str> = roles
        .iter()
        .map(|role| role.boundary.as_str())
        .chain(
            roles
                .iter()
                .flat_map(|role| role.related.iter().map(StructuralReference::label)),
        )
        .collect();
    boundaries
        .iter()
        .filter(|boundary| {
            Some(boundary.root.as_str()) != primary_root
                && selected_labels.contains(boundary.label.as_str())
        })
        .map(|boundary| OutlineDirectory {
            label: boundary.label.clone(),
            root: boundary.root.clone(),
        })
        .collect()
}

static PACKAGE_NAME_SEPARATORS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[_.]+", "g"));

/// Normalizes JavaScript and Python distribution names for manifest dependency matching, as in `My_Pkg.core` → `my-pkg-core`.
fn normalized_package_name(value: &str) -> String {
    PACKAGE_NAME_SEPARATORS.replace(&value.to_lowercase(), "-")
}

/// Deduplicates structural references without discarding group evidence.
fn unique_structural_references(references: Vec<StructuralReference>) -> Vec<StructuralReference> {
    let unique: IndexSet<StructuralReference> = references.into_iter().collect();
    unique.into_iter().collect()
}
