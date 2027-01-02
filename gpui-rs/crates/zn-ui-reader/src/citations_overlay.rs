use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{
    App, ClickEvent, Div, FontWeight, InteractiveElement, MouseButton, ObjectFit, ParentElement,
    RenderImage, ScrollEvent, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    StyledImage, Window, div, img, px, rgb,
};
use zn_ui_theme::{ThemeTokens, divider, icon, icon_button, with_alpha};

use crate::pdf_engine::{NormalizedRect, PdfDocumentData, PdfLinkTarget, TextWord};

/// Horizontal gap (normalized page width) that separates independent text columns on a line.
const COLUMN_GAP_THRESHOLD: f32 = 0.08;
/// Left-margin threshold for recognizing bibliography `[N]` entries and figure/table captions.
const LEFT_MARGIN_MAX_X: f32 = 0.16;
/// Maximum valid 1-based reference index for inline numeric citations.
const MAX_REF_INDEX: usize = 500;
/// Maximum number of reference indices expanded from a single numeric range (e.g. `[1–12]`).
const MAX_RANGE_EXPAND: usize = 12;
/// Standard floating popover card width in CSS pixels.
pub const POPOVER_CARD_WIDTH: f32 = 360.0;
/// Padding around the page window inside an internal-link card, in CSS pixels.
pub const LINK_PREVIEW_CARD_PADDING: f32 = 8.0;
/// Height of an internal-link card's header row, in CSS pixels.
pub const LINK_PREVIEW_HEADER_HEIGHT: f32 = 36.0;
/// Gap between consecutive pages inside an internal-link card, in CSS pixels.
pub const LINK_CARD_PAGE_GAP: f32 = 8.0;
/// Height of the "Show page N" rows above and below the pages of an internal-link card.
pub const LINK_CARD_MORE_ROW_HEIGHT: f32 = 26.0;

/// Placement computed for an anchored floating card in container CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatingCardPlacement {
    pub left: f32,
    pub top: f32,
    /// `true` when placed above the anchor rect, `false` when flipped below.
    pub placed_above: bool,
}

/// Compute `(left, top)` in container CSS pixels for a floating card of size `(card_w, card_est_h)`
/// anchored to `anchor_rect` (normalized `[0, 1]` inside `(container_w, container_h)`).
///
/// Places the card directly above the anchor rect when there is room (`anchor_y >= card_est_h + 12.0`),
/// otherwise flips below it. Horizontally centered on the anchor rect and clamped to
/// `[8.0, (container_w - card_w - 8.0).max(8.0)]`.
pub fn place_floating_card(
    anchor_rect: NormalizedRect,
    container_w: f32,
    container_h: f32,
    card_w: f32,
    card_est_h: f32,
) -> FloatingCardPlacement {
    const GAP: f32 = 8.0;
    const MARGIN: f32 = 8.0;

    let anchor_x = anchor_rect.x * container_w;
    let anchor_y = anchor_rect.y * container_h;
    let anchor_w = anchor_rect.w * container_w;
    let anchor_h = anchor_rect.h * container_h;

    let max_left = (container_w - card_w - MARGIN).max(MARGIN);
    let left = (anchor_x + anchor_w * 0.5 - card_w * 0.5).clamp(MARGIN, max_left);

    if anchor_y >= card_est_h + 12.0 {
        let top = (anchor_y - card_est_h - GAP).max(MARGIN);
        FloatingCardPlacement {
            left,
            top,
            placed_above: true,
        }
    } else {
        let desired_top = anchor_y + anchor_h + GAP;
        let max_top = (container_h - card_est_h - MARGIN).max(desired_top.min(container_h - MARGIN));
        let top = desired_top.clamp(MARGIN, max_top.max(MARGIN));
        FloatingCardPlacement {
            left,
            top,
            placed_above: false,
        }
    }
}

/// Detected inline numeric or author-year citation on a PDF page.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineCitationHit {
    pub page_index: usize,
    pub rect: NormalizedRect,
    pub raw_text: String,
    /// 1-based indices into the document's reference list.
    pub ref_indices: Vec<usize>,
}

/// Detected in-text mention of a figure or table (e.g. `"Figure 1"`, `"Fig. 2"`, `"Table 1"`).
#[derive(Debug, Clone, PartialEq)]
pub struct FigureMentionHit {
    pub page_index: usize,
    pub rect: NormalizedRect,
    pub label: String,
    /// `"figure"` or `"table"`.
    pub kind: String,
    pub number: usize,
}

/// Detected in-text mention of supplementary material or an appendix
/// (e.g. `"Supplementary Fig. S1"`, `"Table S1"`, `"Supplementary Information"`, `"Appendix A"`).
#[derive(Debug, Clone, PartialEq)]
pub struct SupplementaryMentionHit {
    pub page_index: usize,
    pub rect: NormalizedRect,
    pub label: String,
    /// `"figure"`, `"table"`, `"appendix"`, or `"material"`.
    pub kind: String,
}

/// Detected bibliography entry on a References page (`[N]` or `N.`) supporting reverse-jump.
#[derive(Debug, Clone, PartialEq)]
pub struct BibEntryHit {
    pub page_index: usize,
    pub rect: NormalizedRect,
    pub ref_index: usize,
    pub raw_text: String,
}

/// Detected clickable URL, DOI, or native PDF `/Link` annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfLinkHit {
    pub page_index: usize,
    pub rect: NormalizedRect,
    pub target_url: String,
    pub target_page: Option<usize>,
    pub target_y: Option<f32>,
}

/// Per-page document intelligence hits extracted from `PdfDocumentData::page_words` and `/Annots`.
#[derive(Debug, Clone, Default)]
pub struct DocumentIntelligence {
    pub citations_by_page: Vec<Vec<InlineCitationHit>>,
    pub mentions_by_page: Vec<Vec<FigureMentionHit>>,
    pub supplementary_by_page: Vec<Vec<SupplementaryMentionHit>>,
    pub bib_entries_by_page: Vec<Vec<BibEntryHit>>,
    pub links_by_page: Vec<Vec<PdfLinkHit>>,
}

/// Active floating reader popover anchored to a hovered or clicked citation, figure, supp, or bib hit.
#[derive(Debug, Clone)]
pub enum ActiveReaderPopover {
    Citation {
        page_index: usize,
        anchor_rect: NormalizedRect,
        raw_text: String,
        ref_indices: Vec<usize>,
    },
    FigureMention {
        page_index: usize,
        anchor_rect: NormalizedRect,
        label: String,
        caption: String,
        target_page: usize,
    },
    Supplementary {
        page_index: usize,
        anchor_rect: NormalizedRect,
        label: String,
        kind: String,
        target_page: Option<usize>,
    },
    BibReverseJump {
        page_index: usize,
        anchor_rect: NormalizedRect,
        ref_index: usize,
        sites: Vec<(usize, NormalizedRect, String)>,
    },
    /// Native internal PDF `/Link` (LaTeX `\ref`, `\eqref`, theorem, section and footnote links),
    /// opened pinned on right-click: a scrollable window onto the page it points to, which can
    /// grow to the pages before and after.
    InternalLink {
        page_index: usize,
        anchor_rect: NormalizedRect,
        target_page: usize,
        target_y: Option<f32>,
        /// Part of the target page the window shows first (see `pdf_engine::link_preview_region`);
        /// its `x`/`w` crop every page to the text block.
        region: NormalizedRect,
        /// First and last page shown; both start at `target_page`.
        first_page: usize,
        last_page: usize,
    },
    /// External URL, DOI or `mailto:` link: the address it opens.
    ExternalLink {
        page_index: usize,
        anchor_rect: NormalizedRect,
        url: String,
    },
}

impl ActiveReaderPopover {
    pub fn anchor_info(&self) -> (usize, NormalizedRect) {
        match self {
            Self::Citation {
                page_index,
                anchor_rect,
                ..
            }
            | Self::FigureMention {
                page_index,
                anchor_rect,
                ..
            }
            | Self::Supplementary {
                page_index,
                anchor_rect,
                ..
            }
            | Self::BibReverseJump {
                page_index,
                anchor_rect,
                ..
            }
            | Self::InternalLink {
                page_index,
                anchor_rect,
                ..
            }
            | Self::ExternalLink {
                page_index,
                anchor_rect,
                ..
            } => (*page_index, *anchor_rect),
        }
    }

    pub fn estimated_height(&self) -> f32 {
        match self {
            Self::Citation { ref_indices, .. } => {
                if ref_indices.len() > 1 {
                    320.0
                } else {
                    210.0
                }
            }
            Self::FigureMention { .. } => 330.0,
            Self::Supplementary { .. } => 140.0,
            Self::BibReverseJump { sites, .. } => (130.0 + (sites.len().min(4) as f32) * 34.0).min(290.0),
            // The reader sizes internal-link cards from the page (`internal_link_card_size`).
            Self::InternalLink { .. } => 260.0,
            Self::ExternalLink { .. } => 88.0,
        }
    }
}

/// Size `(card_width, card_height, window_width, window_height)` in CSS px of an internal-link
/// card whose window first shows `region` of a `page_w_pt` x `page_h_pt` page.
///
/// The page is drawn at `px_per_pt`, the zoom of the page being read, so the card's text is the
/// same size as the text around the link (as in Evince), then shrunk if needed so the card fits
/// in `max_w` x `max_h`. The window then scrolls through the rest of the page.
pub fn internal_link_card_size(
    region: NormalizedRect,
    page_w_pt: f32,
    page_h_pt: f32,
    px_per_pt: f32,
    max_w: f32,
    max_h: f32,
) -> (f32, f32, f32, f32) {
    let chrome_w = 2.0 * LINK_PREVIEW_CARD_PADDING;
    let chrome_h = LINK_PREVIEW_HEADER_HEIGHT + LINK_PREVIEW_CARD_PADDING;
    let band_w = (region.w * page_w_pt).max(1.0);
    let band_h = (region.h * page_h_pt).max(1.0);
    let zoom = if px_per_pt.is_finite() && px_per_pt > 0.0 { px_per_pt } else { 1.0 };
    let fit_w = ((max_w - chrome_w) / band_w).max(0.05);
    let fit_h = ((max_h - chrome_h) / band_h).max(0.05);
    // Never narrower than a standard card, unless the pane itself is narrower.
    let min_zoom = ((POPOVER_CARD_WIDTH - chrome_w) / band_w).min(fit_w);
    let s = zoom.max(min_zoom).min(fit_w).min(fit_h);
    let (img_w, img_h) = (band_w * s, band_h * s);
    (img_w + chrome_w, img_h + chrome_h, img_w, img_h)
}

/// One page inside an internal-link card.
pub struct LinkCardPage {
    pub page: usize,
    /// Size the page is drawn at, in CSS px.
    pub width: f32,
    pub height: f32,
    /// The page bitmap from the reader's page cache, once rendered.
    pub image: Option<Arc<RenderImage>>,
}

/// What an internal-link card shows.
pub struct InternalLinkCard<'a> {
    pub target_page: usize,
    pub target_y: Option<f32>,
    /// Outline heading the destination falls under, if the PDF has an outline.
    pub section: Option<&'a str>,
    /// Consecutive pages from the first shown to the last shown.
    pub pages: Vec<LinkCardPage>,
    /// Whether the document has a page before the first shown / after the last shown.
    pub has_previous: bool,
    pub has_next: bool,
    /// Size of the scrolling window, in CSS px.
    pub window_w: f32,
    pub window_h: f32,
    /// Fraction of each page's width hidden on the left, so the window shows the text block.
    pub crop_x: f32,
    /// Destination marker position on the target page, as a fraction of its height.
    pub marker_y: Option<f32>,
    pub scroll: ScrollHandle,
}

/// Lightweight display projection of a resolved reference for floating popovers.
#[derive(Debug, Clone)]
pub struct PopoverRefView {
    pub index: usize,
    pub title: String,
    pub meta: String,
    pub doi: Option<String>,
    pub in_library_key: Option<String>,
    pub bib_page: Option<usize>,
}

/// User actions emitted by controls inside the floating citation / figure / bib popover.
#[derive(Debug, Clone, PartialEq)]
pub enum PopoverAction {
    Close,
    ShowInReferences(usize),
    /// Scroll the PDF to where this reference (by 1-based index) sits in the paper's own
    /// reference list and briefly highlight it.
    GoToReference(usize),
    JumpToPage(usize),
    JumpToPageAt { page: usize, y_frac: f32 },
    JumpToFirstCitation(usize),
    OpenLibraryItem(String),
    AddRefIndexToLibrary(usize),
    OpenExternalUrl(String),
    CopyExternalUrl(String),
    /// Add the page before (`previous: true`) or after the pages an internal-link card shows.
    ShowAdjacentPage { previous: bool },
}

impl DocumentIntelligence {
    /// Create an empty intelligence structure sized for `page_count` pages.
    pub fn empty(page_count: usize) -> Self {
        Self {
            citations_by_page: vec![Vec::new(); page_count],
            mentions_by_page: vec![Vec::new(); page_count],
            supplementary_by_page: vec![Vec::new(); page_count],
            bib_entries_by_page: vec![Vec::new(); page_count],
            links_by_page: vec![Vec::new(); page_count],
        }
    }

    pub fn citations_on_page(&self, page_index: usize) -> &[InlineCitationHit] {
        self.citations_by_page
            .get(page_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn mentions_on_page(&self, page_index: usize) -> &[FigureMentionHit] {
        self.mentions_by_page
            .get(page_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn supplementary_on_page(&self, page_index: usize) -> &[SupplementaryMentionHit] {
        self.supplementary_by_page
            .get(page_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn bib_entries_on_page(&self, page_index: usize) -> &[BibEntryHit] {
        self.bib_entries_by_page
            .get(page_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn links_on_page(&self, page_index: usize) -> &[PdfLinkHit] {
        self.links_by_page
            .get(page_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Find the first in-text citation hit referencing `ref_index` (1-based).
    pub fn first_citation_for_ref(&self, ref_index: usize) -> Option<&InlineCitationHit> {
        self.citations_by_page
            .iter()
            .flat_map(|hits| hits.iter())
            .find(|hit| hit.ref_indices.contains(&ref_index))
    }

    /// Find all in-text citation hits referencing `ref_index` (1-based).
    pub fn all_citations_for_ref(&self, ref_index: usize) -> Vec<&InlineCitationHit> {
        self.citations_by_page
            .iter()
            .flat_map(|hits| hits.iter())
            .filter(|hit| hit.ref_indices.contains(&ref_index))
            .collect()
    }

    /// Analyze extracted PDF word layers and native `/Link` annotations across all pages for
    /// inline citations, figure/table mentions, supplementary mentions, bibliography reverse-jump
    /// entries, and clickable links.
    ///
    /// `author_year_index` entries are `(ref_index_1_based, first_author_surname_lower, optional_year)`.
    pub fn analyze(
        doc: &PdfDocumentData,
        author_year_index: &[(usize, String, Option<String>)],
    ) -> Self {
        let page_count = doc.page_words.len().max(doc.page_dims.len());
        let mut citations_by_page = Vec::with_capacity(page_count);
        let mut mentions_by_page = Vec::with_capacity(page_count);
        let mut supplementary_by_page = Vec::with_capacity(page_count);
        let mut bib_entries_by_page = Vec::with_capacity(page_count);
        let mut links_by_page = Vec::with_capacity(page_count);

        let native_links_by_page = doc.extract_pdf_links();

        let normalized_ay: Vec<AuthorYearEntry> = author_year_index
            .iter()
            .filter_map(|(idx, surname, year)| {
                let s = surname.trim().to_lowercase();
                if s.chars().count() < 2 || *idx == 0 {
                    return None;
                }
                let y = year.as_deref().and_then(extract_four_digit_year);
                Some(AuthorYearEntry {
                    ref_index: *idx,
                    surname_lower: s,
                    year: y,
                })
            })
            .collect();

        let mut in_references_pages = false;

        for page_index in 0..page_count {
            let words = doc
                .page_words
                .get(page_index)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let mut page_citations = Vec::new();
            let mut page_mentions = Vec::new();
            let mut page_supp = Vec::new();
            let mut page_bibs = Vec::new();
            let mut page_links = Vec::new();

            if !words.is_empty() {
                let lines = group_words_into_lines(words);

                // Identify if this page contains a References / Bibliography heading.
                let mut ref_heading_y: Option<f32> = None;
                let mut appendix_heading_y: Option<f32> = None;
                for line_words in &lines {
                    let text = join_words_plain(line_words);
                    let line_y = line_words.first().map_or(0.0, |w| w.y);
                    if ref_heading_y.is_none() && is_references_heading(&text) {
                        ref_heading_y = Some(line_y);
                    } else if in_references_pages
                        && appendix_heading_y.is_none()
                        && is_appendix_heading(&text)
                    {
                        appendix_heading_y = Some(line_y);
                    }
                }
                let page_has_ref_heading = ref_heading_y.is_some();

                for line_words in &lines {
                    let segments = split_line_into_segments(line_words);
                    for seg in segments {
                        if seg.words.is_empty() {
                            continue;
                        }
                        let first_x = seg.words[0].x;
                        let line_y = seg.words[0].y;

                        let in_bib_region = if let Some(hy) = ref_heading_y {
                            line_y >= hy - 0.005
                        } else if in_references_pages {
                            appendix_heading_y.is_none_or(|ay| line_y < ay - 0.005)
                        } else {
                            false
                        };

                        let leading_bib_num = if in_bib_region && first_x < LEFT_MARGIN_MAX_X {
                            parse_leading_bib_number(&seg.text)
                        } else {
                            None
                        };

                        if let Some((ref_idx, marker_end)) = leading_bib_num {
                            // Highlight the bibliography marker + opening text as a reverse-jump hit.
                            let span_end = seg.text.len().min(marker_end.max(1));
                            let rect = rect_for_byte_span(&seg, 0, span_end);
                            page_bibs.push(BibEntryHit {
                                page_index,
                                rect,
                                ref_index: ref_idx,
                                raw_text: seg.text.clone(),
                            });
                        }

                        let skip_bib_numbered = (page_has_ref_heading || in_bib_region)
                            && in_bib_region
                            && first_x < LEFT_MARGIN_MAX_X
                            && line_starts_with_bracket_number(&seg.text);

                        // 1. Numeric inline citations: [1], [1,2], [1, 2], [1-3], [1–3]
                        if !skip_bib_numbered {
                            detect_numeric_citations(page_index, &seg, &mut page_citations);
                        }

                        // 2. Author-year inline citations: (Smith et al., 2020), (Patel & Vance, 2026)
                        if !in_bib_region && !normalized_ay.is_empty() {
                            detect_author_year_citations(
                                page_index,
                                &seg,
                                &normalized_ay,
                                &mut page_citations,
                            );
                        }

                        // 3. Supplementary material & appendix mentions (detected first so
                        //    "Supplementary Figure 1" is not duplicated as a main Figure 1 hit)
                        let supp_spans = if !in_bib_region {
                            detect_supplementary_mentions(page_index, &seg, &mut page_supp)
                        } else {
                            Vec::new()
                        };

                        // 4. Figure & Table mentions: Figure 1, Fig. 1, Table 1
                        if !in_bib_region {
                            detect_figure_mentions(
                                page_index,
                                &seg,
                                &supp_spans,
                                &mut page_mentions,
                            );
                        }

                        // 5. Clickable URLs & DOIs (also scanned inside bibliography entries)
                        detect_links(page_index, &seg, &mut page_links);
                    }
                }

                if page_has_ref_heading {
                    in_references_pages = true;
                } else if appendix_heading_y.is_some() {
                    in_references_pages = false;
                }
            }

            // 6. Merge native PDF `/Link` annotations (URI links & internal GoTo page links).
            if let Some(native_links) = native_links_by_page.get(page_index) {
                for nl in native_links {
                    let overlaps_existing = page_links
                        .iter()
                        .any(|existing| rects_overlap(existing.rect, nl.rect));
                    match &nl.target {
                        PdfLinkTarget::Uri(url) => {
                            if !overlaps_existing {
                                page_links.push(PdfLinkHit {
                                    page_index,
                                    rect: nl.rect,
                                    target_url: url.clone(),
                                    target_page: None,
                                    target_y: None,
                                });
                            }
                        }
                        PdfLinkTarget::Page { page, y_frac } => {
                            // Avoid duplicating over an already-detected inline citation or mention.
                            let overlaps_cite = page_citations
                                .iter()
                                .any(|c| rects_overlap(c.rect, nl.rect));
                            let overlaps_fig = page_mentions
                                .iter()
                                .any(|m| rects_overlap(m.rect, nl.rect));
                            if !overlaps_existing && !overlaps_cite && !overlaps_fig {
                                page_links.push(PdfLinkHit {
                                    page_index,
                                    rect: nl.rect,
                                    target_url: format!("page:{}", page + 1),
                                    target_page: Some(*page),
                                    target_y: *y_frac,
                                });
                            }
                        }
                    }
                }
            }

            citations_by_page.push(page_citations);
            mentions_by_page.push(page_mentions);
            supplementary_by_page.push(page_supp);
            bib_entries_by_page.push(page_bibs);
            links_by_page.push(page_links);
        }

        Self {
            citations_by_page,
            mentions_by_page,
            supplementary_by_page,
            bib_entries_by_page,
            links_by_page,
        }
    }
}

fn rects_overlap(a: NormalizedRect, b: NormalizedRect) -> bool {
    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
}

// ------------------------------------------------------------------------------------------------
// Line & segment geometry helpers
// ------------------------------------------------------------------------------------------------

struct AuthorYearEntry {
    ref_index: usize,
    surname_lower: String,
    year: Option<u16>,
}

struct WordSpan {
    word_idx: usize,
    byte_start: usize,
    byte_end: usize,
}

struct LineSegment<'a> {
    words: Vec<&'a TextWord>,
    text: String,
    spans: Vec<WordSpan>,
}

fn group_words_into_lines(words: &[TextWord]) -> Vec<Vec<&TextWord>> {
    let mut by_line: BTreeMap<u32, Vec<&TextWord>> = BTreeMap::new();
    for w in words {
        if !w.text.trim().is_empty() {
            by_line.entry(w.line).or_default().push(w);
        }
    }
    let mut lines: Vec<Vec<&TextWord>> = by_line.into_values().collect();
    for line in &mut lines {
        line.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    lines
}

fn join_words_plain(words: &[&TextWord]) -> String {
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(w.text.trim());
    }
    out
}

fn split_line_into_segments<'a>(line_words: &[&'a TextWord]) -> Vec<LineSegment<'a>> {
    let mut segments = Vec::new();
    if line_words.is_empty() {
        return segments;
    }

    let mut start = 0usize;
    for i in 1..line_words.len() {
        let prev = line_words[i - 1];
        let curr = line_words[i];
        let gap = curr.x - (prev.x + prev.w);
        if gap > COLUMN_GAP_THRESHOLD {
            segments.push(build_segment(&line_words[start..i]));
            start = i;
        }
    }
    segments.push(build_segment(&line_words[start..]));
    segments
}

fn build_segment<'a>(words: &[&'a TextWord]) -> LineSegment<'a> {
    let mut words = words.to_vec();
    crate::rtl::words_in_logical_order(&mut words, false, |w| *w);
    let mut text = String::new();
    let mut spans = Vec::with_capacity(words.len());
    for (idx, w) in words.iter().enumerate() {
        if idx > 0 {
            text.push(' ');
        }
        let trimmed = w.text.trim();
        let byte_start = text.len();
        text.push_str(trimmed);
        let byte_end = text.len();
        spans.push(WordSpan {
            word_idx: idx,
            byte_start,
            byte_end,
        });
    }
    LineSegment {
        words,
        text,
        spans,
    }
}

/// Compute a tight normalized bounding box for `[start_byte, end_byte)` within a `LineSegment`.
fn rect_for_byte_span(seg: &LineSegment<'_>, start_byte: usize, end_byte: usize) -> NormalizedRect {
    let mut x0 = f32::MAX;
    let mut y0 = f32::MAX;
    let mut x1 = f32::MIN;
    let mut y1 = f32::MIN;
    let mut any = false;

    for sp in &seg.spans {
        if sp.byte_end <= start_byte || sp.byte_start >= end_byte {
            continue;
        }
        let w = seg.words[sp.word_idx];
        let word_str = &seg.text[sp.byte_start..sp.byte_end];
        let total_chars = word_str.chars().count().max(1) as f32;

        let local_start = start_byte.saturating_sub(sp.byte_start).min(word_str.len());
        let local_end = end_byte.saturating_sub(sp.byte_start).min(word_str.len());

        let c_start = if word_str.is_char_boundary(local_start) {
            word_str[..local_start].chars().count() as f32
        } else {
            0.0
        };
        let c_end = if word_str.is_char_boundary(local_end) {
            word_str[..local_end].chars().count() as f32
        } else {
            total_chars
        };

        let frac0 = (c_start / total_chars).clamp(0.0, 1.0);
        let frac1 = (c_end / total_chars).clamp(frac0, 1.0);

        let wx0 = w.x + w.w * frac0;
        let wx1 = w.x + w.w * frac1;
        x0 = x0.min(wx0);
        y0 = y0.min(w.y);
        x1 = x1.max(wx1);
        y1 = y1.max(w.y + w.h);
        any = true;
    }

    if !any {
        let fallback = seg.words[0];
        return NormalizedRect {
            x: fallback.x.clamp(0.0, 1.0),
            y: fallback.y.clamp(0.0, 1.0),
            w: fallback.w.max(0.004).clamp(0.0, 1.0),
            h: fallback.h.max(0.008).clamp(0.0, 1.0),
        };
    }

    let x = x0.clamp(0.0, 1.0);
    let y = y0.clamp(0.0, 1.0);
    NormalizedRect {
        x,
        y,
        w: (x1 - x0).max(0.004).min(1.0 - x),
        h: (y1 - y0).max(0.008).min(1.0 - y),
    }
}

// ------------------------------------------------------------------------------------------------
// Section heading & bibliography entry heuristics
// ------------------------------------------------------------------------------------------------

fn is_references_heading(line_text: &str) -> bool {
    let trimmed = line_text.trim();
    if trimmed.is_empty() || trimmed.split_whitespace().count() > 6 {
        return false;
    }
    let mut s = trimmed.trim_end_matches(':').trim();
    // Strip optional leading section index like "5." or "IV." or "7 "
    if let Some((first, rest)) = s.split_once(char::is_whitespace) {
        let first_clean = first.trim_end_matches('.');
        let is_sec_num = !first_clean.is_empty()
            && first_clean.len() <= 4
            && (first_clean.chars().all(|c| c.is_ascii_digit())
                || first_clean
                    .chars()
                    .all(|c| matches!(c, 'I' | 'V' | 'X' | 'i' | 'v' | 'x')));
        if is_sec_num {
            s = rest.trim();
        }
    }
    matches!(
        s.to_ascii_lowercase().as_str(),
        "references"
            | "reference"
            | "reference list"
            | "bibliography"
            | "literature cited"
            | "works cited"
            | "notes and references"
            | "references and notes"
    )
}

fn is_appendix_heading(line_text: &str) -> bool {
    let trimmed = line_text.trim();
    if trimmed.is_empty() || trimmed.split_whitespace().count() > 6 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "appendix"
        || lower.starts_with("appendix ")
        || lower.starts_with("appendices")
        || lower.starts_with("supplementary")
}

fn line_starts_with_bracket_number(line_text: &str) -> bool {
    let trimmed = line_text.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some(close) = rest.find(']') else {
        return false;
    };
    let inner = rest[..close].trim();
    !inner.is_empty()
        && inner.len() <= 3
        && inner.chars().all(|c| c.is_ascii_digit())
        && inner
            .parse::<usize>()
            .is_ok_and(|n| (1..=MAX_REF_INDEX).contains(&n))
}

/// Parse a leading bibliography entry marker (`[N]` or `N.` or `N)`) followed by entry text.
/// Returns `(ref_index, byte_end_of_marker_in_line)`.
fn parse_leading_bib_number(line_text: &str) -> Option<(usize, usize)> {
    let trimmed_offset = line_text.len() - line_text.trim_start().len();
    let s = &line_text[trimmed_offset..];
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }

    let (num_str, marker_len) = if bytes[0] == b'[' {
        let close = s.find(']')?;
        if close < 2 || close > 4 {
            return None;
        }
        (&s[1..close], close + 1)
    } else if bytes[0].is_ascii_digit() {
        let mut d = 0usize;
        while d < bytes.len() && d < 3 && bytes[d].is_ascii_digit() {
            d += 1;
        }
        if d == 0 || d >= bytes.len() || !matches!(bytes[d], b'.' | b')') {
            return None;
        }
        (&s[..d], d + 1)
    } else {
        return None;
    };

    if !num_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = num_str.parse::<usize>().ok()?;
    if !(1..=MAX_REF_INDEX).contains(&n) {
        return None;
    }
    let rest = s[marker_len..].trim();
    if rest.len() < 4 {
        return None;
    }
    Some((n, trimmed_offset + marker_len))
}

// ------------------------------------------------------------------------------------------------
// 1. Numeric inline citation detection
// ------------------------------------------------------------------------------------------------

fn is_citation_dash(c: char) -> bool {
    matches!(
        c,
        '-' | '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}'
    )
}

/// Parse the inner text of a bracketed numeric citation (e.g. `"1"`, `"1, 2"`, `"1–3"`, `"1, 3-5"`).
/// Expands ranges up to `MAX_RANGE_EXPAND` (12) items and validates `1..=500`.
pub(crate) fn parse_numeric_citation_inner(inner: &str) -> Vec<usize> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if !trimmed.chars().all(|c| {
        c.is_ascii_digit() || c.is_whitespace() || c == ',' || c == ';' || is_citation_dash(c)
    }) {
        return Vec::new();
    }

    let mut out = Vec::new();
    for part in trimmed.split([',', ';']) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let pieces: Vec<&str> = p
            .split(is_citation_dash)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        match pieces.as_slice() {
            [single] => {
                let Ok(n) = single.parse::<usize>() else {
                    return Vec::new();
                };
                if !(1..=MAX_REF_INDEX).contains(&n) {
                    return Vec::new();
                }
                if !out.contains(&n) {
                    out.push(n);
                }
            }
            [start_s, end_s] => {
                let (Ok(a), Ok(b)) = (start_s.parse::<usize>(), end_s.parse::<usize>()) else {
                    return Vec::new();
                };
                if !(1..=MAX_REF_INDEX).contains(&a)
                    || !(1..=MAX_REF_INDEX).contains(&b)
                    || b < a
                    || (b - a + 1) > MAX_RANGE_EXPAND
                {
                    return Vec::new();
                }
                for n in a..=b {
                    if !out.contains(&n) {
                        out.push(n);
                    }
                }
            }
            _ => return Vec::new(),
        }
    }
    out
}

fn detect_numeric_citations(
    page_index: usize,
    seg: &LineSegment<'_>,
    out: &mut Vec<InlineCitationHit>,
) {
    let bytes = seg.text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        let open = i;
        let mut j = i + 1;
        let mut found_close = None;
        while j < bytes.len() && j - open <= 48 {
            if bytes[j] == b'[' {
                // Restart from inner bracket (e.g. "[see [1]]")
                break;
            }
            if bytes[j] == b']' {
                found_close = Some(j);
                break;
            }
            j += 1;
        }

        if let Some(close) = found_close {
            let inner = &seg.text[open + 1..close];
            let ref_indices = parse_numeric_citation_inner(inner);
            if !ref_indices.is_empty() {
                let raw_text = seg.text[open..=close].to_owned();
                let rect = rect_for_byte_span(seg, open, close + 1);
                out.push(InlineCitationHit {
                    page_index,
                    rect,
                    raw_text,
                    ref_indices,
                });
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
}

// ------------------------------------------------------------------------------------------------
// 2. Author-year inline citation detection
// ------------------------------------------------------------------------------------------------

fn extract_four_digit_year(s: &str) -> Option<u16> {
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    for i in 0..=bytes.len() - 4 {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if prev_ok && next_ok {
                if let Ok(y) = s[i..i + 4].parse::<u16>() {
                    if (1800..=2099).contains(&y) {
                        return Some(y);
                    }
                }
            }
        }
    }
    None
}

fn extract_all_years(s: &str) -> Vec<u16> {
    let mut years = Vec::new();
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return years;
    }
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if prev_ok && next_ok {
                if let Ok(y) = s[i..i + 4].parse::<u16>() {
                    if (1800..=2099).contains(&y) && !years.contains(&y) {
                        years.push(y);
                    }
                }
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    years
}

fn contains_whole_phrase(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() || haystack_lower.len() < needle_lower.len() {
        return false;
    }
    let mut search_from = 0usize;
    while let Some(rel) = haystack_lower[search_from..].find(needle_lower) {
        let start = search_from + rel;
        let end = start + needle_lower.len();
        let before_ok = haystack_lower[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        // Advance by one UTF-8 character.
        if let Some(ch) = haystack_lower[start..].chars().next() {
            search_from = start + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

fn is_pure_year_parenthetical(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return false;
    }
    let years = extract_all_years(trimmed);
    if years.is_empty() {
        return false;
    }
    // Allow digits, optional single lowercase suffix letters (2020a), commas, spaces, semicolons.
    trimmed.chars().all(|c| {
        c.is_ascii_digit() || c.is_ascii_lowercase() || c.is_whitespace() || c == ',' || c == ';'
    })
}

fn detect_author_year_citations(
    page_index: usize,
    seg: &LineSegment<'_>,
    index: &[AuthorYearEntry],
    out: &mut Vec<InlineCitationHit>,
) {
    let text = &seg.text;
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'(' {
            i += 1;
            continue;
        }
        let open = i;
        let mut close_opt = None;
        let mut j = i + 1;
        while j < bytes.len() && j - open <= 180 {
            if bytes[j] == b'(' {
                break;
            }
            if bytes[j] == b')' {
                close_opt = Some(j);
                break;
            }
            j += 1;
        }
        let Some(close) = close_opt else {
            i += 1;
            continue;
        };

        let inner = &text[open + 1..close];
        let inner_years = extract_all_years(inner);
        if inner_years.is_empty() {
            i = close + 1;
            continue;
        }

        // Case A: Parenthetical citation like "(Smith et al., 2020)" or "(Smith, 2020; Vance, 2026)"
        let mut matched_refs: Vec<usize> = Vec::new();
        for clause in inner.split(';') {
            let clause_years = extract_all_years(clause);
            if clause_years.is_empty() {
                continue;
            }
            let clause_lower = clause.to_lowercase();
            for entry in index {
                let year_ok = match entry.year {
                    Some(y) => clause_years.contains(&y),
                    None => true,
                };
                if year_ok
                    && contains_whole_phrase(&clause_lower, &entry.surname_lower)
                    && !matched_refs.contains(&entry.ref_index)
                {
                    matched_refs.push(entry.ref_index);
                }
            }
        }

        if !matched_refs.is_empty() {
            let raw_text = text[open..=close].to_owned();
            let rect = rect_for_byte_span(seg, open, close + 1);
            out.push(InlineCitationHit {
                page_index,
                rect,
                raw_text,
                ref_indices: matched_refs,
            });
            i = close + 1;
            continue;
        }

        // Case B: Narrative citation like "Smith et al. (2020)" or "Patel & Vance (2026)"
        if is_pure_year_parenthetical(inner) && open > 0 {
            let prefix = &text[..open];
            let tokens = tokenize_with_offsets(prefix);
            let window_start = tokens.len().saturating_sub(6);
            let recent = &tokens[window_start..];

            let mut narrative_refs: Vec<usize> = Vec::new();
            let mut match_start_byte: Option<usize> = None;

            for &(tok_start, _tok_end, tok_str) in recent.iter().rev() {
                // Stop scanning backward across sentence/clause boundaries (except "al." / "et").
                let clean_tok = tok_str.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-');
                if tok_str.ends_with(';') || tok_str.ends_with(')') || tok_str.ends_with(']') {
                    break;
                }
                if tok_str.ends_with('.')
                    && !clean_tok.eq_ignore_ascii_case("al")
                    && !clean_tok.eq_ignore_ascii_case("et")
                {
                    break;
                }
                let tok_lower = clean_tok.to_lowercase();
                if tok_lower.len() < 2 {
                    continue;
                }
                for entry in index {
                    let year_ok = match entry.year {
                        Some(y) => inner_years.contains(&y),
                        None => true,
                    };
                    if year_ok && tok_lower == entry.surname_lower {
                        if !narrative_refs.contains(&entry.ref_index) {
                            narrative_refs.push(entry.ref_index);
                        }
                        match_start_byte = Some(
                            match_start_byte.map_or(tok_start, |prev: usize| prev.min(tok_start)),
                        );
                    }
                }
            }

            if let (false, Some(start_b)) = (narrative_refs.is_empty(), match_start_byte) {
                let raw_text = text[start_b..=close].to_owned();
                let rect = rect_for_byte_span(seg, start_b, close + 1);
                out.push(InlineCitationHit {
                    page_index,
                    rect,
                    raw_text,
                    ref_indices: narrative_refs,
                });
            }
        }

        i = close + 1;
    }
}

// ------------------------------------------------------------------------------------------------
// 3. Figure & Table mention detection
// ------------------------------------------------------------------------------------------------

fn tokenize_with_offsets(s: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut in_tok = false;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if in_tok {
                out.push((start, idx, &s[start..idx]));
                in_tok = false;
            }
        } else if !in_tok {
            start = idx;
            in_tok = true;
        }
    }
    if in_tok {
        out.push((start, s.len(), &s[start..]));
    }
    out
}

fn strip_leading_punct(s: &str) -> (usize, &str) {
    let mut offset = 0usize;
    for (idx, ch) in s.char_indices() {
        if matches!(ch, '(' | '[' | '{' | '"' | '\'' | '“' | '‘') {
            offset = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    (offset, &s[offset..])
}

/// Parse a leading figure/table number (`1..=200`), optional single panel letter (`a`/`A`),
/// and return `(number, end_offset_within_tok, followed_by_dot_or_colon)`.
fn parse_mention_number(tok: &str) -> Option<(usize, usize, bool)> {
    let bytes = tok.as_bytes();
    let mut digit_end = 0usize;
    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if digit_end == 0 || digit_end > 3 {
        return None;
    }
    let num: usize = tok[..digit_end].parse().ok()?;
    if !(1..=200).contains(&num) {
        return None;
    }

    let mut end = digit_end;
    let rest = &tok[digit_end..];
    // Optional single panel letter (e.g. "2a", "2B"), provided it is not followed by another letter.
    let mut chars = rest.chars();
    if let Some(c1) = chars.next() {
        if c1.is_ascii_alphabetic() {
            let next_is_alnum = chars.next().is_some_and(|c2| c2.is_ascii_alphanumeric());
            if next_is_alnum {
                return None;
            }
            end += c1.len_utf8();
        }
    }

    let after = &tok[end..];
    if let Some(first_after) = after.chars().next() {
        if first_after.is_alphanumeric() {
            return None;
        }
        let followed_by_dot_or_colon = first_after == '.' || first_after == ':';
        Some((num, end, followed_by_dot_or_colon))
    } else {
        Some((num, end, false))
    }
}

fn classify_mention_keyword(word: &str) -> Option<(&'static str, bool)> {
    match word.to_ascii_lowercase().as_str() {
        "figure" | "fig" | "fig." => Some(("figure", false)),
        "figures" | "figs" | "figs." => Some(("figure", true)),
        "table" | "tab" | "tab." => Some(("table", false)),
        "tables" | "tabs" | "tabs." => Some(("table", true)),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------
// 3a. Supplementary material & appendix mention detection
// ------------------------------------------------------------------------------------------------

fn parse_supp_id_token(tok: &str) -> Option<usize> {
    let clean = tok.trim_end_matches(|c: char| !c.is_alphanumeric());
    if clean.is_empty() || clean.len() > 6 {
        return None;
    }
    let bytes = clean.as_bytes();
    // Matches "S1", "S12", "S2a", "1", "2B", "A", "B1"
    if (bytes[0] == b'S' || bytes[0] == b's') && bytes.len() >= 2 && bytes[1].is_ascii_digit() {
        let mut end = 2;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end < bytes.len() && bytes[end].is_ascii_alphabetic() && end + 1 == bytes.len() {
            end += 1;
        }
        if end == bytes.len() {
            return Some(clean.len());
        }
    }
    if bytes[0].is_ascii_digit() {
        let mut end = 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end < bytes.len() && bytes[end].is_ascii_alphabetic() && end + 1 == bytes.len() {
            end += 1;
        }
        if end == bytes.len() {
            return Some(clean.len());
        }
    }
    if bytes.len() == 1 && bytes[0].is_ascii_uppercase() {
        return Some(1);
    }
    None
}

fn is_s_prefixed_number(tok: &str) -> Option<usize> {
    let clean = tok.trim_end_matches(|c: char| !c.is_alphanumeric());
    let bytes = clean.as_bytes();
    if bytes.len() < 2 || !matches!(bytes[0], b'S' | b's') || !bytes[1].is_ascii_digit() {
        return None;
    }
    let mut end = 2;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end < bytes.len() && bytes[end].is_ascii_alphabetic() && end + 1 == bytes.len() {
        end += 1;
    }
    if end == bytes.len() {
        Some(clean.len())
    } else {
        None
    }
}

fn detect_supplementary_mentions(
    page_index: usize,
    seg: &LineSegment<'_>,
    out: &mut Vec<SupplementaryMentionHit>,
) -> Vec<(usize, usize)> {
    let tokens = tokenize_with_offsets(&seg.text);
    let mut spans: Vec<(usize, usize)> = Vec::new();
    if tokens.is_empty() {
        return spans;
    }

    let mut i = 0usize;
    while i < tokens.len() {
        let (tok_start, _tok_end, raw_tok) = tokens[i];
        let (lead_off, trimmed) = strip_leading_punct(raw_tok);
        let start_b = tok_start + lead_off;
        let low = trimmed
            .trim_end_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | ':'))
            .to_ascii_lowercase();

        // Pattern 1: "Supplementary|Supplemental|Supp.|Supporting|Extended Data" + noun + optional id
        let is_supp_prefix = matches!(
            low.as_str(),
            "supplementary" | "supplemental" | "supp." | "supp" | "supporting"
        );
        let is_extended_data = low == "extended"
            && tokens
                .get(i + 1)
                .is_some_and(|t| t.2.trim_end_matches(['.', ',']).eq_ignore_ascii_case("data"));

        if is_supp_prefix || is_extended_data {
            let noun_idx = if is_extended_data { i + 2 } else { i + 1 };
            if let Some(&(n_start, _n_end, n_raw)) = tokens.get(noun_idx) {
                let n_clean = n_raw
                    .trim_end_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | ':' | '.'))
                    .to_ascii_lowercase();
                let kind_opt = match n_clean.as_str() {
                    "figure" | "figures" | "fig" | "figs" => Some("figure"),
                    "table" | "tables" | "tab" | "tabs" => Some("table"),
                    "appendix" | "appendices" => Some("appendix"),
                    "information" | "material" | "materials" | "data" | "file" | "files"
                    | "method" | "methods" | "movie" | "video" | "dataset" => Some("material"),
                    _ => None,
                };
                if let Some(kind) = kind_opt {
                    let mut end_b = n_start
                        + n_raw
                            .trim_end_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | ':'))
                            .len();
                    let mut next_i = noun_idx + 1;
                    if let Some(&(id_start, _id_end, id_raw)) = tokens.get(noun_idx + 1) {
                        if let Some(id_len) = parse_supp_id_token(id_raw) {
                            end_b = id_start + id_len;
                            next_i = noun_idx + 2;
                        }
                    }
                    let label = seg.text[start_b..end_b].trim().to_owned();
                    spans.push((start_b, end_b));
                    out.push(SupplementaryMentionHit {
                        page_index,
                        rect: rect_for_byte_span(seg, start_b, end_b),
                        label,
                        kind: kind.to_owned(),
                    });
                    i = next_i;
                    continue;
                }
            }
        }

        // Pattern 2: "Fig. S1", "Figure S2", "Table S1", "Tab. S3"
        let s_kind_opt = match low.as_str() {
            "figure" | "figures" | "fig" | "fig." | "figs" | "figs." => Some("figure"),
            "table" | "tables" | "tab" | "tab." | "tabs" | "tabs." => Some("table"),
            _ => None,
        };
        if let Some(kind) = s_kind_opt {
            if let Some(&(id_start, _id_end, id_raw)) = tokens.get(i + 1) {
                if let Some(id_len) = is_s_prefixed_number(id_raw) {
                    let end_b = id_start + id_len;
                    let label = seg.text[start_b..end_b].trim().to_owned();
                    spans.push((start_b, end_b));
                    out.push(SupplementaryMentionHit {
                        page_index,
                        rect: rect_for_byte_span(seg, start_b, end_b),
                        label,
                        kind: kind.to_owned(),
                    });
                    i += 2;
                    continue;
                }
            }
        }

        // Pattern 3: "Appendix A", "Appendix 1", "Appendix B1" (skip standalone heading lines)
        if matches!(low.as_str(), "appendix" | "appendices") && tokens.len() > 2 {
            if let Some(&(id_start, _id_end, id_raw)) = tokens.get(i + 1) {
                if let Some(id_len) = parse_supp_id_token(id_raw) {
                    let end_b = id_start + id_len;
                    let label = seg.text[start_b..end_b].trim().to_owned();
                    spans.push((start_b, end_b));
                    out.push(SupplementaryMentionHit {
                        page_index,
                        rect: rect_for_byte_span(seg, start_b, end_b),
                        label,
                        kind: "appendix".to_owned(),
                    });
                    i += 2;
                    continue;
                }
            }
        }

        i += 1;
    }

    spans
}

fn span_overlaps_any(a: usize, b: usize, spans: &[(usize, usize)]) -> bool {
    spans.iter().any(|&(sa, sb)| a < sb && b > sa)
}

fn detect_figure_mentions(
    page_index: usize,
    seg: &LineSegment<'_>,
    excluded_spans: &[(usize, usize)],
    out: &mut Vec<FigureMentionHit>,
) {
    let tokens = tokenize_with_offsets(&seg.text);
    if tokens.is_empty() {
        return;
    }
    let first_word_x = seg.words.first().map_or(1.0, |w| w.x);

    let mut i = 0usize;
    while i < tokens.len() {
        let (tok_start, _tok_end, raw_tok) = tokens[i];
        let (lead_off, trimmed) = strip_leading_punct(raw_tok);
        let kw_start = tok_start + lead_off;

        // Support compact forms like "Fig.1" or "Tab.2" with no space.
        let lower_trimmed = trimmed.to_ascii_lowercase();
        let compact = if let Some(rest) = lower_trimmed
            .strip_prefix("fig.")
            .filter(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            Some(("figure", false, trimmed.len() - rest.len()))
        } else if let Some(rest) = lower_trimmed
            .strip_prefix("tab.")
            .filter(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            Some(("table", false, trimmed.len() - rest.len()))
        } else {
            None
        };

        if let Some((kind, _plural, num_rel_off)) = compact {
            let num_slice = &trimmed[num_rel_off..];
            if let Some((number, num_end, dot_or_colon)) = parse_mention_number(num_slice) {
                let is_caption_header =
                    i == 0 && lead_off == 0 && first_word_x < LEFT_MARGIN_MAX_X && dot_or_colon;
                let end_byte = kw_start + num_rel_off + num_end;
                if !is_caption_header && !span_overlaps_any(kw_start, end_byte, excluded_spans) {
                    let label = format!(
                        "{} {}",
                        if kind == "table" { "Table" } else { "Figure" },
                        number
                    );
                    out.push(FigureMentionHit {
                        page_index,
                        rect: rect_for_byte_span(seg, kw_start, end_byte),
                        label,
                        kind: kind.to_owned(),
                        number,
                    });
                }
            }
            i += 1;
            continue;
        }

        let Some((kind, is_plural)) = classify_mention_keyword(trimmed) else {
            i += 1;
            continue;
        };

        if i + 1 >= tokens.len() {
            break;
        }
        let (next_start, _next_end, next_tok) = tokens[i + 1];
        let Some((number, num_end, dot_or_colon)) = parse_mention_number(next_tok) else {
            i += 1;
            continue;
        };

        // Also check if a standalone ":" or "." follows as the next token (e.g. "Figure 1 : ...")
        let next_tok_is_colon = tokens
            .get(i + 2)
            .is_some_and(|t| t.2.starts_with(':') || t.2 == ".");
        let is_caption_header = i == 0
            && lead_off == 0
            && first_word_x < LEFT_MARGIN_MAX_X
            && (dot_or_colon || next_tok_is_colon);

        let end_byte = next_start + num_end;
        if !is_caption_header && !span_overlaps_any(kw_start, end_byte, excluded_spans) {
            let prefix_label = if kind == "table" { "Table" } else { "Figure" };
            out.push(FigureMentionHit {
                page_index,
                rect: rect_for_byte_span(seg, kw_start, end_byte),
                label: format!("{prefix_label} {number}"),
                kind: kind.to_owned(),
                number,
            });

            // Handle plural continuations like "Figures 1 and 2" or "Tables 1, 2"
            if is_plural {
                let mut k = i + 2;
                while k < tokens.len() {
                    let (t_start, _t_end, t_str) = tokens[k];
                    let lower_t = t_str.to_ascii_lowercase();
                    if lower_t == "and" || lower_t == "&" || lower_t == "to" || lower_t == "–" || lower_t == "-" {
                        k += 1;
                        continue;
                    }
                    if let Some((n2, n2_end, _)) = parse_mention_number(t_str) {
                        out.push(FigureMentionHit {
                            page_index,
                            rect: rect_for_byte_span(seg, t_start, t_start + n2_end),
                            label: format!("{prefix_label} {n2}"),
                            kind: kind.to_owned(),
                            number: n2,
                        });
                        k += 1;
                    } else {
                        break;
                    }
                }
                i = k;
                continue;
            }
        }

        i += 2;
    }
}

// ------------------------------------------------------------------------------------------------
// 4. URL & DOI link detection
// ------------------------------------------------------------------------------------------------

/// Trim trailing sentence punctuation while preserving balanced parentheses in URLs/DOIs.
fn trim_trailing_link_punct(s: &str) -> &str {
    let mut end = s.len();
    loop {
        let slice = &s[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };
        let should_strip = match last {
            '.' | ',' | ';' | ':' | ']' | '>' | '"' | '\'' | '”' | '’' => true,
            ')' => {
                let opens = slice.chars().filter(|&c| c == '(').count();
                let closes = slice.chars().filter(|&c| c == ')').count();
                closes > opens
            }
            _ => false,
        };
        if should_strip {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    &s[..end]
}

/// Extract a valid DOI (`10.<4..9 digits>/<suffix>`) from the beginning of `s`.
fn extract_clean_doi(s: &str) -> Option<&str> {
    let cleaned = trim_trailing_link_punct(s);
    let rest = cleaned.strip_prefix("10.")?;
    let slash_pos = rest.find('/')?;
    if !(4..=9).contains(&slash_pos) {
        return None;
    }
    if !rest[..slash_pos].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let suffix = &rest[slash_pos + 1..];
    if suffix.is_empty() || suffix.chars().any(char::is_whitespace) {
        return None;
    }
    Some(cleaned)
}

fn normalize_doi_url(doi: &str) -> String {
    let trimmed = doi.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        let bare = trimmed
            .strip_prefix("doi:")
            .or_else(|| trimmed.strip_prefix("DOI:"))
            .unwrap_or(trimmed)
            .trim();
        format!("https://doi.org/{bare}")
    }
}

fn detect_links(page_index: usize, seg: &LineSegment<'_>, out: &mut Vec<PdfLinkHit>) {
    let tokens = tokenize_with_offsets(&seg.text);
    let mut i = 0usize;

    while i < tokens.len() {
        let (tok_start, _tok_end, raw_tok) = tokens[i];
        let (lead_off, trimmed) = strip_leading_punct(raw_tok);
        let start_b = tok_start + lead_off;
        let lower = trimmed.to_ascii_lowercase();

        // 1. Direct http:// or https:// URL
        if lower.starts_with("https://") || lower.starts_with("http://") {
            let clean = trim_trailing_link_punct(trimmed);
            let after_scheme = clean
                .find("://")
                .map(|p| &clean[p + 3..])
                .unwrap_or_default();
            if after_scheme.len() >= 4
                && (after_scheme.contains('.')
                    || after_scheme.contains('/')
                    || after_scheme.to_ascii_lowercase().starts_with("localhost"))
            {
                let end_b = start_b + clean.len();
                out.push(PdfLinkHit {
                    page_index,
                    rect: rect_for_byte_span(seg, start_b, end_b),
                    target_url: clean.to_owned(),
                    target_page: None,
                    target_y: None,
                });
            }
            i += 1;
            continue;
        }

        // 2. Prefixed DOI: "doi:10.xxxx/..." or two-token "doi:" + "10.xxxx/..."
        if lower.starts_with("doi:") {
            let after_prefix = &trimmed[4..];
            if !after_prefix.is_empty() {
                if let Some(doi) = extract_clean_doi(after_prefix) {
                    let end_b = start_b + 4 + doi.len();
                    out.push(PdfLinkHit {
                        page_index,
                        rect: rect_for_byte_span(seg, start_b, end_b),
                        target_url: format!("https://doi.org/{doi}"),
                        target_page: None,
                        target_y: None,
                    });
                }
                i += 1;
                continue;
            } else if i + 1 < tokens.len() {
                let (next_start, _next_end, next_raw) = tokens[i + 1];
                let (next_lead, next_trimmed) = strip_leading_punct(next_raw);
                if let Some(doi) = extract_clean_doi(next_trimmed) {
                    let end_b = next_start + next_lead + doi.len();
                    out.push(PdfLinkHit {
                        page_index,
                        rect: rect_for_byte_span(seg, start_b, end_b),
                        target_url: format!("https://doi.org/{doi}"),
                        target_page: None,
                        target_y: None,
                    });
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        // 3. Bare DOI: "10.xxxx/..."
        if trimmed.starts_with("10.") {
            if let Some(doi) = extract_clean_doi(trimmed) {
                let end_b = start_b + doi.len();
                out.push(PdfLinkHit {
                    page_index,
                    rect: rect_for_byte_span(seg, start_b, end_b),
                    target_url: format!("https://doi.org/{doi}"),
                    target_page: None,
                    target_y: None,
                });
            }
        }

        i += 1;
    }
}

// ------------------------------------------------------------------------------------------------
// Floating Quiet Paper Popover Renderer
// ------------------------------------------------------------------------------------------------

/// Render a crisp Quiet Paper floating popover card for an active citation, figure/table mention,
/// supplementary mention, or bibliography reverse-jump hit.
///
/// The caller positions the returned card directly over the target hit using `place_floating_card`.
pub fn render_citation_popover(
    popover: &ActiveReaderPopover,
    resolved_refs: &[PopoverRefView],
    figure_thumb: Option<Arc<RenderImage>>,
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    match popover {
        ActiveReaderPopover::Citation {
            page_index,
            anchor_rect: _,
            raw_text,
            ref_indices,
        } => render_citation_card(
            *page_index,
            raw_text,
            ref_indices,
            resolved_refs,
            pinned,
            theme,
            on_action,
        ),
        ActiveReaderPopover::FigureMention {
            page_index: _,
            anchor_rect: _,
            label,
            caption,
            target_page,
        } => render_figure_mention_card(
            label,
            caption,
            *target_page,
            figure_thumb,
            pinned,
            theme,
            on_action,
        ),
        ActiveReaderPopover::Supplementary {
            page_index,
            anchor_rect: _,
            label,
            kind,
            target_page,
        } => render_supplementary_card(*page_index, label, kind, *target_page, pinned, theme, on_action),
        ActiveReaderPopover::BibReverseJump {
            page_index: _,
            anchor_rect: _,
            ref_index,
            sites,
        } => render_bib_reverse_jump_card(*ref_index, sites, pinned, theme, on_action),
        ActiveReaderPopover::InternalLink {
            target_page,
            target_y,
            ..
        } => render_internal_link_card(
            InternalLinkCard {
                target_page: *target_page,
                target_y: *target_y,
                section: None,
                pages: Vec::new(),
                has_previous: false,
                has_next: false,
                window_w: POPOVER_CARD_WIDTH - 2.0 * LINK_PREVIEW_CARD_PADDING,
                window_h: 140.0,
                crop_x: 0.0,
                marker_y: None,
                scroll: ScrollHandle::new(),
            },
            pinned,
            theme,
            on_action,
        ),
        ActiveReaderPopover::ExternalLink { url, .. } => {
            render_external_link_card(url, pinned, theme, on_action)
        }
    }
}

/// Card opened pinned on right-click over an internal PDF link: a window onto the page it points
/// to, scrolled to the destination (marked in blue), with the section heading and Go to.
///
/// The window scrolls through the whole page. Scrolling past its top or bottom edge, or clicking
/// the "Show page N" row there, adds the page before or after, for a theorem or definition that
/// a page break cuts. Clicking a page or Go to follows the link.
pub fn render_internal_link_card(
    card: InternalLinkCard<'_>,
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let target_page = card.target_page;
    let jump = PopoverAction::JumpToPageAt {
        page: target_page,
        y_frac: card.target_y.map_or(0.0, |y| (y - 0.02).clamp(0.0, 1.0)),
    };
    let title = match card.section.map(str::trim).filter(|t| !t.is_empty()) {
        Some(section) => format!("Page {} \u{b7} {section}", target_page + 1),
        None => format!("Page {}", target_page + 1),
    };

    let go_cb = on_action.clone();
    let go_action = jump.clone();
    let close_cb = on_action.clone();
    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .h(px(LINK_PREVIEW_HEADER_HEIGHT))
        .px(px(LINK_PREVIEW_CARD_PADDING + 2.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .overflow_hidden()
                .child(icon("link", 12., theme.primary))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .child(popover_outline_btn(
                    "reader-link-preview-go",
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteGoTo),
                    "corner-down-right",
                    theme,
                    move |window, cx| go_cb(go_action.clone(), window, cx),
                ))
                .child(
                    icon_button("reader-link-preview-close", "x", 22., 12., false, false, theme)
                        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            cx.stop_propagation();
                            close_cb(PopoverAction::Close, window, cx);
                        }),
                ),
        );

    let (ww, wh) = (card.window_w.max(1.0), card.window_h.max(1.0));
    let more_row = |id: &'static str, label: String, icon_name: &'static str, previous: bool| {
        let cb = on_action.clone();
        let hover_bg = with_alpha(theme.foreground, 0.06);
        div()
            .id(id)
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .w(px(ww))
            .h(px(LINK_CARD_MORE_ROW_HEIGHT))
            .cursor_pointer()
            .text_size(px(11. * theme.scale))
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                cb(PopoverAction::ShowAdjacentPage { previous }, window, cx);
            })
            .child(icon(icon_name, 11., theme.muted_foreground))
            .child(label)
    };

    let mut column = div().flex().flex_col().w(px(ww));
    if let (true, Some(first)) = (card.has_previous, card.pages.first()) {
        column = column.child(more_row(
            "reader-link-card-show-previous",
            zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderCiteShowPage,
                &[("page", zn_i18n::Arg::Int(first.page as i64))],
            )
            .to_string(),
            "chevron-up",
            true,
        ));
    }
    for (i, page) in card.pages.iter().enumerate() {
        let is_target = page.page == target_page;
        let page_jump = if is_target {
            jump.clone()
        } else {
            PopoverAction::JumpToPageAt {
                page: page.page,
                y_frac: 0.0,
            }
        };
        let page_cb = on_action.clone();
        let mut sheet = div()
            .id(SharedString::from(format!("reader-link-card-page-{}", page.page)))
            .relative()
            .flex_none()
            .w(px(ww))
            .h(px(page.height))
            .overflow_hidden()
            .cursor_pointer()
            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                page_cb(page_jump.clone(), window, cx);
            });
        if i > 0 {
            sheet = sheet.mt(px(LINK_CARD_PAGE_GAP));
        }
        sheet = match &page.image {
            Some(image) => sheet.bg(rgb(0xFFFFFF)).child(
                img(image.clone())
                    .absolute()
                    .top_0()
                    .left(px(-card.crop_x * page.width))
                    .w(px(page.width))
                    .h(px(page.height))
                    .object_fit(ObjectFit::Fill),
            ),
            None => sheet.bg(with_alpha(theme.foreground, 0.04)),
        };
        if is_target && let Some(frac) = card.marker_y {
            sheet = sheet.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px((frac * page.height - 2.0).clamp(0.0, (page.height - 16.0).max(0.0))))
                    .w(px(3.))
                    .h(px(16.))
                    .rounded(px(theme.radius_sm))
                    .bg(theme.primary),
            );
        }
        column = column.child(sheet);
    }
    if let (true, Some(last)) = (card.has_next, card.pages.last()) {
        column = column.child(more_row(
            "reader-link-card-show-next",
            zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderCiteShowPage,
                &[("page", zn_i18n::Arg::Int((last.page + 2) as i64))],
            )
            .to_string(),
            "chevron-down",
            false,
        ));
    }

    // Scrolling on past the first or last page shown brings in the neighbouring page.
    let scroll = card.scroll.clone();
    let wheel_cb = on_action;
    let (has_previous, has_next) = (card.has_previous, card.has_next);
    let window = div()
        .id("reader-link-card-window")
        .flex_none()
        .w(px(ww))
        .h(px(wh))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .overflow_y_scroll()
        .track_scroll(&card.scroll)
        .on_scroll(move |ev: &ScrollEvent, window: &mut Window, cx: &mut App| {
            let dy = ev.delta.pixel_delta(px(16.)).y;
            let offset = scroll.offset().y;
            let max_y = scroll.max_offset().y;
            if has_previous && dy > px(0.) && offset >= px(-1.) {
                wheel_cb(PopoverAction::ShowAdjacentPage { previous: true }, window, cx);
            } else if has_next && dy < px(0.) && max_y > px(0.) && offset <= -max_y + px(1.) {
                wheel_cb(PopoverAction::ShowAdjacentPage { previous: false }, window, cx);
            }
        })
        .child(column);

    popover_shell_w(ww + 2.0 * LINK_PREVIEW_CARD_PADDING, pinned, theme)
        .child(header)
        .child(
            div()
                .flex()
                .flex_none()
                .px(px(LINK_PREVIEW_CARD_PADDING))
                .pb(px(LINK_PREVIEW_CARD_PADDING))
                .child(window),
        )
}

/// Card opened pinned on right-click over an external link: shows its full address, with Open
/// and Copy.
fn render_external_link_card(
    url: &str,
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let open_url = url.to_owned();
    let copy_url = url.to_owned();
    let open_cb = on_action.clone();
    let copy_cb = on_action.clone();
    let close_cb = on_action;
    popover_shell(pinned, theme).child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .flex_row()
                            .items_start()
                            .gap(px(6.))
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .pt(px(2.))
                                    .child(icon("external-link", 12., theme.primary)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_size(px(11.5 * theme.scale))
                                    .line_height(px(16. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(url.to_owned()),
                            ),
                    )
                    .child(
                        icon_button("reader-external-link-close", "x", 22., 12., false, false, theme)
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                close_cb(PopoverAction::Close, window, cx);
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(6.))
                    .child(popover_outline_btn(
                        "reader-external-link-copy",
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonCopy),
                        "copy",
                        theme,
                        move |window, cx| {
                            copy_cb(PopoverAction::CopyExternalUrl(copy_url.clone()), window, cx)
                        },
                    ))
                    .child(popover_primary_btn(
                        "reader-external-link-open",
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonOpen),
                        "external-link",
                        theme,
                        move |window, cx| {
                            open_cb(PopoverAction::OpenExternalUrl(open_url.clone()), window, cx)
                        },
                    )),
            ),
    )
}

fn render_citation_card(
    page_index: usize,
    raw_text: &str,
    ref_indices: &[usize],
    resolved_refs: &[PopoverRefView],
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let close_cb = on_action.clone();
    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(theme.radius_sm))
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .child(icon("quote", 11., theme.primary))
                        .child(
                            div()
                                .max_w(px(210.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.primary_deep)
                                .child(raw_text.to_owned()),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderPageAbbr,
                            &[("page", zn_i18n::Arg::Int((page_index + 1) as i64))],
                        )),
                ),
        )
        .child(
            icon_button("reader-popover-close", "x", 22., 12., false, false, theme).on_click(
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    close_cb(PopoverAction::Close, window, cx);
                },
            ),
        );

    let mut body = div()
        .id("reader-citation-popover-body")
        .flex()
        .flex_col()
        .max_h(px(420.))
        .overflow_y_scroll();

    if resolved_refs.is_empty() {
        let fallback_label = if ref_indices.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteNoDetails).to_string()
        } else {
            let joined = ref_indices
                .iter()
                .map(|n| format!("[{n}]"))
                .collect::<Vec<_>>()
                .join(", ");
            zn_ui_theme::tr_args(zn_i18n::MsgId::ReaderCiteUnmatched, &[("refs", joined.as_str())])
                .to_string()
        };

        let mut empty_box = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(fallback_label),
            );

        if let Some(&first_idx) = ref_indices.first() {
            let show_cb = on_action.clone();
            empty_box = empty_box.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(popover_outline_btn(
                        "reader-popover-fallback-refs",
                        zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteShowInRefs),
                        "list",
                        theme,
                        move |window, cx| show_cb(PopoverAction::ShowInReferences(first_idx), window, cx),
                    )),
            );
        }

        body = body.child(empty_box);
    } else {
        for (row_idx, r) in resolved_refs.iter().enumerate() {
            if row_idx > 0 {
                body = body.child(divider(theme));
            }
            body = body.child(render_ref_entry(row_idx, r, theme, on_action.clone()));
        }
    }

    popover_shell(pinned, theme).child(header).child(body)
}

fn render_ref_entry(
    row_idx: usize,
    r: &PopoverRefView,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let mut top_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(theme.radius_sm))
                .bg(theme.primary_soft)
                .border_1()
                .border_color(theme.primary_line)
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.primary_deep)
                .child(format!("[{}]", r.index)),
        );

    if r.in_library_key.is_some() {
        top_row = top_row.child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .px(px(7.))
                .py(px(2.))
                .rounded_full()
                .bg(theme.success)
                .child(icon("check", 11., theme.success_foreground))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.success_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderInLibrary)),
                ),
        );
    }

    let title_text = if r.title.trim().is_empty() {
        zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderReferenceIndex,
            &[("index", zn_i18n::Arg::Int(r.index as i64))],
        )
        .to_string()
    } else {
        r.title.clone()
    };

    let mut entry = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(12.))
        .child(top_row)
        .child(
            div()
                .font_family(theme.font_title.clone())
                .text_size(px(13.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px(18.5 * theme.scale))
                .text_color(theme.foreground)
                .child(title_text),
        );

    if !r.meta.trim().is_empty() {
        entry = entry.child(
            div()
                .text_size(px(11.5 * theme.scale))
                .line_height(px(15.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(r.meta.clone()),
        );
    }

    if let Some(doi) = r.doi.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        let url = normalize_doi_url(doi);
        let url_cb = on_action.clone();
        let hover_bg = with_alpha(theme.primary, 0.08);
        entry = entry.child(
            div()
                .id(SharedString::from(format!("reader-popover-doi-{row_idx}")))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .px(px(5.))
                .py(px(2.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    url_cb(PopoverAction::OpenExternalUrl(url.clone()), window, cx);
                })
                .child(icon("external-link", 11., theme.primary))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.primary)
                        .child(doi.to_owned()),
                ),
        );
    }

    let mut actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .pt(px(2.));

    if let Some(item_key) = r.in_library_key.clone() {
        let open_cb = on_action.clone();
        actions = actions.child(popover_primary_btn(
            SharedString::from(format!("reader-popover-open-{row_idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::CommonOpen),
            "library",
            theme,
            move |window, cx| open_cb(PopoverAction::OpenLibraryItem(item_key.clone()), window, cx),
        ));
    } else {
        let add_cb = on_action.clone();
        let ref_index = r.index;
        actions = actions.child(popover_primary_btn(
            SharedString::from(format!("reader-popover-add-{row_idx}")),
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteAddToLibrary),
            "plus",
            theme,
            move |window, cx| {
                add_cb(PopoverAction::AddRefIndexToLibrary(ref_index), window, cx)
            },
        ));
    }

    // "Go to reference" comes first: it scrolls the PDF to this entry in the paper's own list.
    // It is offered for every matched reference; when the entry's position could not be found
    // the reader falls back to the References panel.
    let goto_cb = on_action.clone();
    let ref_index = r.index;
    let goto_label = match r.bib_page {
        Some(bib_page) => zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderCiteGoToRefPage,
            &[("page", zn_i18n::Arg::Int((bib_page + 1) as i64))],
        ),
        None => zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteGoToRef),
    };
    actions = actions.child(popover_outline_btn(
        SharedString::from(format!("reader-popover-goto-ref-{row_idx}")),
        goto_label,
        "corner-down-right",
        theme,
        move |window, cx| goto_cb(PopoverAction::GoToReference(ref_index), window, cx),
    ));

    let show_cb = on_action;
    actions = actions.child(popover_outline_btn(
        SharedString::from(format!("reader-popover-show-refs-{row_idx}")),
        zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteShowInRefs),
        "list",
        theme,
        move |window, cx| show_cb(PopoverAction::ShowInReferences(ref_index), window, cx),
    ));

    entry.child(actions)
}

fn render_figure_mention_card(
    label: &str,
    caption: &str,
    target_page: usize,
    figure_thumb: Option<Arc<RenderImage>>,
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let is_table = label.to_ascii_lowercase().starts_with("table");
    let badge_icon = if is_table { "table" } else { "image" };
    let jump_label = zn_ui_theme::tr(if is_table {
        zn_i18n::MsgId::ReaderCiteJumpToTable
    } else {
        zn_i18n::MsgId::ReaderCiteJumpToFigure
    });
    let teal = theme.journal;
    let pill = theme.tinted_pill(teal);

    let close_cb = on_action.clone();
    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .px(px(8.))
                .py(px(2.))
                .rounded_full()
                .bg(pill.bg)
                .border_1()
                .border_color(pill.border)
                .child(icon(badge_icon, 11., teal))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(teal)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderCiteKindPage,
                            &[
                                ("kind", zn_i18n::Arg::Text(label)),
                                ("page", zn_i18n::Arg::Int((target_page + 1) as i64)),
                            ],
                        )),
                ),
        )
        .child(
            icon_button("reader-fig-popover-close", "x", 22., 12., false, false, theme).on_click(
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    close_cb(PopoverAction::Close, window, cx);
                },
            ),
        );

    let caption_text = if caption.trim().is_empty() {
        zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderCiteAppearsOnPage,
            &[
                ("label", zn_i18n::Arg::Text(label)),
                ("page", zn_i18n::Arg::Int((target_page + 1) as i64)),
            ],
        )
        .to_string()
    } else {
        caption.trim().to_owned()
    };

    let jump_cb = on_action;
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(9.))
        .p(px(12.));

    if let Some(thumb) = figure_thumb {
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .max_h(px(220.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(rgb(0xFFFFFF))
                .overflow_hidden()
                .p(px(4.))
                .child(
                    img(thumb)
                        .w_full()
                        .max_h(px(212.))
                        .object_fit(ObjectFit::Contain),
                ),
        );
    }

    body = body
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .line_height(px(17. * theme.scale))
                .text_color(if caption.trim().is_empty() {
                    theme.muted_foreground
                } else {
                    theme.foreground
                })
                .child(caption_text),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .child(popover_primary_btn(
                    "reader-fig-popover-jump",
                    jump_label,
                    "corner-down-right",
                    theme,
                    move |window, cx| jump_cb(PopoverAction::JumpToPage(target_page), window, cx),
                )),
        );

    popover_shell(pinned, theme).child(header).child(body)
}

fn render_supplementary_card(
    page_index: usize,
    label: &str,
    kind: &str,
    target_page: Option<usize>,
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let amber = theme.warning_foreground;
    let pill = theme.tinted_pill(theme.amber);
    let close_cb = on_action.clone();
    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .px(px(8.))
                .py(px(2.))
                .rounded_full()
                .bg(pill.bg)
                .border_1()
                .border_color(pill.border)
                .child(icon("paperclip", 11., amber))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(amber)
                        .whitespace_nowrap()
                        .child(label.to_owned()),
                ),
        )
        .child(
            icon_button("reader-supp-popover-close", "x", 22., 12., false, false, theme).on_click(
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    close_cb(PopoverAction::Close, window, cx);
                },
            ),
        );

    let desc = match target_page {
        Some(pg) => zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderCiteSuppFound,
            &[
                ("page", zn_i18n::Arg::Int((page_index + 1) as i64)),
                ("kind", zn_i18n::Arg::Text(kind)),
                ("target", zn_i18n::Arg::Int((pg + 1) as i64)),
            ],
        ),
        None => zn_ui_theme::tf(
            zn_i18n::MsgId::ReaderCiteSuppMissing,
            &[
                ("kind", zn_i18n::Arg::Text(kind)),
                ("page", zn_i18n::Arg::Int((page_index + 1) as i64)),
            ],
        ),
    };

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(9.))
        .p(px(12.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .line_height(px(17. * theme.scale))
                .text_color(theme.secondary_foreground)
                .child(desc),
        );

    if let Some(pg) = target_page {
        let jump_cb = on_action;
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .child(popover_primary_btn(
                    "reader-supp-popover-jump",
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderCiteJumpToPage,
                        &[("page", zn_i18n::Arg::Int((pg + 1) as i64))],
                    ),
                    "corner-down-right",
                    theme,
                    move |window, cx| jump_cb(PopoverAction::JumpToPage(pg), window, cx),
                )),
        );
    }

    popover_shell(pinned, theme).child(header).child(body)
}

fn render_bib_reverse_jump_card(
    ref_index: usize,
    sites: &[(usize, NormalizedRect, String)],
    pinned: bool,
    theme: &ThemeTokens,
    on_action: impl Fn(PopoverAction, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let close_cb = on_action.clone();
    let header = div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.border_soft)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(theme.radius_sm))
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .child(icon("quote", 11., theme.primary))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.primary_deep)
                                .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderReferenceIndex,
                    &[("index", zn_i18n::Arg::Int(ref_index as i64))],
                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(if sites.is_empty() {
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteNotCited)
                        } else {
                            zn_ui_theme::tr_plural(
                                zn_i18n::MsgId::ReaderCiteCitedTimes,
                                sites.len() as u64,
                                &[("count", zn_i18n::Arg::Int(sites.len() as i64))],
                            )
                        }),
                ),
        )
        .child(
            icon_button("reader-bib-popover-close", "x", 22., 12., false, false, theme).on_click(
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    close_cb(PopoverAction::Close, window, cx);
                },
            ),
        );

    let mut body = div().flex().flex_col().gap(px(6.)).p(px(12.));
    if sites.is_empty() {
        body = body.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderNoInTextCitations)),
        );
    } else {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        for (idx, (site_page, site_rect, raw)) in sites.iter().take(5).enumerate() {
            let pg = *site_page;
            let y_frac = (site_rect.y - 0.16).clamp(0.0, 0.85);
            let jump_cb = on_action.clone();
            body = body.child(
                div()
                    .id(SharedString::from(format!("reader-bib-site-{idx}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        jump_cb(
                            PopoverAction::JumpToPageAt { page: pg, y_frac },
                            window,
                            cx,
                        );
                    })
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderCitationRaw,
                    &[("raw", zn_i18n::Arg::Text(&raw))],
                )),
                    )
                    .child(
                        div()
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tf(
                                zn_i18n::MsgId::ReaderPageAbbr,
                                &[("page", zn_i18n::Arg::Int((pg + 1) as i64))],
                            )),
                    ),
            );
        }

        let jump_first_cb = on_action;
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .pt(px(2.))
                .child(popover_primary_btn(
                    "reader-bib-jump-first",
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderCiteJumpFirst),
                    "corner-down-right",
                    theme,
                    move |window, cx| {
                        jump_first_cb(PopoverAction::JumpToFirstCitation(ref_index), window, cx)
                    },
                )),
        );
    }

    popover_shell(pinned, theme).child(header).child(body)
}

fn popover_shell(pinned: bool, theme: &ThemeTokens) -> Div {
    popover_shell_w(POPOVER_CARD_WIDTH, pinned, theme)
}

fn popover_shell_w(width: f32, pinned: bool, theme: &ThemeTokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(width))
        .bg(theme.card)
        .border_1()
        .border_color(if pinned {
            theme.primary_line
        } else {
            theme.border
        })
        .rounded(px(theme.radius_lg))
        .shadow(theme.raised_shadow())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

fn popover_primary_btn(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    icon_name: &str,
    theme: &ThemeTokens,
    on_press: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let hover_bg = with_alpha(theme.primary, 0.90);
    div()
        .id(id)
        .flex()
        .flex_none()
        .flex_row()
        .h(px(26.))
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .rounded(px(theme.radius_md))
        .bg(theme.primary)
        .shadow(theme.primary_shadow())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            on_press(window, cx);
        })
        .child(icon(icon_name, 12., theme.primary_foreground))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_foreground)
                .whitespace_nowrap()
                .child(label.into()),
        )
}

fn popover_outline_btn(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    icon_name: &str,
    theme: &ThemeTokens,
    on_press: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let hover_bg = theme.muted;
    div()
        .id(id)
        .flex()
        .flex_none()
        .flex_row()
        .h(px(26.))
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .rounded(px(theme.radius_md))
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            on_press(window, cx);
        })
        .child(icon(icon_name, 12., theme.muted_foreground))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(label.into()),
        )
}

// ------------------------------------------------------------------------------------------------
// Unit Tests
// ------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn make_line_words(line: u32, start_x: f32, y: f32, tokens: &[&str]) -> Vec<TextWord> {
        let mut x = start_x;
        let mut out = Vec::with_capacity(tokens.len());
        for tok in tokens {
            let w = (tok.chars().count() as f32 * 0.008).max(0.012);
            out.push(TextWord {
                text: (*tok).to_owned(),
                x,
                y,
                w,
                h: 0.015,
                line,
                vertical: false,
                style: Default::default(),
            });
            x += w + 0.008;
        }
        out
    }

    fn make_doc(pages: Vec<Vec<TextWord>>) -> PdfDocumentData {
        let count = pages.len();
        PdfDocumentData {
            bytes: Arc::new(Vec::new()),
            is_demo: true,
            page_dims: vec![(612.0, 792.0); count],
            page_labels: Vec::new(),
            page_words: pages,
            page_texts: vec![String::new(); count],
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        }
    }

    #[test]
    fn numeric_citation_parsing_and_merging() {
        assert_eq!(parse_numeric_citation_inner("1"), vec![1]);
        assert_eq!(parse_numeric_citation_inner("1, 3"), vec![1, 3]);
        assert_eq!(parse_numeric_citation_inner("1,2"), vec![1, 2]);
        assert_eq!(parse_numeric_citation_inner("2-4"), vec![2, 3, 4]);
        assert_eq!(parse_numeric_citation_inner("1–3"), vec![1, 2, 3]);
        assert_eq!(parse_numeric_citation_inner("1, 3–5"), vec![1, 3, 4, 5]);
        // Validation bounds: 1..=500 and max 12 expanded items
        assert!(parse_numeric_citation_inner("0").is_empty());
        assert!(parse_numeric_citation_inner("501").is_empty());
        assert!(parse_numeric_citation_inner("1-13").is_empty());
        assert_eq!(parse_numeric_citation_inner("1-12").len(), 12);
        assert!(parse_numeric_citation_inner("abc").is_empty());

        let mut p0 = make_line_words(1, 0.12, 0.20, &["Prior", "work", "[1]", "and", "[1,", "3]"]);
        p0.extend(make_line_words(
            2,
            0.12,
            0.25,
            &["extends", "[2-4]", "and", "[5–6]."],
        ));
        // References heading + bibliography entry at left margin should be skipped.
        p0.extend(make_line_words(10, 0.10, 0.65, &["References"]));
        p0.extend(make_line_words(
            11,
            0.10,
            0.70,
            &["[1]", "Smith,", "J.", "2020."],
        ));

        let doc = make_doc(vec![p0]);
        let intel = DocumentIntelligence::analyze(&doc, &[]);
        let hits = intel.citations_on_page(0);

        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].raw_text, "[1]");
        assert_eq!(hits[0].ref_indices, vec![1]);
        assert_eq!(hits[1].raw_text, "[1, 3]");
        assert_eq!(hits[1].ref_indices, vec![1, 3]);
        assert_eq!(hits[2].raw_text, "[2-4]");
        assert_eq!(hits[2].ref_indices, vec![2, 3, 4]);
        assert_eq!(hits[3].raw_text, "[5–6]");
        assert_eq!(hits[3].ref_indices, vec![5, 6]);
    }

    #[test]
    fn author_year_citation_matching() {
        let mut p0 = make_line_words(
            1,
            0.12,
            0.20,
            &["As", "shown", "(Smith", "et", "al.,", "2020)", "recently."],
        );
        p0.extend(make_line_words(
            2,
            0.12,
            0.25,
            &["Also", "(Patel", "&", "Vance,", "2026)", "and", "(Smith,", "2019)."],
        ));
        p0.extend(make_line_words(
            3,
            0.12,
            0.30,
            &["Combined", "(Smith", "et", "al.,", "2020;", "Patel", "&", "Vance,", "2026)."],
        ));

        let ay_index = vec![
            (1, "smith".to_owned(), Some("2020".to_owned())),
            (2, "patel".to_owned(), Some("2026".to_owned())),
        ];
        let doc = make_doc(vec![p0]);
        let intel = DocumentIntelligence::analyze(&doc, &ay_index);
        let hits = intel.citations_on_page(0);

        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].raw_text, "(Smith et al., 2020)");
        assert_eq!(hits[0].ref_indices, vec![1]);
        assert_eq!(hits[1].raw_text, "(Patel & Vance, 2026)");
        assert_eq!(hits[1].ref_indices, vec![2]);
        assert_eq!(hits[2].ref_indices, vec![1, 2]);
    }

    #[test]
    fn figure_and_table_mention_detection_skips_captions() {
        let mut p0 = make_line_words(
            1,
            0.12,
            0.20,
            &["As", "shown", "in", "Figure", "1", "and", "Fig.", "2a."],
        );
        p0.extend(make_line_words(
            2,
            0.12,
            0.25,
            &["Summary", "in", "Table", "3", "confirms", "results."],
        ));
        // Left-margin caption headers followed by '.' or ':' must be skipped.
        p0.extend(make_line_words(
            3,
            0.11,
            0.50,
            &["Figure", "1.", "Architecture", "overview."],
        ));
        p0.extend(make_line_words(
            4,
            0.11,
            0.55,
            &["Table", "3:", "Benchmark", "timings."],
        ));

        let doc = make_doc(vec![p0]);
        let intel = DocumentIntelligence::analyze(&doc, &[]);
        let mentions = intel.mentions_on_page(0);

        assert_eq!(mentions.len(), 3);
        assert_eq!(mentions[0].label, "Figure 1");
        assert_eq!(mentions[0].kind, "figure");
        assert_eq!(mentions[0].number, 1);

        assert_eq!(mentions[1].label, "Figure 2");
        assert_eq!(mentions[1].kind, "figure");
        assert_eq!(mentions[1].number, 2);

        assert_eq!(mentions[2].label, "Table 3");
        assert_eq!(mentions[2].kind, "table");
        assert_eq!(mentions[2].number, 3);
    }

    #[test]
    fn url_and_doi_link_detection() {
        let mut p0 = make_line_words(
            1,
            0.12,
            0.20,
            &[
                "Code",
                "at",
                "https://github.com/zinc/reader.",
                "Mirror",
                "(http://example.org/paper)",
            ],
        );
        p0.extend(make_line_words(
            2,
            0.12,
            0.25,
            &[
                "See",
                "doi:10.1038/s41586-020-2649-2,",
                "and",
                "10.1145/3544548.3581234.",
            ],
        ));
        p0.extend(make_line_words(
            3,
            0.12,
            0.30,
            &["Split", "DOI:", "10.1000/xyz123;"],
        ));

        let doc = make_doc(vec![p0]);
        let intel = DocumentIntelligence::analyze(&doc, &[]);
        let links = intel.links_on_page(0);

        assert_eq!(links.len(), 5);
        assert_eq!(links[0].target_url, "https://github.com/zinc/reader");
        assert_eq!(links[1].target_url, "http://example.org/paper");
        assert_eq!(
            links[2].target_url,
            "https://doi.org/10.1038/s41586-020-2649-2"
        );
        assert_eq!(
            links[3].target_url,
            "https://doi.org/10.1145/3544548.3581234"
        );
        assert_eq!(links[4].target_url, "https://doi.org/10.1000/xyz123");
    }

    #[test]
    fn place_floating_card_above_below_and_horizontal_clamping() {
        // 1. Mid-page anchor -> places above when space exists (anchor_y = 500 >= 220 + 12)
        let mid = NormalizedRect {
            x: 0.45,
            y: 0.50,
            w: 0.10,
            h: 0.02,
        };
        let p_mid = place_floating_card(mid, 800.0, 1000.0, 360.0, 220.0);
        assert!(p_mid.placed_above, "should place above when room exists");
        assert!((p_mid.top - (500.0 - 220.0 - 8.0)).abs() < 1e-3);
        assert!((p_mid.left - (400.0 - 180.0)).abs() < 1e-3);

        // 2. Near top edge -> flips below (anchor_y = 40 < 220 + 12)
        let top = NormalizedRect {
            x: 0.45,
            y: 0.04,
            w: 0.10,
            h: 0.02,
        };
        let p_top = place_floating_card(top, 800.0, 1000.0, 360.0, 220.0);
        assert!(!p_top.placed_above, "should flip below near top edge");
        assert!(p_top.top >= 40.0 + 20.0 + 8.0 - 1e-3);

        // 3. Near left edge -> clamps left to 8.0
        let left_edge = NormalizedRect {
            x: 0.01,
            y: 0.50,
            w: 0.04,
            h: 0.02,
        };
        let p_left = place_floating_card(left_edge, 800.0, 1000.0, 360.0, 220.0);
        assert!((p_left.left - 8.0).abs() < 1e-3);

        // 4. Near right edge -> clamps left to container_w - card_w - 8.0
        let right_edge = NormalizedRect {
            x: 0.94,
            y: 0.50,
            w: 0.05,
            h: 0.02,
        };
        let p_right = place_floating_card(right_edge, 800.0, 1000.0, 360.0, 220.0);
        assert!((p_right.left - (800.0 - 360.0 - 8.0)).abs() < 1e-3);
    }

    #[test]
    fn supplementary_mentions_and_bib_reverse_jump_detection() {
        let mut p0 = make_line_words(
            1,
            0.12,
            0.20,
            &[
                "See",
                "Supplementary",
                "Fig.",
                "S1",
                "and",
                "Table",
                "S1",
                "for",
                "details",
                "[1].",
            ],
        );
        p0.extend(make_line_words(
            2,
            0.12,
            0.25,
            &[
                "Additional",
                "proofs",
                "are",
                "in",
                "Appendix",
                "A",
                "and",
                "Supplementary",
                "Information",
                "[2].",
            ],
        ));
        let mut p1 = make_line_words(1, 0.10, 0.15, &["References"]);
        p1.extend(make_line_words(
            2,
            0.10,
            0.20,
            &["[1]", "Tashman,", "C.", "Active", "reading."],
        ));
        p1.extend(make_line_words(
            3,
            0.10,
            0.25,
            &["2.", "Sobo,", "N.", "GPU", "layout."],
        ));

        let doc = make_doc(vec![p0, p1]);
        let intel = DocumentIntelligence::analyze(&doc, &[]);

        let supp = intel.supplementary_on_page(0);
        assert_eq!(supp.len(), 4, "expected 4 supplementary hits, got {supp:?}");
        assert_eq!(supp[0].label, "Supplementary Fig. S1");
        assert_eq!(supp[0].kind, "figure");
        assert_eq!(supp[1].label, "Table S1");
        assert_eq!(supp[1].kind, "table");
        assert_eq!(supp[2].label, "Appendix A");
        assert_eq!(supp[2].kind, "appendix");
        assert_eq!(supp[3].label, "Supplementary Information");
        assert_eq!(supp[3].kind, "material");

        // Regular figure mentions must NOT duplicate Supplementary Fig. S1 / Table S1
        assert!(intel.mentions_on_page(0).is_empty());

        // Bibliography entries detected on page 1 for reverse-jump
        let bibs = intel.bib_entries_on_page(1);
        assert_eq!(bibs.len(), 2, "expected 2 bib entries, got {bibs:?}");
        assert_eq!(bibs[0].ref_index, 1);
        assert_eq!(bibs[1].ref_index, 2);

        // Reverse-jump resolves back to page 0 inline citations
        let first_1 = intel
            .first_citation_for_ref(1)
            .expect("ref [1] should resolve back to page 0");
        assert_eq!(first_1.page_index, 0);
        let first_2 = intel
            .first_citation_for_ref(2)
            .expect("ref [2] should resolve back to page 0");
        assert_eq!(first_2.page_index, 0);
    }
}
