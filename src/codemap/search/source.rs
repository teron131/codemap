//! Owns the working-tree path, definition, and exact-text search lanes and the path-affinity ranking they share.

use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use serde_json::json;

use super::ripgrep::{
    compact_source_match_text, ripgrep_definition_matches, ripgrep_matches, ripgrep_owner_files,
};
use super::structural::{LimitedRule, SyntaxMatch, SyntaxRuleConfig, SyntaxSearch};
use crate::number_utils::slice_index;
use crate::path_utils::{extname, join};
use crate::regex_utils::JsRegex;
use crate::source::extraction::{
    CONFIG_BASENAMES, FileCategory, LANGUAGE_BY_SUFFIX, category_for_path,
};
use crate::source::scanner::{
    QualifiedName, SourceLanguage, UNPARSED_SOURCE_SUFFIXES, discover_files, is_generated_path,
    is_member_of, is_test_path, qualified_name, relative_path, scan_files,
};
use crate::text_utils::{compare_text, escape_regex, js_trim, unique_strings, utf16_len};

static IDENTIFIER: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*$", ""));
static PATH_SEPARATOR: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[/\\]", ""));
static DEPRECATED_WORD: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\bdeprecated\b", "i"));
static SEARCH_TERM: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[A-Za-z0-9_$]+", "g"));
const SOURCE_CANDIDATE_LIMIT: usize = 1_000;
/// The suffixes of every programming language discovery lists, parsed or not.
pub static IMPLEMENTATION_SOURCE_SUFFIXES: LazyLock<IndexSet<&'static str>> = LazyLock::new(|| {
    SourceLanguage::ALL
        .iter()
        .flat_map(|language| language.suffixes())
        .chain(UNPARSED_SOURCE_SUFFIXES.iter())
        .copied()
        .collect()
});

// `const`, `let`, and `var` bindings have no kind here: their name sits under a `variable_declarator`, out of reach of the direct-child name test in `symbol_match_config`, so the line-pattern lane reports them.
const SCRIPT_SYMBOL_KINDS: [&str; 3] = [
    "function_declaration",
    "method_definition",
    "class_declaration",
];
// Class fields are `public_field_definition` in the TypeScript grammars and `field_definition` in the JavaScript ones, and ast-grep refuses a rule naming a kind its grammar lacks.
const TYPESCRIPT_SYMBOL_KINDS: [&str; 4] = [
    SCRIPT_SYMBOL_KINDS[0],
    SCRIPT_SYMBOL_KINDS[1],
    SCRIPT_SYMBOL_KINDS[2],
    "public_field_definition",
];
const JAVASCRIPT_SYMBOL_KINDS: [&str; 4] = [
    SCRIPT_SYMBOL_KINDS[0],
    SCRIPT_SYMBOL_KINDS[1],
    SCRIPT_SYMBOL_KINDS[2],
    "field_definition",
];
const SYMBOL_KINDS_BY_LANGUAGE: [(&str, &[&str]); 5] = [
    ("typescript", &TYPESCRIPT_SYMBOL_KINDS),
    ("tsx", &TYPESCRIPT_SYMBOL_KINDS),
    ("javascript", &JAVASCRIPT_SYMBOL_KINDS),
    ("jsx", &JAVASCRIPT_SYMBOL_KINDS),
    (
        "python",
        &["function_definition", "class_definition", "assignment"],
    ),
];
const PROPERTY_NAMED_KINDS: [&str; 3] = [
    "method_definition",
    "public_field_definition",
    "field_definition",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceMatchEngine {
    AstGrep,
    Path,
    Regex,
    Rg,
}

impl SourceMatchEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceMatchEngine::AstGrep => "ast-grep",
            SourceMatchEngine::Path => "path",
            SourceMatchEngine::Regex => "regex",
            SourceMatchEngine::Rg => "rg",
        }
    }

    pub fn is_definition(self) -> bool {
        matches!(self, SourceMatchEngine::AstGrep | SourceMatchEngine::Regex)
    }

    /// What a row from this engine found: a definition, a file, or a line of text.
    pub fn kind(self) -> &'static str {
        if self.is_definition() {
            "symbol"
        } else if matches!(self, SourceMatchEngine::Path) {
            "file"
        } else {
            "text"
        }
    }
}

#[derive(Debug)]
pub struct SourceMatch {
    pub engine: SourceMatchEngine,
    pub file_path: String,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

pub fn is_implementation_source_match(source_match: &SourceMatch) -> bool {
    is_implementation_source_path(&source_match.file_path)
}

/// Test files qualify; only suffixes outside the programming languages discovery lists, and generated paths, are excluded.
pub fn is_implementation_source_path(file_path: &str) -> bool {
    IMPLEMENTATION_SOURCE_SUFFIXES.contains(extname(&file_path.to_lowercase()).as_str())
        && !is_generated_path(file_path)
}

const SEARCH_STOP_WORDS: [&str; 16] = [
    "about", "and", "are", "can", "for", "from", "how", "into", "the", "this", "that", "what",
    "when", "where", "which", "with",
];

/// A qualified name such as `Model.save` answers with the definitions of `save` that belong to `Model`, and reads as a phrase only when none does.
///
/// A multi-word phrase is searched as identifier forms of its terms and keeps only definitions that look callable; candidates are over-fetched so that filter runs before `limit`.
pub fn definition_matches(
    root: &str,
    search_text: &str,
    include_tests: bool,
    limit: i64,
) -> anyhow::Result<Vec<SourceMatch>> {
    if let Some(qualified) = qualified_name(search_text) {
        let members = member_definitions(root, &qualified, include_tests)?;
        if !members.is_empty() {
            let mut ranked = rank_source_matches(members, search_text);
            ranked.truncate(slice_index(ranked.len(), limit));
            return Ok(ranked);
        }
    }
    let symbols = definition_symbols(search_text);
    if symbols.is_empty() {
        return Ok(vec![]);
    }
    let phrase_intent = !IDENTIFIER.test(search_text);
    let candidate_limit = if include_tests && !phrase_intent {
        limit
    } else {
        limit.max(SOURCE_CANDIDATE_LIMIT as i64)
    };
    let matches = symbol_definitions(
        root,
        &symbols,
        &[".".to_string()],
        include_tests,
        phrase_intent,
        usize::try_from(candidate_limit).unwrap_or(0),
    )?;
    let mut ranked = rank_source_matches(matches, search_text);
    ranked.truncate(slice_index(ranked.len(), limit));
    Ok(ranked)
}

fn symbol_definitions(
    root: &str,
    symbols: &[String],
    paths: &[String],
    include_tests: bool,
    callable_only: bool,
    candidate_limit: usize,
) -> anyhow::Result<Vec<SourceMatch>> {
    let mut matches = Vec::new();
    let mut seen: HashSet<(String, usize, usize)> = HashSet::new();
    let mut symbol_groups = ast_grep_symbol_matches(root, symbols, candidate_limit, paths)?;
    for (index, symbol) in symbols.iter().enumerate() {
        let syntax_matches = std::mem::take(&mut symbol_groups[index]);
        let syntax_lines: HashSet<(String, usize)> = syntax_matches
            .iter()
            .map(|found| (found.file_path.clone(), found.line))
            .collect();
        let line_matches = ripgrep_definition_matches(root, symbol, candidate_limit, paths)
            .into_iter()
            .filter(|found| !syntax_lines.contains(&(found.file_path.clone(), found.line)));
        for found in syntax_matches.into_iter().chain(line_matches) {
            if matches.len() >= candidate_limit {
                break;
            }
            let location = (found.file_path.clone(), found.line, found.column);
            if (!include_tests && is_test_path(&found.file_path))
                || (callable_only && !is_callable_definition(&found, symbol))
                || seen.contains(&location)
            {
                continue;
            }
            seen.insert(location);
            matches.push(found);
        }
    }
    Ok(matches)
}

/// Looks only inside the files that declare a class named `owner` or are named for it, at most 1,000 of them, so a common member name costs no whole-tree scan and cannot exhaust the candidate bound elsewhere.
///
/// Both names match case-sensitively, unlike a bare symbol, because `transaction.atomic` and `transaction.Atomic` are different definitions.
fn member_definitions(
    root: &str,
    QualifiedName { owner, member }: &QualifiedName,
    include_tests: bool,
) -> anyhow::Result<Vec<SourceMatch>> {
    let mut owner_files: Vec<String> = ripgrep_owner_files(root, owner)
        .into_iter()
        .filter(|file_path| include_tests || !is_test_path(file_path))
        .collect();
    owner_files.sort_by(|left, right| compare_text(left, right));
    owner_files.truncate(SOURCE_CANDIDATE_LIMIT);
    if owner_files.is_empty() {
        return Ok(vec![]);
    }
    // The member as a whole identifier: for `save`, `def save(` matches while `def save_base(` and `def Save(` do not.
    let exact_member = JsRegex::new(&format!(r"(?<![\w$]){}(?![\w$])", escape_regex(member)), "");
    let candidates: Vec<SourceMatch> = symbol_definitions(
        root,
        std::slice::from_ref(member),
        &owner_files,
        include_tests,
        false,
        SOURCE_CANDIDATE_LIMIT,
    )?
    .into_iter()
    .filter(|found| exact_member.test(&found.text))
    .collect();
    let candidate_files = unique_strings(
        &candidates
            .iter()
            .map(|found| found.file_path.clone())
            .collect::<Vec<_>>(),
    );
    let scanned = scan_files(
        &candidate_files
            .iter()
            .map(|file_path| join(&[root, file_path]))
            .collect::<Vec<_>>(),
        root,
    )?;
    let metrics_by_path: IndexMap<&str, _> = candidate_files
        .iter()
        .map(String::as_str)
        .zip(scanned)
        .collect();
    Ok(candidates
        .into_iter()
        .filter(|found| {
            is_member_of(
                &metrics_by_path[found.file_path.as_str()],
                owner,
                found.line,
            )
        })
        .collect())
}

// A declaration counts as callable when it is a function, class, or method, or a `const`, `let`, or `var` initialized with a function: `const run = async (` and `const run = (a) => a` pass, `const run = 1` and `const run = (a + b) * 2` do not.
fn is_callable_definition(source_match: &SourceMatch, symbol: &str) -> bool {
    let escaped = escape_regex(symbol);
    let modifiers = r"(?:(?:export|default|abstract|async|declare|public|protected|private|static|override|readonly)\s+)*";
    let declaration = format!(r"(?:(?:function|class|def)\s+)?{escaped}(?:\b|\s*\()");
    let function_value =
        r"(?:async\s+)?(?:function\b|[A-Za-z_$][\w$]*\s*=>|(?:<[^=]*>\s*)?\((?:.*=>|[^)]*$))";
    let binding = format!(r"(?:const|let|var)\s+{escaped}\s*(?::[^=]+)?=\s*{function_value}");
    JsRegex::new(&format!("^{modifiers}(?:{declaration}|{binding})"), "").test(&source_match.text)
}

/// Literal, case-insensitive text search ranked by path affinity. `None` means ripgrep confirmed that the literal is absent.
///
/// Symbol definitions are not repeated here: every caller runs `definition_matches` first and reaches text search only after it found no definition.
pub fn text_matches(
    root: &str,
    search_text: &str,
    include_tests: bool,
    limit: i64,
) -> Option<Vec<SourceMatch>> {
    let candidate_limit = if include_tests {
        limit
    } else {
        limit.max(SOURCE_CANDIDATE_LIMIT as i64)
    };
    let mut matches = rank_source_matches(
        ripgrep_matches(
            root,
            search_text,
            include_tests,
            usize::try_from(candidate_limit).unwrap_or(0),
        )?,
        search_text,
    );
    matches.truncate(usize::try_from(limit).unwrap_or(0));
    Some(matches)
}

/// Only queries with a separator, a known suffix, or a config basename count as paths; matching is case-insensitive, with exact paths first, then trailing-segment and substring matches.
pub fn path_matches(root: &str, search_text: &str, limit: i64) -> anyhow::Result<Vec<SourceMatch>> {
    if !path_like_search_text(search_text) {
        return Ok(vec![]);
    }
    let replaced = search_text.replace('\\', "/");
    let query = replaced.strip_prefix("./").unwrap_or(&replaced);
    let query_lower = query.to_lowercase();
    let mut file_paths: Vec<String> = discover_files(root)?
        .iter()
        .map(|file_path| relative_path(file_path, root))
        .filter(|file_path| {
            let lower_path = file_path.to_lowercase();
            lower_path == query_lower
                || lower_path.ends_with(&format!("/{query_lower}"))
                || lower_path.contains(&query_lower)
        })
        .collect();
    file_paths.sort_by(|left, right| {
        path_exactness(left, &query_lower)
            .cmp(&path_exactness(right, &query_lower))
            .then_with(|| compare_text(left, right))
    });
    file_paths.truncate(slice_index(file_paths.len(), limit));
    Ok(file_paths.into_iter().map(path_source_match).collect())
}

/// Finds code paths containing every meaningful term in a multi-word concept query.
pub fn concept_path_matches(
    root: &str,
    search_text: &str,
    file_paths: &[String],
    include_tests: bool,
    limit: i64,
) -> Vec<SourceMatch> {
    let terms = search_terms(search_text);
    if terms.len() < 2 {
        return vec![];
    }
    let mut matched: Vec<String> = file_paths
        .iter()
        .map(|file_path| relative_path(file_path, root))
        .filter(|file_path| {
            let lower_path = file_path.to_lowercase();
            category_for_path(file_path) == FileCategory::Code
                && terms.iter().all(|term| lower_path.contains(term.as_str()))
                && !is_generated_path(file_path)
                && (include_tests || !is_test_path(file_path))
        })
        .collect();
    matched.sort_by(|left, right| {
        utf16_len(left)
            .cmp(&utf16_len(right))
            .then_with(|| compare_text(left, right))
    });
    matched.truncate(slice_index(matched.len(), limit));
    matched.into_iter().map(path_source_match).collect()
}

fn path_source_match(file_path: String) -> SourceMatch {
    SourceMatch {
        engine: SourceMatchEngine::Path,
        file_path: file_path.clone(),
        line: 1,
        column: 1,
        text: file_path,
    }
}

fn path_like_search_text(search_text: &str) -> bool {
    let query = js_trim(search_text);
    if PATH_SEPARATOR.test(query) || CONFIG_BASENAMES.contains(query) {
        return true;
    }
    LANGUAGE_BY_SUFFIX.contains_key(extname(query).to_lowercase().as_str())
}

fn path_exactness(file_path: &str, query_lower: &str) -> u8 {
    let lower = file_path.to_lowercase();
    if lower == query_lower {
        return 0;
    }
    if lower.ends_with(&format!("/{query_lower}")) {
        return 1;
    }
    2
}

fn rank_source_matches(mut matches: Vec<SourceMatch>, search_text: &str) -> Vec<SourceMatch> {
    matches.sort_by(|left, right| {
        source_match_rank(left, search_text)
            .cmp(&source_match_rank(right, search_text))
            .then_with(|| compare_text(&left.file_path, &right.file_path))
            .then_with(|| left.line.cmp(&right.line))
            .then_with(|| left.column.cmp(&right.column))
    });
    matches
}

/// Lower sorts first: starting from `source_path_rank`, definitions rise and lines mentioning `deprecated` sink.
fn source_match_rank(source_match: &SourceMatch, search_text: &str) -> i64 {
    let mut rank = source_path_rank(&source_match.file_path, search_text);
    if DEPRECATED_WORD.test(&source_match.text) {
        rank += 4;
    }
    if source_match.engine.is_definition() {
        rank -= 1;
    }
    rank
}

/// Lower sorts first: up to three query terms in the path offset penalties for paths outside `src/`, tests, config and docs, and generated files.
pub fn source_path_rank(file_path: &str, search_text: &str) -> i64 {
    let lower = file_path.to_lowercase();
    let mut rank = 0;
    if !lower.starts_with("src/") {
        rank += 4;
    }
    if is_test_path(file_path) {
        rank += 3;
    }
    if [".md", ".json", ".yaml", ".yml", ".toml"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        rank += 5;
    }
    if is_generated_path(file_path) {
        rank += 8;
    }
    let path_term_matches = search_terms(search_text)
        .iter()
        .filter(|term| lower.contains(term.as_str()))
        .count();
    rank -= path_term_matches.min(3) as i64 * 2;
    rank
}

/// Lowercase terms of at least three characters minus stop words: `how the CLI parses args` → `cli`, `parses`, `args`.
pub fn search_terms(search_text: &str) -> Vec<String> {
    SEARCH_TERM
        .match_all(search_text)
        .map(|found| found.as_str().to_lowercase())
        .filter(|term| utf16_len(term) >= 3 && !SEARCH_STOP_WORDS.contains(&term.as_str()))
        .collect()
}

/// Spells a phrase's terms as identifiers, as in `parse config` → `parseConfig`, `ParseConfig`, `parse_config`; a lone identifier passes through, and fewer than two terms yield none.
fn definition_symbols(search_text: &str) -> Vec<String> {
    if IDENTIFIER.test(search_text) {
        return vec![search_text.to_string()];
    }
    let mut terms = search_terms(search_text);
    terms.truncate(6);
    if terms.len() < 2 {
        return vec![];
    }
    // Terms are ASCII, so their first byte is their first character.
    let title_terms: Vec<String> = terms
        .iter()
        .map(|term| format!("{}{}", term[..1].to_uppercase(), &term[1..]))
        .collect();
    vec![
        format!("{}{}", terms[0], title_terms[1..].join("")),
        title_terms.join(""),
        terms.join("_"),
    ]
}

/// Parses each file once for all variants, while each variant keeps its own candidate bound.
fn ast_grep_symbol_matches(
    root: &str,
    symbols: &[String],
    limit: usize,
    paths: &[String],
) -> anyhow::Result<Vec<Vec<SourceMatch>>> {
    let mut groups: Vec<Vec<SourceMatch>> = symbols.iter().map(|_| Vec::new()).collect();
    let prefilter: Vec<&str> = symbols.iter().map(String::as_str).collect();
    let searches = SyntaxSearch::by_language(root, paths, None)?;
    for (language, kinds) in SYMBOL_KINDS_BY_LANGUAGE {
        let Some((_, search)) = searches.iter().find(|(name, _)| name == language) else {
            continue;
        };
        let rules: Vec<LimitedRule> = symbols
            .iter()
            .enumerate()
            .map(|(index, symbol)| LimitedRule {
                config: symbol_match_config(symbol, kinds),
                limit: Some(limit.saturating_sub(groups[index].len())),
            })
            .collect();
        let matches = search.match_rules(language, &rules, &prefilter)?;
        for (index, rows) in matches.iter().enumerate() {
            groups[index].extend(rows.iter().map(ast_grep_match));
        }
        if groups.iter().all(|group| group.len() >= limit) {
            break;
        }
    }
    Ok(groups)
}

fn symbol_match_config(symbol: &str, kinds: &[&str]) -> SyntaxRuleConfig {
    let escaped = escape_regex(symbol);
    let any: Vec<_> = kinds
        .iter()
        .map(|kind| {
            json!({
                "kind": kind,
                "has": {
                    "kind": if PROPERTY_NAMED_KINDS.contains(kind) { "property_identifier" } else { "identifier" },
                    "regex": format!("^{escaped}$"),
                },
            })
        })
        .collect();
    SyntaxRuleConfig::new(json!({ "any": any }))
}

fn ast_grep_match(syntax_match: &SyntaxMatch) -> SourceMatch {
    SourceMatch {
        engine: SourceMatchEngine::AstGrep,
        file_path: syntax_match.file_path.clone(),
        line: syntax_match.line,
        column: syntax_match.column,
        text: compact_source_match_text(if syntax_match.lines.is_empty() {
            &syntax_match.text
        } else {
            &syntax_match.lines
        }),
    }
}
