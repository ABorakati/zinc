//! Lazy PDF page-1 thumbnail rasterizer and website favicon / publisher plate engine
//! for the Folio Split card view.
//!
//! * PDF items resolve to [`CardTile::Pdf`] and lazily rasterize page 1 at 2× HiDPI
//!   resolution on a bounded background pool (`MAX_IN_FLIGHT = 2`, LIFO queue prioritizing
//!   currently visible cards) with a best-effort PNG disk cache and byte-bounded in-memory
//!   S3-FIFO cache.
//! * Non-PDF items with a webpage URL or DOI resolve to [`CardTile::Site`] in
//!   [`CardTileMode::PdfOrSite`] mode, showing a crisp curated publisher monogram plate
//!   immediately and optionally upgrading to a fetched site favicon when enabled.
//! * On `wasm32`, background rasterization and network favicon fetches are clean no-ops so
//!   the card view renders crisp document placeholders and publisher plates everywhere.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::{HashSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant, UNIX_EPOCH};

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, Hsla, ImageSource,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, RenderImage,
    StatefulInteractiveElement, Styled, StyledImage, Window, div, img, px, rgb,
};
#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, Priority, WeakEntity};
#[cfg(not(target_arch = "wasm32"))]
use image::{Frame, ImageFormat, RgbaImage};
use quick_cache::{
    DefaultHashBuilder, Equivalent, Lifecycle, Weighter, sync::Cache as QuickCache,
};
#[cfg(not(target_arch = "wasm32"))]
use smallvec::smallvec;
use zn_ui_state::{AppState, CardTileMode, ItemSummary};
use zn_ui_theme::{ThemeTokens, with_alpha};

use crate::ItemsPaneView;
use crate::groups::field_str;

/// Estimated number of rasterized PDF page-1 thumbnails kept in memory so scrolling up and down
/// a large library does not render the same pages again (byte budget governs actual eviction).
const MAX_PDF_THUMBS: usize = 768;
/// Maximum decoded RGBA pixel byte budget for in-memory PDF page-1 thumbnails (32 MiB).
const MAX_PDF_THUMB_CACHE_BYTES: u64 = 32 * 1024 * 1024;
/// Estimated number of decoded site favicons kept in memory.
const MAX_FAVICONS: usize = 256;
/// Maximum decoded RGBA pixel byte budget for in-memory decoded site favicons (4 MiB).
const MAX_FAVICON_CACHE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of evicted/cleared `RenderImage` entries dropped from the GPU sprite atlas per
/// frame so bulk clears never stall a single render pass.
const MAX_GPU_DROPS_PER_FRAME: usize = 64;

#[cfg(not(target_arch = "wasm32"))]
const MAX_IN_FLIGHT: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_QUEUE: usize = 48;
#[cfg(not(target_arch = "wasm32"))]
const MAX_READY_QUEUE: usize = 48;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAILED_KEYS: usize = 512;
#[cfg(not(target_arch = "wasm32"))]
const MAX_ATT_PATH_CACHE: usize = 8192;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PDF_BYTES: u64 = 24 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAVICON_BYTES: u64 = 128 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const FAVICON_TIMEOUT_SECS: u64 = 3;
#[cfg(not(target_arch = "wasm32"))]
const MAX_CACHED_IMAGE_DIM: u32 = 1024;
/// All thumbnail/favicon completions coalesce through this timer so repaints never burst.
#[cfg(not(target_arch = "wasm32"))]
const NOTIFY_COALESCE: Duration = Duration::from_millis(40);
/// Minimum inter-event gap counted toward the adaptive gesture cadence (filters same-tick duplicates).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_INTERVAL_MIN_MS: f32 = 20.0;
/// Gap longer than this starts a fresh scroll gesture and resets the adaptive cadence.
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_INTERVAL_RESET_MS: f32 = 600.0;
/// Default idle gate before promoting GPU uploads when no inter-stroke interval is recorded yet.
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_DEFAULT_MS: u64 = 260;
/// Lower bound of the adaptive scroll idle gate (bridges rapid hand-repositioning wheel gaps).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_MIN_MS: u64 = 240;
/// Upper bound of the adaptive scroll idle gate (never leaves thumbnails waiting too long).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_MAX_MS: u64 = 380;
/// Multiplier applied to the EMA scroll interval (`clamp(interval * 2.5, 240ms, 380ms)`).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_MULTIPLIER: f32 = 2.5;
/// Maximum number of newly completed thumbnails/favicons promoted into the live caches per paint
/// frame so bursts of disk-cache hits never stall the UI thread with synchronous GPU atlas uploads.
#[cfg(not(target_arch = "wasm32"))]
const MAX_GPU_UPLOADS_PER_FRAME: usize = 2;
/// Per-frame time budget for promoting staged thumbnails/favicons into live caches.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PROMOTE_FRAME_BUDGET: Duration = Duration::from_millis(4);

/// Standard 8-byte PNG file signature.
#[cfg(any(not(target_arch = "wasm32"), test))]
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Curated fallback palette for unknown hosts (high contrast with white monogram text).
const FALLBACK_ACCENTS: [u32; 10] = [
    0x2B5FA8, // quiet paper blue
    0x167A72, // deep teal
    0x6B46C1, // scholar violet
    0xB83254, // muted rose
    0xB76A12, // warm ochre
    0x2E6F40, // forest pine
    0x4A5568, // slate ink
    0x8C2D46, // burgundy
    0x1D6F96, // cerulean
    0x5B4B8A, // dusty indigo
];

/// Resolved visual tile for the left/right Folio Split card thumbnail slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CardTile {
    Pdf {
        att_key: String,
        title: String,
    },
    Site {
        url: String,
        host: String,
        monogram: String,
        accent_rgb: u32,
    },
}

/// Resolve which visual tile (PDF page thumbnail, website/publisher plate, or none)
/// should be shown for `item` under `mode`.
pub(crate) fn resolve_card_tile(
    item: &ItemSummary,
    mode: CardTileMode,
    webpage: Option<&str>,
) -> Option<CardTile> {
    if matches!(mode, CardTileMode::Off) {
        return None;
    }

    if let Some(pdf_tile) = resolve_pdf_tile(item) {
        return Some(pdf_tile);
    }

    if matches!(mode, CardTileMode::PdfOnly) {
        return None;
    }

    let (url, host) = resolve_site_url_and_host(item, webpage)?;
    let (monogram, accent_rgb) = publisher_plate_for_host(&host);
    Some(CardTile::Site {
        url,
        host,
        monogram,
        accent_rgb,
    })
}

fn card_tile_title(item: &ItemSummary) -> String {
    let trimmed = item.title.trim();
    if trimmed.is_empty() {
        "(untitled)".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn is_pdf_content_type(ct: &str) -> bool {
    let b = ct.as_bytes();
    b.len() >= 3 && b.windows(3).any(|w| w.eq_ignore_ascii_case(b"pdf"))
}

fn ends_with_pdf(name: &str) -> bool {
    let b = name.trim().as_bytes();
    b.len() >= 4 && b[b.len() - 4..].eq_ignore_ascii_case(b".pdf")
}

/// Zero-allocation lookup of the attachment key used for an item's PDF card thumbnail, if any.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "visible thumbnail prioritization is native-only")
)]
pub(crate) fn pdf_attachment_key(item: &ItemSummary) -> Option<&str> {
    if let Some(ref pa) = item.primary_attachment
        && is_pdf_content_type(&pa.content_type)
    {
        return Some(pa.key.as_str());
    }

    if item.item_type == "attachment" {
        let field_ref = |name: &str| -> Option<&str> {
            match item.fields.as_ref()?.get(name)? {
                serde_json::Value::String(s) => {
                    let t = s.trim();
                    (!t.is_empty()).then_some(t)
                }
                _ => None,
            }
        };
        let is_linked_url =
            field_ref("linkMode").is_some_and(|m| m.eq_ignore_ascii_case("linked_url"));
        if !is_linked_url {
            let ct = field_ref("contentType");
            let filename = field_ref("filename");
            let ct_pdf = ct.is_some_and(is_pdf_content_type);
            let fn_pdf = filename.is_some_and(ends_with_pdf);
            let title_pdf = ends_with_pdf(&item.title);
            let from_plugin = zn_ui_state::plugin_document_format(
                ct.unwrap_or(""),
                Some(filename.unwrap_or(&item.title)),
            )
            .is_some();
            if ct_pdf || fn_pdf || title_pdf || from_plugin {
                return Some(item.key.as_str());
            }
        }
    }

    None
}

fn resolve_pdf_tile(item: &ItemSummary) -> Option<CardTile> {
    pdf_attachment_key(item).map(|att_key| CardTile::Pdf {
        att_key: att_key.to_owned(),
        title: card_tile_title(item),
    })
}

fn resolve_site_url_and_host(
    item: &ItemSummary,
    webpage: Option<&str>,
) -> Option<(String, String)> {
    if let Some(raw) = webpage.map(str::trim).filter(|s| !s.is_empty())
        && let Some(host) = extract_host(raw)
    {
        let resolved_host = if is_doi_resolver_host(&host) {
            extract_doi_from_url(raw)
                .or_else(|| normalized_doi(item))
                .as_deref()
                .and_then(infer_publisher_host_from_doi)
                .map(str::to_owned)
                .unwrap_or(host)
        } else {
            host
        };
        let url = normalize_openable_url(raw);
        return Some((url, resolved_host));
    }

    if let Some(raw_url) = field_str(item, "url")
        && let Some(host) = extract_host(&raw_url)
    {
        let resolved_host = if is_doi_resolver_host(&host) {
            extract_doi_from_url(&raw_url)
                .or_else(|| normalized_doi(item))
                .as_deref()
                .and_then(infer_publisher_host_from_doi)
                .map(str::to_owned)
                .unwrap_or(host)
        } else {
            host
        };
        let url = normalize_openable_url(&raw_url);
        return Some((url, resolved_host));
    }

    if let Some(doi) = normalized_doi(item) {
        let host = infer_publisher_host_from_doi(&doi)
            .unwrap_or("doi.org")
            .to_owned();
        return Some((format!("https://doi.org/{doi}"), host));
    }

    None
}

fn normalize_openable_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_owned()
    } else if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        format!("https://{trimmed}")
    }
}

fn is_doi_resolver_host(host: &str) -> bool {
    matches!(host, "doi.org" | "dx.doi.org" | "www.doi.org")
}

/// Extract a lowercase ASCII hostname without scheme, userinfo, port, path, or trailing dot.
fn extract_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let after_scheme = if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        &trimmed[idx + 3..]
    } else if let Some(rest) = trimmed.strip_prefix("//") {
        rest
    } else if let Some((before_colon, _)) = trimmed.split_once(':')
        && !before_colon.is_empty()
        && before_colon.bytes().all(|b| b.is_ascii_alphabetic())
    {
        // Reject non-HTTP schemes like `mailto:...`, `javascript:...`, `file:...`.
        return None;
    } else {
        trimmed
    };

    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return None;
    }

    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host_raw = if host_port.starts_with('[') {
        // Bracketed IPv6 literal — not a domain plate we can label or fetch.
        return None;
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || host.starts_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return None;
    }
    Some(host)
}

fn clean_doi_str(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
        "DOI:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    if s.starts_with("10.") && !s.contains(char::is_whitespace) && s.contains('/') {
        Some(s.to_owned())
    } else {
        None
    }
}

fn normalized_doi(item: &ItemSummary) -> Option<String> {
    let raw = field_str(item, "DOI")?;
    clean_doi_str(&raw)
}

fn extract_doi_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let after_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let (_, path) = after_scheme.split_once('/')?;
    let path_clean = path.split(['?', '#']).next().unwrap_or(path);
    clean_doi_str(path_clean)
}

fn infer_publisher_host_from_doi(doi: &str) -> Option<&'static str> {
    let prefix = doi.split('/').next().unwrap_or("").trim();
    match prefix {
        "10.1002" | "10.1111" => Some("onlinelibrary.wiley.com"),
        "10.1016" => Some("sciencedirect.com"),
        "10.1038" => Some("nature.com"),
        "10.1007" => Some("link.springer.com"),
        "10.1056" => Some("nejm.org"),
        "10.1126" => Some("science.org"),
        "10.1136" => Some("bmj.com"),
        "10.1001" => Some("jamanetwork.com"),
        "10.48550" => Some("arxiv.org"),
        "10.1101" => Some("biorxiv.org"),
        "10.1093" => Some("academic.oup.com"),
        "10.1017" => Some("cambridge.org"),
        "10.1371" => Some("journals.plos.org"),
        "10.3389" => Some("frontiersin.org"),
        "10.1145" => Some("dl.acm.org"),
        "10.1109" => Some("ieeexplore.ieee.org"),
        "10.1073" => Some("pnas.org"),
        "10.1097" => Some("journals.lww.com"),
        _ => None,
    }
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// The monogram and accent colour of a site tile: a curated publisher plate, else initials
/// taken from the host's name.
fn publisher_plate_for_host(host: &str) -> (String, u32) {
    const CURATED: &[(&str, &str, u32)] = &[
        ("pubmed.ncbi.nlm.nih.gov", "PM", 0x20558A),
        ("pmc.ncbi.nlm.nih.gov", "PM", 0x20558A),
        ("ncbi.nlm.nih.gov", "PM", 0x20558A),
        ("wiley.com", "W", 0x004B87),
        ("thelancet.com", "L", 0x005689),
        ("sciencedirect.com", "E", 0xE9711C),
        ("elsevier.com", "E", 0xE9711C),
        ("nature.com", "N", 0xC8102E),
        ("springer.com", "S", 0x0176C3),
        ("springeropen.com", "S", 0x0176C3),
        ("nejm.org", "NE", 0x8C1D40),
        ("science.org", "S", 0xB31B1B),
        ("sciencemag.org", "S", 0xB31B1B),
        ("bmj.com", "BM", 0x2A6EBB),
        ("jamanetwork.com", "JA", 0x004A7F),
        ("arxiv.org", "aX", 0xB31B1B),
        ("biorxiv.org", "bR", 0xB52B27),
        ("medrxiv.org", "mR", 0x1A6FA8),
        ("oup.com", "OX", 0x002147),
        ("cambridge.org", "C", 0x00539B),
        ("plos.org", "PL", 0x6F2C91),
        ("frontiersin.org", "F", 0x007A87),
        ("acm.org", "AC", 0x0085CA),
        ("ieee.org", "IE", 0x00629B),
        ("pnas.org", "PN", 0x1E4E79),
        ("lww.com", "LW", 0x0072CE),
        ("cell.com", "Ce", 0x006699),
        ("tandfonline.com", "TF", 0x1A5276),
        ("sagepub.com", "SG", 0x2E7D32),
        ("mdpi.com", "MD", 0x2C3E50),
        ("cochranelibrary.com", "CL", 0x5B2C82),
        ("github.com", "GH", 0x24292F),
        ("wikipedia.org", "W", 0x4A5568),
        ("doi.org", "DI", 0x4A5D73),
    ];

    for &(domain, monogram, color) in CURATED {
        if host_matches_domain(host, domain) {
            return (monogram.to_owned(), color);
        }
    }

    let monogram = generic_monogram(&generic_short_label(host));
    (monogram, deterministic_accent_rgb(host))
}

fn generic_short_label(host: &str) -> String {
    let trimmed = host.strip_prefix("www.").unwrap_or(host);
    let parts: Vec<&str> = trimmed.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 3 {
        let last = parts[parts.len() - 1];
        let second_last = parts[parts.len() - 2];
        let is_compound_tld = last.len() == 2
            && matches!(
                second_last,
                "co" | "ac" | "org" | "gov" | "edu" | "com" | "net" | "nhs"
            );
        if is_compound_tld {
            return parts[parts.len() - 3].to_owned();
        }
    }
    if parts.len() >= 2 {
        parts[parts.len() - 2].to_owned()
    } else {
        parts.first().copied().unwrap_or("web").to_owned()
    }
}

fn generic_monogram(short_label: &str) -> String {
    let segments: Vec<&str> = short_label
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() >= 2 {
        let mut out = String::with_capacity(2);
        for seg in segments.iter().take(2) {
            if let Some(ch) = seg.chars().find(|c| c.is_ascii_alphanumeric()) {
                out.push(ch.to_ascii_uppercase());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    let out: String = short_label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if out.is_empty() { "W".to_owned() } else { out }
}

fn deterministic_accent_rgb(host: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for b in host.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    FALLBACK_ACCENTS[(hash as usize) % FALLBACK_ACCENTS.len()]
}

/// Quantize a CSS tile width into a 2× HiDPI pixel bucket (`[64, 160]`).
fn quantize_thumb_w(tile_w: f32) -> u32 {
    if !tile_w.is_finite() {
        return 96;
    }
    (tile_w * 2.0).round().clamp(64.0, 160.0) as u32
}

type PdfThumbKey = (String, u32);

/// Borrowed lookup key for [`PdfThumbKey`] so UI-thread cache probes do not allocate.
#[derive(Hash)]
struct PdfThumbLookup<'a>(&'a str, u32);

impl Equivalent<PdfThumbKey> for PdfThumbLookup<'_> {
    fn equivalent(&self, key: &PdfThumbKey) -> bool {
        self.0 == key.0 && self.1 == key.1
    }
}

#[cfg(not(target_arch = "wasm32"))]
type AttPathKey = (String, String);

/// Borrowed lookup key for `att_path_cache` so UI-thread probes do not allocate.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Hash)]
struct AttPathLookup<'a>(&'a str, &'a str);

#[cfg(not(target_arch = "wasm32"))]
impl Equivalent<AttPathKey> for AttPathLookup<'_> {
    fn equivalent(&self, key: &AttPathKey) -> bool {
        self.0 == key.0 && self.1 == key.1
    }
}

#[cfg(not(target_arch = "wasm32"))]
type AttPathCache = QuickCache<AttPathKey, Option<String>>;

/// Decoded image paired with its immutable RGBA byte footprint so `quick_cache`'s [`Weighter`]
/// is an O(1) field read and never mutates in place.
#[derive(Clone)]
struct WeightedImage {
    image: Arc<RenderImage>,
    bytes: u64,
}

impl WeightedImage {
    #[cfg_attr(
        target_arch = "wasm32",
        allow(
            dead_code,
            reason = "WeightedImage inserts happen on native background renders and unit tests"
        )
    )]
    fn new(image: Arc<RenderImage>) -> Self {
        let size = image.size(0);
        let w = u64::try_from(size.width.0).unwrap_or(0);
        let h = u64::try_from(size.height.0).unwrap_or(0);
        let bytes = w.saturating_mul(h).saturating_mul(4).max(1);
        Self { image, bytes }
    }
}

#[derive(Clone, Default)]
struct ImageByteWeighter;

impl<K> Weighter<K, WeightedImage> for ImageByteWeighter {
    fn weight(&self, _key: &K, val: &WeightedImage) -> u64 {
        val.bytes.max(1)
    }
}

/// `quick_cache` lifecycle hook that collects every evicted or replaced `Arc<RenderImage>` outside
/// the cache shard lock and queues it for `window.drop_image(...)` so GPUI's GPU sprite atlas
/// (D3D11, Metal, Vulkan/Blade, and WebGPU) never leaks atlas tiles.
#[derive(Clone)]
struct EvictDropLifecycle {
    dropped: Arc<Mutex<Vec<Arc<RenderImage>>>>,
}

impl<K> Lifecycle<K, WeightedImage> for EvictDropLifecycle {
    type RequestState = Vec<Arc<RenderImage>>;

    #[inline]
    fn begin_request(&self) -> Self::RequestState {
        Vec::new()
    }

    #[inline]
    fn on_evict(&self, state: &mut Self::RequestState, _key: K, val: WeightedImage) {
        state.push(val.image);
    }

    #[inline]
    fn end_request(&self, state: Self::RequestState) {
        if state.is_empty() {
            return;
        }
        if let Ok(mut queue) = self.dropped.lock() {
            queue.extend(state);
        }
    }
}

type PdfThumbCache = QuickCache<
    PdfThumbKey,
    WeightedImage,
    ImageByteWeighter,
    DefaultHashBuilder,
    EvictDropLifecycle,
>;
type FaviconCache = QuickCache<
    String,
    WeightedImage,
    ImageByteWeighter,
    DefaultHashBuilder,
    EvictDropLifecycle,
>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct PdfThumbJob {
    key: PdfThumbKey,
    /// The PDF's file, already known from `att_path_cache` or in-memory libraries. `None` means
    /// the worker resolves it from `db_path` off the UI thread.
    path: Option<String>,
    db_path: String,
    attachments_base_dir: Option<String>,
    tile_h: f32,
}

#[cfg(not(target_arch = "wasm32"))]
struct PdfThumbLoadResult {
    /// Newly resolved path for on-disk DB lookups (`Some(path_opt)`), cached back into
    /// `att_path_cache` so repeated requests avoid re-querying SQLite.
    resolved_path: Option<Option<String>>,
    image: Option<Arc<RenderImage>>,
}

/// In-memory and demo libraries cannot be opened from a background thread.
#[cfg(not(target_arch = "wasm32"))]
fn is_in_memory_db(db_path: &str) -> bool {
    db_path.is_empty() || db_path == ":memory:"
}

#[cfg(not(target_arch = "wasm32"))]
enum NextJob<T> {
    Run(u64, T),
    PausedForScroll { schedule_settle_wake: bool },
    Empty,
}

#[cfg(not(target_arch = "wasm32"))]
struct CardThumbsInner {
    generation: u64,
    pdf_failed: HashSet<PdfThumbKey>,
    pdf_active: HashSet<PdfThumbKey>,
    pending_pdf: VecDeque<PdfThumbJob>,
    /// The keys of `pending_pdf`, so a repeated request is found without scanning the queue.
    pending_pdf_keys: HashSet<PdfThumbKey>,
    pdf_in_flight: usize,
    favicon_failed: HashSet<String>,
    favicon_active: HashSet<String>,
    pending_favicons: VecDeque<String>,
    /// The hosts of `pending_favicons`.
    pending_favicon_keys: HashSet<String>,
    favicon_in_flight: usize,
    /// Attachment keys currently visible (plus near-viewport buffer) in the card list, used to
    /// prioritize both background decoding and UI-thread GPU cache promotion.
    visible_att_keys: HashSet<String>,
    /// Completed PDF thumbnails staged for frame-paced promotion into `pdf_cache` so a burst of
    /// disk-cache hits never forces dozens of synchronous GPU uploads in one frame.
    ready_pdf: VecDeque<(PdfThumbKey, WeightedImage)>,
    /// Keys currently staged in `ready_pdf`.
    ready_pdf_keys: HashSet<PdfThumbKey>,
    /// Completed site favicons staged for frame-paced promotion into `favicon_cache`.
    ready_favicons: VecDeque<(String, WeightedImage)>,
    /// Hosts currently staged in `ready_favicons`.
    ready_favicon_keys: HashSet<String>,
    /// A coalesced re-render of the list is already waiting on its timer.
    notify_scheduled: bool,
    /// Timestamp of the most recent scroll offset change; while within `idle_delay()`, UI-thread
    /// GPU promotions and mid-scroll `cx.notify()` wakes are deferred.
    last_scroll_at: Option<Instant>,
    /// Exponential moving average of consecutive wheel/scroll intervals within 600 ms, used to
    /// adapt the idle gate (`clamp(interval * 2.5, 240ms, 380ms)`) to hand-repositioning cadence.
    last_scroll_interval_ms: Option<f32>,
    /// Monotonic counter incremented on every scroll event so the settle wake timer knows whether
    /// scrolling continued while it slept.
    scroll_generation: u64,
    /// True when UI promotions, favicon requests, or background list reloads were deferred during
    /// active scroll and require a single repaint once scrolling settles.
    deferred_after_scroll: bool,
    /// A single scroll-settle debounce wake task is already running.
    settle_wake_scheduled: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl CardThumbsInner {
    fn new() -> Self {
        Self {
            generation: 1,
            pdf_failed: HashSet::new(),
            pdf_active: HashSet::new(),
            pending_pdf: VecDeque::new(),
            pending_pdf_keys: HashSet::new(),
            pdf_in_flight: 0,
            favicon_failed: HashSet::new(),
            favicon_active: HashSet::new(),
            pending_favicons: VecDeque::new(),
            pending_favicon_keys: HashSet::new(),
            favicon_in_flight: 0,
            visible_att_keys: HashSet::new(),
            ready_pdf: VecDeque::new(),
            ready_pdf_keys: HashSet::new(),
            ready_favicons: VecDeque::new(),
            ready_favicon_keys: HashSet::new(),
            notify_scheduled: false,
            last_scroll_at: None,
            last_scroll_interval_ms: None,
            scroll_generation: 0,
            deferred_after_scroll: false,
            settle_wake_scheduled: false,
        }
    }

    fn idle_delay(&self) -> Duration {
        let ms = match self.last_scroll_interval_ms {
            Some(interval_ms) => (interval_ms * SCROLL_IDLE_MULTIPLIER)
                .round()
                .clamp(SCROLL_IDLE_MIN_MS as f32, SCROLL_IDLE_MAX_MS as f32)
                as u64,
            None => SCROLL_IDLE_DEFAULT_MS,
        };
        Duration::from_millis(ms)
    }

    fn is_scrolling_at(&self, now: Instant) -> bool {
        let delay = self.idle_delay();
        self.last_scroll_at
            .is_some_and(|at| now.saturating_duration_since(at) < delay)
    }

    fn is_scrolling(&self) -> bool {
        self.is_scrolling_at(Instant::now())
    }

    fn record_scroll_at(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_scroll_at {
            let gap_ms = now.saturating_duration_since(prev).as_secs_f32() * 1000.0;
            if gap_ms > SCROLL_INTERVAL_RESET_MS {
                self.last_scroll_interval_ms = None;
            } else if gap_ms >= SCROLL_INTERVAL_MIN_MS {
                self.last_scroll_interval_ms = Some(match self.last_scroll_interval_ms {
                    Some(prev_ema) => prev_ema * 0.5 + gap_ms * 0.5,
                    None => gap_ms,
                });
            }
        }
        self.last_scroll_at = Some(now);
        self.scroll_generation = self.scroll_generation.wrapping_add(1);
        let needs_wake = self.deferred_after_scroll
            || !self.ready_pdf.is_empty()
            || !self.ready_favicons.is_empty();
        if needs_wake && !self.settle_wake_scheduled {
            self.settle_wake_scheduled = true;
            true
        } else {
            false
        }
    }

    fn mark_deferred_after_scroll(&mut self) -> bool {
        self.deferred_after_scroll = true;
        !std::mem::replace(&mut self.settle_wake_scheduled, true)
    }

    /// Move a queued PDF request to the back of the queue, where workers take from first (the
    /// cards on screen ask again every frame). Returns `false` when `key` is not queued.
    fn bump_pending_pdf(&mut self, key: &PdfThumbKey) -> bool {
        if !self.pending_pdf_keys.contains(key) {
            return false;
        }
        if self.pending_pdf.back().is_some_and(|job| &job.key == key) {
            return true;
        }
        if let Some(pos) = self.pending_pdf.iter().position(|job| &job.key == key)
            && let Some(job) = self.pending_pdf.remove(pos)
        {
            self.pending_pdf.push_back(job);
        }
        true
    }

    /// Queue a PDF request at the back, dropping the oldest off-screen requests past
    /// `MAX_PENDING_QUEUE`. A request already queued only moves to the back.
    fn push_pending_pdf(&mut self, job: PdfThumbJob) {
        if self.bump_pending_pdf(&job.key) {
            return;
        }
        while self.pending_pdf.len() >= MAX_PENDING_QUEUE {
            let evict_pos = if !self.visible_att_keys.is_empty() {
                self.pending_pdf
                    .iter()
                    .position(|queued| !self.visible_att_keys.contains(&queued.key.0))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.pending_pdf.remove(pos),
                None => self.pending_pdf.pop_front(),
            };
            if let Some(old) = removed {
                self.pending_pdf_keys.remove(&old.key);
            } else {
                break;
            }
        }
        self.pending_pdf_keys.insert(job.key.clone());
        self.pending_pdf.push_back(job);
    }

    /// Take the newest queued PDF request, preferring currently visible cards first.
    fn pop_pending_pdf(&mut self) -> Option<PdfThumbJob> {
        let job = if !self.visible_att_keys.is_empty()
            && let Some(pos) = self
                .pending_pdf
                .iter()
                .rposition(|job| self.visible_att_keys.contains(&job.key.0))
        {
            self.pending_pdf.remove(pos)?
        } else {
            self.pending_pdf.pop_back()?
        };
        self.pending_pdf_keys.remove(&job.key);
        Some(job)
    }

    /// Move a queued favicon request to the back. Returns `false` when `host` is not queued.
    fn bump_pending_favicon(&mut self, host: &str) -> bool {
        if !self.pending_favicon_keys.contains(host) {
            return false;
        }
        if self.pending_favicons.back().is_some_and(|h| h == host) {
            return true;
        }
        if let Some(pos) = self.pending_favicons.iter().position(|h| h == host)
            && let Some(queued) = self.pending_favicons.remove(pos)
        {
            self.pending_favicons.push_back(queued);
        }
        true
    }

    /// Queue a favicon request at the back, dropping the oldest past `MAX_PENDING_QUEUE`.
    fn push_pending_favicon(&mut self, host: String) {
        if self.bump_pending_favicon(&host) {
            return;
        }
        while self.pending_favicons.len() >= MAX_PENDING_QUEUE
            && let Some(old) = self.pending_favicons.pop_front()
        {
            self.pending_favicon_keys.remove(&old);
        }
        self.pending_favicon_keys.insert(host.clone());
        self.pending_favicons.push_back(host);
    }

    /// Take the newest queued favicon request.
    fn pop_pending_favicon(&mut self) -> Option<String> {
        let host = self.pending_favicons.pop_back()?;
        self.pending_favicon_keys.remove(&host);
        Some(host)
    }

    fn push_ready_pdf(&mut self, key: PdfThumbKey, image: WeightedImage) {
        if !self.ready_pdf_keys.insert(key.clone()) {
            if let Some(slot) = self.ready_pdf.iter_mut().find(|(k, _)| k == &key) {
                slot.1 = image;
            }
            return;
        }
        while self.ready_pdf.len() >= MAX_READY_QUEUE {
            let evict_pos = if !self.visible_att_keys.is_empty() {
                self.ready_pdf
                    .iter()
                    .position(|(k, _)| !self.visible_att_keys.contains(&k.0))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.ready_pdf.remove(pos),
                None => self.ready_pdf.pop_front(),
            };
            if let Some((old_key, _)) = removed {
                self.ready_pdf_keys.remove(&old_key);
            } else {
                break;
            }
        }
        self.ready_pdf.push_back((key, image));
    }

    /// Pop the next staged PDF thumbnail for GPU promotion: visible keys first, then newest
    /// off-screen entries (trimming stale off-screen backlog past half the cap).
    fn pop_ready_pdf(&mut self) -> Option<(PdfThumbKey, WeightedImage)> {
        if !self.visible_att_keys.is_empty()
            && let Some(pos) = self
                .ready_pdf
                .iter()
                .rposition(|(k, _)| self.visible_att_keys.contains(&k.0))
        {
            let (key, image) = self.ready_pdf.remove(pos)?;
            self.ready_pdf_keys.remove(&key);
            return Some((key, image));
        }
        if !self.visible_att_keys.is_empty() {
            while self.ready_pdf.len() > MAX_READY_QUEUE / 2
                && let Some((stale_key, _)) = self.ready_pdf.pop_front()
            {
                self.ready_pdf_keys.remove(&stale_key);
            }
        }
        let (key, image) = self.ready_pdf.pop_back()?;
        self.ready_pdf_keys.remove(&key);
        Some((key, image))
    }

    fn push_ready_favicon(&mut self, host: String, image: WeightedImage) {
        if !self.ready_favicon_keys.insert(host.clone()) {
            if let Some(slot) = self.ready_favicons.iter_mut().find(|(h, _)| h == &host) {
                slot.1 = image;
            }
            return;
        }
        while self.ready_favicons.len() >= MAX_READY_QUEUE
            && let Some((old_host, _)) = self.ready_favicons.pop_front()
        {
            self.ready_favicon_keys.remove(&old_host);
        }
        self.ready_favicons.push_back((host, image));
    }

    fn pop_ready_favicon(&mut self) -> Option<(String, WeightedImage)> {
        let (host, image) = self.ready_favicons.pop_back()?;
        self.ready_favicon_keys.remove(&host);
        Some((host, image))
    }

    fn clear_pending(&mut self) {
        self.pending_pdf.clear();
        self.pending_pdf_keys.clear();
        self.pending_favicons.clear();
        self.pending_favicon_keys.clear();
    }

    fn clear_ready(&mut self) {
        self.ready_pdf.clear();
        self.ready_pdf_keys.clear();
        self.ready_favicons.clear();
        self.ready_favicon_keys.clear();
    }
}

/// Lazy cache and bounded background scheduler for card PDF thumbnails and site favicons.
pub(crate) struct CardThumbs {
    pdf_cache: Arc<PdfThumbCache>,
    favicon_cache: Arc<FaviconCache>,
    /// Bounded S3-FIFO cache of attachment paths per `(db_path, att_key)` so repeated thumbnail
    /// requests never re-query SQLite or trigger wholesale cache clears.
    #[cfg(not(target_arch = "wasm32"))]
    att_path_cache: Arc<AttPathCache>,
    /// Evicted or cleared `RenderImage`s waiting for `window.drop_image(...)` on the UI thread.
    dropped_images: Arc<Mutex<Vec<Arc<RenderImage>>>>,
    #[cfg(not(target_arch = "wasm32"))]
    inner: Arc<Mutex<CardThumbsInner>>,
}

impl Default for CardThumbs {
    fn default() -> Self {
        Self::new()
    }
}

impl CardThumbs {
    pub(crate) fn new() -> Self {
        let dropped_images = Arc::new(Mutex::new(Vec::new()));
        let lifecycle = EvictDropLifecycle {
            dropped: Arc::clone(&dropped_images),
        };
        Self {
            pdf_cache: Arc::new(QuickCache::with(
                MAX_PDF_THUMBS,
                MAX_PDF_THUMB_CACHE_BYTES,
                ImageByteWeighter,
                DefaultHashBuilder::default(),
                lifecycle.clone(),
            )),
            favicon_cache: Arc::new(QuickCache::with(
                MAX_FAVICONS,
                MAX_FAVICON_CACHE_BYTES,
                ImageByteWeighter,
                DefaultHashBuilder::default(),
                lifecycle,
            )),
            #[cfg(not(target_arch = "wasm32"))]
            att_path_cache: Arc::new(QuickCache::new(MAX_ATT_PATH_CACHE)),
            dropped_images,
            #[cfg(not(target_arch = "wasm32"))]
            inner: Arc::new(Mutex::new(CardThumbsInner::new())),
        }
    }

    pub(crate) fn clear(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.att_path_cache.clear();
            if let Ok(mut guard) = self.inner.lock() {
                guard.generation = guard.generation.wrapping_add(1);
                guard.pdf_failed.clear();
                guard.pdf_active.clear();
                guard.favicon_failed.clear();
                guard.favicon_active.clear();
                guard.visible_att_keys.clear();
                guard.last_scroll_interval_ms = None;
                guard.clear_pending();
                guard.clear_ready();
            }
        }

        // Drain every live image into `dropped_images` before clearing the caches so GPUI's GPU
        // sprite atlas releases every tile on the next `drain_dropped_images(window)` call.
        let mut cleared_imgs = Vec::new();
        for (_, entry) in self.pdf_cache.drain() {
            cleared_imgs.push(entry.image);
        }
        for (_, entry) in self.favicon_cache.drain() {
            cleared_imgs.push(entry.image);
        }
        self.pdf_cache.clear();
        self.favicon_cache.clear();
        if !cleared_imgs.is_empty()
            && let Ok(mut queue) = self.dropped_images.lock()
        {
            queue.extend(cleared_imgs);
        }
    }

    fn take_dropped_images(&self, limit: usize) -> (Vec<Arc<RenderImage>>, bool) {
        let Ok(mut queue) = self.dropped_images.lock() else {
            return (Vec::new(), false);
        };
        if queue.is_empty() || limit == 0 {
            return (Vec::new(), !queue.is_empty());
        }
        if queue.len() <= limit {
            (std::mem::take(&mut *queue), false)
        } else {
            let batch = queue.drain(..limit).collect();
            (batch, !queue.is_empty())
        }
    }

    /// Release evicted and cleared GPU atlas textures on `window`, bounded per frame so bulk
    /// clears never stall rendering. Schedules another animation frame if more drops remain.
    pub(crate) fn drain_dropped_images(&self, window: &mut Window) {
        let (batch, has_more) = self.take_dropped_images(MAX_GPU_DROPS_PER_FRAME);
        for img in batch {
            let _ = window.drop_image(img);
        }
        if has_more {
            window.request_animation_frame();
        }
    }

    /// True when evicted or cleared images are still waiting to be released from the GPU atlas.
    pub(crate) fn has_pending_dropped_images(&self) -> bool {
        self.dropped_images
            .lock()
            .is_ok_and(|queue| !queue.is_empty())
    }

    /// True while within the adaptive post-scroll idle window.
    pub(crate) fn is_scrolling(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner
                .lock()
                .is_ok_and(|guard| guard.is_scrolling())
        }
    }

    /// Ensure the list receives a single wake once active scrolling settles (used when an O(N)
    /// background list reload or UI promotion is deferred mid-scroll).
    pub(crate) fn request_settle_notify(&self, cx: &mut Context<ItemsPaneView>) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let should_schedule = self
                .inner
                .lock()
                .is_ok_and(|mut guard| guard.mark_deferred_after_scroll());
            if should_schedule {
                spawn_scroll_settle_wake_ctx(Arc::clone(&self.inner), cx);
            }
        }
    }

    /// Update the set of currently visible PDF attachment keys so both background decoding and
    /// UI-thread promotion prioritize cards on screen.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_visible_attachment_keys<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a str>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = keys;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Ok(mut guard) = self.inner.lock() {
                guard.visible_att_keys.clear();
                for key in keys {
                    guard.visible_att_keys.insert(key.to_owned());
                }
            }
        }
    }

    /// Record active scroll motion so UI-side GPU promotions and mid-scroll repaints wait until
    /// scrolling settles past the adaptive idle gate.
    pub(crate) fn note_scroll_activity(&self, cx: &mut Context<ItemsPaneView>) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let should_schedule = self
                .inner
                .lock()
                .is_ok_and(|mut guard| guard.record_scroll_at(Instant::now()));
            if should_schedule {
                spawn_scroll_settle_wake_ctx(Arc::clone(&self.inner), cx);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn promote_ready_batch_with_budget(&self, max_uploads: usize, budget: Duration) -> bool {
        let started = Instant::now();
        let mut promoted = 0usize;
        let mut has_more = false;
        while promoted < max_uploads {
            if promoted > 0 && started.elapsed() >= budget {
                return has_more;
            }
            let (pdf_entry, fav_entry, remaining_after) = {
                let Ok(mut guard) = self.inner.lock() else {
                    return false;
                };
                if guard.is_scrolling() {
                    return false;
                }
                let pdf = guard.pop_ready_pdf();
                let fav = if pdf.is_none() {
                    guard.pop_ready_favicon()
                } else {
                    None
                };
                let more = !guard.ready_pdf.is_empty() || !guard.ready_favicons.is_empty();
                (pdf, fav, more)
            };
            has_more = remaining_after;
            if let Some((key, img)) = pdf_entry {
                self.pdf_cache.insert(key, img);
                promoted += 1;
            } else if let Some((host, img)) = fav_entry {
                self.favicon_cache.insert(host, img);
                promoted += 1;
            } else {
                return false;
            }
            if !has_more {
                return false;
            }
        }
        has_more
    }

    /// Promote up to `MAX_GPU_UPLOADS_PER_FRAME` newly completed thumbnails/favicons (visible
    /// cards first, stopping early if frame budget exceeds 4 ms) once scrolling has settled,
    /// scheduling another animation frame if more wait.
    pub(crate) fn promote_ready_images(&self, window: &mut Window) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = window;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.promote_ready_batch_with_budget(
                MAX_GPU_UPLOADS_PER_FRAME,
                MAX_PROMOTE_FRAME_BUDGET,
            ) {
                window.request_animation_frame();
            }
        }
    }

    pub(crate) fn request_pdf_thumb(
        &mut self,
        att_key: &str,
        tile_w: f32,
        tile_h: f32,
        state: &Entity<AppState>,
        cx: &mut Context<ItemsPaneView>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (att_key, tile_w, tile_h, state, cx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let w_px = quantize_thumb_w(tile_w);
            // Zero-Mutex UI-thread hot path: already-rendered thumbnails return immediately.
            if self.pdf_cache.contains_key(&PdfThumbLookup(att_key, w_px)) {
                return;
            }
            let cache_key = (att_key.to_owned(), w_px);

            // Cards on screen ask every frame: a failed, running, staged or queued request returns
            // immediately without reading AppState. Workers keep decoding at low priority while
            // scrolling; only UI-side promotion is gated on scroll idle.
            {
                let Ok(mut guard) = self.inner.lock() else {
                    return;
                };
                if guard.pdf_failed.contains(&cache_key)
                    || guard.pdf_active.contains(&cache_key)
                    || guard.ready_pdf_keys.contains(&cache_key)
                    || guard.bump_pending_pdf(&cache_key)
                {
                    return;
                }
            }

            let (db_path, attachments_base_dir) = {
                let st = state.read(cx);
                (st.db_path.clone(), st.attachments_base_dir.clone())
            };
            // Lock-free S3-FIFO lookup of cached attachment path so evicted or resized thumbnails
            // never re-query SQLite.
            let cached_path = self
                .att_path_cache
                .get(&AttPathLookup(&db_path, att_key));
            let path = match cached_path {
                Some(Some(path)) => Some(path),
                Some(None) => {
                    if let Ok(mut guard) = self.inner.lock() {
                        record_failed(&mut guard.pdf_failed, cache_key);
                    }
                    return;
                }
                None if is_in_memory_db(&db_path) => {
                    let resolved = state.read(cx).resolve_attachment_path(att_key);
                    self.att_path_cache
                        .insert((db_path.clone(), att_key.to_owned()), resolved.clone());
                    if resolved.is_none() {
                        if let Ok(mut guard) = self.inner.lock() {
                            record_failed(&mut guard.pdf_failed, cache_key);
                        }
                        return;
                    }
                    resolved
                }
                None => None,
            };

            let should_spawn = {
                let Ok(mut guard) = self.inner.lock() else {
                    return;
                };
                guard.push_pending_pdf(PdfThumbJob {
                    key: cache_key,
                    path,
                    db_path,
                    attachments_base_dir,
                    tile_h,
                });
                if guard.pdf_in_flight < MAX_IN_FLIGHT {
                    guard.pdf_in_flight += 1;
                    true
                } else {
                    false
                }
            };

            if should_spawn {
                let inner = Arc::clone(&self.inner);
                let pdf_cache = Arc::clone(&self.pdf_cache);
                let att_path_cache = Arc::clone(&self.att_path_cache);
                cx.spawn(
                    async move |this: WeakEntity<ItemsPaneView>, cx: &mut AsyncApp| {
                        loop {
                            let Some((epoch, job)) = pop_next_pdf_job(&inner, &pdf_cache) else {
                                break;
                            };
                            let key = job.key.clone();
                            let db_path = job.db_path.clone();
                            let rendered = cx
                                .background_executor()
                                .spawn_with_priority(Priority::Low, async move {
                                    load_or_rasterize_pdf_thumb(&job)
                                })
                                .await;
                            let staged = finish_pdf_job(
                                &inner,
                                &att_path_cache,
                                epoch,
                                db_path,
                                key,
                                rendered,
                            );
                            if staged {
                                if !notify_view(&inner, &this, cx) {
                                    release_pdf_worker(&inner);
                                    break;
                                }
                            } else if this.upgrade().is_none() {
                                release_pdf_worker(&inner);
                                break;
                            }
                        }
                    },
                )
                .detach();
            }
        }
    }

    pub(crate) fn request_site_favicon(
        &mut self,
        host: &str,
        fetch_enabled: bool,
        cx: &mut Context<ItemsPaneView>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (host, fetch_enabled, cx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !fetch_enabled {
                return;
            }
            let host_norm = host.trim().to_ascii_lowercase();
            // Zero-Mutex UI-thread hot path: already-decoded favicons return immediately.
            if !is_fetchable_host(&host_norm) || self.favicon_cache.contains_key(host_norm.as_str())
            {
                return;
            }

            let (deferred, schedule_settle_wake, should_spawn) = {
                let Ok(mut guard) = self.inner.lock() else {
                    return;
                };
                if guard.favicon_failed.contains(&host_norm)
                    || guard.favicon_active.contains(&host_norm)
                    || guard.ready_favicon_keys.contains(&host_norm)
                {
                    return;
                }
                if guard.is_scrolling() {
                    let schedule = guard.mark_deferred_after_scroll();
                    (true, schedule, false)
                } else {
                    guard.push_pending_favicon(host_norm);
                    let spawn = if guard.favicon_in_flight < MAX_IN_FLIGHT {
                        guard.favicon_in_flight += 1;
                        true
                    } else {
                        false
                    };
                    (false, false, spawn)
                }
            };
            if deferred {
                if schedule_settle_wake {
                    spawn_scroll_settle_wake_ctx(Arc::clone(&self.inner), cx);
                }
                return;
            }

            if should_spawn {
                let inner = Arc::clone(&self.inner);
                let favicon_cache = Arc::clone(&self.favicon_cache);
                cx.spawn(
                    async move |this: WeakEntity<ItemsPaneView>, cx: &mut AsyncApp| {
                        loop {
                            let (epoch, host_job) = match pop_next_favicon_job(&inner, &favicon_cache)
                            {
                                NextJob::Run(epoch, host_job) => (epoch, host_job),
                                NextJob::PausedForScroll {
                                    schedule_settle_wake,
                                } => {
                                    if schedule_settle_wake {
                                        spawn_scroll_settle_wake_async(
                                            Arc::clone(&inner),
                                            this.clone(),
                                            cx,
                                        );
                                    }
                                    break;
                                }
                                NextJob::Empty => break,
                            };
                            let key = host_job.clone();
                            let fetched = cx
                                .background_executor()
                                .spawn_with_priority(Priority::Low, async move {
                                    load_or_fetch_favicon(&host_job)
                                })
                                .await;
                            let staged = finish_favicon_job(&inner, epoch, key, fetched);
                            if staged {
                                if !notify_view(&inner, &this, cx) {
                                    release_favicon_worker(&inner);
                                    break;
                                }
                            } else if this.upgrade().is_none() {
                                release_favicon_worker(&inner);
                                break;
                            }
                        }
                    },
                )
                .detach();
            }
        }
    }

    pub(crate) fn cached_pdf_thumb(&self, att_key: &str, tile_w: f32) -> Option<Arc<RenderImage>> {
        let lookup = PdfThumbLookup(att_key, quantize_thumb_w(tile_w));
        self.pdf_cache.get(&lookup).map(|entry| entry.image)
    }

    pub(crate) fn cached_site_favicon(&self, host: &str) -> Option<Arc<RenderImage>> {
        let trimmed = host.trim();
        if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
            return self.favicon_cache.get(trimmed).map(|entry| entry.image);
        }
        let key = trimmed.to_ascii_lowercase();
        self.favicon_cache
            .get(key.as_str())
            .map(|entry| entry.image)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn record_failed<K: Eq + std::hash::Hash>(set: &mut HashSet<K>, key: K) {
    if set.len() >= MAX_FAILED_KEYS {
        set.clear();
    }
    set.insert(key);
}

#[cfg(not(target_arch = "wasm32"))]
async fn run_scroll_settle_wake(
    inner: Arc<Mutex<CardThumbsInner>>,
    this: WeakEntity<ItemsPaneView>,
    cx: &mut AsyncApp,
) {
    loop {
        if this.upgrade().is_none() {
            if let Ok(mut guard) = inner.lock() {
                guard.settle_wake_scheduled = false;
            }
            return;
        }
        let (seen_gen, wait) = {
            let Ok(guard) = inner.lock() else {
                return;
            };
            let delay = guard.idle_delay();
            let remaining = guard
                .last_scroll_at
                .map(|at| delay.saturating_sub(Instant::now().saturating_duration_since(at)))
                .unwrap_or(delay)
                .max(Duration::from_millis(16));
            (guard.scroll_generation, remaining)
        };
        cx.background_executor().timer(wait).await;
        let should_notify = {
            let Ok(mut guard) = inner.lock() else {
                return;
            };
            if guard.scroll_generation != seen_gen {
                continue;
            }
            guard.last_scroll_at = None;
            guard.last_scroll_interval_ms = None;
            guard.settle_wake_scheduled = false;
            std::mem::take(&mut guard.deferred_after_scroll)
                || !guard.ready_pdf.is_empty()
                || !guard.ready_favicons.is_empty()
        };
        if should_notify {
            let _ = this.update(cx, |_view, cx| cx.notify());
        }
        return;
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_scroll_settle_wake_ctx(
    inner: Arc<Mutex<CardThumbsInner>>,
    cx: &mut Context<ItemsPaneView>,
) {
    cx.spawn(
        async move |this: WeakEntity<ItemsPaneView>, cx: &mut AsyncApp| {
            run_scroll_settle_wake(inner, this, cx).await;
        },
    )
    .detach();
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_scroll_settle_wake_async(
    inner: Arc<Mutex<CardThumbsInner>>,
    this: WeakEntity<ItemsPaneView>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        run_scroll_settle_wake(inner, this, cx).await;
    })
    .detach();
}

/// Re-render the list after a thumbnail or favicon finished. While the user is actively scrolling,
/// all `cx.notify()` wakes are suppressed and folded into the single adaptive settled-scroll wake.
/// When idle, ALL completions route through the `NOTIFY_COALESCE` (40 ms) coalescer so bursts of
/// completions never trigger uncoalesced repaints. Returns `false` once the list view is gone.
#[cfg(not(target_arch = "wasm32"))]
fn notify_view(
    inner: &Arc<Mutex<CardThumbsInner>>,
    this: &WeakEntity<ItemsPaneView>,
    cx: &mut AsyncApp,
) -> bool {
    if this.upgrade().is_none() {
        return false;
    }
    let (scrolling, schedule_settle, schedule_coalesce) = {
        let Ok(mut guard) = inner.lock() else {
            return false;
        };
        if guard.is_scrolling() {
            let schedule_settle = guard.mark_deferred_after_scroll();
            (true, schedule_settle, false)
        } else {
            let schedule_coalesce = !std::mem::replace(&mut guard.notify_scheduled, true);
            (false, false, schedule_coalesce)
        }
    };
    if scrolling {
        if schedule_settle {
            spawn_scroll_settle_wake_async(Arc::clone(inner), this.clone(), cx);
        }
        return true;
    }
    if schedule_coalesce {
        let inner = Arc::clone(inner);
        let this = this.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            cx.background_executor().timer(NOTIFY_COALESCE).await;
            let (still_scrolling, schedule_settle) = {
                let Ok(mut guard) = inner.lock() else {
                    return;
                };
                guard.notify_scheduled = false;
                if guard.is_scrolling() {
                    let schedule = guard.mark_deferred_after_scroll();
                    (true, schedule)
                } else {
                    (false, false)
                }
            };
            if still_scrolling {
                if schedule_settle {
                    spawn_scroll_settle_wake_async(inner, this, cx);
                }
                return;
            }
            let _ = this.update(cx, |_view, cx| cx.notify());
        })
        .detach();
    }
    true
}

/// Pop the next queued PDF job for a low-priority background worker. Workers never drop
/// `pending_pdf` or pause mid-scroll; UI-side promotion is gated separately on scroll idle.
#[cfg(not(target_arch = "wasm32"))]
fn pop_next_pdf_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    pdf_cache: &PdfThumbCache,
) -> Option<(u64, PdfThumbJob)> {
    let Ok(mut guard) = inner.lock() else {
        return None;
    };
    while let Some(job) = guard.pop_pending_pdf() {
        if pdf_cache.contains_key(&job.key)
            || guard.pdf_failed.contains(&job.key)
            || guard.pdf_active.contains(&job.key)
            || guard.ready_pdf_keys.contains(&job.key)
        {
            continue;
        }
        guard.pdf_active.insert(job.key.clone());
        return Some((guard.generation, job));
    }
    guard.pdf_in_flight = guard.pdf_in_flight.saturating_sub(1);
    None
}

/// Stage a finished PDF thumbnail for frame-paced cache insertion. Returns `true` when an image
/// was staged and warrants a coalesced UI repaint.
#[cfg(not(target_arch = "wasm32"))]
fn finish_pdf_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    att_path_cache: &AttPathCache,
    epoch: u64,
    db_path: String,
    key: PdfThumbKey,
    result: PdfThumbLoadResult,
) -> bool {
    if let Some(resolved_path) = result.resolved_path {
        att_path_cache.insert((db_path, key.0.clone()), resolved_path);
    }
    let Ok(mut guard) = inner.lock() else {
        return false;
    };
    if guard.generation == epoch {
        guard.pdf_active.remove(&key);
        match result.image {
            Some(img) => {
                guard.push_ready_pdf(key, WeightedImage::new(img));
                return true;
            }
            None => record_failed(&mut guard.pdf_failed, key),
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn release_pdf_worker(inner: &Arc<Mutex<CardThumbsInner>>) {
    if let Ok(mut guard) = inner.lock() {
        guard.pdf_in_flight = guard.pdf_in_flight.saturating_sub(1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pop_next_favicon_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    favicon_cache: &FaviconCache,
) -> NextJob<String> {
    let Ok(mut guard) = inner.lock() else {
        return NextJob::Empty;
    };
    if guard.is_scrolling() {
        if !guard.pending_favicons.is_empty() {
            guard.pending_favicons.clear();
            guard.pending_favicon_keys.clear();
        }
        let schedule_settle_wake = guard.mark_deferred_after_scroll();
        guard.favicon_in_flight = guard.favicon_in_flight.saturating_sub(1);
        return NextJob::PausedForScroll {
            schedule_settle_wake,
        };
    }
    while let Some(host) = guard.pop_pending_favicon() {
        if favicon_cache.contains_key(host.as_str())
            || guard.favicon_failed.contains(&host)
            || guard.favicon_active.contains(&host)
            || guard.ready_favicon_keys.contains(&host)
        {
            continue;
        }
        guard.favicon_active.insert(host.clone());
        return NextJob::Run(guard.generation, host);
    }
    guard.favicon_in_flight = guard.favicon_in_flight.saturating_sub(1);
    NextJob::Empty
}

/// Stage a finished favicon for frame-paced cache insertion. Returns `true` when an image was
/// staged and warrants a coalesced UI repaint.
#[cfg(not(target_arch = "wasm32"))]
fn finish_favicon_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    epoch: u64,
    host: String,
    result: Option<Arc<RenderImage>>,
) -> bool {
    let Ok(mut guard) = inner.lock() else {
        return false;
    };
    if guard.generation == epoch {
        guard.favicon_active.remove(&host);
        match result {
            Some(img) => {
                guard.push_ready_favicon(host, WeightedImage::new(img));
                return true;
            }
            None => record_failed(&mut guard.favicon_failed, host),
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn release_favicon_worker(inner: &Arc<Mutex<CardThumbsInner>>) {
    if let Ok(mut guard) = inner.lock() {
        guard.favicon_in_flight = guard.favicon_in_flight.saturating_sub(1);
    }
}

/// Extract an embedded PNG payload from a Windows `.ico` container without needing
/// the `ico` feature on the `image` crate. Prefers entries closest to 64×64 px.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn extract_ico_png(ico: &[u8]) -> Option<&[u8]> {
    // ICONDIR header is 6 bytes: reserved (u16=0), type (u16=1), count (u16>=1).
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let ico_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
    if reserved != 0 || ico_type != 1 || count == 0 {
        return None;
    }

    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if dir_end > ico.len() {
        return None;
    }

    let mut best: Option<(u32, &[u8])> = None;
    for idx in 0..count {
        let off = 6 + idx * 16;
        let width_px = if ico[off] == 0 {
            256u32
        } else {
            u32::from(ico[off])
        };
        let size =
            u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]) as usize;
        let img_offset =
            u32::from_le_bytes([ico[off + 12], ico[off + 13], ico[off + 14], ico[off + 15]])
                as usize;

        if size < PNG_MAGIC.len() {
            continue;
        }
        let Some(img_end) = img_offset.checked_add(size) else {
            continue;
        };
        if img_end > ico.len() {
            continue;
        }
        let payload = &ico[img_offset..img_end];
        if !payload.starts_with(PNG_MAGIC) {
            continue;
        }

        let score = width_px.abs_diff(64);
        let replace = match best {
            None => true,
            Some((best_score, _)) => score < best_score,
        };
        if replace {
            best = Some((score, payload));
        }
    }

    best.map(|(_, payload)| payload)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_fetchable_host(host: &str) -> bool {
    if host.is_empty()
        || !host.contains('.')
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".localhost")
    {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_cache_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(80));
    for ch in raw.chars().take(80) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() || trimmed.contains("..") {
        "item".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cache_root_dir(db_path: Option<&str>) -> PathBuf {
    if let Some(raw) = db_path {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && trimmed != ":memory:"
            && let Some(parent) = Path::new(trimmed).parent()
            && !parent.as_os_str().is_empty()
            && parent.exists()
        {
            return parent.join("cache");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("zinc");
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("zinc");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".cache").join("zinc");
    }
    std::env::temp_dir().join("zinc-cache")
}

#[cfg(not(target_arch = "wasm32"))]
fn pdf_thumb_cache_path(db_path: &str, att_key: &str, mtime_secs: u64, w_px: u32) -> PathBuf {
    let safe_key = sanitize_cache_token(att_key);
    cache_root_dir(Some(db_path))
        .join("zinc-card-thumbs-v1")
        .join(format!("{safe_key}-{mtime_secs}-{w_px}.png"))
}

#[cfg(not(target_arch = "wasm32"))]
fn favicon_cache_path(host: &str) -> PathBuf {
    let safe_host = sanitize_cache_token(host);
    cache_root_dir(None)
        .join("site-favicons-v1")
        .join(format!("{safe_host}.png"))
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_png_to_render_image(png_bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let decoded = image::load_from_memory_with_format(png_bytes, ImageFormat::Png).ok()?;
    let mut data = decoded.into_rgba8();
    if data.width() == 0
        || data.height() == 0
        || data.width() > MAX_CACHED_IMAGE_DIM
        || data.height() > MAX_CACHED_IMAGE_DIM
    {
        return None;
    }
    for pixel in data.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(data)])))
}

#[cfg(not(target_arch = "wasm32"))]
fn save_bytes_atomic(path: &Path, bytes: &[u8]) {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        log::debug!(
            "card_thumbs: failed to create cache dir {}: {err}",
            parent.display()
        );
        return;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("tmp.{seq}.png"));
    if let Err(err) = std::fs::write(&tmp_path, bytes) {
        log::debug!(
            "card_thumbs: failed to write cache file {}: {err}",
            tmp_path.display()
        );
        return;
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        log::debug!(
            "card_thumbs: cache rename skipped ({}): {err}",
            path.display()
        );
        if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
            log::debug!(
                "card_thumbs: failed to clean temp file {}: {rm_err}",
                tmp_path.display()
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn save_render_image_png(image: &RenderImage, path: &Path) {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let Some(bgra) = image.as_bytes(0) else {
        return;
    };
    let size = image.size(0);
    let (Ok(w), Ok(h)) = (u32::try_from(size.width.0), u32::try_from(size.height.0)) else {
        return;
    };
    if w == 0 || h == 0 {
        return;
    }
    let mut rgba = bgra.to_vec();
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let Some(rgba_img) = RgbaImage::from_raw(w, h, rgba) else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        log::debug!(
            "card_thumbs: failed to create cache dir {}: {err}",
            parent.display()
        );
        return;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("tmp.{seq}.png"));
    if let Err(err) = rgba_img.save_with_format(&tmp_path, ImageFormat::Png) {
        log::debug!(
            "card_thumbs: failed to save PNG {}: {err}",
            tmp_path.display()
        );
        return;
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        log::debug!(
            "card_thumbs: cache rename skipped ({}): {err}",
            path.display()
        );
        if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
            log::debug!(
                "card_thumbs: failed to clean temp file {}: {rm_err}",
                tmp_path.display()
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn rasterize_pdf_page_zero(
    bytes: &Arc<Vec<u8>>,
    w_px: u32,
    tile_h: f32,
) -> Option<Arc<RenderImage>> {
    let target_h = if tile_h.is_finite() && tile_h > 1.0 {
        (tile_h * 2.0).clamp(64.0, 240.0).round() as u32
    } else {
        ((w_px as f32) * 1.35).round().max(1.0) as u32
    };
    zn_ui_reader::pdf_engine::rasterize_first_page_thumb(bytes, w_px, target_h)
}

#[cfg(not(target_arch = "wasm32"))]
fn load_or_rasterize_pdf_thumb(job: &PdfThumbJob) -> PdfThumbLoadResult {
    let (att_key, w_px) = &job.key;
    let mut resolved_path: Option<Option<String>> = None;
    let resolved_owned;
    let path = match job.path.as_deref() {
        Some(path) => path,
        None => {
            let found = zn_ui_state::backend::resolve_attachment_path_from_db_file(
                &job.db_path,
                job.attachments_base_dir.as_deref(),
                att_key,
            );
            resolved_path = Some(found.clone());
            let Some(found_str) = found else {
                return PdfThumbLoadResult {
                    resolved_path,
                    image: None,
                };
            };
            resolved_owned = found_str;
            resolved_owned.as_str()
        }
    };
    if let Ok(meta) = std::fs::metadata(path)
        && meta.is_file()
    {
        let file_len = meta.len();
        if file_len == 0 || file_len > MAX_PDF_BYTES {
            return PdfThumbLoadResult {
                resolved_path,
                image: None,
            };
        }
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let cache_path = pdf_thumb_cache_path(&job.db_path, att_key, mtime_secs, *w_px);
        if let Ok(cached_png) = std::fs::read(&cache_path)
            && let Some(img) = decode_png_to_render_image(&cached_png)
        {
            return PdfThumbLoadResult {
                resolved_path,
                image: Some(img),
            };
        }

        let Ok(raw) = std::fs::read(path) else {
            return PdfThumbLoadResult {
                resolved_path,
                image: None,
            };
        };
        let bytes = Arc::new(raw);
        let Some(rendered) = rasterize_pdf_page_zero(&bytes, *w_px, job.tile_h) else {
            return PdfThumbLoadResult {
                resolved_path,
                image: None,
            };
        };
        save_render_image_png(&rendered, &cache_path);
        return PdfThumbLoadResult {
            resolved_path,
            image: Some(rendered),
        };
    }

    if let Some(raw) = zn_ui_reader::pdf_engine::lookup_memory_pdf(path) {
        let bytes = Arc::new(raw);
        return PdfThumbLoadResult {
            resolved_path,
            image: rasterize_pdf_page_zero(&bytes, *w_px, job.tile_h),
        };
    }

    PdfThumbLoadResult {
        resolved_path,
        image: None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_or_fetch_favicon(host: &str) -> Option<Arc<RenderImage>> {
    let cache_path = favicon_cache_path(host);
    if let Ok(cached_png) = std::fs::read(&cache_path)
        && let Some(img) = decode_png_to_render_image(&cached_png)
    {
        return Some(img);
    }

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(FAVICON_TIMEOUT_SECS)))
        .user_agent("Zinc/0.1")
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let candidates = [
        format!("https://{host}/apple-touch-icon.png"),
        format!("https://{host}/favicon.png"),
        format!("https://{host}/favicon.ico"),
        format!("https://www.google.com/s2/favicons?domain={host}&sz=64"),
    ];

    for url in candidates {
        let Ok(resp) = agent.get(&url).call() else {
            continue;
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            continue;
        }
        let Ok(body) = resp
            .into_body()
            .with_config()
            .limit(MAX_FAVICON_BYTES)
            .read_to_vec()
        else {
            continue;
        };
        let png_slice = if body.starts_with(PNG_MAGIC) {
            body.as_slice()
        } else if let Some(embedded) = extract_ico_png(&body) {
            embedded
        } else {
            continue;
        };
        if let Some(img) = decode_png_to_render_image(png_slice) {
            save_bytes_atomic(&cache_path, png_slice);
            return Some(img);
        }
    }

    None
}

/// Render a Folio Split card thumbnail tile (PDF page preview or publisher/site plate).
#[allow(
    clippy::too_many_arguments,
    reason = "tile renderer takes tile metadata, geometry, cached images, state, and theme"
)]
pub(crate) fn render_card_tile(
    tile: &CardTile,
    row_idx: usize,
    item_key: &str,
    tile_w: f32,
    tile_h: f32,
    pdf_image: Option<Arc<RenderImage>>,
    site_favicon: Option<Arc<RenderImage>>,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
) -> AnyElement {
    let hover_border = theme.primary;

    match tile {
        CardTile::Pdf { att_key, title } => {
            let state_click = state.clone();
            let att_key_click = att_key.clone();
            let title_click = title.clone();
            let item_key_click = item_key.to_owned();

            let has_image = pdf_image.is_some();
            let inner = match pdf_image {
                Some(img_arc) => img(ImageSource::Render(img_arc))
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => render_pdf_skeleton(tile_w, theme),
            };
            let tile_bg: Hsla = if has_image {
                rgb(0xFFFFFF).into()
            } else {
                theme.card
            };

            div()
                .id(("card-tile-pdf", row_idx))
                .flex()
                .flex_none()
                .flex_col()
                .w(px(tile_w))
                .h(px(tile_h))
                .rounded(px(3.))
                .overflow_hidden()
                .cursor_pointer()
                .bg(tile_bg)
                .border_1()
                .border_color(with_alpha(theme.foreground, 0.16))
                .shadow(theme.sm_shadow())
                .hover(move |s| s.border_color(hover_border))
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_click.update(cx, |st, cx| {
                        st.open_attachment_tab(&att_key_click, &title_click, &item_key_click, cx);
                    });
                })
                .child(inner)
                .into_any_element()
        }
        CardTile::Site {
            url,
            host: _,
            monogram,
            accent_rgb,
        } => {
            let url_click = url.clone();
            // Centered icon floating cleanly in the tile column (no outer frame box).
            let icon_size = (tile_w - 6.0).clamp(30.0, 38.0);
            let badge = match site_favicon {
                Some(fav_arc) => div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(icon_size))
                    .p(px(3.))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(rgb(0xFFFFFF))
                    .border_1()
                    .border_color(with_alpha(theme.foreground, 0.10))
                    .hover(move |s| s.border_color(hover_border))
                    .child(
                        img(ImageSource::Render(fav_arc))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
                None => {
                    let mono_size = if monogram.chars().count() <= 1 {
                        15.0
                    } else {
                        12.5
                    };
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(icon_size))
                        .rounded(px(8.))
                        .bg(rgb(*accent_rgb))
                        .border_1()
                        .border_color(with_alpha(theme.foreground, 0.08))
                        .hover(move |s| s.border_color(hover_border))
                        .text_size(px(mono_size))
                        .line_height(px(mono_size))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(monogram.clone())
                }
            };

            div()
                .id(("card-tile-site", row_idx))
                .flex()
                .flex_none()
                .flex_col()
                .items_center()
                .justify_center()
                .w(px(tile_w))
                .h(px(tile_h))
                .cursor_pointer()
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    cx.open_url(&url_click);
                })
                .child(badge)
                .into_any_element()
        }
    }
}

/// Crisp miniature paper document skeleton shown while a PDF thumbnail loads or on wasm32.
fn render_pdf_skeleton(tile_w: f32, theme: &ThemeTokens) -> AnyElement {
    let inner_w = (tile_w - 10.0).max(16.0);
    let bar_strong = with_alpha(theme.muted_foreground, 0.18);
    let bar_soft = with_alpha(theme.muted_foreground, 0.12);
    let rule = theme.border_soft;
    div()
        .flex()
        .flex_col()
        .justify_between()
        .size_full()
        .p(px(5.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().w_full().h(px(3.)).rounded(px(1.)).bg(bar_strong))
                .child(
                    div()
                        .w(px((inner_w * 0.68).max(10.0)))
                        .h(px(3.))
                        .rounded(px(1.))
                        .bg(bar_strong),
                )
                .child(div().w_full().h(px(1.)).my(px(1.)).bg(rule))
                .child(div().w_full().h(px(2.)).rounded(px(1.)).bg(bar_soft))
                .child(
                    div()
                        .w(px((inner_w * 0.90).max(10.0)))
                        .h(px(2.))
                        .rounded(px(1.))
                        .bg(bar_soft),
                )
                .child(
                    div()
                        .w(px((inner_w * 0.74).max(10.0)))
                        .h(px(2.))
                        .rounded(px(1.))
                        .bg(bar_soft),
                ),
        )
        .child(
            div().flex().justify_center().child(
                div()
                    .px(px(4.))
                    .py(px(1.))
                    .rounded(px(2.))
                    .bg(with_alpha(theme.destructive, 0.10))
                    .border_1()
                    .border_color(with_alpha(theme.destructive, 0.24))
                    .text_size(px(7.5))
                    .line_height(px(9.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.destructive)
                    .child("PDF"),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Frame as TestFrame, Rgba, RgbaImage as TestRgbaImage};
    use serde_json::{Map, Value, json};
    use smallvec::smallvec as test_smallvec;

    fn make_item(
        item_type: &str,
        title: &str,
        primary_att: Option<(&str, &str)>,
        fields: Option<Map<String, Value>>,
    ) -> ItemSummary {
        let primary_attachment = primary_att.map(|(k, ct)| {
            serde_json::from_value(json!({
                "key": k,
                "contentType": ct,
            }))
            .expect("valid primary attachment json")
        });
        ItemSummary {
            key: "ITEM1".to_owned(),
            item_type: item_type.to_owned(),
            title: title.to_owned(),
            creators_summary: "Smith".to_owned(),
            year: Some(2025),
            publication: None,
            date_added: "2025-01-01T00:00:00Z".to_owned(),
            primary_attachment,
            attachment_count: if primary_att.is_some() { 1 } else { 0 },
            note_count: 0,
            fields,
            creators: None,
            tags: None,
        }
    }

    fn fields_map(entries: &[(&str, &str)]) -> Option<Map<String, Value>> {
        let mut map = Map::new();
        for &(k, v) in entries {
            map.insert(k.to_owned(), Value::String(v.to_owned()));
        }
        Some(map)
    }

    fn make_sized_render_image(w: u32, h: u32, seed: u8) -> Arc<RenderImage> {
        let rgba = TestRgbaImage::from_pixel(w, h, Rgba([seed, seed, seed, 255]));
        Arc::new(RenderImage::new(test_smallvec![TestFrame::new(rgba)]))
    }

    fn build_ico(entries: &[(u8, u8, &[u8])]) -> Vec<u8> {
        let count = entries.len() as u16;
        let mut buf = Vec::new();
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved
        buf.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
        buf.extend_from_slice(&count.to_le_bytes());

        let mut offset = 6usize + entries.len() * 16;
        for &(w, h, payload) in entries {
            buf.push(w);
            buf.push(h);
            buf.push(0); // color count
            buf.push(0); // reserved
            buf.extend_from_slice(&1u16.to_le_bytes()); // planes
            buf.extend_from_slice(&32u16.to_le_bytes()); // bit count
            buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += payload.len();
        }
        for &(_, _, payload) in entries {
            buf.extend_from_slice(payload);
        }
        buf
    }

    #[test]
    fn resolve_off_always_returns_none() {
        let item = make_item(
            "journalArticle",
            "Paper With PDF",
            Some(("ATT1", "application/pdf")),
            fields_map(&[("DOI", "10.1002/hep.32100")]),
        );
        assert_eq!(
            resolve_card_tile(&item, CardTileMode::Off, Some("https://nature.com/a")),
            None
        );
    }

    #[test]
    fn resolve_pdf_only_requires_pdf() {
        let pdf_item = make_item(
            "journalArticle",
            "Liver Outcomes",
            Some(("ATT_PDF", "application/pdf")),
            None,
        );
        assert_eq!(
            resolve_card_tile(&pdf_item, CardTileMode::PdfOnly, Some("https://nature.com")),
            Some(CardTile::Pdf {
                att_key: "ATT_PDF".to_owned(),
                title: "Liver Outcomes".to_owned(),
            })
        );

        let web_only = make_item("journalArticle", "No PDF Here", None, None);
        assert_eq!(
            resolve_card_tile(
                &web_only,
                CardTileMode::PdfOnly,
                Some("https://onlinelibrary.wiley.com/doi/10.1002/abc")
            ),
            None
        );

        let html_att = make_item(
            "journalArticle",
            "Snapshot Only",
            Some(("ATT_HTML", "text/html")),
            None,
        );
        assert_eq!(
            resolve_card_tile(&html_att, CardTileMode::PdfOnly, None),
            None
        );
    }

    #[test]
    fn resolve_pdf_or_site_prefers_pdf_over_webpage() {
        let item = make_item(
            "journalArticle",
            "Both PDF And URL",
            Some(("ATT_PDF", "application/pdf")),
            fields_map(&[("DOI", "10.1038/s41586-024-00001-1")]),
        );
        assert_eq!(
            resolve_card_tile(
                &item,
                CardTileMode::PdfOrSite,
                Some("https://www.nature.com/articles/s41586-024-00001-1")
            ),
            Some(CardTile::Pdf {
                att_key: "ATT_PDF".to_owned(),
                title: "Both PDF And URL".to_owned(),
            })
        );
    }

    #[test]
    fn resolve_site_extracts_webpage_hosts_and_curated_plates() {
        let item = make_item("journalArticle", "Wiley Paper", None, None);
        let tile = resolve_card_tile(
            &item,
            CardTileMode::PdfOrSite,
            Some("https://onlinelibrary.wiley.com/doi/10.1002/hep.32100"),
        )
        .expect("should resolve wiley tile");
        assert_eq!(
            tile,
            CardTile::Site {
                url: "https://onlinelibrary.wiley.com/doi/10.1002/hep.32100".to_owned(),
                host: "onlinelibrary.wiley.com".to_owned(),
                monogram: "W".to_owned(),
                accent_rgb: 0x004B87,
            }
        );

        let pubmed = resolve_card_tile(
            &item,
            CardTileMode::PdfOrSite,
            Some("https://pubmed.ncbi.nlm.nih.gov/38123456/"),
        )
        .expect("should resolve pubmed tile");
        assert!(matches!(
            pubmed,
            CardTile::Site {
                ref monogram,
                ..
            } if monogram == "PM"
        ));

        let lancet = resolve_card_tile(
            &item,
            CardTileMode::PdfOrSite,
            Some("https://www.thelancet.com/journals/lancet/article/PIIS0140"),
        )
        .expect("should resolve lancet tile");
        assert!(matches!(
            lancet,
            CardTile::Site {
                ref monogram,
                ..
            } if monogram == "L"
        ));

        let generic = resolve_card_tile(
            &item,
            CardTileMode::PdfOrSite,
            Some("https://www.example-journal.co.uk:8443/papers/42"),
        )
        .expect("should resolve generic host");
        assert!(matches!(
            generic,
            CardTile::Site {
                ref host,
                ref monogram,
                ..
            } if host == "www.example-journal.co.uk" && monogram == "EJ"
        ));
        assert_eq!(
            generic_short_label("www.example-journal.co.uk"),
            "example-journal"
        );
    }

    #[test]
    fn resolve_site_infers_publisher_from_doi_prefixes() {
        let wiley_item = make_item(
            "journalArticle",
            "Wiley DOI",
            None,
            fields_map(&[("DOI", "10.1002/hep.32100")]),
        );
        let tile = resolve_card_tile(&wiley_item, CardTileMode::PdfOrSite, None)
            .expect("should infer wiley from DOI");
        assert_eq!(
            tile,
            CardTile::Site {
                url: "https://doi.org/10.1002/hep.32100".to_owned(),
                host: "onlinelibrary.wiley.com".to_owned(),
                monogram: "W".to_owned(),
                accent_rgb: 0x004B87,
            }
        );

        let arxiv_item = make_item(
            "preprint",
            "arXiv Preprint",
            None,
            fields_map(&[("DOI", "https://doi.org/10.48550/arXiv.2401.12345")]),
        );
        let arxiv_tile = resolve_card_tile(&arxiv_item, CardTileMode::PdfOrSite, None)
            .expect("should infer arxiv from DOI");
        assert!(matches!(
            arxiv_tile,
            CardTile::Site {
                ref url,
                ref host,
                ref monogram,
                ..
            } if url == "https://doi.org/10.48550/arXiv.2401.12345"
                && host == "arxiv.org"
                && monogram == "aX"
        ));

        // When caller passes a `doi.org` webpage derived from DOI, still infer the publisher host.
        let nature_from_doi_url = resolve_card_tile(
            &make_item("journalArticle", "Nature Paper", None, None),
            CardTileMode::PdfOrSite,
            Some("https://doi.org/10.1038/s41586-024-00001-1"),
        )
        .expect("should infer nature from doi.org webpage");
        assert!(matches!(
            nature_from_doi_url,
            CardTile::Site {
                ref host,
                ref monogram,
                ..
            } if host == "nature.com" && monogram == "N"
        ));
    }

    #[test]
    fn resolve_linked_url_ignored_as_pdf() {
        let linked = make_item(
            "attachment",
            "remote.pdf",
            None,
            fields_map(&[
                ("linkMode", "linked_url"),
                ("contentType", "application/pdf"),
                ("filename", "remote.pdf"),
                ("url", "https://arxiv.org/pdf/2401.00001.pdf"),
            ]),
        );
        assert_eq!(
            resolve_card_tile(&linked, CardTileMode::PdfOnly, None),
            None
        );
        assert!(matches!(
            resolve_card_tile(&linked, CardTileMode::PdfOrSite, None),
            Some(CardTile::Site { ref host, .. }) if host == "arxiv.org"
        ));

        let stored = make_item(
            "attachment",
            "local.PDF",
            None,
            fields_map(&[("linkMode", "imported_file"), ("filename", "local.PDF")]),
        );
        assert_eq!(
            resolve_card_tile(&stored, CardTileMode::PdfOnly, None),
            Some(CardTile::Pdf {
                att_key: "ITEM1".to_owned(),
                title: "local.PDF".to_owned(),
            })
        );
    }

    #[test]
    fn resolve_neither_pdf_nor_url_returns_none() {
        let item = make_item("book", "Offline Monograph", None, None);
        assert_eq!(
            resolve_card_tile(&item, CardTileMode::PdfOrSite, None),
            None
        );
    }

    #[test]
    fn extract_ico_png_valid_bmp_and_truncated() {
        let mut small_png = PNG_MAGIC.to_vec();
        small_png.extend_from_slice(b"small-16x16");
        let mut ideal_png = PNG_MAGIC.to_vec();
        ideal_png.extend_from_slice(b"ideal-64x64-payload");

        let ico = build_ico(&[(16, 16, &small_png), (64, 64, &ideal_png)]);
        assert_eq!(extract_ico_png(&ico), Some(ideal_png.as_slice()));

        // BMP-only ICO (BITMAPINFOHEADER starts with 40 = 0x28 LE, not PNG signature).
        let bmp_payload = [0x28u8, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x20, 0x00];
        let bmp_ico = build_ico(&[(16, 16, &bmp_payload)]);
        assert_eq!(extract_ico_png(&bmp_ico), None);

        // Truncated header, truncated directory, and truncated payload.
        let single_ico = build_ico(&[(32, 32, &ideal_png)]);
        assert_eq!(extract_ico_png(&[0, 0, 1, 0]), None);
        assert_eq!(extract_ico_png(&single_ico[..10]), None);
        assert_eq!(extract_ico_png(&single_ico[..single_ico.len() - 4]), None);
    }

    #[test]
    fn image_byte_weighter_and_byte_bounded_eviction() {
        // Precomputed RGBA byte weight matches width * height * 4 and is never 0.
        let img_32x16 = WeightedImage::new(make_sized_render_image(32, 16, 7));
        assert_eq!(img_32x16.bytes, 32 * 16 * 4);
        assert_eq!(ImageByteWeighter.weight(&"k", &img_32x16), 32 * 16 * 4);

        let empty_img = WeightedImage::new(Arc::new(RenderImage::new(smallvec::SmallVec::<
            [TestFrame; 1],
        >::new())));
        assert_eq!(empty_img.bytes, 1);
        assert_eq!(ImageByteWeighter.weight(&"empty", &empty_img), 1);

        // Byte-bounded eviction with quick_cache keeps total pixel bytes within cap and queues
        // every evicted RenderImage for GPU atlas release via EvictDropLifecycle.
        let budget_bytes = 8 * 1024u64; // fits at most two 32x32 RGBA images (4 KiB each)
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let bounded: PdfThumbCache = QuickCache::with(
            8,
            budget_bytes,
            ImageByteWeighter,
            DefaultHashBuilder::default(),
            EvictDropLifecycle {
                dropped: Arc::clone(&dropped),
            },
        );
        for i in 0..10u8 {
            let key = (format!("ATT_{i}"), 96u32);
            bounded.insert(key, WeightedImage::new(make_sized_render_image(32, 32, i)));
        }
        assert!(
            bounded.weight() <= budget_bytes,
            "cache weight {} exceeded {budget_bytes}",
            bounded.weight()
        );
        assert!(bounded.len() <= 2);
        assert!(bounded.len() >= 1);
        let evicted_count = dropped.lock().expect("lock dropped").len();
        assert_eq!(
            evicted_count + bounded.len(),
            10,
            "every evicted image must be queued for window.drop_image"
        );

        // Lock-free CardThumbs cache lookups (borrowed PdfThumbLookup + case-insensitive host)
        // and clear() queue all live images for GPU drop and reset both caches cleanly.
        let mut thumbs = CardThumbs::new();
        assert!(thumbs.pdf_cache.capacity() >= MAX_PDF_THUMB_CACHE_BYTES);
        assert!(thumbs.favicon_cache.capacity() >= MAX_FAVICON_CACHE_BYTES);

        let pdf_img = make_sized_render_image(64, 80, 1);
        let fav_img = make_sized_render_image(32, 32, 2);
        thumbs
            .pdf_cache
            .insert(("ATT_0".to_owned(), 96), WeightedImage::new(pdf_img.clone()));
        thumbs
            .favicon_cache
            .insert("nature.com".to_owned(), WeightedImage::new(fav_img.clone()));

        assert!(thumbs.cached_pdf_thumb("ATT_0", 48.0).is_some());
        assert!(thumbs.cached_pdf_thumb("ATT_MISSING", 48.0).is_none());
        assert!(thumbs.cached_site_favicon("nature.com").is_some());
        assert!(thumbs.cached_site_favicon("  Nature.COM ").is_some());
        assert!(thumbs.cached_site_favicon("unknown.example.org").is_none());

        thumbs.clear();
        assert!(thumbs.pdf_cache.is_empty());
        assert!(thumbs.favicon_cache.is_empty());
        assert!(thumbs.cached_pdf_thumb("ATT_0", 48.0).is_none());
        assert!(thumbs.cached_site_favicon("nature.com").is_none());
        assert!(thumbs.has_pending_dropped_images());
        let (cleared_drops, has_more) = thumbs.take_dropped_images(MAX_GPU_DROPS_PER_FRAME);
        assert!(!has_more);
        assert_eq!(cleared_drops.len(), 2);
        assert!(cleared_drops.iter().any(|img| Arc::ptr_eq(img, &pdf_img)));
        assert!(cleared_drops.iter().any(|img| Arc::ptr_eq(img, &fav_img)));
        assert!(!thumbs.has_pending_dropped_images());
    }

    #[test]
    fn evicted_and_cleared_images_drain_in_bounded_batches() {
        let mut thumbs = CardThumbs::new();
        for i in 0..100u8 {
            thumbs.pdf_cache.insert(
                (format!("IMG_{i}"), 96),
                WeightedImage::new(make_sized_render_image(32, 32, i)),
            );
        }
        thumbs.clear();
        assert!(thumbs.has_pending_dropped_images());

        let (first_batch, more_after_first) = thumbs.take_dropped_images(MAX_GPU_DROPS_PER_FRAME);
        assert_eq!(first_batch.len(), MAX_GPU_DROPS_PER_FRAME);
        assert!(more_after_first);

        let (second_batch, more_after_second) = thumbs.take_dropped_images(MAX_GPU_DROPS_PER_FRAME);
        assert_eq!(second_batch.len(), 100 - MAX_GPU_DROPS_PER_FRAME);
        assert!(!more_after_second);
        assert!(!thumbs.has_pending_dropped_images());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn adaptive_scroll_idle_gate_keeps_pdf_workers_running_and_caps_visible_first_uploads() {
        let thumbs = CardThumbs::new();
        let start = Instant::now();

        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            assert!(!guard.is_scrolling_at(start));
            assert_eq!(guard.idle_delay(), Duration::from_millis(SCROLL_IDLE_DEFAULT_MS));

            // First scroll event uses the default 260 ms idle window.
            guard.push_pending_pdf(pdf_job("PDF_OFFSCREEN"));
            guard.push_pending_pdf(pdf_job("PDF_VISIBLE"));
            guard.push_pending_favicon("stale.example.org".to_owned());
            guard.pdf_in_flight = 1;
            guard.favicon_in_flight = 1;
            assert!(!guard.record_scroll_at(start));
            assert!(guard.is_scrolling_at(start));
            assert!(guard.is_scrolling_at(
                start + Duration::from_millis(SCROLL_IDLE_DEFAULT_MS - 1)
            ));
            assert!(!guard.is_scrolling_at(
                start + Duration::from_millis(SCROLL_IDLE_DEFAULT_MS)
            ));

            // A 120 ms inter-stroke gap adapts idle delay to clamp(120 * 2.5, 240, 380) = 300 ms.
            let t2 = start + Duration::from_millis(120);
            guard.record_scroll_at(t2);
            assert_eq!(guard.idle_delay(), Duration::from_millis(300));
            // Same-tick duplicate (<20 ms) must not drag the cadence down.
            guard.record_scroll_at(t2 + Duration::from_millis(3));
            assert_eq!(guard.idle_delay(), Duration::from_millis(300));
            // Slow 200 ms stroke clamps to 380 ms; >600 ms gap resets to default 260 ms.
            let t3 = t2 + Duration::from_millis(200);
            guard.record_scroll_at(t3);
            assert_eq!(guard.idle_delay(), Duration::from_millis(380));
            let t4 = t3 + Duration::from_millis(700);
            guard.record_scroll_at(t4);
            assert_eq!(guard.idle_delay(), Duration::from_millis(SCROLL_IDLE_DEFAULT_MS));
            // Re-anchor to now so `is_scrolling()` is true for the checks below.
            guard.last_scroll_at = Some(Instant::now());
            guard.visible_att_keys.insert("PDF_VISIBLE".to_owned());
        }

        // PDF workers NEVER pause or drop `pending_pdf` mid-scroll, and prefer visible cards.
        let popped = pop_next_pdf_job(&thumbs.inner, &thumbs.pdf_cache)
            .expect("PDF worker must continue popping while scrolling");
        assert_eq!(popped.1.key.0, "PDF_VISIBLE");
        {
            let guard = thumbs.inner.lock().expect("lock thumbs");
            assert_eq!(guard.pending_pdf.len(), 1, "remaining PDF jobs stay queued");
            assert_eq!(guard.pdf_in_flight, 1);
        }

        // Favicon network fetches still pause while scrolling and schedule a single settle wake.
        match pop_next_favicon_job(&thumbs.inner, &thumbs.favicon_cache) {
            NextJob::PausedForScroll {
                schedule_settle_wake,
            } => assert!(schedule_settle_wake),
            _ => panic!("expected favicon worker to pause while scrolling"),
        }
        {
            let guard = thumbs.inner.lock().expect("lock thumbs");
            assert!(guard.pending_favicons.is_empty());
            assert!(guard.deferred_after_scroll);
            assert!(guard.settle_wake_scheduled);
            assert_eq!(guard.favicon_in_flight, 0);
        }

        // Stage a burst of completed PDF thumbnails while scrolling: promotion must hold off
        // mid-scroll, then promote visible keys FIRST at MAX_GPU_UPLOADS_PER_FRAME = 2 per frame.
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.visible_att_keys.clear();
            guard.visible_att_keys.insert("BURST_1".to_owned());
            guard.visible_att_keys.insert("BURST_3".to_owned());
            for i in 0..6u8 {
                guard.push_ready_pdf(
                    (format!("BURST_{i}"), 96),
                    WeightedImage::new(make_sized_render_image(32, 32, i)),
                );
            }
        }
        assert!(
            !thumbs.promote_ready_batch_with_budget(
                MAX_GPU_UPLOADS_PER_FRAME,
                MAX_PROMOTE_FRAME_BUDGET,
            ),
            "must not promote new GPU uploads mid-scroll"
        );
        assert!(thumbs.pdf_cache.is_empty());

        // Settle scrolling: frame 1 promotes the two visible keys first.
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.last_scroll_at = None;
        }
        assert!(
            thumbs.promote_ready_batch_with_budget(
                MAX_GPU_UPLOADS_PER_FRAME,
                MAX_PROMOTE_FRAME_BUDGET,
            ),
            "remaining staged uploads should request another frame"
        );
        assert_eq!(thumbs.pdf_cache.len(), MAX_GPU_UPLOADS_PER_FRAME);
        assert!(thumbs.cached_pdf_thumb("BURST_1", 48.0).is_some());
        assert!(thumbs.cached_pdf_thumb("BURST_3", 48.0).is_some());

        // Frame 2 promotes 2 more; frame 3 finishes the remaining 2.
        assert!(thumbs.promote_ready_batch_with_budget(
            MAX_GPU_UPLOADS_PER_FRAME,
            MAX_PROMOTE_FRAME_BUDGET,
        ));
        assert_eq!(thumbs.pdf_cache.len(), 4);
        assert!(!thumbs.promote_ready_batch_with_budget(
            MAX_GPU_UPLOADS_PER_FRAME,
            MAX_PROMOTE_FRAME_BUDGET,
        ));
        assert_eq!(thumbs.pdf_cache.len(), 6);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_pdf_evicts_offscreen_before_visible_and_att_path_cache_is_bounded() {
        let thumbs = CardThumbs::new();
        thumbs.set_visible_attachment_keys(["KEEP_ME"]);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.push_pending_pdf(pdf_job("KEEP_ME"));
            for i in 0..(MAX_PENDING_QUEUE + 5) {
                guard.push_pending_pdf(pdf_job(&format!("OFF_{i}")));
            }
            assert_eq!(guard.pending_pdf.len(), MAX_PENDING_QUEUE);
            assert!(
                guard.pending_pdf_keys.contains(&("KEEP_ME".to_owned(), 96)),
                "visible key must survive off-screen queue pressure"
            );
            assert_queues_in_sync(&guard);
        }

        // Bounded S3-FIFO attachment path cache supports zero-alloc lookup and clear().
        thumbs
            .att_path_cache
            .insert(("lib.sqlite".to_owned(), "ATT1".to_owned()), Some("/a.pdf".to_owned()));
        assert_eq!(
            thumbs
                .att_path_cache
                .get(&AttPathLookup("lib.sqlite", "ATT1")),
            Some(Some("/a.pdf".to_owned()))
        );
        assert_eq!(MAX_PDF_THUMBS, 768);
        assert_eq!(MAX_PDF_BYTES, 24 * 1024 * 1024);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn pdf_job(att_key: &str) -> PdfThumbJob {
        PdfThumbJob {
            key: (att_key.to_owned(), 96),
            path: None,
            db_path: "library.sqlite".to_owned(),
            attachments_base_dir: None,
            tile_h: 58.0,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn assert_queues_in_sync(inner: &CardThumbsInner) {
        let pdf: HashSet<PdfThumbKey> = inner.pending_pdf.iter().map(|j| j.key.clone()).collect();
        assert_eq!(
            pdf.len(),
            inner.pending_pdf.len(),
            "no PDF request is queued twice"
        );
        assert_eq!(pdf, inner.pending_pdf_keys);
        let hosts: HashSet<String> = inner.pending_favicons.iter().cloned().collect();
        assert_eq!(
            hosts.len(),
            inner.pending_favicons.len(),
            "no host is queued twice"
        );
        assert_eq!(hosts, inner.pending_favicon_keys);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_pdf_keys_follow_the_queue() {
        let mut inner = CardThumbsInner::new();
        for key in ["A", "B", "C"] {
            inner.push_pending_pdf(pdf_job(key));
        }
        assert_queues_in_sync(&inner);

        // A repeated request moves to the back (taken next) and is never queued twice.
        assert!(inner.bump_pending_pdf(&("A".to_owned(), 96)));
        inner.push_pending_pdf(pdf_job("B"));
        assert_queues_in_sync(&inner);
        let order: Vec<&str> = inner.pending_pdf.iter().map(|j| j.key.0.as_str()).collect();
        assert_eq!(order, ["C", "A", "B"]);
        assert!(!inner.bump_pending_pdf(&("Z".to_owned(), 96)));

        // Past the bound, the oldest requests leave the queue and the key set together.
        for i in 0..MAX_PENDING_QUEUE {
            inner.push_pending_pdf(pdf_job(&format!("N{i}")));
        }
        assert_eq!(inner.pending_pdf.len(), MAX_PENDING_QUEUE);
        assert!(!inner.pending_pdf_keys.contains(&("C".to_owned(), 96)));
        assert_queues_in_sync(&inner);

        let newest = inner.pop_pending_pdf().expect("a queued request");
        assert_eq!(newest.key.0, format!("N{}", MAX_PENDING_QUEUE - 1));
        assert!(
            !inner.bump_pending_pdf(&newest.key),
            "a taken request is no longer queued"
        );
        assert_queues_in_sync(&inner);
        inner.push_pending_pdf(newest);
        assert_queues_in_sync(&inner);

        inner.clear_pending();
        assert!(inner.pending_pdf.is_empty());
        assert_queues_in_sync(&inner);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_favicon_keys_follow_the_queue_and_clear() {
        let mut thumbs = CardThumbs::new();
        {
            let mut inner = thumbs.inner.lock().expect("lock thumbs");
            for i in 0..(MAX_PENDING_QUEUE + 3) {
                inner.push_pending_favicon(format!("host-{i}.example.org"));
            }
            assert_eq!(inner.pending_favicons.len(), MAX_PENDING_QUEUE);
            assert!(!inner.pending_favicon_keys.contains("host-0.example.org"));
            assert!(inner.bump_pending_favicon("host-3.example.org"));
            assert_eq!(
                inner.pending_favicons.back().map(String::as_str),
                Some("host-3.example.org")
            );
            assert_eq!(
                inner.pop_pending_favicon().as_deref(),
                Some("host-3.example.org")
            );
            inner.push_pending_pdf(pdf_job("A"));
            assert_queues_in_sync(&inner);
        }

        thumbs.clear();
        let inner = thumbs.inner.lock().expect("lock thumbs");
        assert!(inner.pending_favicons.is_empty() && inner.pending_pdf.is_empty());
        assert_queues_in_sync(&inner);
    }

    #[test]
    fn quantize_thumb_w_clamps_hidpi_buckets() {
        assert_eq!(quantize_thumb_w(20.0), 64);
        assert_eq!(quantize_thumb_w(48.0), 96);
        assert_eq!(quantize_thumb_w(120.0), 160);
        assert_eq!(quantize_thumb_w(f32::NAN), 96);
    }
}
