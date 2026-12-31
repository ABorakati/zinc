use gpui::{point, px, rgb, rgba, BoxShadow, FontFallbacks, FontWeight, Global, Hsla, SharedString};
use serde::{Deserialize, Serialize};

use crate::bidi::Dir;
use crate::glass::GlassTokens;
use crate::rtl::{dir_from_text_dir, to_shared_string};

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

    pub fn localized_label(self) -> SharedString {
        match self {
            Self::Inter => crate::tr(zn_i18n::MsgId::ThemeFontInterDefault),
            Self::System => crate::tr(zn_i18n::MsgId::ThemeFontSystem),
            other => SharedString::from(other.label()),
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
#[serde(rename_all = "snake_case")]
pub enum BasePalette {
    #[default]
    Paper,
    Slate,
    Sepia,
    RosePine,
    Oled,
}

impl BasePalette {
    pub const ALL: &'static [BasePalette] = &[
        BasePalette::Paper,
        BasePalette::Slate,
        BasePalette::Sepia,
        BasePalette::RosePine,
        BasePalette::Oled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Paper => "Quiet Paper",
            Self::Slate => "Cool Slate",
            Self::Sepia => "Warm Sepia",
            Self::RosePine => "Rosé Pine",
            Self::Oled => "True Black",
        }
    }

    /// Returns `(bg_hex, accent_or_border_hex)` for palette preview cards in Settings.
    pub fn swatch_hex(self, dark: bool) -> (u32, u32) {
        match (self, dark) {
            (Self::Paper, false) => (0xF7F6F3, 0x2B5FA8),
            (Self::Paper, true) => (0x141413, 0x7BA3E6),
            (Self::Slate, false) => (0xEEF2F6, 0x536175),
            (Self::Slate, true) => (0x0E1117, 0x8B98AC),
            (Self::Sepia, false) => (0xECE4D5, 0x6B5E4C),
            (Self::Sepia, true) => (0x14110E, 0xA09382),
            (Self::RosePine, false) => (0xF2E9E1, 0x736287),
            (Self::RosePine, true) => (0x191724, 0xC4A7E7),
            (Self::Oled, false) => (0xF0F0F3, 0x55555E),
            (Self::Oled, true) => (0x000000, 0x92929D),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContrastLevel {
    #[default]
    Standard,
    High,
}

impl ContrastLevel {
    pub const ALL: &'static [ContrastLevel] = &[ContrastLevel::Standard, ContrastLevel::High];

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::High => "High",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CornerStyle {
    #[default]
    Rounded,
    Subtle,
    Sharp,
}

impl CornerStyle {
    pub const ALL: &'static [CornerStyle] = &[
        CornerStyle::Rounded,
        CornerStyle::Subtle,
        CornerStyle::Sharp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Rounded => "Rounded",
            Self::Subtle => "Subtle",
            Self::Sharp => "Sharp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemHeaderStyle {
    #[default]
    Tinted,
    Neutral,
    Transparent,
}

impl ItemHeaderStyle {
    pub const ALL: &'static [ItemHeaderStyle] = &[
        ItemHeaderStyle::Tinted,
        ItemHeaderStyle::Neutral,
        ItemHeaderStyle::Transparent,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tinted => "Tinted",
            Self::Neutral => "Neutral",
            Self::Transparent => "Transparent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalColorStyle {
    #[default]
    Teal,
    Accent,
    Muted,
    Custom,
}

impl JournalColorStyle {
    pub const ALL: &'static [JournalColorStyle] = &[
        JournalColorStyle::Teal,
        JournalColorStyle::Accent,
        JournalColorStyle::Muted,
        JournalColorStyle::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Teal => "Teal",
            Self::Accent => "Accent",
            Self::Muted => "Muted",
            Self::Custom => "Custom",
        }
    }
}

pub fn default_custom_journal() -> String {
    "#1f7a62".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ModeColorOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topbar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted_foreground: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_tint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orange: Option<String>,
}

impl ModeColorOverrides {
    fn fields(&self) -> [(&'static str, Option<&str>); 12] {
        [
            ("canvas", self.canvas.as_deref()),
            ("topbar", self.topbar.as_deref()),
            ("background", self.background.as_deref()),
            ("card", self.card.as_deref()),
            ("muted", self.muted.as_deref()),
            ("foreground", self.foreground.as_deref()),
            ("muted_foreground", self.muted_foreground.as_deref()),
            ("border", self.border.as_deref()),
            ("primary", self.primary.as_deref()),
            ("journal", self.journal.as_deref()),
            ("header_tint", self.header_tint.as_deref()),
            ("orange", self.orange.as_deref()),
        ]
    }

    pub fn override_count(&self) -> usize {
        self.fields()
            .into_iter()
            .filter(|(_, value)| value.map(str::trim).is_some_and(|s| !s.is_empty()))
            .count()
    }

    fn validate(&self, mode: &str) -> Result<(), String> {
        for (field, value) in self.fields() {
            if let Some(raw) = value {
                let trimmed = raw.trim();
                if !trimmed.is_empty() && parse_hex_color(trimmed).is_none() {
                    return Err(format!(
                        "Invalid hex color for {mode}.{field}: '{raw}' (expected #RRGGBB or #RGB)"
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CustomThemeOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_palette: Option<BasePalette>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast: Option<ContrastLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corners: Option<CornerStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_surface: Option<CardSurfaceStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_header: Option<SectionHeaderStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_header: Option<ItemHeaderStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_color: Option<JournalColorStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_font: Option<TitleFontChoice>,
    #[serde(default)]
    pub light: ModeColorOverrides,
    #[serde(default)]
    pub dark: ModeColorOverrides,
}

impl CustomThemeOverrides {
    pub fn override_count(&self) -> usize {
        let enum_overrides = usize::from(self.base_palette.is_some())
            + usize::from(self.contrast.is_some())
            + usize::from(self.corners.is_some())
            + usize::from(self.card_surface.is_some())
            + usize::from(self.section_header.is_some())
            + usize::from(self.item_header.is_some())
            + usize::from(self.journal_color.is_some())
            + usize::from(self.title_font.is_some());
        enum_overrides + self.light.override_count() + self.dark.override_count()
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        let parsed: Self =
            serde_json::from_str(raw).map_err(|e| format!("Invalid theme JSON: {e}"))?;
        parsed.light.validate("light")?;
        parsed.dark.validate("dark")?;
        Ok(parsed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThemeAppearance {
    #[serde(default)]
    pub base_palette: BasePalette,
    #[serde(default)]
    pub contrast: ContrastLevel,
    #[serde(default)]
    pub corners: CornerStyle,
    #[serde(default)]
    pub title_font: TitleFontChoice,
    #[serde(default)]
    pub card_surface: CardSurfaceStyle,
    #[serde(default)]
    pub section_header: SectionHeaderStyle,
    #[serde(default)]
    pub item_header: ItemHeaderStyle,
    #[serde(default)]
    pub journal_color: JournalColorStyle,
    #[serde(default = "default_custom_journal")]
    pub custom_journal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_theme: Option<CustomThemeOverrides>,
}

impl Default for ThemeAppearance {
    fn default() -> Self {
        Self {
            base_palette: BasePalette::default(),
            contrast: ContrastLevel::default(),
            corners: CornerStyle::default(),
            title_font: TitleFontChoice::default(),
            card_surface: CardSurfaceStyle::default(),
            section_header: SectionHeaderStyle::default(),
            item_header: ItemHeaderStyle::default(),
            journal_color: JournalColorStyle::default(),
            custom_journal: default_custom_journal(),
            custom_theme: None,
        }
    }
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
    /// Track of a switch that is off: visible on its surface and against its knob.
    pub switch_off: Hsla,
    /// Text and icon colour of the orange "Open PDF" pills.
    pub open_pill_fg: Hsla,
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

    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
    pub radius_panel: f32,

    /// Colours and numbers of the glass look (translucent list, pointer glow, pressed buttons).
    pub glass: GlassTokens,

    /// Active UI layout direction (`Dir::Ltr` or `Dir::Rtl`), derived from `zn_i18n`.
    pub dir: Dir,
    /// Canonical BCP-47 tag of the active UI language (`"en"`, `"zh-Hans"`, `"ar"`, ...).
    pub locale: SharedString,
    /// Monotonic locale generation counter so observers re-render on live language switches.
    pub locale_generation: u64,
    /// Locale-specific font fallbacks (`None` for English so English font lookup is unchanged).
    pub font_fallbacks: Option<FontFallbacks>,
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

    /// Build theme tokens with full appearance customization (palette, contrast, corner radius,
    /// heading font, card surface, header styling, journal color, and custom JSON overrides).
    /// `system_dark` only matters when `mode` is `System`.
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
        let scale = (base_size / 13.0).clamp(0.85, 20.0 / 13.0);

        let ct = appearance.custom_theme.as_ref();
        let base_palette = ct
            .and_then(|c| c.base_palette)
            .unwrap_or(appearance.base_palette);
        let contrast = ct.and_then(|c| c.contrast).unwrap_or(appearance.contrast);
        let corners = ct.and_then(|c| c.corners).unwrap_or(appearance.corners);
        let title_font = ct
            .and_then(|c| c.title_font)
            .unwrap_or(appearance.title_font);
        let card_surface = ct
            .and_then(|c| c.card_surface)
            .unwrap_or(appearance.card_surface);
        let section_header = ct
            .and_then(|c| c.section_header)
            .unwrap_or(appearance.section_header);
        let item_header = ct
            .and_then(|c| c.item_header)
            .unwrap_or(appearance.item_header);
        let journal_color = ct
            .and_then(|c| c.journal_color)
            .unwrap_or(appearance.journal_color);

        let resolved_appearance = ThemeAppearance {
            base_palette,
            contrast,
            corners,
            title_font,
            card_surface,
            section_header,
            item_header,
            journal_color,
            custom_journal: appearance.custom_journal,
            custom_theme: appearance.custom_theme,
        };

        let (radius_sm, radius_md, radius_lg, radius_panel) = match corners {
            CornerStyle::Rounded => (4.0, 7.0, 10.0, 14.0),
            CornerStyle::Subtle => (2.5, 4.0, 6.0, 8.0),
            CornerStyle::Sharp => (1.0, 1.5, 2.0, 2.0),
        };

        let font_sans = SharedString::from(font_choice.family());
        let font_title = title_font.font_family(&font_sans);
        let font_card_title = font_title.clone();
        let high_contrast = contrast == ContrastLevel::High;
        let glass = GlassTokens::for_palette(base_palette, dark, high_contrast);
        let dir = dir_from_text_dir(zn_i18n::active_dir());
        let locale_text = zn_i18n::active_locale();
        let fallbacks_list = zn_i18n::fallback_font_families(locale_text.as_str());
        let font_fallbacks = if fallbacks_list.is_empty() {
            None
        } else {
            Some(FontFallbacks::from_fonts(
                fallbacks_list.iter().map(|&s| s.to_owned()).collect(),
            ))
        };
        let locale = to_shared_string(locale_text);
        let locale_generation = zn_i18n::active_generation();

        let mut t = if !dark {
            Self {
                dark: false,
                mode,
                scheme,
                custom_accent: custom_accent.to_owned(),
                font_choice,
                base_size,
                scale,
                appearance: resolved_appearance,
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
                // Derived from the finished palette below.
                switch_off: Hsla::transparent_black(),
                open_pill_fg: Hsla::transparent_black(),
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
                radius_sm,
                radius_md,
                radius_lg,
                radius_panel,
                glass,
                dir,
                locale: locale.clone(),
                locale_generation,
                font_fallbacks: font_fallbacks.clone(),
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
                appearance: resolved_appearance,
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
                // Derived from the finished palette below.
                switch_off: Hsla::transparent_black(),
                open_pill_fg: Hsla::transparent_black(),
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
                destructive: rgb(0xE56B60).into(),
                destructive_foreground: rgb(0x1A0F0E).into(),
                success: rgb(0x1B3B28).into(),
                success_foreground: rgb(0x74D498).into(),
                warning: rgb(0x3D3219).into(),
                warning_foreground: rgb(0xE8C76A).into(),
                error: rgb(0x3E1D1B).into(),
                error_foreground: rgb(0xF0877E).into(),
                orange: rgb(0xD9622B).into(),
                amber: rgb(0xF59E0B).into(),
                radius_sm,
                radius_md,
                radius_lg,
                radius_panel,
                glass,
                dir,
                locale,
                locale_generation,
                font_fallbacks,
            }
        };

        // 2. Apply BasePalette base surfaces.
        Self::apply_base_palette(&mut t, base_palette, scheme);

        // 3. Apply ColorSchemeId accent & custom accent.
        if scheme != ColorSchemeId::Paper {
            let p = if scheme == ColorSchemeId::Custom {
                parse_hex_color(custom_accent).unwrap_or_else(|| rgb(0x2F6FDC).into())
            } else {
                rgb(scheme.swatch_hex(dark)).into()
            };
            Self::apply_primary_accent(&mut t, p);
        }

        // 4. Apply JournalColorStyle.
        match journal_color {
            JournalColorStyle::Teal => {}
            JournalColorStyle::Accent => {
                t.journal = t.primary_deep;
            }
            JournalColorStyle::Muted => {
                t.journal = t.muted_foreground;
            }
            JournalColorStyle::Custom => {
                if let Some(c) = parse_hex_color(&t.appearance.custom_journal) {
                    t.journal = c;
                }
            }
        }

        // 5. Apply ContrastLevel::High.
        if high_contrast {
            t.border = mix_hsla(t.foreground, 0.32, t.border);
            t.border_soft = mix_hsla(t.foreground, 0.22, t.border_soft);
            let input = mix_hsla(t.foreground, 0.30, t.input);
            t.input = ensure_contrast(input, &t.surfaces(), PART_CONTRAST);
            t.muted_foreground = mix_hsla(t.muted_foreground, 0.28, t.foreground);
            t.primary_line = mix_hsla(t.primary, 0.55, t.background);
            if journal_color == JournalColorStyle::Muted {
                t.journal = t.muted_foreground;
            }
        }

        // 6. Apply CustomThemeOverrides per-mode hex color overrides.
        let mode_overrides = t.appearance.custom_theme.as_ref().map(|ct| {
            if dark {
                ct.dark.clone()
            } else {
                ct.light.clone()
            }
        });
        if let Some(ov) = mode_overrides {
            Self::apply_mode_overrides(&mut t, &ov, high_contrast, journal_color);
        }

        t.switch_off = mix_hsla(t.muted_foreground, 0.8, t.card);
        // The darkest fill the pill takes is its hover fill.
        t.open_pill_fg = ensure_contrast(
            mix_hsla(t.orange, 0.72, t.foreground),
            &[mix_hsla(t.orange, 0.18, t.card)],
            TEXT_CONTRAST,
        );

        t
    }

    /// The opaque fills that text and controls sit on, the main background first.
    fn surfaces(&self) -> [Hsla; 6] {
        [
            self.background,
            self.card,
            self.canvas,
            self.topbar,
            self.muted,
            self.popover,
        ]
    }

    fn apply_base_palette(t: &mut Self, palette: BasePalette, scheme: ColorSchemeId) {
        match (palette, t.dark) {
            (BasePalette::Paper, _) => {}
            (BasePalette::Slate, false) => {
                t.canvas = rgb(0xEEF2F6).into();
                t.topbar = rgb(0xF5F8FB).into();
                t.background = rgb(0xFFFFFF).into();
                t.card = rgb(0xF8FAFC).into();
                t.muted = rgb(0xE8EEF5).into();
                t.popover = rgb(0xFFFFFF).into();
                t.border = rgb(0xD5DFE9).into();
                t.border_soft = rgb(0xE5ECF3).into();
                t.input = rgb(0xC2CEDC).into();
                t.foreground = rgb(0x141B24).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x536175).into();
                t.secondary = rgb(0xE8EEF5).into();
                t.secondary_foreground = rgb(0x283546).into();
                t.accent = rgb(0xE8EEF5).into();
                t.accent_foreground = t.foreground;
            }
            (BasePalette::Slate, true) => {
                t.canvas = rgb(0x0E1117).into();
                t.topbar = rgb(0x13171F).into();
                t.background = rgb(0x181C24).into();
                t.card = rgb(0x13171F).into();
                t.muted = rgb(0x202633).into();
                t.popover = rgb(0x1E2430).into();
                t.border = rgb(0x2D3545).into();
                t.border_soft = rgb(0x222936).into();
                t.input = rgb(0x3B4559).into();
                t.foreground = rgb(0xE6EDF6).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x8B98AC).into();
                t.secondary = rgb(0x232A38).into();
                t.secondary_foreground = rgb(0xD5DFE9).into();
                t.accent = rgb(0x232A38).into();
                t.accent_foreground = t.foreground;
            }
            (BasePalette::Sepia, false) => {
                t.canvas = rgb(0xECE4D5).into();
                t.topbar = rgb(0xF4EDE0).into();
                t.background = rgb(0xFAF6EE).into();
                t.card = rgb(0xF5EFE4).into();
                t.muted = rgb(0xE9DFCD).into();
                t.popover = rgb(0xFAF6EE).into();
                t.border = rgb(0xD6C9B4).into();
                t.border_soft = rgb(0xE6DCCB).into();
                t.input = rgb(0xC5B69D).into();
                t.foreground = rgb(0x2B241B).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x6B5E4C).into();
                t.secondary = rgb(0xECE3D3).into();
                t.secondary_foreground = rgb(0x413729).into();
                t.accent = rgb(0xECE3D3).into();
                t.accent_foreground = t.foreground;
            }
            (BasePalette::Sepia, true) => {
                t.canvas = rgb(0x14110E).into();
                t.topbar = rgb(0x1B1713).into();
                t.background = rgb(0x211D18).into();
                t.card = rgb(0x1B1713).into();
                t.muted = rgb(0x2A241E).into();
                t.popover = rgb(0x26211B).into();
                t.border = rgb(0x3A322A).into();
                t.border_soft = rgb(0x2D2721).into();
                t.input = rgb(0x4A4036).into();
                t.foreground = rgb(0xEDE6DA).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0xA09382).into();
                t.secondary = rgb(0x2C2620).into();
                t.secondary_foreground = rgb(0xDFD6C7).into();
                t.accent = rgb(0x2C2620).into();
                t.accent_foreground = t.foreground;
            }
            (BasePalette::RosePine, false) => {
                // Authentic Rosé Pine Dawn (Light)
                t.canvas = rgb(0xF2E9E1).into();
                t.topbar = rgb(0xFAF4ED).into();
                t.background = rgb(0xFFFAF3).into();
                t.card = rgb(0xFAF4ED).into();
                t.muted = rgb(0xF2E9E1).into();
                t.popover = rgb(0xFFFAF3).into();
                t.border = rgb(0xDFDAD9).into();
                t.border_soft = rgb(0xF4EDE8).into();
                t.input = rgb(0xCECACD).into();
                t.foreground = rgb(0x575279).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x6A6781).into();
                t.secondary = rgb(0xF2E9E1).into();
                t.secondary_foreground = t.foreground;
                t.accent = rgb(0xF4EDE8).into();
                t.accent_foreground = t.foreground;
                t.journal = rgb(0x286983).into(); // Pine
                t.orange = rgb(0xD7827E).into(); // Rose
                if scheme == ColorSchemeId::Paper {
                    // Iris, darkened until it reads as text and under white button labels.
                    let iris: Hsla = rgb(0x736287).into();
                    t.primary = iris;
                    t.ring = iris;
                    t.primary_deep = rgb(0x6A5683).into();
                    t.header_tint = rgb(0xF4EEF7).into();
                    t.primary_soft = mix_hsla(iris, 0.08, t.background);
                    t.primary_tint = mix_hsla(iris, 0.15, t.background);
                    t.primary_line = mix_hsla(iris, 0.30, t.background);
                }
            }
            (BasePalette::RosePine, true) => {
                // Authentic Rosé Pine Main (Dark)
                t.canvas = rgb(0x191724).into();
                t.topbar = rgb(0x1F1D2E).into();
                t.background = rgb(0x1F1D2E).into();
                t.card = rgb(0x191724).into();
                t.muted = rgb(0x26233A).into();
                t.popover = rgb(0x26233A).into();
                t.border = rgb(0x403D52).into();
                t.border_soft = rgb(0x2A273F).into();
                t.input = rgb(0x524F67).into();
                t.foreground = rgb(0xE0DEF4).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x908CAA).into();
                t.secondary = rgb(0x26233A).into();
                t.secondary_foreground = t.foreground;
                t.accent = rgb(0x2A273F).into();
                t.accent_foreground = t.foreground;
                t.journal = rgb(0x9CCFD8).into(); // Foam
                t.orange = rgb(0xEBBCBA).into(); // Rose
                if scheme == ColorSchemeId::Paper {
                    let iris: Hsla = rgb(0xC4A7E7).into();
                    t.primary = iris;
                    t.ring = iris;
                    t.primary_foreground = rgb(0x191724).into();
                    t.primary_deep = rgb(0xC4A7E7).into();
                    t.header_tint = rgb(0x242038).into();
                    t.primary_soft = mix_hsla(iris, 0.10, t.background);
                    t.primary_tint = mix_hsla(iris, 0.18, t.background);
                    t.primary_line = mix_hsla(iris, 0.32, t.background);
                }
            }
            (BasePalette::Oled, false) => {
                t.canvas = rgb(0xF0F0F3).into();
                t.topbar = rgb(0xF8F8FA).into();
                t.background = rgb(0xFFFFFF).into();
                t.card = rgb(0xF9F9FB).into();
                t.muted = rgb(0xECECF0).into();
                t.popover = rgb(0xFFFFFF).into();
                t.border = rgb(0xD4D4DC).into();
                t.border_soft = rgb(0xE6E6EC).into();
                t.input = rgb(0xC2C2CC).into();
                t.foreground = rgb(0x111114).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x55555E).into();
                t.secondary = rgb(0xECECF0).into();
                t.secondary_foreground = rgb(0x2B2B33).into();
                t.accent = rgb(0xECECF0).into();
                t.accent_foreground = t.foreground;
            }
            (BasePalette::Oled, true) => {
                t.canvas = rgb(0x000000).into();
                t.topbar = rgb(0x08080A).into();
                t.background = rgb(0x0D0D0F).into();
                t.card = rgb(0x060607).into();
                t.muted = rgb(0x161619).into();
                t.popover = rgb(0x121215).into();
                t.border = rgb(0x28282E).into();
                t.border_soft = rgb(0x1C1C21).into();
                t.input = rgb(0x36363E).into();
                t.foreground = rgb(0xF4F4F6).into();
                t.popover_foreground = t.foreground;
                t.muted_foreground = rgb(0x92929D).into();
                t.secondary = rgb(0x18181C).into();
                t.secondary_foreground = rgb(0xE2E2E8).into();
                t.accent = rgb(0x18181C).into();
                t.accent_foreground = t.foreground;
            }
        }
    }

    fn apply_primary_accent(t: &mut Self, p: Hsla) {
        // The accent is also text (links, active labels), so it is darkened or lightened
        // until it reads on every surface. An accent that already does is kept as chosen.
        let p = ensure_contrast(p, &t.surfaces(), TEXT_CONTRAST);
        t.primary = p;
        t.ring = p;
        let white: Hsla = rgb(0xFFFFFF).into();
        let ink: Hsla = rgb(0x0E121C).into();
        t.primary_foreground = if contrast_ratio(white, p) >= contrast_ratio(ink, p) {
            white
        } else {
            ink
        };
        t.header_tint = mix_hsla(p, 0.04, t.background);
        t.primary_soft = mix_hsla(p, 0.08, t.background);
        t.primary_tint = mix_hsla(p, 0.15, t.background);
        t.primary_line = mix_hsla(p, 0.30, t.background);
        t.primary_deep = mix_hsla(
            p,
            if t.dark { 0.70 } else { 0.80 },
            if t.dark {
                rgb(0xFFFFFF).into()
            } else {
                rgb(0x000000).into()
            },
        );
    }

    fn apply_mode_overrides(
        t: &mut Self,
        ov: &ModeColorOverrides,
        high_contrast: bool,
        journal_color: JournalColorStyle,
    ) {
        let parse = |opt: &Option<String>| opt.as_deref().and_then(parse_hex_color);
        if let Some(c) = parse(&ov.canvas) {
            t.canvas = c;
        }
        if let Some(c) = parse(&ov.topbar) {
            t.topbar = c;
        }
        if let Some(c) = parse(&ov.background) {
            t.background = c;
        }
        if let Some(c) = parse(&ov.card) {
            t.card = c;
        }
        if let Some(c) = parse(&ov.muted) {
            t.muted = c;
        }
        if let Some(c) = parse(&ov.foreground) {
            t.foreground = c;
            t.popover_foreground = c;
            t.accent_foreground = c;
        }
        if let Some(c) = parse(&ov.muted_foreground) {
            t.muted_foreground = c;
            if journal_color == JournalColorStyle::Muted {
                t.journal = c;
            }
        }
        if let Some(c) = parse(&ov.border) {
            t.border = c;
            t.border_soft = mix_hsla(c, 0.65, t.background);
        }
        if let Some(c) = parse(&ov.orange) {
            t.orange = c;
        }
        if let Some(p) = parse(&ov.primary) {
            Self::apply_primary_accent(t, p);
            if high_contrast {
                t.primary_line = mix_hsla(t.primary, 0.55, t.background);
            }
            if journal_color == JournalColorStyle::Accent {
                t.journal = t.primary_deep;
            }
        }
        if let Some(c) = parse(&ov.header_tint) {
            t.header_tint = c;
        }
        if let Some(c) = parse(&ov.journal) {
            t.journal = c;
        }
    }

    /// Exports light and dark theme tokens plus active appearance settings as pretty-printed JSON
    /// compatible with [`CustomThemeOverrides::from_json`].
    /// Export the live resolved theme tokens as a compact JSON object for the browser extension
    /// (Google Docs right-edge tab & sidebar) so it matches Zinc Desktop's exact Light/Dark mode,
    /// surface palette, accent, journal color, corner radii, and fonts.
    pub fn to_extension_theme_json(&self) -> serde_json::Value {
        let secondary_hover = if self.dark {
            mix_hsla(self.secondary, 0.14, rgb(0xFFFFFF).into())
        } else {
            mix_hsla(self.secondary, 0.08, rgb(0x000000).into())
        };
        serde_json::json!({
            "available": true,
            "dark": self.dark,
            "canvas": hsla_to_hex(self.canvas),
            "topbar": hsla_to_hex(self.topbar),
            "card": hsla_to_hex(self.popover),
            "page": hsla_to_hex(self.card),
            "muted": hsla_to_hex(self.muted),
            "ink": hsla_to_hex(self.foreground),
            "ink2": hsla_to_hex(self.secondary_foreground),
            "ink3": hsla_to_hex(self.muted_foreground),
            "border": hsla_to_hex(self.border),
            "borderSoft": hsla_to_hex(self.border_soft),
            "input": hsla_to_hex(self.input),
            "secondary": hsla_to_hex(self.secondary),
            "secondaryHover": hsla_to_hex(secondary_hover),
            "secondaryInk": hsla_to_hex(self.secondary_foreground),
            "primary": hsla_to_hex(self.primary),
            "primaryDeep": hsla_to_hex(self.primary_deep),
            "onPrimary": hsla_to_hex(self.primary_foreground),
            "primarySoft": hsla_to_hex(self.primary_soft),
            "primaryTint": hsla_to_hex(self.primary_tint),
            "primaryLine": hsla_to_hex(self.primary_line),
            "journal": hsla_to_hex(self.journal),
            "destructive": hsla_to_hex(self.destructive),
            "errorSoft": hsla_to_hex(self.error),
            "errorInk": hsla_to_hex(self.error_foreground),
            "successInk": hsla_to_hex(self.success_foreground),
            "fontSans": self.font_sans.as_ref(),
            "fontTitle": self.font_title.as_ref(),
            "radiusSm": self.radius_sm,
            "radiusMd": self.radius_md,
            "radiusLg": self.radius_lg,
        })
    }

    pub fn export_theme_json(
        light: &ThemeTokens,
        dark: &ThemeTokens,
        name: Option<&str>,
    ) -> String {
        let mode_colors = |t: &ThemeTokens| ModeColorOverrides {
            canvas: Some(hsla_to_hex(t.canvas)),
            topbar: Some(hsla_to_hex(t.topbar)),
            background: Some(hsla_to_hex(t.background)),
            card: Some(hsla_to_hex(t.card)),
            muted: Some(hsla_to_hex(t.muted)),
            foreground: Some(hsla_to_hex(t.foreground)),
            muted_foreground: Some(hsla_to_hex(t.muted_foreground)),
            border: Some(hsla_to_hex(t.border)),
            primary: Some(hsla_to_hex(t.primary)),
            journal: Some(hsla_to_hex(t.journal)),
            header_tint: Some(hsla_to_hex(t.header_tint)),
            orange: Some(hsla_to_hex(t.orange)),
        };
        let app = &light.appearance;
        let export = CustomThemeOverrides {
            name: name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| app.custom_theme.as_ref().and_then(|ct| ct.name.clone()))
                .or_else(|| Some(format!("{} Custom", app.base_palette.label()))),
            base_palette: Some(app.base_palette),
            contrast: Some(app.contrast),
            corners: Some(app.corners),
            card_surface: Some(app.card_surface),
            section_header: Some(app.section_header),
            item_header: Some(app.item_header),
            journal_color: Some(app.journal_color),
            title_font: Some(app.title_font),
            light: mode_colors(light),
            dark: mode_colors(dark),
        };
        serde_json::to_string_pretty(&export).unwrap_or_else(|_| "{}".to_owned())
    }

    /// The height of a fixed-height control or row that holds text: `base` up to a 15 px text
    /// size, taller above it so a line is not cut.
    pub fn fixed_height(&self, base: f32) -> f32 {
        base * (self.scale / 1.2).max(1.0)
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

    /// Background fill for the item-pane top header band.
    pub fn item_header_bg(&self) -> Hsla {
        match self.appearance.item_header {
            ItemHeaderStyle::Tinted => self.header_tint,
            ItemHeaderStyle::Neutral => self.section_header_bg(),
            ItemHeaderStyle::Transparent => gpui::transparent_black(),
        }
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

    /// Inner corner radius for a child that paints a background or drop outline flush
    /// against the inside of a pane card's 1px border (`(radius_panel - 1).max(0)`).
    pub fn radius_panel_inner(&self) -> f32 {
        (self.radius_panel - crate::primitives::CARD_BORDER_WIDTH).max(0.0)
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

/// WCAG contrast that text needs against its background.
const TEXT_CONTRAST: f32 = 4.5;
/// WCAG contrast that a part of a control (a switch track, a field border) needs.
const PART_CONTRAST: f32 = 3.0;

/// WCAG contrast ratio of two opaque colours, from 1 to 21.
fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let luminance = |c: Hsla| {
        let c: gpui::Rgba = c.into();
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `color`, moved toward black or white only as far as needed to reach `min` contrast on every
/// one of `surfaces`. When no such shade exists (custom surfaces that are both very light and
/// very dark), `color` is returned as it is.
fn ensure_contrast(color: Hsla, surfaces: &[Hsla], min: f32) -> Hsla {
    let reads = |c: Hsla| surfaces.iter().all(|s| contrast_ratio(c, *s) >= min);
    if reads(color) {
        return color;
    }
    let white: Hsla = rgb(0xFFFFFF).into();
    let black: Hsla = rgb(0x000000).into();
    let first = surfaces.first().copied().unwrap_or(white);
    let end = if contrast_ratio(white, first) > contrast_ratio(black, first) {
        white
    } else {
        black
    };
    (1..=50)
        .map(|step| {
            // Whole 8-bit channels, so the shade survives a theme export as hex.
            let mixed: gpui::Rgba = mix_hsla(end, step as f32 / 50.0, color).into();
            let whole = |v: f32| (v * 255.0).round() / 255.0;
            Hsla::from(gpui::Rgba {
                r: whole(mixed.r),
                g: whole(mixed.g),
                b: whole(mixed.b),
                a: 1.0,
            })
        })
        .find(|c| reads(*c))
        .unwrap_or(color)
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

fn hsla_to_hex(color: Hsla) -> String {
    let rgba: gpui::Rgba = color.into();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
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

/// Locale-aware display label for a Zotero item type.
///
/// Zero-allocation `&'static str` in English; uses `zn_base::schema_l10n` (which ships 17
/// locales including Simplified Chinese and Arabic) in non-English locales.
pub fn localized_item_type_label(item_type: &str) -> SharedString {
    let loc = zn_i18n::active_locale();
    if loc == zn_i18n::ENGLISH_LOCALE {
        return SharedString::new_static(item_type_label(item_type));
    }
    if loc.as_str().starts_with("qps-") {
        return SharedString::from(zn_i18n::pseudolocalize(
            item_type_label(item_type),
            zn_i18n::is_rtl(),
        ));
    }
    SharedString::from(zn_base::schema_l10n::item_type_label(loc.as_str(), item_type))
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Returns `true` when `content_type` represents a saved web snapshot (HTML, XHTML, or MHTML).
#[inline]
pub fn is_web_snapshot_content_type(content_type: &str) -> bool {
    contains_ascii_ci(content_type, "html")
        || contains_ascii_ci(content_type, "mimearchive")
        || contains_ascii_ci(content_type, "multipart/related")
        || contains_ascii_ci(content_type, "message/rfc822")
}

pub fn attachment_icon(content_type: Option<&str>, link_mode: Option<&str>) -> &'static str {
    if link_mode == Some("linked_url") {
        return "link";
    }
    let ct = content_type.unwrap_or("");
    if contains_ascii_ci(ct, "pdf") {
        "file-text"
    } else if contains_ascii_ci(ct, "epub") {
        "book-open"
    } else if is_web_snapshot_content_type(ct) {
        "globe"
    } else if ct.len() >= 6 && ct.as_bytes()[..6].eq_ignore_ascii_case(b"image/") {
        "image"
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

    #[test]
    fn base_palettes_apply_exact_colors_including_rose_pine_and_preserve_paper_glass() {
        assert_eq!(BasePalette::default(), BasePalette::Paper);
        assert_eq!(BasePalette::ALL.len(), 5);
        for &palette in BasePalette::ALL {
            assert!(!palette.label().is_empty());
            let (light_bg, light_acc) = palette.swatch_hex(false);
            let (dark_bg, dark_acc) = palette.swatch_hex(true);
            assert_ne!(light_bg, dark_bg);
            assert_ne!(light_bg, light_acc);
            assert_ne!(dark_bg, dark_acc);
        }

        // Paper + Standard contrast keeps GlassTokens byte-identical to GlassTokens::build.
        for dark in [false, true] {
            assert_eq!(
                GlassTokens::for_palette(BasePalette::Paper, dark, false),
                GlassTokens::build(dark)
            );
        }

        // Authentic Rosé Pine Dawn (Light) & Rosé Pine Main (Dark)
        let rp_light = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                base_palette: BasePalette::RosePine,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(rp_light.canvas, rgb(0xF2E9E1).into());
        assert_eq!(rp_light.topbar, rgb(0xFAF4ED).into());
        assert_eq!(rp_light.background, rgb(0xFFFAF3).into());
        assert_eq!(rp_light.card, rgb(0xFAF4ED).into());
        assert_eq!(rp_light.muted, rgb(0xF2E9E1).into());
        assert_eq!(rp_light.popover, rgb(0xFFFAF3).into());
        assert_eq!(rp_light.border, rgb(0xDFDAD9).into());
        assert_eq!(rp_light.border_soft, rgb(0xF4EDE8).into());
        assert_eq!(rp_light.foreground, rgb(0x575279).into());
        assert_eq!(rp_light.muted_foreground, rgb(0x6A6781).into());
        assert_eq!(rp_light.journal, rgb(0x286983).into());
        assert_eq!(rp_light.orange, rgb(0xD7827E).into());
        assert_eq!(rp_light.primary, rgb(0x736287).into());
        assert_eq!(rp_light.primary_deep, rgb(0x6A5683).into());
        assert_eq!(rp_light.header_tint, rgb(0xF4EEF7).into());

        let rp_dark = ThemeTokens::build_with_appearance(
            ThemeMode::Dark,
            true,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                base_palette: BasePalette::RosePine,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(rp_dark.canvas, rgb(0x191724).into());
        assert_eq!(rp_dark.topbar, rgb(0x1F1D2E).into());
        assert_eq!(rp_dark.background, rgb(0x1F1D2E).into());
        assert_eq!(rp_dark.card, rgb(0x191724).into());
        assert_eq!(rp_dark.muted, rgb(0x26233A).into());
        assert_eq!(rp_dark.popover, rgb(0x26233A).into());
        assert_eq!(rp_dark.border, rgb(0x403D52).into());
        assert_eq!(rp_dark.border_soft, rgb(0x2A273F).into());
        assert_eq!(rp_dark.foreground, rgb(0xE0DEF4).into());
        assert_eq!(rp_dark.muted_foreground, rgb(0x908CAA).into());
        assert_eq!(rp_dark.journal, rgb(0x9CCFD8).into());
        assert_eq!(rp_dark.orange, rgb(0xEBBCBA).into());
        assert_eq!(rp_dark.primary, rgb(0xC4A7E7).into());
        assert_eq!(rp_dark.primary_deep, rgb(0xC4A7E7).into());
        assert_eq!(rp_dark.header_tint, rgb(0x242038).into());

        // Slate, Sepia, and OLED palettes apply their exact surfaces.
        let slate_light = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                base_palette: BasePalette::Slate,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(slate_light.canvas, rgb(0xEEF2F6).into());
        assert_eq!(slate_light.foreground, rgb(0x141B24).into());

        let sepia_dark = ThemeTokens::build_with_appearance(
            ThemeMode::Dark,
            true,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                base_palette: BasePalette::Sepia,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(sepia_dark.canvas, rgb(0x14110E).into());
        assert_eq!(sepia_dark.foreground, rgb(0xEDE6DA).into());

        let oled_dark = ThemeTokens::build_with_appearance(
            ThemeMode::Dark,
            true,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                base_palette: BasePalette::Oled,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(oled_dark.canvas, rgb(0x000000).into());
        assert_eq!(oled_dark.popover, rgb(0x121215).into());
        assert_eq!(oled_dark.foreground, rgb(0xF4F4F6).into());
    }

    #[test]
    fn contrast_corners_item_header_and_journal_color_styles_apply_cleanly() {
        // High contrast strengthens borders, glass borders, muted text, and primary_line.
        for (mode, dark) in [(ThemeMode::Light, false), (ThemeMode::Dark, true)] {
            let std_tok = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance::default(),
            );
            let high_tok = ThemeTokens::build_with_appearance(
                mode,
                dark,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    contrast: ContrastLevel::High,
                    ..ThemeAppearance::default()
                },
            );
            assert_eq!(
                high_tok.muted_foreground,
                mix_hsla(std_tok.muted_foreground, 0.28, std_tok.foreground)
            );
            assert_ne!(high_tok.border, std_tok.border);
            assert_ne!(high_tok.border_soft, std_tok.border_soft);
            assert_ne!(high_tok.primary_line, std_tok.primary_line);
            assert!(high_tok.glass.panel_border.a > std_tok.glass.panel_border.a);
            assert!(high_tok.glass.row_border.a > std_tok.glass.row_border.a);
        }

        // Corner styles map to exact radius tokens.
        for (style, expected) in [
            (CornerStyle::Rounded, (4.0, 7.0, 10.0, 14.0)),
            (CornerStyle::Subtle, (2.5, 4.0, 6.0, 8.0)),
            (CornerStyle::Sharp, (1.0, 1.5, 2.0, 2.0)),
        ] {
            let t = ThemeTokens::build_with_appearance(
                ThemeMode::Light,
                false,
                ColorSchemeId::Paper,
                "#2f6fdc",
                FontChoice::Inter,
                13.0,
                ThemeAppearance {
                    corners: style,
                    ..ThemeAppearance::default()
                },
            );
            assert_eq!(
                (t.radius_sm, t.radius_md, t.radius_lg, t.radius_panel),
                expected
            );
            assert_eq!(
                t.radius_panel_inner(),
                (expected.3 - crate::primitives::CARD_BORDER_WIDTH).max(0.0)
            );
        }

        // Item header styles.
        let tinted_hdr = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Teal,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                item_header: ItemHeaderStyle::Tinted,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(tinted_hdr.item_header_bg(), tinted_hdr.header_tint);

        let neutral_hdr = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Teal,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                item_header: ItemHeaderStyle::Neutral,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(
            neutral_hdr.item_header_bg(),
            neutral_hdr.section_header_bg()
        );

        let transparent_hdr = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Teal,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                item_header: ItemHeaderStyle::Transparent,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(transparent_hdr.item_header_bg(), gpui::transparent_black());

        // Journal color styles.
        let j_accent = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Violet,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                journal_color: JournalColorStyle::Accent,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(j_accent.journal, j_accent.primary_deep);

        let j_muted = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                journal_color: JournalColorStyle::Muted,
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(j_muted.journal, j_muted.muted_foreground);

        let j_custom = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                journal_color: JournalColorStyle::Custom,
                custom_journal: "#9b2c6f".to_owned(),
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(j_custom.journal, rgb(0x9B2C6F).into());

        let j_fallback = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                journal_color: JournalColorStyle::Custom,
                custom_journal: "not-a-color".to_owned(),
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(j_fallback.journal, rgb(0x1F7A62).into());
    }

    #[test]
    fn every_palette_mode_and_accent_keeps_text_and_switches_readable() {
        let accents: Vec<(ColorSchemeId, &str)> = ColorSchemeId::ALL
            .iter()
            .map(|&scheme| (scheme, "#2f6fdc"))
            .chain(
                ["#ffd000", "#1a237e", "#ffffff", "#000000", "#808080"]
                    .map(|hex| (ColorSchemeId::Custom, hex)),
            )
            .collect();
        let mut failures = Vec::new();
        for &base_palette in BasePalette::ALL {
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                for &(scheme, custom) in &accents {
                    for &contrast in ContrastLevel::ALL {
                        let t = ThemeTokens::build_with_appearance(
                            mode,
                            false,
                            scheme,
                            custom,
                            FontChoice::Inter,
                            13.0,
                            ThemeAppearance {
                                base_palette,
                                contrast,
                                ..ThemeAppearance::default()
                            },
                        );
                        let case = format!(
                            "{base_palette:?} {mode:?} {scheme:?} {custom} {contrast:?}"
                        );
                        let mut check = |what: &str, fg: Hsla, bg: Hsla, min: f32| {
                            let ratio = contrast_ratio(fg, bg);
                            if ratio < min {
                                failures.push(format!("{case}: {what} {ratio:.2} < {min}"));
                            }
                        };

                        for (i, surface) in t.surfaces().into_iter().enumerate() {
                            for (name, text) in [
                                ("foreground", t.foreground),
                                ("muted", t.muted_foreground),
                                ("primary", t.primary),
                            ] {
                                check(&format!("{name} on surface {i}"), text, surface, 4.5);
                            }
                        }
                        for (name, fg, bg) in [
                            ("secondary", t.secondary_foreground, t.secondary),
                            ("accent", t.accent_foreground, t.accent),
                            ("popover", t.popover_foreground, t.popover),
                            ("primary label", t.primary_foreground, t.primary),
                            ("danger label", t.destructive_foreground, t.destructive),
                            ("success", t.success_foreground, t.success),
                            ("warning", t.warning_foreground, t.warning),
                            ("error", t.error_foreground, t.error),
                            ("deep on background", t.primary_deep, t.background),
                            ("deep on soft", t.primary_deep, t.primary_soft),
                            ("deep on tint", t.primary_deep, t.primary_tint),
                            ("header text", t.foreground, t.header_tint),
                            ("header muted", t.muted_foreground, t.header_tint),
                            ("journal on background", t.journal, t.background),
                            ("journal on card", t.journal, t.card),
                        ] {
                            check(name, fg, bg, 4.5);
                        }
                        for fill in [0.10, 0.11, 0.17, 0.18] {
                            let pill = mix_hsla(t.orange, fill, t.card);
                            check("open pill", t.open_pill_fg, pill, 4.5);
                        }
                        for surface in [t.background, t.card, t.popover] {
                            for (name, text) in [
                                ("destructive", t.destructive),
                                ("error text", t.error_foreground),
                                ("warning text", t.warning_foreground),
                                ("success text", t.success_foreground),
                            ] {
                                check(name, text, surface, 4.5);
                            }
                            check("switch off track", t.switch_off, surface, 3.0);
                            check("switch on track", t.primary, surface, 3.0);
                            if contrast == ContrastLevel::High {
                                check("field border", t.input, surface, 3.0);
                            }
                        }
                        check("knob on off track", t.background, t.switch_off, 3.0);
                        check("knob on on track", t.background, t.primary, 3.0);
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} unreadable pairs:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn custom_theme_json_export_import_round_trip_and_invalid_hex_rejection() {
        let appearance = ThemeAppearance {
            base_palette: BasePalette::RosePine,
            contrast: ContrastLevel::Standard,
            corners: CornerStyle::Subtle,
            title_font: TitleFontChoice::SourceSerif4,
            card_surface: CardSurfaceStyle::Outlined,
            section_header: SectionHeaderStyle::Tinted,
            item_header: ItemHeaderStyle::Neutral,
            journal_color: JournalColorStyle::Teal,
            custom_journal: default_custom_journal(),
            custom_theme: None,
        };
        let light = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            appearance.clone(),
        );
        let dark = ThemeTokens::build_with_appearance(
            ThemeMode::Dark,
            true,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            appearance,
        );

        let exported = ThemeTokens::export_theme_json(&light, &dark, Some("Scholar Dawn"));
        let parsed = CustomThemeOverrides::from_json(&exported).expect("valid exported JSON");
        assert_eq!(parsed.name.as_deref(), Some("Scholar Dawn"));
        assert_eq!(parsed.base_palette, Some(BasePalette::RosePine));
        assert_eq!(parsed.corners, Some(CornerStyle::Subtle));
        assert_eq!(parsed.light.override_count(), 12);
        assert_eq!(parsed.dark.override_count(), 12);
        assert_eq!(parsed.override_count(), 8 + 12 + 12);

        let rebuilt_light = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                custom_theme: Some(parsed.clone()),
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(rebuilt_light.canvas, light.canvas);
        assert_eq!(rebuilt_light.primary, light.primary);
        assert_eq!(rebuilt_light.journal, light.journal);
        assert_eq!(rebuilt_light.header_tint, light.header_tint);
        assert_eq!(rebuilt_light.radius_panel, 8.0);
        assert_eq!(rebuilt_light.font_title.as_ref(), "Source Serif 4");

        let rebuilt_dark = ThemeTokens::build_with_appearance(
            ThemeMode::Dark,
            true,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                custom_theme: Some(parsed),
                ..ThemeAppearance::default()
            },
        );
        assert_eq!(rebuilt_dark.canvas, dark.canvas);
        assert_eq!(rebuilt_dark.primary, dark.primary);
        assert_eq!(rebuilt_dark.journal, dark.journal);

        // Overriding primary alone automatically recomputes derived primary_* and header_tint.
        let primary_only = CustomThemeOverrides::from_json(
            r##"{"name":"Emerald","light":{"primary":"#0f766e"}}"##,
        )
        .expect("primary-only custom theme");
        assert_eq!(primary_only.override_count(), 1);
        let derived = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            ColorSchemeId::Paper,
            "#2f6fdc",
            FontChoice::Inter,
            13.0,
            ThemeAppearance {
                custom_theme: Some(primary_only),
                ..ThemeAppearance::default()
            },
        );
        let p: Hsla = rgb(0x0F766E).into();
        assert_eq!(derived.primary, p);
        assert_eq!(derived.primary_soft, mix_hsla(p, 0.08, derived.background));
        assert_eq!(derived.header_tint, mix_hsla(p, 0.04, derived.background));

        // Invalid hex colors and invalid JSON are rejected with clear errors.
        let bad_hex =
            CustomThemeOverrides::from_json(r##"{"dark":{"canvas":"not-hex"}}"##).unwrap_err();
        assert!(
            bad_hex.contains("dark.canvas"),
            "unexpected error: {bad_hex}"
        );
        let bad_json = CustomThemeOverrides::from_json("{invalid").unwrap_err();
        assert!(
            bad_json.contains("Invalid theme JSON"),
            "unexpected error: {bad_json}"
        );
    }
}
