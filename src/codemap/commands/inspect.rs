//! `inspect` command: path targets try the working tree first and other targets try Codebase Memory first. Either falls back to the other lane unless `--backend` or `--local` pins one.

use clap::{Arg, ArgMatches, Command};

use super::options::{
    DEFAULT_ROW_LIMIT, add_project_root_argument, command_root, flag_option, integer_option,
    new_command,
};
use crate::inspect::{
    backend_file_definitions, codebase_memory_inspect, inspect_path_target_kind,
    render_codebase_memory_inspection, render_working_tree_inspection,
};

pub fn add_inspect_parser(program: Command) -> Command {
    let inspect = new_command("inspect")
        .about("Inspect one known file, function, class, variable, or symbol target.")
        .arg(Arg::new("target").required(true))
        .arg(integer_option(
            "limit",
            "limit",
            "Maximum rows per section.",
        ))
        .arg(flag_option(
            "backend",
            "backend",
            "Use Codebase Memory backend inspection only.",
        ))
        .arg(flag_option(
            "local",
            "local",
            "Use working-tree local inspection only.",
        ));
    program.subcommand(add_project_root_argument(inspect))
}

pub fn inspect_action(matches: &ArgMatches, ancestors: &[Option<String>]) -> anyhow::Result<i32> {
    let target = matches
        .get_one::<String>("target")
        .expect("<target> is required");
    let backend = matches.get_flag("backend");
    let local = matches.get_flag("local");
    let root = command_root(matches, ancestors)?;
    let limit = matches
        .get_one::<i64>("limit")
        .copied()
        .unwrap_or(DEFAULT_ROW_LIMIT);
    if backend && local {
        crate::outln!("Choose only one inspect lane: --backend or --local.");
        return Ok(2);
    }
    let path_target = !backend && inspect_path_target_kind(&root, target).is_some();
    if path_target {
        let backend_files = if local {
            Vec::new()
        } else {
            backend_file_definitions(&root, target)?
        };
        if let Some(inspection) =
            render_working_tree_inspection(&root, target, limit, &backend_files)?
        {
            crate::outln!("{inspection}");
            return Ok(0);
        }
    }
    if !local && let Some(backend_inspection) = codebase_memory_inspect(&root, target, limit)? {
        crate::outln!(
            "{}",
            render_codebase_memory_inspection(&backend_inspection, limit)
        );
        return Ok(0);
    }
    if backend {
        crate::outln!("No backend match: {target}");
        crate::outln!("Backend: Codebase Memory");
        return Ok(1);
    }
    let inspection = if path_target {
        None
    } else {
        render_working_tree_inspection(&root, target, limit, &[])?
    };
    let Some(inspection) = inspection else {
        let quoted_target = format!("'{}'", target.replace('\\', "\\\\").replace('\'', "\\'"));
        crate::outln!("No match: {target}");
        crate::outln!("Run: codemap search --project-root {root} {quoted_target}");
        return Ok(1);
    };
    crate::outln!("{inspection}");
    Ok(0)
}
