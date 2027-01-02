//! Discovery, catalogue, custom installer, and loading of the optional `zinc-citeproc-worker`
//! binary, CSL styles, and CSL locales.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::env;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::subtitles::Subtitles;

/// Zotero Style Repository index URL (~10,000 CSL styles).
pub const ZOTERO_STYLES_INDEX_URL: &str = "https://www.zotero.org/styles-files/styles.json";

/// Base URL for downloading an individual `.csl` file from the Zotero Style Repository.
pub const ZOTERO_STYLE_DOWNLOAD_BASE: &str = "https://www.zotero.org/styles/";

/// Cached Zotero Style Repository index lifetime (24 hours).
#[cfg(not(target_arch = "wasm32"))]
const REPO_INDEX_TTL_SECS: u64 = 24 * 60 * 60;

/// Public metadata for an entry in the Zotero Style Repository (~10,000 CSL styles).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStyleEntry {
    pub id: String,
    pub title: String,
    pub format: String,
    pub fields: Vec<String>,
    pub updated: Option<String>,
    pub installed: bool,
}

impl RepoStyleEntry {
    /// Human-readable citation format label for UI badges.
    pub fn format_label(&self) -> &'static str {
        match self.format.as_str() {
            "numeric" => "Numeric",
            "note" => "Note",
            "author" => "Author",
            "label" => "Label",
            _ => "Author-Date",
        }
    }
}

/// Public metadata for an entry in the CSL style catalogue (built-in or user-installed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleCatalogEntry {
    pub id: String,
    pub title: String,
    /// Canonical CSL citation format category: `"author-date"`, `"numeric"`, or `"note"`.
    pub category: String,
    pub default_locale: String,
    /// True when loaded from a user styles directory (e.g. `%APPDATA%/zotero-next-gpui/styles/`).
    pub is_custom: bool,
    /// Disk path if backed by a `.csl` file on disk.
    pub path: Option<PathBuf>,
}

/// Backward-compatible alias for `StyleCatalogEntry`.
pub type StyleInfo = StyleCatalogEntry;

impl StyleCatalogEntry {
    /// Human-readable category label for UI badges (`"Author-Date"`, `"Numeric"`, `"Note"`).
    pub fn category_label(&self) -> &'static str {
        match self.category.as_str() {
            "numeric" => "Numeric",
            "note" => "Note",
            _ => "Author-Date",
        }
    }
}

/// User-supplied vendor directory inside Zinc's data folder (`<data_dir>/vendor`).
///
/// Users can optionally install `zinc-citeproc-worker` here (or in `<exe_dir>/vendor/`, or point
/// `ZN_CITEPROC_WORKER` to it) to enable the optional `citeproc-js` citation engine without
/// modifying the installed application bundle.
pub fn user_vendor_dir() -> PathBuf {
    app_data_dir().join("vendor")
}

/// Human-readable guidance shown when the optional `citeproc-js` runtime is requested but
/// `zinc-citeproc-worker` is not installed.
pub fn citeproc_js_install_hint() -> String {
    let worker = crate::citeproc_install::CITEPROC_WORKER_FILENAME;
    let user_path = user_vendor_dir().join(worker);
    format!(
        "Optional citeproc-js runtime not found (Zinc uses built-in citeproc-rs by default). \
         Download it automatically in Settings > Cite > Formatting mode, place {worker} at {} \
         (or <exe_dir>/vendor/{worker}), or set ZN_CITEPROC_WORKER.",
        user_path.display()
    )
}

/// Platform data directory for Zinc GPUI (parent of optional user-supplied `vendor/`).
/// `ZN_DATA_DIR` (set and not blank) wins on every platform and is used as-is.
fn app_data_dir() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(dir) = zn_base::util::platform_dirs::data_dir_override() {
            return dir;
        }
        let base = zn_base::util::platform_dirs::data_dir(
            &zn_base::util::platform_dirs::DirInput::default(),
        );
        if !base.is_empty() {
            return PathBuf::from(base).join("zotero-next-gpui");
        }
    }
    app_config_dir()
}

/// Discover optional `zinc-citeproc-worker` on disk.
///
/// Search order:
/// 1. `ZN_CITEPROC_WORKER` (then `ZN_CITEPROC_JS`) environment variable (`off` / `none` / `0` /
///    `false` explicitly disables discovery; `wsl:<linux-path>` is accepted on Windows)
/// 2. User-supplied vendor directories in Zinc's data and config directories (never the library
///    folder, which may be shared or synced):
///    - `<base>/vendor/<worker>` and `<base>/vendor/citeproc/<worker>`
/// 3. Packaged app/install vendor directories relative to the executable:
///    - `<exe_dir>/../Resources/vendor/` (macOS `.app` bundle)
///    - `<exe_dir>/../share/zinc/vendor/` (Linux install prefix)
///    - `<exe_dir>/vendor/` and `<exe_dir>/` (Windows / portable bundle)
/// 4. Debug builds only: the development checkout `gpui-rs/assets/vendor/citeproc/<worker>` (via
///    CWD ancestors and `CARGO_MANIFEST_DIR`), so a release build never runs a program that
///    happens to lie in the folder it was started from
#[cfg(not(target_arch = "wasm32"))]
pub fn discover_citeproc_js() -> Option<PathBuf> {
    let env_override = env::var("ZN_CITEPROC_WORKER")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            env::var("ZN_CITEPROC_JS")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    let mut user_bases = Vec::new();
    if let Some(override_dir) = zn_base::util::platform_dirs::data_dir_override() {
        user_bases.push(override_dir.clone());
        user_bases.push(override_dir.join("zotero-next-gpui"));
        user_bases.push(override_dir.join("zinc"));
    }
    let data_base = zn_base::util::platform_dirs::data_dir(
        &zn_base::util::platform_dirs::DirInput::default(),
    );
    if !data_base.is_empty() {
        let base = PathBuf::from(&data_base);
        user_bases.push(base.join("zotero-next-gpui"));
        user_bases.push(base.join("zinc"));
    }
    user_bases.push(app_config_dir());
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let (cwd, manifest_rel) = if cfg!(debug_assertions) {
        let manifest_rel = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/vendor/citeproc")
            .join(crate::citeproc_install::CITEPROC_WORKER_FILENAME);
        (env::current_dir().ok(), Some(manifest_rel))
    } else {
        (None, None)
    };
    discover_citeproc_js_with(
        env_override.as_deref(),
        &user_bases,
        exe_dir.as_deref(),
        cwd.as_deref(),
        manifest_rel.as_deref(),
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_wsl_worker_spec(raw: &str) -> bool {
    cfg!(windows) && raw.starts_with("wsl:") && raw.len() > 4
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn discover_citeproc_js_with(
    env_override: Option<&str>,
    user_bases: &[PathBuf],
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
    manifest_rel: Option<&Path>,
) -> Option<PathBuf> {
    let worker = crate::citeproc_install::CITEPROC_WORKER_FILENAME;
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "off" | "none" | "false"
        ) {
            return None;
        }
        if is_wsl_worker_spec(trimmed) {
            return Some(PathBuf::from(trimmed));
        }
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for base in user_bases {
        for rel in [
            format!("vendor/{worker}"),
            format!("vendor/citeproc/{worker}"),
        ] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(exe_dir) = exe_dir {
        for prefix in [
            "../Resources/vendor",
            "../Resources/vendor/citeproc",
            "../share/zinc/vendor",
            "../share/zinc/vendor/citeproc",
            "../share/zinc-gpui/vendor",
            "../share/zinc-gpui/vendor/citeproc",
            "../lib/zinc-gpui/vendor",
            "../lib/zinc-gpui/vendor/citeproc",
            "../lib/zinc/vendor",
            "../lib/zinc/vendor/citeproc",
            "../lib/Zinc/vendor",
            "../lib/Zinc/vendor/citeproc",
            "vendor",
            "vendor/citeproc",
            ".",
        ] {
            let candidate = exe_dir.join(prefix).join(worker);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(cwd) = cwd {
        for ancestor in cwd.ancestors().take(6) {
            let candidate = ancestor
                .join("gpui-rs/assets/vendor/citeproc")
                .join(worker);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(manifest_rel) = manifest_rel {
        if manifest_rel.is_file() {
            return Some(manifest_rel.to_path_buf());
        }
    }

    None
}

/// Platform configuration directory for Zinc GPUI (parent of `styles/`). `ZN_CONFIG_DIR` (set and
/// not blank) wins on every platform and is used as-is.
fn app_config_dir() -> PathBuf {
    if let Some(dir) = zn_base::util::platform_dirs::config_dir_override() {
        return dir;
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("zotero-next-gpui");
            }
        }
        if let Ok(profile) = env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AppData")
                    .join("Roaming")
                    .join("zotero-next-gpui");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("Library")
                    .join("Application Support")
                    .join("zotero-next-gpui");
            }
        }
    }
    #[cfg(all(
        not(target_os = "windows"),
        not(target_os = "macos"),
        not(target_arch = "wasm32")
    ))]
    {
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("zotero-next-gpui");
            }
        }
        if let Ok(home) = env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".config")
                    .join("zotero-next-gpui");
            }
        }
    }
    PathBuf::from("zotero-next-gpui")
}

/// Cache path for the Zotero Style Repository index (`<app_config_dir>/styles-index.json`).
pub fn styles_index_cache_path() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(custom) = env::var("ZN_STYLES_INDEX_PATH") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    app_config_dir().join("styles-index.json")
}

/// Default directory where user-installed custom `.csl` files are stored.
///
/// Respects `ZN_STYLES_DIR` when set; otherwise:
/// - Windows: `%APPDATA%\zotero-next-gpui\styles`
/// - macOS: `~/Library/Application Support/zotero-next-gpui/styles`
/// - Linux/other: `$XDG_CONFIG_HOME/zotero-next-gpui/styles` or `~/.config/zotero-next-gpui/styles`
pub fn user_styles_dir() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(custom) = env::var("ZN_STYLES_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    app_config_dir().join("styles")
}

/// `<library folder>/styles`, where the connector and Word installed styles before the app kept its
/// own folder. The app sets it when a library opens; the style lookup reads it as a user folder.
#[cfg(not(target_arch = "wasm32"))]
static LIBRARY_STYLES_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Name the `styles` folder inside the open library's folder (`None` for a library without one).
#[cfg(not(target_arch = "wasm32"))]
pub fn set_library_styles_dir(dir: Option<PathBuf>) {
    if let Ok(mut slot) = LIBRARY_STYLES_DIR.lock() {
        *slot = dir;
    }
}

/// The `styles` folder inside the open library's folder, if the app named one.
#[cfg(not(target_arch = "wasm32"))]
pub fn library_styles_dir() -> Option<PathBuf> {
    LIBRARY_STYLES_DIR.lock().ok().and_then(|slot| slot.clone())
}

fn is_valid_repo_style_id(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if trimmed.contains("..") || trimmed.starts_with('.') || trimmed.starts_with('-') {
        return false;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_installed_style_ids() -> HashSet<String> {
    let mut ids = HashSet::new();
    for spec in BUILTIN_CATALOG {
        ids.insert(spec.id.to_ascii_lowercase());
    }
    for (dir, _) in candidate_style_dirs() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if let Some(stem) = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.strip_suffix(".csl"))
                    {
                        ids.insert(stem.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    ids
}

/// Parse the Zotero Style Repository `styles.json` payload into sorted `RepoStyleEntry` records.
///
/// Independent styles are ordered before dependent journal styles, then alphabetically by title.
pub fn parse_zotero_styles_index(
    json_str: &str,
    installed_ids: &HashSet<String>,
) -> std::result::Result<Vec<RepoStyleEntry>, String> {
    let root: Value = serde_json::from_str(json_str)
        .map_err(|e| format!("Failed to parse Zotero styles index JSON: {e}"))?;
    let Some(items) = root.as_array() else {
        return Err("Invalid Zotero styles index: expected a JSON array".to_owned());
    };

    let mut parsed: Vec<(bool, RepoStyleEntry)> = Vec::with_capacity(items.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(items.len());

    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let raw_id = obj
            .get("name")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !is_valid_repo_style_id(raw_id) {
            continue;
        }
        let id = raw_id.to_ascii_lowercase();
        if !seen.insert(id.clone()) {
            continue;
        }
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(raw_id)
            .to_owned();

        let categories = obj.get("categories").and_then(Value::as_object);
        let format = categories
            .and_then(|c| c.get("format"))
            .or_else(|| obj.get("format"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "author-date".to_owned());

        let fields = categories
            .and_then(|c| c.get("fields"))
            .or_else(|| obj.get("fields"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let updated = obj.get("updated").and_then(|v| match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });

        let dependent = match obj.get("dependent") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
            _ => false,
        };

        let installed = installed_ids.contains(&id);

        parsed.push((
            dependent,
            RepoStyleEntry {
                id,
                title,
                format,
                fields,
                updated,
                installed,
            },
        ));
    }

    parsed.sort_by(|(dep_a, a), (dep_b, b)| {
        dep_a.cmp(dep_b).then_with(|| {
            a.title
                .to_ascii_lowercase()
                .cmp(&b.title.to_ascii_lowercase())
        })
    });

    Ok(parsed.into_iter().map(|(_, entry)| entry).collect())
}

#[cfg(not(target_arch = "wasm32"))]
fn build_http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent("Zinc/0.1 (CSL Style Repository Client)")
        .build();
    ureq::Agent::new_with_config(config)
}

#[cfg(not(target_arch = "wasm32"))]
fn cache_is_fresh(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(age) = SystemTime::now().duration_since(modified) else {
        return false;
    };
    age < Duration::from_secs(REPO_INDEX_TTL_SECS)
}

/// Fetch or load the cached Zotero Style Repository index (~10,000 styles).
///
/// The raw JSON index is cached at `<app_config_dir>/styles-index.json` for 24 hours.
/// When `force_refresh` is `false` and a fresh cache exists, no network request is made.
/// If a network fetch fails while a stale cache is available on disk, falls back to the cache.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_or_load_repo_index(
    force_refresh: bool,
) -> std::result::Result<Vec<RepoStyleEntry>, String> {
    let cache_path = styles_index_cache_path();
    let installed_ids = collect_installed_style_ids();

    if !force_refresh && cache_path.is_file() && cache_is_fresh(&cache_path) {
        if let Ok(cached_json) = fs::read_to_string(&cache_path) {
            if let Ok(entries) = parse_zotero_styles_index(&cached_json, &installed_ids) {
                if !entries.is_empty() {
                    return Ok(entries);
                }
            }
        }
    }

    let agent = build_http_agent();
    let fetch_res = agent
        .get(ZOTERO_STYLES_INDEX_URL)
        .call()
        .map_err(|e| format!("Could not reach the Zotero Style Repository: {e}"))
        .and_then(|mut resp| {
            resp.body_mut()
                .read_to_string()
                .map_err(|e| format!("Failed to read Zotero styles index response: {e}"))
        });

    match fetch_res {
        Ok(body) => {
            let entries = parse_zotero_styles_index(&body, &installed_ids)?;
            if let Some(parent) = cache_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&cache_path, &body);
            Ok(entries)
        }
        Err(net_err) => {
            // Fall back to a stale on-disk cache if available so offline searches still work.
            if cache_path.is_file() {
                if let Ok(cached_json) = fs::read_to_string(&cache_path) {
                    if let Ok(entries) = parse_zotero_styles_index(&cached_json, &installed_ids) {
                        if !entries.is_empty() {
                            return Ok(entries);
                        }
                    }
                }
            }
            Err(net_err)
        }
    }
}

/// On `wasm32`, remote Zotero Style Repository fetching is unavailable; return the bundled style
/// catalogue as installed `RepoStyleEntry` records.
#[cfg(target_arch = "wasm32")]
pub fn fetch_or_load_repo_index(
    _force_refresh: bool,
) -> std::result::Result<Vec<RepoStyleEntry>, String> {
    Ok(BUILTIN_CATALOG
        .iter()
        .map(|spec| {
            let xml = bundled_style_xml(spec.file);
            RepoStyleEntry {
                id: spec.id.to_owned(),
                title: xml
                    .and_then(extract_style_title)
                    .unwrap_or_else(|| spec.id.to_owned()),
                format: xml
                    .and_then(extract_style_category_explicit)
                    .unwrap_or_else(|| spec.category.to_owned()),
                fields: spec
                    .keywords
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
                updated: None,
                installed: true,
            }
        })
        .collect())
}

/// Filter and rank entries from the Zotero Style Repository index by search text and optional
/// citation format (`"author-date"`, `"numeric"`, `"note"`, `"author"`, `"label"`, or `"all"`).
pub fn search_repo_styles(
    entries: &[RepoStyleEntry],
    query: &str,
    format: Option<&str>,
    limit: usize,
) -> Vec<RepoStyleEntry> {
    if limit == 0 {
        return Vec::new();
    }

    let trimmed_query = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = trimmed_query
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .collect();

    let normalized_fmt = format
        .map(|f| f.trim().to_ascii_lowercase())
        .filter(|f| !f.is_empty() && f != "all");

    let mut ranked: Vec<(u8, usize, &RepoStyleEntry)> = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        if let Some(ref fmt) = normalized_fmt {
            if entry.format != *fmt {
                continue;
            }
        }
        if tokens.is_empty() {
            ranked.push((3, idx, entry));
            continue;
        }

        let id_l = entry.id.to_ascii_lowercase();
        let title_l = entry.title.to_ascii_lowercase();
        let fmt_l = entry.format.to_ascii_lowercase();

        let all_match = tokens.iter().all(|tok| {
            id_l.contains(tok)
                || title_l.contains(tok)
                || fmt_l.contains(tok)
                || entry
                    .fields
                    .iter()
                    .any(|f| f.to_ascii_lowercase().contains(tok))
        });
        if !all_match {
            continue;
        }

        let rank = if id_l == trimmed_query || title_l == trimmed_query {
            0
        } else if title_l.starts_with(&trimmed_query) || id_l.starts_with(&trimmed_query) {
            1
        } else if title_l.contains(&trimmed_query) || id_l.contains(&trimmed_query) {
            2
        } else {
            3
        };
        ranked.push((rank, idx, entry));
    }

    if !tokens.is_empty() {
        ranked.sort_by_key(|&(rank, idx, _)| (rank, idx));
    }

    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, entry)| entry.clone())
        .collect()
}

/// Validate raw CSL XML and install it into `target_dir`, returning its `StyleCatalogEntry`.
#[cfg(not(target_arch = "wasm32"))]
pub fn install_csl_xml_to_dir(
    id_hint: &str,
    xml: &str,
    target_dir: &Path,
) -> std::result::Result<StyleCatalogEntry, String> {
    validate_csl_xml(xml)?;

    let extracted_id = extract_style_id(xml);
    let raw_id = if is_valid_repo_style_id(id_hint) {
        id_hint.trim()
    } else {
        extracted_id
            .as_deref()
            .and_then(|uri| uri.rsplit('/').find(|seg| !seg.trim().is_empty()))
            .unwrap_or("custom-style")
    };
    let slug = sanitize_style_slug(raw_id);
    if slug.is_empty() {
        return Err("Could not derive a valid style identifier from the .csl XML".to_owned());
    }

    let title = extract_style_title(xml).unwrap_or_else(|| slug.clone());
    let category = extract_style_category(xml);
    let default_locale = extract_default_locale(xml).unwrap_or_else(|| "en-US".to_owned());

    fs::create_dir_all(target_dir).map_err(|e| {
        format!(
            "Failed to create styles directory '{}': {e}",
            target_dir.display()
        )
    })?;

    let dest = target_dir.join(format!("{slug}.csl"));
    fs::write(&dest, xml)
        .map_err(|e| format!("Failed to write CSL style to '{}': {e}", dest.display()))?;

    Ok(StyleCatalogEntry {
        id: slug,
        title,
        category,
        default_locale,
        is_custom: true,
        path: Some(dest),
    })
}

/// Validate raw CSL XML. Installing custom styles to disk is unavailable on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn install_csl_xml_to_dir(
    _id_hint: &str,
    xml: &str,
    _target_dir: &Path,
) -> std::result::Result<StyleCatalogEntry, String> {
    validate_csl_xml(xml)?;
    Err("Installing custom CSL styles to disk is not supported in WebAssembly".to_owned())
}

/// How long a downloaded `.csl` file is kept in memory for the style preview and a following
/// install. Past this, the next request downloads it again.
#[cfg(not(target_arch = "wasm32"))]
const REPO_STYLE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// Estimated number of downloaded `.csl` files kept in memory at once.
#[cfg(not(target_arch = "wasm32"))]
const REPO_STYLE_CACHE_ESTIMATED_ITEMS: usize = 64;

/// Maximum byte weight of downloaded `.csl` files kept in memory (4 MiB).
#[cfg(not(target_arch = "wasm32"))]
const REPO_STYLE_CACHE_MAX_BYTES: u64 = 4 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct CachedRepoStyle {
    fetched_at: std::time::Instant,
    xml: String,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
struct RepoStyleWeighter;

#[cfg(not(target_arch = "wasm32"))]
impl quick_cache::Weighter<String, CachedRepoStyle> for RepoStyleWeighter {
    fn weight(&self, key: &String, val: &CachedRepoStyle) -> u64 {
        key.len().saturating_add(val.xml.len()).max(1) as u64
    }
}

#[cfg(not(target_arch = "wasm32"))]
type RepoStyleCache = quick_cache::sync::Cache<String, CachedRepoStyle, RepoStyleWeighter>;

/// Byte-bounded S3-FIFO cache of downloaded repository `.csl` XML payloads with singleflight
/// deduplication across concurrent preview and install requests.
#[cfg(not(target_arch = "wasm32"))]
static REPO_STYLE_CACHE: std::sync::LazyLock<RepoStyleCache> = std::sync::LazyLock::new(|| {
    quick_cache::sync::Cache::with_weighter(
        REPO_STYLE_CACHE_ESTIMATED_ITEMS,
        REPO_STYLE_CACHE_MAX_BYTES,
        RepoStyleWeighter,
    )
});

#[cfg(not(target_arch = "wasm32"))]
fn repo_style_xml_in_cache<F>(
    cache: &RepoStyleCache,
    ttl: Duration,
    id: &str,
    download: F,
) -> std::result::Result<String, String>
where
    F: FnOnce() -> std::result::Result<String, String>,
{
    let key = id.to_ascii_lowercase();
    if let Some(entry) = cache.get(key.as_str()) {
        if entry.fetched_at.elapsed() < ttl {
            return Ok(entry.xml);
        }
        cache.remove_if(key.as_str(), |v| v.fetched_at.elapsed() >= ttl);
    }
    let entry = cache.get_or_insert_with(
        key.as_str(),
        || -> std::result::Result<CachedRepoStyle, String> {
            let xml = download()?;
            validate_csl_xml(&xml)?;
            Ok(CachedRepoStyle {
                fetched_at: std::time::Instant::now(),
                xml,
            })
        },
    )?;
    Ok(entry.xml)
}

/// The CSL XML of repository style `id`: from the in-memory cache when it was downloaded a
/// moment ago (by a preview), else downloaded from zotero.org and cached.
#[cfg(not(target_arch = "wasm32"))]
fn repo_style_xml(agent: &ureq::Agent, id: &str) -> std::result::Result<String, String> {
    repo_style_xml_in_cache(&REPO_STYLE_CACHE, REPO_STYLE_CACHE_TTL, id, || {
        let url = format!("{ZOTERO_STYLE_DOWNLOAD_BASE}{id}");
        let mut resp = agent
            .get(&url)
            .call()
            .map_err(|e| format!("Could not download style '{id}' from zotero.org: {e}"))?;
        resp.body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed to read style '{id}' response: {e}"))
    })
}

/// CSL XML that can format a citation, for previewing repository style `id` without installing
/// it. `fetch` gets the CSL of a style id (the real one downloads it, see
/// [`fetch_repo_style_for_preview`]).
///
/// An independent style gives its own XML. A dependent style whose parent is installed or
/// bundled also gives its own XML (the engines find the parent). When the parent is neither,
/// the parent's XML is fetched too and returned instead, as installing would do.
pub fn resolve_repo_preview_xml(
    id: &str,
    fetch: &dyn Fn(&str) -> std::result::Result<String, String>,
) -> std::result::Result<String, String> {
    let trimmed = id.trim().strip_suffix(".csl").unwrap_or(id.trim());
    if !is_valid_repo_style_id(trimmed) {
        return Err(format!("Invalid citation style identifier: '{id}'"));
    }
    let xml = fetch(trimmed)?;
    validate_csl_xml(&xml)?;
    if xml.contains("<citation") {
        return Ok(xml);
    }
    let Some(parent_id) = extract_independent_parent(&xml) else {
        return Ok(xml);
    };
    if parent_id == sanitize_style_slug(trimmed) {
        return Ok(xml);
    }
    if crate::resolve_style_xml(&parent_id).is_some() {
        return Ok(xml);
    }
    let parent_xml = fetch(&parent_id).map_err(|e| {
        format!("Could not download the style '{parent_id}' that '{trimmed}' is based on: {e}")
    })?;
    validate_csl_xml(&parent_xml)?;
    Ok(parent_xml)
}

/// Download repository style `id` (and its parent when it has one that is not installed) and
/// return CSL XML that formats a citation, without installing anything. The download stays in
/// memory for a few minutes, so Install & Use right after reuses it. Blocking.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_repo_style_for_preview(id: &str) -> std::result::Result<String, String> {
    let agent = build_http_agent();
    resolve_repo_preview_xml(id, &|sid| repo_style_xml(&agent, sid))
}

/// On `wasm32`, remote CSL style downloads are unavailable.
#[cfg(target_arch = "wasm32")]
pub fn fetch_repo_style_for_preview(id: &str) -> std::result::Result<String, String> {
    let trimmed = id.trim().strip_suffix(".csl").unwrap_or(id.trim());
    if !is_valid_repo_style_id(trimmed) {
        return Err(format!("Invalid citation style identifier: '{id}'"));
    }
    Err(format!(
        "Downloading remote CSL style '{trimmed}' is not supported in WebAssembly; using bundled styles only"
    ))
}

/// Download a `.csl` style from `https://www.zotero.org/styles/{id}`, validate its XML,
/// install it into `user_styles_dir()/{id}.csl`, and return its `StyleCatalogEntry`.
///
/// A copy downloaded a moment ago by [`fetch_repo_style_for_preview`] is reused.
/// For dependent journal styles (those linking to an `independent-parent`), also downloads
/// and installs the independent parent style so citations can be formatted immediately.
#[cfg(not(target_arch = "wasm32"))]
pub fn download_and_install_repo_style(id: &str) -> std::result::Result<StyleCatalogEntry, String> {
    let trimmed = id.trim().strip_suffix(".csl").unwrap_or(id.trim());
    if !is_valid_repo_style_id(trimmed) {
        return Err(format!("Invalid citation style identifier: '{id}'"));
    }

    let target_dir = user_styles_dir();
    let agent = build_http_agent();
    let xml = repo_style_xml(&agent, trimmed)?;

    let entry = install_csl_xml_to_dir(trimmed, &xml, &target_dir)?;

    // If this is a dependent journal style, also fetch its independent parent so formatting works.
    if let Some(parent_id) = extract_independent_parent(&xml) {
        let parent_slug = sanitize_style_slug(&parent_id);
        if !parent_slug.is_empty()
            && parent_slug != entry.id
            && !target_dir.join(format!("{parent_slug}.csl")).is_file()
        {
            if let Ok(parent_xml) = repo_style_xml(&agent, &parent_slug) {
                let _ = install_csl_xml_to_dir(&parent_slug, &parent_xml, &target_dir);
            }
        }
    }

    Ok(entry)
}

/// On `wasm32`, remote CSL style downloads are unavailable.
#[cfg(target_arch = "wasm32")]
pub fn download_and_install_repo_style(id: &str) -> std::result::Result<StyleCatalogEntry, String> {
    let trimmed = id.trim().strip_suffix(".csl").unwrap_or(id.trim());
    if !is_valid_repo_style_id(trimmed) {
        return Err(format!("Invalid citation style identifier: '{id}'"));
    }
    Err(format!(
        "Downloading remote CSL style '{trimmed}' is not supported in WebAssembly; using bundled styles only"
    ))
}

/// Search the CSL style catalogue (built-in 36+ academic styles plus any discovered/user-installed
/// `.csl` files) by text query and optional category filter (`"all"`, `"author-date"`, `"numeric"`,
/// `"note"` — case-insensitive).
pub fn search_styles(query: &str, category: Option<&str>) -> Vec<StyleCatalogEntry> {
    StyleRegistry::load().search_styles(query, category)
}

/// The CSL XML the citation engines use for `style_id`: a style from the user's style folders
/// first, else the bundled official style. A dependent style gives its parent's XML (the part
/// that formats). `None` for an unknown style.
pub fn resolve_style_xml(style_id: &str) -> Option<String> {
    StyleRegistry::load()
        .resolve_style(style_id)
        .ok()
        .map(|(xml, _)| xml)
}

/// The CSL locale XML the citation engines use for `lang` (official locales; the language's main
/// dialect when `lang` has no file of its own; US English for an unknown language).
pub fn csl_locale_xml(lang: &str) -> String {
    StyleRegistry::load().locale_xml(lang).into_owned()
}

/// Validate and install a local `.csl` file into the user styles directory
/// (`%APPDATA%/zotero-next-gpui/styles/`).
pub fn install_csl_from_file(path: &Path) -> std::result::Result<StyleCatalogEntry, String> {
    let target_dir = user_styles_dir();
    install_csl_from_file_to_dir(path, &target_dir)
}

/// Validate and install a local `.csl` file into an explicit target directory.
#[cfg(not(target_arch = "wasm32"))]
pub fn install_csl_from_file_to_dir(
    path: &Path,
    target_dir: &Path,
) -> std::result::Result<StyleCatalogEntry, String> {
    if !path.exists() {
        return Err(format!("CSL file not found: {}", path.display()));
    }
    if !path.is_file() {
        return Err(format!("Path is not a file: {}", path.display()));
    }

    let xml = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read CSL file '{}': {e}", path.display()))?;

    validate_csl_xml(&xml)?;

    let fallback_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("custom-style");
    let extracted_id = extract_style_id(&xml);
    let raw_id = extracted_id
        .as_deref()
        .and_then(|uri| uri.rsplit('/').find(|seg| !seg.trim().is_empty()))
        .unwrap_or(fallback_stem);
    let slug = sanitize_style_slug(raw_id);
    if slug.is_empty() {
        return Err("Could not derive a valid style identifier from the .csl file".to_owned());
    }

    let title = extract_style_title(&xml).unwrap_or_else(|| fallback_stem.to_owned());
    let category = extract_style_category(&xml);
    let default_locale = extract_default_locale(&xml).unwrap_or_else(|| "en-US".to_owned());

    fs::create_dir_all(target_dir).map_err(|e| {
        format!(
            "Failed to create styles directory '{}': {e}",
            target_dir.display()
        )
    })?;

    let dest = target_dir.join(format!("{slug}.csl"));
    if !same_file(path, &dest) {
        fs::write(&dest, &xml)
            .map_err(|e| format!("Failed to write CSL style to '{}': {e}", dest.display()))?;
    }

    Ok(StyleCatalogEntry {
        id: slug,
        title,
        category,
        default_locale,
        is_custom: true,
        path: Some(dest),
    })
}

/// On `wasm32`, installing local `.csl` files from disk is unavailable.
#[cfg(target_arch = "wasm32")]
pub fn install_csl_from_file_to_dir(
    _path: &Path,
    _target_dir: &Path,
) -> std::result::Result<StyleCatalogEntry, String> {
    Err("Installing local .csl files is not supported in WebAssembly".to_owned())
}

fn validate_csl_xml(xml: &str) -> std::result::Result<(), String> {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return Err("CSL file is empty".to_owned());
    }
    if !trimmed.contains("<style") || !trimmed.contains("</style>") {
        return Err("Invalid CSL XML: missing <style> root element".to_owned());
    }
    if !trimmed.contains("<info") && !trimmed.contains("<citation") {
        return Err("Invalid CSL XML: missing <info> or <citation> section".to_owned());
    }
    Ok(())
}

fn sanitize_style_slug(raw: &str) -> String {
    let stripped = raw.trim().strip_suffix(".csl").unwrap_or(raw.trim());
    let mut out = String::with_capacity(stripped.len());
    let mut prev_dash = false;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.')
            && !prev_dash
            && !out.is_empty()
        {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StyleRecord {
    pub id: String,
    pub title: String,
    pub category: String,
    pub keywords: String,
    pub xml: Cow<'static, str>,
    pub default_locale: String,
    pub is_custom: bool,
    pub path: Option<PathBuf>,
}

impl StyleRecord {
    pub fn to_catalog_entry(&self) -> StyleCatalogEntry {
        StyleCatalogEntry {
            id: self.id.clone(),
            title: self.title.clone(),
            category: self.category.clone(),
            default_locale: self.default_locale.clone(),
            is_custom: self.is_custom,
            path: self.path.clone(),
        }
    }
}

/// A style as a formatter needs it.
pub(crate) struct EngineStyle {
    pub xml: String,
    pub locale: String,
    /// How to change the titles of the items for this style.
    pub subtitles: Option<Subtitles>,
}

/// A style that can format on its own, found by its id or through a dependent style.
struct FoundStyle {
    xml: String,
    /// The locale that the style, or the dependent style, declares.
    locale: Option<String>,
    /// The style, or the dependent style, is one of those with capitals at subtitles.
    capital_subtitles: bool,
}

impl FoundStyle {
    fn new(xml: String) -> Self {
        Self {
            locale: extract_default_locale(&xml),
            capital_subtitles: has_capital_subtitles(&xml),
            xml,
        }
    }

    /// This style, used by a style that only points at it.
    fn for_dependent(mut self, dependent_xml: &str) -> Self {
        self.locale = extract_default_locale(dependent_xml).or(self.locale);
        self.capital_subtitles |= has_capital_subtitles(dependent_xml);
        self
    }
}

fn has_capital_subtitles(style_xml: &str) -> bool {
    extract_style_id(style_xml).is_some_and(|id| crate::subtitles::applies_to(&id))
}

#[derive(Debug, Clone)]
struct StyleRegistryInner {
    styles: BTreeMap<String, StyleRecord>,
    locales: BTreeMap<String, String>,
    ordered_ids: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct StyleRegistry {
    inner: std::sync::RwLock<StyleRegistryInner>,
    #[cfg(not(target_arch = "wasm32"))]
    disk_styles_loaded: std::sync::atomic::AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    disk_load_lock: std::sync::Mutex<()>,
}

// ---- Bundled official CSL styles ----------------------------------------------------------------
//
// The files in `../styles/` are unmodified copies of the official styles from
// <https://github.com/citation-style-language/styles> (CC BY-SA 3.0; each keeps its own `<info>`
// with authors and `<rights>`). See `../styles/README.md` for the source commit and how to update.
// They are compiled in, so every built-in style works offline, in the packaged app and on wasm32.

/// Every bundled file, keyed by its official style id (the file name without `.csl`). This
/// includes the independent parents that bundled dependent styles point to.
const BUNDLED_STYLES: &[(&str, &str)] = &[
    (
        "american-anthropological-association",
        include_str!("../styles/american-anthropological-association.csl"),
    ),
    (
        "american-chemical-society",
        include_str!("../styles/american-chemical-society.csl"),
    ),
    (
        "american-institute-of-physics",
        include_str!("../styles/american-institute-of-physics.csl"),
    ),
    (
        "american-mathematical-society-numeric",
        include_str!("../styles/american-mathematical-society-numeric.csl"),
    ),
    (
        "american-medical-association",
        include_str!("../styles/american-medical-association.csl"),
    ),
    (
        "american-political-science-association",
        include_str!("../styles/american-political-science-association.csl"),
    ),
    (
        "american-sociological-association",
        include_str!("../styles/american-sociological-association.csl"),
    ),
    ("apa", include_str!("../styles/apa.csl")),
    (
        "associacao-brasileira-de-normas-tecnicas",
        include_str!("../styles/associacao-brasileira-de-normas-tecnicas.csl"),
    ),
    (
        "bluebook-law-review",
        include_str!("../styles/bluebook-law-review.csl"),
    ),
    ("bmj", include_str!("../styles/bmj.csl")),
    ("cell", include_str!("../styles/cell.csl")),
    (
        "chicago-author-date",
        include_str!("../styles/chicago-author-date.csl"),
    ),
    (
        "chicago-notes-bibliography",
        include_str!("../styles/chicago-notes-bibliography.csl"),
    ),
    (
        "chicago-notes-bibliography-subsequent-author-title-17th-edition",
        include_str!(
            "../styles/chicago-notes-bibliography-subsequent-author-title-17th-edition.csl"
        ),
    ),
    (
        "chicago-shortened-notes-bibliography",
        include_str!("../styles/chicago-shortened-notes-bibliography.csl"),
    ),
    (
        "china-national-standard-gb-t-7714-2015-numeric",
        include_str!("../styles/china-national-standard-gb-t-7714-2015-numeric.csl"),
    ),
    ("din-1505-2", include_str!("../styles/din-1505-2.csl")),
    (
        "elsevier-harvard",
        include_str!("../styles/elsevier-harvard.csl"),
    ),
    (
        "elsevier-vancouver",
        include_str!("../styles/elsevier-vancouver.csl"),
    ),
    ("frontiers", include_str!("../styles/frontiers.csl")),
    (
        "harvard-cite-them-right",
        include_str!("../styles/harvard-cite-them-right.csl"),
    ),
    ("ieee", include_str!("../styles/ieee.csl")),
    ("jama", include_str!("../styles/jama.csl")),
    ("mhra-notes", include_str!("../styles/mhra-notes.csl")),
    (
        "modern-language-association",
        include_str!("../styles/modern-language-association.csl"),
    ),
    (
        "multidisciplinary-digital-publishing-institute",
        include_str!("../styles/multidisciplinary-digital-publishing-institute.csl"),
    ),
    ("nature", include_str!("../styles/nature.csl")),
    (
        "nlm-citation-sequence",
        include_str!("../styles/nlm-citation-sequence.csl"),
    ),
    ("oscola", include_str!("../styles/oscola.csl")),
    ("plos", include_str!("../styles/plos.csl")),
    ("plos-one", include_str!("../styles/plos-one.csl")),
    ("pnas", include_str!("../styles/pnas.csl")),
    (
        "royal-society-of-chemistry",
        include_str!("../styles/royal-society-of-chemistry.csl"),
    ),
    ("science", include_str!("../styles/science.csl")),
    (
        "springer-basic-author-date",
        include_str!("../styles/springer-basic-author-date.csl"),
    ),
    ("the-lancet", include_str!("../styles/the-lancet.csl")),
    (
        "the-new-england-journal-of-medicine",
        include_str!("../styles/the-new-england-journal-of-medicine.csl"),
    ),
    (
        "turabian-notes-bibliography",
        include_str!("../styles/turabian-notes-bibliography.csl"),
    ),
];

/// The official XML of a bundled style, by its official id.
fn bundled_style_xml(file_id: &str) -> Option<&'static str> {
    BUNDLED_STYLES
        .iter()
        .find(|(id, _)| *id == file_id)
        .map(|(_, xml)| *xml)
}

struct BuiltinStyleSpec {
    /// The id Zinc shows and stores (kept stable for saved settings and documents).
    id: &'static str,
    /// The official file it uses. Differs from `id` where the CSL repository renamed the style
    /// (Zotero follows the same renames).
    file: &'static str,
    /// Used only when the style's `<info>` has no `citation-format` category.
    category: &'static str,
    keywords: &'static str,
}

const fn spec(
    id: &'static str,
    file: &'static str,
    category: &'static str,
    keywords: &'static str,
) -> BuiltinStyleSpec {
    BuiltinStyleSpec {
        id,
        file,
        category,
        keywords,
    }
}

const BUILTIN_CATALOG: &[BuiltinStyleSpec] = &[
    spec(
        "apa",
        "apa",
        "author-date",
        "apa apa7 psychology social science",
    ),
    spec(
        "vancouver",
        "nlm-citation-sequence",
        "numeric",
        "vancouver nlm icmje biomedical medicine",
    ),
    spec(
        "ieee",
        "ieee",
        "numeric",
        "ieee engineering computer science bracket",
    ),
    spec(
        "chicago-author-date",
        "chicago-author-date",
        "author-date",
        "chicago cmos author-date",
    ),
    spec(
        "chicago-note-bibliography",
        "chicago-shortened-notes-bibliography",
        "note",
        "chicago cmos notes shortened bibliography footnote humanities history",
    ),
    spec(
        "chicago-notes-bibliography",
        "chicago-notes-bibliography",
        "note",
        "chicago cmos notes full note bibliography footnote humanities history",
    ),
    spec(
        "nature",
        "nature",
        "numeric",
        "nature springer science superscript",
    ),
    spec("science", "science", "numeric", "science aaas"),
    spec(
        "the-lancet",
        "the-lancet",
        "numeric",
        "lancet medicine clinical superscript",
    ),
    spec(
        "bmj",
        "bmj",
        "numeric",
        "bmj british medical journal medicine superscript",
    ),
    spec(
        "new-england-journal-of-medicine",
        "the-new-england-journal-of-medicine",
        "numeric",
        "nejm new england journal medicine superscript",
    ),
    spec("jama", "jama", "numeric", "jama ama medicine superscript"),
    spec(
        "cell",
        "cell",
        "author-date",
        "cell press biology life sciences",
    ),
    spec(
        "plos-one",
        "plos-one",
        "numeric",
        "plos public library of science open access bracket",
    ),
    spec(
        "mla",
        "modern-language-association",
        "author-date",
        "mla mla9 literature humanities",
    ),
    spec(
        "harvard-cite-them-right",
        "harvard-cite-them-right",
        "author-date",
        "harvard cite them right uk",
    ),
    spec(
        "springer-basic-author-date",
        "springer-basic-author-date",
        "author-date",
        "springer basic author-date",
    ),
    spec(
        "elsevier-vancouver",
        "elsevier-vancouver",
        "numeric",
        "elsevier vancouver numeric bracket",
    ),
    spec(
        "elsevier-harvard",
        "elsevier-harvard",
        "author-date",
        "elsevier harvard author-date",
    ),
    spec(
        "american-chemical-society",
        "american-chemical-society",
        "numeric",
        "acs chemistry superscript",
    ),
    spec(
        "american-institute-of-physics",
        "american-institute-of-physics",
        "numeric",
        "aip physics superscript",
    ),
    spec(
        "american-mathematical-society",
        "american-mathematical-society-numeric",
        "numeric",
        "ams mathematics math bracket",
    ),
    spec(
        "royal-society-of-chemistry",
        "royal-society-of-chemistry",
        "numeric",
        "royal society rsc chemistry superscript",
    ),
    spec(
        "oscola",
        "oscola",
        "note",
        "oscola oxford law legal footnote",
    ),
    spec(
        "bluebook-law-review",
        "bluebook-law-review",
        "note",
        "bluebook law legal footnote us",
    ),
    spec(
        "modern-humanities-research-association",
        "mhra-notes",
        "note",
        "mhra humanities literature footnote uk",
    ),
    spec(
        "turabian-fullnote-bibliography",
        "turabian-notes-bibliography",
        "note",
        "turabian chicago note footnote bibliography",
    ),
    spec("pnas", "pnas", "numeric", "pnas science multidisciplinary"),
    spec(
        "frontiers",
        "frontiers",
        "author-date",
        "frontiers open access neuroscience biology",
    ),
    spec(
        "mdpi",
        "multidisciplinary-digital-publishing-institute",
        "numeric",
        "mdpi open access bracket",
    ),
    spec(
        "american-sociological-association",
        "american-sociological-association",
        "author-date",
        "asa sociology social science",
    ),
    spec(
        "american-political-science-association",
        "american-political-science-association",
        "author-date",
        "apsa political science politics",
    ),
    spec(
        "american-anthropological-association",
        "american-anthropological-association",
        "author-date",
        "aaa anthropology social science",
    ),
    spec(
        "din-1505-2",
        "din-1505-2",
        "author-date",
        "din 1505 german deutschland standard",
    ),
    spec(
        "associacao-brasileira-de-normas-tecnicas",
        "associacao-brasileira-de-normas-tecnicas",
        "author-date",
        "abnt brazil brazilian portuguese standard",
    ),
    spec(
        "china-national-standard-gb-t-7714-2015-numeric",
        "china-national-standard-gb-t-7714-2015-numeric",
        "numeric",
        "gb/t 7714 gbt7714 china chinese standard bracket",
    ),
    spec(
        "american-medical-association",
        "american-medical-association",
        "numeric",
        "ama medicine clinical superscript",
    ),
];

impl StyleRegistry {
    /// Load the built-in catalogue (bundled official CSL styles), then let `.csl` files from
    /// packaged vendor folders and user style folders (the Zotero data folder,
    /// `%APPDATA%/zotero-next-gpui/styles/`, ...) override or add styles, and load CSL locales.
    pub fn load() -> Self {
        Self::load_with(true, true)
    }

    /// Only the bundled styles, never scanning disk style folders (deterministic tests).
    #[cfg(test)]
    pub(crate) fn bundled_only() -> Self {
        Self::load_with(false, true)
    }

    /// Bundled styles immediately, deferring disk style-folder scanning until
    /// [`Self::ensure_disk_styles_loaded`] is called (either on a background thread or on demand).
    pub(crate) fn bundled_deferred() -> Self {
        Self::load_with(false, false)
    }

    /// Scan candidate style folders on disk once and merge them into the registry.
    /// Safe to call from a background thread; disk I/O runs outside the write lock and is
    /// serialized so concurrent callers never perform duplicate disk scans.
    pub(crate) fn ensure_disk_styles_loaded(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::Ordering;
            if self.disk_styles_loaded.load(Ordering::Acquire) {
                return;
            }
            let _load_guard = self.disk_load_lock.lock().unwrap_or_else(|p| p.into_inner());
            if self.disk_styles_loaded.load(Ordering::Acquire) {
                return;
            }
            let base = self
                .inner
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .styles
                .clone();
            let mut styles = base;
            let mut locales = BTreeMap::new();
            for (dir, is_user_dir) in candidate_style_dirs() {
                load_styles_and_locales_from_dir(&dir, is_user_dir, &mut styles, &mut locales);
            }
            let ordered_ids = build_ordered_ids(&styles);
            let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
            guard.styles = styles;
            guard.locales = locales;
            guard.ordered_ids = ordered_ids;
            self.disk_styles_loaded.store(true, Ordering::Release);
        }
    }

    fn load_with(scan_style_folders: bool, disk_loaded_flag: bool) -> Self {
        let mut styles: BTreeMap<String, StyleRecord> = BTreeMap::new();
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut locales: BTreeMap<String, String> = BTreeMap::new();

        // 1. Seed the built-in catalogue with the bundled official styles, so every entry works
        //    offline in every engine. Dependent styles (e.g. JAMA) stay dependent and resolve to
        //    their bundled parent in `resolve_style`.
        for spec in BUILTIN_CATALOG {
            let Some(xml) = bundled_style_xml(spec.file) else {
                debug_assert!(
                    false,
                    "built-in style '{}' has no bundled file '{}'",
                    spec.id, spec.file
                );
                continue;
            };
            styles.insert(
                spec.id.to_owned(),
                StyleRecord {
                    id: spec.id.to_owned(),
                    title: extract_style_title(xml).unwrap_or_else(|| spec.id.to_owned()),
                    category: extract_style_category_explicit(xml)
                        .unwrap_or_else(|| spec.category.to_owned()),
                    keywords: spec.keywords.to_owned(),
                    default_locale: extract_default_locale(xml)
                        .unwrap_or_else(|| "en-US".to_owned()),
                    xml: Cow::Borrowed(xml),
                    is_custom: false,
                    path: None,
                },
            );
        }
        // CSL locales come from the official set embedded in citeproc-rs (see `locale_xml`);
        // locale files found in style folders below override them.

        // 2. Scan packaged vendor directories and user style directories (later take priority).
        #[cfg(not(target_arch = "wasm32"))]
        if scan_style_folders {
            for (dir, is_user_dir) in candidate_style_dirs() {
                load_styles_and_locales_from_dir(&dir, is_user_dir, &mut styles, &mut locales);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = scan_style_folders;

        // 3. Build stable display ordering: built-in catalogue order first, then any extra styles.
        let ordered_ids = build_ordered_ids(&styles);

        #[cfg(target_arch = "wasm32")]
        let _ = disk_loaded_flag;
        Self {
            inner: std::sync::RwLock::new(StyleRegistryInner {
                styles,
                locales,
                ordered_ids,
            }),
            #[cfg(not(target_arch = "wasm32"))]
            disk_styles_loaded: std::sync::atomic::AtomicBool::new(disk_loaded_flag),
            #[cfg(not(target_arch = "wasm32"))]
            disk_load_lock: std::sync::Mutex::new(()),
        }
    }
}

/// The order in which every list shows the styles: by title, capitals ignored.
fn build_ordered_ids(styles: &BTreeMap<String, StyleRecord>) -> Vec<String> {
    let mut ordered: Vec<&StyleRecord> = styles.values().collect();
    ordered.sort_by_cached_key(|rec| rec.title.to_lowercase());
    ordered.into_iter().map(|rec| rec.id.clone()).collect()
}

impl StyleRegistry {
    pub fn available_styles(&self) -> Vec<(String, String)> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        guard
            .ordered_ids
            .iter()
            .filter_map(|id| guard.styles.get(id))
            .map(|rec| (rec.id.clone(), rec.title.clone()))
            .collect()
    }

    pub fn catalog_entries(&self) -> Vec<StyleCatalogEntry> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        guard
            .ordered_ids
            .iter()
            .filter_map(|id| guard.styles.get(id))
            .map(StyleRecord::to_catalog_entry)
            .collect()
    }

    pub fn search_styles(&self, query: &str, category: Option<&str>) -> Vec<StyleCatalogEntry> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let normalized_cat = category
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty() && c != "all");

        guard
            .ordered_ids
            .iter()
            .filter_map(|id| guard.styles.get(id))
            .filter(|rec| {
                if let Some(ref cat) = normalized_cat {
                    if rec.category != *cat {
                        return false;
                    }
                }
                if tokens.is_empty() {
                    return true;
                }
                let hay_id = rec.id.to_ascii_lowercase();
                let hay_title = rec.title.to_ascii_lowercase();
                let hay_cat = rec.category.to_ascii_lowercase();
                let hay_kw = rec.keywords.to_ascii_lowercase();
                tokens.iter().all(|tok| {
                    hay_id.contains(tok)
                        || hay_title.contains(tok)
                        || hay_cat.contains(tok)
                        || hay_kw.contains(tok)
                })
            })
            .map(StyleRecord::to_catalog_entry)
            .collect()
    }

    /// Resolve a `style_id` (or raw XML string starting with `<`) into `(style_xml, default_locale)`.
    /// Styles that declare no `default-locale` get US English.
    pub fn resolve_style(&self, style_id: &str) -> Result<(String, String)> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let found = guard.resolve_style_depth(style_id, 0)?;
        Ok((found.xml, found.locale.unwrap_or_else(|| "en-US".to_owned())))
    }

    /// A style made ready for a formatter, in the locale to format it in, as Zotero does: a style that declares a
    /// `default-locale` (itself, or as a dependent style) always uses it (Zotero disables the
    /// document's language choice for such styles); otherwise the document's `requested` locale
    /// applies, else US English.
    pub fn engine_style(&self, style_id: &str, requested: Option<&str>) -> Result<EngineStyle> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let found = guard.resolve_style_depth(style_id, 0)?;
        let locale = found
            .locale
            .or_else(|| {
                requested
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "en-US".to_owned());
        let mut xml = found.xml;
        let subtitles = found.capital_subtitles.then(|| {
            let (subtitles, changed) = Subtitles::for_style(&xml, &locale);
            if let Some(changed) = changed {
                xml = changed;
            }
            subtitles
        });
        Ok(EngineStyle { xml, locale, subtitles })
    }

    /// Confirm `style_id` resolves to a usable CSL style (having `<style>` and `<citation>`),
    /// returning whether the resolved style defines a `<bibliography>` section.
    pub fn validate_style(&self, style_id: &str, requested: Option<&str>) -> Result<bool> {
        let style = self.engine_style(style_id, requested)?;
        validate_csl_xml(&style.xml).map_err(|msg| anyhow::anyhow!(msg))?;
        if !style.xml.contains("<citation") {
            bail!("CSL style '{style_id}' has no <citation> section and cannot be used");
        }
        Ok(style.xml.contains("<bibliography"))
    }

    /// The CSL locale XML for `lang`: a locale file from a style folder if one matches exactly,
    /// else the official locale bundled with citeproc-rs (falling back to the language's main
    /// dialect, e.g. "de-AT" without its own file gives "de-DE"), else US English.
    ///
    /// Both engines must get the same locale for a style's `default-locale` (e.g. "en-GB" for
    /// OSCOLA); returning US English here made citeproc-js ignore it.
    pub fn locale_xml(&self, lang: &str) -> Cow<'static, str> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        if let Some(xml) = guard.locales.get(lang) {
            return Cow::Owned(xml.clone());
        }
        if let Some(xml) = citeproc_locales::locale_xml(lang) {
            return Cow::Borrowed(xml);
        }
        guard
            .locales
            .get("en-US")
            .map(|s| Cow::Owned(s.clone()))
            .unwrap_or(Cow::Borrowed(citeproc_locales::EN_US_XML))
    }

    /// Locale files found in style folders, plus US English (the fallback every engine needs).
    /// citeproc-rs adds its own bundled official locales for any language not in this map.
    pub fn all_locales_map(&self) -> std::collections::HashMap<String, String> {
        self.ensure_disk_styles_loaded();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let mut map: std::collections::HashMap<String, String> = guard
            .locales
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        map.entry("en-US".to_owned())
            .or_insert_with(|| citeproc_locales::EN_US_XML.to_owned());
        map
    }
}

impl StyleRegistryInner {

    fn resolve_style_depth(
        &self,
        style_id: &str,
        depth: usize,
    ) -> Result<FoundStyle> {
        if depth > 3 {
            bail!("CSL style '{style_id}' has too many independent-parent indirections");
        }
        let trimmed = style_id.trim();
        if trimmed.is_empty() {
            return self.resolve_style_depth("apa", depth + 1);
        }
        if trimmed.starts_with('<') {
            if !trimmed.contains("<citation") {
                if let Some(parent) = extract_independent_parent(trimmed) {
                    if let Ok(parent) = self.resolve_style_depth(&parent, depth + 1) {
                        return Ok(parent.for_dependent(trimmed));
                    }
                    bail!("CSL style is based on '{parent}', which is not installed");
                }
                bail!("CSL style has no <citation> section and cannot be used");
            }
            return Ok(FoundStyle::new(trimmed.to_owned()));
        }

        let lowered = trimmed.to_ascii_lowercase();
        let slug = lowered
            .strip_prefix("https://www.zotero.org/styles/")
            .or_else(|| lowered.strip_prefix("http://www.zotero.org/styles/"))
            .unwrap_or(&lowered);
        let normalized = slug.strip_suffix(".csl").unwrap_or(slug).to_owned();

        // Check user styles directory dynamically first so newly installed `.csl` files work
        // immediately without restarting the runtime.
        if let Some(xml) = load_dynamic_user_style(&normalized) {
            let parent = if xml.contains("<citation") {
                None
            } else {
                extract_independent_parent(&xml)
            };
            match parent {
                Some(parent) => {
                    if let Ok(parent) = self.resolve_style_depth(&parent, depth + 1) {
                        return Ok(parent.for_dependent(&xml));
                    }
                    // A dependent style (e.g. Zotero's `plos-one.csl`) only points at its parent
                    // and cannot format anything on its own. Its parent is not installed, so fall
                    // through to the bundled style of the same name instead of returning it.
                }
                None if xml.contains("<citation") => return Ok(FoundStyle::new(xml)),
                None => {
                    bail!("CSL style '{normalized}' has no <citation> section and cannot be used")
                }
            }
        }

        if let Some(rec) = self.styles.get(&normalized) {
            if !rec.xml.contains("<citation") {
                if let Some(parent) = extract_independent_parent(&rec.xml) {
                    if let Ok(parent) = self.resolve_style_depth(&parent, depth + 1) {
                        return Ok(parent.for_dependent(&rec.xml));
                    }
                    bail!(
                        "CSL style '{normalized}' is based on '{parent}', which is not installed"
                    );
                }
                bail!("CSL style '{normalized}' has no <citation> section and cannot be used");
            }
            return Ok(FoundStyle::new(rec.xml.as_ref().to_owned()));
        }

        // Common aliases & short abbreviations
        let alias = match normalized.as_str() {
            "apa7" | "apa-7" | "american-psychological-association" => Some("apa"),
            "chicago" => Some("chicago-author-date"),
            "chicago-note" | "chicago-notes" => Some("chicago-note-bibliography"),
            // Renamed in the CSL repository (Zotero follows the same renames).
            "chicago-fullnote-bibliography" => Some("chicago-notes-bibliography"),
            "harvard" => Some("harvard-cite-them-right"),
            "modern-language-association" | "mla9" | "mla-9" => Some("mla"),
            "lancet" => Some("the-lancet"),
            "nejm" => Some("new-england-journal-of-medicine"),
            // (No "plos" alias: "plos" is the official PLOS style, the parent of "plos-one".)
            "springer" | "springer-basic" => Some("springer-basic-author-date"),
            "acs" => Some("american-chemical-society"),
            "aip" => Some("american-institute-of-physics"),
            "ams" => Some("american-mathematical-society"),
            "rsc" | "royal-society" => Some("royal-society-of-chemistry"),
            "oxford" => Some("oscola"),
            "bluebook" => Some("bluebook-law-review"),
            "mhra" => Some("modern-humanities-research-association"),
            "turabian" => Some("turabian-fullnote-bibliography"),
            "asa" => Some("american-sociological-association"),
            "apsa" => Some("american-political-science-association"),
            "aaa" => Some("american-anthropological-association"),
            "din" | "din-1505" => Some("din-1505-2"),
            "abnt" => Some("associacao-brasileira-de-normas-tecnicas"),
            "gb-t-7714" | "gbt-7714" | "gbt7714" => {
                Some("china-national-standard-gb-t-7714-2015-numeric")
            }
            "ama" => Some("american-medical-association"),
            _ => None,
        };
        if let Some(target) = alias {
            // Resolve the alias through the full lookup so a dependent style found under the
            // alias's target name (in the user's style folders) is followed to its parent,
            // or replaced by the bundled style, instead of being returned as-is.
            return self.resolve_style_depth(target, depth + 1);
        }

        // A bundled official file under its official id: a renamed style (e.g.
        // "chicago-shortened-notes-bibliography", "mhra-notes") or the independent parent of a
        // bundled dependent style (e.g. "plos" for "plos-one").
        if let Some(xml) = bundled_style_xml(&normalized) {
            if !xml.contains("<citation") {
                if let Some(parent) = extract_independent_parent(xml) {
                    return Ok(self.resolve_style_depth(&parent, depth + 1)?.for_dependent(xml));
                }
            }
            return Ok(FoundStyle::new(xml.to_owned()));
        }

        bail!("unknown CSL style '{style_id}'")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_dynamic_user_style(normalized_id: &str) -> Option<String> {
    let file = format!("{normalized_id}.csl");
    let candidate = std::iter::once(user_styles_dir().join(&file))
        .chain(library_styles_dir().map(|d| d.join(&file)))
        .find(|p| p.is_file())?;
    let xml = fs::read_to_string(&candidate).ok()?;
    xml.contains("<style").then_some(xml)
}

#[cfg(target_arch = "wasm32")]
fn load_dynamic_user_style(_normalized_id: &str) -> Option<String> {
    None
}

/// Candidate bundled style/locale directories in priority search order:
/// 1. `<exe_dir>/../Resources/vendor/` (macOS `.app` bundle)
/// 2. `<exe_dir>/../share/zinc/vendor/` (Linux install prefix)
/// 3. `<exe_dir>/vendor/`, `<exe_dir>/styles`, `<exe_dir>/locales` (Windows / portable bundle)
/// 4. Workspace `core/vendor/zotero/styles` fallback
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn style_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !dirs.iter().any(|d| same_dir(d, &p)) {
            dirs.push(p);
        }
    };

    // 1. Packaged app bundle / install prefix / exe-adjacent vendor directories FIRST.
    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for rel in [
                "../Resources/vendor/styles",
                "../Resources/vendor/zotero/styles",
                "../Resources/vendor/locales",
                "../share/zinc/vendor/styles",
                "../share/zinc/vendor/zotero/styles",
                "../share/zinc/vendor/locales",
                "../share/zinc-gpui/vendor/styles",
                "../share/zinc-gpui/vendor/zotero/styles",
                "../share/zinc-gpui/vendor/locales",
                "../lib/zinc-gpui/vendor/styles",
                "../lib/zinc-gpui/vendor/zotero/styles",
                "../lib/zinc-gpui/vendor/locales",
                "../lib/zinc/vendor/styles",
                "../lib/zinc/vendor/zotero/styles",
                "../lib/zinc/vendor/locales",
                "../lib/Zinc/vendor/styles",
                "../lib/Zinc/vendor/zotero/styles",
                "../lib/Zinc/vendor/locales",
                "vendor/styles",
                "vendor/zotero/styles",
                "vendor/locales",
                "styles",
                "locales",
            ] {
                push_unique(exe_dir.join(rel));
            }
        }
    }

    // 2. Workspace vendor fallback. (Test fixtures are not searched: they would make a dev build
    //    format differently from the packaged app, which uses the bundled official styles.)
    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors().take(6) {
            push_unique(ancestor.join("core/vendor/zotero/styles"));
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    push_unique(manifest_dir.join("../../../core/vendor/zotero/styles"));

    dirs
}

#[cfg(not(target_arch = "wasm32"))]
fn candidate_style_dirs() -> Vec<(PathBuf, bool)> {
    let mut dirs: Vec<(PathBuf, bool)> = Vec::new();

    let mut push_unique = |p: PathBuf, is_user: bool| {
        if p.is_dir() && !dirs.iter().any(|(d, _)| same_dir(d, &p)) {
            dirs.push((p, is_user));
        }
    };

    // Note: StyleRegistry::load() inserts styles sequentially so later directories override earlier ones.
    // Iterate bundled search dirs in reverse priority order so packaged bundle/install vendor dirs
    // take precedence over workspace fixtures.
    for dir in style_search_dirs().into_iter().rev() {
        push_unique(dir, false);
    }

    // User styles directories (highest priority, override defaults or add custom styles).
    // With `ZN_CONFIG_DIR` set (an isolated run) only `<ZN_CONFIG_DIR>/styles` is a user folder.
    let sandboxed = zn_base::util::platform_dirs::config_dir_override().is_some();
    if let Some(profile) = env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .ok()
        .filter(|_| !sandboxed)
    {
        let home = PathBuf::from(profile);
        for rel in [".zinc/styles", ".zinc/locales", "Zotero/styles"] {
            push_unique(home.join(rel), true);
        }
        #[cfg(target_os = "macos")]
        {
            push_unique(home.join("Library/Application Support/zinc/styles"), true);
            push_unique(
                home.join("Library/Application Support/zotero-next-gpui/styles"),
                true,
            );
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(appdata) = env::var("APPDATA").ok().filter(|_| !sandboxed) {
        let base = PathBuf::from(&appdata);
        push_unique(base.join("zinc/styles"), true);
        push_unique(base.join("zotero-next-gpui/styles"), true);
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    if let Some(xdg) = env::var("XDG_CONFIG_HOME").ok().filter(|_| !sandboxed) {
        let base = PathBuf::from(&xdg);
        push_unique(base.join("zinc/styles"), true);
        push_unique(base.join("zotero-next-gpui/styles"), true);
    }
    if let Some(library_dir) = library_styles_dir() {
        push_unique(library_dir, true);
    }
    push_unique(user_styles_dir(), true);

    dirs
}

#[cfg(not(target_arch = "wasm32"))]
fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_styles_and_locales_from_dir(
    dir: &Path,
    is_user_dir: bool,
    styles: &mut BTreeMap<String, StyleRecord>,
    locales: &mut BTreeMap<String, String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };

        if let Some(stem) = file_name.strip_suffix(".csl") {
            if let Ok(xml) = fs::read_to_string(&path) {
                if xml.contains("<style") {
                    let id = stem.to_ascii_lowercase();
                    // A dependent style (only a link to its parent) must not replace a full style
                    // of the same name: if its parent is not installed it would format nothing.
                    // When the parent is installed, `resolve_style` still finds the dependent file
                    // through the user-folder lookup and follows it to the parent.
                    let is_dependent =
                        !xml.contains("<citation") && extract_independent_parent(&xml).is_some();
                    if is_dependent && styles.get(&id).is_some_and(|e| e.xml.contains("<citation"))
                    {
                        continue;
                    }
                    let title = extract_style_title(&xml).unwrap_or_else(|| stem.to_owned());
                    let default_locale =
                        extract_default_locale(&xml).unwrap_or_else(|| "en-US".to_owned());
                    let existing = styles.get(&id);
                    let category = extract_style_category_explicit(&xml)
                        .or_else(|| existing.map(|e| e.category.clone()))
                        .unwrap_or_else(|| infer_style_category(&xml));
                    let keywords = existing
                        .map(|e| e.keywords.clone())
                        .unwrap_or_else(|| id.replace('-', " "));
                    styles.insert(
                        id.clone(),
                        StyleRecord {
                            id,
                            title,
                            category,
                            keywords,
                            xml: Cow::Owned(xml),
                            default_locale,
                            is_custom: is_user_dir,
                            path: Some(path),
                        },
                    );
                }
            }
        } else if let Some(rest) = file_name.strip_prefix("locales-") {
            if let Some(lang) = rest.strip_suffix(".xml") {
                if let Ok(xml) = fs::read_to_string(&path) {
                    if xml.contains("<locale") {
                        locales.insert(lang.to_owned(), xml);
                    }
                }
            }
        }
    }
}

fn extract_style_title(xml: &str) -> Option<String> {
    let info_start = xml.find("<info")?;
    let info_slice = &xml[info_start..];
    let info_end = info_slice.find("</info>")?;
    let info = &info_slice[..info_end];
    let mut search = info;
    while let Some(pos) = search.find("<title") {
        let after = &search[pos..];
        let next_byte = after.as_bytes().get(6).copied();
        if matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')) {
            let gt = after.find('>')?;
            let content = &after[gt + 1..];
            let close = content.find("</title>")?;
            let raw = content[..close].trim();
            return if raw.is_empty() {
                None
            } else {
                Some(decode_xml_entities(raw))
            };
        }
        search = &after[6..];
    }
    None
}

fn extract_style_id(xml: &str) -> Option<String> {
    let info_start = xml.find("<info")?;
    let info_slice = &xml[info_start..];
    let info_end = info_slice.find("</info>")?;
    let info = &info_slice[..info_end];
    let pos = info.find("<id")?;
    let after = &info[pos..];
    let gt = after.find('>')?;
    let content = &after[gt + 1..];
    let close = content.find("</id>")?;
    let raw = content[..close].trim();
    if raw.is_empty() {
        None
    } else {
        Some(decode_xml_entities(raw))
    }
}

fn extract_style_category_explicit(xml: &str) -> Option<String> {
    let info_start = xml.find("<info")?;
    let info_slice = &xml[info_start..];
    let info_end = info_slice.find("</info>")?;
    let info = &info_slice[..info_end];
    let key = "citation-format=\"";
    let start = info.find(key)? + key.len();
    let end = info[start..].find('"')?;
    let raw = info[start..start + end].trim().to_ascii_lowercase();
    match raw.as_str() {
        "numeric" => Some("numeric".to_owned()),
        "note" => Some("note".to_owned()),
        "author-date" | "author" | "label" => Some("author-date".to_owned()),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn infer_style_category(xml: &str) -> String {
    if let Some(style_open) = xml.find("<style") {
        let rest = &xml[style_open..];
        if let Some(gt) = rest.find('>') {
            let tag = &rest[..gt];
            if tag.contains("class=\"note\"") {
                return "note".to_owned();
            }
        }
    }
    if xml.contains("citation-number") {
        return "numeric".to_owned();
    }
    "author-date".to_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_style_category(xml: &str) -> String {
    extract_style_category_explicit(xml).unwrap_or_else(|| infer_style_category(xml))
}

/// Extract the parent style slug from a dependent CSL style's `<link rel="independent-parent" href="..."/>`.
pub(crate) fn extract_independent_parent(xml: &str) -> Option<String> {
    let info_start = xml.find("<info")?;
    let info_slice = &xml[info_start..];
    let info_end = info_slice.find("</info>")?;
    let info = &info_slice[..info_end];

    let mut search = info;
    while let Some(pos) = search.find("<link") {
        let after = &search[pos..];
        let gt = after.find('>')?;
        let tag = &after[..gt];
        if tag.contains("rel=\"independent-parent\"") || tag.contains("rel='independent-parent'") {
            let href = extract_attr(tag, "href")?;
            let slug = href
                .rsplit('/')
                .find(|seg| !seg.trim().is_empty())
                .map(|s| s.trim().strip_suffix(".csl").unwrap_or(s.trim()))?;
            let clean = sanitize_style_slug(slug);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        search = &after[gt + 1..];
    }
    None
}

pub(crate) fn extract_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        if let Some(pos) = tag.find(&needle) {
            let rest = &tag[pos + needle.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

fn extract_default_locale(xml: &str) -> Option<String> {
    let style_open = xml.find("<style")?;
    let rest = &xml[style_open..];
    let gt = rest.find('>')?;
    let tag = &rest[..gt];
    let key = "default-locale=\"";
    let start = tag.find(key)? + key.len();
    let end = tag[start..].find('"')?;
    let loc = tag[start..start + end].trim();
    if loc.is_empty() {
        None
    } else {
        Some(loc.to_owned())
    }
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn style_search_dirs_prioritizes_packaged_vendor_before_workspace() {
        let dirs = style_search_dirs();
        let norm: Vec<String> = dirs
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        let macos_idx = norm
            .iter()
            .position(|p| p.ends_with("/Resources/vendor/styles"))
            .expect("macOS .app Resources/vendor/styles entry");
        let linux_idx = norm
            .iter()
            .position(|p| p.ends_with("/share/zinc/vendor/styles"))
            .expect("Linux share/zinc/vendor/styles entry");
        let packager_idx = norm
            .iter()
            .position(|p| p.ends_with("/lib/zinc-gpui/vendor/styles"))
            .expect("Linux cargo-packager lib/zinc-gpui/vendor/styles entry");
        let workspace_idx = norm
            .iter()
            .position(|p| p.ends_with("core/vendor/zotero/styles"))
            .expect("workspace vendor styles entry");
        assert!(macos_idx < workspace_idx);
        assert!(linux_idx < workspace_idx);
        assert!(packager_idx < workspace_idx);
    }

    /// Official styles that have no `<bibliography>` (the style itself only formats notes).
    const NO_BIBLIOGRAPHY: &[&str] = &["bluebook-law-review"];

    #[test]
    fn every_built_in_style_is_a_full_official_style() {
        let reg = StyleRegistry::bundled_only();
        for spec in BUILTIN_CATALOG {
            let raw = bundled_style_xml(spec.file)
                .unwrap_or_else(|| panic!("'{}' has no bundled file '{}'", spec.id, spec.file));
            // Licence: each file keeps its CC BY-SA attribution.
            assert!(
                raw.contains("<rights") && raw.contains("creativecommons.org/licenses/by-sa/3.0"),
                "'{}' lost its CC BY-SA <rights>",
                spec.id
            );
            // Independent styles list their authors (dependent ones only link to their parent).
            assert!(
                !raw.contains("<citation")
                    || raw.contains("<author>")
                    || raw.contains("<contributor>"),
                "'{}' lost its authors",
                spec.id
            );

            let (xml, locale) = reg
                .resolve_style(spec.id)
                .unwrap_or_else(|e| panic!("'{}': {e:#}", spec.id));
            assert!(xml.contains("<citation"), "'{}' has no <citation>", spec.id);
            assert!(
                xml.contains("<bibliography") || NO_BIBLIOGRAPHY.contains(&spec.id),
                "'{}' has no <bibliography>",
                spec.id
            );
            assert!(!locale.is_empty());
            let inner = reg.inner.read().unwrap();
            let entry = inner.styles.get(spec.id).expect("catalogue entry");
            assert!(
                !entry.title.is_empty() && entry.title != spec.id,
                "'{}' has no title",
                spec.id
            );
            assert!(matches!(
                entry.category.as_str(),
                "author-date" | "numeric" | "note"
            ));
        }
        // Every bundled file is used by the catalogue or is the parent of a bundled dependent.
        for (file, xml) in BUNDLED_STYLES {
            let used = BUILTIN_CATALOG.iter().any(|s| s.file == *file)
                || BUNDLED_STYLES
                    .iter()
                    .any(|(_, x)| extract_independent_parent(x).as_deref() == Some(*file));
            assert!(used, "bundled file '{file}' is not used");
            assert!(xml.contains("<style"), "'{file}' is not a CSL style");
        }
    }

    #[test]
    fn note_styles_carry_ibid_and_subsequent_rules() {
        let reg = StyleRegistry::bundled_only();
        for id in [
            "chicago-note-bibliography",
            "chicago-notes-bibliography",
            "oscola",
            "modern-humanities-research-association",
            "turabian-fullnote-bibliography",
            "bluebook-law-review",
        ] {
            let (xml, _) = reg.resolve_style(id).unwrap();
            assert!(xml.contains("class=\"note\""), "'{id}' is not a note style");
            assert!(xml.contains("position=\"ibid"), "'{id}' has no ibid rule");
        }
        let (full, _) = reg.resolve_style("chicago-notes-bibliography").unwrap();
        assert!(
            full.contains("position=\"subsequent\""),
            "full notes shorten later notes"
        );
    }

    #[test]
    fn dependent_and_renamed_styles_resolve_to_their_official_parent() {
        let reg = StyleRegistry::bundled_only();
        let id_of = |style: &str| {
            let (xml, _) = reg
                .resolve_style(style)
                .unwrap_or_else(|e| panic!("'{style}': {e:#}"));
            extract_style_id(&xml).unwrap_or_default()
        };
        assert!(id_of("jama").ends_with("/american-medical-association"));
        assert!(id_of("plos-one").ends_with("/plos"));
        assert!(id_of("turabian-fullnote-bibliography")
            .ends_with("/chicago-notes-bibliography-subsequent-author-title-17th-edition"));
        // Official (renamed) ids and old aliases reach the same files.
        assert!(id_of("chicago-shortened-notes-bibliography")
            .ends_with("/chicago-shortened-notes-bibliography"));
        assert!(
            id_of("chicago-note-bibliography").ends_with("/chicago-shortened-notes-bibliography")
        );
        assert!(id_of("chicago-fullnote-bibliography").ends_with("/chicago-notes-bibliography"));
        assert!(id_of("mhra-notes").ends_with("/mhra-notes"));
        assert!(id_of("vancouver").ends_with("/nlm-citation-sequence"));
        // A dependent style's own default locale wins over its parent's.
        assert_eq!(reg.resolve_style("plos-one").unwrap().1, "en-US");
        assert_eq!(reg.resolve_style("oscola").unwrap().1, "en-GB");
    }

    #[test]
    fn locale_xml_gives_the_requested_official_locale() {
        let reg = StyleRegistry::bundled_only();
        let lang_of = |lang: &str| {
            let xml = reg.locale_xml(lang);
            let start = xml.find("xml:lang=\"").expect("xml:lang") + 10;
            xml[start..start + xml[start..].find('"').unwrap()].to_owned()
        };
        assert_eq!(lang_of("en-US"), "en-US");
        assert_eq!(lang_of("en-GB"), "en-GB");
        assert_eq!(lang_of("de-DE"), "de-DE");
        assert_eq!(lang_of("pt-BR"), "pt-BR");
        assert_eq!(lang_of("zh-CN"), "zh-CN");
        // No file of its own: the language's main dialect.
        assert_eq!(lang_of("fr-BE"), "fr-FR");
        assert_eq!(lang_of("xx-YY"), "en-US");
        // The official US locale, not a short stand-in.
        assert!(reg
            .locale_xml("en-US")
            .contains("<term name=\"retrieved\">"));
        assert!(reg.all_locales_map().contains_key("en-US"));
    }

    #[test]
    fn user_styles_dir_ends_with_styles() {
        let dir = user_styles_dir();
        assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("styles"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn repo_style_cache_enforces_byte_budget_and_singleflight() {
        use quick_cache::Weighter as _;
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let sample_csl = |idx: usize| -> String {
            let pad = "x".repeat(300);
            format!(
                "<style xmlns=\"http://purl.org/net/xbiblio/csl\"><info><title>Style {idx}</title></info><!-- {pad} --></style>"
            )
        };

        // Weighter invariant: never returns 0 even for empty strings.
        let empty_entry = CachedRepoStyle {
            fetched_at: std::time::Instant::now(),
            xml: String::new(),
        };
        assert_eq!(RepoStyleWeighter.weight(&String::new(), &empty_entry), 1);

        // Byte-weighted eviction keeps total weight within budget.
        let budget = 1_024u64;
        let cache = quick_cache::sync::Cache::with_weighter(4, budget, RepoStyleWeighter);
        for i in 0..6 {
            let xml = sample_csl(i);
            let res = repo_style_xml_in_cache(
                &cache,
                REPO_STYLE_CACHE_TTL,
                &format!("style-{i}"),
                || Ok(xml.clone()),
            );
            assert_eq!(res.as_deref(), Ok(xml.as_str()));
        }
        assert!(
            cache.weight() <= budget,
            "weight {} exceeded {budget}",
            cache.weight()
        );
        assert!(cache.len() < 6, "expected eviction under 1 KiB budget");

        // Invalid XML is rejected and never cached.
        let bad = repo_style_xml_in_cache(&cache, REPO_STYLE_CACHE_TTL, "bad-style", || {
            Ok("not valid csl".to_owned())
        });
        assert!(bad.is_err());
        assert!(cache.get("bad-style").is_none());

        // Singleflight: concurrent threads requesting the same style coalesce into one download.
        let sf_cache = quick_cache::sync::Cache::with_weighter(8, 64 * 1024, RepoStyleWeighter);
        let downloads = AtomicUsize::new(0);
        let expected_xml = sample_csl(99);
        let threads = 8;
        let barrier = Barrier::new(threads);

        let sf_cache_ref = &sf_cache;
        let downloads_ref = &downloads;
        let expected_xml_ref = &expected_xml;
        let barrier_ref = &barrier;

        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(threads);
            for t in 0..threads {
                let id = if t % 2 == 0 { "Nature" } else { "nature" };
                handles.push(s.spawn(move || {
                    barrier_ref.wait();
                    repo_style_xml_in_cache(sf_cache_ref, REPO_STYLE_CACHE_TTL, id, || {
                        downloads_ref.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(25));
                        Ok(expected_xml_ref.clone())
                    })
                }));
            }
            for h in handles {
                let got = h.join().expect("worker thread").expect("csl xml");
                assert_eq!(got, expected_xml);
            }
        });
        assert_eq!(
            downloads.load(Ordering::SeqCst),
            1,
            "concurrent preview/install requests must share one download"
        );

        // Subsequent fresh lookup hits cache without downloading again.
        let cached = repo_style_xml_in_cache(&sf_cache, REPO_STYLE_CACHE_TTL, "NATURE", || {
            downloads.fetch_add(1, Ordering::SeqCst);
            Ok(expected_xml.clone())
        })
        .expect("cached hit");
        assert_eq!(cached, expected_xml);
        assert_eq!(downloads.load(Ordering::SeqCst), 1);

        // Expired entry (Duration::ZERO TTL) is evicted and re-fetched once.
        let refreshed = repo_style_xml_in_cache(&sf_cache, Duration::ZERO, "nature", || {
            downloads.fetch_add(1, Ordering::SeqCst);
            Ok(expected_xml.clone())
        })
        .expect("refreshed hit");
        assert_eq!(refreshed, expected_xml);
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn validate_style_handles_zotero_uris_and_rejects_missing_or_unusable_styles() {
        let reg = StyleRegistry::bundled_only();
        assert!(reg.validate_style("apa", None).expect("bundled apa"));
        assert!(
            reg.validate_style("http://www.zotero.org/styles/apa", None)
                .expect("http zotero URI")
        );
        assert!(
            reg.validate_style("https://www.zotero.org/styles/apa", Some("de-DE"))
                .expect("https zotero URI")
        );
        assert!(
            !reg.validate_style("bluebook-law-review", None)
                .expect("note-only bluebook")
        );

        assert!(reg.validate_style("nonexistent-style-xyz", None).is_err());
        assert!(
            reg.validate_style("https://www.zotero.org/styles/nonexistent-style-xyz", None)
                .is_err()
        );
        // Inline XML with no `<citation>` and no `independent-parent` is unusable.
        let no_citation =
            r#"<style xmlns="http://purl.org/net/xbiblio/csl"><info><title>Broken</title></info></style>"#;
        assert!(reg.validate_style(no_citation, None).is_err());
    }
}
