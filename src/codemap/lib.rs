//! Codemap: a token-conscious source-inspection CLI that orchestrates Codebase Memory, ripgrep, and ast-grep behind a compact command surface.

mod ast_grep;
pub mod codebase_memory;
pub mod commands;
mod inspect;
pub mod json_utils;
pub mod math_utils;
pub mod number_utils;
pub mod path_utils;
pub mod regex_utils;
mod search;
mod signals;
mod source;
mod summary;
pub mod text_utils;
mod version;
