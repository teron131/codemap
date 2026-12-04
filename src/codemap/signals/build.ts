/** Computes the requested working-tree signals from one source scan and owns which files and declarations earn documentation previews. */
import path from "node:path";

import {
  collectReports,
  DOCSTRING_SUFFIXES,
  docstringPreview,
  type FileReport,
  type FunctionReport,
} from "../source/docstrings/index.js";
import {
  type FileMetrics,
  PYTHON_SUFFIXES,
  relativePath,
  scanFiles,
  TYPESCRIPT_SUFFIXES,
} from "../source/scanner/index.js";
import { compareText } from "../text-utils.js";
import {
  fileProfileRow,
  rankSignalFocusFiles,
  topInheritanceHubs,
  topLocalImportHubs,
} from "./file-profile.js";
import { functionLengthsByLanguage } from "./function-lengths.js";
import type {
  DocstringSignals,
  FileProfileRow,
  FunctionLengthSection,
  SignalLanguage,
  SignalRow,
  UsageSection,
} from "./schema.js";
import { buildUsageSection } from "./usage.js";

/** A section is absent when it was not requested. */
export type SignalSections = {
  relationships?: SignalRow;
  usage?: UsageSection;
  functionLengths?: Record<SignalLanguage, FunctionLengthSection>;
  fileProfiles?: FileProfileRow[];
  docstringSignals?: DocstringSignals;
};

export type SignalSectionName = keyof SignalSections;

const DOCSTRING_SIGNAL_FILE_LIMIT = 3;
const DOCSTRING_SIGNAL_FUNCTION_LIMIT = 6;

const LIKELY_MAIN_FUNCTION_NAMES = new Set([
  "main",
  "run",
  "start",
  "serve",
  "cli",
  "app",
  "create_app",
  "build_app",
  "invoke",
  "execute",
  "handler",
]);

const LIKELY_MAIN_FUNCTION_PREFIXES = [
  "build_",
  "create_",
  "load_",
  "fetch_",
  "resolve_",
  "get_",
  "display_",
] as const;

export function buildSignalSections(
  root: string,
  { names, files }: { names: SignalSectionName[]; files: string[] },
): SignalSections {
  const selected = new Set(names);
  const scannedFiles = scanFiles(files, { displayRoot: root });
  const needsProfiles =
    selected.has("relationships") ||
    selected.has("fileProfiles") ||
    selected.has("docstringSignals");
  const fileProfileRows = needsProfiles
    ? scannedFiles
        .map(fileProfileRow)
        .sort((left, right) => right.total - left.total || compareText(left.file, right.file))
    : [];
  const entrypoints = new Set(
    scannedFiles.filter((metrics) => metrics.entrypointHint).map((metrics) => metrics.relPath),
  );
  const sections: SignalSections = {};
  if (selected.has("relationships")) {
    sections.relationships = buildRelationshipsSection(
      files.map((filePath) => relativePath(filePath, { displayRoot: root })),
      scannedFiles,
      fileProfileRows,
      entrypoints,
    );
  }
  if (selected.has("docstringSignals")) {
    sections.docstringSignals = buildDocstringSignalSection(
      root,
      rankSignalFocusFiles(fileProfileRows, { entrypoints }).filter((filePath) =>
        DOCSTRING_SUFFIXES.has(path.extname(filePath)),
      ),
    );
  }
  if (selected.has("fileProfiles")) {
    sections.fileProfiles = fileProfileRows;
  }
  if (selected.has("usage")) {
    sections.usage = buildUsageSection(files, scannedFiles);
  }
  if (selected.has("functionLengths")) {
    sections.functionLengths = functionLengthsByLanguage(scannedFiles);
  }
  return sections;
}

function buildRelationshipsSection(
  displayFiles: string[],
  scannedFiles: FileMetrics[],
  fileProfileRows: FileProfileRow[],
  entrypoints: Set<string>,
): SignalRow {
  // Only `importsLocal` needs the language split: `extends` is counted in TypeScript files alone and `inherits` in Python files alone.
  const typescriptFiles = scannedFiles.filter((metrics) => TYPESCRIPT_SUFFIXES.has(metrics.suffix));
  const pythonFiles = scannedFiles.filter((metrics) => PYTHON_SUFFIXES.has(metrics.suffix));
  return {
    counts: {
      module_agents_files: displayFiles.filter((filePath) => filePath.endsWith("AGENTS.md")).length,
      typescript_import_edges: sumOf(scannedFiles, (metrics) => metrics.typescriptImports.length),
      typescript_relative_imports: sumOf(typescriptFiles, (metrics) => metrics.importsLocal),
      typescript_reexport_edges: sumOf(
        scannedFiles,
        (metrics) => metrics.typescriptReexportTargets.length,
      ),
      typescript_local_reexports: sumOf(scannedFiles, (metrics) => metrics.reexportsLocal),
      typescript_extends_edges: sumOf(scannedFiles, (metrics) => metrics.extends),
      python_import_edges: sumOf(scannedFiles, (metrics) => metrics.pythonImportTargets.length),
      python_relative_imports: sumOf(pythonFiles, (metrics) => metrics.importsLocal),
      python_inheritance_edges: sumOf(scannedFiles, (metrics) => metrics.inherits),
      entrypoint_like_files: entrypoints.size,
    },
    entrypoint_like_files: [...entrypoints].sort(),
    top_local_import_hubs: topLocalImportHubs(fileProfileRows),
    top_inheritance_hubs: topInheritanceHubs(fileProfileRows),
  };
}

function buildDocstringSignalSection(root: string, rankedFiles: string[]): DocstringSignals {
  const focusFiles = rankedFiles.slice(0, DOCSTRING_SIGNAL_FILE_LIMIT);
  // The report collector treats an empty focus as discovery; this section must instead stay empty.
  const reports = focusFiles.length === 0 ? [] : collectReports(root, { focusFiles });
  const pythonFiles = reports.filter((report) =>
    PYTHON_SUFFIXES.has(path.extname(report.path)),
  ).length;
  const typescriptFiles = reports.filter((report) =>
    TYPESCRIPT_SUFFIXES.has(path.extname(report.path)),
  ).length;
  const functions: DocstringSignals["likely_main_function_docstrings"] = [];
  for (const report of reports) {
    const remaining = DOCSTRING_SIGNAL_FUNCTION_LIMIT - functions.length;
    if (remaining === 0) break;
    for (const { qualifiedName, definition } of rankedFunctions(report).slice(0, remaining)) {
      functions.push({
        file: report.displayPath,
        qualified_name: qualifiedName,
        line: definition.lineno,
        inputs: definition.inputs,
        outputs: definition.outputs,
        docstring_preview: docstringPreview(definition.docstring),
      });
    }
  }
  return {
    files_considered: reports.length,
    python_files_considered: pythonFiles,
    typescript_files_considered: typescriptFiles,
    file_docstrings: {
      present: reports.filter((report) => report.fileDocstring).length,
      total: reports.length,
    },
    file_docstring_previews: reports.map((report) => ({
      file: report.displayPath,
      preview: docstringPreview(report.fileDocstring),
    })),
    likely_main_function_docstrings: functions,
  };
}

// Recurse through functions, but only take methods from top-level classes in this compact view.
function rankedFunctions(
  report: FileReport,
): Array<{ qualifiedName: string; definition: FunctionReport }> {
  const candidates: Array<{ qualifiedName: string; definition: FunctionReport }> = [];
  function append(definition: FunctionReport, owner?: string): void {
    const qualifiedName = owner === undefined ? definition.name : `${owner}.${definition.name}`;
    candidates.push({ qualifiedName, definition });
    for (const nested of definition.nestedFunctions) append(nested, qualifiedName);
  }

  for (const definition of report.functions) append(definition);
  for (const { name, methods } of report.classes) {
    for (const method of methods) append(method, name);
  }
  return candidates.sort(({ definition: left }, { definition: right }) => {
    const [leftUndocumented, leftDunder, leftNameRank] = functionPriority(left);
    const [rightUndocumented, rightDunder, rightNameRank] = functionPriority(right);
    return (
      leftUndocumented - rightUndocumented ||
      leftDunder - rightDunder ||
      leftNameRank - rightNameRank ||
      left.lineno - right.lineno
    );
  });
}

function functionPriority(
  report: FunctionReport,
): [undocumented: number, dunder: number, nameRank: number] {
  const name = report.name.toLowerCase();
  const undocumented = report.docstring ? 0 : 1;
  const dunder = name.startsWith("__") && name.endsWith("__") ? 1 : 0;
  const nameRank = mainFunctionNameRank(name);
  return [undocumented, dunder, nameRank];
}

function mainFunctionNameRank(name: string): number {
  if (LIKELY_MAIN_FUNCTION_NAMES.has(name)) return 0;
  if (LIKELY_MAIN_FUNCTION_PREFIXES.some((prefix) => name.startsWith(prefix))) return 1;
  return name.startsWith("_") ? 3 : 2;
}

function sumOf(scannedFiles: FileMetrics[], count: (metrics: FileMetrics) => number): number {
  return scannedFiles.reduce((total, metrics) => total + count(metrics), 0);
}
