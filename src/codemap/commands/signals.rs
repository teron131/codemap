//! `signals` command: validates the section and prints the signal view as text or `--json`. Analysis failures exit 1.

use clap::{Arg, ArgMatches, Command};

use super::options::{add_project_root_argument, command_root, flag_option, new_command};
use super::output::json_line;
use crate::signals::{SignalSection, build_signal_view, render_signal_text};
use crate::text_utils::js_trim;

pub fn add_signals_parser(program: Command) -> Command {
    let signals = new_command("signals")
        .about("Print compact ranked metrics from the backend and working tree.")
        .arg(
            Arg::new("section")
                .help("Signal section to print.")
                .default_value("top"),
        )
        .arg(flag_option(
            "includeTests",
            "include-tests",
            "Include likely test files in file-specific signal rows.",
        ))
        .arg(flag_option(
            "json",
            "json",
            "Print signal tables as JSON for jq, scripts, and agent pipelines.",
        ));
    program.subcommand(add_project_root_argument(signals))
}

pub fn signals_action(matches: &ArgMatches, ancestors: &[Option<String>]) -> anyhow::Result<i32> {
    let section_name = matches
        .get_one::<String>("section")
        .expect("section has a default");
    let Some(section) = SignalSection::parse(section_name) else {
        let choices: Vec<String> = SignalSection::ALL
            .iter()
            .map(|choice| format!("'{}'", choice.as_str()))
            .collect();
        crate::errln!(
            "error: argument section: invalid choice: '{section_name}' (choose from {})",
            choices.join(", ")
        );
        return Ok(2);
    };
    let root = command_root(matches, ancestors)?;
    let selected = match build_signal_view(&root, section, matches.get_flag("includeTests")) {
        Ok(selected) => selected,
        Err(error) => {
            crate::errln!("{error}");
            return Ok(1);
        }
    };
    if matches.get_flag("json") {
        json_line(&selected)?;
    } else {
        crate::outln!("{}", js_trim(&render_signal_text(&selected, section)));
    }
    Ok(0)
}
