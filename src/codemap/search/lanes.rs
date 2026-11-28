//! Orders the `search` lanes so direct paths and definitions answer first, and prints the first lane with an answer.

use super::codebase_memory::{
    print_codebase_memory_code_search, print_codebase_memory_graph_search,
    print_codebase_memory_semantic_search,
};
use super::filters::GraphSearchFilters;
use super::graph::graph_match_lines;
use super::ripgrep::RipgrepScanStatus;
use super::source::{
    SourceMatch, SourceMatchEngine, concept_path_matches, definition_matches,
    is_implementation_source_match, is_implementation_source_path, path_matches, text_matches,
};
use super::term_coverage::{TermCoverageSearch, term_coverage_search};
use crate::source::graph::{DETAILED_ANALYSIS_FILE_LIMIT, working_tree_graph};
use crate::source::scanner::discover_files;

#[derive(Debug)]
pub enum SearchLane {
    Source,
    Graph,
    Semantic,
}

#[derive(Debug)]
pub struct SearchRequest {
    pub lane: SearchLane,
    pub limit: i64,
    pub include_tests: bool,
    /// Read only by the graph lane.
    pub graph_filters: GraphSearchFilters,
}

struct SourcePreflight {
    coverage: TermCoverageSearch,
    literal_absent: bool,
}

struct WorkingTreeSearch {
    term_coverage: Option<TermCoverageSearch>,
    matches: Vec<SourceMatch>,
    prefer_term_coverage: bool,
    large_repo: bool,
}

const EXACT_SOURCE_MATCH_LIMIT: i64 = 3;
const CONCEPT_PATH_MATCH_LIMIT: i64 = 3;

/// Within the requested lane, steps run in order and the first with an answer prints it and returns.
/// - `Semantic`: an exact working-tree definition, then backend semantic ranking, then the working-tree search labeled as a fallback.
/// - `Graph`: the backend graph, then the working-tree relationship graph.
/// - `Source`: direct paths, exact definitions, a decisive term-coverage answer, up to three exact implementation-text matches for multi-term queries, backend code search, then the working-tree search reusing the term-coverage scan.
pub fn print_search(root: &str, search_text: &str, request: &SearchRequest) -> anyhow::Result<()> {
    let limit = request.limit;
    let include_tests = request.include_tests;
    match request.lane {
        SearchLane::Graph => {
            let filters = &request.graph_filters;
            let Some(fallback_reason) = print_codebase_memory_graph_search(
                root,
                search_text,
                limit,
                filters,
                include_tests,
            )?
            else {
                return Ok(());
            };
            let graph = working_tree_graph(root)?;
            crate::outln!(
                "\nGraph fallback: {fallback_reason}; used working-tree relationship graph."
            );
            crate::outln!(
                "{}",
                graph_match_lines(&graph, search_text, limit, filters, include_tests).join("\n")
            );
            Ok(())
        }
        SearchLane::Semantic => {
            let definitions = definition_matches(root, search_text, include_tests, limit)?;
            if !definitions.is_empty() {
                print_source_matches(
                    &definitions,
                    "Exact working-tree definition found; skipped backend semantic search.",
                );
                return Ok(());
            }
            let Some(fallback_reason) =
                print_codebase_memory_semantic_search(root, search_text, limit, include_tests)?
            else {
                return Ok(());
            };
            print_working_tree_search(working_tree_search(
                root,
                search_text,
                limit,
                include_tests,
                None,
            )?);
            crate::outln!("\nSemantic graph matches:");
            crate::outln!("  {fallback_reason}; used working-tree search fallback.");
            Ok(())
        }
        SearchLane::Source => {
            let paths = path_matches(root, search_text, limit)?;
            if !paths.is_empty() {
                print_source_matches(&paths, "");
                return Ok(());
            }
            let definitions = definition_matches(root, search_text, include_tests, limit)?;
            if !definitions.is_empty() {
                print_source_matches(&definitions, "");
                return Ok(());
            }
            let preflight = term_coverage_search(root, search_text, include_tests, limit);
            if preflight.full_coverage {
                print_term_coverage(&preflight, "");
                return Ok(());
            }
            let mut literal_absent = false;
            if preflight.query_terms.len() >= 2 && !preflight.has_path_supplemented_coverage {
                let rows = text_matches(
                    root,
                    search_text,
                    include_tests,
                    limit.min(EXACT_SOURCE_MATCH_LIMIT),
                );
                literal_absent = rows.is_none();
                let exact_text: Vec<_> = rows
                    .into_iter()
                    .flatten()
                    .filter(is_implementation_source_match)
                    .collect();
                if !exact_text.is_empty() {
                    print_source_matches(&exact_text, "");
                    return Ok(());
                }
            }
            if print_codebase_memory_code_search(root, search_text, limit, include_tests)? {
                return Ok(());
            }
            print_working_tree_search(working_tree_search(
                root,
                search_text,
                limit,
                include_tests,
                Some(SourcePreflight {
                    coverage: preflight,
                    literal_absent,
                }),
            )?);
            Ok(())
        }
    }
}

/// Reuses term coverage and a confirmed literal miss from the source lane. A failed or partial literal scan can still yield more rows on retry.
fn working_tree_search(
    root: &str,
    search_text: &str,
    limit: i64,
    include_tests: bool,
    preflight: Option<SourcePreflight>,
) -> anyhow::Result<WorkingTreeSearch> {
    let file_paths = discover_files(root)?;
    let large_repo = file_paths.len() > DETAILED_ANALYSIS_FILE_LIMIT;
    let concept_paths = concept_path_matches(
        root,
        search_text,
        &file_paths,
        include_tests,
        CONCEPT_PATH_MATCH_LIMIT.min(limit),
    );
    let exact_text = if preflight
        .as_ref()
        .is_some_and(|result| result.literal_absent)
    {
        Vec::new()
    } else {
        text_matches(
            root,
            search_text,
            include_tests,
            limit - concept_paths.len() as i64,
        )
        .unwrap_or_default()
    };
    let preflight = preflight.map(|result| result.coverage);
    let matches: Vec<SourceMatch> = concept_paths.into_iter().chain(exact_text).collect();
    let direct_useful = matches.iter().any(|source_match| {
        source_match.engine == SourceMatchEngine::Path
            || is_implementation_source_match(source_match)
    });
    let preserve_path_evidence = preflight
        .as_ref()
        .is_some_and(|preflight| preflight.has_path_supplemented_coverage);
    let term_coverage = if direct_useful && !preserve_path_evidence {
        None
    } else {
        Some(
            preflight
                .unwrap_or_else(|| term_coverage_search(root, search_text, include_tests, limit)),
        )
    };
    let coverage_useful = term_coverage.as_ref().is_some_and(|term_coverage| {
        term_coverage
            .candidates
            .iter()
            .any(|candidate| is_implementation_source_path(&candidate.file_path))
    });
    let prefer_term_coverage = coverage_useful || matches.is_empty();
    Ok(WorkingTreeSearch {
        term_coverage,
        matches,
        prefer_term_coverage,
        large_repo,
    })
}

fn print_working_tree_search(result: WorkingTreeSearch) {
    let mut notes = vec![];
    let shown_coverage = result.term_coverage.as_ref().filter(|term_coverage| {
        result.prefer_term_coverage && !term_coverage.candidates.is_empty()
    });
    if result.large_repo {
        notes.push(if shown_coverage.is_some() {
            "Fallback: large repo; structural partial search skipped."
        } else {
            "Fallback: large repo; structural search skipped."
        });
    }
    match result
        .term_coverage
        .as_ref()
        .map(|term_coverage| term_coverage.scan_status)
    {
        Some(RipgrepScanStatus::Truncated) => {
            notes.push("Collection bound reached; ranking uses the available prefix.");
        }
        Some(RipgrepScanStatus::Failed) => {
            notes.push("Collection failed; ranking uses the available evidence.");
        }
        _ => {}
    }
    let note = notes.join(" ");
    if let Some(term_coverage) = shown_coverage {
        print_term_coverage(term_coverage, &note);
        return;
    }
    print_source_matches(&result.matches, &note);
}

fn print_source_matches(matches: &[SourceMatch], note: &str) {
    crate::outln!("\nSource matches:");
    if !note.is_empty() {
        crate::outln!("  {note}");
    }
    if matches.is_empty() {
        crate::outln!("  none");
    }
    for item in matches {
        if item.engine == SourceMatchEngine::Path {
            crate::outln!("  - {} [file]", item.file_path);
            continue;
        }
        crate::outln!(
            "  - {} {}:{}:{} [{}]",
            item.engine.as_str(),
            item.file_path,
            item.line,
            item.column,
            item.engine.kind()
        );
        crate::outln!("      {}", item.text);
    }
}

fn print_term_coverage(result: &TermCoverageSearch, note: &str) {
    crate::outln!(
        "{}",
        if result.full_coverage {
            "\nWorking-tree source candidates:"
        } else {
            "\nNo whole-query source match; partial candidates:"
        }
    );
    if !note.is_empty() {
        crate::outln!("  {note}");
    }
    for candidate in &result.candidates {
        crate::outln!(
            "  - {} [terms {}/{}: {}]",
            candidate.file_path,
            candidate.matched_terms.len(),
            result.query_terms.len(),
            candidate.matched_terms.join(", ")
        );
        for anchor in &candidate.anchors {
            crate::outln!("      {}:{} {}", anchor.line, anchor.column, anchor.text);
        }
    }
    if result.total_candidates > result.candidates.len() {
        crate::outln!(
            "  ... {} more candidates",
            result.total_candidates - result.candidates.len()
        );
    }
}
