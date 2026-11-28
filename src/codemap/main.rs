//! Installed `codemap` binary: the process entry point for the library's command dispatch, and for the backend supervisor when the binary re-executes itself in that mode.

fn main() {
    if let Some(status) = codemap::codebase_memory::run_supervisor_mode() {
        std::process::exit(status);
    }
    std::process::exit(codemap::commands::run());
}
