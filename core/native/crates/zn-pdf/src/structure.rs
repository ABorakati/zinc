//! Tagged-PDF structure tree (`/StructTreeRoot` -> `/ParentTree` -> `/StructParents`)
//! and marked-content (`/Artifact`, `/MCID`) helpers.
//!
//! All traversals are bounded to protect against cyclic or pathologically deep PDF trees.

use std::collections::{HashMap, HashSet};

use hayro_syntax::Pdf;
use hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, ObjRef, Object, ObjectIdentifier, String as PdfString,
};
use hayro_syntax::xref::XRef;

/// Hard cap on parent-tree elements inspected for a single page.
const MAX_ELEMENTS: usize = 100_000;
/// Hard cap on tree recursion depth.
const MAX_DEPTH: usize = 32;
/// Hard cap on `/RoleMap` indirection hops.
const MAX_ROLE_HOPS: usize = 8;

/// A heading extracted from a tagged PDF's structure tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructHeading {
    /// Heading level: `0` for `/Title`, `1..=6` for `/H` and `/H1..=/H6`.
    pub level: u8,
    /// 0-based page index, if known.
    pub page: Option<usize>,
    /// Marked-content IDs belonging to this heading on `page`.
    pub mcids: Vec<i32>,
    /// Explicit heading text from `/ActualText`, `/Alt`, or `/T`, if present.
    pub text: Option<String>,
}

/// Active marked-content frame tracked during `Device` interpretation.
#[derive(Debug, Clone, Copy)]
struct MarkedFrame {
    mcid: Option<i32>,
    is_artifact: bool,
}

/// Tracks nested `BMC`/`BDC`/`EMC` marked-content sequences on a page.
#[derive(Debug, Default)]
pub(crate) struct MarkedContentState {
    stack: Vec<MarkedFrame>,
}

impl MarkedContentState {
    pub(crate) fn begin(&mut self, tag: &[u8], properties: Option<&Dict<'_>>) {
        let is_artifact = tag == b"Artifact";
        let mcid = properties.and_then(|p| p.get::<i32>(b"MCID"));
        self.stack.push(MarkedFrame { mcid, is_artifact });
    }

    pub(crate) fn end(&mut self) {
        self.stack.pop();
    }

    /// True if the current drawing operation sits inside an `/Artifact` sequence.
    pub(crate) fn in_artifact(&self) -> bool {
        self.stack.iter().any(|f| f.is_artifact)
    }

    /// Innermost active `MCID`, if any.
    pub(crate) fn current_mcid(&self) -> Option<i32> {
        self.stack.iter().rev().find_map(|f| f.mcid)
    }
}

/// Lookup table mapping a page's heading MCIDs to heading metadata.
#[derive(Debug, Default)]
pub(crate) struct PageStructure {
    pub(crate) headings: Vec<StructHeading>,
    heading_mcids: HashMap<i32, usize>,
}

impl PageStructure {
    pub(crate) fn heading_index_for_mcid(&self, mcid: i32) -> Option<usize> {
        self.heading_mcids.get(&mcid).copied()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.headings.is_empty()
    }
}

/// Lazily resolve headings for a single 0-based page using `/StructParents` + `/ParentTree`.
///
/// Only traverses the number-tree branches whose `/Limits` cover the page's `/StructParents`
/// key, avoiding full-document structure tree walks on large PDFs.
pub fn page_headings(pdf: &Pdf, page_index: usize) -> Vec<StructHeading> {
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(tree) = root.get::<Dict<'_>>(b"StructTreeRoot") else {
        return Vec::new();
    };
    let Some(page) = pdf.pages().get(page_index) else {
        return Vec::new();
    };
    let roles = tree.get::<Dict<'_>>(b"RoleMap");
    let tree_ref = root.get_ref(b"StructTreeRoot");

    // Preferred lazy path: page `/StructParents` -> `/ParentTree` number tree lookup.
    if let Some(key) = page.raw().get::<i64>(b"StructParents") {
        if let Some(parent_tree) = tree.get::<Dict<'_>>(b"ParentTree") {
            if let Some(elems) = number_tree_array(xref, &parent_tree, key, 0) {
                let mut out: Vec<(ObjectIdentifier, StructHeading)> = Vec::new();
                let mut memo: HashMap<ObjectIdentifier, Above> = HashMap::new();
                for (mcid, elem) in elems.iter::<Object<'_>>().enumerate().take(MAX_ELEMENTS) {
                    let Object::Dict(d) = elem else {
                        continue;
                    };
                    let Some(Some((id, level))) =
                        heading_above(xref, &d, tree_ref, roles.as_ref(), &mut memo, 0)
                    else {
                        continue;
                    };
                    if let Some((_, existing)) = out.iter_mut().find(|(oid, _)| *oid == id) {
                        existing.mcids.push(mcid as i32);
                    } else {
                        let text = xref.get::<Dict<'_>>(id).and_then(|h| heading_text(&h));
                        out.push((
                            id,
                            StructHeading {
                                level,
                                page: Some(page_index),
                                mcids: vec![mcid as i32],
                                text,
                            },
                        ));
                    }
                }
                if !out.is_empty() {
                    return out.into_iter().map(|(_, h)| h).collect();
                }
            }
        }
    }

    // Fallback when `/ParentTree` or `/StructParents` is absent: bounded `/K` walk
    // restricted to elements matching this page's object ID.
    let Some(page_id) = page.raw().obj_id() else {
        return Vec::new();
    };
    let target_page = ObjRef::from(page_id);
    let mut ctx = WalkCtx {
        target_page,
        page_index,
        roles: roles.as_ref(),
        out: Vec::new(),
        seen: 0,
        visited: HashSet::new(),
    };
    walk_kids(&mut ctx, &tree, None, None, 0);
    ctx.out
}

pub(crate) fn page_structure(pdf: &Pdf, page_index: usize) -> PageStructure {
    let headings = page_headings(pdf, page_index);
    let mut heading_mcids = HashMap::new();
    for (idx, h) in headings.iter().enumerate() {
        for &mcid in &h.mcids {
            heading_mcids.entry(mcid).or_insert(idx);
        }
    }
    PageStructure {
        headings,
        heading_mcids,
    }
}

/// Outer `Option`: `None` if `/P` chain does not reach `/StructTreeRoot` or depth exceeded.
/// Inner `Option`: outermost heading `(object_id, level)` above (or including) this element.
type Above = Option<Option<(ObjectIdentifier, u8)>>;

fn heading_above(
    xref: &XRef,
    d: &Dict<'_>,
    tree_ref: Option<ObjRef>,
    roles: Option<&Dict<'_>>,
    memo: &mut HashMap<ObjectIdentifier, Above>,
    depth: usize,
) -> Above {
    let id = d.obj_id();
    if let Some(cached) = id.and_then(|oid| memo.get(&oid)) {
        return *cached;
    }

    let p_ref = d.get_ref(b"P");
    let is_root_ref = p_ref.is_some_and(|r| Some(r) == tree_ref);
    let parent_dict = if is_root_ref {
        None
    } else if let Some(r) = p_ref {
        xref.get::<Dict<'_>>(r.into())
    } else {
        d.get::<Dict<'_>>(b"P")
    };
    let parent_is_root = is_root_ref
        || parent_dict
            .as_ref()
            .and_then(|p| p.get::<Name<'_>>(b"Type"))
            .is_some_and(|t| t.as_ref() == b"StructTreeRoot");

    let above = if parent_is_root {
        Some(None)
    } else if let Some(parent) = parent_dict {
        if depth < MAX_DEPTH {
            heading_above(xref, &parent, tree_ref, roles, memo, depth + 1)
        } else {
            None
        }
    } else {
        None
    };

    let result = above.map(|anc| {
        anc.or_else(|| {
            let role = d
                .get::<Name<'_>>(b"S")
                .map(|n| resolve_role(roles, n.as_ref()))
                .unwrap_or_default();
            heading_level(&role).zip(id).map(|(lvl, oid)| (oid, lvl))
        })
    });

    if let Some(oid) = id {
        memo.insert(oid, result);
    }
    result
}

/// Lazily look up `key` inside a PDF number tree node, returning its array value.
fn number_tree_array<'a>(
    xref: &'a XRef,
    node: &Dict<'a>,
    key: i64,
    depth: usize,
) -> Option<Array<'a>> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(nums) = node.get::<Array<'_>>(b"Nums") {
        let mut it = nums.raw_iter();
        while let Some(k) = it.next() {
            let v = it.next()?;
            if let MaybeRef::NotRef(Object::Number(num)) = k {
                if num.as_i64() == key {
                    return match v {
                        MaybeRef::Ref(r) => xref.get::<Array<'_>>(r.into()),
                        MaybeRef::NotRef(Object::Array(a)) => Some(a),
                        MaybeRef::NotRef(_) => None,
                    };
                }
            }
        }
        return None;
    }
    let kids = node.get::<Array<'_>>(b"Kids")?;
    for kid in kids.iter::<Dict<'_>>() {
        let within_limits = kid.get::<Array<'_>>(b"Limits").is_none_or(|limits| {
            let vals: Vec<i64> = limits.iter::<i64>().collect();
            vals.len() == 2 && vals[0] <= key && key <= vals[1]
        });
        if within_limits {
            if let Some(arr) = number_tree_array(xref, &kid, key, depth + 1) {
                return Some(arr);
            }
        }
    }
    None
}

struct WalkCtx<'b, 'a> {
    target_page: ObjRef,
    page_index: usize,
    roles: Option<&'b Dict<'a>>,
    out: Vec<StructHeading>,
    seen: usize,
    visited: HashSet<ObjectIdentifier>,
}

fn walk_kids(
    ctx: &mut WalkCtx<'_, '_>,
    elem: &Dict<'_>,
    page: Option<ObjRef>,
    heading: Option<usize>,
    depth: usize,
) {
    if depth > MAX_DEPTH || ctx.seen > MAX_ELEMENTS {
        return;
    }
    if let Some(oid) = elem.obj_id() {
        if !ctx.visited.insert(oid) {
            return;
        }
    }
    let page = elem.get_ref(b"Pg").or(page);
    if let Some(arr) = elem.get::<Array<'_>>(b"K") {
        for k in arr.iter::<Object<'_>>() {
            walk_kid(ctx, k, page, heading, depth);
        }
    } else if let Some(k) = elem.get::<Object<'_>>(b"K") {
        walk_kid(ctx, k, page, heading, depth);
    }
}

fn walk_kid(
    ctx: &mut WalkCtx<'_, '_>,
    k: Object<'_>,
    page: Option<ObjRef>,
    heading: Option<usize>,
    depth: usize,
) {
    ctx.seen += 1;
    if ctx.seen > MAX_ELEMENTS || depth > MAX_DEPTH {
        return;
    }
    match k {
        Object::Number(n) => {
            if page == Some(ctx.target_page) {
                if let Some(h_idx) = heading {
                    let h = &mut ctx.out[h_idx];
                    h.mcids.push(n.as_i64() as i32);
                }
            }
        }
        Object::Dict(d) => {
            if d.get::<Name<'_>>(b"Type")
                .is_some_and(|t| t.as_ref() == b"MCR")
            {
                let pg = d.get_ref(b"Pg").or(page);
                if pg == Some(ctx.target_page) {
                    if let (Some(h_idx), Some(mcid)) = (heading, d.get::<i32>(b"MCID")) {
                        ctx.out[h_idx].mcids.push(mcid);
                    }
                }
                return;
            }
            if d.get::<Name<'_>>(b"Type")
                .is_some_and(|t| t.as_ref() == b"OBJR")
            {
                return;
            }
            let role = d
                .get::<Name<'_>>(b"S")
                .map(|n| resolve_role(ctx.roles, n.as_ref()))
                .unwrap_or_default();
            let mut cur_heading = heading;
            let pg = d.get_ref(b"Pg").or(page);
            if cur_heading.is_none() {
                if let Some(level) = heading_level(&role) {
                    let text = heading_text(&d);
                    let h_idx = ctx.out.len();
                    ctx.out.push(StructHeading {
                        level,
                        page: Some(ctx.page_index),
                        mcids: Vec::new(),
                        text,
                    });
                    cur_heading = Some(h_idx);
                }
            }
            walk_kids(ctx, &d, pg, cur_heading, depth + 1);
        }
        Object::Array(arr) => {
            for item in arr.iter::<Object<'_>>() {
                walk_kid(ctx, item, page, heading, depth + 1);
            }
        }
        _ => {}
    }
}

/// Remove empty headings that neither carried explicit text nor matched any MCID on this page.
pub(crate) fn finalize_page_headings(
    structure: &PageStructure,
    mcid_text: &HashMap<i32, Vec<String>>,
) -> Vec<String> {
    let mut result = Vec::new();
    for h in &structure.headings {
        let candidate = if let Some(t) = &h.text {
            t.trim().to_owned()
        } else {
            let mut buf = String::new();
            for &mcid in &h.mcids {
                if let Some(parts) = mcid_text.get(&mcid) {
                    for p in parts {
                        let trimmed = p.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if !buf.is_empty() {
                            buf.push(' ');
                        }
                        buf.push_str(trimmed);
                    }
                }
            }
            buf
        };
        if !candidate.is_empty() && !result.contains(&candidate) {
            result.push(candidate);
        }
    }
    result
}

/// Typographic heading fallback for untagged PDFs.
///
/// Accepts short lines significantly larger than body height (`>= 1.18×`) or bold lines
/// slightly larger (`>= 1.04×`) while filtering out pure numbers/punctuation.
pub(crate) fn typographic_headings(lines: &[(String, f32, bool)], body_height: f32) -> Vec<String> {
    if body_height <= 0.0 || !body_height.is_finite() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (text, height, bold) in lines {
        let trimmed = text.trim();
        let len = trimmed.chars().count();
        if len < 3 || len > 160 {
            continue;
        }
        let has_alpha = trimmed.chars().any(char::is_alphabetic);
        if !has_alpha {
            continue;
        }
        let larger = *height >= body_height * 1.18;
        let bold_heading = *bold && *height >= body_height * 1.04 && len <= 120;
        if larger || bold_heading {
            if !out.iter().any(|h: &String| h == trimmed) {
                out.push(trimmed.to_owned());
                if out.len() >= 20 {
                    break;
                }
            }
        }
    }
    out
}

/// Resolve a structure element role name through `/RoleMap` (bounded hop count).
fn resolve_role(roles: Option<&Dict<'_>>, s: &[u8]) -> Vec<u8> {
    let mut cur = s.to_vec();
    for _ in 0..MAX_ROLE_HOPS {
        match roles.and_then(|r| r.get::<Name<'_>>(cur.as_slice())) {
            Some(next) if next.as_ref() != cur.as_slice() => cur = next.as_ref().to_vec(),
            _ => break,
        }
    }
    cur
}

fn heading_level(role: &[u8]) -> Option<u8> {
    match role {
        b"Title" => Some(0),
        b"H" => Some(1),
        [b'H', d @ b'1'..=b'6'] => Some(d - b'0'),
        _ => None,
    }
}

fn heading_text(d: &Dict<'_>) -> Option<String> {
    [b"ActualText".as_slice(), b"Alt", b"T"]
        .iter()
        .find_map(|k| d.get::<PdfString<'_>>(*k))
        .map(|s| decode_pdf_text_string(s.as_bytes()))
        .filter(|s| !s.is_empty())
}

/// PDFDocEncoding 0x18..=0x1F (ISO 32000-1 Annex D).
const PDF_DOC_LOW: [char; 8] = [
    '\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}', '\u{02DC}',
];

/// PDFDocEncoding 0x80..=0xA0 (ISO 32000-1 Annex D).
const PDF_DOC_HIGH: [char; 33] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}',
    '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}',
    '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{0141}', '\u{0152}', '\u{0160}',
    '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFD}',
    '\u{20AC}',
];

/// Decode a PDF text string (UTF-16BE BOM, UTF-16LE BOM, UTF-8 BOM, or PDFDocEncoding).
pub(crate) fn decode_pdf_text_string(bytes: &[u8]) -> String {
    let raw = if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else {
        bytes
            .iter()
            .map(|&b| match b {
                0x18..=0x1F => PDF_DOC_LOW[(b - 0x18) as usize],
                0x80..=0xA0 => PDF_DOC_HIGH[(b - 0x80) as usize],
                _ => b as char,
            })
            .collect()
    };
    raw.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>()
        .trim()
        .to_owned()
}
