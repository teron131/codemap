//! Assembles `signals` output from working-tree sections. `top` and `all` also carry Codebase Memory function metrics labeled with their freshness.

use serde_json::{Map, Value};

use crate::source::docstrings::build_docstrings_data;
use crate::source::extraction::build_inventory;
use crate::source::graph::DETAILED_ANALYSIS_FILE_LIMIT;
use crate::source::scanner::discover_files;

use super::build::{ComputedSection, SignalSections, build_signal_sections};
use super::codebase_memory::add_backend_function_metrics;
use super::lightweight::build_lightweight_signal_payload;
use super::payload::{build_signal_payload, select_payload_section};
use super::schema::SignalSection;

/// Fails when working-tree analysis fails; backend failures only mark the payload's `freshness` as degraded.
pub fn build_signal_view(
    root: &str,
    section: SignalSection,
    include_tests: bool,
) -> anyhow::Result<Map<String, Value>> {
    let payload = build_working_tree_signal_payload(root, section, include_tests)?;
    add_backend_function_metrics(payload, section, root, include_tests)
}

/// The docstring sections skip the detailed-analysis limit: `docstrings` runs only the documentation rules, and `docstring-signals` previews only a few files.
fn build_working_tree_signal_payload(
    root: &str,
    section: SignalSection,
    include_tests: bool,
) -> anyhow::Result<Map<String, Value>> {
    let mut payload = Map::new();
    if section == SignalSection::Docstrings {
        payload.insert(
            "docstrings".to_string(),
            serde_json::to_value(build_docstrings_data(root)?)?,
        );
        return Ok(payload);
    }
    let files = discover_files(root)?;
    if section == SignalSection::DocstringSignals {
        let sections = build_signal_sections(root, &section_names(section), &files)?;
        payload.insert(
            "docstring_signals".to_string(),
            serde_json::to_value(
                sections
                    .docstring_signals
                    .expect("requested sections are built"),
            )?,
        );
        return Ok(payload);
    }
    if files.len() > DETAILED_ANALYSIS_FILE_LIMIT {
        let payload = build_lightweight_signal_payload(
            &build_inventory(root, Some(&files))?,
            include_tests,
            root,
        )?;
        return Ok(select_payload_section(payload, section));
    }
    let payload = build_signal_payload(
        &analyzed_sections(root, &section_names(section), &files)?,
        include_tests,
    );
    Ok(select_payload_section(payload, section))
}

fn analyzed_sections(
    root: &str,
    names: &[ComputedSection],
    files: &[String],
) -> anyhow::Result<SignalSections> {
    build_signal_sections(root, names, files).map_err(|error| {
        let message = format!("Signals unavailable: {error}");
        error.context(message)
    })
}

/// Selects collection work before scanning so focused views do not calculate discarded sections.
fn section_names(section: SignalSection) -> Vec<ComputedSection> {
    match section {
        SignalSection::All => vec![
            ComputedSection::Relationships,
            ComputedSection::Usage,
            ComputedSection::FunctionLengths,
            ComputedSection::FileProfiles,
            ComputedSection::DocstringSignals,
        ],
        SignalSection::Relationships => vec![ComputedSection::Relationships],
        SignalSection::Files => vec![ComputedSection::FileProfiles],
        SignalSection::Lengths => vec![ComputedSection::FunctionLengths],
        SignalSection::Top
        | SignalSection::Functions
        | SignalSection::Variables
        | SignalSection::Usage => vec![ComputedSection::Usage],
        SignalSection::DocstringSignals => vec![ComputedSection::DocstringSignals],
        SignalSection::Docstrings => vec![],
    }
}
