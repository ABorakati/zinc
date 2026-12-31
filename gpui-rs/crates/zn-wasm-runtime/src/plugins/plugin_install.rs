//! Installing, updating and uninstalling plugin packages, with the permission prompt of
//! `approval` as a separate planning step (the old `installer.ts`: `install` / `approve` /
//! `approvePending` / `uninstall`).
//!
//! Split out of [`super::PluginHostRuntime`] so the install path is one module: the runtime
//! in `plugins.rs` keeps discovery, execution and the UI/MCP contributions.
//!
//! The permission half of an install (`decide_grants`) is the old `installLocked`:
//! - A fresh install gets the low-risk required ids without a prompt, and exactly what the
//!   user approved when [`Self::install_plugin_with_approval`] is given a list (a subset is
//!   fine).
//! - An update that adds a required permission the user has not seen is not granted silently:
//!   it stays off with `PluginSummary::pending_approval` set until approved, and
//!   [`Self::approve_pending_plugin_permissions`] turns it back on.
//! - `seen` records what a prompt listed, so a refused permission is not asked again unless
//!   the plugin changes it.

use std::collections::HashMap;

use super::*;
use crate::plugin_grants::{GrantMap, GrantRecord};

/// What installing (or updating) a package asks for, built before anything of it runs.
///
/// [`PluginHostRuntime::plan_plugin_install`] fills it without installing anything, so the UI
/// can show the prompt and then call [`PluginHostRuntime::install_plugin_with_approval`] with
/// what the user ticked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInstallPlan {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    pub action: InstallAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The exact package that was inspected (installed as it is once approved).
    pub source: PathBuf,
    /// `true` when the prompt must ask before the plugin may run.
    pub needs_approval: bool,
    /// Required ids this install or update adds: the ids the prompt asks about.
    pub required: Vec<String>,
    /// Optional ids the package adds: listed, never granted by the prompt.
    pub optional: Vec<String>,
    /// Ids the package no longer declares (their grants go away).
    pub removed: Vec<String>,
    /// Required ids grouped by risk tier, what the prompt shows.
    pub groups: Vec<PromptGroup>,
    /// Ids a fresh install gets without the user ticking anything (the low-risk ones).
    pub default_granted: Vec<String>,
}

impl PluginInstallPlan {
    /// The classification and user-facing text of an installed plugin's pending approval, with
    /// `previous_version` set: the plugin manager's "Review permissions…" action.
    pub fn for_review(runtime: &PluginHostRuntime, id: &str) -> Result<Self> {
        let rec = runtime
            .plugins
            .get(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        let seen = runtime
            .grant_records
            .get(id)
            .map(GrantRecord::seen_or_granted)
            .unwrap_or_default();
        let diff = diff_install_permissions_with_seen(
            Some(&rec.manifest),
            &rec.manifest,
            Some(seen.as_slice()),
        );
        Ok(Self {
            id: rec.summary.id.clone(),
            name: rec.summary.name.clone(),
            version: rec.summary.version.clone(),
            previous_version: Some(rec.summary.version.clone()),
            action: InstallAction::Reinstall,
            description: rec.summary.description.clone(),
            author: rec.summary.author.clone(),
            source: rec.summary.plugin_dir.clone(),
            needs_approval: !diff.required.is_empty(),
            default_granted: Vec::new(),
            required: diff.required,
            optional: diff.optional,
            removed: diff.removed,
            groups: diff.groups,
        })
    }
}

/// The grant decision of one install: what is allowed, what is shown, and whether it runs.
pub(crate) struct GrantDecision {
    pub record: GrantRecord,
    pub pending_approval: Vec<String>,
    pub enabled: bool,
    pub intent: bool,
}

/// Resolves a plugin package into a directory holding `manifest.json`: a plugin folder, a
/// `manifest.json` path, or a `.znplugin` / `.zplugin` / `.zip` archive (extracted into a temp
/// staging directory the caller removes).
pub(crate) fn resolve_package_root(source: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    if !source.exists() {
        bail!("plugin source does not exist: {}", source.display());
    }
    if source.is_dir() {
        return Ok((source.to_path_buf(), None));
    }
    if !source.is_file() {
        bail!(
            "plugin source must be a directory, manifest.json, or .znplugin/.zip archive: {}",
            source.display()
        );
    }
    let file_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if file_name.eq_ignore_ascii_case("manifest.json") {
        let parent = source
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| anyhow::anyhow!("manifest.json has no parent directory"))?;
        return Ok((parent, None));
    }
    let ext = source
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let bytes = fs::read(source).with_context(|| format!("failed to read {}", source.display()))?;
    let looks_zip =
        matches!(ext.as_str(), "zip" | "znplugin" | "zplugin") || is_zip_archive(&bytes);
    if !looks_zip {
        bail!(
            "unsupported plugin file '{}': expected a plugin folder, manifest.json, or \
             .znplugin / .zip package",
            source.display()
        );
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging = std::env::temp_dir().join(format!(
        "zinc-plugin-install-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&staging)
        .with_context(|| format!("failed to create staging directory {}", staging.display()))?;
    if let Err(err) = extract_plugin_zip(&bytes, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok((staging.clone(), Some(staging)))
}

/// The required ids a fresh install gets with nothing ticked: the `none` and `low` risk ones
/// (`permissions/risk.ts`: `["none", "low"]`). Anything higher waits for the user, and so does an
/// id with no known tier (the old code read it as `high`).
fn default_granted_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| matches!(permission_tier(id), Some(RiskTier::None | RiskTier::Low)))
        .cloned()
        .collect()
}

/// The old `installLocked` permission decision: grants, `seen`, pending approval and whether the
/// plugin runs afterwards.
pub(crate) fn decide_grants(
    prev_manifest: Option<&PluginManifest>,
    manifest: &PluginManifest,
    prev_record: Option<&GrantRecord>,
    approved: Option<&[String]>,
    prev_intent: Option<bool>,
) -> GrantDecision {
    let declared = declared_permissions(manifest);
    let mut record = prev_record.cloned().unwrap_or_default();
    let seen = record.seen_or_granted();
    let diff = diff_install_permissions_with_seen(prev_manifest, manifest, Some(seen.as_slice()));
    let added = diff.required.clone();
    let mut pending_approval: Vec<String> = Vec::new();
    if !added.is_empty() {
        match approved {
            Some(allowed) => {
                for perm in allowed {
                    if added.iter().any(|p| p == perm) {
                        record.grant(perm);
                    }
                }
            }
            None => {
                if prev_manifest.is_some() {
                    // An update that adds permissions stays off until they are approved.
                    pending_approval = added.clone();
                } else {
                    for perm in default_granted_ids(&added) {
                        record.grant(&perm);
                    }
                }
            }
        }
    }
    if prev_manifest.is_none() || pending_approval.is_empty() {
        record.remember_shown(&declared);
    }

    // The user's on/off intent survives an update; a fresh install starts on. A pending approval
    // keeps the intent but leaves the plugin off until it is granted.
    let intent = prev_intent.unwrap_or(true);
    GrantDecision {
        record,
        enabled: intent && pending_approval.is_empty(),
        pending_approval,
        intent,
    }
}

impl PluginHostRuntime {
    /// Inspects a plugin package *without* installing it: the permissions it adds (the old
    /// `ApprovalDiff`), grouped by risk tier, so the prompt can ask the user first.
    ///
    /// Reads and validates the package only: nothing is copied, started or granted.
    pub fn plan_plugin_install(&self, source: &Path) -> Result<PluginInstallPlan> {
        let (source_root, temp_staging) = resolve_package_root(source)?;
        let result = (|| -> Result<PluginInstallPlan> {
            let manifest_path = source_root.join("manifest.json");
            if !manifest_path.is_file() {
                bail!("manifest.json not found in plugin package");
            }
            let raw_manifest = zn_i18n::read_file_bounded(
                &manifest_path,
                zn_i18n::MAX_MANIFEST_JSON_BYTES,
            )
            .with_context(|| format!("failed to read {}", manifest_path.display()))?;
            let (manifest, full_json, _wasm_rel) =
                validate_plugin_manifest_json(&raw_manifest, &source_root)?;
            self.ensure_id_has_own_folders(&manifest.id)?;

            let prev_manifest = self.plugins.get(&manifest.id).map(|r| r.manifest.clone());
            let seen = self
                .grant_records
                .get(&manifest.id)
                .map(GrantRecord::seen_or_granted)
                .unwrap_or_default();
            let diff = diff_install_permissions_with_seen(
                prev_manifest.as_ref(),
                &manifest,
                Some(seen.as_slice()),
            );

            let description = full_json
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let author = full_json
                .get("author")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let default_granted = if diff.action == InstallAction::Install {
                default_granted_ids(&diff.required)
            } else {
                Vec::new()
            };
            Ok(PluginInstallPlan {
                id: manifest.id.clone(),
                name: if manifest.name.is_empty() {
                    manifest.id.clone()
                } else {
                    manifest.name.clone()
                },
                version: manifest.version.clone(),
                previous_version: prev_manifest.as_ref().map(|m| m.version.clone()),
                action: diff.action,
                description,
                author,
                source: source.to_path_buf(),
                needs_approval: !diff.required.is_empty(),
                default_granted,
                required: diff.required,
                optional: diff.optional,
                removed: diff.removed,
                groups: diff.groups,
            })
        })();
        if let Some(staging) = temp_staging {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// The plan of a plugin that is installed but not trusted yet: what the plugin manager's
    /// "Review permissions…" button shows (the same prompt as an install). `None` when the plugin
    /// has nothing left to approve.
    pub fn plugin_approval_plan(&self, id: &str) -> Result<Option<PluginInstallPlan>> {
        let plan = PluginInstallPlan::for_review(self, id)?;
        Ok(plan.needs_approval.then_some(plan))
    }

    /// Grants the permissions the user approved for an installed plugin (a subset is fine), marks
    /// the rest of what was pending as shown, and turns the plugin back on.
    ///
    /// Returns the required ids still not allowed (empty when the plugin may run).
    pub fn approve_pending_plugin_permissions(
        &mut self,
        id: &str,
        approved: &[String],
    ) -> Result<Vec<String>> {
        let (declared, pending) = {
            let rec = self
                .plugins
                .get(id)
                .with_context(|| format!("unknown plugin id: {id}"))?;
            (
                declared_permissions(&rec.manifest),
                rec.summary.pending_approval.clone(),
            )
        };
        let record = self.grant_records.entry(id.to_owned()).or_default();
        for perm in approved {
            if pending.iter().any(|p| p == perm) {
                record.grant(perm);
            }
        }
        // Everything the prompt listed is shown now, including the ids the user left unticked: a
        // refusal is not asked again unless the plugin changes it.
        record.remember_shown(&declared);
        let grants = record.grants_for(&declared);
        let remaining: Vec<String> = pending
            .iter()
            .filter(|p| !record.is_granted(p))
            .cloned()
            .collect();
        let mut enabled_now = false;
        if let Some(rec) = self.plugins.get_mut(id) {
            rec.grants = grants.clone();
            rec.summary.pending_approval = remaining.clone();
            enabled_now = remaining.is_empty() && rec.requested_enabled;
            rec.summary.enabled = enabled_now;
        }
        if let Ok(mut st) = self.shared_imports.lock() {
            st.grants.insert(id.to_owned(), grants);
        }
        self.persist_grants();
        self.persist_enabled_state();
        if enabled_now {
            self.set_next_lifecycle_reason(id, LifecycleReason::AddonEnable, None);
            self.with_event_bus(|bus| bus.clear_failure(id));
            if let Err(err) = self.start_plugin(id) {
                log::warn!("approved plugin '{id}' could not start: {err:#}");
            }
        }
        Ok(remaining)
    }

    /// Installs (or upgrades) a Zinc plugin from:
    /// - a plugin directory containing `manifest.json` and its entry `.wasm` file,
    /// - a `manifest.json` file inside a plugin directory, or
    /// - a `.znplugin`, `.zplugin`, or `.zip` archive containing `manifest.json`.
    ///
    /// Nothing is granted beyond what the user allowed: `approved` carries the ids they ticked in
    /// the prompt ([`Self::plan_plugin_install`] supplies it). A caller with no prompt (`None`)
    /// gets only the low-risk required ids of a fresh install, and an update that adds
    /// permissions stays off with `pending_approval` until they are approved.
    ///
    /// Validates the manifest and entry binary strictly (preventing path traversal), copies the
    /// package into `plugins_dir/<safe_id>`, registers it in runtime state, persists `state.json`
    /// and `grants.json`, starts it if enabled, and returns its summary.
    pub fn install_plugin_with_approval(
        &mut self,
        source: &Path,
        approved: Option<&[String]>,
    ) -> Result<PluginSummary> {
        let plugins_dir = self
            .plugins_dir
            .clone()
            .or_else(user_plugins_dir)
            .ok_or_else(|| anyhow::anyhow!("plugin install directory is not configured"))?;
        fs::create_dir_all(&plugins_dir).with_context(|| {
            format!(
                "failed to create plugins directory {}",
                plugins_dir.display()
            )
        })?;
        self.plugins_dir = Some(plugins_dir.clone());
        if self.state_file.is_none() {
            self.state_file = Some(plugins_dir.join("state.json"));
        }
        if self.grants_file.is_none() {
            self.grants_file = Some(plugins_dir.join("grants.json"));
        }
        if self.prefs_dir.is_none() {
            self.prefs_dir = Some(plugins_dir.join("prefs"));
        }
        if self.mcp_exposure_file.is_none() {
            self.mcp_exposure_file = Some(plugins_dir.join("mcp-exposure.json"));
        }
        if let Ok(mut st) = self.shared_imports.lock() {
            if st.data_root.is_none() {
                st.data_root = Some(plugins_dir.join("data"));
            }
            if st.temp_root.is_none() {
                st.temp_root = Some(plugins_dir.join("temp"));
            }
            if st.prefs_dir.is_none() {
                st.prefs_dir = self.prefs_dir.clone();
            }
            if st.secrets_dir.is_none() {
                st.secrets_dir = Some(plugins_dir.join("secrets"));
            }
        }

        let (source_root, temp_staging) = resolve_package_root(source)?;
        let result = (|| -> Result<PluginSummary> {
            let manifest_path = source_root.join("manifest.json");
            if !manifest_path.is_file() {
                bail!("manifest.json not found in plugin package");
            }
            let raw_manifest = zn_i18n::read_file_bounded(
                &manifest_path,
                zn_i18n::MAX_MANIFEST_JSON_BYTES,
            )
            .with_context(|| format!("failed to read {}", manifest_path.display()))?;
            let (manifest, _full_json, _wasm_rel) =
                validate_plugin_manifest_json(&raw_manifest, &source_root)?;
            let id = manifest.id.clone();
            self.ensure_id_has_own_folders(&id)?;

            let dest_dir = plugins_dir.join(safe_plugin_filename(&id));
            let same_dir = fs::canonicalize(&source_root)
                .ok()
                .zip(fs::canonicalize(&dest_dir).ok())
                .is_some_and(|(a, b)| a == b);

            let prev_manifest = self.plugins.get(&id).map(|r| r.manifest.clone());
            let prev_grant_record = self.grant_records.get(&id).cloned();
            let prev_intent = self.plugins.get(&id).map(|r| r.requested_enabled);
            let prev_mcp_exposed = self.plugins.get(&id).is_some_and(|r| r.mcp_exposed);
            let prev_version = self.plugins.get(&id).map(|r| r.summary.version.clone());

            let replace_reason = install_reason(prev_version.as_deref(), &manifest.version);
            if self.plugins.contains_key(&id) {
                // The old version stops with `shutdown` (and `uninstall` when it is replaced).
                self.set_next_stop_reason(&id, replace_reason);
                let _ = self.stop_plugin(&id);
            }

            // Clear stale AOT cache on install/upgrade so new .wasm binaries recompile cleanly.
            let stale_cwasm = cwasm_path_for(&self.cache_dir, &id);
            if stale_cwasm.is_file() {
                let _ = fs::remove_file(&stale_cwasm);
            }
            let _ = fs::remove_file(format_cwasm_path(&self.cache_dir, &id));

            if !same_dir {
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let copy_staging =
                    plugins_dir.join(format!(".install-{}-{nanos}", safe_plugin_filename(&id)));
                if let Err(err) = copy_plugin_dir_safe(&source_root, &copy_staging) {
                    let _ = fs::remove_dir_all(&copy_staging);
                    return Err(err);
                }
                if dest_dir.exists() {
                    fs::remove_dir_all(&dest_dir).with_context(|| {
                        format!(
                            "failed to replace existing plugin directory {}",
                            dest_dir.display()
                        )
                    })?;
                }
                if let Err(rename_err) = fs::rename(&copy_staging, &dest_dir) {
                    let _ = fs::remove_dir_all(&copy_staging);
                    return Err(rename_err).with_context(|| {
                        format!(
                            "failed to finalize plugin install at {}",
                            dest_dir.display()
                        )
                    });
                }
            }

            // Permissions: only what the user allowed is granted (old `installLocked`).
            let decision = decide_grants(
                prev_manifest.as_ref(),
                &manifest,
                prev_grant_record.as_ref(),
                approved,
                prev_intent,
            );
            let pending_approval = decision.pending_approval.clone();
            let intent = decision.intent;
            let enabled = decision.enabled;

            let mut saved_enabled = HashMap::new();
            saved_enabled.insert(id.clone(), intent);
            let mut saved_grants = GrantMap::new();
            saved_grants.insert(id.clone(), decision.record.clone());
            let mut saved_mcp_exposure = HashMap::new();
            saved_mcp_exposure.insert(id.clone(), prev_mcp_exposed);

            let installed_manifest = dest_dir.join("manifest.json");
            let record = load_plugin_record(
                &dest_dir,
                &installed_manifest,
                &self.cache_dir,
                self.prefs_dir.as_deref(),
                false,
                &saved_enabled,
                &saved_grants,
                &saved_mcp_exposure,
            )
            .map(|mut loaded| {
                loaded.summary.enabled = enabled;
                loaded.summary.pending_approval = pending_approval.clone();
                loaded.requested_enabled = intent;
                loaded
            })?;

            if let Ok(mut st) = self.shared_imports.lock() {
                st.grants.insert(id.clone(), record.grants.clone());
                st.manifests.insert(id.clone(), record.manifest.clone());
                st.default_prefs
                    .insert(id.clone(), record.default_prefs.clone());
                st.user_prefs.insert(id.clone(), record.user_prefs.clone());
                st.plugin_dirs
                    .insert(id.clone(), record.summary.plugin_dir.clone());
                st.static_mcp_tools
                    .insert(id.clone(), record.static_mcp_tools.clone());
            }

            let should_start = record.summary.enabled
                && (record.summary.world == "language-pack"
                    || record
                        .summary
                        .wasm_path
                        .as_ref()
                        .is_some_and(|p| p.is_file()));
            self.plugins.insert(id.clone(), record);
            self.grant_records.insert(id.clone(), decision.record);

            self.persist_enabled_state();
            self.persist_grants();
            self.persist_mcp_exposure();

            if should_start {
                // `install` runs before `startup`, with `addon-install` / `addon-upgrade` /
                // `addon-downgrade` and the version that was installed before.
                self.set_next_lifecycle_reason(&id, replace_reason, prev_version.as_deref());
                if let Err(err) = self.start_plugin(&id) {
                    log::warn!("installed plugin '{id}' could not start immediately: {err:#}");
                }
            }

            Ok(self
                .plugins
                .get(&id)
                .expect("just-inserted plugin record")
                .summary
                .clone())
        })();

        if let Some(staging) = temp_staging {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    /// Refuses an id whose folders and files are another installed plugin's: names on disk drop case (Windows,
    /// macOS) and turn `+` into `_`, so installing it would replace that plugin and read its data and keys.
    fn ensure_id_has_own_folders(&self, id: &str) -> Result<()> {
        let folder = |id: &str| {
            safe_plugin_filename(id)
                .trim_end_matches('.')
                .to_ascii_lowercase()
        };
        let wanted = folder(id);
        if let Some(other) = self
            .plugins
            .keys()
            .find(|other| other.as_str() != id && folder(other) == wanted)
        {
            bail!(
                "\"{id}\" cannot be installed: its name is too close to the installed plugin \"{other}\". \
                 Uninstall that plugin first."
            );
        }
        Ok(())
    }

    /// Uninstalls a plugin, keeping its `data/<id>` folder, secrets and temp files when
    /// `keep_data` is set (the old `uninstall(id, { keepData })`).
    ///
    /// Runs `shutdown` then `uninstall` (`addon-uninstall`), removes it from runtime state,
    /// grants and enabled state, and deletes its package directory (only when strictly inside
    /// `self.plugins_dir`), its `prefs/<id>.json`, its `data/<id>` folder, its secrets file,
    /// its `temp/<id>` folder and its `.cwasm` cache file. The design deletes the data by
    /// default (`lifecycle.md`).
    pub fn uninstall_plugin_keeping_data(&mut self, id: &str, keep_data: bool) -> Result<String> {
        let (plugin_name, plugin_dir) = {
            let rec = self
                .plugins
                .get(id)
                .with_context(|| format!("unknown plugin id: {id}"))?;
            (rec.summary.name.clone(), rec.summary.plugin_dir.clone())
        };
        // The folders of this plugin, before its record goes away.
        let (data_dir, temp_dir, secrets_dir) = self
            .shared_imports
            .lock()
            .map(|st| {
                (
                    st.data_root.clone().map(|d| d.join(safe_plugin_filename(id))),
                    st.temp_root.clone().map(|d| d.join(safe_plugin_filename(id))),
                    st.secrets_dir.clone(),
                )
            })
            .unwrap_or((None, None, None));

        // `shutdown` then `uninstall`, with `addon-uninstall`.
        self.set_next_stop_reason(id, LifecycleReason::AddonUninstall);
        let _ = self.stop_plugin(id);
        self.plugins.remove(id);
        self.web_extractor_handlers.remove(id);
        self.grant_records.remove(id);
        self.runtime_contributions.retain(|c| c.plugin_id != id);

        if let Ok(mut st) = self.shared_imports.lock() {
            st.grants.remove(id);
            st.manifests.remove(id);
            st.default_prefs.remove(id);
            st.user_prefs.remove(id);
            st.plugin_dirs.remove(id);
            st.static_mcp_tools.remove(id);
            st.runtime_mcp_tools.remove(id);
            st.removed_static_mcp_tools.remove(id);
            st.reader_subscriptions.remove(id);
            st.runtime_contributions.retain(|c| c.plugin_id != id);
        }

        // Delete package files ONLY if the plugin directory lives strictly inside `self.plugins_dir`.
        if let Some(root_dir) = &self.plugins_dir {
            if root_dir.exists() && plugin_dir.exists() {
                if let (Ok(canon_root), Ok(canon_plugin)) =
                    (fs::canonicalize(root_dir), fs::canonicalize(&plugin_dir))
                {
                    if canon_plugin.starts_with(&canon_root) && canon_plugin != canon_root {
                        fs::remove_dir_all(&canon_plugin).with_context(|| {
                            format!(
                                "failed to delete installed plugin directory {}",
                                canon_plugin.display()
                            )
                        })?;
                    }
                }
            }
        }

        if let Some(prefs_dir) = &self.prefs_dir {
            let prefs_file = prefs_file_for(prefs_dir, id);
            if prefs_file.is_file() {
                let _ = fs::remove_file(&prefs_file);
            }
        }

        if !keep_data {
            // The plugin's own data, its API keys and its temp files never outlive it.
            if let Some(dir) = data_dir {
                if dir.is_dir() {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
            if let Some(dir) = temp_dir {
                if dir.is_dir() {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
            if let Some(dir) = secrets_dir {
                if let Err(err) = crate::plugin_secrets::delete_file(&dir, id) {
                    log::warn!("plugin '{id}': {err}");
                }
            }
        }

        let cwasm_file = cwasm_path_for(&self.cache_dir, id);
        if cwasm_file.is_file() {
            let _ = fs::remove_file(&cwasm_file);
        }
        let _ = fs::remove_file(format_cwasm_path(&self.cache_dir, id));

        self.persist_enabled_state();
        self.persist_grants();
        self.persist_mcp_exposure();

        Ok(plugin_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(value: Value) -> PluginManifest {
        serde_json::from_value(value).expect("manifest")
    }

    fn low_manifest() -> PluginManifest {
        manifest(json!({
            "id": "low@zinc.test",
            "name": "Low",
            "version": "1.0.0",
            "permissions": { "capabilities": ["library.read"] },
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin" }
        }))
    }

    fn risky_manifest(version: &str) -> PluginManifest {
        manifest(json!({
            "id": "risky@zinc.test",
            "name": "Risky",
            "version": version,
            "permissions": {
                "capabilities": ["library.read", "library.erase"],
                "net": { "hosts": ["*"] }
            },
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin" }
        }))
    }

    #[test]
    fn a_fresh_install_without_a_prompt_grants_only_the_low_risk_ids() {
        let m = risky_manifest("1.0.0");
        let d = decide_grants(None, &m, None, None, None);
        let g = d.record.grants_for(&declared_permissions(&m));
        assert_eq!(g.capabilities, vec!["library.read".to_owned()]);
        assert!(g.net_hosts.is_empty(), "a `*` net host is high risk");
        assert!(d.pending_approval.is_empty());
        assert!(
            d.enabled,
            "only low-risk permissions never block an install"
        );
        assert!(
            d.record.has_seen("library.erase") || d.record.has_seen("net.hosts:*"),
            "the prompt showed every declared permission"
        );
    }

    #[test]
    fn approving_a_subset_grants_exactly_that_subset() {
        let m = risky_manifest("1.0.0");
        let approved = vec!["net.hosts:*".to_owned()];
        let d = decide_grants(None, &m, None, Some(&approved), None);
        let g = d.record.grants_for(&declared_permissions(&m));
        assert_eq!(
            g.net_hosts,
            vec!["*".to_owned()],
            "a ticked high-risk host is granted"
        );
        assert!(
            g.capabilities.is_empty(),
            "an unticked capability is refused"
        );
        assert!(d.enabled);
    }

    #[test]
    fn an_update_adding_permissions_stays_off_until_approved() {
        let mut record = GrantRecord::default();
        record.grant("library.read");
        record.seen = vec!["library.read".to_owned()];
        let next = risky_manifest("1.1.0");
        let d = decide_grants(
            Some(&low_manifest()),
            &next,
            Some(&record),
            None,
            Some(true),
        );
        assert!(!d.enabled, "an update that adds permissions must stay off");
        assert!(
            d.pending_approval.contains(&"library.erase".to_owned())
                || d.pending_approval.contains(&"net.hosts:*".to_owned()),
            "the new permissions wait for approval: {:?}",
            d.pending_approval
        );
        assert!(
            d.record.has_seen("library.read"),
            "a permission the user already decided is not asked again"
        );
        assert!(
            !d.record.has_seen("net.hosts:*"),
            "a pending permission is not marked shown, so a restart still holds the plugin back"
        );

        // Approving everything pending turns it back on and grants what was ticked.
        let approved = d.pending_approval.clone();
        // The update is installed again with the prompt's answers.
        let d2 = decide_grants(
            Some(&low_manifest()),
            &next,
            Some(&d.record),
            Some(&approved),
            Some(true),
        );
        assert!(d2.enabled);
        let g2 = d2.record.grants_for(&declared_permissions(&next));
        assert!(g2.net_hosts.contains(&"*".to_owned()));
    }

    #[test]
    fn the_plan_lists_the_groups_and_pre_ticked_ids_of_a_fresh_install() {
        let runtime = PluginHostRuntime::empty();
        let tmp = std::env::temp_dir().join(format!(
            "zinc-plan-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::write(
            tmp.join("manifest.json"),
            serde_json::to_string(&json!({
                "manifest_version": 1,
                "id": "plan@zinc.test",
                "name": "Plan Demo",
                "version": "1.0.0",
                "description": "A package to inspect",
                "author": "Someone",
                "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin" },
                "permissions": {
                    "capabilities": ["library.read", "library.erase"],
                    "net": { "hosts": ["api.crossref.org", "*"] }
                },
                "optional_permissions": { "capabilities": ["ui.theme"] }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(tmp.join("plugin.wasm"), b"\0asm\x01\0\0\0").unwrap();

        let plan = runtime.plan_plugin_install(&tmp).expect("plan");
        assert_eq!(plan.id, "plan@zinc.test");
        assert_eq!(plan.name, "Plan Demo");
        assert_eq!(plan.action, InstallAction::Install);
        assert_eq!(plan.description.as_deref(), Some("A package to inspect"));
        assert_eq!(plan.author.as_deref(), Some("Someone"));
        assert!(plan.needs_approval);
        assert!(
            plan.required.contains(&"library.read".to_owned())
                && plan.required.contains(&"net.hosts:*".to_owned()),
            "required ids include the net hosts: {:?}",
            plan.required
        );
        assert!(
            plan.optional.contains(&"ui.theme".to_owned()),
            "optional ids are listed, never required"
        );
        assert_eq!(
            plan.default_granted,
            vec!["library.read".to_owned()],
            "only the low-risk required id is pre-ticked"
        );
        let mut tiers: Vec<&str> = plan.groups.iter().map(|g| g.tier.as_str()).collect();
        tiers.sort();
        tiers.dedup();
        assert!(tiers.contains(&"high"), "a `*` net host is high risk");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn an_unsupported_file_is_reported_without_installing() {
        let runtime = PluginHostRuntime::empty();
        let tmp = std::env::temp_dir().join(format!(
            "zinc-plan-bad-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("plugin.txt"), b"not a plugin").unwrap();
        let err = runtime
            .plan_plugin_install(&tmp.join("plugin.txt"))
            .expect_err("a text file is not a plugin package");
        assert!(format!("{err:#}").contains("unsupported plugin file"));
        assert!(runtime.list_plugins().is_empty(), "nothing was installed");
        let _ = fs::remove_dir_all(&tmp);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zinc-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn package(dir: &Path, id: &str, version: &str) {
        fs::create_dir_all(dir).unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "id": id,
            "name": "Folder names",
            "version": version,
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin" }
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("plugin.wasm"), b"\0asm\x01\0\0\0").unwrap();
    }

    /// A runtime that keeps everything under `root/installed-here`.
    fn runtime_in(root: &Path) -> PluginHostRuntime {
        let home = root.join("home");
        PluginHostRuntime::discover_with_options(
            &[(home.clone(), false)],
            root.join("cache"),
            Some(home.join("state.json")),
        )
        .unwrap()
    }

    #[test]
    fn an_id_differing_only_in_case_or_plus_cannot_replace_another_plugin() {
        let root = temp_dir("id-collision");
        package(&root.join("first"), "a_b@zinc.test", "1.0.0");
        package(&root.join("case"), "A_b@zinc.test", "1.0.0");
        package(&root.join("plus"), "a+b@zinc.test", "1.0.0");
        let mut runtime = runtime_in(&root);
        runtime.install_plugin_from_path(&root.join("first")).unwrap();

        for other in ["case", "plus"] {
            assert!(runtime.plan_plugin_install(&root.join(other)).is_err());
            assert!(runtime
                .install_plugin_from_path(&root.join(other))
                .is_err());
        }
        let manifest = fs::read_to_string(root.join("home/a_b@zinc.test/manifest.json")).unwrap();
        assert!(manifest.contains("a_b@zinc.test"), "the first plugin is untouched");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstall_removes_the_folders_the_plugin_wrote_to() {
        let root = temp_dir("uninstall-data");
        package(&root.join("plus"), "a+b@zinc.test", "1.0.0");
        let mut runtime = runtime_in(&root);
        runtime.install_plugin_from_path(&root.join("plus")).unwrap();
        // `fs` writes of the plugin go to the file-safe name.
        let folders = [root.join("home/data/a_b@zinc.test"), root.join("home/temp/a_b@zinc.test")];
        for folder in &folders {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("note.txt"), b"x").unwrap();
        }

        runtime.uninstall_plugin("a+b@zinc.test").unwrap();
        assert!(folders.iter().all(|f| !f.exists()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_manifest_id_that_is_a_path_is_not_listed() {
        let root = temp_dir("path-id");
        package(&root.join("home/sneaky"), "../../outside", "1.0.0");
        assert!(runtime_in(&root).list_plugins().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn old_build_plugins_are_copied_once_and_never_override_or_return() {
        let root = temp_dir("legacy-import");
        let (legacy, current) = (root.join("legacy"), root.join("home"));
        package(&legacy.join("installed/old@zinc.test"), "old@zinc.test", "1.0.0");
        package(&legacy.join("installed/new@zinc.test"), "new@zinc.test", "1.0.0");
        package(&current.join("new@zinc.test"), "new@zinc.test", "2.0.0");

        import_legacy_plugins(&legacy, &current);
        let version = |id: &str| runtime_in(&root).get_plugin(id).map(|p| p.version);
        assert_eq!(version("old@zinc.test").as_deref(), Some("1.0.0"));
        assert_eq!(version("new@zinc.test").as_deref(), Some("2.0.0"));

        fs::remove_dir_all(current.join("old@zinc.test")).unwrap();
        import_legacy_plugins(&legacy, &current);
        assert_eq!(version("old@zinc.test"), None, "an uninstalled plugin stays gone");
        let _ = fs::remove_dir_all(&root);
    }
}
