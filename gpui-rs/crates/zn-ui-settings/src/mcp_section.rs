//! Settings > AI > Other AI apps: AI Tools (MCP Server).
//!
//! Explains Zinc's built-in Model Context Protocol (MCP) server (Streamable HTTP + stdio),
//! shows live status and copyable connection details, and provides tailored setup instructions
//! and safe config installers/removers for Claude Desktop, Claude Code, Cursor, ChatGPT, Codex,
//! Antigravity, and Pi.

#[cfg(any(not(target_arch = "wasm32"), test))]
use std::path::{Path, PathBuf};

use gpui::prelude::{FluentBuilder, InteractiveElement as _};
use gpui::{
    ClipboardItem, Context, Div, Entity, FontWeight, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use serde_json::json;
use zn_i18n::MsgId;
use zn_ui_state::{AppState, ToastKind};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, divider, icon, tr, tr_args};

use crate::controls::{BadgeTone, filter_chip, setting_row, status_badge};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

/// Supported AI clients in the Settings > AI > Other AI apps selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum McpClient {
    #[default]
    ClaudeDesktop,
    ClaudeCode,
    Cursor,
    ChatGpt,
    Codex,
    Antigravity,
    Pi,
}

impl McpClient {
    pub(crate) const ALL: &'static [McpClient] = &[
        Self::ClaudeDesktop,
        Self::ClaudeCode,
        Self::Cursor,
        Self::ChatGpt,
        Self::Codex,
        Self::Antigravity,
        Self::Pi,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::ClaudeDesktop => "claude-desktop",
            Self::ClaudeCode => "claude-code",
            Self::Cursor => "cursor",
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
            Self::Cursor => "Cursor",
            Self::ChatGpt => "ChatGPT",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Pi => "Pi",
        }
    }

    pub(crate) fn transport_badge(self) -> SharedString {
        match self {
            Self::ClaudeDesktop
            | Self::ClaudeCode
            | Self::Cursor
            | Self::Antigravity
            | Self::Pi => tr(MsgId::SettingsMcpBadgeWorksWhileClosed),
            Self::ChatGpt => tr(MsgId::SettingsMcpWhileOpen),
            Self::Codex => tr(MsgId::SettingsMcpCopyToSetUp),
        }
    }

    pub(crate) fn supports_json_install(self) -> bool {
        matches!(
            self,
            Self::ClaudeDesktop
                | Self::ClaudeCode
                | Self::Cursor
                | Self::Antigravity
                | Self::Pi
        )
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn install_button_label(self) -> Option<SharedString> {
        match self {
            Self::ClaudeDesktop
            | Self::ClaudeCode
            | Self::Cursor
            | Self::Antigravity
            | Self::Pi => Some(tr_args(
                MsgId::SettingsMcpAddToClient,
                &[("client", self.label())],
            )),
            Self::ChatGpt | Self::Codex => None,
        }
    }
}

/// Complete setup instructions and copyable snippets for one AI client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientSetupSpec {
    pub summary: SharedString,
    pub steps: Vec<String>,
    pub command_label: Option<SharedString>,
    pub command: Option<String>,
    pub alt_command_label: Option<SharedString>,
    pub alt_command: Option<String>,
    pub config_path_display: Option<String>,
    pub config_label: Option<SharedString>,
    pub config_snippet: Option<String>,
    pub copy_config_label: SharedString,
    pub note: Option<SharedString>,
}

/// Local Streamable HTTP MCP endpoint served while Zinc is running (respects `ZN_PORT`).
pub(crate) fn mcp_http_url() -> String {
    format!("http://127.0.0.1:{}/mcp", zn_engine_ctl::configured_api_port())
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn resolve_exe_path_with(
    is_linux: bool,
    appimage_env: Option<&str>,
    current_exe: Option<PathBuf>,
) -> String {
    if is_linux
        && let Some(appimage) = appimage_env.map(str::trim).filter(|s| !s.is_empty())
    {
        return appimage.to_owned();
    }
    current_exe
        .map(|p| p.to_string_lossy().into_owned())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "zinc-gpui".to_owned())
}

/// Resolve the current Zinc desktop executable path for `--mcp-stdio`, falling back to
/// `"zinc-gpui"`. On Linux AppImage builds this uses `$APPIMAGE` because `current_exe()` points
/// inside a temporary mount directory. Cached once per process so rendering does no I/O.
pub(crate) fn resolved_exe_path() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static CACHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        CACHED
            .get_or_init(|| {
                let appimage = env_non_empty("APPIMAGE");
                resolve_exe_path_with(
                    cfg!(target_os = "linux"),
                    appimage.as_deref(),
                    std::env::current_exe().ok(),
                )
            })
            .clone()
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

fn claude_code_display_path() -> &'static str {
    if cfg!(target_os = "windows") {
        "%USERPROFILE%\\.claude.json"
    } else {
        "~/.claude.json"
    }
}

fn cursor_display_path() -> &'static str {
    if cfg!(target_os = "windows") {
        "%USERPROFILE%\\.cursor\\mcp.json"
    } else {
        "~/.cursor/mcp.json"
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
        "%USERPROFILE%\\.gemini\\config\\mcp_config.json"
    } else {
        "~/.gemini/config/mcp_config.json"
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
                summary: tr_args(MsgId::SettingsMcpSummaryStdio, &[("client", "Claude Desktop")]),
                steps: vec![
                    tr_args(
                        MsgId::SettingsMcpStepClickOrPaste,
                        &[("client", "Claude Desktop"), ("file", "claude_desktop_config.json")],
                    )
                    .to_string(),
                    tr(MsgId::SettingsMcpStepQuitReopenClaudeDesktop).to_string(),
                ],
                command_label: None,
                command: None,
                alt_command_label: None,
                alt_command: None,
                config_path_display: Some(claude_desktop_display_path().to_owned()),
                config_label: Some(tr_args(
                    MsgId::SettingsMcpSettingsEntryFile,
                    &[("file", "claude_desktop_config.json")],
                )),
                config_snippet: Some(snippet),
                copy_config_label: tr(MsgId::SettingsMcpCopySettings),
                note: Some(tr(MsgId::SettingsMcpNoteLeavesUntouched)),
            }
        }
        McpClient::ClaudeCode => {
            let stdio_cmd = format!(
                "claude mcp add --scope user zinc -- \"{}\" --mcp-stdio",
                escape_double_quoted(exe_path)
            );
            let http_cmd = format!("claude mcp add --transport http zinc {mcp_url}");
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "type": "stdio",
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }));
            ClientSetupSpec {
                summary: tr_args(MsgId::SettingsMcpSummaryStdio, &[("client", "Claude Code")]),
                steps: vec![
                    tr(MsgId::SettingsMcpStepClickOrRunCmd).to_string(),
                    tr(MsgId::SettingsMcpStepCheckClaudeCode).to_string(),
                ],
                command_label: Some(tr(MsgId::SettingsMcpTermCmdClosed)),
                command: Some(stdio_cmd),
                alt_command_label: Some(tr(MsgId::SettingsMcpTermCmdOpen)),
                alt_command: Some(http_cmd),
                config_path_display: Some(claude_code_display_path().to_owned()),
                config_label: Some(tr_args(
                    MsgId::SettingsMcpSettingsEntryFile,
                    &[("file", ".claude.json")],
                )),
                config_snippet: Some(snippet),
                copy_config_label: tr(MsgId::SettingsMcpCopySettings),
                note: Some(tr(MsgId::SettingsMcpNoteClaudeJsonIntact)),
            }
        }
        McpClient::Cursor => {
            let display_path = cursor_display_path();
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }));
            ClientSetupSpec {
                summary: tr_args(MsgId::SettingsMcpSummaryStdio, &[("client", "Cursor")]),
                steps: vec![
                    tr_args(
                        MsgId::SettingsMcpStepClickOrPaste,
                        &[("client", "Cursor"), ("file", display_path)],
                    )
                    .to_string(),
                    tr(MsgId::SettingsMcpStepRestartCursor).to_string(),
                ],
                command_label: None,
                command: None,
                alt_command_label: None,
                alt_command: None,
                config_path_display: Some(display_path.to_owned()),
                config_label: Some(tr_args(
                    MsgId::SettingsMcpSettingsEntryFile,
                    &[("file", "mcp.json")],
                )),
                config_snippet: Some(snippet),
                copy_config_label: tr(MsgId::SettingsMcpCopySettings),
                note: Some(tr_args(
                    MsgId::SettingsMcpNoteFileUntouched,
                    &[("file", "mcp.json")],
                )),
            }
        }
        McpClient::ChatGpt => ClientSetupSpec {
            summary: tr(MsgId::SettingsMcpSummaryChatGpt),
            steps: vec![
                tr(MsgId::SettingsMcpStepKeepOpen).to_string(),
                tr(MsgId::SettingsMcpStepChatGptSettings).to_string(),
                tr(MsgId::SettingsMcpStepPasteAddr).to_string(),
            ],
            command_label: None,
            command: None,
            alt_command_label: None,
            alt_command: None,
            config_path_display: None,
            config_label: Some(tr(MsgId::SettingsMcpServerAddress)),
            config_snippet: Some(mcp_url.to_owned()),
            copy_config_label: tr(MsgId::SettingsMcpCopyAddress),
            note: Some(tr(MsgId::SettingsMcpNoteChatGptTunnel)),
        },
        McpClient::Codex => {
            let cli_cmd = format!("codex mcp add zinc --url {mcp_url}");
            let escaped_exe = toml_escape_basic_string(exe_path);
            let toml_snippet = format!(
                "[mcp_servers.zinc]\nurl = \"{mcp_url}\"\n\n# Or run offline while Zinc is closed:\n# [mcp_servers.zinc]\n# command = \"{escaped_exe}\"\n# args = [\"--mcp-stdio\"]"
            );
            ClientSetupSpec {
                summary: tr(MsgId::SettingsMcpSummaryCodex),
                steps: vec![
                    tr(MsgId::SettingsMcpStepCodexRun).to_string(),
                    tr(MsgId::SettingsMcpStepCodexSession).to_string(),
                ],
                command_label: Some(tr(MsgId::SettingsMcpCodexCommand)),
                command: Some(cli_cmd),
                alt_command_label: None,
                alt_command: None,
                config_path_display: Some(codex_display_path().to_owned()),
                config_label: Some(tr_args(
                    MsgId::SettingsMcpSettingsEntryFile,
                    &[("file", "config.toml")],
                )),
                config_snippet: Some(toml_snippet),
                copy_config_label: tr(MsgId::SettingsMcpCopySettings),
                note: Some(tr(MsgId::SettingsMcpNoteCodex)),
            }
        }
        McpClient::Antigravity => {
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }));
            ClientSetupSpec {
                summary: tr_args(MsgId::SettingsMcpSummaryStdio, &[("client", "Antigravity")]),
                steps: vec![
                    tr_args(
                        MsgId::SettingsMcpStepClickOrPaste,
                        &[("client", "Antigravity"), ("file", "mcp_config.json")],
                    )
                    .to_string(),
                    tr(MsgId::SettingsMcpStepReloadAntigravity).to_string(),
                ],
                command_label: None,
                command: None,
                alt_command_label: None,
                alt_command: None,
                config_path_display: Some(antigravity_display_path().to_owned()),
                config_label: Some(tr_args(
                    MsgId::SettingsMcpSettingsEntryFile,
                    &[("file", "mcp_config.json")],
                )),
                config_snippet: Some(snippet),
                copy_config_label: tr(MsgId::SettingsMcpCopySettings),
                note: Some(tr_args(
                    MsgId::SettingsMcpNoteFileUntouched,
                    &[("file", "mcp_config.json")],
                )),
            }
        }
        McpClient::Pi => {
            let display_path = pi_display_path();
            let snippet = pretty_json(&json!({
                "mcpServers": {
                    "zinc": {
                        "command": exe_path,
                        "args": ["--mcp-stdio"]
                    }
                }
            }));
            ClientSetupSpec {
                summary: tr_args(MsgId::SettingsMcpSummaryStdio, &[("client", "Pi")]),
                steps: vec![
                    tr_args(
                        MsgId::SettingsMcpStepClickOrPaste,
                        &[("client", "Pi"), ("file", display_path)],
                    )
                    .to_string(),
                    tr(MsgId::SettingsMcpStepRestartPi).to_string(),
                ],
                command_label: None,
                command: None,
                alt_command_label: Some(tr(MsgId::SettingsMcpAltAddrOpen)),
                alt_command: Some(mcp_url.to_owned()),
                config_path_display: Some(display_path.to_owned()),
                config_label: Some(tr_args(
                    MsgId::SettingsMcpSettingsEntryFile,
                    &[("file", "mcp.json")],
                )),
                config_snippet: Some(snippet),
                copy_config_label: tr(MsgId::SettingsMcpCopySettings),
                note: Some(tr_args(
                    MsgId::SettingsMcpNoteFileUntouched,
                    &[("file", "mcp.json")],
                )),
            }
        }
    }
}

/// Errors produced when inspecting or updating an AI assistant's JSON settings file.
#[cfg(any(not(target_arch = "wasm32"), test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpConfigError {
    /// The existing file is not valid JSON or does not have the expected object structure.
    InvalidJson(String),
    /// An existing `"zinc"` entry does not match what Zinc writes (different command/URL or extra keys).
    NotOwned,
    /// Could not locate, read, or write the file.
    Io(String),
}

#[cfg(any(not(target_arch = "wasm32"), test))]
impl std::fmt::Display for McpConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson(msg) => write!(f, "{msg}"),
            Self::NotOwned => write!(f, "{}", tr(MsgId::SettingsMcpErrCustomEntry)),
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MergeAction {
    Added,
    Updated,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallOutcome {
    Added(PathBuf),
    Updated(PathBuf),
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoveOutcome {
    Removed(PathBuf),
    NotFound,
}

/// Returns `true` when `cmd` points to a Zinc executable (including older install paths and
/// Linux AppImage filenames).
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn is_zinc_executable_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return false;
    }
    let file_name = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    let lower = file_name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "zinc-gpui" | "zinc-gpui.exe" | "zinc" | "zinc.exe"
    ) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("zinc")
        && rest.ends_with(".appimage")
        && (rest == ".appimage" || rest.starts_with('-') || rest.starts_with('_'))
    {
        return true;
    }
    false
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn parse_local_mcp_port(url: &str) -> Option<u16> {
    let trimmed = url.trim();
    let without_scheme = trimmed.strip_prefix("http://")?;
    let host_port = without_scheme.strip_suffix("/mcp")?;
    let port_str = if let Some(rest) = host_port.strip_prefix("127.0.0.1:") {
        rest
    } else if let Some(rest) = host_port.strip_prefix("localhost:") {
        rest
    } else if let Some(rest) = host_port.strip_prefix("[::1]:") {
        rest
    } else {
        return None;
    };
    port_str.parse::<u16>().ok()
}

/// Returns `true` when `url` is Zinc's own local `/mcp` HTTP endpoint (the configured port or the
/// standard Zinc port 23120 on loopback).
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn is_zinc_local_mcp_url(url: &str, expected_mcp_url: &str) -> bool {
    let Some(port) = parse_local_mcp_port(url) else {
        return false;
    };
    if port == zn_engine_ctl::DEFAULT_API_PORT {
        return true;
    }
    parse_local_mcp_port(expected_mcp_url).is_some_and(|expected_port| port == expected_port)
}

/// Returns `true` only when `entry` is an entry Zinc itself owns:
/// - a Zinc executable with `args: ["--mcp-stdio"]` and no extra keys beyond what Zinc writes
///   (`command`, `args`, plus optional `type: "stdio"` for Claude Code), or
/// - for Antigravity, `{ "serverUrl": "<our local /mcp URL>" }` with no extra keys, which Zinc
///   wrote until 0.9.7.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn is_zinc_owned_entry(
    client: McpClient,
    entry: &serde_json::Value,
    mcp_url: &str,
) -> bool {
    let Some(obj) = entry.as_object() else {
        return false;
    };

    // 1. Stdio entry: command + args == ["--mcp-stdio"] (+ optional type == "stdio" for Claude Code).
    let allow_type_stdio = matches!(client, McpClient::ClaudeCode);
    let stdio_keys_ok = obj.keys().all(|k| {
        k == "command" || k == "args" || (allow_type_stdio && k == "type")
    });
    if stdio_keys_ok {
        let type_ok = match obj.get("type") {
            None => true,
            Some(v) => allow_type_stdio && v.as_str() == Some("stdio"),
        };
        let command_ok = obj
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(is_zinc_executable_command);
        let args_ok = obj
            .get("args")
            .and_then(|v| v.as_array())
            .is_some_and(|args| {
                args.len() == 1 && args[0].as_str() == Some("--mcp-stdio")
            });
        if type_ok && command_ok && args_ok {
            return true;
        }
    }

    // 2. Antigravity HTTP entry: only "serverUrl" pointing to Zinc's local /mcp URL.
    if client == McpClient::Antigravity
        && obj.len() == 1
        && obj
            .get("serverUrl")
            .and_then(|v| v.as_str())
            .is_some_and(|u| is_zinc_local_mcp_url(u, mcp_url))
    {
        return true;
    }

    false
}

/// Merge or update `mcpServers.<server_name>` inside an existing JSON config string without
/// clobbering sibling servers, unrelated top-level keys, or a `<server_name>` entry Zinc does not
/// own.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn merge_mcp_server_json(
    existing_raw: &str,
    server_name: &str,
    server_entry: serde_json::Value,
    can_replace: impl FnOnce(&serde_json::Value) -> bool,
) -> Result<(String, MergeAction), McpConfigError> {
    let mut root = if existing_raw.trim().is_empty() {
        serde_json::Map::new()
    } else {
        let parsed: serde_json::Value = serde_json::from_str(existing_raw).map_err(|e| {
            let err_s = e.to_string();
            McpConfigError::InvalidJson(
                tr_args(MsgId::SettingsMcpErrInvalidJson, &[("err", err_s.as_str())]).to_string(),
            )
        })?;
        match parsed {
            serde_json::Value::Object(map) => map,
            _ => {
                return Err(McpConfigError::InvalidJson(
                    tr(MsgId::SettingsMcpErrNotJsonObject).to_string(),
                ));
            }
        }
    };

    let servers_val = root
        .entry("mcpServers".to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(servers_map) = servers_val.as_object_mut() else {
        return Err(McpConfigError::InvalidJson(
            tr(MsgId::SettingsMcpErrMcpServersNotObj).to_string(),
        ));
    };

    let action = if let Some(existing_entry) = servers_map.get(server_name) {
        if !can_replace(existing_entry) {
            return Err(McpConfigError::NotOwned);
        }
        MergeAction::Updated
    } else {
        MergeAction::Added
    };
    servers_map.insert(server_name.to_owned(), server_entry);

    let mut formatted = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|e| {
            let err_s = e.to_string();
            McpConfigError::Io(
                tr_args(MsgId::SettingsMcpErrFormatJson, &[("err", err_s.as_str())]).to_string(),
            )
        })?;
    formatted.push('\n');
    Ok((formatted, action))
}

/// Remove `mcpServers.<server_name>` from an existing JSON config string if and only if it parses
/// cleanly and `can_remove` confirms Zinc owns the entry. Returns `Ok(None)` when the entry is not
/// present so callers avoid unnecessary writes.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn remove_mcp_server_json(
    existing_raw: &str,
    server_name: &str,
    can_remove: impl FnOnce(&serde_json::Value) -> bool,
) -> Result<Option<String>, McpConfigError> {
    let parsed: serde_json::Value = serde_json::from_str(existing_raw).map_err(|e| {
        let err_s = e.to_string();
        McpConfigError::InvalidJson(
            tr_args(MsgId::SettingsMcpErrInvalidJson, &[("err", err_s.as_str())]).to_string(),
        )
    })?;
    let mut root = match parsed {
        serde_json::Value::Object(map) => map,
        _ => {
            return Err(McpConfigError::InvalidJson(
                tr(MsgId::SettingsMcpErrNotJsonObject).to_string(),
            ));
        }
    };

    let Some(servers_val) = root.get_mut("mcpServers") else {
        return Ok(None);
    };
    let Some(servers_map) = servers_val.as_object_mut() else {
        return Err(McpConfigError::InvalidJson(
            tr(MsgId::SettingsMcpErrMcpServersNotObj).to_string(),
        ));
    };

    let Some(existing_entry) = servers_map.get(server_name) else {
        return Ok(None);
    };
    if !can_remove(existing_entry) {
        return Err(McpConfigError::NotOwned);
    }
    servers_map.remove(server_name);

    let mut formatted = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|e| {
            let err_s = e.to_string();
            McpConfigError::Io(
                tr_args(MsgId::SettingsMcpErrFormatJson, &[("err", err_s.as_str())]).to_string(),
            )
        })?;
    formatted.push('\n');
    Ok(Some(formatted))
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

/// Pick the newest candidate folder among `dirs`, preferring `claude_desktop_config.json` mtime
/// when present (falling back to the directory's mtime), then presence of the config file, then
/// name for deterministic tie-breaking.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn pick_newest_claude_desktop_dir(dirs: Vec<PathBuf>) -> Option<PathBuf> {
    dirs.into_iter().max_by(|a, b| {
        let key = |dir: &PathBuf| {
            let cfg = dir.join("claude_desktop_config.json");
            let has_cfg = cfg.is_file();
            let mtime = cfg
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .or_else(|| dir.metadata().ok().and_then(|m| m.modified().ok()));
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            (mtime, has_cfg, name)
        };
        key(a).cmp(&key(b))
    })
}

/// Resolve Claude Desktop's config path on Windows:
/// 1. Newest `%LOCALAPPDATA%\Claude-Data\<install>\claude_desktop_config.json`
/// 2. `%APPDATA%\Claude\claude_desktop_config.json` (if the classic folder or file exists)
/// 3. Newest `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\claude_desktop_config.json`
/// 4. Default to the classic `%APPDATA%\Claude\claude_desktop_config.json`.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn resolve_claude_desktop_windows_config_path(
    local_appdata: Option<&Path>,
    appdata: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    const CONFIG_NAME: &str = "claude_desktop_config.json";

    // 1. Newer installs under %LOCALAPPDATA%\Claude-Data\<install>
    if let Some(local) = local_appdata {
        let claude_data = local.join("Claude-Data");
        if let Ok(entries) = std::fs::read_dir(&claude_data) {
            let install_dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            if let Some(best) = pick_newest_claude_desktop_dir(install_dirs) {
                return Some(best.join(CONFIG_NAME));
            }
        }
    }

    // 2. Classic %APPDATA%\Claude
    let classic_dir = appdata.map(|a| a.join("Claude")).or_else(|| {
        home.map(|h| h.join("AppData").join("Roaming").join("Claude"))
    });
    if let Some(ref dir) = classic_dir
        && (dir.join(CONFIG_NAME).is_file() || dir.is_dir())
    {
        return Some(dir.join(CONFIG_NAME));
    }

    // 3. MSIX / Store package under %LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude
    if let Some(local) = local_appdata {
        let packages = local.join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            let pkg_dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with("claude_")
                })
                .map(|e| e.path().join("LocalCache").join("Roaming").join("Claude"))
                .filter(|p| p.is_dir())
                .collect();
            if let Some(best) = pick_newest_claude_desktop_dir(pkg_dirs) {
                return Some(best.join(CONFIG_NAME));
            }
        }
    }

    // 4. Default to the classic location even if not created yet.
    classic_dir.map(|dir| dir.join(CONFIG_NAME))
}

#[cfg(not(target_arch = "wasm32"))]
fn client_json_config_path(client: McpClient) -> Option<PathBuf> {
    match client {
        McpClient::ClaudeDesktop => {
            #[cfg(target_os = "windows")]
            {
                let local_appdata = env_non_empty("LOCALAPPDATA").map(PathBuf::from);
                let appdata = env_non_empty("APPDATA").map(PathBuf::from);
                let home = user_home_dir();
                resolve_claude_desktop_windows_config_path(
                    local_appdata.as_deref(),
                    appdata.as_deref(),
                    home.as_deref(),
                )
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
        McpClient::ClaudeCode => user_home_dir().map(|h| h.join(".claude.json")),
        McpClient::Cursor => user_home_dir().map(|h| h.join(".cursor").join("mcp.json")),
        McpClient::Antigravity => user_home_dir().map(|h| {
            h.join(".gemini").join("config").join("mcp_config.json")
        }),
        McpClient::Pi => user_home_dir().map(|h| h.join(".pi").join("agent").join("mcp.json")),
        McpClient::ChatGpt | McpClient::Codex => None,
    }
}

/// Where Zinc wrote its entry until 0.9.7, and where only older versions of the app look.
#[cfg(not(target_arch = "wasm32"))]
fn old_client_json_config_path(client: McpClient) -> Option<PathBuf> {
    (client == McpClient::Antigravity)
        .then(user_home_dir)
        .flatten()
        .map(|h| h.join(".gemini").join("antigravity").join("mcp_config.json"))
}

/// The Word add-in on this computer.
#[derive(Clone, Copy)]
pub(crate) struct WordAddin {
    /// Also true while that is not known yet. Always false where there is no such add-in.
    pub installed: bool,
    /// Whether its AI tools ask the switch for other AI apps, if known.
    pub follows_switch: Option<bool>,
}

/// What the switch for other AI apps means for the Word add-in while it is off.
fn word_note(allowed: bool, word: WordAddin) -> Option<MsgId> {
    if allowed || !word.installed {
        return None;
    }
    Some(match word.follows_switch {
        Some(true) => MsgId::SettingsMcpWordAddinFollows,
        Some(false) => MsgId::SettingsMcpWordAddinOlder,
        None => MsgId::SettingsMcpWordAddinUnknown,
    })
}

/// Does the setup of an AI app on this computer name Zinc? Only asked at the first start, to keep a
/// connection that outlived Zinc's own settings. An isolated run never looks at the user's files.
#[cfg(not(target_arch = "wasm32"))]
pub fn zinc_is_set_up_in_another_app() -> bool {
    if zn_ui_theme::platform::config_dir_override().is_some() {
        return false;
    }
    let codex = env_non_empty("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| user_home_dir().map(|home| home.join(".codex")))
        .map(|dir| dir.join("config.toml"));
    McpClient::ALL
        .iter()
        .flat_map(|&client| [client_json_config_path(client), old_client_json_config_path(client)])
        .flatten()
        .chain(codex)
        .any(|path| names_zinc(&path))
}

/// Looks for how AI apps reach Zinc, in any setup format.
#[cfg(not(target_arch = "wasm32"))]
fn names_zinc(config: &Path) -> bool {
    std::fs::read_to_string(config).is_ok_and(|text| {
        ["--mcp-stdio", ":23120/mcp", ":23119/mcp"]
            .iter()
            .any(|sign| text.contains(sign))
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn client_json_server_entry(
    client: McpClient,
    exe_path: &str,
) -> Option<serde_json::Value> {
    match client {
        McpClient::ClaudeDesktop
        | McpClient::Cursor
        | McpClient::Antigravity
        | McpClient::Pi => Some(json!({
            "command": exe_path,
            "args": ["--mcp-stdio"]
        })),
        McpClient::ClaudeCode => Some(json!({
            "type": "stdio",
            "command": exe_path,
            "args": ["--mcp-stdio"]
        })),
        McpClient::ChatGpt | McpClient::Codex => None,
    }
}

/// Follow symlinks so atomic writes update the link's target file in its own directory instead of
/// replacing the symlink itself. Supports dangling symlinks (whose target does not exist yet).
#[cfg(not(target_arch = "wasm32"))]
fn resolve_write_target(path: &Path) -> Result<PathBuf, McpConfigError> {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&current).map_err(|e| {
                    let path_s = current.display().to_string();
                    let err_s = e.to_string();
                    McpConfigError::Io(
                        tr_args(
                            MsgId::SettingsMcpErrFollowLink,
                            &[("path", path_s.as_str()), ("err", err_s.as_str())],
                        )
                        .to_string(),
                    )
                })?;
                current = if link.is_absolute() {
                    link
                } else {
                    current
                        .parent()
                        .unwrap_or_else(|| Path::new(""))
                        .join(link)
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(e) => {
                let path_s = current.display().to_string();
                let err_s = e.to_string();
                return Err(McpConfigError::Io(
                    tr_args(
                        MsgId::SettingsMcpErrInspect,
                        &[("path", path_s.as_str()), ("err", err_s.as_str())],
                    )
                    .to_string(),
                ));
            }
        }
    }
    let path_s = path.display().to_string();
    Err(McpConfigError::Io(
        tr_args(
            MsgId::SettingsMcpErrTooManySymlinks,
            &[("path", path_s.as_str())],
        )
        .to_string(),
    ))
}

/// Atomically write `bytes` to `path` via a unique temporary file in the target's own directory,
/// syncing to disk before rename, preserving symlink targets and existing Unix file permissions.
#[cfg(not(target_arch = "wasm32"))]
fn write_file_atomically(path: &Path, bytes: &[u8]) -> Result<PathBuf, McpConfigError> {
    let target = resolve_write_target(path)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| {
        let path_s = parent.display().to_string();
        let err_s = e.to_string();
        McpConfigError::Io(
            tr_args(
                MsgId::SettingsMcpErrCreateFolder,
                &[("path", path_s.as_str()), ("err", err_s.as_str())],
            )
            .to_string(),
        )
    })?;

    #[cfg(unix)]
    let existing_perms = std::fs::metadata(&target).ok().map(|m| m.permissions());

    static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcp-config.json");
    let pid = std::process::id();

    let mut created: Option<(PathBuf, std::fs::File)> = None;
    for _ in 0..32 {
        let seq = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.zinc-tmp-{pid}-{seq}"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mode = existing_perms
                .as_ref()
                .map(|p| p.mode() & 0o7777)
                .unwrap_or(0o600);
            opts.mode(mode);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                let path_s = parent.display().to_string();
                let err_s = e.to_string();
                return Err(McpConfigError::Io(
                    tr_args(
                        MsgId::SettingsMcpErrCreateTemp,
                        &[("path", path_s.as_str()), ("err", err_s.as_str())],
                    )
                    .to_string(),
                ));
            }
        }
    }

    let (tmp_path, mut file) = created.ok_or_else(|| {
        let path_s = parent.display().to_string();
        McpConfigError::Io(
            tr_args(MsgId::SettingsMcpErrUniqueTemp, &[("path", path_s.as_str())]).to_string(),
        )
    })?;

    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        file.write_all(bytes)?;
        #[cfg(unix)]
        if let Some(perms) = existing_perms {
            file.set_permissions(perms)?;
        }
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        let path_s = target.display().to_string();
        let err_s = e.to_string();
        return Err(McpConfigError::Io(
            tr_args(
                MsgId::SettingsMcpErrWriteFile,
                &[("path", path_s.as_str()), ("err", err_s.as_str())],
            )
            .to_string(),
        ));
    }

    if let Err(e) = std::fs::rename(&tmp_path, &target) {
        let _ = std::fs::remove_file(&tmp_path);
        let path_s = target.display().to_string();
        let err_s = e.to_string();
        return Err(McpConfigError::Io(
            tr_args(
                MsgId::SettingsMcpErrUpdateFile,
                &[("path", path_s.as_str()), ("err", err_s.as_str())],
            )
            .to_string(),
        ));
    }

    Ok(target)
}

/// Safely read, merge `mcpServers.<server_name>`, create parent folders if missing, and write
/// atomically. Refuses to rewrite an unparsable file or overwrite an entry Zinc does not own.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install_mcp_json_to_path(
    path: &Path,
    server_name: &str,
    server_entry: serde_json::Value,
    can_replace: impl FnOnce(&serde_json::Value) -> bool,
) -> Result<InstallOutcome, McpConfigError> {
    let target = resolve_write_target(path)?;
    let existing = match std::fs::read_to_string(&target) {
        Ok(raw) => {
            if raw.trim().is_empty() {
                let path_s = target.display().to_string();
                return Err(McpConfigError::InvalidJson(
                    tr_args(MsgId::SettingsMcpErrEmptyFile, &[("path", path_s.as_str())])
                        .to_string(),
                ));
            }
            raw
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            let path_s = target.display().to_string();
            let err_s = e.to_string();
            return Err(McpConfigError::Io(
                tr_args(
                    MsgId::SettingsMcpErrReadFile,
                    &[("path", path_s.as_str()), ("err", err_s.as_str())],
                )
                .to_string(),
            ));
        }
    };
    let (merged, action) =
        merge_mcp_server_json(&existing, server_name, server_entry, can_replace)?;
    write_file_atomically(path, merged.as_bytes())?;
    let outcome = match action {
        MergeAction::Added => InstallOutcome::Added(path.to_path_buf()),
        MergeAction::Updated => InstallOutcome::Updated(path.to_path_buf()),
    };
    Ok(outcome)
}

/// Safely read and remove `mcpServers.<server_name>` if Zinc owns it, writing atomically. Never
/// rewrites an unparsable file or touches an entry Zinc does not own.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remove_mcp_json_from_path(
    path: &Path,
    server_name: &str,
    can_remove: impl FnOnce(&serde_json::Value) -> bool,
) -> Result<RemoveOutcome, McpConfigError> {
    let target = resolve_write_target(path)?;
    let existing = match std::fs::read_to_string(&target) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RemoveOutcome::NotFound);
        }
        Err(e) => {
            let path_s = target.display().to_string();
            let err_s = e.to_string();
            return Err(McpConfigError::Io(
                tr_args(
                    MsgId::SettingsMcpErrReadFile,
                    &[("path", path_s.as_str()), ("err", err_s.as_str())],
                )
                .to_string(),
            ));
        }
    };
    let Some(updated) = remove_mcp_server_json(&existing, server_name, can_remove)? else {
        return Ok(RemoveOutcome::NotFound);
    };
    write_file_atomically(path, updated.as_bytes())?;
    Ok(RemoveOutcome::Removed(path.to_path_buf()))
}

#[cfg(not(target_arch = "wasm32"))]
fn install_client_config(
    client: McpClient,
    mcp_url: &str,
    exe_path: &str,
) -> Result<InstallOutcome, McpConfigError> {
    let path = client_json_config_path(client).ok_or_else(|| {
        McpConfigError::Io(
            tr_args(MsgId::SettingsMcpErrNoFolder, &[("client", client.label())]).to_string(),
        )
    })?;
    let entry = client_json_server_entry(client, exe_path).ok_or_else(|| {
        McpConfigError::Io(
            tr_args(MsgId::SettingsMcpErrCopyOnly, &[("client", client.label())]).to_string(),
        )
    })?;
    let old = old_client_json_config_path(client);
    install_entry(client, &path, old.as_deref(), entry, mcp_url)
}

/// Also brings Zinc's own entry in the `old` file up to date, if there is one.
#[cfg(not(target_arch = "wasm32"))]
fn install_entry(
    client: McpClient,
    path: &Path,
    old: Option<&Path>,
    entry: serde_json::Value,
    mcp_url: &str,
) -> Result<InstallOutcome, McpConfigError> {
    let ours = |existing: &serde_json::Value| is_zinc_owned_entry(client, existing, mcp_url);
    let outcome = install_mcp_json_to_path(path, "zinc", entry.clone(), ours)?;
    let in_old = |old: &&Path| {
        let text = std::fs::read_to_string(old).unwrap_or_default();
        serde_json::from_str::<serde_json::Value>(&text)
            .is_ok_and(|config| ours(&config["mcpServers"]["zinc"]))
    };
    if let Some(old) = old.filter(in_old) {
        install_mcp_json_to_path(old, "zinc", entry, ours)?;
    }
    Ok(outcome)
}

#[cfg(not(target_arch = "wasm32"))]
fn remove_client_config(
    client: McpClient,
    mcp_url: &str,
) -> Result<RemoveOutcome, McpConfigError> {
    let path = client_json_config_path(client).ok_or_else(|| {
        McpConfigError::Io(
            tr_args(MsgId::SettingsMcpErrNoFolder, &[("client", client.label())]).to_string(),
        )
    })?;
    let old = old_client_json_config_path(client);
    remove_entry(client, &path, old.as_deref(), mcp_url)
}

/// Removes Zinc's entry from the file and from the `old` one.
#[cfg(not(target_arch = "wasm32"))]
fn remove_entry(
    client: McpClient,
    path: &Path,
    old: Option<&Path>,
    mcp_url: &str,
) -> Result<RemoveOutcome, McpConfigError> {
    let ours = |existing: &serde_json::Value| is_zinc_owned_entry(client, existing, mcp_url);
    let outcome = remove_mcp_json_from_path(path, "zinc", ours)?;
    match (outcome, old) {
        (RemoveOutcome::NotFound, Some(old)) => remove_mcp_json_from_path(old, "zinc", ours),
        (removed, Some(old)) => {
            remove_mcp_json_from_path(old, "zinc", ours)?;
            Ok(removed)
        }
        (outcome, None) => Ok(outcome),
    }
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
    title: SharedString,
    subtitle: SharedString,
    value: String,
    button_label: SharedString,
}

fn render_endpoint_row(
    spec: EndpointRowSpec,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    let copy_val = spec.value.clone();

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

/// Render Settings > AI > Other AI apps: AI Tools (MCP Server).
///
/// Performs no file I/O per frame; assistant config files are only read or updated when the user
/// clicks an Add or Remove button.
pub(crate) fn render_mcp_row(
    allowed: bool,
    word: WordAddin,
    selected_client: McpClient,
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    mcp_running: bool,
    theme: &ThemeTokens,
    cx: &mut Context<SettingsView>,
) -> Div {
    #[cfg(not(target_arch = "wasm32"))]
    let switch = {
        let state = state.clone();
        zn_ui_theme::toggle_switch("settings-other-ai-apps", allowed, theme)
            .debug_selector(|| "settings-other-ai-apps".into())
            .on_click(move |_ev, _window, cx| {
                state.update(cx, |s, cx| s.set_other_ai_apps(!s.other_ai_apps, cx));
            })
            .into_any_element()
    };
    #[cfg(target_arch = "wasm32")]
    let switch = status_badge(tr(MsgId::SettingsStatusDesktopOnly), BadgeTone::Muted, theme).into_any_element();
    // The browser edition always shows the setup, to copy it.
    let show_setup = allowed || cfg!(target_arch = "wasm32");
    let description = [
        crate::sections::localized_setting_description(meta).map(|s| s.to_string()),
        word_note(show_setup, word).map(|id| tr(id).to_string()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let label = crate::sections::localized_setting_label(meta);
    let row = setting_row(label.as_ref(), Some(&description), last || show_setup, switch, theme);
    if !show_setup {
        return row;
    }

    let mcp_url = mcp_http_url();
    let exe_path = resolved_exe_path();
    let stdio_cmd = format_stdio_command(&exe_path);

    let (status_label, status_tone) = if cfg!(target_arch = "wasm32") {
        (tr(MsgId::SettingsStatusDesktopOnly), BadgeTone::Muted)
    } else if mcp_running {
        (tr(MsgId::SettingsStatusRunning), BadgeTone::Success)
    } else {
        (tr(MsgId::SettingsStatusAvailable), BadgeTone::Primary)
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
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpTitle)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpSubtitle)),
                                ),
                        ),
                )
                .child(status_badge(status_label, status_tone, theme)),
        )
        .child(divider(theme))
        .child(render_endpoint_row(
            EndpointRowSpec {
                id: "settings-mcp-copy-http-url",
                title: zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpLocalHttp),
                subtitle: zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpActiveWhileOpen),
                value: mcp_url.clone(),
                button_label: zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpCopyUrl),
            },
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
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpLocalToken)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpBearerNote)),
                                    ),
                            )
                            .child(
                                button(
                                    "settings-mcp-copy-auth-header",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpCopyBearer),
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
                                        }
                                        Err(err) => {
                                            st_tok.update(cx, |s, cx| {
                                                s.toast(
                                                    tr(MsgId::SettingsMcpErrReadToken),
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
                title: zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpLocalStdio),
                subtitle: zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpWorksWhileClosed),
                value: stdio_cmd,
                button_label: zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpCopyCommand),
            },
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
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpDesktopOnly)),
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
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpSettingsFile)),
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
        let copy_cmd_variant = if selected_client.supports_json_install() && !cfg!(target_arch = "wasm32")
        {
            ButtonVariant::Outline
        } else {
            ButtonVariant::Primary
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
                                .child(
                                    spec.command_label
                                        .clone()
                                        .unwrap_or_else(|| tr(MsgId::SettingsMcpCommandLabel)),
                                ),
                        )
                        .child(
                            button(
                                SharedString::from(format!(
                                    "settings-mcp-copy-cmd-{}",
                                    selected_client.id()
                                )),
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpCopyCommand),
                                Some("copy"),
                                copy_cmd_variant,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |_this, _ev, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        cmd_copy.clone(),
                                    ));
                                },
                            )),
                        ),
                )
                .child(render_code_block(cmd, theme)),
        );
    }

    if let Some(ref alt_cmd) = spec.alt_command {
        let alt_copy = alt_cmd.clone();
        let copy_btn_label = if alt_cmd.starts_with("http://") || alt_cmd.starts_with("https://") {
            tr(MsgId::SettingsMcpCopyUrl)
        } else {
            tr(MsgId::SettingsMcpCopyCommand)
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
                                .child(
                                    spec.alt_command_label
                                        .clone()
                                        .unwrap_or_else(|| tr(MsgId::SettingsMcpAlternativeLabel)),
                                ),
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
                        .child(
                            spec.config_label
                                .clone()
                                .unwrap_or_else(|| tr(MsgId::SettingsMcpSettingsEntryLabel)),
                        ),
                )
                .child(render_code_block(snippet, theme)),
        );
    }

    // Action buttons row (Add + Remove on native for installable clients, plus Copy)
    let mut actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.));
    let mut has_actions = false;

    #[cfg(not(target_arch = "wasm32"))]
    if let Some(install_label) = selected_client.install_button_label() {
        let st_add = state.clone();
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
                    Ok(InstallOutcome::Added(written_path)) => {
                        let path_s = written_path.display().to_string();
                        st_add.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastAddedTitle,
                                    &[("client", client_name)],
                                ),
                                Some(
                                    tr_args(
                                        MsgId::SettingsMcpToastAddedBody,
                                        &[("path", path_s.as_str()), ("client", client_name)],
                                    )
                                    .to_string(),
                                ),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Ok(InstallOutcome::Updated(written_path)) => {
                        let path_s = written_path.display().to_string();
                        st_add.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastUpdatedTitle,
                                    &[("client", client_name)],
                                ),
                                Some(
                                    tr_args(
                                        MsgId::SettingsMcpToastUpdatedBody,
                                        &[("path", path_s.as_str()), ("client", client_name)],
                                    )
                                    .to_string(),
                                ),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Err(McpConfigError::NotOwned) => {
                        st_add.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastConflictTitle,
                                    &[("client", client_name)],
                                ),
                                Some(tr(MsgId::SettingsMcpToastConflictBody).to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                    Err(McpConfigError::InvalidJson(detail)) => {
                        st_add.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastReadErrTitle,
                                    &[("client", client_name)],
                                ),
                                Some(
                                    tr_args(
                                        MsgId::SettingsMcpToastReadErrFix,
                                        &[("detail", detail.as_str())],
                                    )
                                    .to_string(),
                                ),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        st_add.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastAddFailed,
                                    &[("client", client_name)],
                                ),
                                Some(err.to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                }
            })),
        );

        let st_remove = state.clone();
        let url_for_remove = mcp_url.clone();
        actions = actions.child(
            button(
                SharedString::from(format!("settings-mcp-remove-{}", selected_client.id())),
                zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                Some("trash-2"),
                ButtonVariant::Outline,
                26.,
                theme,
            )
            .on_click(cx.listener(move |_this, _ev, _window, cx| {
                match remove_client_config(selected_client, &url_for_remove) {
                    Ok(RemoveOutcome::Removed(written_path)) => {
                        let path_s = written_path.display().to_string();
                        st_remove.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastRemovedTitle,
                                    &[("client", client_name)],
                                ),
                                Some(
                                    tr_args(
                                        MsgId::SettingsMcpToastUpdatedBody,
                                        &[("path", path_s.as_str()), ("client", client_name)],
                                    )
                                    .to_string(),
                                ),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Ok(RemoveOutcome::NotFound) => {
                        st_remove.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastNotSetUpTitle,
                                    &[("client", client_name)],
                                ),
                                Some(tr(MsgId::SettingsMcpToastNothingToRemove).to_string()),
                                ToastKind::Info,
                                cx,
                            );
                        });
                    }
                    Err(McpConfigError::NotOwned) => {
                        st_remove.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastKeptTitle,
                                    &[("client", client_name)],
                                ),
                                Some(tr(MsgId::SettingsMcpToastConflictBody).to_string()),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                    Err(McpConfigError::InvalidJson(detail)) => {
                        st_remove.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastReadErrTitle,
                                    &[("client", client_name)],
                                ),
                                Some(
                                    tr_args(
                                        MsgId::SettingsMcpToastReadErrNoChange,
                                        &[("detail", detail.as_str())],
                                    )
                                    .to_string(),
                                ),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        st_remove.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsMcpToastRemoveFailed,
                                    &[("client", client_name)],
                                ),
                                Some(err.to_string()),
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
                .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpOneClickDesktopOnly)),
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
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpConnectTitle)),
                )
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsMcpConnectDesc)),
                ),
        )
        .child(pills_row)
        .child(divider(theme))
        .child(client_body);

    row.child(
        div()
            .debug_selector(|| "settings-mcp-setup".into())
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .pb(px(12.))
            .child(server_card)
            .child(setup_card),
    )
    .when(!last, |row| row.child(divider(theme)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sections::{SectionId, matching_settings_for_section, query_tokens};

    #[cfg(not(target_arch = "wasm32"))]
    fn unique_temp_dir(label: &str) -> PathBuf {
        static TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zn_ui_settings_mcp_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn every_setup_that_zinc_offers_is_recognised_as_a_connection_to_zinc() {
        let dir = unique_temp_dir("names_zinc");
        let file = dir.join("config");
        assert!(!names_zinc(&file), "no file");
        std::fs::write(&file, r#"{"mcpServers": {"other": {"command": "node"}}}"#).unwrap();
        assert!(!names_zinc(&file));
        for &client in McpClient::ALL {
            let spec = client_setup_spec(client, "http://127.0.0.1:23120/mcp", "/opt/zinc-gpui");
            for setup in [spec.command, spec.alt_command, spec.config_snippet]
                .into_iter()
                .flatten()
            {
                std::fs::write(&file, &setup).unwrap();
                assert!(names_zinc(&file), "{client:?}: {setup}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_word_add_in_is_never_said_to_follow_the_switch_for_other_ai_apps() {
        let note = |allowed, installed, follows_switch| {
            word_note(allowed, WordAddin { installed, follows_switch })
        };
        assert_eq!(note(false, true, Some(false)), Some(MsgId::SettingsMcpWordAddinOlder));
        assert_eq!(note(false, true, None), Some(MsgId::SettingsMcpWordAddinUnknown));
        assert_eq!(note(false, true, Some(true)), Some(MsgId::SettingsMcpWordAddinFollows));
        for follows in [None, Some(false), Some(true)] {
            assert_eq!(note(true, true, follows), None, "nothing to say while it is on");
            assert_eq!(note(false, false, follows), None, "no add-in");
        }
    }

    #[test]
    fn all_seven_clients_generate_non_empty_zinc_mcp_setup() {
        assert_eq!(McpClient::ALL.len(), 7);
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

        // Five clients support JSON install/remove; ChatGPT and Codex stay copy-only.
        for c in [
            McpClient::ClaudeDesktop,
            McpClient::ClaudeCode,
            McpClient::Cursor,
            McpClient::Antigravity,
            McpClient::Pi,
        ] {
            assert!(c.supports_json_install(), "{c:?} should support install");
        }
        assert!(!McpClient::ChatGpt.supports_json_install());
        assert!(!McpClient::Codex.supports_json_install());
    }

    #[test]
    fn json_snippets_parse_cleanly_with_windows_backslashes() {
        let url = "http://127.0.0.1:23120/mcp";
        let win_exe = r"C:\Program Files\Zinc\zinc-gpui.exe";

        for client in [
            McpClient::ClaudeDesktop,
            McpClient::ClaudeCode,
            McpClient::Cursor,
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
            assert!(
                is_zinc_owned_entry(client, zinc, url),
                "generated snippet for {client:?} must be recognised as owned by Zinc"
            );
            match client {
                McpClient::ClaudeDesktop
                | McpClient::Cursor
                | McpClient::Antigravity
                | McpClient::Pi => {
                    assert_eq!(zinc["command"].as_str(), Some(win_exe));
                    assert_eq!(zinc["args"], json!(["--mcp-stdio"]));
                }
                McpClient::ClaudeCode => {
                    assert_eq!(zinc["type"].as_str(), Some("stdio"));
                    assert_eq!(zinc["command"].as_str(), Some(win_exe));
                    assert_eq!(zinc["args"], json!(["--mcp-stdio"]));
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
            Some(
                r#"claude mcp add --scope user zinc -- "C:\Program Files\Zinc\zinc-gpui.exe" --mcp-stdio"#
            )
        );
        assert_eq!(
            cc.alt_command.as_deref(),
            Some("claude mcp add --transport http zinc http://127.0.0.1:23120/mcp")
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
    fn ownership_recognises_zinc_entries_and_rejects_foreign_or_customised_entries() {
        let url = "http://127.0.0.1:23120/mcp";

        // Older Zinc paths across Windows, macOS, Linux, and AppImage are all ours.
        for old_exe in [
            r"C:\Users\alice\AppData\Local\Zinc\app-0.9.0\zinc-gpui.exe",
            r"C:\Program Files\Zinc\Zinc.exe",
            "/Applications/Zinc.app/Contents/MacOS/zinc-gpui",
            "/usr/local/bin/zinc",
            "/home/alice/Applications/Zinc-0.9.2-x86_64.AppImage",
            "/opt/zinc.appimage",
            "zinc-gpui",
        ] {
            let entry = json!({ "command": old_exe, "args": ["--mcp-stdio"] });
            assert!(
                is_zinc_owned_entry(McpClient::ClaudeDesktop, &entry, url),
                "should own {old_exe}"
            );
            assert!(is_zinc_owned_entry(McpClient::Cursor, &entry, url));
            assert!(is_zinc_owned_entry(McpClient::Pi, &entry, url));
            assert!(is_zinc_owned_entry(McpClient::ClaudeCode, &entry, url));
        }

        // Claude Code accepts optional "type": "stdio", but other clients do not write "type".
        let cc_entry = json!({
            "type": "stdio",
            "command": "/opt/zinc/zinc-gpui",
            "args": ["--mcp-stdio"]
        });
        assert!(is_zinc_owned_entry(McpClient::ClaudeCode, &cc_entry, url));
        assert!(!is_zinc_owned_entry(McpClient::ClaudeDesktop, &cc_entry, url));
        assert!(!is_zinc_owned_entry(McpClient::Cursor, &cc_entry, url));
        assert!(!is_zinc_owned_entry(McpClient::Pi, &cc_entry, url));

        // Reject extra keys beyond what we write.
        let with_env = json!({
            "type": "stdio",
            "command": "/opt/zinc/zinc-gpui",
            "args": ["--mcp-stdio"],
            "env": { "ZN_DB": "/tmp/custom.sqlite" }
        });
        assert!(!is_zinc_owned_entry(McpClient::ClaudeCode, &with_env, url));

        let with_custom_arg = json!({
            "command": "/opt/zinc/zinc-gpui",
            "args": ["--mcp-stdio", "/custom/library.sqlite"]
        });
        assert!(!is_zinc_owned_entry(
            McpClient::ClaudeDesktop,
            &with_custom_arg,
            url
        ));

        let wrong_command = json!({
            "command": "/usr/local/bin/other-zinc-mcp",
            "args": ["--mcp-stdio"]
        });
        assert!(!is_zinc_owned_entry(
            McpClient::ClaudeDesktop,
            &wrong_command,
            url
        ));

        let wrong_type = json!({
            "type": "http",
            "url": url
        });
        assert!(!is_zinc_owned_entry(McpClient::ClaudeCode, &wrong_type, url));

        // Antigravity HTTP URL ownership.
        assert!(is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": "http://127.0.0.1:23120/mcp" }),
            url
        ));
        assert!(is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": "http://localhost:23120/mcp" }),
            url
        ));
        assert!(is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": "http://127.0.0.1:24500/mcp" }),
            "http://127.0.0.1:24500/mcp"
        ));
        // Foreign port, Word MCP port, remote URL, or extra headers are NOT ours.
        assert!(!is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": "http://127.0.0.1:8080/mcp" }),
            url
        ));
        assert!(!is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": "http://127.0.0.1:23125/mcp" }),
            url
        ));
        assert!(!is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": "https://example.com/mcp" }),
            url
        ));
        assert!(!is_zinc_owned_entry(
            McpClient::Antigravity,
            &json!({ "serverUrl": url, "headers": { "Authorization": "Bearer secret" } }),
            url
        ));
        // Antigravity serverUrl is not treated as owned for non-Antigravity clients.
        assert!(!is_zinc_owned_entry(
            McpClient::Cursor,
            &json!({ "serverUrl": url }),
            url
        ));
    }

    #[test]
    fn merge_updates_owned_zinc_and_refuses_foreign_or_unparsable_json() {
        let url = "http://127.0.0.1:23120/mcp";
        let existing_owned = r#"{
  "globalShortcut": "Ctrl+Space",
  "theme": "dark",
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem"]
    },
    "zinc": {
      "command": "/old/install/zinc-gpui",
      "args": ["--mcp-stdio"]
    }
  }
}"#;
        let (merged, action) = merge_mcp_server_json(
            existing_owned,
            "zinc",
            json!({
                "command": "/opt/zinc/zinc-gpui",
                "args": ["--mcp-stdio"]
            }),
            |e| is_zinc_owned_entry(McpClient::ClaudeDesktop, e, url),
        )
        .expect("updating an older owned Zinc entry should succeed");
        assert_eq!(action, MergeAction::Updated);

        let parsed: serde_json::Value = serde_json::from_str(&merged).expect("valid merged JSON");
        assert_eq!(parsed["globalShortcut"], "Ctrl+Space");
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(parsed["mcpServers"]["zinc"]["command"], "/opt/zinc/zinc-gpui");
        assert_eq!(parsed["mcpServers"]["zinc"]["args"], json!(["--mcp-stdio"]));

        // Foreign "zinc" entry must not be overwritten.
        let existing_foreign = r#"{
  "mcpServers": {
    "zinc": {
      "command": "custom-zinc-server",
      "args": ["--serve"]
    }
  }
}"#;
        let err = merge_mcp_server_json(
            existing_foreign,
            "zinc",
            json!({ "command": "/opt/zinc/zinc-gpui", "args": ["--mcp-stdio"] }),
            |e| is_zinc_owned_entry(McpClient::ClaudeDesktop, e, url),
        )
        .expect_err("foreign zinc entry must be refused");
        assert_eq!(err, McpConfigError::NotOwned);

        // Empty input produces a clean config with mcpServers.zinc.
        let (fresh, fresh_action) = merge_mcp_server_json(
            "   ",
            "zinc",
            json!({ "serverUrl": url }),
            |e| is_zinc_owned_entry(McpClient::Antigravity, e, url),
        )
        .expect("fresh merge should succeed");
        assert_eq!(fresh_action, MergeAction::Added);
        let fresh_val: serde_json::Value = serde_json::from_str(&fresh).expect("valid fresh JSON");
        assert_eq!(fresh_val["mcpServers"]["zinc"]["serverUrl"], url);

        // Malformed JSON or non-object mcpServers returns InvalidJson.
        assert!(matches!(
            merge_mcp_server_json("{not json", "zinc", json!({}), |_| true),
            Err(McpConfigError::InvalidJson(_))
        ));
        assert!(matches!(
            merge_mcp_server_json("[]", "zinc", json!({}), |_| true),
            Err(McpConfigError::InvalidJson(_))
        ));
        assert!(matches!(
            merge_mcp_server_json(r#"{"mcpServers": "bad"}"#, "zinc", json!({}), |_| true),
            Err(McpConfigError::InvalidJson(_))
        ));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn antigravity_starts_zinc_and_the_old_address_entry_goes_only_with_add_or_remove() {
        const URL: &str = "http://127.0.0.1:23120/mcp";
        const EXE: &str = "/opt/zinc-gpui";
        let base = unique_temp_dir("antigravity");
        let (new, old) = (base.join("config/mcp_config.json"), base.join("antigravity/mcp_config.json"));
        let read = |path: &Path| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        let write_old = |zinc: serde_json::Value| {
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            let config = json!({ "mcpServers": { "other": { "command": "x" }, "zinc": zinc } });
            std::fs::write(&old, config.to_string()).unwrap();
        };
        let client = McpClient::Antigravity;
        let entry = client_json_server_entry(client, EXE).unwrap();
        assert_eq!(entry, json!({ "command": EXE, "args": ["--mcp-stdio"] }));
        let add = || install_entry(client, &new, Some(&old), entry.clone(), URL);

        // Without an old file none is made.
        assert_eq!(add(), Ok(InstallOutcome::Added(new.clone())));
        assert!(!old.exists());

        // The address Zinc wrote before is replaced in both files; others stay.
        let address = json!({ "mcpServers": { "zinc": { "serverUrl": URL } } });
        std::fs::write(&new, address.to_string()).unwrap();
        write_old(json!({ "serverUrl": URL }));
        assert_eq!(add(), Ok(InstallOutcome::Updated(new.clone())));
        assert_eq!(read(&new)["mcpServers"]["zinc"], entry);
        assert_eq!(read(&old)["mcpServers"], json!({ "other": { "command": "x" }, "zinc": entry }));

        assert_eq!(remove_entry(client, &new, Some(&old), URL), Ok(RemoveOutcome::Removed(new.clone())));
        assert_eq!(read(&old)["mcpServers"], json!({ "other": { "command": "x" } }));
        write_old(json!({ "serverUrl": URL }));
        assert_eq!(remove_entry(client, &new, Some(&old), URL), Ok(RemoveOutcome::Removed(old.clone())));

        // An entry with the user's own settings is left alone in either file.
        let own = json!({ "serverUrl": URL, "headers": { "Authorization": "Bearer x" } });
        write_old(own.clone());
        assert_eq!(add(), Ok(InstallOutcome::Added(new.clone())));
        assert_eq!(read(&old)["mcpServers"]["zinc"], own);
        let _ = std::fs::remove_dir_all(base);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn install_and_remove_preserve_claude_state_and_refuse_foreign_entries() {
        let base = unique_temp_dir("install_remove");
        let claude_json = base.join(".claude.json");
        let url = "http://127.0.0.1:23120/mcp";

        // Seed realistic Claude Code state with unrelated keys and another MCP server.
        let initial = json!({
            "numStartups": 42,
            "oauthAccount": { "emailAddress": "researcher@example.edu" },
            "projects": { "/home/researcher/paper": { "allowedTools": ["Read"] } },
            "mcpServers": {
                "other": { "type": "stdio", "command": "other-mcp", "args": [] }
            }
        });
        std::fs::write(
            &claude_json,
            serde_json::to_string_pretty(&initial).unwrap(),
        )
        .unwrap();

        // 1. Add Zinc to Claude Code.
        let added = install_mcp_json_to_path(
            &claude_json,
            "zinc",
            client_json_server_entry(McpClient::ClaudeCode, "/old/zinc-gpui").unwrap(),
            |e| is_zinc_owned_entry(McpClient::ClaudeCode, e, url),
        )
        .expect("initial add should succeed");
        assert_eq!(added, InstallOutcome::Added(claude_json.clone()));

        // 2. Update older Zinc path to newer path.
        let updated = install_mcp_json_to_path(
            &claude_json,
            "zinc",
            client_json_server_entry(McpClient::ClaudeCode, "/new/zinc-gpui").unwrap(),
            |e| is_zinc_owned_entry(McpClient::ClaudeCode, e, url),
        )
        .expect("updating owned entry should succeed");
        assert_eq!(updated, InstallOutcome::Updated(claude_json.clone()));

        let after_update: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_json).unwrap()).unwrap();
        assert_eq!(after_update["numStartups"], 42);
        assert_eq!(
            after_update["oauthAccount"]["emailAddress"],
            "researcher@example.edu"
        );
        assert_eq!(after_update["mcpServers"]["other"]["command"], "other-mcp");
        assert_eq!(after_update["mcpServers"]["zinc"]["type"], "stdio");
        assert_eq!(
            after_update["mcpServers"]["zinc"]["command"],
            "/new/zinc-gpui"
        );
        assert_eq!(
            after_update["mcpServers"]["zinc"]["args"],
            json!(["--mcp-stdio"])
        );

        // 3. Remove Zinc; Claude Code state and sibling MCP server remain intact.
        let removed = remove_mcp_json_from_path(&claude_json, "zinc", |e| {
            is_zinc_owned_entry(McpClient::ClaudeCode, e, url)
        })
        .expect("remove owned entry should succeed");
        assert_eq!(removed, RemoveOutcome::Removed(claude_json.clone()));

        let after_remove: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&claude_json).unwrap()).unwrap();
        assert_eq!(after_remove["numStartups"], 42);
        assert_eq!(
            after_remove["oauthAccount"]["emailAddress"],
            "researcher@example.edu"
        );
        assert_eq!(after_remove["mcpServers"]["other"]["command"], "other-mcp");
        assert!(after_remove["mcpServers"].get("zinc").is_none());

        // 4. Removing again returns NotFound.
        let second_remove = remove_mcp_json_from_path(&claude_json, "zinc", |e| {
            is_zinc_owned_entry(McpClient::ClaudeCode, e, url)
        })
        .expect("second remove should succeed with NotFound");
        assert_eq!(second_remove, RemoveOutcome::NotFound);

        // 5. Foreign "zinc" entry is neither overwritten nor removed, and file bytes stay exact.
        let foreign_text = "{\n  \"mcpServers\": {\n    \"zinc\": { \"command\": \"my-zinc\", \"args\": [\"--mcp-stdio\"] }\n  }\n}\n";
        std::fs::write(&claude_json, foreign_text).unwrap();

        let err_install = install_mcp_json_to_path(
            &claude_json,
            "zinc",
            client_json_server_entry(McpClient::ClaudeCode, "/new/zinc-gpui").unwrap(),
            |e| is_zinc_owned_entry(McpClient::ClaudeCode, e, url),
        )
        .expect_err("install must not overwrite foreign zinc entry");
        assert_eq!(err_install, McpConfigError::NotOwned);
        assert_eq!(std::fs::read_to_string(&claude_json).unwrap(), foreign_text);

        let err_remove = remove_mcp_json_from_path(&claude_json, "zinc", |e| {
            is_zinc_owned_entry(McpClient::ClaudeCode, e, url)
        })
        .expect_err("remove must not delete foreign zinc entry");
        assert_eq!(err_remove, McpConfigError::NotOwned);
        assert_eq!(std::fs::read_to_string(&claude_json).unwrap(), foreign_text);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn unparsable_and_empty_existing_files_are_never_rewritten() {
        let base = unique_temp_dir("unparsable");
        let url = "http://127.0.0.1:23120/mcp";

        for (name, broken_content) in [
            ("malformed.json", "{ \"mcpServers\": { broken "),
            ("empty.json", "   \n"),
            ("array.json", "[1, 2, 3]"),
            ("bad_servers.json", r#"{ "mcpServers": 123 }"#),
        ] {
            let path = base.join(name);
            std::fs::write(&path, broken_content).unwrap();

            let install_err = install_mcp_json_to_path(
                &path,
                "zinc",
                json!({ "command": "zinc-gpui", "args": ["--mcp-stdio"] }),
                |e| is_zinc_owned_entry(McpClient::Cursor, e, url),
            )
            .expect_err("install must fail on unparsable file");
            assert!(
                matches!(install_err, McpConfigError::InvalidJson(_)),
                "expected InvalidJson for {name}, got {install_err:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                broken_content,
                "install must leave {name} untouched"
            );

            let remove_err = remove_mcp_json_from_path(&path, "zinc", |e| {
                is_zinc_owned_entry(McpClient::Cursor, e, url)
            })
            .expect_err("remove must fail on unparsable file");
            assert!(
                matches!(remove_err, McpConfigError::InvalidJson(_)),
                "expected InvalidJson on remove for {name}, got {remove_err:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                broken_content,
                "remove must leave {name} untouched"
            );
        }

        // Removing from a missing file returns NotFound and does not create the file.
        let missing = base.join("does-not-exist.json");
        let res = remove_mcp_json_from_path(&missing, "zinc", |_| true)
            .expect("missing file remove should return NotFound");
        assert_eq!(res, RemoveOutcome::NotFound);
        assert!(!missing.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn atomic_write_leaves_no_temp_files_and_preserves_symlinks_and_unix_mode() {
        let base = unique_temp_dir("atomic");
        let url = "http://127.0.0.1:23120/mcp";
        let cfg_dir = base.join("nested");
        let cfg_path = cfg_dir.join("mcp.json");

        install_mcp_json_to_path(
            &cfg_path,
            "zinc",
            json!({ "command": "zinc-gpui", "args": ["--mcp-stdio"] }),
            |e| is_zinc_owned_entry(McpClient::Cursor, e, url),
        )
        .expect("atomic create should succeed");

        install_mcp_json_to_path(
            &cfg_path,
            "zinc",
            json!({ "command": "/opt/zinc/zinc-gpui", "args": ["--mcp-stdio"] }),
            |e| is_zinc_owned_entry(McpClient::Cursor, e, url),
        )
        .expect("atomic replace should succeed");

        let leftovers: Vec<_> = std::fs::read_dir(&cfg_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".zinc-tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temporary files should remain after atomic write: {leftovers:?}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            // Preserve explicit Unix permissions (e.g. 0o600 on ~/.claude.json).
            std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            install_mcp_json_to_path(
                &cfg_path,
                "zinc",
                json!({ "command": "/new/zinc-gpui", "args": ["--mcp-stdio"] }),
                |e| is_zinc_owned_entry(McpClient::Cursor, e, url),
            )
            .expect("atomic update with 0600 mode should succeed");
            let mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "existing Unix mode must be preserved");

            // Preserve symlink target (dotfiles-managed config file).
            let target_dir = base.join("dotfiles");
            std::fs::create_dir_all(&target_dir).unwrap();
            let real_target = target_dir.join("claude.json");
            std::fs::write(&real_target, r#"{"keep": true}"#).unwrap();
            std::fs::set_permissions(&real_target, std::fs::Permissions::from_mode(0o640)).unwrap();

            let link_path = base.join(".claude.json");
            std::os::unix::fs::symlink(&real_target, &link_path).unwrap();

            install_mcp_json_to_path(
                &link_path,
                "zinc",
                client_json_server_entry(McpClient::ClaudeCode, "/opt/zinc-gpui").unwrap(),
                |e| is_zinc_owned_entry(McpClient::ClaudeCode, e, url),
            )
            .expect("atomic write through symlink should succeed");

            assert!(
                std::fs::symlink_metadata(&link_path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "symlink must remain a symlink"
            );
            assert_eq!(std::fs::read_link(&link_path).unwrap(), real_target);
            let target_mode = std::fs::metadata(&real_target).unwrap().permissions().mode() & 0o777;
            assert_eq!(target_mode, 0o640, "symlink target Unix mode must be preserved");
            let parsed: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&real_target).unwrap()).unwrap();
            assert_eq!(parsed["keep"], true);
            assert_eq!(parsed["mcpServers"]["zinc"]["command"], "/opt/zinc-gpui");
        }

        #[cfg(windows)]
        {
            // On Windows, symlinks require Developer Mode or elevation; test when permitted.
            let target_dir = base.join("dotfiles");
            std::fs::create_dir_all(&target_dir).unwrap();
            let real_target = target_dir.join("claude.json");
            std::fs::write(&real_target, r#"{"keep": true}"#).unwrap();
            let link_path = base.join(".claude.json");
            if std::os::windows::fs::symlink_file(&real_target, &link_path).is_ok() {
                install_mcp_json_to_path(
                    &link_path,
                    "zinc",
                    client_json_server_entry(McpClient::ClaudeCode, r"C:\Zinc\zinc-gpui.exe")
                        .unwrap(),
                    |e| is_zinc_owned_entry(McpClient::ClaudeCode, e, url),
                )
                .expect("atomic write through Windows symlink should succeed");
                assert!(
                    std::fs::symlink_metadata(&link_path)
                        .unwrap()
                        .file_type()
                        .is_symlink(),
                    "Windows symlink must remain a symlink"
                );
                let parsed: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&real_target).unwrap()).unwrap();
                assert_eq!(parsed["keep"], true);
                assert_eq!(
                    parsed["mcpServers"]["zinc"]["command"],
                    r"C:\Zinc\zinc-gpui.exe"
                );
            }
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn windows_claude_desktop_path_prefers_newest_claude_data_then_classic_then_msix() {
        use std::time::{Duration, SystemTime};

        let base = unique_temp_dir("win_claude_paths");
        let local = base.join("Local");
        let roaming = base.join("Roaming");
        let home = base.join("Home");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        // 1. Nothing exists yet -> default classic %APPDATA%\Claude\claude_desktop_config.json.
        assert_eq!(
            resolve_claude_desktop_windows_config_path(Some(&local), Some(&roaming), Some(&home)),
            Some(roaming.join("Claude").join("claude_desktop_config.json"))
        );
        // Without APPDATA, defaults under USERPROFILE\AppData\Roaming\Claude.
        assert_eq!(
            resolve_claude_desktop_windows_config_path(Some(&local), None, Some(&home)),
            Some(
                home.join("AppData")
                    .join("Roaming")
                    .join("Claude")
                    .join("claude_desktop_config.json")
            )
        );

        // 2. MSIX package exists, classic does not -> chooses MSIX LocalCache\Roaming\Claude.
        let msix_dir = local
            .join("Packages")
            .join("Claude_pzs8sxrjxfjjc")
            .join("LocalCache")
            .join("Roaming")
            .join("Claude");
        std::fs::create_dir_all(&msix_dir).unwrap();
        assert_eq!(
            resolve_claude_desktop_windows_config_path(Some(&local), Some(&roaming), Some(&home)),
            Some(msix_dir.join("claude_desktop_config.json"))
        );

        // 3. Classic %APPDATA%\Claude exists -> preferred over MSIX.
        let classic_dir = roaming.join("Claude");
        std::fs::create_dir_all(&classic_dir).unwrap();
        assert_eq!(
            resolve_claude_desktop_windows_config_path(Some(&local), Some(&roaming), Some(&home)),
            Some(classic_dir.join("claude_desktop_config.json"))
        );

        // 4. %LOCALAPPDATA%\Claude-Data\<install> exists -> newest install wins over classic & MSIX.
        let old_install = local.join("Claude-Data").join("install-old");
        let new_install = local.join("Claude-Data").join("install-new");
        std::fs::create_dir_all(&old_install).unwrap();
        std::fs::create_dir_all(&new_install).unwrap();

        let now = SystemTime::now();
        let old_cfg = old_install.join("claude_desktop_config.json");
        let new_cfg = new_install.join("claude_desktop_config.json");
        let f_old = std::fs::File::create(&old_cfg).unwrap();
        f_old
            .set_modified(now - Duration::from_secs(3600))
            .unwrap();
        let f_new = std::fs::File::create(&new_cfg).unwrap();
        f_new.set_modified(now - Duration::from_secs(60)).unwrap();

        assert_eq!(
            resolve_claude_desktop_windows_config_path(Some(&local), Some(&roaming), Some(&home)),
            Some(new_cfg)
        );

        // Flip timestamps so install-old is newer -> install-old wins.
        f_old.set_modified(now).unwrap();
        assert_eq!(
            resolve_claude_desktop_windows_config_path(Some(&local), Some(&roaming), Some(&home)),
            Some(old_cfg)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn exe_path_uses_appimage_on_linux_and_current_exe_elsewhere() {
        let mount_exe = PathBuf::from("/tmp/.mount_ZincAbc123/usr/bin/zinc-gpui");
        let appimage = "  /home/alice/Applications/Zinc-0.9.4-x86_64.AppImage  ";

        assert_eq!(
            resolve_exe_path_with(true, Some(appimage), Some(mount_exe.clone())),
            "/home/alice/Applications/Zinc-0.9.4-x86_64.AppImage"
        );
        // Blank APPIMAGE falls back to current_exe.
        assert_eq!(
            resolve_exe_path_with(true, Some("   "), Some(mount_exe.clone())),
            "/tmp/.mount_ZincAbc123/usr/bin/zinc-gpui"
        );
        // Non-Linux ignores APPIMAGE.
        let win_exe = PathBuf::from(r"C:\Program Files\Zinc\zinc-gpui.exe");
        assert_eq!(
            resolve_exe_path_with(false, Some(appimage), Some(win_exe)),
            r"C:\Program Files\Zinc\zinc-gpui.exe"
        );
        // Missing both falls back to "zinc-gpui".
        assert_eq!(resolve_exe_path_with(true, None, None), "zinc-gpui");
    }

    #[test]
    fn integrations_mcp_search_keywords_find_all_ai_clients() {
        for query in [
            "mcp",
            "model context protocol",
            "claude desktop",
            "claude code",
            "cursor",
            "chatgpt",
            "codex",
            "antigravity",
            "pi",
        ] {
            let tokens = query_tokens(query);
            let hits = matching_settings_for_section(SectionId::Ai, &tokens);
            assert!(
                hits.iter().any(|m| m.id == "integrations.mcp"),
                "query '{query}' should match integrations.mcp"
            );
        }
    }
}
