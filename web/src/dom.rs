//! A web page as a tree (the DOM): elements, with their attributes, and the
//! text in them, under one document node. [`parse`] builds it from HTML the
//! way browsers do for the usual mistakes: a `<p>` ends at the next block,
//! a list item at the next item, a table cell at the next cell, and stray
//! end tags are ignored. Every page gets `<html>`, `<head>` and `<body>`.
//!
//! Scripts change the tree (see `script`); the page shown is read from it
//! again (`html::document_of`). Also here: turning a tree back into HTML
//! (`innerHTML`), and finding elements with CSS selectors
//! (`querySelector`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::html::{VOID, decode_entities};

pub type NodeId = usize;

/// The document node, which every page's tree hangs from.
pub const DOCUMENT: NodeId = 0;

/// The most nodes a page may have (scripts that make more get an error).
pub const MAX_NODES: usize = 400_000;

/// How deeply elements may nest; deeper ones go beside the last.
const MAX_DEPTH: usize = 400;

/// Elements whose contents are text, up to their end tag.
pub const RAW_TEXT: &[&str] = &["script", "style", "title", "textarea", "xmp", "noembed"];

/// Elements that belong in `<head>`, when they come before the body.
const HEAD: &[&str] = &["base", "link", "meta", "script", "style", "template", "title", "noscript"];

/// Elements that end an open `<p>`.
const CLOSES_P: &[&str] = &[
    "address", "article", "aside", "blockquote", "center", "details", "dialog", "dir", "div", "dl", "dd", "dt", "fieldset", "figcaption", "figure",
    "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "li", "main", "menu", "nav", "ol", "p", "pre", "section",
    "summary", "table", "ul", "search",
];

/// Elements an implied end doesn't reach past.
const SCOPE: &[&str] = &["html", "body", "table", "td", "th", "caption", "button", "template", "object", "marquee", "applet"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    Document,
    /// An element: its name (in lowercase) and attributes.
    Element { name: String, attributes: Vec<(String, String)> },
    Text(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub data: Data,
    /// `None` for the document, and for nodes not in the tree (made by a
    /// script and not added yet, or taken out).
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

#[derive(Clone, Debug)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// Counts the changes made to the tree (layout done for one count is
    /// out of date at the next).
    pub generation: u64,
    /// The element the pointer is over, the one with the keyboard's focus,
    /// and the one being pressed (for `:hover`, `:focus` and `:active`).
    pub hover: Option<NodeId>,
    pub focus: Option<NodeId>,
    pub active: Option<NodeId>,
    /// Each `<video>`'s picture size, once known (laid out at it when CSS
    /// doesn't say; see `crate::media`).
    pub media_sizes: alloc::collections::BTreeMap<NodeId, (u32, u32)>,
}

impl Default for Tree {
    fn default() -> Tree {
        Tree::new()
    }
}

impl Tree {
    /// A tree with just the document node.
    pub fn new() -> Tree {
        Tree {
            nodes: vec![Node { data: Data::Document, parent: None, children: Vec::new() }],
            generation: 0,
            hover: None,
            focus: None,
            active: None,
            media_sizes: alloc::collections::BTreeMap::new(),
        }
    }

    /// A new node, not in the tree yet. `None` when the page has as many as
    /// it may.
    pub fn create(&mut self, data: Data) -> Option<NodeId> {
        if self.nodes.len() >= MAX_NODES {
            return None;
        }
        self.nodes.push(Node { data, parent: None, children: Vec::new() });
        Some(self.nodes.len() - 1)
    }

    pub fn create_element(&mut self, name: &str) -> Option<NodeId> {
        self.create(Data::Element { name: name.to_ascii_lowercase(), attributes: Vec::new() })
    }

    pub fn create_text(&mut self, text: &str) -> Option<NodeId> {
        self.create(Data::Text(text.to_string()))
    }

    /// An element's name ("div"), or `None` for other nodes.
    pub fn name(&self, id: NodeId) -> Option<&str> {
        match &self.nodes.get(id)?.data {
            Data::Element { name, .. } => Some(name),
            _ => None,
        }
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        self.name(id).is_some()
    }

    pub fn attributes(&self, id: NodeId) -> &[(String, String)] {
        match self.nodes.get(id).map(|n| &n.data) {
            Some(Data::Element { attributes, .. }) => attributes,
            _ => &[],
        }
    }

    pub fn attribute(&self, id: NodeId, key: &str) -> Option<&str> {
        self.attributes(id).iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn set_attribute(&mut self, id: NodeId, key: &str, value: &str) {
        self.generation += 1;
        if let Some(Data::Element { attributes, .. }) = self.nodes.get_mut(id).map(|n| &mut n.data) {
            let key = key.to_ascii_lowercase();
            match attributes.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => *v = value.to_string(),
                None => attributes.push((key, value.to_string())),
            }
        }
    }

    pub fn remove_attribute(&mut self, id: NodeId, key: &str) {
        self.generation += 1;
        if let Some(Data::Element { attributes, .. }) = self.nodes.get_mut(id).map(|n| &mut n.data) {
            let key = key.to_ascii_lowercase();
            attributes.retain(|(k, _)| *k != key);
        }
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(id)?.parent
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        self.nodes.get(id).map_or(&[], |n| &n.children)
    }

    /// The children that are elements.
    pub fn element_children(&self, id: NodeId) -> Vec<NodeId> {
        self.children(id).iter().copied().filter(|&c| self.is_element(c)).collect()
    }

    /// The node after (`1`) or before (`-1`) this one, among its parent's
    /// children; only elements, if `elements`.
    pub fn sibling(&self, id: NodeId, step: isize, elements: bool) -> Option<NodeId> {
        let siblings = self.children(self.parent(id)?);
        let mut at = siblings.iter().position(|&s| s == id)? as isize;
        loop {
            at += step;
            let next = *siblings.get(usize::try_from(at).ok()?)?;
            if !elements || self.is_element(next) {
                return Some(next);
            }
        }
    }

    /// Whether `node` is `ancestor` or inside it.
    pub fn contains(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(n) = current {
            if n == ancestor {
                return true;
            }
            current = self.parent(n);
        }
        false
    }

    /// Whether `node` is in the document.
    pub fn connected(&self, node: NodeId) -> bool {
        self.contains(DOCUMENT, node)
    }

    /// Takes `id` out of its parent (it can be put back elsewhere).
    pub fn detach(&mut self, id: NodeId) {
        self.generation += 1;
        if let Some(parent) = self.parent(id) {
            self.nodes[parent].children.retain(|&c| c != id);
            self.nodes[id].parent = None;
        }
    }

    /// Puts `child` in `parent`, before `before` (one of its children) or
    /// at the end; from wherever it was. Fails if that would put a node
    /// inside itself, or `before` isn't one of `parent`'s children.
    pub fn insert(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) -> Result<(), &'static str> {
        if child >= self.nodes.len() || parent >= self.nodes.len() || child == DOCUMENT {
            return Err("that node can't go there");
        }
        if self.contains(child, parent) {
            return Err("the new child contains the parent");
        }
        if matches!(self.nodes[parent].data, Data::Text(_)) {
            return Err("text can't have children");
        }
        if before == Some(child) {
            return Ok(());
        }
        if let Some(before) = before
            && self.parent(before) != Some(parent)
        {
            return Err("the node before which the new node is to be inserted is not a child of this node");
        }
        self.detach(child);
        self.generation += 1;
        let children = &mut self.nodes[parent].children;
        let at = before.and_then(|b| children.iter().position(|&c| c == b)).unwrap_or(children.len());
        children.insert(at, child);
        self.nodes[child].parent = Some(parent);
        Ok(())
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) -> Result<(), &'static str> {
        self.insert(parent, child, None)
    }

    /// Takes out all of `id`'s children.
    pub fn clear(&mut self, id: NodeId) {
        self.generation += 1;
        for child in core::mem::take(&mut self.nodes[id].children) {
            self.nodes[child].parent = None;
        }
    }

    /// Calls `visit(node, entering)` for `root` and everything inside it,
    /// in document order: entering each node, and leaving it after its
    /// children. On entering, `visit` returns whether to go inside. (No
    /// recursion: pages nest deeply.)
    pub fn walk(&self, root: NodeId, mut visit: impl FnMut(NodeId, bool) -> bool) {
        let mut stack = vec![(root, true)];
        while let Some((id, entering)) = stack.pop() {
            if !entering {
                visit(id, false);
                continue;
            }
            let inside = visit(id, true);
            stack.push((id, false));
            if inside {
                stack.extend(self.children(id).iter().rev().map(|&c| (c, true)));
            }
        }
    }

    /// The nodes inside `root` (not `root` itself), in document order.
    pub fn descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut found = Vec::new();
        self.walk(root, |id, entering| {
            if entering && id != root {
                found.push(id);
            }
            true
        });
        found
    }

    /// All the text in a node, as `textContent` gives it.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut text = String::new();
        self.walk(id, |n, entering| {
            if entering && let Data::Text(t) = &self.nodes[n].data {
                text.push_str(t);
            }
            true
        });
        text
    }

    /// The text in a node with a space wherever an element starts or ends,
    /// and runs of spaces made one: the words a button shows, say.
    pub fn words(&self, id: NodeId) -> String {
        let mut text = String::new();
        self.walk(id, |n, entering| {
            match &self.nodes[n].data {
                Data::Text(t) if entering => text.push_str(t),
                Data::Text(_) => {}
                _ => text.push(' '),
            }
            true
        });
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Sets the element the pointer is over, the one with the focus, or
    /// the one being pressed (`:hover`, `:focus`, `:active`). (It counts
    /// as a change to the page only if `restyled`: if the page's look
    /// depends on it.)
    pub fn set_state(&mut self, hover: Option<NodeId>, focus: Option<NodeId>, active: Option<NodeId>, restyled: bool) {
        (self.hover, self.focus, self.active) = (hover, focus, active);
        if restyled {
            self.generation += 1;
        }
    }

    /// Replaces a node's children with `text` (or a text node's text).
    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        self.generation += 1;
        if let Data::Text(t) = &mut self.nodes[id].data {
            *t = text.to_string();
            return;
        }
        self.clear(id);
        if !text.is_empty()
            && let Some(node) = self.create_text(text)
        {
            let _ = self.append(id, node);
        }
    }

    /// The first node inside `root` (in document order) that's `wanted`:
    /// looking no further than it.
    fn find_inside(&self, root: NodeId, wanted: impl Fn(NodeId) -> bool) -> Option<NodeId> {
        let mut stack: Vec<NodeId> = self.children(root).iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            if wanted(id) {
                return Some(id);
            }
            stack.extend(self.children(id).iter().rev());
        }
        None
    }

    /// The first element (in document order) named `name`.
    pub fn first_named(&self, name: &str) -> Option<NodeId> {
        self.find_inside(DOCUMENT, |n| self.name(n) == Some(name))
    }

    pub fn by_id(&self, root: NodeId, id: &str) -> Option<NodeId> {
        self.find_inside(root, |n| self.attribute(n, "id") == Some(id))
    }

    /// The elements inside `root` named `name` ("*" for all).
    pub fn by_name(&self, root: NodeId, name: &str) -> Vec<NodeId> {
        let name = name.to_ascii_lowercase();
        self.descendants(root).into_iter().filter(|&n| self.name(n).is_some_and(|m| name == "*" || m == name)).collect()
    }

    /// The elements inside `root` with all these classes.
    pub fn by_class(&self, root: NodeId, classes: &str) -> Vec<NodeId> {
        let wanted: Vec<&str> = classes.split_whitespace().collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        self.descendants(root).into_iter().filter(|&n| self.is_element(n) && wanted.iter().all(|c| self.has_class(n, c))).collect()
    }

    pub fn has_class(&self, id: NodeId, class: &str) -> bool {
        self.attribute(id, "class").is_some_and(|list| list.split_whitespace().any(|c| c == class))
    }

    /// A copy of a node (and, if `deep`, everything in it), not in the
    /// tree yet.
    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> Option<NodeId> {
        let items = if deep { self.preorder(id) } else { vec![(self.nodes[id].data.clone(), None)] };
        self.build(items)
    }

    /// `root` and everything in it, in document order: each node's data,
    /// and where its parent is in the list.
    fn preorder(&self, root: NodeId) -> Vec<(Data, Option<usize>)> {
        let mut items = Vec::new();
        let mut stack = vec![(root, None)];
        while let Some((id, parent)) = stack.pop() {
            items.push((self.nodes[id].data.clone(), parent));
            let at = items.len() - 1;
            stack.extend(self.children(id).iter().rev().map(|&c| (c, Some(at))));
        }
        items
    }

    /// Makes the nodes `preorder` listed; returns the first.
    fn build(&mut self, items: Vec<(Data, Option<usize>)>) -> Option<NodeId> {
        let mut made: Vec<NodeId> = Vec::with_capacity(items.len());
        for (data, parent) in items {
            let node = self.create(data)?;
            if let Some(parent) = parent {
                let _ = self.append(made[parent], node);
            }
            made.push(node);
        }
        made.first().copied()
    }

    /// The HTML for what's inside a node (`innerHTML`).
    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        for &child in self.children(id) {
            self.serialize(child, &mut out);
        }
        out
    }

    /// The HTML for a node and what's inside it (`outerHTML`).
    pub fn outer_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.serialize(id, &mut out);
        out
    }

    fn serialize(&self, root: NodeId, out: &mut String) {
        self.walk(root, |id, entering| {
            match &self.nodes[id].data {
                Data::Element { name, attributes } if entering => {
                    out.push('<');
                    out.push_str(name);
                    for (key, value) in attributes {
                        out.push(' ');
                        out.push_str(key);
                        if !value.is_empty() {
                            out.push_str("=\"");
                            out.push_str(&value.replace('&', "&amp;").replace('"', "&quot;"));
                            out.push('"');
                        }
                    }
                    out.push('>');
                }
                Data::Element { name, .. } => {
                    if !VOID.contains(&name.as_str()) {
                        out.push_str("</");
                        out.push_str(name);
                        out.push('>');
                    }
                }
                Data::Text(text) if entering => {
                    let raw = self.parent(id).and_then(|p| self.name(p)).is_some_and(|p| matches!(p, "script" | "style" | "xmp" | "noembed"));
                    if raw {
                        out.push_str(text);
                    } else {
                        out.push_str(&text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"));
                    }
                }
                _ => {}
            }
            true
        });
    }

    /// Replaces what's inside `id` with HTML (`innerHTML = ...`).
    pub fn set_inner_html(&mut self, id: NodeId, html: &str) {
        self.clear(id);
        for node in self.parse_fragment(html) {
            let _ = self.append(id, node);
        }
    }

    /// Reads a piece of HTML into new nodes in this tree (not in the
    /// document yet): the top-level ones, in order.
    pub fn parse_fragment(&mut self, html: &str) -> Vec<NodeId> {
        let piece = parse_into(html, true);
        // Copy them across, renumbered.
        let mut tops = Vec::new();
        let Some(body) = piece.first_named("body") else { return tops };
        for &child in piece.children(body) {
            if let Some(node) = self.build(piece.preorder(child)) {
                tops.push(node);
            }
        }
        tops
    }

    /// The elements inside `root` that match `selector`, in document order.
    pub fn select(&self, root: NodeId, selector: &Selector) -> Vec<NodeId> {
        self.descendants(root).into_iter().filter(|&n| self.matches(n, selector)).collect()
    }

    pub fn matches(&self, id: NodeId, selector: &Selector) -> bool {
        self.is_element(id) && selector.0.iter().any(|complex| self.matches_complex(id, complex, complex.len() - 1))
    }

    /// Whether `id` matches the part of `complex` up to `at` (its last
    /// compound, and what the combinators before it ask of its ancestors
    /// and siblings).
    fn matches_complex(&self, id: NodeId, complex: &[(Combinator, Compound)], at: usize) -> bool {
        let (combinator, compound) = &complex[at];
        if !self.matches_compound(id, compound) {
            return false;
        }
        if at == 0 {
            return true;
        }
        match combinator {
            Combinator::Descendant => {
                let mut current = self.parent(id);
                while let Some(ancestor) = current {
                    if self.is_element(ancestor) && self.matches_complex(ancestor, complex, at - 1) {
                        return true;
                    }
                    current = self.parent(ancestor);
                }
                false
            }
            Combinator::Child => self.parent(id).is_some_and(|p| self.is_element(p) && self.matches_complex(p, complex, at - 1)),
            Combinator::Next => self.sibling(id, -1, true).is_some_and(|s| self.matches_complex(s, complex, at - 1)),
            Combinator::Later => {
                let mut current = self.sibling(id, -1, true);
                while let Some(sibling) = current {
                    if self.matches_complex(sibling, complex, at - 1) {
                        return true;
                    }
                    current = self.sibling(sibling, -1, true);
                }
                false
            }
        }
    }

    fn matches_compound(&self, id: NodeId, compound: &Compound) -> bool {
        let Some(name) = self.name(id) else { return false };
        if compound.name.as_deref().is_some_and(|n| n != name) {
            return false;
        }
        if compound.id.as_deref().is_some_and(|wanted| self.attribute(id, "id") != Some(wanted)) {
            return false;
        }
        if !compound.classes.iter().all(|c| self.has_class(id, c)) {
            return false;
        }
        for (key, test, insensitive) in &compound.attributes {
            let Some(value) = self.attribute(id, key) else { return false };
            let lowered;
            let value = if *insensitive {
                lowered = value.to_ascii_lowercase();
                lowered.as_str()
            } else {
                value
            };
            let ok = match test {
                Test::Present => true,
                Test::Equals(v) => value == v,
                Test::Word(v) => value.split_whitespace().any(|w| w == v),
                Test::Starts(v) => !v.is_empty() && value.starts_with(v.as_str()),
                Test::Ends(v) => !v.is_empty() && value.ends_with(v.as_str()),
                Test::Contains(v) => !v.is_empty() && value.contains(v.as_str()),
                Test::Prefix(v) => value == v || value.strip_prefix(v.as_str()).is_some_and(|rest| rest.starts_with('-')),
            };
            if !ok {
                return false;
            }
        }
        compound.pseudo.iter().all(|pseudo| match pseudo {
            Pseudo::Empty => self.children(id).iter().all(|&c| matches!(&self.nodes[c].data, Data::Text(t) if t.is_empty())),
            Pseudo::Checked => self.attribute(id, "checked").is_some() || (name == "option" && self.attribute(id, "selected").is_some()),
            Pseudo::Disabled => self.attribute(id, "disabled").is_some(),
            Pseudo::Enabled => matches!(name, "button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset") && self.attribute(id, "disabled").is_none(),
            Pseudo::Root => self.parent(id) == Some(DOCUMENT),
            Pseudo::Nth { a, b, from_end, of_type } => nth(*a, *b, self.position(id, *from_end, *of_type)),
            Pseudo::Link => matches!(name, "a" | "area") && self.attribute(id, "href").is_some(),
            Pseudo::Hover => self.hover.is_some_and(|h| self.contains(id, h)),
            Pseudo::Focus => self.focus == Some(id),
            Pseudo::FocusWithin => self.focus.is_some_and(|f| self.contains(id, f)),
            Pseudo::Active => self.active.is_some_and(|a| self.contains(id, a)),
            // (Rules for these parts are kept apart, and matched against
            // the element they're of.)
            Pseudo::Before | Pseudo::After => true,
            Pseudo::Not(inner) => !self.matches(id, inner),
            Pseudo::Is(inner, _) => self.matches(id, inner),
            Pseudo::Never => false,
        })
    }

    /// Where an element is among its parent's element children (from 1),
    /// counting from the end if `from_end`, and only those of its name if
    /// `of_type`.
    fn position(&self, id: NodeId, from_end: bool, of_type: bool) -> i32 {
        let name = self.name(id);
        let step = if from_end { 1 } else { -1 };
        let mut position = 1;
        let mut current = self.sibling(id, step, true);
        while let Some(s) = current {
            if !of_type || self.name(s) == name {
                position += 1;
            }
            current = self.sibling(s, step, true);
        }
        position
    }
}

/// Whether `position` (from 1) is `a`n+`b` for some n ≥ 0.
fn nth(a: i32, b: i32, position: i32) -> bool {
    if a == 0 {
        return position == b;
    }
    let n = position - b;
    n % a == 0 && n / a >= 0
}

/// Reads a page's HTML into a tree.
pub fn parse(html: &str) -> Tree {
    parse_into(html, false)
}

/// Reads HTML; a `fragment` (for `innerHTML`) puts everything in the body,
/// even `<title>` and the like.
fn parse_into(html: &str, fragment: bool) -> Tree {
    let mut builder = Builder::new(fragment);
    let bytes = html.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let Some(offset) = html[at..].find('<') else {
            builder.text(&html[at..]);
            break;
        };
        if offset > 0 {
            builder.text(&html[at..at + offset]);
        }
        at += offset;
        let rest = &html[at..];
        if rest.starts_with("<!--") {
            at += rest.find("-->").map_or(rest.len(), |end| end + 3);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            at += rest.find('>').map_or(rest.len(), |end| end + 1);
            continue;
        }
        let closing = rest.starts_with("</");
        let name_start = if closing { 2 } else { 1 };
        let name_length = rest[name_start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == ':')).unwrap_or(rest.len() - name_start);
        if name_length == 0 || !rest.as_bytes()[name_start].is_ascii_alphabetic() {
            builder.text("<");
            at += 1;
            continue;
        }
        let name = rest[name_start..name_start + name_length].to_ascii_lowercase();
        let (attributes, length, self_closing) = attributes(&rest[name_start + name_length..]);
        at += name_start + name_length + length;
        if closing {
            builder.end(&name);
            continue;
        }
        let element = builder.start(&name, attributes, self_closing);
        // These hold text up to their end tag, not more tags.
        if RAW_TEXT.contains(&name.as_str()) {
            let end_tag = format!("</{name}");
            let rest = &html[at..];
            let end = find_ignoring_case(rest, &end_tag).unwrap_or(rest.len());
            let raw = &rest[..end];
            if let Some(element) = element
                && !raw.is_empty()
            {
                let text = if matches!(name.as_str(), "title" | "textarea") { decode_entities(raw) } else { raw.to_string() };
                if let Some(node) = builder.tree.create(Data::Text(text)) {
                    let _ = builder.tree.append(element, node);
                }
            }
            at += end;
        }
    }
    builder.finish()
}

struct Builder {
    tree: Tree,
    /// The open elements, outermost first.
    stack: Vec<NodeId>,
    html: NodeId,
    head: NodeId,
    body: Option<NodeId>,
    /// Still in `<head>` (its end tag not seen, and no body yet).
    in_head: bool,
    /// Where on the stack an `<svg>` or `<math>` is open (whose elements
    /// may close themselves, `<path/>`).
    foreign: Option<usize>,
}

impl Builder {
    fn new(fragment: bool) -> Builder {
        let mut tree = Tree::new();
        let html = tree.create_element("html").unwrap();
        let head = tree.create_element("head").unwrap();
        let _ = tree.append(DOCUMENT, html);
        let _ = tree.append(html, head);
        let mut builder = Builder { tree, stack: vec![html, head], html, head, body: None, in_head: true, foreign: None };
        if fragment {
            builder.body();
        }
        builder
    }

    fn current(&self) -> NodeId {
        *self.stack.last().unwrap_or(&self.html)
    }

    /// Starts the body, if it hasn't started.
    fn body(&mut self) -> NodeId {
        if let Some(body) = self.body {
            return body;
        }
        self.in_head = false;
        self.pop_to(1);
        let body = self.tree.create_element("body").unwrap_or(self.html);
        let _ = self.tree.append(self.html, body);
        self.stack.push(body);
        self.body = Some(body);
        body
    }

    /// Closes the elements open from stack position `at` on.
    fn pop_to(&mut self, at: usize) {
        self.stack.truncate(at.max(1));
        if self.foreign.is_some_and(|f| f >= self.stack.len()) {
            self.foreign = None;
        }
    }

    fn text(&mut self, raw: &str) {
        let text = decode_entities(raw);
        if self.body.is_none() {
            if text.trim().is_empty() {
                return;
            }
            self.body();
        }
        let parent = self.current();
        if let Some(&last) = self.tree.nodes[parent].children.last()
            && let Data::Text(existing) = &mut self.tree.nodes[last].data
        {
            existing.push_str(&text);
            return;
        }
        if let Some(node) = self.tree.create(Data::Text(text)) {
            let _ = self.tree.append(parent, node);
        }
    }

    fn merge_attributes(&mut self, element: NodeId, attributes: Vec<(String, String)>) {
        for (key, value) in attributes {
            if self.tree.attribute(element, &key).is_none() {
                self.tree.set_attribute(element, &key, &value);
            }
        }
    }

    /// Closes the innermost open element named one of `names`, and what's
    /// open inside it; unless one of `stops` comes first.
    fn close(&mut self, names: &[&str], stops: &[&str]) {
        for at in (1..self.stack.len()).rev() {
            let name = self.tree.name(self.stack[at]).unwrap_or("");
            if names.contains(&name) {
                self.pop_to(at);
                return;
            }
            if stops.contains(&name) {
                return;
            }
        }
    }

    /// What starting `name` ends.
    fn close_implied(&mut self, name: &str) {
        if CLOSES_P.contains(&name) {
            self.close(&["p"], SCOPE);
        }
        let top = self.tree.name(self.current()).unwrap_or("").to_string();
        match name {
            "li" => self.close(&["li"], &["ul", "ol", "menu", "html", "body", "table", "td", "th"]),
            "dt" | "dd" => self.close(&["dt", "dd"], &["dl", "html", "body", "table", "td", "th"]),
            "option" if top == "option" => self.pop_to(self.stack.len() - 1),
            "optgroup" => {
                if top == "option" {
                    self.pop_to(self.stack.len() - 1);
                }
                if self.tree.name(self.current()) == Some("optgroup") {
                    self.pop_to(self.stack.len() - 1);
                }
            }
            "tr" => self.close(&["tr"], &["table", "tbody", "thead", "tfoot", "html"]),
            "td" | "th" => self.close(&["td", "th"], &["tr", "table", "html"]),
            "tbody" | "thead" | "tfoot" => self.close(&["tbody", "thead", "tfoot"], &["table", "html"]),
            "a" => self.close(&["a"], SCOPE),
            "button" => self.close(&["button"], &["html", "body", "table", "td", "th"]),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if matches!(top.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") => self.pop_to(self.stack.len() - 1),
            _ => {}
        }
    }

    /// A start tag; returns the element made, if one was.
    fn start(&mut self, name: &str, attributes: Vec<(String, String)>, self_closing: bool) -> Option<NodeId> {
        match name {
            "html" => {
                self.merge_attributes(self.html, attributes);
                return None;
            }
            "head" => return None,
            "body" => {
                let body = self.body();
                self.merge_attributes(body, attributes);
                return None;
            }
            _ => {}
        }
        let in_head = self.body.is_none() && HEAD.contains(&name);
        let parent = if in_head {
            if self.in_head { self.current() } else { self.head }
        } else {
            self.body();
            self.close_implied(name);
            self.current()
        };
        let element = self.tree.create(Data::Element { name: name.to_string(), attributes })?;
        let _ = self.tree.append(parent, element);
        let foreign = self.foreign.is_some() || matches!(name, "svg" | "math");
        let void = VOID.contains(&name) || (self_closing && foreign);
        if !void && self.stack.len() < MAX_DEPTH {
            if self.foreign.is_none() && matches!(name, "svg" | "math") {
                self.foreign = Some(self.stack.len());
            }
            self.stack.push(element);
        }
        Some(element)
    }

    fn end(&mut self, name: &str) {
        match name {
            // Anything after carries on in the body.
            "html" | "body" => return,
            "head" => {
                if self.in_head && self.body.is_none() {
                    self.in_head = false;
                    self.pop_to(1);
                }
                return;
            }
            _ => {}
        }
        let stops: &[&str] = match name {
            "table" => &["html"],
            "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" | "caption" => &["table", "html"],
            _ => &["html", "body", "table", "td", "th", "caption", "template"],
        };
        self.close(&[name], stops);
    }

    fn finish(mut self) -> Tree {
        self.body();
        self.tree
    }
}

/// Reads a tag's attributes, up to and including its `>`. Returns them
/// (names in lowercase, values with their character references decoded),
/// how much was read, and whether the tag ended `/>`.
fn attributes(text: &str) -> (Vec<(String, String)>, usize, bool) {
    let bytes = text.as_bytes();
    let mut list: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    loop {
        let mut slash = false;
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b'/') {
            slash = bytes[at] == b'/';
            at += 1;
        }
        if at >= bytes.len() {
            return (list, at, false);
        }
        if bytes[at] == b'>' {
            return (list, at + 1, slash);
        }
        let start = at;
        while at < bytes.len() && !bytes[at].is_ascii_whitespace() && !matches!(bytes[at], b'=' | b'>' | b'/') {
            at += 1;
        }
        let name = text[start..at].to_ascii_lowercase();
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let mut value = String::new();
        if at < bytes.len() && bytes[at] == b'=' {
            at += 1;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            if at < bytes.len() && (bytes[at] == b'"' || bytes[at] == b'\'') {
                let quote = bytes[at];
                let end = text[at + 1..].find(quote as char).map_or(bytes.len(), |e| at + 1 + e);
                value = text[at + 1..end].to_string();
                at = (end + 1).min(bytes.len());
            } else {
                let start = at;
                while at < bytes.len() && !bytes[at].is_ascii_whitespace() && bytes[at] != b'>' {
                    at += 1;
                }
                value = text[start..at].to_string();
            }
        }
        if name.is_empty() {
            at += 1;
        } else if !list.iter().any(|(k, _)| *k == name) {
            // (The first of a repeated attribute counts.)
            list.push((name, decode_entities(&value)));
        }
    }
}

pub(crate) fn find_ignoring_case(haystack: &str, needle: &str) -> Option<usize> {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (0..=h.len() - n.len()).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

// Selectors.

/// A CSS selector: one or more, separated by commas.
#[derive(Clone, Debug, PartialEq)]
pub struct Selector(Vec<Vec<(Combinator, Compound)>>);

/// How a compound relates to the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combinator {
    /// Inside it, at any depth (a space).
    Descendant,
    /// Directly inside it (`>`).
    Child,
    /// Straight after it (`+`).
    Next,
    /// After it, among the same parent's children (`~`).
    Later,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Compound {
    name: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    /// Name, test, and whether to ignore case (`[type=a i]`).
    attributes: Vec<(String, Test, bool)>,
    pseudo: Vec<Pseudo>,
}

#[derive(Clone, Debug, PartialEq)]
enum Test {
    Present,
    Equals(String),
    Word(String),
    Starts(String),
    Ends(String),
    Contains(String),
    Prefix(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Pseudo {
    Empty,
    Checked,
    Disabled,
    /// A form's control that isn't disabled.
    Enabled,
    Root,
    /// `:nth-child(an+b)` and its kin (`:first-child` is the first, from
    /// the end for `:last-child`, among those of its name for `-of-type`).
    Nth { a: i32, b: i32, from_end: bool, of_type: bool },
    /// `:only-child` and `:only-of-type` are first and last.
    Link,
    Not(Selector),
    /// `:is()`, and `:where()` (which adds nothing to specificity).
    Is(Selector, bool),
    /// States: the pointer's over it (or something in it), it has the
    /// focus, something in it has, it's being pressed.
    Hover,
    Focus,
    FocusWithin,
    Active,
    /// Content put before and after what's in it (`::before`, `::after`).
    Before,
    After,
    /// What never matches here: the parts browsers draw themselves
    /// (`::placeholder`, `::-webkit-scrollbar`), states Genesis doesn't
    /// have (`:visited`).
    Never,
}

/// A part of an element that style sheets give content of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PseudoElement {
    Before,
    After,
}

/// Something one of an element's ancestors must have, for a selector to
/// pick it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Need {
    Id(String),
    Class(String),
    Name(String),
}

/// What an element must have for a selector to pick it, quickest to check
/// first: an id, a class, a name, or nothing in particular.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Id(String),
    Class(String),
    Name(String),
    Any,
}

impl Selector {
    /// Reads a selector; `None` if it isn't one this understands.
    pub fn parse(text: &str) -> Option<Selector> {
        Selector::read(text, false)
    }

    /// Reads a style sheet's selector, as browsers do: states an element
    /// isn't in here (`:hover`) and parts of it Genesis doesn't draw
    /// (`::before`) are understood, and never match.
    pub fn parse_css(text: &str) -> Option<Selector> {
        Selector::read(text, true)
    }

    fn read(text: &str, lenient: bool) -> Option<Selector> {
        let chars: Vec<char> = text.chars().collect();
        let mut at = 0;
        let selector = read_list(&chars, &mut at, lenient)?;
        skip_spaces(&chars, &mut at);
        (at == chars.len()).then_some(selector)
    }

    /// Each of its comma-separated selectors on its own.
    pub fn split(self) -> Vec<Selector> {
        self.0.into_iter().map(|complex| Selector(vec![complex])).collect()
    }

    /// How specific it is: ids, then classes, attributes and
    /// pseudo-classes, then names (the most specific of its selectors).
    pub fn specificity(&self) -> (u32, u32, u32) {
        self.0.iter().map(|complex| complex.iter().fold((0, 0, 0), |sum, (_, compound)| add(sum, compound_specificity(compound)))).max().unwrap_or_default()
    }

    /// What the ancestors of the element its (first) selector picks must
    /// have between them: the ids, classes and names of the parts to the
    /// left of a descendant or child combinator. (Browsers check these
    /// first, cheaply, as most rules fail on them.)
    pub fn ancestor_needs(&self) -> Vec<Need> {
        let Some(complex) = self.0.first() else { return Vec::new() };
        let mut needs = Vec::new();
        for i in 0..complex.len().saturating_sub(1) {
            if matches!(complex[i + 1].0, Combinator::Next | Combinator::Later) {
                continue;
            }
            let compound = &complex[i].1;
            needs.extend(compound.id.iter().map(|id| Need::Id(id.clone())));
            needs.extend(compound.classes.iter().map(|class| Need::Class(class.clone())));
            needs.extend(compound.name.iter().map(|name| Need::Name(name.clone())));
        }
        needs
    }

    /// The part of the element its (first) selector picks, if it picks a
    /// part (`li::before`) rather than the element.
    pub fn pseudo_element(&self) -> Option<PseudoElement> {
        let (_, last) = self.0.first()?.last()?;
        last.pseudo.iter().find_map(|p| match p {
            Pseudo::Before => Some(PseudoElement::Before),
            Pseudo::After => Some(PseudoElement::After),
            _ => None,
        })
    }

    /// Whether it asks about a state (`:hover`, `:focus`, `:active`), so
    /// that what it picks changes as the pointer moves or the focus does.
    pub fn stateful(&self) -> bool {
        fn compound(c: &Compound) -> bool {
            c.pseudo.iter().any(|p| match p {
                Pseudo::Hover | Pseudo::Focus | Pseudo::FocusWithin | Pseudo::Active => true,
                Pseudo::Not(inner) | Pseudo::Is(inner, _) => inner.stateful(),
                _ => false,
            })
        }
        self.0.iter().any(|complex| complex.iter().any(|(_, c)| compound(c)))
    }

    /// The parts of it that ask about a state, without the state: what an
    /// element whose state changes must match for this selector to pick
    /// something else (`.menu:hover .item` gives `.menu`).
    pub fn state_compounds(&self) -> Vec<Selector> {
        let mut out = Vec::new();
        for complex in &self.0 {
            for (_, compound) in complex {
                let stateful = compound.pseudo.iter().any(|p| matches!(p, Pseudo::Hover | Pseudo::Focus | Pseudo::FocusWithin | Pseudo::Active));
                if stateful {
                    let mut bare = compound.clone();
                    bare.pseudo.retain(|p| !matches!(p, Pseudo::Hover | Pseudo::Focus | Pseudo::FocusWithin | Pseudo::Active | Pseudo::Before | Pseudo::After));
                    out.push(Selector(vec![vec![(Combinator::Descendant, bare)]]));
                }
            }
        }
        out
    }

    /// What its (first) selector's element must have.
    pub fn key(&self) -> Key {
        let Some((_, last)) = self.0.first().and_then(|complex| complex.last()) else { return Key::Any };
        if let Some(id) = &last.id {
            Key::Id(id.clone())
        } else if let Some(class) = last.classes.first() {
            Key::Class(class.clone())
        } else if let Some(name) = &last.name {
            Key::Name(name.clone())
        } else {
            Key::Any
        }
    }
}

fn add(a: (u32, u32, u32), b: (u32, u32, u32)) -> (u32, u32, u32) {
    (a.0 + b.0, a.1 + b.1, a.2 + b.2)
}

fn compound_specificity(compound: &Compound) -> (u32, u32, u32) {
    let mut sum = (compound.id.is_some() as u32, (compound.classes.len() + compound.attributes.len()) as u32, compound.name.is_some() as u32);
    for pseudo in &compound.pseudo {
        sum = match pseudo {
            Pseudo::Not(inner) | Pseudo::Is(inner, false) => add(sum, inner.specificity()),
            Pseudo::Is(_, true) => sum,
            Pseudo::Before | Pseudo::After => add(sum, (0, 0, 1)),
            _ => add(sum, (0, 1, 0)),
        };
    }
    sum
}

fn skip_spaces(chars: &[char], at: &mut usize) -> bool {
    let start = *at;
    while *at < chars.len() && chars[*at].is_whitespace() {
        *at += 1;
    }
    *at > start
}

/// Skips a bracketed part, from its `(` to past its `)`.
fn skip_brackets(chars: &[char], at: &mut usize) -> Option<()> {
    let mut depth = 0;
    let mut quote = None;
    while let Some(&c) = chars.get(*at) {
        *at += 1;
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), '\\') => *at += 1,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => {
                depth -= 1;
                if depth == 0 {
                    return Some(());
                }
            }
            _ => {}
        }
    }
    None
}

fn read_list(chars: &[char], at: &mut usize, lenient: bool) -> Option<Selector> {
    let mut list = Vec::new();
    loop {
        skip_spaces(chars, at);
        let mut complex = Vec::new();
        let mut combinator = Combinator::Descendant;
        loop {
            complex.push((combinator, read_compound(chars, at, lenient)?));
            let spaced = skip_spaces(chars, at);
            combinator = match chars.get(*at) {
                Some('>') => Combinator::Child,
                Some('+') => Combinator::Next,
                Some('~') => Combinator::Later,
                Some(',' | ')') | None => break,
                Some(_) if spaced => Combinator::Descendant,
                Some(_) => return None,
            };
            if combinator != Combinator::Descendant {
                *at += 1;
                skip_spaces(chars, at);
            }
        }
        list.push(complex);
        if chars.get(*at) == Some(&',') {
            *at += 1;
            continue;
        }
        return Some(Selector(list));
    }
}

fn identifier(chars: &[char], at: &mut usize) -> Option<String> {
    let mut out = String::new();
    while let Some(&c) = chars.get(*at) {
        if c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
            out.push(c);
            *at += 1;
        } else if c == '\\' && *at + 1 < chars.len() {
            out.push(chars[*at + 1]);
            *at += 2;
        } else {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn read_compound(chars: &[char], at: &mut usize, lenient: bool) -> Option<Compound> {
    let mut compound = Compound::default();
    let start = *at;
    match chars.get(*at) {
        Some('*') => *at += 1,
        Some(c) if c.is_alphabetic() => compound.name = Some(identifier(chars, at)?.to_ascii_lowercase()),
        _ => {}
    }
    loop {
        match chars.get(*at) {
            Some('#') => {
                *at += 1;
                compound.id = Some(identifier(chars, at)?);
            }
            Some('.') => {
                *at += 1;
                compound.classes.push(identifier(chars, at)?);
            }
            Some('[') => {
                *at += 1;
                skip_spaces(chars, at);
                let key = identifier(chars, at)?.to_ascii_lowercase();
                skip_spaces(chars, at);
                let operator: String = match chars.get(*at)? {
                    ']' => String::new(),
                    '=' => String::from("="),
                    c @ ('~' | '^' | '$' | '*' | '|') if chars.get(*at + 1) == Some(&'=') => {
                        *at += 1;
                        format!("{c}=")
                    }
                    _ => return None,
                };
                let mut insensitive = false;
                let test = if operator.is_empty() {
                    Test::Present
                } else {
                    *at += 1;
                    skip_spaces(chars, at);
                    let value = match chars.get(*at)? {
                        &quote @ ('"' | '\'') => {
                            *at += 1;
                            let mut value = String::new();
                            while *chars.get(*at)? != quote {
                                value.push(chars[*at]);
                                *at += 1;
                            }
                            *at += 1;
                            value
                        }
                        _ => identifier(chars, at)?,
                    };
                    skip_spaces(chars, at);
                    // A flag: `i` ignores case, `s` keeps it.
                    if let Some(&flag @ ('i' | 'I' | 's' | 'S')) = chars.get(*at)
                        && chars.get(*at + 1).is_some_and(|c| *c == ']' || c.is_whitespace())
                    {
                        insensitive = flag.eq_ignore_ascii_case(&'i');
                        *at += 1;
                        skip_spaces(chars, at);
                    }
                    let value = if insensitive { value.to_ascii_lowercase() } else { value };
                    match operator.as_str() {
                        "=" => Test::Equals(value),
                        "~=" => Test::Word(value),
                        "^=" => Test::Starts(value),
                        "$=" => Test::Ends(value),
                        "*=" => Test::Contains(value),
                        _ => Test::Prefix(value),
                    }
                };
                if chars.get(*at) != Some(&']') {
                    return None;
                }
                *at += 1;
                compound.attributes.push((key, test, insensitive));
            }
            Some(':') => {
                *at += 1;
                let element = chars.get(*at) == Some(&':');
                if element {
                    *at += 1;
                }
                let name = identifier(chars, at)?.to_ascii_lowercase();
                let bracketed = chars.get(*at) == Some(&'(');
                let nth = |a: i32, b: i32, from_end: bool, of_type: bool| Pseudo::Nth { a, b, from_end, of_type };
                let pseudo = match (name.as_str(), bracketed) {
                    ("before", false) if lenient => Pseudo::Before,
                    ("after", false) if lenient => Pseudo::After,
                    ("hover", false) => Pseudo::Hover,
                    ("focus" | "focus-visible", false) => Pseudo::Focus,
                    ("focus-within", false) => Pseudo::FocusWithin,
                    ("active", false) => Pseudo::Active,
                    // A part of the element drawn by the browser.
                    _ if element || matches!(name.as_str(), "before" | "after" | "first-line" | "first-letter") => {
                        if !lenient {
                            return None;
                        }
                        if bracketed {
                            skip_brackets(chars, at)?;
                        }
                        Pseudo::Never
                    }
                    ("first-child", false) => nth(0, 1, false, false),
                    ("last-child", false) => nth(0, 1, true, false),
                    ("first-of-type", false) => nth(0, 1, false, true),
                    ("last-of-type", false) => nth(0, 1, true, true),
                    ("only-child", false) => Pseudo::Is(Selector(vec![vec![(Combinator::Descendant, only(false))]]), true),
                    ("only-of-type", false) => Pseudo::Is(Selector(vec![vec![(Combinator::Descendant, only(true))]]), true),
                    ("empty", false) => Pseudo::Empty,
                    ("checked", false) => Pseudo::Checked,
                    ("disabled", false) => Pseudo::Disabled,
                    ("enabled", false) => Pseudo::Enabled,
                    ("root", false) => Pseudo::Root,
                    ("link" | "any-link", false) => Pseudo::Link,
                    ("not" | "is" | "where" | "matches" | "any" | "-webkit-any" | "-moz-any", true) => {
                        *at += 1;
                        let inner = read_list(chars, at, lenient)?;
                        skip_spaces(chars, at);
                        if chars.get(*at) != Some(&')') {
                            return None;
                        }
                        *at += 1;
                        match name.as_str() {
                            "not" => Pseudo::Not(inner),
                            "where" => Pseudo::Is(inner, true),
                            _ => Pseudo::Is(inner, false),
                        }
                    }
                    ("nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type", true) => {
                        let open = *at;
                        skip_brackets(chars, at)?;
                        let text: String = chars[open + 1..*at - 1].iter().collect();
                        match nth_formula(&text) {
                            Some((a, b)) => nth(a, b, name.contains("last"), name.ends_with("of-type")),
                            None if lenient => Pseudo::Never,
                            None => return None,
                        }
                    }
                    _ if lenient => {
                        if bracketed {
                            skip_brackets(chars, at)?;
                        }
                        Pseudo::Never
                    }
                    _ => return None,
                };
                compound.pseudo.push(pseudo);
            }
            _ => break,
        }
    }
    (*at > start).then_some(compound)
}

/// A compound for an element with no other (of its name, if `of_type`)
/// beside it: first and last.
fn only(of_type: bool) -> Compound {
    Compound {
        pseudo: vec![Pseudo::Nth { a: 0, b: 1, from_end: false, of_type }, Pseudo::Nth { a: 0, b: 1, from_end: true, of_type }],
        ..Compound::default()
    }
}

/// `odd`, `even`, `3`, `2n+1`, `-n+3`: as (a, b) in an+b.
fn nth_formula(text: &str) -> Option<(i32, i32)> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    match text.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    match text.split_once('n') {
        None => Some((0, text.parse().ok()?)),
        Some((a, b)) => {
            let a = match a {
                "" | "+" => 1,
                "-" => -1,
                a => a.parse().ok()?,
            };
            let b = if b.is_empty() { 0 } else { b.parse().ok()? };
            Some((a, b))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(tree: &Tree, nodes: &[NodeId]) -> Vec<String> {
        nodes.iter().map(|&n| tree.outer_html(n)).collect()
    }

    #[test]
    fn builds_the_tree_browsers_build() {
        let tree = parse("<!doctype html><title>T</title><p>One<p>Two<ul><li>a<li>b</ul><table><tr><td>1<td>2<tr><td>3</table>");
        assert_eq!(
            tree.outer_html(tree.first_named("html").unwrap()),
            "<html><head><title>T</title></head><body><p>One</p><p>Two</p><ul><li>a</li><li>b</li></ul>\
             <table><tr><td>1</td><td>2</td></tr><tr><td>3</td></tr></table></body></html>"
        );
        // Stray end tags are ignored; void elements have no end.
        let tree = parse("<div>a</span>b<br>c<img src=x></div></div>d");
        let body = tree.first_named("body").unwrap();
        assert_eq!(tree.inner_html(body), "<div>ab<br>c<img src=\"x\"></div>d");
        // Scripts keep their text as it is; character references are read.
        let tree = parse("<script>if (a < b && c) x = '</p>'</script><p title=\"&lt;&amp;\">&copy; 1</p>");
        let script = tree.first_named("script").unwrap();
        assert_eq!(tree.text_content(script), "if (a < b && c) x = '</p>'");
        let p = tree.first_named("p").unwrap();
        assert_eq!((tree.attribute(p, "title"), tree.text_content(p).as_str()), (Some("<&"), "© 1"));
        // A script before the body goes in the head.
        assert_eq!(tree.parent(script).and_then(|h| tree.name(h)), Some("head"));
        // SVG's elements may close themselves.
        let tree = parse("<svg><path d=\"x\"/><circle/></svg><p>after</p>");
        let svg = tree.first_named("svg").unwrap();
        assert_eq!(tree.children(svg).len(), 2);
        assert_eq!(tree.parent(tree.first_named("p").unwrap()).and_then(|b| tree.name(b)), Some("body"));
    }

    #[test]
    fn deep_nesting_doesnt_overflow() {
        let html = "<b>".repeat(5000) + "deep";
        let tree = parse(&html);
        assert!(tree.text_content(DOCUMENT).ends_with("deep"));
        assert!(tree.outer_html(DOCUMENT).contains("deep"));
    }

    #[test]
    fn changes_and_inner_html() {
        let mut tree = parse("<div id=box><p>old</p></div>");
        let div = tree.by_id(DOCUMENT, "box").unwrap();
        tree.set_inner_html(div, "<b>new</b> text <i>here");
        assert_eq!(tree.inner_html(div), "<b>new</b> text <i>here</i>");
        let span = tree.create_element("SPAN").unwrap();
        tree.set_text_content(span, "1 < 2");
        let first = tree.children(div)[0];
        tree.insert(div, span, Some(first)).unwrap();
        assert_eq!(tree.inner_html(div), "<span>1 &lt; 2</span><b>new</b> text <i>here</i>");
        // A node can't go inside itself.
        assert!(tree.append(span, div).is_err());
        let copy = tree.clone_node(div, true).unwrap();
        assert_eq!(tree.outer_html(copy), tree.outer_html(div));
        assert!(!tree.connected(copy));
        tree.detach(span);
        assert_eq!(tree.text_content(div), "new text here");
    }

    #[test]
    fn selectors() {
        let tree = parse(
            "<ul id=list class='menu main'><li class=a>1</li><li class='a b'><a href='/x' data-k=v>2</a></li><li>3</li></ul>\
             <p class=a>p</p><input type=checkbox checked><div><span>s</span></div>",
        );
        let select = |text: &str| names(&tree, &tree.select(DOCUMENT, &Selector::parse(text).unwrap()));
        assert_eq!(select("li.a").len(), 2);
        assert_eq!(select(".a.b > a"), ["<a href=\"/x\" data-k=\"v\">2</a>"]);
        assert_eq!(select("#list li:last-child"), ["<li>3</li>"]);
        assert_eq!(select("ul.menu a[href^='/']").len(), 1);
        assert_eq!(select("[data-k=v]").len(), 1);
        assert_eq!(select("li:nth-child(2n+1)"), ["<li class=\"a\">1</li>", "<li>3</li>"]);
        assert_eq!(select("li:not(.a)"), ["<li>3</li>"]);
        // (MDN's breadcrumbs in a narrow window: all but the last two hidden.)
        assert_eq!(select("li:not(:nth-last-child(-n+2))"), ["<li class=\"a\">1</li>"]);
        assert_eq!(select("ul + p, input:checked").len(), 2);
        // (Wikipedia's quiet buttons: `.cdx-button:enabled.cdx-button--weight-quiet`.)
        assert_eq!(select("input:enabled, li:enabled").len(), 1);
        assert_eq!(select("input:disabled").len(), 0);
        assert_eq!(select("div span, ul ~ div > span"), ["<span>s</span>"]);
        assert_eq!(select("*").len(), tree.by_name(DOCUMENT, "*").len());
        assert!(Selector::parse("li::before").is_none());
        assert_eq!(select("li:hover").len(), 0);
        assert!(Selector::parse("li[").is_none());
        assert!(Selector::parse("a >").is_none());
    }
}
