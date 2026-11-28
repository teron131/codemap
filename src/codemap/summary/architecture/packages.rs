//! Discovers authored package boundaries, identities, dependencies, and declared surfaces.

use std::path::Path;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value};

use crate::json_utils::{field, nonempty_string, record_value};
use crate::path_utils::{basename, dirname, is_within_directory, path_depth, relative};
use crate::regex_utils::JsRegex;
use crate::source::scanner::{is_generated_path, is_test_path};
use crate::text_utils::{compare_text, read_text_lossy, unique_strings};

use super::source_context::SourceContext;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePackage {
    pub root: String,
    pub names: Vec<String>,
    pub dependencies: Vec<String>,
    pub surfaces: Vec<String>,
    pub declared: bool,
}

/// Recursively collects concrete string targets from manifest entrypoint objects.
fn collect_manifest_targets(value: &Value, targets: &mut IndexSet<String>) {
    if let Value::String(text) = value
        && !text.contains('*')
    {
        targets.insert(text.clone());
        return;
    }
    if let Value::Array(items) = value {
        for item in items {
            collect_manifest_targets(item, targets);
        }
        return;
    }
    let record = record_value(value);
    for key in object_keys(record) {
        collect_manifest_targets(&record[key], targets);
    }
}

/// Canonical array-index keys first in ascending order, then the rest as written, the order JavaScript tooling sees a parsed manifest's keys in: keys `b, 2, a, 1, 012` → `1, 2, b, a, 012`.
fn object_keys(record: &Map<String, Value>) -> Vec<&String> {
    let array_index = |key: &str| -> Option<u32> {
        let canonical =
            key == "0" || (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
        key.parse::<u32>()
            .ok()
            .filter(|&index| canonical && index != u32::MAX)
    };
    let mut indices: Vec<(u32, &String)> = record
        .keys()
        .filter_map(|key| array_index(key).map(|index| (index, key)))
        .collect();
    indices.sort_by_key(|&(index, _)| index);
    indices
        .into_iter()
        .map(|(_, key)| key)
        .chain(record.keys().filter(|key| array_index(key).is_none()))
        .collect()
}

static LEADING_DOT_SLASH: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\.\/", ""));
static BUILD_DIRECTORY: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(?:dist|build|lib)\/", ""));
static DECLARATION_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.d\.ts$", ""));
static SOURCE_SUFFIX: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"\.(?:[cm]?[jt]sx?|py)$", ""));

/// Maps emitted manifest targets back to plausible working-tree source files, most likely first: `./dist/cli.js` yields `dist/cli.js`, then `dist/cli` with each source suffix directly and under `/index`, then the same for `src/cli.js`, among them `src/cli.ts` and `src/cli/index.ts`.
fn manifest_source_candidates(target: &str) -> Vec<String> {
    let normalized = LEADING_DOT_SLASH.replace(target, "");
    let source_base = BUILD_DIRECTORY.replace(&normalized, "src/");
    let bases = unique_strings(&[normalized, source_base]);
    let mut candidates: Vec<String> = Vec::new();
    for base in bases {
        let without_declaration = DECLARATION_SUFFIX.replace(&base, "");
        let without_suffix = SOURCE_SUFFIX.replace(&without_declaration, "");
        candidates.push(base);
        for suffix in [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".py"] {
            candidates.push(format!("{without_suffix}{suffix}"));
            candidates.push(format!("{without_suffix}/index{suffix}"));
        }
    }
    unique_strings(&candidates)
}

static INDEX_FILE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^index\.(?:[cm]?[jt]sx?)$", ""));

/// Recognizes intentional barrel/package files rather than every internal export declaration.
pub fn is_conventional_surface(file_path: &str) -> bool {
    let name = basename(file_path, None).to_lowercase();
    if name == "__init__.py" {
        return true;
    }
    INDEX_FILE.test(&name)
}

/// The source files that package manifests name as entry points, in package order.
pub fn declared_surfaces(packages: &[SourcePackage]) -> IndexSet<&String> {
    packages
        .iter()
        .flat_map(|package| &package.surfaces)
        .collect()
}

enum ManifestKind {
    PackageJson,
    Pyproject,
}

/// Deepest packages come first, and in a multi-package tree the root package survives only when it declares entry points.
pub fn source_packages(source: &SourceContext) -> Vec<SourcePackage> {
    let mut packages: IndexMap<String, SourcePackage> = IndexMap::new();
    for manifest_path in &source.discovered_files {
        let kind = match basename(manifest_path, None).as_str() {
            "package.json" => ManifestKind::PackageJson,
            "pyproject.toml" => ManifestKind::Pyproject,
            _ => continue,
        };
        let relative = relative(&source.root, manifest_path);
        if is_test_path(&relative)
            || is_generated_path(&relative)
            || non_product_manifest_path(&relative)
        {
            continue;
        }
        let directory = dirname(&relative);
        let root = if directory == "." {
            String::new()
        } else {
            directory
        };
        if !root.is_empty()
            && !source
                .files_by_path
                .keys()
                .any(|file| is_within_directory(file, &root))
        {
            continue;
        }
        let Some(manifest) = source_package_manifest(manifest_path, kind) else {
            continue;
        };
        let surfaces = manifest_surface_paths(source, &root, &manifest.surface_targets);
        let package = packages
            .entry(root.clone())
            .or_insert_with(|| SourcePackage {
                root,
                names: Vec::new(),
                dependencies: Vec::new(),
                surfaces: Vec::new(),
                declared: false,
            });
        let extend = |values: &mut Vec<String>, added: Vec<String>| {
            values.extend(added);
            *values = unique_strings(values);
        };
        extend(&mut package.names, manifest.name.into_iter().collect());
        extend(&mut package.dependencies, manifest.dependencies);
        extend(&mut package.surfaces, surfaces);
        package.declared |= manifest.declared;
    }
    let discovered_packages: Vec<SourcePackage> = packages.into_values().collect();
    let mut product_packages: Vec<SourcePackage> = if discovered_packages.len() > 1 {
        discovered_packages
            .into_iter()
            .filter(|package| !package.root.is_empty() || package.declared)
            .collect()
    } else {
        discovered_packages
    };
    product_packages.sort_by(|left, right| {
        path_depth(&right.root)
            .cmp(&path_depth(&left.root))
            .then_with(|| compare_text(&left.root, &right.root))
    });
    product_packages
}

struct PackageManifest {
    name: Option<String>,
    dependencies: Vec<String>,
    surface_targets: Vec<String>,
    declared: bool,
}

static PROJECT_HEADING: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^\[project\]\s*$", "m"));
static NEXT_SECTION: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^\[", "m"));
static PROJECT_NAME: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r#"^name\s*=\s*["']([^"']+)"#, "m"));
static DEPENDENCY_BLOCK_START: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^dependencies\s*=\s*\[", "m"));
// A `]` that opens a line, written with the line break before it because the search runs on the text after the block's `[`, whose first position is no line start.
static DEPENDENCY_BLOCK_END: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"[\n\r\u2028\u2029]\]", ""));
static DEPENDENCY_NAME: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r#"["']([A-Za-z0-9_.-]+)"#, "g"));
static ENTRY_POINT_TABLE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^\[project\.(?:scripts|entry-points)(?:\.|\])", "m"));

/// Parses only package identity, dependencies, and entry-surface presence from one manifest, reading `pyproject.toml` with regular expressions over its `[project]` table rather than a TOML parser.
fn source_package_manifest(manifest_path: &str, kind: ManifestKind) -> Option<PackageManifest> {
    let text = read_text_lossy(Path::new(manifest_path)).ok()?;
    match kind {
        ManifestKind::PackageJson => {
            let parsed: Value = serde_json::from_str(&text).ok()?;
            let manifest = record_value(&parsed);
            let name = nonempty_string(field(manifest, "name")).map(str::to_string);
            let dependencies: Vec<String> =
                ["dependencies", "optionalDependencies", "peerDependencies"]
                    .into_iter()
                    .flat_map(|key| object_keys(record_value(field(manifest, key))))
                    .cloned()
                    .collect();
            let mut surface_targets: IndexSet<String> = IndexSet::new();
            for key in ["bin", "main", "module", "types", "exports"] {
                collect_manifest_targets(field(manifest, key), &mut surface_targets);
            }
            Some(PackageManifest {
                name,
                dependencies: unique_strings(&dependencies),
                surface_targets: surface_targets.into_iter().collect(),
                declared: ["bin", "main", "module", "exports"]
                    .into_iter()
                    .any(|key| manifest.contains_key(key)),
            })
        }
        ManifestKind::Pyproject => {
            let after_project = match PROJECT_HEADING.exec(&text) {
                None => "",
                Some(heading) => &text[heading.range().end..],
            };
            let project_block = match NEXT_SECTION.exec(after_project) {
                None => after_project,
                Some(section) => &after_project[..section.range().start],
            };
            let name = PROJECT_NAME.exec(project_block)?.group(1)?.to_string();
            // Start and end are found separately: one pattern spanning both rescans to the end of the table from every `dependencies = [` that has no closing line.
            let dependency_block = DEPENDENCY_BLOCK_START
                .exec(project_block)
                .and_then(|start| {
                    let after_start = &project_block[start.range().end..];
                    let end = DEPENDENCY_BLOCK_END.exec(after_start)?;
                    Some(&after_start[..end.range().end - 1])
                })
                .unwrap_or("");
            let dependencies: Vec<String> = DEPENDENCY_NAME
                .match_all(dependency_block)
                .map(|found| found.group(1).unwrap_or("").to_string())
                .filter(|dependency| !dependency.is_empty())
                .collect();
            Some(PackageManifest {
                name: Some(name),
                dependencies: unique_strings(&dependencies),
                surface_targets: Vec::new(),
                declared: ENTRY_POINT_TABLE.test(&text),
            })
        }
    }
}

fn manifest_surface_paths(source: &SourceContext, root: &str, targets: &[String]) -> Vec<String> {
    targets
        .iter()
        .filter_map(|target| {
            manifest_source_candidates(target)
                .into_iter()
                .map(|source_path| {
                    if root.is_empty() {
                        source_path
                    } else {
                        format!("{root}/{source_path}")
                    }
                })
                .find(|source_path| source.files_by_path.contains_key(source_path))
        })
        .collect()
}

static NON_PRODUCT_DIRECTORY: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^(?:benchmarks?|dependency_range_tests|docs?|environment_tests|examples?|fixtures?|internal|scripts?|templates?|tests?(?:[-_].*)?|website)$",
        "i",
    )
});

/// True when any directory above the manifest is named for examples, docs, scripts, or internal test tooling.
fn non_product_manifest_path(file: &str) -> bool {
    let parts: Vec<&str> = file.split('/').collect();
    parts[..parts.len() - 1]
        .iter()
        .any(|part| NON_PRODUCT_DIRECTORY.test(part))
}
