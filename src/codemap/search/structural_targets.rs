//! Resolves structural-search targets inside the project root and infers their languages. Directory walks sort entries, skip symlinks, and honor the scanner's ignored directories but not `.gitignore`.

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::{
    expand_user, extname, is_absolute, is_directory, is_file, is_outside_root, join, relative,
    resolve,
};
use crate::source::scanner::{
    IGNORED_DIR_NAMES, ROOT_IGNORED_DIR_NAMES, TYPESCRIPT_LANGUAGE_BY_SUFFIX,
};
use crate::text_utils::compare_text;

pub static SYNTAX_SUFFIXES_BY_LANGUAGE: LazyLock<IndexMap<&'static str, IndexSet<&'static str>>> =
    LazyLock::new(|| {
        IndexMap::from([
            (
                "javascript",
                IndexSet::from([".cjs", ".js", ".jsx", ".mjs"]),
            ),
            ("jsx", IndexSet::from([".jsx"])),
            ("python", IndexSet::from([".py"])),
            ("tsx", IndexSet::from([".tsx"])),
            (
                "typescript",
                IndexSet::from([".cts", ".mts", ".ts", ".tsx"]),
            ),
        ])
    });

/// No paths means the whole root; paths that do not exist contribute no files, while paths outside the root fail.
pub fn target_files(root: &str, paths: &[String]) -> anyhow::Result<Vec<String>> {
    let mut files = IndexSet::new();
    let default_paths = [".".to_string()];
    let raw_paths = if paths.is_empty() {
        &default_paths[..]
    } else {
        paths
    };
    for raw_path in raw_paths {
        let resolved_path = resolve_project_path(root, raw_path)?;
        let relative_path = relative(root, &resolved_path);
        let relative_dir = Path::new(&relative_path);
        let directory = is_directory(&resolved_path);
        let ancestors = if directory {
            Some(relative_dir)
        } else {
            relative_dir.parent()
        };
        if ancestors.is_some_and(|path| {
            path.iter()
                .enumerate()
                .any(|(index, part)| ignored_directory(&part.to_string_lossy(), index == 0))
        }) {
            continue;
        }
        if is_file(&resolved_path) {
            files.insert(resolved_path);
        } else if directory {
            recursive_files(&resolved_path, relative_path.is_empty(), &mut files);
        }
    }
    Ok(files.into_iter().collect())
}

fn ignored_directory(name: &str, at_root: bool) -> bool {
    IGNORED_DIR_NAMES.contains(name) || (at_root && ROOT_IGNORED_DIR_NAMES.contains(name))
}

/// Resolves `raw_path`, absolute, `~`-prefixed, or relative to the root, and rejects paths that lead outside the root, links included.
pub fn resolve_project_path(root: &str, raw_path: &str) -> anyhow::Result<String> {
    let project_root = resolve(&[root]);
    let expanded = expand_user(raw_path);
    let candidate = if is_absolute(&expanded) {
        expanded
    } else {
        join(&[&project_root, &expanded])
    };
    let resolved = resolve(&[&candidate]);
    let relative_path = relative(&project_root, &resolved);
    if is_outside_root(&relative_path) || links_outside(&project_root, &resolved) {
        anyhow::bail!("path is outside project root: {raw_path}");
    }
    Ok(resolved)
}

/// Compares with links resolved on both sides, since the root itself may sit under a linked directory such as macOS `/tmp`; a path that does not exist reaches nothing and passes.
fn links_outside(root: &str, path: &str) -> bool {
    match (fs::canonicalize(root), fs::canonicalize(path)) {
        (Ok(root), Ok(target)) => !target.starts_with(root),
        _ => false,
    }
}

fn recursive_files(directory: &str, at_root: bool, files: &mut IndexSet<String>) {
    let Ok(read) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = read
        .flatten()
        .filter_map(|entry| {
            Some((
                entry.file_name().to_string_lossy().into_owned(),
                entry.file_type().ok()?,
            ))
        })
        .collect();
    entries.sort_by(|left, right| compare_text(&left.0, &right.0));
    for (name, file_type) in entries {
        let entry_path = join(&[directory, &name]);
        if file_type.is_dir() && !ignored_directory(&name, at_root) {
            recursive_files(&entry_path, false, files);
        } else if file_type.is_file() {
            files.insert(entry_path);
        }
    }
}

/// Each inferred language gets only its own files, in the output order TypeScript, TSX, JavaScript, JSX, Python.
pub fn inferred_targets(files: Vec<String>) -> IndexMap<&'static str, Vec<String>> {
    let mut groups: IndexMap<_, Vec<_>> = ["typescript", "tsx", "javascript", "jsx", "python"]
        .into_iter()
        .map(|name| (name, Vec::new()))
        .collect();
    for file in files {
        let suffix = extname(&file);
        let language = if suffix == ".py" {
            Some("python")
        } else {
            TYPESCRIPT_LANGUAGE_BY_SUFFIX.get(suffix.as_str()).copied()
        };
        if let Some(language) = language {
            groups[language].push(file);
        }
    }
    groups.retain(|_, files| !files.is_empty());
    groups
}

/// Returns root-relative paths, reading a relative path against the root first and the working directory second; absolute paths outside the root fail.
pub fn resolve_target_paths(root: &str, paths: &[String]) -> anyhow::Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(vec![".".to_string()]);
    }
    let mut resolved = Vec::new();
    let root_resolved = resolve(&[root]);
    for raw_path in paths {
        let candidate = expand_user(raw_path);
        if is_absolute(&candidate) {
            let resolved_candidate = resolve(&[&candidate]);
            let relative_path = relative(&root_resolved, &resolved_candidate);
            if is_outside_root(&relative_path) || links_outside(&root_resolved, &resolved_candidate)
            {
                anyhow::bail!("search path is outside project root: {raw_path}");
            }
            resolved.push(relative_path);
        } else {
            resolved.push(relative_target_path(&root_resolved, &candidate));
        }
    }
    Ok(resolved)
}

fn relative_target_path(root: &str, raw_path: &str) -> String {
    let root_path = resolve(&[root, raw_path]);
    if Path::new(&root_path).exists() {
        return raw_path.to_string();
    }
    let cwd_path = resolve(&[raw_path]);
    let relative_path = relative(root, &cwd_path);
    if !is_outside_root(&relative_path) {
        return relative_path;
    }
    raw_path.to_string()
}
