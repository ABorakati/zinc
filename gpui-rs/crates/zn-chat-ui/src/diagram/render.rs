//! Background rendering, safe usvg/resvg rasterization, timeouts, and byte-bounded cache.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{AssetSource as _, Image, ImageFormat, Pixels, RenderImage, Size, SvgRenderer, size};
use mermaid_rs_renderer::{compute_layout, parse_mermaid_strict, render_svg};
use quick_cache::{Weighter, sync::Cache};

use super::safety::{
    MAX_LOGICAL_SIDE_PX, MAX_RASTER_PIXELS, MAX_RASTER_SIDE_PX, MAX_SVG_BYTES, check_graph_limits,
};
use super::theme::DiagramPalette;

/// Maximum number of diagrams drawn in the background at the same time.
pub const MAX_CONCURRENT_DRAWS: usize = 2;
/// Maximum wall-clock time spent drawing one diagram once a worker starts it.
pub const RENDER_TIMEOUT: Duration = Duration::from_millis(1200);
/// Upper bound waiting for a worker slot if both slots are occupied.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(8);
/// Byte budget for cached diagram pictures.
pub const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;

/// Cache key covering source text, Zinc theme colors/font, and display scale.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct RenderKey {
    pub source: Arc<str>,
    pub palette: DiagramPalette,
    pub scale_hundredths: u32,
}

/// Cached outcome for a `(source, palette, scale)` key.
#[derive(Clone)]
pub enum CachedDiagram {
    Ready {
        image: Arc<RenderImage>,
        logical_size: Size<Pixels>,
        bytes: u64,
    },
    Failed,
    TimedOut,
}

#[derive(Clone, Copy)]
struct DiagramWeighter;

impl Weighter<RenderKey, CachedDiagram> for DiagramWeighter {
    fn weight(&self, key: &RenderKey, val: &CachedDiagram) -> u64 {
        let key_bytes = key.source.len() as u64 + 128;
        let val_bytes = match val {
            CachedDiagram::Ready { bytes, .. } => *bytes,
            CachedDiagram::Failed | CachedDiagram::TimedOut => 64,
        };
        key_bytes.saturating_add(val_bytes).max(1)
    }
}

/// Bounded picture cache keyed by source, colors, and scale.
pub struct DiagramCache {
    inner: Cache<RenderKey, CachedDiagram, DiagramWeighter>,
}

impl DiagramCache {
    pub fn with_max_bytes(max_bytes: u64) -> Self {
        Self {
            inner: Cache::with_weighter(64, max_bytes, DiagramWeighter),
        }
    }

    pub fn get(&self, key: &RenderKey) -> Option<CachedDiagram> {
        self.inner.get(key)
    }

    pub fn insert(&self, key: RenderKey, value: CachedDiagram) {
        self.inner.insert(key, value);
    }

    #[cfg(test)]
    pub fn weight(&self) -> u64 {
        self.inner.weight()
    }
}

pub fn global_cache() -> &'static DiagramCache {
    static CACHE: OnceLock<DiagramCache> = OnceLock::new();
    CACHE.get_or_init(|| DiagramCache::with_max_bytes(MAX_CACHE_BYTES))
}

/// Shared state for one in-flight background drawing.
struct JobState {
    started_at: Option<Instant>,
    result: Option<CachedDiagram>,
}

struct JobSlot {
    state: Mutex<JobState>,
    changed: Condvar,
}

impl JobSlot {
    fn new() -> Self {
        Self {
            state: Mutex::new(JobState {
                started_at: None,
                result: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn mark_started(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.started_at = Some(Instant::now());
        self.changed.notify_all();
    }

    fn finish(&self, outcome: CachedDiagram) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.result = Some(outcome);
        self.changed.notify_all();
    }

    fn snapshot(&self) -> (Option<Instant>, Option<CachedDiagram>) {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        (guard.started_at, guard.result.clone())
    }
}

struct WorkerJob {
    key: RenderKey,
    svg_renderer: SvgRenderer,
    slot: Arc<JobSlot>,
    timeout: Duration,
}

struct WorkerPool {
    queue: Mutex<VecDeque<WorkerJob>>,
    available: Condvar,
    in_flight: Mutex<HashMap<RenderKey, Arc<JobSlot>>>,
}

impl WorkerPool {
    fn global() -> &'static Arc<Self> {
        static POOL: OnceLock<Arc<WorkerPool>> = OnceLock::new();
        POOL.get_or_init(|| {
            let pool = Arc::new(WorkerPool {
                queue: Mutex::new(VecDeque::new()),
                available: Condvar::new(),
                in_flight: Mutex::new(HashMap::new()),
            });
            for idx in 0..MAX_CONCURRENT_DRAWS {
                let worker_pool = Arc::clone(&pool);
                let _ = std::thread::Builder::new()
                    .name(format!("zn-diagram-{idx}"))
                    .spawn(move || worker_loop(worker_pool));
            }
            pool
        })
    }

    fn submit(&self, key: RenderKey, svg_renderer: SvgRenderer, timeout: Duration) -> Arc<JobSlot> {
        let mut in_flight = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = in_flight.get(&key) {
            return Arc::clone(existing);
        }
        let slot = Arc::new(JobSlot::new());
        in_flight.insert(key.clone(), Arc::clone(&slot));
        drop(in_flight);

        let mut queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        queue.push_back(WorkerJob {
            key,
            svg_renderer,
            slot: Arc::clone(&slot),
            timeout,
        });
        self.available.notify_one();
        slot
    }

    fn clear_in_flight(&self, key: &RenderKey) {
        let mut in_flight = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        in_flight.remove(key);
    }
}

fn worker_loop(pool: Arc<WorkerPool>) {
    loop {
        let job = {
            let mut queue = pool.queue.lock().unwrap_or_else(|p| p.into_inner());
            while queue.is_empty() {
                queue = pool
                    .available
                    .wait(queue)
                    .unwrap_or_else(|p| p.into_inner());
            }
            queue.pop_front()
        };
        let Some(job) = job else {
            continue;
        };
        job.slot.mark_started();
        let started = Instant::now();
        let outcome = render_diagram_sync(&job.key, &job.svg_renderer);
        let outcome = if started.elapsed() > job.timeout {
            CachedDiagram::TimedOut
        } else {
            outcome
        };
        global_cache().insert(job.key.clone(), outcome.clone());
        job.slot.finish(outcome);
        pool.clear_in_flight(&job.key);
    }
}

/// Starts a background drawing (or joins an identical one) and enforces `RENDER_TIMEOUT`.
pub async fn draw_in_background(
    key: RenderKey,
    svg_renderer: SvgRenderer,
    executor: gpui::BackgroundExecutor,
) -> CachedDiagram {
    if let Some(hit) = global_cache().get(&key) {
        return hit;
    }
    let slot = WorkerPool::global().submit(key.clone(), svg_renderer, RENDER_TIMEOUT);
    let outcome = wait_for_slot(&slot, RENDER_TIMEOUT, QUEUE_TIMEOUT, &executor).await;
    if matches!(outcome, CachedDiagram::TimedOut) {
        global_cache().insert(key, CachedDiagram::TimedOut);
    }
    outcome
}

/// Polls `slot` via GPUI timers so OS worker threads never wake a GPUI test scheduler directly.
async fn wait_for_slot(
    slot: &JobSlot,
    run_timeout: Duration,
    queue_timeout: Duration,
    executor: &gpui::BackgroundExecutor,
) -> CachedDiagram {
    let queued_at = Instant::now();
    let mut step = Duration::from_millis(6);
    loop {
        let (started_at, result) = slot.snapshot();
        if let Some(outcome) = result {
            return outcome;
        }
        if let Some(started) = started_at {
            if started.elapsed() >= run_timeout {
                return CachedDiagram::TimedOut;
            }
        } else if queued_at.elapsed() >= queue_timeout {
            return CachedDiagram::TimedOut;
        }
        executor.timer(step).await;
        if step < Duration::from_millis(16) {
            step = Duration::from_millis(16);
        }
    }
}

/// Runs a delayed background job and verifies that waiting gives up once `timeout` elapses.
#[cfg(test)]
pub fn run_with_timeout_for_test(delay: Duration, timeout: Duration) -> CachedDiagram {
    let slot = Arc::new(JobSlot::new());
    let worker_slot = Arc::clone(&slot);
    std::thread::spawn(move || {
        worker_slot.mark_started();
        std::thread::sleep(delay);
        worker_slot.finish(CachedDiagram::Failed);
    });
    let deadline = Instant::now() + timeout;
    let mut guard = slot.state.lock().unwrap();
    while guard.result.is_none() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return CachedDiagram::TimedOut;
        };
        let (next, wait_res) = slot.changed.wait_timeout(guard, remaining).unwrap();
        guard = next;
        if wait_res.timed_out() && guard.result.is_none() {
            return CachedDiagram::TimedOut;
        }
    }
    guard.result.clone().unwrap_or(CachedDiagram::TimedOut)
}

/// Runs `count` jobs through a fresh pool of `MAX_CONCURRENT_DRAWS` workers and returns peak active.
#[cfg(test)]
pub fn measure_pool_concurrency_for_test(count: usize, hold: Duration) -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let done = Arc::new((Mutex::new(0usize), Condvar::new()));
    let queue = Arc::new((Mutex::new(VecDeque::<usize>::new()), Condvar::new()));

    {
        let mut q = queue.0.lock().unwrap();
        for i in 0..count {
            q.push_back(i);
        }
    }

    let mut handles = Vec::new();
    for _ in 0..MAX_CONCURRENT_DRAWS {
        let queue = Arc::clone(&queue);
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        let done = Arc::clone(&done);
        handles.push(std::thread::spawn(move || {
            loop {
                let item = {
                    let mut q = queue.0.lock().unwrap();
                    q.pop_front()
                };
                if item.is_none() {
                    break;
                }
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(hold);
                active.fetch_sub(1, Ordering::SeqCst);
                let mut d = done.0.lock().unwrap();
                *d += 1;
                done.1.notify_all();
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    peak.load(Ordering::SeqCst)
}
/// Performs safe Mermaid layout, SVG generation, usvg parsing, and resvg rasterization.
pub fn render_diagram_sync(key: &RenderKey, svg_renderer: &SvgRenderer) -> CachedDiagram {
    let scale = (key.scale_hundredths as f32 / 100.0).clamp(1.0, 4.0);
    let rendered = match render_to_pixmap(&key.source, &key.palette, scale) {
        Ok(rendered) => rendered,
        Err(()) => return CachedDiagram::Failed,
    };

    let Ok(png) = rendered.pixmap.encode_png() else {
        return CachedDiagram::Failed;
    };
    let bytes = (rendered.pixmap.width() as u64)
        .saturating_mul(rendered.pixmap.height() as u64)
        .saturating_mul(4);
    let gpui_img = Image::from_bytes(ImageFormat::Png, png);
    let Ok(image) = gpui_img.to_image_data(svg_renderer.clone()) else {
        return CachedDiagram::Failed;
    };

    CachedDiagram::Ready {
        image,
        logical_size: size(
            Pixels::from(rendered.logical_width),
            Pixels::from(rendered.logical_height),
        ),
        bytes,
    }
}

/// Rasterized pixmap paired with its natural logical dimensions.
pub struct RenderedPixmap {
    pub pixmap: resvg::tiny_skia::Pixmap,
    pub logical_width: f32,
    pub logical_height: f32,
}

/// Runs Mermaid layout -> SVG -> hardened usvg -> resvg without touching GPUI state.
pub fn render_to_pixmap(
    source: &str,
    palette: &DiagramPalette,
    scale: f32,
) -> Result<RenderedPixmap, ()> {
    let (svg, _kind) = render_to_svg(source, palette)?;
    rasterize_svg(&svg, &palette.font_family, scale)
}

/// Runs Mermaid parse, safety checks, layout, and SVG serialization inside `catch_unwind`.
pub fn render_to_svg(
    source: &str,
    palette: &DiagramPalette,
) -> Result<(String, mermaid_rs_renderer::DiagramKind), ()> {
    let (theme, layout_cfg) = palette.build_options();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let parsed = parse_mermaid_strict(source).map_err(|_| ())?;
        check_graph_limits(&parsed.graph).map_err(|_| ())?;
        let kind = parsed.graph.kind;
        let layout = compute_layout(&parsed.graph, &theme, &layout_cfg);
        if !layout.width.is_finite()
            || !layout.height.is_finite()
            || layout.width <= 0.0
            || layout.height <= 0.0
            || layout.width > MAX_LOGICAL_SIDE_PX
            || layout.height > MAX_LOGICAL_SIDE_PX
        {
            return Err(());
        }
        let svg = render_svg(&layout, &theme, &layout_cfg);
        if svg.len() > MAX_SVG_BYTES {
            return Err(());
        }
        Ok((palette.harmonize_svg(kind, svg), kind))
    }));
    match result {
        Ok(Ok(pair)) => Ok(pair),
        Ok(Err(())) | Err(_) => Err(()),
    }
}

/// Parses `svg` with `usvg` (forbidding all external and data image loads) and rasterizes via `resvg`.
pub fn rasterize_svg(svg: &str, font_family: &str, scale: f32) -> Result<RenderedPixmap, ()> {
    if svg.len() > MAX_SVG_BYTES {
        return Err(());
    }
    let opts = safe_usvg_options(font_family, needs_system_fonts(svg));
    let tree = catch_unwind(AssertUnwindSafe(|| {
        usvg::Tree::from_data(svg.as_bytes(), &opts)
    }))
    .map_err(|_| ())?
    .map_err(|_| ())?;

    let svg_size = tree.size();
    let logical_width = svg_size.width();
    let logical_height = svg_size.height();
    if !logical_width.is_finite()
        || !logical_height.is_finite()
        || logical_width <= 0.0
        || logical_height <= 0.0
        || logical_width > MAX_LOGICAL_SIDE_PX
        || logical_height > MAX_LOGICAL_SIDE_PX
    {
        return Err(());
    }

    let (px_w, px_h) = bounded_raster_dimensions(logical_width, logical_height, scale)?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px_w, px_h).ok_or(())?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        px_w as f32 / logical_width,
        px_h as f32 / logical_height,
    );

    catch_unwind(AssertUnwindSafe(|| {
        resvg::render(&tree, transform, &mut pixmap.as_mut());
    }))
    .map_err(|_| ())?;

    Ok(RenderedPixmap {
        pixmap,
        logical_width,
        logical_height,
    })
}

/// Computes target physical pixels while respecting side and total pixel budgets.
pub fn bounded_raster_dimensions(
    logical_width: f32,
    logical_height: f32,
    scale: f32,
) -> Result<(u32, u32), ()> {
    let mut eff_scale = scale.clamp(1.0, 4.0);
    let max_side = MAX_RASTER_SIDE_PX as f32;
    let raw_w = logical_width * eff_scale;
    let raw_h = logical_height * eff_scale;
    if raw_w > max_side || raw_h > max_side {
        eff_scale *= (max_side / raw_w).min(max_side / raw_h);
    }
    let area = (logical_width * eff_scale) * (logical_height * eff_scale);
    if area > MAX_RASTER_PIXELS as f32 {
        eff_scale *= (MAX_RASTER_PIXELS as f32 / area).sqrt();
    }
    let px_w = (logical_width * eff_scale).round().max(1.0) as u32;
    let px_h = (logical_height * eff_scale).round().max(1.0) as u32;
    if px_w == 0
        || px_h == 0
        || px_w > MAX_RASTER_SIDE_PX
        || px_h > MAX_RASTER_SIDE_PX
        || (px_w as u64).saturating_mul(px_h as u64) > MAX_RASTER_PIXELS
    {
        return Err(());
    }
    Ok((px_w, px_h))
}

/// Builds `usvg::Options` that block every `<image>` load (both file/URL and `data:` URIs).
pub fn safe_usvg_options(font_family: &str, include_system_fonts: bool) -> usvg::Options<'static> {
    let named = usvg::FontResolver::default_font_selector();
    let select_font = Box::new(
        move |font: &usvg::Font, db: &mut Arc<usvg::fontdb::Database>| {
            let sans = usvg::fontdb::Query {
                families: &[usvg::fontdb::Family::SansSerif],
                ..Default::default()
            };
            named(font, db)
                .or_else(|| db.query(&sans))
                .or_else(|| db.faces().next().map(|face| face.id))
        },
    );
    let fontdb = if include_system_fonts {
        system_fontdb()
    } else {
        bundled_fontdb()
    };
    usvg::Options {
        resources_dir: None,
        font_family: font_family.to_owned(),
        font_size: 13.5,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        fontdb,
        font_resolver: usvg::FontResolver {
            select_font,
            select_fallback: usvg::FontResolver::default_fallback_selector(),
        },
        ..usvg::Options::default()
    }
}

/// Returns true when the SVG contains characters outside the bundled Latin font coverage.
fn needs_system_fonts(svg: &str) -> bool {
    svg.chars()
        .any(|c| (c as u32) > 0x024F && !matches!(c, '\u{2000}'..='\u{27FF}'))
}

fn load_bundled_faces(db: &mut usvg::fontdb::Database) {
    for path in [
        "fonts/Inter-Regular.ttf",
        "fonts/Inter-Medium.ttf",
        "fonts/Inter-SemiBold.ttf",
        "fonts/Inter-Italic.ttf",
        "fonts/JetBrainsMono-Regular.ttf",
        "fonts/JetBrainsMono-Medium.ttf",
        "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf",
    ] {
        if let Ok(Some(data)) = ely_core::Assets.load(path) {
            db.load_font_data(data.into_owned());
        }
    }
}

fn ensure_generic_families(db: &mut usvg::fontdb::Database) {
    use usvg::fontdb::{Family, Query};
    let ensure = |db: &mut usvg::fontdb::Database, fam: Family<'_>, fallback: &str| {
        let q = Query {
            families: &[fam],
            ..Default::default()
        };
        if db.query(&q).is_none() {
            match fam {
                Family::SansSerif => db.set_sans_serif_family(fallback),
                Family::Serif => db.set_serif_family(fallback),
                Family::Monospace => db.set_monospace_family(fallback),
                Family::Cursive => db.set_cursive_family(fallback),
                Family::Fantasy => db.set_fantasy_family(fallback),
                _ => {}
            }
        }
    };
    ensure(db, Family::SansSerif, "Inter");
    ensure(db, Family::Serif, "Inter");
    ensure(db, Family::Monospace, "JetBrains Mono");
    ensure(db, Family::Cursive, "Inter");
    ensure(db, Family::Fantasy, "Inter");
}

/// Fast in-memory bundled UI fonts (zero disk scan on startup).
fn bundled_fontdb() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            load_bundled_faces(&mut db);
            ensure_generic_families(&mut db);
            Arc::new(db)
        })
        .clone()
}

/// Bundled UI fonts plus system fallback fonts for non-Latin scripts and emoji.
fn system_fontdb() -> Arc<usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            load_bundled_faces(&mut db);
            db.load_system_fonts();
            // macOS LastResort draws tofu boxes for every code point.
            let last_resort: Vec<_> = db
                .faces()
                .filter(|f| f.post_script_name == "LastResort")
                .map(|f| f.id)
                .collect();
            for id in last_resort {
                db.remove_face(id);
            }
            ensure_generic_families(&mut db);
            Arc::new(db)
        })
        .clone()
}
