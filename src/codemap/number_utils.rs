//! JavaScript number semantics: Number-to-String, `toFixed`, `toPrecision`, `Number(string)`, `Number.parseInt`, and `left - right` as a sort comparator, reproduced exactly because their text and the orders they set reach output byte for byte.

use std::cmp::Ordering;

use crate::text_utils::{js_trim, js_trim_start};

/// ECMAScript Number-to-String: the shortest digits that round-trip, no fraction on whole values, exponent form from 1e21 and below 1e-6 (`1e+21`, `1.5e-7`), and `-0` as `0`.
pub fn number_to_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    if value.is_infinite() {
        return format!("{sign}Infinity");
    }
    // `{:e}` prints the shortest round-trip digits as one digit, an optional fraction, and the exponent: `1234.5` → `1.2345e3`.
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let digits = mantissa.replace('.', "");
    let digit_count = digits.len() as i32;
    // The decimal point sits after `point` digits: 1234.5 has point 4, 0.05 has point -1.
    let point = exponent.parse::<i32>().unwrap() + 1;
    let body = if digit_count <= point && point <= 21 {
        digits + &"0".repeat((point - digit_count) as usize)
    } else if 0 < point && point <= 21 {
        let (whole, fraction) = digits.split_at(point as usize);
        format!("{whole}.{fraction}")
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat(point.unsigned_abs() as usize))
    } else {
        exponential(&digits, point - 1)
    };
    format!("{sign}{body}")
}

/// `Number.prototype.toFixed`: the exact value rounded to `digits` fraction digits with an exact half rounding up, so `0.125` → `0.13` while `1.005`, stored just below the half, → `1.00`. Values from 1e21 and non-finite values print as `number_to_string`.
pub fn to_fixed(value: f64, digits: usize) -> String {
    if !value.is_finite() || value.abs() >= 1e21 {
        return number_to_string(value);
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let (whole, fraction) = exact_decimal(value.abs());
    let rounded = round_half_up(
        format!("{whole}{fraction}").as_bytes(),
        whole.len() + digits,
    );
    let (whole, fraction) = rounded.split_at(rounded.len() - digits);
    if digits == 0 {
        return format!("{sign}{whole}");
    }
    format!("{sign}{whole}.{fraction}")
}

/// `Number.prototype.toPrecision` for a precision of 1 to 100: `precision` significant digits of the exact value, an exact half rounding up, in exponent form when the exponent is below -6 or at least `precision` (`123456` at 2 → `1.2e+5`).
pub fn to_precision(value: f64, precision: usize) -> String {
    if !value.is_finite() {
        return number_to_string(value);
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let (digits, exponent) = if value == 0.0 {
        ("0".repeat(precision), 0)
    } else {
        let (whole, fraction) = exact_decimal(value.abs());
        let all = format!("{whole}{fraction}");
        let leading_zeros = all.bytes().take_while(|digit| *digit == b'0').count();
        let mut exponent = whole.len() as i32 - leading_zeros as i32 - 1;
        let mut rounded = round_half_up(&all.as_bytes()[leading_zeros..], precision);
        if rounded.len() > precision {
            rounded.pop();
            exponent += 1;
        }
        (rounded, exponent)
    };
    let body = if exponent < -6 || exponent >= precision as i32 {
        exponential(&digits, exponent)
    } else if exponent >= 0 {
        let (whole, fraction) = digits.split_at(exponent as usize + 1);
        if fraction.is_empty() {
            whole.to_string()
        } else {
            format!("{whole}.{fraction}")
        }
    } else {
        format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize))
    };
    format!("{sign}{body}")
}

/// JavaScript `Number(text)`: surrounding JavaScript whitespace is ignored, empty text is 0, `0x`, `0o`, and `0b` prefixes read unsigned integers, `Infinity` takes a sign, and anything else that is not a whole decimal literal is NaN (`"12px"`, `"1_000"`, `"inf"`).
pub fn to_number(text: &str) -> f64 {
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    non_decimal_integer(trimmed)
        .or_else(|| signed_decimal(trimmed))
        .unwrap_or(f64::NAN)
}

/// `Number.parseInt(text, 10)`: leading JavaScript whitespace and one sign are skipped and the decimal digits that follow are read, ignoring the rest; NaN when no digit follows. `"-0"` is negative zero.
pub fn parse_int(text: &str) -> f64 {
    let (negative, unsigned) = split_sign(js_trim_start(text));
    let digit_count = unsigned.bytes().take_while(u8::is_ascii_digit).count();
    if digit_count == 0 {
        return f64::NAN;
    }
    let magnitude: f64 = unsigned[..digit_count].parse().unwrap();
    if negative { -magnitude } else { magnitude }
}

/// The sign of `left - right` as a comparator reads it, where a NaN difference counts as a tie.
pub fn numeric_order(left: f64, right: f64) -> Ordering {
    (left - right).partial_cmp(&0.0).unwrap_or(Ordering::Equal)
}

/// The position a `slice` start or end argument `index` resolves to in a sequence of `length` items: a negative `index` counts back from the end, and the result is clamped to `0..=length`.
pub fn slice_index(length: usize, index: i64) -> usize {
    match usize::try_from(index) {
        Ok(index) => index.min(length),
        Err(_) => length.saturating_sub(index.unsigned_abs() as usize),
    }
}

fn exponential(digits: &str, exponent: i32) -> String {
    let (first, rest) = digits.split_at(1);
    let sign = if exponent < 0 { '-' } else { '+' };
    let magnitude = exponent.unsigned_abs();
    if rest.is_empty() {
        format!("{first}e{sign}{magnitude}")
    } else {
        format!("{first}.{rest}e{sign}{magnitude}")
    }
}

/// The exact decimal expansion of a finite non-negative value as whole digits and fraction digits without trailing zeros; no `f64` needs more than 1074 fraction digits.
fn exact_decimal(value: f64) -> (String, String) {
    let text = format!("{value:.1074}");
    let (whole, fraction) = text.split_once('.').unwrap();
    (
        whole.to_string(),
        fraction.trim_end_matches('0').to_string(),
    )
}

/// Keeps the first `keep` digits, padding with zeros, and rounds up when the first dropped digit is 5 or more, which on an exact expansion is round-half-up; a carry out of the first digit makes the result one digit longer.
fn round_half_up(digits: &[u8], keep: usize) -> String {
    let mut kept: Vec<u8> = digits
        .iter()
        .copied()
        .chain(std::iter::repeat(b'0'))
        .take(keep)
        .collect();
    if digits.get(keep).is_some_and(|digit| *digit >= b'5') {
        let carried = kept.iter_mut().rev().all(|digit| {
            if *digit == b'9' {
                *digit = b'0';
                true
            } else {
                *digit += 1;
                false
            }
        });
        if carried {
            kept.insert(0, b'1');
        }
    }
    String::from_utf8(kept).unwrap()
}

fn split_sign(text: &str) -> (bool, &str) {
    if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else {
        (false, text.strip_prefix('+').unwrap_or(text))
    }
}

/// Some for any text with a radix prefix, NaN when its digits are missing or invalid.
fn non_decimal_integer(text: &str) -> Option<f64> {
    let radix = match text.get(..2)? {
        "0x" | "0X" => 16,
        "0o" | "0O" => 8,
        "0b" | "0B" => 2,
        _ => return None,
    };
    let digits = &text[2..];
    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
        return Some(f64::NAN);
    }
    // Exact below 2^128; a longer literal accumulates in f64 and can differ from JavaScript in the last bit.
    Some(match u128::from_str_radix(digits, radix) {
        Ok(value) => value as f64,
        Err(_) => digits.chars().fold(0.0, |total, digit| {
            total * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap())
        }),
    })
}

fn signed_decimal(text: &str) -> Option<f64> {
    let (negative, unsigned) = split_sign(text);
    let magnitude = if unsigned == "Infinity" {
        f64::INFINITY
    } else {
        unsigned_decimal(unsigned)?
    };
    Some(if negative { -magnitude } else { magnitude })
}

/// JavaScript's `StrUnsignedDecimalLiteral`: digits with an optional fraction and exponent, where either side of the point may be empty but not both (`5.`, `.5`, `5.e3`).
fn unsigned_decimal(text: &str) -> Option<f64> {
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent),
        None => (text, "0"),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let exponent_digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty())
        || exponent_digits.is_empty()
        || !all_digits(whole)
        || !all_digits(fraction)
        || !all_digits(exponent_digits)
    {
        return None;
    }
    format!("0{whole}.{fraction}0e{exponent}").parse().ok()
}
