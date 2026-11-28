//! A syntax tree whose nodes remember the node they were reached from, so a rule's `inside` test reads a node's parent instead of searching for it.
//!
//! tree-sitter keeps no parent pointers: its parent lookup walks down from the root past every earlier sibling on the way, so `inside` rules over its own nodes would take time quadratic in file size. Every other operation delegates to tree-sitter exactly as ast-grep's own `StrDoc` nodes do, so the matches are the same.

use std::borrow::Cow;
use std::num::NonZero;
use std::ops::Range;
use std::rc::Rc;

use ast_grep_core::source::{Edit, SgNode};
use ast_grep_core::tree_sitter::{LanguageExt, StrDoc};
use ast_grep_core::{Doc, Position};
use tree_sitter::{Node, TreeCursor};

#[derive(Clone)]
pub(super) struct LinkedDoc<L: LanguageExt>(pub(super) StrDoc<L>);

impl<L: LanguageExt> Doc for LinkedDoc<L> {
    type Source = String;
    type Lang = L;
    type Node<'r> = LinkedNode<'r>;

    fn get_lang(&self) -> &L {
        &self.0.lang
    }

    fn get_source(&self) -> &String {
        &self.0.src
    }

    /// Scanning never edits a tree, and an edit would leave the nodes' remembered parents pointing into the old one.
    fn do_edit(&mut self, _edit: &Edit<String>) -> Result<(), String> {
        Err("a linked syntax tree is read-only".to_string())
    }

    fn root_node(&self) -> LinkedNode<'_> {
        LinkedNode {
            node: self.0.tree.root_node(),
            parent: None,
        }
    }

    fn get_node_text<'a>(&'a self, node: &LinkedNode<'a>) -> Cow<'a, str> {
        Cow::Borrowed(
            node.node
                .utf8_text(self.0.src.as_bytes())
                .expect("invalid source text encoding"),
        )
    }
}

/// `parent` is `None` only for the root: every other node is produced by a method of its parent, of a sibling, or of a traversal that passed through its parent.
#[derive(Clone)]
pub(super) struct LinkedNode<'r> {
    node: Node<'r>,
    parent: Option<Rc<LinkedNode<'r>>>,
}

impl<'r> LinkedNode<'r> {
    fn child_of(parent: &Rc<Self>, node: Node<'r>) -> Self {
        Self {
            node,
            parent: Some(Rc::clone(parent)),
        }
    }

    fn sibling(&self, node: Node<'r>) -> Self {
        Self {
            node,
            parent: self.parent.clone(),
        }
    }

    /// The node whose children include this one and its siblings; the root, which has neither, stands in for itself as it does in `StrDoc`.
    fn sibling_owner(&self) -> Node<'r> {
        self.parent.as_ref().map_or(self.node, |parent| parent.node)
    }
}

impl<'r> SgNode<'r> for LinkedNode<'r> {
    fn parent(&self) -> Option<Self> {
        self.parent.as_deref().cloned()
    }

    /// Nearest ancestor first, ending at the root, as `StrDoc` yields them.
    fn ancestors(&self, _root: Self) -> impl Iterator<Item = Self> {
        std::iter::successors(self.parent(), Self::parent)
    }

    fn dfs(&self) -> impl Iterator<Item = Self> {
        Preorder {
            cursor: self.node.walk(),
            parents: vec![self.parent.clone()],
            done: false,
        }
    }

    fn child(&self, nth: usize) -> Option<Self> {
        let node = self.node.child(nth as u32)?;
        Some(Self::child_of(&Rc::new(self.clone()), node))
    }

    fn children(&self) -> impl ExactSizeIterator<Item = Self> {
        let mut cursor = self.node.walk();
        cursor.goto_first_child();
        Children {
            cursor,
            count: self.node.child_count() as usize,
            parent: Rc::new(self.clone()),
        }
    }

    fn child_by_field_id(&self, field_id: u16) -> Option<Self> {
        let node = self.node.child_by_field_id(field_id)?;
        Some(Self::child_of(&Rc::new(self.clone()), node))
    }

    fn next(&self) -> Option<Self> {
        Some(self.sibling(self.node.next_sibling()?))
    }

    fn prev(&self) -> Option<Self> {
        Some(self.sibling(self.node.prev_sibling()?))
    }

    fn next_all(&self) -> impl Iterator<Item = Self> {
        let mut cursor = self.sibling_owner().walk();
        cursor.goto_first_child_for_byte(self.node.start_byte());
        let parent = self.parent.clone();
        std::iter::from_fn(move || {
            cursor.goto_next_sibling().then(|| Self {
                node: cursor.node(),
                parent: parent.clone(),
            })
        })
    }

    fn prev_all(&self) -> impl Iterator<Item = Self> {
        let mut cursor = self.sibling_owner().walk();
        cursor.goto_first_child_for_byte(self.node.start_byte());
        let parent = self.parent.clone();
        std::iter::from_fn(move || {
            cursor.goto_previous_sibling().then(|| Self {
                node: cursor.node(),
                parent: parent.clone(),
            })
        })
    }

    fn is_named(&self) -> bool {
        self.node.is_named()
    }

    fn is_named_leaf(&self) -> bool {
        self.node.named_child_count() == 0
    }

    fn is_leaf(&self) -> bool {
        self.node.child_count() == 0
    }

    fn kind(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.node.kind())
    }

    fn kind_id(&self) -> u16 {
        self.node.kind_id()
    }

    fn node_id(&self) -> usize {
        self.node.id()
    }

    fn range(&self) -> Range<usize> {
        self.node.start_byte()..self.node.end_byte()
    }

    fn start_pos(&self) -> Position {
        let point = self.node.start_position();
        Position::new(point.row, point.column, self.node.start_byte())
    }

    fn end_pos(&self) -> Position {
        let point = self.node.end_position();
        Position::new(point.row, point.column, self.node.end_byte())
    }

    fn is_missing(&self) -> bool {
        self.node.is_missing()
    }

    fn is_error(&self) -> bool {
        self.node.is_error()
    }

    fn is_extra(&self) -> bool {
        self.node.is_extra()
    }

    fn field(&self, name: &str) -> Option<Self> {
        let node = self.node.child_by_field_name(name)?;
        Some(Self::child_of(&Rc::new(self.clone()), node))
    }

    fn field_children(&self, field_id: Option<u16>) -> impl Iterator<Item = Self> {
        let field_id = field_id.and_then(NonZero::new);
        let mut cursor = self.node.walk();
        let has_children = cursor.goto_first_child();
        // An unknown field has no children, so the iteration ends before it starts.
        let mut done = field_id.is_none() || !has_children;
        let parent = Rc::new(self.clone());
        std::iter::from_fn(move || {
            if done {
                return None;
            }
            while cursor.field_id() != field_id {
                if !cursor.goto_next_sibling() {
                    return None;
                }
            }
            let node = cursor.node();
            if !cursor.goto_next_sibling() {
                done = true;
            }
            Some(Self::child_of(&parent, node))
        })
    }
}

struct Children<'r> {
    cursor: TreeCursor<'r>,
    count: usize,
    parent: Rc<LinkedNode<'r>>,
}

impl<'r> Iterator for Children<'r> {
    type Item = LinkedNode<'r>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.count == 0 {
            return None;
        }
        let node = self.cursor.node();
        self.cursor.goto_next_sibling();
        self.count -= 1;
        Some(LinkedNode::child_of(&self.parent, node))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.count, Some(self.count))
    }
}

impl ExactSizeIterator for Children<'_> {}

/// A node and then its descendants in source order, never leaving the subtree it started in.
struct Preorder<'r> {
    cursor: TreeCursor<'r>,
    /// The parent link of the cursor's node on top, above those of its ancestors down to the starting node's.
    parents: Vec<Option<Rc<LinkedNode<'r>>>>,
    done: bool,
}

impl<'r> Iterator for Preorder<'r> {
    type Item = LinkedNode<'r>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let current = LinkedNode {
            node: self.cursor.node(),
            parent: self.parents.last().cloned().flatten(),
        };
        if self.cursor.goto_first_child() {
            self.parents.push(Some(Rc::new(current.clone())));
            return Some(current);
        }
        // With no child to visit, the next node is the nearest following sibling of this node or of an ancestor below the starting node.
        loop {
            if self.parents.len() == 1 {
                self.done = true;
                break;
            }
            if self.cursor.goto_next_sibling() {
                break;
            }
            self.cursor.goto_parent();
            self.parents.pop();
        }
        Some(current)
    }
}
