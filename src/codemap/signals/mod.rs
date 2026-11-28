//! Ranked source metrics for `signals` from the working tree, with Codebase Memory function metrics in `top` and `all`.

mod build;
mod codebase_memory;
mod file_profile;
mod function_lengths;
mod lightweight;
mod payload;
mod render;
mod schema;
mod usage;
mod workflow;

pub use file_profile::{dense_file_counters, file_profile_row};
pub use function_lengths::ranked_lengths;
pub use render::render_signal_text;
pub use schema::{FileProfileRow, FunctionLengthItem, SignalSection};
pub use workflow::build_signal_view;
