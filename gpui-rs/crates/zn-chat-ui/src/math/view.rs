//! GPUI elements for baseline-aligned inline formulas and scrollable display formulas.

use std::sync::Arc;
use std::time::Duration;

use ely_core::{
    buttons::{ButtonVariant, IconButton},
    motion,
    primitives::{Icon, IconName, Tooltip},
    theme::{ActiveTheme, ControlSize, IconSize, Radius, TextSize},
};
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClipboardItem, Corners, Element, ElementId,
    GlobalElementId, Hsla, InspectorElementId, InteractiveElement as _, IntoElement, LayoutId,
    ParentElement as _, Pixels, RenderOnce, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Style, Styled as _, Task, TextRun, Window, accesskit, canvas,
    div, point, px, size,
};

use super::cache::{
    RasterKey, claim_in_flight, drain_evicted_images, get_rasterized, insert_rasterized,
    make_raster_key, release_in_flight, try_rasterize_sync,
};
use super::raster::{PreparedFormula, RasterizedFormula, estimated_metrics, rasterize_prepared};

/// KaTeX Main font x-height in em (`ratex-font/src/metrics.rs`).
const KATEX_X_HEIGHT_EM: f32 = 0.431;
/// Fallback ratio when a font does not expose x-height metrics.
const FALLBACK_OPTICAL_RATIO: f32 = 1.16;
/// Slight optical bump for standalone display equations over body text.
const DISPLAY_SIZE_FACTOR: f32 = 1.10;
/// Duration of the checkmark confirmation after copying a display formula.
const COPY_CONFIRM: Duration = Duration::from_millis(1400);

/// Computes the math em size (in logical pixels) that matches the surrounding font's optical x-height.
pub(crate) fn optical_math_em_px(text_size: Pixels, window: &Window) -> f32 {
    let font = window.text_style().font();
    let ts = text_size.as_f32().max(1.0);
    let font_id = window.text_system().resolve_font(&font);
    let x_h = window.text_system().x_height(font_id, text_size).as_f32();
    if x_h.is_finite() && x_h > 0.5 {
        (x_h / KATEX_X_HEIGHT_EM).clamp(ts * 1.0, ts * 1.24)
    } else {
        ts * FALLBACK_OPTICAL_RATIO
    }
}

/// Computes the text baseline distance from the top of a `line_height` text box, using the
/// exact same shaping metrics that GPUI's `StyledText` paints with.
pub(crate) fn text_baseline_from_top(
    text_size: Pixels,
    line_height: Pixels,
    window: &Window,
) -> f32 {
    let font = window.text_style().font();
    let run = TextRun {
        len: 1,
        font,
        ..TextRun::default()
    };
    let shaped = window
        .text_system()
        .shape_line(SharedString::from("x"), text_size, &[run], None);
    let ascent = shaped.ascent.as_f32();
    let descent = shaped.descent.as_f32();
    let lh = line_height.as_f32();
    if ascent.is_finite() && descent.is_finite() && ascent > 0.0 {
        (lh + ascent - descent) * 0.5
    } else {
        // Fallback for headless test text systems with zero metrics.
        ((lh - text_size.as_f32()) * 0.5 + text_size.as_f32() * 0.80).clamp(0.0, lh)
    }
}

/// Computes the symmetric inline box height and baseline position so an inline formula shares
/// the exact text baseline under `items_center()` and expands tall lines without overlapping
/// adjacent lines.
pub(crate) fn inline_box_geometry(
    line_height: f32,
    text_baseline: f32,
    formula_above: f32,
    formula_below: f32,
) -> (f32, f32) {
    let avail_above = text_baseline.max(0.0);
    let avail_below = (line_height - text_baseline).max(0.0);
    let extra = (formula_above - avail_above)
        .max(formula_below - avail_below)
        .max(0.0);
    let box_height = line_height + 2.0 * extra;
    let box_baseline = text_baseline + extra;
    (box_height, box_baseline)
}

/// Starts background rasterization for `key` if not already in flight, refreshing the window on finish.
fn ensure_background_raster(
    key: RasterKey,
    prepared: Arc<PreparedFormula>,
    em_px: f32,
    scale: f32,
    window: &mut Window,
    cx: &mut App,
) {
    if !claim_in_flight(&key) {
        return;
    }
    let svg_renderer = cx.svg_renderer();
    let bg = cx.background_executor().clone();
    window
        .spawn(cx, async move |cx| {
            let key_bg = key.clone();
            let result = bg
                .spawn(async move {
                    let rendered =
                        rasterize_prepared(&prepared, em_px, scale, svg_renderer).map(Arc::new);
                    if let Some(ref r) = rendered {
                        insert_rasterized(key_bg.clone(), r.clone());
                    }
                    release_in_flight(&key_bg);
                    rendered.is_some()
                })
                .await;
            if result {
                let _ = cx.update(|window, _| {
                    window.refresh();
                });
            }
        })
        .detach();
}

/// Inline formula element that aligns its TeX baseline to the surrounding words' baseline.
pub(crate) struct InlineMathElement {
    id: ElementId,
    tex: SharedString,
    label: SharedString,
    prepared: Arc<PreparedFormula>,
    text_size: Pixels,
    line_height: Pixels,
    fg: Hsla,
    bg: Hsla,
}

impl InlineMathElement {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: SharedString,
        tex: SharedString,
        label: SharedString,
        prepared: Arc<PreparedFormula>,
        text_size: Pixels,
        line_height: Pixels,
        fg: Hsla,
        bg: Hsla,
    ) -> Self {
        Self {
            id: ElementId::Name(id),
            tex,
            label,
            prepared,
            text_size,
            line_height,
            fg,
            bg,
        }
    }
}

pub(crate) struct InlineLayoutState {
    raster: Option<Arc<RasterizedFormula>>,
    em_px: f32,
    scale: f32,
    natural_width: f32,
    box_height: f32,
    box_baseline: f32,
    formula_above: f32,
    formula_height: f32,
}

impl Element for InlineMathElement {
    type RequestLayoutState = InlineLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Math)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        node.set_label(self.label.to_string());
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        drain_evicted_images(cx);
        let scale = window.scale_factor();
        let em_px = optical_math_em_px(self.text_size, window);
        let key = make_raster_key(self.tex.clone(), false, self.fg, self.bg, em_px, scale);

        let raster = get_rasterized(&key)
            .or_else(|| try_rasterize_sync(&key, &self.prepared, em_px, scale, cx.svg_renderer()));
        if raster.is_none() {
            ensure_background_raster(key, self.prepared.clone(), em_px, scale, window, cx);
        }

        let (natural_width, formula_above, formula_below, formula_height) = match &raster {
            Some(r) => (
                r.logical_width,
                r.baseline_from_top,
                r.below_baseline,
                r.logical_height,
            ),
            None => {
                let (w, a, b) = estimated_metrics(&self.prepared, em_px, scale);
                (w, a, b, a + b)
            }
        };

        let text_base = text_baseline_from_top(self.text_size, self.line_height, window);
        let (box_height, box_baseline) = inline_box_geometry(
            self.line_height.as_f32(),
            text_base,
            formula_above,
            formula_below,
        );

        let mut style = Style::default();
        style.size.width = px(natural_width).into();
        style.size.height = px(box_height).into();
        style.max_size.width = gpui::relative(1.0).into();
        style.flex_shrink = 0.0;
        let layout_id = window.request_layout(style, [], cx);

        (
            layout_id,
            InlineLayoutState {
                raster,
                em_px,
                scale,
                natural_width,
                box_height,
                box_baseline,
                formula_above,
                formula_height,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(raster) = &state.raster else {
            // Subtle reserved slot while a large inline formula finishes in the background.
            let placeholder_h = (state.em_px * 0.85).min(state.box_height);
            let y = bounds.origin.y + px((state.box_baseline - placeholder_h * 0.85).max(0.0));
            window.paint_quad(gpui::fill(
                Bounds::new(
                    point(bounds.origin.x, y),
                    size(bounds.size.width, px(placeholder_h)),
                ),
                cx.theme().colors.fg_muted.opacity(0.10),
            ));
            return;
        };

        let avail_w = bounds.size.width.as_f32();
        let fit = if state.natural_width > 0.0 && avail_w < state.natural_width {
            (avail_w / state.natural_width).clamp(0.25, 1.0)
        } else {
            1.0
        };
        let draw_w = state.natural_width * fit;
        let draw_h = state.formula_height * fit;
        let scaled_above = state.formula_above * fit;

        // Snap image origin to device pixels so horizontal fraction bars stay crisp at all scales.
        let scale = state.scale.max(1.0);
        let raw_x = bounds.origin.x.as_f32();
        let raw_y = bounds.origin.y.as_f32() + (state.box_baseline - scaled_above);
        let snap = |v: f32| (v * scale).round() / scale;
        let img_bounds = Bounds::new(
            point(px(snap(raw_x)), px(snap(raw_y))),
            size(px(draw_w), px(draw_h)),
        );

        let _ = window.paint_image(
            img_bounds,
            img_bounds,
            Corners::default(),
            raster.image.clone(),
            0,
            false,
        );
    }
}

/// Standalone formula picture painted inside a display math block.
struct DisplayPictureElement {
    id: ElementId,
    tex: SharedString,
    prepared: Arc<PreparedFormula>,
    fg: Hsla,
    bg: Hsla,
}

struct DisplayPictureState {
    raster: Option<Arc<RasterizedFormula>>,
    scale: f32,
    width: f32,
    height: f32,
}

impl Element for DisplayPictureElement {
    type RequestLayoutState = DisplayPictureState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        drain_evicted_images(cx);
        let scale = window.scale_factor();
        let base_text = cx
            .theme()
            .text_size(TextSize::Base)
            .to_pixels(window.rem_size());
        let em_px = optical_math_em_px(base_text, window) * DISPLAY_SIZE_FACTOR;
        let key = make_raster_key(self.tex.clone(), true, self.fg, self.bg, em_px, scale);

        let raster = get_rasterized(&key)
            .or_else(|| try_rasterize_sync(&key, &self.prepared, em_px, scale, cx.svg_renderer()));
        if raster.is_none() {
            ensure_background_raster(key, self.prepared.clone(), em_px, scale, window, cx);
        }

        let (width, height) = match &raster {
            Some(r) => (r.logical_width, r.logical_height),
            None => {
                let (w, a, b) = estimated_metrics(&self.prepared, em_px, scale);
                (w, a + b)
            }
        };

        let mut style = Style::default();
        style.size.width = px(width).into();
        style.size.height = px(height).into();
        style.flex_shrink = 0.0;
        let layout_id = window.request_layout(style, [], cx);

        (
            layout_id,
            DisplayPictureState {
                raster,
                scale,
                width,
                height,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(raster) = &state.raster else {
            window.paint_quad(gpui::fill(bounds, cx.theme().colors.fg_muted.opacity(0.08)));
            return;
        };

        let scale = state.scale.max(1.0);
        let snap = |v: f32| (v * scale).round() / scale;
        let img_bounds = Bounds::new(
            point(
                px(snap(bounds.origin.x.as_f32())),
                px(snap(bounds.origin.y.as_f32())),
            ),
            size(px(state.width), px(state.height)),
        );
        let _ = window.paint_image(
            img_bounds,
            img_bounds,
            Corners::default(),
            raster.image.clone(),
            0,
            false,
        );
    }
}

#[derive(Default)]
struct CopyState {
    count: u32,
    _reset: Option<Task<()>>,
}

/// Centered, horizontally scrollable display formula with a quiet copy button.
#[derive(IntoElement)]
pub(crate) struct DisplayMathView {
    id: SharedString,
    tex: SharedString,
    label: SharedString,
    prepared: Arc<PreparedFormula>,
    fg: Hsla,
    bg: Hsla,
    #[cfg(test)]
    test_scroll_handle: Option<ScrollHandle>,
}

impl DisplayMathView {
    pub(crate) fn new(
        id: SharedString,
        tex: SharedString,
        label: SharedString,
        prepared: Arc<PreparedFormula>,
        fg: Hsla,
        bg: Hsla,
    ) -> Self {
        Self {
            id,
            tex,
            label,
            prepared,
            fg,
            bg,
            #[cfg(test)]
            test_scroll_handle: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_scroll_handle(mut self, handle: ScrollHandle) -> Self {
        self.test_scroll_handle = Some(handle);
        self
    }
}

impl RenderOnce for DisplayMathView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let group_name = SharedString::from(format!("{}-math-grp", self.id));

        #[cfg(test)]
        let test_override = self.test_scroll_handle;
        let scroll_handle = window.use_keyed_state(
            (ElementId::Name(self.id.clone()), "math-scroll"),
            cx,
            |_, _| {
                #[cfg(test)]
                if let Some(h) = test_override {
                    return h;
                }
                ScrollHandle::new()
            },
        );
        let handle = scroll_handle.read(cx).clone();

        let copy_state = window.use_keyed_state(
            (ElementId::Name(self.id.clone()), "math-copy"),
            cx,
            |_, _| CopyState::default(),
        );
        let copied = copy_state.read(cx)._reset.is_some();
        let copy_count = copy_state.read(cx).count;

        let theme = cx.theme();
        let colors = theme.colors.clone();
        let radius = theme.radius(Radius::Sm);
        let control_h = theme.control_height(ControlSize::Sm);

        let picture = DisplayPictureElement {
            id: ElementId::Name(SharedString::from(format!("{}-pic", self.id))),
            tex: self.tex.clone(),
            prepared: self.prepared,
            fg: self.fg,
            bg: self.bg,
        };

        let copy_tex = self.tex.clone();
        let copy_btn_id = SharedString::from(format!("{}-copy", self.id));
        let copy_control: AnyElement = if copied {
            let check = Icon::new(IconName::Check)
                .size(IconSize::Sm)
                .color(colors.success)
                .with_animation(
                    ("math-copied", copy_count),
                    Animation::new(motion::duration(motion::FAST, cx))
                        .with_easing(motion::ease_out_cubic),
                    |icon, t| icon.rotate(gpui::radians((1.0 - t) * -0.5)),
                );
            div()
                .id(copy_btn_id)
                .size(control_h)
                .flex()
                .items_center()
                .justify_center()
                .tooltip(Tooltip::text(zn_ui_theme::tr(
                    zn_i18n::MsgId::ChatDiagramCopied,
                )))
                .child(check)
                .into_any_element()
        } else {
            IconButton::new(copy_btn_id, IconName::Copy)
                .variant(ButtonVariant::Ghost)
                .size(ControlSize::Sm)
                .tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChatMathCopyFormula))
                .on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_tex.to_string()));
                    let weak = copy_state.downgrade();
                    let reset = window.spawn(cx, async move |cx| {
                        cx.background_executor().timer(COPY_CONFIRM).await;
                        let _ = cx.update(|_, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s._reset = None;
                                cx.notify();
                            });
                        });
                    });
                    copy_state.update(cx, |s, cx| {
                        s.count += 1;
                        s._reset = Some(reset);
                        cx.notify();
                    });
                })
                .into_any_element()
        };

        // Two flex_1 spacers directly inside the horizontal flex scroll container center formulas
        // narrower than the pane while keeping wide formulas flush left with positive max_offset.x.
        let scroll_viewport = div()
            .id(SharedString::from(format!("{}-scroll", self.id)))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&handle)
            .pt(px(6.))
            .pb(px(9.))
            .px(px(8.))
            .child(div().flex_1())
            .child(picture)
            .child(div().flex_1());

        // Paint the subtle horizontal scroll indicator directly after layout so it shows on
        // the first frame whenever the formula overflows the pane.
        let handle_paint = handle;
        let thumb_color = colors.fg_muted.opacity(0.42);
        let h_scrollbar = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let vp = f32::from(handle_paint.bounds().size.width);
                let max_x = f32::from(handle_paint.max_offset().x).max(0.0);
                if vp <= 16.0 || max_x <= 1.0 {
                    return;
                }
                let scroll_x = (-f32::from(handle_paint.offset().x)).clamp(0.0, max_x);
                let track_w = bounds.size.width.as_f32().max(0.0);
                let content_w = vp + max_x;
                let thumb_w = (track_w * vp / content_w).clamp(24.0_f32.min(track_w), track_w);
                let travel = (track_w - thumb_w).max(0.0);
                let frac = (scroll_x / max_x).clamp(0.0, 1.0);
                let left = bounds.origin.x + px(frac * travel);
                window.paint_quad(gpui::PaintQuad {
                    bounds: Bounds::new(point(left, bounds.origin.y), size(px(thumb_w), px(3.0))),
                    corner_radii: Corners::all(px(1.5)),
                    ..gpui::fill(bounds, thumb_color)
                });
            },
        )
        .absolute()
        .bottom(px(2.))
        .left(px(8.))
        .right(px(8.))
        .h(px(3.));

        let viewport_wrap = div()
            .flex_1()
            .min_w_0()
            .relative()
            .child(scroll_viewport)
            .child(h_scrollbar);

        let copy_slot = div()
            .flex_none()
            .self_start()
            .pt(px(3.))
            .pr(px(3.))
            .rounded(radius)
            .opacity(if copied { 1.0 } else { 0.45 })
            .group_hover(group_name.clone(), |s| s.opacity(1.0))
            .hover(|s| s.opacity(1.0))
            .child(copy_control);

        div()
            .id(self.id)
            .group(group_name)
            .role(Role::Math)
            .aria_label(self.label)
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .my(px(2.))
            .child(viewport_wrap)
            .child(copy_slot)
    }
}
