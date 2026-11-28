# Codemap

Codemap is an opinionated, token-conscious source-inspection CLI for Python and TypeScript/JavaScript, with a baseline for the other languages its tools index. It orchestrates Codebase Memory MCP, ripgrep, and ast-grep behind a compact command surface.

![Four stacked layers over Codemap's own source, each reading more than the one below: ripgrep matches exact text, ast-grep matches syntax trees, Codebase Memory MCP links calls across files into a graph, and Codemap, on top, turns all three into summary and signals. A pink thread carries the most complex function up through every layer to the first signals row.](docs/images/codemap.svg)

## Core Commands

| Command | Primary evidence | Purpose |
| --- | --- | --- |
| `summary` | Working-tree README, manifests, imports, and exports, enriched by Codebase Memory | Orientation: README purpose and outline, language mix, structural signals, most-called symbols, clusters, and the public API. |
| `search <text>` | Working-tree paths, definitions, and decisive text matches; then Codebase Memory ranked search, with local fallback | Path, concept, symbol, and text discovery. |
| `search --graph <text>` | Codebase Memory graph search, then working-tree graph fallback | Relationship-aware discovery. |
| `search --semantic <text>` | Exact working-tree definition, then Codebase Memory semantic search and working-tree fallback | Discovery across differing vocabulary, without hiding an exact definition. |
| `search calls <name>` | ast-grep | Call-shaped source matches. |
| `search match` / `search rule` | ast-grep | Structural matches in any language ast-grep supports. |
| `inspect <target>` | Codebase Memory for symbols, working tree for paths and fallback | One target and its neighborhood. |
| `signals` | Codebase Memory function metrics plus working-tree definitions | Ranked source metrics. |
| `backend ...` | Raw Codebase Memory diagnostics | Projects, status, schema, Cypher queries, and change impact. |
| `index` | Codebase Memory indexing | Explicit refresh timing and status. |

## Why Codemap

Codemap is context as code: what a command prints is the context an agent reasons from, so the selection, order, names, and limits of every result are designed rather than passed through from a tool. Coding agents are its readers, and they also develop it.

![Every function in Codebase Memory as a bar as long as its cognitive complexity. signals drops the test functions, ranks the rest by cognitive complexity, then cyclomatic, then length, and cuts the ranking at a fixed budget of rows. The rows on either side of the cut are tied, but a running total beside the ranking shows the rows the agent reads already hold most of the complexity while each unread row adds a sliver. Magnified, that head is what the agent reads, under a heading that names the order. A key explains cognitive, cyclomatic, and hidden_quadratic.](docs/images/signals.svg)

Codemap picks the evidence source for each question and shapes the result around the agent's next action:

- Filters, ranks, and deduplicates, and labels every row with its source.
- Prints compact, predictable text instead of backend payloads.
- Uses terms agents already know, such as `cyclomatic`, or plain names such as `hidden_quadratic`, never backend field names.
- States what each view selected and what it bounded, substituted, omitted, or cut.
- Falls back to local evidence when Codebase Memory is unavailable, partial, or stale.
- Refreshes the graph explicitly and writes nothing into the inspected repository.

Use direct Codebase Memory queries only when unrestricted graph exploration or backend diagnostics matter more than compact defaults.

## Install

Each release carries a ready-built binary for macOS on Apple Silicon and for Linux on x86-64 and ARM, so installing needs no Rust toolchain and no Node.js. The Linux binaries need glibc 2.35 or later, which Ubuntu 22.04 and Debian 12 have. On Windows, install WSL with Ubuntu and follow the Linux steps inside it: the backend supervisor uses Unix process and signal APIs, so Codemap does not build for Windows itself. On any other system, build from source as described at the end of this section.

| Tool | Role | Setup |
| --- | --- | --- |
| [Codebase Memory MCP](https://github.com/DeusData/codebase-memory-mcp#installation) | Relationships, architecture, semantic search, and change impact | Install the external `codebase-memory-mcp` binary, 0.12 or later |
| [ripgrep](https://github.com/BurntSushi/ripgrep#installation) | Exact-text search and fast file discovery | Install the external `rg` binary |
| [ast-grep](https://github.com/ast-grep/ast-grep#installation) | Structural search and source parsing | Built into the Codemap binary with every grammar it supports; nothing to install |

Codebase Memory runs a daemon behind a Unix socket in `/tmp/cbm-daemon-<uid>`. An agent sandbox must let commands create that directory and bind its socket, and pointing `CBM_RUNTIME_DIR` elsewhere does not get around a denied bind; otherwise `summary`, `signals`, `search`, and `inspect` answer from the working tree alone, with stderr opening on `codemap: Codebase Memory could not run`, while `backend` and `index` fail. Both give the backend's reason and, for a permission denial, the advice to rerun outside the sandbox.

Install ripgrep and Git. On macOS, where Git comes with the command line tools Homebrew needs:

```sh
brew install ripgrep
```

On Linux or WSL:

```sh
sudo apt install git ripgrep
```

Install Codebase Memory:

```sh
curl -fsSL https://raw.githubusercontent.com/DeusData/codebase-memory-mcp/main/scripts/setup.sh | bash
```

Install Codemap, and run the same lines again to update it:

```sh
mkdir -p ~/.local/bin
curl -fsSL "https://github.com/teron131/codemap/releases/latest/download/codemap-$(uname -s)-$(uname -m).tar.gz" | tar -xz -C ~/.local/bin
```

The binary lands in `~/.local/bin`, which must be on `PATH`. A `404` from `curl` means there is no release build for this system.

Verify the full setup:

```sh
codebase-memory-mcp --version
rg --version
codemap --version
codemap --help
```

Agents use the companion skill in [`skills/codemap/SKILL.md`](skills/codemap/SKILL.md) for when to run each command and how to read its output. Download it into the agent's skills directory, here Claude Code's, and again after each update:

```sh
curl -fsSL --create-dirs -o ~/.claude/skills/codemap/SKILL.md https://raw.githubusercontent.com/teron131/codemap/main/skills/codemap/SKILL.md
```

To build from source instead, on a system without a release build or to run a checkout, install a C compiler for the bundled grammars (`xcode-select --install` on macOS, `sudo apt install build-essential` on Linux) and Rust 1.100 or later:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Then, in a new shell so `cargo` is on `PATH`:

```sh
git clone https://github.com/teron131/codemap.git
cd codemap
cargo install --path . --locked
```

The first build compiles every dependency, so it is much slower than later ones. A source build installs to `~/.cargo/bin`, so keep only one of the two copies on a machine.

Pushing a version tag runs [`.github/workflows/release.yml`](.github/workflows/release.yml), which builds the release binaries, publishes them, and installs them on each system as a check.

## Output

The form of a result is part of its content. A heading names what was selected and its row fields' order, as in `## Most Called — symbol · location · share of all calls`. Rows carry their evidence source: `ast-grep`, `regex`, or `rg` for the working tree, and a `Codebase Memory ... matches:` block for the backend. Lines starting `backend:`, `coverage:`, `Fallback:`, or `hidden tests:` say what the evidence does not cover, and a closing `- ...` says more rows exist.

Every command caps its final output at about 10,000 tokens. Text keeps whole lines and reports `shown`, `total`, and `truncated` counts; JSON stays one valid value that keeps the head of every list and reports truncation on stderr. Search shows 15 matches by default; change that with `--limit`, or `--max-rows` on backend queries.

## Limits

Codemap provides syntax-level and indexed relationship evidence, not compiler-grade reachability, framework-complete data flow, or proof that a symbol is dead. Verify consequential findings with focused reads, exact search, and the repository’s tests.

Python and TypeScript/JavaScript are parsed from the working tree. Any other language Codebase Memory indexes gets a baseline from the backend alone, which `summary`, `signals`, and file inspection mark with `coverage: backend only for <languages>; working tree not parsed`: `summary` shows its language share, most-called symbols, and clusters, `signals` ranks its functions, `inspect` lists a file's definitions, and search answers from the backend, ripgrep, and the built-in ast-grep engine. That baseline has no public API, import structure, working-tree statistics, call search, or definitions in a directory inspection, and without the backend only text search and structural matches remain.

Design decisions and evaluation criteria live in [`docs/IDEAS.md`](docs/IDEAS.md).
