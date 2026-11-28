//! ECMAScript regular expressions: a pattern and flags in JavaScript syntax, matched by `regress`, with the `RegExp` and `String` operations callers use on one, each returning what JavaScript returns except where listed below.
//!
//! `test` and `exec` ignore `lastIndex` and always search from the start, as JavaScript does for a regex without `g` or `y`.
//!
//! Where `regress` matches differently from JavaScript:
//! - Without the `u` flag JavaScript sees a character outside the Basic Multilingual Plane as two UTF-16 units, while `regress` sees one character: `/^.$/.test("😀")` is false in JavaScript and true here, an escaped lone surrogate such as `/\uD83D/` never matches, `\u{…}` is read as a code point escape, and an empty match never advances into the middle of such a character.
//! - With `i` and without `u`, JavaScript never folds a non-ASCII character to an ASCII one, while `regress` does for `ſ` (U+017F), `ı` (U+0131), and the Kelvin sign (U+212A) in classes: `/tests/i.test("teſts")` and `/[a-z]/i.test("\u212A")` are false in JavaScript and true here, and `/\w/i` and `/\W/i` flip for `ſ` the same way.

use std::ops::Range;

use regress::{Flags, Regex};

use crate::text_utils::utf16_len;

/// A compiled JavaScript regex; the `g` flag decides whether `replace` rewrites every match or only the first.
#[derive(Debug)]
pub struct JsRegex {
    regex: Regex,
    global: bool,
}

/// One match with its capture groups; ranges are byte offsets into the searched text.
#[derive(Debug, Clone)]
pub struct JsMatch<'t> {
    text: &'t str,
    inner: regress::Match,
    index: usize,
}

/// The matches of a `g` regex in order, as `matchAll` yields them.
pub struct JsMatches<'r, 't> {
    text: &'t str,
    matches: regress::Matches<'r, 't>,
    counter: Utf16Counter,
}

impl JsRegex {
    /// Compiles a pattern written in the source; panics when it is invalid, as a literal with a syntax error never runs.
    pub fn new(pattern: &str, flags: &str) -> Self {
        match Self::try_new(pattern, flags) {
            Ok(regex) => regex,
            Err(error) => panic!("invalid regular expression /{pattern}/{flags}: {error}"),
        }
    }

    /// Compiles a pattern built from input, failing where `new RegExp` throws a `SyntaxError`.
    ///
    /// Flags come from the source, never from input: only `g`, `i`, `m`, and `u` occur in the codebase, and any other flag, or one repeated, panics.
    pub fn try_new(pattern: &str, flags: &str) -> Result<Self, regress::Error> {
        let mut seen = String::new();
        for flag in flags.chars() {
            assert!(
                "gimu".contains(flag) && !seen.contains(flag),
                "unsupported regular expression flags {flags:?}"
            );
            seen.push(flag);
        }
        let regex = Regex::with_flags(pattern, Flags::from(flags))?;
        Ok(Self {
            regex,
            global: flags.contains('g'),
        })
    }

    pub fn test(&self, text: &str) -> bool {
        self.regex.find(text).is_some()
    }

    pub fn exec<'t>(&self, text: &'t str) -> Option<JsMatch<'t>> {
        let inner = self.regex.find(text)?;
        let index = utf16_len(&text[..inner.start()]);
        Some(JsMatch { text, inner, index })
    }

    /// Every match from the start of `text`; after an empty match the search resumes one character later. Panics without the `g` flag, where `matchAll` throws a `TypeError`.
    pub fn match_all<'r, 't>(&'r self, text: &'t str) -> JsMatches<'r, 't> {
        assert!(self.global, "match_all requires a regex with the g flag");
        self.matches(text)
    }

    /// Replaces every match with the `g` flag and only the first without it; the template expands `$1`..`$99`, `$<name>`, `$&`, `` $` ``, `$'`, and `$$` as JavaScript does, and leaves any other `$` literal.
    pub fn replace(&self, text: &str, template: &str) -> String {
        self.replace_with(text, |found| expand_template(template, found))
    }

    /// Replaces as `replace` does, with each replacement computed from its match, as a JavaScript replacer function is.
    pub fn replace_with<'t>(
        &self,
        text: &'t str,
        mut replacer: impl FnMut(&JsMatch<'t>) -> String,
    ) -> String {
        let mut result = String::with_capacity(text.len());
        let mut copied = 0;
        for found in self.matches(text) {
            result.push_str(&text[copied..found.inner.start()]);
            result.push_str(&replacer(&found));
            copied = found.inner.end();
            if !self.global {
                break;
            }
        }
        result.push_str(&text[copied..]);
        result
    }

    fn matches<'r, 't>(&'r self, text: &'t str) -> JsMatches<'r, 't> {
        JsMatches {
            text,
            matches: self.regex.find_iter(text),
            counter: Utf16Counter::default(),
        }
    }

    /// Splits around matches as JavaScript does: captured groups are spliced in between the pieces, an empty match at a piece's start or at the end of `text` splits nothing, and `limit` caps the number of pieces.
    ///
    /// A group that did not take part in a match contributes an empty string where JavaScript puts `undefined`; no split pattern in the codebase has a group.
    pub fn split<'t>(&self, text: &'t str, limit: Option<usize>) -> Vec<&'t str> {
        let limit = limit.unwrap_or(u32::MAX as usize);
        let mut pieces = Vec::new();
        if limit == 0 {
            return pieces;
        }
        if text.is_empty() {
            if !self.test(text) {
                pieces.push(text);
            }
            return pieces;
        }
        let mut piece_start = 0;
        let mut search_from = 0;
        while search_from < text.len() {
            let Some(found) = self.regex.find_from(text, search_from).next() else {
                break;
            };
            if found.start() >= text.len() {
                break;
            }
            if found.end() == piece_start {
                let skipped = text[found.start()..]
                    .chars()
                    .next()
                    .expect("the match starts before the end");
                search_from = found.start() + skipped.len_utf8();
                continue;
            }
            pieces.push(&text[piece_start..found.start()]);
            if pieces.len() == limit {
                return pieces;
            }
            for capture in &found.captures {
                pieces.push(capture.clone().map_or("", |range| &text[range]));
                if pieces.len() == limit {
                    return pieces;
                }
            }
            piece_start = found.end();
            search_from = piece_start;
        }
        pieces.push(&text[piece_start..]);
        pieces
    }
}

impl<'t> JsMatch<'t> {
    pub fn as_str(&self) -> &'t str {
        &self.text[self.inner.range()]
    }

    pub fn range(&self) -> Range<usize> {
        self.inner.range()
    }

    /// The match start in UTF-16 units, JavaScript's `match.index`.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Group `0` is the whole match; `None` for a group that did not take part or does not exist, where JavaScript has `undefined`.
    pub fn group(&self, number: usize) -> Option<&'t str> {
        self.group_range(number).map(|range| &self.text[range])
    }

    pub fn group_range(&self, number: usize) -> Option<Range<usize>> {
        self.inner.group(number)
    }

    pub fn named_group(&self, name: &str) -> Option<&'t str> {
        self.named_group_range(name).map(|range| &self.text[range])
    }

    pub fn named_group_range(&self, name: &str) -> Option<Range<usize>> {
        self.inner.named_group(name)
    }
}

impl<'t> Iterator for JsMatches<'_, 't> {
    type Item = JsMatch<'t>;

    fn next(&mut self) -> Option<Self::Item> {
        let inner = self.matches.next()?;
        let index = self.counter.units_before(self.text, inner.start());
        Some(JsMatch {
            text: self.text,
            inner,
            index,
        })
    }
}

/// Counts UTF-16 units up to successive, nondecreasing byte offsets without rescanning the text.
#[derive(Default)]
struct Utf16Counter {
    bytes: usize,
    units: usize,
}

impl Utf16Counter {
    fn units_before(&mut self, text: &str, byte: usize) -> usize {
        self.units += utf16_len(&text[self.bytes..byte]);
        self.bytes = byte;
        self.units
    }
}

/// JavaScript's GetSubstitution: `$nn` takes two digits when they name an existing group and falls back to one digit followed by a literal digit, as in `$10` with one group → group 1 then `0`; `$0`, `$00`, and a number past the last group stay literal; `$<` stays literal when the regex has no named group.
fn expand_template(template: &str, found: &JsMatch) -> String {
    let group_count = found.inner.captures.len();
    let has_named_groups = found.inner.named_groups().next().is_some();
    let mut expanded = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(dollar) = rest.find('$') {
        expanded.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        let bytes = after.as_bytes();
        let (replacement, consumed): (&str, usize) = match bytes.first() {
            Some(b'$') => ("$", 1),
            Some(b'&') => (found.as_str(), 1),
            Some(b'`') => (&found.text[..found.inner.start()], 1),
            Some(b'\'') => (&found.text[found.inner.end()..], 1),
            Some(first) if first.is_ascii_digit() => {
                let one = usize::from(first - b'0');
                let two = bytes
                    .get(1)
                    .filter(|second| second.is_ascii_digit())
                    .map(|second| one * 10 + usize::from(second - b'0'));
                let (number, digits) = match two {
                    Some(number) if number <= group_count => (number, 2),
                    _ => (one, 1),
                };
                if (1..=group_count).contains(&number) {
                    (found.group(number).unwrap_or(""), digits)
                } else {
                    (&rest[dollar..dollar + 1 + digits], digits)
                }
            }
            Some(b'<') if has_named_groups => match after.find('>') {
                Some(close) => (found.named_group(&after[1..close]).unwrap_or(""), close + 1),
                None => ("$<", 1),
            },
            _ => ("$", 0),
        };
        expanded.push_str(replacement);
        rest = &after[consumed..];
    }
    expanded.push_str(rest);
    expanded
}
