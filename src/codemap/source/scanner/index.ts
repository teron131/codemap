/** File discovery, path policy, and per-file syntax scanning shared by every capability. */
export {
  ENTRYPOINT_BASENAMES,
  IGNORED_DIR_NAMES,
  PYTHON_SUFFIXES,
  ROOT_IGNORED_DIR_NAMES,
  TYPESCRIPT_LANG_BY_SUFFIX,
  TYPESCRIPT_SUFFIXES,
  UNPARSED_SOURCE_SUFFIXES,
} from "./constants.js";
export { discoverFiles, relativePath } from "./discovery.js";
export type { QualifiedName } from "./membership.js";
export { isMemberOf, qualifiedName } from "./membership.js";
export {
  isGeneratedPath,
  isIgnoredPath,
  isSupportedSourcePath,
  isTestPath,
} from "./path-policy.js";
export type {
  FileImports,
  FileMetrics,
  FunctionSpan,
  SourceCall,
  TypeScriptImport,
} from "./metrics.js";
export { createFileMetrics, definitionIdentifier, sourceLineCount } from "./metrics.js";
export { scanFile, scanFiles, scanImports } from "./scan-file.js";
