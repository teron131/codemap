//! CLI entry points: `run` for the installed binary, plus one action per command that dispatch calls with its parsed matches.

mod backend;
mod cli;
mod inspect;
mod options;
mod output;
mod search;
mod search_structural;
mod signals;
mod summary;

pub use cli::run;
#[doc(hidden)]
pub use output::{stderr_line, stdout_line};
