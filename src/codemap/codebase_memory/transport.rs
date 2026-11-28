//! Bridges synchronous feature calls to one supervised backend session and normalizes backend payloads and errors.
//!
//! The supervisor is this binary started in `SUPERVISOR_MODE`; each call writes one request line to its stdin and blocks on its stdout for the reply line.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::cache::{ProjectLock, cache_root};
use super::mcp_client::spawn_failure;
use super::supervisor::{SUPERVISOR_MODE, SessionReply, SessionRequest};
use crate::json_utils::{
    array_value, coercion_text, field, js_string, js_truthy, nonblank_string, record_value,
};
use crate::number_utils::number_to_string;
use crate::path_utils;
use crate::regex_utils::JsRegex;
use crate::text_utils::js_trim;

/// The decoded payload, or why the call failed.
pub type CodebaseMemoryToolResult = Result<Value, String>;

const DEFAULT_COMMAND: &str = "codebase-memory-mcp";
const REQUEST_TIMEOUT_MS: u64 = 8_000;
static ERROR_START: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"^(error|failed|invalid|unknown)\b", "i"));
static ERROR_PHRASE: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"\b(required|must be|not found|not indexed|unavailable)\b",
        "i",
    )
});

/// One supervisor child and, behind it, one backend process serving every call until `close`, because starting a backend costs more than most calls.
///
/// Calls block the thread. With `lock`, the child holds the lock while it serves a call and hands it back only after its backend has exited, which `close` waits for.
pub struct BackendSession {
    /// Err holds the spawn failure, which every call then reports.
    supervisor: Result<SupervisorChild, String>,
}

struct SupervisorChild {
    child: Child,
    replies: BufReader<ChildStdout>,
    /// Why the child is gone, once it is: its stderr, else its exit status.
    gone: Option<String>,
}

impl BackendSession {
    /// Fails only when this executable's path cannot be read or the cache root cannot be chosen; a supervisor that cannot start fails each call instead.
    pub fn new(lock: Option<&ProjectLock>) -> anyhow::Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(SUPERVISOR_MODE)
            .arg(backend_command())
            .arg(lock.map_or("", |lock| lock.path.as_str()))
            .arg(lock.map_or("", |lock| lock.token.as_str()))
            .arg(std::process::id().to_string())
            // Outside the project, so the backend's own watcher and auto-indexing cannot race the explicit refresh.
            .current_dir(path_utils::home_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        set_child_env(&mut command)?;
        let supervisor = match command.spawn() {
            Ok(mut child) => Ok(SupervisorChild {
                replies: BufReader::new(child.stdout.take().expect("piped stdout")),
                child,
                gone: None,
            }),
            Err(error) => Err(spawn_failure(
                &command.get_program().to_string_lossy(),
                &error,
            )),
        };
        Ok(Self { supervisor })
    }

    pub fn call_tool(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        timeout_ms: Option<u64>,
    ) -> CodebaseMemoryToolResult {
        let mut arguments = args.clone();
        // Sent with every call; tools without these parameters ignore them. The backend replies in compact text unless asked for JSON, and its byte ceiling, about 3,200 tokens by default, would cut rows that a call's own `limit` asked for; Codemap's output budget bounds what is printed.
        arguments.insert("format".to_string(), json!("json"));
        arguments.insert("max_output_tokens".to_string(), json!(1_000_000));
        let request = SessionRequest {
            name: name.to_string(),
            arguments,
            timeout_ms: timeout_ms.unwrap_or(REQUEST_TIMEOUT_MS),
        };
        let result = match self.exchange(&request) {
            SessionReply::Ok(result) => result,
            SessionReply::Failed(reason) => return Err(reason),
        };
        if let Some(error) = tool_result_error(&result) {
            return Err(error);
        }
        let mut payload = tool_payload(result);
        if let Some(error) = tool_payload_error(&payload) {
            return Err(error);
        }
        expand_tables(&mut payload);
        Ok(payload)
    }

    /// Returns once the supervisor child has exited, which it does only after its backend has.
    pub fn close(mut self) {
        if let Ok(supervisor) = &mut self.supervisor {
            drop(supervisor.child.stdin.take());
            let _ = io::copy(&mut supervisor.replies, &mut io::sink());
            supervisor.gone();
        }
    }

    /// Blocks until the supervisor child has written its reply line; the child enforces each call's timeout.
    fn exchange(&mut self, request: &SessionRequest) -> SessionReply {
        let supervisor = match &mut self.supervisor {
            Ok(supervisor) => supervisor,
            Err(reason) => return SessionReply::Failed(reason.clone()),
        };
        // A write to a child that already exited fails here; `gone` carries the reason to the caller.
        if let Some(stdin) = supervisor.child.stdin.as_mut() {
            let line = format!("{}\n", json!(request));
            let _ = stdin.write_all(line.as_bytes());
        }
        let mut line = String::new();
        match supervisor.replies.read_line(&mut line) {
            Ok(read) if read > 0 => match serde_json::from_str::<Value>(&line) {
                Ok(reply) => SessionReply::from_json(reply),
                Err(error) => SessionReply::Failed(error.to_string()),
            },
            _ => SessionReply::Failed(supervisor.gone()),
        }
    }
}

impl SupervisorChild {
    /// Waits for the child to exit and reads why: its trimmed stderr, else `exit <status>`, with `null` for a signal.
    fn gone(&mut self) -> String {
        if let Some(reason) = &self.gone {
            return reason.clone();
        }
        let mut stderr = Vec::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            let _ = pipe.read_to_end(&mut stderr);
        }
        let status = self
            .child
            .wait()
            .ok()
            .and_then(|status| status.code())
            .map_or_else(|| "null".to_string(), |code| code.to_string());
        let text = String::from_utf8_lossy(&stderr);
        let reason = match js_trim(&text) {
            "" => format!("exit {status}"),
            trimmed => trimmed.to_string(),
        };
        self.gone = Some(reason.clone());
        reason
    }
}

/// A symbol's own name, the segment after the last dot of its backend qualified name: `pkg.mod.Client.run` → `run`.
pub fn symbol_name(qualified_name: &str) -> &str {
    qualified_name
        .rfind('.')
        .map_or(qualified_name, |index| &qualified_name[index + 1..])
}

/// A backend row's `path:start-end`, as in `src/app.ts:12-30`: the end is left out when it equals the start, and either line when the row lacks it.
pub fn line_location(file_path: &str, start_line: Option<f64>, end_line: Option<f64>) -> String {
    let start = start_line.map_or(String::new(), |line| format!(":{}", number_to_string(line)));
    let end = match end_line {
        Some(line) if end_line != start_line => format!("-{}", number_to_string(line)),
        _ => String::new(),
    };
    format!("{file_path}{start}{end}")
}

/// Expands the backend's compact tables into records at any depth: an object with `cols` drops it, and its `rows`, or the rows of its `groups`, become records keyed by column.
///
/// Grouped rows also take their group's other fields, such as `file`, and a `qn` joining the group's `qn_prefix` and the row's `name` with a dot, while `qn_rule` is dropped, so `{cols: ["name"], groups: [{qn_prefix: "pkg.mod", file: "mod.ts", rows: [["run"]]}]}` → `{rows: [{name: "run", file: "mod.ts", qn: "pkg.mod.run"}]}`. Query results name their columns `columns` and pass through unchanged.
fn expand_tables(value: &mut Value) {
    let record = match value {
        Value::Array(items) => {
            items.iter_mut().for_each(expand_tables);
            return;
        }
        Value::Object(record) => record,
        _ => return,
    };
    record.values_mut().for_each(expand_tables);
    let columns: Vec<String> = match record.get("cols") {
        Some(Value::Array(cols)) => cols.iter().map(js_string).collect(),
        _ => return,
    };
    record.shift_remove("cols");
    let rows = record.shift_remove("rows");
    let groups = record.shift_remove("groups");
    record.shift_remove("qn_rule");
    let table_rows: Vec<Value> = match groups {
        None => array_value(&rows.unwrap_or_default())
            .iter()
            .map(|row| Value::Object(row_record(&columns, array_value(row))))
            .collect(),
        Some(groups) => array_value(&groups)
            .iter()
            .flat_map(|group| {
                let mut group_fields = record_value(group).clone();
                let prefix = group_fields.shift_remove("qn_prefix").unwrap_or_default();
                let group_rows = group_fields.shift_remove("rows").unwrap_or_default();
                array_value(&group_rows)
                    .iter()
                    .map(|row| {
                        let mut fields = row_record(&columns, array_value(row));
                        let name = coercion_text(field(&fields, "name"));
                        for (key, item) in &group_fields {
                            fields.insert(key.clone(), item.clone());
                        }
                        let qn = if js_truthy(&prefix) {
                            format!("{}.{name}", js_string(&prefix))
                        } else {
                            name
                        };
                        fields.insert("qn".to_string(), Value::String(qn));
                        Value::Object(fields)
                    })
                    .collect::<Vec<_>>()
            })
            .collect(),
    };
    record.insert("rows".to_string(), Value::Array(table_rows));
}

/// A column past the last cell is left out rather than set to null, which also removes a value an earlier column of the same name set.
pub(super) fn row_record<S: AsRef<str>>(columns: &[S], cells: &[Value]) -> Map<String, Value> {
    let mut fields = Map::new();
    for (index, column) in columns.iter().enumerate() {
        let column = column.as_ref();
        match cells.get(index) {
            Some(cell) => fields.insert(column.to_string(), cell.clone()),
            None => fields.shift_remove(column),
        };
    }
    fields
}

/// Resolves path-shaped command overrides before moving the child away from the project cwd.
fn backend_command() -> String {
    let command = std::env::var_os("CODEMAP_CODEBASE_MEMORY_COMMAND").map_or_else(
        || DEFAULT_COMMAND.to_string(),
        |value| value.to_string_lossy().into_owned(),
    );
    if command.contains('/') || command.contains('\\') {
        path_utils::resolve(&[&command])
    } else {
        command
    }
}

/// Pins `CBM_CACHE_DIR` to the cache root chosen here, so the backend shares the lock's cache even after a fallback, and drops the launcher's `_` and `CODEMAP_*` variables.
fn set_child_env(command: &mut Command) -> anyhow::Result<()> {
    command.env("CBM_CACHE_DIR", cache_root()?);
    command.env_remove("_");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("CODEMAP_") {
            command.env_remove(key);
        }
    }
    Ok(())
}

/// Prefers structured MCP output, then the first text block that decodes as JSON; a lone undecodable text block comes back as a string and anything else as the raw result.
fn tool_payload(mut result: Value) -> Value {
    if result["structuredContent"].is_object() {
        return result["structuredContent"].take();
    }
    let record = record_value(&result);
    let texts = tool_text_blocks(record);
    for text in &texts {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            return parsed;
        }
    }
    match texts.as_slice() {
        [text] => Value::String(text.to_string()),
        _ => result,
    }
}

fn tool_result_error(result: &Value) -> Option<String> {
    let record = record_value(result);
    if record.get("isError") != Some(&Value::Bool(true)) {
        return None;
    }
    Some(
        tool_text_blocks(record)
            .first()
            .map_or_else(|| "tool error".to_string(), |text| text.to_string()),
    )
}

fn tool_text_blocks(result: &Map<String, Value>) -> Vec<&str> {
    array_value(field(result, "content"))
        .iter()
        .filter_map(|item| nonblank_string(field(record_value(item), "text")))
        .collect()
}

/// Catches failures that arrive without `isError`: plain error text or an `error` field.
fn tool_payload_error(value: &Value) -> Option<String> {
    if let Value::String(text) = value
        && is_error_text(text)
    {
        return Some(text.clone());
    }
    match record_value(value).get("error") {
        Some(Value::String(error)) if !error.is_empty() => Some(error.clone()),
        _ => None,
    }
}

/// Keyword heuristic: text opening with `error`, `failed`, `invalid`, or `unknown`, or holding a phrase such as `not found` or `not indexed`, reads as a failure, as `Project not indexed` does, so non-JSON success text with such a phrase does too.
fn is_error_text(value: &str) -> bool {
    ERROR_START.test(value) || ERROR_PHRASE.test(value)
}
