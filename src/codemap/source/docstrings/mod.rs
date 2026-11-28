//! Syntax-based documentation reports for Python and TypeScript-family files, used by summary, inspect, and signals.

mod models;
mod python;
mod report;
mod typescript;

pub use models::FileReport;
pub use report::{
    DocstringSignals, SymbolDocstringKind, build_docstring_signals, build_docstrings_data,
    collect_reports, docstring_for_symbol, docstring_preview, symbol_docstring,
};
