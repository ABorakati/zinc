//! prosemirror-model's `DOMParser` (`from_dom.ts`) with Zotero's parse rules (`schema/nodes.js`, `schema/marks.js`,
//! prosemirror-tables' `tableNodes`), over the arena DOM.

use super::css::Style;
use super::dom::{Dom, Kind, NodeId};
use super::js;
use super::schema::{join_text, schema, PMark, PNode, Schema, TypeId, DOC};
use serde_json::{Map, Value};

const OPT_PRESERVE_WS: u8 = 1;
const OPT_PRESERVE_WS_FULL: u8 = 2;

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{c}')
}

fn block_tag(n: &str) -> bool {
    matches!(
        n,
        "address" | "article" | "aside" | "blockquote" | "canvas" | "dd" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "hgroup" | "hr" | "li" | "noscript" | "ol" | "output" | "p" | "pre" | "section" | "table" | "tfoot" | "ul"
    )
}

fn ignore_tag(n: &str) -> bool {
    matches!(n, "head" | "noscript" | "object" | "script" | "style" | "title")
}

struct NodeCtx {
    uid: u64,
    ty: TypeId,
    attrs: Option<Map<String, Value>>,
    marks: Vec<PMark>,
    solid: bool,
    match_: Option<usize>,
    options: u8,
    content: Vec<PNode>,
}

#[allow(dead_code)]
enum Ws {
    Inherit,
    On,
    Full,
}

enum Rule {
    Mark(PMark),
    Node { ty: TypeId, attrs: Option<Map<String, Value>>, ws: Ws, math: Option<&'static str> },
}

pub struct Parser<'a> {
    dom: &'a mut Dom,
    s: &'static Schema,
    nodes: Vec<NodeCtx>,
    open: usize,
    needs_block: bool,
    local_ws: bool,
    next_uid: u64,
}

pub fn parse(dom: &mut Dom, root: NodeId) -> PNode {
    let s = schema();
    let mut p = Parser { dom, s, nodes: vec![], open: 0, needs_block: false, local_ws: false, next_uid: 0 };
    let top = p.new_ctx(DOC, None, vec![], true, None, 0);
    p.nodes.push(top);
    let kids: Vec<NodeId> = p.dom.children(root).to_vec();
    for k in kids {
        p.add_dom(k, &[]);
    }
    p.open = 0;
    p.close_extra();
    p.finish_ctx(0)
}

impl<'a> Parser<'a> {
    fn new_ctx(&mut self, ty: TypeId, attrs: Option<Map<String, Value>>, marks: Vec<PMark>, solid: bool, m: Option<usize>, options: u8) -> NodeCtx {
        self.next_uid += 1;
        NodeCtx { uid: self.next_uid, ty, attrs, marks, solid, match_: Some(m.unwrap_or_else(|| self.s.start(ty))), options, content: vec![] }
    }

    /// `NodeContext.finish(false)`, consuming the context at `i` (the content is taken out of it).
    fn finish_ctx(&mut self, i: usize) -> PNode {
        let s = self.s;
        let cx = &mut self.nodes[i];
        if cx.options & OPT_PRESERVE_WS == 0 {
            if let Some(last) = cx.content.last_mut() {
                if let Some(t) = &mut last.text {
                    let trimmed = t.trim_end_matches(is_ws).len();
                    if trimmed < t.len() {
                        if trimmed == 0 {
                            cx.content.pop();
                        } else {
                            t.truncate(trimmed);
                        }
                    }
                }
            }
        }
        let mut content = join_text(std::mem::take(&mut cx.content));
        if let Some(m) = cx.match_ {
            if let Some(fill) = s.fill_before(m, &[], true) {
                content.extend(fill);
            }
        }
        s.create(cx.ty, cx.attrs.as_ref(), content, cx.marks.clone())
    }

    fn inline_context(&self, cx: usize) -> bool {
        self.s.nodes[self.nodes[cx].ty].inline_content
    }

    // ------------------------------------------------------------------------------ DOM nodes

    fn add_dom(&mut self, id: NodeId, marks: &[PMark]) {
        match &self.dom.nodes[id].kind {
            Kind::Text(_) => self.add_text_node(id, marks),
            Kind::Element { .. } => self.add_element(id, marks),
            _ => {}
        }
    }

    fn add_text_node(&mut self, id: NodeId, marks: &[PMark]) {
        let mut value = self.dom.text(id).unwrap().to_string();
        let top = self.open;
        let opts = self.nodes[top].options;
        // "full" (2), true (1), false (0)
        let ws_full = opts & OPT_PRESERVE_WS_FULL != 0;
        let preserve = ws_full || self.local_ws || opts & OPT_PRESERVE_WS != 0;
        if ws_full || self.inline_context(top) || value.chars().any(|c| !is_ws(c)) {
            if !preserve {
                value = collapse_ws(&value);
                if value.starts_with(is_ws) && self.open == self.nodes.len() - 1 {
                    let node_before = self.nodes[top].content.last();
                    let prev_br = self.dom.previous_sibling(id).is_some_and(|p| self.dom.tag(p) == "br" && self.dom.is_element(p));
                    if node_before.is_none() || prev_br || node_before.is_some_and(|n| n.text.as_ref().is_some_and(|t| t.ends_with(is_ws))) {
                        value.remove(0);
                    }
                }
            } else if !ws_full {
                value = value.replace("\r\n", " ").replace(['\r', '\n'], " ");
            } else {
                value = value.replace("\r\n", "\n").replace('\r', "\n");
            }
            if !value.is_empty() {
                let cautious = !value.chars().any(|c| !js::is_js_space(c));
                let node = self.s.text(&value, vec![]);
                self.insert_node(node, marks, cautious);
            }
        }
    }

    fn add_element(&mut self, id: NodeId, marks: &[PMark]) {
        let outer_ws = self.local_ws;
        let mut top = self.open;
        let name = self.dom.tag(id).to_string();
        let style = Style::parse(self.dom.attr(id, "style").unwrap_or(""));
        if name == "pre" || style.get("white-space").is_some_and(|w| w.contains("pre")) {
            self.local_ws = true;
        }
        if name == "ol" || name == "ul" {
            self.normalize_list(id);
        }
        let rule = self.match_tag(id, &style);
        if rule.is_none() && ignore_tag(&name) {
            // findInside is a no-op without positions; ignoreFallback only concerns <br>
        } else if rule.is_none() {
            let old_needs = self.needs_block;
            let mut sync = false;
            let mut run = true;
            if block_tag(&name) {
                if !self.nodes[top].content.is_empty() && self.s.nodes[self.nodes[top].content[0].ty].is_inline && self.open > 0 {
                    self.open -= 1;
                    top = self.open;
                }
                sync = true;
            } else if self.dom.children(id).is_empty() {
                self.leaf_fallback(id, marks);
                run = false;
            }
            if run {
                let top_uid = self.nodes[top].uid;
                if let Some(inner) = self.read_styles(&style, marks) {
                    let kids: Vec<NodeId> = self.dom.children(id).to_vec();
                    for k in kids {
                        self.add_dom(k, &inner);
                    }
                }
                if sync {
                    self.sync_uid(top_uid);
                }
                self.needs_block = old_needs;
            }
        } else if let Some(inner) = self.read_styles(&style, marks) {
            self.add_element_by_rule(id, rule.unwrap(), inner);
        }
        self.local_ws = outer_ws;
    }

    fn leaf_fallback(&mut self, id: NodeId, marks: &[PMark]) {
        if self.dom.tag(id) == "br" && self.s.nodes[self.nodes[self.open].ty].inline_content {
            let t = self.s.text("\n", vec![]);
            self.add_text_value(t, marks);
        }
    }

    /// `addTextNode` for a synthetic "\n" text node (white space is preserved: it is not collapsed because ... it is, as in PM)
    fn add_text_value(&mut self, node: PNode, marks: &[PMark]) {
        // PM creates a text node holding "\n" and runs it through addTextNode: collapsed to " " unless preserved
        let top = self.open;
        let opts = self.nodes[top].options;
        let ws_full = opts & OPT_PRESERVE_WS_FULL != 0;
        let preserve = ws_full || self.local_ws || opts & OPT_PRESERVE_WS != 0;
        let mut value = node.text.unwrap();
        if !preserve {
            value = collapse_ws(&value);
            if value.starts_with(is_ws) && self.open == self.nodes.len() - 1 {
                let before = self.nodes[top].content.last();
                // a created text node has no previous sibling
                if before.is_none() || before.is_some_and(|n| n.text.as_ref().is_some_and(|t| t.ends_with(is_ws))) {
                    value.remove(0);
                }
            }
        } else if !ws_full {
            value = value.replace("\r\n", " ").replace(['\r', '\n'], " ");
        } else {
            value = value.replace("\r\n", "\n").replace('\r', "\n");
        }
        if !value.is_empty() {
            let t = self.s.text(&value, vec![]);
            self.insert_node(t, marks, true);
        }
    }

    /// `readStyles`: the marks of the element's styles added to `marks`, or None when a rule says to ignore (none do).
    fn read_styles(&self, style: &Style, marks: &[PMark]) -> Option<Vec<PMark>> {
        let mut marks = marks.to_vec();
        if style.is_empty() {
            return Some(marks);
        }
        let s = self.s;
        for name in ["font-weight", "font-style", "text-decoration", "text-decoration-line", "vertical-align", "color", "background-color", "background", "font-family", "white-space"] {
            let Some(value) = style.get(name) else { continue };
            let mark = match name {
                "font-weight" => is_bold_value(&value).then(|| s.create_mark("strong", &[])),
                "font-style" => (value == "italic").then(|| s.create_mark("em", &[])),
                "text-decoration" => match value.as_str() {
                    "underline" => Some(s.create_mark("underline", &[])),
                    "line-through" => Some(s.create_mark("strike", &[])),
                    _ => None,
                },
                "text-decoration-line" => match value.as_str() {
                    "underline" => Some(s.create_mark("underline", &[])),
                    "line-through" => Some(s.create_mark("strike", &[])),
                    _ => None,
                },
                "vertical-align" => match value.as_str() {
                    "sub" => Some(s.create_mark("subsup", &[("type", "sub".into())])),
                    "super" => Some(s.create_mark("subsup", &[("type", "sup".into())])),
                    _ => None,
                },
                "color" => Some(s.create_mark("textColor", &[("color", value.clone().into())])),
                "background-color" => {
                    let mut color = value.clone();
                    if !color.is_empty() {
                        color = color.to_lowercase();
                        if ["#ff6666", "#f19837", "#ffd400", "#5fb236", "#a28ae5", "#e56eee", "#2ea8e5", "#aaaaaa"].contains(&color.as_str()) {
                            color.push_str("80");
                        }
                    }
                    Some(s.create_mark("backgroundColor", &[("color", color.into())]))
                }
                "background" => (value.split(' ').count() == 1).then(|| s.create_mark("backgroundColor", &[("color", value.clone().into())])),
                "font-family" => value.to_lowercase().contains("monospace").then(|| s.create_mark("code", &[])),
                "white-space" => (value == "pre").then(|| s.create_mark("code", &[])),
                _ => None,
            };
            if let Some(m) = mark {
                marks.push(m);
            }
        }
        Some(marks)
    }

    // ------------------------------------------------------------------------------ rules

    fn match_tag(&self, id: NodeId, style: &Style) -> Option<Rule> {
        let s = self.s;
        let d = &*self.dom;
        let tag = d.tag(id);
        let has_class = |c: &str| d.attr(id, "class").is_some_and(|v| v.split(is_ws).any(|x| x == c));
        let mk = |n: &str, a: &[(&str, Value)]| Some(Rule::Mark(s.create_mark(n, a)));
        let node = |n: &str, attrs: Option<Map<String, Value>>, ws: Ws| Some(Rule::Node { ty: s.node_id(n), attrs, ws, math: None });
        let opt_str = |name: &str| d.attr(id, name).map(|v| Value::String(v.to_string())).unwrap_or(Value::Null);
        match tag {
            "strong" | "dt" => mk("strong", &[]),
            "b" => {
                if style.get("font-weight").as_deref() == Some("normal") {
                    None
                } else {
                    mk("strong", &[])
                }
            }
            "i" | "em" | "cite" | "dfn" | "q" => mk("em", &[]),
            "u" => mk("underline", &[("color", style.get("text-decoration-color").unwrap_or_default().into())]),
            "s" | "strike" | "del" => mk("strike", &[]),
            "sub" => mk("subsup", &[("type", "sub".into())]),
            "sup" => mk("subsup", &[("type", "sup".into())]),
            "a" if d.attr(id, "href").is_some() => mk("link", &[("href", opt_str("href")), ("title", opt_str("title"))]),
            "code" | "tt" | "kbd" | "samp" | "var" => mk("code", &[]).map(|r| r),
            "p" => {
                let mut a = Map::new();
                a.insert("indent".into(), get_indent(d, id, style));
                a.insert("align".into(), get_align(style));
                a.insert("dir".into(), get_dir(d, id));
                node("paragraph", Some(a), Ws::Inherit)
            }
            "dd" => node("paragraph", None, Ws::Inherit),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let mut a = Map::new();
                a.insert("level".into(), (tag.as_bytes()[1] - b'0').into());
                a.insert("id".into(), opt_str("id"));
                a.insert("dir".into(), get_dir(d, id));
                a.insert("indent".into(), get_indent(d, id, style));
                a.insert("align".into(), get_align(style));
                node("heading", Some(a), Ws::Inherit)
            }
            "pre" if has_class("math") => Some(Rule::Node { ty: s.node_id("math_display"), attrs: None, ws: Ws::Inherit, math: Some("$$") }),
            "pre" => {
                let mut a = Map::new();
                a.insert("dir".into(), get_dir(d, id));
                a.insert("indent".into(), get_indent(d, id, style));
                node("codeBlock", Some(a), Ws::Full)
            }
            "blockquote" => node("blockquote", None, Ws::Inherit),
            "hr" => node("horizontalRule", None, Ws::Inherit),
            "ol" => {
                let mut a = Map::new();
                let order = match d.attr(id, "start") {
                    Some(v) => js::number_value(js::to_number(v)),
                    None => 1.into(),
                };
                a.insert("order".into(), order);
                a.insert("dir".into(), get_dir(d, id));
                node("orderedList", Some(a), Ws::Inherit)
            }
            "ul" => {
                let mut a = Map::new();
                a.insert("dir".into(), get_dir(d, id));
                node("bulletList", Some(a), Ws::Inherit)
            }
            "li" => node("listItem", None, Ws::Inherit),
            "table" => node("table", None, Ws::Inherit),
            "tr" => node("table_row", None, Ws::Inherit),
            "td" => node("table_cell", Some(cell_attrs(d, id, style)), Ws::Inherit),
            "th" => node("table_header", Some(cell_attrs(d, id, style)), Ws::Inherit),
            "br" => node("hardBreak", None, Ws::Inherit),
            "img" => {
                let mut annotation = js::decode_object(d.attr(id, "data-annotation"));
                if let Some(Value::Object(a)) = &mut annotation {
                    if let Some(uri) = a.get("uri").cloned().filter(js::truthy) {
                        a.insert("attachmentURI".into(), uri);
                        a.shift_remove("uri");
                    }
                }
                let mut a = Map::new();
                a.insert("nodeID".into(), js::random_string().into());
                a.insert("src".into(), opt_str("src"));
                a.insert("originalSrc".into(), opt_str("data-original-src"));
                a.insert("alt".into(), d.attr(id, "alt").filter(|v| !v.is_empty()).unwrap_or("").into());
                a.insert("title".into(), opt_str("title"));
                a.insert("width".into(), get_integer(d.attr(id, "width")));
                a.insert("height".into(), get_integer(d.attr(id, "height")));
                a.insert("attachmentKey".into(), opt_str("data-attachment-key"));
                a.insert("annotation".into(), annotation.unwrap_or(Value::Null));
                node("image", Some(a), Ws::Inherit)
            }
            "span" => {
                if has_class("citation") {
                    let mut a = Map::new();
                    a.insert("nodeID".into(), js::random_string().into());
                    let c = js::decode_object(d.attr(id, "data-citation")).filter(js::truthy).unwrap_or_else(|| serde_json::json!({ "citationItems": [], "properties": {} }));
                    a.insert("citation".into(), c);
                    return node("citation", Some(a), Ws::Inherit);
                }
                if has_class("highlight") {
                    if let Some(mut ann) = js::decode_object(d.attr(id, "data-annotation")).filter(js::truthy) {
                        if let Value::Object(o) = &mut ann {
                            o.shift_remove("text");
                            if let Some(uri) = o.get("uri").cloned().filter(js::truthy) {
                                o.insert("attachmentURI".into(), uri);
                                o.shift_remove("uri");
                            }
                        }
                        let mut a = Map::new();
                        a.insert("annotation".into(), ann);
                        return node("highlight", Some(a), Ws::Inherit);
                    }
                }
                if has_class("underline") {
                    if let Some(ann) = js::decode_object(d.attr(id, "data-annotation")).filter(js::truthy) {
                        let mut a = Map::new();
                        a.insert("annotation".into(), ann);
                        return node("underline_annotation", Some(a), Ws::Inherit);
                    }
                }
                if has_class("math") {
                    return Some(Rule::Node { ty: s.node_id("math_inline"), attrs: None, ws: Ws::Inherit, math: Some("$") });
                }
                None
            }
            _ => None,
        }
    }

    fn add_element_by_rule(&mut self, id: NodeId, rule: Rule, mut marks: Vec<PMark>) {
        let mut sync = false;
        let mut node_leaf = false;
        match &rule {
            Rule::Node { ty, attrs, ws, math: _ } => {
                let ty = *ty;
                if !self.s.nodes[ty].is_leaf {
                    if let Some(inner) = self.enter(ty, attrs.clone(), &marks, ws) {
                        sync = true;
                        marks = inner;
                    }
                } else {
                    node_leaf = true;
                    let n = self.s.create(ty, attrs.as_ref(), vec![], vec![]);
                    if !self.insert_node(n, &marks, self.dom.tag(id) == "br") {
                        self.leaf_fallback(id, &marks);
                    }
                }
            }
            Rule::Mark(m) => marks.push(m.clone()),
        }
        let start_in = self.nodes[self.open].uid;
        if node_leaf {
            // findInside
        } else if let Rule::Node { math: Some(delim), .. } = &rule {
            let text = self.dom.text_content(id);
            let text = js::trim(&text);
            let d = delim.len();
            let chars: Vec<char> = text.chars().collect();
            let inner: String = if chars.len() >= d && chars[..d].iter().collect::<String>() == *delim && chars[chars.len() - d..].iter().collect::<String>() == *delim {
                if chars.len() >= 2 * d { chars[d..chars.len() - d].iter().collect() } else { String::new() }
            } else {
                text.to_string()
            };
            if !inner.is_empty() {
                let t = self.s.text(&inner, vec![]);
                self.insert_node(t, &marks, false);
            }
        } else {
            let kids: Vec<NodeId> = self.dom.children(id).to_vec();
            for k in kids {
                self.add_dom(k, &marks);
            }
        }
        if sync && self.sync_uid(start_in) {
            self.open -= 1;
        }
    }

    /// Kludge in prosemirror-model: a list directly inside a list belongs to the item before it.
    fn normalize_list(&mut self, id: NodeId) {
        let kids: Vec<NodeId> = self.dom.children(id).to_vec();
        let mut prev_item: Option<NodeId> = None;
        let mut i = 0;
        let mut kids = kids;
        while i < kids.len() {
            let child = kids[i];
            let name = if self.dom.is_element(child) { Some(self.dom.tag(child).to_string()) } else { None };
            match name.as_deref() {
                Some("ol" | "ul") if prev_item.is_some() => {
                    let item = prev_item.unwrap();
                    self.dom.append_child(item, child);
                    kids.remove(i);
                    // `child = prevItem`: the loop continues after the item
                    continue;
                }
                Some("li") => prev_item = Some(child),
                Some(_) => prev_item = None,
                None => {}
            }
            i += 1;
        }
    }

    // ------------------------------------------------------------------------------ placement

    fn ctx_find_wrapping(&mut self, depth: usize, ty: TypeId) -> Option<Vec<TypeId>> {
        let s = self.s;
        let cx = &mut self.nodes[depth];
        if cx.match_.is_none() {
            let start = s.start(cx.ty);
            if let Some(fill) = s.fill_before(start, &[ty], false) {
                let mut m = start;
                for f in &fill {
                    m = s.match_type(m, f.ty)?;
                }
                cx.match_ = Some(m);
            } else if let Some(wrap) = s.find_wrapping(start, ty) {
                cx.match_ = Some(start);
                return Some(wrap);
            } else {
                return None;
            }
        }
        s.find_wrapping(cx.match_.unwrap(), ty)
    }

    fn find_place(&mut self, ty: TypeId, marks: &[PMark], cautious: bool) -> Option<Vec<PMark>> {
        let mut route: Option<Vec<TypeId>> = None;
        let mut sync: Option<u64> = None;
        let mut penalty = 0usize;
        let mut depth = self.open as isize;
        while depth >= 0 {
            let d = depth as usize;
            let found = self.ctx_find_wrapping(d, ty);
            if let Some(found) = found {
                if route.as_ref().is_none_or(|r| r.len() > found.len() + penalty) {
                    let empty = found.is_empty();
                    route = Some(found);
                    sync = Some(self.nodes[d].uid);
                    if empty {
                        break;
                    }
                }
            }
            if self.nodes[d].solid {
                if cautious {
                    break;
                }
                penalty += 2;
            }
            depth -= 1;
        }
        let route = route?;
        self.sync_uid(sync.unwrap());
        let mut marks = marks.to_vec();
        for t in route {
            marks = self.enter_inner(t, None, marks, false, &Ws::Inherit);
        }
        Some(marks)
    }

    fn insert_node(&mut self, node: PNode, marks: &[PMark], cautious: bool) -> bool {
        let s = self.s;
        let mut marks = marks.to_vec();
        if s.nodes[node.ty].is_inline && self.needs_block && false {
            // needsBlock only applies without a top type, which never happens here
        }
        if let Some(inner) = self.find_place(node.ty, &marks, cautious) {
            marks = inner;
            self.close_extra();
            let top = self.open;
            let ty = self.nodes[top].ty;
            if let Some(m) = self.nodes[top].match_ {
                self.nodes[top].match_ = s.match_type(m, node.ty);
            }
            let mut node_marks: Vec<PMark> = vec![];
            for m in marks.iter().chain(node.marks.iter()) {
                if s.nodes[ty].allows_mark(m.ty) {
                    node_marks = m.add_to_set(&node_marks);
                }
            }
            let mut node = node;
            node.marks = node_marks;
            self.nodes[top].content.push(node);
            return true;
        }
        false
    }

    fn enter(&mut self, ty: TypeId, attrs: Option<Map<String, Value>>, marks: &[PMark], ws: &Ws) -> Option<Vec<PMark>> {
        let inner = self.find_place(ty, marks, false);
        if inner.is_some() {
            return Some(self.enter_inner(ty, attrs, marks.to_vec(), true, ws));
        }
        None
    }

    fn enter_inner(&mut self, ty: TypeId, attrs: Option<Map<String, Value>>, marks: Vec<PMark>, solid: bool, ws: &Ws) -> Vec<PMark> {
        self.close_extra();
        let s = self.s;
        let top = self.open;
        if let Some(m) = self.nodes[top].match_ {
            self.nodes[top].match_ = s.match_type(m, ty);
        }
        let base = self.nodes[top].options;
        let options = match ws {
            Ws::On => OPT_PRESERVE_WS,
            Ws::Full => OPT_PRESERVE_WS | OPT_PRESERVE_WS_FULL,
            Ws::Inherit => base,
        };
        let top_ty = self.nodes[top].ty;
        let mut apply: Vec<PMark> = vec![];
        let mut rest = vec![];
        for m in marks {
            if s.nodes[top_ty].allows_mark(m.ty) {
                apply = m.add_to_set(&apply);
            } else {
                rest.push(m);
            }
        }
        let cx = self.new_ctx(ty, attrs, apply, solid, None, options);
        self.nodes.push(cx);
        self.open += 1;
        rest
    }

    fn close_extra(&mut self) {
        let mut i = self.nodes.len() - 1;
        if i > self.open {
            while i > self.open {
                let n = self.finish_ctx(i);
                self.nodes[i - 1].content.push(n);
                i -= 1;
            }
            self.nodes.truncate(self.open + 1);
        }
    }

    fn sync_uid(&mut self, uid: u64) -> bool {
        let mut i = self.open as isize;
        while i >= 0 {
            let idx = i as usize;
            if self.nodes[idx].uid == uid {
                self.open = idx;
                return true;
            } else if self.local_ws {
                self.nodes[idx].options |= OPT_PRESERVE_WS;
            }
            i -= 1;
        }
        false
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if is_ws(c) {
            if !in_ws {
                out.push(' ');
            }
            in_ws = true;
        } else {
            in_ws = false;
            out.push(c);
        }
    }
    out
}

/// `/^(bold(er)?|[5-9]\d{2,})$/`
fn is_bold_value(v: &str) -> bool {
    if v == "bold" || v == "bolder" {
        return true;
    }
    let b = v.as_bytes();
    b.len() >= 3 && (b'5'..=b'9').contains(&b[0]) && b[1..].iter().all(|c| c.is_ascii_digit())
}

fn get_indent(d: &Dom, id: NodeId, style: &Style) -> Value {
    let value = style.get("padding-left").or_else(|| style.get("padding-right")).unwrap_or_default();
    if let Some(num) = js::parse_int(&value) {
        if format!("{num}px") == value && num > 0 && num % 40 == 0 {
            return (num / 40).into();
        }
    }
    if let Some(v) = d.attr(id, "data-indent").filter(|v| !v.is_empty()) {
        if let Some(n) = js::parse_int(v) {
            if n >= 1 {
                return n.into();
            }
        }
    }
    Value::Null
}

fn get_align(style: &Style) -> Value {
    match style.get("text-align").map(|v| v.to_lowercase()) {
        Some(v) if ["left", "right", "center", "justify"].contains(&v.as_str()) => v.into(),
        _ => Value::Null,
    }
}

fn get_dir(d: &Dom, id: NodeId) -> Value {
    match d.attr(id, "dir").map(|v| v.to_ascii_lowercase()) {
        Some(v) if v == "ltr" || v == "rtl" => v.into(),
        _ => Value::Null,
    }
}

fn get_integer(v: Option<&str>) -> Value {
    match v.filter(|v| !v.is_empty()).and_then(js::parse_int) {
        Some(n) => n.into(),
        None => Value::Null,
    }
}

fn cell_attrs(d: &Dom, id: NodeId, style: &Style) -> Map<String, Value> {
    let width_attr = d.attr(id, "data-colwidth").filter(|v| !v.is_empty());
    let colspan = js::to_number(d.attr(id, "colspan").filter(|v| !v.is_empty()).unwrap_or("1"));
    let rowspan = js::to_number(d.attr(id, "rowspan").filter(|v| !v.is_empty()).unwrap_or("1"));
    let widths: Option<Vec<f64>> = width_attr.and_then(|w| {
        let ok = w.split(',').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        ok.then(|| w.split(',').map(|p| p.parse::<f64>().unwrap_or(0.0)).collect())
    });
    let mut a = Map::new();
    a.insert("colspan".into(), js::number_value(colspan));
    a.insert("rowspan".into(), js::number_value(rowspan));
    a.insert(
        "colwidth".into(),
        match widths {
            Some(w) if Some(w.len() as f64) == colspan => Value::Array(w.into_iter().map(|n| js::number_value(Some(n))).collect()),
            _ => Value::Null,
        },
    );
    if let Some(bg) = style.get("background-color").filter(|v| !v.is_empty()) {
        a.insert("background".into(), bg.into());
    }
    a
}
