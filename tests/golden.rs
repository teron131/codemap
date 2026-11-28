//! Golden regression test for the whole CLI: replays each case file in `tests/golden/cases/` against the fixture project in `tests/golden/project/` with the backend off and compares exit status, stderr, and stdout byte for byte with what the file records, first taken from the TypeScript build this binary replaced.
//!
//! A case file opens with `$ codemap <arguments>` and `exit <status>`, then holds stderr and stdout, each under a `--- <stream>, <n> bytes` line. The byte count is what delimits a stream, so output may contain anything, and a stream that does not end in a newline is followed by one that is not part of it.
//!
//! Codemap finds the project root and lists files through Git, so the fixture is copied under the Cargo target's temporary directory and committed there as its own repository, with Git's global and system config shut out on every command. Every stored fixture file, and the `dist` directory, carries a `.stored` suffix that the copy strips: it keeps the repository's formatter hook, which rewrites changed source, JSON, TOML, and YAML files by extension, from altering bytes the expected outputs depend on, keeps the fixture's own `.gitignore` from hiding fixture files from this repository, and keeps this repository's `.gitignore` from hiding the fixture's `dist/`. The absolute path of the copy reads `<project>` in expected files.
//!
//! The copy's Git config names a file-system monitor program that only leaves a marker file, and the test fails if any case ran it: a command must not start a program the inspected repository chose.
//!
//! The copy also holds `linked-out.py`, a link to a file beside the copy, so a case can check that a target leading outside the project root is refused.
//!
//! Run with `UPDATE_GOLDEN=1` to rewrite the case files from this binary instead of comparing, then read their diff before keeping it.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const STORED_SUFFIX: &str = ".stored";
const PROJECT_PLACEHOLDER: &[u8] = b"<project>";
const GIT_ISOLATION: [(&str, &str); 2] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

#[test]
fn golden() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden/project");
    materialize(&golden.join("project"), &project);
    let update = env::var_os("UPDATE_GOLDEN").is_some_and(|value| value == "1");
    let mut paths: Vec<_> = fs::read_dir(golden.join("cases"))
        .expect("read cases directory")
        .map(|entry| entry.expect("read case entry").path())
        .collect();
    paths.sort();
    let mut failures = Vec::new();
    for path in paths {
        let recorded = Case::parse(&fs::read(&path).expect("read case file"));
        let output = Command::new(env!("CARGO_BIN_EXE_codemap"))
            .args(split_args(&recorded.command))
            .current_dir(&project)
            .env("CODEMAP_CODEBASE_MEMORY", "0")
            .envs(GIT_ISOLATION)
            .stdin(Stdio::null())
            .output()
            .expect("run codemap");
        let project_path = project.as_os_str().as_encoded_bytes();
        let actual = Case {
            command: recorded.command.clone(),
            status: output
                .status
                .code()
                .map_or_else(|| output.status.to_string(), |code| code.to_string()),
            stderr: mask(&output.stderr, project_path),
            stdout: mask(&output.stdout, project_path),
        };
        if update {
            fs::write(&path, actual.render()).expect("write case file");
            continue;
        }
        let differing: Vec<&str> = [
            (
                "status",
                actual.status.as_bytes() != recorded.status.as_bytes(),
            ),
            ("stderr", actual.stderr != recorded.stderr),
            ("stdout", actual.stdout != recorded.stdout),
        ]
        .into_iter()
        .filter_map(|(part, differs)| differs.then_some(part))
        .collect();
        if !differing.is_empty() {
            failures.push(format!(
                "{}: codemap {}  [differs: {}]",
                path.file_name().expect("case file name").display(),
                recorded.command,
                differing.join(", ")
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} golden cases differ from tests/golden/cases:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        !monitor_marker().exists(),
        "a case ran the program the project's Git config names as its file-system monitor"
    );
}

#[test]
fn json_budget_counts_terminal_escapes() {
    let source = format!("first = 1\nlarge = \"{}\"\n", "\u{9b}".repeat(3500));
    let output = search_file(
        "values.py",
        &source,
        &["match", "--pattern", "$A = $B", "--json"],
    );
    assert!(output.status.success());
    assert!(output.stdout.len() <= 30_000);
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["text"], "first = 1");
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("shown=1, total=2, truncated=1")
    );
}

#[test]
fn calls_find_typed_and_optional_invocations_of_the_exact_receiver() {
    let source = "store.$ID<Result>(1);\nstore?.$ID?.(2);\nother.$ID(3);\nouter.store.$ID(4);\nstore.$ID`tagged`;\n";
    let output = search_file("calls.tsx", source, &["calls", "store.$ID"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "calls.tsx:1:1: store.$ID<Result>(1)\ncalls.tsx:2:1: store?.$ID?.(2)\n"
    );
}

fn search_file(name: &str, source: &str, args: &[&str]) -> std::process::Output {
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("search-files");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(name), source).unwrap();
    Command::new(env!("CARGO_BIN_EXE_codemap"))
        .args(["--project-root", ".", "search"])
        .args(args)
        .arg(name)
        .current_dir(project)
        .env("CODEMAP_CODEBASE_MEMORY", "0")
        .output()
        .unwrap()
}

fn monitor_marker() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden/monitor-ran")
}

struct Case {
    command: String,
    status: String,
    stderr: Vec<u8>,
    stdout: Vec<u8>,
}

impl Case {
    fn parse(file: &[u8]) -> Self {
        let (command, rest) = split_line(file);
        let (status, rest) = split_line(rest);
        let (stderr, rest) = split_stream(rest, "stderr");
        let (stdout, rest) = split_stream(rest, "stdout");
        assert!(rest.is_empty(), "bytes after the stdout section");
        Self {
            command: command
                .strip_prefix("$ codemap")
                .expect("case file opens with `$ codemap`")
                .trim_start()
                .to_owned(),
            status: status
                .strip_prefix("exit ")
                .expect("second line reads `exit <status>`")
                .to_owned(),
            stderr: stderr.to_vec(),
            stdout: stdout.to_vec(),
        }
    }

    fn render(&self) -> Vec<u8> {
        let mut file = format!("$ codemap {}\nexit {}\n", self.command, self.status).into_bytes();
        for (stream, content) in [("stderr", &self.stderr), ("stdout", &self.stdout)] {
            file.extend_from_slice(format!("--- {stream}, {} bytes\n", content.len()).as_bytes());
            file.extend_from_slice(content);
            if ends_mid_line(content) {
                file.push(b'\n');
            }
        }
        file
    }
}

fn split_line(bytes: &[u8]) -> (&str, &[u8]) {
    let end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .expect("header line ends in a newline");
    let line = str::from_utf8(&bytes[..end]).expect("header line is UTF-8");
    (line, &bytes[end + 1..])
}

fn split_stream<'a>(bytes: &'a [u8], stream: &str) -> (&'a [u8], &'a [u8]) {
    let (marker, rest) = split_line(bytes);
    let length: usize = marker
        .strip_prefix("--- ")
        .and_then(|marker| marker.strip_prefix(stream))
        .and_then(|marker| marker.strip_prefix(", "))
        .and_then(|marker| marker.strip_suffix(" bytes"))
        .and_then(|length| length.parse().ok())
        .unwrap_or_else(|| panic!("expected `--- {stream}, <n> bytes`, found `{marker}`"));
    let (content, rest) = rest.split_at(length);
    if ends_mid_line(content) {
        (
            content,
            rest.strip_prefix(b"\n")
                .expect("newline after a stream that lacks one"),
        )
    } else {
        (content, rest)
    }
}

fn ends_mid_line(content: &[u8]) -> bool {
    content.last().is_some_and(|byte| *byte != b'\n')
}

fn materialize(stored: &Path, project: &Path) {
    if project.exists() {
        fs::remove_dir_all(project).expect("remove previous golden copy");
    }
    copy_tree(stored, project);
    let outside = project.with_file_name("outside-target.py");
    fs::write(&outside, "SECRET_TOKEN = \"golden\"\n").expect("write file beside the golden copy");
    std::os::unix::fs::symlink("../outside-target.py", project.join("linked-out.py"))
        .expect("link to the file beside the golden copy");
    git(project, &["init", "-q", "-b", "main"]);
    git(project, &["add", "-A"]);
    git(
        project,
        &[
            "-c",
            "user.name=golden",
            "-c",
            "user.email=golden@example.invalid",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    );
    let marker = monitor_marker();
    if marker.exists() {
        fs::remove_file(&marker).expect("remove previous monitor marker");
    }
    // Git starts this program whenever a command of its own refreshes the index, as `git ls-files` does.
    let monitor = format!("touch '{}'; false", marker.display());
    git(project, &["config", "core.fsmonitor", &monitor]);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create golden copy directory");
    for entry in fs::read_dir(from).expect("read fixture directory") {
        let entry = entry.expect("read fixture entry");
        let name = entry
            .file_name()
            .into_string()
            .expect("fixture names are UTF-8");
        let target = to.join(name.strip_suffix(STORED_SUFFIX).unwrap_or(&name));
        if entry.file_type().expect("read fixture entry type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy fixture file");
        }
    }
}

fn git(project: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(project)
        .envs(GIT_ISOLATION)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Splits a case's arguments as a POSIX shell would if single quotes were its only quoting, so `--pattern 'return $X' src` gives `["--pattern", "return $X", "src"]`.
fn split_args(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut arg: Option<String> = None;
    let mut quoted = false;
    for c in command.chars() {
        match c {
            '\'' => {
                quoted = !quoted;
                arg.get_or_insert_default();
            }
            ' ' if !quoted => args.extend(arg.take()),
            c => arg.get_or_insert_default().push(c),
        }
    }
    args.extend(arg);
    args
}

fn mask(output: &[u8], project: &[u8]) -> Vec<u8> {
    let mut masked = Vec::with_capacity(output.len());
    let mut rest = output;
    while let Some(at) = rest
        .windows(project.len())
        .position(|window| window == project)
    {
        masked.extend_from_slice(&rest[..at]);
        masked.extend_from_slice(PROJECT_PLACEHOLDER);
        rest = &rest[at + project.len()..];
    }
    masked.extend_from_slice(rest);
    masked
}
