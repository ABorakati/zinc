//! Discovery, catalogue, custom installer, and loading of `citeproc_commonjs.js`,
//! CSL styles, and CSL locales.

use std::collections::{BTreeMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::env;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Zotero Style Repository index URL (~10,000 CSL styles).
pub const ZOTERO_STYLES_INDEX_URL: &str = "https://www.zotero.org/styles-files/styles.json";

/// Base URL for downloading an individual `.csl` file from the Zotero Style Repository.
pub const ZOTERO_STYLE_DOWNLOAD_BASE: &str = "https://www.zotero.org/styles/";

/// Cached Zotero Style Repository index lifetime (24 hours).
#[cfg(not(target_arch = "wasm32"))]
const REPO_INDEX_TTL_SECS: u64 = 24 * 60 * 60;

#[cfg(target_arch = "wasm32")]
const BUNDLED_APA_CSL: &str = include_str!("../../../../core/test/cite/fixtures/apa.csl");

#[cfg(target_arch = "wasm32")]
const BUNDLED_VANCOUVER_CSL: &str =
    include_str!("../../../../core/test/cite/fixtures/vancouver.csl");

#[cfg(target_arch = "wasm32")]
const BUNDLED_LOCALE_EN_US_XML: &str =
    include_str!("../../../../core/test/cite/fixtures/locales-en-US.xml");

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

/// Discover `citeproc_commonjs.js` on disk.
///
/// Search order:
/// 1. `ZN_CITEPROC_JS` environment variable
/// 2. Packaged app/install vendor directories relative to the executable:
///    - `<exe_dir>/../Resources/vendor/` (macOS `.app` bundle)
///    - `<exe_dir>/../share/zinc/vendor/` (Linux install prefix)
///    - `<exe_dir>/vendor/` (Windows / portable bundle)
/// 3. Workspace `core/node_modules/citeproc/citeproc_commonjs.js` (via CWD ancestors and `CARGO_MANIFEST_DIR`)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn discover_citeproc_js() -> Option<PathBuf> {
    if let Ok(p) = env::var("ZN_CITEPROC_JS") {
        let candidate = PathBuf::from(p.trim());
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for rel in [
                "../Resources/vendor/citeproc_commonjs.js",
                "../Resources/vendor/citeproc/citeproc_commonjs.js",
                "../share/zinc/vendor/citeproc_commonjs.js",
                "../share/zinc/vendor/citeproc/citeproc_commonjs.js",
                "vendor/citeproc_commonjs.js",
                "vendor/citeproc/citeproc_commonjs.js",
            ] {
                let candidate = exe_dir.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors().take(6) {
            let candidate = ancestor.join("core/node_modules/citeproc/citeproc_commonjs.js");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let manifest_rel = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../core/node_modules/citeproc/citeproc_commonjs.js");
    if manifest_rel.is_file() {
        return Some(manifest_rel);
    }

    None
}

/// Platform configuration directory for Zinc GPUI (parent of `styles/`).
fn app_config_dir() -> PathBuf {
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

/// Folder for first-use QuickJS bytecode caches (app cache area, never the library folder).
/// `ZN_JS_CACHE_DIR` overrides it; set it to `off`, `0` or empty to disable the cache.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn js_bytecode_cache_dir() -> Option<PathBuf> {
    if let Ok(custom) = env::var("ZN_JS_CACHE_DIR") {
        let t = custom.trim();
        return match t {
            "" | "off" | "0" => None,
            _ => Some(PathBuf::from(t)),
        };
    }
    Some(app_config_dir().join("cache"))
}

/// Per-install secret that authenticates bytecode cache files (see `js_bytecode`). It lives in the
/// app config area, outside the cache folder; with `ZN_JS_CACHE_DIR` set it sits in that folder.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn js_bytecode_secret_path() -> PathBuf {
    if let Ok(custom) = env::var("ZN_JS_CACHE_DIR") {
        let t = custom.trim();
        if !matches!(t, "" | "off" | "0") {
            return PathBuf::from(t).join("js-cache.key");
        }
    }
    app_config_dir().join("js-cache.key")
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
        dep_a
            .cmp(dep_b)
            .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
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
pub fn fetch_or_load_repo_index(force_refresh: bool) -> std::result::Result<Vec<RepoStyleEntry>, String> {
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
        .map(|spec| RepoStyleEntry {
            id: spec.id.to_owned(),
            title: spec.title.to_owned(),
            format: spec.category.to_owned(),
            fields: spec
                .keywords
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            updated: None,
            installed: true,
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

/// Download a `.csl` style from `https://www.zotero.org/styles/{id}`, validate its XML,
/// install it into `user_styles_dir()/{id}.csl`, and return its `StyleCatalogEntry`.
///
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
    let url = format!("{ZOTERO_STYLE_DOWNLOAD_BASE}{trimmed}");

    let mut resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("Could not download style '{trimmed}' from zotero.org: {e}"))?;
    let xml = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed to read style '{trimmed}' response: {e}"))?;

    let entry = install_csl_xml_to_dir(trimmed, &xml, &target_dir)?;

    // If this is a dependent journal style, also fetch its independent parent so formatting works.
    if let Some(parent_id) = extract_independent_parent(&xml) {
        let parent_slug = sanitize_style_slug(&parent_id);
        if !parent_slug.is_empty()
            && parent_slug != entry.id
            && !target_dir.join(format!("{parent_slug}.csl")).is_file()
        {
            let parent_url = format!("{ZOTERO_STYLE_DOWNLOAD_BASE}{parent_slug}");
            if let Ok(mut parent_resp) = agent.get(&parent_url).call() {
                if let Ok(parent_xml) = parent_resp.body_mut().read_to_string() {
                    let _ = install_csl_xml_to_dir(&parent_slug, &parent_xml, &target_dir);
                }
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
        fs::write(&dest, &xml).map_err(|e| {
            format!(
                "Failed to write CSL style to '{}': {e}",
                dest.display()
            )
        })?;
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
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.') && !prev_dash && !out.is_empty()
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
    pub xml: String,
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

#[derive(Debug, Clone)]
pub(crate) struct StyleRegistry {
    styles: BTreeMap<String, StyleRecord>,
    locales: BTreeMap<String, String>,
    ordered_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
enum TemplateKind {
    Apa,
    Vancouver,
    Ieee,
    ChicagoAuthorDate,
    Mla,
    Harvard,
    NumericBracket,
    NumericSuperscript,
    NoteBibliography,
}

struct BuiltinStyleSpec {
    id: &'static str,
    title: &'static str,
    category: &'static str,
    keywords: &'static str,
    template: TemplateKind,
}

const BUILTIN_CATALOG: &[BuiltinStyleSpec] = &[
    BuiltinStyleSpec {
        id: "apa",
        title: "American Psychological Association 7th edition",
        category: "author-date",
        keywords: "apa apa7 psychology social science",
        template: TemplateKind::Apa,
    },
    BuiltinStyleSpec {
        id: "vancouver",
        title: "Vancouver",
        category: "numeric",
        keywords: "vancouver icmje biomedical medicine",
        template: TemplateKind::Vancouver,
    },
    BuiltinStyleSpec {
        id: "ieee",
        title: "IEEE",
        category: "numeric",
        keywords: "ieee engineering computer science bracket",
        template: TemplateKind::Ieee,
    },
    BuiltinStyleSpec {
        id: "chicago-author-date",
        title: "Chicago Manual of Style 17th edition (author-date)",
        category: "author-date",
        keywords: "chicago cmos author-date",
        template: TemplateKind::ChicagoAuthorDate,
    },
    BuiltinStyleSpec {
        id: "chicago-note-bibliography",
        title: "Chicago Manual of Style 17th edition (note)",
        category: "note",
        keywords: "chicago cmos notes bibliography footnote humanities history",
        template: TemplateKind::NoteBibliography,
    },
    BuiltinStyleSpec {
        id: "nature",
        title: "Nature",
        category: "numeric",
        keywords: "nature springer science superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "science",
        title: "Science",
        category: "numeric",
        keywords: "science aaas",
        template: TemplateKind::Vancouver,
    },
    BuiltinStyleSpec {
        id: "the-lancet",
        title: "The Lancet",
        category: "numeric",
        keywords: "lancet medicine clinical superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "bmj",
        title: "BMJ",
        category: "numeric",
        keywords: "bmj british medical journal medicine superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "new-england-journal-of-medicine",
        title: "New England Journal of Medicine (NEJM)",
        category: "numeric",
        keywords: "nejm new england journal medicine superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "jama",
        title: "JAMA (Journal of the American Medical Association)",
        category: "numeric",
        keywords: "jama ama medicine superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "cell",
        title: "Cell",
        category: "author-date",
        keywords: "cell press biology life sciences",
        template: TemplateKind::Apa,
    },
    BuiltinStyleSpec {
        id: "plos-one",
        title: "PLOS ONE",
        category: "numeric",
        keywords: "plos public library of science open access bracket",
        template: TemplateKind::NumericBracket,
    },
    BuiltinStyleSpec {
        id: "mla",
        title: "Modern Language Association 9th edition",
        category: "author-date",
        keywords: "mla mla9 literature humanities",
        template: TemplateKind::Mla,
    },
    BuiltinStyleSpec {
        id: "harvard-cite-them-right",
        title: "Cite Them Right 12th edition - Harvard",
        category: "author-date",
        keywords: "harvard cite them right uk",
        template: TemplateKind::Harvard,
    },
    BuiltinStyleSpec {
        id: "springer-basic-author-date",
        title: "Springer - Basic (author-date)",
        category: "author-date",
        keywords: "springer basic author-date",
        template: TemplateKind::ChicagoAuthorDate,
    },
    BuiltinStyleSpec {
        id: "elsevier-vancouver",
        title: "Elsevier - Vancouver",
        category: "numeric",
        keywords: "elsevier vancouver numeric bracket",
        template: TemplateKind::NumericBracket,
    },
    BuiltinStyleSpec {
        id: "elsevier-harvard",
        title: "Elsevier - Harvard (with titles)",
        category: "author-date",
        keywords: "elsevier harvard author-date",
        template: TemplateKind::Harvard,
    },
    BuiltinStyleSpec {
        id: "american-chemical-society",
        title: "American Chemical Society (ACS)",
        category: "numeric",
        keywords: "acs chemistry superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "american-institute-of-physics",
        title: "American Institute of Physics 4th edition (AIP)",
        category: "numeric",
        keywords: "aip physics superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "american-mathematical-society",
        title: "American Mathematical Society (AMS)",
        category: "numeric",
        keywords: "ams mathematics math bracket",
        template: TemplateKind::NumericBracket,
    },
    BuiltinStyleSpec {
        id: "royal-society-of-chemistry",
        title: "Royal Society of Chemistry",
        category: "numeric",
        keywords: "royal society rsc chemistry superscript",
        template: TemplateKind::NumericSuperscript,
    },
    BuiltinStyleSpec {
        id: "oscola",
        title: "Oxford University Standard for Citation of Legal Authorities (OSCOLA)",
        category: "note",
        keywords: "oscola oxford law legal footnote",
        template: TemplateKind::NoteBibliography,
    },
    BuiltinStyleSpec {
        id: "bluebook-law-review",
        title: "Bluebook Law Review",
        category: "note",
        keywords: "bluebook law legal footnote us",
        template: TemplateKind::NoteBibliography,
    },
    BuiltinStyleSpec {
        id: "modern-humanities-research-association",
        title: "Modern Humanities Research Association 3rd edition (MHRA)",
        category: "note",
        keywords: "mhra humanities literature footnote uk",
        template: TemplateKind::NoteBibliography,
    },
    BuiltinStyleSpec {
        id: "turabian-fullnote-bibliography",
        title: "Turabian 8th edition (full note)",
        category: "note",
        keywords: "turabian chicago note footnote bibliography",
        template: TemplateKind::NoteBibliography,
    },
    BuiltinStyleSpec {
        id: "pnas",
        title: "Proceedings of the National Academy of Sciences (PNAS)",
        category: "numeric",
        keywords: "pnas science multidisciplinary",
        template: TemplateKind::Vancouver,
    },
    BuiltinStyleSpec {
        id: "frontiers",
        title: "Frontiers Journals",
        category: "author-date",
        keywords: "frontiers open access neuroscience biology",
        template: TemplateKind::Harvard,
    },
    BuiltinStyleSpec {
        id: "mdpi",
        title: "Multidisciplinary Digital Publishing Institute (MDPI)",
        category: "numeric",
        keywords: "mdpi open access bracket",
        template: TemplateKind::NumericBracket,
    },
    BuiltinStyleSpec {
        id: "american-sociological-association",
        title: "American Sociological Association 6th edition (ASA)",
        category: "author-date",
        keywords: "asa sociology social science",
        template: TemplateKind::ChicagoAuthorDate,
    },
    BuiltinStyleSpec {
        id: "american-political-science-association",
        title: "American Political Science Association (APSA)",
        category: "author-date",
        keywords: "apsa political science politics",
        template: TemplateKind::ChicagoAuthorDate,
    },
    BuiltinStyleSpec {
        id: "american-anthropological-association",
        title: "American Anthropological Association (AAA)",
        category: "author-date",
        keywords: "aaa anthropology social science",
        template: TemplateKind::ChicagoAuthorDate,
    },
    BuiltinStyleSpec {
        id: "din-1505-2",
        title: "DIN 1505-2 (author-date, German)",
        category: "author-date",
        keywords: "din 1505 german deutschland standard",
        template: TemplateKind::Apa,
    },
    BuiltinStyleSpec {
        id: "associacao-brasileira-de-normas-tecnicas",
        title: "ABNT (Associação Brasileira de Normas Técnicas)",
        category: "author-date",
        keywords: "abnt brazil brazilian portuguese standard",
        template: TemplateKind::Apa,
    },
    BuiltinStyleSpec {
        id: "china-national-standard-gb-t-7714-2015-numeric",
        title: "China National Standard GB/T 7714-2015 (numeric)",
        category: "numeric",
        keywords: "gb/t 7714 gbt7714 china chinese standard bracket",
        template: TemplateKind::NumericBracket,
    },
    BuiltinStyleSpec {
        id: "american-medical-association",
        title: "American Medical Association 11th edition (AMA)",
        category: "numeric",
        keywords: "ama medicine clinical superscript",
        template: TemplateKind::NumericSuperscript,
    },
];

impl StyleRegistry {
    /// Load built-in 36+ academic CSL styles, override with real `.csl` files discovered from
    /// `core/vendor/zotero/styles/`, `core/test/cite/fixtures/`, and user style directories
    /// (including `%APPDATA%/zotero-next-gpui/styles/`), and load CSL locales.
    pub fn load() -> Self {
        let mut styles: BTreeMap<String, StyleRecord> = BTreeMap::new();
        let mut locales: BTreeMap<String, String> = BTreeMap::new();

        // 1. Seed all 36 built-in academic styles so every catalogue entry works offline in both
        //    citeproc-js and Hayagriva.
        for spec in BUILTIN_CATALOG {
            let xml = build_template_xml(spec.id, spec.title, spec.category, spec.template);
            styles.insert(
                spec.id.to_owned(),
                StyleRecord {
                    id: spec.id.to_owned(),
                    title: spec.title.to_owned(),
                    category: spec.category.to_owned(),
                    keywords: spec.keywords.to_owned(),
                    default_locale: extract_default_locale(&xml)
                        .unwrap_or_else(|| "en-US".to_owned()),
                    xml,
                    is_custom: false,
                    path: None,
                },
            );
        }
        locales.insert("en-US".to_owned(), FALLBACK_LOCALE_EN_US.to_owned());

        // 2. Scan bundled vendor/fixture directories and user style directories (later take priority).
        #[cfg(not(target_arch = "wasm32"))]
        for (dir, is_user_dir) in candidate_style_dirs() {
            load_styles_and_locales_from_dir(&dir, is_user_dir, &mut styles, &mut locales);
        }

        // 2 (wasm32). Override core styles and locale with compiled-in fixture XML.
        #[cfg(target_arch = "wasm32")]
        load_bundled_wasm_fixtures(&mut styles, &mut locales);

        // 3. Build stable display ordering: built-in catalogue order first, then any extra styles.
        let mut ordered_ids = Vec::with_capacity(styles.len());
        for spec in BUILTIN_CATALOG {
            if styles.contains_key(spec.id) {
                ordered_ids.push(spec.id.to_owned());
            }
        }
        for id in styles.keys() {
            if !ordered_ids.iter().any(|existing| existing == id) {
                ordered_ids.push(id.clone());
            }
        }

        Self {
            styles,
            locales,
            ordered_ids,
        }
    }

    pub fn available_styles(&self) -> Vec<(String, String)> {
        self.ordered_ids
            .iter()
            .filter_map(|id| self.styles.get(id))
            .map(|rec| (rec.id.clone(), rec.title.clone()))
            .collect()
    }

    pub fn catalog_entries(&self) -> Vec<StyleCatalogEntry> {
        self.ordered_ids
            .iter()
            .filter_map(|id| self.styles.get(id))
            .map(StyleRecord::to_catalog_entry)
            .collect()
    }

    pub fn search_styles(&self, query: &str, category: Option<&str>) -> Vec<StyleCatalogEntry> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let normalized_cat = category
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty() && c != "all");

        self.ordered_ids
            .iter()
            .filter_map(|id| self.styles.get(id))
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
    pub fn resolve_style(&self, style_id: &str) -> Result<(String, String)> {
        self.resolve_style_depth(style_id, 0)
    }

    fn resolve_style_depth(&self, style_id: &str, depth: usize) -> Result<(String, String)> {
        if depth > 3 {
            bail!("CSL style '{style_id}' has too many independent-parent indirections");
        }
        let trimmed = style_id.trim();
        if trimmed.is_empty() {
            return self.resolve_style_depth("apa", depth + 1);
        }
        if trimmed.starts_with('<') {
            let loc = extract_default_locale(trimmed).unwrap_or_else(|| "en-US".to_owned());
            if !trimmed.contains("<citation") {
                if let Some(parent) = extract_independent_parent(trimmed) {
                    if let Ok((parent_xml, parent_loc)) = self.resolve_style_depth(&parent, depth + 1)
                    {
                        let chosen_loc = extract_default_locale(trimmed).unwrap_or(parent_loc);
                        return Ok((parent_xml, chosen_loc));
                    }
                }
            }
            return Ok((trimmed.to_owned(), loc));
        }

        let normalized = trimmed
            .strip_suffix(".csl")
            .unwrap_or(trimmed)
            .to_ascii_lowercase();

        // Check user styles directory dynamically first so newly installed `.csl` files work
        // immediately without restarting the runtime.
        if let Some((xml, loc)) = load_dynamic_user_style(&normalized) {
            let parent = if xml.contains("<citation") {
                None
            } else {
                extract_independent_parent(&xml)
            };
            match parent {
                Some(parent) => {
                    if let Ok((parent_xml, parent_loc)) = self.resolve_style_depth(&parent, depth + 1)
                    {
                        let chosen_loc = extract_default_locale(&xml).unwrap_or(parent_loc);
                        return Ok((parent_xml, chosen_loc));
                    }
                    // A dependent style (e.g. Zotero's `plos-one.csl`) only points at its parent
                    // and cannot format anything on its own. Its parent is not installed, so fall
                    // through to the bundled style of the same name instead of returning it.
                }
                None => return Ok((xml, loc)),
            }
        }

        if let Some(rec) = self.styles.get(&normalized) {
            if !rec.xml.contains("<citation") {
                if let Some(parent) = extract_independent_parent(&rec.xml) {
                    if let Ok((parent_xml, parent_loc)) = self.resolve_style_depth(&parent, depth + 1)
                    {
                        let chosen_loc = extract_default_locale(&rec.xml).unwrap_or(parent_loc);
                        return Ok((parent_xml, chosen_loc));
                    }
                    bail!(
                        "CSL style '{normalized}' is based on '{parent}', which is not installed"
                    );
                }
            }
            return Ok((rec.xml.clone(), rec.default_locale.clone()));
        }

        // Common aliases & short abbreviations
        let alias = match normalized.as_str() {
            "apa7" | "apa-7" | "american-psychological-association" => Some("apa"),
            "chicago" => Some("chicago-author-date"),
            "chicago-note" | "chicago-notes" | "chicago-fullnote-bibliography" => {
                Some("chicago-note-bibliography")
            }
            "harvard" => Some("harvard-cite-them-right"),
            "modern-language-association" | "mla9" | "mla-9" => Some("mla"),
            "lancet" => Some("the-lancet"),
            "nejm" => Some("new-england-journal-of-medicine"),
            "plos" => Some("plos-one"),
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
            // alias's name (e.g. Zotero's `plos-one.csl` for "plos") is followed to its parent,
            // or replaced by the bundled style, instead of being returned as-is.
            return self.resolve_style_depth(target, depth + 1);
        }

        bail!("unknown CSL style '{style_id}'")
    }

    pub fn locale_xml(&self, lang: &str) -> &str {
        self.locales
            .get(lang)
            .or_else(|| self.locales.get("en-US"))
            .map(String::as_str)
            .unwrap_or(FALLBACK_LOCALE_EN_US)
    }

    pub fn all_locales_map(&self) -> std::collections::HashMap<String, String> {
        self.locales
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

#[cfg(target_arch = "wasm32")]
fn load_bundled_wasm_fixtures(
    styles: &mut BTreeMap<String, StyleRecord>,
    locales: &mut BTreeMap<String, String>,
) {
    for (id, xml) in [("apa", BUNDLED_APA_CSL), ("vancouver", BUNDLED_VANCOUVER_CSL)] {
        if xml.contains("<style") {
            let title = extract_style_title(xml).unwrap_or_else(|| id.to_owned());
            let default_locale =
                extract_default_locale(xml).unwrap_or_else(|| "en-US".to_owned());
            let existing = styles.get(id);
            let category = extract_style_category_explicit(xml)
                .or_else(|| existing.map(|e| e.category.clone()))
                .unwrap_or_else(|| infer_style_category(xml));
            let keywords = existing
                .map(|e| e.keywords.clone())
                .unwrap_or_else(|| id.replace('-', " "));
            styles.insert(
                id.to_owned(),
                StyleRecord {
                    id: id.to_owned(),
                    title,
                    category,
                    keywords,
                    xml: xml.to_owned(),
                    default_locale,
                    is_custom: false,
                    path: None,
                },
            );
        }
    }
    if BUNDLED_LOCALE_EN_US_XML.contains("<locale") {
        locales.insert("en-US".to_owned(), BUNDLED_LOCALE_EN_US_XML.to_owned());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_dynamic_user_style(normalized_id: &str) -> Option<(String, String)> {
    let candidate = user_styles_dir().join(format!("{normalized_id}.csl"));
    if !candidate.is_file() {
        return None;
    }
    let xml = fs::read_to_string(&candidate).ok()?;
    if !xml.contains("<style") {
        return None;
    }
    let loc = extract_default_locale(&xml).unwrap_or_else(|| "en-US".to_owned());
    Some((xml, loc))
}

#[cfg(target_arch = "wasm32")]
fn load_dynamic_user_style(_normalized_id: &str) -> Option<(String, String)> {
    None
}

/// Candidate bundled style/locale directories in priority search order:
/// 1. `<exe_dir>/../Resources/vendor/` (macOS `.app` bundle)
/// 2. `<exe_dir>/../share/zinc/vendor/` (Linux install prefix)
/// 3. `<exe_dir>/vendor/`, `<exe_dir>/styles`, `<exe_dir>/locales` (Windows / portable bundle)
/// 4. Workspace `core/vendor/zotero/styles` & `core/test/cite/fixtures` fallback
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

    // 2. Workspace vendor & fixture fallback.
    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors().take(6) {
            push_unique(ancestor.join("core/vendor/zotero/styles"));
            push_unique(ancestor.join("core/test/cite/fixtures"));
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    push_unique(manifest_dir.join("../../../core/vendor/zotero/styles"));
    push_unique(manifest_dir.join("../../../core/test/cite/fixtures"));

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
    if let Ok(profile) = env::var("USERPROFILE").or_else(|_| env::var("HOME")) {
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
    if let Ok(appdata) = env::var("APPDATA") {
        let base = PathBuf::from(&appdata);
        push_unique(base.join("zinc/styles"), true);
        push_unique(base.join("zotero-next-gpui/styles"), true);
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        let base = PathBuf::from(&xdg);
        push_unique(base.join("zinc/styles"), true);
        push_unique(base.join("zotero-next-gpui/styles"), true);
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
                    if is_dependent && styles.get(&id).is_some_and(|e| e.xml.contains("<citation")) {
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
                            xml,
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

#[cfg(not(target_arch = "wasm32"))]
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

fn extract_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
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

fn escape_xml_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

// ---- Built-in CSL 1.0.2 template generator & en-US locale -------------------

fn build_template_xml(id: &str, title: &str, category: &str, kind: TemplateKind) -> String {
    let esc_title = escape_xml_text(title);
    let esc_id = escape_xml_text(id);
    let esc_cat = escape_xml_text(category);
    match kind {
        TemplateKind::Apa => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" and="symbol" initialize-with=". " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="symbol" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="issued">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="3" et-al-use-first="1" disambiguate-add-year-suffix="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <text macro="issued"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key macro="issued"/>
    </sort>
    <layout suffix=".">
      <group delimiter=" ">
        <text macro="author"/>
        <text macro="issued" prefix="(" suffix=")."/>
        <text variable="title" suffix="."/>
        <group delimiter=", ">
          <text variable="container-title" font-style="italic"/>
          <group>
            <text variable="volume" font-style="italic"/>
            <text variable="issue" prefix="(" suffix=")"/>
          </group>
          <text variable="page"/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::Vancouver => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name sort-separator=" " initialize-with="" name-as-sort-order="all" delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title"/>
        <group delimiter=" ">
          <text variable="container-title" form="short"/>
          <group delimiter=";">
            <date variable="issued">
              <date-part name="year"/>
            </date>
            <group>
              <text variable="volume"/>
              <text variable="issue" prefix="(" suffix=")"/>
              <text variable="page" prefix=":"/>
            </group>
          </group>
        </group>
        <text variable="DOI" prefix="doi:"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::Ieee => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name initialize-with=". " delimiter=", " and="text"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout prefix="[" suffix="]" delimiter=", ">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" prefix="[" suffix="] "/>
      <group delimiter=", ">
        <text macro="author"/>
        <text variable="title" quotes="true"/>
        <text variable="container-title" font-style="italic"/>
        <text variable="volume" prefix="vol. "/>
        <text variable="issue" prefix="no. "/>
        <text variable="page" prefix="pp. "/>
        <date variable="issued">
          <date-part name="year"/>
        </date>
        <text variable="DOI" prefix="doi: "/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::NumericBracket => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name sort-separator=" " initialize-with="" name-as-sort-order="all" delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout prefix="[" suffix="]" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title"/>
        <group delimiter=" ">
          <text variable="container-title" font-style="italic"/>
          <date variable="issued">
            <date-part name="year"/>
          </date>
          <group delimiter=":">
            <text variable="volume" font-weight="bold"/>
            <text variable="page"/>
          </group>
        </group>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::NumericSuperscript => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name sort-separator=", " initialize-with=". " name-as-sort-order="all" delimiter=", " and="symbol"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout vertical-align="sup" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <group delimiter=" ">
        <text macro="author"/>
        <text variable="title" suffix="."/>
        <text variable="container-title" font-style="italic"/>
        <text variable="volume" font-weight="bold" suffix=","/>
        <text variable="page"/>
        <date variable="issued" prefix="(" suffix=")">
          <date-part name="year"/>
        </date>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::ChicagoAuthorDate => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="first" and="text" sort-separator=", " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="year">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="4" et-al-use-first="1" disambiguate-add-year-suffix="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=" ">
        <text macro="author-short"/>
        <text macro="year"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key macro="year"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <text macro="author"/>
        <text macro="year"/>
        <text variable="title" quotes="true"/>
        <group delimiter=" ">
          <text variable="container-title" font-style="italic"/>
          <group>
            <text variable="volume"/>
            <text variable="issue" prefix=", no. "/>
          </group>
          <text variable="page" prefix=": "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::Mla => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="first" and="text" sort-separator=", " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <citation et-al-min="3" et-al-use-first="1">
    <layout prefix="(" suffix=")" delimiter="; ">
      <text macro="author-short"/>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title" quotes="true"/>
        <group delimiter=", ">
          <text variable="container-title" font-style="italic"/>
          <text variable="volume" prefix="vol. "/>
          <text variable="issue" prefix="no. "/>
          <date variable="issued">
            <date-part name="year"/>
          </date>
          <text variable="page" prefix="pp. "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::Harvard => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" and="text" sort-separator=", " initialize-with="." delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="year">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="4" et-al-use-first="1" disambiguate-add-year-suffix="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <text macro="year"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key macro="year"/>
    </sort>
    <layout suffix=".">
      <group delimiter=" ">
        <text macro="author"/>
        <text macro="year" prefix="(" suffix=")"/>
        <text variable="title" quotes="true" suffix=","/>
        <text variable="container-title" font-style="italic" suffix=","/>
        <group>
          <text variable="volume"/>
          <text variable="issue" prefix="(" suffix=")"/>
          <text variable="page" prefix=", pp. "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="Available at: https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
        TemplateKind::NoteBibliography => format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0" default-locale="en-US">
  <info>
    <title>{esc_title}</title>
    <id>http://www.zotero.org/styles/{esc_id}</id>
    <category citation-format="{esc_cat}"/>
    <updated>2025-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author-note">
    <names variable="author">
      <name and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-bib">
    <names variable="author">
      <name name-as-sort-order="first" and="text" sort-separator=", " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="year">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="4" et-al-use-first="1">
    <layout suffix="." delimiter="; ">
      <group delimiter=", ">
        <text macro="author-note"/>
        <text variable="title" quotes="true"/>
        <group delimiter=" ">
          <text variable="container-title" font-style="italic"/>
          <text variable="volume"/>
          <text variable="issue" prefix="no. "/>
          <text macro="year" prefix="(" suffix=")"/>
        </group>
        <text variable="page"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author-bib"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <text macro="author-bib"/>
        <text variable="title" quotes="true"/>
        <group delimiter=" ">
          <text variable="container-title" font-style="italic"/>
          <text variable="volume"/>
          <text variable="issue" prefix=", no. "/>
          <text macro="year" prefix="(" suffix=")"/>
          <text variable="page" prefix=": "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#
        ),
    }
}

const FALLBACK_LOCALE_EN_US: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<locale xmlns="http://purl.org/net/xbiblio/csl" version="1.0" xml:lang="en-US">
  <style-options punctuation-in-quote="true"/>
  <date form="text">
    <date-part name="month" suffix=" "/>
    <date-part name="day" suffix=", "/>
    <date-part name="year"/>
  </date>
  <date form="numeric">
    <date-part name="month" form="numeric-leading-zeros" suffix="/"/>
    <date-part name="day" form="numeric-leading-zeros" suffix="/"/>
    <date-part name="year"/>
  </date>
  <terms>
    <term name="and">and</term>
    <term name="and" form="symbol">&amp;</term>
    <term name="et-al">et al.</term>
    <term name="ibid">ibid.</term>
    <term name="in">in</term>
    <term name="no date">no date</term>
    <term name="no date" form="short">n.d.</term>
    <term name="page" form="short">
      <single>p.</single>
      <multiple>pp.</multiple>
    </term>
    <term name="edition" form="short">ed.</term>
    <term name="editor" form="short">
      <single>ed.</single>
      <multiple>eds.</multiple>
    </term>
    <term name="open-quote">&#8220;</term>
    <term name="close-quote">&#8221;</term>
    <term name="open-inner-quote">&#8216;</term>
    <term name="close-inner-quote">&#8217;</term>
    <term name="page-range-delimiter">&#8211;</term>
    <term name="month-01">January</term>
    <term name="month-02">February</term>
    <term name="month-03">March</term>
    <term name="month-04">April</term>
    <term name="month-05">May</term>
    <term name="month-06">June</term>
    <term name="month-07">July</term>
    <term name="month-08">August</term>
    <term name="month-09">September</term>
    <term name="month-10">October</term>
    <term name="month-11">November</term>
    <term name="month-12">December</term>
    <term name="month-01" form="short">Jan.</term>
    <term name="month-02" form="short">Feb.</term>
    <term name="month-03" form="short">Mar.</term>
    <term name="month-04" form="short">Apr.</term>
    <term name="month-05" form="short">May</term>
    <term name="month-06" form="short">Jun.</term>
    <term name="month-07" form="short">Jul.</term>
    <term name="month-08" form="short">Aug.</term>
    <term name="month-09" form="short">Sep.</term>
    <term name="month-10" form="short">Oct.</term>
    <term name="month-11" form="short">Nov.</term>
    <term name="month-12" form="short">Dec.</term>
  </terms>
</locale>"#;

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
        let workspace_idx = norm
            .iter()
            .position(|p| p.ends_with("core/vendor/zotero/styles"))
            .expect("workspace vendor styles entry");
        assert!(macos_idx < workspace_idx);
        assert!(linux_idx < workspace_idx);
    }

    #[test]
    fn user_styles_dir_ends_with_styles() {
        let dir = user_styles_dir();
        assert_eq!(dir.file_name().and_then(|s| s.to_str()), Some("styles"));
    }
}
