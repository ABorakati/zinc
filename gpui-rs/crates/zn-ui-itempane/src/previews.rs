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
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{
    ClickEvent, Context, DispatchPhase, Div, FontWeight, HitboxBehavior, ImageSource, MouseButton, ObjectFit, RenderImage,
    ScrollEvent, ScrollHandle, SharedString, TouchPhase, canvas, div, img, prelude::*, px,
};
use web_time::Instant;
use zn_ui_state::{
    AttachmentKind, ChildSummary, ItemDetail, MenuAction, ToastKind, classify_attachment,
};
use zn_ui_state::backend::child_menu::CHILD_MENU_W;
use zn_ui_theme::{ThemeTokens, icon, icon_button, with_alpha};

use crate::ItemPaneView;
use crate::header::{is_double_click, page_arrows, page_label, pane_vertical_scrollbar, preview_pointer_probe, text_tooltip, two_pages_button};
use crate::sections::resolve_attachment_path_and_url;
use crate::util::{file_manager_name, reveal_in_file_manager};

/// How many of an item's attachments get a preview card.
pub(crate) const MAX_PREVIEWS: usize = 6;
/// Previews kept for items that are no longer selected.
const MAX_CACHED: usize = 24;
/// PDFs larger than this are not read just for a preview; they get a file card.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PDF_BYTES: u64 = 256 * 1024 * 1024;
/// Pages are drawn this many times wider than they are shown, so they stay sharp on dense screens.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const RENDER_OVERSAMPLE: f32 = 1.5;
const MIN_PAGE_W: f32 = 96.0;
/// Widest a page gets when fitted to the pane (a US Letter page at 100%).
const MAX_FIT_W: f32 = 816.0;
/// Tallest the scrolling strip gets.
const MAX_STRIP_H: f32 = 720.0;
const MIN_STRIP_H: f32 = 80.0;
/// Space either side of a page.
const GUTTER: f32 = 10.0;
const ROW_GAP: f32 = 10.0;
/// Pages drawn beyond the visible part of the strip, as a fraction of its height on each side.
const OVERSCAN: f32 = 0.75;
/// Pages kept after scrolling away from them.
#[cfg(not(target_arch = "wasm32"))]
const MAX_CACHED_PAGES: usize = 40;
/// Maximum evicted preview page textures released from the GPU sprite atlas per frame.
const MAX_PREVIEW_GPU_DROPS_PER_FRAME: usize = 64;
/// Maximum concurrent background PDF page rasterizations (bounds concurrent ephemeral mmaps).
#[cfg(not(target_arch = "wasm32"))]
const MAX_PREVIEW_IN_FLIGHT: usize = 2;
/// Maximum queued preview page rasterization requests.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PREVIEW_QUEUE: usize = 32;
/// Coalescing interval for repainting the item pane after preview pages out of view finish rasterizing.
#[cfg(not(target_arch = "wasm32"))]
const PREVIEW_NOTIFY_COALESCE_MS: u64 = 40;
/// How far below or above the visible part of the pane a strip starts to load its pages.
const STRIP_PRELOAD_DISTANCE: f32 = 300.0;
/// Width of the preview area before it has been measured.
const DEFAULT_AVAIL_W: f32 = 360.0;
/// Pixel width used when rasterizing a PDF page for the top header preview stage.
pub(crate) const HEADER_PREVIEW_W_PX: u32 = 344;
/// Vertically resizable Item Pane top header height limits and layout thresholds.
pub const HEADER_MIN_H: f32 = 110.0;
pub const HEADER_MINIMAL_THRESHOLD_H: f32 = 158.0;
pub const HEADER_DEFAULT_COMPACT_H: f32 = 240.0;
pub const HEADER_STAGE_THRESHOLD_H: f32 = 324.0;
pub const HEADER_DEFAULT_EXPANDED_H: f32 = 356.0;
/// Minimum item pane width (at scale 1.0) at which all 7 section tabs display text labels.
pub const TAB_LABELS_MIN_WIDTH: f32 = 480.0;
/// Default collapsed (compact portrait thumbnail) and expanded heights of the header preview stage.
pub(crate) const HEADER_PREVIEW_COLLAPSED_H: f32 = 154.0;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const HEADER_PREVIEW_EXPANDED_H: f32 = 300.0;
/// Default measured width of the header preview stage before layout runs.
pub(crate) const HEADER_PREVIEW_DEFAULT_STAGE_W: f32 = 350.0;
/// Width cutoff below which the header preview stage uses compact horizontal padding.
pub(crate) const HEADER_PREVIEW_COMPACT_STAGE_W_CUTOFF: f32 = 180.0;
/// Compact horizontal padding around the page sheet in the docked portrait thumbnail.
pub(crate) const HEADER_PREVIEW_COMPACT_PAD_LEFT: f32 = 8.0;
pub(crate) const HEADER_PREVIEW_COMPACT_PAD_RIGHT: f32 = 12.0;
/// Horizontal padding around the page sheet inside the scrollable header preview stage
/// (extra space on the right keeps the sheet clear of the vertical scrollbar track).
pub(crate) const HEADER_PREVIEW_PAD_LEFT: f32 = 12.0;
pub(crate) const HEADER_PREVIEW_PAD_RIGHT: f32 = 16.0;
/// Top inset and vertical gap between consecutive pages in the header PDF preview.
pub(crate) const HEADER_PREVIEW_TOP_PAD: f32 = 10.0;
pub(crate) const HEADER_PREVIEW_PAGE_GAP: f32 = 10.0;
/// Bottom padding below the last page (extra clearance when the floating pager pill is shown).
pub(crate) const HEADER_PREVIEW_BOTTOM_PAD_SINGLE: f32 = 10.0;
pub(crate) const HEADER_PREVIEW_BOTTOM_PAD_MULTI: f32 = 38.0;

/// Height of the picture of an image attachment.
const IMAGE_H: f32 = 180.0;

/// What a preview card shows for one attachment.
#[derive(Clone)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum PreviewState {
    /// Being prepared in the background.
    Loading,
    /// A PDF: every page's size is known, the pages themselves are drawn as they are scrolled to.
    Pdf { doc: Arc<PdfDoc>, size: u64, modified: Option<SystemTime> },
    /// A picture file.
    Image { path: PathBuf, size: u64, modified: Option<SystemTime> },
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
    pub(crate) path: PathBuf,
    /// Width and height of each page, in points.
    pub(crate) sizes: Vec<(f32, f32)>,
}

/// Attachment key, page number and width in pixels the page is shown at.
type PageKey = (String, usize, u32);

/// Insert a rendered page into `pages`, routing any replaced image into `pending_drops` so its
/// GPU sprite atlas entry is never leaked.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn insert_cached_page<K, T>(
    pages: &mut HashMap<K, T>,
    pending_drops: &mut Vec<T>,
    key: K,
    image: T,
) where
    K: Eq + std::hash::Hash,
{
    if let Some(replaced) = pages.insert(key, image) {
        pending_drops.push(replaced);
    }
}

/// Evict off-window / outdated-width pages when `pages` exceeds `max_cached`, and if still over
/// capacity evict the farthest entries down to `max_cached`. Every removed image is pushed into
/// `pending_drops` for explicit GPU atlas reclamation.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn trim_cached_pages<K, T, KeepFn, RankFn>(
    pages: &mut HashMap<K, T>,
    pending_drops: &mut Vec<T>,
    max_cached: usize,
    mut keep: KeepFn,
    mut distance_rank: RankFn,
) where
    K: Eq + std::hash::Hash + Clone + Ord,
    KeepFn: FnMut(&K) -> bool,
    RankFn: FnMut(&K) -> usize,
{
    if pages.len() <= max_cached {
        return;
    }
    let stale_keys: Vec<K> = pages.keys().filter(|k| !keep(k)).cloned().collect();
    for key in stale_keys {
        if let Some(img) = pages.remove(&key) {
            pending_drops.push(img);
        }
    }
    if pages.len() > max_cached {
        let mut keys: Vec<K> = pages.keys().cloned().collect();
        keys.sort_by(|a, b| distance_rank(a).cmp(&distance_rank(b)).then_with(|| a.cmp(b)));
        for key in keys.into_iter().skip(max_cached) {
            if let Some(img) = pages.remove(&key) {
                pending_drops.push(img);
            }
        }
    }
}

/// Clear all cached pages, routing every removed image into `pending_drops`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn clear_cached_pages<K, T>(pages: &mut HashMap<K, T>, pending_drops: &mut Vec<T>) {
    pending_drops.extend(pages.drain().map(|(_, img)| img));
}

/// Drain up to `max_batch` pending GPU image drops through `drop_fn`, returning how many were
/// drained in this frame.
fn drain_pending_drops_batch<T>(
    pending_drops: &mut Vec<T>,
    max_batch: usize,
    mut drop_fn: impl FnMut(T),
) -> usize {
    let count = pending_drops.len().min(max_batch);
    for img in pending_drops.drain(..count) {
        drop_fn(img);
    }
    count
}

/// Bounded, visible-first LIFO scheduler for item-pane PDF preview page rasterization with
/// generation-guarded item switches and single-timer repaint coalescing.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct PreviewPageQueue<K = PageKey>
where
    K: Clone + Eq + std::hash::Hash,
{
    queued: VecDeque<K>,
    queued_set: HashSet<K>,
    active: HashSet<K>,
    failed: HashSet<K>,
    visible: HashSet<K>,
    in_flight: usize,
    notify_scheduled: bool,
    generation: u64,
    max_in_flight: usize,
    max_queue: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl<K> Default for PreviewPageQueue<K>
where
    K: Clone + Eq + std::hash::Hash,
{
    fn default() -> Self {
        Self::with_limits(MAX_PREVIEW_IN_FLIGHT, MAX_PREVIEW_QUEUE)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<K> PreviewPageQueue<K>
where
    K: Clone + Eq + std::hash::Hash,
{
    fn with_limits(max_in_flight: usize, max_queue: usize) -> Self {
        Self {
            queued: VecDeque::new(),
            queued_set: HashSet::new(),
            active: HashSet::new(),
            failed: HashSet::new(),
            visible: HashSet::new(),
            in_flight: 0,
            notify_scheduled: false,
            generation: 0,
            max_in_flight: max_in_flight.max(1),
            max_queue: max_queue.max(1),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn sync_visible(&mut self, keys: impl IntoIterator<Item = K>) {
        self.visible.clear();
        self.visible.extend(keys);
    }

    fn clear_visible(&mut self) {
        self.visible.clear();
    }

    fn extend_visible(&mut self, keys: impl IntoIterator<Item = K>) {
        self.visible.extend(keys);
    }

    /// Queue `key` unless it is already active or permanently failed in the current epoch.
    /// Re-enqueuing a queued key promotes it to the LIFO back without inserting duplicates.
    /// When full, evicts the oldest non-visible queued key before any visible key.
    fn enqueue(&mut self, key: K) -> bool {
        if self.active.contains(&key) || self.failed.contains(&key) {
            return false;
        }
        if self.queued_set.contains(&key) {
            if let Some(pos) = self.queued.iter().position(|k| *k == key) {
                self.queued.remove(pos);
                self.queued.push_back(key);
            }
            return false;
        }
        if self.queued.len() >= self.max_queue {
            if let Some(off_idx) = self.queued.iter().position(|k| !self.visible.contains(k)) {
                if let Some(evicted) = self.queued.remove(off_idx) {
                    self.queued_set.remove(&evicted);
                }
            } else if self.visible.contains(&key) {
                if let Some(evicted) = self.queued.pop_front() {
                    self.queued_set.remove(&evicted);
                }
            } else {
                return false;
            }
        }
        self.queued.push_back(key.clone());
        self.queued_set.insert(key);
        true
    }

    /// Pop the next page job into the active set when a worker slot is available, always
    /// selecting visible keys before off-screen keys in LIFO order.
    fn pop_next_to_in_flight(&mut self) -> Option<(u64, K)> {
        if self.in_flight >= self.max_in_flight || self.queued.is_empty() {
            return None;
        }
        let next = if let Some(vis_idx) = self
            .queued
            .iter()
            .rposition(|k| self.visible.contains(k))
        {
            self.queued.remove(vis_idx)
        } else {
            self.queued.pop_back()
        }?;
        self.queued_set.remove(&next);
        self.active.insert(next.clone());
        self.in_flight += 1;
        Some((self.generation, next))
    }

    /// Record successful completion of a background job. Always releases the concurrency slot;
    /// returns `true` only when `job_epoch` still matches the current generation.
    fn complete_ok(&mut self, job_epoch: u64, key: &K) -> bool {
        self.in_flight = self.in_flight.saturating_sub(1);
        if job_epoch == self.generation {
            self.active.remove(key);
            true
        } else {
            false
        }
    }

    /// Record failed completion of a background job. Always releases the concurrency slot; marks
    /// `key` failed only when `job_epoch` still matches the current generation.
    fn complete_err(&mut self, job_epoch: u64, key: K) -> bool {
        self.in_flight = self.in_flight.saturating_sub(1);
        if job_epoch == self.generation {
            self.active.remove(&key);
            self.failed.insert(key);
            true
        } else {
            false
        }
    }

    /// Invalidate queued/active/failed tracking on item switch while preserving `in_flight` so
    /// stale background workers still count against `max_in_flight` until they return.
    fn reset_item(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.queued.clear();
        self.queued_set.clear();
        self.active.clear();
        self.failed.clear();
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

    /// Consume the scheduled coalesced notification when the timer fires.
    fn fire_coalesced_notify(&mut self) -> bool {
        std::mem::replace(&mut self.notify_scheduled, false)
    }
}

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
pub(crate) struct AttachmentPreviews {
    entries: HashMap<String, PreviewState>,
    /// `AppState::attachment_files_revision` that the paths in `entries` belong to.
    files_revision: u64,
    pending: HashSet<String>,
    /// Previews kept from before another item was selected. Their files are looked at again when they are shown.
    recheck: HashSet<String>,
    /// The files without a preview that were looked for since the item was selected, and those that are not there.
    later_files: HashSet<String>,
    later_missing: HashSet<String>,
    /// Counts the selected items, so that an answer for an earlier one is ignored.
    later_epoch: u64,
    /// Drawn PDF pages.
    pages: HashMap<PageKey, Arc<RenderImage>>,
    /// Evicted, replaced, or cleared page textures waiting to be dropped from the GPU atlas.
    pending_gpu_drops: Vec<Arc<RenderImage>>,
    /// Bounded visible-first LIFO queue for background PDF page rasterization.
    #[cfg(not(target_arch = "wasm32"))]
    page_queue: PreviewPageQueue,
    /// Scroll position of each PDF's strip.
    scrolls: HashMap<String, ScrollHandle>,
    /// Width of the preview area, as measured when the last draw painted it (f32 bits).
    avail_bits: Arc<AtomicU32>,
    layouts: RefCell<HashMap<String, LayoutNote>>,
    /// The strips that the last draw put in or near the visible part of the pane, by attachment
    /// key. Only their pages are made.
    strips_in_view: Rc<RefCell<HashSet<String>>>,
    /// The PDF whose strip the pointer is over: it shows its button.
    pub(crate) pointer_on_strip: Rc<RefCell<Option<String>>>,
    /// The scroll movement that is going on, for each PDF's strip.
    strip_scrolls: Rc<RefCell<HashMap<String, StripScroll>>>,
    /// Measured width of the top header preview stage (f32 bits).
    pub(crate) header_avail_bits: Arc<AtomicU32>,
    /// Measured height of the top header preview stage (f32 bits).
    pub(crate) header_avail_h_bits: Arc<AtomicU32>,
    /// Last drawn header PDF preview layout window (used by cache trimming and headless tests).
    header_layout: RefCell<Option<(String, LayoutNote)>>,
    /// Previews of the papers around the selected one, made ahead.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) prepared: crate::prepared::PreparedPreviews,
    /// Whether the selected item was looked up in `prepared`.
    #[cfg(not(target_arch = "wasm32"))]
    looked_in_prepared: bool,
}

impl Default for AttachmentPreviews {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            files_revision: 0,
            pending: HashSet::new(),
            recheck: HashSet::new(),
            later_files: HashSet::new(),
            later_missing: HashSet::new(),
            later_epoch: 0,
            pages: HashMap::new(),
            pending_gpu_drops: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            page_queue: PreviewPageQueue::default(),
            scrolls: HashMap::new(),
            avail_bits: Arc::new(AtomicU32::new(0)),
            layouts: RefCell::new(HashMap::new()),
            strips_in_view: Rc::default(),
            pointer_on_strip: Rc::default(),
            strip_scrolls: Rc::default(),
            header_avail_bits: Arc::new(AtomicU32::new(0)),
            header_avail_h_bits: Arc::new(AtomicU32::new(HEADER_PREVIEW_COLLAPSED_H.to_bits())),
            header_layout: RefCell::new(None),
            #[cfg(not(target_arch = "wasm32"))]
            prepared: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            looked_in_prepared: false,
        }
    }
}

/// Geometry of a PDF's strip: rows of one or two pages, each as wide as `page_w`.
pub(crate) struct PdfLayout {
    pub(crate) page_w: f32,
    columns: usize,
    page_heights: Vec<f32>,
    /// The height of each row, which is that of its highest page.
    heights: Vec<f32>,
    offsets: Vec<f32>,
    pub(crate) strip_h: f32,
}

/// The strip of a PDF with pages of these sizes. It is as high as its first row.
pub(crate) fn pdf_layout(sizes: &[(f32, f32)], columns: usize, avail: f32) -> PdfLayout {
    // A PDF with one page has nothing to put beside it.
    let columns = columns.min(sizes.len()).max(1);
    let gaps = ROW_GAP * (columns - 1) as f32;
    // Steps of 8 pixels so resizing the pane redraws the pages only now and then.
    let stepped = ((avail - 2.0 * GUTTER - gaps) / columns as f32 / 8.0).floor() * 8.0;
    let mut page_w = stepped.clamp(MIN_PAGE_W, MAX_FIT_W);
    if let Some((w, h)) = sizes.first() {
        let room = MAX_STRIP_H - 2.0 * ROW_GAP;
        page_w = page_w.min((room * w / h.max(1.0)).floor()).max(1.0);
    }
    let page_heights: Vec<f32> = sizes
        .iter()
        .map(|(w, h)| (page_w * h / w.max(1.0)).round().max(1.0))
        .collect();
    let heights = row_heights(&page_heights, columns);
    let mut offsets = Vec::with_capacity(heights.len() + 1);
    offsets.push(0.0);
    for h in &heights {
        let last = *offsets.last().unwrap_or(&0.0);
        offsets.push(last + h + ROW_GAP);
    }
    let first_h = heights.first().copied().unwrap_or(page_w * 1.294);
    let strip_h = (first_h + 2.0 * ROW_GAP).clamp(MIN_STRIP_H, MAX_STRIP_H);
    PdfLayout { page_w, columns, page_heights, heights, offsets, strip_h: strip_h.round() }
}

/// The height of each row of `columns` pages, which is that of its highest page.
fn row_heights(page_heights: &[f32], columns: usize) -> Vec<f32> {
    page_heights.chunks(columns).map(|row| row.iter().copied().fold(1.0, f32::max)).collect()
}

/// The pages of the rows `first..last`, of `pages` in all.
fn row_pages((first, last): (usize, usize), columns: usize, pages: usize) -> std::ops::Range<usize> {
    (first * columns).min(pages)..(last * columns).min(pages)
}

impl PdfLayout {
    fn pages_of(&self, rows: (usize, usize)) -> std::ops::Range<usize> {
        row_pages(rows, self.columns, self.page_heights.len())
    }

    fn total(&self) -> f32 {
        *self.offsets.last().unwrap_or(&0.0)
    }

    /// The row at height `y` of the strip's content.
    fn row_at(&self, y: f32) -> usize {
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

    fn max_top(&self) -> f32 {
        (self.total() + ROW_GAP - self.strip_h).max(0.0)
    }

    /// The row at the top of the strip, or the next one once that row takes less than half of its height, or of the
    /// strip if the row is higher. At the end, the last one.
    fn current_row(&self, top: f32) -> usize {
        let last = self.heights.len().saturating_sub(1);
        if top > 0.5 && top >= self.max_top() - 0.5 {
            return last;
        }
        let row = self.row_at(top + 0.5);
        let left = self.offsets[row] + self.heights.get(row).copied().unwrap_or(0.0) - top;
        let height = self.heights.get(row).copied().unwrap_or(0.0);
        if left < height.min(self.strip_h) / 2.0 { (row + 1).min(last) } else { row }
    }

    /// Where the page arrows move the strip, and where it stays while scrolling is locked: the top of each row, and
    /// further down a row that is higher than the strip. Several short rows at the end can share one position.
    fn stops(&self) -> Vec<f32> {
        let mut stops = Vec::with_capacity(self.heights.len());
        for row in 0..self.heights.len() {
            let mut stop = self.row_top(row);
            stops.push(stop);
            // The gap below the row may stay out of view.
            let end = (self.offsets[row + 1] + ROW_GAP - self.strip_h).min(self.max_top());
            while end - stop > ROW_GAP {
                stop = (stop + self.strip_h - 2.0 * ROW_GAP).min(end);
                stops.push(stop);
            }
        }
        stops
    }

    /// The stops before and after `top`.
    fn arrow_tops(&self, top: f32) -> [f32; 2] {
        let stops = self.stops();
        [
            stops.iter().copied().filter(|t| *t < top - 0.5).next_back().unwrap_or(0.0),
            stops.iter().copied().find(|t| *t > top + 0.5).unwrap_or(self.max_top()),
        ]
    }

    /// The stop that is closest to `top`.
    fn nearest_stop(&self, top: f32) -> f32 {
        self.stops().into_iter().min_by(|a, b| (a - top).abs().total_cmp(&(b - top).abs())).unwrap_or(0.0)
    }

    /// Where the strip is when row `i` is in it.
    fn row_top(&self, i: usize) -> f32 {
        self.offsets.get(i).copied().unwrap_or(0.0).min(self.max_top())
    }

    /// Rows `first..last` are in or near the visible part of the strip.
    pub(crate) fn visible(&self, top: f32) -> (usize, usize) {
        let n = self.heights.len();
        if n == 0 {
            return (0, 0);
        }
        let first = self.row_at(top - OVERSCAN * self.strip_h);
        let last = (self.row_at(top + (1.0 + OVERSCAN) * self.strip_h) + 1).min(n);
        (first, last)
    }

    /// Rows strictly intersecting the visible strip viewport (without overscan).
    #[cfg(not(target_arch = "wasm32"))]
    fn strict_visible(&self, top: f32) -> (usize, usize) {
        let n = self.heights.len();
        if n == 0 {
            return (0, 0);
        }
        let first = self.row_at(top);
        let last = (self.row_at(top + self.strip_h) + 1).min(n);
        (first, last)
    }
}

/// Geometry of the continuously scrollable PDF preview in the Item Pane top header.
///
/// Each page fills `sheet_w` at its true aspect ratio (`heights[i]`), with `HEADER_PREVIEW_TOP_PAD`
/// above page 0 and `HEADER_PREVIEW_PAGE_GAP` between consecutive pages. Scrolling to `offsets[i]`
/// aligns the top of page `i` with the top inset (`HEADER_PREVIEW_TOP_PAD`) of the stage.
#[derive(Clone, Debug)]
pub(crate) struct HeaderPdfLayout {
    pub(crate) sheet_w: f32,
    pub(crate) pad_left: f32,
    pub(crate) pad_right: f32,
    pub(crate) viewport_h: f32,
    /// Pages in one row: 1, or 2 side by side.
    pub(crate) columns: usize,
    pub(crate) page_heights: Vec<f32>,
    /// The height of each row, which is that of its highest page.
    pub(crate) heights: Vec<f32>,
    pub(crate) offsets: Vec<f32>,
    pub(crate) bottom_pad: f32,
}

pub(crate) fn header_preview_horizontal_pads(stage_w: f32) -> (f32, f32) {
    if stage_w < HEADER_PREVIEW_COMPACT_STAGE_W_CUTOFF {
        (HEADER_PREVIEW_COMPACT_PAD_LEFT, HEADER_PREVIEW_COMPACT_PAD_RIGHT)
    } else {
        (HEADER_PREVIEW_PAD_LEFT, HEADER_PREVIEW_PAD_RIGHT)
    }
}

impl HeaderPdfLayout {
    pub(crate) fn new(sizes: &[(f32, f32)], columns: usize, stage_w: f32, viewport_h: f32) -> Self {
        let (pad_left, pad_right) = header_preview_horizontal_pads(stage_w);
        Self::new_with_pads(sizes, columns, stage_w, viewport_h, pad_left, pad_right)
    }

    pub(crate) fn new_with_pads(
        sizes: &[(f32, f32)],
        columns: usize,
        stage_w: f32,
        viewport_h: f32,
        pad_left: f32,
        pad_right: f32,
    ) -> Self {
        // A PDF with one page has nothing to put beside it.
        let columns = columns.min(sizes.len()).max(1);
        let gaps = HEADER_PREVIEW_PAGE_GAP * (columns - 1) as f32;
        let sheet_w = ((stage_w - pad_left - pad_right - gaps) / columns as f32).floor().max(80.0);
        let page_heights: Vec<f32> = sizes
            .iter()
            .map(|(w, h)| (sheet_w * h / w.max(1.0)).round().max(1.0))
            .collect();
        let heights = row_heights(&page_heights, columns);
        let mut offsets = Vec::with_capacity(heights.len() + 1);
        offsets.push(0.0);
        for &h in &heights {
            let last = *offsets.last().unwrap_or(&0.0);
            offsets.push(last + h + HEADER_PREVIEW_PAGE_GAP);
        }
        let bottom_pad = if heights.len() > 1 {
            HEADER_PREVIEW_BOTTOM_PAD_MULTI
        } else {
            HEADER_PREVIEW_BOTTOM_PAD_SINGLE
        };
        Self {
            sheet_w,
            pad_left,
            pad_right,
            viewport_h: viewport_h.max(1.0),
            columns,
            page_heights,
            heights,
            offsets,
            bottom_pad,
        }
    }

    pub(crate) fn row_count(&self) -> usize {
        self.heights.len()
    }

    /// The pages of the rows `first..last`.
    pub(crate) fn pages_of(&self, rows: (usize, usize)) -> std::ops::Range<usize> {
        row_pages(rows, self.columns, self.page_heights.len())
    }

    /// Total height of all pages and inter-page gaps (excluding top/bottom stage padding).
    pub(crate) fn pages_span(&self) -> f32 {
        if self.heights.is_empty() {
            0.0
        } else {
            (*self.offsets.last().unwrap_or(&0.0) - HEADER_PREVIEW_PAGE_GAP).max(0.0)
        }
    }

    /// Total scrollable content height including top and bottom padding.
    #[allow(dead_code)]
    pub(crate) fn content_height(&self) -> f32 {
        HEADER_PREVIEW_TOP_PAD + self.pages_span() + self.bottom_pad
    }

    /// Scroll offset `y >= 0` that aligns the top of `row` with the top of the preview stage.
    pub(crate) fn row_top(&self, row: usize) -> f32 {
        if self.heights.is_empty() {
            return 0.0;
        }
        let idx = row.min(self.heights.len() - 1);
        self.offsets[idx]
    }

    /// Index of the row whose vertical band `[offsets[i], offsets[i+1])` contains `y`.
    pub(crate) fn row_at(&self, y: f32) -> usize {
        let n = self.heights.len();
        if n == 0 {
            return 0;
        }
        let y = y.max(0.0);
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

    /// 0-based index of the row in view for scroll position `scroll_y`.
    ///
    /// Guarantees `current_row(0.0, _) == 0` and `current_row(row_top(p), max) == p` whenever
    /// `row_top(p)` is reachable, while transitioning cleanly to `p + 1` once less than a third
    /// of the viewport (and less than half of row `p`) remains visible.
    pub(crate) fn current_row(&self, scroll_y: f32) -> usize {
        let n = self.heights.len();
        if n <= 1 || scroll_y <= 0.5 {
            return 0;
        }
        let p = self.row_at(scroll_y + 0.5);
        if p + 1 < n {
            let remaining = (self.offsets[p] + self.heights[p]) - scroll_y;
            let threshold = (self.viewport_h * 0.35).min(self.heights[p] * 0.5);
            if remaining < threshold {
                return p + 1;
            }
        }
        p
    }

    /// Rows `first..last` in or near the visible header preview viewport (with overscan).
    #[allow(dead_code)]
    pub(crate) fn visible(&self, top: f32) -> (usize, usize) {
        self.visible_for_mode(top, true)
    }

    /// Rows `first..last` in or near the visible header preview viewport.
    /// In compact thumbnail mode (`expanded == false`), overscan is disabled so offscreen pages
    /// are not eagerly mounted or rasterized.
    pub(crate) fn visible_for_mode(&self, top: f32, expanded: bool) -> (usize, usize) {
        let n = self.heights.len();
        if n == 0 {
            return (0, 0);
        }
        let overscan = if expanded {
            self.viewport_h.max(160.0)
        } else {
            0.0
        };
        let first = self.row_at(top - overscan);
        let last = (self.row_at(top + self.viewport_h + overscan) + 1).min(n);
        (first, last)
    }

    /// Rows strictly intersecting the visible header preview viewport (without overscan).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn strict_visible(&self, top: f32) -> (usize, usize) {
        let n = self.heights.len();
        if n == 0 {
            return (0, 0);
        }
        let first = self.row_at(top);
        let last = (self.row_at(top + self.viewport_h) + 1).min(n);
        (first, last)
    }

    /// Height of the virtualized bottom spacer after `first..last` (excluding the final row's
    /// inter-page gap, since `pb(bottom_pad)` sits below the column).
    pub(crate) fn trailing_spacer(&self, last: usize) -> f32 {
        let n = self.heights.len();
        if n == 0 || last >= n {
            return 0.0;
        }
        (self.pages_span() - self.offsets[last]).max(0.0)
    }
}

pub(crate) fn scroll_top(handle: &ScrollHandle) -> f32 {
    f32::from(-handle.offset().y).max(0.0)
}

// Several of these are read only by the headless tests.
/// Attachment selected for the top Item Pane header preview (either a child attachment or the
/// selected standalone attachment itself).
#[derive(Clone)]
pub(crate) struct HeaderPreviewAttachment {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) content_type: String,
    pub(crate) kind: AttachmentKind,
}

/// Pick the best attachment to preview in the Item Pane header:
/// PDF > Image > Web Snapshot, and of two files of one type the one that is on this computer.
/// Returns `None` if the item has no previewable attachment.
pub(crate) fn header_preview_attachment(detail: &ItemDetail) -> Option<HeaderPreviewAttachment> {
    let item_type = crate::util::data_str(detail, "itemType");
    if item_type == "attachment" {
        let link_mode = crate::util::data_str(detail, "linkMode");
        if link_mode == "linked_url" {
            return None;
        }
        let key = crate::util::data_str(detail, "key");
        if key.is_empty() {
            return None;
        }
        let ct = crate::util::data_str(detail, "contentType");
        let title = crate::util::data_str(detail, "title");
        let path = crate::util::data_str(detail, "path");
        let hint = if !path.is_empty() { path } else { title };
        let kind = classify_attachment(ct, Some(hint));
        if matches!(
            kind,
            AttachmentKind::Pdf | AttachmentKind::Image | AttachmentKind::Web
        ) {
            return Some(HeaderPreviewAttachment {
                key: key.to_owned(),
                title: title.to_owned(),
                content_type: ct.to_owned(),
                kind,
            });
        }
        return None;
    }

    let mut best: Option<((u8, bool), HeaderPreviewAttachment)> = None;
    for c in &detail.children {
        if c.item_type != "attachment" || c.link_mode.as_deref() == Some("linked_url") {
            continue;
        }
        let ct = c.content_type.as_deref().unwrap_or("");
        let kind = classify_attachment(ct, Some(&c.title));
        let rank = match kind {
            AttachmentKind::Pdf => 0,
            AttachmentKind::Image => 1,
            AttachmentKind::Web => 2,
            AttachmentKind::External => continue,
        };
        let rank = (rank, !c.has_file);
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((
                rank,
                HeaderPreviewAttachment {
                    key: c.key.clone(),
                    title: c.title.clone(),
                    content_type: ct.to_owned(),
                    kind,
                },
            ));
            if rank == (0, false) {
                break;
            }
        }
    }
    best.map(|(_, att)| att)
}

#[allow(dead_code)]
impl AttachmentPreviews {
    /// Cached bitmap for the header preview stage at `(att_key, page)`: prefers `HEADER_PREVIEW_W_PX`
    /// and falls back to any already-cached width for the same page so there is no blank flash.
    pub(crate) fn header_page_image(&self, att_key: &str, page: usize) -> Option<Arc<RenderImage>> {
        if let Some(img) = self
            .pages
            .get(&(att_key.to_owned(), page, HEADER_PREVIEW_W_PX))
        {
            return Some(Arc::clone(img));
        }
        self.pages
            .iter()
            .find(|((k, p, _), _)| k == att_key && *p == page)
            .map(|(_, img)| Arc::clone(img))
    }
    /// Measured width of the top header preview stage (falls back to default before first draw).
    pub(crate) fn header_stage_w(&self) -> f32 {
        let w = f32::from_bits(self.header_avail_bits.load(Ordering::Relaxed));
        if w >= 1.0 {
            w
        } else {
            HEADER_PREVIEW_DEFAULT_STAGE_W
        }
    }

    /// Measured height of the top header preview stage (falls back to default compact thumbnail height).
    pub(crate) fn header_stage_h(&self) -> f32 {
        let h = f32::from_bits(self.header_avail_h_bits.load(Ordering::Relaxed));
        if h >= 1.0 {
            h
        } else {
            HEADER_PREVIEW_COLLAPSED_H
        }
    }

    pub(crate) fn set_header_layout(&self, att_key: &str, note: LayoutNote) {
        *self.header_layout.borrow_mut() = Some((att_key.to_owned(), note));
    }

    pub(crate) fn header_layout_note(&self, att_key: &str) -> Option<LayoutNote> {
        let guard = self.header_layout.borrow();
        guard
            .as_ref()
            .and_then(|(k, n)| (k == att_key).then_some(*n))
    }

    /// Clear the visible-page priority set at the start of a frame before sections and the header
    /// register their visible pages.
    pub(crate) fn clear_visible_pages(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.page_queue.clear_visible();
    }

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

    #[cfg(all(feature = "test-support", not(target_arch = "wasm32")))]
    pub(crate) fn header_pages(&self, att_key: &str) -> Vec<usize> {
        let mut pages: Vec<usize> =
            self.pages.keys().filter(|(k, _, w)| k == att_key && *w == HEADER_PREVIEW_W_PX).map(|(_, i, _)| *i).collect();
        pages.sort_unstable();
        pages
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

    /// Insert a newly rasterized page bitmap, routing any replaced image to `pending_gpu_drops`.
    #[cfg(not(target_arch = "wasm32"))]
    fn insert_rendered_page(&mut self, key: PageKey, img: Arc<RenderImage>) {
        insert_cached_page(&mut self.pages, &mut self.pending_gpu_drops, key, img);
    }

    /// Drop drawn pages the strip has scrolled well away from (or that are at an old width),
    /// routing every evicted `Arc<RenderImage>` into `pending_gpu_drops` for GPU atlas cleanup.
    #[cfg(not(target_arch = "wasm32"))]
    fn trim_pages(&mut self) {
        let layouts = self.layouts.borrow();
        let header_layout = self.header_layout.borrow();
        trim_cached_pages(
            &mut self.pages,
            &mut self.pending_gpu_drops,
            MAX_CACHED_PAGES,
            |(k, i, w)| {
                if *w == HEADER_PREVIEW_W_PX {
                    header_layout.as_ref().is_some_and(|(hk, n)| {
                        hk == k
                            && i.saturating_add(6) >= n.first
                            && *i <= n.last.saturating_add(6)
                    })
                } else {
                    layouts.get(k).is_some_and(|n| {
                        n.page_w as u32 == *w
                            && i.saturating_add(8) >= n.first
                            && *i <= n.last.saturating_add(8)
                    })
                }
            },
            |(k, i, w)| {
                let note = if *w == HEADER_PREVIEW_W_PX {
                    header_layout
                        .as_ref()
                        .and_then(|(hk, n)| (hk == k).then_some(n))
                } else {
                    layouts.get(k).filter(|n| n.page_w as u32 == *w)
                };
                match note {
                    Some(n) => {
                        let last_incl = n.last.saturating_sub(1).max(n.first);
                        if *i < n.first {
                            n.first - *i
                        } else if *i > last_incl {
                            *i - last_incl
                        } else {
                            0
                        }
                    }
                    None => usize::MAX,
                }
            },
        );
    }

    /// Clear all cached preview page bitmaps, queueing every texture for GPU atlas reclamation.
    fn clear_pages(&mut self) {
        clear_cached_pages(&mut self.pages, &mut self.pending_gpu_drops);
    }

    /// Evict cached pages belonging to attachment entries that are no longer retained, queueing
    /// every removed texture for GPU atlas reclamation.
    fn evict_pages_not_in_entries(&mut self) {
        let stale_keys: Vec<PageKey> = self
            .pages
            .keys()
            .filter(|(att_key, _, _)| !self.entries.contains_key(att_key))
            .cloned()
            .collect();
        for key in stale_keys {
            if let Some(img) = self.pages.remove(&key) {
                self.pending_gpu_drops.push(img);
            }
        }
    }

    /// Drain up to `MAX_PREVIEW_GPU_DROPS_PER_FRAME` evicted preview textures from the window's
    /// GPU sprite atlas, requesting another animation frame if more drops remain.
    pub(crate) fn drain_pending_gpu_drops(&mut self, window: &mut gpui::Window) {
        if self.pending_gpu_drops.is_empty() {
            return;
        }
        drain_pending_drops_batch(
            &mut self.pending_gpu_drops,
            MAX_PREVIEW_GPU_DROPS_PER_FRAME,
            |img| {
                let _ = window.drop_image(img);
            },
        );
        if !self.pending_gpu_drops.is_empty() {
            window.request_animation_frame();
        }
    }

    pub(crate) fn state(&self, att_key: &str) -> Option<&PreviewState> {
        self.entries.get(att_key)
    }

    /// Forget every preview when Zinc renamed or moved files: each one reads its file by the old path. Returns
    /// whether there is something to draw again.
    pub(crate) fn follow_files(&mut self, revision: u64) -> bool {
        if self.files_revision == revision {
            return false;
        }
        self.files_revision = revision;
        self.entries.clear();
        self.pending.clear();
        self.recheck.clear();
        self.later_files.clear();
        self.later_missing.clear();
        self.later_epoch += 1;
        *self.header_layout.borrow_mut() = None;
        self.evict_pages_not_in_entries();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.page_queue.reset_item();
            self.prepared = Default::default();
        }
        true
    }

    /// Whether Zinc looked for the file of an attachment and did not find it.
    fn is_gone(&self, att_key: &str) -> bool {
        match self.entries.get(att_key) {
            Some(state) => matches!(state, PreviewState::Missing),
            None => self.later_missing.contains(att_key),
        }
    }

    /// Whether the file of an attachment has to be read, or looked at again.
    fn needs_load(&self, att_key: &str) -> bool {
        !self.pending.contains(att_key) && (!self.entries.contains_key(att_key) || self.recheck.contains(att_key))
    }

    /// Called when another item is selected: forget "not found" answers (the file may be back
    /// by the time the item is shown again), look at the other files again when they are shown (they
    /// may be gone or replaced by then), keep the cache small, route any evicted page bitmaps
    /// to `pending_gpu_drops`, and reset queued preview page work for the previous item.
    pub(crate) fn on_item_switch(&mut self) {
        self.entries
            .retain(|_, s| matches!(s, PreviewState::Pdf { .. } | PreviewState::Image { .. }));
        if self.entries.len() > MAX_CACHED {
            self.entries.clear();
        }
        self.recheck = self.entries.keys().cloned().collect();
        self.later_files.clear();
        self.later_missing.clear();
        self.later_epoch += 1;
        *self.header_layout.borrow_mut() = None;
        // Otherwise the pages of earlier items count as in view, and can push out those of this item.
        self.layouts.borrow_mut().clear();
        self.strips_in_view.borrow_mut().clear();
        self.pointer_on_strip.borrow_mut().take();
        self.strip_scrolls.borrow_mut().clear();
        self.evict_pages_not_in_entries();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.page_queue.reset_item();
            self.looked_in_prepared = false;
            // The prepared pages are much smaller and there at once, so do not keep the drawn ones as well.
            let prepared = &self.prepared;
            self.pending_gpu_drops.extend(
                self.pages
                    .extract_if(|(key, _, w), _| *w == HEADER_PREVIEW_W_PX && prepared.get(key).is_some())
                    .map(|(_, image)| image),
            );
            // Prepared pages come without the drawing that otherwise trims the cache.
            self.trim_pages();
        }
    }

    /// Shows the pages that were made ahead for the attachment, if there are any. Its file is still looked at again,
    /// as for an item seen earlier.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn show_prepared(&mut self, detail: &ItemDetail) {
        let Some(HeaderPreviewAttachment { key, .. }) = header_preview_attachment(detail) else {
            return;
        };
        let att_key = key.as_str();
        if std::mem::replace(&mut self.looked_in_prepared, true) {
            return;
        }
        let Some(pdf) = self.prepared.get(att_key) else {
            return;
        };
        match self.entries.get(att_key) {
            Some(PreviewState::Pdf { doc, size, modified })
                if doc.path == pdf.doc.path && *size == pdf.size && *modified == pdf.modified => {}
            Some(_) => return,
            None => {
                let (doc, size, modified) = (Arc::clone(&pdf.doc), pdf.size, pdf.modified);
                self.entries.insert(att_key.to_owned(), PreviewState::Pdf { doc, size, modified });
                self.recheck.insert(att_key.to_owned());
            }
        }
        for (page, image) in pdf.drawn_pages() {
            let key = (att_key.to_owned(), page, HEADER_PREVIEW_W_PX);
            if !self.pages.contains_key(&key) {
                insert_cached_page(&mut self.pages, &mut self.pending_gpu_drops, key, image);
            }
        }
    }
}

/// Make the preview for one file: look at the file and, for a PDF, read its page sizes via an
/// ephemeral call-scoped mmap without retaining the file bytes in heap memory.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_preview(path: Option<String>, kind: AttachmentKind) -> PreviewState {
    let Some(path) = path else {
        return PreviewState::Missing;
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return PreviewState::Missing;
    };
    if !meta.is_file() {
        return PreviewState::Missing;
    }
    let (size, modified) = (meta.len(), meta.modified().ok());
    let path_buf = PathBuf::from(&path);
    match kind {
        AttachmentKind::Pdf if size <= MAX_PDF_BYTES => {
            // Only the page sizes are read here; individual pages are rasterized on demand from
            // `path` as they are scrolled to.
            match zn_ui_reader::pdf_engine::pdf_page_sizes_from_path(std::path::Path::new(&path)) {
                Some(sizes) => PreviewState::Pdf {
                    doc: Arc::new(PdfDoc { path: path_buf, sizes }),
                    size,
                    modified,
                },
                None => PreviewState::Card { kind, size: Some(size) },
            }
        }
        AttachmentKind::Image => PreviewState::Image { path: path_buf, size, modified },
        _ => PreviewState::Card { kind, size: Some(size) },
    }
}

impl ItemPaneView {
    /// Read the file of an attachment in the background and show its preview. A preview from an earlier visit stays
    /// if the file still has the same path, size and modification time.
    #[cfg(not(target_arch = "wasm32"))]
    fn load_attachment_preview(&mut self, key: String, path: Option<String>, kind: AttachmentKind, cx: &mut Context<Self>) {
        let previews = &mut self.attachment_previews;
        previews.pending.insert(key.clone());
        previews.recheck.remove(&key);
        let revision = previews.files_revision;
        let known = match previews.entries.get(&key) {
            Some(PreviewState::Pdf { doc, size, modified }) => Some((doc.path.clone(), *size, *modified)),
            Some(PreviewState::Image { path, size, modified }) => Some((path.clone(), *size, *modified)),
            _ => None,
        };
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let state = cx
                .background_executor()
                .spawn(async move {
                    let found = path.as_ref().and_then(|p| {
                        let meta = std::fs::metadata(p).ok().filter(std::fs::Metadata::is_file)?;
                        Some((PathBuf::from(p), meta.len(), meta.modified().ok()))
                    });
                    let same = known.is_some() && found == known;
                    (!same).then(|| load_preview(path, kind))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let previews = &mut view.attachment_previews;
                if previews.files_revision != revision {
                    // Files were renamed or moved meanwhile, so this read the old path.
                    return;
                }
                previews.pending.remove(&key);
                let Some(state) = state else {
                    // The preview was dropped in the meantime: the next draw reads the file.
                    if !previews.entries.contains_key(&key) {
                        view.preview_arrived(cx);
                    }
                    return;
                };
                if let Some(old) = previews.entries.remove(&key) {
                    previews.evict_pages_not_in_entries();
                    // GPUI keeps the picture of a path.
                    if let PreviewState::Image { path, .. } = old {
                        gpui::ImageSource::from(path).remove_asset(cx);
                    }
                }
                previews.prepared.forget(&key);
                previews.entries.insert(key, state);
                view.preview_arrived(cx);
            });
        })
        .detach();
    }

    /// Ensure the top header preview's primary PDF/Image attachment is loaded and its currently
    /// displayed PDF page is rasterized on the background thread (even when the Files section is
    /// not open).
    pub(crate) fn ensure_header_preview(
        &mut self,
        detail: &ItemDetail,
        cx: &mut Context<Self>,
    ) {
        let Some(att) = header_preview_attachment(detail) else {
            return;
        };
        if !matches!(att.kind, AttachmentKind::Pdf | AttachmentKind::Image) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let wait = !self.selection_settled && self.attachment_previews.needs_load(&att.key);
        #[cfg(target_arch = "wasm32")]
        let wait = false;
        if wait {
            self.header_preview_deferred = true;
            // The pages of an earlier visit are shown until the file has been looked at again.
            if !self.attachment_previews.entries.contains_key(&att.key) {
                return;
            }
        }
        if !wait && self.attachment_previews.needs_load(&att.key) {
            let (path, _url) = resolve_attachment_path_and_url(self, &att.key, cx);
            let hint = path.clone().unwrap_or_else(|| att.title.clone());
            let kind = classify_attachment(&att.content_type, Some(&hint));
            #[cfg(target_arch = "wasm32")]
            {
                self.attachment_previews
                    .entries
                    .insert(att.key.clone(), PreviewState::Card { kind, size: None });
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                if self.state.read(cx).is_demo && path.is_none() {
                    self.attachment_previews
                        .entries
                        .insert(att.key.clone(), PreviewState::Card { kind, size: None });
                } else {
                    self.load_attachment_preview(att.key.clone(), path, kind, cx);
                }
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(PreviewState::Pdf { doc, .. }) = self.attachment_previews.entries.get(&att.key)
            && !doc.sizes.is_empty()
        {
            let doc = Arc::clone(doc);
            let lay = HeaderPdfLayout::new(
                &doc.sizes,
                self.header_preview_columns(cx),
                self.attachment_previews.header_stage_w(),
                self.header_preview_viewport_h(),
            );
            let top = scroll_top(&self.header_preview_scroll);
            let pages = lay.pages_of(lay.visible_for_mode(top, self.header_preview_expanded));
            let visible = lay.pages_of(lay.strict_visible(top));
            self.attachment_previews.set_header_layout(
                &att.key,
                LayoutNote {
                    page_w: lay.sheet_w,
                    first: pages.start,
                    last: pages.end,
                    pages: doc.sizes.len(),
                },
            );

            let mut visible_keys: HashSet<PageKey> = HashSet::new();
            let mut overscan_to_enqueue: Vec<PageKey> = Vec::new();
            let mut visible_to_enqueue: Vec<PageKey> = Vec::new();
            for i in pages {
                let pk: PageKey = (att.key.clone(), i, HEADER_PREVIEW_W_PX);
                if visible.contains(&i) {
                    visible_keys.insert(pk.clone());
                    if !self.attachment_previews.pages.contains_key(&pk) {
                        visible_to_enqueue.push(pk);
                    }
                } else if !self.attachment_previews.pages.contains_key(&pk) {
                    overscan_to_enqueue.push(pk);
                }
            }

            if !self.selection_settled {
                if !visible_to_enqueue.is_empty() || !overscan_to_enqueue.is_empty() {
                    self.header_preview_deferred = true;
                }
                return;
            }

            let queue = &mut self.attachment_previews.page_queue;
            queue.extend_visible(visible_keys);
            for pk in overscan_to_enqueue.into_iter().rev() {
                queue.enqueue(pk);
            }
            for pk in visible_to_enqueue.into_iter().rev() {
                queue.enqueue(pk);
            }
            self.pump_preview_page_queue(cx);
        }
    }

    /// Whether the pane can show the preview at the top without a placeholder.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn header_preview_is_there(&self, detail: &ItemDetail, cx: &gpui::App) -> bool {
        let previews = &self.attachment_previews;
        let Some(att) = header_preview_attachment(detail).filter(|att| att.kind == AttachmentKind::Pdf) else {
            return true;
        };
        match previews.entries.get(&att.key) {
            Some(PreviewState::Pdf { doc, .. }) if !doc.sizes.is_empty() => {
                let columns = self.header_preview_columns(cx);
                let (stage_w, viewport_h) = (previews.header_stage_w(), self.header_preview_viewport_h());
                let lay = HeaderPdfLayout::new(&doc.sizes, columns, stage_w, viewport_h);
                let top = scroll_top(&self.header_preview_scroll);
                lay.pages_of(lay.strict_visible(top)).all(|page| previews.header_page_image(&att.key, page).is_some())
            }
            Some(_) => true,
            None => false,
        }
    }

    /// The files after the first `MAX_PREVIEWS` have no preview. Only look whether they are there.
    #[cfg(not(target_arch = "wasm32"))]
    fn look_for_later_files(&mut self, mut keys: Vec<String>, cx: &mut Context<Self>) {
        keys.retain(|key| self.attachment_previews.later_files.insert(key.clone()));
        let files: Vec<_> = keys
            .into_iter()
            .filter_map(|key| resolve_attachment_path_and_url(self, &key, cx).0.map(|path| (key, path)))
            .collect();
        if files.is_empty() {
            return;
        }
        let epoch = self.attachment_previews.later_epoch;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let gone: Vec<String> = cx
                .background_executor()
                .spawn(async move {
                    files.into_iter().filter(|(_, path)| !std::path::Path::new(path).is_file()).map(|(key, _)| key).collect()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.attachment_previews.later_epoch == epoch && !gone.is_empty() {
                    view.attachment_previews.later_missing.extend(gone);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Start making the previews of the selected item's attachments that are not made yet.
    pub(crate) fn ensure_attachment_previews(
        &mut self,
        detail: &ItemDetail,
        cx: &mut Context<Self>,
    ) {
        let mut atts: Vec<ChildSummary> = detail
            .children
            .iter()
            .filter(|c| c.item_type == "attachment")
            .cloned()
            .collect();
        zn_ui_state::attachment_kind::put_main_file_first(&mut atts);
        // The same files as in `render_attachments_section`.
        atts.retain(|c| c.link_mode.as_deref() != Some("linked_url"));
        #[cfg(not(target_arch = "wasm32"))]
        self.look_for_later_files(atts.iter().skip(MAX_PREVIEWS).map(|a| a.key.clone()).collect(), cx);
        atts.truncate(MAX_PREVIEWS);
        let keys: Vec<String> = atts.iter().map(|a| a.key.clone()).collect();
        for att in atts {
            if !self.attachment_previews.needs_load(&att.key) {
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
                self.load_attachment_preview(att.key.clone(), path, kind, cx);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.ensure_pdf_pages(&keys, cx);
        #[cfg(target_arch = "wasm32")]
        let _ = keys;
    }

    /// Queue the PDF pages that are in or near the visible part of each preview's strip, unless the
    /// strip itself is out of view, and pump at most `MAX_PREVIEW_IN_FLIGHT` low-priority background
    /// workers. Called on every draw, so scrolling brings new pages in without spawning an unbounded
    /// background task storm.
    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_pdf_pages(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let avail = self.attachment_previews.avail();
        let columns = self.files_preview_columns(cx);
        let mut visible_keys: HashSet<PageKey> = HashSet::new();
        let mut overscan_to_enqueue: Vec<PageKey> = Vec::new();
        let mut visible_to_enqueue: Vec<PageKey> = Vec::new();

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
            if !self.attachment_previews.strips_in_view.borrow().contains(key) {
                continue;
            }
            let lay = pdf_layout(&doc.sizes, columns, avail);
            let top = scroll_top(&handle);
            let visible = lay.pages_of(lay.strict_visible(top));
            let w_px = lay.page_w as u32;

            for i in lay.pages_of(lay.visible(top)) {
                let pk: PageKey = (key.clone(), i, w_px);
                if visible.contains(&i) {
                    visible_keys.insert(pk.clone());
                    if !self.attachment_previews.pages.contains_key(&pk) {
                        visible_to_enqueue.push(pk);
                    }
                } else if !self.attachment_previews.pages.contains_key(&pk) {
                    overscan_to_enqueue.push(pk);
                }
            }
        }

        let queue = &mut self.attachment_previews.page_queue;
        queue.extend_visible(visible_keys);
        // Push overscan first, then strictly visible pages in reverse order so the first
        // attachment's top visible page sits at the back of the LIFO queue and pops first.
        for pk in overscan_to_enqueue.into_iter().rev() {
            queue.enqueue(pk);
        }
        for pk in visible_to_enqueue.into_iter().rev() {
            queue.enqueue(pk);
        }

        self.pump_preview_page_queue(cx);
    }

    /// Dispatch queued PDF preview page rasterizations up to `MAX_PREVIEW_IN_FLIGHT` at
    /// `Priority::Low`, pumping the next queued page whenever a worker finishes.
    #[cfg(not(target_arch = "wasm32"))]
    fn pump_preview_page_queue(&mut self, cx: &mut Context<Self>) {
        while let Some((job_epoch, pk)) =
            self.attachment_previews.page_queue.pop_next_to_in_flight()
        {
            if self.attachment_previews.pages.contains_key(&pk) {
                self.attachment_previews.page_queue.complete_ok(job_epoch, &pk);
                continue;
            }
            let Some(PreviewState::Pdf { doc, .. }) = self.attachment_previews.entries.get(&pk.0)
            else {
                self.attachment_previews.page_queue.complete_ok(job_epoch, &pk);
                continue;
            };
            let path = doc.path.clone();
            let page_idx = pk.1;
            let pt_w = doc.sizes.get(page_idx).map_or(612.0, |s| s.0).max(1.0);
            let scale = (pk.2 as f32) * RENDER_OVERSAMPLE / pt_w;

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let image = cx
                    .background_executor()
                    .spawn_with_priority(gpui::Priority::Low, async move {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            zn_ui_reader::pdf_engine::rasterize_page_from_path(
                                &path,
                                page_idx,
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
                    match image {
                        Some(img) => {
                            let accepted = view
                                .attachment_previews
                                .page_queue
                                .complete_ok(job_epoch, &pk);
                            if accepted {
                                let in_view = view.attachment_previews.page_queue.visible.contains(&pk);
                                view.attachment_previews.insert_rendered_page(pk, img);
                                view.attachment_previews.trim_pages();
                                if in_view {
                                    view.preview_arrived(cx);
                                } else {
                                    view.schedule_preview_notify(cx);
                                }
                            }
                        }
                        None => {
                            let _ = view
                                .attachment_previews
                                .page_queue
                                .complete_err(job_epoch, pk);
                        }
                    }
                    view.pump_preview_page_queue(cx);
                });
            })
            .detach();
        }
    }

    /// Schedule at most one coalesced `cx.notify()` timer so finishing pages batch repaints.
    #[cfg(not(target_arch = "wasm32"))]
    fn schedule_preview_notify(&mut self, cx: &mut Context<Self>) {
        if !self.attachment_previews.page_queue.schedule_coalesced_notify() {
            return;
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(PREVIEW_NOTIFY_COALESCE_MS))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.attachment_previews.page_queue.fire_coalesced_notify() {
                    view.preview_arrived(cx);
                }
            });
        })
        .detach();
    }

    /// Shows the file of an attachment in the Finder, the Explorer or the file manager.
    pub(crate) fn reveal_file(&mut self, path: Option<&str>, cx: &mut Context<Self>) {
        let (title, detail, kind) = match path.map(reveal_in_file_manager) {
            Some(Ok(())) => return,
            Some(Err(e)) => (format!("Could not open {}", file_manager_name()), Some(e), ToastKind::Error),
            None => ("No local file path on disk".to_owned(), None, ToastKind::Info),
        };
        self.state.update(cx, |s, cx| s.toast(title, detail, kind, cx));
    }

    /// Pages side by side in the preview at the top. The small preview has room for one.
    pub(crate) fn header_preview_columns(&self, cx: &gpui::App) -> usize {
        let is_large = self.header_preview_expanded
            && self.header_height.min(self.max_header_height()) >= HEADER_STAGE_THRESHOLD_H;
        if is_large && self.state.read(cx).two_page_preview { 2 } else { 1 }
    }

    /// Shows one or two pages side by side at the top, and saves that. The pages in view stay, and the preview gets
    /// the height they need.
    pub(crate) fn toggle_two_page_preview(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, _| {
            s.two_page_preview = !s.two_page_preview;
            s.save_prefs_now();
        });
        if let Some(detail) = self.state.read(cx).selected_detail.clone() {
            self.sync_header_preview_row(&detail, cx);
        }
        self.fit_height_to_page(cx);
    }

    /// Pages side by side in the previews under Files.
    fn files_preview_columns(&self, cx: &gpui::App) -> usize {
        if self.state.read(cx).two_page_files_preview { 2 } else { 1 }
    }

    /// Shows one or two pages side by side in every preview under Files, and saves that. The pages in view stay, and
    /// so does the preview of `att_key`, whose button was pressed.
    fn toggle_two_page_files_preview(&mut self, att_key: &str, cx: &mut Context<Self>) {
        let before = self.files_preview_columns(cx);
        self.state.update(cx, |s, _| {
            s.two_page_files_preview = !s.two_page_files_preview;
            s.save_prefs_now();
        });
        let after = self.files_preview_columns(cx);
        let previews = &self.attachment_previews;
        let pressed = previews.scrolls.get(att_key).map(|handle| handle.bounds().top());
        let mut moved = 0.0;
        let state = self.state.read(cx);
        let in_pane = |key: &str| state.selected_detail.iter().flat_map(|d| &d.children).any(|c| c.key == key);
        // Also the strips of items seen earlier, which keep their place.
        for (key, handle) in &previews.scrolls {
            let Some(PreviewState::Pdf { doc, .. }) = previews.entries.get(key) else {
                continue;
            };
            let old = pdf_layout(&doc.sizes, before, previews.avail());
            let new = pdf_layout(&doc.sizes, after, previews.avail());
            let row = old.current_row(scroll_top(handle)) * old.columns / new.columns;
            handle.set_offset(gpui::point(px(0.), px(-new.row_top(row))));
            if in_pane(key) && pressed.is_some_and(|top| handle.bounds().top() < top) {
                moved += new.strip_h - old.strip_h;
            }
        }
        if moved != 0.0 {
            // As when the reader scrolls: the pane no longer holds a section or a card at its top.
            self.section_anchor.borrow_mut().take();
            self.held_attachment.borrow_mut().take();
            self.held_attachment_top.set(None);
            let body = if self.only_section.is_some() { &self.panel_scroll } else { &self.body_scroll };
            body.set_offset(body.offset() - gpui::point(px(0.), px(moved)));
        }
        cx.notify();
    }

    /// Locks or unlocks scrolling in every PDF preview, and saves that. The arrows turn the pages in both cases.
    pub(crate) fn set_lock_preview_scrolling(&mut self, on: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |s, _| {
            if s.lock_preview_scrolling != on {
                s.lock_preview_scrolling = on;
                s.save_prefs_now();
            }
        });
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
        // The icon shows that it is a web page or an e-book.
        AttachmentKind::Web => String::new(),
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
    let mut parts: Vec<String> =
        [kind, size].into_iter().filter(|part| !part.is_empty()).map(str::to_owned).collect();
    if annotations > 0 {
        parts.push(if annotations == 1 {
            "1 annotation".to_owned()
        } else {
            format!("{annotations} annotations")
        });
    }
    parts.join(" · ")
}

/// The first line of an attachment's card: its name, `meta` (such as the size), a button that shows the file in the
/// file manager, and a menu.
fn attachment_heading(
    view: &ItemPaneView,
    att: &ChildSummary,
    line_icon: bool,
    meta: String,
    (parent_key, parent_title): (&str, &str),
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let title = attachment_title(att);
    let is_url = att.link_mode.as_deref() == Some("linked_url");
    let is_linked = att.link_mode.as_deref() == Some("linked_file");
    let (path, _) = resolve_attachment_path_and_url(view, &att.key, cx);
    let missing = is_missing(view, att, &path);

    let badge = |text: &'static str, bg: gpui::Hsla, color: gpui::Hsla| {
        div()
            .flex_none()
            .rounded(px(theme.radius_sm))
            .bg(bg)
            .px(px(5.))
            .py(px(1.))
            .text_size(px(10. * theme.scale))
            .text_color(color)
            .whitespace_nowrap()
            .child(text)
    };
    let menu_att = att.clone();
    let tab_title = if parent_title.is_empty() { title.clone() } else { parent_title.to_owned() };
    let parent_key = parent_key.to_owned();
    let (icon_name, icon_color) = crate::util::attachment_icon_and_color(att, theme.muted_foreground);
    let button = |name: &str, icon_name: &'static str| {
        icon_button(SharedString::from(format!("ip-att-{name}-{}", att.key)), icon_name, 22., 13., false, false, theme)
    };
    div()
        .flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(6.))
        .when(line_icon, |d| {
            d.child(div().flex_none().when(missing, |d| d.opacity(0.4)).child(icon(icon_name, 15., icon_color)))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if missing { theme.muted_foreground } else { theme.foreground })
                .when(missing, |d| d.line_through())
                .child(title),
        )
        .when(is_linked, |d| d.child(badge("Linked File", theme.muted, theme.muted_foreground)))
        .when(missing, |d| d.child(badge("Missing", theme.warning, theme.warning_foreground)))
        .when(!meta.is_empty(), |d| {
            d.child(
                div()
                    .debug_selector(|| format!("ip-att-size-{}", att.key))
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(meta),
            )
        })
        .child(
            div()
                .flex()
                .flex_none()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(!cfg!(target_arch = "wasm32") && !is_url && !missing, |d| {
                    d.child(
                        button("reveal", "folder-open")
                            .debug_selector(|| format!("ip-att-reveal-{}", att.key))
                            .tooltip(text_tooltip(format!("Show in {}", file_manager_name())))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.reveal_file(path.as_deref(), cx);
                            })),
                    )
                })
                .child(
                    button("more", "ellipsis")
                        .debug_selector(|| format!("ip-att-more-{}", att.key))
                        .tooltip(text_tooltip("More actions"))
                        .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                            cx.stop_propagation();
                            let at = ev.position();
                            let at = gpui::point((at.x - px(CHILD_MENU_W - 24.)).max(px(8.)), at.y + px(12.));
                            let trash = MenuAction::MoveItemsToTrash(vec![menu_att.key.clone()]);
                            this.state.update(cx, |s, cx| {
                                let menu = s.child_menu(&parent_key, &tab_title, &menu_att, trash);
                                s.open_popup_menu(at, CHILD_MENU_W, menu, cx);
                            });
                        })),
                ),
        )
}

fn attachment_title(att: &ChildSummary) -> String {
    if att.title.trim().is_empty() { "Attachment".to_owned() } else { att.title.clone() }
}

/// The tooltip of the line with an attachment's name: the whole name, which can be cut off in the line.
fn name_tooltip(att: &ChildSummary) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    text_tooltip(attachment_title(att))
}

/// Whether the file of an attachment is not on this computer.
fn is_missing(view: &ItemPaneView, att: &ChildSummary, path: &Option<String>) -> bool {
    // The browser build keeps files out of the local filesystem, so path checks do not apply.
    if cfg!(target_arch = "wasm32") {
        return false;
    }
    att.link_mode.as_deref() != Some("linked_url")
        && (view.attachment_previews.is_gone(&att.key)
            || !(att.has_file || path.is_some()))
}

/// The card of one attachment: the pages of a PDF, a picture, or one line for anything else.
pub(crate) fn render_attachment_card(
    view: &ItemPaneView,
    att: &ChildSummary,
    with_preview: bool,
    parent: (&str, &str),
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let state = with_preview.then(|| view.attachment_previews.state(&att.key).cloned()).flatten();
    if let Some(PreviewState::Pdf { doc, size, .. }) = &state {
        return render_pdf_card(view, att, doc, *size, parent, theme, cx);
    }
    let (_, url) = resolve_attachment_path_and_url(view, &att.key, cx);
    let is_url = att.link_mode.as_deref() == Some("linked_url");
    let picture = match &state {
        Some(PreviewState::Image { path, .. }) => Some(path.clone()),
        _ => None,
    };
    let meta = match &state {
        Some(PreviewState::Image { size, .. }) => join_meta("", &size_text(*size), 0),
        Some(PreviewState::Card { kind, size }) => {
            join_meta(&type_label(*kind, att), &size.map(size_text).unwrap_or_default(), att.annotation_count)
        }
        _ if is_url => "Web Link".to_owned(),
        _ => join_meta("", "", att.annotation_count),
    };
    let heading = attachment_heading(view, att, true, meta, parent, theme, cx);

    let (key, parent_key) = (att.key.clone(), parent.0.to_owned());
    let tab_title = if parent.1.is_empty() { attachment_title(att) } else { parent.1.to_owned() };
    let hover_bg = theme.accent;
    let card = div()
        .id(SharedString::from(format!("ip-att-main-{}", att.key)))
        .debug_selector(|| format!("ip-att-main-{}", att.key))
        .flex()
        .flex_col()
        .w_full()
        .gap(px(8.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .px(px(10.))
        .py(px(if picture.is_some() { 10. } else { 5. }))
        .child(heading)
        .when_some(picture, |d, path| {
            let (muted, scale) = (theme.muted_foreground, theme.scale);
            d.child(
                div()
                    .flex()
                    .w_full()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .overflow_hidden()
                    .bg(theme.muted)
                    .child(
                        img(path).max_w_full().h(px(IMAGE_H)).object_fit(ObjectFit::Contain).with_fallback(move || {
                            div()
                                .p(px(6.))
                                .text_size(px(10.5 * scale))
                                .text_color(muted)
                                .child("Preview unavailable")
                                .into_any_element()
                        }),
                    ),
            )
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(name_tooltip(att))
        // Also for a missing file: a saved web page opens at its address, and for others Zinc says where the file
        // should be.
        .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
            // The top part keeps its size. Otherwise the card moves before the second click.
            cx.stop_propagation();
            if !is_double_click(ev) {
                return;
            }
            this.state.update(cx, |s, cx| {
                if !is_url {
                    s.open_attachment(&key, &tab_title, &parent_key, cx);
                } else if let Some(url) = &url {
                    s.open_link(url, cx);
                }
            });
        }));
    held_card_frame(view, &att.key).child(card)
}

/// The frame around the card of an attachment. If the pane holds this attachment at the top, it notes where the card is.
fn held_card_frame(view: &ItemPaneView, key: &str) -> Div {
    let held = view.held_attachment.borrow().as_deref() == Some(key);
    let scroll = if view.only_section.is_some() { &view.panel_scroll } else { &view.body_scroll };
    let (scroll, top) = (scroll.clone(), Rc::clone(&view.held_attachment_top));
    div().relative().w_full().when(held, |d| {
        d.child(
            canvas(move |bounds, _, _| top.set(Some(f32::from(bounds.top() - scroll.offset().y))), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
    })
}

/// One scroll movement: from the first turn of the wheel or touch until the fingers lift or it pauses.
#[derive(Default)]
struct StripScroll {
    last: Option<Instant>,
    /// Whether the movement scrolls the strip. Unknown until it has a direction.
    strip: Option<bool>,
    /// Where the strip was before the current event.
    from: gpui::Point<gpui::Pixels>,
}

/// A movement that pauses this long has ended.
const SCROLL_PAUSE: Duration = Duration::from_millis(250);

/// GPUI scrolls the strip and the pane around it with the same event. This lets each movement scroll only one of
/// them: the strip if it starts over the strip and the strip can move that way, otherwise the pane. With `locked`
/// it is always the pane.
///
/// Must come before the strip, so that it sees an event after the strip and before the pane.
fn strip_scroll_owner(
    key: String,
    handle: &ScrollHandle,
    locked: bool,
    scrolls: Rc<RefCell<HashMap<String, StripScroll>>>,
    pointer_on_strip: Rc<RefCell<Option<String>>>,
) -> impl IntoElement + use<> {
    let handle = handle.clone();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let view = window.current_view();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                let over = hitbox.should_handle_scroll(window);
                let mut scrolls = scrolls.borrow_mut();
                let scroll = scrolls.entry(key.clone()).or_default();
                if phase == DispatchPhase::Capture {
                    let now = cx.background_executor().now();
                    let paused = scroll.last.is_none_or(|last| now.saturating_duration_since(last) > SCROLL_PAUSE);
                    if paused || event.touch_phase == TouchPhase::Started {
                        scroll.strip = None;
                    }
                    scroll.last = Some(now);
                    scroll.from = handle.offset();
                    let delta = event.delta.pixel_delta(window.line_height());
                    // GPUI also scrolls a column by a sideways delta, such as that of Shift and the mouse wheel.
                    let dy = f32::from(if delta.y == px(0.) { delta.x } else { delta.y });
                    if scroll.strip.is_none() && dy != 0.0 {
                        let (top, max) = (scroll_top(&handle), f32::from(handle.max_offset().y));
                        let can_move = if dy < 0.0 { top < max - 0.5 } else { top > 0.5 };
                        scroll.strip = Some(over && can_move && !locked);
                    }
                    let mut on_strip = pointer_on_strip.borrow_mut();
                    if over != (on_strip.as_deref() == Some(key.as_str())) {
                        *on_strip = over.then(|| key.clone());
                        cx.notify(view);
                    }
                } else if over {
                    match scroll.strip {
                        Some(true) => cx.stop_propagation(),
                        Some(false) => handle.set_offset(scroll.from),
                        None => {}
                    }
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The card of a PDF: its title and size, and a strip that scrolls through all of its pages, with a
/// button to lock scrolling, and page arrows, while the pointer is over it. Only the pages in or near view
/// are put in the strip.
#[allow(clippy::too_many_arguments)]
fn render_pdf_card(
    view: &ItemPaneView,
    att: &ChildSummary,
    doc: &Arc<PdfDoc>,
    size: u64,
    parent: (&str, &str),
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let parent_key = parent.0.to_owned();
    let tab_title = if parent.1.is_empty() { attachment_title(att) } else { parent.1.to_owned() };
    let previews = &view.attachment_previews;
    let locked = view.state.read(cx).lock_preview_scrolling;
    let lay = pdf_layout(&doc.sizes, view.files_preview_columns(cx), previews.avail());
    let handle = previews.scroll_handle(&att.key).unwrap_or_else(ScrollHandle::new);
    let mut top = scroll_top(&handle);
    if locked {
        let stop = lay.nearest_stop(top);
        if (top - stop).abs() > 0.5 {
            top = stop;
            handle.set_offset(gpui::point(px(0.), px(-top)));
        }
    }
    let current_row = lay.current_row(top);
    let (first, last) = lay.visible(top);
    let shown = lay.pages_of((first, last));
    let pages = doc.sizes.len();
    previews.layouts.borrow_mut().insert(
        att.key.clone(),
        LayoutNote { page_w: lay.page_w, first: shown.start, last: shown.end, pages },
    );
    let w_px = lay.page_w as u32;

    let open = |att_key: String, tab_title: String, parent_key: String| {
        move |this: &mut ItemPaneView,
              ev: &ClickEvent,
              _w: &mut gpui::Window,
              cx: &mut Context<ItemPaneView>| {
            // As in `render_attachment_card`.
            cx.stop_propagation();
            if !is_double_click(ev) {
                return;
            }
            this.state.update(cx, |s, cx| {
                s.open_attachment(&att_key, &tab_title, &parent_key, cx);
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
    let new_row = || {
        // As wide as a full row, so that a last page alone is on the left.
        let w = lay.page_w * lay.columns as f32 + ROW_GAP * (lay.columns - 1) as f32;
        div().flex().flex_none().items_start().w(px(w)).gap(px(ROW_GAP))
    };
    let mut row = new_row();
    for i in shown {
        let page_h = lay.page_heights[i];
        let image = previews.pages.get(&(att.key.clone(), i, w_px)).cloned();
        let page = div()
            .id(SharedString::from(format!("ip-att-preview-page-{}-{i}", att.key)))
            .debug_selector(|| format!("ip-att-preview-page-{}-{i}", att.key))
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
        row = row.child(page);
        if (i + 1) % lay.columns == 0 || i + 1 == pages {
            let full = std::mem::replace(&mut row, new_row());
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .flex_none()
                    .w_full()
                    .pb(px(ROW_GAP))
                    .child(full),
            );
        }
    }
    column = column.child(
        div()
            .w_full()
            .flex_none()
            .h(px((lay.total() - lay.offsets[last]).max(0.))),
    );

    let strip = div()
        .id(SharedString::from(format!("ip-att-preview-strip-{}", att.key)))
        .debug_selector(|| format!("ip-att-preview-strip-{}", att.key))
        .w_full()
        .h(px(lay.strip_h))
        .rounded(px(theme.radius_md))
        .bg(theme.muted)
        .overflow_y_scroll()
        .track_scroll(&handle)
        .child(column);

    let scroll_owner = strip_scroll_owner(
        att.key.clone(),
        &handle,
        locked,
        Rc::clone(&previews.strip_scrolls),
        Rc::clone(&previews.pointer_on_strip),
    );

    // Measures the width the strip has; the pages are made as wide as that (when fitting).
    // Also notes whether the strip is in view: its pages are made only then.
    let bits = Arc::clone(&previews.avail_bits);
    let in_view = Rc::clone(&previews.strips_in_view);
    let att_key = att.key.clone();
    let body = if view.only_section.is_some() { &view.panel_scroll } else { &view.body_scroll }.clone();
    let weak = cx.entity().downgrade();
    let measure = canvas(
        move |bounds, _window, app| {
            let w = f32::from(bounds.size.width);
            let old = f32::from_bits(bits.load(Ordering::Relaxed));
            let mut changed = (w - old).abs() >= 1.0;
            if changed {
                bits.store(w.to_bits(), Ordering::Relaxed);
            }
            if body.bounds().dilate(px(STRIP_PRELOAD_DISTANCE)).intersects(&bounds) {
                changed |= in_view.borrow_mut().insert(att_key);
            } else {
                in_view.borrow_mut().remove(&att_key);
            }
            if changed {
                app.defer(move |app| {
                    let _ = weak.update(app, |_, cx| cx.notify());
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();

    let on_strip = Rc::clone(&previews.pointer_on_strip);
    let show_controls = on_strip.borrow().as_deref() == Some(att.key.as_str());
    let probe_key = att.key.clone();
    let probe = preview_pointer_probe(
        move |over| {
            let mut on_strip = on_strip.borrow_mut();
            let was = on_strip.as_deref() == Some(probe_key.as_str());
            if over {
                *on_strip = Some(probe_key.clone());
            } else if was {
                *on_strip = None;
            }
            over != was
        },
        cx,
    );
    let button_hover = theme.muted;
    let button = |id: String, glyph: &'static str, tip: &'static str| {
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id)
            .flex()
            .size(px(24.))
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(with_alpha(theme.card, 0.94))
            .shadow(theme.sm_shadow())
            .cursor_pointer()
            .hover(move |s| s.bg(button_hover))
            .tooltip(text_tooltip(tip))
            .child(icon(glyph, 12., theme.foreground))
    };
    let buttons = (show_controls && pages > 1).then(|| {
        let (columns_glyph, columns_tip) = two_pages_button(lay.columns);
        let (lock_glyph, lock_tip) =
            if locked { ("lock", "Unlock scrolling") } else { ("lock-open", "Lock scrolling") };
        let att_key = att.key.clone();
        div()
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .flex()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                button(format!("ip-att-preview-two-pages-{}", att.key), columns_glyph, columns_tip).on_click(
                    cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.toggle_two_page_files_preview(&att_key, cx);
                    }),
                ),
            )
            .child(button(format!("ip-att-preview-lock-{}", att.key), lock_glyph, lock_tip).on_click(cx.listener(
                move |this, _ev, _w, cx| {
                    cx.stop_propagation();
                    this.set_lock_preview_scrolling(!locked, cx);
                },
            )))
    });

    let arrows = (show_controls && pages > 1).then(|| {
        let page_tops = lay.arrow_tops(top);
        let handle = handle.clone();
        page_arrows(
            format!("ip-att-preview-{}", att.key),
            page_label(lay.pages_of((current_row, current_row + 1)), pages),
            [page_tops[0] < top - 0.5, page_tops[1] > top + 0.5],
            false,
            theme,
            cx.listener(move |_, delta: &isize, _, cx| {
                let top = page_tops[usize::from(*delta > 0)];
                handle.set_offset(gpui::point(px(0.), px(-top)));
                cx.notify();
            }),
        )
    });

    // While scrolling is locked, only the arrows move the pages.
    let scrollbar = (!locked).then(|| {
        div().id(SharedString::from(format!("ip-att-preview-scrollbar-{}", att.key))).absolute().inset_0().child(
            pane_vertical_scrollbar("grab", &handle, None, theme.muted_foreground, |_, _| {}, || {}),
        )
    });

    let meta = join_meta("", &size_text(size), att.annotation_count);
    let card = div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(8.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .p(px(10.))
        .child(
            div()
                .id(SharedString::from(format!("ip-att-main-{}", att.key)))
                .debug_selector(|| format!("ip-att-main-{}", att.key))
                .w_full()
                .cursor_pointer()
                .tooltip(name_tooltip(att))
                .on_click(cx.listener(open(att.key.clone(), tab_title, parent_key)))
                .child(attachment_heading(view, att, false, meta, parent, theme, cx)),
        )
        .child(div().relative().w_full().h(px(lay.strip_h)).child(measure).child(scroll_owner).child(strip).children(scrollbar).child(probe).children(buttons).children(arrows));
    held_card_frame(view, &att.key).child(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_arch = "wasm32")]
    use std::collections::VecDeque;

    #[test]
    fn proof_preview_gpu_atlas_reference_conservation_bfs() {
        const CAP: usize = 3;
        const DRAIN_BATCH: usize = 2;
        const MAX_MODEL_PENDING: usize = 4;
        let all_keys: [usize; 4] = [0, 1, 2, 3];
        // Visible windows tested on trim:
        // (0, 2) => {0, 1}, (2, 4) => {2, 3}, (0, 4) => all 4 visible (forces Step-2 overflow trim).
        let windows: [(usize, usize); 3] = [(0, 2), (2, 4), (0, 4)];

        #[derive(Clone, PartialEq, Eq, Hash)]
        struct CanonicalAtlasState {
            cached_keys: Vec<usize>,
            pending_drops_len: usize,
        }

        #[derive(Clone)]
        struct AtlasModel {
            pages: HashMap<usize, u64>,
            pending_gpu_drops: Vec<u64>,
            drained_ids: HashSet<u64>,
            total_created: u64,
        }

        let canonicalize = |m: &AtlasModel| -> CanonicalAtlasState {
            let mut cached_keys: Vec<usize> = m.pages.keys().copied().collect();
            cached_keys.sort_unstable();
            CanonicalAtlasState {
                cached_keys,
                pending_drops_len: m.pending_gpu_drops.len(),
            }
        };

        let check_conservation = |m: &AtlasModel| {
            let cached_count = m.pages.len() as u64;
            let pending_count = m.pending_gpu_drops.len() as u64;
            let drained_count = m.drained_ids.len() as u64;

            // Z3 TC1 conservation law: every created RenderImage is accounted for in exactly one
            // of {cached pages, pending GPU drops, drained to window}. Zero leaks, zero double-drops.
            assert_eq!(
                m.total_created,
                cached_count + pending_count + drained_count,
                "GPU atlas conservation violated: created={}, cached={}, pending={}, drained={}",
                m.total_created,
                cached_count,
                pending_count,
                drained_count,
            );

            let mut seen: HashSet<u64> = HashSet::with_capacity(m.total_created as usize);
            for &id in m.pages.values() {
                assert!(seen.insert(id), "duplicate image id {id} in pages");
            }
            for &id in &m.pending_gpu_drops {
                assert!(seen.insert(id), "image id {id} leaked across pages/pending");
            }
            for &id in &m.drained_ids {
                assert!(seen.insert(id), "image id {id} double-dropped or still live");
            }
            assert_eq!(seen.len() as u64, m.total_created);
        };

        let init = AtlasModel {
            pages: HashMap::new(),
            pending_gpu_drops: Vec::new(),
            drained_ids: HashSet::new(),
            total_created: 0,
        };

        let mut visited: HashSet<CanonicalAtlasState> = HashSet::new();
        let mut frontier: VecDeque<AtlasModel> = VecDeque::new();
        visited.insert(canonicalize(&init));
        frontier.push_back(init);

        let mut witnessed_replacement = false;
        let mut witnessed_window_trim = false;
        let mut witnessed_overflow_trim = false;
        let mut witnessed_clear_all = false;
        let mut witnessed_partial_drain = false;
        let mut witnessed_full_drain = false;

        while let Some(state) = frontier.pop_front() {
            check_conservation(&state);

            let mut push_next = |next: AtlasModel| {
                check_conservation(&next);
                let canon = canonicalize(&next);
                if visited.insert(canon) {
                    frontier.push_back(next);
                }
            };

            // Transition 1: insert_new_or_replace(k) for each key in {p0, p1, p2, p3}.
            if state.pending_gpu_drops.len() < MAX_MODEL_PENDING {
                for &k in &all_keys {
                    let mut next = state.clone();
                    let was_present = next.pages.contains_key(&k);
                    let id = next.total_created;
                    next.total_created += 1;
                    insert_cached_page(&mut next.pages, &mut next.pending_gpu_drops, k, id);
                    if was_present {
                        assert_eq!(next.pending_gpu_drops.len(), state.pending_gpu_drops.len() + 1);
                        witnessed_replacement = true;
                    }
                    push_next(next);
                }
            }

            // Transition 2: trim_with_visible_window(vis).
            for &(vis_first, vis_last) in &windows {
                let mut next = state.clone();
                let before_len = next.pages.len();
                let all_in_window = next
                    .pages
                    .keys()
                    .all(|&p| p >= vis_first && p < vis_last);
                trim_cached_pages(
                    &mut next.pages,
                    &mut next.pending_gpu_drops,
                    CAP,
                    |&p| p >= vis_first && p < vis_last,
                    |&p| {
                        let last_incl = vis_last.saturating_sub(1).max(vis_first);
                        if p < vis_first {
                            vis_first - p
                        } else if p > last_incl {
                            p - last_incl
                        } else {
                            0
                        }
                    },
                );
                assert!(next.pages.len() <= CAP);
                if before_len > CAP {
                    if all_in_window {
                        // Overflow trim evicts only down to CAP instead of wiping the whole cache.
                        assert_eq!(next.pages.len(), CAP);
                        witnessed_overflow_trim = true;
                    } else if next.pages.len() < before_len {
                        witnessed_window_trim = true;
                    }
                }
                push_next(next);
            }

            // Transition 3: clear_all.
            {
                let mut next = state.clone();
                let before_cached = next.pages.len();
                clear_cached_pages(&mut next.pages, &mut next.pending_gpu_drops);
                assert!(next.pages.is_empty());
                assert_eq!(
                    next.pending_gpu_drops.len(),
                    state.pending_gpu_drops.len() + before_cached
                );
                if before_cached > 0 {
                    witnessed_clear_all = true;
                }
                push_next(next);
            }

            // Transition 4: drain_frame(batch = 2).
            {
                let mut next = state.clone();
                let before_pending = next.pending_gpu_drops.len();
                let drained_now = drain_pending_drops_batch(
                    &mut next.pending_gpu_drops,
                    DRAIN_BATCH,
                    |id| {
                        assert!(next.drained_ids.insert(id), "double-dropped id {id}");
                    },
                );
                assert_eq!(drained_now, before_pending.min(DRAIN_BATCH));
                if before_pending > DRAIN_BATCH {
                    assert!(!next.pending_gpu_drops.is_empty());
                    witnessed_partial_drain = true;
                }
                if before_pending > 0 && next.pending_gpu_drops.is_empty() && next.pages.is_empty() {
                    assert_eq!(next.drained_ids.len() as u64, next.total_created);
                    witnessed_full_drain = true;
                }
                push_next(next);
            }
        }

        assert!(
            visited.len() >= 40,
            "BFS should explore full reachable atlas state space (visited={})",
            visited.len()
        );
        assert!(witnessed_replacement);
        assert!(witnessed_window_trim);
        assert!(witnessed_overflow_trim);
        assert!(witnessed_clear_all);
        assert!(witnessed_partial_drain);
        assert!(witnessed_full_drain);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn proof_preview_page_queue_exhaustive_bfs_model_check() {
        const CAP: usize = 3;
        const MAX_FLY: usize = 2;
        let vis_0: u8 = 0;
        let vis_1: u8 = 1;
        let off_0: u8 = 2;
        let off_1: u8 = 3;
        let all_keys = [vis_0, vis_1, off_0, off_1];

        #[derive(Clone, PartialEq, Eq, Hash)]
        struct CanonicalQueueState {
            queued: Vec<u8>,
            active: Vec<u8>,
            failed: Vec<u8>,
            stale_in_flight: usize,
            vis_mode: u8,
            notify_scheduled: bool,
        }

        let canonicalize =
            |q: &PreviewPageQueue<u8>, live_jobs: &[(u64, u8)], vis_mode: u8| -> CanonicalQueueState {
                let queued: Vec<u8> = q.queued.iter().copied().collect();
                let mut active: Vec<u8> = q.active.iter().copied().collect();
                active.sort_unstable();
                let mut failed: Vec<u8> = q.failed.iter().copied().collect();
                failed.sort_unstable();
                let stale_in_flight = live_jobs
                    .iter()
                    .filter(|(epoch, _)| *epoch != q.generation)
                    .count();
                CanonicalQueueState {
                    queued,
                    active,
                    failed,
                    stale_in_flight,
                    vis_mode,
                    notify_scheduled: q.notify_scheduled,
                }
            };

        let check_invariants = |q: &PreviewPageQueue<u8>,
                                live_jobs: &[(u64, u8)],
                                live_notify_timers: usize| {
            // 1. Bounded concurrency: 0 <= in_flight <= max_in_flight (bounds concurrent mmaps).
            assert!(q.in_flight <= MAX_FLY);
            assert_eq!(q.in_flight, live_jobs.len());

            // 2. Bounded queue capacity & exact vec/set deduplication bijection.
            assert_eq!(q.queued.len(), q.queued_set.len());
            assert!(q.queued.len() <= CAP);
            for k in &q.queued {
                assert!(q.queued_set.contains(k));
            }

            // 3. Queued, active, and failed sets are strictly pairwise disjoint.
            assert!(q.queued_set.is_disjoint(&q.active));
            assert!(q.queued_set.is_disjoint(&q.failed));
            assert!(q.active.is_disjoint(&q.failed));

            // 4. Active set matches exact current-generation live jobs.
            let current_live: HashSet<u8> = live_jobs
                .iter()
                .filter(|(epoch, _)| *epoch == q.generation)
                .map(|(_, k)| *k)
                .collect();
            assert_eq!(q.active, current_live);

            // 5. At most 1 coalesced notify timer is in flight at any time.
            assert!(live_notify_timers <= 1);
            assert_eq!(live_notify_timers, usize::from(q.notify_scheduled));
        };

        let mut init = PreviewPageQueue::with_limits(MAX_FLY, CAP);
        init.sync_visible([vis_0, vis_1]);

        let mut visited: HashSet<CanonicalQueueState> = HashSet::new();
        let mut frontier: VecDeque<(PreviewPageQueue<u8>, Vec<(u64, u8)>, u8, usize)> =
            VecDeque::new();
        visited.insert(canonicalize(&init, &[], 0));
        frontier.push_back((init, Vec::new(), 0, 0));

        let mut witnessed_offscreen_eviction = false;
        let mut witnessed_visible_over_offscreen_pop = false;
        let mut witnessed_visible_lifo_pop = false;
        let mut witnessed_complete_err_dedup = false;
        let mut witnessed_stale_completion = false;
        let mut witnessed_coalesced_dedup = false;
        let mut witnessed_sync_visible_reprioritize = false;

        while let Some((q, live_jobs, vis_mode, live_timers)) = frontier.pop_front() {
            check_invariants(&q, &live_jobs, live_timers);

            let mut push_state = |next_q: PreviewPageQueue<u8>,
                                  next_jobs: Vec<(u64, u8)>,
                                  next_vis_mode: u8,
                                  next_timers: usize| {
                check_invariants(&next_q, &next_jobs, next_timers);
                let canon = canonicalize(&next_q, &next_jobs, next_vis_mode);
                if visited.insert(canon) {
                    frontier.push_back((next_q, next_jobs, next_vis_mode, next_timers));
                }
            };

            // Transition 1: enqueue(key) for every key in {vis_0, vis_1, off_0, off_1}.
            for &key in &all_keys {
                let mut next_q = q.clone();
                let before_queued = q.queued.clone();
                let had_offscreen = before_queued.iter().any(|k| !q.visible.contains(k));
                let was_full = before_queued.len() == CAP;
                let was_failed = q.failed.contains(&key);
                let was_new =
                    !q.queued_set.contains(&key) && !q.active.contains(&key) && !was_failed;

                let enqueued = next_q.enqueue(key);

                if was_failed {
                    assert!(!enqueued, "failed key must be deduplicated until reset_item");
                    witnessed_complete_err_dedup = true;
                }
                if was_full && was_new {
                    if had_offscreen {
                        assert!(enqueued);
                        let evicted: Vec<u8> = before_queued
                            .iter()
                            .copied()
                            .filter(|k| !next_q.queued_set.contains(k))
                            .collect();
                        assert_eq!(evicted.len(), 1);
                        assert!(
                            !next_q.visible.contains(&evicted[0]),
                            "queue-full eviction must drop an off-screen key before any visible key"
                        );
                        witnessed_offscreen_eviction = true;
                    } else if q.visible.contains(&key) {
                        assert!(enqueued);
                    } else {
                        assert!(!enqueued);
                        assert_eq!(next_q.queued, before_queued);
                    }
                }
                push_state(next_q, live_jobs.clone(), vis_mode, live_timers);
            }

            // Transition 2: sync_visible (flip visible pair between {vis_0, vis_1} and {off_0, off_1}).
            {
                let mut next_q = q.clone();
                let next_mode = 1 - vis_mode;
                if next_mode == 0 {
                    next_q.sync_visible([vis_0, vis_1]);
                } else {
                    next_q.sync_visible([off_0, off_1]);
                }
                if next_mode == 1
                    && next_q.queued.iter().any(|k| next_q.visible.contains(k))
                    && next_q.queued.iter().any(|k| !next_q.visible.contains(k))
                {
                    witnessed_sync_visible_reprioritize = true;
                }
                push_state(next_q, live_jobs.clone(), next_mode, live_timers);
            }

            // Transition 3: pop_next_to_in_flight().
            {
                let mut next_q = q.clone();
                let mut next_jobs = live_jobs.clone();
                let popped = next_q.pop_next_to_in_flight();
                if q.in_flight >= MAX_FLY || q.queued.is_empty() {
                    assert!(popped.is_none());
                } else {
                    assert!(
                        popped.is_some(),
                        "pop_next_to_in_flight must yield a job when a slot is free"
                    );
                    if let Some((popped_epoch, popped_key)) = popped {
                        assert_eq!(popped_epoch, q.generation);
                        // Visible keys ALWAYS pop before off-screen keys in LIFO order.
                        let expected_vis = q
                            .queued
                            .iter()
                            .rposition(|k| q.visible.contains(k))
                            .map(|idx| q.queued[idx]);
                        let has_offscreen = q.queued.iter().any(|k| !q.visible.contains(k));
                        let vis_count = q.queued.iter().filter(|k| q.visible.contains(k)).count();
                        if let Some(exp) = expected_vis {
                            assert_eq!(
                                popped_key, exp,
                                "visible key must pop in LIFO order before any off-screen key"
                            );
                            if has_offscreen {
                                witnessed_visible_over_offscreen_pop = true;
                            }
                            if vis_count >= 2 {
                                witnessed_visible_lifo_pop = true;
                            }
                        } else {
                            assert_eq!(Some(&popped_key), q.queued.back());
                        }
                        next_jobs.push((popped_epoch, popped_key));
                        push_state(next_q, next_jobs, vis_mode, live_timers);
                    }
                }
            }

            // Transition 4: complete_ok(job_epoch, key) (with and without coalesced notify).
            for i in 0..live_jobs.len() {
                let (job_epoch, job_key) = live_jobs[i];
                let mut next_q = q.clone();
                let mut next_jobs = live_jobs.clone();
                next_jobs.remove(i);
                let accepted = next_q.complete_ok(job_epoch, &job_key);
                assert_eq!(accepted, job_epoch == q.generation);
                if !accepted {
                    witnessed_stale_completion = true;
                }
                if accepted {
                    let mut notified_q = next_q.clone();
                    let was_scheduled = notified_q.notify_scheduled;
                    let spawned = notified_q.schedule_coalesced_notify();
                    assert_eq!(spawned, !was_scheduled);
                    assert!(notified_q.notify_scheduled);
                    assert!(
                        !notified_q.schedule_coalesced_notify(),
                        "second schedule_coalesced_notify while scheduled must return false"
                    );
                    let next_timers = if spawned { live_timers + 1 } else { live_timers };
                    if was_scheduled {
                        witnessed_coalesced_dedup = true;
                    }
                    push_state(notified_q, next_jobs.clone(), vis_mode, next_timers);
                }
                push_state(next_q, next_jobs, vis_mode, live_timers);
            }

            // Transition 5: complete_err(job_epoch, key).
            for i in 0..live_jobs.len() {
                let (job_epoch, job_key) = live_jobs[i];
                let mut next_q = q.clone();
                let mut next_jobs = live_jobs.clone();
                next_jobs.remove(i);
                let accepted = next_q.complete_err(job_epoch, job_key);
                assert_eq!(accepted, job_epoch == q.generation);
                if accepted {
                    assert!(next_q.failed.contains(&job_key));
                } else {
                    witnessed_stale_completion = true;
                }
                push_state(next_q, next_jobs, vis_mode, live_timers);
            }

            // Transition 6: fire_coalesced_notify().
            {
                let mut next_q = q.clone();
                let fired = next_q.fire_coalesced_notify();
                assert_eq!(fired, q.notify_scheduled);
                assert!(!next_q.notify_scheduled);
                if fired {
                    push_state(next_q, live_jobs.clone(), vis_mode, live_timers - 1);
                }
            }

            // Transition 7: reset_item().
            {
                let mut next_q = q.clone();
                next_q.reset_item();
                assert_eq!(next_q.generation, q.generation.wrapping_add(1));
                assert!(next_q.queued.is_empty());
                assert!(next_q.queued_set.is_empty());
                assert!(next_q.active.is_empty());
                assert!(next_q.failed.is_empty());
                assert_eq!(next_q.in_flight, q.in_flight);
                push_state(next_q, live_jobs.clone(), vis_mode, live_timers);
            }
        }

        assert!(
            visited.len() > 200,
            "BFS should explore full reachable queue state space (visited={})",
            visited.len()
        );
        assert!(witnessed_offscreen_eviction);
        assert!(witnessed_visible_over_offscreen_pop);
        assert!(witnessed_visible_lifo_pop);
        assert!(witnessed_complete_err_dedup);
        assert!(witnessed_stale_completion);
        assert!(witnessed_coalesced_dedup);
        assert!(witnessed_sync_visible_reprioritize);

        // Edge case: when queue is full of visible keys, an off-screen enqueue never evicts a
        // visible key, whereas a new visible key evicts the oldest visible key.
        let mut all_vis = PreviewPageQueue::with_limits(2, 2);
        all_vis.sync_visible([0u8, 1u8, 2u8]);
        assert!(all_vis.enqueue(0));
        assert!(all_vis.enqueue(1));
        assert!(!all_vis.enqueue(3));
        assert_eq!(all_vis.queued.len(), 2);
        assert!(all_vis.queued_set.contains(&0));
        assert!(all_vis.queued_set.contains(&1));
        assert!(all_vis.enqueue(2));
        assert!(!all_vis.queued_set.contains(&0));
        assert!(all_vis.queued_set.contains(&1));
        assert!(all_vis.queued_set.contains(&2));
    }

    #[test]
    fn the_arrows_reach_every_page_of_a_pdf_with_short_pages() {
        // A page in portrait format, then slides.
        let mut sizes = vec![(612.0, 792.0)];
        sizes.resize(9, (960.0, 540.0));
        let lay = pdf_layout(&sizes, 1, 420.0);
        for page in 0..sizes.len() {
            let top = lay.row_top(page);
            if top < lay.max_top() - 0.5 {
                assert_eq!(lay.current_row(top), page);
            }
        }
        let mut top = 0.0;
        let mut stops = vec![top];
        while top < lay.max_top() - 0.5 {
            top = lay.arrow_tops(top)[1];
            assert!(top > stops[stops.len() - 1], "{stops:?}");
            stops.push(top);
        }
        assert_eq!(lay.current_row(top), sizes.len() - 1);
        while let Some(stop) = stops.pop() {
            assert_eq!(top, stop);
            top = lay.arrow_tops(top)[0];
        }
    }

    #[test]
    fn the_arrows_show_all_of_a_page_that_is_higher_than_the_strip() {
        // A slide, then pages in portrait format.
        let mut sizes = vec![(960.0, 540.0)];
        sizes.resize(4, (612.0, 792.0));
        let lay = pdf_layout(&sizes, 1, 360.0);
        assert!(lay.heights[1] > lay.strip_h);
        let stops = lay.stops();
        let mut seen = 0.0;
        let mut last = 0;
        for stop in &stops {
            // Nothing between two stops is left out, and the page number is the page in view.
            assert!(*stop <= seen, "{stops:?}");
            seen = stop + lay.strip_h;
            let page = lay.current_row(*stop);
            assert!(page == last || page == last + 1, "page {page} after {last}");
            assert!(lay.offsets[page] < seen && lay.offsets[page] + lay.heights[page] > *stop);
            assert_eq!(lay.nearest_stop(stop + 3.0), *stop);
            last = page;
        }
        assert_eq!(stops.last(), Some(&lay.max_top()));
        assert_eq!(last, 3);
        // Pages that differ by a few pixels get one stop each.
        let lay = pdf_layout(&[(595.0, 842.0), (595.0, 850.0), (612.0, 792.0)], 1, 360.0);
        assert_eq!(lay.stops().len(), 3);
    }

    #[test]
    fn header_pdf_layout_positions_pages_and_tracks_current_row() {
        let sizes = vec![(612.0, 792.0); 5];
        let lay = HeaderPdfLayout::new(&sizes, 1, 350.0, HEADER_PREVIEW_COLLAPSED_H);
        assert_eq!(lay.row_count(), 5);
        assert_eq!(lay.sheet_w, 322.0);
        assert_eq!(lay.row_top(0), 0.0);

        // Every page_top aligns cleanly and maps back to its exact page index.
        let max_offset = (lay.content_height() - lay.viewport_h).max(0.0);
        assert!(max_offset > lay.row_top(4));
        for p in 0..5 {
            let y = lay.row_top(p);
            if p > 0 {
                assert_eq!(y, lay.row_top(p - 1) + lay.heights[p - 1] + HEADER_PREVIEW_PAGE_GAP);
            }
            assert_eq!(lay.current_row(y), p);
        }

        // Staying in the upper/middle portion of page 0 reports page 0; scrolling near the
        // transition into page 1 switches cleanly to page 1.
        assert_eq!(lay.current_row(0.0), 0);
        assert_eq!(lay.current_row(120.0), 0);
        assert_eq!(lay.current_row(lay.heights[0] - 20.0), 1);

        // Virtualized height is invariant across every (first, last) window.
        for first in 0..5 {
            for last in (first + 1)..=5 {
                let mut rendered = 0.0_f32;
                for i in first..last {
                    rendered += lay.heights[i];
                    if i + 1 < 5 {
                        rendered += HEADER_PREVIEW_PAGE_GAP;
                    }
                }
                let total = lay.offsets[first] + rendered + lay.trailing_spacer(last);
                assert!(
                    (total - lay.pages_span()).abs() < 0.01,
                    "window {first}..{last}: {total} != {}",
                    lay.pages_span()
                );
            }
        }

        // Compact docked portrait thumbnail uses compact horizontal pads (8px / 12px).
        let compact_lay = HeaderPdfLayout::new(&sizes, 1, 136.0, 154.0);
        assert_eq!(compact_lay.pad_left, HEADER_PREVIEW_COMPACT_PAD_LEFT);
        assert_eq!(compact_lay.pad_right, HEADER_PREVIEW_COMPACT_PAD_RIGHT);
        assert_eq!(compact_lay.sheet_w, 116.0);
        assert_eq!(compact_lay.heights[0], 150.0);
        assert_eq!(compact_lay.current_row(compact_lay.row_top(1) + 90.0), 1);
        assert_eq!(compact_lay.visible_for_mode(0.0, false), (0, 1));
        assert!(compact_lay.visible_for_mode(0.0, true).1 > 1);

        // Short landscape slides in an expanded viewport report each slide at its exact page_top
        // and transition cleanly to the final slide near the bottom.
        let slides = vec![(800.0, 500.0); 3];
        let slide_lay = HeaderPdfLayout::new(&slides, 1, 350.0, HEADER_PREVIEW_EXPANDED_H);
        let slide_max = (slide_lay.content_height() - slide_lay.viewport_h).max(0.0);
        assert_eq!(slide_lay.current_row(0.0), 0);
        assert_eq!(slide_lay.current_row(slide_lay.row_top(1)), 1);
        assert_eq!(slide_lay.current_row(slide_max), 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pages_of_earlier_items_do_not_push_out_those_of_the_item_on_screen() {
        let mut previews = AttachmentPreviews::default();
        // The last key is the first that a full cache drops among pages of equal rank.
        for item in (0..12).map(|i| format!("ITEM{i:02}")) {
            previews.on_item_switch();
            let note = LayoutNote { page_w: 168.0, first: 0, last: 4, pages: 9 };
            previews.layouts.borrow_mut().insert(item.clone(), note);
            for page in 0..4 {
                let image = Arc::new(RenderImage::new(Vec::new()));
                // Any state that is kept when another item is selected.
                let state = PreviewState::Image { path: PathBuf::new(), size: 0, modified: None };
                previews.entries.insert(item.clone(), state);
                previews.pages.insert((item.clone(), page, 168), image);
                previews.trim_pages();
            }
            assert_eq!(previews.cached_pages(&item), [0, 1, 2, 3], "{item}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn selecting_another_item_keeps_the_number_of_drawn_pages_small() {
        let mut previews = AttachmentPreviews::default();
        for item in (0..MAX_CACHED).map(|i| format!("ITEM{i:02}")) {
            previews.on_item_switch();
            assert!(previews.pages.len() <= MAX_CACHED_PAGES, "{item}");
            let state = PreviewState::Image { path: PathBuf::new(), size: 0, modified: None };
            previews.entries.insert(item.clone(), state);
            for page in 0..4 {
                let image = Arc::new(RenderImage::new(Vec::new()));
                previews.pages.insert((item.clone(), page, HEADER_PREVIEW_W_PX), image);
            }
        }
    }

    #[test]
    fn a_strip_with_two_pages_in_a_row_is_lower() {
        let sizes = [(600.0, 800.0); 5];
        let (one, two) = (pdf_layout(&sizes, 1, 370.0), pdf_layout(&sizes, 2, 370.0));
        assert_eq!((one.page_w, two.page_w), (344.0, 168.0));
        assert_eq!((one.strip_h, two.strip_h), (479.0, 244.0));
        assert_eq!(two.stops().len(), 3);
        assert_eq!(two.pages_of((1, 3)), 2..5);
        // The first page decides the height of one page, and the higher page that of a row.
        assert_eq!(pdf_layout(&[(600.0, 600.0), (600.0, 800.0)], 2, 370.0).strip_h, 244.0);
    }

    #[test]
    fn two_pages_share_a_row_with_the_height_of_the_higher_one() {
        let sizes = [(600.0, 800.0), (600.0, 600.0), (600.0, 800.0), (600.0, 800.0), (600.0, 800.0)];
        let lay = HeaderPdfLayout::new(&sizes, 2, 350.0, 300.0);
        assert_eq!((lay.sheet_w, lay.row_count()), (156.0, 3));
        assert_eq!(lay.page_heights, [208.0, 156.0, 208.0, 208.0, 208.0]);
        assert_eq!(lay.heights, [208.0; 3]);
        assert_eq!(lay.row_top(1), 208.0 + HEADER_PREVIEW_PAGE_GAP);
        assert_eq!(lay.pages_of((0, 1)), 0..2);
        assert_eq!(lay.pages_of((1, 3)), 2..5, "the last row has one page");
        // One page alone keeps the whole width.
        assert_eq!(HeaderPdfLayout::new(&sizes[..1], 2, 350.0, 300.0).sheet_w, 322.0);
    }
}
