/** Checks search command handler output and backend search fallback status. */
import { spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { buildParser, commandSearch, dispatch } from "../src/codemap/commands/index.js";

const workspaceRoot = process.cwd();
let workDir: string;
let logSpy: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  process.exitCode = undefined;
  workDir = path.join(
    workspaceRoot,
    "test",
    ".work",
    `commands-search-${process.pid}-${Date.now()}`,
  );
  mkdirSync(path.join(workDir, "src"), { recursive: true });
  logSpy = vi.spyOn(console, "log").mockImplementation(() => {});
});

afterEach(() => {
  logSpy.mockRestore();
  vi.unstubAllEnvs();
  rmSync(workDir, {
    recursive: true,
    force: true,
    maxRetries: 3,
    retryDelay: 10,
  });
});

describe("search command handler", () => {
  it("keeps phrase variants independent before applying the final ranked limit", async () => {
    writeFileSync(path.join(workDir, "src", "z.ts"), "export const resolveRequest = 1;\n");
    writeFileSync(path.join(workDir, "src", "a.ts"), "export class ResolveRequest {}\n");
    writeFileSync(path.join(workDir, "src", "b.py"), "def resolve_request():\n    pass\n");

    await expect(
      commandSearch(["resolve request"], { projectRoot: workDir, limit: 1, includeTests: true }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/a.ts");
    expect(output).not.toContain("src/z.ts");
    expect(output).not.toContain("src/b.py");
  });

  it("prefers a short phrase's full spelling, falling back only without a callable match", async () => {
    writeFileSync(path.join(workDir, "src", "base.py"), "def refresh_from_db():\n    pass\n");
    writeFileSync(
      path.join(workDir, "src", "a.py"),
      "refresh_from_db = False\nread_from_cache = False\n",
    );
    writeFileSync(
      path.join(workDir, "src", "a.ts"),
      "export function sendQueue() {}\nexport function readCache() {}\n",
    );
    writeFileSync(
      path.join(workDir, "src", "z.ts"),
      "export const sendToQueue = () => {};\nexport const readFromCache = 1;\n",
    );

    for (const [phrase, expected, excluded] of [
      ["refresh from db", "def refresh_from_db", "partial candidates"],
      ["send to queue", "const sendToQueue", "function sendQueue"],
      ["read from cache", "function readCache", "const readFromCache"],
    ] as const) {
      logSpy.mockClear();
      await expect(commandSearch([phrase], { projectRoot: workDir, limit: 1 })).resolves.toBe(0);
      const output = logLines().join("\n");
      expect(output).toContain("[symbol]");
      expect(output).toContain(expected);
      expect(output).not.toContain(excluded);
    }
  });

  it("keeps a callable candidate when ripgrep yields similarly named state first", async () => {
    const sources = [
      ["src/z.ts", "export const resolveRequest = 1;"],
      ["src/a.ts", "export class ResolveRequest {}"],
    ] as const;
    for (const [file, source] of sources) {
      writeFileSync(path.join(workDir, file), `${source}\n`);
    }
    writeFileSync(path.join(workDir, "src", "b.py"), "def resolve_request():\n    pass\n");
    const events = sources
      .map(([file, source]) =>
        JSON.stringify({
          type: "match",
          data: {
            path: { text: `./${file}` },
            lines: { text: `${source}\n` },
            line_number: 1,
            submatches: [{ start: 0 }],
          },
        }),
      )
      .join("\n");
    const executable = path.join(workDir, "rg");
    writeFileSync(
      executable,
      [
        "#!/usr/bin/env node",
        "/** Emits valid case-insensitive declaration matches in the unfavorable traversal order. */",
        `if (!process.argv.some(arg => arg.includes('resolve_request'))) process.stdout.write(${JSON.stringify(`${events}\n`)});`,
      ].join("\n"),
    );
    chmodSync(executable, 0o755);
    vi.stubEnv("PATH", `${workDir}${path.delimiter}${process.env.PATH ?? ""}`);

    await expect(
      commandSearch(["resolve request"], {
        projectRoot: workDir,
        limit: 1,
        includeTests: true,
      }),
    ).resolves.toBe(0);
    expect(logLines().join("\n")).toContain("src/a.ts");
    expect(logLines().join("\n")).not.toContain("src/z.ts");
  });

  it("discovers newly added call targets on the next command", async () => {
    const args = ["node", "codemap", "search", "calls", "--project-root", workDir, "helper"];
    writeFileSync(path.join(workDir, "src", "first.ts"), "helper('before');\n");
    await expect(dispatch(buildParser(), args)).resolves.toBe(0);
    expect(logLines().join("\n")).toContain("helper('before')");

    logSpy.mockClear();
    writeFileSync(path.join(workDir, "src", "first.ts"), "const value = 1;\n");
    writeFileSync(path.join(workDir, "src", "second.py"), "helper('after')\n");
    await expect(dispatch(buildParser(), args)).resolves.toBe(0);
    const output = logLines().join("\n");
    expect(output).toContain("src/second.py");
    expect(output).toContain("helper('after')");
    expect(output).not.toContain("before");
  });

  it("infers language for call search from target files", async () => {
    writeFileSync(
      path.join(workDir, "src", "calls.ts"),
      ["helper('one');", "const value = helper('two');", "const untouched = helper;"].join("\n"),
      "utf8",
    );

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "helper",
        "src/calls.ts",
      ]),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/calls.ts:1:1: helper('one')");
    expect(output).toContain("src/calls.ts:2:15: helper('two')");
    expect(output).not.toContain("const untouched = helper;");
  });

  it("marks hidden continuation lines in structural-search output", async () => {
    writeFileSync(
      path.join(workDir, "src", "calls.ts"),
      ["const value = 'visible';", "console.log(", "  value,", ");"].join("\n"),
      "utf8",
    );

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "console.log",
        "src/calls.ts",
      ]),
    ).resolves.toBe(0);

    expect(logLines()).toEqual(["src/calls.ts:2:1: console.log( ..."]);
  });

  it("finds receiver-qualified method calls from a bare method name", async () => {
    writeFileSync(
      path.join(workDir, "src", "calls.ts"),
      [
        "class Runner {",
        "  refresh() {}",
        "  run() { this.service.refresh(); refresh(); }",
        "  service = { refresh() {} };",
        "}",
      ].join("\n"),
      "utf8",
    );

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "--json",
        "refresh",
        "src/calls.ts",
      ]),
    ).resolves.toBe(0);

    const payload = JSON.parse(logLines().join(""));
    expect(payload.total).toBe(2);
    expect(payload.matches.map((match: { text: string }) => match.text)).toEqual([
      "this.service.refresh()",
      "refresh()",
    ]);
  });

  it("keeps default call-site rows for the shared output boundary", async () => {
    writeFileSync(
      path.join(workDir, "src", "many-calls.ts"),
      Array.from({ length: 25 }, (_, index) => `helper(${index});`).join("\n"),
      "utf8",
    );

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "helper",
        "src/many-calls.ts",
      ]),
    ).resolves.toBe(0);

    const output = logLines();
    expect(output).toHaveLength(25);
    expect(output.at(-1)).toContain("helper(24)");
  });

  it("keeps call-site totals in JSON output", async () => {
    writeFileSync(
      path.join(workDir, "src", "many-calls.ts"),
      Array.from({ length: 25 }, (_, index) => `helper(${index});`).join("\n"),
      "utf8",
    );

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "--json",
        "helper",
        "src/many-calls.ts",
      ]),
    ).resolves.toBe(0);

    const payload = JSON.parse(logLines().join(""));
    expect(payload.total).toBe(25);
    expect(payload.matches).toHaveLength(25);
    expect(payload.matches[0]).toMatchObject({ engine: "ast-grep" });
  });

  it("applies one final text budget after collecting default call sites", () => {
    writeFileSync(
      path.join(workDir, "src", "many-calls.ts"),
      Array.from({ length: 1_200 }, (_, index) => `helper(${index});`).join("\n"),
      "utf8",
    );

    const result = spawnSync(
      process.execPath,
      [
        "--import",
        "tsx",
        "src/codemap/cli.ts",
        "search",
        "calls",
        "--project-root",
        workDir,
        "helper",
        "src/many-calls.ts",
      ],
      { cwd: workspaceRoot, encoding: "utf8" },
    );

    expect(result.status).toBe(0);
    expect(Buffer.byteLength(result.stdout, "utf8")).toBeLessThanOrEqual(30_000);
    expect(result.stdout).toContain("helper(20)");
    expect(result.stdout).toContain("... output truncated:");
  });

  it("shows control characters from source as escapes, leaving JSON values intact", () => {
    writeFileSync(
      path.join(workDir, "src", "calls.ts"),
      'helper("clear\u001b[2J and \u009b31m");\n',
      "utf8",
    );
    const search = (...flags: string[]) =>
      spawnSync(
        process.execPath,
        [
          "--import",
          "tsx",
          "src/codemap/cli.ts",
          "search",
          "calls",
          "--project-root",
          workDir,
          ...flags,
          "helper",
          "src/calls.ts",
        ],
        { cwd: workspaceRoot, encoding: "utf8" },
      );

    const text = search().stdout;
    expect(text).toContain("clear\\x1b[2J and \\x9b31m");
    expect(text).not.toContain("\u001b");
    expect(text).not.toContain("\u009b");

    const json = search("--json").stdout;
    expect(json).not.toContain("\u001b");
    expect(json).not.toContain("\u009b");
    expect(JSON.parse(json).matches[0].text).toContain("clear\u001b[2J and \u009b31m");
  });

  it("rejects nonpositive call-site limits", async () => {
    writeFileSync(path.join(workDir, "src", "calls.ts"), "helper('one');\n", "utf8");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "--limit",
        "0",
        "helper",
        "src/calls.ts",
      ]),
    ).resolves.toBe(2);

    expect(logLines()).toEqual(["Call-site limit must be a positive integer."]);
  });

  it("infers call-search languages for cjs, mts, and cts files", async () => {
    for (const suffix of [".cjs", ".mts", ".cts"]) {
      const relativePath = `src/module${suffix}`;
      writeFileSync(
        path.join(workDir, relativePath),
        "export const value = helper('module');\n",
        "utf8",
      );

      await expect(
        dispatch(buildParser(), [
          "node",
          "codemap",
          "search",
          "calls",
          "--project-root",
          workDir,
          "helper",
          relativePath,
        ]),
      ).resolves.toBe(0);

      expect(logLines().join("\n")).toContain("helper('module')");
      logSpy.mockClear();
    }
  });

  it("reports each match once when inferred languages share a file or target paths overlap", async () => {
    // A `.ts` beside a `.tsx`, or a `.js` beside a `.jsx`, makes both languages of the pair inferred.
    for (const suffix of ["ts", "tsx", "js", "jsx"]) {
      writeFileSync(path.join(workDir, "src", `view.${suffix}`), `helper('${suffix}');\n`, "utf8");
    }
    const lanes: Array<[lane: string, ...args: string[]]> = [
      ["calls", "helper"],
      ["match", "--pattern", "helper($ARG)"],
    ];
    for (const [lane, ...args] of lanes) {
      await expect(
        dispatch(buildParser(), [
          "node",
          "codemap",
          "search",
          lane,
          "--project-root",
          workDir,
          ...args,
          "src",
          "src/view.tsx",
        ]),
      ).resolves.toBe(0);

      expect(logLines()).toEqual([
        "src/view.ts:1:1: helper('ts')",
        "src/view.tsx:1:1: helper('tsx')",
        "src/view.js:1:1: helper('js')",
        "src/view.jsx:1:1: helper('jsx')",
      ]);
      logSpy.mockClear();
    }
  });

  it("finds Python calls without ast-grep on PATH and keeps repeated same-line calls", async () => {
    writeFileSync(
      path.join(workDir, "src", "calls.py"),
      "def helper():\n    pass\n\nhelper(); helper()\n",
      "utf8",
    );
    vi.stubEnv("PATH", "");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "--lang",
        "python",
        "helper",
        "src/calls.py",
      ]),
    ).resolves.toBe(0);

    const output = logLines();
    expect(output).toHaveLength(2);
    expect(output.every((line) => !line.includes("[regex]"))).toBe(true);
    expect(output.some((line) => line.includes("def helper"))).toBe(false);
  });

  it("accepts cwd-relative call search target paths when project root is inferred", async () => {
    const cwd = process.cwd();
    const nestedDir = path.join(workDir, "src", "nested");
    mkdirSync(nestedDir, { recursive: true });
    writeFileSync(
      path.join(nestedDir, "local.ts"),
      ["helper('one');", "const value = helper('two');", "const untouched = helper;"].join("\n"),
      "utf8",
    );

    try {
      process.chdir(nestedDir);
      await expect(
        dispatch(buildParser(), ["node", "codemap", "search", "calls", "helper", "local.ts"]),
      ).resolves.toBe(0);
    } finally {
      process.chdir(cwd);
    }

    const output = logLines().join("\n");
    expect(output).toContain("local.ts");
    expect(output).toContain("helper('one')");
    expect(output).toContain("helper('two')");
    expect(output).not.toContain("const untouched = helper;");
  });

  it("prints no matches for empty call search results", async () => {
    writeFileSync(path.join(workDir, "src", "calls.ts"), "const value = 1;\n");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "missingCall",
        "src/calls.ts",
      ]),
    ).resolves.toBe(1);

    expect(logLines()).toEqual(["No matches"]);
  });

  it("prefers an exact working-tree definition over backend semantic search", async () => {
    writeFileSync(
      path.join(workDir, "src", "app.ts"),
      "export function needle() {\n  return 'needle';\n}\n",
      "utf8",
    );

    await expect(
      commandSearch(["needle"], {
        projectRoot: workDir,
        limit: "2",
        semantic: true,
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("Search: needle");
    expect(output).toContain("\nSource matches:");
    expect(output).toContain(
      "Exact working-tree definition found; skipped backend semantic search.",
    );
    expect(output).toContain("[symbol]");
    expect(output).not.toContain("\nSemantic graph matches:");
  });

  it("does not treat a bare symbol name as a file-path query", async () => {
    writeFileSync(
      path.join(workDir, "src", "client.ts"),
      "export const unrelated = true;\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "app.ts"),
      "export function client() { return true; }\n",
      "utf8",
    );

    await expect(
      commandSearch(["client"], {
        projectRoot: workDir,
        limit: "2",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/app.ts");
    expect(output).toContain("[symbol]");
    expect(output).not.toContain("[file]");
  });

  it("shows each definition once across syntax and line evidence without losing other owners", async () => {
    writeFileSync(
      path.join(workDir, "src", "a.py"),
      "def handle_function_call(\n    name,\n):\n    return name\n",
    );
    writeFileSync(
      path.join(workDir, "src", "b.ts"),
      "export function handleFunctionCall(name: string) {\n  return name;\n}\n",
    );

    await expect(
      commandSearch(["handle function call"], { projectRoot: workDir, limit: 5 }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output.match(/\[symbol\]/g)).toHaveLength(2);
    expect(output).toContain("src/a.py:1:");
    expect(output).toContain("src/b.ts:1:");

    logSpy.mockClear();
    await commandSearch(["handle function call"], { projectRoot: workDir, limit: 2 });
    expect(logLines().join("\n")).toContain("src/a.py:1:");
    expect(logLines().join("\n")).toContain("src/b.ts:1:");
  });

  it("keeps separate same-line method definitions when their source text is identical", async () => {
    writeFileSync(
      path.join(workDir, "src", "methods.ts"),
      "class First { invoke() { return true; } } class Second { invoke() { return true; } }\n",
    );

    await expect(commandSearch(["invoke"], { projectRoot: workDir, limit: 5 })).resolves.toBe(0);

    expect(
      logLines()
        .join("\n")
        .match(/\[symbol\]/g),
    ).toHaveLength(2);
  });

  it("resolves exact symbol intent to definitions before references", async () => {
    writeFileSync(
      path.join(workDir, "src", "consumer.ts"),
      "import { AgentTarget } from './target.js';\nexport const instance = new AgentTarget();\n",
      "utf8",
    );
    writeFileSync(path.join(workDir, "src", "target.ts"), "export class AgentTarget {}\n", "utf8");

    await expect(
      commandSearch(["AgentTarget"], {
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/target.ts");
    expect(output).toContain("[symbol]");
    expect(output).not.toContain("src/consumer.ts");
  });

  it("resolves a concise phrase to a TypeScript method definition", async () => {
    mkdirSync(path.join(workDir, "src", "product", "target"), { recursive: true });
    mkdirSync(path.join(workDir, "target"), { recursive: true });
    writeFileSync(
      path.join(workDir, "src", "product", "target", "system.ts"),
      ["export class TargetSystem {", "  async createPinnedTarget() { return true; }", "}"].join(
        "\n",
      ),
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "target", "generated.ts"),
      "export function createPinnedTarget() { return false; }\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "consumer.ts"),
      "targetSystem.createPinnedTarget();\n",
      "utf8",
    );

    await expect(
      commandSearch(["create", "pinned", "target"], {
        projectRoot: workDir,
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/product/target/system.ts");
    expect(output).toContain("async createPinnedTarget()");
    expect(output).not.toContain("src/consumer.ts");
    expect(output).not.toContain("target/generated.ts");
  });

  it("resolves a qualified name to that class's member, not a same-named or nested definition", async () => {
    writeFileSync(
      path.join(workDir, "src", "stores.ts"),
      [
        "export class Cache {",
        "  save() {",
        "    return 1;",
        "  }",
        "}",
        "export class Store {",
        "  save() {",
        "    return 2;",
        "  }",
        "  load() {",
        "    const save = () => 3;",
        "    return save();",
        "  }",
        "  flush = () => 4;",
        "}",
      ].join("\n"),
    );
    writeFileSync(
      path.join(workDir, "src", "models.py"),
      ["class Store:", "    def save(self):", "        pass", "", "def save():", "    pass"].join(
        "\n",
      ),
    );
    writeFileSync(
      path.join(workDir, "src", "consumer.ts"),
      "// Store.save() persists\nstore.save();\n",
    );

    await expect(commandSearch(["Store.save"], { projectRoot: workDir })).resolves.toBe(0);

    expect(logLines().filter((line) => line.includes("[symbol]"))).toEqual([
      "  - ast-grep src/stores.ts:7:3 [symbol]",
      "  - ast-grep src/models.py:2:5 [symbol]",
    ]);
    expect(logLines().join("\n")).not.toContain("consumer.ts");

    logSpy.mockClear();
    await expect(commandSearch(["Store.flush"], { projectRoot: workDir })).resolves.toBe(0);
    expect(logLines().join("\n")).toContain("ast-grep src/stores.ts:14:3 [symbol]");
  });

  it("resolves a module-qualified name case-sensitively to that file's top-level definition", async () => {
    writeFileSync(
      path.join(workDir, "src", "transaction.py"),
      [
        "class Atomic:",
        "    def atomic(self):",
        "        pass",
        "",
        "def atomic():",
        "    return Atomic()",
      ].join("\n"),
    );
    writeFileSync(path.join(workDir, "src", "other.py"), "def atomic():\n    pass\n");

    await expect(commandSearch(["db.transaction.atomic"], { projectRoot: workDir })).resolves.toBe(
      0,
    );

    expect(logLines().filter((line) => line.includes("[symbol]"))).toEqual([
      "  - ast-grep src/transaction.py:5:1 [symbol]",
    ]);
  });

  it("reads a qualified name as a phrase when no owner defines the member", async () => {
    writeFileSync(path.join(workDir, "src", "legacy.py"), "def model_save():\n    pass\n");

    await expect(commandSearch(["model.save"], { projectRoot: workDir })).resolves.toBe(0);

    expect(logLines().join("\n")).toContain("src/legacy.py:1:1 [symbol]");
  });

  it("resolves a phrase to a constant initialized with a function, not one holding state", async () => {
    writeFileSync(path.join(workDir, "src", "state.ts"), "export const deleteSelected = 1;\n");
    writeFileSync(
      path.join(workDir, "src", "action.ts"),
      ["const deleteSelected = (", "  ids: string[],", ") => ids;"].join("\n"),
    );

    await expect(commandSearch(["delete selected"], { projectRoot: workDir })).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/action.ts:1:1 [symbol]");
    expect(output).not.toContain("src/state.ts");
  });

  it("matches a language the working tree scanner cannot parse", async () => {
    writeFileSync(path.join(workDir, "src", "run.go"), "package run\n\nfunc Run() {}\n", "utf8");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "match",
        "--project-root",
        workDir,
        "--lang",
        "go",
        "--pattern",
        "func $NAME() {}",
        "src",
      ]),
    ).resolves.toBe(0);

    expect(logLines().join("\n")).toContain("src/run.go:3:1: func Run() {}");
  });

  it("refuses call search in a language without call patterns instead of reporting no matches", async () => {
    writeFileSync(path.join(workDir, "src", "run.go"), "package run\n\nfunc Run() {}\n", "utf8");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "calls",
        "--project-root",
        workDir,
        "--lang",
        "go",
        "Run",
      ]),
    ).resolves.toBe(127);

    const output = logLines().join("\n");
    expect(output).toContain("call search has no grammar for go");
    expect(output).not.toContain("No matches");
  });

  it("searches inferred TypeScript and Python without ast-grep on PATH", async () => {
    writeFileSync(path.join(workDir, "src", "mixed.ts"), "print('typescript');\n", "utf8");
    writeFileSync(path.join(workDir, "src", "mixed.py"), "print('python')\n", "utf8");
    vi.stubEnv("PATH", "");
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      await expect(
        dispatch(buildParser(), [
          "node",
          "codemap",
          "search",
          "match",
          "--project-root",
          workDir,
          "--pattern",
          "print($A)",
          "src",
        ]),
      ).resolves.toBe(0);

      const output = logLines().join("\n");
      expect(output).toContain("src/mixed.ts");
      expect(output).toContain("src/mixed.py");
      expect(errorSpy).not.toHaveBeenCalled();
    } finally {
      errorSpy.mockRestore();
    }
  });

  it("runs a Python rule search without ast-grep on PATH", async () => {
    writeFileSync(
      path.join(workDir, "python-rule.yml"),
      ["id: python-functions", "language: python", "rule:", "  kind: function_definition"].join(
        "\n",
      ),
      "utf8",
    );
    writeFileSync(path.join(workDir, "src", "rule.py"), "def run():\n    pass\n", "utf8");
    vi.stubEnv("PATH", "");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "rule",
        "--project-root",
        workDir,
        "--rule",
        "python-rule.yml",
        "src",
      ]),
    ).resolves.toBe(0);

    expect(logLines().join("\n")).toContain("src/rule.py:1:1: def run(): ...");
  });

  it("matches a pattern that parses only through error recovery, as ast-grep run does", async () => {
    writeFileSync(path.join(workDir, "src", "save.py"), "def save(self):\n    pass\n", "utf8");

    await expect(
      dispatch(buildParser(), [
        "node",
        "codemap",
        "search",
        "match",
        "--project-root",
        workDir,
        "--lang",
        "python",
        "--pattern",
        "def save($$$)",
        "src",
      ]),
    ).resolves.toBe(0);

    expect(logLines().join("\n")).toContain("src/save.py:1:1: def save(self): ...");
  });

  it("reports ast-grep's reason for a rule it rejects instead of an empty result", async () => {
    writeFileSync(
      path.join(workDir, "rust-rule.yml"),
      [
        "id: rust-functions",
        "language: rust",
        "rule:",
        "  any:",
        "    - kind: function_definition",
      ].join("\n"),
      "utf8",
    );
    writeFileSync(path.join(workDir, "src", "rule.py"), "def run():\n    pass\n", "utf8");
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      await expect(
        dispatch(buildParser(), [
          "node",
          "codemap",
          "search",
          "rule",
          "--project-root",
          workDir,
          "--rule",
          "rust-rule.yml",
          "src",
        ]),
      ).resolves.toBe(2);

      expect(logLines()).toEqual([]);
      expect(errorSpy).toHaveBeenCalledWith(
        expect.stringContaining("Kind `function_definition` is invalid"),
      );
    } finally {
      errorSpy.mockRestore();
    }
  });

  it("rejects conflicting search lanes", async () => {
    await expect(
      commandSearch(["needle"], {
        projectRoot: workDir,
        graph: true,
        semantic: true,
      }),
    ).resolves.toBe(2);

    expect(logLines()).toEqual(["Choose only one search lane: --graph or --semantic."]);
  });

  it("rejects graph filters outside graph search", async () => {
    await expect(
      commandSearch(["needle"], {
        projectRoot: workDir,
        namePattern: "needle",
      }),
    ).resolves.toBe(2);

    expect(logLines()).toEqual(["Graph filters require --graph."]);
  });

  it("ignores browser profile data during default text search", async () => {
    mkdirSync(path.join(workDir, "user-data"), { recursive: true });
    writeFileSync(
      path.join(workDir, "user-data", "Local State"),
      '{"openclaw":"browser profile noise"}\n',
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "app.ts"),
      "export const openclawSource = 'openclaw source';\n",
      "utf8",
    );

    await expect(
      commandSearch(["openclaw"], {
        projectRoot: workDir,
        limit: "5",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/app.ts");
    expect(output).not.toContain("user-data");
    expect(output).not.toContain("Local State");
  });

  it("hides local test matches unless requested while preserving explicit test paths", async () => {
    mkdirSync(path.join(workDir, "test"), { recursive: true });
    writeFileSync(
      path.join(workDir, "src", "feature.ts"),
      "export const searchPolicyNeedle = 'production';\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "test", "feature.test.ts"),
      "export const searchPolicyNeedle = 'test';\n",
      "utf8",
    );

    await expect(
      commandSearch(["searchPolicyNeedle"], {
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    const defaultOutput = logLines().join("\n");
    expect(defaultOutput).toContain("src/feature.ts");
    expect(defaultOutput).not.toContain("test/feature.test.ts");

    logSpy.mockClear();

    await expect(
      commandSearch(["searchPolicyNeedle"], {
        includeTests: true,
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    const includedOutput = logLines().join("\n");
    expect(includedOutput).toContain("src/feature.ts");
    expect(includedOutput).toContain("test/feature.test.ts");

    logSpy.mockClear();

    await expect(
      commandSearch(["test/feature.test.ts"], {
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    expect(logLines().join("\n")).toContain("test/feature.test.ts [file]");
  });

  it("marks shortened local source excerpts", async () => {
    writeFileSync(
      path.join(workDir, "src", "long.ts"),
      `export const longSearchExcerpt = "${"source-evidence-".repeat(30)}";\n`,
      "utf8",
    );

    await expect(
      commandSearch(["longSearchExcerpt"], {
        projectRoot: workDir,
        limit: "2",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("src/long.ts");
    expect(output).toContain("...");
    expect(output).not.toContain("source-evidence-".repeat(30));
  });

  it("ranks concept matches by useful source-path affinity", async () => {
    mkdirSync(path.join(workDir, "src", "config"), { recursive: true });
    mkdirSync(path.join(workDir, "src", "talk"), { recursive: true });
    writeFileSync(
      path.join(workDir, "src", "config", "types.ts"),
      "// Select the realtime voice provider.\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "talk", "provider-registry.ts"),
      "// Registry for each realtime voice provider.\n",
      "utf8",
    );

    await expect(
      commandSearch(["realtime", "voice", "provider"], {
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output.indexOf("src/talk/provider-registry.ts")).toBeLessThan(
      output.indexOf("src/config/types.ts"),
    );
  });

  it("surfaces a concept owner path even when exact phrase matches exist elsewhere", async () => {
    mkdirSync(path.join(workDir, "src", "tools"), { recursive: true });
    writeFileSync(
      path.join(workDir, "src", "tools", "registry.ts"),
      "export const registeredTools = new Map();\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "bootstrap.ts"),
      "// Initialize the tool registry before startup.\n",
      "utf8",
    );

    await expect(
      commandSearch(["tool", "registry"], {
        projectRoot: workDir,
        limit: "5",
      }),
    ).resolves.toBe(0);

    const output = logLines();
    const ownerIndex = output.findIndex((line) => line.includes("src/tools/registry.ts"));
    expect(ownerIndex).toBeGreaterThanOrEqual(0);
    expect(output[ownerIndex]).toContain("[terms 2/2: tool, registry]");
    expect(ownerIndex).toBeLessThan(
      output.findIndex((line) => line.includes("Initialize the tool registry")),
    );
  });

  it("ranks current concept matches before deprecated matches", async () => {
    writeFileSync(
      path.join(workDir, "src", "current.ts"),
      "// Current tool calling implementation.\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "legacy.ts"),
      "// Deprecated tool calling implementation.\n",
      "utf8",
    );

    await expect(
      commandSearch(["tool", "calling"], {
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output.indexOf("src/current.ts")).toBeLessThan(output.indexOf("src/legacy.ts"));
  });

  it("ranks exact paths before suffix matches without expanding a target card", async () => {
    writeFileSync(path.join(workDir, "src", "client.ts"), "export const value = 1;\n", "utf8");
    mkdirSync(path.join(workDir, "nested", "src"), { recursive: true });
    writeFileSync(
      path.join(workDir, "nested", "src", "client.ts"),
      "export const nested = 1;\n",
      "utf8",
    );

    await expect(
      commandSearch(["src/client.ts"], {
        projectRoot: workDir,
        limit: "5",
      }),
    ).resolves.toBe(0);

    const outputLines = logLines();
    const output = outputLines.join("\n");
    expect(output).toContain("- src/client.ts [file]");
    expect(output).toContain("- nested/src/client.ts [file]");
    expect(outputLines.indexOf("  - src/client.ts [file]")).toBeLessThan(
      outputLines.indexOf("  - nested/src/client.ts [file]"),
    );
    expect(output).not.toContain("Focused target:");
  });

  it("matches Python's missing query message", async () => {
    await expect(commandSearch([], { projectRoot: workDir })).resolves.toBe(2);
    expect(logLines()).toEqual([
      "Search requires text or a search subcommand: match, calls, or rule.",
    ]);
  });

  it("prints partial fallback matches when the full phrase misses", async () => {
    writeFileSync(path.join(workDir, "package.json"), '{ "manifest": true }\n', "utf8");
    writeFileSync(path.join(workDir, "README.md"), "manifest docs\n", "utf8");
    writeFileSync(
      path.join(workDir, "src", "a-manifest.ts"),
      "export const manifest = true;\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "pdf.ts"),
      [
        "export function writeManifest() {",
        "  return 'source path';",
        "}",
        "",
        "export function matchRows() {",
        "  return 'match result rows';",
        "}",
      ].join("\n"),
      "utf8",
    );

    await expect(
      commandSearch(["where", "manifest", "matches", "saved"], {
        projectRoot: workDir,
        limit: "3",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("Search: where manifest matches saved");
    expect(output).not.toContain("\nSource matches:");
    expect(output).toContain("\nNo whole-query source match; partial candidates:");
    expect(output).toContain("[terms 2/3: manifest, match]");
    expect(output).toContain("src/pdf.ts");
    expect(output).not.toContain("src/a-manifest.ts");
    expect(output).not.toContain("package.json");
    expect(output).toContain("writeManifest");
    expect(output).toContain("matchRows");
    expect(output).not.toContain("matche,");
  });

  it("orders equally ranked partial candidates by where their terms meet", async () => {
    const filler = Array.from({ length: 30 }, (_, index) => `const filler${index} = ${index};`);
    const sources = {
      "a-scattered.ts": ["// retry", ...filler, "// backoff", ...filler, "// budget"],
      "b-loose.ts": ["// retry with backoff", ...filler, "// budget"],
      "c-scattered.ts": ["// budget", ...filler, "// retry", ...filler, "// backoff"],
      "z-owner.ts": [
        "// Retry helpers for transient failures.",
        ...filler,
        "export function backoff(attempt: number) {",
        "  return attempt * 2;",
        "}",
        "export function run(task: () => void, budget: number) {",
        "  return retry(task, backoff, budget);",
        "}",
      ],
    };
    for (const [file, lines] of Object.entries(sources)) {
      writeFileSync(path.join(workDir, "src", file), `${lines.join("\n")}\n`, "utf8");
    }

    await expect(
      commandSearch(["retry", "backoff", "budget"], {
        projectRoot: workDir,
        limit: "10",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("No whole-query source match; partial candidates:");
    expect(output.indexOf("src/z-owner.ts")).toBeLessThan(output.indexOf("src/b-loose.ts"));
    expect(output.indexOf("src/b-loose.ts")).toBeLessThan(output.indexOf("src/a-scattered.ts"));
    expect(output.indexOf("src/a-scattered.ts")).toBeLessThan(output.indexOf("src/c-scattered.ts"));
    expect(output).toContain("36:10 return retry(task, backoff, budget);");
    expect(output).not.toContain("Retry helpers for transient failures.");
  });

  it("finds source in a language the working tree cannot parse by path and by terms", async () => {
    writeFileSync(
      path.join(workDir, "src", "Motion.swift"),
      "// Reduce motion\nfunc animation() {}\n",
      "utf8",
    );
    writeFileSync(path.join(workDir, "src", "notes.py"), "# reduce noise\n", "utf8");

    await expect(
      commandSearch(["Motion.swift"], { projectRoot: workDir, limit: "10" }),
    ).resolves.toBe(0);
    expect(logLines().join("\n")).toContain("src/Motion.swift [file]");
    logSpy.mockClear();

    await expect(
      commandSearch(["reduce", "motion", "animation"], { projectRoot: workDir, limit: "10" }),
    ).resolves.toBe(0);
    const output = logLines().join("\n");
    expect(output).toContain("src/Motion.swift [terms 3/3: reduce, motion, animation]");
    expect(output).not.toContain("src/notes.py");
  });

  it.each([1, 4])("retains earlier co-occurrence among %i complete candidates", async (count) => {
    writeFileSync(
      path.join(workDir, "src", "z-owner.ts"),
      [
        "const retryBackoff = true;",
        "const retry = true;",
        "const backoff = true;",
        "const budget = 1;",
      ].join("\n"),
    );
    for (let index = 1; index < count; index += 1) {
      writeFileSync(
        path.join(workDir, "src", `a-loose-${index}.ts`),
        ["const retryBackoff = true;", "", "", "", "const budget = 1;"].join("\n"),
      );
    }

    await expect(
      commandSearch(["retry", "backoff", "budget"], { projectRoot: workDir }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("1:7 const retryBackoff = true;");
    if (count === 1) {
      expect(output).toContain("Working-tree source candidates:");
    } else {
      expect(output).toContain("No whole-query source match; partial candidates:");
      expect(output.indexOf("src/z-owner.ts")).toBeLessThan(output.indexOf("src/a-loose-1.ts"));
    }
  });

  it("preserves fallback evidence when a phrase has one meaningful term", async () => {
    writeFileSync(
      path.join(workDir, "src", "fallback-policy.ts"),
      "export const fallbackPolicy = true;\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "fallback-cache.ts"),
      "export const fallbackCache = true;\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "fallback-render.ts"),
      "export const fallbackRender = true;\n",
      "utf8",
    );

    await expect(
      commandSearch(["where", "fallback"], {
        projectRoot: workDir,
        limit: "3",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("No whole-query source match; partial candidates:");
    expect(output).toContain("src/fallback-policy.ts [terms 1/1: fallback]");
    expect(output).toContain("... 1 more candidates");
    expect(output.match(/\[terms 1\/1: fallback]/g)).toHaveLength(2);
    expect(output).not.toContain("Source matches:\n  none");
  });

  it("does not let a documentation phrase suppress implementation fallback evidence", async () => {
    writeFileSync(
      path.join(workDir, "README.md"),
      "The command approval policy is documented here.\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "approval-policy.ts"),
      "export const approvalPolicy = 'ask';\n",
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "command.ts"),
      "export const command = 'run';\n",
      "utf8",
    );

    await expect(
      commandSearch(["command", "approval", "policy"], {
        projectRoot: workDir,
        limit: "5",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("No whole-query source match; partial candidates:");
    expect(output).toContain("src/approval-policy.ts");
    expect(output).not.toContain("README.md");
  });

  it("does not treat singular words ending in s as plural variants", async () => {
    writeFileSync(path.join(workDir, "src", "registry.ts"), "export class Registry {}\n", "utf8");

    await expect(
      commandSearch(["automatic", "model", "class", "registration"], {
        projectRoot: workDir,
        limit: "5",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain("[terms 1/4: class]");
    expect(output).not.toContain(": clas]");
  });

  it("prints graph search relationships without internal edge syntax", async () => {
    writeFileSync(
      path.join(workDir, "src", "app.ts"),
      [
        "import { helper } from './helper';",
        "export function run(value: string) {",
        "  return helper(value);",
        "}",
      ].join("\n"),
      "utf8",
    );
    writeFileSync(
      path.join(workDir, "src", "helper.ts"),
      "export function helper(value: string) {\n  return value;\n}\n",
      "utf8",
    );

    await expect(
      commandSearch(["helper"], {
        graph: true,
        filePattern: "*helper*.ts",
        projectRoot: workDir,
        limit: "2",
      }),
    ).resolves.toBe(0);

    const output = logLines().join("\n");
    expect(output).toContain(
      "Graph fallback: Codebase Memory is unavailable; used working-tree relationship graph.",
    );
    expect(output).toContain("\nRelationship matches:");
    expect(output).not.toContain("src/app.ts: code file");
    expect(output).toContain("src/helper.ts: code file");
    expect(output).not.toContain("src/helper.ts: src/helper.ts:");
    expect(output).toContain("helper in src/helper.ts");
    expect(output).toContain("imported by: src/app.ts");
    expect(output).not.toContain("--imports-->");
    expect(output).not.toContain("function:src/");
  });

  it("hides graph fallback test matches unless requested", async () => {
    const testsDir = path.join(workDir, "tests");
    mkdirSync(testsDir, { recursive: true });
    writeFileSync(
      path.join(workDir, "src", "helper.ts"),
      "export function helper(value: string) {\n  return value;\n}\n",
      "utf8",
    );
    writeFileSync(
      path.join(testsDir, "helper.test.ts"),
      "export function helperSpec(value: string) {\n  return value;\n}\n",
      "utf8",
    );

    await expect(
      commandSearch(["helper"], {
        graph: true,
        projectRoot: workDir,
        limit: "5",
      }),
    ).resolves.toBe(0);

    const defaultOutput = logLines().join("\n");
    expect(defaultOutput).toContain("helper in src/helper.ts");
    expect(defaultOutput).not.toContain("tests/helper.test.ts");

    logSpy.mockClear();

    await expect(
      commandSearch(["helper"], {
        graph: true,
        projectRoot: workDir,
        limit: "5",
        includeTests: true,
      }),
    ).resolves.toBe(0);

    const includedOutput = logLines().join("\n");
    expect(includedOutput).toContain("tests/helper.test.ts");
  });
});

function logLines(): string[] {
  return logSpy.mock.calls.map((call: unknown[]) => call.join(" "));
}
