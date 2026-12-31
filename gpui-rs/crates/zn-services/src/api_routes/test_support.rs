//! Loopback test helper: a real server on an ephemeral port over a throw-away library file, and
//! a tiny client that returns status, headers and body (4xx/5xx are answers, not errors).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

use crate::connector_server::{ConnectorServerConfig, ConnectorServerHandle};

pub(crate) struct TestServer {
    pub server: ConnectorServerHandle,
    pub dir: PathBuf,
    agent: ureq::Agent,
}

pub(crate) struct Reply {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.text()))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl TestServer {
    /// Starts a server on a new library file inside a fresh temp folder named after `tag`.
    pub fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zn-api-routes-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db_file = dir.join("library.sqlite");
        let server = ConnectorServerHandle::start(ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: true,
            retry_preferred: false,
            db_path: Some(db_file.to_string_lossy().into_owned()),
        })
        .expect("start local server");
        server.ui_selection().local_api_keys().keep_in(dir.join("local-api-keys.json"));
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build();
        Self {
            server,
            dir,
            agent: ureq::Agent::new_with_config(config),
        }
    }

    pub fn base(&self) -> String {
        self.server.base_url()
    }

    /// Any method, optional JSON body (sent with `Content-Type: application/json`).
    pub fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Reply {
        let raw = body.map(|b| serde_json::to_vec(b).expect("serialize body"));
        self.call_raw(method, path, raw, &[])
    }

    /// Any method, raw body bytes and extra headers. Sends a JSON content type when there is a
    /// body and no `content-type` header was given, and attaches the server's per-user access token
    /// unless the caller explicitly passed `Authorization` or `X-Zinc-Token`.
    pub fn call_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> Reply {
        self.call_raw_inner(method, path, body, headers, true)
    }

    /// Same as [`Self::call_raw`], without attaching the server's access token.
    #[allow(dead_code)]
    pub fn call_unauthenticated(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> Reply {
        self.call_raw_inner(method, path, body, headers, false)
    }

    fn call_raw_inner(
        &self,
        method: &str,
        path: &str,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
        with_auth: bool,
    ) -> Reply {
        let url = format!("{}{}", self.base(), path);
        let mut builder = ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str());
        let mut has_type = false;
        let mut has_auth = false;
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("content-type") {
                has_type = true;
            }
            if k.eq_ignore_ascii_case("authorization")
                || k.eq_ignore_ascii_case(zn_engine_ctl::local_auth::API_TOKEN_HEADER)
            {
                has_auth = true;
            }
            builder = builder.header(*k, *v);
        }
        if with_auth && !has_auth {
            let token = self.server.access_token();
            if !token.is_empty() {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
        }
        let resp = match body {
            Some(bytes) => {
                if !has_type {
                    builder = builder.header("content-type", "application/json");
                }
                self.agent
                    .run(builder.body(bytes).expect("build request"))
                    .expect("loopback request")
            }
            None => self
                .agent
                .run(builder.body(()).expect("build request"))
                .expect("loopback request"),
        };
        let status = resp.status().as_u16();
        let mut out_headers = BTreeMap::new();
        for (name, val) in resp.headers() {
            if let Ok(v) = val.to_str() {
                out_headers.insert(name.as_str().to_owned(), v.to_owned());
            }
        }
        let body = resp.into_body().read_to_vec().expect("read response body");
        Reply {
            status,
            headers: out_headers,
            body,
        }
    }

    pub fn get(&self, path: &str) -> Reply {
        self.call("GET", path, None)
    }

    pub fn post(&self, path: &str, body: &Value) -> Reply {
        self.call("POST", path, Some(body))
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
