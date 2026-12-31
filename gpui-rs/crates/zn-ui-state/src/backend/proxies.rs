//! Desktop preferences for library proxies learned from the browser or added in Settings.

use gpui::Context;
use zn_http_fetch::proxies::{ProxyConfig, ProxyRule};

use crate::types::ToastKind;

use super::AppState;
#[cfg(not(target_arch = "wasm32"))]
use super::platform_config_dir;

impl AppState {
    pub fn proxy_config(&self) -> &ProxyConfig {
        &self.proxy_config
    }

    pub fn set_proxy_config(&mut self, cfg: ProxyConfig, cx: &mut Context<Self>) {
        if self.proxy_config == cfg {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = platform_config_dir("zotero-next-gpui")
            && cfg.save(&dir).is_err()
        {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastSaveProxyErr).to_string(), None, ToastKind::Error, cx);
        }
        self.proxy_config = cfg;
        self.item_pane_changed();
        cx.notify();
    }

    pub fn add_detected_proxy(&mut self, scheme: String, host: String, cx: &mut Context<Self>) {
        if !self.proxy_config.auto_detect {
            return;
        }
        let host = host.trim().to_ascii_lowercase();
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) {
            return;
        }
        let Some(proxy_host) = ProxyRule::proxy_host(&scheme) else {
            return;
        };
        let existing = self.proxy_config.proxies.iter().position(|r| r.scheme == scheme);
        if let Some(i) = existing {
            let rule = &self.proxy_config.proxies[i];
            if !rule.auto_associate
                || rule.hosts.is_empty()
                || rule.hosts.iter().any(|candidate| candidate.eq_ignore_ascii_case(&host))
            {
                return;
            }
        }
        let mut cfg = self.proxy_config.clone();
        if let Some(i) = existing {
            cfg.proxies[i].hosts.push(host);
        } else {
            cfg.proxies.push(ProxyRule {
                scheme,
                hosts: vec![host],
                auto_associate: true,
            });
        }
        self.set_proxy_config(cfg, cx);
        self.toast(
            zn_i18n::tf(zn_i18n::MsgId::ToastAddedLibraryProxy, &[("host", zn_i18n::Arg::Ltr(&proxy_host))]),
            None,
            ToastKind::Success,
            cx,
        );
    }
}
