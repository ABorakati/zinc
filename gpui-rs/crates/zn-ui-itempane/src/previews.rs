//! Previews of an item's attachments in the attachments section.
//!
//! * a PDF shows its pages in a strip that scrolls (as the earlier app's attachment preview did):
//!   only the pages in view or near it are drawn, in the background, and kept; "Fit to width"
//!   makes the pages as wide as the pane (on by default, remembered while the app runs);
//! * an image shows the picture itself, scaled to fit;
//! * anything else (saved web pages, Word files, ...) shows a file card with its name, type and
//!   size and an "Open" button;
//! * a file that is not on disk shows "File not found".
//!
//! Only the selected item's attachments are looked at, each one only when the section is drawn,
//! and nothing waits for the files: the work happens on a background thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, ImageSource, ObjectFit, RenderImage,
    ScrollHandle, SharedString, canvas, div, img, prelude::*, px,
};
use zn_ui_state::{AttachmentKind, ChildSummary, ItemDetail, classify_attachment};
use zn_ui_theme::{ThemeTokens, icon, with_alpha};

use crate::ItemPaneView;
use crate::sections::resolve_attachment_path_and_url;

/// How many of an item's attachments get a preview card.
pub(crate) const MAX_PREVIEWS: usize = 6;
/// Previews kept for items that are no longer selected.
const MAX_CACHED: usize = 24;
/// PDFs larger than this are not read just for a preview; they get a file card.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PDF_BYTES: u64 = 256 * 1024 * 1024;
/// Pages are drawn this many times wider than they are shown, so they stay sharp on dense screens.
#[cfg(not(target_arch = "wasm32"))]
const RENDER_OVERSAMPLE: f32 = 1.5;
/// Widest a page is when "Fit to width" is off (a small thumbnail strip).
const THUMB_STRIP_W: f32 = 240.0;
const MIN_PAGE_W: f32 = 96.0;
/// Widest a page gets when fitted to the pane (a US Letter page at 100%).
const MAX_FIT_W: f32 = 816.0;
/// Tallest the scrolling strip gets.
const MAX_STRIP_H: f32 = 460.0;
const MAX_STRIP_H_FIT: f32 = 720.0;
const MIN_STRIP_H: f32 = 80.0;
/// Space either side of a page.
const GUTTER: f32 = 10.0;
const LABEL_H: f32 = 16.0;
const ROW_GAP: f32 = 10.0;
/// Pages drawn beyond the visible part of the strip, as a fraction of its height on each side.
const OVERSCAN: f32 = 0.75;
/// Pages kept after scrolling away from them.
#[cfg(not(target_arch = "wasm32"))]
const MAX_CACHED_PAGES: usize = 40;
/// Width of the preview area before it has been measured.
const DEFAULT_AVAIL_W: f32 = 360.0;

/// "Fit to width", shared by every preview and remembered while the app runs (the earlier app
/// kept it as a setting, on by default).
static FIT_WIDTH: AtomicBool = AtomicBool::new(true);

pub(crate) fn fit_width() -> bool {
    FIT_WIDTH.load(Ordering::Relaxed)
}

const THUMB_W: f32 = 96.0;
const THUMB_H: f32 = 124.0;

/// What a preview card shows for one attachment.
#[derive(Clone)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum PreviewState {
    /// Being prepared in the background.
    Loading,
    /// A PDF: every page's size is known, the pages themselves are drawn as they are scrolled to.
    Pdf { doc: Arc<PdfDoc>, size: u64 },
    /// A picture file.
    Image { path: PathBuf, size: u64 },
    /// A file Zinc does not draw (or cannot): name, type and size only.
    Card { kind: AttachmentKind, size: Option<u64> },
    /// The file is not on disk.
    Missing,
}

impl PreviewState {
    /// Short name used by the headless tests.
    #[allow(dead_code)]
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Pdf { .. } => "pdf",
            Self::Image { .. } => "image",
            Self::Card { .. } => "card",
            Self::Missing => "missing",
        }
    }
}

/// A PDF opened for previewing.
pub(crate) struct PdfDoc {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) bytes: Arc<Vec<u8>>,
    /// Width and height of each page, in points.
    pub(crate) sizes: Vec<(f32, f32)>,
}

/// Attachment key, page number and width in pixels the page is shown at.
type PageKey = (String, usize, u32);

/// What the last draw of a PDF preview used (also read by the headless tests).
#[derive(Clone, Copy, Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct LayoutNote {
    pub(crate) page_w: f32,
    pub(crate) first: usize,
    pub(crate) last: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) pages: usize,
}

/// Previews already made (or being made), by attachment key.
#[derive(Default)]
pub(crate) struct AttachmentPreviews {
    entries: HashMap<String, PreviewState>,
    pending: HashSet<String>,
    /// Drawn PDF pages.
    pages: HashMap<PageKey, Arc<RenderImage>>,
    #[cfg(not(target_arch = "wasm32"))]
    pages_pending: HashSet<PageKey>,
    #[cfg(not(target_arch = "wasm32"))]
    pages_failed: HashSet<PageKey>,
    /// Scroll position of each PDF's strip.
    scrolls: HashMap<String, ScrollHandle>,
    /// Width of the preview area, as measured when the last draw painted it (f32 bits).
    avail_bits: Arc<AtomicU32>,
    layouts: RefCell<HashMap<String, LayoutNote>>,
}

/// Geometry of a PDF's strip: one column of pages, each as wide as `page_w`.
pub(crate) struct PdfLayout {
    pub(crate) page_w: f32,
    heights: Vec<f32>,
    offsets: Vec<f32>,
    pub(crate) strip_h: f32,
}

pub(crate) fn pdf_layout(sizes: &[(f32, f32)], avail: f32, fit: bool) -> PdfLayout {
    // Steps of 8 pixels so resizing the pane redraws the pages only now and then.
    let stepped = ((avail - 2.0 * GUTTER) / 8.0).floor() * 8.0;
    let page_w = stepped.clamp(MIN_PAGE_W, if fit { MAX_FIT_W } else { THUMB_STRIP_W });
    let heights: Vec<f32> = sizes
        .iter()
        .map(|(w, h)| (page_w * h / w.max(1.0)).round().max(1.0))
        .collect();
    let mut offsets = Vec::with_capacity(heights.len() + 1);
    offsets.push(0.0);
    for h in &heights {
        let last = *offsets.last().unwrap_or(&0.0);
        offsets.push(last + h + LABEL_H + ROW_GAP);
    }
    let total = *offsets.last().unwrap_or(&0.0);
    let first_h = heights.first().copied().unwrap_or(page_w * 1.294);
    let strip_h = (first_h * 1.45)
        .min((total + ROW_GAP).max(MIN_STRIP_H))
        .min(if fit { MAX_STRIP_H_FIT } else { MAX_STRIP_H });
    PdfLayout { page_w, heights, offsets, strip_h: strip_h.round() }
}

impl PdfLayout {
    fn total(&self) -> f32 {
        *self.offsets.last().unwrap_or(&0.0)
    }

    /// The page at height `y` of the strip's content.
    fn page_at(&self, y: f32) -> usize {
        let n = self.heights.len();
        if n == 0 {
            return 0;
        }
        let (mut lo, mut hi) = (0usize, n - 1);
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            if self.offsets[mid] <= y {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }

    /// Pages `first..last` are in or near the visible part of the strip.
    pub(crate) fn visible(&self, top: f32) -> (usize, usize) {
        let n = self.heights.len();
        if n == 0 {
            return (0, 0);
        }
        let first = self.page_at(top - OVERSCAN * self.strip_h);
        let last = (self.page_at(top + (1.0 + OVERSCAN) * self.strip_h) + 1).min(n);
        (first, last)
    }
}

fn scroll_top(handle: &ScrollHandle) -> f32 {
    f32::from(-handle.offset().y).max(0.0)
}

// Several of these are read only by the headless tests.
#[allow(dead_code)]
impl AttachmentPreviews {
    fn avail(&self) -> f32 {
        let w = f32::from_bits(self.avail_bits.load(Ordering::Relaxed));
        if w >= 1.0 { w } else { DEFAULT_AVAIL_W }
    }

    /// Width of the preview area as last measured (`None` before it was drawn).
    pub(crate) fn measured_width(&self) -> Option<f32> {
        let w = f32::from_bits(self.avail_bits.load(Ordering::Relaxed));
        (w >= 1.0).then_some(w)
    }

    pub(crate) fn layout_note(&self, att_key: &str) -> Option<LayoutNote> {
        self.layouts.borrow().get(att_key).copied()
    }

    pub(crate) fn cached_pages(&self, att_key: &str) -> Vec<usize> {
        let mut v: Vec<usize> =
            self.pages.keys().filter(|(k, _, _)| k == att_key).map(|(_, i, _)| *i).collect();
        v.sort_unstable();
        v
    }

    pub(crate) fn cached_page_width(&self, att_key: &str, page: usize) -> Option<i32> {
        // The page as drawn for the width the strip uses now.
        let w = self.layout_note(att_key)?.page_w as u32;
        self.pages
            .get(&(att_key.to_owned(), page, w))
            .map(|img| img.size(0).width.0)
    }

    pub(crate) fn scroll_handle(&self, att_key: &str) -> Option<ScrollHandle> {
        self.scrolls.get(att_key).cloned()
    }

    /// Drop drawn pages the strip has scrolled well away from (or that are at an old width).
    #[cfg(not(target_arch = "wasm32"))]
    fn trim_pages(&mut self) {
        if self.pages.len() <= MAX_CACHED_PAGES {
            return;
        }
        let layouts = self.layouts.borrow();
        self.pages.retain(|(k, i, w), _| {
            layouts.get(k).is_some_and(|n| {
                n.page_w as u32 == *w && *i + 8 >= n.first && *i <= n.last + 8
            })
        });
        drop(layouts);
        if self.pages.len() > MAX_CACHED_PAGES {
            self.pages.clear();
        }
    }

    pub(crate) fn state(&self, att_key: &str) -> Option<&PreviewState> {
        self.entries.get(att_key)
    }

    /// Called when another item is selected: forget "not found" answers (the file may be back
    /// by the time the item is shown again) and keep the cache small.
    pub(crate) fn on_item_switch(&mut self) {
        self.entries
            .retain(|_, s| matches!(s, PreviewState::Pdf { .. } | PreviewState::Image { .. }));
        if self.entries.len() > MAX_CACHED {
            self.entries.clear();
        }
    }
}

/// Make the preview for one file: look at the file and, for a PDF, read its page sizes.
#[cfg(not(target_arch = "wasm32"))]
fn load_preview(path: Option<String>, kind: AttachmentKind) -> PreviewState {
    let Some(path) = path else {
        return PreviewState::Missing;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return PreviewState::Missing;
    };
    if !meta.is_file() {
        return PreviewState::Missing;
    }
    let size = meta.len();
    match kind {
        AttachmentKind::Pdf if size <= MAX_PDF_BYTES => {
            let Ok(bytes) = std::fs::read(&path) else {
                return PreviewState::Missing;
            };
            let bytes = Arc::new(bytes);
            // Only the page sizes are read here; the pages are drawn as they are scrolled to.
            match zn_ui_reader::pdf_engine::pdf_page_sizes(&bytes) {
                Some(sizes) => PreviewState::Pdf { doc: Arc::new(PdfDoc { bytes, sizes }), size },
                None => PreviewState::Card { kind, size: Some(size) },
            }
        }
        AttachmentKind::Image => PreviewState::Image { path: PathBuf::from(path), size },
        _ => PreviewState::Card { kind, size: Some(size) },
    }
}

impl ItemPaneView {
    /// Start making the previews of the selected item's attachments that are not made yet.
    pub(crate) fn ensure_attachment_previews(
        &mut self,
        detail: &ItemDetail,
        cx: &mut Context<Self>,
    ) {
        let atts: Vec<ChildSummary> = detail
            .children
            .iter()
            .filter(|c| c.item_type == "attachment" && c.link_mode.as_deref() != Some("linked_url"))
            .take(MAX_PREVIEWS)
            .cloned()
            .collect();
        let keys: Vec<String> = atts.iter().map(|a| a.key.clone()).collect();
        for att in atts {
            if self.attachment_previews.entries.contains_key(&att.key)
                || self.attachment_previews.pending.contains(&att.key)
            {
                continue;
            }
            let (path, _url) = resolve_attachment_path_and_url(self, &att.key, cx);
            let hint = path.clone().unwrap_or_else(|| att.title.clone());
            let kind = classify_attachment(att.content_type.as_deref().unwrap_or(""), Some(&hint));

            #[cfg(target_arch = "wasm32")]
            {
                // No file access in the browser: show the file card.
                self.attachment_previews
                    .entries
                    .insert(att.key.clone(), PreviewState::Card { kind, size: None });
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                // Demo items have no file of their own; opening them shows a sample article.
                if self.state.read(cx).is_demo && path.is_none() {
                    self.attachment_previews
                        .entries
                        .insert(att.key.clone(), PreviewState::Card { kind, size: None });
                    continue;
                }
                self.attachment_previews.pending.insert(att.key.clone());
                let key = att.key.clone();
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    let state = cx
                        .background_executor()
                        .spawn(async move { load_preview(path, kind) })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.attachment_previews.pending.remove(&key);
                        view.attachment_previews.entries.insert(key, state);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.ensure_pdf_pages(&keys, cx);
        #[cfg(target_arch = "wasm32")]
        let _ = keys;
    }

    /// Start drawing the PDF pages that are in or near the visible part of each preview's strip
    /// and are not drawn yet. Called on every draw, so scrolling brings new pages in.
    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_pdf_pages(&mut self, keys: &[String], cx: &mut Context<Self>) {
        for key in keys {
            let Some(PreviewState::Pdf { doc, .. }) = self.attachment_previews.entries.get(key)
            else {
                continue;
            };
            let doc = Arc::clone(doc);
            let handle = self
                .attachment_previews
                .scrolls
                .entry(key.clone())
                .or_insert_with(ScrollHandle::new)
                .clone();
            let lay = pdf_layout(&doc.sizes, self.attachment_previews.avail(), fit_width());
            let (first, last) = lay.visible(scroll_top(&handle));
            let w_px = lay.page_w as u32;
            for i in first..last {
                let pk: PageKey = (key.clone(), i, w_px);
                let ap = &mut self.attachment_previews;
                if ap.pages.contains_key(&pk)
                    || ap.pages_pending.contains(&pk)
                    || ap.pages_failed.contains(&pk)
                {
                    continue;
                }
                ap.pages_pending.insert(pk.clone());
                let bytes = Arc::clone(&doc.bytes);
                let pt_w = doc.sizes.get(i).map_or(612.0, |s| s.0).max(1.0);
                let scale = lay.page_w * RENDER_OVERSAMPLE / pt_w;
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    let image = cx
                        .background_executor()
                        .spawn(async move {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                zn_ui_reader::pdf_engine::rasterize_page(
                                    &bytes,
                                    i,
                                    scale,
                                    0,
                                    zn_ui_reader::PageAppearance::Normal,
                                )
                            }))
                            .ok()
                            .flatten()
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        let ap = &mut view.attachment_previews;
                        ap.pages_pending.remove(&pk);
                        match image {
                            Some(img) => {
                                ap.pages.insert(pk, img);
                                ap.trim_pages();
                            }
                            None => {
                                ap.pages_failed.insert(pk);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// Turn "Fit to width" on or off for every PDF preview; the strips go back to the top.
    pub(crate) fn set_fit_width(&mut self, on: bool, cx: &mut Context<Self>) {
        FIT_WIDTH.store(on, Ordering::Relaxed);
        for h in self.attachment_previews.scrolls.values() {
            h.set_offset(gpui::point(px(0.), px(0.)));
        }
        cx.notify();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn size_text(bytes: u64) -> String {
    crate::util::format_file_size(bytes)
}

#[cfg(target_arch = "wasm32")]
fn size_text(_bytes: u64) -> String {
    String::new()
}

/// Plain-language name of a kind of file, for the file card.
fn type_label(kind: AttachmentKind, att: &ChildSummary) -> String {
    match kind {
        // "PDF", or the name of a file type a plugin opens in the reader ("DjVu").
        AttachmentKind::Pdf => zn_ui_state::reader_type_label(
            att.content_type.as_deref().unwrap_or(""),
            Some(&att.title),
        ),
        AttachmentKind::Image => "Image".to_owned(),
        AttachmentKind::Web => {
            if att.title.to_ascii_lowercase().ends_with(".epub") {
                "E-book".to_owned()
            } else {
                "Saved web page".to_owned()
            }
        }
        AttachmentKind::External => {
            let ext = std::path::Path::new(&att.title)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_uppercase());
            match ext {
                Some(e) if !e.is_empty() && e.len() <= 5 => format!("{e} file"),
                _ => "File".to_owned(),
            }
        }
    }
}

/// "PDF · 1.2 MB · 3 annotations" style line.
fn join_meta(kind: &str, size: &str, annotations: i64) -> String {
    let mut parts: Vec<String> = vec![kind.to_owned()];
    if !size.is_empty() {
        parts.push(size.to_owned());
    }
    if annotations > 0 {
        parts.push(if annotations == 1 {
            "1 annotation".to_owned()
        } else {
            format!("{annotations} annotations")
        });
    }
    parts.join(" · ")
}

/// One preview card.
pub(crate) fn render_preview_card(
    view: &ItemPaneView,
    att: &ChildSummary,
    parent_key: &str,
    parent_title: &str,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let state = view
        .attachment_previews
        .state(&att.key)
        .cloned()
        .unwrap_or(PreviewState::Loading);
    let title = if att.title.trim().is_empty() {
        "Attachment".to_owned()
    } else {
        att.title.clone()
    };
    let tab_title = if parent_title.is_empty() {
        title.clone()
    } else {
        parent_title.to_owned()
    };
    let can_open = !matches!(state, PreviewState::Missing | PreviewState::Loading);

    let open = |att_key: String, tab_title: String, parent_key: String| {
        move |this: &mut ItemPaneView,
              _ev: &ClickEvent,
              _w: &mut gpui::Window,
              cx: &mut Context<ItemPaneView>| {
            this.state.update(cx, |s, cx| {
                s.open_attachment_tab(&att_key, &tab_title, &parent_key, cx);
            });
        }
    };

    if let PreviewState::Pdf { doc, size } = &state {
        return render_pdf_card(
            view,
            att,
            doc,
            *size,
            title,
            (tab_title, parent_key.to_owned()),
            theme,
            cx,
        );
    }

    let note = |text: &'static str, color: gpui::Hsla| {
        div()
            .px(px(6.))
            .text_size(px(10.5 * theme.scale))
            .text_color(color)
            .text_center()
            .child(text)
            .into_any_element()
    };

    let (thumb_content, meta, button_label): (AnyElement, String, Option<&'static str>) =
        match &state {
            PreviewState::Loading => (
                note("Loading preview…", theme.muted_foreground),
                "Preparing a preview".to_owned(),
                None,
            ),
            PreviewState::Missing => (
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .child(icon("file", 22., with_alpha(theme.muted_foreground, 0.7)))
                    .child(note("File not found", theme.destructive))
                    .into_any_element(),
                "File not found".to_owned(),
                None,
            ),
            // A PDF has its own card (below), drawn before this point.
            PreviewState::Pdf { .. } => (div().into_any_element(), String::new(), None),
            PreviewState::Image { path, size } => {
                let muted = theme.muted_foreground;
                let scale = theme.scale;
                (
                    img(path.clone())
                        .w(px(THUMB_W - 2.))
                        .h(px(THUMB_H - 2.))
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(move || {
                            div()
                                .px(px(6.))
                                .text_size(px(10.5 * scale))
                                .text_color(muted)
                                .child("Preview unavailable")
                                .into_any_element()
                        })
                        .into_any_element(),
                    join_meta("Image", &size_text(*size), 0),
                    Some("Open"),
                )
            }
            PreviewState::Card { kind, size } => {
                let label = type_label(*kind, att);
                let (icon_name, _) =
                    crate::util::attachment_icon_and_color(att, theme.muted_foreground);
                (
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(icon_name, 24., theme.muted_foreground))
                        .child(
                            div()
                                .px(px(6.))
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .text_center()
                                .child(label.clone()),
                        )
                        .into_any_element(),
                    join_meta(
                        &label,
                        &size.map(size_text).unwrap_or_default(),
                        att.annotation_count,
                    ),
                    Some(if *kind == AttachmentKind::Pdf { "Open in Reader" } else { "Open" }),
                )
            }
        };

    let thumb = div()
        .id(SharedString::from(format!("ip-att-preview-thumb-{}", att.key)))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(THUMB_W))
        .h(px(THUMB_H))
        .rounded(px(5.))
        .overflow_hidden()
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.muted)
        .child(thumb_content)
        .when(can_open, |d| {
            d.cursor_pointer().on_click(cx.listener(open(
                att.key.clone(),
                tab_title.clone(),
                parent_key.to_owned(),
            )))
        });

    let hover_primary = with_alpha(theme.primary, 0.9);
    let open_button = button_label.filter(|_| can_open).map(|label| {
        div()
            .flex()
            .child(
                div()
                    .id(SharedString::from(format!("ip-att-preview-open-{}", att.key)))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .rounded(px(5.))
                    .bg(theme.primary)
                    .px(px(9.))
                    .h(px(24.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_primary))
                    .on_click(cx.listener(open(
                        att.key.clone(),
                        tab_title.clone(),
                        parent_key.to_owned(),
                    )))
                    .child(icon(
                        crate::util::reader_button_icon(att),
                        11.,
                        theme.primary_foreground,
                    ))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_foreground)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            )
    });

    let info = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(4.))
        .child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(12.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title),
        )
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .text_color(if matches!(state, PreviewState::Missing) {
                    theme.destructive
                } else {
                    theme.muted_foreground
                })
                .child(meta),
        )
        .when_some(open_button, |d, b| d.child(b));

    div()
        .flex()
        .items_start()
        .w_full()
        .gap(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .p(px(10.))
        .child(thumb)
        .child(info)
}

/// The card of a PDF: its title and size, "Fit to width" and "Open in Reader", and a strip that
/// scrolls through all of its pages. Only the pages in or near view are put in the strip.
#[allow(clippy::too_many_arguments)]
fn render_pdf_card(
    view: &ItemPaneView,
    att: &ChildSummary,
    doc: &Arc<PdfDoc>,
    size: u64,
    title: String,
    (tab_title, parent_key): (String, String),
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let previews = &view.attachment_previews;
    let fit = fit_width();
    let lay = pdf_layout(&doc.sizes, previews.avail(), fit);
    let handle = previews.scroll_handle(&att.key).unwrap_or_else(ScrollHandle::new);
    let top = scroll_top(&handle);
    let (first, last) = lay.visible(top);
    let pages = doc.sizes.len();
    previews.layouts.borrow_mut().insert(
        att.key.clone(),
        LayoutNote { page_w: lay.page_w, first, last, pages },
    );
    let w_px = lay.page_w as u32;
    let current = (lay.page_at(top + lay.strip_h / 2.0) + 1).min(pages.max(1));

    let open = |att_key: String, tab_title: String, parent_key: String| {
        move |this: &mut ItemPaneView,
              _ev: &ClickEvent,
              _w: &mut gpui::Window,
              cx: &mut Context<ItemPaneView>| {
            this.state.update(cx, |s, cx| {
                s.open_attachment_tab(&att_key, &tab_title, &parent_key, cx);
            });
        }
    };

    // The pages: spacers above and below stand in for the pages that are not drawn.
    let mut column = div()
        .flex()
        .flex_col()
        .w_full()
        .flex_none()
        .pt(px(ROW_GAP))
        .child(div().w_full().h(px(lay.offsets[first])).flex_none());
    for i in first..last {
        let page_h = lay.heights[i];
        let image = previews.pages.get(&(att.key.clone(), i, w_px)).cloned();
        let page = div()
            .id(SharedString::from(format!("ip-att-preview-page-{}-{i}", att.key)))
            .relative()
            .flex_none()
            .w(px(lay.page_w))
            .h(px(page_h))
            .bg(gpui::white())
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .cursor_pointer()
            .on_click(cx.listener(open(att.key.clone(), tab_title.clone(), parent_key.clone())))
            .when_some(image, |d, image| {
                d.child(
                    img(ImageSource::Render(image))
                        .w(px(lay.page_w - 2.))
                        .h(px(page_h - 2.))
                        .object_fit(ObjectFit::Fill),
                )
            });
        column = column.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .flex_none()
                .w_full()
                .pb(px(ROW_GAP))
                .child(page)
                .child(
                    div()
                        .h(px(LABEL_H))
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format!("{}", i + 1)),
                ),
        );
    }
    column = column.child(
        div()
            .w_full()
            .flex_none()
            .h(px((lay.total() - lay.offsets[last.min(pages)]).max(0.))),
    );

    let strip = div()
        .id(SharedString::from(format!("ip-att-preview-strip-{}", att.key)))
        .w_full()
        .h(px(lay.strip_h))
        .rounded(px(8.))
        .bg(theme.muted)
        .overflow_y_scroll()
        .track_scroll(&handle)
        .child(column);

    // Measures the width the strip has; the pages are made as wide as that (when fitting).
    let bits = Arc::clone(&previews.avail_bits);
    let weak = cx.entity().downgrade();
    let measure = canvas(
        move |bounds, _window, app| {
            let w = f32::from(bounds.size.width);
            let old = f32::from_bits(bits.load(Ordering::Relaxed));
            if (w - old).abs() >= 1.0 {
                bits.store(w.to_bits(), Ordering::Relaxed);
                app.defer(move |app| {
                    let _ = weak.update(app, |_, cx| cx.notify());
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();

    let hover_primary = with_alpha(theme.primary, 0.9);
    let hover_chip = with_alpha(theme.foreground, 0.06);
    let (chip_border, chip_bg) = if fit {
        (theme.primary, with_alpha(theme.primary, 0.12))
    } else {
        (theme.border, gpui::transparent_black())
    };
    let fit_chip = div()
        .id(SharedString::from(format!("ip-att-preview-fit-{}", att.key)))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(5.))
        .border_1()
        .border_color(chip_border)
        .bg(chip_bg)
        .px(px(8.))
        .h(px(24.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_chip))
        .on_click(cx.listener(move |this, _ev, _w, cx| this.set_fit_width(!fit_width(), cx)))
        .when(fit, |d| d.child(icon("check", 11., theme.primary)))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child("Fit to width"),
        );
    let open_button = div()
        .id(SharedString::from(format!("ip-att-preview-open-{}", att.key)))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(5.))
        .bg(theme.primary)
        .px(px(9.))
        .h(px(24.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_primary))
        .on_click(cx.listener(open(att.key.clone(), tab_title, parent_key)))
        .child(icon("book-open", 11., theme.primary_foreground))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_foreground)
                .whitespace_nowrap()
                .child("Open in Reader"),
        );

    let meta = join_meta("PDF", &size_text(size), att.annotation_count);
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(8.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .p(px(10.))
        .child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(12.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(meta),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(if pages == 1 {
                            "1 page".to_owned()
                        } else {
                            format!("Page {current} of {pages}")
                        }),
                ),
        )
        .child(div().flex().items_center().gap(px(6.)).child(fit_chip).child(open_button))
        .child(div().relative().w_full().h(px(lay.strip_h)).child(measure).child(strip))
}
