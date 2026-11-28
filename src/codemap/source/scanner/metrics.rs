//! Per-file measurement record that both language scanners fill and inspection, signals, and graph extraction share.

use crate::ast_grep::AstGrepMatch;

use super::constants::SourceLanguage;

/// `span` counts lines from `start_line`; `identifier` is `rel_path::name`, with Python qualifying nested names by their scopes as in `a.py::Outer.inner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSpan {
    pub name: String,
    pub identifier: String,
    pub span: usize,
    pub start_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassSpan {
    pub name: String,
    pub span: usize,
    pub start_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableDefinition {
    pub name: String,
    pub identifier: String,
    pub start_line: usize,
    pub module_level: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptReexportBinding {
    pub imported: Option<String>,
    pub exported: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeScriptImportKind {
    Import,
    Require,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptImport {
    pub target: String,
    pub kind: TypeScriptImportKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PythonImport {
    Import {
        names: Vec<String>,
    },
    From {
        level: usize,
        module: String,
        names: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCall {
    pub caller: String,
    pub callee: String,
    pub line_number: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptReexport {
    pub target: String,
    pub bindings: Option<Vec<TypeScriptReexportBinding>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetrics {
    pub path: String,
    pub rel_path: String,
    pub suffix: String,
    pub defines: usize,
    pub imports_local: usize,
    pub exports: usize,
    pub reexports_local: usize,
    pub lines: usize,
    pub extends: usize,
    pub inherits: usize,
    pub decorators: usize,
    pub jsx_components: usize,
    pub samples: Vec<String>,
    pub exported_names: Vec<String>,
    pub entrypoint_hint: bool,
    pub typescript_imports: Vec<TypeScriptImport>,
    pub typescript_reexports: Vec<TypeScriptReexport>,
    pub python_import_targets: Vec<String>,
    pub python_imports: Vec<PythonImport>,
    pub function_names: Vec<String>,
    pub variable_names: Vec<String>,
    pub variable_definitions: Vec<VariableDefinition>,
    pub function_spans: Vec<FunctionSpan>,
    pub class_spans: Vec<ClassSpan>,
    pub call_sites: Vec<SourceCall>,
}

impl FileMetrics {
    pub fn is_language(&self, language: SourceLanguage) -> bool {
        language.suffixes().contains(self.suffix.as_str())
    }
}

/// What import resolution reads of a file: `path`, `rel_path`, `suffix`, `python_imports`, `typescript_imports`, and the targets of `typescript_reexports`. An imports-only scan fills these exactly as a full scan does and nothing else.
pub type FileImports = FileMetrics;

pub fn create_file_metrics(path: &str, rel_path: &str, suffix: &str) -> FileMetrics {
    FileMetrics {
        path: path.to_string(),
        rel_path: rel_path.to_string(),
        suffix: suffix.to_string(),
        defines: 0,
        imports_local: 0,
        exports: 0,
        reexports_local: 0,
        lines: 0,
        extends: 0,
        inherits: 0,
        decorators: 0,
        jsx_components: 0,
        samples: vec![],
        exported_names: vec![],
        entrypoint_hint: false,
        typescript_imports: vec![],
        typescript_reexports: vec![],
        python_import_targets: vec![],
        python_imports: vec![],
        function_names: vec![],
        variable_names: vec![],
        variable_definitions: vec![],
        function_spans: vec![],
        class_spans: vec![],
        call_sites: vec![],
    }
}

/// A trailing newline does not start a line: `"a\nb\n"` and `"a\nb"` both count 2.
pub fn source_line_count(source: &str) -> usize {
    if source.is_empty() {
        return 0;
    }
    source.split('\n').count() - 1 + usize::from(!source.ends_with('\n'))
}

/// How many names a file's profile row shows.
const SAMPLE_LIMIT: usize = 5;

/// Keeps the first `SAMPLE_LIMIT` distinct names, since checking each new name against every earlier one is quadratic in a file's definitions.
pub fn add_sample(samples: &mut Vec<String>, value: &str) {
    if samples.len() < SAMPLE_LIMIT
        && !value.is_empty()
        && !samples.iter().any(|sample| sample == value)
    {
        samples.push(value.to_string());
    }
}

pub fn span_lines(found: &AstGrepMatch) -> usize {
    found.end_line - found.start_line + 1
}

pub fn definition_identifier(rel_path: &str, name: &str) -> String {
    format!("{rel_path}::{name}")
}

pub fn add_variable_definition(
    metrics: &mut FileMetrics,
    rel_path: &str,
    name: &str,
    start_line: usize,
    module_level: bool,
) {
    if name.is_empty() {
        return;
    }
    metrics.variable_definitions.push(VariableDefinition {
        name: name.to_string(),
        identifier: definition_identifier(rel_path, name),
        start_line,
        module_level,
    });
}
