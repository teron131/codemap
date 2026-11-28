//! The suffix and name vocabulary that discovery, path policy, search, and the inventory share: which files are listed, which the scanner parses, which directories are skipped, and which basenames mark an entry point.

use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use serde::Serialize;

use crate::path_utils::extname;

type NameSet = LazyLock<IndexSet<&'static str>>;

pub static ENTRYPOINT_BASENAMES: NameSet = LazyLock::new(|| {
    IndexSet::from([
        "__main__.py",
        "main.py",
        "app.py",
        "cli.py",
        "server.py",
        "main.js",
        "main.ts",
        "main.jsx",
        "main.tsx",
        "main.mjs",
        "main.cjs",
        "main.mts",
        "main.cts",
        "app.js",
        "app.ts",
        "app.jsx",
        "app.tsx",
        "app.mjs",
        "app.cjs",
        "app.mts",
        "app.cts",
        "index.js",
        "index.ts",
        "index.jsx",
        "index.tsx",
        "index.mjs",
        "index.cjs",
        "index.mts",
        "index.cts",
    ])
});

/// The whole TypeScript and JavaScript family, not TypeScript alone: one scanner and one import resolver serve all of it.
pub static TYPESCRIPT_SUFFIXES: NameSet = LazyLock::new(|| {
    IndexSet::from([".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts"])
});
pub static PYTHON_SUFFIXES: NameSet = LazyLock::new(|| IndexSet::from([".py"]));

/// A language the scanner parses, serialized as `python` or `typescript`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceLanguage {
    Python,
    TypeScript,
}

impl SourceLanguage {
    pub const ALL: [Self; 2] = [Self::Python, Self::TypeScript];

    pub fn suffixes(self) -> &'static IndexSet<&'static str> {
        match self {
            Self::Python => &PYTHON_SUFFIXES,
            Self::TypeScript => &TYPESCRIPT_SUFFIXES,
        }
    }
}

/// Compares the suffix case-sensitively, so `a.PY` has no source language.
pub fn source_language(file_path: &str) -> Option<SourceLanguage> {
    let suffix = extname(file_path);
    SourceLanguage::ALL
        .into_iter()
        .find(|language| language.suffixes().contains(suffix.as_str()))
}

/// Programming languages the scanner cannot parse: discovery lists their files, search ranks them as implementation source, and Codebase Memory supplies their definitions.
pub static UNPARSED_SOURCE_SUFFIXES: NameSet = LazyLock::new(|| {
    IndexSet::from([
        ".c", ".cc", ".cpp", ".cs", ".erl", ".ex", ".exs", ".go", ".h", ".hpp", ".hrl", ".hs",
        ".java", ".kt", ".kts", ".lua", ".php", ".rb", ".rs", ".scala", ".swift",
    ])
});

static TEXT_SUFFIXES: NameSet = LazyLock::new(|| {
    UNPARSED_SOURCE_SUFFIXES
        .iter()
        .copied()
        .chain([
            ".conf", ".css", ".eex", ".graphql", ".heex", ".html", ".json", ".jsonc", ".livemd",
            ".md", ".mmd", ".prisma", ".proto", ".rules", ".sh", ".sql", ".toml", ".txt", ".yaml",
            ".yml",
        ])
        .collect()
});

pub static SCAN_SUFFIXES: NameSet = LazyLock::new(|| {
    PYTHON_SUFFIXES
        .iter()
        .chain(TYPESCRIPT_SUFFIXES.iter())
        .chain(TEXT_SUFFIXES.iter())
        .copied()
        .collect()
});

pub static SCAN_BASENAMES: NameSet = LazyLock::new(|| {
    IndexSet::from([
        ".env",
        ".gitignore",
        "Dockerfile",
        "Justfile",
        "Makefile",
        "Procfile",
    ])
});

pub static IGNORED_FILE_SUFFIXES: NameSet = LazyLock::new(|| {
    IndexSet::from([
        ".7z",
        ".app",
        ".bak",
        ".beam",
        ".bin",
        ".csv",
        ".db",
        ".db-shm",
        ".db-wal",
        ".doc",
        ".docx",
        ".DS_Store",
        ".exe",
        ".gif",
        ".ico",
        ".ipynb",
        ".jpeg",
        ".jpg",
        ".local",
        ".lock",
        ".log",
        ".map",
        ".mp4",
        ".msg",
        ".parquet",
        ".pdf",
        ".png",
        ".pyc",
        ".sqlite",
        ".svg",
        ".tsbuildinfo",
        ".webp",
        ".xls",
        ".xlsm",
        ".xlsx",
        ".zip",
    ])
});

pub static IGNORED_DIR_NAMES: NameSet = LazyLock::new(|| {
    IndexSet::from([
        ".cache",
        ".context-graph",
        ".git",
        ".mypy_cache",
        ".next",
        ".pytest_cache",
        ".ruff_cache",
        ".turbo",
        ".understand-anything",
        ".venv",
        "__pycache__",
        "_build",
        "_generated",
        "_next",
        "backup",
        "build",
        "coverage",
        "deps",
        "dist",
        "out",
        "node_modules",
        "public",
        "references",
        "user-data",
        "venv",
        "vendor",
    ])
});

/// Ignored only directly under the project root, while `IGNORED_DIR_NAMES` apply at any depth.
pub static ROOT_IGNORED_DIR_NAMES: NameSet = LazyLock::new(|| IndexSet::from(["target"]));

pub static KEPT_HIDDEN_DIR_NAMES: NameSet = LazyLock::new(|| IndexSet::from([".github"]));

pub static TYPESCRIPT_LANGUAGE_BY_SUFFIX: LazyLock<IndexMap<&'static str, &'static str>> =
    LazyLock::new(|| {
        IndexMap::from([
            (".cjs", "javascript"),
            (".cts", "typescript"),
            (".js", "javascript"),
            (".jsx", "jsx"),
            (".mjs", "javascript"),
            (".mts", "typescript"),
            (".ts", "typescript"),
            (".tsx", "tsx"),
        ])
    });
