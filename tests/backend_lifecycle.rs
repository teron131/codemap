//! Lifecycle test for how Codemap behaves around its Codebase Memory backend process and the cross-process project lock, run against a fake backend. The cases cover a healthy answer served by one backend process; the lock held until the backend has exited and removed afterwards; recovery of a dead owner's lock; waiting on a live owner and serializing concurrent commands; the lock passing to the supervisor when the command is killed mid-call; the working-tree fallback with its outage notice when the backend never answers, crashes mid-call, or does not exist, while `backend` and `index` fail; and refusal of a temporary cache directory others can write.
//!
//! The test runs without libtest (`harness = false` in `Cargo.toml`) because this executable is also the fake backend: Codemap starts it as `CODEMAP_CODEBASE_MEMORY_COMMAND`, and the scenario variable, which reaches the backend because Codemap strips only `CODEMAP_*` variables from its environment, switches it into that role. Each case gets its own Git project and cache directory under the Cargo target's temporary directory. Expected values come from the TypeScript build this binary replaced.

#[path = "backend_lifecycle/fake_backend.rs"]
mod fake_backend;

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::panic;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::unistd::{Pid, getuid};
use sha2::{Digest, Sha256};

use fake_backend::{
    CRASH_MESSAGE, INDEX_DELAY_MS, LOCK_DIRECTORY, LOG, OPERATION, QUERY_DELAY_MS, ROOT, SCENARIO,
};

const GIT_ISOLATION: [(&str, &str); 2] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];
/// Far beyond Codemap's own 8-second request timeout plus its backend shutdown, so only a hang fails a case on a loaded machine.
const RUN_DEADLINE: Duration = Duration::from_secs(180);
const WAIT_DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);
const OUTAGE_NOTICE: &str =
    "codemap: Codebase Memory could not run, so nothing below comes from it.";
const SCHEMA_LINES: [&str; 3] = [
    "Codebase Memory schema: 1 node labels, 1 edge types",
    "- node: Function (7)",
    "- edge: CALLS (9)",
];
const REFRESH_AND_SCHEMA_TOOLS: [&str; 4] = [
    "list_projects",
    "delete_project",
    "index_repository",
    "get_graph_schema",
];

/// Each case under its function's name, the name the run prints and filters on.
macro_rules! cases {
    ($($case:ident),* $(,)?) => {
        [$((stringify!($case), $case as fn())),*]
    };
}

const CASES: [(&str, fn()); 10] = cases![
    healthy_backend_answers_every_call_from_one_process,
    lock_is_held_until_the_backend_exits_and_removed_after,
    dead_owners_lock_is_recovered,
    live_owners_lock_makes_the_command_wait_for_its_release,
    concurrent_commands_on_one_project_run_one_after_the_other,
    killed_command_leaves_the_lock_with_its_supervisor_until_the_backend_exits,
    silent_backend_times_out_to_the_fallback_with_its_notice,
    backend_crashing_mid_call_takes_the_fallback_with_its_notice,
    missing_backend_command_takes_the_fallback_with_its_notice,
    temporary_cache_writable_by_others_is_refused,
];

fn main() {
    if let Ok(scenario) = env::var(SCENARIO) {
        process::exit(fake_backend::serve(&scenario));
    }
    // Like libtest, `cargo test --test backend_lifecycle -- <filter>` runs only the cases whose names contain the filter.
    let filter = env::args().nth(1).unwrap_or_default();
    let started = Instant::now();
    let mut ran = 0;
    let mut failed = Vec::new();
    for (name, case) in CASES.into_iter().filter(|(name, _)| name.contains(&filter)) {
        ran += 1;
        println!("case {name} ...");
        let case_started = Instant::now();
        let outcome = panic::catch_unwind(case);
        let verdict = if outcome.is_ok() { "ok" } else { "FAILED" };
        println!("case {name} {verdict} in {:.1?}", case_started.elapsed());
        if outcome.is_err() {
            failed.push(name);
        }
    }
    println!("{ran} cases in {:.1?}", started.elapsed());
    if !failed.is_empty() {
        eprintln!(
            "{} backend lifecycle cases failed:\n{}",
            failed.len(),
            failed.join("\n")
        );
        process::exit(1);
    }
}

fn healthy_backend_answers_every_call_from_one_process() {
    let case = Case::new("healthy");
    let output = case
        .start("schema", case.codemap(&["backend", "schema"], "healthy"))
        .finish();

    output.assert_status(0);
    for line in SCHEMA_LINES {
        output.assert_stdout_contains(line);
    }
    assert!(
        !output.stderr.contains(OUTAGE_NOTICE),
        "unexpected outage notice:\n{}",
        output.stderr
    );
    assert_eq!(
        case.backend_pids().len(),
        1,
        "backend processes started:\n{}",
        case.log()
    );
    assert_eq!(case.tools_started("-"), REFRESH_AND_SCHEMA_TOOLS);
}

fn lock_is_held_until_the_backend_exits_and_removed_after() {
    let case = Case::new("lock_held");
    let output = case
        .start("schema", case.codemap(&["backend", "schema"], "healthy"))
        .finish();

    output.assert_status(0);
    let lock = case.lock_path();
    let lock_name = lock
        .file_name()
        .and_then(|name| name.to_str())
        .expect("lock name");
    let events = case.events();
    let observed: Vec<&str> = events
        .iter()
        .filter_map(|event| {
            event
                .strip_prefix("eof ")
                .or_else(|| event.strip_prefix("exit "))
        })
        .collect();
    assert!(
        !observed.is_empty() && observed.iter().all(|locks| *locks == lock_name),
        "the backend saw other lock files than {lock_name} while exiting:\n{}",
        case.log()
    );
    assert!(
        !lock.exists(),
        "the lock outlived the command: {}",
        lock.display()
    );
    case.assert_backends_reaped();
}

fn dead_owners_lock_is_recovered() {
    let case = Case::new("stale_lock");
    let mut finished = Command::new("true").spawn().expect("run true");
    finished.wait().expect("wait for true");
    write_lock(&case.lock_path(), finished.id(), "dead-owner");

    let output = case
        .start("schema", case.codemap(&["backend", "schema"], "healthy"))
        .finish();

    output.assert_status(0);
    output.assert_stdout_contains(SCHEMA_LINES[0]);
    assert!(!case.lock_path().exists(), "the lock outlived the command");
}

fn live_owners_lock_makes_the_command_wait_for_its_release() {
    let case = Case::new("live_lock");
    write_lock(&case.lock_path(), process::id(), "live-owner");
    let mut running = case.start("schema", case.codemap(&["backend", "schema"], "healthy"));

    let watched_until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < watched_until {
        assert!(
            running.is_running(),
            "the command finished while a live process owned the lock"
        );
        assert_eq!(
            case.events(),
            Vec::<String>::new(),
            "the backend started while a live process owned the lock"
        );
        thread::sleep(POLL);
    }
    fs::remove_file(case.lock_path()).expect("release the live owner's lock");
    let output = running.finish();

    output.assert_status(0);
    output.assert_stdout_contains(SCHEMA_LINES[0]);
    assert!(!case.lock_path().exists(), "the lock outlived the command");
}

fn concurrent_commands_on_one_project_run_one_after_the_other() {
    let case = Case::new("concurrent");
    let start = |operation: &str| {
        let mut command = case.codemap(&["backend", "schema"], "healthy");
        command
            .env(OPERATION, operation)
            .env(INDEX_DELAY_MS, "100")
            .env(QUERY_DELAY_MS, "200");
        case.start(operation, command)
    };
    let (first, second) = (start("first"), start("second"));
    let outputs = [first.finish(), second.finish()];

    for output in &outputs {
        output.assert_status(0);
        output.assert_stdout_contains("Codebase Memory schema");
    }
    let events = case.events();
    let mut operation_order: Vec<&str> = events
        .iter()
        .filter_map(|event| event.strip_prefix("start ")?.split(' ').next())
        .collect();
    operation_order.dedup();
    operation_order.sort_unstable();
    assert_eq!(
        operation_order,
        ["first", "second"],
        "operations interleaved:\n{}",
        case.log()
    );
    for operation in ["first", "second"] {
        assert_eq!(case.tools_started(operation), REFRESH_AND_SCHEMA_TOOLS);
    }
}

fn killed_command_leaves_the_lock_with_its_supervisor_until_the_backend_exits() {
    let case = Case::new("orphan");
    let mut command = case.codemap(&["backend", "schema"], "healthy");
    command
        .env(OPERATION, "orphan")
        .env(INDEX_DELAY_MS, "100")
        .env(QUERY_DELAY_MS, "3000");
    let mut orphan = case.start("orphan", command);
    wait_until("the orphan's schema query to start", || {
        case.events()
            .iter()
            .any(|event| event == "start orphan get_graph_schema")
    });
    orphan.child.kill().expect("kill the command mid-call");
    orphan.child.wait().expect("reap the killed command");

    let mut command = case.codemap(&["backend", "schema"], "healthy");
    command.env(OPERATION, "successor");
    let output = case.start("successor", command).finish();

    output.assert_status(0);
    let events = case.events();
    let orphan_end = events
        .iter()
        .position(|event| event == "end orphan get_graph_schema");
    let successor_start = events
        .iter()
        .position(|event| event.starts_with("start successor "));
    assert!(
        orphan_end.is_some() && successor_start > orphan_end,
        "the successor's backend calls began before the orphan's finished:\n{}",
        case.log()
    );
    assert!(
        !case.lock_path().exists(),
        "the lock outlived both commands"
    );
    case.assert_backends_reaped();
}

fn silent_backend_times_out_to_the_fallback_with_its_notice() {
    let case = Case::new("silent");
    case.assert_fallback_surface(|command| command, "silent", "timed out");
}

fn backend_crashing_mid_call_takes_the_fallback_with_its_notice() {
    let case = Case::new("crash");
    case.assert_fallback_surface(|command| command, "crash", CRASH_MESSAGE);
}

fn missing_backend_command_takes_the_fallback_with_its_notice() {
    let case = Case::new("missing");
    let missing = case.dir.join("missing-backend");
    case.assert_fallback_surface(
        |command| command.env("CODEMAP_CODEBASE_MEMORY_COMMAND", &missing),
        "healthy",
        "ENOENT",
    );
}

fn temporary_cache_writable_by_others_is_refused() {
    let case = Case::new("unsafe_cache");
    // A file where the user cache directory belongs makes the user cache unwritable, which sends Codemap to its temporary cache.
    let home = case.dir.join("home");
    fs::create_dir_all(&home).expect("create home");
    fs::write(home.join(".cache"), "").expect("block the user cache");
    let tmp = case.dir.join("tmp");
    let temporary_cache = tmp.join(format!("codemap-{}-codebase-memory-mcp", getuid()));
    fs::create_dir_all(&temporary_cache).expect("create the temporary cache");
    fs::set_permissions(&temporary_cache, fs::Permissions::from_mode(0o777))
        .expect("open the temporary cache to others");
    let mut command = case.codemap(&["backend", "status"], "healthy");
    command
        .env_remove("CBM_CACHE_DIR")
        .env("HOME", &home)
        .env("TMPDIR", &tmp);

    let output = case.start("status", command).finish();

    output.assert_status(1);
    let refusal = format!(
        "Codebase Memory's temporary cache {} belongs to another user or is writable by others; remove it or set CBM_CACHE_DIR.",
        temporary_cache.display()
    );
    assert!(
        output.stderr.contains(&refusal),
        "stderr lacks the refusal:\n{}",
        output.stderr
    );
    assert_eq!(case.backend_pids(), Vec::<i32>::new(), "a backend started");
    assert!(
        !temporary_cache.join(LOCK_DIRECTORY).exists(),
        "Codemap wrote into the unsafe cache"
    );
}

/// One case's directory: a Git project with one source file, the fake backend's log, the default cache, and each command's captured output.
struct Case {
    dir: PathBuf,
    project: PathBuf,
}

impl Case {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("backend_lifecycle")
            .join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("remove the previous case directory");
        }
        let project = dir.join("project");
        fs::create_dir_all(project.join("src")).expect("create the project");
        fs::write(project.join("src/needle.ts"), "export const needle = 1;\n")
            .expect("write the project source");
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["add", "-A"]);
        git(
            &project,
            &[
                "-c",
                "user.name=lifecycle",
                "-c",
                "user.email=lifecycle@example.invalid",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        let project = fs::canonicalize(project).expect("canonicalize the project");
        Self { dir, project }
    }

    fn codemap(&self, args: &[&str], scenario: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codemap"));
        command
            .args(args)
            .current_dir(&self.project)
            .envs(GIT_ISOLATION)
            .env("CODEMAP_CODEBASE_MEMORY", "1")
            .env(
                "CODEMAP_CODEBASE_MEMORY_COMMAND",
                env::current_exe().expect("locate this executable"),
            )
            .env("CBM_CACHE_DIR", self.dir.join("cache"))
            .env(SCENARIO, scenario)
            .env(LOG, self.dir.join("backend.log"))
            .env(ROOT, &self.project)
            .stdin(Stdio::null());
        command
    }

    /// Captures output in files under the case directory, so a waiting command can never block on a full pipe.
    fn start(&self, label: &str, mut command: Command) -> Running {
        let stdout = self.dir.join(format!("{label}.stdout"));
        let stderr = self.dir.join(format!("{label}.stderr"));
        command
            .stdout(fs::File::create(&stdout).expect("create stdout capture"))
            .stderr(fs::File::create(&stderr).expect("create stderr capture"));
        Running {
            child: command.spawn().expect("start codemap"),
            stdout,
            stderr,
        }
    }

    /// Where Codemap keeps this project's lock: the SHA-256 of the canonical project root under the cache's lock directory.
    fn lock_path(&self) -> PathBuf {
        let digest = Sha256::digest(self.project.as_os_str().as_encoded_bytes());
        let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        self.dir
            .join("cache")
            .join(LOCK_DIRECTORY)
            .join(format!("{hash}.lock"))
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("backend.log")).unwrap_or_default()
    }

    fn events(&self) -> Vec<String> {
        self.log().lines().map(str::to_string).collect()
    }

    fn backend_pids(&self) -> Vec<i32> {
        self.events()
            .iter()
            .filter_map(|event| event.strip_prefix("pid "))
            .map(|pid| pid.parse().expect("pids are numbers"))
            .collect()
    }

    fn tools_started(&self, operation: &str) -> Vec<String> {
        let prefix = format!("start {operation} ");
        self.events()
            .iter()
            .filter_map(|event| event.strip_prefix(&prefix))
            .map(str::to_string)
            .collect()
    }

    /// `kill(pid, 0)` still finds a zombie, so ESRCH also proves the supervisor reaped its backend.
    fn assert_backends_reaped(&self) {
        for pid in self.backend_pids() {
            assert_eq!(
                kill(Pid::from_raw(pid), None),
                Err(Errno::ESRCH),
                "backend {pid} is still running or unreaped"
            );
        }
    }

    /// Runs every command that uses the backend at once, each with its own cache so their locks do not serialize them, and checks that the four answering commands fall back with the outage notice while `backend status` and `index` fail with the reason.
    fn assert_fallback_surface(
        &self,
        configure: impl Fn(&mut Command) -> &mut Command,
        scenario: &str,
        reason: &str,
    ) {
        // Each command with the text its stdout must hold; empty where any working-tree answer will do.
        let fallback_commands: [(&[&str], &str); 4] = [
            (&["summary"], ""),
            (&["signals", "all"], ""),
            (
                &["search", "--graph", "needle"],
                "Graph fallback: Codebase Memory is unavailable",
            ),
            (&["inspect", "needle"], ""),
        ];
        let failing_commands: [(&[&str], &str); 2] = [
            (
                &["backend", "status"],
                "Could not read Codebase Memory status.",
            ),
            (&["index"], "Could not refresh Codebase Memory."),
        ];
        let start = |index: usize, args: &[&str]| {
            let mut command = self.codemap(args, scenario);
            command.env("CBM_CACHE_DIR", self.dir.join(format!("cache-{index}")));
            configure(&mut command);
            self.start(&format!("command-{index}"), command)
        };
        let fallbacks: Vec<Running> = fallback_commands
            .iter()
            .enumerate()
            .map(|(index, (args, _))| start(index, args))
            .collect();
        let failures: Vec<Running> = failing_commands
            .iter()
            .enumerate()
            .map(|(index, (args, _))| start(fallback_commands.len() + index, args))
            .collect();

        let mut problems = Vec::new();
        for ((args, answer), running) in fallback_commands.iter().zip(fallbacks) {
            let output = running.finish();
            if output.status != Some(0)
                || !output.stderr.contains(OUTAGE_NOTICE)
                || !output.stderr.contains(reason)
                || output.stdout.is_empty()
                || !output.stdout.contains(answer)
            {
                problems.push(format!("{}: {output}", args.join(" ")));
            }
        }
        for ((args, summary), running) in failing_commands.iter().zip(failures) {
            let output = running.finish();
            let reason_line = output
                .stdout
                .lines()
                .find(|line| line.starts_with("reason: "));
            if output.status != Some(1)
                || !output.stdout.contains(summary)
                || !reason_line.is_some_and(|line| line.contains(reason))
                || output.stderr.contains(OUTAGE_NOTICE)
            {
                problems.push(format!("{}: {output}", args.join(" ")));
            }
        }
        assert!(
            problems.is_empty(),
            "commands that did not fall back as expected:\n{}",
            problems.join("\n")
        );
        for index in 0..fallback_commands.len() + failing_commands.len() {
            let locks = self.dir.join(format!("cache-{index}")).join(LOCK_DIRECTORY);
            let held = fs::read_dir(&locks)
                .map(|entries| entries.count())
                .unwrap_or(0);
            assert_eq!(
                held,
                0,
                "a lock outlived its command in {}",
                locks.display()
            );
        }
        self.assert_backends_reaped();
    }
}

/// A started command; dropping it kills the command if it is still running, so a failed case leaves no process behind it.
struct Running {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Running {
    fn is_running(&mut self) -> bool {
        self.child.try_wait().expect("poll codemap").is_none()
    }

    fn finish(mut self) -> Output {
        let deadline = Instant::now() + RUN_DEADLINE;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("poll codemap") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "codemap ran past {RUN_DEADLINE:?}"
            );
            thread::sleep(POLL);
        };
        Output {
            status: status.code(),
            stdout: fs::read_to_string(&self.stdout).expect("read stdout capture"),
            stderr: fs::read_to_string(&self.stderr).expect("read stderr capture"),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// `status` is None when a signal ended the command.
struct Output {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn assert_status(&self, status: i32) {
        assert_eq!(self.status, Some(status), "unexpected exit status: {self}");
    }

    fn assert_stdout_contains(&self, text: &str) {
        assert!(self.stdout.contains(text), "stdout lacks {text:?}: {self}");
    }
}

impl std::fmt::Display for Output {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            formatter,
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.status, self.stdout, self.stderr
        )
    }
}

/// The lock file as Codemap writes it, owned by `pid` with no recovery deadline.
fn write_lock(path: &Path, pid: u32, token: &str) {
    fs::create_dir_all(path.parent().expect("the lock has a directory"))
        .expect("create the lock directory");
    let owner = serde_json::json!({ "pid": pid, "token": token, "recoverAfter": null });
    fs::write(path, owner.to_string()).expect("write the lock");
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT_DEADLINE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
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
