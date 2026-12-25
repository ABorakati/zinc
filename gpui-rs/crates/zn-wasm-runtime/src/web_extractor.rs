//! Sandboxed `zinc:plugin/web-extractor@0.1.0` host-side types, registry, and dispatch helpers.
//!
//! Mirrors `plugin-api/wit/extract.wit` (`interface web-extractor`):
//! - `record extract-input { url: string, html: string, content-type: option<string> }`
//! - `record detect-result { item-type: string, label: option<string>, priority: u16, multi-item: bool }`
//! - `record extracted-item { item-json: json, pdf-urls: list<string>, snapshot-title: option<string> }`
//! - `detect: func(input: extract-input) -> result<option<detect-result>, error>`
//! - `extract: func(input: extract-input) -> result<list<extracted-item>, error>`
//!
//! All data types and [`WebExtractorRegistry`] are target-independent (usable on both desktop
//! native and `wasm32-unknown-unknown`). Live Wasmtime Component Model dispatch lives on
//! [`crate::PluginHostRuntime`] (gated behind `#[cfg(not(target_arch = "wasm32"))]`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use zn_plugin_sup::{WireError, WireResult};

use crate::PluginHostRuntime;
#[cfg(not(target_arch = "wasm32"))]
use crate::translator_js::TranslatorRunOptions;
#[cfg(not(target_arch = "wasm32"))]
use crate::translators::{TranslatorCatalog, TranslatorMeta};

/// Short WIT interface name (`zinc:plugin/web-extractor@0.1.0`).
pub const WEB_EXTRACTOR_IFACE: &str = "web-extractor";
/// WIT export function for page detection.
pub const WEB_EXTRACTOR_DETECT_FN: &str = "detect";
/// WIT export function for metadata extraction.
pub const WEB_EXTRACTOR_EXTRACT_FN: &str = "extract";

/// Default precedence rank (matches Zotero's standard site-specific translator priority; lower runs first).
pub const DEFAULT_WEB_EXTRACTOR_PRIORITY: u16 = 100;
/// Priority tier for Zinc's built-in native Rust HTML metadata extractor when structured/scholarly
/// metadata or identifier enrichment is found. Installed site WASM plugins (`< 500`) run first.
pub const NATIVE_RICH_EXTRACTOR_PRIORITY: u16 = 500;
/// Base priority offset for optional user-installed Zotero JS site translators when run inside a
/// unified [`WebExtractorRegistry`] (`1000..=1499`, after rich native extraction and before generic
/// webpage fallback).
pub const ZOTERO_TRANSLATOR_PRIORITY_OFFSET: u16 = 1_000;
/// Priority tier for Zinc's built-in native generic `webpage` fallback (runs last).
pub const NATIVE_WEBPAGE_FALLBACK_PRIORITY: u16 = 1_500;
/// Registry ID used when registering [`CatalogWebExtractorAdapter`] into a [`WebExtractorRegistry`].
pub const ZOTERO_CATALOG_EXTRACTOR_ID: &str = "zinc:zotero-translators";
/// Generic Zotero web translators superseded by Zinc's built-in native Rust HTML metadata extractor
/// (`Embedded Metadata`, `DOI`, and `COinS`).
pub const GENERIC_ZOTERO_TRANSLATOR_IDS: &[&str] = &[
    "951c027d-74ac-47d4-a107-9c3069ab7b48", // Embedded Metadata
    "c159dcfe-8a53-4301-a499-30f6549c340d", // DOI
    "05d07af9-105a-4572-99f6-a8e231c0daef", // COinS
];
/// Default per-call wall-clock deadline for `web-extractor.detect` (milliseconds).
pub const WEB_EXTRACT_DETECT_DEADLINE_MS: u64 = 3_000;
/// Default per-call wall-clock deadline for `web-extractor.extract` (milliseconds).
pub const WEB_EXTRACT_DEADLINE_MS: u64 = 10_000;
/// Maximum HTML payload handed to a plugin in a single call (8 MiB).
pub const MAX_EXTRACT_HTML_BYTES: usize = 8 * 1024 * 1024;
/// Maximum extracted items accepted from a single `extract` call.
pub const MAX_EXTRACTED_ITEMS: usize = 500;
/// Maximum candidate PDF URLs accepted per extracted item.
pub const MAX_PDF_URLS_PER_ITEM: usize = 32;

const fn default_web_extractor_priority() -> u16 {
    DEFAULT_WEB_EXTRACTOR_PRIORITY
}

/// Host -> plugin payload for `web-extractor.detect` and `web-extractor.extract`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtractInput {
    pub url: String,
    pub html: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

impl WebExtractInput {
    pub fn new(url: impl Into<String>, html: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            html: html.into(),
            content_type: None,
        }
    }

    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        let trimmed = content_type.into().trim().to_owned();
        self.content_type = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Validates that the input is non-empty and within sandbox payload size limits.
    pub fn validate(&self) -> Result<(), String> {
        if self.url.trim().is_empty() {
            return Err("invalid-argument: extract-input.url must not be empty".to_owned());
        }
        if self.html.len() > MAX_EXTRACT_HTML_BYTES {
            return Err(format!(
                "limit-exceeded: extract-input.html exceeds {} bytes (got {})",
                MAX_EXTRACT_HTML_BYTES,
                self.html.len()
            ));
        }
        Ok(())
    }

    /// Serializes into the Component Model JSON wire shape expected by `json_to_component_val`.
    pub fn to_wit_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("url".to_owned(), Value::String(self.url.clone()));
        obj.insert("html".to_owned(), Value::String(self.html.clone()));
        if let Some(ct) = &self.content_type {
            obj.insert("contentType".to_owned(), Value::String(ct.clone()));
        } else {
            obj.insert("contentType".to_owned(), Value::Null);
        }
        Value::Object(obj)
    }

    /// Parses from the Component Model JSON wire shape (accepts camelCase or kebab-case keys).
    pub fn from_wit_json(value: &Value) -> Result<Self, String> {
        let obj = value
            .as_object()
            .ok_or_else(|| "expected object for extract-input".to_owned())?;
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing string field 'url' in extract-input".to_owned())?
            .to_owned();
        let html = obj
            .get("html")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing string field 'html' in extract-input".to_owned())?
            .to_owned();
        let content_type = obj
            .get("contentType")
            .or_else(|| obj.get("content-type"))
            .and_then(|v| match v {
                Value::Null => None,
                Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            });
        Ok(Self {
            url,
            html,
            content_type,
        })
    }
}

/// Positive detection verdict returned by `web-extractor.detect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDetectResult {
    /// Zotero item type (e.g. `"journalArticle"`, `"book"`, `"webpage"`, or `"multiple"`).
    pub item_type: String,
    /// Optional human-readable label for this extractor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Precedence rank across extractors (lower number runs first; 100 is standard default).
    pub priority: u16,
    /// True when the page holds multiple selectable items (e.g. search results, TOC).
    pub multi_item: bool,
}

impl WebDetectResult {
    /// Serializes into the Component Model JSON wire shape.
    pub fn to_wit_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("itemType".to_owned(), Value::String(self.item_type.clone()));
        if let Some(label) = &self.label {
            obj.insert("label".to_owned(), Value::String(label.clone()));
        }
        obj.insert("priority".to_owned(), json!(self.priority));
        obj.insert("multiItem".to_owned(), Value::Bool(self.multi_item));
        Value::Object(obj)
    }

    /// Parses `option<detect-result>` from the Component Model JSON wire shape.
    /// `Value::Null` represents `None` (the plugin does not handle this page).
    pub fn from_wit_json(value: &Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        let obj = value
            .as_object()
            .ok_or_else(|| format!("expected object or null for detect-result, got {value}"))?;
        let item_type = obj
            .get("itemType")
            .or_else(|| obj.get("item-type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "detect-result missing non-empty string field 'itemType'".to_owned())?
            .to_owned();
        let label = obj
            .get("label")
            .and_then(|v| match v {
                Value::Null => None,
                Value::String(s) => {
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }
                _ => None,
            });
        let priority_u64 = obj
            .get("priority")
            .and_then(Value::as_u64)
            .ok_or_else(|| "detect-result missing integer field 'priority'".to_owned())?;
        let priority = u16::try_from(priority_u64)
            .map_err(|_| format!("detect-result.priority out of u16 range: {priority_u64}"))?;
        let multi_item = obj
            .get("multiItem")
            .or_else(|| obj.get("multi-item"))
            .and_then(Value::as_bool)
            .ok_or_else(|| "detect-result missing boolean field 'multiItem'".to_owned())?;
        Ok(Some(Self {
            item_type,
            label,
            priority,
            multi_item,
        }))
    }
}

/// One bibliographic item returned by `web-extractor.extract`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtractedItem {
    /// Zotero Web API item JSON text (must parse to a JSON object).
    pub item_json: String,
    /// Candidate full-text PDF URLs associated with the item.
    #[serde(default)]
    pub pdf_urls: Vec<String>,
    /// Optional title for an HTML snapshot attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_title: Option<String>,
}

impl WebExtractedItem {
    /// Parses `item_json` into a `serde_json::Value` and verifies it is a JSON object.
    pub fn parsed_item(&self) -> Result<Value, String> {
        let parsed: Value = serde_json::from_str(&self.item_json)
            .map_err(|e| format!("invalid extracted-item.itemJson: {e}"))?;
        if !parsed.is_object() {
            return Err("extracted-item.itemJson must be a JSON object".to_owned());
        }
        Ok(parsed)
    }

    /// Serializes into the Component Model JSON wire shape.
    pub fn to_wit_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("itemJson".to_owned(), Value::String(self.item_json.clone()));
        obj.insert(
            "pdfUrls".to_owned(),
            Value::Array(
                self.pdf_urls
                    .iter()
                    .map(|u| Value::String(u.clone()))
                    .collect(),
            ),
        );
        if let Some(title) = &self.snapshot_title {
            obj.insert("snapshotTitle".to_owned(), Value::String(title.clone()));
        }
        Value::Object(obj)
    }

    /// Parses one `extracted-item` record from the Component Model JSON wire shape.
    pub fn from_wit_json(value: &Value) -> Result<Self, String> {
        let obj = value
            .as_object()
            .ok_or_else(|| format!("expected object for extracted-item, got {value}"))?;
        let item_json = match obj.get("itemJson").or_else(|| obj.get("item-json")) {
            Some(Value::String(s)) => {
                let parsed: Value = serde_json::from_str(s)
                    .map_err(|e| format!("extracted-item.itemJson is not valid JSON: {e}"))?;
                if !parsed.is_object() {
                    return Err("extracted-item.itemJson must encode a JSON object".to_owned());
                }
                s.clone()
            }
            Some(Value::Object(_)) => serde_json::to_string(
                obj.get("itemJson")
                    .or_else(|| obj.get("item-json"))
                    .unwrap(),
            )
            .map_err(|e| format!("failed to serialize extracted-item.itemJson: {e}"))?,
            _ => {
                return Err("extracted-item missing string field 'itemJson'".to_owned());
            }
        };

        let pdf_urls_val = obj
            .get("pdfUrls")
            .or_else(|| obj.get("pdf-urls"))
            .ok_or_else(|| "extracted-item missing list field 'pdfUrls'".to_owned())?;
        let pdf_arr = pdf_urls_val
            .as_array()
            .ok_or_else(|| "extracted-item.pdfUrls must be a JSON array".to_owned())?;
        if pdf_arr.len() > MAX_PDF_URLS_PER_ITEM {
            return Err(format!(
                "extracted-item.pdfUrls exceeds cap of {MAX_PDF_URLS_PER_ITEM} URLs"
            ));
        }
        let mut pdf_urls = Vec::with_capacity(pdf_arr.len());
        for entry in pdf_arr {
            let u = entry
                .as_str()
                .ok_or_else(|| "extracted-item.pdfUrls entries must be strings".to_owned())?
                .trim();
            if !u.is_empty() {
                pdf_urls.push(u.to_owned());
            }
        }

        let snapshot_title = obj
            .get("snapshotTitle")
            .or_else(|| obj.get("snapshot-title"))
            .and_then(|v| match v {
                Value::Null => None,
                Value::String(s) => {
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }
                _ => None,
            });

        Ok(Self {
            item_json,
            pdf_urls,
            snapshot_title,
        })
    }

    /// Parses `list<extracted-item>` from the Component Model JSON wire shape.
    pub fn list_from_wit_json(value: &Value) -> Result<Vec<Self>, String> {
        let arr = value
            .as_array()
            .ok_or_else(|| format!("expected array for list<extracted-item>, got {value}"))?;
        if arr.len() > MAX_EXTRACTED_ITEMS {
            return Err(format!(
                "web-extractor.extract returned {} items, exceeding cap of {MAX_EXTRACTED_ITEMS}",
                arr.len()
            ));
        }
        arr.iter().map(Self::from_wit_json).collect()
    }
}

/// Optional static `web_extractor` block from a plugin's `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebExtractorManifestConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub url_patterns: Vec<String>,
    #[serde(default = "default_web_extractor_priority")]
    pub priority: u16,
}

impl Default for WebExtractorManifestConfig {
    fn default() -> Self {
        Self {
            label: None,
            url_patterns: Vec::new(),
            priority: DEFAULT_WEB_EXTRACTOR_PRIORITY,
        }
    }
}

impl WebExtractorManifestConfig {
    /// Parses the optional top-level `"web_extractor"` object from a raw manifest JSON document.
    pub fn parse_from_manifest(raw_manifest: &Value) -> Option<Self> {
        let obj = raw_manifest.get("web_extractor")?.as_object()?;
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let url_patterns = obj
            .get("url_patterns")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let priority = obj
            .get("priority")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(DEFAULT_WEB_EXTRACTOR_PRIORITY);
        Some(Self {
            label,
            url_patterns,
            priority,
        })
    }

    /// Returns `true` if `url` passes the optional regex pre-filter (empty list matches every URL).
    pub fn matches_url(&self, url: &str) -> bool {
        url_patterns_match(&self.url_patterns, url)
    }
}

/// Returns `true` if `patterns` is empty or at least one valid regex matches `url`.
pub fn url_patterns_match(patterns: &[String], url: &str) -> bool {
    if patterns.is_empty() {
        return true;
    }
    patterns
        .iter()
        .any(|pat| Regex::new(pat).is_ok_and(|re| re.is_match(url)))
}

/// Summary of an enabled plugin registered to participate in `web-extractor` dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtractorRegistration {
    pub plugin_id: String,
    pub label: String,
    #[serde(default)]
    pub url_patterns: Vec<String>,
    pub default_priority: u16,
    /// True when the plugin's live component or handler is currently loaded and exports `web-extractor`.
    pub active: bool,
}

impl WebExtractorRegistration {
    pub fn matches_url(&self, url: &str) -> bool {
        url_patterns_match(&self.url_patterns, url)
    }
}

/// Positive detection paired with the plugin that reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDetectMatch {
    pub plugin_id: String,
    pub label: String,
    pub result: WebDetectResult,
}

/// Sorts positive detections in canonical precedence order: ascending `priority` (lower runs
/// first, matching Zotero translators), then ascending `plugin_id` for determinism.
pub fn sort_detect_matches(matches: &mut [WebDetectMatch]) {
    matches.sort_by(|a, b| {
        a.result
            .priority
            .cmp(&b.result.priority)
            .then_with(|| a.plugin_id.cmp(&b.plugin_id))
    });
}

/// Isolated failure from a single plugin during `detect` or `extract`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtractFailure {
    pub plugin_id: String,
    /// `"detect"` or `"extract"`.
    pub phase: String,
    pub message: String,
    pub timed_out: bool,
}

/// Result of running `web-extractor.detect` across all enabled plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebDetectReport {
    /// Priority-sorted positive matches (lowest `priority` first).
    pub matches: Vec<WebDetectMatch>,
    /// Non-fatal per-plugin errors isolated so healthy plugins still report detections.
    pub errors: Vec<WebExtractFailure>,
}

/// Successful extraction outcome from one plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtractOutcome {
    pub plugin_id: String,
    pub label: String,
    pub detect: WebDetectResult,
    pub items: Vec<WebExtractedItem>,
    /// Errors from other plugins skipped before this plugin succeeded.
    #[serde(default)]
    pub skipped_errors: Vec<WebExtractFailure>,
}

/// Result of running priority-ordered detection followed by extraction across enabled plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtractBestReport {
    pub outcome: Option<WebExtractOutcome>,
    /// All isolated errors recorded during detection and any failed higher-priority extraction attempts.
    pub errors: Vec<WebExtractFailure>,
}

/// Error returned by a [`WebExtractorHandler`] implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebExtractorCallError {
    /// Plugin does not export `web-extractor` (treated as a silent skip, never recorded as an error).
    NotSupported,
    /// Typed WIT `types.error` returned by the plugin.
    Wit {
        tag: String,
        message: Option<String>,
    },
    /// Per-call wall-clock deadline expired.
    Timeout { ms: u64 },
    /// WASM trap or runtime fault inside the plugin sandbox.
    Trap(String),
    /// Malformed payload returned by the plugin.
    InvalidResponse(String),
}

impl WebExtractorCallError {
    pub fn into_failure(self, plugin_id: &str, phase: &str) -> Option<WebExtractFailure> {
        match self {
            Self::NotSupported => None,
            Self::Wit { tag, message } => Some(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: phase.to_owned(),
                message: match message {
                    Some(msg) if !msg.is_empty() => format!("{tag}: {msg}"),
                    _ => tag,
                },
                timed_out: false,
            }),
            Self::Timeout { ms } => Some(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: phase.to_owned(),
                message: format!("timed out after {ms} ms"),
                timed_out: true,
            }),
            Self::Trap(msg) => Some(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: phase.to_owned(),
                message: format!("trap: {msg}"),
                timed_out: false,
            }),
            Self::InvalidResponse(msg) => Some(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: phase.to_owned(),
                message: format!("invalid response: {msg}"),
                timed_out: false,
            }),
        }
    }
}

/// Formats a `zn_plugin_sup::WireError` returned from Wasmtime component invocation into a
/// [`WebExtractorCallError`], mapping `NoSuchExport` cleanly to `NotSupported`.
pub fn wire_error_to_call_error(err: &WireError) -> WebExtractorCallError {
    match err {
        WireError::NoSuchExport { .. } | WireError::NotLoaded { .. } => {
            WebExtractorCallError::NotSupported
        }
        WireError::Timeout { ms, .. } => WebExtractorCallError::Timeout { ms: *ms },
        WireError::Trap { message, .. } => WebExtractorCallError::Trap(message.clone()),
        WireError::Wit { payload } => {
            let tag = payload
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or("internal")
                .to_owned();
            let message = payload.get("val").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => Some(other.to_string()),
            });
            WebExtractorCallError::Wit { tag, message }
        }
        WireError::Internal { message } => WebExtractorCallError::Trap(message.clone()),
        other => WebExtractorCallError::Trap(format!("{other:?}")),
    }
}

/// Converts a Wasmtime `WireResult` from `web-extractor.detect` into a typed verdict.
pub fn wire_result_to_detect(
    res: WireResult,
) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
    match res {
        WireResult::Ok(val) => {
            WebDetectResult::from_wit_json(&val).map_err(WebExtractorCallError::InvalidResponse)
        }
        WireResult::Err(err) => Err(wire_error_to_call_error(&err)),
    }
}

/// Converts a Wasmtime `WireResult` from `web-extractor.extract` into typed extracted items.
pub fn wire_result_to_extracted_items(
    res: WireResult,
) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
    match res {
        WireResult::Ok(val) => WebExtractedItem::list_from_wit_json(&val)
            .map_err(WebExtractorCallError::InvalidResponse),
        WireResult::Err(err) => Err(wire_error_to_call_error(&err)),
    }
}

/// Synchronous handler trait for a plugin's `web-extractor` implementation.
///
/// Used by [`WebExtractorRegistry`] and by [`crate::PluginHostRuntime`] for native/in-process
/// extractors and test harnesses alongside live Wasmtime components.
pub trait WebExtractorHandler: Send + Sync {
    fn detect(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Option<WebDetectResult>, WebExtractorCallError>;

    fn extract(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError>;
}

struct RegisteredExtractor {
    plugin_id: String,
    label: String,
    url_patterns: Vec<String>,
    default_priority: u16,
    enabled: bool,
    handler: Option<Box<dyn WebExtractorHandler>>,
}

/// Target-independent registry & priority-sorted dispatcher for `web-extractor` plugins.
///
/// Supports:
/// - registering plugins with or without a `web-extractor` implementation (plugins without one are
///   gracefully skipped),
/// - optional URL regex pre-filtering,
/// - deterministic priority sorting (`priority ASC`, then `plugin_id ASC`),
/// - full error isolation so a failing/trapping/timing-out plugin never blocks healthy plugins.
#[derive(Default)]
pub struct WebExtractorRegistry {
    entries: BTreeMap<String, RegisteredExtractor>,
}

impl std::fmt::Debug for WebExtractorRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebExtractorRegistry")
            .field("count", &self.entries.len())
            .finish()
    }
}

impl WebExtractorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a plugin that implements `web-extractor`.
    pub fn register(
        &mut self,
        plugin_id: impl Into<String>,
        label: impl Into<String>,
        url_patterns: Vec<String>,
        default_priority: u16,
        enabled: bool,
        handler: Box<dyn WebExtractorHandler>,
    ) {
        let plugin_id = plugin_id.into();
        self.entries.insert(
            plugin_id.clone(),
            RegisteredExtractor {
                plugin_id,
                label: label.into(),
                url_patterns,
                default_priority,
                enabled,
                handler: Some(handler),
            },
        );
    }

    /// Registers a plugin that does NOT implement `web-extractor` (verifies graceful skip).
    pub fn register_without_extractor(
        &mut self,
        plugin_id: impl Into<String>,
        label: impl Into<String>,
        enabled: bool,
    ) {
        let plugin_id = plugin_id.into();
        self.entries.insert(
            plugin_id.clone(),
            RegisteredExtractor {
                plugin_id,
                label: label.into(),
                url_patterns: Vec::new(),
                default_priority: DEFAULT_WEB_EXTRACTOR_PRIORITY,
                enabled,
                handler: None,
            },
        );
    }

    pub fn unregister(&mut self, plugin_id: &str) -> bool {
        self.entries.remove(plugin_id).is_some()
    }

    pub fn set_enabled(&mut self, plugin_id: &str, enabled: bool) -> bool {
        if let Some(entry) = self.entries.get_mut(plugin_id) {
            entry.enabled = enabled;
            true
        } else {
            false
        }
    }

    /// Lists enabled plugins that implement `web-extractor`, sorted by `(default_priority ASC, plugin_id ASC)`.
    pub fn list_enabled(&self) -> Vec<WebExtractorRegistration> {
        let mut out: Vec<WebExtractorRegistration> = self
            .entries
            .values()
            .filter(|e| e.enabled && e.handler.is_some())
            .map(|e| WebExtractorRegistration {
                plugin_id: e.plugin_id.clone(),
                label: e.label.clone(),
                url_patterns: e.url_patterns.clone(),
                default_priority: e.default_priority,
                active: true,
            })
            .collect();
        out.sort_by(|a, b| {
            a.default_priority
                .cmp(&b.default_priority)
                .then_with(|| a.plugin_id.cmp(&b.plugin_id))
        });
        out
    }

    /// Runs `detect` across all enabled, URL-matching plugins and returns priority-sorted matches
    /// alongside any isolated per-plugin errors.
    pub fn detect_all(&mut self, input: &WebExtractInput) -> WebDetectReport {
        let mut report = WebDetectReport::default();
        if let Err(msg) = input.validate() {
            report.errors.push(WebExtractFailure {
                plugin_id: "<host>".to_owned(),
                phase: WEB_EXTRACTOR_DETECT_FN.to_owned(),
                message: msg,
                timed_out: false,
            });
            return report;
        }

        let mut candidate_order: Vec<(u16, String)> = self
            .entries
            .values()
            .filter(|e| e.enabled && e.handler.is_some() && url_patterns_match(&e.url_patterns, &input.url))
            .map(|e| (e.default_priority, e.plugin_id.clone()))
            .collect();
        candidate_order.sort();

        for (_, plugin_id) in candidate_order {
            let Some(entry) = self.entries.get_mut(&plugin_id) else {
                continue;
            };
            let Some(handler) = entry.handler.as_mut() else {
                continue;
            };
            match handler.detect(input) {
                Ok(Some(det)) => {
                    let label = det.label.clone().unwrap_or_else(|| entry.label.clone());
                    report.matches.push(WebDetectMatch {
                        plugin_id: entry.plugin_id.clone(),
                        label,
                        result: det,
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    if let Some(failure) = err.into_failure(&entry.plugin_id, WEB_EXTRACTOR_DETECT_FN) {
                        report.errors.push(failure);
                    }
                }
            }
        }

        sort_detect_matches(&mut report.matches);
        report
    }

    /// Runs `extract` on a single enabled plugin by ID.
    pub fn extract_with(
        &mut self,
        plugin_id: &str,
        input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractFailure> {
        if let Err(msg) = input.validate() {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: msg,
                timed_out: false,
            });
        }
        let Some(entry) = self.entries.get_mut(plugin_id) else {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: format!("unknown plugin id: {plugin_id}"),
                timed_out: false,
            });
        };
        if !entry.enabled {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: format!("plugin '{plugin_id}' is disabled"),
                timed_out: false,
            });
        }
        let Some(handler) = entry.handler.as_mut() else {
            return Err(WebExtractFailure {
                plugin_id: plugin_id.to_owned(),
                phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                message: format!("plugin '{plugin_id}' does not export web-extractor"),
                timed_out: false,
            });
        };
        match handler.extract(input) {
            Ok(items) => {
                if items.len() > MAX_EXTRACTED_ITEMS {
                    return Err(WebExtractFailure {
                        plugin_id: plugin_id.to_owned(),
                        phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                        message: format!(
                            "returned {} items, exceeding cap of {MAX_EXTRACTED_ITEMS}",
                            items.len()
                        ),
                        timed_out: false,
                    });
                }
                for item in &items {
                    if let Err(msg) = item.parsed_item() {
                        return Err(WebExtractFailure {
                            plugin_id: plugin_id.to_owned(),
                            phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                            message: msg,
                            timed_out: false,
                        });
                    }
                }
                Ok(items)
            }
            Err(err) => Err(err
                .into_failure(plugin_id, WEB_EXTRACTOR_EXTRACT_FN)
                .unwrap_or_else(|| WebExtractFailure {
                    plugin_id: plugin_id.to_owned(),
                    phase: WEB_EXTRACTOR_EXTRACT_FN.to_owned(),
                    message: format!("plugin '{plugin_id}' does not export web-extractor"),
                    timed_out: false,
                })),
        }
    }

    /// Runs `detect_all`, then tries `extract` in priority order until a plugin returns one or more
    /// valid items. Failures in higher-priority plugins are isolated and recorded so lower-priority
    /// plugins can still succeed.
    pub fn extract_best(&mut self, input: &WebExtractInput) -> WebExtractBestReport {
        let detect_report = self.detect_all(input);
        let mut errors = detect_report.errors;

        for matched in detect_report.matches {
            match self.extract_with(&matched.plugin_id, input) {
                Ok(items) if !items.is_empty() => {
                    return WebExtractBestReport {
                        outcome: Some(WebExtractOutcome {
                            plugin_id: matched.plugin_id,
                            label: matched.label,
                            detect: matched.result,
                            items,
                            skipped_errors: errors.clone(),
                        }),
                        errors,
                    };
                }
                Ok(_) => {
                    // Empty extraction result: fall through to next lower-priority match.
                }
                Err(failure) => {
                    errors.push(failure);
                }
            }
        }

        WebExtractBestReport {
            outcome: None,
            errors,
        }
    }
}

/// Bridges an individual active plugin in [`PluginHostRuntime`] into a [`WebExtractorRegistry`] so
/// installed WASM `.znplugin` extractors, built-in native extractors, and optional user-installed
/// Zotero translators run through one priority-sorted, error-isolated pipeline.
struct PluginHostSingleExtractor {
    plugin_id: String,
    plugin_host: Arc<Mutex<PluginHostRuntime>>,
}

impl PluginHostSingleExtractor {
    fn map_failure(failure: WebExtractFailure) -> WebExtractorCallError {
        if failure.timed_out {
            WebExtractorCallError::Timeout {
                ms: if failure.phase == WEB_EXTRACTOR_DETECT_FN {
                    WEB_EXTRACT_DETECT_DEADLINE_MS
                } else {
                    WEB_EXTRACT_DEADLINE_MS
                },
            }
        } else {
            WebExtractorCallError::Trap(failure.message)
        }
    }
}

impl WebExtractorHandler for PluginHostSingleExtractor {
    fn detect(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
        let mut host = self
            .plugin_host
            .lock()
            .map_err(|_| WebExtractorCallError::Trap("plugin host lock poisoned".to_owned()))?;
        host.detect_web_with_plugin(&self.plugin_id, input)
            .map_err(Self::map_failure)
    }

    fn extract(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
        let mut host = self
            .plugin_host
            .lock()
            .map_err(|_| WebExtractorCallError::Trap("plugin host lock poisoned".to_owned()))?;
        host.extract_web_with_plugin(&self.plugin_id, input)
            .map_err(Self::map_failure)
    }
}

/// Registers every enabled, active, URL-matching `web-extractor` plugin from `plugin_host` into
/// `registry` using each plugin's configured manifest priority.
///
/// Returns the number of matching plugins registered. The mutex is only held briefly to snapshot
/// registrations and again inside each plugin's `detect`/`extract` call (never across HTTP I/O).
pub fn register_plugin_host_extractors(
    registry: &mut WebExtractorRegistry,
    plugin_host: Arc<Mutex<PluginHostRuntime>>,
    url: &str,
) -> usize {
    let regs = {
        let Ok(host) = plugin_host.lock() else {
            return 0;
        };
        host.list_web_extractors()
            .into_iter()
            .filter(|reg| reg.active && reg.matches_url(url))
            .collect::<Vec<_>>()
    };

    let count = regs.len();
    for reg in regs {
        let handler = PluginHostSingleExtractor {
            plugin_id: reg.plugin_id.clone(),
            plugin_host: Arc::clone(&plugin_host),
        };
        registry.register(
            reg.plugin_id,
            reg.label,
            reg.url_patterns,
            reg.default_priority,
            true,
            Box::new(handler),
        );
    }
    count
}

/// Adapts an optional user-installed [`TranslatorCatalog`] (QuickJS-NG Zotero `.js` site
/// translators) to the [`WebExtractorHandler`] trait so it participates cleanly in a unified
/// [`WebExtractorRegistry`] alongside installed WASM `.znplugin` extractors and Zinc's built-in
/// native Rust HTML metadata extractor.
///
/// By default:
/// - Generic translators (`Embedded Metadata`, `DOI`, `COinS`) are skipped because Zinc's built-in
///   Rust extractor handles those standards natively.
/// - `detect` only matches URL target regexes (zero QuickJS execution); JavaScript runs lazily in
///   `extract` only if no higher-priority extractor (WASM plugin or rich native metadata) succeeds.
/// - Reported priority is `ZOTERO_TRANSLATOR_PRIORITY_OFFSET + clamped_zotero_priority`
///   (`1000..=1499`), sitting cleanly between rich native metadata (`500`) and generic webpage
///   fallback (`1500`).
#[cfg(not(target_arch = "wasm32"))]
pub type TranslatorChoicesSink = Arc<Mutex<Vec<(String, String)>>>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct CatalogWebExtractorAdapter {
    catalog: TranslatorCatalog,
    allow_network: bool,
    skip_generic: bool,
    priority_offset: u16,
    choices_sink: Option<TranslatorChoicesSink>,
}

#[cfg(not(target_arch = "wasm32"))]
impl CatalogWebExtractorAdapter {
    pub fn new(catalog: TranslatorCatalog, allow_network: bool) -> Self {
        Self {
            catalog,
            allow_network,
            skip_generic: true,
            priority_offset: ZOTERO_TRANSLATOR_PRIORITY_OFFSET,
            choices_sink: None,
        }
    }

    /// Record `(title, key)` pairs when a multi-item translator pauses on `Zotero.selectItems`.
    pub fn with_choices_sink(mut self, sink: TranslatorChoicesSink) -> Self {
        self.choices_sink = Some(sink);
        self
    }

    pub fn with_skip_generic(mut self, skip_generic: bool) -> Self {
        self.skip_generic = skip_generic;
        self
    }

    pub fn with_priority_offset(mut self, offset: u16) -> Self {
        self.priority_offset = offset;
        self
    }

    /// Returns URL-matching site translators in priority order (excluding generic translators when
    /// `skip_generic` is enabled).
    pub fn matching_translators(&self, url: &str) -> Vec<&TranslatorMeta> {
        self.catalog
            .match_url(url)
            .into_iter()
            .filter(|meta| {
                !self.skip_generic
                    || !GENERIC_ZOTERO_TRANSLATOR_IDS.contains(&meta.translator_id.as_str())
            })
            .collect()
    }

    /// Returns `true` if at least one candidate site translator matches `url`.
    pub fn has_matching_translators(&self, url: &str) -> bool {
        !self.matching_translators(url).is_empty()
    }

    fn effective_priority(&self, raw_priority: i32) -> u16 {
        if self.priority_offset > 0 {
            let clamped = raw_priority.clamp(0, 499) as u16;
            self.priority_offset.saturating_add(clamped)
        } else {
            raw_priority.clamp(0, u16::MAX as i32) as u16
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pdf_urls_from_translator_item(item: &Map<String, Value>) -> Vec<String> {
    let Some(attachments) = item.get("attachments").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for att in attachments {
        if urls.len() >= MAX_PDF_URLS_PER_ITEM {
            break;
        }
        let is_pdf = att
            .get("mimeType")
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("application/pdf"));
        if !is_pdf {
            continue;
        }
        if let Some(u) = att
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            urls.push(u.to_owned());
        }
    }
    urls
}

#[cfg(not(target_arch = "wasm32"))]
impl WebExtractorHandler for CatalogWebExtractorAdapter {
    fn detect(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
        let matches = self.matching_translators(&input.url);
        let Some(first) = matches.first() else {
            return Ok(None);
        };
        Ok(Some(WebDetectResult {
            item_type: "webpage".to_owned(),
            label: Some(first.label.clone()),
            priority: self.effective_priority(first.priority),
            multi_item: false,
        }))
    }

    fn extract(
        &mut self,
        input: &WebExtractInput,
    ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
        let matches = self.matching_translators(&input.url);
        let mut last_err: Option<String> = None;

        for meta in matches {
            let mut opts = TranslatorRunOptions::default();
            opts.allow_network = self.allow_network;
            match self.catalog.run_web_translator_with_options(
                &meta.translator_id,
                &input.url,
                &input.html,
                opts,
            ) {
                Ok(result) => {
                    let mut out = Vec::new();
                    for val in result.items {
                        if out.len() >= MAX_EXTRACTED_ITEMS {
                            break;
                        }
                        if let Value::Object(obj) = val {
                            let pdf_urls = pdf_urls_from_translator_item(&obj);
                            if let Ok(item_json) = serde_json::to_string(&Value::Object(obj)) {
                                out.push(WebExtractedItem {
                                    item_json,
                                    pdf_urls,
                                    snapshot_title: None,
                                });
                            }
                        }
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                    if !result.choices.is_empty()
                        && let Some(sink) = &self.choices_sink
                    {
                        let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                        for c in result.choices {
                            guard.push((c.title, c.key));
                        }
                        return Ok(Vec::new());
                    }
                }
                Err(err) => {
                    last_err = Some(format!("{}: {err}", meta.label));
                }
            }
        }

        if let Some(msg) = last_err {
            Err(WebExtractorCallError::Trap(msg))
        } else {
            Ok(Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    struct StubExtractor {
        detect_fn: Box<
            dyn FnMut(&WebExtractInput) -> Result<Option<WebDetectResult>, WebExtractorCallError>
                + Send
                + Sync,
        >,
        extract_fn: Box<
            dyn FnMut(&WebExtractInput) -> Result<Vec<WebExtractedItem>, WebExtractorCallError>
                + Send
                + Sync,
        >,
    }

    impl WebExtractorHandler for StubExtractor {
        fn detect(
            &mut self,
            input: &WebExtractInput,
        ) -> Result<Option<WebDetectResult>, WebExtractorCallError> {
            (self.detect_fn)(input)
        }

        fn extract(
            &mut self,
            input: &WebExtractInput,
        ) -> Result<Vec<WebExtractedItem>, WebExtractorCallError> {
            (self.extract_fn)(input)
        }
    }

    #[test]
    fn wit_files_define_web_extractor_interface_and_worlds() {
        let wit_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugin-api/wit");
        let extract_wit =
            std::fs::read_to_string(wit_dir.join("extract.wit")).expect("read extract.wit");
        let world_wit =
            std::fs::read_to_string(wit_dir.join("world.wit")).expect("read world.wit");

        assert!(extract_wit.contains("package zinc:plugin@0.1.0;"));
        assert!(extract_wit.contains("interface web-extractor"));
        assert!(extract_wit.contains("use types.{json, error};"));
        assert!(extract_wit.contains("record extract-input"));
        assert!(extract_wit.contains("url: string,"));
        assert!(extract_wit.contains("html: string,"));
        assert!(extract_wit.contains("content-type: option<string>,"));
        assert!(extract_wit.contains("record detect-result"));
        assert!(extract_wit.contains("item-type: string,"));
        assert!(extract_wit.contains("label: option<string>,"));
        assert!(extract_wit.contains("priority: u16,"));
        assert!(extract_wit.contains("multi-item: bool,"));
        assert!(extract_wit.contains("record extracted-item"));
        assert!(extract_wit.contains("item-json: json,"));
        assert!(extract_wit.contains("pdf-urls: list<string>,"));
        assert!(extract_wit.contains("snapshot-title: option<string>,"));
        assert!(
            extract_wit.contains("detect: func(input: extract-input) -> result<option<detect-result>, error>;")
        );
        assert!(
            extract_wit.contains("extract: func(input: extract-input) -> result<list<extracted-item>, error>;")
        );

        assert!(world_wit.contains("export web-extractor;"));
        assert!(world_wit.contains("world plugin-extractor"));
    }

    #[test]
    fn manifest_schema_validates_web_extractor_world_and_metadata() {
        let schema_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugin-api/manifest.schema.json");
        let schema_str = std::fs::read_to_string(&schema_path).expect("read manifest.schema.json");
        let schema: Value =
            serde_json::from_str(&schema_str).expect("manifest.schema.json must be valid JSON");

        // `plugin-extractor` is listed in main.world.enum
        let worlds = schema
            .pointer("/properties/main/properties/world/enum")
            .and_then(Value::as_array)
            .expect("main.world.enum");
        assert!(worlds.iter().any(|w| w.as_str() == Some("plugin-extractor")));

        // `onWebExtract` is allowed in activation_events
        let act_pattern = schema
            .pointer("/properties/activation_events/items/pattern")
            .and_then(Value::as_str)
            .expect("activation_events pattern");
        let re = Regex::new(act_pattern).expect("valid activation_events regex");
        assert!(re.is_match("onWebExtract"));
        assert!(re.is_match("onStartup"));

        // Optional `web_extractor` metadata block is defined
        let we_props = schema
            .pointer("/properties/web_extractor/properties")
            .and_then(Value::as_object)
            .expect("web_extractor properties");
        assert!(we_props.contains_key("label"));
        assert!(we_props.contains_key("url_patterns"));
        assert!(we_props.contains_key("priority"));

        // Existing capability count in zn-plugin-sup remains untouched (37)
        assert_eq!(zn_plugin_sup::known_capabilities().len(), 37);

        // Parsing manifest config works cleanly
        let sample_manifest = json!({
            "manifest_version": 1,
            "id": "amazon-books@zinc.test",
            "name": "Amazon Books Extractor",
            "version": "1.0.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-extractor", "language": "rust" },
            "activation_events": ["onWebExtract"],
            "web_extractor": {
                "label": "Amazon Books",
                "url_patterns": ["^https?://(www\\.)?amazon\\.(com|co\\.uk)/"],
                "priority": 80
            }
        });
        let cfg = WebExtractorManifestConfig::parse_from_manifest(&sample_manifest)
            .expect("parse web_extractor config");
        assert_eq!(cfg.label.as_deref(), Some("Amazon Books"));
        assert_eq!(cfg.priority, 80);
        assert!(cfg.matches_url("https://www.amazon.com/dp/0131103628"));
        assert!(cfg.matches_url("https://amazon.co.uk/dp/0131103628"));
        assert!(!cfg.matches_url("https://books.google.com/books?id=123"));
    }

    #[test]
    fn wit_json_wire_round_trip_and_validation() {
        let input = WebExtractInput::new("https://example.org/paper", "<html><h1>Paper</h1></html>")
            .with_content_type("text/html; charset=utf-8");
        assert!(input.validate().is_ok());
        let wire_in = input.to_wit_json();
        assert_eq!(wire_in["url"], "https://example.org/paper");
        assert_eq!(wire_in["contentType"], "text/html; charset=utf-8");
        assert_eq!(WebExtractInput::from_wit_json(&wire_in).unwrap(), input);

        // Oversized HTML rejected cleanly
        let huge = WebExtractInput::new(
            "https://example.org/huge",
            "x".repeat(MAX_EXTRACT_HTML_BYTES + 1),
        );
        assert!(huge.validate().unwrap_err().contains("limit-exceeded"));

        // DetectResult round-trip & None handling
        assert_eq!(WebDetectResult::from_wit_json(&Value::Null).unwrap(), None);
        let det = WebDetectResult {
            item_type: "book".to_owned(),
            label: Some("Amazon Books".to_owned()),
            priority: 75,
            multi_item: false,
        };
        assert_eq!(
            WebDetectResult::from_wit_json(&det.to_wit_json()).unwrap(),
            Some(det)
        );
        // Kebab-case resilience
        let kebab_det = json!({
            "item-type": "journalArticle",
            "priority": 100,
            "multi-item": true
        });
        let parsed_kebab = WebDetectResult::from_wit_json(&kebab_det).unwrap().unwrap();
        assert_eq!(parsed_kebab.item_type, "journalArticle");
        assert!(parsed_kebab.multi_item);

        // ExtractedItem round-trip & malformed JSON rejection
        let item = WebExtractedItem {
            item_json: json!({
                "itemType": "journalArticle",
                "title": "Sandboxed Extractors"
            })
            .to_string(),
            pdf_urls: vec!["https://example.org/paper.pdf".to_owned()],
            snapshot_title: Some("Example Snapshot".to_owned()),
        };
        let wire_items = Value::Array(vec![item.to_wit_json()]);
        let parsed_items = WebExtractedItem::list_from_wit_json(&wire_items).unwrap();
        assert_eq!(parsed_items, vec![item]);
        assert_eq!(
            parsed_items[0].parsed_item().unwrap()["title"],
            "Sandboxed Extractors"
        );

        let bad_item = json!({
            "itemJson": "not valid json",
            "pdfUrls": []
        });
        assert!(WebExtractedItem::from_wit_json(&bad_item).is_err());

        let non_object_item = json!({
            "itemJson": "[1, 2, 3]",
            "pdfUrls": []
        });
        assert!(WebExtractedItem::from_wit_json(&non_object_item).is_err());
    }

    #[test]
    fn registry_priority_sorting_graceful_skip_and_url_filtering() {
        let mut reg = WebExtractorRegistry::new();

        // Plugin without web-extractor export -> must be skipped silently
        reg.register_without_extractor("notes-helper@zinc.test", "Notes Helper", true);

        // Disabled extractor -> must not run
        reg.register(
            "disabled-scraper@zinc.test",
            "Disabled",
            vec![],
            10,
            false,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| panic!("disabled plugin must not be called")),
                extract_fn: Box::new(|_| panic!("disabled plugin must not be called")),
            }),
        );

        // Generic fallback (priority 300)
        reg.register(
            "generic-meta@zinc.test",
            "Generic Fallback",
            vec![],
            300,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "webpage".to_owned(),
                        label: None,
                        priority: 300,
                        multi_item: false,
                    }))
                }),
                extract_fn: Box::new(|_| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({ "itemType": "webpage", "title": "Generic" }).to_string(),
                        pdf_urls: vec![],
                        snapshot_title: None,
                    }])
                }),
            }),
        );

        // Site-specific extractor (priority 50, URL filtered to amazon)
        reg.register(
            "amazon@zinc.test",
            "Amazon",
            vec!["^https://www\\.amazon\\.com/".to_owned()],
            50,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "book".to_owned(),
                        label: Some("Amazon Product".to_owned()),
                        priority: 50,
                        multi_item: false,
                    }))
                }),
                extract_fn: Box::new(|_| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({
                            "itemType": "book",
                            "title": "The C Programming Language",
                            "ISBN": "9780131103627"
                        })
                        .to_string(),
                        pdf_urls: vec![],
                        snapshot_title: Some("Amazon Page".to_owned()),
                    }])
                }),
            }),
        );

        // Plugin whose handler reports NotSupported -> silently skipped, zero errors
        reg.register(
            "no-export-runtime@zinc.test",
            "No Export",
            vec![],
            40,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| Err(WebExtractorCallError::NotSupported)),
                extract_fn: Box::new(|_| Err(WebExtractorCallError::NotSupported)),
            }),
        );

        let amazon_in = WebExtractInput::new("https://www.amazon.com/dp/0131103628", "<html/>");
        let report = reg.detect_all(&amazon_in);
        assert!(report.errors.is_empty());
        assert_eq!(report.matches.len(), 2);
        // Priority 50 runs before priority 300
        assert_eq!(report.matches[0].plugin_id, "amazon@zinc.test");
        assert_eq!(report.matches[0].label, "Amazon Product");
        assert_eq!(report.matches[1].plugin_id, "generic-meta@zinc.test");
        assert_eq!(report.matches[1].label, "Generic Fallback");

        // extract_best picks Amazon (priority 50)
        let best = reg.extract_best(&amazon_in);
        let outcome = best.outcome.expect("should extract");
        assert_eq!(outcome.plugin_id, "amazon@zinc.test");
        assert_eq!(outcome.items.len(), 1);
        assert_eq!(
            outcome.items[0].parsed_item().unwrap()["ISBN"],
            "9780131103627"
        );

        // On a non-Amazon URL, Amazon's URL pre-filter skips it and generic runs
        let other_in = WebExtractInput::new("https://other.example.org/post", "<html/>");
        let other_report = reg.detect_all(&other_in);
        assert_eq!(other_report.matches.len(), 1);
        assert_eq!(other_report.matches[0].plugin_id, "generic-meta@zinc.test");
    }

    #[test]
    fn registry_multi_item_extraction_and_error_isolation() {
        let mut reg = WebExtractorRegistry::new();

        // High-priority extractor that times out in detect
        reg.register(
            "slow-detect@zinc.test",
            "Slow Detect",
            vec![],
            10,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| Err(WebExtractorCallError::Timeout { ms: 3_000 })),
                extract_fn: Box::new(|_| Ok(vec![])),
            }),
        );

        // High-priority extractor that detects OK (priority 20) but traps in extract
        reg.register(
            "broken-extract@zinc.test",
            "Broken Extract",
            vec![],
            20,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "multiple".to_owned(),
                        label: Some("Broken Search".to_owned()),
                        priority: 20,
                        multi_item: true,
                    }))
                }),
                extract_fn: Box::new(|_| Err(WebExtractorCallError::Trap("out of fuel".to_owned()))),
            }),
        );

        // Healthy multi-item OPAC extractor (priority 90)
        reg.register(
            "opac-search@zinc.test",
            "OPAC Search",
            vec![],
            90,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "multiple".to_owned(),
                        label: Some("University OPAC".to_owned()),
                        priority: 90,
                        multi_item: true,
                    }))
                }),
                extract_fn: Box::new(|_| {
                    Ok(vec![
                        WebExtractedItem {
                            item_json: json!({
                                "itemType": "book",
                                "title": "Paper One"
                            })
                            .to_string(),
                            pdf_urls: vec!["https://opac.example.edu/1.pdf".to_owned()],
                            snapshot_title: Some("Result 1".to_owned()),
                        },
                        WebExtractedItem {
                            item_json: json!({
                                "itemType": "journalArticle",
                                "title": "Paper Two"
                            })
                            .to_string(),
                            pdf_urls: vec![
                                "https://opac.example.edu/2a.pdf".to_owned(),
                                "https://opac.example.edu/2b.pdf".to_owned(),
                            ],
                            snapshot_title: None,
                        },
                    ])
                }),
            }),
        );

        let input = WebExtractInput::new("https://opac.example.edu/search?q=rust", "<html>...</html>");
        let res = reg.extract_best(&input);

        // Both detect timeout and broken extract trap were isolated without stopping OPAC
        assert_eq!(res.errors.len(), 2);
        assert_eq!(res.errors[0].plugin_id, "slow-detect@zinc.test");
        assert_eq!(res.errors[0].phase, "detect");
        assert!(res.errors[0].timed_out);
        assert_eq!(res.errors[1].plugin_id, "broken-extract@zinc.test");
        assert_eq!(res.errors[1].phase, "extract");
        assert!(!res.errors[1].timed_out);
        assert!(res.errors[1].message.contains("out of fuel"));

        let outcome = res.outcome.expect("healthy multi-item plugin must succeed");
        assert_eq!(outcome.plugin_id, "opac-search@zinc.test");
        assert!(outcome.detect.multi_item);
        assert_eq!(outcome.items.len(), 2);
        assert_eq!(outcome.items[0].parsed_item().unwrap()["title"], "Paper One");
        assert_eq!(outcome.items[1].pdf_urls.len(), 2);
        assert_eq!(outcome.skipped_errors.len(), 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn wasmtime_component_val_round_trip_for_web_extractor_records() {
        use crate::sandbox::{component_val_to_json, WasmSandboxEngine};
        use wasmtime::component::Val;

        let engine = WasmSandboxEngine::new().expect("sandbox engine");
        let mut store = engine.new_store().expect("store");

        // Simulate Val returned by a component exporting `web-extractor.detect`
        let detect_val = Val::Option(Some(Box::new(Val::Record(vec![
            ("item-type".to_owned(), Val::String("book".to_owned())),
            (
                "label".to_owned(),
                Val::Option(Some(Box::new(Val::String("Google Books".to_owned())))),
            ),
            ("priority".to_owned(), Val::U16(85)),
            ("multi-item".to_owned(), Val::Bool(false)),
        ]))));
        let detect_json = component_val_to_json(&mut store, &detect_val, None).expect("Val->JSON");
        let parsed = WebDetectResult::from_wit_json(&detect_json)
            .expect("parse detect-result")
            .expect("Some(detect)");
        assert_eq!(parsed.item_type, "book");
        assert_eq!(parsed.label.as_deref(), Some("Google Books"));
        assert_eq!(parsed.priority, 85);
        assert!(!parsed.multi_item);

        // Simulate Val returned by `web-extractor.extract`
        let extract_val = Val::List(vec![Val::Record(vec![
            (
                "item-json".to_owned(),
                Val::String(json!({ "itemType": "book", "title": "Design Data-Intensive Apps" }).to_string()),
            ),
            (
                "pdf-urls".to_owned(),
                Val::List(vec![Val::String("https://books.example/sample.pdf".to_owned())]),
            ),
            (
                "snapshot-title".to_owned(),
                Val::Option(Some(Box::new(Val::String("Book Snapshot".to_owned())))),
            ),
        ])]);
        let extract_json = component_val_to_json(&mut store, &extract_val, None).expect("Val->JSON");
        let items = WebExtractedItem::list_from_wit_json(&extract_json).expect("parse items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].pdf_urls, vec!["https://books.example/sample.pdf"]);
        assert_eq!(items[0].snapshot_title.as_deref(), Some("Book Snapshot"));
        assert_eq!(
            items[0].parsed_item().unwrap()["title"],
            "Design Data-Intensive Apps"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn catalog_web_extractor_adapter_integrates_with_registry_and_respects_priority() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-web-extractor-catalog-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp translator dir");

        std::fs::write(
            dir.join("CaseRepo.js"),
            r#"{
                "translatorID": "11111111-2222-3333-4444-555555555555",
                "label": "Case Repo",
                "target": "^https?://cases\\.example\\.test/",
                "priority": 100,
                "translatorType": 4
            }
            function detectWeb(doc, url) {
                return doc.querySelector(".court") ? "case" : false;
            }
            function doWeb(doc, url) {
                var item = new Zotero.Item("case");
                item.title = doc.querySelector("h1").textContent;
                item.court = doc.querySelector(".court").textContent;
                item.url = url;
                item.complete();
            }"#,
        )
        .expect("write synthetic site translator");

        // Also include Embedded Metadata to verify generic translators are skipped by default.
        std::fs::write(
            dir.join("EmbeddedMetadata.js"),
            r#"{
                "translatorID": "951c027d-74ac-47d4-a107-9c3069ab7b48",
                "label": "Embedded Metadata",
                "target": "",
                "priority": 310,
                "translatorType": 4
            }
            function detectWeb() { return "webpage"; }
            function doWeb() {}"#,
        )
        .expect("write generic translator");

        let catalog = TranslatorCatalog::from_dir(&dir);
        let adapter = CatalogWebExtractorAdapter::new(catalog, false);
        assert!(adapter.has_matching_translators("https://cases.example.test/42"));
        assert!(!adapter.has_matching_translators("https://other.example.test/42"));

        let input = WebExtractInput::new(
            "https://cases.example.test/42",
            "<html><body><h1>Smith v Jones</h1><span class=\"court\">UKSC</span></body></html>",
        );

        // 1. Healthy high-priority WASM extractor (priority 50) beats Zotero catalog (1100).
        let mut reg = WebExtractorRegistry::new();
        reg.register(
            "wasm-cases@zinc.test",
            "WASM Cases",
            vec![r"^https?://cases\.example\.test/".to_owned()],
            50,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "case".to_owned(),
                        label: Some("WASM Cases".to_owned()),
                        priority: 50,
                        multi_item: false,
                    }))
                }),
                extract_fn: Box::new(|_| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({
                            "itemType": "case",
                            "title": "From WASM Plugin",
                        })
                        .to_string(),
                        pdf_urls: vec![],
                        snapshot_title: None,
                    }])
                }),
            }),
        );
        reg.register(
            ZOTERO_CATALOG_EXTRACTOR_ID,
            "Zotero Site Translators",
            vec![],
            ZOTERO_TRANSLATOR_PRIORITY_OFFSET,
            true,
            Box::new(adapter.clone()),
        );

        let report = reg.extract_best(&input);
        let outcome = report.outcome.expect("WASM plugin outcome");
        assert_eq!(outcome.plugin_id, "wasm-cases@zinc.test");
        assert_eq!(
            outcome.items[0].parsed_item().unwrap()["title"],
            "From WASM Plugin"
        );

        // 2. If the high-priority WASM extractor traps, WebExtractorRegistry isolates the failure
        //    and falls back cleanly to CatalogWebExtractorAdapter.
        let mut fallback_reg = WebExtractorRegistry::new();
        fallback_reg.register(
            "broken-wasm@zinc.test",
            "Broken WASM",
            vec![r"^https?://cases\.example\.test/".to_owned()],
            50,
            true,
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "case".to_owned(),
                        label: None,
                        priority: 50,
                        multi_item: false,
                    }))
                }),
                extract_fn: Box::new(|_| Err(WebExtractorCallError::Trap("wasm panic".to_owned()))),
            }),
        );
        fallback_reg.register(
            ZOTERO_CATALOG_EXTRACTOR_ID,
            "Zotero Site Translators",
            vec![],
            ZOTERO_TRANSLATOR_PRIORITY_OFFSET,
            true,
            Box::new(adapter),
        );

        let fallback_report = fallback_reg.extract_best(&input);
        let fallback_outcome = fallback_report
            .outcome
            .expect("Zotero site translator fallback outcome");
        assert_eq!(fallback_outcome.plugin_id, ZOTERO_CATALOG_EXTRACTOR_ID);
        let parsed = fallback_outcome.items[0].parsed_item().unwrap();
        // When `core/vendor/zotero` is present, Zotero's schema maps `case.title` -> `caseName`.
        assert_eq!(
            parsed
                .get("caseName")
                .or_else(|| parsed.get("title"))
                .and_then(Value::as_str),
            Some("Smith v Jones")
        );
        assert_eq!(parsed["court"], "UKSC");
        assert_eq!(fallback_report.errors.len(), 1);
        assert_eq!(fallback_report.errors[0].plugin_id, "broken-wasm@zinc.test");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn register_plugin_host_extractors_dispatches_through_unified_registry() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-web-extractor-host-{}-{nanos}",
            std::process::id()
        ));
        let plugin_dir = dir.join("yt-plugin");
        std::fs::create_dir_all(&plugin_dir).expect("create plugin dir");
        std::fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&json!({
                "manifest_version": 1,
                "id": "yt-extractor@zinc.test",
                "name": "YouTube Extractor",
                "version": "0.1.0",
                "main": {
                    "wasm": "plugin.wasm",
                    "world": "plugin-extractor"
                },
                "activation_events": ["onWebExtract"],
                "permissions": { "capabilities": [] },
                "web_extractor": {
                    "label": "YouTube Video Extractor",
                    "url_patterns": ["^https?://(www\\.)?youtube\\.com/watch"],
                    "priority": 50
                }
            }))
            .unwrap(),
        )
        .expect("write manifest");

        let mut host = PluginHostRuntime::discover_with_options(
            &[(dir.clone(), false)],
            dir.join("cache"),
            None,
        )
        .expect("discover plugins");
        host.register_web_extractor_handler(
            "yt-extractor@zinc.test",
            Box::new(StubExtractor {
                detect_fn: Box::new(|_| {
                    Ok(Some(WebDetectResult {
                        item_type: "videoRecording".to_owned(),
                        label: Some("YouTube Video Extractor".to_owned()),
                        priority: 50,
                        multi_item: false,
                    }))
                }),
                extract_fn: Box::new(|_| {
                    Ok(vec![WebExtractedItem {
                        item_json: json!({
                            "itemType": "videoRecording",
                            "title": "Rust Wasm Components",
                        })
                        .to_string(),
                        pdf_urls: vec![],
                        snapshot_title: None,
                    }])
                }),
            }),
        );

        let host = Arc::new(Mutex::new(host));
        let mut reg = WebExtractorRegistry::new();
        let non_match = register_plugin_host_extractors(
            &mut reg,
            Arc::clone(&host),
            "https://example.org/article",
        );
        assert_eq!(non_match, 0);

        let matched = register_plugin_host_extractors(
            &mut reg,
            Arc::clone(&host),
            "https://www.youtube.com/watch?v=abc123",
        );
        assert_eq!(matched, 1);

        let report = reg.extract_best(&WebExtractInput::new(
            "https://www.youtube.com/watch?v=abc123",
            "<html><head><title>Rust Wasm Components</title></head></html>",
        ));
        let outcome = report.outcome.expect("plugin host outcome");
        assert_eq!(outcome.plugin_id, "yt-extractor@zinc.test");
        assert_eq!(
            outcome.items[0].parsed_item().unwrap()["title"],
            "Rust Wasm Components"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
