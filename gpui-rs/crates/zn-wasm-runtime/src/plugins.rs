//! Zinc WASM Plugin Host (`PluginHostRuntime`) built on Wasmtime 50.0.3 and `zn-plugin-sup`.
//!
//! Discovers installed plugins in `%APPDATA%\zotero-next\plugins` (and workspace
//! `plugin-api/samples` for demo/dev visibility), parses each `manifest.json` using
//! `zn_plugin_sup::PluginManifest`, evaluates risk-tiered permissions via
//! `zn_plugin_sup::declared_permissions` / `describe_permissions`, precompiles `.wasm`
//! artifacts to host-managed `.cwasm` cache files, and inspects WIT/core exports.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasmtime::component::types::ComponentItem;
use wasmtime::component::Component;
use wasmtime::{Linker, Module};
use zn_plugin_sup::{
    DeclaredPermissions, PluginManifest, PromptGroup, declared_permissions, describe_permissions,
};

use crate::plugin_ui::{
    PluginMcpToolDef, PluginReaderHookEvent, PluginUiAction, PluginUiNode, PluginUiTree,
    build_manifest_fallback_tree, default_mcp_input_schema,
};
use crate::sandbox::{WasmArtifactKind, WasmSandboxEngine, default_cwasm_cache_dir};

/// Kind of UI or service extension contributed by a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContributionKind {
    Command,
    Menu,
    ItemPaneSection,
    Column,
    PreferencePane,
    ReaderButton,
    ReaderEvent,
    UriScheme,
    McpTool,
}

/// Static (manifest-declared) or dynamically registered plugin contribution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginContribution {
    pub plugin_id: String,
    pub kind: ContributionKind,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_l10n: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accelerator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

/// User-facing summary of a discovered plugin and its evaluated permission tiers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub world: String,
    /// Risk-tiered permission groups evaluated by `zn_plugin_sup::describe_permissions`.
    pub permissions: Vec<PromptGroup>,
    /// Flat declared capability / net-host / shell-scheme lists from `zn_plugin_sup::declared_permissions`.
    pub declared_permissions: DeclaredPermissions,
    pub aot_cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwasm_path: Option<PathBuf>,
    pub plugin_dir: PathBuf,
    pub is_sample: bool,
}

/// Detailed Wasmtime inspection of a plugin's `.wasm` component or core module.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmInspection {
    pub plugin_id: String,
    pub wasm_path: PathBuf,
    pub size_bytes: u64,
    pub kind: WasmArtifactKind,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
    pub aot_cached: bool,
}

struct LoadedPluginRecord {
    summary: PluginSummary,
    manifest: PluginManifest,
    raw_manifest: Value,
    static_contributions: Vec<PluginContribution>,
    prefs: BTreeMap<String, Value>,
    ui_trees: BTreeMap<String, PluginUiTree>,
    last_status_note: Option<String>,
}

/// Host runtime managing discovered Zinc WASM plugins, their permissions,
/// AOT `.cwasm` cache, and UI/MCP contributions.
///
/// The underlying Wasmtime [`WasmSandboxEngine`] is initialized lazily on first
/// `.wasm` inspection, precompilation, or execution so startup stays fast and
/// memory-light when no WASM plugin binaries are active.
pub struct PluginHostRuntime {
    sandbox: OnceLock<Result<WasmSandboxEngine, String>>,
    cache_dir: PathBuf,
    state_file: Option<PathBuf>,
    plugins: BTreeMap<String, LoadedPluginRecord>,
    runtime_contributions: Vec<PluginContribution>,
}

impl std::fmt::Debug for PluginHostRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHostRuntime")
            .field("cache_dir", &self.cache_dir)
            .field("plugin_count", &self.plugins.len())
            .field("sandbox_initialized", &self.sandbox.get().is_some())
            .finish()
    }
}

impl PluginHostRuntime {
    /// Creates an empty plugin host runtime without touching the filesystem or Wasmtime.
    /// Used during fast first-paint startup before background plugin discovery completes.
    pub fn empty() -> Self {
        Self {
            sandbox: OnceLock::new(),
            cache_dir: default_cwasm_cache_dir().join("plugins"),
            state_file: user_plugins_dir().map(|d| d.join("state.json")),
            plugins: BTreeMap::new(),
            runtime_contributions: Vec::new(),
        }
    }

    /// Discovers plugins from `%APPDATA%\zotero-next\plugins` (or `ZN_PLUGINS_DIR` /
    /// platform config dir) AND workspace `plugin-api/samples` for demo/dev visibility.
    pub fn discover() -> Self {
        let mut roots: Vec<(PathBuf, bool)> = Vec::new();
        if let Some(user_dir) = user_plugins_dir() {
            roots.push((user_dir, false));
        }
        if let Some(samples_dir) = find_samples_plugins_dir() {
            roots.push((samples_dir, true));
        }

        let cache_dir = default_cwasm_cache_dir().join("plugins");
        let state_file = user_plugins_dir().map(|d| d.join("state.json"));
        Self::discover_with_options(&roots, cache_dir, state_file).unwrap_or_else(|err| {
            log::error!("PluginHostRuntime::discover failed: {err:#}");
            panic!("failed to initialize PluginHostRuntime: {err:#}");
        })
    }

    /// Discovers plugins from explicit `(directory, is_sample)` roots with a custom `.cwasm` cache dir.
    ///
    /// Only reads lightweight `manifest.json` metadata and declared contributions; Wasmtime
    /// Cranelift is not initialized until a `.wasm` binary is actually inspected or invoked.
    pub fn discover_with_options(
        roots: &[(PathBuf, bool)],
        cache_dir: PathBuf,
        state_file: Option<PathBuf>,
    ) -> Result<Self> {
        let saved_enabled = state_file
            .as_deref()
            .and_then(load_enabled_map)
            .unwrap_or_default();

        let mut plugins = BTreeMap::new();
        for (root, is_sample) in roots {
            if !root.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let plugin_dir = entry.path();
                if !plugin_dir.is_dir() {
                    continue;
                }
                let manifest_path = plugin_dir.join("manifest.json");
                if !manifest_path.is_file() {
                    continue;
                }
                match load_plugin_record(
                    &plugin_dir,
                    &manifest_path,
                    &cache_dir,
                    *is_sample,
                    &saved_enabled,
                ) {
                    Ok(record) => {
                        let id = record.summary.id.clone();
                        // Installed user plugins take precedence over workspace samples with the same ID.
                        if plugins.contains_key(&id) && *is_sample {
                            continue;
                        }
                        plugins.insert(id, record);
                    }
                    Err(err) => {
                        log::warn!(
                            "skipping invalid plugin manifest {}: {err:#}",
                            manifest_path.display()
                        );
                    }
                }
            }
        }

        Ok(Self {
            sandbox: OnceLock::new(),
            cache_dir,
            state_file,
            plugins,
            runtime_contributions: Vec::new(),
        })
    }

    fn sandbox_try(&self) -> Result<&WasmSandboxEngine> {
        match self
            .sandbox
            .get_or_init(|| WasmSandboxEngine::new().map_err(|err| format!("{err:#}")))
        {
            Ok(engine) => Ok(engine),
            Err(msg) => bail!("failed to initialize WasmSandboxEngine: {msg}"),
        }
    }

    /// Returns whether the underlying Wasmtime [`WasmSandboxEngine`] has been initialized yet.
    pub fn is_sandbox_initialized(&self) -> bool {
        self.sandbox.get().is_some()
    }

    /// Returns a reference to the underlying [`WasmSandboxEngine`], lazily initializing
    /// Wasmtime on first access.
    pub fn sandbox(&self) -> &WasmSandboxEngine {
        self.sandbox_try().unwrap_or_else(|err| {
            log::error!("PluginHostRuntime::sandbox failed to initialize Wasmtime: {err:#}");
            panic!("{err:#}");
        })
    }

    /// Lists all discovered plugins sorted by ID.
    pub fn list_plugins(&self) -> Vec<PluginSummary> {
        self.plugins.values().map(|r| r.summary.clone()).collect()
    }

    /// Looks up a discovered plugin summary by ID.
    pub fn get_plugin(&self, id: &str) -> Option<PluginSummary> {
        self.plugins.get(id).map(|r| r.summary.clone())
    }

    /// Returns the parsed `zn_plugin_sup::PluginManifest` for a plugin ID.
    pub fn manifest(&self, id: &str) -> Option<&PluginManifest> {
        self.plugins.get(id).map(|r| &r.manifest)
    }

    /// Enables or disables a plugin by ID, persisting the state if a state file is configured.
    /// Returns the updated `enabled` flag.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<bool> {
        let rec = self
            .plugins
            .get_mut(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        rec.summary.enabled = enabled;
        self.persist_enabled_state();
        Ok(enabled)
    }

    /// AOT-precompiles a plugin's `.wasm` binary to a host-managed `.cwasm` cache file.
    pub fn precompile_plugin(&mut self, id: &str) -> Result<PathBuf> {
        let wasm_path = {
            let rec = self
                .plugins
                .get(id)
                .with_context(|| format!("unknown plugin id: {id}"))?;
            rec.summary
                .wasm_path
                .clone()
                .with_context(|| format!("plugin '{id}' has no compiled .wasm file on disk"))?
        };
        if !wasm_path.is_file() {
            bail!(
                "plugin '{id}' wasm binary does not exist at {}",
                wasm_path.display()
            );
        }

        let wasm_bytes = fs::read(&wasm_path)
            .with_context(|| format!("failed to read {}", wasm_path.display()))?;
        let cwasm_path = cwasm_path_for(&self.cache_dir, id);
        let artifact = self
            .sandbox_try()?
            .precompile_and_cache(&wasm_bytes, &cwasm_path)?;

        if let Some(rec) = self.plugins.get_mut(id) {
            rec.summary.aot_cached = true;
            rec.summary.cwasm_path = Some(artifact.cache_path.clone());
        }
        Ok(artifact.cache_path)
    }

    /// Registers an additional runtime contribution (menu, column, item-pane section, reader button).
    pub fn register_contribution(&mut self, contribution: PluginContribution) {
        self.runtime_contributions.push(contribution);
    }

    /// Lists all contributions from currently enabled plugins (both manifest-declared and runtime-registered).
    pub fn contributions(&self) -> Vec<PluginContribution> {
        let mut out = Vec::new();
        for rec in self.plugins.values() {
            if rec.summary.enabled {
                out.extend(rec.static_contributions.iter().cloned());
            }
        }
        for c in &self.runtime_contributions {
            let enabled = self
                .plugins
                .get(&c.plugin_id)
                .is_none_or(|r| r.summary.enabled);
            if enabled {
                out.push(c.clone());
            }
        }
        out
    }

    /// Inspects a plugin's `.wasm` binary using Wasmtime 50.0.3, returning its kind
    /// (component vs core module), size, imports, exports, and AOT cache status.
    pub fn inspect_wasm(&self, id: &str) -> Result<WasmInspection> {
        let rec = self
            .plugins
            .get(id)
            .with_context(|| format!("unknown plugin id: {id}"))?;
        let wasm_path = rec
            .summary
            .wasm_path
            .clone()
            .with_context(|| format!("plugin '{id}' has no .wasm binary on disk"))?;
        if !wasm_path.is_file() {
            bail!(
                "plugin '{id}' wasm binary does not exist at {}",
                wasm_path.display()
            );
        }

        let bytes = fs::read(&wasm_path)
            .with_context(|| format!("failed to read {}", wasm_path.display()))?;
        let size_bytes = bytes.len() as u64;
        let kind = WasmSandboxEngine::detect_wasm_kind(&bytes)?;
        let engine = self.sandbox_try()?.engine();

        let (imports, exports) = match kind {
            WasmArtifactKind::Component => {
                let comp = Component::new(engine, &bytes).map_err(|e| {
                    anyhow::anyhow!("failed to inspect component {}: {e:#}", wasm_path.display())
                })?;
                let ct = comp.component_type();
                let mut imports = Vec::new();
                for (name, ext) in ct.imports(engine) {
                    if let ComponentItem::ComponentInstance(ci) = ext.ty {
                        for (fn_name, _) in ci.exports(engine) {
                            imports.push(format!("{name}#{fn_name}"));
                        }
                    } else {
                        imports.push(name.to_owned());
                    }
                }
                let mut exports = Vec::new();
                for (name, ext) in ct.exports(engine) {
                    if let ComponentItem::ComponentInstance(ci) = ext.ty {
                        for (fn_name, _) in ci.exports(engine) {
                            exports.push(format!("{name}#{fn_name}"));
                        }
                    } else {
                        exports.push(name.to_owned());
                    }
                }
                (imports, exports)
            }
            WasmArtifactKind::Module => {
                let module = Module::new(engine, &bytes).map_err(|e| {
                    anyhow::anyhow!("failed to inspect module {}: {e:#}", wasm_path.display())
                })?;
                let imports = module
                    .imports()
                    .map(|imp| format!("{}::{}", imp.module(), imp.name()))
                    .collect();
                let exports = module.exports().map(|exp| exp.name().to_owned()).collect();
                (imports, exports)
            }
        };

        Ok(WasmInspection {
            plugin_id: id.to_owned(),
            wasm_path,
            size_bytes,
            kind,
            imports,
            exports,
            aot_cached: rec.summary.aot_cached,
        })
    }

    /// Renders (or retrieves) a plugin's declarative [`PluginUiTree`] for the given `surface`
    /// (e.g. `"item-pane-section"`, `"preferences-pane"`, `"card"`).
    ///
    /// If the plugin ships a `.wasm` binary exporting a linear-memory JSON UI entrypoint
    /// (`render_ui_json` / `ui_render`), it is executed inside `WasmSandboxEngine` under strict
    /// fuel and memory limits. Otherwise, falls back cleanly to manifest-declared `ui` schemas
    /// or structured preference/card panels.
    pub fn render_ui_tree(
        &mut self,
        plugin_id: &str,
        surface: &str,
        context: Option<Value>,
    ) -> Result<PluginUiTree, String> {
        let surface_key = if surface.trim().is_empty() {
            "preferences-pane"
        } else {
            surface.trim()
        };

        let wasm_candidate = {
            let rec = self
                .plugins
                .get(plugin_id)
                .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
            rec.summary.wasm_path.clone()
        };

        if let Some(wasm_path) = wasm_candidate {
            let prefs_snapshot = self
                .plugins
                .get(plugin_id)
                .map(|r| r.prefs.clone())
                .unwrap_or_default();
            let input = json!({
                "pluginId": plugin_id,
                "surface": surface_key,
                "prefs": prefs_snapshot,
                "context": context.unwrap_or(Value::Null),
            })
            .to_string();
            let cwasm_path = cwasm_path_for(&self.cache_dir, plugin_id);
            if let Some(output_json) = self.try_exec_wasm_json_export(
                &wasm_path,
                &cwasm_path,
                &["render_ui_json", "ui_render"],
                &input,
            ) {
                if let Some(tree) =
                    parse_wasm_ui_tree_output(&output_json, plugin_id, surface_key)
                {
                    if let Some(rec) = self.plugins.get_mut(plugin_id) {
                        rec.ui_trees.insert(surface_key.to_owned(), tree.clone());
                    }
                    return Ok(tree);
                }
            }
        }

        let rec = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;

        let tree = build_manifest_fallback_tree(
            &rec.summary.id,
            &rec.summary.name,
            &rec.summary.version,
            &rec.summary.world,
            rec.summary.description.as_deref(),
            rec.summary.author.as_deref(),
            &rec.summary.declared_permissions.capabilities,
            surface_key,
            &rec.prefs,
            &rec.raw_manifest,
            rec.last_status_note.as_deref(),
        );
        rec.ui_trees.insert(surface_key.to_owned(), tree.clone());
        Ok(tree)
    }

    /// Dispatches an interactive [`PluginUiAction`] to the target plugin, executing its WASM
    /// action export inside `WasmSandboxEngine` when available or updating its manifest-driven
    /// preferences and UI tree otherwise.
    pub fn invoke_ui_action(&mut self, action: PluginUiAction) -> Result<PluginUiTree, String> {
        let plugin_id = action.plugin_id.clone();
        let surface = action
            .payload
            .get("surface")
            .and_then(Value::as_str)
            .unwrap_or("preferences-pane")
            .to_owned();

        let wasm_candidate = {
            let rec = self
                .plugins
                .get(&plugin_id)
                .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
            rec.summary.wasm_path.clone()
        };

        if let Some(wasm_path) = wasm_candidate {
            let input = serde_json::to_string(&action).unwrap_or_else(|_| "{}".to_owned());
            let cwasm_path = cwasm_path_for(&self.cache_dir, &plugin_id);
            if let Some(output_json) = self.try_exec_wasm_json_export(
                &wasm_path,
                &cwasm_path,
                &["handle_ui_action", "on_ui_action"],
                &input,
            ) {
                if let Some(tree) = parse_wasm_ui_tree_output(&output_json, &plugin_id, &surface) {
                    if let Some(rec) = self.plugins.get_mut(&plugin_id) {
                        rec.ui_trees.insert(surface, tree.clone());
                    }
                    return Ok(tree);
                }
            }
        }

        // Manifest-backed interactive state update.
        let rec = self
            .plugins
            .get_mut(&plugin_id)
            .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;

        if action.control_id == "reset_prefs" {
            rec.prefs = extract_default_prefs(&rec.raw_manifest);
            rec.last_status_note = Some("Restored default plugin settings.".to_owned());
        } else if action.control_id == "refresh" {
            rec.last_status_note = Some("Refreshed plugin UI state.".to_owned());
        } else if let Some(pref_key) = action.control_id.strip_prefix("pref:") {
            let next_val = extract_control_value(&action.payload, rec.prefs.get(pref_key));
            rec.prefs.insert(pref_key.to_owned(), next_val);
            rec.last_status_note = Some(format!("Updated preference '{pref_key}'."));
        } else {
            if let Some(existing) = rec.prefs.get(&action.control_id).cloned() {
                let next_val = extract_control_value(&action.payload, Some(&existing));
                rec.prefs.insert(action.control_id.clone(), next_val);
            }
            rec.last_status_note = Some(format!("Handled action '{}'.", action.control_id));
        }

        let mut tree = build_manifest_fallback_tree(
            &rec.summary.id,
            &rec.summary.name,
            &rec.summary.version,
            &rec.summary.world,
            rec.summary.description.as_deref(),
            rec.summary.author.as_deref(),
            &rec.summary.declared_permissions.capabilities,
            &surface,
            &rec.prefs,
            &rec.raw_manifest,
            rec.last_status_note.as_deref(),
        );
        let _ = tree.root.apply_control_update(&action.control_id, &action.payload);
        rec.ui_trees.insert(surface, tree.clone());
        Ok(tree)
    }

    /// Dispatches a [`PluginReaderHookEvent`] to all enabled plugins that subscribe to reader
    /// events or declare reader capabilities, returning one response string per handling plugin.
    pub fn dispatch_reader_event(&self, event: &PluginReaderHookEvent) -> Vec<String> {
        let mut responses = Vec::new();
        let event_json = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_owned());

        for rec in self.plugins.values() {
            if !rec.summary.enabled {
                continue;
            }
            let subscribes_explicit = rec.static_contributions.iter().any(|c| {
                c.kind == ContributionKind::ReaderEvent && (c.id == event.kind || c.id == "*")
            }) || self.runtime_contributions.iter().any(|c| {
                c.plugin_id == rec.summary.id
                    && c.kind == ContributionKind::ReaderEvent
                    && (c.id == event.kind || c.id == "*")
            });
            let has_reader_surface = rec
                .static_contributions
                .iter()
                .any(|c| c.kind == ContributionKind::ReaderButton)
                || rec
                    .summary
                    .declared_permissions
                    .capabilities
                    .iter()
                    .any(|cap| cap == "reader.ui" || cap == "annotations.read");

            if !subscribes_explicit && !has_reader_surface {
                continue;
            }

            if let Some(ref wasm_path) = rec.summary.wasm_path {
                let cwasm_path = cwasm_path_for(&self.cache_dir, &rec.summary.id);
                if let Some(wasm_reply) = self.try_exec_wasm_json_export(
                    wasm_path,
                    &cwasm_path,
                    &["on_reader_event", "handle_reader_event"],
                    &event_json,
                ) {
                    responses.push(wasm_reply);
                    continue;
                }
            }

            let snippet = event
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let truncated: String = s.chars().take(60).collect();
                    format!(" \"{truncated}\"")
                })
                .unwrap_or_default();
            responses.push(format!(
                "{}: handled {} on {} p.{}{}",
                rec.summary.id,
                event.kind,
                event.item_key,
                event.page_index + 1,
                snippet
            ));
        }

        responses
    }

    /// Enumerates all [`PluginMcpToolDef`] tools exposed by currently enabled plugins.
    pub fn list_mcp_tools(&self) -> Vec<PluginMcpToolDef> {
        self.contributions()
            .into_iter()
            .filter(|c| c.kind == ContributionKind::McpTool)
            .map(|c| {
                let description = c
                    .title
                    .or_else(|| {
                        c.metadata
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default();
                let input_schema = c
                    .metadata
                    .get("input_schema")
                    .or_else(|| c.metadata.get("inputSchema"))
                    .cloned()
                    .unwrap_or_else(default_mcp_input_schema);
                PluginMcpToolDef {
                    plugin_id: c.plugin_id,
                    name: c.id,
                    description,
                    input_schema,
                }
            })
            .collect()
    }

    /// Attempts to execute a core Wasm linear-memory JSON entrypoint (`alloc(i32)->i32`,
    /// `<export>(i32, i32)->i64` packed `(ptr << 32) | len`, and `memory`) inside the
    /// fuel- and memory-limited [`WasmSandboxEngine`]. Returns `None` if the binary is a
    /// component or does not expose the JSON ABI, allowing clean fallback to manifest UI.
    fn try_exec_wasm_json_export(
        &self,
        wasm_path: &Path,
        cache_path: &Path,
        export_names: &[&str],
        input_json: &str,
    ) -> Option<String> {
        let bytes = fs::read(wasm_path).ok()?;
        if WasmSandboxEngine::detect_wasm_kind(&bytes).ok()? != WasmArtifactKind::Module {
            return None;
        }
        let sandbox = self.sandbox_try().ok()?;
        let module = sandbox.load_module_cached(wasm_path, cache_path).ok()?;
        let mut store = sandbox.new_store().ok()?;
        let linker = Linker::new(sandbox.engine());
        let instance = linker.instantiate(&mut store, &module).ok()?;
        let memory = instance.get_memory(&mut store, "memory")?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "alloc")
            .ok()?;

        let mut entrypoint = None;
        for name in export_names {
            if let Ok(f) = instance.get_typed_func::<(i32, i32), i64>(&mut store, name) {
                entrypoint = Some(f);
                break;
            }
        }
        let run = entrypoint?;

        let input_bytes = input_json.as_bytes();
        let len = i32::try_from(input_bytes.len()).ok()?;
        let ptr = alloc.call(&mut store, len).ok()?;
        if ptr < 0 {
            return None;
        }
        memory.write(&mut store, ptr as usize, input_bytes).ok()?;
        let packed = run.call(&mut store, (ptr, len)).ok()? as u64;
        let out_ptr = (packed >> 32) as usize;
        let out_len = (packed & 0xffff_ffff) as usize;
        if out_len > 4 * 1024 * 1024 {
            return None;
        }
        let mut out_buf = vec![0u8; out_len];
        memory.read(&store, out_ptr, &mut out_buf).ok()?;
        String::from_utf8(out_buf).ok()
    }

    fn persist_enabled_state(&self) {
        let Some(state_path) = self.state_file.as_deref() else {
            return;
        };
        if let Some(parent) = state_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let map: BTreeMap<&str, bool> = self
            .plugins
            .iter()
            .map(|(k, v)| (k.as_str(), v.summary.enabled))
            .collect();
        if let Ok(raw) = serde_json::to_string_pretty(&map) {
            let _ = fs::write(state_path, raw);
        }
    }
}

fn load_plugin_record(
    plugin_dir: &Path,
    manifest_path: &Path,
    cache_dir: &Path,
    is_sample: bool,
    saved_enabled: &HashMap<String, bool>,
) -> Result<LoadedPluginRecord> {
    let raw = fs::read_to_string(manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let manifest: PluginManifest = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse PluginManifest {}", manifest_path.display()))?;
    let full_json: Value = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse JSON {}", manifest_path.display()))?;

    if manifest.id.trim().is_empty() {
        bail!("manifest missing non-empty id");
    }

    let declared = declared_permissions(&manifest);
    let groups = describe_permissions(&manifest, None);

    let description = full_json
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            full_json
                .get("description_l10n")
                .and_then(Value::as_str)
                .map(|k| format!("l10n:{k}"))
        });
    let author = full_json
        .get("author")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let language = full_json
        .pointer("/main/language")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let world = full_json
        .pointer("/main/world")
        .and_then(Value::as_str)
        .unwrap_or("plugin")
        .to_owned();

    let wasm_rel = full_json
        .pointer("/main/wasm")
        .and_then(Value::as_str)
        .unwrap_or("plugin.wasm");
    let candidate_wasm = plugin_dir.join(wasm_rel);
    let wasm_path = if candidate_wasm.is_file() {
        Some(candidate_wasm)
    } else {
        None
    };

    let cwasm_candidate = cwasm_path_for(cache_dir, &manifest.id);
    let aot_cached = cwasm_candidate.is_file();
    let cwasm_path = aot_cached.then_some(cwasm_candidate);

    // Samples start disabled by default unless explicitly enabled in state.json;
    // user-installed plugins default to enabled unless disabled.
    let enabled = saved_enabled
        .get(&manifest.id)
        .copied()
        .unwrap_or(!is_sample);

    let static_contributions = extract_manifest_contributions(&manifest.id, &full_json);
    let prefs = extract_default_prefs(&full_json);

    let summary = PluginSummary {
        id: manifest.id.clone(),
        name: if manifest.name.is_empty() {
            manifest.id.clone()
        } else {
            manifest.name.clone()
        },
        version: manifest.version.clone(),
        enabled,
        description,
        author,
        language,
        world,
        permissions: groups,
        declared_permissions: declared,
        aot_cached,
        wasm_path,
        cwasm_path,
        plugin_dir: plugin_dir.to_path_buf(),
        is_sample,
    };

    Ok(LoadedPluginRecord {
        summary,
        manifest,
        raw_manifest: full_json,
        static_contributions,
        prefs,
        ui_trees: BTreeMap::new(),
        last_status_note: None,
    })
}

fn extract_default_prefs(full_json: &Value) -> BTreeMap<String, Value> {
    let mut prefs = BTreeMap::new();
    if let Some(obj) = full_json.get("default_prefs").and_then(Value::as_object) {
        for (k, v) in obj {
            prefs.insert(k.clone(), v.clone());
        }
    }
    prefs
}

fn extract_control_value(payload: &Value, current: Option<&Value>) -> Value {
    if let Some(b) = payload
        .as_bool()
        .or_else(|| payload.get("checked").and_then(Value::as_bool))
    {
        return Value::Bool(b);
    }
    if let Some(s) = payload
        .as_str()
        .or_else(|| payload.get("value").and_then(Value::as_str))
        .or_else(|| payload.get("text").and_then(Value::as_str))
    {
        return Value::String(s.to_owned());
    }
    if let Some(v) = payload.get("value") {
        return v.clone();
    }
    if let Some(Value::Bool(prev)) = current {
        return Value::Bool(!*prev);
    }
    payload.clone()
}

fn parse_wasm_ui_tree_output(
    raw: &str,
    plugin_id: &str,
    surface: &str,
) -> Option<PluginUiTree> {
    if let Ok(tree) = serde_json::from_str::<PluginUiTree>(raw) {
        return Some(tree);
    }
    let val: Value = serde_json::from_str(raw).ok()?;
    let root = PluginUiNode::from_manifest_value(&val)?;
    Some(PluginUiTree {
        plugin_id: plugin_id.to_owned(),
        surface: surface.to_owned(),
        title: plugin_id.to_owned(),
        root,
    })
}

fn extract_manifest_contributions(plugin_id: &str, full_json: &Value) -> Vec<PluginContribution> {
    let mut out = Vec::new();
    if let Some(contributes) = full_json.get("contributes").and_then(Value::as_object) {
        for (key, kind) in [
            ("commands", ContributionKind::Command),
            ("menus", ContributionKind::Menu),
            ("item_pane_sections", ContributionKind::ItemPaneSection),
            ("columns", ContributionKind::Column),
            ("preference_panes", ContributionKind::PreferencePane),
            ("reader_buttons", ContributionKind::ReaderButton),
        ] {
            if let Some(arr) = contributes.get(key).and_then(Value::as_array) {
                for entry in arr {
                    let Some(id) = entry.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    out.push(PluginContribution {
                        plugin_id: plugin_id.to_owned(),
                        kind,
                        id: id.to_owned(),
                        title: entry
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        title_l10n: entry
                            .get("title_l10n")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        icon: entry.get("icon").and_then(Value::as_str).map(str::to_owned),
                        accelerator: entry
                            .get("accelerator")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        when: entry.get("when").and_then(Value::as_str).map(str::to_owned),
                        metadata: entry.clone(),
                    });
                }
            }
        }
        if let Some(events) = contributes.get("reader_events").and_then(Value::as_array) {
            for ev in events.iter().filter_map(Value::as_str) {
                out.push(PluginContribution {
                    plugin_id: plugin_id.to_owned(),
                    kind: ContributionKind::ReaderEvent,
                    id: ev.to_owned(),
                    title: None,
                    title_l10n: None,
                    icon: None,
                    accelerator: None,
                    when: Some("reader".to_owned()),
                    metadata: json!({ "event": ev }),
                });
            }
        }
        if let Some(schemes) = contributes.get("uri_schemes").and_then(Value::as_array) {
            for scheme in schemes.iter().filter_map(Value::as_str) {
                out.push(PluginContribution {
                    plugin_id: plugin_id.to_owned(),
                    kind: ContributionKind::UriScheme,
                    id: scheme.to_owned(),
                    title: None,
                    title_l10n: None,
                    icon: None,
                    accelerator: None,
                    when: None,
                    metadata: json!({ "scheme": scheme }),
                });
            }
        }
    }

    if let Some(tools) = full_json.pointer("/mcp/tools").and_then(Value::as_array) {
        for tool in tools {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            out.push(PluginContribution {
                plugin_id: plugin_id.to_owned(),
                kind: ContributionKind::McpTool,
                id: name.to_owned(),
                title: tool
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                title_l10n: None,
                icon: None,
                accelerator: None,
                when: Some("mcp".to_owned()),
                metadata: tool.clone(),
            });
        }
    }

    out
}

fn cwasm_path_for(cache_dir: &Path, plugin_id: &str) -> PathBuf {
    let safe_name: String = plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache_dir.join(format!("{safe_name}.cwasm"))
}

fn load_enabled_map(path: &Path) -> Option<HashMap<String, bool>> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn user_plugins_dir() -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("ZN_PLUGINS_DIR") {
        if !env_dir.trim().is_empty() {
            return Some(PathBuf::from(env_dir));
        }
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        if !app_data.trim().is_empty() {
            return Some(PathBuf::from(app_data).join("zotero-next").join("plugins"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("zotero-next").join("plugins"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return Some(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("zotero-next")
                    .join("plugins"),
            );
        }
    }
    None
}

fn find_samples_plugins_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("plugin-api").join("samples"));
        if let Some(p1) = cwd.parent() {
            candidates.push(p1.join("plugin-api").join("samples"));
            if let Some(p2) = p1.parent() {
                candidates.push(p2.join("plugin-api").join("samples"));
                if let Some(p3) = p2.parent() {
                    candidates.push(p3.join("plugin-api").join("samples"));
                }
            }
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        candidates.push(repo_root.join("plugin-api").join("samples"));
    }
    candidates.into_iter().find(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_defers_wasmtime_sandbox_initialization_until_needed() {
        let host = PluginHostRuntime::discover();
        assert!(
            !host.is_sandbox_initialized(),
            "PluginHostRuntime::discover() must not eagerly initialize Wasmtime"
        );
        let _ = host.list_plugins();
        let _ = host.contributions();
        assert!(
            !host.is_sandbox_initialized(),
            "Listing manifests and contributions must not initialize Wasmtime"
        );
        // Accessing sandbox() lazily initializes Wasmtime on demand.
        let _engine = host.sandbox();
        assert!(host.is_sandbox_initialized());
    }
}
