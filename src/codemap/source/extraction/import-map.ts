/** Maps each inventoried file to the inventoried files it imports, scanning each source file once and keeping the full records for reuse. */
import path from "node:path";

import {
  type FileImports,
  type FileMetrics,
  PYTHON_SUFFIXES,
  scanFiles,
  scanImports,
  TYPESCRIPT_SUFFIXES,
} from "../scanner/index.js";
import { ImportResolver } from "./import-resolver.js";
import type { InventoryEntry } from "./inventory.js";

/**
 * Import edges and operation-local source evidence reused by graph construction.
 *
 * Parsed source facts belong to this operation and never persist across commands.
 */
export type ImportMapPayload = {
  importMap: Record<string, string[]>;
  fileMetrics: Record<string, FileMetrics>;
};

/** `metricsFor` limits `fileMetrics`, and the full scan behind it, to those files, leaving every other file an imports-only scan; `importMap` is the same either way. */
export function runImportMap(
  root: string,
  files: InventoryEntry[],
  { metricsFor = null }: { metricsFor?: Set<string> | null } = {},
): ImportMapPayload {
  const paths = files.map((entry) => entry.path);
  const fileMetrics = scanByPath(
    root,
    metricsFor === null ? paths : paths.filter((relPath) => metricsFor.has(relPath)),
    scanFiles,
  );
  const imports: Record<string, FileImports | undefined> =
    metricsFor === null
      ? fileMetrics
      : {
          ...fileMetrics,
          ...scanByPath(
            root,
            paths.filter((relPath) => !metricsFor.has(relPath)),
            scanImports,
          ),
        };
  const resolver = new ImportResolver(root, new Set(paths));
  const importMap: Record<string, string[]> = {};
  for (const relPath of paths) {
    const fileImports = imports[relPath];
    importMap[relPath] = fileImports === undefined ? [] : resolver.targets(fileImports);
  }
  return { importMap, fileMetrics };
}

/** Scans the Python and TypeScript-family files among `relPaths` and keys each record by its path. */
function scanByPath<Scanned>(
  root: string,
  relPaths: string[],
  scan: (filePaths: string[], options: { displayRoot: string }) => Scanned[],
): Record<string, Scanned> {
  const sourcePaths = relPaths.filter((relPath) => {
    const suffix = path.extname(relPath);
    return PYTHON_SUFFIXES.has(suffix) || TYPESCRIPT_SUFFIXES.has(suffix);
  });
  const scanned = scan(
    sourcePaths.map((relPath) => path.join(root, relPath)),
    { displayRoot: root },
  );
  return Object.fromEntries(sourcePaths.map((relPath, index) => [relPath, scanned[index]!]));
}
