use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use gpui::{
    Anchor, App, Bounds, Div, FontWeight, HighlightStyle, Hsla, InteractiveElement,
    InteractiveText, MouseButton, ObjectFit, ParentElement, Pixels, Point, RenderImage,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, StyledImage, StyledText,
    TextLayout, UnderlineStyle, Window, anchored, deferred, div, img, px, rgb,
};
use zn_ui_theme::bidi::{Dir, bidi_isolate, is_rtl, safe_truncate_chars};
use zn_ui_theme::{ColorSchemeId, ThemeTokens, WhenExt, icon, parse_hex_color, with_alpha};

use crate::citations_overlay::{
    ActiveReaderPopover, InternalLinkCard, PdfLinkHit, PopoverAction, PopoverRefView,
    render_citation_popover, render_internal_link_card,
};
use crate::pdf_engine::{PageAppearance, PdfDocumentData, ReaderAnnotation, TextWord};
use crate::reading_selection::{
    ReadingBlockRegistry, ReadingSelection, ReadingTextBlock, merge_selection_highlight,
    register_block, snap_to_char_boundary,
};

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

fn reading_scroll_offset_with_margin(
    child_index: usize,
    child_top: f32,
    top_margin: f32,
    max_scroll_y: Option<f32>,
) -> f32 {
    if child_index == 0 || !child_top.is_finite() {
        return 0.0;
    }
    let raw = (child_top - top_margin.max(READING_JUMP_TOP_MARGIN)).max(0.0);
    match max_scroll_y {
        Some(max_y) if max_y > 0.0 && max_y.is_finite() => raw.min(max_y),
        _ => raw,
    }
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
    pending_child_jump: Option<usize>,
    /// `(target_item_idx, attempts, top_margin)` to snap to exact measured bounds after mounting an offscreen jump.
    pending_refine_item: Option<(usize, u8, f32)>,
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
                    slot.pending_refine_item = Some((child_idx, 0, READING_JUMP_TOP_MARGIN));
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
                slot.pending_refine_item = Some((item_idx, 0, READING_JUMP_TOP_MARGIN));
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
    with_reading_nav_slot(owner, |slot| {
        if let Some(&top) = slot.child_tops.get(child_index) {
            let cur_scroll_y = (-f32::from(scroll_handle.offset().y)).max(0.0);
            let viewport_h = f32::from(scroll_handle.bounds().size.height);
            if only_if_outside_comfort_zone && viewport_h > 1.0 {
                let rel_top = top - cur_scroll_y;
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
            let target_y = reading_scroll_offset_with_margin(
                child_index,
                top,
                top_margin,
                (max_y > 0.0).then_some(max_y),
            );
            let off = scroll_handle.offset();
            scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
            slot.pending_jump = None;
            slot.pending_ref_jump = None;
            slot.pending_child_jump = None;
            slot.pending_refine_item = Some((child_index, 0, top_margin));
            return Some(target_y);
        }
        slot.pending_jump = None;
        slot.pending_ref_jump = None;
        slot.pending_child_jump = Some(child_index);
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

const LEFT_COL_MAX_X: f32 = 0.48;
const RIGHT_COL_MIN_X: f32 = 0.52;
const MIN_GUTTER_GAP: f32 = 0.025;
const TOP_FURNITURE_MAX_Y: f32 = 0.065;
const BOTTOM_FURNITURE_MIN_Y: f32 = 0.93;

#[derive(Debug, Clone)]
struct VisualRow<'a> {
    y: f32,
    h: f32,
    words: Vec<&'a TextWord>,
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
}

fn median_f32(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

fn group_words_into_visual_rows<'a>(words: &'a [TextWord]) -> Vec<VisualRow<'a>> {
    if words.is_empty() {
        return Vec::new();
    }

    let mut ordered: Vec<&'a TextWord> = words.iter().collect();
    ordered.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut rows: Vec<VisualRow<'a>> = Vec::new();
    for w in ordered {
        let wh = w.h.max(0.008);
        if let Some(last) = rows.last_mut() {
            let tol = last.h.max(wh) * 0.55;
            if (w.y - last.y).abs() <= tol {
                last.words.push(w);
                last.h = last.h.max(wh);
                continue;
            }
        }
        rows.push(VisualRow {
            y: w.y,
            h: wh,
            words: vec![w],
        });
    }

    for row in &mut rows {
        row.words.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    rows
}

fn segment_row_into_cells(words: &[&TextWord], row_h: f32) -> Vec<TableCellSpan> {
    if words.is_empty() {
        return Vec::new();
    }
    // Normal inter-word space is ~0.25-0.45em; tabular column gaps exceed ~1.5x line height.
    let col_gap_threshold = (row_h * 1.55).max(0.024);
    let mut cells: Vec<TableCellSpan> = Vec::new();

    for w in words {
        let tok = w.text.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some(last) = cells.last_mut() {
            let gap = w.x - last.x_end;
            if gap <= col_gap_threshold {
                last.text.push(' ');
                last.text.push_str(tok);
                last.x_end = last.x_end.max(w.x + w.w);
                continue;
            }
        }
        cells.push(TableCellSpan {
            x_start: w.x,
            x_end: w.x + w.w,
            text: tok.to_owned(),
        });
    }
    cells
}

fn word_crosses_gutter(w: &TextWord) -> bool {
    let x0 = w.x;
    let x1 = w.x + w.w;
    x0 < RIGHT_COL_MIN_X && x1 > LEFT_COL_MAX_X
}

fn row_is_full_width_across_gutter(row: &VisualRow<'_>) -> bool {
    if row.words.iter().any(|w| word_crosses_gutter(w)) {
        return true;
    }
    let max_left_end = row
        .words
        .iter()
        .filter(|w| w.x < LEFT_COL_MAX_X)
        .map(|w| w.x + w.w)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_right_start = row
        .words
        .iter()
        .filter(|w| w.x >= LEFT_COL_MAX_X)
        .map(|w| w.x)
        .fold(f32::INFINITY, f32::min);

    if max_left_end.is_finite() && min_right_start.is_finite() {
        (min_right_start - max_left_end) < MIN_GUTTER_GAP
    } else {
        false
    }
}

fn row_has_left_words(row: &VisualRow<'_>) -> bool {
    row.words
        .iter()
        .any(|w| w.x < LEFT_COL_MAX_X && (w.x + w.w) <= 0.51)
}

fn row_has_right_words(row: &VisualRow<'_>) -> bool {
    row.words.iter().any(|w| w.x > RIGHT_COL_MIN_X)
}

/// Detect whether a page's extracted words follow a 2-column academic layout
/// (words split across left half `x < 0.48` and right half `x > 0.52` with a clean vertical gutter).
pub fn detect_two_column_layout(words: &[TextWord]) -> bool {
    if words.len() < 4 {
        return false;
    }
    let rows = group_words_into_visual_rows(words);
    if rows.len() < 2 {
        return false;
    }

    // Find the body band bounded by the first and last non-crossing column-candidate rows.
    let first_col_row = rows.iter().position(|r| !row_is_full_width_across_gutter(r));
    let last_col_row = rows
        .iter()
        .rposition(|r| !row_is_full_width_across_gutter(r));
    let (Some(start), Some(end)) = (first_col_row, last_col_row) else {
        return false;
    };
    if end <= start {
        return false;
    }

    let body_rows = &rows[start..=end];
    let mut left_words = 0usize;
    let mut right_words = 0usize;
    let mut left_rows = 0usize;
    let mut right_rows = 0usize;
    let mut dual_rows = 0usize;
    let mut clean_rows = 0usize;
    let mut crossing_rows = 0usize;
    let mut tabular_three_plus_rows = 0usize;

    for row in body_rows {
        if row_is_full_width_across_gutter(row) {
            crossing_rows += 1;
            continue;
        }
        clean_rows += 1;
        if segment_row_into_cells(&row.words, row.h).len() >= 3 {
            tabular_three_plus_rows += 1;
        }
        let has_l = row_has_left_words(row);
        let has_r = row_has_right_words(row);
        if has_l {
            left_rows += 1;
        }
        if has_r {
            right_rows += 1;
        }
        if has_l && has_r {
            dual_rows += 1;
        }
        for w in &row.words {
            if w.x < LEFT_COL_MAX_X && (w.x + w.w) <= 0.51 {
                left_words += 1;
            } else if w.x > RIGHT_COL_MIN_X {
                right_words += 1;
            }
        }
    }

    // A 3+ column table naturally leaves an empty gap near x=0.50; don't split it as 2-column prose.
    if dual_rows > 0 && tabular_three_plus_rows * 2 >= dual_rows {
        return false;
    }

    left_words >= 2
        && right_words >= 2
        && clean_rows >= 2
        && crossing_rows * 4 <= body_rows.len()
        && (dual_rows >= 1 || (left_rows >= 2 && right_rows >= 2))
}

fn words_subset_to_flow_lines(words: &[&TextWord], first_force_break: bool) -> Vec<FlowLine> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&TextWord> = words.to_vec();
    sorted.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut rows: Vec<VisualRow<'_>> = Vec::new();
    for w in sorted {
        let wh = w.h.max(0.008);
        if let Some(last) = rows.last_mut() {
            if (w.y - last.y).abs() <= last.h.max(wh) * 0.55 {
                last.words.push(w);
                last.h = last.h.max(wh);
                continue;
            }
        }
        rows.push(VisualRow {
            y: w.y,
            h: wh,
            words: vec![w],
        });
    }

    let mut lines = Vec::with_capacity(rows.len());
    for (idx, mut row) in rows.into_iter().enumerate() {
        row.words.sort_by(|a, b| a.x.total_cmp(&b.x));
        let x_start = row.words.first().map_or(0.0, |w| w.x);
        let x_end = row.words.last().map_or(0.0, |w| w.x + w.w);
        let cells = segment_row_into_cells(&row.words, row.h);
        let text = row
            .words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        lines.push(FlowLine {
            text: trimmed.to_owned(),
            y: row.y,
            h: row.h,
            x_start,
            x_end,
            force_break: idx == 0 && first_force_break,
            cells,
        });
    }
    lines
}

fn build_ordered_flow_lines(words: &[TextWord]) -> (Vec<FlowLine>, bool) {
    if words.is_empty() {
        return (Vec::new(), false);
    }

    let is_two_col = detect_two_column_layout(words);
    if !is_two_col {
        let refs: Vec<&TextWord> = words.iter().collect();
        return (words_subset_to_flow_lines(&refs, false), false);
    }

    let rows = group_words_into_visual_rows(words);
    let mut out_lines: Vec<FlowLine> = Vec::new();
    let mut left_buf: Vec<&TextWord> = Vec::new();
    let mut right_buf: Vec<&TextWord> = Vec::new();

    let flush_columns = |left_buf: &mut Vec<&TextWord>,
                         right_buf: &mut Vec<&TextWord>,
                         out: &mut Vec<FlowLine>| {
        if !left_buf.is_empty() {
            let mut left_lines = words_subset_to_flow_lines(left_buf, !out.is_empty());
            out.append(&mut left_lines);
            left_buf.clear();
        }
        if !right_buf.is_empty() {
            let mut right_lines = words_subset_to_flow_lines(right_buf, !out.is_empty());
            out.append(&mut right_lines);
            right_buf.clear();
        }
    };

    for row in rows {
        if row_is_full_width_across_gutter(&row) {
            flush_columns(&mut left_buf, &mut right_buf, &mut out_lines);
            let mut span_lines = words_subset_to_flow_lines(&row.words, !out_lines.is_empty());
            out_lines.append(&mut span_lines);
        } else {
            for w in row.words {
                let center_x = w.x + w.w * 0.5;
                if w.x < LEFT_COL_MAX_X && center_x <= 0.50 {
                    left_buf.push(w);
                } else {
                    right_buf.push(w);
                }
            }
        }
    }
    flush_columns(&mut left_buf, &mut right_buf, &mut out_lines);

    (out_lines, true)
}

fn normalize_furniture_key(text: &str) -> String {
    text.split_whitespace()
        .filter(|tok| !tok.chars().all(|c| c.is_ascii_digit()))
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn collect_repeated_margin_furniture(doc: &PdfDocumentData) -> (HashSet<String>, HashSet<String>) {
    if doc.page_count() < 2 {
        return (HashSet::new(), HashSet::new());
    }
    let mut top_counts: HashMap<String, usize> = HashMap::new();
    let mut bot_counts: HashMap<String, usize> = HashMap::new();

    for words in &doc.page_words {
        if words.is_empty() {
            continue;
        }
        let rows = group_words_into_visual_rows(words);
        let mut seen_top = HashSet::new();
        let mut seen_bot = HashSet::new();
        for row in rows {
            let text = row
                .words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let key = normalize_furniture_key(&text);
            if key.len() < 3 || key.len() > 96 {
                continue;
            }
            if row.y < TOP_FURNITURE_MAX_Y && seen_top.insert(key.clone()) {
                *top_counts.entry(key).or_insert(0) += 1;
            } else if row.y > BOTTOM_FURNITURE_MIN_Y && seen_bot.insert(key.clone()) {
                *bot_counts.entry(key).or_insert(0) += 1;
            }
        }
    }

    let repeated_top = top_counts
        .into_iter()
        .filter(|(_, c)| *c >= 2)
        .map(|(k, _)| k)
        .collect();
    let repeated_bot = bot_counts
        .into_iter()
        .filter(|(_, c)| *c >= 2)
        .map(|(k, _)| k)
        .collect();
    (repeated_top, repeated_bot)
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

fn is_running_furniture(
    line: &FlowLine,
    repeated_top: &HashSet<String>,
    repeated_bottom: &HashSet<String>,
) -> bool {
    let in_top = line.y < TOP_FURNITURE_MAX_Y;
    let in_bottom = line.y > BOTTOM_FURNITURE_MIN_Y;
    if !in_top && !in_bottom {
        return false;
    }
    if looks_like_page_number_label(&line.text) {
        return true;
    }
    let key = normalize_furniture_key(&line.text);
    if in_top && repeated_top.contains(&key) {
        return true;
    }
    if in_bottom && repeated_bottom.contains(&key) {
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
        .trim_end_matches(':')
        .to_ascii_lowercase();
    matches!(
        stripped.as_str(),
        "references" | "bibliography" | "works cited" | "literature cited" | "reference list"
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

fn detect_heading_level(
    text: &str,
    h: f32,
    body_h: f32,
    page_index: usize,
    in_references: bool,
) -> Option<u8> {
    let trimmed = text.trim();
    let char_len = trimmed.chars().count();
    if trimmed.is_empty() || char_len > 140 {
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

    // Explicit canonical section headings even when font size matches body text (e.g., bold same-size).
    let lower_core = strip_leading_section_number(trimmed)
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches(':')
        .to_ascii_lowercase();
    let is_canonical_section = matches!(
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
    );

    let numbered_depth = if let Some(rest) = strip_leading_section_number(trimmed) {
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
    } else {
        None
    };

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
        if ratio >= 1.05 {
            return Some(depth);
        }
    }
    None
}

/// Parse `"Figure N. ..."`, `"Fig. N: ..."`, or `"Table N. ..."` captions into `(label, caption)`.
pub fn parse_figure_callout(text: &str) -> Option<(String, String)> {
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

    let caption = if has_explicit_delim {
        remainder
            .trim_start()
            .trim_start_matches(|c: char| matches!(c, '.' | ':' | '-' | '–' | '—' | '|'))
            .trim()
            .to_owned()
    } else if remainder.is_empty() {
        String::new()
    } else if remainder.starts_with(' ') {
        let cap = remainder.trim();
        // Avoid misclassifying running prose like `"Figure 1 shows that..."`.
        let starts_title_like = cap.chars().next().is_some_and(|c| c.is_uppercase());
        if starts_title_like && trimmed.len() <= 320 {
            cap.to_owned()
        } else {
            return None;
        }
    } else {
        return None;
    };

    Some((format!("{canonical_kind} {number}"), caption))
}

fn parse_explicit_reference_prefix(text: &str) -> Option<(usize, String)> {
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
                            return Some((idx, body.to_owned()));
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
                            return Some((idx, body.to_owned()));
                        }
                    }
                }
            }
        }
    }
    // `12. Author...`
    let bytes = trimmed.as_bytes();
    let mut digits = 0usize;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits <= 4
        && bytes.get(digits) == Some(&b'.')
        && bytes.get(digits + 1) == Some(&b' ')
    {
        if let Ok(idx) = trimmed[..digits].parse::<usize>() {
            let body = trimmed[digits + 2..].trim();
            if idx >= 1 && !body.is_empty() {
                return Some((idx, body.to_owned()));
            }
        }
    }
    None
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

fn join_hyphenated_line(target: &mut String, next_line: &str) {
    let next_trimmed = next_line.trim();
    if next_trimmed.is_empty() {
        return;
    }
    if !target.is_empty() {
        if target.ends_with('-') && !target.ends_with("--") {
            let next_starts_lower = next_trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_lowercase());
            if next_starts_lower {
                target.pop();
            } else {
                target.push(' ');
            }
        } else {
            target.push(' ');
        }
    }
    target.push_str(next_trimmed);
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
            if !cells[best_col].is_empty() {
                cells[best_col].push(' ');
            }
            cells[best_col].push_str(span.text.trim());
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

fn try_consume_table_rows(
    lines: &[FlowLine],
    start_idx: usize,
    body_h: f32,
    page_index: usize,
    min_rows: usize,
    repeated_top: &HashSet<String>,
    repeated_bottom: &HashSet<String>,
) -> Option<(usize, Vec<String>, Vec<Vec<String>>)> {
    let mut selected: Vec<&FlowLine> = Vec::new();
    let mut idx = start_idx;
    let mut prev_bottom: Option<f32> = None;

    while idx < lines.len() {
        let line = &lines[idx];
        if is_running_furniture(line, repeated_top, repeated_bottom) {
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

fn push_classified_block(
    page_index: usize,
    text: String,
    heading_level: Option<u8>,
    in_references: &mut bool,
    next_ref_index: &mut usize,
    out: &mut Vec<ReflowBlock>,
) {
    let clean = text.trim();
    if clean.is_empty() {
        return;
    }

    if let Some(level) = heading_level {
        if is_references_heading(clean) {
            *in_references = true;
            out.push(ReflowBlock::Heading {
                page_index,
                level: 1,
                text: clean.to_owned(),
            });
            return;
        }
        if *in_references && is_post_references_heading(clean) {
            *in_references = false;
        }
        out.push(ReflowBlock::Heading {
            page_index,
            level,
            text: clean.to_owned(),
        });
        return;
    }

    if is_references_heading(clean) {
        *in_references = true;
        out.push(ReflowBlock::Heading {
            page_index,
            level: 1,
            text: clean.to_owned(),
        });
        return;
    }

    if let Some((label, caption)) = parse_figure_callout(clean) {
        // If a standalone Table block immediately preceded this `Table N` caption on the same page,
        // attach the caption directly to that Table block rather than emitting a duplicate callout.
        if label.to_ascii_lowercase().starts_with("table") {
            if let Some(ReflowBlock::Table {
                page_index: tbl_page,
                label: tbl_label,
                caption: tbl_caption,
                ..
            }) = out.last_mut()
            {
                if *tbl_page == page_index && tbl_label.is_none() {
                    *tbl_label = Some(label);
                    if !caption.is_empty() {
                        *tbl_caption = Some(caption);
                    }
                    return;
                }
            }
        }
        out.push(ReflowBlock::FigureCallout {
            page_index,
            label,
            caption,
        });
        return;
    }

    if *in_references {
        if let Some((idx, body)) = parse_explicit_reference_prefix(clean) {
            *next_ref_index = idx + 1;
            out.push(ReflowBlock::ReferenceListItem {
                page_index,
                index: idx,
                text: body,
            });
        } else {
            let idx = *next_ref_index;
            *next_ref_index += 1;
            out.push(ReflowBlock::ReferenceListItem {
                page_index,
                index: idx,
                text: clean.to_owned(),
            });
        }
        return;
    }

    let inline_citations = extract_inline_citations(clean);
    out.push(ReflowBlock::Paragraph {
        page_index,
        text: clean.to_owned(),
        inline_citations,
    });
}

fn build_blocks_for_page_internal(
    doc: &PdfDocumentData,
    page_index: usize,
    in_references: &mut bool,
    next_ref_index: &mut usize,
    repeated_top: &HashSet<String>,
    repeated_bottom: &HashSet<String>,
    out: &mut Vec<ReflowBlock>,
) {
    let words = doc
        .page_words
        .get(page_index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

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
            if *in_references {
                for line in trimmed.lines() {
                    let l = line.trim();
                    if !l.is_empty() && !looks_like_page_number_label(l) {
                        push_classified_block(
                            page_index,
                            l.to_owned(),
                            None,
                            in_references,
                            next_ref_index,
                            out,
                        );
                    }
                }
            } else {
                let single_line = !trimmed.contains('\n');
                let heading = if single_line {
                    detect_heading_level(trimmed, 0.015, 0.015, page_index, *in_references)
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
                    heading,
                    in_references,
                    next_ref_index,
                    out,
                );
            }
        }
        return;
    }

    let (flow_lines, _) = build_ordered_flow_lines(words);
    if flow_lines.is_empty() {
        return;
    }

    let mut heights: Vec<f32> = flow_lines
        .iter()
        .filter(|l| !is_running_furniture(l, repeated_top, repeated_bottom))
        .map(|l| l.h)
        .collect();
    if heights.is_empty() {
        heights = flow_lines.iter().map(|l| l.h).collect();
    }
    let body_h = median_f32(&mut heights).unwrap_or(0.015).max(0.008);

    let mut cur_text = String::new();
    let mut cur_heading_level: Option<u8> = None;
    let mut prev_bottom = 0.0f32;
    let mut prev_x_start = 0.0f32;
    let mut prev_x_end = 0.0f32;

    let mut i = 0usize;
    while i < flow_lines.len() {
        let line = &flow_lines[i];
        if is_running_furniture(line, repeated_top, repeated_bottom) {
            i += 1;
            continue;
        }

        // Case 1: A `Table N` caption immediately followed by aligned multi-column rows.
        if !*in_references {
            if let Some((label, caption)) = parse_figure_callout(&line.text) {
                if label.to_ascii_lowercase().starts_with("table") {
                    if let Some((next_idx, headers, rows)) = try_consume_table_rows(
                        &flow_lines,
                        i + 1,
                        body_h,
                        page_index,
                        2,
                        repeated_top,
                        repeated_bottom,
                    ) {
                        if !cur_text.trim().is_empty() {
                            let text = std::mem::take(&mut cur_text);
                            let h_lvl = cur_heading_level.take();
                            push_classified_block(
                                page_index,
                                text,
                                h_lvl,
                                in_references,
                                next_ref_index,
                                out,
                            );
                        }
                        out.push(ReflowBlock::Table {
                            page_index,
                            label: Some(label),
                            caption: if caption.is_empty() {
                                None
                            } else {
                                Some(caption)
                            },
                            headers,
                            rows,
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
            if line_looks_tabular_candidate(line, body_h, page_index) {
                if let Some((next_idx, headers, rows)) = try_consume_table_rows(
                    &flow_lines,
                    i,
                    body_h,
                    page_index,
                    3,
                    repeated_top,
                    repeated_bottom,
                ) {
                    if !cur_text.trim().is_empty() {
                        let text = std::mem::take(&mut cur_text);
                        let h_lvl = cur_heading_level.take();
                        push_classified_block(
                            page_index,
                            text,
                            h_lvl,
                            in_references,
                            next_ref_index,
                            out,
                        );
                    }
                    out.push(ReflowBlock::Table {
                        page_index,
                        label: None,
                        caption: None,
                        headers,
                        rows,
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

        let line_heading =
            detect_heading_level(&line.text, line.h, body_h, page_index, *in_references);
        let starts_figure = parse_figure_callout(&line.text).is_some();
        let starts_ref = *in_references && parse_explicit_reference_prefix(&line.text).is_some();
        let vertical_gap = if cur_text.is_empty() {
            0.0
        } else {
            line.y - prev_bottom
        };
        let is_indent_break = !cur_text.is_empty()
            && vertical_gap >= -body_h * 0.2
            && (line.x_start - prev_x_start) > 0.018
            && prev_x_end < 0.86;
        let is_y_jump_break = !cur_text.is_empty()
            && (vertical_gap > body_h * 1.10 || vertical_gap < -body_h * 2.0);

        let should_flush = !cur_text.is_empty()
            && (line.force_break
                || is_y_jump_break
                || is_indent_break
                || starts_figure
                || starts_ref
                || line_heading.is_some()
                || (cur_heading_level.is_some() && line_heading != cur_heading_level));

        if should_flush {
            let text = std::mem::take(&mut cur_text);
            let h_lvl = cur_heading_level.take();
            push_classified_block(
                page_index,
                text,
                h_lvl,
                in_references,
                next_ref_index,
                out,
            );
        }

        if cur_text.is_empty() {
            cur_heading_level = line_heading;
        }
        join_hyphenated_line(&mut cur_text, &line.text);
        prev_bottom = line.y + line.h;
        prev_x_start = line.x_start;
        prev_x_end = line.x_end;
        i += 1;
    }

    if !cur_text.trim().is_empty() {
        push_classified_block(
            page_index,
            cur_text,
            cur_heading_level,
            in_references,
            next_ref_index,
            out,
        );
    }
}

/// Returns `true` when `prev_text` on page `N` did not finish a sentence and should be stitched
/// seamlessly into `next_text` on page `N+1`.
fn paragraph_continues_across_page(prev_text: &str, next_text: &str) -> bool {
    let p = prev_text.trim_end();
    let n = next_text.trim_start();
    if p.is_empty() || n.is_empty() {
        return false;
    }
    let Some(last_ch) = p.chars().last() else {
        return false;
    };
    !matches!(last_ch, '.' | '?' | '!' | ':' | '”' | '"')
}

/// Merge split paragraphs across page breaks into continuous prose (rejoining hyphenated words).
fn stitch_cross_page_paragraphs(blocks: Vec<ReflowBlock>) -> Vec<ReflowBlock> {
    let mut stitched: Vec<ReflowBlock> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if let ReflowBlock::Paragraph {
            page_index: next_page,
            text: next_text,
            inline_citations: next_cites,
        } = block
        {
            let should_merge = matches!(
                stitched.last(),
                Some(ReflowBlock::Paragraph {
                    page_index: prev_page,
                    text: prev_text,
                    ..
                }) if next_page > *prev_page && paragraph_continues_across_page(prev_text, &next_text)
            );
            if should_merge {
                if let Some(ReflowBlock::Paragraph {
                    text: prev_text,
                    inline_citations: prev_cites,
                    ..
                }) = stitched.last_mut()
                {
                    join_hyphenated_line(prev_text, &next_text);
                    *prev_cites = extract_inline_citations(prev_text);
                    continue;
                }
            }
            stitched.push(ReflowBlock::Paragraph {
                page_index: next_page,
                text: next_text,
                inline_citations: next_cites,
            });
        } else {
            stitched.push(block);
        }
    }
    stitched
}

/// Extract structured scholarly reflow blocks across every page of `doc`,
/// automatically detecting 2-column pages, extracting inline tables, stripping running
/// headers/footers, and stitching unfinished paragraphs seamlessly across page breaks.
pub fn build_structured_blocks(doc: &PdfDocumentData) -> Vec<ReflowBlock> {
    let mut out = Vec::new();
    let mut in_references = false;
    let mut next_ref_index = 1usize;
    let (repeated_top, repeated_bottom) = collect_repeated_margin_furniture(doc);

    for page_index in 0..doc.page_count() {
        build_blocks_for_page_internal(
            doc,
            page_index,
            &mut in_references,
            &mut next_ref_index,
            &repeated_top,
            &repeated_bottom,
            &mut out,
        );
    }
    stitch_cross_page_paragraphs(out)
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
    let mut in_references = false;
    let mut next_ref_index = 1usize;
    let empty = HashSet::new();
    build_blocks_for_page_internal(
        doc,
        page_index,
        &mut in_references,
        &mut next_ref_index,
        &empty,
        &empty,
        &mut out,
    );
    out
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
        let words = doc
            .page_words
            .get(page_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        // Order words in reading order (line, then x) for reliable prefix/suffix context.
        let mut ordered: Vec<usize> = (0..words.len()).collect();
        ordered.sort_by(|&a, &b| {
            words[a]
                .line
                .cmp(&words[b].line)
                .then_with(|| words[a].x.total_cmp(&words[b].x))
        });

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
                let joined = matched_positions
                    .iter()
                    .map(|&p| words[ordered[p]].text.trim())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut prefix: Vec<String> = Vec::new();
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
    click_targets: Vec<(Range<usize>, InlineClickTarget)>,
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
            click_targets: Vec::new(),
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

    // 2. Collect matching user annotations on `page_index` or `page_index + 1` (for cross-page
    //    stitched paragraphs) reusing a single lazily constructed case-folded paragraph buffer.
    let mut case_folded: Option<CaseFoldedText> = None;
    let mut ann_spans: Vec<(Range<usize>, Hsla, bool)> = Vec::new();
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
            click_targets,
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
        click_targets,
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
    text: &str,
    layout: &InlineSpanLayout,
    active_hover_slot: &Rc<Cell<Option<usize>>>,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
    select: &SelectionPaint<'_>,
) -> Div {
    let rtl = layout.rtl;
    let block_idx = span_slot;
    let shared = SharedString::from(text.to_owned());
    let mut highlights = layout.highlights.clone();
    if let Some((ra_slot, ra_range)) = &select.read_aloud
        && *ra_slot == span_slot
        && ra_range.start < ra_range.end
    {
        highlights =
            merge_selection_highlight(highlights, ra_range.clone(), select.read_aloud_bg, text);
    }
    if let Some(range) = select
        .selection
        .and_then(|s| s.range_for_block(block_idx, text.len()))
    {
        highlights = merge_selection_highlight(highlights, range, select.selection_bg, text);
    }
    let styled = if highlights.is_empty() {
        StyledText::new(shared.clone())
    } else {
        StyledText::new(shared.clone()).with_highlights(highlights)
    };
    let text_layout = styled.layout().clone();
    register_block(select.blocks, block_idx, page_index, text, &text_layout);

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
        let targets: Vec<InlineClickTarget> =
            layout.click_targets.iter().map(|(_, t)| t.clone()).collect();
        let hover_ranges = ranges.clone();
        let hover_targets = targets.clone();
        let right_click_targets = targets.clone();
        let hover_cb = Rc::clone(dispatch);
        let hover_guard = Rc::clone(active_hover_slot);
        let right_cb = Rc::clone(dispatch);
        let cb = Rc::clone(dispatch);
        host.child(
            InteractiveText::new(SharedString::from(element_id), styled)
                .on_hover(move |ix, ev, window, cx| {
                    let hit = ix
                        .and_then(|i| hover_ranges.iter().position(|r| r.contains(&i)))
                        .and_then(|h| hover_targets.get(h).map(|t| (h, t)));
                    let x = f32::from(ev.position.x);
                    let y = f32::from(ev.position.y);
                    // Dragging a selection across a citation or figure mention never opens its card.
                    let action = hit.filter(|_| !ev.dragging()).and_then(|(h, target)| {
                        let raw = hover_text.get(hover_ranges[h].clone()).unwrap_or_default();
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
                        if let Some(target) = targets.get(range_idx) {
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
                        .and_then(|target| resolve_inline_right_click_action(target, x, y))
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

enum RenderItem<'a> {
    Block(ReflowBlock),
    InjectedAsset(&'a ReadingFigureAsset),
}

/// Merge extracted `ReflowBlock`s with any unmatched `ReadingFigureAsset`s so that every
/// detected figure/table appears inline on its page even if its caption wasn't emitted separately.
fn interleave_unmatched_figures<'a>(
    blocks: Vec<ReflowBlock>,
    figures: &'a [ReadingFigureAsset],
) -> Vec<RenderItem<'a>> {
    if figures.is_empty() {
        return blocks.into_iter().map(RenderItem::Block).collect();
    }

    // Pre-mark assets that already match a `FigureCallout` or `Table` block.
    let mut matched_assets: HashSet<usize> = HashSet::new();
    for block in &blocks {
        match block {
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
        return blocks.into_iter().map(RenderItem::Block).collect();
    }

    // Determine the last non-reference block index on each page to place page-level orphans cleanly.
    let mut last_body_idx_on_page: HashMap<usize, usize> = HashMap::new();
    for (i, b) in blocks.iter().enumerate() {
        match b {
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

    let mut items: Vec<RenderItem<'a>> = Vec::with_capacity(blocks.len() + figures.len());
    let mut inserted_pages: HashSet<usize> = HashSet::new();

    for (i, block) in blocks.into_iter().enumerate() {
        let is_refs_boundary = matches!(
            &block,
            ReflowBlock::ReferenceListItem { .. }
        ) || matches!(
            &block,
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
                        items.push(RenderItem::InjectedAsset(a));
                    }
                }
            }
        }

        let block_page = match &block {
            ReflowBlock::Heading { page_index, .. }
            | ReflowBlock::Paragraph { page_index, .. }
            | ReflowBlock::FigureCallout { page_index, .. }
            | ReflowBlock::Table { page_index, .. }
            | ReflowBlock::ReferenceListItem { page_index, .. } => *page_index,
        };

        items.push(RenderItem::Block(block));

        if last_body_idx_on_page.get(&block_page) == Some(&i) && !inserted_pages.contains(&block_page)
        {
            if let Some(assets) = orphans_by_page.remove(&block_page) {
                inserted_pages.insert(block_page);
                for a in assets {
                    items.push(RenderItem::InjectedAsset(a));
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
                items.push(RenderItem::InjectedAsset(a));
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

fn fingerprint_page_links(page_links: &[Vec<PdfLinkHit>]) -> u64 {
    let mut h = DefaultHasher::new();
    page_links.len().hash(&mut h);
    for links in page_links {
        links.len().hash(&mut h);
        for hit in links {
            hit.page_index.hash(&mut h);
            hit.target_page.hash(&mut h);
            hit.target_y.map(f32::to_bits).hash(&mut h);
            hit.target_url.hash(&mut h);
            hit.rect.x.to_bits().hash(&mut h);
            hit.rect.y.to_bits().hash(&mut h);
            hit.rect.w.to_bits().hash(&mut h);
            hit.rect.h.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

fn fingerprint_figures(figures: &[ReadingFigureAsset]) -> (usize, usize, u64) {
    let mut h = DefaultHasher::new();
    let mut loaded_count = 0usize;
    figures.len().hash(&mut h);
    for asset in figures {
        asset.label.hash(&mut h);
        asset.kind.hash(&mut h);
        asset.number.hash(&mut h);
        asset.page_index.hash(&mut h);
        asset.caption.hash(&mut h);
        let img_ptr = asset
            .image
            .as_ref()
            .map_or(0usize, |img| {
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
    }
    (annotations.len(), h.finish())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TierAKey {
    doc_ptr: usize,
    doc_pages_len: usize,
    doc_words_total: usize,
    title: String,
    page_links_len: usize,
    page_links_fingerprint: u64,
    figures_count: usize,
    figures_loaded_count: usize,
    figures_fingerprint: u64,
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
        text: String,
        span_slot: usize,
    },
    Figure {
        item_idx: usize,
        page_index: usize,
        label: String,
        caption: String,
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
        text: String,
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

/// Two-tier persistent cache for Reading View (`Tier A`: reflowed document model, anchors, and
/// figure/link lookups; `Tier B`: inline highlight & click-target spans; plus measured item
/// heights for viewport virtualization).
pub struct ReadingViewCache {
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
}

impl Default for ReadingViewCache {
    fn default() -> Self {
        Self {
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
        }
    }
}

impl ReadingViewCache {
    /// Monotonic generation of the cached reflowed document model (`0` before first build).
    pub fn tier_a_gen(&self) -> u64 {
        self.tier_a_gen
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
            let (slot, text, page_index) = match item {
                CachedReadingItem::Paragraph {
                    span_slot, text, ..
                } => (
                    *span_slot,
                    text.as_str(),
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
                } => (*span_slot, text.as_str(), *page_index),
                CachedReadingItem::Figure {
                    caption,
                    caption_span_slot: Some(slot),
                    page_index,
                    ..
                } => (*slot, caption.as_str(), *page_index),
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
            estimate_wrapped_lines(text, effective_text_w, font_size) * line_height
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
            (estimate_wrapped_lines(text, ref_w, ref_sz) * ref_lh).max(24.0)
        }
    };
    (base + gap_below).max(12.0)
}

fn build_reading_doc_model(
    title: &str,
    doc: Option<&PdfDocumentData>,
    figures: &[ReadingFigureAsset],
    page_links: &[Vec<PdfLinkHit>],
) -> ReadingDocModel {
    let blocks = doc.map(build_structured_blocks).unwrap_or_default();
    let link_candidates = doc
        .map(|d| build_reading_link_candidates(d, page_links))
        .unwrap_or_default();
    let page_count = doc.map_or(0, PdfDocumentData::page_count);
    let has_two_col = doc.is_some_and(|d| {
        d.page_words
            .iter()
            .any(|words| detect_two_column_layout(words))
    });

    // Build lookups for inline figure mentions and author-year citation resolution.
    let mut figure_page_lookup: HashMap<String, usize> = HashMap::new();
    for asset in figures {
        figure_page_lookup.insert(figure_asset_key(asset), asset.page_index);
    }
    let mut ref_lookup: Vec<(usize, String)> = Vec::new();
    for b in &blocks {
        match b {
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

    let meta_text = if has_two_col {
        format!(
            "Reading view · {} page{} · 2-column reflow",
            page_count,
            if page_count == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "Reading view · {} page{}",
            page_count,
            if page_count == 1 { "" } else { "s" }
        )
    };
    let (display_title, title_rtl) = format_bidi_display(title);

    let mut render_items = interleave_unmatched_figures(blocks, figures);

    // Avoid duplicating the document title banner when page 1 starts with the same title lines.
    let norm_title = normalize_outline_title(title);
    if norm_title.len() >= 12 {
        let mut skip_leading = 0usize;
        for item in &render_items {
            if let RenderItem::Block(ReflowBlock::Heading {
                page_index: 0,
                text,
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
    let mut span_sources: Vec<SpanSourceRef> = Vec::new();
    let mut anchors: Vec<ReadingBlockAnchor> = Vec::with_capacity(render_items.len() + 2);
    let mut block_texts: Vec<String> = Vec::with_capacity(render_items.len() + 2);
    let mut ref_index_to_item_idx: HashMap<usize, usize> = HashMap::new();

    items.push(CachedReadingItem::TitleHeader {
        meta_text,
        display_title,
        title_rtl,
    });
    anchors.push(ReadingBlockAnchor {
        child_index: 0,
        page_index: 0,
        heading: Some(title.to_owned()),
    });
    block_texts.push(norm_title);

    if render_items.is_empty() {
        items.push(CachedReadingItem::EmptyNotice);
    } else {
        let mut references_section_started = false;
        let mut used_assets: HashSet<usize> = HashSet::new();

        for (item_idx, item) in render_items.into_iter().enumerate() {
            match item {
                RenderItem::InjectedAsset(asset) => {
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
                        Some(slot)
                    };
                    items.push(CachedReadingItem::Figure {
                        item_idx,
                        page_index: asset.page_index,
                        label: asset.label.clone(),
                        caption: trimmed_caption,
                        image: asset.image.clone(),
                        caption_span_slot,
                    });
                }
                RenderItem::Block(block) => match block {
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
                        items.push(CachedReadingItem::Paragraph {
                            item_idx,
                            text,
                            span_slot,
                        });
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
                        let effective_caption = if caption.trim().is_empty() {
                            matched_img
                                .map(|a| a.caption.trim().to_owned())
                                .unwrap_or_default()
                        } else {
                            caption.trim().to_owned()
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
                            Some(slot)
                        };
                        items.push(CachedReadingItem::Figure {
                            item_idx,
                            page_index,
                            label,
                            caption: effective_caption,
                            image: matched_img.and_then(|a| a.image.clone()),
                            caption_span_slot,
                        });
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
                        let eff_label = label.or_else(|| matched_asset.map(|a| a.label.clone()));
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
                                        let cell = r.get(c_idx).map(String::as_str).unwrap_or("");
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
                        items.push(CachedReadingItem::ReferenceItem {
                            item_idx,
                            page_index,
                            ref_index: index,
                            text,
                            span_slot,
                        });
                    }
                },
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
            text.as_str()
        }
        (Some(CachedReadingItem::Figure { caption, .. }), SpanSourceKind::FigureCaption) => {
            caption.as_str()
        }
        (Some(CachedReadingItem::ReferenceItem { text, .. }), SpanSourceKind::Reference) => {
            text.as_str()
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
        let (doc_ptr, doc_pages_len, doc_words_total) = doc.map_or((0, 0, 0), |d| {
            (
                d as *const PdfDocumentData as usize,
                d.page_words.len(),
                d.page_words.iter().map(Vec::len).sum(),
            )
        });
        let (figures_count, figures_loaded_count, figures_fingerprint) =
            fingerprint_figures(figures);
        let page_links_fingerprint = fingerprint_page_links(page_links);
        let key = TierAKey {
            doc_ptr,
            doc_pages_len,
            doc_words_total,
            title: title.to_owned(),
            page_links_len: page_links.len(),
            page_links_fingerprint,
            figures_count,
            figures_loaded_count,
            figures_fingerprint,
        };
        if self.tier_a_key.as_ref() == Some(&key) && self.tier_a.is_some() {
            return;
        }
        self.tier_a = Some(build_reading_doc_model(title, doc, figures, page_links));
        self.tier_a_key = Some(key);
        self.tier_a_gen = self.tier_a_gen.wrapping_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_tier_b(
        &mut self,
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

        // Pre-index annotations by page so each block only scans annotations on its page or the
        // immediately following page (for cross-page stitched paragraphs).
        let mut anns_by_page: HashMap<usize, Vec<&ReaderAnnotation>> = HashMap::new();
        for ann in annotations {
            if ann
                .text
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| s.len() >= 3)
            {
                anns_by_page.entry(ann.page_index).or_default().push(ann);
            }
        }

        let mut spans = Vec::with_capacity(model.span_sources.len());
        for src in &model.span_sources {
            let text = match (&model.items[src.item_vec_idx], src.kind) {
                (CachedReadingItem::Paragraph { text, .. }, SpanSourceKind::Paragraph) => {
                    text.as_str()
                }
                (CachedReadingItem::Figure { caption, .. }, SpanSourceKind::FigureCaption) => {
                    caption.as_str()
                }
                (CachedReadingItem::ReferenceItem { text, .. }, SpanSourceKind::Reference) => {
                    text.as_str()
                }
                _ => "",
            };
            let cur_page_anns = anns_by_page
                .get(&src.page_index)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let next_page_anns = anns_by_page
                .get(&(src.page_index + 1))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let layout = build_inline_text_spans_iter(
                text,
                src.page_index,
                find_query,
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
        overlay,
        on_action,
    )
}

/// Cached, viewport-virtualized renderer for the Quiet Paper scholarly Reading View.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_reading_view_cached(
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
    pane_width: f32,
    cache: &mut ReadingViewCache,
    overlay: ReadingOverlay<'_>,
    on_action: impl Fn(ReadingViewAction, &mut Window, &mut App) + 'static,
) -> Div {
    let dispatch: Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)> = Rc::new(on_action);

    let palette = ReadingPalette::build(appearance, theme);
    let paper_bg = palette.paper_bg;
    let ink = palette.ink;
    let muted_ink = palette.muted_ink;
    let rule_color = palette.rule_color;
    let strong_rule_color = palette.strong_rule_color;
    let hover_bg = palette.hover_bg;
    let figure_frame_bg = palette.figure_frame_bg;
    let table_header_bg = palette.table_header_bg;
    let table_alt_bg = palette.table_alt_bg;
    let accent = palette.accent;
    let cite_bg = palette.cite_bg;
    let cite_hover_bg = palette.cite_hover_bg;
    let fig_teal = palette.fig_teal;

    cache.ensure_tier_a(title, doc, figures, page_links);
    cache.ensure_tier_b(
        annotations,
        find_query,
        appearance,
        accent,
        fig_teal,
        theme.amber,
    );
    cache.ensure_layout(options, pane_width, theme.scale);

    // Block ids come from the document model, so a rebuilt model starts a fresh registry.
    if cache.selectable_gen != cache.tier_a_gen {
        overlay.text_blocks.borrow_mut().clear();
        cache.selectable_gen = cache.tier_a_gen;
    }
    let selection_bg = with_alpha(theme.primary, 0.28);
    let read_aloud_bg = with_alpha(theme.primary, 0.22);

    let font_size = options.clamped_font_size();
    let max_width = options.clamped_max_width();
    let full_width = options.is_full_width();
    let line_height = (font_size * 1.68).round();
    let body_font = SharedString::from(options.font_family.clone());

    let typography_bar = render_typography_bar(
        options,
        current_page,
        palette,
        theme.scale,
        &dispatch,
    );

    let owner_ptr = Rc::as_ptr(&overlay.ref_bounds) as usize;
    let need_nav_tier_a = cache
        .synced_nav
        .is_none_or(|(ptr, a_gen, _)| ptr != owner_ptr || a_gen != cache.tier_a_gen);
    let need_nav_layout = cache
        .synced_nav
        .is_none_or(|(ptr, a_gen, l_gen)| {
            ptr != owner_ptr || a_gen != cache.tier_a_gen || l_gen != cache.layout_gen
        });

    if need_nav_tier_a || need_nav_layout {
        let tops = compute_child_tops(&cache.heights.borrow().item_heights);
        let model_for_sync = cache
            .tier_a
            .as_ref()
            .expect("ensure_tier_a always populates tier_a");
        with_reading_nav_slot(&overlay.ref_bounds, |slot| {
            if need_nav_tier_a {
                slot.anchors = model_for_sync.anchors.clone();
                slot.block_texts = model_for_sync.block_texts.clone();
                slot.ref_index_to_item_idx = model_for_sync.ref_index_to_item_idx.clone();
            }
            slot.child_tops = tops;
        });
        cache.synced_nav = Some((owner_ptr, cache.tier_a_gen, cache.layout_gen));
    }

    let model = cache
        .tier_a
        .as_ref()
        .expect("ensure_tier_a always populates tier_a");

    // If an outline/page/reference jump was queued before this frame, resolve its target offset
    // right now from cached item heights so this very frame mounts the destination slice.
    with_reading_nav_slot(&overlay.ref_bounds, |slot| {
        if let Some(req) = slot.pending_jump.take() {
            if let Some(child_idx) =
                match_reading_destination(&slot.anchors, &slot.block_texts, &req)
                && let Some(&top) = slot.child_tops.get(child_idx)
            {
                let max_y = f32::from(scroll_handle.max_offset().y);
                let target_y = reading_scroll_offset_for_child(
                    child_idx,
                    top,
                    (max_y > 0.0).then_some(max_y),
                );
                let off = scroll_handle.offset();
                scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
                slot.last_matched = slot
                    .anchors
                    .iter()
                    .find(|a| a.child_index == child_idx)
                    .cloned();
                slot.pending_refine_item = Some((child_idx, 0, READING_JUMP_TOP_MARGIN));
            }
        } else if let Some(ref_idx) = slot.pending_ref_jump.take()
            && let Some(&item_idx) = slot.ref_index_to_item_idx.get(&ref_idx)
            && let Some(&top) = slot.child_tops.get(item_idx)
        {
            let max_y = f32::from(scroll_handle.max_offset().y);
            let target_y = reading_scroll_offset_for_child(
                item_idx,
                top,
                (max_y > 0.0).then_some(max_y),
            );
            let off = scroll_handle.offset();
            scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
            slot.pending_refine_item = Some((item_idx, 0, READING_JUMP_TOP_MARGIN));
        } else if let Some(child_idx) = slot.pending_child_jump.take()
            && let Some(&top) = slot.child_tops.get(child_idx)
        {
            let max_y = f32::from(scroll_handle.max_offset().y);
            let viewport_h = f32::from(scroll_handle.bounds().size.height);
            let top_margin = if viewport_h > 1.0 {
                (viewport_h * 0.22).clamp(READING_JUMP_TOP_MARGIN, 180.0)
            } else {
                READING_JUMP_TOP_MARGIN
            };
            let target_y = reading_scroll_offset_with_margin(
                child_idx,
                top,
                top_margin,
                (max_y > 0.0).then_some(max_y),
            );
            let off = scroll_handle.offset();
            scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
            slot.pending_refine_item = Some((child_idx, 0, top_margin));
        }
    });

    if overlay.popover.is_none() {
        cache.active_hover_slot.set(None);
    }

    let scroll_y = (-f32::from(scroll_handle.offset().y)).max(0.0);
    let viewport_h = f32::from(scroll_handle.bounds().size.height);
    let (slice, notes_placeholder_h) = {
        let mut store = cache.heights.borrow_mut();
        let slice = if viewport_h <= 1.0 && store.item_heights.len() <= READING_SMALL_DOC_ITEM_LIMIT
        {
            VisibleSlice {
                start: 0,
                end: store.item_heights.len(),
                top_spacer: 0.0,
                bottom_spacer: 0.0,
                total_height: store.height_index.total_height(),
            }
        } else {
            let s = store.height_index.visible_slice(
                scroll_y,
                viewport_h,
                READING_OVERSCAN_ABOVE,
                READING_OVERSCAN_BELOW,
                READING_FALLBACK_WINDOW_H,
            );
            VisibleSlice {
                start: s.start,
                end: s.end,
                top_spacer: s.top_spacer,
                bottom_spacer: s.bottom_spacer,
                total_height: s.total_height,
            }
        };
        let notes_h = if annotations.is_empty() {
            0.0
        } else {
            if store.notes_measured_count != annotations.len() || store.notes_height <= 0.0 {
                store.notes_height = 18.0 + 52.0 + (annotations.len() as f32) * 76.0;
                store.notes_measured_count = 0;
            }
            store.notes_height
        };
        (slice, notes_h)
    };

    let mount_notes = !annotations.is_empty() && slice.end >= model.items.len();
    let effective_bottom_spacer =
        slice.bottom_spacer + if !annotations.is_empty() && !mount_notes {
            notes_placeholder_h
        } else {
            0.0
        };
    let has_top_spacer = slice.top_spacer > 0.0;
    let has_bottom_spacer = effective_bottom_spacer > 0.0;

    // Seamless full-width editorial column centered on the Quiet Paper surface (zero card border/shadow).
    // `article` explicitly sets `.line_height(px(line_height))` so the larger wheel-scroll line height
    // configured on `reader-reading-canvas` never leaks into prose typography.
    let mut article = div()
        .flex()
        .flex_col()
        .w_full()
        .when(!full_width, |d| d.max_w(px(max_width + 96.0)))
        .px(px(48.))
        .pt(px(ARTICLE_PAD_TOP))
        .pb(px(72.))
        .line_height(px(line_height));

    if has_top_spacer {
        article = article.child(div().w_full().flex_none().h(px(slice.top_spacer)));
    }

    let select = SelectionPaint {
        blocks: &overlay.text_blocks,
        selection: overlay.selection.as_ref(),
        selection_bg,
        read_aloud: overlay.read_aloud_highlight.clone(),
        read_aloud_bg,
    };
    let mut mounted_refs: Vec<(usize, usize)> = Vec::new();
    let empty_layout = InlineSpanLayout {
        highlights: Vec::new(),
        click_targets: Vec::new(),
        rtl: false,
    };

    for (rel_idx, vec_idx) in (slice.start..slice.end).enumerate() {
        let gap_below = item_gap_below(&model.items, vec_idx);
        let child_el = match &model.items[vec_idx] {
            CachedReadingItem::TitleHeader {
                meta_text,
                display_title,
                title_rtl,
            } => {
                let title_sz = (font_size * 1.65).clamp(24.0, 34.0);
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(8.))
                    .pb(px(20.))
                    .border_b_1()
                    .border_color(rule_color)
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .line_height(px((11. * theme.scale * 1.4).round()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_ink)
                            .child(meta_text.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .when(*title_rtl, |d| d.text_right())
                            .font_family(SharedString::from("Source Serif 4"))
                            .text_size(px(title_sz))
                            .line_height(px((title_sz * 1.28).round()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child(display_title.clone()),
                    )
            }
            CachedReadingItem::EmptyNotice => div()
                .py(px(24.))
                .font_family(body_font.clone())
                .text_size(px(font_size))
                .line_height(px(line_height))
                .text_color(muted_ink)
                .child("No extractable text was found in this document. Switch back to PDF view to inspect scanned pages or vector graphics."),
            CachedReadingItem::Heading {
                level,
                display_text,
                rtl,
                is_references,
            } => {
                if *is_references {
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .pt(px(20.))
                        .border_t_1()
                        .border_color(rule_color)
                        .child(
                            div()
                                .w_full()
                                .when(*rtl, |d| d.text_right())
                                .font_family(SharedString::from("Source Serif 4"))
                                .text_size(px(font_size + 4.5))
                                .line_height(px(((font_size + 4.5) * 1.3).round()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ink)
                                .child(display_text.clone()),
                        )
                } else {
                    let (size_delta, top_pad, weight) = match level {
                        1 => (5.0, 14.0, FontWeight::SEMIBOLD),
                        2 => (2.5, 10.0, FontWeight::SEMIBOLD),
                        _ => (1.0, 6.0, FontWeight::MEDIUM),
                    };
                    let h_size = font_size + size_delta;
                    div()
                        .w_full()
                        .pt(px(top_pad))
                        .when(*rtl, |d| d.text_right())
                        .font_family(SharedString::from("Source Serif 4"))
                        .text_size(px(h_size))
                        .line_height(px((h_size * 1.34).round()))
                        .font_weight(weight)
                        .text_color(ink)
                        .child(display_text.clone())
                }
            }
            CachedReadingItem::Paragraph {
                item_idx,
                text,
                span_slot,
            } => {
                let layout = cache
                    .tier_b_spans
                    .get(*span_slot)
                    .unwrap_or(&empty_layout);
                render_rich_inline_text_from_layout(
                    format!("reading-para-{item_idx}"),
                    *span_slot,
                    model.span_sources.get(*span_slot).map_or(0, |s| s.page_index),
                    text,
                    layout,
                    &cache.active_hover_slot,
                    &dispatch,
                    &select,
                )
                .w_full()
                .font_family(body_font.clone())
                .text_size(px(font_size))
                .line_height(px(line_height))
                .text_color(ink)
            }
            CachedReadingItem::Figure {
                item_idx,
                page_index,
                label,
                caption,
                image,
                caption_span_slot,
            } => {
                let cap_layout = caption_span_slot
                    .and_then(|s| cache.tier_b_spans.get(s).map(|l| (s, l)));
                render_inline_figure_block(
                    *item_idx,
                    *page_index,
                    label,
                    caption,
                    image.as_ref(),
                    cap_layout,
                    &cache.active_hover_slot,
                    &body_font,
                    font_size,
                    max_width,
                    ink,
                    muted_ink,
                    rule_color,
                    figure_frame_bg,
                    hover_bg,
                    accent,
                    fig_teal,
                    theme,
                    &dispatch,
                    &select,
                )
            }
            CachedReadingItem::Table {
                item_idx,
                page_index,
                label,
                display_caption,
                headers,
                rows,
                fallback_image,
            } => render_inline_table_block(
                *item_idx,
                *page_index,
                label.as_deref(),
                display_caption.as_ref(),
                headers,
                rows,
                fallback_image.as_ref(),
                &body_font,
                font_size,
                max_width,
                ink,
                muted_ink,
                rule_color,
                strong_rule_color,
                table_header_bg,
                table_alt_bg,
                figure_frame_bg,
                hover_bg,
                accent,
                theme,
                &dispatch,
            ),
            CachedReadingItem::SynthesizedReferencesHeader => div()
                .flex()
                .flex_col()
                .w_full()
                .pt(px(20.))
                .border_t_1()
                .border_color(rule_color)
                .child(
                    div()
                        .font_family(SharedString::from("Source Serif 4"))
                        .text_size(px(font_size + 3.5))
                        .line_height(px(((font_size + 3.5) * 1.3).round()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ink)
                        .child("References"),
                ),
            CachedReadingItem::ReferenceItem {
                item_idx,
                page_index,
                ref_index,
                text,
                span_slot,
            } => {
                mounted_refs.push((rel_idx, *ref_index));
                let cite_cb = Rc::clone(&dispatch);
                let page_cb = Rc::clone(&dispatch);
                let ref_idx = *ref_index;
                let pg_idx = *page_index;
                let ref_size = (font_size - 2.5).max(12.5);
                let ref_lh = (ref_size * 1.54).round();
                let layout = cache
                    .tier_b_spans
                    .get(*span_slot)
                    .unwrap_or(&empty_layout);
                let ref_text_el = render_rich_inline_text_from_layout(
                    format!("reading-ref-text-{item_idx}"),
                    *span_slot,
                    *page_index,
                    text,
                    layout,
                    &cache.active_hover_slot,
                    &dispatch,
                    &select,
                );
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .w_full()
                    .gap(px(10.))
                    .child(
                        div()
                            .id(SharedString::from(format!("reading-ref-cite-{item_idx}")))
                            .flex()
                            .flex_none()
                            .min_w(px(30.))
                            .h(px(20.))
                            .mt(px(2.))
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .bg(cite_bg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(cite_hover_bg))
                            .on_click(move |_, window, cx| {
                                cite_cb(ReadingViewAction::ClickCitation(ref_idx), window, cx);
                            })
                            .text_size(px(10.5 * theme.scale))
                            .line_height(px((10.5 * theme.scale * 1.35).round()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child(format!("[{ref_idx}]")),
                    )
                    .child(
                        ref_text_el
                            .flex_1()
                            .min_w_0()
                            .font_family(body_font.clone())
                            .text_size(px(ref_size))
                            .line_height(px(ref_lh))
                            .text_color(ink),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("reading-ref-page-{item_idx}")))
                            .flex()
                            .flex_none()
                            .px(px(5.))
                            .py(px(1.))
                            .mt(px(2.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(move |_, window, cx| {
                                page_cb(ReadingViewAction::JumpToPdfPage(pg_idx), window, cx);
                            })
                            .text_size(px(10.5 * theme.scale))
                            .line_height(px((10.5 * theme.scale * 1.4).round()))
                            .text_color(muted_ink)
                            .whitespace_nowrap()
                            .child(format!("PDF p. {}", pg_idx + 1)),
                    )
            }
        };

        article = article.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .when(gap_below > 0.0, |d| d.pb(px(gap_below)))
                .child(child_el),
        );
    }

    if has_bottom_spacer {
        article = article.child(div().w_full().flex_none().h(px(effective_bottom_spacer)));
    }

    // Reader Annotations summary at bottom (mounted only when scrolled to the bottom window).
    if mount_notes {
        let mut notes_block = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(8.))
            .pt(px(20.))
            .border_t_1()
            .border_color(rule_color)
            .child(
                div()
                    .font_family(SharedString::from("Source Serif 4"))
                    .text_size(px(15.))
                    .line_height(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ink)
                    .child(format!("Reader Annotations ({})", annotations.len())),
            );

        for (ann_idx, ann) in annotations.iter().enumerate() {
            let dot = parse_hex_color(&ann.color).unwrap_or(theme.amber);
            let quote = ann.text.clone().filter(|t| !t.trim().is_empty());
            let page_index = ann.page_index;
            let jump_cb = Rc::clone(&dispatch);

            let mut body = div().flex().flex_1().flex_col().min_w_0().gap(px(4.));
            if let Some(q) = quote {
                let clipped = safe_truncate_chars(q.trim(), 280);
                let (display_q, q_rtl) = format_bidi_display(&clipped);
                body = body.child(
                    div()
                        .w_full()
                        .when(q_rtl, |d| d.text_right())
                        .font_family(SharedString::from("Literata"))
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(ink)
                        .child(format!("“{display_q}”")),
                );
            }
            if !ann.comment.trim().is_empty() {
                let clipped = safe_truncate_chars(ann.comment.trim(), 280);
                let (display_c, c_rtl) = format_bidi_display(&clipped);
                body = body.child(
                    div()
                        .w_full()
                        .when(c_rtl, |d| d.text_right())
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .text_color(muted_ink)
                        .child(display_c),
                );
            }
            if !ann.tags.is_empty() {
                let mut tag_row = div().flex().flex_row().flex_wrap().gap(px(4.)).pt(px(2.));
                for t in &ann.tags {
                    tag_row = tag_row.child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(with_alpha(ink, 0.08))
                            .text_size(px(10. * theme.scale))
                            .line_height(px((10. * theme.scale * 1.4).round()))
                            .text_color(muted_ink)
                            .child(t.clone()),
                    );
                }
                body = body.child(tag_row);
            }

            notes_block = notes_block.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(with_alpha(dot, 0.10))
                    .child(div().w(px(3.)).flex_none().rounded_full().bg(dot))
                    .child(body)
                    .child(
                        div()
                            .id(SharedString::from(format!("reading-ann-page-{ann_idx}")))
                            .flex()
                            .flex_none()
                            .h(px(20.))
                            .items_center()
                            .px(px(6.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(move |_, window, cx| {
                                jump_cb(ReadingViewAction::JumpToPdfPage(page_index), window, cx);
                            })
                            .text_size(px(10.5 * theme.scale))
                            .line_height(px((10.5 * theme.scale * 1.4).round()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_ink)
                            .whitespace_nowrap()
                            .child(format!("PDF p. {}", page_index + 1)),
                    ),
            );
        }
        article = article.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .pt(px(18.))
                .child(notes_block),
        );
    }

    let article = attach_virtualized_reading_nav_bounds(
        article,
        slice,
        has_top_spacer,
        has_bottom_spacer,
        mount_notes,
        annotations.len(),
        mounted_refs,
        cache.layout_gen,
        &cache.heights,
        &overlay.ref_bounds,
        scroll_handle,
    );

    let dismiss_cb = Rc::clone(&dispatch);
    let scroll_cb = Rc::clone(&dispatch);
    let mouse_up_cb = Rc::clone(&dispatch);
    let mouse_up_out_cb = Rc::clone(&dispatch);
    let scrollbar_cb = Rc::clone(&dispatch);
    let has_pinned_popover = overlay.popover_pinned;
    // Wheel scroll uses `window.line_height()` on the scroll container (~120px per 3-line notch);
    // `article` resets `.line_height(px(line_height))` so prose spacing stays untouched.
    let wheel_line_height = (line_height * 1.4).max(40.0);
    let scroll_canvas = div()
        .id("reader-reading-canvas")
        .flex()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .line_height(px(wheel_line_height))
        .bg(paper_bg)
        .items_center()
        .when(has_pinned_popover, |d| {
            d.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                dismiss_cb(ReadingViewAction::DismissPopover, window, cx);
            })
        })
        .on_scroll(move |_, window, cx| {
            scroll_cb(ReadingViewAction::ScrollActivity, window, cx);
        })
        // A release anywhere ends a drag selection; text blocks do not stop the press, so a
        // plain click with an empty drag reaches here and clears the old selection.
        .on_mouse_up(MouseButton::Left, move |ev, window, cx| {
            mouse_up_cb(
                ReadingViewAction::SelectionEnd {
                    x: f32::from(ev.position.x),
                    y: f32::from(ev.position.y),
                },
                window,
                cx,
            );
        })
        .on_mouse_up_out(MouseButton::Left, move |ev, window, cx| {
            mouse_up_out_cb(
                ReadingViewAction::SelectionEnd {
                    x: f32::from(ev.position.x),
                    y: f32::from(ev.position.y),
                },
                window,
                cx,
            );
        })
        .child(article);

    // Seamless full-viewport Quiet Paper surface: sticky 1px-hairline top bar + continuous scroll canvas.
    let mut root = div()
        .relative()
        .flex()
        .flex_1()
        .flex_col()
        .w_full()
        .min_w_0()
        .min_h_0()
        .bg(paper_bg)
        .child(typography_bar)
        .child(scroll_canvas)
        .child(crate::scrollbar::reader_scrollbar_with_on_scroll(
            scroll_handle,
            gpui::Axis::Vertical,
            ink,
            move |window, cx| {
                scrollbar_cb(ReadingViewAction::ScrollActivity, window, cx);
            },
        ));

    // Floating hover / pinned card for citations, figure / table mentions, and internal / external
    // links (the same cards the PDF view shows).
    let ReadingOverlay {
        popover,
        popover_anchor,
        popover_pinned,
        resolved_refs,
        popover_thumb,
        link_card,
        lightbox,
        lightbox_scroll,
        ref_bounds: _,
        selection: _,
        text_blocks: _,
        floating_bar,
        floating_bar_anchor,
        read_aloud_highlight: _,
    } = overlay;
    if let (Some(pop), Some((ax, ay))) = (popover, popover_anchor) {
        let action_dispatch = Rc::clone(&dispatch);
        let on_popover_action = move |act: PopoverAction, window: &mut Window, cx: &mut App| {
            action_dispatch(ReadingViewAction::Popover(act), window, cx);
        };
        let card = match (pop, link_card) {
            (ActiveReaderPopover::InternalLink { .. }, Some(lc)) => {
                render_internal_link_card(lc, popover_pinned, theme, on_popover_action)
            }
            _ => render_citation_popover(
                pop,
                &resolved_refs,
                popover_thumb,
                popover_pinned,
                theme,
                on_popover_action,
            ),
        };
        let hover_dispatch = Rc::clone(&dispatch);
        let host = div()
            .id("reading-hover-card")
            .occlude()
            .pt(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_hover(move |hovered: &bool, window, cx| {
                hover_dispatch(ReadingViewAction::CardHover(*hovered), window, cx);
            })
            .child(card);
        root = root.child(deferred(
            anchored()
                .position(gpui::point(px(ax - 12.0), px(ay)))
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(8.))
                .child(host),
        ));
    }

    // Annotation bar for a finished text selection, opened just below the pointer.
    if let (Some(bar), Some((fx, fy))) = (floating_bar, floating_bar_anchor) {
        let host = div()
            .id("reading-selection-bar")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(bar);
        root = root.child(deferred(
            anchored()
                .position(gpui::point(px(fx - 20.0), px(fy + 10.0)))
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(10.))
                .child(host),
        ));
    }

    // Enlarged figure or table: stays inside Reading View with full zoom controls (buttons,
    // Ctrl/Cmd+wheel, trackpad pinch, and keyboard shortcuts).
    if let Some(lb) = lightbox {
        let scrim_cb = Rc::clone(&dispatch);
        let close_cb = Rc::clone(&dispatch);
        let pdf_cb = Rc::clone(&dispatch);
        let zoom_out_cb = Rc::clone(&dispatch);
        let zoom_reset_cb = Rc::clone(&dispatch);
        let zoom_in_cb = Rc::clone(&dispatch);
        let page_index = lb.page_index;
        let has_visual = lb.image.is_some() || lb.table.is_some();
        let zoom_readout = match lb.zoom {
            None => "Fit".to_owned(),
            Some(z) => format!("{}%", (z * 100.0).round() as i32),
        };
        let mut panel = div()
            .id("reading-lightbox-panel")
            .debug_selector(|| "reading-lightbox-panel".into())
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(1160.))
            .when(has_visual, |d| d.h_full().max_h(px(860.)))
            .when(!has_visual, |d| d.max_h_full())
            .gap(px(12.))
            .p(px(16.))
            .rounded(px(10.))
            .border_1()
            .border_color(rule_color)
            .bg(paper_bg)
            .shadow(theme.raised_shadow())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(lightbox_zoom_layer(Rc::clone(&dispatch)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(14. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child(lb.label.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(2.))
                                    .px(px(4.))
                                    .py(px(2.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(rule_color)
                                    .bg(figure_frame_bg)
                                    .child(
                                        div()
                                            .id("reading-lightbox-zoom-out")
                                            .debug_selector(|| "reading-lightbox-zoom-out".into())
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(24.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .on_click(move |_, window, cx| {
                                                zoom_out_cb(
                                                    ReadingViewAction::ZoomLightbox(1.0 / 1.2),
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .child(icon("zoom-out", 14., ink)),
                                    )
                                    .child(
                                        div()
                                            .id("reading-lightbox-zoom-readout")
                                            .debug_selector(|| {
                                                "reading-lightbox-zoom-readout".into()
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .h(px(24.))
                                            .min_w(px(44.))
                                            .px(px(6.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .on_click(move |_, window, cx| {
                                                zoom_reset_cb(
                                                    ReadingViewAction::ResetLightboxZoom,
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .text_size(px(11.5 * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(ink)
                                            .whitespace_nowrap()
                                            .child(zoom_readout),
                                    )
                                    .child(
                                        div()
                                            .id("reading-lightbox-zoom-in")
                                            .debug_selector(|| "reading-lightbox-zoom-in".into())
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(24.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .on_click(move |_, window, cx| {
                                                zoom_in_cb(
                                                    ReadingViewAction::ZoomLightbox(1.2),
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .child(icon("zoom-in", 14., ink)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("reading-lightbox-pdf")
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        pdf_cb(
                                            ReadingViewAction::JumpToPdfPage(page_index),
                                            window,
                                            cx,
                                        );
                                    })
                                    .text_size(px(12. * theme.scale))
                                    .text_color(accent)
                                    .child(format!("Show in PDF p.{}", page_index + 1)),
                            )
                            .child(
                                div()
                                    .id("reading-lightbox-close")
                                    .debug_selector(|| "reading-lightbox-close".into())
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(move |_, window, cx| {
                                        close_cb(ReadingViewAction::CloseFigure, window, cx);
                                    })
                                    .text_size(px(12. * theme.scale))
                                    .text_color(muted_ink)
                                    .child("Close"),
                            ),
                    ),
            );
        if let Some(image) = lb.image.as_ref() {
            if let Some(scale) = lb.zoom {
                let sz = image.size(0);
                let raw_w = (sz.width.0.max(1) as f32).max(1.0);
                let raw_h = (sz.height.0.max(1) as f32).max(1.0);
                let nat_w = (raw_w / 2.0).max(240.0);
                let nat_h = (nat_w * (raw_h / raw_w)).max(120.0);
                let disp_w = (nat_w * scale).round().max(64.0);
                let disp_h = (nat_h * scale).round().max(64.0);
                panel = panel.child(
                    div()
                        .id("reading-lightbox-viewport")
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .w_full()
                        .overflow_x_scroll()
                        .overflow_y_scroll()
                        .track_scroll(lightbox_scroll)
                        .rounded(px(8.))
                        .border_1()
                        .border_color(rule_color)
                        .bg(figure_frame_bg)
                        .p(px(12.))
                        .child(img(image.clone()).w(px(disp_w)).h(px(disp_h)).flex_none()),
                );
            } else {
                panel = panel.child(
                    div()
                        .id("reading-lightbox-viewport")
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .w_full()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(rule_color)
                        .bg(figure_frame_bg)
                        .p(px(12.))
                        .child(
                            img(image.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                );
            }
        } else if let Some(tbl) = lb.table.as_ref() {
            let scale = lb.zoom.unwrap_or(1.0);
            let base_cell_sz = (font_size - 2.5).max(12.0);
            let min_col_w = lb.zoom.map(|z| {
                let base_col_w = (760.0 / tbl.headers.len().max(1) as f32).clamp(90.0, 240.0);
                (base_col_w * z).clamp(56.0, 960.0)
            });
            let table_el = render_booktabs_table(
                &tbl.headers,
                &tbl.rows,
                &body_font,
                base_cell_sz,
                scale,
                min_col_w,
                ink,
                muted_ink,
                rule_color,
                strong_rule_color,
                table_header_bg,
                table_alt_bg,
            );
            panel = panel.child(
                div()
                    .id("reading-lightbox-viewport")
                    .flex()
                    .flex_1()
                    .flex_col()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .overflow_x_scroll()
                    .overflow_y_scroll()
                    .track_scroll(lightbox_scroll)
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rule_color)
                    .bg(figure_frame_bg)
                    .p(px(12.))
                    .child(table_el),
            );
        }
        if !lb.caption.trim().is_empty() {
            panel = panel.child(
                div()
                    .id("reading-lightbox-caption")
                    .occlude()
                    .flex_none()
                    .max_h(px(130.))
                    .overflow_y_scroll()
                    .font_family(body_font.clone())
                    .text_size(px((font_size - 2.0).max(12.5)))
                    .line_height(px(((font_size - 2.0).max(12.5) * 1.5).round()))
                    .text_color(muted_ink)
                    .child(lb.caption.trim().to_owned()),
            );
        }
        root = root.child(
            div()
                .id("reading-lightbox")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(28.))
                .bg(with_alpha(rgb(0x000000).into(), 0.62))
                .on_click(move |_, window, cx| {
                    scrim_cb(ReadingViewAction::CloseFigure, window, cx);
                })
                .child(panel),
        );
    }

    root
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
) -> Div {
    let heights = Rc::clone(heights);
    let owner = Rc::clone(owner);
    let scroll_handle = scroll_handle.clone();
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

        let needs_refresh = with_reading_nav_slot(&owner, |slot| {
            if let Some(tops) = updated_tops {
                slot.child_tops = tops;
            }

            if let Some((target_idx, attempts, top_margin)) = slot.pending_refine_item.take() {
                let max_y = f32::from(scroll_handle.max_offset().y);
                if (slice.start..slice.end).contains(&target_idx) {
                    let rel_idx = target_idx - slice.start;
                    if let Some(&b) = bounds.get(item_offset + rel_idx) {
                        let exact_top = (f32::from(b.origin.y) - article_origin_y).max(0.0);
                        let refined_y = reading_scroll_offset_with_margin(
                            target_idx,
                            exact_top,
                            top_margin,
                            (max_y > 0.0).then_some(max_y),
                        );
                        if (refined_y - cur_scroll_y).abs() > 2.0 {
                            let off = scroll_handle.offset();
                            scroll_handle.set_offset(gpui::point(off.x, px(-refined_y)));
                            return true;
                        }
                    }
                    return false;
                } else if attempts < 2
                    && let Some(&top) = slot.child_tops.get(target_idx)
                {
                    let target_y = reading_scroll_offset_with_margin(
                        target_idx,
                        top,
                        top_margin,
                        (max_y > 0.0).then_some(max_y),
                    );
                    let off = scroll_handle.offset();
                    scroll_handle.set_offset(gpui::point(off.x, px(-target_y)));
                    slot.pending_refine_item = Some((target_idx, attempts + 1, top_margin));
                    return true;
                }
                return false;
            }

            if above_viewport_delta.abs() > 1.0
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
                if (adjusted_y - cur_scroll_y).abs() > 1.0 {
                    scroll_handle.set_offset(gpui::point(off.x, px(-adjusted_y)));
                    return true;
                }
            }
            false
        });

        if needs_refresh {
            window.refresh();
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn render_inline_figure_block(
    item_idx: usize,
    page_index: usize,
    label: &str,
    caption: &str,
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
                .rounded(px(8.))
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
                .rounded(px(8.))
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
                                    .rounded(px(5.))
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
                                    .child("Enlarge"),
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
                                .rounded(px(5.))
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
                                .child(format!("Open in PDF p.{}", page_index + 1)),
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
            caption.trim(),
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
                                    .rounded(px(5.))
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
                                    .child("Enlarge"),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("reading-tbl-jump-{item_idx}")))
                                .flex()
                                .flex_none()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(5.))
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
                                .child(format!("Open in PDF p.{}", page_index + 1)),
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
                .rounded(px(8.))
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
    options: &ReadingViewOptions,
    current_page: usize,
    palette: ReadingPalette,
    scale: f32,
    dispatch: &Rc<dyn Fn(ReadingViewAction, &mut Window, &mut App)>,
) -> Div {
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
        .rounded(px(6.))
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
                .rounded(px(4.))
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
                .rounded(px(5.))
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
                .rounded(px(5.))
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
    let measure_choices: [(&str, &str, f32, bool); 4] = [
        (
            "reading-measure-narrow",
            "Narrow",
            ReadingViewOptions::MEASURE_NARROW,
            !is_full && max_width < 750.0,
        ),
        (
            "reading-measure-medium",
            "Medium",
            ReadingViewOptions::MEASURE_MEDIUM,
            !is_full && (750.0..920.0).contains(&max_width),
        ),
        (
            "reading-measure-wide",
            "Wide",
            ReadingViewOptions::MEASURE_WIDE,
            !is_full && (920.0..1400.0).contains(&max_width),
        ),
        (
            "reading-measure-full",
            "Full",
            ReadingViewOptions::MEASURE_FULL,
            is_full,
        ),
    ];
    let mut measure_group = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .rounded(px(6.))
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
                .rounded(px(4.))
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
        .rounded(px(5.))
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
                .child(format!("Jump to PDF p.{}", current_page + 1)),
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
                .child(measure_group),
        )
        .child(back_btn)
}

// ------------------------------------------------------------------------------------------------
// Unit Tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_word(text: &str, x: f32, y: f32, w: f32, h: f32, line: u32) -> TextWord {
        TextWord {
            text: text.to_owned(),
            x,
            y,
            w,
            h,
            line,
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
        }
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
            for (r, _) in &layout.click_targets {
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
        cache.ensure_tier_b(&[], "", PageAppearance::Normal, accent, fig_teal, amber);
        cache.ensure_layout(&opts, 1100.0, 1.0);
        let (a0, b0, l0) = (cache.tier_a_gen, cache.tier_b_gen, cache.layout_gen);
        assert_eq!((a0, b0, l0), (1, 1, 1));

        // Identical inputs reuse all three tiers with zero rebuilds.
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        cache.ensure_tier_b(&[], "", PageAppearance::Normal, accent, fig_teal, amber);
        cache.ensure_layout(&opts, 1100.0, 1.0);
        assert_eq!((cache.tier_a_gen, cache.tier_b_gen, cache.layout_gen), (a0, b0, l0));

        // Changing find_query or annotations invalidates Tier B only (Tier A & layout stay cached).
        cache.ensure_tier_a("Demo Paper", Some(&doc), &figures, &links);
        cache.ensure_tier_b(&[], "neural", PageAppearance::Normal, accent, fig_teal, amber);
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
        cache.ensure_tier_b(&[ann], "neural", PageAppearance::Dark, accent, fig_teal, amber);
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
        cache.ensure_tier_b(&[], "neural", PageAppearance::Dark, accent, fig_teal, amber);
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
        demo_cache.ensure_tier_b(&demo_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
        demo_cache.ensure_layout(&opts, 1100.0, 1.0);
        let demo_total_items = demo_cache.tier_a.as_ref().map_or(0, |m| m.items.len());

        let scroll_iters = 200usize;
        let mut demo_mounted_sum = 0usize;
        let t1 = Instant::now();
        for i in 0..scroll_iters {
            demo_cache.ensure_tier_a("Demo Paper", Some(&demo_doc), &[], &demo_links);
            demo_cache.ensure_tier_b(&demo_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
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
        big_cache.ensure_tier_b(&big_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
        big_cache.ensure_layout(&opts, 1100.0, 1.0);
        let big_cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
        let big_total_items = big_cache.tier_a.as_ref().map_or(0, |m| m.items.len());

        let mut big_mounted_sum = 0usize;
        let t3 = Instant::now();
        for i in 0..scroll_iters {
            big_cache.ensure_tier_a("20-Page Paper", Some(&big_doc), &[], &big_links);
            big_cache.ensure_tier_b(&big_anns, "", PageAppearance::Normal, accent, fig_teal, amber);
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
                "نتائج",
                "مهمة.",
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
}
