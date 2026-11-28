//! Selects and compresses the public export surfaces that best reveal repository capabilities.

use std::cmp::Ordering;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::{basename, dirname, is_within_directory, path_depth, relative};
use crate::regex_utils::JsRegex;
use crate::source::scanner::is_test_path;
use crate::summary::schema::{ExposedModule, PublicSurface, StructuralReference};
use crate::text_utils::{compare_text, extent_samples, unique_strings};

use super::export_resolution::{ExportGroup, export_groups};
use super::packages::{SourcePackage, declared_surfaces, is_conventional_surface};
use super::relationships::RelationshipRow;
use super::source_context::{SourceContext, file_description};
use super::structure::StructuralSummary;

struct SurfaceCandidate {
    file: String,
    groups: Vec<ExportGroup>,
    declared: bool,
    fan_in: usize,
}

struct ExposedModuleCandidate {
    label: String,
    origins: IndexSet<String>,
    names: IndexSet<String>,
    fan_in: usize,
    implementation: usize,
    external: bool,
    /// The names shown as clearly belonging to this module; empty unless it has a single origin.
    defining_exports: Vec<String>,
}

/// Selects the public surfaces the summary presents and resolves their directly exposed modules.
///
/// Structural role targets focus the selection; without them, sampled package roots stand in, and the repository root is the last resort.
/// Each focus contributes at most its entry, most-imported, and broadest surface, so wide workspaces stay bounded without enumerating every barrel.
pub fn public_export_surfaces(
    source: &SourceContext,
    packages: &[SourcePackage],
    structural: &StructuralSummary,
    relationships: &[RelationshipRow],
) -> anyhow::Result<Vec<PublicSurface>> {
    let declared = declared_surfaces(packages);
    let mut surfaces: IndexSet<&String> = declared.clone();
    for metrics in &source.files {
        if is_conventional_surface(&metrics.rel_path) {
            surfaces.insert(&metrics.rel_path);
        }
    }
    let fan_in = import_fan_in(relationships);
    let candidates: Vec<SurfaceCandidate> = surfaces
        .into_iter()
        .map(|file| SurfaceCandidate {
            file: file.clone(),
            groups: export_groups(source, file),
            declared: declared.contains(file),
            fan_in: fan_in.get(file.as_str()).copied().unwrap_or(0),
        })
        .filter(|surface| !surface.groups.is_empty())
        .collect();
    let structural_focus = export_focus_paths(structural);
    let fallback_focus = sampled_package_roots(packages);
    let focus_paths = if structural_focus.is_empty() {
        fallback_focus
    } else {
        structural_focus
    };
    let focus_paths = if focus_paths.iter().any(|focus| {
        candidates
            .iter()
            .any(|candidate| is_within_directory(&candidate.file, focus))
    }) {
        focus_paths
    } else {
        vec![String::new()]
    };
    let selected_candidates = select_public_surface_candidates(&candidates, &focus_paths);
    project_public_surfaces(&selected_candidates, source, &fan_in, packages)
}

/// Counts how many working-tree source files import each public module.
fn import_fan_in(relationships: &[RelationshipRow]) -> IndexMap<&str, usize> {
    let mut importers: IndexMap<&str, IndexSet<&str>> = IndexMap::new();
    for row in relationships {
        importers
            .entry(row.target.as_str())
            .or_default()
            .insert(row.source.as_str());
    }
    importers
        .into_iter()
        .map(|(file, importer_files)| (file, importer_files.len()))
        .collect()
}

/// Expands the structural skeleton's counted examples into concrete public-API focus paths.
fn export_focus_paths(structural: &StructuralSummary) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for role in &structural.roles {
        paths.push(role.boundary.clone());
        for target in &role.related {
            match target {
                StructuralReference::Explicit { label } => paths.push(label.clone()),
                StructuralReference::Group {
                    label, examples, ..
                } => {
                    let parent = label.strip_suffix("/*").unwrap_or(label);
                    paths.extend(examples.iter().map(|example| format!("{parent}/{example}")));
                }
            }
        }
    }
    paths.extend(
        structural
            .outlines
            .iter()
            .map(|outline| outline.boundary.clone()),
    );
    unique_strings(&paths)
}

/// Keeps direct package roots and extent samples from wide sibling package families.
fn sampled_package_roots(packages: &[SourcePackage]) -> Vec<String> {
    if packages.is_empty() {
        return vec![String::new()];
    }
    let mut roots: Vec<String> = Vec::new();
    let mut families: IndexMap<String, Vec<String>> = IndexMap::new();
    for source_package in packages {
        if source_package.root.is_empty() {
            roots.push(String::new());
            continue;
        }
        families
            .entry(dirname(&source_package.root))
            .or_default()
            .push(source_package.root.clone());
    }
    let mut families: Vec<(String, Vec<String>)> = families.into_iter().collect();
    families.sort_by(|(left, _), (right, _)| compare_text(left, right));
    for (_, mut members) in families {
        members.sort_by(|left, right| compare_text(left, right));
        roots.extend(extent_samples(&members));
    }
    unique_strings(&roots)
}

/// Chooses role winners within each structural focus instead of enumerating every surface.
fn select_public_surface_candidates<'c>(
    candidates: &'c [SurfaceCandidate],
    focus_paths: &[String],
) -> Vec<&'c SurfaceCandidate> {
    let mut selected_candidates: Vec<&SurfaceCandidate> = Vec::new();
    let mut seen: IndexSet<&str> = IndexSet::new();
    let mut add = |candidate: Option<&'c SurfaceCandidate>| {
        if let Some(candidate) = candidate
            && seen.insert(candidate.file.as_str())
        {
            selected_candidates.push(candidate);
        }
    };
    for focus in focus_paths {
        let scoped: Vec<&SurfaceCandidate> = candidates
            .iter()
            .filter(|candidate| is_within_directory(&candidate.file, focus))
            .collect();
        if scoped.is_empty() {
            continue;
        }
        let mut by_entry = scoped.clone();
        by_entry.sort_by(|left, right| compare_entry_surface(left, right, focus));
        add(by_entry.first().copied());
        let mut by_centrality = scoped.clone();
        by_centrality.sort_by(|left, right| compare_central_surface(left, right));
        let central = by_centrality.first().copied();
        if central.map_or(0, |central| central.fan_in) > 0 {
            add(central);
        }
        add(shallow_broad_surface(&scoped, focus));
    }
    selected_candidates
}

/// Keeps aggregation near the entry layer rather than a deep utility barrel.
fn shallow_broad_surface<'c>(
    candidates: &[&'c SurfaceCandidate],
    focus: &str,
) -> Option<&'c SurfaceCandidate> {
    let shallowest = candidates
        .iter()
        .map(|candidate| relative_path_depth(&candidate.file, focus))
        .min()?;
    let mut broad: Vec<&SurfaceCandidate> = candidates
        .iter()
        .copied()
        .filter(|candidate| relative_path_depth(&candidate.file, focus) <= shallowest + 1)
        .collect();
    broad.sort_by(|left, right| compare_broad_surface(left, right));
    broad.first().copied()
}

/// Prefers the shallowest declared surface as the focus's natural entry.
fn compare_entry_surface(
    left: &SurfaceCandidate,
    right: &SurfaceCandidate,
    focus: &str,
) -> Ordering {
    relative_path_depth(&left.file, focus)
        .cmp(&relative_path_depth(&right.file, focus))
        .then_with(|| {
            (!is_conventional_surface(&left.file)).cmp(&!is_conventional_surface(&right.file))
        })
        .then_with(|| (!left.declared).cmp(&!right.declared))
        .then_with(|| compare_text(&left.file, &right.file))
}

/// Prefers the surface imported by the widest set of working-tree files.
fn compare_central_surface(left: &SurfaceCandidate, right: &SurfaceCandidate) -> Ordering {
    right
        .fan_in
        .cmp(&left.fan_in)
        .then_with(|| (!left.declared).cmp(&!right.declared))
        .then_with(|| path_depth(&left.file).cmp(&path_depth(&right.file)))
        .then_with(|| compare_text(&left.file, &right.file))
}

/// Prefers the surface aggregating the most distinct defining modules, then public names.
fn compare_broad_surface(left: &SurfaceCandidate, right: &SurfaceCandidate) -> Ordering {
    right
        .groups
        .len()
        .cmp(&left.groups.len())
        .then_with(|| export_name_count(right).cmp(&export_name_count(left)))
        .then_with(|| (!left.declared).cmp(&!right.declared))
        .then_with(|| path_depth(&left.file).cmp(&path_depth(&right.file)))
        .then_with(|| compare_text(&left.file, &right.file))
}

/// Counts resolved names only as a tie-break for equally broad origin coverage.
fn export_name_count(surface: &SurfaceCandidate) -> usize {
    surface.groups.iter().map(|group| group.names.len()).sum()
}

fn relative_path_depth(file: &str, focus: &str) -> usize {
    if focus.is_empty() {
        path_depth(file)
    } else {
        path_depth(&relative(focus, file))
    }
}

/// Projects selected surfaces to one directly exposed module level; a defining module appears only under the first selected surface exposing it.
fn project_public_surfaces(
    candidates: &[&SurfaceCandidate],
    source: &SourceContext,
    fan_in: &IndexMap<&str, usize>,
    packages: &[SourcePackage],
) -> anyhow::Result<Vec<PublicSurface>> {
    let mut seen_origins: IndexSet<&str> = IndexSet::new();
    let mut surfaces: Vec<PublicSurface> = Vec::new();
    for candidate in candidates {
        let groups: Vec<&ExportGroup> = candidate
            .groups
            .iter()
            .filter(|group| {
                group.origin != candidate.file && seen_origins.insert(group.origin.as_str())
            })
            .collect();
        surfaces.push(PublicSurface {
            file: candidate.file.clone(),
            description: file_description(source, &candidate.file)?,
            modules: exposed_modules(&candidate.file, &groups, source, fan_in, packages),
        });
    }
    Ok(surfaces)
}

/// Selects directly exposed module groups on the structural Pareto frontier.
fn exposed_modules(
    surface: &str,
    groups: &[&ExportGroup],
    source: &SourceContext,
    fan_in: &IndexMap<&str, usize>,
    packages: &[SourcePackage],
) -> Vec<ExposedModule> {
    let mut candidates: IndexMap<String, ExposedModuleCandidate> = IndexMap::new();
    for group in groups {
        let Some(label) = exposed_module_label(surface, &group.origin, source, packages) else {
            continue;
        };
        let candidate = candidates
            .entry(label.clone())
            .or_insert_with(|| ExposedModuleCandidate {
                label,
                origins: IndexSet::new(),
                names: IndexSet::new(),
                fan_in: 0,
                implementation: 0,
                external: !source.files_by_path.contains_key(&group.origin),
                defining_exports: Vec::new(),
            });
        candidate.origins.insert(group.origin.clone());
        for name in &group.names {
            candidate.names.insert(name.clone());
        }
        candidate.fan_in = candidate
            .fan_in
            .max(fan_in.get(group.origin.as_str()).copied().unwrap_or(0));
        let metrics = source.file_metrics(&group.origin);
        candidate.implementation = candidate
            .implementation
            .max(metrics.map_or(0, |metrics| metrics.defines + metrics.function_spans.len()));
    }
    let mut module_candidates: Vec<ExposedModuleCandidate> = candidates.into_values().collect();
    for candidate in &mut module_candidates {
        if candidate.origins.len() == 1 {
            let names: Vec<String> = candidate.names.iter().cloned().collect();
            candidate.defining_exports = role_matched_export_names(&candidate.label, &names);
        }
    }
    let named_candidates: Vec<usize> = (0..module_candidates.len())
        .filter(|&index| !module_candidates[index].defining_exports.is_empty())
        .collect();
    let mut role_outliers: IndexSet<usize> = IndexSet::new();
    role_outliers.extend(upper_outliers(&named_candidates, |&index| {
        module_candidates[index].fan_in as f64
    }));
    role_outliers.extend(upper_outliers(&named_candidates, |&index| {
        module_candidates[index].implementation as f64
    }));
    let mut selected_candidates: Vec<usize> = (0..module_candidates.len())
        .filter(|&index| {
            let candidate = &module_candidates[index];
            role_outliers.contains(&index)
                || !module_candidates
                    .iter()
                    .enumerate()
                    .any(|(other_index, other)| {
                        other_index != index
                            && other.fan_in >= candidate.fan_in
                            && other.origins.len() >= candidate.origins.len()
                            && other.implementation >= candidate.implementation
                            && (other.fan_in > candidate.fan_in
                                || other.origins.len() > candidate.origins.len()
                                || other.implementation > candidate.implementation)
                    })
        })
        .collect();
    selected_candidates.sort_by(|&left, &right| {
        let (left, right) = (&module_candidates[left], &module_candidates[right]);
        left.external
            .cmp(&right.external)
            .then_with(|| right.fan_in.cmp(&left.fan_in))
            .then_with(|| right.origins.len().cmp(&left.origins.len()))
            .then_with(|| right.implementation.cmp(&left.implementation))
            .then_with(|| compare_text(&left.label, &right.label))
    });
    selected_candidates
        .into_iter()
        .map(|index| ExposedModule {
            label: module_candidates[index].label.clone(),
            exports: module_candidates[index].defining_exports.clone(),
        })
        .collect()
}

/// Selects values at least one sample standard deviation above the mean, and none when every value is equal.
fn upper_outliers<T: Copy>(values: &[T], read: impl Fn(&T) -> f64) -> Vec<T> {
    if values.len() < 2 {
        return Vec::new();
    }
    let measurements: Vec<f64> = values.iter().map(&read).collect();
    let mean =
        measurements.iter().fold(0.0, |total, value| total + value) / measurements.len() as f64;
    let variance = measurements
        .iter()
        .fold(0.0, |total, value| total + (value - mean).powi(2))
        / (measurements.len() - 1) as f64;
    let deviation = variance.sqrt();
    if deviation == 0.0 {
        return Vec::new();
    }
    let threshold = mean + deviation;
    values
        .iter()
        .copied()
        .filter(|value| read(value) >= threshold)
        .collect()
}

static TRAILING_S: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"s$", ""));

/// Retains names that uniquely identify a module or strongly match its public role.
fn role_matched_export_names(label: &str, names: &[String]) -> Vec<String> {
    let public_names = unique_strings(
        &names
            .iter()
            .filter(|name| !name.is_empty() && !name.starts_with('_'))
            .cloned()
            .collect::<Vec<_>>(),
    );
    if public_names.len() <= 1 {
        return public_names;
    }
    let label_tokens: Vec<String> = identifier_tokens(&basename(label, None))
        .into_iter()
        .filter(|token| token != "utils" && token != "index")
        .collect();
    let label_text = TRAILING_S.replace(&label_tokens.join(""), "");
    let exact: Vec<String> = public_names
        .iter()
        .filter(|name| {
            let name_text = identifier_tokens(name).join("");
            TRAILING_S.replace(&name_text, "") == label_text
        })
        .cloned()
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let scored: Vec<(&String, usize, usize)> = public_names
        .iter()
        .map(|name| {
            let name_tokens = identifier_tokens(name);
            let affinity = label_tokens
                .iter()
                .filter(|label_token| {
                    name_tokens
                        .iter()
                        .any(|name_token| common_prefix_length(label_token, name_token) >= 4)
                })
                .count();
            (name, affinity, name_tokens.len().saturating_sub(affinity))
        })
        .collect();
    let best_affinity = scored.iter().map(|item| item.1).max().unwrap_or(0);
    if best_affinity == 0 {
        return Vec::new();
    }
    let most_direct: Vec<&(&String, usize, usize)> = scored
        .iter()
        .filter(|item| item.1 == best_affinity)
        .collect();
    let least_extra_tokens = most_direct.iter().map(|item| item.2).min().unwrap_or(0);
    most_direct
        .into_iter()
        .filter(|item| item.2 == least_extra_tokens)
        .map(|item| item.0.clone())
        .collect()
}

static CAMEL_BOUNDARY: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"([a-z0-9])([A-Z])", "g"));
static NON_ALPHANUMERIC: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[^a-z0-9]+", ""));

/// Splits paths, snake case, and camel case into lowercase comparison terms: `src/repo_map/buildSummary` → `src`, `repo`, `map`, `build`, `summary`.
fn identifier_tokens(value: &str) -> Vec<String> {
    let spaced = CAMEL_BOUNDARY.replace(value, "$1 $2").to_lowercase();
    NON_ALPHANUMERIC
        .split(&spaced, None)
        .into_iter()
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// Measures shared word stems without adding repository-specific aliases.
fn common_prefix_length(left: &str, right: &str) -> usize {
    left.bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count()
}

static TEST_DIRECTORY: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"(?:^|\/)(?:test(?:ing)?|tests)(?:\/|$)", "i"));

/// Collapses a defining module to one child of its public surface or owning package: from `src/index.ts`, `src/search/source.ts` → `search` and `src/cli.ts` → `cli`. Unresolved relative and test origins yield None.
fn exposed_module_label(
    surface: &str,
    origin: &str,
    source: &SourceContext,
    packages: &[SourcePackage],
) -> Option<String> {
    if !source.files_by_path.contains_key(origin) {
        if origin.starts_with('.') || is_test_path(origin) || TEST_DIRECTORY.test(origin) {
            return None;
        }
        if origin.starts_with("@/") {
            return Some(origin.split('/').take(2).collect::<Vec<_>>().join("/"));
        }
        return Some(origin.to_string());
    }
    let surface_root = dirname(surface);
    if origin.starts_with(&format!("{surface_root}/")) {
        let relative_path = relative(&surface_root, origin);
        let parts: Vec<&str> = relative_path.split('/').collect();
        let semantic_index = if parts[0] == "src" && parts.len() > 2 {
            1
        } else {
            0
        };
        let label = parts[semantic_index];
        return Some(if parts.len() > semantic_index + 1 {
            label.to_string()
        } else {
            module_stem(label)
        });
    }
    let surface_package = owning_source_package(surface, packages);
    let origin_package = owning_source_package(origin, packages);
    if let Some(origin_package) = origin_package
        && !surface_package
            .is_some_and(|surface_package| std::ptr::eq(surface_package, origin_package))
    {
        let package_name = basename(&origin_package.root, None);
        if !package_name.is_empty() {
            return Some(package_name);
        }
        return Some(match origin_package.names.first() {
            Some(name) if !name.is_empty() => name.clone(),
            _ => module_stem(origin),
        });
    }
    Some(module_stem(&basename(origin, None)))
}

/// Finds the deepest authored package containing one source file, relying on `packages` arriving deepest first.
fn owning_source_package<'p>(
    file: &str,
    packages: &'p [SourcePackage],
) -> Option<&'p SourcePackage> {
    packages
        .iter()
        .find(|package| is_within_directory(file, &package.root))
}

static DECLARATION_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.d\.[^.]+$", ""));
static FILE_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.[^.]+$", ""));

/// Removes source and declaration suffixes from one immediate module label: `api.d.ts` → `api`, `cli.ts` → `cli`.
pub fn module_stem(value: &str) -> String {
    FILE_SUFFIX.replace(&DECLARATION_SUFFIX.replace(value, ""), "")
}
