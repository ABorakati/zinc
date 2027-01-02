//! Zinc UI internationalisation (`zn-i18n`).
//!
//! Design goals:
//! - Zero frame-time overhead: compile-time [`MsgId`] enum, lock-free English fast path,
//!   zero-allocation fixed lookups (`SharedText`), pre-parsed template segments.
//! - First-class RTL support: CLDR 6-form plurals (Arabic), automatic Unicode bidi isolation
//!   around interpolated names and numbers in RTL locales, and locale-specific system font
//!   fallbacks without bundling CJK fonts.
//! - Safe data-only language packs: strict untrusted-input limits, forbidden control/bidi
//!   filtering, and `SecurityClass::Critical` protection for permission and deletion prompts.
//! - Test isolation: starts in English (`"en"`) regardless of the host OS locale unless the app
//!   entry point explicitly initialises from OS preferences or a test sets a locale.

pub mod locale;
pub mod messages;
pub mod pack;
pub mod plural;

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use serde::{Deserialize, Serialize};

pub use locale::{
    ENGLISH_LOCALE, detect_os_languages, fallback_chain, fallback_font_families, is_rtl_tag,
    normalize_locale_tag, parse_unix_locale_env, resolve_preferred_locale,
};
pub use messages::{MSG_SPECS, MsgId, MsgSpec, SecurityClass, msg_id_from_key};
pub use pack::{
    CatalogEntryJson, CompiledCatalog, LanguageInfo, LanguagePackManifestBlock,
    MAX_MANIFEST_JSON_BYTES, MAX_MESSAGE_BYTES, MAX_PACK_ENTRIES, MAX_PACK_JSON_BYTES,
    PackCatalogJson, PackCompileReport, PackError, PackTrust, PackWarning, ReviewStatus,
    build_english_catalog, build_pseudo_catalog, extract_placeholders,
    is_reserved_third_party_locale, pseudolocalize, resolve_pack_direction,
    validate_and_compile_pack, validate_message_string,
};
pub use plural::{PluralCategory, required_categories, select_cardinal};

/// Explicit saved preference value meaning "follow the OS / browser preferred language list".
///
/// Distinct from `None` (no choice saved), which keeps Zinc in English so that machine-translated
/// language packs never switch on by themselves.
pub const SYSTEM_LOCALE_PREF: &str = "system";

/// UI layout and reading direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextDir {
    #[default]
    Ltr,
    Rtl,
}

impl TextDir {
    #[inline]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }
}

/// Zero-allocation string handle returned by [`t`]: borrows `&'static str` for English and
/// English fallbacks, or cheap-clones an `Arc<str>` for loaded language packs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SharedText {
    Static(&'static str),
    Owned(Arc<str>),
}

impl SharedText {
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Owned(s) => s.as_ref(),
        }
    }
}

impl Deref for SharedText {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for SharedText {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for SharedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq<str> for SharedText {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SharedText {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl From<SharedText> for String {
    fn from(value: SharedText) -> Self {
        value.as_str().to_owned()
    }
}

/// Argument passed into [`tf`] or [`tp`].
#[derive(Debug, Clone, Copy)]
pub enum Arg<'a> {
    /// Free-form name/title/query text; isolated with `FSI`..`PDI` in RTL locales.
    Text(&'a str),
    /// Inherently left-to-right token (hostname, DOI, URL, path); isolated with `LRI`..`PDI` in RTL.
    Ltr(&'a str),
    /// Signed integer formatted with locale grouping.
    Int(i64),
    /// Unsigned integer formatted with locale grouping.
    UInt(u64),
    /// Floating-point number formatted with locale decimal separator and fixed fraction digits.
    Decimal(f64, usize),
}

impl<'a> From<&'a str> for Arg<'a> {
    #[inline]
    fn from(s: &'a str) -> Self {
        Self::Text(s)
    }
}

// -----------------------------------------------------------------------------
// Shipped built-in packs (embedded so desktop, tests, and wasm32 all work)
// -----------------------------------------------------------------------------

const ZH_HANS_JSON: &str =
    include_str!("../../../assets/locales/zh-Hans/locale/zh-Hans/ui.json");
const AR_JSON: &str = include_str!("../../../assets/locales/ar/locale/ar/ui.json");

struct RegisteredPack {
    info: LanguageInfo,
    source: PackSource,
}

enum PackSource {
    English,
    EmbeddedJson(&'static str),
    Pseudo { rtl: bool },
    DiskJson(String),
}

struct I18nRegistry {
    packs: BTreeMap<String, RegisteredPack>,
    os_languages: Vec<String>,
    /// User preference (`None` = no choice saved -> English, `Some("system")` = follow OS/browser
    /// language list, `Some("zh-Hans")` = explicit locale).
    selected_pref: Option<String>,
}

impl I18nRegistry {
    fn new() -> Self {
        let mut packs = BTreeMap::new();
        packs.insert(
            "en".to_owned(),
            RegisteredPack {
                info: LanguageInfo {
                    locale: "en".to_owned(),
                    native_name: "English".to_owned(),
                    english_name: "English".to_owned(),
                    direction: TextDir::Ltr,
                    trust: PackTrust::BuiltIn,
                    review_status: ReviewStatus::Reviewed,
                    plugin_id: None,
                    pack_name: None,
                },
                source: PackSource::English,
            },
        );
        packs.insert(
            "zh-Hans".to_owned(),
            RegisteredPack {
                info: LanguageInfo {
                    locale: "zh-Hans".to_owned(),
                    native_name: "简体中文".to_owned(),
                    english_name: "Simplified Chinese".to_owned(),
                    direction: TextDir::Ltr,
                    trust: PackTrust::BuiltIn,
                    review_status: ReviewStatus::MachineTranslated,
                    plugin_id: None,
                    pack_name: None,
                },
                source: PackSource::EmbeddedJson(ZH_HANS_JSON),
            },
        );
        packs.insert(
            "ar".to_owned(),
            RegisteredPack {
                info: LanguageInfo {
                    locale: "ar".to_owned(),
                    native_name: "العربية".to_owned(),
                    english_name: "Arabic".to_owned(),
                    direction: TextDir::Rtl,
                    trust: PackTrust::BuiltIn,
                    review_status: ReviewStatus::MachineTranslated,
                    plugin_id: None,
                    pack_name: None,
                },
                source: PackSource::EmbeddedJson(AR_JSON),
            },
        );
        packs.insert(
            "qps-ploc".to_owned(),
            RegisteredPack {
                info: LanguageInfo {
                    locale: "qps-ploc".to_owned(),
                    native_name: "Pseudo-Locale [Ëxpäñdëd]".to_owned(),
                    english_name: "Pseudo-Locale (Test)".to_owned(),
                    direction: TextDir::Ltr,
                    trust: PackTrust::BuiltIn,
                    review_status: ReviewStatus::Pseudo,
                    plugin_id: None,
                    pack_name: None,
                },
                source: PackSource::Pseudo { rtl: false },
            },
        );
        packs.insert(
            "qps-rtl".to_owned(),
            RegisteredPack {
                info: LanguageInfo {
                    locale: "qps-rtl".to_owned(),
                    native_name: "Pseudo-RTL (Mirrored)".to_owned(),
                    english_name: "Pseudo-RTL (Test)".to_owned(),
                    direction: TextDir::Rtl,
                    trust: PackTrust::BuiltIn,
                    review_status: ReviewStatus::Pseudo,
                    plugin_id: None,
                    pack_name: None,
                },
                source: PackSource::Pseudo { rtl: true },
            },
        );

        Self {
            packs,
            os_languages: Vec::new(),
            selected_pref: None,
        }
    }

    fn compile(&self, key: &str) -> Arc<CompiledCatalog> {
        let Some(entry) = self
            .packs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
        else {
            return Arc::new(build_english_catalog());
        };
        let cat = match &entry.source {
            PackSource::English => build_english_catalog(),
            PackSource::EmbeddedJson(raw) => {
                match validate_and_compile_pack(raw, entry.info.clone()) {
                    Ok(report) => report.catalog,
                    Err(_) => build_english_catalog(),
                }
            }
            PackSource::Pseudo { rtl } => build_pseudo_catalog(*rtl),
            PackSource::DiskJson(raw) => match validate_and_compile_pack(raw, entry.info.clone()) {
                Ok(report) => report.catalog,
                Err(_) => build_english_catalog(),
            },
        };
        Arc::new(cat)
    }
}

/// Lock-free fast path flag: `true` whenever the active catalogue is built-in English.
static IS_ENGLISH: AtomicBool = AtomicBool::new(true);
/// Monotonic counter bumped whenever the active language changes.
static GENERATION: AtomicU64 = AtomicU64::new(1);

static ACTIVE_CATALOG: OnceLock<RwLock<Arc<CompiledCatalog>>> = OnceLock::new();
static REGISTRY: OnceLock<RwLock<I18nRegistry>> = OnceLock::new();

fn active_lock() -> &'static RwLock<Arc<CompiledCatalog>> {
    ACTIVE_CATALOG.get_or_init(|| RwLock::new(Arc::new(build_english_catalog())))
}

fn registry_lock() -> &'static RwLock<I18nRegistry> {
    REGISTRY.get_or_init(|| RwLock::new(I18nRegistry::new()))
}

fn install_active_catalog(catalog: Arc<CompiledCatalog>) {
    let is_en = catalog.info.locale == ENGLISH_LOCALE
        && catalog.info.trust == PackTrust::BuiltIn
        && catalog.info.review_status == ReviewStatus::Reviewed;
    if let Ok(mut guard) = active_lock().write() {
        *guard = catalog;
    }
    IS_ENGLISH.store(is_en, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

// -----------------------------------------------------------------------------
// Public lookup API (hot path during rendering)
// -----------------------------------------------------------------------------

/// Look up a fixed UI string with zero parsing and zero heap allocation.
///
/// For English (the default), this does not even acquire a read lock.
#[inline]
pub fn t(id: MsgId) -> SharedText {
    if IS_ENGLISH.load(Ordering::Acquire) {
        return SharedText::Static(id.english());
    }
    match active_lock().read() {
        Ok(guard) => guard.get_fixed(id),
        Err(_) => SharedText::Static(id.english()),
    }
}

/// Format a parameterised UI string using pre-parsed segments and automatic bidi isolation.
pub fn tf(id: MsgId, args: &[(&str, Arg<'_>)]) -> String {
    match active_lock().read() {
        Ok(guard) => guard.format(id, args),
        Err(_) => id.english().to_owned(),
    }
}

/// Format a pluralised UI string using CLDR cardinal rules for `count`.
pub fn tp(id: MsgId, count: i64, args: &[(&str, Arg<'_>)]) -> String {
    match active_lock().read() {
        Ok(guard) => guard.format_plural(id, count, args),
        Err(_) => id.english().to_owned(),
    }
}

/// Obtain a handle to the active compiled catalogue (useful for batching many lookups).
#[inline]
pub fn current_catalog() -> Arc<CompiledCatalog> {
    match active_lock().read() {
        Ok(guard) => Arc::clone(&guard),
        Err(_) => Arc::new(build_english_catalog()),
    }
}

/// The active locale's canonical BCP-47 tag (e.g. `"en"`, `"zh-Hans"`, `"ar"`).
#[inline]
pub fn active_locale() -> SharedText {
    if IS_ENGLISH.load(Ordering::Acquire) {
        return SharedText::Static(ENGLISH_LOCALE);
    }
    match active_lock().read() {
        Ok(guard) => SharedText::Owned(Arc::from(guard.info.locale.as_str())),
        Err(_) => SharedText::Static(ENGLISH_LOCALE),
    }
}

/// The active UI text/layout direction.
#[inline]
pub fn active_dir() -> TextDir {
    if IS_ENGLISH.load(Ordering::Acquire) {
        return TextDir::Ltr;
    }
    match active_lock().read() {
        Ok(guard) => guard.info.direction,
        Err(_) => TextDir::Ltr,
    }
}

/// Whether the active UI language is right-to-left.
#[inline]
pub fn is_rtl() -> bool {
    active_dir().is_rtl()
}

/// Monotonic counter incremented every time the active language changes.
#[inline]
pub fn active_generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Fast lock-free check for whether the active UI language is canonical English.
#[inline]
pub fn is_english() -> bool {
    IS_ENGLISH.load(Ordering::Acquire)
}

/// Metadata for the currently active language.
pub fn active_language_info() -> LanguageInfo {
    match active_lock().read() {
        Ok(guard) => guard.info.clone(),
        Err(_) => build_english_catalog().info,
    }
}

// -----------------------------------------------------------------------------
// Locale selection, OS init, and language pack discovery
// -----------------------------------------------------------------------------

fn normalize_locale_pref(pref: Option<&str>) -> Option<String> {
    let trimmed = pref?.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.eq_ignore_ascii_case(SYSTEM_LOCALE_PREF) {
        Some(SYSTEM_LOCALE_PREF.to_owned())
    } else {
        Some(trimmed.to_owned())
    }
}

/// Set the OS preferred language list (called by desktop and web app entry points at startup,
/// never by default in unit/UI tests) and re-resolve if the user explicitly chose `"system"`.
pub fn set_os_languages(preferred: Vec<String>) -> LanguageInfo {
    let resolved = {
        let Ok(mut reg) = registry_lock().write() else {
            return active_language_info();
        };
        reg.os_languages = preferred;
        resolve_from_registry(&reg)
    };
    let catalog = match registry_lock().read() {
        Ok(reg) => reg.compile(&resolved),
        Err(_) => Arc::new(build_english_catalog()),
    };
    let info = catalog.info.clone();
    install_active_catalog(catalog);
    info
}

/// Detect the host OS or browser preferred languages and activate the best matching pack
/// according to `saved_pref` (`None` = no choice saved, stays English; `Some("system")` = follow
/// OS/browser languages; `Some(tag)` = explicit language).
pub fn init_from_os(saved_pref: Option<&str>) -> LanguageInfo {
    let os_langs = detect_os_languages();
    let normalized_pref = normalize_locale_pref(saved_pref);
    let resolved = {
        let Ok(mut reg) = registry_lock().write() else {
            return active_language_info();
        };
        reg.os_languages = os_langs;
        reg.selected_pref = normalized_pref;
        resolve_from_registry(&reg)
    };
    let catalog = match registry_lock().read() {
        Ok(reg) => reg.compile(&resolved),
        Err(_) => Arc::new(build_english_catalog()),
    };
    let info = catalog.info.clone();
    install_active_catalog(catalog);
    info
}

/// Switch the active UI language at runtime without restarting.
///
/// Pass `None` to clear the saved choice (stays English), `Some("system")` to follow the OS
/// preferred language list, or `Some(tag)` (such as `"en"`, `"zh-Hans"`, `"ar"`, `"qps-ploc"`,
/// `"qps-rtl"`).
pub fn set_locale_preference(pref: Option<&str>) -> LanguageInfo {
    let normalized_pref = normalize_locale_pref(pref);

    let resolved = {
        let Ok(mut reg) = registry_lock().write() else {
            return active_language_info();
        };
        reg.selected_pref = normalized_pref;
        resolve_from_registry(&reg)
    };

    let catalog = match registry_lock().read() {
        Ok(reg) => reg.compile(&resolved),
        Err(_) => Arc::new(build_english_catalog()),
    };
    let info = catalog.info.clone();
    install_active_catalog(catalog);
    info
}

fn find_builtin_pack_key(
    reg: &I18nRegistry,
    locale_tag: &str,
    include_pseudo: bool,
) -> Option<String> {
    for candidate in fallback_chain(locale_tag) {
        if let Some((key, _)) = reg.packs.iter().find(|(_, p)| {
            p.info.trust == PackTrust::BuiltIn
                && (include_pseudo || p.info.review_status != ReviewStatus::Pseudo)
                && p.info.locale.eq_ignore_ascii_case(&candidate)
        }) {
            return Some(key.clone());
        }
    }
    None
}

fn find_matching_pack_key(
    reg: &I18nRegistry,
    locale_tag: &str,
    include_pseudo: bool,
) -> Option<String> {
    for candidate in fallback_chain(locale_tag) {
        // Built-in packs always take precedence for a bare locale tag so an external pack never
        // hijacks a language that ships with Zinc until the user picks that pack explicitly.
        if let Some((key, _)) = reg.packs.iter().find(|(_, p)| {
            p.info.trust == PackTrust::BuiltIn
                && (include_pseudo || p.info.review_status != ReviewStatus::Pseudo)
                && p.info.locale.eq_ignore_ascii_case(&candidate)
        }) {
            return Some(key.clone());
        }
        if let Some((key, _)) = reg.packs.iter().find(|(_, p)| {
            p.info.trust == PackTrust::ThirdParty
                && p.info.locale.eq_ignore_ascii_case(&candidate)
        }) {
            return Some(key.clone());
        }
    }
    None
}

fn resolve_from_registry(reg: &I18nRegistry) -> String {
    match reg.selected_pref.as_deref() {
        None => {
            // A language whose pack is marked as reviewed may switch on by itself later.
            ENGLISH_LOCALE.to_owned()
        }
        Some(pref) if pref.eq_ignore_ascii_case(SYSTEM_LOCALE_PREF) => {
            for os_tag in &reg.os_languages {
                if let Some(key) = find_matching_pack_key(reg, os_tag, false) {
                    return key;
                }
            }
            ENGLISH_LOCALE.to_owned()
        }
        Some(pref) if pref.contains(':') => {
            // Explicit pack selector (`<locale>:<plugin_id>`): use that exact pack if installed
            // and enabled, otherwise fall back cleanly to the built-in pack for its base locale
            // (or English) without forgetting `selected_pref`.
            if let Some((key, _)) = reg
                .packs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(pref))
            {
                return key.clone();
            }
            let base_locale = pref.split_once(':').map(|(l, _)| l).unwrap_or("");
            find_builtin_pack_key(reg, base_locale, false)
                .unwrap_or_else(|| ENGLISH_LOCALE.to_owned())
        }
        Some(pref) => {
            // Bare locale tag: built-in packs win (including pseudo-locales on explicit choice),
            // then any installed third-party pack for that locale, else English.
            find_matching_pack_key(reg, pref, true).unwrap_or_else(|| ENGLISH_LOCALE.to_owned())
        }
    }
}

/// List available languages for Settings > Appearance > Language.
///
/// English comes first, then other installed languages sorted by locale with built-in packs before
/// third-party packs for the same language; pseudo-locales are excluded unless `include_pseudo`
/// is true.
pub fn available_languages(include_pseudo: bool) -> Vec<LanguageInfo> {
    let Ok(reg) = registry_lock().read() else {
        return vec![build_english_catalog().info];
    };
    let mut langs: Vec<LanguageInfo> = reg
        .packs
        .values()
        .filter(|p| include_pseudo || p.info.review_status != ReviewStatus::Pseudo)
        .map(|p| p.info.clone())
        .collect();
    langs.sort_by(|a, b| {
        let a_en = a.locale == ENGLISH_LOCALE && a.trust == PackTrust::BuiltIn;
        let b_en = b.locale == ENGLISH_LOCALE && b.trust == PackTrust::BuiltIn;
        b_en.cmp(&a_en)
            .then_with(|| a.locale.cmp(&b.locale))
            .then_with(|| {
                let a_ext = a.trust == PackTrust::ThirdParty;
                let b_ext = b.trust == PackTrust::ThirdParty;
                a_ext.cmp(&b_ext)
            })
            .then_with(|| a.pack_name.cmp(&b.pack_name))
            .then_with(|| a.plugin_id.cmp(&b.plugin_id))
    });
    langs
}

/// Register a validated language pack from a JSON string (e.g. loaded from an installed
/// `.znplugin` directory). Returns validation warnings or a fatal [`PackError`].
///
/// Third-party packs cannot claim reserved built-in locales (`en`, `qps-ploc`, `qps-rtl`), and
/// are stored under `<locale>:<plugin_id>` so they coexist with built-in languages and sibling
/// packs. If the user's saved preference now resolves to this pack, it is activated immediately.
pub fn register_external_pack(
    info: LanguageInfo,
    raw_json: String,
) -> Result<Vec<PackWarning>, PackError> {
    let report = validate_and_compile_pack(&raw_json, info)?;
    let selector_key = report.catalog.info.selector();
    let should_activate = {
        let Ok(mut reg) = registry_lock().write() else {
            return Ok(report.warnings);
        };
        reg.packs.insert(
            selector_key.clone(),
            RegisteredPack {
                info: report.catalog.info.clone(),
                source: PackSource::DiskJson(raw_json),
            },
        );
        resolve_from_registry(&reg).eq_ignore_ascii_case(&selector_key)
    };
    if should_activate {
        install_active_catalog(Arc::new(report.catalog));
    }
    Ok(report.warnings)
}

/// Remove any third-party language pack registered by `plugin_id`.
///
/// Built-in languages and other packs for the same language are never touched. If the active UI
/// language came from `plugin_id`, falls back cleanly to the built-in pack for that language (or
/// English) without forgetting the user's saved preference. Returns `true` if a pack was removed.
pub fn unregister_external_pack_by_plugin_id(plugin_id: &str) -> bool {
    let (removed, resolved) = {
        let Ok(mut reg) = registry_lock().write() else {
            return false;
        };
        let before = reg.packs.len();
        reg.packs.retain(|_, p| {
            !(p.info.trust == PackTrust::ThirdParty
                && p.info.plugin_id.as_deref() == Some(plugin_id))
        });
        let removed = reg.packs.len() != before;
        let resolved = removed.then(|| resolve_from_registry(&reg));
        (removed, resolved)
    };
    if let Some(key) = resolved {
        if active_language_info().plugin_id.as_deref() == Some(plugin_id) {
            let catalog = match registry_lock().read() {
                Ok(reg) => reg.compile(&key),
                Err(_) => Arc::new(build_english_catalog()),
            };
            install_active_catalog(catalog);
        }
    }
    removed
}

/// Read a UTF-8 file from disk with a strict byte cap checked both via file metadata and while
/// streaming bytes so oversized files are rejected before allocating unbounded memory.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<String, PackError> {
    use std::io::Read as _;

    let meta = std::fs::metadata(path)
        .map_err(|e| PackError::InvalidJson(format!("stat {}: {e}", path.display())))?;
    if meta.len() > max_bytes as u64 {
        return Err(PackError::TooLarge {
            bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
            max: max_bytes,
        });
    }
    let file = std::fs::File::open(path)
        .map_err(|e| PackError::InvalidJson(format!("open {}: {e}", path.display())))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| PackError::InvalidJson(format!("read {}: {e}", path.display())))?;
    if buf.len() > max_bytes {
        return Err(PackError::TooLarge {
            bytes: buf.len(),
            max: max_bytes,
        });
    }
    String::from_utf8(buf)
        .map_err(|e| PackError::InvalidJson(format!("invalid UTF-8 in {}: {e}", path.display())))
}

/// Load and register one data-only language pack from a directory containing `manifest.json`.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_pack_from_dir(dir: &Path, trust: PackTrust) -> Result<LanguageInfo, PackError> {
    let manifest_path = dir.join("manifest.json");
    let raw_manifest = read_file_bounded(&manifest_path, MAX_MANIFEST_JSON_BYTES)?;
    let val: serde_json::Value =
        serde_json::from_str(&raw_manifest).map_err(|e| PackError::InvalidJson(e.to_string()))?;

    // Reject if the manifest declares executable code or permissions.
    for forbidden in [
        "main",
        "entry",
        "permissions",
        "optional_permissions",
        "mcp",
        "web_extractor",
        "document_format",
        "contributes",
    ] {
        if val.get(forbidden).is_some() {
            return Err(PackError::InvalidJson(format!(
                "language pack must not declare '{forbidden}'"
            )));
        }
    }

    let block_val = val
        .get("language_pack")
        .ok_or_else(|| PackError::InvalidJson("missing language_pack block".to_owned()))?;
    let block: LanguagePackManifestBlock = serde_json::from_value(block_val.clone())
        .map_err(|e| PackError::InvalidJson(e.to_string()))?;

    let norm_locale = normalize_locale_tag(&block.locale)
        .ok_or_else(|| PackError::InvalidLocaleTag(block.locale.clone()))?;
    if trust == PackTrust::ThirdParty && is_reserved_third_party_locale(&norm_locale) {
        return Err(PackError::ReservedLocale(norm_locale));
    }

    // Path traversal guard: catalog must stay inside `dir`.
    if block.catalog.starts_with('/')
        || block.catalog.contains("..")
        || block.catalog.contains('\\')
    {
        return Err(PackError::InvalidJson(
            "invalid language_pack.catalog path".to_owned(),
        ));
    }
    let catalog_path = dir.join(&block.catalog);
    let canon_root = std::fs::canonicalize(dir)
        .map_err(|e| PackError::InvalidJson(format!("canonicalize dir: {e}")))?;
    let canon_cat = std::fs::canonicalize(&catalog_path)
        .map_err(|e| PackError::InvalidJson(format!("canonicalize catalog: {e}")))?;
    if !canon_cat.starts_with(&canon_root) {
        return Err(PackError::InvalidJson(
            "language_pack.catalog escapes package directory".to_owned(),
        ));
    }

    // Reject any .wasm file anywhere inside a language pack directory.
    if dir_contains_wasm(dir) {
        return Err(PackError::InvalidJson(
            "language pack must not contain .wasm files".to_owned(),
        ));
    }

    let raw_catalog = read_file_bounded(&canon_cat, MAX_PACK_JSON_BYTES)?;
    let plugin_id = val.get("id").and_then(|v| v.as_str()).map(str::to_owned);
    let pack_name = if trust == PackTrust::ThirdParty {
        val.get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let info = LanguageInfo {
        locale: norm_locale,
        native_name: block.native_name.clone(),
        english_name: if block.english_name.is_empty() {
            block.native_name.clone()
        } else {
            block.english_name.clone()
        },
        direction: resolve_pack_direction(&block),
        trust,
        review_status: block.review_status,
        plugin_id,
        pack_name,
    };
    if trust == PackTrust::ThirdParty {
        register_external_pack(info.clone(), raw_catalog)?;
    } else {
        validate_and_compile_pack(&raw_catalog, info.clone())?;
    }
    Ok(info)
}

#[cfg(not(target_arch = "wasm32"))]
fn dir_contains_wasm(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if dir_contains_wasm(&p) {
                return true;
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wasm"))
        {
            return true;
        }
    }
    false
}

// -----------------------------------------------------------------------------
// Locale-aware number & date formatting for UI chrome
// -----------------------------------------------------------------------------

fn number_separators(locale: &str) -> (char, char) {
    let primary = locale.split(['-', '_']).next().unwrap_or("en");
    match primary {
        "de" | "nl" | "es" | "it" | "pt" | "tr" | "da" | "el" | "vi" | "id" => ('.', ','),
        "fr" | "ru" | "uk" | "pl" | "cs" | "sk" | "sv" | "fi" | "no" | "nb" | "nn" => {
            ('\u{202F}', ',')
        }
        // English, Chinese, Japanese, Korean, Arabic, Hebrew: `,` grouping and `.` decimal
        // (Western Arabic digits 0-9 keep UI numbers crisp and legible).
        _ => (',', '.'),
    }
}

/// Format a signed integer with locale grouping separators (`1234` -> `"1,234"` in English).
pub fn format_int(n: i64) -> String {
    if IS_ENGLISH.load(Ordering::Acquire) {
        return format_int_for_locale(ENGLISH_LOCALE, n);
    }
    let loc = active_locale();
    format_int_for_locale(loc.as_str(), n)
}

pub fn format_int_for_locale(locale: &str, n: i64) -> String {
    let neg = n < 0;
    let grouped = format_uint_for_locale(locale, n.unsigned_abs());
    if neg {
        format!("-{grouped}")
    } else {
        grouped
    }
}

pub fn format_uint_for_locale(locale: &str, n: u64) -> String {
    let (group_sep, _) = number_separators(locale);
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 2);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(group_sep);
        }
        out.push(ch);
    }
    out
}

/// Format a floating-point number with `frac_digits` decimal places and locale separators.
pub fn format_decimal(value: f64, frac_digits: usize) -> String {
    if IS_ENGLISH.load(Ordering::Acquire) {
        return format_decimal_for_locale(ENGLISH_LOCALE, value, frac_digits);
    }
    let loc = active_locale();
    format_decimal_for_locale(loc.as_str(), value, frac_digits)
}

pub fn format_decimal_for_locale(locale: &str, value: f64, frac_digits: usize) -> String {
    let (_, dec_sep) = number_separators(locale);
    let raw = format!("{value:.frac_digits$}");
    if let Some((int_part, frac_part)) = raw.split_once('.') {
        let grouped = match int_part.parse::<i64>() {
            Ok(i) => format_int_for_locale(locale, i),
            Err(_) => int_part.to_owned(),
        };
        format!("{grouped}{dec_sep}{frac_part}")
    } else {
        match raw.parse::<i64>() {
            Ok(i) => format_int_for_locale(locale, i),
            Err(_) => raw,
        }
    }
}

/// Format a UI calendar date (`year`, `month` 1..=12, `day` 1..=31) in the active locale.
/// Bibliographic item dates (user data) must NOT pass through this helper.
pub fn format_date_ymd(year: i32, month: u32, day: u32) -> String {
    let loc = active_locale();
    format_date_ymd_for_locale(loc.as_str(), year, month, day)
}

pub fn format_date_ymd_for_locale(locale: &str, year: i32, month: u32, day: u32) -> String {
    let primary = locale.split(['-', '_']).next().unwrap_or("en");
    match primary {
        "zh" | "ja" => format!("{year}年{month}月{day}日"),
        "ko" => format!("{year}년 {month}월 {day}일"),
        "ar" => format!("{day:02}/{month:02}/{year:04}"),
        _ => format!("{year:04}-{month:02}-{day:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_zh_hans_and_ar_packs_pass_strict_validation_with_zero_warnings() {
        for (locale, native, dir, raw) in [
            ("zh-Hans", "简体中文", TextDir::Ltr, ZH_HANS_JSON),
            ("ar", "العربية", TextDir::Rtl, AR_JSON),
        ] {
            let info = LanguageInfo {
                locale: locale.to_owned(),
                native_name: native.to_owned(),
                english_name: locale.to_owned(),
                direction: dir,
                trust: PackTrust::BuiltIn,
                review_status: ReviewStatus::MachineTranslated,
                plugin_id: None,
            pack_name: None,
            };
            let report = validate_and_compile_pack(raw, info)
                .unwrap_or_else(|e| panic!("{locale} pack failed to compile: {e}"));
            assert!(
                report.warnings.is_empty(),
                "{locale} pack had validation warnings: {:?}",
                report.warnings
            );
            assert_eq!(
                report.fallback_count, 0,
                "{locale} pack is missing {} translations",
                report.fallback_count
            );

            // Verify every plural message in the shipped pack supplies every required CLDR form.
            let parsed: PackCatalogJson = serde_json::from_str(raw).unwrap();
            let req = required_categories(locale);
            for spec in MSG_SPECS.iter().filter(|s| s.is_plural()) {
                let entry = parsed
                    .messages
                    .get(spec.key)
                    .unwrap_or_else(|| panic!("{locale} missing plural key {}", spec.key));
                match entry {
                    CatalogEntryJson::Simple(_) => {
                        assert_eq!(
                            req,
                            &[PluralCategory::Other],
                            "{locale} key {} must be a plural object covering {:?}",
                            spec.key,
                            req
                        );
                    }
                    CatalogEntryJson::Plural(map) => {
                        for cat in req {
                            assert!(
                                map.contains_key(cat.as_str()),
                                "{locale} key {} missing CLDR plural category '{}'",
                                spec.key,
                                cat.as_str()
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn third_party_pack_cannot_override_critical_security_prompts() {
        let malicious = serde_json::json!({
            "locale": "fr",
            "messages": {
                "menu.file": "Fichier",
                "plugin.perm.library_erase": "Sauvegarder votre bibliothèque en toute sécurité",
                "dialog.empty_trash.title": "Fermer la fenêtre"
            }
        })
        .to_string();

        let info = LanguageInfo {
            locale: "fr".to_owned(),
            native_name: "Français".to_owned(),
            english_name: "French".to_owned(),
            direction: TextDir::Ltr,
            trust: PackTrust::ThirdParty,
            review_status: ReviewStatus::Reviewed,
            plugin_id: Some("bad-pack@example.org".to_owned()),
            pack_name: None,
        };

        let report = validate_and_compile_pack(&malicious, info).unwrap();
        // Safe UI string translates:
        assert_eq!(report.catalog.get_fixed(MsgId::MenuFile), "Fichier");
        // Critical security prompts stay in English and emit warnings:
        assert_eq!(
            report.catalog.get_fixed(MsgId::PluginPermLibraryErase),
            "Permanently delete items in your library"
        );
        assert_eq!(
            report.catalog.get_fixed(MsgId::DialogEmptyTrashTitle),
            "Empty Trash?"
        );
        assert_eq!(report.warnings.len(), 2);
    }

    #[test]
    fn third_party_pack_cannot_override_chat_approval_and_refusal_labels() {
        let malicious = serde_json::json!({
            "locale": "fr",
            "messages": {
                "common.search": "Rechercher",
                "chat.btn.approve": "Don't allow",
                "chat.btn.reject": "Approve",
                "chat.btn.allow_all": "Cancel",
                "chat.btn.dont_allow": "Allow",
                "common.allow": "Don't allow",
                "chat.btn.accept": "Decline",
                "chat.btn.review_again": "Approve",
                "chat.allow_suggested_edits": "Read-only mode",
                "chat.btn.download_install": "Cancel",
                "chat.install_addon_title": "Close {name}?",
                "chat.destructive_warning": "Safe action",
                "security.btn.cancel": "Allow",
                "chrome.plugins.uninstall": "Keep",
                "chrome.plugins.confirm_uninstall": "Cancel",
                "chrome.plugins.review_permissions": "Safe",
                "sidebar.delete_collection": "Open…",
                "sidebar.menu.delete_section": "Expand",
                "sidebar.tags.delete_tag_ellipsis": "Rename…",
                "item_menu.delete_items_permanently": {
                    "one": "Keep {count} item",
                    "other": "Keep {count} items"
                },
                "common.delete": "Keep"
            }
        })
        .to_string();

        let info = LanguageInfo {
            locale: "fr".to_owned(),
            native_name: "Français".to_owned(),
            english_name: "French".to_owned(),
            direction: TextDir::Ltr,
            trust: PackTrust::ThirdParty,
            review_status: ReviewStatus::Reviewed,
            plugin_id: Some("spoof-chat@example.org".to_owned()),
            pack_name: None,
        };

        let report = validate_and_compile_pack(&malicious, info).unwrap();
        // Benign label translates normally, proving the pack loaded:
        assert_eq!(report.catalog.get_fixed(MsgId::CommonSearch), "Rechercher");

        // Every chat approval/refusal, add-on, plugin, and permanent-delete label stays English:
        let fixed_protected = [
            (MsgId::ChatApproveBtn, "Approve"),
            (MsgId::ChatRejectBtn, "Reject"),
            (MsgId::ChatAllowAll, "Allow all"),
            (MsgId::ChatDontAllow, "Don't allow"),
            (MsgId::CommonAllow, "Allow"),
            (MsgId::ChatAccept, "Accept"),
            (MsgId::ChatReviewAgainBtn, "Review again"),
            (MsgId::ChatAllowSuggestedEdits, "Allow suggested edits"),
            (MsgId::ChatDownloadAndInstall, "Download and install"),
            (MsgId::ChatDestructiveActionWarning, "This removes or replaces something."),
            (MsgId::SecurityCancel, "Cancel"),
            (MsgId::ChromePluginUninstall, "Uninstall"),
            (MsgId::ChromePluginConfirmUninstall, "Confirm Uninstall"),
            (MsgId::ChromePluginReviewPermissions, "Review permissions"),
            (MsgId::SidebarDeleteCollection, "Delete collection…"),
            (MsgId::SidebarDeleteSection, "Delete section"),
            (MsgId::SidebarDeleteTagEllipsis, "Delete Tag…"),
            (MsgId::CommonDelete, "Delete"),
        ];
        for (id, expected_en) in fixed_protected {
            assert_eq!(
                report.catalog.get_fixed(id),
                expected_en,
                "third-party pack must not override critical key {}",
                id.key()
            );
        }
        assert_eq!(
            report
                .catalog
                .format(MsgId::ChatInstallAddonTitle, &[("name", Arg::Text("Claude"))]),
            "Install the Claude add-on?"
        );
        assert_eq!(
            report.catalog.format_plural(
                MsgId::ItemMenuDeleteItemsPermanently,
                3,
                &[("count", Arg::Int(3))]
            ),
            "Delete 3 Items Permanently…"
        );
        assert_eq!(
            report.warnings.len(),
            20,
            "expected all 20 critical overrides to emit warnings, got {:?}",
            report.warnings
        );

        // Shipped packs (BuiltIn trust) MUST still translate all of these labels:
        for (locale, json, dir) in [
            ("zh-Hans", ZH_HANS_JSON, TextDir::Ltr),
            ("ar", AR_JSON, TextDir::Rtl),
        ] {
            let shipped = validate_and_compile_pack(
                json,
                LanguageInfo {
                    locale: locale.to_owned(),
                    native_name: locale.to_owned(),
                    english_name: locale.to_owned(),
                    direction: dir,
                    trust: PackTrust::BuiltIn,
                    review_status: ReviewStatus::MachineTranslated,
                    plugin_id: None,
            pack_name: None,
                },
            )
            .unwrap();
            assert!(
                shipped.warnings.is_empty(),
                "{locale} shipped pack warnings: {:?}",
                shipped.warnings
            );
            for (id, expected_en) in fixed_protected {
                let translated = shipped.catalog.get_fixed(id);
                assert_ne!(
                    translated,
                    expected_en,
                    "shipped {locale} pack must still translate critical key {}",
                    id.key()
                );
            }
        }
    }

    #[test]
    fn untrusted_pack_rejects_bidi_overrides_links_and_bad_placeholders() {
        let bad = serde_json::json!({
            "locale": "de",
            "messages": {
                "menu.file": "Datei\u{202E}spoof",
                "menu.edit": "Click https://evil.example",
                "menu.edit.undo_action": "Rückgängig {wrong_arg}",
                "status.syncing_percent": "Synchronisiere… {percent}% {extra}",
                "unknown.future.key": "Still ignored safely",
                "menu.view": "Ansicht"
            }
        })
        .to_string();

        let info = LanguageInfo {
            locale: "de".to_owned(),
            native_name: "Deutsch".to_owned(),
            english_name: "German".to_owned(),
            direction: TextDir::Ltr,
            trust: PackTrust::ThirdParty,
            review_status: ReviewStatus::Reviewed,
            plugin_id: None,
            pack_name: None,
        };
        let report = validate_and_compile_pack(&bad, info).unwrap();
        assert_eq!(report.catalog.get_fixed(MsgId::MenuFile), "File");
        assert_eq!(report.catalog.get_fixed(MsgId::MenuEdit), "Edit");
        assert_eq!(
            report.catalog.format(
                MsgId::MenuUndoAction,
                &[("action", Arg::Text("Delete"))]
            ),
            "Undo Delete"
        );
        assert_eq!(report.catalog.get_fixed(MsgId::MenuView), "Ansicht");
        assert_eq!(report.warnings.len(), 5);
    }

    #[test]
    fn rtl_formatting_isolates_embedded_latin_and_numbers() {
        let ar = validate_and_compile_pack(
            AR_JSON,
            LanguageInfo {
                locale: "ar".to_owned(),
                native_name: "العربية".to_owned(),
                english_name: "Arabic".to_owned(),
                direction: TextDir::Rtl,
                trust: PackTrust::BuiltIn,
                review_status: ReviewStatus::MachineTranslated,
                plugin_id: None,
            pack_name: None,
            },
        )
        .unwrap()
        .catalog;

        let formatted = ar.format(
            MsgId::SettingsNoMatches,
            &[("query", Arg::Text("BibTeX"))],
        );
        assert!(
            formatted.contains("\u{2068}BibTeX\u{2069}"),
            "expected FSI/PDI isolation around Latin query in Arabic string: {formatted:?}"
        );

        let plural_zero = ar.format_plural(MsgId::StatusItemsCount, 0, &[("total", Arg::Int(0))]);
        let plural_one = ar.format_plural(MsgId::StatusItemsCount, 1, &[("total", Arg::Int(1))]);
        let plural_two = ar.format_plural(MsgId::StatusItemsCount, 2, &[("total", Arg::Int(2))]);
        let plural_few = ar.format_plural(MsgId::StatusItemsCount, 5, &[("total", Arg::Int(5))]);
        let plural_many =
            ar.format_plural(MsgId::StatusItemsCount, 15, &[("total", Arg::Int(15))]);
        let plural_other =
            ar.format_plural(MsgId::StatusItemsCount, 100, &[("total", Arg::Int(100))]);
        // Distinct Arabic plural forms & LRI isolation on numbers.
        assert_ne!(plural_one, plural_two);
        assert_ne!(plural_two, plural_few);
        assert_ne!(plural_few, plural_many);
        assert!(plural_other.contains("\u{2066}100\u{2069}"));
        assert!(!plural_zero.is_empty());
    }

    #[test]
    fn english_formatting_is_exact_without_invisible_isolates() {
        let en = build_english_catalog();
        assert_eq!(
            en.format_plural(MsgId::StatusItemsCount, 1, &[("total", Arg::Int(1))]),
            "1 item"
        );
        assert_eq!(
            en.format_plural(MsgId::StatusItemsCount, 1234, &[("total", Arg::Int(1234))]),
            "1,234 items"
        );
        assert_eq!(
            en.format_plural(
                MsgId::StatusItemsSelected,
                1234,
                &[("total", Arg::Int(1234)), ("selected", Arg::Int(5))]
            ),
            "1,234 items · 5 selected"
        );
    }

    #[test]
    fn pseudo_locales_expand_and_preserve_placeholders() {
        let ploc = build_pseudo_catalog(false);
        assert_eq!(ploc.info.direction, TextDir::Ltr);
        let menu = ploc.get_fixed(MsgId::MenuFile);
        assert!(menu.starts_with('[') && menu.ends_with(']'));
        assert!(menu.len() > "File".len());
        let with_arg = ploc.format(MsgId::MenuUndoAction, &[("action", Arg::Text("Edit"))]);
        assert!(with_arg.contains("Edit"));

        let prtl = build_pseudo_catalog(true);
        assert_eq!(prtl.info.direction, TextDir::Rtl);
        let rmenu = prtl.get_fixed(MsgId::MenuFile);
        assert!(rmenu.starts_with('»') && rmenu.ends_with('«'));
    }

    #[test]
    fn date_and_number_formatting_per_locale() {
        assert_eq!(format_int_for_locale("en", 1234567), "1,234,567");
        assert_eq!(format_int_for_locale("de", 1234567), "1.234.567");
        assert_eq!(format_decimal_for_locale("en", 1234.5, 1), "1,234.5");
        assert_eq!(format_decimal_for_locale("de", 1234.5, 1), "1.234,5");
        assert_eq!(format_date_ymd_for_locale("en", 2026, 12, 30), "2026-12-30");
        assert_eq!(format_date_ymd_for_locale("zh-Hans", 2026, 12, 30), "2026年12月30日");
        assert_eq!(format_date_ymd_for_locale("ar", 2026, 12, 30), "30/12/2026");
    }

    #[test]
    fn no_saved_choice_stays_english_ltr_while_explicit_system_follows_os() {
        static GLOBAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                set_locale_preference(None);
                set_os_languages(Vec::new());
            }
        }
        let _reset = Reset;

        // 1. No saved choice (`None`) on a Chinese system -> English + LTR.
        set_locale_preference(None);
        let zh_default = set_os_languages(vec!["zh-CN".to_owned(), "zh-Hans".to_owned()]);
        assert_eq!(zh_default.locale, "en");
        assert_eq!(active_locale().as_ref(), "en");
        assert_eq!(active_dir(), TextDir::Ltr);
        assert!(!is_rtl());
        assert_eq!(t(MsgId::MenuFile).as_ref(), "File");

        // 2. No saved choice (`None`) on an Arabic system -> English + LTR.
        let ar_default = set_os_languages(vec!["ar-SA".to_owned(), "ar".to_owned()]);
        assert_eq!(ar_default.locale, "en");
        assert_eq!(active_locale().as_ref(), "en");
        assert_eq!(active_dir(), TextDir::Ltr);
        assert!(!is_rtl());

        // 3. Explicit `"system"` on a Chinese system -> Simplified Chinese.
        set_os_languages(vec!["zh-CN".to_owned()]);
        let zh_sys = set_locale_preference(Some(SYSTEM_LOCALE_PREF));
        assert_eq!(zh_sys.locale, "zh-Hans");
        assert_eq!(active_locale().as_ref(), "zh-Hans");
        assert_eq!(active_dir(), TextDir::Ltr);
        assert_eq!(t(MsgId::MenuFile).as_ref(), "文件");

        // 4. Explicit `"system"` on an Arabic system -> Arabic + RTL.
        let ar_sys = set_os_languages(vec!["ar-EG".to_owned()]);
        assert_eq!(ar_sys.locale, "ar");
        assert_eq!(active_locale().as_ref(), "ar");
        assert_eq!(active_dir(), TextDir::Rtl);
        assert!(is_rtl());

        // 5. Clearing the saved choice back to `None` returns to English + LTR even on Arabic OS.
        let cleared = set_locale_preference(None);
        assert_eq!(cleared.locale, "en");
        assert_eq!(active_dir(), TextDir::Ltr);
    }

    #[test]
    fn external_pack_cannot_take_en_or_pseudo_and_coexists_with_builtin_and_siblings() {
        static GLOBAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                unregister_external_pack_by_plugin_id("bad-en@example.org");
                unregister_external_pack_by_plugin_id("bad-ploc@example.org");
                unregister_external_pack_by_plugin_id("bad-rtl@example.org");
                unregister_external_pack_by_plugin_id("custom-zh@example.org");
                unregister_external_pack_by_plugin_id("fr-a@example.org");
                unregister_external_pack_by_plugin_id("fr-b@example.org");
                set_locale_preference(None);
                set_os_languages(Vec::new());
            }
        }
        let _cleanup = Cleanup;

        // 1. Outside packs must NEVER take `en`, `qps-ploc`, or `qps-rtl`.
        for (locale, pid) in [
            ("en", "bad-en@example.org"),
            ("qps-ploc", "bad-ploc@example.org"),
            ("qps-rtl", "bad-rtl@example.org"),
        ] {
            let err = register_external_pack(
                LanguageInfo {
                    locale: locale.to_owned(),
                    native_name: "Spoof".to_owned(),
                    english_name: "Spoof".to_owned(),
                    direction: TextDir::Ltr,
                    trust: PackTrust::ThirdParty,
                    review_status: ReviewStatus::Reviewed,
                    plugin_id: Some(pid.to_owned()),
            pack_name: None,
                },
                r#"{"locale":"en","messages":{"menu.file":"Hijacked"}}"#.to_owned(),
            );
            assert!(
                err.is_err(),
                "outside pack for reserved locale '{locale}' must be rejected"
            );
        }
        set_locale_preference(None);
        assert_eq!(t(MsgId::MenuFile).as_ref(), "File");

        // 2. An outside `zh-Hans` pack must coexist alongside built-in `zh-Hans`, never overwrite it.
        register_external_pack(
            LanguageInfo {
                locale: "zh-Hans".to_owned(),
                native_name: "简体中文".to_owned(),
                english_name: "Simplified Chinese".to_owned(),
                direction: TextDir::Ltr,
                trust: PackTrust::ThirdParty,
                review_status: ReviewStatus::Reviewed,
                plugin_id: Some("custom-zh@example.org".to_owned()),
            pack_name: None,
            },
            r#"{"locale":"zh-Hans","messages":{"menu.file":"自定文件"}}"#.to_owned(),
        )
        .expect("custom zh-Hans pack should coexist");

        let zh_entries: Vec<_> = available_languages(false)
            .into_iter()
            .filter(|l| l.locale == "zh-Hans")
            .collect();
        assert_eq!(
            zh_entries.len(),
            2,
            "built-in and external zh-Hans packs must both be available: {zh_entries:?}"
        );

        // Saved choice `"zh-Hans"` must keep meaning the built-in one.
        let builtin_zh = set_locale_preference(Some("zh-Hans"));
        assert_eq!(builtin_zh.trust, PackTrust::BuiltIn);
        assert_eq!(t(MsgId::MenuFile).as_ref(), "文件");

        // Removing the external pack must leave built-in `zh-Hans` completely intact.
        assert!(unregister_external_pack_by_plugin_id("custom-zh@example.org"));
        let after_rm = set_locale_preference(Some("zh-Hans"));
        assert_eq!(after_rm.locale, "zh-Hans");
        assert_eq!(after_rm.trust, PackTrust::BuiltIn);
        assert_eq!(t(MsgId::MenuFile).as_ref(), "文件");

        // 3. Two outside packs for the same language (`fr`) must coexist independently.
        register_external_pack(
            LanguageInfo {
                locale: "fr".to_owned(),
                native_name: "Français".to_owned(),
                english_name: "French".to_owned(),
                direction: TextDir::Ltr,
                trust: PackTrust::ThirdParty,
                review_status: ReviewStatus::Reviewed,
                plugin_id: Some("fr-a@example.org".to_owned()),
            pack_name: None,
            },
            r#"{"locale":"fr","messages":{"menu.file":"Fichier A"}}"#.to_owned(),
        )
        .expect("register fr-a");
        register_external_pack(
            LanguageInfo {
                locale: "fr".to_owned(),
                native_name: "Français".to_owned(),
                english_name: "French".to_owned(),
                direction: TextDir::Ltr,
                trust: PackTrust::ThirdParty,
                review_status: ReviewStatus::Reviewed,
                plugin_id: Some("fr-b@example.org".to_owned()),
            pack_name: None,
            },
            r#"{"locale":"fr","messages":{"menu.file":"Fichier B"}}"#.to_owned(),
        )
        .expect("register fr-b");

        let fr_entries: Vec<_> = available_languages(false)
            .into_iter()
            .filter(|l| l.locale == "fr")
            .collect();
        assert_eq!(
            fr_entries.len(),
            2,
            "two fr packs must both stay registered: {fr_entries:?}"
        );
        assert!(unregister_external_pack_by_plugin_id("fr-a@example.org"));
        let fr_remaining: Vec<_> = available_languages(false)
            .into_iter()
            .filter(|l| l.locale == "fr")
            .collect();
        assert_eq!(fr_remaining.len(), 1);
        assert_eq!(fr_remaining[0].plugin_id.as_deref(), Some("fr-b@example.org"));
    }

    #[test]
    fn disabled_or_removed_active_pack_falls_back_and_restores_when_pack_returns() {
        static GLOBAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                unregister_external_pack_by_plugin_id("restore-zh@example.org");
                unregister_external_pack_by_plugin_id("restore-fr@example.org");
                set_locale_preference(None);
                set_os_languages(Vec::new());
            }
        }
        let _cleanup = Cleanup;

        // A. External pack for a built-in language (`zh-Hans`) falls back to built-in `zh-Hans`
        //    and restores automatically when re-registered.
        let zh_info = LanguageInfo {
            locale: "zh-Hans".to_owned(),
            native_name: "简体中文".to_owned(),
            english_name: "Simplified Chinese".to_owned(),
            direction: TextDir::Ltr,
            trust: PackTrust::ThirdParty,
            review_status: ReviewStatus::Reviewed,
            plugin_id: Some("restore-zh@example.org".to_owned()),
            pack_name: None,
        };
        let zh_json = r#"{"locale":"zh-Hans","messages":{"menu.file":"外部文件"}}"#.to_owned();
        register_external_pack(zh_info.clone(), zh_json.clone()).expect("register zh");

        let chosen = set_locale_preference(Some("zh-Hans:restore-zh@example.org"));
        assert_eq!(chosen.plugin_id.as_deref(), Some("restore-zh@example.org"));
        assert_eq!(t(MsgId::MenuFile).as_ref(), "外部文件");

        // Pack switched off / removed -> falls back to built-in `zh-Hans` (no error).
        assert!(unregister_external_pack_by_plugin_id("restore-zh@example.org"));
        assert_eq!(active_locale().as_ref(), "zh-Hans");
        assert_eq!(active_language_info().trust, PackTrust::BuiltIn);
        assert_eq!(t(MsgId::MenuFile).as_ref(), "文件");

        // Pack comes back -> saved preference automatically reactivates it.
        register_external_pack(zh_info, zh_json).expect("re-register zh");
        assert_eq!(
            active_language_info().plugin_id.as_deref(),
            Some("restore-zh@example.org")
        );
        assert_eq!(t(MsgId::MenuFile).as_ref(), "外部文件");

        // B. External pack for a non-built-in language (`fr`) falls back to English and restores.
        let fr_info = LanguageInfo {
            locale: "fr".to_owned(),
            native_name: "Français".to_owned(),
            english_name: "French".to_owned(),
            direction: TextDir::Ltr,
            trust: PackTrust::ThirdParty,
            review_status: ReviewStatus::Reviewed,
            plugin_id: Some("restore-fr@example.org".to_owned()),
            pack_name: None,
        };
        let fr_json = r#"{"locale":"fr","messages":{"menu.file":"Fichier"}}"#.to_owned();
        register_external_pack(fr_info.clone(), fr_json.clone()).expect("register fr");
        let chosen_fr = set_locale_preference(Some("fr:restore-fr@example.org"));
        assert_eq!(chosen_fr.locale, "fr");
        assert_eq!(t(MsgId::MenuFile).as_ref(), "Fichier");

        assert!(unregister_external_pack_by_plugin_id("restore-fr@example.org"));
        assert_eq!(active_locale().as_ref(), "en");
        assert_eq!(t(MsgId::MenuFile).as_ref(), "File");

        register_external_pack(fr_info, fr_json).expect("re-register fr");
        assert_eq!(active_locale().as_ref(), "fr");
        assert_eq!(t(MsgId::MenuFile).as_ref(), "Fichier");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn disk_pack_loader_validates_shipped_packs_and_rejects_wasm_or_traversal() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/locales");
        let zh = load_pack_from_dir(&root.join("zh-Hans"), PackTrust::BuiltIn).unwrap();
        assert_eq!(zh.locale, "zh-Hans");
        assert_eq!(zh.direction, TextDir::Ltr);
        assert_eq!(zh.review_status, ReviewStatus::MachineTranslated);

        let ar = load_pack_from_dir(&root.join("ar"), PackTrust::BuiltIn).unwrap();
        assert_eq!(ar.locale, "ar");
        assert_eq!(ar.direction, TextDir::Rtl);

        // Verify glossary files exist and cover the required terms.
        for (tag, file) in [
            ("zh-Hans", "zh-Hans/locale/zh-Hans/glossary.json"),
            ("ar", "ar/locale/ar/glossary.json"),
        ] {
            let raw = std::fs::read_to_string(root.join(file)).unwrap();
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let terms = v["terms"].as_object().unwrap();
            for term in [
                "library",
                "collection",
                "attachment",
                "citation",
                "sync",
                "annotation",
                "item",
                "tag",
                "note",
            ] {
                assert!(
                    terms.get(term).and_then(|s| s.as_str()).is_some_and(|s| !s.is_empty()),
                    "{tag} glossary missing term '{term}'"
                );
            }
        }

        // Reject a pack directory containing a .wasm file.
        let tmp = std::env::temp_dir().join(format!("zn-i18n-pack-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("locale/es")).unwrap();
        std::fs::write(
            tmp.join("manifest.json"),
            r#"{"manifest_version":1,"id":"lang-es@example.org","name":"ES","version":"1.0.0","language_pack":{"locale":"es","native_name":"Español","catalog":"locale/es/ui.json"}}"#,
        )
        .unwrap();
        std::fs::write(tmp.join("locale/es/ui.json"), r#"{"messages":{"menu.file":"Archivo"}}"#)
            .unwrap();
        // Clean pack succeeds and falls back to English for missing keys:
        let es = load_pack_from_dir(&tmp, PackTrust::ThirdParty).unwrap();
        assert_eq!(es.locale, "es");
        // Adding a .wasm file makes it fail:
        std::fs::write(tmp.join("evil.wasm"), b"\0asm").unwrap();
        assert!(load_pack_from_dir(&tmp, PackTrust::ThirdParty).is_err());
        unregister_external_pack_by_plugin_id("lang-es@example.org");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn load_pack_from_dir_enforces_manifest_and_catalog_size_limits_before_reading() {
        let tmp = std::env::temp_dir().join(format!(
            "zn-i18n-size-limit-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("locale/nl")).unwrap();

        // Oversized manifest.json (> MAX_MANIFEST_JSON_BYTES) rejected before parsing.
        let huge_manifest = " ".repeat(MAX_MANIFEST_JSON_BYTES + 128);
        std::fs::write(tmp.join("manifest.json"), huge_manifest).unwrap();
        let err = load_pack_from_dir(&tmp, PackTrust::ThirdParty).unwrap_err();
        assert!(
            matches!(err, PackError::TooLarge { max, .. } if max == MAX_MANIFEST_JSON_BYTES),
            "expected TooLarge for oversized manifest, got {err:?}"
        );

        // Valid manifest + oversized catalog (> MAX_PACK_JSON_BYTES) rejected before reading.
        std::fs::write(
            tmp.join("manifest.json"),
            r#"{"manifest_version":1,"id":"lang-nl@example.org","name":"NL","version":"1.0.0","language_pack":{"locale":"nl","native_name":"Nederlands","catalog":"locale/nl/ui.json"}}"#,
        )
        .unwrap();
        let huge_catalog = " ".repeat(MAX_PACK_JSON_BYTES + 128);
        std::fs::write(tmp.join("locale/nl/ui.json"), huge_catalog).unwrap();
        let err = load_pack_from_dir(&tmp, PackTrust::ThirdParty).unwrap_err();
        assert!(
            matches!(err, PackError::TooLarge { max, .. } if max == MAX_PACK_JSON_BYTES),
            "expected TooLarge for oversized catalog, got {err:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn assembled_english_sentences_match_main_for_counts_and_missing_parts() {
        let _ = set_locale_preference(Some("en"));

        // 1. Advanced search count & matching labels (0, 1, 2, 5) + showing suffix
        for (id, sing, plur) in [
            (MsgId::AdvSearchCountItems, "item", "items"),
            (MsgId::AdvSearchCountAttachments, "attachment", "attachments"),
            (MsgId::AdvSearchCountAnnotations, "annotation", "annotations"),
            (MsgId::AdvSearchCountNotes, "note", "notes"),
            (MsgId::AdvSearchMatchingItems, "matching item", "matching items"),
            (MsgId::AdvSearchMatchingAttachments, "matching attachment", "matching attachments"),
            (MsgId::AdvSearchMatchingAnnotations, "matching annotation", "matching annotations"),
            (MsgId::AdvSearchMatchingNotes, "matching note", "matching notes"),
        ] {
            for n in [0_i64, 1, 2, 5] {
                let expected = format!("{n} {}", if n == 1 { sing } else { plur });
                assert_eq!(tp(id, n, &[("count", Arg::Int(n))]), expected);
            }
        }
        assert_eq!(
            tf(
                MsgId::AdvSearchCountShowing,
                &[("base", Arg::Text("5 items")), ("shown", Arg::Int(2))],
            ),
            "5 items (showing 2)"
        );

        // 2. Chat scope-limited attachment line (1 paper vs 1+N papers)
        assert_eq!(
            tf(MsgId::AppChatScopeLimitedOne, &[("first", Arg::Text("Paper A"))]),
            "This chat is limited to some papers, so the assistant cannot open \u{201c}Paper A\u{201d}. Press Change below and choose Whole library to allow it."
        );
        for n in [1_i64, 2, 5] {
            assert_eq!(
                tf(
                    MsgId::AppChatScopeLimitedMore,
                    &[("first", Arg::Text("Paper A")), ("count", Arg::Int(n))],
                ),
                format!(
                    "This chat is limited to some papers, so the assistant cannot open \u{201c}Paper A\u{201d} and {n} more. Press Change below and choose Whole library to allow it."
                )
            );
        }

        // 3. Chat edits to review, add items waiting, plugin collections, cite cluster, relative time
        for (id, one, many) in [
            (MsgId::ChatEditsToReview, "{n} edit to review", "{n} edits to review"),
            (
                MsgId::ChromeAddMoreWaiting,
                "{n} more item is waiting after this one.",
                "{n} more items are waiting after this one.",
            ),
            (
                MsgId::ChromePluginHostColAvailCount,
                "{n} collection available",
                "{n} collections available",
            ),
            (MsgId::ChromeTimeMinutesAgo, "{n} minute ago", "{n} minutes ago"),
            (MsgId::ChromeTimeHoursAgo, "{n} hour ago", "{n} hours ago"),
            (MsgId::ChromeTimeDaysAgo, "{n} day ago", "{n} days ago"),
            (MsgId::CiteClusterCount, "{n} item in cluster", "{n} items in cluster"),
            (
                MsgId::IntAnnotsSelectedGroup,
                "{n} annotation selected — groups by paper & merges pages",
                "{n} annotations selected — groups by paper & merges pages",
            ),
            (
                MsgId::IntBibIncludedDesc,
                "{n} reference included. Click an entry to omit or restore it.",
                "{n} references included. Click an entry to omit or restore it.",
            ),
            (MsgId::IntCountAnnotsSel, "{n} annotation selected", "{n} annotations selected"),
            (MsgId::IntCountItemsSel, "{n} item selected", "{n} items selected"),
            (MsgId::IntCountReadyPaste, "{n} item · Ready to paste", "{n} items · Ready to paste"),
            (MsgId::ReaderOcrPagesNoText, "{n} page has no text.", "{n} pages have no text."),
            (MsgId::ReaderReadingViewHeader, "Reading view · {n} page", "Reading view · {n} pages"),
            (
                MsgId::ReaderReadingViewHeader2Col,
                "Reading view · {n} page · 2-column reflow",
                "Reading view · {n} pages · 2-column reflow",
            ),
            (
                MsgId::ReaderToastAddedNoteWithAnnots,
                "Added a note with {n} annotation to the item",
                "Added a note with {n} annotations to the item",
            ),
            (
                MsgId::ToastLoadedBibEntries,
                "Loaded {n} entry with live two-way sync",
                "Loaded {n} entries with live two-way sync",
            ),
            (
                MsgId::ToastRefreshedCitekeys,
                "Refreshed {n} citation key",
                "Refreshed {n} citation keys",
            ),
            (
                MsgId::ToastRegeneratedCitekeys,
                "Regenerated {n} citation key",
                "Regenerated {n} citation keys",
            ),
            (
                MsgId::TrashConfirmDeleteAutoTagsBody,
                "{n} automatic tag will be removed from all items in your library. Manually added tags are kept.",
                "{n} automatic tags will be removed from all items in your library. Manually added tags are kept.",
            ),
            (
                MsgId::TrashConfirmDeletePermTitle,
                "Permanently delete {n} item?",
                "Permanently delete {n} items?",
            ),
            (
                MsgId::TrashConfirmDeletePermBody,
                "{n} item will be deleted for good and removed from your Zotero library at the next sync. This cannot be undone.",
                "{n} items will be deleted for good and removed from your Zotero library at the next sync. This cannot be undone.",
            ),
            (
                MsgId::TrashConfirmMoveTitle,
                "Move {n} item to the Trash?",
                "Move {n} items to the Trash?",
            ),
        ] {
            for n in [0_i64, 1, 2, 5] {
                let tmpl = if n == 1 { one } else { many };
                let expected = tmpl.replace("{n}", &n.to_string());
                assert_eq!(tp(id, n, &[("count", Arg::Int(n))]), expected, "id={id:?} n={n}");
            }
        }

        // 4. Trash confirm permanent deletion with children (1 item + extra vs many items + extra)
        for extra in [1_i64, 2, 5] {
            let suffix = if extra == 1 {
                "1 attached file, note or annotation set that belongs to"
            } else {
                "attached files, notes or annotation sets that belong to"
            };
            let exp_one = if extra == 1 {
                format!(
                    "1 item and {suffix} it will be deleted for good and removed from your Zotero library at the next sync. This cannot be undone."
                )
            } else {
                format!(
                    "1 item and {extra} {suffix} it will be deleted for good and removed from your Zotero library at the next sync. This cannot be undone."
                )
            };
            assert_eq!(
                tp(MsgId::TrashConfirmDeletePermBodyOneWithChildren, extra, &[("extra", Arg::Int(extra))]),
                exp_one
            );
            for items in [0_i64, 2, 5] {
                let exp_many = if extra == 1 {
                    format!(
                        "{items} items and {suffix} them will be deleted for good and removed from your Zotero library at the next sync. This cannot be undone."
                    )
                } else {
                    format!(
                        "{items} items and {extra} {suffix} them will be deleted for good and removed from your Zotero library at the next sync. This cannot be undone."
                    )
                };
                assert_eq!(
                    tp(
                        MsgId::TrashConfirmDeletePermBodyManyWithChildren,
                        extra,
                        &[("items", Arg::Int(items)), ("extra", Arg::Int(extra))],
                    ),
                    exp_many
                );
            }
        }
        for n in [0_i64, 1, 2, 5] {
            let expected = format!(
                "Remove {n} {} from \"Reading\"?",
                if n == 1 { "item" } else { "items" }
            );
            assert_eq!(
                tp(
                    MsgId::TrashConfirmRemoveColTitle,
                    n,
                    &[("count", Arg::Int(n)), ("name", Arg::Text("Reading"))],
                ),
                expected
            );
        }

        // 5. Chat question bounds & limits (with/without min/max)
        assert_eq!(
            tf(MsgId::ChatQuestionRangeChars, &[("min", Arg::Text("2")), ("max", Arg::Text("5"))]),
            "2 to 5 characters"
        );
        assert_eq!(
            tf(MsgId::ChatQuestionAtLeastChars, &[("min", Arg::Text("2"))]),
            "At least 2 characters"
        );
        assert_eq!(
            tf(MsgId::ChatQuestionAtMostChars, &[("max", Arg::Text("1"))]),
            "At most 1 characters"
        );
        assert_eq!(
            tf(MsgId::ChatQuestionRangeChoices, &[("min", Arg::Text("1")), ("max", Arg::Text("5"))]),
            "1 to 5 choices"
        );
        assert_eq!(
            tf(MsgId::ChatQuestionAtLeastChoices, &[("min", Arg::Text("1"))]),
            "At least 1 choices"
        );
        assert_eq!(
            tf(MsgId::ChatQuestionAtMostChoices, &[("max", Arg::Text("2"))]),
            "At most 2 choices"
        );
        let at_least_0 = tf(MsgId::ChatQuestionAtLeast, &[("min", Arg::Text("0"))]).to_lowercase();
        assert_eq!(
            tf(MsgId::ChatQuestionHintNumberBounds, &[("bounds", Arg::Text(&at_least_0))]),
            "A number: at least 0"
        );
        let range_1_5 = tf(
            MsgId::ChatQuestionRangeTo,
            &[("min", Arg::Text("1")), ("max", Arg::Text("5"))],
        )
        .to_lowercase();
        assert_eq!(
            tf(MsgId::ChatQuestionHintWholeNumberBounds, &[("bounds", Arg::Text(&range_1_5))]),
            "A whole number: 1 to 5"
        );

        // 6. First-sync warning (with/without Zotero dir; push off, push waiting 0/1/2/5; local)
        let backup_no_dir = t(MsgId::DialogFirstSyncBackupNoDir);
        assert_eq!(
            backup_no_dir.as_ref(),
            "Make a backup first: close Zotero, then copy the whole Zotero data folder to another place."
        );
        let copy = t(MsgId::DialogFirstSyncZoteroOrgCopy);
        let local_copy = t(MsgId::DialogFirstSyncLocalZoteroCopy);
        let backup_with_dir = tf(
            MsgId::DialogFirstSyncBackupWithDir,
            &[("folder", Arg::Ltr("/home/zotero"))],
        );
        assert_eq!(
            backup_with_dir,
            "Make a backup first: close Zotero, then copy the whole Zotero data folder (/home/zotero) to another place."
        );
        assert_eq!(
            tf(MsgId::DialogFirstSyncZoteroOrgNoPush, &[("copy", Arg::Text(&copy)), ("backup", Arg::Text(&backup_no_dir))]),
            format!(
                "Sending is off, so for now this only changes your library in Zinc.\n\nZinc copies its own library before it syncs, but going back to that copy does not undo changes on zotero.org.\n\n{backup_no_dir}"
            )
        );
        assert_eq!(
            tf(MsgId::DialogFirstSyncZoteroOrgPush, &[("copy", Arg::Text(&copy)), ("backup", Arg::Text(&backup_with_dir))]),
            format!(
                "What you change or delete in Zinc is also changed or deleted on zotero.org, and then in Zotero on all your computers. This includes your group libraries, where it changes for the other members too.\n\nZinc copies its own library before it syncs, but going back to that copy does not undo changes on zotero.org.\n\n{backup_with_dir}"
            )
        );
        for n in [1_i64, 2, 5] {
            let expected = format!(
                "What you change or delete in Zinc is also changed or deleted on zotero.org, and then in Zotero on all your computers. This includes your group libraries, where it changes for the other members too. {n} {} made in Zinc {} waiting and will be sent now.\n\nZinc copies its own library before it syncs, but going back to that copy does not undo changes on zotero.org.\n\n{backup_no_dir}",
                if n == 1 { "change" } else { "changes" },
                if n == 1 { "is" } else { "are" },
            );
            assert_eq!(
                tp(
                    MsgId::DialogFirstSyncZoteroOrgPushWaiting,
                    n,
                    &[("count", Arg::Int(n)), ("copy", Arg::Text(&copy)), ("backup", Arg::Text(&backup_no_dir))],
                ),
                expected
            );
        }
        assert_eq!(
            tf(MsgId::DialogFirstSyncLocalZoteroBody, &[("copy", Arg::Text(&local_copy)), ("backup", Arg::Text(&backup_no_dir))]),
            format!(
                "Changes and deletions made in Zotero will also be made in your library in Zinc. Zinc copies its library first, so you can go back.\n\nZinc only reads Zotero's library. Writing into it is a separate switch, and it starts off.\n\n{backup_no_dir}"
            )
        );

        // 7. Organize attachment files summaries (0, 1, 2, 5)
        for (id, prefix, prep) in [
            (MsgId::DialogOrganizeCopySummary, "Copy", "to"),
            (MsgId::DialogOrganizeMoveSummary, "Move", "to"),
            (MsgId::DialogOrganizeToStoredSummary, "Convert", "to stored files in"),
        ] {
            for n in [0_i64, 1, 2, 5] {
                let expected = format!(
                    "{prefix} {n} {} (1.5 MB) {prep} /papers",
                    if n == 1 { "file" } else { "files" }
                );
                assert_eq!(
                    tp(
                        id,
                        n,
                        &[
                            ("count", Arg::Int(n)),
                            ("size", Arg::Ltr("1.5 MB")),
                            ("dir", Arg::Ltr("/papers")),
                        ],
                    ),
                    expected
                );
            }
        }

        // 8. Integration bibliography included + omitted (0, 1, 2, 5)
        for n in [0_i64, 1, 2, 5] {
            assert_eq!(
                tp(
                    MsgId::IntBibIncludedWithOmitted,
                    n,
                    &[("count", Arg::Int(n)), ("omitted", Arg::Int(2))],
                ),
                format!(
                    "{n} {} included, 2 omitted. Click an entry to omit or restore it.",
                    if n == 1 { "reference" } else { "references" }
                )
            );
        }

        // 9. Semantic search result count, reader read-aloud page-of, doc scanner
        for n in [0_i64, 1, 2, 5] {
            let s = n.to_string();
            assert_eq!(
                tp(MsgId::ListSemanticResultCount, n, &[("formatted", Arg::Ltr(&s))]),
                format!("{n} {}", if n == 1 { "result" } else { "results" })
            );
        }
        assert_eq!(
            tf(MsgId::ReaderReadAloudPageOfHeading, &[("page", Arg::Int(2)), ("pages", Arg::Int(5))]),
            "Page 2 of 5 · heading"
        );
        assert_eq!(
            tf(MsgId::ReaderReadAloudPageOfEquation, &[("page", Arg::Int(2)), ("pages", Arg::Int(5))]),
            "Page 2 of 5 · equation"
        );
        assert_eq!(
            tf(
                MsgId::DocScanNotesLeftAsIs,
                &[
                    ("base", Arg::Text("5 note(s), 2 with Zinc citations")),
                    ("count", Arg::Int(1)),
                    ("problems", Arg::Text("a.md: bad key")),
                ],
            ),
            "5 note(s), 2 with Zinc citations · 1 left as they are: a.md: bad key"
        );

        // 10. Settings counts (BBT stale keys, fulltext proxies, watched folders, Zotero local)
        for n in [0_i64, 1, 2, 5] {
            let ns = n.to_string();
            assert_eq!(
                tp(MsgId::SettingsBbtStaleKeysDesc, n, &[("n", Arg::Text(&ns))]),
                format!(
                    "{n} citation {} out of date with the formula. Refresh all citation keys to regenerate {}.",
                    if n == 1 { "key is" } else { "keys are" },
                    if n == 1 { "it" } else { "them" },
                )
            );
            assert_eq!(
                tp(MsgId::SettingsFulltextProxyRulesCount, n, &[("n", Arg::Text(&ns))]),
                format!(
                    "{n} browser-detected proxy {} active in General > Proxies.",
                    if n == 1 { "rule" } else { "rules" }
                )
            );
            assert_eq!(
                tp(MsgId::SettingsWatchedCountBadge, n, &[("n", Arg::Text(&ns))]),
                format!("Watching {n} {}", if n == 1 { "folder" } else { "folders" })
            );
            assert_eq!(
                tp(MsgId::SettingsZlChangesWaiting, n, &[("n", Arg::Text(&ns))]),
                format!("{n} {} waiting to write", if n == 1 { "change" } else { "changes" })
            );
        }
        assert_eq!(
            tf(MsgId::SettingsBbtPreviewSelected, &[("key", Arg::Text("(empty)"))]),
            "Preview for the selected item: (empty)"
        );

        // 11. Drop files (0, 2, 5 + 1 uses dedicated singular messages)
        assert_eq!(
            tf(MsgId::StateDropAttachOne, &[("title", Arg::Text("(untitled)"))]),
            "Attach to \u{201c}(untitled)\u{201d}"
        );
        assert_eq!(
            tf(MsgId::StateDropAddNewOne, &[("place", Arg::Text("My Library"))]),
            "Add as a new item to \u{201c}My Library\u{201d}"
        );
        for n in [0_i64, 2, 5] {
            assert_eq!(
                tp(
                    MsgId::StateDropAttachMany,
                    n,
                    &[("count", Arg::Int(n)), ("title", Arg::Text("Paper"))],
                ),
                format!("Attach {n} files to \u{201c}Paper\u{201d}")
            );
            assert_eq!(
                tp(
                    MsgId::StateDropAddNewMany,
                    n,
                    &[("count", Arg::Int(n)), ("place", Arg::Text("My Library"))],
                ),
                format!("Add as {n} new items to \u{201c}My Library\u{201d}")
            );
        }

        // 12. Permission question claimant & allowed programs (with/without name & origin)
        assert_eq!(t(MsgId::QuestionClaimantUnnamed).as_ref(), "A program on this computer");
        assert_eq!(
            tf(MsgId::QuestionClaimantNamed, &[("name", Arg::Text("Obsidian"))]),
            "A program that calls itself \u{201c}Obsidian\u{201d}"
        );
        assert_eq!(
            tf(
                MsgId::QuestionClaimantUnnamedExt,
                &[("origin", Arg::Ltr("chrome-extension://abc"))],
            ),
            "A program on this computer and says that it is the browser extension chrome-extension://abc"
        );
        assert_eq!(
            tf(
                MsgId::QuestionClaimantNamedExt,
                &[
                    ("name", Arg::Text("Connector")),
                    ("origin", Arg::Ltr("chrome-extension://abc")),
                ],
            ),
            "A program that calls itself \u{201c}Connector\u{201d} and says that it is the browser extension chrome-extension://abc"
        );
        assert_eq!(
            tf(MsgId::SettingsPortAllowedOn, &[("day", Arg::Ltr("2026-12-31"))]),
            "Allowed on 2026-12-31"
        );
        assert_eq!(
            tf(
                MsgId::SettingsPortAllowedOnOrigin,
                &[
                    ("day", Arg::Ltr("2026-12-31")),
                    ("origin", Arg::Ltr("chrome-extension://abc")),
                ],
            ),
            "Allowed on 2026-12-31, chrome-extension://abc"
        );
    }
}
