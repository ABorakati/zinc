// Adapted from hayro 0.10.0 (Laurenz Stampfl) and anomalyco/darkline
// (`crates/core/src/hayro/render/tiling.rs`).
// Licensed under Apache-2.0 OR MIT.

use super::Renderer;
use hayro::hayro_interpret::pattern::TilingPattern;
use hayro::hayro_interpret::util::x_y_advances;
use hayro::kurbo::{Affine, Rect};
use hayro::vello_cpu::peniko::{self, ImageQuality, ImageSampler};
use hayro::vello_cpu::{Image, ImageSource, Pixmap, Resources};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

/// Maximum cells drawn per axis so a huge `/BBox` cannot trigger billions of empty-cell
/// interpretations that bypass the drawing budget.
const MAX_TILE_COPIES_PER_AXIS: i32 = 32;

impl Renderer<'_> {
    pub(crate) fn tiling_paint(&self, t: &TilingPattern<'_>, area: Rect) -> (Image, Affine) {
        let area = t.matrix.inverse().transform_rect_bbox(area);
        let (x_advance, y_advance) = x_y_advances(&t.matrix);
        let x = TileAxis::new(
            x_advance.length(),
            t.bbox.x0..t.bbox.x1,
            t.x_step,
            area.x0..area.x1,
        );
        let y = TileAxis::new(
            y_advance.length(),
            t.bbox.y0..t.bbox.y1,
            t.y_step,
            area.y0..area.y1,
        );

        let image = Image {
            image: ImageSource::Pixmap(Arc::new(self.render_tiling(t, &x, &y))),
            sampler: ImageSampler {
                x_extend: x.extend,
                y_extend: y.extend,
                quality: if self.global.aliasing_threshold.is_some() {
                    ImageQuality::Low
                } else {
                    ImageQuality::Medium
                },
                alpha: t.opacity,
            },
        };
        let transform = t.matrix
            * Affine::translate((x.start, y.start))
            * Affine::scale_non_uniform(1.0 / x.scale, 1.0 / y.scale);

        (image, transform)
    }

    fn render_tiling(&self, t: &TilingPattern<'_>, x: &TileAxis, y: &TileAxis) -> Pixmap {
        let to_texture =
            Affine::scale_non_uniform(x.scale, y.scale) * Affine::translate((-x.start, -y.start));
        let mut ctx = self.child_context(x.size, y.size);
        let mut renderer = Renderer::new(&mut ctx, self.global);
        renderer.theme = self.theme;
        renderer.page_area = self.page_area;
        renderer.page_extent = self.page_extent;
        renderer.highlight_depth = usize::from(self.is_highlight());
        renderer.in_glyph_run = self.in_glyph_run;
        renderer.inside_pattern = true;

        for j in y.copies.clone() {
            for i in x.copies.clone() {
                if self.global.guard.charge(1) {
                    break;
                }
                let offset = Affine::translate((f64::from(i) * x.step, f64::from(j) * y.step));
                t.interpret(&mut renderer, to_texture * offset);
            }
        }

        let mut pixmap = Pixmap::new(x.size, y.size);
        ctx.flush();
        ctx.render(&mut pixmap, &mut Resources::default());

        pixmap
    }
}

struct TileAxis {
    start: f64,
    scale: f64,
    size: u16,
    step: f64,
    copies: RangeInclusive<i32>,
    extend: peniko::Extend,
}

impl TileAxis {
    fn new(scale: f64, cell: Range<f64>, step: f32, area: Range<f64>) -> Self {
        let step = f64::from(step.abs());
        let width = cell.end - cell.start;
        let visible = (area.end - area.start).max(0.0);
        let repeat = visible >= step;

        let scale = (step * scale).round().max(1.0) / step;

        if repeat {
            let from = (-width / step).floor() as i32 + 1;
            Self {
                start: cell.start,
                scale,
                // Clamp to u16::MAX so oversized cells never wrap around.
                size: (step * scale).round().max(1.0).min(f64::from(u16::MAX)) as u16,
                step,
                copies: from.max(-(MAX_TILE_COPIES_PER_AXIS - 1))..=0,
                extend: peniko::Extend::Repeat,
            }
        } else {
            let start = cell.start + ((area.start - cell.start) * scale).floor() / scale;
            let to = ((area.end - cell.start) / step).floor() as i32;

            Self {
                start,
                scale,
                size: ((area.end - start) * scale)
                    .ceil()
                    .max(1.0)
                    .min(f64::from(u16::MAX)) as u16,
                step,
                copies: (((area.start - cell.end) / step).ceil() as i32)
                    .max(to.saturating_sub(MAX_TILE_COPIES_PER_AXIS - 1))
                    ..=to,
                extend: peniko::Extend::Pad,
            }
        }
    }
}
