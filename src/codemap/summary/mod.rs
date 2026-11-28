//! Repository orientation for `summary`, from README, working-tree source, and Codebase Memory architecture.

mod architecture;
mod presentation;
mod schema;
mod structural_reference;

pub use architecture::build_repository_summary;
pub use presentation::render_summary_text;
