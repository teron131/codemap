//! Builds a mixed-file inventory for graph sizing and language evidence without claiming syntax support.

use std::path::Path;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use crate::path_utils::{basename, extname};
use crate::text_utils::{compare_text, read_text_lossy, unique_strings};

use super::super::scanner::{
    TYPESCRIPT_LANGUAGE_BY_SUFFIX, discover_files, is_supported_source_path, relative_path,
    source_line_count,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryEntry {
    pub path: String,
    pub language: String,
    pub file_category: FileCategory,
    pub size_lines: usize,
}

/// `Code` is the fallback, so it also covers unrecognized files such as `logo.png`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCategory {
    Docs,
    Config,
    Infra,
    Data,
    Code,
}

impl FileCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Docs => "docs",
            Self::Config => "config",
            Self::Infra => "infra",
            Self::Data => "data",
            Self::Code => "code",
        }
    }
}

pub static LANGUAGE_BY_SUFFIX: LazyLock<IndexMap<&'static str, &'static str>> =
    LazyLock::new(|| {
        let mut languages = TYPESCRIPT_LANGUAGE_BY_SUFFIX.clone();
        languages.extend([
            (".c", "c"),
            (".cc", "cpp"),
            (".conf", "config"),
            (".cpp", "cpp"),
            (".cs", "csharp"),
            (".css", "css"),
            (".eex", "eex"),
            (".erl", "erlang"),
            (".ex", "elixir"),
            (".exs", "elixir"),
            (".go", "go"),
            (".graphql", "graphql"),
            (".h", "c-header"),
            (".heex", "heex"),
            (".hpp", "cpp-header"),
            (".hrl", "erlang-header"),
            (".hs", "haskell"),
            (".html", "html"),
            (".java", "java"),
            (".json", "json"),
            (".jsonc", "jsonc"),
            (".kt", "kotlin"),
            (".kts", "kotlin"),
            (".livemd", "markdown"),
            (".lua", "lua"),
            (".md", "markdown"),
            (".mmd", "mermaid"),
            (".php", "php"),
            (".prisma", "prisma"),
            (".proto", "protobuf"),
            (".py", "python"),
            (".rb", "ruby"),
            (".rs", "rust"),
            (".rules", "rules"),
            (".scala", "scala"),
            (".sh", "shell"),
            (".sql", "sql"),
            (".swift", "swift"),
            (".toml", "toml"),
            (".yaml", "yaml"),
            (".yml", "yaml"),
        ]);
        languages
    });

pub static CONFIG_BASENAMES: LazyLock<IndexSet<&'static str>> = LazyLock::new(|| {
    IndexSet::from([
        ".env",
        ".gitignore",
        "Cargo.toml",
        "Dockerfile",
        "go.mod",
        "package.json",
        "pnpm-lock.yaml",
        "pyproject.toml",
        "ruff.toml",
        "tsconfig.json",
        "uv.lock",
    ])
});

/// Reads every file to count its lines but parses none; `file_paths` of `None` discovers the files under `root`.
pub fn build_inventory(
    root: &str,
    file_paths: Option<&[String]>,
) -> anyhow::Result<Vec<InventoryEntry>> {
    let discovered;
    let file_paths = match file_paths {
        Some(file_paths) => file_paths,
        None => {
            discovered = discover_files(root)?;
            &discovered
        }
    };
    Ok(file_paths
        .iter()
        .map(|file_path| inventory_entry(root, file_path))
        .collect())
}

fn inventory_entry(root: &str, file_path: &str) -> InventoryEntry {
    let rel_path = relative_path(file_path, root);
    InventoryEntry {
        language: language_for_path(file_path),
        file_category: category_for_path(&rel_path),
        size_lines: count_lines(file_path),
        path: rel_path,
    }
}

/// Names a file's language from its suffix, falling back to the bare suffix and then `unknown`: `a.go` → `go`, `a.zig` → `zig`, `Makefile` → `unknown`.
pub fn language_for_path(file_path: &str) -> String {
    let suffix = extname(file_path);
    if let Some(language) = LANGUAGE_BY_SUFFIX.get(suffix.as_str()) {
        return (*language).to_string();
    }
    let bare = suffix.strip_prefix('.').unwrap_or(&suffix);
    if bare.is_empty() {
        "unknown".to_string()
    } else {
        bare.to_string()
    }
}

/// Sorted languages of the paths the working-tree scanner cannot parse, which only Codebase Memory can describe; a file without a suffix counts as `unsuffixed files`.
pub fn backend_only_languages(file_paths: &[String]) -> Vec<String> {
    let languages: Vec<String> = file_paths
        .iter()
        .filter(|file_path| !is_supported_source_path(file_path))
        .map(|file_path| {
            if extname(file_path).is_empty() {
                "unsuffixed files".to_string()
            } else {
                language_for_path(file_path)
            }
        })
        .collect();
    let mut languages = unique_strings(&languages);
    languages.sort_by(|left, right| compare_text(left, right));
    languages
}

/// The status line every command prints above evidence that includes backend-only languages.
pub fn backend_only_coverage_line(languages: &[String]) -> String {
    format!(
        "coverage: backend only for {}; working tree not parsed",
        languages.join(", ")
    )
}

fn count_lines(file_path: &str) -> usize {
    match read_text_lossy(Path::new(file_path)) {
        Ok(text) => source_line_count(&text),
        Err(_) => 0,
    }
}

pub fn category_for_path(rel_path: &str) -> FileCategory {
    let lower_path = rel_path.to_lowercase();
    let name = basename(rel_path, None);
    let ends_with_any =
        |suffixes: &[&str]| suffixes.iter().any(|suffix| lower_path.ends_with(suffix));
    if ends_with_any(&[".md", ".rst", ".txt"]) {
        return FileCategory::Docs;
    }
    if CONFIG_BASENAMES.contains(name.as_str())
        || ends_with_any(&[".json", ".toml", ".yaml", ".yml"])
    {
        return FileCategory::Config;
    }
    if [".github/", "deploy/", "infra/", "infrastructure/"]
        .iter()
        .any(|prefix| lower_path.starts_with(prefix))
        || name == "Dockerfile"
        || name == "docker-compose.yml"
    {
        return FileCategory::Infra;
    }
    if ends_with_any(&[
        ".csv", ".db", ".parquet", ".proto", ".graphql", ".prisma", ".sql",
    ]) {
        return FileCategory::Data;
    }
    FileCategory::Code
}
