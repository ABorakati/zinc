// Adapted from hayro 0.10.0 (https://github.com/LaurenzV/hayro, crate `hayro`,
// Copyright Laurenz Stampfl) and anomalyco/darkline (`crates/core/src/hayro/render`).
// Licensed under Apache-2.0 OR MIT.

//! Photo-preserving perceptual Oklab Dark Mode, Sepia mode, and `DisplayList` recording/replay
//! renderer adapted onto `hayro 0.10.0` and `vello_cpu 0.4.0`.

#![allow(dead_code)]

pub(crate) mod canvas;
pub(crate) mod record;

mod clip;
mod glyph;
mod glyph_cache;
mod image;
mod mask;
mod night;
mod paint;
mod path;
mod tiling;

pub use glyph_cache::set_glyph_budget;
pub use record::DisplayList;

use canvas::{Canvas, Tracked};
use fearless_simd::Level;
use glyph_cache::GlyphCache;
use hayro::hayro_interpret::font::{GlyphRun, HintingCache};
use hayro::hayro_interpret::util::RectExt;
#[cfg(test)]
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, FillRule, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{Affine, BezPath, Rect};
use hayro::vello_cpu::peniko::{self, Compose, Fill, ImageAlphaType, Mix};
use hayro::vello_cpu::{
    Mask, Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit,
};
use pic_scale::Scaler;
use record::Recorder;
use rustc_hash::FxHashMap;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Default per-page render work budget (path segments, glyphs, image pixels in rough units).
pub const DEFAULT_RENDER_BUDGET: u64 = 20_000_000;
/// Default maximum number of device draw calls per page.
pub const DEFAULT_MAX_CALLS: u64 = 500_000;
/// Default memory ceiling for a single recorded [`DisplayList`] (64 MiB).
pub const DEFAULT_DISPLAY_LIST_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Appearance theme applied once at paint and whole-image classification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RenderTheme {
    #[default]
    Normal,
    /// Perceptual Oklab dark mode (`#18181A` / `[24, 24, 26, 255]` paper) with hue-preserving
    /// Linear-sRGB chroma bisection and whole-image scan/drawing/photo `adapt()` classifier.
    Dark,
    /// Warm sepia paper (`#F4ECD8` / `[244, 236, 216, 255]`) multiplying ink/scans onto warm stock.
    Sepia,
}

type OutlineCache = FxHashMap<(u128, u32), Option<Arc<BezPath>>>;

pub(crate) struct GlobalState {
    level: Level,
    outline_cache: Rc<RefCell<OutlineCache>>,
    glyph_cache: Rc<RefCell<GlyphCache>>,
    hinting_cache: HintingCache,
    scaler: Scaler,
    force_image_interpolation: bool,
    aliasing_threshold: Option<u8>,
    hinting: bool,
    glyph_caching: bool,
    pub(crate) guard: Guard,
}

/// Stops drawing once a render is cancelled or exceeds its budget (work units or call count).
/// Clones share the same counters so callers can inspect state after an unwind.
#[derive(Clone)]
pub(crate) struct Guard(Rc<GuardInner>);

pub(crate) struct GuardInner {
    cancel: Option<Arc<AtomicBool>>,
    budget: u64,
    max_calls: u64,
    used: Cell<u64>,
    calls: Cell<u64>,
    pub(crate) exceeded: Cell<bool>,
    pub(crate) cancelled: Cell<bool>,
}

impl std::ops::Deref for Guard {
    type Target = GuardInner;
    fn deref(&self) -> &GuardInner {
        &self.0
    }
}

impl Guard {
    pub(crate) fn new(cancel: Option<Arc<AtomicBool>>, budget: u64, max_calls: u64) -> Self {
        Self(Rc::new(GuardInner {
            cancel,
            budget,
            max_calls,
            used: Cell::new(0),
            calls: Cell::new(0),
            exceeded: Cell::new(false),
            cancelled: Cell::new(false),
        }))
    }

    pub(crate) fn default_budget() -> Self {
        Self::new(None, DEFAULT_RENDER_BUDGET, DEFAULT_MAX_CALLS)
    }

    /// Charge one drawing call of `units` work. When the render is cancelled or runs past its
    /// budget, native builds unwind cleanly with [`StopRender`] (caught by the entry points) and
    /// `wasm32` returns `true` so callers skip the operation without relying on unwinding.
    fn charge(&self, units: u64) -> bool {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            self.cancelled.set(true);
        }
        let used = self.used.get().saturating_add(units);
        let calls = self.calls.get().saturating_add(1);
        self.used.set(used);
        self.calls.set(calls);
        if used > self.budget || calls > self.max_calls {
            self.exceeded.set(true);
        }
        if self.exceeded.get() || self.cancelled.get() {
            #[cfg(not(target_arch = "wasm32"))]
            std::panic::resume_unwind(Box::new(StopRender));
            #[cfg(target_arch = "wasm32")]
            return true;
        }
        false
    }

    pub(crate) fn used(&self) -> (u64, u64) {
        (self.used.get(), self.calls.get())
    }
}

/// Unwind payload used on native targets to terminate an over-budget interpretation early.
pub(crate) struct StopRender;

/// Drop the glyphs placed for lists replayed at other scales on the current thread.
pub fn trim_replayed_glyphs() {
    glyph_cache::trim_replayed();
}

/// Drop every thread's glyphs placed for lists replayed at other scales.
pub fn trim_all_replayed_glyphs() {
    glyph_cache::trim_all_replayed();
}

impl GlobalState {
    pub(crate) fn new(cache: &RenderCache<'_>, settings: &RenderSettings, guard: Guard) -> Self {
        Self {
            guard,
            level: Level::new(),
            outline_cache: cache.outline_cache.clone(),
            glyph_cache: cache.glyph_cache.clone(),
            hinting_cache: cache.hinting_cache.clone(),
            scaler: Scaler::new(image::RESAMPLING_FUNCTION),
            force_image_interpolation: settings.force_image_interpolation,
            aliasing_threshold: settings.aliasing_threshold,
            hinting: settings.hinting,
            glyph_caching: settings.glyph_caching,
        }
    }
}

pub(crate) struct Renderer<'a> {
    theme: RenderTheme,
    page_area: f64,
    page_extent: (f64, f64),
    // Depth from the outermost highlight group, including any nested normal groups.
    highlight_depth: usize,
    /// For each open transparency group, whether it is drawn in a layer of its own.
    group_layers: Vec<bool>,
    in_glyph_run: bool,
    global: &'a GlobalState,
    pub(crate) ctx: &'a mut dyn Canvas,
    pub(crate) inside_pattern: bool,
    pub(crate) soft_mask_cache: FxHashMap<u128, Mask>,
    pub(crate) in_type3_glyph: bool,
}

impl<'r> Renderer<'r> {
    pub(crate) fn new(ctx: &'r mut dyn Canvas, global: &'r GlobalState) -> Self {
        Self {
            global,
            theme: RenderTheme::Normal,
            page_area: f64::INFINITY,
            page_extent: (f64::INFINITY, f64::INFINITY),
            highlight_depth: 0,
            group_layers: Vec::new(),
            in_glyph_run: false,
            ctx,
            inside_pattern: false,
            soft_mask_cache: FxHashMap::default(),
            in_type3_glyph: false,
        }
    }

    fn is_highlight(&self) -> bool {
        self.highlight_depth != 0 || self.ctx.blend_mode().mix == Mix::Screen
    }

    fn misses_target(&self, bbox: Rect) -> bool {
        let target = Rect::new(0.0, 0.0, self.ctx.width() as f64, self.ctx.height() as f64);
        !bbox.overlaps(target)
    }

    fn child_context(&self, width: u16, height: u16) -> RenderContext {
        let mut ctx =
            RenderContext::new_with(width, height, derive_settings(self.ctx.render_settings()));
        ctx.set_aliasing_threshold(self.global.aliasing_threshold);
        ctx
    }

    fn apply_draw_props(&mut self, props: &DrawProps<'_>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode, self.theme));
    }

    fn apply_image_props(&mut self, props: &ImageDrawProps<'_>) {
        self.ctx.set_transform(props.transform);
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode, self.theme));
    }
}

impl<'a, 'r> Device<'a> for Renderer<'r> {
    fn draw_image(
        &mut self,
        image: hayro::hayro_interpret::Image<'a, '_>,
        props: ImageDrawProps<'a>,
    ) {
        let pixels = u64::from(image.width()).saturating_mul(u64::from(image.height()));
        let units = 64u64.saturating_add(pixels / 256);
        if self.global.guard.charge(units) {
            return;
        }
        Self::draw_pdf_image(self, image, props);
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        Self::push_clip_path(self, clip_path);
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        Self::push_clip_rect(self, rect);
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        isolated: bool,
        _knockout: bool,
    ) {
        Self::push_transparency_group(self, opacity, mask, blend_mode, isolated);
    }

    fn pop_clip(&mut self) {
        Self::pop_clip(self);
    }

    fn pop_transparency_group(&mut self) {
        Self::pop_transparency_group(self);
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if self.global.guard.charge(path.elements().len() as u64 + 1) {
            return;
        }
        Self::draw_path(self, path, props, draw_mode);
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if self.global.guard.charge(5) {
            return;
        }
        Self::draw_rect(self, rect, props, draw_mode);
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        if self
            .global
            .guard
            .charge(8u64.saturating_mul(glyph_run.glyphs().len() as u64))
        {
            return;
        }
        // Type 3 glyphs can draw ordinary paths and nested glyph runs.
        let previous = std::mem::replace(&mut self.in_glyph_run, true);
        Self::draw_glyph_run(self, glyph_run, props, draw_mode);
        self.in_glyph_run = previous;
    }
}

/// Cache shared across renders of pages from the same PDF.
#[derive(Default)]
pub struct RenderCache<'a> {
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    pub(crate) outline_cache: Rc<RefCell<OutlineCache>>,
    pub(crate) glyph_cache: Rc<RefCell<GlyphCache>>,
    pub(crate) hinting_cache: HintingCache,
}

impl<'a> RenderCache<'a> {
    /// Create a new render cache.
    pub fn new() -> Self {
        Self {
            interpreter_cache: InterpreterCache::new(),
            outline_cache: Rc::new(RefCell::new(FxHashMap::default())),
            glyph_cache: Rc::new(RefCell::new(GlyphCache::default())),
            hinting_cache: HintingCache::new(),
        }
    }
}

/// Settings for rendering a page.
#[derive(Clone, Copy)]
pub struct RenderSettings {
    /// Whether all images should forcibly be rendered with bilinear interpolation.
    pub force_image_interpolation: bool,
    /// Coverage threshold above which pixels are painted, or `None` for anti-aliasing.
    pub aliasing_threshold: Option<u8>,
    /// Whether text should be hinted.
    pub hinting: bool,
    /// Whether rasterized glyphs should be cached and reused.
    pub glyph_caching: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching: true,
        }
    }
}

/// Interpret `page` and draw it into `ctx` with `transform` and `theme`.
pub(crate) fn render_into<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut dyn Canvas,
    transform: Affine,
    theme: RenderTheme,
    guard: Guard,
) {
    let target = Rect::new(0.0, 0.0, ctx.width() as f64, ctx.height() as f64);
    let mut state = Context::new(
        transform,
        target,
        &cache.interpreter_cache,
        page.xref(),
        interpreter_settings.clone(),
    );
    ctx.take_current_state();
    ctx.reset_mask();
    ctx.reset_filter_effect();
    ctx.set_aliasing_threshold(render_settings.aliasing_threshold);

    let global = GlobalState::new(cache, render_settings, guard);
    let mut device = Renderer::new(ctx, &global);
    let crop_box = page.intersected_crop_box().to_kurbo();
    let [a, b, c, d, _, _] = transform.as_coeffs();
    let axis_aligned = (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0);
    let mapped_crop_box = transform.transform_rect_bbox(crop_box);
    device.theme = theme;
    device.page_extent = (mapped_crop_box.width(), mapped_crop_box.height());
    device.page_area = mapped_crop_box.width() * mapped_crop_box.height();
    let clip_crop_box = !axis_aligned
        || !mapped_crop_box
            .inflate(1.0 / 256.0, 1.0 / 256.0)
            .contains_rect(target);

    if clip_crop_box {
        device.ctx.set_transform(transform);
        device.ctx.push_clip_rect(&crop_box);
    }

    interpret_page(page, &mut state, &mut device);

    if clip_crop_box {
        device.pop_clip();
    }
}

/// Record a page into an `Arc<DisplayList>` with Oklab `theme` applied at paint/image time
/// and bounded by `Guard` (`DEFAULT_RENDER_BUDGET`, `DEFAULT_MAX_CALLS`), catching `StopRender`
/// cleanly so pathological content streams still return partial recorded content instead of hanging.
pub fn record_page_display_list<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    width: u16,
    height: u16,
    transform: Affine,
    theme: RenderTheme,
) -> Arc<DisplayList> {
    if width == 0 || height == 0 {
        return Arc::new(DisplayList::empty(width, height));
    }
    let mut recorder = Recorder::new(width, height, DEFAULT_DISPLAY_LIST_MAX_BYTES);
    let guard = Guard::default_budget();
    let result = catch_unwind(AssertUnwindSafe(|| {
        render_into(
            page,
            cache,
            interpreter_settings,
            render_settings,
            &mut recorder,
            transform,
            theme,
            guard,
        );
    }));
    if let Err(payload) = result
        && !payload.is::<StopRender>()
    {
        std::panic::resume_unwind(payload);
    }
    Arc::new(recorder.finish_partial())
}

/// Render a whole page directly into GPUI premultiplied BGRA8 bytes (`width * height * 4`)
/// using `RenderTheme` (Oklab photo-preserving Dark Mode, Sepia, or Normal).
pub fn render_page_into_bgra<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    width: u16,
    height: u16,
    transform: Affine,
    theme: RenderTheme,
) -> Vec<u8> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut ctx = RenderContext::new_with(
        width,
        height,
        hayro::vello_cpu::RenderSettings {
            num_threads: 0,
            ..hayro::vello_cpu::RenderSettings::default()
        },
    );
    let guard = Guard::default_budget();
    let mut tracked = Tracked::new(&mut ctx);
    let result = catch_unwind(AssertUnwindSafe(|| {
        render_into(
            page,
            cache,
            interpreter_settings,
            render_settings,
            &mut tracked,
            transform,
            theme,
            guard,
        );
    }));
    if let Err(payload) = result {
        if payload.is::<StopRender>() {
            tracked.close_all();
        } else {
            std::panic::resume_unwind(payload);
        }
    }
    ctx.flush();

    let mut pixmap = Pixmap::new(width, height);
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(theme.bg_color()),
            ..Default::default()
        },
    );

    let mut bytes = pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
    rgba_to_bgra_in_place(&mut bytes);
    bytes
}

/// Swap premultiplied RGBA8 pixels to BGRA8 in place.
pub(crate) fn rgba_to_bgra_in_place(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

/// Convert premultiplied RGBA8 pixels to BGRA8, collapsing uniform tiles to `(Vec::new(), Some(solid))`.
pub(crate) fn rgba_to_bgra_or_solid(rgba: &[u8]) -> (Vec<u8>, Option<[u8; 4]>) {
    let Some((first, rest)) = rgba.as_chunks::<4>().0.split_first() else {
        return (Vec::new(), Some([0, 0, 0, 0]));
    };
    let first_bgra = [first[2], first[1], first[0], first[3]];
    if rest.iter().all(|px| px == first) {
        return (Vec::new(), Some(first_bgra));
    }
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    (out, None)
}

pub(crate) fn derive_settings(
    settings: &hayro::vello_cpu::RenderSettings,
) -> hayro::vello_cpu::RenderSettings {
    hayro::vello_cpu::RenderSettings {
        num_threads: 0,
        ..*settings
    }
}

fn convert_fill_rule(fill_rule: FillRule) -> Fill {
    match fill_rule {
        FillRule::NonZero => Fill::NonZero,
        FillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn convert_blend_mode(blend_mode: BlendMode, theme: RenderTheme) -> peniko::BlendMode {
    let mix = match blend_mode {
        BlendMode::Normal => Mix::Normal,
        BlendMode::Multiply => Mix::Multiply,
        BlendMode::Screen => Mix::Screen,
        BlendMode::Overlay => Mix::Overlay,
        BlendMode::Darken => Mix::Darken,
        BlendMode::Lighten => Mix::Lighten,
        BlendMode::ColorDodge => Mix::ColorDodge,
        BlendMode::ColorBurn => Mix::ColorBurn,
        BlendMode::HardLight => Mix::HardLight,
        BlendMode::SoftLight => Mix::SoftLight,
        BlendMode::Difference => Mix::Difference,
        BlendMode::Exclusion => Mix::Exclusion,
        BlendMode::Hue => Mix::Hue,
        BlendMode::Saturation => Mix::Saturation,
        BlendMode::Color => Mix::Color,
        BlendMode::Luminosity => Mix::Luminosity,
    };

    // Multiply highlights can only darken paper; use the dual blend on light ink in dark mode.
    let mix = if theme == RenderTheme::Dark {
        match mix {
            Mix::Multiply => Mix::Screen,
            Mix::Screen => Mix::Multiply,
            Mix::Darken => Mix::Lighten,
            Mix::Lighten => Mix::Darken,
            other => other,
        }
    } else {
        mix
    };
    peniko::BlendMode::new(mix, Compose::SrcOver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro::hayro_syntax::Pdf;

    /// A black square, and a yellow highlight over it whose appearance is a transparency group, as Acrobat writes it.
    fn build_highlight_pdf(group: &str) -> Vec<u8> {
        let stream = |dict: &str, data: &str| format!("<< {dict} /Length {} >>\nstream\n{data}\nendstream", data.len()).into_bytes();
        build_pdf(vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R /Annots [5 0 R] >>".to_vec(),
            stream("", "0 0 0 rg 20 80 40 40 re f"),
            b"<< /Type /Annot /Subtype /Highlight /F 4 /Rect [10 70 110 130] /C [1 1 0] /QuadPoints [10 130 110 130 10 70 110 70] /BM /Multiply /AP << /N 6 0 R >> >>".to_vec(),
            stream(
                &format!("/Type /XObject /Subtype /Form /BBox [10 70 110 130] /Matrix [1 0 0 1 -10 -70] /Group << /S /Transparency {group} >> /Resources << /ExtGState << /R0 << /Type /ExtGState /BM /Multiply >> >> >>"),
                "q 1 1 0 rg /R0 gs 10 70 100 60 re f Q",
            ),
        ])
    }

    #[test]
    fn text_stays_readable_under_a_highlight_in_a_transparency_group() {
        let (w, h) = (200u16, 200u16);
        let (interp, render, theme) = (InterpreterSettings::default(), RenderSettings::default(), RenderTheme::Normal);
        for (group, under) in [("", [0, 0, 0, 255]), ("/I false", [0, 0, 0, 255]), ("/I true", [0, 255, 255, 255])] {
            let pdf = Pdf::new(Arc::new(build_highlight_pdf(group))).expect("valid synthetic PDF");
            let page = &pdf.pages()[0];
            let cache = RenderCache::new();
            let transform = page.initial_transform(true).to_kurbo();
            let direct = render_page_into_bgra(page, &cache, &interp, &render, w, h, transform, theme);
            let list = record_page_display_list(page, &cache, &interp, &render, w, h, transform, theme);
            let (tile, _) = list.render_tile_bgra(1.0, 1.0, 0, 0, w, h, theme);
            for (way, pixels) in [("direct", &direct), ("tile", &tile)] {
                let at = |x: usize, y: usize| &pixels[(y * 200 + x) * 4..][..4];
                assert_eq!(at(40, 100), under, "{way}, {group}: the square under the highlight");
                assert_eq!(at(90, 100), [0, 255, 255, 255], "{way}, {group}: the paper is yellow");
                assert_eq!(at(150, 100), [255; 4], "{way}, {group}: the paper beside it");
            }
        }
    }

    fn build_minimal_pdf_with_text_and_photo() -> Vec<u8> {
        let (img_w, img_h) = (16usize, 16usize);
        let mut raw_rgb = Vec::with_capacity(img_w * img_h * 3);
        for y in 0..img_h {
            for x in 0..img_w {
                let r = ((x * 255) / (img_w - 1)) as u8;
                let g = ((y * 255) / (img_h - 1)) as u8;
                let b = (((x + y) * 127) / (img_w - 1)) as u8;
                raw_rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let content = b"0 0 0 rg BT /F1 16 Tf 20 40 Td (Hello) Tj ET q 40 0 0 40 20 120 cm /Im1 Do Q";
        let mut img_obj = format!(
            "<< /Type /XObject /Subtype /Image /Width {img_w} /Height {img_h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
            raw_rgb.len()
        )
        .into_bytes();
        img_obj.extend_from_slice(&raw_rgb);
        img_obj.extend_from_slice(b"\nendstream");

        let content_obj = format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            std::str::from_utf8(content).unwrap()
        )
        .into_bytes();

        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 5 0 R >> >> /Contents 6 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            img_obj,
            content_obj,
        ];
        build_pdf(objects)
    }

    fn build_pdf(objects: Vec<Vec<u8>>) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len() + 1);
        offsets.push(0usize);
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref_pos = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn display_list_tiles_collapse_margins_and_match_direct_render() {
        let pdf_bytes = Arc::new(build_minimal_pdf_with_text_and_photo());
        let pdf = Pdf::new(pdf_bytes).expect("valid synthetic PDF");
        let page = &pdf.pages()[0];
        let cache = RenderCache::new();
        let interp = InterpreterSettings::default();
        let render = RenderSettings::default();
        let (w, h) = (200u16, 200u16);
        let transform = page.initial_transform(true).to_kurbo();

        for theme in [RenderTheme::Normal, RenderTheme::Dark, RenderTheme::Sepia] {
            let dl = record_page_display_list(page, &cache, &interp, &render, w, h, transform, theme);
            assert_eq!(dl.width(), w);
            assert_eq!(dl.height(), h);
            assert!(dl.op_count() > 0);
            assert!(dl.serves(1.0, 1.0));
            assert!(!dl.serves(1.0, 0.5));

            // Right margin (x=140..200, y=0..60) is blank paper -> 0-byte solid collapse.
            let (margin_bytes, margin_solid) = dl.render_tile_bgra(1.0, 1.0, 140, 0, 60, 60, theme);
            assert!(margin_bytes.is_empty(), "margin tile should collapse to 0 bytes");
            assert_eq!(margin_solid, Some(theme.bg_bgra8()));

            // Content tile (x=0..100, y=30..180) must match direct render sub-rectangle.
            let full = render_page_into_bgra(page, &cache, &interp, &render, w, h, transform, theme);
            let (tile_x, tile_y, tile_w, tile_h) = (0u32, 30u32, 100u16, 150u16);
            let (tile_bytes, tile_solid) =
                dl.render_tile_bgra(1.0, 1.0, tile_x, tile_y, tile_w, tile_h, theme);
            assert!(tile_solid.is_none(), "content tile should not be solid");
            for row in 0..usize::from(tile_h) {
                let src_start = ((tile_y as usize + row) * usize::from(w) + tile_x as usize) * 4;
                let src_end = src_start + usize::from(tile_w) * 4;
                let dst_start = row * usize::from(tile_w) * 4;
                let dst_end = dst_start + usize::from(tile_w) * 4;
                for (col_byte, (&got, &exp)) in tile_bytes[dst_start..dst_end]
                    .iter()
                    .zip(&full[src_start..src_end])
                    .enumerate()
                {
                    assert!(
                        got.abs_diff(exp) <= 1,
                        "mismatch > 1 LSB on theme={theme:?} row={row} byte={col_byte}: got={got}, exp={exp}"
                    );
                }
            }
        }
    }

    #[test]
    fn dark_mode_preserves_colorful_image_in_page_render() {
        let pdf_bytes = Arc::new(build_minimal_pdf_with_text_and_photo());
        let pdf = Pdf::new(pdf_bytes).expect("valid synthetic PDF");
        let page = &pdf.pages()[0];
        let cache = RenderCache::new();
        let interp = InterpreterSettings::default();
        let render = RenderSettings::default();
        let (w, h) = (200u16, 200u16);
        let transform = page.initial_transform(true).to_kurbo();

        let normal = render_page_into_bgra(
            page,
            &cache,
            &interp,
            &render,
            w,
            h,
            transform,
            RenderTheme::Normal,
        );
        let dark = render_page_into_bgra(
            page,
            &cache,
            &interp,
            &render,
            w,
            h,
            transform,
            RenderTheme::Dark,
        );
        // Image sits at PDF (20..60, 120..160) -> device y=(40..80), x=(20..60).
        // Sample center pixel (40, 60): colorful midtone must match between Normal and Dark.
        let idx = (60 * usize::from(w) + 40) * 4;
        assert_eq!(&dark[idx..idx + 4], &normal[idx..idx + 4]);
    }
}
