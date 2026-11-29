#![allow(dead_code)]
//! The part of prosemirror-model this reader needs: Zotero's note schema (node and mark types, content expressions compiled to
//! the same automata prosemirror-model builds), nodes and marks, and the content-matching algorithms (`matchType`, `fillBefore`,
//! `findWrapping`). A port, so that edge order (which decides what filler and wrapping nodes are chosen) is the same.

use serde_json::{Map, Value};
use std::sync::OnceLock;

pub type TypeId = usize;
pub type MarkId = usize;
type StateId = usize;

pub struct NodeType {
    pub name: &'static str,
    groups: Vec<&'static str>,
    pub attrs: Vec<(&'static str, Value)>,
    expr: &'static str,
    start: StateId,
    /// None: every mark (inline content), Some: the listed ones
    mark_set: Option<Vec<MarkId>>,
    pub is_text: bool,
    pub is_inline: bool,
    pub inline_content: bool,
    pub is_leaf: bool,
    pub is_atom: bool,
}

impl NodeType {
    pub fn is_block(&self) -> bool {
        !self.is_inline
    }
    pub fn is_textblock(&self) -> bool {
        self.is_block() && self.inline_content
    }
    pub fn allows_mark(&self, m: MarkId) -> bool {
        match &self.mark_set {
            None => true,
            Some(s) => s.contains(&m),
        }
    }
}

pub struct MarkType {
    pub name: &'static str,
    pub attrs: Vec<(&'static str, Option<Value>)>,
    excludes: Vec<MarkId>,
}

struct State {
    next: Vec<(TypeId, StateId)>,
    valid_end: bool,
}

pub struct Schema {
    pub nodes: Vec<NodeType>,
    pub marks: Vec<MarkType>,
    states: Vec<State>,
}

pub const DOC: TypeId = 0;

struct NodeSpec {
    name: &'static str,
    group: &'static str,
    content: &'static str,
    attrs: &'static [(&'static str, &'static str)],
    marks: Option<&'static str>,
    inline: bool,
    atom: bool,
}

const fn n(name: &'static str, group: &'static str, content: &'static str, attrs: &'static [(&'static str, &'static str)]) -> NodeSpec {
    NodeSpec { name, group, content, attrs, marks: None, inline: false, atom: false }
}

const CELL_ATTRS: &[(&str, &str)] = &[("colspan", "1"), ("rowspan", "1"), ("colwidth", "null"), ("background", "null")];

fn node_specs() -> Vec<NodeSpec> {
    let mut v = vec![
        n("doc", "", "block+", &[]),
        n("paragraph", "block", "(text | hardBreak | image | citation | highlight | underline_annotation | math_inline)*", &[("indent", "null"), ("align", "null"), ("dir", "null")]),
        n("heading", "block", "(text | hardBreak | citation | highlight | underline_annotation)*", &[("level", "1"), ("indent", "null"), ("align", "null"), ("dir", "null"), ("id", "null")]),
        NodeSpec { atom: true, ..n("math_display", "block math", "text*", &[]) },
        NodeSpec { marks: Some("strong em underline strike subsup textColor backgroundColor link"), ..n("codeBlock", "block", "text*", &[("dir", "null"), ("indent", "null")]) },
        n("blockquote", "block", "block+", &[]),
        n("horizontalRule", "block", "", &[]),
        n("orderedList", "block", "listItem+", &[("order", "1"), ("dir", "null")]),
        n("bulletList", "block", "listItem+", &[("dir", "null")]),
        n("listItem", "", "block+", &[]),
        n("table", "block", "table_row+", &[]),
        n("table_row", "", "(table_cell | table_header)*", &[]),
        n("table_cell", "", "block+", CELL_ATTRS),
        n("table_header", "", "block+", CELL_ATTRS),
    ];
    let inline = |name, content, attrs: &'static [(&'static str, &'static str)], group, marks, atom| NodeSpec { inline: true, atom, marks, ..n(name, group, content, attrs) };
    v.push(NodeSpec { inline: true, ..n("text", "inline", "", &[]) });
    v.push(inline("hardBreak", "", &[], "inline", None, false));
    v.push(inline(
        "image",
        "",
        &[("nodeID", "null"), ("src", "null"), ("originalSrc", "null"), ("tempSrc", "null"), ("alt", "\"\""), ("title", "null"), ("width", "null"), ("height", "null"), ("attachmentKey", "null"), ("annotation", "null")],
        "inline",
        None,
        false,
    ));
    v.push(inline("citation", "", &[("nodeID", "null"), ("version", "0"), ("citation", "null")], "inline", None, true));
    v.push(inline("highlight", "(text | hardBreak)*", &[("annotation", "null")], "inline", None, false));
    v.push(inline("underline_annotation", "(text | hardBreak)*", &[("annotation", "null")], "inline", None, false));
    v.push(inline("math_inline", "text*", &[], "inline math", Some(""), true));
    v
}

const MARKS: &[&str] = &["strong", "em", "underline", "strike", "subsup", "textColor", "backgroundColor", "link", "code"];

pub fn schema() -> &'static Schema {
    static S: OnceLock<Schema> = OnceLock::new();
    S.get_or_init(Schema::build)
}

// ---- content expressions

#[derive(Clone)]
enum Expr {
    Choice(Vec<Expr>),
    Seq(Vec<Expr>),
    Plus(Box<Expr>),
    Star(Box<Expr>),
    Opt(Box<Expr>),
    Name(TypeId),
}

struct Tokens<'a> {
    toks: Vec<&'a str>,
    pos: usize,
}

impl<'a> Tokens<'a> {
    fn new(s: &'a str) -> Self {
        let mut toks = vec![];
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_whitespace() {
                i += 1;
            } else if c.is_ascii_alphanumeric() || c == b'_' {
                let st = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                toks.push(&s[st..i]);
            } else {
                toks.push(&s[i..i + 1]);
                i += 1;
            }
        }
        Tokens { toks, pos: 0 }
    }
    fn next(&self) -> Option<&'a str> {
        self.toks.get(self.pos).copied()
    }
    fn eat(&mut self, t: &str) -> bool {
        if self.next() == Some(t) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
}

struct Names<'a> {
    names: &'a [&'static str],
    groups: &'a [Vec<&'static str>],
}

fn parse_expr(t: &mut Tokens, ns: &Names) -> Expr {
    let mut exprs = vec![parse_seq(t, ns)];
    while t.eat("|") {
        exprs.push(parse_seq(t, ns));
    }
    if exprs.len() == 1 { exprs.pop().unwrap() } else { Expr::Choice(exprs) }
}

fn parse_seq(t: &mut Tokens, ns: &Names) -> Expr {
    let mut exprs = vec![parse_sub(t, ns)];
    while t.next().is_some_and(|x| x != ")" && x != "|") {
        exprs.push(parse_sub(t, ns));
    }
    if exprs.len() == 1 { exprs.pop().unwrap() } else { Expr::Seq(exprs) }
}

fn parse_sub(t: &mut Tokens, ns: &Names) -> Expr {
    let mut e = parse_atom(t, ns);
    loop {
        if t.eat("+") {
            e = Expr::Plus(Box::new(e));
        } else if t.eat("*") {
            e = Expr::Star(Box::new(e));
        } else if t.eat("?") {
            e = Expr::Opt(Box::new(e));
        } else {
            return e;
        }
    }
}

fn parse_atom(t: &mut Tokens, ns: &Names) -> Expr {
    if t.eat("(") {
        let e = parse_expr(t, ns);
        assert!(t.eat(")"), "missing closing paren");
        return e;
    }
    let name = t.next().expect("content expression");
    t.pos += 1;
    if let Some(i) = ns.names.iter().position(|n| *n == name) {
        return Expr::Name(i);
    }
    let exprs: Vec<Expr> = ns.names.iter().enumerate().filter(|(i, _)| ns.groups[*i].contains(&name)).map(|(i, _)| Expr::Name(i)).collect();
    assert!(!exprs.is_empty(), "no node type or group {name}");
    if exprs.len() == 1 { exprs.into_iter().next().unwrap() } else { Expr::Choice(exprs) }
}

#[derive(Clone)]
struct Edge {
    term: Option<TypeId>,
    to: Option<usize>,
}

struct Nfa {
    nodes: Vec<Vec<Edge>>,
}

impl Nfa {
    fn node(&mut self) -> usize {
        self.nodes.push(vec![]);
        self.nodes.len() - 1
    }
    /// Adds an edge and returns a handle (from, index).
    fn edge(&mut self, from: usize, to: Option<usize>, term: Option<TypeId>) -> (usize, usize) {
        self.nodes[from].push(Edge { term, to });
        (from, self.nodes[from].len() - 1)
    }
    fn connect(&mut self, edges: &[(usize, usize)], to: usize) {
        for &(f, i) in edges {
            self.nodes[f][i].to = Some(to);
        }
    }
    fn compile(&mut self, e: &Expr, from: usize) -> Vec<(usize, usize)> {
        match e {
            Expr::Choice(es) => es.iter().flat_map(|x| self.compile(x, from)).collect(),
            Expr::Seq(es) => {
                let mut from = from;
                for (i, x) in es.iter().enumerate() {
                    let next = self.compile(x, from);
                    if i == es.len() - 1 {
                        return next;
                    }
                    from = self.node();
                    self.connect(&next, from);
                }
                unreachable!()
            }
            Expr::Star(x) => {
                let l = self.node();
                self.edge(from, Some(l), None);
                let c = self.compile(x, l);
                self.connect(&c, l);
                vec![self.edge(l, None, None)]
            }
            Expr::Plus(x) => {
                let l = self.node();
                let c = self.compile(x, from);
                self.connect(&c, l);
                let c2 = self.compile(x, l);
                self.connect(&c2, l);
                vec![self.edge(l, None, None)]
            }
            Expr::Opt(x) => {
                let mut v = vec![self.edge(from, None, None)];
                v.extend(self.compile(x, from));
                v
            }
            Expr::Name(t) => vec![self.edge(from, None, Some(*t))],
        }
    }
}

fn null_from(nfa: &Nfa, node: usize) -> Vec<usize> {
    fn scan(nfa: &Nfa, node: usize, out: &mut Vec<usize>) {
        let edges = &nfa.nodes[node];
        if edges.len() == 1 && edges[0].term.is_none() {
            return scan(nfa, edges[0].to.unwrap(), out);
        }
        out.push(node);
        for e in edges {
            if e.term.is_none() && !out.contains(&e.to.unwrap()) {
                scan(nfa, e.to.unwrap(), out);
            }
        }
    }
    let mut out = vec![];
    scan(nfa, node, &mut out);
    out.sort_by(|a, b| b.cmp(a));
    out
}

fn dfa(nfa: &Nfa, states: &mut Vec<State>) -> StateId {
    use std::collections::HashMap;
    fn explore(nfa: &Nfa, set: Vec<usize>, states: &mut Vec<State>, labeled: &mut HashMap<Vec<usize>, StateId>) -> StateId {
        let mut out: Vec<(TypeId, Vec<usize>)> = vec![];
        for &node in &set {
            for e in &nfa.nodes[node] {
                let Some(term) = e.term else { continue };
                let idx = out.iter().position(|(t, _)| *t == term);
                let mut idx = idx;
                for nn in null_from(nfa, e.to.unwrap()) {
                    let i = *idx.get_or_insert_with(|| {
                        out.push((term, vec![]));
                        out.len() - 1
                    });
                    if !out[i].1.contains(&nn) {
                        out[i].1.push(nn);
                    }
                }
            }
        }
        let id = states.len();
        states.push(State { next: vec![], valid_end: set.contains(&(nfa.nodes.len() - 1)) });
        labeled.insert(set, id);
        for (term, mut s) in out {
            s.sort_by(|a, b| b.cmp(a));
            let next = match labeled.get(&s) {
                Some(&i) => i,
                None => explore(nfa, s, states, labeled),
            };
            states[id].next.push((term, next));
        }
        id
    }
    let mut labeled = HashMap::new();
    explore(nfa, null_from(nfa, 0), states, &mut labeled)
}

// ---- nodes and marks

#[derive(Clone, Debug, PartialEq)]
pub struct PMark {
    pub ty: MarkId,
    pub attrs: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PNode {
    pub ty: TypeId,
    pub attrs: Map<String, Value>,
    pub content: Vec<PNode>,
    pub marks: Vec<PMark>,
    pub text: Option<String>,
}

impl PMark {
    /// `Mark.addToSet`
    pub fn add_to_set(&self, set: &[PMark]) -> Vec<PMark> {
        let s = schema();
        let mut copy: Option<Vec<PMark>> = None;
        let mut placed = false;
        for (i, other) in set.iter().enumerate() {
            if self == other {
                return set.to_vec();
            }
            if s.marks[self.ty].excludes.contains(&other.ty) {
                if copy.is_none() {
                    copy = Some(set[..i].to_vec());
                }
            } else if s.marks[other.ty].excludes.contains(&self.ty) {
                return set.to_vec();
            } else {
                if !placed && other.ty > self.ty {
                    let c = copy.get_or_insert_with(|| set[..i].to_vec());
                    c.push(self.clone());
                    placed = true;
                }
                if let Some(c) = copy.as_mut() {
                    c.push(other.clone());
                }
            }
        }
        let mut copy = copy.unwrap_or_else(|| set.to_vec());
        if !placed {
            copy.push(self.clone());
        }
        copy
    }
}

impl PNode {
    pub fn is_text(&self) -> bool {
        self.text.is_some()
    }
    pub fn size_of_text(&self) -> usize {
        self.text.as_ref().map_or(0, |t| t.encode_utf16().count())
    }
    pub fn same_markup(&self, o: &PNode) -> bool {
        self.ty == o.ty && self.attrs == o.attrs && self.marks == o.marks
    }
}

/// `Fragment.fromArray`: adjacent text nodes with the same marks are joined.
pub fn join_text(nodes: Vec<PNode>) -> Vec<PNode> {
    let mut out: Vec<PNode> = Vec::with_capacity(nodes.len());
    for node in nodes {
        match out.last_mut() {
            Some(prev) if node.is_text() && prev.is_text() && prev.same_markup(&node) => {
                prev.text.as_mut().unwrap().push_str(node.text.as_ref().unwrap());
            }
            _ => out.push(node),
        }
    }
    out
}

impl Schema {
    fn build() -> Schema {
        let specs = node_specs();
        let names: Vec<&'static str> = specs.iter().map(|s| s.name).collect();
        let groups: Vec<Vec<&'static str>> = specs.iter().map(|s| s.group.split(' ').filter(|g| !g.is_empty()).collect()).collect();
        let mut states = vec![State { next: vec![], valid_end: true }];
        let marks: Vec<MarkType> = MARKS
            .iter()
            .enumerate()
            .map(|(i, name)| MarkType {
                name,
                attrs: match *name {
                    "underline" => vec![("color", Some(Value::String(String::new())))],
                    "subsup" => vec![("type", Some(Value::String("sub".into())))],
                    "textColor" | "backgroundColor" => vec![("color", None)],
                    "link" => vec![("href", None), ("title", Some(Value::Null))],
                    _ => vec![],
                },
                excludes: if *name == "code" { (0..MARKS.len()).collect() } else { vec![i] },
            })
            .collect();
        let mark_id = |n: &str| MARKS.iter().position(|m| *m == n).unwrap();
        let mut nodes = vec![];
        let mut starts = vec![];
        for sp in &specs {
            let start = if sp.content.is_empty() {
                0
            } else {
                let mut t = Tokens::new(sp.content);
                let expr = parse_expr(&mut t, &Names { names: &names, groups: &groups });
                let mut nfa = Nfa { nodes: vec![vec![]] };
                let c = nfa.compile(&expr, 0);
                let end = nfa.node();
                nfa.connect(&c, end);
                dfa(&nfa, &mut states)
            };
            starts.push(start);
        }
        for (i, sp) in specs.iter().enumerate() {
            let inline_content = states[starts[i]].next.first().is_some_and(|(t, _)| specs[*t].inline || specs[*t].name == "text");
            let is_text = sp.name == "text";
            let is_inline = sp.inline || is_text;
            nodes.push(NodeType {
                name: sp.name,
                groups: groups[i].clone(),
                attrs: sp.attrs.iter().map(|(k, d)| (*k, serde_json::from_str(d).unwrap())).collect(),
                expr: sp.content,
                start: starts[i],
                mark_set: match sp.marks {
                    Some("") => Some(vec![]),
                    Some(s) => Some(s.split(' ').map(mark_id).collect()),
                    None => (!inline_content).then(Vec::new),
                },
                is_text,
                is_inline,
                inline_content,
                is_leaf: starts[i] == 0,
                is_atom: starts[i] == 0 || sp.atom,
            });
        }
        let _ = nodes.iter().map(|n| n.expr).count();
        Schema { nodes, marks, states }
    }

    pub fn node_id(&self, name: &str) -> TypeId {
        self.nodes.iter().position(|n| n.name == name).unwrap_or_else(|| panic!("no node type {name}"))
    }

    pub fn mark_id(&self, name: &str) -> MarkId {
        self.marks.iter().position(|n| n.name == name).unwrap_or_else(|| panic!("no mark type {name}"))
    }

    pub fn in_group(&self, t: TypeId, group: &str) -> bool {
        self.nodes[t].groups.contains(&group)
    }

    pub fn start(&self, t: TypeId) -> usize {
        self.nodes[t].start
    }

    pub fn match_type(&self, state: usize, t: TypeId) -> Option<usize> {
        self.states[state].next.iter().find(|(ty, _)| *ty == t).map(|(_, n)| *n)
    }

    pub fn valid_end(&self, state: usize) -> bool {
        self.states[state].valid_end
    }

    fn match_types(&self, state: usize, tys: &[TypeId]) -> Option<usize> {
        let mut cur = state;
        for t in tys {
            cur = self.match_type(cur, *t)?;
        }
        Some(cur)
    }

    /// `ContentMatch.fillBefore`: nodes to insert before `after` (given as its node types) so it fits.
    pub fn fill_before(&self, state: usize, after: &[TypeId], to_end: bool) -> Option<Vec<PNode>> {
        let mut seen = vec![state];
        fn search(s: &Schema, m: usize, types: &mut Vec<TypeId>, after: &[TypeId], to_end: bool, seen: &mut Vec<usize>) -> Option<Vec<PNode>> {
            if let Some(f) = s.match_types(m, after) {
                if !to_end || s.states[f].valid_end {
                    return types.iter().map(|t| s.create_and_fill(*t)).collect();
                }
            }
            for &(ty, next) in &s.states[m].next {
                if !s.nodes[ty].is_text && !seen.contains(&next) {
                    seen.push(next);
                    types.push(ty);
                    if let Some(f) = search(s, next, types, after, to_end, seen) {
                        return Some(f);
                    }
                    types.pop();
                }
            }
            None
        }
        search(self, state, &mut vec![], after, to_end, &mut seen)
    }

    /// `ContentMatch.findWrapping`
    pub fn find_wrapping(&self, state: usize, target: TypeId) -> Option<Vec<TypeId>> {
        struct Active {
            m: usize,
            ty: Option<TypeId>,
            via: Option<usize>,
        }
        let mut seen: Vec<TypeId> = vec![];
        let mut active = vec![Active { m: state, ty: None, via: None }];
        let mut i = 0;
        while i < active.len() {
            let (m, ty) = (active[i].m, active[i].ty);
            if self.match_type(m, target).is_some() {
                let mut res = vec![];
                let mut cur = i;
                while let Some(t) = active[cur].ty {
                    res.push(t);
                    cur = active[cur].via.unwrap();
                }
                res.reverse();
                return Some(res);
            }
            for &(t, next) in &self.states[m].next {
                if !self.nodes[t].is_leaf && !seen.contains(&t) && (ty.is_none() || self.states[next].valid_end) {
                    active.push(Active { m: self.nodes[t].start, ty: Some(t), via: Some(i) });
                    seen.push(t);
                }
            }
            i += 1;
        }
        None
    }

    pub fn default_type(&self, state: usize) -> Option<TypeId> {
        self.states[state].next.iter().map(|(t, _)| *t).find(|t| !self.nodes[*t].is_text)
    }

    pub fn edges(&self, state: usize) -> &[(TypeId, usize)] {
        &self.states[state].next
    }

    pub fn default_attrs(&self, t: TypeId) -> Map<String, Value> {
        self.nodes[t].attrs.iter().map(|(k, d)| (k.to_string(), d.clone())).collect()
    }

    /// `NodeType.create` with attrs filled from `given` (extra keys dropped, missing ones defaulted).
    pub fn create(&self, t: TypeId, given: Option<&Map<String, Value>>, content: Vec<PNode>, marks: Vec<PMark>) -> PNode {
        let attrs = self.nodes[t]
            .attrs
            .iter()
            .map(|(k, d)| (k.to_string(), given.and_then(|g| g.get(*k)).cloned().unwrap_or_else(|| d.clone())))
            .collect();
        PNode { ty: t, attrs, content, marks, text: None }
    }

    pub fn text(&self, s: &str, marks: Vec<PMark>) -> PNode {
        PNode { ty: self.node_id("text"), attrs: Map::new(), content: vec![], marks, text: Some(s.to_string()) }
    }

    pub fn create_and_fill(&self, t: TypeId) -> Option<PNode> {
        let content = if self.nodes[t].is_leaf { vec![] } else { self.fill_before(self.nodes[t].start, &[], true)? };
        Some(self.create(t, None, content, vec![]))
    }

    pub fn create_mark(&self, name: &str, given: &[(&str, Value)]) -> PMark {
        let id = self.mark_id(name);
        let attrs = self.marks[id]
            .attrs
            .iter()
            .map(|(k, d)| (k.to_string(), given.iter().find(|(g, _)| g == k).map(|(_, v)| v.clone()).or_else(|| d.clone()).unwrap_or(Value::Null)))
            .collect();
        PMark { ty: id, attrs }
    }

    /// `markMayApply`
    pub fn mark_may_apply(&self, mark: MarkId, node: TypeId) -> bool {
        for (pi, parent) in self.nodes.iter().enumerate() {
            if !parent.allows_mark(mark) {
                continue;
            }
            let mut seen = vec![];
            if self.scan(parent.start, node, &mut seen) {
                let _ = pi;
                return true;
            }
        }
        false
    }

    fn scan(&self, m: usize, target: TypeId, seen: &mut Vec<usize>) -> bool {
        seen.push(m);
        for &(t, next) in &self.states[m].next {
            if t == target {
                return true;
            }
            if !seen.contains(&next) && self.scan(next, target, seen) {
                return true;
            }
        }
        false
    }

    // ---- JSON

    pub fn node_to_json(&self, n: &PNode) -> Value {
        let mut o = Map::new();
        o.insert("type".into(), self.nodes[n.ty].name.into());
        if !n.attrs.is_empty() {
            o.insert("attrs".into(), Value::Object(n.attrs.clone()));
        }
        if !n.content.is_empty() {
            o.insert("content".into(), Value::Array(n.content.iter().map(|c| self.node_to_json(c)).collect()));
        }
        if !n.marks.is_empty() {
            o.insert(
                "marks".into(),
                Value::Array(
                    n.marks
                        .iter()
                        .map(|m| {
                            let mut mo = Map::new();
                            mo.insert("type".into(), self.marks[m.ty].name.into());
                            if !m.attrs.is_empty() {
                                mo.insert("attrs".into(), Value::Object(m.attrs.clone()));
                            }
                            Value::Object(mo)
                        })
                        .collect(),
                ),
            );
        }
        if let Some(t) = &n.text {
            o.insert("text".into(), t.clone().into());
        }
        Value::Object(o)
    }

    /// `Node.fromJSON` (no content check). None for a node or mark the schema does not have.
    pub fn node_from_json(&self, v: &Value) -> Option<PNode> {
        let ty_name = v.get("type")?.as_str()?;
        let marks = match v.get("marks").and_then(|m| m.as_array()) {
            Some(ms) => ms
                .iter()
                .map(|m| {
                    let id = MARKS.iter().position(|x| Some(*x) == m.get("type").and_then(|t| t.as_str()))?;
                    let given = m.get("attrs").and_then(|a| a.as_object());
                    let attrs = self.marks[id]
                        .attrs
                        .iter()
                        .map(|(k, d)| (k.to_string(), given.and_then(|g| g.get(*k)).cloned().or_else(|| d.clone()).unwrap_or(Value::Null)))
                        .collect();
                    Some(PMark { ty: id, attrs })
                })
                .collect::<Option<Vec<_>>>()?,
            None => vec![],
        };
        if ty_name == "text" {
            let t = v.get("text")?.as_str()?;
            return Some(self.text(t, marks));
        }
        let id = self.nodes.iter().position(|n| n.name == ty_name)?;
        let content = match v.get("content").and_then(|c| c.as_array()) {
            Some(cs) => cs.iter().map(|c| self.node_from_json(c)).collect::<Option<Vec<_>>>()?,
            None => vec![],
        };
        Some(self.create(id, v.get("attrs").and_then(|a| a.as_object()), content, marks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automata_match_prosemirror() {
        let s = schema();
        let li = s.node_id("listItem");
        let p = s.node_id("paragraph");
        // an empty list item is filled with an empty paragraph
        let n = s.create_and_fill(li).unwrap();
        assert_eq!(n.content.len(), 1);
        assert_eq!(n.content[0].ty, p);
        // a list needs a list item and a paragraph inside it to hold text
        let doc = s.start(DOC);
        assert_eq!(s.find_wrapping(doc, s.node_id("listItem")).map(|w| w.len()), Some(1));
        assert!(s.nodes[p].is_textblock());
        assert!(!s.nodes[s.node_id("doc")].inline_content);
    }
}
