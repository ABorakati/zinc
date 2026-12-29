//! Byte-bounded caches for prepared layouts and rasterized formula bitmaps.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

use gpui::{App, Hsla, RenderImage, SharedString, SvgRenderer};
use quick_cache::{DefaultHashBuilder, Lifecycle, Weighter, sync::Cache};

use super::raster::{
    PreparedFormula, RasterizedFormula, estimate_device_pixels, prepare_formula, rasterize_prepared,
};
use super::safety::hsla_to_rgba_u32;

/// Total byte budget for cached formula bitmaps (16 MiB).
pub(crate) const RASTER_CACHE_BYTES: u64 = 16 * 1024 * 1024;
/// Total byte budget for cached prepared layouts (4 MiB).
pub(crate) const PREPARED_CACHE_BYTES: u64 = 4 * 1024 * 1024;
/// Small-formula thresholds for synchronous rasterization (verified against measured timings).
pub(crate) const SYNC_MAX_ITEMS: usize = 32;
pub(crate) const SYNC_MAX_PIXELS: u64 = 16_384;
/// Cap on queued evicted GPU images waiting to be dropped on the UI thread.
const MAX_EVICTED_QUEUE: usize = 256;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct PreparedKey {
    pub(crate) tex: SharedString,
    pub(crate) display: bool,
    pub(crate) fg_rgba: u32,
    pub(crate) bg_rgba: u32,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct RasterKey {
    pub(crate) tex: SharedString,
    pub(crate) display: bool,
    pub(crate) fg_rgba: u32,
    pub(crate) bg_rgba: u32,
    pub(crate) em_hundredths: u32,
    pub(crate) scale_hundredths: u32,
}

#[derive(Clone, Default)]
struct PreparedWeighter;

impl Weighter<PreparedKey, Option<Arc<PreparedFormula>>> for PreparedWeighter {
    fn weight(&self, key: &PreparedKey, val: &Option<Arc<PreparedFormula>>) -> u64 {
        let base = key.tex.len() as u64 + 128;
        match val {
            Some(p) => base.saturating_add((p.item_count as u64).saturating_mul(96)),
            None => base,
        }
    }
}

#[derive(Clone, Default)]
struct RasterWeighter;

impl Weighter<RasterKey, Arc<RasterizedFormula>> for RasterWeighter {
    fn weight(&self, key: &RasterKey, val: &Arc<RasterizedFormula>) -> u64 {
        (val.byte_size as u64)
            .saturating_add(key.tex.len() as u64)
            .saturating_add(128)
            .max(1)
    }
}

static EVICTED_IMAGES: LazyLock<Mutex<Vec<Arc<RenderImage>>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

#[derive(Clone, Default)]
struct EvictLifecycle;

impl Lifecycle<RasterKey, Arc<RasterizedFormula>> for EvictLifecycle {
    type RequestState = Vec<Arc<RenderImage>>;

    fn begin_request(&self) -> Self::RequestState {
        Vec::new()
    }

    fn on_evict(
        &self,
        state: &mut Self::RequestState,
        _key: RasterKey,
        val: Arc<RasterizedFormula>,
    ) {
        state.push(val.image.clone());
    }

    fn end_request(&self, state: Self::RequestState) {
        if state.is_empty() {
            return;
        }
        let mut queue = EVICTED_IMAGES.lock().unwrap_or_else(|p| p.into_inner());
        let room = MAX_EVICTED_QUEUE.saturating_sub(queue.len());
        if room > 0 {
            queue.extend(state.into_iter().take(room));
        }
    }
}

static PREPARED_CACHE: LazyLock<
    Cache<PreparedKey, Option<Arc<PreparedFormula>>, PreparedWeighter>,
> = LazyLock::new(|| Cache::with_weighter(512, PREPARED_CACHE_BYTES, PreparedWeighter));

static RASTER_CACHE: LazyLock<
    Cache<RasterKey, Arc<RasterizedFormula>, RasterWeighter, DefaultHashBuilder, EvictLifecycle>,
> = LazyLock::new(|| {
    Cache::with(
        512,
        RASTER_CACHE_BYTES,
        RasterWeighter,
        DefaultHashBuilder::default(),
        EvictLifecycle,
    )
});

/// Tracks in-flight background rasterizations to avoid duplicate work for identical formulas.
static IN_FLIGHT: LazyLock<Mutex<HashSet<RasterKey>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Releases GPU textures for any bitmaps evicted from the raster cache since the last frame.
pub(crate) fn drain_evicted_images(cx: &mut App) {
    let images: Vec<Arc<RenderImage>> = {
        let mut queue = EVICTED_IMAGES.lock().unwrap_or_else(|p| p.into_inner());
        if queue.is_empty() {
            return;
        }
        let take = queue.len().min(32);
        queue.drain(..take).collect()
    };
    for image in images {
        cx.drop_image(image, None);
    }
}

/// Returns the cached or newly prepared formula layout for `(tex, display, fg, bg)`.
pub(crate) fn get_or_prepare(
    tex: &str,
    display: bool,
    fg: Hsla,
    bg: Hsla,
) -> Option<Arc<PreparedFormula>> {
    if tex.len() > super::safety::MAX_TEX_BYTES || tex.trim().is_empty() {
        return None;
    }
    let key = PreparedKey {
        tex: SharedString::from(tex.to_owned()),
        display,
        fg_rgba: hsla_to_rgba_u32(fg),
        bg_rgba: hsla_to_rgba_u32(bg),
    };
    if let Some(cached) = PREPARED_CACHE.get(&key) {
        return cached;
    }
    let prepared = prepare_formula(tex, display, fg, bg).map(Arc::new);
    PREPARED_CACHE.insert(key, prepared.clone());
    prepared
}

pub(crate) fn make_raster_key(
    tex: SharedString,
    display: bool,
    fg: Hsla,
    bg: Hsla,
    em_px: f32,
    scale: f32,
) -> RasterKey {
    RasterKey {
        tex,
        display,
        fg_rgba: hsla_to_rgba_u32(fg),
        bg_rgba: hsla_to_rgba_u32(bg),
        em_hundredths: (em_px * 100.0).round().max(1.0) as u32,
        scale_hundredths: (scale * 100.0).round().max(1.0) as u32,
    }
}

/// Looks up a rasterized bitmap in the byte-bounded cache.
pub(crate) fn get_rasterized(key: &RasterKey) -> Option<Arc<RasterizedFormula>> {
    RASTER_CACHE.get(key)
}

/// Stores a rasterized bitmap in the byte-bounded cache.
pub(crate) fn insert_rasterized(key: RasterKey, value: Arc<RasterizedFormula>) {
    RASTER_CACHE.insert(key, value);
}

/// Returns true when a prepared formula is small enough to rasterize synchronously on the UI thread.
pub(crate) fn should_rasterize_sync(prepared: &PreparedFormula, em_px: f32, scale: f32) -> bool {
    prepared.item_count <= SYNC_MAX_ITEMS
        && estimate_device_pixels(prepared, em_px, scale) <= SYNC_MAX_PIXELS
}

/// Rasterizes immediately and inserts into cache when `should_rasterize_sync` is true.
pub(crate) fn try_rasterize_sync(
    key: &RasterKey,
    prepared: &PreparedFormula,
    em_px: f32,
    scale: f32,
    svg_renderer: SvgRenderer,
) -> Option<Arc<RasterizedFormula>> {
    if let Some(hit) = get_rasterized(key) {
        return Some(hit);
    }
    if !should_rasterize_sync(prepared, em_px, scale) {
        return None;
    }
    let rendered = Arc::new(rasterize_prepared(prepared, em_px, scale, svg_renderer)?);
    insert_rasterized(key.clone(), rendered.clone());
    Some(rendered)
}

/// Claims an in-flight background job for `key`. Returns `true` if the caller should spawn it.
pub(crate) fn claim_in_flight(key: &RasterKey) -> bool {
    let mut set = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
    set.insert(key.clone())
}

/// Releases an in-flight background job claim for `key`.
pub(crate) fn release_in_flight(key: &RasterKey) {
    let mut set = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
    set.remove(key);
}

#[cfg(test)]
pub(crate) fn raster_cache_weight() -> u64 {
    RASTER_CACHE.weight()
}

#[cfg(test)]
pub(crate) fn test_eviction_respects_byte_limit(
    items: Vec<(RasterKey, Arc<RasterizedFormula>)>,
    max_bytes: u64,
) -> (usize, u64) {
    let cache = Cache::with_weighter(16, max_bytes, RasterWeighter);
    for (k, v) in items {
        cache.insert(k, v);
    }
    (cache.len(), cache.weight())
}

#[cfg(test)]
pub(crate) fn clear_caches_for_test() {
    PREPARED_CACHE.clear();
    RASTER_CACHE.clear();
    IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner()).clear();
    EVICTED_IMAGES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}
