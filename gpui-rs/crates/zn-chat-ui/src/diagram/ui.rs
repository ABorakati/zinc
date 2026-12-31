//! GPUI diagram card with responsive sizing, horizontal scroll, quiet controls, and lightbox.

use std::sync::Arc;
use std::time::Duration;

use ely_core::{
    overlays::{Lightbox, Slide},
    primitives::{FocusRing, Icon, IconName, Tooltip},
    theme::{ActiveTheme, IconSize, Radius, TextSize},
};
use gpui::{
    App, Bounds, ClipboardItem, ElementId, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ObjectFit, ParentElement as _, Pixels, Rems,
    RenderImage, RenderOnce, Role, ScrollHandle, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, StyledImage, Window, canvas, div, img, point, px,
};

use super::render::{CachedDiagram, RenderKey, draw_in_background, global_cache};
use super::safety::DiagramMeta;
use super::theme::DiagramPalette;

/// Below this scale factor, diagram labels become too small to read so the box scrolls sideways.
pub const MIN_READABLE_SCALE: f32 = 0.58;
/// Padding inside the rounded diagram card.
const CARD_PAD_PX: f32 = 10.0;

/// Result of fitting a natural diagram size into an available pane width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiagramLayout {
    pub draw_width: f32,
    pub draw_height: f32,
    pub scrolls_horizontally: bool,
}

/// Computes display dimensions that fit `available_width` without shrinking text past readability.
pub fn fit_diagram_size(
    natural_width: f32,
    natural_height: f32,
    available_width: f32,
) -> DiagramLayout {
    let nat_w = natural_width.max(1.0);
    let nat_h = natural_height.max(1.0);
    let avail_w = available_width.max(120.0);
    let fit_scale = (avail_w / nat_w).min(1.0);
    if fit_scale >= MIN_READABLE_SCALE {
        DiagramLayout {
            draw_width: (nat_w * fit_scale).max(1.0),
            draw_height: (nat_h * fit_scale).max(1.0),
            scrolls_horizontally: false,
        }
    } else {
        let scale = MIN_READABLE_SCALE;
        DiagramLayout {
            draw_width: (nat_w * scale).max(avail_w),
            draw_height: (nat_h * scale).max(1.0),
            scrolls_horizontally: true,
        }
    }
}

struct CardState {
    hovered: bool,
    show_source: bool,
    lightbox_open: bool,
    copied: bool,
    measured_width: Option<f32>,
    last_track_bounds: Option<Bounds<Pixels>>,
    requested_key: Option<RenderKey>,
    lightbox_key: Option<RenderKey>,
    h_scroll: ScrollHandle,
    focus_open: FocusHandle,
    focus_copy: FocusHandle,
    focus_source: FocusHandle,
}

impl CardState {
    fn new(cx: &mut App) -> Self {
        Self {
            hovered: false,
            show_source: false,
            lightbox_open: false,
            copied: false,
            measured_width: None,
            last_track_bounds: None,
            requested_key: None,
            lightbox_key: None,
            h_scroll: ScrollHandle::new(),
            focus_open: cx.focus_handle(),
            focus_copy: cx.focus_handle(),
            focus_source: cx.focus_handle(),
        }
    }

    fn any_button_focused(&self, window: &Window) -> bool {
        self.focus_open.is_focused(window)
            || self.focus_copy.is_focused(window)
            || self.focus_source.is_focused(window)
    }
}

/// Interactive diagram card mounted inside chat messages.
#[derive(IntoElement)]
pub struct DiagramCard {
    id: ElementId,
    meta: DiagramMeta,
    raw_source: SharedString,
}

impl DiagramCard {
    pub fn new(id: SharedString, meta: DiagramMeta, raw_source: SharedString) -> Self {
        Self {
            id: ElementId::Name(id),
            meta,
            raw_source,
        }
    }
}

impl RenderOnce for DiagramCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state: Entity<CardState> =
            window.use_keyed_state((self.id.clone(), "diagram-card"), cx, |_, cx| {
                CardState::new(cx)
            });

        let palette = DiagramPalette::from_app(cx);
        let scale_hundredths = ((window.scale_factor().clamp(1.0, 4.0)) * 100.0).round() as u32;
        let key = RenderKey {
            source: Arc::clone(&self.meta.sanitized_source),
            palette: palette.clone(),
            scale_hundredths,
        };

        let cached = global_cache().get(&key);
        if cached.is_none() {
            ensure_draw_requested(&state, key.clone(), false, window, cx);
        }

        // Request a sharp 2x picture when the user opens the diagram larger on a 1x screen.
        let lightbox_open = state.read(cx).lightbox_open;
        let lightbox_image: Option<Arc<RenderImage>> = if lightbox_open {
            let hi_scale = scale_hundredths.max(200);
            if hi_scale == scale_hundredths {
                match &cached {
                    Some(CachedDiagram::Ready { image, .. }) => Some(Arc::clone(image)),
                    _ => None,
                }
            } else {
                let hi_key = RenderKey {
                    source: Arc::clone(&self.meta.sanitized_source),
                    palette,
                    scale_hundredths: hi_scale,
                };
                match global_cache().get(&hi_key) {
                    Some(CachedDiagram::Ready { image, .. }) => Some(image),
                    Some(CachedDiagram::Failed | CachedDiagram::TimedOut) => match &cached {
                        Some(CachedDiagram::Ready { image, .. }) => Some(Arc::clone(image)),
                        _ => None,
                    },
                    None => {
                        ensure_draw_requested(&state, hi_key, true, window, cx);
                        match &cached {
                            Some(CachedDiagram::Ready { image, .. }) => Some(Arc::clone(image)),
                            _ => None,
                        }
                    }
                }
            }
        } else {
            None
        };

        let theme = cx.theme();
        let colors = theme.colors.clone();
        let radius = theme.radius(Radius::Lg);
        let mono_family = theme.mono_family.clone();
        let small_text = theme.text_size(TextSize::Xs);

        let (hovered, show_source, copied, measured_w, h_scroll, any_focused) = {
            let s = state.read(cx);
            (
                s.hovered,
                s.show_source,
                s.copied,
                s.measured_width,
                s.h_scroll.clone(),
                s.any_button_focused(window),
            )
        };

        let fallback_to_source = matches!(
            cached,
            Some(CachedDiagram::Failed | CachedDiagram::TimedOut)
        );
        let timed_out = matches!(cached, Some(CachedDiagram::TimedOut));
        let showing_source = show_source || fallback_to_source;
        let ready_image = match &cached {
            Some(CachedDiagram::Ready {
                image,
                logical_size,
                ..
            }) => Some((Arc::clone(image), *logical_size)),
            _ => None,
        };

        // Estimate available inner width on the very first frame before canvas measures it.
        let avail_w = measured_w.unwrap_or_else(|| {
            (f32::from(window.viewport_size().width) - 48.0).clamp(200.0, 580.0)
        });

        let body = if showing_source {
            render_source_view(
                &self.id,
                &self.raw_source,
                timed_out,
                &mono_family,
                small_text,
                &colors,
            )
        } else if let Some((image, logical_size)) = &ready_image {
            render_picture_view(
                &self.id,
                &state,
                image,
                *logical_size,
                avail_w,
                &self.meta.accessible_label,
                &h_scroll,
                &colors,
            )
        } else {
            render_loading_view(
                &self.id,
                self.meta.reserved_height_px as f32,
                &self.meta.accessible_label,
                small_text,
                &colors,
            )
        };

        let show_toolbar = hovered || any_focused || showing_source;
        let toolbar = render_toolbar(
            &self.id,
            &state,
            &self.raw_source,
            ready_image.is_some(),
            showing_source,
            !fallback_to_source,
            copied,
            show_toolbar,
            cx,
        );

        let state_measure = state.clone();
        let width_observer = canvas(
            move |bounds, window, cx| {
                let width = f32::from(bounds.size.width).max(0.0);
                let prev = state_measure.read(cx).measured_width;
                if width > 1.0 && prev.is_none_or(|p| (p - width).abs() > 1.0) {
                    state_measure.update(cx, |s, cx| {
                        s.measured_width = Some(width);
                        cx.notify();
                    });
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let state_hover = state.clone();
        let lightbox = if lightbox_open && let Some(picture) = lightbox_image {
            let state_close = state.clone();
            let caption: SharedString = self.meta.accessible_label.clone().into();
            Some(Lightbox::new(
                (self.id.clone(), "lightbox"),
                [Slide::new(picture, caption)],
                0,
                move |_, cx| {
                    state_close.update(cx, |s, cx| {
                        s.lightbox_open = false;
                        cx.notify();
                    });
                },
            ))
        } else {
            None
        };

        div()
            .id((self.id.clone(), "card"))
            .relative()
            .w_full()
            .min_w_0()
            .p(px(CARD_PAD_PX))
            .rounded(radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.surface)
            .on_hover(move |is_hovered, _, cx| {
                state_hover.update(cx, |s, cx| {
                    if s.hovered != *is_hovered {
                        s.hovered = *is_hovered;
                        cx.notify();
                    }
                });
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .child(width_observer)
                    .child(body),
            )
            .child(toolbar)
            .children(lightbox)
    }
}

fn ensure_draw_requested(
    state: &Entity<CardState>,
    key: RenderKey,
    for_lightbox: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let already_requested = {
        let s = state.read(cx);
        if for_lightbox {
            s.lightbox_key.as_ref() == Some(&key)
        } else {
            s.requested_key.as_ref() == Some(&key)
        }
    };
    if already_requested {
        return;
    }
    state.update(cx, |s, _| {
        if for_lightbox {
            s.lightbox_key = Some(key.clone());
        } else {
            s.requested_key = Some(key.clone());
        }
    });

    let svg_renderer = cx.svg_renderer();
    let executor = cx.background_executor().clone();
    let weak_state = state.downgrade();
    window
        .spawn(cx, async move |cx| {
            let _ = draw_in_background(key, svg_renderer, executor).await;
            let _ = cx.update(|window, cx| {
                if let Some(entity) = weak_state.upgrade() {
                    entity.update(cx, |_, cx| cx.notify());
                }
                window.refresh();
            });
        })
        .detach();
}

#[allow(
    clippy::too_many_arguments,
    reason = "draws the diagram image with optional horizontal scrolling"
)]
fn render_picture_view(
    id: &ElementId,
    state: &Entity<CardState>,
    image: &Arc<RenderImage>,
    logical_size: Size<Pixels>,
    avail_w: f32,
    accessible_label: &str,
    h_scroll: &ScrollHandle,
    colors: &ely_core::theme::Palette,
) -> gpui::AnyElement {
    let layout = fit_diagram_size(
        f32::from(logical_size.width),
        f32::from(logical_size.height),
        avail_w,
    );
    let picture = img(Arc::clone(image))
        .w(px(layout.draw_width))
        .h(px(layout.draw_height))
        .object_fit(ObjectFit::Contain)
        .flex_none();

    if layout.scrolls_horizontally {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .id((id.clone(), "hscroll"))
                    .role(Role::Image)
                    .aria_label(accessible_label.to_owned())
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(h_scroll)
                    .child(div().w(px(layout.draw_width)).child(picture)),
            )
            .child(render_horizontal_scroll_hint(
                id,
                state,
                layout.draw_width,
                avail_w,
                h_scroll,
                colors,
            ))
            .into_any_element()
    } else {
        div()
            .id((id.clone(), "pic"))
            .role(Role::Image)
            .aria_label(accessible_label.to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(picture)
            .into_any_element()
    }
}

fn render_horizontal_scroll_hint(
    id: &ElementId,
    state: &Entity<CardState>,
    content_w: f32,
    viewport_w: f32,
    h_scroll: &ScrollHandle,
    colors: &ely_core::theme::Palette,
) -> impl IntoElement {
    let max_x = f32::from(h_scroll.max_offset().x)
        .max(content_w - viewport_w)
        .max(1.0);
    let scroll_x = (-f32::from(h_scroll.offset().x)).clamp(0.0, max_x);
    let track_w = viewport_w.max(60.0);
    let thumb_w = (track_w * (viewport_w / content_w.max(1.0))).clamp(28.0, track_w);
    let travel = (track_w - thumb_w).max(0.0);
    let thumb_left = (scroll_x / max_x).clamp(0.0, 1.0) * travel;

    let scroll_follow = h_scroll.clone();
    let state_bounds = state.clone();
    let observer = canvas(
        move |bounds, window, cx| {
            state_bounds.update(cx, |s, _| s.last_track_bounds = Some(bounds));
            let now_x = (-f32::from(scroll_follow.offset().x)).clamp(0.0, max_x);
            if (now_x - scroll_x).abs() > 0.5 {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0();

    let state_click = state.clone();
    let scroll_click = h_scroll.clone();
    div()
        .id((id.clone(), "hbar"))
        .relative()
        .w_full()
        .h(px(8.))
        .py(px(2.))
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                let Some(bounds) = state_click.read(cx).last_track_bounds else {
                    return;
                };
                let width = f32::from(bounds.size.width).max(1.0);
                let local_x = f32::from(event.position.x - bounds.origin.x).clamp(0.0, width);
                let target_thumb_left = (local_x - thumb_w * 0.5).clamp(0.0, travel.max(1.0));
                let frac = if travel > 0.5 {
                    (target_thumb_left / travel).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                scroll_click.set_offset(point(px(-(frac * max_x)), px(0.)));
                window.refresh();
            },
        )
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(colors.sunken)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(thumb_left))
                        .w(px(thumb_w))
                        .h(px(4.))
                        .rounded_full()
                        .bg(colors.fg_muted.opacity(0.45)),
                ),
        )
        .child(observer)
}

fn render_loading_view(
    id: &ElementId,
    reserved_height_px: f32,
    accessible_label: &str,
    small_text: Rems,
    colors: &ely_core::theme::Palette,
) -> gpui::AnyElement {
    div()
        .id((id.clone(), "loading"))
        .role(Role::Image)
        .aria_label(accessible_label.to_owned())
        .w_full()
        .h(px(reserved_height_px))
        .rounded(px(6.))
        .bg(colors.sunken)
        .flex()
        .items_center()
        .justify_center()
        .text_size(small_text)
        .text_color(colors.fg_subtle)
        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatDiagramDrawing))
        .into_any_element()
}

fn render_source_view(
    id: &ElementId,
    raw_source: &SharedString,
    timed_out: bool,
    mono_family: &SharedString,
    small_text: Rems,
    colors: &ely_core::theme::Palette,
) -> gpui::AnyElement {
    let mut col = div()
        .w_full()
        .min_w_0()
        .pt(px(26.))
        .flex()
        .flex_col()
        .gap(px(6.));
    if timed_out {
        col = col.child(
            div()
                .text_size(small_text)
                .text_color(colors.fg_muted)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChatDiagramTimeout)),
        );
    }
    col = col.child(
        div()
            .id((id.clone(), "source"))
            .w_full()
            .min_w_0()
            .p(px(8.))
            .rounded(px(6.))
            .bg(colors.sunken)
            .overflow_x_scroll()
            .font_family(mono_family.clone())
            .text_size(small_text)
            .text_color(colors.fg)
            .child(raw_source.trim_end_matches('\n').to_owned()),
    );
    col.into_any_element()
}

#[allow(
    clippy::too_many_arguments,
    reason = "renders the three quiet card action buttons with focus handles"
)]
fn render_toolbar(
    id: &ElementId,
    state: &Entity<CardState>,
    raw_source: &SharedString,
    can_open_larger: bool,
    showing_source: bool,
    can_toggle_source: bool,
    copied: bool,
    visible: bool,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors.clone();
    let radius = cx.theme().radius(Radius::Md);
    let (focus_open, focus_copy, focus_source) = {
        let s = state.read(cx);
        (
            s.focus_open.clone(),
            s.focus_copy.clone(),
            s.focus_source.clone(),
        )
    };

    let open_btn = (can_open_larger && !showing_source).then(|| {
        let state_open = state.clone();
        quiet_button(
            (id.clone(), "btn-open"),
            IconName::Maximize2,
            zn_ui_theme::tr(zn_i18n::MsgId::ChatDiagramOpenLarger),
            zn_ui_theme::tr(zn_i18n::MsgId::A11yChatDiagramOpenLarger),
            focus_open,
            move |_, cx| {
                state_open.update(cx, |s, cx| {
                    s.lightbox_open = true;
                    cx.notify();
                });
            },
            cx,
        )
    });

    let copy_btn = {
        let state_copy = state.clone();
        let source_to_copy = raw_source.clone();
        quiet_button(
            (id.clone(), "btn-copy"),
            if copied {
                IconName::Check
            } else {
                IconName::Copy
            },
            zn_ui_theme::tr(if copied {
                zn_i18n::MsgId::ChatDiagramCopied
            } else {
                zn_i18n::MsgId::ChatDiagramCopySource
            }),
            zn_ui_theme::tr(zn_i18n::MsgId::A11yChatDiagramCopySource),
            focus_copy,
            move |window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(source_to_copy.to_string()));
                state_copy.update(cx, |s, cx| {
                    s.copied = true;
                    cx.notify();
                });
                let weak = state_copy.downgrade();
                let executor = cx.background_executor().clone();
                window
                    .spawn(cx, async move |cx| {
                        executor.timer(Duration::from_millis(1600)).await;
                        let _ = cx.update(|_, cx| {
                            if let Some(entity) = weak.upgrade() {
                                entity.update(cx, |s, cx| {
                                    s.copied = false;
                                    cx.notify();
                                });
                            }
                        });
                    })
                    .detach();
            },
            cx,
        )
    };

    let source_btn = can_toggle_source.then(|| {
        let state_toggle = state.clone();
        let (icon, tip, aria) = if showing_source {
            (
                IconName::Eye,
                zn_ui_theme::tr(zn_i18n::MsgId::ChatDiagramShowDiagram),
                zn_ui_theme::tr(zn_i18n::MsgId::ChatDiagramShowDiagram),
            )
        } else {
            (
                IconName::Code,
                zn_ui_theme::tr(zn_i18n::MsgId::ChatDiagramShowSource),
                zn_ui_theme::tr(zn_i18n::MsgId::A11yChatDiagramShowSource),
            )
        };
        quiet_button(
            (id.clone(), "btn-source"),
            icon,
            tip,
            aria,
            focus_source,
            move |_, cx| {
                state_toggle.update(cx, |s, cx| {
                    s.show_source = !s.show_source;
                    cx.notify();
                });
            },
            cx,
        )
    });

    div()
        .absolute()
        .top(px(6.))
        .right(px(6.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(radius)
        .border_1()
        .border_color(colors.border)
        .bg(colors.overlay.opacity(0.92))
        .opacity(if visible { 1.0 } else { 0.0 })
        .children(open_btn)
        .child(copy_btn)
        .children(source_btn)
}

fn quiet_button(
    id: (ElementId, &'static str),
    icon: IconName,
    tip: SharedString,
    aria: SharedString,
    focus: FocusHandle,
    action: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors.clone();
    let radius = cx.theme().radius(Radius::Sm);
    let run = std::rc::Rc::new(action);
    let run_key = run.clone();

    div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria)
        .tab_index(0)
        .track_focus(&focus)
        .focus_ring(cx)
        .cursor_pointer()
        .size(px(24.))
        .rounded(radius)
        .border_1()
        .border_color(gpui::transparent_black())
        .flex()
        .items_center()
        .justify_center()
        .hover(move |s| s.bg(colors.hover))
        .active(move |s| s.bg(colors.active))
        .tooltip(Tooltip::text(tip))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            run(window, cx);
        })
        .on_key_down(move |event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                && !event.keystroke.modifiers.modified()
            {
                cx.stop_propagation();
                run_key(window, cx);
            }
        })
        .child(Icon::new(icon).size(IconSize::Xs).color(colors.fg_muted))
}
