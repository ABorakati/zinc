use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AnyView, App, AppContext, AsyncApp, Bounds, ClipboardItem, Context,
    Div, Element, ElementId, Entity, FocusHandle, Focusable, FontWeight, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, KeyDownEvent, LayoutId, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection,
    ParentElement, Pixels, Point, Render, RenderImage, ScrollHandle, SharedString,
    StatefulInteractiveElement, Style, Styled, Subscription, WeakEntity, Window, div,
    img, point, px, relative, rgba,
};
use zn_ui_state::{AppState, MenuAction, ToastKind};
use zn_ui_theme::bidi::safe_truncate_chars;
use zn_ui_theme::rtl::LogicalStyled as _;
use zn_ui_theme::{
    ElasticScroll, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput,
    hot_call, icon, icon_button, parse_hex_color, v_divider, with_alpha,
};

use crate::annotation_store::AnnotationStore;
use crate::annotation_popup::{
    AnnotationPopupAction, anchor_rect_for_annotation, is_area_annotation,
};
use crate::citations_overlay::{
    ActiveReaderPopover, DocumentIntelligence, InternalLinkCard, LINK_CARD_MORE_ROW_HEIGHT,
    LINK_CARD_PAGE_GAP, LinkCardPage, PopoverAction, PopoverRefView,
    internal_link_card_size, place_floating_card,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::ink_and_area::{default_area_export_filename, export_area_crop_png};
use crate::ink_and_area::{
    AreaDraft, InkDraft, append_ink_point, erase_ink_near, ink_bounding_rect,
    save_annotations_to_pdf,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::pdf_engine::rasterize_page_bgra;
use crate::controls::{self, ScrollMode, SpreadMode, print_command};
#[cfg(not(target_arch = "wasm32"))]
use crate::controls::{delete_pages_in_pdf, rotate_pages_in_pdf};
use crate::pdf_engine::{
    NormalizedRect, OutlineEntry, PageAppearance, PdfDocumentData, PdfLoadError, ReaderAnnotation,
    SearchMatch, TextWord, crop_figure_thumbnails_batch, extract_page_to_file, link_preview_region,
    rasterize_page,
};
use crate::reading_view::{
    ReadingFigureAsset, ReadingLightbox, ReadingLightboxTable, ReadingViewAction, ReadingViewCache,
    ReadingViewOptions, build_reading_doc_model_off_thread, canonical_figure_key,
    render_reading_view_cached, request_reading_child_jump, request_reading_child_jump_at,
};
use crate::references_engine::{
    CitedByEntry, ExtractedFigure, ExtractedReference, ReaderDocumentAnalysis,
    demo_cited_by_for_title,
    extract_figures_from_pdf, extract_references_from_pdf, fetch_online_references,
    fetch_openalex_cited_by, match_cited_by_to_library, match_references_to_library,
    reference_to_bibtex,
};
use crate::right_panel::RightPanelAction;
use crate::session_and_ops::{
    ReaderSession, flush_reader_sessions_now, load_reader_session, save_reader_session,
};
use crate::word_selection::{CLICK_DISTANCE, compute_word_selection};
use crate::sidebar::{SidebarAnnotationsControls, SidebarTab, render_sidebar_with_controls};

#[path = "reader_view/hover_guard.rs"]
mod hover_guard;
#[path = "reader_view/pdf_virtualize.rs"]
mod pdf_virtualize;
mod find_results;
mod pdf_canvas;
mod read_aloud;
mod reading_hover;
#[cfg(not(target_arch = "wasm32"))]
mod plugin_popup;
mod translation;
mod translation_controls;
#[cfg_attr(target_arch = "wasm32", path = "reader_view/recognise_text_web.rs")]
mod recognise_text;
#[path = "reader_view/tool_keys.rs"]
mod tool_keys;
pub(crate) use find_results::match_snippet_text;
pub use read_aloud::ReadAloudProbe;
pub use reading_hover::ReadingViewProbe;
pub use tool_keys::ReaderKeysProbe;

/// Small hover tooltip for compact / icon-only reader toolbar controls.
struct ToolbarTooltip(SharedString);

impl Render for ToolbarTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(260.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

pub(crate) fn toolbar_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| ToolbarTooltip(text.clone())).into()
}

/// Budget-driven responsive layout plan for the document/PDF reader toolbar.
///
/// Selects the richest tier whose conservative primary-row width fits within
/// `eff_w` (viewport width divided by `theme.scale.max(0.75)`):
/// - **Tier 0**: full labels, all tools and inline Find on the primary row.
/// - **Tier 1**: compact/icon-only labels (`Print`, `Single`/`Spread (2-up)`,
///   `Reading view`, `Fit`/`Page`) while keeping every tool on the primary row.
/// - **Tier 2**: show an open Find field in the `reader-find-dropdown` card that drops down
///   from the Find button over the page, before hiding any toolbar buttons.
/// - **Tier 3**: progressively move overflowing controls into the wrapping
///   `reader-toolbar-secondary` tray toggled by `reader-narrow-tools-toggle`:
///   first secondary page/view tools + Print + plugin buttons, then annotation
///   tools, and finally `Fit` + `Read aloud` in narrow density.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolbarLayout {
    /// Tighten button sizes, gaps, and horizontal padding for narrow viewports.
    pub narrow_density: bool,
    /// Shorten verbose button labels (`Print`, `Single`/`Spread (2-up)`,
    /// `Reading view`, `Fit width`/`Fit page` -> `Fit`/`Page`).
    pub compact_labels: bool,
    /// Render the open Find bar inline inside `right_group`.
    pub inline_find: bool,
    /// Render the open Find field in the `reader-find-dropdown` card under the Find button.
    pub find_dropdown: bool,
    /// Move secondary page/view tools (Rotate CCW/CW, Page Ops, Page Colors,
    /// Single/Spread, Scroll Mode, Print, and plugin buttons) to the overflow tray.
    pub overflow_secondary_tools: bool,
    /// Move annotation tools (Highlight, Note, Underline, Area, Ink, Eraser, Color)
    /// to the overflow tray.
    pub overflow_annotation_tools: bool,
    /// Move `reader-fit-toggle` and `reader-read-aloud` to the overflow tray.
    pub overflow_fit_and_read_aloud: bool,
    /// Show the `reader-narrow-tools-toggle` (`...`) overflow button.
    pub show_overflow_toggle: bool,
    /// Conservative scale-1 logical width (px) of the primary toolbar row.
    pub estimated_primary_width: f32,
}

/// Tier-specific placement flags passed into [`ToolbarLayout::build_tier`].
#[derive(Clone, Copy)]
struct ToolbarTierFlags {
    narrow_density: bool,
    compact_labels: bool,
    inline_find: bool,
    find_dropdown: bool,
    overflow_secondary_tools: bool,
    overflow_annotation_tools: bool,
    overflow_fit_and_read_aloud: bool,
}

impl ToolbarLayout {
    const CHROME_NORMAL: f32 = 36.0;
    const CHROME_NARROW: f32 = 20.0;

    const LEFT_NORMAL: f32 = 176.0;
    const LEFT_NARROW: f32 = 138.0;

    const ZOOM_FULL_PDF: f32 = 174.0;
    const ZOOM_COMPACT_WITH_FIT: f32 = 152.0;
    const ZOOM_NARROW_NO_FIT: f32 = 104.0;

    const CENTER_DIVIDER: f32 = 9.0;
    const PAGE_TOOLS_FULL: f32 = 340.0;
    const PAGE_TOOLS_COMPACT: f32 = 224.0;

    const ANNOT_TOOLS_BASE: f32 = 192.0;
    const COLOR_SWATCH_W: f32 = 30.0;

    const PLUGIN_DIVIDER_W: f32 = 9.0;
    const PLUGIN_BTN_EST_W: f32 = 96.0;

    const PRINT_FULL_W: f32 = 74.0;
    const PRINT_COMPACT_W: f32 = 36.0;
    const READ_ALOUD_NORMAL_W: f32 = 36.0;
    const FIND_ICON_NORMAL_W: f32 = 30.0;
    const FIND_ICON_NARROW_W: f32 = 28.0;
    /// Inline Find field with a match counter and the list, previous, next and close buttons.
    const FIND_INLINE_W: f32 = 330.0;
    const READING_FULL_W: f32 = 130.0;
    const READING_COMPACT_NORMAL_W: f32 = 36.0;
    const READING_COMPACT_NARROW_W: f32 = 31.0;
    const OVERFLOW_BTN_NORMAL_W: f32 = 34.0;
    const OVERFLOW_BTN_NARROW_W: f32 = 31.0;

    /// Compute the toolbar layout for `eff_w` (scale-normalized viewport width).
    pub fn compute(
        eff_w: f32,
        find_open: bool,
        reading_view: bool,
        show_color_swatches: bool,
    ) -> Self {
        Self::compute_with_plugins(eff_w, find_open, reading_view, show_color_swatches, 0)
    }

    /// Compute the toolbar layout accounting for additional plugin toolbar buttons.
    pub fn compute_with_plugins(
        eff_w: f32,
        find_open: bool,
        reading_view: bool,
        show_color_swatches: bool,
        plugin_button_count: usize,
    ) -> Self {
        let budget = if eff_w.is_finite() {
            eff_w.max(0.0)
        } else {
            1024.0
        };

        let build = |flags: ToolbarTierFlags| {
            Self::build_tier(
                flags,
                reading_view,
                show_color_swatches,
                plugin_button_count,
            )
        };

        // Candidate 0 (Tier 0): full labels, everything inline.
        let tier0 = build(ToolbarTierFlags {
            narrow_density: false,
            compact_labels: false,
            inline_find: find_open,
            find_dropdown: false,
            overflow_secondary_tools: false,
            overflow_annotation_tools: false,
            overflow_fit_and_read_aloud: false,
        });
        if tier0.estimated_primary_width <= budget {
            return tier0;
        }

        // Candidate 1 (Tier 1): compact labels, all tools and inline Find still on primary row.
        let tier1 = build(ToolbarTierFlags {
            narrow_density: false,
            compact_labels: true,
            inline_find: find_open,
            find_dropdown: false,
            overflow_secondary_tools: false,
            overflow_annotation_tools: false,
            overflow_fit_and_read_aloud: false,
        });
        if tier1.estimated_primary_width <= budget {
            return tier1;
        }

        // Candidate 2 (Tier 2): when Find is open, show its field in the drop-down under the
        // Find button before hiding any toolbar buttons.
        if find_open {
            let tier2 = build(ToolbarTierFlags {
                narrow_density: false,
                compact_labels: true,
                inline_find: false,
                find_dropdown: true,
                overflow_secondary_tools: false,
                overflow_annotation_tools: false,
                overflow_fit_and_read_aloud: false,
            });
            if tier2.estimated_primary_width <= budget {
                return tier2;
            }
        }

        // Candidate 3 (Tier 3a): overflow secondary page/view tools, Print, and plugin buttons.
        let tier3a = build(ToolbarTierFlags {
            narrow_density: false,
            compact_labels: true,
            inline_find: false,
            find_dropdown: find_open,
            overflow_secondary_tools: true,
            overflow_annotation_tools: false,
            overflow_fit_and_read_aloud: false,
        });
        if tier3a.estimated_primary_width <= budget {
            return tier3a;
        }

        // Candidate 4 (Tier 3b): also overflow annotation tools into the secondary tray.
        let tier3b = build(ToolbarTierFlags {
            narrow_density: false,
            compact_labels: true,
            inline_find: false,
            find_dropdown: find_open,
            overflow_secondary_tools: true,
            overflow_annotation_tools: true,
            overflow_fit_and_read_aloud: false,
        });
        if tier3b.estimated_primary_width <= budget {
            return tier3b;
        }

        // Candidate 5 (Tier 3c): narrow density, also moving Fit and Read aloud to the tray.
        build(ToolbarTierFlags {
            narrow_density: true,
            compact_labels: true,
            inline_find: false,
            find_dropdown: find_open,
            overflow_secondary_tools: true,
            overflow_annotation_tools: true,
            overflow_fit_and_read_aloud: true,
        })
    }

    fn build_tier(
        flags: ToolbarTierFlags,
        reading_view: bool,
        show_color_swatches: bool,
        plugin_button_count: usize,
    ) -> Self {
        let ToolbarTierFlags {
            narrow_density,
            compact_labels,
            inline_find,
            find_dropdown,
            overflow_secondary_tools,
            overflow_annotation_tools,
            overflow_fit_and_read_aloud,
        } = flags;
        let show_overflow_toggle =
            overflow_secondary_tools || overflow_annotation_tools || overflow_fit_and_read_aloud;

        let chrome = if narrow_density {
            Self::CHROME_NARROW
        } else {
            Self::CHROME_NORMAL
        };
        let left = if narrow_density {
            Self::LEFT_NARROW
        } else {
            Self::LEFT_NORMAL
        };
        let zoom = if overflow_fit_and_read_aloud {
            Self::ZOOM_NARROW_NO_FIT
        } else if compact_labels || reading_view {
            Self::ZOOM_COMPACT_WITH_FIT
        } else {
            Self::ZOOM_FULL_PDF
        };

        let mut center_extras = 0.0;
        if !overflow_secondary_tools {
            center_extras += Self::CENTER_DIVIDER
                + if compact_labels {
                    Self::PAGE_TOOLS_COMPACT
                } else {
                    Self::PAGE_TOOLS_FULL
                };
            if plugin_button_count > 0 {
                center_extras +=
                    Self::PLUGIN_DIVIDER_W + (plugin_button_count as f32) * Self::PLUGIN_BTN_EST_W;
            }
        }
        if !overflow_annotation_tools {
            center_extras += Self::CENTER_DIVIDER
                + Self::ANNOT_TOOLS_BASE
                + if show_color_swatches {
                    Self::COLOR_SWATCH_W
                } else {
                    0.0
                };
        }

        let mut right = 0.0;
        if !overflow_secondary_tools {
            right += if compact_labels {
                Self::PRINT_COMPACT_W
            } else {
                Self::PRINT_FULL_W
            };
        }
        if !overflow_fit_and_read_aloud {
            right += Self::READ_ALOUD_NORMAL_W;
        }
        right += if inline_find {
            Self::FIND_INLINE_W
        } else if narrow_density {
            Self::FIND_ICON_NARROW_W
        } else {
            Self::FIND_ICON_NORMAL_W
        };
        right += if !compact_labels {
            Self::READING_FULL_W
        } else if narrow_density {
            Self::READING_COMPACT_NARROW_W
        } else {
            Self::READING_COMPACT_NORMAL_W
        };
        if show_overflow_toggle {
            right += if narrow_density {
                Self::OVERFLOW_BTN_NARROW_W
            } else {
                Self::OVERFLOW_BTN_NORMAL_W
            };
        }

        Self {
            narrow_density,
            compact_labels,
            inline_find,
            find_dropdown,
            overflow_secondary_tools,
            overflow_annotation_tools,
            overflow_fit_and_read_aloud,
            show_overflow_toggle,
            estimated_primary_width: chrome + left + zoom + center_extras + right,
        }
    }
}

/// Most places Back can walk through.
const NAV_HISTORY_LIMIT: usize = 100;

/// A place in the document the reader can come back to.
#[derive(Clone, Copy, Debug)]
struct NavLocation {
    /// Display page.
    page: usize,
    /// Scroll offset in px (used when `y_frac` is `None`).
    scroll_y: f32,
    /// Fraction down `page` when the place was a queued jump not yet laid out.
    y_frac: Option<f32>,
    /// Whether Reading View was showing.
    reading_view: bool,
}

impl NavLocation {
    fn same_place(&self, other: &NavLocation) -> bool {
        self.page == other.page
            && self.reading_view == other.reading_view
            && self.y_frac.map(|f| (f * 1000.0) as i32) == other.y_frac.map(|f| (f * 1000.0) as i32)
            && (self.scroll_y - other.scroll_y).abs() < 1.0
    }
}

const CSS_PER_PT: f32 = 96.0 / 72.0;

/// Test probe of an open internal-link card.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkCardProbe {
    pub target_page: usize,
    pub target_y: Option<f32>,
    /// Part of the target page the window shows first.
    pub region: NormalizedRect,
    pub first_page: usize,
    pub last_page: usize,
    /// For each page shown, first to last: whether its bitmap is in the page cache.
    pub rendered: Vec<bool>,
    pub pinned: bool,
}

/// Display layout of the open internal-link card.
#[derive(Debug, Clone, Copy)]
pub(super) struct LinkCardLayout {
    /// CSS px per PDF point the card's pages are drawn at.
    pub(super) px_per_pt: f32,
    pub(super) card_w: f32,
    pub(super) card_h: f32,
    pub(super) window_w: f32,
    pub(super) window_h: f32,
    /// Fraction of each page's width cropped on the left, to show the text block.
    pub(super) crop_x: f32,
    /// The target page is shown unrotated, so the region and the destination marker apply.
    pub(super) upright: bool,
}

/// Title of the outline heading a destination at (`page`, `y`) falls under: the last outline
/// entry at or before it in reading order.
pub(super) fn outline_section_for(
    outline: &[OutlineEntry],
    page: usize,
    y: Option<f32>,
) -> Option<String> {
    let y = y.filter(|v| v.is_finite()).unwrap_or(0.0);
    outline
        .iter()
        .filter(|e| e.page < page || (e.page == page && e.y_frac.unwrap_or(0.0) <= y + 0.02))
        .max_by(|a, b| {
            a.page
                .cmp(&b.page)
                .then(a.y_frac.unwrap_or(0.0).total_cmp(&b.y_frac.unwrap_or(0.0)))
        })
        .map(|e| e.title.clone())
}
const MIN_ZOOM: f32 = 0.4;
const MAX_ZOOM: f32 = 3.5;
const PAGE_GAP: f32 = 12.0;
const SPREAD_GAP: f32 = 14.0;
const CANVAS_PAD_Y: f32 = 16.0;
const CANVAS_PAD_X: f32 = 24.0;
const SIDEBAR_WIDTH: f32 = 236.0;
const MAX_CACHED_PAGES: usize = 18;
const PAGE_CACHE_WINDOW_RADIUS: usize = 6;
/// Warm page budget kept per inactive open PDF tab so switching back paints the visible spread
/// on the first frame without blank placeholders or re-rasterizing.
const INACTIVE_WARM_PAGE_RADIUS: usize = 1;
const MAX_INACTIVE_WARM_PAGES: usize = 4;

#[cfg(not(target_arch = "wasm32"))]
fn max_parallel_page_renders() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 6))
        .unwrap_or(4)
}

fn enqueue_unique_gpu_drop(pending_gpu_drops: &mut Vec<Arc<RenderImage>>, img: Arc<RenderImage>) {
    if !pending_gpu_drops
        .iter()
        .any(|queued| Arc::ptr_eq(queued, &img))
    {
        pending_gpu_drops.push(img);
    }
}

fn render_image_pixels(img: &RenderImage) -> u64 {
    let sz = img.size(0);
    (sz.width.0.max(0) as u64) * (sz.height.0.max(0) as u64)
}

/// Move rendered page bitmaps into `stale_page_cache` across zoom/DPI changes, preserving the
/// highest-resolution bitmap per page so progressive zoom shows a scaled image instead of blank
/// placeholders. Any superseded or mismatched bitmaps are queued for GPU eviction.
fn demote_pages_for_zoom(
    rendered_pages: &mut HashMap<RenderKey, Arc<RenderImage>>,
    stale_page_cache: &mut HashMap<usize, Arc<RenderImage>>,
    pending_gpu_drops: &mut Vec<Arc<RenderImage>>,
    appearance: PageAppearance,
    rot_for_page: impl Fn(usize) -> u16,
) {
    let drained: Vec<(RenderKey, Arc<RenderImage>)> = rendered_pages.drain().collect();
    for (key, img) in drained {
        if key.rotation != rot_for_page(key.page) || key.appearance != appearance {
            enqueue_unique_gpu_drop(pending_gpu_drops, img);
            continue;
        }
        let new_pixels = render_image_pixels(&img);
        let replace = match stale_page_cache.get(&key.page) {
            None => true,
            Some(existing) => new_pixels >= render_image_pixels(existing),
        };
        if replace {
            if let Some(old) = stale_page_cache.insert(key.page, img) {
                enqueue_unique_gpu_drop(pending_gpu_drops, old);
            }
        } else {
            enqueue_unique_gpu_drop(pending_gpu_drops, img);
        }
    }
}

/// Clear both active and stale page bitmaps on rotation, appearance, or document reload changes,
/// queueing every dropped texture for GPU eviction so mis-rotated or wrong-theme bitmaps are
/// never displayed.
fn clear_pages_for_visual_change(
    rendered_pages: &mut HashMap<RenderKey, Arc<RenderImage>>,
    stale_page_cache: &mut HashMap<usize, Arc<RenderImage>>,
    pending_gpu_drops: &mut Vec<Arc<RenderImage>>,
) {
    for (_, img) in rendered_pages.drain() {
        enqueue_unique_gpu_drop(pending_gpu_drops, img);
    }
    for (_, img) in stale_page_cache.drain() {
        enqueue_unique_gpu_drop(pending_gpu_drops, img);
    }
}

fn page_distance_from_window(page: usize, window: (usize, usize)) -> usize {
    let (lo, hi) = if window.0 <= window.1 {
        window
    } else {
        (window.1, window.0)
    };
    if page < lo {
        lo - page
    } else if page > hi {
        page - hi
    } else {
        0
    }
}

/// Keep both `rendered_pages` and `stale_page_cache` bounded around the visible page window and
/// within `MAX_CACHED_PAGES`, enqueuing every evicted `Arc<RenderImage>` for GPU eviction.
fn trim_page_caches(
    rendered_pages: &mut HashMap<RenderKey, Arc<RenderImage>>,
    stale_page_cache: &mut HashMap<usize, Arc<RenderImage>>,
    pending_gpu_drops: &mut Vec<Arc<RenderImage>>,
    visible_window: (usize, usize),
    link_card_range: Option<(usize, usize)>,
    appearance: PageAppearance,
    rot_for_page: impl Fn(usize) -> u16,
) {
    trim_page_caches_with_limits(
        rendered_pages,
        stale_page_cache,
        pending_gpu_drops,
        visible_window,
        link_card_range,
        appearance,
        rot_for_page,
        PAGE_CACHE_WINDOW_RADIUS,
        MAX_CACHED_PAGES,
    );
}

#[allow(clippy::too_many_arguments)]
fn trim_page_caches_with_limits(
    rendered_pages: &mut HashMap<RenderKey, Arc<RenderImage>>,
    stale_page_cache: &mut HashMap<usize, Arc<RenderImage>>,
    pending_gpu_drops: &mut Vec<Arc<RenderImage>>,
    visible_window: (usize, usize),
    link_card_range: Option<(usize, usize)>,
    appearance: PageAppearance,
    rot_for_page: impl Fn(usize) -> u16,
    window_radius: usize,
    max_pages: usize,
) {
    let in_card =
        |page: usize| link_card_range.is_some_and(|(first, last)| (first..=last).contains(&page));

    let mut evicted: Vec<Arc<RenderImage>> = Vec::new();

    // 1. Immediately evict mismatched rotation/appearance or far-offscreen active pages.
    let drop_keys: Vec<RenderKey> = rendered_pages
        .keys()
        .copied()
        .filter(|k| {
            k.rotation != rot_for_page(k.page)
                || k.appearance != appearance
                || (!in_card(k.page)
                    && page_distance_from_window(k.page, visible_window) > window_radius)
        })
        .collect();
    for key in drop_keys {
        if let Some(img) = rendered_pages.remove(&key) {
            evicted.push(img);
        }
    }

    // 2. Cap total active cached pages to `max_pages`.
    if rendered_pages.len() > max_pages {
        let mut keys: Vec<RenderKey> = rendered_pages.keys().copied().collect();
        keys.sort_by_key(|k| {
            let dist = if in_card(k.page) {
                0
            } else {
                page_distance_from_window(k.page, visible_window)
            };
            (dist, k.page)
        });
        for stale_key in keys.into_iter().skip(max_pages) {
            if let Some(img) = rendered_pages.remove(&stale_key) {
                evicted.push(img);
            }
        }
    }

    // 3. Evict far-offscreen or excess entries from `stale_page_cache`.
    let drop_stale_pages: Vec<usize> = stale_page_cache
        .keys()
        .copied()
        .filter(|&page| {
            !in_card(page) && page_distance_from_window(page, visible_window) > window_radius
        })
        .collect();
    for page in drop_stale_pages {
        if let Some(img) = stale_page_cache.remove(&page) {
            evicted.push(img);
        }
    }
    if stale_page_cache.len() > max_pages {
        let mut pages: Vec<usize> = stale_page_cache.keys().copied().collect();
        pages.sort_by_key(|&p| {
            let dist = if in_card(p) {
                0
            } else {
                page_distance_from_window(p, visible_window)
            };
            (dist, p)
        });
        for stale_page in pages.into_iter().skip(max_pages) {
            if let Some(img) = stale_page_cache.remove(&stale_page) {
                evicted.push(img);
            }
        }
    }

    for img in evicted {
        let still_cached = rendered_pages.values().any(|v| Arc::ptr_eq(v, &img))
            || stale_page_cache.values().any(|v| Arc::ptr_eq(v, &img));
        if !still_cached {
            enqueue_unique_gpu_drop(pending_gpu_drops, img);
        }
    }
}

/// Build a deduplicated list of raw pages to rasterize, ordered by priority:
/// 1) currently visible pages, 2) forward preload (+1..=+3), 3) backward preload (-1, -2).
fn prioritized_preload_pages(
    visible_disp_pages: &[usize],
    page_count: usize,
    raw_page_for_disp: impl Fn(usize) -> usize,
) -> Vec<usize> {
    if page_count == 0 || visible_disp_pages.is_empty() {
        return Vec::new();
    }
    let last_disp = page_count - 1;
    let vis_min = visible_disp_pages.iter().copied().min().unwrap_or(0).min(last_disp);
    let vis_max = visible_disp_pages.iter().copied().max().unwrap_or(0).min(last_disp);

    let mut out: Vec<usize> = Vec::with_capacity(visible_disp_pages.len() + 5);
    let mut seen: HashSet<usize> = HashSet::with_capacity(visible_disp_pages.len() + 5);
    let mut push_disp = |disp: usize| {
        if disp <= last_disp {
            let raw = raw_page_for_disp(disp);
            if seen.insert(raw) {
                out.push(raw);
            }
        }
    };

    for &disp in visible_disp_pages {
        push_disp(disp);
    }
    for offset in 1..=3 {
        if let Some(disp) = vis_max.checked_add(offset) {
            if disp <= last_disp {
                push_disp(disp);
            }
        }
    }
    for offset in 1..=2 {
        if let Some(disp) = vis_min.checked_sub(offset) {
            push_disp(disp);
        }
    }
    out
}

/// Update locked/error state from a [`PdfLoadError`].
fn apply_pdf_load_error_state(
    err: PdfLoadError,
    loading: &mut bool,
    password_required: &mut bool,
    password_error: &mut Option<String>,
    needs_password_focus: &mut bool,
) {
    *loading = false;
    *password_required = true;
    *needs_password_focus = true;
    *password_error = matches!(err, PdfLoadError::WrongPassword).then(|| err.to_string());
}

/// Open the document for the reader. The sample document stands in for a file that cannot be
/// read only in the demo library; otherwise the reader says what is wrong.
fn open_for_reader(
    file_path: Option<&str>,
    title: &str,
    password: Option<&str>,
    demo_library: bool,
) -> Result<PdfDocumentData, PdfLoadError> {
    match PdfDocumentData::try_load_header(file_path, title, password) {
        Err(PdfLoadError::Other(_)) if demo_library && password.is_none() => {
            Ok(PdfDocumentData::load(None, title))
        }
        result => result,
    }
}

fn selection_anchor_rect(sel: &TextSelection) -> NormalizedRect {
    if let Some(first) = sel.rects.first() {
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x + first.w;
        let mut max_y = first.y + first.h;
        for r in sel.rects.iter().skip(1) {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.x + r.w);
            max_y = max_y.max(r.y + r.h);
        }
        NormalizedRect {
            x: min_x.clamp(0.0, 1.0),
            y: min_y.clamp(0.0, 1.0),
            w: (max_x - min_x).clamp(0.005, 1.0),
            h: (max_y - min_y).clamp(0.005, 1.0),
        }
    } else {
        NormalizedRect {
            x: sel.anchor.0.clamp(0.0, 0.99),
            y: sel.anchor.1.clamp(0.0, 0.99),
            w: 0.01,
            h: 0.01,
        }
    }
}

const ZOTERO_COLORS: [(&str, &str); 5] = [
    ("Yellow", "#FFD400"),
    ("Red", "#FF6666"),
    ("Green", "#5FB236"),
    ("Blue", "#2EA8E5"),
    ("Purple", "#A28AE5"),
];

fn unrotate_point(dx: f32, dy: f32, rot_deg: u16) -> (f32, f32) {
    match rot_deg % 360 {
        90 => (dy.clamp(0.0, 1.0), (1.0 - dx).clamp(0.0, 1.0)),
        180 => ((1.0 - dx).clamp(0.0, 1.0), (1.0 - dy).clamp(0.0, 1.0)),
        270 => ((1.0 - dy).clamp(0.0, 1.0), dx.clamp(0.0, 1.0)),
        _ => (dx.clamp(0.0, 1.0), dy.clamp(0.0, 1.0)),
    }
}

/// Validate and clamp a normalized `[0.0, 1.0]` overlay rectangle so NaN, infinite,
/// or negative coordinates never panic or render off-canvas.
fn sanitize_overlay_rect(r: NormalizedRect) -> Option<NormalizedRect> {
    if !r.x.is_finite() || !r.y.is_finite() || !r.w.is_finite() || !r.h.is_finite() {
        return None;
    }
    let x = r.x.clamp(0.0, 1.0);
    let y = r.y.clamp(0.0, 1.0);
    let w = r.w.max(0.0).min(1.0 - x);
    let h = r.h.max(0.0).min(1.0 - y);
    Some(NormalizedRect { x, y, w, h })
}

/// Resolve drawable overlay rects for `ann`. Annotations with `rects.is_empty()` (such as
/// foreign sticky notes without a bounding box) return an empty list instead of panicking;
/// freehand ink annotations with empty rects fall back to their polyline bounds.
fn overlay_rects_for_annotation(ann: &ReaderAnnotation) -> Vec<NormalizedRect> {
    if ann.rects.is_empty() {
        if ann.annotation_type.eq_ignore_ascii_case("ink") && !ann.ink_paths.is_empty() {
            return sanitize_overlay_rect(anchor_rect_for_annotation(ann))
                .into_iter()
                .collect();
        }
        return Vec::new();
    }
    ann.rects
        .iter()
        .copied()
        .filter_map(sanitize_overlay_rect)
        .collect()
}

pub(crate) fn merge_words_to_rects(words: &[&TextWord]) -> Vec<NormalizedRect> {
    let mut rects: Vec<NormalizedRect> = Vec::new();
    let mut cur_line: Option<(u32, NormalizedRect)> = None;
    for w in words {
        match cur_line.as_mut() {
            Some((ln, r)) if *ln == w.line => {
                let x2 = (r.x + r.w).max(w.x + w.w);
                let y1 = r.y.min(w.y);
                let y2 = (r.y + r.h).max(w.y + w.h);
                r.x = r.x.min(w.x);
                r.y = y1;
                r.w = (x2 - r.x).max(0.004);
                r.h = (y2 - y1).max(0.008);
            }
            _ => {
                if let Some((_, finished)) = cur_line.take() {
                    rects.push(finished);
                }
                cur_line = Some((
                    w.line,
                    NormalizedRect {
                        x: w.x,
                        y: w.y,
                        w: w.w.max(0.004),
                        h: w.h.max(0.008),
                    },
                ));
            }
        }
    }
    if let Some((_, finished)) = cur_line {
        rects.push(finished);
    }
    rects
}

/// What to highlight for a citation: each line of the cited words, else the figure's or
/// table's box, else the quote found on the page.
fn evidence_marks(
    doc: &PdfDocumentData,
    evidence: &crate::paper_markdown::ResolvedEvidence,
    page: usize,
) -> Vec<(usize, NormalizedRect)> {
    if evidence.figure_key.is_none() {
        let mut marks = Vec::new();
        for run in evidence.words.chunk_by(|a, b| a.page_index == b.page_index) {
            let run_page = run[0].page_index as usize;
            let page_words = doc.words(run_page);
            let words: Vec<&TextWord> =
                run.iter().filter_map(|w| page_words.get(w.word_index as usize)).collect();
            marks.extend(merge_words_to_rects(&words).into_iter().map(|r| (run_page, r)));
        }
        if !marks.is_empty() {
            return marks;
        }
    }
    evidence
        .rect
        .or_else(|| find_quote_rect_on_page(doc.words(page), &evidence.quote))
        .map(|r| (page, r))
        .into_iter()
        .collect()
}

#[derive(Debug, Clone)]
struct TextSelection {
    page_index: usize,
    anchor: (f32, f32),
    focus: (f32, f32),
    dragging: bool,
    is_note_pin: bool,
    rects: Vec<NormalizedRect>,
    text: String,
    /// `text` only names the place ("Selected region"); the page has no text there.
    is_placeholder: bool,
    translation: Option<translation::Panel>,
}

/// Invisible full-size overlay element that records a PDF page sheet's painted window bounds.
struct PageBoundsTracker {
    page_index: usize,
    bounds_map: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
}

impl Element for PageBoundsTracker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        self.bounds_map.borrow_mut().insert(self.page_index, bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// Zoom factor for a Ctrl/Cmd + wheel step over the page view.
fn wheel_zoom_factor_for(delta: &gpui::ScrollDelta) -> Option<f32> {
    match delta {
        gpui::ScrollDelta::Lines(d) => controls::wheel_zoom_factor(d.y, true),
        gpui::ScrollDelta::Pixels(d) => controls::wheel_zoom_factor(f32::from(d.y), false),
    }
}

/// Invisible layer under the page view that turns Ctrl + wheel (Cmd + wheel on macOS) and
/// trackpad pinch gestures into zoom around the pointer. It listens in the capture phase because
/// a scroll container moves on the wheel before its own `on_scroll` handlers run: zooming there
/// also scrolled the page away.
fn zoom_wheel_layer(view: WeakEntity<ReaderView>, eff_zoom: f32) -> impl IntoElement {
    gpui::canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            let wheel_view = view.clone();
            let wheel_hitbox = hitbox.clone();
            window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture
                    || !wheel_hitbox.should_handle_scroll(window)
                    || !(ev.modifiers.control || ev.modifiers.platform)
                {
                    return;
                }
                // Never let a Ctrl/Cmd step scroll the page, even one with no vertical movement.
                cx.stop_propagation();
                let Some(factor) = wheel_zoom_factor_for(&ev.delta) else {
                    return;
                };
                let position = ev.position;
                let _ = wheel_view.update(cx, |this, cx| {
                    this.note_scroll_activity(cx);
                    this.zoom_around(position);
                    this.zoom_by(factor, eff_zoom, cx);
                });
            });
            window.on_mouse_event(move |ev: &gpui::PinchEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                cx.stop_propagation();
                if ev.phase != gpui::TouchPhase::Moved {
                    return;
                }
                let Some(factor) = controls::pinch_zoom_factor(ev.delta) else {
                    return;
                };
                let position = ev.position;
                let _ = view.update(cx, |this, cx| {
                    this.note_scroll_activity(cx);
                    this.zoom_around(position);
                    this.zoom_by(factor, eff_zoom, cx);
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Invisible layer under the Reading View that turns Ctrl/Cmd + wheel and trackpad pinch
/// gestures into Reading View zoom without scrolling the article away.
fn reading_zoom_wheel_layer(view: WeakEntity<ReaderView>) -> impl IntoElement {
    gpui::canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            let wheel_view = view.clone();
            let wheel_hitbox = hitbox.clone();
            window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture
                    || !wheel_hitbox.should_handle_scroll(window)
                    || !(ev.modifiers.control || ev.modifiers.platform)
                {
                    return;
                }
                cx.stop_propagation();
                let Some(factor) = wheel_zoom_factor_for(&ev.delta) else {
                    return;
                };
                let _ = wheel_view.update(cx, |this, cx| {
                    if this.reading_view && this.reading_lightbox.is_none() {
                        this.note_scroll_activity(cx);
                        this.reading_zoom_by(factor, cx);
                    }
                });
            });
            window.on_mouse_event(move |ev: &gpui::PinchEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                cx.stop_propagation();
                if ev.phase != gpui::TouchPhase::Moved {
                    return;
                }
                let Some(factor) = controls::pinch_zoom_factor(ev.delta) else {
                    return;
                };
                let _ = view.update(cx, |this, cx| {
                    if this.reading_view && this.reading_lightbox.is_none() {
                        this.note_scroll_activity(cx);
                        this.reading_zoom_by(factor, cx);
                    }
                });
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Measures how much of the window's width the reader does not have, and draws the reader again when that changes.
struct WidthBesideTracker {
    slot: Rc<Cell<f32>>,
}

impl Element for WidthBesideTracker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let own = f32::from(bounds.size.width);
        let beside = (f32::from(window.viewport_size().width) - own).max(0.0);
        if own > 0.0 && beside.is_finite() && (beside - self.slot.get()).abs() > 0.5 {
            self.slot.set(beside);
            let view = window.current_view();
            window.on_next_frame(move |_, cx| cx.notify(view));
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// Invisible overlay element capturing the PDF canvas pane's window bounds for anchored popovers.
struct PaneBoundsTracker {
    slot: Rc<RefCell<Option<Bounds<Pixels>>>>,
}

impl Element for PaneBoundsTracker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        *self.slot.borrow_mut() = Some(bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ZoomMode {
    FitWidth,
    FitPage,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnnotationTool {
    Highlight,
    Note,
    Underline,
    Area,
    Ink,
    Eraser,
}

impl AnnotationTool {
    fn as_type_str(self) -> &'static str {
        match self {
            Self::Highlight => "highlight",
            Self::Note => "note",
            Self::Underline => "underline",
            Self::Area => "image",
            Self::Ink => "ink",
            Self::Eraser => "eraser",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RenderKey {
    page: usize,
    scale_x100: u32,
    rotation: u16,
    appearance: PageAppearance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ThumbKey {
    page: usize,
    rotation: u16,
    appearance: PageAppearance,
}

const MAX_READER_THUMB_IN_FLIGHT: usize = 2;
const MAX_READER_THUMB_QUEUE: usize = 48;
const READER_THUMB_NOTIFY_COALESCE: std::time::Duration = std::time::Duration::from_millis(40);

/// Bounded, visible-first LIFO scheduler for sidebar thumbnail rasterization with coalesced
/// repaint notifications so scrollbar drags never starve main PDF page rendering.
#[derive(Debug, Clone)]
struct ReaderThumbQueue {
    pending: VecDeque<ThumbKey>,
    pending_set: HashSet<ThumbKey>,
    active: HashSet<ThumbKey>,
    visible_pages: HashSet<usize>,
    in_flight: usize,
    notify_scheduled: bool,
    generation: u64,
    max_in_flight: usize,
    max_queue: usize,
}

impl ReaderThumbQueue {
    fn new() -> Self {
        Self::with_limits(MAX_READER_THUMB_IN_FLIGHT, MAX_READER_THUMB_QUEUE)
    }

    fn with_limits(max_in_flight: usize, max_queue: usize) -> Self {
        Self {
            pending: VecDeque::new(),
            pending_set: HashSet::new(),
            active: HashSet::new(),
            visible_pages: HashSet::new(),
            in_flight: 0,
            notify_scheduled: false,
            generation: 0,
            max_in_flight: max_in_flight.max(1),
            max_queue: max_queue.max(1),
        }
    }

    fn set_visible_pages(&mut self, pages: impl IntoIterator<Item = usize>) {
        self.visible_pages.clear();
        self.visible_pages.extend(pages);
    }

    /// Queue `key` unless it is already executing. Re-requesting a queued key promotes it to the
    /// most-recent (LIFO) position without inserting duplicates.
    fn enqueue(&mut self, key: ThumbKey) -> bool {
        if self.active.contains(&key) {
            return false;
        }
        if self.pending_set.contains(&key) {
            if let Some(pos) = self.pending.iter().position(|k| *k == key) {
                self.pending.remove(pos);
                self.pending.push_back(key);
            }
            return false;
        }
        if self.pending.len() >= self.max_queue {
            if let Some(off_idx) = self
                .pending
                .iter()
                .position(|k| !self.visible_pages.contains(&k.page))
            {
                if let Some(evicted) = self.pending.remove(off_idx) {
                    self.pending_set.remove(&evicted);
                }
            } else if self.visible_pages.contains(&key.page) {
                if let Some(evicted) = self.pending.pop_front() {
                    self.pending_set.remove(&evicted);
                }
            } else {
                return false;
            }
        }
        self.pending.push_back(key);
        self.pending_set.insert(key);
        true
    }

    /// Pop the next thumbnail job when an executor slot is available, always preferring visible
    /// pages before off-screen pages in LIFO order.
    fn pop_next(&mut self) -> Option<(u64, ThumbKey)> {
        if self.in_flight >= self.max_in_flight || self.pending.is_empty() {
            return None;
        }
        let next = if let Some(vis_idx) = self
            .pending
            .iter()
            .rposition(|k| self.visible_pages.contains(&k.page))
        {
            self.pending.remove(vis_idx)
        } else {
            self.pending.pop_back()
        }?;
        self.pending_set.remove(&next);
        self.active.insert(next);
        self.in_flight += 1;
        Some((self.generation, next))
    }

    /// Record completion of a background job. Always releases the concurrency slot; returns `true`
    /// only when `job_gen` still matches the current generation.
    fn complete_job(&mut self, job_gen: u64, key: ThumbKey) -> bool {
        self.in_flight = self.in_flight.saturating_sub(1);
        if job_gen == self.generation {
            self.active.remove(&key);
            true
        } else {
            false
        }
    }

    /// Request a coalesced UI repaint timer. Returns `true` at most once while scheduled.
    fn schedule_coalesced_notify(&mut self) -> bool {
        if self.notify_scheduled {
            false
        } else {
            self.notify_scheduled = true;
            true
        }
    }

    /// Consume the scheduled coalesced notification when the coalesce timer fires.
    fn fire_coalesced_notify(&mut self) -> bool {
        std::mem::replace(&mut self.notify_scheduled, false)
    }

    /// Invalidate pending and active current-generation thumbnail work while keeping `in_flight`
    /// accurate for background tasks that have not returned yet.
    fn clear_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending.clear();
        self.pending_set.clear();
        self.active.clear();
    }
}

/// Select the best immediately available bitmap for a thumbnail slot without blocking on a fresh
/// background rasterization.
fn select_best_instant_thumbnail(
    thumb_cache: &HashMap<ThumbKey, Arc<RenderImage>>,
    rendered_pages: &HashMap<RenderKey, Arc<RenderImage>>,
    stale_page_cache: &HashMap<usize, Arc<RenderImage>>,
    raw_page: usize,
    rot: u16,
    appearance: PageAppearance,
    stale_cache_matches_visual: bool,
) -> Option<Arc<RenderImage>> {
    let exact = ThumbKey {
        page: raw_page,
        rotation: rot,
        appearance,
    };
    if let Some(hit) = thumb_cache.get(&exact) {
        return Some(Arc::clone(hit));
    }
    if let Some((_, page_img)) = rendered_pages
        .iter()
        .find(|(k, _)| k.page == raw_page && k.rotation == rot && k.appearance == appearance)
    {
        return Some(Arc::clone(page_img));
    }
    if stale_cache_matches_visual
        && let Some(stale) = stale_page_cache.get(&raw_page)
    {
        return Some(Arc::clone(stale));
    }
    thumb_cache
        .iter()
        .find(|(k, _)| k.page == raw_page && k.rotation == rot)
        .or_else(|| thumb_cache.iter().find(|(k, _)| k.page == raw_page))
        .map(|(_, img)| Arc::clone(img))
}

/// A pending page operation that writes the PDF file, shown as a modal over the page.
#[derive(Debug, Clone, Copy)]
enum PageOpConfirm {
    Rotate {
        #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
        turns: i16,
    },
    Delete,
}

/// Native pure-Rust GPUI PDF Reader tab view.
pub struct ReaderView {
    pub attachment_key: String,
    pub title: String,
    pub file_path: Option<String>,
    pub state: Entity<AppState>,

    pub(crate) doc: Option<Arc<PdfDocumentData>>,
    loading: bool,
    /// True once Phase-2 background enrichment (word layers, embedded annotations, outline,
    /// references, figures, and document intelligence) has finished for the active document.
    analysis_ready: bool,
    /// Guards the one-shot `pdf_first_page_ready` telemetry mark per document open.
    first_page_traced: bool,
    pdf_password_required: bool,
    pdf_password_error: Option<String>,
    /// Why the file could not be opened, for a file type an extension opens (DjVu, ...). PDFs
    /// that fail to open show the sample document instead, as before.
    load_error: Option<String>,
    pdf_password_input: Entity<ZnTextInput>,
    needs_password_focus: bool,
    /// The page-number box, while it replaces the page readout in the toolbar.
    page_box: Option<tool_keys::PageBox>,
    pending_restore_page: usize,
    pending_saved_rotations: Vec<(usize, u16)>,
    pending_saved_order: Vec<usize>,
    pending_saved_scroll_y: f32,
    pub(crate) annotations: Vec<ReaderAnnotation>,
    annotation_store: AnnotationStore,
    /// Why these annotations may not be changed, `None` when they may.
    pub(crate) annotations_lock: Option<String>,
    /// The last [`AppState::annotations_revision`] taken over, to notice an undo or redo.
    seen_annotations_revision: u64,

    pub(crate) sidebar_open: bool,
    pub(crate) sidebar_tab: SidebarTab,
    last_viewport_narrow: bool,
    narrow_sidebar_open: bool,
    narrow_tools_open: bool,
    pub(crate) sidebar_tab_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    pub(crate) current_page: usize,

    zoom_mode: ZoomMode,
    zoom: f32,
    pub(crate) rotation: u16,
    pub(crate) appearance: PageAppearance,
    spread_mode: SpreadMode,
    scroll_mode: ScrollMode,
    pending_page_op: Option<PageOpConfirm>,
    /// A page change or a save into the PDF is writing the file.
    file_write_busy: bool,
    reading_view: bool,
    pub(crate) reading_font_size: f32,

    active_tool: Option<AnnotationTool>,
    tool_color_idx: usize,

    // Interactive drag text selection & floating annotation bar
    focus_handle: FocusHandle,
    page_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pane_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Window width that other panes take: a second split pane, the AI Chat sidebar.
    width_beside: Rc<Cell<f32>>,
    popover_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    #[cfg(not(target_arch = "wasm32"))]
    plugin_popup_views: RefCell<Vec<plugin_popup::MountedPopup>>,
    selection: Option<TextSelection>,
    translations: translation_controls::Translations,
    selection_comment_open: bool,
    selection_comment_input: Entity<ZnTextInput>,

    // Per-annotation anchored popup card
    selected_annotation_id: Option<String>,
    popup_editing_comment: bool,
    popup_comment_input: Entity<ZnTextInput>,
    needs_popup_comment_focus: bool,

    // Sidebar inline annotation comment editor, color filter & tag editor
    pub(crate) editing_annotation_id: Option<String>,
    pub(crate) annot_comment_input: Entity<ZnTextInput>,
    annot_filter_color: Option<String>,
    tagging_annotation_id: Option<String>,
    annot_tag_input: Entity<ZnTextInput>,

    // Sidebar document tabs (References, Cited by, Figures, Info)
    pub(crate) doc_analysis: ReaderDocumentAnalysis,
    doc_intel: DocumentIntelligence,
    pub(crate) figure_thumbs: HashMap<String, Arc<RenderImage>>,
    /// Scroll position of the internal-link card's page window.
    link_card_scroll: ScrollHandle,
    /// Fraction of the target page's height to bring to the top of the card's window on the
    /// next frame (set when a card opens).
    link_card_scroll_to: Option<f32>,
    /// Zoom (CSS px per point) and raster scale the open card last used.
    link_card_px_per_pt: f32,
    link_card_render_scale: f32,
    pub(crate) ref_filter_input: Entity<ZnTextInput>,
    pub(crate) ref_filter_query: String,
    pub(crate) hide_in_library: bool,
    pub(crate) expanded_ref_index: Option<usize>,
    active_popover: Option<ActiveReaderPopover>,
    popover_pinned: bool,
    popover_key: Option<String>,
    popover_hit_hovered: bool,
    popover_card_hovered: bool,
    popover_hide_gen: u64,
    /// Suppresses hover cards while scrolling and delays them until the cursor rests.
    hover_guard: hover_guard::HoverScrollGuard,
    /// Single active scroll-cooldown timer task; replacing it cancels any prior timer immediately.
    scroll_cooldown_task: Option<gpui::Task<()>>,
    /// Navigation history (like Zotero's reader): places the reader jumped away from.
    nav_back: Vec<NavLocation>,
    /// Places Back came from, so Forward can return to them. Cleared by any new jump.
    nav_forward: Vec<NavLocation>,
    /// Briefly highlighted place after a jump: (raw page, rect), one per line of cited text.
    jump_highlight: Vec<(usize, NormalizedRect)>,
    jump_highlight_gen: u64,
    /// Brief Reading View highlight `(span_slot, byte_range)` from an evidence citation jump.
    evidence_reading_highlight: Option<(usize, std::ops::Range<usize>)>,
    evidence_reading_highlight_gen: u64,
    /// Evidence jump queued while `doc` or the Reading View model is still loading.
    pending_evidence_jump: Option<crate::paper_markdown::ReaderJump>,
    /// Locator-based pending jump waiting for Phase 2 word extraction before resolution.
    pending_evidence_locator: Option<zn_ui_state::PendingReaderJump>,
    /// A passage an assistant asked to read aloud, until the PDF has loaded.
    pending_passage: Option<(zn_speech::WordRef, Option<zn_speech::WordRef>)>,
    /// Cached Reading-View-backed `PaperMarkdown` keyed by `Arc::as_ptr(&doc) as usize`.
    paper_markdown_cache: Option<(usize, Arc<crate::paper_markdown::PaperMarkdown>)>,
    /// Doc pointer currently building `PaperMarkdown` on a background thread.
    paper_markdown_loading_ptr: Option<usize>,

    // Live per-page ops (per-page rotations & deleted pages)
    page_order: Vec<usize>,
    page_rotations: HashMap<usize, u16>,
    /// The list of annotation colors under the toolbar's color button.
    color_menu_open: bool,
    page_ops_menu_open: bool,
    /// Page appearance in Settings, which documents without their own choice follow.
    default_appearance: PageAppearance,
    /// The appearance was chosen for this document in the toolbar.
    appearance_chosen: bool,

    // Ink drawing, area crop & Reading View typography options
    ink_draft: Option<InkDraft>,
    area_draft: Option<AreaDraft>,
    reading_options: ReadingViewOptions,

    find_open: bool,
    needs_find_focus: bool,
    pub(crate) needs_sidebar_find_focus: bool,
    find_input: Entity<ZnTextInput>,
    pub(crate) sidebar_find_input: Entity<ZnTextInput>,
    pub(crate) find_query: String,
    pub(crate) find_matches: Vec<SearchMatch>,
    pub(crate) active_match_idx: usize,
    /// Searchable page text, the list of matches and its scroll place (see `find_results.rs`).
    find_ui: find_results::FindUi,
    /// Cancelable generation token for debounced Reader Find queries (120 ms).
    find_debounce_gen: u64,
    /// Pending debounced query flushed immediately on Submit / F3.
    pending_find_query: Option<String>,
    /// Monotonic counter incremented each time `self.doc` is replaced.
    doc_generation: u64,

    rendered_pages: HashMap<RenderKey, Arc<RenderImage>>,
    stale_page_cache: HashMap<usize, Arc<RenderImage>>,
    pending_pages: HashSet<RenderKey>,
    pending_gpu_drops: Vec<Arc<RenderImage>>,
    tile_cache: Arc<crate::tile_cache::TileCache>,
    tile_doc_id: u64,
    tile_poll_active: bool,
    last_pdf_gpu_rendering: bool,
    cache_generation: u64,
    last_canvas_scale_x100: Option<u32>,
    last_canvas_appearance: PageAppearance,
    last_canvas_rotation: u16,
    visible_page_range: (usize, usize),
    desired_render_pages: HashSet<usize>,
    #[cfg(not(target_arch = "wasm32"))]
    active_render_tasks: usize,
    #[cfg(not(target_arch = "wasm32"))]
    render_queue: Vec<(RenderKey, f32)>,
    thumb_cache: HashMap<ThumbKey, Arc<RenderImage>>,
    thumb_queue: ReaderThumbQueue,

    canvas_scroll: ScrollHandle,
    pdf_elastic: ElasticScroll,
    sidebar_scroll: ScrollHandle,
    reading_scroll: ScrollHandle,
    reading_elastic: ElasticScroll,
    /// Window position of the Reading View hover card, and the enlarged figure, if any.
    reading_popover_anchor: Option<(f32, f32)>,
    reading_lightbox: Option<crate::reading_view::ReadingLightbox>,
    reading_lightbox_scroll: ScrollHandle,
    /// Active text selection in the Reading View and its floating toolbar anchor.
    reading_selection: Option<crate::reading_selection::ReadingSelection>,
    reading_text_blocks: crate::reading_selection::ReadingBlockRegistry,
    reading_floating_anchor: Option<(f32, f32)>,
    /// Cached PDF canvas row/page geometry reused across scroll frames.
    pdf_layout_cache: crate::controls::PdfCanvasLayoutCache,
    pdf_layout_rc: Option<(
        crate::controls::CanvasGeometryKey,
        Rc<crate::controls::CachedCanvasGeometry>,
    )>,
    /// Window bounds of each reference-list row in the Reading View (filled while painting).
    reading_ref_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// Two-tier document/span/height cache for smooth Reading View scrolling.
    reading_cache: RefCell<ReadingViewCache>,
    /// True while an off-thread Tier-A Reading View model build is in flight.
    reading_tier_a_loading: bool,
    /// Monotonic generation guard for cancelling stale off-thread Tier-A builds.
    reading_tier_a_gen: u64,
    /// Cached figure asset list for Reading View (rebuilt only when figures or thumbnails change).
    reading_figures_cache: Vec<ReadingFigureAsset>,
    reading_figures_key: (usize, usize, u64),
    /// Cached lightweight library-matching snapshot keyed by `(items_ptr, items_len)`.
    library_match_hints_cache: Option<(usize, usize, Arc<Vec<LibraryMatchHint>>)>,
    /// Last `(items_ptr, items_len)` matched against `doc_analysis`.
    last_matched_items_sig: Option<(usize, usize)>,
    last_scroll_y: f32,
    pending_scroll_target: Option<(usize, f32)>,
    /// Window position to zoom around (the pointer, for Ctrl/Cmd + wheel). `None` zooms around
    /// the middle of the page view. Taken by the next canvas render.
    zoom_focus: Option<Point<Pixels>>,
    /// Zoom the last canvas render used, whatever the zoom mode; the zoom keys step from it.
    last_effective_zoom: f32,
    /// Page the thumbnail list last scrolled to show; `None` while the thumbnails are hidden.
    pub(crate) thumbs_followed_page: Option<usize>,
    /// Set while rendering when parts drawn earlier in the frame (toolbar, thumbnails) need
    /// another frame to catch up with what the page view worked out.
    pub(crate) redraw_after_render: bool,
    /// Last `(item_key, page_label)` pushed to `AppState::set_reader_item_page_label`.
    last_synced_page_label: Option<(String, String)>,

    /// Read Aloud, while its bar is open.
    read_aloud: Option<read_aloud::ReadAloud>,
    /// Where Read Aloud last was in this document (saved with the session).
    read_aloud_resume: Option<zn_speech::WordRef>,
    /// Text recognition for scanned pages.
    recognition: recognise_text::Recognition,

    _subscriptions: Vec<Subscription>,
}

const MAX_READING_FIGURE_PX: u32 = 1400;

/// What the reader works out from a document's words.
struct AnalysedDocument {
    refs: Vec<ExtractedReference>,
    figures: Vec<ExtractedFigure>,
    cited_by: Vec<CitedByEntry>,
    intel: DocumentIntelligence,
    fig_thumbs: HashMap<String, Arc<RenderImage>>,
}

/// References, figures and in-text links of `doc`. Slow: run it in the background.
fn analyse_document(
    doc: &PdfDocumentData,
    title: &str,
    match_hints: &[LibraryMatchHint],
) -> AnalysedDocument {
    let mut refs = extract_references_from_pdf(doc);
    let figures = extract_figures_from_pdf(doc);
    let mut cited_by = if doc.is_demo {
        demo_cited_by_for_title(title)
    } else {
        Vec::new()
    };
    match_references_with_hints(&mut refs, match_hints);
    match_cited_by_with_hints(&mut cited_by, match_hints);
    let author_year_idx: Vec<(usize, String, Option<String>)> = refs
        .iter()
        .filter_map(|r| {
            let surname = r.authors.first()?.split([',', ' ']).next()?.trim().to_lowercase();
            if surname.len() >= 2 {
                Some((r.index, surname, r.year.clone()))
            } else {
                None
            }
        })
        .collect();
    let intel = DocumentIntelligence::analyze(doc, &author_year_idx);
    let fig_targets: Vec<(String, usize, NormalizedRect)> = figures
        .iter()
        .map(|f| (f.id.clone(), f.page_index, f.rect))
        .collect();
    let fig_thumbs = crop_figure_thumbnails_batch(&doc.bytes, &fig_targets, 2.0)
        .into_iter()
        .map(|(k, img)| (k, downscale_figure_render_image(img)))
        .collect();
    AnalysedDocument {
        refs,
        figures,
        cited_by,
        intel,
        fig_thumbs,
    }
}

/// Downscale oversized figure crops on the background thread before GPU texture upload.
fn downscale_figure_render_image(img: Arc<RenderImage>) -> Arc<RenderImage> {
    let sz = img.size(0);
    let w = sz.width.0.max(0) as u32;
    let h = sz.height.0.max(0) as u32;
    if w <= MAX_READING_FIGURE_PX && h <= MAX_READING_FIGURE_PX {
        return img;
    }
    let Some(bytes) = img.as_bytes(0) else {
        return img;
    };
    let scale = (MAX_READING_FIGURE_PX as f32 / w.max(h) as f32).min(1.0);
    let nw = ((w as f32 * scale).round() as u32).clamp(1, MAX_READING_FIGURE_PX);
    let nh = ((h as f32 * scale).round() as u32).clamp(1, MAX_READING_FIGURE_PX);
    // `RenderImage` holds BGRA8 pixels in an `RgbaImage` buffer; bilinear resampling with
    // `premultiply_alpha = false` treats each channel independently so BGRA8 byte order is
    // preserved without cloning the source buffer.
    let scaler = pic_scale::Scaler::new(pic_scale::ResamplingFunction::Bilinear)
        .set_threading_policy(pic_scale::ThreadingPolicy::Single);
    if let Ok(src_store) =
        pic_scale::ImageStore::<u8, 4>::from_slice(bytes, w as usize, h as usize)
    {
        let mut dst_buf = vec![0u8; (nw as usize) * (nh as usize) * 4];
        let resampled = {
            if let Ok(mut dst_store) = pic_scale::ImageStoreMut::<u8, 4>::from_slice(
                &mut dst_buf,
                nw as usize,
                nh as usize,
            ) && let Ok(plan) =
                scaler.plan_rgba_resampling(src_store.size(), dst_store.size(), false)
            {
                plan.resample(&src_store, &mut dst_store).is_ok()
            } else {
                false
            }
        };
        if resampled
            && let Some(resized) = image::RgbaImage::from_raw(nw, nh, dst_buf)
        {
            return Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                resized
            )]));
        }
    }
    img
}

/// Slim library entry snapshot passed to background threads for off-thread reference matching.
#[derive(Debug, Clone)]
struct LibraryMatchHint {
    key: String,
    title: String,
    year: Option<String>,
    doi: Option<String>,
}

fn build_library_match_hints(
    items: &[zn_db::db::items::ItemSummary],
) -> Arc<Vec<LibraryMatchHint>> {
    let mut hints = Vec::with_capacity(items.len());
    for item in items {
        let doi = item.fields.as_ref().and_then(|fields| {
            zn_connector::references::ids::item_doi(fields).or_else(|| {
                fields
                    .get("doi")
                    .and_then(serde_json::Value::as_str)
                    .and_then(zn_connector::references::ids::normalize_doi)
            })
        });
        hints.push(LibraryMatchHint {
            key: item.key.clone(),
            title: item.title.clone(),
            year: item.year.map(|y| y.to_string()),
            doi,
        });
    }
    Arc::new(hints)
}

fn match_references_with_hints(refs: &mut [ExtractedReference], hints: &[LibraryMatchHint]) {
    if refs.is_empty() || hints.is_empty() {
        return;
    }
    let mut by_doi: HashMap<&str, &str> = HashMap::new();
    let mut by_title: Vec<(String, Option<&str>, &str)> = Vec::new();
    for item in hints {
        if let Some(doi) = item.doi.as_deref() {
            by_doi.entry(doi).or_insert(item.key.as_str());
        }
        let norm = zn_connector::references::ids::normalize_title(&item.title);
        if norm.len() >= 20 {
            by_title.push((norm, item.year.as_deref(), item.key.as_str()));
        }
    }
    for r in refs.iter_mut() {
        if let Some(norm_doi) = r
            .doi
            .as_deref()
            .and_then(zn_connector::references::ids::normalize_doi)
            && let Some(&key) = by_doi.get(norm_doi.as_str())
        {
            r.in_library_key = Some(key.to_owned());
            continue;
        }
        let norm_ref_title = zn_connector::references::ids::normalize_title(&r.title);
        if norm_ref_title.len() < 20 {
            continue;
        }
        for (item_norm, item_year, key) in &by_title {
            let year_ok = match (r.year.as_deref(), *item_year) {
                (Some(ry), Some(iy)) => ry.trim() == iy.trim(),
                _ => true,
            };
            if !year_ok {
                continue;
            }
            let title_match = *item_norm == norm_ref_title
                || (zn_connector::references::ids::word_overlap(&norm_ref_title, item_norm)
                    >= 0.85
                    && zn_connector::references::ids::word_overlap(item_norm, &norm_ref_title)
                        >= 0.85);
            if title_match {
                r.in_library_key = Some((*key).to_owned());
                break;
            }
        }
    }
}

fn match_cited_by_with_hints(entries: &mut [CitedByEntry], hints: &[LibraryMatchHint]) {
    if entries.is_empty() || hints.is_empty() {
        return;
    }
    let mut by_doi: HashMap<&str, &str> = HashMap::new();
    let mut by_title: Vec<(String, Option<&str>, &str)> = Vec::new();
    for item in hints {
        if let Some(doi) = item.doi.as_deref() {
            by_doi.entry(doi).or_insert(item.key.as_str());
        }
        let norm = zn_connector::references::ids::normalize_title(&item.title);
        if norm.len() >= 20 {
            by_title.push((norm, item.year.as_deref(), item.key.as_str()));
        }
    }
    for c in entries.iter_mut() {
        if let Some(norm_doi) = c
            .doi
            .as_deref()
            .and_then(zn_connector::references::ids::normalize_doi)
            && let Some(&key) = by_doi.get(norm_doi.as_str())
        {
            c.in_library_key = Some(key.to_owned());
            continue;
        }
        let norm_title = zn_connector::references::ids::normalize_title(&c.title);
        if norm_title.len() < 20 {
            continue;
        }
        for (item_norm, item_year, key) in &by_title {
            let year_ok = match (c.year.as_deref(), *item_year) {
                (Some(cy), Some(iy)) => cy.trim() == iy.trim(),
                _ => true,
            };
            if year_ok
                && (*item_norm == norm_title
                    || (zn_connector::references::ids::word_overlap(&norm_title, item_norm)
                        >= 0.85
                        && zn_connector::references::ids::word_overlap(item_norm, &norm_title)
                            >= 0.85))
            {
                c.in_library_key = Some((*key).to_owned());
                break;
            }
        }
    }
}

impl ReaderView {
    pub fn new(
        attachment_key: String,
        title: String,
        file_path: Option<String>,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        translation_controls::restore_language(cx);
    cx.on_release(|view, cx| hot_call(|| {
            if view.tile_doc_id != 0 {
                crate::pdf_engine::unregister_tile_doc(view.tile_doc_id);
                view.tile_cache.invalidate_doc(view.tile_doc_id);
                view.tile_doc_id = 0;
            }
            view.persist_session();
            flush_reader_sessions_now();
            view.keep_popup_comment(cx);
            view.annotation_store
                .flush(&view.state, &view.attachment_key, cx);
            view.state.update(cx, |state, cx| {
                state.index_reader_annotations_now(&view.attachment_key, cx);
            });
        }))
        .detach();

        let initial_gpu_pref = state.read(cx).effective_pdf_gpu();
        crate::gpu_render::set_pdf_gpu_enabled(initial_gpu_pref);

        let saved_session = load_reader_session(&attachment_key);
        let text_bar_dismissed = saved_session.as_ref().is_some_and(|s| s.text_bar_dismissed);
        let saved_read_aloud_at = saved_session
            .as_ref()
            .and_then(|s| s.read_aloud_at)
            .map(|(page, word)| zn_speech::WordRef { page, word });
        let sub_read_aloud_release = Self::release_read_aloud_on_close(cx);
        let default_appearance = PageAppearance::from_pref(&state.read(cx).reader_appearance);
        let appearance_chosen = saved_session
            .as_ref()
            .is_some_and(|s| s.own_appearance().is_some());
        let (appearance, spread_mode, scroll_mode, zoom_mode, reading_view) = {
            let st = state.read(cx);
            let app = saved_session
                .as_ref()
                .and_then(|s| s.own_appearance())
                .map_or(default_appearance, PageAppearance::from_pref);
            let spread = saved_session
                .as_ref()
                .map(|s| {
                    if s.spread_mode.is_empty() {
                        if s.spread_two_up {
                            SpreadMode::Odd
                        } else {
                            SpreadMode::None
                        }
                    } else {
                        SpreadMode::from_pref(&s.spread_mode)
                    }
                })
                .unwrap_or_else(|| SpreadMode::from_pref(&st.reader_spread_mode));
            let scroll_mode = saved_session
                .as_ref()
                .map(|s| ScrollMode::from_pref(&s.scroll_mode))
                .unwrap_or_else(|| ScrollMode::from_pref(&st.reader_scroll_mode));
            let zm = saved_session
                .as_ref()
                .map(|s| match s.zoom_mode.as_str() {
                    "fit-page" => ZoomMode::FitPage,
                    "fixed" => ZoomMode::Custom,
                    _ => ZoomMode::FitWidth,
                })
                .unwrap_or_else(|| match st.reader_default_zoom.as_str() {
                    "fit-page" => ZoomMode::FitPage,
                    "100" | "100%" | "125" | "125%" | "150" | "150%" => ZoomMode::Custom,
                    _ => ZoomMode::FitWidth,
                });
            let rv = st.reader_open_reading_view
                || saved_session
                    .as_ref()
                    .map(|s| s.reading_view)
                    .unwrap_or(false);
            (app, spread, scroll_mode, zm, rv)
        };
        // A fixed default zoom (100%, 125%, 150%) sets the starting scale for a PDF with no saved place.
        let default_scale = match state.read(cx).reader_default_zoom.as_str() {
            "125" | "125%" => 1.25,
            "150" | "150%" => 1.5,
            _ => 1.0,
        };
        let initial_zoom = saved_session
            .as_ref()
            .map(|s| s.zoom_scale.clamp(MIN_ZOOM, MAX_ZOOM))
            .unwrap_or(default_scale);
        let initial_rotation = saved_session.as_ref().map(|s| s.rotation).unwrap_or(0);
        let (initial_sidebar_open, initial_sidebar_tab) = saved_session
            .as_ref()
            .map(|s| {
                let (open, tab_id) = s.resolved_sidebar_state();
                (open, SidebarTab::from_id(tab_id).unwrap_or(SidebarTab::Thumbnails))
            })
            .unwrap_or((true, SidebarTab::Thumbnails));
        let initial_reading_options = saved_session
            .as_ref()
            .map(|s| ReadingViewOptions {
                font_family: s.reading_font.clone(),
                font_size: s.reading_font_size,
                max_width: s.reading_measure,
            })
            .unwrap_or_default();
        let restore_page = saved_session.as_ref().map(|s| s.current_page).unwrap_or(0);
        let saved_rotations: Vec<(usize, u16)> = saved_session
            .as_ref()
            .map(|s| {
                s.page_rotations
                    .iter()
                    .map(|&(raw, deg)| (raw, deg % 360))
                    .filter(|&(_, deg)| deg != 0)
                    .collect()
            })
            .unwrap_or_default();
        let saved_order: Vec<usize> = saved_session
            .as_ref()
            .map(|s| s.page_order.clone())
            .unwrap_or_default();
        let saved_scroll_y = saved_session.as_ref().map(|s| s.scroll_y).unwrap_or(0.0);

        let find_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderFind), cx)
                .with_transparent_bg()
                .with_font_size(12.0)
        });
        let sidebar_find_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderSearchDoc), cx)
                .with_transparent_bg()
                .with_font_size(12.0)
        });
        let selection_comment_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderAddComment), cx)
                .with_bordered()
                .with_font_size(12.0)
        });
        let annot_comment_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderEditComment), cx)
                .with_bordered()
                .with_font_size(11.5)
        });
        let annot_tag_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderAddTag), cx)
                .with_bordered()
                .with_font_size(11.0)
        });
        let ref_filter_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderFilterRefs), cx)
                .with_transparent_bg()
                .with_font_size(11.5)
        });
        let popup_comment_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPlaceholderEditComment), cx)
                .with_bordered()
                .with_font_size(11.5)
        });
        let pdf_password_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLabelPassword), cx)
                .with_bordered()
                .with_font_size(13.0)
        });

        let sub_find = cx.subscribe(&find_input, |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
            TextInputEvent::Changed(q) => {
                if this.sidebar_find_input.read(cx).text() != q.as_str() {
                    this.sidebar_find_input
                        .update(cx, |inp, cx| inp.set_text(q.clone(), cx));
                }
                // Typing shows the list of matches again.
                this.find_ui.results_open = true;
                if q.is_empty() {
                    this.cancel_find_debounce();
                    this.run_find(q.clone(), cx);
                } else {
                    this.schedule_find_debounce(q.clone(), cx);
                }
            }
            TextInputEvent::Submit(_) => {
                if this.pending_find_query.is_some() {
                    this.flush_pending_find(cx);
                } else {
                    this.step_find(1, cx);
                }
            }
            TextInputEvent::Cancel => {
                // Esc closes Find (hiding its highlights) and hands the keys back to the page.
                this.cancel_find_debounce();
                this.find_open = false;
                this.needs_find_focus = false;
                this.find_ui.refocus_reader = true;
                cx.notify();
            }
        }));

        let sub_sidebar_find = cx.subscribe(
            &sidebar_find_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Changed(q) => {
                    if this.find_input.read(cx).text() != q.as_str() {
                        this.find_input
                            .update(cx, |inp, cx| inp.set_text(q.clone(), cx));
                    }
                    this.find_ui.results_open = true;
                    if q.is_empty() {
                        this.cancel_find_debounce();
                        this.run_find(q.clone(), cx);
                    } else {
                        this.schedule_find_debounce(q.clone(), cx);
                    }
                }
                TextInputEvent::Submit(_) => {
                    if this.pending_find_query.is_some() {
                        this.flush_pending_find(cx);
                    } else {
                        this.step_find(1, cx);
                    }
                }
                TextInputEvent::Cancel => {
                    this.clear_find_query(cx);
                    this.find_ui.refocus_reader = true;
                    cx.notify();
                }
            }),
        );

        let sub_popup_comment = cx.subscribe(
            &popup_comment_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Submit(_) => {
                    if let Some(id) = this.selected_annotation_id.clone() {
                        this.save_popup_annotation_comment(id, cx);
                    }
                }
                TextInputEvent::Cancel => {
                    this.popup_editing_comment = false;
                    cx.notify();
                }
                TextInputEvent::Changed(_) => {}
            }),
        );

        let sub_ref_filter =
            cx.subscribe(&ref_filter_input, |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Changed(q) => {
                    this.ref_filter_query = q.clone();
                    cx.notify();
                }
                TextInputEvent::Cancel => {
                    this.ref_filter_query.clear();
                    this.ref_filter_input.update(cx, |i, cx| i.set_text("", cx));
                    cx.notify();
                }
                TextInputEvent::Submit(_) => {}
            }));

        let sub_annot_tag =
            cx.subscribe(&annot_tag_input, |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Submit(val) => {
                    if let Some(ann_id) = this.tagging_annotation_id.clone() {
                        this.add_annotation_tag(ann_id, val.clone(), cx);
                        this.annot_tag_input.update(cx, |i, cx| i.set_text("", cx));
                    }
                }
                TextInputEvent::Cancel => {
                    this.tagging_annotation_id = None;
                    cx.notify();
                }
                TextInputEvent::Changed(_) => {}
            }));

        let sub_sel_comment = cx.subscribe(
            &selection_comment_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Submit(_) => {
                    let idx = this.tool_color_idx;
                    this.commit_selection_annotation(idx, cx);
                }
                TextInputEvent::Cancel => {
                    this.selection_comment_open = false;
                    cx.notify();
                }
                TextInputEvent::Changed(_) => {}
            }),
        );

        let sub_ann_comment = cx.subscribe(
            &annot_comment_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Submit(_) => {
                    this.save_editing_annotation_comment(cx);
                }
                TextInputEvent::Cancel => {
                    this.cancel_editing_annotation(cx);
                }
                TextInputEvent::Changed(_) => {}
            }),
        );

        let sub_pdf_password = cx.subscribe(
            &pdf_password_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Submit(_) => {
                    this.submit_pdf_password(cx);
                }
                TextInputEvent::Changed(_) => {
                    if this.pdf_password_error.is_some() {
                        this.pdf_password_error = None;
                        cx.notify();
                    }
                }
                TextInputEvent::Cancel => {}
            }),
        );

        let mut last_snapshot = ReaderObserveSnapshot::from_state(
            state.read(cx),
            cx.try_global::<ThemeTokens>(),
            &attachment_key,
            false,
            false,
        );
        let sub_state = cx.observe(&state, move |this, st, cx| hot_call(|| {
            let (next, lock_needs_refresh) = {
                let st_ref = st.read(cx);
                let jump_matches = st_ref
                    .pending_reader_jump
                    .as_ref()
                    .is_some_and(|(k, _, _)| this.matches_jump_target(k, st_ref))
                    || st_ref
                        .pending_reader_evidence_jump
                        .as_ref()
                        .is_some_and(|j| this.matches_jump_target(&j.key, st_ref));
                let next = ReaderObserveSnapshot::from_state(
                    st_ref,
                    cx.try_global::<ThemeTokens>(),
                    &this.attachment_key,
                    this.needs_live_ref_matching(),
                    jump_matches,
                );
                let lock_needs_refresh = next.ro_sig != last_snapshot.ro_sig
                    || next.annotations_revision != last_snapshot.annotations_revision;
                (next, lock_needs_refresh)
            };

            if next == last_snapshot {
                return;
            }
            let prev = std::mem::replace(&mut last_snapshot, next.clone());
            let mut should_notify = next.is_active;
            #[cfg(not(target_arch = "wasm32"))]
            if !next.is_active {
                this.plugin_popup_views.borrow_mut().clear();
            }

            if next.pdf_gpu != this.last_pdf_gpu_rendering {
                this.last_pdf_gpu_rendering = next.pdf_gpu;
                crate::gpu_render::set_pdf_gpu_enabled(next.pdf_gpu);
                this.tile_cache.clear();
                this.clear_all_caches_for_document_reload();
            }
            // A new page appearance in Settings applies to the open documents at once.
            if next.default_appearance != this.default_appearance {
                this.default_appearance = next.default_appearance;
                this.appearance_chosen = false;
                if this.appearance != next.default_appearance {
                    this.appearance = next.default_appearance;
                    this.on_appearance_changed();
                }
                this.persist_session();
            }
            if next.items_sig != prev.items_sig && this.needs_live_ref_matching() {
                this.ensure_refs_matched_to_library(cx);
            }
            let mut lock_changed = false;
            if lock_needs_refresh {
                let lock = st.read(cx).reader_annotations_lock(&this.attachment_key);
                if lock != this.annotations_lock {
                    this.annotations_lock = lock;
                    lock_changed = true;
                }
            }
            if !lock_changed {
                let mut p = prev.clone();
                p.ro_sig = next.ro_sig;
                if p == next {
                    should_notify = false;
                }
            }
            if next.annotations_revision != this.seen_annotations_revision {
                this.seen_annotations_revision = next.annotations_revision;
                this.refresh_annotations(cx);
            }
            if next.pending_jump_hash.is_some() {
                this.apply_pending_reader_jump(cx);
            }
            if next.annotation_wanted {
                this.apply_pending_annotation(cx);
            }
            if next.pending_sidebar_hash.is_some() {
                this.apply_pending_sidebar_tab(cx);
            }
            if next.ocr_downloading != prev.ocr_downloading
                || next.ocr_error_hash != prev.ocr_error_hash
            {
                this.recognition_state_changed(cx);
            }
            if should_notify {
                cx.notify();
            }
        }));

        #[cfg(not(target_arch = "wasm32"))]
        let tile_cache = crate::tile_cache::TileCache::new(
            crate::pdf_engine::global_pdf_tile_backend(),
            crate::tile_cache::DEFAULT_DESKTOP_TILE_BUDGET,
            2,
        );
        #[cfg(target_arch = "wasm32")]
        let tile_cache = crate::tile_cache::TileCache::new(
            crate::pdf_engine::global_pdf_tile_backend(),
            crate::tile_cache::DEFAULT_WASM_TILE_BUDGET,
            0,
        );

        let (annotations_lock, seen_annotations_revision) = {
            let state = state.read(cx);
            (
                state.reader_annotations_lock(&attachment_key),
                state.annotations_revision,
            )
        };

        let mut view = Self {
            annotations_lock,
            seen_annotations_revision,
            attachment_key,
            title,
            file_path,
            state,
            doc: None,
            loading: true,
            analysis_ready: false,
            first_page_traced: false,
            pdf_password_required: false,
            load_error: None,
            pdf_password_error: None,
            pdf_password_input,
            page_box: None,
            needs_password_focus: false,
            pending_restore_page: restore_page,
            pending_saved_rotations: saved_rotations,
            pending_saved_order: saved_order,
            pending_saved_scroll_y: saved_scroll_y,
            annotations: Vec::new(),
            annotation_store: AnnotationStore::default(),
            sidebar_open: initial_sidebar_open,
            sidebar_tab: initial_sidebar_tab,
            last_viewport_narrow: false,
            narrow_sidebar_open: false,
            narrow_tools_open: false,
            sidebar_tab_bounds: Rc::new(RefCell::new(HashMap::new())),
            current_page: 0,
            zoom_mode,
            zoom: initial_zoom,
            rotation: initial_rotation,
            appearance,
            spread_mode,
            scroll_mode,
            pending_page_op: None,
            file_write_busy: false,
            reading_view,
            reading_font_size: initial_reading_options.font_size,
            active_tool: None,
            tool_color_idx: 0,
            focus_handle: cx.focus_handle(),
            page_bounds: Rc::new(RefCell::new(HashMap::new())),
            pane_bounds: Rc::new(RefCell::new(None)),
            width_beside: Rc::new(Cell::new(0.0)),
            popover_bounds: Rc::new(RefCell::new(None)),
            #[cfg(not(target_arch = "wasm32"))]
            plugin_popup_views: RefCell::new(Vec::new()),
            selection: None,
            translations: Default::default(),
            selection_comment_open: false,
            selection_comment_input,
            selected_annotation_id: None,
            popup_editing_comment: false,
            popup_comment_input,
            needs_popup_comment_focus: false,
            editing_annotation_id: None,
            annot_comment_input,
            annot_filter_color: None,
            tagging_annotation_id: None,
            annot_tag_input,
            doc_analysis: ReaderDocumentAnalysis::default(),
            doc_intel: DocumentIntelligence::empty(0),
            figure_thumbs: HashMap::new(),
            link_card_scroll: ScrollHandle::new(),
            link_card_scroll_to: None,
            link_card_px_per_pt: CSS_PER_PT,
            link_card_render_scale: 2.0,
            ref_filter_input,
            ref_filter_query: String::new(),
            hide_in_library: false,
            expanded_ref_index: None,
            active_popover: None,
            popover_pinned: false,
            popover_key: None,
            popover_hit_hovered: false,
            popover_card_hovered: false,
            popover_hide_gen: 0,
            hover_guard: hover_guard::HoverScrollGuard::new(),
            scroll_cooldown_task: None,
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            jump_highlight: Vec::new(),
            jump_highlight_gen: 0,
            evidence_reading_highlight: None,
            evidence_reading_highlight_gen: 0,
            pending_evidence_jump: None,
            pending_evidence_locator: None,
            pending_passage: None,
            paper_markdown_cache: None,
            paper_markdown_loading_ptr: None,
            page_order: Vec::new(),
            page_rotations: HashMap::new(),
            color_menu_open: false,
            page_ops_menu_open: false,
            default_appearance,
            appearance_chosen,
            ink_draft: None,
            area_draft: None,
            reading_options: initial_reading_options,
            find_open: false,
            needs_find_focus: false,
            needs_sidebar_find_focus: false,
            find_input,
            sidebar_find_input,
            find_query: String::new(),
            find_matches: Vec::new(),
            active_match_idx: 0,
            find_ui: find_results::FindUi::default(),
            find_debounce_gen: 0,
            pending_find_query: None,
            doc_generation: 0,
            rendered_pages: HashMap::new(),
            stale_page_cache: HashMap::new(),
            pending_pages: HashSet::new(),
            pending_gpu_drops: Vec::new(),
            tile_cache,
            tile_doc_id: 0,
            tile_poll_active: false,
            last_pdf_gpu_rendering: initial_gpu_pref,
            cache_generation: 0,
            last_canvas_scale_x100: None,
            last_canvas_appearance: appearance,
            last_canvas_rotation: initial_rotation,
            visible_page_range: (0, 0),
            desired_render_pages: HashSet::new(),
            #[cfg(not(target_arch = "wasm32"))]
            active_render_tasks: 0,
            #[cfg(not(target_arch = "wasm32"))]
            render_queue: Vec::new(),
            thumb_cache: HashMap::new(),
            thumb_queue: ReaderThumbQueue::new(),
            canvas_scroll: ScrollHandle::new(),
            pdf_elastic: ElasticScroll::new(),
            sidebar_scroll: ScrollHandle::new(),
            reading_scroll: ScrollHandle::new(),
            reading_elastic: ElasticScroll::new(),
            reading_popover_anchor: None,
            reading_lightbox: None,
            reading_lightbox_scroll: ScrollHandle::new(),
            reading_selection: None,
            reading_text_blocks: Rc::default(),
            reading_floating_anchor: None,
            pdf_layout_cache: crate::controls::PdfCanvasLayoutCache::new(),
            pdf_layout_rc: None,
            reading_ref_bounds: Rc::new(RefCell::new(HashMap::new())),
            reading_cache: RefCell::new(ReadingViewCache::default()),
            reading_tier_a_loading: false,
            reading_tier_a_gen: 0,
            reading_figures_cache: Vec::new(),
            reading_figures_key: (0, 0, 0),
            library_match_hints_cache: None,
            last_matched_items_sig: None,
            last_scroll_y: 0.0,
            pending_scroll_target: None,
            zoom_focus: None,
            last_effective_zoom: initial_zoom,
            thumbs_followed_page: None,
            redraw_after_render: false,
            last_synced_page_label: None,
            recognition: recognise_text::Recognition::default(),
            read_aloud: None,
            read_aloud_resume: saved_read_aloud_at,
            _subscriptions: vec![
                sub_find,
                sub_sidebar_find,
                sub_popup_comment,
                sub_ref_filter,
                sub_annot_tag,
                sub_sel_comment,
                sub_ann_comment,
                sub_pdf_password,
                sub_state,
                sub_read_aloud_release,
            ],
        };
        view.recognition.dismissed = text_bar_dismissed;
        view.start_load(None, cx);
        view
    }

    fn snapshot_library_match_hints(&mut self, cx: &App) -> Arc<Vec<LibraryMatchHint>> {
        let st = self.state.read(cx);
        let sig = (st.items.as_ptr() as usize, st.items.len());
        if let Some((ptr, len, ref cached)) = self.library_match_hints_cache
            && (ptr, len) == sig
        {
            return Arc::clone(cached);
        }
        let hints = build_library_match_hints(&st.items);
        self.library_match_hints_cache = Some((sig.0, sig.1, Arc::clone(&hints)));
        hints
    }

    fn needs_live_ref_matching(&self) -> bool {
        (self.sidebar_open
            && matches!(self.sidebar_tab, SidebarTab::References | SidebarTab::CitedBy))
            || self.active_popover.is_some()
    }

    fn ensure_refs_matched_to_library(&mut self, cx: &App) {
        let has_refs = !self.doc_analysis.references.is_empty()
            || !self.doc_analysis.cited_by.is_empty();
        if !has_refs {
            return;
        }
        let sig = {
            let state_ref = self.state.read(cx);
            (state_ref.items.as_ptr() as usize, state_ref.items.len())
        };
        if self.last_matched_items_sig != Some(sig) {
            let hints = self.snapshot_library_match_hints(cx);
            match_references_with_hints(&mut self.doc_analysis.references, &hints);
            match_cited_by_with_hints(&mut self.doc_analysis.cited_by, &hints);
            self.last_matched_items_sig = Some(sig);
        }
    }

    /// Put `analysis`, made while the library's items were `items_sig`, in place of the current
    /// one. Returns how many references and figures it has.
    fn install_analysis(
        &mut self,
        analysis: AnalysedDocument,
        items_sig: (usize, usize),
        cx: &mut Context<Self>,
    ) -> (usize, usize) {
        let AnalysedDocument {
            mut refs,
            figures,
            mut cited_by,
            intel,
            fig_thumbs,
        } = analysis;
        let old_fig_thumbs: Vec<Arc<RenderImage>> =
            self.figure_thumbs.drain().map(|(_, img)| img).collect();
        let old_reading_figs: Vec<Arc<RenderImage>> = self
            .reading_figures_cache
            .drain(..)
            .filter_map(|f| f.image)
            .collect();
        self.reading_figures_key = (0, 0, 0);
        self.figure_thumbs = fig_thumbs;
        for img in old_fig_thumbs.into_iter().chain(old_reading_figs) {
            self.enqueue_gpu_drop(img);
        }

        let cur_sig = {
            let st = self.state.read(cx);
            (st.items.as_ptr() as usize, st.items.len())
        };
        if cur_sig != items_sig {
            let fresh_hints = self.snapshot_library_match_hints(cx);
            match_references_with_hints(&mut refs, &fresh_hints);
            match_cited_by_with_hints(&mut cited_by, &fresh_hints);
        }
        let counts = (refs.len(), figures.len());
        self.last_matched_items_sig = Some(cur_sig);
        self.doc_analysis = ReaderDocumentAnalysis {
            references: refs,
            cited_by,
            figures,
        };
        self.doc_intel = intel;
        counts
    }

    /// Find references and figures again after the document's words changed.
    #[cfg(not(target_arch = "wasm32"))]
    fn reanalyse_document(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let title = self.title.clone();
        let hints = self.snapshot_library_match_hints(cx);
        let items_sig = {
            let st = self.state.read(cx);
            (st.items.as_ptr() as usize, st.items.len())
        };
        let generation = self.doc_generation;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let analysis = cx
                .background_executor()
                .spawn(async move { analyse_document(&doc, &title, &hints) })
                .await;
            // Nothing to update when the reader has closed meanwhile.
            this.update(cx, |view, cx| {
                if view.doc_generation == generation {
                    view.install_analysis(analysis, items_sig, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn start_load(&mut self, password: Option<String>, cx: &mut Context<Self>) {
        self.loading = true;
        self.analysis_ready = false;
        self.first_page_traced = false;
        self.reading_tier_a_loading = false;
        self.reading_tier_a_gen = self.reading_tier_a_gen.wrapping_add(1);
        self.pdf_password_error = None;
        self.load_error = None;
        let load_gen = self.doc_generation.wrapping_add(1);
        self.doc_generation = load_gen;
        zn_ui_theme::telemetry::trace_mark("pdf_open_start", &self.attachment_key);

        let path_for_load = self.file_path.clone();
        let title_for_load = self.title.clone();
        let password_for_p2 = password.clone();
        let demo_library = self.state.read(cx).is_demo;
        let layout_cache = self.reading_cache.borrow().layout_cache();
        let open_in_reading_view = self.reading_view;
        #[cfg(not(target_arch = "wasm32"))]
        let bg_ann_target: Option<(String, String)> = {
            let st = self.state.read(cx);
            let db_p = st.db_path.trim();
            if !st.is_demo && !db_p.is_empty() && db_p != ":memory:" {
                Some((db_p.to_owned(), self.attachment_key.clone()))
            } else {
                None
            }
        };
        #[cfg(target_arch = "wasm32")]
        let bg_ann_target: Option<(String, String)> = None;

        // Phase 1 (critical path): parse PDF xref/page dims (caching `Arc<Pdf>`) and read
        // stored annotations for this attachment so Page 1 can start rasterizing immediately.
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let phase1 = cx
                .background_executor()
                .spawn(async move {
                    let doc = Arc::new(open_for_reader(
                        path_for_load.as_deref(),
                        &title_for_load,
                        password.as_deref(),
                        demo_library,
                    )?);
                    let page_spaces = doc.page_spaces();
                    #[cfg(not(target_arch = "wasm32"))]
                    let stored_annotations_bg: Option<Vec<serde_json::Value>> =
                        bg_ann_target.and_then(|(db_path, att_key)| {
                            zn_db::db::rusqlite_backend::RusqliteBackend::open_readonly(&db_path)
                                .ok()
                                .and_then(|ro_db| {
                                    zn_db::db::annotations::get_annotations(&ro_db, &att_key).ok()
                                })
                        });
                    #[cfg(target_arch = "wasm32")]
                    let stored_annotations_bg: Option<Vec<serde_json::Value>> = {
                        let _ = bg_ann_target;
                        None
                    };
                    Ok::<_, PdfLoadError>((doc, page_spaces, stored_annotations_bg))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.doc_generation != load_gen {
                    return;
                }
                match phase1 {
                    Ok((doc, page_spaces, stored_annotations_bg)) => {
                        view.pdf_password_required = false;
                        view.pdf_password_error = None;
                        view.needs_password_focus = false;
                        view.pdf_password_input
                            .update(cx, |inp, cx| inp.set_text("", cx));

                        let stored_annotations = stored_annotations_bg.unwrap_or_else(|| {
                            view.state
                                .read(cx)
                                .reader_annotations(&view.attachment_key)
                                .unwrap_or_default()
                        });
                        let hidden = view
                            .state
                            .read(cx)
                            .hidden_reader_annotations(&view.attachment_key);
                        view.annotations = view.annotation_store.load(
                            &doc.annotations,
                            &stored_annotations,
                            hidden,
                            page_spaces,
                        );

                        let page_count = doc.page_count();
                        let saved_order = &view.pending_saved_order;
                        let mut seen = vec![false; page_count];
                        let order_is_valid = saved_order.len() == page_count
                            && saved_order.iter().all(|&page| {
                                if page >= page_count || seen[page] {
                                    false
                                } else {
                                    seen[page] = true;
                                    true
                                }
                            });
                        view.page_order = if order_is_valid {
                            saved_order.clone()
                        } else {
                            (0..page_count).collect()
                        };
                        view.page_rotations =
                            view.pending_saved_rotations.iter().copied().collect();
                        view.last_scroll_y = view.pending_saved_scroll_y.max(0.0);
                        view.clear_selection(cx);
                        view.doc = Some(Arc::clone(&doc));
                        view.refresh_tile_doc_registration();
                        view.find_ui.index = find_results::FindIndex::default();
                        view.canvas_scroll
                            .set_offset(point(px(0.), px(-view.last_scroll_y)));
                        view.loading = false;
                        if open_in_reading_view {
                            view.reading_tier_a_loading = true;
                        }
                        let max_p = view.page_order.len().saturating_sub(1);
                        view.apply_pending_sidebar_tab(cx);
                        if !view.apply_pending_reader_jump(cx) {
                            view.current_page = view.pending_restore_page.min(max_p);
                            if view.current_page > 0 {
                                view.pending_scroll_target = Some((view.current_page, 0.0));
                            }
                        }
                        view.apply_pending_annotation(cx);
                        view.sync_active_page_label(cx);
                        zn_ui_theme::telemetry::trace_mark(
                            "pdf_doc_ready",
                            &format!("{} {}p", view.attachment_key, page_count),
                        );
                        cx.notify();

                        // Phase 2 (background enrichment): word layers, outline, embedded
                        // annotations, references, figures, document intelligence, figure crops,
                        // and (only when opening in Reading View) the reflowed reading model.
                        let title_for_p2 = view.title.clone();
                        let match_hints = view.snapshot_library_match_hints(cx);
                        let items_sig = {
                            let st = view.state.read(cx);
                            (st.items.as_ptr() as usize, st.items.len())
                        };
                        let build_reading = open_in_reading_view || view.reading_view;
                        let layout_cache_p2 = layout_cache.clone();
                        let base_doc = Arc::clone(&doc);
                        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                            let phase2 = cx
                                .background_executor()
                                .spawn(async move {
                                    let (enriched_doc, embedded_rows) =
                                        if base_doc.is_demo || base_doc.is_plugin_document() {
                                            (base_doc, None)
                                        } else {
                                            let (doc, rows) = base_doc.enrich_from_header(
                                                &title_for_p2,
                                                password_for_p2.as_deref(),
                                            );
                                            (Arc::new(doc), rows)
                                        };
                                    let analysis = analyse_document(
                                        &enriched_doc,
                                        &title_for_p2,
                                        &match_hints,
                                    );
                                    let prebuilt_reading = if build_reading {
                                        let reading_figures: Vec<ReadingFigureAsset> = analysis
                                            .figures
                                            .iter()
                                            .map(|f| ReadingFigureAsset {
                                                label: f.id.clone(),
                                                kind: f.kind.clone(),
                                                number: f.number,
                                                page_index: f.page_index,
                                                caption: f.caption.clone(),
                                                image: analysis.fig_thumbs.get(&f.id).cloned(),
                                            })
                                            .collect();
                                        Some(build_reading_doc_model_off_thread(
                                            title_for_p2,
                                            Arc::clone(&enriched_doc),
                                            reading_figures,
                                            analysis.intel.links_by_page.clone(),
                                            layout_cache_p2,
                                        ))
                                    } else {
                                        None
                                    };
                                    (enriched_doc, embedded_rows, analysis, prebuilt_reading)
                                })
                                .await;

                            let _ = this.update(cx, |view, cx| {
                                if view.doc_generation != load_gen {
                                    return;
                                }
                                let (enriched_doc, embedded_rows, analysis, prebuilt_reading) =
                                    phase2;
                                let (refs_len, figs_len) =
                                    view.install_analysis(analysis, items_sig, cx);

                                if let Some(rows) = embedded_rows {
                                    let state = view.state.read(cx);
                                    let attachment_key = &view.attachment_key;
                                    view.annotation_store.merge_embedded(
                                        rows,
                                        |file_id| {
                                            state.embedded_reader_annotation_key(
                                                attachment_key,
                                                file_id,
                                                file_id.starts_with(zn_pdf_annot::DERIVED_ID_PREFIX),
                                            )
                                        },
                                        &mut view.annotations,
                                    );
                                }

                                // Swap in the enriched document sharing the exact same
                                // `Arc<Vec<u8>>`, preserving all rendered pages, thumbnails, and
                                // tile registrations started during Phase 1.
                                let doc_ptr = Arc::as_ptr(&enriched_doc) as usize;
                                view.doc = Some(Arc::clone(&enriched_doc));
                                // Writes the removed annotations the file no longer has.
                                view.save_annotations(cx);
                                view.find_ui.index = find_results::FindIndex::default();
                                view.ensure_reading_figures();
                                if let Some(prebuilt) = prebuilt_reading {
                                    view.reading_cache.borrow_mut().install_prebuilt_model(
                                        doc_ptr,
                                        &view.title,
                                        &enriched_doc,
                                        &view.reading_figures_cache,
                                        view.doc_intel.links_by_page.as_slice(),
                                        prebuilt,
                                    );
                                }
                                view.reading_tier_a_loading = false;
                                if !view.find_query.trim().is_empty() {
                                    let target_page = view.current_page;
                                    let q = view.find_query.clone();
                                    view.run_find(q, cx);
                                    if target_page > 0 {
                                        if let Some((m_idx, m)) = view
                                            .find_matches
                                            .iter()
                                            .enumerate()
                                            .find(|(_, m)| m.page == target_page)
                                        {
                                            let page = m.page;
                                            let y_frac = m
                                                .rects
                                                .first()
                                                .map(|r| (r.y - 0.18).clamp(0.0, 0.85))
                                                .unwrap_or(0.0);
                                            view.active_match_idx = m_idx;
                                            view.find_ui.results_scroll.scroll_to_item(
                                                m_idx,
                                                gpui::ScrollStrategy::Nearest,
                                            );
                                            view.go_to_page_at(page, y_frac, cx);
                                        } else {
                                            view.go_to_page(target_page, cx);
                                        }
                                    }
                                }
                                view.analysis_ready = true;
                                view.read_pending_passage(cx);
                                if let Some(pending_loc) = view.pending_evidence_locator.take() {
                                    view.jump_to_locator(pending_loc, cx);
                                } else if let Some(pending_ev) = view.pending_evidence_jump.take() {
                                    view.apply_evidence_jump_loaded(pending_ev, cx);
                                }
                                view.look_for_scanned_pages(cx);
                                zn_ui_theme::telemetry::trace_mark(
                                    "pdf_analysis_ready",
                                    &format!(
                                        "{} {}r {}f",
                                        view.attachment_key, refs_len, figs_len
                                    ),
                                );
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    Err(err @ (PdfLoadError::PasswordRequired | PdfLoadError::WrongPassword)) => {
                        apply_pdf_load_error_state(
                            err,
                            &mut view.loading,
                            &mut view.pdf_password_required,
                            &mut view.pdf_password_error,
                            &mut view.needs_password_focus,
                        );
                        view.analysis_ready = true;
                        cx.notify();
                    }
                    Err(err) => {
                        view.loading = false;
                        view.analysis_ready = true;
                        view.load_error = Some(err.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn submit_pdf_password(&mut self, cx: &mut Context<Self>) {
        if !self.pdf_password_required || self.loading {
            return;
        }
        let password = self.pdf_password_input.read(cx).text().to_owned();
        self.start_load(Some(password), cx);
        cx.notify();
    }

    /// Shown instead of the pages when the file cannot be opened.
    fn render_load_error(&self, theme: &ThemeTokens, message: String) -> Div {
        let card = div()
            .id("reader-load-error")
            .w(px(380.))
            .max_w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .p(px(24.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .shadow(theme.raised_shadow())
            .child(
                div()
                    .flex()
                    .size(px(40.))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.muted)
                    .child(icon("file-text", 20., theme.muted_foreground)),
            )
            .child(
                div()
                    .text_size(px(15. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderOpenError)),
            )
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .text_center()
                    .child(message),
            );
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .bg(theme.muted)
            .p(px(24.))
            .child(card)
    }

    /// For a file an extension draws (DjVu, ...): says that `action` works only with PDF files and
    /// returns true. Such a file is never rewritten or exported page by page.
    fn refuse_pdf_only_action(&mut self, action: &str, cx: &mut Context<Self>) -> bool {
        let Some(label) = self.doc.as_ref().and_then(|d| d.plugin_format_label()) else {
            return false;
        };
        let title = zn_ui_theme::tr_args(zn_i18n::MsgId::ReaderPdfOnlyTitle, &[("action", action)]);
        let detail =
            zn_ui_theme::tr_args(zn_i18n::MsgId::ReaderPdfOnlyDetail, &[("label", label.as_str())]);
        self.state.update(cx, |s, cx| {
            s.toast(title, Some(detail.to_string()), ToastKind::Info, cx);
        });
        true
    }

    fn render_password_prompt(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let unlock_hover = with_alpha(theme.primary, 0.90);
        let mut card = div()
            .w(px(360.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(24.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .shadow(theme.raised_shadow())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .size(px(40.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(theme.primary_soft)
                            .child(icon("lock", 20., theme.primary)),
                    )
                    .child(
                        div()
                            .text_size(px(15. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPasswordTitle)),
                    )
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPasswordDesc)),
                    ),
            )
            .child(div().w_full().child(self.pdf_password_input.clone()));

        if let Some(err) = &self.pdf_password_error {
            card = card.child(
                div()
                    .id("reader-password-error")
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.destructive)
                    .child(err.clone()),
            );
        }

        card = card.child(
            div()
                .id("reader-password-unlock-btn")
                .flex()
                .h(px(34.))
                .w_full()
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .bg(theme.primary)
                .hover(move |s| s.bg(unlock_hover))
                .cursor_pointer()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_foreground)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.submit_pdf_password(cx);
                }))
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderUnlock)),
        );

        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .bg(theme.muted)
            .p(px(24.))
            .child(card)
    }

    pub fn attachment_key(&self) -> &str {
        &self.attachment_key
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    fn image_still_in_use(&self, img: &Arc<RenderImage>) -> bool {
        self.rendered_pages.values().any(|v| Arc::ptr_eq(v, img))
            || self.stale_page_cache.values().any(|v| Arc::ptr_eq(v, img))
            || self.thumb_cache.values().any(|v| Arc::ptr_eq(v, img))
            || self.figure_thumbs.values().any(|v| Arc::ptr_eq(v, img))
            || self
                .reading_figures_cache
                .iter()
                .any(|f| f.image.as_ref().is_some_and(|v| Arc::ptr_eq(v, img)))
            || self
                .reading_lightbox
                .as_ref()
                .and_then(|lb| lb.image.as_ref())
                .is_some_and(|v| Arc::ptr_eq(v, img))
    }

    fn enqueue_gpu_drop(&mut self, img: Arc<RenderImage>) {
        if self.image_still_in_use(&img) {
            return;
        }
        enqueue_unique_gpu_drop(&mut self.pending_gpu_drops, img);
    }

    /// Drop any queued evicted GPU textures (e.g. after `evict_inactive_caches`) without
    /// tearing down parsed document data or `ReadingViewCache`.
    pub fn flush_pending_gpu_drops(&mut self, window: &mut Window) {
        if self.pending_gpu_drops.is_empty() {
            return;
        }
        let drops = std::mem::take(&mut self.pending_gpu_drops);
        let mut dropped_ptrs: HashSet<usize> = HashSet::with_capacity(drops.len());
        for img in drops {
            if self.image_still_in_use(&img) {
                continue;
            }
            let ptr = Arc::as_ptr(&img) as usize;
            if dropped_ptrs.insert(ptr) {
                let _ = window.drop_image(img);
            }
        }
    }

    /// Release all cached GPU textures held by this reader view (pages, stale zoom bitmaps,
    /// sidebar thumbnails, figure thumbnails, reading view lightbox/figures, and queued drops).
    pub fn release_gpu_textures(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        self.cache_generation = self.cache_generation.wrapping_add(1);
        self.pending_pages.clear();
        self.thumb_queue.clear_generation();
        self.desired_render_pages.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.render_queue.clear();
        }
        let mut to_drop: Vec<Arc<RenderImage>> = std::mem::take(&mut self.pending_gpu_drops);
        to_drop.extend(self.rendered_pages.drain().map(|(_, img)| img));
        to_drop.extend(self.stale_page_cache.drain().map(|(_, img)| img));
        to_drop.extend(self.thumb_cache.drain().map(|(_, img)| img));
        to_drop.extend(self.figure_thumbs.drain().map(|(_, img)| img));
        for fig in self.reading_figures_cache.drain(..) {
            if let Some(img) = fig.image {
                to_drop.push(img);
            }
        }
        self.reading_figures_key = (0, 0, 0);
        if let Some(lb) = self.reading_lightbox.take() {
            if let Some(img) = lb.image {
                to_drop.push(img);
            }
        }
        *self.reading_cache.borrow_mut() = ReadingViewCache::default();

        let mut dropped_ptrs: HashSet<usize> = HashSet::with_capacity(to_drop.len());
        for img in to_drop {
            let ptr = Arc::as_ptr(&img) as usize;
            if dropped_ptrs.insert(ptr) {
                let _ = window.drop_image(img);
            }
        }
    }

    fn visible_raw_page_window(&self) -> (usize, usize) {
        let cur = self.raw_page_index(self.current_page);
        let (lo, hi) = self.visible_page_range;
        if lo == 0 && hi == 0 {
            (cur, cur)
        } else {
            (lo.min(cur), hi.max(cur))
        }
    }

    fn demote_rendered_pages_to_stale(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        let has_queued = !self.render_queue.is_empty();
        #[cfg(target_arch = "wasm32")]
        let has_queued = false;

        if !self.rendered_pages.is_empty() || !self.pending_pages.is_empty() || has_queued {
            self.cache_generation = self.cache_generation.wrapping_add(1);
            self.pending_pages.clear();
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.render_queue.clear();
            }
        }
        let app = self.appearance;
        let base_rot = self.rotation;
        let page_rotations = &self.page_rotations;
        demote_pages_for_zoom(
            &mut self.rendered_pages,
            &mut self.stale_page_cache,
            &mut self.pending_gpu_drops,
            app,
            |page| (base_rot + page_rotations.get(&page).copied().unwrap_or(0)) % 360,
        );
        self.trim_page_cache();
    }

    fn clear_page_bitmaps_for_visual_change(&mut self) {
        self.cache_generation = self.cache_generation.wrapping_add(1);
        self.pending_pages.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.render_queue.clear();
        }
        clear_pages_for_visual_change(
            &mut self.rendered_pages,
            &mut self.stale_page_cache,
            &mut self.pending_gpu_drops,
        );
    }

    fn on_appearance_changed(&mut self) {
        self.last_canvas_appearance = self.appearance;
        self.clear_page_bitmaps_for_visual_change();
        let app = self.appearance;
        let stale_thumbs: Vec<ThumbKey> = self
            .thumb_cache
            .keys()
            .copied()
            .filter(|k| k.appearance != app)
            .collect();
        for key in stale_thumbs {
            if let Some(img) = self.thumb_cache.remove(&key) {
                self.enqueue_gpu_drop(img);
            }
        }
        self.thumb_queue.clear_generation();
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn clear_all_caches_for_document_reload(&mut self) {
        self.clear_page_bitmaps_for_visual_change();
        if self.tile_doc_id != 0 {
            self.tile_cache.invalidate_doc(self.tile_doc_id);
        }
        self.desired_render_pages.clear();
        let thumbs: Vec<Arc<RenderImage>> = self.thumb_cache.drain().map(|(_, v)| v).collect();
        for img in thumbs {
            self.enqueue_gpu_drop(img);
        }
        self.thumb_queue.clear_generation();
        self.find_ui.index = find_results::FindIndex::default();
        self.last_canvas_scale_x100 = None;
        self.last_canvas_rotation = self.rotation;
        self.last_canvas_appearance = self.appearance;
    }

    /// Trim distant off-screen page bitmaps when switching away from a still-open PDF tab while
    /// keeping the currently visible spread (`visible_page_range ± 1`, up to
    /// `MAX_INACTIVE_WARM_PAGES`) warm so returning paints immediately with zero blank flash.
    pub fn trim_inactive_tab_caches(&mut self) {
        self.persist_session();
        let visible_window = self.visible_raw_page_window();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.render_queue.clear();
        }
        self.pending_pages.retain(|k| {
            page_distance_from_window(k.page, visible_window) <= INACTIVE_WARM_PAGE_RADIUS
        });
        self.thumb_queue.clear_generation();
        let app = self.appearance;
        let base_rot = self.rotation;
        let page_rotations = &self.page_rotations;
        trim_page_caches_with_limits(
            &mut self.rendered_pages,
            &mut self.stale_page_cache,
            &mut self.pending_gpu_drops,
            visible_window,
            None,
            app,
            |page| (base_rot + page_rotations.get(&page).copied().unwrap_or(0)) % 360,
            INACTIVE_WARM_PAGE_RADIUS,
            MAX_INACTIVE_WARM_PAGES,
        );
    }

    /// Release full-resolution rendered page bitmaps and clear in-flight page render tracking
    /// when this tab is closed or under memory pressure, keeping parsed document data,
    /// `ReadingViewCache`, thumbnails, outline, and annotations intact.
    pub fn evict_inactive_caches(&mut self) {
        self.persist_session();
        self.clear_page_bitmaps_for_visual_change();
        self.thumb_queue.clear_generation();
    }

    fn reset_all_elastic(&self) {
        self.pdf_elastic.reset();
        self.reading_elastic.reset();
    }

    pub fn set_reading_view(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.reading_view != on {
            self.clear_selection(cx);
            self.reset_all_elastic();
            self.close_popover(cx);
            self.reading_view = on;
            if on {
                let raw_page = self.raw_page_index(self.current_page);
                let y_frac = {
                    let page = self.page_bounds.borrow().get(&raw_page).copied();
                    let pane = *self.pane_bounds.borrow();
                    match (page, pane) {
                        (Some(page), Some(pane)) => {
                            let page_h = f32::from(page.size.height);
                            if page_h > 0.0 {
                                ((f32::from(pane.origin.y) - f32::from(page.origin.y)) / page_h)
                                    .clamp(0.0, 0.98)
                            } else {
                                0.0
                            }
                        }
                        _ => 0.0,
                    }
                };
                self.ensure_reading_figures();
                let already_ready = self.reading_cache.borrow().has_ready_model_for(
                    &self.title,
                    self.doc.as_deref(),
                    &self.reading_figures_cache,
                    self.doc_intel.links_by_page.as_slice(),
                );
                let mut model_ready_now = already_ready;
                if !already_ready
                    && let Some(doc) = self.doc.clone()
                {
                    if doc.is_demo || doc.page_count() <= 2 {
                        self.reading_cache.borrow_mut().ensure_model(
                            &self.title,
                            Some(&doc),
                            &self.reading_figures_cache,
                            self.doc_intel.links_by_page.as_slice(),
                        );
                        self.reading_tier_a_loading = false;
                        model_ready_now = true;
                    } else {
                        self.reading_tier_a_loading = true;
                        self.reading_tier_a_gen = self.reading_tier_a_gen.wrapping_add(1);
                        let build_gen = self.reading_tier_a_gen;
                        let doc_ptr = Arc::as_ptr(&doc) as usize;
                        let title = self.title.clone();
                        let figures = self.reading_figures_cache.clone();
                        let page_links = self.doc_intel.links_by_page.clone();
                        let layout_cache = self.reading_cache.borrow().layout_cache();
                        let pending_pos =
                            (!(raw_page == 0 && y_frac <= 0.02)).then_some((raw_page, y_frac));
                        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                            let prebuilt = cx
                                .background_executor()
                                .spawn(async move {
                                    build_reading_doc_model_off_thread(
                                        title,
                                        doc,
                                        figures,
                                        page_links,
                                        layout_cache,
                                    )
                                })
                                .await;
                            let _ = this.update(cx, |view, cx| {
                                if view.reading_tier_a_gen != build_gen {
                                    return;
                                }
                                view.reading_tier_a_loading = false;
                                if let Some(cur_doc) = view.doc.clone()
                                    && Arc::as_ptr(&cur_doc) as usize == doc_ptr
                                {
                                    view.ensure_reading_figures();
                                    view.reading_cache.borrow_mut().install_prebuilt_model(
                                        doc_ptr,
                                        &view.title,
                                        &cur_doc,
                                        &view.reading_figures_cache,
                                        view.doc_intel.links_by_page.as_slice(),
                                        prebuilt,
                                    );
                                    if view.reading_view {
                                        if let Some(pending_ev) = view.pending_evidence_jump.take() {
                                            view.apply_evidence_jump_loaded(pending_ev, cx);
                                        } else if let Some((rp, yf)) = pending_pos {
                                            let child_idx = view
                                                .reading_cache
                                                .borrow()
                                                .child_for_pdf_position(rp, yf);
                                            if let Some(child_idx) = child_idx
                                                && let Some(new_y) = request_reading_child_jump(
                                                    &view.reading_ref_bounds,
                                                    &view.reading_scroll,
                                                    child_idx,
                                                    false,
                                                )
                                            {
                                                view.last_scroll_y = new_y;
                                            }
                                        } else if view.find_highlights_shown()
                                            && let Some(m) =
                                                view.find_matches.get(view.active_match_idx)
                                            && let Some(target) =
                                                view.reading_cache.borrow().resolve_search_match(m)
                                            && let Some(new_y) = request_reading_child_jump_at(
                                                &view.reading_ref_bounds,
                                                &view.reading_scroll,
                                                target.child_index,
                                                target.intra_frac,
                                                false,
                                            )
                                        {
                                            view.last_scroll_y = new_y;
                                        }
                                    }
                                    view.sync_read_aloud_on_view_switch(cx);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                } else if already_ready {
                    self.reading_tier_a_loading = false;
                }
                if model_ready_now && !(raw_page == 0 && y_frac <= 0.02) {
                    let child_idx = self
                        .reading_cache
                        .borrow()
                        .child_for_pdf_position(raw_page, y_frac);
                    if let Some(child_idx) = child_idx
                        && let Some(new_y) = request_reading_child_jump(
                            &self.reading_ref_bounds,
                            &self.reading_scroll,
                            child_idx,
                            false,
                        )
                    {
                        self.last_scroll_y = new_y;
                    }
                }
            } else {
                self.reading_tier_a_loading = false;
                self.reading_tier_a_gen = self.reading_tier_a_gen.wrapping_add(1);
                let scroll_y = (-f32::from(self.reading_scroll.offset().y)).max(0.0);
                let target = self
                    .reading_cache
                    .borrow()
                    .pdf_position_for_scroll_y(scroll_y);
                if let Some((raw_page, y_top)) = target {
                    self.go_to_page_at(raw_page, (y_top - 0.06).clamp(0.0, 0.95), cx);
                }
            }
            self.sync_read_aloud_on_view_switch(cx);
            self.persist_session();
            cx.notify();
        }
    }

    fn matches_jump_target(&self, target_key: &str, st: &AppState) -> bool {
        if target_key == self.attachment_key {
            return true;
        }
        st.reader_tabs
            .iter()
            .find(|t| t.id == self.attachment_key)
            .is_some_and(|t| t.item_key == target_key)
    }

    /// Jump to resolved citation evidence in whichever view (page view or Reading View) is
    /// currently active, without switching views or opening the Find box.
    ///
    /// When the document is not yet loaded, the jump is queued on `AppState` and runs
    /// automatically once the document finishes loading.
    pub fn jump_to_evidence(
        &mut self,
        jump: crate::paper_markdown::ReaderJump,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.doc.is_none() {
            let pending = jump.to_pending(self.attachment_key.clone());
            self.pending_evidence_jump = Some(jump);
            self.state.update(cx, |st, _cx| {
                st.pending_reader_evidence_jump = Some(pending);
            });
            return false;
        }
        self.apply_evidence_jump_loaded(jump, cx)
    }

    fn apply_evidence_jump_loaded(
        &mut self,
        jump: crate::paper_markdown::ReaderJump,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(doc) = self.doc.clone() else {
            self.pending_evidence_jump = Some(jump);
            return false;
        };
        let count = self.page_count();
        if count == 0 {
            return false;
        }
        self.reset_all_elastic();
        let target_raw_page = jump
            .evidence
            .as_ref()
            .map(|e| e.page)
            .unwrap_or(jump.page)
            .min(doc.page_dims.len().saturating_sub(1));

        if self.reading_view {
            if self.reading_tier_a_loading {
                self.pending_evidence_jump = Some(jump);
                return true;
            }
            self.pending_scroll_target = None;
            self.current_page = self
                .display_page_for_raw(target_raw_page)
                .unwrap_or_else(|| target_raw_page.min(count - 1));
            self.sync_active_page_label(cx);

            self.ensure_reading_figures();
            self.reading_cache.borrow_mut().ensure_model(
                &self.title,
                Some(doc.as_ref()),
                &self.reading_figures_cache,
                self.doc_intel.links_by_page.as_slice(),
            );

            let mut target_child: Option<(usize, f32, Option<(usize, std::ops::Range<usize>)>)> =
                None;
            if let Some(ref ev) = jump.evidence {
                if let Some(ref fk) = ev.figure_key
                    && let Some(idx) = self.reading_cache.borrow().child_for_figure_key(fk)
                {
                    target_child = Some((idx, 0.0, None));
                }
                if target_child.is_none() && !ev.words.is_empty() {
                    let word_pairs: Vec<(u32, u32)> = ev
                        .words
                        .iter()
                        .map(|w| (w.page_index, w.word_index))
                        .collect();
                    if let Some(t) = self.reading_cache.borrow().word_span_for_refs(&word_pairs) {
                        target_child = Some((t.child_index, t.intra_frac, t.active_span));
                    }
                }
                if target_child.is_none() && !ev.quote.trim().is_empty() {
                    let snip = ev.quote.trim().to_owned();
                    let synthetic = SearchMatch {
                        page: target_raw_page,
                        rects: ev.rect.into_iter().collect(),
                        snippet_match: 0..snip.len(),
                        snippet: snip,
                        word_range: None,
                    };
                    if let Some(t) = self
                        .reading_cache
                        .borrow()
                        .resolve_search_match(&synthetic)
                    {
                        target_child = Some((t.child_index, t.intra_frac, t.active_span));
                    }
                }
                if target_child.is_none() {
                    let y_frac = ev.rect.map(|r| r.y).unwrap_or(0.0);
                    if let Some(idx) = self
                        .reading_cache
                        .borrow()
                        .child_for_pdf_position(target_raw_page, y_frac)
                    {
                        target_child = Some((idx, 0.0, None));
                    }
                }
            } else if let Some(idx) = self
                .reading_cache
                .borrow()
                .child_for_pdf_position(target_raw_page, 0.0)
            {
                target_child = Some((idx, 0.0, None));
            }

            if let Some((child_idx, intra_frac, active_span)) = target_child {
                if let Some(new_y) = request_reading_child_jump_at(
                    &self.reading_ref_bounds,
                    &self.reading_scroll,
                    child_idx,
                    intra_frac,
                    false,
                ) {
                    self.last_scroll_y = new_y;
                }
                self.evidence_reading_highlight = active_span;
                if self.evidence_reading_highlight.is_some() {
                    self.evidence_reading_highlight_gen =
                        self.evidence_reading_highlight_gen.wrapping_add(1);
                    let gen_at_start = self.evidence_reading_highlight_gen;
                    cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(3200))
                            .await;
                        let _ = this.update(cx, |view, cx| {
                            if view.evidence_reading_highlight_gen == gen_at_start
                                && view.evidence_reading_highlight.is_some()
                            {
                                view.evidence_reading_highlight = None;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            cx.notify();
            return true;
        }

        // Page view: scroll to passage/figure/table and flash amber jump highlight without Find box.
        let marks = jump
            .evidence
            .as_ref()
            .map(|ev| evidence_marks(&doc, ev, target_raw_page))
            .unwrap_or_default();
        let y_frac = marks
            .iter()
            .find(|(page, _)| *page == target_raw_page)
            .map_or(0.0, |(_, r)| (r.y - 0.16).clamp(0.0, 0.88));
        self.go_to_page_at(target_raw_page, y_frac, cx);
        self.jump_highlight = marks;
        if !self.jump_highlight.is_empty() {
            self.jump_highlight_gen = self.jump_highlight_gen.wrapping_add(1);
            let gen_at_start = self.jump_highlight_gen;
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(3200))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.jump_highlight_gen == gen_at_start && !view.jump_highlight.is_empty() {
                        view.jump_highlight.clear();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
        true
    }

    fn apply_pending_reader_jump(&mut self, cx: &mut Context<Self>) -> bool {
        if self.doc.is_none() {
            return false;
        }
        self.read_pending_passage(cx);
        let evidence_jump = self.state.update(cx, |st, _cx| {
            let matches = st
                .pending_reader_evidence_jump
                .as_ref()
                .is_some_and(|j| self.matches_jump_target(&j.key, st));
            if matches {
                st.pending_reader_evidence_jump.take()
            } else {
                None
            }
        });
        if let Some(pending) = evidence_jump {
            if pending.locator.is_some() {
                return self.jump_to_locator(pending, cx);
            }
            let jump = crate::paper_markdown::ReaderJump::from_pending(&pending, None);
            return self.apply_evidence_jump_loaded(jump, cx);
        }
        let jump = self.state.update(cx, |st, cx| {
            let matches = st
                .pending_reader_jump
                .as_ref()
                .is_some_and(|(key, _, _)| self.matches_jump_target(key, st));
            if matches {
                // The same place asked for again must count as a new jump.
                cx.notify();
                st.pending_reader_jump.take()
            } else {
                None
            }
        });
        let Some((_, page_idx, query_opt)) = jump else {
            return false;
        };

        self.reset_all_elastic();
        self.reading_view = false;
        let clamped_page = page_idx.min(self.page_count().saturating_sub(1));
        if let Some(q) = query_opt.filter(|s| !s.trim().is_empty()) {
            self.find_open = true;
            self.find_ui.results_open = true;
            self.find_input
                .update(cx, |inp, cx| inp.set_text(q.clone(), cx));
            self.sidebar_find_input
                .update(cx, |inp, cx| inp.set_text(q.clone(), cx));
            self.run_find(q, cx);
            if page_idx > 0 {
                if let Some((m_idx, m)) = self
                    .find_matches
                    .iter()
                    .enumerate()
                    .find(|(_, m)| m.page == clamped_page)
                {
                    self.active_match_idx = m_idx;
                    self.find_ui
                        .results_scroll
                        .scroll_to_item(m_idx, gpui::ScrollStrategy::Nearest);
                    let y_frac = m
                        .rects
                        .first()
                        .map(|r| (r.y - 0.18).clamp(0.0, 0.85))
                        .unwrap_or(0.0);
                    self.go_to_page_at(m.page, y_frac, cx);
                } else {
                    self.go_to_page(clamped_page, cx);
                }
            }
        } else {
            self.go_to_page(clamped_page, cx);
        }
        true
    }

    /// Go to the annotation a link asked for, and open its card.
    fn apply_pending_annotation(&mut self, cx: &mut Context<Self>) {
        if self.doc.is_none() {
            return;
        }
        let file = self.attachment_key.clone();
        let wanted = self.state.update(cx, |st, cx| {
            let wanted = st.extra.pending_reader_annotation.take_if(|(key, _)| *key == file);
            if wanted.is_some() {
                // The next link must count as a new one.
                cx.notify();
            }
            wanted
        });
        let Some((_, id)) = wanted else {
            return;
        };
        self.refresh_annotations(cx);
        let place = self
            .annotations
            .iter()
            .find(|a| a.id == id)
            .map(|a| (a.page_index, anchor_rect_for_annotation(a).y));
        let Some((page, y)) = place else {
            self.state.update(cx, |st, cx| {
                st.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastLinkAnnotMissing),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        };
        self.reading_view = false;
        self.go_to_page_at(page, (y - 0.18).clamp(0.0, 0.85), cx);
        self.select_annotation(Some(id), cx);
    }

    /// Show the sidebar tab a menu asked for (the item menu's "References…" opens the
    /// document on its References tab).
    fn apply_pending_sidebar_tab(&mut self, cx: &mut Context<Self>) {
        let wanted = self.state.update(cx, |st, _cx| {
            let hit = st
                .extra
                .pending_reader_sidebar
                .as_ref()
                .is_some_and(|(key, _)| *key == self.attachment_key);
            if hit {
                st.extra.pending_reader_sidebar.take()
            } else {
                None
            }
        });
        if let Some((_, id)) = wanted {
            if let Some(tab) = SidebarTab::from_id(&id) {
                self.sidebar_open = true;
                self.sidebar_tab = tab;
                cx.notify();
            }
        }
    }

    pub(crate) fn page_count(&self) -> usize {
        if !self.page_order.is_empty() {
            self.page_order.len()
        } else {
            self.doc.as_ref().map_or(0, |d| d.page_count())
        }
    }

    fn raw_page_index(&self, display_page: usize) -> usize {
        self.page_order
            .get(display_page)
            .copied()
            .unwrap_or(display_page)
    }

    fn display_page_for_raw(&self, raw_page: usize) -> Option<usize> {
        if self.page_order.is_empty() {
            Some(raw_page)
        } else {
            self.page_order.iter().position(|&p| p == raw_page)
        }
    }

    fn effective_page_rotation(&self, raw_page: usize) -> u16 {
        (self.rotation + self.page_rotations.get(&raw_page).copied().unwrap_or(0)) % 360
    }

    pub fn go_to_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.go_to_page_at(page, 0.0, cx);
    }

    fn go_to_page_at(&mut self, raw_or_display_page: usize, y_frac: f32, cx: &mut Context<Self>) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        self.reset_all_elastic();
        let target = self
            .display_page_for_raw(raw_or_display_page)
            .unwrap_or_else(|| raw_or_display_page.min(count - 1));
        let clamped_y = y_frac.clamp(0.0, 1.0);
        self.current_page = target;
        if self.reading_view {
            self.pending_scroll_target = None;
            let raw_page = self.raw_page_index(target);
            if !self.reading_tier_a_loading && self.doc.is_some() {
                self.ensure_reading_figures();
                self.reading_cache.borrow_mut().ensure_model(
                    &self.title,
                    self.doc.as_deref(),
                    &self.reading_figures_cache,
                    self.doc_intel.links_by_page.as_slice(),
                );
            }
            let child_idx = self
                .reading_cache
                .borrow()
                .child_for_pdf_position(raw_page, clamped_y);
            if let Some(child_idx) = child_idx
                && let Some(new_y) = request_reading_child_jump(
                    &self.reading_ref_bounds,
                    &self.reading_scroll,
                    child_idx,
                    false,
                )
            {
                self.last_scroll_y = new_y;
            }
        } else {
            self.pending_scroll_target = Some((target, clamped_y));
        }
        self.sync_active_page_label(cx);
        cx.notify();
    }

    fn go_to_display_page(&mut self, display_page: usize, cx: &mut Context<Self>) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        self.pdf_elastic.reset();
        let target = display_page.min(count - 1);
        self.current_page = target;
        self.pending_scroll_target = Some((target, 0.0));
        self.sync_active_page_label(cx);
        cx.notify();
    }

    fn step_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let starts = controls::unit_starts(self.page_count(), self.spread_mode);
        let Some(current) = starts.iter().rposition(|&page| page <= self.current_page) else {
            return;
        };
        let next = (current as isize + delta).clamp(0, starts.len().saturating_sub(1) as isize);
        self.note_scroll_activity(cx);
        self.go_to_display_page(starts[next as usize], cx);
    }


    fn set_scroll_mode(&mut self, mode: ScrollMode, cx: &mut Context<Self>) {
        if self.scroll_mode != mode {
            self.pdf_elastic.reset();
            self.scroll_mode = mode;
            self.pending_scroll_target = Some((self.current_page, 0.0));
            self.persist_session();
            cx.notify();
        }
    }


    fn zoom_by(&mut self, factor: f32, current_effective: f32, cx: &mut Context<Self>) {
        self.pdf_elastic.reset();
        // In Custom zoom `self.zoom` is what is on screen, and already includes steps taken since
        // the last frame (a fast wheel sends several); `current_effective` may lag behind it.
        let base = if self.zoom_mode == ZoomMode::Custom {
            self.zoom
        } else {
            current_effective
        };
        let next = (base * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let changed = self.zoom_mode != ZoomMode::Custom || (self.zoom - next).abs() > 1e-4;
        self.zoom_mode = ZoomMode::Custom;
        self.zoom = next;
        if changed {
            self.demote_rendered_pages_to_stale();
        }
        self.persist_session();
        cx.notify();
    }

    /// Zoom around `focus` (a window position) instead of the middle of the page view: the
    /// spot under it stays put. Call before [`Self::zoom_by`].
    fn zoom_around(&mut self, focus: Point<Pixels>) {
        self.zoom_focus = Some(focus);
    }

    /// The display page at the middle of the page view, from the last laid-out canvas.
    fn display_page_at_viewport_middle(&self) -> Option<usize> {
        let (_, geom) = self.pdf_layout_rc.as_ref()?;
        let horizontal = self.scroll_mode.is_horizontal();
        let offset = self.canvas_scroll.offset();
        let size = self.canvas_scroll.bounds().size;
        let (scroll_main, viewport_main) = if horizontal {
            (-f32::from(offset.x), f32::from(size.width))
        } else {
            (-f32::from(offset.y), f32::from(size.height))
        };
        let row = geom.row_at_probe(scroll_main.max(0.0) + viewport_main.max(0.0) / 2.0)?;
        geom.rows.get(row)?.first().copied()
    }

    /// Point `current_page` at the page near the top of the view for scroll offset `scroll_main`.
    /// The toolbar and the thumbnails are drawn before the page view, so when the page changes
    /// they get another frame to show it.
    fn sync_current_page_to_scroll(
        &mut self,
        geom: &crate::controls::CachedCanvasGeometry,
        scroll_main: f32,
    ) {
        let probe_main = scroll_main + 80.0;
        if let Some(row_idx) = geom.row_at_probe(probe_main)
            && let Some(&first_disp_page) = geom.rows.get(row_idx).and_then(|row| row.first())
            && first_disp_page != self.current_page
        {
            self.current_page = first_disp_page;
            self.redraw_after_render = true;
        }
    }

    fn current_page_label(&self) -> String {
        // `PdfDocumentData` does not yet expose `/PageLabels`; match the toolbar's 1-based readout.
        (self.current_page + 1).to_string()
    }

    fn sync_active_page_label(&mut self, cx: &mut Context<Self>) {
        if self.doc.is_none() || self.attachment_key.is_empty() {
            return;
        }
        let item_key = self.parent_item_key(cx);
        if item_key.is_empty() {
            return;
        }
        let label = self.current_page_label();
        if self
            .last_synced_page_label
            .as_ref()
            .is_some_and(|(k, l)| k == &item_key && l == &label)
        {
            return;
        }
        self.last_synced_page_label = Some((item_key.clone(), label.clone()));
        self.state.update(cx, |st, _| {
            st.set_reader_item_page_label(&item_key, &label);
        });
    }

    fn toggle_fit_mode(&mut self, cx: &mut Context<Self>) {
        self.pdf_elastic.reset();
        self.zoom_mode = match self.zoom_mode {
            ZoomMode::FitWidth => ZoomMode::FitPage,
            ZoomMode::FitPage | ZoomMode::Custom => ZoomMode::FitWidth,
        };
        if self.zoom_mode == ZoomMode::FitPage && !self.reading_view {
            // Fit Page is for seeing a whole page: show all of the one in the middle of the view.
            // (Other zoom changes keep the spot in the middle where it is.)
            if let Some(page) = self.display_page_at_viewport_middle() {
                self.current_page = page;
                self.pending_scroll_target = Some((page, 0.0));
                self.sync_active_page_label(cx);
            }
        }
        self.demote_rendered_pages_to_stale();
        self.persist_session();
        cx.notify();
    }

    fn cycle_zoom_readout(&mut self, cx: &mut Context<Self>) {
        self.pdf_elastic.reset();
        match self.zoom_mode {
            ZoomMode::FitWidth => {
                self.zoom_mode = ZoomMode::Custom;
                self.zoom = 1.0;
            }
            _ => {
                self.zoom_mode = ZoomMode::FitWidth;
            }
        }
        self.demote_rendered_pages_to_stale();
        self.persist_session();
        cx.notify();
    }

    fn cycle_appearance(&mut self, cx: &mut Context<Self>) {
        self.appearance = self.appearance.cycle();
        self.appearance_chosen = true;
        self.on_appearance_changed();
        self.persist_session();
        cx.notify();
    }

    fn set_spread_mode(&mut self, mode: SpreadMode, cx: &mut Context<Self>) {
        if self.spread_mode != mode {
            self.pdf_elastic.reset();
            self.spread_mode = mode;
            self.pending_scroll_target = Some((self.current_page, 0.0));
            self.persist_session();
            cx.notify();
        }
    }

    /// Open the Find field (or focus it when open). The last search comes back selected, so
    /// typing replaces it and Enter goes on through its matches.
    fn open_find(&mut self, cx: &mut Context<Self>) {
        self.find_open = true;
        self.needs_find_focus = true;
        self.find_ui.results_open = true;
        self.find_input
            .update(cx, |inp, cx| inp.select_all_text(cx));
        // Start reading pages past the first ones now, while the search is being typed.
        self.ensure_find_index(cx);
        cx.notify();
    }

    /// Close the Find field. Its highlights leave the pages with it.
    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.needs_find_focus = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn any_text_input_focused(&self, window: &Window, cx: &App) -> bool {
        // The app also passes on keys that were pressed beside the reader, such as in AI Chat.
        zn_ui_theme::is_typing(window)
            || [
            &self.find_input,
            &self.sidebar_find_input,
            &self.ref_filter_input,
            &self.selection_comment_input,
            &self.annot_comment_input,
            &self.annot_tag_input,
            &self.popup_comment_input,
            &self.pdf_password_input,
        ]
        .into_iter()
        .chain(self.page_box.as_ref().map(|page| &page.input))
        .any(|inp| inp.read(cx).focus_handle(cx).is_focused(window))
    }

    fn print_document(&mut self, cx: &mut Context<Self>) {
        let is_demo = self.doc.as_ref().is_some_and(|doc| doc.is_demo);
        let Some(command) = print_command(self.file_path.as_deref(), is_demo) else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        let result = std::process::Command::new(command.program)
            .args(&command.args)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string());
        #[cfg(target_arch = "wasm32")]
        let result: Result<(), String> = Err(zn_ui_theme::tr(
            zn_i18n::MsgId::ReaderPrintingBrowserUnavailable,
        )
        .to_string());
        self.state.update(cx, |state, cx| match result {
            Ok(()) => state.toast(command.description, None, ToastKind::Info, cx),
            Err(err) => state.toast(
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastPrintErr),
                Some(err),
                ToastKind::Info,
                cx,
            ),
        });
    }

    /// Focus this reader's root focus handle so keyboard shortcuts work immediately.
    pub fn focus_reader(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    fn lightbox_zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        if let Some(lb) = self.reading_lightbox.as_mut() {
            let base = lb.zoom.unwrap_or(1.0);
            lb.zoom = Some((base * factor).clamp(0.25, 6.0));
            cx.notify();
        }
    }

    fn lightbox_reset_zoom(&mut self, cx: &mut Context<Self>) {
        if let Some(lb) = self.reading_lightbox.as_mut() {
            lb.zoom = None;
            self.reading_lightbox_scroll
                .set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    fn reading_zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.reading_elastic.reset();
        let cur = self.reading_options.clamped_font_size();
        let next = (cur * factor).clamp(
            ReadingViewOptions::MIN_FONT_SIZE,
            ReadingViewOptions::MAX_FONT_SIZE,
        );
        if (next - self.reading_options.font_size).abs() > 1e-4 {
            self.reading_options.font_size = next;
            self.reading_font_size = next;
            self.persist_session();
            cx.notify();
        }
    }

    fn reading_reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.reading_elastic.reset();
        let default_sz = ReadingViewOptions::default().font_size;
        if (self.reading_options.font_size - default_sz).abs() > 1e-4 {
            self.reading_options.font_size = default_sz;
            self.reading_font_size = default_sz;
            self.persist_session();
            cx.notify();
        }
    }

    fn open_reading_table(
        &mut self,
        label: String,
        caption: String,
        page_index: usize,
        headers: Vec<(String, bool)>,
        rows: Vec<Vec<(String, bool)>>,
        cx: &mut Context<Self>,
    ) {
        let table = (headers.len() >= 2 && !rows.is_empty())
            .then_some(ReadingLightboxTable { headers, rows });
        let image = if table.is_none() {
            let want = canonical_figure_key(&label);
            self.doc_analysis
                .figures
                .iter()
                .find(|f| {
                    f.id.eq_ignore_ascii_case(&label)
                        || want.as_deref().is_some_and(|w| {
                            canonical_figure_key(&f.id).as_deref() == Some(w)
                                || format!("{} {}", f.kind.to_ascii_lowercase(), f.number) == w
                        })
                })
                .and_then(|f| self.figure_thumbs.get(&f.id).cloned())
        } else {
            None
        };
        self.close_popover(cx);
        self.reading_elastic.reset();
        self.reading_lightbox_scroll
            .set_offset(point(px(0.), px(0.)));
        self.reading_lightbox = Some(ReadingLightbox {
            label,
            caption,
            page_index,
            image,
            table,
            zoom: None,
        });
        cx.notify();
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.handle_window_key_down(ev, window, cx);
    }

    /// Handle a reader key event from either focused `on_key_down` or window-level forwarding.
    /// Returns `true` when the key was handled and propagation was stopped.
    pub fn handle_window_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pdf_password_required {
            return false;
        }
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;

        // Ctrl+F / Cmd+F (unless changed in Settings) always opens & focuses the PDF Find bar
        if self
            .state
            .read(cx)
            .shortcuts
            .matches("reader.find", &ev.keystroke)
        {
            cx.stop_propagation();
            self.open_find(cx);
            return true;
        }

        // F3 / Shift+F3 and Ctrl+G / Ctrl+Shift+G step through find matches, also from the find input
        let ctrl = mods.control || mods.platform;
        if key.eq_ignore_ascii_case("f3")
            || (!mods.alt
                && matches!(
                    controls::reader_key(key, ctrl, mods.shift, false),
                    Some(controls::ReaderKey::FindNext | controls::ReaderKey::FindPrevious)
                ))
        {
            cx.stop_propagation();
            if !self.find_open {
                self.open_find(cx);
            } else if mods.shift {
                self.step_find(-1, cx);
            } else {
                self.step_find(1, cx);
            }
            return true;
        }

        // If Find input is focused: Shift+Enter steps backward; never swallow normal typing!
        if self.find_input.read(cx).focus_handle(cx).is_focused(window)
            || self
                .sidebar_find_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            if key == "enter" && mods.shift {
                cx.stop_propagation();
                self.step_find(-1, cx);
                return true;
            }
            // Up / Down walk the list of matches, as in Preview.
            if (key == "up" || key == "down")
                && !(mods.shift || mods.control || mods.alt || mods.platform)
                && !self.find_matches.is_empty()
            {
                cx.stop_propagation();
                self.step_find(if key == "up" { -1 } else { 1 }, cx);
                return true;
            }
            return false;
        }

        // Never steal keys from any other focused text input
        if self.any_text_input_focused(window, cx) {
            return false;
        }

        if self.try_read_aloud_shortcut(&ev.keystroke, cx) {
            cx.stop_propagation();
            return true;
        }

        if key == "escape" {
            let handled = if self.pending_page_op.is_some() {
                self.pending_page_op = None;
                cx.notify();
                true
            } else if self.color_menu_open {
                self.color_menu_open = false;
                cx.notify();
                true
            } else if self.page_ops_menu_open {
                self.page_ops_menu_open = false;
                cx.notify();
                true
            } else if self.selected_annotation_id.is_some() {
                self.selected_annotation_id = None;
                self.popup_editing_comment = false;
                cx.notify();
                true
            } else if self.close_reading_lightbox(cx) {
                true
            } else if self.active_popover.is_some() {
                self.close_popover(cx);
                true
            } else if self.selection.is_some() {
                self.clear_selection(cx);
                true
            } else if self.find_open {
                self.close_find(window, cx);
                true
            } else if self.read_aloud_open() {
                self.close_read_aloud(cx);
                true
            } else {
                false
            };
            if handled {
                cx.stop_propagation();
            }
            return handled;
        }

        if self.try_nav_shortcut(key, mods, cx) || self.try_tool_key(&ev.keystroke, window, cx) {
            cx.stop_propagation();
            return true;
        }

        let action = controls::reader_key(key, ctrl, mods.shift, mods.alt).or_else(|| {
            if mods.alt {
                return None;
            }
            match ev.keystroke.key_char.as_deref() {
                Some("+") | Some("=") => Some(controls::ReaderKey::ZoomIn),
                Some("-") => Some(controls::ReaderKey::ZoomOut),
                Some("0") if ctrl => Some(controls::ReaderKey::FitWidth),
                _ => None,
            }
        });

        if let Some(action) = action {
            match action {
                controls::ReaderKey::ScrollPages(delta) => {
                    if self.reading_view {
                        self.scroll_reading_view_by_pages(delta, cx);
                    } else {
                        self.screen_in_page_view(delta, cx);
                    }
                }
                controls::ReaderKey::ScrollStep(delta) => {
                    if self.reading_view {
                        self.scroll_reading_view_by_step(delta, cx);
                    } else {
                        self.arrow_in_page_view(matches!(key, "left" | "right"), delta, cx);
                    }
                }
                controls::ReaderKey::StepPage(delta) => self.step_page(delta, cx),
                controls::ReaderKey::FirstRow => {
                    if self.reading_view {
                        self.scroll_reading_view_to_edge(false, cx);
                    } else {
                        self.go_to_display_page(0, cx);
                    }
                }
                controls::ReaderKey::LastRow => {
                    if self.reading_view {
                        self.scroll_reading_view_to_edge(true, cx);
                    } else {
                        let last = self.page_count().saturating_sub(1);
                        self.go_to_display_page(last, cx);
                    }
                }
                // Step from the zoom on screen: lightbox > Reading View > PDF canvas.
                controls::ReaderKey::ZoomIn => {
                    if self.reading_view && self.reading_lightbox.is_some() {
                        self.lightbox_zoom_by(1.2, cx);
                    } else if self.reading_view {
                        self.reading_zoom_by(1.15, cx);
                    } else {
                        self.zoom_by(1.15, self.last_effective_zoom, cx);
                    }
                }
                controls::ReaderKey::ZoomOut => {
                    if self.reading_view && self.reading_lightbox.is_some() {
                        self.lightbox_zoom_by(1.0 / 1.2, cx);
                    } else if self.reading_view {
                        self.reading_zoom_by(1.0 / 1.15, cx);
                    } else {
                        self.zoom_by(1.0 / 1.15, self.last_effective_zoom, cx);
                    }
                }
                controls::ReaderKey::FitWidth => {
                    if self.reading_view && self.reading_lightbox.is_some() {
                        self.lightbox_reset_zoom(cx);
                    } else if self.reading_view {
                        self.reading_reset_zoom(cx);
                    } else {
                        self.pdf_elastic.reset();
                        if self.zoom_mode != ZoomMode::FitWidth {
                            self.zoom_mode = ZoomMode::FitWidth;
                            self.demote_rendered_pages_to_stale();
                        }
                        self.persist_session();
                        cx.notify();
                    }
                }
                // Handled above, also while the find input has the keyboard.
                controls::ReaderKey::FindNext | controls::ReaderKey::FindPrevious => {}
                controls::ReaderKey::RotateDoc(turns) => self.rotate_view(turns, cx),
                controls::ReaderKey::RotatePage(turns) => self.rotate_current_page(turns, cx),
                controls::ReaderKey::Print => self.print_document(cx),
                controls::ReaderKey::Copy => {
                    // Ctrl+Shift+C belongs to Copy Bibliography.
                    if mods.shift || !self.has_text_to_copy() {
                        return false;
                    }
                    self.copy_selection_text(cx);
                }
            }
            cx.stop_propagation();
            return true;
        }
        false
    }

    fn scroll_reading_view_by(&mut self, delta_y: f32, cx: &mut Context<Self>) {
        self.reading_elastic.reset();
        crate::reading_view::clear_pending_reading_jump(&self.reading_ref_bounds);
        let off = self.reading_scroll.offset();
        let cur_y = (-f32::from(off.y)).max(0.0);
        let max_y = f32::from(self.reading_scroll.max_offset().y).max(0.0);
        let next_y = (cur_y + delta_y).clamp(0.0, max_y);
        self.last_scroll_y = next_y;
        self.reading_scroll.set_offset(point(off.x, px(-next_y)));
        cx.notify();
    }

    fn scroll_reading_view_by_pages(&mut self, delta: isize, cx: &mut Context<Self>) {
        let vp_h = f32::from(self.reading_scroll.bounds().size.height);
        let page_step = if vp_h > 1.0 {
            (vp_h * 0.90).max(120.0)
        } else {
            540.0
        };
        self.scroll_reading_view_by(delta as f32 * page_step, cx);
    }

    fn scroll_reading_view_by_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let line_h = (self.reading_options.clamped_font_size() * 1.68).round();
        let step = (line_h * 3.0).max(80.0);
        self.scroll_reading_view_by(delta as f32 * step, cx);
    }

    fn scroll_reading_view_to_edge(&mut self, to_bottom: bool, cx: &mut Context<Self>) {
        self.reading_elastic.reset();
        crate::reading_view::clear_pending_reading_jump(&self.reading_ref_bounds);
        let off = self.reading_scroll.offset();
        let target_y = if to_bottom {
            f32::from(self.reading_scroll.max_offset().y).max(0.0)
        } else {
            0.0
        };
        self.last_scroll_y = target_y;
        self.reading_scroll.set_offset(point(off.x, px(-target_y)));
        cx.notify();
    }

    fn ensure_reading_figures(&mut self) {
        let mut h = DefaultHasher::new();
        self.doc_analysis.figures.len().hash(&mut h);
        let mut loaded_count = 0usize;
        for f in &self.doc_analysis.figures {
            f.id.hash(&mut h);
            f.kind.hash(&mut h);
            f.number.hash(&mut h);
            f.page_index.hash(&mut h);
            f.caption.hash(&mut h);
            let ptr = self.figure_thumbs.get(&f.id).map_or(0usize, |img| {
                loaded_count += 1;
                Arc::as_ptr(img) as usize
            });
            ptr.hash(&mut h);
        }
        let key = (self.doc_analysis.figures.len(), loaded_count, h.finish());
        if self.reading_figures_key == key && self.reading_figures_cache.len() == key.0 {
            return;
        }
        self.reading_figures_cache = self
            .doc_analysis
            .figures
            .iter()
            .map(|f| ReadingFigureAsset {
                label: f.id.clone(),
                kind: f.kind.clone(),
                number: f.number,
                page_index: f.page_index,
                caption: f.caption.clone(),
                image: self.figure_thumbs.get(&f.id).cloned(),
            })
            .collect();
        self.reading_figures_key = key;
    }

    /// Call on every scroll event: closes an unpinned hover card and suppresses new ones until
    /// the cooldown after the last scroll event has passed.
    pub(crate) fn note_scroll_activity(&mut self, cx: &mut Context<Self>) {
        let scroll_gen = self.hover_guard.begin_scroll();
        if self.active_popover.is_some() && !self.popover_pinned {
            self.active_popover = None;
            self.popover_key = None;
            self.popover_hit_hovered = false;
            self.popover_card_hovered = false;
            self.reading_popover_anchor = None;
            self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
            cx.notify();
        }
        // Replacing the stored Task cancels the previous cooldown timer immediately, keeping at
        // most one live timer while still expiring at the exact last_scroll + SCROLL_COOLDOWN.
        self.scroll_cooldown_task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(hover_guard::SCROLL_COOLDOWN)
                    .await;
                let _ = this.update(cx, |view, _| {
                    view.hover_guard.finish_scroll(scroll_gen);
                });
            },
        ));
    }

    /// Open the hover card for `key` once the cursor has rested on its target for the dwell.
    /// Does nothing while scrolling or dragging a text selection.
    pub(crate) fn schedule_hover_popover(
        &mut self,
        key: String,
        popover: ActiveReaderPopover,
        reading_anchor: Option<(f32, f32)>,
        cx: &mut Context<Self>,
    ) {
        if self.hover_guard.is_scroll_suppressed() {
            return;
        }
        if self.selection.as_ref().is_some_and(|s| s.dragging) {
            return;
        }
        if self.popover_pinned && self.popover_key.as_deref() != Some(key.as_str()) {
            return;
        }
        if self.active_popover.is_some() && self.popover_key.as_deref() == Some(key.as_str()) {
            self.popover_hit_hovered = true;
            self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
            if let Some(a) = reading_anchor {
                self.reading_popover_anchor = Some(a);
            }
            cx.notify();
            return;
        }
        if self.hover_guard.pending_key() == Some(key.as_str()) {
            // A dwell for this target is already running; a repeated hover must not restart it.
            self.popover_hit_hovered = true;
            return;
        }
        let Some(dwell_gen) = self.hover_guard.begin_hover(key.clone()) else {
            return;
        };
        self.popover_hit_hovered = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(hover_guard::HOVER_DWELL)
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.hover_guard.should_commit_hover(dwell_gen)
                    && view.popover_hit_hovered
                    && !view.selection.as_ref().is_some_and(|s| s.dragging)
                    && !(view.popover_pinned && view.popover_key.as_deref() != Some(key.as_str()))
                {
                    if let Some(a) = reading_anchor {
                        view.reading_popover_anchor = Some(a);
                    }
                    view.open_hover_popover(key, popover, cx);
                }
            });
        })
        .detach();
    }

    /// Drop a hover card that is still waiting for its dwell (the cursor left its target).
    pub(crate) fn cancel_pending_hover(&mut self) {
        self.hover_guard.cancel_hover();
    }

    fn open_hover_popover(
        &mut self,
        key: String,
        popover: ActiveReaderPopover,
        cx: &mut Context<Self>,
    ) {
        if self.hover_guard.is_scroll_suppressed() {
            return;
        }
        self.hover_guard.cancel_hover();
        self.popover_hit_hovered = true;
        self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
        if self.popover_pinned && self.popover_key.as_deref() != Some(key.as_str()) {
            return;
        }
        self.popover_key = Some(key);
        self.active_popover = Some(popover);
        cx.notify();
    }

    fn pin_popover(
        &mut self,
        key: String,
        popover: ActiveReaderPopover,
        cx: &mut Context<Self>,
    ) {
        self.keep_popup_comment(cx);
        self.hover_guard.cancel_hover();
        self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
        self.selected_annotation_id = None;
        self.popup_editing_comment = false;
        self.popover_key = Some(key);
        self.popover_pinned = true;
        self.active_popover = Some(popover);
        cx.notify();
    }

    fn close_popover(&mut self, cx: &mut Context<Self>) {
        self.hover_guard.cancel_hover();
        self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
        self.active_popover = None;
        self.popover_pinned = false;
        self.popover_key = None;
        self.popover_hit_hovered = false;
        self.popover_card_hovered = false;
        cx.notify();
    }

    fn schedule_unpinned_popover_hide(&mut self, cx: &mut Context<Self>) {
        if self.popover_pinned {
            return;
        }
        self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
        let hide_gen = self.popover_hide_gen;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                // Long enough to move the mouse across the gap onto the card's buttons.
                .timer(std::time::Duration::from_millis(450))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.popover_hide_gen == hide_gen
                    && !view.popover_pinned
                    && !view.popover_hit_hovered
                    && !view.popover_card_hovered
                {
                    view.active_popover = None;
                    view.popover_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Open the pinned card for an internal link on `page_index` that points to (`target_page`,
    /// `target_y`): the target page alone at first, scrolled to the destination. The page comes
    /// from the reader's own page cache, rendered at `render_scale` if it is not there yet.
    ///
    /// Triggered on right-click in both PDF view and Reading View; stays open until explicitly
    /// dismissed via Escape, Close (`×`), or clicking outside the card.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_internal_link_card(
        &mut self,
        key: String,
        page_index: usize,
        anchor_rect: NormalizedRect,
        target_page: usize,
        target_y: Option<f32>,
        render_scale: f32,
        cx: &mut Context<Self>,
    ) {
        if self.popover_key.as_deref() == Some(key.as_str())
            && matches!(self.active_popover, Some(ActiveReaderPopover::InternalLink { .. }))
        {
            self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
            self.popover_pinned = true;
            cx.notify();
            return;
        }
        let Some(doc) = self.doc.clone() else {
            return;
        };
        if target_page >= doc.page_count() {
            return;
        }
        let words = doc.words(target_page);
        let region = link_preview_region(words, target_y);
        let upright = self.effective_page_rotation(target_page).is_multiple_of(360);
        self.link_card_scroll.set_offset(point(px(0.), px(0.)));
        self.link_card_scroll_to = Some(if upright { region.y } else { 0.0 });
        self.link_card_render_scale = render_scale;
        let popover = ActiveReaderPopover::InternalLink {
            page_index,
            anchor_rect,
            target_page,
            target_y,
            region,
            first_page: target_page,
            last_page: target_page,
        };
        self.pin_popover(key, popover, cx);
        self.ensure_page_rendered(target_page, render_scale, cx);
    }

    /// Follow a PDF link on left-click: close any open preview card, then either jump to the
    /// internal destination (recording Back/Forward history) or open the external URL.
    fn follow_pdf_link(
        &mut self,
        target_page: Option<usize>,
        target_y: Option<f32>,
        url: &str,
        cx: &mut Context<Self>,
    ) {
        self.close_popover(cx);
        if let Some(pg) = target_page {
            let y = target_y.map_or(0.0, |v| (v - 0.02).clamp(0.0, 1.0));
            self.jump_to_page_at(pg, y, cx);
            self.persist_session();
        } else {
            self.open_external_url(url, cx);
        }
    }

    /// Lay out an open internal-link card, trigger rendering for its visible page(s) in the
    /// shared page cache, and scroll its window to the destination on its first frame.
    /// Used by both PDF view and Reading View.
    pub(super) fn prepare_internal_link_card(
        &mut self,
        eff_zoom: f32,
        pane_w: f32,
        pane_h: f32,
        render_scale: f32,
        cx: &mut Context<Self>,
    ) -> Option<LinkCardLayout> {
        let layout = self.link_card_layout(eff_zoom, pane_w, pane_h)?;
        if let Some((first, last)) = self.link_card_page_range() {
            self.link_card_px_per_pt = layout.px_per_pt;
            self.link_card_render_scale = render_scale;
            for page in first..=last {
                self.ensure_page_rendered(page, render_scale, cx);
            }
            if let (Some(frac), Some(ActiveReaderPopover::InternalLink { target_page, .. })) =
                (self.link_card_scroll_to.take(), self.active_popover.as_ref())
            {
                let target = *target_page;
                let above: f32 = (first..target)
                    .map(|p| self.link_card_page_height(p, layout.px_per_pt) + LINK_CARD_PAGE_GAP)
                    .sum::<f32>()
                    + if first > 0 && first == target {
                        LINK_CARD_MORE_ROW_HEIGHT
                    } else {
                        0.0
                    };
                let y = above + frac * self.link_card_page_height(target, layout.px_per_pt);
                self.link_card_scroll.set_offset(point(px(0.), px(-y)));
            }
        }
        Some(layout)
    }

    /// Build the `InternalLinkCard` view model from the open popover and computed `layout`.
    pub(super) fn build_internal_link_card<'a>(
        &self,
        layout: LinkCardLayout,
        render_scale: f32,
        section: Option<&'a str>,
    ) -> Option<InternalLinkCard<'a>> {
        let Some(ActiveReaderPopover::InternalLink {
            target_page,
            target_y,
            first_page,
            last_page,
            ..
        }) = self.active_popover.as_ref()
        else {
            return None;
        };
        let total_raw_pages = self.doc.as_deref().map_or(0, PdfDocumentData::page_count);
        let pages = (*first_page..=*last_page)
            .map(|p| {
                let rot = self.effective_page_rotation(p);
                let (pw, ph) = self
                    .doc
                    .as_deref()
                    .map_or((612.0, 792.0), |d| d.rotated_dims(p, rot));
                let image = self.cached_page(p, render_scale).or_else(|| {
                    self.thumb_cache
                        .get(&ThumbKey {
                            page: p,
                            rotation: rot,
                            appearance: self.appearance,
                        })
                        .cloned()
                });
                LinkCardPage {
                    page: p,
                    width: pw * layout.px_per_pt,
                    height: ph * layout.px_per_pt,
                    image,
                }
            })
            .collect();
        Some(InternalLinkCard {
            target_page: *target_page,
            target_y: *target_y,
            section,
            pages,
            has_previous: *first_page == *target_page && *target_page > 0,
            has_next: *last_page == *target_page && *target_page + 1 < total_raw_pages,
            window_w: layout.window_w,
            window_h: layout.window_h,
            crop_x: layout.crop_x,
            marker_y: target_y.filter(|_| layout.upright),
            scroll: self.link_card_scroll.clone(),
        })
    }

    /// Pages `(first, last)` the open internal-link card shows, if one is open.
    fn link_card_page_range(&self) -> Option<(usize, usize)> {
        match self.active_popover.as_ref()? {
            ActiveReaderPopover::InternalLink {
                first_page,
                last_page,
                ..
            } => Some((*first_page, *last_page)),
            _ => None,
        }
    }

    /// Height in CSS px of `page` drawn in the link card at `px_per_pt`.
    fn link_card_page_height(&self, page: usize, px_per_pt: f32) -> f32 {
        let rot = self.effective_page_rotation(page);
        self.doc
            .as_deref()
            .map_or(792.0, |d| d.rotated_dims(page, rot).1)
            * px_per_pt
    }

    /// Add the page before or after the target page to the open internal-link card (one each
    /// way at most, enough for a statement that a page break cuts), rendering it on demand.
    /// Adding the page before keeps the window on what it showed.
    fn show_adjacent_link_page(&mut self, previous: bool, cx: &mut Context<Self>) {
        let Some(ActiveReaderPopover::InternalLink {
            target_page,
            first_page,
            last_page,
            ..
        }) = self.active_popover.clone()
        else {
            return;
        };
        let count = self.doc.as_deref().map_or(0, PdfDocumentData::page_count);
        let new_page = if previous {
            (first_page == target_page && target_page > 0).then(|| target_page - 1)
        } else {
            (last_page == target_page && target_page + 1 < count).then_some(target_page + 1)
        };
        let Some(new_page) = new_page else {
            return;
        };
        if previous {
            // The new page and its gap appear above, and the "Show page" row that was there goes
            // (a card adds at most one page each way).
            let added = self.link_card_page_height(new_page, self.link_card_px_per_pt)
                + LINK_CARD_PAGE_GAP
                - LINK_CARD_MORE_ROW_HEIGHT;
            let offset = self.link_card_scroll.offset();
            self.link_card_scroll
                .set_offset(point(offset.x, offset.y - px(added)));
        }
        if let Some(ActiveReaderPopover::InternalLink {
            first_page,
            last_page,
            ..
        }) = self.active_popover.as_mut()
        {
            if previous {
                *first_page = new_page;
            } else {
                *last_page = new_page;
            }
        }
        self.ensure_page_rendered(new_page, self.link_card_render_scale, cx);
        cx.notify();
    }

    /// Layout of the open internal-link card at zoom `eff_zoom` in a `pane_w` x `pane_h` pane.
    fn link_card_layout(&self, eff_zoom: f32, pane_w: f32, pane_h: f32) -> Option<LinkCardLayout> {
        let Some(ActiveReaderPopover::InternalLink {
            target_page,
            region,
            ..
        }) = self.active_popover.as_ref()
        else {
            return None;
        };
        let doc = self.doc.as_deref()?;
        let rot = self.effective_page_rotation(*target_page);
        let upright = rot.is_multiple_of(360);
        let (pw, ph) = doc.rotated_dims(*target_page, rot);
        let shown = if upright {
            *region
        } else {
            NormalizedRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: region.h,
            }
        };
        let (card_w, card_h, window_w, window_h) = internal_link_card_size(
            shown,
            pw,
            ph,
            eff_zoom * CSS_PER_PT,
            (pane_w - 16.0).max(200.0),
            (pane_h * 0.42).max(180.0),
        );
        Some(LinkCardLayout {
            px_per_pt: window_w / (shown.w * pw).max(1.0),
            card_w,
            card_h,
            window_w,
            window_h,
            crop_x: shown.x,
            upright,
        })
    }

    fn request_page_op(&mut self, op: PageOpConfirm, cx: &mut Context<Self>) {
        if self.refuse_pdf_only_action(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderActionChangingPages).as_ref(),
            cx,
        ) {
            return;
        }
        if self.refuse_while_writing(cx) {
            return;
        }
        if self.recognising() {
            // The pages being read would move under the run.
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastOcrBusy),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        if self.file_path.is_none() || self.doc.as_ref().is_none_or(|d| d.is_demo) {
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastDocReadOnly),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        if matches!(op, PageOpConfirm::Delete) && self.page_order.len() <= 1 {
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastCannotDeleteLastPage),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastCannotDeleteLastPageDesc).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        self.pending_page_op = Some(op);
        cx.notify();
    }

    /// Say so and return `true` while the PDF file is still being written.
    fn refuse_while_writing(&mut self, cx: &mut Context<Self>) -> bool {
        if self.file_write_busy {
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastPdfStillSaving),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
        }
        self.file_write_busy
    }

    fn rotate_current_page(&mut self, delta_deg: i16, cx: &mut Context<Self>) {
        self.request_page_op(
            PageOpConfirm::Rotate {
                turns: (delta_deg / 90) as i16,
            },
            cx,
        );
    }

    fn delete_current_page(&mut self, cx: &mut Context<Self>) {
        self.request_page_op(PageOpConfirm::Delete, cx);
    }

    fn confirm_page_op(&mut self, cx: &mut Context<Self>) {
        if self.file_write_busy {
            return;
        }
        let Some(op) = self.pending_page_op.take() else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (Some(path), Some(doc)) = (self.file_path.clone(), self.doc.as_ref()) else {
                return;
            };
            let password = doc.password();
            let title = self.title.clone();
            let raw_page = self.raw_page_index(self.current_page);
            self.file_write_busy = true;
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        // The file as it is now: annotations may have been saved into it
                        // since it was opened.
                        let bytes = std::fs::read(&path)
                            .map_err(|err| format!("Could not read PDF file: {err}"))?;
                        let (updated, mapping) = match op {
                            PageOpConfirm::Rotate { turns } => (
                                rotate_pages_in_pdf(&bytes, &[raw_page], turns as i32)?,
                                Vec::new(),
                            ),
                            PageOpConfirm::Delete => delete_pages_in_pdf(&bytes, &[raw_page])?,
                        };
                        let swap = controls::FileSwap::replace(&path, &updated)
                            .map_err(|err| err.to_string())?;
                        match PdfDocumentData::try_load(Some(&path), &title, password.as_deref()) {
                            Ok(reloaded) => {
                                swap.finish();
                                let spaces = reloaded.page_spaces();
                                Ok::<_, String>((Arc::new(reloaded), mapping, spaces))
                            }
                            Err(err) => {
                                swap.roll_back().map_err(|restore| {
                                    format!("{err} The original could not be restored: {restore}")
                                })?;
                                Err(err.to_string())
                            }
                        }
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.file_write_busy = false;
                    match result {
                        Ok((doc, mapping, spaces)) => {
                            if !mapping.is_empty() {
                                view.current_page = mapping
                                    .get(raw_page)
                                    .and_then(|page| *page)
                                    .unwrap_or_else(|| raw_page.saturating_sub(1));
                            }
                            view.page_order = (0..doc.page_count()).collect();
                            view.page_rotations.clear();
                            view.current_page = view.current_page.min(view.page_order.len().saturating_sub(1));
                            view.clear_selection(cx);
                            view.doc = Some(doc);
                            view.doc_generation = view.doc_generation.wrapping_add(1);
                            view.refresh_tile_doc_registration();
                            view.clear_all_caches_for_document_reload();
                            view.annotation_store
                                .repage(&mapping, spaces, &mut view.annotations);
                            view.save_annotations(cx);
                            view.sync_active_page_label(cx);
                            if !view.find_query.trim().is_empty() {
                                let q = view.find_query.clone();
                                view.run_find(q, cx);
                            }
                            view.pending_scroll_target = Some((view.current_page, 0.0));
                            view.persist_session();
                            view.look_for_scanned_pages(cx);
                            view.state.update(cx, |state, cx| {
                                state.toast(
                                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastUpdatedPdf),
                                    None,
                                    ToastKind::Success,
                                    cx,
                                );
                            });
                        }
                        Err(err) => {
                            view.state.update(cx, |state, cx| {
                                state.toast(
                                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastUpdatePdfErr),
                                    Some(err),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = op;
            self.file_write_busy = false;
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastPdfEditUnavailableWeb),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
        }
    }

    fn extract_current_page(&mut self, cx: &mut Context<Self>) {
        if self.refuse_pdf_only_action(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderActionExtractingPage).as_ref(),
            cx,
        ) {
            return;
        }
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let raw_page = self.raw_page_index(self.current_page);
        let rot = self.effective_page_rotation(raw_page);
        let path_opt = self.file_path.clone();
        let title = self.title.clone();
        let disp_num = self.current_page + 1;

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    extract_page_to_file(&doc, path_opt.as_deref(), &title, raw_page, rot)
                })
                .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(out_path) => {
                    view.state.update(cx, |s, cx| {
                        s.toast(
                            zn_ui_theme::tf(
                                zn_i18n::MsgId::ReaderToastExtractedPage,
                                &[("page", zn_i18n::Arg::Int(disp_num as i64))],
                            ),
                            Some(out_path.display().to_string()),
                            ToastKind::Success,
                            cx,
                        );
                    });
                }
                Err(e) => {
                    view.state.update(cx, |s, cx| {
                        s.toast(
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastExtractPageErr),
                            Some(e.to_string()),
                            ToastKind::Error,
                            cx,
                        );
                    });
                }
            });
        })
        .detach();
    }

    fn save_popup_annotation_comment(&mut self, ann_id: String, cx: &mut Context<Self>) {
        let new_comment = self.popup_comment_input.read(cx).text().trim().to_owned();
        self.edit_annotation(&ann_id, "Edit annotation comment", cx, |annotation| {
            annotation.comment = new_comment;
        });
        self.popup_editing_comment = false;
        cx.notify();
    }

    fn export_area_annotation_png(&mut self, ann_id: String, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ann_id;
            self.state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastPngUnavailableWeb),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastPngUnavailableWebDesc).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(doc) = self.doc.clone() else {
                return;
            };
            let Some(ann) = self.annotations.iter().find(|a| a.id == ann_id).cloned() else {
                return;
            };
            let Some(rect) = ann.rects.first().copied().and_then(sanitize_overlay_rect) else {
                return;
            };
            let page_idx = ann.page_index;
            if page_idx >= doc.page_count() {
                return;
            }
            let out_dir = self
                .file_path
                .as_deref()
                .filter(|_| !doc.is_demo)
                .and_then(|p| std::path::Path::new(p).parent().map(std::path::Path::to_path_buf))
                .unwrap_or_else(std::env::temp_dir);
            let out_path = out_dir.join(default_area_export_filename(page_idx, &ann_id));
            let bytes = Arc::clone(&doc.bytes);

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let (w, h, bgra) = rasterize_page_bgra(
                            &bytes,
                            page_idx,
                            2.0,
                            0,
                            PageAppearance::Normal,
                        )
                        .ok_or_else(|| anyhow::anyhow!("could not render page for image export"))?;
                        export_area_crop_png(&bgra, w, h, rect, &out_path)?;
                        Ok::<_, anyhow::Error>(out_path)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| match res {
                    Ok(path) => {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastExportedPng),
                                Some(path.display().to_string()),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Err(e) => {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastExportPngErr),
                                Some(e.to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                });
            })
            .detach();
        }
    }

    fn handle_annotation_popup_action(
        &mut self,
        action: AnnotationPopupAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            AnnotationPopupAction::Close => {
                self.keep_popup_comment(cx);
                self.selected_annotation_id = None;
                self.popup_editing_comment = false;
                cx.notify();
            }
            AnnotationPopupAction::SetColor { id, color } => {
                self.edit_annotation(&id, "Change annotation color", cx, |annotation| {
                    annotation.color = color;
                });
                cx.notify();
            }
            AnnotationPopupAction::StartEditComment(id) => {
                if self.refuse_locked_annotations(cx) {
                    return;
                }
                let existing = self
                    .annotations
                    .iter()
                    .find(|a| a.id == id)
                    .map(|a| a.comment.clone())
                    .unwrap_or_default();
                self.popup_editing_comment = true;
                self.needs_popup_comment_focus = true;
                self.popup_comment_input
                    .update(cx, |inp, cx| inp.set_text(existing, cx));
                cx.notify();
            }
            AnnotationPopupAction::SaveComment(id) => {
                self.save_popup_annotation_comment(id, cx);
            }
            AnnotationPopupAction::CancelEditComment => {
                self.popup_editing_comment = false;
                cx.notify();
            }
            AnnotationPopupAction::AddTag { id, tag } => {
                self.add_annotation_tag(id, tag, cx);
            }
            AnnotationPopupAction::RemoveTag { id, tag } => {
                self.remove_annotation_tag(id, tag, cx);
            }
            AnnotationPopupAction::ExportAreaPng(id) => {
                self.export_area_annotation_png(id, cx);
            }
            AnnotationPopupAction::AskAi(id) => {
                self.ask_ai_from_annotation(&id, cx);
                self.selected_annotation_id = None;
                cx.notify();
            }
            AnnotationPopupAction::CopyLink(id) => {
                // A new annotation may still be on its way to the library.
                self.annotation_store
                    .flush(&self.state, &self.attachment_key, cx);
                let file = self.attachment_key.clone();
                self.state
                    .update(cx, |st, cx| st.copy_annotation_link(&file, &id, cx));
            }
            AnnotationPopupAction::Delete(id) => {
                if self.selected_annotation_id.as_deref() == Some(id.as_str()) {
                    self.selected_annotation_id = None;
                    self.popup_editing_comment = false;
                }
                self.delete_annotation(id, cx);
            }
        }
    }

    fn toggle_tool(&mut self, tool: AnnotationTool, cx: &mut Context<Self>) {
        if self.active_tool == Some(tool) {
            self.active_tool = None;
        } else {
            self.active_tool = Some(tool);
        }
        cx.notify();
    }

    fn cycle_tool_color(&mut self, cx: &mut Context<Self>) {
        self.tool_color_idx = (self.tool_color_idx + 1) % ZOTERO_COLORS.len();
        cx.notify();
    }

    /// The colors to choose from, under the toolbar's color button (opened with a right click).
    fn render_color_menu(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let mut menu = div()
            .occlude()
            .flex()
            .flex_col()
            .w(px(132.))
            .p(px(4.))
            .gap(px(1.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.color_menu_open = false;
                cx.notify();
            }));
        for (idx, (name, hex)) in ZOTERO_COLORS.iter().enumerate() {
            let is_active = self.tool_color_idx == idx;
            menu = menu.child(
                div()
                    .id(SharedString::from(format!("reader-tool-color-{name}")))
                    .debug_selector(move || format!("reader-tool-color-{name}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .when(is_active, |d| d.bg(theme.primary_soft))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.tool_color_idx = idx;
                        this.color_menu_open = false;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(12.))
                            .rounded_full()
                            .bg(parse_hex_color(hex).unwrap_or(theme.amber))
                            .border_1()
                            .border_color(with_alpha(theme.foreground, 0.25)),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.foreground)
                            .child(*name),
                    ),
            );
        }
        // The button around this menu must not take its presses.
        div()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(menu)
    }

    /// Selects an annotation and opens its card; `None` closes the card. An area has no text to
    /// show, so its card opens ready for a comment.
    fn select_annotation(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.keep_popup_comment(cx);
        self.close_popover(cx);
        self.selection = None;
        self.clear_plugin_pdf_selection(cx);
        self.selection_comment_open = false;
        self.popup_editing_comment = false;
        let is_area = id.as_ref().is_some_and(|id| {
            self.annotations
                .iter()
                .any(|a| a.id == *id && is_area_annotation(&a.annotation_type))
        });
        self.selected_annotation_id = id.clone();
        if let Some(id) = id
            && is_area
            && self.annotations_lock.is_none()
        {
            self.handle_annotation_popup_action(AnnotationPopupAction::StartEditComment(id), cx);
        }
        cx.notify();
    }

    /// Saves the comment typed in the annotation card before the card closes. Only Escape and
    /// Cancel drop it.
    fn keep_popup_comment(&mut self, cx: &mut App) {
        if !self.popup_editing_comment {
            return;
        }
        let Some(id) = self.selected_annotation_id.clone() else {
            return;
        };
        let typed = self.popup_comment_input.read(cx).text().trim().to_owned();
        let changed = self
            .annotations
            .iter()
            .any(|a| a.id == id && a.comment.trim() != typed);
        if changed {
            self.edit_annotation(&id, "Edit annotation comment", cx, |annotation| {
                annotation.comment = typed;
            });
        }
        self.popup_editing_comment = false;
    }

    /// The topmost annotation at a point of a page.
    fn annotation_at(&self, page_index: usize, (x, y): (f32, f32)) -> Option<String> {
        self.annotations
            .iter()
            .rev()
            .filter(|a| a.page_index == page_index)
            .find(|a| {
                overlay_rects_for_annotation(a)
                    .iter()
                    .any(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
            })
            .map(|a| a.id.clone())
    }

    fn parent_item_key(&self, cx: &Context<Self>) -> String {
        let st = self.state.read(cx);
        st.reader_tabs
            .iter()
            .find(|t| t.id == self.attachment_key)
            .map(|t| t.item_key.clone())
            .filter(|k| !k.is_empty())
            .or_else(|| st.primary_selected.clone())
            .unwrap_or_else(|| self.attachment_key.clone())
    }

    fn point_on_page(&self, page_index: usize, pos: Point<Pixels>) -> Option<(f32, f32)> {
        let bounds = self.page_bounds.borrow().get(&page_index).copied()?;
        let w = f32::from(bounds.size.width).max(1.0);
        let h = f32::from(bounds.size.height).max(1.0);
        let dx = ((f32::from(pos.x) - f32::from(bounds.left())) / w).clamp(0.0, 1.0);
        let dy = ((f32::from(pos.y) - f32::from(bounds.top())) / h).clamp(0.0, 1.0);
        Some(unrotate_point(dx, dy, self.effective_page_rotation(page_index)))
    }

    fn on_page_mouse_down(
        &mut self,
        page_index: usize,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.page_ops_menu_open = false;
        self.keep_popup_comment(cx);
        self.selected_annotation_id = None;
        self.popup_editing_comment = false;
        if self.active_popover.is_some() {
            self.close_popover(cx);
        }
        let Some((ux, uy)) = self.point_on_page(page_index, ev.position) else {
            return;
        };
        let changes_annotations = matches!(
            self.active_tool,
            Some(
                AnnotationTool::Eraser
                    | AnnotationTool::Ink
                    | AnnotationTool::Area
                    | AnnotationTool::Note
            )
        );
        if changes_annotations && self.refuse_locked_annotations(cx) {
            return;
        }
        if changes_annotations {
            self.clear_plugin_pdf_selection(cx);
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            self.state
                .read(cx)
                .begin_plugin_pdf_selection(&self.attachment_key);
        }

        if self.active_tool == Some(AnnotationTool::Eraser) {
            if self.erase_ink_with_undo(page_index, ux, uy, 0.022, cx) {
                cx.notify();
            }
            return;
        }

        if self.active_tool == Some(AnnotationTool::Ink) {
            let (_, hex) = ZOTERO_COLORS[self.tool_color_idx % ZOTERO_COLORS.len()];
            let mut draft = InkDraft {
                page_index,
                points: Vec::new(),
                color: hex.to_owned(),
                width: 2.5,
            };
            append_ink_point(&mut draft, ux, uy);
            self.ink_draft = Some(draft);
            self.active_popover = None;
            cx.notify();
            return;
        }

        if self.active_tool == Some(AnnotationTool::Area) {
            let (_, hex) = ZOTERO_COLORS[self.tool_color_idx % ZOTERO_COLORS.len()];
            self.area_draft = Some(AreaDraft {
                page_index,
                start_x: ux,
                start_y: uy,
                cur_x: ux,
                cur_y: uy,
                color: hex.to_owned(),
            });
            self.active_popover = None;
            cx.notify();
            return;
        }

        if self.active_tool == Some(AnnotationTool::Note) {
            let note_rect = NormalizedRect {
                x: ux.clamp(0.02, 0.94),
                y: uy.clamp(0.02, 0.94),
                w: 0.036,
                h: 0.028,
            };
            self.selection = Some(TextSelection {
                page_index,
                anchor: (ux, uy),
                focus: (ux, uy),
                dragging: false,
                is_note_pin: true,
                rects: vec![note_rect],
                text: String::new(),
                is_placeholder: false,
                translation: None,
            });
            self.selection_comment_open = true;
            self.selection_comment_input
                .update(cx, |inp, cx| inp.set_text("", cx));
            let fh = self.selection_comment_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            cx.notify();
            return;
        }

        self.selection_comment_open = false;
        self.selection_comment_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        self.selection = Some(TextSelection {
            page_index,
            anchor: (ux, uy),
            focus: (ux, uy),
            dragging: true,
            is_note_pin: false,
            rects: Vec::new(),
            text: String::new(),
            is_placeholder: false,
            translation: None,
        });
        cx.notify();
    }

    fn update_drag_selection(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(page_index) = self.ink_draft.as_ref().map(|d| d.page_index) {
            if let Some((ux, uy)) = self.point_on_page(page_index, pos) {
                if let Some(draft) = self.ink_draft.as_mut() {
                    append_ink_point(draft, ux, uy);
                    cx.notify();
                }
            }
            return;
        }
        if let Some(page_index) = self.area_draft.as_ref().map(|d| d.page_index) {
            if let Some((ux, uy)) = self.point_on_page(page_index, pos) {
                if let Some(draft) = self.area_draft.as_mut() {
                    draft.cur_x = ux;
                    draft.cur_y = uy;
                    cx.notify();
                }
            }
            return;
        }
        if self.active_tool == Some(AnnotationTool::Eraser) {
            let page_index = self.raw_page_index(self.current_page);
            if let Some((ux, uy)) = self.point_on_page(page_index, pos) {
                if self.erase_ink_with_undo(page_index, ux, uy, 0.022, cx) {
                    cx.notify();
                }
            }
            return;
        }

        let Some(page_index) = self
            .selection
            .as_ref()
            .filter(|s| s.dragging)
            .map(|s| s.page_index)
        else {
            return;
        };
        let Some((ux, uy)) = self.point_on_page(page_index, pos) else {
            return;
        };
        let words = self
            .doc
            .as_ref()
            .map_or(&[][..], |d| d.words(page_index));

        if let Some(sel) = self.selection.as_mut() {
            sel.focus = (ux, uy);
            let (rects, text) = compute_word_selection(words, sel.anchor, sel.focus);
            sel.rects = rects;
            sel.text = text;
            cx.notify();
        }
    }

    fn finish_drag_selection(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.active_tool == Some(AnnotationTool::Eraser) {
            // Write what this drag erased.
            self.annotation_store
                .flush(&self.state, &self.attachment_key, cx);
            return;
        }
        if let Some(draft) = self.ink_draft.take() {
            if draft.points.len() >= 2 {
                let paths = vec![draft.points];
                let bbox = ink_bounding_rect(&paths);
                let id = self.state.read(cx).new_reader_annotation_key();
                let created = ReaderAnnotation {
                    id,
                    annotation_type: "ink".into(),
                    text: None,
                    comment: String::new(),
                    color: draft.color,
                    page_index: draft.page_index,
                    rects: vec![bbox],
                    author_name: "You".into(),
                    tags: Vec::new(),
                    ink_paths: paths,
                };
                let after = self.annotation_to_undo_json(&created);
                self.annotations.push(created);
                self.record_annotation_undo("Create ink annotation", None, after, cx);
                self.save_annotations(cx);
                cx.notify();
            } else if let Some(&at) = draft.points.first() {
                // A click, not a stroke.
                let hit = self.annotation_at(draft.page_index, at);
                self.select_annotation(hit, cx);
            }
            return;
        }
        if let Some(draft) = self.area_draft.take() {
            let rect = draft.normalized_rect();
            if rect.w > 0.02 && rect.h > 0.02 {
                let id = self.state.read(cx).new_reader_annotation_key();
                let created = ReaderAnnotation {
                    id,
                    annotation_type: "image".into(),
                    text: Some(zn_i18n::tf(
                        zn_i18n::MsgId::ReaderAreaCropPage,
                        &[("page", zn_i18n::Arg::Int((draft.page_index + 1) as i64))],
                    )),
                    comment: String::new(),
                    color: draft.color,
                    page_index: draft.page_index,
                    rects: vec![rect],
                    author_name: "You".into(),
                    tags: Vec::new(),
                    ink_paths: Vec::new(),
                };
                let after = self.annotation_to_undo_json(&created);
                self.annotations.push(created);
                self.record_annotation_undo("Create area annotation", None, after, cx);
                self.save_annotations(cx);
                cx.notify();
            } else {
                // A click, not a drag: the tool stays on after an area is drawn, and the area
                // can be opened without turning it off.
                let hit = (rect.w < 0.01 && rect.h < 0.01)
                    .then(|| self.annotation_at(draft.page_index, (draft.start_x, draft.start_y)))
                    .flatten();
                self.select_annotation(hit, cx);
            }
            return;
        }

        let Some((page_index, anchor, was_dragging)) = self
            .selection
            .as_ref()
            .map(|s| (s.page_index, s.anchor, s.dragging))
        else {
            return;
        };
        if !was_dragging {
            return;
        }

        let focus = self.point_on_page(page_index, pos).unwrap_or(anchor);
        let doc = self.doc.clone();
        let words = doc
            .as_ref()
            .map_or(&[][..], |d| d.words(page_index));

        let (mut rects, mut text) = compute_word_selection(words, anchor, focus);
        let mut synthetic_text = words.is_empty();
        let dist = ((focus.0 - anchor.0).powi(2) + (focus.1 - anchor.1).powi(2)).sqrt();

        // While Read Aloud is open, a click on a line (rather than a drag, which selects as
        // usual) reads from that line.
        if dist < 0.006
            && self.active_tool.is_none()
            && self.read_aloud_from_click(page_index, focus, cx)
        {
            self.selection = None;
            self.clear_plugin_pdf_selection(cx);
            self.selection_comment_open = false;
            cx.notify();
            return;
        }

        // Single-click with Highlight or Underline tool selects the clicked line cleanly.
        if rects.is_empty()
            && dist < CLICK_DISTANCE
            && matches!(
                self.active_tool,
                Some(AnnotationTool::Highlight | AnnotationTool::Underline)
            )
        {
            let line_words: Vec<&TextWord> = words
                .iter()
                .filter(|w| (w.y + w.h * 0.5 - focus.1).abs() < 0.025)
                .collect();
            if !line_words.is_empty() {
                rects = merge_words_to_rects(&line_words);
                text = line_words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
            } else {
                rects = vec![NormalizedRect {
                    x: 0.12,
                    y: focus.1.clamp(0.06, 0.92),
                    w: 0.68,
                    h: 0.024,
                }];
                text = zn_i18n::tf(
                    zn_i18n::MsgId::ReaderPassageOnPage,
                    &[("page", zn_i18n::Arg::Int((page_index + 1) as i64))],
                );
                synthetic_text = true;
            }
        }

        if rects.is_empty() {
            self.selection = None;
            self.clear_plugin_pdf_selection(cx);
            self.selection_comment_open = false;
        } else if let Some(sel) = self.selection.as_mut() {
            sel.focus = focus;
            sel.dragging = false;
            sel.rects = rects;
            sel.text = text;
            sel.is_placeholder = synthetic_text;
        }
        if synthetic_text {
            self.clear_plugin_pdf_selection(cx);
        } else {
            self.publish_plugin_pdf_selection(cx);
            if dist >= CLICK_DISTANCE || self.active_tool.is_none() {
                self.auto_translate_finished_selection(cx);
            }
        }
        cx.notify();
    }

    /// Expose the same text and PDF-point geometry the native annotation bar would use. This
    /// creates no annotation, and never sends the synthetic area fallback to plugins.
    #[cfg(not(target_arch = "wasm32"))]
    fn publish_plugin_pdf_selection(&self, cx: &Context<Self>) {
        let Some(sel) = self.selection.as_ref().filter(|sel| {
            !sel.dragging
                && !sel.is_note_pin
                && !sel.rects.is_empty()
                && !sel.text.trim().is_empty()
        }) else {
            self.clear_plugin_pdf_selection(cx);
            return;
        };
        if self.reading_view || self.doc.as_ref().is_none_or(|doc| doc.is_plugin_document()) {
            self.clear_plugin_pdf_selection(cx);
            return;
        }
        let (_, color_hex) = ZOTERO_COLORS[self.tool_color_idx % ZOTERO_COLORS.len()];
        let annotation = ReaderAnnotation {
            id: String::new(),
            annotation_type: "highlight".into(),
            text: Some(sel.text.clone()),
            comment: String::new(),
            color: color_hex.to_owned(),
            page_index: sel.page_index,
            rects: sel.rects.clone(),
            author_name: "You".into(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let row = self.annotation_store.row_for(&annotation);
        let selection = serde_json::json!({
            "text": sel.text,
            "draft": {
                "key": null,
                "kind": "highlight",
                "color": row["color"],
                "text": sel.text,
                "comment": null,
                "pageLabel": row["pageLabel"],
                "sortIndex": row["sortIndex"],
                "position": {
                    "pageIndex": row["position"]["pageIndex"],
                    "rects": row["position"]["rects"],
                    "nextPageRects": [],
                    "paths": [],
                    "width": null,
                    "fontSize": null,
                    "rotation": null,
                    "selector": null,
                },
                "tags": [],
                "authorName": null,
                "isExternal": false,
            },
        });
        self.state
            .read(cx)
            .set_plugin_pdf_selection(&self.attachment_key, Some(selection));
    }

    #[cfg(target_arch = "wasm32")]
    fn publish_plugin_pdf_selection(&self, _cx: &Context<Self>) {}

    fn clear_plugin_pdf_selection(&self, cx: &Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.plugin_popup_views.borrow_mut().clear();
        #[cfg(not(target_arch = "wasm32"))]
        self.state
            .read(cx)
            .set_plugin_pdf_selection(&self.attachment_key, None);
        #[cfg(target_arch = "wasm32")]
        let _ = cx;
    }

    fn commit_selection_annotation(&mut self, color_idx: usize, cx: &mut Context<Self>) {
        let Some(sel) = self.selection.clone() else {
            return;
        };
        if self.refuse_locked_annotations(cx) {
            return;
        }
        let (_, color_hex) = ZOTERO_COLORS[color_idx % ZOTERO_COLORS.len()];
        self.tool_color_idx = color_idx % ZOTERO_COLORS.len();

        let ann_type = if sel.is_note_pin {
            "note"
        } else if let Some(tool) = self.active_tool {
            tool.as_type_str()
        } else {
            "highlight"
        };

        let comment = self.selection_comment_input.read(cx).text().trim().to_owned();
        let selected_text = sel.text.trim().to_owned();
        let id = self.state.read(cx).new_reader_annotation_key();

        let created = ReaderAnnotation {
            id,
            annotation_type: ann_type.to_owned(),
            text: (!selected_text.is_empty()).then_some(selected_text.clone()),
            comment: comment.clone(),
            color: color_hex.to_owned(),
            page_index: sel.page_index,
            rects: sel.rects.clone(),
            author_name: "You".into(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let after = self.annotation_to_undo_json(&created);
        self.annotations.push(created);
        self.record_annotation_undo(format!("Create {ann_type} annotation"), None, after, cx);

        self.save_annotations(cx);

        self.selection = None;
        self.clear_plugin_pdf_selection(cx);
        self.reading_selection = None;
        self.reading_floating_anchor = None;
        self.selection_comment_open = false;
        self.selection_comment_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        if !self.sidebar_open {
            self.sidebar_open = true;
        }
        self.sidebar_tab = SidebarTab::Annotations;
        cx.notify();
    }

    /// Whether a finished selection holds text of the document, whichever tool is on.
    fn has_text_to_copy(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|s| !s.dragging && !s.is_placeholder && !s.text.trim().is_empty())
    }

    fn copy_selection_text(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = &self.selection else {
            return;
        };
        let text = sel.text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.selection = None;
        self.clear_plugin_pdf_selection(cx);
        self.reading_selection = None;
        self.reading_floating_anchor = None;
        self.selection_comment_open = false;
        cx.notify();
    }

    fn cite_quote_from_reader(&mut self, quote: &str, page_index: usize, cx: &mut Context<Self>) {
        let trimmed = quote.trim();
        if trimmed.is_empty() {
            return;
        }
        let item_key = self.parent_item_key(cx);
        let page_label = Some((page_index + 1).to_string());
        self.state.update(cx, |st, cx| {
            st.cite_quote_in_word(&item_key, trimmed, page_label, cx);
        });
        self.selection = None;
        self.clear_plugin_pdf_selection(cx);
        self.reading_selection = None;
        self.reading_floating_anchor = None;
        self.selection_comment_open = false;
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selection = None;
        self.clear_plugin_pdf_selection(cx);
        self.reading_selection = None;
        self.reading_floating_anchor = None;
        self.selection_comment_open = false;
        cx.notify();
    }

    pub(crate) fn open_annotation_in_sidebar(
        &mut self,
        ann_id: String,
        page_index: usize,
        comment: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_nav_history();
        self.go_to_page(page_index, cx);
        if self.annotations_lock.is_some()
            || self.editing_annotation_id.as_deref() == Some(ann_id.as_str())
        {
            return;
        }
        self.editing_annotation_id = Some(ann_id);
        self.annot_comment_input
            .update(cx, |inp, cx| inp.set_text(comment, cx));
        let fh = self.annot_comment_input.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn save_editing_annotation_comment(&mut self, cx: &mut Context<Self>) {
        let Some(ann_id) = self.editing_annotation_id.take() else {
            return;
        };
        let new_comment = self.annot_comment_input.read(cx).text().trim().to_owned();
        self.edit_annotation(&ann_id, "Edit annotation comment", cx, |annotation| {
            annotation.comment = new_comment;
        });
        cx.notify();
    }

    pub(crate) fn cancel_editing_annotation(&mut self, cx: &mut Context<Self>) {
        self.editing_annotation_id = None;
        cx.notify();
    }

    pub(crate) fn persist_session(&self) {
        // Until the document has loaded (it may wait for a password), the page, scroll position,
        // page order and rotations here are not the saved ones: writing them would lose those.
        if self.doc.as_ref().is_none_or(|d| d.is_demo) {
            return;
        }
        let session = ReaderSession {
            current_page: self.current_page,
            zoom_mode: match self.zoom_mode {
                ZoomMode::FitWidth => "fit-width".into(),
                ZoomMode::FitPage => "fit-page".into(),
                ZoomMode::Custom => "fixed".into(),
            },
            zoom_scale: self.zoom,
            rotation: self.rotation,
            appearance: match self.appearance {
                PageAppearance::Normal => "normal".into(),
                PageAppearance::Dark => "dark".into(),
                PageAppearance::Sepia => "sepia".into(),
            },
            appearance_chosen: self.appearance_chosen,
            spread_two_up: self.spread_mode.is_two_up(),
            scroll_mode: self.scroll_mode.as_str().to_owned(),
            spread_mode: self.spread_mode.as_str().to_owned(),
            page_rotations: self.page_rotations.iter().map(|(&page, &deg)| (page, deg)).collect(),
            page_order: self.page_order.clone(),
            scroll_y: self.last_scroll_y,
            sidebar_open: self.sidebar_open,
            sidebar_tab: Some(self.sidebar_tab.id().to_owned()),
            right_panel_open: false,
            right_panel_tab: self
                .sidebar_tab
                .as_right_panel_tab()
                .map_or("references", |t| t.id())
                .to_owned(),
            reading_view: self.reading_view,
            reading_font: self.reading_options.font_family.clone(),
            reading_font_size: self.reading_options.font_size,
            reading_measure: self.reading_options.max_width,
            read_aloud_at: self.read_aloud_resume.map(|w| (w.page, w.word)),
            text_bar_dismissed: self.recognition.dismissed,
        };
        save_reader_session(&self.attachment_key, &session);
    }

    fn add_annotation_tag(&mut self, ann_id: String, raw_tag: String, cx: &mut Context<Self>) {
        let tag = raw_tag.trim().trim_start_matches('#').to_owned();
        if tag.is_empty() {
            return;
        }
        let already = self
            .annotations
            .iter()
            .any(|a| a.id == ann_id && a.tags.iter().any(|t| t.eq_ignore_ascii_case(&tag)));
        if !already {
            self.edit_annotation(&ann_id, "Add annotation tag", cx, |annotation| {
                annotation.tags.push(tag);
            });
        }
        cx.notify();
    }

    fn remove_annotation_tag(&mut self, ann_id: String, tag: String, cx: &mut Context<Self>) {
        self.edit_annotation(&ann_id, "Remove annotation tag", cx, |annotation| {
            annotation.tags.retain(|t| !t.eq_ignore_ascii_case(&tag));
        });
        cx.notify();
    }

    fn delete_annotation(&mut self, ann_id: String, cx: &mut Context<Self>) {
        if self.refuse_locked_annotations(cx) {
            return;
        }
        let before = self
            .annotations
            .iter()
            .find(|a| a.id == ann_id)
            .and_then(|a| self.annotation_to_undo_json(a));
        let before_len = self.annotations.len();
        self.annotations.retain(|a| a.id != ann_id);
        if self.editing_annotation_id.as_deref() == Some(ann_id.as_str()) {
            self.editing_annotation_id = None;
        }
        if self.tagging_annotation_id.as_deref() == Some(ann_id.as_str()) {
            self.tagging_annotation_id = None;
        }
        if self.annotations.len() != before_len {
            self.record_annotation_undo("Delete annotation", before, None, cx);
            self.save_annotations(cx);
        }
        cx.notify();
    }

    fn annotation_to_undo_json(&self, ann: &ReaderAnnotation) -> Option<serde_json::Value> {
        self.doc.as_ref().filter(|doc| !doc.is_demo)?;
        Some(self.annotation_store.row_for(ann))
    }

    /// Change one annotation, record the undo step and queue the save.
    fn edit_annotation(
        &mut self,
        id: &str,
        label: &str,
        cx: &mut App,
        edit: impl FnOnce(&mut ReaderAnnotation),
    ) {
        if self.refuse_locked_annotations(cx) {
            return;
        }
        let Some(index) = self.annotations.iter().position(|a| a.id == id) else {
            return;
        };
        let before = self.annotation_to_undo_json(&self.annotations[index]);
        edit(&mut self.annotations[index]);
        let after = self.annotation_to_undo_json(&self.annotations[index]);
        self.record_annotation_undo(label, before, after, cx);
        self.save_annotations(cx);
    }

    /// Say why and return `true` when these annotations may not be changed.
    fn refuse_locked_annotations(&mut self, cx: &mut App) -> bool {
        let Some(reason) = self.annotations_lock.clone() else {
            return false;
        };
        self.state.update(cx, |state, cx| {
            state.toast(reason, None, ToastKind::Info, cx);
        });
        true
    }

    /// Whether changes made here are kept: the sample document's are not.
    fn saves_annotations(&self) -> bool {
        self.doc.as_ref().is_some_and(|doc| !doc.is_demo)
    }

    /// Take over an undo or redo of annotation changes.
    fn refresh_annotations(&mut self, cx: &mut Context<Self>) {
        if !self.saves_annotations() {
            return;
        }
        let Ok(rows) = self.state.read(cx).reader_annotations(&self.attachment_key) else {
            return;
        };
        if self.annotation_store.refresh(&rows, &mut self.annotations) {
            self.annotation_store
                .flush(&self.state, &self.attachment_key, cx);
        }
    }

    fn record_annotation_undo(
        &mut self,
        label: impl Into<String>,
        before: Option<serde_json::Value>,
        after: Option<serde_json::Value>,
        cx: &mut App,
    ) {
        if self.doc.as_ref().is_none_or(|doc| doc.is_demo) || self.attachment_key.is_empty() {
            return;
        }
        if before == after || (before.is_none() && after.is_none()) {
            return;
        }
        let label = label.into();
        let att_key = self.attachment_key.clone();
        self.state.update(cx, |st, cx| {
            st.record_reader_annotation_undo(label, att_key, before, after, cx);
        });
    }

    fn erase_ink_with_undo(
        &mut self,
        page_index: usize,
        ux: f32,
        uy: f32,
        radius_norm: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        let before_ink: Vec<ReaderAnnotation> = self
            .annotations
            .iter()
            .filter(|a| a.page_index == page_index && a.annotation_type.eq_ignore_ascii_case("ink"))
            .cloned()
            .collect();
        if before_ink.is_empty() || self.annotations_lock.is_some() {
            return false;
        }
        if !erase_ink_near(&mut self.annotations, page_index, ux, uy, radius_norm) {
            return false;
        }
        let changes: Vec<(Option<serde_json::Value>, Option<serde_json::Value>)> = before_ink
            .iter()
            .filter_map(|old| {
                let before_json = self.annotation_to_undo_json(old);
                let after_json = self
                    .annotations
                    .iter()
                    .find(|a| a.id == old.id)
                    .and_then(|new_ann| self.annotation_to_undo_json(new_ann));
                if before_json != after_json {
                    Some((before_json, after_json))
                } else {
                    None
                }
            })
            .collect();
        for (before, after) in changes {
            self.record_annotation_undo("Erase ink", before, after, cx);
        }
        // A drag erases many times a second; it is written when the button is released.
        if self.saves_annotations() {
            self.annotation_store.note(&self.annotations);
        }
        true
    }

    fn save_annotations(&mut self, cx: &mut App) {
        if self.saves_annotations() {
            self.annotation_store.save(
                &self.state,
                &self.attachment_key,
                &self.annotations,
                cx,
            );
        }
    }

    fn create_note_from_annotations(&mut self, ids: &[String], cx: &mut Context<Self>) {
        let annotations: Vec<ReaderAnnotation> = self
            .annotations
            .iter()
            .filter(|annotation| ids.iter().any(|id| id == &annotation.id))
            .cloned()
            .collect();
        if annotations.is_empty() {
            self.state.update(cx, |state, cx| {
                state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastNoAnnotsToAdd),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        let count = annotations.len();
        let parent_item_key = self.parent_item_key(cx);
        let note_html = crate::annotation_model::notes_html(&annotations);
        self.state.update(cx, |state, cx| {
            match state.create_reader_annotation_note(&parent_item_key, &note_html, cx) {
                Ok(()) => state.toast(
                    zn_ui_theme::tr_plural(
                        zn_i18n::MsgId::ReaderToastAddedNoteWithAnnots,
                        count as u64,
                        &[("count", zn_i18n::Arg::Int(count as i64))],
                    ),
                    None,
                    ToastKind::Success,
                    cx,
                ),
                Err(error) => state.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastCreateNoteErr),
                    Some(error),
                    ToastKind::Error,
                    cx,
                ),
            }
        });
    }

    /// Test hook: where a page is painted.
    #[doc(hidden)]
    pub fn page_bounds_for_test(&self, page_index: usize) -> Option<Bounds<Pixels>> {
        self.page_bounds.borrow().get(&page_index).copied()
    }

    /// Test hook: name of the color new annotations get.
    #[doc(hidden)]
    pub fn tool_color_for_test(&self) -> &'static str {
        ZOTERO_COLORS[self.tool_color_idx].0
    }

    /// Test hook: the annotation whose card is open, and whether its comment is being edited.
    #[doc(hidden)]
    pub fn annotation_card_for_test(&self) -> Option<(String, bool)> {
        let id = self.selected_annotation_id.clone()?;
        Some((id, self.popup_editing_comment))
    }

    pub fn annotations_for_test(&self) -> Vec<ReaderAnnotation> {
        self.annotations.clone()
    }

    /// Test hook: the page appearance.
    #[doc(hidden)]
    pub fn appearance_for_test(&self) -> PageAppearance {
        self.appearance
    }

    pub fn add_annotation_for_test(
        &mut self,
        page_index: usize,
        text: &str,
        comment: &str,
        cx: &mut Context<Self>,
    ) -> String {
        if self.refuse_locked_annotations(cx) {
            return String::new();
        }
        let page_index = page_index.min(
            self.doc
                .as_ref()
                .map_or(0, |doc| doc.page_count().saturating_sub(1)),
        );
        let id = self.state.read(cx).new_reader_annotation_key();
        let created = ReaderAnnotation {
            id: id.clone(),
            annotation_type: "highlight".to_owned(),
            text: (!text.is_empty()).then(|| text.to_owned()),
            comment: comment.to_owned(),
            color: "#ffd400".to_owned(),
            page_index,
            rects: vec![NormalizedRect {
                x: 0.12,
                y: 0.24,
                w: 0.34,
                h: 0.018,
            }],
            author_name: "You".to_owned(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let after = self.annotation_to_undo_json(&created);
        self.annotations.push(created);
        self.record_annotation_undo("Create highlight annotation", None, after, cx);
        self.save_annotations(cx);
        cx.notify();
        id
    }

    pub fn set_annotation_comment_for_test(
        &mut self,
        id: &str,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        self.edit_annotation(id, "Edit annotation comment", cx, |annotation| {
            annotation.comment = comment.to_owned();
        });
        cx.notify();
    }

    pub fn delete_annotation_for_test(&mut self, id: &str, cx: &mut Context<Self>) {
        self.delete_annotation(id.to_owned(), cx);
    }

    fn save_all_annotations_to_pdf(&mut self, cx: &mut Context<Self>) {
        if self.refuse_pdf_only_action(
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderActionSavingAnnots).as_ref(),
            cx,
        )
            || self.refuse_locked_annotations(cx)
        {
            return;
        }
        let Some(doc) = &self.doc else {
            return;
        };
        if doc.is_demo {
            self.state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderToastSampleAnnots,
                        &[("count", zn_i18n::Arg::Int(self.annotations.len() as i64))],
                    ),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastSampleAnnotsDesc).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        let Some(path) = self.file_path.clone() else {
            return;
        };
        let password = doc.password();
        if self.refuse_while_writing(cx) {
            return;
        }
        let (changed, removed) = self.annotation_store.pdf_changes(&self.annotations);
        if changed.is_empty() && removed.is_empty() {
            self.state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastPdfHasAnnots),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        self.file_write_busy = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    save_annotations_to_pdf(
                        std::path::Path::new(&path),
                        &changed,
                        &removed,
                        password.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.file_write_busy = false;
                view.state.update(cx, |s, cx| match result {
                    Ok(n) => s.toast(
                        zn_ui_theme::tf(
                            zn_i18n::MsgId::ReaderToastSavedPdfAnnots,
                            &[("count", zn_i18n::Arg::Int(n as i64))],
                        ),
                        Some(zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastSavedPdfAnnotsDesc).to_string()),
                        ToastKind::Success,
                        cx,
                    ),
                    Err(e) => s.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastSavePdfAnnotsErr),
                        Some(e.to_string()),
                        ToastKind::Error,
                        cx,
                    ),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn open_external_url(&mut self, url: &str, cx: &mut Context<Self>) {
        let Ok(valid) = zn_ui_theme::platform::validate_external_url(url) else {
            return;
        };
        match zn_ui_theme::platform::open_external_url_in_app(valid, cx) {
            Ok(()) => {}
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastOpenUrlErr),
                        Some(err),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }

    fn add_reference_to_library(&mut self, r: ExtractedReference, cx: &mut Context<Self>) {
        if let Some(ref doi) = r.doi {
            self.state.update(cx, |s, cx| {
                s.add_by_identifier_live(doi, cx);
            });
        } else {
            let title = if r.title.trim().is_empty() {
                safe_truncate_chars(r.raw.trim(), 120)
            } else {
                r.title.clone()
            };
            self.state.update(cx, |s, cx| {
                s.create_new_item("journalArticle", &title, cx);
            });
        }
        let items = self.state.read(cx).items.clone();
        match_references_to_library(&mut self.doc_analysis.references, &items);
        cx.notify();
    }

    fn add_cited_by_to_library(&mut self, entry: CitedByEntry, cx: &mut Context<Self>) {
        if let Some(ref doi) = entry.doi {
            self.state.update(cx, |s, cx| {
                s.add_by_identifier_live(doi, cx);
            });
        } else {
            self.state.update(cx, |s, cx| {
                s.create_new_item("journalArticle", &entry.title, cx);
            });
        }
        let items = self.state.read(cx).items.clone();
        match_cited_by_to_library(&mut self.doc_analysis.cited_by, &items);
        cx.notify();
    }

    fn refresh_online_references(&mut self, cx: &mut Context<Self>) {
        let item_key = self.parent_item_key(cx);
        let doi = self
            .state
            .read(cx)
            .selected_detail
            .as_ref()
            .filter(|d| d.data.get("key").and_then(serde_json::Value::as_str) == Some(item_key.as_str()))
            .and_then(|d| d.data.get("DOI").and_then(serde_json::Value::as_str))
            .map(str::to_owned);
        let Some(doi) = doi.filter(|d| !d.trim().is_empty()) else {
            self.state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastUsingExtractedRefs),
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastUsingExtractedRefsDesc).to_string()),
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        };
        let doi_clone = doi.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let fetched = cx
                .background_executor()
                .spawn(async move {
                    let refs = fetch_online_references(&doi_clone).ok();
                    let cited = fetch_openalex_cited_by(&doi_clone).ok();
                    (refs, cited)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let items = view.state.read(cx).items.clone();
                if let Some(mut new_refs) = fetched.0 {
                    if !new_refs.is_empty() {
                        match_references_to_library(&mut new_refs, &items);
                        view.doc_analysis.references = new_refs;
                    }
                }
                if let Some(mut new_cited) = fetched.1 {
                    if !new_cited.is_empty() {
                        match_cited_by_to_library(&mut new_cited, &items);
                        view.doc_analysis.cited_by = new_cited;
                    }
                }
                view.state.update(cx, |s, cx| {
                    s.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::ReaderToastRefreshedRefs),
                        Some(
                            zn_ui_theme::tf(
                                zn_i18n::MsgId::ReaderToastRefreshedRefsDesc,
                                &[
                                    ("refs", zn_i18n::Arg::Int(view.doc_analysis.references.len() as i64)),
                                    ("citing", zn_i18n::Arg::Int(view.doc_analysis.cited_by.len() as i64)),
                                ],
                            )
                            .to_string(),
                        ),
                        ToastKind::Success,
                        cx,
                    );
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_right_panel_action(
        &mut self,
        action: RightPanelAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            RightPanelAction::SwitchTab(tab) => {
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::from_right_panel_tab(tab);
                self.persist_session();
                cx.notify();
            }
            RightPanelAction::ToggleHideInLibrary => {
                self.hide_in_library = !self.hide_in_library;
                cx.notify();
            }
            RightPanelAction::ToggleExpandRef(idx) => {
                if self.expanded_ref_index == Some(idx) {
                    self.expanded_ref_index = None;
                } else {
                    self.expanded_ref_index = Some(idx);
                }
                cx.notify();
            }
            RightPanelAction::JumpToPage(page) => {
                self.jump_to_pdf_page(page, cx);
            }
            RightPanelAction::OpenLibraryItem(key) => {
                self.state.update(cx, |s, cx| {
                    s.active_tab = zn_ui_state::ActiveTab::Library;
                    let idx = s.items.iter().position(|i| i.key == key).unwrap_or(0);
                    s.select_item(key, idx, false, false, cx);
                });
            }
            RightPanelAction::AddReferenceToLibrary(r) => {
                self.add_reference_to_library(r, cx);
            }
            RightPanelAction::AddCitedByToLibrary(entry) => {
                self.add_cited_by_to_library(entry, cx);
            }
            RightPanelAction::CopyRefBibtex(r) => {
                let bib = reference_to_bibtex(&r);
                cx.write_to_clipboard(ClipboardItem::new_string(bib));
            }
            RightPanelAction::RefreshOnline => {
                self.refresh_online_references(cx);
            }
            RightPanelAction::OpenExternalUrl(url) => {
                self.open_external_url(&url, cx);
            }
            RightPanelAction::RotateCurrentPage(delta) => {
                self.rotate_current_page(delta, cx);
            }
            RightPanelAction::ExtractCurrentPage => {
                self.extract_current_page(cx);
            }
            RightPanelAction::DeleteCurrentPage => {
                self.delete_current_page(cx);
            }
        }
    }

    fn handle_popover_action(&mut self, action: PopoverAction, cx: &mut Context<Self>) {
        match action {
            PopoverAction::Close => {
                self.close_popover(cx);
            }
            PopoverAction::ShowInReferences(idx) => {
                self.close_popover(cx);
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::References;
                self.expanded_ref_index = Some(idx);
                self.ref_filter_query.clear();
                self.ref_filter_input.update(cx, |i, cx| i.set_text("", cx));
                self.persist_session();
                cx.notify();
            }
            PopoverAction::GoToReference(idx) => {
                self.go_to_reference(idx, cx);
            }
            PopoverAction::JumpToPage(page) => {
                self.close_popover(cx);
                self.jump_to_pdf_page(page, cx);
            }
            PopoverAction::JumpToPageAt { page, y_frac } => {
                self.close_popover(cx);
                self.push_nav_history();
                self.reading_view = false;
                self.go_to_page_at(page, y_frac, cx);
                self.persist_session();
            }
            PopoverAction::JumpToFirstCitation(ref_idx) => {
                self.close_popover(cx);
                if let Some(hit) = self.doc_intel.first_citation_for_ref(ref_idx) {
                    let target_page = hit.page_index;
                    let y_frac = (hit.rect.y - 0.16).clamp(0.0, 0.85);
                    self.push_nav_history();
                    self.reading_view = false;
                    self.go_to_page_at(target_page, y_frac, cx);
                    self.persist_session();
                }
            }
            PopoverAction::OpenLibraryItem(key) => {
                self.close_popover(cx);
                self.handle_right_panel_action(RightPanelAction::OpenLibraryItem(key), cx);
            }
            PopoverAction::AddRefIndexToLibrary(idx) => {
                if let Some(r) = self
                    .doc_analysis
                    .references
                    .iter()
                    .find(|r| r.index == idx)
                    .cloned()
                {
                    self.add_reference_to_library(r, cx);
                }
            }
            PopoverAction::OpenExternalUrl(url) => {
                self.close_popover(cx);
                self.open_external_url(&url, cx);
            }
            PopoverAction::CopyExternalUrl(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
            }
            PopoverAction::ShowAdjacentPage { previous } => {
                self.show_adjacent_link_page(previous, cx);
            }
        }
    }

    /// Scroll the PDF to where reference `ref_index` sits in the paper's own reference list,
    /// highlight it briefly, and remember where the reader was so "Back" can return.
    fn go_to_reference(&mut self, ref_index: usize, cx: &mut Context<Self>) {
        self.close_popover(cx);
        let Some(entry) = self
            .doc_analysis
            .references
            .iter()
            .find(|r| r.index == ref_index)
            .cloned()
        else {
            return;
        };
        let Some(page) = entry.page_index else {
            // Position in the reference list is unknown: fall back to the References tab.
            self.sidebar_open = true;
            self.sidebar_tab = SidebarTab::References;
            self.expanded_ref_index = Some(ref_index);
            self.persist_session();
            cx.notify();
            return;
        };
        self.push_nav_history();
        self.reading_view = false;
        let y = entry.rect.map(|r| r.y).unwrap_or(0.0);
        self.go_to_page_at(page, (y - 0.12).clamp(0.0, 0.92), cx);
        self.jump_highlight = entry.rect.map(|r| (page, r)).into_iter().collect();
        self.jump_highlight_gen = self.jump_highlight_gen.wrapping_add(1);
        let gen_at_start = self.jump_highlight_gen;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2600))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.jump_highlight_gen == gen_at_start && !view.jump_highlight.is_empty() {
                    view.jump_highlight.clear();
                    cx.notify();
                }
            });
        })
        .detach();
        self.persist_session();
        cx.notify();
    }

    /// Where the reader is right now, for the navigation history.
    fn current_nav_location(&self) -> NavLocation {
        if self.reading_view {
            let scroll_y = (-f32::from(self.reading_scroll.offset().y)).max(0.0);
            return NavLocation {
                page: self.current_page,
                scroll_y,
                y_frac: None,
                reading_view: true,
            };
        }
        match self.pending_scroll_target {
            // A jump is queued but not yet laid out: that queued place is where the reader is.
            Some((page, y_frac)) => NavLocation {
                page,
                scroll_y: self.last_scroll_y,
                y_frac: Some(y_frac),
                reading_view: false,
            },
            None => NavLocation {
                page: self.current_page,
                scroll_y: self.last_scroll_y,
                y_frac: None,
                reading_view: false,
            },
        }
    }

    /// Record the current place before a navigation jump, and drop the Forward trail.
    /// Ordinary scrolling never calls this.
    pub(crate) fn push_nav_history(&mut self) {
        let here = self.current_nav_location();
        self.nav_forward.clear();
        if self.nav_back.last().is_some_and(|last| last.same_place(&here)) {
            return;
        }
        self.nav_back.push(here);
        if self.nav_back.len() > NAV_HISTORY_LIMIT {
            self.nav_back.remove(0);
        }
    }

    /// Jump to a page (and place on it), remembering where the reader was.
    fn jump_to_page_at(&mut self, page: usize, y_frac: f32, cx: &mut Context<Self>) {
        self.push_nav_history();
        self.go_to_page_at(page, y_frac, cx);
    }

    /// Jump to an outline (table of contents) entry in either the normal PDF view or Reading View,
    /// recording the previous location in navigation history.
    pub(crate) fn jump_to_outline_entry(&mut self, entry: &OutlineEntry, cx: &mut Context<Self>) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        self.reset_all_elastic();
        if self.reading_view {
            self.push_nav_history();
            let target = self
                .display_page_for_raw(entry.page)
                .unwrap_or_else(|| entry.page.min(count - 1));
            self.current_page = target;
            if let Some(new_y) = crate::reading_view::request_reading_outline_jump(
                &self.reading_ref_bounds,
                &self.reading_scroll,
                &entry.title,
                entry.page,
                self.doc.as_deref(),
                &self.title,
            ) {
                self.last_scroll_y = new_y;
            }
            self.persist_session();
            self.sync_active_page_label(cx);
            cx.notify();
        } else {
            self.jump_to_page_at(entry.page, entry.y_frac.unwrap_or(0.0), cx);
            self.persist_session();
        }
    }

    /// Jump to a page, leaving Reading View, remembering where the reader was.
    fn jump_to_pdf_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.push_nav_history();
        self.reading_view = false;
        self.go_to_page(page, cx);
        self.persist_session();
    }

    fn restore_nav_location(&mut self, loc: NavLocation, cx: &mut Context<Self>) {
        self.reset_all_elastic();
        self.jump_highlight.clear();
        if self.reading_view != loc.reading_view {
            self.clear_selection(cx);
        }
        self.reading_view = loc.reading_view;
        self.current_page = loc.page.min(self.page_count().saturating_sub(1));
        self.sync_active_page_label(cx);
        if loc.reading_view {
            self.pending_scroll_target = None;
            crate::reading_view::clear_pending_reading_jump(&self.reading_ref_bounds);
            self.last_scroll_y = loc.scroll_y;
            self.reading_scroll
                .set_offset(point(px(0.), px(-loc.scroll_y.max(0.0))));
        } else {
            match loc.y_frac {
                Some(y_frac) => {
                    self.pending_scroll_target = Some((self.current_page, y_frac));
                }
                None => {
                    self.pending_scroll_target = None;
                    self.last_scroll_y = loc.scroll_y;
                    self.canvas_scroll
                        .set_offset(point(px(0.), px(-loc.scroll_y.max(0.0))));
                }
            }
        }
        self.persist_session();
        cx.notify();
    }

    /// Back: return to the place before the last jump (Alt+Left, mouse Back, "Back" pill).
    fn go_back_from_reference(&mut self, cx: &mut Context<Self>) {
        let Some(loc) = self.nav_back.pop() else {
            return;
        };
        let here = self.current_nav_location();
        self.nav_forward.push(here);
        self.restore_nav_location(loc, cx);
    }

    /// Forward: undo a Back (Alt+Right, mouse Forward).
    fn go_forward(&mut self, cx: &mut Context<Self>) {
        let Some(loc) = self.nav_forward.pop() else {
            return;
        };
        let here = self.current_nav_location();
        self.nav_back.push(here);
        self.restore_nav_location(loc, cx);
    }

    /// Alt+Left / Alt+Right. Returns true when the key was a navigation shortcut.
    fn try_nav_shortcut(&mut self, key: &str, mods: &Modifiers, cx: &mut Context<Self>) -> bool {
        if !mods.alt || mods.control || mods.platform || mods.shift {
            return false;
        }
        match key {
            "left" => {
                self.go_back_from_reference(cx);
                true
            }
            "right" => {
                self.go_forward(cx);
                true
            }
            _ => false,
        }
    }

    /// Test hook: press Alt+Left / Alt+Right (or the same keys without Alt, which must do nothing).
    #[doc(hidden)]
    pub fn press_nav_shortcut_for_test(&mut self, key: &str, alt: bool, cx: &mut Context<Self>) -> bool {
        let mods = Modifiers {
            alt,
            ..Default::default()
        };
        self.try_nav_shortcut(key, &mods, cx)
    }

    /// Test hook: press the Forward control.
    #[doc(hidden)]
    pub fn press_forward_for_test(&mut self, cx: &mut Context<Self>) {
        self.go_forward(cx);
    }

    /// Test hook: whether Forward is available.
    #[doc(hidden)]
    pub fn can_go_forward_for_test(&self) -> bool {
        !self.nav_forward.is_empty()
    }

    /// Test hook: follow an internal PDF link as if its link box were clicked.
    #[doc(hidden)]
    pub fn follow_internal_link_for_test(&mut self, page: usize, y_frac: f32, cx: &mut Context<Self>) {
        self.jump_to_page_at(page, y_frac, cx);
    }

    /// Test hook: right-click an internal link on `page` (at `rect`) that points to
    /// (`target_page`, `target_y`), opening its pinned preview card with pages rendered at `scale`.
    #[doc(hidden)]
    pub fn right_click_internal_link_for_test(
        &mut self,
        page: usize,
        rect: NormalizedRect,
        target_page: usize,
        target_y: Option<f32>,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        let key = format!("link:test:{page}:{target_page}");
        self.open_internal_link_card(key, page, rect, target_page, target_y, scale, cx);
    }

    /// Test hook: right-click an external link on `page` (at `rect`), opening its pinned URL
    /// preview card.
    #[doc(hidden)]
    pub fn right_click_external_link_for_test(
        &mut self,
        page: usize,
        rect: NormalizedRect,
        url: String,
        cx: &mut Context<Self>,
    ) {
        let key = format!("link:test:ext:{page}:{url}");
        self.pin_popover(
            key,
            ActiveReaderPopover::ExternalLink {
                page_index: page,
                anchor_rect: rect,
                url,
            },
            cx,
        );
    }

    /// Test hook: left-click an internal link in PDF view to follow it immediately (closing any
    /// open preview card and recording Back/Forward history).
    #[doc(hidden)]
    pub fn left_click_internal_link_for_test(
        &mut self,
        target_page: usize,
        target_y: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        self.follow_pdf_link(Some(target_page), target_y, "", cx);
    }

    /// Test hook: the open external-link card's `(url, pinned)` state, if any.
    #[doc(hidden)]
    pub fn external_link_card_for_test(&self) -> Option<(String, bool)> {
        match self.active_popover.as_ref()? {
            ActiveReaderPopover::ExternalLink { url, .. } => {
                Some((url.clone(), self.popover_pinned))
            }
            _ => None,
        }
    }

    /// Test hook: simulate pressing Escape to dismiss an open reader popover.
    #[doc(hidden)]
    pub fn press_escape_for_test(&mut self, cx: &mut Context<Self>) {
        if self.active_popover.is_some() {
            self.close_popover(cx);
        }
    }

    /// Test hook: simulate left-clicking outside an open popover on the PDF canvas.
    #[doc(hidden)]
    pub fn click_outside_popover_for_test(&mut self, cx: &mut Context<Self>) {
        if self.active_popover.is_some() {
            self.close_popover(cx);
        }
    }

    /// Test hook: the open internal-link card, if any.
    #[doc(hidden)]
    pub fn link_card_for_test(&self) -> Option<LinkCardProbe> {
        match self.active_popover.as_ref()? {
            ActiveReaderPopover::InternalLink {
                target_page,
                target_y,
                region,
                first_page,
                last_page,
                ..
            } => Some(LinkCardProbe {
                target_page: *target_page,
                target_y: *target_y,
                region: *region,
                first_page: *first_page,
                last_page: *last_page,
                rendered: (*first_page..=*last_page)
                    .map(|p| self.cached_page(p, self.link_card_render_scale).is_some())
                    .collect(),
                pinned: self.popover_pinned,
            }),
            _ => None,
        }
    }

    /// Test hook: press a control inside the open reader card (for example Show page or Close).
    #[doc(hidden)]
    pub fn popover_action_for_test(&mut self, action: PopoverAction, cx: &mut Context<Self>) {
        self.handle_popover_action(action, cx);
    }

    /// Test hook: move the pointer off whatever card-opening mention it was resting on.
    #[doc(hidden)]
    pub fn unhover_link_for_test(&mut self, cx: &mut Context<Self>) {
        self.popover_hit_hovered = false;
        self.schedule_unpinned_popover_hide(cx);
    }

    /// Test hook: snapshot of the document's outline entries as `(title, page, y_frac)`.
    #[doc(hidden)]
    pub fn outline_entries_for_test(&self) -> Vec<(String, usize, Option<f32>)> {
        self.doc
            .as_ref()
            .map(|d| {
                d.outline
                    .iter()
                    .map(|e| (e.title.clone(), e.page, e.y_frac))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Test hook: click outline entry `index` exactly as `render_outline_body` does.
    #[doc(hidden)]
    pub fn click_outline_entry_for_test(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self
            .doc
            .as_ref()
            .and_then(|d| d.outline.get(index))
            .cloned()
        else {
            return false;
        };
        self.jump_to_outline_entry(&entry, cx);
        true
    }

    /// Test hook: last Reading View anchor matched by an outline click, as
    /// `(child_index, page_index, heading_text)`.
    #[doc(hidden)]
    pub fn last_reading_outline_match_for_test(&self) -> Option<(usize, usize, Option<String>)> {
        crate::reading_view::last_reading_outline_match(&self.reading_ref_bounds)
            .map(|a| (a.child_index, a.page_index, a.heading))
    }

    /// Test hook: current vertical scroll offset (px, >= 0) of the Reading View canvas.
    #[doc(hidden)]
    pub fn reading_scroll_y_for_test(&self) -> f32 {
        (-f32::from(self.reading_scroll.offset().y)).max(0.0)
    }

    /// Test hook: simulate the user scrolling to `scroll_y` px on `page` (not a history entry).
    #[doc(hidden)]
    pub fn scroll_to_for_test(&mut self, page: usize, scroll_y: f32) {
        self.pending_scroll_target = None;
        self.current_page = page.min(self.page_count().saturating_sub(1));
        self.last_scroll_y = scroll_y;
        if self.reading_view {
            crate::reading_view::clear_pending_reading_jump(&self.reading_ref_bounds);
            self.reading_scroll
                .set_offset(point(px(0.), px(-scroll_y.max(0.0))));
        }
    }

    /// Test hook: where the reader is: `(page, scroll offset px, Reading View on)`.
    #[doc(hidden)]
    pub fn nav_location_for_test(&self) -> (usize, f32, bool) {
        (self.current_page, self.last_scroll_y, self.reading_view)
    }

    /// Test hook: how many places Back can walk through.
    #[doc(hidden)]
    pub fn back_depth_for_test(&self) -> usize {
        self.nav_back.len()
    }

    /// Test hook: the first in-text citation whose matched reference has a known position in the
    /// bibliography, as `(page, index within page, reference numbers)`.
    #[doc(hidden)]
    pub fn first_jumpable_citation_for_test(&self) -> Option<(usize, usize, Vec<usize>)> {
        for page in 0..self.page_count() {
            for (c_idx, hit) in self.doc_intel.citations_on_page(page).iter().enumerate() {
                let has_target = hit.ref_indices.iter().any(|i| {
                    self.doc_analysis
                        .references
                        .iter()
                        .any(|r| r.index == *i && r.page_index.is_some() && r.rect.is_some())
                });
                if has_target {
                    return Some((page, c_idx, hit.ref_indices.clone()));
                }
            }
        }
        None
    }

    /// Test hook: true once the document, its references and in-text citations are analysed.
    #[doc(hidden)]
    pub fn is_ready_for_test(&self) -> bool {
        self.doc.is_some() && !self.loading && self.analysis_ready
    }

    /// Test hook: the message shown in place of the pages when the file cannot be opened.
    #[doc(hidden)]
    pub fn load_error_for_test(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Test hook: behaves exactly like hovering citation `c_idx` on `page`.
    #[doc(hidden)]
    pub fn hover_citation_for_test(&mut self, page: usize, c_idx: usize, cx: &mut Context<Self>) -> bool {
        let Some(hit) = self.doc_intel.citations_on_page(page).get(c_idx) else {
            return false;
        };
        let popover = ActiveReaderPopover::Citation {
            page_index: page,
            anchor_rect: hit.rect,
            raw_text: hit.raw_text.clone(),
            ref_indices: hit.ref_indices.clone(),
        };
        self.open_hover_popover(format!("cite:{page}:{c_idx}"), popover, cx);
        true
    }

    /// Test hook: a scroll event reached the reader (wheel, scrollbar or page step).
    #[doc(hidden)]
    pub fn note_scroll_activity_for_test(&mut self, cx: &mut Context<Self>) {
        self.note_scroll_activity(cx);
    }

    /// Test hook: the cursor rests on citation `c_idx` on `page`, as `.on_hover` reports it.
    /// The card opens after the hover dwell.
    #[doc(hidden)]
    pub fn hover_citation_dwell_for_test(
        &mut self,
        page: usize,
        c_idx: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(hit) = self.doc_intel.citations_on_page(page).get(c_idx) else {
            return false;
        };
        let popover = ActiveReaderPopover::Citation {
            page_index: page,
            anchor_rect: hit.rect,
            raw_text: hit.raw_text.clone(),
            ref_indices: hit.ref_indices.clone(),
        };
        self.schedule_hover_popover(format!("cite:{page}:{c_idx}"), popover, None, cx);
        true
    }

    /// Test hook: the cursor leaves the hovered target, as `.on_hover` reports it.
    #[doc(hidden)]
    pub fn leave_hover_for_test(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_hover();
        self.popover_hit_hovered = false;
        self.schedule_unpinned_popover_hide(cx);
    }

    /// Test hook: click citation `c_idx` on `page`, pinning its card.
    #[doc(hidden)]
    pub fn pin_citation_for_test(
        &mut self,
        page: usize,
        c_idx: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(hit) = self.doc_intel.citations_on_page(page).get(c_idx) else {
            return false;
        };
        let popover = ActiveReaderPopover::Citation {
            page_index: page,
            anchor_rect: hit.rect,
            raw_text: hit.raw_text.clone(),
            ref_indices: hit.ref_indices.clone(),
        };
        self.pin_popover(format!("cite:{page}:{c_idx}"), popover, cx);
        true
    }

    /// Test hook: references the open citation card offers a "Go to reference" button for, as
    /// `(reference number, page of its entry in the bibliography)`.
    #[doc(hidden)]
    pub fn popover_go_to_reference_targets_for_test(&self) -> Vec<(usize, Option<usize>)> {
        match &self.active_popover {
            Some(ActiveReaderPopover::Citation { ref_indices, .. }) => self
                .resolve_popover_refs(ref_indices)
                .into_iter()
                .map(|r| (r.index, r.bib_page))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Test hook: press the card's "Go to reference" button for reference `ref_index`.
    #[doc(hidden)]
    pub fn press_go_to_reference_for_test(&mut self, ref_index: usize, cx: &mut Context<Self>) {
        self.handle_popover_action(PopoverAction::GoToReference(ref_index), cx);
    }

    /// Test hook: press the "Back" pill shown after a jump.
    #[doc(hidden)]
    pub fn press_back_from_reference_for_test(&mut self, cx: &mut Context<Self>) {
        self.go_back_from_reference(cx);
    }

    /// Test hook: `(page, index)` of the reference entry's page in the bibliography.
    #[doc(hidden)]
    pub fn reference_location_for_test(&self, ref_index: usize) -> Option<(usize, f32)> {
        let r = self
            .doc_analysis
            .references
            .iter()
            .find(|r| r.index == ref_index)?;
        Some((r.page_index?, r.rect?.y))
    }

    /// Test hook: page the next render will scroll to, with the vertical fraction on that page.
    #[doc(hidden)]
    pub fn pending_scroll_target_for_test(&self) -> Option<(usize, f32)> {
        self.pending_scroll_target
    }

    /// Test hook: the current (display) page.
    #[doc(hidden)]
    pub fn current_page_for_test(&self) -> usize {
        self.current_page
    }

    /// Test hook: whether a bibliography entry is currently highlighted, and on which page.
    #[doc(hidden)]
    pub fn jump_highlight_page_for_test(&self) -> Option<usize> {
        self.jump_highlight.first().map(|(p, _)| *p)
    }

    /// Test hook: active Reading View evidence highlight `(span_slot, byte_range)`.
    #[doc(hidden)]
    pub fn evidence_reading_highlight_for_test(&self) -> Option<(usize, std::ops::Range<usize>)> {
        self.evidence_reading_highlight.clone()
    }

    /// Test hook: whether Reading View is currently active.
    #[doc(hidden)]
    pub fn reading_view_for_test(&self) -> bool {
        self.reading_view
    }

    /// Test hook: directly toggle Reading View flag without switching through UI chrome.
    #[doc(hidden)]
    pub fn set_reading_view_for_test(&mut self, on: bool) {
        self.reading_view = on;
    }

    /// Test hook: whether the Find box is open.
    #[doc(hidden)]
    pub fn find_open_for_test(&self) -> bool {
        self.find_open
    }

    /// Test hook: whether the "Back" pill is available.
    #[doc(hidden)]
    pub fn can_go_back_for_test(&self) -> bool {
        !self.nav_back.is_empty()
    }

    /// Test hook: whether a hover card is open.
    #[doc(hidden)]
    pub fn has_open_popover_for_test(&self) -> bool {
        self.active_popover.is_some()
    }

    /// Test hook: simulate the mouse leaving the citation and entering the card's button area,
    /// then check the card is still there after the hide timer's generation check.
    #[doc(hidden)]
    pub fn move_mouse_onto_card_for_test(&mut self, cx: &mut Context<Self>) {
        self.popover_hit_hovered = false;
        self.schedule_unpinned_popover_hide(cx);
        self.popover_card_hovered = true;
        self.popover_hide_gen = self.popover_hide_gen.wrapping_add(1);
    }

    /// Test hook: whether the left sidebar is open.
    #[doc(hidden)]
    pub fn sidebar_open_for_test(&self) -> bool {
        self.sidebar_open
    }

    /// Test hook: id of the active left sidebar tab.
    #[doc(hidden)]
    pub fn sidebar_tab_id_for_test(&self) -> &'static str {
        self.sidebar_tab.id()
    }

    /// Test hook: open or close the left sidebar.
    #[doc(hidden)]
    pub fn set_sidebar_open_for_test(&mut self, open: bool, cx: &mut Context<Self>) {
        self.sidebar_open = open;
        self.persist_session();
        cx.notify();
    }

    /// Test hook: painted window bounds of a left sidebar tab button by id.
    #[doc(hidden)]
    pub fn sidebar_tab_bounds_for_test(&self, tab_id: &str) -> Option<Bounds<Pixels>> {
        self.sidebar_tab_bounds.borrow().get(tab_id).copied()
    }

    /// Test hook: painted window bounds of the main PDF canvas pane.
    #[doc(hidden)]
    pub fn pane_bounds_for_test(&self) -> Option<Bounds<Pixels>> {
        *self.pane_bounds.borrow()
    }

    /// Test hook: painted window bounds of the anchored PDF hover/preview card host.
    #[doc(hidden)]
    pub fn popover_bounds_for_test(&self) -> Option<Bounds<Pixels>> {
        *self.popover_bounds.borrow()
    }

    /// Test hook: normalized vertical coordinate of citation `c_idx` on `page`.
    #[doc(hidden)]
    pub fn citation_hit_y_for_test(&self, page: usize, c_idx: usize) -> Option<f32> {
        self.doc_intel.citations_on_page(page).get(c_idx).map(|h| h.rect.y)
    }

    /// Test hook: dispatch a former right-panel action into the reader view.
    #[doc(hidden)]
    pub fn right_panel_action_for_test(&mut self, action: RightPanelAction, cx: &mut Context<Self>) {
        self.handle_right_panel_action(action, cx);
    }

    /// Test hook: trigger the "Show in References" popover action for `ref_index`.
    #[doc(hidden)]
    pub fn show_reference_in_sidebar_for_test(&mut self, ref_index: usize, cx: &mut Context<Self>) {
        self.handle_popover_action(PopoverAction::ShowInReferences(ref_index), cx);
    }

    /// Test hook: total page count of the loaded document.
    #[doc(hidden)]
    pub fn page_count_for_test(&self) -> usize {
        self.page_count()
    }

    /// Test hook: cloned `Arc` to the loaded document's raw bytes (for verifying session lifecycle).
    #[doc(hidden)]
    pub fn document_bytes_for_test(&self) -> Option<Arc<Vec<u8>>> {
        self.doc.as_ref().map(|d| Arc::clone(&d.bytes))
    }

    /// Test hook: effective zoom level rendered on the last frame.
    #[doc(hidden)]
    pub fn effective_zoom_for_test(&self) -> f32 {
        self.last_effective_zoom
    }

    /// Test hook: current zoom mode (`"fit-width"`, `"fit-page"`, or `"custom"`).
    #[doc(hidden)]
    pub fn zoom_mode_for_test(&self) -> &'static str {
        match self.zoom_mode {
            ZoomMode::FitWidth => "fit-width",
            ZoomMode::FitPage => "fit-page",
            ZoomMode::Custom => "custom",
        }
    }

    /// Test hook: positive `(x, y)` scroll offset of the PDF canvas.
    #[doc(hidden)]
    pub fn canvas_scroll_offset_for_test(&self) -> (f32, f32) {
        let offset = self.canvas_scroll.offset();
        ((-f32::from(offset.x)).max(0.0), (-f32::from(offset.y)).max(0.0))
    }

    /// Test hook: window bounds of the PDF canvas scroll container.
    #[doc(hidden)]
    pub fn canvas_scroll_bounds_for_test(&self) -> Bounds<Pixels> {
        self.canvas_scroll.bounds()
    }

    /// Test hook: main-axis start coordinate of the row containing `disp_page`.
    #[doc(hidden)]
    pub fn page_scroll_top_for_test(&self, disp_page: usize) -> Option<f32> {
        let (_, geom) = self.pdf_layout_rc.as_ref()?;
        let row = geom.row_of_display_page(disp_page)?;
        geom.row_tops.get(row).copied()
    }

    /// Test hook: document anchor `(disp_page, frac)` at window y-coordinate `window_y`
    /// (or at the vertical middle of the canvas viewport when `None`).
    #[doc(hidden)]
    pub fn canvas_anchor_for_test(&self, window_y: Option<f32>) -> Option<(usize, f32)> {
        let (_, geom) = self.pdf_layout_rc.as_ref()?;
        let bounds = self.canvas_scroll.bounds();
        let offset = self.canvas_scroll.offset();
        let scroll_y = (-f32::from(offset.y)).max(0.0);
        let viewport_h = f32::from(bounds.size.height).max(0.0);
        let origin_y = f32::from(bounds.origin.y);
        let offset_in_view = window_y
            .map(|y| (y - origin_y).clamp(0.0, viewport_h))
            .unwrap_or(viewport_h / 2.0);
        let anchor = geom.anchor_at(scroll_y + offset_in_view)?;
        Some((anchor.disp_page, anchor.frac))
    }

    /// Test hook: move the PDF canvas vertical scroll offset to `y` without touching
    /// `current_page`, so the next render exercises natural scroll-to-page tracking.
    #[doc(hidden)]
    pub fn set_canvas_scroll_y_for_test(&mut self, y: f32, cx: &mut Context<Self>) {
        self.canvas_scroll.set_offset(point(px(0.), px(-y.max(0.0))));
        cx.notify();
    }

    /// Test hook: maximum vertical scroll distance of the PDF canvas.
    #[doc(hidden)]
    pub fn canvas_scroll_max_y_for_test(&self) -> f32 {
        f32::from(self.canvas_scroll.max_offset().y).max(0.0)
    }

    /// Test hook: current elastic overscroll stretch of the PDF canvas, in pixels.
    #[doc(hidden)]
    pub fn pdf_overscroll_stretch_for_test(&self) -> f32 {
        self.pdf_elastic.stretch()
    }

    /// Test hook: current elastic overscroll stretch of the Reading View, in pixels.
    #[doc(hidden)]
    pub fn reading_overscroll_stretch_for_test(&self) -> f32 {
        self.reading_elastic.stretch()
    }

    /// Test hook: maximum vertical scroll distance of the Reading View.
    #[doc(hidden)]
    pub fn reading_scroll_max_y_for_test(&self) -> f32 {
        f32::from(self.reading_scroll.max_offset().y).max(0.0)
    }

    /// Test hook: window bounds of the Reading View scroll container.
    #[doc(hidden)]
    pub fn reading_scroll_bounds_for_test(&self) -> Bounds<Pixels> {
        self.reading_scroll.bounds()
    }

    /// Test hook: manually move the Reading View vertical scroll offset to `y`.
    #[doc(hidden)]
    pub fn set_reading_scroll_y_for_test(&mut self, y: f32, cx: &mut Context<Self>) {
        crate::reading_view::clear_pending_reading_jump(&self.reading_ref_bounds);
        let max_y = f32::from(self.reading_scroll.max_offset().y).max(0.0);
        let clamped = if max_y > 0.0 {
            y.clamp(0.0, max_y)
        } else {
            y.max(0.0)
        };
        self.reading_scroll.set_offset(point(px(0.), px(-clamped)));
        self.last_scroll_y = clamped;
        cx.notify();
    }

    /// Test hook: switch the PDF scroll mode (vertical, horizontal, wrapped).
    #[doc(hidden)]
    pub fn set_scroll_mode_for_test(&mut self, mode: ScrollMode, cx: &mut Context<Self>) {
        self.set_scroll_mode(mode, cx);
    }

    /// Test hook: open the left sidebar directly on the Thumbnails tab.
    #[doc(hidden)]
    pub fn open_thumbnails_for_test(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = true;
        self.sidebar_tab = SidebarTab::Thumbnails;
        cx.notify();
    }

    /// Test hook: positive vertical scroll offset of the sidebar thumbnail list.
    #[doc(hidden)]
    pub fn thumbs_scroll_offset_for_test(&self) -> f32 {
        (-f32::from(self.sidebar_scroll.offset().y)).max(0.0)
    }

    /// Test hook: manually move the sidebar thumbnail list vertical scroll offset to `y`.
    #[doc(hidden)]
    pub fn set_thumbs_scroll_y_for_test(&mut self, y: f32, cx: &mut Context<Self>) {
        self.sidebar_scroll.set_offset(point(px(0.), px(-y.max(0.0))));
        cx.notify();
    }

    /// Test hook: focus the reader's root focus handle for keyboard shortcut tests.
    #[doc(hidden)]
    pub fn focus_for_test(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_reader(window, cx);
    }

    /// Test hook: toggle the in-document Find bar state directly.
    #[doc(hidden)]
    pub fn set_find_open_for_test(&mut self, open: bool, cx: &mut Context<Self>) {
        self.find_open = open;
        self.needs_find_focus = false;
        cx.notify();
    }

    /// Test hook: open Find as Ctrl+F does.
    #[doc(hidden)]
    pub fn open_find_for_test(&mut self, cx: &mut Context<Self>) {
        self.open_find(cx);
    }

    /// Test hook: type `query` into the toolbar Find field.
    #[doc(hidden)]
    pub fn type_find_query_for_test(&mut self, query: &str, cx: &mut Context<Self>) {
        self.find_input
            .update(cx, |inp, cx| inp.set_text(query.to_owned(), cx));
        self.find_ui.results_open = true;
        self.run_find(query.to_owned(), cx);
    }

    /// Test hook: each Find match as (page index, its sentence, the marked text).
    #[doc(hidden)]
    pub fn find_matches_for_test(&self) -> Vec<(usize, String, String)> {
        self.find_matches
            .iter()
            .map(|m| {
                let marked = m.snippet.get(m.snippet_match.clone()).unwrap_or("").to_owned();
                (m.page, m.snippet.clone(), marked)
            })
            .collect()
    }

    /// Test hook: the query in the toolbar Find field and the active match index.
    #[doc(hidden)]
    pub fn find_state_for_test(&self, cx: &App) -> (bool, String, usize) {
        (
            self.find_open,
            self.find_input.read(cx).text().to_owned(),
            self.active_match_idx,
        )
    }

    /// Test hook: current zoom factor of the open Reading View lightbox (`None` = Fit).
    #[doc(hidden)]
    pub fn lightbox_zoom_for_test(&self) -> Option<f32> {
        self.reading_lightbox.as_ref().and_then(|lb| lb.zoom)
    }

    /// Test hook: whether a Reading View figure/table lightbox is currently open.
    #[doc(hidden)]
    pub fn reading_lightbox_open_for_test(&self) -> bool {
        self.reading_lightbox.is_some()
    }

    /// Test hook: current clamped Reading View body font size in CSS px.
    #[doc(hidden)]
    pub fn reading_font_size_for_test(&self) -> f32 {
        self.reading_options.clamped_font_size()
    }

    /// Test hook: open an image figure in the Reading View lightbox with a synthetic bitmap.
    #[doc(hidden)]
    pub fn open_image_lightbox_for_test(
        &mut self,
        label: String,
        caption: String,
        page_index: usize,
        width: u32,
        height: u32,
        cx: &mut Context<Self>,
    ) {
        let rgba = image::RgbaImage::from_pixel(
            width.max(1),
            height.max(1),
            image::Rgba([40, 100, 180, 255]),
        );
        let render_img = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            rgba
        )]));
        self.reading_lightbox_scroll
            .set_offset(point(px(0.), px(0.)));
        self.reading_lightbox = Some(ReadingLightbox {
            label,
            caption,
            page_index,
            image: Some(render_img),
            table: None,
            zoom: None,
        });
        cx.notify();
    }

    /// Test hook: open a structured table in the Reading View lightbox.
    #[doc(hidden)]
    pub fn open_table_lightbox_for_test(
        &mut self,
        label: String,
        caption: String,
        page_index: usize,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        let headers = headers.into_iter().map(|h| (h, false)).collect();
        let rows = rows
            .into_iter()
            .map(|r| r.into_iter().map(|c| (c, false)).collect())
            .collect();
        self.open_reading_table(label, caption, page_index, headers, rows, cx);
    }

    fn handle_reading_view_action(&mut self, action: ReadingViewAction, cx: &mut Context<Self>) {
        match action {
            ReadingViewAction::SetFont(font) => {
                self.reading_elastic.reset();
                self.reading_options.font_family = font;
                self.persist_session();
                cx.notify();
            }
            ReadingViewAction::SetFontSize(sz) => {
                self.reading_elastic.reset();
                self.reading_options.font_size = sz.clamp(
                    ReadingViewOptions::MIN_FONT_SIZE,
                    ReadingViewOptions::MAX_FONT_SIZE,
                );
                self.reading_font_size = self.reading_options.font_size;
                self.persist_session();
                cx.notify();
            }
            ReadingViewAction::SetMeasure(w) => {
                self.reading_elastic.reset();
                self.reading_options.max_width = if w <= 0.0 || w >= 1400.0 {
                    ReadingViewOptions::MEASURE_FULL
                } else {
                    w.clamp(560.0, 1280.0)
                };
                self.persist_session();
                cx.notify();
            }
            ReadingViewAction::ClickCitation(idx) => {
                self.sidebar_open = true;
                self.sidebar_tab = SidebarTab::References;
                self.expanded_ref_index = Some(idx);
                self.persist_session();
                cx.notify();
            }
            ReadingViewAction::ClickFigureMention { label, page_index } => {
                // Stay in Reading View and enlarge the figure in place.
                self.open_reading_figure(&label, page_index, cx);
            }
            ReadingViewAction::OpenTable {
                label,
                caption,
                page_index,
                headers,
                rows,
            } => {
                self.open_reading_table(label, caption, page_index, headers, rows, cx);
            }
            ReadingViewAction::AskAiFigure {
                label,
                caption,
                page_index,
            } => {
                self.ask_ai_from_figure(&label, &caption, page_index, cx);
            }
            ReadingViewAction::AskAiTable {
                label,
                caption,
                page_index,
                headers,
                rows,
            } => {
                self.ask_ai_from_table(label.as_deref(), &caption, page_index, &headers, &rows, cx);
            }
            ReadingViewAction::AskAiSection { title, page_index } => {
                self.ask_ai_from_section(&title, page_index, cx);
            }
            ReadingViewAction::ZoomLightbox(factor) => {
                self.lightbox_zoom_by(factor, cx);
            }
            ReadingViewAction::ResetLightboxZoom => {
                self.lightbox_reset_zoom(cx);
            }
            hover_or_figure @ (ReadingViewAction::HoverCitation { .. }
            | ReadingViewAction::HoverFigure { .. }
            | ReadingViewAction::PreviewInternalLink { .. }
            | ReadingViewAction::ClickInternalLink { .. }
            | ReadingViewAction::PreviewExternalLink { .. }
            | ReadingViewAction::ClickExternalLink { .. }
            | ReadingViewAction::HoverEnd
            | ReadingViewAction::CardHover(_)
            | ReadingViewAction::Popover(_)
            | ReadingViewAction::DismissPopover
            | ReadingViewAction::OpenFigure { .. }
            | ReadingViewAction::CloseFigure
            | ReadingViewAction::ScrollActivity
            | ReadingViewAction::SelectionStart { .. }
            | ReadingViewAction::SelectionUpdate { .. }
            | ReadingViewAction::SelectionEnd { .. }
            | ReadingViewAction::SelectionClear
            | ReadingViewAction::ReadAloudFromSelection) => {
                self.handle_reading_overlay_action(hover_or_figure, cx);
            }
            ReadingViewAction::JumpToPdfPage(page) => {
                self.jump_to_pdf_page(page, cx);
            }
            ReadingViewAction::RecogniseText => self.offer_recognition(cx),
        }
    }

    fn resolve_popover_refs(&self, indices: &[usize]) -> Vec<PopoverRefView> {
        indices
            .iter()
            .filter_map(|&idx| {
                self.doc_analysis
                    .references
                    .iter()
                    .find(|r| r.index == idx)
                    .map(|r| {
                        let author = r
                            .authors
                            .first()
                            .map(|a| {
                                if r.authors.len() > 1 {
                                    format!("{a} et al.")
                                } else {
                                    a.clone()
                                }
                            })
                            .unwrap_or_default();
                        let parts: Vec<&str> = [
                            (!author.is_empty()).then_some(author.as_str()),
                            r.year.as_deref(),
                            r.venue.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        PopoverRefView {
                            index: r.index,
                            title: r.title.clone(),
                            meta: parts.join(" · "),
                            doi: r.doi.clone(),
                            in_library_key: r.in_library_key.clone(),
                            bib_page: r.page_index,
                        }
                    })
            })
            .collect()
    }

    fn schedule_find_debounce(&mut self, query: String, cx: &mut Context<Self>) {
        self.find_debounce_gen = self.find_debounce_gen.wrapping_add(1);
        let debounce_gen = self.find_debounce_gen;
        self.pending_find_query = Some(query);
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.find_debounce_gen == debounce_gen
                    && let Some(q) = view.pending_find_query.take()
                {
                    view.run_find(q, cx);
                }
            });
        })
        .detach();
    }

    fn cancel_find_debounce(&mut self) {
        self.find_debounce_gen = self.find_debounce_gen.wrapping_add(1);
        self.pending_find_query = None;
    }

    fn flush_pending_find(&mut self, cx: &mut Context<Self>) {
        if let Some(q) = self.pending_find_query.take() {
            self.find_debounce_gen = self.find_debounce_gen.wrapping_add(1);
            self.run_find(q, cx);
        }
    }

    fn run_find(&mut self, query: String, cx: &mut Context<Self>) {
        self.cancel_find_debounce();
        self.find_query = query.clone();
        self.active_match_idx = 0;
        if self.doc.is_some() {
            self.ensure_find_index(cx);
            self.find_matches = self.search_find_index(&crate::find_text::normalize_query(&query));
            self.find_ui
                .results_scroll
                .scroll_to_item(0, gpui::ScrollStrategy::Top);
            if !self.find_matches.is_empty() {
                self.jump_to_find_match(0, cx);
                return;
            }
        } else {
            self.find_matches.clear();
        }
        cx.notify();
    }

    pub(crate) fn step_find(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.pending_find_query.is_some() {
            self.flush_pending_find(cx);
            if delta >= 0 {
                return;
            }
        }
        let len = self.find_matches.len();
        if len == 0 {
            return;
        }
        let next = ((self.active_match_idx as isize + delta).rem_euclid(len as isize)) as usize;
        self.jump_to_find_match(next, cx);
    }

    pub(crate) fn jump_to_find_match(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.find_matches.len() {
            return;
        }
        self.reset_all_elastic();
        self.active_match_idx = idx;
        self.find_ui
            .results_scroll
            .scroll_to_item(idx, gpui::ScrollStrategy::Nearest);
        let m = self.find_matches[idx].clone();
        if self.reading_view {
            let count = self.page_count();
            if count > 0 {
                self.current_page = self
                    .display_page_for_raw(m.page)
                    .unwrap_or_else(|| m.page.min(count - 1));
                self.sync_active_page_label(cx);
            }
            self.pending_scroll_target = None;
            if !self.reading_tier_a_loading && self.doc.is_some() {
                self.ensure_reading_figures();
                self.reading_cache.borrow_mut().ensure_model(
                    &self.title,
                    self.doc.as_deref(),
                    &self.reading_figures_cache,
                    self.doc_intel.links_by_page.as_slice(),
                );
            }
            let target = self.reading_cache.borrow().resolve_search_match(&m);
            if let Some(target) = target
                && let Some(new_y) = request_reading_child_jump_at(
                    &self.reading_ref_bounds,
                    &self.reading_scroll,
                    target.child_index,
                    target.intra_frac,
                    false,
                )
            {
                self.last_scroll_y = new_y;
            }
            cx.notify();
            return;
        }
        let page = m.page;
        let y_frac = m
            .rects
            .first()
            .map(|r| (r.y - 0.18).clamp(0.0, 0.85))
            .unwrap_or(0.0);
        self.go_to_page_at(page, y_frac, cx);
    }

    pub(crate) fn clear_find_query(&mut self, cx: &mut Context<Self>) {
        self.cancel_find_debounce();
        self.find_query.clear();
        self.find_matches.clear();
        self.active_match_idx = 0;
        self.find_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.sidebar_find_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    fn effective_zoom(&self, viewport_w: f32, viewport_h: f32) -> f32 {
        let Some(doc) = &self.doc else {
            return self.zoom;
        };
        let raw_cur = self.raw_page_index(self.current_page);
        let (pw, ph) = doc.rotated_dims(raw_cur, self.effective_page_rotation(raw_cur));
        let inline_sidebar = self.sidebar_open && viewport_w >= 760.0;
        let pad_x = if viewport_w < 540.0 { 12.0 } else { CANVAS_PAD_X };
        let avail_w = (viewport_w
            - if inline_sidebar { SIDEBAR_WIDTH } else { 0.0 }
            - pad_x * 2.0)
            .max(200.0);
        let avail_h = (viewport_h - 110.0).max(240.0);

        match self.zoom_mode {
            ZoomMode::Custom => self.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
            ZoomMode::FitWidth => {
                let target_pts = if self.spread_mode.is_two_up() {
                    pw * 2.0 + SPREAD_GAP / CSS_PER_PT
                } else {
                    pw
                };
                ((avail_w / (target_pts * CSS_PER_PT)).clamp(MIN_ZOOM, MAX_ZOOM) * 100.0).round()
                    / 100.0
            }
            ZoomMode::FitPage => {
                let zw = avail_w
                    / ((if self.spread_mode.is_two_up() {
                        pw * 2.0 + SPREAD_GAP / CSS_PER_PT
                    } else {
                        pw
                    }) * CSS_PER_PT);
                let zh = avail_h / (ph * CSS_PER_PT);
                ((zw.min(zh)).clamp(MIN_ZOOM, MAX_ZOOM) * 100.0).round() / 100.0
            }
        }
    }

    fn make_render_key(&self, raw_page: usize, render_scale: f32) -> RenderKey {
        let rot = self.effective_page_rotation(raw_page);
        RenderKey {
            page: raw_page,
            scale_x100: (render_scale * 100.0).round().max(10.0) as u32,
            rotation: rot,
            appearance: self.appearance,
        }
    }

    fn install_rendered_page(&mut self, key: RenderKey, image: Arc<RenderImage>) {
        // Evict any older-scale entries for this same page from `rendered_pages`.
        let older_keys: Vec<RenderKey> = self
            .rendered_pages
            .keys()
            .copied()
            .filter(|k| k.page == key.page && *k != key)
            .collect();
        for old_key in older_keys {
            if let Some(old_img) = self.rendered_pages.remove(&old_key) {
                self.enqueue_gpu_drop(old_img);
            }
        }
        if let Some(replaced) = self.rendered_pages.insert(key, image) {
            self.enqueue_gpu_drop(replaced);
        }
        if let Some(stale) = self.stale_page_cache.remove(&key.page) {
            self.enqueue_gpu_drop(stale);
        }
        if !self.first_page_traced {
            self.first_page_traced = true;
            zn_ui_theme::telemetry::trace_mark(
                "pdf_first_page_ready",
                &format!("{} p{}", self.attachment_key, key.page),
            );
        }
        self.trim_page_cache();
    }

    fn add_active_popover_desired_pages(&mut self) {
        let Some(pop) = self.active_popover.as_ref() else {
            return;
        };
        self.desired_render_pages.insert(pop.anchor_info().0);
        match pop {
            ActiveReaderPopover::InternalLink {
                target_page,
                first_page,
                last_page,
                ..
            } => {
                self.desired_render_pages.insert(*target_page);
                for p in *first_page..=*last_page {
                    self.desired_render_pages.insert(p);
                }
            }
            ActiveReaderPopover::FigureMention { target_page, .. } => {
                self.desired_render_pages.insert(*target_page);
            }
            ActiveReaderPopover::Supplementary {
                target_page: Some(target_page),
                ..
            } => {
                self.desired_render_pages.insert(*target_page);
            }
            _ => {}
        }
    }

    fn should_notify_page_render(&self, raw_page: usize) -> bool {
        if self.desired_render_pages.contains(&raw_page) {
            return true;
        }
        if let Some((first, last)) = self.link_card_page_range() {
            if (first..=last).contains(&raw_page) {
                return true;
            }
        }
        let (vis_lo, vis_hi) = self.visible_raw_page_window();
        let (lo, hi) = if vis_lo <= vis_hi {
            (vis_lo, vis_hi)
        } else {
            (vis_hi, vis_lo)
        };
        (lo..=hi).contains(&raw_page)
    }

    fn schedule_visible_renders(
        &mut self,
        prioritized_raw_pages: &[usize],
        render_scale: f32,
        cx: &mut Context<Self>,
    ) {
        if self.doc.is_none() || prioritized_raw_pages.is_empty() {
            return;
        }
        self.desired_render_pages.clear();
        self.desired_render_pages
            .extend(prioritized_raw_pages.iter().copied());
        self.add_active_popover_desired_pages();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let desired = &self.desired_render_pages;
            let pending = &mut self.pending_pages;
            pdf_virtualize::prune_obsolete_render_queue(&mut self.render_queue, |(key, _)| {
                let keep = desired.contains(&key.page);
                if !keep {
                    pending.remove(key);
                }
                keep
            });
            let mut next_queue: Vec<(RenderKey, f32)> =
                Vec::with_capacity(prioritized_raw_pages.len() + self.render_queue.len());
            let mut seen: HashSet<RenderKey> =
                HashSet::with_capacity(prioritized_raw_pages.len() + self.render_queue.len());
            for &raw_page in prioritized_raw_pages {
                let key = self.make_render_key(raw_page, render_scale);
                if !self.rendered_pages.contains_key(&key)
                    && !self.pending_pages.contains(&key)
                    && seen.insert(key)
                {
                    next_queue.push((key, render_scale));
                }
            }
            // Keep any remaining desired non-duplicate queued requests (e.g. active internal
            // link-card pages) behind newly prioritized visible and adjacent preload pages.
            for (key, scale) in self.render_queue.drain(..) {
                if self.desired_render_pages.contains(&key.page)
                    && !self.rendered_pages.contains_key(&key)
                    && !self.pending_pages.contains(&key)
                    && seen.insert(key)
                {
                    next_queue.push((key, scale));
                }
            }
            self.render_queue = next_queue;
            self.pump_render_queue(cx);
        }
        #[cfg(target_arch = "wasm32")]
        {
            for &raw_page in prioritized_raw_pages {
                self.ensure_page_rendered(raw_page, render_scale, cx);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn pump_render_queue(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            self.render_queue.clear();
            return;
        };
        let bytes = Arc::clone(&doc.bytes);
        if !self.desired_render_pages.is_empty() {
            let desired = &self.desired_render_pages;
            let pending = &mut self.pending_pages;
            pdf_virtualize::prune_obsolete_render_queue(&mut self.render_queue, |(key, _)| {
                let keep = desired.contains(&key.page);
                if !keep {
                    pending.remove(key);
                }
                keep
            });
        }
        let limit = max_parallel_page_renders();
        let cache_gen = self.cache_generation;
        while self.active_render_tasks < limit && !self.render_queue.is_empty() {
            let (key, render_scale) = self.render_queue.remove(0);
            if self.rendered_pages.contains_key(&key) || self.pending_pages.contains(&key) {
                continue;
            }
            self.pending_pages.insert(key);
            self.active_render_tasks += 1;
            let bytes = Arc::clone(&bytes);
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        rasterize_page(&bytes, key.page, render_scale, key.rotation, key.appearance)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.active_render_tasks = view.active_render_tasks.saturating_sub(1);
                    if view.cache_generation == cache_gen {
                        view.pending_pages.remove(&key);
                        if let Some(image) = result {
                            view.install_rendered_page(key, image);
                            if view.should_notify_page_render(key.page) {
                                cx.notify();
                            }
                        }
                    }
                    view.pump_render_queue(cx);
                });
            })
            .detach();
        }
    }

    fn ensure_page_rendered(&mut self, raw_page: usize, render_scale: f32, cx: &mut Context<Self>) {
        if self.doc.is_none() {
            return;
        }
        self.desired_render_pages.insert(raw_page);
        let key = self.make_render_key(raw_page, render_scale);
        if self.rendered_pages.contains_key(&key) || self.pending_pages.contains(&key) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.render_queue.iter().any(|(k, _)| *k == key) {
                self.render_queue.push((key, render_scale));
            }
            self.pump_render_queue(cx);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let Some(doc) = &self.doc else {
                return;
            };
            self.pending_pages.insert(key);
            let bytes = Arc::clone(&doc.bytes);
            let cache_gen = self.cache_generation;
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        rasterize_page(&bytes, key.page, render_scale, key.rotation, key.appearance)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.cache_generation != cache_gen {
                        return;
                    }
                    view.pending_pages.remove(&key);
                    if let Some(image) = result {
                        view.install_rendered_page(key, image);
                        if view.should_notify_page_render(key.page) {
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn trim_page_cache(&mut self) {
        let visible_window = self.visible_raw_page_window();
        let card = self.link_card_page_range();
        let app = self.appearance;
        let base_rot = self.rotation;
        let page_rotations = &self.page_rotations;
        trim_page_caches(
            &mut self.rendered_pages,
            &mut self.stale_page_cache,
            &mut self.pending_gpu_drops,
            visible_window,
            card,
            app,
            |page| (base_rot + page_rotations.get(&page).copied().unwrap_or(0)) % 360,
        );
    }

    fn refresh_tile_doc_registration(&mut self) {
        if self.tile_doc_id != 0 {
            crate::pdf_engine::unregister_tile_doc(self.tile_doc_id);
            self.tile_cache.invalidate_doc(self.tile_doc_id);
            self.tile_doc_id = 0;
        }
        if let Some(doc) = self.doc.as_ref()
            && !doc.bytes.is_empty()
        {
            self.tile_doc_id =
                crate::pdf_engine::register_tile_doc(Arc::clone(&doc.bytes), doc.password());
        }
    }

    fn ensure_tile_progress_pump(&mut self, cx: &mut Context<Self>) {
        if self.tile_poll_active {
            return;
        }
        self.tile_poll_active = true;
        let mut last_rendered = self.tile_cache.stats().rendered;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        #[cfg(target_arch = "wasm32")]
                        let stepped = view.tile_cache.step_one_tile();
                        #[cfg(not(target_arch = "wasm32"))]
                        let stepped = false;
                        let st = view.tile_cache.stats();
                        let active = st.in_flight > 0 || st.queued > 0;
                        let completed_advanced = st.rendered != last_rendered;
                        last_rendered = st.rendered;
                        if !active && !stepped {
                            view.tile_poll_active = false;
                            cx.notify();
                            return false;
                        }
                        if stepped || completed_advanced {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether the current page is drawn at full resolution. Until then, its thumbnail can stand in for it.
    pub fn shows_page(&self) -> bool {
        let page = self.raw_page_index(self.current_page);
        self.rendered_pages.keys().any(|key| key.page == page)
    }

    fn cached_page(&self, raw_page: usize, render_scale: f32) -> Option<Arc<RenderImage>> {
        let rot = self.effective_page_rotation(raw_page);
        let exact = RenderKey {
            page: raw_page,
            scale_x100: (render_scale * 100.0).round().max(10.0) as u32,
            rotation: rot,
            appearance: self.appearance,
        };
        if let Some(hit) = self.rendered_pages.get(&exact) {
            return Some(Arc::clone(hit));
        }
        // During progressive zoom, keep the scaled previous bitmap visible until the crisp
        // rasterization at the new scale lands.
        if let Some(stale) = self.stale_page_cache.get(&raw_page) {
            return Some(Arc::clone(stale));
        }
        self.rendered_pages
            .iter()
            .find(|(k, _)| k.page == raw_page && k.rotation == rot && k.appearance == self.appearance)
            .map(|(_, v)| Arc::clone(v))
    }

    /// Look up a cached thumbnail for `raw_page` to display as an immediate low-res preview on
    /// cold pages during fast scrolling while full-resolution rasterization is still in flight.
    fn cached_thumbnail_for_raw_page(&self, raw_page: usize) -> Option<Arc<RenderImage>> {
        let rot = self.effective_page_rotation(raw_page);
        let exact = ThumbKey {
            page: raw_page,
            rotation: rot,
            appearance: self.appearance,
        };
        if let Some(hit) = self.thumb_cache.get(&exact) {
            return Some(Arc::clone(hit));
        }
        self.thumb_cache
            .iter()
            .find(|(k, _)| k.page == raw_page && k.rotation == rot)
            .or_else(|| self.thumb_cache.iter().find(|(k, _)| k.page == raw_page))
            .map(|(_, img)| Arc::clone(img))
    }

    pub(crate) fn sync_visible_thumbnail_pages(&mut self, display_range: std::ops::Range<usize>) {
        let page_order = &self.page_order;
        self.thumb_queue.set_visible_pages(
            display_range
                .map(|display_page| page_order.get(display_page).copied().unwrap_or(display_page)),
        );
    }

    pub(crate) fn ensure_thumbnail_rendered(&mut self, display_page: usize, cx: &mut Context<Self>) {
        if self.doc.is_none() {
            return;
        }
        let raw_page = self.raw_page_index(display_page);
        let rot = self.effective_page_rotation(raw_page);
        let key = ThumbKey {
            page: raw_page,
            rotation: rot,
            appearance: self.appearance,
        };
        if self.thumb_cache.contains_key(&key) {
            return;
        }
        self.thumb_queue.enqueue(key);
        self.pump_thumb_queue(cx);
    }

    fn pump_thumb_queue(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        let doc = Arc::clone(doc);
        let doc_bytes_ptr = Arc::as_ptr(&doc.bytes) as usize;
        while let Some((job_gen, key)) = self.thumb_queue.pop_next() {
            if self.thumb_cache.contains_key(&key) {
                self.thumb_queue.complete_job(job_gen, key);
                continue;
            }
            let (pw, _) = doc.rotated_dims(key.page, key.rotation);
            let thumb_scale = (180.0 / pw).clamp(0.15, 0.65);
            let bytes = Arc::clone(&doc.bytes);
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let result = cx
                    .background_executor()
                    .spawn_with_priority(gpui::Priority::Low, async move {
                        rasterize_page(&bytes, key.page, thumb_scale, key.rotation, key.appearance)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    let accepted = view.thumb_queue.complete_job(job_gen, key);
                    let same_doc = view
                        .doc
                        .as_ref()
                        .is_some_and(|d| Arc::as_ptr(&d.bytes) as usize == doc_bytes_ptr);
                    if accepted
                        && same_doc
                        && view.appearance == key.appearance
                        && view.effective_page_rotation(key.page) == key.rotation
                        && let Some(image) = result
                    {
                        if let Some(old) = view.thumb_cache.insert(key, image) {
                            view.enqueue_gpu_drop(old);
                        }
                        if view.thumb_queue.schedule_coalesced_notify() {
                            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                                cx.background_executor()
                                    .timer(READER_THUMB_NOTIFY_COALESCE)
                                    .await;
                                let _ = this.update(cx, |view, cx| {
                                    if view.thumb_queue.fire_coalesced_notify() {
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    view.pump_thumb_queue(cx);
                });
            })
            .detach();
        }
    }

    pub(crate) fn cached_thumbnail(&self, display_page: usize) -> Option<Arc<RenderImage>> {
        let raw_page = self.raw_page_index(display_page);
        let key = ThumbKey {
            page: raw_page,
            rotation: self.effective_page_rotation(raw_page),
            appearance: self.appearance,
        };
        self.thumb_cache.get(&key).cloned()
    }

    /// Return the best immediately available thumbnail image for `display_page`:
    /// 1. Exact `(raw_page, rot, appearance)` hit in `self.thumb_cache`.
    /// 2. Already-rendered full-page bitmap in `self.rendered_pages` (or `self.stale_page_cache`
    ///    when rotation and appearance match) for frame-0 zero-pop-in reuse.
    /// 3. Stale-appearance fallback from `self.thumb_cache`.
    pub(crate) fn best_instant_thumbnail(&self, display_page: usize) -> Option<Arc<RenderImage>> {
        if let Some(hit) = self.cached_thumbnail(display_page) {
            return Some(hit);
        }
        let raw_page = self.raw_page_index(display_page);
        let rot = self.effective_page_rotation(raw_page);
        select_best_instant_thumbnail(
            &self.thumb_cache,
            &self.rendered_pages,
            &self.stale_page_cache,
            raw_page,
            rot,
            self.appearance,
            self.last_canvas_appearance == self.appearance
                && self.last_canvas_rotation == self.rotation,
        )
    }

    fn render_toolbar(
        &mut self,
        theme: &ThemeTokens,
        eff_zoom: f32,
        viewport_w: f32,
        viewport_h: f32,
        is_narrow_vp: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let eff_w = viewport_w / theme.scale.max(0.75);
        let sidebar_active = if is_narrow_vp {
            self.narrow_sidebar_open
        } else {
            self.sidebar_open
        };

        let plugin_buttons: Vec<zn_ui_state::PluginReaderButton> = {
            let st = self.state.read(cx);
            st.plugins
                .reader_buttons
                .iter()
                .filter(|btn| {
                    st.plugins
                        .plugins
                        .iter()
                        .find(|p| p.id == btn.plugin_id)
                        .map_or(true, |p| p.enabled)
                })
                .cloned()
                .collect()
        };

        let layout = ToolbarLayout::compute_with_plugins(
            eff_w,
            self.find_open,
            self.reading_view,
            true,
            plugin_buttons.len(),
        );
        if !layout.show_overflow_toggle {
            self.narrow_tools_open = false;
        }
        let is_narrow = layout.narrow_density;
        let is_compact = layout.compact_labels;

        let count = self.page_count();
        let page_display = if count == 0 {
            "0 / 0".to_owned()
        } else {
            format!("{} / {}", self.current_page + 1, count)
        };
        let zoom_label = if self.reading_view {
            if let Some(lb) = self.reading_lightbox.as_ref() {
                match lb.zoom {
                    None => zn_ui_theme::tr(zn_i18n::MsgId::ReaderZoomFitShort).to_string(),
                    Some(z) => format!("{}%", (z * 100.0).round() as i32),
                }
            } else {
                let pct = ((self.reading_options.clamped_font_size()
                    / ReadingViewOptions::default().font_size)
                    * 100.0)
                    .round() as i32;
                format!("{pct}%")
            }
        } else {
            match self.zoom_mode {
                ZoomMode::FitWidth => {
                    if is_compact {
                        zn_i18n::t(zn_i18n::MsgId::ReaderZoomFitShort).to_string()
                    } else {
                        zn_i18n::t(zn_i18n::MsgId::ReaderZoomFitWidth).to_string()
                    }
                }
                ZoomMode::FitPage => {
                    if is_compact {
                        zn_i18n::t(zn_i18n::MsgId::ReaderZoomPageShort).to_string()
                    } else {
                        zn_i18n::t(zn_i18n::MsgId::ReaderZoomFitPage).to_string()
                    }
                }
                ZoomMode::Custom => format!("{}%", (eff_zoom * 100.0).round() as i32),
            }
        };
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let active_tool_color =
            parse_hex_color(ZOTERO_COLORS[self.tool_color_idx % ZOTERO_COLORS.len()].1)
                .unwrap_or(theme.amber);

        // The page readout, or the box to type a page number into (a click, or Ctrl+Alt+G).
        let page_readout = div()
            .id("reader-page-number")
            .debug_selector(|| "reader-page-number".into())
            .flex()
            .flex_none()
            .h(px(26.))
            .min_w(px(if is_narrow { 44. } else { 58. }))
            .items_center()
            .justify_center()
            .px(px(if is_narrow { 5. } else { 8. }))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_size(px(11.5 * theme.scale))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.foreground)
            .whitespace_nowrap();
        let page_readout = match &self.page_box {
            Some(page) => page_readout.w(px(64.)).child(page.input.clone()),
            None => page_readout
                .cursor_pointer()
                .tooltip(toolbar_tooltip(zn_ui_state::platform_keys(
                    &zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipGoToPage),
                )))
                .on_click(cx.listener(|this, _, window, cx| this.open_page_box(window, cx)))
                .child(page_display),
        };

        // Left group: sidebar toggle + page navigation
        let left_group = div()
            .debug_selector(|| "reader-toolbar-left".into())
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(if is_narrow { 2. } else { 4. }))
            .child(
                icon_button(
                    "reader-toggle-sb",
                    "panel-left",
                    if is_narrow { 28. } else { 32. },
                    16.,
                    sidebar_active,
                    false,
                    theme,
                )
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::A11yToggleSidebar)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if is_narrow_vp {
                        this.narrow_sidebar_open = !this.narrow_sidebar_open;
                    } else {
                        this.sidebar_open = !this.sidebar_open;
                        this.persist_session();
                    }
                    cx.notify();
                })),
            )
            .when(!is_narrow, |d| d.child(v_divider(18., theme)))
            .child(
                icon_button(
                    "reader-prev-page",
                    "chevron-up",
                    if is_narrow { 24. } else { 28. },
                    15.,
                    false,
                    false,
                    theme,
                )
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePreviousPage)))
                .on_click(cx.listener(|this, _, _, cx| this.step_page(-1, cx))),
            )
            .child(page_readout)
            .child(
                icon_button(
                    "reader-next-page",
                    "chevron-down",
                    if is_narrow { 24. } else { 28. },
                    15.,
                    false,
                    false,
                    theme,
                )
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneNextPage)))
                .on_click(cx.listener(|this, _, _, cx| this.step_page(1, cx))),
            );

        // Fit toggle button (primary in normal/medium tiers; moved to overflow tray in narrow density)
        let fit_toggle_btn = icon_button(
            "reader-fit-toggle",
            "maximize-2",
            28.,
            15.,
            self.zoom_mode != ZoomMode::Custom,
            false,
            theme,
        )
        .debug_selector(|| "reader-fit-toggle".into())
        .tooltip(toolbar_tooltip(if self.reading_view {
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipResetZoom)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipToggleFit)
        }))
        .on_click(cx.listener(|this, _, window, cx| {
            this.focus_reader(window, cx);
            if this.reading_view && this.reading_lightbox.is_some() {
                this.lightbox_reset_zoom(cx);
            } else if this.reading_view {
                this.reading_reset_zoom(cx);
            } else {
                this.toggle_fit_mode(cx);
            }
        }));

        // Spread segmented toggle: Single | Spread (2-up)
        let is_single = self.spread_mode == SpreadMode::None;
        let show_spread_labels = !is_compact;
        let spread_toggle = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .h(px(26.))
            .rounded(px(theme.radius_md))
            .bg(theme.muted)
            .border_1()
            .border_color(theme.border_soft)
            .p(px(2.))
            .gap(px(2.))
            .child(
                div()
                    .id("reader-spread-single")
                    .debug_selector(|| "reader-spread-single".into())
                    .flex()
                    .flex_none()
                    .h(px(20.))
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .when(is_single, |d| {
                        d.bg(theme.background).shadow(theme.sm_shadow())
                    })
                    .when(!is_single, |d| d.hover(move |s| s.bg(hover_bg)))
                    .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipSinglePage)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_spread_mode(SpreadMode::None, cx);
                    }))
                    .child(icon(
                        "rectangle-vertical",
                        12.,
                        if is_single {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .when(show_spread_labels, |d| {
                        d.child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(if is_single {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_single {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderSingle)),
                        )
                    }),
            )
            .child(
                div()
                    .id("reader-spread-2up")
                    .debug_selector(|| "reader-spread-2up".into())
                    .flex()
                    .flex_none()
                    .h(px(20.))
                    .items_center()
                    .gap(px(4.))
                    .px(px(6.))
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .when(!is_single, |d| {
                        d.bg(theme.background).shadow(theme.sm_shadow())
                    })
                    .when(is_single, |d| d.hover(move |s| s.bg(hover_bg)))
                    .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderSpread2Up)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_spread_mode(SpreadMode::Odd, cx);
                    }))
                    .child(icon(
                        "columns-2",
                        12.,
                        if !is_single {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .when(show_spread_labels, |d| {
                        d.child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(if !is_single {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if !is_single {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderSpread2Up)),
                        )
                    }),
            );

        // Secondary page/view tools (Tier 3a overflow items)
        let secondary_page_tools: Vec<AnyElement> = vec![
            icon_button(
                "reader-rotate-ccw",
                "rotate-ccw",
                28.,
                15.,
                false,
                false,
                theme,
            )
            .debug_selector(|| "reader-rotate-ccw".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipRotateCcw)))
            .on_click(cx.listener(|this, _, _, cx| this.rotate_current_page(-90, cx)))
            .into_any_element(),
            icon_button(
                "reader-rotate-cw",
                "rotate-cw",
                28.,
                15.,
                self.rotation != 0
                    || self
                        .page_rotations
                        .get(&self.raw_page_index(self.current_page))
                        .copied()
                        .unwrap_or(0)
                        != 0,
                false,
                theme,
            )
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipRotateCw)))
            .on_click(cx.listener(|this, _, _, cx| this.rotate_current_page(90, cx)))
            .into_any_element(),
            icon_button(
                "reader-page-ops-toggle",
                "layers",
                28.,
                15.,
                self.page_ops_menu_open,
                self.page_ops_menu_open,
                theme,
            )
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipPageOps)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.page_ops_menu_open = !this.page_ops_menu_open;
                cx.notify();
            }))
            .into_any_element(),
            icon_button(
                "reader-appearance",
                self.appearance.icon_name(),
                28.,
                15.,
                self.appearance != PageAppearance::Normal,
                false,
                theme,
            )
            .debug_selector(|| "reader-appearance".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipPageColors)))
            .on_click(cx.listener(|this, _, _, cx| this.cycle_appearance(cx)))
            .into_any_element(),
            spread_toggle.into_any_element(),
            icon_button(
                "reader-scroll-mode",
                if self.scroll_mode.is_horizontal() {
                    "columns-2"
                } else {
                    "rows-3"
                },
                28.,
                15.,
                self.scroll_mode != ScrollMode::Vertical,
                false,
                theme,
            )
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipScrollMode)))
            .on_click(cx.listener(|this, _, _, cx| {
                let next = match this.scroll_mode {
                    ScrollMode::Vertical => ScrollMode::Horizontal,
                    ScrollMode::Horizontal => ScrollMode::Wrapped,
                    ScrollMode::Wrapped => ScrollMode::Vertical,
                };
                this.set_scroll_mode(next, cx);
            }))
            .into_any_element(),
        ];

        // Annotation tools + color swatch (Tier 3b overflow items)
        let annotation_tools: Vec<AnyElement> = vec![
            icon_button(
                "reader-tool-hl",
                "highlighter",
                28.,
                15.,
                self.active_tool == Some(AnnotationTool::Highlight),
                self.active_tool == Some(AnnotationTool::Highlight),
                theme,
            )
            .debug_selector(|| "reader-tool-hl".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipHighlightText)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Highlight, cx)))
            .into_any_element(),
            icon_button(
                "reader-tool-note",
                "sticky-note",
                28.,
                15.,
                self.active_tool == Some(AnnotationTool::Note),
                self.active_tool == Some(AnnotationTool::Note),
                theme,
            )
            .debug_selector(|| "reader-tool-note".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipAddNote)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Note, cx)))
            .into_any_element(),
            icon_button(
                "reader-tool-ul",
                "underline",
                28.,
                15.,
                self.active_tool == Some(AnnotationTool::Underline),
                self.active_tool == Some(AnnotationTool::Underline),
                theme,
            )
            .debug_selector(|| "reader-tool-ul".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipUnderlineText)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Underline, cx)))
            .into_any_element(),
            icon_button(
                "reader-tool-area",
                "square-dashed",
                28.,
                15.,
                self.active_tool == Some(AnnotationTool::Area),
                self.active_tool == Some(AnnotationTool::Area),
                theme,
            )
            .debug_selector(|| "reader-tool-area".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipSelectArea)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Area, cx)))
            .into_any_element(),
            icon_button(
                "reader-tool-ink",
                "pen-tool",
                28.,
                15.,
                self.active_tool == Some(AnnotationTool::Ink),
                self.active_tool == Some(AnnotationTool::Ink),
                theme,
            )
            .debug_selector(|| "reader-tool-ink".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipDrawInk)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Ink, cx)))
            .into_any_element(),
            icon_button(
                "reader-tool-eraser",
                "eraser",
                28.,
                15.,
                self.active_tool == Some(AnnotationTool::Eraser),
                self.active_tool == Some(AnnotationTool::Eraser),
                theme,
            )
            .debug_selector(|| "reader-tool-eraser".into())
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipEraser)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tool(AnnotationTool::Eraser, cx)))
            .into_any_element(),
            div()
                .id("reader-tool-color")
                .debug_selector(|| "reader-tool-color".into())
                .flex()
                .flex_none()
                .size(px(26.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .relative()
                .when(!self.color_menu_open, |d| {
                    d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipAnnotColor)))
                })
                .on_click(cx.listener(|this, _, _, cx| this.cycle_tool_color(cx)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.color_menu_open = true;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .size(px(12.))
                        .rounded_full()
                        .bg(active_tool_color)
                        .border_1()
                        .border_color(with_alpha(theme.foreground, 0.25)),
                )
                .when(self.color_menu_open, |d| {
                    d.child(
                        div().absolute().top(relative(1.)).left_0().child(
                            gpui::deferred(
                                gpui::anchored()
                                    .offset(point(px(0.), px(6.)))
                                    .snap_to_window_with_margin(px(8.))
                                    .child(self.render_color_menu(theme, cx)),
                            )
                            .with_priority(1),
                        ),
                    )
                })
                .into_any_element(),
        ];

        let plugin_tool_elements: Vec<AnyElement> = plugin_buttons
            .into_iter()
            .enumerate()
            .map(|(idx, pbtn)| {
                let icon_name = if pbtn.icon.trim().is_empty() {
                    "puzzle".to_owned()
                } else {
                    pbtn.icon.clone()
                };
                let label = pbtn.label.clone();
                let plugin_id = pbtn.plugin_id.clone();
                let action_id = pbtn.id.clone();
                div()
                    .id(SharedString::from(format!("reader-plugin-btn-{idx}")))
                    .flex()
                    .flex_none()
                    .h(px(26.))
                    .items_center()
                    .gap(px(5.))
                    .px(px(8.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let pid = plugin_id.clone();
                        let aid = action_id.clone();
                        this.state.update(cx, |s, cx| {
                            #[cfg(not(target_arch = "wasm32"))]
                            s.sync_plugin_reader_state();
                            s.run_menu_action(
                                MenuAction::RunPluginAction {
                                    plugin_id: pid,
                                    action_id: aid,
                                },
                                cx,
                            );
                        });
                    }))
                    .child(icon(&icon_name, 13., theme.primary_deep))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .into_any_element()
            })
            .collect();

        // Print button (in primary right_group when secondary tools fit; otherwise in overflow tray)
        let print_btn = if layout.overflow_secondary_tools {
            icon_button("reader-print-btn", "printer", 28., 14., false, false, theme)
                .debug_selector(|| "reader-print-btn".into())
                .tooltip(toolbar_tooltip(zn_ui_state::platform_keys(
                    &zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipPrint),
                )))
                .on_click(cx.listener(|this, _, _, cx| this.print_document(cx)))
                .into_any_element()
        } else {
            div()
                .id("reader-print-btn")
                .debug_selector(|| "reader-print-btn".into())
                .flex()
                .flex_none()
                .h(px(28.))
                .when(is_compact, |d| d.w(px(30.)).justify_center())
                .items_center()
                .gap(px(5.))
                .when(!is_compact, |d| d.px(px(8.)))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .tooltip(toolbar_tooltip(zn_ui_state::platform_keys(
                    &zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipPrint),
                )))
                .on_click(cx.listener(|this, _, _, cx| this.print_document(cx)))
                .child(icon("printer", 14., theme.muted_foreground))
                .when(!is_compact, |d| {
                    d.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderPrint)),
                    )
                })
                .into_any_element()
        };

        // Read Aloud button (in primary right_group except in narrow density)
        let read_aloud_btn = icon_button(
            "reader-read-aloud",
            "speech",
            if is_narrow { 28. } else { 30. },
            15.,
            self.read_aloud_open(),
            false,
            theme,
        )
        .debug_selector(|| "reader-read-aloud".into())
        .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipReadAloud)))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_read_aloud(cx)))
        .into_any_element();

        let mut overflow_items: Vec<AnyElement> = Vec::new();
        let mut fit_toggle_opt = Some(fit_toggle_btn.into_any_element());
        let mut secondary_page_opt = Some(secondary_page_tools);
        let mut annotation_tools_opt = Some(annotation_tools);
        let mut plugin_tools_opt = Some(plugin_tool_elements);
        let mut print_btn_opt = Some(print_btn);
        let mut read_aloud_btn_opt = Some(read_aloud_btn);

        // Center group: zoom (+ fitting tool groups). Overflow is hidden as a hard
        // collision barrier so center controls can never paint over left/right groups.
        let mut center_group = div()
            .debug_selector(|| "reader-toolbar-center".into())
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(if is_narrow { 2. } else { 4. }))
            .child(
                icon_button(
                    "reader-zoom-out",
                    "zoom-out",
                    if is_narrow { 26. } else { 30. },
                    15.,
                    false,
                    false,
                    theme,
                )
                .debug_selector(|| "reader-zoom-out".into())
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipZoomOut)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus_reader(window, cx);
                    if this.reading_view && this.reading_lightbox.is_some() {
                        this.lightbox_zoom_by(1.0 / 1.2, cx);
                    } else if this.reading_view {
                        this.reading_zoom_by(1.0 / 1.15, cx);
                    } else {
                        this.zoom_by(1.0 / 1.15, eff_zoom, cx);
                    }
                })),
            )
            .child(
                div()
                    .id("reader-zoom-readout")
                    .debug_selector(|| "reader-zoom-readout".into())
                    .flex()
                    .flex_none()
                    .h(px(26.))
                    .min_w(px(if is_narrow {
                        38.
                    } else if is_compact {
                        44.
                    } else {
                        60.
                    }))
                    .items_center()
                    .justify_center()
                    .px(px(if is_narrow {
                        4.
                    } else if is_compact {
                        5.
                    } else {
                        6.
                    }))
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipCycleZoom)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus_reader(window, cx);
                        if this.reading_view && this.reading_lightbox.is_some() {
                            this.lightbox_reset_zoom(cx);
                        } else if this.reading_view {
                            this.reading_reset_zoom(cx);
                        } else {
                            this.cycle_zoom_readout(cx);
                        }
                    }))
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.secondary_foreground)
                    .whitespace_nowrap()
                    .child(zoom_label),
            )
            .child(
                icon_button(
                    "reader-zoom-in",
                    "zoom-in",
                    if is_narrow { 26. } else { 30. },
                    15.,
                    false,
                    false,
                    theme,
                )
                .debug_selector(|| "reader-zoom-in".into())
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipZoomIn)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus_reader(window, cx);
                    if this.reading_view && this.reading_lightbox.is_some() {
                        this.lightbox_zoom_by(1.2, cx);
                    } else if this.reading_view {
                        this.reading_zoom_by(1.15, cx);
                    } else {
                        this.zoom_by(1.15, eff_zoom, cx);
                    }
                })),
            );

        if layout.overflow_fit_and_read_aloud {
            if let Some(btn) = fit_toggle_opt.take() {
                overflow_items.push(btn);
            }
        } else if let Some(btn) = fit_toggle_opt.take() {
            center_group = center_group.child(btn);
        }

        if layout.overflow_secondary_tools {
            if let Some(items) = secondary_page_opt.take() {
                overflow_items.extend(items);
            }
        } else if let Some(items) = secondary_page_opt.take() {
            center_group = center_group.child(v_divider(18., theme)).children(items);
        }

        if layout.overflow_annotation_tools {
            if let Some(items) = annotation_tools_opt.take() {
                if !overflow_items.is_empty() {
                    overflow_items.push(v_divider(18., theme).into_any_element());
                }
                overflow_items.extend(items);
            }
        } else if let Some(items) = annotation_tools_opt.take() {
            center_group = center_group.child(v_divider(18., theme)).children(items);
        }

        if layout.overflow_secondary_tools {
            if let Some(btn) = print_btn_opt.take() {
                overflow_items.push(btn);
            }
            if layout.overflow_fit_and_read_aloud {
                if let Some(btn) = read_aloud_btn_opt.take() {
                    overflow_items.push(btn);
                }
            }
            if let Some(plugins) = plugin_tools_opt.take() {
                if !plugins.is_empty() {
                    overflow_items.push(v_divider(18., theme).into_any_element());
                    overflow_items.extend(plugins);
                }
            }
        } else if let Some(plugins) = plugin_tools_opt.take() {
            if !plugins.is_empty() {
                center_group = center_group.child(v_divider(18., theme)).children(plugins);
            }
        }

        // Right group: Print (when inline) + Read aloud (when inline) + Find + Reading view (+ overflow toggle)
        let mut right_group = div()
            .debug_selector(|| "reader-toolbar-right".into())
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(if is_narrow { 3. } else { 6. }));

        if let Some(btn) = print_btn_opt.take() {
            right_group = right_group.child(btn);
        }

        if let Some(btn) = read_aloud_btn_opt.take() {
            right_group = right_group.child(btn);
        }

        // Find: the field inline when it fits, with the list of matches dropping down under
        // it; otherwise a button whose field and list drop down over the page, so the toolbar
        // never has to make room for it.
        let viewport = (viewport_w, viewport_h);
        let find_zone = if layout.inline_find {
            div()
                .relative()
                .flex_none()
                .child(self.render_find_field(false, theme, cx))
                .children(self.render_find_dropdown(false, theme, viewport, cx))
        } else {
            div()
                .relative()
                .flex_none()
                .child(
                    icon_button(
                        "reader-find-open",
                        "search",
                        if is_narrow { 28. } else { 30. },
                        15.,
                        self.find_open,
                        false,
                        theme,
                    )
                    .debug_selector(|| "reader-find-open".into())
                    .tooltip(toolbar_tooltip(zn_ui_theme::tf(
                        zn_i18n::MsgId::ReaderTipFindInDoc,
                        &[(
                            "shortcut",
                            zn_i18n::Arg::Text(&self.state.read(cx).shortcuts.display("reader.find")),
                        )],
                    )))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.find_open {
                            this.close_find(window, cx);
                        } else {
                            this.open_find(cx);
                        }
                    })),
                )
                .when(layout.find_dropdown, |d| {
                    d.children(self.render_find_dropdown(true, theme, viewport, cx))
                })
        };
        right_group = right_group.child(find_zone);

        // Reading view button (icon-only with tooltip when compact/narrow)
        let reading_on = self.reading_view;
        let show_reading_label = !is_compact;
        let reading_btn = div()
            .id("reader-reading-view")
            .debug_selector(|| "reader-reading-view".into())
            .flex()
            .flex_none()
            .h(px(if is_narrow { 28. } else { 32. }))
            .when(!show_reading_label, |d| {
                d.w(px(if is_narrow { 28. } else { 30. }))
            })
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(if reading_on {
                theme.foreground
            } else {
                theme.input
            })
            .when(show_reading_label, |d| d.px(px(10.)))
            .cursor_pointer()
            .when(reading_on, |d| d.bg(theme.accent))
            .hover(move |s| s.bg(hover_bg))
            .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadingView)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.set_reading_view(!this.reading_view, cx);
            }))
            .child(icon(
                "book-open-text",
                15.,
                if reading_on {
                    theme.foreground
                } else {
                    theme.muted_foreground
                },
            ))
            .when(show_reading_label, |d| {
                d.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadingView)),
                )
            });

        right_group = right_group.child(reading_btn);

        if layout.show_overflow_toggle {
            let tools_active = self.narrow_tools_open
                || (layout.overflow_annotation_tools && self.active_tool.is_some());
            right_group = right_group.child(
                icon_button(
                    "reader-narrow-tools-toggle",
                    "ellipsis",
                    28.,
                    15.,
                    tools_active,
                    self.narrow_tools_open,
                    theme,
                )
                .debug_selector(|| "reader-narrow-tools-toggle".into())
                .tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderTipMoreTools)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.narrow_tools_open = !this.narrow_tools_open;
                    cx.notify();
                })),
            );
        }

        let primary_row = div()
            .id("reader-toolbar-primary")
            .debug_selector(|| "reader-toolbar-primary".into())
            .flex()
            .flex_none()
            .flex_row_dir(theme.dir)
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .h(px(42.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.topbar)
            .px(px(if is_narrow { 6. } else { 12. }))
            .gap(px(if is_narrow { 4. } else { 6. }))
            .child(left_group)
            .child(center_group)
            .child(right_group);

        let mut wrapper = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .child(primary_row);

        if let Some(bar) = self.render_read_aloud_bar(theme, eff_w < 640.0, cx) {
            wrapper = wrapper.child(bar);
        }
        if let Some(bar) = self.render_recognition_bar(theme, cx) {
            wrapper = wrapper.child(bar);
        }

        if layout.show_overflow_toggle && self.narrow_tools_open && !overflow_items.is_empty() {
            wrapper = wrapper.child(
                div()
                    .id("reader-toolbar-secondary")
                    .debug_selector(|| "reader-toolbar-secondary".into())
                    .flex()
                    .flex_none()
                    .flex_row()
                    .flex_wrap()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(4.))
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.topbar)
                    .px(px(8.))
                    .py(px(5.))
                    .children(overflow_items),
            );
        }

        wrapper
    }

    #[allow(clippy::too_many_arguments)]
    fn render_floating_annotation_bar(
        &self,
        theme: &ThemeTokens,
        norm_in_pane: NormalizedRect,
        anchor_y_px: f32,
        anchor_h_px: f32,
        pane_w: f32,
        pane_h: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let sel = self.selection.as_ref()?;
        if sel.dragging {
            return None;
        }
        if sel.rects.is_empty() && !sel.is_note_pin {
            return None;
        }

        let hover_bg = with_alpha(theme.foreground, 0.06);
        let save_hover = with_alpha(theme.primary, 0.90);
        let snippet = if sel.is_note_pin {
            zn_ui_theme::tf(
                zn_i18n::MsgId::ReaderStickyNotePage,
                &[("page", zn_i18n::Arg::Int((sel.page_index + 1) as i64))],
            )
            .to_string()
        } else {
            let trimmed = sel.text.trim();
            if trimmed.is_empty() {
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ReaderSelectionPage,
                    &[("page", zn_i18n::Arg::Int((sel.page_index + 1) as i64))],
                )
                .to_string()
            } else {
                format!("“{}”", safe_truncate_chars(trimmed, 34))
            }
        };

        let mut swatch_row = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(4.));

        for (idx, (name, hex)) in ZOTERO_COLORS.iter().enumerate() {
            let col = parse_hex_color(hex).unwrap_or(theme.amber);
            let is_active = self.tool_color_idx == idx;
            swatch_row = swatch_row.child(
                div()
                    .id(SharedString::from(format!("reader-float-color-{name}")))
                    .flex()
                    .flex_none()
                    .size(px(22.))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .when(is_active, |d| {
                        d.border_1().border_color(theme.primary)
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.commit_selection_annotation(idx, cx);
                    }))
                    .child(
                        div()
                            .size(px(14.))
                            .rounded_full()
                            .bg(col)
                            .border_1()
                            .border_color(with_alpha(theme.foreground, 0.22)),
                    ),
            );
        }

        let comment_open = self.selection_comment_open;
        let has_sel_text = !sel.is_note_pin && !sel.text.trim().is_empty();
        let ai_chat_enabled = self.state.read(cx).ai_chat.enabled;
        let cite_quote = sel.text.trim().to_owned();
        let cite_page_idx = sel.page_index;
        let cite_hover_bg = theme.primary_soft;
        let translate = cfg!(not(target_arch = "wasm32")) && has_sel_text && !sel.is_placeholder;
        let max_bar_w = (pane_w - 16.).max(180.);
        let scale = theme.scale.max(1.);
        let ask_ai = has_sel_text && ai_chat_enabled;
        let controls = if has_sel_text {
            516. + if translate { 94. } else { 0. } + if ask_ai { 84. } else { 0. }
        } else {
            310.
        };
        let bar_w = (controls * scale + if translate { 164. } else { 192. }).min(max_bar_w);
        // The preview gets only the space left by real font metrics, padding and
        // gaps. Never use an estimated text width as its flex basis.
        let spare = bar_w / scale - controls;
        let compact = spare < 54.;
        let icons_only = spare < -116.;
        let fit_reading = self.reading_view && !comment_open && sel.translation.is_none();
        let actions = div()
            .debug_selector(|| "reader-float-actions".into())
            .flex()
            .flex_row()
            .flex_wrap()
            .when(!self.reading_view, |d| d.flex_1())
            .when(self.reading_view, |d| d.flex_initial())
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .when(!self.reading_view && spare >= 108., |row| {
                row.child(
                    div()
                        .debug_selector(|| "reader-float-preview".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.secondary_foreground)
                        .child(snippet),
                )
                .child(v_divider(16., theme))
            })
            .child(swatch_row)
            .child(v_divider(16., theme))
            .when(has_sel_text, |row| {
                row.child(
                    div()
                        .id("reader-float-copy")
                        .flex()
                        .flex_none()
                        .h(px(24.))
                        .items_center()
                        .gap(px(4.))
                        .px(px(7.))
                        .rounded(px(theme.radius_sm))
                        .when(icons_only, |d| {
                            d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::CommonCopy)))
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.copy_selection_text(cx);
                        }))
                        .child(icon("copy", 12., theme.foreground))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.foreground)
                                .whitespace_nowrap()
                                .when(icons_only, |d| d.hidden())
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonCopy)),
                        ),
                )
            })
            .when(has_sel_text, |row| {
                row.child(
                    div()
                        .id("reader-float-cite-quote")
                        .debug_selector(|| "reader-float-cite-quote".into())
                        .flex()
                        .flex_none()
                        .h(px(24.))
                        .items_center()
                        .gap(px(4.))
                        .px(px(7.))
                        .rounded(px(theme.radius_sm))
                        .when(icons_only, |d| {
                            d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::SettingsSecCite)))
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(cite_hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.cite_quote_from_reader(&cite_quote, cite_page_idx, cx);
                        }))
                        .child(icon("quote", 12., theme.primary_deep))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .when(icons_only, |d| d.hidden())
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsSecCite)),
                        ),
                )
            })
            .when(translate, |row| row.child(self.translation_button(theme, cx)))
            .when(has_sel_text && ai_chat_enabled, |row| {
                row.child(
                    div()
                        .id("reader-float-ask-ai")
                        .debug_selector(|| "reader-float-ask-ai".into())
                        .flex()
                        .flex_none()
                        .h(px(24.))
                        .items_center()
                        .gap(px(4.))
                        .px(px(7.))
                        .rounded(px(theme.radius_sm))
                        .when(icons_only, |d| {
                            d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAskAi)))
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(cite_hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.ask_ai_from_selection(cx);
                            this.clear_selection(cx);
                        }))
                        .child(icon("sparkles", 12., theme.primary))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .when(icons_only, |d| d.hidden())
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAskAi)),
                        ),
                )
            })
            .when(has_sel_text, |row| {
                if self.reading_view {
                    row.child(
                        div()
                            .id("reading-selection-read-aloud")
                            .debug_selector(|| "reading-selection-read-aloud".into())
                            .flex()
                            .flex_none()
                            .h(px(24.))
                            .items_center()
                            .gap(px(4.))
                            .px(px(7.))
                            .rounded(px(theme.radius_sm))
                            .when(compact, |d| {
                                d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderRead)))
                            })
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.handle_reading_view_action(
                                    ReadingViewAction::ReadAloudFromSelection,
                                    cx,
                                );
                            }))
                            .child(icon("volume", 12., theme.foreground))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .when(compact, |d| d.hidden())
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderRead)),
                            ),
                    )
                } else {
                    row.child(
                        div()
                            .id("reader-float-read-aloud")
                            .flex()
                            .flex_none()
                            .h(px(24.))
                            .items_center()
                            .gap(px(4.))
                            .px(px(7.))
                            .rounded(px(theme.radius_sm))
                            .when(compact, |d| {
                                d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadFromHere)))
                            })
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.read_aloud_from_selection(cx);
                            }))
                            .child(icon("speech", 12., theme.foreground))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .when(compact, |d| d.hidden())
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderReadFromHere)),
                            ),
                    )
                }
            })
            .child(
                div()
                    .id("reader-float-add-comment")
                    .debug_selector(|| "reader-add-comment".into())
                    .flex()
                    .flex_none()
                    .h(px(24.))
                    .items_center()
                    .gap(px(4.))
                    .px(px(7.))
                    .rounded(px(theme.radius_sm))
                    .when(compact, |d| {
                        d.tooltip(toolbar_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAddComment)))
                    })
                    .cursor_pointer()
                    .when(comment_open, |d| d.bg(theme.primary_soft))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.selection_comment_open = !this.selection_comment_open;
                        if this.selection_comment_open {
                            let fh = this.selection_comment_input.read(cx).focus_handle(cx);
                            window.focus(&fh, cx);
                        }
                        cx.notify();
                    }))
                    .child(icon(
                        "message-square-plus",
                        12.,
                        if comment_open {
                            theme.primary
                        } else {
                            theme.foreground
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(if comment_open {
                                theme.primary
                            } else {
                                theme.foreground
                            })
                            .whitespace_nowrap()
                            .when(compact, |d| d.hidden())
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderAddComment)),
                    ),
            );
        // Keep Close outside the wrapping group. Even if a very narrow pane
        // requires a second line of tools, Close stays at the top right.
        let top_row = div()
            .id("reader-float-native-toolbar")
            .debug_selector(|| "reader-float-native-toolbar".into())
            .flex()
            .flex_row()
            .flex_nowrap()
            .flex_none()
            .when(!fit_reading, |d| d.w_full())
            .items_start()
            .gap(px(6.))
            .child(actions)
            .child(
                icon_button("reader-float-close", "x", 22., 12., false, false, theme)
                    .debug_selector(|| "reader-float-close".into())
                    .mt(px(1.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.clear_selection(cx);
                    })),
            );

        let mut bar = div()
            .when(!fit_reading, |d| d.w(px(bar_w)))
            .max_w(px(bar_w))
            .occlude()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(top_row);

        #[cfg(not(target_arch = "wasm32"))]
        let plugin_actions_shown = if !self.reading_view && has_sel_text {
            if let Some(actions) = self.render_plugin_popup_actions(theme, cx) {
                bar = bar.child(actions);
                true
            } else { false }
        } else { false };
        #[cfg(target_arch = "wasm32")]
        let plugin_actions_shown = false;

        let hidden_labels = if icons_only {
            220.
        } else if compact {
            155.
        } else {
            0.
        };
        let rows = ((controls - hidden_labels) * scale / bar_w).ceil().max(1.);
        let mut est_bar_h = if comment_open { 86. } else { 44. } + (rows - 1.) * 30.;
        if plugin_actions_shown {
            est_bar_h += 34.;
        }
        if let Some(panel) = &sel.translation {
            let above = anchor_y_px - 18.;
            let below = pane_h - anchor_y_px - anchor_h_px - 18.;
            let line = 21. * theme.scale;
            let body_h = (above.max(below) - est_bar_h - 44.)
                .min(210. * theme.scale)
                .max(line * 2.);
            est_bar_h += 44. + ((panel.lines(bar_w, theme.scale) + 1.) * line).min(body_h);
            bar = bar.child(self.translation_panel(panel, body_h, bar_w, theme, cx));
        }

        if comment_open {
            let color_idx = self.tool_color_idx;
            bar = bar.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .pt(px(4.))
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .child(self.selection_comment_input.clone()),
                    )
                    .child(
                        div()
                            .id("reader-float-save-comment")
                            .flex()
                            .flex_none()
                            .h(px(28.))
                            .items_center()
                            .px(px(10.))
                            .rounded(px(theme.radius_md))
                            .bg(theme.primary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(save_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.commit_selection_annotation(color_idx, cx);
                            }))
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_foreground)
                            .gap(px(4.))
                            .child(icon("save", 11., theme.primary_foreground))
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonSave)),
                    ),
            );
        }

        let placement = place_floating_card(norm_in_pane, pane_w, pane_h, bar_w, est_bar_h);
        let placed_above = placement.placed_above
            || (anchor_y_px + anchor_h_px + est_bar_h + 16. > pane_h
                && anchor_y_px > pane_h - anchor_y_px - anchor_h_px);
        let mut host = div()
            .absolute()
            .left(px(placement.left))
            .max_w(px((pane_w - placement.left - 8.0).max(200.0)));
        if placed_above {
            let bottom_offset =
                (pane_h - (anchor_y_px - 8.0)).clamp(8.0, (pane_h - est_bar_h - 8.).max(8.));
            host = host.bottom(px(bottom_offset));
        } else {
            let top_offset =
                (anchor_y_px + anchor_h_px + 8.0).clamp(8.0, (pane_h - est_bar_h - 8.).max(8.));
            host = host.top(px(top_offset));
        }

        Some(host.child(bar))
    }

    fn render_nav_history_pills(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.nav_back.is_empty() && self.nav_forward.is_empty() {
            return None;
        }
        let back_hover = theme.muted;
        let fwd_hover = theme.muted;
        let has_back = !self.nav_back.is_empty();
        let has_forward = !self.nav_forward.is_empty();
        Some(
            div()
                .absolute()
                .bottom(px(16.))
                .left(px(16.))
                .flex()
                .flex_row()
                .gap(px(8.))
                .when(has_forward, |d| {
                    d.child(
                        div()
                            .id("reader-forward")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .h(px(30.))
                            .px(px(12.))
                            .rounded_full()
                            .bg(theme.card)
                            .border_1()
                            .border_color(theme.border)
                            .shadow(theme.primary_shadow())
                            .cursor_pointer()
                            .hover(move |s| s.bg(fwd_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.go_forward(cx);
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderForward)),
                            )
                            .child(icon("arrow-right", 13., theme.foreground)),
                    )
                })
                .when(has_back, |d| {
                    d.child(
                        div()
                            .id("reader-back-from-reference")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .h(px(30.))
                            .px(px(12.))
                            .rounded_full()
                            .bg(theme.card)
                            .border_1()
                            .border_color(theme.border)
                            .shadow(theme.primary_shadow())
                            .cursor_pointer()
                            .hover(move |s| s.bg(back_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.go_back_from_reference(cx);
                            }))
                            .child(icon("arrow-left", 13., theme.foreground))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ReaderBack)),
                            ),
                    )
                }),
        )
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.flush_pending_gpu_drops(window);
        // Reading View hover cards / enlarged figures never outlive the Reading View.
        self.drop_stale_reading_overlays();
        // Focus deferred inputs once they are mounted in the element tree.
        if self.pdf_password_required && !self.loading && self.needs_password_focus {
            let fh = self.pdf_password_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            self.needs_password_focus = false;
        }
        if self.find_open && self.needs_find_focus {
            let fh = self.find_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            self.needs_find_focus = false;
        }
        if std::mem::take(&mut self.find_ui.refocus_reader) {
            window.focus(&self.focus_handle, cx);
        }
        if self.sidebar_open
            && self.sidebar_tab == SidebarTab::FindResults
            && self.needs_sidebar_find_focus
        {
            let fh = self.sidebar_find_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            self.needs_sidebar_find_focus = false;
        }
        if self.popup_editing_comment && self.needs_popup_comment_focus {
            let fh = self.popup_comment_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            self.needs_popup_comment_focus = false;
        }

        if !self.reading_view && self.translations.bilingual {
            self.translations.stop();
            self.reading_cache.borrow_mut().reset_translation_layout();
        }
        let theme = cx.global::<ThemeTokens>().clone();
        let vp = window.viewport_size();
        let raw_vp_w = f32::from(vp.width);
        let vp_w = if raw_vp_w.is_finite() && raw_vp_w > 0.0 {
            // The reader's own width: it can share the window with other panes.
            (raw_vp_w - self.width_beside.get()).max(240.0)
        } else {
            1024.0
        };
        let vp_h = f32::from(vp.height).max(320.0);
        let is_narrow_vp = vp_w < 760.0;
        if is_narrow_vp != self.last_viewport_narrow {
            self.last_viewport_narrow = is_narrow_vp;
            self.narrow_sidebar_open = false;
            if !is_narrow_vp {
                self.narrow_tools_open = false;
            }
        }
        let show_inline_sidebar = !is_narrow_vp && self.sidebar_open;
        let show_overlay_sidebar = is_narrow_vp && self.narrow_sidebar_open;
        if ((show_inline_sidebar || show_overlay_sidebar)
            && matches!(self.sidebar_tab, SidebarTab::References | SidebarTab::CitedBy))
            || self.active_popover.is_some()
        {
            self.ensure_refs_matched_to_library(cx);
        }

        let dpr = window.scale_factor().clamp(1.0, 2.5);
        let eff_zoom = self.effective_zoom(vp_w, vp_h);
        self.last_effective_zoom = eff_zoom;
        let thumbs_shown = (show_inline_sidebar || show_overlay_sidebar)
            && self.sidebar_tab == SidebarTab::Thumbnails;
        if !thumbs_shown {
            // Shown again, the thumbnails start by scrolling to the current page.
            self.thumbs_followed_page = None;
        }

        let toolbar = self.render_toolbar(&theme, eff_zoom, vp_w, vp_h, is_narrow_vp, cx);

        let body = if self.loading {
            let status_label = if self.pdf_password_required {
                zn_ui_theme::tr(zn_i18n::MsgId::ReaderUnlockingPdf)
            } else {
                // "PDF", or the file type an extension opens ("DjVu").
                let kind = zn_ui_state::reader_type_label("", self.file_path.as_deref());
                SharedString::from(zn_i18n::tf(
                    zn_i18n::MsgId::ReaderOpeningDoc,
                    &[("kind", zn_i18n::Arg::Ltr(&kind))],
                ))
            };
            div()
                .flex()
                .flex_1()
                .flex_col()
                .min_h_0()
                .w_full()
                .items_center()
                .overflow_hidden()
                .bg(theme.muted)
                .px(px(24.))
                .pt(px(20.))
                .gap(px(16.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(icon("file-text", 15., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(status_label),
                        ),
                )
                .child(zn_ui_theme::skeleton::page_frame(1.0, 1.294, 720.0, &theme))
                .child(zn_ui_theme::skeleton::page_frame(1.0, 1.294, 720.0, &theme))
        } else if let Some(message) = self.load_error.clone() {
            self.render_load_error(&theme, message)
        } else if self.pdf_password_required {
            self.render_password_prompt(&theme, cx)
        } else {
            let mut row = div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex_row_dir(theme.dir);

            let build_sidebar = |this: &mut Self, cx: &mut Context<Self>| {
                let sb_scroll = this.sidebar_scroll.clone();
                let controls = SidebarAnnotationsControls {
                    filter_color: this.annot_filter_color.clone(),
                    tagging_annotation_id: this.tagging_annotation_id.clone(),
                    tag_input: Some(this.annot_tag_input.clone()),
                    can_save_to_pdf: this.doc.is_some(),
                    on_filter_color: Rc::new(|this, col, cx| {
                        this.annot_filter_color = col;
                        cx.notify();
                    }),
                    on_toggle_tag_editor: Rc::new(|this, ann_id, window, cx| {
                        this.tagging_annotation_id = ann_id;
                        if this.tagging_annotation_id.is_some() {
                            this.annot_tag_input.update(cx, |i, cx| i.set_text("", cx));
                            let fh = this.annot_tag_input.read(cx).focus_handle(cx);
                            window.focus(&fh, cx);
                        }
                        cx.notify();
                    }),
                    on_add_tag: Rc::new(|this, ann_id, tag, cx| {
                        this.add_annotation_tag(ann_id, tag, cx);
                    }),
                    on_remove_tag: Rc::new(|this, ann_id, tag, cx| {
                        this.remove_annotation_tag(ann_id, tag, cx);
                    }),
                    on_delete_annotation: Rc::new(|this, ann_id, cx| {
                        this.delete_annotation(ann_id, cx);
                    }),
                    on_note_from_annotations: Rc::new(|this, ids, cx| {
                        this.create_note_from_annotations(&ids, cx);
                    }),
                    on_save_to_pdf: Rc::new(|this, cx| {
                        this.save_all_annotations_to_pdf(cx);
                    }),
                };
                render_sidebar_with_controls(this, &theme, &sb_scroll, &controls, cx)
            };

            if show_inline_sidebar {
                row = row.child(build_sidebar(self, cx));
            } else if !show_overlay_sidebar {
                self.sidebar_tab_bounds.borrow_mut().clear();
            }

            if self.reading_view {
                if self.pdf_elastic.is_active() {
                    self.pdf_elastic.reset();
                }
                let reading_elastic_on = self.state.read(cx).elastic_scrolling
                    && self.reading_lightbox.is_none()
                    && !self.reading_tier_a_loading;
                let reading_stretch = self.reading_elastic.frame(reading_elastic_on, window, cx);
                let rd_scroll = self.reading_scroll.clone();
                let entity = cx.entity();
                let reading_render_scale = (eff_zoom * CSS_PER_PT * dpr).clamp(0.4, 4.0);
                let reading_pane_w = (vp_w - if show_inline_sidebar { 248.0 } else { 0.0 }).max(320.0);
                let reading_pane_h = (vp_h - 84.0).max(240.0);
                let link_card_layout = self.prepare_internal_link_card(
                    eff_zoom,
                    reading_pane_w,
                    reading_pane_h,
                    reading_render_scale,
                    cx,
                );
                let link_card_section = match self.active_popover.as_ref() {
                    Some(ActiveReaderPopover::InternalLink {
                        target_page,
                        target_y,
                        ..
                    }) => self
                        .doc
                        .as_deref()
                        .and_then(|d| outline_section_for(&d.outline, *target_page, *target_y)),
                    _ => None,
                };
                self.ensure_reading_figures();
                let reading_overlay = self.reading_overlay(
                    link_card_layout,
                    reading_render_scale,
                    link_card_section.as_deref(),
                    &theme,
                    cx,
                );
                let nav_pills = self.render_nav_history_pills(&theme, cx);
                let shown_find_query = if self.find_highlights_shown() {
                    self.find_query.as_str()
                } else {
                    ""
                };
                let controls = (!cfg!(target_arch = "wasm32"))
                    .then(|| self.reading_translation_controls(&theme, cx));
                let mut mounted = Vec::new();
                let mut paragraph = |text: &SharedString, row, ink, accent| {
                    if self.collect_mounted_paragraph() {
                        mounted.push(text.clone());
                    }
                    self.paragraph_translation(text, row, &theme, ink, accent, cx)
                };
                let reading_view_el = {
                    let mut reading_cache = self.reading_cache.borrow_mut();
                    render_reading_view_cached(
                        &self.title,
                        self.doc.as_deref(),
                        &self.annotations,
                        &self.reading_figures_cache,
                        self.doc_intel.links_by_page.as_slice(),
                        shown_find_query,
                        self.appearance,
                        self.current_page,
                        &self.reading_options,
                        &theme,
                        &rd_scroll,
                        reading_pane_w,
                        &mut reading_cache,
                        self.reading_tier_a_loading,
                        reading_overlay,
                        Some((&self.reading_elastic, reading_stretch)),
                        controls,
                        if self.translations.bilingual {
                            Some(&mut paragraph)
                        } else {
                            None
                        },
                        move |act, _win, cx| {
                            entity.update(cx, |this, cx| this.handle_reading_view_action(act, cx));
                        },
                    )
                };
                #[cfg(not(target_arch = "wasm32"))]
                self.load_paragraphs(mounted, cx);
                let mut rv_pane = div()
                    .relative()
                    .debug_selector(|| "reader-reading-pane".into())
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            this.focus_reader(window, cx);
                            if this.find_ui.results_open && this.find_open {
                                this.find_ui.results_open = false;
                                cx.notify();
                            }
                        }),
                    );
                if self.reading_lightbox.is_none() {
                    rv_pane = rv_pane.child(reading_zoom_wheel_layer(cx.entity().downgrade()));
                }
                rv_pane = rv_pane.child(reading_view_el);
                if let Some(pills) = nav_pills {
                    rv_pane = rv_pane.child(pills);
                }
                row = row.child(rv_pane);
            } else {
                if self.reading_elastic.is_active() {
                    self.reading_elastic.reset();
                }
                row = row.child(self.render_pdf_canvas(
                    &theme, eff_zoom, dpr, vp_w, vp_h, window, cx,
                ));
            }

            if show_overlay_sidebar {
                let sb_el = build_sidebar(self, cx);
                row = row.child(
                    div()
                        .id("reader-mobile-sidebar-layer")
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_row()
                        .child(
                            div()
                                .id("reader-mobile-sidebar-backdrop")
                                .absolute()
                                .inset_0()
                                .bg(gpui::rgba(0x00000044))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.narrow_sidebar_open = false;
                                        cx.notify();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .id("reader-mobile-sidebar-drawer")
                                .occlude()
                                .relative()
                                .h_full()
                                .max_w(px((vp_w * 0.85).min(300.0)))
                                .shadow(theme.raised_shadow())
                                .child(sb_el),
                        ),
                );
            }
            row
        };

        let page_op_prompt = self.pending_page_op.map(|op| {
            let message = zn_ui_theme::tr(match op {
                PageOpConfirm::Rotate { .. } => zn_i18n::MsgId::ReaderPageOpConfirmRotate,
                PageOpConfirm::Delete => zn_i18n::MsgId::ReaderPageOpConfirmDelete,
            });
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(with_alpha(theme.foreground, 0.24))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .p(px(20.))
                        .rounded(px(theme.radius_lg))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow(theme.raised_shadow())
                        .child(
                            div()
                                .text_size(px(14. * theme.scale))
                                .text_color(theme.foreground)
                                .child(message),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .id("reader-page-op-cancel")
                                        .px(px(12.))
                                        .py(px(7.))
                                        .rounded(px(theme.radius_md))
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(theme.border)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_page_op = None;
                                            cx.notify();
                                        }))
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel)),
                                )
                                .child(
                                    div()
                                        .id("reader-page-op-confirm")
                                        .px(px(12.))
                                        .py(px(7.))
                                        .rounded(px(theme.radius_md))
                                        .cursor_pointer()
                                        .bg(theme.primary)
                                        .text_color(theme.primary_foreground)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_page_op(cx);
                                        }))
                                        .child(if self.file_write_busy {
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderWorking)
                        } else {
                            zn_ui_theme::tr(zn_i18n::MsgId::ReaderConfirm)
                        }),
                                ),
                        ),
                )
        });
        let mut root = div()
            .id("reader-view-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.go_back_from_reference(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.go_forward(cx)),
            )
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme.muted)
            .font_family(theme.font_sans.clone())
            .child(toolbar)
            .child(body)
            .child(div().absolute().inset_0().child(WidthBesideTracker {
                slot: Rc::clone(&self.width_beside),
            }));
        if let Some(prompt) = page_op_prompt {
            root = root.child(prompt);
        }
        root
    }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(not(target_arch = "wasm32"))]
        let render_started = std::time::Instant::now();
        let element = hot_call(|| self.render_inner(window, cx));
        if std::mem::take(&mut self.redraw_after_render) {
            // The page view moved the current page after the toolbar and thumbnails were drawn.
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        if self.doc.is_some() && !self.attachment_key.is_empty() {
            let next_label = self.current_page_label();
            let needs_sync = self
                .last_synced_page_label
                .as_ref()
                .is_none_or(|(_, l)| l != &next_label);
            if needs_sync {
                cx.on_next_frame(window, |this, _, cx| {
                    this.sync_active_page_label(cx);
                });
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            thread_local! {
                static LAST_READER_FRAME: std::cell::Cell<Option<std::time::Instant>> =
                    const { std::cell::Cell::new(None) };
            }
            let now = std::time::Instant::now();
            let render_ms = render_started.elapsed().as_secs_f64() * 1000.0;
            let frame_dt_ms = LAST_READER_FRAME
                .with(|cell| cell.replace(Some(now)))
                .map(|prev| now.saturating_duration_since(prev).as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let scrolling = zn_ui_theme::is_scroll_active();
            if render_ms >= 24.0 {
                log::warn!(
                    "[zinc::scroll] reader reading_view={} page={} render_ms={render_ms:.1} frame_dt_ms={frame_dt_ms:.1} scrolling={scrolling}",
                    self.reading_view,
                    self.current_page
                );
            }
        }
        element
    }
}

fn is_tab_for_reader(tab: &zn_ui_state::ActiveTab, attachment_key: &str) -> bool {
    matches!(tab, zn_ui_state::ActiveTab::Reader(k) if k == attachment_key)
}

fn is_reader_tab_visible(st: &AppState, attachment_key: &str) -> bool {
    is_tab_for_reader(&st.active_tab, attachment_key)
        || st.tab_split.as_ref().is_some_and(|split| {
            is_tab_for_reader(&split.primary, attachment_key)
                || is_tab_for_reader(&split.secondary, attachment_key)
        })
}

fn hash_reader_theme_sig(st: &AppState, theme: Option<&ThemeTokens>) -> u64 {
    let mut h = DefaultHasher::new();
    std::mem::discriminant(&st.theme_mode).hash(&mut h);
    st.system_dark.hash(&mut h);
    std::mem::discriminant(&st.color_scheme).hash(&mut h);
    st.custom_accent.hash(&mut h);
    std::mem::discriminant(&st.font_choice).hash(&mut h);
    st.base_font_size.to_bits().hash(&mut h);
    std::mem::discriminant(&st.title_font).hash(&mut h);
    std::mem::discriminant(&st.card_surface).hash(&mut h);
    std::mem::discriminant(&st.section_header).hash(&mut h);
    std::mem::discriminant(&st.base_palette).hash(&mut h);
    std::mem::discriminant(&st.contrast_level).hash(&mut h);
    std::mem::discriminant(&st.corner_style).hash(&mut h);
    std::mem::discriminant(&st.item_header_style).hash(&mut h);
    std::mem::discriminant(&st.journal_color_style).hash(&mut h);
    st.custom_journal.hash(&mut h);
    st.custom_theme.is_some().hash(&mut h);
    if let Some(t) = theme {
        t.dark.hash(&mut h);
        t.scale.to_bits().hash(&mut h);
        t.base_size.to_bits().hash(&mut h);
        t.primary.h.to_bits().hash(&mut h);
        t.primary.s.to_bits().hash(&mut h);
        t.primary.l.to_bits().hash(&mut h);
        t.background.l.to_bits().hash(&mut h);
        t.card.l.to_bits().hash(&mut h);
        t.foreground.l.to_bits().hash(&mut h);
        t.border.l.to_bits().hash(&mut h);
        t.accent.l.to_bits().hash(&mut h);
        t.muted_foreground.l.to_bits().hash(&mut h);
        t.radius_lg.to_bits().hash(&mut h);
        t.font_sans.hash(&mut h);
        t.font_title.hash(&mut h);
    }
    h.finish()
}

fn hash_reader_ro_sig(st: &AppState) -> u64 {
    let mut h = DefaultHasher::new();
    st.library_read_only.hash(&mut h);
    st.library_read_only_reason.hash(&mut h);
    st.library_id.hash(&mut h);
    st.libraries.len().hash(&mut h);
    for l in &st.libraries {
        l.id.hash(&mut h);
        l.editable.hash(&mut h);
        l.removed.hash(&mut h);
    }
    h.finish()
}

fn hash_plugin_reader_buttons(st: &AppState) -> u64 {
    let mut h = DefaultHasher::new();
    st.plugins.selection_popup_listeners.hash(&mut h);
    st.plugins.reader_buttons.len().hash(&mut h);
    for btn in &st.plugins.reader_buttons {
        btn.plugin_id.hash(&mut h);
        btn.id.hash(&mut h);
        btn.label.hash(&mut h);
        btn.icon.hash(&mut h);
        let enabled = st
            .plugins
            .plugins
            .iter()
            .find(|p| p.id == btn.plugin_id)
            .map_or(true, |p| p.enabled);
        enabled.hash(&mut h);
    }
    h.finish()
}

/// Compact equality snapshot of every `AppState` and `ThemeTokens` field observed by `ReaderView`.
/// Used in `cx.observe(&state, ...)` to skip `cx.notify()` when nothing rendered by this reader
/// changed or while the reader tab is inactive.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReaderObserveSnapshot {
    is_active: bool,
    pdf_gpu: bool,
    default_appearance: PageAppearance,
    annotations_revision: u64,
    ro_sig: u64,
    ocr_downloading: bool,
    ocr_error_hash: Option<u64>,
    pending_jump_hash: Option<u64>,
    pending_sidebar_hash: Option<u64>,
    /// A link asks for an annotation of this file.
    annotation_wanted: bool,
    plugin_reader_buttons_hash: u64,
    theme_sig: u64,
    elastic_scrolling: bool,
    read_aloud_seq: u64,
    shortcuts_revision: u64,
    items_sig: Option<(usize, usize)>,
}

impl ReaderObserveSnapshot {
    fn from_state(
        st: &AppState,
        theme: Option<&ThemeTokens>,
        attachment_key: &str,
        needs_live_refs: bool,
        jump_matches: bool,
    ) -> Self {
        let ocr_error_hash = st.text_recognition.error.as_ref().map(|e| {
            let mut h = DefaultHasher::new();
            e.hash(&mut h);
            h.finish()
        });
        let pending_jump_hash = if jump_matches {
            let mut h = DefaultHasher::new();
            let mut any = false;
            if let Some((k, p, q)) = st.pending_reader_jump.as_ref() {
                any = true;
                0u8.hash(&mut h);
                k.hash(&mut h);
                p.hash(&mut h);
                q.hash(&mut h);
            }
            if let Some(j) = st.pending_reader_evidence_jump.as_ref() {
                any = true;
                1u8.hash(&mut h);
                j.key.hash(&mut h);
                j.page.hash(&mut h);
                j.locator.hash(&mut h);
                j.quote.hash(&mut h);
                j.figure_key.hash(&mut h);
            }
            any.then(|| h.finish())
        } else {
            None
        };
        let pending_sidebar_hash = st
            .extra
            .pending_reader_sidebar
            .as_ref()
            .filter(|(k, _)| k == attachment_key)
            .map(|(_, tab_id)| {
                let mut h = DefaultHasher::new();
                tab_id.hash(&mut h);
                h.finish()
            });
        let items_sig = needs_live_refs.then(|| (st.items.as_ptr() as usize, st.items.len()));
        Self {
            is_active: is_reader_tab_visible(st, attachment_key),
            pdf_gpu: st.effective_pdf_gpu(),
            default_appearance: PageAppearance::from_pref(&st.reader_appearance),
            annotations_revision: st.annotations_revision,
            ro_sig: hash_reader_ro_sig(st),
            ocr_downloading: st.text_recognition.downloading,
            ocr_error_hash,
            pending_jump_hash,
            pending_sidebar_hash,
            annotation_wanted: st
                .extra
                .pending_reader_annotation
                .as_ref()
                .is_some_and(|(key, _)| key == attachment_key),
            plugin_reader_buttons_hash: hash_plugin_reader_buttons(st),
            theme_sig: hash_reader_theme_sig(st, theme),
            elastic_scrolling: st.elastic_scrolling,
            read_aloud_seq: st.read_aloud_seq,
            shortcuts_revision: st.shortcuts_revision,
            items_sig,
        }
    }
}

impl ReaderView {
    // -------------------------------------------------------------------------------------------
    // Reader -> AI Chat quotes ("Ask AI", only active while `state.ai_chat.enabled` is true)
    // -------------------------------------------------------------------------------------------

    fn item_key_for_chat(&self, cx: &App) -> String {
        self.state
            .read(cx)
            .reader_tabs
            .iter()
            .find(|t| t.id == self.attachment_key)
            .map(|t| t.item_key.clone())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| self.attachment_key.clone())
    }

    /// Go to a cited line, figure or table. The numbered text it refers to may still have to be
    /// made, which takes seconds for a long book, so the jump then follows from the background.
    pub fn jump_to_locator(
        &mut self,
        pending: zn_ui_state::PendingReaderJump,
        cx: &mut Context<Self>,
    ) -> bool {
        // A page needs no text to be found.
        let page = (pending.locator.as_deref())
            .and_then(|loc| loc.strip_prefix("p=")?.parse::<usize>().ok()?.checked_sub(1));
        if let Some(page) = page {
            return self
                .apply_evidence_jump_loaded(crate::paper_markdown::ReaderJump::page_only(page), cx);
        }
        // Just after opening, the document has no words yet: the jump follows with them.
        let has_words = self.analysis_ready
            || (self.doc.as_ref()).is_some_and(|doc| doc.page_words.iter().any(|w| !w.is_empty()));
        let text = has_words.then(|| self.ensure_paper_markdown_background(cx)).flatten();
        let Some(pm) = text else {
            self.pending_evidence_locator = Some(pending);
            return true;
        };
        let jump = crate::paper_markdown::ReaderJump::from_pending(&pending, Some(&pm));
        self.apply_evidence_jump_loaded(jump, cx)
    }

    fn ensure_paper_markdown_background(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Arc<crate::paper_markdown::PaperMarkdown>> {
        let doc = self.doc.clone()?;
        let ptr = Arc::as_ptr(&doc) as usize;
        if let Some((cached_ptr, pm)) = &self.paper_markdown_cache
            && *cached_ptr == ptr
        {
            return Some(Arc::clone(pm));
        }
        if self.paper_markdown_loading_ptr != Some(ptr) {
            self.paper_markdown_loading_ptr = Some(ptr);
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let built = cx
                    .background_executor()
                    .spawn(async move {
                        Arc::new(crate::paper_markdown::build_paper_markdown(&doc))
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.paper_markdown_loading_ptr == Some(ptr) {
                        view.paper_markdown_loading_ptr = None;
                    }
                    if view
                        .doc
                        .as_ref()
                        .is_some_and(|d| Arc::as_ptr(d) as usize == ptr)
                    {
                        view.paper_markdown_cache = Some((ptr, built));
                        if let Some(pending) = view.pending_evidence_locator.take() {
                            view.jump_to_locator(pending, cx);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
        None
    }

    fn send_chat_quote_if_enabled(
        &self,
        quote: zn_ui_state::ChatQuote,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |st, cx| {
            if st.ai_chat.enabled {
                st.send_to_chat(quote, cx);
            }
        });
    }

    /// The current page (from 1) and the highlighted text with its page (from 0), for AI Chat.
    pub fn looking_at(&self) -> (u32, Option<(usize, std::borrow::Cow<'_, str>)>) {
        let highlight = if self.reading_view {
            self.reading_selection.as_ref().and_then(|sel| {
                let (_, text) = sel.extract_text(&self.reading_text_blocks.borrow())?;
                Some((self.current_page, text.into()))
            })
        } else {
            self.selection
                .as_ref()
                .map(|s| (s.page_index, s.text.as_str().into()))
        };
        (self.current_page as u32 + 1, highlight)
    }

    pub(crate) fn ask_ai_from_selection(&mut self, cx: &mut Context<Self>) {
        if !self.state.read(cx).ai_chat.enabled {
            return;
        }
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let pm = self.ensure_paper_markdown_background(cx);
        let item_key = self.item_key_for_chat(cx);

        let (page, word_pairs, raw_text) = if self.reading_view {
            let Some(sel) = self.reading_selection.clone() else {
                return;
            };
            let blocks = self.reading_text_blocks.borrow().clone();
            let Some((_sel_page, text)) = sel.extract_text(&blocks) else {
                return;
            };
            if text.trim().is_empty() {
                return;
            }
            let prov = self.reading_cache.borrow().pdf_provenance_for_selection(
                &sel,
                &blocks,
                |p| Some(doc.words(p)),
            );
            match prov {
                Some((pg, _rects, pairs)) => (pg, pairs, text),
                None => (
                    self.selection
                        .as_ref()
                        .map(|s| s.page_index)
                        .unwrap_or(self.current_page),
                    Vec::new(),
                    text,
                ),
            }
        } else {
            let Some(sel) = self.selection.clone() else {
                return;
            };
            let text = sel.text.trim().to_owned();
            if text.is_empty() {
                return;
            }
            let pairs = words_overlapping_rects(&doc, sel.page_index, &sel.rects);
            (sel.page_index, pairs, text)
        };

        let (locator, section) = pm
            .as_deref()
            .and_then(|pm| locator_for_word_pairs(pm, &word_pairs))
            .map(|(loc, sec)| (Some(loc), sec))
            .unwrap_or_else(|| (Some(format!("p={}", page + 1)), None));

        self.send_chat_quote_if_enabled(
            zn_ui_state::ChatQuote {
                item_key,
                attachment_key: self.attachment_key.clone(),
                kind: zn_ui_state::ChatQuoteKind::Text,
                locator,
                page,
                page_label: (page + 1).to_string(),
                section,
                text: truncate_chat_quote_text(&raw_text),
            },
            cx,
        );
    }

    pub(crate) fn ask_ai_from_annotation(&mut self, ann_id: &str, cx: &mut Context<Self>) {
        if !self.state.read(cx).ai_chat.enabled {
            return;
        }
        let Some(ann) = self.annotations.iter().find(|a| a.id == ann_id).cloned() else {
            return;
        };
        let pm = self.ensure_paper_markdown_background(cx);
        let item_key = self.item_key_for_chat(cx);
        let page = ann.page_index;
        let is_area = crate::annotation_popup::is_area_annotation(&ann.annotation_type);

        if is_area {
            let text = (!ann.comment.trim().is_empty())
                .then_some(ann.comment.as_str())
                .or_else(|| ann.text.as_deref().filter(|s| !s.trim().is_empty()))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    zn_i18n::tf(
                        zn_i18n::MsgId::ReaderSelectedAreaPage,
                        &[("page", zn_i18n::Arg::Int((page + 1) as i64))],
                    )
                });
            self.send_chat_quote_if_enabled(
                zn_ui_state::ChatQuote {
                    item_key,
                    attachment_key: self.attachment_key.clone(),
                    kind: zn_ui_state::ChatQuoteKind::Area,
                    locator: Some(format!("p={}", page + 1)),
                    page,
                    page_label: (page + 1).to_string(),
                    section: None,
                    text: truncate_chat_quote_text(&text),
                },
                cx,
            );
            return;
        }

        let word_pairs = self
            .doc
            .as_deref()
            .map(|doc| words_overlapping_rects(doc, page, &ann.rects))
            .unwrap_or_default();
        let (locator, section) = pm
            .as_deref()
            .and_then(|pm| locator_for_word_pairs(pm, &word_pairs))
            .map(|(loc, sec)| (Some(loc), sec))
            .unwrap_or_else(|| (Some(format!("p={}", page + 1)), None));
        let text = ann
            .text
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!ann.comment.trim().is_empty()).then_some(ann.comment.as_str()))
            .unwrap_or_default();
        self.send_chat_quote_if_enabled(
            zn_ui_state::ChatQuote {
                item_key,
                attachment_key: self.attachment_key.clone(),
                kind: zn_ui_state::ChatQuoteKind::Text,
                locator,
                page,
                page_label: (page + 1).to_string(),
                section,
                text: truncate_chat_quote_text(text),
            },
            cx,
        );
    }

    pub(crate) fn ask_ai_from_figure(
        &mut self,
        label: &str,
        caption: &str,
        page_index: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.state.read(cx).ai_chat.enabled {
            return;
        }
        let item_key = self.item_key_for_chat(cx);
        let locator = crate::reading_view::canonical_figure_key(label)
            .and_then(|k| figure_key_to_locator(&k))
            .unwrap_or_else(|| format!("p={}", page_index + 1));
        let text = if caption.trim().is_empty() {
            format!("[{label}]")
        } else {
            format!("[{label}] {}", caption.trim())
        };
        let is_table = locator.starts_with("tbl=");
        self.send_chat_quote_if_enabled(
            zn_ui_state::ChatQuote {
                item_key,
                attachment_key: self.attachment_key.clone(),
                kind: if is_table {
                    zn_ui_state::ChatQuoteKind::Table
                } else {
                    zn_ui_state::ChatQuoteKind::Figure
                },
                locator: Some(locator),
                page: page_index,
                page_label: (page_index + 1).to_string(),
                section: None,
                text: truncate_chat_quote_text(&text),
            },
            cx,
        );
    }

    pub(crate) fn ask_ai_from_table(
        &mut self,
        label: Option<&str>,
        caption: &str,
        page_index: usize,
        headers: &[String],
        rows: &[Vec<String>],
        cx: &mut Context<Self>,
    ) {
        if !self.state.read(cx).ai_chat.enabled {
            return;
        }
        let item_key = self.item_key_for_chat(cx);
        let locator = label
            .and_then(crate::reading_view::canonical_figure_key)
            .and_then(|k| figure_key_to_locator(&k))
            .unwrap_or_else(|| format!("p={}", page_index + 1));
        let mut md_lines = Vec::new();
        if let Some(lbl) = label.filter(|s| !s.trim().is_empty()) {
            if caption.trim().is_empty() {
                md_lines.push(format!("[{lbl}]"));
            } else {
                md_lines.push(format!("[{lbl}] {}", caption.trim()));
            }
        } else if !caption.trim().is_empty() {
            md_lines.push(caption.trim().to_owned());
        }
        let col_count = headers
            .len()
            .max(rows.iter().map(Vec::len).max().unwrap_or(0));
        if col_count > 0 {
            if !headers.is_empty() {
                let row = (0..col_count)
                    .map(|i| {
                        headers
                            .get(i)
                            .map(|s| s.trim().replace('|', "\\|"))
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                md_lines.push(format!("| {row} |"));
                let sep = std::iter::repeat_n("---", col_count)
                    .collect::<Vec<_>>()
                    .join(" | ");
                md_lines.push(format!("| {sep} |"));
            }
            for r in rows {
                let row = (0..col_count)
                    .map(|i| {
                        r.get(i)
                            .map(|s| s.trim().replace('|', "\\|"))
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                md_lines.push(format!("| {row} |"));
            }
        }
        self.send_chat_quote_if_enabled(
            zn_ui_state::ChatQuote {
                item_key,
                attachment_key: self.attachment_key.clone(),
                kind: zn_ui_state::ChatQuoteKind::Table,
                locator: Some(locator),
                page: page_index,
                page_label: (page_index + 1).to_string(),
                section: None,
                text: truncate_chat_quote_text(&md_lines.join("\n")),
            },
            cx,
        );
    }

    pub(crate) fn ask_ai_from_section(
        &mut self,
        title: &str,
        page_index: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.state.read(cx).ai_chat.enabled {
            return;
        }
        let pm = self.ensure_paper_markdown_background(cx);
        let item_key = self.item_key_for_chat(cx);
        let needle = title.trim().to_ascii_lowercase();
        let (locator, page, text) = if let Some((s, pm_ref)) = pm.as_deref().and_then(|pm| {
            pm.sections
                .iter()
                .find(|s| s.title.trim().to_ascii_lowercase() == needle)
                .map(|s| (s.clone(), pm))
        }) {
            let body = pm_ref
                .lines
                .iter()
                .filter(|l| l.number >= s.start_line && l.number <= s.end_line)
                .map(|l| l.markdown.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let loc = if s.start_line == s.end_line {
                format!("L{}", s.start_line)
            } else {
                format!("L{}-L{}", s.start_line, s.end_line)
            };
            (Some(loc), s.page_index, body)
        } else {
            (
                Some(format!("p={}", page_index + 1)),
                page_index,
                title.trim().to_owned(),
            )
        };
        self.send_chat_quote_if_enabled(
            zn_ui_state::ChatQuote {
                item_key,
                attachment_key: self.attachment_key.clone(),
                kind: zn_ui_state::ChatQuoteKind::Text,
                locator,
                page,
                page_label: (page + 1).to_string(),
                section: Some(title.trim().to_owned()),
                text: truncate_chat_quote_text(&text),
            },
            cx,
        );
    }
}

const MAX_CHAT_QUOTE_CHARS: usize = 4_000;

fn truncate_chat_quote_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_CHAT_QUOTE_CHARS {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(MAX_CHAT_QUOTE_CHARS).collect();
    out.push('…');
    out
}

fn figure_key_to_locator(canonical_key: &str) -> Option<String> {
    let (kind, num) = canonical_key.split_once(' ')?;
    let prefix = if kind == "table" { "tbl" } else { "fig" };
    let mut chars = num.chars();
    let first = chars.next()?;
    let norm = if matches!(first, 's' | 'S' | 'a' | 'A') {
        format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
    } else {
        num.to_owned()
    };
    Some(format!("{prefix}={norm}"))
}

fn words_overlapping_rects(
    doc: &PdfDocumentData,
    page_index: usize,
    rects: &[NormalizedRect],
) -> Vec<(usize, usize)> {
    let words = doc.words(page_index);
    let mut out = Vec::new();
    for (w_idx, w) in words.iter().enumerate() {
        let cx = w.x + w.w * 0.5;
        let cy = w.y + w.h * 0.5;
        if rects.iter().any(|r| {
            cx >= r.x - 0.004
                && cx <= r.x + r.w + 0.004
                && cy >= r.y - 0.004
                && cy <= r.y + r.h + 0.004
        }) {
            out.push((page_index, w_idx));
        }
    }
    out
}

fn locator_for_word_pairs(
    pm: &crate::paper_markdown::PaperMarkdown,
    pairs: &[(usize, usize)],
) -> Option<(String, Option<String>)> {
    if pairs.is_empty() {
        return None;
    }
    let wanted: std::collections::HashSet<(u32, u32)> = pairs
        .iter()
        .map(|&(p, w)| (p as u32, w as u32))
        .collect();
    let mut first: Option<&crate::paper_markdown::PaperLine> = None;
    let mut last: Option<&crate::paper_markdown::PaperLine> = None;
    for line in &pm.lines {
        if line
            .words
            .iter()
            .any(|wr| wanted.contains(&(wr.page_index, wr.word_index)))
        {
            if first.is_none() {
                first = Some(line);
            }
            last = Some(line);
        }
    }
    let (f, l) = (first?, last?);
    let loc = if f.number == l.number {
        format!("L{}", f.number)
    } else {
        format!("L{}-L{}", f.number, l.number)
    };
    Some((loc, f.section.clone()))
}

fn find_quote_rect_on_page(page_words: &[TextWord], quote: &str) -> Option<NormalizedRect> {
    let target_words: Vec<String> = quote
        .split_whitespace()
        .take(8)
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    if target_words.is_empty() {
        return None;
    }
    let norm_page: Vec<String> = page_words
        .iter()
        .map(|w| {
            w.text
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .collect();
    let max_start = norm_page.len().checked_sub(target_words.len())?;
    for start in 0..=max_start {
        if norm_page[start..start + target_words.len()] == target_words[..] {
            let mut acc: Option<NormalizedRect> = None;
            for w in &page_words[start..start + target_words.len()] {
                acc = Some(match acc {
                    None => NormalizedRect {
                        x: w.x,
                        y: w.y,
                        w: w.w,
                        h: w.h,
                    },
                    Some(prev) => {
                        let x0 = prev.x.min(w.x);
                        let y0 = prev.y.min(w.y);
                        let x1 = (prev.x + prev.w).max(w.x + w.w);
                        let y1 = (prev.y + prev.h).max(w.y + w.h);
                        NormalizedRect {
                            x: x0,
                            y: y0,
                            w: (x1 - x0).max(0.0),
                            h: (y1 - y0).max(0.0),
                        }
                    }
                });
            }
            return acc;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_rect_sticky_notes_and_non_finite_rects_are_handled_safely() {
        // Sticky note with no bounding box (foreign record) produces zero overlay rects without panicking.
        let empty_note = ReaderAnnotation {
            id: "NOTE_EMPTY".into(),
            annotation_type: "note".into(),
            text: None,
            comment: "Foreign sticky note without rects".into(),
            color: "#ffd400".into(),
            page_index: 99, // out-of-range page index
            rects: Vec::new(),
            author_name: "External".into(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        assert!(overlay_rects_for_annotation(&empty_note).is_empty());
        let fallback_anchor = anchor_rect_for_annotation(&empty_note);
        assert!(sanitize_overlay_rect(fallback_anchor).is_some());

        // Highlight with NaN/Infinity/negative coordinates filters bad rects and clamps valid ones.
        let bad_hl = ReaderAnnotation {
            id: "HL_BAD".into(),
            annotation_type: "highlight".into(),
            text: Some("Passage".into()),
            comment: String::new(),
            color: "#ffd400".into(),
            page_index: 0,
            rects: vec![
                NormalizedRect {
                    x: f32::NAN,
                    y: 0.2,
                    w: 0.3,
                    h: 0.02,
                },
                NormalizedRect {
                    x: f32::INFINITY,
                    y: 0.2,
                    w: 0.3,
                    h: 0.02,
                },
                NormalizedRect {
                    x: -0.25,
                    y: -0.10,
                    w: 1.50,
                    h: 0.05,
                },
            ],
            author_name: "External".into(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        };
        let safe = overlay_rects_for_annotation(&bad_hl);
        assert_eq!(safe.len(), 1);
        assert_eq!(safe[0].x, 0.0);
        assert_eq!(safe[0].y, 0.0);
        assert!(safe[0].w >= 0.0 && safe[0].w <= 1.0);
        assert!(safe[0].h >= 0.0 && safe[0].h <= 1.0);

        // Ink annotation with empty rects but valid stroke falls back to finite clamped bounds.
        let ink = ReaderAnnotation {
            id: "INK_OK".into(),
            annotation_type: "ink".into(),
            text: None,
            comment: String::new(),
            color: "#ff6666".into(),
            page_index: 0,
            rects: Vec::new(),
            author_name: "You".into(),
            tags: Vec::new(),
            ink_paths: vec![vec![(0.10, 0.20), (0.35, 0.40)]],
        };
        let ink_rects = overlay_rects_for_annotation(&ink);
        assert_eq!(ink_rects.len(), 1);
        assert!((ink_rects[0].x - 0.10).abs() < 1e-4);
    }

    #[test]
    fn outline_section_for_finds_the_heading_a_destination_falls_under() {
        let entry = |title: &str, level: usize, page: usize, y: Option<f32>| OutlineEntry {
            title: title.to_owned(),
            level,
            page,
            y_frac: y,
        };
        let outline = vec![
            entry("1 Introduction", 0, 0, Some(0.1)),
            entry("2 Main results", 0, 2, Some(0.5)),
            entry("2.1 The key lemma", 1, 2, Some(0.8)),
            entry("3 Proofs", 0, 4, Some(0.2)),
        ];
        let at = |page, y| outline_section_for(&outline, page, y);
        assert_eq!(at(1, Some(0.9)).as_deref(), Some("1 Introduction"));
        assert_eq!(at(2, Some(0.6)).as_deref(), Some("2 Main results"));
        assert_eq!(at(3, Some(0.1)).as_deref(), Some("2.1 The key lemma"));
        // A link to a heading itself (anchors sit a little above it) names that heading.
        assert_eq!(at(4, Some(0.19)).as_deref(), Some("3 Proofs"));
        assert_eq!(at(0, Some(0.05)), None);
        assert_eq!(outline_section_for(&[], 3, None), None);
    }

    fn make_test_render_image(w: u32, h: u32) -> Arc<RenderImage> {
        let rgba = image::RgbaImage::from_raw(w, h, vec![255u8; (w * h * 4) as usize])
            .expect("valid rgba dimensions");
        Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)]))
    }

    #[test]
    fn stale_page_cache_preserved_across_zoom_and_cleared_on_rotation_or_appearance() {
        let mut rendered_pages: HashMap<RenderKey, Arc<RenderImage>> = HashMap::new();
        let mut stale_page_cache: HashMap<usize, Arc<RenderImage>> = HashMap::new();
        let mut pending_gpu_drops: Vec<Arc<RenderImage>> = Vec::new();

        let low_p0 = make_test_render_image(4, 4);
        let high_p0 = make_test_render_image(8, 8);
        let p1 = make_test_render_image(6, 6);
        let wrong_app_p2 = make_test_render_image(6, 6);

        rendered_pages.insert(
            RenderKey {
                page: 0,
                scale_x100: 100,
                rotation: 0,
                appearance: PageAppearance::Normal,
            },
            Arc::clone(&low_p0),
        );
        rendered_pages.insert(
            RenderKey {
                page: 0,
                scale_x100: 200,
                rotation: 0,
                appearance: PageAppearance::Normal,
            },
            Arc::clone(&high_p0),
        );
        rendered_pages.insert(
            RenderKey {
                page: 1,
                scale_x100: 150,
                rotation: 0,
                appearance: PageAppearance::Normal,
            },
            Arc::clone(&p1),
        );
        rendered_pages.insert(
            RenderKey {
                page: 2,
                scale_x100: 150,
                rotation: 0,
                appearance: PageAppearance::Dark,
            },
            Arc::clone(&wrong_app_p2),
        );

        // Zoom transition preserves highest-res matching bitmaps in stale_page_cache.
        demote_pages_for_zoom(
            &mut rendered_pages,
            &mut stale_page_cache,
            &mut pending_gpu_drops,
            PageAppearance::Normal,
            |_| 0,
        );
        assert!(rendered_pages.is_empty());
        assert!(Arc::ptr_eq(
            stale_page_cache.get(&0).expect("page 0 stale preserved"),
            &high_p0
        ));
        assert!(Arc::ptr_eq(
            stale_page_cache.get(&1).expect("page 1 stale preserved"),
            &p1
        ));
        assert!(!stale_page_cache.contains_key(&2));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &low_p0)));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &wrong_app_p2)));
        assert!(!pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &high_p0)));

        // Rotation or appearance change clears stale_page_cache and queues those bitmaps for drop.
        clear_pages_for_visual_change(
            &mut rendered_pages,
            &mut stale_page_cache,
            &mut pending_gpu_drops,
        );
        assert!(stale_page_cache.is_empty());
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &high_p0)));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &p1)));
        assert_eq!(pending_gpu_drops.len(), 4);
    }

    #[test]
    fn trim_page_cache_enqueues_evicted_textures_for_gpu_drop() {
        let mut rendered_pages: HashMap<RenderKey, Arc<RenderImage>> = HashMap::new();
        let mut stale_page_cache: HashMap<usize, Arc<RenderImage>> = HashMap::new();
        let mut pending_gpu_drops: Vec<Arc<RenderImage>> = Vec::new();

        let mut imgs: Vec<Arc<RenderImage>> = Vec::new();
        for p in 0..24 {
            let img = make_test_render_image(4, 4);
            rendered_pages.insert(
                RenderKey {
                    page: p,
                    scale_x100: 150,
                    rotation: 0,
                    appearance: PageAppearance::Normal,
                },
                Arc::clone(&img),
            );
            imgs.push(img);
        }
        let far_stale = make_test_render_image(3, 3);
        stale_page_cache.insert(22, Arc::clone(&far_stale));

        // Visible window [10..=11] (+/- 6 => 4..=17), plus link card pinning page 20.
        trim_page_caches(
            &mut rendered_pages,
            &mut stale_page_cache,
            &mut pending_gpu_drops,
            (10, 11),
            Some((20, 20)),
            PageAppearance::Normal,
            |_| 0,
        );

        assert!(rendered_pages.len() <= MAX_CACHED_PAGES);
        assert!(rendered_pages.keys().any(|k| k.page == 10));
        assert!(rendered_pages.keys().any(|k| k.page == 11));
        assert!(rendered_pages.keys().any(|k| k.page == 20));
        assert!(!rendered_pages.keys().any(|k| k.page == 0));
        assert!(!rendered_pages.keys().any(|k| k.page == 23));
        assert!(!stale_page_cache.contains_key(&22));

        // Evicted textures were queued for GPU drop; retained textures were not.
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[0])));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[23])));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &far_stale)));
        assert!(!pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[10])));
        assert!(!pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[20])));
    }

    #[test]
    fn trim_inactive_tab_caches_keeps_visible_spread_warm() {
        let mut rendered_pages: HashMap<RenderKey, Arc<RenderImage>> = HashMap::new();
        let mut stale_page_cache: HashMap<usize, Arc<RenderImage>> = HashMap::new();
        let mut pending_gpu_drops: Vec<Arc<RenderImage>> = Vec::new();

        let mut imgs: Vec<Arc<RenderImage>> = Vec::new();
        for p in 0..10 {
            let img = make_test_render_image(4, 4);
            rendered_pages.insert(
                RenderKey {
                    page: p,
                    scale_x100: 150,
                    rotation: 0,
                    appearance: PageAppearance::Normal,
                },
                Arc::clone(&img),
            );
            imgs.push(img);
        }
        let far_stale = make_test_render_image(3, 3);
        stale_page_cache.insert(9, Arc::clone(&far_stale));

        trim_page_caches_with_limits(
            &mut rendered_pages,
            &mut stale_page_cache,
            &mut pending_gpu_drops,
            (4, 5),
            None,
            PageAppearance::Normal,
            |_| 0,
            INACTIVE_WARM_PAGE_RADIUS,
            MAX_INACTIVE_WARM_PAGES,
        );

        assert!(rendered_pages.len() <= MAX_INACTIVE_WARM_PAGES);
        assert!(rendered_pages.keys().any(|k| k.page == 4));
        assert!(rendered_pages.keys().any(|k| k.page == 5));
        assert!(!rendered_pages.keys().any(|k| k.page == 0));
        assert!(!rendered_pages.keys().any(|k| k.page == 9));
        assert!(!stale_page_cache.contains_key(&9));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[0])));
        assert!(pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[9])));
        assert!(!pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[4])));
        assert!(!pending_gpu_drops.iter().any(|img| Arc::ptr_eq(img, &imgs[5])));
    }

    #[test]
    fn a_damaged_file_is_an_error_outside_the_demo_library() {
        let path = std::env::temp_dir().join(format!("zn_damaged_{}.pdf", std::process::id()));
        std::fs::write(&path, b"not a PDF").expect("write the damaged file");
        let path_str = path.to_str().expect("temp path");

        assert!(matches!(
            open_for_reader(Some(path_str), "Paper", None, false),
            Err(PdfLoadError::Other(_))
        ));
        assert!(
            open_for_reader(Some(path_str), "Paper", None, true).is_ok_and(|doc| doc.is_demo)
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn password_load_error_transitions_for_required_and_wrong_password() {
        let mut loading = true;
        let mut password_required = false;
        let mut password_error: Option<String> = Some("stale".into());
        let mut needs_focus = false;

        apply_pdf_load_error_state(
            PdfLoadError::PasswordRequired,
            &mut loading,
            &mut password_required,
            &mut password_error,
            &mut needs_focus,
        );
        assert!(!loading);
        assert!(password_required);
        assert_eq!(password_error, None);
        assert!(needs_focus);

        loading = true;
        needs_focus = false;
        apply_pdf_load_error_state(
            PdfLoadError::WrongPassword,
            &mut loading,
            &mut password_required,
            &mut password_error,
            &mut needs_focus,
        );
        assert!(!loading);
        assert!(password_required);
        assert_eq!(
            password_error.as_deref(),
            Some("Incorrect password. Please try again.")
        );
        assert!(needs_focus);
    }

    #[test]
    fn prioritized_preload_orders_visible_then_forward_then_backward() {
        let order = prioritized_preload_pages(&[5, 6], 20, |d| d);
        assert_eq!(order, vec![5, 6, 7, 8, 9, 4, 3]);

        let start = prioritized_preload_pages(&[0], 3, |d| d);
        assert_eq!(start, vec![0, 1, 2]);
    }

    #[test]
    fn selection_anchor_rect_bounds_multi_line_selection_and_note_pin() {
        let sel = TextSelection {
            page_index: 0,
            anchor: (0.2, 0.5),
            focus: (0.7, 0.55),
            dragging: false,
            is_note_pin: false,
            rects: vec![
                NormalizedRect {
                    x: 0.4,
                    y: 0.50,
                    w: 0.3,
                    h: 0.02,
                },
                NormalizedRect {
                    x: 0.2,
                    y: 0.53,
                    w: 0.25,
                    h: 0.02,
                },
            ],
            text: "transplant".into(),
            is_placeholder: false,
            translation: None,
        };
        let bounds = selection_anchor_rect(&sel);
        assert!((bounds.x - 0.2).abs() < 1e-4);
        assert!((bounds.y - 0.5).abs() < 1e-4);
        assert!((bounds.w - 0.5).abs() < 1e-4);
        assert!((bounds.h - 0.05).abs() < 1e-4);

        let pin = TextSelection {
            page_index: 1,
            anchor: (0.35, 0.72),
            focus: (0.35, 0.72),
            dragging: false,
            is_note_pin: true,
            rects: Vec::new(),
            text: String::new(),
            is_placeholder: false,
            translation: None,
        };
        let pin_bounds = selection_anchor_rect(&pin);
        assert!((pin_bounds.x - 0.35).abs() < 1e-4);
        assert!((pin_bounds.y - 0.72).abs() < 1e-4);
    }

    #[test]
    fn toolbar_layout_primary_width_fits_budget_across_viewports() {
        let widths = [480.0_f32, 640.0, 900.0, 1080.0, 1240.0, 1440.0, 1600.0];
        for &eff_w in &widths {
            for find_open in [false, true] {
                for reading_view in [false, true] {
                    for show_color_swatches in [false, true] {
                        let layout = ToolbarLayout::compute(
                            eff_w,
                            find_open,
                            reading_view,
                            show_color_swatches,
                        );
                        assert!(
                            layout.estimated_primary_width <= eff_w,
                            "primary row estimate ({}) exceeded eff_w={eff_w} (find_open={find_open}, reading_view={reading_view}, swatches={show_color_swatches}): {layout:?}",
                            layout.estimated_primary_width,
                        );
                        if !find_open {
                            assert!(
                                !layout.inline_find && !layout.find_dropdown,
                                "closed Find must not claim inline or drop-down layout at eff_w={eff_w}"
                            );
                        } else {
                            assert_ne!(
                                layout.inline_find, layout.find_dropdown,
                                "open Find must be either inline or in the drop-down at eff_w={eff_w}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn toolbar_layout_cascades_cleanly_across_tiers() {
        // Wide viewport: Tier 0 full labels, inline Find, no overflow toggle.
        let wide_closed = ToolbarLayout::compute(1600.0, false, false, true);
        assert!(!wide_closed.compact_labels);
        assert!(!wide_closed.show_overflow_toggle);
        let wide_open = ToolbarLayout::compute(1600.0, true, false, true);
        assert!(!wide_open.compact_labels);
        assert!(wide_open.inline_find);
        assert!(!wide_open.find_dropdown);
        assert!(!wide_open.show_overflow_toggle);

        // 1440px with Find open: Tier 1 compact labels keeps inline Find without hiding tools.
        let lap_open = ToolbarLayout::compute(1440.0, true, false, true);
        assert!(lap_open.compact_labels);
        assert!(lap_open.inline_find);
        assert!(!lap_open.find_dropdown);
        assert!(!lap_open.show_overflow_toggle);

        // 1080px / 1120px with Find open: Tier 2 drops Find down under its button before hiding tools.
        let mid_open = ToolbarLayout::compute(1080.0, true, false, true);
        assert!(mid_open.compact_labels);
        assert!(!mid_open.inline_find);
        assert!(mid_open.find_dropdown);
        assert!(!mid_open.show_overflow_toggle);

        // 900px: Tier 3a overflows secondary page/view tools + Print while keeping annotation tools & Fit.
        let med = ToolbarLayout::compute(900.0, false, false, true);
        assert!(med.compact_labels);
        assert!(med.overflow_secondary_tools);
        assert!(!med.overflow_annotation_tools);
        assert!(!med.overflow_fit_and_read_aloud);
        assert!(med.show_overflow_toggle);

        // 640px: Tier 3b also overflows annotation tools.
        let tablet = ToolbarLayout::compute(640.0, true, false, true);
        assert!(tablet.find_dropdown);
        assert!(tablet.overflow_secondary_tools);
        assert!(tablet.overflow_annotation_tools);
        assert!(!tablet.overflow_fit_and_read_aloud);
        assert!(tablet.show_overflow_toggle);

        // 480px: Tier 3c switches to narrow density and moves Fit + Read aloud into the tray too.
        let narrow = ToolbarLayout::compute(480.0, true, false, true);
        assert!(narrow.narrow_density);
        assert!(narrow.find_dropdown);
        assert!(narrow.overflow_secondary_tools);
        assert!(narrow.overflow_annotation_tools);
        assert!(narrow.overflow_fit_and_read_aloud);
        assert!(narrow.show_overflow_toggle);

        // Extra plugin buttons are accounted for in the budget and trigger overflow instead of clipping.
        let with_plugins = ToolbarLayout::compute_with_plugins(1080.0, false, false, true, 3);
        assert!(with_plugins.estimated_primary_width <= 1080.0);
        assert!(with_plugins.overflow_secondary_tools);
        assert!(with_plugins.show_overflow_toggle);
    }

    #[test]
    fn reader_thumb_queue_exhaustive_bfs_model_check() {
        let vis_0 = ThumbKey {
            page: 0,
            rotation: 0,
            appearance: PageAppearance::Normal,
        };
        let vis_1 = ThumbKey {
            page: 1,
            rotation: 0,
            appearance: PageAppearance::Normal,
        };
        let off_0 = ThumbKey {
            page: 10,
            rotation: 0,
            appearance: PageAppearance::Normal,
        };
        let off_1 = ThumbKey {
            page: 11,
            rotation: 0,
            appearance: PageAppearance::Normal,
        };
        let all_keys = [vis_0, vis_1, off_0, off_1];

        const CAP: usize = 3;
        const MAX_FLY: usize = 2;

        #[derive(Clone, PartialEq, Eq, Hash)]
        struct CanonicalState {
            pending: Vec<usize>,
            active: Vec<usize>,
            stale_in_flight: usize,
            notify_scheduled: bool,
        }

        let canonicalize = |q: &ReaderThumbQueue, live_jobs: &[(u64, ThumbKey)]| -> CanonicalState {
            let pending: Vec<usize> = q.pending.iter().map(|k| k.page).collect();
            let mut active: Vec<usize> = q.active.iter().map(|k| k.page).collect();
            active.sort_unstable();
            let stale_in_flight = live_jobs
                .iter()
                .filter(|(g, _)| *g != q.generation)
                .count();
            CanonicalState {
                pending,
                active,
                stale_in_flight,
                notify_scheduled: q.notify_scheduled,
            }
        };

        let check_invariants = |q: &ReaderThumbQueue, live_jobs: &[(u64, ThumbKey)]| {
            // (a) Bounded concurrency: 0 <= in_flight <= max_fly, matching live executor jobs.
            assert!(q.in_flight <= MAX_FLY);
            assert_eq!(q.in_flight, live_jobs.len());

            // (b) Exact bijective queue-set invariant with bounded capacity and zero duplicates.
            assert_eq!(q.pending.len(), q.pending_set.len());
            assert!(q.pending.len() <= CAP);
            for k in &q.pending {
                assert!(q.pending_set.contains(k));
            }

            // (c) Pending queue and current-generation active set are strictly disjoint.
            assert!(q.pending_set.is_disjoint(&q.active));

            // Active set matches exact current-generation live jobs.
            let current_live: HashSet<ThumbKey> = live_jobs
                .iter()
                .filter(|(g, _)| *g == q.generation)
                .map(|(_, k)| *k)
                .collect();
            assert_eq!(q.active, current_live);
        };

        let mut init = ReaderThumbQueue::with_limits(MAX_FLY, CAP);
        init.set_visible_pages([vis_0.page, vis_1.page]);

        let mut visited: HashSet<CanonicalState> = HashSet::new();
        let mut frontier: VecDeque<(ReaderThumbQueue, Vec<(u64, ThumbKey)>)> = VecDeque::new();
        visited.insert(canonicalize(&init, &[]));
        frontier.push_back((init, Vec::new()));

        let mut witnessed_offscreen_eviction = false;
        let mut witnessed_visible_over_offscreen_pop = false;
        let mut witnessed_visible_lifo_pop = false;
        let mut witnessed_stale_completion = false;
        let mut witnessed_coalesced_dedup = false;

        while let Some((q, live_jobs)) = frontier.pop_front() {
            check_invariants(&q, &live_jobs);

            let mut push_state = |next_q: ReaderThumbQueue, next_jobs: Vec<(u64, ThumbKey)>| {
                check_invariants(&next_q, &next_jobs);
                let canon = canonicalize(&next_q, &next_jobs);
                if visited.insert(canon) {
                    frontier.push_back((next_q, next_jobs));
                }
            };

            // Transition 1: enqueue(key) for every key in {vis_0, vis_1, off_0, off_1}.
            for &key in &all_keys {
                let mut next_q = q.clone();
                let before_pending = q.pending.clone();
                let had_offscreen = before_pending
                    .iter()
                    .any(|k| !q.visible_pages.contains(&k.page));
                let was_full = before_pending.len() == CAP;
                let was_new = !q.pending_set.contains(&key) && !q.active.contains(&key);

                let enqueued = next_q.enqueue(key);

                // (e) Queue-full eviction drops an off-screen page before any visible page
                //     whenever any off-screen page exists in `pending`.
                if was_full && was_new {
                    if had_offscreen {
                        assert!(enqueued);
                        let evicted: Vec<ThumbKey> = before_pending
                            .iter()
                            .copied()
                            .filter(|k| !next_q.pending_set.contains(k))
                            .collect();
                        assert_eq!(evicted.len(), 1);
                        assert!(
                            !next_q.visible_pages.contains(&evicted[0].page),
                            "queue-full eviction must drop an off-screen page before any visible page"
                        );
                        witnessed_offscreen_eviction = true;
                    } else if q.visible_pages.contains(&key.page) {
                        assert!(enqueued);
                    } else {
                        assert!(!enqueued);
                        assert_eq!(next_q.pending, before_pending);
                    }
                }
                push_state(next_q, live_jobs.clone());
            }

            // Transition 2: pop_next().
            {
                let mut next_q = q.clone();
                let mut next_jobs = live_jobs.clone();
                let popped = next_q.pop_next();
                if q.in_flight >= MAX_FLY || q.pending.is_empty() {
                    assert!(popped.is_none());
                } else {
                    let (popped_gen, popped_key) =
                        popped.expect("pop_next must yield a job when slot is free");
                    assert_eq!(popped_gen, q.generation);
                    // (d) Visible page ALWAYS selected before any off-screen page, in LIFO order.
                    let expected_vis = q
                        .pending
                        .iter()
                        .rposition(|k| q.visible_pages.contains(&k.page))
                        .map(|idx| q.pending[idx]);
                    let has_offscreen =
                        q.pending.iter().any(|k| !q.visible_pages.contains(&k.page));
                    let vis_count = q
                        .pending
                        .iter()
                        .filter(|k| q.visible_pages.contains(&k.page))
                        .count();
                    if let Some(exp) = expected_vis {
                        assert_eq!(
                            popped_key, exp,
                            "pop_next must pick most recently requested visible page before off-screen"
                        );
                        if has_offscreen {
                            witnessed_visible_over_offscreen_pop = true;
                        }
                        if vis_count >= 2 {
                            witnessed_visible_lifo_pop = true;
                        }
                    } else {
                        assert_eq!(Some(&popped_key), q.pending.back());
                    }
                    next_jobs.push((popped_gen, popped_key));
                    push_state(next_q, next_jobs);
                }
            }

            // Transition 3: complete_job(job_gen, key) for each live job (with & without notify).
            for i in 0..live_jobs.len() {
                let (job_gen, job_key) = live_jobs[i];
                let mut next_q = q.clone();
                let mut next_jobs = live_jobs.clone();
                next_jobs.remove(i);
                let accepted = next_q.complete_job(job_gen, job_key);
                assert_eq!(accepted, job_gen == q.generation);
                if !accepted {
                    witnessed_stale_completion = true;
                }
                if accepted {
                    let mut notified_q = next_q.clone();
                    let was_scheduled = notified_q.notify_scheduled;
                    let spawned = notified_q.schedule_coalesced_notify();
                    // (f) schedule_coalesced_notify returns true at most ONCE while scheduled.
                    assert_eq!(spawned, !was_scheduled);
                    assert!(notified_q.notify_scheduled);
                    assert!(
                        !notified_q.schedule_coalesced_notify(),
                        "second schedule_coalesced_notify while scheduled must return false"
                    );
                    if was_scheduled {
                        witnessed_coalesced_dedup = true;
                    }
                    push_state(notified_q, next_jobs.clone());
                }
                push_state(next_q, next_jobs);
            }

            // Transition 4: fire_coalesced_notify().
            {
                let mut next_q = q.clone();
                let fired = next_q.fire_coalesced_notify();
                assert_eq!(fired, q.notify_scheduled);
                assert!(!next_q.notify_scheduled);
                if fired {
                    push_state(next_q, live_jobs.clone());
                }
            }

            // Transition 5: clear_generation().
            {
                let mut next_q = q.clone();
                next_q.clear_generation();
                assert_eq!(next_q.generation, q.generation.wrapping_add(1));
                assert!(next_q.pending.is_empty());
                assert!(next_q.pending_set.is_empty());
                assert!(next_q.active.is_empty());
                assert_eq!(next_q.in_flight, q.in_flight);
                push_state(next_q, live_jobs.clone());
            }
        }

        assert!(
            visited.len() > 100,
            "BFS should explore full reachable state space (visited={})",
            visited.len()
        );
        assert!(witnessed_offscreen_eviction);
        assert!(witnessed_visible_over_offscreen_pop);
        assert!(witnessed_visible_lifo_pop);
        assert!(witnessed_stale_completion);
        assert!(witnessed_coalesced_dedup);

        // Edge case: when queue is completely full of visible pages, an off-screen enqueue never
        // evicts a visible entry, whereas a new visible entry evicts the oldest visible entry.
        let vis_2 = ThumbKey {
            page: 2,
            rotation: 0,
            appearance: PageAppearance::Normal,
        };
        let mut all_vis = ReaderThumbQueue::with_limits(2, 2);
        all_vis.set_visible_pages([vis_0.page, vis_1.page, vis_2.page]);
        assert!(all_vis.enqueue(vis_0));
        assert!(all_vis.enqueue(vis_1));
        assert!(!all_vis.enqueue(off_0));
        assert_eq!(all_vis.pending.len(), 2);
        assert!(all_vis.pending_set.contains(&vis_0));
        assert!(all_vis.pending_set.contains(&vis_1));
        assert!(all_vis.enqueue(vis_2));
        assert!(!all_vis.pending_set.contains(&vis_0));
        assert!(all_vis.pending_set.contains(&vis_1));
        assert!(all_vis.pending_set.contains(&vis_2));
    }

    #[test]
    fn best_instant_thumbnail_prefers_exact_then_rendered_then_stale_then_fallback() {
        let exact_thumb = make_test_render_image(4, 4);
        let rendered_page = make_test_render_image(8, 8);
        let stale_page = make_test_render_image(6, 6);
        let fallback_thumb = make_test_render_image(3, 3);

        let mut thumbs: HashMap<ThumbKey, Arc<RenderImage>> = HashMap::new();
        let mut rendered: HashMap<RenderKey, Arc<RenderImage>> = HashMap::new();
        let mut stale: HashMap<usize, Arc<RenderImage>> = HashMap::new();

        // Empty -> None.
        assert!(
            select_best_instant_thumbnail(&thumbs, &rendered, &stale, 2, 0, PageAppearance::Dark, true)
                .is_none()
        );

        // 4. Stale-appearance thumbnail fallback.
        thumbs.insert(
            ThumbKey {
                page: 2,
                rotation: 0,
                appearance: PageAppearance::Normal,
            },
            Arc::clone(&fallback_thumb),
        );
        let pick = select_best_instant_thumbnail(
            &thumbs,
            &rendered,
            &stale,
            2,
            0,
            PageAppearance::Dark,
            true,
        )
        .expect("fallback thumb");
        assert!(Arc::ptr_eq(&pick, &fallback_thumb));

        // 3. Stale page cache wins over wrong-appearance thumbnail when visual state matches,
        //    and is skipped when visual state does not match.
        stale.insert(2, Arc::clone(&stale_page));
        let pick_mismatch = select_best_instant_thumbnail(
            &thumbs,
            &rendered,
            &stale,
            2,
            0,
            PageAppearance::Dark,
            false,
        )
        .expect("fallback when stale visual mismatched");
        assert!(Arc::ptr_eq(&pick_mismatch, &fallback_thumb));

        let pick_stale = select_best_instant_thumbnail(
            &thumbs,
            &rendered,
            &stale,
            2,
            0,
            PageAppearance::Dark,
            true,
        )
        .expect("matching stale page");
        assert!(Arc::ptr_eq(&pick_stale, &stale_page));

        // 2. Rendered full-page bitmap with matching rot & appearance wins over stale page.
        rendered.insert(
            RenderKey {
                page: 2,
                scale_x100: 150,
                rotation: 0,
                appearance: PageAppearance::Dark,
            },
            Arc::clone(&rendered_page),
        );
        let pick_rendered = select_best_instant_thumbnail(
            &thumbs,
            &rendered,
            &stale,
            2,
            0,
            PageAppearance::Dark,
            true,
        )
        .expect("matching rendered page");
        assert!(Arc::ptr_eq(&pick_rendered, &rendered_page));

        // 1. Exact thumbnail wins over everything else.
        thumbs.insert(
            ThumbKey {
                page: 2,
                rotation: 0,
                appearance: PageAppearance::Dark,
            },
            Arc::clone(&exact_thumb),
        );
        let pick_exact = select_best_instant_thumbnail(
            &thumbs,
            &rendered,
            &stale,
            2,
            0,
            PageAppearance::Dark,
            true,
        )
        .expect("exact thumb");
        assert!(Arc::ptr_eq(&pick_exact, &exact_thumb));
    }

    #[test]
    fn proof_downscale_figure_render_image_bounds_and_preserves_bgra_channels() {
        let make_solid_bgra = |w: u32, h: u32, bgra: [u8; 4]| -> Arc<RenderImage> {
            let pixel_count = (w as usize) * (h as usize);
            let mut raw = Vec::with_capacity(pixel_count * 4);
            for _ in 0..pixel_count {
                raw.extend_from_slice(&bgra);
            }
            let rgba = image::RgbaImage::from_raw(w, h, raw).expect("valid rgba dimensions");
            Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)]))
        };

        // Images at or below 1400x1400 must be returned untouched without reallocation.
        for (w, h) in [(640, 480), (1400, 900), (1400, 1400)] {
            let src = make_solid_bgra(w, h, [24, 137, 211, 255]);
            let out = downscale_figure_render_image(Arc::clone(&src));
            assert!(
                Arc::ptr_eq(&out, &src),
                "image {w}x{h} <= {MAX_READING_FIGURE_PX} must be returned untouched"
            );
        }

        // Oversized landscape and portrait BGRA8 images must downscale into <= 1400 max dim
        // while preserving distinct [B, G, R, A] channels without channel swapping.
        let color = [24u8, 137, 211, 255];
        for (src_w, src_h, exp_w, exp_h) in [
            (2800u32, 1400u32, 1400i32, 700i32),
            (1600u32, 2400u32, 933i32, 1400i32),
        ] {
            let src = make_solid_bgra(src_w, src_h, color);
            let out = downscale_figure_render_image(Arc::clone(&src));
            assert!(!Arc::ptr_eq(&out, &src));
            let sz = out.size(0);
            assert_eq!(sz.width.0, exp_w);
            assert_eq!(sz.height.0, exp_h);
            assert!(sz.width.0 <= MAX_READING_FIGURE_PX as i32);
            assert!(sz.height.0 <= MAX_READING_FIGURE_PX as i32);

            let bytes = out.as_bytes(0).expect("downscaled BGRA bytes");
            assert_eq!(bytes.len(), (exp_w as usize) * (exp_h as usize) * 4);
            for (idx, px) in bytes.chunks_exact(4).enumerate() {
                assert!(
                    px[0].abs_diff(color[0]) <= 1
                        && px[1].abs_diff(color[1]) <= 1
                        && px[2].abs_diff(color[2]) <= 1
                        && px[3].abs_diff(color[3]) <= 1,
                    "BGRA channel mismatch at pixel {idx} for {src_w}x{src_h}: got {px:?}, expected {color:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod evidence_jump_tests {
    use super::*;
    use crate::paper_markdown::{build_paper_markdown, ReaderJump};
    use crate::pdf_engine::register_memory_pdf;
    use gpui::{size, TestAppContext};

    fn synthetic_text_pdf(pages: usize) -> Vec<u8> {
        let contents: Vec<String> = (1..=pages)
            .map(|n| {
                format!(
                    "BT /F1 12 Tf 72 700 Td (Unique phrase on page {n} for citation jump testing.) Tj \
                     0 -18 Td (Second sentence on page {n} confirms the quote.) Tj ET"
                )
            })
            .collect();
        crate::test_pdf::pdf_with_pages(&contents, &[])
    }

    fn wait_for_ready(cx: &mut gpui::VisualTestContext, reader: &Entity<ReaderView>) {
        for _ in 0..80 {
            cx.run_until_parked();
            if cx.read(|cx| reader.read(cx).is_ready_for_test()) {
                return;
            }
            cx.executor().advance_clock(std::time::Duration::from_millis(50));
        }
        panic!("ReaderView did not finish loading synthetic PDF");
    }

    fn wait_for_analysis(cx: &mut gpui::VisualTestContext, reader: &Entity<ReaderView>) {
        for _ in 0..80 {
            cx.run_until_parked();
            if cx.read(|cx| reader.read(cx).analysis_ready) {
                return;
            }
            cx.executor().advance_clock(std::time::Duration::from_millis(50));
        }
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    fn click_selector(vcx: &mut gpui::VisualTestContext, selector: &'static str) {
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("not visible: {selector}"));
        vcx.simulate_click(bounds.center(), Default::default());
        vcx.run_until_parked();
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    #[gpui::test]
    fn auto_selection_end_to_end(cx: &mut TestAppContext) {
        translation_controls::FIXTURE_REQUESTS.set(0);
        let path = "mem://automatic.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(2));
        cx.executor().allow_parking();
        let app = AppState::open(Some(":memory:".to_owned()), false).unwrap();
        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new("ATT_AUTO".into(), "Test".into(), Some(path), state, cx)
        });
        vcx.simulate_resize(size(px(1280.), px(860.)));
        wait_for_ready(vcx, &reader);
        wait_for_analysis(vcx, &reader);
        // The previous process may have saved Reading View as its last mode.
        vcx.update(|_, cx| {
            reader.update(cx, |v, cx| {
                v.set_reading_view_for_test(false);
                cx.notify();
            })
        });
        vcx.run_until_parked();
        let restored = std::env::var_os("ZN_AUTO_RESTART_TEST").is_some();
        assert_eq!(vcx.read(ReaderView::auto_enabled), restored);
        let drag = |vcx: &mut gpui::VisualTestContext, first: usize, last: usize| {
            let (from, to) = vcx.read(|cx| {
                let v = reader.read(cx);
                let b = v.page_bounds_for_test(0).unwrap();
                let words = &v.doc.as_ref().unwrap().page_words[0];
                let pt = |i: usize| {
                    let w = &words[i];
                    point(
                        b.left() + b.size.width * (w.x + w.w * 0.5),
                        b.top() + b.size.height * (w.y + w.h * 0.5),
                    )
                };
                (pt(first), pt(last))
            });
            vcx.simulate_mouse_down(from, MouseButton::Left, Default::default());
            vcx.simulate_mouse_move(to, Some(MouseButton::Left), Default::default());
            vcx.run_until_parked();
            assert!(
                vcx.debug_bounds("reader-translation-panel").is_none(),
                "drag in progress"
            );
            vcx.simulate_mouse_up(to, MouseButton::Left, Default::default());
            vcx.run_until_parked();
            assert!(
                vcx.debug_bounds("reader-float-translate").is_some(),
                "PDF drag"
            );
        };
        let settle = |vcx: &mut gpui::VisualTestContext| {
            vcx.executor()
                .advance_clock(std::time::Duration::from_millis(250));
            vcx.run_until_parked();
            assert!(
                vcx.debug_bounds("reader-translation-copy").is_some(),
                "expected translation"
            );
        };
        drag(vcx, 0, 1);
        if !restored {
            assert!(vcx.debug_bounds("reader-translation-panel").is_none());
            click_selector(vcx, "reader-float-translate");
            let toggle = vcx.debug_bounds("selection-auto").unwrap();
            let lang = vcx.debug_bounds("selection-target").unwrap();
            assert!(
                toggle.right() < lang.left()
                    && (f32::from(toggle.center().y - lang.center().y)).abs() <= 1.
            );
            click_selector(vcx, "selection-auto");
            assert!(vcx.read(ReaderView::auto_enabled));
            click_selector(vcx, "reader-float-translate");
            assert!(vcx.debug_bounds("reader-translation-panel").is_none());
            drag(vcx, 0, 1);
            assert!(
                vcx.debug_bounds("reader-translation-copy").is_some(),
                "instant cache hit"
            );
            click_selector(vcx, "reader-float-close");
            drag(vcx, 2, 3);
            assert!(vcx.debug_bounds("reader-translation-panel").is_some());
            click_selector(vcx, "reader-float-translate");
            vcx.executor()
                .advance_clock(std::time::Duration::from_millis(250));
            vcx.run_until_parked();
            assert!(
                vcx.debug_bounds("reader-translation-panel").is_none(),
                "canceled request"
            );
            drag(vcx, 4, 5);
        }
        assert!(vcx.debug_bounds("reader-translation-panel").is_some());
        settle(vcx);
        click_selector(vcx, "reader-float-close");
        vcx.update(|_, cx| {
            reader.update(cx, |v, cx| {
                v.set_reading_view_for_test(true);
                cx.notify();
            })
        });
        vcx.run_until_parked();
        let select = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| {
                reader.update(cx, |v, cx| {
                    assert!(v.select_reading_text_for_test(0, "phrase", cx))
                })
            });
            vcx.run_until_parked();
        };
        select(vcx);
        settle(vcx);
        click_selector(vcx, "selection-auto");
        assert!(!vcx.read(ReaderView::auto_enabled));
        click_selector(vcx, "reader-float-close");
        select(vcx);
        assert!(
            vcx.debug_bounds("reader-translation-panel").is_none(),
            "manual mode"
        );
        click_selector(vcx, "reader-float-translate");
        assert!(vcx.debug_bounds("reader-translation-copy").is_some());
        if !restored && std::env::var_os("ZN_TRANSLATION_UI_TEST").is_some() {
            click_selector(vcx, "selection-auto");
        }
        {
            assert_eq!(
                translation_controls::FIXTURE_REQUESTS.get(),
                if restored { 2 } else { 3 }
            );
        }
        eprintln!(
            "PDF and Reading View Auto: restored={restored}, final={}",
            vcx.read(ReaderView::auto_enabled)
        );
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    #[gpui::test]
    fn reading_bilingual_and_close(cx: &mut TestAppContext) {
        let path = "mem://bilingual.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(2));
        cx.executor().allow_parking();
        let app = AppState::open(Some(":memory:".to_owned()), false).unwrap();
        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new("ATT_BIL".into(), "Test".into(), Some(path), state, cx)
        });
        vcx.simulate_resize(size(px(1280.), px(860.)));
        wait_for_ready(vcx, &reader);
        wait_for_analysis(vcx, &reader);
        vcx.update(|_, cx| {
            reader.update(cx, |v, cx| {
                v.set_reading_view_for_test(true);
                cx.notify();
            })
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("reading-bilingual").is_some());
        assert!(vcx.debug_bounds("reading-translation-ready").is_none());
        vcx.update(|_, cx| {
            reader.update(cx, |v, cx| {
                assert!(v.select_reading_text_for_test(0, "phrase", cx));
            })
        });
        vcx.run_until_parked();
        let close = vcx
            .debug_bounds("reader-float-close")
            .expect("reading close");
        let comment = vcx.debug_bounds("reader-add-comment").unwrap();

        assert!((f32::from(close.left() - comment.right()) - 6.).abs() < 1.);
        assert!((f32::from(close.center().y - comment.center().y)).abs() < 1.);
        let offline = std::env::var_os("ZN_TRANSLATION_CACHE_ONLY_TEST").is_some();

        if offline {
            vcx.update(|_, cx| {
                reader.update(cx, |v, cx| {
                    let labels = v.preferred_language(cx);
                    assert_eq!(labels.name, "Français");
                    assert!(labels.enable.contains("paragraphe"));
                })
            });
        }
        if !offline {
            click_selector(vcx, "reader-float-translate");
            click_selector(vcx, "selection-target");
            click_selector(vcx, "language-en");
            vcx.update(|_, cx| {
                reader.update(cx, |v, cx| {
                    let labels = v.preferred_language(cx);
                    assert_eq!(labels.name, "English");
                    assert!(labels.enable.contains("Google Translate"));
                    assert!(labels.disable.contains("Turn off"));
                })
            });
            assert!(vcx.debug_bounds("reader-translation-copy").is_some());
        }
        click_selector(vcx, "reader-float-close");
        assert!(vcx.debug_bounds("reader-float-native-toolbar").is_none());
        click_selector(vcx, "reading-target");
        click_selector(vcx, "language-zh-CN");
        assert!(vcx.debug_bounds("translate-languages").is_none());
        {
            click_selector(vcx, "reading-bilingual");
            assert!(vcx.debug_bounds("reading-translation-ready").is_some());
            vcx.read(|cx| reader.read(cx).assert_bilingual_result(true));
            click_selector(vcx, "reading-target");
            click_selector(vcx, "language-fr");
            vcx.read(|cx| reader.read(cx).assert_bilingual_result(false));
            click_selector(vcx, "reading-bilingual");
            assert!(vcx.debug_bounds("reading-translation-ready").is_none());
        }
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    fn assert_close_position(vcx: &mut gpui::VisualTestContext) -> Bounds<Pixels> {
        let row = vcx.debug_bounds("reader-float-native-toolbar").unwrap();
        let close = vcx.debug_bounds("reader-float-close").unwrap();
        let actions = vcx.debug_bounds("reader-float-actions").unwrap();
        assert!(
            (f32::from(row.right() - close.right())).abs() <= 1.,
            "{row:?} {close:?}"
        );
        assert!(
            (f32::from(close.top() - row.top()) - 1.).abs() <= 1.,
            "{row:?} {close:?}"
        );
        assert!(actions.right() < close.left());
        if row.size.width >= px(540.) {
            assert!(row.size.height <= px(25.), "unexpected second row: {row:?}");
            for id in [
                "reader-float-cite-quote",
                "reader-float-translate",
                "reader-add-comment",
            ] {
                let button = vcx.debug_bounds(id).unwrap();
                assert!(
                    (f32::from(close.center().y - button.center().y)).abs() <= 1.,
                    "{id}"
                );
                assert!(button.right() < close.left(), "{id}");
            }
        }
        close
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    #[gpui::test]
    fn selection_close_stays_top_right(cx: &mut TestAppContext) {
        let path = "mem://selection-close.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(2));
        cx.executor().allow_parking();
        let app_state = AppState::open(Some(":memory:".to_owned()), false).unwrap();
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new("ATT_CLOSE".into(), "Test".into(), Some(path), state, cx)
        });
        vcx.simulate_resize(size(px(1200.), px(800.)));
        wait_for_ready(vcx, &reader);
        for (width, scale, ai) in [
            (1200., 1., false),
            (795., 1., false),
            (720., 1., false),
            (620., 1., false),
            (520., 1., false),
            (380., 1., false),
            (300., 1., false),
            (1200., 1.25, true),
            (810., 1.25, true),
            (620., 1.25, true),
        ] {
            vcx.simulate_resize(size(px(width), px(700.)));
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let mut theme = cx.global::<ThemeTokens>().clone();
                theme.scale = scale;
                cx.set_global(theme);
                reader.update(cx, |view, cx| {
                    view.state.update(cx, |st, _| st.ai_chat.enabled = ai);
                    // A resize can change both PDF zoom and scroll offset.
                    // Place the synthetic selection within the visible page.
                    let page = view.page_bounds_for_test(0).unwrap();
                    let pane = view.pane_bounds.borrow().unwrap();
                    let top = page.top().max(pane.top());
                    let bottom = page.bottom().min(pane.bottom());
                    let y = f32::from(top - page.top() + (bottom - top) * 0.5)
                        / f32::from(page.size.height);
                    view.selection = Some(TextSelection {
                        page_index: 0,
                        anchor: (0.1, y),
                        focus: (0.6, y + 0.02),
                        dragging: false,
                        is_note_pin: false,
                        rects: vec![NormalizedRect {
                            x: 0.1,
                            y,
                            w: 0.5,
                            h: 0.02,
                        }],
                        text: if ai {
                            "W".repeat(48)
                        } else {
                            "contrastive".into()
                        },
                        is_placeholder: false,
                        translation: None,
                    });
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            let close = assert_close_position(vcx);
            assert!(close.right() < px(width), "width={width}, close={close:?}");
            if width == 1200. && scale == 1. {
                let preview = vcx.debug_bounds("reader-float-preview").unwrap();
                assert!(preview.size.width > px(50.), "{preview:?}");
            }
            vcx.simulate_click(close.center(), Default::default());
            vcx.run_until_parked();
            assert!(vcx.debug_bounds("reader-float-native-toolbar").is_none());
        }
    }

    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    #[gpui::test]
    fn selection_translation_stays_in_card(cx: &mut TestAppContext) {
        use translation::Panel;
        let path = "mem://selection-translation.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(2));
        cx.executor().allow_parking();
        let app_state = AppState::open(Some(":memory:".to_owned()), false).unwrap();
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new("ATT_TRANSLATE".into(), "Test".into(), Some(path), state, cx)
        });
        vcx.simulate_resize(size(px(1200.), px(800.)));
        wait_for_ready(vcx, &reader);

        vcx.update(|_, cx| {
            reader.update(cx, |view, cx| {
                view.selection = Some(TextSelection {
                    page_index: 0,
                    anchor: (0.1, 0.15),
                    focus: (0.6, 0.17),
                    dragging: false,
                    is_note_pin: false,
                    rects: vec![NormalizedRect {
                        x: 0.1,
                        y: 0.15,
                        w: 0.5,
                        h: 0.02,
                    }],
                    text: "Optical properties".into(),
                    is_placeholder: false,
                    translation: None,
                });
                cx.notify();
            });
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("reader-translation-panel").is_none());
        let button = vcx.debug_bounds("reader-float-translate").unwrap();
        vcx.simulate_click(button.center(), Default::default());
        vcx.run_until_parked();
        assert_close_position(vcx);
        let panel = vcx
            .debug_bounds("reader-translation-panel")
            .expect("inline translation");
        assert!(panel.size.height > px(30.));
        assert!(panel.top() >= vcx.debug_bounds("reader-float-translate").unwrap().bottom());
        {
            let target = vcx.debug_bounds("selection-target").unwrap();
            assert!(target.right() < vcx.debug_bounds("reader-translation-copy").unwrap().left());
            click_selector(vcx, "selection-target");
            click_selector(vcx, "language-fr");
            vcx.read(|cx| {
                let sel = reader.read(cx).selection.as_ref().unwrap();
                assert!(
                    matches!(&sel.translation, Some(Panel::Ready { text, .. })
                    if text.to_lowercase().contains("opti")),
                    "{:?}",
                    sel.translation
                );
            });
            click_selector(vcx, "selection-target");
            click_selector(vcx, "language-zh-CN");
        }
        vcx.update(|_, cx| {
            reader.update(cx, |view, cx| {
                let s = view
                    .selection
                    .as_mut()
                    .expect("selection survives clicking toolbar");
                assert!(
                    matches!(&s.translation, Some(Panel::Ready { text, .. })
                        if text.contains("光学")),
                    "{:?}",
                    s.translation
                );
                s.translation = Some(Panel::Ready {
                    text: "光学性质。".repeat(160).into(),
                    copied: false,
                });
                cx.notify();
            });
        });
        vcx.simulate_resize(size(px(620.), px(530.)));
        vcx.run_until_parked();
        assert_close_position(vcx);
        let panel = vcx.debug_bounds("reader-translation-panel").unwrap();
        assert!(
            panel.left() >= px(0.) && panel.right() <= px(620.),
            "{panel:?}"
        );
        assert!(
            panel.top() >= px(0.) && panel.bottom() <= px(530.),
            "{panel:?}"
        );
        let copy = vcx.debug_bounds("reader-translation-copy").unwrap();
        vcx.simulate_click(copy.center(), Default::default());
        vcx.run_until_parked();
        assert_eq!(
            vcx.read(|cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            "光学性质。".repeat(160)
        );
        let button = vcx.debug_bounds("reader-float-translate").unwrap();
        vcx.simulate_click(button.center(), Default::default());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("reader-translation-panel").is_none());
        assert!(vcx.debug_bounds("reader-float-translate").is_some());
    }

    #[gpui::test]
    fn evidence_jump_in_page_view_highlights_without_find_or_view_switch(cx: &mut TestAppContext) {
        let path = "mem://ev-jump-page.pdf".to_owned();
        let bytes = synthetic_text_pdf(4);
        register_memory_pdf(&path, bytes.clone());
        cx.executor().allow_parking();
        let app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new("ATT_EV_PAGE".to_owned(), "Page PDF".to_owned(), Some(path), state, cx)
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        wait_for_analysis(vcx, &reader);

        let jumped = vcx.update(|_, cx| {
            reader.update(cx, |view, cx| {
                let doc = view.doc.clone().expect("doc loaded");
                let pm = build_paper_markdown(&doc);
                let line = pm
                    .lines
                    .iter()
                    .find(|l| l.page_index == 2 && l.text.contains("Unique phrase on page 3"))
                    .expect("line on page 3");
                let ev = pm.resolve(&format!("L{}", line.number)).expect("resolve line");
                // Only the cited words are marked, not their whole paragraph.
                let words = &doc.page_words[2];
                let cited: Vec<usize> = line.words.iter().map(|w| w.word_index as usize).collect();
                let marks = evidence_marks(&doc, &ev, 2);
                let marked = |w: &TextWord| {
                    let (x, y) = (w.x + w.w / 2.0, w.y + w.h / 2.0);
                    marks.iter().any(|(_, r)| {
                        x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
                    })
                };
                for (i, word) in words.iter().enumerate() {
                    assert_eq!(marked(word), cited.contains(&i), "word {:?}", word.text);
                }
                assert!(!view.reading_view_for_test());
                view.jump_to_evidence(ReaderJump::from_evidence(ev), cx)
            })
        });
        assert!(jumped);
        vcx.run_until_parked();
        vcx.read(|cx| {
            let v = reader.read(cx);
            assert!(!v.reading_view_for_test(), "must not switch view");
            assert!(!v.find_open_for_test(), "must not open Find box");
            assert_eq!(v.current_page_for_test(), 2);
            assert_eq!(v.jump_highlight_page_for_test(), Some(2));
        });
    }

    #[gpui::test]
    fn a_cited_line_past_the_pages_read_on_opening_is_found(cx: &mut TestAppContext) {
        let path = "mem://ev-jump-long.pdf".to_owned();
        let bytes = synthetic_text_pdf(crate::pdf_engine::OPEN_WORD_PAGES + 4);
        register_memory_pdf(&path, bytes.clone());
        let target = crate::pdf_engine::OPEN_WORD_PAGES + 2;
        let doc = PdfDocumentData::from_bytes(bytes).expect("open");
        assert!(doc.words(target).is_empty(), "opening leaves the later pages out");
        let pm = build_paper_markdown(&doc);
        let line = pm
            .lines
            .iter()
            .find(|l| l.page_index == target)
            .expect("the later pages are in the numbered text");
        assert_eq!(doc.words(target)[line.words[0].word_index as usize].text, "Unique");
        assert_eq!(pm.notice, None);

        cx.executor().allow_parking();
        let mut app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        app_state.pending_reader_evidence_jump = Some(zn_ui_state::PendingReaderJump::for_page(
            "ATT_EV_LONG",
            0,
            Some(format!("L{}", line.number)),
        ));
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new("ATT_EV_LONG".to_owned(), "Long".to_owned(), Some(path), state, cx)
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        wait_for_analysis(vcx, &reader);
        for _ in 0..80 {
            vcx.run_until_parked();
            if vcx.read(|cx| reader.read(cx).current_page_for_test()) == target {
                break;
            }
            vcx.executor().advance_clock(std::time::Duration::from_millis(50));
        }
        vcx.read(|cx| {
            let view = reader.read(cx);
            assert_eq!(view.current_page_for_test(), target);
            assert_eq!(view.jump_highlight_page_for_test(), Some(target));
        });
    }

    #[gpui::test]
    fn evidence_jump_in_reading_view_highlights_without_find_or_view_switch(cx: &mut TestAppContext) {
        let path = "mem://ev-jump-reading.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(4));
        cx.executor().allow_parking();
        let app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                "ATT_EV_READ".to_owned(),
                "Reading PDF".to_owned(),
                Some(path),
                state,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        wait_for_analysis(vcx, &reader);

        let jumped = vcx.update(|_, cx| {
            reader.update(cx, |view, cx| {
                view.set_reading_view_for_test(true);
                let doc = view.doc.clone().expect("doc loaded");
                let pm = build_paper_markdown(&doc);
                let line = pm
                    .lines
                    .iter()
                    .find(|l| l.page_index == 3 && l.text.contains("Unique phrase on page 4"))
                    .expect("line on page 4");
                let ev = pm.resolve(&format!("L{}", line.number)).expect("resolve line");
                view.jump_to_evidence(ReaderJump::from_evidence(ev), cx)
            })
        });
        assert!(jumped);
        vcx.run_until_parked();
        vcx.read(|cx| {
            let v = reader.read(cx);
            assert!(v.reading_view_for_test(), "must stay in Reading View");
            assert!(!v.find_open_for_test(), "must not open Find box");
            assert_eq!(v.current_page_for_test(), 3);
            assert!(
                v.evidence_reading_highlight_for_test().is_some(),
                "expected active Reading View evidence highlight"
            );
        });
    }

    #[gpui::test]
    fn evidence_jump_before_doc_load_waits_and_applies_page_and_highlight(cx: &mut TestAppContext) {
        let path = "mem://ev-jump-pending.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(4));
        cx.executor().allow_parking();
        let mut app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        app_state.pending_reader_evidence_jump = Some(zn_ui_state::PendingReaderJump {
            key: "ATT_EV_WAIT".to_owned(),
            page: 2,
            locator: Some("p=3".to_owned()),
            quote: Some("Unique phrase on page 3".to_owned()),
            figure_key: None,
            block_index: None,
            line_range: None,
            words: Vec::new(),
            rect: None,
            short_label: Some("p. 3".to_owned()),
        });
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                "ATT_EV_WAIT".to_owned(),
                "Pending PDF".to_owned(),
                Some(path),
                state,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        vcx.run_until_parked();
        vcx.read(|cx| {
            let v = reader.read(cx);
            assert!(!v.find_open_for_test(), "must not open Find box");
            assert_eq!(v.current_page_for_test(), 2);
        });
    }

    #[gpui::test]
    fn pending_reader_jump_before_open_preserves_page(cx: &mut TestAppContext) {
        let path = "mem://legacy-jump-pending.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(4));
        cx.executor().allow_parking();
        let mut app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        app_state.pending_reader_jump = Some(("ATT_LEG_WAIT".to_owned(), 3, None));
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                "ATT_LEG_WAIT".to_owned(),
                "Legacy Jump PDF".to_owned(),
                Some(path),
                state,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        vcx.run_until_parked();
        vcx.read(|cx| {
            let v = reader.read(cx);
            assert_eq!(v.current_page_for_test(), 3);
        });
    }

    #[gpui::test]
    fn ask_ai_is_noop_when_ai_chat_is_disabled(cx: &mut TestAppContext) {
        let path = "mem://ask-ai-off.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(2));
        cx.executor().allow_parking();
        let app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        assert!(!app_state.ai_chat.enabled);
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                "ATT_AI_OFF".to_owned(),
                "AI Off PDF".to_owned(),
                Some(path),
                state.clone(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        wait_for_analysis(vcx, &reader);

        vcx.update(|_, cx| {
            reader.update(cx, |view, cx| {
                view.ask_ai_from_figure("Figure 2", "Caption", 0, cx);
                view.ask_ai_from_table(Some("Table 1"), "Cap", 0, &[], &[], cx);
                view.ask_ai_from_section("Intro", 0, cx);
                assert!(view.state.read(cx).pending_chat_quotes.is_empty());
            });
        });
    }

    #[gpui::test]
    fn ask_ai_figure_table_and_repeated_phrase_provenance(cx: &mut TestAppContext) {
        let mut words = Vec::new();
        let push = |out: &mut Vec<TextWord>, text: &str, y: f32, line: u32| {
            let mut x = 0.08f32;
            for tok in text.split_whitespace() {
                let w = (tok.len() as f32 * 0.009).max(0.015);
                out.push(TextWord {
                    text: tok.to_owned(),
                    x,
                    y,
                    w,
                    h: 0.014,
                    line,
                    vertical: false,
                    style: Default::default(),
                });
                x += w + 0.008;
            }
        };
        // Same phrase appears TWICE in two different paragraphs.
        push(&mut words, "Repeated phrase appears here.", 0.14, 0);
        push(&mut words, "Another sentence separates them.", 0.17, 1);
        push(&mut words, "Repeated phrase appears here.", 0.30, 2);
        let doc = Arc::new(PdfDocumentData {
            bytes: Arc::new(Vec::new()),
            is_demo: true,
            page_dims: vec![(612.0, 792.0)],
            page_words: vec![words],
            page_texts: vec!["Repeated phrase appears here.".to_owned()],
            outline: Vec::new(),
            annotations: Vec::new(),
            later_words: Default::default(),
            rules: Default::default(),
        });
        let pm = build_paper_markdown(&doc);
        let repeated_lines: Vec<_> = pm
            .lines
            .iter()
            .filter(|l| l.text.contains("Repeated phrase"))
            .collect();
        assert_eq!(repeated_lines.len(), 2);

        // Selecting the SECOND occurrence by rect resolves to the SECOND line, not the first.
        let second_rect = NormalizedRect {
            x: 0.07,
            y: 0.29,
            w: 0.60,
            h: 0.03,
        };
        let second_words = words_overlapping_rects(&doc, 0, &[second_rect]);
        let (loc2, _) = locator_for_word_pairs(&pm, &second_words).expect("loc2");
        assert_eq!(loc2, format!("L{}", repeated_lines[1].number));

        // Selecting across both occurrences gives a range covering both lines.
        let span_rect = NormalizedRect {
            x: 0.07,
            y: 0.13,
            w: 0.60,
            h: 0.20,
        };
        let span_words = words_overlapping_rects(&doc, 0, &[span_rect]);
        let (loc_span, _) = locator_for_word_pairs(&pm, &span_words).expect("loc_span");
        assert_eq!(
            loc_span,
            format!(
                "L{}-L{}",
                repeated_lines[0].number, repeated_lines[1].number
            )
        );

        // Truncation keeps full line range and ends with ellipsis.
        let long = "x".repeat(4500);
        let trunc = truncate_chat_quote_text(&long);
        assert!(trunc.ends_with('…'));
        assert_eq!(trunc.chars().count(), 4001);

        // Figure/table actions emit fig=/tbl= when AI chat is enabled.
        let path = "mem://ask-ai-on.pdf".to_owned();
        register_memory_pdf(&path, synthetic_text_pdf(2));
        cx.executor().allow_parking();
        let mut app_state =
            AppState::open(Some(":memory:".to_owned()), false).expect("open in-memory db");
        app_state.ai_chat.enabled = true;
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let state_for_view = state.clone();
        let (reader, vcx) = cx.add_window_view(move |_, cx| {
            ReaderView::new(
                "ATT_AI_ON".to_owned(),
                "AI On PDF".to_owned(),
                Some(path),
                state_for_view,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        wait_for_ready(vcx, &reader);
        vcx.update(|_, cx| {
            reader.update(cx, |view, cx| {
                view.ask_ai_from_figure("Figure S1", "Extra plot", 1, cx);
                view.ask_ai_from_table(
                    Some("Table 1"),
                    "Metrics",
                    0,
                    &["A".to_owned(), "B".to_owned()],
                    &[vec!["1".to_owned(), "2".to_owned()]],
                    cx,
                );
            });
        });
        let quotes = vcx.update(|_, cx| state.update(cx, |st, _| st.take_pending_chat_quotes()));
        assert_eq!(quotes.len(), 2);
        assert_eq!(quotes[0].kind, zn_ui_state::ChatQuoteKind::Figure);
        assert_eq!(quotes[0].locator.as_deref(), Some("fig=S1"));
        assert_eq!(quotes[1].kind, zn_ui_state::ChatQuoteKind::Table);
        assert_eq!(quotes[1].locator.as_deref(), Some("tbl=1"));
        assert!(quotes[1].text.contains("| A | B |"));
    }
}
