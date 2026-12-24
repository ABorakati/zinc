//! Add-time pre-warm of website favicons into the disk cache that the card view reads.
//!
//! `zn-ui-list::card_thumbs` reads `{cache}/site-favicons-v1/{host}.png` before it fetches a
//! favicon itself. When an item is saved (browser connector, identifier lookup),
//! [`prewarm_favicon_for_url`] fetches the icon on a small background pool, so the new card shows
//! the icon on its first paint. The cache path, host rules and PNG checks here match
//! `card_thumbs.rs` byte for byte. On `wasm32` the pre-warm does nothing.

use std::sync::atomic::{AtomicBool, Ordering};

/// Off in this crate's unit tests, so the connector route tests never reach the network.
static PREWARM_ENABLED: AtomicBool = AtomicBool::new(!cfg!(test));

/// Turn add-time favicon fetches on or off (the app mirrors its "fetch site icons" card setting).
pub fn set_prewarm_enabled(enabled: bool) {
    PREWARM_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Non-blocking background pre-warm of a website favicon PNG into the shared
/// `{cache}/site-favicons-v1/{host}.png` disk cache read by `zn-ui-list::card_thumbs`.
///
/// `page_url`: item's webpage URL (takes priority for host extraction).
/// `doi`: optional DOI used to infer publisher host when `page_url` is absent or `doi.org`.
/// `favicon_url`: optional forwarded browser `tab.favIconUrl` (`https://`, `http://`, or
/// `data:image/png;base64,...` up to 64 KiB) tried BEFORE direct host / `s2/favicons` probes.
pub fn prewarm_favicon_for_url(
    page_url: Option<&str>,
    doi: Option<&str>,
    favicon_url: Option<&str>,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (page_url, doi, favicon_url);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if PREWARM_ENABLED.load(Ordering::Relaxed)
            && std::env::var("ZN_OFFLINE").as_deref() != Ok("1")
        {
            native::prewarm(page_url, doi, favicon_url);
        }
    }
}

/// Resolve the website hostname for an item's URL or DOI (matching `zn-ui-list::card_thumbs`
/// and the disk cache key). Works identically on native and `wasm32`.
pub fn resolve_favicon_host(page_url: Option<&str>, doi: Option<&str>) -> Option<String> {
    resolve_host(page_url, doi)
}

/// Return the cached favicon PNG path on disk for `(page_url, doi)` if already downloaded.
#[cfg(not(target_arch = "wasm32"))]
pub fn cached_favicon_path(
    page_url: Option<&str>,
    doi: Option<&str>,
) -> Option<std::path::PathBuf> {
    let host = resolve_host(page_url, doi)?;
    let path = native::favicon_cache_path(&host);
    path.is_file().then_some(path)
}

/// Whether the fetch that [`prewarm_favicon_for_url`] started for `(page_url, doi)` has ended, with
/// or without an icon. An item without a site has nothing to fetch.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_is_over(page_url: Option<&str>, doi: Option<&str>) -> bool {
    resolve_host(page_url, doi).is_none_or(|host| native::fetch_is_over(&host))
}

/// The disk cache file `card_thumbs` reads for `host`: `{cache}/site-favicons-v1/{safe_host}.png`.
#[cfg(not(target_arch = "wasm32"))]
pub fn cache_path_for_host(host: &str) -> std::path::PathBuf {
    native::favicon_cache_path(host)
}

/// The host `card_thumbs` shows for an item: the page URL's host, or the publisher of its DOI
/// when the URL is missing or a DOI resolver.
fn resolve_host(page_url: Option<&str>, doi: Option<&str>) -> Option<String> {
    let doi = doi.and_then(clean_doi_str);
    if let Some(raw) = page_url.map(str::trim).filter(|s| !s.is_empty())
        && let Some(host) = extract_host(raw)
    {
        if !is_doi_resolver_host(&host) {
            return Some(host);
        }
        return Some(
            extract_doi_from_url(raw)
                .or(doi)
                .as_deref()
                .and_then(infer_publisher_host_from_doi)
                .map_or(host, str::to_owned),
        );
    }
    let doi = doi?;
    Some(
        infer_publisher_host_from_doi(&doi)
            .unwrap_or("doi.org")
            .to_owned(),
    )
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
        // Bracketed IPv6 literal — not a domain we can fetch.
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

#[cfg(not(target_arch = "wasm32"))]
mod native {
    #[cfg(test)]
    pub(super) use super::infer_publisher_host_from_doi;
    pub(super) use super::{extract_host, resolve_host};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;

    /// Standard 8-byte PNG file signature.
    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    /// Largest favicon stored (and read from the network), as in `card_thumbs`.
    const MAX_FAVICON_BYTES: usize = 128 * 1024;
    /// Largest image side `card_thumbs` decodes from the cache.
    const MAX_IMAGE_DIM: u32 = 1024;
    const FAVICON_TIMEOUT_SECS: u64 = 3;
    const DATA_URL_PREFIX: &str = "data:image/png;base64,";
    /// Longest base64 payload accepted in a forwarded `data:` favicon URL.
    const MAX_DATA_URL_B64: usize = 96 * 1024;
    const MAX_ATTEMPTED_HOSTS: usize = 512;
    const PREWARM_CACHE_ESTIMATED_HOSTS: usize = 512;
    const PREWARM_CACHE_MAX_BYTES: u64 = 256 * 1024;
    const QUEUE_CAPACITY: usize = 64;
    const WORKERS: usize = 2;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FaviconPrewarmState {
        /// Cached on disk (already existed or fetched and saved).
        Warmed,
        /// Fetch attempted and no valid PNG favicon could be saved.
        Unavailable,
    }

    #[derive(Clone, Default)]
    struct FaviconHostWeighter;

    impl quick_cache::Weighter<String, FaviconPrewarmState> for FaviconHostWeighter {
        fn weight(&self, key: &String, _val: &FaviconPrewarmState) -> u64 {
            key.len()
                .saturating_add(std::mem::size_of::<FaviconPrewarmState>())
                .max(1) as u64
        }
    }

    type HostPrewarmCache =
        quick_cache::sync::Cache<String, FaviconPrewarmState, FaviconHostWeighter>;

    struct Job {
        host: String,
        favicon_url: Option<String>,
    }

    pub(super) fn prewarm(page_url: Option<&str>, doi: Option<&str>, favicon_url: Option<&str>) {
        let Some(host) = resolve_host(page_url, doi) else {
            return;
        };
        if !is_fetchable_host(&host) {
            return;
        }
        // Fast path: skip filesystem `stat()` and queue locks for already checked/warmed hosts.
        if PREWARM_CACHE.contains_key(host.as_str()) {
            return;
        }
        if !mark_attempted(&host) {
            return;
        }
        if favicon_cache_path(&host).exists() {
            PREWARM_CACHE.insert(host.clone(), FaviconPrewarmState::Warmed);
            forget_attempt(&host);
            return;
        }
        let favicon_url = favicon_url
            .map(str::trim)
            .filter(|u| !u.is_empty() && u.len() <= DATA_URL_PREFIX.len() + MAX_DATA_URL_B64)
            .map(str::to_owned);
        let Some(tx) = QUEUE.as_ref() else {
            forget_attempt(&host);
            return;
        };
        match tx.try_send(Job { host, favicon_url }) {
            Ok(()) => {}
            Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => {
                log::debug!("favicon_cache: pre-warm queue full, skipped {}", job.host);
                forget_attempt(&job.host);
            }
        }
    }

    pub(super) fn fetch_is_over(host: &str) -> bool {
        !is_fetchable_host(host) || PREWARM_CACHE.contains_key(host)
    }

    /// Byte-bounded S3-FIFO cache of recently checked/warmed hosts (256 KiB budget) avoiding
    /// repeated `stat()` syscalls and providing singleflight deduplication across workers.
    static PREWARM_CACHE: LazyLock<HostPrewarmCache> = LazyLock::new(|| {
        quick_cache::sync::Cache::with_weighter(
            PREWARM_CACHE_ESTIMATED_HOSTS,
            PREWARM_CACHE_MAX_BYTES,
            FaviconHostWeighter,
        )
    });
    /// Hosts queued (or fetched) in this process; capped at [`MAX_ATTEMPTED_HOSTS`].
    static ATTEMPTED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    /// Two workers draining a bounded queue; `None` when no worker thread could start.
    static QUEUE: LazyLock<Option<SyncSender<Job>>> = LazyLock::new(start_workers);

    /// `true` when `host` was not queued before (the caller now owns its pre-warm).
    fn mark_attempted(host: &str) -> bool {
        let Ok(mut set) = ATTEMPTED.lock() else {
            return false;
        };
        if set.contains(host) {
            return false;
        }
        if set.len() >= MAX_ATTEMPTED_HOSTS {
            set.clear();
        }
        set.insert(host.to_owned())
    }

    fn forget_attempt(host: &str) {
        if let Ok(mut set) = ATTEMPTED.lock() {
            set.remove(host);
        }
    }

    fn start_workers() -> Option<SyncSender<Job>> {
        let (tx, rx) = sync_channel::<Job>(QUEUE_CAPACITY);
        let rx = Arc::new(Mutex::new(rx));
        let mut started = 0;
        for idx in 0..WORKERS {
            let rx = Arc::clone(&rx);
            match std::thread::Builder::new()
                .name(format!("zn-favicon-prewarm-{idx}"))
                .spawn(move || worker_loop(&rx))
            {
                Ok(_) => started += 1,
                Err(err) => log::debug!("favicon_cache: could not start a pre-warm worker: {err}"),
            }
        }
        (started > 0).then_some(tx)
    }

    fn worker_loop(rx: &Mutex<Receiver<Job>>) {
        loop {
            let job = {
                let Ok(guard) = rx.lock() else {
                    return;
                };
                match guard.recv() {
                    Ok(job) => job,
                    Err(_) => return,
                }
            };
            run_job(&job);
        }
    }

    /// Execute `fetch_and_store` at most once across concurrent calls for the same `host`,
    /// coalescing waiters via `quick_cache::sync::Cache::get_or_insert_with`.
    fn prewarm_host_singleflight<F>(
        cache: &HostPrewarmCache,
        host: &str,
        fetch_and_store: F,
    ) -> FaviconPrewarmState
    where
        F: FnOnce() -> FaviconPrewarmState,
    {
        match cache.get_or_insert_with(
            host,
            || -> Result<FaviconPrewarmState, std::convert::Infallible> { Ok(fetch_and_store()) },
        ) {
            Ok(state) => state,
            Err(never) => match never {},
        }
    }

    fn fetch_and_save_favicon(job: &Job) -> FaviconPrewarmState {
        let path = favicon_cache_path(&job.host);
        if path.exists() {
            return FaviconPrewarmState::Warmed;
        }
        if let Some(png) = job.favicon_url.as_deref().and_then(fetch_forwarded_favicon) {
            save_bytes_atomic(&path, &png);
            return FaviconPrewarmState::Warmed;
        }
        let agent = http_agent(true);
        let host = &job.host;
        let candidates = [
            format!("https://{host}/apple-touch-icon.png"),
            format!("https://{host}/favicon.png"),
            format!("https://{host}/favicon.ico"),
            format!("https://www.google.com/s2/favicons?domain={host}&sz=64"),
        ];
        for url in candidates {
            if let Some(png) = fetch_png(&agent, &url) {
                save_bytes_atomic(&path, &png);
                return FaviconPrewarmState::Warmed;
            }
        }
        FaviconPrewarmState::Unavailable
    }

    fn run_job(job: &Job) {
        prewarm_host_singleflight(&PREWARM_CACHE, &job.host, || fetch_and_save_favicon(job));
        forget_attempt(&job.host);
    }

    fn http_agent(follow_redirects: bool) -> ureq::Agent {
        let mut config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(FAVICON_TIMEOUT_SECS)))
            .user_agent("Zinc/0.1");
        if !follow_redirects {
            config = config.max_redirects(0);
        }
        ureq::Agent::new_with_config(config.build())
    }

    /// A browser-forwarded `tab.favIconUrl`: an inline PNG `data:` URL, or an `http(s)` URL on a
    /// public host. The network fetch follows no redirects, so a page cannot bounce it to a
    /// private address.
    pub(super) fn fetch_forwarded_favicon(url: &str) -> Option<Vec<u8>> {
        if url
            .get(..DATA_URL_PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(DATA_URL_PREFIX))
        {
            return decode_png_data_url(url);
        }
        if !is_forwardable_favicon_url(url) {
            return None;
        }
        fetch_png(&http_agent(false), url)
    }

    /// Only `http(s)` URLs whose host passes [`is_fetchable_host`] (no `file:`, `chrome:`,
    /// `javascript:`, loopback, private or IP-literal hosts).
    pub(super) fn is_forwardable_favicon_url(url: &str) -> bool {
        let lower = url.trim().to_ascii_lowercase();
        (lower.starts_with("https://") || lower.starts_with("http://"))
            && extract_host(url).is_some_and(|host| is_fetchable_host(&host))
    }

    pub(super) fn decode_png_data_url(url: &str) -> Option<Vec<u8>> {
        let payload = url.get(DATA_URL_PREFIX.len()..)?;
        if payload.len() > MAX_DATA_URL_B64 {
            return None;
        }
        let bytes = zn_base::util::base64::decode_base64(payload).ok()?;
        is_cacheable_png(&bytes).then_some(bytes)
    }

    fn fetch_png(agent: &ureq::Agent, url: &str) -> Option<Vec<u8>> {
        let resp = agent.get(url).call().ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body = resp
            .into_body()
            .with_config()
            .limit(MAX_FAVICON_BYTES as u64)
            .read_to_vec()
            .ok()?;
        png_from_icon_bytes(body)
    }

    /// A PNG body as-is, or the PNG embedded in a `.ico` container.
    pub(super) fn png_from_icon_bytes(body: Vec<u8>) -> Option<Vec<u8>> {
        if body.starts_with(PNG_MAGIC) {
            return is_cacheable_png(&body).then_some(body);
        }
        let png = extract_ico_png(&body)?;
        is_cacheable_png(png).then(|| png.to_vec())
    }

    /// PNG signature, an `IHDR` header and a size `card_thumbs` accepts (1..=1024 px a side,
    /// at most 128 KiB).
    pub(super) fn is_cacheable_png(bytes: &[u8]) -> bool {
        if bytes.len() > MAX_FAVICON_BYTES || bytes.len() < 24 || !bytes.starts_with(PNG_MAGIC) {
            return false;
        }
        if &bytes[12..16] != b"IHDR" {
            return false;
        }
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        (1..=MAX_IMAGE_DIM).contains(&width) && (1..=MAX_IMAGE_DIM).contains(&height)
    }

    // Host and DOI resolution helpers live at module scope above so `wasm32` shares them too.

    /// Extract an embedded PNG payload from a Windows `.ico` container. Prefers entries closest
    /// to 64×64 px.
    pub(super) fn extract_ico_png(ico: &[u8]) -> Option<&[u8]> {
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
                u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]])
                    as usize;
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
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, payload));
            }
        }

        best.map(|(_, payload)| payload)
    }

    pub(super) fn is_fetchable_host(host: &str) -> bool {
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

    pub(super) fn sanitize_cache_token(raw: &str) -> String {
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

    fn env_value(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.trim().is_empty())
    }

    /// `card_thumbs::cache_root_dir(None)`: `XDG_CACHE_HOME`, then `LOCALAPPDATA`, then
    /// `HOME/.cache`, each with a `zinc` folder; the temp folder last.
    pub(super) fn cache_root_from(
        xdg_cache_home: Option<String>,
        local_app_data: Option<String>,
        home: Option<String>,
    ) -> PathBuf {
        if let Some(xdg) = xdg_cache_home {
            return PathBuf::from(xdg).join("zinc");
        }
        if let Some(local) = local_app_data {
            return PathBuf::from(local).join("zinc");
        }
        if let Some(home) = home {
            return PathBuf::from(home).join(".cache").join("zinc");
        }
        std::env::temp_dir().join("zinc-cache")
    }

    pub(super) fn cache_root_dir() -> PathBuf {
        cache_root_from(
            env_value("XDG_CACHE_HOME"),
            env_value("LOCALAPPDATA"),
            env_value("HOME"),
        )
    }

    pub(super) fn favicon_cache_path(host: &str) -> PathBuf {
        let safe_host = sanitize_cache_token(host);
        cache_root_dir()
            .join("site-favicons-v1")
            .join(format!("{safe_host}.png"))
    }

    fn save_bytes_atomic(path: &Path, bytes: &[u8]) {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            log::debug!(
                "favicon_cache: failed to create cache dir {}: {err}",
                parent.display()
            );
            return;
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        // Distinct from the `tmp.{seq}.png` names `card_thumbs` uses in the same folder.
        let tmp_path = path.with_extension(format!("prewarm.{}.{seq}.tmp", std::process::id()));
        if let Err(err) = std::fs::write(&tmp_path, bytes) {
            log::debug!(
                "favicon_cache: failed to write cache file {}: {err}",
                tmp_path.display()
            );
            return;
        }
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            log::debug!(
                "favicon_cache: cache rename skipped ({}): {err}",
                path.display()
            );
            if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
                log::debug!(
                    "favicon_cache: failed to clean temp file {}: {rm_err}",
                    tmp_path.display()
                );
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A PNG header with an `IHDR` chunk for a `w`×`h` image (enough for the checks here).
        fn png(w: u32, h: u32) -> Vec<u8> {
            let mut out = PNG_MAGIC.to_vec();
            out.extend_from_slice(&13u32.to_be_bytes());
            out.extend_from_slice(b"IHDR");
            out.extend_from_slice(&w.to_be_bytes());
            out.extend_from_slice(&h.to_be_bytes());
            out.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
            out
        }

        fn base64(bytes: &[u8]) -> String {
            zn_base::util::base64::encode_base64(bytes)
        }

        /// An `.ico` file whose entries are `(width byte, payload)`.
        fn ico(entries: &[(u8, &[u8])]) -> Vec<u8> {
            let mut out = vec![0, 0, 1, 0];
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            let mut offset = 6 + entries.len() * 16;
            for (width, payload) in entries {
                out.extend_from_slice(&[*width, *width, 0, 0, 1, 0, 32, 0]);
                out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                out.extend_from_slice(&(offset as u32).to_le_bytes());
                offset += payload.len();
            }
            for (_, payload) in entries {
                out.extend_from_slice(payload);
            }
            out
        }

        #[test]
        fn cache_path_matches_card_thumbs_layout() {
            let root = cache_root_from(Some("/x/cache".into()), Some("/y".into()), None);
            assert_eq!(root, PathBuf::from("/x/cache").join("zinc"));
            let root = cache_root_from(None, Some("C:/Users/a/AppData/Local".into()), None);
            assert_eq!(root, PathBuf::from("C:/Users/a/AppData/Local").join("zinc"));
            let root = cache_root_from(None, None, Some("/home/a".into()));
            assert_eq!(root, PathBuf::from("/home/a").join(".cache").join("zinc"));
            assert_eq!(
                cache_root_from(None, None, None),
                std::env::temp_dir().join("zinc-cache")
            );

            assert_eq!(
                crate::favicon_cache::cache_path_for_host("www.nature.com"),
                cache_root_dir()
                    .join("site-favicons-v1")
                    .join("www.nature.com.png")
            );
            assert_eq!(sanitize_cache_token("a/b:c"), "a_b_c");
            assert_eq!(sanitize_cache_token(".."), "item");
            assert_eq!(sanitize_cache_token("..evil..com."), "item");
        }

        #[test]
        fn host_comes_from_the_page_url_then_the_doi_publisher() {
            let host = |url: Option<&str>, doi: Option<&str>| resolve_host(url, doi);
            assert_eq!(
                host(Some("https://User@WWW.Nature.com:443/articles/x?y#z"), None).as_deref(),
                Some("www.nature.com")
            );
            assert_eq!(
                host(Some("example.org/page"), None).as_deref(),
                Some("example.org")
            );
            // A DOI resolver URL names the publisher of the DOI in its path.
            assert_eq!(
                host(Some("https://doi.org/10.1002/abc.123"), None).as_deref(),
                Some("onlinelibrary.wiley.com")
            );
            // ... or of the item's DOI.
            assert_eq!(
                host(
                    Some("https://dx.doi.org/"),
                    Some("10.1016/j.cell.2020.01.001")
                )
                .as_deref(),
                Some("sciencedirect.com")
            );
            // Unknown prefix: the resolver host stays.
            assert_eq!(
                host(Some("https://doi.org/10.9999/x"), None).as_deref(),
                Some("doi.org")
            );
            for (doi, expected) in [
                ("10.1111/j.1", "onlinelibrary.wiley.com"),
                ("doi:10.1038/nature1", "nature.com"),
                ("https://doi.org/10.48550/arXiv.2101.00001", "arxiv.org"),
                ("10.1007/s1", "link.springer.com"),
                ("10.1371/journal.pone.1", "journals.plos.org"),
                ("10.9999/unknown", "doi.org"),
            ] {
                assert_eq!(host(None, Some(doi)).as_deref(), Some(expected), "{doi}");
            }
            assert_eq!(host(None, Some("not a doi")), None);
            assert_eq!(host(Some("   "), None), None);
            assert_eq!(
                infer_publisher_host_from_doi("10.1109/5.771073"),
                Some("ieeexplore.ieee.org")
            );
        }

        #[test]
        fn png_data_urls_decode_and_bad_ones_are_rejected() {
            let good = png(32, 32);
            let url = format!("{DATA_URL_PREFIX}{}", base64(&good));
            assert_eq!(decode_png_data_url(&url), Some(good.clone()));
            assert_eq!(fetch_forwarded_favicon(&url), Some(good));
            let upper = format!("DATA:IMAGE/PNG;BASE64,{}", base64(&png(16, 16)));
            assert_eq!(fetch_forwarded_favicon(&upper), Some(png(16, 16)));

            // Not a PNG.
            let gif = format!("{DATA_URL_PREFIX}{}", base64(b"GIF89a-not-a-png-at-all!"));
            assert_eq!(decode_png_data_url(&gif), None);
            // Not base64.
            assert_eq!(
                decode_png_data_url(&format!("{DATA_URL_PREFIX}@@@@****")),
                None
            );
            // Too large an image or payload.
            let huge = format!("{DATA_URL_PREFIX}{}", base64(&png(4096, 16)));
            assert_eq!(decode_png_data_url(&huge), None);
            let mut long = png(16, 16);
            long.resize(MAX_FAVICON_BYTES + 1, 0);
            let long = format!("{DATA_URL_PREFIX}{}", base64(&long));
            assert_eq!(decode_png_data_url(&long), None);
        }

        #[test]
        fn forwarded_favicon_urls_must_be_public_http() {
            for url in [
                "file:///etc/passwd",
                "chrome://favicon/https://example.org",
                "javascript:alert(1)",
                "http://localhost/favicon.ico",
                "http://127.0.0.1/favicon.ico",
                "https://192.168.1.1/x.png",
                "https://[::1]/x.png",
                "https://printer.local/x.png",
                "ftp://example.org/favicon.ico",
            ] {
                assert!(!is_forwardable_favicon_url(url), "{url}");
                assert_eq!(fetch_forwarded_favicon(url), None, "{url}");
            }
            assert!(is_forwardable_favicon_url(
                "https://www.nature.com/favicon.ico"
            ));
            assert!(is_forwardable_favicon_url("HTTP://example.org/icon.png"));
            assert!(!is_fetchable_host("localhost"));
            assert!(!is_fetchable_host("10.0.0.1"));
            assert!(is_fetchable_host("arxiv.org"));
        }

        #[test]
        fn ico_files_yield_the_embedded_png_closest_to_64px() {
            let small = png(16, 16);
            let medium = png(64, 64);
            let file = ico(&[
                (16, small.as_slice()),
                (64, medium.as_slice()),
                (0, &b"BMP-not-png"[..]),
            ]);
            assert_eq!(extract_ico_png(&file), Some(medium.as_slice()));
            assert_eq!(png_from_icon_bytes(file), Some(medium.clone()));
            assert_eq!(png_from_icon_bytes(medium.clone()), Some(medium));

            // Only bitmap entries, a truncated directory, or a bad header: nothing.
            assert_eq!(
                extract_ico_png(&ico(&[(32, &b"BMPDATA-BMPDATA"[..])])),
                None
            );
            assert_eq!(extract_ico_png(&[0, 0, 1, 0, 9, 0]), None);
            assert_eq!(extract_ico_png(&[1, 0, 1, 0, 1, 0]), None);
            assert_eq!(png_from_icon_bytes(b"<html>".to_vec()), None);
        }

        #[test]
        fn repeated_hosts_are_queued_once() {
            let host = "dedupe-test.example.org";
            assert!(mark_attempted(host));
            assert!(!mark_attempted(host));
            forget_attempt(host);
            assert!(mark_attempted(host));
            forget_attempt(host);
        }

        #[test]
        fn concurrent_prewarm_singleflight_deduplicates_same_host() {
            use quick_cache::Weighter as _;
            use std::sync::Barrier;
            use std::sync::atomic::AtomicUsize;

            assert!(FaviconHostWeighter.weight(&String::new(), &FaviconPrewarmState::Warmed) >= 1);

            let cache = quick_cache::sync::Cache::with_weighter(64, 64 * 1024, FaviconHostWeighter);
            let fetches = AtomicUsize::new(0);
            let threads = 8;
            let barrier = Barrier::new(threads);

            let cache_ref = &cache;
            let fetches_ref = &fetches;
            let barrier_ref = &barrier;

            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(threads);
                for _ in 0..threads {
                    handles.push(s.spawn(move || {
                        barrier_ref.wait();
                        prewarm_host_singleflight(cache_ref, "pubmed.ncbi.nlm.nih.gov", || {
                            fetches_ref.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(25));
                            FaviconPrewarmState::Warmed
                        })
                    }));
                }
                for h in handles {
                    assert_eq!(
                        h.join().expect("worker thread"),
                        FaviconPrewarmState::Warmed
                    );
                }
            });
            assert_eq!(
                fetches.load(Ordering::SeqCst),
                1,
                "concurrent pre-warms for the same host must coalesce into one fetch"
            );

            // Subsequent lookup hits cache without re-running the loader.
            let again = prewarm_host_singleflight(&cache, "pubmed.ncbi.nlm.nih.gov", || {
                fetches.fetch_add(1, Ordering::SeqCst);
                FaviconPrewarmState::Unavailable
            });
            assert_eq!(again, FaviconPrewarmState::Warmed);
            assert_eq!(fetches.load(Ordering::SeqCst), 1);

            // A distinct host fetches independently and caches Unavailable.
            let other = prewarm_host_singleflight(&cache, "nature.com", || {
                fetches.fetch_add(1, Ordering::SeqCst);
                FaviconPrewarmState::Unavailable
            });
            assert_eq!(other, FaviconPrewarmState::Unavailable);
            assert_eq!(fetches.load(Ordering::SeqCst), 2);
            assert!(cache.contains_key("nature.com"));
        }
    }
}
