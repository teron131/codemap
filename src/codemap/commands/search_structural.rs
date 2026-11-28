//! `search match`, `search calls`, and `search rule`: explicit ast-grep searches. Exit code 1 means no match, 2 invalid input, such as a pattern or rule ast-grep rejects with its reason on stderr, and 127 a language call search has no patterns for.

use clap::{Arg, ArgMatches, Command};
use serde::Serialize;

use super::options::{
    DEFAULT_ROW_LIMIT, add_project_root_argument, command_root, flag_option, integer_option,
    string_values, value_option, variadic_argument,
};
use super::output::{json_text, printable_rows};
use crate::ast_grep::AstGrepRuleError;
use crate::search::{
    SyntaxMatch, SyntaxSearch, call_matches, resolve_project_path, resolve_target_paths,
    search_rule_matches,
};
use crate::text_utils::{js_trim_end, split_lines};

const LANG_HELP: &str = "ast-grep language. Inferred from JavaScript, TypeScript, and Python file suffixes when omitted.";
const JSON_HELP: &str = "Print compact JSON output.";

pub fn add_match_parser(command: Command) -> Command {
    let command = command.about("Find code matching one ast-grep pattern.");
    add_project_root_argument(command)
        .arg(value_option("lang", "lang", "lang", LANG_HELP))
        .arg(
            value_option(
                "pattern",
                "pattern",
                "pattern",
                "ast-grep pattern, such as 'print($$$ARGS)'.",
            )
            .required(true),
        )
        .arg(variadic_argument(
            "paths",
            false,
            "Project-relative target paths.",
        ))
        .arg(flag_option("json", "json", JSON_HELP))
}

pub fn add_calls_parser(command: Command) -> Command {
    let command = command.about(
        "Find call sites: invocations like print(...), logger.info(...), or console.log(...).",
    );
    add_project_root_argument(command)
        .arg(value_option("lang", "lang", "lang", LANG_HELP))
        .arg(
            Arg::new("name")
                .required(true)
                .help("Function or dotted method being called, such as print or console.log."),
        )
        .arg(variadic_argument(
            "paths",
            false,
            "Project-relative target paths.",
        ))
        .arg(integer_option("limit", "limit", "Maximum call sites."))
        .arg(flag_option("json", "json", JSON_HELP))
}

pub fn add_rule_parser(command: Command) -> Command {
    let command = command.about("Find code matching an ast-grep YAML rule file.");
    add_project_root_argument(command)
        .arg(value_option("rule", "rule", "rule", "ast-grep YAML rule file.").required(true))
        .arg(variadic_argument(
            "paths",
            false,
            "Project-relative target paths. Defaults to the project root.",
        ))
        .arg(flag_option("json", "json", JSON_HELP))
}

pub fn search_match_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    let paths = resolve_target_paths(&root, &string_values(matches, "paths"))?;
    let searches = SyntaxSearch::by_language(&root, &paths, nonempty_value(matches, "lang"))?;
    if searches.is_empty() {
        print_no_syntax_targets(&paths);
        return Ok(1);
    }
    let pattern = matches
        .get_one::<String>("pattern")
        .expect("--pattern is required");
    let json = matches.get_flag("json");
    let mut found = Vec::new();
    let mut searched_languages = 0;
    for (language, search) in searches {
        match search.pattern_matches(&language, pattern) {
            Ok(language_matches) => {
                found.extend(language_matches);
                searched_languages += 1;
            }
            Err(error) => {
                let Some(rejected) = error.downcast_ref::<AstGrepRuleError>() else {
                    return Err(error);
                };
                crate::errln!(
                    "ast-grep rejected the pattern for {language}:\n{}",
                    rejected.0
                );
            }
        }
    }
    if searched_languages == 0 {
        return Ok(2);
    }
    if json {
        let rows = printable_rows(found.iter().map(match_json).collect());
        crate::outln!("{}", json_text(&rows));
    } else {
        print_syntax_matches(&found);
        if found.is_empty() {
            crate::outln!("No matches");
        }
    }
    Ok(if found.is_empty() { 1 } else { 0 })
}

pub fn search_calls_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let limit = matches
        .get_one::<i64>("limit")
        .copied()
        .unwrap_or(DEFAULT_ROW_LIMIT);
    if limit < 1 {
        crate::outln!("Call-site limit must be a positive integer.");
        return Ok(2);
    }
    let root = command_root(matches, ancestors)?;
    let paths = resolve_target_paths(&root, &string_values(matches, "paths"))?;
    let searches = SyntaxSearch::by_language(&root, &paths, nonempty_value(matches, "lang"))?;
    if searches.is_empty() {
        print_no_syntax_targets(&paths);
        return Ok(1);
    }
    let name = matches
        .get_one::<String>("name")
        .expect("<name> is required");
    let json = matches.get_flag("json");
    let mut found = Vec::new();
    for (language, search) in searches {
        let Some(language_matches) = call_matches(&search, &language, name)? else {
            crate::outln!(
                "Unavailable: call search has no grammar for {language}. Use search match --lang {language} with a call pattern, or inspect <symbol> for callers."
            );
            return Ok(127);
        };
        found.extend(language_matches);
    }
    let visible = &found[..found
        .len()
        .min(usize::try_from(limit).unwrap_or(usize::MAX))];
    if json {
        crate::outln!(
            "{}",
            json_text(&CallsJson {
                total: found.len(),
                matches: printable_rows(visible.iter().map(match_json).collect()),
            })
        );
    } else {
        print_syntax_matches(visible);
        if found.is_empty() {
            crate::outln!("No matches");
        } else if found.len() > visible.len() {
            crate::outln!("... {} more call sites", found.len() - visible.len());
        }
    }
    Ok(if found.is_empty() { 1 } else { 0 })
}

pub fn search_rule_action(
    matches: &ArgMatches,
    ancestors: &[Option<String>],
) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    let paths = resolve_target_paths(&root, &string_values(matches, "paths"))?;
    let rule = matches
        .get_one::<String>("rule")
        .expect("--rule is required");
    let rule_path = resolve_project_path(&root, rule)?;
    let found = match search_rule_matches(&root, &rule_path, &paths) {
        Ok(found) => found,
        Err(error) => {
            let Some(rejected) = error.downcast_ref::<AstGrepRuleError>() else {
                return Err(error);
            };
            crate::errln!("ast-grep rejected the rule:\n{}", rejected.0);
            return Ok(2);
        }
    };
    if matches.get_flag("json") {
        crate::outln!(
            "{}",
            json_text(&RuleJson {
                rule: &rule_path,
                matches: printable_rows(found.iter().map(match_json).collect()),
            })
        );
    } else if !found.is_empty() {
        print_syntax_matches(&found);
    } else {
        crate::outln!("No matches");
    }
    Ok(if found.is_empty() { 1 } else { 0 })
}

#[derive(Serialize)]
struct CallsJson<'a> {
    total: usize,
    matches: Vec<MatchJson<'a>>,
}

#[derive(Serialize)]
struct RuleJson<'a> {
    rule: &'a str,
    matches: Vec<MatchJson<'a>>,
}

/// JSON ranges are zero-based, unlike the one-based positions in text output.
#[derive(Serialize)]
struct MatchJson<'a> {
    text: &'a str,
    range: RangeJson,
    file: &'a str,
    lines: &'a str,
    engine: &'static str,
}

#[derive(Serialize)]
struct RangeJson {
    start: PositionJson,
    end: PositionJson,
}

#[derive(Serialize)]
struct PositionJson {
    line: usize,
    column: usize,
}

fn print_syntax_matches(found: &[SyntaxMatch]) {
    for row in found {
        let lines = split_lines(js_trim_end(&row.text));
        let text = if lines.len() > 1 {
            format!("{} ...", lines[0])
        } else {
            lines[0].to_string()
        };
        crate::outln!("{}:{}:{}: {text}", row.file_path, row.line, row.column);
    }
}

fn match_json(row: &SyntaxMatch) -> MatchJson<'_> {
    MatchJson {
        text: &row.text,
        range: RangeJson {
            start: PositionJson {
                line: row.line - 1,
                column: row.column - 1,
            },
            end: PositionJson {
                line: row.end_line - 1,
                column: row.end_column - 1,
            },
        },
        file: &row.file_path,
        lines: &row.lines,
        engine: "ast-grep",
    }
}

/// `None` for an empty value too, so `--lang ''` falls back to the detected languages.
fn nonempty_value(matches: &ArgMatches, id: &str) -> Option<String> {
    matches
        .get_one::<String>(id)
        .filter(|value| !value.is_empty())
        .cloned()
}

fn print_no_syntax_targets(paths: &[String]) {
    crate::outln!("No supported syntax files found.");
    crate::outln!(
        "Searched: {}",
        if paths.is_empty() {
            ".".to_string()
        } else {
            paths.join(", ")
        }
    );
    crate::outln!("Add --lang when the target path is generated or unsuffixed.");
}
