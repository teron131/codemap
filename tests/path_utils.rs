//! Table test for `path_utils`: each row is a function, its arguments, and the value Node's `path` module or the original path helpers printed for them, with the working directory and home directory written as `{cwd}` and `{home}`.

use codemap::path_utils;

#[rustfmt::skip]
const ROWS: &[(&str, &[&str], &str)] = &[
    ("join", &["a", "b"], "a/b"),
    ("join", &["a/", "/b"], "a/b"),
    ("join", &["/a", "../b"], "/b"),
    ("join", &["a", "..", ".."], ".."),
    ("join", &["", ""], "."),
    ("join", &[], "."),
    ("join", &["./a", "./b/"], "a/b/"),
    ("join", &["a", "", "b"], "a/b"),
    ("join", &["/", "a"], "/a"),
    ("join", &["a//b", "c/."], "a/b/c"),
    ("join", &["..", "a"], "../a"),
    ("join", &["/..", "a"], "/a"),
    ("normalize", &[""], "."),
    ("normalize", &["."], "."),
    ("normalize", &["./"], "./"),
    ("normalize", &["a/./b/../c"], "a/c"),
    ("normalize", &["/../a"], "/a"),
    ("normalize", &["../../a/.."], "../.."),
    ("normalize", &["a//b///"], "a/b/"),
    ("normalize", &["/a/b/../../.."], "/"),
    ("normalize", &["a/.."], "."),
    ("normalize", &["a/../"], "./"),
    ("normalize", &["//a"], "/a"),
    ("normalize", &["./.hidden/"], ".hidden/"),
    ("normalize", &["a/b/../../../c"], "../c"),
    ("normalize", &["../.."], "../.."),
    ("normalize", &["a/..b/..."], "a/..b/..."),
    ("normalize", &["é/../ü/./x"], "ü/x"),
    ("resolve", &["/a/b", "../c"], "/a/c"),
    ("resolve", &["/a", "/b", "c"], "/b/c"),
    ("resolve", &["a/b"], "{cwd}/a/b"),
    ("resolve", &[""], "{cwd}"),
    ("resolve", &["/a/b/"], "/a/b"),
    ("resolve", &["/"], "/"),
    ("resolve", &["/a", "..", "..", ".."], "/"),
    ("resolve", &[], "{cwd}"),
    ("relative", &["/a/b/c", "/a/b/d"], "../d"),
    ("relative", &["/a/b", "/a/b/c/d"], "c/d"),
    ("relative", &["/a/b/c/d", "/a/b"], "../.."),
    ("relative", &["/a/b", "/a/b"], ""),
    ("relative", &["/a/bc", "/a/b"], "../b"),
    ("relative", &["/a/b", "/a/bc"], "../bc"),
    ("relative", &["/", "/a/b"], "a/b"),
    ("relative", &["/a/b", "/"], "../.."),
    ("relative", &["/x/y", "/a/b"], "../../a/b"),
    ("relative", &["a", "b"], "../b"),
    ("relative", &["/a/b/", "/a/b/c/"], "c"),
    ("relative", &["", "src"], "src"),
    ("relative", &["/é/ä", "/é/ö/x"], "../ö/x"),
    ("dirname", &[""], "."),
    ("dirname", &["a"], "."),
    ("dirname", &["/a"], "/"),
    ("dirname", &["/a/b/"], "/a"),
    ("dirname", &["a/b/c"], "a/b"),
    ("dirname", &["//"], "/"),
    ("dirname", &["/"], "/"),
    ("dirname", &["//a"], "//"),
    ("dirname", &["a//b"], "a/"),
    ("dirname", &["./a"], "."),
    ("basename", &["/a/b.ts"], "b.ts"),
    ("basename", &["/a/b/"], "b"),
    ("basename", &[""], ""),
    ("basename", &["/"], ""),
    ("basename", &["a"], "a"),
    ("basename", &["file.test.ts", ".ts"], "file.test"),
    ("basename", &["file.ts", "file.ts"], ""),
    ("basename", &["/a/b.ts", "b.ts"], "b.ts"),
    ("basename", &[".ts", ".ts"], ""),
    ("basename", &["a.ts/", ".ts"], "a"),
    ("basename", &["a.tsx", ".ts"], "a.tsx"),
    ("basename", &["///", "x"], "///"),
    ("basename", &["é.rs", ".rs"], "é"),
    ("basename", &["a/b", ""], "b"),
    ("basename", &["/a/xb", "ab"], "xb"),
    ("basename", &["b", "ab"], "b"),
    ("extname", &["a.ts"], ".ts"),
    ("extname", &["a.test.ts"], ".ts"),
    ("extname", &[".env"], ""),
    ("extname", &[".env.local"], ".local"),
    ("extname", &[".."], ""),
    ("extname", &["."], ""),
    ("extname", &["a."], "."),
    ("extname", &["a/.b"], ""),
    ("extname", &["a.b/c"], ""),
    ("extname", &["a.b/"], ".b"),
    ("extname", &["README"], ""),
    ("extname", &["..ts"], ".ts"),
    ("extname", &["a..b"], ".b"),
    ("extname", &["/x/.d.ts"], ".ts"),
    ("extname", &[""], ""),
    ("is_absolute", &["/a"], "true"),
    ("is_absolute", &["a"], "false"),
    ("is_absolute", &[""], "false"),
    ("is_absolute", &["./a"], "false"),
    ("sep", &[], "/"),
    ("expand_user", &["~"], "{home}"),
    ("expand_user", &["~/x/../y"], "{home}/y"),
    ("expand_user", &["~other/x"], "~other/x"),
    ("expand_user", &["a/~"], "a/~"),
    ("is_file", &["Cargo.toml"], "true"),
    ("is_file", &["src"], "false"),
    ("is_file", &["missing.txt"], "false"),
    ("is_directory", &["src"], "true"),
    ("is_directory", &["Cargo.toml"], "false"),
    ("canonical_path", &["src/../src"], "{cwd}/src"),
    ("canonical_path", &["missing/../x/"], "{cwd}/x"),
    ("git_checkout_root", &["src"], "{cwd}"),
    ("git_checkout_root", &["/"], "null"),
    ("path_depth", &["a/b/c"], "3"),
    ("path_depth", &["/a//b/"], "2"),
    ("path_depth", &[""], "0"),
    ("is_within_directory", &["src/a.ts", "src"], "true"),
    ("is_within_directory", &["src", "src"], "true"),
    ("is_within_directory", &["srcx/a.ts", "src"], "false"),
    ("is_within_directory", &["a", ""], "true"),
];

#[test]
fn path_functions_match_node() {
    let cwd = std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let home = std::env::var("HOME").unwrap();
    let failures: Vec<String> = ROWS
        .iter()
        .filter_map(|&(op, args, expected)| {
            let expected = expected.replace("{cwd}", &cwd).replace("{home}", &home);
            let actual = run(op, args);
            (actual != expected)
                .then(|| format!("{op}({args:?}): expected {expected:?}, got {actual:?}"))
        })
        .collect();
    assert!(ROWS.len() >= 40);
    assert!(
        failures.is_empty(),
        "{} of {} rows differ:\n{}",
        failures.len(),
        ROWS.len(),
        failures.join("\n")
    );
}

fn run(op: &str, args: &[&str]) -> String {
    match op {
        "join" => path_utils::join(args),
        "normalize" => path_utils::normalize(args[0]),
        "resolve" => path_utils::resolve(args),
        "relative" => path_utils::relative(args[0], args[1]),
        "dirname" => path_utils::dirname(args[0]),
        "basename" => path_utils::basename(args[0], args.get(1).copied()),
        "extname" => path_utils::extname(args[0]),
        "is_absolute" => path_utils::is_absolute(args[0]).to_string(),
        "sep" => path_utils::SEP.to_string(),
        "expand_user" => path_utils::expand_user(args[0]),
        "is_file" => path_utils::is_file(args[0]).to_string(),
        "is_directory" => path_utils::is_directory(args[0]).to_string(),
        "canonical_path" => path_utils::canonical_path(args[0]),
        "git_checkout_root" => {
            path_utils::git_checkout_root(args[0]).unwrap_or_else(|| "null".to_string())
        }
        "path_depth" => path_utils::path_depth(args[0]).to_string(),
        "is_within_directory" => path_utils::is_within_directory(args[0], args[1]).to_string(),
        _ => panic!("unknown function {op}"),
    }
}
