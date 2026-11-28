use gpui::{AnyElement, Context, Div, FontWeight, Hsla, SharedString, div, prelude::*, px};
use serde_json::Value;
use zn_ui_state::{MenuAction, PluginSectionDef, ToastKind};
use zn_ui_theme::{ThemeTokens, icon, parse_hex_color, toggle_switch, with_alpha};

use crate::ItemPaneView;
use crate::util::open_external_url;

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
/// (when starting with `{` and matching `zinc:plugin@0.1.0` JSON) or structured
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

fn parse_tree_or_node(val: &Value) -> Option<PluginUiNode> {
    let obj = val.as_object()?;
    if let Some(root) = obj.get("root") {
        return parse_ui_node(root);
    }
    parse_ui_node(val)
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
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned()),
        _ => None,
    }
}

fn extract_event_handler(obj: &serde_json::Map<String, Value>, event_names: &[&str]) -> Option<String> {
    for key in ["actionId", "action_id", "action", "handler"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            return Some(s.trim().to_owned());
        }
    }
    if let Some(on_map) = obj.get("on").and_then(Value::as_object) {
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
    for key in ["id", "key"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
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

fn parse_direction(obj: &serde_json::Map<String, Value>, default_dir: StackDirection) -> StackDirection {
    let raw = obj
        .get("direction")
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

pub fn parse_ui_node(val: &Value) -> Option<PluginUiNode> {
    let obj = val.as_object()?;
    if obj.get("hidden").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let ty = obj.get("type")?.as_str()?.trim().to_ascii_lowercase();

    match ty.as_str() {
        "stack" | "box" | "row" | "column" | "vstack" | "hstack" | "card" | "group" | "toolbar"
        | "form" => {
            let default_dir = match ty.as_str() {
                "row" | "hstack" | "toolbar" => StackDirection::Row,
                _ => StackDirection::Column,
            };
            let direction = parse_direction(obj, default_dir);
            let gap = obj
                .get("gap")
                .or_else(|| obj.get("style").and_then(|s| s.get("gap")))
                .and_then(parse_space_px)
                .unwrap_or(6.0);
            let wrap = obj
                .get("wrap")
                .and_then(Value::as_bool)
                .or_else(|| {
                    obj.get("style")
                        .and_then(|s| s.get("wrap"))
                        .and_then(Value::as_bool)
                })
                .unwrap_or(direction == StackDirection::Row);
            let mut children = Vec::new();
            if let Some(caption) = obj.get("caption").and_then(extract_text_value) {
                if !caption.trim().is_empty() {
                    children.push(PluginUiNode::Text {
                        content: caption,
                        variant: TextVariant::Label,
                        bold: true,
                        color: None,
                    });
                }
            }
            if let Some(arr) = obj.get("children").and_then(Value::as_array) {
                for child in arr {
                    if let Some(parsed) = parse_ui_node(child) {
                        children.push(parsed);
                    }
                }
            }
            Some(PluginUiNode::Stack {
                direction,
                gap,
                wrap,
                children,
            })
        }
        "text" => {
            let content = obj
                .get("text")
                .or_else(|| obj.get("content"))
                .or_else(|| obj.get("value"))
                .and_then(extract_text_value)
                .or_else(|| {
                    obj.get("runs").and_then(Value::as_array).map(|runs| {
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

            let kind_str = obj
                .get("kind")
                .or_else(|| obj.get("variant"))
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
                    if obj.get("mono").and_then(Value::as_bool) == Some(true) {
                        TextVariant::Mono
                    } else if obj.get("muted").and_then(Value::as_bool) == Some(true) {
                        TextVariant::Muted
                    } else {
                        TextVariant::Body
                    }
                }
            };
            let bold = obj.get("bold").and_then(Value::as_bool).unwrap_or(false)
                || obj
                    .get("style")
                    .and_then(|s| s.get("fontWeight"))
                    .and_then(Value::as_str)
                    .is_some_and(|w| matches!(w, "semibold" | "bold"));
            let color = obj
                .get("color")
                .and_then(Value::as_str)
                .or_else(|| {
                    obj.get("style")
                        .and_then(|s| s.get("foreground"))
                        .and_then(Value::as_str)
                })
                .map(str::to_owned);

            Some(PluginUiNode::Text {
                content,
                variant,
                bold,
                color,
            })
        }
        "badge" => {
            let label = obj
                .get("label")
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("value"))
                .and_then(extract_text_value)?;
            let tone = parse_tone(
                obj.get("tone")
                    .or_else(|| obj.get("variant"))
                    .and_then(Value::as_str),
            );
            let icon_name = obj.get("icon").and_then(extract_icon_name);
            Some(PluginUiNode::Badge {
                label,
                tone,
                icon: icon_name,
            })
        }
        "button" => {
            let label = obj
                .get("label")
                .or_else(|| obj.get("text"))
                .and_then(extract_text_value)
                .unwrap_or_else(|| "Run".into());
            let action_id = extract_event_handler(obj, &["press", "click", "activate"])
                .unwrap_or_else(|| slugify_action(&label));
            let icon_name = obj.get("icon").and_then(extract_icon_name);
            let look = match obj
                .get("look")
                .or_else(|| obj.get("variant"))
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_lowercase())
                .as_deref()
            {
                Some("primary") => PluginButtonLook::Primary,
                Some("ghost" | "link") => PluginButtonLook::Ghost,
                Some("destructive" | "danger") => PluginButtonLook::Destructive,
                _ => PluginButtonLook::Standard,
            };
            let disabled = obj.get("disabled").and_then(Value::as_bool).unwrap_or(false);
            Some(PluginUiNode::Button {
                label,
                action_id,
                icon: icon_name,
                look,
                disabled,
            })
        }
        "kv" | "key-value" | "keyvalue" | "stat" => {
            let key = obj
                .get("key")
                .or_else(|| obj.get("label"))
                .and_then(extract_text_value)?;
            let value = obj
                .get("value")
                .or_else(|| obj.get("text"))
                .and_then(extract_text_value)
                .unwrap_or_else(|| "—".into());
            let mono = obj.get("mono").and_then(Value::as_bool).unwrap_or(false);
            Some(PluginUiNode::KeyValue { key, value, mono })
        }
        "toggle" | "switch" | "checkbox" => {
            let label = obj
                .get("label")
                .or_else(|| obj.get("text"))
                .and_then(extract_text_value)
                .unwrap_or_else(|| "Option".into());
            let checked = obj
                .get("checked")
                .or_else(|| obj.get("on"))
                .or_else(|| obj.get("value"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let action_id = extract_event_handler(obj, &["toggle", "change", "press"])
                .unwrap_or_else(|| format!("toggle:{}", slugify_action(&label)));
            let disabled = obj.get("disabled").and_then(Value::as_bool).unwrap_or(false);
            Some(PluginUiNode::Toggle {
                label,
                checked,
                action_id,
                disabled,
            })
        }
        "link" => {
            let url = obj
                .get("url")
                .or_else(|| obj.get("href"))
                .and_then(Value::as_str)
                .or_else(|| {
                    obj.get("target")
                        .and_then(Value::as_object)
                        .and_then(|t| t.get("url"))
                        .and_then(Value::as_str)
                })
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned());
            let action_id = obj
                .get("target")
                .and_then(Value::as_object)
                .and_then(|t| t.get("handler"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned())
                .or_else(|| extract_event_handler(obj, &["press", "activate"]));
            let label = obj
                .get("label")
                .or_else(|| obj.get("text"))
                .and_then(extract_text_value)
                .or_else(|| url.clone())
                .unwrap_or_else(|| "Open link".into());
            let icon_name = obj.get("icon").and_then(extract_icon_name);
            Some(PluginUiNode::Link {
                label,
                url,
                action_id,
                icon: icon_name,
            })
        }
        "divider" | "separator" | "hr" => Some(PluginUiNode::Divider),
        "callout" => {
            let title = obj.get("title").and_then(extract_text_value);
            let msg = obj
                .get("message")
                .or_else(|| obj.get("text"))
                .and_then(extract_text_value)
                .unwrap_or_default();
            let tone = parse_tone(obj.get("tone").and_then(Value::as_str));
            let mut kids = Vec::new();
            if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                kids.push(PluginUiNode::Badge {
                    label: t,
                    tone,
                    icon: None,
                });
            }
            if !msg.trim().is_empty() {
                kids.push(PluginUiNode::Text {
                    content: msg,
                    variant: TextVariant::Body,
                    bold: false,
                    color: None,
                });
            }
            Some(PluginUiNode::Stack {
                direction: StackDirection::Column,
                gap: 4.0,
                wrap: false,
                children: kids,
            })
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

    let parsed = parse_plugin_section_body(&section.body);
    let is_declarative = matches!(parsed, PluginSectionContent::Tree(_));

    let mut card = div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(8.))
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
                        .child(if is_declarative {
                            format!("{plugin_display} · UI")
                        } else {
                            plugin_display
                        }),
                ),
        );

    if !collapsed {
        let mut id_counter = 0usize;
        let body_content: AnyElement = match parsed {
            PluginSectionContent::Tree(ref node) => render_ui_node(
                node,
                &section.plugin_id,
                section_idx,
                &mut id_counter,
                theme,
                cx,
            ),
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

fn resolve_text_color(color: Option<&str>, theme: &ThemeTokens, fallback: Hsla) -> Hsla {
    let Some(raw) = color else {
        return fallback;
    };
    let s = raw.trim();
    if s.starts_with('#') {
        return parse_hex_color(s).unwrap_or(fallback);
    }
    match s.to_ascii_lowercase().as_str() {
        "primary" => theme.primary,
        "primary-deep" => theme.primary_deep,
        "muted" | "muted-foreground" => theme.muted_foreground,
        "foreground" => theme.foreground,
        "success" | "success-foreground" => theme.success_foreground,
        "warning" | "warning-foreground" => theme.warning_foreground,
        "destructive" | "error" | "error-foreground" => theme.destructive,
        _ => fallback,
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
            let weight = if *bold { FontWeight::SEMIBOLD } else { default_weight };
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
                .h(px(26.))
                .items_center()
                .gap(px(5.))
                .rounded(px(6.))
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
                        .w(px(96.))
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
            let pid = plugin_id.to_owned();
            let aid = action_id.clone();
            let mut sw = toggle_switch(
                SharedString::from(format!("ip-plug-tog-{section_idx}-{nid}")),
                *checked,
                theme,
            );
            if !*disabled {
                sw = sw.on_click(cx.listener(move |this, _ev, _window, cx| {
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
                        match open_external_url(href) {
                            Ok(()) => {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Opened plugin link",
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
                                    .w(px(96.))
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
}
