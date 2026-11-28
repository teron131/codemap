//! Selects README purpose and outline from parsed Markdown and embedded HTML structure.

use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use markdown::ParseOptions;
use markdown::mdast::Node as Markdown;

use crate::path_utils::{git_checkout_root, is_outside_root, join, relative};
use crate::regex_utils::JsRegex;
use crate::summary::schema::ReadmeSection;
use crate::text_utils::{js_trim, read_text_lossy};

use super::html_fragment::{HtmlNode, parse_fragment};

const README_CONTENT_SECTIONS: usize = 2;
const README_NAMES: [&str; 3] = ["README.md", "readme.md", "README.rst"];
/// A README with a line nested in more quote or list containers than this is skipped and the next README name tried, because the Markdown parser recurses once per container and a deep enough nesting overflows the stack; raising it narrows that margin and lengthens the parse of a hostile README without helping any real one.
const MAX_README_NESTING: usize = 1_000;
static IRRELEVANT_README_HEADING: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^(?:(?:quick\s+)?install(?:ation|ing)?|quick\s*start|getting started|setup|prerequisites?|requirements?|troubleshooting|contribut(?:ing|ion|ions)?|licen[cs](?:e|ing)|development|developing|tests?|testing|changelog|release(?:s| notes?)?|security(?: defaults?)?|support|sponsors?|acknowledg(?:e)?ments?|credits?|authors?|code of conduct|screenshots?|star history|privacy policy|citations?|references?|(?:additional\s+)?resources|community)(?:\s*\([^)]*\))?$",
        "i",
    )
});

enum Block {
    Heading { level: usize, title: String },
    Content { lines: Vec<String> },
}

const SUPPRESSED_HTML: [&str; 11] = [
    "pre", "code", "script", "style", "picture", "svg", "table", "h4", "h5", "h6", "img",
];
const HTML_BLOCKS: [&str; 10] = [
    "p", "div", "section", "article", "ul", "ol", "li", "h1", "h2", "h3",
];

/// Keeps the introduction and headings up to level 3, dropping setup and project-administration headings with their subsections; only the first two sections with prose keep their content.
fn readme_summary_from_text(text: &str) -> Vec<ReadmeSection> {
    let blocks = markdown_blocks(text);
    let mut sections: Vec<ReadmeSection> = Vec::new();
    let mut introduction: Vec<String> = Vec::new();
    let mut current: Option<usize> = None;
    let mut ignored_level: Option<usize> = None;
    let mut saw_heading = false;
    for block in blocks {
        match block {
            Block::Heading { level, title } => {
                saw_heading = true;
                if ignored_level.is_some_and(|ignored| level > ignored) {
                    current = None;
                    continue;
                }
                ignored_level = None;
                if IRRELEVANT_README_HEADING.test(&title) {
                    ignored_level = Some(level);
                    current = None;
                } else if level <= 3 && !title.is_empty() {
                    sections.push(ReadmeSection {
                        level,
                        title,
                        content: Vec::new(),
                    });
                    current = Some(sections.len() - 1);
                } else {
                    current = None;
                }
            }
            Block::Content { lines } => {
                if let Some(index) = current {
                    sections[index].content.extend(lines);
                    sections[index].content.push(String::new());
                } else if !saw_heading {
                    introduction.extend(lines);
                    introduction.push(String::new());
                }
            }
        }
    }
    let intro = normalized_content(&introduction);
    if !intro.is_empty() {
        sections.insert(
            0,
            ReadmeSection {
                level: 0,
                title: "Introduction".to_string(),
                content: intro,
            },
        );
    }
    let mut included = 0;
    sections
        .into_iter()
        .map(|section| {
            let content = normalized_content(&section.content);
            if content.is_empty() || included >= README_CONTENT_SECTIONS {
                return ReadmeSection {
                    content: Vec::new(),
                    ..section
                };
            }
            included += 1;
            ReadmeSection { content, ..section }
        })
        .collect()
}

/// Separates Markdown syntax from HTML fragments while retaining authored block boundaries.
fn markdown_blocks(text: &str) -> Vec<Block> {
    // CommonMark replaces U+0000 with U+FFFD in the input, which the markdown crate leaves to its HTML output.
    let text = text.replace('\0', "\u{FFFD}");
    let root = markdown::to_mdast(&text, &ParseOptions::default())
        .expect("CommonMark parsing never fails");
    root.children()
        .into_iter()
        .flatten()
        .flat_map(|node| match node {
            Markdown::Heading(heading) => vec![Block::Heading {
                level: usize::from(heading.depth),
                title: heading_title(&markdown_text(node)),
            }],
            Markdown::Html(html) => html_blocks(&parse_fragment(&html.value), Some(&html.value)),
            _ => {
                let lines = markdown_lines(node);
                if lines.is_empty() {
                    vec![]
                } else {
                    vec![Block::Content { lines }]
                }
            }
        })
        .collect()
}

/// Parses `README.rst` with the Markdown parser too, so only its plain-text and setext-heading subset is understood.
///
/// A README that is a link is read only while its target stays in `root` or is a README-named file in the Git checkout around it: a repository could otherwise have the opening of any readable file printed.
pub fn readme_summary(root: &str) -> anyhow::Result<Vec<ReadmeSection>> {
    for name in README_NAMES {
        let file = join(&[root, name]);
        if !Path::new(&file).is_file() || !stays_in_checkout(&file, root)? {
            continue;
        }
        let text = read_text_lossy(Path::new(&file))?;
        if text
            .lines()
            .all(|line| nesting_depth(line) <= MAX_README_NESTING)
        {
            return Ok(readme_summary_from_text(&text));
        }
    }
    Ok(Vec::new())
}

fn stays_in_checkout(file: &str, root: &str) -> anyhow::Result<bool> {
    let target = real_path(file)?;
    let holds_target = |directory: &str| -> anyhow::Result<bool> {
        let relative = relative(&real_path(directory)?, &target);
        Ok(!is_outside_root(&relative))
    };
    if holds_target(root)? {
        return Ok(true);
    }
    let readme_named = Path::new(&target)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| README_NAMES.contains(&name));
    if !readme_named {
        return Ok(false);
    }
    match git_checkout_root(root) {
        Some(checkout) => holds_target(&checkout),
        None => Ok(false),
    }
}

/// Counts the quote and list markers that open a line, each a container the parser nests into.
fn nesting_depth(line: &str) -> usize {
    let bytes = line.as_bytes();
    let separates = |index: usize| matches!(bytes.get(index), Some(b' ' | b'\t'));
    let mut depth = 0;
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b' ' | b'\t' => index += 1,
            b'>' => {
                depth += 1;
                index += 1;
            }
            b'-' | b'*' | b'+' if separates(index + 1) => {
                depth += 1;
                index += 2;
            }
            b'0'..=b'9' => {
                let marker_end = index
                    + bytes[index..]
                        .iter()
                        .take_while(|byte| byte.is_ascii_digit())
                        .count();
                if !matches!(bytes.get(marker_end), Some(b'.' | b')')) || !separates(marker_end + 1)
                {
                    break;
                }
                depth += 1;
                index = marker_end + 2;
            }
            _ => break,
        }
    }
    depth
}

fn real_path(file: &str) -> anyhow::Result<String> {
    Ok(fs::canonicalize(file)?.to_string_lossy().into_owned())
}

/// Projects visible Markdown text while excluding image decoration and preserving soft line breaks.
fn markdown_text(node: &Markdown) -> String {
    match node {
        Markdown::Text(text) => text.value.clone(),
        Markdown::InlineCode(code) => code.value.clone(),
        Markdown::Break(_) => "\n".to_string(),
        Markdown::Html(html) => html_text(&parse_fragment(&html.value)),
        Markdown::Image(_) | Markdown::ImageReference(_) => String::new(),
        _ => node.children().map_or_else(String::new, |children| {
            children.iter().map(markdown_text).collect()
        }),
    }
}

fn markdown_lines(node: &Markdown) -> Vec<String> {
    match node {
        Markdown::Paragraph(_) | Markdown::Heading(_) => {
            normalized_content(&markdown_text(node).split('\n').collect::<Vec<_>>())
        }
        Markdown::Blockquote(quote) => quote
            .children
            .iter()
            .flat_map(markdown_lines)
            .map(|line| format!("> {line}"))
            .collect(),
        Markdown::List(list) => list
            .children
            .iter()
            .enumerate()
            .flat_map(|(index, item)| {
                let lines: Vec<String> = item
                    .children()
                    .into_iter()
                    .flatten()
                    .flat_map(markdown_lines)
                    .collect();
                let marker = if list.ordered {
                    format!("{}. ", u64::from(list.start.unwrap_or(1)) + index as u64)
                } else {
                    "- ".to_string()
                };
                lines
                    .into_iter()
                    .enumerate()
                    .map(move |(line_index, line)| {
                        if line_index == 0 {
                            format!("{marker}{line}")
                        } else {
                            format!("  {line}")
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .collect(),
        Markdown::Html(html) => html_blocks(&parse_fragment(&html.value), None)
            .into_iter()
            .flat_map(|block| match block {
                Block::Content { lines } => lines,
                Block::Heading { title, .. } => vec![title],
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Retains semantic HTML headings and visible prose while suppressing the same decorative regions as Markdown.
///
/// `None` leaves top-level text to the HTML reading; `Some` holds the fragment's source, re-read as Markdown where top-level text appears.
fn html_blocks(node: &HtmlNode, source: Option<&str>) -> Vec<Block> {
    if suppressed_html(node) {
        return Vec::new();
    }
    let tag = match node {
        HtmlNode::Element { tag, .. } => tag.as_str(),
        _ => "",
    };
    if let Some(level) = heading_level(tag) {
        return vec![Block::Heading {
            level,
            title: heading_title(&html_text(node)),
        }];
    }
    let children: &[HtmlNode] = match node {
        HtmlNode::Fragment(children) | HtmlNode::Element { children, .. } => children,
        HtmlNode::Text { .. } | HtmlNode::Comment => &[],
    };
    if tag == "p" || tag == "li" || matches!(node, HtmlNode::Text { .. } | HtmlNode::Comment) {
        let mut lines = normalized_content(&html_text(node).split('\n').collect::<Vec<_>>());
        if tag == "li" && lines.first().is_some_and(|line| !line.is_empty()) {
            lines[0] = format!("- {}", lines[0]);
        }
        return if lines.is_empty() {
            Vec::new()
        } else {
            vec![Block::Content { lines }]
        };
    }
    let mut blocks = Vec::new();
    let mut text = String::new();
    let is_fragment = matches!(node, HtmlNode::Fragment(_));
    for child in children {
        match child {
            HtmlNode::Text { span, .. }
                if let Some(source) = source
                    && is_fragment =>
            {
                flush(&mut text, &mut blocks);
                // CommonMark can include Markdown after a closed HTML element in the same raw block.
                blocks.extend(markdown_blocks(&source[span.clone()]));
            }
            HtmlNode::Element { tag, .. } if HTML_BLOCKS.contains(&tag.as_str()) => {
                flush(&mut text, &mut blocks);
                blocks.extend(html_blocks(child, source));
            }
            _ => text.push_str(&html_text(child)),
        }
    }
    flush(&mut text, &mut blocks);
    blocks
}

fn heading_level(tag: &str) -> Option<usize> {
    match tag {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        _ => None,
    }
}

fn flush(text: &mut String, blocks: &mut Vec<Block>) {
    let lines = normalized_content(&text.split('\n').collect::<Vec<_>>());
    if !lines.is_empty() {
        blocks.push(Block::Content { lines });
    }
    text.clear();
}

fn html_text(node: &HtmlNode) -> String {
    if suppressed_html(node) {
        return String::new();
    }
    match node {
        HtmlNode::Text { value, .. } => value.clone(),
        HtmlNode::Element { tag, .. } if tag == "br" => "\n".to_string(),
        HtmlNode::Fragment(children) | HtmlNode::Element { children, .. } => {
            children.iter().map(html_text).collect()
        }
        HtmlNode::Comment => String::new(),
    }
}

fn suppressed_html(node: &HtmlNode) -> bool {
    let HtmlNode::Element { tag, attrs, .. } = node else {
        return false;
    };
    SUPPRESSED_HTML.contains(&tag.as_str())
        || (tag == "p"
            && attrs
                .iter()
                .any(|(name, value)| name == "align" && value.to_lowercase() == "center"))
}

static EMPHASIS_MARKERS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"[`*_~]", "g"));
static WHITESPACE_RUN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"\s+", "g"));
static LEADING_SYMBOLS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"^[^\p{L}\p{N}]+", "u"));

/// Strips emphasis markers and leading symbols: `🚀 **Getting** _started_` → `Getting started`.
fn heading_title(value: &str) -> String {
    let unmarked = EMPHASIS_MARKERS.replace(value, "");
    let collapsed = WHITESPACE_RUN.replace(&unmarked, " ");
    js_trim(&LEADING_SYMBOLS.replace(&collapsed, "")).to_string()
}

fn normalized_content<S: AsRef<str>>(lines: &[S]) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for line in lines {
        let value = js_trim(line.as_ref());
        if !value.is_empty() || result.last().is_some_and(|last| !last.is_empty()) {
            result.push(value.to_string());
        }
    }
    while result.last().is_some_and(String::is_empty) {
        result.pop();
    }
    result
}
