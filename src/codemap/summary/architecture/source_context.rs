//! The source context one summary shares: authored source scanned once, its symbols by name, documentation parsed on first use, the language shares by source bytes, and the files only Codebase Memory describes, admitted per suffix.

use std::cell::RefCell;
use std::fs;
use std::sync::LazyLock;

use crate::path_utils::{extname, relative};
use crate::regex_utils::JsRegex;
use crate::source::docstrings::{
    FileReport, SymbolDocstringKind, collect_reports, docstring_preview, symbol_docstring,
};
use crate::source::extraction::{ImportResolver, language_for_path};
use crate::source::scanner::{
    FileMetrics, discover_files, is_generated_path, is_supported_source_path, is_test_path,
    scan_files,
};
use crate::summary::schema::LanguageSummary;
use crate::text_utils::{compare_text, js_trim, split_lines};
use indexmap::{IndexMap, IndexSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSymbol {
    pub name: String,
    pub file: String,
    pub line: usize,
}

pub struct SourceContext {
    pub root: String,
    pub discovered_files: Vec<String>,
    pub files: Vec<FileMetrics>,
    /// Each file's index in `files`; `file_metrics` reads through it.
    pub files_by_path: IndexMap<String, usize>,
    pub symbols_by_name: IndexMap<String, Vec<SourceSymbol>>,
    /// Documentation parsed so far within this summary; `None` records a failed or missing report.
    pub reports: RefCell<IndexMap<String, Option<FileReport>>>,
    pub resolver: ImportResolver,
}

impl SourceContext {
    pub fn file_metrics(&self, rel_path: &str) -> Option<&FileMetrics> {
        self.files_by_path
            .get(rel_path)
            .map(|&index| &self.files[index])
    }
}

/// Measures authored languages by source bytes, matching GitHub's basic convention; files without a suffix are left out.
pub fn language_summaries(source: &SourceContext) -> anyhow::Result<Vec<LanguageSummary>> {
    let mut bytes_by_language: IndexMap<String, u64> = IndexMap::new();
    for metrics in &source.files {
        let Some(language) = language_name(&metrics.rel_path) else {
            continue;
        };
        let size = fs::metadata(&metrics.path)?.len();
        *bytes_by_language.entry(language).or_insert(0) += size;
    }
    let total_bytes: u64 = bytes_by_language.values().sum();
    if total_bytes == 0 {
        return Ok(Vec::new());
    }
    let mut languages: Vec<(String, u64)> = bytes_by_language.into_iter().collect();
    languages.sort_by(|left, right| {
        right
            .1
            .cmp(&left.1)
            .then_with(|| compare_text(&left.0, &right.0))
    });
    Ok(languages
        .into_iter()
        .map(|(name, bytes)| LanguageSummary {
            name,
            share: bytes as f64 / total_bytes as f64,
        })
        .collect())
}

/// GitHub's names for the inventory languages whose capitalized identifier is not one; syntax variants and headers join their language.
fn github_language_name(language: &str) -> Option<&'static str> {
    Some(match language {
        "javascript" | "jsx" => "JavaScript",
        "typescript" | "tsx" => "TypeScript",
        "c-header" => "C",
        "cpp" | "cpp-header" => "C++",
        "csharp" => "C#",
        "erlang-header" => "Erlang",
        "php" => "PHP",
        _ => return None,
    })
}

/// Groups syntax variants under the language names GitHub users expect.
fn language_name(rel_path: &str) -> Option<String> {
    if extname(rel_path).is_empty() {
        return None;
    }
    let language = language_for_path(rel_path);
    if let Some(name) = github_language_name(&language) {
        return Some(name.to_string());
    }
    let mut characters = language.chars();
    Some(match characters.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), characters.as_str()),
        None => String::new(),
    })
}

/// Discovers the tree once and scans supported production source for exports and symbol descriptions.
pub fn build_source_context(root: &str) -> anyhow::Result<SourceContext> {
    let discovered_files = discover_files(root)?;
    let source_paths: Vec<String> = discovered_files
        .iter()
        .filter(|file_path| {
            let relative = relative(root, file_path);
            is_supported_source_path(&relative)
                && !is_generated_path(&relative)
                && !is_test_path(&relative)
        })
        .cloned()
        .collect();
    let files = scan_files(&source_paths, root)?;
    let files_by_path = index_by_path(&files);
    let mut symbols_by_name: IndexMap<String, Vec<SourceSymbol>> = IndexMap::new();
    for metrics in &files {
        for span in &metrics.function_spans {
            symbols_by_name
                .entry(span.name.clone())
                .or_default()
                .push(SourceSymbol {
                    name: span.name.clone(),
                    file: metrics.rel_path.clone(),
                    line: span.start_line,
                });
        }
    }
    for metrics in &files {
        for name in &metrics.exported_names {
            if symbols_by_name
                .get(name)
                .is_some_and(|symbols| symbols.iter().any(|symbol| symbol.file == metrics.rel_path))
            {
                continue;
            }
            symbols_by_name
                .entry(name.clone())
                .or_default()
                .push(SourceSymbol {
                    name: name.clone(),
                    file: metrics.rel_path.clone(),
                    line: 0,
                });
        }
    }
    let resolver = ImportResolver::new(root, files_by_path.keys().cloned().collect())?;
    Ok(SourceContext {
        root: root.to_string(),
        discovered_files,
        files,
        files_by_path,
        symbols_by_name,
        reports: RefCell::new(IndexMap::new()),
        resolver,
    })
}

fn index_by_path(files: &[FileMetrics]) -> IndexMap<String, usize> {
    files
        .iter()
        .enumerate()
        .map(|(index, metrics)| (metrics.rel_path.clone(), index))
        .collect()
}

// Below this share of source bytes a backend-only language stays out of the summary; lower it and incidental scripts and templates add languages and files to a Python or TypeScript project's summary.
const BACKEND_LANGUAGE_MIN_SHARE: f64 = 0.01;

/// Keeps the backend-described files that count as project source, decided per suffix without a language list.
///
/// A suffix needs a function or method somewhere, which drops the sections the backend reports in configuration and markup files, and at least `BACKEND_LANGUAGE_MIN_SHARE` of the source bytes.
pub fn backend_source_files(
    scanned_files: &[FileMetrics],
    backend_files: &[FileMetrics],
) -> anyhow::Result<Vec<FileMetrics>> {
    let callable_suffixes: IndexSet<&str> = backend_files
        .iter()
        .filter(|metrics| !metrics.function_spans.is_empty())
        .map(|metrics| metrics.suffix.as_str())
        .collect();
    let candidates: Vec<&FileMetrics> = backend_files
        .iter()
        .filter(|metrics| callable_suffixes.contains(metrics.suffix.as_str()))
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut bytes_by_suffix: IndexMap<&str, u64> = IndexMap::new();
    for metrics in &candidates {
        let size = fs::metadata(&metrics.path)?.len();
        *bytes_by_suffix.entry(metrics.suffix.as_str()).or_insert(0) += size;
    }
    let mut scanned_bytes = 0;
    for metrics in scanned_files {
        scanned_bytes += fs::metadata(&metrics.path)?.len();
    }
    let total_bytes = (scanned_bytes + bytes_by_suffix.values().sum::<u64>()) as f64;
    Ok(candidates
        .into_iter()
        .filter(|metrics| {
            bytes_by_suffix[metrics.suffix.as_str()] as f64
                >= total_bytes * BACKEND_LANGUAGE_MIN_SHARE
        })
        .cloned()
        .collect())
}

/// Adds the files only Codebase Memory can describe, with their definitions as resolvable symbols; the import resolver keeps covering scanned files alone.
pub fn with_backend_files(source: SourceContext, backend_files: Vec<FileMetrics>) -> SourceContext {
    if backend_files.is_empty() {
        return source;
    }
    let mut symbols_by_name = source.symbols_by_name;
    for metrics in &backend_files {
        let spans = metrics
            .function_spans
            .iter()
            .map(|span| (&span.name, span.start_line))
            .chain(
                metrics
                    .class_spans
                    .iter()
                    .map(|span| (&span.name, span.start_line)),
            );
        for (name, line) in spans {
            symbols_by_name
                .entry(name.clone())
                .or_default()
                .push(SourceSymbol {
                    name: name.clone(),
                    file: metrics.rel_path.clone(),
                    line,
                });
        }
    }
    let mut files = source.files;
    files.extend(backend_files);
    SourceContext {
        files_by_path: index_by_path(&files),
        files,
        symbols_by_name,
        ..source
    }
}

/// Finds one source definition, using backend qualification to disambiguate duplicate names; `None` while the name stays ambiguous.
pub fn resolve_source_symbol<'s>(
    source: &'s SourceContext,
    name: &str,
    qualified_name: Option<&str>,
) -> Option<&'s SourceSymbol> {
    let candidates = source
        .symbols_by_name
        .get(name)
        .map_or(&[][..], Vec::as_slice);
    if candidates.len() == 1 {
        return candidates.first();
    }
    if let Some(qualified_name) = qualified_name {
        let qualified: Vec<&SourceSymbol> = candidates
            .iter()
            .filter(|candidate| qualified_name.contains(&source_module_name(&candidate.file)))
            .collect();
        if qualified.len() == 1 {
            return qualified.first().copied();
        }
    }
    None
}

static DECLARATION_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.d\.ts$", ""));
static FILE_SUFFIX: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\.[^.]+$", ""));

/// Converts a source path into the module fragment used in backend qualified names: `src/app/main.ts` → `src.app.main`.
fn source_module_name(file_path: &str) -> String {
    FILE_SUFFIX
        .replace(&DECLARATION_SUFFIX.replace(file_path, ""), "")
        .replace('/', ".")
}

/// Reads a symbol docstring, then falls back to its owning file overview.
pub fn symbol_description(
    source: &SourceContext,
    symbol: &SourceSymbol,
) -> anyhow::Result<Option<String>> {
    let Some(report) = file_report(source, &symbol.file)? else {
        return Ok(None);
    };
    let docstring = symbol_docstring(
        &report,
        SymbolDocstringKind::Function,
        &symbol.name,
        symbol.line,
    )
    .or_else(|| {
        symbol_docstring(
            &report,
            SymbolDocstringKind::Class,
            &symbol.name,
            symbol.line,
        )
    });
    match short_description(docstring.as_deref()) {
        Some(description) => Ok(Some(description)),
        None => file_description(source, &symbol.file),
    }
}

/// The first sentence of the file overview's first line; `None` without an overview.
pub fn file_description(source: &SourceContext, file: &str) -> anyhow::Result<Option<String>> {
    let report = file_report(source, file)?;
    let preview = report.map(|report| docstring_preview(report.file_docstring.as_deref()));
    Ok(match preview.as_deref() {
        Some("none") => None,
        preview => short_description(preview),
    })
}

/// Parses each file's documentation at most once within this summary, including failed or missing reports.
fn file_report(source: &SourceContext, file: &str) -> anyhow::Result<Option<FileReport>> {
    if !source.reports.borrow().contains_key(file) {
        let reports = collect_reports(&source.root, Some(&[file.to_string()]))?;
        source
            .reports
            .borrow_mut()
            .insert(file.to_string(), reports.into_iter().next());
    }
    Ok(source.reports.borrow().get(file).cloned().flatten())
}

static PARAGRAPH_BREAK: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\n\s*\n", ""));
static FIRST_SENTENCE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^.*?[.!?](?:\s|$)", ""));

/// Keeps the first sentence of the first paragraph, its lines joined by spaces, a sentence ending at `.`, `!`, or `?` before whitespace or the end: `Loads the\nconfig. Then validates it.\n\nSecond paragraph.` → `Loads the config.`; `None` when no text remains.
fn short_description(value: Option<&str>) -> Option<String> {
    let value = value?;
    let first = PARAGRAPH_BREAK.split(value, Some(1)).first().copied()?;
    let lines: Vec<&str> = split_lines(first)
        .into_iter()
        .map(js_trim)
        .filter(|line| !line.is_empty())
        .collect();
    let joined = lines.join(" ");
    let paragraph = js_trim(&joined);
    if paragraph.is_empty() {
        return None;
    }
    Some(match FIRST_SENTENCE.exec(paragraph) {
        Some(sentence) => js_trim(sentence.as_str()).to_string(),
        None => paragraph.to_string(),
    })
}
