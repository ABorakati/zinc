//! Every ProseMirror JSON fixture in `tests/fixtures` survives
//! JSON -> model -> JSON unchanged (object key order is not significant).

use zn_richtext::pm::{from_pm, to_pm};
use serde_json::Value;

#[test]
fn fixtures_round_trip() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let mut n = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let src: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let back = to_pm(&from_pm(&src).unwrap());
        assert_eq!(back, src, "{} differs after a round trip", path.display());
        // And stays put on a second pass.
        assert_eq!(to_pm(&from_pm(&back).unwrap()), back, "{}", path.display());
        n += 1;
    }
    assert!(n >= 10, "fixtures are missing ({n})");
}

/// Typing, deleting and formatting next to every citation, image and
/// annotation in the fixtures leaves their attrs exactly as read.
#[test]
fn edits_leave_citation_image_and_annotation_attrs_untouched() {
    use zn_richtext::editor::core::{next_grapheme, Core, Pos, Selection};

    fn collect(v: &Value, out: &mut Vec<Value>) {
        if matches!(v["type"].as_str(), Some("citation" | "image" | "highlight" | "underline_annotation")) {
            out.push(v["attrs"].clone());
        }
        v["content"].as_array().into_iter().flatten().for_each(|c| collect(c, out));
    }

    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let mut checked = 0;
    for name in ["09-images.json", "11-citations.json", "12-annotations.json"] {
        let src: Value = serde_json::from_str(&std::fs::read_to_string(format!("{dir}/{name}")).unwrap()).unwrap();
        let mut before = vec![];
        collect(&src, &mut before);
        assert!(!before.is_empty(), "{name}");
        let mut core = Core::new(from_pm(&src).unwrap());
        let mut ids = vec![];
        core.doc.for_each_block(|b| ids.push(b.id));
        for id in ids {
            let len = core.len_of(id);
            let mut offsets: Vec<usize> = (0..=len).filter(|o| core.text_of(id).is_some_and(|t| t.text.is_char_boundary(*o))).collect();
            offsets.dedup();
            for off in offsets {
                core.sel = Selection::caret(Pos::new(id, off));
                core.insert_text("z");
                core.backspace();
                let end = next_grapheme(&core.text_of(id).unwrap().text, off);
                core.sel = Selection { anchor: Pos::new(id, off), head: Pos::new(id, end) };
                core.toggle_mark(|m| m.italic, |m, v| m.italic = v);
            }
        }
        let mut after = vec![];
        collect(&to_pm(&core.doc), &mut after);
        assert_eq!(before, after, "{name}");
        checked += before.len();
    }
    assert!(checked >= 10);
}
