//! The working-tree meaning of a qualified name such as `Model.save`: which class or module a definition belongs to, decided from one file's scanned spans so search and inspection agree.

use std::sync::LazyLock;

use crate::path_utils::basename;
use crate::regex_utils::JsRegex;

use super::metrics::FileMetrics;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifiedName {
    pub owner: String,
    pub member: String,
}

static QUALIFIED_NAME: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^(?:[A-Za-z_$][\w$]*\.)*([A-Za-z_$][\w$]*)\.([A-Za-z_$][\w$]*)$",
        "",
    )
});

/// Reads a dotted identifier chain by its last two segments, as in `pkg.Owner.member` → `{ owner: "Owner", member: "member" }`; `None` for any other text.
pub fn qualified_name(text: &str) -> Option<QualifiedName> {
    let found = QUALIFIED_NAME.exec(text)?;
    Some(QualifiedName {
        owner: found.group(1)?.to_string(),
        member: found.group(2)?.to_string(),
    })
}

/// True when the definition starting at `line` sits directly in the body of a class named `owner`, or outside every class and function in a file whose stem is `owner`.
///
/// A definition nested inside one of the class's methods is not a member.
/// One that starts on its owner's first line is not recognized, because spans carry lines without columns.
pub fn is_member_of(metrics: &FileMetrics, owner: &str, line: usize) -> bool {
    let mut enclosing: Option<(&str, usize, bool)> = None;
    let spans = metrics
        .class_spans
        .iter()
        .map(|span| (span.name.as_str(), span.start_line, span.span, true))
        .chain(
            metrics
                .function_spans
                .iter()
                .map(|span| (span.name.as_str(), span.start_line, span.span, false)),
        );
    for (name, start_line, span, is_class) in spans {
        let contains_line = start_line < line && line < start_line + span;
        if contains_line
            && enclosing.is_none_or(|(_, enclosing_start, _)| start_line > enclosing_start)
        {
            enclosing = Some((name, start_line, is_class));
        }
    }
    match enclosing {
        None => basename(&metrics.rel_path, Some(&metrics.suffix)) == owner,
        Some((name, _, is_class)) => is_class && name == owner,
    }
}
