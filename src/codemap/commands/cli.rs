//! Builds the clap command tree and runs it with stdout buffered, so the output policy applies once to the whole output.

use std::ffi::OsString;

use clap::error::ErrorKind;
use clap::{ArgMatches, Command};

use super::backend::backend_reason_lines;
use super::options::{add_project_root_argument, new_command, project_root_option};
use super::output::{
    apply_output_policy, escape_terminal_controls, take_stdout_buffer, write_stderr, write_stdout,
    write_stdout_buffer,
};
use super::{backend, inspect, search, search_structural, signals, summary};
use crate::codebase_memory::codebase_memory_outage;
use crate::version::CODEMAP_VERSION;

// Commands that answer from the working tree when the backend cannot run; `backend` and `index` report its failure themselves.
const FALLBACK_COMMAND_NAMES: [&str; 4] = ["inspect", "search", "signals", "summary"];

/// A command's handler: its own parsed matches, and the `--project-root` of every level above it, root first. It returns the exit code, and an error's message goes to stderr with exit code 1.
type CommandAction = fn(&ArgMatches, &[Option<String>]) -> anyhow::Result<i32>;

fn build_parser() -> Command {
    let program = new_command("codemap")
        .bin_name("codemap")
        .about(env!("CARGO_PKG_DESCRIPTION"))
        .version(CODEMAP_VERSION)
        .disable_help_subcommand(true)
        .arg_required_else_help(true);
    let program = add_project_root_argument(program);
    let program = summary::add_summary_parser(program);
    let program = signals::add_signals_parser(program);
    let program = search::add_search_parser(program);
    let program = inspect::add_inspect_parser(program);
    let program = backend::add_backend_parsers(program);
    backend::add_index_parser(program)
}

fn dispatch(mut program: Command, argv: impl IntoIterator<Item = OsString>) -> i32 {
    let matches = match program.try_get_matches_from_mut(argv) {
        Ok(matches) => matches,
        Err(error) => return parser_error(&error),
    };
    if matches.subcommand().is_none() {
        // `arg_required_else_help` covers only an empty command line, so options without a command print the same help on stderr and exit 2 here.
        write_stderr(&escape_terminal_controls(
            &program.render_help().to_string(),
        ));
        return 2;
    }
    let mut level = &matches;
    let mut path = Vec::new();
    let mut ancestors = Vec::new();
    while let Some((name, sub_matches)) = level.subcommand() {
        ancestors.push(project_root_option(level));
        level = sub_matches;
        path.push(name);
    }
    let action: CommandAction = match path.as_slice() {
        ["summary"] => summary::summary_action,
        ["signals"] => signals::signals_action,
        ["search"] => search::search_action,
        ["search", "match"] => search_structural::search_match_action,
        ["search", "calls"] => search_structural::search_calls_action,
        ["search", "rule"] => search_structural::search_rule_action,
        ["inspect"] => inspect::inspect_action,
        ["backend", "projects"] => backend::backend_projects_action,
        ["backend", "status"] => backend::backend_status_action,
        ["backend", "schema"] => backend::backend_schema_action,
        ["backend", "query"] => backend::backend_query_action,
        ["backend", "changes"] => backend::backend_changes_action,
        ["index"] => backend::index_action,
        _ => unreachable!("every declared command has an action: {path:?}"),
    };
    match action(level, &ancestors) {
        Ok(exit_code) => {
            if FALLBACK_COMMAND_NAMES.contains(&path[0]) {
                print_outage_notice();
            }
            exit_code
        }
        Err(error) => {
            crate::errln!("{error}");
            1
        }
    }
}

/// Buffers everything printed to stdout during dispatch, then writes it once through `apply_output_policy`; budget notices go to stderr, which passes through as it is written with its control characters escaped. Returns the exit code rather than exiting, so buffered stdout drains before the process ends.
pub fn run() -> i32 {
    let exit_code = dispatch(build_parser(), std::env::args_os());

    let bounded = apply_output_policy(take_stdout_buffer());
    if !bounded.output.is_empty() && write_stdout(&bounded.output).is_err() {
        return exit_code;
    }
    if let Some(notice) = bounded.notice {
        write_stderr(&format!("{notice}\n"));
    }
    exit_code
}

/// Runs after the action and before `run` writes the buffered answer, so the notice opens the output: a fallback answer otherwise reads as complete, and in a command sandbox every answer falls back.
fn print_outage_notice() {
    if let Some(reason) = codebase_memory_outage() {
        let mut lines = vec![
            "codemap: Codebase Memory could not run, so nothing below comes from it.".to_string(),
        ];
        lines.extend(backend_reason_lines(&reason));
        crate::errln!("{}", lines.join("\n"));
    }
}

/// Help goes to stdout with exit code 0, the bare version likewise (clap would print `codemap <version>`), and every other parser error to stderr with exit code 2.
fn parser_error(error: &clap::Error) -> i32 {
    if error.kind() == ErrorKind::DisplayVersion {
        write_stdout_buffer(&format!("{CODEMAP_VERSION}\n"));
        return 0;
    }
    let text = error.render().to_string();
    if error.use_stderr() {
        write_stderr(&escape_terminal_controls(&text));
    } else {
        write_stdout_buffer(&text);
    }
    if error.exit_code() == 0 { 0 } else { 2 }
}
