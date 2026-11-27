/** Builds the commander program and runs it with stdout captured, so the output policy applies once to the whole output. */
import { Command, CommanderError } from "commander";

import { codebaseMemoryOutage } from "../codebase-memory/index.js";
import { CODEMAP_VERSION } from "../version.js";
import { addBackendParsers, addIndexParser, backendReasonLines } from "./backend.js";
import { addInspectParser } from "./inspect.js";
import { PROJECT_ROOT_HELP } from "./options.js";
import { applyOutputPolicy, escapeTerminalControls } from "./output.js";
import { addSearchParser } from "./search.js";
import { addSignalsParser } from "./signals.js";
import { addSummaryParser } from "./summary.js";

const COMMAND_NAMES = new Set(["backend", "index", "inspect", "search", "signals", "summary"]);
// Commands that answer from the working tree when the backend cannot run; `backend` and `index` report its failure themselves.
const FALLBACK_COMMAND_NAMES = new Set(["inspect", "search", "signals", "summary"]);

/** Uses `exitOverride`, so usage errors and `--help` throw `CommanderError` for `dispatch` to map instead of exiting the process. */
export function buildParser(): Command {
  const program = new Command();
  program
    .name("codemap")
    .description("Command-line parser and command dispatch for Codemap.")
    .version(CODEMAP_VERSION)
    .addHelpCommand(false)
    .enablePositionalOptions()
    .exitOverride()
    .option("--project-root <path>", PROJECT_ROOT_HELP);

  addSummaryParser(program);
  addSignalsParser(program);
  addSearchParser(program);
  addInspectParser(program);
  addBackendParsers(program);
  addIndexParser(program);
  for (const command of program.commands) {
    if (FALLBACK_COMMAND_NAMES.has(command.name())) {
      command.hook("postAction", printOutageNotice);
    }
  }
  return program;
}

/** Maps usage errors to exit code 2 and thrown errors to 1 with the message on stderr; otherwise returns the `process.exitCode` the command set. */
export async function dispatch(program: Command, argv: string[]): Promise<number> {
  try {
    await program.parseAsync(argv);
    return Number(process.exitCode ?? 0);
  } catch (error) {
    if (error instanceof CommanderError) {
      return error.exitCode === 0 ? 0 : 2;
    }
    if (error instanceof Error) {
      console.error(error.message);
      return 1;
    }
    throw error;
  }
}

/** Buffers everything written to stdout during dispatch, then writes it once through `applyOutputPolicy`; budget notices go to stderr, which passes through as it is written with its control characters escaped. */
export async function main(argv: string[] = process.argv): Promise<number> {
  const chunks: Buffer[] = [];
  const stdoutWrite = process.stdout.write;
  const writeStdout = stdoutWrite.bind(process.stdout);
  process.stdout.write = ((
    chunk: string | Uint8Array,
    encodingOrCallback?: BufferEncoding | (() => void),
    callback?: () => void,
  ): boolean => {
    const encoding = typeof encodingOrCallback === "string" ? encodingOrCallback : undefined;
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk, encoding) : Buffer.from(chunk));
    const done = typeof encodingOrCallback === "function" ? encodingOrCallback : callback;
    done?.();
    return true;
  }) as typeof process.stdout.write;
  const stderrWrite = process.stderr.write;
  const writeStderr = stderrWrite.bind(process.stderr);
  process.stderr.write = ((
    chunk: string | Uint8Array,
    encodingOrCallback?: BufferEncoding | (() => void),
    callback?: () => void,
  ): boolean => {
    const text = typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
    const done = typeof encodingOrCallback === "function" ? encodingOrCallback : callback;
    return writeStderr(escapeTerminalControls(text), done);
  }) as typeof process.stderr.write;

  let exitCode: number;
  try {
    exitCode = await dispatch(buildParser(), normalizedArgv(argv));
  } finally {
    process.stdout.write = stdoutWrite;
    process.stderr.write = stderrWrite;
  }

  const bounded = applyOutputPolicy(Buffer.concat(chunks).toString("utf8"));
  if (bounded.output) {
    writeStdout(bounded.output);
  }
  if (bounded.notice) {
    process.stderr.write(`${bounded.notice}\n`);
  }
  return exitCode;
}

/** Sets `process.exitCode` rather than calling `process.exit`, so buffered stdout can drain before the process ends. */
export function run(): void {
  void main(process.argv).then((exitCode) => {
    if (exitCode !== 0) {
      process.exitCode = exitCode;
    }
  });
}

/** Runs after the action and before `main` writes the buffered answer, so the notice opens the output: a fallback answer otherwise reads as complete, and in a command sandbox every answer falls back. */
function printOutageNotice(): void {
  const reason = codebaseMemoryOutage();
  if (reason !== null) {
    const lines = [
      "codemap: Codebase Memory could not run, so nothing below comes from it.",
      ...backendReasonLines(reason),
    ];
    process.stderr.write(`${lines.join("\n")}\n`);
  }
}

/** Restores the script placeholder some launchers omit: `[node, "search", "x"]` → `[node, "codemap", "search", "x"]`. */
function normalizedArgv(argv: string[]): string[] {
  const firstArgument = argv[1];
  if (
    firstArgument !== undefined &&
    (COMMAND_NAMES.has(firstArgument) || firstArgument.startsWith("-"))
  ) {
    return [argv[0] ?? "node", "codemap", ...argv.slice(1)];
  }
  return argv;
}
