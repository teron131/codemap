//! Deterministic text ordering, JavaScript string semantics over UTF-16 code units, lossy UTF-8 file reading, and small string-collection helpers shared by every renderer.

use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::Path;

use indexmap::IndexSet;

use crate::number_utils::slice_index;

/// Compares UTF-16 code units rather than using locale collation, whose ICU-dependent order would let rendered output differ between machines; this also differs from `str` order, which puts an astral character after U+FF5E.
pub fn compare_text(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

pub fn escape_regex(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if ".*+?^${}()|[]\\".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

pub fn unique_strings(values: &[String]) -> Vec<String> {
    values
        .iter()
        .cloned()
        .collect::<IndexSet<_>>()
        .into_iter()
        .collect()
}

/// Keeps the first, middle, and last of already sorted values, as in `[a, b, c, d, e]` → `[a, c, e]`, dropping repeated and empty samples; three or fewer values pass through unchanged.
pub fn extent_samples(values: &[String]) -> Vec<String> {
    if values.len() <= 3 {
        return values.to_vec();
    }
    let samples = [
        values[0].clone(),
        values[(values.len() - 1) / 2].clone(),
        values[values.len() - 1].clone(),
    ];
    unique_strings(&samples)
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect()
}

/// JavaScript's `WhiteSpace` and `LineTerminator` set, which `trim` strips: unlike `char::is_whitespace` it includes U+FEFF and excludes U+0085.
pub(crate) fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{D}'
            | ' '
            | '\u{A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

pub fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_whitespace)
}

pub fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_whitespace)
}

/// JavaScript's `length`: UTF-16 code units, so an astral character counts 2.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Splits at each `\n` or `\r\n`: a lone `\r` stays inside its line, and a trailing break leaves a last empty line.
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len() - 1;
    for line in &mut lines[..last] {
        *line = line.strip_suffix('\r').unwrap_or(line);
    }
    lines
}

/// `String.prototype.slice` over UTF-16 indices: a negative index counts from the end, indices clamp to the text, `end` of `None` means the end, and `start >= end` is empty. A cut inside a surrogate pair leaves a lone half, which becomes U+FFFD.
pub fn utf16_slice(text: &str, start: isize, end: Option<isize>) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let resolve = |index: isize| slice_index(units.len(), index as i64);
    let from = resolve(start);
    let to = end.map_or(units.len(), resolve);
    if from >= to {
        return String::new();
    }
    String::from_utf16_lossy(&units[from..to])
}

/// Decodes UTF-8 lossily: each invalid byte sequence becomes U+FFFD and a byte-order mark stays in the text.
pub fn read_text_lossy(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}
