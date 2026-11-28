use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;

use gpui::{App, AssetSource, Hsla, Result, SharedString, Styled, Svg, px, svg};

const FOLDER_PATH: &str = "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z";
const FOLDER_OPEN_PATH: &str = "m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2";

/// Loads Lucide SVGs from `gpui-ui/node_modules/lucide-static/icons` (or adjacent `vendor/icons`)
/// and synthesizes the Quiet Paper tinted folder icons.
pub struct ZincAssets {
    icon_dirs: Vec<PathBuf>,
    cache: RwLock<HashMap<String, Vec<u8>>>,
}

impl ZincAssets {
    pub fn discover() -> Self {
        let mut dirs = Vec::new();
        if let Ok(env_dir) = std::env::var("ZN_ICONS_DIR") {
            dirs.push(PathBuf::from(env_dir));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                dirs.push(parent.join("vendor").join("icons"));
                dirs.push(parent.join("icons"));
            }
        }
        // Workspace development fallback paths
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if let Some(repo_root) = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            dirs.push(
                repo_root
                    .join("gpui-ui")
                    .join("node_modules")
                    .join("lucide-static")
                    .join("icons"),
            );
            dirs.push(repo_root.join("gpui-ui").join("out").join("package-aot").join("zotero-next-gpui").join("vendor").join("icons"));
        }
        if let Ok(cwd) = std::env::current_dir() {
            dirs.push(cwd.join("gpui-ui").join("node_modules").join("lucide-static").join("icons"));
            dirs.push(cwd.join("node_modules").join("lucide-static").join("icons"));
        }
        Self {
            icon_dirs: dirs,
            cache: RwLock::new(HashMap::new()),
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

/// Locate and register Zinc's bundled Google Fonts variable TTFs with GPUI's text system.
pub fn register_bundled_fonts(cx: &mut App) {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = std::env::var("ZN_FONTS_DIR") {
        dirs.push(PathBuf::from(env_dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("vendor").join("fonts"));
            dirs.push(parent.join("fonts"));
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
    {
        dirs.push(repo_root.join("gpui-ui").join("assets").join("fonts"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("gpui-ui").join("assets").join("fonts"));
    }

    const FONT_FILES: &[&str] = &[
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
        for file in FONT_FILES {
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
