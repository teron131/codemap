//! Answers multi-term queries from the working tree, ranking files by term coverage and where the terms meet.

use std::cmp::Ordering;
use std::path::Path;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

use super::ripgrep::{
    RipgrepFileCollection, RipgrepScanStatus, compact_source_match_text, ripgrep_files_with_matches,
};
use super::source::{is_implementation_source_path, search_terms, source_path_rank};
use crate::path_utils::resolve;
use crate::regex_utils::JsRegex;
use crate::text_utils::{compare_text, read_text_lossy, split_lines, utf16_len};

static PLURAL_ES_ENDING: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"[cs]hes$|xes$|zes$|ses$", ""));

#[derive(Debug, Clone)]
struct Candidate {
    file_path: String,
    matched_terms: Vec<String>,
    source_matched_terms: Vec<String>,
    path_rank: i64,
}

#[derive(Debug)]
pub struct Anchor {
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// Read evidence for one candidate; `span` counts lines in its narrowest cohesive window and is `usize::MAX` without one.
struct InspectedCandidate {
    candidate: Candidate,
    anchors: Vec<Anchor>,
    span: usize,
}

struct CandidateSelection {
    candidates: Vec<InspectedCandidate>,
    bounded: bool,
}

#[derive(Debug, Clone, Copy)]
struct LineWindow {
    end_index: usize,
    start_index: usize,
}

#[derive(Debug)]
pub struct ShownCandidate {
    pub anchors: Vec<Anchor>,
    pub file_path: String,
    pub matched_terms: Vec<String>,
}

/// `full_coverage` marks the decisive answer described on `term_coverage_search`, and `has_path_supplemented_coverage` means some file covers every term only because its path supplies a term its content lacks.
///
/// A `Truncated` scan status covers both a cut ripgrep collection and a partial ranking cut by its file bound.
#[derive(Debug)]
pub struct TermCoverageSearch {
    pub candidates: Vec<ShownCandidate>,
    pub full_coverage: bool,
    pub has_path_supplemented_coverage: bool,
    pub query_terms: Vec<String>,
    pub scan_status: RipgrepScanStatus,
    pub total_candidates: usize,
}

#[derive(Debug, Clone)]
struct QueryTerm {
    label: String,
    variants: Vec<String>,
}

struct TermCollection {
    term: QueryTerm,
    file_paths: Vec<String>,
    scan_status: RipgrepScanStatus,
}

const TERM_LIMIT: usize = 8;
const ANCHORS_PER_CANDIDATE: usize = 2;
const COHESION_LINE_LIMIT: usize = 50;
const RANKED_FILE_LIMIT: usize = 1_000;
const FAST_PATH_CANDIDATE_LIMIT: usize = 3;
const MULTI_TERM_CANDIDATE_LIMIT: usize = 8;
const SINGLE_TERM_CANDIDATE_LIMIT: usize = 2;

/// Decides between a decisive working-tree answer and ranked partial candidates.
/// 1. Collect the files containing each of the first eight terms, from implementation source unless none matches there.
/// 2. Rank files by term coverage, counting terms their path supplies, then path usefulness, then content coverage.
/// 3. Decisive answer: when a completed scan finds every term of a multi-term query of at most eight terms in some files' content, take the one such file whose path also names every term, else all such files when there are at most three and no file relies on its path for a term; each must hold its terms within a 50-line cohesive window.
/// 4. Otherwise rank the strongest coverage tier by cohesion through `rank_partial_candidates`.
pub fn term_coverage_search(
    root: &str,
    search_text: &str,
    include_tests: bool,
    limit: i64,
) -> TermCoverageSearch {
    let query_terms = parse_query_terms(search_text);
    let scanned_terms = &query_terms[..query_terms.len().min(TERM_LIMIT)];
    let query_labels: Vec<String> = query_terms.iter().map(|term| term.label.clone()).collect();
    if scanned_terms.is_empty() || limit <= 0 {
        return TermCoverageSearch {
            candidates: vec![],
            full_coverage: false,
            has_path_supplemented_coverage: false,
            query_terms: query_labels,
            scan_status: RipgrepScanStatus::Complete,
            total_candidates: 0,
        };
    }
    let limit = limit as usize;
    let implementation_collections = collect_term_files(root, scanned_terms, include_tests, true);
    let has_implementation_candidate = implementation_collections
        .iter()
        .any(|collection| !collection.file_paths.is_empty());
    let collections = if has_implementation_candidate {
        implementation_collections
    } else {
        collect_term_files(root, scanned_terms, include_tests, false)
    };
    let scan_status = if collections
        .iter()
        .any(|collection| collection.scan_status == RipgrepScanStatus::Failed)
    {
        RipgrepScanStatus::Failed
    } else if collections
        .iter()
        .any(|collection| collection.scan_status == RipgrepScanStatus::Truncated)
    {
        RipgrepScanStatus::Truncated
    } else {
        RipgrepScanStatus::Complete
    };
    let all_candidates = coverage_candidates(scanned_terms, &collections, search_text);
    let strongest_coverage = all_candidates
        .first()
        .map_or(0, |candidate| candidate.matched_terms.len());
    let strongest_candidates: Vec<Candidate> = all_candidates
        .iter()
        .filter(|candidate| candidate.matched_terms.len() == strongest_coverage)
        .cloned()
        .collect();
    let complete_source_candidates: Vec<Candidate> = all_candidates
        .iter()
        .filter(|candidate| candidate.source_matched_terms.len() == scanned_terms.len())
        .cloned()
        .collect();
    let has_path_supplemented_coverage = all_candidates.iter().any(|candidate| {
        candidate.matched_terms.len() == scanned_terms.len()
            && candidate.source_matched_terms.len() < scanned_terms.len()
    });
    let has_complete_source_coverage = query_terms.len() >= 2
        && query_terms.len() == scanned_terms.len()
        && scan_status == RipgrepScanStatus::Complete
        && !complete_source_candidates.is_empty();
    let path_aligned_source_candidates: Vec<Candidate> = if has_complete_source_coverage {
        complete_source_candidates
            .iter()
            .filter(|candidate| {
                scanned_terms
                    .iter()
                    .all(|term| term_matches_path(&candidate.file_path, term))
            })
            .cloned()
            .collect()
    } else {
        vec![]
    };
    let fast_path_candidates: Vec<Candidate> = if path_aligned_source_candidates.len() == 1 {
        path_aligned_source_candidates
    } else if has_complete_source_coverage
        && !has_path_supplemented_coverage
        && complete_source_candidates.len() <= FAST_PATH_CANDIDATE_LIMIT
    {
        complete_source_candidates.clone()
    } else {
        vec![]
    };
    let candidate_limit = if scanned_terms.len() == 1 {
        limit.min(SINGLE_TERM_CANDIDATE_LIMIT)
    } else {
        limit.min(MULTI_TERM_CANDIDATE_LIMIT)
    };
    let mut cohesive_candidates: Vec<InspectedCandidate> =
        read_candidates(root, &fast_path_candidates, scanned_terms)
            .into_iter()
            .filter(|inspected| inspected.span <= COHESION_LINE_LIMIT)
            .collect();
    cohesive_candidates.sort_by(compare_inspected_candidates);
    let full_coverage = !cohesive_candidates.is_empty();
    let selection = if full_coverage {
        cohesive_candidates.truncate(limit.min(FAST_PATH_CANDIDATE_LIMIT));
        CandidateSelection {
            candidates: cohesive_candidates,
            bounded: false,
        }
    } else {
        rank_partial_candidates(root, &strongest_candidates, scanned_terms, candidate_limit)
    };
    TermCoverageSearch {
        candidates: selection
            .candidates
            .into_iter()
            .map(
                |InspectedCandidate {
                     anchors, candidate, ..
                 }| ShownCandidate {
                    anchors,
                    file_path: candidate.file_path,
                    matched_terms: candidate.matched_terms,
                },
            )
            .collect(),
        full_coverage,
        has_path_supplemented_coverage,
        query_terms: query_labels,
        scan_status: if selection.bounded && scan_status == RipgrepScanStatus::Complete {
            RipgrepScanStatus::Truncated
        } else {
            scan_status
        },
        total_candidates: if full_coverage {
            complete_source_candidates.len()
        } else {
            strongest_candidates.len()
        },
    }
}

/// Orders the strongest partial tier by local term co-occurrence without reading the whole tier.
///
/// Coverage, path rank, and source-term count lead, so only the leading candidate groups that can reach the display need their files read, at most 1,000; within a group, the narrower cohesive window wins before the path tiebreak. Groups whose content holds fewer than two query terms have no window and are read only for display anchors. A group cut by the file bound marks the ranking as a prefix.
fn rank_partial_candidates(
    root: &str,
    candidates: &[Candidate],
    terms: &[QueryTerm],
    limit: usize,
) -> CandidateSelection {
    let mut inspected: Vec<InspectedCandidate> = Vec::new();
    let mut bounded = false;
    let mut group_start = 0;
    while group_start < candidates.len() && inspected.len() < limit && !bounded {
        let first = &candidates[group_start];
        let mut group_end = group_start + 1;
        while group_end < candidates.len()
            && compare_coverage(first, &candidates[group_end]) == Ordering::Equal
        {
            group_end += 1;
        }
        let group = &candidates[group_start..group_end];
        let rankable = first.source_matched_terms.len() >= 2;
        let read_limit = (if rankable { RANKED_FILE_LIMIT } else { limit }) - inspected.len();
        bounded = rankable && group.len() > read_limit;
        inspected.extend(read_candidates(
            root,
            &group[..group.len().min(read_limit)],
            terms,
        ));
        group_start = group_end;
    }
    inspected.sort_by(compare_inspected_candidates);
    inspected.truncate(limit);
    CandidateSelection {
        candidates: inspected,
        bounded,
    }
}

fn collect_term_files(
    root: &str,
    terms: &[QueryTerm],
    include_tests: bool,
    source_only: bool,
) -> Vec<TermCollection> {
    terms
        .iter()
        .map(|term| {
            let RipgrepFileCollection {
                file_paths,
                scan_status,
            } = ripgrep_files_with_matches(root, &term.variants, include_tests, source_only);
            TermCollection {
                term: term.clone(),
                file_paths: file_paths
                    .into_iter()
                    .filter(|file_path| !source_only || is_implementation_source_path(file_path))
                    .collect(),
                scan_status,
            }
        })
        .collect()
}

/// Composes and ranks file candidates from per-term path collections without reading their content.
fn coverage_candidates(
    terms: &[QueryTerm],
    collections: &[TermCollection],
    search_text: &str,
) -> Vec<Candidate> {
    let mut term_labels_by_file: IndexMap<&str, IndexSet<&str>> = IndexMap::new();
    for TermCollection {
        file_paths, term, ..
    } in collections
    {
        for file_path in file_paths {
            term_labels_by_file
                .entry(file_path.as_str())
                .or_default()
                .insert(term.label.as_str());
        }
    }
    let mut candidates: Vec<Candidate> = term_labels_by_file
        .into_iter()
        .map(|(file_path, matched_labels)| {
            let source_matched_terms = terms
                .iter()
                .filter(|term| matched_labels.contains(term.label.as_str()))
                .map(|term| term.label.clone())
                .collect();
            let matched_terms = terms
                .iter()
                .filter(|term| {
                    matched_labels.contains(term.label.as_str())
                        || term_matches_path(file_path, term)
                })
                .map(|term| term.label.clone())
                .collect();
            Candidate {
                file_path: file_path.to_string(),
                matched_terms,
                source_matched_terms,
                path_rank: source_path_rank(file_path, search_text),
            }
        })
        .collect();
    candidates.sort_by(|left, right| {
        compare_coverage(left, right).then_with(|| compare_text(&left.file_path, &right.file_path))
    });
    candidates
}

/// Reads each candidate once for its narrowest cohesive window and the display anchors inside it.
fn read_candidates(
    root: &str,
    candidates: &[Candidate],
    terms: &[QueryTerm],
) -> Vec<InspectedCandidate> {
    candidates
        .iter()
        .map(|candidate| {
            let Ok(source) =
                read_text_lossy(Path::new(&resolve(&[root, candidate.file_path.as_str()])))
            else {
                return InspectedCandidate {
                    candidate: candidate.clone(),
                    anchors: vec![],
                    span: usize::MAX,
                };
            };
            let lines = split_lines(&source);
            let matched_labels: IndexSet<&str> = candidate
                .source_matched_terms
                .iter()
                .map(String::as_str)
                .collect();
            let window = cohesion_window(&lines, terms, &matched_labels);
            InspectedCandidate {
                candidate: candidate.clone(),
                anchors: candidate_anchors(&lines, terms, &matched_labels, window),
                span: window.map_or(usize::MAX, |window| {
                    window.end_index - window.start_index + 1
                }),
            }
        })
        .collect()
}

/// Finds the narrowest source window holding every matched term where at least two terms share a line.
fn cohesion_window(
    lines: &[&str],
    terms: &[QueryTerm],
    matched_labels: &IndexSet<&str>,
) -> Option<LineWindow> {
    let matched_terms: Vec<&QueryTerm> = terms
        .iter()
        .filter(|term| matched_labels.contains(term.label.as_str()))
        .collect();
    if matched_terms.len() < 2 {
        return None;
    }
    let mut last_seen_lines: Vec<i64> = vec![-1; matched_terms.len()];
    let mut latest_dense_line: i64 = -1;
    let mut narrowest_window: Option<LineWindow> = None;
    for (line_index, line) in lines.iter().enumerate() {
        let lower_line = line.to_lowercase();
        let mut line_term_count = 0;
        for (term_index, term) in matched_terms.iter().enumerate() {
            if term
                .variants
                .iter()
                .any(|variant| lower_line.contains(variant.as_str()))
            {
                last_seen_lines[term_index] = line_index as i64;
                line_term_count += 1;
            }
        }
        if line_term_count >= 2 {
            latest_dense_line = line_index as i64;
        }
        // Repeated singleton mentions must not discard the dense line that makes this window cohesive.
        let start_index = last_seen_lines
            .iter()
            .copied()
            .chain([latest_dense_line])
            .min()
            .unwrap_or(-1);
        if start_index < 0 {
            continue;
        }
        let window = LineWindow {
            end_index: line_index,
            start_index: start_index as usize,
        };
        if narrowest_window.is_none_or(|narrowest| {
            window.end_index - window.start_index < narrowest.end_index - narrowest.start_index
        }) {
            narrowest_window = Some(window);
        }
    }
    narrowest_window
}

fn candidate_anchors(
    lines: &[&str],
    terms: &[QueryTerm],
    matched_labels: &IndexSet<&str>,
    window: Option<LineWindow>,
) -> Vec<Anchor> {
    let mut anchors: Vec<Anchor> = Vec::new();
    let mut seen_lines: IndexSet<usize> = IndexSet::new();
    for term in terms {
        if !matched_labels.contains(term.label.as_str()) {
            continue;
        }
        let Some(anchor) = first_anchor(lines, term, window) else {
            continue;
        };
        if seen_lines.contains(&anchor.line) {
            continue;
        }
        seen_lines.insert(anchor.line);
        anchors.push(anchor);
        if anchors.len() >= ANCHORS_PER_CANDIDATE {
            break;
        }
    }
    anchors.sort_by(|left, right| {
        left.line
            .cmp(&right.line)
            .then_with(|| left.column.cmp(&right.column))
            .then_with(|| compare_text(&left.text, &right.text))
    });
    anchors
}

fn first_anchor(lines: &[&str], term: &QueryTerm, window: Option<LineWindow>) -> Option<Anchor> {
    let start_index = window.map_or(0, |window| window.start_index);
    let end_index = window
        .map_or(lines.len() - 1, |window| window.end_index)
        .min(lines.len() - 1);
    for (index, line) in lines
        .iter()
        .enumerate()
        .take(end_index + 1)
        .skip(start_index)
    {
        let lower_line = line.to_lowercase();
        let column = term
            .variants
            .iter()
            .filter_map(|variant| lower_line.find(variant.as_str()))
            .map(|byte| utf16_len(&lower_line[..byte]))
            .min();
        let Some(column) = column else {
            continue;
        };
        return Some(Anchor {
            line: index + 1,
            column: column + 1,
            text: compact_source_match_text(line),
        });
    }
    None
}

fn term_matches_path(file_path: &str, term: &QueryTerm) -> bool {
    let lower_path = file_path.to_lowercase();
    term.variants
        .iter()
        .any(|variant| lower_path.contains(variant.as_str()))
}

/// Ranks broader term coverage before ordinary source usefulness and content-backed coverage.
fn compare_coverage(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .matched_terms
        .len()
        .cmp(&left.matched_terms.len())
        .then_with(|| left.path_rank.cmp(&right.path_rank))
        .then_with(|| {
            right
                .source_matched_terms
                .len()
                .cmp(&left.source_matched_terms.len())
        })
}

fn compare_inspected_candidates(left: &InspectedCandidate, right: &InspectedCandidate) -> Ordering {
    compare_coverage(&left.candidate, &right.candidate)
        .then_with(|| left.span.cmp(&right.span))
        .then_with(|| compare_text(&left.candidate.file_path, &right.candidate.file_path))
}

fn parse_query_terms(search_text: &str) -> Vec<QueryTerm> {
    let mut terms: IndexMap<String, QueryTerm> = IndexMap::new();
    for term in search_terms(search_text) {
        let variants = term_variants(&term);
        let label = variants[0].clone();
        terms
            .entry(label.clone())
            .or_insert(QueryTerm { label, variants });
    }
    terms.into_values().collect()
}

/// Crude plural stripping for substring search: `entries` → `entry`, `classes` → `class`, `files` → `file`. The first variant labels the term.
fn term_variants(term: &str) -> Vec<String> {
    // Search terms are ASCII, so byte slicing cuts whole characters.
    let length = utf16_len(term);
    if term.ends_with("ies") && length > 4 {
        return vec![format!("{}y", &term[..term.len() - 3]), term.to_string()];
    }
    if PLURAL_ES_ENDING.test(term) && length > 4 {
        return vec![term[..term.len() - 2].to_string(), term.to_string()];
    }
    if term.ends_with('s')
        && !term.ends_with("ss")
        && !term.ends_with("is")
        && !term.ends_with("us")
        && length > 4
    {
        return vec![term[..term.len() - 1].to_string(), term.to_string()];
    }
    vec![term.to_string()]
}
