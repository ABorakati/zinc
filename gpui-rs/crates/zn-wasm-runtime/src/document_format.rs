//! Document formats added by plugins.
//!
//! A plugin built for the `plugin-format` world exports `zinc:plugin/document-format`
//! (`plugin-api/wit/format.wit`) and declares a `document_format` block in its manifest. Zinc then
//! opens files of that type in the page reader, the same way it opens PDFs: the plugin decodes the
//! file, draws pages and returns their text, outline and links; the reader keeps doing everything
//! else (highlights, notes, search, thumbnails, Reading View, Read Aloud).
//!
//! This module has two halves:
//!
//! * the manifest block ([`DocumentFormatManifestConfig`]) and a process-wide registry of the
//!   formats enabled plugins provide ([`publish`], [`find`], [`find_for_bytes`]). It builds on
//!   every target, so the attachment classifier can ask it without caring where it runs;
//! * on desktop builds, [`DocumentSession`]: one opened document, backed by up to
//!   [`MAX_INSTANCES_PER_DOCUMENT`] instances of the plugin's component. Each instance holds the
//!   document's bytes in its own memory and keeps whatever state the plugin likes between calls.
//!   Sessions run on their own Wasmtime engine without fuel metering (decoding a page takes
//!   billions of guest instructions); every call is bounded by a wall-clock deadline instead, and
//!   an instance that traps or runs out of time is thrown away and made again on the next call.
//!
//! Nothing here is specific to an operating system: the plugin is one `.wasm` file that runs on
//! Windows, macOS and Linux alike, and Wasmtime compiles it for the machine it runs on.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Largest file a format plugin may ask Zinc to hand it (manifest `max_file_mb` is capped here).
pub const MAX_FILE_MB_CAP: u64 = 512;
/// `max_file_mb` when the manifest leaves it out.
pub const DEFAULT_MAX_FILE_MB: u64 = 512;
/// Most bytes at the start of a file that a signature can look at (offset plus length).
pub const MAX_SIGNATURE_END: usize = 1024 + 32;

/// True if the first 1024 bytes contain a `%PDF-` header (even after leading preamble bytes).
/// Such files always go to Zinc's built-in PDF engine and are never claimed by a plugin.
pub fn looks_like_pdf(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    head.windows(5).any(|w| w == b"%PDF-")
}

/// MIME types Zinc opens itself. A plugin cannot take them over.
const RESERVED_MIME_TYPES: &[&str] = &[
    "application/pdf",
    "application/x-pdf",
    "text/html",
    "application/xhtml+xml",
    "application/epub+zip",
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/svg+xml",
];

/// File extensions Zinc opens itself. A plugin cannot take them over.
const RESERVED_EXTENSIONS: &[&str] = &[
    "pdf", "html", "htm", "xhtml", "epub", "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg",
];

/// One byte pattern that identifies a format: `bytes` found at `offset` from the file's start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatSignature {
    pub offset: usize,
    pub bytes: Vec<u8>,
}

/// The `document_format` block of a plugin manifest (see `plugin-api/manifest.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentFormatManifestConfig {
    /// Short name of the file type for people ("DjVu").
    pub label: String,
    /// Lowercase file extensions without the dot.
    pub extensions: Vec<String>,
    /// Lowercase MIME types.
    pub mime_types: Vec<String>,
    pub signatures: Vec<FormatSignature>,
    /// Largest file Zinc hands the plugin, in bytes.
    pub max_file_bytes: u64,
}

impl DocumentFormatManifestConfig {
    /// Reads the `document_format` block of a manifest. `Ok(None)` when there is none; `Err` with
    /// a short reason when the block is there but unusable. Entries naming a type Zinc opens
    /// itself (PDF, web pages, EPUB, common images) are dropped, and the rest kept.
    pub fn parse_from_manifest(manifest: &Value) -> Result<Option<Self>, String> {
        let Some(block) = manifest.get("document_format") else {
            return Ok(None);
        };
        if block.is_null() {
            return Ok(None);
        }
        let obj = block
            .as_object()
            .ok_or_else(|| "document_format must be an object".to_owned())?;

        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "document_format.label is missing".to_owned())?;
        let label: String = label.chars().take(40).collect();

        let mut extensions = Vec::new();
        for raw in string_list(obj.get("extensions")).into_iter().take(16) {
            let ext = raw.trim().trim_start_matches('.').to_ascii_lowercase();
            if !valid_extension(&ext) {
                return Err(format!(
                    "document_format.extensions: '{raw}' is not a file extension"
                ));
            }
            if RESERVED_EXTENSIONS.contains(&ext.as_str()) {
                log::warn!("document_format: ignoring extension '{ext}', which Zinc opens itself");
                continue;
            }
            if !extensions.contains(&ext) {
                extensions.push(ext);
            }
        }

        let mut mime_types = Vec::new();
        for raw in string_list(obj.get("mime_types")).into_iter().take(16) {
            let mime = raw.trim().to_ascii_lowercase();
            if !mime.contains('/') || mime.len() > 127 || mime.chars().any(char::is_whitespace) {
                return Err(format!(
                    "document_format.mime_types: '{raw}' is not a MIME type"
                ));
            }
            if RESERVED_MIME_TYPES.contains(&mime.as_str()) {
                log::warn!("document_format: ignoring MIME type '{mime}', which Zinc opens itself");
                continue;
            }
            if !mime_types.contains(&mime) {
                mime_types.push(mime);
            }
        }

        let mut signatures = Vec::new();
        if let Some(list) = obj.get("signatures").and_then(Value::as_array) {
            for (i, sig) in list.iter().take(8).enumerate() {
                let offset = sig.get("offset").and_then(Value::as_u64).unwrap_or(0);
                if offset > 1024 {
                    return Err(format!(
                        "document_format.signatures[{i}].offset is above 1024"
                    ));
                }
                let hex = sig.get("hex").and_then(Value::as_str).unwrap_or("");
                let bytes = parse_hex(hex).ok_or_else(|| {
                    format!("document_format.signatures[{i}].hex is not 1 to 32 hex bytes")
                })?;
                if looks_like_pdf(&bytes) || (offset == 0 && bytes.starts_with(b"%PDF")) {
                    log::warn!("document_format: ignoring a signature that matches PDF files");
                    continue;
                }
                signatures.push(FormatSignature {
                    offset: offset as usize,
                    bytes,
                });
            }
        }

        if extensions.is_empty() && mime_types.is_empty() && signatures.is_empty() {
            return Err(
                "document_format names no file extension, MIME type or signature".to_owned(),
            );
        }

        let max_mb = obj
            .get("max_file_mb")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MAX_FILE_MB)
            .clamp(1, MAX_FILE_MB_CAP);

        Ok(Some(Self {
            label,
            extensions,
            mime_types,
            signatures,
            max_file_bytes: max_mb * 1024 * 1024,
        }))
    }

    /// True if `content_type` (parameters such as `; charset=` ignored) is one of this format's.
    pub fn matches_mime(&self, content_type: &str) -> bool {
        let base = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        !base.is_empty() && self.mime_types.iter().any(|m| *m == base)
    }

    /// True if the file name or path ends in one of this format's extensions.
    pub fn matches_extension(&self, name_or_path: &str) -> bool {
        let Some(ext) = extension_of(name_or_path) else {
            return false;
        };
        self.extensions.iter().any(|e| *e == ext)
    }

    /// True if one of this format's signatures is found in `head` (the first bytes of a file;
    /// [`MAX_SIGNATURE_END`] bytes are always enough). Files containing `%PDF-` anywhere in the
    /// first 1024 bytes are never matched.
    pub fn matches_bytes(&self, head: &[u8]) -> bool {
        if looks_like_pdf(head) {
            return false;
        }
        self.signatures.iter().any(|sig| {
            head.get(sig.offset..sig.offset + sig.bytes.len())
                .is_some_and(|window| window == sig.bytes.as_slice())
        })
    }
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn valid_extension(ext: &str) -> bool {
    let mut chars = ext.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    ext.len() <= 16
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '_' | '-'))
}

fn parse_hex(hex: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if digits.is_empty() || digits.len() % 2 != 0 || digits.len() > 64 {
        return None;
    }
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    digits
        .chunks(2)
        .map(|pair| Some(nibble(pair[0])? << 4 | nibble(pair[1])?))
        .collect()
}

/// The lowercase extension of a file name or path (either slash style), without the dot.
pub fn extension_of(name_or_path: &str) -> Option<String> {
    let file = name_or_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name_or_path);
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// A format that an enabled plugin provides.
#[derive(Debug, Clone)]
pub struct DocumentFormatRegistration {
    pub plugin_id: String,
    /// The plugin's display name, for messages ("DjVu Reader").
    pub plugin_name: String,
    pub config: DocumentFormatManifestConfig,
    /// The plugin's component.
    pub wasm_path: PathBuf,
    /// Where the compiled form of the component is cached between runs.
    pub cwasm_path: PathBuf,
}

/// The formats enabled plugins provide, in priority order. The process has one ([`publish`],
/// [`find`] and the other free functions use it); tests make their own.
#[derive(Debug, Default)]
pub struct FormatRegistry {
    formats: Vec<Arc<DocumentFormatRegistration>>,
    generation: u64,
}

impl FormatRegistry {
    pub const fn new() -> Self {
        Self {
            formats: Vec::new(),
            generation: 0,
        }
    }

    /// Replaces every entry; the generation moves on only if something changed.
    pub fn replace(&mut self, formats: Vec<DocumentFormatRegistration>) {
        let changed = self.formats.len() != formats.len()
            || self.formats.iter().zip(&formats).any(|(a, b)| {
                a.plugin_id != b.plugin_id || a.config != b.config || a.wasm_path != b.wasm_path
            });
        self.formats = formats.into_iter().map(Arc::new).collect();
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn formats(&self) -> &[Arc<DocumentFormatRegistration>] {
        &self.formats
    }

    /// By MIME type first, then by extension.
    pub fn find(
        &self,
        content_type: &str,
        name_or_path: &str,
    ) -> Option<Arc<DocumentFormatRegistration>> {
        self.formats
            .iter()
            .find(|f| f.config.matches_mime(content_type))
            .or_else(|| {
                self.formats
                    .iter()
                    .find(|f| f.config.matches_extension(name_or_path))
            })
            .cloned()
    }

    pub fn find_for_bytes(&self, head: &[u8]) -> Option<Arc<DocumentFormatRegistration>> {
        self.formats
            .iter()
            .find(|f| f.config.matches_bytes(head))
            .cloned()
    }

    pub fn find_by_plugin(&self, plugin_id: &str) -> Option<Arc<DocumentFormatRegistration>> {
        self.formats
            .iter()
            .find(|f| f.plugin_id == plugin_id)
            .cloned()
    }
}

static REGISTRY: RwLock<FormatRegistry> = RwLock::new(FormatRegistry::new());

fn read_registry() -> std::sync::RwLockReadGuard<'static, FormatRegistry> {
    REGISTRY.read().unwrap_or_else(|e| e.into_inner())
}

/// Set once the app's plugin host has published its formats for the first time.
static PUBLISHED: Mutex<bool> = Mutex::new(false);
static PUBLISHED_CHANGED: Condvar = Condvar::new();

/// Replaces the set of formats that plugins provide. Called whenever plugins are discovered,
/// installed, enabled, disabled or removed. When two plugins claim the same type, the one listed
/// first (the plugin host sorts by plugin id) wins.
pub fn publish(formats: Vec<DocumentFormatRegistration>) {
    REGISTRY
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .replace(formats);
    *PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()) = true;
    PUBLISHED_CHANGED.notify_all();
}

/// Whether the plugin host has published its formats yet. Until then, at startup, a file of a
/// plugin's type is not recognised.
pub fn has_published() -> bool {
    *PUBLISHED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits up to `timeout` for the first [`publish`] (plugins are found in the background at
/// startup, while reader tabs from the last session may already be opening). True once published.
pub fn wait_until_published(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
    while !*published {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        published = PUBLISHED_CHANGED
            .wait_timeout(published, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    true
}

/// Counts changes to the published formats, so callers can tell when to look again.
pub fn generation() -> u64 {
    read_registry().generation()
}

/// Every format plugins provide now.
pub fn registered() -> Vec<Arc<DocumentFormatRegistration>> {
    read_registry().formats().to_vec()
}

/// The format for an attachment with this content type and file name or path: by MIME type
/// first, then by extension.
pub fn find(content_type: &str, name_or_path: &str) -> Option<Arc<DocumentFormatRegistration>> {
    read_registry().find(content_type, name_or_path)
}

/// The format whose signature matches the first bytes of a file.
pub fn find_for_bytes(head: &[u8]) -> Option<Arc<DocumentFormatRegistration>> {
    read_registry().find_for_bytes(head)
}

/// The format a plugin with this id provides, if it is enabled.
pub fn find_by_plugin(plugin_id: &str) -> Option<Arc<DocumentFormatRegistration>> {
    read_registry().find_by_plugin(plugin_id)
}

/// What went wrong with a document a plugin opens. `Display` is short plain language that the
/// reader can show; the details go to the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentFormatError {
    /// The plugin says the file is damaged or not of its type.
    Invalid(String),
    /// The plugin says the file uses a feature it cannot read (for example a multi-file DjVu
    /// whose page files are not embedded).
    Unsupported(String),
    /// The file is larger than the plugin accepts.
    TooLarge { limit_mb: u64 },
    /// A call took longer than its time limit.
    TimedOut,
    /// The plugin stopped with an error, or returned something malformed.
    Failed(String),
    /// Opening documents through plugins is not possible here (browser edition, engine error).
    Unavailable(String),
}

impl std::fmt::Display for DocumentFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) if m.is_empty() => {
                write!(f, "The file is damaged or of another type.")
            }
            Self::Invalid(m) => write!(f, "The file is damaged or of another type: {m}"),
            Self::Unsupported(m) if m.is_empty() => {
                write!(f, "This file uses a feature that cannot be read yet.")
            }
            Self::Unsupported(m) => {
                write!(f, "This file uses a feature that cannot be read yet: {m}")
            }
            Self::TooLarge { limit_mb } => write!(
                f,
                "The file is larger than {limit_mb} MB, the most this reader opens."
            ),
            Self::TimedOut => write!(f, "Reading the file took too long."),
            Self::Failed(m) => write!(
                f,
                "The reader for this file type stopped with an error: {m}"
            ),
            Self::Unavailable(m) => write!(f, "This file type cannot be opened here: {m}"),
        }
    }
}

impl std::error::Error for DocumentFormatError {}

#[cfg(not(target_arch = "wasm32"))]
mod session;
#[cfg(not(target_arch = "wasm32"))]
pub use session::*;

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub mod mock_component;

/// Where a plugin's compiled document-format component is cached. It is kept apart from the
/// plugin's ordinary cache file because document instances run on an engine with other settings.
pub fn format_cwasm_path(cache_dir: &Path, plugin_id: &str) -> PathBuf {
    let safe_name: String = plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache_dir.join(format!("{safe_name}.format.cwasm"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mock_manifest() -> Value {
        json!({
            "document_format": {
                "label": "MockDoc",
                "extensions": ["znmock", ".ZNM", "pdf"],
                "mime_types": ["application/x-znmock", "Application/X-MockDoc", "application/pdf"],
                "signatures": [{ "offset": 0, "hex": "5A 4E 4D 4F 43 4B 00" }],
                "max_file_mb": 100
            }
        })
    }

    #[test]
    fn parses_the_manifest_block_and_drops_reserved_types() {
        let cfg = DocumentFormatManifestConfig::parse_from_manifest(&mock_manifest())
            .unwrap()
            .unwrap();
        assert_eq!(cfg.label, "MockDoc");
        assert_eq!(cfg.extensions, vec!["znmock", "znm"]);
        assert_eq!(
            cfg.mime_types,
            vec!["application/x-znmock", "application/x-mockdoc"]
        );
        assert_eq!(cfg.signatures[0].bytes, b"ZNMOCK\0");
        assert_eq!(cfg.max_file_bytes, 100 * 1024 * 1024);
    }

    #[test]
    fn caps_max_file_mb_at_512_mib() {
        assert_eq!(MAX_FILE_MB_CAP, 512);
        assert_eq!(DEFAULT_MAX_FILE_MB, 512);
        let over_cap = json!({
            "document_format": {
                "label": "MockDoc",
                "extensions": ["znmock"],
                "max_file_mb": 1024
            }
        });
        let cfg = DocumentFormatManifestConfig::parse_from_manifest(&over_cap)
            .unwrap()
            .unwrap();
        assert_eq!(cfg.max_file_bytes, 512 * 1024 * 1024);

        let omitted = json!({
            "document_format": {
                "label": "MockDoc",
                "extensions": ["znmock"]
            }
        });
        let cfg = DocumentFormatManifestConfig::parse_from_manifest(&omitted)
            .unwrap()
            .unwrap();
        assert_eq!(cfg.max_file_bytes, 512 * 1024 * 1024);
    }

    #[test]
    fn no_block_means_no_format() {
        assert_eq!(
            DocumentFormatManifestConfig::parse_from_manifest(&json!({"id": "x"})).unwrap(),
            None
        );
    }

    #[test]
    fn rejects_bad_blocks() {
        for bad in [
            json!({"document_format": {"extensions": ["znmock"]}}),
            json!({"document_format": {"label": "X", "extensions": ["no spaces"]}}),
            json!({"document_format": {"label": "X", "signatures": [{"hex": "4"}]}}),
            json!({"document_format": {"label": "X", "extensions": ["pdf"]}}),
        ] {
            assert!(
                DocumentFormatManifestConfig::parse_from_manifest(&bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn matches_by_type_name_and_bytes() {
        let cfg = DocumentFormatManifestConfig::parse_from_manifest(&mock_manifest())
            .unwrap()
            .unwrap();
        assert!(cfg.matches_mime("application/x-znmock; charset=binary"));
        assert!(!cfg.matches_mime("application/pdf"));
        assert!(cfg.matches_extension(r"C:\Books\Spec.ZnMock"));
        assert!(cfg.matches_extension("/home/a/b.znm"));
        assert!(!cfg.matches_extension("/home/a/znmock"));
        assert!(cfg.matches_bytes(b"ZNMOCK\0\x02rest"));
        assert!(!cfg.matches_bytes(b"%PDF-1.7"));
        assert!(!cfg.matches_bytes(b"ZNMOC"));
    }

    #[test]
    fn pdf_header_within_first_1024_bytes_is_never_claimed_by_plugin() {
        let cfg = DocumentFormatManifestConfig::parse_from_manifest(&mock_manifest())
            .unwrap()
            .unwrap();

        // Leading preamble containing the plugin's own signature, followed by %PDF-1.7 within 1024 bytes.
        let mut with_preamble = b"ZNMOCK\0\x02preamble-junk\n".to_vec();
        with_preamble.extend_from_slice(b"%PDF-1.7\n");
        assert!(looks_like_pdf(&with_preamble));
        assert!(!cfg.matches_bytes(&with_preamble));

        // Exact boundary: `%PDF-` ending at byte 1024 (starts at offset 1019) must still be refused.
        let mut at_boundary = vec![0u8; 1028];
        at_boundary[..7].copy_from_slice(b"ZNMOCK\0");
        at_boundary[1019..1027].copy_from_slice(b"%PDF-1.7");
        assert!(looks_like_pdf(&at_boundary));
        assert!(!cfg.matches_bytes(&at_boundary));

        // Past the 1024-byte guard (offset 1024), a genuine plugin file is allowed to match.
        let mut past_boundary = vec![0u8; 1040];
        past_boundary[..7].copy_from_slice(b"ZNMOCK\0");
        past_boundary[1024..1032].copy_from_slice(b"%PDF-1.7");
        assert!(!looks_like_pdf(&past_boundary));
        assert!(cfg.matches_bytes(&past_boundary));
    }

    #[test]
    fn registry_finds_registered_formats() {
        let cfg = DocumentFormatManifestConfig::parse_from_manifest(&mock_manifest())
            .unwrap()
            .unwrap();
        let reg = DocumentFormatRegistration {
            plugin_id: "mock-format@zinc.test".into(),
            plugin_name: "MockDoc".into(),
            config: cfg,
            wasm_path: PathBuf::from("/nowhere/plugin.wasm"),
            cwasm_path: PathBuf::from("/nowhere/plugin.format.cwasm"),
        };
        let mut registry = FormatRegistry::new();
        registry.replace(vec![reg.clone()]);
        assert_eq!(registry.generation(), 1);
        registry.replace(vec![reg]);
        assert_eq!(registry.generation(), 1, "same entries, same generation");
        assert!(registry.find("application/x-znmock", "").is_some());
        assert!(
            registry
                .find("application/octet-stream", "book.znmock")
                .is_some()
        );
        assert!(
            registry
                .find("application/octet-stream", "book.txt")
                .is_none()
        );
        assert!(registry.find_for_bytes(b"ZNMOCK\0\x01").is_some());
        assert!(registry.find_by_plugin("mock-format@zinc.test").is_some());
        registry.replace(Vec::new());
        assert_eq!(registry.generation(), 2);
        assert!(registry.find("application/x-znmock", "").is_none());
    }
}
