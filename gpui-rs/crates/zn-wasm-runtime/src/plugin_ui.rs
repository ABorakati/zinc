//! Declarative plugin UI IR matching `zinc:plugin@0.1.0` (`ui.wit`, `ui-tree.schema.json`,
//! `mcp.wit`, and `reader.wit`).
//!
//! Plugins never mutate host DOM or GPUI views directly; instead they emit JSON UI trees
//! validated against `plugin-api/ui-schema/ui-tree.schema.json` (40 node kinds, 30 event kinds,
//! 12 surfaces, incremental `patchSet` updates) which can also be lowered into the lightweight
//! [`PluginUiTree`] / [`PluginUiNode`] AST for direct GPUI rendering.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// All 40 canonical node kinds defined in `plugin-api/ui-schema/ui-tree.schema.json`.
pub const WIT_UI_NODE_KINDS: &[&str] = &[
    // Layout (12)
    "box",
    "grid",
    "scroll",
    "split",
    "tabs",
    "deck",
    "section",
    "group",
    "toolbar",
    "card",
    "spacer",
    "separator",
    // Content (10)
    "text",
    "link",
    "image",
    "icon",
    "progress",
    "badge",
    "callout",
    "rich-text",
    "code",
    "skeleton",
    // Inputs & Forms (12)
    "button",
    "checkbox",
    "switch",
    "radio-group",
    "select",
    "text-input",
    "number-input",
    "slider",
    "color-input",
    "date-input",
    "token-input",
    "form",
    // Collections & Overlays (3)
    "list-view",
    "table",
    "popover",
    // Special (3)
    "canvas",
    "web-view",
    "embed",
];

/// All 30 canonical event kinds defined in `plugin-api/wit/ui.wit` (`interface ui`, `enum event-kind`).
pub const WIT_UI_EVENT_KINDS: &[&str] = &[
    "press",
    "double-press",
    "context-menu",
    "change",
    "input",
    "submit",
    "focus",
    "blur",
    "key-down",
    "key-up",
    "hover-enter",
    "hover-leave",
    "toggle",
    "select",
    "activate",
    "sort",
    "resize",
    "scroll",
    "drop",
    "drag-start",
    "close",
    "message",
    "web",
    "pointer-down",
    "pointer-move",
    "pointer-up",
    "wheel",
    "view-changed",
    "visible",
    "embed",
];

/// All 12 UI mounting surfaces defined in `plugin-api/wit/ui.wit` (`enum surface`).
pub const WIT_UI_SURFACES: &[&str] = &[
    "item-pane-section",
    "preferences-pane",
    "dialog",
    "window",
    "tab",
    "side-panel",
    "popover",
    "toolbar-slot",
    "reader-sidebar",
    "reader-overlay",
    "toast",
    "custom",
];

/// All 9 reader event kinds defined in `plugin-api/wit/reader.wit` (`enum event-kind`).
pub const WIT_READER_EVENT_KINDS: &[&str] = &[
    "opened",
    "closed",
    "tab-selected",
    "page-changed",
    "selection-changed",
    "annotations-selected",
    "annotations-changed",
    "tool-changed",
    "view-state-changed",
];

/// Maximum number of nodes allowed in a single plugin UI tree (matches `gpui-ui/src/wasmplugins/ui/validate.ts`).
pub const MAX_UI_TREE_NODES: usize = 4_000;
/// Maximum nesting depth allowed in a single plugin UI tree.
pub const MAX_UI_TREE_DEPTH: usize = 64;
/// Maximum number of MCP tools per plugin (`mcp.wit`).
pub const MAX_MCP_TOOLS_PER_PLUGIN: usize = 64;
/// Maximum JSON Schema size in bytes for an MCP tool (`mcp.wit`).
pub const MAX_MCP_SCHEMA_BYTES: usize = 64 * 1024;

/// Returns `true` if `kind` is one of the 40 canonical `ui-tree.schema.json` node kinds.
pub fn is_valid_wit_ui_node_kind(kind: &str) -> bool {
    WIT_UI_NODE_KINDS.contains(&kind)
}

/// Returns `true` if `kind` is one of the 30 canonical `ui.wit` event kinds.
pub fn is_valid_wit_ui_event_kind(kind: &str) -> bool {
    WIT_UI_EVENT_KINDS.contains(&kind)
}

/// Normalizes a reader event name (accepting both camelCase like `"selectionChanged"` and
/// canonical WIT kebab-case like `"selection-changed"`).
pub fn normalize_reader_event_kind(kind: &str) -> String {
    match kind.trim() {
        "opened" => "opened".to_owned(),
        "closed" => "closed".to_owned(),
        "tabSelected" | "tab-selected" => "tab-selected".to_owned(),
        "pageChanged" | "page-changed" => "page-changed".to_owned(),
        "selectionChanged" | "selection-changed" => "selection-changed".to_owned(),
        "annotationsSelected" | "annotations-selected" => "annotations-selected".to_owned(),
        "annotationsChanged" | "annotations-changed" => "annotations-changed".to_owned(),
        "toolChanged" | "tool-changed" => "tool-changed".to_owned(),
        "viewStateChanged" | "view-state-changed" => "view-state-changed".to_owned(),
        other => other.to_owned(),
    }
}

/// Canonical `zinc:plugin@0.1.0` JSON UI tree (`ui-tree.schema.json` root / `$defs.tree`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitUiTree {
    #[serde(default)]
    pub rev: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<Value>,
    pub root: Value,
}

/// Incremental patch operation (`ui-tree.schema.json` `$defs.patchOp`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum WitPatchOp {
    SetNode {
        key: String,
        node: Value,
    },
    Replace {
        key: String,
        node: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        styles: Option<Vec<Value>>,
    },
    Insert {
        parent: String,
        index: usize,
        node: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        styles: Option<Vec<Value>>,
    },
    Remove {
        key: String,
    },
    Move {
        key: String,
        parent: String,
        index: usize,
    },
    SetStyles {
        styles: Vec<Value>,
    },
}

/// Incremental patch set (`ui-tree.schema.json` `$defs.patchSet`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitPatchSet {
    pub base_rev: u64,
    pub rev: u64,
    pub ops: Vec<WitPatchOp>,
}

/// Frame metadata returned in `ui.render-result.meta`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitViewMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<Value>,
}

/// `ui.content-update` variant (`unchanged` | `json` | `patch`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tag", content = "val", rename_all = "kebab-case")]
pub enum WitContentUpdate {
    Unchanged,
    Json(String),
    Patch(String),
}

/// `ui.render-result` returned by `ui-events.mount`, `update-context`, `on-event`, and `resync`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitRenderResult {
    pub content: WitContentUpdate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<WitViewMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
}

/// `ui.view-context` passed to `ui-events.mount` and `ui-events.update-context`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitViewContext {
    pub view: String,
    pub surface: String,
    pub params: String,
    pub theme: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    pub locale: String,
}

/// `ui.ui-event` passed to `ui-events.on-event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitUiEvent {
    pub handler: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_key: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub modifiers: Value,
    #[serde(default)]
    pub payload: Value,
    pub rev: u64,
}

impl WitUiTree {
    /// Validates this tree against the structural rules of `plugin-api/ui-schema/ui-tree.schema.json`.
    pub fn validate(&self) -> Result<(), String> {
        let mut count = 0usize;
        validate_wit_node(&self.root, 0, &mut count)
    }

    /// Applies an incremental [`WitPatchSet`], returning `Err("rev-mismatch")` when `base_rev != self.rev`
    /// so the host knows to invoke `ui-events.resync` (matching `ui.wit`).
    pub fn apply_patch(&mut self, patch: &WitPatchSet) -> Result<(), String> {
        if patch.base_rev != self.rev {
            return Err("rev-mismatch".to_owned());
        }
        for op in &patch.ops {
            match op {
                WitPatchOp::SetNode { key, node } => {
                    let mut count = 0;
                    validate_wit_node(node, 0, &mut count)?;
                    if !patch_set_node(&mut self.root, key, node) {
                        return Err(format!("patch set-node target key '{key}' not found"));
                    }
                }
                WitPatchOp::Replace { key, node, styles } => {
                    let mut count = 0;
                    validate_wit_node(node, 0, &mut count)?;
                    if !patch_replace_node(&mut self.root, key, node) {
                        return Err(format!("patch replace target key '{key}' not found"));
                    }
                    if let Some(st) = styles {
                        merge_named_styles(&mut self.styles, st);
                    }
                }
                WitPatchOp::Insert {
                    parent,
                    index,
                    node,
                    styles,
                } => {
                    let mut count = 0;
                    validate_wit_node(node, 0, &mut count)?;
                    if !patch_insert_node(&mut self.root, parent, *index, node.clone()) {
                        return Err(format!("patch insert parent key '{parent}' not found"));
                    }
                    if let Some(st) = styles {
                        merge_named_styles(&mut self.styles, st);
                    }
                }
                WitPatchOp::Remove { key } => {
                    if !patch_remove_node(&mut self.root, key) {
                        return Err(format!("patch remove target key '{key}' not found"));
                    }
                }
                WitPatchOp::Move { key, parent, index } => {
                    let Some(detached) = detach_keyed_node(&mut self.root, key) else {
                        return Err(format!("patch move target key '{key}' not found"));
                    };
                    if !patch_insert_node(&mut self.root, parent, *index, detached) {
                        return Err(format!("patch move parent key '{parent}' not found"));
                    }
                }
                WitPatchOp::SetStyles { styles } => {
                    merge_named_styles(&mut self.styles, styles);
                }
            }
        }
        self.rev = patch.rev;
        self.validate()
    }

    /// Lowers this canonical `ui-tree.schema.json` tree into a [`PluginUiTree`] for GPUI rendering.
    pub fn to_plugin_ui_tree(&self, plugin_id: &str, surface: &str, title: &str) -> Option<PluginUiTree> {
        let root = PluginUiNode::from_wit_schema_node(&self.root)?;
        Some(PluginUiTree {
            plugin_id: plugin_id.to_owned(),
            surface: surface.to_owned(),
            title: title.to_owned(),
            root,
        })
    }
}

fn validate_wit_node(val: &Value, depth: usize, count: &mut usize) -> Result<(), String> {
    if depth > MAX_UI_TREE_DEPTH {
        return Err(format!("UI tree exceeds max depth of {MAX_UI_TREE_DEPTH}"));
    }
    *count += 1;
    if *count > MAX_UI_TREE_NODES {
        return Err(format!("UI tree exceeds max node count of {MAX_UI_TREE_NODES}"));
    }
    let obj = val
        .as_object()
        .ok_or_else(|| "UI node must be a JSON object".to_owned())?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "UI node missing string 'type'".to_owned())?;
    if !is_valid_wit_ui_node_kind(kind) {
        return Err(format!("unknown zinc:plugin@0.1.0 UI node type '{kind}'"));
    }
    if let Some(on) = obj.get("on").and_then(Value::as_object) {
        for ev in on.keys() {
            if !is_valid_wit_ui_event_kind(ev) {
                return Err(format!("unknown zinc:plugin@0.1.0 UI event kind '{ev}'"));
            }
        }
    }
    if let Some(children) = obj.get("children").and_then(Value::as_array) {
        for child in children {
            validate_wit_node(child, depth + 1, count)?;
        }
    }
    Ok(())
}

fn merge_named_styles(existing: &mut Vec<Value>, incoming: &[Value]) {
    for style in incoming {
        let name = style.get("name").and_then(Value::as_str);
        if let Some(n) = name {
            if let Some(slot) = existing
                .iter_mut()
                .find(|s| s.get("name").and_then(Value::as_str) == Some(n))
            {
                *slot = style.clone();
                continue;
            }
        }
        existing.push(style.clone());
    }
}

fn patch_set_node(cur: &mut Value, target_key: &str, replacement: &Value) -> bool {
    let Some(obj) = cur.as_object_mut() else {
        return false;
    };
    if obj.get("key").and_then(Value::as_str) == Some(target_key) {
        let kept_children = obj.remove("children");
        if let Some(rep_obj) = replacement.as_object() {
            *obj = rep_obj.clone();
            if let Some(ch) = kept_children {
                obj.insert("children".to_owned(), ch);
            }
        }
        return true;
    }
    if let Some(children) = obj.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            if patch_set_node(child, target_key, replacement) {
                return true;
            }
        }
    }
    false
}

fn patch_replace_node(cur: &mut Value, target_key: &str, replacement: &Value) -> bool {
    if cur.get("key").and_then(Value::as_str) == Some(target_key) {
        *cur = replacement.clone();
        return true;
    }
    if let Some(children) = cur.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            if patch_replace_node(child, target_key, replacement) {
                return true;
            }
        }
    }
    false
}

fn patch_insert_node(cur: &mut Value, parent_key: &str, index: usize, node: Value) -> bool {
    let Some(obj) = cur.as_object_mut() else {
        return false;
    };
    if obj.get("key").and_then(Value::as_str) == Some(parent_key) {
        let arr = obj
            .entry("children".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(children) = arr.as_array_mut() {
            let pos = index.min(children.len());
            children.insert(pos, node);
            return true;
        }
        return false;
    }
    if let Some(children) = obj.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            if patch_insert_node(child, parent_key, index, node.clone()) {
                return true;
            }
        }
    }
    false
}

fn patch_remove_node(cur: &mut Value, target_key: &str) -> bool {
    if let Some(children) = cur.get_mut("children").and_then(Value::as_array_mut) {
        if let Some(idx) = children
            .iter()
            .position(|c| c.get("key").and_then(Value::as_str) == Some(target_key))
        {
            children.remove(idx);
            return true;
        }
        for child in children {
            if patch_remove_node(child, target_key) {
                return true;
            }
        }
    }
    false
}

fn detach_keyed_node(cur: &mut Value, target_key: &str) -> Option<Value> {
    if let Some(children) = cur.get_mut("children").and_then(Value::as_array_mut) {
        if let Some(idx) = children
            .iter()
            .position(|c| c.get("key").and_then(Value::as_str) == Some(target_key))
        {
            return Some(children.remove(idx));
        }
        for child in children {
            if let Some(found) = detach_keyed_node(child, target_key) {
                return Some(found);
            }
        }
    }
    None
}

/// MCP tool behavioral hints (`mcp.wit` `record tool-annotations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMcpToolAnnotations {
    #[serde(default, alias = "read_only")]
    pub read_only: bool,
    #[serde(default = "default_true")]
    pub destructive: bool,
    #[serde(default)]
    pub idempotent: bool,
}

fn default_true() -> bool {
    true
}

impl Default for PluginMcpToolAnnotations {
    fn default() -> Self {
        Self {
            read_only: false,
            destructive: true,
            idempotent: false,
        }
    }
}

/// Full `mcp.wit` `tool-def` record including optional `output_schema` and `annotations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitMcpToolDef {
    pub plugin_id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub annotations: PluginMcpToolAnnotations,
}

/// Whom the user offers the tools of a plugin to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAudience {
    /// Zinc's own chat, which asks the user before every use.
    Chat,
    /// AI apps the user connected to Zinc. Nobody asks.
    OtherApps,
}

/// Whether the user agreed that other AI apps get a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAgreement {
    Agreed,
    /// Not to this one: it came with an update, or the plugin was never offered.
    New,
    /// To another tool of this name, before the plugin changed it.
    Changed,
}

/// A tool of a running plugin, as Settings shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginToolInfo {
    pub name: String,
    /// Stands for all an AI app is told about the tool.
    pub digest: String,
    pub for_apps: ToolAgreement,
}

impl WitMcpToolDef {
    /// Returns the agent-visible prefixed tool name `<plugin-short-name>__<name>` matching `mcp.wit`.
    pub fn prefixed_name(&self) -> String {
        prefixed_mcp_tool_name(&self.plugin_id, &self.name)
    }

    /// Converts to the compact [`PluginMcpToolDef`] view.
    pub fn to_summary(&self) -> PluginMcpToolDef {
        PluginMcpToolDef {
            plugin_id: self.plugin_id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
        }
    }
}

/// Computes the agent-visible prefixed MCP tool name `<short-plugin-name>__<tool-name>` (`mcp.wit`).
pub fn prefixed_mcp_tool_name(plugin_id: &str, tool_name: &str) -> String {
    let base = plugin_id.split('@').next().unwrap_or(plugin_id);
    let short: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{short}__{tool_name}")
}

/// Validates a tool definition against `plugin-api/wit/mcp.wit` and `gpui-ui/src/wasmplugins/mcp/tools.ts`.
pub fn validate_mcp_tool_def(
    name: &str,
    description: &str,
    input_schema: &Value,
    output_schema: Option<&Value>,
) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 48
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "tool name '{name}' must be 1-48 characters from A-Z a-z 0-9 _ . -"
        ));
    }
    if description.trim().is_empty() {
        return Err(format!("tool '{name}': description is empty"));
    }
    if description.len() > 4000 {
        return Err(format!(
            "tool '{name}': description exceeds 4000 characters"
        ));
    }
    validate_mcp_schema_object(input_schema, &format!("tool '{name}': input-schema"))?;
    if let Some(out) = output_schema {
        validate_mcp_schema_object(out, &format!("tool '{name}': output-schema"))?;
    }
    Ok(())
}

fn validate_mcp_schema_object(schema: &Value, label: &str) -> Result<(), String> {
    let obj = schema
        .as_object()
        .ok_or_else(|| format!("{label} must be a JSON object"))?;
    if let Some(ty) = obj.get("type").and_then(Value::as_str) {
        if ty != "object" {
            return Err(format!("{label} must describe an object (type \"object\")"));
        }
    }
    let raw = serde_json::to_string(schema).unwrap_or_default();
    if raw.len() > MAX_MCP_SCHEMA_BYTES {
        return Err(format!("{label} exceeds {MAX_MCP_SCHEMA_BYTES} bytes"));
    }
    Ok(())
}

/// Declarative UI node emitted by a Zinc WASM plugin or manifest UI schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PluginUiNode {
    Stack {
        horizontal: bool,
        gap: f32,
        children: Vec<PluginUiNode>,
    },
    Text {
        content: String,
        muted: bool,
        bold: bool,
    },
    Badge {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    Button {
        id: String,
        label: String,
        primary: bool,
        /// Greyed out: a click does nothing.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        disabled: bool,
    },
    KeyValue {
        label: String,
        value: String,
    },
    Toggle {
        id: String,
        label: String,
        checked: bool,
    },
    Input {
        id: String,
        placeholder: String,
        value: String,
    },
    Link {
        label: String,
        url: String,
    },
    Divider,
}

/// Top-level UI tree mounted on a Zinc plugin surface (item pane section, preference pane, dialog, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUiTree {
    pub plugin_id: String,
    pub surface: String,
    pub title: String,
    pub root: PluginUiNode,
}

/// Interactive control action dispatched from the host UI back to a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUiAction {
    pub plugin_id: String,
    pub control_id: String,
    #[serde(default)]
    pub payload: Value,
}

/// MCP tool definition exposed by an enabled Zinc plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMcpToolDef {
    pub plugin_id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
}

/// Reader event delivered to enabled plugins that subscribe to reader hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginReaderHookEvent {
    pub kind: String,
    pub item_key: String,
    pub page_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl PluginUiNode {
    /// Applies a control state mutation (`Toggle` or `Input`) in place, returning `true` if the
    /// target `control_id` was found and updated.
    pub fn apply_control_update(&mut self, control_id: &str, payload: &Value) -> bool {
        match self {
            PluginUiNode::Stack { children, .. } => {
                let mut updated = false;
                for child in children {
                    if child.apply_control_update(control_id, payload) {
                        updated = true;
                    }
                }
                updated
            }
            PluginUiNode::Toggle { id, checked, .. } if id == control_id => {
                if let Some(next) = payload
                    .as_bool()
                    .or_else(|| payload.get("checked").and_then(Value::as_bool))
                    .or_else(|| payload.get("value").and_then(Value::as_bool))
                {
                    *checked = next;
                } else {
                    *checked = !*checked;
                }
                true
            }
            PluginUiNode::Input { id, value, .. } if id == control_id => {
                if let Some(next) = payload
                    .as_str()
                    .or_else(|| payload.get("value").and_then(Value::as_str))
                    .or_else(|| payload.get("text").and_then(Value::as_str))
                {
                    *value = next.to_owned();
                }
                true
            }
            PluginUiNode::Button { id, .. } if id == control_id => true,
            _ => false,
        }
    }

    /// Converts this [`PluginUiNode`] into a canonical `plugin-api/ui-schema/ui-tree.schema.json` node.
    pub fn to_wit_schema_node(&self) -> Value {
        match self {
            PluginUiNode::Stack {
                horizontal,
                gap,
                children,
            } => json!({
                "type": "box",
                "style": {
                    "direction": if *horizontal { "row" } else { "column" },
                    "gap": format!("{gap}px"),
                },
                "children": children.iter().map(Self::to_wit_schema_node).collect::<Vec<_>>(),
            }),
            PluginUiNode::Text {
                content,
                muted,
                bold,
            } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("text"));
                obj.insert("text".to_owned(), json!(content));
                if *muted {
                    obj.insert("kind".to_owned(), json!("caption"));
                }
                if *bold {
                    obj.insert("style".to_owned(), json!({ "fontWeight": "bold" }));
                }
                Value::Object(obj)
            }
            PluginUiNode::Badge { label, color } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("badge"));
                obj.insert("label".to_owned(), json!(label));
                if let Some(c) = color {
                    obj.insert("color".to_owned(), json!(c));
                }
                Value::Object(obj)
            }
            PluginUiNode::Button { id, label, primary, disabled } => json!({
                "type": "button",
                "key": id,
                "label": label,
                "look": if *primary { "primary" } else { "standard" },
                "disabled": disabled,
                "on": { "press": id },
            }),
            PluginUiNode::KeyValue { label, value } => json!({
                "type": "box",
                "style": { "direction": "row", "justifyContent": "space-between", "gap": 2 },
                "children": [
                    { "type": "text", "kind": "label", "text": label },
                    { "type": "text", "kind": "body", "text": value },
                ],
            }),
            PluginUiNode::Toggle { id, label, checked } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("switch"));
                obj.insert("key".to_owned(), json!(id));
                obj.insert("label".to_owned(), json!(label));
                obj.insert("on".to_owned(), json!({ "change": id }));
                if let Some(pref_key) = id.strip_prefix("pref:") {
                    obj.insert("pref".to_owned(), json!(pref_key));
                }
                obj.insert("checked".to_owned(), json!(checked));
                Value::Object(obj)
            }
            PluginUiNode::Input {
                id,
                placeholder,
                value,
            } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("text-input"));
                obj.insert("key".to_owned(), json!(id));
                obj.insert("value".to_owned(), json!(value));
                if !placeholder.is_empty() {
                    obj.insert("placeholder".to_owned(), json!(placeholder));
                }
                if let Some(pref_key) = id.strip_prefix("pref:") {
                    obj.insert("pref".to_owned(), json!(pref_key));
                }
                obj.insert("on".to_owned(), json!({ "change": id }));
                Value::Object(obj)
            }
            PluginUiNode::Link { label, url } => json!({
                "type": "link",
                "label": label,
                "target": { "url": url },
            }),
            PluginUiNode::Divider => json!({ "type": "separator" }),
        }
    }

    /// Lowers any of the 40 canonical `plugin-api/ui-schema/ui-tree.schema.json` nodes into a
    /// [`PluginUiNode`] AST for GPUI rendering.
    pub fn from_wit_schema_node(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        if let Some(root) = obj.get("root") {
            return Self::from_wit_schema_node(root);
        }
        let kind = obj.get("type").and_then(Value::as_str)?;
        match kind {
            // Layout containers (12)
            "box" | "grid" | "scroll" | "split" | "tabs" | "deck" | "section" | "group"
            | "toolbar" | "card" | "form" | "popover" => {
                let style = obj.get("style").and_then(Value::as_object);
                let horizontal = match kind {
                    "toolbar" => true,
                    "split" => obj
                        .get("orientation")
                        .and_then(Value::as_str)
                        .is_some_and(|o| o == "row"),
                    _ => style
                        .and_then(|s| s.get("direction"))
                        .and_then(Value::as_str)
                        .is_some_and(|d| d == "row" || d == "row-reverse"),
                };
                let gap = style
                    .and_then(|s| s.get("gap"))
                    .map(parse_wit_space_px)
                    .unwrap_or(8.0);
                let mut children = Vec::new();
                if let Some(title) = obj
                    .get("title")
                    .or_else(|| obj.get("caption"))
                    .and_then(extract_wit_text)
                {
                    if !title.is_empty() {
                        children.push(PluginUiNode::Text {
                            content: title,
                            muted: false,
                            bold: true,
                        });
                    }
                }
                if let Some(arr) = obj.get("children").and_then(Value::as_array) {
                    for c in arr {
                        if let Some(node) = Self::from_wit_schema_node(c)
                            .or_else(|| Self::from_manifest_value(c))
                        {
                            children.push(node);
                        }
                    }
                }
                Some(PluginUiNode::Stack {
                    horizontal,
                    gap,
                    children,
                })
            }
            "spacer" => Some(PluginUiNode::Text {
                content: String::new(),
                muted: true,
                bold: false,
            }),
            "separator" => Some(PluginUiNode::Divider),

            // Content (10)
            "text" => {
                let content = obj
                    .get("text")
                    .and_then(extract_wit_text)
                    .or_else(|| {
                        obj.get("runs").and_then(Value::as_array).map(|runs| {
                            runs.iter()
                                .filter_map(|r| {
                                    r.as_str()
                                        .map(str::to_owned)
                                        .or_else(|| r.get("text").and_then(extract_wit_text))
                                })
                                .collect::<String>()
                        })
                    })
                    .or_else(|| obj.get("content").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                let text_kind = obj.get("kind").and_then(Value::as_str).unwrap_or("body");
                let muted = matches!(text_kind, "caption")
                    || obj.get("muted").and_then(Value::as_bool).unwrap_or(false);
                let bold = matches!(text_kind, "heading1" | "heading2" | "heading3" | "title")
                    || value
                        .pointer("/style/fontWeight")
                        .and_then(Value::as_str)
                        .is_some_and(|w| matches!(w, "semibold" | "bold"))
                    || obj.get("bold").and_then(Value::as_bool).unwrap_or(false);
                Some(PluginUiNode::Text {
                    content,
                    muted,
                    bold,
                })
            }
            "link" => {
                let label = obj
                    .get("label")
                    .and_then(extract_wit_text)
                    .unwrap_or_default();
                let url = value
                    .pointer("/target/url")
                    .or_else(|| obj.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                Some(PluginUiNode::Link { label, url })
            }
            "badge" => {
                let label = obj
                    .get("label")
                    .and_then(extract_wit_text)
                    .unwrap_or_default();
                let color = obj
                    .get("color")
                    .and_then(Value::as_str)
                    .or_else(|| obj.get("tone").and_then(Value::as_str).map(tone_hex_color))
                    .map(str::to_owned);
                Some(PluginUiNode::Badge { label, color })
            }
            "callout" => {
                let tone = obj.get("tone").and_then(Value::as_str).unwrap_or("info");
                let mut children = Vec::new();
                if let Some(title) = obj.get("title").and_then(extract_wit_text) {
                    children.push(PluginUiNode::Badge {
                        label: title,
                        color: Some(tone_hex_color(tone).to_owned()),
                    });
                }
                if let Some(msg) = obj.get("message").and_then(extract_wit_text) {
                    children.push(PluginUiNode::Text {
                        content: msg,
                        muted: false,
                        bold: false,
                    });
                }
                Some(PluginUiNode::Stack {
                    horizontal: false,
                    gap: 4.0,
                    children,
                })
            }
            "progress" => {
                let pct = obj
                    .get("value")
                    .and_then(Value::as_f64)
                    .map(|v| format!("{:.0}%", (v.clamp(0.0, 1.0)) * 100.0))
                    .unwrap_or_else(|| "Working...".to_owned());
                let label = obj
                    .get("label")
                    .and_then(extract_wit_text)
                    .unwrap_or_else(|| "Progress".to_owned());
                Some(PluginUiNode::KeyValue { label, value: pct })
            }
            "rich-text" | "code" => {
                let src = obj
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                Some(PluginUiNode::Text {
                    content: src,
                    muted: false,
                    bold: false,
                })
            }
            "icon" | "image" | "skeleton" => {
                let label = obj
                    .get("alt")
                    .and_then(extract_wit_text)
                    .or_else(|| obj.get("icon").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| format!("[{kind}]"));
                Some(PluginUiNode::Badge { label, color: None })
            }

            // Inputs & Controls (11)
            "button" => {
                let id = extract_wit_control_id(obj, &["press"], "button");
                let label = obj
                    .get("label")
                    .and_then(extract_wit_text)
                    .unwrap_or_else(|| "Run".to_owned());
                let primary = obj
                    .get("look")
                    .and_then(Value::as_str)
                    .is_some_and(|l| l == "primary")
                    || obj.get("primary").and_then(Value::as_bool).unwrap_or(false);
                let disabled = obj.get("disabled").and_then(Value::as_bool).unwrap_or(false);
                Some(PluginUiNode::Button { id, label, primary, disabled })
            }
            "checkbox" | "switch" => {
                let id = extract_wit_control_id(obj, &["change", "toggle"], kind);
                let label = obj
                    .get("label")
                    .and_then(extract_wit_text)
                    .unwrap_or_default();
                let checked = obj
                    .get("checked")
                    .and_then(Value::as_bool)
                    .or_else(|| obj.get("on").and_then(Value::as_bool))
                    .unwrap_or(false);
                Some(PluginUiNode::Toggle { id, label, checked })
            }
            "text-input" | "number-input" | "slider" | "color-input" | "date-input"
            | "select" | "radio-group" | "token-input" => {
                let id = extract_wit_control_id(obj, &["change", "input"], kind);
                let placeholder = obj
                    .get("placeholder")
                    .and_then(extract_wit_text)
                    .unwrap_or_default();
                let value = obj
                    .get("value")
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string())
                    })
                    .or_else(|| {
                        obj.get("tokens").and_then(Value::as_array).map(|ts| {
                            ts.iter()
                                .filter_map(|t| t.get("label").and_then(extract_wit_text))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                    })
                    .unwrap_or_default();
                Some(PluginUiNode::Input {
                    id,
                    placeholder,
                    value,
                })
            }

            // Collections & Special (5)
            "list-view" | "table" => {
                let mut children = Vec::new();
                if let Some(rows) = obj.get("rows").and_then(Value::as_array) {
                    for row in rows {
                        if let Some(content) = row.get("content").and_then(Self::from_wit_schema_node) {
                            children.push(content);
                        } else if let Some(cells) = row.get("cells").and_then(Value::as_array) {
                            let row_text: Vec<String> = cells
                                .iter()
                                .filter_map(|c| c.get("text").and_then(extract_wit_text))
                                .collect();
                            children.push(PluginUiNode::Text {
                                content: row_text.join(" | "),
                                muted: false,
                                bold: false,
                            });
                        }
                    }
                } else if let Some(count) = value.pointer("/rows/count").and_then(Value::as_u64) {
                    children.push(PluginUiNode::KeyValue {
                        label: "Rows".to_owned(),
                        value: count.to_string(),
                    });
                }
                if children.is_empty() {
                    if let Some(empty) = obj.get("empty").and_then(extract_wit_text) {
                        children.push(PluginUiNode::Text {
                            content: empty,
                            muted: true,
                            bold: false,
                        });
                    }
                }
                Some(PluginUiNode::Stack {
                    horizontal: false,
                    gap: 4.0,
                    children,
                })
            }
            "canvas" | "web-view" | "embed" => {
                let detail = obj
                    .get("component")
                    .and_then(Value::as_str)
                    .or_else(|| value.pointer("/source/url").and_then(Value::as_str))
                    .unwrap_or(kind);
                Some(PluginUiNode::KeyValue {
                    label: kind.to_owned(),
                    value: detail.to_owned(),
                })
            }
            _ => None,
        }
    }

    /// Parses a manifest-declared JSON node into a [`PluginUiNode`], accepting the canonical
    /// tagged `PluginUiNode` representation, `ui-tree.schema.json` nodes, or shorthand manifest `ui` definitions.
    pub fn from_manifest_value(value: &Value) -> Option<Self> {
        if let Ok(node) = serde_json::from_value::<PluginUiNode>(value.clone()) {
            return Some(node);
        }
        if let Some(wit_node) = Self::from_wit_schema_node(value) {
            return Some(wit_node);
        }
        let obj = value.as_object()?;
        let kind = obj.get("type").and_then(Value::as_str)?;
        match kind {
            "stack" | "row" | "column" | "vstack" | "hstack" => {
                let horizontal = obj
                    .get("horizontal")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| matches!(kind, "row" | "hstack"));
                let gap = obj
                    .get("gap")
                    .and_then(Value::as_f64)
                    .map(|g| g as f32)
                    .unwrap_or(8.0);
                let children = obj
                    .get("children")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Self::from_manifest_value)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                Some(PluginUiNode::Stack {
                    horizontal,
                    gap,
                    children,
                })
            }
            "keyValue" | "key-value" | "kv" => Some(PluginUiNode::KeyValue {
                label: obj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                value: obj
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }),
            "toggle" => Some(PluginUiNode::Toggle {
                id: obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("toggle")
                    .to_owned(),
                label: obj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                checked: obj.get("checked").and_then(Value::as_bool).unwrap_or(false),
            }),
            "input" | "textInput" => Some(PluginUiNode::Input {
                id: obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("input")
                    .to_owned(),
                placeholder: obj
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                value: obj
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }),
            "divider" => Some(PluginUiNode::Divider),
            _ => None,
        }
    }
}

fn extract_wit_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => map
            .get("fallback")
            .and_then(Value::as_str)
            .or_else(|| map.get("val").and_then(Value::as_str))
            .or_else(|| map.get("id").and_then(Value::as_str))
            .map(str::to_owned),
        _ => None,
    }
}

fn extract_wit_control_id(
    obj: &Map<String, Value>,
    events: &[&str],
    fallback: &str,
) -> String {
    if let Some(pref) = obj.get("pref").and_then(Value::as_str) {
        return format!("pref:{pref}");
    }
    if let Some(on) = obj.get("on").and_then(Value::as_object) {
        for ev in events {
            if let Some(binding) = on.get(*ev) {
                if let Some(h) = binding.as_str() {
                    return h.to_owned();
                }
                if let Some(h) = binding.get("handler").and_then(Value::as_str) {
                    return h.to_owned();
                }
            }
        }
    }
    obj.get("id")
        .or_else(|| obj.get("key"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .to_owned()
}

fn parse_wit_space_px(val: &Value) -> f32 {
    if let Some(step) = val.as_f64() {
        return (step as f32) * 4.0;
    }
    if let Some(s) = val.as_str() {
        if let Some(px_str) = s.strip_suffix("px") {
            if let Ok(n) = px_str.parse::<f32>() {
                return n;
            }
        }
    }
    8.0
}

fn tone_hex_color(tone: &str) -> &'static str {
    match tone {
        "success" => "#16A34A",
        "warning" => "#D97706",
        "error" => "#DC2626",
        "info" => "#2563EB",
        _ => "#6B7280",
    }
}

/// Builds a structured fallback [`PluginUiTree`] from a plugin's manifest metadata,
/// preferences, capabilities, and last status message.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn build_manifest_fallback_tree(
    plugin_id: &str,
    plugin_name: &str,
    version: &str,
    world: &str,
    description: Option<&str>,
    author: Option<&str>,
    capabilities: &[String],
    surface: &str,
    prefs: &BTreeMap<String, Value>,
    raw_manifest: &Value,
    status_note: Option<&str>,
) -> PluginUiTree {
    // 1. Check if the manifest explicitly declares a `ui` schema for this surface or default.
    if let Some(ui_val) = raw_manifest.get("ui") {
        let surface_val = ui_val.get(surface).or_else(|| ui_val.get("root")).unwrap_or(ui_val);
        if let Some(mut node) = PluginUiNode::from_manifest_value(surface_val) {
            for (k, v) in prefs {
                let _ = node.apply_control_update(k, v);
                let _ = node.apply_control_update(&format!("pref:{k}"), v);
            }
            let title = ui_val
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(plugin_name)
                .to_owned();
            return PluginUiTree {
                plugin_id: plugin_id.to_owned(),
                surface: surface.to_owned(),
                title,
                root: node,
            };
        }
    }

    // 2. Otherwise synthesize a structured interactive card/prefs tree from manifest metadata.
    let mut children = Vec::new();
    children.push(PluginUiNode::Stack {
        horizontal: true,
        gap: 8.0,
        children: vec![
            PluginUiNode::Text {
                content: plugin_name.to_owned(),
                muted: false,
                bold: true,
            },
            PluginUiNode::Badge {
                label: format!("v{version}"),
                color: Some("#6B7280".to_owned()),
            },
            PluginUiNode::Badge {
                label: world.to_owned(),
                color: Some("#2563EB".to_owned()),
            },
        ],
    });

    if let Some(desc) = description.filter(|s| !s.trim().is_empty()) {
        children.push(PluginUiNode::Text {
            content: desc.to_owned(),
            muted: true,
            bold: false,
        });
    }

    children.push(PluginUiNode::Divider);

    if let Some(a) = author.filter(|s| !s.trim().is_empty()) {
        children.push(PluginUiNode::KeyValue {
            label: "Author".to_owned(),
            value: a.to_owned(),
        });
    }
    children.push(PluginUiNode::KeyValue {
        label: "Surface".to_owned(),
        value: surface.to_owned(),
    });
    if !capabilities.is_empty() {
        children.push(PluginUiNode::KeyValue {
            label: "Capabilities".to_owned(),
            value: capabilities.join(", "),
        });
    }

    if !prefs.is_empty() {
        children.push(PluginUiNode::Divider);
        for (k, v) in prefs {
            if let Some(b) = v.as_bool() {
                children.push(PluginUiNode::Toggle {
                    id: format!("pref:{k}"),
                    label: k.clone(),
                    checked: b,
                });
            } else {
                let text_val = v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string());
                children.push(PluginUiNode::Input {
                    id: format!("pref:{k}"),
                    placeholder: format!("Enter {k}"),
                    value: text_val,
                });
            }
        }
    }

    if let Some(note) = status_note.filter(|s| !s.is_empty()) {
        children.push(PluginUiNode::Divider);
        children.push(PluginUiNode::Text {
            content: note.to_owned(),
            muted: true,
            bold: false,
        });
    }

    if let Some(homepage) = raw_manifest
        .get("homepage_url")
        .or_else(|| raw_manifest.get("homepage"))
        .and_then(Value::as_str)
    {
        children.push(PluginUiNode::Link {
            label: "Plugin Homepage".to_owned(),
            url: homepage.to_owned(),
        });
    }

    children.push(PluginUiNode::Stack {
        horizontal: true,
        gap: 8.0,
        children: vec![
            PluginUiNode::Button {
                id: "refresh".to_owned(),
                label: "Refresh".to_owned(),
                primary: true,
                disabled: false,
            },
            PluginUiNode::Button {
                id: "reset_prefs".to_owned(),
                label: "Reset Defaults".to_owned(),
                primary: false,
                disabled: false,
            },
        ],
    });

    PluginUiTree {
        plugin_id: plugin_id.to_owned(),
        surface: surface.to_owned(),
        title: plugin_name.to_owned(),
        root: PluginUiNode::Stack {
            horizontal: false,
            gap: 8.0,
            children,
        },
    }
}

/// Default JSON schema for an MCP tool whose manifest omitted `input_schema`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn default_mcp_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_arch = "wasm32"))]
    use crate::plugins::PluginHostRuntime;
    #[cfg(not(target_arch = "wasm32"))]
    use std::fs;

    #[cfg(not(target_arch = "wasm32"))]
    fn test_unique_nonce() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    }

    #[test]
    fn wit_ui_tree_covers_all_40_node_kinds_and_patch_sets() {
        assert_eq!(WIT_UI_NODE_KINDS.len(), 40);
        assert_eq!(WIT_UI_EVENT_KINDS.len(), 30);
        assert_eq!(WIT_UI_SURFACES.len(), 12);
        assert_eq!(WIT_READER_EVENT_KINDS.len(), 9);

        // Real word-count sample UI tree emitted by plugin-api/samples/word-count/src/lib.rs
        let mut tree = WitUiTree {
            rev: 1,
            styles: vec![],
            root: json!({
                "type": "box",
                "key": "root",
                "style": { "direction": "row", "gap": 2 },
                "children": [
                    { "type": "text", "key": "count", "text": "42 words" },
                    { "type": "button", "key": "btn", "label": "Recount", "disabled": true, "on": { "press": "recount" } }
                ]
            }),
        };
        tree.validate().expect("word-count WIT tree should validate");

        // Lower into GPUI PluginUiTree
        let lowered = tree
            .to_plugin_ui_tree("word-count@zinc.example", "item-pane-section", "Word Count")
            .expect("should lower word-count WIT tree");
        match &lowered.root {
            PluginUiNode::Stack {
                horizontal,
                gap,
                children,
            } => {
                assert!(*horizontal);
                assert_eq!(*gap, 8.0); // step 2 * 4px = 8px
                assert_eq!(children.len(), 2);
                assert_eq!(
                    children[0],
                    PluginUiNode::Text {
                        content: "42 words".to_owned(),
                        muted: false,
                        bold: false
                    }
                );
                assert_eq!(
                    children[1],
                    PluginUiNode::Button {
                        id: "recount".to_owned(),
                        label: "Recount".to_owned(),
                        primary: false,
                        disabled: true,
                    }
                );
            }
            other => panic!("expected Stack, got {other:?}"),
        }

        // Apply incremental patchSet (matching ui-tree.schema.json $defs.patchSet)
        let patch = WitPatchSet {
            base_rev: 1,
            rev: 2,
            ops: vec![
                WitPatchOp::SetNode {
                    key: "count".to_owned(),
                    node: json!({ "type": "text", "key": "count", "text": "99 words" }),
                },
                WitPatchOp::Insert {
                    parent: "root".to_owned(),
                    index: 2,
                    node: json!({ "type": "badge", "key": "status", "label": "Fresh", "tone": "success" }),
                    styles: None,
                },
            ],
        };
        tree.apply_patch(&patch).expect("patch should apply cleanly");
        assert_eq!(tree.rev, 2);
        assert_eq!(tree.root["children"][0]["text"], "99 words");
        assert_eq!(tree.root["children"][2]["label"], "Fresh");

        // Base-rev mismatch triggers resync signal
        let stale = WitPatchSet {
            base_rev: 1,
            rev: 3,
            ops: vec![],
        };
        assert_eq!(tree.apply_patch(&stale).unwrap_err(), "rev-mismatch");
    }

    #[test]
    fn plugin_ui_tree_mcp_tool_and_reader_event_json_roundtrip() {
        let tree = PluginUiTree {
            plugin_id: "word-count@zinc.example".to_owned(),
            surface: "item-pane-section".to_owned(),
            title: "Word Count".to_owned(),
            root: PluginUiNode::Stack {
                horizontal: false,
                gap: 8.0,
                children: vec![
                    PluginUiNode::Text {
                        content: "Document Metrics".to_owned(),
                        muted: false,
                        bold: true,
                    },
                    PluginUiNode::Badge {
                        label: "Indexed".to_owned(),
                        color: Some("#16A34A".to_owned()),
                    },
                    PluginUiNode::KeyValue {
                        label: "Words".to_owned(),
                        value: "4,812".to_owned(),
                    },
                    PluginUiNode::Toggle {
                        id: "pref:countNumbers".to_owned(),
                        label: "Count numbers".to_owned(),
                        checked: false,
                    },
                    PluginUiNode::Input {
                        id: "pref:excludePattern".to_owned(),
                        placeholder: "Regex".to_owned(),
                        value: "^fig".to_owned(),
                    },
                    PluginUiNode::Link {
                        label: "Docs".to_owned(),
                        url: "https://zinc.example/docs".to_owned(),
                    },
                    PluginUiNode::Divider,
                    PluginUiNode::Button {
                        id: "recount".to_owned(),
                        label: "Recount".to_owned(),
                        primary: true,
                        disabled: true,
                    },
                ],
            },
        };

        let serialized = serde_json::to_string(&tree).expect("serialize PluginUiTree");
        let parsed: PluginUiTree =
            serde_json::from_str(&serialized).expect("deserialize PluginUiTree");
        assert_eq!(parsed, tree);

        // Lossless conversion to canonical WIT JSON schema and back through validator
        let wit_tree = WitUiTree {
            rev: 0,
            styles: Vec::new(),
            root: tree.root.to_wit_schema_node(),
        };
        wit_tree.validate().expect("converted WIT tree should validate");

        let tool = PluginMcpToolDef {
            plugin_id: "mcp-tools@zinc.example".to_owned(),
            name: "count_tagged".to_owned(),
            description: "Count items carrying a tag".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "tag": { "type": "string" } },
                "required": ["tag"]
            }),
        };
        let tool_json = serde_json::to_string(&tool).expect("serialize PluginMcpToolDef");
        let tool_back: PluginMcpToolDef =
            serde_json::from_str(&tool_json).expect("deserialize PluginMcpToolDef");
        assert_eq!(tool_back, tool);
        assert_eq!(
            prefixed_mcp_tool_name(&tool.plugin_id, &tool.name),
            "mcp-tools__count_tagged"
        );

        let reader_ev = PluginReaderHookEvent {
            kind: "selectionChanged".to_owned(),
            item_key: "ITEM0001".to_owned(),
            page_index: 3,
            text: Some("Attention is all you need".to_owned()),
        };
        let ev_json = serde_json::to_string(&reader_ev).expect("serialize PluginReaderHookEvent");
        let ev_back: PluginReaderHookEvent =
            serde_json::from_str(&ev_json).expect("deserialize PluginReaderHookEvent");
        assert_eq!(ev_back, reader_ev);
        assert_eq!(
            normalize_reader_event_kind(&reader_ev.kind),
            "selection-changed"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn plugin_host_ui_action_dispatch_mcp_tools_and_reader_events() {
        let nanos = test_unique_nonce();
        let tmp_root = std::env::temp_dir().join(format!("zn-plugin-ui-test-{nanos}"));
        let plugin_dir = tmp_root.join("demo-plugin");
        fs::create_dir_all(&plugin_dir).expect("create plugin dir");

        let manifest = json!({
            "manifest_version": 1,
            "id": "demo-ui@zinc.test",
            "name": "Demo UI Plugin",
            "version": "1.0.0",
            "description": "Interactive demo plugin for unit testing",
            "author": "Zinc Test Suite",
            "main": { "wasm": "plugin.wasm", "world": "plugin-ui", "language": "rust" },
            "permissions": { "capabilities": ["library.read", "reader.ui", "mcp.expose"] },
            "default_prefs": {
                "countNumbers": false,
                "labelPrefix": "Note:"
            },
            "contributes": {
                "reader_events": ["selectionChanged", "pageChanged"]
            },
            "mcp": {
                "tools": [
                    {
                        "name": "demo_summarize",
                        "description": "Summarize an item",
                        "input_schema": {
                            "type": "object",
                            "properties": { "itemKey": { "type": "string" } },
                            "required": ["itemKey"]
                        }
                    }
                ]
            }
        });
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .expect("write manifest");

        let cache_dir = tmp_root.join("cache");
        let mut host =
            PluginHostRuntime::discover_with_options(&[(tmp_root.clone(), false)], cache_dir, None)
                .expect("discover host");

        // A plugin nobody approved yet stays off: approve everything it asks for.
        let pending = host
            .get_plugin("demo-ui@zinc.test")
            .expect("plugin")
            .pending_approval;
        assert!(host
            .approve_pending_plugin_permissions("demo-ui@zinc.test", &pending)
            .expect("approve")
            .is_empty());

        // 1. Enumerate MCP tools from enabled plugin
        let tools = host.list_mcp_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].plugin_id, "demo-ui@zinc.test");
        assert_eq!(tools[0].name, "demo_summarize");
        assert_eq!(tools[0].description, "Summarize an item");
        assert_eq!(tools[0].input_schema["required"][0], "itemKey");

        // 2. Dispatch UI actions (Toggle + Input + Button)
        let toggled_tree = host
            .invoke_ui_action(PluginUiAction {
                plugin_id: "demo-ui@zinc.test".to_owned(),
                control_id: "pref:countNumbers".to_owned(),
                payload: json!(true),
            })
            .expect("toggle action should succeed");
        assert_eq!(toggled_tree.plugin_id, "demo-ui@zinc.test");
        let tree_json = serde_json::to_string(&toggled_tree).unwrap();
        assert!(tree_json.contains("\"checked\":true"));

        let input_tree = host
            .invoke_ui_action(PluginUiAction {
                plugin_id: "demo-ui@zinc.test".to_owned(),
                control_id: "pref:labelPrefix".to_owned(),
                payload: json!({ "value": "Highlight:" }),
            })
            .expect("input action should succeed");
        let input_json = serde_json::to_string(&input_tree).unwrap();
        assert!(input_json.contains("\"value\":\"Highlight:\""));

        // 3. Dispatch reader hook event
        let responses = host.dispatch_reader_event(&PluginReaderHookEvent {
            kind: "selectionChanged".to_owned(),
            item_key: "ABCD1234".to_owned(),
            page_index: 2,
            text: Some("Key experimental finding".to_owned()),
        });
        assert_eq!(responses.len(), 1);
        assert!(responses[0].contains("demo-ui@zinc.test"));
        assert!(responses[0].contains("selectionChanged"));
        assert!(responses[0].contains("ABCD1234"));

        let _ = fs::remove_dir_all(&tmp_root);
    }
}
