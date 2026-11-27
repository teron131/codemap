/** Worker thread behind `BackendSession`. The main thread is synchronous and a child process's pipes are not, so this thread owns the supervisor child, forwards one request line at a time, and wakes the main thread with each reply. */
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { workerData } from "node:worker_threads";

import type { SessionMessage, SessionReply, SessionWorkerData } from "./transport.js";

const { port, wake, childArguments, cwd, env } = workerData as SessionWorkerData;
const child = spawn(process.execPath, childArguments, { cwd, env });
const replies = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
/** Why the child is gone: its stderr, else its exit status or spawn error. */
const gone = new Promise<string>((resolve) => {
  let stderr = "";
  child.stderr.on("data", (chunk: Buffer) => {
    stderr += chunk.toString();
  });
  child.once("error", (error) => resolve(error.message));
  child.once("close", (status) => resolve(stderr.trim() || `exit ${status}`));
});
// A write to a child that already exited fails here; `gone` carries the reason to the caller.
child.stdin.on("error", () => {});

port.on("message", (message: SessionMessage) => {
  void reply(message).then((answer) => {
    port.postMessage(answer);
    Atomics.store(wake, 0, 1);
    Atomics.notify(wake, 0);
  });
});

async function reply(message: SessionMessage): Promise<SessionReply> {
  if (message === "close") {
    child.stdin.end();
    await gone;
    return { ok: true, result: null };
  }
  child.stdin.write(`${JSON.stringify(message)}\n`);
  const answer = await Promise.race([replies.next(), gone]);
  return typeof answer === "string" || answer.done === true
    ? { ok: false, reason: typeof answer === "string" ? answer : await gone }
    : (JSON.parse(answer.value) as SessionReply);
}
