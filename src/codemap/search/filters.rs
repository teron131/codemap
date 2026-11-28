//! The `--graph` filter set and the text and glob matching both graph lanes apply to it.

use std::sync::LazyLock;

use crate::regex_utils::JsRegex;

/// Filters the backend graph lane and its working-tree fallback both honor.
#[derive(Debug)]
pub struct GraphSearchFilters {
    pub label: Option<String>,
    pub name_pattern: Option<TextFilter>,
    pub qn_pattern: Option<TextFilter>,
    pub file_pattern: Option<GlobFilter>,
    pub relationship: Option<String>,
    pub min_degree: Option<i64>,
    pub max_degree: Option<i64>,
    pub exclude_entry_points: bool,
    pub offset: Option<i64>,
}

impl GraphSearchFilters {
    pub fn is_empty(&self) -> bool {
        self.label.is_none()
            && self.name_pattern.is_none()
            && self.qn_pattern.is_none()
            && self.file_pattern.is_none()
            && self.relationship.is_none()
            && self.min_degree.is_none()
            && self.max_degree.is_none()
            && !self.exclude_entry_points
            && self.offset.is_none()
    }

    pub fn matches_names(&self, name: &str, qualified_name: &str) -> bool {
        self.name_pattern
            .as_ref()
            .is_none_or(|filter| filter.matches(name))
            && self
                .qn_pattern
                .as_ref()
                .is_none_or(|filter| filter.matches(qualified_name))
    }
}

/// A regex text filter; a pattern that is not a valid regex matches as a literal substring.
#[derive(Debug)]
pub enum TextFilter {
    Regex(JsRegex),
    Literal(String),
}

impl TextFilter {
    pub fn new(pattern: &str) -> Self {
        match JsRegex::try_new(pattern, "") {
            Ok(regex) => TextFilter::Regex(regex),
            Err(_) => TextFilter::Literal(pattern.to_string()),
        }
    }

    fn matches(&self, value: &str) -> bool {
        match self {
            TextFilter::Regex(regex) => regex.test(value),
            TextFilter::Literal(pattern) => value.contains(pattern.as_str()),
        }
    }
}

/// Only `*` is special and it also crosses `/`, so `src/*.ts` matches `src/a/b.ts`; the pattern must cover the whole path. `pattern` is what the backend receives.
#[derive(Debug)]
pub struct GlobFilter {
    pub pattern: String,
    regex: JsRegex,
}

impl GlobFilter {
    pub fn new(pattern: String) -> Self {
        let regex = glob_pattern_regex(&pattern);
        Self { pattern, regex }
    }

    pub fn matches(&self, value: &str) -> bool {
        self.regex.test(value)
    }
}

static REGEX_METACHARACTER: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"[\\^$+?.()|[\]{}]", "g"));

/// Each run between `*`s is escaped and the `*`s become `.*`, anchored at both ends, so no pattern can be invalid: `a.b*` → `^a\.b.*$`.
fn glob_pattern_regex(pattern: &str) -> JsRegex {
    let source = pattern
        .split('*')
        .map(|part| REGEX_METACHARACTER.replace(part, r"\$&"))
        .collect::<Vec<_>>()
        .join(".*");
    JsRegex::new(&format!("^{source}$"), "")
}
