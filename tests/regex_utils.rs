//! Table test for `regex_utils`: each row is an operation, a pattern and flags copied from the codebase or chosen for a JavaScript edge case, an input, an argument (replacement template, split limit, or group names), and the value Node printed for it.
//!
//! Row encodings: `test` and `compile` print `true`/`false` and `ok`/`error`; `exec` prints `[index, start byte, [[group, [start byte, end byte]] | null, ...], [named group | null, ...]]`; `match_all` prints `[[index, start byte, [group | null, ...]], ...]`; `replace` prints the result; `replace_with` replaces each match with `[match@index]`; `split` prints the pieces.

use codemap::regex_utils::{JsMatch, JsRegex};
use serde_json::{Value, json};

#[rustfmt::skip]
const ROWS: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("test", "(?<![\\w$])save(?![\\w$])", "", "def save(self):", "", "true"),
    ("test", "(?<![\\w$])save(?![\\w$])", "", "def save_base(self):", "", "false"),
    ("test", "(?<![\\w$])save(?![\\w$])", "", "obj.$save()", "", "false"),
    ("exec", "(?<![\\w$])save(?![\\w$])", "", "é save", "", "[2,3,[[\"save\",[3,7]]],[]]"),
    ("test", "^(?:__name__\\s*==\\s*([\"'])__main__\\1|([\"'])__main__\\2\\s*==\\s*__name__)$", "", "__name__ == \"__main__\"", "", "true"),
    ("test", "^(?:__name__\\s*==\\s*([\"'])__main__\\1|([\"'])__main__\\2\\s*==\\s*__name__)$", "", "__name__ == \"__main__'", "", "false"),
    ("exec", "^(?:__name__\\s*==\\s*([\"'])__main__\\1|([\"'])__main__\\2\\s*==\\s*__name__)$", "", "'__main__' == __name__", "", "[0,0,[[\"'__main__' == __name__\",[0,22]],null,[\"'\",[0,1]]],[]]"),
    ("replace_with", "[^\\P{Cc}\\t\\n\\r]|\\r(?!\\n)", "gu", "a\u{1b}[2J\u{d}\n\u{d}b\u{85}c\u{7f}", "", "a[\u{1b}@1][2J\u{d}\n[\u{d}@7]b[\u{85}@9]c[\u{7f}@11]"),
    ("test", "[^\\P{Cc}\\t\\n\\r]|\\r(?!\\n)", "gu", "tab\u{9}here\u{d}\n", "", "false"),
    ("exec", "[^\\P{Cc}\\t\\n\\r]|\\r(?!\\n)", "gu", "😀\u{7}", "", "[2,4,[[\"\\u0007\",[4,5]]],[]]"),
    ("replace", "^[^\\p{L}\\p{N}]+", "u", "— 🚀 Codemap", "", "Codemap"),
    ("replace", "^[^\\p{L}\\p{N}]+", "u", "**123** abc", "", "123** abc"),
    ("replace", "^[^\\p{L}\\p{N}]+", "u", "éclair", "", "éclair"),
    ("test", "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200c}\u{200d}]*$", "u", "#private", "", "true"),
    ("test", "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200c}\u{200d}]*$", "u", "café", "", "true"),
    ("test", "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200c}\u{200d}]*$", "u", "1abc", "", "false"),
    ("test", "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200c}\u{200d}]*$", "u", "𝑥Value", "", "true"),
    ("test", "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200c}\u{200d}]*$", "u", "a\u{200c}b", "", "true"),
    ("test", "^#?[\\p{ID_Start}$_][\\p{ID_Continue}$\u{200c}\u{200d}]*$", "u", "a-b", "", "false"),
    ("match_all", "(?<=\\$)\\w+", "g", "$a $bc d", "", "[[1,1,[\"a\"]],[4,4,[\"bc\"]]]"),
    ("match_all", "\\w+", "g", "naïve café", "", "[[0,0,[\"na\"]],[3,4,[\"ve\"]],[6,7,[\"caf\"]]]"),
    ("test", "\\d", "", "٣", "", "false"),
    ("test", "\\bcaf\\b", "", "café", "", "true"),
    ("test", "^\\s+$", "", "  \u{feff}　", "", "true"),
    ("test", "\\s", "", "\u{85}", "", "false"),
    ("test", "\\w", "iu", "ſ", "", "true"),
    ("match_all", "\\b[A-Za-z_][A-Za-z0-9_]*\\b", "g", "foo(bar_1, 2x) é_z", "", "[[0,0,[\"foo\"]],[4,4,[\"bar_1\"]],[16,17,[\"_z\"]]]"),
    ("test", "é", "i", "É", "", "true"),
    ("test", "σ", "i", "ς", "", "true"),
    ("test", "k", "i", "K", "", "false"),
    ("test", "k", "iu", "K", "", "true"),
    ("test", "ß", "iu", "ẞ", "", "true"),
    ("test", "ß", "i", "ẞ", "", "false"),
    ("test", "straße", "i", "STRASSE", "", "false"),
    ("test", "ǆ", "i", "ǅ", "", "true"),
    ("replace", "(?:)", "g", "abc", "-", "-a-b-c-"),
    ("replace", "(?:)", "gu", "a😀b", "-", "-a-😀-b-"),
    ("replace", "x*", "g", "axxb", "-", "-a--b-"),
    ("match_all", "\\b", "g", "ab cd", "", "[[0,0,[\"\"]],[2,2,[\"\"]],[3,3,[\"\"]],[5,5,[\"\"]]]"),
    ("match_all", "a*?", "g", "aa", "", "[[0,0,[\"\"]],[1,1,[\"\"]],[2,2,[\"\"]]]"),
    ("split", "(?:)", "", "abc", "", "[\"a\",\"b\",\"c\"]"),
    ("split", "x*", "", "axxb", "", "[\"a\",\"b\"]"),
    ("split", "(?:)", "u", "a😀", "", "[\"a\",\"😀\"]"),
    ("exec", "b", "", "😀b", "", "[2,4,[[\"b\",[4,5]]],[]]"),
    ("match_all", "[a-z]+", "g", "😀ab😀cd", "", "[[2,4,[\"ab\"]],[6,10,[\"cd\"]]]"),
    ("replace_with", "[a-z]+", "g", "😀ab𝑥cd", "", "😀[ab@2]𝑥[cd@6]"),
    ("test", "^.$", "u", "😀", "", "true"),
    ("exec", "\\d", "", "𝑥=1", "", "[3,5,[[\"1\",[5,6]]],[]]"),
    ("replace", "([a-z0-9])([A-Z])", "g", "fooBarBaz2Qux", "$1 $2", "foo Bar Baz2 Qux"),
    ("replace", "[.*+?^${}()|[\\]\\\\]", "g", "a.b*c(d)$", "\\$&", "a\\.b\\*c\\(d\\)\\$"),
    ("replace", "b", "", "abc", "[$$|$`|$'|$&]", "a[$|a|c|b]c"),
    ("replace", "(b)", "", "abc", "$10|$01|$0|$00|$2|$", "ab0|b|$0|$00|$2|$c"),
    ("replace", "(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)", "", "abcdefghijk", "$11-$10-$1x", "k-j-ax"),
    ("replace", "(?<word>b)", "", "abc", "<$<word>|$<missing>|$<word", "a<b||$<wordc"),
    ("replace", "(b)", "", "abc", "$<word>", "a$<word>c"),
    ("replace", "(b)|(z)", "", "abc", "[$2]", "a[]c"),
    ("replace", "\\s+", "", "a  b c", "_", "a_b c"),
    ("replace", "\\s+", "g", "a  b\n\u{9}c", " ", "a b c"),
    ("replace", "\\r\\n", "g", "a\u{d}\nb\u{d}\n", "\n", "a\nb\n"),
    ("replace_with", "[A-Z]", "g", "fileCountTotal", "", "file[C@4]ount[T@9]otal"),
    ("split", "\\r?\\n", "", "a\u{d}\nb\nc\n", "", "[\"a\",\"b\",\"c\",\"\"]"),
    ("split", "\\s+as\\s+", "", "foo as bar", "", "[\"foo\",\"bar\"]"),
    ("split", "[^a-z0-9]+", "", "foo-bar baz_", "", "[\"foo\",\"bar\",\"baz\",\"\"]"),
    ("split", "\\n\\s*\\n", "", "para one\nstill\n\n para two", "1", "[\"para one\\nstill\"]"),
    ("split", "(-)", "", "a-b-c", "", "[\"a\",\"-\",\"b\",\"-\",\"c\"]"),
    ("split", "(-)", "", "a-b-c", "2", "[\"a\",\"-\"]"),
    ("split", "[\\\\/]+", "", "/a//b\\c/", "", "[\"\",\"a\",\"b\",\"c\",\"\"]"),
    ("split", ",", "", "", "", "[\"\"]"),
    ("split", "(?:)", "", "", "", "[]"),
    ("split", "\\s+", "", "  lead trail ", "", "[\"\",\"lead\",\"trail\",\"\"]"),
    ("split", ",", "", "a,b", "0", "[]"),
    ("exec", "^name\\s*=\\s*[\"']([^\"']+)", "m", "[project]\nname = \"codemap\"\ndependencies = [\n  \"regress>=0.12\",\n  'serde',\n]\n[tool.x]\n", "", "[10,10,[[\"name = \\\"codemap\",[10,25]],[\"codemap\",[18,25]]],[]]"),
    ("exec", "^dependencies\\s*=\\s*\\[([\\s\\S]*?)^\\]", "m", "[project]\nname = \"codemap\"\ndependencies = [\n  \"regress>=0.12\",\n  'serde',\n]\n[tool.x]\n", "", "[27,27,[[\"dependencies = [\\n  \\\"regress>=0.12\\\",\\n  'serde',\\n]\",[27,75]],[\"\\n  \\\"regress>=0.12\\\",\\n  'serde',\\n\",[43,74]]],[]]"),
    ("exec", "^\\[project\\]\\s*$", "m", "x = 1\n[project]\nname", "", "[6,6,[[\"[project]\",[6,15]]],[]]"),
    ("exec", "^(\\d+)-(\\d+)$", "", "12-34", "", "[0,0,[[\"12-34\",[0,5]],[\"12\",[0,2]],[\"34\",[3,5]]],[]]"),
    ("exec", "^(`{3,}|~{3,})(.*)$", "", "```rust", "", "[0,0,[[\"```rust\",[0,7]],[\"```\",[0,3]],[\"rust\",[3,7]]],[]]"),
    ("exec", "^([A-Za-z]*)(\"\"\"|'''|\"|')", "", "rb\"\"\"doc\"\"\"", "", "[0,0,[[\"rb\\\"\\\"\\\"\",[0,5]],[\"rb\",[0,2]],[\"\\\"\\\"\\\"\",[2,5]]],[]]"),
    ("exec", "^.*?[.!?](?:\\s|$)", "", "Première phrase. Second.", "", "[0,0,[[\"Première phrase. \",[0,18]]],[]]"),
    ("exec", "^(?:[A-Za-z_$][\\w$]*\\.)*([A-Za-z_$][\\w$]*)\\.([A-Za-z_$][\\w$]*)$", "", "pkg.Model.save", "", "[0,0,[[\"pkg.Model.save\",[0,14]],[\"Model\",[4,9]],[\"save\",[10,14]]],[]]"),
    ("exec", "(?<owner>[A-Z]\\w*)\\.(?<member>\\w+)", "", "call Model.save()", "owner,member,absent", "[5,5,[[\"Model.save\",[5,15]],[\"Model\",[5,10]],[\"save\",[11,15]]],[\"Model\",\"save\",null]]"),
    ("exec", "x", "", "abc", "", "null"),
    ("match_all", "^\\s*from\\s+(\\.[\\w.]*)\\s+import\\s+([^\\n]+)", "gm", "from .a import b\nx = 1\n  from .pkg.mod import c as d, e\n", "", "[[0,0,[\"from .a import b\",\".a\",\"b\"]],[23,23,[\"  from .pkg.mod import c as d, e\",\".pkg.mod\",\"c as d, e\"]]]"),
    ("match_all", "[\"']([A-Za-z0-9_.-]+)", "g", "\n  \"regress>=0.12\",\n  'serde',\n", "", "[[3,3,[\"\\\"regress\",\"regress\"]],[22,22,[\"'serde\",\"serde\"]]]"),
    ("test", "^src/.*\\.ts$", "", "src/a/b.ts", "", "true"),
    ("test", "^src/.*\\.ts$", "", "src/a/b.tsx", "", "false"),
    ("compile", "(", "", "", "", "error"),
    ("compile", "a[", "", "", "", "error"),
    ("compile", "[z-a]", "", "", "", "error"),
    ("compile", "(?<n>a)\\k<n>", "", "", "", "ok"),
    ("compile", "save(", "", "", "", "error"),
    ("compile", "a{2,1}", "", "", "", "error"),
];

#[test]
fn regex_operations_match_javascript() {
    let failures: Vec<String> = ROWS
        .iter()
        .filter_map(|&(op, pattern, flags, input, arg, expected)| {
            let actual = run(op, pattern, flags, input, arg, expected);
            (actual != expected).then(|| format!("{op} /{pattern}/{flags} on {input:?} ({arg:?}): expected {expected:?}, got {actual:?}"))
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

/// Renders one operation as its row encodes it; group counts come from the expected value, since a match does not expose how many groups the pattern has.
fn run(op: &str, pattern: &str, flags: &str, input: &str, arg: &str, expected: &str) -> String {
    if op == "compile" {
        return if JsRegex::try_new(pattern, flags).is_ok() {
            "ok"
        } else {
            "error"
        }
        .to_string();
    }
    let regex = JsRegex::new(pattern, flags);
    match op {
        "test" => regex.test(input).to_string(),
        "exec" => {
            let Some(found) = regex.exec(input) else {
                return "null".to_string();
            };
            let expected: Value = serde_json::from_str(expected).unwrap();
            let group_count = expected[2].as_array().unwrap().len();
            assert_eq!(found.group(group_count), None);
            let groups: Vec<Value> = (0..group_count)
                .map(
                    |number| match (found.group(number), found.group_range(number)) {
                        (Some(text), Some(range)) => json!([text, [range.start, range.end]]),
                        _ => Value::Null,
                    },
                )
                .collect();
            let named: Vec<Value> = arg
                .split(',')
                .filter(|name| !name.is_empty())
                .map(|name| {
                    assert_eq!(
                        found.named_group(name).is_some(),
                        found.named_group_range(name).is_some()
                    );
                    json!(found.named_group(name))
                })
                .collect();
            assert_eq!(found.as_str(), &input[found.range()]);
            json!([found.index(), found.range().start, groups, named]).to_string()
        }
        "match_all" => {
            let expected: Value = serde_json::from_str(expected).unwrap();
            let group_count = expected
                .get(0)
                .map_or(1, |first| first[2].as_array().unwrap().len());
            let matches: Vec<Value> = regex
                .match_all(input)
                .map(|found| {
                    json!([
                        found.index(),
                        found.range().start,
                        groups_text(&found, group_count)
                    ])
                })
                .collect();
            json!(matches).to_string()
        }
        "replace" => regex.replace(input, arg),
        "replace_with" => regex.replace_with(input, |found| {
            format!("[{}@{}]", found.as_str(), found.index())
        }),
        "split" => {
            let limit = (!arg.is_empty()).then(|| arg.parse().unwrap());
            json!(regex.split(input, limit)).to_string()
        }
        _ => panic!("unknown operation {op}"),
    }
}

fn groups_text(found: &JsMatch, group_count: usize) -> Vec<Option<String>> {
    (0..group_count)
        .map(|number| found.group(number).map(str::to_string))
        .collect()
}
