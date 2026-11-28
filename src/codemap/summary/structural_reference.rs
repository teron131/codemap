//! Builds and renders the structural references that role selection, outlines, and the summary text share.

use crate::text_utils::extent_samples;

use super::schema::StructuralReference;

pub fn explicit_reference(label: &str) -> StructuralReference {
    StructuralReference::Explicit {
        label: label.to_string(),
    }
}

/// `members` must already be sorted, since the examples are picked by position.
pub fn grouped_reference(label: &str, members: &[String]) -> StructuralReference {
    StructuralReference::Group {
        label: label.to_string(),
        count: members.len(),
        examples: extent_samples(members),
    }
}

/// Counted groups render with their extent samples, as in `packages/* [5]: api, …, core, …, web`.
pub fn render_structural_reference(reference: &StructuralReference) -> String {
    match reference {
        StructuralReference::Explicit { label } => label.clone(),
        StructuralReference::Group {
            label,
            count,
            examples,
        } => format!(
            "{label} [{count}]: {}",
            render_structural_examples(*count, examples)
        ),
    }
}

/// Marks only real gaps between sorted first, middle, and last extent samples.
fn render_structural_examples(count: usize, examples: &[String]) -> String {
    if count <= examples.len() || examples.len() != 3 {
        return examples.join(", ");
    }
    let positions = [0, (count - 1) / 2, count - 1];
    let mut rendered = vec![examples[0].clone()];
    for index in 1..examples.len() {
        if positions[index] - positions[index - 1] > 1 {
            rendered.push("…".to_string());
        }
        rendered.push(examples[index].clone());
    }
    rendered
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}
