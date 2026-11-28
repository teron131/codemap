//! Checks the JSON narrowing helpers and number serialization against the values Node prints for the same inputs.

use codemap::json_utils::{
    array_value, field, js_number_value, nonblank_string, nonempty_string, number_field,
    number_value, record_value, serialize_js_number,
};
use serde::Serialize;
use serde_json::{Value, json};

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn number_value_matches_node() {
    let rows: &[(&str, f64)] = &[
        ("null", 0_f64),
        ("true", 1_f64),
        ("false", 0_f64),
        ("0", 0_f64),
        ("-0", -0.0_f64),
        ("1.5", 1.5_f64),
        ("-2", -2_f64),
        ("12345678901234567890", 12345678901234567000_f64),
        ("\"12\"", 12_f64),
        ("\"\"", 0_f64),
        ("\"  3.5 \"", 3.5_f64),
        ("\"abc\"", f64::NAN),
        ("\"0x1F\"", 31_f64),
        ("[]", 0_f64),
        ("[5]", 5_f64),
        ("[\"7\"]", 7_f64),
        ("[1,2]", f64::NAN),
        ("[null]", 0_f64),
        ("[[2]]", 2_f64),
        ("[[1],[]]", f64::NAN),
        ("[true]", f64::NAN),
        ("[1.5e-7]", 1.5e-7_f64),
        ("[{}]", f64::NAN),
        ("{}", f64::NAN),
        ("{\"a\":1}", f64::NAN),
    ];
    for &(text, expected) in rows {
        let actual = number_value(&parse(text));
        assert!(
            actual.to_bits() == expected.to_bits() || (actual.is_nan() && expected.is_nan()),
            "number_value({text}) = {actual:?}, expected {expected:?}"
        );
    }
    assert_eq!(number_value(&json!({})["missing"]), 0_f64);
}

/// JSON text, then what Node gives for `stringField`, `nonblankString`, `numberField`, the key count of `recordValue`, and the length of `arrayValue`.
type FieldRow<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<f64>,
    usize,
    usize,
);

#[test]
fn field_readers_match_node() {
    let rows: &[FieldRow] = &[
        ("\"\"", None, None, None, 0, 0),
        ("\"x\"", Some("x"), Some("x"), None, 0, 0),
        ("\" \"", Some(" "), None, None, 0, 0),
        ("\"\\ufeff\"", Some("\u{FEFF}"), None, None, 0, 0),
        ("\"\\u0085\"", Some("\u{85}"), Some("\u{85}"), None, 0, 0),
        ("\" a \"", Some(" a "), Some(" a "), None, 0, 0),
        ("5", None, None, Some(5_f64), 0, 0),
        ("null", None, None, None, 0, 0),
        ("{}", None, None, None, 0, 0),
        ("[1,2]", None, None, None, 0, 2),
        ("{\"a\":1,\"b\":2}", None, None, None, 2, 0),
    ];
    for &(text, string, nonblank, number, record_len, array_len) in rows {
        let value = parse(text);
        assert_eq!(nonempty_string(&value), string, "nonempty_string({text})");
        assert_eq!(nonblank_string(&value), nonblank, "nonblank_string({text})");
        assert_eq!(number_field(&value), number, "number_field({text})");
        assert_eq!(
            record_value(&value).len(),
            record_len,
            "record_value({text})"
        );
        assert_eq!(array_value(&value).len(), array_len, "array_value({text})");
    }
    let record = parse("{\"a\":1}");
    assert_eq!(field(record_value(&record), "a"), &json!(1));
    assert_eq!(field(record_value(&record), "b"), &Value::Null);
}

#[test]
fn js_number_value_matches_json_stringify() {
    let rows: &[(f64, &str)] = &[
        (0_f64, "0"),
        (-0.0_f64, "0"),
        (2_f64, "2"),
        (-3_f64, "-3"),
        (2.5_f64, "2.5"),
        (0.1_f64, "0.1"),
        (0.00001_f64, "0.00001"),
        (1e-7_f64, "1e-7"),
        (1.5e-7_f64, "1.5e-7"),
        (123.456_f64, "123.456"),
        (9007199254740992_f64, "9007199254740992"),
        (1000000000000000000_f64, "1000000000000000000"),
        (-1000000000000000000_f64, "-1000000000000000000"),
        (9223372036854776000_f64, "9223372036854776000"),
        (1e+21_f64, "1e+21"),
        (1.5e+22_f64, "1.5e+22"),
        (f64::NAN, "null"),
        (f64::INFINITY, "null"),
        (f64::NEG_INFINITY, "null"),
    ];
    for &(value, expected) in rows {
        assert_eq!(
            serde_json::to_string(&js_number_value(value)).unwrap(),
            expected,
            "js_number_value({value:?})"
        );
    }

    #[derive(Serialize)]
    struct Row {
        #[serde(serialize_with = "serialize_js_number")]
        whole: f64,
        #[serde(serialize_with = "serialize_js_number")]
        fraction: f64,
        #[serde(serialize_with = "serialize_js_number")]
        missing: f64,
    }
    let row = Row {
        whole: 2.0,
        fraction: 0.25,
        missing: f64::NAN,
    };
    assert_eq!(
        serde_json::to_string(&row).unwrap(),
        "{\"whole\":2,\"fraction\":0.25,\"missing\":null}"
    );
}
