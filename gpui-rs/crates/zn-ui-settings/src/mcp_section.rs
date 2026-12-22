//! Settings > Integrations > AI Tools (MCP Server).
//!
//! Explains Zinc's built-in Model Context Protocol (MCP) server (Streamable HTTP + stdio),
//! shows live status and copyable connection details, and provides tailored setup instructions
//! and safe config installers for Claude Desktop, Claude Code, ChatGPT, Codex, Antigravity,
//! and Pi.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use gpui::prelude::FluentBuilder;
use gpui::{
    ClipboardItem, Context, Div, Entity, FontWeight, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use serde_json::json;
use zn_ui_state::{AppState, ToastKind};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, divider, icon};

use crate::controls::{BadgeTone, filter_chip, setting_row_block, status_badge};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// Supported AI clients in the Settings > Integrations > AI Tools (MCP Server) selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum McpClient {
    #[default]
    ClaudeDesktop,
    ClaudeCode,
    ChatGpt,
    Codex,
    Antigravity,
    Pi,
}

impl McpClient {
    pub(crate) const ALL: &'static [McpClient] = &[
        Self::ClaudeDesktop,
        Self::ClaudeCode,
        Self::ChatGpt,
        Self::Codex,
        Self::Antigravity,
        Self::Pi,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "claude-desktop",
            Self::ClaudeCode => "claude-code",
            Self::ChatGpt => "chatgpt",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "Claude Desktop",
            Self::ClaudeCode => "Claude Code",
            Self::ChatGpt => "ChatGPT",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Pi => "Pi",
        }
    }

    pub(crate) fn transport_badge(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "Local command (stdio)",
            Self::ClaudeCode => "HTTP or stdio",
            Self::ChatGpt => "HTTP URL",
            Self::Codex => "HTTP or stdio",
            Self::Antigravity => "HTTP or stdio",
            Self::Pi => "stdio or HTTP",
        }
    }

    pub(crate) fn supports_json_install(self) -> bool {
        matches!(self, Self::ClaudeDesktop | Self::Antigravity | Self::Pi)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn install_button_label(self) -> Option<&'static str> {
        match self {
            Self::ClaudeDesktop => Some("Install to Claude Desktop"),
            Self::Antigravity => Some("Install to Antigravity"),
            Self::Pi => Some("Install to Pi"),
            Self::ClaudeCode | Self::ChatGpt | Self::Codex => None,
        }
    }
}

/// Complete setup instructions and copyable snippets for one AI client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientSetupSpec {
    pub summary: &'static str,
    pub steps: Vec<String>,
    pub command_label: Option<&'static str>,
    pub command: Option<String>,
    pub alt_command_label: Option<&'static str>,
    pub alt_command: Option<String>,
    pub config_path_display: Option<String>,
    pub config_label: Option<&'static str>,
    pub config_snippet: Option<String>,
    pub copy_config_label: &'static str,
    pub note: Option<&'static str>,
}

/// Local Streamable HTTP MCP endpoint served while Zinc is running (respects `ZN_PORT`).
pub(crate) fn mcp_http_url() -> String {
    format!("http://127.0.0.1:{}/mcp", zn_engine_ctl::configured_api_port())
}

/// Resolve the current Zinc desktop executable path for `--mcp-stdio`, falling back to `"zinc-gpui"`.
pub(crate) fn resolved_exe_path() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "zinc-gpui".to_owned())
    }
    #[cfg(target_arch = "wasm32")]
    {
        "zinc-gpui".to_owned()
    }
}

/// Format `<exe> --mcp-stdio`, quoting the executable path when it contains spaces.
pub(crate) fn format_stdio_command(exe_path: &str) -> String {
    if exe_path.contains(' ') {
        format!("\"{}\" --mcp-stdio", escape_double_quoted(exe_path))
    } else {
        format!("{exe_path} --mcp-stdio")
    }
}

fn escape_double_quoted(raw: &str) -> String {
    raw.replace('"', "\\\"")
}

fn toml_escape_basic_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn claude_desktop_display_path() -> &'static str {
    if cfg!(target_os = "windows") {
        "%APPDATA%\\Claude\\claude_desktop_config.json"
    } else if cfg!(target_os = "macos") {
        "~/Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        "~/.config/Claude/claude_desktop_config.json"
    }
}

fn codex_display_path() -> &'static str {
    if cfg!(target_os = "windows") {
        "%USERPROFILE%\\.codex\\config.toml"
    } else {
        "~/.codex/config.toml"
    }
}

fn antigravity_display_path() -> &'static str {
    if cfg!(target_os = "windows") {
        "%USERPROFILE%\\.gemini\\antigravity\\mcp_config.json"
    } else {
        "~/.gemini/antigravity/mcp_config.json"
    }
}

fn pi_display_path() -> &'static str {
    if cfg!(target_os = "windows") {
        "%USERPROFILE%\\.pi\\agent\\mcp.json"
    } else {
        "~/.pi/agent/mcp.json"
    }
}

fn pretty_json(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Build the setup instructions, commands, and config snippets for `client`.
pub(crate) fn client_setup_spec(
    client: McpClient,
    mcp_url: &str,
    exe_path: &str,
) -> ClientSetupSpec {
    match client {
        McpClient::ClaudeDesktop => {
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }));
            ClientSetupSpec {
                summary: "Connects over local stdio so Claude Desktop can search your library and read PDFs even when Zinc is closed.",
                steps: vec![
                    "Use Install to Claude Desktop below, or paste the JSON entry into claude_desktop_config.json.".to_owned(),
                    "Quit and reopen Claude Desktop so it loads Zinc's MCP tools.".to_owned(),
                ],
                command_label: None,
                command: None,
                alt_command_label: None,
                alt_command: None,
                config_path_display: Some(claude_desktop_display_path().to_owned()),
                config_label: Some("Configuration (claude_desktop_config.json)"),
                config_snippet: Some(snippet),
                copy_config_label: "Copy config",
                note: Some("Installing merges only the \"zinc\" server entry and leaves your other MCP servers untouched."),
            }
        }
        McpClient::ClaudeCode => {
            let http_cmd = format!("claude mcp add --transport http zinc {mcp_url}");
            let stdio_cmd = format!(
                "claude mcp add zinc -- \"{}\" --mcp-stdio",
                escape_double_quoted(exe_path)
            );
            let mcp_json = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "type": "http",
                        "url": mcp_url
                    }
                }
            }));
            ClientSetupSpec {
                summary: "Register Zinc's local MCP server from the terminal or add it to a project's .mcp.json file.",
                steps: vec![
                    "Run the HTTP command (while Zinc is open) or the stdio command (works when Zinc is closed).".to_owned(),
                    "Inside Claude Code, run /mcp to confirm Zinc is connected.".to_owned(),
                ],
                command_label: Some("Local HTTP command (while Zinc is open)"),
                command: Some(http_cmd),
                alt_command_label: Some("Local stdio command (works when Zinc is closed)"),
                alt_command: Some(stdio_cmd),
                config_path_display: Some(".mcp.json (optional project config)".to_owned()),
                config_label: Some("Project config (.mcp.json)"),
                config_snippet: Some(mcp_json),
                copy_config_label: "Copy .mcp.json",
                note: None,
            }
        }
        McpClient::ChatGpt => ClientSetupSpec {
            summary: "Add Zinc as a custom MCP server in ChatGPT using the local HTTP endpoint.",
            steps: vec![
                "Keep Zinc open so the local MCP HTTP server is running.".to_owned(),
                "In ChatGPT, open Settings → Apps & Connectors (or Connectors) → Add MCP server.".to_owned(),
                "Paste the MCP server URL below and name the connection Zinc.".to_owned(),
            ],
            command_label: None,
            command: None,
            alt_command_label: None,
            alt_command: None,
            config_path_display: None,
            config_label: Some("MCP Server URL"),
            config_snippet: Some(mcp_url.to_owned()),
            copy_config_label: "Copy MCP URL",
            note: Some(
                "The local 127.0.0.1 URL works with ChatGPT desktop and local MCP clients. For ChatGPT on the web, expose this local server through a secure HTTPS tunnel first.",
            ),
        },
        McpClient::Codex => {
            let cli_cmd = format!("codex mcp add zinc --url {mcp_url}");
            let escaped_exe = toml_escape_basic_string(exe_path);
            let toml_snippet = format!(
                "[mcp_servers.zinc]\nurl = \"{mcp_url}\"\n\n# Or run offline over stdio when Zinc is closed:\n# [mcp_servers.zinc]\n# command = \"{escaped_exe}\"\n# args = [\"--mcp-stdio\"]"
            );
            ClientSetupSpec {
                summary: "Add Zinc using the Codex CLI or by placing a [mcp_servers.zinc] section in config.toml.",
                steps: vec![
                    "Run the Codex CLI command below, or paste the TOML block into your Codex config.toml.".to_owned(),
                    "Start a new Codex session to use Zinc's library search, annotations, and citation tools.".to_owned(),
                ],
                command_label: Some("Codex CLI command"),
                command: Some(cli_cmd),
                alt_command_label: None,
                alt_command: None,
                config_path_display: Some(codex_display_path().to_owned()),
                config_label: Some("Configuration (config.toml)"),
                config_snippet: Some(toml_snippet),
                copy_config_label: "Copy config",
                note: Some("Use the HTTP URL while Zinc is open, or switch to the commented stdio fields to query your library while Zinc is closed."),
            }
        }
        McpClient::Antigravity => {
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "serverUrl": mcp_url
                    }
                }
            }));
            ClientSetupSpec {
                summary: "Connect Antigravity to Zinc's local MCP server in mcp_config.json.",
                steps: vec![
                    "Use Install to Antigravity below, or paste the JSON entry into mcp_config.json.".to_owned(),
                    "Reload Antigravity's MCP servers so Zinc's tools appear.".to_owned(),
                ],
                command_label: None,
                command: None,
                alt_command_label: Some("Offline stdio command alternative"),
                alt_command: Some(format_stdio_command(exe_path)),
                config_path_display: Some(antigravity_display_path().to_owned()),
                config_label: Some("Configuration (mcp_config.json)"),
                config_snippet: Some(snippet),
                copy_config_label: "Copy config",
                note: Some("Installing merges only the \"zinc\" entry into mcp_config.json and preserves your other MCP servers. You can also use \"command\" + \"args\": [\"--mcp-stdio\"] for offline access."),
            }
        }
        McpClient::Pi => {
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }));
            ClientSetupSpec {
                summary: "Add Zinc to Pi's MCP configuration using the local stdio command or HTTP server URL.",
                steps: vec![
                    "Use Install to Pi below, or add the JSON entry to ~/.pi/agent/mcp.json.".to_owned(),
                    "Restart Pi (or reload MCP servers) to enable Zinc's library and citation tools.".to_owned(),
                ],
                command_label: None,
                command: None,
                alt_command_label: Some("Local HTTP endpoint alternative (while Zinc is open)"),
                alt_command: Some(mcp_url.to_owned()),
                config_path_display: Some(pi_display_path().to_owned()),
                config_label: Some("Configuration (mcp.json)"),
                config_snippet: Some(snippet),
                copy_config_label: "Copy config",
                note: Some("Installing merges only the \"zinc\" entry into ~/.pi/agent/mcp.json and preserves your existing servers."),
            }
        }
    }
}

/// Merge or update `mcpServers.<server_name>` inside an existing JSON config string without
/// clobbering sibling servers or unrelated top-level keys.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn merge_mcp_server_json(
    existing_raw: &str,
    server_name: &str,
    server_entry: serde_json::Value,
) -> Result<String, String> {
    let mut root = if existing_raw.trim().is_empty() {
        serde_json::Map::new()
    } else {
        let parsed: serde_json::Value = serde_json::from_str(existing_raw)
            .map_err(|e| format!("Existing config file is not valid JSON: {e}"))?;
        match parsed {
            serde_json::Value::Object(map) => map,
            _ => {
                return Err(
                    "Existing config file must contain a JSON object at the top level.".to_owned(),
                );
            }
        }
    };

    let servers_val = root
        .entry("mcpServers".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(servers_map) = servers_val.as_object_mut() else {
        return Err("Existing \"mcpServers\" field is not a JSON object.".to_owned());
    };
    servers_map.insert(server_name.to_owned(), server_entry);

    let mut formatted = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|e| format!("Failed to format config JSON: {e}"))?;
    formatted.push('\n');
    Ok(formatted)
}

#[cfg(not(target_arch = "wasm32"))]
fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

#[cfg(not(target_arch = "wasm32"))]
fn user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        env_non_empty("USERPROFILE")
            .or_else(|| env_non_empty("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        env_non_empty("HOME").map(PathBuf::from)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn client_json_config_path(client: McpClient) -> Option<PathBuf> {
    match client {
        McpClient::ClaudeDesktop => {
            #[cfg(target_os = "windows")]
            {
                if let Some(appdata) = env_non_empty("APPDATA") {
                    return Some(
                        PathBuf::from(appdata)
                            .join("Claude")
                            .join("claude_desktop_config.json"),
                    );
                }
                user_home_dir().map(|h| {
                    h.join("AppData")
                        .join("Roaming")
                        .join("Claude")
                        .join("claude_desktop_config.json")
                })
            }
            #[cfg(target_os = "macos")]
            {
                user_home_dir().map(|h| {
                    h.join("Library")
                        .join("Application Support")
                        .join("Claude")
                        .join("claude_desktop_config.json")
                })
            }
            #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
            {
                if let Some(xdg) = env_non_empty("XDG_CONFIG_HOME") {
                    return Some(
                        PathBuf::from(xdg)
                            .join("Claude")
                            .join("claude_desktop_config.json"),
                    );
                }
                user_home_dir().map(|h| {
                    h.join(".config")
                        .join("Claude")
                        .join("claude_desktop_config.json")
                })
            }
        }
        McpClient::Antigravity => user_home_dir().map(|h| {
            h.join(".gemini")
                .join("antigravity")
                .join("mcp_config.json")
        }),
        McpClient::Pi => user_home_dir().map(|h| h.join(".pi").join("agent").join("mcp.json")),
        McpClient::ClaudeCode | McpClient::ChatGpt | McpClient::Codex => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn client_json_server_entry(
    client: McpClient,
    mcp_url: &str,
    exe_path: &str,
) -> Option<serde_json::Value> {
    match client {
        McpClient::ClaudeDesktop | McpClient::Pi => Some(json!({
            "command": exe_path,
            "args": ["--mcp-stdio"]
        })),
        McpClient::Antigravity => Some(json!({
            "serverUrl": mcp_url
        })),
        McpClient::ClaudeCode | McpClient::ChatGpt | McpClient::Codex => None,
    }
}

/// Safely read, merge `mcpServers.<server_name>`, create parent folders if missing, and write.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install_mcp_json_to_path(
    path: &Path,
    server_name: &str,
    server_entry: serde_json::Value,
) -> Result<(), String> {
    let existing = if path.exists() {
        std::fs::read_to_string(path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?
    } else {
        String::new()
    };
    let merged = merge_mcp_server_json(&existing, server_name, server_entry)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create folder {}: {e}", parent.display()))?;
    }
    std::fs::write(path, merged)
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn install_client_config(
    client: McpClient,
    mcp_url: &str,
    exe_path: &str,
) -> Result<PathBuf, String> {
    let path = client_json_config_path(client)
        .ok_or_else(|| format!("Could not locate the config folder for {}.", client.label()))?;
    let entry = client_json_server_entry(client, mcp_url, exe_path)
        .ok_or_else(|| format!("{} does not support automatic JSON installation.", client.label()))?;
    install_mcp_json_to_path(&path, "zinc", entry)?;
    Ok(path)
}

fn render_code_block(text: &str, theme: &ThemeTokens) -> Div {
    let mut box_el = div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .w_full()
        .min_w_0()
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.muted)
        .px(px(10.))
        .py(px(8.))
        .overflow_hidden();

    for line in text.lines() {
        let content = if line.is_empty() {
            " ".to_owned()
        } else {
            line.to_owned()
        };
        box_el = box_el.child(
            div()
                .w_full()
                .min_w_0()
                .font_family(theme.font_mono.clone())
                .text_size(px(11.5 * theme.scale))
                .line_height(px(16. * theme.scale))
                .text_color(theme.foreground)
                .child(content),
        );
    }

    box_el
}

struct EndpointRowSpec {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    value: String,
    button_label: &'static str,
    toast_title: &'static str,
}

fn render_endpoint_row(
    spec: EndpointRowSpec,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let copy_val = spec.value.clone();
    let toast_title = spec.toast_title;
    let st = state.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(spec.title),
                        )
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(spec.subtitle),
                        ),
                )
                .child(
                    button(
                        spec.id,
                        spec.button_label,
                        Some("copy"),
                        ButtonVariant::Outline,
                        24.,
                        theme,
                    )
                    .on_click(cx.listener(move |_this, _ev, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_val.clone()));
                        st.update(cx, |s, cx| {
                            s.toast(
                                toast_title,
                                Some(copy_val.clone()),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    })),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .px(px(8.))
                .py(px(5.))
                .font_family(theme.font_mono.clone())
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.foreground)
                .child(spec.value),
        )
}

/// Render Settings > Integrations > AI Tools (MCP Server).
pub(crate) fn render_mcp_row(
    selected_client: McpClient,
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    mcp_running: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let mcp_url = mcp_http_url();
    let exe_path = resolved_exe_path();
    let stdio_cmd = format_stdio_command(&exe_path);

    let (status_label, status_tone) = if cfg!(target_arch = "wasm32") {
        ("Desktop only", BadgeTone::Muted)
    } else if mcp_running {
        ("Running", BadgeTone::Success)
    } else {
        ("Available", BadgeTone::Primary)
    };

    // 1. Server status + connection endpoints card
    let mut server_card = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .p(px(12.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .flex_1()
                        .child(icon("sparkles", 15., theme.primary))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .flex_1()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(12.5 * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child("Model Context Protocol (MCP) Server"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child("Connect any MCP-compatible assistant over local HTTP or stdio."),
                                ),
                        ),
                )
                .child(status_badge(status_label, status_tone, theme)),
        )
        .child(divider(theme))
        .child(render_endpoint_row(
            EndpointRowSpec {
                id: "settings-mcp-copy-http-url",
                title: "Local HTTP (Streamable HTTP)",
                subtitle: "Active while Zinc is open",
                value: mcp_url.clone(),
                button_label: "Copy URL",
                toast_title: "Copied MCP server URL",
            },
            state,
            theme,
            cx,
        ))
        .when(!cfg!(target_arch = "wasm32"), |card| {
            let st_tok = state.clone();
            let token_path = zn_engine_ctl::local_auth::token_file_path()
                .display()
                .to_string();
            card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .flex_1()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child("Local HTTP access token"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child("Required in the Authorization: Bearer header for local HTTP MCP clients"),
                                    ),
                            )
                            .child(
                                button(
                                    "settings-mcp-copy-auth-header",
                                    "Copy Bearer header",
                                    Some("copy"),
                                    ButtonVariant::Outline,
                                    24.,
                                    theme,
                                )
                                .on_click(cx.listener(move |_this, _ev, _window, cx| {
                                    #[cfg(not(target_arch = "wasm32"))]
                                    match zn_engine_ctl::local_auth::load_or_create_token() {
                                        Ok(tok) => {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                format!("Authorization: Bearer {tok}"),
                                            ));
                                            st_tok.update(cx, |s, cx| {
                                                s.toast(
                                                    "Copied Authorization header",
                                                    Some("Paste into your HTTP MCP client headers.".to_owned()),
                                                    ToastKind::Success,
                                                    cx,
                                                );
                                            });
                                        }
                                        Err(err) => {
                                            st_tok.update(cx, |s, cx| {
                                                s.toast(
                                                    "Could not read access token",
                                                    Some(err.to_string()),
                                                    ToastKind::Error,
                                                    cx,
                                                );
                                            });
                                        }
                                    }
                                    #[cfg(target_arch = "wasm32")]
                                    let _ = (&st_tok, cx);
                                })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.muted)
                            .px(px(8.))
                            .py(px(5.))
                            .font_family(theme.font_mono.clone())
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(token_path),
                    ),
            )
        })
        .child(render_endpoint_row(
            EndpointRowSpec {
                id: "settings-mcp-copy-stdio-cmd",
                title: "Local command (stdio)",
                subtitle: "Works even while Zinc is closed",
                value: stdio_cmd,
                button_label: "Copy command",
                toast_title: "Copied stdio MCP command",
            },
            state,
            theme,
            cx,
        ));

    if cfg!(target_arch = "wasm32") {
        server_card = server_card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(icon("info", 12., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("The local MCP server runs in the Zinc desktop app. You can still inspect and copy setup configs below."),
                ),
        );
    }

    // 2. Client selector pills + tailored setup panel
    let mut pills_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .w_full();

    for &client in McpClient::ALL {
        let view_handle = cx.entity();
        pills_row = pills_row.child(filter_chip(
            SharedString::from(format!("settings-mcp-client-{}", client.id())),
            client.label(),
            None,
            client == selected_client,
            theme,
            move |_window, cx| {
                view_handle.update(cx, |this, cx| {
                    this.mcp_client = client;
                    cx.notify();
                });
            },
        ));
    }

    let spec = client_setup_spec(selected_client, &mcp_url, &exe_path);

    let mut client_body = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(selected_client.label()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(spec.summary),
                        ),
                )
                .child(status_badge(
                    selected_client.transport_badge(),
                    BadgeTone::Muted,
                    theme,
                )),
        );

    if let Some(ref config_path) = spec.config_path_display {
        client_body = client_body.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child("Config file:"),
                )
                .child(
                    div()
                        .rounded(px(theme.radius_sm))
                        .bg(theme.muted)
                        .px(px(6.))
                        .py(px(2.))
                        .font_family(theme.font_mono.clone())
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.foreground)
                        .child(config_path.clone()),
                ),
        );
    }

    if let Some(ref cmd) = spec.command {
        let cmd_copy = cmd.clone();
        let st = state.clone();
        let client_name = selected_client.label();
        client_body = client_body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(spec.command_label.unwrap_or("Command")),
                        )
                        .child(
                            button(
                                SharedString::from(format!(
                                    "settings-mcp-copy-cmd-{}",
                                    selected_client.id()
                                )),
                                "Copy command",
                                Some("copy"),
                                ButtonVariant::Primary,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |_this, _ev, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        cmd_copy.clone(),
                                    ));
                                    st.update(cx, |s, cx| {
                                        s.toast(
                                            format!("Copied {client_name} command"),
                                            None,
                                            ToastKind::Success,
                                            cx,
                                        );
                                    });
                                },
                            )),
                        ),
                )
                .child(render_code_block(cmd, theme)),
        );
    }

    if let Some(ref alt_cmd) = spec.alt_command {
        let alt_copy = alt_cmd.clone();
        let st = state.clone();
        let copy_btn_label = if alt_cmd.starts_with("http://") || alt_cmd.starts_with("https://") {
            "Copy URL"
        } else {
            "Copy stdio command"
        };
        client_body = client_body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(spec.alt_command_label.unwrap_or("Alternative")),
                        )
                        .child(
                            button(
                                SharedString::from(format!(
                                    "settings-mcp-copy-alt-{}",
                                    selected_client.id()
                                )),
                                copy_btn_label,
                                Some("copy"),
                                ButtonVariant::Outline,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |_this, _ev, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        alt_copy.clone(),
                                    ));
                                    st.update(cx, |s, cx| {
                                        s.toast(
                                            "Copied to clipboard",
                                            Some(alt_copy.clone()),
                                            ToastKind::Success,
                                            cx,
                                        );
                                    });
                                },
                            )),
                        ),
                )
                .child(render_code_block(alt_cmd, theme)),
        );
    }

    if let Some(ref snippet) = spec.config_snippet {
        client_body = client_body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .w_full()
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(spec.config_label.unwrap_or("Configuration")),
                )
                .child(render_code_block(snippet, theme)),
        );
    }

    // Action buttons row (Install on native + Copy config/URL)
    let mut actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.));
    let mut has_actions = false;

    #[cfg(not(target_arch = "wasm32"))]
    if let Some(install_label) = selected_client.install_button_label() {
        let st = state.clone();
        let url_for_install = mcp_url.clone();
        let exe_for_install = exe_path.clone();
        let client_name = selected_client.label();
        actions = actions.child(
            button(
                SharedString::from(format!("settings-mcp-install-{}", selected_client.id())),
                install_label,
                Some("download"),
                ButtonVariant::Primary,
                26.,
                theme,
            )
            .on_click(cx.listener(move |_this, _ev, _window, cx| {
                match install_client_config(selected_client, &url_for_install, &exe_for_install) {
                    Ok(written_path) => {
                        st.update(cx, |s, cx| {
                            s.toast(
                                format!("Added Zinc MCP server to {client_name}"),
                                Some(format!(
                                    "Updated {}. Restart {client_name} to apply.",
                                    written_path.display()
                                )),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        st.update(cx, |s, cx| {
                            s.toast(
                                format!("Could not update {client_name} config"),
                                Some(err),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                }
            })),
        );
        has_actions = true;
    }

    if let Some(ref snippet) = spec.config_snippet {
        let snippet_copy = snippet.clone();
        let st = state.clone();
        let client_name = selected_client.label();
        let variant = if spec.command.is_none()
            && (!selected_client.supports_json_install() || cfg!(target_arch = "wasm32"))
        {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Outline
        };
        actions = actions.child(
            button(
                SharedString::from(format!("settings-mcp-copy-config-{}", selected_client.id())),
                spec.copy_config_label,
                Some("copy"),
                variant,
                26.,
                theme,
            )
            .on_click(cx.listener(move |_this, _ev, _window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(snippet_copy.clone()));
                st.update(cx, |s, cx| {
                    s.toast(
                        format!("Copied {client_name} configuration"),
                        None,
                        ToastKind::Success,
                        cx,
                    );
                });
            })),
        );
        has_actions = true;
    }

    if has_actions {
        client_body = client_body.child(actions);
    }

    if cfg!(target_arch = "wasm32") && selected_client.supports_json_install() {
        client_body = client_body.child(
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.muted_foreground)
                .child("Automatic config file installation is available in the Zinc desktop app."),
        );
    }

    if !spec.steps.is_empty() {
        let mut steps_el = div().flex().flex_col().gap(px(3.)).w_full();
        for (idx, step) in spec.steps.iter().enumerate() {
            steps_el = steps_el.child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(format!("{}.", idx + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(step.clone()),
                    ),
            );
        }
        client_body = client_body.child(steps_el);
    }

    if let Some(note) = spec.note {
        client_body = client_body.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(6.))
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .px(px(8.))
                .py(px(6.))
                .child(div().pt(px(2.)).child(icon("info", 12., theme.muted_foreground)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11. * theme.scale))
                        .line_height(px(15. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(note),
                ),
        );
    }

    let setup_card = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.background)
        .p(px(12.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child("Set up an AI client"),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("Select your AI tool for tailored MCP commands, config files, and one-click install where supported."),
                ),
        )
        .child(pills_row)
        .child(divider(theme))
        .child(client_body);

    let ctrl = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .child(server_card)
        .child(setup_card)
        .into_any_element();

    setting_row_block(meta.label, meta.description, last, ctrl, theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sections::{SectionId, matching_settings_for_section, query_tokens};

    #[test]
    fn all_six_clients_generate_non_empty_zinc_mcp_setup() {
        assert_eq!(McpClient::ALL.len(), 6);
        let url = "http://127.0.0.1:23120/mcp";
        let exe = "/usr/local/bin/zinc-gpui";

        for &client in McpClient::ALL {
            let spec = client_setup_spec(client, url, exe);
            assert!(!spec.summary.trim().is_empty(), "empty summary for {client:?}");
            assert!(!spec.steps.is_empty(), "empty steps for {client:?}");

            let combined = [
                spec.command.as_deref().unwrap_or(""),
                spec.alt_command.as_deref().unwrap_or(""),
                spec.config_snippet.as_deref().unwrap_or(""),
            ]
            .join("\n");
            assert!(
                !combined.trim().is_empty(),
                "expected config or command text for {client:?}"
            );
            let combined_lower = combined.to_ascii_lowercase();
            assert!(
                combined_lower.contains("zinc")
                    || spec
                        .steps
                        .iter()
                        .any(|s| s.to_ascii_lowercase().contains("zinc")),
                "setup for {client:?} should reference zinc: {combined}"
            );
            assert!(
                combined.contains("23120/mcp") || combined.contains("--mcp-stdio"),
                "setup for {client:?} should include HTTP endpoint or --mcp-stdio: {combined}"
            );
        }
    }

    #[test]
    fn json_snippets_parse_cleanly_with_windows_backslashes() {
        let url = "http://127.0.0.1:23120/mcp";
        let win_exe = r"C:\Program Files\Zinc\zinc-gpui.exe";

        for client in [
            McpClient::ClaudeDesktop,
            McpClient::ClaudeCode,
            McpClient::Antigravity,
            McpClient::Pi,
        ] {
            let spec = client_setup_spec(client, url, win_exe);
            let raw = spec
                .config_snippet
                .expect("JSON client must have a config snippet");
            let parsed: serde_json::Value = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("invalid JSON for {client:?}: {e}\n{raw}"));
            let zinc = &parsed["mcpServers"]["zinc"];
            assert!(
                zinc.is_object(),
                "mcpServers.zinc should be an object for {client:?}: {raw}"
            );
            match client {
                McpClient::ClaudeDesktop | McpClient::Pi => {
                    assert_eq!(zinc["command"].as_str(), Some(win_exe));
                    assert_eq!(zinc["args"], json!(["--mcp-stdio"]));
                }
                McpClient::ClaudeCode => {
                    assert_eq!(zinc["url"].as_str(), Some(url));
                }
                McpClient::Antigravity => {
                    assert_eq!(zinc["serverUrl"].as_str(), Some(url));
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn codex_and_claude_code_commands_and_toml_are_well_formed() {
        let url = "http://127.0.0.1:23120/mcp";
        let win_exe = r"C:\Program Files\Zinc\zinc-gpui.exe";

        let cc = client_setup_spec(McpClient::ClaudeCode, url, win_exe);
        assert_eq!(
            cc.command.as_deref(),
            Some("claude mcp add --transport http zinc http://127.0.0.1:23120/mcp")
        );
        assert_eq!(
            cc.alt_command.as_deref(),
            Some(r#"claude mcp add zinc -- "C:\Program Files\Zinc\zinc-gpui.exe" --mcp-stdio"#)
        );

        let codex = client_setup_spec(McpClient::Codex, url, win_exe);
        assert_eq!(
            codex.command.as_deref(),
            Some("codex mcp add zinc --url http://127.0.0.1:23120/mcp")
        );
        let toml = codex.config_snippet.expect("codex TOML snippet");
        assert!(toml.contains("[mcp_servers.zinc]"));
        assert!(toml.contains("url = \"http://127.0.0.1:23120/mcp\""));
        assert!(toml.contains(r#"C:\\Program Files\\Zinc\\zinc-gpui.exe"#));
        assert!(toml.contains("--mcp-stdio"));
    }

    #[test]
    fn merge_mcp_server_json_preserves_existing_servers_and_top_level_keys() {
        let existing = r#"{
  "globalShortcut": "Ctrl+Space",
  "theme": "dark",
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem"]
    },
    "zinc": {
      "command": "old-zinc",
      "args": []
    }
  }
}"#;
        let merged = merge_mcp_server_json(
            existing,
            "zinc",
            json!({
                "command": "/opt/zinc/zinc-gpui",
                "args": ["--mcp-stdio"]
            }),
        )
        .expect("merge should succeed");

        let parsed: serde_json::Value = serde_json::from_str(&merged).expect("valid merged JSON");
        assert_eq!(parsed["globalShortcut"], "Ctrl+Space");
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(parsed["mcpServers"]["zinc"]["command"], "/opt/zinc/zinc-gpui");
        assert_eq!(parsed["mcpServers"]["zinc"]["args"], json!(["--mcp-stdio"]));

        // Empty input produces a clean config with mcpServers.zinc.
        let fresh = merge_mcp_server_json(
            "   ",
            "zinc",
            json!({ "serverUrl": "http://127.0.0.1:23120/mcp" }),
        )
        .expect("fresh merge should succeed");
        let fresh_val: serde_json::Value = serde_json::from_str(&fresh).expect("valid fresh JSON");
        assert_eq!(
            fresh_val["mcpServers"]["zinc"]["serverUrl"],
            "http://127.0.0.1:23120/mcp"
        );

        // Malformed JSON or non-object mcpServers returns an error rather than overwriting.
        assert!(merge_mcp_server_json("{not json", "zinc", json!({})).is_err());
        assert!(merge_mcp_server_json("[]", "zinc", json!({})).is_err());
        assert!(
            merge_mcp_server_json(r#"{"mcpServers": "bad"}"#, "zinc", json!({})).is_err()
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn install_mcp_json_to_path_creates_parent_and_merges_safely() {
        let base = std::env::temp_dir().join(format!(
            "zn_ui_settings_mcp_install_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let cfg_path = base.join("nested").join("claude_desktop_config.json");

        install_mcp_json_to_path(
            &cfg_path,
            "other",
            json!({ "command": "other-mcp", "args": [] }),
        )
        .expect("initial install should create parent dirs and file");

        install_mcp_json_to_path(
            &cfg_path,
            "zinc",
            json!({ "command": "zinc-gpui", "args": ["--mcp-stdio"] }),
        )
        .expect("second install should merge without clobbering");

        let raw = std::fs::read_to_string(&cfg_path).expect("read merged config");
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("parse merged config");
        assert_eq!(parsed["mcpServers"]["other"]["command"], "other-mcp");
        assert_eq!(parsed["mcpServers"]["zinc"]["command"], "zinc-gpui");
        assert_eq!(parsed["mcpServers"]["zinc"]["args"], json!(["--mcp-stdio"]));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn integrations_mcp_search_keywords_find_all_ai_clients() {
        for query in [
            "mcp",
            "model context protocol",
            "claude desktop",
            "claude code",
            "chatgpt",
            "codex",
            "antigravity",
            "pi",
        ] {
            let tokens = query_tokens(query);
            let hits = matching_settings_for_section(SectionId::Integrations, &tokens);
            assert!(
                hits.iter().any(|m| m.id == "integrations.mcp"),
                "query '{query}' should match integrations.mcp"
            );
        }
    }
}
