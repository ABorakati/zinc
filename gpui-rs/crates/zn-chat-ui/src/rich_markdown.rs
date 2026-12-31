//! AST-based Markdown parser and GPUI renderer for assistant messages.
//!
//! Uses `pulldown-cmark` so headings, lists (including nested and task lists),
//! bold, italic, strikethrough, inline code, LaTeX formulas, tables, block quotes,
//! code blocks, Mermaid diagrams, and interactive `zinc-ui` widgets all render
//! through one consistent path from the first streamed word to the last.
//!
//! Security & streaming guarantees:
//! - Raw HTML blocks/inline HTML are dropped/never parsed.
//! - All images are dropped and recorded into [`BlockedImageLog`].
//! - Only broker-trusted `cite:<KEY>[#<locator>]` links become citation chips; all other
//!   links flatten to plain text (`App::open_url` is never invoked).
//! - Unfinished streaming tails (e.g. half a `[label](cite:KEY#L1` link or stray `cite:`
//!   URI prefix outside fenced code blocks) are trimmed before parsing so raw `cite:`
//!   addresses never flash on screen.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use ely_chat::CodeBlock;
use ely_core::{
    layout::on_axis,
    overlays::HoverCard,
    primitives::{Icon, IconName, Tooltip},
    theme::{ActiveTheme, IconSize, Radius, TextSize},
};
use gpui::{
    AnyElement, App, Div, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, canvas, div, prelude::FluentBuilder as _, px, relative,
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::contract::{
    ChatControllerEnvelope, ChatSidebarEvent, CitationPreview, SafeCitationTarget, TrustedCitations,
};
use crate::security::{
    BlockedImageLog, fence_marker, find_bracket_math_end, find_display_dollar_math_end,
    find_inline_dollar_math_end, parse_trusted_citation_uri, sanitize_display_text,
};
use crate::selection::{Piece, PieceAt, Spot, part};
use crate::sidebar::SidebarEventSink;
use crate::widgets::WidgetHost;

/// Maximum blockquote nesting depth preserved in the rendered AST.
const MAX_BLOCKQUOTE_DEPTH: usize = 16;

/// Body text line-height multiplier shared between prose runs and inline formulas.
const BODY_LINE_HEIGHT: f32 = 1.5;

/// Table column alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlign {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::None => Self::None,
            Alignment::Left => Self::Left,
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
        }
    }
}

/// One item in a Markdown list, optionally carrying a task-list checkbox state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdListItem {
    pub task: Option<bool>,
    pub blocks: Vec<MdBlock>,
}

/// Parsed block node for assistant Markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Paragraph(Vec<MdInline>),
    Heading {
        level: u8,
        inlines: Vec<MdInline>,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
        closed: bool,
    },
    DisplayMath(String),
    BlockQuote(Vec<MdBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<MdListItem>,
    },
    Table {
        alignments: Vec<TableAlign>,
        head: Vec<Vec<MdInline>>,
        rows: Vec<Vec<Vec<MdInline>>>,
    },
    Rule,
}

/// Parsed inline node for assistant Markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdInline {
    Text(String),
    Strong(Vec<MdInline>),
    Emphasis(Vec<MdInline>),
    Strikethrough(Vec<MdInline>),
    Code(String),
    InlineMath(String),
    Citation {
        target: SafeCitationTarget,
        label: String,
    },
    SoftBreak,
    HardBreak,
}

/// Formats a paper section label for hover cards.
/// When a section title is purely numeric (e.g. `"5"` or `"6.1"`), prefixes `"Section "`.
pub fn format_section_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-'))
    {
        format!("Section {trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// Strips optional blockquote markers (`> `) and leading spaces from a line.
fn strip_quote_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
        } else {
            return trimmed;
        }
    }
}

/// Strips incomplete streaming link/URI tails so a partial `[Table 2](cite:ABCD`
/// or bare `cite:ABCD1234#L1` never flashes on screen while streaming.
/// Fenced code blocks are left untouched so `zinc-ui` JSON can keep its `cite:` addresses.
pub fn trim_incomplete_streaming_cite(raw: &str) -> String {
    trim_incomplete_streaming_cite_cow(raw).into_owned()
}

fn trim_incomplete_streaming_cite_cow(raw: &str) -> Cow<'_, str> {
    if !raw.contains("cite:") && !raw.contains("](") {
        return Cow::Borrowed(raw);
    }

    // Split by fenced code blocks so code fences (including `zinc-ui` JSON) are never altered.
    let mut out = String::with_capacity(raw.len());
    let mut prose = String::new();
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    let flush_prose = |buf: &mut String, dst: &mut String, is_final: bool| {
        if buf.is_empty() {
            return;
        }
        let cleaned = trim_prose_cites(buf, is_final);
        dst.push_str(&cleaned);
        buf.clear();
    };

    for segment in raw.split_inclusive('\n') {
        let stripped = strip_quote_prefix(segment.trim_end_matches(['\n', '\r']));
        if let Some((ch, count)) = fence_marker(stripped) {
            if !in_fence {
                flush_prose(&mut prose, &mut out, false);
                in_fence = true;
                fence_char = ch;
                fence_len = count;
                out.push_str(segment);
                continue;
            }
            if ch == fence_char
                && count >= fence_len
                && stripped[count..].bytes().all(|b| matches!(b, b' ' | b'\t'))
            {
                in_fence = false;
                out.push_str(segment);
                continue;
            }
        }
        if in_fence {
            out.push_str(segment);
        } else {
            prose.push_str(segment);
        }
    }
    flush_prose(&mut prose, &mut out, true);
    Cow::Owned(out)
}

fn trim_prose_cites(raw: &str, trim_tail: bool) -> String {
    let mut s = raw.to_owned();

    if trim_tail {
        // Trim any unclosed `[...](cite:...` tail (no closing `)` yet).
        if let Some(idx) = s.rfind("](cite:")
            && !s[idx..].contains(')')
        {
            if let Some(open_br) = s[..idx].rfind('[') {
                let label = s[open_br + 1..idx].to_owned();
                let mut prefix = s[..open_br].to_owned();
                if prefix.ends_with('(') {
                    prefix.pop();
                }
                s = format!("{prefix}{label}");
            } else {
                s.truncate(idx);
            }
        }

        // Also trim any partial `](ci` / `](cit` / `](cite` tail immediately before completion.
        for pat in ["](cite:", "](cite", "](cit", "](ci", "](c", "]("] {
            if let Some(rest) = s.strip_suffix(pat) {
                if let Some(open_br) = rest.rfind('[') {
                    let label = rest[open_br + 1..].to_owned();
                    let mut prefix = rest[..open_br].to_owned();
                    if prefix.ends_with('(') {
                        prefix.pop();
                    }
                    s = format!("{prefix}{label}");
                    break;
                }
                s.truncate(s.len() - pat.len());
                break;
            }
        }
    }

    // Never leak a bare `cite:` substring in plain text (complete or partial).
    if s.contains("cite:") {
        let mut out = String::with_capacity(s.len());
        let mut rest = s.as_str();
        while let Some(pos) = rest.find("cite:") {
            // Keep `cite:` when it is strictly inside a completed markdown link `](cite:...)`.
            if pos >= 2 && &rest[pos - 2..pos] == "](" && rest[pos..].contains(')') {
                let close = rest[pos..].find(')').unwrap_or(0);
                out.push_str(&rest[..pos + close + 1]);
                rest = &rest[pos + close + 1..];
                continue;
            }
            out.push_str(&rest[..pos]);
            let after = &rest[pos + "cite:".len()..];
            let skip = after
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | ',' | ';' | '.'))
                .unwrap_or(after.len());
            rest = &after[skip..];
        }
        out.push_str(rest);
        s = out;
    }

    s
}

/// Normalizes math delimiters before passing Markdown to `pulldown-cmark`:
/// - Outside fenced code blocks, inline code spans, and link destinations:
///   - `\( ... \)` becomes `$...$` (inline math).
///   - `\[ ... \]` becomes `$$...$$` (display math).
///   - Currency dollar signs such as `$10 to $20` or `$450 ($320–$610)` are escaped as `\$`
///     so `pulldown-cmark` leaves them as plain text while still parsing real formulas.
fn normalize_math_for_markdown(input: &str) -> Cow<'_, str> {
    if !input.contains('$') && !input.contains("\\(") && !input.contains("\\[") {
        return Cow::Borrowed(input);
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 16);
    let mut i = 0usize;
    let mut at_line_start = true;
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    while i < bytes.len() {
        if at_line_start {
            let line_end = input[i..]
                .find('\n')
                .map_or(bytes.len(), |rel| i + rel + 1);
            let line_no_nl = input[i..line_end].trim_end_matches(['\n', '\r']);
            let stripped = strip_quote_prefix(line_no_nl);
            if let Some((ch, count)) = fence_marker(stripped) {
                if !in_fence {
                    in_fence = true;
                    fence_char = ch;
                    fence_len = count;
                    out.push_str(&input[i..line_end]);
                    i = line_end;
                    at_line_start = true;
                    continue;
                }
                if ch == fence_char
                    && count >= fence_len
                    && stripped[count..].bytes().all(|b| matches!(b, b' ' | b'\t'))
                {
                    in_fence = false;
                    out.push_str(&input[i..line_end]);
                    i = line_end;
                    at_line_start = true;
                    continue;
                }
            }
            if in_fence {
                out.push_str(&input[i..line_end]);
                i = line_end;
                at_line_start = true;
                continue;
            }
        }

        let b = bytes[i];
        if b == b'\n' {
            out.push('\n');
            i += 1;
            at_line_start = true;
            continue;
        }
        at_line_start = false;

        // Skip inline code spans (matching exact backtick run length).
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close_end) = find_code_span_end(bytes, i + ticks, ticks) {
                out.push_str(&input[i..close_end]);
                at_line_start = input[i..close_end].ends_with('\n');
                i = close_end;
            } else {
                out.push_str(&input[i..i + ticks]);
                i += ticks;
            }
            continue;
        }

        // Skip Markdown link destinations `](...)` so URLs stay untouched.
        if b == b']' && bytes.get(i + 1) == Some(&b'(') {
            if let Some(rel_close) = input[i + 2..].find(')') {
                let dest = &input[i + 2..i + 2 + rel_close];
                if !dest.contains('\n') {
                    let end = i + 2 + rel_close + 1;
                    out.push_str(&input[i..end]);
                    i = end;
                    continue;
                }
            }
            out.push(']');
            i += 1;
            continue;
        }

        // Backslash escapes and `\( ... \)` / `\[ ... \]`.
        if b == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'\\' | b'$' => {
                    out.push('\\');
                    out.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                b'(' => {
                    if let Some(end) = find_bracket_math_end(input, i, b')', true) {
                        let inner = input[i + 2..end - 2].trim();
                        if !inner.is_empty() {
                            out.push('$');
                            push_escaped_bare_dollars(inner, &mut out);
                            out.push('$');
                            at_line_start = input[i..end].ends_with('\n');
                            i = end;
                            continue;
                        }
                    }
                    out.push_str("\\(");
                    i += 2;
                    continue;
                }
                b'[' => {
                    if let Some(end) = find_bracket_math_end(input, i, b']', false) {
                        let inner = &input[i + 2..end - 2];
                        if !inner.trim().is_empty() {
                            out.push_str("$$");
                            push_escaped_bare_dollars(inner, &mut out);
                            out.push_str("$$");
                            at_line_start = input[i..end].ends_with('\n');
                            i = end;
                            continue;
                        }
                    }
                    out.push_str("\\[");
                    i += 2;
                    continue;
                }
                _ => {
                    out.push('\\');
                    i += 1;
                    continue;
                }
            }
        }

        // Dollar-delimited math (`$$...$$` or `$...$`) vs currency prices.
        if b == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                if let Some(end) = find_display_dollar_math_end(input, i) {
                    out.push_str(&input[i..end]);
                    at_line_start = input[i..end].ends_with('\n');
                    i = end;
                } else {
                    out.push_str("$$");
                    i += 2;
                }
                continue;
            }
            if let Some(end) = find_inline_dollar_math_end(input, i) {
                out.push_str(&input[i..end]);
                at_line_start = input[i..end].ends_with('\n');
                i = end;
            } else {
                // Escape non-math dollar signs so `pulldown-cmark` keeps prices as plain text.
                out.push_str("\\$");
                i += 1;
            }
            continue;
        }

        // Copy full UTF-8 character safely.
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    Cow::Owned(out)
}

fn find_code_span_end(bytes: &[u8], mut i: usize, ticks: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'\n' && bytes.get(i + 1) == Some(&b'\n') {
            return None;
        }
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
            continue;
        }
        i += 1;
    }
    None
}

fn push_escaped_bare_dollars(inner: &str, out: &mut String) {
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push('\\');
            let ch = inner[i + 1..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        if bytes[i] == b'$' {
            out.push_str("\\$");
            i += 1;
            continue;
        }
        let ch = inner[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
}

/// Checks whether a `pulldown-cmark` code block span has an explicit closing fence.
fn is_code_block_closed(source: &str, range: Range<usize>, kind: &CodeBlockKind<'_>) -> bool {
    if matches!(kind, CodeBlockKind::Indented) {
        return true;
    }
    let Some(slice) = source.get(range) else {
        return true;
    };
    let mut lines = slice.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    let Some((open_ch, open_len)) = fence_marker(strip_quote_prefix(first)) else {
        return true;
    };
    let mut last_non_empty: Option<&str> = None;
    for line in lines {
        if !line.trim().is_empty() {
            last_non_empty = Some(line);
        }
    }
    let Some(last) = last_non_empty else {
        return false;
    };
    let stripped = strip_quote_prefix(last);
    if let Some((close_ch, close_len)) = fence_marker(stripped) {
        close_ch == open_ch
            && close_len >= open_len
            && stripped[close_len..]
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\r'))
    } else {
        false
    }
}

/// Parses untrusted Markdown once into a safe block AST using `pulldown-cmark`.
pub fn parse_safe_markdown_ast(
    raw: &str,
    trusted: &TrustedCitations,
    blocked_images: &BlockedImageLog,
) -> Vec<MdBlock> {
    let cleaned = sanitize_display_text(raw, raw.len().saturating_add(16), true);
    let stream_safe = trim_incomplete_streaming_cite_cow(&cleaned);
    let normalized = normalize_math_for_markdown(&stream_safe);

    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    let parser = Parser::new_ext(&normalized, options).into_offset_iter();

    let mut builder = AstBuilder::new(trusted, blocked_images, &normalized);
    for (event, range) in parser {
        builder.push(event, range);
    }
    builder.finish()
}

/// Returns `true` if `blocks` contains at least one trusted citation node anywhere.
pub fn ast_has_citations(blocks: &[MdBlock]) -> bool {
    blocks.iter().any(|b| match b {
        MdBlock::Paragraph(inl) | MdBlock::Heading { inlines: inl, .. } => {
            inlines_have_citations(inl)
        }
        MdBlock::BlockQuote(inner) => ast_has_citations(inner),
        MdBlock::List { items, .. } => items.iter().any(|it| ast_has_citations(&it.blocks)),
        MdBlock::Table { head, rows, .. } => {
            head.iter().any(|c| inlines_have_citations(c))
                || rows
                    .iter()
                    .any(|r| r.iter().any(|c| inlines_have_citations(c)))
        }
        MdBlock::CodeBlock { .. } | MdBlock::DisplayMath(_) | MdBlock::Rule => false,
    })
}

fn inlines_have_citations(inlines: &[MdInline]) -> bool {
    inlines.iter().any(|i| match i {
        MdInline::Citation { .. } => true,
        MdInline::Strong(c) | MdInline::Emphasis(c) | MdInline::Strikethrough(c) => {
            inlines_have_citations(c)
        }
        MdInline::Text(_)
        | MdInline::Code(_)
        | MdInline::InlineMath(_)
        | MdInline::SoftBreak
        | MdInline::HardBreak => false,
    })
}

/// Collects all unique trusted canonical citation URIs from parsed blocks, including
/// Markdown citation links and finished `zinc-ui` widget blocks.
pub fn extract_citation_uris(blocks: &[MdBlock], trusted: &TrustedCitations) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    collect_block_citations(blocks, trusted, &mut seen, &mut out);
    out
}

/// Parses untrusted Markdown and returns all unique trusted canonical citation URIs
/// referenced in prose, lists, tables, or finished `zinc-ui` widget blocks.
pub fn collect_markdown_citation_uris(raw: &str, trusted: &TrustedCitations) -> Vec<String> {
    let log = BlockedImageLog::new(0);
    let blocks = parse_safe_markdown_ast(raw, trusted, &log);
    extract_citation_uris(&blocks, trusted)
}

fn collect_block_citations(
    blocks: &[MdBlock],
    trusted: &TrustedCitations,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    for block in blocks {
        match block {
            MdBlock::Paragraph(inlines) | MdBlock::Heading { inlines, .. } => {
                collect_inline_citations(inlines, trusted, seen, out);
            }
            MdBlock::CodeBlock {
                lang,
                code,
                closed: true,
            } if is_widget_lang(lang.as_deref()) => {
                for raw_uri in crate::widgets::citations(code) {
                    if let Some(target) = parse_trusted_citation_uri(raw_uri.trim(), trusted) {
                        let canon = target.canonical_uri();
                        if seen.insert(canon.clone()) {
                            out.push(canon);
                        }
                    }
                }
            }
            MdBlock::BlockQuote(inner) => collect_block_citations(inner, trusted, seen, out),
            MdBlock::List { items, .. } => {
                for item in items {
                    collect_block_citations(&item.blocks, trusted, seen, out);
                }
            }
            MdBlock::Table { head, rows, .. } => {
                for cell in head {
                    collect_inline_citations(cell, trusted, seen, out);
                }
                for row in rows {
                    for cell in row {
                        collect_inline_citations(cell, trusted, seen, out);
                    }
                }
            }
            MdBlock::CodeBlock { .. } | MdBlock::DisplayMath(_) | MdBlock::Rule => {}
        }
    }
}

fn collect_inline_citations(
    inlines: &[MdInline],
    trusted: &TrustedCitations,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) {
    for inline in inlines {
        match inline {
            MdInline::Citation { target, .. } => {
                if trusted.allows(target) {
                    let canon = target.canonical_uri();
                    if seen.insert(canon.clone()) {
                        out.push(canon);
                    }
                }
            }
            MdInline::Strong(c) | MdInline::Emphasis(c) | MdInline::Strikethrough(c) => {
                collect_inline_citations(c, trusted, seen, out);
            }
            MdInline::Text(_)
            | MdInline::Code(_)
            | MdInline::InlineMath(_)
            | MdInline::SoftBreak
            | MdInline::HardBreak => {}
        }
    }
}

fn is_mermaid_lang(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| l.eq_ignore_ascii_case("mermaid"))
}

fn is_widget_lang(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| l.eq_ignore_ascii_case("zinc-ui"))
}

fn fenced_source(lang: &str, code: &str) -> String {
    let trimmed = code.trim_end_matches('\n');
    let mut max_run = 0usize;
    let mut run = 0usize;
    for b in trimmed.bytes() {
        if b == b'`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((max_run + 1).max(3));
    format!("{fence}{lang}\n{trimmed}\n{fence}")
}

fn code_block_copy_text(lang: Option<&str>, code: &str) -> String {
    if is_mermaid_lang(lang) {
        fenced_source("mermaid", code)
    } else if is_widget_lang(lang) {
        crate::widgets::plain_text(code)
            .unwrap_or_else(|| code.trim_end_matches('\n').to_owned())
    } else {
        code.trim_end_matches('\n').to_owned()
    }
}

enum BlockFrame {
    Root(Vec<MdBlock>),
    Paragraph(Vec<MdInline>),
    Heading {
        level: u8,
        inlines: Vec<MdInline>,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
        closed: bool,
    },
    BlockQuote(Vec<MdBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<MdListItem>,
    },
    ListItem {
        task: Option<bool>,
        blocks: Vec<MdBlock>,
    },
    Table {
        alignments: Vec<TableAlign>,
        head: Vec<Vec<MdInline>>,
        rows: Vec<Vec<Vec<MdInline>>>,
        in_head: bool,
    },
    TableRow(Vec<Vec<MdInline>>),
    TableCell(Vec<MdInline>),
}

enum InlineFrame {
    Strong(Vec<MdInline>),
    Emphasis(Vec<MdInline>),
    Strikethrough(Vec<MdInline>),
    Link {
        dest: String,
        children: Vec<MdInline>,
    },
    Image {
        dest: String,
    },
}

struct AstBuilder<'a> {
    trusted: &'a TrustedCitations,
    blocked_images: &'a BlockedImageLog,
    source: &'a str,
    blocks: Vec<BlockFrame>,
    inlines: Vec<InlineFrame>,
    blockquote_depth: usize,
}

impl<'a> AstBuilder<'a> {
    fn new(trusted: &'a TrustedCitations, blocked_images: &'a BlockedImageLog, source: &'a str) -> Self {
        Self {
            trusted,
            blocked_images,
            source,
            blocks: vec![BlockFrame::Root(Vec::new())],
            inlines: Vec::new(),
            blockquote_depth: 0,
        }
    }

    fn finish(mut self) -> Vec<MdBlock> {
        // Close any unfinished frames cleanly (common while streaming).
        while !self.inlines.is_empty() {
            self.close_inline_frame();
        }
        while self.blocks.len() > 1 {
            self.close_block_frame();
        }
        match self.blocks.pop() {
            Some(BlockFrame::Root(v)) => v,
            _ => Vec::new(),
        }
    }

    fn in_image(&self) -> bool {
        self.inlines
            .iter()
            .any(|f| matches!(f, InlineFrame::Image { .. }))
    }

    fn push_inline(&mut self, node: MdInline) {
        if self.in_image() {
            return;
        }
        if let Some(top) = self.inlines.last_mut() {
            match top {
                InlineFrame::Strong(v)
                | InlineFrame::Emphasis(v)
                | InlineFrame::Strikethrough(v) => v.push(node),
                InlineFrame::Link { children, .. } => children.push(node),
                InlineFrame::Image { .. } => {}
            }
            return;
        }
        for frame in self.blocks.iter_mut().rev() {
            match frame {
                BlockFrame::Paragraph(v)
                | BlockFrame::Heading { inlines: v, .. }
                | BlockFrame::TableCell(v) => {
                    v.push(node);
                    return;
                }
                BlockFrame::ListItem { blocks: items, .. } => {
                    if let Some(MdBlock::Paragraph(v)) = items.last_mut() {
                        v.push(node);
                    } else {
                        items.push(MdBlock::Paragraph(vec![node]));
                    }
                    return;
                }
                BlockFrame::CodeBlock { code, .. } => {
                    if let MdInline::Text(t) = node {
                        code.push_str(&t);
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    fn push_block(&mut self, block: MdBlock) {
        for frame in self.blocks.iter_mut().rev() {
            match frame {
                BlockFrame::Root(v)
                | BlockFrame::BlockQuote(v)
                | BlockFrame::ListItem { blocks: v, .. } => {
                    v.push(block);
                    return;
                }
                _ => {}
            }
        }
    }

    fn close_inline_frame(&mut self) {
        let Some(frame) = self.inlines.pop() else {
            return;
        };
        match frame {
            InlineFrame::Strong(children) => {
                if !children.is_empty() {
                    self.push_inline(MdInline::Strong(children));
                }
            }
            InlineFrame::Emphasis(children) => {
                if !children.is_empty() {
                    self.push_inline(MdInline::Emphasis(children));
                }
            }
            InlineFrame::Strikethrough(children) => {
                if !children.is_empty() {
                    self.push_inline(MdInline::Strikethrough(children));
                }
            }
            InlineFrame::Link { dest, children } => {
                let label = flatten_inlines_text(&children);
                if let Some(target) = parse_trusted_citation_uri(dest.trim(), self.trusted) {
                    self.push_inline(MdInline::Citation { target, label });
                } else {
                    for child in children {
                        self.push_inline(child);
                    }
                }
            }
            InlineFrame::Image { dest } => {
                self.blocked_images.record(dest.trim());
            }
        }
    }

    fn close_block_frame(&mut self) {
        if self.blocks.len() <= 1 {
            return;
        }
        let Some(frame) = self.blocks.pop() else {
            return;
        };
        match frame {
            BlockFrame::Root(v) => {
                self.blocks.push(BlockFrame::Root(v));
            }
            BlockFrame::Paragraph(inlines) => {
                if !inlines.is_empty() {
                    self.push_block(MdBlock::Paragraph(inlines));
                }
            }
            BlockFrame::Heading { level, inlines } => {
                self.push_block(MdBlock::Heading { level, inlines });
            }
            BlockFrame::CodeBlock { lang, code, closed } => {
                self.push_block(MdBlock::CodeBlock { lang, code, closed });
            }
            BlockFrame::BlockQuote(children) => {
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                if !children.is_empty() {
                    self.push_block(MdBlock::BlockQuote(children));
                }
            }
            BlockFrame::List {
                ordered_start,
                items,
            } => {
                if !items.is_empty() {
                    self.push_block(MdBlock::List {
                        ordered_start,
                        items,
                    });
                }
            }
            BlockFrame::ListItem { task, blocks } => {
                if let Some(BlockFrame::List { items, .. }) = self.blocks.last_mut() {
                    items.push(MdListItem { task, blocks });
                } else {
                    for b in blocks {
                        self.push_block(b);
                    }
                }
            }
            BlockFrame::Table {
                alignments,
                head,
                rows,
                ..
            } => {
                self.push_block(MdBlock::Table {
                    alignments,
                    head,
                    rows,
                });
            }
            BlockFrame::TableRow(cells) => {
                if let Some(BlockFrame::Table {
                    head,
                    rows,
                    in_head,
                    ..
                }) = self.blocks.last_mut()
                {
                    if *in_head {
                        *head = cells;
                    } else {
                        rows.push(cells);
                    }
                }
            }
            BlockFrame::TableCell(inlines) => {
                if let Some(BlockFrame::TableRow(cells)) = self.blocks.last_mut() {
                    cells.push(inlines);
                }
            }
        }
    }

    fn push(&mut self, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => self.blocks.push(BlockFrame::Paragraph(Vec::new())),
                Tag::Heading { level, .. } => self.blocks.push(BlockFrame::Heading {
                    level: heading_level_num(level),
                    inlines: Vec::new(),
                }),
                Tag::BlockQuote(_) => {
                    if self.blockquote_depth < MAX_BLOCKQUOTE_DEPTH {
                        self.blockquote_depth += 1;
                        self.blocks.push(BlockFrame::BlockQuote(Vec::new()));
                    }
                }
                Tag::CodeBlock(kind) => {
                    let closed = is_code_block_closed(self.source, range, &kind);
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => {
                            let first = info.split_whitespace().next().unwrap_or("");
                            (!first.is_empty()).then(|| first.to_owned())
                        }
                        CodeBlockKind::Indented => None,
                    };
                    self.blocks.push(BlockFrame::CodeBlock {
                        lang,
                        code: String::new(),
                        closed,
                    });
                }
                Tag::List(start) => self.blocks.push(BlockFrame::List {
                    ordered_start: start,
                    items: Vec::new(),
                }),
                Tag::Item => self.blocks.push(BlockFrame::ListItem {
                    task: None,
                    blocks: Vec::new(),
                }),
                Tag::Table(aligns) => self.blocks.push(BlockFrame::Table {
                    alignments: aligns.into_iter().map(TableAlign::from).collect(),
                    head: Vec::new(),
                    rows: Vec::new(),
                    in_head: false,
                }),
                Tag::TableHead => {
                    if let Some(BlockFrame::Table { in_head, .. }) = self.blocks.last_mut() {
                        *in_head = true;
                    }
                    self.blocks.push(BlockFrame::TableRow(Vec::new()));
                }
                Tag::TableRow => self.blocks.push(BlockFrame::TableRow(Vec::new())),
                Tag::TableCell => self.blocks.push(BlockFrame::TableCell(Vec::new())),
                Tag::Strong => self.inlines.push(InlineFrame::Strong(Vec::new())),
                Tag::Emphasis => self.inlines.push(InlineFrame::Emphasis(Vec::new())),
                Tag::Strikethrough => self.inlines.push(InlineFrame::Strikethrough(Vec::new())),
                Tag::Link { dest_url, .. } => self.inlines.push(InlineFrame::Link {
                    dest: dest_url.into_string(),
                    children: Vec::new(),
                }),
                Tag::Image { dest_url, .. } => self.inlines.push(InlineFrame::Image {
                    dest: dest_url.into_string(),
                }),
                _ => {}
            },
            Event::End(end) => match end {
                TagEnd::Strong
                | TagEnd::Emphasis
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image => {
                    self.close_inline_frame();
                }
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::List(_)
                | TagEnd::Item
                | TagEnd::Table
                | TagEnd::TableRow
                | TagEnd::TableCell => {
                    while !self.inlines.is_empty() {
                        self.close_inline_frame();
                    }
                    self.close_block_frame();
                }
                TagEnd::TableHead => {
                    while !self.inlines.is_empty() {
                        self.close_inline_frame();
                    }
                    self.close_block_frame();
                    if let Some(BlockFrame::Table { in_head, .. }) = self.blocks.last_mut() {
                        *in_head = false;
                    }
                }
                TagEnd::BlockQuote(_)
                    if self.blockquote_depth > 0
                        && self
                            .blocks
                            .iter()
                            .any(|f| matches!(f, BlockFrame::BlockQuote(_))) =>
                {
                    self.close_block_frame();
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some(BlockFrame::CodeBlock { code, .. }) = self.blocks.last_mut() {
                    code.push_str(&text);
                } else {
                    self.push_inline(MdInline::Text(text.into_string()));
                }
            }
            Event::Code(code) => self.push_inline(MdInline::Code(code.into_string())),
            Event::SoftBreak => {
                if let Some(BlockFrame::CodeBlock { code, .. }) = self.blocks.last_mut() {
                    code.push('\n');
                } else {
                    self.push_inline(MdInline::SoftBreak);
                }
            }
            Event::HardBreak => self.push_inline(MdInline::HardBreak),
            Event::Rule => self.push_block(MdBlock::Rule),
            Event::TaskListMarker(checked) => {
                for frame in self.blocks.iter_mut().rev() {
                    if let BlockFrame::ListItem { task, .. } = frame {
                        if task.is_none() {
                            *task = Some(checked);
                        }
                        break;
                    }
                }
            }
            Event::InlineMath(m) => {
                let tex = m.trim();
                if !tex.is_empty() {
                    self.push_inline(MdInline::InlineMath(tex.to_owned()));
                }
            }
            Event::DisplayMath(m) => {
                let tex = m.trim();
                if tex.is_empty() {
                    return;
                }
                // Lift display math out of paragraphs into a standalone block when not inside
                // a heading, table cell, or inline styling span.
                if self.inlines.is_empty() {
                    if let Some(BlockFrame::Paragraph(inlines)) = self.blocks.last_mut() {
                        let leading = std::mem::take(inlines);
                        let para = self.blocks.pop();
                        if !leading.is_empty() {
                            self.push_block(MdBlock::Paragraph(leading));
                        }
                        self.push_block(MdBlock::DisplayMath(tex.to_owned()));
                        if let Some(p) = para {
                            self.blocks.push(p);
                        }
                        return;
                    }
                    if matches!(
                        self.blocks.last(),
                        Some(
                            BlockFrame::Root(_)
                                | BlockFrame::BlockQuote(_)
                                | BlockFrame::ListItem { .. }
                        )
                    ) {
                        self.push_block(MdBlock::DisplayMath(tex.to_owned()));
                        return;
                    }
                }
                self.push_inline(MdInline::InlineMath(tex.to_owned()));
            }
            // Block all raw HTML & inline HTML completely.
            Event::Html(_) | Event::InlineHtml(_) | Event::FootnoteReference(_) => {}
        }
    }
}

fn heading_level_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn heading_scale(level: u8) -> f32 {
    match level {
        1 => 1.55,
        2 => 1.35,
        3 => 1.18,
        4 => 1.06,
        _ => 1.0,
    }
}

fn flatten_inlines_text(inlines: &[MdInline]) -> String {
    let mut out = String::new();
    for item in inlines {
        match item {
            MdInline::Text(t) | MdInline::Code(t) => out.push_str(t),
            MdInline::InlineMath(tex) => {
                out.push('$');
                out.push_str(tex);
                out.push('$');
            }
            MdInline::Strong(c) | MdInline::Emphasis(c) | MdInline::Strikethrough(c) => {
                out.push_str(&flatten_inlines_text(c));
            }
            MdInline::Citation { label, .. } => out.push_str(label),
            MdInline::SoftBreak => out.push(' '),
            MdInline::HardBreak => out.push('\n'),
        }
    }
    out
}

/// Callback invoked when a trusted citation chip is activated.
pub type CitationHandler = Arc<dyn Fn(SafeCitationTarget, &mut App)>;

/// Shared click, preview, and widget state threaded into rendered assistant Markdown.
pub struct RichRenderCtx<'a> {
    pub id_prefix: &'a str,
    pub rev: u64,
    pub rem_size: Pixels,
    pub streaming: bool,
    pub trusted: &'a Arc<TrustedCitations>,
    pub citation_previews: &'a Arc<BTreeMap<String, CitationPreview>>,
    pub next_seq: &'a Arc<AtomicU64>,
    pub event_sink: &'a Option<SidebarEventSink>,
    pub queued_events: &'a Arc<Mutex<Vec<ChatControllerEnvelope>>>,
    pub on_citation: Option<CitationHandler>,
    pub widget_host: Option<WidgetHost>,
    pub counter: usize,
    /// The selectable text, filled in reading order as the message is drawn.
    pub(crate) pieces: Vec<Piece>,
    /// What of it is selected.
    pub(crate) span: Option<(Spot, Spot)>,
    /// What a block put before the next piece, such as a list marker.
    pub(crate) lead: String,
}

impl RichRenderCtx<'_> {
    /// Registers the next run of text. Returns the selected bytes of it, and whether the
    /// selection goes on past all of it (so the gap after it is part of the selection).
    fn piece(
        &mut self,
        text: SharedString,
        sep: &str,
        at: PieceAt,
    ) -> (std::ops::Range<usize>, bool) {
        let k = self.pieces.len();
        let lead = take_lead(&mut self.lead, sep);
        let range = part(self.span, k, &text);
        let joined = self.span.is_some_and(|(_, to)| k < to.piece) && range == (0..text.len());
        self.pieces.push(Piece { lead, text, at });
        (range, joined)
    }

    /// A run of plain text that can be selected.
    fn run(&mut self, text: String, sep: &str, cx: &App) -> Div {
        let selection = cx.theme().colors.selection;
        let text = SharedString::from(text);
        let styled = StyledText::new(text.clone());
        let (range, joined) = self.piece(text, sep, PieceAt::Text(styled.layout().clone()));
        let highlight = (!range.is_empty() && !joined).then(|| {
            (
                range,
                HighlightStyle {
                    background_color: Some(selection),
                    ..Default::default()
                },
            )
        });
        div()
            .when(joined, |el| el.bg(selection))
            .child(styled.with_highlights(highlight))
    }

    /// A chip, formula, diagram, widget, or code block, selected whole and copied as `text`.
    fn whole(&mut self, text: String, sep: &str, element: AnyElement, cx: &App) -> Div {
        let selection = cx.theme().colors.selection;
        let bounds = Rc::new(Cell::new(Default::default()));
        let (range, _) = self.piece(text.into(), sep, PieceAt::Whole(bounds.clone()));
        div()
            .relative()
            .min_w_0()
            .when(!range.is_empty(), |el| el.bg(selection))
            .child(element)
            .child(
                canvas(move |laid_out, _, _| bounds.set(laid_out), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
    }

    /// Whether the selection goes on past the last piece, so that it covers the space after it.
    fn goes_on(&self) -> bool {
        let next = self.pieces.len();
        self.span.is_some_and(|(from, to)| from.piece < next && next <= to.piece)
    }

    /// What a citation reads as: the chip's words in parentheses.
    fn citation_text(&self, target: &SafeCitationTarget, label: &str) -> String {
        citation_text(self.trusted, self.citation_previews, target, label)
    }
}

/// A run of text with the space after it, which is coloured when the selection goes on past it.
fn spaced(run: Div, space_after: bool, selected: bool, selection: gpui::Hsla) -> Div {
    if !space_after {
        run
    } else if selected {
        div()
            .flex()
            .child(run.min_w_0())
            .child(div().flex_none().w(px(3.5)).bg(selection))
    } else {
        run.pr(px(3.5))
    }
}

fn take_lead(lead: &mut String, sep: &str) -> String {
    if lead.is_empty() {
        sep.to_owned()
    } else {
        std::mem::take(lead)
    }
}

/// Sets what goes before the next block, unless its container already did.
fn separate(lead: &mut String) {
    if lead.is_empty() {
        lead.push_str("\n\n");
    }
}

fn citation_text(
    trusted: &TrustedCitations,
    previews: &BTreeMap<String, CitationPreview>,
    target: &SafeCitationTarget,
    label: &str,
) -> String {
    let shown = previews
        .get(&target.canonical_uri())
        .filter(|_| trusted.allows(target))
        .map_or(label, |preview| preview.short_label.as_str());
    let shown = sanitize_display_text(shown, 48, false);
    if shown.starts_with('(') && shown.ends_with(')') {
        shown
    } else {
        format!("({shown})")
    }
}

fn list_bullet(depth: usize) -> &'static str {
    match depth {
        0 => "•",
        1 => "◦",
        _ => "▪",
    }
}

fn list_marker(ordered_start: Option<u64>, ix: usize, depth: usize) -> String {
    match ordered_start {
        Some(start) => format!("{}.", start + ix as u64),
        None => list_bullet(depth).to_owned(),
    }
}

fn list_copy_lead(ordered_start: Option<u64>, task: Option<bool>, ix: usize, depth: usize) -> String {
    let indent = "  ".repeat(depth);
    match (task, ordered_start) {
        (Some(true), _) => format!("\n{indent}[x] "),
        (Some(false), _) => format!("\n{indent}[ ] "),
        (None, Some(start)) => format!("\n{indent}{}. ", start + ix as u64),
        (None, None) => format!("\n{indent}- "),
    }
}

/// The message as readable text: what selecting all of it in the chat copies. Citations read as
/// their labels, formulas as LaTeX with dollar signs, diagrams as fenced source, and widgets as
/// their plain-text summary.
pub(crate) fn plain_text(
    blocks: &[MdBlock],
    trusted: &TrustedCitations,
    previews: &BTreeMap<String, CitationPreview>,
) -> String {
    struct Plain<'a> {
        out: String,
        lead: String,
        trusted: &'a TrustedCitations,
        previews: &'a BTreeMap<String, CitationPreview>,
    }
    impl Plain<'_> {
        fn push(&mut self, text: &str, sep: &str) {
            let lead = take_lead(&mut self.lead, sep);
            if !self.out.is_empty() {
                self.out.push_str(&lead);
            }
            self.out.push_str(text);
        }

        fn inlines(&mut self, inlines: &[MdInline]) {
            let mut sep = "";
            for (token, space_after) in flow_tokens(inlines, false) {
                match token {
                    FlowToken::Break => {
                        sep = "\n";
                        continue;
                    }
                    FlowToken::Code { text, .. } | FlowToken::Word { text, .. } => {
                        self.push(&text, sep)
                    }
                    FlowToken::InlineMath { tex, .. } => {
                        let text = format!("${tex}$");
                        self.push(&text, sep);
                    }
                    FlowToken::Citation {
                        target,
                        label,
                        trailing_punct,
                    } => {
                        let text = citation_text(self.trusted, self.previews, &target, &label);
                        self.push(&text, sep);
                        if !trailing_punct.is_empty() {
                            self.push(&trailing_punct, "");
                        }
                    }
                }
                sep = if space_after { " " } else { "" };
            }
        }

        fn block(&mut self, block: &MdBlock, list_depth: usize) {
            match block {
                MdBlock::Paragraph(inlines) | MdBlock::Heading { inlines, .. } => {
                    separate(&mut self.lead);
                    self.inlines(inlines);
                }
                MdBlock::CodeBlock { lang, code, .. } => {
                    separate(&mut self.lead);
                    let copy = code_block_copy_text(lang.as_deref(), code);
                    self.push(&copy, "");
                }
                MdBlock::DisplayMath(tex) => {
                    separate(&mut self.lead);
                    let copy = format!("$$\n{tex}\n$$");
                    self.push(&copy, "");
                }
                MdBlock::BlockQuote(inner) => {
                    inner.iter().for_each(|b| self.block(b, list_depth));
                }
                MdBlock::List {
                    ordered_start,
                    items,
                } => {
                    for (ix, item) in items.iter().enumerate() {
                        self.lead = list_copy_lead(*ordered_start, item.task, ix, list_depth);
                        item.blocks
                            .iter()
                            .for_each(|b| self.block(b, list_depth + 1));
                    }
                }
                MdBlock::Table { head, rows, .. } => {
                    self.lead = "\n\n".to_owned();
                    let head = (!head.is_empty()).then_some(head);
                    for (r, row) in head.into_iter().chain(rows).enumerate() {
                        if r > 0 {
                            self.lead.push('\n');
                        }
                        for (c, cell) in row.iter().enumerate() {
                            if c > 0 {
                                self.lead.push('\t');
                            }
                            self.inlines(cell);
                        }
                    }
                }
                MdBlock::Rule => {}
            }
        }
    }
    let mut plain = Plain {
        out: String::new(),
        lead: String::new(),
        trusted,
        previews,
    };
    blocks.iter().for_each(|b| plain.block(b, 0));
    plain.out
}

/// The tokens of a run of inlines, each with whether a space follows it.
fn flow_tokens(inlines: &[MdInline], bold: bool) -> impl Iterator<Item = (FlowToken, bool)> {
    let mut raw = Vec::new();
    flatten_for_flow(inlines, bold, false, false, &mut true, &mut raw);
    let mut tokens = normalize_flow_tokens(raw).into_iter().peekable();
    std::iter::from_fn(move || {
        let token = tokens.next()?;
        let space_after = tokens.peek().is_some_and(|next| !next.is_glued());
        Some((token, space_after))
    })
}

#[derive(Clone)]
enum FlowToken {
    Word {
        text: String,
        bold: bool,
        italic: bool,
        strike: bool,
        /// No space before it in the source, as the comma in `**bold**,`.
        glued: bool,
    },
    Code {
        text: String,
        glued: bool,
    },
    InlineMath {
        tex: String,
        glued: bool,
    },
    Citation {
        target: SafeCitationTarget,
        label: String,
        trailing_punct: String,
    },
    Break,
}

impl FlowToken {
    fn is_glued(&self) -> bool {
        match self {
            Self::Word { glued, .. }
            | Self::Code { glued, .. }
            | Self::InlineMath { glued, .. } => *glued,
            Self::Citation { .. } | Self::Break => false,
        }
    }
}

/// `space` says whether a space stands before the next token.
fn flatten_for_flow(
    inlines: &[MdInline],
    bold: bool,
    italic: bool,
    strike: bool,
    space: &mut bool,
    out: &mut Vec<FlowToken>,
) {
    for node in inlines {
        match node {
            MdInline::Text(t) => {
                *space |= t.starts_with(char::is_whitespace);
                for word in t.split_whitespace() {
                    out.push(FlowToken::Word {
                        text: word.to_owned(),
                        bold,
                        italic,
                        strike,
                        glued: !std::mem::replace(space, true),
                    });
                }
                if !t.is_empty() {
                    *space = t.ends_with(char::is_whitespace);
                }
            }
            MdInline::Strong(c) => flatten_for_flow(c, true, italic, strike, space, out),
            MdInline::Emphasis(c) => flatten_for_flow(c, bold, true, strike, space, out),
            MdInline::Strikethrough(c) => flatten_for_flow(c, bold, italic, true, space, out),
            MdInline::Code(code) => {
                out.push(FlowToken::Code {
                    text: code.clone(),
                    glued: !std::mem::replace(space, false),
                });
            }
            MdInline::InlineMath(tex) => {
                out.push(FlowToken::InlineMath {
                    tex: tex.clone(),
                    glued: !std::mem::replace(space, false),
                });
            }
            MdInline::Citation { target, label } => {
                out.push(FlowToken::Citation {
                    target: target.clone(),
                    label: label.clone(),
                    trailing_punct: String::new(),
                });
                *space = true;
            }
            MdInline::SoftBreak => *space = true,
            MdInline::HardBreak => {
                out.push(FlowToken::Break);
                *space = true;
            }
        }
    }
}

/// Normalizes a flat token stream:
/// 1) Drops wrapping `(` ... `)` when they contain only citations (and `,`/`;`).
/// 2) Attaches leading punctuation (`.` `,` `;` `:` `!` `?`) directly onto the preceding chip.
fn normalize_flow_tokens(mut tokens: Vec<FlowToken>) -> Vec<FlowToken> {
    let mut i = 0usize;
    while i < tokens.len() {
        if matches!(tokens[i], FlowToken::Citation { .. }) {
            let prev_is_open = i > 0
                && matches!(&tokens[i - 1], FlowToken::Word { text, .. } if text == "(" || text.ends_with('('));
            let mut end = i;
            while end + 1 < tokens.len() {
                let sep_ok = matches!(&tokens[end + 1], FlowToken::Word { text, .. } if text == "," || text == ";");
                if sep_ok
                    && end + 2 < tokens.len()
                    && matches!(tokens[end + 2], FlowToken::Citation { .. })
                {
                    end += 2;
                } else {
                    break;
                }
            }
            let next_is_close = end + 1 < tokens.len()
                && matches!(&tokens[end + 1], FlowToken::Word { text, .. } if text == ")" || text.starts_with(')'));
            if prev_is_open && next_is_close {
                if let FlowToken::Word { text, .. } = &mut tokens[i - 1] {
                    text.pop();
                }
                if let FlowToken::Word { text, .. } = &mut tokens[end + 1] {
                    text.remove(0);
                }
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }

    // Remove empty words produced by stripping standalone `(` / `)`.
    tokens.retain(|t| !matches!(t, FlowToken::Word { text, .. } if text.is_empty()));

    // Attach trailing punctuation directly onto the preceding citation chip (zero gap).
    let mut out: Vec<FlowToken> = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if let FlowToken::Word { text, .. } = &tok
            && let Some(FlowToken::Citation { trailing_punct, .. }) = out.last_mut()
            && text
                .chars()
                .all(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'))
        {
            trailing_punct.push_str(text);
            continue;
        }
        if let FlowToken::Word { text, .. } = &tok
            && let Some(FlowToken::Citation { trailing_punct, .. }) = out.last_mut()
        {
            let punct_len = text
                .bytes()
                .take_while(|b| matches!(b, b'.' | b',' | b';' | b':' | b'!' | b'?'))
                .count();
            if punct_len > 0 && punct_len < text.len() {
                trailing_punct.push_str(&text[..punct_len]);
                let mut remainder = tok.clone();
                if let FlowToken::Word { text: rem_t, .. } = &mut remainder {
                    rem_t.drain(..punct_len);
                }
                out.push(remainder);
                continue;
            }
        }
        out.push(tok);
    }
    out
}

/// Renders an assistant Markdown AST with full structure, formulas, diagrams, widgets, and chips.
pub fn render_safe_markdown_ast(
    blocks: &[MdBlock],
    ctx: &mut RichRenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let fg = cx.theme().colors.fg;
    let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(10.));
    for (ix, block) in blocks.iter().enumerate() {
        col = col.child(render_block(block, fg, 0, ix == 0, ctx, cx));
    }
    col.into_any_element()
}

fn render_streaming_placeholder(id: SharedString, label: SharedString, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(label.clone())
        .w_full()
        .min_w_0()
        .px(px(10.))
        .py(px(8.))
        .rounded(theme.radius(Radius::Md))
        .border_1()
        .border_color(colors.border)
        .bg(colors.sunken)
        .text_size(theme.text_size(TextSize::Xs))
        .text_color(colors.fg_muted)
        .child(label)
        .into_any_element()
}

fn render_block(
    block: &MdBlock,
    text_color: gpui::Hsla,
    list_depth: usize,
    is_first: bool,
    ctx: &mut RichRenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let base_rem = theme.text_size(TextSize::Sm);
    let base_px = base_rem.to_pixels(ctx.rem_size);
    match block {
        MdBlock::Paragraph(inlines) => {
            separate(&mut ctx.lead);
            render_inlines(
                inlines,
                base_px,
                base_px * BODY_LINE_HEIGHT,
                false,
                text_color,
                TableAlign::None,
                ctx,
                cx,
            )
        }
        MdBlock::Heading { level, inlines } => {
            let size_px = base_px * heading_scale(*level);
            let line_px = size_px * 1.3;
            let color = if *level >= 6 {
                colors.fg_muted
            } else {
                text_color
            };
            let top_pad = if is_first {
                px(0.)
            } else {
                match level {
                    1 => px(6.),
                    2 => px(5.),
                    3 => px(4.),
                    4 => px(2.),
                    _ => px(0.),
                }
            };
            separate(&mut ctx.lead);
            div()
                .w_full()
                .min_w_0()
                .pt(top_pad)
                .child(render_inlines(
                    inlines,
                    size_px,
                    line_px,
                    true,
                    color,
                    TableAlign::None,
                    ctx,
                    cx,
                ))
                .into_any_element()
        }
        MdBlock::DisplayMath(tex) => {
            ctx.counter += 1;
            let id = SharedString::from(format!("{}-math-{}", ctx.id_prefix, ctx.counter));
            let copy = format!("$$\n{tex}\n$$");
            let rendered = if let Some(el) = crate::math::display(id.clone(), tex, text_color, cx) {
                on_axis(div().id(SharedString::from(format!("{id}-scroll"))))
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .py(px(4.))
                    .flex()
                    .justify_center()
                    .child(el)
                    .into_any_element()
            } else {
                on_axis(div().id(SharedString::from(format!("{id}-fallback"))))
                    .role(Role::Math)
                    .aria_label(tex.clone())
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(theme.radius(Radius::Md))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.sunken)
                    .font_family(theme.mono_family.clone())
                    .text_size(theme.text_size(TextSize::Xs))
                    .line_height(relative(1.5))
                    .text_color(colors.fg_muted)
                    .whitespace_nowrap()
                    .child(tex.clone())
                    .into_any_element()
            };
            separate(&mut ctx.lead);
            ctx.whole(copy, "", rendered, cx)
                .w_full()
                .into_any_element()
        }
        MdBlock::CodeBlock { lang, code, closed } => {
            ctx.counter += 1;
            let id = SharedString::from(format!("{}-cb-{}", ctx.id_prefix, ctx.counter));
            let copy = code_block_copy_text(lang.as_deref(), code);
            separate(&mut ctx.lead);

            if is_mermaid_lang(lang.as_deref()) {
                if !*closed && ctx.streaming {
                    let placeholder = render_streaming_placeholder(
                        id,
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatDrawingDiagram),
                        cx,
                    );
                    return ctx.whole(copy, "", placeholder, cx).w_full().into_any_element();
                }
                if *closed
                    && let Some(drawn) = crate::diagram::diagram(id.clone(), code, cx)
                {
                    return ctx.whole(copy, "", drawn, cx).w_full().into_any_element();
                }
            } else if is_widget_lang(lang.as_deref()) {
                if !*closed && ctx.streaming {
                    let placeholder = render_streaming_placeholder(
                        id,
                        zn_ui_theme::tr(zn_i18n::MsgId::ChatPreparingView),
                        cx,
                    );
                    return ctx.whole(copy, "", placeholder, cx).w_full().into_any_element();
                }
                if *closed
                    && let Some(host) = &ctx.widget_host
                    && let Some(drawn) = crate::widgets::widget(id.clone(), code, host, cx)
                {
                    return ctx.whole(copy, "", drawn, cx).w_full().into_any_element();
                }
            }

            let cb = CodeBlock::new(id, code.clone());
            let cb = match lang {
                Some(l) => cb.language(l.clone()),
                None => cb,
            };
            ctx.whole(copy, "", cb.into_any_element(), cx)
                .w_full()
                .into_any_element()
        }
        MdBlock::BlockQuote(inner) => {
            let mut body = div().flex_1().min_w_0().flex().flex_col().gap(px(6.));
            for (ix, b) in inner.iter().enumerate() {
                body = body.child(render_block(
                    b,
                    colors.fg_muted,
                    list_depth,
                    ix == 0,
                    ctx,
                    cx,
                ));
            }
            div()
                .w_full()
                .min_w_0()
                .pl(px(12.))
                .py(px(2.))
                .border_l_2()
                .border_color(colors.border_strong)
                .text_color(colors.fg_muted)
                .child(body)
                .into_any_element()
        }
        MdBlock::List {
            ordered_start,
            items,
        } => {
            let line_h = base_px * BODY_LINE_HEIGHT;
            let mut list_el = div().w_full().min_w_0().flex().flex_col().gap(px(4.));
            for (ix, item) in items.iter().enumerate() {
                ctx.lead = list_copy_lead(*ordered_start, item.task, ix, list_depth);
                let item_color = if item.task == Some(true) {
                    colors.fg_muted
                } else {
                    text_color
                };
                let marker_el: AnyElement = match item.task {
                    Some(done) => {
                        ctx.counter += 1;
                        div()
                            .id(SharedString::from(format!(
                                "{}-task-{}",
                                ctx.id_prefix, ctx.counter
                            )))
                            .h(line_h)
                            .flex()
                            .items_center()
                            .role(Role::CheckBox)
                            .aria_label(if done {
                    zn_ui_theme::tr(zn_i18n::MsgId::ChatCompletedItem)
                } else {
                    zn_ui_theme::tr(zn_i18n::MsgId::ChatOpenItem)
                })
                            .child(
                                Icon::new(if done {
                                    IconName::SquareCheck
                                } else {
                                    IconName::Square
                                })
                                .size(IconSize::Sm)
                                .color(if done {
                                    colors.accent
                                } else {
                                    colors.fg_subtle
                                }),
                            )
                            .into_any_element()
                    }
                    None => {
                        let marker = list_marker(*ordered_start, ix, list_depth);
                        div()
                            .h(line_h)
                            .flex()
                            .items_center()
                            .text_size(base_px)
                            .text_color(colors.fg_muted)
                            .child(marker)
                            .into_any_element()
                    }
                };
                let mut item_body = div().flex_1().min_w_0().flex().flex_col().gap(px(4.));
                for (b_ix, b) in item.blocks.iter().enumerate() {
                    item_body = item_body.child(render_block(
                        b,
                        item_color,
                        list_depth + 1,
                        b_ix == 0,
                        ctx,
                        cx,
                    ));
                }
                list_el = list_el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(6.))
                        .pl(px(4.))
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(16.))
                                .flex()
                                .justify_end()
                                .child(marker_el),
                        )
                        .child(item_body),
                );
            }
            list_el.into_any_element()
        }
        MdBlock::Table {
            alignments,
            head,
            rows,
        } => {
            ctx.counter += 1;
            let table_id = SharedString::from(format!("{}-tbl-{}", ctx.id_prefix, ctx.counter));
            let col_count = head
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0))
                .max(1);
            let cell_min_w = if col_count >= 4 { px(76.) } else { px(64.) };
            let cell_size_px = theme.text_size(TextSize::Xs).to_pixels(ctx.rem_size);
            let cell_line_px = cell_size_px * 1.45;
            let empty_cell: Vec<MdInline> = Vec::new();

            let mut inner = div().min_w_full().flex().flex_col();
            ctx.lead = "\n\n".to_owned();
            if !head.is_empty() {
                let mut header_row = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .bg(colors.sunken)
                    .border_b_1()
                    .border_color(colors.border);
                for c in 0..col_count {
                    if c > 0 {
                        ctx.lead.push('\t');
                    }
                    let cell = head.get(c).unwrap_or(&empty_cell);
                    let align = alignments.get(c).copied().unwrap_or(TableAlign::None);
                    header_row = header_row.child(
                        div()
                            .flex_1()
                            .min_w(cell_min_w)
                            .px(px(8.))
                            .py(px(5.))
                            .child(render_inlines(
                                cell,
                                cell_size_px,
                                cell_line_px,
                                true,
                                colors.fg,
                                align,
                                ctx,
                                cx,
                            )),
                    );
                }
                inner = inner.child(header_row);
            }
            for (r_ix, row) in rows.iter().enumerate() {
                let mut row_el = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .when(r_ix > 0, |el| el.border_t_1().border_color(colors.border));
                if r_ix > 0 || !head.is_empty() {
                    ctx.lead.push('\n');
                }
                for c in 0..col_count {
                    if c > 0 {
                        ctx.lead.push('\t');
                    }
                    let cell = row.get(c).unwrap_or(&empty_cell);
                    let align = alignments.get(c).copied().unwrap_or(TableAlign::None);
                    row_el = row_el.child(
                        div()
                            .flex_1()
                            .min_w(cell_min_w)
                            .px(px(8.))
                            .py(px(5.))
                            .child(render_inlines(
                                cell,
                                cell_size_px,
                                cell_line_px,
                                false,
                                text_color,
                                align,
                                ctx,
                                cx,
                            )),
                    );
                }
                inner = inner.child(row_el);
            }
            div()
                .w_full()
                .min_w_0()
                .rounded(theme.radius(Radius::Md))
                .border_1()
                .border_color(colors.border)
                .overflow_hidden()
                .child(
                    on_axis(div().id(table_id))
                        .w_full()
                        .min_w_0()
                        .overflow_x_scroll()
                        .child(inner),
                )
                .into_any_element()
        }
        MdBlock::Rule => div()
            .w_full()
            .my(px(4.))
            .h(px(1.))
            .bg(colors.border_strong)
            .into_any_element(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_inlines(
    inlines: &[MdInline],
    text_size: Pixels,
    line_height: Pixels,
    base_bold: bool,
    base_color: gpui::Hsla,
    align: TableAlign,
    ctx: &mut RichRenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    // The space between the lines is part of them, so that a selection has no stripes.
    let line_height = line_height + px(2.);

    let mut row = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .when(align == TableAlign::Center, |e| e.justify_center())
        .when(align == TableAlign::Right, |e| e.justify_end())
        .gap(px(0.));

    let mut sep = "";
    for (tok, space_after) in flow_tokens(inlines, base_bold) {
        let next_sep = if matches!(tok, FlowToken::Break) {
            "\n"
        } else if space_after {
            " "
        } else {
            ""
        };
        match tok {
            FlowToken::Break => {
                row = row.child(div().w_full().h(px(0.)));
            }
            FlowToken::Code { text: code, .. } => {
                let code = div()
                    .px(px(4.))
                    .py(px(0.5))
                    .rounded(theme.radius(Radius::Sm))
                    .bg(colors.sunken)
                    .font_family(theme.mono_family.clone())
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg)
                    .child(ctx.run(code, sep, cx));
                row = row.child(
                    div()
                        .when(space_after, |e| e.pr(px(4.)))
                        .when(space_after && ctx.goes_on(), |e| e.bg(colors.selection))
                        .child(code),
                );
            }
            FlowToken::InlineMath { tex, .. } => {
                ctx.counter += 1;
                let id = SharedString::from(format!("{}-imath-{}", ctx.id_prefix, ctx.counter));
                let copy = format!("${tex}$");
                let math_el = if let Some(el) =
                    crate::math::inline(id.clone(), &tex, text_size, line_height, base_color, cx)
                {
                    el
                } else {
                    div()
                        .id(SharedString::from(format!("{id}-fallback")))
                        .role(Role::Math)
                        .aria_label(tex.clone())
                        .px(px(4.))
                        .py(px(0.5))
                        .rounded(theme.radius(Radius::Sm))
                        .bg(colors.sunken)
                        .font_family(theme.mono_family.clone())
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg_muted)
                        .child(tex)
                        .into_any_element()
                };
                row = row.child(
                    ctx.whole(copy, sep, math_el, cx)
                        .when(space_after, |e| e.pr(px(3.5))),
                );
            }
            FlowToken::Word {
                text,
                bold,
                italic,
                strike,
                glued: _,
            } => {
                row = row.child(
                    spaced(ctx.run(text, sep, cx), space_after, ctx.goes_on(), colors.selection)
                        .text_size(text_size)
                        .line_height(line_height)
                        .text_color(base_color)
                        .when(bold, |e| e.font_weight(FontWeight::BOLD))
                        .when(italic, |e| e.italic())
                        .when(strike, |e| e.line_through()),
                );
            }
            FlowToken::Citation {
                target,
                label,
                trailing_punct,
            } => {
                ctx.counter += 1;
                let read_as = ctx.citation_text(&target, &label);
                let uri = target.canonical_uri();
                let chip_el = if ctx.trusted.allows(&target)
                    && let Some(preview) = ctx.citation_previews.get(&uri)
                {
                    let chip_id =
                        SharedString::from(format!("{}-cite-{}", ctx.id_prefix, ctx.counter));
                    if let Some(on_cite) = ctx.on_citation.clone() {
                        render_citation_chip_with_handler(chip_id, target, preview.clone(), on_cite, cx)
                            .into_any_element()
                    } else {
                        render_citation_chip(
                            chip_id,
                            target,
                            preview.clone(),
                            ctx.rev,
                            ctx.next_seq.clone(),
                            ctx.event_sink.clone(),
                            ctx.queued_events.clone(),
                            cx,
                        )
                        .into_any_element()
                    }
                } else {
                    let shown = sanitize_display_text(&label, 48, false);
                    div()
                        .id(SharedString::from(format!(
                            "{}-cite-unresolved-{}",
                            ctx.id_prefix, ctx.counter
                        )))
                        .text_size(text_size)
                        .line_height(line_height)
                        .text_color(colors.fg_subtle)
                        .tooltip(Tooltip::text(zn_ui_theme::tr(zn_i18n::MsgId::ChatNotFoundInPaper)))
                        .child(shown)
                        .into_any_element()
                };
                let ends = trailing_punct.is_empty();
                let chip_el = ctx
                    .whole(read_as, sep, chip_el, cx)
                    .when(space_after && ends, |e| e.pr(px(3.5)));
                let punct = (!trailing_punct.is_empty()).then(|| {
                    spaced(ctx.run(trailing_punct, "", cx), space_after, ctx.goes_on(), colors.selection)
                        .text_size(text_size)
                        .line_height(line_height)
                        .text_color(base_color)
                });
                row = row.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_nowrap()
                        .items_center()
                        .child(chip_el)
                        .children(punct),
                );
            }
        }
        sep = next_sep;
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn render_citation_chip(
    id: SharedString,
    target: SafeCitationTarget,
    preview: CitationPreview,
    rev: u64,
    next_seq: Arc<AtomicU64>,
    event_sink: Option<SidebarEventSink>,
    queued_events: Arc<Mutex<Vec<ChatControllerEnvelope>>>,
    cx: &App,
) -> impl IntoElement {
    let on_click: CitationHandler = Arc::new(move |target: SafeCitationTarget, _cx: &mut App| {
        let seq = next_seq.fetch_add(1, Ordering::Relaxed);
        let env = ChatControllerEnvelope {
            seq,
            rev,
            event: ChatSidebarEvent::OpenCitation { target },
        };
        if let Some(sink) = &event_sink {
            sink(env.clone());
        }
        let mut guard = queued_events.lock().unwrap_or_else(|p| p.into_inner());
        guard.push(env);
    });
    render_citation_chip_with_handler(id, target, preview, on_click, cx)
}

fn render_citation_chip_with_handler(
    id: SharedString,
    target: SafeCitationTarget,
    preview: CitationPreview,
    on_activate: CitationHandler,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    let short_label = sanitize_display_text(&preview.short_label, 48, false);
    let paper_title = sanitize_display_text(&preview.paper_title, 120, false);
    let section = preview
        .section
        .as_deref()
        .map(|s| format_section_label(&sanitize_display_text(s, 80, false)));
    let page_label = preview
        .page_label
        .as_deref()
        .map(|s| sanitize_display_text(s, 32, false));
    let quote = preview
        .quote
        .as_deref()
        .map(|q| sanitize_display_text(q, 320, true));
    let meta_line = match (section.as_deref(), page_label.as_deref()) {
        (Some(sec), Some(pg)) if !sec.is_empty() && !pg.is_empty() => Some(format!("{sec} · {pg}")),
        (Some(sec), _) if !sec.is_empty() => Some(sec.to_owned()),
        (_, Some(pg)) if !pg.is_empty() => Some(pg.to_owned()),
        _ => None,
    };
    let target_click = target;
    let pill = div()
        .id(SharedString::from(format!("{id}-pill")))
        .role(Role::Link)
        .aria_label(short_label.clone())
        .px_1p5()
        .py(px(1.))
        .rounded_full()
        .border_1()
        .border_color(colors.border)
        .bg(colors.hover)
        .text_size(theme.text_size(TextSize::Xs))
        .text_color(colors.accent)
        .cursor_pointer()
        .hover(|s| s.bg(colors.active).border_color(colors.accent))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(move |_, _, cx| {
            on_activate(target_click.clone(), cx);
        })
        .child(short_label);

    HoverCard::new(id, pill, move |_, cx| {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let mut card = div().w(px(260.)).flex().flex_col().gap(px(4.)).child(
            div()
                .text_size(theme.text_size(TextSize::Xs))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.fg)
                .child(paper_title.clone()),
        );
        if let Some(meta) = meta_line.clone() {
            card = card.child(
                div()
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child(meta),
            );
        }
        if let Some(q) = quote.clone() {
            card = card.child(
                div()
                    .pl(px(8.))
                    .border_l_2()
                    .border_color(colors.accent)
                    .text_size(theme.text_size(TextSize::Xs))
                    .text_color(colors.fg_muted)
                    .child(q),
            );
        }
        card
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_text_keeps_the_spaces_of_the_source() {
        let text = |t: &str| MdInline::Text(t.to_owned());
        let inlines = [
            text("varies the "),
            MdInline::Strong(vec![text("Transformer architecture")]),
            text(", with ("),
            MdInline::Code("d_k".to_owned()),
            text(") and ("),
            MdInline::InlineMath("p < 0.05".to_owned()),
            text(")."),
            MdInline::SoftBreak,
            text("Next"),
        ];
        let mut tokens = Vec::new();
        flatten_for_flow(&inlines, false, false, false, &mut true, &mut tokens);
        let glued_words: Vec<&str> = tokens
            .iter()
            .filter_map(|t| match t {
                FlowToken::Word {
                    text, glued: true, ..
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(glued_words, [",", ")", ")."]);
        assert!(tokens.iter().any(|t| matches!(
            t,
            FlowToken::Code { text, glued: true } if text == "d_k"
        )));
        assert!(tokens.iter().any(|t| matches!(
            t,
            FlowToken::InlineMath { tex, glued: true } if tex == "p < 0.05"
        )));
    }
}
