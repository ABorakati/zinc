//! Toolbar commands and the selection state the toolbar reflects.

use crate::editor::core::{Core, Pos};
use crate::model::*;
use serde_json::{json, Value};

/// Runs the command `name`; false when it is unknown.
pub fn run(core: &mut Core, name: &str, args: &Value) -> bool {
    let color = || args["color"].as_str().map(|c| ColorName(c.to_string()));
    match name {
        "toggleBold" => core.toggle_mark(|m| m.bold, |m, v| m.bold = v),
        "toggleItalic" => core.toggle_mark(|m| m.italic, |m, v| m.italic = v),
        "toggleUnderline" => core.toggle_mark(
            |m| m.underline,
            |m, v| {
                m.underline = v;
                m.underline_attrs = None;
            },
        ),
        "toggleStrike" => core.toggle_mark(|m| m.strike, |m, v| m.strike = v),
        "toggleCode" => core.toggle_mark(
            |m| m.code,
            // `code` excludes every other mark in Zotero's schema.
            |m, v| {
                *m = if v { Marks { code: true, annotation: m.annotation.clone(), inline: m.inline.clone(), ..Marks::default() } } else { Marks { code: false, ..m.clone() } }
            },
        ),
        "toggleSub" => core.toggle_mark(|m| m.script == Some(Script::Sub), |m, v| set_script(m, Script::Sub, v)),
        "toggleSup" => core.toggle_mark(|m| m.script == Some(Script::Sup), |m, v| set_script(m, Script::Sup, v)),
        "clearFormatting" => core.apply_marks(|m| *m = Marks { annotation: m.annotation.clone(), inline: m.inline.clone(), ..Marks::default() }),
        "setTextColor" => core.apply_marks(|m| m.text_color = color()),
        "setBgColor" => core.apply_marks(|m| m.bg_color = color()),
        "setLink" => set_link(core, args["href"].as_str()),
        "setBlock" => {
            let Some(kind) = block_kind(args) else { return false };
            let ids = core.selected_blocks();
            core.turn_into(&ids, kind);
        }
        "toggleBulletList" => toggle(core, BlockKind::Bullet),
        "toggleOrderedList" => toggle(core, BlockKind::Ordered { seq: None }),
        "toggleQuote" => toggle(core, BlockKind::Quote),
        "indent" => core.indent(),
        "outdent" => core.outdent(),
        "undo" => {
            core.undo();
        }
        "redo" => {
            core.redo();
        }
        "insertTable" => {
            let n = |k: &str| args[k].as_u64().unwrap_or(2).clamp(1, 50) as usize;
            let (rows, cols) = (n("rows"), n("cols"));
            let t = Table {
                col_widths: vec![Table::DEFAULT_WIDTH; cols],
                header_rows: 1,
                header_col: false,
                rows: (0..rows).map(|_| (0..cols).map(|_| TableCell::empty()).collect()).collect(),
            };
            insert_block(core, Block::new(BlockKind::Table(t), RichText::default()));
        }
        "insertMath" => {
            if args["display"].as_bool().unwrap_or(false) {
                insert_block(core, Block::new(BlockKind::Math, RichText::default()));
            } else {
                core.insert_math("");
            }
        }
        "insertHorizontalRule" => insert_block(core, Block::new(BlockKind::Divider, RichText::default())),
        "selectAll" => core.select_all(),
        // The element focuses itself.
        "focus" => {}
        _ => return false,
    }
    true
}

fn set_script(m: &mut Marks, s: Script, on: bool) {
    if on {
        m.script = Some(s);
    } else if m.script == Some(s) {
        m.script = None;
    }
}

fn toggle(core: &mut Core, kind: BlockKind) {
    let ids = core.selected_blocks();
    core.toggle_turn_into(&ids, kind);
}

/// `{type: "paragraph" | "heading1".."heading6" | "code" | "math"}`; also `{type: "heading", level}`.
fn block_kind(args: &Value) -> Option<BlockKind> {
    let ty = args["type"].as_str()?;
    Some(match ty {
        "paragraph" => BlockKind::Text,
        "code" => BlockKind::Code,
        "math" => BlockKind::Math,
        "heading" => BlockKind::Heading { level: args["level"].as_u64()?.clamp(1, 6) as u8 },
        _ => BlockKind::Heading { level: ty.strip_prefix("heading")?.parse::<u8>().ok()?.clamp(1, 6) },
    })
}

/// Atomic blocks need a paragraph after them to keep the caret reachable.
fn insert_block(core: &mut Core, b: Block) {
    let id = core.insert_block(b);
    let literal = core.block(id).is_some_and(|b| b.kind.has_text());
    if literal {
        core.sel = crate::editor::core::Selection::caret(Pos::new(id, 0));
    } else {
        let next = core.ensure_paragraph_after(id);
        core.sel = crate::editor::core::Selection::caret(Pos::new(next, 0));
    }
}

/// `href: null` removes the link. A caret inside a link edits that whole link.
fn set_link(core: &mut Core, href: Option<&str>) {
    let sel = core.sel;
    if sel.is_collapsed() {
        let p = sel.head;
        let run = core.text_of(p.block).and_then(|t| t.spans().find(|(r, m)| m.link.is_some() && r.start < p.offset && p.offset <= r.end).map(|(r, _)| r));
        let Some(run) = run else { return };
        core.sel = crate::editor::core::Selection { anchor: Pos::new(p.block, run.start), head: Pos::new(p.block, run.end) };
    }
    core.apply_marks(|m| {
        m.link = href.map(String::from);
        m.link_attrs = None;
    });
    core.sel = sel;
}

pub fn selection_state(core: &Core) -> Value {
    let color = |c: Option<ColorName>| c.map_or(Value::Null, |c| Value::String(c.0));
    let script = match core.selection_value(|m| m.script) {
        Some(Some(Script::Sub)) => json!("sub"),
        Some(Some(Script::Sup)) => json!("sup"),
        _ => Value::Null,
    };
    let head = core.sel.head.block;
    let block = match core.kind_of(head) {
        Some(BlockKind::Heading { level }) => format!("heading{level}"),
        Some(BlockKind::Code) => "code".into(),
        Some(BlockKind::Math) => "math".into(),
        Some(BlockKind::Bullet) => "bullet".into(),
        Some(BlockKind::Ordered { .. }) => "ordered".into(),
        _ if core.parent_of(head).is_some_and(|p| matches!(p.kind, BlockKind::Quote)) => "quote".into(),
        _ => "paragraph".into(),
    };
    json!({
        "marks": {
            "bold": core.selection_has(|m| m.bold),
            "italic": core.selection_has(|m| m.italic),
            "underline": core.selection_has(|m| m.underline),
            "strike": core.selection_has(|m| m.strike),
            "code": core.selection_has(|m| m.code),
            "script": script,
            "textColor": color(core.selection_value(|m| m.text_color.clone()).flatten()),
            "bgColor": color(core.selection_value(|m| m.bg_color.clone()).flatten()),
            "link": core.selection_value(|m| m.link.clone()).flatten(),
        },
        "block": block,
        "inTable": core.is_in_table(head),
        "canUndo": core.can_undo(),
        "canRedo": core.can_redo(),
        "collapsed": core.sel.is_collapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::core::Selection;
    use crate::editor::testutil::{doc, dump};

    fn select(c: &mut Core, block: usize, from: usize, to: usize) {
        let id = c.units()[block].id;
        c.sel = Selection { anchor: Pos::new(id, from), head: Pos::new(id, to) };
    }

    fn run_ok(c: &mut Core, name: &str, args: Value) {
        assert!(run(c, name, &args), "{name}");
    }

    #[test]
    fn unknown_commands_are_refused() {
        let mut c = doc("p a");
        assert!(!run(&mut c, "explode", &json!({})));
        assert!(run(&mut c, "focus", &json!({})));
    }

    #[test]
    fn inline_toggles_and_state() {
        let mut c = doc("p hello world");
        select(&mut c, 0, 0, 5);
        run_ok(&mut c, "toggleBold", json!({}));
        run_ok(&mut c, "toggleSub", json!({}));
        run_ok(&mut c, "setTextColor", json!({ "color": "#f00" }));
        let s = selection_state(&c);
        assert_eq!(s["marks"]["bold"], true);
        assert_eq!(s["marks"]["italic"], false);
        assert_eq!(s["marks"]["script"], "sub");
        assert_eq!(s["marks"]["textColor"], "#f00");
        assert_eq!(s["marks"]["bgColor"], Value::Null);
        assert_eq!(s["canUndo"], true);
        assert_eq!(s["collapsed"], false);
        // Sup replaces sub, and a mixed selection reports no colour.
        run_ok(&mut c, "toggleSup", json!({}));
        assert_eq!(selection_state(&c)["marks"]["script"], "sup");
        select(&mut c, 0, 0, 8);
        let s = selection_state(&c);
        assert_eq!(s["marks"]["bold"], false);
        assert_eq!(s["marks"]["textColor"], Value::Null);
        run_ok(&mut c, "clearFormatting", json!({}));
        assert_eq!(dump(&c), "p hello world\n");
        run_ok(&mut c, "undo", json!({}));
        assert_eq!(selection_state(&c)["canRedo"], true);
        run_ok(&mut c, "redo", json!({}));
    }

    #[test]
    fn code_excludes_other_marks_and_links_apply_to_ranges_and_whole_links() {
        let mut c = doc("p hello world");
        select(&mut c, 0, 0, 5);
        run_ok(&mut c, "toggleBold", json!({}));
        run_ok(&mut c, "toggleCode", json!({}));
        assert_eq!(dump(&c), "p <c>hello</c> world\n");
        run_ok(&mut c, "setLink", json!({ "href": "https://x.org" }));
        assert_eq!(selection_state(&c)["marks"]["link"], "https://x.org");
        // A caret inside the link re-targets the whole link.
        select(&mut c, 0, 2, 2);
        run_ok(&mut c, "setLink", json!({ "href": null }));
        assert_eq!(dump(&c), "p <c>hello</c> world\n");
        select(&mut c, 0, 6, 11);
        run_ok(&mut c, "setLink", json!({ "href": "https://y.org" }));
        select(&mut c, 0, 8, 8);
        run_ok(&mut c, "setLink", json!({ "href": "https://z.org" }));
        assert_eq!(c.text_of(c.sel.head.block).unwrap().runs.last().unwrap().marks.link.as_deref(), Some("https://z.org"));
        assert_eq!(c.sel.head.offset, 8);
    }

    #[test]
    fn block_commands() {
        let mut c = doc("p one\np two");
        select(&mut c, 0, 0, 0);
        run_ok(&mut c, "setBlock", json!({ "type": "heading2" }));
        assert_eq!(selection_state(&c)["block"], "heading2");
        run_ok(&mut c, "setBlock", json!({ "type": "code" }));
        assert_eq!(selection_state(&c)["block"], "code");
        run_ok(&mut c, "setBlock", json!({ "type": "paragraph" }));
        run_ok(&mut c, "toggleBulletList", json!({}));
        assert_eq!(selection_state(&c)["block"], "bullet");
        run_ok(&mut c, "toggleBulletList", json!({}));
        assert_eq!(dump(&c), "p one\np two\n");
        run_ok(&mut c, "toggleOrderedList", json!({}));
        assert_eq!(selection_state(&c)["block"], "ordered");
        run_ok(&mut c, "toggleOrderedList", json!({}));
        run_ok(&mut c, "toggleQuote", json!({}));
        assert_eq!(selection_state(&c)["block"], "quote");
        run_ok(&mut c, "toggleQuote", json!({}));
        assert_eq!(dump(&c), "p one\np two\n");
        assert!(!run(&mut c, "setBlock", &json!({ "type": "nonsense" })));
    }

    #[test]
    fn indent_outdent_and_inserts() {
        let mut c = doc("ul a\nul b");
        select(&mut c, 1, 0, 0);
        run_ok(&mut c, "indent", json!({}));
        assert_eq!(dump(&c), "ul a\n  ul b\n");
        run_ok(&mut c, "outdent", json!({}));
        assert_eq!(dump(&c), "ul a\nul b\n");
        let mut c = doc("p a");
        select(&mut c, 0, 1, 1);
        run_ok(&mut c, "insertTable", json!({ "rows": 2, "cols": 3 }));
        assert_eq!(selection_state(&c)["inTable"], false);
        assert!(dump(&c).starts_with("p a\ntable\n  |  |  |  |\n  |  |  |  |\n"), "{}", dump(&c));
        let mut c = doc("p a");
        select(&mut c, 0, 1, 1);
        run_ok(&mut c, "insertHorizontalRule", json!({}));
        assert_eq!(dump(&c), "p a\nhr\np \n");
        run_ok(&mut c, "insertMath", json!({ "display": true }));
        assert_eq!(selection_state(&c)["block"], "math");
        let mut c = doc("p ab");
        select(&mut c, 0, 1, 1);
        run_ok(&mut c, "insertMath", json!({ "display": false }));
        assert_eq!(c.text_of(c.sel.head.block).unwrap().text, format!("a{ATOM}b"));
        run_ok(&mut c, "selectAll", json!({}));
        assert_eq!(selection_state(&c)["collapsed"], false);
    }

    #[test]
    fn caret_toggles_apply_to_the_next_typed_text() {
        let mut c = doc("p ab");
        select(&mut c, 0, 2, 2);
        run_ok(&mut c, "toggleItalic", json!({}));
        assert_eq!(selection_state(&c)["marks"]["italic"], true);
        c.insert_text("c");
        assert_eq!(dump(&c), "p ab<i>c</i>\n");
    }
}
