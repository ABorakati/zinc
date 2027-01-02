//! Blocking `ureq` 3.x implementation of `zn_base::traits::HttpBackend` plus small HTTP helpers.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use serde::Deserialize as _;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use ureq::Agent;
#[cfg(not(target_arch = "wasm32"))]
use ureq::config::Config;
#[cfg(not(target_arch = "wasm32"))]
use ureq::http::{Method, Request as HttpCrateRequest, Uri};
#[cfg(not(target_arch = "wasm32"))]
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
#[cfg(not(target_arch = "wasm32"))]
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{
    HttpBackend, HttpRequest, HttpResponse, receive_stream_buffered, send_stream_buffered,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::netguard::{
    ParsedUrl, SystemResolver, is_loopback_or_unspecified, is_private_address, normalize_host,
    send_public_trusting,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::{DirInput, config_dir, config_dir_override};

#[cfg(not(target_arch = "wasm32"))]
use crate::fulltext_sources::FullTextSettings;
#[cfg(not(target_arch = "wasm32"))]
use crate::proxies::{ProxyConfig, ProxyRule};

/// Default response body cap (64 MiB) for outbound HTTP calls.
#[cfg(not(target_arch = "wasm32"))]
const MAX_RESPONSE_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// Response body cap (1 GiB) for syncing: attachment files can be large.
#[cfg(not(target_arch = "wasm32"))]
const MAX_SYNC_BODY_BYTES: u64 = 1024 * 1024 * 1024;

/// How long a server may be silent while syncing before Zinc gives up on the connection.
///
/// This happened with a real library: a download stopped halfway, on a connection that stayed open
/// but brought no more data. The server answered new requests in 0.2 s, but Zinc kept waiting for
/// this one, because only the time for the whole file was limited (30 minutes).
#[cfg(not(target_arch = "wasm32"))]
const SYNC_SILENCE_LIMIT: Duration = Duration::from_secs(30);

/// Synchronous `HttpBackend` powered by `ureq` 3.x.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct UreqHttpBackend {
    agent: Agent,
    user_agent: String,
    /// Set for a public-only backend: every request and redirect goes through
    /// [`send_public_trusting`] with these hosts.
    public_only: Option<Trusted>,
    max_body_bytes: u64,
    /// See [`UreqHttpBackend::with_silence_limit`].
    silence_limit: Option<Duration>,
}

/// The local hosts a public-only backend still reaches: those the person named in Zinc.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
enum Trusted {
    /// Read from the settings when needed, so a change takes effect at once.
    Settings,
    #[cfg(test)]
    Fixed(Vec<String>),
}

#[cfg(not(target_arch = "wasm32"))]
impl Trusted {
    fn hosts(&self) -> Vec<String> {
        match self {
            // tests never read the real settings
            Self::Settings if cfg!(test) => Vec::new(),
            Self::Settings => zinc_config_dir().map_or_else(Vec::new, |dir| configured_hosts(&dir)),
            #[cfg(test)]
            Self::Fixed(hosts) => hosts.clone(),
        }
    }
}

/// The folder that holds `prefs.json` and `proxies.json`.
#[cfg(not(target_arch = "wasm32"))]
fn zinc_config_dir() -> Option<PathBuf> {
    config_dir_override().or_else(|| {
        let base = config_dir(&DirInput::default());
        (!base.is_empty()).then(|| Path::new(&base).join("zotero-next-gpui"))
    })
}

/// The hosts typed into Zinc's settings that pages and PDFs are fetched through: the library
/// proxy rules, the institution's proxy address and the OpenURL resolver.
#[cfg(not(target_arch = "wasm32"))]
fn configured_hosts(config_dir: &Path) -> Vec<String> {
    /// The host of an address; a proxy template names the proxy server.
    fn host_of(address: &str) -> Option<String> {
        let address = address.trim();
        if address.is_empty() {
            return None;
        }
        let host = ProxyRule::proxy_host(address).or_else(|| {
            let url = if address.contains("://") {
                address.to_owned()
            } else {
                format!("https://{address}")
            };
            ParsedUrl::parse(&url).ok().map(|url| url.hostname)
        })?;
        let host = normalize_host(&host);
        (!host.is_empty()).then_some(host)
    }
    let mut hosts = Vec::new();
    if let Some(prefs) = std::fs::read(config_dir.join("prefs.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    {
        hosts.extend(prefs["openurl_resolver"].as_str().and_then(host_of));
        if let Ok(settings) = FullTextSettings::deserialize(&prefs["fulltext_settings"])
            && let Some(prefix) = settings
                .configured_institution()
                .and_then(|institution| institution.proxy_prefix.as_deref())
        {
            hosts.extend(host_of(prefix));
        }
    }
    let proxies = ProxyConfig::load(config_dir);
    if proxies.enabled {
        hosts.extend(proxies.proxies.iter().filter_map(|rule| host_of(&rule.scheme)));
    }
    hosts
}

/// Whether `url` is on a host the person named in Zinc's settings.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_configured_address(url: &str) -> bool {
    ParsedUrl::parse(url).is_ok_and(|url| {
        matches!(url.scheme.as_str(), "http" | "https")
            && Trusted::Settings
                .hosts()
                .contains(&normalize_host(&url.hostname))
    })
}

/// The browser build reads no settings file.
#[cfg(target_arch = "wasm32")]
pub fn is_configured_address(_url: &str) -> bool {
    false
}

/// Looks names up as usual, then refuses local and private addresses, except for the hosts the
/// person named, which may be anywhere but on this computer. The connection goes to the
/// addresses checked here, so a name cannot answer differently for the check and the
/// connection.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct PublicAddresses(Trusted);

#[cfg(not(target_arch = "wasm32"))]
impl Resolver for PublicAddresses {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        // A proxy is the person's own setting, and is usually on their own network.
        let is_proxy = config.proxy().is_some_and(|p| uri.host() == Some(p.host()));
        if !is_proxy
            && addresses.iter().any(|a| is_private_address(&a.ip().to_string()))
            && (addresses
                .iter()
                .any(|a| is_loopback_or_unspecified(&a.ip().to_string()))
                || !uri
                    .host()
                    .is_some_and(|host| self.0.hosts().contains(&normalize_host(host))))
        {
            return Err(ureq::Error::Io(std::io::Error::other(
                "the address is on this computer or the local network",
            )));
        }
        Ok(addresses)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for UreqHttpBackend {
    fn default() -> Self {
        Self::new(0, Duration::from_secs(30))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl UreqHttpBackend {
    /// Create a new `UreqHttpBackend`.
    ///
    /// - `max_redirects`: `0` disables automatic redirect following (matching Zotero Web API file
    ///   sync expectations); positive values follow up to `max_redirects` redirects.
    /// - `default_timeout`: fallback global timeout when `HttpRequest.timeout_ms` is `None`.
    pub fn new(max_redirects: u32, default_timeout: Duration) -> Self {
        Self::with_methods(max_redirects, default_timeout, false)
    }

    fn with_methods(max_redirects: u32, default_timeout: Duration, webdav_methods: bool) -> Self {
        let config = Agent::config_builder()
            .allow_non_standard_methods(webdav_methods)
            .http_status_as_error(false)
            .max_redirects(max_redirects)
            .max_redirects_will_error(false)
            .timeout_global(Some(default_timeout))
            .build();
        Self {
            agent: Agent::new_with_config(config),
            user_agent: format!("Zinc/{}", env!("CARGO_PKG_VERSION")),
            public_only: None,
            max_body_bytes: MAX_RESPONSE_BODY_BYTES,
            silence_limit: None,
        }
    }

    /// A backend for addresses that come from web pages or from requests to the local server:
    /// only public `http`/`https` hosts and the ones named in Zinc's settings, checked at every
    /// redirect, so a page cannot point Zinc at this computer or the local network.
    pub fn public_web() -> Self {
        Self::public_web_with(Trusted::Settings)
    }

    fn public_web_with(trusted: Trusted) -> Self {
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_global(Some(Duration::from_secs(15)))
            .build();
        Self {
            agent: Agent::with_parts(
                config,
                DefaultConnector::default(),
                PublicAddresses(trusted.clone()),
            ),
            user_agent: format!("Zinc/{}", env!("CARGO_PKG_VERSION")),
            public_only: Some(trusted),
            max_body_bytes: MAX_RESPONSE_BODY_BYTES,
            silence_limit: None,
        }
    }

    /// Create a backend configured for general web/OA lookups (follows redirects).
    pub fn web() -> Self {
        Self::new(8, Duration::from_secs(15))
    }

    /// Create a backend configured for Zotero Web API v3 (manual redirect handling).
    /// Also used for the attachment files, on zotero.org or a WebDAV server, so it accepts large
    /// answers and sends WebDAV's methods.
    pub fn zotero_api() -> Self {
        Self {
            max_body_bytes: MAX_SYNC_BODY_BYTES,
            ..Self::with_methods(0, Duration::from_secs(30), true)
        }
        .with_silence_limit(SYNC_SILENCE_LIMIT)
    }

    /// Gives up on a request when the connection cannot be made in this time, or when no data moves
    /// for this long. The time starts again whenever data moves, so a slow transfer is not cut off.
    ///
    /// Waiting for an answer is limited only for GET and PROPFIND: after an upload, a server may
    /// be silent while it stores the file.
    pub fn with_silence_limit(mut self, limit: Duration) -> Self {
        self.silence_limit = Some(limit);
        self
    }

    /// The time limits of one request.
    fn with_limits<B: ureq::AsSendBody>(
        &self,
        request: HttpCrateRequest<B>,
        timeout_ms: Option<u64>,
    ) -> HttpCrateRequest<B> {
        let read_limited = matches!(request.method().as_str(), "GET" | "PROPFIND");
        let mut config = self.agent.configure_request(request);
        if let Some(ms) = timeout_ms {
            config = config.timeout_global(Some(Duration::from_millis(ms)));
        }
        if let Some(limit) = self.silence_limit {
            config = config
                .timeout_connect(Some(limit))
                .timeout_per_write(Some(limit));
            if read_limited {
                config = config.timeout_per_read(Some(limit));
            }
        }
        config.build()
    }

    /// Borrow the underlying `ureq::Agent`.
    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    /// Streams an HTTP GET response directly to `dest` via a sibling `.part` file and atomic
    /// rename, enforcing `max_bytes` without buffering large payloads (such as ONNX models) in RAM.
    pub fn download_to_path(
        &self,
        url: &str,
        dest: &std::path::Path,
        max_bytes: u64,
        min_bytes: u64,
        timeout: Duration,
    ) -> CoreResult<u64> {
        use std::io::Read;

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CoreError::Io(format!("failed to create {}: {e}", parent.display())))?;
        }
        let http_req = HttpCrateRequest::builder()
            .method(Method::GET)
            .uri(url)
            .header("User-Agent", self.user_agent.as_str())
            .body(())
            .map_err(|e| CoreError::Io(format!("failed to build download request: {e}")))?;
        let http_req = self
            .agent
            .configure_request(http_req)
            .timeout_global(Some(timeout))
            .build();
        let resp = self
            .agent
            .run(http_req)
            .map_err(|e| CoreError::Io(format!("HTTP download failed for {url}: {e}")))?;
        let status = resp.status().as_u16();
        if !(200..=299).contains(&status) {
            return Err(CoreError::Io(format!(
                "HTTP {status} while downloading {url}"
            )));
        }

        let tmp = dest.with_extension("part");
        let write_result = (|| -> CoreResult<u64> {
            let mut file = std::fs::File::create(&tmp).map_err(|e| {
                CoreError::Io(format!("failed to create {}: {e}", tmp.display()))
            })?;
            let mut reader = resp
                .into_body()
                .into_reader()
                .take(max_bytes.saturating_add(1));
            let written = std::io::copy(&mut reader, &mut file)
                .map_err(|e| CoreError::Io(format!("stream download failed for {url}: {e}")))?;
            if written > max_bytes {
                return Err(CoreError::Io(format!(
                    "download from {url} exceeded limit of {max_bytes} bytes"
                )));
            }
            if written < min_bytes {
                return Err(CoreError::Io(format!(
                    "download from {url} was unexpectedly small ({written} bytes)"
                )));
            }
            file.sync_all().ok();
            Ok(written)
        })();

        match write_result {
            Ok(written) => {
                std::fs::rename(&tmp, dest).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    CoreError::Io(format!("failed to finalize {}: {e}", dest.display()))
                })?;
                Ok(written)
            }
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                Err(err)
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpBackend for UreqHttpBackend {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        match &self.public_only {
            Some(trusted) => send_public_trusting(
                req,
                &SystemResolver::default(),
                &OneHop(self),
                &trusted.hosts(),
            ),
            None => self.send_once(req),
        }
    }

    fn send_all(&self, reqs: Vec<HttpRequest>) -> Vec<CoreResult<HttpResponse>> {
        send_at_once(self, reqs)
    }

    fn send_stream(
        &self,
        req: HttpRequest,
        body: &mut dyn std::io::Read,
        content_length: u64,
    ) -> CoreResult<HttpResponse> {
        if self.public_only.is_some() {
            if content_length > self.max_body_bytes {
                return Err(self.too_large());
            }
            return send_stream_buffered(self, req, body, content_length);
        }
        self.send_stream_once(req, body, content_length)
    }

    fn receive_stream(
        &self,
        req: HttpRequest,
        sink: &mut dyn std::io::Write,
    ) -> CoreResult<HttpResponse> {
        if self.public_only.is_some() {
            return receive_stream_buffered(self, req, sink);
        }
        self.receive_stream_once(req, sink)
    }
}

/// Sends every request on its own thread. The caller decides how many it passes.
#[cfg(not(target_arch = "wasm32"))]
pub fn send_at_once<B: HttpBackend + Sync + ?Sized>(
    http: &B,
    mut reqs: Vec<HttpRequest>,
) -> Vec<CoreResult<HttpResponse>> {
    if reqs.len() < 2 {
        return reqs.pop().map(|req| http.send(req)).into_iter().collect();
    }
    std::thread::scope(|scope| {
        let threads: Vec<_> = reqs
            .into_iter()
            .map(|req| scope.spawn(move || http.send(req)))
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    })
}

/// One request of a public-only backend; [`send_public_trusting`] follows the redirects.
#[cfg(not(target_arch = "wasm32"))]
struct OneHop<'a>(&'a UreqHttpBackend);

#[cfg(not(target_arch = "wasm32"))]
impl HttpBackend for OneHop<'_> {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        self.0.send_once(req)
    }
}

/// Wraps a streamed request body so `ureq` cannot spin on early EOF or silently truncate trailing
/// bytes when sending a fixed `Content-Length`.
#[cfg(not(target_arch = "wasm32"))]
struct ExactLenReader<'a> {
    inner: &'a mut dyn std::io::Read,
    remaining: u64,
    eof_checked: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> ExactLenReader<'a> {
    fn new(inner: &'a mut dyn std::io::Read, expected_len: u64) -> Self {
        Self {
            inner,
            remaining: expected_len,
            eof_checked: false,
        }
    }

    fn check_eof(&mut self) -> std::io::Result<()> {
        if !self.eof_checked {
            self.eof_checked = true;
            let mut extra = [0u8; 1];
            if std::io::Read::read(self.inner, &mut extra)? > 0 {
                return Err(std::io::Error::other(
                    "request body longer than Content-Length",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::io::Read for ExactLenReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.check_eof()?;
            return Ok(0);
        }
        let cap = usize::try_from(self.remaining).unwrap_or(usize::MAX).min(buf.len());
        let n = std::io::Read::read(self.inner, &mut buf[..cap])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request body shorter than Content-Length",
            ));
        }
        self.remaining -= n as u64;
        if self.remaining == 0 {
            self.check_eof()?;
        }
        Ok(n)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl UreqHttpBackend {
    /// Not an I/O error: the connection is well, and trying again would not help.
    fn too_large(&self) -> CoreError {
        let megabytes = self.max_body_bytes / (1024 * 1024);
        CoreError::Unsupported(format!("the file is larger than {megabytes} MB"))
    }

    fn read_response(&self, resp: ureq::http::Response<ureq::Body>) -> CoreResult<HttpResponse> {
        let status = resp.status().as_u16();
        let mut headers = BTreeMap::new();
        for (name, val) in resp.headers() {
            if let Ok(val_str) = val.to_str() {
                headers.insert(name.as_str().to_owned(), val_str.to_owned());
            }
        }
        // Refused before it is transferred, where the server says how large it is.
        if resp.body().content_length().is_some_and(|size| size > self.max_body_bytes) {
            return Err(self.too_large());
        }
        let body = resp
            .into_body()
            .with_config()
            .limit(self.max_body_bytes)
            .read_to_vec()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => self.too_large(),
                e => CoreError::Io(format!("failed reading HTTP response body: {e}")),
            })?;

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn send_once(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let method = Method::from_bytes(req.method.as_bytes()).map_err(|e| {
            CoreError::InvalidInput(format!("invalid HTTP method {}: {e}", req.method))
        })?;

        let mut builder = HttpCrateRequest::builder().method(method).uri(req.url.as_str());
        let mut has_ua = false;
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            builder = builder.header(k.as_str(), v.as_str());
        }
        if !has_ua {
            builder = builder.header("User-Agent", self.user_agent.as_str());
        }

        let resp = if let Some(body) = req.body {
            let http_req = builder
                .body(body)
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            self.agent
                .run(self.with_limits(http_req, req.timeout_ms))
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        } else {
            let http_req = builder
                .body(())
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            self.agent
                .run(self.with_limits(http_req, req.timeout_ms))
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        };

        self.read_response(resp)
    }

    fn send_stream_once(
        &self,
        req: HttpRequest,
        body: &mut dyn std::io::Read,
        content_length: u64,
    ) -> CoreResult<HttpResponse> {
        let method = Method::from_bytes(req.method.as_bytes()).map_err(|e| {
            CoreError::InvalidInput(format!("invalid HTTP method {}: {e}", req.method))
        })?;

        let mut builder = HttpCrateRequest::builder().method(method).uri(req.url.as_str());
        let mut has_ua = false;
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("content-length") {
                continue;
            }
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            builder = builder.header(k.as_str(), v.as_str());
        }
        if !has_ua {
            builder = builder.header("User-Agent", self.user_agent.as_str());
        }
        builder = builder.header("Content-Length", content_length.to_string());

        let resp = if content_length == 0 {
            let mut extra = [0u8; 1];
            let n = std::io::Read::read(body, &mut extra)
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?;
            if n > 0 {
                return Err(CoreError::Io(
                    "HTTP request failed: request body longer than Content-Length".to_owned(),
                ));
            }
            let http_req = builder
                .body(&[][..])
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            let configured = self
                .agent
                .configure_request(self.with_limits(http_req, req.timeout_ms))
                .max_redirects(0)
                .build();
            self.agent
                .run(configured)
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        } else {
            // Setting `Content-Length` above tells `ureq` to stream directly from the reader
            // without chunked transfer encoding or buffering the payload in memory. Disabling
            // automatic redirects prevents `ureq` from re-sending a consumed stream on 307/308,
            // and `ExactLenReader` prevents spinning on early EOF or truncating extra bytes.
            let mut exact = ExactLenReader::new(body, content_length);
            let http_req = builder
                .body(ureq::SendBody::from_reader(&mut exact))
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            let configured = self
                .agent
                .configure_request(self.with_limits(http_req, req.timeout_ms))
                .max_redirects(0)
                .build();
            self.agent
                .run(configured)
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        };

        self.read_response(resp)
    }

    fn receive_stream_once(
        &self,
        req: HttpRequest,
        sink: &mut dyn std::io::Write,
    ) -> CoreResult<HttpResponse> {
        use std::io::Read as _;

        let method = Method::from_bytes(req.method.as_bytes()).map_err(|e| {
            CoreError::InvalidInput(format!("invalid HTTP method {}: {e}", req.method))
        })?;

        let mut builder = HttpCrateRequest::builder().method(method).uri(req.url.as_str());
        let mut has_ua = false;
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            builder = builder.header(k.as_str(), v.as_str());
        }
        if !has_ua {
            builder = builder.header("User-Agent", self.user_agent.as_str());
        }

        let resp = if let Some(body) = req.body {
            let http_req = builder
                .body(body)
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            self.agent
                .run(self.with_limits(http_req, req.timeout_ms))
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        } else {
            let http_req = builder
                .body(())
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            self.agent
                .run(self.with_limits(http_req, req.timeout_ms))
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        };

        let status = resp.status().as_u16();
        let mut headers = BTreeMap::new();
        for (name, val) in resp.headers() {
            if let Ok(val_str) = val.to_str() {
                headers.insert(name.as_str().to_owned(), val_str.to_owned());
            }
        }
        if resp.body().content_length().is_some_and(|size| size > self.max_body_bytes) {
            return Err(self.too_large());
        }

        if (200..300).contains(&status) {
            let limit = self.max_body_bytes;
            let mut reader = resp.into_body().into_reader().take(limit.saturating_add(1));
            let mut buf = vec![0u8; 65_536];
            let mut total = 0u64;
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| CoreError::Io(format!("failed reading HTTP response body: {e}")))?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > limit {
                    return Err(self.too_large());
                }
                std::io::Write::write_all(sink, &buf[..n])
                    .map_err(|e| CoreError::Io(format!("failed writing downloaded file: {e}")))?;
            }
            return Ok(HttpResponse {
                status,
                headers,
                body: Vec::new(),
            });
        }

        let body = resp
            .into_body()
            .with_config()
            .limit(self.max_body_bytes)
            .read_to_vec()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => self.too_large(),
                e => CoreError::Io(format!("failed reading HTTP response body: {e}")),
            })?;

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

/// Stub `HttpBackend` on `wasm32` targets where blocking `ureq` networking is unavailable.
#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone)]
pub struct UreqHttpBackend {
    user_agent: String,
}

#[cfg(target_arch = "wasm32")]
impl Default for UreqHttpBackend {
    fn default() -> Self {
        Self::new(0, Duration::from_secs(30))
    }
}

#[cfg(target_arch = "wasm32")]
impl UreqHttpBackend {
    pub fn new(_max_redirects: u32, _default_timeout: Duration) -> Self {
        Self {
            user_agent: format!("Zinc/{}", env!("CARGO_PKG_VERSION")),
        }
    }

    pub fn web() -> Self {
        Self::new(8, Duration::from_secs(15))
    }

    pub fn zotero_api() -> Self {
        Self::new(0, Duration::from_secs(30))
    }
}

#[cfg(target_arch = "wasm32")]
impl HttpBackend for UreqHttpBackend {
    fn send(&self, _req: HttpRequest) -> CoreResult<HttpResponse> {
        let _ = &self.user_agent;
        Err(CoreError::Io(
            "blocking HTTP client is not available on wasm32".to_owned(),
        ))
    }
}

/// Percent-encode a string for URL path segments or query values (RFC 3986 unreserved set).
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// Answers one request with `size` zero bytes.
    fn serve_zeros(size: usize) -> String {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("connection");
            let _ = socket.read(&mut [0; 4096]);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n");
            let _ = socket.write_all(head.as_bytes());
            // The client may hang up as soon as the answer is too large for it.
            let _ = socket.write_all(&vec![0; size]);
        });
        format!("http://127.0.0.1:{port}/")
    }

    #[test]
    fn only_the_sync_backend_accepts_large_files() {
        let size = usize::try_from(MAX_RESPONSE_BODY_BYTES).unwrap() + 1;
        let get = |backend: UreqHttpBackend| {
            backend.send(HttpRequest {
                method: "GET".to_owned(),
                url: serve_zeros(size),
                headers: BTreeMap::new(),
                body: None,
                timeout_ms: None,
            })
        };
        assert_eq!(get(UreqHttpBackend::zotero_api()).expect("large file").body.len(), size);
        assert!(get(UreqHttpBackend::web()).is_err());
    }

    /// Answers one request with the head and `parts`, waiting `pause` before each part, and then
    /// keeps the connection open for `silence` without sending anything.
    fn serve_slowly(length: usize, parts: usize, pause: Duration, silence: Duration) -> String {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("connection");
            let _ = socket.read(&mut [0; 4096]);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
            for part in std::iter::once(head.into_bytes()).chain(vec![vec![0; 100]; parts]) {
                std::thread::sleep(pause);
                let _ = socket.write_all(&part);
            }
            std::thread::sleep(silence);
        });
        format!("http://127.0.0.1:{port}/")
    }

    #[test]
    fn a_file_that_is_too_large_is_refused_before_it_is_transferred() {
        let size = usize::try_from(MAX_SYNC_BODY_BYTES).unwrap() + 1;
        // Sends only the head and stays silent: waiting for the file would take 20 s.
        let url = serve_slowly(size, 0, Duration::ZERO, Duration::from_secs(20));
        let started = std::time::Instant::now();
        let error = UreqHttpBackend::zotero_api().send(file_request("GET", url)).unwrap_err();
        assert!(matches!(error, CoreError::Unsupported(_)), "{error}");
        assert!(error.to_string().contains("larger than 1024 MB"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    fn file_request(method: &str, url: String) -> HttpRequest {
        HttpRequest {
            method: method.to_owned(),
            url,
            headers: BTreeMap::new(),
            body: (method == "PUT").then(|| vec![0; 100]),
            timeout_ms: Some(60_000),
        }
    }

    /// What happened with a real library: the data stopped halfway through a file, the connection
    /// stayed open, and Zinc waited for the 30 minutes that a whole file may take.
    #[test]
    fn a_download_that_stops_halfway_is_given_up_after_the_silence_limit() {
        let backend = UreqHttpBackend::zotero_api().with_silence_limit(Duration::from_millis(500));
        let url = serve_slowly(1000, 5, Duration::ZERO, Duration::from_secs(20));
        let started = std::time::Instant::now();
        assert!(backend.send(file_request("GET", url)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_propfind_that_stops_halfway_is_given_up_after_the_silence_limit() {
        let backend = UreqHttpBackend::zotero_api().with_silence_limit(Duration::from_millis(500));
        let url = serve_slowly(1000, 5, Duration::ZERO, Duration::from_secs(20));
        let started = std::time::Instant::now();
        assert!(backend.send(file_request("PROPFIND", url)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn chunked_response_exceeding_limit_returns_unsupported() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("connection");
            let _ = socket.read(&mut [0; 4096]);
            let chunk = vec![b'a'; 1024];
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n400\r\n");
            let _ = socket.write_all(&chunk);
            let _ = socket.write_all(b"\r\n1\r\nx\r\n0\r\n\r\n");
        });

        let mut backend = UreqHttpBackend::zotero_api();
        backend.max_body_bytes = 1024;
        let url = format!("http://127.0.0.1:{port}/");
        let error = backend.send(file_request("GET", url)).unwrap_err();
        assert!(matches!(error, CoreError::Unsupported(_)), "{error}");
    }

    #[test]
    fn a_slow_download_goes_on_while_data_arrives() {
        let limit = Duration::from_millis(1000);
        let backend = UreqHttpBackend::zotero_api().with_silence_limit(limit);
        let url = serve_slowly(1000, 10, Duration::from_millis(200), Duration::ZERO);
        let started = std::time::Instant::now();
        let answer = backend.send(file_request("GET", url)).expect("the whole file");
        assert_eq!(answer.body.len(), 1000);
        assert!(started.elapsed() > limit, "it took longer than the limit");
    }

    #[test]
    fn a_server_may_be_silent_while_it_stores_an_upload() {
        let limit = Duration::from_millis(200);
        let backend = UreqHttpBackend::zotero_api().with_silence_limit(limit);
        let url = serve_slowly(0, 0, Duration::from_millis(1000), Duration::ZERO);
        assert_eq!(backend.send(file_request("PUT", url)).expect("stored").status, 200);
    }

    #[test]
    fn the_public_backend_never_connects_to_this_computer() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("address").port();
        let backend = UreqHttpBackend::public_web();

        // The agent itself, past the check of the URL: the addresses of the name are refused.
        for host in ["127.0.0.1", "localhost"] {
            let url = format!("http://{host}:{port}/");
            assert!(backend.agent().get(&url).call().is_err(), "{url}");
        }
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: format!("http://127.0.0.1:{port}/"),
            headers: Default::default(),
            body: None,
            timeout_ms: Some(1_000),
        };
        assert!(backend.send(request).is_err());
        assert!(listener.accept().is_err(), "nothing connected");

        // naming this computer in the settings does not open it
        let trusted = ["127.0.0.1", "localhost"].map(str::to_owned).to_vec();
        let backend = UreqHttpBackend::public_web_with(Trusted::Fixed(trusted));
        for host in ["127.0.0.1", "localhost"] {
            let url = format!("http://{host}:{port}/");
            assert!(backend.agent().get(&url).call().is_err(), "{url}");
        }
        assert!(listener.accept().is_err(), "nothing connected");
    }

    #[test]
    fn the_hosts_named_in_settings_are_the_proxy_and_the_resolver() {
        let dir = std::env::temp_dir().join(format!("zn-trusted-hosts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("prefs.json"),
            r#"{"openurl_resolver":"http://Resolver.Uni.lan:8080/openurl?x=1",
                "fulltext_settings":{"institution":{"name":"Uni","proxyPrefix":"https://login.proxy.uni.lan/login?url="}}}"#,
        )
        .expect("prefs");
        std::fs::write(
            dir.join("proxies.json"),
            r#"{"enabled":true,"auto_detect":true,"proxies":[{"scheme":"%h.ez.uni.lan/%p","hosts":[],"auto_associate":false}]}"#,
        )
        .expect("proxies");
        assert_eq!(
            configured_hosts(&dir),
            ["resolver.uni.lan", "login.proxy.uni.lan", "ez.uni.lan"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_stream_sets_exact_content_length_without_chunked_encoding() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("connection");
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = socket.read(&mut buf).expect("read");
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&raw[..pos]);
                    for line in head.lines() {
                        if let Some(val) = line
                            .split_once(':')
                            .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .map(|(_, v)| v.trim())
                        {
                            content_len = val.parse().expect("content-length");
                        }
                    }
                }
                if let Some(end) = header_end
                    && raw.len() >= end + content_len
                {
                    break;
                }
            }
            let _ = socket.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok");
            let end = header_end.expect("headers");
            (
                String::from_utf8_lossy(&raw[..end]).into_owned(),
                raw[end..end + content_len].to_vec(),
            )
        });

        let payload = b"PREFIX-file-payload-SUFFIX".to_vec();
        let mut cursor = std::io::Cursor::new(payload.clone());
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_owned(), "application/octet-stream".to_owned());
        let res = UreqHttpBackend::zotero_api()
            .send_stream(
                HttpRequest {
                    method: "POST".to_owned(),
                    url: format!("http://127.0.0.1:{port}/upload"),
                    headers,
                    body: None,
                    timeout_ms: Some(10_000),
                },
                &mut cursor,
                payload.len() as u64,
            )
            .expect("streamed upload");
        assert_eq!(res.status, 201);
        assert_eq!(res.body, b"ok");
        let (raw_headers, received_body) = server.join().expect("server");
        let lower = raw_headers.to_ascii_lowercase();
        assert!(
            lower.contains(&format!("content-length: {}", payload.len())),
            "{raw_headers}"
        );
        assert!(!lower.contains("transfer-encoding: chunked"), "{raw_headers}");
        assert_eq!(received_body, payload);
    }

    #[test]
    fn receive_stream_writes_body_to_sink_and_enforces_limit() {
        let size = 128 * 1024;
        let url = serve_zeros(size);
        let mut sink = Vec::new();
        let res = UreqHttpBackend::zotero_api()
            .receive_stream(file_request("GET", url), &mut sink)
            .expect("streamed download");
        assert_eq!(res.status, 200);
        assert!(res.body.is_empty());
        assert_eq!(sink.len(), size);

        let mut capped = UreqHttpBackend::zotero_api();
        capped.max_body_bytes = 1024;
        let mut sink2 = Vec::new();
        let err = capped
            .receive_stream(file_request("GET", serve_zeros(2048)), &mut sink2)
            .unwrap_err();
        assert!(matches!(err, CoreError::Unsupported(_)), "{err}");
    }

    #[test]
    fn send_stream_errors_on_short_or_overlong_reader_and_does_not_follow_307() {
        use std::io::{Read as _, Write as _};

        // Short reader must error promptly instead of spinning until timeout.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let short_srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
            }
        });
        let mut short = std::io::Cursor::new(b"abc".to_vec());
        let err = UreqHttpBackend::zotero_api()
            .send_stream(
                HttpRequest {
                    method: "POST".to_owned(),
                    url: format!("http://127.0.0.1:{port}/short"),
                    headers: BTreeMap::new(),
                    body: None,
                    timeout_ms: Some(5_000),
                },
                &mut short,
                10,
            )
            .unwrap_err();
        assert!(err.to_string().contains("shorter than Content-Length"), "{err}");
        let _ = short_srv.join();

        // Over-long reader must error instead of silently truncating trailing bytes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let long_srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
            }
        });
        let mut overlong = std::io::Cursor::new(b"0123456789EXTRA".to_vec());
        let err = UreqHttpBackend::zotero_api()
            .send_stream(
                HttpRequest {
                    method: "POST".to_owned(),
                    url: format!("http://127.0.0.1:{port}/long"),
                    headers: BTreeMap::new(),
                    body: None,
                    timeout_ms: Some(5_000),
                },
                &mut overlong,
                10,
            )
            .unwrap_err();
        assert!(err.to_string().contains("longer than Content-Length"), "{err}");
        let _ = long_srv.join();

        // Even on an agent with max_redirects > 0, send_stream must not follow a 307 redirect
        // with an already-consumed stream.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let redir_srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("connection");
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port}/next\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = s.write_all(resp.as_bytes());
        });
        let mut payload = std::io::Cursor::new(b"hello".to_vec());
        let res = UreqHttpBackend::new(5, Duration::from_secs(5))
            .send_stream(
                HttpRequest {
                    method: "POST".to_owned(),
                    url: format!("http://127.0.0.1:{port}/start"),
                    headers: BTreeMap::new(),
                    body: None,
                    timeout_ms: Some(5_000),
                },
                &mut payload,
                5,
            )
            .expect("307 returned without following");
        assert_eq!(res.status, 307);
        redir_srv.join().expect("server");
    }
}
