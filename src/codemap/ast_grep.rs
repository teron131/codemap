//! Runs ast-grep in-process through its rule, pattern, and grammar crates, which carry every grammar the ast-grep CLI ships; matches and error text read as the CLI's do.
//!
//! Codemap owns file discovery and ignore rules. Matches arrive in source preorder, and `SyntaxRules::linked_matches` also links each one to the matches nested inside it for callers that traverse the syntax hierarchy.

use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error as StdError;
use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;

use anyhow::Result;
use ast_grep_config::{CombinedScan, GlobalRules, RuleConfig, from_yaml_string};
use ast_grep_core::matcher::{Pattern, PatternBuilder, PatternError};
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc, TSLanguage, TSRange};
use ast_grep_core::{AstGrep, Doc, Language, Node, NodeMatch};
use ast_grep_language::SupportLang;
use indexmap::IndexMap;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rayon::{ThreadPool, ThreadPoolBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::text_utils::js_trim;

use tree::LinkedDoc;

mod tree;

const LANGUAGE_ALIASES: &[(&str, &str)] = &[
    ("javascript", "javascript"),
    ("js", "javascript"),
    ("jsx", "jsx"),
    ("py", "python"),
    ("python", "python"),
    ("ts", "typescript"),
    ("tsx", "tsx"),
    ("typescript", "typescript"),
];

#[derive(Debug, Clone)]
pub struct AstGrepRule {
    pub id: String,
    pub language: String,
    pub rule: Value,
    pub constraints: Option<Value>,
    pub utils: Option<Value>,
    pub transform: Option<Value>,
}

impl AstGrepRule {
    /// A rule without constraints, utils, or transforms.
    pub fn new(id: String, language: &str, rule: Value) -> Self {
        Self {
            id,
            language: language.to_string(),
            rule,
            constraints: None,
            utils: None,
            transform: None,
        }
    }
}

/// `base` with `extra`'s keys laid over it: a key both hold keeps its place in `base` and takes `extra`'s value, and a `base` that is not an object contributes no keys.
pub fn spread(base: &Value, extra: Value) -> Value {
    let mut merged = base.as_object().cloned().unwrap_or_default();
    if let Value::Object(extra) = extra {
        merged.extend(extra);
    }
    Value::Object(merged)
}

/// One `{ "kind": name }` rule per name, as the alternatives of an `any` rule.
pub fn kinds(names: &[&str]) -> Vec<Value> {
    names.iter().map(|kind| json!({ "kind": kind })).collect()
}

/// Offsets are UTF-8 byte offsets into the file; lines are zero-based and columns are zero-based characters.
///
/// `rule` is the producing rule's id, or the pattern for `find_pattern`; `name` is the text the rule captured as `$NAME`, empty when it captured none.
///
/// `children` are the indices, in the same file's match list, of the matches nested directly inside this one, whichever rule produced them; `parent` is the index of the nearest enclosing match.
#[derive(Debug, Clone)]
pub struct AstGrepMatch {
    pub rule: String,
    pub name: String,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

/// Files are scanned one per worker. Workers get the main thread's 8 MiB stack instead of the 2 MiB default, so a file scans on a worker exactly when it would on the main thread.
static SCAN_POOL: LazyLock<ThreadPool> = LazyLock::new(|| {
    ThreadPoolBuilder::new()
        .stack_size(8 * 1024 * 1024)
        .build()
        .expect("start the scan threads")
});

pub fn normalize_language(lang: &str) -> String {
    let lower = lang.to_lowercase();
    LANGUAGE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map_or_else(|| lang.to_string(), |(_, language)| language.to_string())
}

/// ast-grep refused a rule or pattern, such as one naming a language it lacks or a node kind that language's grammar does not have; the message is the text the ast-grep CLI prints for it, trimmed.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct AstGrepRuleError(pub String);

/// Compiled ast-grep rules shared by all files in a scan. Results retain declaration order when several rules match the same range.
pub struct SyntaxRules {
    configs: Vec<RuleConfig<SgLang>>,
    order: HashMap<String, usize>,
}

impl SyntaxRules {
    pub fn compile(rules: &[AstGrepRule]) -> Result<Self, AstGrepRuleError> {
        let configs = from_yaml_string::<SgLang>(&inline_rules(rules), &GlobalRules::default())
            .map_err(|error| {
                rule_error(
                    "Cannot parse rule INLINE_RULES",
                    "The file is not a valid ast-grep rule. Please refer to doc and fix the error.",
                    "/guide/rule-config.html",
                    &error,
                )
            })?;
        let order = rules
            .iter()
            .enumerate()
            .map(|(index, rule)| (rule.id.clone(), index))
            .collect();
        Ok(Self { configs, order })
    }

    /// Opens only files whose grammar can match a rule or host an embedded language. The reducer receives the text used for those match offsets, and matches that are sorted but not linked: `parent` and `children` stay empty.
    pub fn scan<R>(
        &self,
        file: &str,
        reduce: impl FnOnce(&str, Vec<AstGrepMatch>) -> R,
    ) -> Option<R> {
        let lang = SgLang::from_path(Path::new(file))?;
        if !self.configs.iter().any(|rule| rule.language == lang)
            && lang.injectable_languages().is_none()
        {
            return None;
        }
        let source = fs::read_to_string(file).ok()?;
        let matches = self.sorted_matches(lang, &source);
        (!matches.is_empty()).then(|| reduce(&source, matches))
    }

    /// Decodes `bytes` and returns the text beside its matches, so parsing and projection use the same snapshot. Invalid UTF-8 decodes lossily and matches nothing, since byte offsets into the replaced text would point elsewhere.
    pub fn linked_matches<'b>(
        &self,
        file: &str,
        bytes: &'b [u8],
    ) -> (Cow<'b, str>, Vec<AstGrepMatch>) {
        let source = String::from_utf8_lossy(bytes);
        let (Cow::Borrowed(text), Some(lang)) = (&source, SgLang::from_path(Path::new(file)))
        else {
            return (source, Vec::new());
        };
        let mut matches = self.sorted_matches(lang, text);
        nest(&mut matches);
        (source, matches)
    }

    fn sorted_matches(&self, lang: SgLang, source: &str) -> Vec<AstGrepMatch> {
        if !scannable(source) {
            return Vec::new();
        }
        let mut matches = scan_file(lang, source, &self.configs);
        sort_matches(&mut matches, |found| self.order[found.rule.as_str()]);
        matches
    }
}

/// Uses the scanner's larger worker stacks and returns results in input order.
pub fn map_files<T: Sync, R: Send>(files: &[T], work: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
    SCAN_POOL.install(|| files.par_iter().map(work).collect())
}

/// Hands each file's sorted pattern matches to `reduce` with the path and the source they came from, and keeps what it returns keyed by file in the order of `files`; a file with no matches is absent.
///
/// Runs as `ast-grep run` does, so a pattern that parses only through error recovery, such as Python's `def save($$$)`, still matches where a rule would be refused for naming no node kinds. Fails with `AstGrepRuleError` when the pattern or language is refused, which only a non-empty file list checks.
pub fn find_pattern<R: Send>(
    files: &[String],
    language: &str,
    pattern: &str,
    reduce: impl Fn(&str, &str, Vec<AstGrepMatch>) -> R + Sync + Send,
) -> Result<IndexMap<String, R>> {
    if files.is_empty() {
        return Ok(IndexMap::new());
    }
    let lang = SgLang::from_str(language).map_err(|message| {
        AstGrepRuleError(format!(
            "error: invalid value '{language}' for '--lang <LANG>': {message}\n\nFor more information, try '--help'."
        ))
    })?;
    let matcher = Pattern::try_new(pattern, lang).map_err(|error| {
        rule_error(
            "Cannot parse query as a valid pattern.",
            "The pattern either fails to parse or contains error. Please refer to pattern syntax guide.",
            "/guide/pattern-syntax.html",
            &error,
        )
    })?;
    let reduced = map_files(files, |file| {
        let path = Path::new(file);
        let path_lang = SgLang::from_path(path)?;
        if path_lang != lang && path_lang.injectable_languages().is_none() {
            return None;
        }
        let content = read_file(path)?;
        // A file of another language matches only inside its embedded regions of `lang`, such as an HTML file's `<style>` for CSS.
        let docs = if path_lang == lang {
            vec![StrDoc::new(&content, path_lang)]
        } else {
            embedded_docs(&AstGrep::new(&content, path_lang), |embedded| {
                embedded == lang
            })
        };
        let mut matches = vec![];
        for root in docs.into_iter().map(|doc| AstGrep::doc(LinkedDoc(doc))) {
            let columns = Columns::new(root.root().get_doc().get_source());
            for node_match in root.root().find_all(&matcher) {
                matches.push(match_record(
                    &node_match,
                    &columns,
                    pattern.to_string(),
                    String::new(),
                ));
            }
        }
        sort_matches(&mut matches, |_| 0);
        (!matches.is_empty()).then(|| reduce(file, &content, matches))
    });
    Ok(files
        .iter()
        .zip(reduced)
        .filter_map(|(file, reduced)| Some((file.clone(), reduced?)))
        .collect())
}

/// Indices of `matches[index]`'s descendant matches in source preorder, limited to `rules` unless it is empty.
pub fn descendants(matches: &[AstGrepMatch], index: usize, rules: &[&str]) -> Vec<usize> {
    let mut found = vec![];
    visit(matches, index, rules, &mut found);
    found
}

/// The index of `matches[index]`'s nearest enclosing match produced by one of `rules`.
pub fn ancestor(matches: &[AstGrepMatch], index: usize, rules: &[&str]) -> Option<usize> {
    let mut current = matches[index].parent;
    while let Some(parent) = current
        && !rules.contains(&matches[parent].rule.as_str())
    {
        current = matches[parent].parent;
    }
    current
}

fn visit(matches: &[AstGrepMatch], index: usize, rules: &[&str], found: &mut Vec<usize>) {
    for &child in &matches[index].children {
        if rules.is_empty() || rules.contains(&matches[child].rule.as_str()) {
            found.push(child);
        }
        visit(matches, child, rules, found);
    }
}

/// The rules as one multi-document YAML stream: each rule JSON-encoded, which YAML reads as a flow mapping, with `message: "$NAME"` appended so every match reports its capture.
///
/// The key order reaches the text of a rule error, which quotes the offending document.
fn inline_rules(rules: &[AstGrepRule]) -> String {
    rules
        .iter()
        .map(|rule| {
            let mut document = Map::new();
            document.insert("id".to_string(), Value::from(rule.id.as_str()));
            document.insert("language".to_string(), Value::from(rule.language.as_str()));
            document.insert("rule".to_string(), rule.rule.clone());
            for (key, part) in [
                ("constraints", &rule.constraints),
                ("utils", &rule.utils),
                ("transform", &rule.transform),
            ] {
                if let Some(part) = part {
                    document.insert(key.to_string(), part.clone());
                }
            }
            document.insert("message".to_string(), Value::from("$NAME"));
            Value::Object(document).to_string()
        })
        .collect::<Vec<_>>()
        .join("\n---\n")
}

/// Scans as `ast-grep scan --inline-rules` does: the file and each embedded region it holds, such as an HTML file's `<script>`, gets the rules of its own language.
fn scan_file(lang: SgLang, content: &str, configs: &[RuleConfig<SgLang>]) -> Vec<AstGrepMatch> {
    let has_rules = |lang| configs.iter().any(|config| config.language == lang);
    if !has_rules(lang) && lang.injectable_languages().is_none() {
        return vec![];
    }
    let doc = StrDoc::new(content, lang);
    let embedded = if lang.injectable_languages().is_some() {
        embedded_docs(&AstGrep::doc(doc.clone()), has_rules)
    } else {
        vec![]
    };
    let mut matches = vec![];
    for root in std::iter::once(doc)
        .filter(|doc| has_rules(doc.lang))
        .chain(embedded)
        .map(|doc| AstGrep::doc(LinkedDoc(doc)))
    {
        let rules: Vec<&RuleConfig<SgLang>> = configs
            .iter()
            .filter(|rule| rule.language == *root.lang())
            .collect();
        // Unused-suppression and suppress-all reports stay off, as for the CLI's inline rules; `ast-grep-ignore` comments still suppress matches.
        let combined = CombinedScan::new(rules);
        let mut scanned = combined.scan(&root, false).matches;
        if scanned.is_empty() {
            continue;
        }
        // Each rule's matches arrive in tree order but the rules in hash order; rule order makes ties between rules sharing an id deterministic.
        scanned.sort_by_key(|(rule, _)| {
            configs
                .iter()
                .position(|config| std::ptr::eq(config, *rule))
        });
        let columns = Columns::new(root.root().get_doc().get_source());
        for (rule, node_matches) in scanned {
            for node_match in node_matches {
                let name = rule.get_message(&node_match);
                matches.push(match_record(&node_match, &columns, rule.id.clone(), name));
            }
        }
    }
    matches
}

/// Each embedded region of another language that `host` holds, parsed as a document of its own.
fn embedded_docs(
    host: &AstGrep<StrDoc<SgLang>>,
    wanted: impl Fn(SgLang) -> bool,
) -> Vec<StrDoc<SgLang>> {
    host.get_injections(|name| SgLang::from_str(name).ok().filter(|lang| wanted(*lang)))
        .iter()
        .map(|root| root.root().get_doc().clone())
        .collect()
}

fn match_record<D: Doc>(
    node_match: &NodeMatch<D>,
    columns: &Columns,
    rule: String,
    name: String,
) -> AstGrepMatch {
    let range = node_match.range();
    let (start_line, start_byte_column) = node_match.start_pos().byte_point();
    let (end_line, end_byte_column) = node_match.end_pos().byte_point();
    AstGrepMatch {
        rule,
        name,
        text: node_match.text().to_string(),
        start: range.start,
        end: range.end,
        start_line,
        start_column: columns.column(range.start, start_byte_column),
        end_line,
        end_column: columns.column(range.end, end_byte_column),
        parent: None,
        children: vec![],
    }
}

/// Character columns for byte positions in one source.
///
/// ast-grep's own lookup walks from the position back to the start of its line, so every match on a long line, as in minified code, would cost that line's length.
struct Columns<'s> {
    source: &'s [u8],
    /// The UTF-8 continuation bytes before each `COLUMN_BLOCK`-byte block and, last, in the whole source; empty for an ASCII source, where a character column is its byte column.
    continuations: Vec<usize>,
}

// A lookup counts at most two partial blocks, so a larger block slows every match in a non-ASCII file and a smaller one grows the index.
const COLUMN_BLOCK: usize = 64;

impl<'s> Columns<'s> {
    fn new(source: &'s str) -> Self {
        let source = source.as_bytes();
        let mut continuations = vec![];
        if !source.is_ascii() {
            let mut before = 0;
            for block in source.chunks(COLUMN_BLOCK) {
                continuations.push(before);
                before += continuation_bytes(block);
            }
            continuations.push(before);
        }
        Self {
            source,
            continuations,
        }
    }

    /// The characters between the start of a line and `offset`, which lies `byte_column` bytes into that line.
    fn column(&self, offset: usize, byte_column: usize) -> usize {
        if self.continuations.is_empty() {
            return byte_column;
        }
        let line_start = offset - byte_column;
        byte_column - (self.continuations_before(offset) - self.continuations_before(line_start))
    }

    fn continuations_before(&self, offset: usize) -> usize {
        let block = offset / COLUMN_BLOCK;
        self.continuations[block] + continuation_bytes(&self.source[block * COLUMN_BLOCK..offset])
    }
}

fn continuation_bytes(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .filter(|byte| *byte & 0b1100_0000 == 0b1000_0000)
        .count()
}

/// A file that is missing, not UTF-8, empty, or over both 3,000,000 bytes and 200,000 lines matches nothing; it is never decoded lossily, since its byte offsets would then point elsewhere.
fn read_file(path: &Path) -> Option<String> {
    let source = fs::read_to_string(path).ok()?;
    scannable(&source).then_some(source)
}

fn scannable(source: &str) -> bool {
    !source.is_empty()
        && (source.len() <= 3_000_000 || source.lines().take(200_001).count() <= 200_000)
}

/// The ast-grep CLI's uncolored error block: title, help, guide link, then every cause in the error's source chain.
fn rule_error(
    title: &str,
    description: &str,
    link: &str,
    error: &(dyn StdError + 'static),
) -> AstGrepRuleError {
    let mut message = format!(
        "Error: {title}\nHelp: {description}\nSee also: https://ast-grep.github.io{link}\n\n✖ Caused by\n"
    );
    let mut cause: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(current) = cause {
        message.push_str(&format!("╰▻ {current}\n"));
        cause = current.source();
    }
    AstGrepRuleError(js_trim(&message).to_string())
}

/// Sorts by start, then the longest range, then the declaration order of tied rules.
fn sort_matches(matches: &mut [AstGrepMatch], rank: impl Fn(&AstGrepMatch) -> usize) {
    matches.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then(right.end.cmp(&left.end))
            .then(rank(left).cmp(&rank(right)))
    });
}

/// Links sorted matches by byte-range containment with an open-range stack, so no tree walk is needed.
fn nest(matches: &mut [AstGrepMatch]) {
    let mut open: Vec<usize> = vec![];
    for index in 0..matches.len() {
        while let Some(&last) = open.last()
            && !contains(&matches[last], &matches[index])
        {
            open.pop();
        }
        let parent = open.last().copied();
        matches[index].parent = parent;
        if let Some(parent) = parent {
            matches[parent].children.push(index);
        }
        open.push(index);
    }
}

fn contains(outer: &AstGrepMatch, inner: &AstGrepMatch) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// The ast-grep CLI's language type, kept because its name reaches users: an unknown `language` in a rule fails with "data did not match any variant of untagged enum SgLang".
///
/// Every method delegates to `SupportLang`; the CLI's custom languages, language globs, and configured injections come only from an `sgconfig.yml`, which Codemap never uses.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum SgLang {
    Builtin(SupportLang),
}

impl FromStr for SgLang {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        SupportLang::from_str(s)
            .map(SgLang::Builtin)
            .map_err(|_| format!("{s} is not supported!"))
    }
}

impl Language for SgLang {
    fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
        let SgLang::Builtin(lang) = self;
        lang.pre_process_pattern(query)
    }
    fn meta_var_char(&self) -> char {
        let SgLang::Builtin(lang) = self;
        lang.meta_var_char()
    }
    fn expando_char(&self) -> char {
        let SgLang::Builtin(lang) = self;
        lang.expando_char()
    }
    fn kind_to_id(&self, kind: &str) -> u16 {
        let SgLang::Builtin(lang) = self;
        lang.kind_to_id(kind)
    }
    fn field_to_id(&self, field: &str) -> Option<u16> {
        let SgLang::Builtin(lang) = self;
        lang.field_to_id(field)
    }
    fn from_path<P: AsRef<Path>>(path: P) -> Option<Self> {
        SupportLang::from_path(path).map(SgLang::Builtin)
    }
    fn build_pattern(&self, builder: &PatternBuilder) -> Result<Pattern, PatternError> {
        builder.build(|src| StrDoc::try_new(src, *self))
    }
}

impl LanguageExt for SgLang {
    fn get_ts_language(&self) -> TSLanguage {
        let SgLang::Builtin(lang) = self;
        lang.get_ts_language()
    }
    fn injectable_languages(&self) -> Option<&'static [&'static str]> {
        let SgLang::Builtin(lang) = self;
        lang.injectable_languages()
    }
    fn extract_injections<L: LanguageExt>(
        &self,
        root: Node<StrDoc<L>>,
    ) -> Vec<(String, Vec<TSRange>)> {
        let SgLang::Builtin(lang) = self;
        lang.extract_injections(root)
    }
}
