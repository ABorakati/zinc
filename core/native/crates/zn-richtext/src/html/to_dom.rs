//! prosemirror-model's `DOMSerializer` with Zotero's `toDOM` rules, then `buildToHTML`'s layout (newlines around block
//! elements, a list item's lone `<p>` unwrapped, the schema version lowered when there is no underline annotation, NFC).

use super::css::normalize_css_text;
use super::dom::{Dom, Kind, NodeId, DOCUMENT};
use super::js;
use super::metadata::{citation_inner, Inner};
use super::schema::{schema, PMark, PNode, Schema};
use super::NoteMeta;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

/// The note as Zotero's `buildToHTML` writes it. `doc` is the doc node.
pub fn build_html(doc: &PNode, meta: &NoteMeta) -> String {
    let s = schema();
    // an empty note (one empty text block) is the empty string
    if doc.content.len() == 1 {
        let c = &doc.content[0];
        if s.nodes[c.ty].is_textblock() && c.content.is_empty() {
            return String::new();
        }
    }
    let mut dom = Dom::new();
    let body = dom.create_element("body");
    dom.append_child(DOCUMENT, body);
    let container = dom.create_element("div");
    let mut attrs: Vec<(String, String)> = vec![("data-schema-version".into(), "10".into())];
    if let Some(items) = meta.serialize_items() {
        attrs.push(("data-citation-items".into(), items));
    }
    attrs.sort();
    for (k, v) in &attrs {
        dom.set_attr(container, k, v);
    }
    dom.append_child(body, container);
    let mut w = Writer { dom: &mut dom, s, meta };
    w.fragment(&doc.content, container);
    layout(&mut dom, body);
    let mut all = vec![];
    dom.descendant_elements(body, &mut all);
    let has_underline = all.iter().any(|e| dom.tag(*e) == "span" && dom.attr(*e, "class").is_some_and(|c| c.split_ascii_whitespace().any(|x| x == "underline")));
    if !has_underline {
        dom.set_attr(container, "data-schema-version", "9");
    }
    let html = dom.inner_html(body);
    js::trim(&html).nfc().collect()
}

const TEXT_NODES: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6", "p", "pre"];
const BLOCK_NODES: &[&str] = &["ol", "ul", "li", "hr", "blockquote", "table", "th", "tr", "td", "thead", "tbody", "tfoot"];

fn layout(dom: &mut Dom, root: NodeId) {
    let mut all = vec![];
    dom.descendant_elements(root, &mut all);
    for node in all {
        let tag = dom.tag(node).to_string();
        let is_block = BLOCK_NODES.contains(&tag.as_str());
        if !is_block && !TEXT_NODES.contains(&tag.as_str()) {
            continue;
        }
        if is_block {
            let t = dom.create_text("\n");
            match dom.children(node).first().copied() {
                Some(first) => dom.insert_before(node, t, first),
                None => dom.append_child(node, t),
            }
        }
        let t = dom.create_text("\n");
        let parent = dom.parent(node).unwrap();
        let i = dom.index_in_parent(node).unwrap();
        match dom.children(parent).get(i + 1).copied() {
            Some(next) => dom.insert_before(parent, t, next),
            None => dom.append_child(parent, t),
        }
    }
    let mut lis = vec![];
    dom.descendant_elements(root, &mut lis);
    let lis: Vec<NodeId> = lis.into_iter().filter(|e| dom.tag(*e) == "li").collect();
    for li in lis {
        let elems: Vec<NodeId> = dom.children(li).iter().copied().filter(|c| dom.is_element(*c)).collect();
        if elems.len() == 1 && dom.tag(elems[0]) == "p" {
            let p = elems[0];
            let kids: Vec<NodeId> = dom.children(p).to_vec();
            for k in kids {
                dom.insert_before(li, k, p);
            }
            dom.detach(p);
        }
    }
}

struct Writer<'a> {
    dom: &'a mut Dom,
    s: &'static Schema,
    meta: &'a NoteMeta,
}

fn set_opt(dom: &mut Dom, el: NodeId, name: &str, v: Option<&Value>) {
    match v {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => dom.set_attr(el, name, s),
        Some(v) => dom.set_attr(el, name, &js::to_string(v)),
    }
}

/// `style` assigned through `style.cssText`
fn set_style(dom: &mut Dom, el: NodeId, text: &str) {
    dom.set_attr(el, "style", &normalize_css_text(text));
}

fn back_comp_indent(n: &PNode) -> Option<(String, String)> {
    let indent = n.attrs.get("indent").filter(|v| js::truthy(v))?;
    let px = match indent {
        Value::Number(x) => js::js_f64(x.as_f64().unwrap_or(0.0) * 40.0),
        v => js::js_f64(js::to_number(&js::to_string(v)).unwrap_or(f64::NAN) * 40.0),
    };
    let dir = n.attrs.get("dir").filter(|v| js::truthy(v)).map(js::to_string);
    let name = if dir.as_deref() == Some("rtl") { "padding-right" } else { "padding-left" };
    Some((name.into(), format!("{px}px")))
}

fn style_attr(n: &PNode, with_align: bool) -> Option<String> {
    let mut list = vec![];
    if with_align {
        if let Some(a) = n.attrs.get("align").filter(|v| js::truthy(v)) {
            list.push(format!("text-align: {}", js::to_string(a)));
        }
    }
    if let Some((k, v)) = back_comp_indent(n) {
        list.push(format!("{k}: {v}"));
    }
    (!list.is_empty()).then(|| list.join(";"))
}

impl Writer<'_> {
    fn el(&mut self, tag: &str) -> NodeId {
        self.dom.create_element(tag)
    }

    fn text_block_attrs(&mut self, el: NodeId, n: &PNode, align: bool, with_id: bool) {
        if let Some(st) = style_attr(n, align) {
            set_style(self.dom, el, &st);
        }
        if with_id {
            set_opt(self.dom, el, "id", n.attrs.get("id"));
        }
        set_opt(self.dom, el, "dir", n.attrs.get("dir"));
        set_opt(self.dom, el, "data-indent", n.attrs.get("indent"));
    }

    /// `serializeFragment`: nodes with their marks nested as shared as possible.
    fn fragment(&mut self, nodes: &[PNode], target: NodeId) {
        let mut top = target;
        let mut active: Vec<(PMark, NodeId)> = vec![];
        for node in nodes {
            if !active.is_empty() || !node.marks.is_empty() {
                let (mut keep, mut rendered) = (0, 0);
                while keep < active.len() && rendered < node.marks.len() {
                    if node.marks[rendered] != active[keep].0 {
                        break;
                    }
                    keep += 1;
                    rendered += 1;
                }
                while keep < active.len() {
                    top = active.pop().unwrap().1;
                }
                while rendered < node.marks.len() {
                    let add = node.marks[rendered].clone();
                    rendered += 1;
                    let m = self.mark(&add);
                    active.push((add, top));
                    self.dom.append_child(top, m);
                    top = m;
                }
            }
            if let Some(d) = self.node(node) {
                self.dom.append_child(top, d);
            }
        }
    }

    fn mark(&mut self, m: &PMark) -> NodeId {
        let name = self.s.marks[m.ty].name;
        let get = |k: &str| m.attrs.get(k);
        match name {
            "strong" => self.el("strong"),
            "em" => self.el("em"),
            "underline" => {
                let el = self.el("u");
                if let Some(c) = get("color").filter(|v| js::truthy(v)) {
                    set_style(self.dom, el, &format!("text-decoration-color: {};", js::to_string(c)));
                }
                el
            }
            "strike" => {
                let el = self.el("span");
                set_style(self.dom, el, "text-decoration: line-through");
                el
            }
            "subsup" => {
                let tag = get("type").map(js::to_string).unwrap_or_else(|| "sub".into());
                self.el(&tag)
            }
            "textColor" => {
                let el = self.el("span");
                set_style(self.dom, el, &format!("color: {}", get("color").map(js::to_string).unwrap_or_default()));
                el
            }
            "backgroundColor" => {
                let el = self.el("span");
                set_style(self.dom, el, &format!("background-color: {}", get("color").map(js::to_string).unwrap_or_default()));
                el
            }
            "link" => {
                let el = self.el("a");
                for (k, v) in &m.attrs {
                    set_opt(self.dom, el, k, Some(v));
                }
                self.dom.set_attr(el, "rel", "noopener noreferrer nofollow");
                el
            }
            _ => self.el("code"),
        }
    }

    fn encode_object(v: Option<&Value>) -> Option<String> {
        match v? {
            Value::Object(_) | Value::Array(_) | Value::Null => Some(js::encode_uri_component(&js::stringify(v?))),
            _ => None,
        }
    }

    fn node(&mut self, n: &PNode) -> Option<NodeId> {
        let s = self.s;
        let name = s.nodes[n.ty].name;
        if let Some(t) = &n.text {
            // two spaces in a row are written as space + no-break space
            return Some(self.dom.create_text(&t.replace("  ", " \u{a0}")));
        }
        let content_text = || n.content.iter().filter_map(|c| c.text.clone()).collect::<String>();
        Some(match name {
            "paragraph" => {
                let el = self.el("p");
                self.text_block_attrs(el, n, true, false);
                self.fragment(&n.content, el);
                el
            }
            "heading" => {
                let level = n.attrs.get("level").map(js::to_string).unwrap_or_else(|| "1".into());
                let el = self.el(&format!("h{level}"));
                self.text_block_attrs(el, n, true, true);
                self.fragment(&n.content, el);
                el
            }
            "math_display" => {
                let el = self.el("pre");
                self.dom.set_attr(el, "class", "math");
                let t = self.dom.create_text(&format!("$${}$$", content_text()));
                self.dom.append_child(el, t);
                el
            }
            "codeBlock" => {
                let el = self.el("pre");
                self.text_block_attrs(el, n, false, false);
                self.fragment(&n.content, el);
                el
            }
            "blockquote" => self.container("blockquote", n),
            "horizontalRule" => self.el("hr"),
            "orderedList" => {
                let el = self.el("ol");
                match n.attrs.get("order") {
                    Some(Value::Number(x)) if x.as_f64() == Some(1.0) => {}
                    Some(Value::Number(x)) => self.dom.set_attr(el, "start", &js::to_string(&Value::Number(x.clone()))),
                    Some(Value::Null) => self.dom.set_attr(el, "start", "NaN"),
                    other => set_opt(self.dom, el, "start", other),
                }
                set_opt(self.dom, el, "dir", n.attrs.get("dir"));
                self.fragment(&n.content, el);
                el
            }
            "bulletList" => {
                let el = self.el("ul");
                set_opt(self.dom, el, "dir", n.attrs.get("dir"));
                self.fragment(&n.content, el);
                el
            }
            "listItem" => self.container("li", n),
            "table" => {
                let el = self.el("table");
                let tb = self.el("tbody");
                self.dom.append_child(el, tb);
                self.fragment(&n.content, tb);
                el
            }
            "table_row" => self.container("tr", n),
            "table_cell" | "table_header" => {
                let el = self.el(if name == "table_cell" { "td" } else { "th" });
                for k in ["colspan", "rowspan"] {
                    if let Some(v) = n.attrs.get(k) {
                        // `!= 1`
                        let one = v.as_f64() == Some(1.0);
                        if !one {
                            set_opt(self.dom, el, k, Some(v));
                        }
                    }
                }
                if let Some(Value::Array(w)) = n.attrs.get("colwidth") {
                    let t = w.iter().map(js::to_string).collect::<Vec<_>>().join(",");
                    self.dom.set_attr(el, "data-colwidth", &t);
                }
                if let Some(bg) = n.attrs.get("background").filter(|v| js::truthy(v)) {
                    set_style(self.dom, el, &format!("background-color: {};", js::to_string(bg)));
                }
                self.fragment(&n.content, el);
                el
            }
            "hardBreak" => self.el("br"),
            "image" => {
                let el = self.el("img");
                for (attr, key) in [("src", "src"), ("alt", "alt"), ("title", "title"), ("width", "width"), ("height", "height"), ("data-attachment-key", "attachmentKey")] {
                    set_opt(self.dom, el, attr, n.attrs.get(key));
                }
                match n.attrs.get("annotation") {
                    None | Some(Value::Null) => {}
                    Some(v) if !js::truthy(v) => set_opt(self.dom, el, "data-annotation", Some(v)),
                    v => {
                        if let Some(e) = Self::encode_object(v) {
                            self.dom.set_attr(el, "data-annotation", &e);
                        }
                    }
                }
                el
            }
            "citation" => {
                let el = self.el("span");
                self.dom.set_attr(el, "class", "citation");
                let citation = n.attrs.get("citation").cloned().unwrap_or(Value::Null);
                if let Some(e) = Self::encode_object(Some(&citation)) {
                    self.dom.set_attr(el, "data-citation", &e);
                }
                for part in citation_inner(&citation, self.meta) {
                    match part {
                        Inner::Text(t) => {
                            let x = self.dom.create_text(&t);
                            self.dom.append_child(el, x);
                        }
                        Inner::Item(t) => {
                            let sp = self.el("span");
                            self.dom.set_attr(sp, "class", "citation-item");
                            let x = self.dom.create_text(&t);
                            self.dom.append_child(sp, x);
                            self.dom.append_child(el, sp);
                        }
                    }
                }
                el
            }
            "highlight" | "underline_annotation" => {
                let el = self.el("span");
                self.dom.set_attr(el, "class", if name == "highlight" { "highlight" } else { "underline" });
                let ann = n.attrs.get("annotation").cloned().unwrap_or(Value::Null);
                if let Some(e) = Self::encode_object(Some(&ann)) {
                    self.dom.set_attr(el, "data-annotation", &e);
                }
                self.fragment(&n.content, el);
                el
            }
            "math_inline" => {
                let el = self.el("span");
                self.dom.set_attr(el, "class", "math");
                let t = self.dom.create_text(&format!("${}$", content_text()));
                self.dom.append_child(el, t);
                el
            }
            _ => return None,
        })
    }

    fn container(&mut self, tag: &str, n: &PNode) -> NodeId {
        let el = self.el(tag);
        self.fragment(&n.content, el);
        el
    }
}

#[allow(dead_code)]
fn _kind_used(_: &Kind) {}
