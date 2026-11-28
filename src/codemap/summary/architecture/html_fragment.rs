//! Parses an HTML fragment with the HTML standard's fragment-parsing algorithm and a `<template>` context element, into a small owned tree that also carries the source byte range of each text node.
//!
//! The `<template>` context lets table parts keep their elements, so a `<tr>` at the top of a fragment stays a `tr`. html5ever reports no source offsets, so `parse_fragment` feeds the tokenizer one character at a time through a token sink that tracks the byte range of the latest character-token run; the tree sink stamps that range on each new text node and widens it when text merges into a preceding text sibling, so a merged text node's range runs from its first source character to its last, ignored markup in between included.

use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell};
use std::ops::Range;

use html5ever::TokenizerResult;
use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};
use html5ever::{Attribute, QualName, local_name, ns};

/// The parsed tree as the README reader sees it: element names are local names with foreign-content case adjustment applied, and attribute names drop their prefix (`xlink:href` → `href`).
pub(super) enum HtmlNode {
    Fragment(Vec<HtmlNode>),
    Element {
        tag: String,
        attrs: Vec<(String, String)>,
        children: Vec<HtmlNode>,
    },
    /// `span` is the byte range in the parsed source that produced the text.
    Text {
        value: String,
        span: Range<usize>,
    },
    Comment,
}

/// Feeds `source` one character at a time so each token's byte range is known when the tree builder acts on it.
pub(super) fn parse_fragment(source: &str) -> HtmlNode {
    let dom = Dom::default();
    let context = dom.new_node(Data::Element(
        QualName::new(None, ns!(html), local_name!("template")),
        Vec::new(),
    ));
    let tree_builder =
        TreeBuilder::new_for_fragment(dom, context, None, TreeBuilderOpts::default());
    let initial_state = tree_builder.tokenizer_state_for_context_elem(false);
    let tokenizer = Tokenizer::new(
        SpannedSink {
            inner: tree_builder,
            input: BufferQueue::default(),
            consumed: Cell::new(0),
            last_end: Cell::new(0),
            in_text_run: Cell::new(false),
        },
        TokenizerOpts {
            initial_state: Some(initial_state),
            ..TokenizerOpts::default()
        },
    );
    let input = &tokenizer.sink.input;
    for (offset, character) in source.char_indices() {
        tokenizer.sink.consumed.set(offset + character.len_utf8());
        input.push_back(StrTendril::from_char(character));
        while !matches!(tokenizer.feed(input), TokenizerResult::Done) {}
    }
    tokenizer.end();
    let SpannedSink { inner, .. } = tokenizer.sink;
    let dom = inner.sink;
    // The tree builder appends an `html` element to the document; its children are the fragment's.
    let root = dom.nodes.borrow()[0].children[0];
    HtmlNode::Fragment(dom.owned_children(root))
}

/// Records the byte range of the latest run of consecutive character tokens, which the tree sink stamps on text it inserts.
///
/// A token's range is the bytes consumed since the previous token. Text is stamped with the run rather than the current token because "in table text" mode holds characters back until the next non-character token arrives.
struct SpannedSink {
    inner: TreeBuilder<usize, Dom>,
    input: BufferQueue,
    consumed: Cell<usize>,
    last_end: Cell<usize>,
    in_text_run: Cell<bool>,
}

impl SpannedSink {
    /// Bytes fed but handed back to the queue, as a character reference that needed lookahead leaves them; `BufferQueue` has no length, so this drains and restores it.
    fn pending_bytes(&self) -> usize {
        let mut buffers = Vec::new();
        while let Some(buffer) = self.input.pop_front() {
            buffers.push(buffer);
        }
        let pending = buffers.iter().map(|buffer| buffer.len()).sum();
        for buffer in buffers.into_iter().rev() {
            self.input.push_front(buffer);
        }
        pending
    }
}

impl TokenSink for SpannedSink {
    type Handle = usize;

    fn process_token(&self, token: Token, line_number: u64) -> TokenSinkResult<usize> {
        // Parse errors arrive between the tokens they describe and own no source text.
        if matches!(token, Token::ParseError(_)) {
            return self.inner.process_token(token, line_number);
        }
        let start = self.last_end.get();
        // The tag-open state emits a lone `<` after reading one character it reconsumes without returning it to the queue.
        let end = match &token {
            Token::CharacterTokens(text) if &**text == "<" => start + 1,
            _ => self.consumed.get() - self.pending_bytes(),
        };
        self.last_end.set(end);
        // A null character token ends the run: the tree builder drops it in body text, so the text after it starts a range of its own.
        if matches!(token, Token::CharacterTokens(_)) {
            let run_start = if self.in_text_run.get() {
                self.inner.sink.text_span.borrow().start
            } else {
                start
            };
            self.inner.sink.text_span.replace(run_start..end);
            self.in_text_run.set(true);
        } else {
            self.in_text_run.set(false);
        }
        self.inner.process_token(token, line_number)
    }

    fn end(&self) {
        self.inner.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.inner
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

enum Data {
    Document,
    Element(QualName, Vec<(String, String)>),
    Text(String),
    Comment,
}

struct Node {
    data: Data,
    parent: Option<usize>,
    children: Vec<usize>,
    template_contents: Option<usize>,
    span: Range<usize>,
}

/// Arena DOM whose handle 0 is the document.
struct Dom {
    nodes: RefCell<Vec<Node>>,
    text_span: RefCell<Range<usize>>,
}

impl Default for Dom {
    fn default() -> Self {
        Dom {
            nodes: RefCell::new(vec![Node {
                data: Data::Document,
                parent: None,
                children: Vec::new(),
                template_contents: None,
                span: 0..0,
            }]),
            text_span: RefCell::new(0..0),
        }
    }
}

impl Dom {
    fn new_node(&self, data: Data) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(Node {
            data,
            parent: None,
            children: Vec::new(),
            template_contents: None,
            span: 0..0,
        });
        nodes.len() - 1
    }

    /// Inserts at `index` in `parent`, merging text into a preceding text sibling as the standard's character insertion does.
    fn insert(&self, parent: usize, index: usize, child: NodeOrText<usize>) {
        let span = self.text_span.borrow().clone();
        match child {
            NodeOrText::AppendText(text) => {
                let mut nodes = self.nodes.borrow_mut();
                if index > 0 {
                    let previous = nodes[parent].children[index - 1];
                    if let Data::Text(value) = &mut nodes[previous].data {
                        value.push_str(&text);
                        nodes[previous].span.end = span.end;
                        return;
                    }
                }
                drop(nodes);
                let node = self.new_node(Data::Text(text.to_string()));
                let mut nodes = self.nodes.borrow_mut();
                nodes[node].span = span;
                nodes[node].parent = Some(parent);
                nodes[parent].children.insert(index, node);
            }
            NodeOrText::AppendNode(node) => {
                self.detach(node);
                let mut nodes = self.nodes.borrow_mut();
                nodes[node].parent = Some(parent);
                let index = index.min(nodes[parent].children.len());
                nodes[parent].children.insert(index, node);
            }
        }
    }

    fn detach(&self, node: usize) {
        let mut nodes = self.nodes.borrow_mut();
        if let Some(parent) = nodes[node].parent.take() {
            nodes[parent].children.retain(|&child| child != node);
        }
    }

    fn owned_children(&self, node: usize) -> Vec<HtmlNode> {
        let children = self.nodes.borrow()[node].children.clone();
        children
            .into_iter()
            .map(|child| self.owned(child))
            .collect()
    }

    fn owned(&self, node: usize) -> HtmlNode {
        let nodes = self.nodes.borrow();
        match &nodes[node].data {
            Data::Text(value) => HtmlNode::Text {
                value: value.clone(),
                span: nodes[node].span.clone(),
            },
            Data::Comment => HtmlNode::Comment,
            Data::Document => HtmlNode::Fragment(Vec::new()),
            Data::Element(name, attrs) => {
                let tag = name.local.to_string();
                let attrs = attrs.clone();
                drop(nodes);
                HtmlNode::Element {
                    tag,
                    attrs,
                    children: self.owned_children(node),
                }
            }
        }
    }
}

impl TreeSink for Dom {
    type Handle = usize;
    type Output = Dom;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Dom {
        self
    }

    fn parse_error(&self, _message: Cow<'static, str>) {}

    fn get_document(&self) -> usize {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a usize) -> Ref<'a, QualName> {
        Ref::map(self.nodes.borrow(), |nodes| match &nodes[*target].data {
            Data::Element(name, _) => name,
            _ => panic!("not an element"),
        })
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> usize {
        let attrs = attrs
            .into_iter()
            .map(|attribute| {
                (
                    attribute.name.local.to_string(),
                    attribute.value.to_string(),
                )
            })
            .collect();
        let node = self.new_node(Data::Element(name, attrs));
        // Template contents live in a separate node, the standard's template contents fragment, so a `<template>` element reports no children.
        if flags.template {
            let contents = self.new_node(Data::Document);
            self.nodes.borrow_mut()[node].template_contents = Some(contents);
        }
        node
    }

    fn create_comment(&self, _text: StrTendril) -> usize {
        self.new_node(Data::Comment)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> usize {
        self.new_node(Data::Comment)
    }

    fn append(&self, parent: &usize, child: NodeOrText<usize>) {
        let index = self.nodes.borrow()[*parent].children.len();
        self.insert(*parent, index, child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &usize,
        prev_element: &usize,
        child: NodeOrText<usize>,
    ) {
        if self.nodes.borrow()[*element].parent.is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &usize) -> usize {
        self.nodes.borrow()[*target]
            .template_contents
            .expect("not a template")
    }

    fn same_node(&self, x: &usize, y: &usize) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &usize, new_node: NodeOrText<usize>) {
        let parent = self.nodes.borrow()[*sibling]
            .parent
            .expect("sibling has no parent");
        if let NodeOrText::AppendNode(node) = &new_node {
            self.detach(*node);
        }
        let index = self.nodes.borrow()[parent]
            .children
            .iter()
            .position(|child| child == sibling)
            .expect("sibling is a child of its parent");
        self.insert(parent, index, new_node);
    }

    fn add_attrs_if_missing(&self, target: &usize, attrs: Vec<Attribute>) {
        let mut nodes = self.nodes.borrow_mut();
        if let Data::Element(_, existing) = &mut nodes[*target].data {
            for attribute in attrs {
                let name = attribute.name.local.to_string();
                if !existing.iter().any(|(existing, _)| *existing == name) {
                    existing.push((name, attribute.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &usize) {
        self.detach(*target);
    }

    fn reparent_children(&self, node: &usize, new_parent: &usize) {
        let children = std::mem::take(&mut self.nodes.borrow_mut()[*node].children);
        for child in children {
            self.nodes.borrow_mut()[child].parent = None;
            self.append(new_parent, NodeOrText::AppendNode(child));
        }
    }
}
