//! Native HTML parsing for the translator sandbox's DOM (`translator_js`).
//!
//! The sandbox DOM is a small JavaScript shim. Its own character-by-character HTML parser needs
//! seconds in interpreted JS on a multi-megabyte article page. This module parses the page with
//! `html5ever` (the HTML5 algorithm Gecko and parse5 follow, with the full named-entity table)
//! in a few milliseconds and transfers the tree across the Wasmtime host boundary as a compact
//! binary `[ops, strings]` payload, avoiding JSON serialization and `JSON.parse()`. The guest
//! decodes it directly into `[Int32Array, string[]]` and replays the opcode stream into its own
//! `Element` / `Node` objects:
//!
//! ```text
//! 1, tag_idx, <n>, k1_idx, v1_idx, ... kN_idx, vN_idx   open an element
//! 0                                                      close the innermost open element
//! 2, text_idx                                            text node
//! 3, comment_idx                                         comment node
//! ```
//!
//! Ops come in document order, so JavaScript only needs a stack. Tag names, attribute names, and
//! short repeated strings are deduplicated in the string table so QuickJS allocates them once. The
//! parse runs with scripting off, so `<noscript>` content is ordinary markup, as in the JavaScript
//! parser it replaces, and `<template>` content stays under the template element.

#![cfg(not(target_arch = "wasm32"))]

use std::borrow::Cow;
use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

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
    Element {
        name: QualName,
        attrs: Vec<(String, String)>,
    },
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
            nodes: vec![Node {
                parent: None,
                children: Vec::new(),
                kind: Kind::Document,
            }],
            placeholder: QualName::new(None, "".into(), "".into()),
        }
    }

    fn add(&mut self, kind: Kind) -> NodeId {
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind,
        });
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

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> NodeId {
        let attrs = attrs
            .into_iter()
            .map(|a| (attr_key(&a.name), a.value.to_string()))
            .collect();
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

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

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
        let Some(parent) = dom.nodes[*sibling].parent else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(node) => dom.insert_before(parent, node, *sibling),
            NodeOrText::AppendText(text) => {
                let at = dom.nodes[parent]
                    .children
                    .iter()
                    .position(|c| c == sibling)
                    .unwrap_or(0);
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
        if let Kind::Element {
            attrs: existing, ..
        } = &mut dom.nodes[*target].kind
        {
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
        tree_builder: TreeBuilderOpts {
            scripting_enabled: false,
            ..Default::default()
        },
        ..Default::default()
    }
}

const OP_CLOSE: i32 = 0;
const OP_OPEN: i32 = 1;
const OP_TEXT: i32 = 2;
const OP_COMMENT: i32 = 3;
/// Short strings (empty values, repeated classes, indentation text) are interned so QuickJS
/// allocates them once; longer unique strings push directly without hashing overhead.
const INTERN_MAX_BYTES: usize = 64;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct DomOpsIr {
    /// Compact opcode stream transferred as a single `Int32Array` (zero boxing):
    /// - `1, tag_idx, attr_count, k1_idx, v1_idx, ...`  open element
    /// - `0`                                            close element
    /// - `2, text_idx`                                  text node
    /// - `3, comment_idx`                               comment node
    pub(crate) ops: Vec<i32>,
    /// String table referenced by indices in `ops` (tag names, attr names,
    /// and short repeated strings deduplicated to cut QuickJS string allocs).
    pub(crate) strings: Vec<String>,
}

struct StringPool {
    strings: Vec<String>,
    interned: HashMap<String, i32>,
}

impl StringPool {
    fn new() -> Self {
        Self {
            strings: Vec::with_capacity(256),
            interned: HashMap::with_capacity(256),
        }
    }

    fn push_direct(&mut self, s: String) -> Option<i32> {
        let idx = i32::try_from(self.strings.len()).ok()?;
        self.strings.push(s);
        Some(idx)
    }

    fn intern_str(&mut self, s: &str) -> Option<i32> {
        if let Some(&idx) = self.interned.get(s) {
            return Some(idx);
        }
        let owned = s.to_owned();
        let idx = self.push_direct(owned.clone())?;
        self.interned.insert(owned, idx);
        Some(idx)
    }

    fn intern_owned(&mut self, s: String) -> Option<i32> {
        if let Some(&idx) = self.interned.get(s.as_str()) {
            return Some(idx);
        }
        let idx = self.push_direct(s.clone())?;
        self.interned.insert(s, idx);
        Some(idx)
    }

    fn intern_if_short(&mut self, s: String) -> Option<i32> {
        if s.len() <= INTERN_MAX_BYTES {
            self.intern_owned(s)
        } else {
            self.push_direct(s)
        }
    }
}

/// Encodes the tree below the document node into [`DomOpsIr`].
fn encode(mut dom: Dom) -> Option<DomOpsIr> {
    let mut ops = Vec::with_capacity(dom.nodes.len().saturating_mul(4).max(64));
    let mut pool = StringPool::new();
    // (node, index of its next child to visit); iterative so nesting depth cannot overflow the stack.
    let mut stack: Vec<(NodeId, usize)> = vec![(DOCUMENT, 0)];
    while let Some(&(id, next)) = stack.last() {
        let Some(&child) = dom.nodes[id].children.get(next) else {
            stack.pop();
            if id != DOCUMENT {
                ops.push(OP_CLOSE);
            }
            continue;
        };
        if let Some(top) = stack.last_mut() {
            top.1 += 1;
        }
        let kind = std::mem::replace(&mut dom.nodes[child].kind, Kind::Other);
        match kind {
            Kind::Element { name, attrs } => {
                let tag_idx = pool.intern_str(&name.local)?;
                let attr_count = i32::try_from(attrs.len()).ok()?;
                ops.push(OP_OPEN);
                ops.push(tag_idx);
                ops.push(attr_count);
                for (key, value) in attrs {
                    let k_idx = pool.intern_owned(key)?;
                    let v_idx = pool.intern_if_short(value)?;
                    ops.push(k_idx);
                    ops.push(v_idx);
                }
                stack.push((child, 0));
            }
            Kind::Text(text) => {
                let text_idx = pool.intern_if_short(text)?;
                ops.push(OP_TEXT);
                ops.push(text_idx);
            }
            Kind::Comment(text) => {
                let text_idx = pool.intern_if_short(text)?;
                ops.push(OP_COMMENT);
                ops.push(text_idx);
            }
            Kind::Document | Kind::Other => {}
        }
    }
    if ops.is_empty() {
        return None;
    }
    Some(DomOpsIr {
        ops,
        strings: pool.strings,
    })
}

/// Parses `html` as a full document and returns its compact op stream + deduplicated string pool.
///
/// Returns `None` when the native parser cannot serve the call (disabled, panic, empty tree, or
/// index overflow), which tells the sandbox to use its JavaScript parser instead.
pub(crate) fn parse_html_to_ir(html: &str) -> Option<DomOpsIr> {
    #[cfg(test)]
    {
        if DISABLE_NATIVE_DOM.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        NATIVE_PARSE_RUNS.with(|n| n.set(n.get() + 1));
    }
    // A panic must not unwind into QuickJS's C frames.
    catch_unwind(AssertUnwindSafe(|| {
        let sink = Sink {
            dom: RefCell::new(Dom::new()),
        };
        let dom = html5ever::parse_document(sink, parse_opts()).one(html);
        encode(dom)
    }))
    .ok()
    .flatten()
}

/// Minimum HTML byte length eligible for the single-entry host IR cache.
const NATIVE_CACHE_MIN_BYTES: usize = 4096;
/// Maximum HTML byte length eligible for the single-entry host IR cache.
const NATIVE_CACHE_MAX_BYTES: usize = 2_000_000;

thread_local! {
    /// Single-entry host cache of `(html, binary_ir)` so consecutive candidate translators running
    /// in fresh Wasmtime stores against the same page skip re-running `html5ever`.
    static LAST_NATIVE_DOM_IR: RefCell<Option<(String, Vec<u8>)>> = const { RefCell::new(None) };
}

/// Encodes [`DomOpsIr`] into the compact little-endian binary wire format read by
/// `zn-translator-guest`:
/// `[ops_len: u32][ops: i32 * ops_len][strings_len: u32]([len: u32][utf8_bytes])*`.
pub(crate) fn encode_ir_binary(ir: &DomOpsIr) -> Option<Vec<u8>> {
    let ops_len = u32::try_from(ir.ops.len()).ok()?;
    let strings_len = u32::try_from(ir.strings.len()).ok()?;
    let string_bytes_total: usize = ir.strings.iter().map(|s| s.len().saturating_add(4)).sum();
    let total_cap = 8usize
        .saturating_add(ir.ops.len().saturating_mul(4))
        .saturating_add(string_bytes_total);
    let mut out = Vec::with_capacity(total_cap);
    out.extend_from_slice(&ops_len.to_le_bytes());
    for &op in &ir.ops {
        out.extend_from_slice(&op.to_le_bytes());
    }
    out.extend_from_slice(&strings_len.to_le_bytes());
    for s in &ir.strings {
        let len = u32::try_from(s.len()).ok()?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    Some(out)
}

/// Decodes a binary [`DomOpsIr`] produced by [`encode_ir_binary`].
#[cfg(test)]
pub(crate) fn decode_ir_binary(bytes: &[u8]) -> Option<DomOpsIr> {
    fn read_u32(bytes: &[u8], pos: &mut usize) -> Option<u32> {
        let end = pos.checked_add(4)?;
        let arr: [u8; 4] = bytes.get(*pos..end)?.try_into().ok()?;
        *pos = end;
        Some(u32::from_le_bytes(arr))
    }

    let mut pos = 0usize;
    let ops_len = read_u32(bytes, &mut pos)? as usize;
    let mut ops = Vec::with_capacity(ops_len);
    for _ in 0..ops_len {
        let raw = read_u32(bytes, &mut pos)?;
        ops.push(i32::from_le_bytes(raw.to_le_bytes()));
    }
    let strings_len = read_u32(bytes, &mut pos)? as usize;
    let mut strings = Vec::with_capacity(strings_len);
    for _ in 0..strings_len {
        let s_len = read_u32(bytes, &mut pos)? as usize;
        let end = pos.checked_add(s_len)?;
        let s_bytes = bytes.get(pos..end)?;
        pos = end;
        let s = std::str::from_utf8(s_bytes).ok()?.to_owned();
        strings.push(s);
    }
    if pos != bytes.len() {
        return None;
    }
    Some(DomOpsIr { ops, strings })
}

/// Parses `html` with `html5ever` (reusing the last cached large-page binary IR across candidate
/// translator runs) and returns the compact binary opcode stream for the WASM guest.
///
/// Returns `None` when the native parser is disabled or cannot serve the call so the sandbox
/// falls back to its JavaScript parser.
pub(crate) fn parse_html_to_binary_cached(html: &str) -> Option<Vec<u8>> {
    #[cfg(test)]
    if DISABLE_NATIVE_DOM.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }

    let cacheable = html.len() >= NATIVE_CACHE_MIN_BYTES && html.len() <= NATIVE_CACHE_MAX_BYTES;
    if cacheable {
        let hit = LAST_NATIVE_DOM_IR.with(|cell| {
            let guard = cell.borrow();
            guard
                .as_ref()
                .filter(|(cached_html, _)| cached_html == html)
                .map(|(_, bytes)| bytes.clone())
        });
        if let Some(bytes) = hit {
            return Some(bytes);
        }
    }

    let ir = parse_html_to_ir(html)?;
    let encoded = encode_ir_binary(&ir)?;
    if cacheable {
        LAST_NATIVE_DOM_IR.with(|cell| {
            *cell.borrow_mut() = Some((html.to_owned(), encoded.clone()));
        });
    }
    Some(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ir(html: &str) -> DomOpsIr {
        parse_html_to_ir(html).expect("expected native DomOpsIr")
    }

    /// Renders `DomOpsIr` as an indented outline: `<tag a=b>`, `"text"`, `<!--c-->`.
    fn outline(ir: &DomOpsIr) -> Vec<String> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        let mut i = 0;
        let ops = &ir.ops;
        let strings = &ir.strings;
        let str_at = |idx: i32| -> &str {
            let u = usize::try_from(idx).expect("negative string index");
            strings.get(u).expect("string index out of bounds").as_str()
        };
        while i < ops.len() {
            let op = ops[i];
            i += 1;
            match op {
                OP_OPEN => {
                    let tag = str_at(ops[i]);
                    let n = usize::try_from(ops[i + 1]).expect("negative attr count");
                    i += 2;
                    let mut attrs = String::new();
                    for _ in 0..n {
                        attrs.push_str(&format!(" {}={}", str_at(ops[i]), str_at(ops[i + 1])));
                        i += 2;
                    }
                    out.push(format!("{}<{tag}{attrs}>", "  ".repeat(depth)));
                    depth += 1;
                }
                OP_CLOSE => depth = depth.saturating_sub(1),
                OP_TEXT => {
                    out.push(format!("{}{:?}", "  ".repeat(depth), str_at(ops[i])));
                    i += 1;
                }
                OP_COMMENT => {
                    out.push(format!("{}<!--{}-->", "  ".repeat(depth), str_at(ops[i])));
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
        let tree = outline(&ir("<p>hi"));
        assert_eq!(
            tree,
            ["<html>", "  <head>", "  <body>", "    <p>", "      \"hi\""].map(str::to_owned)
        );
    }

    #[test]
    fn decodes_entities_and_keeps_attribute_order() {
        let tree = outline(&ir(
            "<!DOCTYPE html><html><head></head><body><a href=\"/x?a=1&amp;b=2\" Class=\"k\">Caf&eacute; &#233; &amp;</a></body></html>",
        ));
        assert!(
            tree.contains(&"    <a href=/x?a=1&b=2 class=k>".to_owned()),
            "{tree:?}"
        );
        assert!(tree.contains(&"      \"Café é &\"".to_owned()), "{tree:?}");
    }

    #[test]
    fn script_style_textarea_raw_text_and_noscript_template_markup() {
        let tree = outline(&ir(
            "<html><head><script>if (a < b && c) {}</script><style>a > b { color: red; }</style></head><body><textarea><b>&amp;</b></textarea><noscript><img src=x></noscript><template><span class=t>ok</span></template></body></html>",
        ));
        assert!(
            tree.iter().any(|l| l.trim() == "\"if (a < b && c) {}\""),
            "{tree:?}"
        );
        assert!(
            tree.iter().any(|l| l.trim() == "\"a > b { color: red; }\""),
            "{tree:?}"
        );
        assert!(tree.iter().any(|l| l.trim() == "\"<b>&</b>\""), "{tree:?}");
        assert!(tree.iter().any(|l| l.trim() == "<img src=x>"), "{tree:?}");
        assert!(tree.iter().any(|l| l.trim() == "<template>"), "{tree:?}");
        assert!(
            tree.iter().any(|l| l.trim() == "<span class=t>"),
            "{tree:?}"
        );
    }

    #[test]
    fn special_chars_quotes_controls_and_non_ascii_survive_directly() {
        let html =
            "<html><body><p title='a\"b\\c'>line1\nline2\t\u{1}\u{2028}\u{1F600}</p></body></html>";
        let tree = outline(&ir(html));
        assert!(
            tree.iter().any(|l| l.trim() == "<p title=a\"b\\c>"),
            "{tree:?}"
        );
        assert!(
            tree.iter().any(|l| l.contains("\\u{1}")
                && l.contains('\u{1F600}')
                && l.contains("line1\\nline2")),
            "{tree:?}"
        );
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let html = format!(
            "<html><body>{}x{}</body></html>",
            "<div>".repeat(20_000),
            "</div>".repeat(20_000)
        );
        let parsed = ir(&html);
        let mut i = 0;
        let mut opens = 0usize;
        let mut depth = 0usize;
        while i < parsed.ops.len() {
            let op = parsed.ops[i];
            i += 1;
            match op {
                OP_OPEN => {
                    opens += 1;
                    depth += 1;
                    let attr_count = usize::try_from(parsed.ops[i + 1]).expect("attr count");
                    i += 2 + attr_count * 2;
                }
                OP_CLOSE => depth = depth.saturating_sub(1),
                OP_TEXT | OP_COMMENT => i += 1,
                other => panic!("unknown op {other}"),
            }
        }
        assert_eq!(depth, 0);
        assert!(opens >= 20_000);
        assert_eq!(
            parsed
                .strings
                .iter()
                .filter(|s| s.as_str() == "div")
                .count(),
            1,
            "repeated <div> tags must share one string-table entry"
        );
    }

    #[test]
    fn foreign_attribute_names_are_prefixed_and_lowercased() {
        let tree = outline(&ir(
            "<html><body><svg viewBox=\"0 0 1 1\"><use xlink:href=\"#a\"></use></svg></body></html>",
        ));
        assert!(
            tree.iter().any(|l| l.trim() == "<svg viewbox=0 0 1 1>"),
            "{tree:?}"
        );
        assert!(
            tree.iter().any(|l| l.trim() == "<use xlink:href=#a>"),
            "{tree:?}"
        );
    }

    #[test]
    fn string_pool_deduplicates_repeated_tags_and_attributes() {
        let long_a = "A".repeat(INTERN_MAX_BYTES + 16);
        let long_b = "B".repeat(INTERN_MAX_BYTES + 16);
        let html = format!(
            "<html><body>\
             <div class=\"card\"><span class=\"label\">one</span>{long_a}</div>\
             <div class=\"card\"><span class=\"label\">one</span>{long_b}</div>\
             <div class=\"card\"><span class=\"label\">one</span></div>\
             </body></html>"
        );
        let parsed = ir(&html);

        for repeated in ["div", "span", "class", "card", "label", "one"] {
            assert_eq!(
                parsed
                    .strings
                    .iter()
                    .filter(|s| s.as_str() == repeated)
                    .count(),
                1,
                "expected {repeated:?} to appear once in string pool: {:?}",
                parsed.strings
            );
        }
        assert!(parsed.strings.contains(&long_a));
        assert!(parsed.strings.contains(&long_b));
    }

    #[test]
    fn empty_dom_encodes_to_none() {
        assert_eq!(encode(Dom::new()), None);
    }

    #[test]
    fn encode_ir_binary_round_trips_ops_and_string_pool() {
        let html =
            "<div class=\"k\"><span class=\"k\">Caf\u{00e9}\n\"q\"\\s</span><!--note--></div>";
        let expected = ir(html);
        let encoded = encode_ir_binary(&expected).expect("binary encoding should succeed");
        let decoded = decode_ir_binary(&encoded).expect("binary decoding should succeed");
        assert_eq!(decoded, expected);

        // Truncated or trailing-garbage payloads must fail cleanly.
        assert_eq!(decode_ir_binary(&encoded[..encoded.len() - 1]), None);
        let mut extra = encoded;
        extra.push(0);
        assert_eq!(decode_ir_binary(&extra), None);
    }
}
