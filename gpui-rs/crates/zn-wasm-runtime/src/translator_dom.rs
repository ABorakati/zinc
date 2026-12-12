//! Native HTML parsing for the translator sandbox's DOM (`translator_js`).
//!
//! The sandbox DOM is a small JavaScript shim. Its own character-by-character HTML parser needs
//! seconds in interpreted QuickJS on a multi-megabyte article page. This module parses the page
//! with `html5ever` (the HTML5 algorithm Gecko and parse5 follow, with the full named-entity
//! table) in a few milliseconds and hands the tree to JavaScript as one JSON array of ops, which
//! the prelude replays into its own `Element` / `Node` objects:
//!
//! ```text
//! 1, "tag", <n>, "name1", "value1", ... "nameN", "valueN"   open an element
//! 0                                                         close the innermost open element
//! 2, "text"                                                 text node
//! 3, "text"                                                 comment node
//! ```
//!
//! Ops come in document order, so JavaScript only needs a stack. The parse runs with scripting
//! off, so `<noscript>` content is ordinary markup, as in the JavaScript parser it replaces, and
//! `<template>` content stays under the template element.

#![cfg(not(target_arch = "wasm32"))]

use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::fmt::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeBuilderOpts, TreeSink};
use html5ever::{Attribute, ParseOpts, QualName};

/// Test hook: turns the native parser off so the JavaScript parser runs.
#[cfg(test)]
pub(crate) static DISABLE_NATIVE_DOM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// Test hook: number of native parses started on this thread.
    pub(crate) static NATIVE_PARSE_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type NodeId = usize;
const DOCUMENT: NodeId = 0;

enum Kind {
    Document,
    Element { name: QualName, attrs: Vec<(String, String)> },
    Text(String),
    Comment(String),
    /// Processing instruction: never part of the sandbox DOM.
    Other,
}

struct Node {
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    kind: Kind,
}

/// Arena DOM filled by html5ever.
struct Dom {
    nodes: Vec<Node>,
    /// Returned by `elem_name` for a handle that is not an element (the tree builder never asks).
    placeholder: QualName,
}

impl Dom {
    fn new() -> Dom {
        Dom {
            nodes: vec![Node { parent: None, children: Vec::new(), kind: Kind::Document }],
            placeholder: QualName::new(None, "".into(), "".into()),
        }
    }

    fn add(&mut self, kind: Kind) -> NodeId {
        self.nodes.push(Node { parent: None, children: Vec::new(), kind });
        self.nodes.len() - 1
    }

    fn detach(&mut self, id: NodeId) {
        if let Some(parent) = self.nodes[id].parent.take() {
            self.nodes[parent].children.retain(|c| *c != id);
        }
    }

    fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    fn insert_before(&mut self, parent: NodeId, child: NodeId, before: NodeId) {
        self.detach(child);
        let at = self.nodes[parent]
            .children
            .iter()
            .position(|c| *c == before)
            .unwrap_or(self.nodes[parent].children.len());
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.insert(at, child);
    }

    /// Appends `text` to `parent`, merging into a trailing text node.
    fn append_text(&mut self, parent: NodeId, text: &str) {
        if let Some(&last) = self.nodes[parent].children.last() {
            if let Kind::Text(existing) = &mut self.nodes[last].kind {
                existing.push_str(text);
                return;
            }
        }
        let node = self.add(Kind::Text(text.to_owned()));
        self.append_child(parent, node);
    }
}

/// An attribute name as the sandbox DOM keys it: `prefix:local` for foreign attributes
/// (`xlink:href`), lower case because `Element.getAttribute` lower-cases its argument.
fn attr_key(name: &QualName) -> String {
    let mut key = match &name.prefix {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}:{}", name.local),
        _ => name.local.to_string(),
    };
    if key.bytes().any(|b| b.is_ascii_uppercase()) {
        key.make_ascii_lowercase();
    }
    key
}

struct Sink {
    dom: RefCell<Dom>,
}

impl TreeSink for Sink {
    type Handle = NodeId;
    type Output = Dom;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Dom {
        self.dom.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        DOCUMENT
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> Ref<'a, QualName> {
        Ref::map(self.dom.borrow(), |dom| {
            match dom.nodes.get(*target).map(|n| &n.kind) {
                Some(Kind::Element { name, .. }) => name,
                _ => &dom.placeholder,
            }
        })
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, _flags: ElementFlags) -> NodeId {
        let attrs = attrs.into_iter().map(|a| (attr_key(&a.name), a.value.to_string())).collect();
        self.dom.borrow_mut().add(Kind::Element { name, attrs })
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.dom.borrow_mut().add(Kind::Comment(text.to_string()))
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> NodeId {
        self.dom.borrow_mut().add(Kind::Other)
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        let mut dom = self.dom.borrow_mut();
        match child {
            NodeOrText::AppendNode(node) => dom.append_child(*parent, node),
            NodeOrText::AppendText(text) => dom.append_text(*parent, &text),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self.dom.borrow().nodes[*element].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _name: StrTendril, _public_id: StrTendril, _system_id: StrTendril) {}

    /// Template content stays under the template element, where the JavaScript parser put it.
    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        *target
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &NodeId, new_node: NodeOrText<NodeId>) {
        let mut dom = self.dom.borrow_mut();
        let Some(parent) = dom.nodes[*sibling].parent else { return };
        match new_node {
            NodeOrText::AppendNode(node) => dom.insert_before(parent, node, *sibling),
            NodeOrText::AppendText(text) => {
                let at = dom.nodes[parent].children.iter().position(|c| c == sibling).unwrap_or(0);
                if at > 0 {
                    let prev = dom.nodes[parent].children[at - 1];
                    if let Kind::Text(existing) = &mut dom.nodes[prev].kind {
                        existing.push_str(&text);
                        return;
                    }
                }
                let node = dom.add(Kind::Text(text.to_string()));
                dom.insert_before(parent, node, *sibling);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<Attribute>) {
        let mut dom = self.dom.borrow_mut();
        if let Kind::Element { attrs: existing, .. } = &mut dom.nodes[*target].kind {
            for a in attrs {
                let key = attr_key(&a.name);
                if !existing.iter().any(|(k, _)| *k == key) {
                    existing.push((key, a.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.dom.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let mut dom = self.dom.borrow_mut();
        let kids = std::mem::take(&mut dom.nodes[*node].children);
        for kid in kids {
            dom.nodes[kid].parent = Some(*new_parent);
            dom.nodes[*new_parent].children.push(kid);
        }
    }
}

fn parse_opts() -> ParseOpts {
    // The JavaScript parser this replaces, jsdom and Gecko-without-scripts all treat <noscript>
    // content as markup.
    ParseOpts {
        tree_builder: TreeBuilderOpts { scripting_enabled: false, ..Default::default() },
        ..Default::default()
    }
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Writes the tree below the document node as the op array described in the module docs.
fn encode(dom: &Dom) -> String {
    let mut out = String::with_capacity(4096);
    out.push('[');
    let mut first = true;
    let mut sep = |out: &mut String| {
        if first {
            first = false;
        } else {
            out.push(',');
        }
    };
    // (node, index of its next child to visit); iterative so nesting depth cannot overflow the stack.
    let mut stack: Vec<(NodeId, usize)> = vec![(DOCUMENT, 0)];
    while let Some(&(id, next)) = stack.last() {
        let Some(&child) = dom.nodes[id].children.get(next) else {
            stack.pop();
            if id != DOCUMENT {
                sep(&mut out);
                out.push('0');
            }
            continue;
        };
        if let Some(top) = stack.last_mut() {
            top.1 += 1;
        }
        match &dom.nodes[child].kind {
            Kind::Element { name, attrs } => {
                sep(&mut out);
                out.push_str("1,");
                push_json_str(&mut out, &name.local);
                let _ = write!(out, ",{}", attrs.len());
                for (key, value) in attrs {
                    out.push(',');
                    push_json_str(&mut out, key);
                    out.push(',');
                    push_json_str(&mut out, value);
                }
                stack.push((child, 0));
            }
            Kind::Text(text) => {
                sep(&mut out);
                out.push_str("2,");
                push_json_str(&mut out, text);
            }
            Kind::Comment(text) => {
                sep(&mut out);
                out.push_str("3,");
                push_json_str(&mut out, text);
            }
            Kind::Document | Kind::Other => {}
        }
    }
    out.push(']');
    out
}

/// Parses `html` as a full document and returns its tree as a JSON op array.
///
/// Returns an empty string when the native parser cannot serve the call, which tells the sandbox
/// to use its JavaScript parser instead.
pub(crate) fn parse_html_to_ops(html: &str) -> String {
    #[cfg(test)]
    {
        if DISABLE_NATIVE_DOM.load(std::sync::atomic::Ordering::SeqCst) {
            return String::new();
        }
        NATIVE_PARSE_RUNS.with(|n| n.set(n.get() + 1));
    }
    // A panic must not unwind into QuickJS's C frames.
    catch_unwind(AssertUnwindSafe(|| {
        let sink = Sink { dom: RefCell::new(Dom::new()) };
        let dom = html5ever::parse_document(sink, parse_opts()).one(html);
        encode(&dom)
    }))
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn ops(html: &str) -> Vec<Value> {
        let raw = parse_html_to_ops(html);
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Array(a)) => a,
            other => panic!("not an op array: {other:?} from {raw}"),
        }
    }

    /// Renders ops as an indented outline: `<tag a=b>`, `"text"`, `<!--c-->`.
    fn outline(ops: &[Value]) -> Vec<String> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        let mut i = 0;
        while i < ops.len() {
            let op = ops[i].as_u64().unwrap_or(99);
            i += 1;
            match op {
                1 => {
                    let tag = ops[i].as_str().unwrap_or("").to_owned();
                    let n = ops[i + 1].as_u64().unwrap_or(0) as usize;
                    i += 2;
                    let mut attrs = String::new();
                    for _ in 0..n {
                        attrs.push_str(&format!(
                            " {}={}",
                            ops[i].as_str().unwrap_or(""),
                            ops[i + 1].as_str().unwrap_or("")
                        ));
                        i += 2;
                    }
                    out.push(format!("{}<{tag}{attrs}>", "  ".repeat(depth)));
                    depth += 1;
                }
                0 => depth = depth.saturating_sub(1),
                2 => {
                    out.push(format!("{}{:?}", "  ".repeat(depth), ops[i].as_str().unwrap_or("")));
                    i += 1;
                }
                3 => {
                    out.push(format!("{}<!--{}-->", "  ".repeat(depth), ops[i].as_str().unwrap_or("")));
                    i += 1;
                }
                other => panic!("unknown op {other}"),
            }
        }
        assert_eq!(depth, 0, "unbalanced ops");
        out
    }

    #[test]
    fn builds_html_head_body_around_a_bare_fragment() {
        let tree = outline(&ops("<p>hi"));
        assert_eq!(
            tree,
            ["<html>", "  <head>", "  <body>", "    <p>", "      \"hi\""].map(str::to_owned)
        );
    }

    #[test]
    fn decodes_entities_and_keeps_attribute_order() {
        let tree = outline(&ops(
            "<!DOCTYPE html><html><head></head><body><a href=\"/x?a=1&amp;b=2\" Class=\"k\">Caf&eacute; &#233; &amp;</a></body></html>",
        ));
        assert!(tree.contains(&"    <a href=/x?a=1&b=2 class=k>".to_owned()), "{tree:?}");
        assert!(tree.contains(&"      \"Café é &\"".to_owned()), "{tree:?}");
    }

    #[test]
    fn script_and_style_are_raw_text_and_noscript_is_markup() {
        let tree = outline(&ops(
            "<html><head><script>if (a < b && c) {}</script></head><body><noscript><img src=x></noscript></body></html>",
        ));
        assert!(tree.iter().any(|l| l.trim() == "\"if (a < b && c) {}\""), "{tree:?}");
        assert!(tree.iter().any(|l| l.trim() == "<img src=x>"), "{tree:?}");
    }

    #[test]
    fn json_escaping_survives_quotes_controls_and_non_ascii() {
        let html = "<html><body><p title='a\"b\\c'>line1\nline2\t\u{1}\u{2028}\u{1F600}</p></body></html>";
        let tree = outline(&ops(html));
        assert!(tree.iter().any(|l| l.trim() == "<p title=a\"b\\c>"), "{tree:?}");
        assert!(
            tree.iter().any(|l| l.contains("\\u{1}") && l.contains('\u{1F600}') && l.contains("line1\\nline2")),
            "{tree:?}"
        );
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let html = format!("<html><body>{}x{}</body></html>", "<div>".repeat(20_000), "</div>".repeat(20_000));
        let ops = ops(&html);
        let opens = ops.iter().filter(|v| v.as_u64() == Some(1)).count();
        assert!(opens >= 20_000);
    }

    #[test]
    fn foreign_attribute_names_are_prefixed_and_lowercased() {
        let tree = outline(&ops(
            "<html><body><svg viewBox=\"0 0 1 1\"><use xlink:href=\"#a\"></use></svg></body></html>",
        ));
        assert!(tree.iter().any(|l| l.trim() == "<svg viewbox=0 0 1 1>"), "{tree:?}");
        assert!(tree.iter().any(|l| l.trim() == "<use xlink:href=#a>"), "{tree:?}");
    }
}
