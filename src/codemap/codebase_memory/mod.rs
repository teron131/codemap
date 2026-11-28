//! Optional Codebase Memory backend behind a cross-process project lock. Each operation runs against a freshly rebuilt index and returns None, with a recorded reason, when the backend fails.

mod cache;
mod client;
mod mcp_client;
mod queries;
mod supervisor;
mod transport;

pub(crate) use client::is_enabled;
pub use client::{
    CodebaseMemoryProjectStatus, call_codebase_memory_tool, codebase_memory_failure_reason,
    codebase_memory_outage, is_permission_denial, tool_arguments,
    with_fresh_codebase_memory_project,
};
pub use queries::{
    CodebaseMemoryChangeOptions, CodebaseMemoryStatusResult, codebase_memory_changes,
    codebase_memory_index, codebase_memory_projects, codebase_memory_query,
    codebase_memory_query_rows, codebase_memory_query_with_status, codebase_memory_schema,
    codebase_memory_status,
};
pub use supervisor::run_supervisor_mode;
pub use transport::{line_location, symbol_name};
