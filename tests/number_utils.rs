//! Checks the JavaScript number helpers against the values Node prints for the same inputs.

use codemap::number_utils::{number_to_string, parse_int, to_fixed, to_number, to_precision};

fn same_number(actual: f64, expected: f64) -> bool {
    actual.to_bits() == expected.to_bits() || (actual.is_nan() && expected.is_nan())
}

#[test]
fn number_to_string_matches_node() {
    let rows: &[(f64, &str)] = &[
        (0_f64, "0"),
        (-0.0_f64, "0"),
        (1_f64, "1"),
        (-1_f64, "-1"),
        (0.1_f64, "0.1"),
        (1.5_f64, "1.5"),
        (0.30000000000000004_f64, "0.30000000000000004"),
        (0.3333333333333333_f64, "0.3333333333333333"),
        (123456789012_f64, "123456789012"),
        (9007199254740992_f64, "9007199254740992"),
        (999999999999999900000_f64, "999999999999999900000"),
        (1.5e+21_f64, "1.5e+21"),
        (1.23e+22_f64, "1.23e+22"),
        (0.000001_f64, "0.000001"),
        (0.000001234_f64, "0.000001234"),
        (1e-7_f64, "1e-7"),
        (1.5e-7_f64, "1.5e-7"),
        (123.456_f64, "123.456"),
        (-123.456_f64, "-123.456"),
        (5e-324_f64, "5e-324"),
        (1.7976931348623157e+308_f64, "1.7976931348623157e+308"),
        (f64::NAN, "NaN"),
        (f64::INFINITY, "Infinity"),
        (f64::NEG_INFINITY, "-Infinity"),
    ];
    for &(value, expected) in rows {
        assert_eq!(
            number_to_string(value),
            expected,
            "number_to_string({value:?})"
        );
    }
}

#[test]
fn to_fixed_matches_node() {
    let rows: &[(f64, usize, &str)] = &[
        (0.125_f64, 2, "0.13"),
        (2.5_f64, 0, "3"),
        (1.005_f64, 2, "1.00"),
        (0.5_f64, 0, "1"),
        (-0.5_f64, 0, "-1"),
        (-1.5_f64, 0, "-2"),
        (1.45_f64, 1, "1.4"),
        (-0.0_f64, 2, "0.00"),
        (0_f64, 0, "0"),
        (9.5_f64, 0, "10"),
        (0.96_f64, 1, "1.0"),
        (2.345_f64, 2, "2.35"),
        (2.675_f64, 2, "2.67"),
        (1.25_f64, 1, "1.3"),
        (8.345_f64, 2, "8.35"),
        (123.456_f64, 10, "123.4560000000"),
        (0.000001_f64, 7, "0.0000010"),
        (1e-10_f64, 3, "0.000"),
        (-1e-10_f64, 3, "-0.000"),
        (12345.6789_f64, 0, "12346"),
        (0.3_f64, 20, "0.29999999999999998890"),
        (5e-324_f64, 2, "0.00"),
        (100000000000000000000_f64, 2, "100000000000000000000.00"),
        (1e+21_f64, 2, "1e+21"),
        (-1.23e+21_f64, 1, "-1.23e+21"),
        (f64::NAN, 2, "NaN"),
        (f64::INFINITY, 1, "Infinity"),
        (f64::NEG_INFINITY, 0, "-Infinity"),
    ];
    for &(value, digits, expected) in rows {
        assert_eq!(
            to_fixed(value, digits),
            expected,
            "to_fixed({value:?}, {digits})"
        );
    }
}

#[test]
fn to_precision_matches_node() {
    let rows: &[(f64, usize, &str)] = &[
        (0.125_f64, 2, "0.13"),
        (2.5_f64, 1, "3"),
        (-2.5_f64, 1, "-3"),
        (1.005_f64, 3, "1.00"),
        (0.5_f64, 1, "0.5"),
        (-0.5_f64, 1, "-0.5"),
        (123456_f64, 2, "1.2e+5"),
        (123456_f64, 6, "123456"),
        (0.000001234_f64, 2, "0.0000012"),
        (1.234e-7_f64, 2, "1.2e-7"),
        (1.5_f64, 6, "1.50000"),
        (-0.0_f64, 3, "0.00"),
        (0_f64, 1, "0"),
        (99.95_f64, 3, "100"),
        (9.995_f64, 3, "9.99"),
        (999.5_f64, 3, "1.00e+3"),
        (1e+21_f64, 6, "1.00000e+21"),
        (0.3333333333333333_f64, 6, "0.333333"),
        (5e-324_f64, 3, "4.94e-324"),
        (1.7976931348623157e+308_f64, 6, "1.79769e+308"),
        (1234.5678_f64, 6, "1234.57"),
        (0.000123456789_f64, 6, "0.000123457"),
        (1.16666666_f64, 6, "1.16667"),
        (f64::NAN, 3, "NaN"),
        (f64::NEG_INFINITY, 2, "-Infinity"),
    ];
    for &(value, precision, expected) in rows {
        assert_eq!(
            to_precision(value, precision),
            expected,
            "to_precision({value:?}, {precision})"
        );
    }
}

#[test]
fn to_number_matches_node() {
    let rows: &[(&str, f64)] = &[
        ("", 0_f64),
        ("  12  ", 12_f64),
        ("0x10", 16_f64),
        ("1e3", 1000_f64),
        ("abc", f64::NAN),
        ("12px", f64::NAN),
        ("+1.5", 1.5_f64),
        ("-Infinity", f64::NEG_INFINITY),
        ("Infinity", f64::INFINITY),
        ("infinity", f64::NAN),
        ("inf", f64::NAN),
        ("nan", f64::NAN),
        ("NaN", f64::NAN),
        ("0b101", 5_f64),
        ("0o17", 15_f64),
        ("0X1f", 31_f64),
        ("-0x10", f64::NAN),
        ("0x", f64::NAN),
        ("0xg", f64::NAN),
        ("1_000", f64::NAN),
        (".5", 0.5_f64),
        ("5.", 5_f64),
        ("5.e3", 5000_f64),
        (".", f64::NAN),
        ("1e", f64::NAN),
        ("e5", f64::NAN),
        ("1e+2", 100_f64),
        ("1E-2", 0.01_f64),
        ("-0", -0.0_f64),
        ("00012", 12_f64),
        ("  \u{A}\u{9} 7 \u{2028}", 7_f64),
        ("\u{FEFF}5", 5_f64),
        ("\u{85}5", f64::NAN),
        ("\u{A0} 3 \u{3000}", 3_f64),
        ("1.7976931348623159e308", f64::INFINITY),
        ("1e-400", 0_f64),
        ("0xFFFFFFFFFFFFFFFFFFFF", 1.2089258196146292e+24_f64),
        ("1.2.3", f64::NAN),
        ("--1", f64::NAN),
        ("- 1", f64::NAN),
        ("12345678901234567890123", 1.2345678901234568e+22_f64),
    ];
    for &(text, expected) in rows {
        let actual = to_number(text);
        assert!(
            same_number(actual, expected),
            "to_number({text:?}) = {actual:?}, expected {expected:?}"
        );
    }
}

#[test]
fn parse_int_matches_node() {
    let rows: &[(&str, f64)] = &[
        ("  42abc", 42_f64),
        ("-0", -0.0_f64),
        ("abc", f64::NAN),
        ("", f64::NAN),
        ("3.9", 3_f64),
        ("+7", 7_f64),
        ("-12px", -12_f64),
        ("0x10", 0_f64),
        ("1e3", 1_f64),
        ("\u{FEFF} 12", 12_f64),
        ("\u{85} 12", f64::NAN),
        ("99999999999999999999999", 1e+23_f64),
        ("-", f64::NAN),
        ("  -12 ", -12_f64),
    ];
    for &(text, expected) in rows {
        let actual = parse_int(text);
        assert!(
            same_number(actual, expected),
            "parse_int({text:?}) = {actual:?}, expected {expected:?}"
        );
    }
}
