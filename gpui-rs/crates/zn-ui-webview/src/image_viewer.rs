//! Simple in-app viewer for image attachments (PNG, JPEG, GIF, TIFF, WebP, BMP and SVG).
//!
//! The picture fits the window by default. The toolbar and the keyboard zoom in and out, jump to
//! actual size (100%) or back to fit; a zoomed picture can be moved by dragging or scrolling.
//! Images GPUI cannot decode show a plain message with an "Open in default app" button.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Context, Entity, FocusHandle, Focusable, FontWeight, ImageSource, ImgResourceLoader,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit,
    ParentElement, PinchEvent, Render, RenderImage, Resource, ScrollEvent, SharedString, Styled,
    TouchPhase, Window, canvas, div, img, prelude::*, px,
};
use zn_ui_state::AppState;
use zn_ui_theme::bidi::{auto_bidi, safe_truncate_chars};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, card_surface, icon, icon_button, v_divider};

const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 32.0;
const STEP: f32 = 1.25;

/// Next zoom level when stepping in (`factor > 1`) or out (`factor < 1`), kept in range.
pub fn clamp_image_zoom(zoom: f32) -> f32 {
    zoom.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Scale that makes an `iw` x `ih` picture fit a `vw` x `vh` window without enlarging it.
pub fn fit_scale(iw: f32, ih: f32, vw: f32, vh: f32) -> f32 {
    if iw <= 0.0 || ih <= 0.0 || vw <= 0.0 || vh <= 0.0 {
        return 1.0;
    }
    (vw / iw).min(vh / ih).min(1.0)
}

/// In-app image tab.
pub struct ImageViewerView {
    tab_id: String,
    title: String,
    file_path: Option<String>,
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    /// `None` fits the picture to the window; `Some(s)` shows it at `s` times its own size.
    zoom: Option<f32>,
    /// Offset of the picture from the window centre, in pixels.
    pan: (f32, f32),
    drag_last: Option<(f32, f32)>,
    /// Size of the picture area, written while painting.
    viewport: Rc<Cell<(f32, f32)>>,
    /// Natural size of the picture once decoded.
    natural: Option<(f32, f32)>,
    took_focus: bool,
}

impl ImageViewerView {
    pub fn new(
        tab_id: String,
        title: String,
        file_path: Option<String>,
        state: Entity<AppState>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            tab_id,
            title,
            file_path,
            state,
            focus_handle: cx.focus_handle(),
            zoom: None,
            pan: (0.0, 0.0),
            drag_last: None,
            viewport: Rc::new(Cell::new((0.0, 0.0))),
            natural: None,
            took_focus: false,
        }
    }

    fn effective_scale(&self) -> f32 {
        let (vw, vh) = self.viewport.get();
        match (self.zoom, self.natural) {
            (Some(z), _) => z,
            (None, Some((iw, ih))) => fit_scale(iw, ih, vw, vh),
            (None, None) => 1.0,
        }
    }

    fn clamp_pan(&mut self) {
        let (vw, vh) = self.viewport.get();
        let Some((iw, ih)) = self.natural else {
            return;
        };
        let s = self.effective_scale();
        let max_x = ((iw * s - vw) / 2.0).max(0.0);
        let max_y = ((ih * s - vh) / 2.0).max(0.0);
        self.pan.0 = self.pan.0.clamp(-max_x, max_x);
        self.pan.1 = self.pan.1.clamp(-max_y, max_y);
    }

    fn zoom_by(&mut self, factor: f32) {
        let current = self.effective_scale();
        let next = clamp_image_zoom(current * factor);
        if current > 0.0 {
            let k = next / current;
            self.pan = (self.pan.0 * k, self.pan.1 * k);
        }
        self.zoom = Some(next);
        self.clamp_pan();
    }

    fn fit(&mut self) {
        self.zoom = None;
        self.pan = (0.0, 0.0);
    }

    fn actual_size(&mut self) {
        self.zoom = Some(1.0);
        self.pan = (0.0, 0.0);
    }

    fn open_in_default_app(&self, cx: &mut Context<Self>) {
        if let Some(path) = self.file_path.clone() {
            self.state.update(cx, |st, cx| {
                st.open_with_default_app(Path::new(&path), cx);
            });
        }
    }

    /// Test hook: the chosen zoom (`None` while the picture is fitted to the window).
    #[doc(hidden)]
    pub fn zoom_for_test(&self) -> Option<f32> {
        self.zoom
    }

    /// The zoom keys (Ctrl/Cmd with +, - and 0). Returns `true` when the key was one of them.
    pub fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let m = &ev.keystroke.modifiers;
        if !(m.control || m.platform) || m.alt {
            return false;
        }
        match ev.keystroke.key.as_str() {
            "=" | "+" | "plus" => self.zoom_by(STEP),
            "-" | "minus" => self.zoom_by(1.0 / STEP),
            "0" => self.fit(),
            // Ctrl+1 is left alone: it goes to the first tab.
            _ => return false,
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        let d = ev.delta.pixel_delta(px(20.));
        let (dx, dy): (f32, f32) = (d.x.into(), d.y.into());
        if ev.modifiers.control || ev.modifiers.platform {
            if dy != 0.0 {
                let steps = (dy / 40.0).clamp(-3.0, 3.0);
                self.zoom_by(STEP.powf(steps));
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let before = self.pan;
        self.pan = (self.pan.0 + dx, self.pan.1 + dy);
        self.clamp_pan();
        if self.pan != before {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn on_pinch(&mut self, ev: &PinchEvent, cx: &mut Context<Self>) {
        if ev.phase == TouchPhase::Moved && ev.delta.is_finite() && ev.delta != 0.0 {
            let factor = ev.delta.clamp(-0.6, 0.6).exp();
            self.zoom_by(factor);
            cx.notify();
        }
        cx.stop_propagation();
    }
}

impl Focusable for ImageViewerView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ImageViewerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx
            .try_global::<ThemeTokens>()
            .cloned()
            .unwrap_or_default();
        if !self.took_focus {
            self.took_focus = true;
            window.focus(&self.focus_handle, cx);
        }

        let tab_id = self.tab_id.clone();
        let display_title = auto_bidi(&safe_truncate_chars(
            if self.title.trim().is_empty() { "Image" } else { self.title.trim() },
            72,
        ));

        // Decode (or fetch from GPUI's cache) the picture.
        let loaded: Option<Result<Arc<RenderImage>, String>> = match self.file_path.as_deref() {
            None => Some(Err("There is no file to show for this image.".to_owned())),
            Some(p) => window
                .use_asset::<ImgResourceLoader>(&Resource::Path(Arc::from(Path::new(p))), cx)
                .map(|r| r.map_err(|_| "This image couldn't be shown. It may be damaged or in a format Zinc can't display.".to_owned())),
        };
        if let Some(Ok(image)) = &loaded {
            let size = image.size(0);
            let (w, h): (i32, i32) = (size.width.into(), size.height.into());
            self.natural = Some((w.max(1) as f32, h.max(1) as f32));
        }

        let scale = self.effective_scale();
        let zoom_pct = (scale * 100.0).round() as i32;
        let dims = self
            .natural
            .map(|(w, h)| format!("{} × {} px", w as i32, h as i32));

        let toolbar = div()
            .flex()
            .flex_none()
            .h(px(38.))
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .bg(theme.topbar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(icon("file-text", 14., theme.muted_foreground))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(display_title),
                    )
                    .children(dims.map(|d| {
                        div()
                            .flex_none()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(format!("· {d}"))
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        icon_button(
                            SharedString::from(format!("img-zoom-out-{tab_id}")),
                            "minus",
                            26.,
                            13.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.zoom_by(1.0 / STEP);
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .min_w(px(44.))
                            .justify_center()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.secondary_foreground)
                            .whitespace_nowrap()
                            .child(format!("{zoom_pct}%")),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("img-zoom-in-{tab_id}")),
                            "plus",
                            26.,
                            13.,
                            false,
                            false,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.zoom_by(STEP);
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            SharedString::from(format!("img-fit-{tab_id}")),
                            "Fit",
                            None,
                            ButtonVariant::Outline,
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.fit();
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            SharedString::from(format!("img-actual-{tab_id}")),
                            "100%",
                            None,
                            ButtonVariant::Outline,
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.actual_size();
                            cx.notify();
                        })),
                    )
                    .child(v_divider(16., &theme))
                    .child(
                        button(
                            SharedString::from(format!("img-open-default-{tab_id}")),
                            "Open in default app",
                            Some("external-link"),
                            ButtonVariant::Outline,
                            26.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_in_default_app(cx);
                        })),
                    ),
            );

        let content = match loaded {
            Some(Err(message)) => div()
                .flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .bg(theme.canvas)
                .p(px(24.))
                .child(
                    card_surface(&theme)
                        .flex()
                        .flex_col()
                        .max_w(px(440.))
                        .items_center()
                        .gap(px(12.))
                        .p(px(24.))
                        .border_1()
                        .border_color(theme.border_soft)
                        .child(icon("alert-circle", 28., theme.muted_foreground))
                        .child(
                            div()
                                .text_size(px(15. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Unable to show this image"),
                        )
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(message),
                        )
                        .children(self.file_path.as_ref().map(|_| {
                            button(
                                SharedString::from(format!("img-fallback-open-{tab_id}")),
                                "Open in default app",
                                Some("external-link"),
                                ButtonVariant::Primary,
                                32.,
                                &theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_in_default_app(cx);
                            }))
                        })),
                ),
            None => div()
                .flex()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .bg(theme.canvas)
                .text_size(px(13. * theme.scale))
                .text_color(theme.muted_foreground)
                .child("Loading image…"),
            Some(Ok(image)) => {
                let (vw, vh) = self.viewport.get();
                let (nw, nh) = self.natural.unwrap_or((1.0, 1.0));
                let (iw, ih) = (nw * scale, nh * scale);
                let left = (vw - iw) / 2.0 + self.pan.0;
                let top = (vh - ih) / 2.0 + self.pan.1;
                let viewport = Rc::clone(&self.viewport);
                let weak = cx.entity().downgrade();
                div()
                    .relative()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .bg(theme.canvas)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus_handle, cx);
                            this.drag_last = Some((ev.position.x.into(), ev.position.y.into()));
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        let Some((lx, ly)) = this.drag_last else {
                            return;
                        };
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.drag_last = None;
                            return;
                        }
                        let (x, y): (f32, f32) = (ev.position.x.into(), ev.position.y.into());
                        this.pan = (this.pan.0 + (x - lx), this.pan.1 + (y - ly));
                        this.drag_last = Some((x, y));
                        this.clamp_pan();
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.drag_last = None;
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.drag_last = None;
                        }),
                    )
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        this.on_scroll(ev, cx);
                    }))
                    .on_pinch(cx.listener(|this, ev: &PinchEvent, _, cx| {
                        this.on_pinch(ev, cx);
                    }))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let w: f32 = bounds.size.width.into();
                                let h: f32 = bounds.size.height.into();
                                let (ow, oh) = viewport.get();
                                if (ow - w).abs() > 0.5 || (oh - h).abs() > 0.5 {
                                    viewport.set((w, h));
                                    let weak = weak.clone();
                                    window.defer(cx, move |_window, cx| {
                                        let _ = weak.update(cx, |_, cx| cx.notify());
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(left))
                            .top(px(top))
                            .w(px(iw))
                            .h(px(ih))
                            .child(
                                img(ImageSource::Render(image))
                                    .size_full()
                                    .object_fit(ObjectFit::Fill),
                            ),
                    )
            }
        };

        div()
            .id(SharedString::from(format!("image-viewer-{tab_id}")))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.on_key(ev, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .child(toolbar)
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_scale_never_enlarges() {
        assert_eq!(fit_scale(100.0, 50.0, 400.0, 400.0), 1.0);
        assert_eq!(fit_scale(800.0, 400.0, 400.0, 400.0), 0.5);
        assert_eq!(fit_scale(0.0, 0.0, 400.0, 400.0), 1.0);
    }

    #[test]
    fn zoom_is_clamped() {
        assert_eq!(clamp_image_zoom(0.0), MIN_ZOOM);
        assert_eq!(clamp_image_zoom(1000.0), MAX_ZOOM);
        assert_eq!(clamp_image_zoom(2.0), 2.0);
    }
}
