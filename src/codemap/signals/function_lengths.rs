//! Function-length sections per language, over each identifier's longest parsed span.

use indexmap::IndexMap;

use crate::math_utils::describe_numbers;
use crate::source::scanner::{FileMetrics, FunctionSpan, SourceLanguage};
use crate::text_utils::compare_text;

use super::schema::{ByLanguage, FunctionLengthItem, FunctionLengthSection};

pub fn function_lengths_by_language(
    scanned_files: &[FileMetrics],
) -> ByLanguage<FunctionLengthSection> {
    let section = |language| {
        let spans = scanned_files
            .iter()
            .filter(|metrics| metrics.is_language(language))
            .flat_map(|metrics| &metrics.function_spans);
        let items = ranked_lengths(spans);
        let counts: Vec<_> = items.iter().map(|row| row.count as f64).collect();
        FunctionLengthSection {
            stats: describe_numbers(&counts),
            items,
        }
    };
    ByLanguage {
        python: section(SourceLanguage::Python),
        typescript: section(SourceLanguage::TypeScript),
    }
}

pub fn ranked_lengths<'a>(
    spans: impl IntoIterator<Item = &'a FunctionSpan>,
) -> Vec<FunctionLengthItem> {
    let mut rows: Vec<FunctionLengthItem> = unique_function_spans(spans)
        .map(|item| FunctionLengthItem {
            identifier: item.identifier.clone(),
            count: item.span,
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| compare_text(&left.identifier, &right.identifier))
    });
    rows
}

/// Collapses repeated parser hits for one identifier to the longest span, the earliest on ties.
pub fn unique_function_spans<'a>(
    items: impl IntoIterator<Item = &'a FunctionSpan>,
) -> impl Iterator<Item = &'a FunctionSpan> {
    let mut by_identifier: IndexMap<&str, &FunctionSpan> = IndexMap::new();
    for item in items {
        let replace = match by_identifier.get(item.identifier.as_str()) {
            None => true,
            Some(current) => {
                item.span > current.span
                    || (item.span == current.span && item.start_line < current.start_line)
            }
        };
        if replace {
            by_identifier.insert(&item.identifier, item);
        }
    }
    by_identifier.into_values()
}
