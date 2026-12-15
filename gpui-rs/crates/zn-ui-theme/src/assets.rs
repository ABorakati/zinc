use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::RwLock;

use gpui::{App, AssetSource, Hsla, Result, SharedString, Styled, Svg, px, svg};
use crate::tokens::FontChoice;

const FOLDER_PATH: &str = "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z";
const FOLDER_OPEN_PATH: &str = "m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2";

/// Loads Lucide SVGs from bundled `vendor/icons` directories (via `platform::vendor_search_roots()`)
/// with workspace dev fallbacks, and synthesizes the Quiet Paper tinted folder icons.
pub struct ZincAssets {
    icon_dirs: Vec<PathBuf>,
    cache: RwLock<HashMap<String, Vec<u8>>>,
}

fn push_unique_dir(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !dirs.iter().any(|existing| existing == &candidate) {
        dirs.push(candidate);
    }
}

fn discover_icon_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = std::env::var("ZN_ICONS_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            push_unique_dir(&mut dirs, PathBuf::from(trimmed));
        }
    }

    // 1. Standalone / bundled vendor roots first (`ZN_VENDOR_DIR`, `<exe_dir>/vendor`,
    //    macOS `../Resources/vendor`, Linux `../share/zinc/vendor`, etc.)
    for root in crate::platform::vendor_search_roots() {
        push_unique_dir(&mut dirs, root.join("icons"));
    }

    // Direct exe-adjacent fallback
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push_unique_dir(&mut dirs, parent.join("icons"));
        }
    }

    // 2. Workspace `gpui-rs/assets/icons` (self-contained)
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        push_unique_dir(&mut dirs, gpui_rs_root.join("assets").join("icons"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_unique_dir(&mut dirs, cwd.join("gpui-rs").join("assets").join("icons"));
        push_unique_dir(&mut dirs, cwd.join("assets").join("icons"));
        push_unique_dir(
            &mut dirs,
            cwd.join("node_modules").join("lucide-static").join("icons"),
        );
    }
    dirs
}

#[cfg(not(target_arch = "wasm32"))]
fn discover_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = std::env::var("ZN_FONTS_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            push_unique_dir(&mut dirs, PathBuf::from(trimmed));
        }
    }

    // 1. Standalone / bundled vendor roots first (`ZN_VENDOR_DIR`, `<exe_dir>/vendor`,
    //    macOS `../Resources/vendor`, Linux `../share/zinc/vendor`, etc.)
    for root in crate::platform::vendor_search_roots() {
        push_unique_dir(&mut dirs, root.join("fonts"));
    }

    // Direct exe-adjacent fallback
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push_unique_dir(&mut dirs, parent.join("fonts"));
        }
    }

    // 2. Workspace `gpui-rs/assets/fonts` (self-contained)
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        push_unique_dir(&mut dirs, gpui_rs_root.join("assets").join("fonts"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_unique_dir(&mut dirs, cwd.join("gpui-rs").join("assets").join("fonts"));
        push_unique_dir(&mut dirs, cwd.join("assets").join("fonts"));
    }
    dirs
}

impl ZincAssets {
    pub fn discover() -> Self {
        Self {
            icon_dirs: discover_icon_dirs(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// Create an asset source pre-populated with embedded SVG icons (ideal for `wasm32` builds).
    pub fn from_embedded(icons: HashMap<String, Vec<u8>>) -> Self {
        Self {
            icon_dirs: Vec::new(),
            cache: RwLock::new(icons),
        }
    }

    fn resolve_icon_svg(&self, name: &str) -> Option<Vec<u8>> {
        if let Ok(guard) = self.cache.read() {
            if let Some(bytes) = guard.get(name) {
                return Some(bytes.clone());
            }
        }

        let bytes = if name == "folder-filled" {
            Some(
                format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"15\" height=\"15\" viewBox=\"0 0 24 24\" fill=\"#000\" fill-opacity=\"0.16\" stroke=\"#000\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"{FOLDER_PATH}\"/></svg>"
                )
                .into_bytes(),
            )
        } else if name == "folder-open-filled" {
            Some(
                format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"15\" height=\"15\" viewBox=\"0 0 24 24\" fill=\"#000\" fill-opacity=\"0.16\" stroke=\"#000\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"{FOLDER_OPEN_PATH}\"/></svg>"
                )
                .into_bytes(),
            )
        } else {
            self.load_lucide_file(name)
                .or_else(|| self.load_lucide_file("circle-help"))
        }?;

        if let Ok(mut guard) = self.cache.write() {
            guard.insert(name.to_owned(), bytes.clone());
        }
        Some(bytes)
    }

    fn load_lucide_file(&self, name: &str) -> Option<Vec<u8>> {
        let filename = format!("{name}.svg");
        for dir in &self.icon_dirs {
            let p = dir.join(&filename);
            if let Ok(raw) = std::fs::read_to_string(&p) {
                // Rewrite `currentColor` to `#000` so GPUI's alpha-mask tinting works reliably.
                let normalized = raw.replace("currentColor", "#000");
                return Some(normalized.into_bytes());
            }
        }
        None
    }
}

impl AssetSource for ZincAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let clean = path
            .strip_prefix("icons/")
            .unwrap_or(path)
            .strip_suffix(".svg")
            .unwrap_or_else(|| path.strip_prefix("icons/").unwrap_or(path));
        Ok(self.resolve_icon_svg(clean).map(Cow::Owned))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

/// Create a tinted Lucide SVG icon element (`icons/{name}.svg`).
pub fn icon(name: &str, size_px: f32, color: Hsla) -> Svg {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size_px))
        .flex_none()
        .text_color(color)
}

/// Static faces generated from the variable fonts (plus Noto Sans Arabic and Hebrew), used everywhere.
///
/// GPUI's cosmic-text backend (Linux desktop and the browser) draws every glyph at the default
/// instance of a variable font, ignoring weight and italic requests. These small static
/// Latin-subset faces give Bold and Italic real glyphs there. The Arabic and Hebrew faces are the
/// fallback for those scripts, which none of the Latin fonts cover.
#[cfg(any(all(not(target_arch = "wasm32"), not(target_os = "windows")), test))]
const STATIC_FONT_FILES: &[&str] = &[
    "Inter-Bold.ttf",
    "Inter-Italic.ttf",
    "Inter-BoldItalic.ttf",
    "Manrope-Regular.ttf",
    "Manrope-Bold.ttf",
    "IBMPlexSans-Bold.ttf",
    "IBMPlexSans-Italic.ttf",
    "SourceSans3-Regular.ttf",
    "SourceSans3-Bold.ttf",
    "SourceSans3-Italic.ttf",
    "SourceSerif4-Bold.ttf",
    "SourceSerif4-Italic.ttf",
    "Literata-Bold.ttf",
    "Literata-Italic.ttf",
    "NotoSansArabic-Regular.ttf",
    "NotoSansArabic-Bold.ttf",
    "NotoSansHebrew-Regular.ttf",
    "NotoSansHebrew-Bold.ttf",
];

/// Variable font files bundled on non-Windows desktop targets.
#[cfg(all(not(target_arch = "wasm32"), not(target_os = "windows")))]
const VARIABLE_FONT_FILES: &[&str] = &[
    "Inter-Variable.ttf",
    "SourceSerif4-Variable.ttf",
    "SourceSerif4-Italic-Variable.ttf",
    "Manrope-Variable.ttf",
    "IBMPlexSans-Variable.ttf",
    "SourceSans3-Variable.ttf",
    "Literata-Variable.ttf",
    "Literata-Italic-Variable.ttf",
];

#[cfg(not(target_arch = "wasm32"))]
const RTL_FALLBACK_FONT_FILES: &[&str] = &[
    "NotoSansArabic-Regular.ttf",
    "NotoSansArabic-Bold.ttf",
    "NotoSansHebrew-Regular.ttf",
    "NotoSansHebrew-Bold.ttf",
];

/// Returns the bundled font filenames needed for a given UI [`FontChoice`] on desktop.
///
/// On Windows, DirectWrite natively interpolates variable weight axes, so redundant static
/// regular/bold faces are omitted when a variable font covers them (cutting disk I/O and
/// `IDWriteInMemoryFontFileLoader` private heap copies). On Linux/macOS, static bold/italic
/// faces remain included for cosmic-text weight/slant fidelity.
#[cfg(not(target_arch = "wasm32"))]
fn font_files_for_choice(choice: FontChoice) -> &'static [&'static str] {
    match choice {
        FontChoice::Inter => {
            #[cfg(target_os = "windows")]
            {
                &[
                    "Inter-Variable.ttf",
                    "Inter-Italic.ttf",
                    "Inter-BoldItalic.ttf",
                ]
            }
            #[cfg(not(target_os = "windows"))]
            {
                &[
                    "Inter-Variable.ttf",
                    "Inter-Bold.ttf",
                    "Inter-Italic.ttf",
                    "Inter-BoldItalic.ttf",
                ]
            }
        }
        FontChoice::Manrope => {
            #[cfg(target_os = "windows")]
            {
                &["Manrope-Variable.ttf"]
            }
            #[cfg(not(target_os = "windows"))]
            {
                &[
                    "Manrope-Variable.ttf",
                    "Manrope-Regular.ttf",
                    "Manrope-Bold.ttf",
                ]
            }
        }
        FontChoice::Plex => {
            #[cfg(target_os = "windows")]
            {
                &["IBMPlexSans-Variable.ttf", "IBMPlexSans-Italic.ttf"]
            }
            #[cfg(not(target_os = "windows"))]
            {
                &[
                    "IBMPlexSans-Variable.ttf",
                    "IBMPlexSans-Bold.ttf",
                    "IBMPlexSans-Italic.ttf",
                ]
            }
        }
        FontChoice::Source => {
            #[cfg(target_os = "windows")]
            {
                &["SourceSans3-Variable.ttf", "SourceSans3-Italic.ttf"]
            }
            #[cfg(not(target_os = "windows"))]
            {
                &[
                    "SourceSans3-Variable.ttf",
                    "SourceSans3-Regular.ttf",
                    "SourceSans3-Bold.ttf",
                    "SourceSans3-Italic.ttf",
                ]
            }
        }
        FontChoice::System => &[],
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn font_files_for_family(family: &str) -> &'static [&'static str] {
    match family.trim().to_ascii_lowercase().as_str() {
        "inter" => font_files_for_choice(FontChoice::Inter),
        "manrope" => font_files_for_choice(FontChoice::Manrope),
        "ibm plex sans" => font_files_for_choice(FontChoice::Plex),
        "source sans 3" => font_files_for_choice(FontChoice::Source),
        "source serif 4" => {
            #[cfg(target_os = "windows")]
            {
                &[
                    "SourceSerif4-Variable.ttf",
                    "SourceSerif4-Italic-Variable.ttf",
                ]
            }
            #[cfg(not(target_os = "windows"))]
            {
                &[
                    "SourceSerif4-Variable.ttf",
                    "SourceSerif4-Italic-Variable.ttf",
                    "SourceSerif4-Bold.ttf",
                    "SourceSerif4-Italic.ttf",
                ]
            }
        }
        "literata" => {
            #[cfg(target_os = "windows")]
            {
                &["Literata-Variable.ttf", "Literata-Italic-Variable.ttf"]
            }
            #[cfg(not(target_os = "windows"))]
            {
                &[
                    "Literata-Variable.ttf",
                    "Literata-Italic-Variable.ttf",
                    "Literata-Bold.ttf",
                    "Literata-Italic.ttf",
                ]
            }
        }
        _ => &[],
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct RegisteredFontFiles(HashSet<&'static str>);

#[cfg(not(target_arch = "wasm32"))]
impl gpui::Global for RegisteredFontFiles {}

#[cfg(not(target_arch = "wasm32"))]
fn register_desktop_font_files(cx: &mut App, files: &[&'static str]) {
    let mut pending: Vec<&'static str> = Vec::new();
    let already_loaded = cx.try_global::<RegisteredFontFiles>();
    for &file in files {
        if already_loaded.is_some_and(|g| g.0.contains(file)) || pending.contains(&file) {
            continue;
        }
        pending.push(file);
    }
    if pending.is_empty() {
        return;
    }

    let dirs = discover_font_dirs();
    let mut fonts: Vec<Cow<'static, [u8]>> = Vec::with_capacity(pending.len());
    let mut actually_loaded: Vec<&'static str> = Vec::with_capacity(pending.len());
    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        for &file in &pending {
            let p = dir.join(file);
            if let Ok(bytes) = std::fs::read(&p) {
                fonts.push(Cow::Owned(bytes));
                actually_loaded.push(file);
            }
        }
        if !fonts.is_empty() {
            break;
        }
    }

    if !fonts.is_empty() {
        let _ = cx.text_system().add_fonts(fonts);
        cx.default_global::<RegisteredFontFiles>()
            .0
            .extend(actually_loaded);
    }
}

/// Register only the bundled fonts needed for the initial desktop window (active UI font,
/// upright item-title serif `Source Serif 4`, card-title `Manrope`, and lightweight RTL
/// Arabic/Hebrew fallbacks). Secondary UI families (`IBM Plex Sans`, `Source Sans 3`) and
/// reading-only families (`Literata`, italic `Source Serif 4`) load lazily on demand.
///
/// On `wasm32`, registers the full embedded font set (identical to [`register_bundled_fonts`]).
pub fn register_initial_bundled_fonts(cx: &mut App, choice: FontChoice) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = choice;
        register_bundled_fonts(cx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut files: Vec<&'static str> = Vec::with_capacity(14);
        files.extend_from_slice(font_files_for_choice(choice));
        // Card titles use Manrope and item titles use upright Source Serif 4.
        files.extend_from_slice(font_files_for_choice(FontChoice::Manrope));
        #[cfg(target_os = "windows")]
        files.push("SourceSerif4-Variable.ttf");
        #[cfg(not(target_os = "windows"))]
        files.extend_from_slice(&["SourceSerif4-Variable.ttf", "SourceSerif4-Bold.ttf"]);
        files.extend_from_slice(RTL_FALLBACK_FONT_FILES);
        register_desktop_font_files(cx, &files);
    }
}

/// Ensure the bundled font files for `choice` are registered with GPUI's text system.
pub fn ensure_font_choice_loaded(cx: &mut App, choice: FontChoice) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        register_desktop_font_files(cx, font_files_for_choice(choice));
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (cx, choice);
    }
}

/// Ensure a bundled font family by name (e.g. `"Literata"`, `"Source Serif 4"`, `"IBM Plex Sans"`)
/// is registered with GPUI's text system.
pub fn ensure_font_family_loaded(cx: &mut App, family: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let files = font_files_for_family(family);
        if !files.is_empty() {
            register_desktop_font_files(cx, files);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (cx, family);
    }
}

/// Locate and register all of Zinc's bundled Google Fonts TTFs with GPUI's text system.
/// Safe to call multiple times: already-registered files are skipped on desktop and wasm.
pub fn register_bundled_fonts(cx: &mut App) {
    #[cfg(target_arch = "wasm32")]
    {
        static WASM_FONTS_REGISTERED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if WASM_FONTS_REGISTERED.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        macro_rules! font {
            ($name:literal) => {
                Cow::Borrowed(include_bytes!(concat!("../../../assets/fonts/", $name)) as &'static [u8])
            };
        }
        // The Manrope and Source Sans 3 variable files default to ExtraLight, which is all the
        // browser can draw, so those two families use their static faces instead.
        // Keep the static list in step with `STATIC_FONT_FILES`.
        let _ = cx.text_system().add_fonts(vec![
            font!("Inter-Variable.ttf"),
            font!("SourceSerif4-Variable.ttf"),
            font!("Literata-Variable.ttf"),
            font!("IBMPlexSans-Variable.ttf"),
            font!("Inter-Bold.ttf"),
            font!("Inter-Italic.ttf"),
            font!("Inter-BoldItalic.ttf"),
            font!("Manrope-Regular.ttf"),
            font!("Manrope-Bold.ttf"),
            font!("IBMPlexSans-Bold.ttf"),
            font!("IBMPlexSans-Italic.ttf"),
            font!("SourceSans3-Regular.ttf"),
            font!("SourceSans3-Bold.ttf"),
            font!("SourceSans3-Italic.ttf"),
            font!("SourceSerif4-Bold.ttf"),
            font!("SourceSerif4-Italic.ttf"),
            font!("Literata-Bold.ttf"),
            font!("Literata-Italic.ttf"),
            font!("NotoSansArabic-Regular.ttf"),
            font!("NotoSansArabic-Bold.ttf"),
            font!("NotoSansHebrew-Regular.ttf"),
            font!("NotoSansHebrew-Bold.ttf"),
        ]);
        return;
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        #[cfg(target_os = "windows")]
        {
            let mut files: Vec<&'static str> = Vec::with_capacity(18);
            for choice in FontChoice::ALL {
                files.extend_from_slice(font_files_for_choice(*choice));
            }
            files.extend_from_slice(font_files_for_family("Source Serif 4"));
            files.extend_from_slice(font_files_for_family("Literata"));
            files.extend_from_slice(RTL_FALLBACK_FONT_FILES);
            register_desktop_font_files(cx, &files);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let all: Vec<&'static str> = VARIABLE_FONT_FILES
                .iter()
                .chain(STATIC_FONT_FILES)
                .copied()
                .collect();
            register_desktop_font_files(cx, &all);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_discovery_checks_vendor_roots_before_node_modules() {
        let dirs = discover_icon_dirs();
        let vendor_idx = dirs
            .iter()
            .position(|p| p.ends_with(PathBuf::from("vendor").join("icons")));
        let node_modules_idx = dirs
            .iter()
            .position(|p| p.components().any(|c| c.as_os_str() == "node_modules"));

        assert!(
            vendor_idx.is_some(),
            "expected at least one vendor/icons candidate in {dirs:?}"
        );
        if let (Some(v), Some(nm)) = (vendor_idx, node_modules_idx) {
            assert!(
                v < nm,
                "vendor/icons (index {v}) must precede node_modules fallback (index {nm})"
            );
        }
    }

    #[test]
    fn font_discovery_checks_vendor_roots_before_workspace_assets() {
        let dirs = discover_font_dirs();
        let vendor_idx = dirs
            .iter()
            .position(|p| p.ends_with(PathBuf::from("vendor").join("fonts")));
        let workspace_assets_idx = dirs
            .iter()
            .position(|p| p.ends_with(PathBuf::from("gpui-rs").join("assets").join("fonts")));

        assert!(
            vendor_idx.is_some(),
            "expected at least one vendor/fonts candidate in {dirs:?}"
        );
        if let (Some(v), Some(ws)) = (vendor_idx, workspace_assets_idx) {
            assert!(
                v < ws,
                "vendor/fonts (index {v}) must precede workspace assets/fonts (index {ws})"
            );
        }
    }

    #[test]
    fn bundled_static_fonts_exist_and_are_valid_ttf() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        for name in STATIC_FONT_FILES {
            let bytes = std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(&bytes[..4], &[0, 1, 0, 0], "{name} is not a TrueType font");
        }
    }

    #[test]
    fn wasm_embedding_covers_every_static_font() {
        let src = include_str!("assets.rs");
        for name in STATIC_FONT_FILES {
            assert!(
                src.contains(&format!("font!(\"{name}\")")),
                "{name} is not embedded for wasm32"
            );
        }
    }

    #[test]
    fn lazy_font_file_lists_exist_and_defer_secondary_families() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        for choice in FontChoice::ALL {
            for &name in font_files_for_choice(*choice) {
                assert!(dir.join(name).is_file(), "missing font {name} for {choice:?}");
            }
        }
        for family in ["Inter", "Manrope", "IBM Plex Sans", "Source Sans 3", "Source Serif 4", "Literata"] {
            let files = font_files_for_family(family);
            assert!(!files.is_empty(), "expected files for {family}");
            for &name in files {
                assert!(dir.join(name).is_file(), "missing font {name} for {family}");
            }
        }
        // Inter startup set should not pull in Literata, IBM Plex Sans, or Source Sans 3.
        let inter = font_files_for_choice(FontChoice::Inter);
        assert!(inter.iter().all(|f| f.starts_with("Inter-")));
    }

    #[test]
    fn literata_variable_fonts_are_discoverable() {
        let files = font_files_for_family("Literata");
        assert!(
            files.contains(&"Literata-Variable.ttf"),
            "expected Literata-Variable.ttf in {files:?}"
        );
        assert!(
            files.contains(&"Literata-Italic-Variable.ttf"),
            "expected Literata-Italic-Variable.ttf in {files:?}"
        );

        let dirs = discover_font_dirs();
        for name in ["Literata-Variable.ttf", "Literata-Italic-Variable.ttf"] {
            let found = dirs
                .iter()
                .map(|d| d.join(name))
                .find(|p| p.is_file())
                .unwrap_or_else(|| panic!("{name} not discoverable in {dirs:?}"));
            let bytes = std::fs::read(&found)
                .unwrap_or_else(|e| panic!("failed reading {}: {e}", found.display()));
            assert_eq!(&bytes[..4], &[0, 1, 0, 0], "{name} is not a TrueType font");
        }
    }
}
