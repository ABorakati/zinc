// Adapted from anomalyco/darkline (`crates/core/src/hayro/render/record.rs`).
// Licensed under Apache-2.0 OR MIT.

//! Display lists: a page interpreted once at a scale, kept as drawing operations with their
//! device-space bounds, then replayed for any tile while skipping operations the tile does not
//! touch.

use super::RenderTheme;
use super::canvas::Canvas;
use hayro::kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape, Stroke};
use hayro::vello_cpu::color::{AlphaColor, Srgb};
use hayro::vello_cpu::filter_effects::Filter;
use hayro::vello_cpu::peniko::{BlendMode, Fill};
use hayro::vello_cpu::{
    ImageSource, Mask, PaintType, Pixmap, RasterizerSettings, RenderContext, RenderSettings,
    Resources, TargetInit, Tint,
};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone)]
enum Op {
    Transform(Affine),
    FillRule(Fill),
    /// Most paints inline; larger variants (gradients, images, strokes) are boxed so each
    /// `Item` stays at most 96 bytes.
    Solid(AlphaColor<Srgb>),
    Paint(Box<PaintType>),
    PaintTransform(Affine),
    /// A native gradient's paint transform (`Canvas::set_gradient_transform`).
    GradientTransform(Box<(Affine, Affine)>),
    Stroke(Box<Stroke>),
    /// A stroke worked out for the transform it is replayed with (`Canvas::set_stroke_spec`).
    StrokeSpec(Box<super::path::StrokeSpec>),
    Blend(BlendMode),
    Tint(Option<Tint>),
    Aliasing(Option<u8>),
    ResetMask,
    ResetFilter,
    TakeState,
    Fill(u32),
    /// A single-segment stroke filled as its outline (`Fill`'s), and the segment's ends, to
    /// rebuild the outline at another scale.
    FillSegment(u32, [Point; 2]),
    StrokePath(u32),
    FillRect(Rect),
    /// A glyph drawn as recorded at the list's scale or from its outline at another.
    Glyph(Box<GlyphOp>),
    PushClipPath(u32),
    PushClipRect(Rect),
    PopClip,
    PushLayer {
        clip: Option<u32>,
        blend: Option<BlendMode>,
        opacity: Option<f32>,
        filter: Option<Filter>,
    },
    PopLayer,
}

impl Op {
    fn is_state(&self) -> bool {
        matches!(
            self,
            Op::Transform(_)
                | Op::FillRule(_)
                | Op::Solid(_)
                | Op::Paint(_)
                | Op::PaintTransform(_)
                | Op::GradientTransform(_)
                | Op::Stroke(_)
                | Op::StrokeSpec(_)
                | Op::Blend(_)
                | Op::Tint(_)
                | Op::Aliasing(_)
                | Op::ResetMask
                | Op::ResetFilter
                | Op::TakeState
        )
    }
}

/// A glyph in a display list: as drawn at the list's scale (`at`), plus its unhinted outline and
/// transform there so it can be replayed cleanly at larger scales (`DisplayList::serves`).
#[derive(Clone)]
pub(crate) struct GlyphOp {
    pub(crate) at: GlyphAt,
    pub(crate) id: u128,
    pub(crate) outline: Arc<BezPath>,
    pub(crate) transform: Affine,
    pub(crate) color: AlphaColor<Srgb>,
}

/// A glyph as drawn at the list's scale: its cached bitmap placed at a pixel, or (too big to
/// cache) its path and transform.
#[derive(Clone)]
pub(crate) enum GlyphAt {
    Bitmap(Arc<super::glyph_cache::CachedGlyph>, i32, i32),
    Path(Arc<BezPath>, Affine),
}

impl GlyphOp {
    fn replay(&self, ctx: &mut dyn Canvas, off: Affine, target: Rect, ratio: f64) {
        use super::glyph_cache::{draw_placed, draw_rescaled, fill_glyph_path};
        if ratio == 1.0 {
            match &self.at {
                GlyphAt::Bitmap(g, x, y) => draw_placed(ctx, g, *x, *y, self.color, off),
                GlyphAt::Path(p, t) => fill_glyph_path(ctx, p, off * *t, self.color),
            }
        } else {
            let base = Affine::translate((-target.x0, -target.y0));
            draw_rescaled(
                ctx,
                self.id,
                &self.outline,
                Affine::scale(ratio) * self.transform,
                self.color,
                base,
            );
        }
    }

    /// What it can touch at the list's scale, drawn either way.
    fn bbox(&self) -> Rect {
        let at = match &self.at {
            GlyphAt::Bitmap(g, x, y) => g.rect(*x, *y),
            GlyphAt::Path(p, t) => t.transform_rect_bbox(p.bounding_box()),
        };
        // Include its unhinted outline too: hinting and rounding can shift it by up to a pixel.
        at.union(self.transform.transform_rect_bbox(self.outline.control_box()))
            .inflate(1.0, 1.0)
    }
}

const _: () = assert!(
    std::mem::size_of::<Item>() <= 96,
    "display list items stay small"
);

struct Item {
    op: Op,
    /// Device-space bounds of what the operation can touch (for a push: of its whole group).
    bbox: Rect,
    /// For a push, the index of its matching pop.
    end: u32,
}

const EVERYTHING: Rect = Rect::new(
    f64::NEG_INFINITY,
    f64::NEG_INFINITY,
    f64::INFINITY,
    f64::INFINITY,
);
const NOTHING: Rect = Rect::new(
    f64::INFINITY,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NEG_INFINITY,
);

/// Thread-safe (`Send + Sync`) recorded display list for one PDF page at `recorded_scale`.
pub struct DisplayList {
    items: Vec<Item>,
    paths: Vec<BezPath>,
    width: u16,
    height: u16,
    /// Estimated memory: operations, path segments, and images (each counted once).
    bytes: usize,
    /// Nothing in it was made at its scale's pixels.
    scale_free: bool,
    /// Its smallest glyph that could be hinted, in pixels to the em.
    min_ppem: f64,
    /// Reason classic `vello` GPU compute shaders cannot draw this list faithfully (e.g. soft mask).
    unsupported: Option<&'static str>,
    /// True if recording stopped early at `max_bytes`.
    truncated: bool,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DisplayList>();
};

impl DisplayList {
    /// An empty display list of the given dimensions.
    pub(crate) fn empty(width: u16, height: u16) -> Self {
        Self {
            items: Vec::new(),
            paths: Vec::new(),
            width,
            height,
            bytes: 0,
            scale_free: true,
            min_ppem: f64::INFINITY,
            unsupported: None,
            truncated: false,
        }
    }

    /// Reason this display list requires CPU `vello_cpu` rendering instead of GPU `vello`, if any.
    pub fn gpu_fallback_reason(&self) -> Option<&'static str> {
        self.unsupported
            .or_else(|| self.truncated.then_some("display list exceeded memory budget"))
    }

    /// Replay every operation into a GPU [`crate::gpu_render::GpuSceneSink`] (`vello::Scene`).
    ///
    /// Glyphs are emitted from their unhinted vector `BezPath` outlines so one GPU scene renders
    /// crisply across scales; pages with soft masks, filter layers, or truncated streams notify
    /// `mark_requires_cpu_fallback` so the caller switches seamlessly to `vello_cpu`.
    pub fn replay_to_gpu_sink(&self, sink: &mut dyn crate::gpu_render::GpuSceneSink) {
        if let Some(reason) = self.gpu_fallback_reason() {
            sink.mark_requires_cpu_fallback(reason);
            return;
        }
        let mut cur_transform = Affine::IDENTITY;
        let mut cur_fill = Fill::NonZero;
        let mut cur_paint: Option<PaintType> = None;
        let mut cur_paint_transform = Affine::IDENTITY;

        for it in &self.items {
            match &it.op {
                Op::Transform(t) => {
                    cur_transform = *t;
                    sink.set_transform(*t);
                }
                Op::FillRule(f) => {
                    cur_fill = *f;
                    sink.set_fill_rule(*f);
                }
                Op::Solid(c) => {
                    let p = PaintType::Solid(*c);
                    sink.set_paint(&p);
                    cur_paint = Some(p);
                }
                Op::Paint(p) => {
                    sink.set_paint(p);
                    cur_paint = Some((**p).clone());
                }
                Op::PaintTransform(t) => {
                    cur_paint_transform = *t;
                    sink.set_paint_transform(*t);
                }
                Op::GradientTransform(g) => {
                    let t = g.0 * g.1;
                    cur_paint_transform = t;
                    sink.set_paint_transform(t);
                }
                Op::Stroke(s) => sink.set_stroke(s),
                Op::StrokeSpec(s) => {
                    let st = s.stroke(&cur_transform);
                    sink.set_stroke(&st);
                }
                Op::Blend(b) => sink.set_blend_mode(*b),
                Op::Tint(t) => sink.set_tint(*t),
                Op::Aliasing(_) | Op::ResetMask | Op::ResetFilter => {}
                Op::TakeState => {
                    cur_transform = Affine::IDENTITY;
                    cur_fill = Fill::NonZero;
                    cur_paint = None;
                    cur_paint_transform = Affine::IDENTITY;
                    sink.reset_state();
                }
                Op::Fill(p) | Op::FillSegment(p, _) => {
                    sink.fill_path(&self.paths[*p as usize]);
                }
                Op::StrokePath(p) => {
                    sink.stroke_path(&self.paths[*p as usize]);
                }
                Op::FillRect(r) => {
                    sink.fill_rect(r);
                }
                Op::Glyph(g) => {
                    sink.set_transform(g.transform);
                    sink.set_fill_rule(Fill::NonZero);
                    sink.set_paint(&PaintType::Solid(g.color));
                    sink.set_paint_transform(Affine::IDENTITY);
                    sink.fill_path(&g.outline);
                    // Restore graphic state for subsequent non-glyph draws.
                    sink.set_transform(cur_transform);
                    sink.set_fill_rule(cur_fill);
                    if let Some(p) = &cur_paint {
                        sink.set_paint(p);
                    }
                    sink.set_paint_transform(cur_paint_transform);
                }
                Op::PushClipPath(p) => sink.push_clip_path(&self.paths[*p as usize]),
                Op::PushClipRect(r) => sink.push_clip_rect(r),
                Op::PopClip => sink.pop_clip(),
                Op::PushLayer {
                    clip,
                    blend,
                    opacity,
                    filter,
                } => {
                    if filter.is_some() {
                        sink.mark_requires_cpu_fallback("filter layer");
                        return;
                    }
                    sink.push_layer(clip.map(|c| &self.paths[c as usize]), *blend, *opacity);
                }
                Op::PopLayer => sink.pop_layer(),
            }
        }
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    pub fn approx_bytes(&self) -> usize {
        self.bytes
    }

    pub fn op_count(&self) -> usize {
        self.items.len()
    }

    /// True when this display list recorded at `from_scale` can render `to_scale` without loss
    /// (`to_scale == from_scale` or `scale_free && to_scale > from_scale && unhinted`).
    pub fn serves(&self, from_scale: f32, to_scale: f32) -> bool {
        to_scale == from_scale
            || (self.scale_free
                && from_scale > 0.0
                && to_scale > from_scale
                && self.min_ppem * f64::from(to_scale / from_scale) > super::glyph::MAX_HINTING_PPEM)
    }

    /// Replay a `[tile_x, tile_y, tile_w, tile_h]` region at `target_scale` (where the list was
    /// recorded at `recorded_scale`) into GPUI premultiplied BGRA8 pixels (`width * height * 4`).
    ///
    /// If every pixel in the rendered tile has the exact same BGRA8 color, returns
    /// `(Vec::new(), Some(solid_bgra))` (0-byte collapse for blank paper margins), otherwise
    /// `(bgra_bytes, None)`.
    pub fn render_tile_bgra(
        &self,
        recorded_scale: f32,
        target_scale: f32,
        tile_x: u32,
        tile_y: u32,
        tile_w: u16,
        tile_h: u16,
        theme: RenderTheme,
    ) -> (Vec<u8>, Option<[u8; 4]>) {
        if tile_w == 0 || tile_h == 0 || self.items.is_empty() {
            return (Vec::new(), Some(theme.bg_bgra8()));
        }
        let ratio = if recorded_scale > 0.0
            && recorded_scale.is_finite()
            && target_scale > 0.0
            && target_scale.is_finite()
        {
            f64::from(target_scale / recorded_scale)
        } else {
            1.0
        };
        let target = Rect::new(
            f64::from(tile_x),
            f64::from(tile_y),
            f64::from(tile_x) + f64::from(tile_w),
            f64::from(tile_y) + f64::from(tile_h),
        );
        let mut ctx = RenderContext::new_with(
            tile_w,
            tile_h,
            RenderSettings {
                num_threads: 0,
                ..RenderSettings::default()
            },
        );
        self.replay_scaled(&mut ctx, target, ratio);
        ctx.flush();

        let mut pixmap = Pixmap::new(tile_w, tile_h);
        ctx.render_with(
            &mut pixmap,
            &mut Resources::default(),
            RasterizerSettings {
                target_init: TargetInit::Clear(theme.bg_color()),
                ..Default::default()
            },
        );

        super::rgba_to_bgra_or_solid(pixmap.data_as_u8_slice())
    }

    /// Replay at `ratio` times the recorded scale: `target` is in the target's pixels.
    pub(crate) fn replay_scaled(&self, ctx: &mut dyn Canvas, target: Rect, ratio: f64) {
        let off = Affine::translate((-target.x0, -target.y0)) * Affine::scale(ratio);
        let tile = Rect::new(
            target.x0 / ratio,
            target.y0 / ratio,
            target.x1 / ratio,
            target.y1 / ratio,
        );
        let mut skip_until = 0usize;
        for (i, it) in self.items.iter().enumerate() {
            if i < skip_until && !it.op.is_state() {
                continue;
            }
            let hit = it.bbox.overlaps(tile);
            match &it.op {
                Op::Transform(t) => ctx.set_transform(off * *t),
                Op::FillRule(f) => ctx.set_fill_rule(*f),
                Op::Solid(c) => ctx.set_paint_dyn(PaintType::Solid(*c)),
                Op::Paint(p) => ctx.set_paint_dyn((**p).clone()),
                Op::PaintTransform(t) => ctx.set_paint_transform(*t),
                Op::GradientTransform(g) if ratio != 1.0 => {
                    let half = Affine::scale(1.0 / ratio)
                        * Affine::translate((-0.5, -0.5))
                        * Affine::scale(ratio);
                    ctx.set_paint_transform(g.0 * half * g.1);
                }
                Op::GradientTransform(g) => ctx.set_gradient_transform(g.0, g.1),
                Op::Stroke(s) => ctx.set_stroke((**s).clone()),
                Op::StrokeSpec(s) => {
                    let t = *ctx.transform();
                    ctx.set_stroke(s.stroke(&t));
                }
                Op::Blend(b) => ctx.set_blend_mode(*b),
                Op::Tint(t) => ctx.set_tint(*t),
                Op::Aliasing(a) => ctx.set_aliasing_threshold(*a),
                Op::ResetMask => ctx.reset_mask(),
                Op::ResetFilter => ctx.reset_filter_effect(),
                Op::TakeState => ctx.take_current_state(),
                Op::Fill(p) if hit => ctx.fill_path(&self.paths[*p as usize]),
                Op::FillSegment(p, _) if hit && ratio == 1.0 => {
                    ctx.fill_path(&self.paths[*p as usize])
                }
                Op::FillSegment(_, ends) if hit => {
                    match super::path::segment_outline(*ends, ctx.stroke()) {
                        Some(outline) => ctx.fill_path(&outline),
                        None => ctx.stroke_path(&BezPath::from_vec(vec![
                            PathEl::MoveTo(ends[0]),
                            PathEl::LineTo(ends[1]),
                        ])),
                    }
                }
                Op::StrokePath(p) if hit => ctx.stroke_path(&self.paths[*p as usize]),
                Op::FillRect(r) if hit => ctx.fill_rect(r),
                Op::Glyph(g) if hit => g.replay(ctx, off, target, ratio),
                Op::Fill(_)
                | Op::FillSegment(..)
                | Op::StrokePath(_)
                | Op::FillRect(_)
                | Op::Glyph(_) => {}
                Op::PushClipPath(_) | Op::PushClipRect(_) | Op::PushLayer { .. } if !hit => {
                    skip_until = it.end as usize + 1;
                }
                Op::PushClipPath(p) => ctx.push_clip_path(&self.paths[*p as usize]),
                Op::PushClipRect(r) => ctx.push_clip_rect(r),
                Op::PushLayer {
                    clip,
                    blend,
                    opacity,
                    filter,
                } => ctx.push_layer(
                    clip.map(|c| &self.paths[c as usize]),
                    *blend,
                    *opacity,
                    None,
                    filter.clone(),
                ),
                Op::PopClip => ctx.pop_clip(),
                Op::PopLayer => ctx.pop_layer(),
            }
        }
    }
}

/// A `Canvas` that records operations into a [`DisplayList`].
pub(crate) struct Recorder {
    items: Vec<Item>,
    paths: Vec<BezPath>,
    /// Open pushes: `(item_index, union_of_drawn_bboxes, is_layer)`.
    open: Vec<(usize, Rect, bool)>,
    width: u16,
    height: u16,
    transform: Affine,
    fill: Fill,
    stroke: Stroke,
    blend: BlendMode,
    settings: RenderSettings,
    images: HashSet<usize>,
    bytes: usize,
    max_bytes: usize,
    /// Why the page can't be recorded completely, if anything was skipped.
    pub(crate) unsupported: Option<&'static str>,
    /// Ran past `max_bytes`.
    pub(crate) truncated: bool,
    /// Nothing recorded was made at this scale's pixels (`DisplayList::serves`).
    scale_free: bool,
    /// The smallest glyph that could be hinted, in pixels to the em.
    min_ppem: f64,
}

impl Recorder {
    pub(crate) fn new(width: u16, height: u16, max_bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            paths: Vec::new(),
            open: Vec::new(),
            width,
            height,
            transform: Affine::IDENTITY,
            fill: Fill::NonZero,
            stroke: Stroke::default(),
            blend: BlendMode::default(),
            settings: RenderSettings {
                num_threads: 0,
                ..RenderSettings::default()
            },
            images: HashSet::new(),
            bytes: 0,
            max_bytes,
            unsupported: None,
            truncated: false,
            scale_free: true,
            min_ppem: f64::INFINITY,
        }
    }

    /// Close any clips/layers left open (e.g. after `StopRender` or truncation) so the recorded
    /// list stays balanced and replayable.
    pub(crate) fn close_open_groups(&mut self) {
        while let Some((i, drawn, is_layer)) = self.open.pop() {
            let pop_op = if is_layer { Op::PopLayer } else { Op::PopClip };
            let end = self.items.len() as u32;
            self.items.push(Item {
                op: pop_op,
                bbox: EVERYTHING,
                end,
            });
            self.bytes = self.bytes.saturating_add(std::mem::size_of::<Item>());
            let item = &mut self.items[i];
            item.end = end;
            let shown = item.bbox.intersect(drawn);
            item.bbox = shown;
            if shown.x0 <= shown.x1
                && shown.y0 <= shown.y1
                && let Some((_, u, _)) = self.open.last_mut()
            {
                *u = u.union(shown);
            }
        }
    }

    /// Finish recording, returning partial content cleanly even after `StopRender` or truncation.
    pub(crate) fn finish_partial(mut self) -> DisplayList {
        self.close_open_groups();
        let scale_free = self.scale_free && self.unsupported.is_none() && !self.truncated;
        DisplayList {
            items: self.items,
            paths: self.paths,
            width: self.width,
            height: self.height,
            bytes: self.bytes,
            scale_free,
            min_ppem: self.min_ppem,
            unsupported: self.unsupported,
            truncated: self.truncated,
        }
    }

    fn live(&self) -> bool {
        self.unsupported.is_none() && !self.truncated
    }

    fn account(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            self.truncated = true;
        }
    }

    fn push_item(&mut self, op: Op, bbox: Rect) {
        let i = self.items.len() as u32;
        self.items.push(Item { op, bbox, end: i });
        self.account(std::mem::size_of::<Item>());
    }

    fn add_path(&mut self, p: &BezPath) -> u32 {
        self.account(
            p.elements()
                .len()
                .saturating_mul(std::mem::size_of::<PathEl>())
                .saturating_add(32),
        );
        self.paths.push(p.clone());
        (self.paths.len() - 1) as u32
    }

    fn state(&mut self, op: Op) {
        if self.live() {
            self.push_item(op, EVERYTHING);
        }
    }

    fn draw(&mut self, op: Op, bbox: Rect) {
        let bbox = if bbox.is_finite() { bbox } else { EVERYTHING };
        if let Some((_, u, _)) = self.open.last_mut() {
            *u = u.union(bbox);
        }
        self.push_item(op, bbox);
    }

    fn device_bbox(&self, r: Rect) -> Rect {
        self.transform.transform_rect_bbox(r)
    }

    fn stroke_bbox(&self, r: Rect) -> Rect {
        let [a, b, c, d, ..] = self.transform.as_coeffs();
        let s = (a * d - b * c).abs().sqrt();
        let w = self.stroke.width * s * 0.5 * self.stroke.miter_limit.max(1.0) + 2.0;
        self.device_bbox(r).inflate(w, w)
    }

    fn push_group(&mut self, op: Op, clip: Option<Rect>, is_layer: bool) {
        let i = self.items.len();
        self.push_item(op, clip.unwrap_or(EVERYTHING));
        self.open.push((i, NOTHING, is_layer));
    }

    fn pop_group(&mut self, op: Op) {
        let Some((i, drawn, _)) = self.open.pop() else {
            self.unsupported = Some("unbalanced group");
            return;
        };
        let end = self.items.len() as u32;
        self.push_item(op, EVERYTHING);
        // A group shows at most what it drew, inside its clip.
        let item = &mut self.items[i];
        item.end = end;
        let shown = item.bbox.intersect(drawn);
        item.bbox = shown;
        if shown.x0 <= shown.x1
            && shown.y0 <= shown.y1
            && let Some((_, u, _)) = self.open.last_mut()
        {
            *u = u.union(shown);
        }
    }
}

impl Canvas for Recorder {
    fn width(&self) -> u16 {
        self.width
    }
    fn height(&self) -> u16 {
        self.height
    }
    fn set_transform(&mut self, t: Affine) {
        self.transform = t;
        self.state(Op::Transform(t));
    }
    fn transform(&self) -> &Affine {
        &self.transform
    }
    fn set_fill_rule(&mut self, f: Fill) {
        self.fill = f;
        self.state(Op::FillRule(f));
    }
    fn fill_rule(&self) -> &Fill {
        &self.fill
    }
    fn set_paint_dyn(&mut self, p: PaintType) {
        if let PaintType::Image(img) = &p
            && let ImageSource::Pixmap(px) = &img.image
            && self.images.insert(Arc::as_ptr(px) as usize)
        {
            self.account(px.width() as usize * px.height() as usize * 4);
        }
        let op = match p {
            PaintType::Solid(c) => Op::Solid(c),
            p => {
                self.account(std::mem::size_of::<PaintType>());
                Op::Paint(Box::new(p))
            }
        };
        self.state(op);
    }
    fn set_paint_transform(&mut self, t: Affine) {
        self.state(Op::PaintTransform(t));
    }
    fn set_gradient_transform(&mut self, inverse: Affine, gradient: Affine) {
        self.account(std::mem::size_of::<(Affine, Affine)>());
        self.state(Op::GradientTransform(Box::new((inverse, gradient))));
    }
    fn set_stroke_spec(&mut self, s: &super::path::StrokeSpec) {
        self.stroke = s.stroke(&self.transform);
        self.account(std::mem::size_of::<super::path::StrokeSpec>());
        self.state(Op::StrokeSpec(Box::new(s.clone())));
    }
    fn set_stroke(&mut self, s: Stroke) {
        self.stroke = s.clone();
        self.account(std::mem::size_of::<Stroke>());
        self.state(Op::Stroke(Box::new(s)));
    }
    fn stroke(&self) -> &Stroke {
        &self.stroke
    }
    fn set_blend_mode(&mut self, b: BlendMode) {
        self.blend = b;
        self.state(Op::Blend(b));
    }
    fn blend_mode(&self) -> BlendMode {
        self.blend
    }
    fn set_tint(&mut self, t: Option<Tint>) {
        self.state(Op::Tint(t));
    }
    fn set_aliasing_threshold(&mut self, a: Option<u8>) {
        self.state(Op::Aliasing(a));
    }
    fn fill_path(&mut self, p: &BezPath) {
        if self.live() {
            let bbox = self.device_bbox(p.bounding_box()).inflate(1.0, 1.0);
            let i = self.add_path(p);
            self.draw(Op::Fill(i), bbox);
        }
    }
    fn fill_segment(&mut self, ends: [Point; 2], outline: &BezPath) {
        if self.live() {
            let bbox = self.device_bbox(outline.bounding_box()).inflate(1.0, 1.0);
            let i = self.add_path(outline);
            self.draw(Op::FillSegment(i, ends), bbox);
        }
    }
    fn stroke_path(&mut self, p: &BezPath) {
        if self.live() {
            let bbox = self.stroke_bbox(p.bounding_box());
            let i = self.add_path(p);
            self.draw(Op::StrokePath(i), bbox);
        }
    }
    fn fill_rect(&mut self, r: &Rect) {
        if self.live() {
            let bbox = self.device_bbox(*r).inflate(1.0, 1.0);
            self.draw(Op::FillRect(*r), bbox);
        }
    }
    fn push_clip_path(&mut self, p: &BezPath) {
        if self.live() {
            let bbox = self.device_bbox(p.bounding_box()).inflate(1.0, 1.0);
            let i = self.add_path(p);
            self.push_group(Op::PushClipPath(i), Some(bbox), false);
        }
    }
    fn push_clip_rect(&mut self, r: &Rect) {
        if self.live() {
            let bbox = self.device_bbox(*r).inflate(1.0, 1.0);
            self.push_group(Op::PushClipRect(*r), Some(bbox), false);
        }
    }
    fn pop_clip(&mut self) {
        if self.live() {
            self.pop_group(Op::PopClip);
        }
    }
    fn push_layer(
        &mut self,
        clip: Option<&BezPath>,
        blend: Option<BlendMode>,
        opacity: Option<f32>,
        mask: Option<Mask>,
        filter: Option<Filter>,
    ) {
        if mask.is_some() {
            self.unsupported("mask layer");
        }
        if filter.is_some() {
            self.unsupported("filter layer");
        }
        if self.live() {
            let bbox = clip.map(|c| self.device_bbox(c.bounding_box()).inflate(1.0, 1.0));
            let clip = clip.map(|c| self.add_path(c));
            self.push_group(
                Op::PushLayer {
                    clip,
                    blend,
                    opacity,
                    filter,
                },
                bbox,
                true,
            );
        }
    }
    fn pop_layer(&mut self) {
        if self.live() {
            self.pop_group(Op::PopLayer);
        }
    }
    fn set_mask(&mut self, _m: Mask) {
        self.unsupported("soft mask");
    }
    fn reset_mask(&mut self) {
        self.state(Op::ResetMask);
    }
    fn reset_filter_effect(&mut self) {
        self.state(Op::ResetFilter);
    }
    fn take_current_state(&mut self) {
        self.state(Op::TakeState);
    }
    fn render_settings(&self) -> &RenderSettings {
        &self.settings
    }
    fn flush(&mut self) {}
    fn render_to(&mut self, _pix: &mut Pixmap, _res: &mut Resources) {}
    fn recording(&self) -> bool {
        true
    }
    fn unsupported(&mut self, what: &'static str) {
        if self.unsupported.is_none() {
            self.unsupported = Some(what);
        }
    }
    fn scale_bound(&mut self) {
        self.scale_free = false;
    }
    fn cannot_hold(&mut self, bytes: usize) -> bool {
        if self.bytes.saturating_add(bytes) > self.max_bytes {
            self.truncated = true;
        }
        !self.live()
    }
    fn record_glyph(&mut self, g: GlyphOp, ppem: Option<f64>) {
        if let Some(p) = ppem {
            self.min_ppem = self.min_ppem.min(p);
        }
        if !self.live() {
            return;
        }
        if let GlyphAt::Bitmap(c, ..) = &g.at
            && self.images.insert(Arc::as_ptr(c.pixmap()) as usize)
        {
            self.account(c.bytes());
        }
        self.account(std::mem::size_of::<GlyphOp>());
        let bbox = g.bbox();
        self.draw(Op::Glyph(Box::new(g)), bbox);
    }
}
