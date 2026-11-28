//! `summary` command: takes only a project root and prints the rendered repository summary.

use clap::{ArgMatches, Command};

use super::options::{add_project_root_argument, command_root, new_command};
use crate::summary::{build_repository_summary, render_summary_text};
use crate::text_utils::js_trim;

pub fn add_summary_parser(program: Command) -> Command {
    let summary = new_command("summary").about("Print the concise Markdown summary view.");
    program.subcommand(add_project_root_argument(summary))
}

pub fn summary_action(matches: &ArgMatches, ancestors: &[Option<String>]) -> anyhow::Result<i32> {
    let root = command_root(matches, ancestors)?;
    crate::outln!(
        "{}",
        js_trim(&render_summary_text(&build_repository_summary(&root)?))
    );
    Ok(0)
}
