//! Library proxy preferences and Zotero-style URL rewriting.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zn_base::util::netguard::ParsedUrl;
use zn_connector::connector::proxy::ProxyScheme;

use crate::http_client::percent_encode;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub auto_detect: bool,
    pub proxies: Vec<ProxyRule>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_detect: true,
            proxies: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProxyRule {
    pub scheme: String,
    /// Publisher hosts. An empty list applies to any host.
    pub hosts: Vec<String>,
    pub auto_associate: bool,
}

impl ProxyRule {
    pub fn is_valid_scheme(scheme: &str) -> bool {
        ProxyScheme::parse(scheme).is_some()
    }

    pub fn proxy_host(scheme: &str) -> Option<String> {
        ProxyScheme::parse(scheme)?.proxy_host()
    }
}

impl ProxyConfig {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(config_dir: &Path) -> Self {
        std::fs::read(config_dir.join("proxies.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    #[cfg(target_arch = "wasm32")]
    pub fn load(_config_dir: &Path) -> Self {
        Self::default()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        use std::fs;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let data = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        fs::create_dir_all(config_dir)?;
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = config_dir.join(format!("proxies.{}.{id}.tmp", std::process::id()));
        let result =
            fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, config_dir.join("proxies.json")));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    #[cfg(target_arch = "wasm32")]
    pub fn save(&self, _config_dir: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn to_proxy(&self, url: &str) -> Option<String> {
        if !self.enabled || self.proxies.is_empty() {
            return None;
        }
        let publisher = ParsedUrl::parse(url).ok()?;
        if !matches!(publisher.scheme.as_str(), "http" | "https") || publisher.userinfo.is_some() {
            return None;
        }
        let mut first = None;
        for rule in &self.proxies {
            let Some(scheme) = ProxyScheme::parse(&rule.scheme) else {
                continue;
            };
            if scheme.from_proxy(url, &rule.hosts).is_some() {
                return None;
            }
            if first.is_none()
                && (rule.hosts.is_empty()
                    || rule
                        .hosts
                        .iter()
                        .any(|host| host.eq_ignore_ascii_case(&publisher.hostname)))
            {
                first = Some(scheme);
            }
        }
        Some(first?.to_proxy(&publisher, url, percent_encode))
    }

    pub fn from_proxy(&self, url: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        self.proxies
            .iter()
            .find_map(|rule| ProxyScheme::parse(&rule.scheme)?.from_proxy(url, &rule.hosts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(scheme: &str, hosts: &[&str]) -> ProxyRule {
        ProxyRule {
            scheme: scheme.into(),
            hosts: hosts.iter().map(|host| (*host).into()).collect(),
            auto_associate: true,
        }
    }

    #[test]
    fn host_style_round_trips_and_does_not_proxy_twice() {
        let config = ProxyConfig {
            proxies: vec![rule("%h.ezproxy.example.edu/%p", &["www.journal-site.org"])],
            ..ProxyConfig::default()
        };
        for (publisher, proxied) in [
            (
                "https://www.journal-site.org/articles/a?sort=1&mode=full",
                "https://www-journal-site-org.ezproxy.example.edu/articles/a?sort=1&mode=full",
            ),
            (
                "http://www.journal-site.org/articles/a",
                "http://www.journal-site.org.ezproxy.example.edu/articles/a",
            ),
        ] {
            assert_eq!(config.to_proxy(publisher).as_deref(), Some(proxied));
            assert_eq!(config.from_proxy(proxied).as_deref(), Some(publisher));
            assert_eq!(config.to_proxy(proxied), None);
        }
        assert_eq!(config.from_proxy("https://www.journal-site.org/a"), None);
        assert_eq!(
            config.from_proxy("https://www-journal-site-org.ezproxy.example.edu.other.test/a"),
            None
        );
    }

    #[test]
    fn login_style_preserves_url_encoding_and_nested_query() {
        let config = ProxyConfig {
            proxies: vec![rule(
                "https://login.ezproxy.example.edu/login?url=%u&via=library",
                &[],
            )],
            ..ProxyConfig::default()
        };
        let publisher = "https://publisher.example/a%20b?data=one+two&sort=3#sec";
        let proxied = "https://login.ezproxy.example.edu/login?url=https%3A%2F%2Fpublisher.example%2Fa%2520b%3Fdata%3Done%2Btwo%26sort%3D3%23sec&via=library";
        assert_eq!(config.to_proxy(publisher).as_deref(), Some(proxied));
        assert_eq!(config.from_proxy(proxied).as_deref(), Some(publisher));
        assert_eq!(
            config.from_proxy(
                "https://login.ezproxy.example.edu/login?url=file%3A%2F%2F%2Fsecret&via=library"
            ),
            None
        );
    }

    #[test]
    fn directory_and_filename_round_trip() {
        let config = ProxyConfig {
            proxies: vec![rule("https://proxy.example.edu/%h/dir=%d/file=%f", &[])],
            ..ProxyConfig::default()
        };
        let url = "https://press.example.org/issues/2026/letter.pdf?version=2";
        let proxied =
            "https://proxy.example.edu/press.example.org/dir=issues/2026/file=letter.pdf?version=2";
        assert_eq!(config.to_proxy(url).as_deref(), Some(proxied));
        assert_eq!(config.from_proxy(proxied).as_deref(), Some(url));
    }

    #[test]
    fn first_rule_with_exact_host_wins() {
        let config = ProxyConfig {
            proxies: vec![
                rule("%h.first.example.edu/%p", &["PRESS.EXAMPLE.ORG"]),
                rule("%h.second.example.edu/%p", &["press.example.org"]),
                rule("%h.third.example.edu/%p", &["other.example.org"]),
            ],
            ..ProxyConfig::default()
        };
        assert_eq!(
            config.to_proxy("https://press.example.org/a").as_deref(),
            Some("https://press-example-org.first.example.edu/a")
        );
        assert_eq!(
            config.to_proxy("https://other.example.org/a").as_deref(),
            Some("https://other-example-org.third.example.edu/a")
        );
        assert_eq!(config.to_proxy("https://sub.press.example.org/a"), None);
    }

    #[test]
    fn disabled_config_does_not_rewrite_either_direction() {
        let config = ProxyConfig {
            enabled: false,
            proxies: vec![rule("%h.ezproxy.example.edu/%p", &[])],
            ..ProxyConfig::default()
        };
        assert_eq!(config.to_proxy("https://press.example.org/a"), None);
        assert_eq!(
            config.from_proxy("https://press-example-org.ezproxy.example.edu/a"),
            None
        );
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn missing_corrupt_and_saved_configs() {
        let dir = std::env::temp_dir().join(format!(
            "zn-services-proxies-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(dir);
        let expected_default = ProxyConfig {
            enabled: true,
            auto_detect: true,
            proxies: Vec::new(),
        };
        assert_eq!(ProxyConfig::load(&dir.0), expected_default);
        let mut config = ProxyConfig {
            auto_detect: false,
            proxies: vec![rule("%h.ezproxy.example.edu/%p", &["press.example.org"])],
            ..expected_default.clone()
        };
        config.save(&dir.0).unwrap();
        assert_eq!(ProxyConfig::load(&dir.0), config);
        config.enabled = false;
        config.proxies[0].auto_associate = false;
        config.save(&dir.0).unwrap();
        assert_eq!(ProxyConfig::load(&dir.0), config);
        std::fs::write(dir.0.join("proxies.json"), b"not JSON").unwrap();
        assert_eq!(ProxyConfig::load(&dir.0), expected_default);
    }
}
