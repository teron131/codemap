//! Owns what finally reaches the terminal: stdout buffered until `run` writes it once through `apply_output_policy`, control characters escaped on both streams, and stdout held to its size ceiling in complete text lines or one valid JSON value.

use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::json_utils::js_number_value;
use crate::regex_utils::JsRegex;
use crate::text_utils::split_lines;

const OUTPUT_TOKEN_LIMIT: usize = 10_000;
const BYTES_PER_ESTIMATED_TOKEN: usize = 3;
const OUTPUT_BYTE_LIMIT: usize = OUTPUT_TOKEN_LIMIT * BYTES_PER_ESTIMATED_TOKEN;
// What a terminal acts on instead of printing: every control character except tab and line feed, with a carriage return kept only as part of a line ending. `"a\u001b[2J\r\n"` → `"a\\x1b[2J\r\n"` in text.
static TERMINAL_CONTROL: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"[^\P{Cc}\t\n\r]|\r(?!\n)", "gu"));

static STDOUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// Rows `printable_rows` left out of the printed JSON, which the truncation notice still counts.
static UNPRINTED_ROWS: AtomicUsize = AtomicUsize::new(0);

/// Appends a line to the buffered stdout.
#[macro_export]
macro_rules! outln {
    () => {
        $crate::commands::stdout_line("")
    };
    ($($arg:tt)*) => {
        $crate::commands::stdout_line(&::std::format!($($arg)*))
    };
}

/// Writes a line to stderr immediately.
#[macro_export]
macro_rules! errln {
    () => {
        $crate::commands::stderr_line("")
    };
    ($($arg:tt)*) => {
        $crate::commands::stderr_line(&::std::format!($($arg)*))
    };
}

#[doc(hidden)]
pub fn stdout_line(text: &str) {
    let mut stdout = stdout_buffer();
    stdout.extend_from_slice(text.as_bytes());
    stdout.push(b'\n');
}

#[doc(hidden)]
pub fn stderr_line(text: &str) {
    write_stderr(&escape_terminal_controls(&format!("{text}\n")));
}

pub(super) fn write_stdout_buffer(text: &str) {
    stdout_buffer().extend_from_slice(text.as_bytes());
}

pub(super) fn json_line(value: &impl Serialize) -> serde_json::Result<()> {
    let mut stdout = stdout_buffer();
    let start = stdout.len();
    serde_json::to_writer(&mut *stdout, value).inspect_err(|_| stdout.truncate(start))?;
    stdout.push(b'\n');
    Ok(())
}

pub(super) fn take_stdout_buffer() -> String {
    String::from_utf8(std::mem::take(&mut *stdout_buffer()))
        .expect("stdout contains UTF-8 text and JSON")
}

fn stdout_buffer() -> MutexGuard<'static, Vec<u8>> {
    STDOUT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Fails when the reader has closed the pipe, which ends the program quietly.
pub(super) fn write_stdout(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}

/// Ignores a closed stderr, which has no one left to tell.
pub(super) fn write_stderr(text: &str) {
    let mut stderr = io::stderr().lock();
    let _ = stderr
        .write_all(text.as_bytes())
        .and_then(|()| stderr.flush());
}

/// Drops the rows of a command's one JSON array that the size ceiling could never show, so a long result is not serialized and parsed whole only to be cut.
///
/// The kept rows are the shortest run that passes the ceiling, since the first row that does not fit ends the array, and the dropped ones still count in the truncation notice. Rows must hold no arrays of their own, which the notice would count too.
pub(super) fn printable_rows<T: Serialize>(mut rows: Vec<T>) -> Vec<T> {
    let mut bytes = 0;
    let kept = rows
        .iter()
        .position(|row| {
            bytes += serde_json::to_vec(row).expect("a row serializes").len();
            bytes > OUTPUT_BYTE_LIMIT
        })
        .map_or(rows.len(), |last| last + 1);
    UNPRINTED_ROWS.fetch_add(rows.len() - kept, Ordering::Relaxed);
    rows.truncate(kept);
    rows
}

pub struct OutputBudgetResult {
    pub output: String,
    pub notice: Option<String>,
}

struct JsonArrayGroup<'v> {
    blocked: bool,
    next_index: usize,
    source: &'v [Value],
    target: Vec<JsonSkeleton<'v>>,
}

/// A value with every non-empty array replaced by the group that fills it; `Group` holds that group's index in the list of groups.
enum JsonSkeleton<'v> {
    Value(&'v Value),
    Group(usize),
    Object(Vec<(&'v str, JsonSkeleton<'v>)>),
}

/// Text output keeps whole lines and carries its truncation footer inline; JSON output stays one valid value and reports truncation in `notice` for stderr, keeping stdout jq-compatible.
///
/// Control characters come out escaped either way: as `\xNN` in text, and as `\u00NN` in JSON, which leaves the value unchanged.
pub fn apply_output_policy(output: String) -> OutputBudgetResult {
    let has_controls = TERMINAL_CONTROL.test(&output);
    let fits = fits_output_budget(&output);
    if !has_controls && fits {
        return OutputBudgetResult {
            output,
            notice: None,
        };
    }
    let Some(parsed) = parse_json_output(&output) else {
        let text = if has_controls {
            escape_terminal_controls(&output)
        } else {
            output
        };
        return if fits_output_budget(&text) {
            OutputBudgetResult {
                output: text,
                notice: None,
            }
        } else {
            bounded_text_output(&text)
        };
    };
    if fits {
        let escaped = escape_json_controls(output);
        if fits_output_budget(&escaped) {
            return OutputBudgetResult {
                output: escaped,
                notice: None,
            };
        }
    }
    bounded_json_output(&parsed)
}

/// Text with every control character a terminal would act on shown as `\xNN` instead.
pub fn escape_terminal_controls(text: &str) -> String {
    TERMINAL_CONTROL.replace_with(text, |control| {
        format!("\\x{}", hex_code(control.as_str(), 2))
    })
}

fn hex_code(character: &str, width: usize) -> String {
    let code = character.chars().next().map_or(0, u32::from);
    format!("{code:0width$x}")
}

/// `None` for text that is not JSON, while a stdout of `null` parses to `Value::Null`.
fn parse_json_output(output: &str) -> Option<Value> {
    let value = crate::text_utils::js_trim(output);
    if value.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(value).ok()
}

/// Normalize only values considered for display. Positional row arrays are indivisible and may contain nested objects.
fn javascript_value(value: &Value) -> Value {
    match value {
        Value::Number(number) => js_number_value(number.as_f64().expect("parsed JSON number")),
        Value::Array(items) => Value::Array(items.iter().map(javascript_value).collect()),
        Value::Object(record) => Value::Object(
            ordered_fields(record)
                .into_iter()
                .map(|(k, v)| (k.clone(), javascript_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// JavaScript visits array-index keys first, in numeric order. Other keys retain their insertion order.
fn ordered_fields(record: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = record.iter().collect();
    entries.sort_by_key(|(key, _)| array_index(key).map_or(u64::MAX, u64::from));
    entries
}

/// The index an object key names when JavaScript treats it as an array index: canonical decimal digits below 2^32 - 1.
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty()
        || key.len() > 10
        || !key.bytes().all(|byte| byte.is_ascii_digit())
        || (key.len() > 1 && key.starts_with('0'))
    {
        return None;
    }
    key.parse::<u64>()
        .ok()
        .filter(|index| *index < u64::from(u32::MAX))
        .map(|index| index as u32)
}

/// Fills every array one item per pass, so one large section cannot starve its siblings; if the result still overflows, strings shorten in steps and an empty container is the last resort.
fn bounded_json_output(value: &Value) -> OutputBudgetResult {
    let mut groups: Vec<JsonArrayGroup> = Vec::new();
    let target = json_skeleton(value, &mut groups, 0);
    let total = count_json_array_items(value) + UNPRINTED_ROWS.load(Ordering::Relaxed);
    let mut output_bytes = json_byte_length(&render_skeleton(&target, &groups, 0)) + 1;
    let mut shown = 0;

    loop {
        let mut attempted = false;
        let cycle_length = groups.len();
        for index in 0..cycle_length {
            let group = &groups[index];
            if group.blocked || group.next_index >= group.source.len() {
                continue;
            }
            attempted = true;
            let source = group.source;
            let source_item = &source[group.next_index];
            let separator_bytes = usize::from(!group.target.is_empty());
            let mut child_groups: Vec<JsonArrayGroup> = Vec::new();
            let first_child_id = groups.len();
            let target_item = if source_item.is_array() {
                JsonSkeleton::Value(source_item)
            } else {
                json_skeleton(source_item, &mut child_groups, first_child_id)
            };
            let item_bytes = json_byte_length(&render_skeleton(
                &target_item,
                &child_groups,
                first_child_id,
            )) + separator_bytes;
            if output_bytes + item_bytes > OUTPUT_BYTE_LIMIT {
                groups[index].blocked = true;
                continue;
            }
            let group = &mut groups[index];
            group.target.push(target_item);
            group.next_index += 1;
            output_bytes += item_bytes;
            shown += 1;
            groups.extend(child_groups);
        }
        if !attempted {
            break;
        }
    }

    let target = render_skeleton(&target, &groups, 0);
    let row_output = format!("{}\n", json_text(&target));
    let mut output = row_output.clone();
    for max_string_bytes in [4_096, 1_024, 256, 64, 16] {
        if fits_output_budget(&output) {
            break;
        }
        output = format!(
            "{}\n",
            json_text(&truncate_json_strings(&target, max_string_bytes))
        );
    }
    if !fits_output_budget(&output) {
        let empty = if value.is_array() {
            Value::Array(Vec::new())
        } else if value.is_object() {
            Value::Object(Map::new())
        } else {
            Value::String(String::new())
        };
        output = format!("{}\n", json_text(&empty));
    }
    let values_shortened = output != row_output;
    let notice = (total > shown || values_shortened)
        .then(|| output_budget_notice(&output, shown, total, values_shortened));
    OutputBudgetResult { output, notice }
}

/// Returns `value` with every array emptied and registers each non-empty one in `groups` for later filling; `first_id` is the index the first group pushed onto `groups` will have in the full list.
fn json_skeleton<'v>(
    value: &'v Value,
    groups: &mut Vec<JsonArrayGroup<'v>>,
    first_id: usize,
) -> JsonSkeleton<'v> {
    match value {
        Value::Array(items) if !items.is_empty() => {
            let id = first_id + groups.len();
            groups.push(JsonArrayGroup {
                blocked: false,
                next_index: 0,
                source: items,
                target: Vec::new(),
            });
            JsonSkeleton::Group(id)
        }
        Value::Object(record) => JsonSkeleton::Object(
            ordered_fields(record)
                .into_iter()
                .map(|(key, item)| (key.as_str(), json_skeleton(item, groups, first_id)))
                .collect(),
        ),
        _ => JsonSkeleton::Value(value),
    }
}

/// The value a skeleton stands for now; `groups` holds the groups from index `first_id` on.
fn render_skeleton(skeleton: &JsonSkeleton, groups: &[JsonArrayGroup], first_id: usize) -> Value {
    match skeleton {
        JsonSkeleton::Value(value) => javascript_value(value),
        JsonSkeleton::Group(id) => Value::Array(
            groups[id - first_id]
                .target
                .iter()
                .map(|item| render_skeleton(item, groups, first_id))
                .collect(),
        ),
        JsonSkeleton::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, item)| ((*key).to_string(), render_skeleton(item, groups, first_id)))
                .collect(),
        ),
    }
}

/// Counts JSON array items, treating positional row arrays as atomic values.
fn count_json_array_items(value: &Value) -> usize {
    match value {
        Value::Array(items) => {
            items.len()
                + items
                    .iter()
                    .map(|item| {
                        if item.is_object() {
                            count_json_array_items(item)
                        } else {
                            0
                        }
                    })
                    .sum::<usize>()
        }
        Value::Object(record) => record.values().map(count_json_array_items).sum(),
        _ => 0,
    }
}

fn truncate_json_strings(value: &Value, max_bytes: usize) -> Value {
    match value {
        Value::String(text) => {
            if text.len() <= max_bytes {
                return value.clone();
            }
            Value::String(format!(
                "{}...",
                utf8_prefix(text, max_bytes.saturating_sub(3))
            ))
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| truncate_json_strings(item, max_bytes))
                .collect(),
        ),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, item)| (key.clone(), truncate_json_strings(item, max_bytes)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn utf8_prefix(value: &str, max_bytes: usize) -> &str {
    let mut bytes = 0;
    for character in value.chars() {
        let character_bytes = character.len_utf8();
        if bytes + character_bytes > max_bytes {
            break;
        }
        bytes += character_bytes;
    }
    &value[..bytes]
}

fn bounded_text_output(output: &str) -> OutputBudgetResult {
    let lines = split_lines(crate::text_utils::js_trim_end(output));
    let mut shown: Vec<&str> = Vec::new();
    let mut output_bytes = 0;
    for line in &lines {
        let next_shown = shown.len() + 1;
        let footer = text_budget_footer(next_shown, lines.len());
        let line_bytes = line.len() + 1;
        if output_bytes + line_bytes + footer.len() + 1 > OUTPUT_BYTE_LIMIT {
            break;
        }
        shown.push(line);
        output_bytes += line_bytes;
    }
    let footer = text_budget_footer(shown.len(), lines.len());
    shown.push(&footer);
    OutputBudgetResult {
        output: format!("{}\n", shown.join("\n")),
        notice: None,
    }
}

fn text_budget_footer(shown: usize, total: usize) -> String {
    format!(
        "... output truncated: shown={shown}, total={total}, truncated={}, token_limit={OUTPUT_TOKEN_LIMIT}",
        total.saturating_sub(shown)
    )
}

fn output_budget_notice(
    output: &str,
    shown: usize,
    total: usize,
    values_shortened: bool,
) -> String {
    let truncated = total.saturating_sub(shown);
    format!(
        "codemap: output truncated: shown={shown}, total={total}, truncated={truncated} items{}, estimated_tokens={}, token_limit={OUTPUT_TOKEN_LIMIT}",
        if values_shortened {
            ", values=shortened"
        } else {
            ""
        },
        estimated_tokens(output)
    )
}

fn estimated_tokens(output: &str) -> usize {
    output.len().div_ceil(BYTES_PER_ESTIMATED_TOKEN)
}

fn fits_output_budget(output: &str) -> bool {
    output.len() <= OUTPUT_BYTE_LIMIT
}

pub(super) fn json_text(value: &impl Serialize) -> String {
    escape_json_controls(serde_json::to_string(value).expect("output values always serialize"))
}

/// JSON already escapes C0 controls. Escape DEL and C1 before measuring rows so the budget includes the bytes written to the terminal.
fn escape_json_controls(text: String) -> String {
    if !text.chars().any(|c| matches!(c, '\u{7f}'..='\u{9f}')) {
        return text;
    }
    TERMINAL_CONTROL.replace_with(&text, |control| {
        format!("\\u{}", hex_code(control.as_str(), 4))
    })
}

fn json_byte_length(value: &Value) -> usize {
    json_text(value).len()
}
