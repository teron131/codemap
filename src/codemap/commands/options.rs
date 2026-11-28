//! Options shared by every command, and resolution of the project root they name. `--project-root` is accepted globally and per command, and handlers prefer the command's own value.
//!
//! Every command declares its options through these argument builders, so all commands parse repeated options, option values, and integers by the same rules.

use std::env;
use std::sync::LazyLock;

use clap::{Arg, ArgAction, ArgMatches, Command};

use crate::number_utils::parse_int;
use crate::path_utils::{expand_user, git_checkout_root, is_absolute, is_directory, resolve};
use crate::regex_utils::JsRegex;

pub const DEFAULT_ROW_LIMIT: i64 = 1_000;

static INTEGER_OPTION: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^[+-]?\d+$", ""));

const PROJECT_ROOT_HELP: &str = "Target project root override. Defaults to the nearest git root.";

pub fn add_project_root_argument(command: Command) -> Command {
    command.arg(value_option(
        "projectRoot",
        "project-root",
        "path",
        PROJECT_ROOT_HELP,
    ))
}

/// The `--project-root` a command level parsed; `None` also for `backend`, which declares none.
pub fn project_root_option(matches: &ArgMatches) -> Option<String> {
    matches
        .try_get_one::<String>("projectRoot")
        .ok()
        .flatten()
        .cloned()
}

/// The command's own `--project-root`, else the first one given at a level above it, root first; without any, the Git checkout around the working directory, or the working directory itself outside Git. Fails when the result is not a directory.
pub fn command_root(matches: &ArgMatches, ancestors: &[Option<String>]) -> anyhow::Result<String> {
    let cwd = env::current_dir()?.to_string_lossy().into_owned();
    let raw = project_root_option(matches).or_else(|| ancestors.iter().flatten().next().cloned());
    let mut root = match raw {
        None => git_checkout_root(&cwd).unwrap_or_else(|| cwd.clone()),
        Some(raw) => expand_user(&raw),
    };
    if !is_absolute(&root) {
        root = resolve(&[&cwd, &root]);
    }
    if !is_directory(&root) {
        anyhow::bail!("Project root is not a directory: {root}");
    }
    Ok(root)
}

pub fn string_option(matches: &ArgMatches, id: &str) -> Option<String> {
    matches.get_one::<String>(id).cloned()
}

pub fn string_values(matches: &ArgMatches, id: &str) -> Vec<String> {
    matches
        .get_many::<String>(id)
        .map(|values| values.cloned().collect())
        .unwrap_or_default()
}

/// Accepts only optionally signed decimal digits, so `1.5` and `10k` fail rather than read as their leading digits. A value beyond the `i64` range saturates to its nearest end.
fn parse_integer_option(value: &str) -> Result<i64, String> {
    if !INTEGER_OPTION.test(value) {
        return Err(format!("invalid int value: '{value}'"));
    }
    Ok(parse_int(value) as i64)
}

/// A command whose repeated options take the last value and whose repeated flags are accepted; clap rejects repeats otherwise.
pub fn new_command(name: &'static str) -> Command {
    Command::new(name).args_override_self(true)
}

pub fn flag_option(id: &'static str, long: &'static str, help: &'static str) -> Arg {
    Arg::new(id)
        .long(long)
        .action(ArgAction::SetTrue)
        .help(help)
}

/// Takes the next word as the value whatever it looks like: `--offset -1` is `-1`, and `--limit --json` is the invalid value `--json`.
pub fn value_option(
    id: &'static str,
    long: &'static str,
    value_name: &'static str,
    help: &'static str,
) -> Arg {
    Arg::new(id)
        .long(long)
        .value_name(value_name)
        .num_args(1)
        .allow_hyphen_values(true)
        .help(help)
}

pub fn integer_option(id: &'static str, long: &'static str, help: &'static str) -> Arg {
    value_option(id, long, "count", help).value_parser(parse_integer_option)
}

/// Appends every word, so words after an option keep collecting into one list: `search foo --limit 5 bar` searches `foo bar`.
pub fn variadic_argument(id: &'static str, required: bool, help: &'static str) -> Arg {
    Arg::new(id)
        .num_args(1..)
        .action(ArgAction::Append)
        .required(required)
        .help(help)
}
