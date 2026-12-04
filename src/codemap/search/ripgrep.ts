/** Owns bounded ripgrep execution and conversion from process output to source-search rows. */
import { spawnSync } from "node:child_process";

import { arrayValue, recordValue } from "../json-utils.js";
import {
  IGNORED_DIR_NAMES,
  isTestPath,
  PYTHON_SUFFIXES,
  ROOT_IGNORED_DIR_NAMES,
  TYPESCRIPT_SUFFIXES,
  UNPARSED_SOURCE_SUFFIXES,
} from "../source/scanner/index.js";
import { escapeRegExp } from "../text-utils.js";
import type { SourceMatch } from "./source.js";

const SOURCE_MATCH_TEXT_LIMIT = 240;
const SOURCE_SEARCH_BUFFER_LIMIT = 16 * 1024 * 1024;
const SOURCE_CODE_SUFFIXES = [...PYTHON_SUFFIXES, ...TYPESCRIPT_SUFFIXES];
const SOURCE_CODE_GLOBS = SOURCE_CODE_SUFFIXES.map((suffix) => `*${suffix}`);
const IMPLEMENTATION_GLOBS = [...SOURCE_CODE_SUFFIXES, ...UNPARSED_SOURCE_SUFFIXES].map(
  (suffix) => `*${suffix}`,
);

export type RipgrepScanStatus = "complete" | "failed" | "truncated";

type JsonMatchParser = (payload: Record<string, unknown>) => SourceMatch | null;

type RipgrepMatchOptions = {
  includeTests?: boolean;
  limit: number;
};

export type RipgrepFileCollection = {
  filePaths: string[];
  scanStatus: RipgrepScanStatus;
};

/** Regex lane for common declaration forms: case-insensitive, at most two hits per file, and line-start assignments such as `name = ...` count as definitions. */
export function ripgrepDefinitionMatches(
  root: string,
  symbol: string,
  { limit, paths }: { limit: number; paths: string[] },
): SourceMatch[] {
  return streamedJsonMatches(
    [
      "rg",
      "--json",
      "--line-number",
      "--column",
      "--max-count",
      "2",
      ...definitionSearchArgs([symbol], paths),
    ],
    root,
    (event) => {
      const match = ripgrepMatch(event);
      return match === null ? null : { ...match, engine: "regex", kind: "symbol" };
    },
    { limit },
  );
}

/** Rules out all preferred spellings in one scan; a failed scan leaves the usual per-spelling search in place. */
export function ripgrepRulesOutDefinitions(
  root: string,
  symbols: string[],
  paths: string[],
): boolean {
  return ripgrepFindsNothing(root, ["--quiet", ...definitionSearchArgs(symbols, paths)]);
}

function definitionSearchArgs(symbols: string[], paths: string[]): string[] {
  const patterns = symbols.flatMap((symbol) => {
    const escaped = escapeRegExp(symbol);
    // Lines starting with a declaration or assignment can supply a definition, as in `def save(` or `save = handler`, but `obj.save()` cannot.
    const declaration =
      String.raw`^[[:space:]]*(?:export[[:space:]]+(?:default[[:space:]]+)?)?` +
      String.raw`(?:(?:abstract|async|declare)[[:space:]]+)*` +
      String.raw`(?:class|def|enum|function|interface|type|const|let|var)[[:space:]]+${escaped}\b`;
    const assignment = String.raw`^[[:space:]]*${escaped}[[:space:]]*(?::[^=]+)?=[^=]`;
    return ["-e", declaration, "-e", assignment];
  });
  return [
    "--ignore-case",
    ...SOURCE_CODE_GLOBS.flatMap((glob) => ["--glob", glob]),
    ...ripgrepExcludeArgs(),
    ...patterns,
    "--",
    ...paths,
  ];
}

/** Source files that declare a class named `owner`, or whose name is `owner` before its first dot; both match case-sensitively. */
export function ripgrepOwnerFiles(root: string, owner: string): string[] {
  const declaring = ripgrepFileList(root, [
    "--files-with-matches",
    ...SOURCE_CODE_GLOBS.flatMap((glob) => ["--glob", glob]),
    ...ripgrepExcludeArgs(),
    "-e",
    String.raw`\bclass\s+${escapeRegExp(owner)}\b`,
    ".",
  ]);
  const named = ripgrepFileList(root, [
    "--files",
    "--glob",
    `${owner}.*`,
    ...ripgrepExcludeArgs(),
    ".",
  ]).filter((filePath) => SOURCE_CODE_SUFFIXES.some((suffix) => filePath.endsWith(suffix)));
  return [...new Set([...declaring, ...named])];
}

function ripgrepFileList(root: string, args: string[]): string[] {
  const result = spawnSync("rg", args, {
    cwd: root,
    encoding: "utf8",
    maxBuffer: SOURCE_SEARCH_BUFFER_LIMIT,
  });
  return (result.stdout ?? "").split(/\r?\n/).filter(Boolean).map(projectRelativePath);
}

/** Finds all candidate file paths for one term without collecting repeated match rows. */
export function ripgrepFilesWithMatches(
  root: string,
  variants: string[],
  {
    includeTests,
    sourceOnly,
  }: {
    includeTests: boolean;
    sourceOnly: boolean;
  },
): RipgrepFileCollection {
  const command = [
    "rg",
    "--files-with-matches",
    "--fixed-strings",
    "--ignore-case",
    ...(sourceOnly ? IMPLEMENTATION_GLOBS.flatMap((glob) => ["--glob", glob]) : []),
    ...ripgrepExcludeArgs(),
    ...variants.flatMap((variant) => ["-e", variant]),
    ".",
  ];
  const result = spawnSync(command[0] ?? "", command.slice(1), {
    cwd: root,
    encoding: "utf8",
    maxBuffer: SOURCE_SEARCH_BUFFER_LIMIT,
  });
  const scanTruncated = (result.error as NodeJS.ErrnoException | undefined)?.code === "ENOBUFS";
  const scanStatus = scanTruncated
    ? "truncated"
    : result.error !== undefined ||
        result.status === null ||
        (result.status !== 0 && result.status !== 1)
      ? "failed"
      : "complete";
  if (!result.stdout) {
    return { filePaths: [], scanStatus };
  }
  const filePaths = [
    ...new Set(result.stdout.split(/\r?\n/).filter(Boolean).map(projectRelativePath)),
  ].filter((filePath) => includeTests || !isTestPath(filePath));
  return { filePaths, scanStatus };
}

/** Literal, case-insensitive matching with at most two rows per file. */
export function ripgrepMatches(
  root: string,
  searchText: string,
  options: RipgrepMatchOptions,
): SourceMatch[] {
  const includeTests = options.includeTests ?? false;
  const limit = options.limit;
  if (limit <= 0) {
    return [];
  }
  return streamedJsonMatches(
    [
      "rg",
      "--json",
      "--fixed-strings",
      "--ignore-case",
      "--line-number",
      "--column",
      "--max-count",
      "2",
      "--max-columns",
      String(SOURCE_MATCH_TEXT_LIMIT),
      ...ripgrepExcludeArgs(),
      "--",
      searchText,
      ".",
    ],
    root,
    (event) => {
      const match = ripgrepMatch(event);
      return match === null || (!includeTests && isTestPath(match.filePath)) ? null : match;
    },
    { limit },
  );
}

/**
 * True only when completed scans find no line holding the words of `text`, split at spaces and tabs, in order and in any letter case; a scan that fails, or a root Git cannot list, proves nothing and returns false.
 * The files are Git's rather than ripgrep's: every file Git tracks or would add under `root`, so hidden files and those named only in `.ignore` or a global ignore file are read, and tracked files under an ignored path are scanned by name.
 */
export function ripgrepRulesOutOrderedWords(root: string, text: string): boolean {
  // Words keep their order with anything but a line break between them: `save model` → `save(?-u:.)*model`, which matches `def save(self, model):`. Without `-u`, `.` stops at a byte that is not UTF-8.
  const pattern = text
    .split(/[ \t]+/)
    .filter(Boolean)
    .map(escapeRegExp)
    .join("(?-u:.)*");
  const scan = [
    // A ripgrep config file could add globs that narrow the scan.
    "--no-config",
    "--quiet",
    "--ignore-case",
    // Otherwise a file holding a NUL byte is dropped whole, the lines before that byte included.
    "--text",
    "--hidden",
    "--no-ignore-dot",
    "--no-ignore-global",
    "--glob",
    "!.git",
    "-e",
    pattern,
    "--",
  ];
  if (!ripgrepFindsNothing(root, [...scan, "."])) {
    return false;
  }
  const ignoredTracked = spawnSync(
    "git",
    ["ls-files", "-z", "--cached", "--ignored", "--exclude-standard"],
    { cwd: root, encoding: "utf8", maxBuffer: SOURCE_SEARCH_BUFFER_LIMIT },
  );
  if (ignoredTracked.status !== 0) {
    return false;
  }
  const filePaths = ignoredTracked.stdout.split("\0").filter(Boolean);
  return filePaths.length === 0 || ripgrepFindsNothing(root, [...scan, ...filePaths]);
}

/** ripgrep exits 1 only after a search that matched nothing and met no error. */
function ripgrepFindsNothing(root: string, args: string[]): boolean {
  return spawnSync("rg", args, { cwd: root, stdio: "ignore" }).status === 1;
}

/** Collapses whitespace runs and cuts past 240 characters with `...`, as in `"  if (a)\n    b();"` → `if (a) b();`. */
export function compactSourceMatchText(value: string): string {
  const text = value.split(/\s+/).filter(Boolean).join(" ");
  if (text.length <= SOURCE_MATCH_TEXT_LIMIT) {
    return text;
  }
  return `${text.slice(0, SOURCE_MATCH_TEXT_LIMIT - 3).trimEnd()}...`;
}

function ripgrepExcludeArgs(): string[] {
  return [
    ...[...IGNORED_DIR_NAMES].flatMap((name) => ["--glob", `!**/${name}/**`]),
    ...[...ROOT_IGNORED_DIR_NAMES].flatMap((name) => ["--glob", `!${name}/**`]),
  ];
}

/** Parses complete ripgrep JSON events from the bounded synchronous output prefix. */
function streamedJsonMatches(
  command: string[],
  root: string,
  parser: JsonMatchParser,
  { limit }: { limit: number },
): SourceMatch[] {
  if (limit <= 0) {
    return [];
  }
  const result = spawnSync(command[0] ?? "", command.slice(1), {
    cwd: root,
    encoding: "utf8",
    maxBuffer: SOURCE_SEARCH_BUFFER_LIMIT,
  });
  const scanTruncated = (result.error as NodeJS.ErrnoException | undefined)?.code === "ENOBUFS";
  if ((result.error && !scanTruncated) || !result.stdout) {
    return [];
  }
  const matches: SourceMatch[] = [];
  for (const line of result.stdout.split(/\r?\n/)) {
    if (!line.trim()) {
      continue;
    }
    let sourceMatch: SourceMatch | null = null;
    try {
      sourceMatch = parser(JSON.parse(line));
    } catch {
      sourceMatch = null;
    }
    if (sourceMatch === null) {
      continue;
    }
    matches.push(sourceMatch);
    if (matches.length >= limit) {
      break;
    }
  }
  return matches;
}

function ripgrepMatch(rgEvent: Record<string, unknown>): SourceMatch | null {
  if (rgEvent.type !== "match") {
    return null;
  }
  const matchData = recordValue(rgEvent.data);
  const pathText = recordValue(matchData.path).text;
  const lineText = recordValue(matchData.lines).text;
  if (!pathText || !lineText) {
    return null;
  }
  const submatches = arrayValue(matchData.submatches);
  const firstSubmatch = recordValue(submatches[0]);
  const column = Number(firstSubmatch.start ?? 0) + 1;
  return {
    engine: "rg",
    kind: "text",
    filePath: projectRelativePath(String(pathText)),
    line: Number(matchData.line_number ?? 0),
    column,
    text: compactSourceMatchText(String(lineText)),
  };
}

/** ripgrep prefixes every path with the `.` it was asked to search; rows carry project-relative paths like every other lane. */
function projectRelativePath(rgPath: string): string {
  return rgPath.startsWith("./") ? rgPath.slice(2) : rgPath;
}
