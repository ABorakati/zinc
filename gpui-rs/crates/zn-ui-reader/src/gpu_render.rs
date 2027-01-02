//! GPU-accelerated PDF page renderer built on `vello 0.11` and `wgpu 30`, with automatic
//! seamless fallback to the CPU `vello_cpu` renderer.
//!
//! Architecture (ported from Darkline's `render-gpu`):
//! - [`GpuSceneSink`] & [`GpuPageScene`]: decoupled display-list recorder producing a retained
//!   `vello::Scene` with zero-copy `PixmapBytes` image blobs, premultiplied `Tint` application,
//!   and Darkline's non-isolated `Multiply` clip-peel trick so PDF highlights blend against the
//!   underlying page rather than an empty clip layer.
//! - [`render_scene_region_bgra`]: renders any `[region_x, region_y, region_w, region_h]`
//!   device-pixel region (typically a `512×512` tile or preview) using a lazily initialized
//!   headless `wgpu::Device` + `vello::Renderer`, persistent disk `PipelineCache`, dynamic
//!   `BumpAllocators` work-buffer sizing (`DEFAULT_SIZES` ~20 MiB -> `FLOOR` ~3 MiB, 1 GiB
//!   `MAX_WORK_BYTES`, 2 s `WATCHDOG`), and a pooled 256-byte-aligned `MAP_READ` staging buffer
//!   with straight-alpha `RGBA8` -> premultiplied `BGRA8` conversion and 0-byte solid-tile
//!   collapse.
//! - Returns `None` cleanly whenever GPU rendering is disabled, on `wasm32`, on unsupported/CPU
//!   adapters, when a scene was flagged via [`GpuSceneSink::mark_requires_cpu_fallback`], or if
//!   the page exceeds memory/watchdog budgets, letting the caller fall back seamlessly to CPU.

use std::sync::atomic::{AtomicBool, Ordering};

pub use hayro::kurbo::{Affine, BezPath, Rect, Shape, Stroke};
pub use hayro::vello_cpu::peniko;
pub use hayro::vello_cpu::{ImageSource, PaintType, Pixmap, Tint, TintMode};

/// Global runtime switch synced from `AppState::pdf_gpu_rendering` (`Settings > Reader`).
/// Defaults to `true` (GPU by default with automatic CPU fallback).
static PDF_GPU_ENABLED: AtomicBool = AtomicBool::new(true);

/// Returns whether hardware-accelerated PDF rendering is currently enabled.
pub fn is_pdf_gpu_enabled() -> bool {
    PDF_GPU_ENABLED.load(Ordering::Acquire)
}

/// Enable or disable hardware-accelerated PDF rendering.
pub fn set_pdf_gpu_enabled(enabled: bool) {
    PDF_GPU_ENABLED.store(enabled, Ordering::Release);
}

/// Whether this process may open the graphics card at all.
static GPU_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Let this process open the graphics card for PDF pages. Only the app and the benchmarks do.
///
/// It is opened on a thread of its own that nothing waits for. A short process, such as a test
/// that draws one page, can end in the middle of that, and Windows then sometimes ends it with a
/// graphics error instead of its own exit code.
pub fn allow_pdf_gpu() {
    GPU_ALLOWED.store(true, Ordering::Release);
}

/// Display-list sink that encodes PDF drawing commands into a GPU [`GpuPageScene`].
///
/// Decoupled from `hayro_render` so this module can be compiled and tested independently.
pub trait GpuSceneSink {
    fn set_transform(&mut self, t: Affine);
    fn set_fill_rule(&mut self, fill: peniko::Fill);
    fn set_paint(&mut self, paint: &PaintType);
    fn set_paint_transform(&mut self, t: Affine);
    fn set_stroke(&mut self, stroke: &Stroke);
    fn set_blend_mode(&mut self, blend: peniko::BlendMode);
    fn set_tint(&mut self, tint: Option<Tint>);
    fn reset_state(&mut self);
    fn fill_path(&mut self, path: &BezPath);
    fn stroke_path(&mut self, path: &BezPath);
    fn fill_rect(&mut self, rect: &Rect);
    fn push_clip_path(&mut self, path: &BezPath);
    fn push_clip_rect(&mut self, rect: &Rect);
    fn pop_clip(&mut self);
    fn push_layer(
        &mut self,
        clip: Option<&BezPath>,
        blend: Option<peniko::BlendMode>,
        opacity: Option<f32>,
    );
    fn pop_layer(&mut self);
    /// Called by the display list when it encounters a soft mask, filter effect, or stencil
    /// that classic `vello` GPU compute shaders cannot represent faithfully; marks the scene
    /// as requiring automatic CPU fallback!
    fn mark_requires_cpu_fallback(&mut self, reason: &'static str);
}

// ============================================================================
// Native (`wgpu 30` + `vello 0.11`) implementation
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::collections::HashMap;
    #[cfg(target_os = "macos")]
    use std::num::NonZeroUsize;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU8;
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use peniko::{BlendMode, Compose, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat, Mix};
    use vello::wgpu;
    use vello::{AaConfig, AaSupport, BumpAllocators, RenderParams, RendererOptions, Scene};

    /// How long a GPU frame or readback may take before the device is treated as stuck and
    /// rendering falls back cleanly to CPU.
    pub(super) const WATCHDOG: Duration = Duration::from_secs(2);

    /// Maximum GPU work-buffer memory a single frame may allocate (1 GiB).
    const MAX_WORK_BYTES: u64 = 1 << 30;

    /// Initial work-buffer sizes (~20 MiB): enough for typical text pages; dense maps grow up.
    const DEFAULT_SIZES: BumpAllocators = BumpAllocators {
        failed: 0,
        binning: 1 << 16,
        ptcl: 1 << 21,
        tile: 1 << 18,
        seg_counts: 1 << 18,
        segments: 1 << 18,
        blend: 0,
        lines: 1 << 18,
    };

    /// Trimmed work-buffer floor (~3 MiB) after a frame completes.
    const FLOOR: BumpAllocators = BumpAllocators {
        failed: 0,
        binning: 1 << 13,
        ptcl: 1 << 18,
        tile: 1 << 15,
        seg_counts: 1 << 15,
        segments: 1 << 15,
        blend: 0,
        lines: 1 << 15,
    };

    /// Fixed command-list words reserved per 16×16 tile (`PTCL_INITIAL_ALLOC` in vello shaders).
    const PTCL_INITIAL_ALLOC: u64 = 64;

    /// Maximum buffer-growth retries for a single heavy page.
    const RETRIES: usize = 12;

    /// Initial pooled target texture dimension (px).
    const INITIAL_TARGET_DIM: u32 = 512;

    /// Maximum single GPU region dimension (px).
    const MAX_TARGET_DIM: u32 = 2048;

    /// Disk cache header magic + format version.
    const CACHE_MAGIC: &[u8; 8] = b"ZNVLPC01";

    /// A `vello_cpu::Pixmap`'s bytes exposed as a `peniko::Blob` without copying.
    struct PixmapBytes(Arc<Pixmap>);

    impl AsRef<[u8]> for PixmapBytes {
        fn as_ref(&self) -> &[u8] {
            self.0.data_as_u8_slice()
        }
    }

    /// Deduplicates encoded images by pixmap pointer and tint so vello keeps one atlas entry
    /// per unique image blob across frames.
    #[derive(Default)]
    struct Images {
        map: HashMap<(usize, Option<(u32, [u8; 4])>), ImageData>,
        bytes: usize,
    }

    impl Images {
        fn get(&mut self, px: &Arc<Pixmap>, tint: Option<Tint>) -> ImageData {
            let tkey = tint.map(|t| (t.mode.as_u32(), t.color.to_rgba8().to_u8_array()));
            let key = (Arc::as_ptr(px) as usize, tkey);
            if let Some(existing) = self.map.get(&key) {
                return existing.clone();
            }
            let (w, h) = (px.width() as u32, px.height() as u32);
            let data = match tint {
                None => peniko::Blob::new(Arc::new(PixmapBytes(px.clone()))),
                Some(t) => {
                    self.bytes = self.bytes.saturating_add(px.data_as_u8_slice().len());
                    peniko::Blob::new(Arc::new(tinted_pixmap_bytes(px, t)))
                }
            };
            let image = ImageData {
                data,
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
                width: w,
                height: h,
            };
            self.map.insert(key, image.clone());
            image
        }
    }

    /// Classic `vello` has no per-image tint shader parameter; apply the tint on a copy
    /// using premultiplied RGBA8 arithmetic matching `vello_cpu`.
    fn tinted_pixmap_bytes(px: &Pixmap, t: Tint) -> Vec<u8> {
        let c = t.color.premultiply().to_rgba8().to_u8_array();
        let mut out = px.data_as_u8_slice().to_vec();
        for p in out.chunks_exact_mut(4) {
            match t.mode {
                TintMode::AlphaMask => {
                    let a = u32::from(p[3]);
                    for i in 0..4 {
                        p[i] = ((u32::from(c[i]) * a + 127) / 255) as u8;
                    }
                }
                TintMode::Multiply => {
                    for i in 0..4 {
                        p[i] = ((u32::from(p[i]) * u32::from(c[i]) + 127) / 255) as u8;
                    }
                }
            }
        }
        out
    }

    /// Tracks open layers in the scene: clips keep their fill rule, transform, and outline so
    /// non-isolated blended draws (such as PDF Multiply highlights) can peel and reopen them.
    enum Open {
        Clip(Fill, Affine, BezPath),
        /// `layers` of the scene belong to the group. The `peeled` clips around it are closed until it ends.
        Group { layers: usize, peeled: usize },
    }

    struct Encoder<'a> {
        scene: &'a mut Scene,
        images: &'a mut Images,
        bounds: Rect,
        default_ink: peniko::Color,
        transform: Affine,
        fill: Fill,
        paint: PaintType,
        brush: Option<peniko::Brush>,
        paint_transform: Affine,
        stroke: Stroke,
        blend: BlendMode,
        tint: Option<Tint>,
        open: Vec<Open>,
        dropped: usize,
        fallback_reason: Option<&'static str>,
    }

    impl<'a> Encoder<'a> {
        fn new(
            scene: &'a mut Scene,
            images: &'a mut Images,
            bounds: Rect,
            default_ink_rgba: [u8; 4],
        ) -> Self {
            let [r, g, b, a] = default_ink_rgba;
            let default_ink = peniko::Color::from_rgba8(r, g, b, a);
            Self {
                scene,
                images,
                bounds,
                default_ink,
                transform: Affine::IDENTITY,
                fill: Fill::NonZero,
                paint: PaintType::Solid(default_ink),
                brush: None,
                paint_transform: Affine::IDENTITY,
                stroke: Stroke::default(),
                blend: BlendMode::default(),
                tint: None,
                open: Vec::new(),
                dropped: 0,
                fallback_reason: None,
            }
        }

        fn brush(&mut self) -> Option<peniko::Brush> {
            if self.brush.is_none() {
                self.brush = match &self.paint {
                    PaintType::Solid(c) => Some(peniko::Brush::Solid(*c)),
                    PaintType::Gradient(g) => Some(peniko::Brush::Gradient(g.clone())),
                    PaintType::Image(img) => match &img.image {
                        ImageSource::Pixmap(px) => {
                            let image = self.images.get(px, self.tint);
                            Some(peniko::Brush::Image(ImageBrush {
                                image,
                                sampler: img.sampler,
                            }))
                        }
                        _ => None,
                    },
                };
            }
            self.brush.clone()
        }

        fn brush_transform(&self) -> Option<Affine> {
            (self.paint_transform != Affine::IDENTITY).then_some(self.paint_transform)
        }

        fn blended(&self) -> bool {
            self.blend.mix != Mix::Normal || self.blend.compose != Compose::SrcOver
        }

        fn draw(&mut self, shape: &impl Shape, stroke: bool) {
            let Some(brush) = self.brush() else {
                self.dropped = self.dropped.saturating_add(1);
                return;
            };
            let t = self.transform;
            let bt = self.brush_transform();
            if !self.blended() {
                self.paint_shape(shape, stroke, t, &brush, bt);
                return;
            }
            // Vello layers (including clip layers) are isolated: a blended draw inside a clip
            // would blend against an empty clip layer instead of the page underneath (causing
            // PDF Multiply highlights to render as opaque fills over text). Peel contiguous
            // top clip layers, open the blended layer clipped by the outermost of them, replay
            // the remaining clips inside it, draw, then restore the peeled clips.
            let clips = self.peel_clips();
            match clips.first() {
                Some((f, ct, p)) => self.scene.push_layer(*f, self.blend, 1.0, *ct, p),
                None => {
                    let clip = shape.bounding_box();
                    let clip = if stroke {
                        clip.inflate(
                            self.stroke.width * 2.0 + 1.0,
                            self.stroke.width * 2.0 + 1.0,
                        )
                    } else {
                        clip
                    };
                    self.scene
                        .push_layer(Fill::NonZero, self.blend, 1.0, t, &clip);
                }
            }
            for (f, ct, p) in clips.iter().skip(1) {
                self.scene.push_clip_layer(*f, *ct, p);
            }
            self.paint_shape(shape, stroke, t, &brush, bt);
            for _ in 0..clips.len().max(1) {
                self.scene.pop_layer();
            }
            self.reopen_clips(&clips);
        }

        /// The clips that are open directly around the next draw, the outermost first.
        fn clips_around(&self, count: usize) -> Vec<(Fill, Affine, BezPath)> {
            self.open[self.open.len() - count..]
                .iter()
                .filter_map(|o| match o {
                    Open::Clip(f, ct, p) => Some((*f, *ct, p.clone())),
                    Open::Group { .. } => None,
                })
                .collect()
        }

        fn peel_clips(&mut self) -> Vec<(Fill, Affine, BezPath)> {
            let n = self.open.iter().rev().take_while(|o| matches!(o, Open::Clip(..))).count();
            for _ in 0..n {
                self.scene.pop_layer();
            }
            self.clips_around(n)
        }

        fn reopen_clips(&mut self, clips: &[(Fill, Affine, BezPath)]) {
            for (f, ct, p) in clips {
                self.scene.push_clip_layer(*f, *ct, p);
            }
        }

        fn paint_shape(
            &mut self,
            shape: &impl Shape,
            stroke: bool,
            t: Affine,
            brush: &peniko::Brush,
            bt: Option<Affine>,
        ) {
            if stroke {
                self.scene.stroke(&self.stroke, t, brush, bt, shape);
            } else {
                self.scene.fill(self.fill, t, brush, bt, shape);
            }
        }

        fn close_remaining_layers(&mut self) {
            while !self.open.is_empty() {
                GpuSceneSink::pop_layer(self);
            }
        }
    }

    impl GpuSceneSink for Encoder<'_> {
        fn set_transform(&mut self, t: Affine) {
            self.transform = t;
        }

        fn set_fill_rule(&mut self, fill: Fill) {
            self.fill = fill;
        }

        fn set_paint(&mut self, paint: &PaintType) {
            self.paint = paint.clone();
            self.brush = None;
        }

        fn set_paint_transform(&mut self, t: Affine) {
            self.paint_transform = t;
        }

        fn set_stroke(&mut self, stroke: &Stroke) {
            self.stroke = stroke.clone();
        }

        fn set_blend_mode(&mut self, blend: BlendMode) {
            self.blend = blend;
        }

        fn set_tint(&mut self, tint: Option<Tint>) {
            if self.tint != tint {
                self.tint = tint;
                self.brush = None;
            }
        }

        fn reset_state(&mut self) {
            self.transform = Affine::IDENTITY;
            self.fill = Fill::NonZero;
            self.paint = PaintType::Solid(self.default_ink);
            self.brush = None;
            self.paint_transform = Affine::IDENTITY;
            self.stroke = Stroke::default();
            self.blend = BlendMode::default();
            self.tint = None;
        }

        fn fill_path(&mut self, path: &BezPath) {
            self.draw(path, false);
        }

        fn stroke_path(&mut self, path: &BezPath) {
            self.draw(path, true);
        }

        fn fill_rect(&mut self, rect: &Rect) {
            self.draw(rect, false);
        }

        fn push_clip_path(&mut self, path: &BezPath) {
            let t = self.transform;
            self.scene.push_clip_layer(self.fill, t, path);
            self.open.push(Open::Clip(self.fill, t, path.clone()));
        }

        fn push_clip_rect(&mut self, rect: &Rect) {
            let t = self.transform;
            self.scene.push_clip_layer(Fill::NonZero, t, rect);
            self.open
                .push(Open::Clip(Fill::NonZero, t, rect.to_path(0.01)));
        }

        fn pop_clip(&mut self) {
            if self.open.pop().is_some() {
                self.scene.pop_layer();
            }
        }

        fn push_layer(
            &mut self,
            clip: Option<&BezPath>,
            blend: Option<BlendMode>,
            opacity: Option<f32>,
        ) {
            let blend = blend.unwrap_or_default();
            let alpha = opacity.unwrap_or(1.0);
            // As in `draw`: inside a clip, a group with a blend mode would be mixed with an empty layer.
            let mut clips = if blend == BlendMode::default() { Vec::new() } else { self.peel_clips() };
            let peeled = clips.len();
            clips.extend(clip.map(|c| (self.fill, self.transform, c.clone())));
            match clips.first() {
                Some((f, ct, p)) => self.scene.push_layer(*f, blend, alpha, *ct, p),
                None => self.scene.push_layer(Fill::NonZero, blend, alpha, Affine::IDENTITY, &self.bounds),
            }
            let mut layers = 1;
            if clips.len() > 1 {
                self.reopen_clips(&clips[1..]);
                // What is blended inside the group must not be mixed with the empty layer of one of these clips.
                self.scene.push_layer(Fill::NonZero, BlendMode::default(), 1.0, Affine::IDENTITY, &self.bounds);
                layers = clips.len() + 1;
            }
            self.open.push(Open::Group { layers, peeled });
        }

        fn pop_layer(&mut self) {
            let (layers, peeled) = match self.open.pop() {
                Some(Open::Group { layers, peeled }) => (layers, peeled),
                Some(Open::Clip(..)) => (1, 0),
                None => return,
            };
            for _ in 0..layers {
                self.scene.pop_layer();
            }
            let clips = self.clips_around(peeled);
            self.reopen_clips(&clips);
        }

        fn mark_requires_cpu_fallback(&mut self, reason: &'static str) {
            self.fallback_reason.get_or_insert(reason);
        }
    }

    fn scene_bytes(scene: &Scene) -> usize {
        let e = scene.encoding();
        e.path_tags.len()
            + e.path_data.len() * 4
            + e.draw_tags.len() * 4
            + e.draw_data.len() * 4
            + e.transforms.len() * 24
            + e.styles.len() * 8
    }

    /// A PDF page recorded once into a retained `vello::Scene` for GPU rasterization.
    pub struct GpuPageScene {
        scene: Scene,
        page_w_pt: f32,
        page_h_pt: f32,
        recorded_scale: f32,
        paper_rgba: [u8; 4],
        fallback: Option<&'static str>,
        bytes: usize,
        dropped: usize,
    }

    impl GpuPageScene {
        /// Build a retained GPU page scene by invoking `record_fn` with a [`GpuSceneSink`].
        pub fn build(
            page_w_pt: f32,
            page_h_pt: f32,
            recorded_scale: f32,
            paper_rgba: [u8; 4],
            default_ink_rgba: [u8; 4],
            record_fn: impl FnOnce(&mut dyn GpuSceneSink),
        ) -> Self {
            if !page_w_pt.is_finite()
                || !page_h_pt.is_finite()
                || page_w_pt <= 0.0
                || page_h_pt <= 0.0
                || !recorded_scale.is_finite()
                || recorded_scale <= 0.0
            {
                return Self {
                    scene: Scene::new(),
                    page_w_pt: 0.0,
                    page_h_pt: 0.0,
                    recorded_scale: 1.0,
                    paper_rgba,
                    fallback: Some("invalid page dimensions or scale"),
                    bytes: 0,
                    dropped: 0,
                };
            }

            let bounds = Rect::new(
                0.0,
                0.0,
                f64::from(page_w_pt) * f64::from(recorded_scale),
                f64::from(page_h_pt) * f64::from(recorded_scale),
            );
            let mut scene = Scene::new();
            let mut images = Images::default();
            let mut enc = Encoder::new(&mut scene, &mut images, bounds, default_ink_rgba);
            record_fn(&mut enc);
            enc.close_remaining_layers();
            let dropped = enc.dropped;
            let fallback = enc.fallback_reason;
            let bytes = scene_bytes(&scene).saturating_add(images.bytes);
            Self {
                scene,
                page_w_pt,
                page_h_pt,
                recorded_scale,
                paper_rgba,
                fallback,
                bytes,
                dropped,
            }
        }

        /// Returns the reason this scene must be rasterized on CPU, if any.
        pub fn fallback_reason(&self) -> Option<&'static str> {
            if let Some(reason) = self.fallback {
                return Some(reason);
            }
            if self.dropped > 0 {
                return Some("unsupported draw operation for GPU renderer");
            }
            None
        }

        /// Approximate CPU memory usage of the encoded scene and any tinted image copies.
        pub fn approx_bytes(&self) -> usize {
            self.bytes
        }

        /// Number of encoded path segments (drives dynamic GPU work-buffer sizing).
        pub fn segment_count(&self) -> u32 {
            self.scene.encoding().n_path_segments
        }
    }

    /// Minimal std-only future blocker (avoids pulling in `pollster`).
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        struct FlagWaker {
            ready: Mutex<bool>,
            cv: Condvar,
        }

        impl std::task::Wake for FlagWaker {
            fn wake(self: Arc<Self>) {
                let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
                *ready = true;
                self.cv.notify_all();
            }

            fn wake_by_ref(self: &Arc<Self>) {
                let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
                *ready = true;
                self.cv.notify_all();
            }
        }

        let flag = Arc::new(FlagWaker {
            ready: Mutex::new(false),
            cv: Condvar::new(),
        });
        let waker = std::task::Waker::from(Arc::clone(&flag));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
            let mut ready = flag.ready.lock().unwrap_or_else(|e| e.into_inner());
            while !*ready {
                ready = flag.cv.wait(ready).unwrap_or_else(|e| e.into_inner());
            }
            *ready = false;
        }
    }

    fn pipeline_cache_path() -> PathBuf {
        std::env::temp_dir().join("zinc-vello-pipeline.cache")
    }

    fn pipeline_cache_header(info: &wgpu::AdapterInfo) -> Vec<u8> {
        let version = env!("CARGO_PKG_VERSION").as_bytes();
        let mut header = Vec::with_capacity(CACHE_MAGIC.len() + 4 + 4 + 1 + 4 + version.len());
        header.extend_from_slice(CACHE_MAGIC);
        header.extend_from_slice(&info.vendor.to_le_bytes());
        header.extend_from_slice(&info.device.to_le_bytes());
        header.push(info.backend as u8);
        header.extend_from_slice(&(version.len() as u32).to_le_bytes());
        header.extend_from_slice(version);
        header
    }

    fn load_pipeline_cache_bytes(info: &wgpu::AdapterInfo) -> Option<Vec<u8>> {
        let raw = std::fs::read(pipeline_cache_path()).ok()?;
        let header = pipeline_cache_header(info);
        if raw.len() <= header.len() || &raw[..header.len()] != header.as_slice() {
            return None;
        }
        Some(raw[header.len()..].to_vec())
    }

    fn save_pipeline_cache_bytes(info: &wgpu::AdapterInfo, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let path = pipeline_cache_path();
        let tmp = path.with_file_name(format!("zinc-vello-pipeline.{}.tmp", std::process::id()));
        let header = pipeline_cache_header(info);
        let mut payload = Vec::with_capacity(header.len() + data.len());
        payload.extend_from_slice(&header);
        payload.extend_from_slice(data);
        if std::fs::write(&tmp, &payload).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// Convert straight-alpha `RGBA8` (from `vello`'s `fine.wgsl`) to premultiplied `BGRA8`
    /// expected by GPUI `RenderImage`.
    #[inline]
    pub(super) fn rgba_to_premul_bgra([r, g, b, a]: [u8; 4]) -> [u8; 4] {
        match a {
            255 => [b, g, r, 255],
            0 => [0, 0, 0, 0],
            a => {
                let alpha = u32::from(a);
                let rp = ((u32::from(r) * alpha + 127) / 255) as u8;
                let gp = ((u32::from(g) * alpha + 127) / 255) as u8;
                let bp = ((u32::from(b) * alpha + 127) / 255) as u8;
                [bp, gp, rp, a]
            }
        }
    }

    /// Take the pixels out of a mapped GPU buffer: rows of `row_bytes`, each starting at a multiple
    /// of `padded_row`.
    ///
    /// Copy each whole row before looking at its pixels. The processor may not cache this memory
    /// (on Intel graphics without a shared cache it does not), and then reading it byte by byte
    /// takes over ten times as long.
    pub(super) fn rgba_rows_to_premul_bgra(
        mapped: &[u8],
        padded_row: usize,
        row_bytes: usize,
    ) -> Vec<u8> {
        let rows = mapped.len().div_ceil(padded_row);
        let mut out = Vec::with_capacity(rows * row_bytes);
        for row in mapped.chunks(padded_row) {
            let start = out.len();
            out.extend_from_slice(&row[..row_bytes]);
            for px in out[start..].chunks_exact_mut(4) {
                let bgra = rgba_to_premul_bgra([px[0], px[1], px[2], px[3]]);
                px.copy_from_slice(&bgra);
            }
        }
        out
    }

    fn zero_bumps() -> BumpAllocators {
        BumpAllocators {
            lines: 0,
            binning: 0,
            tile: 0,
            seg_counts: 0,
            segments: 0,
            ptcl: 0,
            ..DEFAULT_SIZES
        }
    }

    struct GpuContext {
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_summary: String,
        vello: vello::Renderer,
        frame: Scene,
        sizes: BumpAllocators,
        max_elems: u32,
        quiet_frames: u32,
        peak: BumpAllocators,
        ptcl_fixed: u64,
        submitted: Option<Instant>,
        over: bool,
        stalled: bool,
        target: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
        staging: Option<(u64, wgpu::Buffer)>,
    }

    impl GpuContext {
        fn init() -> Option<Self> {
            let setup = zn_gpu_lock::hold();
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.flags = wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL.with_env();
            let instance = wgpu::Instance::new(desc);
            let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                apply_limit_buckets: false,
            }))
            .ok()?;
            let info = adapter.get_info();
            if info.backend == wgpu::Backend::Noop || info.device_type == wgpu::DeviceType::Cpu {
                log::info!(
                    "gpu_render: skipping non-hardware wgpu adapter '{}' ({:?}); using CPU renderer",
                    info.name,
                    info.backend
                );
                return None;
            }
            let adapter_summary = format!("{} ({:?})", info.name, info.backend);
            let supports_cache = adapter.features().contains(wgpu::Features::PIPELINE_CACHE);
            let required_features = if supports_cache {
                wgpu::Features::PIPELINE_CACHE
            } else {
                wgpu::Features::empty()
            };
            let mut required_limits = wgpu::Limits::default();
            let adapter_limits = adapter.limits();
            required_limits.max_storage_buffer_binding_size = required_limits
                .max_storage_buffer_binding_size
                .max(adapter_limits.max_storage_buffer_binding_size.min(256 * 1024 * 1024));

            let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("zinc-pdf-gpu"),
                required_features,
                required_limits,
                // The default reserves blocks of 128 MB on the card and 64 MB in main memory. A page needs a few MB.
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            }))
            .ok()?;
            drop(setup);

            let cached_bytes = supports_cache
                .then(|| load_pipeline_cache_bytes(&info))
                .flatten();
            let had_cache = cached_bytes.is_some();
            let pipeline_cache = if supports_cache {
                // SAFETY: `cached_bytes` originates from a previous `PipelineCache::get_data`
                // call on this exact adapter/backend/crate version (verified via header), or is
                // `None`. `fallback: true` guarantees wgpu ignores invalid or stale cache blobs.
                Some(unsafe {
                    device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                        label: Some("zinc-vello-pipeline-cache"),
                        data: cached_bytes.as_deref(),
                        fallback: true,
                    })
                })
            } else {
                None
            };

            let vello = match vello::Renderer::new(
                &device,
                RendererOptions {
                    antialiasing_support: AaSupport::area_only(),
                    #[cfg(target_os = "macos")]
                    num_init_threads: NonZeroUsize::new(1),
                    #[cfg(not(target_os = "macos"))]
                    num_init_threads: None,
                    pipeline_cache: pipeline_cache.clone(),
                    ..Default::default()
                },
            ) {
                Ok(r) => r,
                Err(err) => {
                    log::warn!(
                        "gpu_render: failed to initialize vello renderer on {}: {err}",
                        adapter_summary
                    );
                    return None;
                }
            };

            if !had_cache
                && let Some(cache) = pipeline_cache.as_ref()
                && let Some(data) = cache.get_data()
            {
                save_pipeline_cache_bytes(&info, &data);
            }

            // Largest element is 24 bytes (a line); keep every buffer inside one binding.
            let max_elems = (device.limits().max_storage_buffer_binding_size / 24).min(1 << 28) as u32;
            log::info!("gpu_render: initialized vello GPU renderer on {adapter_summary}");
            Some(Self {
                device,
                queue,
                adapter_summary,
                vello,
                frame: Scene::new(),
                sizes: DEFAULT_SIZES,
                max_elems,
                quiet_frames: 0,
                peak: zero_bumps(),
                ptcl_fixed: 0,
                submitted: None,
                over: false,
                stalled: false,
                target: None,
                staging: None,
            })
        }

        fn work_bytes(&self) -> u64 {
            let s = &self.sizes;
            u64::from(s.lines) * 24
                + u64::from(s.binning) * 4
                + u64::from(s.tile) * 8
                + u64::from(s.seg_counts) * 8
                + u64::from(s.segments) * 24
                + u64::from(s.ptcl) * 4
                + self.ptcl_fixed * 4
        }

        fn presize(&mut self, segments: u64) {
            let before = self.sizes;
            let max = u64::from(self.max_elems);
            let s = &mut self.sizes;
            for (size, k) in [
                (&mut s.lines, 3.0),
                (&mut s.tile, 10.0),
                (&mut s.seg_counts, 1.5),
                (&mut s.segments, 1.5),
                (&mut s.ptcl, 1.5),
                (&mut s.binning, 0.15),
            ] {
                *size = ((segments as f64 * k) as u64)
                    .max(u64::from(*size))
                    .min(max) as u32;
            }
            if self.work_bytes() > MAX_WORK_BYTES {
                self.sizes = before;
            }
        }

        fn account(&mut self, used: BumpAllocators) -> bool {
            let before_growth = self.sizes;
            let max = self.max_elems;
            let fit = used.failed == 0;
            let s = &mut self.sizes;
            let pairs = [
                (&mut s.lines, used.lines),
                (&mut s.binning, used.binning),
                (&mut s.tile, used.tile),
                (&mut s.seg_counts, used.seg_counts),
                (&mut s.segments, used.segments),
                (&mut s.ptcl, used.ptcl),
            ];
            if !fit {
                let ratio = pairs
                    .iter()
                    .map(|(size, u)| *u as f64 / (**size).max(1) as f64)
                    .fold(1.0_f64, f64::max)
                    .clamp(2.0, 4.0);
                let lines = used.lines as f64;
                for (size, u) in pairs {
                    let want = if u64::from(u) * 4 >= u64::from(*size) * 3 {
                        u as f64 * 1.5
                    } else if u == 0 {
                        *size as f64 * ratio
                    } else {
                        *size as f64
                    };
                    *size = (want as u64).max(u64::from(*size)).min(u64::from(max)) as u32;
                }
                let at_least = |size: &mut u32, k: f64, stage_used: u32| {
                    if stage_used == 0 && lines > 0.0 {
                        *size = ((lines * k) as u64)
                            .max(u64::from(*size))
                            .min(u64::from(max)) as u32;
                    }
                };
                at_least(&mut s.tile, 2.5, used.tile);
                at_least(&mut s.seg_counts, 0.6, used.seg_counts);
                at_least(&mut s.segments, 0.6, used.segments);
                at_least(&mut s.ptcl, 1.0, used.ptcl);
                at_least(&mut s.binning, 0.05, used.binning);
                // Vello writes segments where path counting reserved seg_counts without a bounds
                // check of its own; keep segments >= seg_counts.
                s.segments = s.segments.max(s.seg_counts);
                self.quiet_frames = 0;
                if self.work_bytes() > MAX_WORK_BYTES {
                    self.over = true;
                    self.sizes = before_growth;
                }
            } else {
                let p = &mut self.peak;
                for (peak, u) in [
                    (&mut p.lines, used.lines),
                    (&mut p.binning, used.binning),
                    (&mut p.tile, used.tile),
                    (&mut p.seg_counts, used.seg_counts),
                    (&mut p.segments, used.segments),
                    (&mut p.ptcl, used.ptcl),
                ] {
                    *peak = (*peak).max(u);
                }
                let min_floor = FLOOR.lines.min(FLOOR.ptcl);
                let roomy = pairs
                    .iter()
                    .any(|(size, u)| u64::from(*u) * 2 < u64::from(**size) && **size > min_floor);
                self.quiet_frames = if roomy { self.quiet_frames + 1 } else { 0 };
                if self.quiet_frames >= 60 {
                    let p = self.peak;
                    let s = &mut self.sizes;
                    for (size, peak, floor) in [
                        (&mut s.lines, p.lines, FLOOR.lines),
                        (&mut s.binning, p.binning, FLOOR.binning),
                        (&mut s.tile, p.tile, FLOOR.tile),
                        (&mut s.seg_counts, p.seg_counts, FLOOR.seg_counts),
                        (&mut s.segments, p.segments, FLOOR.segments),
                        (&mut s.ptcl, p.ptcl, FLOOR.ptcl),
                    ] {
                        let target = (u64::from(peak) * 2).min(u64::from(u32::MAX)) as u32;
                        *size = target.max(floor).min(*size);
                    }
                    self.sizes.segments = self.sizes.segments.max(self.sizes.seg_counts);
                    self.peak = zero_bumps();
                    self.quiet_frames = 0;
                }
            }
            fit
        }

        fn trim_to(&mut self, used: BumpAllocators) {
            let before = self.sizes;
            let s = &mut self.sizes;
            for (size, u, floor) in [
                (&mut s.lines, used.lines, FLOOR.lines),
                (&mut s.binning, used.binning, FLOOR.binning),
                (&mut s.tile, used.tile, FLOOR.tile),
                (&mut s.seg_counts, used.seg_counts, FLOOR.seg_counts),
                (&mut s.segments, used.segments, FLOOR.segments),
                (&mut s.ptcl, used.ptcl, FLOOR.ptcl),
            ] {
                let target = (u64::from(u) * 2).min(u64::from(u32::MAX)) as u32;
                *size = target.max(floor).min(*size);
            }
            let ptcl_target = (u64::from(used.ptcl) * 3).min(u64::from(u32::MAX)) as u32;
            s.ptcl = ptcl_target.max(FLOOR.ptcl).min(before.ptcl).max(s.ptcl);
            s.segments = s.segments.max(s.seg_counts);
            let key = |b: &BumpAllocators| {
                [b.lines, b.binning, b.tile, b.seg_counts, b.segments, b.ptcl]
            };
            if key(&self.sizes) != key(&before) {
                self.vello.free_pooled_buffers();
            }
        }

        fn ensure_target(&mut self, req_w: u32, req_h: u32) -> &(u32, u32, wgpu::Texture, wgpu::TextureView) {
            let needs_realloc = self
                .target
                .as_ref()
                .is_none_or(|(w, h, _, _)| *w < req_w || *h < req_h);
            if needs_realloc {
                let cur_w = self.target.as_ref().map_or(INITIAL_TARGET_DIM, |(w, _, _, _)| *w);
                let cur_h = self.target.as_ref().map_or(INITIAL_TARGET_DIM, |(_, h, _, _)| *h);
                let w = req_w
                    .max(cur_w)
                    .next_power_of_two()
                    .clamp(INITIAL_TARGET_DIM, MAX_TARGET_DIM);
                let h = req_h
                    .max(cur_h)
                    .next_power_of_two()
                    .clamp(INITIAL_TARGET_DIM, MAX_TARGET_DIM);
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("zinc-pdf-gpu-target"),
                    size: wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                self.target = Some((w, h, texture, view));
            }
            self.target.as_ref().expect("target allocated")
        }

        fn ensure_staging(&mut self, needed: u64) -> &wgpu::Buffer {
            let needs_realloc = self.staging.as_ref().is_none_or(|(cap, _)| *cap < needed);
            if needs_realloc {
                let min_cap = u64::from(INITIAL_TARGET_DIM) * u64::from(INITIAL_TARGET_DIM) * 4;
                let max_padded_row = (u64::from(MAX_TARGET_DIM) * 4)
                    .next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));
                let max_cap = max_padded_row * u64::from(MAX_TARGET_DIM);
                let cap = needed
                    .clamp(min_cap, max_cap)
                    .next_power_of_two()
                    .min(max_cap);
                let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("zinc-pdf-gpu-staging"),
                    size: cap,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.staging = Some((cap, buf));
            }
            &self.staging.as_ref().expect("staging allocated").1
        }

        fn render_region(
            &mut self,
            scene: &GpuPageScene,
            target_scale: f32,
            region_x: u32,
            region_y: u32,
            region_w: u32,
            region_h: u32,
        ) -> Option<(Vec<u8>, Option<[u8; 4]>)> {
            if self.stalled || self.submitted.is_some_and(|t| t.elapsed() > WATCHDOG) {
                self.stalled = true;
                return None;
            }
            if region_w == 0
                || region_h == 0
                || region_w > MAX_TARGET_DIM
                || region_h > MAX_TARGET_DIM
                || !target_scale.is_finite()
                || target_scale <= 0.0
                || !scene.recorded_scale.is_finite()
                || scene.recorded_scale <= 0.0
            {
                return None;
            }

            let page_w_px = f64::from(scene.page_w_pt) * f64::from(target_scale);
            let page_h_px = f64::from(scene.page_h_pt) * f64::from(target_scale);
            if !page_w_px.is_finite() || !page_h_px.is_finite() || page_w_px <= 0.0 || page_h_px <= 0.0
            {
                return None;
            }

            let [pr, pg, pb, pa] = scene.paper_rgba;
            let paper_color = peniko::Color::from_rgba8(pr, pg, pb, pa);
            let target_rect = Rect::new(0.0, 0.0, f64::from(region_w), f64::from(region_h));
            let page_rect = Rect::new(
                -f64::from(region_x),
                -f64::from(region_y),
                page_w_px - f64::from(region_x),
                page_h_px - f64::from(region_y),
            );
            let visible = target_rect.intersect(page_rect);
            if visible.width() <= 0.0 || visible.height() <= 0.0 {
                return Some((Vec::new(), Some(rgba_to_premul_bgra(scene.paper_rgba))));
            }

            let scale_ratio = f64::from(target_scale) / f64::from(scene.recorded_scale);
            let scene_transform = Affine::translate((-f64::from(region_x), -f64::from(region_y)))
                * Affine::scale(scale_ratio);

            // Build the region frame: draw paper outside the isolated page group so Screen and
            // Multiply blends composite against the page rather than adding paper twice.
            self.frame.reset();
            let paper_brush = peniko::Brush::Solid(paper_color);
            self.frame
                .fill(Fill::NonZero, Affine::IDENTITY, &paper_brush, None, &visible);
            self.frame.push_layer(
                Fill::NonZero,
                BlendMode::default(),
                1.0,
                Affine::IDENTITY,
                &visible,
            );
            self.frame.append(&scene.scene, Some(scene_transform));
            self.frame.pop_layer();

            self.ensure_target(region_w, region_h);
            let params = RenderParams {
                base_color: paper_color,
                width: region_w,
                height: region_h,
                antialiasing_method: AaConfig::Area,
            };
            let tiles = u64::from(region_w.div_ceil(16)) * u64::from(region_h.div_ceil(16));
            self.presize(u64::from(scene.segment_count()));

            let mut complete = false;
            for _ in 0..RETRIES {
                if self.over {
                    self.over = false;
                    return None;
                }
                let ptcl = (tiles * PTCL_INITIAL_ALLOC + u64::from(self.sizes.ptcl))
                    .min(u64::from(self.max_elems) * 6) as u32;
                let sizes = BumpAllocators { ptcl, ..self.sizes };
                self.ptcl_fixed = tiles * PTCL_INITIAL_ALLOC;
                if self.submitted.is_none() {
                    self.submitted = Some(Instant::now());
                }

                let view = &self.target.as_ref().expect("target allocated").3;
                if let Err(err) = self.vello.render_to_texture_sized(
                    &self.device,
                    &self.queue,
                    &self.frame,
                    view,
                    &params,
                    &sizes,
                ) {
                    log::warn!("gpu_render: render_to_texture_sized failed: {err}");
                    self.submitted = None;
                    return None;
                }

                let Some(used) = self.vello.bump_usage(&self.device, Some(WATCHDOG)) else {
                    log::warn!("gpu_render: GPU frame timed out after {WATCHDOG:?}; using CPU");
                    self.stalled = true;
                    return None;
                };
                self.submitted = None;

                if !self.account(used) {
                    if self.over {
                        self.over = false;
                        return None;
                    }
                    continue;
                }
                self.trim_to(used);
                complete = true;
                break;
            }
            if !complete {
                return None;
            }

            let unpadded_row = region_w as usize * 4;
            let padded_row =
                unpadded_row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
            let read_bytes = (padded_row * region_h as usize) as u64;
            self.ensure_staging(read_bytes);

            let mut encoder =
                self.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("zinc-pdf-gpu-readback"),
                    });
            {
                let texture = &self.target.as_ref().expect("target allocated").2;
                let staging = &self.staging.as_ref().expect("staging allocated").1;
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: staging,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(padded_row as u32),
                            rows_per_image: Some(region_h),
                        },
                    },
                    wgpu::Extent3d {
                        width: region_w,
                        height: region_h,
                        depth_or_array_layers: 1,
                    },
                );
            }
            let sub = self.queue.submit(std::iter::once(encoder.finish()));

            // 0 = pending, 1 = mapped ok, 2 = map error
            let map_state = Arc::new(AtomicU8::new(0));
            let map_flag = Arc::clone(&map_state);
            self.staging
                .as_ref()
                .expect("staging allocated")
                .1
                .slice(..read_bytes)
                .map_async(wgpu::MapMode::Read, move |res| {
                    map_flag.store(if res.is_ok() { 1 } else { 2 }, Ordering::Release);
                });

            let poll_res = self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: Some(WATCHDOG),
            });
            let status = map_state.load(Ordering::Acquire);
            if poll_res.is_err() || status != 1 {
                if status == 0 {
                    log::warn!("gpu_render: staging readback timed out after {WATCHDOG:?}; using CPU");
                    self.stalled = true;
                } else if let Err(err) = &poll_res {
                    log::warn!("gpu_render: staging readback poll failed: {err}; using CPU");
                } else {
                    log::warn!("gpu_render: staging buffer map failed; using CPU");
                }
                // Drop the staging buffer so it is never left mapped or with a pending map
                // callback for the next call.
                self.staging = None;
                return None;
            }

            let staging = &self.staging.as_ref().expect("staging allocated").1;
            let mapped = match staging.slice(..read_bytes).get_mapped_range() {
                Ok(view) => view,
                Err(err) => {
                    log::warn!("gpu_render: get_mapped_range failed: {err}");
                    staging.unmap();
                    return None;
                }
            };
            let out = rgba_rows_to_premul_bgra(&mapped, padded_row, unpadded_row);
            drop(mapped);
            staging.unmap();

            if let Some(solid) = crate::tile_cache::detect_solid_bgra(&out) {
                return Some((Vec::new(), Some(solid)));
            }
            Some((out, None))
        }
    }

    static GPU_ENGINE: OnceLock<Mutex<Option<GpuContext>>> = OnceLock::new();
    static GPU_PREWARM_STARTED: AtomicBool = AtomicBool::new(false);
    static GPU_READY: AtomicBool = AtomicBool::new(false);

    /// Spawn a background thread to initialize `wgpu` + `vello::Renderer` and compile WGSL
    /// compute pipelines (with persistent disk `PipelineCache`) off the UI and page-render paths.
    ///
    /// Safe to call multiple times from any thread; does nothing if GPU rendering is disabled,
    /// before [`allow_pdf_gpu`](super::allow_pdf_gpu),
    /// on headless Linux without `DISPLAY`/`WAYLAND_DISPLAY`, or if initialization has already
    /// started.
    pub fn prewarm_pdf_gpu_renderer() {
        if !super::GPU_ALLOWED.load(Ordering::Acquire)
            || !is_pdf_gpu_enabled()
            || GPU_ENGINE.get().is_some()
        {
            return;
        }
        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty())
            && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty())
        {
            return;
        }
        if GPU_PREWARM_STARTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("zn-pdf-gpu-warm".into())
            .spawn(|| {
                let _ = GPU_ENGINE.get_or_init(|| {
                    let ctx = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        GpuContext::init,
                    ))
                    .ok()
                    .flatten();
                    if ctx.is_some() {
                        GPU_READY.store(true, Ordering::Release);
                    }
                    Mutex::new(ctx)
                });
            });
        if spawned.is_err() {
            GPU_PREWARM_STARTED.store(false, Ordering::Release);
        }
    }

    /// Returns `true` when GPU rendering is enabled and the background `wgpu` + `vello::Renderer`
    /// initialization succeeded. Lock-free and never blocks.
    pub fn is_pdf_gpu_ready() -> bool {
        is_pdf_gpu_enabled() && GPU_READY.load(Ordering::Acquire)
    }

    /// Render a `[region_x, region_y, region_w, region_h]` device-pixel region of `scene` at
    /// `target_scale` on the GPU into GPUI premultiplied BGRA8 pixels `(bgra, solid_bgra)`.
    ///
    /// Non-blocking: if the GPU renderer has not finished initializing in the background (or is
    /// currently busy rendering on another worker thread), triggers [`prewarm_pdf_gpu_renderer`]
    /// and immediately returns `None` so the caller falls back cleanly to CPU `vello_cpu`.
    ///
    /// Returns `None` whenever:
    /// - [`is_pdf_gpu_enabled`] is `false`,
    /// - target is `wasm32`,
    /// - GPU initialization is still in progress or another render holds the device lock,
    /// - `scene.fallback_reason().is_some()`,
    /// - no compute-capable `wgpu` hardware adapter is available, or
    /// - the page exceeds `MAX_WORK_BYTES` (1 GiB) or `WATCHDOG` (2 s),
    /// allowing the caller to fall back cleanly to `hayro_render` (`vello_cpu` SIMD).
    pub fn render_scene_region_bgra(
        scene: &GpuPageScene,
        target_scale: f32,
        region_x: u32,
        region_y: u32,
        region_w: u32,
        region_h: u32,
    ) -> Option<(Vec<u8>, Option<[u8; 4]>)> {
        if !is_pdf_gpu_enabled() || scene.fallback_reason().is_some() {
            return None;
        }
        let Some(lock) = GPU_ENGINE.get() else {
            prewarm_pdf_gpu_renderer();
            return None;
        };
        let Ok(mut guard) = lock.try_lock() else {
            return None;
        };
        let ctx = guard.as_mut()?;
        ctx.render_region(scene, target_scale, region_x, region_y, region_w, region_h)
    }

    /// Returns a human-readable summary of the initialized GPU adapter (for example
    /// `"NVIDIA GeForce RTX 4080 (Dx12)"`), or `None` when disabled, still initializing, or
    /// using CPU fallback. Non-blocking.
    pub fn gpu_adapter_summary() -> Option<String> {
        if !is_pdf_gpu_enabled() {
            return None;
        }
        let lock = GPU_ENGINE.get()?;
        let guard = lock.try_lock().ok()?;
        let ctx = guard.as_ref()?;
        (!ctx.stalled).then(|| ctx.adapter_summary.clone())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The layers of the scene in their order: `c` a clip, `n` a normal one, `m` a multiplied one, `.` the end of one.
        fn layers(record: impl FnOnce(&mut dyn GpuSceneSink)) -> String {
            let scene = GpuPageScene::build(64.0, 64.0, 1.0, [255; 4], [0, 0, 0, 255], record).scene;
            let (encoding, mut at) = (scene.encoding(), 0);
            let mut layers = String::new();
            for tag in &encoding.draw_tags {
                match tag.0 {
                    0x49 => layers.push(match encoding.draw_data[at] {
                        0x8003 => 'c',
                        0x0003 => 'n',
                        0x0103 => 'm',
                        other => panic!("blend mode {other:#x}"),
                    }),
                    0x21 => layers.push('.'),
                    _ => {}
                }
                at += (tag.0 >> 2 & 7) as usize;
            }
            layers
        }

        /// A multiplied layer must never be directly in a clip, because it would be mixed with the clip's empty layer.
        #[test]
        fn a_multiplied_group_closes_the_clips_around_it() {
            let multiply = Some(BlendMode::new(Mix::Multiply, Compose::SrcOver));
            let clip = |sink: &mut dyn GpuSceneSink, at: f64| sink.push_clip_rect(&Rect::new(at, at, 60.0, 60.0));
            let draw = |sink: &mut dyn GpuSceneSink| sink.fill_rect(&Rect::new(0.0, 0.0, 64.0, 64.0));

            let no_clip = layers(|sink| {
                sink.push_layer(None, multiply, None);
                draw(sink);
                sink.pop_layer();
            });
            assert_eq!(no_clip, "m.");
            let one_clip = layers(|sink| {
                clip(sink, 10.0);
                sink.push_layer(None, multiply, Some(0.5));
                draw(sink);
                sink.pop_layer();
                sink.pop_clip();
            });
            assert_eq!(one_clip, "c.m.c.");
            let blended_inside = layers(|sink| {
                clip(sink, 10.0);
                clip(sink, 20.0);
                sink.push_layer(None, multiply, None);
                draw(sink);
                sink.set_blend_mode(multiply.unwrap());
                draw(sink);
                sink.pop_layer();
                sink.pop_clip();
                sink.pop_clip();
            });
            assert_eq!(blended_inside, "cc..mcnm....cc..");
            let inside_a_normal_group = layers(|sink| {
                clip(sink, 10.0);
                sink.push_layer(None, None, None);
                clip(sink, 20.0);
                sink.push_layer(None, multiply, None);
                sink.pop_layer();
                sink.pop_clip();
                sink.pop_layer();
                sink.pop_clip();
            });
            assert_eq!(inside_a_normal_group, "cnc.m.c...");
            let never_closed = layers(|sink| {
                clip(sink, 10.0);
                clip(sink, 20.0);
                sink.push_layer(None, multiply, None);
            });
            assert_eq!(never_closed, "cc..mcn...cc..");
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    gpu_adapter_summary, is_pdf_gpu_ready, prewarm_pdf_gpu_renderer, render_scene_region_bgra,
    GpuPageScene,
};

// ============================================================================
// WebAssembly (`wasm32-unknown-unknown`) stub implementation
// ============================================================================

#[cfg(target_arch = "wasm32")]
mod wasm_stub {
    use super::*;

    /// Browser WebAssembly builds always fall back seamlessly to CPU `vello_cpu`.
    pub struct GpuPageScene {
        fallback: Option<&'static str>,
    }

    impl GpuPageScene {
        pub fn build(
            _page_w_pt: f32,
            _page_h_pt: f32,
            _recorded_scale: f32,
            _paper_rgba: [u8; 4],
            _default_ink_rgba: [u8; 4],
            _record_fn: impl FnOnce(&mut dyn GpuSceneSink),
        ) -> Self {
            Self {
                fallback: Some("GPU rendering is unavailable on WebAssembly"),
            }
        }

        pub fn fallback_reason(&self) -> Option<&'static str> {
            self.fallback
        }

        pub fn approx_bytes(&self) -> usize {
            0
        }

        pub fn segment_count(&self) -> u32 {
            0
        }
    }

    /// Always returns `None` on `wasm32` so the caller uses CPU `vello_cpu`.
    pub fn render_scene_region_bgra(
        _scene: &GpuPageScene,
        _target_scale: f32,
        _region_x: u32,
        _region_y: u32,
        _region_w: u32,
        _region_h: u32,
    ) -> Option<(Vec<u8>, Option<[u8; 4]>)> {
        None
    }

    /// No-op on `wasm32`.
    pub fn prewarm_pdf_gpu_renderer() {}

    /// Always returns `false` on `wasm32`.
    pub fn is_pdf_gpu_ready() -> bool {
        false
    }

    /// Always returns `None` on `wasm32`.
    pub fn gpu_adapter_summary() -> Option<String> {
        None
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm_stub::{
    gpu_adapter_summary, is_pdf_gpu_ready, prewarm_pdf_gpu_renderer, render_scene_region_bgra,
    GpuPageScene,
};

// ============================================================================
// Unit tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn gpu_toggle_round_trips_and_restores_default_true() {
        assert!(is_pdf_gpu_enabled());
        set_pdf_gpu_enabled(false);
        assert!(!is_pdf_gpu_enabled());
        set_pdf_gpu_enabled(true);
        assert!(is_pdf_gpu_enabled());
    }

    #[test]
    fn scene_build_records_paths_strokes_clipped_multiply_and_images() {
        let mut pix = Pixmap::new(2, 2);
        for px in pix.data_mut() {
            px.r = 255;
            px.g = 0;
            px.b = 0;
            px.a = 255;
        }
        let pix = Arc::new(pix);

        let scene = GpuPageScene::build(
            200.0,
            200.0,
            1.0,
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            |sink| {
                // Solid fill path
                let mut path = BezPath::new();
                path.move_to((10.0, 10.0));
                path.line_to((80.0, 10.0));
                path.line_to((80.0, 60.0));
                path.line_to((10.0, 60.0));
                path.close_path();
                sink.set_paint(&PaintType::Solid(peniko::Color::from_rgba8(30, 60, 180, 255)));
                sink.fill_path(&path);

                // Stroke
                sink.set_stroke(&Stroke::new(3.0));
                sink.set_paint(&PaintType::Solid(peniko::Color::from_rgba8(0, 0, 0, 255)));
                sink.stroke_path(&path);

                // Clipped non-isolated Multiply highlight layer (Darkline clip-peel trick)
                let clip = Rect::new(20.0, 20.0, 120.0, 120.0);
                sink.push_clip_rect(&clip);
                sink.set_blend_mode(peniko::BlendMode::new(
                    peniko::Mix::Multiply,
                    peniko::Compose::SrcOver,
                ));
                sink.set_paint(&PaintType::Solid(peniko::Color::from_rgba8(255, 240, 80, 255)));
                sink.fill_rect(&Rect::new(25.0, 25.0, 100.0, 50.0));
                sink.set_blend_mode(peniko::BlendMode::default());
                sink.pop_clip();

                // Zero-copy image blob
                sink.set_transform(Affine::translate((120.0, 120.0)));
                sink.set_paint(&PaintType::Image(peniko::ImageBrush {
                    image: ImageSource::Pixmap(Arc::clone(&pix)),
                    sampler: peniko::ImageSampler::default(),
                }));
                sink.fill_rect(&Rect::new(0.0, 0.0, 32.0, 32.0));
                sink.reset_state();
            },
        );

        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(scene.fallback_reason(), None);
            assert!(scene.segment_count() > 0);
            assert!(scene.approx_bytes() > 0);
        }
        #[cfg(target_arch = "wasm32")]
        {
            assert!(scene.fallback_reason().is_some());
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn rows_leave_the_gpu_as_bgra_without_their_padding() {
        // Two pixels a row and one of padding: opaque, half transparent and transparent.
        let mapped = [
            [10, 20, 30, 255, 200, 100, 50, 128, 9, 9, 9, 9],
            [1, 2, 3, 0, 255, 0, 0, 255, 9, 9, 9, 9],
        ]
        .concat();
        let bgra = native::rgba_rows_to_premul_bgra(&mapped, 12, 8);
        assert_eq!(bgra, [30, 20, 10, 255, 25, 50, 100, 128, 0, 0, 0, 0, 0, 0, 255, 255]);
    }

    #[test]
    fn cpu_fallback_flag_blocks_gpu_render() {
        let scene = GpuPageScene::build(
            128.0,
            128.0,
            1.0,
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            |sink| {
                sink.fill_rect(&Rect::new(0.0, 0.0, 64.0, 64.0));
                sink.mark_requires_cpu_fallback("soft mask");
            },
        );

        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(scene.fallback_reason(), Some("soft mask"));
        assert!(render_scene_region_bgra(&scene, 1.0, 0, 0, 128, 128).is_none());
    }

    /// The highlight is a group that is multiplied with the page, inside two clips, as some PDF programs write it.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "opens the graphics card"]
    fn text_stays_readable_under_a_highlight_in_a_clip() {
        allow_pdf_gpu();
        prewarm_pdf_gpu_renderer();
        let start = std::time::Instant::now();
        while !is_pdf_gpu_ready() {
            assert!(start.elapsed().as_secs() < 60, "no graphics card that Zinc can use");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let scene = GpuPageScene::build(128.0, 128.0, 1.0, [255, 255, 255, 255], [0, 0, 0, 255], |sink| {
            let solid = |r, g, b| PaintType::Solid(peniko::Color::from_rgba8(r, g, b, 255));
            sink.set_paint(&solid(0, 0, 0));
            sink.fill_rect(&Rect::new(0.0, 60.0, 128.0, 68.0)); // the text
            sink.push_clip_rect(&Rect::new(10.0, 50.0, 118.0, 78.0));
            sink.push_clip_rect(&Rect::new(20.0, 40.0, 128.0, 88.0));
            let multiply = peniko::BlendMode::new(peniko::Mix::Multiply, peniko::Compose::SrcOver);
            sink.push_layer(None, Some(multiply), None);
            sink.set_paint(&solid(255, 255, 0));
            sink.fill_rect(&Rect::new(0.0, 0.0, 128.0, 128.0));
            // Multiplied inside the group: yellow and cyan are green.
            sink.set_blend_mode(multiply);
            sink.set_paint(&solid(0, 255, 255));
            sink.fill_rect(&Rect::new(0.0, 75.0, 128.0, 77.0));
            sink.set_blend_mode(peniko::BlendMode::default());
            sink.pop_layer();
            // The clips are still there after the group.
            sink.set_paint(&solid(255, 0, 0));
            sink.fill_rect(&Rect::new(0.0, 70.0, 128.0, 74.0));
            sink.pop_clip();
            sink.pop_clip();
            sink.set_paint(&solid(0, 0, 255));
            sink.fill_rect(&Rect::new(0.0, 100.0, 128.0, 104.0));
        });
        let (pixels, _) = render_scene_region_bgra(&scene, 1.0, 0, 0, 128, 128).expect("drawn by the graphics card");
        let at = |x: usize, y: usize| <[u8; 4]>::try_from(&pixels[(y * 128 + x) * 4..][..4]).unwrap();
        let (black, yellow, white) = ([0, 0, 0, 255], [0, 255, 255, 255], [255, 255, 255, 255]);
        for x in [22, 64, 115] {
            assert_eq!((at(x, 64), at(x, 55)), (black, yellow), "text and highlight at x = {x}");
        }
        for x in [22, 64, 115] {
            assert_eq!(at(x, 76), [0, 255, 0, 255], "multiplied inside the group at x = {x}");
        }
        assert_eq!((at(15, 55), at(122, 55), at(64, 45), at(64, 82)), (white, white, white, white), "outside a clip");
        assert_eq!((at(15, 72), at(64, 72)), (white, [0, 0, 255, 255]), "drawn after the group");
        assert_eq!((at(5, 102), at(122, 102)), ([255, 0, 0, 255], [255, 0, 0, 255]), "drawn after the clips");
    }

    #[test]
    fn render_region_solid_and_rect_when_gpu_available() {
        let paper = [250, 248, 240, 255];
        let paper_bgra = [240, 248, 250, 255];

        let solid_scene =
            GpuPageScene::build(128.0, 128.0, 1.0, paper, [0, 0, 0, 255], |_sink| {});
        if let Some((pixels, solid)) = render_scene_region_bgra(&solid_scene, 1.0, 0, 0, 128, 128) {
            assert!(pixels.is_empty(), "solid tile should collapse to 0 bytes");
            assert_eq!(solid, Some(paper_bgra));
        } else {
            // Headless CI runner without a hardware wgpu adapter (or wasm32).
            return;
        }

        let rect_scene = GpuPageScene::build(
            128.0,
            128.0,
            1.0,
            paper,
            [0, 0, 0, 255],
            |sink| {
                sink.set_paint(&PaintType::Solid(peniko::Color::from_rgba8(20, 120, 220, 255)));
                sink.fill_rect(&Rect::new(32.0, 32.0, 96.0, 96.0));
            },
        );
        let (pixels, solid) = render_scene_region_bgra(&rect_scene, 1.0, 0, 0, 128, 128)
            .expect("GPU adapter was available for solid scene");
        assert!(solid.is_none());
        assert_eq!(pixels.len(), 128 * 128 * 4);

        // Inside the colored rect (center 64, 64) -> BGRA [220, 120, 20, 255].
        let center_idx = (64 * 128 + 64) * 4;
        assert_eq!(&pixels[center_idx..center_idx + 4], &[220, 120, 20, 255]);

        // Outside the rect (corner 4, 4) -> paper BGRA [240, 248, 250, 255].
        let corner_idx = (4 * 128 + 4) * 4;
        assert_eq!(&pixels[corner_idx..corner_idx + 4], &paper_bgra);
    }
}
