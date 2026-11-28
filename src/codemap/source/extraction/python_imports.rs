//! Resolves Python import statements to project-relative source paths.

use std::collections::HashMap;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::{basename, dirname, relative};
use crate::text_utils::compare_text;

use super::super::scanner::{FileImports, PythonImport};

pub type PythonModuleIndex = IndexMap<String, Vec<String>>;

/// `from pkg import name` points at the `pkg.name` submodule when any imported name is one, and at `pkg` otherwise.
pub fn python_import_targets(
    metrics: &FileImports,
    file_paths: &IndexSet<String>,
    module_index: &PythonModuleIndex,
) -> Vec<String> {
    // Every lookup drops empty parts here, so the parts built below may keep them.
    let targets_for_module = |parts: &[&str]| -> Vec<String> {
        let parts: Vec<&str> = parts
            .iter()
            .copied()
            .filter(|part| !part.is_empty())
            .collect();
        resolve_python_module(&parts, file_paths, module_index)
    };
    let mut targets: IndexSet<String> = IndexSet::new();
    let package_dir = dirname(&metrics.rel_path);
    let package_parts: Vec<&str> = package_dir.split('/').collect();
    for statement in &metrics.python_imports {
        let (level, module, names) = match statement {
            PythonImport::Import { names } => {
                for name in names {
                    let parts: Vec<&str> = name.split('.').collect();
                    targets.extend(targets_for_module(&parts));
                }
                continue;
            }
            PythonImport::From {
                level,
                module,
                names,
            } => (*level, module, names),
        };
        // `level` dots climb `level - 1` directories above the importing file's own, never past the root: in `pkg/sub/mod.py`, `from ..core import x` starts from `pkg` and reaches `pkg/core`.
        let base_parts: Vec<&str> = if level > 0 {
            let end = (package_parts.len() + 1).saturating_sub(level);
            package_parts[..end]
                .iter()
                .copied()
                .filter(|part| *part != ".")
                .collect()
        } else {
            vec![]
        };
        let base_module_parts: Vec<&str> =
            base_parts.into_iter().chain(module.split('.')).collect();
        let module_targets = targets_for_module(&base_module_parts);
        let mut imported_from_targets: Vec<String> = vec![];
        for name in names {
            if name == "*" {
                continue;
            }
            let mut parts = base_module_parts.clone();
            parts.push(name);
            imported_from_targets.extend(targets_for_module(&parts));
        }
        let chosen_targets = if imported_from_targets.is_empty() {
            module_targets
        } else {
            imported_from_targets
        };
        targets.extend(chosen_targets);
    }
    let mut sorted: Vec<String> = targets.into_iter().collect();
    sorted.sort_by(|left, right| compare_text(left, right));
    sorted
}

/// Keys each file under a top-level package by its dotted module name, as in `src/pkg/sub/mod.py` → `pkg.sub.mod`, so src-layout imports resolve.
pub fn python_module_index(file_paths: &IndexSet<String>) -> PythonModuleIndex {
    let init_dirs: IndexSet<String> = file_paths
        .iter()
        .filter(|file_path| basename(file_path, None) == "__init__.py")
        .map(|file_path| dirname(file_path))
        .collect();
    let mut top_package_dirs: Vec<&String> = init_dirs
        .iter()
        .filter(|dir_path| !init_dirs.contains(&dirname(dir_path)))
        .collect();
    top_package_dirs.sort_by(|left, right| compare_text(left, right));
    let mut python_paths: Vec<&String> = file_paths
        .iter()
        .filter(|file_path| file_path.ends_with(".py"))
        .collect();
    python_paths.sort_by(|left, right| compare_text(left, right));
    let package_ranks: HashMap<&str, usize> = top_package_dirs
        .iter()
        .enumerate()
        .map(|(rank, package_dir)| (package_dir.as_str(), rank))
        .collect();
    let mut modules = PythonModuleIndex::new();
    for rel_path in python_paths {
        // The first top package in sorted order that holds the file, found among the file's own ancestors, since testing every package against every file is slow in a tree of many small packages.
        let Some(&rank) = rel_path
            .match_indices('/')
            .filter_map(|(end, _)| package_ranks.get(&rel_path[..end]))
            .min()
        else {
            continue;
        };
        let package_dir = top_package_dirs[rank];
        let package_name = basename(package_dir, None);
        let inner_path = relative(package_dir, rel_path);
        let inner = inner_path.strip_suffix(".py").unwrap_or(&inner_path);
        let mut module_parts: Vec<&str> = vec![&package_name];
        module_parts.extend(inner.split('/'));
        if module_parts.last() == Some(&"__init__") {
            module_parts.pop();
        }
        modules
            .entry(module_key(&module_parts))
            .or_default()
            .push(rel_path.clone());
    }
    modules
}

/// Root-relative module paths win over the package index.
fn resolve_python_module(
    parts: &[&str],
    file_paths: &IndexSet<String>,
    module_index: &PythonModuleIndex,
) -> Vec<String> {
    if parts.is_empty() {
        return vec![];
    }
    let module_path = parts.join("/");
    let candidates = [
        format!("{module_path}.py"),
        format!("{module_path}/__init__.py"),
    ];
    let exact_matches: Vec<String> = candidates
        .into_iter()
        .filter(|candidate| file_paths.contains(candidate))
        .collect();
    if !exact_matches.is_empty() {
        return exact_matches;
    }
    module_index
        .get(&module_key(parts))
        .cloned()
        .unwrap_or_default()
}

fn module_key(parts: &[&str]) -> String {
    parts.join("\0")
}
