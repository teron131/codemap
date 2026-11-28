//! Narrows untrusted JSON values one field at a time, substituting empty or null values instead of failing, and writes numbers as `JSON.stringify` does.
//!
//! Codebase Memory responses, ripgrep JSON events, and loosely typed signal rows all arrive as `serde_json::Value`, so callers can render partial payloads without guarding every access.
//!
//! A row has no asserted shape of its own: `record_value` yields the `Map` and `array_value` the slice, and each field is read where it is used through these helpers. A missing field is read as `&value["key"]` on a `Value` or `field(map, "key")` on a `Map`, both `Value::Null`, which the coercing helpers read as JavaScript `null`.

use std::sync::LazyLock;

use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use crate::number_utils::{number_to_string, to_number};
use crate::text_utils::js_trim;

static EMPTY_RECORD: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);
static NULL: Value = Value::Null;

/// The object, or an empty one for any other value.
pub fn record_value(value: &Value) -> &Map<String, Value> {
    value.as_object().unwrap_or(&EMPTY_RECORD)
}

/// The array's items, or none for any other value.
pub fn array_value(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The field's value, `Value::Null` when absent.
pub fn field<'a>(record: &'a Map<String, Value>, key: &str) -> &'a Value {
    record.get(key).unwrap_or(&NULL)
}

/// None for non-strings and `""`; whitespace-only strings pass, unlike `nonblank_string`.
pub fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

/// None for non-strings and text that `js_trim` empties; a passing value keeps its surrounding whitespace.
pub fn nonblank_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !js_trim(text).is_empty())
}

pub fn number_field(value: &Value) -> Option<f64> {
    value.as_f64()
}

/// Unlike `number_field`, coerces with JavaScript `Number`: `"12"` → 12, null and `false` → 0, `true` → 1, `"abc"` → NaN, an array through its comma-joined text (`[5]` → 5, `[1, 2]` → NaN), and an object → NaN.
pub fn number_value(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Number(number) => number.as_f64().unwrap(),
        Value::String(text) => to_number(text),
        Value::Array(_) | Value::Object(_) => to_number(&coercion_text(value)),
    }
}

/// The value `JSON.stringify` prints for a number: whole values as integers with JavaScript's digits (`2`, not `2.0`; `-0` as `0`; 2^63 as `9223372036854776000`), NaN and infinities as null. Whole values from 2^64 below 1e21 and values in [1e-6, 1e-5) keep serde_json's exponent form (`1e+20`, `1.5e-6`) where JavaScript writes `100000000000000000000` and `0.0000015`.
pub fn js_number_value(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if value.fract() == 0.0 {
        let digits = number_to_string(value);
        if let Ok(whole) = digits.parse::<i64>() {
            return Value::from(whole);
        }
        if let Ok(whole) = digits.parse::<u64>() {
            return Value::from(whole);
        }
    }
    Value::from(value)
}

/// `#[serde(serialize_with = "serialize_js_number")]` for an `f64` field, printing it as `js_number_value` does.
pub fn serialize_js_number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    js_number_value(*value).serialize(serializer)
}

/// JavaScript `String(value)`: an array joins its items' texts with commas, printing null items as empty, and an object prints `[object Object]`.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number_to_string(number.as_f64().unwrap()),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(coercion_text)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JavaScript truthiness: null, `false`, `0`, and `""` are falsy; every array and object is truthy.
pub fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().unwrap() != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `js_string` with null as empty, as `Array.prototype.join` prints a null item: the text JavaScript coerces an array or object to before `Number` reads it.
pub fn coercion_text(value: &Value) -> String {
    if value.is_null() {
        String::new()
    } else {
        js_string(value)
    }
}
