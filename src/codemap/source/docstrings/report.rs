//! Runs the documentation rules over discovered or focused source files in one ast-grep pass, and shapes the reports into the `signals docstrings` payload, the `docstring-signals` previews, and per-symbol docstring lookups.

use std::sync::LazyLock;
use std::{fs, io};

use anyhow::Result;
use serde::Serialize;

use crate::ast_grep::{AstGrepRuleError, SyntaxRules, map_files};
use crate::path_utils::{dirname, extname, is_absolute, is_directory, is_file, resolve};
use crate::source::scanner::{SourceLanguage, discover_files, relative_path, source_language};
use crate::text_utils::{js_trim, js_trim_end, utf16_len, utf16_slice};

use super::models::{ClassReport, FileReport, FunctionReport};
use super::python::{PYTHON_DOCSTRING_RULES, python_file_report};
use super::typescript::{TYPESCRIPT_DOCSTRING_RULES, typescript_file_report};

#[derive(Debug, Clone, Serialize)]
pub struct FunctionPayload {
    pub name: String,
    pub qualified_name: String,
    pub line: usize,
    pub inputs: String,
    pub outputs: String,
    pub docstring: Option<String>,
    pub docstring_preview: String,
    pub nested_functions: Vec<FunctionPayload>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClassPayload {
    pub name: String,
    pub qualified_name: String,
    pub line: usize,
    pub docstring: Option<String>,
    pub docstring_preview: String,
    pub methods: Vec<FunctionPayload>,
    pub nested_classes: Vec<ClassPayload>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileReportPayload {
    pub file: String,
    pub suffix: String,
    pub parse_error: Option<String>,
    pub file_docstring: Option<String>,
    pub file_docstring_preview: String,
    pub functions: Vec<FunctionPayload>,
    pub classes: Vec<ClassPayload>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocstringsData {
    pub files: usize,
    pub python_files: usize,
    pub typescript_files: usize,
    pub functions: usize,
    pub class_methods: usize,
    pub classes: usize,
    pub file_reports: Vec<FileReportPayload>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FilePreview {
    pub file: String,
    pub preview: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolDocstringKind {
    Class,
    Function,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileDocstringCount {
    pub present: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MainFunctionDocstring {
    pub file: String,
    pub qualified_name: String,
    pub line: usize,
    pub inputs: String,
    pub outputs: String,
    pub docstring_preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocstringSignals {
    pub files_considered: usize,
    pub python_files_considered: usize,
    pub typescript_files_considered: usize,
    pub file_docstrings: FileDocstringCount,
    pub file_docstring_previews: Vec<FilePreview>,
    pub likely_main_function_docstrings: Vec<MainFunctionDocstring>,
}

fn collect_supported_files(target_path: &str) -> Result<Vec<String>> {
    Ok(discover_files(target_path)?
        .into_iter()
        .filter(|file_path| source_language(file_path).is_some())
        .collect())
}

const PREVIEW_MAX_LENGTH: usize = 1000;

/// The first non-blank line, or `none` without one; a line longer than `PREVIEW_MAX_LENGTH` UTF-16 units is cut at its last space before the limit and ends in `...`, so a line of 250 `word`s keeps 199 of them.
pub fn docstring_preview(docstring: Option<&str>) -> String {
    let fallback = "none";
    let Some(docstring) = docstring.filter(|docstring| !docstring.is_empty()) else {
        return fallback.to_string();
    };
    let Some(first_line) = docstring
        .split('\n')
        .map(|line| js_trim(line.strip_suffix('\r').unwrap_or(line)))
        .find(|line| !line.is_empty())
    else {
        return fallback.to_string();
    };
    if utf16_len(first_line) <= PREVIEW_MAX_LENGTH {
        return first_line.to_string();
    }
    let cut = utf16_slice(first_line, 0, Some(PREVIEW_MAX_LENGTH as isize - 3));
    let kept = match cut.rfind(' ') {
        Some(word_end) if word_end > 0 => &cut[..word_end],
        _ => cut.as_str(),
    };
    format!("{}...", js_trim_end(kept))
}

fn resolve_focus_paths_in_order(focus_files: &[String], module_root: &str) -> Vec<String> {
    focus_files
        .iter()
        .map(|raw_focus_path| {
            if is_absolute(raw_focus_path) {
                raw_focus_path.clone()
            } else {
                resolve(&[module_root, raw_focus_path])
            }
        })
        .collect()
}

const LIKELY_MAIN_FUNCTION_NAMES: [&str; 11] = [
    "main",
    "run",
    "start",
    "serve",
    "cli",
    "app",
    "create_app",
    "build_app",
    "invoke",
    "execute",
    "handler",
];

const LIKELY_MAIN_FUNCTION_PREFIXES: [&str; 7] = [
    "build_", "create_", "load_", "fetch_", "resolve_", "get_", "display_",
];

fn function_priority(report: &FunctionReport) -> [i64; 3] {
    let lowered_name = report.name.to_lowercase();
    let has_docstring = if report
        .docstring
        .as_deref()
        .is_some_and(|text| !text.is_empty())
    {
        0
    } else {
        1
    };
    let is_dunder = if lowered_name.starts_with("__") && lowered_name.ends_with("__") {
        1
    } else {
        0
    };
    let mut public_rank = 2;
    if LIKELY_MAIN_FUNCTION_NAMES.contains(&lowered_name.as_str()) {
        public_rank = 0;
    } else if LIKELY_MAIN_FUNCTION_PREFIXES
        .iter()
        .any(|prefix| lowered_name.starts_with(prefix))
    {
        public_rank = 1;
    } else if lowered_name.starts_with('_') {
        public_rank = 3;
    }
    [has_docstring, is_dunder, public_rank]
}

fn function_signal_candidates<'a>(
    report: &'a FunctionReport,
    owner_name: Option<&str>,
) -> Vec<(String, &'a FunctionReport)> {
    let qualified_name = match owner_name {
        None => report.name.clone(),
        Some(owner_name) => format!("{owner_name}.{}", report.name),
    };
    let mut candidates = vec![(qualified_name.clone(), report)];
    for nested_report in &report.nested_functions {
        candidates.extend(function_signal_candidates(
            nested_report,
            Some(&qualified_name),
        ));
    }
    candidates
}

fn collect_signal_functions(report: &FileReport) -> Vec<(String, &FunctionReport)> {
    let mut candidates = vec![];
    for function_report in &report.functions {
        candidates.extend(function_signal_candidates(function_report, None));
    }
    for class_report in &report.classes {
        for method_report in &class_report.methods {
            candidates.extend(function_signal_candidates(
                method_report,
                Some(&class_report.name),
            ));
        }
    }
    candidates.sort_by(|left, right| {
        function_priority(left.1)
            .cmp(&function_priority(right.1))
            .then(left.1.line.cmp(&right.1.line))
    });
    candidates
}

fn function_payload(report: FunctionReport, qualified_name: String) -> FunctionPayload {
    let preview = docstring_preview(report.docstring.as_deref());
    FunctionPayload {
        name: report.name,
        line: report.line,
        inputs: report.inputs,
        outputs: report.outputs,
        docstring: report.docstring,
        docstring_preview: preview,
        nested_functions: report
            .nested_functions
            .into_iter()
            .map(|nested_report| {
                let name = format!("{qualified_name}.{}", nested_report.name);
                function_payload(nested_report, name)
            })
            .collect(),
        qualified_name,
    }
}

fn class_payload(report: ClassReport, qualified_name: String) -> ClassPayload {
    let preview = docstring_preview(report.docstring.as_deref());
    ClassPayload {
        name: report.name,
        line: report.line,
        docstring: report.docstring,
        docstring_preview: preview,
        methods: report
            .methods
            .into_iter()
            .map(|method_report| {
                let name = format!("{qualified_name}.{}", method_report.name);
                function_payload(method_report, name)
            })
            .collect(),
        nested_classes: report
            .nested_classes
            .into_iter()
            .map(|nested_class| {
                let name = format!("{qualified_name}.{}", nested_class.name);
                class_payload(nested_class, name)
            })
            .collect(),
        qualified_name,
    }
}

fn count_functions(functions: &[FunctionReport]) -> usize {
    functions
        .iter()
        .map(|report| 1 + count_functions(&report.nested_functions))
        .sum()
}

fn count_class_methods(classes: &[ClassReport]) -> usize {
    classes
        .iter()
        .map(|class_report| {
            count_functions(&class_report.methods)
                + count_class_methods(&class_report.nested_classes)
        })
        .sum()
}

fn count_classes(classes: &[ClassReport]) -> usize {
    classes
        .iter()
        .map(|class_report| 1 + count_classes(&class_report.nested_classes))
        .sum()
}

fn supported_focus_paths(paths: Vec<String>) -> Vec<String> {
    paths
        .into_iter()
        .filter(|file_path| is_file(file_path) && source_language(file_path).is_some())
        .collect()
}

/// Display paths, and relative focus files, are relative to the module root: `target_path` or, for a file, its directory; `Some` focus files replace discovery, so an empty list reports nothing.
pub fn collect_reports(
    target_path: &str,
    focus_files: Option<&[String]>,
) -> Result<Vec<FileReport>> {
    let module_root = if is_directory(target_path) {
        target_path.to_string()
    } else {
        dirname(target_path)
    };
    let supported_files = match focus_files {
        Some(focus_files) => {
            supported_focus_paths(resolve_focus_paths_in_order(focus_files, &module_root))
        }
        None => collect_supported_files(target_path)?,
    };
    let files: Vec<(String, String)> = supported_files
        .into_iter()
        .map(|file_path| {
            let display_path = relative_path(&file_path, &module_root);
            (file_path, display_path)
        })
        .collect();
    build_file_reports(&files)
}

static DOC_RULES: LazyLock<Result<SyntaxRules, AstGrepRuleError>> = LazyLock::new(|| {
    SyntaxRules::compile(
        &[
            PYTHON_DOCSTRING_RULES.as_slice(),
            TYPESCRIPT_DOCSTRING_RULES.as_slice(),
        ]
        .concat(),
    )
});

/// Each file's read failure stays in its report.
fn build_file_reports(files: &[(String, String)]) -> Result<Vec<FileReport>> {
    map_files(files, |(path, display_path)| {
        let mut report = FileReport {
            path: path.clone(),
            display_path: display_path.clone(),
            file_docstring: None,
            functions: Vec::new(),
            classes: Vec::new(),
            parse_error: None,
        };
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                report.parse_error = Some(read_error_message(path, &error));
                return Ok(report);
            }
        };
        let (source, matches) = DOC_RULES
            .as_ref()
            .map_err(Clone::clone)?
            .linked_matches(path, &bytes);
        Ok(if source_language(path) == Some(SourceLanguage::Python) {
            python_file_report(report, &matches)
        } else {
            typescript_file_report(report, &source, &matches)
        })
    })
    .into_iter()
    .collect()
}

/// `CODE: description, open 'path'`, the code an errno name and the description its lowercased text, reworded for `EISDIR` and `ELOOP`, as in `EACCES: permission denied, open '/a/b.py'`; an error without an OS code prints as itself.
fn read_error_message(file_path: &str, error: &io::Error) -> String {
    let Some(number) = error.raw_os_error() else {
        return error.to_string();
    };
    let errno = nix::errno::Errno::from_raw(number);
    let description = match errno {
        nix::errno::Errno::EISDIR => "illegal operation on a directory".to_string(),
        nix::errno::Errno::ELOOP => "too many symbolic links encountered".to_string(),
        _ => errno.desc().to_lowercase(),
    };
    format!("{errno:?}: {description}, open '{file_path}'")
}

/// Parses the file afresh; callers already holding its report use `symbol_docstring`. `line` 0 accepts the first definition with that name.
pub fn docstring_for_symbol(
    file_path: &str,
    display_path: &str,
    kind: SymbolDocstringKind,
    name: &str,
    line: usize,
) -> Result<Option<String>> {
    if source_language(file_path).is_none() {
        return Ok(None);
    }
    let reports = build_file_reports(&[(file_path.to_string(), display_path.to_string())])?;
    Ok(symbol_docstring(&reports[0], kind, name, line))
}

/// Matches a symbol against an existing report so one operation can reuse its file parse; `line` 0 accepts the first definition with that name.
pub fn symbol_docstring(
    report: &FileReport,
    kind: SymbolDocstringKind,
    name: &str,
    line: usize,
) -> Option<String> {
    let function_docstring = if kind == SymbolDocstringKind::Function {
        matching_function_docstring(&report.functions, name, line)
    } else {
        None
    };
    function_docstring.or_else(|| matching_class_docstring(&report.classes, name, line, kind))
}

fn matching_function_docstring(
    reports: &[FunctionReport],
    name: &str,
    line: usize,
) -> Option<String> {
    for report in reports {
        if report.name == name && (line == 0 || report.line == line) {
            return report.docstring.clone();
        }
        let nested = matching_function_docstring(&report.nested_functions, name, line);
        if nested.is_some() {
            return nested;
        }
    }
    None
}

fn matching_class_docstring(
    reports: &[ClassReport],
    name: &str,
    line: usize,
    kind: SymbolDocstringKind,
) -> Option<String> {
    for report in reports {
        if kind == SymbolDocstringKind::Class
            && report.name == name
            && (line == 0 || report.line == line)
        {
            return report.docstring.clone();
        }
        let nested = matching_class_docstring(&report.nested_classes, name, line, kind);
        if nested.is_some() {
            return nested;
        }
        let method = if kind == SymbolDocstringKind::Function {
            matching_function_docstring(&report.methods, name, line)
        } else {
            None
        };
        if method.is_some() {
            return method;
        }
    }
    None
}

fn count_language(reports: &[FileReport], language: SourceLanguage) -> usize {
    reports
        .iter()
        .filter(|report| source_language(&report.path) == Some(language))
        .count()
}

pub fn build_docstrings_data(target_path: &str) -> Result<DocstringsData> {
    let reports = collect_reports(target_path, None)?;
    Ok(DocstringsData {
        files: reports.len(),
        python_files: count_language(&reports, SourceLanguage::Python),
        typescript_files: count_language(&reports, SourceLanguage::TypeScript),
        functions: reports
            .iter()
            .map(|report| count_functions(&report.functions))
            .sum(),
        class_methods: reports
            .iter()
            .map(|report| count_class_methods(&report.classes))
            .sum(),
        classes: reports
            .iter()
            .map(|report| count_classes(&report.classes))
            .sum(),
        file_reports: reports
            .into_iter()
            .map(|report| {
                let preview = docstring_preview(report.file_docstring.as_deref());
                FileReportPayload {
                    file: report.display_path,
                    suffix: extname(&report.path),
                    parse_error: report.parse_error,
                    file_docstring: report.file_docstring,
                    file_docstring_preview: preview,
                    functions: report
                        .functions
                        .into_iter()
                        .map(|function_report| {
                            let name = function_report.name.clone();
                            function_payload(function_report, name)
                        })
                        .collect(),
                    classes: report
                        .classes
                        .into_iter()
                        .map(|class_report| {
                            let name = class_report.name.clone();
                            class_payload(class_report, name)
                        })
                        .collect(),
                }
            })
            .collect(),
    })
}

/// Previews the first `max_files` focused files; `max_functions` caps function rows across them.
pub fn build_docstring_signals(
    target_path: &str,
    focus_files: &[String],
    max_files: usize,
    max_functions: usize,
) -> Result<DocstringSignals> {
    let focused_reports = collect_reports(target_path, Some(focus_files))?;
    let file_docstring_count = focused_reports
        .iter()
        .filter(|report| {
            report
                .file_docstring
                .as_deref()
                .is_some_and(|text| !text.is_empty())
        })
        .count();
    let shown_reports = &focused_reports[..focused_reports.len().min(max_files)];
    let function_items: Vec<MainFunctionDocstring> = shown_reports
        .iter()
        .flat_map(|report| {
            collect_signal_functions(report)
                .into_iter()
                .map(|(qualified_name, function_report)| MainFunctionDocstring {
                    file: report.display_path.clone(),
                    qualified_name,
                    line: function_report.line,
                    inputs: function_report.inputs.clone(),
                    outputs: function_report.outputs.clone(),
                    docstring_preview: docstring_preview(function_report.docstring.as_deref()),
                })
        })
        .take(max_functions)
        .collect();

    Ok(DocstringSignals {
        files_considered: focused_reports.len(),
        python_files_considered: count_language(&focused_reports, SourceLanguage::Python),
        typescript_files_considered: count_language(&focused_reports, SourceLanguage::TypeScript),
        file_docstrings: FileDocstringCount {
            present: file_docstring_count,
            total: focused_reports.len(),
        },
        file_docstring_previews: shown_reports
            .iter()
            .map(|report| FilePreview {
                file: report.display_path.clone(),
                preview: docstring_preview(report.file_docstring.as_deref()),
            })
            .collect(),
        likely_main_function_docstrings: function_items,
    })
}
