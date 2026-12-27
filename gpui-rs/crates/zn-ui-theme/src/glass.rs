//! The glass look: a translucent panel over a soft gradient, a spotlight glow that follows the
//! pointer, and press feedback for buttons.
//!
//! GPUI has no backdrop blur, so "glass" here is a translucent fill over a gradient. It has no
//! radial gradient either, so the spotlight uses two horizontal gradients meeting at the pointer.
//! Rounded quads confine the gradients to the element's shape.
//!
//! * [`GlassTokens`] holds every colour and number, for the dark and the light theme.
//! * The pure functions and [`GlowState`] hold the maths of the spotlight (position, fade,
//!   clipping) and are unit tested.
//! * [`glow_layer`] is the element: add it as the first child of any row, card or menu entry.
//! * [`pressable`] gives a button its resting shadow, hover glow and 1px press.
//! * [`glass_panel`] is the translucent pane with its gradient backdrop.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, px, rgb, rgba, size, AnyElement, App, Background,
    Bounds, BoxShadow, ContentMask, Corners, DispatchPhase, Div, ElementId, HitboxBehavior, Hsla,
    IntoElement, MouseMoveEvent, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window,
};
use web_time::Instant;

use crate::tokens::{BasePalette, ThemeTokens, mix_hsla, with_alpha};

/// How long the spotlight takes to appear once the pointer is over the element.
pub const GLOW_FADE_IN_SECS: f32 = 0.10;
/// How long it takes to disappear after the pointer leaves.
pub const GLOW_FADE_OUT_SECS: f32 = 0.28;
/// A frame that arrives later than this after the previous one counts as this long.
const MAX_FRAME_SECS: f32 = 0.05;
/// How far a pressed control moves down, in pixels (`0.0` keeps controls and bars flush).
pub const PRESS_OFFSET: f32 = 0.0;
/// Duration after the latest scroll event during which per-row hover glow
/// animations and shadow-blur quads are suppressed.
pub const SCROLL_ACTIVITY_SUPPRESS_MS: u64 = 150;

#[cfg(not(target_arch = "wasm32"))]
mod scroll_activity {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    use super::SCROLL_ACTIVITY_SUPPRESS_MS;

    static SCROLL_CLOCK_EPOCH: OnceLock<Instant> = OnceLock::new();
    /// Monotonic milliseconds since `SCROLL_CLOCK_EPOCH` + 1 (`0` means never scrolled).
    static LAST_SCROLL_MS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn monotonic_ms_nonzero() -> u64 {
        let epoch = SCROLL_CLOCK_EPOCH.get_or_init(Instant::now);
        (epoch.elapsed().as_millis() as u64).saturating_add(1)
    }

    #[inline]
    pub(super) fn is_active_at(now_ms: u64, last_ms: u64) -> bool {
        last_ms != 0 && now_ms.saturating_sub(last_ms) < SCROLL_ACTIVITY_SUPPRESS_MS
    }

    #[inline]
    pub fn notify() {
        LAST_SCROLL_MS.store(monotonic_ms_nonzero(), Ordering::Relaxed);
    }

    #[inline]
    pub fn is_active() -> bool {
        let last = LAST_SCROLL_MS.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        is_active_at(monotonic_ms_nonzero(), last)
    }
}

#[cfg(target_arch = "wasm32")]
mod scroll_activity {
    #[inline]
    pub fn notify() {}

    #[inline]
    pub fn is_active() -> bool {
        false
    }
}

/// Record that a scroll event just occurred.
///
/// While scroll activity is recent (within [`SCROLL_ACTIVITY_SUPPRESS_MS`]),
/// [`glow_layer`] / [`glow_layer_rounded`] suppress hover fade-ins, animation
/// frame requests, and shadow-blur glow quads as rows scroll past a stationary
/// pointer.
#[inline]
pub fn notify_scroll_activity() {
    scroll_activity::notify();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(listener) = SCROLL_LISTENER.get() {
        listener();
    }
}

#[cfg(not(target_arch = "wasm32"))]
type ScrollListener = Box<dyn Fn() + Send + Sync>;

#[cfg(not(target_arch = "wasm32"))]
static SCROLL_LISTENER: std::sync::OnceLock<ScrollListener> = std::sync::OnceLock::new();

/// Calls `listener` for every scroll event from now on. Only the first listener counts.
#[cfg(not(target_arch = "wasm32"))]
pub fn on_scroll_activity(listener: impl Fn() + Send + Sync + 'static) {
    let _ = SCROLL_LISTENER.set(Box::new(listener));
}

/// Returns `true` while a scroll event occurred within the last
/// [`SCROLL_ACTIVITY_SUPPRESS_MS`] milliseconds (always `false` on `wasm32`).
#[inline]
pub fn is_scroll_active() -> bool {
    scroll_activity::is_active()
}

/// Every colour and number of the glass look. Built once per theme by [`GlassTokens::build`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassTokens {
    /// Top-left colour of the gradient behind a glass panel.
    pub backdrop_from: Hsla,
    /// Bottom-right colour of that gradient.
    pub backdrop_to: Hsla,
    /// Translucent fill of a glass panel, drawn over the gradient.
    pub panel: Hsla,
    /// 1px border of a glass panel.
    pub panel_border: Hsla,
    /// Faint fill of an item card row.
    pub row: Hsla,
    /// Light line under an item card row.
    pub row_border: Hsla,
    /// Fill of a row under the pointer.
    pub row_hover: Hsla,
    /// Fill of the selected row.
    pub row_selected: Hsla,
    /// Fill of a header strip (the table's column header).
    pub bar: Hsla,
    /// Fill of a popup menu.
    pub menu: Hsla,
    /// 1px border of a popup menu.
    pub menu_border: Hsla,
    /// Fill of a menu entry under the pointer or the keyboard highlight.
    pub menu_row_hover: Hsla,
    /// Colour of the spotlight and of the steady glow ring. Neutral: the glass look never takes
    /// the accent colour.
    pub glow: Hsla,
    /// Ring around the selected item card.
    pub row_selected_ring: Hsla,
    /// Whether the spotlight is drawn at all (Settings > Appearance > Pointer glow).
    pub pointer_glow: bool,
    /// Opacity the spotlight has at its centre when fully shown (0 to 1).
    pub glow_peak: f32,
    /// Quieter spotlight for sidebar rows.
    pub sidebar_glow_peak: f32,
    /// How far the spotlight reaches from the pointer, in pixels.
    pub glow_radius: f32,
    /// Opacity of the steady glow ring around a selected sidebar row.
    pub ring_alpha: f32,
    /// Resting shadow of a button (`0 2px 3px`).
    pub rest_shadow: Hsla,
    /// Drop shadow of a button under the pointer (`0 2px 4px`).
    pub hover_drop: Hsla,
    /// Glow ring of a button under the pointer (`0 0 14px`).
    pub hover_glow: Hsla,
    /// Inner shadow of a pressed button (`inset 0 2px 4px`).
    pub pressed_inset: Hsla,
    /// Tighter glow of a pressed button (`0 0 5px`).
    pub pressed_glow: Hsla,
    /// Darkening laid over a pressed button's fill.
    pub pressed_shade: Hsla,
    /// Subtle inner shadow of a pressed full-width accordion / group header (`inset 0 1px 2px`).
    pub accordion_pressed_inset: Hsla,
    /// Gentle darkening laid over a pressed accordion / group header's fill.
    pub accordion_pressed_shade: Hsla,
}

fn black(a: f32) -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: 0.,
        a,
    }
}

fn shadow(color: Hsla, y: f32, blur: f32, inset: bool) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset,
    }
}

impl GlassTokens {
    /// The values for the dark or light theme. Every colour is neutral (grey, white or black),
    /// whatever the scheme's accent: the user asked for no accent tint in the glass look.
    pub fn build(dark: bool) -> Self {
        if dark {
            Self {
                // Warm greys that match Zinc's dark surfaces (#141413 window, #1e1d1b cards),
                // so the glass pane reads as grey next to them, not blue.
                backdrop_from: rgb(0x141413).into(),
                backdrop_to: rgb(0x22211F).into(),
                panel: rgba(0x1E1D1BBF).into(),
                panel_border: rgba(0xFFFFFF14).into(),
                row: rgba(0xFFFFFF08).into(),
                row_border: rgba(0xFFFFFF12).into(),
                row_hover: rgba(0xFFFFFF0D).into(),
                row_selected: rgba(0xFFFFFF14).into(),
                bar: rgba(0xFFFFFF09).into(),
                menu: rgba(0x252422EE).into(),
                menu_border: rgba(0xFFFFFF29).into(),
                menu_row_hover: rgba(0xFFFFFF14).into(),
                glow: rgb(0xFFFFFF).into(),
                row_selected_ring: rgba(0xFFFFFF4D).into(),
                pointer_glow: false,
                glow_peak: 0.05,
                sidebar_glow_peak: 0.025,
                glow_radius: 180.,
                ring_alpha: 0.08,
                rest_shadow: black(0.35),
                hover_drop: black(0.40),
                hover_glow: rgba(0xFFFFFF2E).into(),
                pressed_inset: black(0.18),
                pressed_glow: rgba(0xFFFFFF00).into(),
                pressed_shade: black(0.05),
                accordion_pressed_inset: black(0.18),
                accordion_pressed_shade: black(0.05),
            }
        } else {
            Self {
                backdrop_from: rgb(0xF7F6F4).into(),
                backdrop_to: rgb(0xECEBE8).into(),
                panel: rgba(0xFFFFFFB8).into(),
                panel_border: rgba(0x2A28241F).into(),
                row: rgba(0xFFFFFF73).into(),
                row_border: rgba(0x2A282414).into(),
                row_hover: rgba(0x0000000A).into(),
                row_selected: rgba(0x2A28240F).into(),
                bar: rgba(0xFFFFFF80).into(),
                menu: rgba(0xFFFFFFF0).into(),
                menu_border: rgba(0x2A282426).into(),
                menu_row_hover: rgba(0x0000000F).into(),
                // On a near-white panel a white spot cannot show, so the light theme's spot is a
                // faint warm shadow under the pointer instead.
                glow: rgb(0x2A2824).into(),
                row_selected_ring: rgba(0x2A282447).into(),
                pointer_glow: false,
                glow_peak: 0.06,
                sidebar_glow_peak: 0.03,
                glow_radius: 180.,
                ring_alpha: 0.06,
                // Light theme: barely-there button shadows (the dark theme needs more to show).
                rest_shadow: black(0.06),
                hover_drop: black(0.08),
                hover_glow: rgba(0x0000001F).into(),
                pressed_inset: black(0.10),
                pressed_glow: rgba(0x00000000).into(),
                pressed_shade: black(0.04),
                accordion_pressed_inset: black(0.10),
                accordion_pressed_shade: black(0.04),
            }
        }
    }

    /// Palette- and contrast-aware glass tokens. For `BasePalette::Paper` at standard contrast,
    /// this is byte-identical to [`Self::build`].
    pub fn for_palette(palette: BasePalette, dark: bool, high_contrast: bool) -> Self {
        let mut g = Self::build(dark);
        match (palette, dark) {
            (BasePalette::Paper, _) => {}
            (BasePalette::Slate, true) => {
                g.backdrop_from = rgb(0x0E1117).into();
                g.backdrop_to = rgb(0x191F2B).into();
                g.panel = rgba(0x181C24BF).into();
                g.panel_border = rgba(0x9FB4D11C).into();
                g.row = rgba(0xD5E3F509).into();
                g.row_border = rgba(0x9FB4D116).into();
                g.row_hover = rgba(0xD5E3F510).into();
                g.row_selected = rgba(0xD5E3F518).into();
                g.bar = rgba(0xD5E3F50A).into();
                g.menu = rgba(0x1C222EEF).into();
                g.menu_border = rgba(0x9FB4D12C).into();
                g.menu_row_hover = rgba(0xD5E3F516).into();
            }
            (BasePalette::Slate, false) => {
                g.backdrop_from = rgb(0xEEF2F6).into();
                g.backdrop_to = rgb(0xE3EAF2).into();
                g.panel = rgba(0xFFFFFFBE).into();
                g.panel_border = rgba(0x141B2421).into();
                g.row = rgba(0xFFFFFF78).into();
                g.row_border = rgba(0x141B2416).into();
                g.row_hover = rgba(0x141B240A).into();
                g.row_selected = rgba(0x141B2411).into();
                g.bar = rgba(0xF8FAFC88).into();
                g.menu = rgba(0xFFFFFFF2).into();
                g.menu_border = rgba(0x141B2428).into();
                g.menu_row_hover = rgba(0x141B240F).into();
                g.glow = rgb(0x141B24).into();
                g.row_selected_ring = rgba(0x141B2447).into();
            }
            (BasePalette::Sepia, true) => {
                g.backdrop_from = rgb(0x14110E).into();
                g.backdrop_to = rgb(0x231E18).into();
                g.panel = rgba(0x211D18BF).into();
                g.panel_border = rgba(0xEDE6DA18).into();
                g.row = rgba(0xEDE6DA09).into();
                g.row_border = rgba(0xEDE6DA14).into();
                g.row_hover = rgba(0xEDE6DA0F).into();
                g.row_selected = rgba(0xEDE6DA17).into();
                g.bar = rgba(0xEDE6DA0A).into();
                g.menu = rgba(0x27221CEE).into();
                g.menu_border = rgba(0xEDE6DA2A).into();
                g.menu_row_hover = rgba(0xEDE6DA16).into();
            }
            (BasePalette::Sepia, false) => {
                g.backdrop_from = rgb(0xECE4D5).into();
                g.backdrop_to = rgb(0xE2D7C3).into();
                g.panel = rgba(0xFAF6EEBE).into();
                g.panel_border = rgba(0x2B241B22).into();
                g.row = rgba(0xFAF6EE78).into();
                g.row_border = rgba(0x2B241B16).into();
                g.row_hover = rgba(0x2B241B0A).into();
                g.row_selected = rgba(0x2B241B11).into();
                g.bar = rgba(0xFAF6EE88).into();
                g.menu = rgba(0xFAF6EEF2).into();
                g.menu_border = rgba(0x2B241B29).into();
                g.menu_row_hover = rgba(0x2B241B0F).into();
                g.glow = rgb(0x2B241B).into();
                g.row_selected_ring = rgba(0x2B241B47).into();
            }
            (BasePalette::RosePine, true) => {
                g.backdrop_from = rgb(0x191724).into();
                g.backdrop_to = rgb(0x26233A).into();
                g.panel = rgba(0x1F1D2EC4).into();
                g.panel_border = rgba(0xE0DEF41C).into();
                g.row = rgba(0xE0DEF40A).into();
                g.row_border = rgba(0xE0DEF416).into();
                g.row_hover = rgba(0xE0DEF411).into();
                g.row_selected = rgba(0xE0DEF41A).into();
                g.bar = rgba(0xE0DEF40B).into();
                g.menu = rgba(0x26233AF0).into();
                g.menu_border = rgba(0xE0DEF42B).into();
                g.menu_row_hover = rgba(0xE0DEF417).into();
                g.glow = rgb(0xE0DEF4).into();
                g.row_selected_ring = rgba(0xE0DEF452).into();
            }
            (BasePalette::RosePine, false) => {
                g.backdrop_from = rgb(0xF2E9E1).into();
                g.backdrop_to = rgb(0xEAE0D7).into();
                g.panel = rgba(0xFFFAF3C2).into();
                g.panel_border = rgba(0x57527922).into();
                g.row = rgba(0xFFFAF37A).into();
                g.row_border = rgba(0x57527916).into();
                g.row_hover = rgba(0x5752790B).into();
                g.row_selected = rgba(0x57527912).into();
                g.bar = rgba(0xFAF4ED8C).into();
                g.menu = rgba(0xFFFAF3F2).into();
                g.menu_border = rgba(0x5752792A).into();
                g.menu_row_hover = rgba(0x57527910).into();
                g.glow = rgb(0x575279).into();
                g.row_selected_ring = rgba(0x5752794A).into();
            }
            (BasePalette::Oled, true) => {
                g.backdrop_from = rgb(0x000000).into();
                g.backdrop_to = rgb(0x0D0D10).into();
                g.panel = rgba(0x0D0D0FD4).into();
                g.panel_border = rgba(0xFFFFFF18).into();
                g.row = rgba(0xFFFFFF09).into();
                g.row_border = rgba(0xFFFFFF14).into();
                g.row_hover = rgba(0xFFFFFF0F).into();
                g.row_selected = rgba(0xFFFFFF17).into();
                g.bar = rgba(0xFFFFFF0A).into();
                g.menu = rgba(0x121215F2).into();
                g.menu_border = rgba(0xFFFFFF2B).into();
                g.menu_row_hover = rgba(0xFFFFFF16).into();
            }
            (BasePalette::Oled, false) => {
                g.backdrop_from = rgb(0xF0F0F3).into();
                g.backdrop_to = rgb(0xE6E6EC).into();
                g.panel = rgba(0xFFFFFFC0).into();
                g.panel_border = rgba(0x11111422).into();
                g.row = rgba(0xFFFFFF7A).into();
                g.row_border = rgba(0x11111416).into();
                g.row_hover = rgba(0x1111140A).into();
                g.row_selected = rgba(0x11111411).into();
                g.bar = rgba(0xF9F9FB8C).into();
                g.menu = rgba(0xFFFFFFF4).into();
                g.menu_border = rgba(0x1111142A).into();
                g.menu_row_hover = rgba(0x1111140F).into();
                g.glow = rgb(0x111114).into();
                g.row_selected_ring = rgba(0x1111144A).into();
            }
        }
        if high_contrast {
            g.panel_border.a = (g.panel_border.a * 2.1).clamp(0.28, 0.65);
            g.row_border.a = (g.row_border.a * 2.2).clamp(0.22, 0.55);
            g.menu_border.a = (g.menu_border.a * 1.8).clamp(0.32, 0.72);
            g.row_selected_ring.a = (g.row_selected_ring.a * 1.6).clamp(0.55, 0.90);
        }
        g
    }

    /// The gradient behind a glass panel.
    pub fn backdrop(&self) -> Background {
        linear_gradient(
            155.,
            linear_color_stop(self.backdrop_from, 0.),
            linear_color_stop(self.backdrop_to, 1.),
        )
    }

    /// Tiny resting shadow of a filled button.
    pub fn rest_shadows(&self) -> Vec<BoxShadow> {
        vec![shadow(self.rest_shadow, 2., 3., false)]
    }

    /// Shadows of a button under the pointer: a soft glow ring, and for a filled button a drop
    /// shadow too. A button with no fill gets the ring alone: GPUI draws a drop shadow under
    /// the whole shape, so it would show through a see-through button.
    pub fn hover_shadows(&self, filled: bool) -> Vec<BoxShadow> {
        let mut shadows = Vec::with_capacity(2);
        if filled {
            shadows.push(shadow(self.hover_drop, 2., 4., false));
        }
        shadows.push(shadow(self.hover_glow, 0., 14., false));
        shadows
    }

    /// Whisper-subtle inner shadow of a pressed control (`inset 0 1px 2px`, no outer glow halo).
    pub fn pressed_shadows(&self) -> Vec<BoxShadow> {
        vec![shadow(self.pressed_inset, 1., 2., true)]
    }

    /// Whisper-subtle inner shadow for pressed full-width accordion and list-group headers
    /// (`inset 0 1px 2px`, with no outer glow halo).
    pub fn accordion_pressed_shadows(&self) -> Vec<BoxShadow> {
        vec![shadow(self.accordion_pressed_inset, 1., 2., true)]
    }

    /// Soft glow around a menu entry under the pointer.
    pub fn row_glow_shadows(&self) -> Vec<BoxShadow> {
        vec![shadow(with_alpha(self.glow, 0.10), 0., 12., false)]
    }

    /// Neutral ring and soft shadow of the selected item card.
    /// Steady soft glow ring of the selected sidebar row.
    pub fn ring_shadows(&self) -> Vec<BoxShadow> {
        vec![shadow(
            with_alpha(self.glow, self.ring_alpha),
            0.,
            14.,
            false,
        )]
    }

    /// `base` with the pressed darkening laid over it. A transparent base gives the darkening
    /// alone.
    pub fn pressed_fill(&self, base: Hsla) -> Hsla {
        mix_hsla(
            Hsla {
                a: 1.0,
                ..self.pressed_shade
            },
            self.pressed_shade.a,
            base,
        )
    }

    /// `base` with the subtle accordion pressed darkening (`5%` dark, `4%` light) laid over it.
    pub fn accordion_pressed_fill(&self, base: Hsla) -> Hsla {
        mix_hsla(
            Hsla {
                a: 1.0,
                ..self.accordion_pressed_shade
            },
            self.accordion_pressed_shade.a,
            base,
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Spotlight maths
// ---------------------------------------------------------------------------------------------

/// The disc that is blurred to make the spotlight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpotGeometry {
    /// Radius of the disc, in pixels.
    pub half: f32,
    /// Blur of the disc (the standard deviation of the Gaussian GPUI blurs shadows with).
    pub sigma: f32,
    /// How much of the colour's opacity reaches the centre of the blurred disc.
    pub gain: f32,
}

/// The disc and blur whose glow fades out about `radius` pixels from its centre.
pub fn spot_geometry(radius: f32) -> SpotGeometry {
    let radius = radius.max(1.0);
    let half = radius * 0.2;
    let sigma = radius * 0.31;
    // The centre of a disc blurred by a Gaussian keeps `1 - exp(-r^2 / 2 sigma^2)` of its opacity.
    let gain = 1.0 - (-(half * half) / (2.0 * sigma * sigma)).exp();
    SpotGeometry { half, sigma, gain }
}

/// The colour opacity that makes the blurred disc `peak` opaque at its centre.
pub fn spot_alpha(peak: f32, geometry: SpotGeometry) -> f32 {
    (peak / geometry.gain).clamp(0.0, 1.0)
}

/// Ease-in-out of a 0..1 fade amount.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Where the pointer is inside an element: its offset from the element's top-left corner.
pub fn local_point(origin: Point<Pixels>, pointer: Point<Pixels>) -> Point<Pixels> {
    point(pointer.x - origin.x, pointer.y - origin.y)
}

/// The square that holds the visible part of the glow centred at `center`: the disc plus the
/// blur's tail (three standard deviations).
pub fn spot_extent(center: Point<Pixels>, geometry: SpotGeometry) -> Bounds<Pixels> {
    let half = geometry.half + 3.0 * geometry.sigma;
    Bounds::new(
        point(center.x - px(half), center.y - px(half)),
        size(px(2.0 * half), px(2.0 * half)),
    )
}

/// Whether any of the glow centred at `center` can show inside `clip`.
pub fn spot_reaches(clip: Bounds<Pixels>, center: Point<Pixels>, geometry: SpotGeometry) -> bool {
    clip.intersects(&spot_extent(center, geometry))
}

/// The fade of one spotlight, and where it last was.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GlowState {
    /// 0 (not shown) to 1 (fully shown).
    pub strength: f32,
    /// The pointer's last position inside the element.
    pub at: Point<Pixels>,
}

impl GlowState {
    /// Fades toward shown (`hovered`) or hidden by `dt` seconds. Returns true while it is still
    /// changing, so the caller asks for another frame; false once it has settled.
    pub fn advance(&mut self, dt: f32, hovered: bool) -> bool {
        let (target, secs) = if hovered {
            (1.0, GLOW_FADE_IN_SECS)
        } else {
            (0.0, GLOW_FADE_OUT_SECS)
        };
        let step = dt.max(0.0) / secs;
        if self.strength < target {
            self.strength = (self.strength + step).min(target);
        } else {
            self.strength = (self.strength - step).max(target);
        }
        self.strength != target
    }
}

#[derive(Default)]
struct GlowShared {
    state: GlowState,
    last_frame: Option<Instant>,
}

type SharedGlow = Rc<RefCell<GlowShared>>;

/// The spotlight layer. Add it as the first child of a row, card or menu entry: it fills the
/// element, draws under the other children and is clipped to the element.
///
/// A soft glow centred on the pointer fades in while the pointer is over the element,
/// follows it, and fades out after it leaves. The window redraws only while the pointer moves
/// over the element or the fade runs; nothing runs while idle. With GPUI's reduce-motion
/// setting on, the spotlight is not drawn at all.
///
/// Each of these redraws draws the whole pane, so the spotlight is off unless
/// [`GlassTokens::pointer_glow`] is set. The hover fill of the row does not depend on it.
///
/// The parent MUST be a stateful element (it has an `.id(...)`), because the fade state lives
/// under the parent's id.
pub fn glow_layer(theme: &ThemeTokens) -> impl IntoElement {
    glow_layer_rounded(theme, 0.)
}

/// A spotlight clipped to a row with the given corner radius.
pub fn glow_layer_rounded(theme: &ThemeTokens, radius: f32) -> impl IntoElement {
    glow_layer_with_peak(theme, radius, theme.glass.glow_peak)
}

/// The quieter spotlight for sidebar rows.
pub fn sidebar_glow_layer(theme: &ThemeTokens, radius: f32) -> impl IntoElement {
    glow_layer_with_peak(theme, radius, theme.glass.sidebar_glow_peak)
}

fn glow_layer_with_peak(theme: &ThemeTokens, radius: f32, peak: f32) -> AnyElement {
    let glass = theme.glass;
    if !glass.pointer_glow {
        // Out of the layout, as the canvas below is.
        return div().absolute().into_any_element();
    }
    canvas(
        move |bounds, window, _cx| {
            let shared: SharedGlow =
                window.with_global_id(ElementId::from("zn-glow"), |id, window| {
                    window.with_element_state(id, |state: Option<SharedGlow>, _| {
                        let state = state.unwrap_or_default();
                        (state.clone(), state)
                    })
                });
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            (shared, hitbox)
        },
        move |bounds, (shared, hitbox), window, cx| {
            paint_glow(&glass, radius, peak, bounds, &shared, &hitbox, window, cx);
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn paint_glow(
    glass: &GlassTokens,
    radius: f32,
    peak: f32,
    bounds: Bounds<Pixels>,
    shared: &SharedGlow,
    hitbox: &gpui::Hitbox,
    window: &mut Window,
    cx: &mut App,
) {
    let view = window.current_view();
    let on = !cx.reduce_motion();
    let scrolling = is_scroll_active();

    if scrolling {
        // While rows are actively scrolling past a stationary cursor, do not
        // start hover fade-ins, request animation frames, or paint the 3
        // shadow-blur glow quads.
        {
            let mut s = shared.borrow_mut();
            s.state.strength = 0.0;
            s.last_frame = None;
        }
        if on {
            let shared = shared.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && !is_scroll_active()
                    && (hitbox.is_hovered(window) || shared.borrow().state.strength > 0.0)
                {
                    cx.notify(view);
                }
            });
        }
        return;
    }

    let hovered = on && hitbox.is_hovered(window);

    let (strength, at, moving) = {
        let mut s = shared.borrow_mut();
        if hovered {
            s.state.at = local_point(bounds.origin, window.mouse_position());
        }
        let now = cx.background_executor().now();
        let dt = s.last_frame.map_or(0.0, |t| {
            now.saturating_duration_since(t)
                .as_secs_f32()
                .min(MAX_FRAME_SECS)
        });
        s.last_frame = Some(now);
        let moving = if on {
            s.state.advance(dt, hovered)
        } else {
            false
        };
        if !on {
            s.state.strength = 0.0;
        }
        if !moving && !hovered {
            s.last_frame = None;
        }
        (s.state.strength, s.state.at, moving)
    };

    if moving {
        window.request_animation_frame();
    }

    // The pointer moving over the element needs a new frame; so does the first move after it
    // leaves (the fade-out starts then). Nothing is requested while the pointer rests.
    if on {
        let shared = shared.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && !is_scroll_active()
                && (hitbox.is_hovered(window) || shared.borrow().state.strength > 0.0)
            {
                cx.notify(view);
            }
        });
    }

    if strength <= 0.0 {
        return;
    }
    // A soft round spot under the pointer, as in the Paseo chat: a small disc blurred far, so it
    // fades out over `glow_radius` pixels. GPUI content masks are rectangles, so the spot is
    // painted through three masks that together cover the element minus its corner squares:
    // nothing leaks past a rounded corner.
    let geometry = spot_geometry(glass.glow_radius);
    let center = point(bounds.origin.x + at.x, bounds.origin.y + at.y);
    if !spot_reaches(bounds, center, geometry) {
        return;
    }
    let spot = BoxShadow {
        color: with_alpha(glass.glow, spot_alpha(peak * ease(strength), geometry)),
        offset: point(px(0.), px(0.)),
        blur_radius: px(geometry.sigma),
        spread_radius: px(0.),
        inset: false,
    };
    let disc = Bounds::new(
        point(center.x - px(geometry.half), center.y - px(geometry.half)),
        size(px(2.0 * geometry.half), px(2.0 * geometry.half)),
    );
    for clip in corner_free_masks(bounds, radius) {
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            window.paint_drop_shadows(disc, Corners::all(px(geometry.half)), &[spot.clone()]);
        });
    }
}

/// Non-overlapping rectangles that cover `bounds` except the `radius` x `radius` square in each
/// corner: the middle column at full height, and the left and right strips between the corners.
/// Painting through them keeps a glow inside a rounded element without painting any area twice.
pub fn corner_free_masks(bounds: Bounds<Pixels>, radius: f32) -> Vec<Bounds<Pixels>> {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let r = radius.max(0.).min(w / 2.).min(h / 2.);
    if r <= 0. {
        return vec![bounds];
    }
    let (x, y) = (bounds.origin.x, bounds.origin.y);
    let side = size(px(r), px(h - 2. * r));
    [
        Bounds::new(point(x + px(r), y), size(px(w - 2. * r), px(h))),
        Bounds::new(point(x, y + px(r)), side),
        Bounds::new(point(x + px(w - r), y + px(r)), side),
    ]
    .into_iter()
    .filter(|b| b.size.width > px(0.) && b.size.height > px(0.))
    .collect()
}

// ---------------------------------------------------------------------------------------------
// Buttons and panels
// ---------------------------------------------------------------------------------------------

/// Gives a button its press feedback: a hover glow, and on press a 1px move down, a darker
/// fill and an inner shadow (GPUI draws inset shadows). `fill` is true for a button that
/// has a visible fill: it also gets the tiny resting shadow. `hover_bg` is the fill under the
/// pointer.
///
/// Replaces the element's hover style: set the hover fill here and not with `.hover(...)`.
pub fn pressable<E>(el: E, theme: &ThemeTokens, hover_bg: Hsla, fill: bool) -> E
where
    E: Styled + StatefulInteractiveElement,
{
    let glass = theme.glass;
    let pressed_bg = glass.pressed_fill(hover_bg);
    let hover_shadows = glass.hover_shadows(fill);
    let pressed_shadows = glass.pressed_shadows();
    let el = el.relative();
    let el = if fill {
        el.shadow(glass.rest_shadows())
    } else {
        el
    };
    el.hover(move |s| s.bg(hover_bg).shadow(hover_shadows))
        .active(move |s| s.bg(pressed_bg).shadow(pressed_shadows))
}

/// A glass pane: rounded card with a gradient backdrop and a translucent panel fill
/// over it. Add the content as children; the fill is already the first child, so content
/// draws above it.
pub fn glass_panel(theme: &ThemeTokens) -> Div {
    let glass = theme.glass;
    let outer_radius = theme.radius_panel;
    let inner_radius = theme.radius_panel_inner();
    div()
        .relative()
        .min_w_0()
        .rounded(px(outer_radius))
        .border_1()
        .border_color(glass.panel_border)
        .bg(glass.backdrop())
        .shadow(theme.card_shadow())
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(inner_radius))
                .bg(glass.panel),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glow_masks_cover_the_element_except_its_corner_squares() {
        let row = bounds(10., 20., 200., 40.);
        let masks = corner_free_masks(row, 10.);
        assert_eq!(masks.len(), 3);
        let area: f32 = masks.iter().map(|b| f32::from(b.size.width) * f32::from(b.size.height)).sum();
        assert_eq!(area, 200. * 40. - 4. * 10. * 10., "covers all but the four corner squares, once");
        for (i, a) in masks.iter().enumerate() {
            assert!(row.contains(&a.origin));
            for b in &masks[i + 1..] {
                assert!(!a.intersects(b), "masks overlap, so the glow would be painted twice there");
            }
        }
        // No corner pixel is inside any mask.
        for corner in [point(px(11.), px(21.)), point(px(209.), px(21.)), point(px(11.), px(59.)), point(px(209.), px(59.))] {
            assert!(masks.iter().all(|m| !m.contains(&corner)), "{corner:?}");
        }
        assert_eq!(corner_free_masks(row, 0.), vec![row], "a square element is one mask");
        assert_eq!(corner_free_masks(row, 500.).len(), 1, "a radius larger than the element is capped");
    }

    #[test]
    fn sidebar_glow_and_ring_are_subtle() {
        for (dark, peak, ring) in [(true, 0.025, 0.08), (false, 0.03, 0.06)] {
            let glass = GlassTokens::build(dark);
            assert_eq!(glass.sidebar_glow_peak, peak);
            assert_eq!(glass.ring_alpha, ring);
            assert_eq!(glass.sidebar_glow_peak, glass.glow_peak / 2.);
        }
    }

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn spot_gain_is_the_blurred_discs_centre_opacity() {
        let g = spot_geometry(140.0);
        // A wider disc keeps more of the colour at its centre.
        assert!(g.gain > 0.0 && g.gain < 1.0);
        assert!((spot_geometry(300.0).gain - g.gain).abs() < 1e-5, "scale invariant");
        // 1 - exp(-0.2^2 / (2 * 0.31^2)) = 0.1879...
        assert!((g.gain - 0.1879).abs() < 0.001, "gain {}", g.gain);
        assert!((g.half - 28.0).abs() < 1e-4);
        assert!((g.sigma - 43.4).abs() < 1e-3);
    }

    #[test]
    fn spot_alpha_reaches_the_peak_and_stays_a_valid_opacity() {
        let g = spot_geometry(140.0);
        let a = spot_alpha(0.16, g);
        assert!((a * g.gain - 0.16).abs() < 1e-4);
        assert_eq!(spot_alpha(5.0, g), 1.0);
        assert_eq!(spot_alpha(-1.0, g), 0.0);
        for dark in [true, false] {
            let t = GlassTokens::build(dark);
            let a = spot_alpha(t.glow_peak, spot_geometry(t.glow_radius));
            assert!(a > 0.0 && a < 1.0, "the colour opacity {a} is not clamped");
        }
    }

    #[test]
    fn local_point_is_the_offset_from_the_elements_corner() {
        let p = local_point(point(px(100.), px(40.)), point(px(130.), px(52.)));
        assert_eq!((p.x, p.y), (px(30.), px(12.)));
        // The pointer can be outside the element (while the glow fades out after leaving).
        let p = local_point(point(px(100.), px(40.)), point(px(90.), px(10.)));
        assert_eq!((p.x, p.y), (px(-10.), px(-30.)));
    }

    #[test]
    fn fade_in_takes_the_fade_in_time_and_stops_requesting_frames() {
        let mut s = GlowState::default();
        assert!(s.advance(GLOW_FADE_IN_SECS / 2.0, true));
        assert!((s.strength - 0.5).abs() < 1e-5);
        assert!(!s.advance(GLOW_FADE_IN_SECS, true), "settled at 1");
        assert_eq!(s.strength, 1.0);
        // Resting under the pointer: settled, so no frame is requested.
        assert!(!s.advance(0.016, true));
    }

    #[test]
    fn fade_out_is_slower_and_ends_at_zero() {
        let mut s = GlowState {
            strength: 1.0,
            ..Default::default()
        };
        assert!(s.advance(GLOW_FADE_OUT_SECS / 4.0, false));
        assert!((s.strength - 0.75).abs() < 1e-5);
        assert!(!s.advance(1.0, false));
        assert_eq!(s.strength, 0.0);
        // Idle: nothing changes, nothing is requested.
        assert!(!s.advance(0.016, false));
        assert!(GLOW_FADE_OUT_SECS > GLOW_FADE_IN_SECS);
    }

    #[test]
    fn a_fade_that_reverses_keeps_its_strength() {
        let mut s = GlowState::default();
        s.advance(GLOW_FADE_IN_SECS / 2.0, true);
        s.advance(GLOW_FADE_OUT_SECS / 10.0, false);
        assert!(
            s.strength > 0.3 && s.strength < 0.5,
            "strength {}",
            s.strength
        );
    }

    #[test]
    fn ease_runs_from_zero_to_one_and_clamps() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(ease(-3.0), 0.0);
        assert_eq!(ease(7.0), 1.0);
    }

    #[test]
    fn the_glow_is_skipped_only_when_none_of_it_can_show_inside_the_element() {
        let g = spot_geometry(140.0);
        let row = bounds(0., 0., 400., 60.);
        // Centred in the row, on its edge, and a little outside (the tail still reaches in).
        assert!(spot_reaches(row, point(px(200.), px(30.)), g));
        assert!(spot_reaches(row, point(px(400.), px(0.)), g));
        assert!(spot_reaches(row, point(px(400. + 100.), px(30.)), g));
        // Far outside: the disc and its whole tail are past the element.
        let reach = g.half + 3.0 * g.sigma;
        assert!(!spot_reaches(row, point(px(400. + reach + 1.), px(30.)), g));
        assert!(!spot_reaches(row, point(px(200.), px(-reach - 1.)), g));
    }

    #[test]
    fn the_extent_is_a_square_around_the_centre() {
        let g = spot_geometry(140.0);
        let b = spot_extent(point(px(50.), px(80.)), g);
        let reach = g.half + 3.0 * g.sigma;
        assert!((f32::from(b.size.width) - 2.0 * reach).abs() < 1e-3);
        assert!((f32::from(b.origin.x) - (50.0 - reach)).abs() < 1e-3);
        assert!((f32::from(b.origin.y) - (80.0 - reach)).abs() < 1e-3);
    }

    #[test]
    fn pressed_fill_darkens_a_fill_and_gives_a_ghost_button_the_shade() {
        let t = GlassTokens::build(true);
        let base: Hsla = rgb(0x405070).into();
        let pressed = t.pressed_fill(base);
        assert!(pressed.l < base.l, "{} !< {}", pressed.l, base.l);
        assert!((pressed.a - 1.0).abs() < 1e-4);
        let ghost = t.pressed_fill(Hsla::transparent_black());
        assert!((ghost.a - t.pressed_shade.a).abs() < 1e-4);
    }

    #[test]
    fn button_shadows_follow_the_three_states() {
        let t = GlassTokens::build(true);
        let rest = t.rest_shadows();
        assert_eq!(rest.len(), 1);
        assert_eq!((rest[0].offset.y, rest[0].blur_radius), (px(2.), px(3.)));
        assert!(!rest[0].inset);
        let hover = t.hover_shadows(true);
        assert!(hover.iter().any(|s| s.blur_radius == px(14.)));
        assert_eq!(hover.len(), 2);
        assert_eq!(t.hover_shadows(false).len(), 1, "no drop shadow under a see-through button");
        let pressed = t.pressed_shadows();
        assert_eq!(pressed.len(), 1, "pressed uses a single subtle inner shadow with no outer glow");
        assert!(pressed[0].inset, "pressed uses an inner shadow");
        assert_eq!((pressed[0].offset.y, pressed[0].blur_radius), (px(1.), px(2.)));
        assert!((pressed[0].color.a - 0.18).abs() < 1e-6);
        assert_eq!(PRESS_OFFSET, 0.0);
    }

    #[test]
    fn the_glass_look_carries_no_accent_colour() {
        for dark in [true, false] {
            let g = GlassTokens::build(dark);
            for (name, c) in [
                ("backdrop_from", g.backdrop_from),
                ("backdrop_to", g.backdrop_to),
                ("panel", g.panel),
                ("row_hover", g.row_hover),
                ("row_selected", g.row_selected),
                ("row_selected_ring", g.row_selected_ring),
                ("menu", g.menu),
                ("menu_row_hover", g.menu_row_hover),
                ("glow", g.glow),
                ("hover_glow", g.hover_glow),
                ("pressed_glow", g.pressed_glow),
                ("accordion_pressed_inset", g.accordion_pressed_inset),
                ("accordion_pressed_shade", g.accordion_pressed_shade),
            ] {
                // Blue is what the user rejected: blue must never stand out over red and green.
                let rgb: gpui::Rgba = c.into();
                assert!(
                    rgb.b - rgb.r.min(rgb.g) < 0.01,
                    "dark={dark}: {name} {c:?} is tinted blue"
                );
            }
        }
    }

    #[test]
    fn accordion_pressed_tokens_are_subtle_and_neutral_across_all_palettes() {
        for &palette in BasePalette::ALL {
            for dark in [true, false] {
                let g = GlassTokens::for_palette(palette, dark, false);
                let shadows = g.accordion_pressed_shadows();
                assert_eq!(
                    shadows.len(),
                    1,
                    "palette={palette:?} dark={dark}: accordion press uses 1 inset shadow with no outer glow"
                );
                let s = &shadows[0];
                assert!(s.inset, "palette={palette:?} dark={dark}: shadow must be inset");
                assert_eq!(s.offset.x, px(0.));
                assert_eq!(s.offset.y, px(1.));
                assert_eq!(s.blur_radius, px(2.));
                assert_eq!(s.spread_radius, px(0.));

                let button_pressed = g.pressed_shadows();
                assert_eq!(
                    button_pressed, shadows,
                    "palette={palette:?} dark={dark}: controls and accordions share the same subtle press shadow"
                );
                let expected_inset_a = if dark { 0.18 } else { 0.10 };
                let expected_shade_a = if dark { 0.05 } else { 0.04 };
                assert!((s.color.a - expected_inset_a).abs() < 1e-6);
                assert!((g.accordion_pressed_shade.a - expected_shade_a).abs() < 1e-6);
                assert!((g.pressed_shade.a - expected_shade_a).abs() < 1e-6);

                let base: Hsla = if dark {
                    rgb(0x262626).into()
                } else {
                    rgb(0xECECEC).into()
                };
                let pressed = g.accordion_pressed_fill(base);
                let button_fill = g.pressed_fill(base);
                assert!(
                    pressed.l < base.l,
                    "palette={palette:?} dark={dark}: {} !< {}",
                    pressed.l,
                    base.l
                );
                assert_eq!(
                    pressed, button_fill,
                    "palette={palette:?} dark={dark}: controls and accordions share the same subtle press fill"
                );
                assert_eq!(
                    pressed.s, 0.0,
                    "palette={palette:?} dark={dark}: neutral base must remain unsaturated"
                );
                assert!((pressed.a - 1.0).abs() < 1e-4);

                let ghost = g.accordion_pressed_fill(Hsla::transparent_black());
                assert!((ghost.a - expected_shade_a).abs() < 1e-4);
                assert_eq!(ghost.s, 0.0);
            }
        }
    }

    #[test]
    fn glass_text_stays_readable() {
        // The light panel must be bright enough for dark text and the dark panel dark enough
        // for light text, whatever the gradient behind it does.
        let light = GlassTokens::build(false);
        let dark = GlassTokens::build(true);
        assert!(light.panel.l > 0.9 && light.panel.a > 0.6);
        assert!(dark.panel.l < 0.15 && dark.panel.a > 0.6);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn scroll_activity_window_suppresses_glow_during_scroll() {
        assert!(!scroll_activity::is_active_at(100, 0));
        assert!(scroll_activity::is_active_at(100, 100));
        assert!(scroll_activity::is_active_at(
            100 + SCROLL_ACTIVITY_SUPPRESS_MS - 1,
            100
        ));
        assert!(!scroll_activity::is_active_at(
            100 + SCROLL_ACTIVITY_SUPPRESS_MS,
            100
        ));
        notify_scroll_activity();
        assert!(is_scroll_active());
    }
}
