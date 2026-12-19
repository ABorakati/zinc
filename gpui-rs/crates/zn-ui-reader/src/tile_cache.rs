//! Viewport `512×512` PDF tile cache with 0-byte solid-paper collapse, provisional zoom
//! fallback, smart LRU eviction, background worker threads on native targets, and a
//! single-threaded `step_one_tile()` stepper for `wasm32-unknown-unknown` and deterministic tests.
//!
//! This module is intentionally decoupled from the concrete PDF rasterizer via [`TileBackend`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use gpui::{Hsla, RenderImage, rgba};
use image::{Frame, RgbaImage};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::smallvec;

/// Tile side length in device pixels.
pub const TILE_SIZE: u32 = 512;

/// Default desktop tile cache byte budget (128 MiB).
pub const DEFAULT_DESKTOP_TILE_BUDGET: usize = 128 * 1024 * 1024;
/// Default browser WASM tile cache byte budget (48 MiB).
pub const DEFAULT_WASM_TILE_BUDGET: usize = 48 * 1024 * 1024;

/// Maximum number of background render worker threads spawned on native targets.
#[cfg(not(target_arch = "wasm32"))]
const MAX_WORKER_THREADS: usize = 4;

/// Identifies whether a cached bitmap is a low-res whole-page preview or a sharp viewport tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileKind {
    /// Low-res whole-page fallback bitmap (`width <= 1024 && height <= 1024`).
    Preview,
    /// Sharp `512×512` (or right/bottom edge clipped `<= 512`) viewport tile at exact `scale_q`.
    Tile { col: u16, row: u16 },
}

/// Appearance tag (`0 = Normal`, `1 = Dark`, `2 = Sepia`) decoupled from `pdf_engine::PageAppearance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TileAppearanceTag(pub u8);

impl TileAppearanceTag {
    pub const NORMAL: Self = Self(0);
    pub const DARK: Self = Self(1);
    pub const SEPIA: Self = Self(2);
}

/// Cache key identifying one rendered preview or tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub doc_id: u64,
    pub page_index: u32,
    /// Quantized scale in `1/256`ths (`(scale * 256.0).round().max(1.0) as u32`) so sub-0.1%
    /// float jitter never causes blurry resampling or cache thrashing.
    pub scale_q: u32,
    pub rotation: u16,
    pub appearance: TileAppearanceTag,
    pub kind: TileKind,
}

impl TileKey {
    /// Quantize a floating-point device scale to `1/256`th steps (minimum `1`).
    pub fn quantize(scale: f32) -> u32 {
        if !scale.is_finite() || scale <= 0.0 {
            return 1;
        }
        (scale * 256.0).round().clamp(1.0, u32::MAX as f32) as u32
    }

    /// Recover the quantized device scale as `f32`.
    pub fn scale(&self) -> f32 {
        self.scale_q as f32 / 256.0
    }

    /// Build a key for a sharp `TILE_SIZE × TILE_SIZE` tile.
    pub fn tile(
        doc_id: u64,
        page_index: u32,
        scale: f32,
        rotation: u16,
        appearance: TileAppearanceTag,
        col: u16,
        row: u16,
    ) -> Self {
        Self {
            doc_id,
            page_index,
            scale_q: Self::quantize(scale),
            rotation: rotation % 360,
            appearance,
            kind: TileKind::Tile { col, row },
        }
    }

    /// Build a key for a whole-page preview.
    pub fn preview(
        doc_id: u64,
        page_index: u32,
        scale: f32,
        rotation: u16,
        appearance: TileAppearanceTag,
    ) -> Self {
        Self {
            doc_id,
            page_index,
            scale_q: Self::quantize(scale),
            rotation: rotation % 360,
            appearance,
            kind: TileKind::Preview,
        }
    }

    fn page_bucket(&self) -> PageBucketKey {
        PageBucketKey {
            doc_id: self.doc_id,
            page_index: self.page_index,
            rotation: self.rotation,
            appearance: self.appearance,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PageBucketKey {
    doc_id: u64,
    page_index: u32,
    rotation: u16,
    appearance: TileAppearanceTag,
}

/// Output of rendering one tile or preview via [`TileBackend`].
pub struct RenderedTileOutput {
    pub width: u32,
    pub height: u32,
    /// Empty when `solid_bgra` is `Some(...)` (0-byte memory collapse for blank paper margins!).
    pub bgra: Vec<u8>,
    /// When every pixel in the tile is identical `[b, g, r, a]`, store 4 bytes instead of 1 MiB!
    pub solid_bgra: Option<[u8; 4]>,
    pub provisional: bool,
}

/// Rasterization backend invoked by [`TileCache`] to produce individual previews and tiles.
pub trait TileBackend: Send + Sync + 'static {
    /// Render `key` (`Preview` or `Tile { col, row }` at `(col * 512, row * 512)` clipped to the
    /// scaled page pixel dimensions). Returns `None` if `doc_id` / `page_index` is invalid.
    fn render_tile(&self, key: TileKey) -> Option<RenderedTileOutput>;
}

/// Cached tile ready for GPUI painting: either a 0-byte solid color or an uploaded `RenderImage`.
#[derive(Clone)]
pub enum CachedTilePaint {
    Solid {
        bgra: [u8; 4],
        color: Hsla,
    },
    Image(Arc<RenderImage>),
}

/// A cached preview or tile with its pixel placement and memory footprint.
pub struct CachedTile {
    pub key: TileKey,
    pub x_px: u32,
    pub y_px: u32,
    pub width_px: u32,
    pub height_px: u32,
    pub paint: CachedTilePaint,
    pub byte_len: usize,
    pub provisional: bool,
}

/// Result of looking up a [`TileKey`] in [`TileCache`].
///
/// When an exact-scale sharp tile isn't cached yet during an active pinch/ctrl-wheel zoom,
/// `TileLookup` returns either `Exact(Arc<CachedTile>)` or a `Provisional` fallback tile/preview
/// from the closest cached `scale_q` for `(doc_id, page_index, rotation, appearance)` along with
/// normalized UV crop bounds `[u0, v0, u1, v1]` in `[0.0, 1.0]`.
pub enum TileLookup {
    Exact(Arc<CachedTile>),
    Provisional {
        source: Arc<CachedTile>,
        /// Normalized sub-rect `[u0, v0, u1, v1]` of `source` covering the requested tile.
        uv_rect: [f32; 4],
    },
    Missing,
}

/// Snapshot of [`TileCache`] memory usage and queue counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TileCacheStats {
    pub bytes: usize,
    pub budget: usize,
    pub entries: usize,
    pub solid_entries: usize,
    pub preview_entries: usize,
    pub rendered: u64,
    pub evicted: u64,
    pub queued: usize,
    pub in_flight: usize,
}

/// If `bgra` is non-empty, 4-byte aligned, and every pixel matches the first pixel, return it.
pub fn detect_solid_bgra(bgra: &[u8]) -> Option<[u8; 4]> {
    if bgra.is_empty() || bgra.len() % 4 != 0 {
        return None;
    }
    let first = [bgra[0], bgra[1], bgra[2], bgra[3]];
    let first_u32 = u32::from_ne_bytes(first);
    let mut chunks = bgra.chunks_exact(4);
    if chunks.all(|p| u32::from_ne_bytes([p[0], p[1], p[2], p[3]]) == first_u32) {
        Some(first)
    } else {
        None
    }
}

/// Convert a BGRA pixel (un-premultiplying RGB if `0 < a < 255`) into `gpui::Hsla`.
pub fn bgra_to_hsla(bgra: [u8; 4]) -> Hsla {
    let [b, g, r, a] = bgra;
    let (r, g, b) = if a == 255 {
        (r, g, b)
    } else if a == 0 {
        (0, 0, 0)
    } else {
        let alpha = a as f32 / 255.0;
        (
            (r as f32 / alpha).round().clamp(0.0, 255.0) as u8,
            (g as f32 / alpha).round().clamp(0.0, 255.0) as u8,
            (b as f32 / alpha).round().clamp(0.0, 255.0) as u8,
        )
    };
    rgba(u32::from_be_bytes([r, g, b, a])).into()
}

struct Entry {
    tile: Arc<CachedTile>,
    tick: u64,
}

#[derive(Clone, Copy)]
struct InFlightToken {
    job_id: u64,
    clear_gen: u64,
    doc_epoch: u64,
}

struct State {
    queue: VecDeque<TileKey>,
    in_flight: FxHashMap<TileKey, InFlightToken>,
    cache: FxHashMap<TileKey, Entry>,
    page_entries: FxHashMap<PageBucketKey, Vec<TileKey>>,
    failed: FxHashSet<TileKey>,
    doc_epochs: FxHashMap<u64, u64>,
    clear_gen: u64,
    next_job_id: u64,
    bytes: usize,
    budget_bytes: usize,
    tick: u64,
    rendered: u64,
    evicted: u64,
    shutdown: bool,
}

impl State {
    fn new(budget_bytes: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            in_flight: FxHashMap::default(),
            cache: FxHashMap::default(),
            page_entries: FxHashMap::default(),
            failed: FxHashSet::default(),
            doc_epochs: FxHashMap::default(),
            clear_gen: 0,
            next_job_id: 1,
            bytes: 0,
            budget_bytes,
            tick: 0,
            rendered: 0,
            evicted: 0,
            shutdown: false,
        }
    }

    fn doc_epoch(&self, doc_id: u64) -> u64 {
        self.doc_epochs.get(&doc_id).copied().unwrap_or(0)
    }

    fn insert_entry(&mut self, key: TileKey, tile: Arc<CachedTile>) {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let new_bytes = tile.byte_len;
        if let Some(old) = self.cache.insert(key, Entry { tile, tick }) {
            self.bytes = self.bytes.saturating_sub(old.tile.byte_len);
        } else {
            self.page_entries
                .entry(key.page_bucket())
                .or_default()
                .push(key);
        }
        self.bytes = self.bytes.saturating_add(new_bytes);
    }

    fn remove_entry(&mut self, key: &TileKey) -> Option<Entry> {
        let removed = self.cache.remove(key)?;
        self.bytes = self.bytes.saturating_sub(removed.tile.byte_len);
        let bucket = key.page_bucket();
        if let Some(list) = self.page_entries.get_mut(&bucket) {
            if let Some(pos) = list.iter().position(|k| k == key) {
                list.swap_remove(pos);
            }
            if list.is_empty() {
                self.page_entries.remove(&bucket);
            }
        }
        Some(removed)
    }

    fn evict(&mut self, keep: Option<TileKey>) {
        while self.bytes > self.budget_bytes {
            // Evict sharp tiles with the lowest LRU tick before any whole-page Preview,
            // keeping previews pinned as instant zoom/scroll backdrops.
            let victim = self
                .cache
                .iter()
                .filter(|(k, _)| Some(**k) != keep)
                .min_by_key(|(k, e)| (matches!(k.kind, TileKind::Preview), e.tick))
                .map(|(k, _)| *k);
            let Some(victim_key) = victim else {
                break;
            };
            if self.remove_entry(&victim_key).is_some() {
                self.evicted = self.evicted.saturating_add(1);
            }
        }
    }

    fn pop_next_job(&mut self) -> Option<(TileKey, InFlightToken)> {
        while let Some(key) = self.queue.pop_front() {
            if self.in_flight.contains_key(&key) || self.failed.contains(&key) {
                continue;
            }
            let job_id = self.next_job_id;
            self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
            let token = InFlightToken {
                job_id,
                clear_gen: self.clear_gen,
                doc_epoch: self.doc_epoch(key.doc_id),
            };
            self.in_flight.insert(key, token);
            return Some((key, token));
        }
        None
    }

    fn find_provisional_fallback(&self, key: TileKey) -> Option<(TileKey, [f32; 4])> {
        let bucket = key.page_bucket();
        let keys = self.page_entries.get(&bucket)?;

        // Collect best preview (also used to clamp right/bottom edge tile coverage when available).
        let mut best_preview: Option<(TileKey, &CachedTile, (bool, u64, bool))> = None;
        for &cand_key in keys {
            if cand_key.kind != TileKind::Preview {
                continue;
            }
            let Some(entry) = self.cache.get(&cand_key) else {
                continue;
            };
            let tile = entry.tile.as_ref();
            if tile.width_px == 0 || tile.height_px == 0 {
                continue;
            }
            let score = scale_match_score(cand_key.scale_q, key.scale_q, tile.provisional);
            if best_preview
                .as_ref()
                .is_none_or(|(_, _, prev_score)| is_better_score(score, *prev_score))
            {
                best_preview = Some((cand_key, tile, score));
            }
        }

        match key.kind {
            TileKind::Preview => best_preview.map(|(k, _, _)| (k, [0.0, 0.0, 1.0, 1.0])),
            TileKind::Tile { col, row } => {
                let req_scale_q = key.scale_q.max(1) as f64;
                let tile_side = TILE_SIZE as f64;

                // Optional page pixel extent in requested scale derived from the best preview.
                let page_bounds_req = best_preview.as_ref().map(|(_, preview, _)| {
                    let ratio = req_scale_q / preview.key.scale_q.max(1) as f64;
                    (
                        preview.width_px as f64 * ratio,
                        preview.height_px as f64 * ratio,
                    )
                });

                // 1. Prefer a cached Tile at a nearby scale_q that completely covers the requested tile.
                let mut best_tile: Option<(TileKey, [f32; 4], (bool, u64, bool))> = None;
                let req_x0 = col as f64 * tile_side;
                let req_y0 = row as f64 * tile_side;
                let (req_x1, req_y1) = match page_bounds_req {
                    Some((pw, ph)) => (
                        (req_x0 + tile_side).min(pw).max(req_x0),
                        (req_y0 + tile_side).min(ph).max(req_y0),
                    ),
                    None => (req_x0 + tile_side, req_y0 + tile_side),
                };

                if req_x1 > req_x0 && req_y1 > req_y0 {
                    for &cand_key in keys {
                        if cand_key == key || !matches!(cand_key.kind, TileKind::Tile { .. }) {
                            continue;
                        }
                        if cand_key.scale_q == key.scale_q {
                            continue;
                        }
                        let Some(entry) = self.cache.get(&cand_key) else {
                            continue;
                        };
                        let cand = entry.tile.as_ref();
                        if cand.width_px == 0 || cand.height_px == 0 {
                            continue;
                        }
                        let ratio = cand_key.scale_q.max(1) as f64 / req_scale_q;
                        let rx0 = req_x0 * ratio;
                        let ry0 = req_y0 * ratio;
                        let rx1 = req_x1 * ratio;
                        let ry1 = req_y1 * ratio;
                        let cx0 = cand.x_px as f64;
                        let cy0 = cand.y_px as f64;
                        let cx1 = cx0 + cand.width_px as f64;
                        let cy1 = cy0 + cand.height_px as f64;
                        const EPS: f64 = 1e-3;
                        if cx0 <= rx0 + EPS && cy0 <= ry0 + EPS && cx1 + EPS >= rx1 && cy1 + EPS >= ry1 {
                            let cw = cand.width_px as f64;
                            let ch = cand.height_px as f64;
                            let u0 = ((rx0 - cx0) / cw).clamp(0.0, 1.0) as f32;
                            let v0 = ((ry0 - cy0) / ch).clamp(0.0, 1.0) as f32;
                            let u1 = ((rx1 - cx0) / cw).clamp(0.0, 1.0) as f32;
                            let v1 = ((ry1 - cy0) / ch).clamp(0.0, 1.0) as f32;
                            if u1 > u0 && v1 > v0 {
                                let score =
                                    scale_match_score(cand_key.scale_q, key.scale_q, cand.provisional);
                                if best_tile
                                    .as_ref()
                                    .is_none_or(|(_, _, prev_score)| is_better_score(score, *prev_score))
                                {
                                    best_tile = Some((cand_key, [u0, v0, u1, v1], score));
                                }
                            }
                        }
                    }
                }

                if let Some((cand_key, uv, _)) = best_tile {
                    return Some((cand_key, uv));
                }

                // 2. Otherwise fall back to the cached whole-page Preview with exact UV crop bounds.
                let (preview_key, preview, _) = best_preview?;
                let ratio = preview.key.scale_q.max(1) as f64 / req_scale_q;
                let pw = preview.width_px as f64;
                let ph = preview.height_px as f64;
                let u0 = ((col as f64 * tile_side * ratio) / pw).clamp(0.0, 1.0) as f32;
                let v0 = ((row as f64 * tile_side * ratio) / ph).clamp(0.0, 1.0) as f32;
                let u1 = (((col as f64 + 1.0) * tile_side * ratio) / pw).clamp(0.0, 1.0) as f32;
                let v1 = (((row as f64 + 1.0) * tile_side * ratio) / ph).clamp(0.0, 1.0) as f32;
                if u1 > u0 && v1 > v0 {
                    Some((preview_key, [u0, v0, u1, v1]))
                } else {
                    None
                }
            }
        }
    }
}

/// Score a provisional fallback candidate (smaller tuple is better):
/// 1. non-provisional over provisional
/// 2. smallest quantized log scale distance
/// 3. higher resolution (`scale_q >= target_scale_q`) on exact distance ties
fn scale_match_score(cand_scale_q: u32, target_scale_q: u32, provisional: bool) -> (bool, u64, bool) {
    let dist = (cand_scale_q.max(1) as f64 / target_scale_q.max(1) as f64)
        .ln()
        .abs();
    // Scale to fixed integer bits for exact deterministic ordering without NaN concerns.
    let dist_q = (dist * 1_000_000.0).round().clamp(0.0, u64::MAX as f64) as u64;
    (provisional, dist_q, cand_scale_q < target_scale_q)
}

fn is_better_score(a: (bool, u64, bool), b: (bool, u64, bool)) -> bool {
    a < b
}

struct Shared {
    backend: Arc<dyn TileBackend>,
    state: Mutex<State>,
    #[cfg(not(target_arch = "wasm32"))]
    work: std::sync::Condvar,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn build_cached_tile(key: TileKey, output: RenderedTileOutput) -> Option<CachedTile> {
    if output.width == 0 || output.height == 0 {
        return None;
    }
    let (x_px, y_px) = match key.kind {
        TileKind::Preview => (0, 0),
        TileKind::Tile { col, row } => (col as u32 * TILE_SIZE, row as u32 * TILE_SIZE),
    };

    if let Some(bgra) = output.solid_bgra {
        return Some(CachedTile {
            key,
            x_px,
            y_px,
            width_px: output.width,
            height_px: output.height,
            paint: CachedTilePaint::Solid {
                bgra,
                color: bgra_to_hsla(bgra),
            },
            byte_len: 0,
            provisional: output.provisional,
        });
    }

    let expected_len = (output.width as usize)
        .checked_mul(output.height as usize)
        .and_then(|px| px.checked_mul(4))?;
    if output.bgra.len() != expected_len {
        return None;
    }

    if let Some(solid) = detect_solid_bgra(&output.bgra) {
        return Some(CachedTile {
            key,
            x_px,
            y_px,
            width_px: output.width,
            height_px: output.height,
            paint: CachedTilePaint::Solid {
                bgra: solid,
                color: bgra_to_hsla(solid),
            },
            byte_len: 0,
            provisional: output.provisional,
        });
    }

    let byte_len = output.bgra.len();
    let rgba_img = RgbaImage::from_raw(output.width, output.height, output.bgra)?;
    let image = Arc::new(RenderImage::new(smallvec![Frame::new(rgba_img)]));

    Some(CachedTile {
        key,
        x_px,
        y_px,
        width_px: output.width,
        height_px: output.height,
        paint: CachedTilePaint::Image(image),
        byte_len,
        provisional: output.provisional,
    })
}

fn invoke_backend(backend: &dyn TileBackend, key: TileKey) -> Option<RenderedTileOutput> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| backend.render_tile(key)))
            .ok()
            .flatten()
    }
    #[cfg(target_arch = "wasm32")]
    {
        backend.render_tile(key)
    }
}

fn render_and_store(shared: &Shared, key: TileKey, token: InFlightToken) {
    let rendered = invoke_backend(shared.backend.as_ref(), key)
        .and_then(|output| build_cached_tile(key, output));

    let landed = {
        let mut s = lock_unpoisoned(&shared.state);
        if s.in_flight.get(&key).map(|t| t.job_id) == Some(token.job_id) {
            s.in_flight.remove(&key);
        }
        // Discard results invalidated by `clear()` or `invalidate_doc()` while rendering.
        if s.clear_gen != token.clear_gen || s.doc_epoch(key.doc_id) != token.doc_epoch {
            return;
        }
        match rendered {
            Some(tile) => {
                s.rendered = s.rendered.saturating_add(1);
                s.insert_entry(key, Arc::new(tile));
                s.evict(Some(key));
                true
            }
            None => {
                s.failed.insert(key);
                false
            }
        }
    };

    if landed {
        let notify = lock_unpoisoned(&shared.notify).clone();
        if let Some(callback) = notify {
            callback();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn worker_loop(shared: Arc<Shared>) {
    loop {
        let (key, token) = {
            let mut s = lock_unpoisoned(&shared.state);
            loop {
                if s.shutdown {
                    return;
                }
                if let Some(job) = s.pop_next_job() {
                    break job;
                }
                s = shared.work.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        render_and_store(&shared, key, token);
    }
}

/// Bounded LRU cache of `512×512` PDF viewport tiles and pinned whole-page previews.
pub struct TileCache {
    shared: Arc<Shared>,
    #[cfg(not(target_arch = "wasm32"))]
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl TileCache {
    /// Create a new [`TileCache`] backed by `backend` with a byte budget of `budget_bytes`.
    ///
    /// On native targets, `worker_threads > 0` spawns `worker_threads.clamp(1, 4)` background
    /// daemon threads. Passing `0` runs purely via [`Self::step_one_tile`] (ideal for
    /// deterministic unit tests and `wasm32-unknown-unknown`, where `worker_threads` is ignored).
    pub fn new(
        backend: Arc<dyn TileBackend>,
        budget_bytes: usize,
        worker_threads: usize,
    ) -> Arc<Self> {
        let shared = Arc::new(Shared {
            backend,
            state: Mutex::new(State::new(budget_bytes)),
            #[cfg(not(target_arch = "wasm32"))]
            work: std::sync::Condvar::new(),
            notify: Mutex::new(None),
        });

        #[cfg(not(target_arch = "wasm32"))]
        let workers = {
            let count = if worker_threads == 0 {
                0
            } else {
                worker_threads.clamp(1, MAX_WORKER_THREADS)
            };
            let mut handles = Vec::with_capacity(count);
            for i in 0..count {
                let worker_shared = shared.clone();
                if let Ok(handle) = std::thread::Builder::new()
                    .name(format!("zinc-tile-{i}"))
                    .spawn(move || worker_loop(worker_shared))
                {
                    handles.push(handle);
                }
            }
            Mutex::new(handles)
        };

        #[cfg(target_arch = "wasm32")]
        let _ = worker_threads;

        Arc::new(Self {
            shared,
            #[cfg(not(target_arch = "wasm32"))]
            workers,
        })
    }

    /// Install a callback invoked (without holding internal locks) whenever a new tile lands.
    pub fn set_notify(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *lock_unpoisoned(&self.shared.notify) = Some(notify);
    }

    /// Replace the pending priority queue with `jobs` in order.
    ///
    /// Keys that are already cached and non-provisional, currently in flight, or previously failed
    /// are skipped. Cached provisional tiles are appended after missing tiles so sharp exact
    /// renders arrive once blank areas are filled.
    pub fn set_desired(&self, jobs: Vec<TileKey>) {
        let has_work = {
            let mut s = lock_unpoisoned(&self.shared.state);
            s.tick = s.tick.wrapping_add(1);
            let tick = s.tick;

            let mut queue = VecDeque::with_capacity(jobs.len());
            let mut redo = Vec::new();
            let mut seen = FxHashSet::with_capacity_and_hasher(jobs.len(), Default::default());

            for key in jobs {
                if !seen.insert(key) {
                    continue;
                }
                let cached_exact = s.cache.get_mut(&key).map(|entry| {
                    entry.tick = tick;
                    !entry.tile.provisional
                });
                if cached_exact == Some(true)
                    || s.in_flight.contains_key(&key)
                    || s.failed.contains(&key)
                {
                    continue;
                }
                if cached_exact.is_some() {
                    redo.push(key);
                } else {
                    queue.push_back(key);
                }
            }
            queue.extend(redo);
            s.queue = queue;
            !s.queue.is_empty()
        };

        #[cfg(not(target_arch = "wasm32"))]
        if has_work {
            self.shared.work.notify_all();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = has_work;
    }

    /// Look up `key`, updating LRU recency on hit and falling back to a covering tile or
    /// whole-page preview from the closest cached `scale_q` on miss.
    pub fn lookup(&self, key: TileKey) -> TileLookup {
        let mut s = lock_unpoisoned(&self.shared.state);
        if let Some(entry) = s.cache.get(&key) {
            let tile = entry.tile.clone();
            s.tick = s.tick.wrapping_add(1);
            let tick = s.tick;
            if let Some(entry_mut) = s.cache.get_mut(&key) {
                entry_mut.tick = tick;
            }
            return TileLookup::Exact(tile);
        }

        if let Some((source_key, uv_rect)) = s.find_provisional_fallback(key) {
            s.tick = s.tick.wrapping_add(1);
            let tick = s.tick;
            if let Some(entry_mut) = s.cache.get_mut(&source_key) {
                entry_mut.tick = tick;
                return TileLookup::Provisional {
                    source: entry_mut.tile.clone(),
                    uv_rect,
                };
            }
        }

        TileLookup::Missing
    }

    /// Pop and synchronously render at most one queued tile.
    ///
    /// Returns `true` if a job was popped and processed, or `false` if the queue was empty.
    /// Works identically on native targets (for deterministic tests) and single-threaded `wasm32`.
    pub fn step_one_tile(&self) -> bool {
        let next = lock_unpoisoned(&self.shared.state).pop_next_job();
        let Some((key, token)) = next else {
            return false;
        };
        render_and_store(&self.shared, key, token);
        true
    }

    /// Remove all cached entries, queued work, and failure marks for `doc_id`.
    pub fn invalidate_doc(&self, doc_id: u64) {
        let mut s = lock_unpoisoned(&self.shared.state);
        let next_epoch = s.doc_epoch(doc_id).wrapping_add(1);
        s.doc_epochs.insert(doc_id, next_epoch);
        s.queue.retain(|k| k.doc_id != doc_id);
        s.in_flight.retain(|k, _| k.doc_id != doc_id);
        s.failed.retain(|k| k.doc_id != doc_id);

        let keys: Vec<TileKey> = s
            .cache
            .keys()
            .filter(|k| k.doc_id == doc_id)
            .copied()
            .collect();
        for key in keys {
            let _ = s.remove_entry(&key);
        }
    }

    /// Clear every cached tile, preview, pending job, and failure mark.
    pub fn clear(&self) {
        let mut s = lock_unpoisoned(&self.shared.state);
        s.clear_gen = s.clear_gen.wrapping_add(1);
        s.queue.clear();
        s.in_flight.clear();
        s.cache.clear();
        s.page_entries.clear();
        s.failed.clear();
        s.bytes = 0;
    }

    /// Return current memory usage and queue statistics.
    pub fn stats(&self) -> TileCacheStats {
        let s = lock_unpoisoned(&self.shared.state);
        let mut solid_entries = 0usize;
        let mut preview_entries = 0usize;
        for (key, entry) in &s.cache {
            if matches!(entry.tile.paint, CachedTilePaint::Solid { .. }) {
                solid_entries += 1;
            }
            if key.kind == TileKind::Preview {
                preview_entries += 1;
            }
        }
        TileCacheStats {
            bytes: s.bytes,
            budget: s.budget_bytes,
            entries: s.cache.len(),
            solid_entries,
            preview_entries,
            rendered: s.rendered,
            evicted: s.evicted,
            queued: s.queue.len(),
            in_flight: s.in_flight.len(),
        }
    }
}

impl Drop for TileCache {
    fn drop(&mut self) {
        lock_unpoisoned(&self.shared.state).shutdown = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared.work.notify_all();
            let handles = std::mem::take(&mut *lock_unpoisoned(&self.workers));
            for handle in handles {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FnBackend {
        render: Box<dyn Fn(TileKey) -> Option<RenderedTileOutput> + Send + Sync>,
    }

    impl FnBackend {
        fn new(f: impl Fn(TileKey) -> Option<RenderedTileOutput> + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                render: Box::new(f),
            })
        }
    }

    impl TileBackend for FnBackend {
        fn render_tile(&self, key: TileKey) -> Option<RenderedTileOutput> {
            (self.render)(key)
        }
    }

    fn checkered_bgra(width: u32, height: u32, seed: u8) -> Vec<u8> {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let c = if (x ^ y) & 1 == 0 {
                    seed
                } else {
                    seed.wrapping_add(120)
                };
                buf.extend_from_slice(&[c, c.wrapping_add(17), c.wrapping_add(31), 255]);
            }
        }
        buf
    }

    fn solid_buf(width: u32, height: u32, bgra: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            buf.extend_from_slice(&bgra);
        }
        buf
    }

    #[test]
    fn tile_key_quantize_determinism_and_round_trip() {
        let scales = [0.25_f32, 0.5, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
        for s in scales {
            let q1 = TileKey::quantize(s);
            let q2 = TileKey::quantize(s + 0.0002);
            assert_eq!(q1, q2, "sub-0.1% jitter must map to identical scale_q for {s}");
            let k = TileKey::tile(1, 0, s, 0, TileAppearanceTag::NORMAL, 0, 0);
            assert!((k.scale() - s).abs() <= 1.0 / 512.0 + 1e-6);
        }

        // Degenerate inputs clamp safely to minimum quantized step 1.
        assert_eq!(TileKey::quantize(0.0), 1);
        assert_eq!(TileKey::quantize(-2.0), 1);
        assert_eq!(TileKey::quantize(f32::NAN), 1);
        assert_eq!(TileKey::quantize(f32::INFINITY), 1);
    }

    #[test]
    fn solid_paper_tiles_collapse_to_zero_bytes() {
        let backend = FnBackend::new(|key| {
            let color = if key.appearance == TileAppearanceTag::DARK {
                [26, 24, 24, 255]
            } else {
                [255, 255, 255, 255]
            };
            // Intentionally pass full 1 MiB BGRA with solid_bgra: None to verify auto-detection.
            Some(RenderedTileOutput {
                width: TILE_SIZE,
                height: TILE_SIZE,
                bgra: solid_buf(TILE_SIZE, TILE_SIZE, color),
                solid_bgra: None,
                provisional: false,
            })
        });

        let cache = TileCache::new(backend, DEFAULT_DESKTOP_TILE_BUDGET, 0);
        let white_key = TileKey::tile(1, 0, 1.0, 0, TileAppearanceTag::NORMAL, 0, 0);
        let dark_key = TileKey::tile(1, 0, 1.0, 0, TileAppearanceTag::DARK, 1, 0);
        cache.set_desired(vec![white_key, dark_key]);

        assert!(cache.step_one_tile());
        assert!(cache.step_one_tile());
        assert!(!cache.step_one_tile());

        let stats = cache.stats();
        assert_eq!(stats.bytes, 0, "solid 512x512 tiles must consume 0 cached bytes");
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.solid_entries, 2);

        match cache.lookup(white_key) {
            TileLookup::Exact(tile) => {
                assert_eq!(tile.byte_len, 0);
                match &tile.paint {
                    CachedTilePaint::Solid { bgra, .. } => {
                        assert_eq!(*bgra, [255, 255, 255, 255]);
                    }
                    CachedTilePaint::Image(_) => panic!("expected Solid paint for white tile"),
                }
            }
            _ => panic!("expected Exact hit for white tile"),
        }

        match cache.lookup(dark_key) {
            TileLookup::Exact(tile) => {
                assert_eq!(tile.byte_len, 0);
                match &tile.paint {
                    CachedTilePaint::Solid { bgra, .. } => {
                        assert_eq!(*bgra, [26, 24, 24, 255]);
                    }
                    CachedTilePaint::Image(_) => panic!("expected Solid paint for dark tile"),
                }
            }
            _ => panic!("expected Exact hit for dark tile"),
        }
    }

    #[test]
    fn set_desired_replaces_stale_queue() {
        let rendered_keys = Arc::new(Mutex::new(Vec::new()));
        let rendered_clone = rendered_keys.clone();
        let backend = FnBackend::new(move |key| {
            lock_unpoisoned(&rendered_clone).push(key);
            Some(RenderedTileOutput {
                width: 4,
                height: 4,
                bgra: checkered_bgra(4, 4, key.page_index as u8),
                solid_bgra: None,
                provisional: false,
            })
        });

        let cache = TileCache::new(backend, DEFAULT_DESKTOP_TILE_BUDGET, 0);
        let stale: Vec<TileKey> = (0..20)
            .map(|i| TileKey::tile(1, i, 1.0, 0, TileAppearanceTag::NORMAL, 0, 0))
            .collect();
        cache.set_desired(stale);
        assert_eq!(cache.stats().queued, 20);

        let fresh = vec![
            TileKey::tile(2, 5, 2.0, 0, TileAppearanceTag::NORMAL, 0, 0),
            TileKey::tile(2, 6, 2.0, 0, TileAppearanceTag::NORMAL, 1, 0),
        ];
        cache.set_desired(fresh.clone());
        assert_eq!(cache.stats().queued, 2);

        while cache.step_one_tile() {}

        let rendered = lock_unpoisoned(&rendered_keys).clone();
        assert_eq!(rendered, fresh);
        assert_eq!(cache.stats().rendered, 2);
        assert_eq!(cache.stats().entries, 2);
    }

    #[test]
    fn provisional_fallback_uses_preview_with_exact_uv_quadrant() {
        // Page is 256 x 256 pt:
        // - Preview at scale 0.5 -> 128 x 128 px
        // - Sharp page at scale 4.0 -> 1024 x 1024 px
        // - Tile (1, 1) at scale 4.0 -> [512..1024, 512..1024] -> UV [0.5, 0.5, 1.0, 1.0]
        let backend = FnBackend::new(|key| match key.kind {
            TileKind::Preview => Some(RenderedTileOutput {
                width: 128,
                height: 128,
                bgra: checkered_bgra(128, 128, 10),
                solid_bgra: None,
                provisional: false,
            }),
            TileKind::Tile { .. } => None,
        });

        let cache = TileCache::new(backend, DEFAULT_DESKTOP_TILE_BUDGET, 0);
        let preview_key = TileKey::preview(7, 2, 0.5, 0, TileAppearanceTag::NORMAL);
        cache.set_desired(vec![preview_key]);
        assert!(cache.step_one_tile());

        let sharp_key = TileKey::tile(7, 2, 4.0, 0, TileAppearanceTag::NORMAL, 1, 1);
        match cache.lookup(sharp_key) {
            TileLookup::Provisional { source, uv_rect } => {
                assert_eq!(source.key, preview_key);
                assert!((uv_rect[0] - 0.5).abs() < 1e-6, "u0 = {}", uv_rect[0]);
                assert!((uv_rect[1] - 0.5).abs() < 1e-6, "v0 = {}", uv_rect[1]);
                assert!((uv_rect[2] - 1.0).abs() < 1e-6, "u1 = {}", uv_rect[2]);
                assert!((uv_rect[3] - 1.0).abs() < 1e-6, "v1 = {}", uv_rect[3]);
            }
            _ => panic!("expected Provisional fallback from whole-page Preview"),
        }
    }

    #[test]
    fn provisional_fallback_prefers_covering_tile_over_preview() {
        let backend = FnBackend::new(|key| match key.kind {
            TileKind::Preview => Some(RenderedTileOutput {
                width: 128,
                height: 128,
                bgra: checkered_bgra(128, 128, 1),
                solid_bgra: None,
                provisional: false,
            }),
            TileKind::Tile { .. } => Some(RenderedTileOutput {
                width: TILE_SIZE,
                height: TILE_SIZE,
                bgra: checkered_bgra(TILE_SIZE, TILE_SIZE, 2),
                solid_bgra: None,
                provisional: false,
            }),
        });

        let cache = TileCache::new(backend, DEFAULT_DESKTOP_TILE_BUDGET, 0);
        let preview_key = TileKey::preview(1, 0, 0.5, 0, TileAppearanceTag::NORMAL);
        let mid_tile_key = TileKey::tile(1, 0, 2.0, 0, TileAppearanceTag::NORMAL, 0, 0);
        cache.set_desired(vec![preview_key, mid_tile_key]);
        while cache.step_one_tile() {}

        // Request tile (1, 0) at scale 4.0 -> [512..1024, 0..512] -> maps to [256..512, 0..256]
        // inside mid_tile_key (scale 2.0, [0..512, 0..512]) => UV [0.5, 0.0, 1.0, 0.5].
        let req = TileKey::tile(1, 0, 4.0, 0, TileAppearanceTag::NORMAL, 1, 0);
        match cache.lookup(req) {
            TileLookup::Provisional { source, uv_rect } => {
                assert_eq!(source.key, mid_tile_key);
                assert!((uv_rect[0] - 0.5).abs() < 1e-6);
                assert!((uv_rect[1] - 0.0).abs() < 1e-6);
                assert!((uv_rect[2] - 1.0).abs() < 1e-6);
                assert!((uv_rect[3] - 0.5).abs() < 1e-6);
            }
            _ => panic!("expected Provisional fallback from covering Tile"),
        }
    }

    #[test]
    fn eviction_drops_tiles_before_older_preview() {
        // Each 8x8 image is 256 bytes; budget fits exactly 2 images (512 bytes).
        let backend = FnBackend::new(|key| {
            let seed = match key.kind {
                TileKind::Preview => 99,
                TileKind::Tile { col, row } => (col as u8) * 13 + (row as u8) * 37,
            };
            Some(RenderedTileOutput {
                width: 8,
                height: 8,
                bgra: checkered_bgra(8, 8, seed),
                solid_bgra: None,
                provisional: false,
            })
        });

        let cache = TileCache::new(backend, 512, 0);
        // Preview 8x8 px at scale 1/256 represents a 2048x2048 pt page, so tiles (0..4, 0) at
        // scale 1.0 (512 px each = 2048 px wide) each map to an exact 0.25-wide slice of Preview.
        let preview = TileKey::preview(1, 0, 1.0 / 256.0, 0, TileAppearanceTag::NORMAL);
        let tiles: Vec<TileKey> = (0..4)
            .map(|col| TileKey::tile(1, 0, 1.0, 0, TileAppearanceTag::NORMAL, col, 0))
            .collect();

        // Render preview earliest, then all 4 tiles.
        let mut jobs = vec![preview];
        jobs.extend(tiles.iter().copied());
        cache.set_desired(jobs);
        while cache.step_one_tile() {}

        let stats = cache.stats();
        assert_eq!(stats.bytes, 512);
        assert_eq!(stats.entries, 2);
        assert_eq!(stats.preview_entries, 1);
        assert_eq!(stats.evicted, 3);

        // Preview MUST still be cached as Exact, along with only the newest tile.
        assert!(matches!(cache.lookup(preview), TileLookup::Exact(_)));
        assert!(matches!(cache.lookup(tiles[3]), TileLookup::Exact(_)));
        // Earlier tiles were evicted (now fall back to the pinned preview).
        for (col, &tile_key) in tiles[..3].iter().enumerate() {
            match cache.lookup(tile_key) {
                TileLookup::Provisional { source, uv_rect } => {
                    assert_eq!(source.key, preview);
                    let expected_u0 = col as f32 * 0.25;
                    assert!((uv_rect[0] - expected_u0).abs() < 1e-6);
                    assert!((uv_rect[2] - (expected_u0 + 0.25)).abs() < 1e-6);
                }
                _ => panic!("expected evicted tile {col} to fall back to pinned Preview"),
            }
        }
    }

    #[test]
    fn bgra_to_hsla_handles_opaque_transparent_and_premultiplied_alpha() {
        let opaque = bgra_to_hsla([0, 0, 255, 255]);
        assert!((opaque.a - 1.0).abs() < 1e-4);
        assert!((opaque.l - 0.5).abs() < 1e-2);

        let transparent = bgra_to_hsla([0, 0, 0, 0]);
        assert_eq!(transparent.a, 0.0);

        // Premultiplied 50% red: [b=0, g=0, r=128, a=128] -> unpremultiplied red ~255, a ~0.502.
        let half_red = bgra_to_hsla([0, 0, 128, 128]);
        assert!((half_red.a - (128.0 / 255.0)).abs() < 1e-3);
        assert!((half_red.s - 1.0).abs() < 1e-2);
    }

    #[test]
    fn notify_fires_on_tile_land_and_invalidate_doc_clears_only_target() {
        let notifies = Arc::new(AtomicUsize::new(0));
        let notifies_clone = notifies.clone();
        let backend = FnBackend::new(|key| {
            Some(RenderedTileOutput {
                width: 4,
                height: 4,
                bgra: checkered_bgra(4, 4, key.doc_id as u8),
                solid_bgra: None,
                provisional: false,
            })
        });

        let cache = TileCache::new(backend, DEFAULT_DESKTOP_TILE_BUDGET, 0);
        cache.set_notify(Arc::new(move || {
            notifies_clone.fetch_add(1, Ordering::Relaxed);
        }));

        let k1 = TileKey::tile(1, 0, 1.0, 0, TileAppearanceTag::NORMAL, 0, 0);
        let k2 = TileKey::tile(2, 0, 1.0, 0, TileAppearanceTag::NORMAL, 0, 0);
        cache.set_desired(vec![k1, k2]);
        while cache.step_one_tile() {}

        assert_eq!(notifies.load(Ordering::Relaxed), 2);
        cache.invalidate_doc(1);
        assert!(matches!(cache.lookup(k1), TileLookup::Missing));
        assert!(matches!(cache.lookup(k2), TileLookup::Exact(_)));

        cache.clear();
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().bytes, 0);
    }
}
