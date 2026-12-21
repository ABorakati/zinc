use std::collections::HashMap;

use gpui::{
    AnyElement, ClipboardItem, Context, Div, FontWeight, Global, Hsla, SharedString, div,
    prelude::*, px, relative,
};
use serde_json::{Value, json};
use zn_ui_state::{MenuAction, PluginSectionDef, ToastKind};
use zn_ui_theme::{ThemeTokens, icon, parse_hex_color, toggle_switch, with_alpha};

use crate::ItemPaneView;
use crate::util::open_external_url_in_app;

// ---------------------------------------------------------------------------
// Local interactive UI state for plugin widgets (tabs, accordions, controls)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct PluginViewUiState {
    selected_tabs: HashMap<String, String>,
    accordion_open: HashMap<String, bool>,
    selected_choices: HashMap<String, String>,
    toggle_overrides: HashMap<String, bool>,
    slider_values: HashMap<String, f32>,
}

impl Global for PluginViewUiState {}

fn read_ui_state(cx: &Context<ItemPaneView>) -> PluginViewUiState {
    cx.try_global::<PluginViewUiState>()
        .cloned()
        .unwrap_or_default()
}

fn mutate_ui_state(cx: &mut Context<ItemPaneView>, f: impl FnOnce(&mut PluginViewUiState)) {
    let mut state = cx
        .try_global::<PluginViewUiState>()
        .cloned()
        .unwrap_or_default();
    f(&mut state);
    cx.set_global(state);
    cx.notify();
}

// ---------------------------------------------------------------------------
// Declarative Plugin UI AST (`zinc:plugin@0.1.0` + shorthand nodes)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackDirection {
    Row,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextVariant {
    Body,
    Muted,
    Label,
    Heading,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginButtonLook {
    Standard,
    Primary,
    Ghost,
    Destructive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginChoiceOption {
    pub value: String,
    pub label: String,
    pub icon: Option<String>,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginTabItem {
    pub key: String,
    pub label: String,
    pub icon: Option<String>,
    pub badge: Option<u32>,
    pub disabled: bool,
    pub content: Option<PluginUiNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginTableColumn {
    pub key: String,
    pub label: String,
    pub align: TableAlign,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginTableRow {
    pub id: String,
    pub cells: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PluginCanvasCommand {
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        color: Option<String>,
    },
    Bar {
        label: String,
        value: f32,
        max: Option<f32>,
        color: Option<String>,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        color: Option<String>,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: Option<String>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: Option<String>,
        size: Option<f32>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PluginUiNode {
    Stack {
        direction: StackDirection,
        gap: f32,
        wrap: bool,
        children: Vec<PluginUiNode>,
    },
    Text {
        content: String,
        variant: TextVariant,
        bold: bool,
        color: Option<String>,
    },
    Badge {
        label: String,
        tone: BadgeTone,
        icon: Option<String>,
    },
    Button {
        label: String,
        action_id: String,
        icon: Option<String>,
        look: PluginButtonLook,
        disabled: bool,
    },
    KeyValue {
        key: String,
        value: String,
        mono: bool,
    },
    Toggle {
        label: String,
        checked: bool,
        action_id: String,
        disabled: bool,
    },
    Link {
        label: String,
        url: Option<String>,
        action_id: Option<String>,
        icon: Option<String>,
    },
    Divider,
    Callout {
        tone: BadgeTone,
        title: Option<String>,
        message: String,
        icon: Option<String>,
        children: Vec<PluginUiNode>,
    },
    Progress {
        value: Option<f32>,
        label: Option<String>,
        tone: BadgeTone,
    },
    Select {
        label: Option<String>,
        options: Vec<PluginChoiceOption>,
        selected: Option<String>,
        action_id: String,
        disabled: bool,
    },
    Tabs {
        tabs: Vec<PluginTabItem>,
        selected: Option<String>,
        action_id: Option<String>,
    },
    Table {
        columns: Vec<PluginTableColumn>,
        rows: Vec<PluginTableRow>,
        striped: bool,
        show_header: bool,
        empty: Option<String>,
    },
    Code {
        source: String,
        language: Option<String>,
        copyable: bool,
    },
    Canvas {
        width: f32,
        height: f32,
        title: Option<String>,
        background: Option<String>,
        commands: Vec<PluginCanvasCommand>,
    },
    Embed {
        title: String,
        url: Option<String>,
        summary: Option<String>,
        component: Option<String>,
    },
    Slider {
        label: Option<String>,
        value: f32,
        min: f32,
        max: f32,
        step: f32,
        show_value: bool,
        action_id: String,
        disabled: bool,
    },
    Accordion {
        title: String,
        summary: Option<String>,
        default_open: bool,
        children: Vec<PluginUiNode>,
    },
    EmptyState {
        icon: Option<String>,
        title: String,
        subtitle: Option<String>,
    },
    Icon {
        name: String,
        size: f32,
        color: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginTextLine {
    Heading(String),
    KeyValue { key: String, value: String },
    Bullet(String),
    Divider,
    Paragraph(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PluginSectionContent {
    Tree(PluginUiNode),
    Lines(Vec<PluginTextLine>),
}

// ---------------------------------------------------------------------------
// Parsing: JSON Declarative UI Tree & Plain-Text / Markdown Fallback
// ---------------------------------------------------------------------------

/// Parse a `PluginSectionDef.body` into either a declarative `PluginUiNode` tree
/// (when starting with `{` and matching the plugin UI JSON schema) or structured
/// plain-text / key-value / markdown lines.
pub fn parse_plugin_section_body(body: &str) -> PluginSectionContent {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Some(node) = parse_tree_or_node(&val) {
                return PluginSectionContent::Tree(node);
            }
        }
    }
    PluginSectionContent::Lines(parse_fallback_lines(trimmed))
}

/// Alias for [`parse_plugin_section_body`] for callers parsing generic plugin UI content.
pub fn parse_plugin_view_content(body: &str) -> PluginSectionContent {
    parse_plugin_section_body(body)
}

fn parse_tree_or_node(val: &Value) -> Option<PluginUiNode> {
    let obj = val.as_object()?;
    if let Some(root) = obj.get("root") {
        return parse_ui_node(root);
    }
    parse_ui_node(val)
}

fn prop<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a Value> {
    obj.get(key)
        .or_else(|| obj.get("props").and_then(Value::as_object).and_then(|p| p.get(key)))
}

fn extract_text_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(map) => map
            .get("fallback")
            .and_then(Value::as_str)
            .or_else(|| map.get("text").and_then(Value::as_str))
            .or_else(|| map.get("label").and_then(Value::as_str))
            .or_else(|| map.get("id").and_then(Value::as_str))
            .map(str::to_owned),
        _ => None,
    }
}

fn extract_icon_name(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Object(map) => map
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| map.get("builtin").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned()),
        _ => None,
    }
}

fn extract_color_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Object(map) => map
            .get("token")
            .and_then(Value::as_str)
            .or_else(|| map.get("light").and_then(Value::as_str))
            .or_else(|| map.get("hex").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned()),
        _ => None,
    }
}

fn extract_event_handler(
    obj: &serde_json::Map<String, Value>,
    event_names: &[&str],
) -> Option<String> {
    for key in ["actionId", "action_id", "action", "handler"] {
        if let Some(s) = prop(obj, key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(s.trim().to_owned());
        }
    }
    if let Some(on_map) = prop(obj, "on").and_then(Value::as_object) {
        for ev in event_names {
            if let Some(binding) = on_map.get(*ev) {
                if let Some(s) = binding.as_str().filter(|s| !s.trim().is_empty()) {
                    return Some(s.trim().to_owned());
                }
                if let Some(h) = binding
                    .get("handler")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    return Some(h.trim().to_owned());
                }
            }
        }
    }
    for key in ["id", "key", "name"] {
        if let Some(s) = prop(obj, key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(s.trim().to_owned());
        }
    }
    None
}

fn parse_space_px(val: &Value) -> Option<f32> {
    match val {
        Value::Number(n) => {
            let f = n.as_f64()? as f32;
            // In `ui-tree.schema.json`, integer steps multiply by 4px when <= 8;
            // larger numbers or floats are treated directly as px.
            if f <= 8.0 && f.fract() == 0.0 {
                Some((f * 4.0).clamp(0.0, 48.0))
            } else {
                Some(f.clamp(0.0, 48.0))
            }
        }
        Value::String(s) => s
            .trim()
            .strip_suffix("px")
            .unwrap_or(s.trim())
            .parse::<f32>()
            .ok()
            .map(|v| v.clamp(0.0, 48.0)),
        _ => None,
    }
}

fn parse_direction(
    obj: &serde_json::Map<String, Value>,
    default_dir: StackDirection,
) -> StackDirection {
    let raw = prop(obj, "direction")
        .or_else(|| prop(obj, "orientation"))
        .and_then(Value::as_str)
        .or_else(|| {
            obj.get("style")
                .and_then(Value::as_object)
                .and_then(|s| s.get("direction"))
                .and_then(Value::as_str)
        });
    match raw.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("row" | "horizontal" | "row-reverse") => StackDirection::Row,
        Some("column" | "col" | "vertical" | "column-reverse") => StackDirection::Column,
        _ => default_dir,
    }
}

fn parse_tone(raw: Option<&str>) -> BadgeTone {
    match raw.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("info" | "primary" | "accent") => BadgeTone::Info,
        Some("success" | "ok" | "positive" | "green") => BadgeTone::Success,
        Some("warning" | "warn" | "amber") => BadgeTone::Warning,
        Some("error" | "danger" | "destructive" | "red") => BadgeTone::Error,
        _ => BadgeTone::Neutral,
    }
}

fn parse_table_align(raw: Option<&str>) -> TableAlign {
    match raw.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("center" | "middle") => TableAlign::Center,
        Some("end" | "right") => TableAlign::End,
        _ => TableAlign::Start,
    }
}

fn parse_children(obj: &serde_json::Map<String, Value>) -> Vec<PluginUiNode> {
    let mut children = Vec::new();
    if let Some(arr) = prop(obj, "children").and_then(Value::as_array) {
        for child in arr {
            if let Some(parsed) = parse_ui_node(child) {
                children.push(parsed);
            }
        }
    }
    children
}

fn parse_canvas_command(val: &Value) -> Option<PluginCanvasCommand> {
    let obj = val.as_object()?;
    let op = obj
        .get("op")
        .or_else(|| obj.get("kind"))
        .or_else(|| obj.get("type"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());

    let style_obj = obj.get("style").and_then(Value::as_object);
    let color = obj
        .get("color")
        .or_else(|| obj.get("fill"))
        .or_else(|| style_obj.and_then(|s| s.get("fill")))
        .or_else(|| {
            style_obj
                .and_then(|s| s.get("stroke"))
                .and_then(Value::as_object)
                .and_then(|st| st.get("color"))
        })
        .and_then(extract_color_string);

    match op.as_deref() {
        Some("rect" | "box") => {
            let x = obj.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = obj.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let width = obj
                .get("width")
                .or_else(|| obj.get("w"))
                .and_then(Value::as_f64)
                .unwrap_or(16.0) as f32;
            let height = obj
                .get("height")
                .or_else(|| obj.get("h"))
                .and_then(Value::as_f64)
                .unwrap_or(16.0) as f32;
            let radius = obj
                .get("cornerRadius")
                .or_else(|| obj.get("radius"))
                .or_else(|| obj.get("rx"))
                .and_then(Value::as_f64)
                .unwrap_or(2.0) as f32;
            Some(PluginCanvasCommand::Rect {
                x,
                y,
                width: width.max(1.0),
                height: height.max(1.0),
                radius: radius.max(0.0),
                color,
            })
        }
        Some("bar") => {
            let label = obj
                .get("label")
                .or_else(|| obj.get("name"))
                .and_then(extract_text_value)
                .unwrap_or_default();
            let value = obj.get("value").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let max = obj.get("max").and_then(Value::as_f64).map(|m| m as f32);
            Some(PluginCanvasCommand::Bar {
                label,
                value,
                max,
                color,
            })
        }
        Some("circle" | "dot" | "ellipse" | "point") => {
            let cx = obj
                .get("cx")
                .or_else(|| obj.get("x"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            let cy = obj
                .get("cy")
                .or_else(|| obj.get("y"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            let r = obj
                .get("r")
                .or_else(|| obj.get("radius"))
                .or_else(|| obj.get("rx"))
                .and_then(Value::as_f64)
                .unwrap_or(4.0) as f32;
            Some(PluginCanvasCommand::Circle {
                cx,
                cy,
                r: r.max(1.5),
                color,
            })
        }
        Some("line") => {
            let x1 = obj.get("x1").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y1 = obj.get("y1").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let x2 = obj.get("x2").and_then(Value::as_f64).unwrap_or(x1 as f64) as f32;
            let y2 = obj.get("y2").and_then(Value::as_f64).unwrap_or(y1 as f64) as f32;
            let width = obj
                .get("width")
                .or_else(|| {
                    style_obj
                        .and_then(|s| s.get("stroke"))
                        .and_then(Value::as_object)
                        .and_then(|st| st.get("width"))
                })
                .and_then(Value::as_f64)
                .unwrap_or(2.0) as f32;
            Some(PluginCanvasCommand::Line {
                x1,
                y1,
                x2,
                y2,
                width: width.clamp(1.0, 12.0),
                color,
            })
        }
        Some("text" | "label") => {
            let x = obj.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = obj.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let text = obj
                .get("text")
                .or_else(|| obj.get("label"))
                .and_then(extract_text_value)
                .unwrap_or_default();
            let size = obj.get("size").and_then(|v| match v {
                Value::Number(n) => n.as_f64().map(|f| f as f32),
                Value::String(s) => Some(match s.as_str() {
                    "xs" => 9.5,
                    "sm" => 10.5,
                    "lg" => 13.0,
                    "xl" => 15.0,
                    _ => 11.0,
                }),
                _ => None,
            });
            Some(PluginCanvasCommand::Text {
                x,
                y,
                text,
                color,
                size,
            })
        }
        None => {
            // Bare `{ label, value }` shorthand inside `bars`
            if obj.contains_key("value") {
                let label = obj
                    .get("label")
                    .or_else(|| obj.get("name"))
                    .and_then(extract_text_value)
                    .unwrap_or_default();
                let value = obj.get("value").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                let max = obj.get("max").and_then(Value::as_f64).map(|m| m as f32);
                Some(PluginCanvasCommand::Bar {
                    label,
                    value,
                    max,
                    color,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn friendly_embed_component_title(component: &str) -> String {
    match component {
        "note-editor" => "Note Editor".into(),
        "item-box" => "Item Details".into(),
        "abstract-box" => "Abstract".into(),
        "attachments-box" => "Attachments".into(),
        "notes-box" => "Notes".into(),
        "tags-box" => "Tags".into(),
        "related-box" => "Related Items".into(),
        "libraries-collections-box" => "Collections".into(),
        "attachment-preview" => "Attachment Preview".into(),
        "attachment-annotations" => "Annotations".into(),
        "item-picker" => "Item Picker".into(),
        "collection-picker" => "Collection Picker".into(),
        "search-builder" => "Search Builder".into(),
        "style-picker" => "Citation Style Picker".into(),
        other => other
            .split(['-', '_'])
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut chars = w.chars();
                match chars.next() {
                    Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Returns `true` when `url` is a safe `http://` or `https://` URL without control characters.
pub fn is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("https://") && trimmed.len() > "https://".len())
        || (lower.starts_with("http://") && trimmed.len() > "http://".len())
}

pub fn parse_ui_node(val: &Value) -> Option<PluginUiNode> {
    let obj = val.as_object()?;
    if obj.get("hidden").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let ty = obj.get("type")?.as_str()?.trim().to_ascii_lowercase();

    match ty.as_str() {
        "stack" | "box" | "row" | "column" | "vstack" | "hstack" | "card" | "group" | "toolbar"
        | "form" | "scroll" | "grid" | "split" | "deck" => {
            let default_dir = match ty.as_str() {
                "row" | "hstack" | "toolbar" => StackDirection::Row,
                _ => StackDirection::Column,
            };
            let direction = parse_direction(obj, default_dir);
            let gap = prop(obj, "gap")
                .or_else(|| obj.get("style").and_then(|s| s.get("gap")))
                .and_then(parse_space_px)
                .unwrap_or(6.0);
            let wrap = prop(obj, "wrap")
                .and_then(Value::as_bool)
                .or_else(|| {
                    obj.get("style")
                        .and_then(|s| s.get("wrap"))
                        .and_then(Value::as_bool)
                })
                .unwrap_or(direction == StackDirection::Row);
            let mut children = Vec::new();
            if let Some(caption) = prop(obj, "caption").and_then(extract_text_value) {
                if !caption.trim().is_empty() {
                    children.push(PluginUiNode::Text {
                        content: caption,
                        variant: TextVariant::Label,
                        bold: true,
                        color: None,
                    });
                }
            }
            children.extend(parse_children(obj));
            Some(PluginUiNode::Stack {
                direction,
                gap,
                wrap,
                children,
            })
        }
        "text" | "rich-text" => {
            let content = prop(obj, "text")
                .or_else(|| prop(obj, "content"))
                .or_else(|| prop(obj, "source"))
                .or_else(|| prop(obj, "value"))
                .and_then(extract_text_value)
                .or_else(|| {
                    prop(obj, "runs").and_then(Value::as_array).map(|runs| {
                        runs.iter()
                            .filter_map(|r| match r {
                                Value::String(s) => Some(s.clone()),
                                Value::Object(m) => m.get("text").and_then(extract_text_value),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("")
                    })
                })
                .unwrap_or_default();

            let kind_str = prop(obj, "kind")
                .or_else(|| prop(obj, "variant"))
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_lowercase());
            let variant = match kind_str.as_deref() {
                Some("heading" | "heading1" | "heading2" | "heading3" | "title") => {
                    TextVariant::Heading
                }
                Some("label") => TextVariant::Label,
                Some("caption" | "muted" | "secondary") => TextVariant::Muted,
                Some("mono" | "code") => TextVariant::Mono,
                _ => {
                    if prop(obj, "mono").and_then(Value::as_bool) == Some(true) {
                        TextVariant::Mono
                    } else if prop(obj, "muted").and_then(Value::as_bool) == Some(true) {
                        TextVariant::Muted
                    } else {
                        TextVariant::Body
                    }
                }
            };
            let bold = prop(obj, "bold").and_then(Value::as_bool).unwrap_or(false)
                || obj
                    .get("style")
                    .and_then(|s| s.get("fontWeight"))
                    .and_then(Value::as_str)
                    .is_some_and(|w| matches!(w, "semibold" | "bold"));
            let color = prop(obj, "color")
                .and_then(extract_color_string)
                .or_else(|| {
                    obj.get("style")
                        .and_then(|s| s.get("foreground"))
                        .and_then(extract_color_string)
                });

            Some(PluginUiNode::Text {
                content,
                variant,
                bold,
                color,
            })
        }
        "badge" => {
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "text"))
                .or_else(|| prop(obj, "value"))
                .and_then(extract_text_value)?;
            let tone = parse_tone(
                prop(obj, "tone")
                    .or_else(|| prop(obj, "variant"))
                    .and_then(Value::as_str),
            );
            let icon_name = prop(obj, "icon").and_then(extract_icon_name);
            Some(PluginUiNode::Badge {
                label,
                tone,
                icon: icon_name,
            })
        }
        "button" => {
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "text"))
                .and_then(extract_text_value)
                .unwrap_or_else(|| "Run".into());
            let action_id = extract_event_handler(obj, &["press", "click", "activate"])
                .unwrap_or_else(|| slugify_action(&label));
            let icon_name = prop(obj, "icon").and_then(extract_icon_name);
            let look = match prop(obj, "look")
                .or_else(|| prop(obj, "variant"))
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_lowercase())
                .as_deref()
            {
                Some("primary") => PluginButtonLook::Primary,
                Some("ghost" | "link") => PluginButtonLook::Ghost,
                Some("destructive" | "danger") => PluginButtonLook::Destructive,
                _ => PluginButtonLook::Standard,
            };
            let disabled = prop(obj, "disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(PluginUiNode::Button {
                label,
                action_id,
                icon: icon_name,
                look,
                disabled,
            })
        }
        "kv" | "key-value" | "keyvalue" | "stat" => {
            let key = prop(obj, "key")
                .or_else(|| prop(obj, "label"))
                .and_then(extract_text_value)?;
            let value = prop(obj, "value")
                .or_else(|| prop(obj, "text"))
                .and_then(extract_text_value)
                .unwrap_or_else(|| "—".into());
            let mono = prop(obj, "mono").and_then(Value::as_bool).unwrap_or(false);
            Some(PluginUiNode::KeyValue { key, value, mono })
        }
        "toggle" | "switch" | "checkbox" => {
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "text"))
                .and_then(extract_text_value)
                .unwrap_or_else(|| "Option".into());
            let checked = prop(obj, "checked")
                .or_else(|| prop(obj, "on"))
                .or_else(|| prop(obj, "value"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let action_id = extract_event_handler(obj, &["toggle", "change", "press"])
                .unwrap_or_else(|| format!("toggle:{}", slugify_action(&label)));
            let disabled = prop(obj, "disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(PluginUiNode::Toggle {
                label,
                checked,
                action_id,
                disabled,
            })
        }
        "link" => {
            let url = prop(obj, "url")
                .or_else(|| prop(obj, "href"))
                .and_then(Value::as_str)
                .or_else(|| {
                    prop(obj, "target")
                        .and_then(Value::as_object)
                        .and_then(|t| t.get("url"))
                        .and_then(Value::as_str)
                })
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned());
            let action_id = prop(obj, "target")
                .and_then(Value::as_object)
                .and_then(|t| t.get("handler"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned())
                .or_else(|| extract_event_handler(obj, &["press", "activate"]));
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "text"))
                .and_then(extract_text_value)
                .or_else(|| url.clone())
                .unwrap_or_else(|| "Open link".into());
            let icon_name = prop(obj, "icon").and_then(extract_icon_name);
            Some(PluginUiNode::Link {
                label,
                url,
                action_id,
                icon: icon_name,
            })
        }
        "divider" | "separator" | "hr" => Some(PluginUiNode::Divider),
        "callout" | "alert" | "banner" => {
            let tone = parse_tone(
                prop(obj, "tone")
                    .or_else(|| prop(obj, "variant"))
                    .or_else(|| prop(obj, "severity"))
                    .and_then(Value::as_str),
            );
            let title = prop(obj, "title")
                .or_else(|| prop(obj, "heading"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let message = prop(obj, "message")
                .or_else(|| prop(obj, "text"))
                .or_else(|| prop(obj, "body"))
                .or_else(|| prop(obj, "description"))
                .and_then(extract_text_value)
                .unwrap_or_default();
            let icon_name = prop(obj, "icon").and_then(extract_icon_name);
            let children = parse_children(obj);
            Some(PluginUiNode::Callout {
                tone,
                title,
                message,
                icon: icon_name,
                children,
            })
        }
        "progress" => {
            let max = prop(obj, "max").and_then(Value::as_f64);
            let value = prop(obj, "value").and_then(Value::as_f64).map(|raw| {
                if let Some(m) = max.filter(|m| *m > 0.0) {
                    (raw / m).clamp(0.0, 1.0) as f32
                } else if raw > 1.0 {
                    (raw / 100.0).clamp(0.0, 1.0) as f32
                } else {
                    raw.clamp(0.0, 1.0) as f32
                }
            });
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "text"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let tone = parse_tone(prop(obj, "tone").and_then(Value::as_str));
            Some(PluginUiNode::Progress { value, label, tone })
        }
        "select" | "radio-group" | "segmented" => {
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "placeholder"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let mut options = Vec::new();
            if let Some(arr) = prop(obj, "options")
                .or_else(|| prop(obj, "choices"))
                .and_then(Value::as_array)
            {
                for item in arr {
                    match item {
                        Value::String(s) => options.push(PluginChoiceOption {
                            value: s.clone(),
                            label: s.clone(),
                            icon: None,
                            disabled: false,
                        }),
                        Value::Object(m) => {
                            let val_str = m
                                .get("value")
                                .or_else(|| m.get("id"))
                                .and_then(extract_text_value);
                            let lbl_str = m
                                .get("label")
                                .or_else(|| m.get("text"))
                                .and_then(extract_text_value);
                            if let Some(v) = val_str.or_else(|| lbl_str.clone()) {
                                options.push(PluginChoiceOption {
                                    label: lbl_str.unwrap_or_else(|| v.clone()),
                                    value: v,
                                    icon: m.get("icon").and_then(extract_icon_name),
                                    disabled: m
                                        .get("disabled")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            let selected = prop(obj, "value")
                .or_else(|| prop(obj, "selected"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let action_id = extract_event_handler(obj, &["change", "select", "press"])
                .unwrap_or_else(|| {
                    label
                        .as_deref()
                        .map(|l| format!("select:{}", slugify_action(l)))
                        .unwrap_or_else(|| "select".into())
                });
            let disabled = prop(obj, "disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(PluginUiNode::Select {
                label,
                options,
                selected,
                action_id,
                disabled,
            })
        }
        "tabs" => {
            let child_panels = parse_children(obj);
            let mut tabs = Vec::new();
            if let Some(arr) = prop(obj, "tabs")
                .or_else(|| prop(obj, "items"))
                .and_then(Value::as_array)
            {
                for (idx, item) in arr.iter().enumerate() {
                    if let Some(m) = item.as_object() {
                        let key = m
                            .get("key")
                            .or_else(|| m.get("id"))
                            .and_then(extract_text_value)
                            .unwrap_or_else(|| format!("tab-{idx}"));
                        let label = m
                            .get("label")
                            .or_else(|| m.get("title"))
                            .and_then(extract_text_value)
                            .unwrap_or_else(|| key.clone());
                        let icon_name = m.get("icon").and_then(extract_icon_name);
                        let badge = m.get("badge").and_then(Value::as_u64).map(|b| b as u32);
                        let disabled = m.get("disabled").and_then(Value::as_bool).unwrap_or(false);
                        let inline_content = m
                            .get("content")
                            .or_else(|| m.get("body"))
                            .and_then(|c| {
                                if c.is_object() {
                                    parse_ui_node(c)
                                } else {
                                    extract_text_value(c).map(|text| PluginUiNode::Text {
                                        content: text,
                                        variant: TextVariant::Body,
                                        bold: false,
                                        color: None,
                                    })
                                }
                            })
                            .or_else(|| {
                                m.get("children").and_then(Value::as_array).map(|kids| {
                                    PluginUiNode::Stack {
                                        direction: StackDirection::Column,
                                        gap: 6.0,
                                        wrap: false,
                                        children: kids
                                            .iter()
                                            .filter_map(parse_ui_node)
                                            .collect(),
                                    }
                                })
                            });
                        let content = inline_content.or_else(|| child_panels.get(idx).cloned());
                        tabs.push(PluginTabItem {
                            key,
                            label,
                            icon: icon_name,
                            badge,
                            disabled,
                            content,
                        });
                    } else if let Some(lbl) = item.as_str() {
                        tabs.push(PluginTabItem {
                            key: slugify_action(lbl),
                            label: lbl.to_owned(),
                            icon: None,
                            badge: None,
                            disabled: false,
                            content: child_panels.get(idx).cloned(),
                        });
                    }
                }
            }
            let selected = prop(obj, "selected")
                .or_else(|| prop(obj, "active"))
                .or_else(|| prop(obj, "value"))
                .and_then(|v| match v {
                    Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                    Value::Number(n) => n
                        .as_u64()
                        .and_then(|i| tabs.get(i as usize).map(|t| t.key.clone())),
                    _ => None,
                });
            let action_id = extract_event_handler(obj, &["change", "select", "press"]);
            Some(PluginUiNode::Tabs {
                tabs,
                selected,
                action_id,
            })
        }
        "table" => {
            let mut columns = Vec::new();
            if let Some(cols_arr) = prop(obj, "columns")
                .or_else(|| prop(obj, "headers"))
                .and_then(Value::as_array)
            {
                for (idx, col) in cols_arr.iter().enumerate() {
                    match col {
                        Value::String(s) => columns.push(PluginTableColumn {
                            key: s.clone(),
                            label: s.clone(),
                            align: TableAlign::Start,
                        }),
                        Value::Object(m) => {
                            let key = m
                                .get("key")
                                .or_else(|| m.get("id"))
                                .and_then(extract_text_value)
                                .unwrap_or_else(|| format!("col-{idx}"));
                            let label = m
                                .get("label")
                                .or_else(|| m.get("title"))
                                .and_then(extract_text_value)
                                .unwrap_or_else(|| key.clone());
                            let align = parse_table_align(m.get("align").and_then(Value::as_str));
                            columns.push(PluginTableColumn { key, label, align });
                        }
                        _ => {}
                    }
                }
            }
            let mut rows = Vec::new();
            if let Some(rows_arr) = prop(obj, "rows").and_then(Value::as_array) {
                for (ridx, row) in rows_arr.iter().enumerate() {
                    match row {
                        Value::Array(cells) => {
                            rows.push(PluginTableRow {
                                id: format!("row-{ridx}"),
                                cells: cells
                                    .iter()
                                    .map(|c| extract_text_value(c).unwrap_or_default())
                                    .collect(),
                            });
                        }
                        Value::Object(m) => {
                            let id = m
                                .get("id")
                                .and_then(extract_text_value)
                                .unwrap_or_else(|| format!("row-{ridx}"));
                            let cells = if let Some(cell_arr) =
                                m.get("cells").and_then(Value::as_array)
                            {
                                cell_arr
                                    .iter()
                                    .map(|c| match c {
                                        Value::Object(cm) => cm
                                            .get("text")
                                            .or_else(|| cm.get("value"))
                                            .or_else(|| cm.get("label"))
                                            .and_then(extract_text_value)
                                            .unwrap_or_default(),
                                        other => extract_text_value(other).unwrap_or_default(),
                                    })
                                    .collect()
                            } else if !columns.is_empty() {
                                columns
                                    .iter()
                                    .map(|col| {
                                        m.get(&col.key)
                                            .and_then(extract_text_value)
                                            .unwrap_or_default()
                                    })
                                    .collect()
                            } else {
                                m.values()
                                    .map(|v| extract_text_value(v).unwrap_or_default())
                                    .collect()
                            };
                            rows.push(PluginTableRow { id, cells });
                        }
                        _ => {}
                    }
                }
            }
            let striped = prop(obj, "striped")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let show_header = prop(obj, "header")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let empty = prop(obj, "empty")
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            Some(PluginUiNode::Table {
                columns,
                rows,
                striped,
                show_header,
                empty,
            })
        }
        "code" | "code-block" | "codeblock" => {
            let source = prop(obj, "source")
                .or_else(|| prop(obj, "code"))
                .or_else(|| prop(obj, "text"))
                .or_else(|| prop(obj, "value"))
                .and_then(extract_text_value)
                .unwrap_or_default();
            let language = prop(obj, "language")
                .or_else(|| prop(obj, "lang"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned());
            let copyable = prop(obj, "copyButton")
                .or_else(|| prop(obj, "copyable"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Some(PluginUiNode::Code {
                source,
                language,
                copyable,
            })
        }
        "canvas" => {
            let width = prop(obj, "width")
                .and_then(Value::as_f64)
                .unwrap_or(280.0)
                .clamp(40.0, 640.0) as f32;
            let height = prop(obj, "height")
                .and_then(Value::as_f64)
                .unwrap_or(120.0)
                .clamp(32.0, 360.0) as f32;
            let title = prop(obj, "title")
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let background = prop(obj, "background").and_then(extract_color_string);
            let mut commands = Vec::new();
            for list_key in ["ops", "commands", "bars"] {
                if let Some(arr) = prop(obj, list_key).and_then(Value::as_array) {
                    for item in arr {
                        if let Some(cmd) = parse_canvas_command(item) {
                            commands.push(cmd);
                        }
                    }
                }
            }
            Some(PluginUiNode::Canvas {
                width,
                height,
                title,
                background,
                commands,
            })
        }
        "embed" | "web-view" | "webview" => {
            let url = prop(obj, "url")
                .or_else(|| prop(obj, "src"))
                .and_then(Value::as_str)
                .or_else(|| {
                    prop(obj, "source").and_then(|s| {
                        s.as_str()
                            .or_else(|| s.get("url").and_then(Value::as_str))
                    })
                })
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned());
            let component = prop(obj, "component")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned());
            let title = prop(obj, "title")
                .or_else(|| prop(obj, "label"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if let Some(ref c) = component {
                        friendly_embed_component_title(c)
                    } else if let Some(ref u) = url {
                        u.trim_start_matches("https://")
                            .trim_start_matches("http://")
                            .split('/')
                            .next()
                            .filter(|h| !h.is_empty())
                            .unwrap_or("Embedded Page")
                            .to_owned()
                    } else {
                        "Embedded View".into()
                    }
                });
            let summary = prop(obj, "summary")
                .or_else(|| prop(obj, "description"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            Some(PluginUiNode::Embed {
                title,
                url,
                summary,
                component,
            })
        }
        "slider" => {
            let label = prop(obj, "label")
                .or_else(|| prop(obj, "text"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let min = prop(obj, "min").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let raw_max = prop(obj, "max").and_then(Value::as_f64).unwrap_or(100.0) as f32;
            let max = if raw_max > min { raw_max } else { min + 1.0 };
            let value = prop(obj, "value")
                .and_then(Value::as_f64)
                .map(|v| (v as f32).clamp(min, max))
                .unwrap_or(min);
            let step = prop(obj, "step")
                .and_then(Value::as_f64)
                .map(|s| (s as f32).max(0.01))
                .unwrap_or_else(|| ((max - min) / 10.0).max(0.1));
            let show_value = prop(obj, "showValue")
                .or_else(|| prop(obj, "show_value"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let action_id = extract_event_handler(obj, &["change", "input"])
                .unwrap_or_else(|| {
                    label
                        .as_deref()
                        .map(|l| format!("slider:{}", slugify_action(l)))
                        .unwrap_or_else(|| "slider".into())
                });
            let disabled = prop(obj, "disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(PluginUiNode::Slider {
                label,
                value,
                min,
                max,
                step,
                show_value,
                action_id,
                disabled,
            })
        }
        "accordion" | "disclosure" | "section" | "collapsible" => {
            let title = prop(obj, "title")
                .or_else(|| prop(obj, "label"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Details".into());
            let summary = prop(obj, "summary")
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            let default_open = prop(obj, "open")
                .or_else(|| prop(obj, "expanded"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut children = parse_children(obj);
            if children.is_empty() {
                if let Some(body) = prop(obj, "body").or_else(|| prop(obj, "content")) {
                    if let Some(node) = parse_ui_node(body) {
                        children.push(node);
                    } else if let Some(text) = extract_text_value(body) {
                        if !text.trim().is_empty() {
                            children.push(PluginUiNode::Text {
                                content: text,
                                variant: TextVariant::Body,
                                bold: false,
                                color: None,
                            });
                        }
                    }
                }
            }
            Some(PluginUiNode::Accordion {
                title,
                summary,
                default_open,
                children,
            })
        }
        "empty-state" | "empty_state" | "emptystate" | "empty" => {
            let icon_name = prop(obj, "icon").and_then(extract_icon_name);
            let title = prop(obj, "title")
                .or_else(|| prop(obj, "heading"))
                .or_else(|| prop(obj, "label"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Nothing to show".into());
            let subtitle = prop(obj, "subtitle")
                .or_else(|| prop(obj, "description"))
                .or_else(|| prop(obj, "message"))
                .and_then(extract_text_value)
                .filter(|s| !s.trim().is_empty());
            Some(PluginUiNode::EmptyState {
                icon: icon_name,
                title,
                subtitle,
            })
        }
        "icon" => {
            let name = prop(obj, "icon")
                .or_else(|| prop(obj, "name"))
                .and_then(extract_icon_name)?;
            let size = prop(obj, "size")
                .and_then(Value::as_f64)
                .unwrap_or(14.0)
                .clamp(10.0, 32.0) as f32;
            let color = prop(obj, "color").and_then(extract_color_string);
            Some(PluginUiNode::Icon { name, size, color })
        }
        _ => None,
    }
}

fn slugify_action(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut prev_dash = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let clean = out.trim_matches('-').to_owned();
    if clean.is_empty() {
        "action".into()
    } else {
        clean
    }
}

pub fn parse_fallback_lines(raw: &str) -> Vec<PluginTextLine> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            out.push(PluginTextLine::Divider);
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            let clean = rest.trim();
            if !clean.is_empty() {
                out.push(PluginTextLine::Heading(clean.to_owned()));
            }
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("• "))
        {
            let clean = rest.trim();
            if !clean.is_empty() {
                out.push(PluginTextLine::Bullet(clean.to_owned()));
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            let is_url_scheme = val.starts_with("//")
                || key.eq_ignore_ascii_case("http")
                || key.eq_ignore_ascii_case("https")
                || key.eq_ignore_ascii_case("mailto");
            if !key.is_empty() && !val.is_empty() && key.len() <= 36 && !is_url_scheme {
                out.push(PluginTextLine::KeyValue {
                    key: key.to_owned(),
                    value: val.to_owned(),
                });
                continue;
            }
        }
        out.push(PluginTextLine::Paragraph(trimmed.to_owned()));
    }
    out
}

// ---------------------------------------------------------------------------
// GPUI Quiet Paper Rendering
// ---------------------------------------------------------------------------

/// Renders a single registered `PluginSectionDef` as a collapsible Quiet Paper
/// card inside the ItemPane, supporting both declarative JSON UI trees and
/// formatted plain-text / key-value / markdown fallbacks.
pub fn render_plugin_section(
    view: &ItemPaneView,
    section: &PluginSectionDef,
    section_idx: usize,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let collapse_key = format!("plugin:{}:{}", section.plugin_id, section.id);
    let collapsed = view
        .state
        .read(cx)
        .collapsed_itempane_sections
        .contains(&collapse_key);
    let plugin_display = view
        .state
        .read(cx)
        .plugins
        .plugins
        .iter()
        .find(|p| p.id == section.plugin_id)
        .map(|p| p.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| section.plugin_id.clone());

    let chevron = if collapsed {
        "chevron-right"
    } else {
        "chevron-down"
    };
    let toggle_key = collapse_key.clone();
    let head_hover = with_alpha(theme.foreground, 0.05);
    let glass = theme.glass;

    let parsed = parse_plugin_section_body(&section.body);

    let mut card = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.card)
        .overflow_hidden()
        .child(
            div()
                .id(SharedString::from(format!(
                    "ip-plugin-sec-{section_idx}-{}",
                    section.id
                )))
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .cursor_pointer()
                .hover(move |s| s.bg(head_hover))
                .active(move |s| {
                    s.bg(glass.accordion_pressed_fill(head_hover))
                        .shadow(glass.accordion_pressed_shadows())
                })
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let k = toggle_key.clone();
                    this.state.update(cx, |s, cx| {
                        if s.collapsed_itempane_sections.contains(&k) {
                            s.collapsed_itempane_sections.remove(&k);
                        } else {
                            s.collapsed_itempane_sections.insert(k);
                        }
                        cx.notify();
                    });
                }))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(chevron, 12., theme.muted_foreground))
                        .child(icon("puzzle", 13., theme.primary_deep))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(section.title.clone()),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .rounded_full()
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .px(px(7.))
                        .py(px(1.))
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(plugin_display),
                ),
        );

    if !collapsed {
        let body_content: AnyElement = match parsed {
            PluginSectionContent::Tree(ref node) => {
                render_plugin_ui_tree(node, &section.plugin_id, section_idx, theme, cx)
            }
            PluginSectionContent::Lines(ref lines) => {
                render_fallback_lines(lines, &section.plugin_id, theme).into_any_element()
            }
        };

        card = card.child(
            div()
                .w_full()
                .border_t_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(10.))
                .py(px(9.))
                .child(body_content),
        );
    }

    card
}

/// Renders a parsed [`PluginUiNode`] tree natively in GPUI using Quiet Paper tokens.
pub fn render_plugin_ui_tree(
    node: &PluginUiNode,
    plugin_id: &str,
    section_idx: usize,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    let mut id_counter = 0usize;
    render_ui_node(node, plugin_id, section_idx, &mut id_counter, theme, cx)
}

fn resolve_badge_colors(tone: BadgeTone, theme: &ThemeTokens) -> (Hsla, Hsla, Hsla) {
    match tone {
        BadgeTone::Info => (theme.primary_soft, theme.primary_line, theme.primary_deep),
        BadgeTone::Success => (
            theme.success,
            with_alpha(theme.success_foreground, 0.25),
            theme.success_foreground,
        ),
        BadgeTone::Warning => (
            theme.warning,
            with_alpha(theme.warning_foreground, 0.28),
            theme.warning_foreground,
        ),
        BadgeTone::Error => (
            theme.error,
            with_alpha(theme.destructive, 0.35),
            theme.destructive,
        ),
        BadgeTone::Neutral => (theme.muted, theme.border, theme.secondary_foreground),
    }
}

fn callout_default_icon(tone: BadgeTone) -> &'static str {
    match tone {
        BadgeTone::Info => "info",
        BadgeTone::Success => "circle-check",
        BadgeTone::Warning => "triangle-alert",
        BadgeTone::Error => "circle-alert",
        BadgeTone::Neutral => "bell",
    }
}

fn resolve_text_color(color: Option<&str>, theme: &ThemeTokens, fallback: Hsla) -> Hsla {
    let Some(raw) = color else {
        return fallback;
    };
    let s = raw.trim();
    if s.starts_with('#') {
        return parse_hex_color(s).unwrap_or(fallback);
    }
    match s.to_ascii_lowercase().as_str() {
        "primary" | "palette-blue" => theme.primary,
        "primary-deep" => theme.primary_deep,
        "muted" | "muted-foreground" | "palette-slate" => theme.muted_foreground,
        "foreground" => theme.foreground,
        "success" | "success-foreground" | "palette-green" => theme.success_foreground,
        "warning" | "warning-foreground" | "palette-amber" => theme.warning_foreground,
        "destructive" | "error" | "error-foreground" | "palette-rose" => theme.destructive,
        "orange" | "palette-rust" => theme.orange,
        "amber" => theme.amber,
        _ => fallback,
    }
}

fn canvas_accent_color(idx: usize, color: Option<&str>, theme: &ThemeTokens) -> Hsla {
    if let Some(raw) = color {
        return resolve_text_color(Some(raw), theme, theme.primary);
    }
    let palette = [
        theme.primary,
        theme.success_foreground,
        theme.warning_foreground,
        theme.orange,
        theme.primary_deep,
    ];
    palette[idx % palette.len()]
}

fn format_slider_number(val: f32) -> String {
    if (val - val.round()).abs() < 0.005 {
        format!("{}", val.round() as i64)
    } else {
        format!("{val:.1}")
    }
}

fn render_ui_node(
    node: &PluginUiNode,
    plugin_id: &str,
    section_idx: usize,
    id_counter: &mut usize,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    let nid = *id_counter;
    *id_counter += 1;

    match node {
        PluginUiNode::Stack {
            direction,
            gap,
            wrap,
            children,
        } => {
            let mut el = div().flex().gap(px(*gap));
            el = match direction {
                StackDirection::Row => el.flex_row().items_center().when(*wrap, |d| d.flex_wrap()),
                StackDirection::Column => el.flex_col().w_full(),
            };
            for child in children {
                el = el.child(render_ui_node(
                    child,
                    plugin_id,
                    section_idx,
                    id_counter,
                    theme,
                    cx,
                ));
            }
            el.into_any_element()
        }
        PluginUiNode::Text {
            content,
            variant,
            bold,
            color,
        } => {
            let (size, default_fg, default_weight, mono) = match variant {
                TextVariant::Heading => (13.0, theme.foreground, FontWeight::SEMIBOLD, false),
                TextVariant::Label => (11.5, theme.muted_foreground, FontWeight::MEDIUM, false),
                TextVariant::Muted => (12.0, theme.muted_foreground, FontWeight::NORMAL, false),
                TextVariant::Mono => (11.5, theme.foreground, FontWeight::NORMAL, true),
                TextVariant::Body => (12.5, theme.foreground, FontWeight::NORMAL, false),
            };
            let fg = resolve_text_color(color.as_deref(), theme, default_fg);
            let weight = if *bold {
                FontWeight::SEMIBOLD
            } else {
                default_weight
            };
            let mut el = div()
                .text_size(px(size * theme.scale))
                .line_height(px((size + 5.0) * theme.scale))
                .font_weight(weight)
                .text_color(fg);
            if mono {
                el = el.font_family(theme.font_mono.clone());
            }
            el.child(content.clone()).into_any_element()
        }
        PluginUiNode::Badge {
            label,
            tone,
            icon: ic_opt,
        } => {
            let (bg, border, fg) = resolve_badge_colors(*tone, theme);
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .border_1()
                .border_color(border)
                .bg(bg)
                .px(px(8.))
                .py(px(2.))
                .when_some(ic_opt.as_deref(), |d, ic| d.child(icon(ic, 11., fg)))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(label.clone()),
                )
                .into_any_element()
        }
        PluginUiNode::Button {
            label,
            action_id,
            icon: ic_opt,
            look,
            disabled,
        } => {
            let (bg, border, fg, hover_bg) = match look {
                PluginButtonLook::Primary => (
                    theme.primary,
                    theme.primary,
                    theme.primary_foreground,
                    with_alpha(theme.primary, 0.9),
                ),
                PluginButtonLook::Ghost => (
                    Hsla::transparent_black(),
                    Hsla::transparent_black(),
                    theme.foreground,
                    theme.accent,
                ),
                PluginButtonLook::Destructive => (
                    theme.error,
                    with_alpha(theme.destructive, 0.4),
                    theme.destructive,
                    with_alpha(theme.destructive, 0.16),
                ),
                PluginButtonLook::Standard => (
                    theme.background,
                    theme.border,
                    theme.foreground,
                    theme.accent,
                ),
            };
            let pid = plugin_id.to_owned();
            let aid = action_id.clone();

            let mut btn = div()
                .id(SharedString::from(format!(
                    "ip-plug-btn-{section_idx}-{nid}"
                )))
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(26.)))
                .items_center()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(border)
                .bg(bg)
                .px(px(9.))
                .when(*disabled, |d| d.opacity(0.45))
                .when(!*disabled, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                })
                .when_some(ic_opt.as_deref(), |d, ic| d.child(icon(ic, 12., fg)))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(label.clone()),
                );

            if !*disabled {
                btn = btn.on_click(cx.listener(move |this, _ev, _window, cx| {
                    let p = pid.clone();
                    let a = aid.clone();
                    this.state.update(cx, |st, cx| {
                        st.run_menu_action(
                            MenuAction::RunPluginAction {
                                plugin_id: p,
                                action_id: a,
                            },
                            cx,
                        );
                    });
                }));
            }
            btn.into_any_element()
        }
        PluginUiNode::KeyValue { key, value, mono } => {
            let mut val_el = div()
                .flex_1()
                .min_w_0()
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground);
            if *mono {
                val_el = val_el.font_family(theme.font_mono.clone());
            }
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(10.))
                .w_full()
                .py(px(2.))
                .child(
                    div()
                        .w(px(theme.fixed_height(96.)))
                        .flex_none()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(key.clone()),
                )
                .child(val_el.child(value.clone()))
                .into_any_element()
        }
        PluginUiNode::Toggle {
            label,
            checked,
            action_id,
            disabled,
        } => {
            let state_key = format!("tog:{plugin_id}:{section_idx}:{nid}:{action_id}");
            let effective_checked = read_ui_state(cx)
                .toggle_overrides
                .get(&state_key)
                .copied()
                .unwrap_or(*checked);
            let pid = plugin_id.to_owned();
            let aid = action_id.clone();
            let key_click = state_key.clone();
            let next_checked = !effective_checked;

            let mut sw = toggle_switch(
                SharedString::from(format!("ip-plug-tog-{section_idx}-{nid}")),
                effective_checked,
                theme,
            );
            if !*disabled {
                sw = sw.on_click(cx.listener(move |this, _ev, _window, cx| {
                    let k = key_click.clone();
                    mutate_ui_state(cx, |u| {
                        u.toggle_overrides.insert(k, next_checked);
                    });
                    let p = pid.clone();
                    let a = aid.clone();
                    this.state.update(cx, |st, cx| {
                        st.run_plugin_ui_action(&p, &a, json!({ "checked": next_checked }), cx);
                    });
                }));
            }
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .py(px(2.))
                .when(*disabled, |d| d.opacity(0.5))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(label.clone()),
                )
                .child(sw)
                .into_any_element()
        }
        PluginUiNode::Link {
            label,
            url,
            action_id,
            icon: ic_opt,
        } => {
            let url_click = url.clone();
            let aid_click = action_id.clone();
            let pid = plugin_id.to_owned();
            let fg = theme.primary;
            let hover_fg = theme.primary_deep;
            let lead_icon = ic_opt.as_deref().unwrap_or("external-link");

            div()
                .id(SharedString::from(format!(
                    "ip-plug-lnk-{section_idx}-{nid}"
                )))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .hover(move |s| s.text_color(hover_fg))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    if let Some(ref href) = url_click {
                        if !is_safe_http_url(href) {
                            this.state.update(cx, |st, cx| {
                                st.toast(
                                    "Blocked unsafe link",
                                    Some("Only web links (http or https) can be opened.".into()),
                                    ToastKind::Error,
                                    cx,
                                );
                            });
                            return;
                        }
                        match open_external_url_in_app(href, cx) {
                            Ok(()) => {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Opened link",
                                        Some(href.clone()),
                                        ToastKind::Info,
                                        cx,
                                    );
                                });
                            }
                            Err(err) => {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Could not open link",
                                        Some(err),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        }
                    } else if let Some(ref aid) = aid_click {
                        let p = pid.clone();
                        let a = aid.clone();
                        this.state.update(cx, |st, cx| {
                            st.run_menu_action(
                                MenuAction::RunPluginAction {
                                    plugin_id: p,
                                    action_id: a,
                                },
                                cx,
                            );
                        });
                    }
                }))
                .child(icon(lead_icon, 12., fg))
                .child(div().underline().child(label.clone()))
                .into_any_element()
        }
        PluginUiNode::Divider => div()
            .my(px(4.))
            .h(px(1.))
            .w_full()
            .bg(theme.border_soft)
            .into_any_element(),

        // -------------------------------------------------------------------
        // Advanced native widgets
        // -------------------------------------------------------------------
        PluginUiNode::Callout {
            tone,
            title,
            message,
            icon: ic_opt,
            children,
        } => {
            let (bg, border, fg) = resolve_badge_colors(*tone, theme);
            let lead_icon = ic_opt.as_deref().unwrap_or_else(|| callout_default_icon(*tone));
            let mut body = div().flex().flex_col().flex_1().min_w_0().gap(px(3.));

            if let Some(t) = title {
                body = body.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(t.clone()),
                );
            }
            if !message.trim().is_empty() {
                body = body.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .line_height(px(16.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(message.clone()),
                );
            }
            for child in children {
                body = body.child(render_ui_node(
                    child,
                    plugin_id,
                    section_idx,
                    id_counter,
                    theme,
                    cx,
                ));
            }

            div()
                .flex()
                .flex_row()
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(border)
                .bg(with_alpha(bg, 0.72))
                .overflow_hidden()
                .child(div().w(px(3.)).flex_none().bg(fg))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .flex_1()
                        .min_w_0()
                        .gap(px(8.))
                        .px(px(9.))
                        .py(px(7.))
                        .child(div().pt(px(1.)).child(icon(lead_icon, 13.5, fg)))
                        .child(body),
                )
                .into_any_element()
        }

        PluginUiNode::Progress { value, label, tone } => {
            let fill_color = match tone {
                BadgeTone::Neutral | BadgeTone::Info => theme.primary,
                BadgeTone::Success => theme.success_foreground,
                BadgeTone::Warning => theme.warning_foreground,
                BadgeTone::Error => theme.destructive,
            };
            let pct_label = match value {
                Some(v) => format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as u32),
                None => "In progress".into(),
            };

            let track = match value {
                Some(v) => div()
                    .w_full()
                    .h(px(6.))
                    .rounded_full()
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative(v.clamp(0.0, 1.0)))
                            .rounded_full()
                            .bg(fill_color),
                    ),
                None => div()
                    .w_full()
                    .h(px(6.))
                    .rounded_full()
                    .bg(theme.muted)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .h_full()
                            .w(relative(0.38))
                            .rounded_full()
                            .bg(with_alpha(fill_color, 0.55)),
                    ),
            };

            let mut wrap = div().flex().flex_col().w_full().gap(px(4.));
            wrap = wrap.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(label.clone().unwrap_or_else(|| "Progress".into())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11. * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(pct_label),
                    ),
            );
            wrap.child(track).into_any_element()
        }

        PluginUiNode::Select {
            label,
            options,
            selected,
            action_id,
            disabled,
        } => {
            let state_key = format!("sel:{plugin_id}:{section_idx}:{nid}:{action_id}");
            let active_val = read_ui_state(cx)
                .selected_choices
                .get(&state_key)
                .cloned()
                .or_else(|| selected.clone())
                .or_else(|| options.first().map(|o| o.value.clone()));

            let mut wrap = div().flex().flex_col().w_full().gap(px(5.));
            if let Some(lbl) = label {
                wrap = wrap.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(lbl.clone()),
                );
            }

            let mut pills = div().flex().flex_row().flex_wrap().gap(px(5.)).w_full();
            let hover_bg = theme.accent;

            for (oidx, opt) in options.iter().enumerate() {
                let is_selected = active_val.as_deref() == Some(opt.value.as_str());
                let opt_disabled = *disabled || opt.disabled;
                let (bg, border, fg) = if is_selected {
                    (theme.primary_tint, theme.primary_line, theme.primary_deep)
                } else {
                    (theme.background, theme.border, theme.foreground)
                };

                let mut pill = div()
                    .id(SharedString::from(format!(
                        "ip-plug-sel-{section_idx}-{nid}-{oidx}"
                    )))
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(24.)))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .px(px(9.))
                    .when(opt_disabled, |d| d.opacity(0.45))
                    .when(!opt_disabled && !is_selected, |d| {
                        d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                    })
                    .when(!opt_disabled && is_selected, |d| d.cursor_pointer())
                    .when_some(opt.icon.as_deref(), |d, ic| d.child(icon(ic, 11., fg)))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(opt.label.clone()),
                    );

                if !opt_disabled {
                    let pid = plugin_id.to_owned();
                    let aid = action_id.clone();
                    let chosen = opt.value.clone();
                    let skey = state_key.clone();
                    pill = pill.on_click(cx.listener(move |this, _ev, _window, cx| {
                        let k = skey.clone();
                        let v = chosen.clone();
                        mutate_ui_state(cx, |u| {
                            u.selected_choices.insert(k, v);
                        });
                        let p = pid.clone();
                        let a = aid.clone();
                        let payload = json!({ "value": chosen.clone() });
                        this.state.update(cx, |st, cx| {
                            st.run_plugin_ui_action(&p, &a, payload, cx);
                        });
                    }));
                }

                pills = pills.child(pill);
            }

            wrap.child(pills).into_any_element()
        }

        PluginUiNode::Tabs {
            tabs,
            selected,
            action_id,
        } => {
            if tabs.is_empty() {
                return div().into_any_element();
            }
            let state_key = format!("tabs:{plugin_id}:{section_idx}:{nid}");
            let active_key = read_ui_state(cx)
                .selected_tabs
                .get(&state_key)
                .cloned()
                .filter(|k| tabs.iter().any(|t| &t.key == k))
                .or_else(|| {
                    selected
                        .clone()
                        .filter(|k| tabs.iter().any(|t| &t.key == k))
                })
                .unwrap_or_else(|| tabs[0].key.clone());

            let mut strip = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(3.))
                .w_full()
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .p(px(3.));

            let hover_bg = with_alpha(theme.background, 0.7);
            for (tidx, tab) in tabs.iter().enumerate() {
                let is_active = tab.key == active_key;
                let fg = if is_active {
                    theme.foreground
                } else {
                    theme.muted_foreground
                };

                let mut btn = div()
                    .id(SharedString::from(format!(
                        "ip-plug-tab-{section_idx}-{nid}-{tidx}"
                    )))
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(24.)))
                    .items_center()
                    .gap(px(4.))
                    .rounded(px(theme.radius_sm))
                    .px(px(8.))
                    .when(is_active, |d| {
                        d.bg(theme.background)
                            .border_1()
                            .border_color(theme.border_soft)
                    })
                    .when(tab.disabled, |d| d.opacity(0.45))
                    .when(!tab.disabled && !is_active, |d| {
                        d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                    })
                    .when(!tab.disabled && is_active, |d| d.cursor_pointer())
                    .when_some(tab.icon.as_deref(), |d, ic| d.child(icon(ic, 11.5, fg)))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(tab.label.clone()),
                    )
                    .when_some(tab.badge, |d, count| {
                        d.child(
                            div()
                                .rounded_full()
                                .bg(theme.primary_soft)
                                .px(px(5.))
                                .py(px(0.5))
                                .text_size(px(9.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .child(count.to_string()),
                        )
                    });

                if !tab.disabled {
                    let skey = state_key.clone();
                    let tkey = tab.key.clone();
                    let pid = plugin_id.to_owned();
                    let aid = action_id.clone();
                    btn = btn.on_click(cx.listener(move |this, _ev, _window, cx| {
                        let k = skey.clone();
                        let v = tkey.clone();
                        mutate_ui_state(cx, |u| {
                            u.selected_tabs.insert(k, v);
                        });
                        if let Some(ref action) = aid {
                            let p = pid.clone();
                            let a = action.clone();
                            let payload = json!({ "tab": tkey.clone() });
                            this.state.update(cx, |st, cx| {
                                st.run_plugin_ui_action(&p, &a, payload, cx);
                            });
                        }
                    }));
                }

                strip = strip.child(btn);
            }

            let mut panel_wrap = div().flex().flex_col().w_full().gap(px(8.)).child(strip);
            if let Some(active_tab) = tabs.iter().find(|t| t.key == active_key) {
                if let Some(ref content) = active_tab.content {
                    panel_wrap = panel_wrap.child(
                        div()
                            .w_full()
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.card)
                            .p(px(8.))
                            .child(render_ui_node(
                                content,
                                plugin_id,
                                section_idx,
                                id_counter,
                                theme,
                                cx,
                            )),
                    );
                }
            }

            panel_wrap.into_any_element()
        }

        PluginUiNode::Table {
            columns,
            rows,
            striped,
            show_header,
            empty,
        } => {
            let mut table = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.card)
                .overflow_hidden();

            if *show_header && !columns.is_empty() {
                let mut head = div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .bg(theme.muted)
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .px(px(8.))
                    .py(px(5.))
                    .gap(px(8.));

                for col in columns {
                    let mut cell = div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(10.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis();
                    cell = match col.align {
                        TableAlign::Start => cell.justify_start(),
                        TableAlign::Center => cell.justify_center(),
                        TableAlign::End => cell.justify_end(),
                    };
                    head = head.child(cell.child(col.label.clone()));
                }
                table = table.child(head);
            }

            if rows.is_empty() {
                table = table.child(
                    div()
                        .w_full()
                        .px(px(10.))
                        .py(px(10.))
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(empty.clone().unwrap_or_else(|| "No rows".into())),
                );
            } else {
                let col_count = columns
                    .len()
                    .max(rows.iter().map(|r| r.cells.len()).max().unwrap_or(0));
                for (ridx, row) in rows.iter().enumerate() {
                    let mut row_el = div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .px(px(8.))
                        .py(px(5.))
                        .gap(px(8.))
                        .when(ridx > 0, |d| d.border_t_1().border_color(theme.border_soft))
                        .when(*striped && ridx % 2 == 1, |d| {
                            d.bg(with_alpha(theme.muted, 0.45))
                        });

                    for cidx in 0..col_count {
                        let align = columns
                            .get(cidx)
                            .map(|c| c.align)
                            .unwrap_or(TableAlign::Start);
                        let text = row.cells.get(cidx).cloned().unwrap_or_default();
                        let mut cell = div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis();
                        cell = match align {
                            TableAlign::Start => cell.justify_start(),
                            TableAlign::Center => cell.justify_center(),
                            TableAlign::End => cell.justify_end(),
                        };
                        row_el = row_el.child(cell.child(text));
                    }
                    table = table.child(row_el);
                }
            }

            table.into_any_element()
        }

        PluginUiNode::Code {
            source,
            language,
            copyable,
        } => {
            let hover_bg = with_alpha(theme.foreground, 0.08);
            let mut card = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .overflow_hidden();

            if language.is_some() || *copyable {
                let mut bar = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .w_full()
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .bg(with_alpha(theme.background, 0.6))
                    .px(px(8.))
                    .py(px(4.));

                bar = bar.child(
                    div()
                        .text_size(px(10. * theme.scale))
                        .font_family(theme.font_mono.clone())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(language.clone().unwrap_or_else(|| "Code".into())),
                );

                if *copyable {
                    let src_copy = source.clone();
                    bar = bar.child(
                        div()
                            .id(SharedString::from(format!(
                                "ip-plug-code-copy-{section_idx}-{nid}"
                            )))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(theme.radius_sm))
                            .px(px(6.))
                            .py(px(2.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(src_copy.clone()));
                                this.state.update(cx, |st, cx| {
                                    st.toast("Copied code to clipboard", None, ToastKind::Success, cx);
                                });
                            }))
                            .child(icon("copy", 10.5, theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child("Copy"),
                            ),
                    );
                }

                card = card.child(bar);
            }

            let mut body = div().flex().flex_col().w_full().px(px(9.)).py(px(7.)).gap(px(1.));
            for line in source.lines() {
                body = body.child(
                    div()
                        .w_full()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(11. * theme.scale))
                        .line_height(px(15.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            line.to_owned()
                        }),
                );
            }
            if source.is_empty() {
                body = body.child(
                    div()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(" "),
                );
            }

            card.child(body).into_any_element()
        }

        PluginUiNode::Canvas {
            width,
            height,
            title,
            background,
            commands,
        } => {
            let bg = background
                .as_deref()
                .map(|c| resolve_text_color(Some(c), theme, theme.card))
                .unwrap_or(theme.card);

            let mut wrap = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(bg)
                .p(px(8.))
                .gap(px(6.));

            if let Some(t) = title {
                wrap = wrap.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(t.clone()),
                );
            }

            // Separate bar-chart entries from positioned vector primitives
            let bars: Vec<(usize, &str, f32, Option<f32>, Option<&str>)> = commands
                .iter()
                .enumerate()
                .filter_map(|(i, cmd)| match cmd {
                    PluginCanvasCommand::Bar {
                        label,
                        value,
                        max,
                        color,
                    } => Some((i, label.as_str(), *value, *max, color.as_deref())),
                    _ => None,
                })
                .collect();

            if !bars.is_empty() {
                let global_max = bars
                    .iter()
                    .map(|(_, _, v, m, _)| m.unwrap_or(*v))
                    .fold(0.0f32, f32::max)
                    .max(1.0);
                let mut chart = div().flex().flex_col().w_full().gap(px(5.));
                for (bidx, (_, lbl, val, max_opt, col_opt)) in bars.iter().enumerate() {
                    let denom = max_opt.unwrap_or(global_max).max(1.0);
                    let frac = (*val / denom).clamp(0.0, 1.0);
                    let bar_color = canvas_accent_color(bidx, *col_opt, theme);
                    chart = chart.child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .w_full()
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .text_color(theme.foreground)
                                            .child((*lbl).to_owned()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5 * theme.scale))
                                            .font_family(theme.font_mono.clone())
                                            .text_color(theme.muted_foreground)
                                            .child(format_slider_number(*val)),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(7.))
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(frac))
                                            .rounded_full()
                                            .bg(bar_color),
                                    ),
                            ),
                    );
                }
                wrap = wrap.child(chart);
            }

            let has_primitives = commands
                .iter()
                .any(|c| !matches!(c, PluginCanvasCommand::Bar { .. }));
            if has_primitives {
                let mut surface = div()
                    .relative()
                    .w_full()
                    .max_w(px(*width))
                    .h(px(*height))
                    .rounded(px(theme.radius_sm))
                    .bg(with_alpha(theme.muted, 0.4))
                    .overflow_hidden();

                for (cidx, cmd) in commands.iter().enumerate() {
                    match cmd {
                        PluginCanvasCommand::Rect {
                            x,
                            y,
                            width: rw,
                            height: rh,
                            radius,
                            color,
                        } => {
                            let fill = canvas_accent_color(cidx, color.as_deref(), theme);
                            surface = surface.child(
                                div()
                                    .absolute()
                                    .left(px(*x))
                                    .top(px(*y))
                                    .w(px(*rw))
                                    .h(px(*rh))
                                    .rounded(px(*radius))
                                    .bg(fill),
                            );
                        }
                        PluginCanvasCommand::Circle { cx: px_x, cy: px_y, r, color } => {
                            let fill = canvas_accent_color(cidx, color.as_deref(), theme);
                            surface = surface.child(
                                div()
                                    .absolute()
                                    .left(px(*px_x - *r))
                                    .top(px(*px_y - *r))
                                    .w(px(*r * 2.0))
                                    .h(px(*r * 2.0))
                                    .rounded_full()
                                    .bg(fill),
                            );
                        }
                        PluginCanvasCommand::Line {
                            x1,
                            y1,
                            x2,
                            y2,
                            width: lw,
                            color,
                        } => {
                            let stroke = canvas_accent_color(cidx, color.as_deref(), theme);
                            let dx = *x2 - *x1;
                            let dy = *y2 - *y1;
                            if dy.abs() < 0.5 {
                                surface = surface.child(
                                    div()
                                        .absolute()
                                        .left(px(x1.min(*x2)))
                                        .top(px(*y1 - *lw * 0.5))
                                        .w(px(dx.abs().max(*lw)))
                                        .h(px(*lw))
                                        .bg(stroke),
                                );
                            } else if dx.abs() < 0.5 {
                                surface = surface.child(
                                    div()
                                        .absolute()
                                        .left(px(*x1 - *lw * 0.5))
                                        .top(px(y1.min(*y2)))
                                        .w(px(*lw))
                                        .h(px(dy.abs().max(*lw)))
                                        .bg(stroke),
                                );
                            } else {
                                let steps = (dx.hypot(dy) / (*lw).max(1.5)).ceil().clamp(2.0, 48.0)
                                    as usize;
                                for s in 0..=steps {
                                    let t = s as f32 / steps as f32;
                                    let sx = *x1 + dx * t;
                                    let sy = *y1 + dy * t;
                                    surface = surface.child(
                                        div()
                                            .absolute()
                                            .left(px(sx - *lw * 0.5))
                                            .top(px(sy - *lw * 0.5))
                                            .w(px(*lw))
                                            .h(px(*lw))
                                            .rounded_full()
                                            .bg(stroke),
                                    );
                                }
                            }
                        }
                        PluginCanvasCommand::Text {
                            x,
                            y,
                            text,
                            color,
                            size,
                        } => {
                            let fg =
                                resolve_text_color(color.as_deref(), theme, theme.foreground);
                            let sz = size.unwrap_or(10.5);
                            surface = surface.child(
                                div()
                                    .absolute()
                                    .left(px(*x))
                                    .top(px(*y))
                                    .text_size(px(sz * theme.scale))
                                    .text_color(fg)
                                    .whitespace_nowrap()
                                    .child(text.clone()),
                            );
                        }
                        PluginCanvasCommand::Bar { .. } => {}
                    }
                }
                wrap = wrap.child(surface);
            }

            wrap.into_any_element()
        }

        PluginUiNode::Embed {
            title,
            url,
            summary,
            component,
        } => {
            let safe_url = url.as_deref().filter(|u| is_safe_http_url(u)).map(str::to_owned);
            let source_label = url
                .clone()
                .or_else(|| component.as_deref().map(friendly_embed_component_title));
            let hover_bg = with_alpha(theme.primary, 0.9);

            let mut card = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.card)
                .p(px(10.))
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(icon(
                            if url.is_some() { "globe" } else { "layout-panel-left" },
                            14.,
                            theme.primary_deep,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(title.clone()),
                        ),
                );

            if let Some(src) = source_label {
                card = card.child(
                    div()
                        .w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(src),
                );
            }

            if let Some(desc) = summary {
                card = card.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(16. * theme.scale))
                        .text_color(theme.secondary_foreground)
                        .child(desc.clone()),
                );
            }

            if let Some(href) = safe_url {
                card = card.child(
                    div().flex().justify_end().pt(px(2.)).child(
                        div()
                            .id(SharedString::from(format!(
                                "ip-plug-embed-open-{section_idx}-{nid}"
                            )))
                            .flex()
                            .flex_none()
                            .h(px(theme.fixed_height(26.)))
                            .items_center()
                            .gap(px(5.))
                            .rounded(px(theme.radius_md))
                            .bg(theme.primary)
                            .px(px(10.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                match open_external_url_in_app(&href, cx) {
                                    Ok(()) => {
                                        this.state.update(cx, |st, cx| {
                                            st.toast(
                                                "Opened in tab",
                                                Some(href.clone()),
                                                ToastKind::Info,
                                                cx,
                                            );
                                        });
                                    }
                                    Err(err) => {
                                        this.state.update(cx, |st, cx| {
                                            st.toast(
                                                "Could not open page",
                                                Some(err),
                                                ToastKind::Error,
                                                cx,
                                            );
                                        });
                                    }
                                }
                            }))
                            .child(icon("external-link", 11.5, theme.primary_foreground))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.primary_foreground)
                                    .child("Open in Tab"),
                            ),
                    ),
                );
            }

            card.into_any_element()
        }

        PluginUiNode::Slider {
            label,
            value,
            min,
            max,
            step,
            show_value,
            action_id,
            disabled,
        } => {
            let state_key = format!("sld:{plugin_id}:{section_idx}:{nid}:{action_id}");
            let current = read_ui_state(cx)
                .slider_values
                .get(&state_key)
                .copied()
                .unwrap_or(*value)
                .clamp(*min, *max);
            let frac = if (*max - *min).abs() > f32::EPSILON {
                ((current - *min) / (*max - *min)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let hover_bg = theme.accent;

            let mut header = div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(label.clone().unwrap_or_else(|| "Value".into())),
                );
            if *show_value {
                header = header.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_family(theme.font_mono.clone())
                        .text_color(theme.muted_foreground)
                        .child(format_slider_number(current)),
                );
            }

            let dec_val = (current - *step).clamp(*min, *max);
            let inc_val = (current + *step).clamp(*min, *max);

            let mut dec_btn = div()
                .id(SharedString::from(format!(
                    "ip-plug-sld-dec-{section_idx}-{nid}"
                )))
                .flex()
                .flex_none()
                .size(px(theme.fixed_height(22.)))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .when(*disabled, |d| d.opacity(0.45))
                .when(!*disabled, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                })
                .child("−");

            let mut inc_btn = div()
                .id(SharedString::from(format!(
                    "ip-plug-sld-inc-{section_idx}-{nid}"
                )))
                .flex()
                .flex_none()
                .size(px(theme.fixed_height(22.)))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .when(*disabled, |d| d.opacity(0.45))
                .when(!*disabled, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                })
                .child("+");

            if !*disabled {
                let sk1 = state_key.clone();
                let pid1 = plugin_id.to_owned();
                let aid1 = action_id.clone();
                dec_btn = dec_btn.on_click(cx.listener(move |this, _ev, _window, cx| {
                    let k = sk1.clone();
                    mutate_ui_state(cx, |u| {
                        u.slider_values.insert(k, dec_val);
                    });
                    let p = pid1.clone();
                    let a = aid1.clone();
                    this.state.update(cx, |st, cx| {
                        st.run_plugin_ui_action(&p, &a, json!({ "value": dec_val }), cx);
                    });
                }));

                let sk2 = state_key;
                let pid2 = plugin_id.to_owned();
                let aid2 = action_id.clone();
                inc_btn = inc_btn.on_click(cx.listener(move |this, _ev, _window, cx| {
                    let k = sk2.clone();
                    mutate_ui_state(cx, |u| {
                        u.slider_values.insert(k, inc_val);
                    });
                    let p = pid2.clone();
                    let a = aid2.clone();
                    this.state.update(cx, |st, cx| {
                        st.run_plugin_ui_action(&p, &a, json!({ "value": inc_val }), cx);
                    });
                }));
            }

            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(5.))
                .child(header)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .child(dec_btn)
                        .child(
                            div()
                                .flex_1()
                                .h(px(6.))
                                .rounded_full()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(theme.primary),
                                ),
                        )
                        .child(inc_btn),
                )
                .into_any_element()
        }

        PluginUiNode::Accordion {
            title,
            summary,
            default_open,
            children,
        } => {
            let state_key = format!("acc:{plugin_id}:{section_idx}:{nid}:{title}");
            let is_open = read_ui_state(cx)
                .accordion_open
                .get(&state_key)
                .copied()
                .unwrap_or(*default_open);
            let next_open = !is_open;
            let chevron = if is_open {
                "chevron-down"
            } else {
                "chevron-right"
            };
            let hover_bg = with_alpha(theme.foreground, 0.04);
            let glass = theme.glass;

            let mut card = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.card)
                .overflow_hidden()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "ip-plug-acc-{section_idx}-{nid}"
                        )))
                        .relative()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .w_full()
                        .px(px(9.))
                        .py(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| {
                            s.bg(glass.accordion_pressed_fill(hover_bg))
                                .shadow(glass.accordion_pressed_shadows())
                        })
                        .on_click(cx.listener(move |_this, _ev, _window, cx| {
                            let k = state_key.clone();
                            mutate_ui_state(cx, |u| {
                                u.accordion_open.insert(k, next_open);
                            });
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .flex_1()
                                .min_w_0()
                                .child(icon(chevron, 12., theme.muted_foreground))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .child(title.clone()),
                                ),
                        )
                        .when_some(summary.as_ref(), |d, sum| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(sum.clone()),
                            )
                        }),
                );

            if is_open && !children.is_empty() {
                let mut body = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(6.))
                    .border_t_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(9.))
                    .py(px(8.));
                for child in children {
                    body = body.child(render_ui_node(
                        child,
                        plugin_id,
                        section_idx,
                        id_counter,
                        theme,
                        cx,
                    ));
                }
                card = card.child(body);
            }

            card.into_any_element()
        }

        PluginUiNode::EmptyState {
            icon: ic_opt,
            title,
            subtitle,
        } => {
            let ic_name = ic_opt.as_deref().unwrap_or("inbox");
            let mut box_el = div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .w_full()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(with_alpha(theme.muted, 0.55))
                .px(px(14.))
                .py(px(16.))
                .child(icon(ic_name, 20., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title.clone()),
                );
            if let Some(sub) = subtitle {
                box_el = box_el.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(sub.clone()),
                );
            }
            box_el.into_any_element()
        }

        PluginUiNode::Icon { name, size, color } => {
            let fg = resolve_text_color(color.as_deref(), theme, theme.muted_foreground);
            icon(name, *size, fg).into_any_element()
        }
    }
}

fn render_fallback_lines(
    lines: &[PluginTextLine],
    plugin_id: &str,
    theme: &ThemeTokens,
) -> Div {
    let mut col = div().flex().flex_col().w_full().gap(px(4.));

    if lines.is_empty() {
        col = col.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child("No output from plugin."),
        );
    } else {
        for line in lines {
            match line {
                PluginTextLine::Heading(text) => {
                    col = col.child(
                        div()
                            .pt(px(2.))
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(text.clone()),
                    );
                }
                PluginTextLine::KeyValue { key, value } => {
                    col = col.child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(10.))
                            .w_full()
                            .py(px(1.))
                            .child(
                                div()
                                    .w(px(theme.fixed_height(96.)))
                                    .flex_none()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(key.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(value.clone()),
                            ),
                    );
                }
                PluginTextLine::Bullet(text) => {
                    col = col.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .w_full()
                            .pl(px(4.))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("•"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12. * theme.scale))
                                    .line_height(px(17. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(text.clone()),
                            ),
                    );
                }
                PluginTextLine::Divider => {
                    col = col.child(div().my(px(3.)).h(px(1.)).w_full().bg(theme.border_soft));
                }
                PluginTextLine::Paragraph(text) => {
                    col = col.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .line_height(px(17. * theme.scale))
                            .text_color(theme.foreground)
                            .child(text.clone()),
                    );
                }
            }
        }
    }

    // Subtle plugin attribution badge at the bottom of plain-text sections
    col.child(
        div()
            .mt(px(4.))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(icon("puzzle", 10.5, theme.muted_foreground))
            .child(
                div()
                    .text_size(px(10. * theme.scale))
                    .font_family(theme.font_mono.clone())
                    .text_color(theme.muted_foreground)
                    .child(plugin_id.to_owned()),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_declarative_json_tree_with_all_node_kinds() {
        let json = r#"{
            "type": "stack",
            "direction": "column",
            "gap": 2,
            "children": [
                { "type": "text", "text": "Citation Metrics", "kind": "heading2", "bold": true },
                { "type": "badge", "label": "Peer Reviewed", "tone": "success", "icon": "circle-check" },
                { "type": "kv", "key": "Citations", "value": "142", "mono": true },
                { "type": "toggle", "label": "Auto-refresh", "checked": true, "actionId": "toggle-auto" },
                { "type": "divider" },
                {
                    "type": "stack",
                    "direction": "row",
                    "gap": 8,
                    "children": [
                        { "type": "button", "label": "Recount", "look": "primary", "on": { "press": "recount" } },
                        { "type": "link", "label": "Open on Crossref", "url": "https://doi.org/10.1038/test" }
                    ]
                }
            ]
        }"#;

        let parsed = parse_plugin_section_body(json);
        let PluginSectionContent::Tree(PluginUiNode::Stack {
            direction,
            gap,
            children,
            ..
        }) = parsed
        else {
            panic!("expected declarative Stack tree, got {parsed:?}");
        };
        assert_eq!(direction, StackDirection::Column);
        assert_eq!(gap, 8.0);
        assert_eq!(children.len(), 6);

        assert_eq!(
            children[0],
            PluginUiNode::Text {
                content: "Citation Metrics".into(),
                variant: TextVariant::Heading,
                bold: true,
                color: None,
            }
        );
        assert_eq!(
            children[1],
            PluginUiNode::Badge {
                label: "Peer Reviewed".into(),
                tone: BadgeTone::Success,
                icon: Some("circle-check".into()),
            }
        );
        assert_eq!(
            children[2],
            PluginUiNode::KeyValue {
                key: "Citations".into(),
                value: "142".into(),
                mono: true,
            }
        );
        assert_eq!(
            children[3],
            PluginUiNode::Toggle {
                label: "Auto-refresh".into(),
                checked: true,
                action_id: "toggle-auto".into(),
                disabled: false,
            }
        );
        assert_eq!(children[4], PluginUiNode::Divider);

        let PluginUiNode::Stack {
            direction: row_dir,
            children: row_kids,
            ..
        } = &children[5]
        else {
            panic!("expected nested row stack");
        };
        assert_eq!(*row_dir, StackDirection::Row);
        assert_eq!(
            row_kids[0],
            PluginUiNode::Button {
                label: "Recount".into(),
                action_id: "recount".into(),
                icon: None,
                look: PluginButtonLook::Primary,
                disabled: false,
            }
        );
        assert_eq!(
            row_kids[1],
            PluginUiNode::Link {
                label: "Open on Crossref".into(),
                url: Some("https://doi.org/10.1038/test".into()),
                action_id: None,
                icon: None,
            }
        );
    }

    #[test]
    fn parses_wit_schema_root_envelope_and_localized_strings() {
        let json = r#"{
            "rev": 3,
            "root": {
                "type": "box",
                "style": { "direction": "row", "gap": 2 },
                "children": [
                    { "type": "text", "kind": "caption", "text": { "id": "words.count", "fallback": "1,204 words" } },
                    { "type": "switch", "label": "Count numbers", "checked": true, "on": { "toggle": { "handler": "flip-nums" } } },
                    { "type": "separator" },
                    { "type": "link", "label": "Details", "target": { "url": "https://example.org" } }
                ]
            }
        }"#;

        let parsed = parse_plugin_section_body(json);
        let PluginSectionContent::Tree(PluginUiNode::Stack {
            direction,
            children,
            ..
        }) = parsed
        else {
            panic!("expected root box parsed as Stack");
        };
        assert_eq!(direction, StackDirection::Row);
        assert_eq!(children.len(), 4);
        assert_eq!(
            children[0],
            PluginUiNode::Text {
                content: "1,204 words".into(),
                variant: TextVariant::Muted,
                bold: false,
                color: None,
            }
        );
        assert_eq!(
            children[1],
            PluginUiNode::Toggle {
                label: "Count numbers".into(),
                checked: true,
                action_id: "flip-nums".into(),
                disabled: false,
            }
        );
        assert_eq!(children[2], PluginUiNode::Divider);
        assert_eq!(
            children[3],
            PluginUiNode::Link {
                label: "Details".into(),
                url: Some("https://example.org".into()),
                action_id: None,
                icon: None,
            }
        );
    }

    #[test]
    fn parses_plain_text_markdown_and_kv_fallback() {
        let body = "# Summary\nWord Count: 4,320\nStatus: Indexed\n---\n- First highlight\n* Second highlight\nhttps://example.org/paper\nPlain summary paragraph.";
        let parsed = parse_plugin_section_body(body);
        let PluginSectionContent::Lines(lines) = parsed else {
            panic!("expected fallback lines");
        };
        assert_eq!(
            lines,
            vec![
                PluginTextLine::Heading("Summary".into()),
                PluginTextLine::KeyValue {
                    key: "Word Count".into(),
                    value: "4,320".into(),
                },
                PluginTextLine::KeyValue {
                    key: "Status".into(),
                    value: "Indexed".into(),
                },
                PluginTextLine::Divider,
                PluginTextLine::Bullet("First highlight".into()),
                PluginTextLine::Bullet("Second highlight".into()),
                PluginTextLine::Paragraph("https://example.org/paper".into()),
                PluginTextLine::Paragraph("Plain summary paragraph.".into()),
            ]
        );
    }

    #[test]
    fn malformed_json_gracefully_falls_back_to_plain_lines() {
        let broken = "{ not valid json\nKey: Value";
        let parsed = parse_plugin_section_body(broken);
        let PluginSectionContent::Lines(lines) = parsed else {
            panic!("malformed JSON should fall back to lines");
        };
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], PluginTextLine::Paragraph("{ not valid json".into()));
        assert_eq!(
            lines[1],
            PluginTextLine::KeyValue {
                key: "Key".into(),
                value: "Value".into(),
            }
        );
    }

    #[test]
    fn parses_all_advanced_widgets_from_schema_envelope() {
        let json = r#"{
            "rev": 7,
            "root": {
                "type": "box",
                "style": { "direction": "column", "gap": 2 },
                "children": [
                    {
                        "type": "callout",
                        "tone": "warning",
                        "title": "Outdated Metadata",
                        "message": "Refresh from Crossref to update page numbers.",
                        "icon": "triangle-alert"
                    },
                    {
                        "type": "progress",
                        "value": 0.75,
                        "label": "Indexing citations"
                    },
                    {
                        "type": "progress",
                        "label": "Waiting for response"
                    },
                    {
                        "type": "select",
                        "label": "Format",
                        "value": "apa",
                        "on": { "change": "set-style" },
                        "options": [
                            { "value": "apa", "label": "APA 7" },
                            { "value": "chicago", "label": "Chicago" }
                        ]
                    },
                    {
                        "type": "tabs",
                        "selected": "citations",
                        "on": { "change": "switch-tab" },
                        "tabs": [
                            { "key": "overview", "label": "Overview" },
                            { "key": "citations", "label": "Citations", "badge": 12 }
                        ],
                        "children": [
                            { "type": "text", "text": "Overview panel" },
                            { "type": "text", "text": "Citations panel" }
                        ]
                    },
                    {
                        "type": "table",
                        "columns": [
                            { "key": "year", "label": "Year", "align": "end" },
                            { "key": "count", "label": "Count", "align": "end" }
                        ],
                        "rows": [
                            { "id": "r1", "cells": [{ "text": "2024" }, { "text": "18" }] },
                            { "id": "r2", "cells": [{ "text": "2025" }, { "text": "27" }] }
                        ]
                    },
                    {
                        "type": "code",
                        "language": "bibtex",
                        "source": "@article{ada2025,\n  title={Notes}\n}",
                        "copyButton": true
                    },
                    {
                        "type": "canvas",
                        "width": 240,
                        "height": 90,
                        "ops": [
                            { "op": "rect", "x": 8, "y": 10, "width": 40, "height": 50, "cornerRadius": 3, "style": { "fill": "primary" } },
                            { "op": "ellipse", "cx": 80, "cy": 35, "rx": 12, "ry": 12, "style": { "fill": "success" } },
                            { "op": "line", "x1": 10, "y1": 70, "x2": 200, "y2": 70, "style": { "stroke": { "color": "muted", "width": 2 } } },
                            { "op": "text", "x": 12, "y": 74, "text": "2025", "size": "xs" }
                        ]
                    },
                    {
                        "type": "web-view",
                        "title": "OpenAlex Record",
                        "source": { "url": "https://openalex.org/W12345" },
                        "summary": "Live citation graph and concepts."
                    },
                    {
                        "type": "checkbox",
                        "label": "Include preprints",
                        "checked": true,
                        "on": { "change": "toggle-preprints" }
                    },
                    {
                        "type": "slider",
                        "label": "Minimum score",
                        "value": 60,
                        "min": 0,
                        "max": 100,
                        "step": 5,
                        "on": { "change": "set-score" }
                    },
                    {
                        "type": "section",
                        "title": "Advanced Details",
                        "summary": "2 fields",
                        "open": true,
                        "children": [
                            { "type": "kv", "key": "Source", "value": "Crossref" }
                        ]
                    },
                    {
                        "type": "empty-state",
                        "icon": "search",
                        "title": "No related works yet",
                        "subtitle": "Run a lookup to populate citation links."
                    },
                    {
                        "type": "icon",
                        "icon": "sparkles",
                        "size": 16,
                        "color": "primary"
                    }
                ]
            }
        }"#;

        let PluginSectionContent::Tree(PluginUiNode::Stack { children, .. }) =
            parse_plugin_view_content(json)
        else {
            panic!("expected root Stack");
        };
        assert_eq!(children.len(), 14);

        assert!(matches!(
            &children[0],
            PluginUiNode::Callout {
                tone: BadgeTone::Warning,
                title: Some(t),
                message,
                icon: Some(ic),
                ..
            } if t == "Outdated Metadata" && message.contains("Crossref") && ic == "triangle-alert"
        ));

        assert!(matches!(
            &children[1],
            PluginUiNode::Progress {
                value: Some(v),
                label: Some(l),
                ..
            } if (*v - 0.75).abs() < 0.001 && l == "Indexing citations"
        ));
        assert!(matches!(
            &children[2],
            PluginUiNode::Progress {
                value: None,
                label: Some(l),
                ..
            } if l == "Waiting for response"
        ));

        assert!(matches!(
            &children[3],
            PluginUiNode::Select {
                label: Some(l),
                options,
                selected: Some(sel),
                action_id,
                ..
            } if l == "Format" && options.len() == 2 && sel == "apa" && action_id == "set-style"
        ));

        assert!(matches!(
            &children[4],
            PluginUiNode::Tabs {
                tabs,
                selected: Some(sel),
                action_id: Some(aid),
            } if tabs.len() == 2
                && sel == "citations"
                && aid == "switch-tab"
                && tabs[1].badge == Some(12)
                && tabs[1].content.is_some()
        ));

        assert!(matches!(
            &children[5],
            PluginUiNode::Table {
                columns,
                rows,
                ..
            } if columns.len() == 2
                && columns[0].align == TableAlign::End
                && rows.len() == 2
                && rows[1].cells == vec!["2025".to_string(), "27".to_string()]
        ));

        assert!(matches!(
            &children[6],
            PluginUiNode::Code {
                source,
                language: Some(lang),
                copyable: true,
            } if lang == "bibtex" && source.contains("@article{ada2025")
        ));

        assert!(matches!(
            &children[7],
            PluginUiNode::Canvas {
                width,
                height,
                commands,
                ..
            } if (*width - 240.0).abs() < 0.1
                && (*height - 90.0).abs() < 0.1
                && commands.len() == 4
        ));

        assert!(matches!(
            &children[8],
            PluginUiNode::Embed {
                title,
                url: Some(u),
                summary: Some(s),
                ..
            } if title == "OpenAlex Record"
                && u == "https://openalex.org/W12345"
                && s.contains("citation graph")
        ));

        assert!(matches!(
            &children[9],
            PluginUiNode::Toggle {
                label,
                checked: true,
                action_id,
                ..
            } if label == "Include preprints" && action_id == "toggle-preprints"
        ));

        assert!(matches!(
            &children[10],
            PluginUiNode::Slider {
                value,
                min,
                max,
                step,
                action_id,
                ..
            } if (*value - 60.0).abs() < 0.1
                && (*min - 0.0).abs() < 0.1
                && (*max - 100.0).abs() < 0.1
                && (*step - 5.0).abs() < 0.1
                && action_id == "set-score"
        ));

        assert!(matches!(
            &children[11],
            PluginUiNode::Accordion {
                title,
                summary: Some(s),
                default_open: true,
                children,
            } if title == "Advanced Details" && s == "2 fields" && children.len() == 1
        ));

        assert!(matches!(
            &children[12],
            PluginUiNode::EmptyState {
                icon: Some(ic),
                title,
                subtitle: Some(sub),
            } if ic == "search" && title == "No related works yet" && sub.contains("lookup")
        ));

        assert!(matches!(
            &children[13],
            PluginUiNode::Icon {
                name,
                size,
                color: Some(c),
            } if name == "sparkles" && (*size - 16.0).abs() < 0.1 && c == "primary"
        ));
    }

    #[test]
    fn parses_direct_shorthand_and_props_wrapped_advanced_nodes() {
        let canvas_json = r##"{
            "type": "canvas",
            "props": {
                "title": "Citations by Year",
                "bars": [
                    { "label": "2023", "value": 12, "max": 30 },
                    { "label": "2024", "value": 24, "max": 30 }
                ],
                "commands": [
                    { "kind": "dot", "x": 16, "y": 20, "r": 5, "color": "#2f6fdc" }
                ]
            }
        }"##;
        let PluginSectionContent::Tree(PluginUiNode::Canvas {
            title, commands, ..
        }) = parse_plugin_view_content(canvas_json)
        else {
            panic!("expected Canvas node");
        };
        assert_eq!(title.as_deref(), Some("Citations by Year"));
        assert_eq!(commands.len(), 3);
        assert!(matches!(commands[0], PluginCanvasCommand::Circle { .. }));
        assert!(matches!(commands[1], PluginCanvasCommand::Bar { .. }));

        let prog_json = r#"{ "type": "progress", "props": { "value": 45, "max": 90, "tone": "success" } }"#;
        let PluginSectionContent::Tree(PluginUiNode::Progress { value, tone, .. }) =
            parse_plugin_view_content(prog_json)
        else {
            panic!("expected Progress node");
        };
        assert!((value.unwrap() - 0.5).abs() < 0.001);
        assert_eq!(tone, BadgeTone::Success);

        let embed_json = r#"{ "type": "embed", "component": "citation-graph", "summary": "Embedded panel" }"#;
        let PluginSectionContent::Tree(PluginUiNode::Embed {
            title,
            component,
            summary,
            ..
        }) = parse_plugin_view_content(embed_json)
        else {
            panic!("expected Embed node");
        };
        assert_eq!(title, "Citation Graph");
        assert_eq!(component.as_deref(), Some("citation-graph"));
        assert_eq!(summary.as_deref(), Some("Embedded panel"));

        let acc_json = r#"{ "type": "disclosure", "label": "More info", "body": "Extra details here." }"#;
        let PluginSectionContent::Tree(PluginUiNode::Accordion {
            title,
            default_open,
            children,
            ..
        }) = parse_plugin_view_content(acc_json)
        else {
            panic!("expected Accordion node");
        };
        assert_eq!(title, "More info");
        assert!(!default_open);
        assert_eq!(children.len(), 1);

        let tabs_inline = r#"{
            "type": "tabs",
            "tabs": [
                { "id": "a", "title": "First", "body": "Alpha" },
                { "id": "b", "title": "Second", "body": "Beta" }
            ],
            "active": "b"
        }"#;
        let PluginSectionContent::Tree(PluginUiNode::Tabs {
            tabs, selected, ..
        }) = parse_plugin_view_content(tabs_inline)
        else {
            panic!("expected inline Tabs node");
        };
        assert_eq!(selected.as_deref(), Some("b"));
        assert_eq!(tabs.len(), 2);
        assert!(tabs[0].content.is_some());
        assert!(tabs[1].content.is_some());
    }

    #[test]
    fn safe_http_url_filter_accepts_only_clean_http_and_https() {
        assert!(is_safe_http_url("https://openalex.org/works/W123"));
        assert!(is_safe_http_url("http://example.org/docs"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("file:///etc/passwd"));
        assert!(!is_safe_http_url("https://example.org/has space"));
        assert!(!is_safe_http_url("https://"));
    }
}
