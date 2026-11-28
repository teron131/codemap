//! Classifies source paths as test, generated, or supported implementation code.
//!
//! These predicates decide what counts as inspectable source across every capability: search hides generated and test matches, summary leaves them out of its source context, and signals excludes them from metrics. They work on path text alone so they can classify backend rows and working-tree paths with the same rule, without touching the filesystem.

use crate::path_utils::basename;

use super::constants::{
    ENTRYPOINT_BASENAMES, IGNORED_DIR_NAMES, KEPT_HIDDEN_DIR_NAMES, ROOT_IGNORED_DIR_NAMES,
    source_language,
};

const TEST_DIR_NAMES: [&str; 10] = [
    "__specs__",
    "__test__",
    "__tests__",
    "e2e",
    "spec",
    "specs",
    "test",
    "test-support",
    "test_support",
    "tests",
];
const GENERATED_DIR_NAMES: [&str; 3] = ["__generated__", ".generated", "generated"];

pub fn is_test_path(file_path: &str) -> bool {
    let parts = path_parts(file_path);
    let name = parts.last().map_or(file_path, String::as_str);
    parts.iter().any(|part| is_test_directory_name(part))
        || name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains("_test-")
        || name.contains(".test-")
        || name.contains("_spec.")
        || name.contains(".spec.")
        || name.contains("_suite.")
        || name.contains(".suite.")
}

/// Besides `.min.`, `.bundle.`, and `.generated.` files and generated directories, treats every `import_map.py` and `import_map.ts` as generated.
pub fn is_generated_path(file_path: &str) -> bool {
    let parts = path_parts(file_path);
    let name = parts.last().map_or("", String::as_str);
    name.contains(".bundle.")
        || name.contains(".generated.")
        || name.contains(".min.")
        || name == "import_map.py"
        || name == "import_map.ts"
        || parts
            .iter()
            .any(|part| GENERATED_DIR_NAMES.contains(&part.as_str()))
}

/// Test files still qualify; ignored directories and hidden directories other than `.github` do not.
pub fn is_supported_source_path(file_path: &str) -> bool {
    source_language(&file_path.to_lowercase()).is_some() && !is_ignored_path(file_path)
}

/// True under an ignored directory or a hidden one other than `.github`, whatever language the file is in.
pub fn is_ignored_path(file_path: &str) -> bool {
    let parts = path_parts(file_path);
    let directories = &parts[..parts.len().saturating_sub(1)];
    directories
        .iter()
        .enumerate()
        .any(|(index, directory)| is_ignored_dir_name(directory, index == 0))
}

/// Hidden names other than `.github` count as ignored; compares case-sensitively, and `at_root` adds the names ignored only directly under the project root.
pub fn is_ignored_dir_name(name: &str, at_root: bool) -> bool {
    IGNORED_DIR_NAMES.contains(name)
        || (at_root && ROOT_IGNORED_DIR_NAMES.contains(name))
        || (name.starts_with('.') && !KEPT_HIDDEN_DIR_NAMES.contains(name))
}

/// Compares the basename case-sensitively.
pub fn is_entrypoint_basename(file_path: &str) -> bool {
    ENTRYPOINT_BASENAMES.contains(basename(file_path, None).as_str())
}

fn path_parts(file_path: &str) -> Vec<String> {
    file_path
        .split(['\\', '/'])
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn is_test_directory_name(part: &str) -> bool {
    TEST_DIR_NAMES.contains(&part)
        || part.starts_with("test-")
        || part.starts_with("test_")
        || part.ends_with("-test")
        || part.ends_with("-tests")
        || part.ends_with("_test")
        || part.ends_with("_tests")
}
