use gpui::{point, px, rgb, rgba, BoxShadow, FontWeight, Global, Hsla, SharedString};
use serde::{Deserialize, Serialize};

use crate::glass::GlassTokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ColorSchemeId {
    #[default]
    Paper,
    Blue,
    Teal,
    Violet,
    Rose,
    Amber,
    Graphite,
    Custom,
}

impl ColorSchemeId {
    pub const ALL: &'static [ColorSchemeId] = &[
        ColorSchemeId::Paper,
        ColorSchemeId::Blue,
        ColorSchemeId::Teal,
        ColorSchemeId::Violet,
        ColorSchemeId::Rose,
        ColorSchemeId::Amber,
        ColorSchemeId::Graphite,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Paper => "Quiet Paper",
            Self::Blue => "Blue",
            Self::Teal => "Teal",
            Self::Violet => "Violet",
            Self::Rose => "Rose",
            Self::Amber => "Amber",
            Self::Graphite => "Graphite",
            Self::Custom => "Custom",
        }
    }

    pub fn id_str(self) -> &'static str {
        match self {
            Self::Paper => "paper",
            Self::Blue => "blue",
            Self::Teal => "teal",
            Self::Violet => "violet",
            Self::Rose => "rose",
            Self::Amber => "amber",
            Self::Graphite => "graphite",
            Self::Custom => "custom",
        }
    }

    pub fn swatch_hex(self, dark: bool) -> u32 {
        match (self, dark) {
            (Self::Paper, false) => 0x2B5FA8,
            (Self::Paper, true) => 0x7BA3E6,
            (Self::Blue, false) => 0x2A63C4,
            (Self::Blue, true) => 0x7AA2F0,
            (Self::Teal, false) => 0x167A72,
            (Self::Teal, true) => 0x5CC8BE,
            (Self::Violet, false) => 0x6B46C1,
            (Self::Violet, true) => 0xA98BF0,
            (Self::Rose, false) => 0xC53055,
            (Self::Rose, true) => 0xF07B97,
            (Self::Amber, false) => 0xB76A12,
            (Self::Amber, true) => 0xE8A94E,
            (Self::Graphite, false) => 0x4A4D55,
            (Self::Graphite, true) => 0xC8CBD4,
            (Self::Custom, _) => 0x2F6FDC,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FontChoice {
    #[default]
    Inter,
    Manrope,
    Plex,
    Source,
    System,
}

impl FontChoice {
    pub const ALL: &'static [FontChoice] = &[
        FontChoice::Inter,
        FontChoice::Manrope,
        FontChoice::Plex,
        FontChoice::Source,
        FontChoice::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Inter => "Inter (default)",
            Self::Manrope => "Manrope",
            Self::Plex => "IBM Plex Sans",
            Self::Source => "Source Sans 3",
            Self::System => "System font",
        }
    }

    pub fn family(self) -> &'static str {
        match self {
            Self::Inter => "Inter",
            Self::Manrope => "Manrope",
            Self::Plex => "IBM Plex Sans",
            Self::Source => "Source Sans 3",
            Self::System => {
                #[cfg(target_arch = "wasm32")]
                {
                    "Inter"
                }
                #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
                {
                    "Segoe UI"
                }
                #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
                {
                    ".AppleSystemUIFont"
                }
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    not(target_os = "windows"),
                    not(target_os = "macos")
                ))]
                {
                    "DejaVu Sans"
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleFontChoice {
    #[default]
    Manrope,
    MatchUi,
    SourceSerif4,
    Inter,
    Plex,
}

impl TitleFontChoice {
    pub const ALL: &'static [TitleFontChoice] = &[
        TitleFontChoice::Manrope,
        TitleFontChoice::MatchUi,
        TitleFontChoice::SourceSerif4,
        TitleFontChoice::Inter,
        TitleFontChoice::Plex,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Manrope => "Manrope",
            Self::MatchUi => "Match UI",
            Self::SourceSerif4 => "Source Serif 4",
            Self::Inter => "Inter",
            Self::Plex => "IBM Plex Sans",
        }
    }

    pub fn font_family(self, ui_sans: &SharedString) -> SharedString {
        match self {
            Self::Manrope => SharedString::from("Manrope"),
            Self::MatchUi => ui_sans.clone(),
            Self::SourceSerif4 => SharedString::from("Source Serif 4"),
            Self::Inter => SharedString::from("Inter"),
            Self::Plex => SharedString::from("IBM Plex Sans"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardSurfaceStyle {
    #[default]
    Quiet,
    Outlined,
    Elevated,
}

impl CardSurfaceStyle {
    pub const ALL: &'static [CardSurfaceStyle] = &[
        CardSurfaceStyle::Quiet,
        CardSurfaceStyle::Outlined,
        CardSurfaceStyle::Elevated,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Quiet => "Quiet",
            Self::Outlined => "Outlined",
            Self::Elevated => "Elevated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionHeaderStyle {
    #[default]
    Neutral,
    Tinted,
}

impl SectionHeaderStyle {
    pub const ALL: &'static [SectionHeaderStyle] =
        &[SectionHeaderStyle::Neutral, SectionHeaderStyle::Tinted];

    pub fn label(self) -> &'static str {
        match self {
            Self::Neutral => "Neutral",
            Self::Tinted => "Tinted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ThemeAppearance {
    #[serde(default)]
    pub title_font: TitleFontChoice,
    #[serde(default)]
    pub card_surface: CardSurfaceStyle,
    #[serde(default)]
    pub section_header: SectionHeaderStyle,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TintedPillColors {
    pub bg: Hsla,
    pub hover_bg: Hsla,
    pub border: Hsla,
}

/// Platform-appropriate default monospace font family.
pub fn default_mono_font() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        "monospace"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        "Cascadia Mono"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        "SF Mono"
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        "DejaVu Sans Mono"
    }
}

/// Checks whether a browser's `navigator.platform` and `navigator.userAgent` indicate macOS.
///
/// Matches macOS (`MacIntel`, `MacARM64`, `Macintosh`, `Mac OS X`) while avoiding false
/// positives on iOS user agents containing `"like Mac OS X"`.
pub fn is_macos_browser_agent(platform: &str, user_agent: &str) -> bool {
    let p = platform.to_ascii_lowercase();
    if p.contains("mac") {
        return true;
    }
    let ua = user_agent.to_ascii_lowercase();
    ua.contains("macintosh") || (ua.contains("mac os x") && !ua.contains("like mac os x"))
}

/// Returns `true` when running on macOS: compile-time `true` on native macOS, runtime
/// `navigator.platform` / `navigator.userAgent` detection on `wasm32`, and `false` on
/// Windows and Linux.
pub fn is_macos_platform() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(target_arch = "wasm32")]
    {
        use std::sync::OnceLock;
        static IS_MAC: OnceLock<bool> = OnceLock::new();
        *IS_MAC.get_or_init(|| {
            let global = js_sys::global();
            let nav = match js_sys::Reflect::get(
                &global,
                &wasm_bindgen::JsValue::from_str("navigator"),
            ) {
                Ok(v) if v.is_object() => v,
                _ => return false,
            };
            let platform = js_sys::Reflect::get(
                &nav,
                &wasm_bindgen::JsValue::from_str("platform"),
            )
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
            let user_agent = js_sys::Reflect::get(
                &nav,
                &wasm_bindgen::JsValue::from_str("userAgent"),
            )
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
            is_macos_browser_agent(&platform, &user_agent)
        })
    }
    #[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
    {
        false
    }
}

/// Exact Quiet Paper palette and typography tokens matching `gpui-ui/src/theme.ts`.
#[derive(Debug, Clone)]
pub struct ThemeTokens {
    pub dark: bool,
    pub mode: ThemeMode,
    pub scheme: ColorSchemeId,
    pub custom_accent: String,
    pub font_choice: FontChoice,
    pub base_size: f32,
    pub scale: f32,
    pub appearance: ThemeAppearance,

    pub font_sans: SharedString,
    pub font_title: SharedString,
    /// Font of the item titles in the card list.
    pub font_card_title: SharedString,
    pub font_mono: SharedString,

    pub canvas: Hsla,
    pub topbar: Hsla,
    pub background: Hsla,
    pub foreground: Hsla,
    pub card: Hsla,
    pub muted: Hsla,
    pub muted_foreground: Hsla,
    pub popover: Hsla,
    pub popover_foreground: Hsla,
    pub border: Hsla,
    pub border_soft: Hsla,
    pub input: Hsla,
    pub secondary: Hsla,
    pub secondary_foreground: Hsla,
    pub accent: Hsla,
    pub accent_foreground: Hsla,
    pub primary: Hsla,
    pub ring: Hsla,
    pub primary_foreground: Hsla,
    pub primary_soft: Hsla,
    pub primary_tint: Hsla,
    pub primary_line: Hsla,
    pub primary_deep: Hsla,
    pub header_tint: Hsla,
    pub journal: Hsla,
    pub destructive: Hsla,
    pub destructive_foreground: Hsla,
    pub success: Hsla,
    pub success_foreground: Hsla,
    pub warning: Hsla,
    pub warning_foreground: Hsla,
    pub error: Hsla,
    pub error_foreground: Hsla,
    pub orange: Hsla,
    pub amber: Hsla,

    /// Colours and numbers of the glass look (translucent list, pointer glow, pressed buttons).
    pub glass: GlassTokens,
}

impl Global for ThemeTokens {}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self::build(
            ThemeMode::Light,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
        )
    }
}

impl ThemeTokens {
    pub fn build(
        mode: ThemeMode,
        scheme: ColorSchemeId,
        custom_accent: &str,
        font_choice: FontChoice,
        base_size: f32,
    ) -> Self {
        Self::build_with_system(mode, false, scheme, custom_accent, font_choice, base_size)
    }

    /// `system_dark` is the platform appearance. It only matters when `mode` is `System`.
    pub fn build_with_system(
        mode: ThemeMode,
        system_dark: bool,
        scheme: ColorSchemeId,
        custom_accent: &str,
        font_choice: FontChoice,
        base_size: f32,
    ) -> Self {
        Self::build_with_appearance(
            mode,
            system_dark,
            scheme,
            custom_accent,
            font_choice,
            base_size,
            ThemeAppearance::default(),
        )
    }

    /// Build theme tokens with full appearance customization (heading font, card surface, and
    /// section header treatment). `system_dark` only matters when `mode` is `System`.
    pub fn build_with_appearance(
        mode: ThemeMode,
        system_dark: bool,
        scheme: ColorSchemeId,
        custom_accent: &str,
        font_choice: FontChoice,
        base_size: f32,
        appearance: ThemeAppearance,
    ) -> Self {
        let dark = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => system_dark,
        };
        let scale = (base_size / 13.0).clamp(0.85, 1.35);
        let font_sans = SharedString::from(font_choice.family());
        let font_title = appearance.title_font.font_family(&font_sans);
        let font_card_title = font_title.clone();

        let mut t = if !dark {
            Self {
                dark: false,
                mode,
                scheme,
                custom_accent: custom_accent.to_owned(),
                font_choice,
                base_size,
                scale,
                appearance,
                font_sans,
                font_title,
                font_card_title,
                font_mono: SharedString::from(default_mono_font()),
                canvas: rgb(0xF7F6F3).into(),
                topbar: rgb(0xF1EFEA).into(),
                background: rgb(0xFFFFFF).into(),
                foreground: rgb(0x23221F).into(),
                card: rgb(0xFBFAF8).into(),
                muted: rgb(0xF4F2EE).into(),
                muted_foreground: rgb(0x6B675F).into(),
                popover: rgb(0xFFFFFF).into(),
                popover_foreground: rgb(0x23221F).into(),
                border: rgb(0xE4E1DA).into(),
                border_soft: rgb(0xECE9E3).into(),
                input: rgb(0xD2CEC5).into(),
                secondary: rgb(0xF1EFEA).into(),
                secondary_foreground: rgb(0x3B3934).into(),
                accent: rgb(0xF1EFEA).into(),
                accent_foreground: rgb(0x23221F).into(),
                primary: rgb(0x2B5FA8).into(),
                ring: rgb(0x2B5FA8).into(),
                primary_foreground: rgb(0xFFFFFF).into(),
                primary_soft: rgb(0xEEF3FA).into(),
                primary_tint: rgb(0xE3ECF9).into(),
                primary_line: rgb(0xC9D7EC).into(),
                primary_deep: rgb(0x1D467F).into(),
                header_tint: rgb(0xF6F8FC).into(),
                journal: rgb(0x1F7A62).into(),
                destructive: rgb(0xC6352E).into(),
                destructive_foreground: rgb(0xFCFCFC).into(),
                success: rgb(0xE7F6EC).into(),
                success_foreground: rgb(0x1F6B3B).into(),
                warning: rgb(0xFAF2D8).into(),
                warning_foreground: rgb(0x805B10).into(),
                error: rgb(0xFBE9E8).into(),
                error_foreground: rgb(0xB32A24).into(),
                orange: rgb(0xD9622B).into(),
                amber: rgb(0xF59E0B).into(),
                glass: GlassTokens::build(false),
            }
        } else {
            Self {
                dark: true,
                mode,
                scheme,
                custom_accent: custom_accent.to_owned(),
                font_choice,
                base_size,
                scale,
                appearance,
                font_sans,
                font_title,
                font_card_title,
                font_mono: SharedString::from(default_mono_font()),
                canvas: rgb(0x141413).into(),
                topbar: rgb(0x1A1917).into(),
                background: rgb(0x1E1D1B).into(),
                foreground: rgb(0xEDEBE6).into(),
                card: rgb(0x1A1917).into(),
                muted: rgb(0x272623).into(),
                muted_foreground: rgb(0xA29E94).into(),
                popover: rgb(0x242320).into(),
                popover_foreground: rgb(0xEDEBE6).into(),
                border: rgb(0x35332F).into(),
                border_soft: rgb(0x2C2A27).into(),
                input: rgb(0x47443E).into(),
                secondary: rgb(0x2A2926).into(),
                secondary_foreground: rgb(0xE4E1DA).into(),
                accent: rgb(0x2A2926).into(),
                accent_foreground: rgb(0xEDEBE6).into(),
                primary: rgb(0x7BA3E6).into(),
                ring: rgb(0x7BA3E6).into(),
                primary_foreground: rgb(0x0E121C).into(),
                primary_soft: rgb(0x1D2431).into(),
                primary_tint: rgb(0x243350).into(),
                primary_line: rgb(0x35507E).into(),
                primary_deep: rgb(0xA9C4F0).into(),
                header_tint: rgb(0x1B212D).into(),
                journal: rgb(0x55C2A0).into(),
                destructive: rgb(0xE06055).into(),
                destructive_foreground: rgb(0x1A0F0E).into(),
                success: rgb(0x1B3B28).into(),
                success_foreground: rgb(0x74D498).into(),
                warning: rgb(0x3D3219).into(),
                warning_foreground: rgb(0xE8C76A).into(),
                error: rgb(0x3E1D1B).into(),
                error_foreground: rgb(0xF0877E).into(),
                orange: rgb(0xD9622B).into(),
                amber: rgb(0xF59E0B).into(),
                glass: GlassTokens::build(true),
            }
        };

        if scheme != ColorSchemeId::Paper {
            let p = if scheme == ColorSchemeId::Custom {
                parse_hex_color(custom_accent).unwrap_or_else(|| rgb(0x2F6FDC).into())
            } else {
                rgb(scheme.swatch_hex(dark)).into()
            };
            t.primary = p;
            t.ring = p;
            t.header_tint = mix_hsla(p, 0.04, t.background);
            t.primary_soft = mix_hsla(p, 0.08, t.background);
            t.primary_tint = mix_hsla(p, 0.15, t.background);
            t.primary_line = mix_hsla(p, 0.30, t.background);
            t.primary_deep = mix_hsla(
                p,
                if dark { 0.70 } else { 0.80 },
                if dark {
                    rgb(0xFFFFFF).into()
                } else {
                    rgb(0x000000).into()
                },
            );
        }

        t
    }

    pub fn sp(&self, v: f32) -> gpui::Pixels {
        px(v * self.scale)
    }

    /// Card elevation shadow matching `raised-shadow` in `theme.ts`.
    pub fn raised_shadow(&self) -> Vec<BoxShadow> {
        if self.dark {
            vec![
                BoxShadow {
                    color: rgba(0xFFFFFF0D).into(),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x00000040).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(4.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x00000059).into(),
                    offset: point(px(0.), px(12.)),
                    blur_radius: px(32.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ]
        } else {
            vec![
                BoxShadow {
                    color: rgba(0x23221F0D).into(),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x23221F0A).into(),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(4.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x23221F14).into(),
                    offset: point(px(0.), px(12.)),
                    blur_radius: px(32.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ]
        }
    }

    /// Surface fill for collapsible group headers and item-pane accordion headers.
    /// `Tinted` uses the scheme accent header tint; `Neutral` uses the elevated glass row in dark
    /// mode and a soft warm paper band (`muted` at 55% alpha) in light mode.
    pub fn section_header_bg(&self) -> Hsla {
        match self.appearance.section_header {
            SectionHeaderStyle::Tinted => self.header_tint,
            SectionHeaderStyle::Neutral => {
                if self.dark {
                    self.glass.row
                } else {
                    with_alpha(self.muted, 0.55)
                }
            }
        }
    }

    /// Hairline border for collapsible group headers and item-pane accordion headers.
    pub fn section_header_border(&self) -> Hsla {
        match self.appearance.section_header {
            SectionHeaderStyle::Tinted => with_alpha(self.primary_line, 0.70),
            SectionHeaderStyle::Neutral => {
                if self.dark {
                    self.glass.row_border
                } else {
                    with_alpha(self.border, 0.65)
                }
            }
        }
    }

    /// Hover surface for collapsible group headers and item-pane accordion headers.
    pub fn section_header_hover(&self) -> Hsla {
        self.glass.row_hover
    }

    /// Resting fill for item cards in the library list.
    pub fn card_surface_bg(&self) -> Hsla {
        match self.appearance.card_surface {
            CardSurfaceStyle::Quiet | CardSurfaceStyle::Outlined => {
                if self.dark {
                    gpui::transparent_black()
                } else {
                    self.glass.row
                }
            }
            CardSurfaceStyle::Elevated => {
                if self.dark {
                    self.glass.row
                } else {
                    self.card
                }
            }
        }
    }

    /// Border color for item cards in the library list, accounting for selection and card surface.
    pub fn card_surface_border(&self, selected: bool) -> Hsla {
        if selected {
            self.glass.row_selected_ring
        } else {
            match self.appearance.card_surface {
                CardSurfaceStyle::Quiet => with_alpha(self.glass.row_selected_ring, 0.),
                CardSurfaceStyle::Outlined => {
                    if self.dark {
                        self.glass.row_border
                    } else {
                        with_alpha(self.border, 0.70)
                    }
                }
                CardSurfaceStyle::Elevated => {
                    if self.dark {
                        with_alpha(self.glass.row_border, 0.85)
                    } else {
                        with_alpha(self.border, 0.55)
                    }
                }
            }
        }
    }

    /// Adapts a user or semantic accent color for dark surfaces by lightening it toward white.
    pub fn adapt_accent(&self, color: Hsla) -> Hsla {
        if self.dark {
            mix_hsla(color, 0.25, rgb(0xFFFFFF).into())
        } else {
            color
        }
    }

    /// Computes consistent background, hover, and border colors for an accent-tinted pill or chip.
    pub fn tinted_pill(&self, accent: Hsla) -> TintedPillColors {
        TintedPillColors {
            bg: with_alpha(accent, if self.dark { 0.22 } else { 0.18 }),
            hover_bg: with_alpha(accent, if self.dark { 0.34 } else { 0.30 }),
            border: with_alpha(accent, 0.50),
        }
    }

    /// Alpha for frosted/floating surfaces (popovers, pickers, overlays) in the active theme mode.
    pub fn floating_surface_alpha(&self) -> f32 {
        if self.dark { 0.88 } else { 0.91 }
    }

    /// Pane card elevation: the soft drop shadows of [`Self::raised_shadow`] without the
    /// 1px spread ring. Cards draw a real 1px border, and GPUI grows a spread shadow's
    /// bounds without growing its corner radius, so the ring would draw a second,
    /// slightly differently curved line just outside the card's rounded corners.
    ///
    /// Only the small 4px shadow is kept: the wide 32px one blurred well past the 14px corner
    /// radius and showed as a faint square halo behind each card's rounded top corners. Cards
    /// already have a real 1px border, so they stay distinct without it.
    pub fn card_shadow(&self) -> Vec<BoxShadow> {
        let mut shadows = self.raised_shadow();
        shadows.retain(|s| s.spread_radius == px(0.) && s.blur_radius <= px(4.));
        shadows
    }

    /// Sidebar selected treeitem shadow: `pill-shadow` in `theme.ts` plus the steady soft glow
    /// ring of the glass look.
    pub fn pill_shadow(&self) -> Vec<BoxShadow> {
        let mut shadows = self.pill_drop_shadow();
        shadows.extend(self.glass.ring_shadows());
        shadows
    }

    fn pill_drop_shadow(&self) -> Vec<BoxShadow> {
        if self.dark {
            vec![
                BoxShadow {
                    color: rgba(0x0000004D).into(),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x0000004D).into(),
                    offset: point(px(0.), px(4.)),
                    blur_radius: px(12.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ]
        } else {
            vec![
                BoxShadow {
                    color: rgba(0x23221F0F).into(),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: rgba(0x23221F14).into(),
                    offset: point(px(0.), px(4.)),
                    blur_radius: px(12.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ]
        }
    }

    pub fn pill_ring_color(&self) -> Hsla {
        if self.dark {
            rgba(0xFFFFFF12).into()
        } else {
            rgba(0x23221F0F).into()
        }
    }

    /// Primary button glow matching `primary-shadow` in `theme.ts`.
    pub fn primary_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: with_alpha(self.primary, 0.35),
                offset: point(px(0.), px(1.)),
                blur_radius: px(2.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: with_alpha(self.primary, 0.25),
                offset: point(px(0.), px(6.)),
                blur_radius: px(14.),
                spread_radius: px(0.),
                inset: false,
            },
        ]
    }

    /// Small tab / chip shadow (`shadow-sm`).
    pub fn sm_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: rgba(0x0000001A).into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(3.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: rgba(0x00000014).into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(2.),
                spread_radius: px(-1.),
                inset: false,
            },
        ]
    }

    /// Selected card ring + soft glow (`Card.tsx` lines 318-321).
    pub fn selected_card_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: with_alpha(self.primary, 0.32),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(1.),
                inset: false,
            },
            BoxShadow {
                color: with_alpha(self.primary, 0.14),
                offset: point(px(0.), px(4.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
                inset: false,
            },
        ]
    }
}

pub fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = (c.a * a).clamp(0.0, 1.0);
    c
}

/// Linear sRGB color mix (`a * t + b * (1 - t)`), matching CSS `color-mix(in srgb, a pct%, b)`.
pub fn mix_hsla(a: Hsla, t: f32, b: Hsla) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let ra: gpui::Rgba = a.into();
    let rb: gpui::Rgba = b.into();
    let alpha = ra.a * t + rb.a * (1.0 - t);
    if alpha <= 0.0001 {
        return Hsla::transparent_black();
    }
    let out = gpui::Rgba {
        r: (ra.r * ra.a * t + rb.r * rb.a * (1.0 - t)) / alpha,
        g: (ra.g * ra.a * t + rb.g * rb.a * (1.0 - t)) / alpha,
        b: (ra.b * ra.a * t + rb.b * rb.a * (1.0 - t)) / alpha,
        a: alpha,
    };
    out.into()
}

pub fn parse_hex_color(s: &str) -> Option<Hsla> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() == 6 {
        let n = u32::from_str_radix(hex, 16).ok()?;
        Some(rgb(n).into())
    } else if hex.len() == 8 {
        let n = u32::from_str_radix(hex, 16).ok()?;
        Some(rgba(n).into())
    } else if hex.len() == 3 {
        let r = u32::from_str_radix(&hex[0..1], 16).ok()? * 17;
        let g = u32::from_str_radix(&hex[1..2], 16).ok()? * 17;
        let b = u32::from_str_radix(&hex[2..3], 16).ok()? * 17;
        Some(rgb((r << 16) | (g << 8) | b).into())
    } else {
        None
    }
}

/// Deterministic Quiet Paper folder color (FNV-1a hash matching `sidebar/parts.tsx`).
const FOLDER_COLORS: [u32; 7] = [
    0x2B5FA8, 0xB2457A, 0xB76A12, 0x1F7A62, 0x6A4FC8, 0xC0532E, 0x5F6B7A,
];

pub fn collection_folder_color(key: &str, dark: bool) -> Hsla {
    let mut h: u32 = 0x811c9dc5;
    for b in key.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    let hex = FOLDER_COLORS[(h as usize) % FOLDER_COLORS.len()];
    if !dark {
        return rgb(hex).into();
    }
    let r = (((hex >> 16) & 0xFF) as f32 * 1.25).min(255.0) as u32;
    let g = (((hex >> 8) & 0xFF) as f32 * 1.25).min(255.0) as u32;
    let b = ((hex & 0xFF) as f32 * 1.25).min(255.0) as u32;
    rgb((r << 16) | (g << 8) | b).into()
}

pub fn item_type_icon(item_type: &str) -> &'static str {
    match item_type {
        "journalArticle" => "file-text",
        "magazineArticle" | "newspaperArticle" => "newspaper",
        "book" => "book",
        "bookSection" => "book-open",
        "webpage" | "blogPost" => "globe",
        "conferencePaper" => "presentation",
        "thesis" => "graduation-cap",
        "report" => "scroll-text",
        "preprint" => "file-clock",
        "note" => "sticky-note",
        "attachment" => "paperclip",
        _ => "file",
    }
}

pub fn item_type_label(item_type: &str) -> &'static str {
    match item_type {
        "journalArticle" => "Journal Article",
        "magazineArticle" => "Magazine Article",
        "newspaperArticle" => "Newspaper Article",
        "book" => "Book",
        "bookSection" => "Book Section",
        "webpage" => "Web Page",
        "blogPost" => "Blog Post",
        "conferencePaper" => "Conference Paper",
        "thesis" => "Thesis",
        "report" => "Report",
        "preprint" => "Preprint",
        "note" => "Note",
        "attachment" => "Attachment",
        _ => "Document",
    }
}

pub fn attachment_icon(content_type: Option<&str>, link_mode: Option<&str>) -> &'static str {
    let ct = content_type.unwrap_or("");
    if ct.to_ascii_lowercase().contains("pdf") {
        "file-text"
    } else if ct.to_ascii_lowercase().contains("epub") {
        "book-open"
    } else if link_mode == Some("linked_url") {
        "link"
    } else {
        "paperclip"
    }
}

pub fn font_weight_medium() -> FontWeight {
    FontWeight::MEDIUM
}

pub fn font_weight_semibold() -> FontWeight {
    FontWeight::SEMIBOLD
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_tokens_ignore_the_scheme_accent_and_card_titles_use_manrope() {
        let paper = ThemeTokens::build(ThemeMode::Dark, ColorSchemeId::Paper, "#2f6fdc", FontChoice::Inter, 13.0);
        assert_eq!(paper.font_card_title.as_ref(), "Manrope");
        let custom = ThemeTokens::build(ThemeMode::Dark, ColorSchemeId::Custom, "#c0392b", FontChoice::Inter, 13.0);
        assert_eq!(custom.glass, paper.glass, "the glass look must not take the accent colour");
        let custom = ThemeTokens::build(ThemeMode::Light, ColorSchemeId::Custom, "#c0392b", FontChoice::Inter, 13.0);
        assert!(paper.glass.panel.l < custom.glass.panel.l, "dark panel is darker than light");
    }

    #[test]
    fn selected_sidebar_row_has_a_steady_glow_ring() {
        let t = ThemeTokens::build(ThemeMode::Dark, ColorSchemeId::Paper, "#2f6fdc", FontChoice::Inter, 13.0);
        let ring = t.pill_shadow();
        assert!(ring.iter().any(|s| s.blur_radius == px(14.) && s.color.a > 0.0 && s.offset.y == px(0.)));
    }

    #[test]
    fn system_font_uses_platform_native_ui_font() {
        let fam = FontChoice::System.family();
        assert_ne!(fam, "Inter");
        #[cfg(target_os = "windows")]
        assert_eq!(fam, "Segoe UI");
        #[cfg(target_os = "macos")]
        assert_eq!(fam, ".AppleSystemUIFont");
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        assert_eq!(fam, "DejaVu Sans");
    }

    #[test]
    fn mono_font_uses_platform_native_monospace_font() {
        let mono = default_mono_font();
        assert_ne!(
            mono, "Inter",
            "monospace font must never fall back to proportional Inter"
        );
        #[cfg(target_arch = "wasm32")]
        assert_eq!(mono, "monospace");
        #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
        assert_eq!(mono, "Cascadia Mono");
        #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
        assert_eq!(mono, "SF Mono");
        #[cfg(all(
            not(target_arch = "wasm32"),
            not(target_os = "windows"),
            not(target_os = "macos")
        ))]
        assert_eq!(mono, "DejaVu Sans Mono");

        let light = ThemeTokens::build(
            ThemeMode::Light,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
        );
        let dark = ThemeTokens::build(
            ThemeMode::Dark,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
        );
        assert_eq!(light.font_mono.as_ref(), mono);
        assert_eq!(dark.font_mono.as_ref(), mono);
    }

    #[test]
    fn macos_browser_agent_detection_distinguishes_macos_from_windows_linux_and_ios() {
        assert!(is_macos_browser_agent("MacIntel", ""));
        assert!(is_macos_browser_agent("MacARM64", ""));
        assert!(is_macos_browser_agent(
            "",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36"
        ));
        assert!(!is_macos_browser_agent(
            "Win32",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36"
        ));
        assert!(!is_macos_browser_agent(
            "Linux x86_64",
            "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0"
        ));
        assert!(!is_macos_browser_agent(
            "iPhone",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15"
        ));
    }

    #[test]
    fn title_font_choice_resolves_both_title_and_card_title_tokens() {
        let ui_sans = SharedString::from(FontChoice::Source.family());
        assert_eq!(TitleFontChoice::default(), TitleFontChoice::Manrope);
        assert_eq!(TitleFontChoice::ALL.len(), 5);
        for &choice in TitleFontChoice::ALL {
            assert!(!choice.label().is_empty());
            let expected = match choice {
                TitleFontChoice::Manrope => "Manrope",
                TitleFontChoice::MatchUi => ui_sans.as_ref(),
                TitleFontChoice::SourceSerif4 => "Source Serif 4",
                TitleFontChoice::Inter => "Inter",
                TitleFontChoice::Plex => "IBM Plex Sans",
            };
            assert_eq!(choice.font_family(&ui_sans).as_ref(), expected);

            let tokens = ThemeTokens::build_with_appearance(
                ThemeMode::Light,
                false,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Source,
                13.0,
                ThemeAppearance {
                    title_font: choice,
                    ..ThemeAppearance::default()
                },
            );
            assert_eq!(tokens.font_title.as_ref(), expected);
            assert_eq!(tokens.font_card_title, tokens.font_title);
            assert_eq!(tokens.appearance.title_font, choice);
        }
    }

    #[test]
    fn section_header_tokens_follow_style_in_light_and_dark_modes() {
        assert_eq!(SectionHeaderStyle::default(), SectionHeaderStyle::Neutral);
        assert_eq!(SectionHeaderStyle::ALL.len(), 2);
        for &style in SectionHeaderStyle::ALL {
            assert!(!style.label().is_empty());
        }

        for (mode, dark) in [(ThemeMode::Light, false), (ThemeMode::Dark, true)] {
            let neutral = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Teal,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    section_header: SectionHeaderStyle::Neutral,
                    ..ThemeAppearance::default()
                },
            );
            let tinted = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Teal,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    section_header: SectionHeaderStyle::Tinted,
                    ..ThemeAppearance::default()
                },
            );

            assert_eq!(
                neutral.section_header_bg(),
                if dark {
                    neutral.glass.row
                } else {
                    with_alpha(neutral.muted, 0.55)
                }
            );
            assert_eq!(
                neutral.section_header_border(),
                if dark {
                    neutral.glass.row_border
                } else {
                    with_alpha(neutral.border, 0.65)
                }
            );
            assert_eq!(tinted.section_header_bg(), tinted.header_tint);
            assert_eq!(
                tinted.section_header_border(),
                with_alpha(tinted.primary_line, 0.70)
            );
            assert_ne!(neutral.section_header_bg(), tinted.section_header_bg());
            assert_eq!(neutral.section_header_hover(), neutral.glass.row_hover);
            assert_eq!(tinted.section_header_hover(), tinted.glass.row_hover);
        }
    }

    #[test]
    fn card_surface_tokens_follow_style_and_selection_in_light_and_dark_modes() {
        assert_eq!(CardSurfaceStyle::default(), CardSurfaceStyle::Quiet);
        assert_eq!(CardSurfaceStyle::ALL.len(), 3);
        for &style in CardSurfaceStyle::ALL {
            assert!(!style.label().is_empty());
        }

        for (mode, dark) in [(ThemeMode::Light, false), (ThemeMode::Dark, true)] {
            let quiet = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    card_surface: CardSurfaceStyle::Quiet,
                    ..ThemeAppearance::default()
                },
            );
            let outlined = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    card_surface: CardSurfaceStyle::Outlined,
                    ..ThemeAppearance::default()
                },
            );
            let elevated = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    card_surface: CardSurfaceStyle::Elevated,
                    ..ThemeAppearance::default()
                },
            );

            // Background invariants
            if dark {
                assert_eq!(quiet.card_surface_bg(), gpui::transparent_black());
                assert_eq!(outlined.card_surface_bg(), gpui::transparent_black());
                assert_eq!(elevated.card_surface_bg(), elevated.glass.row);
            } else {
                assert_eq!(quiet.card_surface_bg(), quiet.glass.row);
                assert_eq!(outlined.card_surface_bg(), outlined.glass.row);
                assert_eq!(elevated.card_surface_bg(), elevated.card);
            }

            // Unselected border invariants
            assert_eq!(quiet.card_surface_border(false).a, 0.0);
            assert!(outlined.card_surface_border(false).a > 0.0);
            assert!(elevated.card_surface_border(false).a > 0.0);
            assert_eq!(
                outlined.card_surface_border(false),
                if dark {
                    outlined.glass.row_border
                } else {
                    with_alpha(outlined.border, 0.70)
                }
            );
            assert_eq!(
                elevated.card_surface_border(false),
                if dark {
                    with_alpha(elevated.glass.row_border, 0.85)
                } else {
                    with_alpha(elevated.border, 0.55)
                }
            );

            // Selected border always uses the selection ring regardless of surface style
            for t in [&quiet, &outlined, &elevated] {
                assert_eq!(t.card_surface_border(true), t.glass.row_selected_ring);
            }
        }
    }

    #[test]
    fn adapt_accent_tinted_pill_and_floating_alpha_respect_theme_mode() {
        let light = ThemeTokens::build(
            ThemeMode::Light,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
        );
        let dark = ThemeTokens::build(
            ThemeMode::Dark,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
        );
        let base: Hsla = rgb(0x2B5FA8).into();

        assert_eq!(light.adapt_accent(base), base);
        let dark_adapted = dark.adapt_accent(base);
        assert_eq!(dark_adapted, mix_hsla(base, 0.25, rgb(0xFFFFFF).into()));
        assert!(
            dark_adapted.l > base.l,
            "dark mode should lighten dark accents"
        );

        let light_pill = light.tinted_pill(base);
        let dark_pill = dark.tinted_pill(base);
        assert_eq!(light_pill.bg, with_alpha(base, 0.18));
        assert_eq!(light_pill.hover_bg, with_alpha(base, 0.30));
        assert_eq!(light_pill.border, with_alpha(base, 0.50));
        assert_eq!(dark_pill.bg, with_alpha(base, 0.22));
        assert_eq!(dark_pill.hover_bg, with_alpha(base, 0.34));
        assert_eq!(dark_pill.border, with_alpha(base, 0.50));
        assert!(dark_pill.bg.a > light_pill.bg.a);
        assert!(dark_pill.hover_bg.a > dark_pill.bg.a);
        assert!(light_pill.hover_bg.a > light_pill.bg.a);

        assert_eq!(light.floating_surface_alpha(), 0.91);
        assert_eq!(dark.floating_surface_alpha(), 0.88);
    }
}
