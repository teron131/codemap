//! The supervisor's MCP client: newline-delimited JSON-RPC over the backend's stdio for the two requests Codemap sends (`initialize`, `tools/call`), the `notifications/initialized` and `notifications/cancelled` it owes, and the backend's shutdown.
//!
//! The stdout reader answers server pings and sends replies to the supervisor alongside interrupt events, so tool calls and liveness checks can share the connection.

use std::io::{ErrorKind, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Map, Value, json};

use crate::number_utils::to_number;
use crate::text_utils::{utf16_len, utf16_slice};
use crate::version::CODEMAP_VERSION;

/// The MCP protocol version `initialize` offers; the server may answer with any of `SUPPORTED_PROTOCOL_VERSIONS`, and any other fails the connection.
const PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];
/// How long close waits after ending stdin, and again after SIGTERM, before escalating.
const CLOSE_STEP: Duration = Duration::from_secs(2);
const CLOSE_POLL: Duration = Duration::from_millis(10);
/// The most unread stdout the client buffers; a longer line fails the request in flight.
const MAX_BUFFER_SIZE: usize = 16 * 1024 * 1024;
/// The read size for both pipes; the buffer limit is checked before a whole read is added, so a line up to one read short of `MAX_BUFFER_SIZE` can already fail.
const READ_CHUNK_SIZE: usize = 64 * 1024;
/// The stderr tail kept, in UTF-16 code units.
const STDERR_TAIL_UNITS: usize = 64 * 1024;
const TIMED_OUT_REASON: &str = "Error: Codebase Memory request timed out.";
const INTERRUPTED_REASON: &str = "Error: Codebase Memory request interrupted.";

/// One request's failure before the supervisor picks the text the user sees.
#[derive(Debug)]
pub enum Failure {
    /// The request was abandoned; the reason is also sent to the backend in `notifications/cancelled`.
    Aborted(String),
    /// The backend closed stdout before answering.
    Closed,
    Rpc {
        code: i64,
        message: String,
    },
    Other(String),
}

impl Failure {
    /// The text the supervisor reports, `MCP error <code>: <message>`: an abort carries MCP's `RequestTimeout` code -32001 and a closed backend MCP's `ConnectionClosed` code -32000.
    pub fn message(&self) -> String {
        match self {
            Failure::Aborted(reason) => format!("MCP error -32001: {reason}"),
            Failure::Closed => "MCP error -32000: Connection closed".to_string(),
            Failure::Rpc { code, message } => format!("MCP error {code}: {message}"),
            Failure::Other(message) => message.clone(),
        }
    }
}

/// What the supervisor's channel carries; each event names the connection or request it belongs to, so a late event from a closed backend or a finished request is ignored.
pub enum Event {
    Reply {
        connection: u64,
        message: Result<Value, Failure>,
    },
    Overflow {
        connection: u64,
    },
    Closed {
        connection: u64,
    },
    Interrupted {
        request: u64,
    },
}

/// The request in flight: where its events arrive, its number for interrupts, and the one deadline that covers connecting and calling.
pub struct Flight<'a> {
    pub events: &'a Receiver<Event>,
    pub request: u64,
    pub deadline: Instant,
}

/// One backend process. `stderr` holds what it wrote during the current request.
pub struct Connection {
    id: u64,
    child: Child,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
    stderr: Arc<Mutex<String>>,
    stdout_reader: JoinHandle<()>,
    stderr_reader: JoinHandle<()>,
    next_request_id: u64,
}

impl Connection {
    /// Starts the backend with this process's environment and working directory.
    pub fn open(command: &str, id: u64, events: Sender<Event>) -> Result<Self, Failure> {
        let mut child = Command::new(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| Failure::Other(spawn_failure(command, &error)))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");
        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_tail = stderr.clone();
        let stdin = Arc::new(Mutex::new(child.stdin.take().expect("piped stdin")));
        // The reader can reply between calls, but must not keep stdin open when close signals EOF.
        let reply_pipe = Arc::downgrade(&stdin);
        Ok(Self {
            id,
            stdin: Some(stdin),
            child,
            stderr,
            stdout_reader: thread::spawn(move || read_messages(stdout, id, &events, reply_pipe)),
            stderr_reader: thread::spawn(move || keep_stderr_tail(stderr_pipe, &stderr_tail)),
            next_request_id: 0,
        })
    }

    pub fn connect(&mut self, flight: &Flight) -> Result<(), Failure> {
        let initialized = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "codemap", "version": CODEMAP_VERSION },
            }),
            flight,
        )?;
        let version = initialized
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
            return Err(Failure::Other(format!(
                "Server's protocol version is not supported: {version}"
            )));
        }
        self.write(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        Ok(())
    }

    pub fn call_tool(
        &mut self,
        name: &str,
        arguments: &Map<String, Value>,
        flight: &Flight,
    ) -> Result<Value, Failure> {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            flight,
        )?;
        if result
            .get("content")
            .is_some_and(|content| !content.is_array())
        {
            return Err(Failure::Other(
                "invalid tool result: content is not an array".to_string(),
            ));
        }
        Ok(result)
    }

    /// Starts a new request on a reused connection: clears the stderr tail and drops what arrived while no request was waiting, since no request is there to fail. A backend that closed meanwhile fails the request as `Not connected`.
    pub fn resume(&mut self, events: &Receiver<Event>) -> Result<(), Failure> {
        if let Ok(mut tail) = self.stderr.lock() {
            tail.clear();
        }
        let mut closed = false;
        while let Ok(event) = events.try_recv() {
            closed |= matches!(event, Event::Closed { connection } if connection == self.id);
        }
        if closed {
            return Err(Failure::Other("Not connected".to_string()));
        }
        Ok(())
    }

    /// Reaps the backend and gives its final stderr time to drain. A helper that inherited an output pipe must not hold the project lock after the backend exits.
    pub fn close(mut self) -> String {
        drop(self.stdin.take());
        if !self.wait_closed(CLOSE_STEP) && !self.exited() {
            if let Ok(pid) = i32::try_from(self.child.id()) {
                let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
            }
            if !self.wait_closed(CLOSE_STEP) && !self.exited() {
                let _ = self.child.kill();
                self.wait_closed(CLOSE_STEP);
            }
        }
        let _ = self.child.wait();
        self.stderr
            .lock()
            .map(|tail| tail.clone())
            .unwrap_or_default()
    }

    /// Sends one request and waits for its response, its deadline, or an interrupt; an abandoned request is cancelled with its reason.
    fn request(&mut self, method: &str, params: Value, flight: &Flight) -> Result<Value, Failure> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let outcome = self.await_response(id, flight);
        if let Err(Failure::Aborted(reason)) = &outcome {
            self.write(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": id, "reason": reason },
            }));
        }
        outcome
    }

    fn await_response(&self, id: u64, flight: &Flight) -> Result<Value, Failure> {
        loop {
            let wait = flight.deadline.saturating_duration_since(Instant::now());
            let event = match flight.events.recv_timeout(wait) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Failure::Aborted(TIMED_OUT_REASON.to_string()));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Failure::Closed),
            };
            match event {
                Event::Interrupted { request } if request == flight.request => {
                    return Err(Failure::Aborted(INTERRUPTED_REASON.to_string()));
                }
                Event::Reply {
                    connection,
                    message,
                } if connection == self.id => {
                    return response(id, message?);
                }
                Event::Overflow { connection } if connection == self.id => {
                    return Err(Failure::Aborted(format!(
                        "Error: ReadBuffer exceeded maximum size of {MAX_BUFFER_SIZE} bytes"
                    )));
                }
                Event::Closed { connection } if connection == self.id => {
                    return Err(Failure::Closed);
                }
                _ => {}
            }
        }
    }

    /// A write to a backend that already exited fails; the read side reports the closed connection.
    fn write(&self, message: &Value) {
        if let Some(stdin) = &self.stdin {
            write_message(stdin, message);
        }
    }

    fn wait_closed(&mut self, limit: Duration) -> bool {
        let started = Instant::now();
        loop {
            if self.exited() && self.stdout_reader.is_finished() && self.stderr_reader.is_finished()
            {
                return true;
            }
            if started.elapsed() >= limit {
                return false;
            }
            thread::sleep(CLOSE_POLL);
        }
    }

    fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

fn write_message(stdin: &Mutex<ChildStdin>, message: &Value) {
    if let Ok(mut pipe) = stdin.lock() {
        let _ = pipe.write_all(format!("{message}\n").as_bytes());
    }
}

/// Handles requests on the reader thread so a backend can check liveness even between tool calls. Notifications have no response.
fn incoming(line: &[u8], stdin: &Weak<Mutex<ChildStdin>>) -> Result<Option<Value>, Failure> {
    let line = String::from_utf8_lossy(line);
    let line = line.strip_suffix('\r').unwrap_or(&line);
    let message: Value = serde_json::from_str(line)
        .map_err(|error| Failure::Aborted(format!("SyntaxError: {error}")))?;
    let invalid = || Failure::Aborted(format!("invalid JSON-RPC message: {line}"));
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid());
    }
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Ok(Some(message));
    };
    if let Some(id) = message.get("id") {
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Err(invalid());
        }
        if let Some(pipe) = stdin.upgrade() {
            let reply = if method == "ping" {
                json!({ "jsonrpc": "2.0", "id": id, "result": {} })
            } else {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } })
            };
            write_message(&pipe, &reply);
        }
    }
    Ok(None)
}

fn response(id: u64, mut message: Value) -> Result<Value, Failure> {
    let invalid = || Failure::Aborted(format!("invalid JSON-RPC message: {message}"));
    let response_id = match message.get("id") {
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => number.as_f64(),
        Some(Value::String(text)) => Some(to_number(text)),
        _ => None,
    }
    .ok_or_else(invalid)?;
    let outcome = match (message.get("result"), message.get("error")) {
        (Some(Value::Object(_)), None) => Ok(()),
        (None, Some(Value::Object(error))) => match (
            error.get("code").and_then(Value::as_i64),
            error.get("message").and_then(Value::as_str),
        ) {
            (Some(code), Some(text)) => Err(Failure::Rpc {
                code,
                message: text.to_string(),
            }),
            _ => return Err(invalid()),
        },
        _ => return Err(invalid()),
    };
    if response_id != id as f64 {
        return Err(Failure::Aborted(format!(
            "Error: Received a response for an unknown message ID: {message}"
        )));
    }
    outcome.map(|()| message["result"].take())
}

/// `spawn <command> <errno name>`, as in `spawn codebase-memory-mcp ENOENT`, or the error's own text when it carries no OS error number.
pub fn spawn_failure(command: &str, error: &std::io::Error) -> String {
    let code = error.raw_os_error().map_or_else(
        || error.to_string(),
        |number| format!("{:?}", Errno::from_raw(number)),
    );
    format!("spawn {command} {code}")
}

/// Splits stdout into lines at each `\n`, decoding each line lossily as UTF-8: when the unread bytes would pass `MAX_BUFFER_SIZE` they are discarded with an overflow event, and end of file closes the connection.
fn read_messages(
    mut stdout: impl Read,
    connection: u64,
    events: &Sender<Event>,
    stdin: Weak<Mutex<ChildStdin>>,
) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut scanned = 0;
    let mut chunk = vec![0u8; READ_CHUNK_SIZE];
    loop {
        let read = match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if buffer.len() + read > MAX_BUFFER_SIZE {
            buffer.clear();
            scanned = 0;
            let _ = events.send(Event::Overflow { connection });
            continue;
        }
        buffer.extend_from_slice(&chunk[..read]);
        while let Some(offset) = buffer[scanned..].iter().position(|byte| *byte == b'\n') {
            let end = scanned + offset;
            if let Some(message) = incoming(&buffer[..end], &stdin).transpose() {
                let _ = events.send(Event::Reply {
                    connection,
                    message,
                });
            }
            buffer.drain(..=end);
            scanned = 0;
        }
        scanned = buffer.len();
    }
    let _ = events.send(Event::Closed { connection });
}

/// Keeps the last `STDERR_TAIL_UNITS` of the decoded text, decoding each read on its own, so a character split between two reads becomes replacement characters.
fn keep_stderr_tail(mut stderr: impl Read, tail: &Mutex<String>) {
    let mut chunk = vec![0u8; READ_CHUNK_SIZE];
    loop {
        let read = match stderr.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let Ok(mut text) = tail.lock() else {
            break;
        };
        text.push_str(&String::from_utf8_lossy(&chunk[..read]));
        if utf16_len(&text) > STDERR_TAIL_UNITS {
            *text = utf16_slice(&text, -(STDERR_TAIL_UNITS as isize), None);
        }
    }
}
