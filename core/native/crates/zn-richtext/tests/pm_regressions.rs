//! Round trips the differential fuzzer (Zinc `gpui-ui/scripts/fuzz`, against Zotero's own note editor) found broken.
//! Each document is what Zotero's editor produces for the note in the test's comment.

use zn_richtext::editor::core::{Core, Pos, Selection};
use zn_richtext::model::BlockKind;
use zn_richtext::pm::{from_pm, to_pm};
use serde_json::{json, Value};

fn para(content: Vec<Value>) -> Value {
    json!({ "type": "paragraph", "attrs": { "indent": null, "align": null, "dir": null }, "content": content })
}

fn doc(content: Vec<Value>) -> Value {
    json!({ "type": "doc", "content": content })
}

fn round_trip(d: &Value) -> Value {
    to_pm(&from_pm(d).unwrap())
}

fn assert_stable(d: Value) {
    assert_eq!(round_trip(&d), d);
    assert_eq!(round_trip(&round_trip(&d)), d);
}

fn ann(key: &str) -> Value {
    json!({ "annotation": { "annotationKey": key, "color": "#ffd400" } })
}

/// `<strong><span class="highlight">a</span></strong>`: the mark sits on the highlight node, not on its text.
#[test]
fn marks_on_an_annotation_node_survive() {
    assert_stable(doc(vec![para(vec![
        json!({ "type": "highlight", "attrs": ann("K1"), "marks": [{ "type": "strong" }, { "type": "em" }], "content": [{ "type": "text", "text": "a" }] }),
        json!({ "type": "underline_annotation", "attrs": ann("K2"), "content": [{ "type": "text", "text": "b", "marks": [{ "type": "strong" }] }] }),
    ])]));
}

/// `<span class="highlight" data-annotation="..."></span>`: no text to hold the annotation mark, so it is kept whole.
#[test]
fn an_annotation_without_text_survives() {
    assert_stable(doc(vec![para(vec![
        json!({ "type": "text", "text": "x" }),
        json!({ "type": "highlight", "attrs": ann("K1") }),
        json!({ "type": "underline_annotation", "attrs": ann("K2"), "marks": [{ "type": "em" }] }),
        json!({ "type": "highlight", "attrs": ann("K3"), "content": [{ "type": "text", "text": "y" }] }),
    ])]));
}

/// `<table><tr><td>a</td><th>b</th></tr><tr><th>c</th><td>d</td></tr></table>`: header cells that are not a header row or column.
#[test]
fn table_header_cells_keep_their_type_wherever_they_are() {
    let cell = |ty: &str, t: &str| json!({ "type": ty, "attrs": { "colspan": 1, "rowspan": 1, "colwidth": null, "background": null }, "content": [para(vec![json!({ "type": "text", "text": t })])] });
    let row = |cells: Vec<Value>| json!({ "type": "table_row", "content": cells });
    assert_stable(doc(vec![json!({ "type": "table", "content": [
        row(vec![cell("table_cell", "a"), cell("table_header", "b")]),
        row(vec![cell("table_header", "c"), cell("table_cell", "d")]),
    ] })]));
    // a header row with one plain cell, and a table that has a header column but for one cell
    assert_stable(doc(vec![json!({ "type": "table", "content": [
        row(vec![cell("table_header", "a"), cell("table_cell", "b")]),
        row(vec![cell("table_header", "c"), cell("table_cell", "d")]),
        row(vec![cell("table_cell", "e"), cell("table_cell", "f")]),
    ] })]));
}

/// `<strong><span class="math">$x$</span></strong>`
#[test]
fn inline_maths_keeps_its_marks() {
    assert_stable(doc(vec![para(vec![
        json!({ "type": "math_inline", "marks": [{ "type": "strong" }, { "type": "textColor", "attrs": { "color": "red" } }], "content": [{ "type": "text", "text": "x" }] }),
    ])]));
}

/// `<pre><span style="color: red">x</span> y</pre>`: marks in a code block are kept (the block stays as read).
#[test]
fn a_code_block_with_marks_is_kept_verbatim() {
    let d = doc(vec![
        json!({ "type": "codeBlock", "attrs": { "dir": null, "indent": null }, "content": [
        { "type": "text", "text": "x", "marks": [{ "type": "textColor", "attrs": { "color": "red" } }] },
        { "type": "text", "text": " y" },
    ] }),
    ]);
    assert!(matches!(
        from_pm(&d).unwrap().blocks[0].kind,
        BlockKind::Raw(_)
    ));
    assert_stable(d);
}

/// `<ol start="-2">`, `<ol start="x">` (NaN is null in the JSON)
#[test]
fn an_ordered_list_start_the_model_cannot_count_is_kept() {
    for order in [json!(-2), json!(null), json!(2.5)] {
        assert_stable(doc(vec![
            json!({ "type": "orderedList", "attrs": { "order": order, "dir": null }, "content": [
            { "type": "listItem", "content": [para(vec![json!({ "type": "text", "text": "a" })])] },
            { "type": "listItem", "content": [para(vec![json!({ "type": "text", "text": "b" })])] },
        ] }),
        ]));
    }
}

/// Zotero's heading holds no image or inline maths: a heading that gets one (a paste, a merge) is saved as a paragraph,
/// with its content, rather than as a document Zotero's schema rejects.
#[test]
fn a_heading_that_holds_an_image_or_maths_is_written_as_a_paragraph() {
    let heading = json!({ "type": "heading", "attrs": { "level": 2, "indent": null, "align": null, "dir": null, "id": null }, "content": [{ "type": "text", "text": "T" }] });
    let mut c = Core::new(
        from_pm(&doc(vec![
            heading,
            para(vec![
                json!({ "type": "text", "text": "p " }),
                json!({ "type": "math_inline", "content": [{ "type": "text", "text": "x" }] }),
            ]),
        ]))
        .unwrap(),
    );
    let mut ids = vec![];
    c.doc.for_each_block(|b| ids.push(b.id));
    // backspace at the start of the paragraph's text after the heading joins them
    c.sel = Selection::caret(Pos::new(ids[1], 0));
    c.backspace();
    let out = to_pm(&c.doc);
    let first = &out["content"][0];
    assert_eq!(first["type"], "paragraph", "{out:#}");
    assert!(first["attrs"].get("level").is_none(), "{out:#}");
    assert_eq!(first["content"][1]["type"], "math_inline", "{out:#}");
}

/// The attrs of a citation are written back key for key (`data-citation` is compared byte for byte by Zotero's sync).
#[test]
fn attrs_keep_their_key_order() {
    let citation = json!({ "citationItems": [{ "uris": ["u"], "locator": "1", "label": "page", "prefix": "see" }], "properties": { "zeta": 1, "alpha": 2 } });
    let d = doc(vec![para(vec![
        json!({ "type": "citation", "attrs": { "nodeID": "N1", "version": 0, "citation": citation } }),
    ])]);
    let text = |v: &Value| serde_json::to_string(v).unwrap();
    assert_eq!(text(&round_trip(&d)), text(&d));
}

/// A paragraph turned into a code block or display maths is written with the new node's attrs only (`codeBlock` has
/// `dir` and `indent`, `math_display` none): Zotero's schema drops the others, so keeping them is a difference on reload.
#[test]
fn a_block_turned_into_another_kind_writes_only_that_kinds_attrs() {
    let mut c = Core::new(
        from_pm(&doc(vec![
            para(vec![json!({ "type": "text", "text": "a" })]),
            para(vec![json!({ "type": "text", "text": "b" })]),
        ]))
        .unwrap(),
    );
    let mut ids = vec![];
    c.doc.for_each_block(|b| ids.push(b.id));
    c.turn_into(&ids[..1], BlockKind::Code);
    c.turn_into(&ids[1..], BlockKind::Math);
    let out = to_pm(&c.doc);
    assert_eq!(
        out["content"][0]["attrs"],
        json!({ "dir": null, "indent": null }),
        "{out:#}"
    );
    assert!(out["content"][1].get("attrs").is_none(), "{out:#}");
}

/// A row added under a column whose width is known gets that width, as Zotero's `fixTables` would (it copies the width
/// to a cell that lacks it, so the saved note would differ from the one reopened).
#[test]
fn a_new_table_row_carries_the_column_widths() {
    let cell = |t: &str, w: Value| json!({ "type": "table_cell", "attrs": { "colspan": 1, "rowspan": 1, "colwidth": w, "background": null }, "content": [para(vec![json!({ "type": "text", "text": t })])] });
    let d = doc(vec![
        json!({ "type": "table", "content": [{ "type": "table_row", "content": [cell("a", json!([120])), cell("b", json!(null))] }] }),
    ]);
    let mut c = Core::new(from_pm(&d).unwrap());
    let table = c.doc.blocks[0].id;
    c.table_insert(table, false, 1);
    let out = to_pm(&c.doc);
    let rows = out["content"][0]["content"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{out:#}");
    assert_eq!(
        rows[1]["content"][0]["attrs"]["colwidth"],
        json!([120]),
        "{out:#}"
    );
    assert_eq!(
        rows[1]["content"][1]["attrs"]["colwidth"],
        json!(null),
        "{out:#}"
    );
}

/// Zotero's `schemaTransform` (run when a note opens and after every edit): an image has no marks, and no node but text has `code`.
#[test]
fn marks_the_editor_would_strip_are_not_written_on_images_citations_and_breaks() {
    use zn_richtext::model::Marks;
    let d = doc(vec![para(vec![
        json!({ "type": "image", "attrs": { "nodeID": "I1", "src": "a.png", "alt": "", "title": null, "width": null, "height": null, "attachmentKey": null, "originalSrc": null, "tempSrc": null, "annotation": null } }),
        json!({ "type": "text", "text": "a\nb" }),
        json!({ "type": "citation", "attrs": { "nodeID": "N1", "version": 0, "citation": { "citationItems": [], "properties": {} } } }),
    ])]);
    let mut model = from_pm(&d).unwrap();
    // every run bold and code, as a "select all, bold, code" in the editor leaves it
    let t = &mut model.blocks[0].text;
    let len = t.len();
    t.update_marks(0..len, |m: &mut Marks| {
        m.bold = true;
        m.code = true;
    });
    let out = to_pm(&model);
    let kids = out["content"][0]["content"].as_array().unwrap();
    for k in kids {
        match k["type"].as_str().unwrap() {
            "image" => assert!(k.get("marks").is_none(), "{out:#}"),
            "text" => assert_eq!(k["marks"], json!([{ "type": "code" }]), "{out:#}"),
            _ => assert!(!k["marks"].to_string().contains("code"), "{out:#}"),
        }
    }
    assert!(kids.iter().any(|k| k["type"] == "hardBreak"));
}

/// An ordered list turned into a bullet list does not keep `order`, which `bulletList` does not have.
#[test]
fn a_list_turned_into_another_kind_writes_only_that_kinds_attrs() {
    let item = |t: &str| json!({ "type": "listItem", "content": [para(vec![json!({ "type": "text", "text": t })])] });
    let d = doc(vec![
        json!({ "type": "orderedList", "attrs": { "order": 4, "dir": "rtl" }, "content": [item("a"), item("b")] }),
    ]);
    let mut c = Core::new(from_pm(&d).unwrap());
    let mut ids = vec![];
    c.doc.for_each_block(|b| ids.push(b.id));
    c.turn_into(&ids, BlockKind::Bullet);
    let out = to_pm(&c.doc);
    assert_eq!(out["content"][0]["type"], "bulletList", "{out:#}");
    assert_eq!(
        out["content"][0]["attrs"],
        json!({ "dir": "rtl" }),
        "{out:#}"
    );
}

/// `<table><td data-colwidth="7"></td><tr>...<th data-colwidth="120">` in one column: Zotero keeps each cell's own width, the model
/// holds one width per column, and a round trip used to give both cells the last one.
#[test]
fn cells_of_one_column_with_different_widths_keep_their_own() {
    let cell = |w: u32| {
        json!({ "type": "table_cell", "attrs": { "colspan": 1, "rowspan": 1, "colwidth": [w], "background": null }, "content": [para(vec![json!({ "type": "text", "text": "x" })])] })
    };
    let d = doc(vec![json!({ "type": "table", "content": [
        json!({ "type": "table_row", "content": [cell(7)] }),
        json!({ "type": "table_row", "content": [cell(120)] }),
    ] })]);
    assert_stable(d);
}
