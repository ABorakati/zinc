//! Declarative plugin UI IR matching `zinc:plugin@0.1.0`.
//!
//! Plugins never mutate host DOM or GPUI views directly; instead they produce
//! serializable [`PluginUiTree`] values composed of [`PluginUiNode`] primitives,
//! respond to [`PluginUiAction`] events, advertise [`PluginMcpToolDef`] tools,
//! and react to [`PluginReaderHookEvent`] reader lifecycle notifications.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

    /// Parses a manifest-declared JSON node into a [`PluginUiNode`], accepting either the canonical
    /// tagged `PluginUiNode` representation or shorthand manifest `ui` definitions.
    pub fn from_manifest_value(value: &Value) -> Option<Self> {
        if let Ok(node) = serde_json::from_value::<PluginUiNode>(value.clone()) {
            return Some(node);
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
            "text" => Some(PluginUiNode::Text {
                content: obj
                    .get("content")
                    .or_else(|| obj.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                muted: obj.get("muted").and_then(Value::as_bool).unwrap_or(false),
                bold: obj.get("bold").and_then(Value::as_bool).unwrap_or(false),
            }),
            "badge" => Some(PluginUiNode::Badge {
                label: obj
                    .get("label")
                    .or_else(|| obj.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                color: obj.get("color").and_then(Value::as_str).map(str::to_owned),
            }),
            "button" => Some(PluginUiNode::Button {
                id: obj
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("action")
                    .to_owned(),
                label: obj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("Run")
                    .to_owned(),
                primary: obj.get("primary").and_then(Value::as_bool).unwrap_or(false),
            }),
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
            "toggle" | "switch" | "checkbox" => Some(PluginUiNode::Toggle {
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
            "input" | "textInput" | "text-input" => Some(PluginUiNode::Input {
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
            "link" => Some(PluginUiNode::Link {
                label: obj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                url: obj
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }),
            "divider" | "separator" => Some(PluginUiNode::Divider),
            _ => None,
        }
    }
}

/// Builds a structured fallback [`PluginUiTree`] from a plugin's manifest metadata,
/// preferences, capabilities, and last status message.
#[allow(clippy::too_many_arguments)]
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

    if let Some(homepage) = raw_manifest.get("homepage").and_then(Value::as_str) {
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
            },
            PluginUiNode::Button {
                id: "reset_prefs".to_owned(),
                label: "Reset Defaults".to_owned(),
                primary: false,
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
pub(crate) fn default_mcp_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::PluginHostRuntime;
    use std::fs;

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
                    },
                ],
            },
        };

        let serialized = serde_json::to_string(&tree).expect("serialize PluginUiTree");
        let parsed: PluginUiTree =
            serde_json::from_str(&serialized).expect("deserialize PluginUiTree");
        assert_eq!(parsed, tree);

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
    }

    #[test]
    fn plugin_host_ui_action_dispatch_mcp_tools_and_reader_events() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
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
