/** Language-neutral documentation report shapes. A non-null `parseError` marks documentation as incomplete rather than absent. */
import { PYTHON_SUFFIXES, TYPESCRIPT_SUFFIXES } from "../scanner/index.js";

export const DOCSTRING_SUFFIXES = new Set([...PYTHON_SUFFIXES, ...TYPESCRIPT_SUFFIXES]);

/** `inputs` and `outputs` are display text, with `none` for no parameters and `unannotated` for a missing return annotation. */
export type FunctionReport = {
  name: string;
  lineno: number;
  inputs: string;
  outputs: string;
  docstring: string | null;
  nestedFunctions: FunctionReport[];
};

export type ClassReport = {
  name: string;
  lineno: number;
  docstring: string | null;
  methods: FunctionReport[];
  nestedClasses: ClassReport[];
};

export type FileReport = {
  path: string;
  displayPath: string;
  fileDocstring: string | null;
  functions: FunctionReport[];
  classes: ClassReport[];
  parseError: string | null;
};
