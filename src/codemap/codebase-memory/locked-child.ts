/** Supervisor child that `transport.ts` runs for one backend session. It drives the official async MCP client, answers one request line at a time over one backend process, and holds the project lock until that process has exited. */
import { writeFileSync, writeSync } from "node:fs";
import { createInterface } from "node:readline";

import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { ErrorCode, McpError } from "@modelcontextprotocol/sdk/types.js";

import { CODEMAP_VERSION } from "../version.js";
import { CHILD_RECOVERY_GRACE_MS, transferProjectLock } from "./cache.js";
import type { SessionReply, SessionRequest } from "./transport.js";

/** `exited` settles once the operating system has reaped the backend, and `stderr` holds what the backend wrote during the current request. */
type Connection = {
  client: Client;
  transport: StdioClientTransport;
  exited: Promise<void>;
  stderr: string;
};

const childArguments = process.argv.slice(2);
if (childArguments.length !== 4) {
  writeFileSync(2, "Invalid Codebase Memory child supervisor arguments.\n");
  process.exit(64);
}
const [command, lockPath, token, parentPidText] = childArguments as [
  string,
  string,
  string,
  string,
];
const parentPid = Number(parentPidText);
const lock = lockPath ? { path: lockPath, token } : null;
const sleepView = new Int32Array(new SharedArrayBuffer(4));
let connection: Connection | null = null;
let abortRequest: ((reason: unknown) => void) | null = null;

/** Finishes writes to inherited non-blocking pipes before this worker can exit. */
function writeAll(fd: number, value: string): void {
  const buffer = Buffer.from(value);
  let offset = 0;
  while (offset < buffer.length) {
    try {
      const written = writeSync(fd, buffer, offset, buffer.length - offset);
      if (written === 0) {
        Atomics.wait(sleepView, 0, 0, 1);
      } else {
        offset += written;
      }
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      if (code !== "EAGAIN" && code !== "EINTR") {
        throw error;
      }
      Atomics.wait(sleepView, 0, 0, 1);
    }
  }
}

/**
 * Serves requests until stdin closes, which is how the parent ends the session and also what its death looks like, so a request already running still finishes before the backend is closed.
 * Each request renews this process's claim on the lock for its own timeout, and the lock returns to the parent only after the backend has exited.
 */
async function run(): Promise<void> {
  const interrupt = () => abortRequest?.(new Error("Codebase Memory request interrupted."));
  process.on("SIGTERM", interrupt);
  process.on("SIGINT", interrupt);
  try {
    for await (const line of createInterface({ input: process.stdin })) {
      writeAll(1, `${JSON.stringify(await answer(JSON.parse(line) as SessionRequest))}\n`);
    }
  } finally {
    await disconnect();
    if (lock !== null) {
      transferProjectLock(lock, parentPid, null);
    }
  }
}

/** A failed request closes the backend, so the next request starts a fresh one. */
async function answer(request: SessionRequest): Promise<SessionReply> {
  if (
    lock !== null &&
    !transferProjectLock(
      lock,
      process.pid,
      Date.now() + request.timeoutMs + CHILD_RECOVERY_GRACE_MS,
    )
  ) {
    return { ok: false, reason: "Codebase Memory cache lock ownership was lost before launch." };
  }
  const controller = new AbortController();
  const timeout = setTimeout(
    () => controller.abort(new Error("Codebase Memory request timed out.")),
    request.timeoutMs,
  );
  abortRequest = (reason) => controller.abort(reason);
  const options = { signal: controller.signal, timeout: request.timeoutMs };
  const failures: unknown[] = [];
  let result: unknown;
  try {
    if (connection === null) {
      connection = openConnection();
      await connection.client.connect(connection.transport, options);
    } else {
      connection.stderr = "";
    }
    result = await connection.client.callTool(
      { name: request.name, arguments: request.arguments },
      undefined,
      options,
    );
  } catch (error) {
    // Read stderr only after the backend has exited: it can arrive after the stdout message that failed the call.
    const closed = await disconnect();
    failures.push(backendFailure(error, closed.stderr), ...closed.failures);
  } finally {
    clearTimeout(timeout);
    abortRequest = null;
  }
  if (
    lock !== null &&
    !transferProjectLock(lock, process.pid, Date.now() + CHILD_RECOVERY_GRACE_MS)
  ) {
    failures.push(new Error("Codebase Memory cache lock ownership was lost after launch."));
  }
  return failures.length === 0
    ? { ok: true, result }
    : {
        ok: false,
        reason: failures
          .map((failure) => (failure instanceof Error ? failure.message : String(failure)))
          .join("; "),
      };
}

function openConnection(): Connection {
  const transport = new StdioClientTransport({
    command,
    env: Object.fromEntries(
      Object.entries(process.env).filter(
        (entry): entry is [string, string] => entry[1] !== undefined,
      ),
    ),
    stderr: "pipe",
    maxBufferSize: 16 * 1024 * 1024,
  });
  const opened: Connection = {
    client: new Client({ name: "codemap", version: CODEMAP_VERSION }),
    transport,
    exited: new Promise<void>((resolve) => {
      transport.onclose = resolve;
    }),
    stderr: "",
  };
  transport.stderr?.on("data", (chunk: Buffer) => {
    opened.stderr = (opened.stderr + chunk.toString()).slice(-64 * 1024);
  });
  opened.client.onerror = (error) => abortRequest?.(error);
  return opened;
}

/** Closes the backend, if one is open, and waits for the operating system to reap it, because SDK close can return immediately after SIGKILL. */
async function disconnect(): Promise<{ stderr: string; failures: unknown[] }> {
  const closing = connection;
  connection = null;
  if (closing === null) {
    return { stderr: "", failures: [] };
  }
  const failures: unknown[] = [];
  await closing.client.close().catch((error: unknown) => {
    failures.push(error);
  });
  await closing.exited;
  return { stderr: closing.stderr, failures };
}

/**
 * Prefers the backend's last stderr line, which names the cause, over the SDK's view of the same failure: a closed connection, or a schema error for a message it cannot parse, such as the `id: null` error a backend whose daemon cannot start sends.
 *
 * Timeouts and interrupts keep their own message, which callers match to retry.
 */
function backendFailure(error: unknown, stderr: string): unknown {
  const message = error instanceof Error ? error.message : String(error);
  if (/timed out|interrupted/.test(message)) {
    return error;
  }
  const backendLine = stderr.trim().split("\n").at(-1)?.trim();
  if (backendLine) {
    return new Error(backendLine, { cause: error });
  }
  return error instanceof McpError && error.code === ErrorCode.ConnectionClosed
    ? new Error("missing tool response", { cause: error })
    : error;
}

void run().catch((error: unknown) => {
  writeAll(2, `${error instanceof Error ? error.message : String(error)}\n`);
  process.exitCode = 1;
});
