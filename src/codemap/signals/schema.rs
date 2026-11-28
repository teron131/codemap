//! Section vocabulary for `signals` and the typed row shapes its section builders produce and its payload builders rank before serializing them.

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::math_utils::NumericStats;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalSection {
    All,
    Top,
    Relationships,
    Files,
    Lengths,
    Functions,
    Variables,
    Usage,
    DocstringSignals,
    Docstrings,
}

impl SignalSection {
    /// Sections the `signals` command accepts, in the order its invalid-choice error lists them.
    pub const ALL: [Self; 10] = [
        Self::All,
        Self::Top,
        Self::Relationships,
        Self::Files,
        Self::Lengths,
        Self::Functions,
        Self::Variables,
        Self::Usage,
        Self::DocstringSignals,
        Self::Docstrings,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|section| section.as_str() == value)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Top => "top",
            Self::Relationships => "relationships",
            Self::Files => "files",
            Self::Lengths => "lengths",
            Self::Functions => "functions",
            Self::Variables => "variables",
            Self::Usage => "usage",
            Self::DocstringSignals => "docstring-signals",
            Self::Docstrings => "docstrings",
        }
    }
}

/// A JSON object row, either a serialized payload row or an untrusted backend row, read through `json_utils`; the payload itself is a map of the same kind.
pub type Row = Map<String, Value>;

/// One value per structural language, serialized as `{ "python": …, "typescript": … }`.
#[derive(Debug, Clone, Serialize)]
pub struct ByLanguage<T> {
    pub python: T,
    pub typescript: T,
}

impl<T> ByLanguage<T> {
    pub fn map<U>(&self, convert: impl Fn(&T) -> U) -> ByLanguage<U> {
        ByLanguage {
            python: convert(&self.python),
            typescript: convert(&self.typescript),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TotalLabel {
    Lines,
}

/// A dense-file row whose counters are absent when the file was not parsed, as in unparsed lightweight rows; `total` counts declarations unless `total_label` says lines.
#[derive(Debug, Clone, Serialize)]
pub struct DenseFileRow {
    pub file: String,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defines: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imports_local: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exports: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reexports_local: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inherits: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsx_components: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decorators: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_label: Option<TotalLabel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileProfileRow {
    pub file: String,
    pub total: usize,
    pub lines: usize,
    pub defines: usize,
    pub imports_local: usize,
    pub exports: usize,
    pub reexports_local: usize,
    pub extends: usize,
    pub inherits: usize,
    pub jsx_components: usize,
    pub decorators: usize,
    pub samples: Vec<String>,
}

impl From<&FileProfileRow> for DenseFileRow {
    fn from(row: &FileProfileRow) -> Self {
        Self {
            file: row.file.clone(),
            total: row.total,
            lines: Some(row.lines),
            defines: Some(row.defines),
            imports_local: Some(row.imports_local),
            exports: Some(row.exports),
            reexports_local: Some(row.reexports_local),
            extends: Some(row.extends),
            inherits: Some(row.inherits),
            jsx_components: Some(row.jsx_components),
            decorators: Some(row.decorators),
            samples: Some(row.samples.clone()),
            total_label: None,
        }
    }
}

/// One defined function or variable; `count` is its mention count, and `lines` is set for functions while `module_level` is set for variables.
#[derive(Debug, Clone, Serialize)]
pub struct DefinitionRow {
    pub name: String,
    pub identifier: String,
    pub file: String,
    pub count: usize,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    #[serde(rename = "moduleLevel", skip_serializing_if = "Option::is_none")]
    pub module_level: Option<bool>,
    pub exported: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NameFrequencyRow {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FunctionLengthItem {
    pub identifier: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FunctionLengthSection<TItem = FunctionLengthItem> {
    #[serde(flatten)]
    pub stats: NumericStats,
    pub items: Vec<TItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileCountRow {
    pub file: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageSection {
    pub bins: UsageBins,
    pub tables: UsageTables,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageBins {
    pub typescript_functions: IndexMap<String, usize>,
    pub typescript_variables: IndexMap<String, usize>,
    pub python_functions: IndexMap<String, usize>,
    pub python_variables: IndexMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageTables {
    pub typescript_function_definitions: Vec<DefinitionRow>,
    pub typescript_variable_definitions: Vec<DefinitionRow>,
    pub python_function_definitions: Vec<DefinitionRow>,
    pub python_variable_definitions: Vec<DefinitionRow>,
}
