//! Blocking `ureq` 3.x implementation of `zn_base::traits::HttpBackend` plus small HTTP helpers.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use ureq::Agent;
#[cfg(not(target_arch = "wasm32"))]
use ureq::http::{Method, Request as HttpCrateRequest};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};

/// Default response body cap (64 MiB) for outbound HTTP calls.
#[cfg(not(target_arch = "wasm32"))]
const MAX_RESPONSE_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// Synchronous `HttpBackend` powered by `ureq` 3.x.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct UreqHttpBackend {
    agent: Agent,
    user_agent: String,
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
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(max_redirects)
            .max_redirects_will_error(false)
            .timeout_global(Some(default_timeout))
            .build();
        Self {
            agent: Agent::new_with_config(config),
            user_agent: format!("Zinc/{}", env!("CARGO_PKG_VERSION")),
        }
    }

    /// Create a backend configured for general web/OA lookups (follows redirects).
    pub fn web() -> Self {
        Self::new(8, Duration::from_secs(15))
    }

    /// Create a backend configured for Zotero Web API v3 (manual redirect handling).
    pub fn zotero_api() -> Self {
        Self::new(0, Duration::from_secs(30))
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
            let http_req = if let Some(ms) = req.timeout_ms {
                self.agent
                    .configure_request(http_req)
                    .timeout_global(Some(Duration::from_millis(ms)))
                    .build()
            } else {
                http_req
            };
            self.agent
                .run(http_req)
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        } else {
            let http_req = builder
                .body(())
                .map_err(|e| CoreError::Io(format!("failed to build HTTP request: {e}")))?;
            let http_req = if let Some(ms) = req.timeout_ms {
                self.agent
                    .configure_request(http_req)
                    .timeout_global(Some(Duration::from_millis(ms)))
                    .build()
            } else {
                http_req
            };
            self.agent
                .run(http_req)
                .map_err(|e| CoreError::Io(format!("HTTP request failed: {e}")))?
        };

        let status = resp.status().as_u16();
        let mut headers = BTreeMap::new();
        for (name, val) in resp.headers() {
            if let Ok(val_str) = val.to_str() {
                headers.insert(name.as_str().to_owned(), val_str.to_owned());
            }
        }
        let body = resp
            .into_body()
            .with_config()
            .limit(MAX_RESPONSE_BODY_BYTES)
            .read_to_vec()
            .map_err(|e| CoreError::Io(format!("failed reading HTTP response body: {e}")))?;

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

/// Minimal standard Base64 encoder (used for HTTP Basic Auth headers such as WebDAV).
pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
        let triple = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}
