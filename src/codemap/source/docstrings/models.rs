//! The documentation report one source file yields, a shape the Python and TypeScript-family builders share so its readers never branch on language.

/// `inputs` and `outputs` are display text, with `none` for no parameters and `unannotated` for a missing return annotation.
#[derive(Debug, Clone)]
pub struct FunctionReport {
    pub name: String,
    pub line: usize,
    pub inputs: String,
    pub outputs: String,
    pub docstring: Option<String>,
    pub nested_functions: Vec<FunctionReport>,
}

#[derive(Debug, Clone)]
pub struct ClassReport {
    pub name: String,
    pub line: usize,
    pub docstring: Option<String>,
    pub methods: Vec<FunctionReport>,
    pub nested_classes: Vec<ClassReport>,
}

#[derive(Debug, Clone)]
pub struct FileReport {
    pub path: String,
    pub display_path: String,
    pub file_docstring: Option<String>,
    pub functions: Vec<FunctionReport>,
    pub classes: Vec<ClassReport>,
    /// `Some` when the file could not be read or parsed cleanly, which leaves the report empty: its documentation is unknown, not absent.
    pub parse_error: Option<String>,
}
