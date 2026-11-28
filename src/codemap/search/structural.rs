//! Structural search through ast-grep: one target inventory per search and one scan per group of related rules, plus the call-site and YAML-rule searches built on it. Match positions are one-based.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::structural_targets::{SYNTAX_SUFFIXES_BY_LANGUAGE, inferred_targets, target_files};
use crate::ast_grep::{
    AstGrepMatch, AstGrepRule, SyntaxRules, find_pattern, map_files, normalize_language,
};
use crate::json_utils::{js_string, js_truthy, record_value};
use crate::path_utils::{extname, relative};
use crate::regex_utils::JsRegex;
use crate::source::scanner::TYPESCRIPT_LANGUAGE_BY_SUFFIX;
use crate::text_utils::{escape_regex, read_text_lossy};

#[derive(Debug)]
pub struct SyntaxMatch {
    pub file_path: String,
    pub text: String,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    /// Every line the match touches; matches on the same lines share one copy.
    pub lines: Arc<str>,
}

/// The ast-grep rule-config keys a search passes through to ast-grep.
#[derive(Debug, Clone)]
pub struct SyntaxRuleConfig {
    pub rule: Value,
    pub constraints: Option<Value>,
    pub utils: Option<Value>,
    pub transform: Option<Value>,
}

impl SyntaxRuleConfig {
    pub fn new(rule: Value) -> Self {
        Self {
            rule,
            constraints: None,
            utils: None,
            transform: None,
        }
    }
}

/// One rule of `SyntaxSearch::match_rules` and the most rows it keeps, unbounded when `None`.
#[derive(Debug)]
pub struct LimitedRule {
    pub config: SyntaxRuleConfig,
    pub limit: Option<usize>,
}

// An identifier or a dotted chain of them: `console.log` passes, `console..log` and `log()` do not.
static CALL_TARGET: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^[A-Za-z_$][A-Za-z0-9_$]*(\.[A-Za-z_$][A-Za-z0-9_$]*)*$",
        "",
    )
});
// The grammars whose calls these patterns describe; in others, such as Go's, they match nothing, which would read as no callers.
const CALL_LANGUAGES: &[&str] = &["javascript", "jsx", "python", "tsx", "typescript"];
// Avoid starting the parser pool for a small literal scan that may eliminate every file.
const SERIAL_PREFILTER_FILES: usize = 32;

/// A bare `name` also matches method calls such as `x.name(...)`, while a dotted target matches only that chain; fails for names that are not identifier chains.
///
/// `None` for a language outside `CALL_LANGUAGES`.
pub fn call_matches(
    search: &SyntaxSearch,
    language: &str,
    name: &str,
) -> anyhow::Result<Option<Vec<SyntaxMatch>>> {
    let language = normalize_language(language);
    if !CALL_LANGUAGES.contains(&language.as_str()) {
        return Ok(None);
    }
    let target = call_target(name)?;
    let config = call_rule(&language, target);
    // Type arguments and comments can separate a callee from its parentheses. Only its final name must appear literally in the file.
    let name = target.rsplit('.').next().unwrap_or(target);
    Ok(Some(search.matches(&language, &config, &[name])?))
}

/// Matches the function field of a call, so type arguments and optional chaining do not hide its callee.
fn call_rule(language: &str, target: &str) -> SyntaxRuleConfig {
    let python = language == "python";
    let (member, property) = if python {
        ("attribute", "attribute")
    } else {
        ("member_expression", "property")
    };
    let exact = |name: &str| format!("^{}$", escape_regex(name));
    let property_rule = |name: &str| json!({ "has": { "field": property, "regex": exact(name) } });
    let mut parts = target.split('.');
    let first = parts.next().expect("a target has a name");
    let mut callee = json!({ "regex": exact(first) });
    let mut prefixes = Map::new();
    // Each dotted segment extends the previous receiver: `store.$ID` requires object `store` and property `$ID`, including in `store?.$ID()`.
    for (index, part) in parts.enumerate() {
        let prefix = format!("receiver{index}");
        prefixes.insert(prefix.clone(), callee);
        callee = json!({ "kind": member, "all": [
            { "has": { "field": "object", "matches": prefix } }, property_rule(part)
        ] });
    }
    if prefixes.is_empty() {
        callee = json!({ "any": [callee, { "kind": member, "all": [property_rule(first)] }] });
    }
    let function = json!({ "field": "function", "all": [callee] });
    let rule = if python {
        json!({ "kind": "call", "has": function })
    } else {
        // JavaScript also uses call_expression for tagged templates. Only a parenthesized argument list is a call site here.
        json!({ "kind": "call_expression", "has": function, "all": [{ "has": { "field": "arguments", "kind": "arguments" } }] })
    };
    let mut config = SyntaxRuleConfig::new(rule);
    config.utils = (!prefixes.is_empty()).then(|| Value::Object(prefixes));
    config
}

/// Expects an already resolved `rule_path`; fails with `AstGrepRuleError` when ast-grep rejects the rule or its language.
pub fn search_rule_matches(
    root: &str,
    rule_path: &str,
    paths: &[String],
) -> anyhow::Result<Vec<SyntaxMatch>> {
    let (language, config) = load_rule(rule_path)?;
    SyntaxSearch::from_files(root, target_files(root, paths)?).matches(&language, &config, &[])
}

/// Holds one ordered target inventory for a structural search.
pub struct SyntaxSearch {
    root: String,
    files: Vec<String>,
}

impl SyntaxSearch {
    fn from_files(root: &str, files: Vec<String>) -> Self {
        Self {
            root: root.to_string(),
            files,
        }
    }

    /// Explicit TypeScript and JavaScript also accept TSX and JSX respectively. Inferred searches partition their targets so both grammars never report the same file.
    pub fn by_language(
        root: &str,
        paths: &[String],
        language: Option<String>,
    ) -> anyhow::Result<Vec<(String, Self)>> {
        let files = target_files(root, paths)?;
        Ok(match language {
            Some(language) => vec![(language, Self::from_files(root, files))],
            None => inferred_targets(files)
                .into_iter()
                .map(|(language, files)| (language.to_string(), Self::from_files(root, files)))
                .collect(),
        })
    }

    /// `prefilter` skips files that hold none of its words before ast-grep parses them, and an empty one skips none; fails with `AstGrepRuleError` when ast-grep rejects the rule or its language.
    pub fn matches(
        &self,
        language: &str,
        config: &SyntaxRuleConfig,
        prefilter: &[&str],
    ) -> anyhow::Result<Vec<SyntaxMatch>> {
        let rules = [LimitedRule {
            config: config.clone(),
            limit: None,
        }];
        Ok(self
            .match_rules(language, &rules, prefilter)?
            .swap_remove(0))
    }

    /// Matches one pattern as `ast-grep run` does, which, unlike a rule, accepts a pattern that parses only through error recovery, such as Python's `def save($$$)`; fails with `AstGrepRuleError` when ast-grep rejects the pattern or its language.
    pub fn pattern_matches(&self, lang: &str, pattern: &str) -> anyhow::Result<Vec<SyntaxMatch>> {
        let language = normalize_language(lang);
        let files = self.language_files(&language, &[]);
        let mut results = IndexMap::new();
        for (grammar, grammar_files) in grammar_groups(&language, &files) {
            results.extend(find_pattern(
                &grammar_files,
                &grammar,
                pattern,
                |path, source, matches| {
                    let mut file = FileRows::new(&self.root, path, source);
                    matches
                        .into_iter()
                        .map(|found| file.row(found))
                        .collect::<Vec<_>>()
                },
            )?);
        }
        let rows = files
            .iter()
            .filter_map(|file| results.swap_remove(file))
            .flatten()
            .collect();
        Ok(rows)
    }

    /// Keeps a separate ordered limit for each rule, filling them in target-file order; fails with `AstGrepRuleError` when ast-grep rejects a rule or the language.
    pub fn match_rules(
        &self,
        lang: &str,
        rules: &[LimitedRule],
        prefilter: &[&str],
    ) -> anyhow::Result<Vec<Vec<SyntaxMatch>>> {
        let language = normalize_language(lang);
        let files = self.language_files(&language, prefilter);
        let grammars: Vec<String> = grammar_groups(&language, &files).into_keys().collect();
        let scan_rules: Vec<AstGrepRule> = rules
            .iter()
            .enumerate()
            .flat_map(|(index, LimitedRule { config, .. })| {
                grammars.iter().map(move |grammar| AstGrepRule {
                    constraints: config.constraints.clone(),
                    utils: config.utils.clone(),
                    transform: config.transform.clone(),
                    ..AstGrepRule::new(format!("rule{index}"), grammar, config.rule.clone())
                })
            })
            .collect();
        let mut groups: Vec<Vec<SyntaxMatch>> = rules.iter().map(|_| Vec::new()).collect();
        if files.is_empty() || scan_rules.is_empty() {
            return Ok(groups);
        }
        let compiled = SyntaxRules::compile(&scan_rules)?;
        let per_file = map_files(&files, |path| {
            compiled.scan(path, |source, matches| {
                let mut file = FileRows::new(&self.root, path, source);
                let mut counts = vec![0; rules.len()];
                matches
                    .into_iter()
                    .filter_map(|found| {
                        let index: usize = found.rule["rule".len()..]
                            .parse()
                            .expect("scanned rule id is rule<index>");
                        if rules[index]
                            .limit
                            .is_some_and(|limit| counts[index] >= limit)
                        {
                            return None;
                        }
                        counts[index] += 1;
                        Some((index, file.row(found)))
                    })
                    .collect::<Vec<_>>()
            })
        });
        for (index, row) in per_file.into_iter().flatten().flatten() {
            if rules[index]
                .limit
                .is_none_or(|limit| groups[index].len() < limit)
            {
                groups[index].push(row);
            }
        }
        Ok(groups)
    }

    /// A language with known suffixes searches only those files; any other language leaves ast-grep to pick its files from the whole target set. A rule is checked only against the grammars that still have a file after the prefilter.
    fn language_files(&self, language: &str, prefilter: &[&str]) -> Vec<String> {
        let suffixes = SYNTAX_SUFFIXES_BY_LANGUAGE.get(language);
        let eligible = |file: &String| {
            suffixes.is_none_or(|suffixes| suffixes.contains(extname(file).as_str()))
        };
        if prefilter.is_empty() {
            return self
                .files
                .iter()
                .filter(|file| eligible(file))
                .cloned()
                .collect();
        }
        let candidate = |file: &String| {
            if !eligible(file) {
                return None;
            }
            let text = read_text_lossy(Path::new(file)).ok()?;
            prefilter
                .iter()
                .any(|word| text.contains(word))
                .then(|| file.clone())
        };
        if self.files.len() <= SERIAL_PREFILTER_FILES {
            self.files.iter().filter_map(candidate).collect()
        } else {
            map_files(&self.files, candidate)
                .into_iter()
                .flatten()
                .collect()
        }
    }
}

/// Turns one file's matches into rows.
///
/// The file is split into lines once and each run of context lines is joined once, because a file with its code on one line would otherwise copy that line for every match on it.
struct FileRows<'s> {
    file_path: String,
    lines: Vec<&'s str>,
    contexts: HashMap<(usize, usize), Arc<str>>,
}

impl<'s> FileRows<'s> {
    fn new(root: &str, path: &str, source: &'s str) -> Self {
        Self {
            file_path: relative(root, path),
            lines: source.lines().collect(),
            contexts: HashMap::new(),
        }
    }

    fn row(&mut self, found: AstGrepMatch) -> SyntaxMatch {
        let lines = self
            .contexts
            .entry((found.start_line, found.end_line))
            .or_insert_with(|| context_lines(&self.lines, found.start_line, found.end_line).into())
            .clone();
        SyntaxMatch {
            file_path: self.file_path.clone(),
            text: found.text,
            line: found.start_line + 1,
            column: found.start_column + 1,
            end_line: found.end_line + 1,
            end_column: found.end_column + 1,
            lines,
        }
    }
}

/// Groups files by the grammar their own suffix calls for, so `.tsx` searched as TypeScript parses as TSX; a language without known suffixes is one group of every file.
fn grammar_groups(language: &str, files: &[String]) -> IndexMap<String, Vec<String>> {
    if !SYNTAX_SUFFIXES_BY_LANGUAGE.contains_key(language) {
        return IndexMap::from([(language.to_string(), files.to_vec())]);
    }
    let mut groups: IndexMap<String, Vec<String>> = IndexMap::new();
    for file_path in files {
        groups
            .entry(grammar_for_file(file_path))
            .or_default()
            .push(file_path.clone());
    }
    groups
}

/// The ast-grep grammar for a file in a language with known suffixes; JSX parses with the JavaScript grammar.
fn grammar_for_file(file_path: &str) -> String {
    let suffix = extname(file_path);
    if suffix == ".py" {
        return "python".to_string();
    }
    let language = TYPESCRIPT_LANGUAGE_BY_SUFFIX
        .get(suffix.as_str())
        .copied()
        .unwrap_or("typescript");
    if language == "jsx" {
        "javascript".to_string()
    } else {
        language.to_string()
    }
}

/// The rule's language and the config ast-grep runs.
fn load_rule(rule_path: &str) -> anyhow::Result<(String, SyntaxRuleConfig)> {
    let source = read_rule_file(rule_path)?;
    let data: Value = serde_saphyr::from_str(&source)?;
    let Value::Object(rule) = data else {
        anyhow::bail!("Invalid ast-grep rule file: {rule_path}");
    };
    if !rule.get("rule").is_some_and(Value::is_object) {
        anyhow::bail!("ast-grep rule file must contain a rule mapping: {rule_path}");
    }
    if !rule.get("language").is_some_and(js_truthy) {
        anyhow::bail!("ast-grep rule file must contain language: {rule_path}");
    }
    let part = |key: &str| {
        rule.get(key)
            .filter(|value| !value.is_null())
            .map(|value| Value::Object(record_value(value).clone()))
    };
    let config = SyntaxRuleConfig {
        rule: Value::Object(record_value(&rule["rule"]).clone()),
        constraints: part("constraints"),
        utils: part("utils"),
        transform: part("transform"),
    };
    Ok((js_string(&rule["language"]), config))
}

/// Decodes lossily and words a directory, a missing file, or a denied read as `<errno>: <description>`, the text `search rule` prints as its error.
fn read_rule_file(rule_path: &str) -> anyhow::Result<String> {
    if Path::new(rule_path).is_dir() {
        anyhow::bail!("EISDIR: illegal operation on a directory, read");
    }
    read_text_lossy(Path::new(rule_path)).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            anyhow::anyhow!("ENOENT: no such file or directory, open '{rule_path}'")
        }
        std::io::ErrorKind::PermissionDenied => {
            anyhow::anyhow!("EACCES: permission denied, open '{rule_path}'")
        }
        _ => error.into(),
    })
}

fn context_lines(source_lines: &[&str], start_line: usize, end_line: usize) -> String {
    if source_lines.is_empty() {
        return String::new();
    }
    let end = source_lines.len().min(end_line + 1);
    source_lines
        .get(start_line..end)
        .unwrap_or_default()
        .join("\n")
}

fn call_target(name: &str) -> anyhow::Result<&str> {
    if !CALL_TARGET.test(name) {
        anyhow::bail!("Invalid call target: {name}");
    }
    Ok(name)
}
