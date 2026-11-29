use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;

use gpui::{App, AssetSource, Hsla, Result, SharedString, Styled, Svg, px, svg};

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

    // 2. Workspace `gpui-rs/assets/icons` (self-contained) before `gpui-ui/` fallback
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        push_unique_dir(&mut dirs, gpui_rs_root.join("assets").join("icons"));
        if let Some(repo_root) = gpui_rs_root.parent() {
            push_unique_dir(
                &mut dirs,
                repo_root
                    .join("gpui-ui")
                    .join("node_modules")
                    .join("lucide-static")
                    .join("icons"),
            );
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_unique_dir(&mut dirs, cwd.join("gpui-rs").join("assets").join("icons"));
        push_unique_dir(&mut dirs, cwd.join("assets").join("icons"));
        push_unique_dir(
            &mut dirs,
            cwd.join("gpui-ui")
                .join("node_modules")
                .join("lucide-static")
                .join("icons"),
        );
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

    // 2. Workspace `gpui-rs/assets/fonts` (self-contained) before `gpui-ui/` fallback
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        push_unique_dir(&mut dirs, gpui_rs_root.join("assets").join("fonts"));
        if let Some(repo_root) = gpui_rs_root.parent() {
            push_unique_dir(
                &mut dirs,
                repo_root.join("gpui-ui").join("assets").join("fonts"),
            );
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push_unique_dir(&mut dirs, cwd.join("gpui-rs").join("assets").join("fonts"));
        push_unique_dir(&mut dirs, cwd.join("assets").join("fonts"));
        push_unique_dir(&mut dirs, cwd.join("gpui-ui").join("assets").join("fonts"));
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

/// Locate and register Zinc's bundled Google Fonts TTFs with GPUI's text system.
pub fn register_bundled_fonts(cx: &mut App) {
    #[cfg(target_arch = "wasm32")]
    {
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
    let dirs = discover_font_dirs();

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

    let mut fonts: Vec<Cow<'static, [u8]>> = Vec::new();
    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        for file in VARIABLE_FONT_FILES.iter().chain(STATIC_FONT_FILES) {
            let p = dir.join(file);
            if let Ok(bytes) = std::fs::read(&p) {
                fonts.push(Cow::Owned(bytes));
            }
        }
        if !fonts.is_empty() {
            break;
        }
    }

    if !fonts.is_empty() {
        let _ = cx.text_system().add_fonts(fonts);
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
            .position(|p| p.ends_with(PathBuf::from("gpui-ui").join("assets").join("fonts")));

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
}
