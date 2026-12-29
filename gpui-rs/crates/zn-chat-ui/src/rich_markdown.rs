//! AST-based Markdown parser and GPUI renderer for assistant messages with inline citation chips.
//!
//! Uses `pulldown-cmark` (the same parser Ely uses) so lists (including nested lists),
//! bold, italic, strikethrough, inline code, headings, tables, block quotes, and
//! multiple paragraphs all keep their full structure when citation chips sit inside them.
//!
//! Security & streaming guarantees:
//! - Raw HTML blocks/inline HTML are dropped/never parsed.
//! - All images are dropped and recorded into [`BlockedImageLog`].
//! - Only broker-trusted `cite:<KEY>[#<locator>]` links become citation chips; all other
//!   links flatten to plain text (`App::open_url` is never invoked).
//! - Unfinished streaming tails (e.g. half a `[label](cite:KEY#L1` link or stray `cite:`
//!   URI prefix) are trimmed before parsing so raw `cite:` addresses never flash on screen.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use ely_chat::CodeBlock;
use ely_core::{
    overlays::HoverCard,
    primitives::Tooltip,
    theme::{ActiveTheme, Radius, TextSize},
};
use gpui::{
    AnyElement, App, Div, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, canvas, div, prelude::FluentBuilder as _, px,
};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::contract::{
    ChatControllerEnvelope, ChatSidebarEvent, CitationPreview, SafeCitationTarget, TrustedCitations,
};
use crate::security::{BlockedImageLog, parse_trusted_citation_uri, sanitize_display_text};
use crate::selection::{Piece, PieceAt, Spot, part};
use crate::sidebar::SidebarEventSink;

/// Maximum blockquote nesting depth preserved in the rendered AST.
const MAX_BLOCKQUOTE_DEPTH: usize = 16;

/// Parsed block node for citation-bearing assistant Markdown.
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
    },
    BlockQuote(Vec<MdBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<Vec<MdBlock>>,
    },
    Table {
        head: Vec<Vec<MdInline>>,
        rows: Vec<Vec<Vec<MdInline>>>,
    },
    Rule,
}

/// Parsed inline node for citation-bearing assistant Markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdInline {
    Text(String),
    Strong(Vec<MdInline>),
    Emphasis(Vec<MdInline>),
    Strikethrough(Vec<MdInline>),
    Code(String),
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

/// Strips incomplete streaming link/URI tails so a partial `[Table 2](cite:ABCD`
/// or bare `cite:ABCD1234#L1` never flashes on screen while streaming.
pub fn trim_incomplete_streaming_cite(raw: &str) -> String {
    let mut s = raw.to_owned();

    // Trim any unclosed `[...](cite:...` tail (no closing `)` yet).
    if let Some(idx) = s.rfind("](cite:")
        && !s[idx..].contains(')')
    {
        if let Some(open_br) = s[..idx].rfind('[') {
            let label = s[open_br + 1..idx].to_owned();
            // Also trim a trailing `(` right before the link if present while streaming.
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

    // Never leak a bare `cite:` substring in plain text (complete or partial).
    if s.contains("cite:") {
        let mut out = String::with_capacity(s.len());
        let mut rest = s.as_str();
        while let Some(pos) = rest.find("cite:") {
            // Keep `cite:` when it is strictly inside a completed markdown link `](cite:...)`.
            if pos >= 2 && &rest[pos - 2..pos] == "](" && rest[pos..].contains(')') {
                let close = rest[pos..].find(')').unwrap();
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

/// Parses untrusted Markdown once into a safe block AST using `pulldown-cmark`.
pub fn parse_safe_markdown_ast(
    raw: &str,
    trusted: &TrustedCitations,
    blocked_images: &BlockedImageLog,
) -> Vec<MdBlock> {
    let cleaned = sanitize_display_text(raw, raw.len().saturating_add(16), true);
    let stream_safe = trim_incomplete_streaming_cite(&cleaned);

    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let parser = Parser::new_ext(&stream_safe, options);

    let mut builder = AstBuilder::new(trusted, blocked_images);
    for event in parser {
        builder.push(event);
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
        MdBlock::List { items, .. } => items.iter().any(|it| ast_has_citations(it)),
        MdBlock::Table { head, rows } => {
            head.iter().any(|c| inlines_have_citations(c))
                || rows
                    .iter()
                    .any(|r| r.iter().any(|c| inlines_have_citations(c)))
        }
        MdBlock::CodeBlock { .. } | MdBlock::Rule => false,
    })
}

fn inlines_have_citations(inlines: &[MdInline]) -> bool {
    inlines.iter().any(|i| match i {
        MdInline::Citation { .. } => true,
        MdInline::Strong(c) | MdInline::Emphasis(c) | MdInline::Strikethrough(c) => {
            inlines_have_citations(c)
        }
        MdInline::Text(_) | MdInline::Code(_) | MdInline::SoftBreak | MdInline::HardBreak => false,
    })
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
    },
    BlockQuote(Vec<MdBlock>),
    List {
        ordered_start: Option<u64>,
        items: Vec<Vec<MdBlock>>,
    },
    ListItem(Vec<MdBlock>),
    Table {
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
    blocks: Vec<BlockFrame>,
    inlines: Vec<InlineFrame>,
    blockquote_depth: usize,
}

impl<'a> AstBuilder<'a> {
    fn new(trusted: &'a TrustedCitations, blocked_images: &'a BlockedImageLog) -> Self {
        Self {
            trusted,
            blocked_images,
            blocks: vec![BlockFrame::Root(Vec::new())],
            inlines: Vec::new(),
            blockquote_depth: 0,
        }
    }

    fn finish(mut self) -> Vec<MdBlock> {
        // Close any unfinished frames cleanly (common while streaming!).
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
                BlockFrame::ListItem(items) => {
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
                BlockFrame::Root(v) | BlockFrame::BlockQuote(v) | BlockFrame::ListItem(v) => {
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
            BlockFrame::CodeBlock { lang, code } => {
                self.push_block(MdBlock::CodeBlock { lang, code });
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
            BlockFrame::ListItem(item_blocks) => {
                if let Some(BlockFrame::List { items, .. }) = self.blocks.last_mut() {
                    items.push(item_blocks);
                } else {
                    for b in item_blocks {
                        self.push_block(b);
                    }
                }
            }
            BlockFrame::Table { head, rows, .. } => {
                self.push_block(MdBlock::Table { head, rows });
            }
            BlockFrame::TableRow(cells) => {
                if let Some(BlockFrame::Table {
                    head,
                    rows,
                    in_head,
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

    fn push(&mut self, event: Event<'_>) {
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
                    let lang = match kind {
                        pulldown_cmark::CodeBlockKind::Fenced(info) => {
                            let first = info.split_whitespace().next().unwrap_or("");
                            (!first.is_empty()).then(|| first.to_owned())
                        }
                        pulldown_cmark::CodeBlockKind::Indented => None,
                    };
                    self.blocks.push(BlockFrame::CodeBlock {
                        lang,
                        code: String::new(),
                    });
                }
                Tag::List(start) => self.blocks.push(BlockFrame::List {
                    ordered_start: start,
                    items: Vec::new(),
                }),
                Tag::Item => self.blocks.push(BlockFrame::ListItem(Vec::new())),
                Tag::Table(_) => self.blocks.push(BlockFrame::Table {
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
                TagEnd::BlockQuote(_) => {
                    if self.blockquote_depth > 0
                        && self
                            .blocks
                            .iter()
                            .any(|f| matches!(f, BlockFrame::BlockQuote(_)))
                    {
                        self.close_block_frame();
                    }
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
            // Block all raw HTML & inline HTML completely.
            Event::Html(_)
            | Event::InlineHtml(_)
            | Event::TaskListMarker(_)
            | Event::FootnoteReference(_) => {}
            Event::InlineMath(m) | Event::DisplayMath(m) => {
                self.push_inline(MdInline::Code(m.into_string()));
            }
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

fn flatten_inlines_text(inlines: &[MdInline]) -> String {
    let mut out = String::new();
    for item in inlines {
        match item {
            MdInline::Text(t) | MdInline::Code(t) => out.push_str(t),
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

/// Shared click/preview state threaded into rendered citation chips.
pub struct RichRenderCtx<'a> {
    pub id_prefix: &'a str,
    pub rev: u64,
    pub trusted: &'a Arc<TrustedCitations>,
    pub citation_previews: &'a Arc<BTreeMap<String, CitationPreview>>,
    pub next_seq: &'a Arc<AtomicU64>,
    pub event_sink: &'a Option<SidebarEventSink>,
    pub queued_events: &'a Arc<Mutex<Vec<ChatControllerEnvelope>>>,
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

    /// A chip or a code block, selected whole and copied as `text`.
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

    /// What a citation reads as: the chip's words in parentheses.
    fn citation_text(&self, target: &SafeCitationTarget, label: &str) -> String {
        citation_text(self.trusted, self.citation_previews, target, label)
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

fn list_marker(ordered_start: Option<u64>, ix: usize) -> String {
    match ordered_start {
        Some(start) => format!("{}.", start + ix as u64),
        None => "•".to_owned(),
    }
}

/// The message as readable text: what selecting all of it in the chat copies. Citations read as
/// their labels, never as `cite:` addresses.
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
                    FlowToken::Code(text) | FlowToken::Word { text, .. } => self.push(&text, sep),
                    FlowToken::Citation {
                        target,
                        label,
                        trailing_punct,
                    } => {
                        let text = citation_text(self.trusted, self.previews, &target, &label);
                        self.push(&text, sep);
                        self.push(&trailing_punct, "");
                    }
                }
                sep = if space_after { " " } else { "" };
            }
        }

        fn block(&mut self, block: &MdBlock) {
            match block {
                MdBlock::Paragraph(inlines) | MdBlock::Heading { inlines, .. } => {
                    separate(&mut self.lead);
                    self.inlines(inlines);
                }
                MdBlock::CodeBlock { code, .. } => {
                    separate(&mut self.lead);
                    self.push(code.trim_end_matches('\n'), "");
                }
                MdBlock::BlockQuote(inner) => inner.iter().for_each(|b| self.block(b)),
                MdBlock::List {
                    ordered_start,
                    items,
                } => {
                    for (ix, item) in items.iter().enumerate() {
                        let marker = list_marker(*ordered_start, ix);
                        self.lead = format!("\n{} ", if marker == "•" { "-" } else { &marker });
                        item.iter().for_each(|b| self.block(b));
                    }
                }
                MdBlock::Table { head, rows } => {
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
    blocks.iter().for_each(|b| plain.block(b));
    plain.out
}

/// The tokens of a run of inlines, each with whether a space follows it.
fn flow_tokens(inlines: &[MdInline], bold: bool) -> impl Iterator<Item = (FlowToken, bool)> {
    let mut raw = Vec::new();
    flatten_for_flow(inlines, bold, false, false, &mut true, &mut raw);
    let mut tokens = normalize_flow_tokens(raw).into_iter().peekable();
    std::iter::from_fn(move || {
        let token = tokens.next()?;
        let space_after = tokens
            .peek()
            .is_some_and(|next| !matches!(next, FlowToken::Word { glued: true, .. }));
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
    Code(String),
    Citation {
        target: SafeCitationTarget,
        label: String,
        trailing_punct: String,
    },
    Break,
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
                out.push(FlowToken::Code(code.clone()));
                *space = false;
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

/// Renders a citation-bearing Markdown AST with full structure and inline chips.
pub fn render_safe_markdown_ast(
    blocks: &[MdBlock],
    ctx: &mut RichRenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(8.));
    for block in blocks {
        col = col.child(render_block(block, ctx, cx));
    }
    col.into_any_element()
}

fn render_block(block: &MdBlock, ctx: &mut RichRenderCtx<'_>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();
    match block {
        MdBlock::Paragraph(inlines) => {
            separate(&mut ctx.lead);
            render_inlines(inlines, TextSize::Sm, false, colors.fg, ctx, cx)
        }
        MdBlock::Heading { level, inlines } => {
            let size = match level {
                1 | 2 => TextSize::Md,
                _ => TextSize::Sm,
            };
            separate(&mut ctx.lead);
            render_inlines(inlines, size, true, colors.fg, ctx, cx)
        }
        MdBlock::CodeBlock { lang, code } => {
            ctx.counter += 1;
            let id = SharedString::from(format!("{}-cb-{}", ctx.id_prefix, ctx.counter));
            let cb = CodeBlock::new(id, code.clone());
            let cb = match lang {
                Some(l) => cb.language(l.clone()),
                None => cb,
            };
            separate(&mut ctx.lead);
            ctx.whole(
                code.trim_end_matches('\n').to_owned(),
                "",
                cb.into_any_element(),
                cx,
            )
            .w_full()
            .into_any_element()
        }
        MdBlock::BlockQuote(inner) => {
            let mut body = div().flex_1().min_w_0().flex().flex_col().gap(px(6.));
            for b in inner {
                body = body.child(render_block(b, ctx, cx));
            }
            div()
                .w_full()
                .pl(px(10.))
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
            let mut list_el = div().w_full().min_w_0().flex().flex_col().gap(px(4.));
            for (ix, item_blocks) in items.iter().enumerate() {
                let marker = list_marker(*ordered_start, ix);
                ctx.lead = format!("\n{} ", if marker == "•" { "-" } else { &marker });
                let mut item_body = div().flex_1().min_w_0().flex().flex_col().gap(px(4.));
                for b in item_blocks {
                    item_body = item_body.child(render_block(b, ctx, cx));
                }
                list_el = list_el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(6.))
                        .pl(px(6.))
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(12.))
                                .text_size(theme.text_size(TextSize::Sm))
                                .text_color(colors.fg_muted)
                                .child(marker),
                        )
                        .child(item_body),
                );
            }
            list_el.into_any_element()
        }
        MdBlock::Table { head, rows } => {
            let mut table = div()
                .w_full()
                .min_w_0()
                .rounded(theme.radius(Radius::Md))
                .border_1()
                .border_color(colors.border)
                .overflow_hidden()
                .flex()
                .flex_col();
            ctx.lead = "\n\n".to_owned();
            if !head.is_empty() {
                let mut header_row = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .bg(colors.sunken)
                    .border_b_1()
                    .border_color(colors.border);
                for (c, cell) in head.iter().enumerate() {
                    if c > 0 {
                        ctx.lead.push('\t');
                    }
                    header_row = header_row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .py(px(5.))
                            .child(render_inlines(cell, TextSize::Xs, true, colors.fg, ctx, cx)),
                    );
                }
                table = table.child(header_row);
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
                for (c, cell) in row.iter().enumerate() {
                    if c > 0 {
                        ctx.lead.push('\t');
                    }
                    row_el = row_el.child(div().flex_1().min_w_0().px(px(8.)).py(px(5.)).child(
                        render_inlines(cell, TextSize::Xs, false, colors.fg, ctx, cx),
                    ));
                }
                table = table.child(row_el);
            }
            table.into_any_element()
        }
        MdBlock::Rule => div()
            .w_full()
            .h(px(1.))
            .bg(colors.border)
            .into_any_element(),
    }
}

fn render_inlines(
    inlines: &[MdInline],
    size: TextSize,
    base_bold: bool,
    base_color: gpui::Hsla,
    ctx: &mut RichRenderCtx<'_>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors.clone();

    let mut row = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(0.))
        .gap_y(px(2.));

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
            FlowToken::Code(code) => {
                row = row.child(
                    div()
                        .when(space_after, |e| e.mr(px(4.)))
                        .px(px(4.))
                        .py(px(0.5))
                        .rounded(theme.radius(Radius::Sm))
                        .bg(colors.sunken)
                        .text_size(theme.text_size(TextSize::Xs))
                        .text_color(colors.fg)
                        .child(ctx.run(code, sep, cx)),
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
                    div()
                        .when(space_after, |e| e.pr(px(3.5)))
                        .text_size(theme.text_size(size))
                        .text_color(base_color)
                        .when(bold, |e| e.font_weight(FontWeight::BOLD))
                        .when(italic, |e| e.italic())
                        .when(strike, |e| e.line_through())
                        .child(ctx.run(text, sep, cx)),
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
                } else {
                    let shown = sanitize_display_text(&label, 48, false);
                    div()
                        .id(SharedString::from(format!(
                            "{}-cite-unresolved-{}",
                            ctx.id_prefix, ctx.counter
                        )))
                        .text_size(theme.text_size(size))
                        .text_color(colors.fg_subtle)
                        .tooltip(Tooltip::text("Not found in this paper"))
                        .child(shown)
                        .into_any_element()
                };
                let chip_el = ctx.whole(read_as, sep, chip_el, cx);
                let punct = (!trailing_punct.is_empty()).then(|| {
                    ctx.run(trailing_punct, "", cx)
                        .text_size(theme.text_size(size))
                        .text_color(base_color)
                });
                row = row.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_nowrap()
                        .items_center()
                        .when(space_after, |e| e.pr(px(3.5)))
                        .child(chip_el)
                        .children(punct),
                );
            }
        }
        sep = next_sep;
    }
    row.into_any_element()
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
            text(", with "),
            MdInline::Code("d_k".to_owned()),
            text("."),
            MdInline::SoftBreak,
            text("Next"),
        ];
        let mut tokens = Vec::new();
        flatten_for_flow(&inlines, false, false, false, &mut true, &mut tokens);
        let glued: Vec<&str> = tokens
            .iter()
            .filter_map(|t| match t {
                FlowToken::Word {
                    text, glued: true, ..
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(glued, [",", "."]);
    }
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
        .role(gpui::Role::Link)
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
        .on_click(move |_, _, _| {
            let seq = next_seq.fetch_add(1, Ordering::Relaxed);
            let env = ChatControllerEnvelope {
                seq,
                rev,
                event: ChatSidebarEvent::OpenCitation {
                    target: target_click.clone(),
                },
            };
            if let Some(sink) = &event_sink {
                sink(env.clone());
            }
            let mut guard = queued_events.lock().unwrap_or_else(|p| p.into_inner());
            guard.push(env);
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
