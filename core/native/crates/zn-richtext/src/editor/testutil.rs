//! A compact text form of documents for tests: one block per line, two
//! spaces of indentation per nesting level.
//!
//! ```text
//! p text          h1 .. h6 text     ul text      ol text      ol5 text (starts at 5)
//! quote           code text         math text    hr
//! table           followed by deeper rows:  | a | b ;; second paragraph |
//! ```
//! `\n` in the text is a hard break. Dumps show marks as `<b>`, `<i>`, `<u>`,
//! `<s>`, `<c>` (code), `<a>` (link) tags and atoms as `⟦..⟧`.

use super::core::Core;
use crate::model::*;

pub fn doc(src: &str) -> Core {
    Core::new(parse(src))
}

pub fn parse(src: &str) -> Document {
    let lines: Vec<(usize, &str)> = src.lines().filter(|l| !l.trim().is_empty()).map(|l| (l.len() - l.trim_start().len(), l.trim_start())).collect();
    let mut i = 0;
    let blocks = parse_level(&lines, &mut i, 0);
    Document { blocks }
}

fn parse_level(lines: &[(usize, &str)], i: &mut usize, indent: usize) -> Vec<Block> {
    let mut out = vec![];
    while *i < lines.len() && lines[*i].0 >= indent {
        let (_, line) = lines[*i];
        *i += 1;
        let (head, text) = line.split_once(' ').unwrap_or((line, ""));
        let text = text.replace("\\n", "\n");
        let kind = match head {
            "p" => BlockKind::Text,
            "ul" => BlockKind::Bullet,
            "ol" => BlockKind::Ordered { seq: None },
            "code" => BlockKind::Code,
            "math" => BlockKind::Math,
            "quote" => BlockKind::Quote,
            "hr" => BlockKind::Divider,
            "table" => BlockKind::Table(parse_table(lines, i, indent + 2)),
            h if h.starts_with("ol") => BlockKind::Ordered { seq: h[2..].parse().ok() },
            h if h.starts_with('h') => BlockKind::Heading { level: h[1..].parse().unwrap() },
            h => panic!("unknown block {h}"),
        };
        let mut b = Block::new(kind, RichText::plain(text));
        b.children = parse_level(lines, i, indent + 2);
        out.push(b);
    }
    out
}

fn parse_table(lines: &[(usize, &str)], i: &mut usize, indent: usize) -> Table {
    let mut rows = vec![];
    while *i < lines.len() && lines[*i].0 >= indent && lines[*i].1.starts_with('|') {
        let cells = lines[*i].1.trim_matches('|').split('|').map(|c| {
            let blocks = c.trim().split(";;").map(|t| Block::text(t.trim())).collect();
            TableCell { blocks, ..TableCell::empty() }
        });
        rows.push(cells.collect::<Vec<_>>());
        *i += 1;
    }
    let mut t = Table { col_widths: vec![], header_rows: 0, header_col: false, rows };
    t.repair();
    t
}

pub fn dump(c: &Core) -> String {
    let mut out = String::new();
    dump_blocks(&c.doc.blocks, 0, &mut out);
    out
}

fn dump_blocks(blocks: &[Block], depth: usize, out: &mut String) {
    for b in blocks {
        let head = match &b.kind {
            BlockKind::Text => "p".to_string(),
            BlockKind::Heading { level } => format!("h{level}"),
            BlockKind::Bullet => "ul".into(),
            BlockKind::Ordered { seq: None } => "ol".into(),
            BlockKind::Ordered { seq: Some(n) } => format!("ol{n}"),
            BlockKind::Code => "code".into(),
            BlockKind::Math => "math".into(),
            BlockKind::Quote => "quote".into(),
            BlockKind::Divider => "hr".into(),
            BlockKind::Table(_) => "table".into(),
            BlockKind::Raw(_) => "raw".into(),
        };
        out.push_str(&format!("{}{head}", "  ".repeat(depth)));
        if b.kind.has_text() {
            out.push(' ');
            out.push_str(&dump_text(&b.text));
        }
        out.push('\n');
        if let BlockKind::Table(t) = &b.kind {
            for row in &t.rows {
                let cells: Vec<String> = row
                    .iter()
                    .filter(|c| !c.is_covered())
                    .map(|c| c.blocks.iter().map(|b| dump_text(&b.text)).collect::<Vec<_>>().join(" ;; "))
                    .collect();
                out.push_str(&format!("{}| {} |\n", "  ".repeat(depth + 1), cells.join(" | ")));
            }
        }
        dump_blocks(&b.children, depth + 1, out);
    }
}

pub fn dump_text(t: &RichText) -> String {
    let mut out = String::new();
    for (r, m) in t.spans() {
        let tags: Vec<(&str, bool)> = vec![("b", m.bold), ("i", m.italic), ("u", m.underline), ("s", m.strike), ("c", m.code), ("a", m.link.is_some())];
        let tags: Vec<&str> = tags.into_iter().filter(|t| t.1).map(|t| t.0).collect();
        let seg = &t.text[r];
        let body = match &m.inline {
            Some(InlineKind::Math(s)) => format!("⟦{s}⟧"),
            Some(_) => "⟦atom⟧".to_string(),
            None => seg.replace('\n', "\\n"),
        };
        for tag in &tags {
            out.push_str(&format!("<{tag}>"));
        }
        out.push_str(&body);
        for tag in tags.iter().rev() {
            out.push_str(&format!("</{tag}>"));
        }
    }
    out
}
