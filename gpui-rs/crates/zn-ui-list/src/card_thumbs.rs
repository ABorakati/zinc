//! Lazy PDF page-1 thumbnail rasterizer and website favicon / publisher plate engine
//! for the Folio Split card view.
//!
//! * PDF items resolve to [`CardTile::Pdf`] and lazily rasterize page 1 at 2× HiDPI
//!   resolution through a two-lane `Priority::Low` pipeline (`FastCache` disk-cache lane +
//!   `ColdRasterize` lane, each bounded to 2 concurrent workers with visible-first LIFO
//!   priority), backed by a zero-decode `ZNT2` raw BGRA8 disk cache and a byte-bounded
//!   in-memory S3-FIFO cache.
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
use zn_ui_theme::{ThemeTokens, mix_hsla, with_alpha};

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
const MAX_FAST_IN_FLIGHT: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_COLD_IN_FLIGHT: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAST_FAVICON_IN_FLIGHT: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAVICON_IN_FLIGHT: usize = 2;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_QUEUE: usize = 48;
#[cfg(not(target_arch = "wasm32"))]
const MAX_READY_QUEUE: usize = 48;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAILED_KEYS: usize = 512;
#[cfg(not(target_arch = "wasm32"))]
const MAX_ATT_PATH_CACHE: usize = 8192;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PDF_BYTES: u64 = 256 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_FAVICON_BYTES: u64 = 128 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const FAVICON_TIMEOUT_SECS: u64 = 3;
#[cfg(any(not(target_arch = "wasm32"), test))]
const MAX_CACHED_IMAGE_DIM: u32 = 1024;
/// Binary raw-BGRA8 thumbnail cache magic (`"ZNT2"`, LE `0x3254_4E5A`).
#[cfg(any(not(target_arch = "wasm32"), test))]
const ZNT2_MAGIC: [u8; 4] = *b"ZNT2";
/// Fixed 16-byte little-endian header: `magic[4]`, `w: u32`, `h: u32`, `payload_len: u32`.
#[cfg(any(not(target_arch = "wasm32"), test))]
const ZNT2_HEADER_LEN: usize = 16;
/// Common quantized 2× HiDPI thumbnail widths probed as lock-free fallbacks when toggling
/// Compact/Comfortable card density (`40px -> 80`, `44px -> 88`) or default width (`96`).
const FALLBACK_THUMB_WIDTHS: [u32; 3] = [88, 80, 96];
/// All thumbnail/favicon completions coalesce through this timer so repaints never burst.
#[cfg(not(target_arch = "wasm32"))]
const NOTIFY_COALESCE: Duration = Duration::from_millis(40);
/// Minimum inter-event gap counted toward the adaptive gesture cadence (filters same-tick duplicates).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_INTERVAL_MIN_MS: f32 = 20.0;
/// Gap longer than this starts a fresh scroll gesture and resets the adaptive cadence.
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_INTERVAL_RESET_MS: f32 = 600.0;
/// Default idle gate before promoting full GPU upload batches when no inter-stroke interval is recorded yet.
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_DEFAULT_MS: u64 = 110;
/// Lower bound of the adaptive scroll idle gate.
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_MIN_MS: u64 = 95;
/// Upper bound of the adaptive scroll idle gate (never leaves thumbnails waiting too long).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_MAX_MS: u64 = 140;
/// Multiplier applied to the EMA scroll interval (`clamp(interval * 1.6, 95ms, 140ms)`).
#[cfg(not(target_arch = "wasm32"))]
const SCROLL_IDLE_MULTIPLIER: f32 = 1.6;
/// Scroll speed threshold (px/s) above which mid-scroll GPU atlas uploads are suppressed completely.
#[cfg(not(target_arch = "wasm32"))]
const FLICK_VELOCITY_PX_PER_SEC: f32 = 1400.0;
/// Maximum number of visible-only PDF thumbnails/favicons piggybacked onto an already-painting
/// slow scroll frame.
#[cfg(not(target_arch = "wasm32"))]
const MAX_SLOW_SCROLL_UPLOADS_PER_FRAME: usize = 2;
/// Maximum number of newly completed thumbnails/favicons promoted into the live caches per paint
/// frame once scrolling settles.
#[cfg(not(target_arch = "wasm32"))]
const MAX_IDLE_GPU_UPLOADS_PER_FRAME: usize = 6;
/// Per-frame time budget for promoting staged thumbnails/favicons into live caches (1.5 ms).
#[cfg(not(target_arch = "wasm32"))]
const MAX_PROMOTE_FRAME_BUDGET: Duration = Duration::from_micros(1500);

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

/// Zero-allocation lookup of `(att_key, raw_path_hint)` for an item's PDF card thumbnail, if any.
pub(crate) fn pdf_attachment_key_and_path(item: &ItemSummary) -> Option<(&str, Option<&str>)> {
    if let Some(ref pa) = item.primary_attachment
        && is_pdf_content_type(&pa.content_type)
    {
        return Some((pa.key.as_str(), pa.path.as_deref()));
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
                return Some((item.key.as_str(), field_ref("path")));
            }
        }
    }

    None
}

/// Zero-allocation lookup of the attachment key used for an item's PDF card thumbnail, if any.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "visible thumbnail prioritization is native-only")
)]
pub(crate) fn pdf_attachment_key(item: &ItemSummary) -> Option<&str> {
    pdf_attachment_key_and_path(item).map(|(key, _)| key)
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
struct FastPdfJob {
    key: PdfThumbKey,
    /// Already-resolved on-disk or memory-PDF path from `att_path_cache` or in-memory DB.
    /// `None` means the fast worker resolves it via `resolve_hinted_attachment_path`.
    path: Option<String>,
    /// Raw attachment path hint (`attachments:...`, `storage:...`, or literal) from
    /// `ItemSummary::primary_attachment.path` so resolution avoids opening SQLite.
    raw_path_hint: Option<String>,
    db_path: String,
    attachments_base_dir: Option<String>,
    tile_h: f32,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct ColdPdfJob {
    key: PdfThumbKey,
    /// Already-resolved on-disk file path or in-memory PDF key.
    path: String,
    /// Target `ZNT2` cache path to write after staging (`None` for in-memory demo PDFs).
    cache_path: Option<PathBuf>,
    /// Pre-fetched bytes for in-memory demo PDFs (`None` for on-disk files rasterized via mmap).
    memory_pdf: Option<Arc<Vec<u8>>>,
    tile_h: f32,
}

#[cfg(not(target_arch = "wasm32"))]
enum FastPdfProbeOutcome {
    /// Loaded directly from `ZNT2` disk cache (~20 µs).
    Hit(Arc<RenderImage>),
    /// PDF exists on disk or in memory, not yet in `ZNT2` cache; hand off to Cold lane.
    Miss(ColdPdfJob),
    /// Missing file, oversized (>256 MiB), or unresolvable attachment.
    Failed,
}

#[cfg(not(target_arch = "wasm32"))]
struct FastPdfProbeResult {
    /// Newly resolved path for on-disk DB lookups (`Some(path_opt)`), cached back into
    /// `att_path_cache` so repeated requests avoid re-querying SQLite.
    resolved_path: Option<Option<String>>,
    outcome: FastPdfProbeOutcome,
}

#[cfg(not(target_arch = "wasm32"))]
enum FastFinishAction {
    /// Thumbnail was staged into `ready_pdf` and warrants a coalesced UI notify.
    Staged,
    /// Cache miss handed off to `pending_cold_pdf` and claimed a Cold worker slot to spawn.
    SpawnCold,
    /// Handled silently (stale epoch, failed, or Cold pool already at capacity).
    Done,
}

#[cfg(not(target_arch = "wasm32"))]
enum FastFaviconProbeOutcome {
    /// Loaded directly from raw BGRA8 `ZNT2` disk cache (~15 µs); no disk write needed.
    HitZnt2(Arc<RenderImage>),
    /// Loaded from legacy `site-favicons-v1` PNG disk cache; upgrade to `ZNT2` asynchronously
    /// after staging and notifying the view.
    HitPngUpgrade {
        image: Arc<RenderImage>,
        znt2_path: PathBuf,
    },
    /// Not cached on disk; hand off to Cold network fetch lane.
    Miss,
}

#[cfg(not(target_arch = "wasm32"))]
enum FastFaviconFinishAction {
    /// Favicon was staged into `ready_favicons` and warrants a coalesced UI notify.
    Staged {
        upgrade_znt2: Option<(Arc<RenderImage>, PathBuf)>,
    },
    /// Disk miss handed off to `pending_cold_favicons` and claimed a Cold worker slot to spawn.
    SpawnCold,
    /// Disk miss queued in `pending_cold_favicons`, deferred while scrolling is active.
    DeferredForScroll { schedule_settle_wake: bool },
    /// Handled silently (stale epoch or Cold pool already at capacity).
    Done,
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
    /// Fast disk-cache probe queue (`ZNT2` reads ~20 µs), completely decoupled from Cold rasterize.
    pending_fast_pdf: VecDeque<FastPdfJob>,
    /// Keys of `pending_fast_pdf`, so repeated requests bump without scanning.
    pending_fast_keys: HashSet<PdfThumbKey>,
    fast_in_flight: usize,
    /// Cold PDF rasterization queue (`hayro` mmap first-page renders), fed by Fast lane misses.
    pending_cold_pdf: VecDeque<ColdPdfJob>,
    /// Keys of `pending_cold_pdf`.
    pending_cold_keys: HashSet<PdfThumbKey>,
    cold_in_flight: usize,
    favicon_failed: HashSet<String>,
    favicon_active: HashSet<String>,
    /// Fast disk-cache probe queue for site favicons (`ZNT2` / legacy PNG reads), completely
    /// decoupled from cold HTTP network fetches and never paused or wiped during scroll.
    pending_fast_favicons: VecDeque<String>,
    /// Hosts currently queued in `pending_fast_favicons`.
    pending_fast_favicon_keys: HashSet<String>,
    fast_favicon_in_flight: usize,
    /// Cold network favicon fetch queue (`ureq` HTTP requests), fed by Fast lane disk misses.
    pending_cold_favicons: VecDeque<String>,
    /// Hosts currently queued in `pending_cold_favicons`.
    pending_cold_favicon_keys: HashSet<String>,
    cold_favicon_in_flight: usize,
    /// Attachment keys currently visible (plus near-viewport buffer) in the card list, used to
    /// prioritize both background decoding and UI-thread GPU cache promotion.
    visible_att_keys: HashSet<String>,
    /// Site hosts currently visible (plus near-viewport buffer) in the card list, used to
    /// prioritize both background favicon decoding/fetching and UI-thread GPU cache promotion.
    visible_favicon_hosts: HashSet<String>,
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
    /// Timestamp of the most recent scroll offset change; while within `idle_delay()`, worker
    /// `cx.notify()` wakes are suppressed and GPU promotion uses velocity-aware gating.
    last_scroll_at: Option<Instant>,
    /// Timestamp of the most recent non-zero scroll delta sample used to compute scroll velocity.
    last_velocity_sample_at: Option<Instant>,
    /// Exponentially smoothed vertical scroll velocity in CSS pixels per second.
    scroll_velocity_px_s: f32,
    /// Exponential moving average of consecutive wheel/scroll intervals within 600 ms, used to
    /// adapt the idle gate (`clamp(interval * 1.6, 95ms, 140ms)`).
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
            pending_fast_pdf: VecDeque::new(),
            pending_fast_keys: HashSet::new(),
            fast_in_flight: 0,
            pending_cold_pdf: VecDeque::new(),
            pending_cold_keys: HashSet::new(),
            cold_in_flight: 0,
            favicon_failed: HashSet::new(),
            favicon_active: HashSet::new(),
            pending_fast_favicons: VecDeque::new(),
            pending_fast_favicon_keys: HashSet::new(),
            fast_favicon_in_flight: 0,
            pending_cold_favicons: VecDeque::new(),
            pending_cold_favicon_keys: HashSet::new(),
            cold_favicon_in_flight: 0,
            visible_att_keys: HashSet::new(),
            visible_favicon_hosts: HashSet::new(),
            ready_pdf: VecDeque::new(),
            ready_pdf_keys: HashSet::new(),
            ready_favicons: VecDeque::new(),
            ready_favicon_keys: HashSet::new(),
            notify_scheduled: false,
            last_scroll_at: None,
            last_velocity_sample_at: None,
            scroll_velocity_px_s: 0.0,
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

    fn record_scroll_at(&mut self, now: Instant, delta_px: f32) -> bool {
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
        let abs_delta = if delta_px.is_finite() {
            delta_px.abs()
        } else {
            0.0
        };
        if abs_delta > 0.0 {
            let dt_secs = self
                .last_velocity_sample_at
                .map(|prev| now.saturating_duration_since(prev).as_secs_f32());
            match dt_secs {
                Some(dt) if dt <= SCROLL_INTERVAL_RESET_MS / 1000.0 => {
                    let inst_vel = abs_delta / dt.max(0.008);
                    self.scroll_velocity_px_s = self.scroll_velocity_px_s * 0.4 + inst_vel * 0.6;
                }
                _ => {
                    // Fresh gesture: estimate initial speed against a standard 60 Hz frame step.
                    self.scroll_velocity_px_s = abs_delta / 0.016_667;
                }
            }
            self.last_velocity_sample_at = Some(now);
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

    /// Move a queued fast-lane PDF request to the back of the queue, where workers take from first.
    fn bump_pending_fast_pdf(&mut self, key: &PdfThumbKey) -> bool {
        if !self.pending_fast_keys.contains(key) {
            return false;
        }
        if self.pending_fast_pdf.back().is_some_and(|job| &job.key == key) {
            return true;
        }
        if let Some(pos) = self.pending_fast_pdf.iter().position(|job| &job.key == key)
            && let Some(job) = self.pending_fast_pdf.remove(pos)
        {
            self.pending_fast_pdf.push_back(job);
        }
        true
    }

    /// Queue a fast-lane PDF request at the back, dropping the oldest off-screen requests past
    /// `cap`. A request already queued only moves to the back.
    fn push_pending_fast_pdf_with_cap(&mut self, job: FastPdfJob, cap: usize) {
        if self.bump_pending_fast_pdf(&job.key) {
            return;
        }
        while self.pending_fast_pdf.len() >= cap {
            let evict_pos = if !self.visible_att_keys.is_empty() {
                self.pending_fast_pdf
                    .iter()
                    .position(|queued| !self.visible_att_keys.contains(&queued.key.0))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.pending_fast_pdf.remove(pos),
                None => self.pending_fast_pdf.pop_front(),
            };
            if let Some(old) = removed {
                self.pending_fast_keys.remove(&old.key);
            } else {
                break;
            }
        }
        self.pending_fast_keys.insert(job.key.clone());
        self.pending_fast_pdf.push_back(job);
    }

    fn push_pending_fast_pdf(&mut self, job: FastPdfJob) {
        self.push_pending_fast_pdf_with_cap(job, MAX_PENDING_QUEUE);
    }

    /// Take the newest queued fast-lane PDF request, preferring currently visible cards first.
    fn pop_pending_fast_pdf(&mut self) -> Option<FastPdfJob> {
        let job = if !self.visible_att_keys.is_empty()
            && let Some(pos) = self
                .pending_fast_pdf
                .iter()
                .rposition(|job| self.visible_att_keys.contains(&job.key.0))
        {
            self.pending_fast_pdf.remove(pos)?
        } else {
            self.pending_fast_pdf.pop_back()?
        };
        self.pending_fast_keys.remove(&job.key);
        Some(job)
    }

    /// Move a queued cold-lane PDF request to the back of the queue.
    fn bump_pending_cold_pdf(&mut self, key: &PdfThumbKey) -> bool {
        if !self.pending_cold_keys.contains(key) {
            return false;
        }
        if self.pending_cold_pdf.back().is_some_and(|job| &job.key == key) {
            return true;
        }
        if let Some(pos) = self.pending_cold_pdf.iter().position(|job| &job.key == key)
            && let Some(job) = self.pending_cold_pdf.remove(pos)
        {
            self.pending_cold_pdf.push_back(job);
        }
        true
    }

    /// Queue a cold-lane PDF rasterization request at the back, dropping oldest off-screen
    /// requests past `cap`.
    fn push_pending_cold_pdf_with_cap(&mut self, job: ColdPdfJob, cap: usize) {
        if self.bump_pending_cold_pdf(&job.key) {
            return;
        }
        while self.pending_cold_pdf.len() >= cap {
            let evict_pos = if !self.visible_att_keys.is_empty() {
                self.pending_cold_pdf
                    .iter()
                    .position(|queued| !self.visible_att_keys.contains(&queued.key.0))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.pending_cold_pdf.remove(pos),
                None => self.pending_cold_pdf.pop_front(),
            };
            if let Some(old) = removed {
                self.pending_cold_keys.remove(&old.key);
            } else {
                break;
            }
        }
        self.pending_cold_keys.insert(job.key.clone());
        self.pending_cold_pdf.push_back(job);
    }

    fn push_pending_cold_pdf(&mut self, job: ColdPdfJob) {
        self.push_pending_cold_pdf_with_cap(job, MAX_PENDING_QUEUE);
    }

    /// Take the newest queued cold-lane PDF request, preferring currently visible cards first.
    fn pop_pending_cold_pdf(&mut self) -> Option<ColdPdfJob> {
        let job = if !self.visible_att_keys.is_empty()
            && let Some(pos) = self
                .pending_cold_pdf
                .iter()
                .rposition(|job| self.visible_att_keys.contains(&job.key.0))
        {
            self.pending_cold_pdf.remove(pos)?
        } else {
            self.pending_cold_pdf.pop_back()?
        };
        self.pending_cold_keys.remove(&job.key);
        Some(job)
    }

    /// Move a queued fast-lane favicon request to the back. Returns `false` when not queued.
    fn bump_pending_fast_favicon(&mut self, host: &str) -> bool {
        if !self.pending_fast_favicon_keys.contains(host) {
            return false;
        }
        if self.pending_fast_favicons.back().is_some_and(|h| h == host) {
            return true;
        }
        if let Some(pos) = self.pending_fast_favicons.iter().position(|h| h == host)
            && let Some(queued) = self.pending_fast_favicons.remove(pos)
        {
            self.pending_fast_favicons.push_back(queued);
        }
        true
    }

    /// Queue a fast-lane favicon disk-probe request at the back, evicting oldest off-screen hosts
    /// before visible hosts past `cap`.
    fn push_pending_fast_favicon_with_cap(&mut self, host: String, cap: usize) {
        if self.bump_pending_fast_favicon(&host) {
            return;
        }
        while self.pending_fast_favicons.len() >= cap {
            let evict_pos = if !self.visible_favicon_hosts.is_empty() {
                self.pending_fast_favicons
                    .iter()
                    .position(|queued| !self.visible_favicon_hosts.contains(queued))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.pending_fast_favicons.remove(pos),
                None => self.pending_fast_favicons.pop_front(),
            };
            if let Some(old) = removed {
                self.pending_fast_favicon_keys.remove(&old);
            } else {
                break;
            }
        }
        self.pending_fast_favicon_keys.insert(host.clone());
        self.pending_fast_favicons.push_back(host);
    }

    fn push_pending_fast_favicon(&mut self, host: String) {
        self.push_pending_fast_favicon_with_cap(host, MAX_PENDING_QUEUE);
    }

    /// Take the newest queued fast-lane favicon request, preferring currently visible hosts first.
    fn pop_pending_fast_favicon(&mut self) -> Option<String> {
        let host = if !self.visible_favicon_hosts.is_empty()
            && let Some(pos) = self
                .pending_fast_favicons
                .iter()
                .rposition(|h| self.visible_favicon_hosts.contains(h))
        {
            self.pending_fast_favicons.remove(pos)?
        } else {
            self.pending_fast_favicons.pop_back()?
        };
        self.pending_fast_favicon_keys.remove(&host);
        Some(host)
    }

    /// Move a queued cold-lane favicon request to the back. Returns `false` when not queued.
    fn bump_pending_cold_favicon(&mut self, host: &str) -> bool {
        if !self.pending_cold_favicon_keys.contains(host) {
            return false;
        }
        if self.pending_cold_favicons.back().is_some_and(|h| h == host) {
            return true;
        }
        if let Some(pos) = self.pending_cold_favicons.iter().position(|h| h == host)
            && let Some(queued) = self.pending_cold_favicons.remove(pos)
        {
            self.pending_cold_favicons.push_back(queued);
        }
        true
    }

    /// Queue a cold-lane favicon network request at the back, evicting oldest off-screen hosts
    /// before visible hosts past `cap`.
    fn push_pending_cold_favicon_with_cap(&mut self, host: String, cap: usize) {
        if self.bump_pending_cold_favicon(&host) {
            return;
        }
        while self.pending_cold_favicons.len() >= cap {
            let evict_pos = if !self.visible_favicon_hosts.is_empty() {
                self.pending_cold_favicons
                    .iter()
                    .position(|queued| !self.visible_favicon_hosts.contains(queued))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.pending_cold_favicons.remove(pos),
                None => self.pending_cold_favicons.pop_front(),
            };
            if let Some(old) = removed {
                self.pending_cold_favicon_keys.remove(&old);
            } else {
                break;
            }
        }
        self.pending_cold_favicon_keys.insert(host.clone());
        self.pending_cold_favicons.push_back(host);
    }

    fn push_pending_cold_favicon(&mut self, host: String) {
        self.push_pending_cold_favicon_with_cap(host, MAX_PENDING_QUEUE);
    }

    /// Take the newest queued cold-lane favicon request, preferring currently visible hosts first.
    fn pop_pending_cold_favicon(&mut self) -> Option<String> {
        let host = if !self.visible_favicon_hosts.is_empty()
            && let Some(pos) = self
                .pending_cold_favicons
                .iter()
                .rposition(|h| self.visible_favicon_hosts.contains(h))
        {
            self.pending_cold_favicons.remove(pos)?
        } else {
            self.pending_cold_favicons.pop_back()?
        };
        self.pending_cold_favicon_keys.remove(&host);
        Some(host)
    }

    fn push_ready_pdf_with_cap(&mut self, key: PdfThumbKey, image: WeightedImage, cap: usize) {
        if !self.ready_pdf_keys.insert(key.clone()) {
            if let Some(slot) = self.ready_pdf.iter_mut().find(|(k, _)| k == &key) {
                slot.1 = image;
            }
            return;
        }
        while self.ready_pdf.len() >= cap {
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

    fn push_ready_pdf(&mut self, key: PdfThumbKey, image: WeightedImage) {
        self.push_ready_pdf_with_cap(key, image, MAX_READY_QUEUE);
    }

    /// Pop the newest staged PDF thumbnail that is currently visible on screen. Never pops
    /// off-screen items (used during slow reading scroll).
    fn pop_ready_visible_pdf_only(&mut self) -> Option<(PdfThumbKey, WeightedImage)> {
        if self.visible_att_keys.is_empty() {
            return None;
        }
        let pos = self
            .ready_pdf
            .iter()
            .rposition(|(k, _)| self.visible_att_keys.contains(&k.0))?;
        let (key, image) = self.ready_pdf.remove(pos)?;
        self.ready_pdf_keys.remove(&key);
        Some((key, image))
    }

    /// Pop the next staged PDF thumbnail for GPU promotion: visible keys first, then newest
    /// off-screen entries (trimming stale off-screen backlog past half the cap).
    fn pop_ready_pdf(&mut self) -> Option<(PdfThumbKey, WeightedImage)> {
        if let Some(vis) = self.pop_ready_visible_pdf_only() {
            return Some(vis);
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

    fn push_ready_favicon_with_cap(&mut self, host: String, image: WeightedImage, cap: usize) {
        if !self.ready_favicon_keys.insert(host.clone()) {
            if let Some(slot) = self.ready_favicons.iter_mut().find(|(h, _)| h == &host) {
                slot.1 = image;
            }
            return;
        }
        while self.ready_favicons.len() >= cap {
            let evict_pos = if !self.visible_favicon_hosts.is_empty() {
                self.ready_favicons
                    .iter()
                    .position(|(h, _)| !self.visible_favicon_hosts.contains(h))
            } else {
                None
            };
            let removed = match evict_pos {
                Some(pos) => self.ready_favicons.remove(pos),
                None => self.ready_favicons.pop_front(),
            };
            if let Some((old_host, _)) = removed {
                self.ready_favicon_keys.remove(&old_host);
            } else {
                break;
            }
        }
        self.ready_favicons.push_back((host, image));
    }

    fn push_ready_favicon(&mut self, host: String, image: WeightedImage) {
        self.push_ready_favicon_with_cap(host, image, MAX_READY_QUEUE);
    }

    /// Pop the newest staged site favicon that is currently visible on screen. Never pops
    /// off-screen items (used during slow reading scroll and visible-first settled promotion).
    fn pop_ready_visible_favicon_only(&mut self) -> Option<(String, WeightedImage)> {
        if self.visible_favicon_hosts.is_empty() {
            return None;
        }
        let pos = self
            .ready_favicons
            .iter()
            .rposition(|(h, _)| self.visible_favicon_hosts.contains(h))?;
        let (host, image) = self.ready_favicons.remove(pos)?;
        self.ready_favicon_keys.remove(&host);
        Some((host, image))
    }

    /// Pop the next staged site favicon for GPU promotion: visible hosts first, then newest
    /// off-screen entries (trimming stale off-screen backlog past half the cap).
    fn pop_ready_favicon(&mut self) -> Option<(String, WeightedImage)> {
        if let Some(vis) = self.pop_ready_visible_favicon_only() {
            return Some(vis);
        }
        if !self.visible_favicon_hosts.is_empty() {
            while self.ready_favicons.len() > MAX_READY_QUEUE / 2
                && let Some((stale_host, _)) = self.ready_favicons.pop_front()
            {
                self.ready_favicon_keys.remove(&stale_host);
            }
        }
        let (host, image) = self.ready_favicons.pop_back()?;
        self.ready_favicon_keys.remove(&host);
        Some((host, image))
    }

    fn clear_pending(&mut self) {
        self.pending_fast_pdf.clear();
        self.pending_fast_keys.clear();
        self.pending_cold_pdf.clear();
        self.pending_cold_keys.clear();
        self.pending_fast_favicons.clear();
        self.pending_fast_favicon_keys.clear();
        self.pending_cold_favicons.clear();
        self.pending_cold_favicon_keys.clear();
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
    /// The base folder of linked files that the paths and failures kept here belong to.
    linked_base_dir: Option<String>,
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
            linked_base_dir: None,
            #[cfg(not(target_arch = "wasm32"))]
            inner: Arc::new(Mutex::new(CardThumbsInner::new())),
        }
    }

    /// Starts again when linked files are in another folder than before.
    pub(crate) fn follow_linked_base_dir(&mut self, base_dir: Option<&str>) {
        if self.linked_base_dir.as_deref() != base_dir {
            self.linked_base_dir = base_dir.map(str::to_owned);
            self.clear();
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
                guard.visible_favicon_hosts.clear();
                guard.last_scroll_interval_ms = None;
                guard.last_velocity_sample_at = None;
                guard.scroll_velocity_px_s = 0.0;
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

    /// Update the set of currently visible site favicon hosts so both background decoding/fetching
    /// and UI-thread promotion prioritize cards on screen.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_visible_favicon_hosts<S: AsRef<str>>(
        &self,
        hosts: impl IntoIterator<Item = S>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = hosts;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Ok(mut guard) = self.inner.lock() {
                guard.visible_favicon_hosts.clear();
                for host in hosts {
                    let trimmed = host.as_ref().trim();
                    if !trimmed.is_empty() {
                        if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
                            guard.visible_favicon_hosts.insert(trimmed.to_owned());
                        } else {
                            guard
                                .visible_favicon_hosts
                                .insert(trimmed.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
    }

    /// Record active scroll motion (without pixel delta) so worker repaints defer until scrolling
    /// settles past the adaptive idle gate.
    pub(crate) fn note_scroll_activity(&self, cx: &mut Context<ItemsPaneView>) {
        self.note_scroll_activity_with_delta(0.0, cx);
    }

    /// Record active scroll motion with an estimated vertical pixel delta `delta_px` so the
    /// velocity-aware scroll gate can distinguish slow reading scrolls from fast flicks.
    pub(crate) fn note_scroll_activity_with_delta(
        &self,
        delta_px: f32,
        cx: &mut Context<ItemsPaneView>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (delta_px, cx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let should_schedule = self
                .inner
                .lock()
                .is_ok_and(|mut guard| guard.record_scroll_at(Instant::now(), delta_px));
            if should_schedule {
                spawn_scroll_settle_wake_ctx(Arc::clone(&self.inner), cx);
            }
        }
    }

    /// Promote staged thumbnails/favicons at timestamp `now`, respecting the velocity-aware scroll
    /// gate:
    /// - Fast flick (`velocity >= 1400 px/s` while scrolling): promotes `0` items.
    /// - Slow reading scroll (`velocity < 1400 px/s` while scrolling): piggybacks up to `2`
    ///   visible-only PDF thumbnails/favicons onto the frame GPUI is already painting (never
    ///   off-screen, never scheduling extra animation frames).
    /// - Settled/idle: drains up to `idle_max_uploads` (6) items (visible PDFs & visible favicons
    ///   first, then off-screen PDFs & off-screen favicons), stopping early if the per-frame time
    ///   budget is reached.
    #[cfg(not(target_arch = "wasm32"))]
    fn promote_ready_batch_at(
        &self,
        now: Instant,
        idle_max_uploads: usize,
        budget: Duration,
    ) -> (usize, bool) {
        let started = Instant::now();
        let (scrolling, slow_scroll) = {
            let Ok(guard) = self.inner.lock() else {
                return (0, false);
            };
            let scrolling = guard.is_scrolling_at(now);
            let slow_scroll =
                scrolling && guard.scroll_velocity_px_s < FLICK_VELOCITY_PX_PER_SEC;
            (scrolling, slow_scroll)
        };
        if scrolling && !slow_scroll {
            return (0, false);
        }
        let limit = if slow_scroll {
            idle_max_uploads.min(MAX_SLOW_SCROLL_UPLOADS_PER_FRAME)
        } else {
            idle_max_uploads
        };

        let mut promoted = 0usize;
        let mut has_more = false;
        while promoted < limit {
            if promoted > 0 && started.elapsed() >= budget {
                return (promoted, !slow_scroll && has_more);
            }
            let (pdf_entry, fav_entry, remaining_after) = {
                let Ok(mut guard) = self.inner.lock() else {
                    return (promoted, false);
                };
                if slow_scroll {
                    if guard.is_scrolling_at(now)
                        && guard.scroll_velocity_px_s >= FLICK_VELOCITY_PX_PER_SEC
                    {
                        return (promoted, false);
                    }
                    let pdf = guard.pop_ready_visible_pdf_only();
                    let fav = if pdf.is_none() {
                        guard.pop_ready_visible_favicon_only()
                    } else {
                        None
                    };
                    (pdf, fav, false)
                } else {
                    if guard.is_scrolling_at(now) {
                        return (promoted, false);
                    }
                    let (pdf, fav) = if let Some(vis_pdf) = guard.pop_ready_visible_pdf_only() {
                        (Some(vis_pdf), None)
                    } else if let Some(vis_fav) = guard.pop_ready_visible_favicon_only() {
                        (None, Some(vis_fav))
                    } else if let Some(off_pdf) = guard.pop_ready_pdf() {
                        (Some(off_pdf), None)
                    } else {
                        (None, guard.pop_ready_favicon())
                    };
                    let more = !guard.ready_pdf.is_empty() || !guard.ready_favicons.is_empty();
                    (pdf, fav, more)
                }
            };
            has_more = remaining_after;
            if let Some((key, img)) = pdf_entry {
                self.pdf_cache.insert(key, img);
                promoted += 1;
            } else if let Some((host, img)) = fav_entry {
                self.favicon_cache.insert(host, img);
                promoted += 1;
            } else {
                return (promoted, false);
            }
            if !slow_scroll && !has_more {
                return (promoted, false);
            }
        }
        (promoted, !slow_scroll && has_more)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn promote_ready_batch_with_budget(&self, max_uploads: usize, budget: Duration) -> bool {
        self.promote_ready_batch_at(Instant::now(), max_uploads, budget)
            .1
    }

    /// Promote newly completed thumbnails/favicons using the velocity-aware scroll gate (0 during
    /// fast flicks, up to 2 visible-only during slow reading scrolls, up to 6 per 1.5 ms frame
    /// once scrolling settles).
    pub(crate) fn promote_ready_images(&self, window: &mut Window) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = window;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.promote_ready_batch_with_budget(
                MAX_IDLE_GPU_UPLOADS_PER_FRAME,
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
        self.request_pdf_thumb_with_hint(att_key, None, tile_w, tile_h, state, cx);
    }

    pub(crate) fn request_pdf_thumb_with_hint(
        &mut self,
        att_key: &str,
        raw_path_hint: Option<&str>,
        tile_w: f32,
        tile_h: f32,
        state: &Entity<AppState>,
        cx: &mut Context<ItemsPaneView>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (att_key, raw_path_hint, tile_w, tile_h, state, cx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let w_px = quantize_thumb_w(tile_w);
            // Zero-Mutex UI-thread hot path: already-rendered thumbnails return immediately.
            if self.pdf_cache.contains_key(&PdfThumbLookup(att_key, w_px)) {
                return;
            }
            let cache_key = (att_key.to_owned(), w_px);

            // Cards on screen ask every frame: a failed, running, staged, cold-queued, or
            // fast-queued request returns immediately without reading AppState.
            {
                let Ok(mut guard) = self.inner.lock() else {
                    return;
                };
                if guard.pdf_failed.contains(&cache_key)
                    || guard.pdf_active.contains(&cache_key)
                    || guard.ready_pdf_keys.contains(&cache_key)
                    || guard.bump_pending_cold_pdf(&cache_key)
                    || guard.bump_pending_fast_pdf(&cache_key)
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
                guard.push_pending_fast_pdf(FastPdfJob {
                    key: cache_key,
                    path,
                    raw_path_hint: raw_path_hint.map(str::to_owned),
                    db_path,
                    attachments_base_dir,
                    tile_h,
                });
                if guard.fast_in_flight < MAX_FAST_IN_FLIGHT {
                    guard.fast_in_flight += 1;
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
                            let Some((epoch, job)) = pop_next_fast_pdf_job(&inner, &pdf_cache)
                            else {
                                break;
                            };
                            let key = job.key.clone();
                            let db_path = job.db_path.clone();
                            let probed = cx
                                .background_executor()
                                .spawn_with_priority(Priority::Low, async move {
                                    probe_fast_pdf_cache(&job)
                                })
                                .await;
                            match finish_fast_pdf_job(
                                &inner,
                                &att_path_cache,
                                epoch,
                                db_path,
                                key,
                                probed,
                            ) {
                                FastFinishAction::Staged => {
                                    if !notify_view(&inner, &this, cx) {
                                        release_fast_pdf_worker(&inner);
                                        break;
                                    }
                                }
                                FastFinishAction::SpawnCold => {
                                    if this.upgrade().is_none() {
                                        release_cold_pdf_worker(&inner);
                                        release_fast_pdf_worker(&inner);
                                        break;
                                    }
                                    spawn_cold_pdf_worker(
                                        Arc::clone(&inner),
                                        Arc::clone(&pdf_cache),
                                        this.clone(),
                                        cx,
                                    );
                                }
                                FastFinishAction::Done => {
                                    if this.upgrade().is_none() {
                                        release_fast_pdf_worker(&inner);
                                        break;
                                    }
                                }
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
            // Zero-Mutex, zero-allocation UI-thread hot path for already-decoded favicons.
            let trimmed = host.trim();
            let host_norm = if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
                if !is_fetchable_host(trimmed) || self.favicon_cache.contains_key(trimmed) {
                    return;
                }
                trimmed.to_owned()
            } else {
                let lower = trimmed.to_ascii_lowercase();
                if !is_fetchable_host(&lower) || self.favicon_cache.contains_key(lower.as_str()) {
                    return;
                }
                lower
            };

            let (spawn_fast, spawn_cold, schedule_settle_wake) = {
                let Ok(mut guard) = self.inner.lock() else {
                    return;
                };
                if guard.favicon_failed.contains(&host_norm)
                    || guard.favicon_active.contains(&host_norm)
                    || guard.ready_favicon_keys.contains(&host_norm)
                {
                    return;
                }
                if guard.bump_pending_cold_favicon(&host_norm) {
                    if guard.is_scrolling() {
                        let schedule = guard.mark_deferred_after_scroll();
                        (false, false, schedule)
                    } else if guard.cold_favicon_in_flight < MAX_FAVICON_IN_FLIGHT {
                        guard.cold_favicon_in_flight += 1;
                        (false, true, false)
                    } else {
                        (false, false, false)
                    }
                } else {
                    // Fast disk-cache lane is NEVER deferred or cleared during scroll.
                    if !guard.bump_pending_fast_favicon(&host_norm) {
                        guard.push_pending_fast_favicon(host_norm);
                    }
                    let spawn = if guard.fast_favicon_in_flight < MAX_FAST_FAVICON_IN_FLIGHT {
                        guard.fast_favicon_in_flight += 1;
                        true
                    } else {
                        false
                    };
                    (spawn, false, false)
                }
            };

            if schedule_settle_wake {
                spawn_scroll_settle_wake_ctx(Arc::clone(&self.inner), cx);
            }
            if spawn_cold {
                spawn_cold_favicon_worker_ctx(
                    Arc::clone(&self.inner),
                    Arc::clone(&self.favicon_cache),
                    cx,
                );
            }
            if spawn_fast {
                let inner = Arc::clone(&self.inner);
                let favicon_cache = Arc::clone(&self.favicon_cache);
                cx.spawn(
                    async move |this: WeakEntity<ItemsPaneView>, cx: &mut AsyncApp| {
                        loop {
                            let Some((epoch, host_job)) =
                                pop_next_fast_favicon_job(&inner, &favicon_cache)
                            else {
                                break;
                            };
                            let key = host_job.clone();
                            let probed = cx
                                .background_executor()
                                .spawn_with_priority(Priority::Low, async move {
                                    probe_fast_favicon_cache(&host_job)
                                })
                                .await;
                            match finish_fast_favicon_job(&inner, epoch, key, probed) {
                                FastFaviconFinishAction::Staged { upgrade_znt2 } => {
                                    if !notify_view(&inner, &this, cx) {
                                        release_fast_favicon_worker(&inner);
                                        break;
                                    }
                                    // Upgrade legacy PNG disk cache to raw BGRA8 ZNT2 AFTER
                                    // staging and notifying the view so disk writes never delay
                                    // first paint.
                                    if let Some((img, znt2_path)) = upgrade_znt2 {
                                        cx.background_executor()
                                            .spawn_with_priority(Priority::Low, async move {
                                                save_render_image_znt2(&img, &znt2_path);
                                            })
                                            .await;
                                    }
                                }
                                FastFaviconFinishAction::SpawnCold => {
                                    if this.upgrade().is_none() {
                                        release_cold_favicon_worker(&inner);
                                        release_fast_favicon_worker(&inner);
                                        break;
                                    }
                                    spawn_cold_favicon_worker_async(
                                        Arc::clone(&inner),
                                        Arc::clone(&favicon_cache),
                                        this.clone(),
                                        cx,
                                    );
                                }
                                FastFaviconFinishAction::DeferredForScroll {
                                    schedule_settle_wake,
                                } => {
                                    if this.upgrade().is_none() {
                                        release_fast_favicon_worker(&inner);
                                        break;
                                    }
                                    if schedule_settle_wake {
                                        spawn_scroll_settle_wake_async(
                                            Arc::clone(&inner),
                                            this.clone(),
                                            cx,
                                        );
                                    }
                                }
                                FastFaviconFinishAction::Done => {
                                    if this.upgrade().is_none() {
                                        release_fast_favicon_worker(&inner);
                                        break;
                                    }
                                }
                            }
                        }
                    },
                )
                .detach();
            }
        }
    }

    /// Lock-free check whether a decoded site favicon for `host` is already in cache.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "directional favicon prefetch is native-only")
    )]
    pub(crate) fn has_cached_site_favicon(&self, host: &str) -> bool {
        let trimmed = host.trim();
        if trimmed.bytes().all(|b| !b.is_ascii_uppercase()) {
            return self.favicon_cache.contains_key(trimmed);
        }
        let key = trimmed.to_ascii_lowercase();
        self.favicon_cache.contains_key(key.as_str())
    }

    /// Lock-free check whether the exact quantized width bucket for `tile_w` is already in cache.
    pub(crate) fn has_exact_pdf_thumb(&self, att_key: &str, tile_w: f32) -> bool {
        let lookup = PdfThumbLookup(att_key, quantize_thumb_w(tile_w));
        self.pdf_cache.contains_key(&lookup)
    }

    /// Lock-free lookup of a cached PDF thumbnail. Checks exact `tile_w` bucket first, then
    /// probes common Compact/Comfortable density buckets (`88, 80, 96`) so toggling density shows
    /// the cached page immediately while the new resolution bucket renders.
    pub(crate) fn cached_pdf_thumb(&self, att_key: &str, tile_w: f32) -> Option<Arc<RenderImage>> {
        let w_px = quantize_thumb_w(tile_w);
        if let Some(entry) = self.pdf_cache.get(&PdfThumbLookup(att_key, w_px)) {
            return Some(entry.image);
        }
        for fallback_w in FALLBACK_THUMB_WIDTHS {
            if fallback_w != w_px
                && let Some(entry) = self.pdf_cache.get(&PdfThumbLookup(att_key, fallback_w))
            {
                return Some(entry.image);
            }
        }
        None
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
            guard.last_velocity_sample_at = None;
            guard.scroll_velocity_px_s = 0.0;
            guard.settle_wake_scheduled = false;
            std::mem::take(&mut guard.deferred_after_scroll)
                || !guard.ready_pdf.is_empty()
                || !guard.ready_favicons.is_empty()
                || !guard.pending_cold_favicons.is_empty()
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

/// Pop the next queued fast-lane PDF cache-probe job for a low-priority background worker.
/// Fast workers never drop `pending_fast_pdf` or pause mid-scroll, and never block on Cold workers.
#[cfg(not(target_arch = "wasm32"))]
fn pop_next_fast_pdf_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    pdf_cache: &PdfThumbCache,
) -> Option<(u64, FastPdfJob)> {
    let Ok(mut guard) = inner.lock() else {
        return None;
    };
    while let Some(job) = guard.pop_pending_fast_pdf() {
        if pdf_cache.contains_key(&job.key)
            || guard.pdf_failed.contains(&job.key)
            || guard.pdf_active.contains(&job.key)
            || guard.ready_pdf_keys.contains(&job.key)
            || guard.pending_cold_keys.contains(&job.key)
        {
            continue;
        }
        guard.pdf_active.insert(job.key.clone());
        return Some((guard.generation, job));
    }
    guard.fast_in_flight = guard.fast_in_flight.saturating_sub(1);
    None
}

/// Complete a fast-lane PDF cache probe: stage cache hits directly into `ready_pdf`, or hand
/// cache misses off to the Cold rasterization lane without blocking Fast workers.
#[cfg(not(target_arch = "wasm32"))]
fn finish_fast_pdf_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    att_path_cache: &AttPathCache,
    epoch: u64,
    db_path: String,
    key: PdfThumbKey,
    result: FastPdfProbeResult,
) -> FastFinishAction {
    if let Some(resolved_path) = result.resolved_path {
        att_path_cache.insert((db_path, key.0.clone()), resolved_path);
    }
    let Ok(mut guard) = inner.lock() else {
        return FastFinishAction::Done;
    };
    if guard.generation != epoch {
        return FastFinishAction::Done;
    }
    guard.pdf_active.remove(&key);
    match result.outcome {
        FastPdfProbeOutcome::Hit(img) => {
            guard.push_ready_pdf(key, WeightedImage::new(img));
            FastFinishAction::Staged
        }
        FastPdfProbeOutcome::Miss(cold_job) => {
            guard.push_pending_cold_pdf(cold_job);
            if guard.cold_in_flight < MAX_COLD_IN_FLIGHT {
                guard.cold_in_flight += 1;
                FastFinishAction::SpawnCold
            } else {
                FastFinishAction::Done
            }
        }
        FastPdfProbeOutcome::Failed => {
            record_failed(&mut guard.pdf_failed, key);
            FastFinishAction::Done
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn release_fast_pdf_worker(inner: &Arc<Mutex<CardThumbsInner>>) {
    if let Ok(mut guard) = inner.lock() {
        guard.fast_in_flight = guard.fast_in_flight.saturating_sub(1);
    }
}

/// Pop the next queued cold-lane PDF rasterization job for a low-priority background worker.
#[cfg(not(target_arch = "wasm32"))]
fn pop_next_cold_pdf_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    pdf_cache: &PdfThumbCache,
) -> Option<(u64, ColdPdfJob)> {
    let Ok(mut guard) = inner.lock() else {
        return None;
    };
    while let Some(job) = guard.pop_pending_cold_pdf() {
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
    guard.cold_in_flight = guard.cold_in_flight.saturating_sub(1);
    None
}

/// Stage a finished cold-lane rasterized PDF thumbnail for frame-paced cache insertion.
/// Returns `true` when an image was staged and warrants a coalesced UI repaint.
#[cfg(not(target_arch = "wasm32"))]
fn finish_cold_pdf_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    epoch: u64,
    key: PdfThumbKey,
    result: Option<Arc<RenderImage>>,
) -> bool {
    let Ok(mut guard) = inner.lock() else {
        return false;
    };
    if guard.generation == epoch {
        guard.pdf_active.remove(&key);
        match result {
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
fn release_cold_pdf_worker(inner: &Arc<Mutex<CardThumbsInner>>) {
    if let Ok(mut guard) = inner.lock() {
        guard.cold_in_flight = guard.cold_in_flight.saturating_sub(1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_cold_pdf_worker(
    inner: Arc<Mutex<CardThumbsInner>>,
    pdf_cache: Arc<PdfThumbCache>,
    this: WeakEntity<ItemsPaneView>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            let Some((epoch, job)) = pop_next_cold_pdf_job(&inner, &pdf_cache) else {
                break;
            };
            let key = job.key.clone();
            let cache_path = job.cache_path.clone();
            let rendered = cx
                .background_executor()
                .spawn_with_priority(Priority::Low, async move {
                    rasterize_cold_pdf_job(&job)
                })
                .await;
            let staged = finish_cold_pdf_job(&inner, epoch, key, rendered.clone());
            if staged {
                if !notify_view(&inner, &this, cx) {
                    release_cold_pdf_worker(&inner);
                    break;
                }
                // Write the ZNT2 disk cache AFTER staging and notifying the view so disk write
                // latency never delays first paint.
                if let (Some(img), Some(cache_path)) = (rendered, cache_path) {
                    cx.background_executor()
                        .spawn_with_priority(Priority::Low, async move {
                            save_render_image_znt2(&img, &cache_path);
                        })
                        .await;
                }
            } else if this.upgrade().is_none() {
                release_cold_pdf_worker(&inner);
                break;
            }
        }
    })
    .detach();
}

/// Pop the next queued fast-lane favicon disk-cache probe job.
/// Fast favicon workers never drop `pending_fast_favicons` or pause mid-scroll, and never block
/// on cold HTTP fetches.
#[cfg(not(target_arch = "wasm32"))]
fn pop_next_fast_favicon_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    favicon_cache: &FaviconCache,
) -> Option<(u64, String)> {
    let Ok(mut guard) = inner.lock() else {
        return None;
    };
    while let Some(host) = guard.pop_pending_fast_favicon() {
        if favicon_cache.contains_key(host.as_str())
            || guard.favicon_failed.contains(&host)
            || guard.favicon_active.contains(&host)
            || guard.ready_favicon_keys.contains(&host)
            || guard.pending_cold_favicon_keys.contains(&host)
        {
            continue;
        }
        guard.favicon_active.insert(host.clone());
        return Some((guard.generation, host));
    }
    guard.fast_favicon_in_flight = guard.fast_favicon_in_flight.saturating_sub(1);
    None
}

/// Complete a fast-lane favicon disk probe: stage hits directly into `ready_favicons`, or hand
/// disk misses off to the Cold network fetch lane without blocking Fast workers.
#[cfg(not(target_arch = "wasm32"))]
fn finish_fast_favicon_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    epoch: u64,
    host: String,
    outcome: FastFaviconProbeOutcome,
) -> FastFaviconFinishAction {
    let Ok(mut guard) = inner.lock() else {
        return FastFaviconFinishAction::Done;
    };
    if guard.generation != epoch {
        return FastFaviconFinishAction::Done;
    }
    guard.favicon_active.remove(&host);
    match outcome {
        FastFaviconProbeOutcome::HitZnt2(img) => {
            guard.push_ready_favicon(host, WeightedImage::new(img));
            FastFaviconFinishAction::Staged { upgrade_znt2: None }
        }
        FastFaviconProbeOutcome::HitPngUpgrade { image, znt2_path } => {
            guard.push_ready_favicon(host, WeightedImage::new(image.clone()));
            FastFaviconFinishAction::Staged {
                upgrade_znt2: Some((image, znt2_path)),
            }
        }
        FastFaviconProbeOutcome::Miss => {
            guard.push_pending_cold_favicon(host);
            if guard.is_scrolling() {
                let schedule_settle_wake = guard.mark_deferred_after_scroll();
                FastFaviconFinishAction::DeferredForScroll {
                    schedule_settle_wake,
                }
            } else if guard.cold_favicon_in_flight < MAX_FAVICON_IN_FLIGHT {
                guard.cold_favicon_in_flight += 1;
                FastFaviconFinishAction::SpawnCold
            } else {
                FastFaviconFinishAction::Done
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn release_fast_favicon_worker(inner: &Arc<Mutex<CardThumbsInner>>) {
    if let Ok(mut guard) = inner.lock() {
        guard.fast_favicon_in_flight = guard.fast_favicon_in_flight.saturating_sub(1);
    }
}

/// Pop the next queued cold-lane favicon network fetch job. Pauses starting new 3s HTTP requests
/// while actively scrolling WITHOUT wiping `pending_cold_favicons`, so queued hosts resume as
/// soon as scrolling settles.
#[cfg(not(target_arch = "wasm32"))]
fn pop_next_cold_favicon_job(
    inner: &Arc<Mutex<CardThumbsInner>>,
    favicon_cache: &FaviconCache,
) -> NextJob<String> {
    let Ok(mut guard) = inner.lock() else {
        return NextJob::Empty;
    };
    if guard.is_scrolling() {
        let schedule_settle_wake = guard.mark_deferred_after_scroll();
        guard.cold_favicon_in_flight = guard.cold_favicon_in_flight.saturating_sub(1);
        return NextJob::PausedForScroll {
            schedule_settle_wake,
        };
    }
    while let Some(host) = guard.pop_pending_cold_favicon() {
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
    guard.cold_favicon_in_flight = guard.cold_favicon_in_flight.saturating_sub(1);
    NextJob::Empty
}

/// Stage a finished cold-lane network favicon for frame-paced cache insertion. Returns `true`
/// when an image was staged and warrants a coalesced UI repaint.
#[cfg(not(target_arch = "wasm32"))]
fn finish_cold_favicon_job(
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
fn release_cold_favicon_worker(inner: &Arc<Mutex<CardThumbsInner>>) {
    if let Ok(mut guard) = inner.lock() {
        guard.cold_favicon_in_flight = guard.cold_favicon_in_flight.saturating_sub(1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn run_cold_favicon_worker(
    inner: Arc<Mutex<CardThumbsInner>>,
    favicon_cache: Arc<FaviconCache>,
    this: WeakEntity<ItemsPaneView>,
    cx: &mut AsyncApp,
) {
    loop {
        let (epoch, host_job) = match pop_next_cold_favicon_job(&inner, &favicon_cache) {
            NextJob::Run(epoch, host_job) => (epoch, host_job),
            NextJob::PausedForScroll {
                schedule_settle_wake,
            } => {
                if schedule_settle_wake {
                    spawn_scroll_settle_wake_async(Arc::clone(&inner), this.clone(), cx);
                }
                break;
            }
            NextJob::Empty => break,
        };
        let key = host_job.clone();
        let fetched = cx
            .background_executor()
            .spawn_with_priority(Priority::Low, async move {
                fetch_cold_favicon_network(&host_job)
            })
            .await;
        let (img_opt, png_bytes_opt) = match fetched {
            Some((img, png_bytes)) => (Some(img), Some(png_bytes)),
            None => (None, None),
        };
        let staged = finish_cold_favicon_job(&inner, epoch, key.clone(), img_opt.clone());
        if staged {
            if !notify_view(&inner, &this, cx) {
                release_cold_favicon_worker(&inner);
                break;
            }
            // Write PNG + ZNT2 disk caches AFTER staging and notifying the view so disk write
            // latency never delays first paint.
            if let (Some(img), Some(png_bytes)) = (img_opt, png_bytes_opt) {
                let png_path = favicon_cache_path(&key);
                let znt2_path = favicon_znt2_cache_path(&key);
                cx.background_executor()
                    .spawn_with_priority(Priority::Low, async move {
                        save_bytes_atomic(&png_path, &png_bytes);
                        save_render_image_znt2(&img, &znt2_path);
                    })
                    .await;
            }
        } else if this.upgrade().is_none() {
            release_cold_favicon_worker(&inner);
            break;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_cold_favicon_worker_ctx(
    inner: Arc<Mutex<CardThumbsInner>>,
    favicon_cache: Arc<FaviconCache>,
    cx: &mut Context<ItemsPaneView>,
) {
    cx.spawn(
        async move |this: WeakEntity<ItemsPaneView>, cx: &mut AsyncApp| {
            run_cold_favicon_worker(inner, favicon_cache, this, cx).await;
        },
    )
    .detach();
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_cold_favicon_worker_async(
    inner: Arc<Mutex<CardThumbsInner>>,
    favicon_cache: Arc<FaviconCache>,
    this: WeakEntity<ItemsPaneView>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        run_cold_favicon_worker(inner, favicon_cache, this, cx).await;
    })
    .detach();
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
    zn_ui_theme::platform::zinc_cache_dir()
}

#[cfg(not(target_arch = "wasm32"))]
fn pdf_thumb_cache_path(db_path: &str, att_key: &str, mtime_secs: u64, w_px: u32) -> PathBuf {
    let safe_key = sanitize_cache_token(att_key);
    cache_root_dir(Some(db_path))
        .join("zinc-card-thumbs-v2")
        .join(format!("{safe_key}-{mtime_secs}-{w_px}.znt2"))
}

#[cfg(not(target_arch = "wasm32"))]
fn favicon_cache_path(host: &str) -> PathBuf {
    let safe_host = sanitize_cache_token(host);
    cache_root_dir(None)
        .join("site-favicons-v1")
        .join(format!("{safe_host}.png"))
}

#[cfg(not(target_arch = "wasm32"))]
fn favicon_znt2_cache_path(host: &str) -> PathBuf {
    let safe_host = sanitize_cache_token(host);
    cache_root_dir(None)
        .join("site-favicons-v2")
        .join(format!("{safe_host}.znt2"))
}

/// Scalar RGBA8 <-> BGRA8 swizzle preserving alpha and leaving any trailing `< 4` bytes untouched.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn swizzle_rgba_bgra_scalar(buf: &mut [u8]) {
    for pixel in buf.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

/// AVX2 alpha-preserving RGBA8 <-> BGRA8 swizzle (8 pixels / 32 bytes per iteration).
#[cfg(all(any(not(target_arch = "wasm32"), test), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn swizzle_rgba_bgra_avx2(buf: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_storeu_si256,
    };
    let chunks = buf.len() / 32;
    let ptr = buf.as_mut_ptr();
    // SAFETY: Caller verified AVX2 via `is_x86_feature_detected!("avx2")`. Every iteration has
    // `i < buf.len() / 32`, so `ptr.add(i * 32)` addresses 32 valid mutable bytes within `buf`
    // for unaligned `_mm256_loadu_si256` / `_mm256_storeu_si256`.
    unsafe {
        // Permute each 4-byte pixel within both 128-bit lanes: (R, G, B, A) <-> (B, G, R, A).
        let mask = _mm256_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        );
        for i in 0..chunks {
            let p = ptr.add(i * 32).cast::<__m256i>();
            let v = _mm256_loadu_si256(p);
            let s = _mm256_shuffle_epi8(v, mask);
            _mm256_storeu_si256(p, s);
        }
    }
    swizzle_rgba_bgra_scalar(&mut buf[chunks * 32..]);
}

/// AArch64 NEON alpha-preserving RGBA8 <-> BGRA8 swizzle (8 pixels / 32 bytes per iteration).
#[cfg(all(any(not(target_arch = "wasm32"), test), target_arch = "aarch64"))]
fn swizzle_rgba_bgra_neon(buf: &mut [u8]) {
    use std::arch::aarch64::{uint8x8x4_t, vld4_u8, vst4_u8};
    let chunks = buf.len() / 32;
    let ptr = buf.as_mut_ptr();
    // SAFETY: NEON (`vld4_u8` / `vst4_u8`) is mandatory on AArch64. Every iteration has
    // `i < buf.len() / 32`, so `ptr.add(i * 32)` addresses 32 valid mutable bytes within `buf`.
    unsafe {
        for i in 0..chunks {
            let p = ptr.add(i * 32);
            let rgba = vld4_u8(p);
            let bgra = uint8x8x4_t(rgba.2, rgba.1, rgba.0, rgba.3);
            vst4_u8(p, bgra);
        }
    }
    swizzle_rgba_bgra_scalar(&mut buf[chunks * 32..]);
}

/// Alpha-preserving in-place RGBA8 <-> BGRA8 swizzle using AVX2 on x86_64, NEON on aarch64,
/// and scalar fallback elsewhere. Trailing `< 4` bytes are left untouched.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn swizzle_rgba_bgra_in_place(buf: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: `is_x86_feature_detected!("avx2")` confirmed AVX2 support on this CPU.
            unsafe {
                swizzle_rgba_bgra_avx2(buf);
            }
            return;
        }
        swizzle_rgba_bgra_scalar(buf);
    }
    #[cfg(target_arch = "aarch64")]
    {
        swizzle_rgba_bgra_neon(buf);
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        swizzle_rgba_bgra_scalar(buf);
    }
}

/// Encode a 16-byte little-endian `ZNT2` header: `magic[4]`, `w: u32`, `h: u32`, `payload_len: u32`.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn encode_znt2_header(w: u32, h: u32, payload_len: u32) -> [u8; ZNT2_HEADER_LEN] {
    let mut header = [0u8; ZNT2_HEADER_LEN];
    header[0..4].copy_from_slice(&ZNT2_MAGIC);
    header[4..8].copy_from_slice(&w.to_le_bytes());
    header[8..12].copy_from_slice(&h.to_le_bytes());
    header[12..16].copy_from_slice(&payload_len.to_le_bytes());
    header
}

/// Validate a 16-byte `ZNT2` header against `total_file_len`, rejecting invalid magic,
/// out-of-range dimensions (`1..=1024`), overflowed byte sizes, and truncated/padded files.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn validate_znt2_header(
    header: &[u8; ZNT2_HEADER_LEN],
    total_file_len: u64,
) -> Option<(u32, u32, usize)> {
    if header[0..4] != ZNT2_MAGIC {
        return None;
    }
    let w = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let h = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let payload_len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    if w == 0 || h == 0 || w > MAX_CACHED_IMAGE_DIM || h > MAX_CACHED_IMAGE_DIM {
        return None;
    }
    let expected_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    if expected_bytes != u64::from(payload_len) {
        return None;
    }
    let expected_total = (ZNT2_HEADER_LEN as u64).checked_add(expected_bytes)?;
    if total_file_len != expected_total {
        return None;
    }
    let len = usize::try_from(payload_len).ok()?;
    Some((w, h, len))
}

/// Load a pre-swizzled raw BGRA8 `ZNT2` thumbnail directly into a GPUI `RenderImage` with zero
/// PNG decompression and zero channel swap.
#[cfg(not(target_arch = "wasm32"))]
fn load_znt2_render_image(path: &Path) -> Option<Arc<RenderImage>> {
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let max_file_len = (ZNT2_HEADER_LEN as u64)
        + u64::from(MAX_CACHED_IMAGE_DIM) * u64::from(MAX_CACHED_IMAGE_DIM) * 4;
    if file_len < ZNT2_HEADER_LEN as u64 || file_len > max_file_len {
        return None;
    }
    let mut header = [0u8; ZNT2_HEADER_LEN];
    file.read_exact(&mut header).ok()?;
    let (w, h, len) = validate_znt2_header(&header, file_len)?;
    let mut buf = Vec::with_capacity(len);
    let read_bytes = file.take(len as u64).read_to_end(&mut buf).ok()?;
    if read_bytes != len || buf.len() != len {
        return None;
    }
    let bgra = RgbaImage::from_raw(w, h, buf)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(bgra)])))
}

/// Atomically persist a GPUI BGRA8 `RenderImage` as a `ZNT2` binary cache file using a vectored
/// write of the 16-byte header and pixel slice (zero cloning, zero swizzling).
#[cfg(not(target_arch = "wasm32"))]
fn save_render_image_znt2(image: &RenderImage, path: &Path) {
    use std::io::{IoSlice, Write};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let Some(bgra) = image.as_bytes(0) else {
        return;
    };
    let size = image.size(0);
    let (Ok(w), Ok(h)) = (u32::try_from(size.width.0), u32::try_from(size.height.0)) else {
        return;
    };
    if w == 0 || h == 0 || w > MAX_CACHED_IMAGE_DIM || h > MAX_CACHED_IMAGE_DIM {
        return;
    }
    let expected_len = u64::from(w) * u64::from(h) * 4;
    let Ok(payload_len) = u32::try_from(bgra.len()) else {
        return;
    };
    if u64::from(payload_len) != expected_len {
        return;
    }
    let header = encode_znt2_header(w, h, payload_len);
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
    let tmp_path = path.with_extension(format!("tmp.{seq}.znt2"));
    let write_res: std::io::Result<()> = (|| {
        let mut file = std::fs::File::create(&tmp_path)?;
        let mut header_off = 0usize;
        let mut body_off = 0usize;
        while header_off < header.len() || body_off < bgra.len() {
            let res = if header_off < header.len() {
                let bufs = [
                    IoSlice::new(&header[header_off..]),
                    IoSlice::new(&bgra[body_off..]),
                ];
                file.write_vectored(&bufs)
            } else {
                file.write(&bgra[body_off..])
            };
            match res {
                Ok(0) => {
                    return Err(std::io::Error::from(std::io::ErrorKind::WriteZero));
                }
                Ok(n) => {
                    let h_rem = header.len() - header_off;
                    if n <= h_rem {
                        header_off += n;
                    } else {
                        header_off = header.len();
                        body_off += n - h_rem;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        log::debug!(
            "card_thumbs: failed to write ZNT2 cache {}: {err}",
            tmp_path.display()
        );
        if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
            log::debug!(
                "card_thumbs: failed to clean temp file {}: {rm_err}",
                tmp_path.display()
            );
        }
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
    swizzle_rgba_bgra_in_place(&mut data);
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
fn target_thumb_h(w_px: u32, tile_h: f32) -> u32 {
    if tile_h.is_finite() && tile_h > 1.0 {
        (tile_h * 2.0).clamp(64.0, 240.0).round() as u32
    } else {
        ((w_px as f32) * 1.35).round().max(1.0) as u32
    }
}

/// Fast-lane probe: resolve attachment path (using raw path hint with zero SQLite opens when
/// available), stat mtime, and read the raw BGRA8 `ZNT2` disk cache if present. On cache miss,
/// returns a `ColdPdfJob` for the Cold rasterization lane.
#[cfg(not(target_arch = "wasm32"))]
fn probe_fast_pdf_cache(job: &FastPdfJob) -> FastPdfProbeResult {
    let (att_key, w_px) = &job.key;
    let mut resolved_path: Option<Option<String>> = None;
    let resolved_owned;
    let path = match job.path.as_deref() {
        Some(path) => path,
        None => {
            let found = zn_ui_state::backend::resolve_hinted_attachment_path(
                &job.db_path,
                job.attachments_base_dir.as_deref(),
                att_key,
                job.raw_path_hint.as_deref(),
            );
            resolved_path = Some(found.clone());
            let Some(found_str) = found else {
                return FastPdfProbeResult {
                    resolved_path,
                    outcome: FastPdfProbeOutcome::Failed,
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
            return FastPdfProbeResult {
                resolved_path,
                outcome: FastPdfProbeOutcome::Failed,
            };
        }
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let cache_path = pdf_thumb_cache_path(&job.db_path, att_key, mtime_secs, *w_px);
        if let Some(img) = load_znt2_render_image(&cache_path) {
            return FastPdfProbeResult {
                resolved_path,
                outcome: FastPdfProbeOutcome::Hit(img),
            };
        }
        return FastPdfProbeResult {
            resolved_path,
            outcome: FastPdfProbeOutcome::Miss(ColdPdfJob {
                key: job.key.clone(),
                path: path.to_owned(),
                cache_path: Some(cache_path),
                memory_pdf: None,
                tile_h: job.tile_h,
            }),
        };
    }

    if let Some(raw) = zn_ui_reader::pdf_engine::lookup_memory_pdf(path) {
        return FastPdfProbeResult {
            resolved_path,
            outcome: FastPdfProbeOutcome::Miss(ColdPdfJob {
                key: job.key.clone(),
                path: path.to_owned(),
                cache_path: None,
                memory_pdf: Some(Arc::new(raw)),
                tile_h: job.tile_h,
            }),
        };
    }

    FastPdfProbeResult {
        resolved_path,
        outcome: FastPdfProbeOutcome::Failed,
    }
}

/// Cold-lane rasterization: memory-map on-disk PDFs via `rasterize_first_page_thumb_from_path`
/// (zero heap file read) or rasterize in-memory demo PDFs via `rasterize_first_page_thumb`.
#[cfg(not(target_arch = "wasm32"))]
fn rasterize_cold_pdf_job(job: &ColdPdfJob) -> Option<Arc<RenderImage>> {
    let w_px = job.key.1;
    let target_h = target_thumb_h(w_px, job.tile_h);
    if let Some(bytes) = job.memory_pdf.as_ref() {
        return zn_ui_reader::pdf_engine::rasterize_first_page_thumb(bytes, w_px, target_h);
    }
    if job.cache_path.is_some() {
        return zn_ui_reader::pdf_engine::rasterize_first_page_thumb_from_path(
            Path::new(&job.path),
            w_px,
            target_h,
        );
    }
    let raw = zn_ui_reader::pdf_engine::lookup_memory_pdf(&job.path)?;
    let bytes = Arc::new(raw);
    zn_ui_reader::pdf_engine::rasterize_first_page_thumb(&bytes, w_px, target_h)
}

/// Fast-lane favicon disk-cache probe (zero network I/O): tries pre-swizzled raw BGRA8 `ZNT2`
/// first (~15 µs), then falls back to legacy PNG (`site-favicons-v1`, signaling an async `ZNT2`
/// upgrade write after UI staging).
#[cfg(not(target_arch = "wasm32"))]
fn probe_fast_favicon_cache(host: &str) -> FastFaviconProbeOutcome {
    let znt2_path = favicon_znt2_cache_path(host);
    if let Some(img) = load_znt2_render_image(&znt2_path) {
        return FastFaviconProbeOutcome::HitZnt2(img);
    }
    let png_path = favicon_cache_path(host);
    if let Ok(cached_png) = std::fs::read(&png_path)
        && let Some(img) = decode_png_to_render_image(&cached_png)
    {
        return FastFaviconProbeOutcome::HitPngUpgrade {
            image: img,
            znt2_path,
        };
    }
    FastFaviconProbeOutcome::Miss
}

/// Cold-lane favicon network fetch: queries candidate URLs over HTTPS and returns the decoded
/// `RenderImage` alongside raw PNG bytes so the worker can stage + notify first and persist both
/// PNG and `ZNT2` disk caches afterward.
#[cfg(not(target_arch = "wasm32"))]
fn fetch_cold_favicon_network(host: &str) -> Option<(Arc<RenderImage>, Vec<u8>)> {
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
        let png_bytes = if body.starts_with(PNG_MAGIC) {
            body
        } else if let Some(embedded) = extract_ico_png(&body) {
            embedded.to_vec()
        } else {
            continue;
        };
        if let Some(img) = decode_png_to_render_image(&png_bytes) {
            return Some((img, png_bytes));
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
                mix_hsla(
                    theme.card,
                    if theme.dark { 0.04 } else { 0.55 },
                    rgb(0xFFFFFF).into(),
                )
            };

            div()
                .id(("card-tile-pdf", row_idx))
                .flex()
                .flex_none()
                .flex_col()
                .w(px(tile_w))
                .h(px(tile_h))
                .rounded(px(theme.radius_sm))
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
                        st.open_attachment(&att_key_click, &title_click, &item_key_click, cx);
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
                    .rounded(px(theme.radius_md))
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
                        .rounded(px(theme.radius_md))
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

/// Crisp miniature warm-paper document skeleton shown while a PDF thumbnail loads or on wasm32.
fn render_pdf_skeleton(tile_w: f32, theme: &ThemeTokens) -> AnyElement {
    let inner_w = (tile_w - 10.0).max(16.0);
    let paper_bg = mix_hsla(
        theme.card,
        if theme.dark { 0.04 } else { 0.55 },
        rgb(0xFFFFFF).into(),
    );
    let bar_strong = with_alpha(theme.muted_foreground, 0.18);
    let bar_soft = with_alpha(theme.muted_foreground, 0.12);
    let rule = theme.border_soft;
    let bar_r = theme.radius_sm.min(1.0);
    div()
        .flex()
        .flex_col()
        .justify_between()
        .size_full()
        .bg(paper_bg)
        .p(px(5.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().w_full().h(px(3.)).rounded(px(bar_r)).bg(bar_strong))
                .child(
                    div()
                        .w(px((inner_w * 0.68).max(10.0)))
                        .h(px(3.))
                        .rounded(px(bar_r))
                        .bg(bar_strong),
                )
                .child(div().w_full().h(px(1.)).my(px(1.)).bg(rule))
                .child(div().w_full().h(px(2.)).rounded(px(bar_r)).bg(bar_soft))
                .child(
                    div()
                        .w(px((inner_w * 0.90).max(10.0)))
                        .h(px(2.))
                        .rounded(px(bar_r))
                        .bg(bar_soft),
                )
                .child(
                    div()
                        .w(px((inner_w * 0.74).max(10.0)))
                        .h(px(2.))
                        .rounded(px(bar_r))
                        .bg(bar_soft),
                ),
        )
        .child(
            div().flex().justify_center().child(
                div()
                    .px(px(4.))
                    .py(px(1.))
                    .rounded(px(theme.radius_sm.min(2.0)))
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
        assert!(thumbs.has_cached_site_favicon("nature.com"));
        assert!(thumbs.has_cached_site_favicon("  Nature.COM "));
        assert!(!thumbs.has_cached_site_favicon("unknown.example.org"));
        assert!(thumbs.cached_site_favicon("nature.com").is_some());
        assert!(thumbs.cached_site_favicon("  Nature.COM ").is_some());
        assert!(thumbs.cached_site_favicon("unknown.example.org").is_none());

        thumbs.clear();
        assert!(thumbs.pdf_cache.is_empty());
        assert!(thumbs.favicon_cache.is_empty());
        assert!(thumbs.cached_pdf_thumb("ATT_0", 48.0).is_none());
        assert!(!thumbs.has_cached_site_favicon("nature.com"));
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
            assert_eq!(
                guard.idle_delay(),
                Duration::from_millis(SCROLL_IDLE_DEFAULT_MS)
            );

            // First scroll event uses the default 110 ms idle window.
            guard.push_pending_fast_pdf(fast_pdf_job("PDF_OFFSCREEN"));
            guard.push_pending_fast_pdf(fast_pdf_job("PDF_VISIBLE"));
            guard.push_pending_cold_favicon("stale.example.org".to_owned());
            guard.fast_in_flight = 1;
            guard.cold_favicon_in_flight = 1;
            assert!(!guard.record_scroll_at(start, 60.0));
            assert!(guard.is_scrolling_at(start));
            assert!(guard.is_scrolling_at(
                start + Duration::from_millis(SCROLL_IDLE_DEFAULT_MS - 1)
            ));
            assert!(!guard.is_scrolling_at(
                start + Duration::from_millis(SCROLL_IDLE_DEFAULT_MS)
            ));

            // A 75 ms inter-stroke gap adapts idle delay to clamp(75 * 1.6, 95, 140) = 120 ms.
            let t2 = start + Duration::from_millis(75);
            guard.record_scroll_at(t2, 200.0);
            assert_eq!(guard.idle_delay(), Duration::from_millis(120));
            // Same-tick duplicate (<20 ms) must not drag the cadence down.
            guard.record_scroll_at(t2 + Duration::from_millis(3), 0.0);
            assert_eq!(guard.idle_delay(), Duration::from_millis(120));
            // Slow 200 ms stroke clamps to 140 ms; >600 ms gap resets to default 110 ms.
            let t3 = t2 + Duration::from_millis(200);
            guard.record_scroll_at(t3, 300.0);
            assert_eq!(guard.idle_delay(), Duration::from_millis(140));
            let t4 = t3 + Duration::from_millis(700);
            guard.record_scroll_at(t4, 80.0);
            assert_eq!(
                guard.idle_delay(),
                Duration::from_millis(SCROLL_IDLE_DEFAULT_MS)
            );
            // Re-anchor to now with fast-flick velocity so `is_scrolling()` is true and flick-gated.
            guard.last_scroll_at = Some(Instant::now());
            guard.scroll_velocity_px_s = FLICK_VELOCITY_PX_PER_SEC + 500.0;
            guard.visible_att_keys.insert("PDF_VISIBLE".to_owned());
        }

        // PDF fast workers NEVER pause or drop `pending_fast_pdf` mid-scroll, and prefer visible cards.
        let popped = pop_next_fast_pdf_job(&thumbs.inner, &thumbs.pdf_cache)
            .expect("PDF fast worker must continue popping while scrolling");
        assert_eq!(popped.1.key.0, "PDF_VISIBLE");
        {
            let guard = thumbs.inner.lock().expect("lock thumbs");
            assert_eq!(
                guard.pending_fast_pdf.len(),
                1,
                "remaining PDF jobs stay queued"
            );
            assert_eq!(guard.fast_in_flight, 1);
        }

        // Cold favicon network fetches pause while scrolling WITHOUT wiping `pending_cold_favicons`,
        // and schedule a single settle wake.
        match pop_next_cold_favicon_job(&thumbs.inner, &thumbs.favicon_cache) {
            NextJob::PausedForScroll {
                schedule_settle_wake,
            } => assert!(schedule_settle_wake),
            _ => panic!("expected cold favicon worker to pause while scrolling"),
        }
        {
            let guard = thumbs.inner.lock().expect("lock thumbs");
            assert_eq!(guard.pending_cold_favicons.len(), 1);
            assert!(guard.pending_cold_favicon_keys.contains("stale.example.org"));
            assert!(guard.deferred_after_scroll);
            assert!(guard.settle_wake_scheduled);
            assert_eq!(guard.cold_favicon_in_flight, 0);
            assert_queues_in_sync(&guard);
        }

        // Stage a burst of completed PDF thumbnails during a fast flick: promotion must hold off
        // mid-flick, then promote visible keys FIRST once settled.
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.visible_att_keys.clear();
            guard.visible_att_keys.insert("BURST_1".to_owned());
            guard.visible_att_keys.insert("BURST_3".to_owned());
            for i in 0..8u8 {
                guard.push_ready_pdf(
                    (format!("BURST_{i}"), 96),
                    WeightedImage::new(make_sized_render_image(32, 32, i)),
                );
            }
        }
        assert!(
            !thumbs.promote_ready_batch_with_budget(
                MAX_IDLE_GPU_UPLOADS_PER_FRAME,
                MAX_PROMOTE_FRAME_BUDGET,
            ),
            "must not promote new GPU uploads during a fast flick"
        );
        assert!(thumbs.pdf_cache.is_empty());

        // Settle scrolling: frame 1 promotes up to MAX_IDLE_GPU_UPLOADS_PER_FRAME (6),
        // with the two visible keys promoted first.
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.last_scroll_at = None;
            guard.scroll_velocity_px_s = 0.0;
        }
        let test_budget = Duration::from_secs(1);
        assert!(
            thumbs.promote_ready_batch_with_budget(
                MAX_IDLE_GPU_UPLOADS_PER_FRAME,
                test_budget,
            ),
            "remaining staged uploads should request another frame"
        );
        assert_eq!(thumbs.pdf_cache.len(), MAX_IDLE_GPU_UPLOADS_PER_FRAME);
        assert!(thumbs.cached_pdf_thumb("BURST_1", 48.0).is_some());
        assert!(thumbs.cached_pdf_thumb("BURST_3", 48.0).is_some());

        // Frame 2 finishes the remaining 2.
        assert!(!thumbs.promote_ready_batch_with_budget(
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        ));
        assert_eq!(thumbs.pdf_cache.len(), 8);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_pdf_evicts_offscreen_before_visible_and_att_path_cache_is_bounded() {
        let thumbs = CardThumbs::new();
        thumbs.set_visible_attachment_keys(["KEEP_ME"]);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.push_pending_fast_pdf(fast_pdf_job("KEEP_ME"));
            for i in 0..(MAX_PENDING_QUEUE + 5) {
                guard.push_pending_fast_pdf(fast_pdf_job(&format!("OFF_{i}")));
            }
            assert_eq!(guard.pending_fast_pdf.len(), MAX_PENDING_QUEUE);
            assert!(
                guard
                    .pending_fast_keys
                    .contains(&("KEEP_ME".to_owned(), 96)),
                "visible key must survive off-screen queue pressure"
            );
            assert_queues_in_sync(&guard);
        }

        // Bounded S3-FIFO attachment path cache supports zero-alloc lookup and clear().
        thumbs.att_path_cache.insert(
            ("lib.sqlite".to_owned(), "ATT1".to_owned()),
            Some("/a.pdf".to_owned()),
        );
        assert_eq!(
            thumbs
                .att_path_cache
                .get(&AttPathLookup("lib.sqlite", "ATT1")),
            Some(Some("/a.pdf".to_owned()))
        );
        assert_eq!(MAX_PDF_THUMBS, 768);
        assert_eq!(MAX_PDF_BYTES, 256 * 1024 * 1024);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fast_pdf_job(att_key: &str) -> FastPdfJob {
        FastPdfJob {
            key: (att_key.to_owned(), 96),
            path: None,
            raw_path_hint: None,
            db_path: "library.sqlite".to_owned(),
            attachments_base_dir: None,
            tile_h: 58.0,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn cold_pdf_job(att_key: &str) -> ColdPdfJob {
        ColdPdfJob {
            key: (att_key.to_owned(), 96),
            path: format!("/tmp/{att_key}.pdf"),
            cache_path: None,
            memory_pdf: None,
            tile_h: 58.0,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn assert_queues_in_sync(inner: &CardThumbsInner) {
        let fast: HashSet<PdfThumbKey> =
            inner.pending_fast_pdf.iter().map(|j| j.key.clone()).collect();
        assert_eq!(
            fast.len(),
            inner.pending_fast_pdf.len(),
            "no fast PDF request is queued twice"
        );
        assert_eq!(fast, inner.pending_fast_keys);
        let cold: HashSet<PdfThumbKey> =
            inner.pending_cold_pdf.iter().map(|j| j.key.clone()).collect();
        assert_eq!(
            cold.len(),
            inner.pending_cold_pdf.len(),
            "no cold PDF request is queued twice"
        );
        assert_eq!(cold, inner.pending_cold_keys);
        let ready: HashSet<PdfThumbKey> =
            inner.ready_pdf.iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(
            ready.len(),
            inner.ready_pdf.len(),
            "no ready PDF thumbnail is staged twice"
        );
        assert_eq!(ready, inner.ready_pdf_keys);
        let fast_hosts: HashSet<String> = inner.pending_fast_favicons.iter().cloned().collect();
        assert_eq!(
            fast_hosts.len(),
            inner.pending_fast_favicons.len(),
            "no fast favicon host is queued twice"
        );
        assert_eq!(fast_hosts, inner.pending_fast_favicon_keys);
        let cold_hosts: HashSet<String> = inner.pending_cold_favicons.iter().cloned().collect();
        assert_eq!(
            cold_hosts.len(),
            inner.pending_cold_favicons.len(),
            "no cold favicon host is queued twice"
        );
        assert_eq!(cold_hosts, inner.pending_cold_favicon_keys);
        let ready_hosts: HashSet<String> =
            inner.ready_favicons.iter().map(|(h, _)| h.clone()).collect();
        assert_eq!(
            ready_hosts.len(),
            inner.ready_favicons.len(),
            "no ready site favicon is staged twice"
        );
        assert_eq!(ready_hosts, inner.ready_favicon_keys);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_pdf_keys_follow_the_queue() {
        let mut inner = CardThumbsInner::new();
        for key in ["A", "B", "C"] {
            inner.push_pending_fast_pdf(fast_pdf_job(key));
        }
        assert_queues_in_sync(&inner);

        // A repeated request moves to the back (taken next) and is never queued twice.
        assert!(inner.bump_pending_fast_pdf(&("A".to_owned(), 96)));
        inner.push_pending_fast_pdf(fast_pdf_job("B"));
        assert_queues_in_sync(&inner);
        let order: Vec<&str> = inner
            .pending_fast_pdf
            .iter()
            .map(|j| j.key.0.as_str())
            .collect();
        assert_eq!(order, ["C", "A", "B"]);
        assert!(!inner.bump_pending_fast_pdf(&("Z".to_owned(), 96)));

        // Past the bound, the oldest requests leave the queue and the key set together.
        for i in 0..MAX_PENDING_QUEUE {
            inner.push_pending_fast_pdf(fast_pdf_job(&format!("N{i}")));
        }
        assert_eq!(inner.pending_fast_pdf.len(), MAX_PENDING_QUEUE);
        assert!(!inner.pending_fast_keys.contains(&("C".to_owned(), 96)));
        assert_queues_in_sync(&inner);

        let newest = inner.pop_pending_fast_pdf().expect("a queued request");
        assert_eq!(newest.key.0, format!("N{}", MAX_PENDING_QUEUE - 1));
        assert!(
            !inner.bump_pending_fast_pdf(&newest.key),
            "a taken request is no longer queued"
        );
        assert_queues_in_sync(&inner);
        inner.push_pending_fast_pdf(newest);
        assert_queues_in_sync(&inner);

        inner.clear_pending();
        assert!(inner.pending_fast_pdf.is_empty());
        assert!(inner.pending_cold_pdf.is_empty());
        assert_queues_in_sync(&inner);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pending_favicon_keys_follow_the_queue_and_clear() {
        let mut thumbs = CardThumbs::new();
        {
            let mut inner = thumbs.inner.lock().expect("lock thumbs");
            for i in 0..(MAX_PENDING_QUEUE + 3) {
                inner.push_pending_fast_favicon(format!("fast-{i}.example.org"));
                inner.push_pending_cold_favicon(format!("cold-{i}.example.org"));
            }
            assert_eq!(inner.pending_fast_favicons.len(), MAX_PENDING_QUEUE);
            assert!(!inner.pending_fast_favicon_keys.contains("fast-0.example.org"));
            assert!(inner.bump_pending_fast_favicon("fast-3.example.org"));
            assert_eq!(
                inner.pending_fast_favicons.back().map(String::as_str),
                Some("fast-3.example.org")
            );
            assert_eq!(
                inner.pop_pending_fast_favicon().as_deref(),
                Some("fast-3.example.org")
            );

            assert_eq!(inner.pending_cold_favicons.len(), MAX_PENDING_QUEUE);
            assert!(!inner.pending_cold_favicon_keys.contains("cold-0.example.org"));
            assert!(inner.bump_pending_cold_favicon("cold-3.example.org"));
            assert_eq!(
                inner.pending_cold_favicons.back().map(String::as_str),
                Some("cold-3.example.org")
            );
            assert_eq!(
                inner.pop_pending_cold_favicon().as_deref(),
                Some("cold-3.example.org")
            );

            inner.push_pending_fast_pdf(fast_pdf_job("A"));
            inner.push_pending_cold_pdf(cold_pdf_job("B"));
            assert_queues_in_sync(&inner);
        }

        thumbs.clear();
        let inner = thumbs.inner.lock().expect("lock thumbs");
        assert!(
            inner.pending_fast_favicons.is_empty()
                && inner.pending_cold_favicons.is_empty()
                && inner.visible_favicon_hosts.is_empty()
                && inner.pending_fast_pdf.is_empty()
                && inner.pending_cold_pdf.is_empty()
        );
        assert_queues_in_sync(&inner);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn fast_favicon_lane_continues_during_scroll_and_prefers_visible_hosts() {
        let thumbs = CardThumbs::new();
        thumbs.set_visible_favicon_hosts(["  Visible.Example.ORG "]);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.last_scroll_at = Some(Instant::now());
            guard.scroll_velocity_px_s = FLICK_VELOCITY_PX_PER_SEC + 600.0;
            assert!(guard.is_scrolling());

            guard.push_pending_fast_favicon("offscreen-1.example.org".to_owned());
            guard.push_pending_fast_favicon("visible.example.org".to_owned());
            guard.push_pending_fast_favicon("offscreen-2.example.org".to_owned());
            guard.fast_favicon_in_flight = 1;
            assert_queues_in_sync(&guard);
        }

        // Fast-lane disk probes NEVER pause or wipe while scrolling, and pop visible hosts first.
        let (epoch, first) = pop_next_fast_favicon_job(&thumbs.inner, &thumbs.favicon_cache)
            .expect("fast favicon worker must keep popping while scrolling");
        assert_eq!(first, "visible.example.org");

        // Fast-lane ZNT2 hit stages directly into ready_favicons.
        let hit_img = make_sized_render_image(32, 32, 77);
        match finish_fast_favicon_job(
            &thumbs.inner,
            epoch,
            first,
            FastFaviconProbeOutcome::HitZnt2(hit_img),
        ) {
            FastFaviconFinishAction::Staged { upgrade_znt2 } => assert!(upgrade_znt2.is_none()),
            _ => panic!("expected fast ZNT2 hit to stage immediately"),
        }

        // Remaining off-screen hosts were NOT wiped and pop in LIFO order.
        let (epoch2, second) = pop_next_fast_favicon_job(&thumbs.inner, &thumbs.favicon_cache)
            .expect("off-screen fast job remains queued");
        assert_eq!(second, "offscreen-2.example.org");

        // Fast-lane disk miss during scroll hands off to pending_cold_favicons and defers cold
        // HTTP fetch until scroll settles without wiping the queue.
        match finish_fast_favicon_job(
            &thumbs.inner,
            epoch2,
            second.clone(),
            FastFaviconProbeOutcome::Miss,
        ) {
            FastFaviconFinishAction::DeferredForScroll {
                schedule_settle_wake,
            } => assert!(schedule_settle_wake),
            _ => panic!("expected disk miss during scroll to defer cold network fetch"),
        }

        let guard = thumbs.inner.lock().expect("lock thumbs");
        assert_eq!(guard.pending_fast_favicons.len(), 1);
        assert!(guard.pending_cold_favicon_keys.contains(&second));
        assert!(guard.ready_favicon_keys.contains("visible.example.org"));
        assert!(guard.deferred_after_scroll);
        assert!(guard.settle_wake_scheduled);
        assert_queues_in_sync(&guard);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cold_favicon_lane_pauses_without_wiping_and_evicts_offscreen_before_visible() {
        let thumbs = CardThumbs::new();
        thumbs.set_visible_favicon_hosts(["keep-visible.example.org"]);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.push_pending_fast_favicon("keep-visible.example.org".to_owned());
            guard.push_pending_cold_favicon("keep-visible.example.org".to_owned());
            for i in 0..(MAX_PENDING_QUEUE + 5) {
                let off = format!("offscreen-{i}.example.org");
                guard.push_pending_fast_favicon(off.clone());
                guard.push_pending_cold_favicon(off);
            }
            assert_eq!(guard.pending_fast_favicons.len(), MAX_PENDING_QUEUE);
            assert!(
                guard
                    .pending_fast_favicon_keys
                    .contains("keep-visible.example.org"),
                "visible host must survive fast-queue pressure"
            );
            assert_eq!(guard.pending_cold_favicons.len(), MAX_PENDING_QUEUE);
            assert!(
                guard
                    .pending_cold_favicon_keys
                    .contains("keep-visible.example.org"),
                "visible host must survive cold-queue pressure"
            );
            assert_queues_in_sync(&guard);

            // Engage fast-flick scroll and try popping a cold network job.
            guard.last_scroll_at = Some(Instant::now());
            guard.scroll_velocity_px_s = FLICK_VELOCITY_PX_PER_SEC + 500.0;
            guard.cold_favicon_in_flight = 1;
        }

        match pop_next_cold_favicon_job(&thumbs.inner, &thumbs.favicon_cache) {
            NextJob::PausedForScroll {
                schedule_settle_wake,
            } => assert!(schedule_settle_wake),
            _ => panic!("expected cold favicon worker to pause during fast flick"),
        }
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            assert_eq!(
                guard.pending_cold_favicons.len(),
                MAX_PENDING_QUEUE,
                "pausing cold favicon worker must NOT wipe pending_cold_favicons"
            );
            assert!(
                guard
                    .pending_cold_favicon_keys
                    .contains("keep-visible.example.org")
            );
            assert_eq!(guard.cold_favicon_in_flight, 0);
            assert_queues_in_sync(&guard);

            // Settle scroll and resume cold worker: visible host pops first.
            guard.last_scroll_at = None;
            guard.scroll_velocity_px_s = 0.0;
            guard.cold_favicon_in_flight = 1;
        }

        match pop_next_cold_favicon_job(&thumbs.inner, &thumbs.favicon_cache) {
            NextJob::Run(_, host) => assert_eq!(host, "keep-visible.example.org"),
            _ => panic!("expected settled cold favicon worker to pop visible host first"),
        }
        let guard = thumbs.inner.lock().expect("lock thumbs");
        assert_queues_in_sync(&guard);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn slow_scroll_promotes_visible_favicons_and_holds_offscreen_until_settled() {
        let test_budget = Duration::from_secs(1);
        let thumbs = CardThumbs::new();
        let t0 = Instant::now();
        thumbs.set_visible_favicon_hosts(["vis-a.org", "vis-b.org", "vis-c.org"]);

        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            // Ready-queue cap eviction must preserve visible hosts over off-screen hosts.
            guard.push_ready_favicon_with_cap(
                "vis-a.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 1)),
                3,
            );
            guard.push_ready_favicon_with_cap(
                "off-evict.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 2)),
                3,
            );
            guard.push_ready_favicon_with_cap(
                "off-1.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 3)),
                3,
            );
            guard.push_ready_favicon_with_cap(
                "off-2.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 4)),
                3,
            );
            assert!(guard.ready_favicon_keys.contains("vis-a.org"));
            assert!(!guard.ready_favicon_keys.contains("off-evict.org"));

            // Add two more visible favicons and an off-screen PDF.
            guard.push_ready_favicon(
                "vis-b.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 5)),
            );
            guard.push_ready_favicon(
                "vis-c.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 6)),
            );
            guard.push_ready_pdf(
                ("OFF_PDF".to_owned(), 96),
                WeightedImage::new(make_sized_render_image(32, 32, 7)),
            );
            assert_queues_in_sync(&guard);

            // Fast flick (>= 1400 px/s) must still promote 0 favicons.
            guard.record_scroll_at(t0, 48.0);
            guard.record_scroll_at(t0 + Duration::from_millis(16), 48.0);
            assert!(guard.scroll_velocity_px_s >= FLICK_VELOCITY_PX_PER_SEC);
        }

        let (p_flick, more_flick) = thumbs.promote_ready_batch_at(
            t0 + Duration::from_millis(16),
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p_flick, 0);
        assert!(!more_flick);
        assert!(thumbs.favicon_cache.is_empty());

        // Slow reading scroll (< 1400 px/s): piggybacks up to 2 visible favicons per frame.
        let t_slow = t0 + Duration::from_secs(2);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.record_scroll_at(t_slow, 8.0);
            guard.record_scroll_at(t_slow + Duration::from_millis(16), 8.0);
            assert!(guard.scroll_velocity_px_s < FLICK_VELOCITY_PX_PER_SEC);
        }

        let (p1, m1) = thumbs.promote_ready_batch_at(
            t_slow + Duration::from_millis(16),
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p1, MAX_SLOW_SCROLL_UPLOADS_PER_FRAME);
        assert!(!m1);
        assert!(thumbs.has_cached_site_favicon("vis-c.org"));
        assert!(thumbs.has_cached_site_favicon("vis-b.org"));
        assert!(!thumbs.has_cached_site_favicon("off-1.org"));
        assert!(!thumbs.has_cached_site_favicon("off-2.org"));

        // Second slow frame finishes the 3rd visible favicon and still holds off-screen items.
        let t_slow_2 = t_slow + Duration::from_millis(32);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.record_scroll_at(t_slow_2, 8.0);
        }
        let (p2, m2) = thumbs.promote_ready_batch_at(
            t_slow_2,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p2, 1);
        assert!(!m2);
        assert!(thumbs.has_cached_site_favicon("vis-a.org"));
        assert!(!thumbs.has_cached_site_favicon("off-1.org"));
        assert!(!thumbs.has_cached_site_favicon("off-2.org"));
        assert!(thumbs.pdf_cache.is_empty());

        // Third slow frame: only off-screen favicons & off-screen PDF remain -> promotes 0.
        let t_slow_3 = t_slow + Duration::from_millis(48);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.record_scroll_at(t_slow_3, 8.0);
        }
        let (p3, m3) = thumbs.promote_ready_batch_at(
            t_slow_3,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p3, 0);
        assert!(!m3);

        // Once settled, visible favicons promote ahead of off-screen PDF backlog.
        let settle_delay = {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.visible_favicon_hosts.insert("vis-d.org".to_owned());
            guard.push_ready_favicon(
                "vis-d.org".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 8)),
            );
            for i in 0..6u8 {
                guard.push_ready_pdf(
                    (format!("OFF_BACKLOG_{i}"), 96),
                    WeightedImage::new(make_sized_render_image(32, 32, 20 + i)),
                );
            }
            guard.idle_delay()
        };
        let t_settled = t_slow_3 + settle_delay;
        let (ps1, ms1) = thumbs.promote_ready_batch_at(
            t_settled,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(ps1, MAX_IDLE_GPU_UPLOADS_PER_FRAME);
        assert!(ms1);
        assert!(
            thumbs.has_cached_site_favicon("vis-d.org"),
            "visible favicon must promote ahead of off-screen PDFs once settled"
        );

        // Second settled frame drains remaining off-screen PDFs and off-screen favicons.
        let (ps2, ms2) = thumbs.promote_ready_batch_at(
            t_settled,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(ps2, 4);
        assert!(!ms2);
        assert!(thumbs.has_cached_site_favicon("off-1.org"));
        assert!(thumbs.has_cached_site_favicon("off-2.org"));
    }

    #[test]
    fn quantize_thumb_w_clamps_hidpi_buckets() {
        assert_eq!(quantize_thumb_w(20.0), 64);
        assert_eq!(quantize_thumb_w(48.0), 96);
        assert_eq!(quantize_thumb_w(120.0), 160);
        assert_eq!(quantize_thumb_w(f32::NAN), 96);
    }

    #[test]
    fn cached_pdf_thumb_falls_back_across_density_buckets() {
        let thumbs = CardThumbs::new();
        let img_88 = make_sized_render_image(88, 116, 42);
        thumbs
            .pdf_cache
            .insert(("DENS_ATT".to_owned(), 88), WeightedImage::new(img_88.clone()));

        // Exact Comfortable bucket (44px -> 88) hits.
        let exact = thumbs
            .cached_pdf_thumb("DENS_ATT", 44.0)
            .expect("exact 88 bucket hits");
        assert!(Arc::ptr_eq(&exact, &img_88));

        // Toggling to Compact (40px -> 80) immediately falls back to 88 without flashing empty.
        let fallback = thumbs
            .cached_pdf_thumb("DENS_ATT", 40.0)
            .expect("compact density should fall back to 88");
        assert!(Arc::ptr_eq(&fallback, &img_88));

        // Exact-width check still reports false for 40px so the background worker renders 80px.
        assert!(thumbs.has_exact_pdf_thumb("DENS_ATT", 44.0));
        assert!(!thumbs.has_exact_pdf_thumb("DENS_ATT", 40.0));
    }

    /// Reference scalar RGBA<->BGRA swizzle for Proof 1.
    fn swizzle_rgba_bgra_scalar_ref(buf: &mut [u8]) {
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
    }

    /// Proof 1 — SIMD Alpha-Preserving RGBA<->BGRA Bijection, Involution & Alignment Proof.
    #[test]
    fn proof_1_simd_rgba_bgra_bijection_involution_and_alignment() {
        const ALPHAS: [u8; 5] = [0, 1, 127, 254, 255];
        const CANARY_BEFORE: u8 = 0xA5;
        const CANARY_AFTER: u8 = 0x5A;

        for len in 0..=140usize {
            let mut original = vec![0u8; len];
            for (i, byte) in original.iter_mut().enumerate() {
                let pixel_idx = i / 4;
                *byte = match i % 4 {
                    0 => ((pixel_idx * 37 + 11) % 256) as u8, // R
                    1 => ((pixel_idx * 73 + 53) % 256) as u8, // G
                    2 => ((pixel_idx * 131 + 199) % 256) as u8, // B
                    _ => ALPHAS[(pixel_idx + len) % ALPHAS.len()], // A (distinct non-255 values)
                };
            }
            let mut expected = original.clone();
            swizzle_rgba_bgra_scalar_ref(&mut expected);

            for align_off in 0..32usize {
                let mut backing = vec![CANARY_BEFORE; align_off + len + 32];
                backing[align_off..align_off + len].copy_from_slice(&original);
                for b in &mut backing[align_off + len..] {
                    *b = CANARY_AFTER;
                }

                swizzle_rgba_bgra_in_place(&mut backing[align_off..align_off + len]);

                // Exact equality with scalar reference (including untouched trailing 1..=3 bytes).
                assert_eq!(
                    &backing[align_off..align_off + len],
                    expected.as_slice(),
                    "SIMD swizzle mismatch at len={len}, align_off={align_off}"
                );
                // Adjacent canary bytes outside the slice must never be touched.
                assert!(backing[..align_off].iter().all(|&b| b == CANARY_BEFORE));
                assert!(backing[align_off + len..].iter().all(|&b| b == CANARY_AFTER));

                // Alpha preservation on every complete pixel.
                for (orig_px, swiz_px) in original
                    .chunks_exact(4)
                    .zip(backing[align_off..align_off + len].chunks_exact(4))
                {
                    assert_eq!(orig_px[3], swiz_px[3], "alpha byte mutated");
                }

                // Involution: swizzle(swizzle(x)) == x.
                swizzle_rgba_bgra_in_place(&mut backing[align_off..align_off + len]);
                assert_eq!(
                    &backing[align_off..align_off + len],
                    original.as_slice(),
                    "SIMD swizzle is not an involution at len={len}, align_off={align_off}"
                );
            }
        }
    }

    fn encode_znt2(image: &RenderImage) -> Option<Vec<u8>> {
        let bgra = image.as_bytes(0)?;
        let size = image.size(0);
        let w = u32::try_from(size.width.0).ok()?;
        let h = u32::try_from(size.height.0).ok()?;
        let payload_len = u32::try_from(bgra.len()).ok()?;
        let header = encode_znt2_header(w, h, payload_len);
        let mut out = Vec::with_capacity(ZNT2_HEADER_LEN + bgra.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(bgra);
        Some(out)
    }

    fn decode_znt2_to_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
        if bytes.len() < ZNT2_HEADER_LEN {
            return None;
        }
        let header: [u8; ZNT2_HEADER_LEN] = bytes[..ZNT2_HEADER_LEN].try_into().ok()?;
        let (w, h, len) = validate_znt2_header(&header, u64::try_from(bytes.len()).ok()?)?;
        let payload = bytes.get(ZNT2_HEADER_LEN..ZNT2_HEADER_LEN + len)?.to_vec();
        let img = TestRgbaImage::from_raw(w, h, payload)?;
        Some(Arc::new(RenderImage::new(test_smallvec![TestFrame::new(img)])))
    }

    /// Proof 2 — `ZNT2` Binary Cache Overflow-Freedom, Corrupt-Header Rejection & Lossless Roundtrip Proof.
    #[test]
    fn proof_2_znt2_overflow_freedom_corrupt_rejection_and_roundtrip() {
        let make_header = |magic: [u8; 4], w: u32, h: u32, payload_len: u32| -> [u8; 16] {
            let mut hdr = [0u8; 16];
            hdr[0..4].copy_from_slice(&magic);
            hdr[4..8].copy_from_slice(&w.to_le_bytes());
            hdr[8..12].copy_from_slice(&h.to_le_bytes());
            hdr[12..16].copy_from_slice(&payload_len.to_le_bytes());
            hdr
        };

        // Wrong magic bytes.
        for bad_magic in [*b"ZNT1", *b"znt2", *b"PNG\r", [0, 0, 0, 0]] {
            let hdr = make_header(bad_magic, 80, 104, 80 * 104 * 4);
            assert_eq!(
                validate_znt2_header(&hdr, 16 + 80 * 104 * 4),
                None,
                "bad magic {bad_magic:?} must be rejected"
            );
        }

        // Zero and out-of-range dimensions (> MAX_CACHED_IMAGE_DIM = 1024).
        for &(w, h) in &[
            (0u32, 0u32),
            (0, 100),
            (100, 0),
            (MAX_CACHED_IMAGE_DIM + 1, 1),
            (1, MAX_CACHED_IMAGE_DIM + 1),
            (MAX_CACHED_IMAGE_DIM + 1, MAX_CACHED_IMAGE_DIM + 1),
            (u32::MAX, 1),
            (1, u32::MAX),
        ] {
            let wrapped = w.wrapping_mul(h).wrapping_mul(4);
            let hdr = make_header(ZNT2_MAGIC, w, h, wrapped);
            assert_eq!(
                validate_znt2_header(&hdr, 16 + u64::from(wrapped)),
                None,
                "out-of-bounds dim ({w}x{h}) must be rejected"
            );
        }

        // u32 multiplication overflow pairs (e.g. 65536 * 16384 * 4 wraps to 0 in u32!).
        for &(w, h) in &[
            (65536u32, 16384u32),
            (65536, 65536),
            (32768, 32768),
            (u32::MAX, u32::MAX),
        ] {
            for payload_len in [0u32, w.wrapping_mul(h).wrapping_mul(4), 64] {
                let hdr = make_header(ZNT2_MAGIC, w, h, payload_len);
                assert_eq!(
                    validate_znt2_header(&hdr, 16 + u64::from(payload_len)),
                    None,
                    "overflow pair ({w}x{h}, payload_len={payload_len}) must be rejected"
                );
            }
        }

        // Mismatched payload_len, truncated file len, padded file len.
        let valid_len = 80u32 * 104 * 4;
        for bad_payload_len in [0u32, valid_len - 4, valid_len - 1, valid_len + 1, valid_len + 4, u32::MAX] {
            let hdr = make_header(ZNT2_MAGIC, 80, 104, bad_payload_len);
            assert_eq!(
                validate_znt2_header(&hdr, 16 + u64::from(bad_payload_len)),
                None,
                "mismatched payload_len {bad_payload_len} must be rejected"
            );
        }
        let valid_hdr = encode_znt2_header(80, 104, valid_len);
        let exact_total = 16 + u64::from(valid_len);
        assert_eq!(validate_znt2_header(&valid_hdr, 0), None);
        assert_eq!(validate_znt2_header(&valid_hdr, 15), None);
        assert_eq!(validate_znt2_header(&valid_hdr, exact_total - 1), None);
        assert_eq!(validate_znt2_header(&valid_hdr, exact_total + 1), None);
        assert_eq!(validate_znt2_header(&valid_hdr, u64::MAX), None);
        assert_eq!(
            validate_znt2_header(&valid_hdr, exact_total),
            Some((80, 104, valid_len as usize))
        );

        // Lossless BGRA8 roundtrip across valid HiDPI thumbnail dimensions.
        const ALPHAS: [u8; 5] = [0, 1, 127, 254, 255];
        for &(w, h) in &[(1u32, 1u32), (80, 104), (88, 116), (160, 240)] {
            let byte_len = (w as usize) * (h as usize) * 4;
            let mut raw = vec![0u8; byte_len];
            for (i, b) in raw.iter_mut().enumerate() {
                let px_i = i / 4;
                *b = match i % 4 {
                    0 => ((px_i * 19 + 3) % 256) as u8,
                    1 => ((px_i * 41 + 17) % 256) as u8,
                    2 => ((px_i * 97 + 101) % 256) as u8,
                    _ => ALPHAS[px_i % ALPHAS.len()],
                };
            }
            let img_buf = TestRgbaImage::from_raw(w, h, raw.clone()).expect("valid raw image");
            let render_img = Arc::new(RenderImage::new(test_smallvec![TestFrame::new(img_buf)]));

            let encoded = encode_znt2(&render_img).expect("encode_znt2 succeeds");
            assert_eq!(&encoded[0..4], &ZNT2_MAGIC);
            assert_eq!(encoded.len(), ZNT2_HEADER_LEN + byte_len);

            // Truncated & padded payloads rejected.
            assert!(decode_znt2_to_render_image(&encoded[..encoded.len() - 1]).is_none());
            let mut padded = encoded.clone();
            padded.push(0xFF);
            assert!(decode_znt2_to_render_image(&padded).is_none());

            // Exact lossless decode preserves dimensions and every BGRA8 byte.
            let decoded = decode_znt2_to_render_image(&encoded).expect("decode_znt2 succeeds");
            assert_eq!(decoded.size(0).width.0 as u32, w);
            assert_eq!(decoded.size(0).height.0 as u32, h);
            assert_eq!(decoded.as_bytes(0), Some(raw.as_slice()));

            // Also prove on-disk vectored write + single-pass read roundtrip on native.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let dir = std::env::temp_dir().join(format!(
                    "zinc-znt2-proof-{}-{w}x{h}",
                    std::process::id()
                ));
                let file_path = dir.join("thumb.znt2");
                save_render_image_znt2(&render_img, &file_path);
                let disk_img = load_znt2_render_image(&file_path)
                    .expect("load_znt2_render_image roundtrip succeeds");
                assert_eq!(disk_img.size(0).width.0 as u32, w);
                assert_eq!(disk_img.size(0).height.0 as u32, h);
                assert_eq!(disk_img.as_bytes(0), Some(raw.as_slice()));

                // Corrupt on-disk file (truncate by 1 byte) must be rejected cleanly.
                let mut disk_bytes = std::fs::read(&file_path).expect("read znt2");
                disk_bytes.pop();
                let bad_path = dir.join("truncated.znt2");
                std::fs::write(&bad_path, &disk_bytes).expect("write truncated");
                assert!(load_znt2_render_image(&bad_path).is_none());

                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    /// Proof 3 — Exhaustive Finite-State BFS Model Checker for Two-Lane (`FastCache` + `ColdRasterize`) Scheduler.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn proof_3_two_lane_scheduler_exhaustive_bfs_model_check() {
        const CAP: usize = 3;
        const MAX_FAST: usize = 2;
        const MAX_COLD: usize = 2;
        // 0 = vis_a, 1 = vis_b (visible), 2 = off_a, 3 = off_b (off-screen).
        const KEY_NAMES: [&str; 4] = ["vis_a", "vis_b", "off_a", "off_b"];
        let is_visible = |id: u8| id < 2;

        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        struct ModelState {
            pending_fast: Vec<u8>,
            fast_active: Vec<u8>, // sorted
            pending_cold: Vec<u8>,
            cold_active: Vec<u8>, // sorted
            ready: Vec<u8>,       // insertion order (bounded by CAP)
        }

        let dummy_img = WeightedImage::new(make_sized_render_image(4, 4, 9));

        // Rebuild a live `CardThumbsInner` from `ModelState`, run a production method, and assert
        // every structural invariant after the transition.
        let to_inner = |s: &ModelState| -> CardThumbsInner {
            let mut inner = CardThumbsInner::new();
            inner.visible_att_keys.insert("vis_a".to_owned());
            inner.visible_att_keys.insert("vis_b".to_owned());
            for &id in &s.pending_fast {
                inner.push_pending_fast_pdf_with_cap(fast_pdf_job(KEY_NAMES[id as usize]), CAP);
            }
            for &id in &s.fast_active {
                inner.pdf_active.insert((KEY_NAMES[id as usize].to_owned(), 96));
            }
            inner.fast_in_flight = s.fast_active.len();
            for &id in &s.pending_cold {
                inner.push_pending_cold_pdf_with_cap(cold_pdf_job(KEY_NAMES[id as usize]), CAP);
            }
            for &id in &s.cold_active {
                inner.pdf_active.insert((KEY_NAMES[id as usize].to_owned(), 96));
            }
            inner.cold_in_flight = s.cold_active.len();
            for &id in &s.ready {
                inner.push_ready_pdf_with_cap(
                    (KEY_NAMES[id as usize].to_owned(), 96),
                    dummy_img.clone(),
                    CAP,
                );
            }
            assert_queues_in_sync(&inner);
            inner
        };

        let key_to_id = |k: &str| -> u8 {
            KEY_NAMES
                .iter()
                .position(|&name| name == k)
                .expect("known model key") as u8
        };

        let from_inner = |inner: &CardThumbsInner,
                          mut fast_active: Vec<u8>,
                          mut cold_active: Vec<u8>|
         -> ModelState {
            assert!(inner.fast_in_flight <= MAX_FAST);
            assert!(inner.cold_in_flight <= MAX_COLD);
            assert!(inner.pending_fast_pdf.len() <= CAP);
            assert!(inner.pending_cold_pdf.len() <= CAP);
            assert!(inner.ready_pdf.len() <= CAP);
            assert_queues_in_sync(inner);
            fast_active.sort_unstable();
            cold_active.sort_unstable();
            assert_eq!(inner.fast_in_flight, fast_active.len());
            assert_eq!(inner.cold_in_flight, cold_active.len());
            ModelState {
                pending_fast: inner
                    .pending_fast_pdf
                    .iter()
                    .map(|j| key_to_id(&j.key.0))
                    .collect(),
                fast_active,
                pending_cold: inner
                    .pending_cold_pdf
                    .iter()
                    .map(|j| key_to_id(&j.key.0))
                    .collect(),
                cold_active,
                ready: inner
                    .ready_pdf
                    .iter()
                    .map(|(k, _)| key_to_id(&k.0))
                    .collect(),
            }
        };

        let init = ModelState {
            pending_fast: Vec::new(),
            fast_active: Vec::new(),
            pending_cold: Vec::new(),
            cold_active: Vec::new(),
            ready: Vec::new(),
        };

        let mut visited: HashSet<ModelState> = HashSet::new();
        let mut queue: VecDeque<ModelState> = VecDeque::new();
        visited.insert(init.clone());
        queue.push_back(init);

        let mut hol_states_checked = 0usize;
        let mut evictions_checked = 0usize;
        let mut clear_transitions_checked = 0usize;

        while let Some(state) = queue.pop_front() {
            // Invariant (a) & (b): bounds hold at every reachable state.
            assert!(state.fast_active.len() <= MAX_FAST);
            assert!(state.cold_active.len() <= MAX_COLD);
            assert!(state.pending_fast.len() <= CAP);
            assert!(state.pending_cold.len() <= CAP);
            assert!(state.ready.len() <= CAP);

            // Invariant (c): whenever both cold workers are pegged (`cold_in_flight == 2`),
            // any idle visible key MUST still pass through enqueue_fast -> pop_fast -> fast_hit_to_ready
            // without waiting on cold workers.
            if state.cold_active.len() == MAX_COLD && state.fast_active.len() < MAX_FAST {
                for vis in 0u8..2 {
                    let already_tracked = state.fast_active.contains(&vis)
                        || state.cold_active.contains(&vis)
                        || state.pending_cold.contains(&vis)
                        || state.ready.contains(&vis);
                    if !already_tracked {
                        let mut inner = to_inner(&state);
                        inner.push_pending_fast_pdf_with_cap(
                            fast_pdf_job(KEY_NAMES[vis as usize]),
                            CAP,
                        );
                        let popped = inner
                            .pop_pending_fast_pdf()
                            .expect("fast lane must pop while cold lane is pegged");
                        assert!(
                            is_visible(key_to_id(&popped.key.0)),
                            "fast lane must prioritize visible key while cold lane is pegged"
                        );
                        inner.push_ready_pdf_with_cap(popped.key.clone(), dummy_img.clone(), CAP);
                        assert!(inner.ready_pdf_keys.contains(&popped.key));
                        assert_eq!(inner.cold_in_flight, MAX_COLD);
                        hol_states_checked += 1;
                    }
                }
            }

            let mut push_next = |next: ModelState| {
                if visited.insert(next.clone()) {
                    queue.push_back(next);
                }
            };

            // Transition 1: enqueue_fast(k) for each key in {vis_a, vis_b, off_a, off_b}.
            for k in 0u8..4 {
                let mut inner = to_inner(&state);
                let key = (KEY_NAMES[k as usize].to_owned(), 96);
                if inner.pdf_active.contains(&key)
                    || inner.ready_pdf_keys.contains(&key)
                    || inner.bump_pending_cold_pdf(&key)
                {
                    let next = from_inner(
                        &inner,
                        state.fast_active.clone(),
                        state.cold_active.clone(),
                    );
                    push_next(next);
                    continue;
                }
                let had_offscreen_before = state.pending_fast.iter().any(|&id| !is_visible(id));
                let vis_before: Vec<u8> = state
                    .pending_fast
                    .iter()
                    .copied()
                    .filter(|&id| is_visible(id))
                    .collect();
                let was_full = state.pending_fast.len() == CAP && !state.pending_fast.contains(&k);

                inner.push_pending_fast_pdf_with_cap(fast_pdf_job(KEY_NAMES[k as usize]), CAP);

                if was_full {
                    evictions_checked += 1;
                    // Invariant (d): visible survival when any off-screen key existed.
                    if had_offscreen_before {
                        for v in vis_before {
                            assert!(
                                inner
                                    .pending_fast_keys
                                    .contains(&(KEY_NAMES[v as usize].to_owned(), 96)),
                                "eviction dropped visible key {} despite off-screen keys present",
                                KEY_NAMES[v as usize]
                            );
                        }
                    }
                }
                let next = from_inner(
                    &inner,
                    state.fast_active.clone(),
                    state.cold_active.clone(),
                );
                push_next(next);
            }

            // Transition 2: pop_fast (when fast_in_flight < MAX_FAST and pending_fast non-empty).
            if state.fast_active.len() < MAX_FAST && !state.pending_fast.is_empty() {
                let mut inner = to_inner(&state);
                let job = inner
                    .pop_pending_fast_pdf()
                    .expect("non-empty pending_fast pops");
                let id = key_to_id(&job.key.0);
                // If any visible key was queued, pop MUST select a visible key.
                if state.pending_fast.iter().any(|&x| is_visible(x)) {
                    assert!(is_visible(id), "pop_pending_fast_pdf must prefer visible keys");
                }
                inner.pdf_active.insert(job.key);
                inner.fast_in_flight += 1;
                let mut fa = state.fast_active.clone();
                fa.push(id);
                push_next(from_inner(&inner, fa, state.cold_active.clone()));
            }

            // Transition 3 & 4: fast_hit_to_ready(k) and fast_miss_to_cold(k).
            for (idx, &k) in state.fast_active.iter().enumerate() {
                let key = (KEY_NAMES[k as usize].to_owned(), 96);
                let mut fa_after = state.fast_active.clone();
                fa_after.remove(idx);

                // 3: fast_hit_to_ready
                {
                    let mut inner = to_inner(&state);
                    inner.pdf_active.remove(&key);
                    inner.fast_in_flight = inner.fast_in_flight.saturating_sub(1);
                    let had_offscreen_ready = state.ready.iter().any(|&id| !is_visible(id));
                    let vis_ready_before: Vec<u8> = state
                        .ready
                        .iter()
                        .copied()
                        .filter(|&id| is_visible(id))
                        .collect();
                    inner.push_ready_pdf_with_cap(key.clone(), dummy_img.clone(), CAP);
                    if state.ready.len() == CAP && had_offscreen_ready {
                        evictions_checked += 1;
                        for v in vis_ready_before {
                            assert!(
                                inner
                                    .ready_pdf_keys
                                    .contains(&(KEY_NAMES[v as usize].to_owned(), 96)),
                                "ready_pdf eviction dropped visible key despite off-screen keys"
                            );
                        }
                    }
                    push_next(from_inner(
                        &inner,
                        fa_after.clone(),
                        state.cold_active.clone(),
                    ));
                }

                // 4: fast_miss_to_cold
                {
                    let mut inner = to_inner(&state);
                    inner.pdf_active.remove(&key);
                    inner.fast_in_flight = inner.fast_in_flight.saturating_sub(1);
                    let had_offscreen_cold = state.pending_cold.iter().any(|&id| !is_visible(id));
                    let vis_cold_before: Vec<u8> = state
                        .pending_cold
                        .iter()
                        .copied()
                        .filter(|&id| is_visible(id))
                        .collect();
                    let cold_was_full =
                        state.pending_cold.len() == CAP && !state.pending_cold.contains(&k);
                    inner.push_pending_cold_pdf_with_cap(
                        cold_pdf_job(KEY_NAMES[k as usize]),
                        CAP,
                    );
                    if cold_was_full {
                        evictions_checked += 1;
                        if had_offscreen_cold {
                            for v in vis_cold_before {
                                assert!(
                                    inner
                                        .pending_cold_keys
                                        .contains(&(KEY_NAMES[v as usize].to_owned(), 96)),
                                    "cold eviction dropped visible key despite off-screen keys"
                                );
                            }
                        }
                    }
                    push_next(from_inner(&inner, fa_after, state.cold_active.clone()));
                }
            }

            // Transition 5: pop_cold (when cold_in_flight < MAX_COLD and pending_cold non-empty).
            if state.cold_active.len() < MAX_COLD && !state.pending_cold.is_empty() {
                let mut inner = to_inner(&state);
                let job = inner
                    .pop_pending_cold_pdf()
                    .expect("non-empty pending_cold pops");
                let id = key_to_id(&job.key.0);
                if state.pending_cold.iter().any(|&x| is_visible(x)) {
                    assert!(is_visible(id), "pop_pending_cold_pdf must prefer visible keys");
                }
                inner.pdf_active.insert(job.key);
                inner.cold_in_flight += 1;
                let mut ca = state.cold_active.clone();
                ca.push(id);
                push_next(from_inner(&inner, state.fast_active.clone(), ca));
            }

            // Transition 6: cold_finish_to_ready(k).
            for (idx, &k) in state.cold_active.iter().enumerate() {
                let key = (KEY_NAMES[k as usize].to_owned(), 96);
                let mut ca_after = state.cold_active.clone();
                ca_after.remove(idx);
                let mut inner = to_inner(&state);
                inner.pdf_active.remove(&key);
                inner.cold_in_flight = inner.cold_in_flight.saturating_sub(1);
                inner.push_ready_pdf_with_cap(key, dummy_img.clone(), CAP);
                push_next(from_inner(&inner, state.fast_active.clone(), ca_after));
            }

            // Transition 7: clear_generation (resets queues and rejects stale-epoch completions).
            if !state.pending_fast.is_empty()
                || !state.pending_cold.is_empty()
                || !state.fast_active.is_empty()
                || !state.cold_active.is_empty()
            {
                let mut inner = to_inner(&state);
                let old_epoch = inner.generation;
                inner.generation = inner.generation.wrapping_add(1);
                inner.pdf_active.clear();
                inner.clear_pending();
                inner.clear_ready();
                inner.fast_in_flight = 0;
                inner.cold_in_flight = 0;
                // Stale-epoch completion must be ignored without corrupting the new epoch.
                let inner_arc = Arc::new(Mutex::new(inner));
                let staged = finish_cold_pdf_job(
                    &inner_arc,
                    old_epoch,
                    ("vis_a".to_owned(), 96),
                    Some(dummy_img.image.clone()),
                );
                assert!(!staged, "stale-epoch completion must not stage");
                let guard = inner_arc.lock().expect("lock cleared");
                assert!(guard.ready_pdf.is_empty());
                assert!(guard.pending_fast_pdf.is_empty());
                assert!(guard.pending_cold_pdf.is_empty());
                assert_queues_in_sync(&guard);
                clear_transitions_checked += 1;
            }
        }

        // Assert non-vacuous exploration of all invariants.
        assert!(visited.len() > 200, "BFS explored {} states", visited.len());
        assert!(hol_states_checked > 0, "HoL-freedom checked in BFS");
        assert!(evictions_checked > 0, "eviction survival checked in BFS");
        assert!(clear_transitions_checked > 0, "clear_generation checked in BFS");

        // Explicit fully-saturated cold-lane HoL witness:
        // 2 cold workers active AND pending_cold FULL (3/3) -> visible cached PDF still completes
        // immediately through the Fast lane with zero waiting on Cold workers.
        let mut sat = CardThumbsInner::new();
        sat.visible_att_keys.insert("VIS_FAST_HIT".to_owned());
        sat.pdf_active.insert(("COLD_RUN_1".to_owned(), 96));
        sat.pdf_active.insert(("COLD_RUN_2".to_owned(), 96));
        sat.cold_in_flight = MAX_COLD;
        for i in 0..CAP {
            sat.push_pending_cold_pdf_with_cap(cold_pdf_job(&format!("COLD_Q_{i}")), CAP);
        }
        assert_eq!(sat.cold_in_flight, MAX_COLD);
        assert_eq!(sat.pending_cold_pdf.len(), CAP);

        sat.push_pending_fast_pdf_with_cap(fast_pdf_job("VIS_FAST_HIT"), CAP);
        let fast_popped = sat
            .pop_pending_fast_pdf()
            .expect("fast lane must pop even when cold lane + cold queue are 100% saturated");
        assert_eq!(fast_popped.key.0, "VIS_FAST_HIT");
        sat.push_ready_pdf_with_cap(fast_popped.key.clone(), dummy_img, CAP);
        assert!(sat.ready_pdf_keys.contains(&fast_popped.key));
        assert_eq!(sat.cold_in_flight, MAX_COLD);
        assert_eq!(sat.pending_cold_pdf.len(), CAP);
        assert_queues_in_sync(&sat);
    }

    /// Proof 4 — Velocity-Aware Scroll Gate Anti-Freeze & Liveness Trace Proof.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn proof_4_velocity_aware_scroll_gate_anti_freeze_and_liveness() {
        assert_eq!(MAX_PROMOTE_FRAME_BUDGET, Duration::from_micros(1500));
        // Use a generous wall-clock budget in the unit test so CI preemption never flakes exact
        // per-frame upload-count assertions.
        let test_budget = Duration::from_secs(1);
        let thumbs = CardThumbs::new();
        let t0 = Instant::now();

        // Verify post-scroll settle bounds (95..=140 ms).
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            assert_eq!(guard.idle_delay(), Duration::from_millis(110));
            guard.record_scroll_at(t0, 10.0);
            // 30 ms cadence -> clamp(30 * 1.6 = 48, 95, 140) = 95 ms.
            guard.record_scroll_at(t0 + Duration::from_millis(30), 10.0);
            assert_eq!(guard.idle_delay(), Duration::from_millis(95));
            // 100 ms cadence -> EMA=(30+100)/2=65 -> 104 ms; repeated 100 ms -> converges toward 140 ms.
            let mut ts = t0 + Duration::from_millis(30);
            for _ in 0..8 {
                ts += Duration::from_millis(100);
                guard.record_scroll_at(ts, 10.0);
            }
            assert_eq!(guard.idle_delay(), Duration::from_millis(140));
            // Gap > 600 ms resets to 110 ms default.
            guard.record_scroll_at(ts + Duration::from_millis(700), 10.0);
            assert_eq!(guard.idle_delay(), Duration::from_millis(110));
        }

        // (a) Fast flick (velocity >= 1400 px/s while scrolling): promotes 0 items.
        let t_flick = t0 + Duration::from_secs(5);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.visible_att_keys.clear();
            for i in 0..4u8 {
                let vis = format!("VIS_{i}");
                let off = format!("OFF_{i}");
                guard.visible_att_keys.insert(vis.clone());
                guard.push_ready_pdf((vis, 96), WeightedImage::new(make_sized_render_image(32, 32, i)));
                guard.push_ready_pdf((off, 96), WeightedImage::new(make_sized_render_image(32, 32, i + 10)));
            }
            guard.push_ready_favicon(
                "nature.com".to_owned(),
                WeightedImage::new(make_sized_render_image(32, 32, 99)),
            );
            // 48 px over 16 ms = 3000 px/s >= 1400 px/s.
            guard.record_scroll_at(t_flick, 48.0);
            guard.record_scroll_at(t_flick + Duration::from_millis(16), 48.0);
            assert!(guard.is_scrolling_at(t_flick + Duration::from_millis(16)));
            assert!(
                guard.scroll_velocity_px_s >= FLICK_VELOCITY_PX_PER_SEC,
                "expected fast flick velocity, got {}",
                guard.scroll_velocity_px_s
            );
        }
        let (promoted_flick, more_flick) = thumbs.promote_ready_batch_at(
            t_flick + Duration::from_millis(16),
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(promoted_flick, 0, "fast flick must promote 0 items");
        assert!(!more_flick, "fast flick must not request extra animation frames");
        assert!(thumbs.pdf_cache.is_empty());
        assert!(thumbs.favicon_cache.is_empty());

        // (b) Slow reading scroll (0 < velocity < 1400 px/s): promotes at most 2 VISIBLE-ONLY
        // PDFs per already-painting frame, never off-screen items, never favicons, and never
        // requests extra animation frames or worker cx.notify() wakes.
        let t_slow = t_flick + Duration::from_secs(2);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            // 8 px over 16 ms = 500 px/s (< 1400 px/s).
            guard.record_scroll_at(t_slow, 8.0);
            guard.record_scroll_at(t_slow + Duration::from_millis(16), 8.0);
            assert!(guard.is_scrolling_at(t_slow + Duration::from_millis(16)));
            assert!(guard.scroll_velocity_px_s > 0.0);
            assert!(
                guard.scroll_velocity_px_s < FLICK_VELOCITY_PX_PER_SEC,
                "expected slow reading velocity, got {}",
                guard.scroll_velocity_px_s
            );
            // Verify worker notify suppression while scrolling: deferred_after_scroll is set and
            // notify_scheduled stays false.
            let _ = guard.mark_deferred_after_scroll();
            assert!(guard.deferred_after_scroll);
            assert!(!guard.notify_scheduled);
        }

        // Slow scroll frame 1: promotes exactly 2 visible PDFs.
        let (p1, m1) = thumbs.promote_ready_batch_at(
            t_slow + Duration::from_millis(16),
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p1, MAX_SLOW_SCROLL_UPLOADS_PER_FRAME);
        assert!(!m1, "slow scroll piggybacks without scheduling extra animation frames");
        assert_eq!(thumbs.pdf_cache.len(), 2);
        assert!(thumbs.favicon_cache.is_empty());

        // Slow scroll frame 2: promotes the remaining 2 visible PDFs.
        let t_slow_2 = t_slow + Duration::from_millis(32);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.record_scroll_at(t_slow_2, 8.0);
        }
        let (p2, m2) = thumbs.promote_ready_batch_at(
            t_slow_2,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p2, 2);
        assert!(!m2);
        assert_eq!(thumbs.pdf_cache.len(), 4);
        for i in 0..4u8 {
            assert!(thumbs.has_exact_pdf_thumb(&format!("VIS_{i}"), 48.0));
            assert!(
                !thumbs.has_exact_pdf_thumb(&format!("OFF_{i}"), 48.0),
                "off-screen PDF must never promote mid-scroll"
            );
        }

        // Slow scroll frame 3: only off-screen PDFs + favicon remain -> promotes 0!
        let t_slow_3 = t_slow + Duration::from_millis(48);
        {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            guard.record_scroll_at(t_slow_3, 8.0);
        }
        let (p3, m3) = thumbs.promote_ready_batch_at(
            t_slow_3,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(p3, 0, "must not promote off-screen items or favicons mid-scroll");
        assert!(!m3);
        assert!(thumbs.favicon_cache.is_empty());

        // (c) Post-scroll settle: after idle_delay() (95..=140 ms), drains up to
        // MAX_IDLE_GPU_UPLOADS_PER_FRAME (6) per frame (visible first, then off-screen + favicon).
        let settle_delay = {
            let mut guard = thumbs.inner.lock().expect("lock thumbs");
            // Add 2 more visible + 2 more off-screen so 9 total remain (2 vis, 6 off, 1 fav).
            for i in 4..6u8 {
                let vis = format!("VIS_{i}");
                let off = format!("OFF_{i}");
                guard.visible_att_keys.insert(vis.clone());
                guard.push_ready_pdf((vis, 96), WeightedImage::new(make_sized_render_image(32, 32, i + 20)));
                guard.push_ready_pdf((off, 96), WeightedImage::new(make_sized_render_image(32, 32, i + 30)));
            }
            guard.idle_delay()
        };
        assert!(
            settle_delay >= Duration::from_millis(SCROLL_IDLE_MIN_MS)
                && settle_delay <= Duration::from_millis(SCROLL_IDLE_MAX_MS)
        );
        let t_settled = t_slow_3 + settle_delay;

        // Settled frame 1: drains 6 items, visible keys VIS_4 & VIS_5 first!
        let (ps1, ms1) = thumbs.promote_ready_batch_at(
            t_settled,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(ps1, MAX_IDLE_GPU_UPLOADS_PER_FRAME);
        assert!(ms1, "remaining 3 items should schedule follow-up frame");
        assert!(thumbs.has_exact_pdf_thumb("VIS_4", 48.0));
        assert!(thumbs.has_exact_pdf_thumb("VIS_5", 48.0));

        // Settled frame 2: drains remaining 3 items (2 off-screen PDFs + 1 favicon).
        let (ps2, ms2) = thumbs.promote_ready_batch_at(
            t_settled,
            MAX_IDLE_GPU_UPLOADS_PER_FRAME,
            test_budget,
        );
        assert_eq!(ps2, 3);
        assert!(!ms2);
        assert!(thumbs.cached_site_favicon("nature.com").is_some());
    }
}
