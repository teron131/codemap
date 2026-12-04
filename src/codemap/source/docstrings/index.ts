/** Syntax-based documentation reports for Python and TypeScript-family files, used by summary, inspect, and signals. */
export { DOCSTRING_SUFFIXES, type FileReport, type FunctionReport } from "./models.js";
export {
  buildDocstringsData,
  collectReports,
  docstringForSymbol,
  docstringPreview,
  symbolDocstring,
} from "./report.js";
