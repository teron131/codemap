//! Lists scan-eligible files through `rg --files`, which honors every ignore file. A sorted directory walk is the fallback.

use std::fs;
use std::process::{Command, Stdio};

use anyhow::anyhow;

use crate::path_utils::{basename, extname, is_file, is_outside_root, join, relative};
use crate::regex_utils::JsRegex;
use crate::text_utils::{compare_text, js_trim, split_lines};

use super::constants::{IGNORED_FILE_SUFFIXES, SCAN_BASENAMES, SCAN_SUFFIXES};
use super::path_policy::is_ignored_dir_name;

struct IgnoreRule {
    include: bool,
    directory_only: bool,
    path_patterns: Vec<JsRegex>,
    basename_pattern: Option<JsRegex>,
}

/// Falls back to the walk when ripgrep is unavailable, or when it finds nothing in a tree that has files but no `.git` of its own, as when a parent repository's ignore rules hide the whole tree.
///
/// Fails when a root `.gitignore` line read by the walk translates to an invalid regular expression, such as `[z-a]`.
pub fn discover_files(target_path: &str) -> anyhow::Result<Vec<String>> {
    if is_file(target_path) {
        return Ok(if should_scan_file(target_path) {
            vec![target_path.to_string()]
        } else {
            vec![]
        });
    }

    let Some(rg_files) = discover_ripgrep_files(target_path) else {
        return walk_files(target_path);
    };
    if !rg_files.is_empty() || !has_any_file(target_path) {
        return Ok(rg_files);
    }
    if !is_file_or_dir(&join(&[target_path, ".git"])) {
        return walk_files(target_path);
    }
    Ok(rg_files)
}

/// Honors only the root `.gitignore`, not nested ignore files or `.git/info/exclude`.
fn walk_files(target_path: &str) -> anyhow::Result<Vec<String>> {
    let ignore_rules = load_gitignore_rules(target_path)?;
    let mut files = Vec::new();
    visit(target_path, target_path, true, &ignore_rules, &mut files);
    Ok(files)
}

fn visit(
    root: &str,
    target_path: &str,
    at_root: bool,
    ignore_rules: &[IgnoreRule],
    files: &mut Vec<String>,
) {
    let Ok(read) = fs::read_dir(root) else {
        return;
    };
    let mut dir_names = Vec::new();
    let mut file_names = Vec::new();
    for entry in read.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if file_type.is_dir() {
            dir_names.push(name);
        } else if file_type.is_file() {
            file_names.push(name);
        }
    }

    dir_names.sort_by(|left, right| compare_text(left, right));
    dir_names.retain(|name| {
        let child_path = join(&[root, name]);
        !is_ignored_dir_name(name, at_root)
            && !gitignore_matches(&child_path, target_path, ignore_rules, true)
    });

    file_names.sort_by(|left, right| compare_text(left, right));
    for file_name in &file_names {
        let file_path = join(&[root, file_name]);
        if is_file(&file_path)
            && should_scan_file(&file_path)
            && !gitignore_matches(&file_path, target_path, ignore_rules, false)
        {
            files.push(file_path);
        }
    }

    for name in &dir_names {
        visit(
            &join(&[root, name]),
            target_path,
            false,
            ignore_rules,
            files,
        );
    }
}

fn should_scan_file(file_path: &str) -> bool {
    if SCAN_BASENAMES.contains(basename(file_path, None).as_str()) {
        return true;
    }
    let ext = extname(file_path);
    if IGNORED_FILE_SUFFIXES.contains(ext.as_str()) {
        return false;
    }
    SCAN_SUFFIXES.contains(ext.as_str())
}

/// Returns `.` for the root itself and `file_path` unchanged when it lies outside `display_root`.
pub fn relative_path(file_path: &str, display_root: &str) -> String {
    let rel_path = relative(display_root, file_path);
    if rel_path.is_empty() {
        return ".".to_string();
    }
    if is_outside_root(&rel_path) {
        return file_path.to_string();
    }
    rel_path
}

fn discover_ripgrep_files(target_path: &str) -> Option<Vec<String>> {
    let output = Command::new("rg")
        .args(["--files", "-0"])
        .current_dir(target_path)
        .stdin(Stdio::piped())
        .output()
        .ok()?;
    // ripgrep exits 1 when it lists no files, which is an answer rather than a failure.
    if !matches!(output.status.code(), Some(0 | 1)) {
        return None;
    }

    let mut files = Vec::new();
    for raw_path in String::from_utf8_lossy(&output.stdout).split('\0') {
        if raw_path.is_empty() {
            continue;
        }
        let path_parts: Vec<&str> = raw_path.split(['\\', '/']).collect();
        if path_parts[..path_parts.len() - 1]
            .iter()
            .enumerate()
            .any(|(index, part)| is_ignored_dir_name(part, index == 0))
        {
            continue;
        }
        let file_path = join(&[target_path, raw_path]);
        if is_file(&file_path) && should_scan_file(&file_path) {
            files.push(file_path);
        }
    }
    files.sort_by(|left, right| compare_text(left, right));
    Some(files)
}

fn load_gitignore_rules(target_path: &str) -> anyhow::Result<Vec<IgnoreRule>> {
    let gitignore_path = join(&[target_path, ".gitignore"]);
    if !is_file(&gitignore_path) {
        return Ok(vec![]);
    }

    let Ok(text) = crate::text_utils::read_text_lossy(gitignore_path.as_ref()) else {
        return Ok(vec![]);
    };

    let mut rules = Vec::new();
    for raw_line in split_lines(&text) {
        let line = js_trim(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let include = line.starts_with('!');
        let pattern = if include { &line[1..] } else { line };
        if let Some(rule) = compile_gitignore_rule(pattern, include)? {
            rules.push(rule);
        }
    }
    Ok(rules)
}

/// Approximates gitignore: a leading `/` anchors at the root, a pattern without `/` matches basenames at any depth, and `*` also crosses `/`.
fn compile_gitignore_rule(pattern: &str, include: bool) -> anyhow::Result<Option<IgnoreRule>> {
    let directory_only = pattern.ends_with('/');
    let clean_pattern = pattern.trim_end_matches('/');
    if clean_pattern.is_empty() {
        return Ok(None);
    }
    if let Some(anchored) = clean_pattern.strip_prefix('/') {
        return Ok(Some(IgnoreRule {
            include,
            directory_only,
            path_patterns: vec![compile_glob(anchored)?],
            basename_pattern: None,
        }));
    }
    if !clean_pattern.contains('/') {
        return Ok(Some(IgnoreRule {
            include,
            directory_only,
            path_patterns: vec![],
            basename_pattern: Some(compile_glob(clean_pattern)?),
        }));
    }
    Ok(Some(IgnoreRule {
        include,
        directory_only,
        path_patterns: vec![
            compile_glob(clean_pattern)?,
            compile_glob(&format!("{clean_pattern}/*"))?,
        ],
        basename_pattern: None,
    }))
}

fn compile_glob(pattern: &str) -> anyhow::Result<JsRegex> {
    let source = format!("^{}$", glob_regex_source(pattern));
    JsRegex::try_new(&source, "")
        .map_err(|error| anyhow!("Invalid regular expression: /{source}/: {error}"))
}

fn gitignore_matches(file_path: &str, root: &str, rules: &[IgnoreRule], is_dir: bool) -> bool {
    if rules.is_empty() {
        return false;
    }
    let rel_path = relative_path(file_path, root);
    let mut ignored = false;
    let rel_name = rel_path.split('/').next_back().unwrap_or(&rel_path);
    for rule in rules {
        if gitignore_rule_matches(rule, &rel_path, rel_name, is_dir) {
            ignored = !rule.include;
        }
    }
    ignored
}

fn gitignore_rule_matches(rule: &IgnoreRule, rel_path: &str, rel_name: &str, is_dir: bool) -> bool {
    if rule.directory_only && !is_dir {
        return false;
    }
    if rule
        .basename_pattern
        .as_ref()
        .is_some_and(|pattern| pattern.test(rel_name))
    {
        return true;
    }
    rule.path_patterns
        .iter()
        .any(|pattern| pattern.test(rel_path))
}

fn has_any_file(target_path: &str) -> bool {
    let Ok(read) = fs::read_dir(target_path) else {
        return false;
    };
    for entry in read.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let child_path = join(&[target_path, &entry.file_name().to_string_lossy()]);
        if file_type.is_file() {
            return true;
        }
        if file_type.is_dir() && has_any_file(&child_path) {
            return true;
        }
    }
    false
}

fn is_file_or_dir(file_path: &str) -> bool {
    fs::metadata(file_path).is_ok_and(|metadata| metadata.is_file() || metadata.is_dir())
}

/// Translates `*` to `.*` and `?` to `.`, copies a `[...]` class through unchanged, escapes a `[` with no closing `]`, and escapes regex metacharacters, as in `*.min.[jt]s?` → `.*\.min\.[jt]s.`.
fn glob_regex_source(pattern: &str) -> String {
    let mut source = String::new();
    let mut index = 0;
    while index < pattern.len() {
        let character = pattern[index..].chars().next().expect("index is in bounds");
        let mut next = index + character.len_utf8();
        if character == '*' {
            source.push_str(".*");
        } else if character == '?' {
            source.push('.');
        } else if character == '[' {
            match pattern[index + 1..].find(']') {
                None => source.push_str("\\["),
                Some(offset) => {
                    let close_index = index + 1 + offset;
                    source.push_str(&pattern[index..=close_index]);
                    next = close_index + 1;
                }
            }
        } else {
            source.push_str(&escape_glob_literal(character));
        }
        index = next;
    }
    source
}

fn escape_glob_literal(character: char) -> String {
    if "\\^$+?.()|{}".contains(character) {
        format!("\\{character}")
    } else {
        character.to_string()
    }
}
