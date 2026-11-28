//! Owns bounded ripgrep execution and conversion from process output to source-search rows.

use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::LazyLock;

use indexmap::IndexSet;
use serde_json::Value;

use super::source::{IMPLEMENTATION_SOURCE_SUFFIXES, SourceMatch, SourceMatchEngine};
use crate::json_utils::{array_value, field, nonempty_string, number_value, record_value};
use crate::source::scanner::{
    IGNORED_DIR_NAMES, ROOT_IGNORED_DIR_NAMES, SourceLanguage, is_test_path,
};
use crate::text_utils::{
    escape_regex, is_js_whitespace, js_trim_end, split_lines, utf16_len, utf16_slice,
};

const SOURCE_MATCH_TEXT_LIMIT: usize = 240;
const SOURCE_SEARCH_BUFFER_LIMIT: usize = 16 * 1024 * 1024;
static SOURCE_CODE_SUFFIXES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    SourceLanguage::ALL
        .iter()
        .flat_map(|language| language.suffixes())
        .copied()
        .collect()
});
static SOURCE_CODE_GLOBS: LazyLock<Vec<String>> = LazyLock::new(|| {
    SOURCE_CODE_SUFFIXES
        .iter()
        .map(|suffix| format!("*{suffix}"))
        .collect()
});
static IMPLEMENTATION_GLOBS: LazyLock<Vec<String>> = LazyLock::new(|| {
    IMPLEMENTATION_SOURCE_SUFFIXES
        .iter()
        .map(|suffix| format!("*{suffix}"))
        .collect()
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RipgrepScanStatus {
    Complete,
    Failed,
    Truncated,
}

#[derive(Debug)]
pub struct RipgrepFileCollection {
    pub file_paths: Vec<String>,
    pub scan_status: RipgrepScanStatus,
}

/// Regex lane for common declaration forms: case-insensitive, at most two hits per file, and line-start assignments such as `name = ...` count as definitions.
pub fn ripgrep_definition_matches(
    root: &str,
    symbol: &str,
    limit: usize,
    paths: &[String],
) -> Vec<SourceMatch> {
    let escaped = escape_regex(symbol);
    // For `parse`: `export async function parse(`, `class Parse:`, and `parse: Config = load()` match, `parser = 2` and `if parse == 1:` do not.
    let declaration = format!(
        r"^[[:space:]]*(?:export[[:space:]]+(?:default[[:space:]]+)?)?(?:(?:abstract|async|declare)[[:space:]]+)*(?:class|def|enum|function|interface|type|const|let|var)[[:space:]]+{escaped}\b"
    );
    let python_assignment = format!(r"^[[:space:]]*{escaped}[[:space:]]*(?::[^=]+)?=[^=]");
    let mut command: Vec<String> = [
        "rg",
        "--json",
        "--ignore-case",
        "--line-number",
        "--column",
        "--max-count",
        "2",
    ]
    .map(String::from)
    .to_vec();
    command.extend(glob_args(&SOURCE_CODE_GLOBS));
    command.extend(ripgrep_exclude_args());
    command.extend([
        "-e".to_string(),
        declaration,
        "-e".to_string(),
        python_assignment,
    ]);
    command.push("--".to_string());
    command.extend(paths.iter().cloned());
    bounded_json_matches(
        &command,
        root,
        |event| ripgrep_match(event, SourceMatchEngine::Regex),
        limit,
    )
    .unwrap_or_default()
}

/// Source files that declare a class named `owner`, or whose name is `owner` before its first dot; both match case-sensitively.
pub fn ripgrep_owner_files(root: &str, owner: &str) -> Vec<String> {
    let mut declaring_args = vec!["--files-with-matches".to_string()];
    declaring_args.extend(glob_args(&SOURCE_CODE_GLOBS));
    declaring_args.extend(ripgrep_exclude_args());
    declaring_args.extend([
        "-e".to_string(),
        format!(r"\bclass\s+{}\b", escape_regex(owner)),
        ".".to_string(),
    ]);
    let declaring = ripgrep_file_list(root, &declaring_args);
    let mut named_args = vec![
        "--files".to_string(),
        "--glob".to_string(),
        format!("{owner}.*"),
    ];
    named_args.extend(ripgrep_exclude_args());
    named_args.push(".".to_string());
    let named = ripgrep_file_list(root, &named_args)
        .into_iter()
        .filter(|file_path| {
            SOURCE_CODE_SUFFIXES
                .iter()
                .any(|suffix| file_path.ends_with(suffix))
        });
    declaring
        .into_iter()
        .chain(named)
        .collect::<IndexSet<_>>()
        .into_iter()
        .collect()
}

fn ripgrep_file_list(root: &str, args: &[String]) -> Vec<String> {
    split_lines(spawn_bounded("rg", args, root).stdout())
        .into_iter()
        .filter(|line| !line.is_empty())
        .map(project_relative_path)
        .collect()
}

/// Finds all candidate file paths for one term without collecting repeated match rows.
pub fn ripgrep_files_with_matches(
    root: &str,
    variants: &[String],
    include_tests: bool,
    source_only: bool,
) -> RipgrepFileCollection {
    let mut args = vec![
        "--files-with-matches".to_string(),
        "--fixed-strings".to_string(),
        "--ignore-case".to_string(),
    ];
    if source_only {
        args.extend(glob_args(&IMPLEMENTATION_GLOBS));
    }
    args.extend(ripgrep_exclude_args());
    for variant in variants {
        args.extend(["-e".to_string(), variant.clone()]);
    }
    args.push(".".to_string());
    let result = spawn_bounded("rg", &args, root);
    let scan_status = match &result {
        SpawnResult::BufferExceeded { .. } => RipgrepScanStatus::Truncated,
        SpawnResult::Exited { .. } if matches!(result.exit_code(), Some(0 | 1)) => {
            RipgrepScanStatus::Complete
        }
        SpawnResult::Unstarted | SpawnResult::Exited { .. } => RipgrepScanStatus::Failed,
    };
    let file_paths = split_lines(result.stdout())
        .into_iter()
        .filter(|line| !line.is_empty())
        .map(project_relative_path)
        .collect::<IndexSet<_>>()
        .into_iter()
        .filter(|file_path| include_tests || !is_test_path(file_path))
        .collect();
    RipgrepFileCollection {
        file_paths,
        scan_status,
    }
}

/// Literal, case-insensitive matching with at most two rows per file.
pub fn ripgrep_matches(
    root: &str,
    search_text: &str,
    include_tests: bool,
    limit: usize,
) -> Option<Vec<SourceMatch>> {
    let mut command: Vec<String> = [
        "rg",
        "--json",
        "--fixed-strings",
        "--ignore-case",
        "--line-number",
        "--column",
        "--max-count",
        "2",
        "--max-columns",
    ]
    .map(String::from)
    .to_vec();
    command.push(SOURCE_MATCH_TEXT_LIMIT.to_string());
    command.extend(ripgrep_exclude_args());
    command.extend(["--".to_string(), search_text.to_string(), ".".to_string()]);
    bounded_json_matches(
        &command,
        root,
        |event| {
            ripgrep_match(event, SourceMatchEngine::Rg)
                .filter(|found| include_tests || !is_test_path(&found.file_path))
        },
        limit,
    )
}

/// True only when completed scans find no line holding the words of `text`, split at spaces and tabs, in order and in any letter case; a scan that fails, or a root Git cannot list, proves nothing and returns false.
///
/// The files are Git's rather than ripgrep's: every file Git tracks or would add under `root`, so hidden files and those named only in `.ignore` or a global ignore file are read, and tracked files under an ignored path are scanned by name.
pub fn ripgrep_rules_out_ordered_words(root: &str, text: &str) -> bool {
    // Words keep their order with anything but a line break between them: `save model` → `save(?-u:.)*model`, which matches `def save(self, model):`. Without `-u`, `.` stops at a byte that is not UTF-8.
    let pattern = text
        .split([' ', '\t'])
        .filter(|word| !word.is_empty())
        .map(escape_regex)
        .collect::<Vec<_>>()
        .join("(?-u:.)*");
    let scan: Vec<String> = [
        // A ripgrep config file could add globs that narrow the scan.
        "--no-config",
        "--quiet",
        "--ignore-case",
        // Otherwise a file holding a NUL byte is dropped whole, the lines before that byte included.
        "--text",
        "--hidden",
        "--no-ignore-dot",
        "--no-ignore-global",
        "--glob",
        "!.git",
        "-e",
        pattern.as_str(),
        "--",
    ]
    .map(String::from)
    .to_vec();
    let mut whole_tree = scan.clone();
    whole_tree.push(".".to_string());
    if !ripgrep_finds_nothing(root, &whole_tree) {
        return false;
    }
    let ignored_tracked = spawn_bounded(
        "git",
        &[
            // A repository's own Git config can name a program as its file-system monitor, which `ls-files` would run.
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ]
        .map(String::from),
        root,
    );
    if ignored_tracked.exit_code() != Some(0) {
        return false;
    }
    let file_paths: Vec<String> = ignored_tracked
        .stdout()
        .split('\0')
        .filter(|file_path| !file_path.is_empty())
        .map(String::from)
        .collect();
    let mut listed = scan;
    listed.extend(file_paths.iter().cloned());
    file_paths.is_empty() || ripgrep_finds_nothing(root, &listed)
}

/// ripgrep exits 1 only after a search that matched nothing and met no error.
fn ripgrep_finds_nothing(root: &str, args: &[String]) -> bool {
    Command::new("rg")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.code() == Some(1))
}

/// Collapses whitespace runs and cuts past 240 UTF-16 units with `...`, as in `"  if (a)\n    b();"` → `if (a) b();`.
pub fn compact_source_match_text(value: &str) -> String {
    let text = value
        .split(is_js_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if utf16_len(&text) <= SOURCE_MATCH_TEXT_LIMIT {
        return text;
    }
    let cut = utf16_slice(&text, 0, Some((SOURCE_MATCH_TEXT_LIMIT - 3) as isize));
    format!("{}...", js_trim_end(&cut))
}

fn ripgrep_exclude_args() -> Vec<String> {
    IGNORED_DIR_NAMES
        .iter()
        .flat_map(|name| ["--glob".to_string(), format!("!**/{name}/**")])
        .chain(
            ROOT_IGNORED_DIR_NAMES
                .iter()
                .flat_map(|name| ["--glob".to_string(), format!("!{name}/**")]),
        )
        .collect()
}

fn glob_args(globs: &[String]) -> Vec<String> {
    globs
        .iter()
        .flat_map(|glob| ["--glob".to_string(), glob.clone()])
        .collect()
}

/// Parses complete ripgrep JSON events from the bounded synchronous output prefix. Only exit 1 with no rows proves absence; a failed or truncated scan may still contribute usable rows.
fn bounded_json_matches(
    command: &[String],
    root: &str,
    parser: impl Fn(&Value) -> Option<SourceMatch>,
    limit: usize,
) -> Option<Vec<SourceMatch>> {
    if limit == 0 {
        return Some(vec![]);
    }
    let result = spawn_bounded(&command[0], &command[1..], root);
    let mut matches = Vec::new();
    for line in split_lines(result.stdout()) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(source_match) = parser(&event) else {
            continue;
        };
        matches.push(source_match);
        if matches.len() >= limit {
            break;
        }
    }
    if matches.is_empty() && result.exit_code() == Some(1) {
        None
    } else {
        Some(matches)
    }
}

/// ripgrep writes `path.text` and `lines.text` as strings whenever they are UTF-8, and as `bytes` otherwise, which leaves no row.
fn ripgrep_match(rg_event: &Value, engine: SourceMatchEngine) -> Option<SourceMatch> {
    if rg_event.get("type").and_then(Value::as_str) != Some("match") {
        return None;
    }
    let match_data = record_value(&rg_event["data"]);
    let path_text = nonempty_string(field(record_value(field(match_data, "path")), "text"))?;
    let line_text = nonempty_string(field(record_value(field(match_data, "lines")), "text"))?;
    let submatches = array_value(field(match_data, "submatches"));
    let first_submatch = record_value(submatches.first().unwrap_or(&Value::Null));
    let column = number_value(field(first_submatch, "start")) as usize + 1;
    Some(SourceMatch {
        engine,
        file_path: project_relative_path(path_text),
        line: number_value(field(match_data, "line_number")) as usize,
        column,
        text: compact_source_match_text(line_text),
    })
}

/// ripgrep prefixes every path with the `.` it was asked to search; rows carry project-relative paths like every other lane.
fn project_relative_path(rg_path: &str) -> String {
    rg_path.strip_prefix("./").unwrap_or(rg_path).to_string()
}

enum SpawnResult {
    /// The program could not start, as when it is missing from `PATH`.
    Unstarted,
    /// Output passed `SOURCE_SEARCH_BUFFER_LIMIT`; the child was killed and the output read so far is kept.
    BufferExceeded { stdout: String },
    /// `status` is `None` when waiting for the child failed.
    Exited {
        stdout: String,
        status: Option<ExitStatus>,
    },
}

impl SpawnResult {
    /// Empty for a program that could not start.
    fn stdout(&self) -> &str {
        match self {
            SpawnResult::Unstarted => "",
            SpawnResult::BufferExceeded { stdout } | SpawnResult::Exited { stdout, .. } => stdout,
        }
    }

    fn exit_code(&self) -> Option<i32> {
        match self {
            SpawnResult::Exited { status, .. } => status.and_then(|status| status.code()),
            SpawnResult::Unstarted | SpawnResult::BufferExceeded { .. } => None,
        }
    }
}

/// Runs `program` with a closed stdin pipe and stderr discarded, reading stdout until the child exits or the bytes read pass `SOURCE_SEARCH_BUFFER_LIMIT`, at which point the child is killed; stdout is decoded as UTF-8 with replacement characters.
fn spawn_bounded(program: &str, args: &[String], cwd: &str) -> SpawnResult {
    let spawned = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = spawned else {
        return SpawnResult::Unstarted;
    };
    drop(child.stdin.take());
    let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut exceeded = false;
    loop {
        match stdout_pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                buffer.extend_from_slice(&chunk[..count]);
                if buffer.len() > SOURCE_SEARCH_BUFFER_LIMIT {
                    exceeded = true;
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    if exceeded {
        let _ = child.kill();
    }
    drop(stdout_pipe);
    let status = child.wait().ok();
    let stdout = String::from_utf8_lossy(&buffer).into_owned();
    if exceeded {
        return SpawnResult::BufferExceeded { stdout };
    }
    SpawnResult::Exited { stdout, status }
}
