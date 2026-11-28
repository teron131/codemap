//! Checks the JavaScript string helpers against the values Node prints for the same inputs.

use std::cmp::Ordering;
use std::fs;
use std::path::Path;

use codemap::text_utils::{
    compare_text, escape_regex, extent_samples, js_trim, js_trim_end, js_trim_start,
    read_text_lossy, split_lines, unique_strings, utf16_len, utf16_slice,
};

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn compare_text_matches_node() {
    let rows: &[(&str, &str, Ordering)] = &[
        ("a", "b", Ordering::Less),
        ("b", "a", Ordering::Greater),
        ("a", "a", Ordering::Equal),
        ("", "a", Ordering::Less),
        ("Z", "a", Ordering::Less),
        ("\u{E9}", "z", Ordering::Greater),
        ("\u{1F600}", "\u{FF5E}", Ordering::Less),
        ("a\u{1F600}", "a\u{FF5E}", Ordering::Less),
        ("ab", "a", Ordering::Greater),
    ];
    for &(left, right, expected) in rows {
        assert_eq!(
            compare_text(left, right),
            expected,
            "compare_text({left:?}, {right:?})"
        );
    }
}

#[test]
fn escape_regex_matches_node() {
    let rows: &[(&str, &str)] = &[
        ("a.b*c", "a\\.b\\*c"),
        ("[x](y)", "\\[x\\]\\(y\\)"),
        ("$^{}|\\?+", "\\$\\^\\{\\}\\|\\\\\\?\\+"),
        ("plain", "plain"),
        ("\u{65E5}\u{672C}.\u{8A9E}", "\u{65E5}\u{672C}\\.\u{8A9E}"),
    ];
    for &(value, expected) in rows {
        assert_eq!(escape_regex(value), expected);
    }
}

#[test]
fn string_collections_match_node() {
    let unique_rows: &[(&[&str], &[&str])] = &[
        (&["b", "a", "b", "", "a"], &["b", "a", ""]),
        (&[], &[]),
        (&["x"], &["x"]),
    ];
    for &(values, expected) in unique_rows {
        assert_eq!(
            unique_strings(&owned(values)),
            owned(expected),
            "unique_strings({values:?})"
        );
    }
    let extent_rows: &[(&[&str], &[&str])] = &[
        (&["a", "b", "c", "d", "e"], &["a", "c", "e"]),
        (&["a", "b"], &["a", "b"]),
        (&["", "a", "b"], &["", "a", "b"]),
        (&["a", "b", "c", "d"], &["a", "b", "d"]),
        (&["x", "x", "x", "x"], &["x"]),
        (&["", "", "x", "y"], &["y"]),
        (&["", "", "", ""], &[]),
    ];
    for &(values, expected) in extent_rows {
        assert_eq!(
            extent_samples(&owned(values)),
            owned(expected),
            "extent_samples({values:?})"
        );
    }
}

#[test]
fn js_trim_matches_node() {
    let rows: &[(&str, &str, &str, &str)] = &[
        ("\u{FEFF}abc\u{FEFF}", "abc", "abc\u{FEFF}", "\u{FEFF}abc"),
        (
            "\u{85}abc\u{85}",
            "\u{85}abc\u{85}",
            "\u{85}abc\u{85}",
            "\u{85}abc\u{85}",
        ),
        ("\u{A0}x\u{A0}", "x", "x\u{A0}", "\u{A0}x"),
        ("\u{2028}y\u{2029}", "y", "y\u{2029}", "\u{2028}y"),
        (
            " \u{9}\u{A} z \u{D}\u{A}",
            "z",
            "z \u{D}\u{A}",
            " \u{9}\u{A} z",
        ),
        (
            "\u{3000}\u{200B}q\u{205F}",
            "\u{200B}q",
            "\u{200B}q\u{205F}",
            "\u{3000}\u{200B}q",
        ),
        ("\u{B}\u{C}v\u{1680}", "v", "v\u{1680}", "\u{B}\u{C}v"),
        ("", "", "", ""),
        ("   ", "", "", ""),
    ];
    for &(text, both, start, end) in rows {
        assert_eq!(js_trim(text), both, "js_trim({text:?})");
        assert_eq!(js_trim_start(text), start, "js_trim_start({text:?})");
        assert_eq!(js_trim_end(text), end, "js_trim_end({text:?})");
    }
}

#[test]
fn utf16_len_matches_node() {
    let rows: &[(&str, usize)] = &[
        ("", 0),
        ("abc", 3),
        ("\u{E9}", 1),
        ("\u{1F600}", 2),
        ("a\u{1F600}b", 4),
        ("\u{65E5}\u{672C}", 2),
    ];
    for &(text, expected) in rows {
        assert_eq!(utf16_len(text), expected, "utf16_len({text:?})");
    }
}

#[test]
fn utf16_slice_matches_node() {
    let rows: &[(&str, isize, Option<isize>, &str)] = &[
        ("hello", 1, Some(3), "el"),
        ("hello", -3, None, "llo"),
        ("hello", 0, Some(-1), "hell"),
        ("hello", 10, None, ""),
        ("hello", -10, Some(2), "he"),
        ("hello", 3, Some(1), ""),
        ("hello", 2, Some(2), ""),
        ("a\u{1F600}b", 0, Some(2), "a\u{FFFD}"),
        ("a\u{1F600}b", 2, None, "\u{FFFD}b"),
        ("a\u{1F600}b", 1, Some(3), "\u{1F600}"),
        ("a\u{1F600}b", -2, None, "\u{FFFD}b"),
        ("\u{65E5}\u{672C}\u{8A9E}", 1, Some(-1), "\u{672C}"),
    ];
    for &(text, start, end, expected) in rows {
        assert_eq!(
            utf16_slice(text, start, end),
            expected,
            "utf16_slice({text:?}, {start}, {end:?})"
        );
    }
}

#[test]
fn split_lines_matches_node() {
    let rows: &[(&str, &[&str])] = &[
        ("", &[""]),
        ("a", &["a"]),
        ("a\n", &["a", ""]),
        ("a\r\nb", &["a", "b"]),
        ("a\rb", &["a\rb"]),
        ("\n", &["", ""]),
        ("a\r\r\nb", &["a\r", "b"]),
    ];
    for &(text, expected) in rows {
        assert_eq!(split_lines(text), expected, "split_lines({text:?})");
    }
}

#[test]
fn read_text_lossy_matches_node() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("read_text_lossy.bin");
    fs::write(
        &path,
        [
            0xef, 0xbb, 0xbf, 0x6f, 0x6b, 0xff, 0x20, 0xc0, 0x80, 0x20, 0xed, 0xa0, 0x80, 0x20,
            0xf0, 0x9f, 0x98, 0x20, 0xf4, 0x90, 0x80, 0x80, 0x20, 0xc3, 0xa9, 0x0d, 0x0a, 0x65,
            0x6e, 0x64, 0xe2, 0x82,
        ],
    )
    .unwrap();
    assert_eq!(
        read_text_lossy(&path).unwrap(),
        "\u{FEFF}ok\u{FFFD} \u{FFFD}\u{FFFD} \u{FFFD}\u{FFFD}\u{FFFD} \u{FFFD} \u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD} \u{E9}\u{D}\u{A}end\u{FFFD}"
    );
}
