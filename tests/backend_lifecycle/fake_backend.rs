//! Fake Codebase Memory backend: the lifecycle test's own executable, started by Codemap's supervisor with `SCENARIO` set. It speaks only the newline-delimited JSON-RPC that Codemap uses, `initialize` and `tools/call`, and appends what it does to the file named by `LOG`, one event per line: `pid <pid>` at start, `start <operation> <tool>` and `end <operation> <tool>` around each tool call, and `eof <lock files>` when stdin closes and `exit <lock files>` just before exiting, each naming the comma-separated lock files present in the cache's lock directory at that moment.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// `healthy`, `silent` (reads every request and answers none), or `crash` (answers `initialize`, then exits on its first tool call with `CRASH_MESSAGE` on stderr).
pub const SCENARIO: &str = "FAKE_CODEBASE_MEMORY_SCENARIO";
pub const LOG: &str = "FAKE_CODEBASE_MEMORY_LOG";
/// The project root `list_projects` reports, so Codemap's refresh deletes it before indexing as it does against the real backend.
pub const ROOT: &str = "FAKE_CODEBASE_MEMORY_ROOT";
/// The operation name tool-call events carry, so cases can tell two commands' calls apart in one log.
pub const OPERATION: &str = "FAKE_CODEBASE_MEMORY_OPERATION";
pub const INDEX_DELAY_MS: &str = "FAKE_CODEBASE_MEMORY_INDEX_DELAY_MS";
pub const QUERY_DELAY_MS: &str = "FAKE_CODEBASE_MEMORY_QUERY_DELAY_MS";
pub const CRASH_MESSAGE: &str = "fake backend crashed mid-call";
pub const LOCK_DIRECTORY: &str = "codemap-locks";
const PROJECT: &str = "fake-project";
/// Long enough that a supervisor releasing the lock without waiting for this process to exit has done so before the lock files are listed again, and well inside the two seconds Codemap waits before sending SIGTERM; on a machine too loaded for that, the `eof` listing still stands.
const EXIT_LINGER: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
enum Scenario {
    Healthy,
    Silent,
    Crash,
}

/// Serves requests until stdin closes and returns the exit status.
pub fn serve(scenario: &str) -> i32 {
    let scenario = match scenario {
        "healthy" => Scenario::Healthy,
        "silent" => Scenario::Silent,
        "crash" => Scenario::Crash,
        other => panic!("unknown fake backend scenario {other}"),
    };
    append_event(&format!("pid {}", process::id()));
    let mut lines = io::stdin().lock().lines();
    while let Some(line) = lines.next() {
        let line = line.expect("read a request line");
        let message: Value =
            serde_json::from_str(&line).expect("Codemap writes one JSON-RPC message per line");
        // Notifications carry no id and get no answer.
        let Some(id) = message.get("id") else {
            continue;
        };
        let result = match (scenario, message["method"].as_str()) {
            (Scenario::Silent, _) => continue,
            (_, Some("initialize")) => json!({
                "protocolVersion": "2024-11-05",
                "serverInfo": { "name": "fake-codebase-memory-mcp", "version": "0.0.0" },
                "capabilities": { "tools": {} },
            }),
            (Scenario::Crash, Some("tools/call")) => {
                eprintln!("{CRASH_MESSAGE}");
                process::exit(1);
            }
            (Scenario::Healthy, Some("tools/call")) => {
                if message["params"]["name"] == "get_graph_schema" {
                    check_client_replies(&mut lines);
                }
                tool_result(&message["params"])
            }
            _ => continue,
        };
        let mut stdout = io::stdout().lock();
        writeln!(
            stdout,
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        )
        .and_then(|()| stdout.flush())
        .expect("answer Codemap");
    }
    append_event(&format!("eof {}", held_locks().join(",")));
    thread::sleep(EXIT_LINGER);
    append_event(&format!("exit {}", held_locks().join(",")));
    0
}

/// Hold the schema response until the client answers server-initiated requests on the same connection.
fn check_client_replies(lines: &mut impl Iterator<Item = io::Result<String>>) {
    for (method, id, expected) in [
        (
            "ping",
            json!("heartbeat"),
            json!({"jsonrpc": "2.0", "id": "heartbeat", "result": {}}),
        ),
        (
            "unsupported",
            json!(1),
            json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": "Method not found"}}),
        ),
    ] {
        let mut stdout = io::stdout().lock();
        writeln!(
            stdout,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method})
        )
        .unwrap();
        stdout.flush().unwrap();
        let reply = lines
            .next()
            .expect("client replied before disconnecting")
            .expect("read reply");
        assert_eq!(
            serde_json::from_str::<Value>(&reply).expect("JSON reply"),
            expected
        );
    }
}

fn tool_result(params: &Value) -> Value {
    let tool = params["name"].as_str().unwrap_or_default();
    let operation = env::var(OPERATION).unwrap_or_else(|_| "-".to_string());
    append_event(&format!("start {operation} {tool}"));
    let delay = match tool {
        "index_repository" => delay_from(INDEX_DELAY_MS),
        "get_graph_schema" => delay_from(QUERY_DELAY_MS),
        _ => Duration::ZERO,
    };
    thread::sleep(delay);
    append_event(&format!("end {operation} {tool}"));
    let payload = match tool {
        "list_projects" => json!({
            "projects": [{ "name": PROJECT, "root_path": env::var(ROOT).expect("ROOT is set") }],
            "has_more": false,
        }),
        "delete_project" => json!({ "project": PROJECT, "status": "deleted" }),
        "index_repository" => json!({
            "project": PROJECT,
            "nodes": 12,
            "edges": 34,
            "skipped_count": 0,
            "status": "ready",
        }),
        "get_graph_schema" => json!({
            "node_labels": [{ "label": "Function", "count": 7 }],
            "edge_types": [{ "type": "CALLS", "count": 9 }],
        }),
        _ => json!({}),
    };
    json!({ "content": [{ "type": "text", "text": payload.to_string() }] })
}

fn delay_from(variable: &str) -> Duration {
    env::var(variable).map_or(Duration::ZERO, |ms| {
        Duration::from_millis(ms.parse().expect("delays are whole milliseconds"))
    })
}

/// Codemap's supervisor pins `CBM_CACHE_DIR` to the cache root it chose, so the lock directory is found the same way Codemap finds it.
fn held_locks() -> Vec<String> {
    let cache =
        PathBuf::from(env::var_os("CBM_CACHE_DIR").expect("the supervisor sets CBM_CACHE_DIR"));
    let mut locks: Vec<String> = fs::read_dir(cache.join(LOCK_DIRECTORY))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter(|name| name.ends_with(".lock"))
                .collect()
        })
        .unwrap_or_default();
    locks.sort();
    locks
}

/// Each event is one `write` to a file opened for appending, so events from two backends sharing a log do not interleave within a line.
fn append_event(event: &str) {
    let path = env::var_os(LOG).expect("LOG is set");
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(format!("{event}\n").as_bytes()))
        .expect("append to the fake backend log");
}
