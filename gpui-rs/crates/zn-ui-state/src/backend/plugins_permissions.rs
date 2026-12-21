//! The plugin install prompt and the permission decisions of Settings > Plugins, on top of
//! `zn_wasm_runtime::PluginHostRuntime`.
//!
//! Split out of [`super::AppState`] so the shared `backend.rs` keeps one call per action, the same
//! way the old app opened the prompt from `wasmplugins/index.ts`:
//! - `plan_plugin_install` reads a package and nothing else, so the prompt can show what it asks for;
//! - `approve_plugin_install` installs it with exactly the ids the user ticked;
//! - `approve_plugin_permissions` approves the permissions an update added, and turns the plugin back
//!   on;
//! - `set_plugin_permission` grants or revokes one permission of an installed plugin.

use std::path::Path;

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
    pub fn approve_plugin_install(
        &mut self,
        path: &Path,
        approved: &[String],
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        if let Ok(plan) = self.plan_plugin_install(path) {
            if let Some(entry) = self.plugin_blocklist.check_plugin(&plan.id, &plan.version) {
                if entry.severity == zn_plugin_sup::BlockSeverity::Hard {
                    let err = format!(
                        "Plugin \"{}\" ({}) is blocked: {}",
                        plan.name, plan.version, entry.reason
                    );
                    self.toast(
                        "Plugin is blocked",
                        Some(err.clone()),
                        ToastKind::Error,
                        cx,
                    );
                    return Err(err);
                }
            }
        }
        let install_res = self
            .plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())
            .and_then(|mut ph| {
                ph.install_plugin_with_approval(path, Some(approved))
                    .map_err(|err| format!("{err:#}"))
            });

        match install_res {
            Ok(summary) => {
                let name = summary.name.clone();
                let desc = if summary.version.is_empty() {
                    None
                } else {
                    Some(format!("Version {}", summary.version))
                };
                self.sync_plugins_ui();
                self.toast(format!("Installed {name}"), desc, ToastKind::Success, cx);
                Ok(name)
            }
            Err(err) => {
                self.toast(
                    "Could not install plugin",
                    Some(err.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(err)
            }
        }
    }

    /// Approves the permissions an update added for an installed plugin (a subset is fine) and turns
    /// the plugin back on.
    pub fn approve_plugin_permissions(
        &mut self,
        plugin_id: &str,
        approved: &[String],
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let approved_res = self
            .plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())
            .and_then(|mut ph| {
                ph.approve_pending_plugin_permissions(plugin_id, approved)
                    .map_err(|err| format!("{err:#}"))
            });

        match approved_res {
            Ok(remaining) => {
                self.sync_plugins_ui();
                if remaining.is_empty() {
                    self.toast(
                        "Plugin permissions approved",
                        Some(plugin_id.to_owned()),
                        ToastKind::Success,
                        cx,
                    );
                } else {
                    self.toast(
                        "Some permissions were not allowed",
                        Some(format!(
                            "{} permission(s) still need your approval",
                            remaining.len()
                        )),
                        ToastKind::Info,
                        cx,
                    );
                }
                Ok(())
            }
            Err(err) => {
                self.toast(
                    "Could not approve plugin permissions",
                    Some(err.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(err)
            }
        }
    }

    /// Grants or revokes one permission of an installed plugin (Settings > Plugins).
    pub fn set_plugin_permission(
        &mut self,
        plugin_id: &str,
        permission: &str,
        granted: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self
            .plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())
            .and_then(|mut ph| {
                let changed = if granted {
                    ph.grant_permission(plugin_id, permission)
                } else {
                    ph.revoke_permission(plugin_id, permission)
                };
                changed.map_err(|err| format!("{err:#}"))
            });

        match res {
            Ok(()) => {
                self.sync_plugins_ui();
                Ok(())
            }
            Err(err) => {
                self.toast(
                    "Could not change the plugin permission",
                    Some(err.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(err)
            }
        }
    }
}
