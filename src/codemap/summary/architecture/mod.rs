//! The stages that assemble a repository summary: README extraction, the shared source context, package discovery, relationship evidence, structural roles, and public export surfaces.

mod export_resolution;
mod exports;
mod html_fragment;
mod outlines;
mod packages;
mod pipeline;
mod readme;
mod relationships;
mod source_context;
mod structure;

pub use exports::module_stem;
pub use pipeline::build_repository_summary;
