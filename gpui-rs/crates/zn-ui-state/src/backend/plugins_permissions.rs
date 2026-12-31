//! The plugin install prompt and the permission decisions of Settings > Plugins, on top of
//! `zn_wasm_runtime::PluginHostRuntime`.
//!
//! Split out of [`super::AppState`] so the shared `backend.rs` keeps one call per action, the same
//! way the old app opened the prompt from `wasmplugins/index.ts`:
//! - `plan_plugin_install` reads a package and nothing else, so the prompt can show what it asks for;
//! - `approve_plugin_install` installs it with exactly the ids the user ticked;
//! - `approve_plugin_permissions` approves the permissions an update added, and turns the plugin back
//!   on;
//! - `set_plugin_permission` grants or revokes one permission of an installed plugin;
//! - `set_plugin_tools_offered` is the user's switch for whom its tools are offered to.

use std::path::Path;
use std::sync::Arc;

use gpui::{AsyncApp, Context, WeakEntity};

use super::*;
use zn_wasm_runtime::PluginInstallPlan;

impl AppState {
    /// Reads a plugin package (folder, `manifest.json`, `.znplugin`/`.zip`) without installing it,
    /// returning its permissions grouped by risk for the install prompt.
    pub fn plan_plugin_install(&self, path: &Path) -> Result<PluginInstallPlan, String> {
        self.plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())?
            .plan_plugin_install(path)
            .map_err(|err| format!("{err:#}"))
    }

    /// Builds a prompt for required permissions that a discovered plugin has not approved.
    pub fn plugin_approval_plan(
        &self,
        plugin_id: &str,
    ) -> Result<Option<PluginInstallPlan>, String> {
        self.plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())?
            .plugin_approval_plan(plugin_id)
            .map_err(|err| format!("{err:#}"))
    }

    /// Installs (or upgrades) a plugin with the permissions the user approved in the prompt.
    /// Runs compilation and `lifecycle.install`/`startup` off the UI thread so the window never waits.
    pub fn approve_plugin_install(
        &mut self,
        path: &Path,
        approved: &[String],
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let mut plan_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Plugin")
            .to_owned();
        if let Ok(plan) = self.plan_plugin_install(path) {
            plan_name = plan.name.clone();
            if let Some(entry) = self.plugin_blocklist.check_plugin(&plan.id, &plan.version) {
                if entry.severity == zn_plugin_sup::BlockSeverity::Hard {
                    let err = format!(
                        "Plugin \"{}\" ({}) is blocked: {}",
                        plan.name, plan.version, entry.reason
                    );
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastPluginIsBlocked).to_string(),
                        Some(err.clone()),
                        ToastKind::Error,
                        cx,
                    );
                    return Err(err);
                }
            }
        }
        let host = Arc::clone(&self.plugin_host);
        let path_owned = path.to_path_buf();
        let approved_owned = approved.to_vec();
        let locale_gen_before = zn_i18n::active_generation();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let install_res = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host.lock().map_err(|_| {
                        "Plugin manager is currently busy. Please try again.".to_owned()
                    })?;
                    ph.install_plugin_with_approval(&path_owned, Some(&approved_owned))
                        .map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                match install_res {
                    Ok(summary) => {
                        let name = summary.name.clone();
                        let desc = if summary.version.is_empty() {
                            None
                        } else {
                            Some(format!("Version {}", summary.version))
                        };
                        st.sync_plugins_ui();
                        st.refresh_plugin_sections_off_lock(cx);
                        if zn_i18n::active_generation() != locale_gen_before {
                            st.apply_theme(cx);
                        }
                        st.toast(zn_i18n::tf(zn_i18n::MsgId::ToastInstalledNamed, &[("name", zn_i18n::Arg::Text(&name))]), desc, ToastKind::Success, cx);
                    }
                    Err(err) => {
                        st.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastInstallPluginErr).to_string(),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Ok(plan_name)
    }

    /// Approves the permissions an update added for an installed plugin (a subset is fine) and turns
    /// the plugin back on, running startup off the UI thread.
    pub fn approve_plugin_permissions(
        &mut self,
        plugin_id: &str,
        approved: &[String],
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let host = Arc::clone(&self.plugin_host);
        let id = plugin_id.to_owned();
        let id_bg = id.clone();
        let approved_owned = approved.to_vec();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let approved_res = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host.lock().map_err(|_| {
                        "Plugin manager is currently busy. Please try again.".to_owned()
                    })?;
                    ph.approve_pending_plugin_permissions(&id_bg, &approved_owned)
                        .map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                match approved_res {
                    Ok(remaining) => {
                        st.sync_plugins_ui();
                        st.refresh_plugin_sections_off_lock(cx);
                        if remaining.is_empty() {
                            st.toast(
                                zn_i18n::t(zn_i18n::MsgId::ToastPluginPermsApproved).to_string(),
                                Some(id.clone()),
                                ToastKind::Success,
                                cx,
                            );
                        } else {
                            st.toast(
                                zn_i18n::t(zn_i18n::MsgId::ToastPluginPermsNotAllowed).to_string(),
                                Some(zn_i18n::tf(
                    zn_i18n::MsgId::ToastPermsStillNeedApproval,
                    &[("count", zn_i18n::Arg::Int(remaining.len() as i64))],
                )),
                                ToastKind::Info,
                                cx,
                            );
                        }
                    }
                    Err(err) => {
                        st.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastApprovePluginPermsErr).to_string(),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    /// Grants or revokes one permission of an installed plugin (Settings > Plugins) off the UI
    /// thread and notifies running plugins.
    pub fn set_plugin_permission(
        &mut self,
        plugin_id: &str,
        permission: &str,
        granted: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let host = Arc::clone(&self.plugin_host);
        let id = plugin_id.to_owned();
        let perm = permission.to_owned();
        let perm_bg = perm.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host.lock().map_err(|_| {
                        "Plugin manager is currently busy. Please try again.".to_owned()
                    })?;
                    let changed = if granted {
                        ph.grant_permission(&id, &perm_bg)
                    } else {
                        ph.revoke_permission(&id, &perm_bg)
                    };
                    changed.map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                match res {
                    Ok(()) => {
                        st.sync_plugins_ui();
                        st.notify_plugin_permission_changed(&perm, granted);
                    }
                    Err(err) => {
                        st.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastChangePluginPermErr).to_string(),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    /// Offers the tools of a plugin in AI Chat or to other AI apps, or stops that. Other AI apps
    /// get the tools that are shown now; call it again to add those that came later.
    pub fn set_plugin_tools_offered(
        &mut self,
        plugin_id: &str,
        to: ToolAudience,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin) = self.plugins.plugins.iter_mut().find(|p| p.id == plugin_id) else {
            return;
        };
        match to {
            ToolAudience::Chat => plugin.tools_in_chat = on,
            ToolAudience::OtherApps => plugin.tools_for_apps = on,
        }
        let shown = plugin.tools.clone();
        cx.notify();
        let host = Arc::clone(&self.plugin_host);
        let id = plugin_id.to_owned();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host.lock().map_err(|_| {
                        "Plugin manager is currently busy. Please try again.".to_owned()
                    })?;
                    match (to, on) {
                        (ToolAudience::Chat, on) => ph.offer_in_chat(&id, on),
                        (ToolAudience::OtherApps, true) => ph.offer_to_apps(&id, &shown),
                        (ToolAudience::OtherApps, false) => ph.stop_offering_to_apps(&id),
                    }
                    .map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                st.sync_plugins_ui();
                if let Err(err) = saved {
                    st.toast(
                        zn_i18n::t(zn_i18n::MsgId::StPluginToolsSaveFailed).to_string(),
                        Some(err),
                        ToastKind::Error,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }
}
