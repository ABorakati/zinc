use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, ClipboardItem, Context, Div, FontStyle, FontWeight, HighlightStyle, Hsla,
    ObjectFit, SharedString, StrikethroughStyle, StyledText, UnderlineStyle, div, img,
    prelude::*, px,
};
use serde_json::{Value, json};
use zn_richtext::html::{parse_note, serialize_note};
use zn_ui_state::ToastKind;
use zn_ui_theme::bidi::{BlockAlign, Dir, bidi_isolate, block_align, block_dir};
use zn_ui_theme::{ThemeTokens, icon, with_alpha};

use crate::ItemPaneView;
use crate::util::{open_external_url_in_app, parse_css_color, percent_encode_component};

// ---------------------------------------------------------------------------
// Zotero-Schema v9 Rich Note AST
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteListItem {
    pub runs: Vec<NoteInline>,
    pub dir: Option<String>,
    pub align: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteBlock {
    Heading {
        level: u8,
        runs: Vec<NoteInline>,
        dir: Option<String>,
        align: Option<String>,
    },
    Paragraph {
        runs: Vec<NoteInline>,
        dir: Option<String>,
        align: Option<String>,
    },
    BulletList {
        items: Vec<NoteListItem>,
    },
    OrderedList {
        items: Vec<NoteListItem>,
    },
    Blockquote {
        runs: Vec<NoteInline>,
        dir: Option<String>,
        align: Option<String>,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    MathBlock {
        tex: String,
    },
    Image {
        src: String,
        alt: String,
    },
    HorizontalRule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteInline {
    Text {
        text: String,
        bold: bool,
        italic: bool,
        underline: bool,
        strike: bool,
        code: bool,
        sup: bool,
        sub: bool,
        color: Option<String>,
        highlight: Option<String>,
    },
    Link {
        text: String,
        href: String,
    },
    MathInline {
        tex: String,
    },
    Citation {
        text: String,
        data_citation: Option<String>,
    },
    AnnotationBackLink {
        text: String,
        color: Option<String>,
        page_label: Option<String>,
        attachment_key: Option<String>,
        page_index: Option<usize>,
    },
}

impl NoteInline {
    pub fn plain(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            code: false,
            sup: false,
            sub: false,
            color: None,
            highlight: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    sup: bool,
    sub: bool,
    color: Option<String>,
    highlight: Option<String>,
}

// ---------------------------------------------------------------------------
// Minimal Pure-Rust HTML DOM for Zotero Note Parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum DomNode {
    Element {
        tag: String,
        attrs: Vec<(String, String)>,
        children: Vec<DomNode>,
    },
    Text(String),
}

impl DomNode {
    fn attr(&self, name: &str) -> Option<&str> {
        let DomNode::Element { attrs, .. } = self else {
            return None;
        };
        attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn text_content(&self) -> String {
        let mut out = String::new();
        self.collect_text(&mut out);
        out
    }

    fn collect_text(&self, out: &mut String) {
        match self {
            DomNode::Text(t) => out.push_str(t),
            DomNode::Element { tag, children, .. } => {
                if tag == "br" {
                    out.push('\n');
                    return;
                }
                if tag == "script" || tag == "style" {
                    return;
                }
                for c in children {
                    c.collect_text(out);
                }
            }
        }
    }
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "br" | "hr" | "img" | "input" | "meta" | "link" | "area" | "base" | "col" | "wbr"
    )
}

fn parse_html_fragment(html: &str) -> Vec<DomNode> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<(String, Vec<(String, String)>, Vec<DomNode>)> = Vec::new();
    let mut roots: Vec<DomNode> = Vec::new();

    let push_node = |node: DomNode,
                     stack: &mut Vec<(String, Vec<(String, String)>, Vec<DomNode>)>,
                     roots: &mut Vec<DomNode>| {
        if let Some((_, _, children)) = stack.last_mut() {
            children.push(node);
        } else {
            roots.push(node);
        }
    };

    while i < len {
        if bytes[i] == b'<' {
            // HTML comment <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }
            // Doctype / declaration <! ... >
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                if let Some(end) = html[i..].find('>') {
                    i += end + 1;
                } else {
                    break;
                }
                continue;
            }
            // Closing tag </tag>
            if html[i..].starts_with("</") {
                let start = i + 2;
                let mut j = start;
                while j < len && bytes[j] != b'>' {
                    j += 1;
                }
                let close_name = html[start..j].trim().to_ascii_lowercase();
                i = if j < len { j + 1 } else { len };

                if let Some(pos) = stack.iter().rposition(|(t, _, _)| t == &close_name) {
                    while stack.len() > pos {
                        let (tag, attrs, children) = stack.pop().unwrap();
                        let el = DomNode::Element {
                            tag,
                            attrs,
                            children,
                        };
                        push_node(el, &mut stack, &mut roots);
                    }
                }
                continue;
            }

            // Opening tag <tag attr="val" ...>
            let mut j = i + 1;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':') {
                j += 1;
            }
            if j == i + 1 {
                // Bare '<' in text
                push_node(DomNode::Text("<".to_owned()), &mut stack, &mut roots);
                i += 1;
                continue;
            }
            let tag = html[i + 1..j].to_ascii_lowercase();
            let mut attrs = Vec::new();
            let mut self_closing = false;

            while j < len {
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= len {
                    break;
                }
                if bytes[j] == b'>' {
                    j += 1;
                    break;
                }
                if bytes[j] == b'/' && j + 1 < len && bytes[j + 1] == b'>' {
                    self_closing = true;
                    j += 2;
                    break;
                }

                // Attribute name
                let a_start = j;
                while j < len
                    && !bytes[j].is_ascii_whitespace()
                    && bytes[j] != b'='
                    && bytes[j] != b'>'
                    && bytes[j] != b'/'
                {
                    j += 1;
                }
                if j == a_start {
                    j += 1;
                    continue;
                }
                let a_name = html[a_start..j].to_ascii_lowercase();
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let mut a_val = String::new();
                if j < len && bytes[j] == b'=' {
                    j += 1;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        j += 1;
                        let v_start = j;
                        while j < len && bytes[j] != quote {
                            j += 1;
                        }
                        a_val = decode_html_entities(&html[v_start..j]);
                        if j < len {
                            j += 1;
                        }
                    } else {
                        let v_start = j;
                        while j < len && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                            j += 1;
                        }
                        a_val = decode_html_entities(&html[v_start..j]);
                    }
                }
                attrs.push((a_name, a_val));
            }
            i = j;

            if self_closing || is_void_tag(&tag) {
                let el = DomNode::Element {
                    tag,
                    attrs,
                    children: Vec::new(),
                };
                push_node(el, &mut stack, &mut roots);
            } else {
                stack.push((tag, attrs, Vec::new()));
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let text = decode_html_entities(&html[start..i]);
            if !text.is_empty() {
                push_node(DomNode::Text(text), &mut stack, &mut roots);
            }
        }
    }

    while let Some((tag, attrs, children)) = stack.pop() {
        let el = DomNode::Element {
            tag,
            attrs,
            children,
        };
        push_node(el, &mut stack, &mut roots);
    }

    roots
}

pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_owned()),
                "lt" => Some("<".to_owned()),
                "gt" => Some(">".to_owned()),
                "quot" => Some("\"".to_owned()),
                "apos" | "#39" => Some("'".to_owned()),
                "nbsp" => Some(" ".to_owned()),
                "ndash" => Some("–".to_owned()),
                "mdash" => Some("—".to_owned()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(s) = decoded {
                out.push_str(&s);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

pub fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Parsing Zotero Note HTML -> Vec<NoteBlock>
// ---------------------------------------------------------------------------

pub fn parse_zotero_note_html(html: &str) -> Vec<NoteBlock> {
    let trimmed = html.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let nodes = parse_html_fragment(trimmed);
    let mut blocks = Vec::new();
    collect_blocks(&nodes, &mut blocks);
    blocks
}

fn has_class(el: &DomNode, needle: &str) -> bool {
    el.attr("class")
        .map(|cls| cls.split_whitespace().any(|c| c.eq_ignore_ascii_case(needle)))
        .unwrap_or(false)
}

fn parse_style_colors(style_attr: &str) -> (Option<String>, Option<String>) {
    let mut text_color = None;
    let mut bg_color = None;
    for decl in style_attr.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "color" => text_color = Some(val.to_owned()),
            "background-color" => bg_color = Some(val.to_owned()),
            "background" if !val.contains(char::is_whitespace) => bg_color = Some(val.to_owned()),
            _ => {}
        }
    }
    (text_color, bg_color)
}

fn parse_block_dir_attr(el: &DomNode) -> Option<String> {
    match el
        .attr("dir")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("rtl") => Some("rtl".to_owned()),
        Some("ltr") => Some("ltr".to_owned()),
        _ => None,
    }
}

fn parse_style_align(style_attr: &str) -> Option<String> {
    let mut align = None;
    for decl in style_attr.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("text-align") {
            match v.trim().to_ascii_lowercase().as_str() {
                "left" | "right" | "center" => align = Some(v.trim().to_ascii_lowercase()),
                _ => {}
            }
        }
    }
    align
}

fn parse_block_align_attr(el: &DomNode) -> Option<String> {
    if let Some(st) = el.attr("style") {
        if let Some(a) = parse_style_align(st) {
            return Some(a);
        }
    }
    match el
        .attr("align")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("left") => Some("left".to_owned()),
        Some("right") => Some("right".to_owned()),
        Some("center") => Some("center".to_owned()),
        _ => None,
    }
}

fn format_block_attrs(dir: Option<&str>, align: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(d) = dir
        .map(str::trim)
        .filter(|s| s.eq_ignore_ascii_case("rtl") || s.eq_ignore_ascii_case("ltr"))
    {
        out.push_str(&format!(" dir=\"{}\"", d.to_ascii_lowercase()));
    }
    if let Some(a) = align.map(str::trim).filter(|s| {
        s.eq_ignore_ascii_case("left")
            || s.eq_ignore_ascii_case("right")
            || s.eq_ignore_ascii_case("center")
    }) {
        out.push_str(&format!(" style=\"text-align: {}\"", a.to_ascii_lowercase()));
    }
    out
}

fn runs_plain_text(runs: &[NoteInline]) -> String {
    let mut out = String::new();
    for run in runs {
        match run {
            NoteInline::Text { text, .. }
            | NoteInline::Link { text, .. }
            | NoteInline::Citation { text, .. }
            | NoteInline::AnnotationBackLink { text, .. } => out.push_str(text),
            NoteInline::MathInline { tex } => out.push_str(tex),
        }
    }
    out
}

fn collect_blocks(nodes: &[DomNode], out: &mut Vec<NoteBlock>) {
    let mut pending_inline: Vec<NoteInline> = Vec::new();

    let flush_inline = |pending: &mut Vec<NoteInline>, out: &mut Vec<NoteBlock>| {
        let cleaned = normalize_inlines(std::mem::take(pending));
        if !cleaned.is_empty() {
            out.push(NoteBlock::Paragraph {
                runs: cleaned,
                dir: None,
                align: None,
            });
        }
    };

    for node in nodes {
        match node {
            DomNode::Text(t) => {
                if !t.trim().is_empty() || !pending_inline.is_empty() {
                    pending_inline.push(NoteInline::plain(t.clone()));
                }
            }
            DomNode::Element {
                tag,
                attrs: _,
                children,
            } => match tag.as_str() {
                "script" | "style" => {}
                "div" | "section" | "article" | "main" | "body" | "html" => {
                    flush_inline(&mut pending_inline, out);
                    collect_blocks(children, out);
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    flush_inline(&mut pending_inline, out);
                    let raw_lvl = tag[1..].parse::<u8>().unwrap_or(1);
                    let level = raw_lvl.clamp(1, 3);
                    let dir = parse_block_dir_attr(node);
                    let align = parse_block_align_attr(node);
                    let mut runs = Vec::new();
                    collect_inlines(children, &InlineStyle::default(), &mut runs);
                    let runs = normalize_inlines(runs);
                    if !runs.is_empty() {
                        out.push(NoteBlock::Heading {
                            level,
                            runs,
                            dir,
                            align,
                        });
                    }
                }
                "p" => {
                    flush_inline(&mut pending_inline, out);
                    // Standalone image paragraph: <p><img src="..." alt="..."></p>
                    if let Some((src, alt)) = single_image_child(children) {
                        out.push(NoteBlock::Image { src, alt });
                        continue;
                    }
                    let dir = parse_block_dir_attr(node);
                    let align = parse_block_align_attr(node);
                    let mut runs = Vec::new();
                    collect_inlines(children, &InlineStyle::default(), &mut runs);
                    let runs = normalize_inlines(runs);
                    if !runs.is_empty() {
                        out.push(NoteBlock::Paragraph { runs, dir, align });
                    }
                }
                "ul" | "ol" => {
                    flush_inline(&mut pending_inline, out);
                    let mut items = Vec::new();
                    collect_list_items(children, 0, &mut items);
                    if !items.is_empty() {
                        if tag == "ol" {
                            out.push(NoteBlock::OrderedList { items });
                        } else {
                            out.push(NoteBlock::BulletList { items });
                        }
                    }
                }
                "blockquote" => {
                    flush_inline(&mut pending_inline, out);
                    let mut dir = parse_block_dir_attr(node);
                    let mut align = parse_block_align_attr(node);
                    if dir.is_none() || align.is_none() {
                        if let Some(p_child) = children
                            .iter()
                            .find(|c| matches!(c, DomNode::Element { tag, .. } if tag == "p"))
                        {
                            if dir.is_none() {
                                dir = parse_block_dir_attr(p_child);
                            }
                            if align.is_none() {
                                align = parse_block_align_attr(p_child);
                            }
                        }
                    }
                    let mut runs = Vec::new();
                    collect_inlines(children, &InlineStyle::default(), &mut runs);
                    let runs = normalize_inlines(runs);
                    if !runs.is_empty() {
                        out.push(NoteBlock::Blockquote { runs, dir, align });
                    }
                }
                "pre" => {
                    flush_inline(&mut pending_inline, out);
                    if has_class(node, "math") {
                        let raw = node.text_content();
                        let tex = strip_math_delimiters(&raw);
                        if !tex.is_empty() {
                            out.push(NoteBlock::MathBlock { tex });
                        }
                    } else {
                        let mut lang = None;
                        let mut code = String::new();
                        if let Some(DomNode::Element {
                            tag: ctag,
                            children: ckids,
                            ..
                        }) = children
                            .iter()
                            .find(|c| matches!(c, DomNode::Element { tag, .. } if tag == "code"))
                        {
                            let _ = ctag;
                            if let Some(code_el) = children
                                .iter()
                                .find(|c| matches!(c, DomNode::Element { tag, .. } if tag == "code"))
                            {
                                if let Some(cls) = code_el.attr("class") {
                                    for token in cls.split_whitespace() {
                                        if let Some(l) = token.strip_prefix("language-") {
                                            if !l.is_empty() {
                                                lang = Some(l.to_owned());
                                            }
                                        }
                                    }
                                }
                            }
                            for ck in ckids {
                                ck.collect_text(&mut code);
                            }
                        } else {
                            code = node.text_content();
                        }
                        let cleaned = code.trim_matches('\n').to_owned();
                        out.push(NoteBlock::CodeBlock {
                            lang,
                            code: cleaned,
                        });
                    }
                }
                "table" => {
                    flush_inline(&mut pending_inline, out);
                    let (headers, rows) = parse_table(children);
                    if !headers.is_empty() || !rows.is_empty() {
                        out.push(NoteBlock::Table { headers, rows });
                    }
                }
                "img" => {
                    flush_inline(&mut pending_inline, out);
                    let src = node.attr("src").unwrap_or("").to_owned();
                    let alt = node.attr("alt").unwrap_or("").to_owned();
                    if !src.is_empty() || !alt.is_empty() {
                        out.push(NoteBlock::Image { src, alt });
                    }
                }
                "hr" => {
                    flush_inline(&mut pending_inline, out);
                    out.push(NoteBlock::HorizontalRule);
                }
                _ => {
                    collect_inlines(std::slice::from_ref(node), &InlineStyle::default(), &mut pending_inline);
                }
            },
        }
    }

    flush_inline(&mut pending_inline, out);
}

fn single_image_child(children: &[DomNode]) -> Option<(String, String)> {
    let mut found: Option<(String, String)> = None;
    for child in children {
        match child {
            DomNode::Text(t) if t.trim().is_empty() => {}
            DomNode::Element { tag, .. } if tag == "img" => {
                if found.is_some() {
                    return None;
                }
                found = Some((
                    child.attr("src").unwrap_or("").to_owned(),
                    child.attr("alt").unwrap_or("").to_owned(),
                ));
            }
            _ => return None,
        }
    }
    found
}

fn collect_list_items(nodes: &[DomNode], depth: usize, out: &mut Vec<NoteListItem>) {
    for node in nodes {
        let DomNode::Element { tag, children, .. } = node else {
            continue;
        };
        if tag != "li" {
            continue;
        }
        let mut dir = parse_block_dir_attr(node);
        let mut align = parse_block_align_attr(node);
        let mut runs = Vec::new();
        if depth > 0 {
            runs.push(NoteInline::plain("  ".repeat(depth)));
        }
        let mut nested_lists = Vec::new();
        for child in children {
            match child {
                DomNode::Element {
                    tag: ctag,
                    children: ckids,
                    ..
                } if ctag == "ul" || ctag == "ol" => {
                    nested_lists.push(ckids.as_slice());
                }
                DomNode::Element {
                    tag: ctag,
                    children: ckids,
                    ..
                } if ctag == "p" => {
                    if dir.is_none() {
                        dir = parse_block_dir_attr(child);
                    }
                    if align.is_none() {
                        align = parse_block_align_attr(child);
                    }
                    collect_inlines(ckids, &InlineStyle::default(), &mut runs);
                }
                _ => {
                    collect_inlines(std::slice::from_ref(child), &InlineStyle::default(), &mut runs);
                }
            }
        }
        let runs = normalize_inlines(runs);
        if !runs.is_empty() {
            out.push(NoteListItem { runs, dir, align });
        }
        for nl in nested_lists {
            collect_list_items(nl, depth + 1, out);
        }
    }
}

fn parse_table(nodes: &[DomNode]) -> (Vec<String>, Vec<Vec<String>>) {
    let mut trs: Vec<&DomNode> = Vec::new();
    fn gather_trs<'a>(nodes: &'a [DomNode], out: &mut Vec<&'a DomNode>) {
        for n in nodes {
            if let DomNode::Element { tag, children, .. } = n {
                if tag == "tr" {
                    out.push(n);
                } else if matches!(tag.as_str(), "thead" | "tbody" | "tfoot") {
                    gather_trs(children, out);
                }
            }
        }
    }
    gather_trs(nodes, &mut trs);

    let mut headers: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();

    for (idx, tr) in trs.iter().enumerate() {
        let DomNode::Element { children, .. } = tr else {
            continue;
        };
        let mut cells = Vec::new();
        let mut all_th = true;
        let mut any_cell = false;
        for c in children {
            if let DomNode::Element { tag, .. } = c {
                if tag == "th" || tag == "td" {
                    any_cell = true;
                    if tag != "th" {
                        all_th = false;
                    }
                    let txt = c
                        .text_content()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    cells.push(txt);
                }
            }
        }
        if !any_cell {
            continue;
        }
        if idx == 0 && all_th && headers.is_empty() {
            headers = cells;
        } else {
            rows.push(cells);
        }
    }

    (headers, rows)
}

fn strip_math_delimiters(raw: &str) -> String {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix("$$").and_then(|x| x.strip_suffix("$$")) {
        return inner.trim().to_owned();
    }
    if let Some(inner) = s.strip_prefix('$').and_then(|x| x.strip_suffix('$')) {
        return inner.trim().to_owned();
    }
    s.to_owned()
}

fn parse_annotation_attrs(
    raw_attr: &str,
) -> (Option<String>, Option<String>, Option<String>, Option<usize>) {
    let decoded = percent_decode(raw_attr);
    let Ok(val) = serde_json::from_str::<Value>(&decoded) else {
        return (None, None, None, None);
    };
    let color = val
        .get("color")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let page_label = val
        .get("pageLabel")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let attachment_key = val
        .get("attachmentKey")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            val.get("attachmentURI")
                .and_then(Value::as_str)
                .and_then(|uri| uri.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    let page_index = val
        .get("position")
        .and_then(|p| p.get("pageIndex"))
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    (color, page_label, attachment_key, page_index)
}

fn collect_inlines(nodes: &[DomNode], style: &InlineStyle, out: &mut Vec<NoteInline>) {
    for node in nodes {
        match node {
            DomNode::Text(t) => {
                if !t.is_empty() {
                    out.push(NoteInline::Text {
                        text: t.clone(),
                        bold: style.bold,
                        italic: style.italic,
                        underline: style.underline,
                        strike: style.strike,
                        code: style.code,
                        sup: style.sup,
                        sub: style.sub,
                        color: style.color.clone(),
                        highlight: style.highlight.clone(),
                    });
                }
            }
            DomNode::Element {
                tag,
                attrs: _,
                children,
            } => match tag.as_str() {
                "script" | "style" => {}
                "br" => {
                    out.push(NoteInline::Text {
                        text: "\n".to_owned(),
                        bold: style.bold,
                        italic: style.italic,
                        underline: style.underline,
                        strike: style.strike,
                        code: style.code,
                        sup: style.sup,
                        sub: style.sub,
                        color: style.color.clone(),
                        highlight: style.highlight.clone(),
                    });
                }
                "strong" | "b" => {
                    let mut next = style.clone();
                    next.bold = true;
                    collect_inlines(children, &next, out);
                }
                "em" | "i" => {
                    let mut next = style.clone();
                    next.italic = true;
                    collect_inlines(children, &next, out);
                }
                "u" => {
                    let mut next = style.clone();
                    next.underline = true;
                    collect_inlines(children, &next, out);
                }
                "s" | "del" | "strike" => {
                    let mut next = style.clone();
                    next.strike = true;
                    collect_inlines(children, &next, out);
                }
                "code" => {
                    let mut next = style.clone();
                    next.code = true;
                    collect_inlines(children, &next, out);
                }
                "sup" => {
                    let mut next = style.clone();
                    next.sup = true;
                    collect_inlines(children, &next, out);
                }
                "sub" => {
                    let mut next = style.clone();
                    next.sub = true;
                    collect_inlines(children, &next, out);
                }
                "a" => {
                    let href = node.attr("href").unwrap_or("").trim().to_owned();
                    let text = node.text_content();
                    if !href.is_empty() && !href.to_ascii_lowercase().starts_with("javascript:") {
                        out.push(NoteInline::Link {
                            text: if text.is_empty() { href.clone() } else { text },
                            href,
                        });
                    } else if !text.is_empty() {
                        out.push(NoteInline::plain(text));
                    }
                }
                "span" | "mark" => {
                    // 1. Zotero PDF annotation back-link
                    if let Some(raw_annot) = node.attr("data-annotation") {
                        let text = node.text_content();
                        let (color, page_label, attachment_key, page_index) =
                            parse_annotation_attrs(raw_annot);
                        out.push(NoteInline::AnnotationBackLink {
                            text,
                            color,
                            page_label,
                            attachment_key,
                            page_index,
                        });
                        continue;
                    }
                    // 2. Zotero citation pill
                    if has_class(node, "citation") || node.attr("data-citation").is_some() {
                        let text = node.text_content();
                        let data_citation = node.attr("data-citation").map(percent_decode);
                        out.push(NoteInline::Citation {
                            text: if text.trim().is_empty() {
                                "(citation)".to_owned()
                            } else {
                                text
                            },
                            data_citation,
                        });
                        continue;
                    }
                    // 3. Inline LaTeX math
                    if has_class(node, "math") {
                        let tex = strip_math_delimiters(&node.text_content());
                        if !tex.is_empty() {
                            out.push(NoteInline::MathInline { tex });
                        }
                        continue;
                    }
                    // 4. Styled text / highlight span
                    let mut next = style.clone();
                    if tag == "mark" && next.highlight.is_none() {
                        next.highlight = Some("#ffd400".to_owned());
                    }
                    if let Some(st) = node.attr("style") {
                        let (tc, bg) = parse_style_colors(st);
                        if tc.is_some() {
                            next.color = tc;
                        }
                        if bg.is_some() {
                            next.highlight = bg;
                        }
                    }
                    collect_inlines(children, &next, out);
                }
                "p" => {
                    if !out.is_empty() {
                        out.push(NoteInline::plain("\n"));
                    }
                    collect_inlines(children, style, out);
                }
                _ => {
                    collect_inlines(children, style, out);
                }
            },
        }
    }
}

fn normalize_inlines(runs: Vec<NoteInline>) -> Vec<NoteInline> {
    let mut merged: Vec<NoteInline> = Vec::with_capacity(runs.len());
    for r in runs {
        match (&mut merged.last_mut(), &r) {
            (
                Some(NoteInline::Text {
                    text: prev_t,
                    bold: pb,
                    italic: pi,
                    underline: pu,
                    strike: ps,
                    code: pc,
                    sup: psup,
                    sub: psub,
                    color: pcol,
                    highlight: phl,
                }),
                NoteInline::Text {
                    text: cur_t,
                    bold: cb,
                    italic: ci,
                    underline: cu,
                    strike: cs,
                    code: cc,
                    sup: csup,
                    sub: csub,
                    color: ccol,
                    highlight: chl,
                },
            ) if pb == cb
                && pi == ci
                && pu == cu
                && ps == cs
                && pc == cc
                && psup == csup
                && psub == csub
                && pcol == ccol
                && phl == chl =>
            {
                prev_t.push_str(cur_t);
            }
            _ => merged.push(r),
        }
    }
    // Drop leading/trailing whitespace-only text runs
    while matches!(merged.first(), Some(NoteInline::Text { text, .. }) if text.trim().is_empty()) {
        merged.remove(0);
    }
    while matches!(merged.last(), Some(NoteInline::Text { text, .. }) if text.trim().is_empty()) {
        merged.pop();
    }
    merged
}

// ---------------------------------------------------------------------------
// Serializing Vec<NoteBlock> -> Zotero Schema v9 HTML
// ---------------------------------------------------------------------------

pub fn serialize_zotero_note_html(blocks: &[NoteBlock]) -> String {
    let mut inner = String::new();
    for block in blocks {
        match block {
            NoteBlock::Heading {
                level,
                runs,
                dir,
                align,
            } => {
                let lvl = (*level).clamp(1, 3);
                let attrs = format_block_attrs(dir.as_deref(), align.as_deref());
                inner.push_str(&format!("<h{lvl}{attrs}>"));
                serialize_inlines(runs, &mut inner);
                inner.push_str(&format!("</h{lvl}>"));
            }
            NoteBlock::Paragraph { runs, dir, align } => {
                let attrs = format_block_attrs(dir.as_deref(), align.as_deref());
                inner.push_str(&format!("<p{attrs}>"));
                serialize_inlines(runs, &mut inner);
                inner.push_str("</p>");
            }
            NoteBlock::BulletList { items } => {
                inner.push_str("<ul>");
                for item in items {
                    let attrs = format_block_attrs(item.dir.as_deref(), item.align.as_deref());
                    inner.push_str(&format!("<li{attrs}>"));
                    serialize_inlines(&item.runs, &mut inner);
                    inner.push_str("</li>");
                }
                inner.push_str("</ul>");
            }
            NoteBlock::OrderedList { items } => {
                inner.push_str("<ol>");
                for item in items {
                    let attrs = format_block_attrs(item.dir.as_deref(), item.align.as_deref());
                    inner.push_str(&format!("<li{attrs}>"));
                    serialize_inlines(&item.runs, &mut inner);
                    inner.push_str("</li>");
                }
                inner.push_str("</ol>");
            }
            NoteBlock::Blockquote { runs, dir, align } => {
                let attrs = format_block_attrs(dir.as_deref(), align.as_deref());
                inner.push_str(&format!("<blockquote{attrs}><p>"));
                serialize_inlines(runs, &mut inner);
                inner.push_str("</p></blockquote>");
            }
            NoteBlock::CodeBlock { lang, code } => {
                if let Some(l) = lang.as_deref().filter(|s| !s.is_empty()) {
                    inner.push_str(&format!(
                        "<pre><code class=\"language-{}\">{}</code></pre>",
                        html_escape(l),
                        html_escape(code)
                    ));
                } else {
                    inner.push_str(&format!("<pre><code>{}</code></pre>", html_escape(code)));
                }
            }
            NoteBlock::Table { headers, rows } => {
                inner.push_str("<table>");
                if !headers.is_empty() {
                    inner.push_str("<thead><tr>");
                    for h in headers {
                        inner.push_str(&format!("<th>{}</th>", html_escape(h)));
                    }
                    inner.push_str("</tr></thead>");
                }
                inner.push_str("<tbody>");
                for row in rows {
                    inner.push_str("<tr>");
                    for cell in row {
                        inner.push_str(&format!("<td>{}</td>", html_escape(cell)));
                    }
                    inner.push_str("</tr>");
                }
                inner.push_str("</tbody></table>");
            }
            NoteBlock::MathBlock { tex } => {
                inner.push_str(&format!("<pre class=\"math\">$${}$$</pre>", html_escape(tex)));
            }
            NoteBlock::Image { src, alt } => {
                inner.push_str(&format!(
                    "<p><img src=\"{}\" alt=\"{}\"></p>",
                    html_escape(src),
                    html_escape(alt)
                ));
            }
            NoteBlock::HorizontalRule => {
                inner.push_str("<hr>");
            }
        }
    }
    format!("<div data-schema-version=\"9\">{inner}</div>")
}

fn serialize_inlines(runs: &[NoteInline], out: &mut String) {
    for run in runs {
        match run {
            NoteInline::Text {
                text,
                bold,
                italic,
                underline,
                strike,
                code,
                sup,
                sub,
                color,
                highlight,
            } => {
                let mut html = html_escape(text).replace('\n', "<br>");
                if *code {
                    html = format!("<code>{html}</code>");
                }
                if *sub {
                    html = format!("<sub>{html}</sub>");
                }
                if *sup {
                    html = format!("<sup>{html}</sup>");
                }
                if *strike {
                    html = format!("<s>{html}</s>");
                }
                if *underline {
                    html = format!("<u>{html}</u>");
                }
                if *italic {
                    html = format!("<em>{html}</em>");
                }
                if *bold {
                    html = format!("<strong>{html}</strong>");
                }
                let mut styles = Vec::new();
                if let Some(c) = color.as_deref().filter(|s| !s.is_empty()) {
                    styles.push(format!("color: {c}"));
                }
                if let Some(bg) = highlight.as_deref().filter(|s| !s.is_empty()) {
                    styles.push(format!("background-color: {bg}"));
                }
                if !styles.is_empty() {
                    html = format!(
                        "<span style=\"{}\">{html}</span>",
                        html_escape(&styles.join("; "))
                    );
                }
                out.push_str(&html);
            }
            NoteInline::Link { text, href } => {
                out.push_str(&format!(
                    "<a href=\"{}\">{}</a>",
                    html_escape(href),
                    html_escape(text)
                ));
            }
            NoteInline::MathInline { tex } => {
                out.push_str(&format!("<span class=\"math\">${}$</span>", html_escape(tex)));
            }
            NoteInline::Citation {
                text,
                data_citation,
            } => {
                if let Some(dc) = data_citation.as_deref().filter(|s| !s.is_empty()) {
                    let encoded = percent_encode_component(dc);
                    out.push_str(&format!(
                        "<span class=\"citation\" data-citation=\"{}\">{}</span>",
                        html_escape(&encoded),
                        html_escape(text)
                    ));
                } else {
                    out.push_str(&format!(
                        "<span class=\"citation\">{}</span>",
                        html_escape(text)
                    ));
                }
            }
            NoteInline::AnnotationBackLink {
                text,
                color,
                page_label,
                attachment_key,
                page_index,
            } => {
                let mut obj = serde_json::Map::new();
                if let Some(ak) = attachment_key.as_deref().filter(|s| !s.is_empty()) {
                    obj.insert(
                        "attachmentURI".into(),
                        json!(format!("http://zotero.org/users/local/0/items/{ak}")),
                    );
                    obj.insert("attachmentKey".into(), json!(ak));
                }
                if let Some(pl) = page_label.as_deref().filter(|s| !s.is_empty()) {
                    obj.insert("pageLabel".into(), json!(pl));
                }
                if let Some(pi) = page_index {
                    obj.insert("position".into(), json!({ "pageIndex": pi }));
                }
                if let Some(c) = color.as_deref().filter(|s| !s.is_empty()) {
                    obj.insert("color".into(), json!(c));
                }
                let json_str = Value::Object(obj).to_string();
                let encoded = percent_encode_component(&json_str);
                out.push_str(&format!(
                    "<span class=\"highlight\" data-annotation=\"{}\">{}</span>",
                    html_escape(&encoded),
                    html_escape(text)
                ));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unified Source Parser (Zotero HTML OR Markdown + Inline Zotero Spans)
// ---------------------------------------------------------------------------

/// The note as Zotero's note editor would save it, or `None` when it cannot read it.
fn normalized_note(html: &str) -> Option<String> {
    let (doc, meta) = parse_note(html).ok()?;
    Some(serialize_note(&doc, &meta))
}

/// What a source box shows for a stored note: Markdown when converting that back gives the same
/// note, otherwise the note's own HTML. The flag says it is HTML.
pub fn note_editable_source(html: &str) -> (String, bool) {
    let markdown = zn_notes::html_to_markdown(html);
    let back = serialize_zotero_note_html(&parse_note_source(&markdown));
    match (normalized_note(html), normalized_note(&back)) {
        (Some(stored), Some(converted)) if stored == converted => (markdown, false),
        _ => (html.trim().to_owned(), true),
    }
}

/// True when Markdown cannot carry everything in the note (images, citations, annotations,
/// colours, nested lists and so on).
pub fn is_rich_zotero_html(html: &str) -> bool {
    note_editable_source(html).1
}

/// The HTML to store for what a source box holds. HTML goes through the reader and writer of
/// Zotero's note editor, which keep images, citations and list nesting; Markdown is converted.
pub fn note_html_from_source(source: &str, is_html: bool) -> String {
    let source = source.trim();
    if is_html || looks_like_block_html(source) {
        normalized_note(source).unwrap_or_else(|| source.to_owned())
    } else {
        serialize_zotero_note_html(&parse_note_source(source))
    }
}

/// True for a note written by a newer note editor, which saving here could cut down.
pub(crate) fn is_newer_note(html: &str) -> bool {
    parse_note(html).is_ok_and(|(_, meta)| meta.is_newer_than_editor())
}

fn looks_like_block_html(source: &str) -> bool {
    [
        "<div", "<p>", "<p ", "<h1", "<h2", "<h3", "<ul", "<ol", "<table", "<blockquote", "<pre",
    ]
    .iter()
    .any(|tag| {
        source
            .get(..tag.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(tag))
    })
}

/// Parses either Zotero HTML or Markdown (with inline HTML/Zotero tags) into `Vec<NoteBlock>`.
pub fn parse_note_source(source: &str) -> Vec<NoteBlock> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if looks_like_block_html(trimmed) {
        return parse_zotero_note_html(trimmed);
    }

    parse_markdown_with_inline_html(trimmed)
}

fn parse_markdown_with_inline_html(src: &str) -> Vec<NoteBlock> {
    let lines: Vec<&str> = src.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let raw = lines[i].trim_end();
        let s = raw.trim();
        if s.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block ```lang
        if let Some(after) = s.strip_prefix("```") {
            let lang_str = after.trim();
            let lang = if lang_str.is_empty() {
                None
            } else {
                Some(lang_str.to_owned())
            };
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            blocks.push(NoteBlock::CodeBlock {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // Display math block $$...$$
        if let Some(after) = s.strip_prefix("$$") {
            if let Some(inline_tex) = after.strip_suffix("$$") {
                if !inline_tex.trim().is_empty() {
                    blocks.push(NoteBlock::MathBlock {
                        tex: inline_tex.trim().to_owned(),
                    });
                    i += 1;
                    continue;
                }
            }
            let mut math_lines = Vec::new();
            if !after.trim().is_empty() {
                math_lines.push(after.trim());
            }
            i += 1;
            while i < lines.len() && !lines[i].trim().ends_with("$$") {
                math_lines.push(lines[i].trim());
                i += 1;
            }
            if i < lines.len() {
                let tail = lines[i].trim().trim_end_matches("$$").trim();
                if !tail.is_empty() {
                    math_lines.push(tail);
                }
                i += 1;
            }
            blocks.push(NoteBlock::MathBlock {
                tex: math_lines.join("\n"),
            });
            continue;
        }

        // Horizontal rule
        if s == "---" || s == "***" || s == "___" {
            blocks.push(NoteBlock::HorizontalRule);
            i += 1;
            continue;
        }

        // GFM Table
        if s.starts_with('|') && s.ends_with('|') && i + 1 < lines.len() {
            let sep = lines[i + 1].trim();
            if sep.starts_with('|') && sep.contains("---") {
                let headers = split_md_table_row(s);
                i += 2;
                let mut rows = Vec::new();
                while i < lines.len() {
                    let rline = lines[i].trim();
                    if rline.starts_with('|') && rline.ends_with('|') {
                        rows.push(split_md_table_row(rline));
                        i += 1;
                    } else {
                        break;
                    }
                }
                blocks.push(NoteBlock::Table { headers, rows });
                continue;
            }
        }

        // Standalone image ![alt](src)
        if let Some(after) = s.strip_prefix("![") {
            if let Some((alt, rest)) = after.split_once("](") {
                if let Some(src_url) = rest.strip_suffix(')') {
                    blocks.push(NoteBlock::Image {
                        src: src_url.trim().to_owned(),
                        alt: alt.trim().to_owned(),
                    });
                    i += 1;
                    continue;
                }
            }
        }

        // Headings
        if let Some(rest) = s.strip_prefix("### ") {
            blocks.push(NoteBlock::Heading {
                level: 3,
                runs: parse_inline_source(rest),
                dir: None,
                align: None,
            });
            i += 1;
            continue;
        }
        if let Some(rest) = s.strip_prefix("## ") {
            blocks.push(NoteBlock::Heading {
                level: 2,
                runs: parse_inline_source(rest),
                dir: None,
                align: None,
            });
            i += 1;
            continue;
        }
        if let Some(rest) = s.strip_prefix("# ") {
            blocks.push(NoteBlock::Heading {
                level: 1,
                runs: parse_inline_source(rest),
                dir: None,
                align: None,
            });
            i += 1;
            continue;
        }

        // Blockquote
        if s.starts_with("> ") || s == ">" {
            let mut q_lines = Vec::new();
            while i < lines.len() {
                let l = lines[i].trim();
                if let Some(rest) = l.strip_prefix("> ") {
                    q_lines.push(rest);
                    i += 1;
                } else if l == ">" {
                    q_lines.push("");
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(NoteBlock::Blockquote {
                runs: parse_inline_source(&q_lines.join("\n")),
                dir: None,
                align: None,
            });
            continue;
        }

        // Bullet list
        if s.starts_with("- ") || s.starts_with("* ") {
            let mut items = Vec::new();
            while i < lines.len() {
                let l = lines[i].trim();
                if let Some(rest) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
                    items.push(NoteListItem {
                        runs: parse_inline_source(rest),
                        dir: None,
                        align: None,
                    });
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(NoteBlock::BulletList { items });
            continue;
        }

        // Ordered list (e.g. `1. item`)
        if strip_ordered_prefix(s).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                let l = lines[i].trim();
                if let Some(rest) = strip_ordered_prefix(l) {
                    items.push(NoteListItem {
                        runs: parse_inline_source(rest),
                        dir: None,
                        align: None,
                    });
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(NoteBlock::OrderedList { items });
            continue;
        }

        // Paragraph
        blocks.push(NoteBlock::Paragraph {
            runs: parse_inline_source(s),
            dir: None,
            align: None,
        });
        i += 1;
    }

    blocks
}

fn split_md_table_row(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    inner.split('|').map(|c| c.trim().to_owned()).collect()
}

fn strip_ordered_prefix(line: &str) -> Option<&str> {
    let dot = line.find(". ")?;
    if dot > 0 && line[..dot].chars().all(|c| c.is_ascii_digit()) {
        Some(&line[dot + 2..])
    } else {
        None
    }
}

/// Parses inline Markdown (`**bold**`, `*italic*`, `~~strike~~`, `` `code` ``, `$math$`,
/// `[text](href)`, `[@citekey]`) AND embedded inline HTML (`<u>`, `<span>`, `<mark>`, etc.).
fn parse_inline_source(src: &str) -> Vec<NoteInline> {
    let mut out = Vec::new();
    let mut rest = src;

    while !rest.is_empty() {
        // Inline HTML element (`<u>...</u>`, `<span ...>...</span>`, `<mark ...>...</mark>`, `<sup>`, `<sub>`)
        if rest.starts_with('<') {
            if let Some((consumed, mut html_runs)) = try_consume_inline_html(rest) {
                out.append(&mut html_runs);
                rest = &rest[consumed..];
                continue;
            }
        }
        // **bold**
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                if end > 0 {
                    out.push(NoteInline::Text {
                        text: after[..end].to_owned(),
                        bold: true,
                        italic: false,
                        underline: false,
                        strike: false,
                        code: false,
                        sup: false,
                        sub: false,
                        color: None,
                        highlight: None,
                    });
                    rest = &after[end + 2..];
                    continue;
                }
            }
        }
        // ~~strike~~
        if let Some(after) = rest.strip_prefix("~~") {
            if let Some(end) = after.find("~~") {
                if end > 0 {
                    out.push(NoteInline::Text {
                        text: after[..end].to_owned(),
                        bold: false,
                        italic: false,
                        underline: false,
                        strike: true,
                        code: false,
                        sup: false,
                        sub: false,
                        color: None,
                        highlight: None,
                    });
                    rest = &after[end + 2..];
                    continue;
                }
            }
        }
        // `code`
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                if end > 0 {
                    out.push(NoteInline::Text {
                        text: after[..end].to_owned(),
                        bold: false,
                        italic: false,
                        underline: false,
                        strike: false,
                        code: true,
                        sup: false,
                        sub: false,
                        color: None,
                        highlight: None,
                    });
                    rest = &after[end + 1..];
                    continue;
                }
            }
        }
        // *italic*
        if let Some(after) = rest.strip_prefix('*') {
            if !after.starts_with('*') {
                if let Some(end) = after.find('*') {
                    if end > 0 {
                        out.push(NoteInline::Text {
                            text: after[..end].to_owned(),
                            bold: false,
                            italic: true,
                            underline: false,
                            strike: false,
                            code: false,
                            sup: false,
                            sub: false,
                            color: None,
                            highlight: None,
                        });
                        rest = &after[end + 1..];
                        continue;
                    }
                }
            }
        }
        // $math$
        if let Some(after) = rest.strip_prefix('$') {
            if !after.starts_with('$') {
                if let Some(end) = after.find('$') {
                    if end > 0 {
                        out.push(NoteInline::MathInline {
                            tex: after[..end].trim().to_owned(),
                        });
                        rest = &after[end + 1..];
                        continue;
                    }
                }
            }
        }
        // [@citekey]
        if let Some(after) = rest.strip_prefix("[@") {
            if let Some(end) = after.find(']') {
                if end > 0 {
                    let cite_key = &after[..end];
                    out.push(NoteInline::Citation {
                        text: format!("({cite_key})"),
                        data_citation: Some(
                            json!({ "citationItems": [{ "id": cite_key }] }).to_string(),
                        ),
                    });
                    rest = &after[end + 1..];
                    continue;
                }
            }
        }
        // [label](href)
        if let Some(after) = rest.strip_prefix('[') {
            if let Some(mid) = after.find("](") {
                let label = &after[..mid];
                let after_mid = &after[mid + 2..];
                if let Some(end) = after_mid.find(')') {
                    let href = after_mid[..end].trim();
                    if !href.is_empty() && !href.to_ascii_lowercase().starts_with("javascript:") {
                        out.push(NoteInline::Link {
                            text: if label.is_empty() {
                                href.to_owned()
                            } else {
                                label.to_owned()
                            },
                            href: href.to_owned(),
                        });
                        rest = &after_mid[end + 1..];
                        continue;
                    }
                }
            }
        }

        let ch = rest.chars().next().unwrap();
        out.push(NoteInline::plain(ch.to_string()));
        rest = &rest[ch.len_utf8()..];
    }

    normalize_inlines(out)
}

fn try_consume_inline_html(input: &str) -> Option<(usize, Vec<NoteInline>)> {
    let tag_end = input.find('>')?;
    let head = &input[1..tag_end];
    let tag_name = head
        .split_whitespace()
        .next()?
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if !matches!(
        tag_name.as_str(),
        "u" | "s" | "del" | "strong" | "b" | "em" | "i" | "sup" | "sub" | "span" | "mark" | "a" | "code"
    ) {
        return None;
    }
    let close_pat = format!("</{tag_name}>");
    let lower = input.to_ascii_lowercase();
    let close_pos = lower[tag_end + 1..].find(&close_pat)?;
    let total_len = tag_end + 1 + close_pos + close_pat.len();
    let snippet = &input[..total_len];
    let dom = parse_html_fragment(snippet);
    let mut runs = Vec::new();
    collect_inlines(&dom, &InlineStyle::default(), &mut runs);
    Some((total_len, runs))
}

// ---------------------------------------------------------------------------
// GPUI Rich Note Block Renderer
// ---------------------------------------------------------------------------

pub fn render_rich_note_blocks(
    blocks: &[NoteBlock],
    parent_item_key: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    if blocks.is_empty() {
        return div()
            .text_size(px(13. * theme.scale))
            .italic()
            .text_color(theme.muted_foreground)
            .child("Empty note");
    }

    let mut root = div().flex().flex_col().w_full().gap(px(8.));

    for (b_idx, block) in blocks.iter().enumerate() {
        match block {
            NoteBlock::Heading {
                level,
                runs,
                dir,
                align,
            } => {
                let (sz, lh) = match level {
                    1 => (18.0, 24.0),
                    2 => (15.5, 21.0),
                    _ => (14.0, 19.0),
                };
                let plain = runs_plain_text(runs);
                let resolved_dir = block_dir(dir.as_deref(), &plain);
                let resolved_align = block_align(align.as_deref(), resolved_dir);
                root = root.child(
                    div()
                        .w_full()
                        .pt(px(2.))
                        .when(*level == 1, |d| d.font_family(theme.font_title.clone()))
                        .text_size(px(sz * theme.scale))
                        .line_height(px(lh * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                        .child(render_inline_runs(
                            runs,
                            parent_item_key,
                            b_idx,
                            sz,
                            resolved_dir,
                            resolved_align,
                            theme,
                            cx,
                        )),
                );
            }
            NoteBlock::Paragraph { runs, dir, align } => {
                let plain = runs_plain_text(runs);
                let resolved_dir = block_dir(dir.as_deref(), &plain);
                let resolved_align = block_align(align.as_deref(), resolved_dir);
                root = root.child(
                    div()
                        .w_full()
                        .text_size(px(13. * theme.scale))
                        .line_height(px(19.5 * theme.scale))
                        .text_color(theme.foreground)
                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                        .child(render_inline_runs(
                            runs,
                            parent_item_key,
                            b_idx,
                            13.0,
                            resolved_dir,
                            resolved_align,
                            theme,
                            cx,
                        )),
                );
            }
            NoteBlock::BulletList { items } => {
                let mut list = div().flex().flex_col().w_full().gap(px(3.)).pl(px(4.));
                for (i_idx, item) in items.iter().enumerate() {
                    let plain = runs_plain_text(&item.runs);
                    let resolved_dir = block_dir(item.dir.as_deref(), &plain);
                    let resolved_align = block_align(item.align.as_deref(), resolved_dir);
                    let is_rtl_item = resolved_dir == Dir::Rtl;
                    list = list.child(
                        div()
                            .flex()
                            .items_start()
                            .w_full()
                            .gap(px(6.))
                            .when(is_rtl_item, |d| d.flex_row_reverse())
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(14.))
                                    .text_size(px(13. * theme.scale))
                                    .line_height(px(19. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .when(is_rtl_item, |d| d.text_right())
                                    .child("•"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13. * theme.scale))
                                    .line_height(px(19. * theme.scale))
                                    .text_color(theme.foreground)
                                    .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                                    .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                                    .child(render_inline_runs(
                                        &item.runs,
                                        parent_item_key,
                                        b_idx * 100 + i_idx,
                                        13.0,
                                        resolved_dir,
                                        resolved_align,
                                        theme,
                                        cx,
                                    )),
                            ),
                    );
                }
                root = root.child(list);
            }
            NoteBlock::OrderedList { items } => {
                let mut list = div().flex().flex_col().w_full().gap(px(3.)).pl(px(4.));
                for (i_idx, item) in items.iter().enumerate() {
                    let plain = runs_plain_text(&item.runs);
                    let resolved_dir = block_dir(item.dir.as_deref(), &plain);
                    let resolved_align = block_align(item.align.as_deref(), resolved_dir);
                    let is_rtl_item = resolved_dir == Dir::Rtl;
                    list = list.child(
                        div()
                            .flex()
                            .items_start()
                            .w_full()
                            .gap(px(6.))
                            .when(is_rtl_item, |d| d.flex_row_reverse())
                            .child(
                                div()
                                    .flex_none()
                                    .min_w(px(18.))
                                    .text_size(px(12.5 * theme.scale))
                                    .line_height(px(19. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .when(is_rtl_item, |d| d.text_right())
                                    .child(format!("{}.", i_idx + 1)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13. * theme.scale))
                                    .line_height(px(19. * theme.scale))
                                    .text_color(theme.foreground)
                                    .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                                    .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                                    .child(render_inline_runs(
                                        &item.runs,
                                        parent_item_key,
                                        b_idx * 100 + i_idx,
                                        13.0,
                                        resolved_dir,
                                        resolved_align,
                                        theme,
                                        cx,
                                    )),
                            ),
                    );
                }
                root = root.child(list);
            }
            NoteBlock::Blockquote { runs, dir, align } => {
                let plain = runs_plain_text(runs);
                let resolved_dir = block_dir(dir.as_deref(), &plain);
                let resolved_align = block_align(align.as_deref(), resolved_dir);
                let is_rtl_quote = resolved_dir == Dir::Rtl;
                root = root.child(
                    div()
                        .w_full()
                        .bg(with_alpha(theme.primary_soft, 0.55))
                        .border_color(theme.primary_line)
                        .when(is_rtl_quote, |d| {
                            d.rounded_l(px(6.))
                                .border_r_2()
                                .pr(px(10.))
                                .pl(px(8.))
                        })
                        .when(!is_rtl_quote, |d| {
                            d.rounded_r(px(6.))
                                .border_l_2()
                                .pl(px(10.))
                                .pr(px(8.))
                        })
                        .py(px(6.))
                        .text_size(px(13. * theme.scale))
                        .line_height(px(19. * theme.scale))
                        .italic()
                        .text_color(theme.secondary_foreground)
                        .when(resolved_align == BlockAlign::Right, |d| d.text_right())
                        .when(resolved_align == BlockAlign::Center, |d| d.text_center())
                        .child(render_inline_runs(
                            runs,
                            parent_item_key,
                            b_idx,
                            13.0,
                            resolved_dir,
                            resolved_align,
                            theme,
                            cx,
                        )),
                );
            }
            NoteBlock::CodeBlock { lang, code } => {
                let mut card = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(6.))
                    .bg(theme.muted)
                    .border_1()
                    .border_color(theme.border_soft)
                    .overflow_hidden();
                if let Some(l) = lang.as_deref().filter(|s| !s.is_empty()) {
                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(10.))
                            .py(px(3.))
                            .border_b_1()
                            .border_color(theme.border_soft)
                            .bg(with_alpha(theme.foreground, 0.03))
                            .child(
                                div()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(10. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(l.to_owned()),
                            ),
                    );
                }
                card = card.child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .font_family(theme.font_mono.clone())
                        .text_size(px(12. * theme.scale))
                        .line_height(px(17. * theme.scale))
                        .text_color(theme.foreground)
                        .child(code.clone()),
                );
                root = root.child(card);
            }
            NoteBlock::Table { headers, rows } => {
                let mut table = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden();

                if !headers.is_empty() {
                    let mut hrow = div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .bg(theme.muted)
                        .border_b_1()
                        .border_color(theme.border);
                    for (ci, h) in headers.iter().enumerate() {
                        hrow = hrow.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .when(ci > 0, |d| d.border_l_1().border_color(theme.border))
                                .px(px(8.))
                                .py(px(5.))
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(h.clone()),
                        );
                    }
                    table = table.child(hrow);
                }

                for (ri, row) in rows.iter().enumerate() {
                    let row_bg = if ri % 2 == 1 {
                        with_alpha(theme.muted, 0.4)
                    } else {
                        theme.background
                    };
                    let mut rdiv = div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .bg(row_bg)
                        .when(ri > 0, |d| d.border_t_1().border_color(theme.border_soft));
                    for (ci, cell) in row.iter().enumerate() {
                        rdiv = rdiv.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .when(ci > 0, |d| d.border_l_1().border_color(theme.border_soft))
                                .px(px(8.))
                                .py(px(5.))
                                .text_size(px(12. * theme.scale))
                                .line_height(px(17. * theme.scale))
                                .text_color(theme.foreground)
                                .child(cell.clone()),
                        );
                    }
                    table = table.child(rdiv);
                }

                root = root.child(table);
            }
            NoteBlock::MathBlock { tex } => {
                root = root.child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(4.))
                        .rounded(px(6.))
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .px(px(12.))
                        .py(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(icon("sigma", 11., theme.primary_deep))
                                .child(
                                    div()
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                        .child("MATH"),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .font_family(theme.font_mono.clone())
                                .text_size(px(12.5 * theme.scale))
                                .line_height(px(18. * theme.scale))
                                .text_color(theme.foreground)
                                .child(tex.clone()),
                        ),
                );
            }
            NoteBlock::Image { src, alt } => {
                let local_path = PathBuf::from(src);
                let caption = if !alt.trim().is_empty() {
                    alt.clone()
                } else {
                    "Embedded image".to_owned()
                };
                #[cfg(not(target_arch = "wasm32"))]
                let has_local_file = !src.is_empty() && local_path.is_file();
                #[cfg(target_arch = "wasm32")]
                let has_local_file = false;
                if has_local_file {
                    root = root.child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .gap(px(4.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.card)
                            .p(px(6.))
                            .child(
                                img(local_path)
                                    .w_full()
                                    .max_h(px(180.))
                                    .rounded(px(4.))
                                    .object_fit(ObjectFit::Contain),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(caption),
                            ),
                    );
                } else {
                    root = root.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .w_full()
                            .rounded(px(6.))
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border_soft)
                            .px(px(10.))
                            .py(px(8.))
                            .child(icon("image", 15., theme.muted_foreground))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child(caption),
                                    )
                                    .when(!src.is_empty() && !src.starts_with("data:"), |d| {
                                        d.child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_size(px(10.5 * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .child(src.clone()),
                                        )
                                    }),
                            ),
                    );
                }
            }
            NoteBlock::HorizontalRule => {
                root = root.child(div().my(px(4.)).h(px(1.)).w_full().bg(theme.border));
            }
        }
    }

    root
}

#[allow(clippy::too_many_arguments)]
fn render_inline_runs(
    runs: &[NoteInline],
    parent_item_key: &str,
    block_idx: usize,
    base_size: f32,
    resolved_dir: Dir,
    resolved_align: BlockAlign,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    let has_rich_widgets = runs.iter().any(|r| {
        matches!(
            r,
            NoteInline::Citation { .. }
                | NoteInline::AnnotationBackLink { .. }
                | NoteInline::Link { .. }
                | NoteInline::MathInline { .. }
        )
    });

    if !has_rich_widgets {
        return build_styled_text(runs, resolved_dir, theme).into_any_element();
    }

    let mut row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .gap_x(px(4.))
        .gap_y(px(3.))
        .when(resolved_dir == Dir::Rtl, |d| d.flex_row_reverse())
        .when(resolved_align == BlockAlign::Right, |d| d.justify_end())
        .when(resolved_align == BlockAlign::Center, |d| d.justify_center());

    let mut text_buf: Vec<NoteInline> = Vec::new();
    let flush_text = |buf: &mut Vec<NoteInline>, row: Div, theme: &ThemeTokens| -> Div {
        if buf.is_empty() {
            return row;
        }
        let st = build_styled_text(buf, resolved_dir, theme);
        buf.clear();
        row.child(div().child(st))
    };

    for (r_idx, run) in runs.iter().enumerate() {
        match run {
            NoteInline::Text { .. } => text_buf.push(run.clone()),
            NoteInline::Link { text, href } => {
                row = flush_text(&mut text_buf, row, theme);
                let href_click = href.clone();
                let link_fg = theme.primary;
                let link_hover = theme.primary_deep;
                row = row.child(
                    div()
                        .id(SharedString::from(format!("rn-link-{block_idx}-{r_idx}")))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(3.))
                        .cursor_pointer()
                        .underline()
                        .text_size(px(base_size * theme.scale))
                        .text_color(link_fg)
                        .hover(move |s| s.text_color(link_hover))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            match open_external_url_in_app(&href_click, cx) {
                                Ok(()) => {
                                    this.state.update(cx, |s, cx| {
                                        s.toast(
                                            "Opened link",
                                            Some(href_click.clone()),
                                            ToastKind::Info,
                                            cx,
                                        );
                                    });
                                }
                                Err(err) => {
                                    this.state.update(cx, |s, cx| {
                                        s.toast("Could not open link", Some(err), ToastKind::Error, cx);
                                    });
                                }
                            }
                        }))
                        .child(text.clone()),
                );
            }
            NoteInline::MathInline { tex } => {
                row = flush_text(&mut text_buf, row, theme);
                row = row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded(px(4.))
                        .bg(theme.muted)
                        .border_1()
                        .border_color(theme.border_soft)
                        .px(px(5.))
                        .py(px(1.))
                        .font_family(theme.font_mono.clone())
                        .text_size(px((base_size - 1.0).max(11.0) * theme.scale))
                        .text_color(theme.primary_deep)
                        .child(tex.clone()),
                );
            }
            NoteInline::Citation {
                text,
                data_citation: _,
            } => {
                row = flush_text(&mut text_buf, row, theme);
                let cite_text = text.clone();
                let pill_hover = theme.primary_tint;
                row = row.child(
                    div()
                        .id(SharedString::from(format!("rn-cite-{block_idx}-{r_idx}")))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .rounded_full()
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .px(px(8.))
                        .py(px(1.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(pill_hover))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(cite_text.clone()));
                            this.state.update(cx, |s, cx| {
                                s.toast(
                                    "Copied citation",
                                    Some(cite_text.clone()),
                                    ToastKind::Success,
                                    cx,
                                );
                            });
                        }))
                        .child(icon("quote", 10., theme.primary_deep))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(text.clone()),
                        ),
                );
            }
            NoteInline::AnnotationBackLink {
                text,
                color,
                page_label,
                attachment_key,
                page_index,
            } => {
                row = flush_text(&mut text_buf, row, theme);
                let accent = color
                    .as_deref()
                    .and_then(parse_css_color)
                    .unwrap_or(theme.amber);
                let pill = theme.tinted_pill(accent);
                let pill_hover = pill.hover_bg;

                let att_key_opt = attachment_key.clone();
                let parent_key = parent_item_key.to_owned();
                let page_lbl = page_label.clone();
                let page_idx = *page_index;

                let page_badge = page_lbl
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|p| format!("p. {p}"))
                    .or_else(|| page_idx.map(|i| format!("p. {}", i + 1)));

                row = row.child(
                    div()
                        .id(SharedString::from(format!("rn-annot-{block_idx}-{r_idx}")))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(5.))
                        .rounded(px(6.))
                        .bg(pill.bg)
                        .border_1()
                        .border_color(pill.border)
                        .px(px(7.))
                        .py(px(2.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(pill_hover))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, cx| {
                                let resolved_att = att_key_opt.clone().or_else(|| {
                                    s.selected_detail.as_ref().and_then(|d| {
                                        d.children
                                            .iter()
                                            .find(|c| {
                                                c.item_type == "attachment"
                                                    && c.link_mode.as_deref() != Some("linked_url")
                                            })
                                            .map(|c| c.key.clone())
                                    })
                                });
                                let tab_title = s
                                    .selected_detail
                                    .as_ref()
                                    .and_then(|d| d.data.get("title").and_then(Value::as_str))
                                    .filter(|t| !t.trim().is_empty())
                                    .unwrap_or("PDF Reader")
                                    .to_owned();
                                if let Some(ak) = resolved_att {
                                    s.open_attachment_tab(&ak, &tab_title, &parent_key, cx);
                                    if let Some(lbl) = page_lbl
                                        .clone()
                                        .or_else(|| page_idx.map(|i| (i + 1).to_string()))
                                    {
                                        s.toast(
                                            format!("Opened PDF at page {lbl}"),
                                            Some(tab_title),
                                            ToastKind::Info,
                                            cx,
                                        );
                                    }
                                } else {
                                    s.toast(
                                        "No linked PDF attachment found",
                                        None,
                                        ToastKind::Info,
                                        cx,
                                    );
                                }
                            });
                        }))
                        .child(div().size(px(7.)).flex_none().rounded_full().bg(accent))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child(text.clone()),
                        )
                        .when_some(page_badge, |d, badge| {
                            d.child(
                                div()
                                    .flex_none()
                                    .rounded(px(4.))
                                    .bg(with_alpha(theme.background, 0.72))
                                    .px(px(4.))
                                    .py(px(1.))
                                    .text_size(px(10. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(badge),
                            )
                        }),
                );
            }
        }
    }

    row = flush_text(&mut text_buf, row, theme);
    row.into_any_element()
}

fn build_styled_text(runs: &[NoteInline], resolved_dir: Dir, theme: &ThemeTokens) -> StyledText {
    let mut plain = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();

    for run in runs {
        if let NoteInline::Text {
            text,
            bold,
            italic,
            underline,
            strike,
            code,
            sup,
            sub,
            color,
            highlight,
        } = run
        {
            if text.is_empty() {
                continue;
            }
            let start = plain.len();
            if *sup {
                plain.push('^');
            } else if *sub {
                plain.push('_');
            }
            plain.push_str(text);
            let end = plain.len();

            let parsed_fg: Option<Hsla> = color.as_deref().and_then(parse_css_color);
            let parsed_bg: Option<Hsla> = highlight
                .as_deref()
                .and_then(parse_css_color)
                .map(|c| with_alpha(c, if theme.dark { 0.35 } else { 0.45 }));

            let mut hs = HighlightStyle::default();
            let mut any = false;

            if *bold {
                hs.font_weight = Some(FontWeight::BOLD);
                any = true;
            }
            if *italic {
                hs.font_style = Some(FontStyle::Italic);
                any = true;
            }
            if *underline {
                hs.underline = Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: parsed_fg.or(Some(theme.foreground)),
                    wavy: false,
                });
                any = true;
            }
            if *strike {
                hs.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.0),
                    color: parsed_fg.or(Some(theme.muted_foreground)),
                });
                any = true;
            }
            if *code {
                hs.background_color = Some(theme.muted);
                hs.color = Some(theme.primary_deep);
                any = true;
            }
            if let Some(fg) = parsed_fg {
                hs.color = Some(fg);
                any = true;
            }
            if let Some(bg) = parsed_bg {
                hs.background_color = Some(bg);
                any = true;
            }

            if any {
                highlights.push((start..end, hs));
            }
        }
    }

    let (final_text, final_highlights) = if resolved_dir == Dir::Rtl && !plain.is_empty() {
        let isolated = bidi_isolate(&plain, Dir::Rtl);
        let shift = '\u{2067}'.len_utf8();
        let shifted = highlights
            .into_iter()
            .map(|(r, st)| ((r.start + shift)..(r.end + shift), st))
            .collect();
        (isolated, shifted)
    } else {
        (plain, highlights)
    };

    if final_highlights.is_empty() {
        StyledText::new(final_text)
    } else {
        StyledText::new(final_text).with_highlights(final_highlights)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_headings_and_inline_marks() {
        let html = r#"<div data-schema-version="9"><h1>Main Title</h1><h2>Subtitle</h2><p>Plain <strong>bold</strong> <em>italic</em> <u>under</u> <s>strike</s> <code>code</code> H<sub>2</sub>O x<sup>2</sup></p></div>"#;
        let blocks = parse_zotero_note_html(html);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[0], NoteBlock::Heading { level: 1, .. }));
        assert!(matches!(blocks[1], NoteBlock::Heading { level: 2, .. }));

        let serialized = serialize_zotero_note_html(&blocks);
        assert!(serialized.starts_with("<div data-schema-version=\"9\">"));
        assert!(serialized.contains("<h1>Main Title</h1>"));
        assert!(serialized.contains("<h2>Subtitle</h2>"));
        assert!(serialized.contains("<strong>bold</strong>"));
        assert!(serialized.contains("<em>italic</em>"));
        assert!(serialized.contains("<u>under</u>"));
        assert!(serialized.contains("<s>strike</s>"));
        assert!(serialized.contains("<code>code</code>"));
        assert!(serialized.contains("<sub>2</sub>"));
        assert!(serialized.contains("<sup>2</sup>"));

        let reparsed = parse_zotero_note_html(&serialized);
        assert_eq!(reparsed, blocks);
    }

    #[test]
    fn roundtrip_text_and_highlight_colors() {
        let html = r#"<div data-schema-version="9"><p><span style="color: #2B5FA8">blue text</span> and <span style="background-color: #ffd400">yellow highlight</span> and <span style="color: #C0532E; background-color: #e56eee">both</span></p></div>"#;
        let blocks = parse_zotero_note_html(html);
        assert_eq!(blocks.len(), 1);
        let NoteBlock::Paragraph { ref runs, .. } = blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(runs.iter().any(|r| matches!(
            r,
            NoteInline::Text { text, color: Some(c), .. } if text == "blue text" && c == "#2B5FA8"
        )));
        assert!(runs.iter().any(|r| matches!(
            r,
            NoteInline::Text { text, highlight: Some(h), .. } if text == "yellow highlight" && h == "#ffd400"
        )));

        let out = serialize_zotero_note_html(&blocks);
        assert!(out.contains("color: #2B5FA8"));
        assert!(out.contains("background-color: #ffd400"));
        assert_eq!(parse_zotero_note_html(&out), blocks);
    }

    #[test]
    fn roundtrip_tables_math_and_lists() {
        let html = r#"<div data-schema-version="9"><table><thead><tr><th>Metric</th><th>Value</th></tr></thead><tbody><tr><td>AUC</td><td>0.94</td></tr><tr><td>F1</td><td>0.89</td></tr></tbody></table><p>Inline <span class="math">$E = mc^2$</span> formula.</p><pre class="math">$$\int_0^1 x^2\,dx = \frac{1}{3}$$</pre><ul><li>First bullet</li><li>Second bullet</li></ul><ol><li>Step one</li><li>Step two</li></ol><hr></div>"#;
        let blocks = parse_zotero_note_html(html);
        assert_eq!(blocks.len(), 6);
        assert_eq!(
            blocks[0],
            NoteBlock::Table {
                headers: vec!["Metric".into(), "Value".into()],
                rows: vec![
                    vec!["AUC".into(), "0.94".into()],
                    vec!["F1".into(), "0.89".into()],
                ],
            }
        );
        assert_eq!(
            blocks[2],
            NoteBlock::MathBlock {
                tex: r"\int_0^1 x^2\,dx = \frac{1}{3}".into()
            }
        );
        assert_eq!(blocks[5], NoteBlock::HorizontalRule);

        let serialized = serialize_zotero_note_html(&blocks);
        assert!(serialized.contains("<table><thead><tr><th>Metric</th><th>Value</th></tr></thead>"));
        assert!(serialized.contains(r#"<span class="math">$E = mc^2$</span>"#));
        assert!(serialized.contains(r#"<pre class="math">$$\int_0^1 x^2\,dx = \frac{1}{3}$$</pre>"#));
        assert_eq!(parse_zotero_note_html(&serialized), blocks);
    }

    #[test]
    fn roundtrip_citations_and_pdf_annotation_backlinks() {
        let html = r#"<div data-schema-version="10"><p><span class="highlight" data-annotation="%7B%22attachmentURI%22%3A%22http%3A%2F%2Fzotero.org%2Fusers%2Flocal%2Fsynth001%2Fitems%2FATTA0001%22%2C%22pageLabel%22%3A%224%22%2C%22position%22%3A%7B%22pageIndex%22%3A3%7D%2C%22color%22%3A%22%23ffd400%22%7D">&quot;Key finding from the trial&quot;</span> <span class="citation" data-citation="%7B%22citationItems%22%3A%5B%7B%22locator%22%3A%224%22%7D%5D%7D">(Smith, 2020, p. 4)</span></p></div>"#;
        let blocks = parse_zotero_note_html(html);
        assert_eq!(blocks.len(), 1);
        let NoteBlock::Paragraph { ref runs, .. } = blocks[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(runs.len(), 3);
        assert_eq!(
            runs[0],
            NoteInline::AnnotationBackLink {
                text: "\"Key finding from the trial\"".into(),
                color: Some("#ffd400".into()),
                page_label: Some("4".into()),
                attachment_key: Some("ATTA0001".into()),
                page_index: Some(3),
            }
        );
        assert!(matches!(
            &runs[2],
            NoteInline::Citation { text, data_citation: Some(dc) }
            if text == "(Smith, 2020, p. 4)" && dc.contains("citationItems")
        ));

        let serialized = serialize_zotero_note_html(&blocks);
        assert!(serialized.starts_with("<div data-schema-version=\"9\">"));
        assert!(serialized.contains("data-annotation=\""));
        assert!(serialized.contains("data-citation=\""));

        let reparsed = parse_zotero_note_html(&serialized);
        assert_eq!(reparsed, blocks);
    }

    #[test]
    fn editing_note_html_keeps_images_citations_and_list_nesting() {
        let item = "http%3A%2F%2Fzotero.org%2Fusers%2Flocal%2Fk%2Fitems%2FAAAA1111";
        let items = format!(
            "%5B%7B%22uris%22%3A%5B%22{item}%22%5D%2C%22itemData%22%3A%7B%22title%22%3A%22Book%22%7D%7D%5D"
        );
        let citation = format!(
            "%7B%22citationItems%22%3A%5B%7B%22uris%22%3A%5B%22{item}%22%5D%7D%5D%2C%22properties%22%3A%7B%7D%7D"
        );
        let html = format!(
            "<div data-citation-items=\"{items}\" data-schema-version=\"9\">\
             <p><img alt=\"Fig\" width=\"300\" height=\"200\" data-attachment-key=\"IMGKEY01\"></p>\
             <p>One <span class=\"citation\" data-citation=\"{citation}\">(Book)</span></p>\
             <ul><li><p>outer</p><ul><li>inner</li></ul></li></ul></div>"
        );
        let (source, is_html) = note_editable_source(&html);
        assert!(is_html, "Markdown cannot hold this note: {source}");

        let saved = note_html_from_source(&source.replace("One", "Two"), is_html);
        for kept in [
            "Two",
            "data-attachment-key=\"IMGKEY01\"",
            "width=\"300\"",
            "height=\"200\"",
            "data-citation-items=",
            "data-citation=",
        ] {
            assert!(saved.contains(kept), "{kept} missing: {saved}");
        }
        assert_eq!(saved.matches("<ul>").count(), 2, "{saved}");
    }

    #[test]
    fn only_notes_markdown_can_hold_are_edited_as_markdown() {
        let plain = "<div data-schema-version=\"9\"><p>Plain <strong>bold</strong></p></div>";
        assert!(!note_editable_source(plain).1);
        assert!(!note_editable_source("").1);
        let nested = "<div data-schema-version=\"9\"><ul><li><p>a</p><ul><li>b</li></ul></li></ul></div>";
        assert!(note_editable_source(nested).1);
        let image = "<div data-schema-version=\"9\"><p><img data-attachment-key=\"IMGKEY01\"></p></div>";
        assert!(note_editable_source(image).1);
    }

    #[test]
    fn parse_mixed_markdown_and_inline_html_source() {
        let src = "# Notes\n\nCheck <u>underlined</u> and <span style=\"background-color: #ffd400\">key quote</span> [@Smith2024] with $a^2+b^2=c^2$.\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        let blocks = parse_note_source(src);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[0], NoteBlock::Heading { level: 1, .. }));
        assert!(matches!(blocks[2], NoteBlock::Table { .. }));
        let html = serialize_zotero_note_html(&blocks);
        assert!(html.contains("<u>underlined</u>"));
        assert!(html.contains("background-color: #ffd400"));
        assert!(html.contains("class=\"citation\""));
        assert!(html.contains("class=\"math\""));
    }

    #[test]
    fn roundtrip_rtl_arabic_hebrew_and_alignment_blocks() {
        let html = r#"<div data-schema-version="9"><h1 dir="rtl">ملخص الدراسة</h1><p dir="rtl">هذه ملاحظة عربية مع <strong>تأكيد</strong>.</p><p style="text-align: center">Centered caption</p><blockquote dir="rtl"><p>ציטוט בעברית מתוך המאמר</p></blockquote><ul><li dir="rtl">نقطة أولى</li><li dir="rtl" style="text-align: right">نقطة ثانية</li></ul></div>"#;
        assert!(is_rich_zotero_html(html));

        let blocks = parse_zotero_note_html(html);
        assert_eq!(blocks.len(), 5);

        assert!(matches!(
            &blocks[0],
            NoteBlock::Heading { level: 1, dir: Some(d), align: None, .. } if d == "rtl"
        ));
        assert!(matches!(
            &blocks[1],
            NoteBlock::Paragraph { dir: Some(d), align: None, .. } if d == "rtl"
        ));
        assert!(matches!(
            &blocks[2],
            NoteBlock::Paragraph { dir: None, align: Some(a), .. } if a == "center"
        ));
        assert!(matches!(
            &blocks[3],
            NoteBlock::Blockquote { dir: Some(d), .. } if d == "rtl"
        ));
        if let NoteBlock::BulletList { ref items } = blocks[4] {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].dir.as_deref(), Some("rtl"));
            assert_eq!(items[1].dir.as_deref(), Some("rtl"));
            assert_eq!(items[1].align.as_deref(), Some("right"));
        } else {
            panic!("expected bullet list");
        }

        // Verify block_dir and block_align resolution for RTL Arabic/Hebrew & centered blocks
        assert_eq!(block_dir(Some("rtl"), "ملخص الدراسة"), Dir::Rtl);
        assert_eq!(block_align(None, Dir::Rtl), BlockAlign::Right);
        assert_eq!(block_align(Some("center"), Dir::Ltr), BlockAlign::Center);

        let serialized = serialize_zotero_note_html(&blocks);
        assert!(serialized.contains(r#"<h1 dir="rtl">ملخص الدراسة</h1>"#));
        assert!(serialized.contains(r#"<p dir="rtl">هذه ملاحظة عربية مع <strong>تأكيد</strong>.</p>"#));
        assert!(serialized.contains(r#"<p style="text-align: center">Centered caption</p>"#));
        assert!(serialized.contains(r#"<blockquote dir="rtl"><p>ציטוט בעברית מתוך המאמר</p></blockquote>"#));
        assert!(serialized.contains(r#"<li dir="rtl">نقطة أولى</li>"#));
        assert!(serialized.contains(r#"<li dir="rtl" style="text-align: right">نقطة ثانية</li>"#));

        let reparsed = parse_zotero_note_html(&serialized);
        assert_eq!(reparsed, blocks);
    }
}
