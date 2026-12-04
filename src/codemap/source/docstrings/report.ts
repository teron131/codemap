/** Collects syntax-based documentation and formats full docstring reports without choosing which files or symbols Signals should preview. */
import { readFileSync } from "node:fs";
import path from "node:path";

import { type AstGrepMatch, scanSyntaxChunks } from "../../ast-grep.js";
import { isDirectory, isFile } from "../../path-utils.js";
import {
  discoverFiles,
  PYTHON_SUFFIXES,
  relativePath,
  TYPESCRIPT_SUFFIXES,
} from "../scanner/index.js";
import {
  type ClassReport,
  DOCSTRING_SUFFIXES,
  type FileReport,
  type FunctionReport,
} from "./models.js";
import { PYTHON_DOCSTRING_RULES, pythonFileReport } from "./python.js";
import { TYPESCRIPT_DOCSTRING_RULES, typescriptFileReport } from "./typescript.js";

type FunctionPayload = {
  name: string;
  qualified_name: string;
  line: number;
  inputs: string;
  outputs: string;
  docstring: string | null;
  docstring_preview: string;
  nested_functions: FunctionPayload[];
};

type ClassPayload = {
  name: string;
  qualified_name: string;
  line: number;
  docstring: string | null;
  docstring_preview: string;
  methods: FunctionPayload[];
  nested_classes: ClassPayload[];
};

type FileReportPayload = {
  file: string;
  suffix: string;
  parse_error: string | null;
  file_docstring: string | null;
  file_docstring_preview: string;
  functions: FunctionPayload[];
  classes: ClassPayload[];
};

export type DocstringsData = {
  files: number;
  python_files: number;
  typescript_files: number;
  functions: number;
  class_methods: number;
  classes: number;
  file_reports: FileReportPayload[];
};

export type SymbolDocstringKind = "class" | "function";

function collectSupportedFiles(targetPath: string): string[] {
  if (isFile(targetPath)) {
    return DOCSTRING_SUFFIXES.has(path.extname(targetPath)) ? [targetPath] : [];
  }
  return discoverFiles(targetPath).filter((filePath) =>
    DOCSTRING_SUFFIXES.has(path.extname(filePath)),
  );
}

const DOCSTRING_PREVIEW_LIMIT = 1000;

/** Preserves the first nonblank line unless it exceeds the 1,000-character cap; missing documentation reads as `none`. */
export function docstringPreview(docstring: string | null): string {
  if (!docstring) {
    return "none";
  }
  const firstLine = docstring
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find(Boolean);
  if (!firstLine) {
    return "none";
  }
  if (firstLine.length <= DOCSTRING_PREVIEW_LIMIT) {
    return firstLine;
  }
  const cut = firstLine.slice(0, DOCSTRING_PREVIEW_LIMIT - 3);
  const wordEnd = cut.lastIndexOf(" ");
  return `${(wordEnd > 0 ? cut.slice(0, wordEnd) : cut).trimEnd()}...`;
}

function functionPayload(report: FunctionReport, qualifiedName = report.name): FunctionPayload {
  return {
    name: report.name,
    qualified_name: qualifiedName,
    line: report.lineno,
    inputs: report.inputs,
    outputs: report.outputs,
    docstring: report.docstring,
    docstring_preview: docstringPreview(report.docstring),
    nested_functions: report.nestedFunctions.map((nested) =>
      functionPayload(nested, `${qualifiedName}.${nested.name}`),
    ),
  };
}

function classPayload(report: ClassReport, qualifiedName = report.name): ClassPayload {
  return {
    name: report.name,
    qualified_name: qualifiedName,
    line: report.lineno,
    docstring: report.docstring,
    docstring_preview: docstringPreview(report.docstring),
    methods: report.methods.map((method) =>
      functionPayload(method, `${qualifiedName}.${method.name}`),
    ),
    nested_classes: report.nestedClasses.map((nested) =>
      classPayload(nested, `${qualifiedName}.${nested.name}`),
    ),
  };
}

function countFunctions(functions: FunctionReport[]): number {
  return functions.reduce((total, report) => total + 1 + countFunctions(report.nestedFunctions), 0);
}

function countClassMethods(classes: ClassReport[]): number {
  return classes.reduce(
    (total, classReport) =>
      total + countFunctions(classReport.methods) + countClassMethods(classReport.nestedClasses),
    0,
  );
}

function countClasses(classes: ClassReport[]): number {
  return classes.reduce(
    (total, classReport) => total + 1 + countClasses(classReport.nestedClasses),
    0,
  );
}

function supportedFocusPaths(paths: string[]): string[] {
  return paths.filter(
    (filePath) => isFile(filePath) && DOCSTRING_SUFFIXES.has(path.extname(filePath)),
  );
}

/** Nonempty `focusFiles` replaces discovery and preserves caller order; relative paths resolve against the target directory or a file target's parent. */
export function collectReports(
  targetPath: string,
  { focusFiles = null }: { focusFiles?: string[] | null } = {},
): FileReport[] {
  const moduleRoot = isDirectory(targetPath) ? targetPath : path.dirname(targetPath);
  const supportedFiles =
    focusFiles !== null && focusFiles.length > 0
      ? supportedFocusPaths(
          focusFiles.map((file) => (path.isAbsolute(file) ? file : path.resolve(moduleRoot, file))),
        )
      : collectSupportedFiles(targetPath);

  return buildFileReports(
    supportedFiles.map((filePath) => ({
      filePath,
      displayPath: relativePath(filePath, { displayRoot: moduleRoot }),
    })),
  );
}

/** Reads every file once and builds each report as its ast-grep chunk arrives; an unreadable file reports the read error as its `parseError`. */
function buildFileReports(files: Array<{ filePath: string; displayPath: string }>): FileReport[] {
  const sources = new Map<string, string>();
  const reports = files.map(({ filePath, displayPath }): FileReport => {
    const report: FileReport = {
      path: filePath,
      displayPath,
      fileDocstring: null,
      functions: [],
      classes: [],
      parseError: null,
    };
    try {
      sources.set(filePath, readFileSync(filePath, "utf8"));
    } catch (error) {
      report.parseError = error instanceof Error ? error.message : String(error);
    }
    return report;
  });
  const withMatches = (report: FileReport, matches: AstGrepMatch[]): FileReport =>
    PYTHON_SUFFIXES.has(path.extname(report.path))
      ? pythonFileReport(report, matches)
      : typescriptFileReport(report, { source: sources.get(report.path)!, matches });
  const reportsByPath = new Map(reports.map((report) => [report.path, report]));
  const parsed = new Map<string, FileReport>();
  for (const chunk of scanSyntaxChunks(
    [...sources.keys()],
    [...PYTHON_DOCSTRING_RULES, ...TYPESCRIPT_DOCSTRING_RULES],
  )) {
    for (const [filePath, matches] of chunk) {
      parsed.set(filePath, withMatches(reportsByPath.get(filePath)!, matches));
    }
  }
  return reports.map(
    (report) =>
      parsed.get(report.path) ?? (sources.has(report.path) ? withMatches(report, []) : report),
  );
}

/** Parses the file afresh; line 0 accepts the first matching definition, and missing documentation returns null. */
export function docstringForSymbol(
  filePath: string,
  {
    displayPath,
    kind,
    name,
    line = 0,
  }: {
    displayPath: string;
    kind: SymbolDocstringKind;
    name: string;
    line?: number;
  },
): string | null {
  const suffix = path.extname(filePath);
  if (!DOCSTRING_SUFFIXES.has(suffix)) {
    return null;
  }
  const [report] = buildFileReports([{ filePath, displayPath }]);
  return symbolDocstring(report!, { kind, name, line });
}

/** Matches a symbol against an existing report so one operation can reuse its file parse; `line` 0 accepts the first definition with that name. */
export function symbolDocstring(
  report: FileReport,
  { kind, name, line = 0 }: { kind: SymbolDocstringKind; name: string; line?: number },
): string | null {
  const functionDocstring =
    kind === "function" ? matchingFunctionDocstring(report.functions, name, line) : null;
  return functionDocstring ?? matchingClassDocstring(report.classes, name, line, kind);
}

function matchingFunctionDocstring(
  reports: FunctionReport[],
  name: string,
  line: number,
): string | null {
  for (const report of reports) {
    if (report.name === name && (line <= 0 || report.lineno === line)) {
      return report.docstring;
    }
    const nested = matchingFunctionDocstring(report.nestedFunctions, name, line);
    if (nested !== null) {
      return nested;
    }
  }
  return null;
}

function matchingClassDocstring(
  reports: ClassReport[],
  name: string,
  line: number,
  kind: SymbolDocstringKind,
): string | null {
  for (const report of reports) {
    if (kind === "class" && report.name === name && (line <= 0 || report.lineno === line)) {
      return report.docstring;
    }
    const nested = matchingClassDocstring(report.nestedClasses, name, line, kind);
    if (nested !== null) {
      return nested;
    }
    const method =
      kind === "function" ? matchingFunctionDocstring(report.methods, name, line) : null;
    if (method !== null) {
      return method;
    }
  }
  return null;
}

export function buildDocstringsData(targetPath: string): DocstringsData {
  const reports = collectReports(targetPath);
  const pythonFiles = reports.filter((report) =>
    PYTHON_SUFFIXES.has(path.extname(report.path)),
  ).length;
  const typescriptFiles = reports.filter((report) =>
    TYPESCRIPT_SUFFIXES.has(path.extname(report.path)),
  ).length;
  return {
    files: reports.length,
    python_files: pythonFiles,
    typescript_files: typescriptFiles,
    functions: reports.reduce((total, report) => total + countFunctions(report.functions), 0),
    class_methods: reports.reduce((total, report) => total + countClassMethods(report.classes), 0),
    classes: reports.reduce((total, report) => total + countClasses(report.classes), 0),
    file_reports: reports.map((report) => ({
      file: report.displayPath,
      suffix: path.extname(report.path),
      parse_error: report.parseError,
      file_docstring: report.fileDocstring,
      file_docstring_preview: docstringPreview(report.fileDocstring),
      functions: report.functions.map((definition) => functionPayload(definition)),
      classes: report.classes.map((definition) => classPayload(definition)),
    })),
  };
}
