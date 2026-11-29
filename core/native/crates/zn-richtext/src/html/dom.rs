//! A small arena DOM filled by html5ever (the HTML5 parsing algorithm), plus the HTML serialization algorithm.
//! This is the DOM the note reader works on: what `innerHTML` and `DOMParser` give Zotero's note editor.

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeBuilderOpts, TreeSink};
use html5ever::{local_name, namespace_url, ns, Attribute, ParseOpts, QualName};
use std::borrow::Cow;
use std::cell::{Ref, RefCell};

pub type NodeId = usize;

#[derive(Clone, Debug)]
pub enum Kind {
    Document,
    Element { name: QualName, attrs: Vec<(String, String)>, template: Option<NodeId> },
    Text(String),
    Comment(String),
    /// doctype / processing instruction: never part of a note
    Other,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: Kind,
}

#[derive(Clone, Debug, Default)]
pub struct Dom {
    pub nodes: Vec<Node>,
}

pub const DOCUMENT: NodeId = 0;

impl Dom {
    pub fn new() -> Dom {
        Dom { nodes: vec![Node { parent: None, children: vec![], kind: Kind::Document }] }
    }

    fn add(&mut self, kind: Kind) -> NodeId {
        self.nodes.push(Node { parent: None, children: vec![], kind });
        self.nodes.len() - 1
    }

    pub fn create_text(&mut self, s: &str) -> NodeId {
        self.add(Kind::Text(s.to_string()))
    }

    pub fn create_element(&mut self, tag: &str) -> NodeId {
        self.add(Kind::Element { name: QualName::new(None, ns!(html), tag.into()), attrs: vec![], template: None })
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    /// The element's lower-case local name (`""` for non-elements).
    pub fn tag(&self, id: NodeId) -> &str {
        match &self.nodes[id].kind {
            Kind::Element { name, .. } => &name.local,
            _ => "",
        }
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].kind, Kind::Element { .. })
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            Kind::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn attrs(&self, id: NodeId) -> &[(String, String)] {
        match &self.nodes[id].kind {
            Kind::Element { attrs, .. } => attrs,
            _ => &[],
        }
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.attrs(id).iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let Kind::Element { attrs, .. } = &mut self.nodes[id].kind {
            match attrs.iter_mut().find(|(k, _)| k == name) {
                Some(a) => a.1 = value.to_string(),
                None => attrs.push((name.to_string(), value.to_string())),
            }
        }
    }

    pub fn index_in_parent(&self, id: NodeId) -> Option<usize> {
        let p = self.nodes[id].parent?;
        self.nodes[p].children.iter().position(|c| *c == id)
    }

    pub fn previous_sibling(&self, id: NodeId) -> Option<NodeId> {
        let i = self.index_in_parent(id)?;
        let p = self.nodes[id].parent?;
        (i > 0).then(|| self.nodes[p].children[i - 1])
    }

    pub fn detach(&mut self, id: NodeId) {
        if let Some(p) = self.nodes[id].parent.take() {
            self.nodes[p].children.retain(|c| *c != id);
        }
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: NodeId) {
        self.detach(child);
        let i = self.nodes[parent].children.iter().position(|c| *c == before).unwrap_or(self.nodes[parent].children.len());
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.insert(i, child);
    }

    /// `textContent`
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: NodeId, out: &mut String) {
        match &self.nodes[id].kind {
            Kind::Text(t) => out.push_str(t),
            Kind::Element { .. } | Kind::Document => {
                for c in &self.nodes[id].children {
                    self.collect_text(*c, out);
                }
            }
            _ => {}
        }
    }

    /// Document-order descendants of `id` that are elements.
    pub fn descendant_elements(&self, id: NodeId, out: &mut Vec<NodeId>) {
        for c in &self.nodes[id].children {
            if self.is_element(*c) {
                out.push(*c);
            }
            self.descendant_elements(*c, out);
        }
    }

    // ---------------------------------------------------------------- serialization

    /// `innerHTML`: the HTML serialization algorithm over the children of `id`.
    pub fn inner_html(&self, id: NodeId) -> String {
        let mut out = String::new();
        let raw = matches!(self.tag(id), "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext");
        for c in &self.nodes[id].children {
            self.write_node(*c, raw, &mut out);
        }
        out
    }

    fn write_node(&self, id: NodeId, raw_parent: bool, out: &mut String) {
        match &self.nodes[id].kind {
            Kind::Text(t) => {
                if raw_parent {
                    out.push_str(t);
                } else {
                    escape_text(t, out);
                }
            }
            Kind::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            Kind::Element { name, attrs, .. } => {
                let tag: &str = &name.local;
                out.push('<');
                out.push_str(tag);
                for (k, v) in attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    escape_attr(v, out);
                    out.push('"');
                }
                out.push('>');
                if is_void(tag) {
                    return;
                }
                let raw = matches!(tag, "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext");
                for c in &self.nodes[id].children {
                    self.write_node(*c, raw, out);
                }
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
            Kind::Document | Kind::Other => {}
        }
    }
}

pub fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "basefont" | "bgsound" | "br" | "col" | "embed" | "frame" | "hr" | "img" | "input" | "keygen" | "link" | "meta" | "param" | "source" | "track" | "wbr"
    )
}

pub fn escape_text(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

pub fn escape_attr(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

// -------------------------------------------------------------------------- html5ever sink

struct Sink {
    dom: RefCell<Dom>,
}

type Handle = NodeId;

impl Sink {
    fn append_node(&self, parent: Handle, child: NodeOrText<Handle>) {
        let mut dom = self.dom.borrow_mut();
        match child {
            NodeOrText::AppendNode(n) => dom.append_child(parent, n),
            NodeOrText::AppendText(t) => {
                if let Some(&last) = dom.nodes[parent].children.last() {
                    if let Kind::Text(s) = &mut dom.nodes[last].kind {
                        s.push_str(&t);
                        return;
                    }
                }
                let n = dom.create_text(&t);
                dom.append_child(parent, n);
            }
        }
    }
}

impl TreeSink for Sink {
    type Handle = Handle;
    type Output = Dom;
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Dom {
        self.dom.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        DOCUMENT
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> Ref<'a, QualName> {
        Ref::map(self.dom.borrow(), |d| match &d.nodes[*target].kind {
            Kind::Element { name, .. } => name,
            _ => panic!("not an element"),
        })
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        let mut dom = self.dom.borrow_mut();
        let attrs = attrs.into_iter().map(|a| (qualified(&a.name), a.value.to_string())).collect();
        let is_template = flags.template;
        let id = dom.add(Kind::Element { name, attrs, template: None });
        if is_template {
            let frag = dom.add(Kind::Document);
            if let Kind::Element { template, .. } = &mut dom.nodes[id].kind {
                *template = Some(frag);
            }
        }
        id
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        self.dom.borrow_mut().add(Kind::Comment(text.to_string()))
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Handle {
        self.dom.borrow_mut().add(Kind::Other)
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.append_node(*parent, child);
    }

    fn append_based_on_parent_node(&self, element: &Handle, prev_element: &Handle, child: NodeOrText<Handle>) {
        let has_parent = self.dom.borrow().nodes[*element].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append_node(*prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _name: StrTendril, _public_id: StrTendril, _system_id: StrTendril) {}

    fn get_template_contents(&self, target: &Handle) -> Handle {
        match &self.dom.borrow().nodes[*target].kind {
            Kind::Element { template: Some(t), .. } => *t,
            _ => *target,
        }
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Handle, new_node: NodeOrText<Handle>) {
        let mut dom = self.dom.borrow_mut();
        let Some(parent) = dom.nodes[*sibling].parent else { return };
        match new_node {
            NodeOrText::AppendNode(n) => dom.insert_before(parent, n, *sibling),
            NodeOrText::AppendText(t) => {
                let i = dom.nodes[parent].children.iter().position(|c| c == sibling).unwrap_or(0);
                if i > 0 {
                    let prev = dom.nodes[parent].children[i - 1];
                    if let Kind::Text(s) = &mut dom.nodes[prev].kind {
                        s.push_str(&t);
                        return;
                    }
                }
                let n = dom.create_text(&t);
                dom.insert_before(parent, n, *sibling);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        let mut dom = self.dom.borrow_mut();
        if let Kind::Element { attrs: existing, .. } = &mut dom.nodes[*target].kind {
            for a in attrs {
                let name = qualified(&a.name);
                if !existing.iter().any(|(k, _)| *k == name) {
                    existing.push((name, a.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        self.dom.borrow_mut().detach(*target);
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let mut dom = self.dom.borrow_mut();
        let kids = std::mem::take(&mut dom.nodes[*node].children);
        for k in kids {
            dom.nodes[k].parent = Some(*new_parent);
            dom.nodes[*new_parent].children.push(k);
        }
    }
}

/// An attribute name as the DOM reports it (`xlink:href` for the foreign-content ones).
fn qualified(n: &QualName) -> String {
    match &n.prefix {
        Some(p) if !p.is_empty() => format!("{}:{}", p, n.local),
        _ => n.local.to_string(),
    }
}

fn opts() -> ParseOpts {
    // jsdom and Gecko parse note HTML without scripting (`<noscript>` is ordinary markup)
    ParseOpts { tree_builder: TreeBuilderOpts { scripting_enabled: false, ..Default::default() }, ..Default::default() }
}

/// `body.innerHTML = html`: the nodes a fragment parse in a `<body>` context gives, as the children of the returned root.
pub fn parse_body_fragment(html: &str) -> (Dom, NodeId) {
    let sink = Sink { dom: RefCell::new(Dom::new()) };
    let ctx = QualName::new(None, ns!(html), local_name!("body"));
    let dom = html5ever::parse_fragment(sink, opts(), ctx, vec![]).one(html);
    // the fragment parser puts the result under a synthetic <html> element
    let root = dom.nodes[DOCUMENT].children.iter().copied().find(|c| dom.is_element(*c)).unwrap_or(DOCUMENT);
    (dom, root)
}

/// `new DOMParser().parseFromString(html, "text/html").body`
pub fn parse_document_body(html: &str) -> (Dom, NodeId) {
    let sink = Sink { dom: RefCell::new(Dom::new()) };
    let dom = html5ever::parse_document(sink, opts()).one(html);
    let body = find_body(&dom, DOCUMENT).unwrap_or(DOCUMENT);
    (dom, body)
}

fn find_body(dom: &Dom, id: NodeId) -> Option<NodeId> {
    for &c in dom.children(id) {
        if dom.tag(c) == "body" {
            return Some(c);
        }
        if dom.tag(c) == "html" {
            if let Some(b) = find_body(dom, c) {
                return Some(b);
            }
        }
    }
    None
}
