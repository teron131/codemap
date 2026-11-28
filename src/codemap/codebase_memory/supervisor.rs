//! Supervisor child that `transport` runs for one backend session: the same binary started in `SUPERVISOR_MODE`. It answers one request line at a time over one backend process and holds the project lock until that process has exited.

use std::io::{self, BufRead, BufWriter, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use super::cache::{CHILD_RECOVERY_GRACE_MS, ProjectLock, now_ms, transfer_project_lock};
use super::mcp_client::{Connection, Event, Failure, Flight};
use crate::number_utils::to_number;
use crate::text_utils::js_trim;

/// The first argument that starts this binary as a supervisor; the arguments after it are the backend command, the lock path or `""`, the lock token or `""`, and the parent's pid.
pub const SUPERVISOR_MODE: &str = "__codebase-memory-supervisor";
/// The failure a backend that closed without answering reports when its stderr names no cause; callers match it to retry.
pub const MISSING_TOOL_RESPONSE: &str = "missing tool response";

/// One tool call as the supervisor child reads it from a line of stdin.
#[derive(Serialize, Deserialize)]
pub struct SessionRequest {
    pub name: String,
    pub arguments: Map<String, Value>,
    #[serde(rename = "timeoutMs")]
    pub timeout_ms: u64,
}

/// The supervisor child's answer: the raw MCP tool result, or why the call failed.
pub enum SessionReply {
    Ok(Value),
    Failed(String),
}

impl SessionReply {
    fn into_json(self) -> Value {
        let (ok, key, value) = match self {
            Self::Ok(result) => (true, "result", result),
            Self::Failed(reason) => (false, "reason", Value::String(reason)),
        };
        Value::Object(Map::from_iter([
            ("ok".into(), Value::Bool(ok)),
            (key.into(), value),
        ]))
    }

    pub fn from_json(mut value: Value) -> Self {
        if value["ok"] == Value::Bool(true) {
            SessionReply::Ok(value["result"].take())
        } else {
            SessionReply::Failed(value["reason"].as_str().unwrap_or_default().to_string())
        }
    }
}

struct Supervisor {
    command: String,
    lock: Option<ProjectLock>,
    parent_pid: f64,
    connection: Option<Connection>,
    connections_opened: u64,
    requests_started: u64,
    events: Receiver<Event>,
    sender: Sender<Event>,
    /// The number of the request an interrupt aborts; None between requests, when interrupts are ignored.
    abort_request: Arc<Mutex<Option<u64>>>,
}

/// Runs the supervisor when this process was started in `SUPERVISOR_MODE` and returns its exit status; None for any other invocation. `main` calls it before anything else.
pub fn run_supervisor_mode() -> Option<i32> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next()? != SUPERVISOR_MODE {
        return None;
    }
    let child_arguments: Vec<String> = arguments
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let [command, lock_path, token, parent_pid_text] = child_arguments.as_slice() else {
        write_all(
            &mut io::stderr(),
            "Invalid Codebase Memory child supervisor arguments.\n",
        );
        return Some(64);
    };
    let (sender, events) = mpsc::channel();
    let mut supervisor = Supervisor {
        command: command.clone(),
        lock: (!lock_path.is_empty()).then(|| ProjectLock {
            path: lock_path.clone(),
            token: token.clone(),
        }),
        parent_pid: to_number(parent_pid_text),
        connection: None,
        connections_opened: 0,
        requests_started: 0,
        events,
        sender,
        abort_request: Arc::new(Mutex::new(None)),
    };
    Some(match supervisor.run() {
        Ok(()) => 0,
        Err(error) => {
            write_all(&mut io::stderr(), &format!("{error}\n"));
            1
        }
    })
}

/// Writes all of `text`, ignoring a failure because nothing is left to report it to.
fn write_all(stream: &mut impl Write, text: &str) {
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.flush();
}

impl Supervisor {
    /// Serves requests until stdin closes, which is how the parent ends the session and also what its death looks like, so a request already running still finishes before the backend is closed.
    ///
    /// Each request renews this process's claim on the lock for its own timeout, and the lock returns to the parent only after the backend has exited.
    fn run(&mut self) -> anyhow::Result<()> {
        let mut signals = Signals::new([SIGTERM, SIGINT])?;
        let abort_request = self.abort_request.clone();
        let sender = self.sender.clone();
        thread::spawn(move || {
            for _ in signals.forever() {
                if let Ok(slot) = abort_request.lock()
                    && let Some(request) = *slot
                {
                    let _ = sender.send(Event::Interrupted { request });
                }
            }
        });
        let served = self.serve();
        self.disconnect();
        if let Some(lock) = &self.lock {
            transfer_project_lock(lock, self.parent_pid, None);
        }
        served
    }

    fn serve(&mut self) -> anyhow::Result<()> {
        for line in io::stdin().lock().split(b'\n') {
            let request: SessionRequest = serde_json::from_slice(&line?)?;
            let reply = self.answer(&request);
            let mut stdout = BufWriter::new(io::stdout().lock());
            serde_json::to_writer(&mut stdout, &reply.into_json())?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
        Ok(())
    }

    /// A failed request closes the backend, so the next request starts a fresh one.
    fn answer(&mut self, request: &SessionRequest) -> SessionReply {
        let own_pid = f64::from(std::process::id());
        if let Some(lock) = &self.lock
            && !transfer_project_lock(
                lock,
                own_pid,
                Some(now_ms() + request.timeout_ms as f64 + CHILD_RECOVERY_GRACE_MS),
            )
        {
            return SessionReply::Failed(
                "Codebase Memory cache lock ownership was lost before launch.".to_string(),
            );
        }
        self.requests_started += 1;
        let flight = Flight {
            events: &self.events,
            request: self.requests_started,
            deadline: Instant::now() + Duration::from_millis(request.timeout_ms),
        };
        set_slot(&self.abort_request, Some(flight.request));
        let outcome = call(
            &mut self.connection,
            &mut self.connections_opened,
            &self.command,
            &self.sender,
            request,
            &flight,
        );
        set_slot(&self.abort_request, None);
        let mut failures: Vec<String> = Vec::new();
        let result = match outcome {
            Ok(result) => result,
            Err(failure) => {
                let stderr = self.disconnect();
                failures.push(backend_failure(&failure, &stderr));
                Value::Null
            }
        };
        if let Some(lock) = &self.lock
            && !transfer_project_lock(lock, own_pid, Some(now_ms() + CHILD_RECOVERY_GRACE_MS))
        {
            failures
                .push("Codebase Memory cache lock ownership was lost after launch.".to_string());
        }
        if failures.is_empty() {
            SessionReply::Ok(result)
        } else {
            SessionReply::Failed(failures.join("; "))
        }
    }

    /// Closes the backend, if one is open, and returns what it wrote to stderr once the operating system has reaped it.
    fn disconnect(&mut self) -> String {
        self.connection
            .take()
            .map(Connection::close)
            .unwrap_or_default()
    }
}

/// Opens and initializes a backend on first use, keeping it in `connection` even when initializing fails so the caller's disconnect closes it.
fn call(
    connection: &mut Option<Connection>,
    connections_opened: &mut u64,
    command: &str,
    sender: &Sender<Event>,
    request: &SessionRequest,
    flight: &Flight,
) -> Result<Value, Failure> {
    let open = match connection {
        Some(open) => {
            open.resume(flight.events)?;
            open
        }
        None => {
            *connections_opened += 1;
            let opened = connection.insert(Connection::open(
                command,
                *connections_opened,
                sender.clone(),
            )?);
            opened.connect(flight)?;
            opened
        }
    };
    open.call_tool(&request.name, &request.arguments, flight)
}

fn set_slot(slot: &Mutex<Option<u64>>, request: Option<u64>) {
    if let Ok(mut current) = slot.lock() {
        *current = request;
    }
}

/// Prefers the backend's last stderr line, which names the cause, over the client's view of the same failure: a closed connection, or a message it cannot parse, such as the `id: null` error a backend whose daemon cannot start sends.
///
/// Timeouts and interrupts keep their own message rather than the backend's stderr; a caller retries a timed-out query by matching that text.
fn backend_failure(failure: &Failure, stderr: &str) -> String {
    let message = failure.message();
    if message.contains("timed out") || message.contains("interrupted") {
        return message;
    }
    if let Some(line) = js_trim(stderr)
        .split('\n')
        .next_back()
        .map(js_trim)
        .filter(|line| !line.is_empty())
    {
        return line.to_string();
    }
    match failure {
        Failure::Closed => MISSING_TOOL_RESPONSE.to_string(),
        _ => message,
    }
}
