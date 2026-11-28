//! The version Codemap reports, read from the package manifest at compile time so no build can lack one.

pub const CODEMAP_VERSION: &str = env!("CARGO_PKG_VERSION");
