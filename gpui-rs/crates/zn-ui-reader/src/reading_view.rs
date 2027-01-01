use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::{Arc, RwLock};

use gpui::{
    Anchor, App, Bounds, Div, FontWeight, HighlightStyle, Hsla, InteractiveElement,
    InteractiveText, IntoElement, MouseButton, ObjectFit, ParentElement, Pixels, Point,
    RenderImage, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    StyledText, TextLayout, UnderlineStyle, Window, deferred, div, img, px, rgb,
};
use zn_ui_theme::bidi::{Dir, bidi_isolate, is_rtl, safe_truncate_chars};
use zn_ui_theme::{ColorSchemeId, ThemeTokens, WhenExt, icon, parse_hex_color, with_alpha};

use crate::citations_overlay::{
    ActiveReaderPopover, InternalLinkCard, PdfLinkHit, PopoverAction, PopoverRefView,
};
use crate::pdf_engine::{
    NormalizedRect, PageAppearance, PdfDocumentData, ReaderAnnotation, TextWord,
};
use crate::rtl;
use crate::spacing::{self, word_count};
use crate::tables;
use crate::reading_selection::{
    ReadingBlockRegistry, ReadingSelection, ReadingTextBlock, merge_selection_highlight,
    register_block, snap_to_char_boundary,
};

mod cached_render;
pub(crate) use cached_render::render_reading_view_cached;

/// Cropped rasterized figure or table asset passed in from the Reader view for inline display.
#[derive(Debug, Clone)]
pub struct ReadingFigureAsset {
    pub label: String,
    pub kind: String, // "figure" | "table"
    pub number: usize,
    pub page_index: usize,
    pub caption: String,
    pub image: Option<Arc<RenderImage>>,
}

/// Structured reflowed content block extracted from PDF text layers for scholarly Reading View.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReflowBlock {
    Heading {
        page_index: usize,
        level: u8,
        text: String,
    },
    Paragraph {
        page_index: usize,
        text: String,
        inline_citations: Vec<usize>,
    },
    FigureCallout {
        page_index: usize,
        label: String,
        caption: String,
    },
    Table {
        page_index: usize,
        label: Option<String>,
        caption: Option<String>,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    ReferenceListItem {
        page_index: usize,
        index: usize,
        text: String,
    },
}

/// Typography and column-measure preferences for Reading View.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadingViewOptions {
    /// `"Literata"` | `"Source Serif 4"` | `"Inter"`
    pub font_family: String,
    /// Body font size in pixels (default `17.0`, clamped to `12.0..=28.0`).
    pub font_size: f32,
    /// Reading column maximum width in pixels (`680.0` Narrow, `820.0` Medium, `1020.0` Wide,
    /// or `>= 1400.0` / `<= 0.0` for Full width; default `860.0`).
    pub max_width: f32,
}

impl Default for ReadingViewOptions {
    fn default() -> Self {
        Self {
            font_family: "Literata".to_owned(),
            font_size: 17.0,
            max_width: 860.0,
        }
    }
}

impl ReadingViewOptions {
    pub const MIN_FONT_SIZE: f32 = 12.0;
    pub const MAX_FONT_SIZE: f32 = 28.0;
    pub const MEASURE_NARROW: f32 = 680.0;
    pub const MEASURE_MEDIUM: f32 = 820.0;
    pub const MEASURE_WIDE: f32 = 1020.0;
    pub const MEASURE_FULL: f32 = 2400.0;

    pub fn clamped_font_size(&self) -> f32 {
        self.font_size
            .clamp(Self::MIN_FONT_SIZE, Self::MAX_FONT_SIZE)
    }

    pub fn is_full_width(&self) -> bool {
        self.max_width <= 0.0 || self.max_width >= 1400.0
    }

    pub fn clamped_max_width(&self) -> f32 {
        if self.is_full_width() {
            Self::MEASURE_FULL
        } else {
            self.max_width.clamp(560.0, 1280.0)
        }
    }
}

/// Interactive actions emitted by Reading View typography controls, inline citations,
/// figure/table mentions, and PDF page links.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadingViewAction {
    SetFont(String),
    SetFontSize(f32),
    SetMeasure(f32),
    ClickCitation(usize),
    /// Clicking a "Figure N" / "Table N" mention keeps the reader in Reading View and enlarges
    /// the figure (or shows its card when no picture is available).
    ClickFigureMention { label: String, page_index: usize },
    /// "Recognise text", where the document has none.
    RecogniseText,
    /// Send a figure caption/label to the AI chat composer (only shown while AI chat is enabled).
    AskAiFigure {
        label: String,
        caption: String,
        page_index: usize,
    },
    /// Send a structured table (as Markdown) to the AI chat composer (only shown while AI chat is enabled).
    AskAiTable {
        label: Option<String>,
        caption: String,
        page_index: usize,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// Send an entire section starting at a heading to the AI chat composer (only shown while AI chat is enabled).
    AskAiSection {
        title: String,
        page_index: usize,
    },
    /// Explicit "Open in PDF" control: the only action that leaves Reading View.
    JumpToPdfPage(usize),
    /// Mouse is over an in-text citation; `x`/`y` are window coordinates of the pointer.
    HoverCitation {
        ref_indices: Vec<usize>,
        raw_text: String,
        x: f32,
        y: f32,
    },
    /// Mouse is over a figure / table mention.
    HoverFigure {
        label: String,
        page_index: usize,
        x: f32,
        y: f32,
    },
    /// Right-click on an internal PDF link (theorem, equation, section, footnote): open its
    /// pinned preview card at window coordinates `(x, y)`.
    PreviewInternalLink {
        source_page: usize,
        link_index: usize,
        target_page: usize,
        target_y: Option<f32>,
        x: f32,
        y: f32,
    },
    /// Left-click on an internal PDF link: follow it immediately inside Reading View and record
    /// Back/Forward navigation history.
    ClickInternalLink {
        source_page: usize,
        link_index: usize,
        target_page: usize,
        target_y: Option<f32>,
    },
    /// Right-click on an external URL or DOI link: open its pinned address card at `(x, y)`.
    PreviewExternalLink {
        source_page: usize,
        link_index: usize,
        url: String,
        x: f32,
        y: f32,
    },
    /// Left-click on an external URL or DOI link: open the URL directly.
    ClickExternalLink {
        source_page: usize,
        link_index: usize,
        url: String,
    },
    /// Mouse left every hoverable span.
    HoverEnd,
    /// Mouse entered (`true`) or left (`false`) the floating hover card itself.
    CardHover(bool),
    /// Button pressed inside the floating hover card.
    Popover(PopoverAction),
    /// Click outside a pinned hover card to close it.
    DismissPopover,
    /// Enlarge a figure or table picture in place.
    OpenFigure { label: String, page_index: usize },
    /// Enlarge a structured or rasterized table in place in the Reading View lightbox.
    OpenTable {
        label: String,
        caption: String,
        page_index: usize,
        headers: Vec<(String, bool)>,
        rows: Vec<Vec<(String, bool)>>,
    },
    /// Multiply the open lightbox zoom by `factor` (clamped to `0.25..=6.0`).
    ZoomLightbox(f32),
    /// Reset the open lightbox zoom back to Fit (`None`) and reset pan/scroll.
    ResetLightboxZoom,
    /// Close the enlarged figure.
    CloseFigure,
    /// The Reading View scrolled (wheel, trackpad, or scrollbar). Hover cards close and stay
    /// suppressed until scrolling settles.
    ScrollActivity,
    /// Mouse pressed on selectable text. `offset` is the byte offset into block `block_idx`'s
    /// text, `page_index` the PDF page the block starts on, and `(x, y)` the window position.
    SelectionStart {
        block_idx: usize,
        page_index: usize,
        offset: usize,
        click_count: usize,
        x: f32,
        y: f32,
    },
    /// Mouse moved over selectable text with the button held.
    SelectionUpdate {
        block_idx: usize,
        offset: usize,
        x: f32,
        y: f32,
    },
    /// Mouse released: the selection (if any) is final.
    SelectionEnd {
        x: f32,
        y: f32,
    },
    /// Drop the selection and its floating bar.
    SelectionClear,
    /// Start Read Aloud from the current Reading View text selection.
    ReadAloudFromSelection,
}

/// Structured table data rendered inside [`ReadingLightbox`] when enlarging an extracted table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingLightboxTable {
    pub headers: Vec<(String, bool)>,
    pub rows: Vec<Vec<(String, bool)>>,
}

/// Enlarged figure or table shown over the Reading View.
#[derive(Debug, Clone)]
pub struct ReadingLightbox {
    pub label: String,
    pub caption: String,
    pub page_index: usize,
    pub image: Option<Arc<RenderImage>>,
    pub table: Option<ReadingLightboxTable>,
    /// `None` = Fit, `Some(scale)` = zoomed (`0.25..=6.0`).
    pub zoom: Option<f32>,
}

/// Transient overlays and shared layout state owned by the reader and drawn on top of the
/// Reading View (hover card for citations, figure mentions, internal/external links, and
/// enlarged figure).
pub struct ReadingOverlay<'a> {
    pub popover: Option<&'a ActiveReaderPopover>,
    pub popover_anchor: Option<(f32, f32)>,
    pub popover_pinned: bool,
    pub resolved_refs: Vec<PopoverRefView>,
    pub popover_thumb: Option<Arc<RenderImage>>,
    pub link_card: Option<InternalLinkCard<'a>>,
    pub lightbox: Option<ReadingLightbox>,
    pub lightbox_scroll: &'a ScrollHandle,
    /// Filled while painting: window bounds of each reference-list row, keyed by reference
    /// number, so the reader can scroll to a reference.
    pub ref_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// Text selection to paint over the blocks it covers.
    pub selection: Option<ReadingSelection>,
    /// Filled while painting: the selectable text blocks and their layouts, so the reader can
    /// turn a selection into text.
    pub text_blocks: ReadingBlockRegistry,
    /// Annotation bar for the finished selection, already laid out for its own width.
    pub floating_bar: Option<Div>,
    /// Window position the floating bar opens at.
    pub floating_bar_anchor: Option<(f32, f32)>,
    /// Active Read Aloud sentence highlight `(span_slot, byte_range)` painted over matching text.
    pub read_aloud_highlight: Option<(usize, Range<usize>)>,
    /// Active Read Aloud spoken-word highlight `(span_slot, byte_range)` painted over the sentence highlight.
    pub read_aloud_word_highlight: Option<(usize, Range<usize>)>,
    /// Active Find match highlight `(span_slot, byte_range)` painted in bright orange over the
    /// yellow search highlights without busting Tier-B caches.
    pub active_find_highlight: Option<(usize, Range<usize>)>,
    /// Scanned pages can be recognised: offered where the view says there is no text.
    pub offer_recognition: bool,
    /// Optional AI chat is turned on in Settings; controls visibility of "Ask AI" buttons.
    pub ai_chat_enabled: bool,
}

const ARTICLE_PAD_TOP: f32 = 32.0;
const READING_JUMP_TOP_MARGIN: f32 = 16.0;

/// Anchor metadata for one direct child of the Reading View `article` column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingBlockAnchor {
    /// Direct child index inside the Reading View `article` container.
    pub child_index: usize,
    /// 0-based PDF page this block came from.
    pub page_index: usize,
    /// Heading text if this child represents a section heading (including the document title
    /// banner at child 0 or a synthesized "References" header).
    pub heading: Option<String>,
}

/// Normalize an outline title or Reading View heading for resilient matching:
/// lowercase Unicode characters, keep alphanumerics, and collapse whitespace/punctuation into
/// single ASCII spaces.
pub fn normalize_outline_title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn strip_outline_section_number(norm: &str) -> &str {
    let mut rest = norm;
    let mut stripped_num = false;
    while let Some(first_tok) = rest.split_whitespace().next() {
        if first_tok.chars().all(|c| c.is_ascii_digit()) {
            stripped_num = true;
            rest = rest[first_tok.len()..].trim_start();
        } else {
            break;
        }
    }
    if stripped_num && !rest.is_empty() {
        rest
    } else {
        norm
    }
}

/// 0-based PDF page index of a reflowed Reading View block.
pub fn block_page_index(block: &ReflowBlock) -> usize {
    match block {
        ReflowBlock::Heading { page_index, .. }
        | ReflowBlock::Paragraph { page_index, .. }
        | ReflowBlock::FigureCallout { page_index, .. }
        | ReflowBlock::Table { page_index, .. }
        | ReflowBlock::ReferenceListItem { page_index, .. } => *page_index,
    }
}

/// Match an outline entry (by normalized title text, breaking ties by proximity to
/// `target_page`) to a Reading View anchor, falling back to the first block from
/// `target_page` (or nearest available block so a click never does nothing).
pub fn match_outline_to_reading_anchor(
    anchors: &[ReadingBlockAnchor],
    outline_title: &str,
    target_page: usize,
) -> Option<usize> {
    if anchors.is_empty() {
        return None;
    }

    let needle = normalize_outline_title(outline_title);
    if !needle.is_empty() {
        let needle_unnum = strip_outline_section_number(&needle);
        let needle_compact: String = needle.chars().filter(|c| !c.is_whitespace()).collect();
        let needle_unnum_compact: String =
            needle_unnum.chars().filter(|c| !c.is_whitespace()).collect();

        let mut best: Option<(u8, usize, usize)> = None;
        for anchor in anchors {
            let Some(heading) = anchor.heading.as_deref() else {
                continue;
            };
            let h_norm = normalize_outline_title(heading);
            if h_norm.is_empty() {
                continue;
            }
            let h_unnum = strip_outline_section_number(&h_norm);
            let page_dist = anchor.page_index.abs_diff(target_page);

            let tier = if h_norm == needle {
                Some(0)
            } else {
                let h_compact: String = h_norm.chars().filter(|c| !c.is_whitespace()).collect();
                let h_unnum_compact: String =
                    h_unnum.chars().filter(|c| !c.is_whitespace()).collect();
                if (!needle_compact.is_empty() && h_compact == needle_compact)
                    || (needle_unnum.len() >= 3 && h_unnum == needle_unnum)
                    || (needle_unnum_compact.len() >= 3
                        && h_unnum_compact == needle_unnum_compact)
                {
                    Some(1)
                } else {
                    let (shorter, longer) = if h_unnum.len() <= needle_unnum.len() {
                        (h_unnum, needle_unnum)
                    } else {
                        (needle_unnum, h_unnum)
                    };
                    if shorter.len() >= 5
                        && longer.contains(shorter)
                        && (shorter.len() * 2 >= longer.len() || page_dist <= 1)
                    {
                        Some(2)
                    } else {
                        None
                    }
                }
            };

            if let Some(t) = tier {
                let key = (t, page_dist, anchor.child_index);
                if best.map_or(true, |b| key < b) {
                    best = Some(key);
                }
            }
        }

        if let Some((_, _, child_idx)) = best {
            return Some(child_idx);
        }
    }

    // Fallback 1: first block from the destination page.
    if let Some(a) = anchors.iter().find(|a| a.page_index == target_page) {
        return Some(a.child_index);
    }
    // Fallback 2: earliest block on a subsequent page, else the last block (never no-op).
    if let Some(a) = anchors.iter().find(|a| a.page_index > target_page) {
        return Some(a.child_index);
    }
    anchors.last().map(|a| a.child_index)
}

/// Match an outline entry directly against a slice of reflowed Reading View blocks.
pub fn match_outline_to_reading_block(
    blocks: &[ReflowBlock],
    outline_title: &str,
    target_page: usize,
) -> Option<usize> {
    let anchors: Vec<ReadingBlockAnchor> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| ReadingBlockAnchor {
            child_index: i,
            page_index: block_page_index(b),
            heading: match b {
                ReflowBlock::Heading { text, .. } => Some(text.clone()),
                _ => None,
            },
        })
        .collect();
    match_outline_to_reading_anchor(&anchors, outline_title, target_page)
}

fn reading_scroll_offset_for_anchor(
    child_index: usize,
    child_top: f32,
    child_height: f32,
    intra_frac: f32,
    top_margin: f32,
    max_scroll_y: Option<f32>,
) -> f32 {
    let frac = if intra_frac.is_finite() {
        intra_frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if (child_index == 0 && frac <= 0.0) || !child_top.is_finite() {
        return 0.0;
    }
    let extra = if child_height.is_finite() && child_height > 0.0 {
        child_height * frac
    } else {
        0.0
    };
    let anchor_y = child_top + extra;
    let raw = (anchor_y - top_margin.max(READING_JUMP_TOP_MARGIN)).max(0.0);
    match max_scroll_y {
        Some(max_y) if max_y > 0.0 && max_y.is_finite() => raw.min(max_y),
        _ => raw,
    }
}

fn estimated_child_height(child_tops: &[f32], child_index: usize) -> f32 {
    let Some(&top) = child_tops.get(child_index) else {
        return 0.0;
    };
    child_tops
        .get(child_index + 1)
        .map(|&next| (next - top).max(0.0))
        .unwrap_or(0.0)
}

fn reading_scroll_offset_with_margin(
    child_index: usize,
    child_top: f32,
    top_margin: f32,
    max_scroll_y: Option<f32>,
) -> f32 {
    reading_scroll_offset_for_anchor(child_index, child_top, 0.0, 0.0, top_margin, max_scroll_y)
}

/// Compute the Reading View vertical scroll offset (px, >= 0) for a matched `article` child.
pub fn reading_scroll_offset_for_child(
    child_index: usize,
    child_top: f32,
    max_scroll_y: Option<f32>,
) -> f32 {
    reading_scroll_offset_with_margin(
        child_index,
        child_top,
        READING_JUMP_TOP_MARGIN,
        max_scroll_y,
    )
}

#[derive(Debug, Clone)]
struct ReadingOutlineRequest {
    title: String,
    page: usize,
    y_frac: Option<f32>,
    snippet: Option<String>,
}

struct ReadingNavSlot {
    owner: Weak<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    anchors: Vec<ReadingBlockAnchor>,
    block_texts: Vec<String>,
    ref_index_to_item_idx: HashMap<usize, usize>,
    child_tops: Vec<f32>,
    pending_jump: Option<ReadingOutlineRequest>,
    pending_ref_jump: Option<usize>,
    pending_child_jump: Option<(usize, f32)>,
    /// `(target_item_idx, attempts, top_margin, intra_frac)` to snap to exact measured bounds after mounting an offscreen jump.
    pending_refine_item: Option<(usize, u8, f32, f32)>,
    last_matched: Option<ReadingBlockAnchor>,
}

thread_local! {
    static READING_NAV: RefCell<Vec<ReadingNavSlot>> = const { RefCell::new(Vec::new()) };
}

fn with_reading_nav_slot<R>(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    f: impl FnOnce(&mut ReadingNavSlot) -> R,
) -> R {
    READING_NAV.with(|cell| {
        let mut slots = cell.borrow_mut();
        slots.retain(|s| s.owner.strong_count() > 0);
        let target_ptr = Rc::as_ptr(owner);
        if let Some(pos) = slots.iter().position(|s| s.owner.as_ptr() == target_ptr) {
            f(&mut slots[pos])
        } else {
            slots.push(ReadingNavSlot {
                owner: Rc::downgrade(owner),
                anchors: Vec::new(),
                block_texts: Vec::new(),
                ref_index_to_item_idx: HashMap::new(),
                child_tops: Vec::new(),
                pending_jump: None,
                pending_ref_jump: None,
                pending_child_jump: None,
                pending_refine_item: None,
                last_matched: None,
            });
            let last = slots.len() - 1;
            f(&mut slots[last])
        }
    })
}

fn build_reading_anchors_for_doc(
    doc: &PdfDocumentData,
    title: &str,
) -> (
    Vec<ReadingBlockAnchor>,
    Vec<String>,
    HashMap<usize, usize>,
) {
    let mut blocks = build_structured_blocks(doc);
    let norm_title = normalize_outline_title(title);
    if norm_title.len() >= 12 {
        let mut skip_leading = 0usize;
        for block in &blocks {
            if let ReflowBlock::Heading {
                page_index: 0,
                text,
                ..
            } = block
            {
                let norm_h = normalize_outline_title(text);
                if norm_h.len() >= 6 && norm_title.contains(&norm_h) {
                    skip_leading += 1;
                    continue;
                }
            }
            break;
        }
        if skip_leading > 0 {
            blocks.drain(..skip_leading);
        }
    }

    let mut anchors = Vec::with_capacity(blocks.len() + 2);
    let mut block_texts = Vec::with_capacity(blocks.len() + 2);
    let mut ref_index_to_item_idx: HashMap<usize, usize> = HashMap::new();
    anchors.push(ReadingBlockAnchor {
        child_index: 0,
        page_index: 0,
        heading: Some(title.to_owned()),
    });
    block_texts.push(normalize_outline_title(title));
    let mut next_child_idx = 1usize;
    let mut references_section_started = false;

    for block in blocks {
        match block {
            ReflowBlock::Heading {
                page_index, text, ..
            } => {
                if is_references_heading(&text) {
                    references_section_started = true;
                }
                block_texts.push(normalize_outline_title(&text));
                anchors.push(ReadingBlockAnchor {
                    child_index: next_child_idx,
                    page_index,
                    heading: Some(text),
                });
                next_child_idx += 1;
            }
            ReflowBlock::ReferenceListItem {
                page_index,
                index,
                text,
            } => {
                if !references_section_started {
                    references_section_started = true;
                    anchors.push(ReadingBlockAnchor {
                        child_index: next_child_idx,
                        page_index,
                        heading: Some("References".to_owned()),
                    });
                    block_texts.push("references".to_owned());
                    next_child_idx += 1;
                }
                ref_index_to_item_idx.entry(index).or_insert(next_child_idx);
                anchors.push(ReadingBlockAnchor {
                    child_index: next_child_idx,
                    page_index,
                    heading: None,
                });
                block_texts.push(normalize_outline_title(&text));
                next_child_idx += 1;
            }
            ReflowBlock::Paragraph {
                page_index, text, ..
            } => {
                anchors.push(ReadingBlockAnchor {
                    child_index: next_child_idx,
                    page_index,
                    heading: None,
                });
                block_texts.push(normalize_outline_title(&text));
                next_child_idx += 1;
            }
            ReflowBlock::FigureCallout {
                page_index,
                label,
                caption,
            } => {
                anchors.push(ReadingBlockAnchor {
                    child_index: next_child_idx,
                    page_index,
                    heading: None,
                });
                block_texts.push(normalize_outline_title(&format!("{label} {caption}")));
                next_child_idx += 1;
            }
            ReflowBlock::Table {
                page_index,
                label,
                caption,
                ..
            } => {
                anchors.push(ReadingBlockAnchor {
                    child_index: next_child_idx,
                    page_index,
                    heading: None,
                });
                let summary = format!(
                    "{} {}",
                    label.as_deref().unwrap_or(""),
                    caption.as_deref().unwrap_or("")
                );
                block_texts.push(normalize_outline_title(&summary));
                next_child_idx += 1;
            }
        }
    }
    (anchors, block_texts, ref_index_to_item_idx)
}

fn match_reading_destination(
    anchors: &[ReadingBlockAnchor],
    block_texts: &[String],
    req: &ReadingOutlineRequest,
) -> Option<usize> {
    if anchors.is_empty() {
        return None;
    }
    // 1. If a destination text snippet was provided (internal PDF link), prefer a block on or
    //    adjacent to `req.page` whose text contains it.
    if let Some(raw_snip) = req.snippet.as_deref() {
        let needle = normalize_outline_title(raw_snip);
        if needle.len() >= 4 {
            let mut best: Option<(usize, usize)> = None;
            for (idx, anchor) in anchors.iter().enumerate() {
                let page_dist = anchor.page_index.abs_diff(req.page);
                if page_dist > 1 {
                    continue;
                }
                let Some(norm_block) = block_texts.get(idx) else {
                    continue;
                };
                if norm_block.contains(&needle) {
                    let key = (page_dist, anchor.child_index);
                    if best.is_none_or(|b| key < b) {
                        best = Some(key);
                    }
                }
            }
            if let Some((_, child_idx)) = best {
                return Some(child_idx);
            }
        }
    }
    // 2. Heading match (outline jump or link pointing at a heading).
    if !req.title.trim().is_empty() {
        return match_outline_to_reading_anchor(anchors, &req.title, req.page);
    }
    // 3. Proportional block on `req.page` when `y_frac` is known.
    let on_page: Vec<&ReadingBlockAnchor> = anchors
        .iter()
        .filter(|a| a.page_index == req.page)
        .collect();
    if !on_page.is_empty() {
        if let Some(y) = req.y_frac.filter(|v| v.is_finite()) {
            let pick = ((y.clamp(0.0, 0.999)) * on_page.len() as f32) as usize;
            return Some(on_page[pick.min(on_page.len() - 1)].child_index);
        }
        return Some(on_page[0].child_index);
    }
    match_outline_to_reading_anchor(anchors, "", req.page)
}

fn apply_reading_nav_request(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    req: ReadingOutlineRequest,
    doc: Option<&PdfDocumentData>,
    doc_title: &str,
) -> Option<f32> {
    with_reading_nav_slot(owner, |slot| {
        if !slot.anchors.is_empty() && slot.child_tops.len() >= slot.anchors.len() {
            if let Some(child_idx) =
                match_reading_destination(&slot.anchors, &slot.block_texts, &req)
            {
                if let Some(&top) = slot.child_tops.get(child_idx) {
                    let max_y = f32::from(scroll_handle.max_offset().y);
                    let target_y = reading_scroll_offset_for_child(
                        child_idx,
                        top,
                        (max_y > 0.0).then_some(max_y),
                    );
                    let off = scroll_handle.offset();
                    scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
                    slot.pending_jump = None;
                    slot.pending_ref_jump = None;
                    slot.pending_child_jump = None;
                    slot.pending_refine_item = Some((child_idx, 0, READING_JUMP_TOP_MARGIN, 0.0));
                    slot.last_matched = slot
                        .anchors
                        .iter()
                        .find(|a| a.child_index == child_idx)
                        .cloned();
                    return Some(target_y);
                }
            }
        }

        let (fallback_anchors, fallback_texts) = if !slot.anchors.is_empty() {
            (slot.anchors.clone(), slot.block_texts.clone())
        } else if let Some(d) = doc {
            let (a, t, _) = build_reading_anchors_for_doc(d, doc_title);
            (a, t)
        } else {
            (Vec::new(), Vec::new())
        };
        slot.last_matched =
            match_reading_destination(&fallback_anchors, &fallback_texts, &req)
                .and_then(|idx| fallback_anchors.into_iter().find(|a| a.child_index == idx));
        slot.pending_jump = Some(req);
        slot.pending_ref_jump = None;
        slot.pending_child_jump = None;
        slot.pending_refine_item = None;
        None
    })
}

/// Scroll Reading View to reference `ref_index` even if its row is currently virtualized offscreen.
/// Returns `Some(target_y)` if the reference exists in the Reading View reference list (either
/// scrolled immediately via cached item offsets or queued for the next render), or `None` when
/// the document's Reading View has no entry for `ref_index`.
pub(crate) fn request_reading_reference_jump(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    ref_index: usize,
    doc: Option<&PdfDocumentData>,
    doc_title: &str,
) -> Option<f32> {
    with_reading_nav_slot(owner, |slot| {
        if let Some(&item_idx) = slot.ref_index_to_item_idx.get(&ref_index) {
            if let Some(&top) = slot.child_tops.get(item_idx) {
                let max_y = f32::from(scroll_handle.max_offset().y);
                let target_y = reading_scroll_offset_for_child(
                    item_idx,
                    top,
                    (max_y > 0.0).then_some(max_y),
                );
                let off = scroll_handle.offset();
                scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
                slot.pending_jump = None;
                slot.pending_ref_jump = None;
                slot.pending_child_jump = None;
                slot.pending_refine_item = Some((item_idx, 0, READING_JUMP_TOP_MARGIN, 0.0));
                return Some(target_y);
            }
            slot.pending_jump = None;
            slot.pending_ref_jump = Some(ref_index);
            slot.pending_child_jump = None;
            slot.pending_refine_item = None;
            return Some(0.0);
        }
        if slot.anchors.is_empty()
            && let Some(d) = doc
        {
            let (_, _, ref_map) = build_reading_anchors_for_doc(d, doc_title);
            if ref_map.contains_key(&ref_index) {
                slot.pending_jump = None;
                slot.pending_ref_jump = Some(ref_index);
                slot.pending_child_jump = None;
                slot.pending_refine_item = None;
                return Some(0.0);
            }
        }
        None
    })
}

/// Scroll Reading View cleanly to a specific `child_index` (reusing cached virtualized heights
/// when laid out, or queueing for the next Reading View render otherwise). When
/// `only_if_outside_comfort_zone` is `true`, leaves the viewport untouched if `child_index` is
/// already comfortably visible.
pub(crate) fn request_reading_child_jump(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    child_index: usize,
    only_if_outside_comfort_zone: bool,
) -> Option<f32> {
    request_reading_child_jump_at(
        owner,
        scroll_handle,
        child_index,
        0.0,
        only_if_outside_comfort_zone,
    )
}

/// Scroll Reading View cleanly to `intra_frac` (`0.0..=1.0`) within `child_index`.
pub(crate) fn request_reading_child_jump_at(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    child_index: usize,
    intra_frac: f32,
    only_if_outside_comfort_zone: bool,
) -> Option<f32> {
    let frac = if intra_frac.is_finite() {
        intra_frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    with_reading_nav_slot(owner, |slot| {
        if let Some(&top) = slot.child_tops.get(child_index) {
            let est_h = estimated_child_height(&slot.child_tops, child_index);
            let anchor_y = top + est_h * frac;
            let cur_scroll_y = (-f32::from(scroll_handle.offset().y)).max(0.0);
            let viewport_h = f32::from(scroll_handle.bounds().size.height);
            if only_if_outside_comfort_zone && viewport_h > 1.0 {
                let rel_top = anchor_y - cur_scroll_y;
                if rel_top >= viewport_h * 0.08 && rel_top <= viewport_h * 0.72 {
                    return None;
                }
            }
            let max_y = f32::from(scroll_handle.max_offset().y);
            let top_margin = if viewport_h > 1.0 {
                (viewport_h * 0.22).clamp(READING_JUMP_TOP_MARGIN, 180.0)
            } else {
                READING_JUMP_TOP_MARGIN
            };
            let target_y = reading_scroll_offset_for_anchor(
                child_index,
                top,
                est_h,
                frac,
                top_margin,
                (max_y > 0.0).then_some(max_y),
            );
            let off = scroll_handle.offset();
            scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
            slot.pending_jump = None;
            slot.pending_ref_jump = None;
            slot.pending_child_jump = None;
            slot.pending_refine_item = Some((child_index, 0, top_margin, frac));
            return Some(target_y);
        }
        slot.pending_jump = None;
        slot.pending_ref_jump = None;
        slot.pending_child_jump = Some((child_index, frac));
        slot.pending_refine_item = None;
        None
    })
}

/// Scroll Reading View to the section matching an outline entry (immediately when layout bounds
/// are already measured, or queued to apply right after the next prepaint otherwise).
pub(crate) fn request_reading_outline_jump(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    outline_title: &str,
    target_page: usize,
    doc: Option<&PdfDocumentData>,
    doc_title: &str,
) -> Option<f32> {
    apply_reading_nav_request(
        owner,
        scroll_handle,
        ReadingOutlineRequest {
            title: outline_title.to_owned(),
            page: target_page,
            y_frac: None,
            snippet: None,
        },
        doc,
        doc_title,
    )
}

/// Scroll Reading View to an internal PDF link destination `(target_page, target_y)`, using the
/// destination snippet / nearby outline heading to land on the right block without leaving
/// Reading View.
#[allow(clippy::too_many_arguments)]
pub(crate) fn request_reading_page_jump(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    target_page: usize,
    target_y: Option<f32>,
    snippet: Option<String>,
    heading_title: Option<String>,
    doc: Option<&PdfDocumentData>,
    doc_title: &str,
) -> Option<f32> {
    apply_reading_nav_request(
        owner,
        scroll_handle,
        ReadingOutlineRequest {
            title: heading_title.unwrap_or_default(),
            page: target_page,
            y_frac: target_y,
            snippet,
        },
        doc,
        doc_title,
    )
}

pub(crate) fn clear_pending_reading_jump(owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>) {
    with_reading_nav_slot(owner, |slot| {
        slot.pending_jump = None;
        slot.pending_ref_jump = None;
        slot.pending_child_jump = None;
        slot.pending_refine_item = None;
    });
}

pub(crate) fn last_reading_outline_match(
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
) -> Option<ReadingBlockAnchor> {
    with_reading_nav_slot(owner, |slot| slot.last_matched.clone())
}

// ------------------------------------------------------------------------------------------------
// Multi-column layout detection, table extraction & scholarly reflow block building
// ------------------------------------------------------------------------------------------------

const TOP_FURNITURE_MAX_Y: f32 = 0.065;
const BOTTOM_FURNITURE_MIN_Y: f32 = 0.93;

/// Compact 16-byte mapping from a UTF-8 byte range in reflowed Reading View text back to the
/// originating PDF `(page_index, word_index)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WordByteRun {
    pub byte_start: u32,
    pub byte_end: u32,
    pub page_index: u32,
    pub word_index: u32,
}

/// Cached per-page geometric layout analysis shared between Reading View and Read Aloud.
#[derive(Debug, Clone)]
pub(crate) struct AnalyzedPageLayout {
    flow_lines: Vec<FlowLine>,
    speech_lines: Vec<zn_speech::LayoutLine>,
    has_two_col: bool,
    #[allow(dead_code)]
    multi_region: bool,
}

impl AnalyzedPageLayout {
    pub(crate) fn speech_lines(&self) -> &[zn_speech::LayoutLine] {
        &self.speech_lines
    }

    pub(crate) fn has_two_col(&self) -> bool {
        self.has_two_col
    }

    /// This page without the lines made of the words `taken`. Nothing when a line has such words
    /// and others.
    fn without_words(&self, taken: &[bool]) -> Option<Self> {
        let mut flow_lines: Vec<FlowLine> = Vec::with_capacity(self.flow_lines.len());
        let mut force_break = false;
        for line in &self.flow_lines {
            let count = line.word_indices.iter().filter(|&&i| taken[i]).count();
            if count == 0 {
                let mut line = line.clone();
                line.force_break |= std::mem::take(&mut force_break);
                flow_lines.push(line);
            } else if count == line.word_indices.len() {
                force_break = true;
            } else {
                return None;
            }
        }
        Some(Self {
            flow_lines,
            speech_lines: Vec::new(),
            has_two_col: self.has_two_col,
            multi_region: self.multi_region,
        })
    }
}

/// Thread-safe shared per-page PDF layout analysis cache reused by both Reading View and
/// Read Aloud so XY-Cut++ multi-column, sidebar, gutter, and rotated-margin analysis runs at
/// most once per page.
#[derive(Debug, Clone, Default)]
pub(crate) struct SharedPageLayoutCache(
    Arc<RwLock<HashMap<usize, (usize, Arc<AnalyzedPageLayout>)>>>,
);

impl SharedPageLayoutCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut guard) = self.0.write() {
            guard.clear();
        }
    }
}

/// Analyze a PDF page's layout once and cache the result keyed by `page_index` with `words.len()`
/// validation (lock-free computation on cache miss).
pub(crate) fn analyze_page_layout_cached(
    cache: &SharedPageLayoutCache,
    page_index: usize,
    words: &[TextWord],
) -> Arc<AnalyzedPageLayout> {
    let words_len = words.len();
    if let Ok(guard) = cache.0.read()
        && let Some((cached_len, layout)) = guard.get(&page_index)
        && *cached_len == words_len
    {
        return Arc::clone(layout);
    }
    let analyzed = Arc::new(analyze_page_layout(page_index, words));
    if let Ok(mut guard) = cache.0.write() {
        guard.insert(page_index, (words_len, Arc::clone(&analyzed)));
    }
    analyzed
}

#[derive(Debug, Clone)]
struct VisualRow<'a> {
    y: f32,
    h: f32,
    words: Vec<(usize, &'a TextWord)>,
}

#[derive(Debug, Clone)]
struct LineSegment<'a> {
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
    cy: f32,
    /// Robust line font height (lower median of normal non-superscript word heights).
    h: f32,
    words: Vec<(usize, &'a TextWord)>,
}

#[derive(Debug, Clone)]
struct TableCellSpan {
    x_start: f32,
    x_end: f32,
    text: String,
}

#[derive(Debug, Clone)]
struct FlowLine {
    text: String,
    y: f32,
    h: f32,
    x_start: f32,
    x_end: f32,
    force_break: bool,
    cells: Vec<TableCellSpan>,
    word_indices: Vec<usize>,
    word_runs: Vec<WordByteRun>,
    /// Whether all its words are bold, and whether all are italic.
    bold: bool,
    italic: bool,
    /// The one font of its words, or zero.
    font: u32,
}

fn median_f32(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

fn lower_median_f32(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[(values.len() - 1) / 2])
}

fn weighted_median_f32(pairs: &mut [(f32, usize)]) -> Option<f32> {
    if pairs.is_empty() {
        return None;
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: usize = pairs.iter().map(|(_, w)| (*w).max(1)).sum();
    let half = total / 2;
    let mut acc = 0usize;
    for &(val, w) in pairs.iter() {
        acc += w.max(1);
        if acc > half {
            return Some(val);
        }
    }
    pairs.last().map(|&(val, _)| val)
}

/// Filter out 90°/270°-rotated vertical margin stamps (e.g., publisher download timestamps like
/// `"5 M a r ... 1 5 : 0 3 : 5 8"` or arXiv vertical margin IDs) and vertically stacked 1-char
/// rotated runs before geometric layout segmentation, preserving original indices into `words`.
fn filter_rotated_vertical_runs<'a>(words: &'a [TextWord]) -> Vec<(usize, &'a TextWord)> {
    if words.len() < 5 {
        return words
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.vertical && !w.style.hidden)
            .collect();
    }

    let mut excluded = vec![false; words.len()];

    // Pass 1: explicit PDF text-matrix vertical flag or tall single-word rotated boxes along the
    // extreme left/right margins.
    for (idx, w) in words.iter().enumerate() {
        if w.vertical || w.style.hidden {
            excluded[idx] = true;
            continue;
        }
        let cx = w.x + w.w * 0.5;
        let char_count = w.text.trim().chars().count();
        if (cx < 0.075 || cx > 0.925) && char_count >= 4 && w.h > w.w * 2.2 {
            excluded[idx] = true;
        }
    }

    // Estimate the horizontal span of normal body words inside the page interior.
    let mut body_x0 = f32::INFINITY;
    let mut body_x1 = f32::NEG_INFINITY;
    for (idx, w) in words.iter().enumerate() {
        if excluded[idx] {
            continue;
        }
        let cx = w.x + w.w * 0.5;
        if (0.085..=0.915).contains(&cx) && w.text.trim().chars().count() >= 3 {
            body_x0 = body_x0.min(w.x);
            body_x1 = body_x1.max(w.x + w.w);
        }
    }

    // Pass 2: narrow vertical strips of short (1–2 char) tokens stacked along left/right margins.
    for is_left in [true, false] {
        let mut side_idxs: Vec<usize> = words
            .iter()
            .enumerate()
            .filter_map(|(i, w)| {
                if excluded[i] {
                    return None;
                }
                let cx = w.x + w.w * 0.5;
                let in_side = if is_left { cx < 0.085 } else { cx > 0.915 };
                in_side.then_some(i)
            })
            .collect();
        if side_idxs.len() < 5 {
            continue;
        }
        side_idxs.sort_by(|&a, &b| {
            let ca = words[a].x + words[a].w * 0.5;
            let cb = words[b].x + words[b].w * 0.5;
            ca.total_cmp(&cb)
        });

        let mut strips: Vec<(f32, f32, f32, Vec<usize>)> = Vec::new(); // (min_x0, max_x1, sum_cx, idxs)
        for idx in side_idxs {
            let w = &words[idx];
            let wx0 = w.x;
            let wx1 = w.x + w.w;
            let wcx = (wx0 + wx1) * 0.5;
            let joined = if let Some(last) = strips.last_mut() {
                let mean_cx = last.2 / last.3.len() as f32;
                let new_min = last.0.min(wx0);
                let new_max = last.1.max(wx1);
                if (wcx - mean_cx).abs() <= 0.025 && (new_max - new_min) <= 0.048 {
                    last.0 = new_min;
                    last.1 = new_max;
                    last.2 += wcx;
                    last.3.push(idx);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !joined {
                strips.push((wx0, wx1, wcx, vec![idx]));
            }
        }

        for (min_x0, max_x1, _, strip) in strips {
            if strip.len() < 5 {
                continue;
            }
            let strip_w = max_x1 - min_x0;
            if strip_w > 0.050 {
                continue;
            }
            let mut min_y0 = f32::INFINITY;
            let mut max_y1 = f32::NEG_INFINITY;
            let mut short_count = 0usize;
            let mut alpha_count = 0usize;
            let mut ys: Vec<f32> = Vec::with_capacity(strip.len());
            for &i in &strip {
                let w = &words[i];
                let trimmed = w.text.trim();
                min_y0 = min_y0.min(w.y);
                max_y1 = max_y1.max(w.y + w.h.max(0.004));
                if trimmed.chars().count() <= 2 {
                    short_count += 1;
                }
                if trimmed.chars().any(char::is_alphabetic) {
                    alpha_count += 1;
                }
                ys.push(w.y + w.h * 0.5);
            }
            ys.sort_by(|a, b| a.total_cmp(b));
            let mut distinct_y = 1usize;
            for win in ys.windows(2) {
                if win[1] - win[0] > 0.0025 {
                    distinct_y += 1;
                }
            }
            let y_span = max_y1 - min_y0;
            let strip_cx = (min_x0 + max_x1) * 0.5;
            let extreme_edge = strip_cx < 0.062 || strip_cx > 0.938;
            let separated_from_body = if is_left {
                body_x0.is_finite() && (body_x0 - max_x1) >= 0.012
            } else {
                body_x1.is_finite() && (min_x0 - body_x1) >= 0.012
            };
            if y_span >= 0.045
                && distinct_y >= 5
                && short_count * 10 >= strip.len() * 6
                && (extreme_edge || (separated_from_body && alpha_count >= 2))
            {
                for &i in &strip {
                    excluded[i] = true;
                }
            }
        }
    }

    // Pass 3: interior vertically-stacked 1-char rotated runs (e.g., inset vertical download
    // stamp or rotated chart Y-axis label) that contain alphabetic characters.
    let mut by_cy: Vec<(f32, usize)> = words
        .iter()
        .enumerate()
        .filter_map(|(i, w)| (!excluded[i]).then_some((w.y + w.h * 0.5, i)))
        .collect();
    by_cy.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut isolated_single_chars: Vec<usize> = Vec::new();
    for (pos, &(cy, idx)) in by_cy.iter().enumerate() {
        let w = &words[idx];
        if w.text.trim().chars().count() != 1 {
            continue;
        }
        let wh = w.h.max(0.006);
        let wx0 = w.x;
        let wx1 = w.x + w.w;
        let mut has_horiz_neighbor = false;

        // Scan backward and forward within the local Y window only (O(1) amortized).
        let mut back = pos;
        while back > 0 {
            back -= 1;
            let (ocy, oidx) = by_cy[back];
            if (cy - ocy) > 0.032 {
                break;
            }
            let ow = &words[oidx];
            let tol = wh.max(ow.h.max(0.006)) * 0.55;
            if (cy - ocy).abs() <= tol {
                let h_gap = (ow.x - wx1).max(wx0 - (ow.x + ow.w));
                if h_gap <= 0.025 {
                    has_horiz_neighbor = true;
                    break;
                }
            }
        }
        if !has_horiz_neighbor {
            for &(ocy, oidx) in &by_cy[pos + 1..] {
                if (ocy - cy) > 0.032 {
                    break;
                }
                let ow = &words[oidx];
                let tol = wh.max(ow.h.max(0.006)) * 0.55;
                if (cy - ocy).abs() <= tol {
                    let h_gap = (ow.x - wx1).max(wx0 - (ow.x + ow.w));
                    if h_gap <= 0.025 {
                        has_horiz_neighbor = true;
                        break;
                    }
                }
            }
        }
        if !has_horiz_neighbor {
            isolated_single_chars.push(idx);
        }
    }

    if isolated_single_chars.len() >= 6 {
        isolated_single_chars.sort_by(|&a, &b| {
            let ca = words[a].x + words[a].w * 0.5;
            let cb = words[b].x + words[b].w * 0.5;
            ca.total_cmp(&cb)
        });
        let mut v_clusters: Vec<(f32, f32, f32, Vec<usize>)> = Vec::new();
        for idx in isolated_single_chars {
            let w = &words[idx];
            let wx0 = w.x;
            let wx1 = w.x + w.w;
            let wcx = (wx0 + wx1) * 0.5;
            let joined = if let Some(last) = v_clusters.last_mut() {
                let mean_cx = last.2 / last.3.len() as f32;
                let new_min = last.0.min(wx0);
                let new_max = last.1.max(wx1);
                if (wcx - mean_cx).abs() <= 0.018 && (new_max - new_min) <= 0.032 {
                    last.0 = new_min;
                    last.1 = new_max;
                    last.2 += wcx;
                    last.3.push(idx);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !joined {
                v_clusters.push((wx0, wx1, wcx, vec![idx]));
            }
        }
        for (_, _, _, mut cl) in v_clusters {
            if cl.len() < 6 {
                continue;
            }
            cl.sort_by(|&a, &b| words[a].y.total_cmp(&words[b].y));
            let alpha_count = cl
                .iter()
                .filter(|&&i| words[i].text.chars().any(char::is_alphabetic))
                .count();
            if alpha_count < 3 {
                continue;
            }
            let first = &words[cl[0]];
            let last = &words[*cl.last().unwrap()];
            let y_span = (last.y + last.h) - first.y;
            let mut dys: Vec<f32> = cl
                .windows(2)
                .map(|win| {
                    let cy0 = words[win[0]].y + words[win[0]].h * 0.5;
                    let cy1 = words[win[1]].y + words[win[1]].h * 0.5;
                    (cy1 - cy0).max(0.0)
                })
                .collect();
            let med_dy = median_f32(&mut dys).unwrap_or(1.0);
            if y_span >= 0.05 && med_dy <= 0.022 {
                for &i in &cl {
                    excluded[i] = true;
                }
            }
        }
    }

    words
        .iter()
        .enumerate()
        .filter_map(|(i, w)| (!excluded[i]).then_some((i, w)))
        .collect()
}

fn estimate_page_body_height(words: &[(usize, &TextWord)]) -> f32 {
    let mut hs: Vec<f32> = words
        .iter()
        .filter(|(_, w)| w.h.is_finite() && w.h > 0.004 && w.text.trim().chars().count() >= 2)
        .map(|(_, w)| w.h)
        .collect();
    if hs.is_empty() {
        hs = words
            .iter()
            .filter(|(_, w)| w.h.is_finite() && w.h > 0.002)
            .map(|(_, w)| w.h)
            .collect();
    }
    median_f32(&mut hs).unwrap_or(0.014).clamp(0.006, 0.060)
}

fn group_word_refs_into_visual_rows<'a>(words: &[(usize, &'a TextWord)]) -> Vec<VisualRow<'a>> {
    if words.is_empty() {
        return Vec::new();
    }
    let est_body_h = estimate_page_body_height(words);
    let mut ordered: Vec<(usize, &'a TextWord)> = words.to_vec();
    ordered.sort_by(|(_, a), (_, b)| {
        let ca = a.y + a.h * 0.5;
        let cb = b.y + b.h * 0.5;
        ca.total_cmp(&cb).then_with(|| a.x.total_cmp(&b.x))
    });

    struct Band<'a> {
        sum_cy: f32,
        ref_h: f32,
        y0: f32,
        y1: f32,
        words: Vec<(usize, &'a TextWord)>,
    }

    let mut bands: Vec<Band<'a>> = Vec::new();
    for (orig_idx, w) in ordered {
        let wh = w.h.max(0.006);
        let wy0 = w.y;
        let wy1 = w.y + wh;
        let w_cy = (wy0 + wy1) * 0.5;
        if let Some(last) = bands.last_mut() {
            let band_cy = last.sum_cy / last.words.len() as f32;
            let eff_h = if wh > last.ref_h * 1.8 || last.ref_h > wh * 1.8 {
                last.ref_h.min(wh).max(est_body_h)
            } else {
                last.ref_h.max(wh)
            };
            let overlap = (last.y1.min(wy1) - last.y0.max(wy0)).max(0.0);
            let min_h = last.ref_h.min(wh).max(0.005);
            let belongs = (w_cy - band_cy).abs() <= eff_h * 0.52
                || (overlap >= min_h * 0.45 && (w_cy - band_cy).abs() <= eff_h * 0.72);
            if belongs {
                last.words.push((orig_idx, w));
                last.sum_cy += w_cy;
                if wh >= last.ref_h * 0.65 && wh <= est_body_h * 2.4 {
                    last.y0 = last.y0.min(wy0);
                    last.y1 = last.y1.max(wy1);
                    last.ref_h = last.ref_h.max(wh);
                }
                continue;
            }
        }
        bands.push(Band {
            sum_cy: w_cy,
            ref_h: wh,
            y0: wy0,
            y1: wy1,
            words: vec![(orig_idx, w)],
        });
    }

    let mut rows = Vec::with_capacity(bands.len());
    for mut b in bands {
        b.words.sort_by(|(_, a), (_, b)| a.x.total_cmp(&b.x));
        let h = robust_row_height(&b.words).unwrap_or(b.ref_h);
        // Use the median top-Y of normal-height words so a single glued-superscript word
        // protruding upward does not pull `row.y` up and mask its own protrusion.
        let mut normal_ys: Vec<f32> = b
            .words
            .iter()
            .filter(|(_, w)| w.h >= h * 0.75 && w.h <= h * 1.15)
            .map(|(_, w)| w.y)
            .collect();
        if normal_ys.is_empty() {
            normal_ys = b.words.iter().map(|(_, w)| w.y).collect();
        }
        let row_y = median_f32(&mut normal_ys).unwrap_or(b.y0);
        rows.push(VisualRow {
            y: row_y,
            h,
            words: b.words,
        });
    }
    rows
}

/// Compute a robust font height for a line/segment, immune to a single superscript-inflated word
/// or tiny standalone superscript glyph.
fn robust_row_height(words: &[(usize, &TextWord)]) -> Option<f32> {
    if words.is_empty() {
        return None;
    }
    let max_h = words
        .iter()
        .map(|(_, w)| w.h.max(0.005))
        .fold(0.005f32, f32::max);
    let mut normal_hs: Vec<f32> = words
        .iter()
        .filter(|(_, w)| w.text.trim().chars().count() >= 2 && w.h >= max_h * 0.58)
        .map(|(_, w)| w.h.max(0.006))
        .collect();
    if !normal_hs.is_empty() {
        return lower_median_f32(&mut normal_hs);
    }
    let mut all_hs: Vec<f32> = words.iter().map(|(_, w)| w.h.max(0.006)).collect();
    lower_median_f32(&mut all_hs)
}

// ------------------------------------------------------------------------------------------------
// Superscript numeric citation detection & clean separation
// ------------------------------------------------------------------------------------------------

fn is_superscript_citation_token(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 24 {
        return false;
    }
    let first = s.chars().next();
    let last = s.chars().next_back();
    if !first.is_some_and(|c| c.is_ascii_digit() && c != '0')
        || !last.is_some_and(|c| c.is_ascii_digit())
    {
        return false;
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | '–' | '—' | ' '))
    {
        return false;
    }
    // Reject degenerate leading zeros inside parts or equal range endpoints (e.g. `05`, `5-5`).
    for part in s.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            return false;
        }
        if let Some((a_str, b_str)) = split_range_token(tok) {
            if a_str.starts_with('0') || b_str.starts_with('0') {
                return false;
            }
            let (Some(a), Some(b)) = (parse_citation_number(a_str), parse_citation_number(b_str))
            else {
                return false;
            };
            if b <= a || (b - a) > 20 {
                return false;
            }
        } else {
            if tok.starts_with('0') || parse_citation_number(tok).is_none() {
                return false;
            }
        }
    }
    parse_citation_bracket_contents(s).is_some()
}

fn is_abbreviation_before_period(stem: &str) -> bool {
    let word = stem
        .rsplit(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    word.len() <= 1
        || matches!(
            word.as_str(),
            "fig"
                | "figs"
                | "tab"
                | "tbl"
                | "sec"
                | "secs"
                | "eq"
                | "eqs"
                | "no"
                | "nos"
                | "vol"
                | "vols"
                | "pp"
                | "ch"
                | "art"
                | "ref"
                | "refs"
                | "app"
                | "et"
                | "al"
                | "st"
                | "dr"
                | "mr"
                | "mrs"
                | "ms"
                | "vs"
                | "ver"
                | "rev"
                | "pt"
                | "pts"
                | "ed"
                | "eds"
                | "jan"
                | "feb"
                | "mar"
                | "apr"
                | "jun"
                | "jul"
                | "aug"
                | "sep"
                | "sept"
                | "oct"
                | "nov"
                | "dec"
        )
}

fn is_si_or_math_unit(clean: &str) -> bool {
    let lower = clean.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "cm" | "mm"
            | "km"
            | "dm"
            | "nm"
            | "um"
            | "pm"
            | "fm"
            | "kg"
            | "mg"
            | "ug"
            | "ng"
            | "ml"
            | "ul"
            | "ms"
            | "ns"
            | "us"
            | "hz"
            | "khz"
            | "mhz"
            | "ghz"
            | "pa"
            | "kpa"
            | "mpa"
            | "gpa"
            | "mol"
            | "deg"
            | "rad"
            | "sec"
            | "min"
            | "hr"
            | "px"
            | "pt"
            | "db"
            | "ev"
            | "kev"
            | "mev"
            | "gev"
            | "tev"
            | "kda"
            | "ppm"
            | "ppb"
            | "log"
            | "exp"
            | "sin"
            | "cos"
            | "tan"
            | "max"
            | "lim"
            | "mod"
            | "co"
            | "no"
            | "so"
            | "ch"
            | "nh"
            | "oh"
            | "h2o"
            | "co2"
            | "utf"
            | "sha"
            | "md"
            | "base"
            | "html"
            | "http"
            | "ipv"
            | "arm"
            | "aarch"
            | "riscv"
            | "uint"
            | "int"
            | "float"
            | "bfloat"
            | "ieee"
            | "cuda"
            | "win"
            | "fig"
            | "tab"
            | "tbl"
            | "eq"
            | "vol"
            | "ref"
            | "python"
            | "llama"
            | "web"
    )
}

fn preceding_word_allows_superscript_citation(prev: &str) -> bool {
    let trimmed = prev.trim();
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.to_ascii_lowercase().starts_with("doi:")
    {
        return false;
    }
    let Some(last_ch) = trimmed.chars().next_back() else {
        return false;
    };
    if matches!(
        last_ch,
        ',' | '.' | '?' | '!' | ';' | ')' | '”' | '’' | '"' | '\''
    ) {
        let before_punct = trimmed.trim_end_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | '?' | '!' | ';' | ')' | '”' | '’' | '"' | '\''
            )
        });
        let Some(prev_ch) = before_punct.chars().next_back() else {
            return false;
        };
        if !prev_ch.is_alphabetic() {
            return false;
        }
        if last_ch == '.' && is_abbreviation_before_period(before_punct) {
            return false;
        }
        return true;
    }
    if last_ch.is_alphabetic() {
        let core = trimmed.trim_start_matches(|c: char| {
            matches!(c, '(' | '"' | '“' | '‘' | '\'' | '[' | '{')
        });
        let alpha_count = core.chars().filter(|c| c.is_alphabetic()).count();
        if alpha_count < 2 || is_si_or_math_unit(core) {
            return false;
        }
        // Reject 2-letter lowercase variables/units unless well-known uppercase acronyms like "AI".
        if alpha_count == 2 && !core.chars().all(|c| c.is_ascii_uppercase()) {
            return false;
        }
        return true;
    }
    false
}

/// Split a single `TextWord` that had a superscript citation glued onto it (e.g., `"vision,16"`,
/// `"years,41–44"`, `"politics?10–12"`, `"models15"`, `"illusions22"`).
fn split_glued_superscript_word(
    raw: &str,
    geom_upward_protrusion: bool,
    page_has_sup_cites: bool,
) -> Option<(&str, &str)> {
    let s = raw.trim();
    if s.len() < 4
        || s.contains('[')
        || s.contains(']')
        || s.contains("://")
        || s.contains('/')
        || s.to_ascii_lowercase().starts_with("doi:")
    {
        return None;
    }
    if !s.chars().next_back().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }

    // Walk backwards across trailing citation characters (digits, comma, hyphen/en-dash/em-dash).
    let mut split_idx = s.len();
    for (idx, ch) in s.char_indices().rev() {
        if ch.is_ascii_digit() || matches!(ch, ',' | '-' | '–' | '—') {
            split_idx = idx;
        } else {
            break;
        }
    }
    // Trim any leading separator off the citation suffix so `vision,16` keeps `,` on the stem
    // and `COVID-19` keeps `-` on the stem (which is then rejected below).
    while split_idx < s.len() {
        let Some(ch) = s[split_idx..].chars().next() else {
            break;
        };
        if matches!(ch, ',' | '-' | '–' | '—') {
            split_idx += ch.len_utf8();
        } else {
            break;
        }
    }
    if split_idx == 0 || split_idx >= s.len() {
        return None;
    }
    let stem = &s[..split_idx];
    let suffix = &s[split_idx..];
    if !is_superscript_citation_token(suffix) {
        return None;
    }

    let last_stem_ch = stem.chars().next_back()?;

    // Case 1: punctuation directly followed by glued citation digits (`vision,16`, `years,41–44`,
    // `politics?10–12`, `worlds.17–21`).
    if matches!(
        last_stem_ch,
        ',' | '.' | '?' | '!' | ';' | ')' | '”' | '’' | '"'
    ) {
        let before_punct = stem.trim_end_matches(|c: char| {
            matches!(c, ',' | '.' | '?' | '!' | ';' | ')' | '”' | '’' | '"')
        });
        let prev_ch = before_punct.chars().next_back()?;
        if !prev_ch.is_alphabetic() {
            return None;
        }
        if last_stem_ch == '.' && is_abbreviation_before_period(before_punct) {
            return None;
        }
        return Some((stem, suffix));
    }

    // Case 2: prose word directly followed by glued citation digits (`models15`, `illusions22`).
    if last_stem_ch.is_alphabetic() {
        let has_range_or_list =
            suffix.contains('–') || suffix.contains('—') || suffix.contains(',');
        let core = stem.trim_start_matches(|c: char| {
            matches!(c, '(' | '"' | '“' | '‘' | '\'' | '[' | '{')
        });
        let core_len = core.chars().count();
        if core_len < 3
            || !core
                .chars()
                .all(|c| c.is_alphabetic() || matches!(c, '-' | '\'' | '’'))
        {
            return None;
        }
        if is_si_or_math_unit(core) {
            return None;
        }
        let mut chars = core.chars();
        let first_ch = chars.next()?;
        let rest_all_lower = chars.all(|c| !c.is_alphabetic() || c.is_lowercase());
        let is_all_lower = first_ch.is_lowercase() && rest_all_lower;
        let is_title_case = first_ch.is_uppercase() && rest_all_lower;
        if !(is_all_lower || is_title_case) {
            return None;
        }
        if geom_upward_protrusion || has_range_or_list || (page_has_sup_cites && is_all_lower && core_len >= 4)
        {
            return Some((stem, suffix));
        }
    }
    None
}

/// Detect whether the page uses superscript numeric citations (via standalone elevated small
/// citation tokens, punctuation-glued citations like `"vision,16"`, or upward-protruding glued
/// words).
fn page_has_superscript_citation_evidence(words: &[(usize, &TextWord)], body_h: f32) -> bool {
    let rows = group_word_refs_into_visual_rows(words);
    for row in &rows {
        let line_h = row.h.max(body_h * 0.75);
        let line_y0 = row
            .words
            .iter()
            .filter(|(_, w)| w.h >= line_h * 0.75 && w.h <= line_h * 1.15)
            .map(|(_, w)| w.y)
            .fold(f32::INFINITY, f32::min);
        let line_y0 = if line_y0.is_finite() { line_y0 } else { row.y };
        let line_y1 = line_y0 + line_h;
        let line_cy = line_y0 + line_h * 0.5;

        for (idx, (_, w)) in row.words.iter().enumerate() {
            let trimmed = w.text.trim();
            if idx > 0 {
                let w_cy = w.y + w.h * 0.5;
                let w_y1 = w.y + w.h;
                let is_small_elevated = w.h <= line_h * 0.85
                    && (w_cy < line_cy - line_h * 0.12 || w_y1 < line_y1 - line_h * 0.22);
                if is_small_elevated
                    && is_superscript_citation_token(trimmed)
                    && preceding_word_allows_superscript_citation(&row.words[idx - 1].1.text)
                {
                    return true;
                }
            }
            let geom_protrudes = w.h > line_h * 1.06 && w.y < line_y0 - line_h * 0.03;
            if split_glued_superscript_word(trimmed, geom_protrudes, false).is_some() {
                return true;
            }
        }
    }
    false
}

/// Format a sorted line of words, separating standalone and glued superscript citation numbers
/// into clean bracketed citations (`"models [15]"`, `"years, [41–44]"`), while recording exact
/// PDF word indices and UTF-8 `WordByteRun`s in the formatted string.
fn format_line_words_with_superscripts(
    page_index: usize,
    words: &[(usize, &TextWord)],
    line_h: f32,
    line_y0: f32,
    page_has_sup_cites: bool,
) -> (String, Vec<usize>, Vec<WordByteRun>) {
    let line_y1 = line_y0 + line_h;
    let line_cy = line_y0 + line_h * 0.5;
    let mut out = String::new();
    let mut word_indices: Vec<usize> = Vec::with_capacity(words.len());
    let mut word_runs: Vec<WordByteRun> = Vec::with_capacity(words.len());
    let mut prev_emitted_raw: Option<&str> = None;
    let mut i = 0usize;

    while i < words.len() {
        let (orig_idx, w) = words[i];
        let trimmed = w.text.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Path E1: standalone geometrically-elevated smaller superscript word(s), e.g.,
        // `"models"` + superscript `"15"` or `"years,"` + `"41"`, `"–"`, `"44"`.
        let w_cy = w.y + w.h * 0.5;
        let w_y1 = w.y + w.h;
        let is_elevated_small = w.h <= line_h * 0.85
            && (w_cy < line_cy - line_h * 0.12 || w_y1 < line_y1 - line_h * 0.22);
        if is_elevated_small
            && prev_emitted_raw.is_some_and(preceding_word_allows_superscript_citation)
            && trimmed
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | '–' | '—'))
        {
            let mut combined = trimmed.to_owned();
            let mut end_idx = i + 1;
            let mut last_x1 = w.x + w.w;
            while end_idx < words.len() {
                let (_, nw) = words[end_idx];
                let ntrim = nw.text.trim();
                let nw_cy = nw.y + nw.h * 0.5;
                let nw_y1 = nw.y + nw.h;
                let n_elevated = nw.h <= line_h * 0.85
                    && (nw_cy < line_cy - line_h * 0.12 || nw_y1 < line_y1 - line_h * 0.22);
                if n_elevated
                    && (nw.x - last_x1) <= (line_h * 0.9).max(0.014)
                    && !ntrim.is_empty()
                    && ntrim
                        .chars()
                        .all(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | '–' | '—'))
                {
                    combined.push_str(ntrim);
                    last_x1 = nw.x + nw.w;
                    end_idx += 1;
                } else {
                    break;
                }
            }
            if is_superscript_citation_token(&combined) {
                if !out.is_empty() {
                    out.push(' ');
                }
                let bracket_start = out.len();
                out.push('[');
                let count = end_idx - i;
                for (k, &(w_idx, nw)) in words[i..end_idx].iter().enumerate() {
                    let ntrim = nw.text.trim();
                    let run_start = if k == 0 { bracket_start } else { out.len() };
                    out.push_str(ntrim);
                    if k + 1 == count {
                        out.push(']');
                    }
                    let run_end = out.len();
                    word_indices.push(w_idx);
                    word_runs.push(WordByteRun {
                        byte_start: run_start as u32,
                        byte_end: run_end as u32,
                        page_index: page_index as u32,
                        word_index: w_idx as u32,
                    });
                }
                prev_emitted_raw = None;
                i = end_idx;
                continue;
            }
        }

        // Path E2: glued superscript citation inside a single word (`"models15"`, `"vision,16"`,
        // `"years,41–44"`, `"politics?10–12"`).
        let geom_protrudes = w.h > line_h * 1.06 && w.y < line_y0 - line_h * 0.03;
        if let Some((stem, cite)) =
            split_glued_superscript_word(trimmed, geom_protrudes, page_has_sup_cites)
        {
            if !out.is_empty() && spacing::has_space_between(&out, stem) {
                out.push(' ');
            }
            let run_start = out.len();
            out.push_str(stem);
            out.push_str(" [");
            out.push_str(cite);
            out.push(']');
            let run_end = out.len();
            word_indices.push(orig_idx);
            word_runs.push(WordByteRun {
                byte_start: run_start as u32,
                byte_end: run_end as u32,
                page_index: page_index as u32,
                word_index: orig_idx as u32,
            });
            prev_emitted_raw = None;
            i += 1;
            continue;
        }

        if !out.is_empty() && spacing::has_space_between(&out, trimmed) {
            out.push(' ');
        }
        let run_start = out.len();
        out.push_str(trimmed);
        let run_end = out.len();
        word_indices.push(orig_idx);
        word_runs.push(WordByteRun {
            byte_start: run_start as u32,
            byte_end: run_end as u32,
            page_index: page_index as u32,
            word_index: orig_idx as u32,
        });
        prev_emitted_raw = Some(trimmed);
        i += 1;
    }

    (out, word_indices, word_runs)
}

fn segment_row_into_cells(words: &[(usize, &TextWord)], row_h: f32) -> Vec<TableCellSpan> {
    if words.is_empty() {
        return Vec::new();
    }
    // Normal inter-word space is ~0.25-0.45em; tabular column gaps exceed ~1.5x line height.
    let col_gap_threshold = (row_h * 1.55).max(0.024);
    let mut cells: Vec<TableCellSpan> = Vec::new();
    let mut starts: Vec<usize> = Vec::new();

    for (i, &(_, w)) in words.iter().enumerate() {
        let tok = w.text.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some(last) = cells.last_mut() {
            let gap = w.x - last.x_end;
            if gap <= col_gap_threshold {
                spacing::push_word(&mut last.text, tok);
                last.x_end = last.x_end.max(w.x + w.w);
                continue;
            }
        }
        starts.push(i);
        cells.push(TableCellSpan {
            x_start: w.x,
            x_end: w.x + w.w,
            text: tok.to_owned(),
        });
    }
    for (k, cell) in cells.iter_mut().enumerate() {
        if rtl::has_rtl(&cell.text) {
            let end = starts.get(k + 1).copied().unwrap_or(words.len());
            let mut own: Vec<&TextWord> = words[starts[k]..end].iter().map(|(_, w)| *w).collect();
            rtl::words_in_logical_order(&mut own, false, |w| *w);
            cell.text = spacing::join_words(own.iter().map(|w| w.text.trim()));
        }
    }
    cells
}

// ------------------------------------------------------------------------------------------------
// Step B & C: Gutter-aware LineSegment splitting + Recursive XY-Cut++ with cross-layout pre-masking
// ------------------------------------------------------------------------------------------------

fn build_line_segments<'a>(words: &[(usize, &'a TextWord)]) -> (Vec<LineSegment<'a>>, f32) {
    if words.is_empty() {
        return (Vec::new(), 0.014);
    }
    let est_body_h = estimate_page_body_height(words);
    let rows = group_word_refs_into_visual_rows(words);
    let mut segments: Vec<LineSegment<'a>> = Vec::with_capacity(rows.len());

    for row in rows {
        let gutter_thresh = (row.h * 1.25).clamp(0.015, 0.042);
        let mut cur_words: Vec<(usize, &'a TextWord)> = Vec::new();
        let mut cur_x1 = 0.0f32;

        let flush_seg = |seg_words: Vec<(usize, &'a TextWord)>, out: &mut Vec<LineSegment<'a>>| {
            if seg_words.is_empty() {
                return;
            }
            let h = robust_row_height(&seg_words).unwrap_or(est_body_h);
            let x0 = seg_words
                .iter()
                .map(|(_, w)| w.x)
                .fold(f32::INFINITY, f32::min);
            let x1 = seg_words
                .iter()
                .map(|(_, w)| w.x + w.w)
                .fold(f32::NEG_INFINITY, f32::max);
            let mut y0 = f32::INFINITY;
            let mut y1 = f32::NEG_INFINITY;
            for &(_, w) in &seg_words {
                if w.h >= h * 0.72 && w.h <= h * 1.30 {
                    y0 = y0.min(w.y);
                    y1 = y1.max(w.y + w.h.max(0.006));
                }
            }
            if !y0.is_finite() || !y1.is_finite() {
                y0 = seg_words
                    .iter()
                    .map(|(_, w)| w.y)
                    .fold(f32::INFINITY, f32::min);
                y1 = seg_words
                    .iter()
                    .map(|(_, w)| w.y + w.h.max(0.006))
                    .fold(f32::NEG_INFINITY, f32::max);
            }
            let cy = (y0 + y1) * 0.5;
            out.push(LineSegment {
                x0,
                x1,
                y0,
                y1,
                cy,
                h,
                words: seg_words,
            });
        };

        for (orig_idx, w) in row.words {
            if w.text.trim().is_empty() {
                continue;
            }
            if !cur_words.is_empty() && (w.x - cur_x1) > gutter_thresh {
                flush_seg(std::mem::take(&mut cur_words), &mut segments);
            }
            cur_x1 = if cur_words.is_empty() {
                w.x + w.w
            } else {
                cur_x1.max(w.x + w.w)
            };
            cur_words.push((orig_idx, w));
        }
        flush_seg(cur_words, &mut segments);
    }

    (segments, est_body_h)
}

#[derive(Debug, Clone, Copy)]
struct VerticalCut {
    cut_x: f32,
    left_x0: f32,
    left_x1: f32,
    right_x0: f32,
    right_x1: f32,
}

fn count_distinct_y_rows(segs: &[&LineSegment<'_>], body_h: f32) -> usize {
    if segs.is_empty() {
        return 0;
    }
    let mut cys: Vec<f32> = segs.iter().map(|s| s.cy).collect();
    cys.sort_by(|a, b| a.total_cmp(b));
    let tol = body_h * 0.65;
    let mut rows = 1usize;
    let mut last = cys[0];
    for &cy in &cys[1..] {
        if cy - last > tol {
            rows += 1;
            last = cy;
        }
    }
    rows
}

fn y_bounds(segs: &[&LineSegment<'_>]) -> (f32, f32) {
    let mut y0 = f32::INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for s in segs {
        y0 = y0.min(s.y0);
        y1 = y1.max(s.y1);
    }
    (y0, y1)
}

fn x_bounds(segs: &[&LineSegment<'_>]) -> (f32, f32) {
    let mut x0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    for s in segs {
        x0 = x0.min(s.x0);
        x1 = x1.max(s.x1);
    }
    (x0, x1)
}

/// Group segments into visual Y-rows for tabular vs. multi-column prose classification.
fn group_segments_by_y_row<'s, 'w>(
    segs: &[&'s LineSegment<'w>],
    body_h: f32,
) -> Vec<(f32, Vec<&'s LineSegment<'w>>)> {
    let mut sorted: Vec<&'s LineSegment<'w>> = segs.to_vec();
    sorted.sort_by(|a, b| a.cy.total_cmp(&b.cy).then_with(|| a.x0.total_cmp(&b.x0)));
    let tol = body_h * 0.65;
    let mut rows: Vec<(f32, Vec<&'s LineSegment<'w>>)> = Vec::new();
    for s in sorted {
        if let Some((rcy, rsegs)) = rows.last_mut() {
            if (s.cy - *rcy).abs() <= tol {
                rsegs.push(s);
                continue;
            }
        }
        rows.push((s.cy, vec![s]));
    }
    rows
}

/// Returns `true` when `segs` form a multi-column data table (3+ narrow columns or compact 2-column
/// key-value table) that should stay intact for `try_consume_table_rows` rather than being sliced
/// vertically by XY-Cut++.
fn region_looks_tabular(segs: &[&LineSegment<'_>], body_h: f32) -> bool {
    let rows = group_segments_by_y_row(segs, body_h);
    if rows.len() < 2 {
        return false;
    }
    let mut multi_rows = 0usize;
    let mut three_plus_rows = 0usize;
    let mut total_words = 0usize;
    let mut total_segs = 0usize;
    let mut max_seg_w = 0.0f32;

    for (_, rsegs) in &rows {
        if rsegs.len() >= 2 {
            multi_rows += 1;
            if rsegs.len() >= 3 {
                three_plus_rows += 1;
            }
            for s in rsegs {
                total_words += s.words.len();
                total_segs += 1;
                max_seg_w = max_seg_w.max(s.x1 - s.x0);
            }
        }
    }
    if multi_rows < 2 || total_segs == 0 {
        return false;
    }
    let avg_words = total_words as f32 / total_segs as f32;

    // 3+ column data table (e.g., 4x4 Table 1 in demo PDF, 3-col Benchmark Results).
    if three_plus_rows >= 2
        && three_plus_rows * 2 >= multi_rows
        && avg_words <= 4.5
        && max_seg_w <= 0.34
    {
        return true;
    }
    // Compact 2-column key-value / parameter table (short cells, narrow columns).
    if three_plus_rows == 0 && avg_words <= 2.4 && max_seg_w <= 0.24 {
        return true;
    }
    false
}

/// Whether `segs` are the lines of a justified column: nearly all start and end at the same
/// places. The cells of a table do not, so such a column beside others is text and not a part of
/// the table.
fn is_justified_column(segs: &[&LineSegment<'_>], body_h: f32) -> bool {
    let (x0, x1) = x_bounds(segs);
    if x1 - x0 < 0.15 || count_distinct_y_rows(segs, body_h) < 6 {
        return false;
    }
    let full = segs
        .iter()
        .filter(|s| s.x0 - x0 <= 0.012 && x1 - s.x1 <= 0.008)
        .count();
    full * 3 >= segs.len() * 2
}

/// Whether a region must not be cut into `left` and `right` because it is a table.
fn is_uncut_table(
    region: &[&LineSegment<'_>],
    left: &[&LineSegment<'_>],
    right: &[&LineSegment<'_>],
    body_h: f32,
) -> bool {
    region_looks_tabular(region, body_h)
        && !is_justified_column(left, body_h)
        && !is_justified_column(right, body_h)
}

/// Find the strongest zero-crossing vertical whitespace gutter in `segs` (O(N log N) interval sweep).
fn find_zero_crossing_vertical_cut(
    segs: &[&LineSegment<'_>],
    body_h: f32,
) -> Option<VerticalCut> {
    if segs.len() < 4 {
        return None;
    }
    let tabular = region_looks_tabular(segs, body_h);
    let min_gutter_w = (body_h * 1.20).clamp(0.014, 0.038);
    let mut intervals: Vec<(f32, f32)> = segs.iter().map(|s| (s.x0, s.x1)).collect();
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

    let mut running_max_x1 = intervals[0].1;
    let mut best: Option<(f32, VerticalCut)> = None;

    for &(x0, x1) in &intervals[1..] {
        let gap_w = x0 - running_max_x1;
        if gap_w >= min_gutter_w {
            let cut_x = (running_max_x1 + x0) * 0.5;
            let mut left: Vec<&LineSegment<'_>> = Vec::new();
            let mut right: Vec<&LineSegment<'_>> = Vec::new();
            for &s in segs {
                if s.x1 <= cut_x {
                    left.push(s);
                } else {
                    right.push(s);
                }
            }
            let left_rows = count_distinct_y_rows(&left, body_h);
            let right_rows = count_distinct_y_rows(&right, body_h);
            if left_rows >= 2 && right_rows >= 2 {
                let (ly0, ly1) = y_bounds(&left);
                let (ry0, ry1) = y_bounds(&right);
                let y_overlap = ly1.min(ry1) - ly0.max(ry0);
                let uncut = tabular
                    && !is_justified_column(&left, body_h)
                    && !is_justified_column(&right, body_h);
                if y_overlap > 0.0 && !uncut {
                    let (left_x0, left_x1) = x_bounds(&left);
                    let (right_x0, right_x1) = x_bounds(&right);
                    let score = y_overlap
                        * gap_w.min(0.12)
                        * (left_rows.min(right_rows) as f32).sqrt();
                    let cand = VerticalCut {
                        cut_x,
                        left_x0,
                        left_x1,
                        right_x0,
                        right_x1,
                    };
                    if best.is_none_or(|(bs, _)| score > bs) {
                        best = Some((score, cand));
                    }
                }
            }
        }
        running_max_x1 = running_max_x1.max(x1);
    }

    best.map(|(_, cut)| cut)
}

/// True when `seg` meaningfully spans both sides of `cut_x` (a full-width title, abstract, figure
/// caption, or footer rather than a single-column line poking slightly into the gutter).
fn is_true_spanning_segment(seg: &LineSegment<'_>, cut_x: f32) -> bool {
    seg.x0 < cut_x - 0.030 && seg.x1 > cut_x + 0.030
}

fn segments_have_sidebar_metadata_cues(segs: &[&LineSegment<'_>]) -> bool {
    let mut joined = String::new();
    for s in segs {
        for &(_, w) in &s.words {
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(w.text.trim());
        }
    }
    let lower = joined.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "correspondence",
        "competing interest",
        "conflict of interest",
        "funding",
        "copyright",
        "creative commons",
        "attribution license",
        "reviewing editor",
        "senior editor",
        "orcid",
        "open access",
        "author contribution",
        "data availability",
        "received:",
        "accepted:",
        "published:",
        "citation:",
        "doi:",
    ];
    CUES.iter().any(|cue| lower.contains(cue))
}

fn is_rtl_segments(segs: &[&LineSegment<'_>]) -> bool {
    let mut sample = String::new();
    for s in segs.iter().take(6) {
        for &(_, w) in &s.words {
            if !sample.is_empty() {
                sample.push(' ');
            }
            sample.push_str(&w.text);
        }
    }
    is_rtl(&sample)
}

/// Detect an asymmetric narrow left metadata sidebar beside a wide main body column (e.g., eLife,
/// Nature, PLOS page 1), so Reader Mode places the main body prose before the aside metadata.
fn is_asymmetric_left_sidebar(
    left: &[&LineSegment<'_>],
    right: &[&LineSegment<'_>],
) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let (lx0, lx1) = x_bounds(left);
    let (rx0, rx1) = x_bounds(right);
    let left_w = lx1 - lx0;
    let right_w = rx1 - rx0;
    if left_w > 0.30 || right_w < 0.42 || right_w < left_w * 1.75 {
        return false;
    }
    if segments_have_sidebar_metadata_cues(left) {
        return true;
    }
    let left_chars: usize = left
        .iter()
        .flat_map(|s| s.words.iter())
        .map(|(_, w)| w.text.chars().count())
        .sum();
    let right_chars: usize = right
        .iter()
        .flat_map(|s| s.words.iter())
        .map(|(_, w)| w.text.chars().count())
        .sum();
    let mut l_hs: Vec<f32> = left.iter().map(|s| s.h).collect();
    let mut r_hs: Vec<f32> = right.iter().map(|s| s.h).collect();
    let left_h = median_f32(&mut l_hs).unwrap_or(0.014);
    let right_h = median_f32(&mut r_hs).unwrap_or(0.014);

    (left_h <= right_h * 0.94 && right_chars >= left_chars)
        || (right_w >= left_w * 2.2 && right_chars >= left_chars * 2)
}

/// If a region mixes a 3+-column tabular band with multi-column prose separated by a clear
/// horizontal whitespace gap, split horizontally so the table stays intact while the prose splits.
fn try_split_horizontal_table_boundary<'s, 'w>(
    segs: &[&'s LineSegment<'w>],
    body_h: f32,
) -> Option<(Vec<&'s LineSegment<'w>>, Vec<&'s LineSegment<'w>>)> {
    let rows = group_segments_by_y_row(segs, body_h);
    if rows.len() < 4 {
        return None;
    }
    let has_three_plus = rows.iter().any(|(_, r)| r.len() >= 3);
    let has_two_col_prose = rows
        .iter()
        .any(|(_, r)| r.len() == 2 && r.iter().any(|s| s.words.len() >= 4));
    if !has_three_plus || !has_two_col_prose {
        return None;
    }

    let row_bounds: Vec<(f32, f32, bool)> = rows
        .iter()
        .map(|(_, r)| {
            let (y0, y1) = y_bounds(r);
            (y0, y1, r.len() >= 3)
        })
        .collect();

    let mut best_split: Option<(f32, usize)> = None;
    for idx in 1..rows.len() {
        if row_bounds[idx - 1].2 == row_bounds[idx].2 {
            continue;
        }
        let gap = row_bounds[idx].0 - row_bounds[idx - 1].1;
        if gap >= body_h * 1.35 && best_split.is_none_or(|(bg, _)| gap > bg) {
            best_split = Some((gap, idx));
        }
    }
    let (_, split_row) = best_split?;
    let mut top = Vec::new();
    let mut bot = Vec::new();
    for (i, (_, r)) in rows.into_iter().enumerate() {
        if i < split_row {
            top.extend(r);
        } else {
            bot.extend(r);
        }
    }
    if top.is_empty() || bot.is_empty() {
        return None;
    }
    Some((top, bot))
}

/// Two columns of text below or above a table: split between them, so that the table does not
/// keep the lines of the columns together.
fn try_split_table_from_columns<'s, 'w>(
    segs: &[&'s LineSegment<'w>],
    body_h: f32,
) -> Option<(Vec<&'s LineSegment<'w>>, Vec<&'s LineSegment<'w>>)> {
    const MIN_ROWS: usize = 5;
    let rows = group_segments_by_y_row(segs, body_h);
    if rows.iter().filter(|(_, row)| row.len() >= 3).count() < 2 {
        return None;
    }
    let (x0, x1) = x_bounds(segs);
    let middle = (x0 + x1) * 0.5;
    let crosses = |s: &LineSegment<'_>, x: f32| s.x0 < x && s.x1 > x;
    // How many rows from one end leave a common gap near the middle.
    let columns = |rows: &mut dyn Iterator<Item = &Vec<&'s LineSegment<'w>>>| {
        let rows: Vec<_> = rows.collect();
        let count = |x: f32| {
            rows.iter().take_while(|row| !row.iter().any(|s| crosses(s, x))).count()
        };
        (-8..=8)
            .map(|step| middle + step as f32 * 0.005)
            .map(|x| (count(x), x))
            .max_by_key(|(count, _)| *count)
            .filter(|(count, _)| *count >= MIN_ROWS && *count < rows.len())
    };
    let is_text = |part: &[&LineSegment<'_>], x: f32| {
        [true, false].into_iter().all(|left| {
            let side: Vec<&LineSegment<'_>> =
                part.iter().copied().filter(|s| (s.x1 <= x) == left).collect();
            let (x0, x1) = x_bounds(&side);
            let mut widths: Vec<f32> = side.iter().map(|s| s.x1 - s.x0).collect();
            count_distinct_y_rows(&side, body_h) >= MIN_ROWS
                && x1 - x0 >= 0.2
                && median_f32(&mut widths).is_some_and(|w| w >= (x1 - x0) * 0.7)
        })
    };
    let flat = |rows: &[(f32, Vec<&'s LineSegment<'w>>)]| -> Vec<&'s LineSegment<'w>> {
        rows.iter().flat_map(|(_, row)| row.iter().copied()).collect()
    };
    if let Some((count, x)) = columns(&mut rows.iter().rev().map(|(_, row)| row)) {
        let (above, below) = rows.split_at(rows.len() - count);
        let below = flat(below);
        if is_text(&below, x) {
            return Some((flat(above), below));
        }
    }
    if let Some((count, x)) = columns(&mut rows.iter().map(|(_, row)| row)) {
        let (above, below) = rows.split_at(count);
        let above = flat(above);
        if is_text(&above, x) {
            return Some((above, flat(below)));
        }
    }
    None
}

#[derive(Debug)]
struct PremaskedPlan<'s, 'w> {
    cut_x: f32,
    bands: Vec<(bool, Vec<&'s LineSegment<'w>>)>, // (is_spanning, segs)
    is_symmetric_two_col: bool,
}

/// XY-Cut++ cross-layout pre-masking: locate a vertical column/sidebar gutter even when full-width
/// titles, abstracts, figures, or footers span across the gutter, and partition into horizontal
/// bands around those spanning elements.
fn find_premasked_vertical_split<'s, 'w>(
    segs: &[&'s LineSegment<'w>],
    body_h: f32,
) -> Option<PremaskedPlan<'s, 'w>> {
    if segs.len() < 4 {
        return None;
    }
    let min_gutter_w = (body_h * 1.20).clamp(0.014, 0.038);

    // 96-bin X projection across [0.14, 0.86] to discover candidate gutter positions (both
    // symmetric 2-col around 0.50 and asymmetric sidebars near 0.22–0.34 or 0.66–0.78).
    const BINS: usize = 96;
    let x_min = 0.14f32;
    let x_max = 0.86f32;
    let step = (x_max - x_min) / BINS as f32;

    let mut bin_scores: Vec<(f32, usize, usize, usize)> = Vec::with_capacity(BINS);
    for b in 0..BINS {
        let cx = x_min + (b as f32 + 0.5) * step;
        let mut spanning = 0usize;
        let mut left = 0usize;
        let mut right = 0usize;
        for s in segs {
            if is_true_spanning_segment(s, cx) {
                spanning += 1;
            } else if (s.x0 + s.x1) * 0.5 < cx {
                left += 1;
            } else {
                right += 1;
            }
        }
        if left >= 2 && right >= 2 && spanning < segs.len() {
            bin_scores.push((cx, spanning, left, right));
        }
    }
    if bin_scores.is_empty() {
        return None;
    }

    // Pick up to 8 distinct well-separated candidate X positions with fewest spanning crossings.
    bin_scores.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| (b.2.min(b.3)).cmp(&(a.2.min(a.3))))
    });
    let mut candidates: Vec<f32> = Vec::new();
    for (cx, _, _, _) in bin_scores {
        if candidates.iter().all(|&prev| (prev - cx).abs() >= 0.04) {
            candidates.push(cx);
            if candidates.len() >= 8 {
                break;
            }
        }
    }

    let mut best: Option<(f32, PremaskedPlan<'s, 'w>)> = None;

    for approx_x in candidates {
        // Identify true spanning segments and collect their merged Y intervals.
        let mut span_intervals: Vec<(f32, f32)> = segs
            .iter()
            .filter(|s| is_true_spanning_segment(s, approx_x))
            .map(|s| (s.y0, s.y1))
            .collect();
        span_intervals.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut merged_spans: Vec<(f32, f32)> = Vec::new();
        for (y0, y1) in span_intervals {
            if let Some(last) = merged_spans.last_mut() {
                if y0 <= last.1 + body_h * 0.25 {
                    last.1 = last.1.max(y1);
                    continue;
                }
            }
            merged_spans.push((y0, y1));
        }

        // Partition all segments into alternating (non-spanning, spanning) horizontal bands.
        let mut bands: Vec<(bool, Vec<&'s LineSegment<'w>>)> = Vec::new();
        let mut prev_y = f32::NEG_INFINITY;
        for &(sy0, sy1) in &merged_spans {
            let between: Vec<&'s LineSegment<'w>> = segs
                .iter()
                .copied()
                .filter(|s| s.cy > prev_y && s.cy < sy0 && !is_true_spanning_segment(s, approx_x))
                .collect();
            if !between.is_empty() {
                bands.push((false, between));
            }
            let on_span: Vec<&'s LineSegment<'w>> = segs
                .iter()
                .copied()
                .filter(|s| {
                    (s.cy >= sy0 && s.cy <= sy1)
                        || (is_true_spanning_segment(s, approx_x)
                            && s.y0 <= sy1
                            && s.y1 >= sy0)
                })
                .collect();
            if !on_span.is_empty() {
                bands.push((true, on_span));
            }
            prev_y = sy1;
        }
        let trailing: Vec<&'s LineSegment<'w>> = segs
            .iter()
            .copied()
            .filter(|s| s.cy > prev_y && !is_true_spanning_segment(s, approx_x))
            .collect();
        if !trailing.is_empty() {
            bands.push((false, trailing));
        }

        // Verify at least one non-spanning band genuinely splits into Y-overlapping columns with a
        // clean whitespace gutter and is not a table.
        let mut total_score = 0.0f32;
        let mut refined_x_sum = 0.0f32;
        let mut refined_x_weight = 0.0f32;
        let mut any_symmetric_two_col = false;

        for (is_span, band) in &bands {
            if *is_span || band.len() < 4 {
                continue;
            }
            let left: Vec<&LineSegment<'_>> = band
                .iter()
                .copied()
                .filter(|s| (s.x0 + s.x1) * 0.5 < approx_x)
                .collect();
            let right: Vec<&LineSegment<'_>> = band
                .iter()
                .copied()
                .filter(|s| (s.x0 + s.x1) * 0.5 >= approx_x)
                .collect();
            let left_rows = count_distinct_y_rows(&left, body_h);
            let right_rows = count_distinct_y_rows(&right, body_h);
            if left_rows < 2 || right_rows < 2 || is_uncut_table(band, &left, &right, body_h) {
                continue;
            }
            let (ly0, ly1) = y_bounds(&left);
            let (ry0, ry1) = y_bounds(&right);
            let y_overlap = ly1.min(ry1) - ly0.max(ry0);
            if y_overlap <= 0.0 {
                continue;
            }

            // Verify actual horizontal whitespace gap on rows where left and right co-occur.
            let y_rows = group_segments_by_y_row(band, body_h);
            let mut dual_gaps: Vec<f32> = Vec::new();
            let mut dual_mids: Vec<f32> = Vec::new();
            for (_, rsegs) in &y_rows {
                let max_l = rsegs
                    .iter()
                    .filter(|s| (s.x0 + s.x1) * 0.5 < approx_x)
                    .map(|s| s.x1)
                    .fold(f32::NEG_INFINITY, f32::max);
                let min_r = rsegs
                    .iter()
                    .filter(|s| (s.x0 + s.x1) * 0.5 >= approx_x)
                    .map(|s| s.x0)
                    .fold(f32::INFINITY, f32::min);
                if max_l.is_finite() && min_r.is_finite() {
                    dual_gaps.push(min_r - max_l);
                    dual_mids.push((max_l + min_r) * 0.5);
                }
            }
            let (med_gap, band_cut_x) = if !dual_gaps.is_empty() {
                let clean = dual_gaps
                    .iter()
                    .filter(|&&g| g >= min_gutter_w * 0.85)
                    .count();
                if clean * 10 < dual_gaps.len() * 8 {
                    continue;
                }
                let mg = median_f32(&mut dual_gaps).unwrap_or(0.0);
                let mx = median_f32(&mut dual_mids).unwrap_or(approx_x);
                (mg, mx)
            } else {
                // Non-dual overlapping Y-ranges (e.g., staggered lines across columns): check
                // bounding gap between 90th-percentile left x1 and 10th-percentile right x0.
                let (_, lx1) = x_bounds(&left);
                let (rx0, _) = x_bounds(&right);
                (rx0 - lx1, (lx1 + rx0) * 0.5)
            };
            if med_gap < min_gutter_w {
                continue;
            }

            let (lx0, lx1) = x_bounds(&left);
            let (rx0, rx1) = x_bounds(&right);
            let lw = lx1 - lx0;
            let rw = rx1 - rx0;
            let min_w = lw.min(rw);
            let max_w = lw.max(rw).max(0.001);
            if (0.38..=0.62).contains(&band_cut_x) && min_w >= 0.20 && (min_w / max_w) >= 0.55 {
                any_symmetric_two_col = true;
            }

            let w_band = y_overlap * med_gap.min(0.12) * (left_rows.min(right_rows) as f32).sqrt();
            total_score += w_band;
            refined_x_sum += band_cut_x * w_band;
            refined_x_weight += w_band;
        }

        if total_score > 0.0 && best.as_ref().is_none_or(|(bs, _)| total_score > *bs) {
            let cut_x = if refined_x_weight > 0.0 {
                refined_x_sum / refined_x_weight
            } else {
                approx_x
            };
            best = Some((
                total_score,
                PremaskedPlan {
                    cut_x,
                    bands,
                    is_symmetric_two_col: any_symmetric_two_col,
                },
            ));
        }
    }

    best.map(|(_, plan)| plan)
}

/// Recursive XY-Cut++ layout segmentation returning leaf regions in reading order.
fn xy_cut_segments<'s, 'w>(
    segs: &[&'s LineSegment<'w>],
    body_h: f32,
    depth: usize,
) -> Vec<Vec<&'s LineSegment<'w>>> {
    if segs.is_empty() {
        return Vec::new();
    }
    if segs.len() < 4 || depth >= 8 {
        return vec![segs.to_vec()];
    }

    // Isolate a full-width 3+-column table from adjacent multi-column prose before vertical cuts.
    if let Some((top, bot)) = try_split_horizontal_table_boundary(segs, body_h) {
        let mut out = xy_cut_segments(&top, body_h, depth + 1);
        out.extend(xy_cut_segments(&bot, body_h, depth + 1));
        return out;
    }

    if let Some((top, bot)) = try_split_table_from_columns(segs, body_h) {
        let mut out = xy_cut_segments(&top, body_h, depth + 1);
        out.extend(xy_cut_segments(&bot, body_h, depth + 1));
        return out;
    }

    // 1. Direct zero-crossing vertical gutter cut.
    if let Some(cut) = find_zero_crossing_vertical_cut(segs, body_h) {
        let left: Vec<&'s LineSegment<'w>> = segs
            .iter()
            .copied()
            .filter(|s| s.x1 <= cut.cut_x)
            .collect();
        let right: Vec<&'s LineSegment<'w>> = segs
            .iter()
            .copied()
            .filter(|s| s.x0 >= cut.cut_x)
            .collect();
        if !left.is_empty() && !right.is_empty() {
            let right_first = is_asymmetric_left_sidebar(&left, &right)
                || (is_rtl_segments(&left) && is_rtl_segments(&right));
            let (first, second) = if right_first {
                (right, left)
            } else {
                (left, right)
            };
            let mut out = xy_cut_segments(&first, body_h, depth + 1);
            out.extend(xy_cut_segments(&second, body_h, depth + 1));
            return out;
        }
    }

    // 2. Cross-layout pre-masking for pages mixing full-width spans with multi-column / sidebar bands.
    if let Some(plan) = find_premasked_vertical_split(segs, body_h) {
        let mut out: Vec<Vec<&'s LineSegment<'w>>> = Vec::new();
        // Text over the full width, with the bands between that are no columns (the short last
        // line of a paragraph, a formula): one region, so that its lines stay together.
        let mut one_column: Vec<&'s LineSegment<'w>> = Vec::new();
        for (is_span, band) in plan.bands {
            if band.is_empty() {
                continue;
            }
            if is_span {
                one_column.extend(band);
                continue;
            }
            let (left, right): (Vec<_>, Vec<_>) = band
                .iter()
                .copied()
                .partition(|s| (s.x0 + s.x1) * 0.5 < plan.cut_x);
            if band.len() >= 4 && is_uncut_table(&band, &left, &right, body_h) {
                out.extend((!one_column.is_empty()).then(|| std::mem::take(&mut one_column)));
                out.push(band);
                continue;
            }
            let left_rows = count_distinct_y_rows(&left, body_h);
            let right_rows = count_distinct_y_rows(&right, body_h);
            let y_overlap = if !left.is_empty() && !right.is_empty() {
                let (ly0, ly1) = y_bounds(&left);
                let (ry0, ry1) = y_bounds(&right);
                ly1.min(ry1) - ly0.max(ry0)
            } else {
                0.0
            };
            if band.len() >= 4 && left_rows >= 2 && right_rows >= 2 && y_overlap > 0.0 {
                let right_first = is_asymmetric_left_sidebar(&left, &right)
                    || (is_rtl_segments(&left) && is_rtl_segments(&right));
                let (first, second) = if right_first {
                    (right, left)
                } else {
                    (left, right)
                };
                out.extend((!one_column.is_empty()).then(|| std::mem::take(&mut one_column)));
                out.extend(xy_cut_segments(&first, body_h, depth + 1));
                out.extend(xy_cut_segments(&second, body_h, depth + 1));
                continue;
            }
            let mut parts = if band.len() < segs.len() {
                xy_cut_segments(&band, body_h, depth + 1)
            } else {
                vec![band]
            };
            if parts.len() > 1 {
                out.extend((!one_column.is_empty()).then(|| std::mem::take(&mut one_column)));
                out.append(&mut parts);
            } else {
                one_column.extend(parts.into_iter().flatten());
            }
        }
        out.extend((!one_column.is_empty()).then_some(one_column));
        if !out.is_empty() {
            return out;
        }
    }

    vec![segs.to_vec()]
}

fn detect_two_column_from_segments(seg_refs: &[&LineSegment<'_>], body_h: f32) -> bool {
    if seg_refs.len() < 4 {
        return false;
    }
    if let Some(cut) = find_zero_crossing_vertical_cut(seg_refs, body_h) {
        let lw = cut.left_x1 - cut.left_x0;
        let rw = cut.right_x1 - cut.right_x0;
        let min_w = lw.min(rw);
        let max_w = lw.max(rw).max(0.001);
        if (0.38..=0.62).contains(&cut.cut_x) && min_w >= 0.20 && (min_w / max_w) >= 0.55 {
            return true;
        }
    }
    if let Some(plan) = find_premasked_vertical_split(seg_refs, body_h) {
        return plan.is_symmetric_two_col;
    }
    false
}

/// Detect whether a page's extracted words follow a balanced 2-column academic layout
/// (distinct from single-column prose, narrow metadata sidebars, and 3+ column tables).
pub fn detect_two_column_layout(words: &[TextWord]) -> bool {
    if words.len() < 4 {
        return false;
    }
    let filtered = filter_rotated_vertical_runs(words);
    let (segments, body_h) = build_line_segments(&filtered);
    if segments.len() < 4 {
        return false;
    }
    let seg_refs: Vec<&LineSegment<'_>> = segments.iter().collect();
    detect_two_column_from_segments(&seg_refs, body_h)
}

fn words_subset_to_flow_lines(
    page_index: usize,
    words: &[(usize, &TextWord)],
    first_force_break: bool,
    page_has_sup_cites: bool,
) -> Vec<FlowLine> {
    if words.is_empty() {
        return Vec::new();
    }
    let rows = group_word_refs_into_visual_rows(words);
    let mut lines = Vec::with_capacity(rows.len());
    let rtl = rtl::mostly_rtl(words.iter().map(|(_, w)| w.text.as_str()));

    for (idx, mut row) in rows.into_iter().enumerate() {
        let x_start = row.words.first().map_or(0.0, |(_, w)| w.x);
        let x_end = row
            .words
            .iter()
            .map(|(_, w)| w.x + w.w)
            .fold(0.0f32, f32::max);
        let cells = segment_row_into_cells(&row.words, row.h);
        rtl::words_in_logical_order(&mut row.words, rtl, |(_, w)| *w);
        let (text, word_indices, word_runs) = format_line_words_with_superscripts(
            page_index,
            &row.words,
            row.h,
            row.y,
            page_has_sup_cites,
        );
        if text.is_empty() {
            continue;
        }
        let all = |is: fn(&TextWord) -> bool| {
            let mut words = row
                .words
                .iter()
                .filter(|(_, w)| w.text.chars().any(char::is_alphabetic))
                .peekable();
            words.peek().is_some() && words.all(|(_, w)| is(w))
        };
        let mut fonts = (row.words.iter())
            .filter(|(_, w)| w.text.chars().any(char::is_alphabetic))
            .map(|(_, w)| w.style.font);
        let font = fonts.next().filter(|first| fonts.all(|f| f == *first)).unwrap_or(0);
        lines.push(FlowLine {
            text,
            y: row.y,
            h: row.h,
            x_start,
            x_end,
            force_break: idx == 0 && first_force_break,
            cells,
            word_indices,
            word_runs,
            bold: all(|w| w.style.bold),
            italic: all(|w| w.style.italic),
            font,
        });
    }
    lines
}

fn line_ends_sentence(text: &str) -> bool {
    let mut s = text.trim_end();
    // Strip trailing bracketed numeric citations like `[12]` or `[1–3]` before checking punctuation.
    while let Some(without_close) = s.strip_suffix(']') {
        if let Some(open) = without_close.rfind('[') {
            let inner = &without_close[open + 1..];
            if !inner.is_empty()
                && inner.len() <= 24
                && parse_citation_bracket_contents(inner).is_some()
            {
                s = without_close[..open].trim_end();
                continue;
            }
        }
        break;
    }
    let s = s.trim_end_matches(['"', '\'', '”', '’', ')']);
    s.ends_with(['.', '?', '!', ':', '…', '。', '！', '？'])
}

/// True when transitioning from `prev_line` (end of one XY-Cut leaf) to `cur_line` (start of the
/// next leaf) is a mid-sentence multi-column continuation rather than a structural header, footer,
/// or narrow sidebar boundary, so `zn_speech` can stitch the sentence seamlessly across columns.
fn is_column_continuation_for_speech(
    prev_line: &FlowLine,
    prev_leaf_x: (f32, f32),
    cur_line: &FlowLine,
    cur_leaf_x: (f32, f32),
    body_h: f32,
    page_index: usize,
) -> bool {
    if line_ends_sentence(&prev_line.text) {
        return false;
    }
    // Jumping from bottom of one column to top of the next column moves upward.
    if cur_line.y >= prev_line.y - body_h * 0.5 {
        return false;
    }
    let (px0, px1) = prev_leaf_x;
    let (cx0, cx1) = cur_leaf_x;
    let disjoint = px1 <= cx0 + 0.02 || cx1 <= px0 + 0.02;
    if !disjoint {
        return false;
    }
    let pw = (px1 - px0).max(0.0);
    let cw = (cx1 - cx0).max(0.0);
    let min_w = pw.min(cw);
    let max_w = pw.max(cw).max(0.001);
    if min_w < 0.20 || (min_w / max_w) < 0.55 {
        return false;
    }
    let h_ratio = cur_line.h.max(0.004) / prev_line.h.max(0.004);
    if !(0.78..=1.28).contains(&h_ratio) {
        return false;
    }
    if detect_heading_level(&prev_line.text, prev_line.h, body_h, page_index, false).is_some()
        || detect_heading_level(&cur_line.text, cur_line.h, body_h, page_index, false).is_some()
        || parse_figure_callout(&cur_line.text).is_some()
    {
        return false;
    }
    true
}

fn analyze_page_layout(page_index: usize, words: &[TextWord]) -> AnalyzedPageLayout {
    if words.is_empty() {
        return AnalyzedPageLayout {
            flow_lines: Vec::new(),
            speech_lines: Vec::new(),
            has_two_col: false,
            multi_region: false,
        };
    }
    let filtered = filter_rotated_vertical_runs(words);
    if filtered.is_empty() {
        return AnalyzedPageLayout {
            flow_lines: Vec::new(),
            speech_lines: Vec::new(),
            has_two_col: false,
            multi_region: false,
        };
    }
    let (segments, body_h) = build_line_segments(&filtered);
    if segments.is_empty() {
        return AnalyzedPageLayout {
            flow_lines: Vec::new(),
            speech_lines: Vec::new(),
            has_two_col: false,
            multi_region: false,
        };
    }

    let page_has_sup_cites = page_has_superscript_citation_evidence(&filtered, body_h);
    let seg_refs: Vec<&LineSegment<'_>> = segments.iter().collect();
    let has_two_col = detect_two_column_from_segments(&seg_refs, body_h);
    let leaves = xy_cut_segments(&seg_refs, body_h, 0);
    let multi_region = leaves.len() > 1;

    let mut flow_lines: Vec<FlowLine> = Vec::new();
    let mut speech_lines: Vec<zn_speech::LayoutLine> = Vec::new();
    let mut prev_leaf_x: Option<(f32, f32)> = None;

    for leaf in leaves {
        let leaf_x = x_bounds(&leaf);
        let leaf_words: Vec<(usize, &TextWord)> = leaf
            .iter()
            .flat_map(|s| s.words.iter().copied())
            .collect();
        let leaf_lines = words_subset_to_flow_lines(
            page_index,
            &leaf_words,
            !flow_lines.is_empty(),
            page_has_sup_cites,
        );
        if leaf_lines.is_empty() {
            continue;
        }

        let first_speech_force_break = if let (Some(prev_line), Some(prev_x)) =
            (flow_lines.last(), prev_leaf_x)
        {
            !is_column_continuation_for_speech(
                prev_line,
                prev_x,
                &leaf_lines[0],
                leaf_x,
                body_h,
                page_index,
            )
        } else {
            false
        };

        for (li, line) in leaf_lines.iter().enumerate() {
            speech_lines.push(zn_speech::LayoutLine {
                word_indices: line.word_indices.clone(),
                x0: line.x_start,
                y0: line.y,
                x1: line.x_end,
                y1: line.y + line.h,
                text: line.text.clone(),
                force_break: li == 0 && first_speech_force_break,
            });
        }

        flow_lines.extend(leaf_lines);
        prev_leaf_x = Some(leaf_x);
    }

    AnalyzedPageLayout {
        flow_lines,
        speech_lines,
        has_two_col,
        multi_region,
    }
}

/// The lines Read Aloud gets for a page.
#[cfg(test)]
pub(crate) fn speech_lines_for_test(words: &[TextWord]) -> Vec<String> {
    let layout = analyze_page_layout(0, words);
    layout.speech_lines.into_iter().map(|l| l.text).collect()
}

/// The words of a running header or footer, without the page number and other digits in it.
fn normalize_furniture_key(text: &str) -> String {
    text.split_whitespace()
        .map(|tok| {
            tok.trim_matches(|c: char| !c.is_alphabetic())
                .chars()
                .filter(|c| !c.is_ascii_digit())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|tok| !tok.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Headers and footers that come back from page to page.
#[derive(Default)]
struct RunningLines {
    top: HashSet<String>,
    bottom: HashSet<String>,
    /// Lines that open or close three pages or more at the same height. They may stand further
    /// from the edge.
    placed: HashMap<String, Vec<f32>>,
}

/// How far a running line may stand from the edge of the page when it keeps its height.
const PLACED_FURNITURE_ZONE: f32 = 0.12;
const PLACED_FURNITURE_SHIFT: f32 = 0.004;

impl RunningLines {
    fn has_placed(&self, key: &str, y: f32) -> bool {
        self.placed
            .get(key)
            .is_some_and(|ys| ys.iter().any(|at| (at - y).abs() <= PLACED_FURNITURE_SHIFT))
    }
}

fn collect_running_lines(pages: &[Option<Arc<AnalyzedPageLayout>>]) -> RunningLines {
    if pages.len() < 2 {
        return RunningLines::default();
    }
    let mut top_counts: HashMap<String, usize> = HashMap::new();
    let mut bot_counts: HashMap<String, usize> = HashMap::new();
    // Every line that opens or closes a page, with its height and page.
    let mut outer: HashMap<String, Vec<(f32, usize)>> = HashMap::new();

    for (page, layout) in pages.iter().enumerate() {
        let Some(layout) = layout else {
            continue;
        };
        let mut seen_top = HashSet::new();
        let mut seen_bot = HashSet::new();
        for line in &layout.flow_lines {
            let key = normalize_furniture_key(&line.text);
            if key.len() < 3 || key.len() > 160 {
                continue;
            }
            if line.y < TOP_FURNITURE_MAX_Y && seen_top.insert(key.clone()) {
                *top_counts.entry(key).or_insert(0) += 1;
            } else if line.y > BOTTOM_FURNITURE_MIN_Y && seen_bot.insert(key.clone()) {
                *bot_counts.entry(key).or_insert(0) += 1;
            }
        }
        let mut by_height: Vec<&FlowLine> = layout.flow_lines.iter().collect();
        by_height.sort_by(|a, b| a.y.total_cmp(&b.y));
        // The first and the last row, when they stand apart from the text: the first row of a
        // table that comes back on every page does not.
        let (Some(first), Some(last)) = (by_height.first(), by_height.last()) else {
            continue;
        };
        let (first, last) = (first.y + first.h * 0.5, last.y - last.h * 0.5);
        let after_first = by_height.iter().find(|l| l.y > first).map_or(1.0, |l| l.y);
        let before_last = (by_height.iter().rev().find(|l| l.y < last)).map_or(0.0, |l| l.y + l.h);
        for line in by_height {
            let opens = line.y <= first
                && line.y < PLACED_FURNITURE_ZONE
                && after_first - (line.y + line.h) >= line.h * 0.7;
            let closes = line.y >= last
                && line.y > 1.0 - PLACED_FURNITURE_ZONE
                && line.y - before_last >= line.h * 0.7;
            if (opens || closes)
                && line.text.len() <= 200
                && parse_figure_callout(&line.text).is_none()
            {
                outer
                    .entry(normalize_furniture_key(&line.text))
                    .or_default()
                    .push((line.y, page));
            }
        }
    }

    let twice = |counts: HashMap<String, usize>| {
        counts.into_iter().filter(|(_, c)| *c >= 2).map(|(k, _)| k).collect()
    };
    let mut placed: HashMap<String, Vec<f32>> = HashMap::new();
    for (key, mut at) in outer {
        at.sort_by(|a, b| a.0.total_cmp(&b.0));
        let same_height = at.chunk_by(|a, b| b.0 - a.0 <= PLACED_FURNITURE_SHIFT);
        let heights: Vec<f32> = same_height
            .filter(|group| group.iter().map(|(_, page)| page).collect::<HashSet<_>>().len() >= 3)
            .map(|group| group[group.len() / 2].0)
            .collect();
        if !heights.is_empty() {
            placed.insert(key, heights);
        }
    }
    RunningLines {
        top: twice(top_counts),
        bottom: twice(bot_counts),
        placed,
    }
}

fn looks_like_page_number_label(text: &str) -> bool {
    let clean = text
        .trim()
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | '·' | '|' | '[' | ']' | ' '));
    if clean.is_empty() {
        return false;
    }
    // Standalone digits: "1", "12", "304"
    if clean.len() <= 5 && clean.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    // "Page 2", "Page 2 of 10", "p. 4", "pp. 4", "2 / 10", "2 of 10"
    let stripped = lower
        .strip_prefix("page ")
        .or_else(|| lower.strip_prefix("p. "))
        .or_else(|| lower.strip_prefix("p "))
        .unwrap_or(&lower)
        .trim();
    if stripped.len() <= 5 && stripped.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    for sep in [" of ", "/", " / "] {
        if let Some((a, b)) = stripped.split_once(sep) {
            let a = a.trim();
            let b = b.trim();
            if !a.is_empty()
                && !b.is_empty()
                && a.len() <= 5
                && b.len() <= 5
                && a.chars().all(|c| c.is_ascii_digit())
                && b.chars().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

fn is_running_furniture(line: &FlowLine, running: &RunningLines) -> bool {
    let in_top = line.y < TOP_FURNITURE_MAX_Y;
    let in_bottom = line.y > BOTTOM_FURNITURE_MIN_Y;
    let in_zone = line.y < PLACED_FURNITURE_ZONE || line.y > 1.0 - PLACED_FURNITURE_ZONE;
    if !in_zone {
        return false;
    }
    let key = normalize_furniture_key(&line.text);
    if running.has_placed(&key, line.y) {
        return true;
    }
    if !in_top && !in_bottom {
        return false;
    }
    if looks_like_page_number_label(&line.text) {
        return true;
    }
    if in_top && running.top.contains(&key) {
        return true;
    }
    if in_bottom && running.bottom.contains(&key) {
        return true;
    }
    // Single-page or cover running banner at the very top margin (e.g., "JOURNAL | DEMO EDITION").
    if in_top && line.text.chars().count() <= 80 {
        let letters: Vec<char> = line.text.chars().filter(|c| c.is_alphabetic()).collect();
        let all_caps = !letters.is_empty() && letters.iter().all(|c| c.is_uppercase());
        let has_banner_sep = line.text.contains('|')
            || line.text.contains('•')
            || line.text.contains('·')
            || line.text.contains("  ");
        if all_caps && has_banner_sep {
            return true;
        }
    }
    false
}

fn is_references_heading(text: &str) -> bool {
    let trimmed = text.trim();
    let stripped = strip_leading_section_number(trimmed)
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches([':', '：'])
        .to_lowercase();
    matches!(
        stripped.as_str(),
        "references" | "bibliography" | "works cited" | "literature cited" | "reference list"
            | "supplementary references" | "supplemental references"
            | "literatur" | "literaturverzeichnis" | "références" | "bibliographie"
            | "referencias" | "referências" | "bibliografia" | "bibliografía" | "riferimenti"
            | "参考文献" | "參考文獻" | "منابع" | "المراجع"
    )
}

fn is_post_references_heading(text: &str) -> bool {
    let trimmed = text.trim();
    let stripped = strip_leading_section_number(trimmed)
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    stripped.starts_with("appendix")
        || stripped.starts_with("supplementary")
        || stripped.starts_with("supporting information")
}

fn strip_leading_section_number(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b' ' {
        return None;
    }
    Some(text[i..].trim_start())
}

fn strip_leading_roman_section(text: &str) -> Option<&str> {
    let (prefix, rest) = text.split_once(' ')?;
    let p = prefix.strip_suffix('.')?;
    if matches!(
        p,
        "I" | "II" | "III" | "IV" | "V" | "VI" | "VII" | "VIII" | "IX" | "X" | "XI" | "XII"
    ) {
        let trimmed = rest.trim_start();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    None
}

fn strip_leading_letter_subsection(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.len() >= 4
        && bytes[0].is_ascii_uppercase()
        && bytes[1] == b'.'
        && bytes[2] == b' '
    {
        let rest = text[3..].trim_start();
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    None
}

fn looks_like_prose_not_heading(trimmed: &str, ratio: f32) -> bool {
    let Some(first_ch) = trimmed.chars().next() else {
        return true;
    };
    // Mid-sentence continuation fragments starting with lowercase or closing/mid-sentence
    // punctuation are never headings (unless huge page-0 display title, e.g. ratio >= 1.65).
    if first_ch.is_lowercase() && ratio < 1.65 {
        return true;
    }
    if matches!(
        first_ch,
        ',' | ';' | ':' | ')' | ']' | '.' | '?' | '!' | '–' | '—'
    ) {
        return true;
    }
    let word_count = word_count(trimmed);
    if ratio < 1.45 {
        // Headings don't end with commas, semicolons, or trailing hyphens, and don't carry inline
        // numeric citations like `[10–12]`.
        if trimmed.ends_with([',', ';']) {
            return true;
        }
        if !extract_inline_citations(trimmed).is_empty() {
            return true;
        }
        // Sentence-internal `? ` / `! ` / `. ` followed by lowercase prose marks body text
        // (e.g., `"politics? [10–12] natural environments..."`).
        for sep in ["? ", "! ", ". "] {
            if let Some((_, after)) = trimmed.split_once(sep) {
                if after
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(char::is_lowercase)
                {
                    return true;
                }
            }
        }
        if word_count > 16 {
            return true;
        }
        if trimmed.ends_with('.') && word_count >= 7 {
            return true;
        }
    }
    false
}

/// Whether a line is one of the usual section titles of a paper, with or without its number.
fn is_canonical_section(trimmed: &str) -> bool {
    let lower_core = strip_leading_section_number(trimmed)
        .or_else(|| strip_leading_roman_section(trimmed))
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches(':')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    matches!(
        lower_core.as_str(),
        "abstract"
            | "introduction"
            | "background"
            | "related work"
            | "methods"
            | "methodology"
            | "materials and methods"
            | "experiments"
            | "experimental setup"
            | "results"
            | "evaluation"
            | "discussion"
            | "conclusion"
            | "conclusions"
            | "limitations"
            | "acknowledgments"
            | "acknowledgements"
            | "references"
            | "bibliography"
            | "works cited"
            | "appendix"
    )
}

/// Whether a line is words, and not the numbers of an axis or the pieces of a formula.
fn mostly_letters(text: &str) -> bool {
    let (mut letters, mut others) = (0usize, 0usize);
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        if c.is_alphabetic() {
            letters += 1;
        } else if !c.is_ascii_punctuation() {
            others += 1;
        }
    }
    letters > 0 && letters >= others
}

/// How deep a section title with a number ("2.1 Data", "IV. Results", "B. Models") stands.
fn numbered_heading_depth(trimmed: &str) -> Option<u8> {
    if let Some(rest) = strip_leading_section_number(trimmed) {
        let prefix = trimmed[..trimmed.len() - rest.len()].trim();
        let dots = prefix.trim_end_matches('.').matches('.').count();
        let looks_like_title = !rest.is_empty()
            && rest.chars().count() <= 96
            && !rest.ends_with('.')
            && rest
                .chars()
                .next()
                .is_some_and(|c| c.is_uppercase() || c.is_ascii_digit() || is_rtl(rest));
        if looks_like_title {
            Some((dots as u8 + 1).min(3))
        } else {
            None
        }
    } else if let Some(rest) = strip_leading_roman_section(trimmed) {
        let looks_like_title = !rest.is_empty()
            && rest.chars().count() <= 96
            && !rest.ends_with('.')
            && rest
                .chars()
                .next()
                .is_some_and(|c| c.is_uppercase() || is_rtl(rest));
        looks_like_title.then_some(1)
    } else if let Some(rest) = strip_leading_letter_subsection(trimmed) {
        let word_count = rest.split_whitespace().count();
        // Avoid misclassifying author lists like `"A. Smith and B. Jones"` as subsection headings.
        let looks_like_author_initials = rest.split_whitespace().any(|tok| {
            let b = tok.as_bytes();
            b.len() == 2 && b[0].is_ascii_uppercase() && b[1] == b'.'
        });
        let looks_like_title = !rest.is_empty()
            && rest.chars().count() <= 96
            && word_count <= 14
            && !rest.ends_with('.')
            && !looks_like_author_initials
            && rest
                .chars()
                .next()
                .is_some_and(|c| c.is_uppercase() || is_rtl(rest));
        looks_like_title.then_some(2)
    } else {
        None
    }
}

/// The heading level of a line, by the lines around it as well as by itself.
///
/// Lines that follow each other in one setting are text, however tall they are: the measure of
/// the page's text can be off, but a heading has no four lines. A line in bold, or a numbered one
/// in capitals or italics, is a heading at the size of the text when it stands alone above text.
fn heading_level_in_flow(
    lines: &[FlowLine],
    region_of: &[usize],
    at: usize,
    (body_h, body_font): (f32, u32),
    page_index: usize,
    in_references: bool,
) -> Option<u8> {
    let line = &lines[at];
    let level = detect_heading_level(&line.text, line.h, body_h, page_index, in_references);
    let ratio = line.h / body_h.max(0.001);
    if level.is_some() && ratio >= 1.42 {
        return level;
    }
    let Range { start: first, end } = lines_set_alike(lines, region_of, body_font, at);
    let run = &lines[first..end];
    let run_chars: usize = run.iter().map(|l| l.text.chars().count()).sum();
    if run.len() >= 4 || run_chars > 240 {
        // But a title at the size of the text may stand on it without a space.
        return level.filter(|_| is_canonical_section(&line.text));
    }
    let text = line.text.trim();
    let own_font = line.font != 0 && body_font != 0 && line.font != body_font;
    if level.is_some() {
        // A formula makes a line of text taller than the others.
        let looks_like_text = !line.bold
            && !own_font
            && word_count(text) >= 8
            && numbered_heading_depth(text).is_none();
        return level.filter(|_| !looks_like_text || run.len() == 1 && !fills_column(lines, region_of, at));
    }
    if in_references {
        return None;
    }

    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let depth = numbered_heading_depth(text);
    let capitals = letters >= 3 && !text.chars().any(char::is_lowercase);
    let taller = ratio >= 1.08;
    let set_apart = if ratio < 0.93 {
        // The titles of the lowest level can be smaller than the text.
        ratio >= 0.85 && depth.is_some() && (line.bold || line.italic)
    } else {
        let numbered = depth.is_some() && (line.italic || capitals);
        line.bold || taller || numbered || (own_font && ratio >= 0.98)
    };
    if !set_apart
        || letters < 3
        || word_count(text) > 16
        || line.cells.len() > 1
        || text.ends_with(['.', ',', ';', '-'])
        || parse_figure_callout(text).is_some()
        || looks_like_prose_not_heading(text, ratio)
    {
        return None;
    }
    // Above it ends a paragraph, and below it starts one.
    let ends_above = first == 0
        || region_of[first - 1] != region_of[at]
        || line_ends_sentence(&lines[first - 1].text)
        || lines[first].y - (lines[first - 1].y + lines[first - 1].h) >= line.h * 0.6;
    let text_below = lines[end..]
        .iter()
        .take(3)
        .find(|l| !l.bold && word_count(&l.text) >= 5 && l.cells.len() == 1);
    // Bold stands for itself. Another font is also that of a label in a figure, so the line must
    // stand where the text does.
    let in_column = |below: &FlowLine| {
        let middle = |l: &FlowLine| (l.x_start + l.x_end) * 0.5;
        (below.x_start - line.x_start).abs() <= 0.025 || (middle(below) - middle(line)).abs() <= 0.02
    };
    let placed = text_below.is_some_and(|below| {
        line.bold
            || depth.is_some()
            || (in_column(below)
                && (taller
                    || below.font != line.font && !fills_column(lines, region_of, end - 1)))
    });
    (ends_above && placed).then(|| depth.unwrap_or(3))
}

/// Whether a line is about as wide as the widest of its part of the page.
fn fills_column(lines: &[FlowLine], region_of: &[usize], at: usize) -> bool {
    let end = (lines.iter().zip(region_of))
        .filter(|(_, region)| **region == region_of[at])
        .fold(0.0f32, |end, (l, _)| end.max(l.x_end));
    let width = end - lines[at].x_start;
    lines[at].x_end >= end - width * 0.1
}

/// The lines around `at` that follow each other in the same setting.
fn lines_set_alike(
    lines: &[FlowLine],
    region_of: &[usize],
    body_font: u32,
    at: usize,
) -> Range<usize> {
    // A line of text with a word in italics or a formula has no one font.
    let same_font = |a: u32, b: u32| a == b || (a.min(b) == 0 && a.max(b) == body_font);
    let follows = |a: usize, b: usize| {
        let (above, below) = (&lines[a], &lines[b]);
        region_of[a] == region_of[b]
            && (above.h - below.h).abs() <= above.h * 0.05
            && above.bold == below.bold
            && same_font(above.font, below.font)
            && (0.0..above.h * 2.0).contains(&(below.y - above.y))
    };
    let start = (0..at).rev().find(|&i| !follows(i, i + 1)).map_or(0, |i| i + 1);
    let end = (at + 1..lines.len()).find(|&i| !follows(i - 1, i)).unwrap_or(lines.len());
    start..end
}

/// Whether the line at `at` goes on with the heading that the line `before` starts or continues:
/// the heading was too long for one line.
fn heading_goes_on(
    lines: &[FlowLine],
    region_of: &[usize],
    body_font: u32,
    (before, at): (usize, usize),
    column_end: f32,
) -> bool {
    let (prev, line) = (&lines[before], &lines[at]);
    let run = lines_set_alike(lines, region_of, body_font, at);
    if region_of[before] != region_of[at] || run.len() > 5 || is_canonical_section(&prev.text) {
        return false;
    }
    let gap = line.y - (prev.y + prev.h);
    let text = line.text.trim();
    let alike = (line.h - prev.h).abs() <= prev.h * 0.05
        && line.bold == prev.bold
        && (-prev.h * 0.5..prev.h * 0.9).contains(&gap);
    if !alike || numbered_heading_depth(text).is_some() || is_canonical_section(text) {
        return false;
    }
    let first_word = text.split_whitespace().next().map_or(0, |w| w.chars().count());
    let letter_w = (line.x_end - line.x_start) / text.chars().count().max(1) as f32;
    let fits = prev.x_end + letter_w * (first_word + 1) as f32 <= column_end;
    let centered = {
        let middle = |l: &FlowLine| (l.x_start + l.x_end) * 0.5;
        (middle(prev) - middle(line)).abs() <= 0.01 && (prev.x_start - line.x_start).abs() > 0.01
    };
    !fits || centered || text.starts_with(char::is_lowercase)
}

fn detect_heading_level(
    text: &str,
    h: f32,
    body_h: f32,
    page_index: usize,
    in_references: bool,
) -> Option<u8> {
    let trimmed = text.trim();
    let char_len = trimmed.chars().count();
    if trimmed.is_empty() || char_len > 140 || !mostly_letters(trimmed) {
        return None;
    }
    // Never classify Figure/Table callouts or bracketed/parenthesized citation entries as headings.
    if parse_figure_callout(trimmed).is_some() {
        return None;
    }
    if in_references && parse_explicit_reference_prefix(trimmed).is_some() {
        return None;
    }
    if (trimmed.starts_with('[') || trimmed.starts_with('('))
        && parse_explicit_reference_prefix(trimmed).is_some()
    {
        return None;
    }

    let ratio = if body_h > 0.0 { h / body_h } else { 1.0 };

    if looks_like_prose_not_heading(trimmed, ratio) {
        return None;
    }

    // Explicit canonical section headings even when font size matches body text (e.g., bold same-size).
    let is_canonical_section = is_canonical_section(trimmed);

    let numbered_depth = numbered_heading_depth(trimmed);

    if ratio >= 1.42 {
        return Some(1);
    }
    if ratio >= 1.16 {
        if let Some(depth) = numbered_depth {
            return Some(depth);
        }
        return Some(if page_index == 0 && ratio >= 1.30 {
            1
        } else {
            2
        });
    }
    if is_canonical_section && char_len <= 72 {
        return Some(numbered_depth.unwrap_or(1));
    }
    if let Some(depth) = numbered_depth {
        if ratio >= 1.04
            || strip_leading_roman_section(trimmed).is_some()
            || strip_leading_letter_subsection(trimmed).is_some()
        {
            return Some(depth);
        }
    }
    None
}

/// Parse `"Figure N. ..."`, `"Fig. N: ..."`, or `"Table N. ..."` captions into
/// `(label, caption, caption_byte_offset_in_trimmed_text)`.
fn parse_figure_callout_with_offset(text: &str) -> Option<(String, String, usize)> {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();

    let (canonical_kind, rest_after_kind) = if let Some(r) = lower.strip_prefix("figure ") {
        ("Figure", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("fig. ") {
        ("Figure", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("fig ") {
        ("Figure", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("table ") {
        ("Table", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("tbl. ") {
        ("Table", &trimmed[trimmed.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("tbl ") {
        ("Table", &trimmed[trimmed.len() - r.len()..])
    } else {
        return None;
    };

    let after_kind = rest_after_kind.trim_start();
    let mut num_end = 0usize;
    let bytes = after_kind.as_bytes();
    // Allow optional supplementary prefix like `S1` or `A2`.
    if bytes.len() >= 2
        && matches!(bytes[0], b'S' | b's' | b'A' | b'a')
        && bytes[1].is_ascii_digit()
    {
        num_end = 1;
    }
    let digits_start = num_end;
    while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
        num_end += 1;
    }
    if num_end == digits_start {
        return None;
    }
    // Optional `.N` or sub-figure letter like `1a` / `2.1`
    if num_end + 1 < bytes.len() && bytes[num_end] == b'.' && bytes[num_end + 1].is_ascii_digit() {
        num_end += 1;
        while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
            num_end += 1;
        }
    } else if num_end < bytes.len() && bytes[num_end].is_ascii_alphabetic() {
        // Ensure a single sub-letter followed by punctuation/space, not a word.
        let next = bytes.get(num_end + 1).copied();
        if next.is_none_or(|b| matches!(b, b'.' | b':' | b' ' | b'-')) {
            num_end += 1;
        }
    }

    let number = &after_kind[..num_end];
    let remainder = &after_kind[num_end..];

    let has_explicit_delim = remainder
        .trim_start()
        .starts_with(|c: char| matches!(c, '.' | ':' | '-' | '–' | '—' | '|'));

    let (caption, caption_rel_offset) = if has_explicit_delim {
        let cap_slice = remainder
            .trim_start()
            .trim_start_matches(|c: char| matches!(c, '.' | ':' | '-' | '–' | '—' | '|'))
            .trim();
        let off = if cap_slice.is_empty() {
            trimmed.len()
        } else {
            cap_slice.as_ptr() as usize - trimmed.as_ptr() as usize
        };
        (cap_slice.to_owned(), off)
    } else if remainder.is_empty() {
        (String::new(), trimmed.len())
    } else if remainder.starts_with(' ') {
        let cap = remainder.trim();
        // Avoid misclassifying running prose like `"Figure 1 shows that..."`.
        let starts_title_like = cap.chars().next().is_some_and(|c| c.is_uppercase());
        if starts_title_like && trimmed.len() <= 320 {
            let off = cap.as_ptr() as usize - trimmed.as_ptr() as usize;
            (cap.to_owned(), off)
        } else {
            return None;
        }
    } else {
        return None;
    };

    Some((format!("{canonical_kind} {number}"), caption, caption_rel_offset))
}

/// Parse `"Figure N. ..."`, `"Fig. N: ..."`, or `"Table N. ..."` captions into `(label, caption)`.
pub fn parse_figure_callout(text: &str) -> Option<(String, String)> {
    parse_figure_callout_with_offset(text).map(|(label, caption, _)| (label, caption))
}

fn parse_explicit_reference_prefix_with_offset(text: &str) -> Option<(usize, String, usize)> {
    let trimmed = text.trim();
    // `[12] Author...`
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            let num_str = rest[..close].trim();
            if !num_str.is_empty()
                && num_str.len() <= 4
                && num_str.chars().all(|c| c.is_ascii_digit())
            {
                if let Ok(idx) = num_str.parse::<usize>() {
                    if idx >= 1 {
                        let body = rest[close + 1..].trim();
                        if !body.is_empty() {
                            let off = body.as_ptr() as usize - trimmed.as_ptr() as usize;
                            return Some((idx, body.to_owned(), off));
                        }
                    }
                }
            }
        }
    }
    // `(12) Author...`
    if let Some(rest) = trimmed.strip_prefix('(') {
        if let Some(close) = rest.find(')') {
            let num_str = rest[..close].trim();
            if !num_str.is_empty()
                && num_str.len() <= 4
                && num_str.chars().all(|c| c.is_ascii_digit())
            {
                if let Ok(idx) = num_str.parse::<usize>() {
                    if idx >= 1 {
                        let body = rest[close + 1..].trim();
                        if !body.is_empty() {
                            let off = body.as_ptr() as usize - trimmed.as_ptr() as usize;
                            return Some((idx, body.to_owned(), off));
                        }
                    }
                }
            }
        }
    }
    // `12. Author...` or `12) Author...`
    let bytes = trimmed.as_bytes();
    let mut digits = 0usize;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits <= 4
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && bytes.get(digits + 1) == Some(&b' ')
    {
        if let Ok(idx) = trimmed[..digits].parse::<usize>() {
            let body = trimmed[digits + 2..].trim();
            if idx >= 1 && !body.is_empty() {
                let off = body.as_ptr() as usize - trimmed.as_ptr() as usize;
                return Some((idx, body.to_owned(), off));
            }
        }
    }
    None
}

fn parse_explicit_reference_prefix(text: &str) -> Option<(usize, String)> {
    parse_explicit_reference_prefix_with_offset(text).map(|(idx, body, _)| (idx, body))
}

/// Extract numeric bracketed inline citations (`[1]`, `[3, 5]`, `[2-4]`) in first-appearance order.
pub fn extract_inline_citations(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = text[i + 1..].find(']') {
                let inner = &text[i + 1..i + 1 + rel_end];
                if !inner.is_empty() && inner.len() <= 48 {
                    if let Some(nums) = parse_citation_bracket_contents(inner) {
                        for n in nums {
                            if !out.contains(&n) {
                                out.push(n);
                            }
                        }
                    }
                }
                i = i + 2 + rel_end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn parse_citation_bracket_contents(inner: &str) -> Option<Vec<usize>> {
    let mut parsed = Vec::new();
    for part in inner.split([',', ';']) {
        let token = part.trim();
        if token.is_empty() {
            return None;
        }
        // Range like `2-4` or `2–4`
        if let Some((a_str, b_str)) = split_range_token(token) {
            let a = parse_citation_number(a_str)?;
            let b = parse_citation_number(b_str)?;
            if b < a || (b - a) > 20 {
                return None;
            }
            for n in a..=b {
                parsed.push(n);
            }
        } else {
            parsed.push(parse_citation_number(token)?);
        }
    }
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn split_range_token(token: &str) -> Option<(&str, &str)> {
    for sep in ['-', '–', '—'] {
        if let Some((a, b)) = token.split_once(sep) {
            return Some((a.trim(), b.trim()));
        }
    }
    None
}

fn parse_citation_number(s: &str) -> Option<usize> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = s.parse::<usize>().ok()?;
    if (1..=500).contains(&n) {
        Some(n)
    } else {
        None
    }
}

/// How a line goes on in the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineEnd {
    Space,
    /// Without a space, after a hyphen that belongs to the word ("open-domain").
    Joined,
    /// Without a space and without the hyphen, which only divides the word ("trans-lation").
    Divided,
}

const HYPHENS: [char; 4] = ['-', '\u{2010}', '\u{2043}', '\u{00AD}'];

/// The words of a document and how often each stands in it, to tell a hyphen that belongs to a
/// word from one that only divides it at the end of a line.
#[derive(Default)]
struct DocumentWords(rustc_hash::FxHashMap<Box<str>, WordCount>);

#[derive(Default, Clone, Copy)]
struct WordCount {
    all: u32,
    /// Without a capital at the start.
    small: u32,
    /// As the first part of a word with a hyphen ("non-linear").
    prefix: u32,
}

impl DocumentWords {
    fn collect(pages: &[Option<Arc<AnalyzedPageLayout>>]) -> Self {
        let mut words = Self::default();
        let mut lower = String::new();
        let mut divided = false;
        for line in pages.iter().flatten().flat_map(|layout| &layout.flow_lines) {
            // Half a word at the end or the start of a line is no word.
            let mut tokens = line.text.split_whitespace().skip(usize::from(divided)).peekable();
            divided = false;
            while let Some(token) = tokens.next() {
                if tokens.peek().is_none() && token.ends_with(HYPHENS) {
                    divided = true;
                    break;
                }
                let token = token.trim_matches(|c: char| !c.is_alphanumeric());
                words.count(token, &mut lower);
                if let Some((first, rest)) = token.split_once(HYPHENS) {
                    words.count(first, &mut lower).prefix += 1;
                    rest.split(HYPHENS).for_each(|part| {
                        words.count(part, &mut lower);
                    });
                }
            }
        }
        words
    }

    fn count(&mut self, word: &str, lower: &mut String) -> &mut WordCount {
        lower.clear();
        lower.extend(word.chars().flat_map(char::to_lowercase));
        if !self.0.contains_key(lower.as_str()) {
            self.0.insert(lower.as_str().into(), WordCount::default());
        }
        let count = self.0.get_mut(lower.as_str()).expect("just added");
        count.all += 1;
        count.small += u32::from(word.starts_with(char::is_lowercase));
        count
    }

    fn times(&self, word: &str) -> WordCount {
        self.0.get(word.to_lowercase().as_str()).copied().unwrap_or_default()
    }

    fn line_end(&self, line: &str, next: &str) -> LineEnd {
        let Some(hyphen) = line.chars().next_back().filter(|c| HYPHENS.contains(c)) else {
            return LineEnd::Space;
        };
        if hyphen == '\u{00AD}' {
            return LineEnd::Divided;
        }
        let stem = &line[..line.len() - hyphen.len_utf8()];
        // Chinese typesetting programs set this one as a character of its own.
        let stem = if hyphen == '\u{2043}' { stem.trim_end() } else { stem };
        let before = stem.split_whitespace().next_back();
        let before = before.unwrap_or_default().trim_start_matches(|c: char| !c.is_alphanumeric());
        let after = next.split_whitespace().next().unwrap_or_default();
        let after = after.trim_end_matches(|c: char| !c.is_alphanumeric());
        // A dash or a minus sign, not a hyphen: "a -", "--".
        if line.ends_with("--")
            || stem.ends_with(char::is_whitespace)
            || !before.ends_with(char::is_alphanumeric)
            || !after.starts_with(char::is_alphanumeric)
        {
            return LineEnd::Space;
        }
        // "pre- and postoperative"
        if matches!(after, "and" | "or" | "to" | "und" | "oder" | "bis" | "et" | "ou" | "y" | "o") {
            return LineEnd::Space;
        }
        let half = before.rsplit(HYPHENS).next().unwrap_or(before);
        let other_half = after.split(HYPHENS).next().unwrap_or(after);
        if half.contains(char::is_numeric)
            || other_half.starts_with(char::is_numeric)
            || half.chars().nth(1).is_none()
        {
            return LineEnd::Joined;
        }
        let capitals = |word: &str| !word.contains(char::is_lowercase);
        if capitals(half) != capitals(other_half) {
            return LineEnd::Joined;
        }
        let hyphenated = self.times(&format!("{before}-{after}")).all;
        let whole = self.times(&format!("{before}{after}")).all;
        let keep = if hyphenated + whole > 0 {
            hyphenated >= whole
        } else {
            // Halves that are words themselves are a compound ("light-harvesting"). A noun with
            // a capital would keep it after a hyphen, as in German.
            let (first, second) = (self.times(half), self.times(other_half));
            other_half.chars().count() >= 3
                && second.small > 0
                && (first.prefix > 0 || (first.all > 0 && half.chars().count() >= 4))
        };
        if keep || !after.starts_with(char::is_lowercase) && !capitals(half) {
            LineEnd::Joined
        } else {
            LineEnd::Divided
        }
    }
}

fn join_hyphenated_line_with_runs(
    target: &mut String,
    target_runs: &mut Vec<WordByteRun>,
    next_line: &str,
    next_runs: &[WordByteRun],
    words: &DocumentWords,
) {
    let lead_trim = next_line.len() - next_line.trim_start().len();
    let next_trimmed = next_line.trim();
    if next_trimmed.is_empty() {
        return;
    }
    let next_trimmed_end = lead_trim + next_trimmed.len();

    if !target.is_empty() {
        match words.line_end(target, next_trimmed) {
            LineEnd::Space if spacing::has_space_between(target, next_trimmed) => target.push(' '),
            LineEnd::Space => {}
            LineEnd::Joined => {}
            LineEnd::Divided => {
                target.pop();
                target.truncate(target.trim_end().len());
                let new_len = target.len() as u32;
                while let Some(last) = target_runs.last_mut() {
                    if last.byte_start >= new_len {
                        target_runs.pop();
                    } else {
                        last.byte_end = last.byte_end.min(new_len);
                        break;
                    }
                }
            }
        }
    }

    let base_offset = target.len();
    target.push_str(next_trimmed);
    let max_len = target.len() as u32;

    for run in next_runs {
        let rs = (run.byte_start as usize).max(lead_trim).min(next_trimmed_end);
        let re = (run.byte_end as usize).max(lead_trim).min(next_trimmed_end);
        if rs >= re {
            continue;
        }
        let s = (base_offset + (rs - lead_trim)) as u32;
        let e = ((base_offset + (re - lead_trim)) as u32).min(max_len);
        if s < e {
            target_runs.push(WordByteRun {
                byte_start: s,
                byte_end: e,
                page_index: run.page_index,
                word_index: run.word_index,
            });
        }
    }
}

fn shift_and_clip_runs(
    runs: &[WordByteRun],
    sub_start: usize,
    sub_end: usize,
    target_text: &str,
) -> Vec<WordByteRun> {
    let mut out = Vec::with_capacity(runs.len());
    for r in runs {
        let rs = (r.byte_start as usize).max(sub_start).min(sub_end);
        let re = (r.byte_end as usize).max(sub_start).min(sub_end);
        if rs >= re {
            continue;
        }
        let s = snap_to_char_boundary(target_text, rs - sub_start);
        let e = snap_to_char_boundary(target_text, re - sub_start);
        if s < e {
            out.push(WordByteRun {
                byte_start: s as u32,
                byte_end: e as u32,
                page_index: r.page_index,
                word_index: r.word_index,
            });
        }
    }
    out
}

#[derive(Debug, Clone)]
pub(crate) struct ProvenancedBlock {
    pub(crate) block: ReflowBlock,
    pub(crate) runs: Vec<WordByteRun>,
    pub(crate) y_top: f32,
    pub(crate) y_bottom: f32,
    pub(crate) flow: Option<Flow>,
    /// For a table whose words are known: the words (indexes on its page) of every cell, row by
    /// row, the header first.
    pub(crate) cells: Vec<Vec<Vec<usize>>>,
}

/// Where a paragraph stands in the text of its page, to tell whether the next one goes on with it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Flow {
    page_index: usize,
    /// Number of its column or other part of the page.
    region: usize,
    /// Left and right edge of that part.
    column: (f32, f32),
    line_h: f32,
    /// Whether its last line reaches the end of the column.
    last_line_full: bool,
}

// ------------------------------------------------------------------------------------------------
// Tabular block extraction from aligned multi-column FlowLines
// ------------------------------------------------------------------------------------------------

fn line_looks_tabular_candidate(line: &FlowLine, body_h: f32, page_index: usize) -> bool {
    if line.cells.len() < 2 || line.cells.len() > 10 {
        return false;
    }
    if parse_figure_callout(&line.text).is_some() {
        return false;
    }
    if detect_heading_level(&line.text, line.h, body_h, page_index, false).is_some() {
        return false;
    }
    // Avoid mistaking long prose lines with a single stray gap for table rows.
    let avg_cell_len: usize =
        line.cells.iter().map(|c| c.text.len()).sum::<usize>() / line.cells.len().max(1);
    avg_cell_len <= 48 && line.text.len() <= 180
}

fn cluster_column_anchors(rows: &[&FlowLine]) -> Vec<f32> {
    let mut xs: Vec<f32> = rows
        .iter()
        .flat_map(|r| r.cells.iter().map(|c| c.x_start))
        .collect();
    xs.sort_by(|a, b| a.total_cmp(b));

    let mut anchors: Vec<(f32, usize)> = Vec::new();
    let tol = 0.045;
    for x in xs {
        if let Some((mean, count)) = anchors.last_mut() {
            if (x - *mean).abs() <= tol {
                *mean = (*mean * (*count as f32) + x) / ((*count + 1) as f32);
                *count += 1;
                continue;
            }
        }
        anchors.push((x, 1));
    }
    // Keep column anchors supported by at least 2 rows (or all anchors if small 2-row table).
    let min_support = if rows.len() >= 3 { 2 } else { 1 };
    let filtered: Vec<f32> = anchors
        .iter()
        .filter(|(_, count)| *count >= min_support)
        .map(|(x, _)| *x)
        .collect();
    if filtered.len() >= 2 {
        filtered
    } else {
        anchors.into_iter().map(|(x, _)| x).collect()
    }
}

fn build_grid_from_flow_lines(rows: &[&FlowLine]) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    if rows.len() < 2 {
        return None;
    }
    let anchors = cluster_column_anchors(rows);
    let col_count = anchors.len();
    if !(2..=10).contains(&col_count) {
        return None;
    }

    let mut grid: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    let mut aligned_cells = 0usize;
    let mut total_cells = 0usize;

    for row in rows {
        let mut cells = vec![String::new(); col_count];
        for span in &row.cells {
            total_cells += 1;
            let mut best_col = 0usize;
            let mut best_dist = f32::INFINITY;
            for (ci, anchor_x) in anchors.iter().enumerate() {
                let d = (span.x_start - anchor_x).abs();
                if d < best_dist {
                    best_dist = d;
                    best_col = ci;
                }
            }
            if best_dist <= 0.06 {
                aligned_cells += 1;
            }
            spacing::push_word(&mut cells[best_col], span.text.trim());
        }
        grid.push(cells);
    }

    // Require strong column alignment across rows.
    if total_cells == 0 || aligned_cells * 10 < total_cells * 7 {
        return None;
    }

    let headers = grid.remove(0);
    if headers.iter().filter(|h| !h.trim().is_empty()).count() < 2 || grid.is_empty() {
        return None;
    }
    Some((headers, grid))
}

/// Whether a level rule stands close over these lines and one close under them, about as long as
/// they are.
fn is_between_rules(lines: &[FlowLine], rules: &[[f32; 3]], page: (f32, f32)) -> bool {
    let left = lines.iter().map(|l| l.x_start).fold(f32::MAX, f32::min) * page.0;
    let right = lines.iter().map(|l| l.x_end).fold(0.0, f32::max) * page.0;
    let top = lines.iter().map(|l| l.y).fold(f32::MAX, f32::min) * page.1;
    let bottom = lines.iter().map(|l| l.y + l.h).fold(0.0, f32::max) * page.1;
    let line = lines.iter().map(|l| l.h).fold(0.0, f32::max) * page.1;
    // A rule can be drawn cell by cell.
    let ruled = |from: f32, to: f32| {
        let covered = rules.iter().filter(|r| r[2] >= from && r[2] <= to);
        let covered: f32 = covered.map(|r| (r[1].min(right) - r[0].max(left)).max(0.0)).sum();
        covered >= 0.8 * (right - left)
    };
    ruled(top - 2.0 * line, top + 0.3 * line) && ruled(bottom - 0.3 * line, bottom + 2.0 * line)
}

/// The captions of a page, for the search for tables.
fn captions_of(lines: &[FlowLine]) -> Vec<tables::Caption> {
    (lines.iter())
        .filter_map(|line| {
            let (label, _) = parse_figure_callout(&line.text)?;
            Some(tables::Caption {
                table: label.starts_with("Table").then_some(label),
                x: (line.x_start, line.x_end),
                y: (line.y, line.y + line.h),
            })
        })
        .collect()
}

/// Put the tables found on a page in the place of their captions. Their words are not in the
/// other blocks.
fn place_tables(
    page_index: usize,
    words: &[TextWord],
    found: Vec<tables::FoundTable>,
    blocks: &mut Vec<ProvenancedBlock>,
    from: usize,
) {
    for table in found {
        let text = |cell: &Vec<usize>| {
            spacing::join_words(cell.iter().map(|&i| words[i].text.as_str()))
        };
        let mut texts = table.cells.iter().map(|row| row.iter().map(text).collect());
        let caption_at = (from..blocks.len()).find(|&at| {
            matches!(&blocks[at].block, ReflowBlock::FigureCallout { label, .. } if *label == table.label)
        });
        let caption = caption_at.map(|at| blocks.remove(at));
        let (caption, runs, y_top, y_bottom) = match caption {
            Some(ProvenancedBlock {
                block: ReflowBlock::FigureCallout { caption, .. },
                runs,
                y_top,
                y_bottom,
                ..
            }) => (
                Some(caption).filter(|text| !text.is_empty()),
                runs,
                y_top.min(table.y.0),
                y_bottom.max(table.y.1),
            ),
            _ => (None, Vec::new(), table.y.0, table.y.1),
        };
        let block = ProvenancedBlock {
            block: ReflowBlock::Table {
                page_index,
                label: Some(table.label),
                caption,
                headers: texts.next().unwrap_or_default(),
                rows: texts.collect(),
            },
            runs,
            y_top,
            y_bottom,
            flow: None,
            cells: table.cells,
        };
        blocks.insert(caption_at.unwrap_or(blocks.len()), block);
    }
}

fn try_consume_table_rows(
    lines: &[FlowLine],
    start_idx: usize,
    body_h: f32,
    page_index: usize,
    min_rows: usize,
    running: &RunningLines,
) -> Option<(usize, Vec<String>, Vec<Vec<String>>)> {
    let mut selected: Vec<&FlowLine> = Vec::new();
    let mut idx = start_idx;
    let mut prev_bottom: Option<f32> = None;

    while idx < lines.len() {
        let line = &lines[idx];
        if is_running_furniture(line, running) {
            idx += 1;
            continue;
        }
        if let Some(pb) = prev_bottom {
            let vgap = line.y - pb;
            if vgap > body_h * 2.8 || vgap < -body_h * 1.5 {
                break;
            }
        }
        if !line_looks_tabular_candidate(line, body_h, page_index) {
            break;
        }
        selected.push(line);
        prev_bottom = Some(line.y + line.h);
        idx += 1;
    }

    if selected.len() < min_rows {
        return None;
    }
    let (headers, rows) = build_grid_from_flow_lines(&selected)?;
    Some((idx, headers, rows))
}

#[allow(clippy::too_many_arguments)]
fn push_classified_block(
    page_index: usize,
    text: String,
    runs: Vec<WordByteRun>,
    y_top: f32,
    y_bottom: f32,
    heading_level: Option<u8>,
    flow: Option<Flow>,
    refs: &mut ReferenceState,
    out: &mut Vec<ProvenancedBlock>,
) {
    let lead_trim = text.len() - text.trim_start().len();
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }
    let clean_end = lead_trim + clean.len();

    if let Some(level) = heading_level {
        let shifted = shift_and_clip_runs(&runs, lead_trim, clean_end, clean);
        if is_references_heading(clean) {
            refs.in_references = true;
            refs.profile = None;
            out.push(ProvenancedBlock {
                block: ReflowBlock::Heading {
                    page_index,
                    level: 1,
                    text: clean.to_owned(),
                },
                runs: shifted,
                y_top,
                y_bottom,
                flow: None,
                cells: Vec::new(),
            });
            return;
        }
        if refs.in_references && is_post_references_heading(clean) {
            refs.in_references = false;
        }
        out.push(ProvenancedBlock {
            block: ReflowBlock::Heading {
                page_index,
                level,
                text: clean.to_owned(),
            },
            runs: shifted,
            y_top,
            y_bottom,
            flow: None,
            cells: Vec::new(),
        });
        return;
    }

    if is_references_heading(clean) {
        refs.in_references = true;
        refs.profile = None;
        let shifted = shift_and_clip_runs(&runs, lead_trim, clean_end, clean);
        out.push(ProvenancedBlock {
            block: ReflowBlock::Heading {
                page_index,
                level: 1,
                text: clean.to_owned(),
            },
            runs: shifted,
            y_top,
            y_bottom,
            flow: None,
            cells: Vec::new(),
        });
        return;
    }

    if let Some((label, caption, cap_rel_offset)) = parse_figure_callout_with_offset(clean) {
        // If a standalone Table block immediately preceded this `Table N` caption on the same page,
        // attach the caption directly to that Table block rather than emitting a duplicate callout.
        if label.to_ascii_lowercase().starts_with("table") {
            if let Some(prev) = out.last_mut() {
                if let ReflowBlock::Table {
                    page_index: tbl_page,
                    label: tbl_label,
                    caption: tbl_caption,
                    ..
                } = &mut prev.block
                {
                    if *tbl_page == page_index && tbl_label.is_none() {
                        *tbl_label = Some(label);
                        if !caption.is_empty() {
                            *tbl_caption = Some(caption);
                        }
                        prev.y_top = prev.y_top.min(y_top);
                        prev.y_bottom = prev.y_bottom.max(y_bottom);
                        return;
                    }
                }
            }
        }
        let cap_runs = if caption.is_empty() {
            Vec::new()
        } else {
            let sub_start = lead_trim + cap_rel_offset;
            let sub_end = (sub_start + caption.len()).min(clean_end);
            shift_and_clip_runs(&runs, sub_start, sub_end, &caption)
        };
        out.push(ProvenancedBlock {
            block: ReflowBlock::FigureCallout {
                page_index,
                label,
                caption,
            },
            runs: cap_runs,
            y_top,
            y_bottom,
            flow: None,
            cells: Vec::new(),
        });
        return;
    }

    if refs.in_references {
        if let Some((idx, body, body_rel_offset)) =
            parse_explicit_reference_prefix_with_offset(clean)
        {
            refs.next_index = idx + 1;
            let sub_start = lead_trim + body_rel_offset;
            let sub_end = (sub_start + body.len()).min(clean_end);
            let shifted = shift_and_clip_runs(&runs, sub_start, sub_end, &body);
            out.push(ProvenancedBlock {
                block: ReflowBlock::ReferenceListItem {
                    page_index,
                    index: idx,
                    text: body,
                },
                runs: shifted,
                y_top,
                y_bottom,
                flow: None,
                cells: Vec::new(),
            });
        } else {
            let idx = refs.next_index;
            refs.next_index += 1;
            let shifted = shift_and_clip_runs(&runs, lead_trim, clean_end, clean);
            out.push(ProvenancedBlock {
                block: ReflowBlock::ReferenceListItem {
                    page_index,
                    index: idx,
                    text: clean.to_owned(),
                },
                runs: shifted,
                y_top,
                y_bottom,
                flow: None,
                cells: Vec::new(),
            });
        }
        return;
    }

    let inline_citations = extract_inline_citations(clean);
    let shifted = shift_and_clip_runs(&runs, lead_trim, clean_end, clean);
    out.push(ProvenancedBlock {
        block: ReflowBlock::Paragraph {
            page_index,
            text: clean.to_owned(),
            inline_citations,
        },
        runs: shifted,
        y_top,
        y_bottom,
        flow,
        cells: Vec::new(),
    });
}

/// Where the reading-view scan is with respect to a reference list.
struct ReferenceState {
    /// A "References" heading was passed and the list has not been closed by a later heading.
    in_references: bool,
    /// The number the next entry gets when the list does not number its entries itself.
    next_index: usize,
    /// The lines of the list so far. Entries are cut only once the whole list is known, because
    /// how a list marks a new entry is a property of the list, not of one line.
    lines: Vec<RefLine>,
    /// What the list looked like, once it was split. A heading ends the list, but a numbered one
    /// is taken up again by a line with its next number (a float or a heading of another column
    /// can come between).
    profile: Option<ListProfile>,
}

#[derive(Clone, Copy)]
struct ListProfile {
    style: Option<MarkerStyle>,
    line_height: f32,
}

impl Default for ReferenceState {
    fn default() -> Self {
        Self {
            in_references: false,
            next_index: 1,
            lines: Vec::new(),
            profile: None,
        }
    }
}

struct RefLine {
    page_index: usize,
    text: String,
    runs: Vec<WordByteRun>,
    x_start: f32,
    x_end: f32,
    y: f32,
    h: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerStyle {
    Bracket,
    Paren,
    Dot,
    RightParen,
    Bare,
    /// Author-year keys such as `[ADG+16]`: they mark an entry but do not number it.
    Key,
}

/// The mark a line begins with, if it could open an entry: its style and number (0 for a key).
fn reference_marker(text: &str) -> Option<(MarkerStyle, usize)> {
    let text = text.trim();
    let number = |s: &str| -> Option<usize> {
        let s = s.trim();
        (!s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
            .filter(|n| *n >= 1)
    };
    if let Some(rest) = text.strip_prefix('[') {
        let (inner, _) = rest.split_once(']')?;
        if let Some(n) = number(inner) {
            return Some((MarkerStyle::Bracket, n));
        }
        let key = inner.trim().trim_end_matches(|c: char| c.is_ascii_lowercase());
        let is_key = inner.len() <= 16
            && inner.starts_with(char::is_alphabetic)
            && key.len() >= 3
            && key.bytes().rev().take(2).all(|b| b.is_ascii_digit());
        return is_key.then_some((MarkerStyle::Key, 0));
    }
    if let Some(rest) = text.strip_prefix('(') {
        let (inner, _) = rest.split_once(')')?;
        return number(inner).map(|n| (MarkerStyle::Paren, n));
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let n = number(&text[..digits])?;
    let rest = &text[digits..];
    let style = match rest.bytes().next() {
        None => MarkerStyle::Bare,
        Some(b' ') => MarkerStyle::Bare,
        Some(b'.') if rest.len() == 1 || rest.starts_with(". ") => MarkerStyle::Dot,
        Some(b')') if rest.len() == 1 || rest.starts_with(") ") => MarkerStyle::RightParen,
        _ => return None,
    };
    Some((style, n))
}

/// One row of a reference list can reach us in two pieces that the page layout read apart: a
/// number set in a column of its own (before or after the text), or a gap in a justified line that
/// puts the right-hand piece first. Join each such pair. `None` when the page has none.
fn join_split_rows(lines: &[FlowLine], words: &DocumentWords) -> Option<Vec<FlowLine>> {
    let is_lone_number = |l: &FlowLine| {
        let t = l.text.as_str();
        // A year that wraps onto a line of its own (`2003.`) is text.
        t.len() <= 6
            && !t.contains(' ')
            && (t.len() <= 4 || t.starts_with(['[', '(']))
            && !t.bytes().all(|b| b.is_ascii_digit())
            && reference_marker(t).is_some_and(|(s, _)| s != MarkerStyle::Key)
    };
    let same_row = |a: &FlowLine, b: &FlowLine| (a.y - b.y).abs() < a.h * 0.6;
    // (left piece, right piece)
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (i, mark) in lines.iter().enumerate().filter(|(_, l)| is_lone_number(l)) {
        let text = lines.iter().position(|l| {
            same_row(mark, l)
                && l.x_start >= mark.x_end - 0.004
                && l.x_start - mark.x_end < 0.06
        });
        if let Some(text) = text {
            pairs.push((i, text));
        }
    }
    for (i, pair) in lines.windows(2).enumerate() {
        let (right, left) = (&pair[0], &pair[1]);
        if same_row(left, right) && (-0.004..0.025).contains(&(right.x_start - left.x_end)) {
            pairs.push((i + 1, i));
        }
    }
    if pairs.is_empty() {
        return None;
    }
    let mut out = lines.to_vec();
    let mut used = vec![false; lines.len()];
    let mut taken = vec![false; lines.len()];
    for (left, right) in pairs {
        if used[left] || used[right] {
            continue;
        }
        (used[left], used[right], taken[left]) = (true, true, true);
        let mut text = lines[left].text.clone();
        let mut runs = lines[left].word_runs.clone();
        join_hyphenated_line_with_runs(&mut text, &mut runs, &lines[right].text, &lines[right].word_runs, words);
        out[right].text = text;
        out[right].word_runs = runs;
        out[right].x_start = lines[left].x_start;
    }
    let mut taken = taken.into_iter();
    out.retain(|_| taken.next() != Some(true));
    Some(out)
}

/// One part of a split list: an entry with its number, or lines that are not part of any entry.
struct RefPart {
    index: Option<usize>,
    lines: Vec<usize>,
}

/// The line starts where a sentence or a citation could: with a capital, a bracket or a name prefix.
fn starts_like_entry(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with('[')
        || t.chars().next().is_some_and(|c| c.is_alphabetic() && !c.is_lowercase())
        || ["van ", "von ", "de ", "del ", "den ", "der ", "di ", "da ", "le ", "la "]
            .iter()
            .any(|p| t.starts_with(p))
}

fn ends_like_entry(text: &str) -> bool {
    let t = text.trim_end();
    t.ends_with(['.', ')', ']'])
        || t.ends_with(|c: char| c.is_ascii_digit())
        || t.rsplit(' ').next().is_some_and(|w| w.contains("://") || w.starts_with("doi"))
}

/// Cut a reference list into entries.
///
/// The list is read for how it marks a new entry, in this order: its own numbers or keys, then a
/// hanging or first-line indent (whichever the first line of the list shows), then extra space
/// between entries, and last a short closing line. Every other line continues the entry before it,
/// also over a column or page break.
fn split_reference_list(
    lines: &[RefLine],
    next_index: &mut usize,
    profile: &mut Option<ListProfile>,
) -> Vec<RefPart> {
    let n = lines.len();
    if n == 0 {
        return Vec::new();
    }
    // A column is a run of lines going down the page at about the same left edge.
    let mut column = vec![0usize; n];
    for i in 1..n {
        let (p, l) = (&lines[i - 1], &lines[i]);
        let new = l.page_index != p.page_index || l.y < p.y - p.h || (l.x_start - p.x_start).abs() > 0.2;
        column[i] = column[i - 1] + usize::from(new);
    }
    let columns = column[n - 1] + 1;
    let median_or = |mut v: Vec<f32>, or: f32| median_f32(&mut v).unwrap_or(or);
    // The lines right under the heading are certainly entries, so they give the list's type size.
    let list_h = match profile {
        Some(p) => p.line_height,
        None => median_or(lines.iter().take(6).map(|l| l.h).collect(), 0.012),
    };
    let mut steps: Vec<f32> = (1..n)
        .filter(|&i| column[i] == column[i - 1])
        .map(|i| lines[i].y - lines[i - 1].y)
        .filter(|d| *d > list_h * 0.5)
        .collect();
    steps.sort_by(f32::total_cmp);
    // Line pitch inside an entry: a low quantile, so that space between entries does not count.
    let pitch = steps.get(steps.len() / 4).copied().unwrap_or(list_h * 1.3);
    let wide_step = steps.get(steps.len() * 9 / 10).copied().unwrap_or(pitch);
    let indents: Vec<f32> = (1..n)
        .filter(|&i| column[i] == column[i - 1])
        .map(|i| (lines[i].x_start - lines[i - 1].x_start).abs())
        .filter(|d| (0.008..0.12).contains(d))
        .collect();
    let hang = (indents.len() >= 2).then(|| median_or(indents, 0.02));

    // Left margin of every column. A column that shows one level only (say, the end of an entry
    // alone on the last page) is compared with the columns that show both.
    let mut low = vec![f32::MAX; columns];
    let mut high = vec![0.0f32; columns];
    for (i, l) in lines.iter().enumerate() {
        low[column[i]] = low[column[i]].min(l.x_start);
        high[column[i]] = high[column[i]].max(l.x_start);
    }
    let mut margin = low.clone();
    if let Some(hang) = hang {
        let full: Vec<f32> = (0..columns)
            .filter(|&c| high[c] - low[c] > hang * 0.5)
            .map(|c| low[c])
            .collect();
        for c in (0..columns).filter(|&c| high[c] - low[c] <= hang * 0.5) {
            let x = low[c];
            let off = |m: f32| (x - m).abs().min((x - m - hang).abs());
            if let Some(&m) = full.iter().min_by(|a, b| off(**a).total_cmp(&off(**b))) {
                if off(m) < 0.06 && (x - m - hang).abs() < (x - m).abs() {
                    margin[c] = x - hang;
                }
            }
        }
    }
    let indented = |i: usize| hang.is_some_and(|h| lines[i].x_start - margin[column[i]] > h * 0.5);

    let marks: Vec<Option<(MarkerStyle, usize)>> =
        lines.iter().map(|l| reference_marker(&l.text)).collect();
    let counts_from_one = |style: MarkerStyle| {
        let first = marks.iter().position(|m| *m == Some((style, 1)));
        first.is_some_and(|at| marks[at..].contains(&Some((style, 2))))
    };
    let found_style = match marks[0] {
        Some((MarkerStyle::Bare, first))
            if marks[1..].contains(&Some((MarkerStyle::Bare, first + 1))) =>
        {
            Some(MarkerStyle::Bare)
        }
        Some((style, _)) if style != MarkerStyle::Bare => Some(style),
        // The first line can be a running head: look for a list counting from one.
        _ => [MarkerStyle::Bracket, MarkerStyle::Dot, MarkerStyle::Paren, MarkerStyle::RightParen]
            .into_iter()
            .find(|s| counts_from_one(*s)),
    };
    let style = profile.map_or(found_style, |p| p.style);
    // The first line with another under it in its column: a running head stands alone.
    let first_indented = indented((1..n).find(|&i| column[i] == column[i - 1]).map_or(0, |i| i - 1));
    let spaced = steps.iter().filter(|d| **d > pitch * 1.3).count() >= 2;
    let right_edge: Vec<f32> = (0..columns)
        .map(|c| {
            (0..n)
                .filter(|&i| column[i] == c)
                .fold(0.0f32, |r, i| r.max(lines[i].x_end))
        })
        .collect();

    let mut parts: Vec<RefPart> = Vec::new();
    // The entry that further lines continue.
    let mut entry: Option<usize> = None;
    let mut outside = false;
    // A list taken up again after a heading only goes on with its next number.
    let mut number: Option<usize> = profile.map(|_| *next_index - 1);
    // Column and left edge of the last number, and of the last text under it.
    let (mut mark_at, mut text_at) = ((usize::MAX, 0.0f32), (usize::MAX, 0.0f32));
    for (i, line) in lines.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| &lines[p]);
        let same_column = i > 0 && column[i] == column[i - 1];
        let step = prev.filter(|_| same_column).map(|p| line.y - p.y);
        let jump = !same_column || step.is_some_and(|d| d > pitch * 1.3);
        let start = match style {
            Some(MarkerStyle::Key) => marks[i].is_some_and(|(s, _)| s == MarkerStyle::Key),
            Some(style) => marks[i].is_some_and(|(s, found)| {
                if s != style {
                    return false;
                }
                let Some(last) = number else {
                    return true;
                };
                // "12. Springer" on an indented second line is text, not entry 12.
                let under_text = text_at.0 == column[i] && line.x_start > text_at.1 - 0.004;
                let in_margin = mark_at.0 != column[i] || line.x_start < mark_at.1 + 0.012;
                // A later number at the margin of a new column: the page layout lost some rows.
                let new_column = mark_at.0 != column[i] && !indented(i) && found > last;
                !under_text
                    && (found == last + 1
                        || new_column
                        || (in_margin && (found == 1 || (last + 2..=last + 3).contains(&found))))
            }),
            None if i == 0 => true,
            None if hang.is_some() => indented(i) == first_indented,
            None => prev.is_some_and(|p| {
                if spaced && same_column {
                    step.is_some_and(|d| d > pitch * 1.3)
                } else {
                    let short = spaced || p.x_end < right_edge[column[i - 1]] - 0.03;
                    short && ends_like_entry(&p.text) && starts_like_entry(&line.text)
                }
            }),
        };
        // Text that cannot belong to an entry: a caption, a running head or foot, other type,
        // or a note set apart after the list.
        let numbered = style.is_some();
        let apart = step.is_some_and(|d| d > (pitch * 3.0).max(wide_step * 1.6));
        let other_type = (line.h / list_h - 1.0).abs() > 0.08;
        let loose = |other: Option<&RefLine>| {
            other.is_some_and(|o| o.page_index == line.page_index && (o.y - line.y).abs() > pitch * 1.8)
        };
        let furniture = (line.y < TOP_FURNITURE_MAX_Y && loose(lines.get(i + 1)))
            || (line.y > BOTTOM_FURNITURE_MIN_Y && loose(prev));
        let unindented = numbered && hang.is_some() && jump && line.x_start - margin[column[i]] < 0.006;
        let foreign = parse_figure_callout(&line.text).is_some()
            || furniture
            || (other_type && (jump || outside))
            || apart
            || unindented;
        if foreign && !(numbered && start) {
            outside = true;
        } else if start && (numbered || jump || !outside) {
            outside = false;
        } else if outside && jump && indented(i) && !other_type {
            outside = false;
        }

        if outside {
            match parts.last_mut() {
                Some(RefPart { index: None, lines }) if !jump => lines.push(i),
                _ => parts.push(RefPart { index: None, lines: vec![i] }),
            }
            continue;
        }
        if start {
            let index = match marks[i] {
                Some((s, found)) if Some(s) == style && s != MarkerStyle::Key => {
                    number = Some(found);
                    mark_at = (column[i], line.x_start);
                    text_at = (usize::MAX, 0.0);
                    found
                }
                _ => *next_index,
            };
            *next_index = index + 1;
            entry = Some(parts.len());
            parts.push(RefPart { index: Some(index), lines: vec![i] });
        } else if let Some(at) = entry {
            if mark_at.0 == column[i] && line.x_start > mark_at.1 + 0.008 {
                text_at = (column[i], line.x_start);
            }
            parts[at].lines.push(i);
        } else {
            parts.push(RefPart { index: None, lines: vec![i] });
        }
    }
    // A part with no entry says nothing about what the list looks like.
    if profile.is_none() && entry.is_some() {
        *profile = Some(ListProfile {
            style,
            line_height: list_h,
        });
    }
    parts
}

/// Emit the collected reference list as entries and empty `refs.lines`.
fn flush_reference_list(
    refs: &mut ReferenceState,
    words: &DocumentWords,
    out: &mut Vec<ProvenancedBlock>,
) {
    if refs.lines.is_empty() {
        return;
    }
    let lines = std::mem::take(&mut refs.lines);
    let parts = split_reference_list(&lines, &mut refs.next_index, &mut refs.profile);
    for part in parts {
        let Some(first) = part.lines.first().map(|&i| &lines[i]) else {
            continue;
        };
        let page_index = first.page_index;
        let mut text = String::new();
        let mut runs = Vec::new();
        let (mut y_top, mut y_bottom) = (first.y, first.y + first.h);
        for &i in &part.lines {
            let line = &lines[i];
            join_hyphenated_line_with_runs(&mut text, &mut runs, &line.text, &line.runs, words);
            if line.page_index == page_index {
                y_top = y_top.min(line.y);
                y_bottom = y_bottom.max(line.y + line.h);
            }
        }
        let Some(index) = part.index else {
            let mut prose = ReferenceState::default();
            push_classified_block(page_index, text, runs, y_top, y_bottom, None, None, &mut prose, out);
            continue;
        };
        // The entry's number is shown by the list itself, so it is not repeated in its text.
        let body = match reference_marker(&text) {
            Some((MarkerStyle::Bare, found)) if found == index => text
                .split_once(' ')
                .map(|(_, body)| body.trim_start()),
            _ => parse_explicit_reference_prefix_with_offset(&text)
                .filter(|(found, _, _)| *found == index)
                .map(|(_, _, at)| &text[at..]),
        };
        let start = body.map_or(0, |b| b.as_ptr() as usize - text.as_ptr() as usize);
        let body = text[start..].trim_end();
        let runs = shift_and_clip_runs(&runs, start, start + body.len(), body);
        out.push(ProvenancedBlock {
            block: ReflowBlock::ReferenceListItem {
                page_index,
                index,
                text: body.to_owned(),
            },
            runs,
            y_top,
            y_bottom,
            flow: None,
            cells: Vec::new(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn build_blocks_for_page_internal(
    doc: &PdfDocumentData,
    page_index: usize,
    cached_layout: Option<&AnalyzedPageLayout>,
    refs: &mut ReferenceState,
    running: &RunningLines,
    document_text: DocumentText,
    words_known: &DocumentWords,
    out: &mut Vec<ProvenancedBlock>,
) {
    let words = doc.words(page_index);

    if words.is_empty() {
        let raw = doc
            .page_texts
            .get(page_index)
            .map(String::as_str)
            .unwrap_or("");
        for chunk in raw.split("\n\n") {
            let trimmed = chunk.trim();
            if trimmed.is_empty() || looks_like_page_number_label(trimmed) {
                continue;
            }
            if refs.in_references {
                flush_reference_list(refs, words_known, out);
                for line in trimmed.lines() {
                    let l = line.trim();
                    if !l.is_empty() && !looks_like_page_number_label(l) {
                        push_classified_block(
                            page_index,
                            l.to_owned(),
                            Vec::new(),
                            0.0,
                            1.0,
                            None,
                            None,
                            refs,
                            out,
                        );
                    }
                }
            } else {
                let single_line = !trimmed.contains('\n');
                let heading = if single_line {
                    detect_heading_level(trimmed, 0.015, 0.015, page_index, refs.in_references)
                } else {
                    None
                };
                let normalized = trimmed
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                push_classified_block(
                    page_index,
                    normalized,
                    Vec::new(),
                    0.0,
                    1.0,
                    heading,
                    None,
                    refs,
                    out,
                );
            }
        }
        return;
    }

    let owned_layout;
    let layout = match cached_layout {
        Some(l) => l,
        None => {
            owned_layout = analyze_page_layout(page_index, words);
            &owned_layout
        }
    };
    // Tables are read on their own, and the rest of the page as if they were not there.
    let rules = doc.rules.of_page(page_index);
    let page_size = doc.page_dims.get(page_index).copied().unwrap_or((612.0, 792.0));
    // Nothing that goes wrong with a table may take the rest of the document with it.
    let captions = captions_of(&layout.flow_lines);
    let find = std::panic::AssertUnwindSafe(|| tables::find(words, &rules, &captions, page_size));
    let found = std::panic::catch_unwind(find).unwrap_or_default();
    let without_tables;
    let layout = if found.is_empty() {
        layout
    } else {
        let mut in_table = vec![false; words.len()];
        for &i in found.iter().flat_map(|table| table.cells.iter().flatten().flatten()) {
            in_table[i] = true;
        }
        without_tables = layout.without_words(&in_table).unwrap_or_else(|| {
            let mut rest = words.to_vec();
            rest.iter_mut().zip(&in_table).for_each(|(word, taken)| word.style.hidden |= taken);
            analyze_page_layout(page_index, &rest)
        });
        &without_tables
    };
    let first_block = out.len();
    let has_references = refs.in_references
        || layout.flow_lines.iter().any(|l| is_references_heading(&l.text));
    let joined = has_references
        .then(|| join_split_rows(&layout.flow_lines, words_known))
        .flatten();
    let flow_lines = joined.as_deref().unwrap_or(&layout.flow_lines);
    if flow_lines.is_empty() {
        place_tables(page_index, words, found, out, first_block);
        return;
    }

    // Character-weighted median over prose lines prevents small-font sidebars, footnotes, or
    // short labels from pulling `body_h` down and causing normal body lines to look like headings.
    // A reference list is set smaller than the text above it, so the lines from a "References"
    // heading on are left out; otherwise they would outweigh a short body and every body line
    // would look taller than body text. A page that continues a list has only references, so it
    // is measured against itself.
    let body_lines = match flow_lines
        .iter()
        .position(|l| is_references_heading(&l.text))
        .filter(|_| !refs.in_references)
    {
        Some(0) | None => flow_lines,
        Some(refs_at) => &flow_lines[..refs_at],
    };
    let mut weighted_prose: Vec<(f32, usize)> = body_lines
        .iter()
        .filter(|l| {
            !is_running_furniture(l, running)
                && word_count(&l.text) >= 4
        })
        .map(|l| (l.h, l.text.chars().count().max(1)))
        .collect();
    if weighted_prose.is_empty() {
        weighted_prose = body_lines
            .iter()
            .filter(|l| !is_running_furniture(l, running))
            .map(|l| (l.h, l.text.chars().count().max(1)))
            .collect();
    }
    if weighted_prose.is_empty() {
        weighted_prose = flow_lines
            .iter()
            .map(|l| (l.h, l.text.chars().count().max(1)))
            .collect();
    }
    // A page of figures or notes is measured against the text of the whole document.
    let body_h = weighted_median_f32(&mut weighted_prose)
        .unwrap_or(0.015)
        .max(document_text.height)
        .max(0.008);

    // The part of the page each line is in, and its edges.
    let mut regions: Vec<(f32, f32)> = Vec::new();
    let region_of: Vec<usize> = (flow_lines.iter())
        .map(|line| {
            match regions.last_mut() {
                Some(region) if !line.force_break => {
                    *region = (region.0.min(line.x_start), region.1.max(line.x_end));
                }
                _ => regions.push((line.x_start, line.x_end)),
            }
            regions.len() - 1
        })
        .collect();
    let flow_at = |last: usize| {
        let line = &flow_lines[last];
        let region = region_of[last];
        let (x0, x1) = regions[region];
        let slack = (x1 - x0) * 0.1;
        Flow {
            page_index,
            region,
            column: (x0, x1),
            line_h: line.h,
            last_line_full: if rtl::has_rtl(&line.text) {
                line.x_start <= x0 + slack
            } else {
                line.x_end >= x1 - slack
            },
        }
    };

    let mut cur_text = String::new();
    let mut cur_runs: Vec<WordByteRun> = Vec::new();
    let mut cur_last = 0usize;
    let mut cur_y_top = 0.0f32;
    let mut cur_y_bottom = 0.0f32;
    let mut cur_heading_level: Option<u8> = None;
    let mut prev_bottom = 0.0f32;
    let mut prev_x_start = 0.0f32;
    let mut prev_x_end = 0.0f32;

    let mut i = 0usize;
    while i < flow_lines.len() {
        let line = &flow_lines[i];
        if is_running_furniture(line, running) {
            i += 1;
            continue;
        }

        // Case 1: A `Table N` caption immediately followed by aligned multi-column rows.
        if !refs.in_references {
            if let Some((label, caption)) = parse_figure_callout(&line.text) {
                if label.to_ascii_lowercase().starts_with("table") {
                    if let Some((next_idx, headers, rows)) = try_consume_table_rows(
                        flow_lines,
                        i + 1,
                        body_h,
                        page_index,
                        2,
                        running,
                    ) {
                        if !cur_text.trim().is_empty() {
                            let text = std::mem::take(&mut cur_text);
                            let runs = std::mem::take(&mut cur_runs);
                            let h_lvl = cur_heading_level.take();
                            push_classified_block(
                                page_index,
                                text,
                                runs,
                                cur_y_top,
                                cur_y_bottom,
                                h_lvl,
                                Some(flow_at(cur_last)),
                                refs,
                                out,
                            );
                        }
                        let mut tbl_y_top = line.y;
                        let mut tbl_y_bottom = line.y + line.h;
                        for l in &flow_lines[i + 1..next_idx] {
                            tbl_y_top = tbl_y_top.min(l.y);
                            tbl_y_bottom = tbl_y_bottom.max(l.y + l.h);
                        }
                        out.push(ProvenancedBlock {
                            block: ReflowBlock::Table {
                                page_index,
                                label: Some(label),
                                caption: if caption.is_empty() {
                                    None
                                } else {
                                    Some(caption)
                                },
                                headers,
                                rows,
                            },
                            runs: Vec::new(),
                            y_top: tbl_y_top,
                            y_bottom: tbl_y_bottom,
                            flow: None,
                            cells: Vec::new(),
                        });
                        if let Some(last_tbl) = flow_lines.get(next_idx.saturating_sub(1)) {
                            prev_bottom = last_tbl.y + last_tbl.h;
                            prev_x_start = last_tbl.x_start;
                            prev_x_end = last_tbl.x_end;
                        }
                        i = next_idx;
                        continue;
                    }
                }
            }

            // Case 2: Standalone aligned multi-column table block (>= 3 rows, e.g. caption below).
            // Without a caption it is as likely a formula or a figure, so it must stand between
            // two rules.
            if line_looks_tabular_candidate(line, body_h, page_index) {
                if let Some((next_idx, headers, rows)) =
                    try_consume_table_rows(flow_lines, i, body_h, page_index, 3, running).filter(
                        |(next_idx, ..)| is_between_rules(&flow_lines[i..*next_idx], &rules.level, page_size),
                    )
                {
                    if !cur_text.trim().is_empty() {
                        let text = std::mem::take(&mut cur_text);
                        let runs = std::mem::take(&mut cur_runs);
                        let h_lvl = cur_heading_level.take();
                        push_classified_block(
                            page_index,
                            text,
                            runs,
                            cur_y_top,
                            cur_y_bottom,
                            h_lvl,
                            Some(flow_at(cur_last)),
                            refs,
                            out,
                        );
                    }
                    let mut tbl_y_top = line.y;
                    let mut tbl_y_bottom = line.y + line.h;
                    for l in &flow_lines[i..next_idx] {
                        tbl_y_top = tbl_y_top.min(l.y);
                        tbl_y_bottom = tbl_y_bottom.max(l.y + l.h);
                    }
                    out.push(ProvenancedBlock {
                        block: ReflowBlock::Table {
                            page_index,
                            label: None,
                            caption: None,
                            headers,
                            rows,
                        },
                        runs: Vec::new(),
                        y_top: tbl_y_top,
                        y_bottom: tbl_y_bottom,
                        flow: None,
                        cells: Vec::new(),
                    });
                    if let Some(last_tbl) = flow_lines.get(next_idx.saturating_sub(1)) {
                        prev_bottom = last_tbl.y + last_tbl.h;
                        prev_x_start = last_tbl.x_start;
                        prev_x_end = last_tbl.x_end;
                    }
                    i = next_idx;
                    continue;
                }
            }
        }

        // A numbered list that a heading ended is taken up again by its next number.
        let resumes = !refs.in_references
            && refs.profile.and_then(|p| p.style).is_some_and(|style| {
                reference_marker(&line.text) == Some((style, refs.next_index))
            });
        let goes_on = cur_heading_level.is_some()
            && heading_goes_on(
                flow_lines,
                &region_of,
                document_text.font,
                (cur_last, i),
                regions[region_of[i]].1,
            );
        let line_heading = if goes_on {
            cur_heading_level
        } else {
            heading_level_in_flow(
                flow_lines,
                &region_of,
                i,
                (body_h, document_text.font),
                page_index,
                refs.in_references || resumes,
            )
        };
        let starts_figure = parse_figure_callout(&line.text).is_some();
        let vertical_gap = if cur_text.is_empty() {
            0.0
        } else {
            line.y - prev_bottom
        };
        // A line set further right starts a paragraph, unless the one before runs on to the end
        // of the column: then it is a list item or an entry with its first line hung out.
        let is_indent_break = !cur_text.is_empty()
            && vertical_gap >= -body_h * 0.2
            && (line.x_start - prev_x_start) > 0.018
            && prev_x_end < 0.86
            && (line_ends_sentence(&flow_lines[cur_last].text)
                || !flow_at(cur_last).last_line_full);
        let is_y_jump_break = !cur_text.is_empty()
            && (vertical_gap > body_h * 1.10 || vertical_gap < -body_h * 2.0);

        let should_flush = !cur_text.is_empty()
            && !goes_on
            && (line.force_break
                || is_y_jump_break
                || is_indent_break
                || starts_figure
                || resumes
                || line_heading.is_some()
                || (cur_heading_level.is_some() && line_heading != cur_heading_level));

        if should_flush {
            let text = std::mem::take(&mut cur_text);
            let runs = std::mem::take(&mut cur_runs);
            let h_lvl = cur_heading_level.take();
            push_classified_block(
                page_index,
                text,
                runs,
                cur_y_top,
                cur_y_bottom,
                h_lvl,
                Some(flow_at(cur_last)),
                refs,
                out,
            );
        }

        refs.in_references |= resumes;

        if refs.in_references && cur_text.is_empty() {
            // A line of the list, unless it is a heading that ends it.
            let repeated_header = is_references_heading(&line.text)
                && !refs.lines.is_empty()
                && line.y < 0.1;
            if repeated_header {
                i += 1;
                continue;
            }
            let closes = is_references_heading(&line.text)
                || (line_heading.is_some()
                    && parse_explicit_reference_prefix(&line.text).is_none()
                    && refs.lines.last().is_none_or(|last| {
                        line.h >= last.h * 1.1
                            || is_post_references_heading(&line.text)
                            || (line.y - last.y).abs() > last.h * 2.5
                    }));
            if !closes {
                // Digits alone beside a list are line numbers or page numbers.
                if line.text.bytes().all(|b| b.is_ascii_digit()) {
                    i += 1;
                    continue;
                }
                refs.lines.push(RefLine {
                    page_index,
                    text: line.text.clone(),
                    runs: line.word_runs.clone(),
                    x_start: line.x_start,
                    x_end: line.x_end,
                    y: line.y,
                    h: line.h,
                });
                i += 1;
                continue;
            }
            flush_reference_list(refs, words_known, out);
            refs.in_references = false;
        }

        if cur_text.is_empty() {
            cur_heading_level = line_heading;
            cur_y_top = line.y;
            cur_y_bottom = line.y + line.h;
        } else {
            cur_y_top = cur_y_top.min(line.y);
            cur_y_bottom = cur_y_bottom.max(line.y + line.h);
        }
        join_hyphenated_line_with_runs(&mut cur_text, &mut cur_runs, &line.text, &line.word_runs, words_known);
        prev_bottom = line.y + line.h;
        prev_x_start = line.x_start;
        prev_x_end = line.x_end;
        cur_last = i;
        i += 1;
    }

    if !cur_text.trim().is_empty() {
        push_classified_block(
            page_index,
            cur_text,
            cur_runs,
            cur_y_top,
            cur_y_bottom,
            cur_heading_level,
            Some(flow_at(cur_last)),
            refs,
            out,
        );
    }
    place_tables(page_index, words, found, out, first_block);
}

/// Returns `true` when `prev_text` on page `N` did not finish a sentence and should be stitched
/// seamlessly into `next_text` on page `N+1`.
fn paragraph_continues_across_page(prev_text: &str, next_text: &str) -> bool {
    let p = prev_text.trim_end();
    let n = next_text.trim_start();
    if p.is_empty() || n.is_empty() {
        return false;
    }
    let lower_p = p.to_ascii_lowercase();
    if lower_p.starts_with("*for correspondence")
        || lower_p.starts_with("for correspondence")
        || lower_p.starts_with("competing interests")
        || lower_p.starts_with("funding:")
        || lower_p.starts_with("copyright")
        || lower_p.starts_with("doi:")
    {
        return false;
    }
    let Some(last_ch) = p.chars().last() else {
        return false;
    };
    !matches!(last_ch, '.' | '?' | '!' | ':' | '”' | '"')
}

/// Whether two paragraphs have letters of one size.
fn same_line_height(a: &Flow, b: &Flow) -> bool {
    (a.line_h - b.line_h).abs() <= a.line_h.max(b.line_h) * 0.07
}

/// Whether two parts of the page are about as wide, as the columns of one text are.
fn same_column_width(a: &Flow, b: &Flow) -> bool {
    let (a, b) = (a.column.1 - a.column.0, b.column.1 - b.column.0);
    a.min(b) >= a.max(b) * 0.7
}

/// Join the parts of paragraphs that a page, a column or a figure divides, over the captions,
/// tables, notes and margin texts that stand between them. The runs keep every word's place.
fn stitch_divided_paragraphs(
    blocks: Vec<ProvenancedBlock>,
    words: &DocumentWords,
) -> Vec<ProvenancedBlock> {
    /// A paragraph may go on this many pages later: whole pages of figures can stand between.
    const MAX_PAGES: usize = 2;
    let mut out: Vec<ProvenancedBlock> = Vec::with_capacity(blocks.len());
    // The last paragraph of the running text, and whether a figure or table stands after it.
    let mut open: Option<(usize, bool)> = None;
    for block in blocks {
        let next = match &block.block {
            ReflowBlock::Paragraph { text, .. } => text,
            ReflowBlock::FigureCallout { .. } | ReflowBlock::Table { .. } => {
                if let Some((_, over_figure)) = open.as_mut() {
                    *over_figure = true;
                }
                out.push(block);
                continue;
            }
            _ => {
                open = None;
                out.push(block);
                continue;
            }
        };
        let last = open.and_then(|(at, over_figure)| match (&out[at].block, out[at].flow) {
            (ReflowBlock::Paragraph { text, .. }, Some(flow)) => Some((at, over_figure, text, flow)),
            _ => None,
        });
        let (Some((at, over_figure, prev, before)), Some(flow)) = (last, block.flow) else {
            open = block.flow.is_some().then_some((out.len(), false));
            out.push(block);
            continue;
        };
        let unfinished =
            paragraph_continues_across_page(prev, next) && !line_ends_sentence(prev);
        let near = flow.page_index <= before.page_index + MAX_PAGES;
        let starts_lower = next.chars().next().is_some_and(char::is_lowercase);
        // A part of one short line says nothing about the width of its column.
        let alike = same_line_height(&before, &flow)
            && (starts_lower || same_column_width(&before, &flow));
        let divided =
            over_figure || (flow.page_index, flow.region) != (before.page_index, before.region);
        let goes_on = before.last_line_full || prev.ends_with('-') || starts_lower;
        if unfinished && near && alike && divided && goes_on {
            let ReflowBlock::Paragraph { text, .. } = block.block else {
                continue;
            };
            let target = &mut out[at];
            if let ReflowBlock::Paragraph {
                text: prev,
                inline_citations,
                ..
            } = &mut target.block
            {
                join_hyphenated_line_with_runs(prev, &mut target.runs, &text, &block.runs, words);
                *inline_citations = extract_inline_citations(prev);
            }
            target.flow = Some(flow);
            open = Some((at, false));
            continue;
        }
        // A smaller text beside an unfinished paragraph (a note, a margin text) does not end it.
        if !(unfinished && near && !alike && flow.line_h <= before.line_h * 1.07) {
            open = Some((out.len(), false));
        }
        out.push(block);
    }
    out
}

/// How the text of a whole document is set.
#[derive(Debug, Clone, Copy, Default)]
struct DocumentText {
    height: f32,
    /// Its font, or zero when it is not known.
    font: u32,
}

/// The height and font that most letters of a document have, without the reference list, which is
/// set smaller and can be longer than a short paper.
fn document_text(pages: &[Option<Arc<AnalyzedPageLayout>>]) -> DocumentText {
    let mut in_references = false;
    let mut fonts: HashMap<u32, usize> = HashMap::new();
    // Letters by height, in steps of 2 %.
    let mut letters: HashMap<i32, (usize, f32)> = HashMap::new();
    for line in pages.iter().flatten().flat_map(|layout| &layout.flow_lines) {
        if is_references_heading(&line.text) {
            in_references = true;
        } else if in_references && is_post_references_heading(&line.text) {
            in_references = false;
        }
        if !in_references && line.h > 0.0 && word_count(&line.text) >= 6 {
            let chars = line.text.chars().count();
            let entry = letters.entry((line.h.ln() / 0.02).round() as i32).or_default();
            entry.0 += chars;
            entry.1 += line.h * chars as f32;
            *fonts.entry(line.font).or_default() += chars;
        }
    }
    DocumentText {
        height: (letters.values())
            .max_by_key(|(chars, _)| *chars)
            .map_or(0.0, |(chars, sum)| sum / *chars as f32),
        font: (fonts.into_iter().filter(|(font, _)| *font != 0))
            .max_by_key(|(font, chars)| (*chars, *font))
            .map_or(0, |(font, _)| font),
    }
}

pub(crate) fn build_provenanced_blocks_cached(
    doc: &PdfDocumentData,
    layout_cache: &SharedPageLayoutCache,
) -> (Vec<ProvenancedBlock>, bool) {
    doc.read_later_pages();
    let page_count = doc.page_count();
    let mut layouts: Vec<Option<Arc<AnalyzedPageLayout>>> = Vec::with_capacity(page_count);
    let mut has_two_col = false;
    for page_index in 0..page_count {
        let words = doc.words(page_index);
        if words.is_empty() {
            layouts.push(None);
        } else {
            let analyzed = analyze_page_layout_cached(layout_cache, page_index, words);
            if analyzed.has_two_col() {
                has_two_col = true;
            }
            layouts.push(Some(analyzed));
        }
    }

    let running = collect_running_lines(&layouts);
    let document_text = document_text(&layouts);
    let words = DocumentWords::collect(&layouts);
    let mut out = Vec::new();
    let mut refs = ReferenceState::default();

    for page_index in 0..page_count {
        let layout_ref = layouts.get(page_index).and_then(|o| o.as_deref());
        build_blocks_for_page_internal(
            doc,
            page_index,
            layout_ref,
            &mut refs,
            &running,
            document_text,
            &words,
            &mut out,
        );
    }
    flush_reference_list(&mut refs, &words, &mut out);
    (stitch_divided_paragraphs(out, &words), has_two_col)
}

/// Extract structured scholarly reflow blocks across every page of `doc`,
/// automatically detecting 2-column pages, extracting inline tables, stripping running
/// headers/footers, and stitching unfinished paragraphs seamlessly across page breaks.
pub fn build_structured_blocks(doc: &PdfDocumentData) -> Vec<ReflowBlock> {
    let cache = SharedPageLayoutCache::new();
    build_provenanced_blocks_cached(doc, &cache)
        .0
        .into_iter()
        .map(|pb| pb.block)
        .collect()
}

/// Extract structured scholarly reflow blocks for a single page of `doc`.
pub fn build_structured_blocks_for_page(
    doc: &PdfDocumentData,
    page_index: usize,
) -> Vec<ReflowBlock> {
    if page_index >= doc.page_count() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut refs = ReferenceState::default();
    let words = DocumentWords::default();
    build_blocks_for_page_internal(
        doc,
        page_index,
        None,
        &mut refs,
        &RunningLines::default(),
        DocumentText::default(),
        &words,
        &mut out,
    );
    flush_reference_list(&mut refs, &words, &mut out);
    out.into_iter().map(|pb| pb.block).collect()
}

/// Public alias for [`build_structured_blocks_for_page`].
pub fn build_blocks_for_page(doc: &PdfDocumentData, page_index: usize) -> Vec<ReflowBlock> {
    build_structured_blocks_for_page(doc, page_index)
}

// ------------------------------------------------------------------------------------------------
// Inline clickable citations, figure/table mentions, search highlights, and annotations
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum InlineClickTarget {
    Citation(usize),
    FigureMention { label: String, page_index: usize },
    InternalLink {
        source_page: usize,
        link_index: usize,
        target_page: usize,
        target_y: Option<f32>,
    },
    ExternalLink {
        source_page: usize,
        link_index: usize,
        url: String,
    },
}

/// A native PDF `/Link` (or detected URL/DOI) projected onto its source-page text words and
/// surrounding context so reflowed Reading View paragraphs can surface interactive hover/click
/// spans without false positives on bare numbers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReadingLinkCandidate {
    pub page_index: usize,
    pub link_index: usize,
    pub link_text: String,
    pub prefix_words: Vec<String>,
    pub suffix_words: Vec<String>,
    pub target_url: String,
    pub target_page: Option<usize>,
    pub target_y: Option<f32>,
}

fn normalize_context_token(raw: &str) -> String {
    raw.trim_matches(|c: char| !c.is_alphanumeric())
        .chars()
        .flat_map(char::to_lowercase)
        .collect()
}

fn word_overlaps_link_rect(w: &TextWord, rect: crate::pdf_engine::NormalizedRect) -> bool {
    if !w.x.is_finite() || !w.y.is_finite() || !w.w.is_finite() || !w.h.is_finite() {
        return false;
    }
    let pad_x = 0.004;
    let pad_y = 0.004;
    let rx0 = (rect.x - pad_x).max(0.0);
    let ry0 = (rect.y - pad_y).max(0.0);
    let rx1 = (rect.x + rect.w + pad_x).min(1.0);
    let ry1 = (rect.y + rect.h + pad_y).min(1.0);
    let wx0 = w.x;
    let wy0 = w.y;
    let wx1 = w.x + w.w.max(0.001);
    let wy1 = w.y + w.h.max(0.001);
    let ox = (wx1.min(rx1) - wx0.max(rx0)).max(0.0);
    let oy = (wy1.min(ry1) - wy0.max(ry0)).max(0.0);
    if ox <= 0.0 || oy <= 0.0 {
        return false;
    }
    let cx = (wx0 + wx1) * 0.5;
    let cy = (wy0 + wy1) * 0.5;
    let center_inside = cx >= rx0 && cx <= rx1 && cy >= ry0 && cy <= ry1;
    let w_area_ok = oy >= (wy1 - wy0) * 0.35 && ox >= (wx1 - wx0) * 0.25;
    let r_area_ok = oy >= (ry1 - ry0) * 0.35 && ox >= (rx1 - rx0) * 0.25;
    center_inside || w_area_ok || r_area_ok
}

/// Extract text and surrounding context words for every PDF link on each page so Reading View
/// can match internal cross-references (theorems, equations, sections, footnotes) and external
/// URLs back onto reflowed paragraphs.
pub(crate) fn build_reading_link_candidates(
    doc: &PdfDocumentData,
    links_by_page: &[Vec<PdfLinkHit>],
) -> Vec<Vec<ReadingLinkCandidate>> {
    let mut out = Vec::with_capacity(links_by_page.len());
    for (page_index, page_links) in links_by_page.iter().enumerate() {
        let words = doc.words(page_index);
        // Order words in reading order (line, then x) for reliable prefix/suffix context.
        let mut ordered: Vec<usize> = (0..words.len()).collect();
        ordered.sort_by(|&a, &b| {
            words[a]
                .line
                .cmp(&words[b].line)
                .then_with(|| words[a].x.total_cmp(&words[b].x))
        });
        for line in ordered.chunk_by_mut(|&a, &b| words[a].line == words[b].line) {
            rtl::words_in_logical_order(line, false, |&i| &words[i]);
        }

        let mut page_out = Vec::new();
        for (link_index, hit) in page_links.iter().enumerate() {
            let mut matched_positions: Vec<usize> = Vec::new();
            for (ord_pos, &w_idx) in ordered.iter().enumerate() {
                if word_overlaps_link_rect(&words[w_idx], hit.rect) {
                    matched_positions.push(ord_pos);
                }
            }
            let (link_text, prefix_words, suffix_words) = if !matched_positions.is_empty() {
                let first_pos = matched_positions[0];
                let last_pos = *matched_positions.last().unwrap_or(&first_pos);
                let mut extra_prefix: Option<String> = None;
                let joined = if matched_positions.len() == 1 {
                    let mw = &words[ordered[first_pos]];
                    let raw = mw.text.trim();
                    let link_over_trailing_edge = hit.rect.x >= mw.x + mw.w * 0.35;
                    if link_over_trailing_edge
                        && let Some((stem, cite)) = split_glued_superscript_word(raw, true, true)
                    {
                        let tok = normalize_context_token(stem);
                        if !tok.is_empty() {
                            extra_prefix = Some(tok);
                        }
                        format!("[{cite}]")
                    } else {
                        raw.to_owned()
                    }
                } else {
                    matched_positions
                        .iter()
                        .map(|&p| words[ordered[p]].text.trim())
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let mut prefix: Vec<String> = Vec::new();
                if let Some(ep) = extra_prefix {
                    prefix.push(ep);
                }
                let mut p = first_pos;
                while p > 0 && prefix.len() < 3 {
                    p -= 1;
                    let tok = normalize_context_token(&words[ordered[p]].text);
                    if !tok.is_empty() {
                        prefix.push(tok);
                    }
                }
                prefix.reverse();
                let mut suffix: Vec<String> = Vec::new();
                let mut s = last_pos + 1;
                while s < ordered.len() && suffix.len() < 3 {
                    let tok = normalize_context_token(&words[ordered[s]].text);
                    if !tok.is_empty() {
                        suffix.push(tok);
                    }
                    s += 1;
                }
                (joined, prefix, suffix)
            } else if hit.target_page.is_none() && !hit.target_url.trim().is_empty() {
                (hit.target_url.trim().to_owned(), Vec::new(), Vec::new())
            } else {
                continue;
            };
            let trimmed = link_text.trim();
            if trimmed.is_empty() {
                continue;
            }
            page_out.push(ReadingLinkCandidate {
                page_index,
                link_index,
                link_text: trimmed.to_owned(),
                prefix_words,
                suffix_words,
                target_url: hit.target_url.clone(),
                target_page: hit.target_page,
                target_y: hit.target_y,
            });
        }
        out.push(page_out);
    }
    out
}

/// Pre-folded paragraph buffer collapsing whitespace runs to single ASCII spaces and lowercasing
/// Unicode characters, while mapping each folded byte back to its original UTF-8 byte span.
struct WhitespaceFoldedText {
    folded: String,
    orig_starts: Vec<usize>,
    orig_ends: Vec<usize>,
}

impl WhitespaceFoldedText {
    fn new(haystack: &str) -> Self {
        let mut folded = String::with_capacity(haystack.len());
        let mut orig_starts: Vec<usize> = Vec::with_capacity(haystack.len());
        let mut orig_ends: Vec<usize> = Vec::with_capacity(haystack.len());
        let mut in_ws = false;
        for (byte_idx, ch) in haystack.char_indices() {
            let ch_end = byte_idx + ch.len_utf8();
            if ch.is_whitespace() {
                if !in_ws {
                    folded.push(' ');
                    orig_starts.push(byte_idx);
                    orig_ends.push(ch_end);
                    in_ws = true;
                } else if let Some(last_end) = orig_ends.last_mut() {
                    *last_end = ch_end;
                }
            } else {
                in_ws = false;
                for lc in ch.to_lowercase() {
                    let mut buf = [0u8; 4];
                    let encoded = lc.encode_utf8(&mut buf);
                    folded.push_str(encoded);
                    for _ in 0..encoded.len() {
                        orig_starts.push(byte_idx);
                        orig_ends.push(ch_end);
                    }
                }
            }
        }
        Self {
            folded,
            orig_starts,
            orig_ends,
        }
    }

    fn find_ranges(&self, haystack: &str, needle: &str) -> Vec<Range<usize>> {
        let norm_needle: String = needle
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .flat_map(char::to_lowercase)
            .collect();
        if norm_needle.is_empty() || self.folded.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut offset = 0usize;
        let n_len = norm_needle.len();
        while offset + n_len <= self.folded.len() {
            let Some(rel) = self.folded[offset..].find(&norm_needle) else {
                break;
            };
            let f_start = offset + rel;
            let f_end = f_start + n_len;
            if let (Some(&s), Some(&e)) =
                (self.orig_starts.get(f_start), self.orig_ends.get(f_end - 1))
                && s < e
                && e <= haystack.len()
                && haystack.is_char_boundary(s)
                && haystack.is_char_boundary(e)
            {
                out.push(s..e);
            }
            offset = f_end.max(offset + 1);
            while offset < self.folded.len() && !self.folded.is_char_boundary(offset) {
                offset += 1;
            }
        }
        out
    }
}

fn is_crossref_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "section"
            | "sections"
            | "sec."
            | "sec"
            | "subsection"
            | "theorem"
            | "theorems"
            | "thm."
            | "thm"
            | "lemma"
            | "lemmas"
            | "lem."
            | "lem"
            | "proposition"
            | "propositions"
            | "prop."
            | "prop"
            | "corollary"
            | "corollaries"
            | "cor."
            | "cor"
            | "definition"
            | "definitions"
            | "def."
            | "def"
            | "equation"
            | "equations"
            | "eq."
            | "eqs."
            | "eq"
            | "appendix"
            | "app."
            | "remark"
            | "remarks"
            | "rem."
            | "example"
            | "examples"
            | "ex."
            | "algorithm"
            | "alg."
            | "part"
            | "chapter"
            | "ch."
            | "footnote"
            | "listing"
            | "claim"
            | "axiom"
            | "assumption"
            | "problem"
            | "property"
            | "§"
    )
}

fn is_bare_crossref_label(text: &str) -> bool {
    let trimmed = text.trim();
    let char_count = trimmed.chars().count();
    if char_count == 0 || char_count > 10 {
        return false;
    }
    let inner = trimmed
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
        .unwrap_or(trimmed);
    !inner.is_empty()
        && inner.chars().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
        && inner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | 'a'..='z'))
}

fn expand_preceding_crossref_keyword(
    text: &str,
    range: Range<usize>,
    blocked: &[Range<usize>],
) -> Range<usize> {
    let before = &text[..range.start];
    let trimmed_end = before.trim_end_matches([' ', '\u{00a0}']);
    if trimmed_end.len() == before.len() || trimmed_end.is_empty() {
        return range;
    }
    // Only cross a single whitespace separator (never newlines/tabs).
    let sep = &before[trimmed_end.len()..];
    if sep.chars().count() > 2 {
        return range;
    }
    let word_start = trimmed_end
        .rfind(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | ',' | ';'))
        .map_or(0, |i| i + trimmed_end[i..].chars().next().map_or(1, char::len_utf8));
    let word = &trimmed_end[word_start..];
    if !is_crossref_keyword(word) {
        return range;
    }
    let expanded = word_start..range.end;
    if blocked
        .iter()
        .any(|b| b.start < expanded.end && expanded.start < b.end)
    {
        return range;
    }
    expanded
}

fn token_boundary_ok(text: &str, range: &Range<usize>) -> bool {
    let slice = &text[range.clone()];
    let starts_alnum = slice.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = slice.chars().next_back().is_some_and(char::is_alphanumeric);
    if starts_alnum
        && let Some(prev) = text[..range.start].chars().next_back()
        && prev.is_alphanumeric()
    {
        return false;
    }
    if ends_alnum
        && let Some(next) = text[range.end..].chars().next()
        && next.is_alphanumeric()
    {
        return false;
    }
    true
}

fn context_match_score(
    text: &str,
    range: &Range<usize>,
    prefix_words: &[String],
    suffix_words: &[String],
) -> usize {
    let mut score = 0usize;
    if !prefix_words.is_empty() {
        let before_tokens: Vec<String> = text[..range.start]
            .split_whitespace()
            .rev()
            .filter_map(|w| {
                let t = normalize_context_token(w);
                (!t.is_empty()).then_some(t)
            })
            .take(prefix_words.len())
            .collect();
        for (got, want) in before_tokens.iter().zip(prefix_words.iter().rev()) {
            if got == want {
                score += 1;
            }
        }
    }
    if !suffix_words.is_empty() {
        let after_tokens: Vec<String> = text[range.end..]
            .split_whitespace()
            .filter_map(|w| {
                let t = normalize_context_token(w);
                (!t.is_empty()).then_some(t)
            })
            .take(suffix_words.len())
            .collect();
        for (got, want) in after_tokens.iter().zip(suffix_words.iter()) {
            if got == want {
                score += 1;
            }
        }
    }
    score
}

fn find_inline_pdf_link_spans(
    text: &str,
    page_index: usize,
    candidates_by_page: &[Vec<ReadingLinkCandidate>],
    claimed: &[Range<usize>],
) -> Vec<(Range<usize>, InlineClickTarget)> {
    if text.is_empty() || candidates_by_page.is_empty() {
        return Vec::new();
    }
    let pages_to_check = [
        Some(page_index),
        (page_index + 1 < candidates_by_page.len()).then_some(page_index + 1),
    ];
    let has_any_candidate = pages_to_check.iter().any(|opt_page| {
        opt_page
            .and_then(|p| candidates_by_page.get(p))
            .is_some_and(|cands| !cands.is_empty())
    });
    if !has_any_candidate {
        return Vec::new();
    }

    // Build the whitespace-folded paragraph buffer once for all link candidates on this block.
    let ws_folded = WhitespaceFoldedText::new(text);
    let mut out: Vec<(Range<usize>, InlineClickTarget)> = Vec::new();
    let mut used: Vec<Range<usize>> = claimed.to_vec();

    // Check current page and next page (in case this paragraph was stitched across a page break).
    for opt_page in pages_to_check {
        let Some(src_page) = opt_page else {
            continue;
        };
        let is_next_page = src_page != page_index;
        let Some(candidates) = candidates_by_page.get(src_page) else {
            continue;
        };
        for cand in candidates {
            let mut needles: Vec<&str> = vec![cand.link_text.as_str()];
            let stripped_url = cand
                .target_url
                .strip_prefix("https://")
                .or_else(|| cand.target_url.strip_prefix("http://"))
                .or_else(|| cand.target_url.strip_prefix("mailto:"));
            if cand.target_page.is_none()
                && let Some(s) = stripped_url
                && !s.is_empty()
                && s != cand.link_text
            {
                needles.push(s);
            }

            let short_token = cand.link_text.chars().count() <= 4;
            let has_context = !cand.prefix_words.is_empty() || !cand.suffix_words.is_empty();
            let mut best: Option<(usize, Range<usize>)> = None;

            for needle in needles {
                for r in ws_folded.find_ranges(text, needle) {
                    if !token_boundary_ok(text, &r) {
                        continue;
                    }
                    if used.iter().any(|u| u.start < r.end && r.start < u.end) {
                        continue;
                    }
                    let score =
                        context_match_score(text, &r, &cand.prefix_words, &cand.suffix_words);
                    if short_token && has_context && score == 0 {
                        continue;
                    }
                    if is_next_page && score == 0 && needle.chars().count() < 10 {
                        continue;
                    }
                    if best
                        .as_ref()
                        .is_none_or(|(best_score, best_r)| {
                            score > *best_score
                                || (score == *best_score && r.start < best_r.start)
                        })
                    {
                        best = Some((score, r));
                    }
                }
            }

            let Some((_, mut matched_range)) = best else {
                continue;
            };
            if cand.target_page.is_some() && is_bare_crossref_label(&text[matched_range.clone()]) {
                matched_range = expand_preceding_crossref_keyword(text, matched_range, &used);
            }
            used.push(matched_range.clone());
            let target = if let Some(target_page) = cand.target_page {
                InlineClickTarget::InternalLink {
                    source_page: cand.page_index,
                    link_index: cand.link_index,
                    target_page,
                    target_y: cand.target_y,
                }
            } else {
                InlineClickTarget::ExternalLink {
                    source_page: cand.page_index,
                    link_index: cand.link_index,
                    url: cand.target_url.clone(),
                }
            };
            out.push((matched_range, target));
        }
    }
    out
}

#[derive(Debug, Clone)]
struct InlineSpanLayout {
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    click_targets: Rc<Vec<(Range<usize>, InlineClickTarget)>>,
    rtl: bool,
}

pub(crate) fn canonical_figure_key(label: &str) -> Option<String> {
    let trimmed = label.trim().to_ascii_lowercase();
    let (kind, rest) = if let Some(r) = trimmed.strip_prefix("figures ") {
        ("figure", r)
    } else if let Some(r) = trimmed.strip_prefix("figure ") {
        ("figure", r)
    } else if let Some(r) = trimmed.strip_prefix("figs. ") {
        ("figure", r)
    } else if let Some(r) = trimmed.strip_prefix("fig. ") {
        ("figure", r)
    } else if let Some(r) = trimmed.strip_prefix("fig ") {
        ("figure", r)
    } else if let Some(r) = trimmed.strip_prefix("tables ") {
        ("table", r)
    } else if let Some(r) = trimmed.strip_prefix("table ") {
        ("table", r)
    } else if let Some(r) = trimmed.strip_prefix("tbl. ") {
        ("table", r)
    } else if let Some(r) = trimmed.strip_prefix("tbl ") {
        ("table", r)
    } else {
        return None;
    };
    let num = rest
        .trim_start()
        .trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    if num.is_empty() {
        return None;
    }
    Some(format!("{kind} {num}"))
}

fn figure_asset_key(asset: &ReadingFigureAsset) -> String {
    if let Some(k) = canonical_figure_key(&asset.label) {
        return k;
    }
    let kind = if asset.kind.eq_ignore_ascii_case("table") {
        "table"
    } else {
        "figure"
    };
    format!("{kind} {}", asset.number)
}

/// Pre-folded Unicode-safe case-insensitive paragraph buffer reused across all annotations and
/// search queries for a single block.
struct CaseFoldedText {
    folded: String,
    orig_starts: Vec<usize>,
    orig_ends: Vec<usize>,
}

impl CaseFoldedText {
    fn new(text: &str) -> Self {
        let mut folded = String::with_capacity(text.len());
        let mut orig_starts: Vec<usize> = Vec::with_capacity(text.len());
        let mut orig_ends: Vec<usize> = Vec::with_capacity(text.len());

        for (orig_start, ch) in text.char_indices() {
            let orig_end = orig_start + ch.len_utf8();
            for lower_ch in ch.to_lowercase() {
                let mut buf = [0u8; 4];
                let encoded = lower_ch.encode_utf8(&mut buf);
                folded.push_str(encoded);
                for _ in 0..encoded.len() {
                    orig_starts.push(orig_start);
                    orig_ends.push(orig_end);
                }
            }
        }
        Self {
            folded,
            orig_starts,
            orig_ends,
        }
    }

    fn find_ranges(&self, orig_text: &str, raw_query: &str) -> Vec<Range<usize>> {
        let query_lower: String = raw_query.trim().chars().flat_map(char::to_lowercase).collect();
        if query_lower.is_empty() || self.folded.is_empty() {
            return Vec::new();
        }
        let mut ranges = Vec::new();
        let mut search_from = 0usize;
        while search_from < self.folded.len() {
            let Some(rel) = self.folded[search_from..].find(&query_lower) else {
                break;
            };
            let f_start = search_from + rel;
            let f_end = f_start + query_lower.len();
            if f_end > 0 && f_end <= self.orig_ends.len() {
                let o_start = self.orig_starts[f_start];
                let o_end = self.orig_ends[f_end - 1];
                if o_start < o_end
                    && o_end <= orig_text.len()
                    && orig_text.is_char_boundary(o_start)
                    && orig_text.is_char_boundary(o_end)
                    && ranges
                        .last()
                        .is_none_or(|prev: &Range<usize>| prev.end <= o_start)
                {
                    ranges.push(o_start..o_end);
                }
            }
            search_from = f_end.max(search_from + 1);
            while search_from < self.folded.len() && !self.folded.is_char_boundary(search_from) {
                search_from += 1;
            }
        }
        ranges
    }
}

fn find_inline_numeric_citation_spans(text: &str) -> Vec<(Range<usize>, usize)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = text[i + 1..].find(']') {
                let inner = &text[i + 1..i + 1 + rel_end];
                if !inner.is_empty() && inner.len() <= 48 {
                    if let Some(nums) = parse_citation_bracket_contents(inner) {
                        if let Some(&first_idx) = nums.first() {
                            let end = i + 2 + rel_end;
                            out.push((i..end, first_idx));
                            i = end;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out
}

fn extract_year_in_span(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    for i in 0..b.len().saturating_sub(3) {
        if ((b[i] == b'1' && b[i + 1] == b'9') || (b[i] == b'2' && b[i + 1] == b'0'))
            && b[i + 2].is_ascii_digit()
            && b[i + 3].is_ascii_digit()
        {
            let prev_ok = i == 0 || !b[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 4 == b.len()
                || !b[i + 4].is_ascii_digit()
                    && (!b[i + 4].is_ascii_alphabetic()
                        || b.get(i + 5).is_none_or(|c| !c.is_ascii_alphanumeric()));
            if prev_ok && next_ok {
                return Some(&s[i..i + 4]);
            }
        }
    }
    None
}

fn resolve_author_year_ref_index(inner: &str, ref_lookup: &[(usize, String)]) -> usize {
    let year = extract_year_in_span(inner).unwrap_or("");
    let first_word = inner
        .split(|c: char| !c.is_alphabetic())
        .find(|w| w.len() >= 3 && !matches!(w.to_ascii_lowercase().as_str(), "see" | "e.g" | "cf"))
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !year.is_empty() && !first_word.is_empty() {
        if let Some((idx, _)) = ref_lookup
            .iter()
            .find(|(_, raw)| raw.contains(year) && raw.contains(&first_word))
        {
            return *idx;
        }
    }
    if !first_word.is_empty() {
        if let Some((idx, _)) = ref_lookup.iter().find(|(_, raw)| raw.contains(&first_word)) {
            return *idx;
        }
    }
    1
}

fn find_inline_author_year_citation_spans(
    text: &str,
    ref_lookup: &[(usize, String)],
) -> Vec<(Range<usize>, usize)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            if let Some(rel_end) = text[i + 1..].find(')') {
                let inner = &text[i + 1..i + 1 + rel_end];
                if inner.len() >= 6 && inner.len() <= 96 && !inner.contains('(') {
                    if let Some(year) = extract_year_in_span(inner) {
                        // Require an author-like capitalized word before the year (e.g. `(Author et al., 2020)`).
                        if let Some(year_pos) = inner.find(year) {
                            let prefix = inner[..year_pos].trim();
                            let has_capitalized_author = prefix
                                .split_whitespace()
                                .any(|w| w.chars().next().is_some_and(char::is_uppercase));
                            let has_comma_or_et_al = prefix.contains(',')
                                || prefix.contains('&')
                                || prefix.to_ascii_lowercase().contains("et al")
                                || prefix.split_whitespace().count() <= 4;
                            let looks_like_figure = canonical_figure_key(inner).is_some();
                            if has_capitalized_author && has_comma_or_et_al && !looks_like_figure {
                                let end = i + 2 + rel_end;
                                let ref_idx = resolve_author_year_ref_index(inner, ref_lookup);
                                out.push((i..end, ref_idx));
                                i = end;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out
}

fn find_inline_figure_mention_spans(
    text: &str,
    fallback_page: usize,
    figure_page_lookup: &HashMap<String, usize>,
) -> Vec<(Range<usize>, String, usize)> {
    const PREFIXES: &[(&str, &str)] = &[
        ("figures ", "Figure"),
        ("figure ", "Figure"),
        ("figs. ", "Figure"),
        ("fig. ", "Figure"),
        ("fig ", "Figure"),
        ("tables ", "Table"),
        ("table ", "Table"),
        ("tbl. ", "Table"),
        ("tbl ", "Table"),
    ];

    let mut out = Vec::new();
    let mut pos = 0usize;
    let bytes = text.as_bytes();

    while pos < text.len() {
        let prev_is_word = pos > 0
            && text[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric());
        if !prev_is_word {
            let slice = &text[pos..];
            let mut matched = None;
            for &(pat, canonical_kind) in PREFIXES {
                if slice.len() > pat.len()
                    && slice.is_char_boundary(pat.len())
                    && slice[..pat.len()].eq_ignore_ascii_case(pat)
                {
                    let after_prefix = &slice[pat.len()..];
                    let ws_len = after_prefix.len() - after_prefix.trim_start().len();
                    let num_slice = &after_prefix[ws_len..];
                    let nb = num_slice.as_bytes();
                    let mut n_end = 0usize;
                    if nb.len() >= 2
                        && matches!(nb[0], b'S' | b's' | b'A' | b'a')
                        && nb[1].is_ascii_digit()
                    {
                        n_end = 1;
                    }
                    let d_start = n_end;
                    while n_end < nb.len() && nb[n_end].is_ascii_digit() {
                        n_end += 1;
                    }
                    if n_end > d_start {
                        // Optional sub-figure `.1` or single letter `1a`
                        if n_end + 1 < nb.len()
                            && nb[n_end] == b'.'
                            && nb[n_end + 1].is_ascii_digit()
                        {
                            n_end += 1;
                            while n_end < nb.len() && nb[n_end].is_ascii_digit() {
                                n_end += 1;
                            }
                        } else if n_end < nb.len()
                            && nb[n_end].is_ascii_alphabetic()
                            && nb
                                .get(n_end + 1)
                                .is_none_or(|b| !b.is_ascii_alphanumeric())
                        {
                            n_end += 1;
                        }
                        let number_str = &num_slice[..n_end];
                        let span_end = pos + pat.len() + ws_len + n_end;
                        if span_end <= text.len() && text.is_char_boundary(span_end) {
                            let label = format!("{canonical_kind} {number_str}");
                            let key = label.to_ascii_lowercase();
                            let target_page = figure_page_lookup
                                .get(&key)
                                .copied()
                                .or_else(|| {
                                    // Match base number (e.g. `Figure 1a` -> `figure 1`)
                                    let base_digits: String = number_str
                                        .chars()
                                        .take_while(|c| c.is_ascii_digit())
                                        .collect();
                                    if !base_digits.is_empty() {
                                        figure_page_lookup
                                            .get(&format!(
                                                "{} {base_digits}",
                                                canonical_kind.to_ascii_lowercase()
                                            ))
                                            .copied()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(fallback_page);
                            matched = Some((pos..span_end, label, target_page));
                            break;
                        }
                    }
                }
            }
            if let Some((range, label, target_page)) = matched {
                pos = range.end;
                out.push((range, label, target_page));
                continue;
            }
        }
        // Advance by one UTF-8 char
        let ch_len = text[pos..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        let _ = bytes;
        pos += ch_len;
    }
    out
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_inline_text_spans(
    text: &str,
    page_index: usize,
    find_query: &str,
    annotations: &[ReaderAnnotation],
    figure_page_lookup: &HashMap<String, usize>,
    ref_lookup: &[(usize, String)],
    link_candidates: &[Vec<ReadingLinkCandidate>],
    cite_color: Hsla,
    fig_color: Hsla,
    fallback_ann_color: Hsla,
    appearance: PageAppearance,
) -> InlineSpanLayout {
    build_inline_text_spans_iter(
        text,
        page_index,
        find_query,
        &[],
        annotations
            .iter()
            .filter(|ann| ann.page_index == page_index || ann.page_index == page_index + 1),
        figure_page_lookup,
        ref_lookup,
        link_candidates,
        cite_color,
        fig_color,
        fallback_ann_color,
        appearance,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_inline_text_spans_iter<'a>(
    text: &str,
    page_index: usize,
    find_query: &str,
    precomputed_ann_spans: &[(Range<usize>, Hsla, bool)],
    page_annotations: impl Iterator<Item = &'a ReaderAnnotation>,
    figure_page_lookup: &HashMap<String, usize>,
    ref_lookup: &[(usize, String)],
    link_candidates: &[Vec<ReadingLinkCandidate>],
    cite_color: Hsla,
    fig_color: Hsla,
    fallback_ann_color: Hsla,
    appearance: PageAppearance,
) -> InlineSpanLayout {
    let rtl = is_rtl(text);
    if text.is_empty() {
        return InlineSpanLayout {
            highlights: Vec::new(),
            click_targets: Rc::new(Vec::new()),
            rtl,
        };
    }

    // 1. Collect clickable spans (citations + figure/table mentions + native PDF internal/external
    //    links) and deduplicate overlaps. Citations and figure mentions take priority over raw
    //    PDF link spans, matching PDF view.
    let mut raw_clicks: Vec<(Range<usize>, InlineClickTarget)> = Vec::new();
    for (r, idx) in find_inline_numeric_citation_spans(text) {
        raw_clicks.push((r, InlineClickTarget::Citation(idx)));
    }
    for (r, idx) in find_inline_author_year_citation_spans(text, ref_lookup) {
        raw_clicks.push((r, InlineClickTarget::Citation(idx)));
    }
    for (r, label, target_page) in
        find_inline_figure_mention_spans(text, page_index, figure_page_lookup)
    {
        raw_clicks.push((
            r,
            InlineClickTarget::FigureMention {
                label,
                page_index: target_page,
            },
        ));
    }
    let claimed_ranges: Vec<Range<usize>> = raw_clicks.iter().map(|(r, _)| r.clone()).collect();
    for (r, target) in find_inline_pdf_link_spans(text, page_index, link_candidates, &claimed_ranges)
    {
        raw_clicks.push((r, target));
    }
    raw_clicks.sort_by(|(a, _), (b, _)| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));

    let mut click_targets: Vec<(Range<usize>, InlineClickTarget)> = Vec::new();
    for (r, target) in raw_clicks {
        if r.start < r.end
            && r.end <= text.len()
            && text.is_char_boundary(r.start)
            && text.is_char_boundary(r.end)
            && click_targets
                .last()
                .is_none_or(|(prev, _)| prev.end <= r.start)
        {
            click_targets.push((r, target));
        }
    }

    // 2. Collect matching user annotations: start with exact geometric provenance spans (if any),
    //    then text-match fallback annotations on `page_index` or `page_index + 1` (for cross-page
    //    stitched paragraphs) reusing a single lazily constructed case-folded paragraph buffer.
    let mut case_folded: Option<CaseFoldedText> = None;
    let mut ann_spans: Vec<(Range<usize>, Hsla, bool)> = precomputed_ann_spans
        .iter()
        .filter(|(r, _, _)| {
            r.start < r.end
                && r.end <= text.len()
                && text.is_char_boundary(r.start)
                && text.is_char_boundary(r.end)
        })
        .cloned()
        .collect();
    for ann in page_annotations {
        if ann.page_index != page_index && ann.page_index != page_index + 1 {
            continue;
        }
        let Some(selected) = ann.text.as_deref().map(str::trim) else {
            continue;
        };
        if selected.len() < 3 {
            continue;
        }
        let folded = case_folded.get_or_insert_with(|| CaseFoldedText::new(text));
        let color = parse_hex_color(&ann.color).unwrap_or(fallback_ann_color);
        let is_underline = ann.annotation_type.eq_ignore_ascii_case("underline");
        for r in folded.find_ranges(text, selected) {
            ann_spans.push((r, color, is_underline));
        }
    }

    // 3. Collect active search match ranges using the same case-folded buffer.
    let search_spans = if find_query.trim().is_empty() {
        Vec::new()
    } else {
        let folded = case_folded.get_or_insert_with(|| CaseFoldedText::new(text));
        folded.find_ranges(text, find_query)
    };

    if click_targets.is_empty() && ann_spans.is_empty() && search_spans.is_empty() {
        return InlineSpanLayout {
            highlights: Vec::new(),
            click_targets: Rc::new(click_targets),
            rtl,
        };
    }

    // 4. Sweep-line split across all boundary points so `HighlightStyle` runs are guaranteed
    //    strictly sorted, non-overlapping, and on valid UTF-8 char boundaries.
    let mut boundaries = BTreeSet::new();
    boundaries.insert(0usize);
    boundaries.insert(text.len());
    for (r, _) in &click_targets {
        boundaries.insert(r.start);
        boundaries.insert(r.end);
    }
    for (r, _, _) in &ann_spans {
        boundaries.insert(r.start);
        boundaries.insert(r.end);
    }
    for r in &search_spans {
        boundaries.insert(r.start);
        boundaries.insert(r.end);
    }

    let pts: Vec<usize> = boundaries
        .into_iter()
        .filter(|&p| p <= text.len() && text.is_char_boundary(p))
        .collect();

    let cite_bg_alpha = if appearance.is_dark() { 0.22 } else { 0.13 };
    let fig_bg_alpha = if appearance.is_dark() { 0.20 } else { 0.12 };
    let search_bg = with_alpha(rgb(0xFACC15).into(), 0.45);

    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for win in pts.windows(2) {
        let (a, b) = (win[0], win[1]);
        if a >= b {
            continue;
        }
        let mut style = HighlightStyle::default();
        let mut touched = false;

        // Layer 1: user annotations
        for (r, color, is_underline) in &ann_spans {
            if r.start <= a && b <= r.end {
                if *is_underline {
                    style.underline = Some(UnderlineStyle {
                        thickness: px(1.5),
                        color: Some(with_alpha(*color, 0.90)),
                        wavy: false,
                    });
                    if style.background_color.is_none() {
                        style.background_color = Some(with_alpha(*color, 0.08));
                    }
                } else {
                    style.background_color = Some(with_alpha(
                        *color,
                        if appearance.is_dark() { 0.30 } else { 0.28 },
                    ));
                }
                touched = true;
            }
        }

        // Layer 2: inline clickable citation or figure/table mention
        for (r, target) in &click_targets {
            if r.start <= a && b <= r.end {
                match target {
                    InlineClickTarget::Citation(_) => {
                        style.color = Some(cite_color);
                        style.font_weight = Some(FontWeight::MEDIUM);
                        style.underline = Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(with_alpha(cite_color, 0.55)),
                            wavy: false,
                        });
                        if style.background_color.is_none() {
                            style.background_color = Some(with_alpha(cite_color, cite_bg_alpha));
                        }
                    }
                    InlineClickTarget::FigureMention { .. } => {
                        style.color = Some(fig_color);
                        style.font_weight = Some(FontWeight::MEDIUM);
                        style.underline = Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(with_alpha(fig_color, 0.50)),
                            wavy: false,
                        });
                        if style.background_color.is_none() {
                            style.background_color = Some(with_alpha(fig_color, fig_bg_alpha));
                        }
                    }
                    InlineClickTarget::InternalLink { .. }
                    | InlineClickTarget::ExternalLink { .. } => {
                        style.color = Some(cite_color);
                        style.underline = Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(with_alpha(cite_color, 0.50)),
                            wavy: false,
                        });
                        if style.background_color.is_none() {
                            style.background_color =
                                Some(with_alpha(cite_color, cite_bg_alpha * 0.65));
                        }
                    }
                }
                touched = true;
                break;
            }
        }

        // Layer 3: active PDF search query highlight (highest background priority)
        if search_spans.iter().any(|r| r.start <= a && b <= r.end) {
            style.background_color = Some(search_bg);
            touched = true;
        }

        if touched {
            if let Some((prev_r, prev_s)) = highlights.last_mut() {
                if prev_r.end == a && *prev_s == style {
                    prev_r.end = b;
                    continue;
                }
            }
            highlights.push((a..b, style));
        }
    }

    InlineSpanLayout {
        highlights,
        click_targets: Rc::new(click_targets),
        rtl,
    }
}

fn format_bidi_display(text: &str) -> (String, bool) {
    let rtl = is_rtl(text);
    let display = if rtl {
        bidi_isolate(text, Dir::Rtl)
    } else {
        text.to_owned()
    };
    (display, rtl)
}

fn resolve_inline_hover_action(
    target: &InlineClickTarget,
    raw_span: &str,
    x: f32,
    y: f32,
) -> Option<ReadingViewAction> {
    match target {
        InlineClickTarget::Citation(first) => {
            let raw = raw_span.to_owned();
            let mut refs = extract_inline_citations(&raw);
            if refs.is_empty() {
                refs.push(*first);
            }
            Some(ReadingViewAction::HoverCitation {
                ref_indices: refs,
                raw_text: raw,
                x,
                y,
            })
        }
        InlineClickTarget::FigureMention { label, page_index } => {
            Some(ReadingViewAction::HoverFigure {
                label: label.clone(),
                page_index: *page_index,
                x,
                y,
            })
        }
        // Internal and external PDF links open pinned preview cards on right-click, never on hover.
        InlineClickTarget::InternalLink { .. } | InlineClickTarget::ExternalLink { .. } => None,
    }
}

fn resolve_inline_right_click_action(
    target: &InlineClickTarget,
    x: f32,
    y: f32,
) -> Option<ReadingViewAction> {
    match target {
        InlineClickTarget::InternalLink {
            source_page,
            link_index,
            target_page,
            target_y,
        } => Some(ReadingViewAction::PreviewInternalLink {
            source_page: *source_page,
            link_index: *link_index,
            target_page: *target_page,
            target_y: *target_y,
            x,
            y,
        }),
        InlineClickTarget::ExternalLink {
            source_page,
            link_index,
            url,
        } => Some(ReadingViewAction::PreviewExternalLink {
            source_page: *source_page,
            link_index: *link_index,
            url: url.clone(),
            x,
            y,
        }),
        InlineClickTarget::Citation(_) | InlineClickTarget::FigureMention { .. } => None,
    }
}

/// Selection and Read Aloud highlight state shared by every selectable text block of one frame.
struct SelectionPaint<'a> {
    /// Where each painted block records its text and layout.
    blocks: &'a ReadingBlockRegistry,
    selection: Option<&'a ReadingSelection>,
    selection_bg: Hsla,
    read_aloud: Option<(usize, Range<usize>)>,
    read_aloud_bg: Hsla,
    read_aloud_word: Option<(usize, Range<usize>)>,
    read_aloud_word_bg: Hsla,
    active_find: Option<(usize, Range<usize>)>,
    active_find_bg: Hsla,
}

/// Byte offset of the character boundary nearest to a pointer `position` inside a painted block.
///
/// Call this only from a mouse handler. `TextLayout::index_for_position` panics until the text has
/// been laid out and painted, and handlers only run on elements of a frame that was painted.
fn offset_in_block(layout: &TextLayout, text: &str, position: Point<Pixels>) -> usize {
    let nearest = layout
        .index_for_position(position)
        .unwrap_or_else(|outside| outside);
    snap_to_char_boundary(text, nearest)
}

/// One selectable block of prose. `span_slot` doubles as the block's stable id in reading order.
///
/// `text` stays verbatim inside the `StyledText` (right-aligned when RTL) so the byte offsets of
/// clickable ranges and of the selection stay exact. Pressing and dragging over it starts and
/// extends a selection without swallowing the press, so a plain click on a citation or figure
/// mention still follows it.
#[allow(
    clippy::too_many_arguments,
    reason = "one value per input of a single painted text block"
)]
fn render_rich_inline_text_from_layout(
    element_id: String,
    span_slot: usize,
    page_index: usize,
    text: &SharedString,
    layout: &InlineSpanLayout,
    active_hover_slot: &Rc<Cell<Option<usize>>>,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
    select: &SelectionPaint<'_>,
) -> Div {
    let rtl = layout.rtl;
    let block_idx = span_slot;
    let text_str: &str = text.as_ref();
    let shared = text.clone();
    let mut highlights = layout.highlights.clone();
    if let Some((ra_slot, ra_range)) = &select.read_aloud
        && *ra_slot == span_slot
        && ra_range.start < ra_range.end
    {
        highlights =
            merge_selection_highlight(highlights, ra_range.clone(), select.read_aloud_bg, text_str);
    }
    if let Some((raw_slot, raw_range)) = &select.read_aloud_word
        && *raw_slot == span_slot
        && raw_range.start < raw_range.end
    {
        highlights = merge_selection_highlight(
            highlights,
            raw_range.clone(),
            select.read_aloud_word_bg,
            text_str,
        );
    }
    if let Some((af_slot, af_range)) = &select.active_find
        && *af_slot == span_slot
        && af_range.start < af_range.end
    {
        highlights = merge_selection_highlight(
            highlights,
            af_range.clone(),
            select.active_find_bg,
            text_str,
        );
    }
    if let Some(range) = select
        .selection
        .and_then(|s| s.range_for_block(block_idx, text_str.len()))
    {
        highlights = merge_selection_highlight(highlights, range, select.selection_bg, text_str);
    }
    let styled = if highlights.is_empty() {
        StyledText::new(shared.clone())
    } else {
        StyledText::new(shared.clone()).with_highlights(highlights)
    };
    let text_layout = styled.layout().clone();
    register_block(select.blocks, block_idx, page_index, text_str, &text_layout);

    let down_layout = text_layout.clone();
    let down_text = shared.clone();
    let down_cb = Rc::clone(dispatch);
    let drag_text = shared.clone();
    let drag_cb = Rc::clone(dispatch);
    let host = div()
        .when(rtl, |d| d.text_right())
        .cursor_text()
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            down_cb(
                ReadingViewAction::SelectionStart {
                    block_idx,
                    page_index,
                    offset: offset_in_block(&down_layout, &down_text, ev.position),
                    click_count: ev.click_count,
                    x: f32::from(ev.position.x),
                    y: f32::from(ev.position.y),
                },
                window,
                cx,
            );
        })
        .on_mouse_move(move |ev, window, cx| {
            if !ev.dragging() {
                return;
            }
            drag_cb(
                ReadingViewAction::SelectionUpdate {
                    block_idx,
                    offset: offset_in_block(&text_layout, &drag_text, ev.position),
                    x: f32::from(ev.position.x),
                    y: f32::from(ev.position.y),
                },
                window,
                cx,
            );
        });

    if !layout.click_targets.is_empty() {
        let hover_text = shared;
        let ranges: Vec<Range<usize>> =
            layout.click_targets.iter().map(|(r, _)| r.clone()).collect();
        let hover_targets = Rc::clone(&layout.click_targets);
        let click_targets = Rc::clone(&layout.click_targets);
        let right_click_targets = Rc::clone(&layout.click_targets);
        let hover_cb = Rc::clone(dispatch);
        let hover_guard = Rc::clone(active_hover_slot);
        let right_cb = Rc::clone(dispatch);
        let cb = Rc::clone(dispatch);
        host.child(
            InteractiveText::new(SharedString::from(element_id), styled)
                .on_hover(move |ix, ev, window, cx| {
                    let hit = ix.and_then(|i| hover_targets.iter().find(|(r, _)| r.contains(&i)));
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    // Dragging a selection across a citation or figure mention never opens its card.
                    let action = hit.filter(|_| !ev.dragging()).and_then(|(range, target)| {
                        let raw = hover_text.get(range.clone()).unwrap_or_default();
                        resolve_inline_hover_action(target, raw, x, y)
                    });
                    if let Some(action) = action {
                        hover_guard.set(Some(span_slot));
                        hover_cb(action, window, cx);
                    } else if hover_guard.get() == Some(span_slot) {
                        hover_guard.set(None);
                        hover_cb(ReadingViewAction::HoverEnd, window, cx);
                    }
                })
                .on_click(
                    ranges,
                    move |range_idx, window, cx| {
                        if let Some((_, target)) = click_targets.get(range_idx) {
                            match target {
                                InlineClickTarget::Citation(ref_idx) => {
                                    cb(ReadingViewAction::ClickCitation(*ref_idx), window, cx);
                                }
                                InlineClickTarget::FigureMention { label, page_index } => {
                                    cb(
                                        ReadingViewAction::ClickFigureMention {
                                            label: label.clone(),
                                            page_index: *page_index,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                                InlineClickTarget::InternalLink {
                                    source_page,
                                    link_index,
                                    target_page,
                                    target_y,
                                } => {
                                    cb(
                                        ReadingViewAction::ClickInternalLink {
                                            source_page: *source_page,
                                            link_index: *link_index,
                                            target_page: *target_page,
                                            target_y: *target_y,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                                InlineClickTarget::ExternalLink {
                                    source_page,
                                    link_index,
                                    url,
                                } => {
                                    cb(
                                        ReadingViewAction::ClickExternalLink {
                                            source_page: *source_page,
                                            link_index: *link_index,
                                            url: url.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }
                    },
                )
                .on_right_click(move |range_idx, ev, window, cx| {
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    if let Some(action) = right_click_targets
                        .get(range_idx)
                        .and_then(|(_, target)| resolve_inline_right_click_action(target, x, y))
                    {
                        right_cb(action, window, cx);
                    }
                }),
        )
    } else {
        host.child(styled)
    }
}

// ------------------------------------------------------------------------------------------------
// Figure asset matching & inline placement helpers
// ------------------------------------------------------------------------------------------------

fn match_figure_asset_index(
    label: Option<&str>,
    expected_kind: Option<&str>,
    page_index: usize,
    figures: &[ReadingFigureAsset],
    used: &HashSet<usize>,
) -> Option<usize> {
    if let Some(lbl) = label {
        if let Some(target_key) = canonical_figure_key(lbl) {
            if let Some((idx, _)) = figures
                .iter()
                .enumerate()
                .find(|(idx, f)| !used.contains(idx) && figure_asset_key(f) == target_key)
            {
                return Some(idx);
            }
        }
    }
    if let Some(kind) = expected_kind {
        if let Some((idx, _)) = figures.iter().enumerate().find(|(idx, f)| {
            !used.contains(idx)
                && f.page_index == page_index
                && f.kind.eq_ignore_ascii_case(kind)
        }) {
            return Some(idx);
        }
    }
    None
}

#[cfg(test)]
enum RenderItem<'a> {
    Block(ReflowBlock),
    InjectedAsset(&'a ReadingFigureAsset),
}

enum ProvenancedRenderItem<'a> {
    Block(ProvenancedBlock),
    InjectedAsset(&'a ReadingFigureAsset),
}

#[cfg(test)]
fn interleave_unmatched_figures<'a>(
    blocks: Vec<ReflowBlock>,
    figures: &'a [ReadingFigureAsset],
) -> Vec<RenderItem<'a>> {
    let prov: Vec<ProvenancedBlock> = blocks
        .into_iter()
        .map(|block| ProvenancedBlock {
            block,
            runs: Vec::new(),
            y_top: 0.0,
            y_bottom: 1.0,
            flow: None,
            cells: Vec::new(),
        })
        .collect();
    interleave_unmatched_figures_provenanced(prov, figures)
        .into_iter()
        .map(|item| match item {
            ProvenancedRenderItem::Block(pb) => RenderItem::Block(pb.block),
            ProvenancedRenderItem::InjectedAsset(a) => RenderItem::InjectedAsset(a),
        })
        .collect()
}

/// Merge extracted `ProvenancedBlock`s with any unmatched `ReadingFigureAsset`s so that every
/// detected figure/table appears inline on its page even if its caption wasn't emitted separately.
fn interleave_unmatched_figures_provenanced<'a>(
    blocks: Vec<ProvenancedBlock>,
    figures: &'a [ReadingFigureAsset],
) -> Vec<ProvenancedRenderItem<'a>> {
    if figures.is_empty() {
        return blocks
            .into_iter()
            .map(ProvenancedRenderItem::Block)
            .collect();
    }

    // Pre-mark assets that already match a `FigureCallout` or `Table` block.
    let mut matched_assets: HashSet<usize> = HashSet::new();
    for pb in &blocks {
        match &pb.block {
            ReflowBlock::FigureCallout {
                page_index, label, ..
            } => {
                let kind = if label.to_ascii_lowercase().starts_with("table") {
                    "table"
                } else {
                    "figure"
                };
                if let Some(idx) = match_figure_asset_index(
                    Some(label),
                    Some(kind),
                    *page_index,
                    figures,
                    &matched_assets,
                ) {
                    matched_assets.insert(idx);
                }
            }
            ReflowBlock::Table {
                page_index, label, ..
            } => {
                if let Some(idx) = match_figure_asset_index(
                    label.as_deref(),
                    Some("table"),
                    *page_index,
                    figures,
                    &matched_assets,
                ) {
                    matched_assets.insert(idx);
                }
            }
            _ => {}
        }
    }

    let mut orphans_by_page: HashMap<usize, Vec<&'a ReadingFigureAsset>> = HashMap::new();
    for (idx, asset) in figures.iter().enumerate() {
        if !matched_assets.contains(&idx) {
            orphans_by_page
                .entry(asset.page_index)
                .or_default()
                .push(asset);
        }
    }
    if orphans_by_page.is_empty() {
        return blocks
            .into_iter()
            .map(ProvenancedRenderItem::Block)
            .collect();
    }

    // Determine the last non-reference block index on each page to place page-level orphans cleanly.
    let mut last_body_idx_on_page: HashMap<usize, usize> = HashMap::new();
    for (i, pb) in blocks.iter().enumerate() {
        match &pb.block {
            ReflowBlock::Heading { page_index, text, .. } if !is_references_heading(text) => {
                last_body_idx_on_page.insert(*page_index, i);
            }
            ReflowBlock::Paragraph { page_index, .. }
            | ReflowBlock::FigureCallout { page_index, .. }
            | ReflowBlock::Table { page_index, .. } => {
                last_body_idx_on_page.insert(*page_index, i);
            }
            _ => {}
        }
    }

    let mut items: Vec<ProvenancedRenderItem<'a>> =
        Vec::with_capacity(blocks.len() + figures.len());
    let mut inserted_pages: HashSet<usize> = HashSet::new();

    for (i, pb) in blocks.into_iter().enumerate() {
        let is_refs_boundary = matches!(
            &pb.block,
            ReflowBlock::ReferenceListItem { .. }
        ) || matches!(
            &pb.block,
            ReflowBlock::Heading { text, .. } if is_references_heading(text)
        );
        if is_refs_boundary {
            // Flush any remaining orphans from pages without body blocks before References begin.
            let mut remaining_pages: Vec<usize> = orphans_by_page
                .keys()
                .copied()
                .filter(|p| !inserted_pages.contains(p))
                .collect();
            remaining_pages.sort_unstable();
            for pg in remaining_pages {
                if let Some(assets) = orphans_by_page.remove(&pg) {
                    inserted_pages.insert(pg);
                    for a in assets {
                        items.push(ProvenancedRenderItem::InjectedAsset(a));
                    }
                }
            }
        }

        let block_page = block_page_index(&pb.block);

        items.push(ProvenancedRenderItem::Block(pb));

        if last_body_idx_on_page.get(&block_page) == Some(&i) && !inserted_pages.contains(&block_page)
        {
            if let Some(assets) = orphans_by_page.remove(&block_page) {
                inserted_pages.insert(block_page);
                for a in assets {
                    items.push(ProvenancedRenderItem::InjectedAsset(a));
                }
            }
        }
    }

    // Flush any leftover orphans at the end if the document had no References section.
    let mut leftover_pages: Vec<usize> = orphans_by_page.keys().copied().collect();
    leftover_pages.sort_unstable();
    for pg in leftover_pages {
        if let Some(assets) = orphans_by_page.remove(&pg) {
            for a in assets {
                items.push(ProvenancedRenderItem::InjectedAsset(a));
            }
        }
    }

    items
}

// ------------------------------------------------------------------------------------------------
// Scholarly Quiet Paper Reading View renderer (GPUI 0.2.2)
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct ReadingPalette {
    paper_bg: Hsla,
    ink: Hsla,
    muted_ink: Hsla,
    rule_color: Hsla,
    strong_rule_color: Hsla,
    pill_track_bg: Hsla,
    active_pill_bg: Hsla,
    active_pill_border: Hsla,
    hover_bg: Hsla,
    figure_frame_bg: Hsla,
    table_header_bg: Hsla,
    table_alt_bg: Hsla,
    accent: Hsla,
    cite_bg: Hsla,
    cite_hover_bg: Hsla,
    fig_teal: Hsla,
}

fn reading_accent_color(theme: &ThemeTokens, appearance: PageAppearance) -> Hsla {
    if theme.scheme != ColorSchemeId::Custom {
        return rgb(theme.scheme.swatch_hex(appearance.is_dark())).into();
    }
    let mut c = theme.primary;
    if appearance.is_dark() {
        c.l = c.l.clamp(0.60, 0.80);
    } else {
        c.l = c.l.clamp(0.28, 0.46);
    }
    c
}

impl ReadingPalette {
    fn build(appearance: PageAppearance, theme: &ThemeTokens) -> Self {
        let paper_bg = appearance.paper_color();
        let ink = appearance.reading_text_color();
        let muted_ink = appearance.reading_muted_color();
        let accent = reading_accent_color(theme, appearance);
        match appearance {
            PageAppearance::Normal => Self {
                paper_bg,
                ink,
                muted_ink,
                rule_color: rgb(0xE6E3DC).into(),
                strong_rule_color: with_alpha(ink, 0.32),
                pill_track_bg: rgb(0xECEAE4).into(),
                active_pill_bg: rgb(0xFFFFFF).into(),
                active_pill_border: with_alpha(ink, 0.12),
                hover_bg: with_alpha(ink, 0.06),
                figure_frame_bg: rgb(0xFFFFFF).into(),
                table_header_bg: with_alpha(ink, 0.045),
                table_alt_bg: with_alpha(ink, 0.02),
                accent,
                cite_bg: with_alpha(accent, 0.12),
                cite_hover_bg: with_alpha(accent, 0.22),
                fig_teal: rgb(0x0D9488).into(),
            },
            PageAppearance::Sepia => Self {
                paper_bg,
                ink,
                muted_ink,
                rule_color: with_alpha(ink, 0.16),
                strong_rule_color: with_alpha(ink, 0.38),
                pill_track_bg: with_alpha(ink, 0.08),
                active_pill_bg: rgb(0xFCF8EE).into(),
                active_pill_border: with_alpha(ink, 0.14),
                hover_bg: with_alpha(ink, 0.08),
                figure_frame_bg: rgb(0xFBF6E9).into(),
                table_header_bg: with_alpha(ink, 0.065),
                table_alt_bg: with_alpha(ink, 0.025),
                accent,
                cite_bg: with_alpha(accent, 0.13),
                cite_hover_bg: with_alpha(accent, 0.24),
                fig_teal: rgb(0x0F766E).into(),
            },
            PageAppearance::Dark => Self {
                paper_bg,
                ink,
                muted_ink,
                rule_color: with_alpha(ink, 0.14),
                strong_rule_color: with_alpha(ink, 0.36),
                pill_track_bg: rgb(0x252528).into(),
                active_pill_bg: rgb(0x36363B).into(),
                active_pill_border: with_alpha(ink, 0.16),
                hover_bg: with_alpha(ink, 0.10),
                figure_frame_bg: with_alpha(ink, 0.04),
                table_header_bg: with_alpha(ink, 0.08),
                table_alt_bg: with_alpha(ink, 0.03),
                accent,
                cite_bg: with_alpha(accent, 0.22),
                cite_hover_bg: with_alpha(accent, 0.32),
                fig_teal: rgb(0x2DD4BF).into(),
            },
        }
    }
}

fn figure_inline_display_size(
    image: &RenderImage,
    col_max_width: f32,
    font_size: f32,
) -> (f32, f32) {
    let sz = image.size(0);
    let img_w = (sz.width.0.max(1) as f32).max(1.0);
    let img_h = (sz.height.0.max(1) as f32).max(1.0);
    let aspect = img_w / img_h;
    let zoom_scale = (font_size / 16.0).clamp(0.75, 2.0);
    let max_w = ((col_max_width - 24.0) * zoom_scale).clamp(320.0, 1400.0);
    // Figures are rasterized at 2x scale; display crisply up to column width while preserving aspect ratio.
    let target_w = (img_w * 0.75 * zoom_scale).clamp(240.0 * zoom_scale.min(1.0), max_w);
    let max_h = 560.0f32 * zoom_scale;
    let mut w = target_w;
    let mut h = w / aspect;
    if h > max_h {
        h = max_h;
        w = (h * aspect).min(max_w);
    }
    (w.round().max(1.0), h.round().max(1.0))
}

const READING_OVERSCAN_ABOVE: f32 = 600.0;
const READING_OVERSCAN_BELOW: f32 = 800.0;
const READING_FALLBACK_WINDOW_H: f32 = 2400.0;
const READING_SMALL_DOC_ITEM_LIMIT: usize = 40;

fn hsla_bits(c: Hsla) -> [u32; 4] {
    [c.h.to_bits(), c.s.to_bits(), c.l.to_bits(), c.a.to_bits()]
}

fn fingerprint_page_links(page_links: &[Vec<PdfLinkHit>]) -> (usize, u64) {
    let mut h = DefaultHasher::new();
    page_links.len().hash(&mut h);
    let mut total = 0usize;
    let mut sampled_first = false;
    for (page_idx, links) in page_links.iter().enumerate() {
        let len = links.len();
        total += len;
        if len > 0 {
            page_idx.hash(&mut h);
            len.hash(&mut h);
            if !sampled_first
                && let Some(hit) = links.first()
            {
                sampled_first = true;
                hit.target_page.hash(&mut h);
                hit.target_url.len().hash(&mut h);
            }
        }
    }
    (total, h.finish())
}

fn fingerprint_figures(figures: &[ReadingFigureAsset]) -> (usize, usize, u64) {
    let mut h = DefaultHasher::new();
    let mut loaded_count = 0usize;
    figures.len().hash(&mut h);
    for asset in figures {
        asset.page_index.hash(&mut h);
        asset.number.hash(&mut h);
        asset.label.len().hash(&mut h);
        asset.caption.len().hash(&mut h);
        let img_ptr = asset.image.as_ref().map_or(0usize, |img| {
            loaded_count += 1;
            Arc::as_ptr(img) as usize
        });
        img_ptr.hash(&mut h);
    }
    (figures.len(), loaded_count, h.finish())
}

fn fingerprint_annotations(annotations: &[ReaderAnnotation]) -> (usize, u64) {
    let mut h = DefaultHasher::new();
    annotations.len().hash(&mut h);
    for ann in annotations {
        ann.id.hash(&mut h);
        ann.annotation_type.hash(&mut h);
        ann.page_index.hash(&mut h);
        ann.color.hash(&mut h);
        ann.text.hash(&mut h);
        ann.rects.len().hash(&mut h);
        for r in &ann.rects {
            r.x.to_bits().hash(&mut h);
            r.y.to_bits().hash(&mut h);
            r.w.to_bits().hash(&mut h);
            r.h.to_bits().hash(&mut h);
        }
    }
    (annotations.len(), h.finish())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TierAKey {
    doc_ptr: usize,
    doc_pages_len: usize,
    doc_words_first_len: usize,
    doc_words_last_len: usize,
    doc_bytes_len: usize,
    title: String,
    page_links_len: usize,
    page_links_total: usize,
    page_links_fingerprint: u64,
    figures_count: usize,
    figures_loaded_count: usize,
    figures_fingerprint: u64,
}

fn build_tier_a_key(
    doc_ptr: usize,
    title: &str,
    doc: Option<&PdfDocumentData>,
    figures: &[ReadingFigureAsset],
    page_links: &[Vec<PdfLinkHit>],
) -> TierAKey {
    let (doc_pages_len, doc_words_first_len, doc_words_last_len, doc_bytes_len) =
        doc.map_or((0, 0, 0, 0), |d| {
            (
                d.page_words.len(),
                d.page_words.first().map_or(0, Vec::len),
                d.page_words.last().map_or(0, Vec::len),
                d.bytes.len(),
            )
        });
    let (figures_count, figures_loaded_count, figures_fingerprint) = fingerprint_figures(figures);
    let (page_links_total, page_links_fingerprint) = fingerprint_page_links(page_links);
    TierAKey {
        doc_ptr,
        doc_pages_len,
        doc_words_first_len,
        doc_words_last_len,
        doc_bytes_len,
        title: title.to_owned(),
        page_links_len: page_links.len(),
        page_links_total,
        page_links_fingerprint,
        figures_count,
        figures_loaded_count,
        figures_fingerprint,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TierBKey {
    tier_a_gen: u64,
    annotations_len: usize,
    annotations_fingerprint: u64,
    find_query: String,
    appearance: PageAppearance,
    accent_bits: [u32; 4],
    fig_teal_bits: [u32; 4],
    fallback_ann_bits: [u32; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LayoutKey {
    tier_a_gen: u64,
    font_family: String,
    font_size_bits: u32,
    col_max_width_bits: u32,
    full_width: bool,
    pane_width_bucket: u32,
    theme_scale_bits: u32,
}

#[derive(Debug, Clone)]
enum CachedReadingItem {
    TitleHeader {
        meta_text: String,
        display_title: String,
        title_rtl: bool,
    },
    EmptyNotice,
    Heading {
        level: u8,
        display_text: String,
        rtl: bool,
        is_references: bool,
    },
    Paragraph {
        item_idx: usize,
        text: SharedString,
        span_slot: usize,
    },
    Figure {
        item_idx: usize,
        page_index: usize,
        label: String,
        caption: SharedString,
        image: Option<Arc<RenderImage>>,
        caption_span_slot: Option<usize>,
    },
    Table {
        item_idx: usize,
        page_index: usize,
        label: Option<String>,
        display_caption: Option<(String, bool)>,
        headers: Vec<(String, bool)>,
        rows: Vec<Vec<(String, bool)>>,
        fallback_image: Option<Arc<RenderImage>>,
    },
    SynthesizedReferencesHeader,
    ReferenceItem {
        item_idx: usize,
        page_index: usize,
        ref_index: usize,
        text: SharedString,
        span_slot: usize,
    },
}

#[derive(Debug, Clone, Copy)]
enum SpanSourceKind {
    Paragraph,
    FigureCaption,
    Reference,
}

#[derive(Debug, Clone, Copy)]
struct SpanSourceRef {
    item_vec_idx: usize,
    page_index: usize,
    kind: SpanSourceKind,
}

#[derive(Debug, Clone)]
struct ReadingDocModel {
    items: Vec<CachedReadingItem>,
    span_sources: Vec<SpanSourceRef>,
    /// Per-span sorted, non-overlapping UTF-8 byte -> PDF `(page_index, word_index)` runs (1:1 with `span_sources`).
    span_provenance: Vec<Vec<WordByteRun>>,
    /// Inverted O(1) index from PDF `(page_index, word_index)` -> `(span_slot, byte_start, byte_end)`.
    word_to_span: HashMap<(u32, u32), (u32, u32, u32)>,
    /// Per-item PDF `(page_index, y_top, y_bottom)` normalized bounds (1:1 with `items`).
    item_page_bounds: Vec<Option<(usize, f32, f32)>>,
    /// Span slot indices grouped by 0-based PDF page for O(blocks-on-page) Read Aloud lookup.
    spans_by_page: HashMap<usize, Vec<usize>>,
    link_candidates: Vec<Vec<ReadingLinkCandidate>>,
    figure_page_lookup: HashMap<String, usize>,
    ref_lookup: Vec<(usize, String)>,
    anchors: Vec<ReadingBlockAnchor>,
    block_texts: Vec<String>,
    ref_index_to_item_idx: HashMap<usize, usize>,
}

#[derive(Debug, Default)]
struct ReadingHeightStore {
    layout_gen: u64,
    item_heights: Vec<f32>,
    height_index: crate::reading_slice::BlockHeightIndex,
    measured: Vec<bool>,
    notes_height: f32,
    notes_measured_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct VisibleSlice {
    start: usize,
    end: usize,
    top_spacer: f32,
    bottom_spacer: f32,
    #[cfg_attr(not(test), allow(dead_code))]
    total_height: f32,
}

/// Opaque `Send` wrapper holding a prebuilt Tier-A Reading View document model computed
/// off the UI thread.
pub(crate) struct PrebuiltReadingModel(ReadingDocModel);

/// Build a Reading View Tier-A document model off the UI thread, sharing `layout_cache` with
/// Read Aloud so per-page layout analysis is reused across both features.
pub(crate) fn build_reading_doc_model_off_thread(
    title: String,
    doc: Arc<PdfDocumentData>,
    figures: Vec<ReadingFigureAsset>,
    page_links: Vec<Vec<PdfLinkHit>>,
    layout_cache: SharedPageLayoutCache,
) -> PrebuiltReadingModel {
    PrebuiltReadingModel(build_reading_doc_model(
        &title,
        Some(&doc),
        &figures,
        &page_links,
        &layout_cache,
    ))
}

/// Two-tier persistent cache for Reading View (`Tier A`: reflowed document model, anchors, and
/// figure/link lookups; `Tier B`: inline highlight & click-target spans; plus measured item
/// heights for viewport virtualization and a shared per-page layout cache reused by Read Aloud).
pub struct ReadingViewCache {
    layout_cache: SharedPageLayoutCache,
    tier_a_key: Option<TierAKey>,
    tier_a: Option<ReadingDocModel>,
    tier_a_gen: u64,
    tier_b_key: Option<TierBKey>,
    tier_b_spans: Vec<InlineSpanLayout>,
    #[cfg_attr(not(test), allow(dead_code))]
    tier_b_gen: u64,
    layout_key: Option<LayoutKey>,
    layout_gen: u64,
    heights: Rc<RefCell<ReadingHeightStore>>,
    synced_nav: Option<(usize, u64, u64)>,
    active_hover_slot: Rc<Cell<Option<usize>>>,
    /// `tier_a_gen` the selectable-text registry was last cleared for.
    selectable_gen: u64,
    /// Last scroll offset rendered, used to detect large jumps and clamp overscan on that frame.
    last_render_scroll_y: Cell<f32>,
    /// Coalesces height-correction / overscan-fill next-frame requests to at most one per frame.
    scroll_adjust_scheduled: Rc<Cell<bool>>,
}

impl Default for ReadingViewCache {
    fn default() -> Self {
        Self {
            layout_cache: SharedPageLayoutCache::new(),
            tier_a_key: None,
            tier_a: None,
            tier_a_gen: 0,
            tier_b_key: None,
            tier_b_spans: Vec::new(),
            tier_b_gen: 0,
            layout_key: None,
            layout_gen: 0,
            heights: Rc::new(RefCell::new(ReadingHeightStore::default())),
            synced_nav: None,
            active_hover_slot: Rc::new(Cell::new(None)),
            selectable_gen: 0,
            last_render_scroll_y: Cell::new(0.0),
            scroll_adjust_scheduled: Rc::new(Cell::new(false)),
        }
    }
}

impl ReadingViewCache {
    /// Handle to the thread-safe per-page layout cache shared between Reading View and Read Aloud.
    pub(crate) fn layout_cache(&self) -> SharedPageLayoutCache {
        self.layout_cache.clone()
    }

    /// Monotonic generation of the cached reflowed document model (`0` before first build).
    pub fn tier_a_gen(&self) -> u64 {
        self.tier_a_gen
    }

    /// Returns `true` when `Tier A` already holds an up-to-date model for these exact inputs.
    pub(crate) fn has_ready_model_for(
        &self,
        title: &str,
        doc: Option<&PdfDocumentData>,
        figures: &[ReadingFigureAsset],
        page_links: &[Vec<PdfLinkHit>],
    ) -> bool {
        if self.tier_a.is_none() {
            return false;
        }
        let doc_ptr = doc.map_or(0, |d| d as *const PdfDocumentData as usize);
        let key = build_tier_a_key(doc_ptr, title, doc, figures, page_links);
        self.tier_a_key.as_ref() == Some(&key)
    }

    /// Install a Tier-A model built off the UI thread into the cache without blocking the UI.
    pub(crate) fn install_prebuilt_model(
        &mut self,
        key_doc_ptr: usize,
        title: &str,
        doc: &PdfDocumentData,
        figures: &[ReadingFigureAsset],
        page_links: &[Vec<PdfLinkHit>],
        model: PrebuiltReadingModel,
    ) {
        let key = build_tier_a_key(key_doc_ptr, title, Some(doc), figures, page_links);
        self.tier_a = Some(model.0);
        self.tier_a_key = Some(key);
        self.tier_a_gen = self.tier_a_gen.wrapping_add(1);
    }

    /// Ensure the reflowed document model (`Tier A`) is up to date and return its generation.
    pub(crate) fn ensure_model(
        &mut self,
        title: &str,
        doc: Option<&PdfDocumentData>,
        figures: &[ReadingFigureAsset],
        page_links: &[Vec<PdfLinkHit>],
    ) -> u64 {
        self.ensure_tier_a(title, doc, figures, page_links);
        self.tier_a_gen
    }

    /// Forward coordinate provenance: map a Reading View text selection in O(log W) per block to
    /// exact PDF `(primary_page, per_line_rects, matched_(page_index, word_index)_pairs)`.
    pub(crate) fn pdf_provenance_for_selection<'a>(
        &self,
        sel: &ReadingSelection,
        blocks: &[ReadingTextBlock],
        words_of: impl Fn(usize) -> Option<&'a [TextWord]>,
    ) -> Option<(usize, Vec<NormalizedRect>, Vec<(usize, usize)>)> {
        if sel.is_empty() {
            return None;
        }
        let model = self.tier_a.as_ref()?;
        let ((first_block, _), (last_block, _)) = sel.ordered();
        if first_block >= model.span_provenance.len() {
            return None;
        }
        let clamped_last = last_block.min(model.span_provenance.len() - 1);

        let mut matched_words: Vec<(usize, usize)> = Vec::new();
        for block_idx in first_block..=clamped_last {
            let text_len = blocks
                .iter()
                .find(|b| b.block_idx == block_idx)
                .map(|b| b.text.len())
                .or_else(|| {
                    model
                        .span_sources
                        .get(block_idx)
                        .map(|src| span_source_text(model, src).len())
                });
            let Some(text_len) = text_len else {
                continue;
            };
            let Some(range) = sel.range_for_block(block_idx, text_len) else {
                continue;
            };
            let Some(runs) = model.span_provenance.get(block_idx) else {
                continue;
            };
            if runs.is_empty() {
                continue;
            }
            let sel_start = range.start as u32;
            let sel_end = range.end as u32;
            let first_hit = runs.partition_point(|r| r.byte_end <= sel_start);
            for run in &runs[first_hit..] {
                if run.byte_start >= sel_end {
                    break;
                }
                let pair = (run.page_index as usize, run.word_index as usize);
                if matched_words.last() != Some(&pair) {
                    matched_words.push(pair);
                }
            }
        }

        if matched_words.is_empty() {
            return None;
        }

        let primary_page = matched_words[0].0;
        let page_words = words_of(primary_page)?;
        let mut picked_words: Vec<&TextWord> = Vec::new();
        for &(pg, w_idx) in &matched_words {
            if pg == primary_page
                && let Some(w) = page_words.get(w_idx)
            {
                picked_words.push(w);
            }
        }
        let rects = crate::reading_selection::words_to_line_rects(&picked_words);
        if rects.is_empty() {
            return None;
        }
        Some((primary_page, rects, matched_words))
    }

    /// Reverse Read Aloud provenance: map PDF `(page_index, word_index)` pairs for the active
    /// sentence and active spoken word in O(1) per word to exact Reading View
    /// `(child_index, span_slot, sentence_byte_range, optional_active_word_byte_range)`.
    pub(crate) fn match_read_aloud_words(
        &self,
        sentence_words: &[(usize, usize)],
        active_words: &[(usize, usize)],
    ) -> Option<(usize, usize, Range<usize>, Option<Range<usize>>)> {
        let model = self.tier_a.as_ref()?;
        if sentence_words.is_empty() {
            return None;
        }

        // Group matched sentence words by `span_slot`: `(count, min_byte_start, max_byte_end)`.
        let mut per_span: HashMap<usize, (usize, usize, usize)> = HashMap::new();
        for &(page, word) in sentence_words {
            if let Some(&(slot, bs, be)) = model.word_to_span.get(&(page as u32, word as u32)) {
                let slot = slot as usize;
                let bs = bs as usize;
                let be = be as usize;
                per_span
                    .entry(slot)
                    .and_modify(|(count, min_s, max_e)| {
                        *count += 1;
                        *min_s = (*min_s).min(bs);
                        *max_e = (*max_e).max(be);
                    })
                    .or_insert((1, bs, be));
            }
        }

        let (best_slot, (_, raw_sent_start, raw_sent_end)) = per_span.into_iter().max_by(
            |(slot_a, (cnt_a, _, _)), (slot_b, (cnt_b, _, _))| {
                cnt_a.cmp(cnt_b).then_with(|| slot_b.cmp(slot_a))
            },
        )?;

        let src = model.span_sources.get(best_slot)?;
        let raw_text = span_source_text(model, src);
        if raw_text.is_empty() {
            return None;
        }
        let sent_start = snap_to_char_boundary(raw_text, raw_sent_start);
        let sent_end = snap_to_char_boundary(raw_text, raw_sent_end);
        if sent_start >= sent_end {
            return None;
        }
        let sentence_range = sent_start..sent_end;

        let mut active_min = usize::MAX;
        let mut active_max = 0usize;
        for &(page, word) in active_words {
            if let Some(&(slot, bs, be)) = model.word_to_span.get(&(page as u32, word as u32))
                && slot as usize == best_slot
            {
                active_min = active_min.min(bs as usize);
                active_max = active_max.max(be as usize);
            }
        }
        let word_range = if active_min < active_max {
            let ws = snap_to_char_boundary(raw_text, active_min);
            let we = snap_to_char_boundary(raw_text, active_max);
            (ws < we).then_some(ws..we)
        } else {
            None
        };

        Some((src.item_vec_idx, best_slot, sentence_range, word_range))
    }
}

/// Resolved destination of a PDF [`crate::pdf_engine::SearchMatch`] inside Reading View.
#[derive(Debug, Clone)]
pub(crate) struct ReadingFindTarget {
    /// Direct child index inside the Reading View `article` container.
    pub child_index: usize,
    /// Estimated vertical fraction (`0.0..=1.0`) of the match within `child_index`.
    pub intra_frac: f32,
    /// Exact `(span_slot, byte_range)` inside selectable prose, when the match lives in a
    /// selectable block (used to paint the active Find highlight in bright orange).
    pub active_span: Option<(usize, Range<usize>)>,
}

fn reading_item_text_and_slot(item: &CachedReadingItem) -> Option<(String, Option<usize>)> {
    match item {
        CachedReadingItem::TitleHeader { display_title, .. } => {
            Some((display_title.clone(), None))
        }
        CachedReadingItem::Heading { display_text, .. } => Some((display_text.clone(), None)),
        CachedReadingItem::Paragraph {
            text, span_slot, ..
        } => Some((text.as_ref().to_owned(), Some(*span_slot))),
        CachedReadingItem::Figure {
            label,
            caption,
            caption_span_slot,
            ..
        } => {
            if !caption.is_empty() {
                Some((caption.as_ref().to_owned(), *caption_span_slot))
            } else if !label.is_empty() {
                Some((label.clone(), None))
            } else {
                None
            }
        }
        CachedReadingItem::Table {
            label,
            display_caption,
            headers,
            rows,
            ..
        } => {
            let mut joined = String::new();
            if let Some(l) = label {
                joined.push_str(l);
                joined.push(' ');
            }
            if let Some((cap, _)) = display_caption {
                joined.push_str(cap);
                joined.push(' ');
            }
            for (h, _) in headers {
                joined.push_str(h);
                joined.push(' ');
            }
            for row in rows {
                for (cell, _) in row {
                    joined.push_str(cell);
                    joined.push(' ');
                }
            }
            (!joined.trim().is_empty()).then_some((joined, None))
        }
        CachedReadingItem::ReferenceItem {
            text, span_slot, ..
        } => Some((text.as_ref().to_owned(), Some(*span_slot))),
        CachedReadingItem::EmptyNotice | CachedReadingItem::SynthesizedReferencesHeader => None,
    }
}

fn reading_item_page(
    model: &ReadingDocModel,
    idx: usize,
) -> Option<(usize, Option<(f32, f32)>)> {
    if let Some((p, y_top, y_bottom)) = model.item_page_bounds.get(idx).and_then(|b| *b) {
        return Some((p, Some((y_top, y_bottom))));
    }
    match model.items.get(idx)? {
        CachedReadingItem::TitleHeader { .. } => Some((0, Some((0.0, 0.25)))),
        CachedReadingItem::Figure { page_index, .. }
        | CachedReadingItem::Table { page_index, .. }
        | CachedReadingItem::ReferenceItem { page_index, .. } => Some((*page_index, None)),
        _ => None,
    }
}

/// Narrow a word-provenance byte range `span_range` inside `text` to the exact substring matching
/// `needle` (case-insensitively), e.g. when the user searched a partial word.
fn narrow_span_range_to_needle(text: &str, span_range: Range<usize>, needle: &str) -> Range<usize> {
    let start = span_range.start.min(text.len());
    let end = span_range.end.min(text.len());
    if start >= end
        || !text.is_char_boundary(start)
        || !text.is_char_boundary(end)
        || needle.trim().is_empty()
    {
        return start..end;
    }
    let slice = &text[start..end];
    let folded = CaseFoldedText::new(slice);
    if let Some(rel) = folded.find_ranges(slice, needle).into_iter().next() {
        return (start + rel.start)..(start + rel.end);
    }
    start..end
}

/// Score how well the context surrounding `range` inside `text` matches the normalized snippet
/// words from a [`crate::pdf_engine::SearchMatch`].
fn snippet_context_score(text: &str, range: &Range<usize>, snippet_words: &[String]) -> usize {
    if snippet_words.is_empty() {
        return 0;
    }
    let win_start = snap_to_char_boundary(text, range.start.saturating_sub(140));
    let win_end = snap_to_char_boundary(text, (range.end + 180).min(text.len()));
    let window_lower = text[win_start..win_end].to_lowercase();
    snippet_words
        .iter()
        .filter(|w| w.len() >= 2 && window_lower.contains(w.as_str()))
        .count()
}

impl ReadingViewCache {
    /// Resolve a PDF [`crate::pdf_engine::SearchMatch`] to the exact Reading View child index,
    /// intra-paragraph vertical fraction, and optional active highlight span.
    ///
    /// Uses word-level PDF provenance (`word_to_span`) first for exact O(1) resolution even on
    /// two-column papers and repeated words on the same page; falls back to snippet-scored text
    /// matching (covering headings, tables, and plain-text PDFs) and finally raw PDF Y geometry.
    pub(crate) fn resolve_search_match(
        &self,
        m: &crate::pdf_engine::SearchMatch,
    ) -> Option<ReadingFindTarget> {
        let model = self.tier_a.as_ref()?;
        if model.items.is_empty() {
            return None;
        }
        let needle_raw = m.snippet.get(m.snippet_match.clone()).unwrap_or("").trim();

        // 1. Exact O(1) word-level PDF provenance (`(page_index, word_index)` -> `span_slot`).
        if let Some(ref wr) = m.word_range {
            let page_u32 = m.page as u32;
            let mut hit_slot: Option<usize> = None;
            let mut b_start = usize::MAX;
            let mut b_end = 0usize;
            for w_idx in wr.start..wr.end {
                if let Some(&(slot_u32, s, e)) = model.word_to_span.get(&(page_u32, w_idx)) {
                    let slot = slot_u32 as usize;
                    match hit_slot {
                        None => {
                            hit_slot = Some(slot);
                            b_start = s as usize;
                            b_end = e as usize;
                        }
                        Some(existing) if existing == slot => {
                            b_start = b_start.min(s as usize);
                            b_end = b_end.max(e as usize);
                        }
                        _ => break,
                    }
                }
            }
            if let Some(span_slot) = hit_slot
                && let Some(src) = model.span_sources.get(span_slot)
                && let Some(item) = model.items.get(src.item_vec_idx)
            {
                let item_text: &str = match item {
                    CachedReadingItem::Paragraph { text, .. }
                    | CachedReadingItem::ReferenceItem { text, .. } => text.as_ref(),
                    CachedReadingItem::Figure { caption, .. } => caption.as_ref(),
                    _ => "",
                };
                let narrowed = narrow_span_range_to_needle(item_text, b_start..b_end, needle_raw);
                let intra_frac = if !item_text.is_empty() {
                    (narrowed.start as f32 / item_text.len() as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let active_span = (narrowed.start < narrowed.end).then_some((span_slot, narrowed));
                return Some(ReadingFindTarget {
                    child_index: src.item_vec_idx,
                    intra_frac,
                    active_span,
                });
            }
        }

        // 2. Text + context-snippet match on `m.page` (or stitched previous page), covering
        //    headings, tables, title headers, dehyphenated words, and plain-text-only PDFs.
        let raw_y = m.rects.first().map(|r| r.y);
        if !needle_raw.is_empty() {
            let snippet_words: Vec<String> = m
                .snippet
                .trim_matches('…')
                .split_whitespace()
                .map(|w| w.to_lowercase())
                .collect();
            let mut best: Option<(bool, usize, i32, ReadingFindTarget)> = None;
            for (idx, item) in model.items.iter().enumerate() {
                let page_match = match reading_item_page(model, idx) {
                    Some((p, y_bounds)) if p == m.page => Some((true, y_bounds)),
                    Some((p, y_bounds)) if m.page > 0 && p == m.page - 1 => {
                        // Stitched cross-page paragraphs have their starting page in `item_page_bounds`
                        // and continuation runs on `m.page` in `span_provenance`.
                        let touches_page = match item {
                            CachedReadingItem::Paragraph { span_slot, .. }
                            | CachedReadingItem::ReferenceItem { span_slot, .. } => model
                                .span_provenance
                                .get(*span_slot)
                                .is_some_and(|runs| {
                                    runs.iter().any(|r| r.page_index == m.page as u32)
                                }),
                            _ => false,
                        };
                        touches_page.then_some((false, y_bounds))
                    }
                    _ => None,
                };
                let Some((exact_page, y_bounds)) = page_match else {
                    continue;
                };
                let Some((text, span_slot)) = reading_item_text_and_slot(item) else {
                    continue;
                };
                let folded = CaseFoldedText::new(&text);
                let ranges = folded.find_ranges(&text, needle_raw);
                if ranges.is_empty() {
                    continue;
                }
                let y_closeness = match (raw_y, y_bounds) {
                    (Some(y), Some((yt, yb))) => {
                        let dist = if y >= yt && y <= yb {
                            0.0
                        } else if y < yt {
                            yt - y
                        } else {
                            y - yb
                        };
                        -((dist * 1000.0).round() as i32)
                    }
                    _ => -500,
                };
                for range in ranges {
                    let ctx_score = snippet_context_score(&text, &range, &snippet_words);
                    let intra_frac = if !text.is_empty() {
                        (range.start as f32 / text.len() as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let target = ReadingFindTarget {
                        child_index: idx,
                        intra_frac,
                        active_span: span_slot.map(|slot| (slot, range)),
                    };
                    let key = (exact_page, ctx_score, y_closeness);
                    if best
                        .as_ref()
                        .is_none_or(|(bp, bc, by, _)| key > (*bp, *bc, *by))
                    {
                        best = Some((exact_page, ctx_score, y_closeness, target));
                    }
                }
            }
            if let Some((_, _, _, target)) = best {
                return Some(target);
            }
        }

        // 3. Raw PDF Y-coordinate fallback (never subtracting 0.18).
        self.child_for_pdf_position(m.page, raw_y.unwrap_or(0.0))
            .map(|child_index| ReadingFindTarget {
                child_index,
                intra_frac: 0.0,
                active_span: None,
            })
    }
}

impl ReadingViewCache {
    /// Map a PDF page position `(page_index, y_frac)` to the best-matching Reading View
    /// `article` child index using exact per-item `(page_index, y_top, y_bottom)` bounds.
    pub(crate) fn child_for_pdf_position(&self, page_index: usize, y_frac: f32) -> Option<usize> {
        let model = self.tier_a.as_ref()?;
        if model.item_page_bounds.is_empty() {
            return None;
        }
        let y = if y_frac.is_finite() {
            y_frac.clamp(0.0, 1.0)
        } else {
            0.0
        };

        // 1. Prefer an item on `page_index` whose vertical bounds contain `y`, else nearest on `page_index`.
        let mut best_on_page: Option<(f32, usize)> = None;
        for (idx, bounds) in model.item_page_bounds.iter().enumerate() {
            let Some((p, y_top, y_bottom)) = *bounds else {
                continue;
            };
            if p != page_index {
                continue;
            }
            if y >= y_top && y <= y_bottom {
                return Some(idx);
            }
            let dist = if y < y_top {
                y_top - y
            } else {
                y - y_bottom
            };
            if best_on_page.is_none_or(|(bd, _)| dist < bd) {
                best_on_page = Some((dist, idx));
            }
        }
        if let Some((_, idx)) = best_on_page {
            return Some(idx);
        }

        // 2. If `page_index` was completely stitched into a previous page's paragraph, locate that span.
        let target_page_u32 = page_index as u32;
        for (slot, runs) in model.span_provenance.iter().enumerate() {
            if runs.iter().any(|r| r.page_index == target_page_u32)
                && let Some(src) = model.span_sources.get(slot)
            {
                return Some(src.item_vec_idx);
            }
        }

        // 3. Fallback: anchor on `page_index` (e.g., figure-only page) or nearest page with bounds.
        if let Some(a) = model.anchors.iter().find(|a| a.page_index == page_index) {
            return Some(a.child_index);
        }
        let mut nearest: Option<(usize, usize)> = None;
        for (idx, bounds) in model.item_page_bounds.iter().enumerate() {
            let Some((p, _, _)) = *bounds else {
                continue;
            };
            let dist = p.abs_diff(page_index);
            if nearest.is_none_or(|(bd, _)| dist < bd) {
                nearest = Some((dist, idx));
            }
        }
        nearest.map(|(_, idx)| idx)
    }

    /// Resolve a slice of PDF word references `(page_index, word_index)` directly to a Reading
    /// View child index, intra-paragraph vertical fraction, and exact highlight byte range.
    pub(crate) fn word_span_for_refs(&self, words: &[(u32, u32)]) -> Option<ReadingFindTarget> {
        let model = self.tier_a.as_ref()?;
        if model.items.is_empty() || words.is_empty() {
            return None;
        }
        let mut hit_slot: Option<usize> = None;
        let mut b_start = usize::MAX;
        let mut b_end = 0usize;
        for &(page_u32, w_idx) in words {
            if let Some(&(slot_u32, s, e)) = model.word_to_span.get(&(page_u32, w_idx)) {
                let slot = slot_u32 as usize;
                match hit_slot {
                    None => {
                        hit_slot = Some(slot);
                        b_start = s as usize;
                        b_end = e as usize;
                    }
                    Some(existing) if existing == slot => {
                        b_start = b_start.min(s as usize);
                        b_end = b_end.max(e as usize);
                    }
                    _ => break,
                }
            }
        }
        let span_slot = hit_slot?;
        let src = model.span_sources.get(span_slot)?;
        let item = model.items.get(src.item_vec_idx)?;
        let item_text: &str = match item {
            CachedReadingItem::Paragraph { text, .. }
            | CachedReadingItem::ReferenceItem { text, .. } => text.as_ref(),
            CachedReadingItem::Figure { caption, .. } => caption.as_ref(),
            _ => "",
        };
        let end = b_end.min(item_text.len());
        let start = b_start.min(end);
        let intra_frac = if !item_text.is_empty() {
            (start as f32 / item_text.len() as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let active_span = (start < end).then_some((span_slot, start..end));
        Some(ReadingFindTarget {
            child_index: src.item_vec_idx,
            intra_frac,
            active_span,
        })
    }

    /// Locate the Reading View child index for a canonical figure/table key (e.g. `"figure 2"`, `"figure s1"`, `"table 1"`).
    pub(crate) fn child_for_figure_key(&self, canonical_key: &str) -> Option<usize> {
        let model = self.tier_a.as_ref()?;
        for (idx, item) in model.items.iter().enumerate() {
            match item {
                CachedReadingItem::Figure { label, .. }
                    if canonical_figure_key(label).as_deref() == Some(canonical_key) =>
                {
                    return Some(idx);
                }
                CachedReadingItem::Table {
                    label: Some(lbl), ..
                } if canonical_figure_key(lbl).as_deref() == Some(canonical_key) => {
                    return Some(idx);
                }
                _ => {}
            }
        }
        None
    }

    /// Map a Reading View scroll offset `scroll_y` (px) back to its corresponding PDF
    /// `(page_index, y_frac)` position in O(log N) via `BlockHeightIndex`.
    pub(crate) fn pdf_position_for_scroll_y(&self, scroll_y: f32) -> Option<(usize, f32)> {
        let model = self.tier_a.as_ref()?;
        if model.item_page_bounds.is_empty() {
            return None;
        }
        let store = self.heights.borrow();
        let n = store.height_index.len();
        if n == 0 {
            return None;
        }
        let clamped_y = if scroll_y.is_finite() {
            scroll_y.max(0.0)
        } else {
            0.0
        };
        let pad_top = store.height_index.pad_top();
        let gap = store.height_index.gap();
        let prefix = store.height_index.prefix_tops();
        let idx = prefix[1..n]
            .partition_point(|&next_top| pad_top + next_top <= clamped_y + gap)
            .min(model.item_page_bounds.len().saturating_sub(1));

        if let Some((page, y_top, y_bottom)) = model.item_page_bounds[idx] {
            let top = store.height_index.block_top(idx).unwrap_or(0.0);
            let h = store.height_index.block_height(idx).unwrap_or(0.0);
            let frac = if h > 1.0 {
                ((clamped_y - top) / h).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let y_pos = (y_top + (y_bottom - y_top).max(0.0) * frac).clamp(0.0, 1.0);
            return Some((page, y_pos));
        }

        // Landed on a synthetic/non-PDF item (TitleHeader, SynthesizedReferencesHeader, InjectedAsset).
        if idx == 0 {
            return model
                .item_page_bounds
                .iter()
                .flatten()
                .next()
                .map(|&(page, _, _)| (page, 0.0));
        }
        for b in model.item_page_bounds[idx + 1..].iter().flatten() {
            return Some((b.0, b.1.clamp(0.0, 1.0)));
        }
        for b in model.item_page_bounds[..idx].iter().rev().flatten() {
            return Some((b.0, b.2.clamp(0.0, 1.0)));
        }
        None
    }

    /// Every selectable text block (paragraphs, reference entries, figure captions) of the
    /// document in reading order, with block ids equal to the ones painting uses. Layouts are
    /// empty until a block has been painted. Builds the document model if it is not built yet.
    pub(crate) fn selectable_blocks(
        &mut self,
        title: &str,
        doc: Option<&PdfDocumentData>,
        figures: &[ReadingFigureAsset],
        page_links: &[Vec<PdfLinkHit>],
    ) -> Vec<ReadingTextBlock> {
        self.ensure_tier_a(title, doc, figures, page_links);
        let Some(model) = self.tier_a.as_ref() else {
            return Vec::new();
        };
        let mut blocks: Vec<ReadingTextBlock> = Vec::new();
        for item in &model.items {
            let (slot, text, page_index): (usize, &str, usize) = match item {
                CachedReadingItem::Paragraph {
                    span_slot, text, ..
                } => (
                    *span_slot,
                    text.as_ref(),
                    model
                        .span_sources
                        .get(*span_slot)
                        .map_or(0, |s| s.page_index),
                ),
                CachedReadingItem::ReferenceItem {
                    span_slot,
                    text,
                    page_index,
                    ..
                } => (*span_slot, text.as_ref(), *page_index),
                CachedReadingItem::Figure {
                    caption,
                    caption_span_slot: Some(slot),
                    page_index,
                    ..
                } => (*slot, caption.as_ref(), *page_index),
                _ => continue,
            };
            blocks.push(ReadingTextBlock {
                block_idx: slot,
                page_index,
                text: text.to_owned(),
                layout: TextLayout::default(),
            });
        }
        blocks.sort_by_key(|b| b.block_idx);
        blocks
    }
}

fn item_gap_below(items: &[CachedReadingItem], idx: usize) -> f32 {
    if idx + 1 >= items.len() {
        return 0.0;
    }
    match (&items[idx], &items[idx + 1]) {
        (CachedReadingItem::SynthesizedReferencesHeader, _) => 10.0,
        (
            CachedReadingItem::ReferenceItem { .. },
            CachedReadingItem::ReferenceItem { .. },
        ) => 10.0,
        _ => 18.0,
    }
}

fn compute_child_tops(heights: &[f32]) -> Vec<f32> {
    let mut tops = Vec::with_capacity(heights.len());
    let mut y = ARTICLE_PAD_TOP;
    for &h in heights {
        tops.push(y);
        y += h;
    }
    tops
}

#[cfg(test)]
fn compute_visible_slice(
    heights: &[f32],
    scroll_y: f32,
    viewport_h: f32,
    overscan_above: f32,
    overscan_below: f32,
) -> VisibleSlice {
    if heights.is_empty() {
        return VisibleSlice {
            start: 0,
            end: 0,
            top_spacer: 0.0,
            bottom_spacer: 0.0,
            total_height: 0.0,
        };
    }

    let total_height: f32 = heights.iter().copied().sum();
    if viewport_h <= 1.0 && heights.len() <= READING_SMALL_DOC_ITEM_LIMIT {
        return VisibleSlice {
            start: 0,
            end: heights.len(),
            top_spacer: 0.0,
            bottom_spacer: 0.0,
            total_height,
        };
    }

    let clamped_scroll = if scroll_y.is_finite() {
        scroll_y.max(0.0)
    } else {
        0.0
    };
    let effective_vp_h = if viewport_h <= 1.0 {
        READING_FALLBACK_WINDOW_H
    } else {
        viewport_h
    };
    let win_top = (clamped_scroll - overscan_above).max(0.0);
    let win_bot = clamped_scroll + effective_vp_h + overscan_below;

    let mut y = ARTICLE_PAD_TOP;
    let mut start = heights.len() - 1;
    let mut top_spacer = 0.0f32;
    let mut found_start = false;
    for (i, &h) in heights.iter().enumerate() {
        let next_y = y + h;
        if next_y > win_top {
            start = i;
            top_spacer = (y - ARTICLE_PAD_TOP).max(0.0);
            found_start = true;
            break;
        }
        y = next_y;
    }
    if !found_start {
        top_spacer = heights[..start].iter().copied().sum();
    }

    let mut end = start + 1;
    let mut cur_y = ARTICLE_PAD_TOP + top_spacer + heights[start];
    while end < heights.len() && cur_y < win_bot {
        cur_y += heights[end];
        end += 1;
    }

    let bottom_spacer: f32 = heights[end..].iter().copied().sum();
    VisibleSlice {
        start,
        end,
        top_spacer,
        bottom_spacer,
        total_height,
    }
}

fn estimate_wrapped_lines(text: &str, avail_w: f32, font_size: f32) -> f32 {
    let char_w = (font_size * 0.50).max(4.0);
    let chars_per_line = (avail_w / char_w).max(12.0);
    let mut lines = 0.0f32;
    for seg in text.split('\n') {
        let count = seg.chars().count().max(1) as f32;
        lines += (count / chars_per_line).ceil().max(1.0);
    }
    lines.max(1.0)
}

fn estimate_item_height(
    item: &CachedReadingItem,
    gap_below: f32,
    effective_text_w: f32,
    col_max_width: f32,
    font_size: f32,
    line_height: f32,
    theme_scale: f32,
) -> f32 {
    let base = match item {
        CachedReadingItem::TitleHeader { display_title, .. } => {
            let title_sz = (font_size * 1.65).clamp(24.0, 34.0);
            let title_lh = (title_sz * 1.28).round();
            let title_lines = estimate_wrapped_lines(display_title, effective_text_w, title_sz);
            (11.0 * theme_scale * 1.4).round() + 8.0 + title_lines * title_lh + 21.0
        }
        CachedReadingItem::EmptyNotice => 48.0 + 2.0 * line_height,
        CachedReadingItem::Heading {
            level,
            display_text,
            is_references,
            ..
        } => {
            if *is_references {
                let h_sz = font_size + 4.5;
                let h_lh = (h_sz * 1.3).round();
                21.0 + estimate_wrapped_lines(display_text, effective_text_w, h_sz) * h_lh
            } else {
                let (size_delta, top_pad) = match level {
                    1 => (5.0, 14.0),
                    2 => (2.5, 10.0),
                    _ => (1.0, 6.0),
                };
                let h_sz = font_size + size_delta;
                let h_lh = (h_sz * 1.34).round();
                top_pad + estimate_wrapped_lines(display_text, effective_text_w, h_sz) * h_lh
            }
        }
        CachedReadingItem::Paragraph { text, .. } => {
            estimate_wrapped_lines(text.as_ref(), effective_text_w, font_size) * line_height
        }
        CachedReadingItem::Figure { caption, image, .. } => {
            let mut h = 12.0; // my(6.)
            if let Some(img) = image {
                let (_, disp_h) = figure_inline_display_size(img, col_max_width, font_size);
                h += disp_h + 26.0 + 10.0 + 22.0;
            } else {
                h += 30.0 + 22.0;
            }
            if !caption.trim().is_empty() {
                let cap_sz = (font_size - 2.0).max(12.5);
                let cap_lh = (cap_sz * 1.55).round();
                h += 4.0 + estimate_wrapped_lines(caption.trim(), effective_text_w, cap_sz) * cap_lh;
            }
            h
        }
        CachedReadingItem::Table {
            display_caption,
            headers,
            rows,
            fallback_image,
            ..
        } => {
            let mut h = 16.0 + 24.0 + 8.0; // my(8.) + header bar + gap
            if let Some((cap, _)) = display_caption {
                let cap_sz = (font_size - 2.0).max(12.5);
                let cap_lh = (cap_sz * 1.5).round();
                h += 3.0 + estimate_wrapped_lines(cap, effective_text_w, cap_sz) * cap_lh;
            }
            if headers.len() >= 2 && !rows.is_empty() {
                let cell_sz = (font_size - 3.0).max(10.0);
                let cell_lh = (cell_sz * 1.42).round();
                let col_w = ((effective_text_w
                    - 24.0
                    - 12.0 * (headers.len().saturating_sub(1) as f32))
                    / headers.len() as f32)
                    .max(48.0);
                let head_lines = headers
                    .iter()
                    .map(|(s, _)| estimate_wrapped_lines(s, col_w, cell_sz))
                    .fold(1.0f32, f32::max);
                h += 3.0 + 17.0 + head_lines * cell_lh;
                for row in rows {
                    let row_lines = row
                        .iter()
                        .map(|(s, _)| estimate_wrapped_lines(s, col_w, cell_sz))
                        .fold(1.0f32, f32::max);
                    h += 15.0 + row_lines * cell_lh;
                }
            } else if let Some(img) = fallback_image {
                let (_, disp_h) = figure_inline_display_size(img, col_max_width, font_size);
                h += disp_h + 26.0;
            }
            h
        }
        CachedReadingItem::SynthesizedReferencesHeader => {
            21.0 + ((font_size + 3.5) * 1.3).round()
        }
        CachedReadingItem::ReferenceItem { text, .. } => {
            let ref_sz = (font_size - 2.5).max(12.5);
            let ref_lh = (ref_sz * 1.54).round();
            let ref_w = (effective_text_w - 110.0).max(160.0);
            (estimate_wrapped_lines(text.as_ref(), ref_w, ref_sz) * ref_lh).max(24.0)
        }
    };
    (base + gap_below).max(12.0)
}

fn build_reading_doc_model(
    title: &str,
    doc: Option<&PdfDocumentData>,
    figures: &[ReadingFigureAsset],
    page_links: &[Vec<PdfLinkHit>],
    layout_cache: &SharedPageLayoutCache,
) -> ReadingDocModel {
    let (mut blocks, has_two_col) = doc
        .map(|d| build_provenanced_blocks_cached(d, layout_cache))
        .unwrap_or_else(|| (Vec::new(), false));
    if let Some(unread) = doc.and_then(PdfDocumentData::unread_pages) {
        let text = zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderReadingViewUnreadPages,
            &[
                ("first", zn_i18n::Arg::Int(unread.start as i64 + 1)),
                ("last", zn_i18n::Arg::Int(unread.end as i64)),
            ],
        );
        blocks.push(ProvenancedBlock {
            block: ReflowBlock::Paragraph {
                page_index: unread.start,
                text: text.to_string(),
                inline_citations: Vec::new(),
            },
            runs: Vec::new(),
            y_top: 0.0,
            y_bottom: 1.0,
            flow: None,
            cells: Vec::new(),
        });
    }
    let link_candidates = doc
        .map(|d| build_reading_link_candidates(d, page_links))
        .unwrap_or_default();
    let page_count = doc.map_or(0, PdfDocumentData::page_count);

    // Build lookups for inline figure mentions and author-year citation resolution.
    let mut figure_page_lookup: HashMap<String, usize> = HashMap::new();
    for asset in figures {
        figure_page_lookup.insert(figure_asset_key(asset), asset.page_index);
    }
    let mut ref_lookup: Vec<(usize, String)> = Vec::new();
    for pb in &blocks {
        match &pb.block {
            ReflowBlock::FigureCallout {
                page_index, label, ..
            } => {
                if let Some(k) = canonical_figure_key(label) {
                    figure_page_lookup.entry(k).or_insert(*page_index);
                }
            }
            ReflowBlock::Table {
                page_index,
                label: Some(label),
                ..
            } => {
                if let Some(k) = canonical_figure_key(label) {
                    figure_page_lookup.entry(k).or_insert(*page_index);
                }
            }
            ReflowBlock::ReferenceListItem { index, text, .. } => {
                ref_lookup.push((*index, text.to_ascii_lowercase()));
            }
            _ => {}
        }
    }

    let meta_text = zn_ui_theme::tr_plural(
        if has_two_col {
            zn_i18n::MsgId::ReaderReadingViewHeader2Col
        } else {
            zn_i18n::MsgId::ReaderReadingViewHeader
        },
        page_count as u64,
        &[("count", zn_i18n::Arg::Int(page_count as i64))],
    )
    .to_string();
    let (display_title, title_rtl) = format_bidi_display(title);

    let mut render_items = interleave_unmatched_figures_provenanced(blocks, figures);

    // Avoid duplicating the document title banner when page 1 starts with the same title lines.
    let norm_title = normalize_outline_title(title);
    if norm_title.len() >= 12 {
        let mut skip_leading = 0usize;
        for item in &render_items {
            if let ProvenancedRenderItem::Block(ProvenancedBlock {
                block:
                    ReflowBlock::Heading {
                        page_index: 0,
                        text,
                        ..
                    },
                ..
            }) = item
            {
                let norm_h = normalize_outline_title(text);
                if norm_h.len() >= 6 && norm_title.contains(&norm_h) {
                    skip_leading += 1;
                    continue;
                }
            }
            break;
        }
        if skip_leading > 0 {
            render_items.drain(..skip_leading);
        }
    }

    let mut items: Vec<CachedReadingItem> = Vec::with_capacity(render_items.len() + 2);
    let mut item_page_bounds: Vec<Option<(usize, f32, f32)>> =
        Vec::with_capacity(render_items.len() + 2);
    let mut span_sources: Vec<SpanSourceRef> = Vec::new();
    let mut span_provenance: Vec<Vec<WordByteRun>> = Vec::new();
    let mut word_to_span: HashMap<(u32, u32), (u32, u32, u32)> = HashMap::new();
    let mut anchors: Vec<ReadingBlockAnchor> = Vec::with_capacity(render_items.len() + 2);
    let mut block_texts: Vec<String> = Vec::with_capacity(render_items.len() + 2);
    let mut ref_index_to_item_idx: HashMap<usize, usize> = HashMap::new();

    items.push(CachedReadingItem::TitleHeader {
        meta_text,
        display_title,
        title_rtl,
    });
    item_page_bounds.push(None);
    anchors.push(ReadingBlockAnchor {
        child_index: 0,
        page_index: 0,
        heading: Some(title.to_owned()),
    });
    block_texts.push(norm_title);

    if render_items.is_empty() {
        items.push(CachedReadingItem::EmptyNotice);
        item_page_bounds.push(None);
    } else {
        let mut references_section_started = false;
        let mut used_assets: HashSet<usize> = HashSet::new();

        for (item_idx, item) in render_items.into_iter().enumerate() {
            match item {
                ProvenancedRenderItem::InjectedAsset(asset) => {
                    let child_index = items.len();
                    anchors.push(ReadingBlockAnchor {
                        child_index,
                        page_index: asset.page_index,
                        heading: None,
                    });
                    block_texts.push(normalize_outline_title(&format!(
                        "{} {}",
                        asset.label, asset.caption
                    )));
                    let trimmed_caption = asset.caption.trim().to_owned();
                    let caption_span_slot = if trimmed_caption.is_empty() {
                        None
                    } else {
                        let slot = span_sources.len();
                        span_sources.push(SpanSourceRef {
                            item_vec_idx: child_index,
                            page_index: asset.page_index,
                            kind: SpanSourceKind::FigureCaption,
                        });
                        span_provenance.push(Vec::new());
                        Some(slot)
                    };
                    items.push(CachedReadingItem::Figure {
                        item_idx,
                        page_index: asset.page_index,
                        label: asset.label.clone(),
                        caption: SharedString::from(trimmed_caption),
                        image: asset.image.clone(),
                        caption_span_slot,
                    });
                    item_page_bounds.push(None);
                }
                ProvenancedRenderItem::Block(pb) => {
                    let pb_runs = pb.runs;
                    let pb_y_top = pb.y_top;
                    let pb_y_bottom = pb.y_bottom;
                    match pb.block {
                        ReflowBlock::Heading {
                            page_index,
                            level,
                            text,
                        } => {
                            let child_index = items.len();
                            let is_refs = is_references_heading(&text);
                            if is_refs {
                                references_section_started = true;
                            }
                            anchors.push(ReadingBlockAnchor {
                                child_index,
                                page_index,
                                heading: Some(text.clone()),
                            });
                            block_texts.push(normalize_outline_title(&text));
                            let (display_text, rtl) = format_bidi_display(&text);
                            items.push(CachedReadingItem::Heading {
                                level,
                                display_text,
                                rtl,
                                is_references: is_refs,
                            });
                            item_page_bounds.push(Some((page_index, pb_y_top, pb_y_bottom)));
                        }
                        ReflowBlock::Paragraph {
                            page_index,
                            text,
                            inline_citations: _,
                        } => {
                            let child_index = items.len();
                            anchors.push(ReadingBlockAnchor {
                                child_index,
                                page_index,
                                heading: None,
                            });
                            block_texts.push(normalize_outline_title(&text));
                            let span_slot = span_sources.len();
                            span_sources.push(SpanSourceRef {
                                item_vec_idx: child_index,
                                page_index,
                                kind: SpanSourceKind::Paragraph,
                            });
                            for run in &pb_runs {
                                word_to_span
                                    .entry((run.page_index, run.word_index))
                                    .or_insert((span_slot as u32, run.byte_start, run.byte_end));
                            }
                            span_provenance.push(pb_runs);
                            items.push(CachedReadingItem::Paragraph {
                                item_idx,
                                text: SharedString::from(text),
                                span_slot,
                            });
                            item_page_bounds.push(Some((page_index, pb_y_top, pb_y_bottom)));
                        }
                        ReflowBlock::FigureCallout {
                            page_index,
                            label,
                            caption,
                        } => {
                            let child_index = items.len();
                            anchors.push(ReadingBlockAnchor {
                                child_index,
                                page_index,
                                heading: None,
                            });
                            block_texts.push(normalize_outline_title(&format!("{label} {caption}")));
                            let kind = if label.to_ascii_lowercase().starts_with("table") {
                                "table"
                            } else {
                                "figure"
                            };
                            let matched_img = match_figure_asset_index(
                                Some(&label),
                                Some(kind),
                                page_index,
                                figures,
                                &used_assets,
                            )
                            .and_then(|idx| {
                                used_assets.insert(idx);
                                figures.get(idx)
                            });
                            let (effective_caption, effective_runs) = if caption.trim().is_empty() {
                                (
                                    matched_img
                                        .map(|a| a.caption.trim().to_owned())
                                        .unwrap_or_default(),
                                    Vec::new(),
                                )
                            } else {
                                let lead = caption.len() - caption.trim_start().len();
                                let trimmed = caption.trim();
                                let shifted = shift_and_clip_runs(
                                    &pb_runs,
                                    lead,
                                    lead + trimmed.len(),
                                    trimmed,
                                );
                                (trimmed.to_owned(), shifted)
                            };
                            let caption_span_slot = if effective_caption.is_empty() {
                                None
                            } else {
                                let slot = span_sources.len();
                                span_sources.push(SpanSourceRef {
                                    item_vec_idx: child_index,
                                    page_index,
                                    kind: SpanSourceKind::FigureCaption,
                                });
                                for run in &effective_runs {
                                    word_to_span
                                        .entry((run.page_index, run.word_index))
                                        .or_insert((slot as u32, run.byte_start, run.byte_end));
                                }
                                span_provenance.push(effective_runs);
                                Some(slot)
                            };
                            items.push(CachedReadingItem::Figure {
                                item_idx,
                                page_index,
                                label,
                                caption: SharedString::from(effective_caption),
                                image: matched_img.and_then(|a| a.image.clone()),
                                caption_span_slot,
                            });
                            item_page_bounds.push(Some((page_index, pb_y_top, pb_y_bottom)));
                        }
                        ReflowBlock::Table {
                            page_index,
                            label,
                            caption,
                            headers,
                            rows,
                        } => {
                            let child_index = items.len();
                            anchors.push(ReadingBlockAnchor {
                                child_index,
                                page_index,
                                heading: None,
                            });
                            block_texts.push(normalize_outline_title(&format!(
                                "{} {}",
                                label.as_deref().unwrap_or(""),
                                caption.as_deref().unwrap_or("")
                            )));
                            let matched_asset = match_figure_asset_index(
                                label.as_deref(),
                                Some("table"),
                                page_index,
                                figures,
                                &used_assets,
                            )
                            .and_then(|idx| {
                                used_assets.insert(idx);
                                figures.get(idx)
                            });
                            let eff_label =
                                label.or_else(|| matched_asset.map(|a| a.label.clone()));
                            let eff_caption = caption
                                .or_else(|| matched_asset.map(|a| a.caption.clone()))
                                .filter(|c| !c.trim().is_empty());
                            let display_caption = eff_caption
                                .as_deref()
                                .map(|c| format_bidi_display(c.trim()));
                            let fmt_headers: Vec<(String, bool)> =
                                headers.iter().map(|h| format_bidi_display(h)).collect();
                            let fmt_rows: Vec<Vec<(String, bool)>> = rows
                                .iter()
                                .map(|r| {
                                    (0..headers.len())
                                        .map(|c_idx| {
                                            let cell =
                                                r.get(c_idx).map(String::as_str).unwrap_or("");
                                            format_bidi_display(cell)
                                        })
                                        .collect()
                                })
                                .collect();
                            items.push(CachedReadingItem::Table {
                                item_idx,
                                page_index,
                                label: eff_label,
                                display_caption,
                                headers: fmt_headers,
                                rows: fmt_rows,
                                fallback_image: matched_asset.and_then(|a| a.image.clone()),
                            });
                            item_page_bounds.push(Some((page_index, pb_y_top, pb_y_bottom)));
                        }
                        ReflowBlock::ReferenceListItem {
                            page_index,
                            index,
                            text,
                        } => {
                            if !references_section_started {
                                references_section_started = true;
                                let hdr_idx = items.len();
                                anchors.push(ReadingBlockAnchor {
                                    child_index: hdr_idx,
                                    page_index,
                                    heading: Some("References".to_owned()),
                                });
                                block_texts.push("references".to_owned());
                                items.push(CachedReadingItem::SynthesizedReferencesHeader);
                                item_page_bounds.push(None);
                            }
                            let child_index = items.len();
                            ref_index_to_item_idx.entry(index).or_insert(child_index);
                            anchors.push(ReadingBlockAnchor {
                                child_index,
                                page_index,
                                heading: None,
                            });
                            block_texts.push(normalize_outline_title(&text));
                            let span_slot = span_sources.len();
                            span_sources.push(SpanSourceRef {
                                item_vec_idx: child_index,
                                page_index,
                                kind: SpanSourceKind::Reference,
                            });
                            for run in &pb_runs {
                                word_to_span
                                    .entry((run.page_index, run.word_index))
                                    .or_insert((span_slot as u32, run.byte_start, run.byte_end));
                            }
                            span_provenance.push(pb_runs);
                            items.push(CachedReadingItem::ReferenceItem {
                                item_idx,
                                page_index,
                                ref_index: index,
                                text: SharedString::from(text),
                                span_slot,
                            });
                            item_page_bounds.push(Some((page_index, pb_y_top, pb_y_bottom)));
                        }
                    }
                }
            }
        }
    }

    let mut spans_by_page: HashMap<usize, Vec<usize>> = HashMap::new();
    for (slot, src) in span_sources.iter().enumerate() {
        spans_by_page.entry(src.page_index).or_default().push(slot);
    }

    ReadingDocModel {
        items,
        span_sources,
        span_provenance,
        word_to_span,
        item_page_bounds,
        spans_by_page,
        link_candidates,
        figure_page_lookup,
        ref_lookup,
        anchors,
        block_texts,
        ref_index_to_item_idx,
    }
}

/// Compact Unicode-safe lowercase alphanumeric index for mapping normalized sentence matches
/// back to exact UTF-8 character-boundary byte offsets in a Reading View block's raw text.
struct NormalizedSpanMap {
    norm: String,
    orig_starts: Vec<usize>,
    orig_ends: Vec<usize>,
}

impl NormalizedSpanMap {
    fn new(text: &str) -> Self {
        let mut norm = String::with_capacity(text.len());
        let mut orig_starts = Vec::with_capacity(text.len());
        let mut orig_ends = Vec::with_capacity(text.len());

        for (orig_start, ch) in text.char_indices() {
            if !ch.is_alphanumeric() {
                continue;
            }
            let orig_end = orig_start + ch.len_utf8();
            for lower_ch in ch.to_lowercase() {
                let mut buf = [0u8; 4];
                let encoded = lower_ch.encode_utf8(&mut buf);
                norm.push_str(encoded);
                for _ in 0..encoded.len() {
                    orig_starts.push(orig_start);
                    orig_ends.push(orig_end);
                }
            }
        }

        Self {
            norm,
            orig_starts,
            orig_ends,
        }
    }

    fn map_range(
        &self,
        orig_text: &str,
        norm_start: usize,
        norm_end: usize,
    ) -> Option<Range<usize>> {
        if norm_start >= norm_end || norm_end > self.orig_ends.len() {
            return None;
        }
        let o_start = *self.orig_starts.get(norm_start)?;
        let o_end = *self.orig_ends.get(norm_end - 1)?;
        if o_start < o_end
            && o_end <= orig_text.len()
            && orig_text.is_char_boundary(o_start)
            && orig_text.is_char_boundary(o_end)
        {
            Some(o_start..o_end)
        } else {
            None
        }
    }
}

fn normalize_alnum(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn take_prefix_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn take_suffix_chars(s: &str, max_chars: usize) -> &str {
    let count = s.chars().count();
    if count <= max_chars {
        return s;
    }
    match s.char_indices().nth(count - max_chars) {
        Some((idx, _)) => &s[idx..],
        None => s,
    }
}

fn is_word_start_boundary(text: &str, byte_pos: usize) -> bool {
    if byte_pos == 0 {
        return true;
    }
    text.get(..byte_pos)
        .and_then(|prefix| prefix.chars().next_back())
        .is_none_or(|c| !c.is_alphanumeric())
}

fn is_word_end_boundary(text: &str, byte_pos: usize) -> bool {
    if byte_pos >= text.len() {
        return true;
    }
    text.get(byte_pos..)
        .and_then(|suffix| suffix.chars().next())
        .is_none_or(|c| !c.is_alphanumeric())
}

fn extend_punctuation_bounds(
    orig_text: &str,
    range: Range<usize>,
    sentence_text: &str,
) -> Range<usize> {
    let mut start = range.start;
    let mut end = range.end;
    let trimmed = sentence_text.trim();

    if start > 0
        && let Some(first_sent_ch) = trimmed.chars().next()
        && !first_sent_ch.is_alphanumeric()
        && let Some(prev_ch) = orig_text.get(..start).and_then(|p| p.chars().next_back())
        && prev_ch == first_sent_ch
    {
        start -= prev_ch.len_utf8();
    }

    let sent_tail: String = match trimmed.rfind(char::is_alphanumeric) {
        Some(last_idx) => {
            let after = last_idx + trimmed[last_idx..].chars().next().map_or(0, char::len_utf8);
            trimmed[after..]
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        }
        None => String::new(),
    };
    if !sent_tail.is_empty()
        && let Some(rest) = orig_text.get(end..)
    {
        let mut tail_chars = sent_tail.chars().peekable();
        let mut consumed = 0usize;
        for ch in rest.chars() {
            if ch.is_alphanumeric() || ch.is_whitespace() || consumed >= 4 {
                break;
            }
            if tail_chars.peek().copied() == Some(ch) {
                tail_chars.next();
                end += ch.len_utf8();
                consumed += 1;
            } else if matches!(
                ch,
                '.' | '!'
                    | '?'
                    | '\u{2026}'
                    | '\u{3002}'
                    | '\u{FF01}'
                    | '\u{FF1F}'
                    | '\u{061F}'
                    | ')'
                    | ']'
                    | '"'
                    | '\''
                    | '\u{201D}'
                    | '\u{2019}'
            ) && tail_chars.peek().is_some()
            {
                tail_chars.next();
                end += ch.len_utf8();
                consumed += 1;
            } else {
                break;
            }
        }
    }

    if start < end
        && end <= orig_text.len()
        && orig_text.is_char_boundary(start)
        && orig_text.is_char_boundary(end)
    {
        start..end
    } else {
        range
    }
}

fn span_source_text<'a>(model: &'a ReadingDocModel, src: &SpanSourceRef) -> &'a str {
    match (model.items.get(src.item_vec_idx), src.kind) {
        (Some(CachedReadingItem::Paragraph { text, .. }), SpanSourceKind::Paragraph) => {
            text.as_ref()
        }
        (Some(CachedReadingItem::Figure { caption, .. }), SpanSourceKind::FigureCaption) => {
            caption.as_ref()
        }
        (Some(CachedReadingItem::ReferenceItem { text, .. }), SpanSourceKind::Reference) => {
            text.as_ref()
        }
        _ => "",
    }
}

fn find_norm_occurrence(
    map: &NormalizedSpanMap,
    block_text: &str,
    needle: &str,
    require_word_boundary: bool,
) -> Option<(u8, usize, usize, Range<usize>)> {
    let mut best: Option<(u8, usize, usize, Range<usize>)> = None;
    let mut search_from = 0usize;
    while search_from < map.norm.len() {
        let Some(rel) = map.norm[search_from..].find(needle) else {
            break;
        };
        let f_start = search_from + rel;
        let f_end = f_start + needle.len();
        if let Some(raw_range) = map.map_range(block_text, f_start, f_end) {
            let wb_start = is_word_start_boundary(block_text, raw_range.start);
            let wb_end = is_word_end_boundary(block_text, raw_range.end);
            let tier = if wb_start && wb_end { 0u8 } else { 1u8 };
            if (!require_word_boundary || tier == 0)
                && best.as_ref().is_none_or(|(t, _, _, _)| tier < *t)
            {
                best = Some((tier, f_start, f_end, raw_range));
                if tier == 0 {
                    break;
                }
            }
        }
        search_from = f_start + 1;
        while search_from < map.norm.len() && !map.norm.is_char_boundary(search_from) {
            search_from += 1;
        }
    }
    best
}

fn match_sentence_in_block(
    block_text: &str,
    sentence_text: &str,
    sent_norm: &str,
    sent_char_len: usize,
) -> Option<(u8, usize, Range<usize>)> {
    let map = NormalizedSpanMap::new(block_text);
    if map.norm.is_empty() {
        return None;
    }

    // Tier 0 / 1: full normalized sentence match (preferring word boundaries).
    if let Some((tier, _, _, raw_range)) =
        find_norm_occurrence(&map, block_text, sent_norm, sent_char_len < 5)
    {
        let extended = extend_punctuation_bounds(block_text, raw_range, sentence_text);
        return Some((tier, sent_norm.len(), extended));
    }

    // Tier 2: prefix + suffix anchor match for sentences with minor mid-sentence differences
    // (e.g. inline citation markers or equation tokens normalized differently by reflow).
    if sent_char_len >= 20 {
        let prefix = take_prefix_chars(sent_norm, (sent_char_len / 3).clamp(12, 36));
        let suffix = take_suffix_chars(sent_norm, (sent_char_len / 3).clamp(12, 32));
        if let Some((_, p_start, _, _)) = find_norm_occurrence(&map, block_text, prefix, false) {
            let max_span = sent_norm.len().saturating_mul(2).saturating_add(64);
            let search_end = (p_start + max_span).min(map.norm.len());
            let mut end_bound = search_end;
            while end_bound > p_start && !map.norm.is_char_boundary(end_bound) {
                end_bound -= 1;
            }
            if let Some(rel_s) = map.norm[p_start..end_bound].find(suffix) {
                let s_end = p_start + rel_s + suffix.len();
                if let Some(raw_range) = map.map_range(block_text, p_start, s_end) {
                    let extended = extend_punctuation_bounds(block_text, raw_range, sentence_text);
                    return Some((2, s_end - p_start, extended));
                }
            }
        }
    }

    // Tier 3: prefix-only or suffix-only anchor match (e.g. sentence split across blocks).
    if sent_char_len >= 16 {
        let anchor_chars = (sent_char_len / 2).clamp(14, 48);
        let prefix = take_prefix_chars(sent_norm, anchor_chars);
        if let Some((_, _, _, raw_range)) = find_norm_occurrence(&map, block_text, prefix, true) {
            return Some((3, prefix.len(), raw_range));
        }
        let suffix = take_suffix_chars(sent_norm, anchor_chars);
        if let Some((_, _, _, raw_range)) = find_norm_occurrence(&map, block_text, suffix, true) {
            let extended = extend_punctuation_bounds(block_text, raw_range, sentence_text);
            return Some((3, suffix.len(), extended));
        }
    }

    None
}

/// Find the best matching Reading View text span for `sentence_text` on `page_index` (or
/// adjacent pages `page_index ± 1` when a paragraph spans a page break).
///
/// Returns `(child_index, span_slot, byte_range)` where `byte_range` is guaranteed to lie on
/// valid UTF-8 character boundaries of that span's raw text. Complexity is O(blocks on `page_index ± 1`).
pub fn find_reading_view_sentence_match(
    cache: &ReadingViewCache,
    page_index: usize,
    sentence_text: &str,
) -> Option<(usize, usize, Range<usize>)> {
    let model = cache.tier_a.as_ref()?;
    let sent_norm = normalize_alnum(sentence_text);
    let sent_char_len = sent_norm.chars().count();
    if sent_char_len == 0 {
        return None;
    }

    let mut pages_to_check = [None; 3];
    let mut page_count = 0usize;
    pages_to_check[page_count] = Some((page_index, 0usize));
    page_count += 1;
    if let Some(prev) = page_index.checked_sub(1) {
        pages_to_check[page_count] = Some((prev, 1usize));
        page_count += 1;
    }
    if let Some(next) = page_index.checked_add(1) {
        pages_to_check[page_count] = Some((next, 1usize));
        page_count += 1;
    }

    let mut best: Option<((u8, usize, usize, usize), (usize, usize, Range<usize>))> = None;

    for &(cand_page, page_dist) in pages_to_check[..page_count].iter().flatten() {
        let Some(slots) = model.spans_by_page.get(&cand_page) else {
            continue;
        };
        for &span_slot in slots {
            let Some(src) = model.span_sources.get(span_slot) else {
                continue;
            };
            let raw_text = span_source_text(model, src);
            if raw_text.is_empty() {
                continue;
            }
            if let Some((tier, matched_len, range)) =
                match_sentence_in_block(raw_text, sentence_text, &sent_norm, sent_char_len)
            {
                let key = (tier, page_dist, usize::MAX - matched_len, span_slot);
                if best.as_ref().is_none_or(|(b_key, _)| key < *b_key) {
                    best = Some((key, (src.item_vec_idx, span_slot, range)));
                }
            }
        }
        if page_dist == 0 && best.as_ref().is_some_and(|(k, _)| k.0 == 0) {
            break;
        }
    }

    best.map(|(_, result)| result)
}

impl ReadingViewCache {
    fn ensure_tier_a(
        &mut self,
        title: &str,
        doc: Option<&PdfDocumentData>,
        figures: &[ReadingFigureAsset],
        page_links: &[Vec<PdfLinkHit>],
    ) {
        let doc_ptr = doc.map_or(0, |d| d as *const PdfDocumentData as usize);
        let key = build_tier_a_key(doc_ptr, title, doc, figures, page_links);
        if self.tier_a_key.as_ref() == Some(&key) && self.tier_a.is_some() {
            return;
        }
        if self.tier_a_key.as_ref().map(|k| k.doc_ptr) != Some(doc_ptr) {
            self.layout_cache.clear();
        }
        self.tier_a = Some(build_reading_doc_model(
            title,
            doc,
            figures,
            page_links,
            &self.layout_cache,
        ));
        self.tier_a_key = Some(key);
        self.tier_a_gen = self.tier_a_gen.wrapping_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_tier_b(
        &mut self,
        doc: Option<&PdfDocumentData>,
        annotations: &[ReaderAnnotation],
        find_query: &str,
        appearance: PageAppearance,
        cite_color: Hsla,
        fig_color: Hsla,
        fallback_ann_color: Hsla,
    ) {
        let (annotations_len, annotations_fingerprint) = fingerprint_annotations(annotations);
        let key = TierBKey {
            tier_a_gen: self.tier_a_gen,
            annotations_len,
            annotations_fingerprint,
            find_query: find_query.to_owned(),
            appearance,
            accent_bits: hsla_bits(cite_color),
            fig_teal_bits: hsla_bits(fig_color),
            fallback_ann_bits: hsla_bits(fallback_ann_color),
        };
        if self.tier_b_key.as_ref() == Some(&key) {
            return;
        }
        let Some(model) = self.tier_a.as_ref() else {
            self.tier_b_spans.clear();
            self.tier_b_key = Some(key);
            return;
        };

        // 1. Geometric annotation provenance: for annotations with PDF rects, map covered words
        //    directly through `model.word_to_span` to exact Reading View byte spans (avoids false
        //    duplicate-phrase highlights and works on hyphenated or rect-only `text: None` annotations).
        let mut geo_spans_by_slot: HashMap<usize, Vec<(Range<usize>, Hsla, bool)>> = HashMap::new();
        let mut fallback_anns_by_page: HashMap<usize, Vec<&ReaderAnnotation>> = HashMap::new();
        const RECT_TOL: f32 = 0.002;

        for ann in annotations {
            let color = parse_hex_color(&ann.color).unwrap_or(fallback_ann_color);
            let is_underline = ann.annotation_type.eq_ignore_ascii_case("underline");
            let mut matched_geo = false;

            if !ann.rects.is_empty()
                && let Some(page_words) = doc.map(|d| d.words(ann.page_index))
            {
                let mut per_slot: HashMap<usize, Vec<Range<usize>>> = HashMap::new();
                for (w_idx, w) in page_words.iter().enumerate() {
                    if !w.x.is_finite()
                        || !w.y.is_finite()
                        || !w.w.is_finite()
                        || !w.h.is_finite()
                    {
                        continue;
                    }
                    let cx = w.x + w.w * 0.5;
                    let cy = w.y + w.h * 0.5;
                    let inside = ann.rects.iter().any(|r| {
                        cx >= r.x - RECT_TOL
                            && cx <= r.x + r.w + RECT_TOL
                            && cy >= r.y - RECT_TOL
                            && cy <= r.y + r.h + RECT_TOL
                    });
                    if inside
                        && let Some(&(slot, bs, be)) =
                            model.word_to_span.get(&(ann.page_index as u32, w_idx as u32))
                    {
                        let s = bs as usize;
                        let e = be as usize;
                        if s < e {
                            per_slot.entry(slot as usize).or_default().push(s..e);
                        }
                    }
                }

                for (slot, mut ranges) in per_slot {
                    let Some(src) = model.span_sources.get(slot) else {
                        continue;
                    };
                    let raw_text = span_source_text(model, src);
                    if raw_text.is_empty() {
                        continue;
                    }
                    ranges.sort_by_key(|r| (r.start, r.end));
                    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
                    for r in ranges {
                        let s = snap_to_char_boundary(raw_text, r.start);
                        let e = snap_to_char_boundary(raw_text, r.end);
                        if s >= e {
                            continue;
                        }
                        if let Some(last) = merged.last_mut() {
                            let gap_ok = if s <= last.end {
                                true
                            } else if s - last.end <= 3 {
                                raw_text
                                    .get(last.end..s)
                                    .is_some_and(|gap| !gap.chars().any(char::is_alphanumeric))
                            } else {
                                false
                            };
                            if gap_ok {
                                last.end = last.end.max(e);
                                continue;
                            }
                        }
                        merged.push(s..e);
                    }
                    if !merged.is_empty() {
                        matched_geo = true;
                        let entry = geo_spans_by_slot.entry(slot).or_default();
                        for r in merged {
                            entry.push((r, color, is_underline));
                        }
                    }
                }
            }

            // Fall back to text-based matching ONLY when `ann.rects` is empty or geometric
            // provenance matched zero words.
            if !matched_geo
                && ann
                    .text
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| s.len() >= 3)
            {
                fallback_anns_by_page
                    .entry(ann.page_index)
                    .or_default()
                    .push(ann);
            }
        }

        let mut spans = Vec::with_capacity(model.span_sources.len());
        for (slot_idx, src) in model.span_sources.iter().enumerate() {
            let text = span_source_text(model, src);
            let geo_spans = geo_spans_by_slot
                .get(&slot_idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let cur_page_anns = fallback_anns_by_page
                .get(&src.page_index)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let next_page_anns = fallback_anns_by_page
                .get(&(src.page_index + 1))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let layout = build_inline_text_spans_iter(
                text,
                src.page_index,
                find_query,
                geo_spans,
                cur_page_anns.iter().chain(next_page_anns.iter()).copied(),
                &model.figure_page_lookup,
                &model.ref_lookup,
                &model.link_candidates,
                cite_color,
                fig_color,
                fallback_ann_color,
                appearance,
            );
            spans.push(layout);
        }

        self.tier_b_spans = spans;
        self.tier_b_key = Some(key);
        self.tier_b_gen = self.tier_b_gen.wrapping_add(1);
    }

    pub(crate) fn reset_translation_layout(&mut self) {
        self.layout_key = None;
    }

    fn ensure_layout(
        &mut self,
        options: &ReadingViewOptions,
        pane_width: f32,
        theme_scale: f32,
    ) {
        let font_size = options.clamped_font_size();
        let col_max_width = options.clamped_max_width();
        let full_width = options.is_full_width();
        let effective_text_w = if full_width {
            (pane_width - 96.0).max(240.0)
        } else {
            (pane_width - 96.0).clamp(240.0, col_max_width)
        };
        let pane_width_bucket = (effective_text_w / 24.0).round().max(1.0) as u32;
        let key = LayoutKey {
            tier_a_gen: self.tier_a_gen,
            font_family: options.font_family.clone(),
            font_size_bits: font_size.to_bits(),
            col_max_width_bits: col_max_width.to_bits(),
            full_width,
            pane_width_bucket,
            theme_scale_bits: theme_scale.to_bits(),
        };
        if self.layout_key.as_ref() == Some(&key) {
            return;
        }
        let line_height = (font_size * 1.68).round();
        self.layout_gen = self.layout_gen.wrapping_add(1);
        let mut store = self.heights.borrow_mut();
        store.layout_gen = self.layout_gen;
        store.item_heights.clear();
        store.measured.clear();
        store.notes_measured_count = 0;
        if let Some(model) = self.tier_a.as_ref() {
            store.item_heights.reserve(model.items.len());
            store.measured.resize(model.items.len(), false);
            for (idx, item) in model.items.iter().enumerate() {
                let gap = item_gap_below(&model.items, idx);
                let est = estimate_item_height(
                    item,
                    gap,
                    effective_text_w,
                    col_max_width,
                    font_size,
                    line_height,
                    theme_scale,
                );
                store.item_heights.push(est);
            }
        }
        store.height_index = crate::reading_slice::BlockHeightIndex::from_heights(
            store.item_heights.clone(),
            0.0,
            ARTICLE_PAD_TOP,
        );
        self.layout_key = Some(key);
    }
}

/// Render the continuous full-width Quiet Paper scholarly Reading View with sticky typography bar,
/// multi-column reflowed prose, true inline clickable citations & figure/table mentions,
/// inline cropped figures, publication-grade tables, search highlights, and annotation highlights.
#[allow(clippy::too_many_arguments)]
pub fn render_reading_view(
    title: &str,
    doc: Option<&PdfDocumentData>,
    annotations: &[ReaderAnnotation],
    figures: &[ReadingFigureAsset],
    page_links: &[Vec<PdfLinkHit>],
    find_query: &str,
    appearance: PageAppearance,
    current_page: usize,
    options: &ReadingViewOptions,
    theme: &ThemeTokens,
    scroll_handle: &ScrollHandle,
    overlay: ReadingOverlay<'_>,
    on_action: impl Fn(ReadingViewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let mut local_cache = ReadingViewCache::default();
    render_reading_view_cached(
        title,
        doc,
        annotations,
        figures,
        page_links,
        find_query,
        appearance,
        current_page,
        options,
        theme,
        scroll_handle,
        options.clamped_max_width() + 96.0,
        &mut local_cache,
        false,
        overlay,
        None,
        None,
        None,
        on_action,
    )
}

/// Instant static skeleton rendered while Tier-A document reflow completes off the UI thread.
fn render_reading_view_skeleton_surface(
    typography_bar: Div,
    paper_bg: Hsla,
    rule_color: Hsla,
    max_width: f32,
    full_width: bool,
    theme: &ThemeTokens,
) -> Div {
    let mut column = div()
        .flex()
        .flex_col()
        .w_full()
        .when(!full_width, |d| d.max_w(px(max_width + 96.0)))
        .px(px(48.))
        .pt(px(ARTICLE_PAD_TOP))
        .pb(px(72.))
        .gap(px(22.))
        .child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(10.))
                .pb(px(20.))
                .border_b_1()
                .border_color(rule_color)
                .child(zn_ui_theme::skeleton::bar(140.0, 11.0, theme))
                .child(zn_ui_theme::skeleton::bar(380.0, 26.0, theme)),
        );
    for lines in [4usize, 5, 4, 5, 3] {
        column = column.child(zn_ui_theme::skeleton::paragraph_block(lines, theme));
    }

    div()
        .relative()
        .flex()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .bg(paper_bg)
        .child(typography_bar)
        .child(
            div()
                .id("reader-reading-canvas")
                .flex()
                .flex_1()
                .flex_col()
                .w_full()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .bg(paper_bg)
                .items_center()
                .child(column),
        )
}

/// Measure mounted virtualized items after layout, update cached item heights and mounted
/// reference bounds, refine offscreen jumps to exact measured positions, and compensate scroll
/// offset when newly mounted items above the viewport differ from their height estimate.
#[allow(clippy::too_many_arguments)]
fn attach_virtualized_reading_nav_bounds(
    article: Div,
    slice: VisibleSlice,
    has_top_spacer: bool,
    has_bottom_spacer: bool,
    has_notes_block: bool,
    annotations_len: usize,
    mounted_refs: Vec<(usize, usize)>,
    expected_layout_gen: u64,
    heights: &Rc<RefCell<ReadingHeightStore>>,
    owner: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll_handle: &ScrollHandle,
    is_big_jump: bool,
    scroll_adjust_scheduled: &Rc<Cell<bool>>,
) -> Div {
    let heights = Rc::clone(heights);
    let owner = Rc::clone(owner);
    let scroll_handle = scroll_handle.clone();
    let scroll_adjust_scheduled = Rc::clone(scroll_adjust_scheduled);
    let item_offset = usize::from(has_top_spacer);

    article.on_children_prepainted(move |bounds, window, _| {
        // Record fresh window bounds for every currently mounted reference row.
        {
            let mut ref_map = owner.borrow_mut();
            ref_map.clear();
            for &(rel_idx, ref_index) in &mounted_refs {
                if let Some(&b) = bounds.get(item_offset + rel_idx) {
                    ref_map.insert(ref_index, b);
                }
            }
        }

        let cur_scroll_y = (-f32::from(scroll_handle.offset().y)).max(0.0);
        let mut heights_changed = false;
        let mut above_viewport_delta = 0.0f32;
        let updated_tops = {
            let mut store = heights.borrow_mut();
            if store.layout_gen != expected_layout_gen {
                return;
            }
            let mut height_updates: Vec<(usize, f32)> = Vec::new();
            let mut old_prefix_top = ARTICLE_PAD_TOP + slice.top_spacer;
            for (rel_idx, item_idx) in (slice.start..slice.end).enumerate() {
                let Some(&b) = bounds.get(item_offset + rel_idx) else {
                    break;
                };
                if item_idx >= store.item_heights.len() {
                    break;
                }
                let old_h = store.item_heights[item_idx];
                let old_bottom = old_prefix_top + old_h;
                old_prefix_top = old_bottom;

                let measured_h = f32::from(b.size.height);
                if !measured_h.is_finite() || measured_h <= 0.0 {
                    continue;
                }
                let was_measured = store.measured[item_idx];
                let delta = measured_h - old_h;
                let threshold = if was_measured { 1.0 } else { 0.5 };
                if !was_measured || delta.abs() > threshold {
                    store.item_heights[item_idx] = measured_h;
                    store.measured[item_idx] = true;
                    height_updates.push((item_idx, measured_h));
                    heights_changed = true;
                    if cur_scroll_y > 1.0 && old_bottom <= cur_scroll_y + 1.0 {
                        above_viewport_delta += delta;
                    }
                }
            }

            if !height_updates.is_empty() {
                store.height_index.update_measured_heights(&height_updates, 0.0);
            }

            if has_notes_block {
                let notes_idx = item_offset + (slice.end - slice.start) + usize::from(has_bottom_spacer);
                if let Some(&nb) = bounds.get(notes_idx) {
                    let nh = f32::from(nb.size.height);
                    if nh.is_finite() && nh > 0.0 {
                        store.notes_height = nh;
                        store.notes_measured_count = annotations_len;
                    }
                }
            }

            heights_changed.then(|| store.height_index.child_tops())
        };

        let article_origin_y = bounds
            .first()
            .map(|b| f32::from(b.origin.y) - ARTICLE_PAD_TOP)
            .unwrap_or(0.0);

        let (needs_jump_refresh, needs_next_frame) = with_reading_nav_slot(&owner, |slot| {
            if let Some(tops) = updated_tops {
                slot.child_tops = tops;
            }

            if let Some((target_idx, attempts, top_margin, intra_frac)) =
                slot.pending_refine_item.take()
            {
                let max_y = f32::from(scroll_handle.max_offset().y);
                if (slice.start..slice.end).contains(&target_idx) {
                    let rel_idx = target_idx - slice.start;
                    if let Some(&b) = bounds.get(item_offset + rel_idx) {
                        let exact_top = (f32::from(b.origin.y) - article_origin_y).max(0.0);
                        let exact_h = f32::from(b.size.height).max(0.0);
                        let refined_y = reading_scroll_offset_for_anchor(
                            target_idx,
                            exact_top,
                            exact_h,
                            intra_frac,
                            top_margin,
                            (max_y > 0.0).then_some(max_y),
                        );
                        if (refined_y - cur_scroll_y).abs() > 2.0 {
                            let off = scroll_handle.offset();
                            scroll_handle.set_offset(gpui::point(off.x, px(-refined_y)));
                            return (true, false);
                        }
                    }
                    return (false, false);
                } else if attempts < 3
                    && let Some(&top) = slot.child_tops.get(target_idx)
                {
                    let est_h = estimated_child_height(&slot.child_tops, target_idx);
                    let target_y = reading_scroll_offset_for_anchor(
                        target_idx,
                        top,
                        est_h,
                        intra_frac,
                        top_margin,
                        (max_y > 0.0).then_some(max_y),
                    );
                    let off = scroll_handle.offset();
                    scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
                    slot.pending_refine_item =
                        Some((target_idx, attempts + 1, top_margin, intra_frac));
                    return (true, false);
                }
                return (false, false);
            }

            if above_viewport_delta.abs() > 2.0
                && slot.pending_jump.is_none()
                && slot.pending_ref_jump.is_none()
                && slot.pending_child_jump.is_none()
            {
                let off = scroll_handle.offset();
                let max_y = f32::from(scroll_handle.max_offset().y).max(0.0);
                let upper = if max_y > 0.0 {
                    max_y + above_viewport_delta.max(0.0)
                } else {
                    f32::MAX
                };
                let adjusted_y = (cur_scroll_y + above_viewport_delta).clamp(0.0, upper);
                if (adjusted_y - cur_scroll_y).abs() > 2.0 {
                    scroll_handle.set_offset(gpui::point(off.x, px(-adjusted_y)));
                    return (false, true);
                }
            }
            (false, false)
        });

        if needs_jump_refresh {
            window.refresh();
        } else if is_big_jump {
            // Fill overscan smoothly on the next frame after a viewport-first jump mount.
            window.request_animation_frame();
        } else if needs_next_frame && !scroll_adjust_scheduled.replace(true) {
            let flag = Rc::clone(&scroll_adjust_scheduled);
            let view_id = window.current_view();
            window.on_next_frame(move |_window, cx| {
                flag.set(false);
                cx.notify(view_id);
            });
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn render_inline_figure_block(
    item_idx: usize,
    page_index: usize,
    label: &str,
    caption: &SharedString,
    image: Option<&Arc<RenderImage>>,
    caption_span: Option<(usize, &InlineSpanLayout)>,
    active_hover_slot: &Rc<Cell<Option<usize>>>,
    body_font: &SharedString,
    font_size: f32,
    col_max_width: f32,
    ink: Hsla,
    muted_ink: Hsla,
    rule_color: Hsla,
    figure_frame_bg: Hsla,
    hover_bg: Hsla,
    cite_color: Hsla,
    fig_color: Hsla,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
    select: &SelectionPaint<'_>,
    ai_chat_enabled: bool,
) -> Div {
    let is_table = label.to_ascii_lowercase().starts_with("table");
    let icon_name = if is_table { "table" } else { "image" };
    let jump_cb = Rc::clone(dispatch);
    let caption_size = (font_size - 2.0).max(12.5);
    let caption_lh = (caption_size * 1.55).round();

    let mut block = div()
        .flex()
        .flex_col()
        .w_full()
        .my(px(6.))
        .gap(px(10.));

    if let Some(render_img) = image {
        let zoom_cb = Rc::clone(dispatch);
        let zoom_label = label.to_owned();
        let (disp_w, disp_h) = figure_inline_display_size(render_img, col_max_width, font_size);
        block = block.child(
            div()
                .id(SharedString::from(format!("reading-fig-zoom-{item_idx}")))
                .flex()
                .flex_col()
                .w_full()
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(rule_color)
                .bg(figure_frame_bg)
                .p(px(12.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                // Enlarge in place; never leaves Reading View.
                .on_click(move |_, window, cx| {
                    zoom_cb(
                        ReadingViewAction::OpenFigure {
                            label: zoom_label.clone(),
                            page_index,
                        },
                        window,
                        cx,
                    );
                })
                .child(
                    img(render_img.clone())
                        .w_full()
                        .max_w(px(disp_w))
                        .h(px(disp_h))
                        .object_fit(ObjectFit::Contain),
                ),
        );
    }

    let mut meta = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(4.))
        .when(image.is_none(), |d| {
            d.p(px(14.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(rule_color)
                .bg(figure_frame_bg)
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(icon_name, 13.5, fig_color))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .line_height(px((12.5 * theme.scale * 1.4).round()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ink)
                                .child(label.to_owned()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .when(image.is_some(), |d| {
                            let enlarge_cb = Rc::clone(dispatch);
                            let enlarge_label = label.to_owned();
                            d.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "reading-fig-enlarge-{item_idx}"
                                    )))
                                    .debug_selector(move || {
                                        format!("reading-fig-enlarge-{item_idx}")
                                    })
                                    .flex()
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        enlarge_cb(
                                            ReadingViewAction::OpenFigure {
                                                label: enlarge_label.clone(),
                                                page_index,
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .text_size(px(11. * theme.scale))
                                    .line_height(px((11. * theme.scale * 1.4).round()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cite_color)
                                    .whitespace_nowrap()
                                    .child(icon("zoom-in", 12., cite_color))
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadingViewEnlarge)),
                            )
                        })
                        .when(ai_chat_enabled, |d| {
                            let ai_cb = Rc::clone(dispatch);
                            let ai_label = label.to_owned();
                            let ai_caption = caption.to_string();
                            d.child(
                                div()
                                    .id(SharedString::from(format!("reading-fig-ask-ai-{item_idx}")))
                                    .debug_selector(move || {
                                        format!("reading-fig-ask-ai-{item_idx}")
                                    })
                                    .flex()
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        ai_cb(
                                            ReadingViewAction::AskAiFigure {
                                                label: ai_label.clone(),
                                                caption: ai_caption.clone(),
                                                page_index,
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .text_size(px(11. * theme.scale))
                                    .line_height(px((11. * theme.scale * 1.4).round()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(icon("sparkles", 11.5, theme.primary))
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAskAi)),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("reading-fig-jump-{item_idx}")))
                                .flex()
                                .flex_none()
                                .flex_row()
                                .items_center()
                                .gap(px(4.))
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    jump_cb(
                                        ReadingViewAction::JumpToPdfPage(page_index),
                                        window,
                                        cx,
                                    );
                                })
                                .text_size(px(11. * theme.scale))
                                .line_height(px((11. * theme.scale * 1.4).round()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cite_color)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tf(
                                    zn_i18n::MsgId::ReaderReadingViewOpenInPdf,
                                    &[("page", zn_i18n::Arg::Int((page_index + 1) as i64))],
                                )),
                        ),
                ),
        );

    if let Some((slot, layout)) = caption_span
        && !caption.trim().is_empty()
    {
        let cap_rich = render_rich_inline_text_from_layout(
            format!("reading-fig-cap-{item_idx}"),
            slot,
            page_index,
            caption,
            layout,
            active_hover_slot,
            dispatch,
            select,
        );
        meta = meta.child(
            cap_rich
                .w_full()
                .font_family(body_font.clone())
                .text_size(px(caption_size))
                .line_height(px(caption_lh))
                .text_color(muted_ink),
        );
    }

    block.child(meta)
}

/// Capture-phase wheel & trackpad pinch layer placed inside `reading-lightbox-panel` so
/// Ctrl/Cmd + wheel and pinch gestures zoom the enlarged figure or table without scrolling it away.
fn lightbox_zoom_layer(
    dispatch: Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> impl gpui::IntoElement {
    gpui::canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            let wheel_dispatch = Rc::clone(&dispatch);
            let wheel_hitbox = hitbox.clone();
            window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture
                    || !wheel_hitbox.should_handle_scroll(window)
                    || !(ev.modifiers.control || ev.modifiers.platform)
                {
                    return;
                }
                cx.stop_propagation();
                let factor = match &ev.delta {
                    gpui::ScrollDelta::Lines(d) => crate::controls::wheel_zoom_factor(d.y, true),
                    gpui::ScrollDelta::Pixels(d) => {
                        crate::controls::wheel_zoom_factor(f32::from(d.y), false)
                    }
                };
                if let Some(factor) = factor {
                    wheel_dispatch(ReadingViewAction::ZoomLightbox(factor), window, cx);
                }
            });
            let pinch_dispatch = Rc::clone(&dispatch);
            window.on_mouse_event(move |ev: &gpui::PinchEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                cx.stop_propagation();
                if ev.phase != gpui::TouchPhase::Moved {
                    return;
                }
                if let Some(factor) = crate::controls::pinch_zoom_factor(ev.delta) {
                    pinch_dispatch(ReadingViewAction::ZoomLightbox(factor), window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

#[allow(
    clippy::too_many_arguments,
    reason = "shares booktabs rendering between inline tables and the zoomable lightbox"
)]
fn render_booktabs_table(
    headers: &[(String, bool)],
    rows: &[Vec<(String, bool)>],
    body_font: &SharedString,
    base_cell_size: f32,
    scale: f32,
    min_col_w: Option<f32>,
    ink: Hsla,
    muted_ink: Hsla,
    rule_color: Hsla,
    strong_rule_color: Hsla,
    table_header_bg: Hsla,
    table_alt_bg: Hsla,
) -> Div {
    let cell_size = (base_cell_size * scale).clamp(9.0, 40.0);
    let cell_lh = (cell_size * 1.42).round();
    let pad_x = (12.0 * scale).clamp(6.0, 32.0);
    let head_pad_y = (8.0 * scale).clamp(4.0, 24.0);
    let row_pad_y = (7.0 * scale).clamp(4.0, 22.0);
    let col_gap = (12.0 * scale).clamp(6.0, 32.0);

    let mut table = div().flex().flex_col().w_full();
    if let Some(col_w) = min_col_w {
        let cols = headers.len().max(1) as f32;
        let total_w =
            col_w * cols + pad_x * 2.0 + col_gap * (headers.len().saturating_sub(1) as f32);
        table = table.min_w(px(total_w));
    }
    table = table.child(div().w_full().h(px(1.5)).bg(strong_rule_color));

    // Column header row
    let mut head_row = div()
        .flex()
        .flex_row()
        .w_full()
        .items_start()
        .bg(table_header_bg)
        .border_b_1()
        .border_color(rule_color)
        .px(px(pad_x))
        .py(px(head_pad_y))
        .gap(px(col_gap));
    for (display_h, h_rtl) in headers {
        let mut cell = div()
            .flex_1()
            .when(*h_rtl, |d| d.text_right())
            .text_size(px(cell_size))
            .line_height(px(cell_lh))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ink)
            .child(display_h.clone());
        cell = match min_col_w {
            Some(w) => cell.min_w(px(w)),
            None => cell.min_w_0(),
        };
        head_row = head_row.child(cell);
    }
    table = table.child(head_row);

    // Data rows with alternating subtle row tint
    for (r_idx, row_cells) in rows.iter().enumerate() {
        let mut tr = div()
            .flex()
            .flex_row()
            .w_full()
            .items_start()
            .px(px(pad_x))
            .py(px(row_pad_y))
            .gap(px(col_gap))
            .when(r_idx % 2 == 1, |d| d.bg(table_alt_bg))
            .when(r_idx + 1 < rows.len(), |d| {
                d.border_b_1().border_color(with_alpha(rule_color, 0.7))
            });
        for c_idx in 0..headers.len() {
            let (display_cell, cell_rtl) = row_cells
                .get(c_idx)
                .map(|(s, r)| (s.clone(), *r))
                .unwrap_or_else(|| (String::new(), false));
            let mut cell = div()
                .flex_1()
                .when(cell_rtl, |d| d.text_right())
                .font_family(body_font.clone())
                .text_size(px(cell_size))
                .line_height(px(cell_lh))
                .text_color(if c_idx == 0 { ink } else { muted_ink })
                .child(display_cell);
            cell = match min_col_w {
                Some(w) => cell.min_w(px(w)),
                None => cell.min_w_0(),
            };
            tr = tr.child(cell);
        }
        table = table.child(tr);
    }

    table.child(div().w_full().h(px(1.5)).bg(strong_rule_color))
}

#[allow(clippy::too_many_arguments)]
fn render_inline_table_block(
    item_idx: usize,
    page_index: usize,
    label: Option<&str>,
    display_caption: Option<&(String, bool)>,
    headers: &[(String, bool)],
    rows: &[Vec<(String, bool)>],
    fallback_image: Option<&Arc<RenderImage>>,
    body_font: &SharedString,
    font_size: f32,
    col_max_width: f32,
    ink: Hsla,
    muted_ink: Hsla,
    rule_color: Hsla,
    strong_rule_color: Hsla,
    table_header_bg: Hsla,
    table_alt_bg: Hsla,
    figure_frame_bg: Hsla,
    hover_bg: Hsla,
    accent: Hsla,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
    ai_chat_enabled: bool,
) -> Div {
    let jump_cb = Rc::clone(dispatch);
    let cell_size = (font_size - 3.0).max(10.0);
    let caption_size = (font_size - 2.0).max(12.5);
    let display_label = label.unwrap_or("Table");
    let has_structured_grid = headers.len() >= 2 && !rows.is_empty();
    let can_enlarge = has_structured_grid || fallback_image.is_some();

    let mut wrap = div()
        .flex()
        .flex_col()
        .w_full()
        .my(px(8.))
        .gap(px(8.));

    // Header bar with bold Table label, optional caption, Enlarge control, and subtle PDF page link.
    let mut header_meta = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(3.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(icon("table", 13.5, accent))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .line_height(px((12.5 * theme.scale * 1.4).round()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ink)
                                .child(display_label.to_owned()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .when(can_enlarge, |d| {
                            let enlarge_cb = Rc::clone(dispatch);
                            let enlarge_label = display_label.to_owned();
                            let enlarge_caption = display_caption
                                .map(|(cap, _)| cap.clone())
                                .unwrap_or_default();
                            let enlarge_headers = if has_structured_grid {
                                headers.to_vec()
                            } else {
                                Vec::new()
                            };
                            let enlarge_rows = if has_structured_grid {
                                rows.to_vec()
                            } else {
                                Vec::new()
                            };
                            d.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "reading-tbl-enlarge-{item_idx}"
                                    )))
                                    .debug_selector(move || {
                                        format!("reading-tbl-enlarge-{item_idx}")
                                    })
                                    .flex()
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        if has_structured_grid {
                                            enlarge_cb(
                                                ReadingViewAction::OpenTable {
                                                    label: enlarge_label.clone(),
                                                    caption: enlarge_caption.clone(),
                                                    page_index,
                                                    headers: enlarge_headers.clone(),
                                                    rows: enlarge_rows.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        } else {
                                            enlarge_cb(
                                                ReadingViewAction::OpenFigure {
                                                    label: enlarge_label.clone(),
                                                    page_index,
                                                },
                                                window,
                                                cx,
                                            );
                                        }
                                    })
                                    .text_size(px(11. * theme.scale))
                                    .line_height(px((11. * theme.scale * 1.4).round()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(accent)
                                    .whitespace_nowrap()
                                    .child(icon("zoom-in", 12., accent))
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadingViewEnlarge)),
                            )
                        })
                        .when(ai_chat_enabled, |d| {
                            let ai_cb = Rc::clone(dispatch);
                            let ai_label = label.map(str::to_owned);
                            let ai_caption = display_caption
                                .map(|(cap, _)| cap.clone())
                                .unwrap_or_default();
                            let ai_headers: Vec<String> =
                                headers.iter().map(|(h, _)| h.clone()).collect();
                            let ai_rows: Vec<Vec<String>> = rows
                                .iter()
                                .map(|r| r.iter().map(|(c, _)| c.clone()).collect())
                                .collect();
                            d.child(
                                div()
                                    .id(SharedString::from(format!("reading-tbl-ask-ai-{item_idx}")))
                                    .debug_selector(move || {
                                        format!("reading-tbl-ask-ai-{item_idx}")
                                    })
                                    .flex()
                                    .flex_none()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(theme.radius_sm))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        ai_cb(
                                            ReadingViewAction::AskAiTable {
                                                label: ai_label.clone(),
                                                caption: ai_caption.clone(),
                                                page_index,
                                                headers: ai_headers.clone(),
                                                rows: ai_rows.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                    .text_size(px(11. * theme.scale))
                                    .line_height(px((11. * theme.scale * 1.4).round()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(icon("sparkles", 11.5, theme.primary))
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAskAi)),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("reading-tbl-jump-{item_idx}")))
                                .flex()
                                .flex_none()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    jump_cb(
                                        ReadingViewAction::JumpToPdfPage(page_index),
                                        window,
                                        cx,
                                    );
                                })
                                .text_size(px(11. * theme.scale))
                                .line_height(px((11. * theme.scale * 1.4).round()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(accent)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tf(
                                    zn_i18n::MsgId::ReaderReadingViewOpenInPdf,
                                    &[("page", zn_i18n::Arg::Int((page_index + 1) as i64))],
                                )),
                        ),
                ),
        );

    if let Some((display_cap, cap_rtl)) = display_caption {
        header_meta = header_meta.child(
            div()
                .w_full()
                .when(*cap_rtl, |d| d.text_right())
                .font_family(body_font.clone())
                .text_size(px(caption_size))
                .line_height(px((caption_size * 1.5).round()))
                .text_color(muted_ink)
                .child(display_cap.clone()),
        );
    }
    wrap = wrap.child(header_meta);

    if has_structured_grid {
        // Publication-grade booktabs horizontal-rule table.
        let table = render_booktabs_table(
            headers,
            rows,
            body_font,
            cell_size,
            1.0,
            None,
            ink,
            muted_ink,
            rule_color,
            strong_rule_color,
            table_header_bg,
            table_alt_bg,
        );
        wrap = wrap.child(table);
    } else if let Some(render_img) = fallback_image {
        let (disp_w, disp_h) = figure_inline_display_size(render_img, col_max_width, font_size);
        let zoom_cb = Rc::clone(dispatch);
        let zoom_label = display_label.to_owned();
        wrap = wrap.child(
            div()
                .id(SharedString::from(format!("reading-tbl-zoom-{item_idx}")))
                .flex()
                .flex_col()
                .w_full()
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(rule_color)
                .bg(figure_frame_bg)
                .p(px(12.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    zoom_cb(
                        ReadingViewAction::OpenFigure {
                            label: zoom_label.clone(),
                            page_index,
                        },
                        window,
                        cx,
                    );
                })
                .child(
                    img(render_img.clone())
                        .w_full()
                        .max_w(px(disp_w))
                        .h(px(disp_h))
                        .object_fit(ObjectFit::Contain),
                ),
        );
    }

    wrap
}

fn render_typography_bar(
    translation_controls: Option<Div>,
    options: &ReadingViewOptions,
    current_page: usize,
    palette: ReadingPalette,
    theme: &ThemeTokens,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> Div {
    let scale = theme.scale;
    let font_size = options.clamped_font_size();
    let max_width = options.clamped_max_width();
    let is_full = options.is_full_width();

    let ink = palette.ink;
    let muted_ink = palette.muted_ink;
    let rule_color = palette.rule_color;
    let pill_track_bg = palette.pill_track_bg;
    let active_pill_bg = palette.active_pill_bg;
    let active_pill_border = palette.active_pill_border;
    let hover_bg = palette.hover_bg;
    let paper_bg = palette.paper_bg;

    // Font family segmented control: Literata | Source Serif 4 | Inter
    let font_choices: [(&str, &str, &str); 3] = [
        ("reading-font-literata", "Literata", "Literata"),
        ("reading-font-serif", "Source Serif 4", "Source Serif 4"),
        ("reading-font-sans", "Inter", "Inter"),
    ];
    let mut font_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .rounded(px(theme.radius_md))
        .bg(pill_track_bg)
        .p(px(2.))
        .gap(px(2.));
    for (id, label, family) in font_choices {
        let active = options.font_family.eq_ignore_ascii_case(family);
        let cb = Rc::clone(dispatch);
        let target_family = family.to_owned();
        font_group = font_group.child(
            div()
                .id(id)
                .flex()
                .flex_none()
                .h(px(22.))
                .items_center()
                .justify_center()
                .px(px(8.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(active_pill_bg).border_color(active_pill_border)
                })
                .when(!active, |d| {
                    d.border_color(Hsla::transparent_black())
                        .hover(move |s| s.bg(hover_bg))
                })
                .on_click(move |_, window, cx| {
                    cb(ReadingViewAction::SetFont(target_family.clone()), window, cx);
                })
                .text_size(px(11. * scale))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { ink } else { muted_ink })
                .whitespace_nowrap()
                .child(label),
        );
    }

    // Font size controls: A- / 17px / A+
    let dec_cb = Rc::clone(dispatch);
    let inc_cb = Rc::clone(dispatch);
    let dec_size = (font_size - 1.0).max(ReadingViewOptions::MIN_FONT_SIZE);
    let inc_size = (font_size + 1.0).min(ReadingViewOptions::MAX_FONT_SIZE);
    let at_min = font_size <= ReadingViewOptions::MIN_FONT_SIZE + 0.01;
    let at_max = font_size >= ReadingViewOptions::MAX_FONT_SIZE - 0.01;

    let size_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(3.))
        .child(
            div()
                .id("reading-font-dec")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(24.))
                .px(px(7.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    dec_cb(ReadingViewAction::SetFontSize(dec_size), window, cx);
                })
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if at_min { muted_ink } else { ink })
                .child("A-"),
        )
        .child(
            div()
                .px(px(3.))
                .text_size(px(10.5 * scale))
                .text_color(muted_ink)
                .whitespace_nowrap()
                .child(format!("{}px", font_size.round() as u32)),
        )
        .child(
            div()
                .id("reading-font-inc")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(24.))
                .px(px(7.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, window, cx| {
                    inc_cb(ReadingViewAction::SetFontSize(inc_size), window, cx);
                })
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if at_max { muted_ink } else { ink })
                .child("A+"),
        );

    // Measure segmented control: Narrow | Medium | Wide | Full
    let measure_choices: [(&str, SharedString, f32, bool); 4] = [
        (
            "reading-measure-narrow",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderWidthNarrow),
            ReadingViewOptions::MEASURE_NARROW,
            !is_full && max_width < 750.0,
        ),
        (
            "reading-measure-medium",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderWidthMedium),
            ReadingViewOptions::MEASURE_MEDIUM,
            !is_full && (750.0..920.0).contains(&max_width),
        ),
        (
            "reading-measure-wide",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderWidthWide),
            ReadingViewOptions::MEASURE_WIDE,
            !is_full && (920.0..1400.0).contains(&max_width),
        ),
        (
            "reading-measure-full",
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderWidthFull),
            ReadingViewOptions::MEASURE_FULL,
            is_full,
        ),
    ];
    let mut measure_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .rounded(px(theme.radius_md))
        .bg(pill_track_bg)
        .p(px(2.))
        .gap(px(2.));
    for (id, label, width_px, active) in measure_choices {
        let cb = Rc::clone(dispatch);
        measure_group = measure_group.child(
            div()
                .id(id)
                .flex()
                .flex_none()
                .h(px(22.))
                .items_center()
                .justify_center()
                .px(px(8.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(active_pill_bg).border_color(active_pill_border)
                })
                .when(!active, |d| {
                    d.border_color(Hsla::transparent_black())
                        .hover(move |s| s.bg(hover_bg))
                })
                .on_click(move |_, window, cx| {
                    cb(ReadingViewAction::SetMeasure(width_px), window, cx);
                })
                .text_size(px(11. * scale))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { ink } else { muted_ink })
                .whitespace_nowrap()
                .child(label),
        );
    }

    // Jump to PDF p.N button
    let back_cb = Rc::clone(dispatch);
    let back_btn = div()
        .id("reading-back-to-pdf")
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .h(px(24.))
        .px(px(9.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(rule_color)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            back_cb(ReadingViewAction::JumpToPdfPage(current_page), window, cx);
        })
        .child(icon("arrow-left", 12., muted_ink))
        .child(
            div()
                .text_size(px(11. * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .whitespace_nowrap()
                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderReadingViewJumpToPdf,
                    &[("page", zn_i18n::Arg::Int((current_page + 1) as i64))],
                )),
        );

    div()
        .flex()
        .flex_none()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(20.))
        .py(px(7.))
        .gap(px(8.))
        .bg(paper_bg)
        .border_b_1()
        .border_color(rule_color)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.))
                .child(font_group)
                .child(size_group)
                .child(measure_group)
                .children(translation_controls),
        )
        .child(back_btn)
}

// ------------------------------------------------------------------------------------------------
// Unit Tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_engine::WordStyle;

    fn mk_word(text: &str, x: f32, y: f32, w: f32, h: f32, line: u32) -> TextWord {
        TextWord {
            text: text.to_owned(),
            x,
            y,
            w,
            h,
            line,
            vertical: false,
            style: Default::default(),
        }
    }

    fn mk_doc(page_words: Vec<Vec<TextWord>>) -> PdfDocumentData {
        let n = page_words.len();
        PdfDocumentData {
            bytes: Arc::new(Vec::new()),
            is_demo: false,
            page_dims: vec![(612.0, 792.0); n],
            page_words,
            page_texts: vec![String::new(); n],
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        }
    }

    /// One line of text from `x0` to `x1`, in the list's type size. It is given as one word, so
    /// that no gap between words can look like a column gap.
    fn row(x0: f32, x1: f32, y: f32, text: &str) -> Vec<TextWord> {
        vec![mk_word(text, x0, y, x1 - x0, 0.011, 0)]
    }

    fn heading(x: f32, y: f32, text: &str) -> Vec<TextWord> {
        vec![mk_word(text, x, y, 0.012 * text.len() as f32, 0.016, 0)]
    }

    /// Rows one under the other from `y`, each `(left, right, text)`.
    fn rows(y: f32, lines: &[(f32, f32, &str)]) -> Vec<TextWord> {
        lines
            .iter()
            .enumerate()
            .flat_map(|(i, &(x0, x1, text))| row(x0, x1, y + 0.015 * i as f32, text))
            .collect()
    }

    fn list_page(lines: &[(f32, f32, &str)]) -> Vec<TextWord> {
        let mut words = heading(0.10, 0.10, "References");
        words.extend(rows(0.14, lines));
        words
    }

    fn entries_of(pages: Vec<Vec<TextWord>>) -> Vec<(usize, String)> {
        build_structured_blocks(&mk_doc(pages))
            .into_iter()
            .filter_map(|b| match b {
                ReflowBlock::ReferenceListItem { index, text, .. } => Some((index, text)),
                _ => None,
            })
            .collect()
    }

    fn numbered(first: usize, texts: &[&str]) -> Vec<(usize, String)> {
        texts.iter().enumerate().map(|(i, t)| (first + i, (*t).to_owned())).collect()
    }

    const L: f32 = 0.10;
    const H: f32 = 0.13;
    const R: f32 = 0.85;

    #[test]
    fn reading_view_ends_with_the_pages_it_leaves_out() {
        let mut doc = mk_doc(vec![Vec::new()]);
        doc.page_dims = vec![(612.0, 792.0); crate::pdf_engine::TEXT_PAGE_LIMIT + 5];
        let model = build_reading_doc_model("Long book", Some(&doc), &[], &[], &Default::default());
        let Some(CachedReadingItem::Paragraph { text, .. }) = model.items.last() else {
            panic!("no note at the end");
        };
        assert!(text.contains("2,001") && text.contains("2,005"), "{text}");
    }

    #[test]
    fn reference_numbers_in_any_style_keep_their_second_lines() {
        // The last style is a bare (superscript) number.
        for (open, close) in [("[", "]"), ("", "."), ("", ")"), ("(", ")"), ("", "")] {
            let mark = |n: usize, text: &str| format!("{open}{n}{close} {text}");
            let (a, b, c) = (
                mark(9, "Topol EJ. High-performance medicine. Nat Med."),
                mark(10, "Bishop CM. Pattern recognition and machine learning."),
                mark(11, "Ronneberger O. U-Net. In: Medical Image Computing, p."),
            );
            // "12. Springer" is where entry 12 would be next, and reads like its number.
            let page = list_page(&[
                (L, 0.60, &a),
                (H, 0.30, "2019;25(1):44-56."),
                (L + 0.001, R, &b),
                (H, 0.40, "12. Springer, New York."),
                (L, R, &c),
                (H, 0.25, "1097–105."),
            ]);
            assert_eq!(
                entries_of(vec![page]),
                numbered(
                    9,
                    &[
                        "Topol EJ. High-performance medicine. Nat Med. 2019;25(1):44-56.",
                        "Bishop CM. Pattern recognition and machine learning. 12. Springer, New York.",
                        "Ronneberger O. U-Net. In: Medical Image Computing, p. 1097–105.",
                    ]
                ),
                "style {open}n{close}"
            );
        }
    }

    #[test]
    fn right_aligned_reference_numbers_may_shift_as_they_grow() {
        let page = list_page(&[
            (0.108, 0.60, "99. Vapnik V. The nature of learning theory."),
            (H, 0.30, "1995."),
            (0.101, R, "100. Werbos P. Beyond regression, new tools for prediction."),
            (H, 0.40, "Harvard University; 1974."),
            (0.101, R, "101. White H. Learning in neural networks."),
        ]);
        assert_eq!(
            entries_of(vec![page]),
            numbered(
                99,
                &[
                    "Vapnik V. The nature of learning theory. 1995.",
                    "Werbos P. Beyond regression, new tools for prediction. Harvard University; 1974.",
                    "White H. Learning in neural networks.",
                ]
            )
        );
    }

    #[test]
    fn a_numbered_list_with_flush_second_lines_ignores_years_and_numbers_in_them() {
        let page = list_page(&[
            (L, 0.60, "1. Akbik A. Contextual string embeddings."),
            (L, 0.55, "2018. Proceedings of COLING,"),
            (L, 0.30, "1638–1649."),
            (L, R, "2. Peters M, Neumann M. Deep contextualized word"),
            (L, 0.55, "representations. NAACL; 2018."),
        ]);
        assert_eq!(
            entries_of(vec![page]),
            numbered(
                1,
                &[
                    "Akbik A. Contextual string embeddings. 2018. Proceedings of COLING, 1638–1649.",
                    "Peters M, Neumann M. Deep contextualized word representations. NAACL; 2018.",
                ]
            )
        );
    }

    const AKBIK: &str = "Alan Akbik and Roland Vollgraf. 2018. Contextual string embeddings.";
    const ANDO: &str = "Rie Ando and Tong Zhang. 2005. A framework. https://doi.org/10.1007/ s00103";
    const CER: &str = "Daniel Cer and Mona Diab. 2017. Semeval task one.";

    #[test]
    fn a_list_without_numbers_is_cut_at_its_hanging_indent() {
        // The first line of the first entry ends short, and years start lines.
        let page = list_page(&[
            (L, 0.50, "Alan Akbik and Roland Vollgraf."),
            (H, 0.60, "2018. Contextual string embeddings."),
            (L, 0.45, "Rie Ando and Tong Zhang."),
            (H, 0.70, "2005. A framework. https://doi.org/10.1007/"),
            (H, 0.20, "s00103"),
            (L, R, "Daniel Cer and Mona Diab. 2017. Semeval task one."),
        ]);
        assert_eq!(entries_of(vec![page]), numbered(1, &[AKBIK, ANDO, CER]));
    }

    #[test]
    fn a_list_with_indented_first_lines_is_cut_at_them() {
        let page = list_page(&[
            (H, R, "Alan Akbik and Roland Vollgraf."),
            (L, 0.60, "2018. Contextual string embeddings."),
            (H, R, "Rie Ando and Tong Zhang."),
            (L, 0.70, "2005. A framework. https://doi.org/10.1007/"),
            (L, 0.20, "s00103"),
            (H, R, "Daniel Cer and Mona Diab. 2017. Semeval task one."),
        ]);
        assert_eq!(entries_of(vec![page]), numbered(1, &[AKBIK, ANDO, CER]));
    }

    #[test]
    fn a_list_without_indent_is_cut_at_the_space_between_entries() {
        let mut page = list_page(&[
            (L, R, "Alan Akbik and Roland Vollgraf."),
            (L, 0.60, "2018. Contextual string embeddings."),
        ]);
        page.extend(rows(
            0.176,
            &[
                (L, R, "Rie Ando and Tong Zhang."),
                (L, 0.70, "2005. A framework. https://doi.org/10.1007/"),
                (L, 0.20, "s00103"),
            ],
        ));
        page.extend(rows(0.227, &[(L, R, CER)]));
        assert_eq!(entries_of(vec![page]), numbered(1, &[AKBIK, ANDO, CER]));
    }

    #[test]
    fn a_list_with_no_other_mark_is_cut_after_short_closing_lines() {
        let page = list_page(&[
            (L, R, "Alan Akbik and Roland Vollgraf. 2018. Contextual string"),
            (L, 0.40, "embeddings for tagging."),
            (L, R, "Rie Ando and Tong Zhang. 2005. A framework for learning"),
            (L, 0.45, "predictive structures."),
            (L, 0.60, CER),
        ]);
        assert_eq!(entries_of(vec![page]).len(), 3);
    }

    #[test]
    fn a_reference_continues_over_a_column_and_a_page_break() {
        // Left column, then a right column that starts in the middle of entry 3.
        let mut page = heading(0.08, 0.10, "References");
        page.extend(rows(
            0.14,
            &[
                (0.08, 0.45, "[1] Ando R. A framework for learning from"),
                (0.11, 0.45, "many tasks and unlabeled data, 2005."),
                (0.08, 0.45, "[2] Blitzer J. Domain adaptation with"),
                (0.11, 0.45, "structural correspondence learning, 2006."),
                (0.08, 0.45, "[3] Brown P. Class-based n-gram models"),
            ],
        ));
        page.extend(rows(
            0.14,
            &[
                (0.56, 0.93, "of natural language. Computational"),
                (0.56, 0.93, "Linguistics, 18(4):467–479, 1992."),
                (0.53, 0.93, "[4] Cer D. Semantic textual similarity in"),
                (0.56, 0.93, "many languages, pages 1–14, 2017."),
                (0.53, 0.93, "[5] Clark C. Simple and effective multi"),
            ],
        ));
        // The next page holds only the end of entry 5.
        let second = rows(0.10, &[(0.11, 0.45, "paragraph reading comprehension, 2018.")]);
        let entries = entries_of(vec![page, second]);
        assert_eq!(entries.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
        assert_eq!(
            entries[2].1,
            "Brown P. Class-based n-gram models of natural language. Computational Linguistics, 18(4):467–479, 1992."
        );
        assert_eq!(
            entries[4].1,
            "Clark C. Simple and effective multi paragraph reading comprehension, 2018."
        );
    }

    #[test]
    fn reference_numbers_set_in_their_own_column_are_put_back() {
        let mut page = heading(0.362, 0.10, "References");
        let texts = [
            "Safiri S, Karamzad N, Singh K. Burden of ischemic heart disease and its risk",
            "factors in 204 countries and territories. Eur J Prev Cardiol. 2022; 29: 420.",
            "Ortiz-Prado E, Dunn JF, Vasconez J. Partial pressure of oxygen in the human",
            "body: a general review. Am J Blood Res. 2019; 9: 1. PMID: 30899601 and more",
            "Marzilli M, Merz CNB, Boden WE. Obstructive coronary atherosclerosis and the",
            "heart disease: an elusive link. J Am Coll Cardiol. 2012; 60: 951. and so on",
        ];
        for (i, text) in texts.iter().enumerate() {
            page.extend(row(0.362, 0.93, 0.14 + 0.012 * i as f32, text));
        }
        for n in 0..3 {
            page.extend(row(0.335, 0.346, 0.14 + 0.024 * n as f32, &format!("{}.", n + 1)));
        }
        let entries = entries_of(vec![page]);
        assert_eq!(entries.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(entries[1].1.starts_with("Ortiz-Prado") && entries[1].1.ends_with("and more"));
    }

    #[test]
    fn a_note_after_the_list_and_an_appendix_are_not_references() {
        let first = list_page(&[
            (L, R, "1. Efron B, Tibshirani R. An introduction to the"),
            (H, 0.30, "bootstrap. 1994."),
            (L, R, "2. Hastie T. The elements of statistical learning."),
            (H, 0.30, "Springer; 2009."),
        ]);
        let mut second = row(L, 0.20, 0.03, "References");
        second.extend(row(L, 0.56, 0.09, "This article was written for a demo."));
        let mut third = row(L, 0.20, 0.03, "References");
        third.extend(heading(L, 0.10, "Appendix"));
        third.extend(rows(0.14, &[(L, R, "Proofs of the two statements follow here.")]));
        let blocks = build_structured_blocks(&mk_doc(vec![first, second, third]));
        let entries = blocks
            .iter()
            .filter(|b| matches!(b, ReflowBlock::ReferenceListItem { .. }))
            .count();
        assert_eq!(entries, 2, "{blocks:?}");
        for prose in ["This article was written for a demo.", "Proofs of the two statements follow here."] {
            assert!(
                blocks.iter().any(|b| matches!(b, ReflowBlock::Paragraph { text, .. } if text == prose)),
                "{prose:?} must be a paragraph: {blocks:?}"
            );
        }
    }

    #[test]
    fn a_table_after_the_list_in_other_type_is_not_part_of_the_last_entry() {
        let first = list_page(&[
            (L, R, "Alan Akbik and Roland Vollgraf. 2018."),
            (H, 0.60, "Contextual string embeddings."),
            (L, R, "Rie Ando and Tong Zhang. 2005."),
            (H, 0.60, "A framework."),
        ]);
        let mut second = Vec::new();
        for (i, text) in ["Models Epochs Rate", "ViT-B 7 0.1"].iter().enumerate() {
            let mut words = row(H, 0.50, 0.10 + 0.015 * i as f32, text);
            words.iter_mut().for_each(|w| w.h = 0.0095);
            second.extend(words);
        }
        let entries = entries_of(vec![first, second]);
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[1].1, "Rie Ando and Tong Zhang. 2005. A framework.");
    }

    #[test]
    fn reference_numbering_that_starts_again_is_kept() {
        let mut page = list_page(&[
            (L, R, "44. Vapnik V. The nature of statistical learning"),
            (H, 0.30, "theory. 1995."),
            (L, R, "45. Werbos P. Beyond regression."),
            (L, R, "1. White H. Learning in neural networks, a first"),
            (H, 0.30, "look. 1989."),
            (L, R, "2. Widrow B. Adaptive switching circuits."),
        ]);
        page.extend(heading(L, 0.30, "Supplementary References"));
        page.extend(rows(0.34, &[(L, R, "1. Zeiler M. An adaptive rate method.")]));
        let numbers: Vec<usize> = entries_of(vec![page]).iter().map(|e| e.0).collect();
        assert_eq!(numbers, [44, 45, 1, 2, 1]);
    }

    #[test]
    fn a_numbered_list_goes_on_after_another_column_s_heading() {
        let mut page = list_page(&[
            (L, R, "[1] Ando R. A framework for learning."),
            (L, R, "[2] Blitzer J. Domain adaptation."),
        ]);
        page.extend(heading(L, 0.22, "Ethics statement"));
        page.extend(rows(0.25, &[(L, R, "No approval was needed for this work.")]));
        page.extend(rows(0.30, &[(L, R, "[3] Brown P. Class-based models.")]));
        let entries = entries_of(vec![page]);
        assert_eq!(
            entries,
            numbered(
                1,
                &["Ando R. A framework for learning.", "Blitzer J. Domain adaptation.", "Brown P. Class-based models."]
            )
        );
    }

    #[test]
    fn author_year_keys_mark_entries_and_stay_in_their_text() {
        let page = list_page(&[
            (0.12, R, "[ADG+16] Marcin Andrychowicz and Misha Denil. Learning to"),
            (0.21, 0.60, "learn by gradient descent. 2016."),
            (0.16, 0.55, "[AI19] WeChat AI. Tr-mt, December 2019."),
        ]);
        assert_eq!(
            entries_of(vec![page]),
            numbered(
                1,
                &[
                    "[ADG+16] Marcin Andrychowicz and Misha Denil. Learning to learn by gradient descent. 2016.",
                    "[AI19] WeChat AI. Tr-mt, December 2019.",
                ]
            )
        );
    }

    #[test]
    fn stitches_unfinished_and_hyphenated_paragraphs_across_page_breaks() {
        let p0 = vec![
            mk_word("This", 0.12, 0.20, 0.05, 0.016, 1),
            mk_word("sentence", 0.18, 0.20, 0.10, 0.016, 1),
            mk_word("conti-", 0.29, 0.20, 0.08, 0.016, 1),
        ];
        let p1 = vec![
            mk_word("nues", 0.12, 0.12, 0.06, 0.016, 1),
            mk_word("seamlessly", 0.19, 0.12, 0.12, 0.016, 1),
            mk_word("across", 0.32, 0.12, 0.07, 0.016, 1),
            mk_word("pages", 0.40, 0.12, 0.06, 0.016, 1),
            mk_word("[2].", 0.47, 0.12, 0.04, 0.016, 1),
        ];
        // Finished sentence on page 1 should NOT stitch with page 2.
        let p2 = vec![
            mk_word("A", 0.12, 0.12, 0.02, 0.016, 1),
            mk_word("fresh", 0.15, 0.12, 0.06, 0.016, 1),
            mk_word("paragraph", 0.22, 0.12, 0.11, 0.016, 1),
            mk_word("begins.", 0.34, 0.12, 0.09, 0.016, 1),
        ];

        let doc = mk_doc(vec![p0, p1, p2]);
        let blocks = build_structured_blocks(&doc);
        assert_eq!(blocks.len(), 2, "expected 2 paragraphs, got {blocks:?}");

        match &blocks[0] {
            ReflowBlock::Paragraph {
                page_index,
                text,
                inline_citations,
            } => {
                assert_eq!(*page_index, 0);
                assert_eq!(text, "This sentence continues seamlessly across pages [2].");
                assert_eq!(inline_citations, &[2]);
            }
            other => panic!("expected merged Paragraph, got {other:?}"),
        }
        match &blocks[1] {
            ReflowBlock::Paragraph {
                page_index, text, ..
            } => {
                assert_eq!(*page_index, 2);
                assert_eq!(text, "A fresh paragraph begins.");
            }
            other => panic!("expected separate Paragraph on p2, got {other:?}"),
        }
    }

    /// Lines of text below each other, stretched over a column but for the last one of a
    /// paragraph (marked by a final `|`). `line` numbers go on from the words already there.
    fn column(
        page: &mut Vec<TextWord>,
        (x0, x1): (f32, f32),
        y: f32,
        h: f32,
        style: WordStyle,
        texts: &[&str],
    ) {
        for (i, text) in texts.iter().enumerate() {
            let line = page.last().map_or(0, |w| w.line + 1);
            let short = text.ends_with('|');
            let words: Vec<&str> = text.trim_end_matches('|').split(' ').collect();
            let chars: usize = words.iter().map(|w| w.chars().count()).sum();
            let gaps = words.len().saturating_sub(1).max(1) as f32;
            let letter = if short { h * 0.4 } else { (x1 - x0 - gaps * h * 0.3) / chars as f32 };
            let mut x = x0;
            for word in words {
                let w = letter * word.chars().count() as f32;
                let mut placed = mk_word(word, x, y + i as f32 * h * 1.3, w, h, line);
                placed.style = style;
                page.push(placed);
                x += w + h * 0.3;
            }
        }
    }

    const PLAIN: WordStyle = WordStyle { bold: false, italic: false, font: 1, hidden: false };
    const BOLD: WordStyle = WordStyle { bold: true, italic: false, font: 3, hidden: false };
    const LEFT: (f32, f32) = (0.10, 0.47);
    const RIGHT: (f32, f32) = (0.53, 0.90);
    const WIDE: (f32, f32) = (0.10, 0.90);

    fn paragraphs(blocks: &[ReflowBlock]) -> Vec<&str> {
        (blocks.iter())
            .filter_map(|b| match b {
                ReflowBlock::Paragraph { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn headings(blocks: &[ReflowBlock]) -> Vec<&str> {
        (blocks.iter())
            .filter_map(|b| match b {
                ReflowBlock::Heading { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_paragraph_goes_on_in_the_next_column_over_a_note_and_a_caption() {
        let mut page = Vec::new();
        column(&mut page, LEFT, 0.20, 0.014, PLAIN, &[
            "Samples were taken twice a day from",
            "each of the wells and kept in the dark",
            "until they were measured. The second",
        ]);
        column(&mut page, LEFT, 0.80, 0.010, PLAIN, &[
            "1 The wells were dug in the spring by the group itself|",
        ]);
        column(&mut page, RIGHT, 0.20, 0.011, PLAIN, &["Figure 2. Water level in the wells.|"]);
        column(&mut page, RIGHT, 0.30, 0.014, PLAIN, &[
            "series was measured on the next day in",
            "another room by the same person, who did",
            "not know the first result.|",
        ]);
        let blocks = build_structured_blocks(&mk_doc(vec![page]));
        let texts = paragraphs(&blocks);
        assert!(
            texts[0].ends_with(
                "The second series was measured on the next day in another room by the same person, \
                 who did not know the first result."
            ),
            "{texts:?}"
        );
        assert_eq!(texts.len(), 2, "the note stays on its own: {texts:?}");
    }

    #[test]
    fn lines_over_the_full_width_stay_one_paragraph_between_short_ones() {
        let mut page = Vec::new();
        for (i, y) in [0.12, 0.30, 0.48, 0.66].into_iter().enumerate() {
            column(&mut page, WIDE, y, 0.013, PLAIN, &[
                "The field equations follow from the action when the metric and the connection are varied",
                "as fields of their own, and they have to be solved together with the constraint that was",
                "found above for the trace.|",
            ]);
            // A formula with its number at the right margin.
            column(&mut page, (0.35, 0.50), y + 0.09, 0.013, PLAIN, &["R = 2 T|"]);
            column(&mut page, (0.86, 0.90), y + 0.09, 0.013, PLAIN, &[&format!("({})|", i + 1)]);
        }
        let blocks = build_structured_blocks(&mk_doc(vec![page]));
        let whole = (paragraphs(&blocks).iter())
            .filter(|t| t.starts_with("The field") && t.ends_with("the trace."))
            .count();
        assert_eq!(whole, 4, "{blocks:?}");
    }

    #[test]
    fn running_titles_a_little_inside_the_page_are_left_out() {
        let page = |n: usize| {
            let mut page = Vec::new();
            column(&mut page, WIDE, 0.085, 0.011, PLAIN, &[&format!("{n} Rivers and wells in dry years|")]);
            column(&mut page, WIDE, 0.13, 0.014, PLAIN, &[
                "Rainfall in the valley was lower than in any of the years before, and the wells were dug deeper.",
                &format!("In year {n} the level fell again.|"),
            ]);
            page
        };
        let blocks = build_structured_blocks(&mk_doc((10..14).map(page).collect()));
        let all = format!("{blocks:?}");
        assert!(!all.contains("dry years"), "{all}");
        assert!(all.contains("In year 12 the level"), "{all}");
    }

    #[test]
    fn the_first_row_of_a_table_on_every_page_is_kept() {
        let page = |n: usize| {
            let mut page = Vec::new();
            for (row, cells) in [["Well", "Depth", "Level"], ["North", "12", "3.1"], ["South", "15", "2.8"]]
                .into_iter()
                .enumerate()
            {
                for (i, cell) in cells.into_iter().enumerate() {
                    let x = 0.15 + 0.25 * i as f32;
                    column(&mut page, (x, x + 0.1), 0.09 + 0.016 * row as f32, 0.013, PLAIN, &[&format!("{cell}|")]);
                }
            }
            column(&mut page, WIDE, 0.30, 0.014, PLAIN, &[&format!("The table of year {n} is above.|")]);
            page
        };
        let blocks = build_structured_blocks(&mk_doc((0..4).map(page).collect()));
        assert_eq!(format!("{blocks:?}").matches("Depth").count(), 4, "{blocks:?}");
    }

    #[test]
    fn text_is_no_heading_on_a_page_of_small_print() {
        let mut first = Vec::new();
        column(&mut first, WIDE, 0.10, 0.014, PLAIN, &["Rainfall in the valley was lower than in any of the years before this one"; 20]);
        let mut second = Vec::new();
        column(&mut second, WIDE, 0.10, 0.011, PLAIN, &["Note to the table above: levels are given in metres below the ground there"; 25]);
        column(&mut second, WIDE, 0.70, 0.014, PLAIN, &[
            "Three wells were dry at the end of the summer and had to be dug deeper",
            "by the people of the village.|",
        ]);
        let blocks = build_structured_blocks(&mk_doc(vec![first, second]));
        assert_eq!(headings(&blocks), [] as [&str; 0]);
    }

    #[test]
    fn long_titles_are_joined_and_bold_titles_at_text_size_are_found() {
        let mut page = Vec::new();
        column(&mut page, WIDE, 0.08, 0.024, BOLD, &[
            "Water levels of village wells in years",
            "without rain|",
        ]);
        let text: &[&str] = &[
            "Rainfall in the valley was lower than in any of the years before this one,",
            "and the wells were dug deeper by the people of the village.|",
        ];
        column(&mut page, WIDE, 0.20, 0.014, PLAIN, text);
        column(&mut page, WIDE, 0.26, 0.014, BOLD, &["Choice of the wells|"]);
        column(&mut page, WIDE, 0.28, 0.014, PLAIN, text);
        // A whole paragraph in bold is no title.
        column(&mut page, WIDE, 0.40, 0.014, BOLD, &[text[0], text[0], text[0], text[0], text[1]]);
        let blocks = build_structured_blocks(&mk_doc(vec![page]));
        assert_eq!(
            headings(&blocks),
            ["Water levels of village wells in years without rain", "Choice of the wells"]
        );
    }

    #[test]
    fn a_hyphen_at_the_end_of_a_line_stays_when_it_belongs_to_the_word() {
        let mut page = Vec::new();
        column(&mut page, WIDE, 0.10, 0.014, PLAIN, &[
            "Open-domain answers and the harvesting of light were shown, and non-linear terms too. The trans-",
            "lation of open-",
            "domain text is hard, and so is light-",
            "harvesting with IL-",
            "10 or RNA-",
            "based tests, pre-",
            "and postoperative care.|",
        ]);
        let blocks = build_structured_blocks(&mk_doc(vec![page]));
        let text = paragraphs(&blocks).join(" ");
        assert!(
            text.ends_with(
                "The translation of open-domain text is hard, and so is light-harvesting with IL-10 or \
                 RNA-based tests, pre- and postoperative care."
            ),
            "{text}"
        );
    }

    #[test]
    fn a_german_noun_keeps_no_hyphen_from_the_end_of_a_line() {
        let mut page = Vec::new();
        column(&mut page, WIDE, 0.10, 0.014, PLAIN, &[
            "Jeder Arzt sah die Studien und fragte nach dem Bogen, den die Studien-",
            "arzt genannte Person hatte.|",
        ]);
        let blocks = build_structured_blocks(&mk_doc(vec![page]));
        assert!(paragraphs(&blocks)[0].contains("die Studienarzt genannte"), "{blocks:?}");
    }

    #[test]
    fn does_not_stitch_after_sentence_terminating_punctuation() {
        for ending in [".", "?", "!", ":", "”", "\""] {
            let prev = format!("Sentence ends{ending}");
            assert!(
                !paragraph_continues_across_page(&prev, "Next paragraph starts."),
                "should not stitch after `{ending}`"
            );
        }
        assert!(paragraph_continues_across_page(
            "Sentence continues with comma,",
            "into next page."
        ));
        assert!(paragraph_continues_across_page(
            "Unfinished phrase ending in word",
            "Next capital word."
        ));
    }

    #[test]
    fn strips_running_headers_and_page_number_footers() {
        let p0 = vec![
            // Top running header repeated across pages
            mk_word("Journal", 0.12, 0.03, 0.08, 0.012, 0),
            mk_word("of", 0.21, 0.03, 0.03, 0.012, 0),
            mk_word("Zinc", 0.25, 0.03, 0.05, 0.012, 0),
            // Body
            mk_word("Opening", 0.12, 0.18, 0.09, 0.016, 1),
            mk_word("clause", 0.22, 0.18, 0.07, 0.016, 1),
            // Footer: Page 1 of 2
            mk_word("Page", 0.42, 0.95, 0.05, 0.012, 2),
            mk_word("1", 0.48, 0.95, 0.02, 0.012, 2),
            mk_word("of", 0.51, 0.95, 0.03, 0.012, 2),
            mk_word("2", 0.55, 0.95, 0.02, 0.012, 2),
        ];
        let p1 = vec![
            mk_word("Journal", 0.12, 0.03, 0.08, 0.012, 0),
            mk_word("of", 0.21, 0.03, 0.03, 0.012, 0),
            mk_word("Zinc", 0.25, 0.03, 0.05, 0.012, 0),
            // Continuation body
            mk_word("finishes", 0.12, 0.18, 0.09, 0.016, 1),
            mk_word("cleanly.", 0.22, 0.18, 0.09, 0.016, 1),
            // Standalone footer number
            mk_word("2", 0.49, 0.96, 0.02, 0.012, 2),
        ];

        let doc = mk_doc(vec![p0, p1]);
        let blocks = build_structured_blocks(&doc);
        assert_eq!(blocks.len(), 1, "headers/footers should be stripped and prose stitched: {blocks:?}");
        assert!(matches!(
            &blocks[0],
            ReflowBlock::Paragraph { text, .. } if text == "Opening clause finishes cleanly."
        ));
    }

    #[test]
    fn inline_citation_and_figure_mention_spans_are_utf8_safe_sorted_and_non_overlapping() {
        let text = "As shown in Figure 1 and Fig. 2a, alpha—beta scaling [1, 2] and range [3–5] match (Tashman & Edwards, 2011) alongside Table 1.";
        let mut fig_pages = HashMap::new();
        fig_pages.insert("figure 1".to_owned(), 1);
        fig_pages.insert("figure 2".to_owned(), 2);
        fig_pages.insert("table 1".to_owned(), 1);

        let ref_lookup = vec![(
            1usize,
            "tashman, c. s., & edwards, w. k. (2011). active reading.".to_owned(),
        )];

        let layout = build_inline_text_spans(
            text,
            0,
            "",
            &[],
            &fig_pages,
            &ref_lookup,
            &[],
            rgb(0x2563EB).into(),
            rgb(0x0D9488).into(),
            rgb(0xF59E0B).into(),
            PageAppearance::Normal,
        );

        // Verify exact clickable targets in appearance order.
        let extracted: Vec<(&str, InlineClickTarget)> = layout
            .click_targets
            .iter()
            .map(|(r, t)| (&text[r.clone()], t.clone()))
            .collect();
        assert_eq!(
            extracted,
            vec![
                (
                    "Figure 1",
                    InlineClickTarget::FigureMention {
                        label: "Figure 1".into(),
                        page_index: 1,
                    }
                ),
                (
                    "Fig. 2a",
                    InlineClickTarget::FigureMention {
                        label: "Figure 2a".into(),
                        page_index: 2,
                    }
                ),
                ("[1, 2]", InlineClickTarget::Citation(1)),
                ("[3–5]", InlineClickTarget::Citation(3)),
                ("(Tashman & Edwards, 2011)", InlineClickTarget::Citation(1)),
                (
                    "Table 1",
                    InlineClickTarget::FigureMention {
                        label: "Table 1".into(),
                        page_index: 1,
                    }
                ),
            ]
        );

        // Verify strictly sorted, non-overlapping, valid UTF-8 boundaries on highlights.
        let mut prev_end = 0usize;
        for (r, _) in &layout.highlights {
            assert!(r.start < r.end);
            assert!(r.start >= prev_end, "overlapping highlight at {r:?} after {prev_end}");
            assert!(r.end <= text.len());
            assert!(text.is_char_boundary(r.start));
            assert!(text.is_char_boundary(r.end));
            prev_end = r.end;
        }
    }

    #[test]
    fn inline_search_and_annotation_highlights_split_overlaps_cleanly() {
        let text = "Über-fast native rendering shown in Figure 1 [1] keeps scrolling crisp.";
        let mut fig_pages = HashMap::new();
        fig_pages.insert("figure 1".to_owned(), 1);

        let ann = ReaderAnnotation {
            id: "A1".into(),
            annotation_type: "highlight".into(),
            text: Some("native rendering shown in Figure 1".into()),
            comment: String::new(),
            color: "#ffd400".into(),
            page_index: 0,
            rects: Vec::new(),
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };

        let layout = build_inline_text_spans(
            text,
            0,
            "figure",
            &[ann],
            &fig_pages,
            &[],
            &[],
            rgb(0x2563EB).into(),
            rgb(0x0D9488).into(),
            rgb(0xF59E0B).into(),
            PageAppearance::Normal,
        );

        assert!(!layout.highlights.is_empty());
        let mut prev_end = 0usize;
        let search_bg = with_alpha(rgb(0xFACC15).into(), 0.45);
        let mut found_search_run = false;

        for (r, style) in &layout.highlights {
            assert!(r.start < r.end);
            assert!(r.start >= prev_end);
            assert!(text.is_char_boundary(r.start));
            assert!(text.is_char_boundary(r.end));
            if &text[r.clone()] == "Figure" {
                assert_eq!(style.background_color, Some(search_bg));
                assert_eq!(style.color, Some(rgb(0x0D9488).into()));
                found_search_run = true;
            }
            prev_end = r.end;
        }
        assert!(found_search_run, "expected overlapping search + figure mention run");
    }

    #[test]
    fn extracts_inline_table_after_caption_and_in_demo_pdf() {
        // Explicit multi-column table following a Table caption.
        let page = vec![
            mk_word("Table", 0.10, 0.20, 0.06, 0.015, 1),
            mk_word("1.", 0.17, 0.20, 0.02, 0.015, 1),
            mk_word("Benchmark", 0.20, 0.20, 0.12, 0.015, 1),
            mk_word("Results", 0.33, 0.20, 0.09, 0.015, 1),
            // Header row
            mk_word("Engine", 0.10, 0.24, 0.08, 0.014, 2),
            mk_word("Latency", 0.40, 0.24, 0.09, 0.014, 2),
            mk_word("Memory", 0.70, 0.24, 0.09, 0.014, 2),
            // Row 1
            mk_word("Zinc", 0.10, 0.27, 0.06, 0.014, 3),
            mk_word("18", 0.40, 0.27, 0.03, 0.014, 3),
            mk_word("ms", 0.44, 0.27, 0.03, 0.014, 3),
            mk_word("64", 0.70, 0.27, 0.03, 0.014, 3),
            mk_word("MB", 0.74, 0.27, 0.04, 0.014, 3),
            // Row 2
            mk_word("WebView", 0.10, 0.30, 0.09, 0.014, 4),
            mk_word("240", 0.40, 0.30, 0.04, 0.014, 4),
            mk_word("ms", 0.45, 0.30, 0.03, 0.014, 4),
            mk_word("480", 0.70, 0.30, 0.04, 0.014, 4),
            mk_word("MB", 0.75, 0.30, 0.04, 0.014, 4),
        ];

        let doc = mk_doc(vec![page]);
        let blocks = build_structured_blocks(&doc);
        assert_eq!(blocks.len(), 1, "expected 1 Table block, got {blocks:?}");
        match &blocks[0] {
            ReflowBlock::Table {
                page_index,
                label,
                caption,
                headers,
                rows,
            } => {
                assert_eq!(*page_index, 0);
                assert_eq!(label.as_deref(), Some("Table 1"));
                assert_eq!(caption.as_deref(), Some("Benchmark Results"));
                assert_eq!(headers, &["Engine", "Latency", "Memory"]);
                assert_eq!(
                    rows,
                    &[
                        vec!["Zinc".to_owned(), "18 ms".to_owned(), "64 MB".to_owned()],
                        vec!["WebView".to_owned(), "240 ms".to_owned(), "480 MB".to_owned()],
                    ]
                );
            }
            other => panic!("expected ReflowBlock::Table, got {other:?}"),
        }

        // Also verify the built-in synthetic demo PDF produces both Figure 1 and structured Table 1.
        let demo = PdfDocumentData::load(None, "Demo Paper");
        let demo_blocks = build_structured_blocks(&demo);
        assert!(
            demo_blocks.iter().any(|b| matches!(
                b,
                ReflowBlock::FigureCallout { label, .. } if label == "Figure 1"
            )),
            "expected Figure 1 in demo blocks"
        );
        assert!(
            demo_blocks.iter().any(|b| matches!(
                b,
                ReflowBlock::Table { label: Some(l), headers, rows, .. }
                    if l == "Table 1" && headers.len() == 4 && rows.len() == 4
            )),
            "expected structured 4x4 Table 1 in demo blocks: {demo_blocks:?}"
        );
    }

    #[test]
    fn matches_figure_assets_and_injects_unmatched_figures_inline() {
        let blocks = vec![
            ReflowBlock::Paragraph {
                page_index: 0,
                text: "Intro paragraph.".into(),
                inline_citations: Vec::new(),
            },
            ReflowBlock::FigureCallout {
                page_index: 1,
                label: "Figure 1".into(),
                caption: "Pipeline.".into(),
            },
            ReflowBlock::Heading {
                page_index: 2,
                level: 1,
                text: "References".into(),
            },
        ];
        let assets = vec![
            ReadingFigureAsset {
                label: "Figure 1".into(),
                kind: "figure".into(),
                number: 1,
                page_index: 1,
                caption: "Pipeline.".into(),
                image: None,
            },
            ReadingFigureAsset {
                label: "Table 1".into(),
                kind: "table".into(),
                number: 1,
                page_index: 0,
                caption: "Unmatched table injected on p0.".into(),
                image: None,
            },
        ];

        let items = interleave_unmatched_figures(blocks, &assets);
        assert_eq!(items.len(), 4, "Figure 1 matched existing block; Table 1 injected on p0");
        assert!(matches!(items[0], RenderItem::Block(ReflowBlock::Paragraph { .. })));
        assert!(matches!(
            items[1],
            RenderItem::InjectedAsset(a) if a.label == "Table 1" && a.page_index == 0
        ));
        assert!(matches!(items[2], RenderItem::Block(ReflowBlock::FigureCallout { .. })));
        assert!(matches!(items[3], RenderItem::Block(ReflowBlock::Heading { .. })));
    }

    #[test]
    fn rtl_arabic_and_hebrew_prose_builds_blocks_and_inline_citations_safely() {
        let p0 = vec![
            // Arabic heading (larger height -> level 1)
            mk_word("مراجعة", 0.60, 0.10, 0.12, 0.026, 0),
            mk_word("سريرية", 0.74, 0.10, 0.12, 0.026, 0),
            // Arabic paragraph with inline numeric citations and Figure 1 mention
            mk_word("تُظهر", 0.12, 0.18, 0.08, 0.015, 1),
            mk_word("النتائج", 0.21, 0.18, 0.10, 0.015, 1),
            mk_word("السريرية", 0.32, 0.18, 0.11, 0.015, 1),
            mk_word("في", 0.44, 0.18, 0.04, 0.015, 1),
            mk_word("Figure", 0.49, 0.18, 0.08, 0.015, 1),
            mk_word("1", 0.58, 0.18, 0.02, 0.015, 1),
            mk_word("تحسناً", 0.61, 0.18, 0.09, 0.015, 1),
            mk_word("[1, 2].", 0.71, 0.18, 0.08, 0.015, 1),
            // Hebrew paragraph separated by vertical gap
            mk_word("המחקר", 0.12, 0.28, 0.10, 0.015, 2),
            mk_word("הרפואי", 0.23, 0.28, 0.10, 0.015, 2),
            mk_word("מדגים", 0.34, 0.28, 0.09, 0.015, 2),
            mk_word("יעילות", 0.44, 0.28, 0.09, 0.015, 2),
            mk_word("גבוהה", 0.54, 0.28, 0.08, 0.015, 2),
            mk_word("[3].", 0.63, 0.28, 0.05, 0.015, 2),
        ];

        let doc = mk_doc(vec![p0]);
        let blocks = build_structured_blocks(&doc);
        assert_eq!(blocks.len(), 3, "expected heading + 2 RTL paragraphs, got {blocks:?}");

        match &blocks[0] {
            ReflowBlock::Heading { text, .. } => {
                assert!(is_rtl(text), "Arabic heading must be detected as RTL: {text}");
                let (isolated, rtl) = format_bidi_display(text);
                assert!(rtl);
                assert!(isolated.starts_with('\u{2067}') && isolated.ends_with('\u{2069}'));
            }
            other => panic!("expected Heading, got {other:?}"),
        }

        let mut fig_pages = HashMap::new();
        fig_pages.insert("figure 1".to_owned(), 0);

        for (block_idx, expected_cite) in [(1usize, 1usize), (2usize, 3usize)] {
            let ReflowBlock::Paragraph {
                text,
                inline_citations,
                ..
            } = &blocks[block_idx]
            else {
                panic!("expected Paragraph at {block_idx}");
            };
            assert!(is_rtl(text), "expected RTL prose at block {block_idx}: {text}");
            assert!(inline_citations.contains(&expected_cite));

            let ann = ReaderAnnotation {
                id: format!("RTL_ANN_{block_idx}"),
                annotation_type: "highlight".into(),
                text: Some(if block_idx == 1 {
                    "النتائج السريرية".into()
                } else {
                    "המחקר הרפואי".into()
                }),
                comment: "ملاحظة مهمة 🩺".into(),
                color: "#ffd400".into(),
                page_index: 0,
                rects: Vec::new(),
                author_name: "Reviewer".into(),
                tags: Vec::new(),
                ink_paths: Vec::new(),
            };

            let search_term = if block_idx == 1 { "السريرية" } else { "יעילות" };
            let layout = build_inline_text_spans(
                text,
                0,
                search_term,
                &[ann],
                &fig_pages,
                &[],
                &[],
                rgb(0x2563EB).into(),
                rgb(0x0D9488).into(),
                rgb(0xF59E0B).into(),
                PageAppearance::Normal,
            );

            assert!(!layout.click_targets.is_empty());
            assert!(!layout.highlights.is_empty());

            // Every click target and highlight range must lie on exact UTF-8 char boundaries.
            for (r, _) in layout.click_targets.iter() {
                assert!(r.start < r.end && r.end <= text.len());
                assert!(text.is_char_boundary(r.start));
                assert!(text.is_char_boundary(r.end));
                let _ = &text[r.clone()];
            }
            let mut prev_end = 0usize;
            for (r, _) in &layout.highlights {
                assert!(r.start < r.end && r.start >= prev_end && r.end <= text.len());
                assert!(text.is_char_boundary(r.start));
                assert!(text.is_char_boundary(r.end));
                let _ = &text[r.clone()];
                prev_end = r.end;
            }

            // Truncation across multi-byte RTL + emoji must never panic.
            let truncated = safe_truncate_chars(&format!("{text} 🧬مرحبا"), 10);
            assert!(truncated.ends_with('…'));
        }
    }

    #[test]
    fn outline_matching_handles_spacing_case_numbering_and_page_fallback() {
        let blocks = vec![
            ReflowBlock::Heading {
                page_index: 0,
                level: 1,
                text: "1. Background & Rationale".into(),
            },
            ReflowBlock::Paragraph {
                page_index: 0,
                text: "Opening paragraph.".into(),
                inline_citations: Vec::new(),
            },
            ReflowBlock::Heading {
                page_index: 1,
                level: 1,
                text: "2.1.  Methods and Materials:".into(),
            },
            ReflowBlock::Paragraph {
                page_index: 1,
                text: "Study design details.".into(),
                inline_citations: Vec::new(),
            },
            // Page 2 has NO heading — only prose and a figure callout.
            ReflowBlock::Paragraph {
                page_index: 2,
                text: "Page three starts directly with prose.".into(),
                inline_citations: Vec::new(),
            },
            ReflowBlock::FigureCallout {
                page_index: 2,
                label: "Figure 1".into(),
                caption: "Cohort diagram.".into(),
            },
            // Duplicate heading title on page 3 vs page 0/4 test:
            ReflowBlock::Heading {
                page_index: 3,
                level: 2,
                text: "Overview".into(),
            },
            ReflowBlock::Heading {
                page_index: 5,
                level: 2,
                text: "Overview".into(),
            },
            ReflowBlock::Heading {
                page_index: 5,
                level: 1,
                text: "References".into(),
            },
        ];

        // Normalization collapses case, whitespace, and punctuation.
        assert_eq!(
            normalize_outline_title("  2.1.  METHODS &  Materials: "),
            "2 1 methods materials"
        );

        // Exact normalized match with different case and spacing.
        assert_eq!(
            match_outline_to_reading_block(&blocks, "  1.   background  &   RATIONALE ", 0),
            Some(0)
        );

        // Section-number-stripped match ("Methods and Materials" -> "2.1. Methods and Materials:").
        assert_eq!(
            match_outline_to_reading_block(&blocks, "METHODS   and materials", 1),
            Some(2)
        );

        // Page with NO heading falls back to the first block from that destination page.
        assert_eq!(
            match_outline_to_reading_block(&blocks, "Supplementary Data", 2),
            Some(4)
        );
        assert_eq!(
            match_outline_to_reading_block(&blocks, "Page 3", 2),
            Some(4)
        );

        // Duplicate headings break ties by proximity to the outline entry's destination page.
        assert_eq!(
            match_outline_to_reading_block(&blocks, "Overview", 3),
            Some(6)
        );
        assert_eq!(
            match_outline_to_reading_block(&blocks, "Overview", 5),
            Some(7)
        );

        // Page with no blocks at all (page 4) still falls back to a valid block (never None).
        assert_eq!(
            match_outline_to_reading_block(&blocks, "Blank Scanned Page", 4),
            Some(7)
        );

        // Missing-space mismatch (like demo-article.pdf's "demoreview" vs "demo review").
        let title_anchors = vec![
            ReadingBlockAnchor {
                child_index: 0,
                page_index: 0,
                heading: Some("Deep learning in clinical research: a short demo review".into()),
            },
            ReadingBlockAnchor {
                child_index: 1,
                page_index: 0,
                heading: Some("1. Background".into()),
            },
        ];
        assert_eq!(
            match_outline_to_reading_anchor(
                &title_anchors,
                "Deep learning in clinical research: a short demoreview",
                0,
            ),
            Some(0)
        );

        // Scroll offset helper: child 0 -> 0.0; child k > 0 -> top minus margin, clamped by max.
        assert_eq!(reading_scroll_offset_for_child(0, 32.0, Some(900.0)), 0.0);
        assert_eq!(reading_scroll_offset_for_child(3, 420.0, Some(900.0)), 404.0);
        assert_eq!(reading_scroll_offset_for_child(8, 1200.0, Some(900.0)), 900.0);
        assert_eq!(reading_scroll_offset_for_child(3, 420.0, None), 404.0);
    }

    #[test]
    fn reading_palette_maintains_high_contrast_across_all_app_and_paper_themes() {
        use zn_ui_theme::{FontChoice, ThemeMode};

        fn relative_luminance(c: Hsla, backdrop: Hsla) -> f32 {
            let fg: gpui::Rgba = c.into();
            let bg: gpui::Rgba = backdrop.into();
            let r = fg.r * fg.a + bg.r * (1.0 - fg.a);
            let g = fg.g * fg.a + bg.g * (1.0 - fg.a);
            let b = fg.b * fg.a + bg.b * (1.0 - fg.a);
            let lin = |ch: f32| {
                if ch <= 0.03928 {
                    ch / 12.92
                } else {
                    ((ch + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        }

        fn contrast_ratio(fg: Hsla, bg: Hsla, paper: Hsla) -> f32 {
            let l1 = relative_luminance(fg, paper);
            let l2 = relative_luminance(bg, paper);
            let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
            (hi + 0.05) / (lo + 0.05)
        }

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            for &scheme in ColorSchemeId::ALL {
                let theme = ThemeTokens::build(mode, scheme, "#2f6fdc", FontChoice::Inter, 13.0);
                for appearance in [
                    PageAppearance::Normal,
                    PageAppearance::Sepia,
                    PageAppearance::Dark,
                ] {
                    let p = ReadingPalette::build(appearance, &theme);
                    let active_cr = contrast_ratio(p.ink, p.active_pill_bg, p.paper_bg);
                    let inactive_cr = contrast_ratio(p.muted_ink, p.pill_track_bg, p.paper_bg);
                    let body_cr = contrast_ratio(p.ink, p.paper_bg, p.paper_bg);
                    let accent_cr = contrast_ratio(p.accent, p.paper_bg, p.paper_bg);

                    assert!(
                        active_cr >= 7.0,
                        "active pill text must be crisp ({mode:?}/{scheme:?}/{appearance:?}): got {active_cr:.2}"
                    );
                    assert!(
                        inactive_cr >= 4.0,
                        "inactive pill text must be legible ({mode:?}/{scheme:?}/{appearance:?}): got {inactive_cr:.2}"
                    );
                    assert!(
                        body_cr >= 7.0,
                        "body ink must be crisp ({mode:?}/{scheme:?}/{appearance:?}): got {body_cr:.2}"
                    );
                    assert!(
                        accent_cr >= 3.4,
                        "paper accent must be readable ({mode:?}/{scheme:?}/{appearance:?}): got {accent_cr:.2}"
                    );
                }
            }
        }
    }

    #[test]
    fn reading_link_candidates_and_inline_spans_match_crossrefs_and_external_urls() {
        use crate::pdf_engine::NormalizedRect;

        let mk_word = |text: &str, x: f32, y: f32, w: f32, line: u32| TextWord {
            text: text.to_owned(),
            x,
            y,
            w,
            h: 0.015,
            line,
            vertical: false,
            style: Default::default(),
        };
        let page0_words = vec![
            mk_word("After", 0.10, 0.20, 0.06, 0),
            mk_word("2", 0.17, 0.20, 0.02, 0),
            mk_word("hours", 0.20, 0.20, 0.06, 0),
            mk_word("see", 0.27, 0.20, 0.04, 0),
            mk_word("Theorem", 0.32, 0.20, 0.09, 0),
            mk_word("2", 0.42, 0.20, 0.02, 0),
            mk_word("for", 0.45, 0.20, 0.04, 0),
            mk_word("details", 0.50, 0.20, 0.07, 0),
            mk_word("at", 0.58, 0.20, 0.03, 0),
            mk_word("https://example.org/proof.", 0.62, 0.20, 0.22, 0),
        ];
        let doc = PdfDocumentData {
            bytes: Arc::new(Vec::new()),
            is_demo: true,
            page_dims: vec![(612.0, 792.0), (612.0, 792.0)],
            page_words: vec![page0_words, Vec::new()],
            page_texts: vec![String::new(), String::new()],
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        };
        let links_by_page = vec![
            vec![
                PdfLinkHit {
                    page_index: 0,
                    rect: NormalizedRect {
                        x: 0.418,
                        y: 0.198,
                        w: 0.024,
                        h: 0.018,
                    },
                    target_url: "page:2".to_owned(),
                    target_page: Some(1),
                    target_y: Some(0.35),
                },
                PdfLinkHit {
                    page_index: 0,
                    rect: NormalizedRect {
                        x: 0.618,
                        y: 0.198,
                        w: 0.224,
                        h: 0.018,
                    },
                    target_url: "https://example.org/proof".to_owned(),
                    target_page: None,
                    target_y: None,
                },
            ],
            Vec::new(),
        ];

        let candidates = build_reading_link_candidates(&doc, &links_by_page);
        assert_eq!(candidates[0].len(), 2);
        assert_eq!(candidates[0][0].link_text, "2");
        assert_eq!(candidates[0][0].prefix_words, vec!["hours", "see", "theorem"]);
        assert_eq!(candidates[0][0].suffix_words, vec!["for", "details", "at"]);

        let paragraph =
            "After 2 hours see Theorem 2 for details [1] at https://example.org/proof.";
        let layout = build_inline_text_spans(
            paragraph,
            0,
            "",
            &[],
            &HashMap::new(),
            &[],
            &candidates,
            rgb(0x2563EB).into(),
            rgb(0x0D9488).into(),
            rgb(0xF59E0B).into(),
            PageAppearance::Normal,
        );

        let extracted: Vec<(&str, InlineClickTarget)> = layout
            .click_targets
            .iter()
            .map(|(r, t)| (&paragraph[r.clone()], t.clone()))
            .collect();

        // Bare "2" right after "Theorem" expands to "Theorem 2", skips "2 hours", keeps "[1]"
        // as Citation, and highlights the external URL.
        assert_eq!(
            extracted,
            vec![
                (
                    "Theorem 2",
                    InlineClickTarget::InternalLink {
                        source_page: 0,
                        link_index: 0,
                        target_page: 1,
                        target_y: Some(0.35),
                    }
                ),
                ("[1]", InlineClickTarget::Citation(1)),
                (
                    "https://example.org/proof.",
                    InlineClickTarget::ExternalLink {
                        source_page: 0,
                        link_index: 1,
                        url: "https://example.org/proof".to_owned(),
                    }
                ),
            ]
        );
    }

    #[test]
    fn reading_destination_matches_snippet_heading_and_proportional_y() {
        let anchors = vec![
            ReadingBlockAnchor {
                child_index: 0,
                page_index: 0,
                heading: Some("Paper Title".into()),
            },
            ReadingBlockAnchor {
                child_index: 1,
                page_index: 1,
                heading: Some("2 Main Results".into()),
            },
            ReadingBlockAnchor {
                child_index: 2,
                page_index: 1,
                heading: None,
            },
            ReadingBlockAnchor {
                child_index: 3,
                page_index: 1,
                heading: None,
            },
        ];
        let texts = vec![
            "paper title".to_owned(),
            "2 main results".to_owned(),
            "preliminary discussion before the theorem".to_owned(),
            "theorem 1 every convergent sequence is bounded".to_owned(),
        ];

        // Snippet match lands directly on the Theorem 1 paragraph (child 3).
        let by_snippet = match_reading_destination(
            &anchors,
            &texts,
            &ReadingOutlineRequest {
                title: String::new(),
                page: 1,
                y_frac: Some(0.75),
                snippet: Some("Theorem 1. Every convergent".to_owned()),
            },
        );
        assert_eq!(by_snippet, Some(3));

        // Heading match lands on the heading (child 1).
        let by_heading = match_reading_destination(
            &anchors,
            &texts,
            &ReadingOutlineRequest {
                title: "2 Main Results".to_owned(),
                page: 1,
                y_frac: Some(0.1),
                snippet: None,
            },
        );
        assert_eq!(by_heading, Some(1));

        // Without snippet or heading, proportional y_frac selects the matching slice of page 1.
        let by_y = match_reading_destination(
            &anchors,
            &texts,
            &ReadingOutlineRequest {
                title: String::new(),
                page: 1,
                y_frac: Some(0.85),
                snippet: None,
            },
        );
        assert_eq!(by_y, Some(3));
    }

    #[test]
    fn reading_view_cache_reuses_and_invalidates_across_tiers() {
        let doc = PdfDocumentData::load(None, "Demo Paper");
        let opts = ReadingViewOptions::default();
        let accent: Hsla = rgb(0x2563EB).into();
        let fig_teal: Hsla = rgb(0x0D9488).into();
        let amber: Hsla = rgb(0xF59E0B).into();

        let mut figures = vec![ReadingFigureAsset {
            label: "Figure 1".into(),
            kind: "figure".into(),
            number: 1,
            page_index: 1,
            caption: "Architecture diagram.".into(),
            image: None,
        }];
        let mut links: Vec<Vec<PdfLinkHit>> = vec![Vec::new(); doc.page_count()];

        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        cache.ensure_tier_b(Some(&doc), &[], "", PageAppearance::Normal, accent, fig_teal, amber);
        cache.ensure_layout(&opts, 1100.0, 1.0);
        let (a0, b0, l0) = (cache.tier_a_gen, cache.tier_b_gen, cache.layout_gen);
        assert_eq!((a0, b0, l0), (1, 1, 1));

        // Identical inputs reuse all three tiers with zero rebuilds.
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        cache.ensure_tier_b(Some(&doc), &[], "", PageAppearance::Normal, accent, fig_teal, amber);
        cache.ensure_layout(&opts, 1100.0, 1.0);
        assert_eq!((cache.tier_a_gen, cache.tier_b_gen, cache.layout_gen), (a0, b0, l0));

        // Changing find_query or annotations invalidates Tier B only (Tier A & layout stay cached).
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        cache.ensure_tier_b(Some(&doc), &[], "neural", PageAppearance::Normal, accent, fig_teal, amber);
        cache.ensure_layout(&opts, 1100.0, 1.0);
        assert_eq!(cache.tier_a_gen, a0);
        assert_eq!(cache.tier_b_gen, b0 + 1);
        assert_eq!(cache.layout_gen, l0);

        let b1 = cache.tier_b_gen;
        let ann = ReaderAnnotation {
            id: "A1".into(),
            annotation_type: "highlight".into(),
            text: Some("clinical".into()),
            comment: String::new(),
            color: "#ffd400".into(),
            page_index: 0,
            rects: Vec::new(),
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        cache.ensure_tier_b(Some(&doc), &[ann], "neural", PageAppearance::Dark, accent, fig_teal, amber);
        assert_eq!(cache.tier_a_gen, a0);
        assert_eq!(cache.tier_b_gen, b1 + 1);

        // Changing font size invalidates layout height cache only.
        let mut larger_opts = opts.clone();
        larger_opts.font_size = 20.0;
        cache.ensure_layout(&larger_opts, 1100.0, 1.0);
        assert_eq!(cache.tier_a_gen, a0);
        assert_eq!(cache.layout_gen, l0 + 1);

        // Async figure image arrival (None -> Some) MUST invalidate Tier A (and cascade to Tier B & layout).
        let rgba = image::RgbaImage::from_raw(2, 2, vec![255u8; 16]).expect("2x2 rgba");
        let img = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)]));
        figures[0].image = Some(img);
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        cache.ensure_tier_b(Some(&doc), &[], "neural", PageAppearance::Dark, accent, fig_teal, amber);
        cache.ensure_layout(&larger_opts, 1100.0, 1.0);
        assert_eq!(cache.tier_a_gen, a0 + 1);
        assert_eq!(cache.tier_b_gen, b1 + 2);
        assert_eq!(cache.layout_gen, l0 + 2);

        // Adding a page link also invalidates Tier A.
        let a_after_fig = cache.tier_a_gen;
        if let Some(p0) = links.first_mut() {
            p0.push(PdfLinkHit {
                page_index: 0,
                rect: crate::pdf_engine::NormalizedRect {
                    x: 0.1,
                    y: 0.1,
                    w: 0.1,
                    h: 0.02,
                },
                target_url: "https://example.org".into(),
                target_page: None,
                target_y: None,
            });
        }
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        assert_eq!(cache.tier_a_gen, a_after_fig + 1);
    }

    #[test]
    fn fast_inline_spans_filter_annotations_by_page_and_preserve_utf8_boundaries() {
        let text = "Über-fast  reflow cites Theorem 2 and Café-style rendering across pages.";
        let ann_same_page = ReaderAnnotation {
            id: "P0".into(),
            annotation_type: "highlight".into(),
            text: Some("Café-style".into()),
            comment: String::new(),
            color: "#ffd400".into(),
            page_index: 0,
            rects: Vec::new(),
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let ann_next_page = ReaderAnnotation {
            id: "P1".into(),
            annotation_type: "underline".into(),
            text: Some("across pages".into()),
            comment: String::new(),
            color: "#2ea8e5".into(),
            page_index: 1,
            rects: Vec::new(),
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let ann_distant_page = ReaderAnnotation {
            id: "P5".into(),
            annotation_type: "highlight".into(),
            text: Some("Über-fast".into()),
            comment: String::new(),
            color: "#ff6666".into(),
            page_index: 5,
            rects: Vec::new(),
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };

        let layout = build_inline_text_spans(
            text,
            0,
            "rendering",
            &[ann_same_page, ann_next_page, ann_distant_page],
            &HashMap::new(),
            &[],
            &[],
            rgb(0x2563EB).into(),
            rgb(0x0D9488).into(),
            rgb(0xF59E0B).into(),
            PageAppearance::Normal,
        );

        let highlighted_slices: Vec<&str> = layout
            .highlights
            .iter()
            .map(|(r, _)| &text[r.clone()])
            .collect();
        assert!(
            highlighted_slices.contains(&"Café-style"),
            "same-page annotation must match: {highlighted_slices:?}"
        );
        assert!(
            highlighted_slices.contains(&"across pages"),
            "page_index + 1 stitched annotation must match: {highlighted_slices:?}"
        );
        assert!(
            highlighted_slices.contains(&"rendering"),
            "search query must match: {highlighted_slices:?}"
        );
        assert!(
            !highlighted_slices.contains(&"Über-fast"),
            "distant-page annotation must be skipped: {highlighted_slices:?}"
        );

        // Verify WhitespaceFoldedText handles multi-byte UTF-8 and collapsed whitespace runs.
        let ws = WhitespaceFoldedText::new(text);
        let found = ws.find_ranges(text, "über-fast reflow");
        assert_eq!(found.len(), 1);
        assert_eq!(&text[found[0].clone()], "Über-fast  reflow");
    }

    #[test]
    fn virtualized_visible_slice_handles_small_large_and_unmeasured_viewports() {
        // Small document (<= 40 items) with unmeasured viewport renders every item.
        let small = vec![100.0f32; 25];
        let small_slice = compute_visible_slice(&small, 0.0, 0.0, 600.0, 800.0);
        assert_eq!((small_slice.start, small_slice.end), (0, 25));
        assert_eq!(small_slice.top_spacer, 0.0);
        assert_eq!(small_slice.bottom_spacer, 0.0);
        assert_eq!(small_slice.total_height, 2500.0);

        // Large document (> 40 items) with unmeasured viewport mounts a bounded initial window.
        let large = vec![100.0f32; 200];
        let init_slice = compute_visible_slice(&large, 0.0, 0.0, 600.0, 800.0);
        assert_eq!(init_slice.start, 0);
        assert!(init_slice.end < 50 && init_slice.end >= 20);
        let init_vis: f32 = large[init_slice.start..init_slice.end].iter().sum();
        assert!((init_slice.top_spacer + init_vis + init_slice.bottom_spacer - init_slice.total_height).abs() < 1e-2);

        // Scrolled to middle of a large document with real viewport height.
        let mid = compute_visible_slice(&large, 8000.0, 700.0, 600.0, 800.0);
        assert!(mid.start > 60 && mid.start < 80, "got mid={mid:?}");
        assert!(mid.end > 90 && mid.end < 110, "got mid={mid:?}");
        let mid_vis: f32 = large[mid.start..mid.end].iter().sum();
        assert!((mid.top_spacer + mid_vis + mid.bottom_spacer - mid.total_height).abs() < 1e-2);

        // Scrolled past the very bottom still mounts the last item without panicking.
        let end = compute_visible_slice(&large, 99_999.0, 700.0, 600.0, 800.0);
        assert_eq!(end.end, 200);
        assert_eq!(end.start, 199);
        assert_eq!(end.bottom_spacer, 0.0);
    }

    #[test]
    fn virtualized_references_and_outline_jump_offsets_resolve_offscreen_targets() {
        // Build a synthetic multi-page doc with headings, paragraphs, and numbered references.
        let p0 = vec![
            mk_word("1.", 0.10, 0.12, 0.03, 0.024, 0),
            mk_word("Introduction", 0.14, 0.12, 0.16, 0.024, 0),
            mk_word("Body", 0.10, 0.22, 0.06, 0.015, 1),
            mk_word("text", 0.17, 0.22, 0.05, 0.015, 1),
            mk_word("cites", 0.23, 0.22, 0.06, 0.015, 1),
            mk_word("[2].", 0.30, 0.22, 0.04, 0.015, 1),
        ];
        let p1 = vec![
            mk_word("References", 0.10, 0.10, 0.14, 0.024, 0),
            mk_word("[1]", 0.10, 0.18, 0.04, 0.014, 1),
            mk_word("Alpha", 0.15, 0.18, 0.07, 0.014, 1),
            mk_word("et", 0.23, 0.18, 0.03, 0.014, 1),
            mk_word("al.", 0.27, 0.18, 0.04, 0.014, 1),
            mk_word("(2020).", 0.32, 0.18, 0.08, 0.014, 1),
            mk_word("First", 0.41, 0.18, 0.06, 0.014, 1),
            mk_word("paper.", 0.48, 0.18, 0.08, 0.014, 1),
            mk_word("[2]", 0.10, 0.26, 0.04, 0.014, 2),
            mk_word("Beta", 0.15, 0.26, 0.06, 0.014, 2),
            mk_word("et", 0.22, 0.26, 0.03, 0.014, 2),
            mk_word("al.", 0.26, 0.26, 0.04, 0.014, 2),
            mk_word("(2024).", 0.31, 0.26, 0.08, 0.014, 2),
            mk_word("Second", 0.40, 0.26, 0.08, 0.014, 2),
            mk_word("paper.", 0.49, 0.26, 0.08, 0.014, 2),
        ];
        let doc = mk_doc(vec![p0, p1]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Test Study", Some(&doc), &[], &[]);
        cache.ensure_layout(&ReadingViewOptions::default(), 1000.0, 1.0);

        let model = cache.tier_a.as_ref().expect("tier A built");
        let heights = cache.heights.borrow();
        let tops = compute_child_tops(&heights.item_heights);
        assert_eq!(tops.len(), model.items.len());
        for w in tops.windows(2) {
            assert!(w[1] > w[0], "cumulative item tops must strictly increase: {tops:?}");
        }

        // References are split into individual virtualized items with exact index lookup.
        let ref1_idx = *model
            .ref_index_to_item_idx
            .get(&1)
            .expect("reference 1 mapped");
        let ref2_idx = *model
            .ref_index_to_item_idx
            .get(&2)
            .expect("reference 2 mapped");
        assert!(ref2_idx > ref1_idx);

        // Outline match resolves both "Introduction" and "References" headings.
        let intro_idx = match_outline_to_reading_anchor(&model.anchors, "Introduction", 0)
            .expect("Introduction matched");
        let refs_idx = match_outline_to_reading_anchor(&model.anchors, "References", 1)
            .expect("References matched");
        assert!(refs_idx > intro_idx);
        assert!(ref1_idx > refs_idx);

        // Offscreen jump offset for reference 2 exceeds reference 1 and Introduction.
        let intro_y = reading_scroll_offset_for_child(intro_idx, tops[intro_idx], None);
        let ref1_y = reading_scroll_offset_for_child(ref1_idx, tops[ref1_idx], None);
        let ref2_y = reading_scroll_offset_for_child(ref2_idx, tops[ref2_idx], None);
        assert!(ref2_y > ref1_y && ref1_y > intro_y);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "manual speed benchmark: cargo test --offline -p zn-ui-reader perf_benchmark_reading_view_and_pdf_raster -- --ignored --nocapture"]
    fn perf_benchmark_reading_view_and_pdf_raster() {
        use std::time::Instant;

        let accent: Hsla = rgb(0x2563EB).into();
        let fig_teal: Hsla = rgb(0x0D9488).into();
        let amber: Hsla = rgb(0xF59E0B).into();
        let opts = ReadingViewOptions::default();

        // 1. Real bundled demo-article.pdf
        let demo_doc = PdfDocumentData::load(None, "Demo Paper");
        let demo_links: Vec<Vec<PdfLinkHit>> = demo_doc
            .extract_pdf_links()
            .into_iter()
            .enumerate()
            .map(|(p, links)| {
                links
                    .into_iter()
                    .map(|l| match l.target {
                        crate::pdf_engine::PdfLinkTarget::Uri(u) => PdfLinkHit {
                            page_index: p,
                            rect: l.rect,
                            target_url: u,
                            target_page: None,
                            target_y: None,
                        },
                        crate::pdf_engine::PdfLinkTarget::Page { page, y_frac } => PdfLinkHit {
                            page_index: p,
                            rect: l.rect,
                            target_url: String::new(),
                            target_page: Some(page),
                            target_y: y_frac,
                        },
                    })
                    .collect()
            })
            .collect();
        let demo_anns: Vec<ReaderAnnotation> = (0..10)
            .map(|i| ReaderAnnotation {
                id: format!("D{i}"),
                annotation_type: "highlight".into(),
                text: Some("transplant".into()),
                comment: String::new(),
                color: "#ffd400".into(),
                page_index: i % demo_doc.page_count().max(1),
                rects: Vec::new(),
                author_name: String::new(),
                tags: Vec::new(),
                ink_paths: Vec::new(),
            })
            .collect();

        let demo_iters = 10usize;
        let t0 = Instant::now();
        let mut demo_block_count = 0usize;
        for _ in 0..demo_iters {
            let blocks = build_structured_blocks(&demo_doc);
            let link_candidates = build_reading_link_candidates(&demo_doc, &demo_links);
            let fig_lookup = HashMap::new();
            let ref_lookup: Vec<(usize, String)> = Vec::new();
            demo_block_count = blocks.len();
            for b in &blocks {
                if let ReflowBlock::Paragraph {
                    page_index, text, ..
                } = b
                {
                    let _ = build_inline_text_spans(
                        text,
                        *page_index,
                        "",
                        &demo_anns,
                        &fig_lookup,
                        &ref_lookup,
                        &link_candidates,
                        accent,
                        fig_teal,
                        amber,
                        PageAppearance::Normal,
                    );
                }
            }
        }
        let demo_before_ms = t0.elapsed().as_secs_f64() * 1000.0 / demo_iters as f64;

        let mut demo_cache = ReadingViewCache::default();
        demo_cache.ensure_tier_a("Demo Paper", Some(&demo_doc), &[], &demo_links);
        demo_cache.ensure_tier_b(Some(&demo_doc), &demo_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
        demo_cache.ensure_layout(&opts, 1100.0, 1.0);
        let demo_total_items = demo_cache.tier_a.as_ref().map_or(0, |m| m.items.len());

        let scroll_iters = 200usize;
        let mut demo_mounted_sum = 0usize;
        let t1 = Instant::now();
        for i in 0..scroll_iters {
            demo_cache.ensure_tier_a("Demo Paper", Some(&demo_doc), &[], &demo_links);
            demo_cache.ensure_tier_b(Some(&demo_doc), &demo_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
            demo_cache.ensure_layout(&opts, 1100.0, 1.0);
            let heights = demo_cache.heights.borrow();
            let slice = compute_visible_slice(
                &heights.item_heights,
                (i as f32) * 45.0,
                760.0,
                600.0,
                800.0,
            );
            demo_mounted_sum += slice.end - slice.start;
        }
        let demo_after_ms = t1.elapsed().as_secs_f64() * 1000.0 / scroll_iters as f64;

        // 2. Large 20-page academic paper (160 paragraphs, 80 refs, 40 links, 30 annotations)
        let mut pages = Vec::new();
        for p in 0..16usize {
            let mut words = Vec::new();
            let mut line_idx = 0u32;
            words.push(mk_word(&format!("{}.", p + 1), 0.10, 0.10, 0.03, 0.022, line_idx));
            words.push(mk_word("Section", 0.14, 0.10, 0.09, 0.022, line_idx));
            words.push(mk_word("Analysis", 0.24, 0.10, 0.11, 0.022, line_idx));
            line_idx += 1;
            for para in 0..10usize {
                let base_y = 0.14 + (para as f32) * 0.078;
                for row in 0..3usize {
                    let y = base_y + (row as f32) * 0.018;
                    let tokens = [
                        "Clinical", "outcomes", "in", "cohort", "studies", "show", "marked",
                        "survival", "gains", "as", "reported", "by", "[12, 15]", "and",
                        "Figure", "1.",
                    ];
                    for (j, tok) in tokens.iter().enumerate() {
                        words.push(mk_word(tok, 0.10 + (j as f32) * 0.05, y, 0.045, 0.013, line_idx));
                    }
                    line_idx += 1;
                }
            }
            pages.push(words);
        }
        for rp in 0..4usize {
            let mut words = Vec::new();
            let mut line_idx = 0u32;
            if rp == 0 {
                words.push(mk_word("References", 0.10, 0.08, 0.14, 0.024, line_idx));
                line_idx += 1;
            }
            for k in 0..20usize {
                let ref_num = rp * 20 + k + 1;
                let y = 0.12 + (k as f32) * 0.04;
                let num = format!("[{ref_num}]");
                let toks = [num.as_str(), "Smith", "et", "al.", "(2022).", "Transplant", "survival", "analysis."];
                for (j, tok) in toks.iter().enumerate() {
                    words.push(mk_word(tok, 0.10 + (j as f32) * 0.08, y, 0.07, 0.013, line_idx));
                }
                line_idx += 1;
            }
            pages.push(words);
        }
        let big_doc = mk_doc(pages);
        let big_links: Vec<Vec<PdfLinkHit>> = (0..big_doc.page_count())
            .map(|p| {
                vec![
                    PdfLinkHit {
                        page_index: p,
                        rect: crate::pdf_engine::NormalizedRect { x: 0.10, y: 0.14, w: 0.25, h: 0.02 },
                        target_url: "https://example.org/study".into(),
                        target_page: None,
                        target_y: None,
                    },
                    PdfLinkHit {
                        page_index: p,
                        rect: crate::pdf_engine::NormalizedRect { x: 0.55, y: 0.22, w: 0.12, h: 0.02 },
                        target_url: String::new(),
                        target_page: Some(16),
                        target_y: Some(0.2),
                    },
                ]
            })
            .collect();
        let big_anns: Vec<ReaderAnnotation> = (0..30)
            .map(|i| ReaderAnnotation {
                id: format!("B{i}"),
                annotation_type: "highlight".into(),
                text: Some("survival gains".into()),
                comment: String::new(),
                color: "#ffd400".into(),
                page_index: i % 16,
                rects: Vec::new(),
                author_name: String::new(),
                tags: Vec::new(),
                ink_paths: Vec::new(),
            })
            .collect();

        let big_iters = 5usize;
        let t2 = Instant::now();
        let mut big_block_count = 0usize;
        for _ in 0..big_iters {
            let blocks = build_structured_blocks(&big_doc);
            let link_candidates = build_reading_link_candidates(&big_doc, &big_links);
            let fig_lookup = HashMap::new();
            let ref_lookup: Vec<(usize, String)> = Vec::new();
            big_block_count = blocks.len();
            for b in &blocks {
                if let ReflowBlock::Paragraph {
                    page_index, text, ..
                } = b
                {
                    let _ = build_inline_text_spans(
                        text,
                        *page_index,
                        "",
                        &big_anns,
                        &fig_lookup,
                        &ref_lookup,
                        &link_candidates,
                        accent,
                        fig_teal,
                        amber,
                        PageAppearance::Normal,
                    );
                }
            }
        }
        let big_before_ms = t2.elapsed().as_secs_f64() * 1000.0 / big_iters as f64;

        let mut big_cache = ReadingViewCache::default();
        let t_cold = Instant::now();
        big_cache.ensure_tier_a("20-Page Paper", Some(&big_doc), &[], &big_links);
        big_cache.ensure_tier_b(Some(&big_doc), &big_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
        big_cache.ensure_layout(&opts, 1100.0, 1.0);
        let big_cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
        let big_total_items = big_cache.tier_a.as_ref().map_or(0, |m| m.items.len());

        let mut big_mounted_sum = 0usize;
        let t3 = Instant::now();
        for i in 0..scroll_iters {
            big_cache.ensure_tier_a("20-Page Paper", Some(&big_doc), &[], &big_links);
            big_cache.ensure_tier_b(Some(&big_doc), &big_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
            big_cache.ensure_layout(&opts, 1100.0, 1.0);
            let heights = big_cache.heights.borrow();
            let slice = compute_visible_slice(
                &heights.item_heights,
                (i as f32) * 120.0,
                760.0,
                600.0,
                800.0,
            );
            big_mounted_sum += slice.end - slice.start;
        }
        let big_after_ms = t3.elapsed().as_secs_f64() * 1000.0 / scroll_iters as f64;

        // 3. Parallel vs sequential PDF rasterization on demo-article.pdf
        let raster_pages = demo_doc.page_count().min(6);
        let t_seq = Instant::now();
        for p in 0..raster_pages {
            let _ = crate::pdf_engine::rasterize_page(
                &demo_doc.bytes,
                p,
                1.5,
                0,
                PageAppearance::Normal,
            );
        }
        let seq_ms = t_seq.elapsed().as_secs_f64() * 1000.0;

        let t_par = Instant::now();
        std::thread::scope(|s| {
            for p in 0..raster_pages {
                let bytes = Arc::clone(&demo_doc.bytes);
                s.spawn(move || {
                    let _ = crate::pdf_engine::rasterize_page(
                        &bytes,
                        p,
                        1.5,
                        0,
                        PageAppearance::Normal,
                    );
                });
            }
        });
        let par_ms = t_par.elapsed().as_secs_f64() * 1000.0;

        println!("BENCH_JSON={{\"demo_pages\":{},\"demo_blocks\":{},\"demo_total_items\":{},\"demo_avg_mounted\":{:.1},\"demo_before_ms\":{:.3},\"demo_after_ms\":{:.4},\"big_pages\":{},\"big_blocks\":{},\"big_total_items\":{},\"big_avg_mounted\":{:.1},\"big_before_ms\":{:.3},\"big_cold_ms\":{:.3},\"big_after_ms\":{:.4},\"pdf_pages\":{},\"pdf_seq_ms\":{:.2},\"pdf_par_ms\":{:.2}}}",
            demo_doc.page_count(),
            demo_block_count,
            demo_total_items,
            demo_mounted_sum as f64 / scroll_iters as f64,
            demo_before_ms,
            demo_after_ms,
            big_doc.page_count(),
            big_block_count,
            big_total_items,
            big_mounted_sum as f64 / scroll_iters as f64,
            big_before_ms,
            big_cold_ms,
            big_after_ms,
            raster_pages,
            seq_ms,
            par_ms,
        );
    }

    #[test]
    fn inline_links_preview_only_on_right_click_while_citations_and_figures_hover() {
        let internal = InlineClickTarget::InternalLink {
            source_page: 0,
            link_index: 2,
            target_page: 3,
            target_y: Some(0.42),
        };
        let external = InlineClickTarget::ExternalLink {
            source_page: 0,
            link_index: 5,
            url: "https://example.org/paper".to_owned(),
        };
        let citation = InlineClickTarget::Citation(4);
        let figure = InlineClickTarget::FigureMention {
            label: "Figure 2".to_owned(),
            page_index: 1,
        };

        // Hovering links never produces a hover action; citations and figures still do.
        assert_eq!(resolve_inline_hover_action(&internal, "Theorem 1", 100.0, 200.0), None);
        assert_eq!(resolve_inline_hover_action(&external, "example.org", 100.0, 200.0), None);
        assert!(matches!(
            resolve_inline_hover_action(&citation, "[4]", 100.0, 200.0),
            Some(ReadingViewAction::HoverCitation { ref_indices, .. }) if ref_indices == vec![4]
        ));
        assert!(matches!(
            resolve_inline_hover_action(&figure, "Figure 2", 100.0, 200.0),
            Some(ReadingViewAction::HoverFigure { label, page_index: 1, .. }) if label == "Figure 2"
        ));

        // Right-clicking links emits pinned preview actions with pointer coordinates;
        // citations and figures do not emit link previews on right-click.
        assert_eq!(
            resolve_inline_right_click_action(&internal, 310.0, 220.0),
            Some(ReadingViewAction::PreviewInternalLink {
                source_page: 0,
                link_index: 2,
                target_page: 3,
                target_y: Some(0.42),
                x: 310.0,
                y: 220.0,
            })
        );
        assert_eq!(
            resolve_inline_right_click_action(&external, 410.0, 260.0),
            Some(ReadingViewAction::PreviewExternalLink {
                source_page: 0,
                link_index: 5,
                url: "https://example.org/paper".to_owned(),
                x: 410.0,
                y: 260.0,
            })
        );
        assert_eq!(resolve_inline_right_click_action(&citation, 100.0, 200.0), None);
        assert_eq!(resolve_inline_right_click_action(&figure, 100.0, 200.0), None);
    }

    fn mk_sentence_line(words: &[&str], y: f32, line: u32) -> Vec<TextWord> {
        let mut x = 0.12f32;
        words
            .iter()
            .map(|&t| {
                let w = ((t.chars().count() as f32) * 0.011).clamp(0.03, 0.16);
                let word = mk_word(t, x, y, w, 0.016, line);
                x += w + 0.014;
                word
            })
            .collect()
    }

    #[test]
    fn find_reading_view_sentence_match_exact_same_page_utf8_range() {
        let mut p0 = mk_sentence_line(
            &["Clinical", "studies", "evaluate", "neural", "models."],
            0.20,
            1,
        );
        p0.extend(mk_sentence_line(
            &["Second", "sentence", "reports", "accurate", "results."],
            0.222,
            2,
        ));
        let doc = mk_doc(vec![p0]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Clinical Paper", Some(&doc), &[], &[]);

        let (child_idx, span_slot, range) = find_reading_view_sentence_match(
            &cache,
            0,
            "Second sentence reports accurate results.",
        )
        .expect("exact sentence on page 0 should match");

        let model = cache.tier_a.as_ref().expect("tier_a built");
        match model.items.get(child_idx) {
            Some(CachedReadingItem::Paragraph {
                text,
                span_slot: slot,
                ..
            }) => {
                assert_eq!(*slot, span_slot);
                assert!(text.is_char_boundary(range.start));
                assert!(text.is_char_boundary(range.end));
                assert_eq!(&text[range], "Second sentence reports accurate results.");
            }
            other => panic!("expected Paragraph at child_idx {child_idx}, got {other:?}"),
        }
    }

    #[test]
    fn find_reading_view_sentence_match_handles_whitespace_hyphenation_and_non_ascii() {
        let mut p0 = mk_sentence_line(
            &[
                "Multi-modal",
                "clinical",
                "transformers",
                "achieve",
                "state-of-the-art",
                "accuracy.",
            ],
            0.20,
            1,
        );
        p0.extend(mk_sentence_line(
            &[
                "Über",
                "die",
                "café-Methode",
                "(Müller,",
                "2024):",
                // As they stand on the page, from the left.
                "مهمة.",
                "نتائج",
            ],
            0.222,
            2,
        ));
        let doc = mk_doc(vec![p0]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Multilingual Paper", Some(&doc), &[], &[]);
        let model = cache.tier_a.as_ref().expect("tier_a built");

        let (child_a, _slot_a, range_a) = find_reading_view_sentence_match(
            &cache,
            0,
            "  MULTI-\nMODAL   clinical transformers achieve state of the art accuracy. ",
        )
        .expect("hyphenation and whitespace differences should still match");
        let Some(CachedReadingItem::Paragraph { text: text_a, .. }) = model.items.get(child_a)
        else {
            panic!("expected paragraph");
        };
        assert!(text_a.is_char_boundary(range_a.start));
        assert!(text_a.is_char_boundary(range_a.end));
        assert_eq!(
            &text_a[range_a],
            "Multi-modal clinical transformers achieve state-of-the-art accuracy."
        );

        let (child_b, _slot_b, range_b) = find_reading_view_sentence_match(
            &cache,
            0,
            "Über die café-Methode (Müller, 2024): نتائج مهمة.",
        )
        .expect("non-ASCII and RTL sentence should match");
        let Some(CachedReadingItem::Paragraph { text: text_b, .. }) = model.items.get(child_b)
        else {
            panic!("expected paragraph");
        };
        assert!(text_b.is_char_boundary(range_b.start));
        assert!(text_b.is_char_boundary(range_b.end));
        assert_eq!(
            &text_b[range_b],
            "Über die café-Methode (Müller, 2024): نتائج مهمة."
        );
    }

    #[test]
    fn find_reading_view_sentence_match_handles_cross_page_and_absent_sentence() {
        let empty_cache = ReadingViewCache::default();
        assert_eq!(
            find_reading_view_sentence_match(&empty_cache, 0, "Any sentence."),
            None
        );

        let p0 = vec![
            mk_word("This", 0.12, 0.20, 0.05, 0.016, 1),
            mk_word("paragraph", 0.18, 0.20, 0.10, 0.016, 1),
            mk_word("conti-", 0.29, 0.20, 0.08, 0.016, 1),
        ];
        let p1 = vec![
            mk_word("nues", 0.12, 0.12, 0.06, 0.016, 1),
            mk_word("seamlessly", 0.19, 0.12, 0.12, 0.016, 1),
            mk_word("across", 0.32, 0.12, 0.07, 0.016, 1),
            mk_word("pages.", 0.40, 0.12, 0.07, 0.016, 1),
        ];
        let doc = mk_doc(vec![p0, p1]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Cross Page Paper", Some(&doc), &[], &[]);

        // Even when Read Aloud reports page 1 for a paragraph stitched onto page 0, the ±1 page
        // lookup finds it cleanly.
        let matched = find_reading_view_sentence_match(
            &cache,
            1,
            "This paragraph continues seamlessly across pages.",
        );
        assert!(
            matched.is_some(),
            "cross-page stitched paragraph should match"
        );

        // Absent, empty, and punctuation-only sentences return None without panicking.
        assert_eq!(
            find_reading_view_sentence_match(
                &cache,
                0,
                "Completely unrelated sentence absent from this paper."
            ),
            None
        );
        assert_eq!(find_reading_view_sentence_match(&cache, 0, "   "), None);
        assert_eq!(find_reading_view_sentence_match(&cache, 0, "—...!?"), None);
    }

    #[test]
    fn two_column_tight_gutter_keeps_columns_separate_with_roman_and_letter_headings() {
        // Simulates an APL Machine Learning two-column page where justified left-column text
        // reaches x = 0.488 and right-column text starts at x = 0.512 (gap = 0.024).
        let mk_row = |tokens: &[&str], x0: f32, x1: f32, y: f32, h: f32, line: u32| -> Vec<TextWord> {
            let n = tokens.len().max(1);
            let gap = 0.008f32;
            let total_gaps = gap * (n.saturating_sub(1)) as f32;
            let each_w = ((x1 - x0 - total_gaps) / n as f32).max(0.015);
            tokens
                .iter()
                .enumerate()
                .map(|(i, t)| mk_word(t, x0 + i as f32 * (each_w + gap), y, each_w, h, line))
                .collect()
        };

        let mut words = Vec::new();
        // Same-Y headings in left and right columns
        words.extend(mk_row(&["I.", "INTRODUCTION"], 0.06, 0.28, 0.14, 0.014, 1));
        words.extend(mk_row(
            &["B.", "AI,", "psychology,", "and", "quantum", "mechanics"],
            0.512,
            0.92,
            0.14,
            0.014,
            1,
        ));
        // Left & right column body rows at identical Y across the tight 0.488..0.512 gutter
        words.extend(mk_row(
            &["Can", "a", "robot", "differentiate", "lie", "from", "truth", "in", "media,", "social", "networks,", "and"],
            0.06,
            0.488,
            0.175,
            0.012,
            2,
        ));
        words.extend(mk_row(
            &["In", "recent", "years,41–44", "the", "impact", "of", "artificial", "intelligence", "on", "cognition"],
            0.512,
            0.94,
            0.175,
            0.012,
            2,
        ));
        words.extend(mk_row(
            &["public", "discourse", "across", "digital", "platforms", "worldwide?"],
            0.06,
            0.46,
            0.195,
            0.012,
            3,
        ));
        words.extend(mk_row(
            &["has", "prompted", "deep", "comparisons", "with", "human", "perception."],
            0.512,
            0.91,
            0.195,
            0.012,
            3,
        ));

        assert!(
            detect_two_column_layout(&words),
            "tight-gutter 2-column page must be detected as 2-column"
        );

        let doc = mk_doc(vec![words]);
        let blocks = build_structured_blocks(&doc);

        let intro_pos = blocks
            .iter()
            .position(|b| matches!(b, ReflowBlock::Heading { text, .. } if text == "I. INTRODUCTION"))
            .expect("expected standalone I. INTRODUCTION heading");
        let sub_pos = blocks
            .iter()
            .position(|b| {
                matches!(b, ReflowBlock::Heading { text, .. } if text == "B. AI, psychology, and quantum mechanics")
            })
            .expect("expected standalone B. AI, psychology, and quantum mechanics heading");
        assert!(
            intro_pos < sub_pos,
            "left column heading must precede right column heading: {blocks:?}"
        );

        let left_para_pos = blocks
            .iter()
            .position(|b| {
                matches!(b, ReflowBlock::Paragraph { text, .. }
                    if text.contains("social networks, and public discourse")
                        && !text.contains("recent years"))
            })
            .expect("expected uninterrupted left-column paragraph");
        let right_para_pos = blocks
            .iter()
            .position(|b| {
                matches!(b, ReflowBlock::Paragraph { text, inline_citations, .. }
                    if text.contains("In recent years, [41–44] the impact")
                        && !text.contains("social networks")
                        && inline_citations == &[41, 42, 43, 44])
            })
            .expect("expected uninterrupted right-column paragraph with separated citation");

        assert!(
            intro_pos < left_para_pos && left_para_pos < sub_pos && sub_pos < right_para_pos,
            "left column must finish completely before right column starts: {blocks:?}"
        );
    }

    #[test]
    fn asymmetric_elife_left_sidebar_is_not_woven_into_abstract_or_introduction() {
        let mk_row = |tokens: &[&str], x0: f32, x1: f32, y: f32, h: f32, line: u32| -> Vec<TextWord> {
            let n = tokens.len().max(1);
            let gap = 0.007f32;
            let total_gaps = gap * (n.saturating_sub(1)) as f32;
            let each_w = ((x1 - x0 - total_gaps) / n as f32).max(0.015);
            tokens
                .iter()
                .enumerate()
                .map(|(i, t)| mk_word(t, x0 + i as f32 * (each_w + gap), y, each_w, h, line))
                .collect()
        };

        let mut words = Vec::new();
        // Full-width top title spanning across sidebar and main column
        words.extend(mk_row(
            &["Neural", "Population", "Dynamics", "in", "Motor", "Cortex"],
            0.06,
            0.86,
            0.10,
            0.026,
            0,
        ));
        // Left metadata sidebar (x = 0.06..0.23, h = 0.010) alongside wide main column (x = 0.28..0.92, h = 0.014)
        words.extend(mk_row(&["*For", "correspondence:"], 0.06, 0.22, 0.20, 0.010, 1));
        words.extend(mk_row(&["Abstract"], 0.28, 0.40, 0.20, 0.016, 1));

        words.extend(mk_row(&["Competing", "interests:"], 0.06, 0.22, 0.23, 0.010, 2));
        words.extend(mk_row(
            &["Understanding", "neural", "activity", "across", "cortical", "ensembles"],
            0.28,
            0.90,
            0.23,
            0.014,
            2,
        ));

        words.extend(mk_row(&["declare", "that", "no", "competing"], 0.06, 0.23, 0.255, 0.010, 3));
        words.extend(mk_row(
            &["reveals", "structured", "low-dimensional", "motor", "trajectories."],
            0.28,
            0.88,
            0.255,
            0.014,
            3,
        ));

        words.extend(mk_row(&["interests", "exist."], 0.06, 0.19, 0.28, 0.010, 4));
        words.extend(mk_row(&["Introduction"], 0.28, 0.44, 0.31, 0.016, 5));

        words.extend(mk_row(&["Copyright", "2024", "Authors."], 0.06, 0.22, 0.34, 0.010, 6));
        words.extend(mk_row(
            &["Latent", "factor", "models", "capture", "neural", "population", "states", "(Cunningham"],
            0.28,
            0.92,
            0.34,
            0.014,
            6,
        ));

        words.extend(mk_row(
            &["under", "the", "Creative", "Commons", "License,"],
            0.06,
            0.235,
            0.365,
            0.010,
            7,
        ));
        words.extend(mk_row(
            &["and", "Yu,", "2014)", "across", "reaching", "tasks."],
            0.28,
            0.78,
            0.365,
            0.014,
            7,
        ));

        assert!(
            !detect_two_column_layout(&words),
            "asymmetric sidebar + 1-col body is not a balanced 2-column layout"
        );

        let doc = mk_doc(vec![words]);
        let blocks = build_structured_blocks(&doc);

        let abs_pos = blocks
            .iter()
            .position(|b| matches!(b, ReflowBlock::Heading { text, .. } if text == "Abstract"))
            .expect("expected Abstract heading");
        let abs_body_pos = blocks
            .iter()
            .position(|b| {
                matches!(b, ReflowBlock::Paragraph { text, .. }
                    if text.contains("Understanding neural activity across cortical ensembles reveals structured low-dimensional motor trajectories.")
                        && !text.contains("competing"))
            })
            .expect("expected clean uninterrupted Abstract paragraph");
        let intro_body_pos = blocks
            .iter()
            .position(|b| {
                matches!(b, ReflowBlock::Paragraph { text, .. }
                    if text.contains("(Cunningham and Yu, 2014)")
                        && !text.contains("Creative Commons"))
            })
            .expect("expected clean uninterrupted Introduction paragraph");
        let sidebar_pos = blocks
            .iter()
            .position(|b| {
                matches!(b, ReflowBlock::Paragraph { text, .. }
                    if text.contains("Competing interests:") || text.contains("Creative Commons"))
            })
            .expect("expected separate metadata sidebar block");

        assert!(
            abs_pos < abs_body_pos && abs_body_pos < intro_body_pos && intro_body_pos < sidebar_pos,
            "main body must appear cleanly before deferred metadata sidebar: {blocks:?}"
        );
    }

    #[test]
    fn body_sentences_with_superscripts_or_lowercase_starts_are_not_headings() {
        let p0 = vec![
            // Real section heading
            mk_word("1.", 0.10, 0.10, 0.03, 0.018, 0),
            mk_word("Introduction", 0.14, 0.10, 0.14, 0.018, 0),
            // Body line where one glued-superscript word has inflated height (0.019 vs body 0.013)
            mk_word("politics?10–12", 0.10, 0.16, 0.14, 0.019, 1),
            mk_word("natural", 0.25, 0.16, 0.08, 0.013, 1),
            mk_word("environments", 0.34, 0.16, 0.13, 0.013, 1),
            mk_word("on", 0.48, 0.16, 0.03, 0.013, 1),
            mk_word("the", 0.52, 0.16, 0.04, 0.013, 1),
            mk_word("ability", 0.57, 0.16, 0.07, 0.013, 1),
            mk_word("of", 0.65, 0.16, 0.03, 0.013, 1),
            mk_word("AI", 0.69, 0.16, 0.03, 0.013, 1),
            mk_word("to", 0.73, 0.16, 0.03, 0.013, 1),
            mk_word("see", 0.77, 0.16, 0.04, 0.013, 1),
            // Second body line (normal height)
            mk_word("like", 0.10, 0.185, 0.05, 0.013, 2),
            mk_word("a", 0.16, 0.185, 0.02, 0.013, 2),
            mk_word("human", 0.19, 0.185, 0.07, 0.013, 2),
            mk_word("has", 0.27, 0.185, 0.04, 0.013, 2),
            mk_word("grown", 0.32, 0.185, 0.06, 0.013, 2),
            mk_word("rapidly.", 0.39, 0.185, 0.08, 0.013, 2),
            // Footnote lines in smaller font must not drag body_h down
            mk_word("a", 0.10, 0.80, 0.01, 0.009, 3),
            mk_word("Footnote", 0.12, 0.80, 0.08, 0.009, 3),
            mk_word("one.", 0.21, 0.80, 0.04, 0.009, 3),
            mk_word("b", 0.10, 0.82, 0.01, 0.009, 4),
            mk_word("Footnote", 0.12, 0.82, 0.08, 0.009, 4),
            mk_word("two.", 0.21, 0.82, 0.04, 0.009, 4),
        ];

        let doc = mk_doc(vec![p0]);
        let blocks = build_structured_blocks(&doc);

        let headings: Vec<&str> = blocks
            .iter()
            .filter_map(|b| match b {
                ReflowBlock::Heading { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            headings,
            vec!["1. Introduction"],
            "only real section headings should be classified as Heading, got: {blocks:?}"
        );

        let has_body_para = blocks.iter().any(|b| {
            matches!(b, ReflowBlock::Paragraph { text, inline_citations, .. }
                if text.contains("politics? [10–12] natural environments")
                    && inline_citations == &[10, 11, 12])
        });
        assert!(has_body_para, "expected body paragraph with separated citation: {blocks:?}");
    }

    #[test]
    fn superscript_citation_numbers_separate_cleanly_without_gluing_to_words() {
        use crate::pdf_engine::NormalizedRect;

        let p0 = vec![
            // Line 1: separate elevated small superscript word "15" after "models", plus glued "vision,16"
            mk_word("Modern", 0.10, 0.20, 0.08, 0.014, 0),
            mk_word("models", 0.19, 0.20, 0.07, 0.014, 0),
            mk_word("15", 0.262, 0.196, 0.018, 0.009, 0),
            mk_word("study", 0.29, 0.20, 0.06, 0.014, 0),
            mk_word("vision,16", 0.36, 0.20, 0.09, 0.014, 0),
            mk_word("and", 0.46, 0.20, 0.04, 0.014, 0),
            mk_word("illusions22", 0.51, 0.197, 0.11, 0.017, 0),
            // Line 2: coalesced elevated range ("41", "–", "44") + non-citations that must stay intact
            mk_word("over", 0.10, 0.225, 0.05, 0.014, 1),
            mk_word("years,", 0.16, 0.225, 0.06, 0.014, 1),
            mk_word("41", 0.222, 0.221, 0.016, 0.009, 1),
            mk_word("–", 0.239, 0.221, 0.008, 0.009, 1),
            mk_word("44", 0.248, 0.221, 0.016, 0.009, 1),
            mk_word("using", 0.275, 0.225, 0.06, 0.014, 1),
            mk_word("ResNet50", 0.345, 0.225, 0.09, 0.014, 1),
            mk_word("and", 0.445, 0.225, 0.04, 0.014, 1),
            mk_word("3.14", 0.495, 0.225, 0.04, 0.014, 1),
            mk_word("in", 0.545, 0.225, 0.02, 0.014, 1),
            mk_word("COVID-19", 0.575, 0.225, 0.09, 0.014, 1),
            mk_word("trials.", 0.675, 0.225, 0.06, 0.014, 1),
        ];

        let doc = mk_doc(vec![p0]);
        let blocks = build_structured_blocks(&doc);
        assert_eq!(blocks.len(), 1, "expected 1 paragraph, got: {blocks:?}");
        let ReflowBlock::Paragraph {
            text,
            inline_citations,
            ..
        } = &blocks[0]
        else {
            panic!("expected Paragraph, got: {blocks:?}");
        };

        assert!(text.contains("models [15]"), "got: {text}");
        assert!(text.contains("vision, [16]"), "got: {text}");
        assert!(text.contains("illusions [22]"), "got: {text}");
        assert!(text.contains("years, [41–44]"), "got: {text}");
        assert!(text.contains("ResNet50"), "must not split model name: {text}");
        assert!(text.contains("3.14"), "must not split decimal: {text}");
        assert!(text.contains("COVID-19"), "must not split hyphenated name: {text}");
        assert_eq!(inline_citations, &[15, 16, 22, 41, 42, 43, 44]);

        // Native PDF link overlapping the trailing superscript of glued "illusions22" must link
        // only "[22]", never "illusions22".
        let links = vec![vec![PdfLinkHit {
            page_index: 0,
            rect: NormalizedRect {
                x: 0.59,
                y: 0.196,
                w: 0.03,
                h: 0.012,
            },
            target_url: "page:2".to_owned(),
            target_page: Some(1),
            target_y: Some(0.10),
        }]];
        let candidates = build_reading_link_candidates(&doc, &links);
        assert_eq!(candidates[0][0].link_text, "[22]");
        let layout = build_inline_text_spans(
            text,
            0,
            "",
            &[],
            &HashMap::new(),
            &[],
            &candidates,
            rgb(0x2563EB).into(),
            rgb(0x0D9488).into(),
            rgb(0xF59E0B).into(),
            PageAppearance::Normal,
        );
        for (range, _) in layout.click_targets.iter() {
            let span = &text[range.clone()];
            assert!(
                !span.contains("illusions") && !span.contains("models"),
                "word stem must never be included in citation link span: {span:?}"
            );
        }
    }

    #[test]
    fn rotated_vertical_margin_stamp_is_excluded_from_body_and_licence_line() {
        let mut words = vec![
            // Two-column body lines
            mk_word("Left", 0.08, 0.20, 0.06, 0.014, 1),
            mk_word("column", 0.15, 0.20, 0.08, 0.014, 1),
            mk_word("prose", 0.24, 0.20, 0.07, 0.014, 1),
            mk_word("continues", 0.32, 0.20, 0.11, 0.014, 1),
            mk_word("Right", 0.54, 0.20, 0.06, 0.014, 1),
            mk_word("column", 0.61, 0.20, 0.08, 0.014, 1),
            mk_word("prose", 0.70, 0.20, 0.07, 0.014, 1),
            mk_word("continues", 0.78, 0.20, 0.11, 0.014, 1),
            mk_word("Left", 0.08, 0.225, 0.06, 0.014, 2),
            mk_word("second", 0.15, 0.225, 0.08, 0.014, 2),
            mk_word("sentence", 0.24, 0.225, 0.10, 0.014, 2),
            mk_word("ends.", 0.35, 0.225, 0.06, 0.014, 2),
            mk_word("Right", 0.54, 0.225, 0.06, 0.014, 2),
            mk_word("second", 0.61, 0.225, 0.08, 0.014, 2),
            mk_word("sentence", 0.70, 0.225, 0.10, 0.014, 2),
            mk_word("ends.", 0.81, 0.225, 0.06, 0.014, 2),
            // Licence line near bottom
            mk_word("Licensed", 0.08, 0.88, 0.09, 0.012, 3),
            mk_word("under", 0.18, 0.88, 0.06, 0.012, 3),
            mk_word("Creative", 0.25, 0.88, 0.09, 0.012, 3),
            mk_word("Commons", 0.35, 0.88, 0.10, 0.012, 3),
            mk_word("Attribution", 0.46, 0.88, 0.11, 0.012, 3),
            mk_word("4.0.", 0.58, 0.88, 0.04, 0.012, 3),
        ];

        // Vertical download stamp stacked letter-by-letter along the right margin (x = 0.96).
        let stamp_chars = [
            "5", "M", "a", "r", "2", "0", "2", "5", "1", "5", ":", "0", "3", ":", "5", "8",
        ];
        for (idx, ch) in stamp_chars.iter().enumerate() {
            let y = 0.20 + idx as f32 * 0.011;
            words.push(mk_word(ch, 0.96, y, 0.012, 0.008, 100 + idx as u32));
        }

        // The vertical margin stamp must NOT break 2-column detection.
        assert!(
            detect_two_column_layout(&words),
            "2-column page with right-margin vertical stamp must still detect as 2-column"
        );

        let doc = mk_doc(vec![words]);
        let blocks = build_structured_blocks(&doc);
        let all_text: String = blocks
            .iter()
            .map(|b| match b {
                ReflowBlock::Heading { text, .. }
                | ReflowBlock::Paragraph { text, .. }
                | ReflowBlock::ReferenceListItem { text, .. } => text.as_str(),
                ReflowBlock::FigureCallout { caption, .. } => caption.as_str(),
                ReflowBlock::Table { .. } => "",
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            all_text.contains("Licensed under Creative Commons Attribution 4.0."),
            "licence line must stay intact: {all_text}"
        );
        assert!(
            !all_text.contains("5 M a r") && !all_text.contains("1 5 : 0 3 : 5 8"),
            "vertical margin stamp must be excluded from reflowed text: {all_text}"
        );
        assert!(
            all_text.contains("Left column prose continues Left second sentence ends."),
            "left column must stay cleanly grouped: {all_text}"
        );
        assert!(
            all_text.contains("Right column prose continues Right second sentence ends."),
            "right column must stay cleanly grouped: {all_text}"
        );
    }

    #[test]
    fn shared_page_layout_cache_reuses_invalidates_filters_vertical_and_sets_speech_breaks() {
        let cache = SharedPageLayoutCache::new();

        // Two-column page where left column ends mid-sentence and continues at top of right column,
        // plus an explicit `vertical: true` margin word that must be excluded immediately.
        let mut p0 = vec![
            mk_word("Left", 0.08, 0.20, 0.06, 0.014, 1),
            mk_word("column", 0.15, 0.20, 0.09, 0.014, 1),
            mk_word("introduces", 0.25, 0.20, 0.12, 0.014, 1),
            mk_word("the", 0.38, 0.20, 0.05, 0.014, 1),
            mk_word("Left", 0.08, 0.225, 0.06, 0.014, 2),
            mk_word("bottom", 0.15, 0.225, 0.09, 0.014, 2),
            mk_word("clause", 0.25, 0.225, 0.09, 0.014, 2),
            mk_word("without", 0.35, 0.225, 0.09, 0.014, 2),
            // Right column continues mid-sentence at top of column
            mk_word("stopping", 0.54, 0.20, 0.10, 0.014, 1),
            mk_word("before", 0.65, 0.20, 0.08, 0.014, 1),
            mk_word("the", 0.74, 0.20, 0.05, 0.014, 1),
            mk_word("column", 0.80, 0.20, 0.09, 0.014, 1),
            mk_word("break", 0.54, 0.225, 0.08, 0.014, 2),
            mk_word("finishes", 0.63, 0.225, 0.10, 0.014, 2),
            mk_word("cleanly.", 0.74, 0.225, 0.10, 0.014, 2),
        ];
        // Add an explicitly flagged vertical word inside the margin.
        let mut vert = mk_word("ARXIV:2501.00001", 0.02, 0.40, 0.015, 0.12, 99);
        vert.vertical = true;
        p0.push(vert);

        let first = analyze_page_layout_cached(&cache, 0, &p0);
        let second = analyze_page_layout_cached(&cache, 0, &p0);
        assert!(
            Arc::ptr_eq(&first, &second),
            "cache hit must return the exact same Arc<AnalyzedPageLayout>"
        );
        assert!(first.has_two_col(), "2-column page should set has_two_col");
        assert!(
            first
                .speech_lines()
                .iter()
                .all(|l| !l.text.contains("ARXIV")),
            "vertical: true words must be excluded from speech_lines"
        );
        assert_eq!(first.speech_lines().len(), 4);
        assert_eq!(first.speech_lines()[0].text, "Left column introduces the");
        assert_eq!(first.speech_lines()[1].text, "Left bottom clause without");
        assert_eq!(first.speech_lines()[2].text, "stopping before the column");
        assert!(
            !first.speech_lines()[2].force_break,
            "mid-sentence left->right column continuation must NOT force_break for zn_speech"
        );

        // Changing words.len() invalidates that page entry cleanly.
        let mut p0_extended = p0.clone();
        p0_extended.push(mk_word("Extra.", 0.54, 0.25, 0.08, 0.014, 3));
        let third = analyze_page_layout_cached(&cache, 0, &p0_extended);
        assert!(
            !Arc::ptr_eq(&first, &third),
            "words.len() change must recompute and replace cached layout"
        );

        // clear() purges all entries.
        cache.clear();
        let fourth = analyze_page_layout_cached(&cache, 0, &p0_extended);
        assert!(
            !Arc::ptr_eq(&third, &fourth),
            "clear() must evict cached layout"
        );
    }

    #[test]
    fn forward_selection_provenance_handles_duplicates_hyphenation_and_cross_page_stitch() {
        // Page 0: paragraph with duplicate phrase "neural models" and a hyphenated cross-page tail.
        let p0 = vec![
            mk_word("Early", 0.10, 0.18, 0.06, 0.015, 1),
            mk_word("neural", 0.17, 0.18, 0.08, 0.015, 1),
            mk_word("models", 0.26, 0.18, 0.08, 0.015, 1),
            mk_word("outperform", 0.35, 0.18, 0.12, 0.015, 1),
            mk_word("older", 0.48, 0.18, 0.06, 0.015, 1),
            mk_word("neural", 0.10, 0.205, 0.08, 0.015, 2),
            mk_word("models", 0.19, 0.205, 0.08, 0.015, 2),
            mk_word("and", 0.28, 0.205, 0.04, 0.015, 2),
            mk_word("conti-", 0.33, 0.205, 0.08, 0.015, 2),
        ];
        // Page 1: continuation of the hyphenated word.
        let p1 = vec![
            mk_word("nues", 0.10, 0.12, 0.06, 0.015, 1),
            mk_word("improving", 0.17, 0.12, 0.11, 0.015, 1),
            mk_word("accuracy.", 0.29, 0.12, 0.10, 0.015, 1),
        ];

        let doc = mk_doc(vec![p0, p1]);
        let mut cache = ReadingViewCache::default();
        let blocks = cache.selectable_blocks("Study", Some(&doc), &[], &[]);
        assert_eq!(blocks.len(), 1);
        let para_text = &blocks[0].text;
        assert_eq!(
            para_text,
            "Early neural models outperform older neural models and continues improving accuracy."
        );

        // 1. Select the SECOND occurrence of "neural models" -> must map ONLY to words (0, 5) and (0, 6).
        let second_start = para_text
            .rfind("neural models")
            .expect("second occurrence present");
        let second_end = second_start + "neural models".len();
        let sel_second = ReadingSelection {
            anchor_block: 0,
            anchor_offset: second_start,
            focus_block: 0,
            focus_offset: second_end,
            dragging: false,
            anchor_window_pos: (0.0, 0.0),
        };
        let (page, rects, words) = cache
            .pdf_provenance_for_selection(&sel_second, &blocks, |pg| {
                doc.page_words.get(pg).map(Vec::as_slice)
            })
            .expect("provenance must resolve for 2nd occurrence");
        assert_eq!(page, 0);
        assert_eq!(words, vec![(0, 5), (0, 6)]);
        assert_eq!(rects.len(), 1);
        assert!(
            (rects[0].y - 0.205).abs() < 0.002,
            "rect must be on line 2 (y=0.205), not line 1 (y=0.18): {rects:?}"
        );

        // 2. Select the cross-page hyphenated word "continues" -> must include BOTH (0, 8) and (1, 0).
        let cont_start = para_text.find("continues").expect("continues present");
        let cont_end = cont_start + "continues".len();
        let sel_hyphen = ReadingSelection {
            anchor_block: 0,
            anchor_offset: cont_start,
            focus_block: 0,
            focus_offset: cont_end,
            dragging: false,
            anchor_window_pos: (0.0, 0.0),
        };
        let (h_page, h_rects, h_words) = cache
            .pdf_provenance_for_selection(&sel_hyphen, &blocks, |pg| {
                doc.page_words.get(pg).map(Vec::as_slice)
            })
            .expect("hyphenated cross-page word must resolve");
        assert_eq!(h_page, 0);
        assert_eq!(h_words, vec![(0, 8), (1, 0)]);
        assert_eq!(h_rects.len(), 1);

        // 3. Select exclusively on the stitched page-1 continuation ("improving accuracy.") -> primary_page == 1.
        let p1_start = para_text.find("improving").expect("improving present");
        let sel_p1 = ReadingSelection {
            anchor_block: 0,
            anchor_offset: p1_start,
            focus_block: 0,
            focus_offset: para_text.len(),
            dragging: false,
            anchor_window_pos: (0.0, 0.0),
        };
        let (p1_page, p1_rects, p1_words) = cache
            .pdf_provenance_for_selection(&sel_p1, &blocks, |pg| {
                doc.page_words.get(pg).map(Vec::as_slice)
            })
            .expect("page-1 stitched selection must resolve to page 1");
        assert_eq!(p1_page, 1);
        assert_eq!(p1_words, vec![(1, 1), (1, 2)]);
        assert_eq!(p1_rects.len(), 1);
        assert!((p1_rects[0].y - 0.12).abs() < 0.002);
    }

    #[test]
    fn geometric_annotation_provenance_disambiguates_duplicates_and_supports_rect_only_annotations() {
        let p0 = vec![
            mk_word("Alpha", 0.10, 0.20, 0.07, 0.015, 1),
            mk_word("beta", 0.18, 0.20, 0.06, 0.015, 1),
            mk_word("gamma", 0.25, 0.20, 0.08, 0.015, 1),
            mk_word("versus", 0.34, 0.20, 0.07, 0.015, 1),
            mk_word("Alpha", 0.10, 0.23, 0.07, 0.015, 2),
            mk_word("beta", 0.18, 0.23, 0.06, 0.015, 2),
            mk_word("delta", 0.25, 0.23, 0.07, 0.015, 2),
            mk_word("AI", 0.33, 0.23, 0.03, 0.015, 2),
            mk_word("end.", 0.37, 0.23, 0.05, 0.015, 2),
        ];
        let doc = mk_doc(vec![p0]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Geo Study", Some(&doc), &[], &[]);

        // Annotation 1: duplicate phrase "Alpha beta" with rects ONLY over the 2nd occurrence (y=0.23).
        let ann_dup = ReaderAnnotation {
            id: "GEO_DUP".into(),
            annotation_type: "highlight".into(),
            text: Some("Alpha beta".into()),
            comment: String::new(),
            color: "#ffd400".into(),
            page_index: 0,
            rects: vec![NormalizedRect {
                x: 0.10,
                y: 0.23,
                w: 0.145,
                h: 0.016,
            }],
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        // Annotation 2: rect-only annotation (`text: None`) over "AI" (even though < 3 chars & no text!).
        let ann_rect_only = ReaderAnnotation {
            id: "GEO_RECT_ONLY".into(),
            annotation_type: "underline".into(),
            text: None,
            comment: String::new(),
            color: "#2ea8e5".into(),
            page_index: 0,
            rects: vec![NormalizedRect {
                x: 0.33,
                y: 0.23,
                w: 0.032,
                h: 0.016,
            }],
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };

        cache.ensure_tier_b(
            Some(&doc),
            &[ann_dup, ann_rect_only],
            "",
            PageAppearance::Normal,
            rgb(0x2563EB).into(),
            rgb(0x0D9488).into(),
            rgb(0xF59E0B).into(),
        );

        let model = cache.tier_a.as_ref().expect("tier_a built");
        let para_text = span_source_text(model, &model.span_sources[0]);
        assert_eq!(para_text, "Alpha beta gamma versus Alpha beta delta AI end.");
        let layout = &cache.tier_b_spans[0];

        let highlighted: Vec<(Range<usize>, &str)> = layout
            .highlights
            .iter()
            .map(|(r, _)| (r.clone(), &para_text[r.clone()]))
            .collect();

        // Exactly 2 highlights: ONLY the 2nd "Alpha beta" (not the 1st at byte 0!) and rect-only "AI".
        assert_eq!(highlighted.len(), 2, "expected 2 geometric spans, got {highlighted:?}");
        let second_alpha_start = para_text.rfind("Alpha beta").unwrap();
        assert_eq!(
            highlighted[0],
            (
                second_alpha_start..second_alpha_start + "Alpha beta".len(),
                "Alpha beta"
            )
        );
        let ai_start = para_text.find("AI").unwrap();
        assert_eq!(highlighted[1], (ai_start..ai_start + 2, "AI"));
    }

    #[test]
    fn match_read_aloud_words_returns_exact_sentence_and_active_word_spans() {
        let p0 = vec![
            mk_word("First", 0.10, 0.20, 0.06, 0.015, 1),
            mk_word("sentence", 0.17, 0.20, 0.10, 0.015, 1),
            mk_word("ends.", 0.28, 0.20, 0.06, 0.015, 1),
            mk_word("Second", 0.35, 0.20, 0.08, 0.015, 1),
            mk_word("sentence", 0.44, 0.20, 0.10, 0.015, 1),
            mk_word("conti-", 0.55, 0.20, 0.08, 0.015, 1),
        ];
        let p1 = vec![
            mk_word("nues", 0.10, 0.12, 0.06, 0.015, 1),
            mk_word("here.", 0.17, 0.12, 0.06, 0.015, 1),
        ];

        let doc = mk_doc(vec![p0, p1]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Read Aloud Study", Some(&doc), &[], &[]);

        // Match second sentence spanning page 0 and page 1, with active word on hyphenated "continues".
        let sentence_words = [(0, 3), (0, 4), (0, 5), (1, 0), (1, 1)];
        let active_words = [(0, 5), (1, 0)];
        let (child_idx, span_slot, sent_range, word_range) = cache
            .match_read_aloud_words(&sentence_words, &active_words)
            .expect("Read Aloud words should resolve via word_to_span");

        let model = cache.tier_a.as_ref().expect("tier_a built");
        assert_eq!(model.span_sources[span_slot].item_vec_idx, child_idx);
        let para_text = span_source_text(model, &model.span_sources[span_slot]);
        assert_eq!(&para_text[sent_range], "Second sentence continues here.");
        let wr = word_range.expect("active word range must be present");
        assert_eq!(&para_text[wr], "continues");

        // Empty active_words still resolves sentence_range with `None` word_range.
        let (_, _, sent_range2, word_range2) = cache
            .match_read_aloud_words(&[(0, 0), (0, 1), (0, 2)], &[])
            .expect("first sentence must resolve");
        assert_eq!(&para_text[sent_range2], "First sentence ends.");
        assert_eq!(word_range2, None);
    }

    #[test]
    fn bidirectional_scroll_sync_maps_pdf_positions_and_scroll_y_accurately() {
        let p0 = vec![
            mk_word("1.", 0.10, 0.12, 0.03, 0.022, 0),
            mk_word("Intro", 0.14, 0.12, 0.08, 0.022, 0),
            mk_word("Upper", 0.10, 0.24, 0.07, 0.015, 1),
            mk_word("paragraph", 0.18, 0.24, 0.11, 0.015, 1),
            mk_word("text.", 0.30, 0.24, 0.06, 0.015, 1),
            mk_word("Lower", 0.10, 0.62, 0.07, 0.015, 2),
            mk_word("paragraph", 0.18, 0.62, 0.11, 0.015, 2),
            mk_word("text.", 0.30, 0.62, 0.06, 0.015, 2),
        ];
        let p1 = vec![
            mk_word("2.", 0.10, 0.14, 0.03, 0.022, 0),
            mk_word("Results", 0.14, 0.14, 0.10, 0.022, 0),
            mk_word("Second", 0.10, 0.45, 0.08, 0.015, 1),
            mk_word("page", 0.19, 0.45, 0.06, 0.015, 1),
            mk_word("body.", 0.26, 0.45, 0.06, 0.015, 1),
        ];

        let doc = mk_doc(vec![p0, p1]);
        let mut cache = ReadingViewCache::default();
        cache.ensure_tier_a("Scroll Sync Study", Some(&doc), &[], &[]);
        cache.ensure_layout(&ReadingViewOptions::default(), 960.0, 1.0);

        let model = cache.tier_a.as_ref().expect("tier_a built");
        assert_eq!(model.item_page_bounds.len(), model.items.len());

        // Forward: PDF (page, y_frac) -> Reading View child_index
        let c_p0_upper = cache.child_for_pdf_position(0, 0.245).expect("p0 upper");
        let c_p0_lower = cache.child_for_pdf_position(0, 0.625).expect("p0 lower");
        let c_p1_heading = cache.child_for_pdf_position(1, 0.15).expect("p1 heading");
        let c_p1_body = cache.child_for_pdf_position(1, 0.46).expect("p1 body");
        assert!(
            c_p0_upper < c_p0_lower && c_p0_lower < c_p1_heading && c_p1_heading < c_p1_body,
            "child indices must strictly increase in reading order: {:?}",
            (c_p0_upper, c_p0_lower, c_p1_heading, c_p1_body)
        );

        // Reverse: scroll_y = 0.0 (TitleHeader) maps to (0, 0.0).
        assert_eq!(cache.pdf_position_for_scroll_y(0.0), Some((0, 0.0)));

        // Round-trip: scrolling to the midpoint of each block maps back to the same page and child.
        let midpoints: Vec<(usize, usize, f32)> = {
            let store = cache.heights.borrow();
            [
                (c_p0_upper, 0usize),
                (c_p0_lower, 0usize),
                (c_p1_heading, 1usize),
                (c_p1_body, 1usize),
            ]
            .into_iter()
            .map(|(child, page)| {
                let top = store.height_index.block_top(child).unwrap();
                let h = store.height_index.block_height(child).unwrap();
                (child, page, top + h * 0.5)
            })
            .collect()
        };
        for (expected_child, expected_page, mid_scroll_y) in midpoints {
            let (got_page, got_y) = cache
                .pdf_position_for_scroll_y(mid_scroll_y)
                .expect("scroll_y should resolve to PDF position");
            assert_eq!(got_page, expected_page);
            assert_eq!(
                cache.child_for_pdf_position(got_page, got_y),
                Some(expected_child),
                "round-trip child_for_pdf_position({got_page}, {got_y}) must land back on child {expected_child}"
            );
        }
    }
}
