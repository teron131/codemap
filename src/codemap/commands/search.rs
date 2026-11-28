//! `search` command: validates the lane flags and hands the query to the search lanes. It also mounts the structural `match`, `calls`, and `rule` subcommands.

use clap::{ArgMatches, Command};

use super::options::{
    add_project_root_argument, command_root, flag_option, integer_option, new_command,
    string_option, string_values, value_option, variadic_argument,
};
use super::search_structural::{add_calls_parser, add_match_parser, add_rule_parser};
use crate::search::{
    GlobFilter, GraphSearchFilters, SearchLane, SearchRequest, TextFilter, print_search,
};

const DEFAULT_SEARCH_LIMIT: i64 = 15;

pub fn add_search_parser(program: Command) -> Command {
    let search = new_command("search")
        .about("Search current code.")
        .arg(variadic_argument(
            "searchText",
            false,
            "Text to search for.",
        ))
        .arg(integer_option(
            "limit",
            "limit",
            "Maximum matches. Defaults to 15.",
        ))
        .arg(flag_option(
            "graph",
            "graph",
            "Search with derived relationship context instead of the fast source path.",
        ))
        .arg(flag_option(
            "semantic",
            "semantic",
            "Use Codebase Memory semantic graph search.",
        ))
        .arg(value_option(
            "label",
            "label",
            "label",
            "Filter --graph results by node label.",
        ))
        .arg(value_option(
            "namePattern",
            "name-pattern",
            "regex",
            "Filter --graph results by node name regex.",
        ))
        .arg(value_option(
            "qnPattern",
            "qn-pattern",
            "regex",
            "Filter --graph results by qualified-name regex.",
        ))
        .arg(value_option(
            "filePattern",
            "file-pattern",
            "glob",
            "Filter --graph results by source file pattern.",
        ))
        .arg(value_option(
            "relationship",
            "relationship",
            "type",
            "Filter --graph results by edge relationship.",
        ))
        .arg(integer_option(
            "minDegree",
            "min-degree",
            "Filter --graph results by minimum graph degree.",
        ))
        .arg(integer_option(
            "maxDegree",
            "max-degree",
            "Filter --graph results by maximum graph degree.",
        ))
        .arg(flag_option(
            "excludeEntryPoints",
            "exclude-entry-points",
            "Exclude entry-point nodes from --graph results.",
        ))
        .arg(integer_option(
            "offset",
            "offset",
            "Page --graph results from an offset.",
        ))
        .arg(flag_option(
            "includeTests",
            "include-tests",
            "Include likely test rows in search output.",
        ));
    let search = add_project_root_argument(search)
        .subcommand(add_match_parser(new_command("match")))
        .subcommand(add_calls_parser(new_command("calls")))
        .subcommand(add_rule_parser(new_command("rule")));
    program.subcommand(search)
}

pub fn search_action(matches: &ArgMatches, ancestors: &[Option<String>]) -> anyhow::Result<i32> {
    let search_args = string_values(matches, "searchText");
    let graph = matches.get_flag("graph");
    let semantic = matches.get_flag("semantic");
    let graph_filters = GraphSearchFilters {
        label: string_option(matches, "label"),
        name_pattern: string_option(matches, "namePattern")
            .map(|pattern| TextFilter::new(&pattern)),
        qn_pattern: string_option(matches, "qnPattern").map(|pattern| TextFilter::new(&pattern)),
        file_pattern: string_option(matches, "filePattern").map(GlobFilter::new),
        relationship: string_option(matches, "relationship"),
        min_degree: matches.get_one::<i64>("minDegree").copied(),
        max_degree: matches.get_one::<i64>("maxDegree").copied(),
        exclude_entry_points: matches.get_flag("excludeEntryPoints"),
        offset: matches.get_one::<i64>("offset").copied(),
    };
    if search_args.is_empty() {
        crate::outln!("Search requires text or a search subcommand: match, calls, or rule.");
        return Ok(2);
    }
    if graph && semantic {
        crate::outln!("Choose only one search lane: --graph or --semantic.");
        return Ok(2);
    }
    if !graph && !graph_filters.is_empty() {
        crate::outln!("Graph filters require --graph.");
        return Ok(2);
    }
    let search_text = search_args.join(" ");
    let request = SearchRequest {
        lane: if graph {
            SearchLane::Graph
        } else if semantic {
            SearchLane::Semantic
        } else {
            SearchLane::Source
        },
        limit: matches
            .get_one::<i64>("limit")
            .copied()
            .unwrap_or(DEFAULT_SEARCH_LIMIT),
        include_tests: matches.get_flag("includeTests"),
        graph_filters,
    };
    let root = command_root(matches, ancestors)?;
    crate::outln!("Search: {search_text}");
    print_search(&root, &search_text, &request)?;
    Ok(0)
}
