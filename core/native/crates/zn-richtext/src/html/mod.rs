//! Zotero note HTML <-> [`Document`], matching Zotero's own note editor (`note-editor`'s `preprocessHTML`,
//! prosemirror-model's DOMParser/DOMSerializer with Zotero's schema, `schemaTransform`, `fixTables`, `buildToHTML`).
//!
//! The route is HTML <-> ProseMirror JSON <-> [`Document`] (via [`crate::pm`]).

mod css;
mod dom;
mod from_dom;
mod js;
mod metadata;
mod schema;
mod to_dom;
mod transform;

use crate::model::Document;
use crate::pm;
use serde_json::Value;

/// The metadata a note carries on its root `<div data-schema-version>`: what Zotero's `Metadata` class holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NoteMeta {
    /// `data-schema-version` as the editor read it (0 when absent or not an integer). Not written back: a save always
    /// writes the editor's own version (10, or 9 when the note has no underline annotation).
    pub schema_version: i64,
    /// The decoded `data-citation-items` array (`[]` when absent or unreadable), each item exactly as read.
    pub citation_items: Vec<Value>,
    /// The other `data-*` attributes of the root div, in source order, kept verbatim. Zotero's editor drops them on save,
    /// so [`serialize_note`] does too.
    pub extra_attrs: Vec<(String, String)>,
}

impl NoteMeta {
    /// True when the note was written by a newer note editor than this one ([`SCHEMA_VERSION`]). Such a note may hold
    /// constructs this editor does not know and would drop on save, so Zotero's editor opens it read-only; do the same.
    pub fn is_newer_than_editor(&self) -> bool {
        self.schema_version > SCHEMA_VERSION
    }
}

/// Parse a Zotero note (the HTML stored in `itemNotes.note`) the way the note editor opens it.
pub fn parse_note(html: &str) -> Result<(Document, NoteMeta), pm::Error> {
    let (v, meta) = parse_note_pm(html)?;
    Ok((pm::from_pm(&v)?, meta))
}

/// Write a note the way the note editor saves it (`""` for an empty note).
pub fn serialize_note(doc: &Document, meta: &NoteMeta) -> String {
    serialize_note_pm(&pm::to_pm(doc), meta)
}

/// [`parse_note`], but the document as ProseMirror JSON (Zotero's schema).
pub fn parse_note_pm(html: &str) -> Result<(Value, NoteMeta), pm::Error> {
    let s = schema::schema();
    // EditorCore's constructor: preprocessHTML, parse, schemaTransform, fixTables, deleteUnusedCitationItems
    let (mut d1, root) = dom::parse_body_fragment(html);
    let root_attrs = d1
        .children(root)
        .iter()
        .copied()
        .find(|c| d1.tag(*c) == "div" && d1.attr(*c, "data-schema-version").is_some())
        .map(|c| d1.attrs(c).iter().filter(|(k, _)| k.starts_with("data-")).cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut meta = NoteMeta::from_attributes(&root_attrs);
    preprocess(&mut d1, root);
    let html2 = d1.inner_html(root);
    let (mut d2, body) = dom::parse_document_body(&html2);
    let mut doc = from_dom::parse(&mut d2, body);
    transform::schema_transform(&mut doc);
    transform::fix_tables(&mut doc);
    if meta.schema_version <= SCHEMA_VERSION {
        transform::delete_unused_citation_items(&doc, &mut meta.citation_items);
    }
    Ok((s.node_to_json(&doc), meta))
}

/// The schema version of Zotero's note editor.
pub const SCHEMA_VERSION: i64 = 10;

/// [`serialize_note`] over ProseMirror JSON.
pub fn serialize_note_pm(doc: &Value, meta: &NoteMeta) -> String {
    match schema::schema().node_from_json(doc) {
        Some(n) => to_dom::build_html(&n, meta),
        None => String::new(),
    }
}

/// The text shown for a citation node: `"(Smith 2020; Jones et al. 2019)"`, or `"(citation)"` when it has no items to
/// show. `attrs` is the citation node's attrs object (`InlineKind::Citation`). Display only: never written into a note.
pub fn citation_label(attrs: &Value, meta: &NoteMeta) -> String {
    metadata::citation_label(attrs, meta)
}

/// The rest of `preprocessHTML`: an element with a `background-image: url(http(s)/data)` gets an `<img>` of it before it, and
/// an element other than `<img>` with a `src` gets a link to the source before it.
fn preprocess(d: &mut dom::Dom, root: dom::NodeId) {
    let kids: Vec<dom::NodeId> = d.children(root).iter().copied().filter(|c| d.is_element(*c)).collect();
    for node in kids {
        let style = css::Style::parse(d.attr(node, "style").unwrap_or(""));
        if let Some(bg) = style.get("background-image").filter(|v| !v.is_empty()) {
            if let Some(url) = bg_url(&bg).filter(|u| ["http:", "https:", "data:"].iter().any(|p| u.starts_with(p))) {
                let img = d.create_element("img");
                d.set_attr(img, "src", &url);
                d.insert_before(root, img, node);
            }
        }
        if d.tag(node) != "img" {
            if let Some(src) = d.attr(node, "src").filter(|v| !v.is_empty()).map(str::to_string) {
                let a = d.create_element("a");
                d.set_attr(a, "href", &src);
                let t = d.create_text(&src);
                d.append_child(a, t);
                d.insert_before(root, a, node);
            }
        }
        preprocess(d, node);
    }
}

/// `/url\(["']?([^"']*)["']?\)/` on a CSS value.
fn bg_url(v: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = v[from..].find("url(") {
        let start = from + i + 4;
        let rest = &v[start..];
        let attempts: Vec<&str> = if rest.starts_with(['"', '\'']) { vec![&rest[1..], rest] } else { vec![rest] };
        for r in attempts {
            let seg_end = r.find(['"', '\'']).unwrap_or(r.len());
            let seg = &r[..seg_end];
            let mut ends: Vec<usize> = seg.char_indices().map(|(i, _)| i).collect();
            ends.push(seg.len());
            for &e in ends.iter().rev() {
                let tail = &r[e..];
                let tail = tail.strip_prefix(['"', '\'']).unwrap_or(tail);
                if tail.starts_with(')') {
                    return Some(seg[..e].to_string());
                }
                if e != 0 && r[e..].starts_with(')') {
                    return Some(seg[..e].to_string());
                }
            }
        }
        from = start;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_note_is_empty_string() {
        assert_eq!(serialize_note_pm(&parse_note_pm("<div data-schema-version=\"10\"><p></p></div>").unwrap().0, &NoteMeta::default()), "");
    }

    #[test]
    fn simple_round_trip() {
        let html = "<div data-schema-version=\"9\"><p>a <strong>b</strong></p>\n</div>";
        let (doc, meta) = parse_note(html).unwrap();
        assert_eq!(serialize_note(&doc, &meta), html);
    }

    #[test]
    fn only_a_newer_schema_version_is_newer_than_the_editor() {
        let version = |html: &str| parse_note(html).unwrap().1;
        assert!(!version("<p>no wrapper</p>").is_newer_than_editor());
        assert!(!version("<div data-schema-version=\"9\"><p>a</p></div>").is_newer_than_editor());
        assert!(!version(&format!("<div data-schema-version=\"{SCHEMA_VERSION}\"><p>a</p></div>")).is_newer_than_editor());
        let newer = version(&format!("<div data-schema-version=\"{}\"><p>a</p></div>", SCHEMA_VERSION + 1));
        assert_eq!(newer.schema_version, SCHEMA_VERSION + 1);
        assert!(newer.is_newer_than_editor());
        assert!(!version("<div data-schema-version=\"abc\"><p>a</p></div>").is_newer_than_editor());
    }
}
