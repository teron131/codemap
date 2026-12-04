/** Runs ast-grep in batches and dispatches matches to the language scanners, retaining file metrics rather than matches from previous batches. */
import { readFileSync } from "node:fs";
import path from "node:path";

import { type AstGrepMatch, type AstGrepRule, scanSyntaxChunks } from "../../ast-grep.js";
import { PYTHON_SUFFIXES, TYPESCRIPT_SUFFIXES } from "./constants.js";
import { relativePath } from "./discovery.js";
import { createFileMetrics, type FileImports, type FileMetrics } from "./metrics.js";
import { PYTHON_IMPORT_RULES, PYTHON_SCAN_RULES, pythonFileMetrics } from "./python.js";
import {
  MAX_FULL_SCAN_BYTES,
  TYPESCRIPT_IMPORT_RULES,
  TYPESCRIPT_SCAN_RULES,
  TYPESCRIPT_SURFACE_RULES,
  typescriptFileMetrics,
} from "./typescript.js";

/** One record per path, in order. Unsupported suffixes and unreadable files return empty metrics rather than failing, so callers can walk a mixed tree without pre-filtering by language. */
export function scanFiles(
  filePaths: string[],
  { displayRoot }: { displayRoot: string },
): FileMetrics[] {
  return scan(filePaths, displayRoot, [...PYTHON_SCAN_RULES, ...TYPESCRIPT_SCAN_RULES], {
    sparseMatches: false,
  });
}

/** `scanFiles` for a caller that reads only imports: the same import facts per path, from the few rules that match them, so a whole tree costs a fraction of its full scan. */
export function scanImports(
  filePaths: string[],
  { displayRoot }: { displayRoot: string },
): FileImports[] {
  return scan(filePaths, displayRoot, [...PYTHON_IMPORT_RULES, ...TYPESCRIPT_IMPORT_RULES], {
    sparseMatches: true,
  });
}

export function scanFile(filePath: string, { displayRoot }: { displayRoot: string }): FileMetrics {
  return scanFiles([filePath], { displayRoot })[0]!;
}

function scan(
  filePaths: string[],
  displayRoot: string,
  rules: AstGrepRule[],
  { sparseMatches }: { sparseMatches: boolean },
): FileMetrics[] {
  const sources = new Map<string, string>();
  const fullScan: string[] = [];
  const surfaceScan: string[] = [];
  for (const filePath of filePaths) {
    const suffix = path.extname(filePath);
    const python = PYTHON_SUFFIXES.has(suffix);
    if (!python && !TYPESCRIPT_SUFFIXES.has(suffix)) {
      continue;
    }
    let source: string;
    try {
      source = readFileSync(filePath, "utf8");
    } catch {
      continue;
    }
    sources.set(filePath, source);
    const surface = !python && Buffer.byteLength(source, "utf8") > MAX_FULL_SCAN_BYTES;
    (surface ? surfaceScan : fullScan).push(filePath);
  }
  const fileMetrics = (filePath: string, matches: AstGrepMatch[]): FileMetrics => {
    const input = {
      relPath: relativePath(filePath, { displayRoot }),
      source: sources.get(filePath)!,
      matches,
    };
    return PYTHON_SUFFIXES.has(path.extname(filePath))
      ? pythonFileMetrics(filePath, input)
      : typescriptFileMetrics(filePath, input);
  };
  const metricsByPath = new Map<string, FileMetrics>();
  for (const [files, fileRules, options] of [
    [fullScan, rules, { sparseMatches }],
    [surfaceScan, TYPESCRIPT_SURFACE_RULES, {}],
  ] as const) {
    for (const chunk of scanSyntaxChunks(files, fileRules, options)) {
      for (const [filePath, matches] of chunk) {
        metricsByPath.set(filePath, fileMetrics(filePath, matches));
      }
    }
  }
  return filePaths.map((filePath) => {
    const record = metricsByPath.get(filePath);
    if (record !== undefined) {
      return record;
    }
    return sources.has(filePath)
      ? fileMetrics(filePath, [])
      : createFileMetrics({
          path: filePath,
          relPath: relativePath(filePath, { displayRoot }),
          suffix: path.extname(filePath),
        });
  });
}
