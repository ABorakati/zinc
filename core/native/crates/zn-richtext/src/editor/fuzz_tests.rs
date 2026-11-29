// Ported from Quiet.md (fdl_core), MIT, (c) 2026 s1dashu. See NOTICE.
//! Random-edit fuzzer: drives [`Core`] the way the view does (a selection,
//! then one editing command) from a rich seed document and checks the model
//! invariants after every step, plus a ProseMirror round trip and full
//! undo/redo. Deterministic: a failure prints its seed and step for replay.

use super::core::*;
use crate::fuzz::{check, step, Rng};
use crate::pm::{from_pm, to_pm};
use serde_json::{json, Value};

fn p(text: &str) -> Value {
    json!({ "type": "paragraph", "attrs": { "indent": null, "align": null, "dir": null }, "content": [{ "type": "text", "text": text }] })
}

fn seed_doc() -> Value {
    let cell = |attrs: Value, content: Vec<Value>| json!({ "type": "table_cell", "attrs": attrs, "content": content });
    let plain = |colspan: u32, rowspan: u32| json!({ "colspan": colspan, "rowspan": rowspan, "colwidth": null, "background": null });
    let ann = json!({ "annotation": { "annotationKey": "K1", "color": "#ffd400", "position": { "pageIndex": 1 } } });
    json!({ "type": "doc", "content": [
        { "type": "heading", "attrs": { "level": 1, "indent": null, "align": null, "dir": null, "id": null }, "content": [{ "type": "text", "text": "标题一" }] },
        { "type": "paragraph", "attrs": { "indent": null, "align": null, "dir": null }, "content": [
            { "type": "text", "text": "普通 " },
            { "type": "text", "text": "加粗", "marks": [{ "type": "strong" }] },
            { "type": "text", "text": " 😀👍🏽 中文" },
            { "type": "hardBreak" },
            { "type": "text", "text": "link", "marks": [{ "type": "link", "attrs": { "href": "https://a.example", "title": null } }] },
            { "type": "citation", "attrs": { "nodeID": "N1", "version": 0, "citation": { "citationItems": [{ "uris": ["u"] }], "properties": {} } } },
            { "type": "text", "text": " x", "marks": [{ "type": "subsup", "attrs": { "type": "sup" } }, { "type": "textColor", "attrs": { "color": "#f00" } }] },
            { "type": "highlight", "attrs": ann, "content": [{ "type": "text", "text": "marked" }] },
            { "type": "underline_annotation", "attrs": ann, "content": [{ "type": "text", "text": "second" }] },
            { "type": "image", "attrs": { "nodeID": "I1", "src": "data:x", "alt": "", "title": null, "width": 10, "height": 10, "attachmentKey": null, "originalSrc": null, "tempSrc": null, "annotation": null } },
            { "type": "math_inline", "content": [{ "type": "text", "text": "E=mc^2" }] },
            { "type": "text", "text": " end" }
        ] },
        { "type": "bulletList", "attrs": { "dir": null }, "content": [
            { "type": "listItem", "content": [p("一"), { "type": "bulletList", "attrs": { "dir": null }, "content": [
                { "type": "listItem", "content": [p("一.一")] }, { "type": "listItem", "content": [p("一.二")] }] }] },
            { "type": "listItem", "content": [p("二"), p("二的第二段")] }] },
        { "type": "orderedList", "attrs": { "order": 3, "dir": null }, "content": [
            { "type": "listItem", "content": [p("三")] }, { "type": "listItem", "content": [p("四")] }] },
        { "type": "blockquote", "content": [p("引用一"), p("引用二")] },
        { "type": "codeBlock", "attrs": { "dir": null, "indent": null }, "content": [{ "type": "text", "text": "fn main() {\n    let s = \"é\";\n}" }] },
        { "type": "horizontalRule" },
        { "type": "math_display", "content": [{ "type": "text", "text": "\\int_0^1 x\\,dx" }] },
        { "type": "table", "content": [
            { "type": "table_row", "content": [
                { "type": "table_header", "attrs": { "colspan": 1, "rowspan": 1, "colwidth": [120], "background": null }, "content": [p("A")] },
                { "type": "table_header", "attrs": { "colspan": 1, "rowspan": 1, "colwidth": [80], "background": "#e6f0ff" }, "content": [p("B")] },
                { "type": "table_header", "attrs": { "colspan": 1, "rowspan": 1, "colwidth": [80], "background": null }, "content": [p("C")] }] },
            { "type": "table_row", "content": [cell(plain(2, 2), vec![p("合并"), p("格内第二段")]), cell(plain(1, 1), vec![p("3")])] },
            { "type": "table_row", "content": [cell(plain(1, 1), vec![p("6")])] },
            { "type": "table_row", "content": [cell(plain(1, 1), vec![p("7")]), cell(plain(1, 1), vec![p("8")]),
                cell(plain(1, 1), vec![json!({ "type": "codeBlock", "attrs": { "dir": null, "indent": null }, "content": [{ "type": "text", "text": "a\nb" }] })])] }] },
        { "type": "mystery", "attrs": { "k": 1 } },
        p("")
    ] })
}

/// The document saved and loaded again saves the same.
fn round_trip(c: &Core) -> Result<(), String> {
    let x = to_pm(&c.doc);
    let back = from_pm(&x).map_err(|e| format!("saved document no longer loads: {e}\n{x:#}"))?;
    let y = to_pm(&back);
    if x != y {
        return Err(format!("save -> load -> save differs:\n--- first\n{x:#}\n--- second\n{y:#}"));
    }
    Ok(())
}

fn run(seed: u64, steps: usize) {
    let mut rng = Rng::from_seed(seed);
    let mut c = Core::new(from_pm(&seed_doc()).unwrap());
    let start = to_pm(&c.doc);
    let mut log: Vec<String> = vec![];
    let fail = |log: &[String], c: &Core, e: String| -> ! {
        let tail = log.iter().rev().take(12).rev().cloned().collect::<Vec<_>>().join("\n  ");
        panic!("seed {seed}, step {}: {e}\nlast steps:\n  {tail}\ndocument:\n{:#}", log.len(), to_pm(&c.doc));
    };
    if let Err(e) = round_trip(&c) {
        fail(&log, &c, e);
    }
    for i in 0..steps {
        let (before, generation) = (c.doc.clone(), c.generation);
        log.push(step(&mut c, &mut rng));
        // The editor caches per-frame work against `generation`.
        if c.generation == generation && c.doc != before {
            fail(&log, &c, "the document changed without bumping `generation`".into());
        }
        if std::env::var("FDL_FUZZ_TRACE").is_ok() {
            eprintln!("step {i}: {}\n  after: sel {:?}\n{:#}", log[i], c.sel, to_pm(&c.doc));
        }
        if let Err(e) = check(&c) {
            fail(&log, &c, e);
        }
        if i % 10 == 0 {
            if let Err(e) = round_trip(&c) {
                fail(&log, &c, e);
            }
        }
    }
    if let Err(e) = round_trip(&c) {
        fail(&log, &c, e);
    }
    // Every change is undoable (steps < UNDO_STEPS), and redo replays it.
    while c.redo() {}
    let end = to_pm(&c.doc);
    while c.undo() {}
    if to_pm(&c.doc) != start {
        fail(&log, &c, "undoing everything does not restore the seed document".into());
    }
    while c.redo() {}
    if to_pm(&c.doc) != end {
        fail(&log, &c, "redoing everything does not restore the final document".into());
    }
}

#[test]
fn random_edits_keep_the_model_valid() {
    // FDL_FUZZ_SEEDS=n runs seeds 0..n, FDL_FUZZ_STEPS=m steps each (under UNDO_STEPS for the undo check);
    // FDL_FUZZ_SEED=k replays one seed (with FDL_FUZZ_TRACE set, step by step).
    let env = |k: &str| std::env::var(k).ok().and_then(|s| s.parse::<u64>().ok());
    let seeds = match env("FDL_FUZZ_SEED") {
        Some(k) => k..k + 1,
        None => 0..env("FDL_FUZZ_SEEDS").unwrap_or(40),
    };
    let steps = env("FDL_FUZZ_STEPS").unwrap_or(300) as usize;
    for seed in seeds {
        run(seed, steps);
    }
}
