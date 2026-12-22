//! Zotero port compatibility settings, live port status classification,
//! cross-platform start-at-login registration, and daemon/GUI handoff helpers.

pub mod on_demand;

use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
use serde::{Deserialize, Serialize};

#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::net::{SocketAddr, TcpStream};
#[cfg(not(target_arch = "wasm32"))]
use std::process::{Command, Stdio};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::library_location::settings_dir;
#[cfg(not(target_arch = "wasm32"))]
use zn_base::util::platform_dirs::DirInput;

/// Settings filename inside Zinc's `settings_dir`.
pub const ZOTERO_COMPAT_SETTINGS_FILE: &str = "zotero-compat.json";

/// Linux XDG autostart `.desktop` filename.
#[cfg(not(target_arch = "wasm32"))]
const LINUX_AUTOSTART_FILE: &str = "org.zinc.app.service.desktop";

/// macOS LaunchAgent label and `.plist` stem.
const MACOS_LAUNCH_AGENT_LABEL: &str = "org.zinc.app.service";

/// macOS LaunchAgent `.plist` filename.
#[cfg(not(target_arch = "wasm32"))]
const MACOS_LAUNCH_AGENT_FILE: &str = "org.zinc.app.service.plist";

/// Windows Run registry key and value name.
#[cfg(target_os = "windows")]
const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const WINDOWS_RUN_VALUE: &str = "ZincBackgroundService";

/// Minimum interval between debounced `--cite-picker` / `--edge-sidebar` launches.
#[cfg(not(target_arch = "wasm32"))]
const CITE_SPAWN_DEBOUNCE_MS: u64 = 1_500;

/// Behavior when the last Zinc desktop window closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundServiceMode {
    #[default]
    Off,
    HeadlessDaemon,
    SystemTray,
}

/// Persisted Zotero port compatibility and background service settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ZoteroCompatSettings {
    /// Listen on Zotero's HTTP connector / BBT / Local API port (127.0.0.1:23119).
    pub zotero_port_enabled: bool,
    /// Serve Zotero 10 read-only Local Web API v3 (/api/users/0/...) on port 23119 & 23120.
    pub zotero_local_api_enabled: bool,
    /// Listen on Zotero's Word Processor integration TCP port (127.0.0.1:23116) for LibreOffice & WordCraft.
    pub word_processor_port_enabled: bool,
    /// What happens when the last Zinc desktop window closes.
    pub background_mode: BackgroundServiceMode,
    /// Register Zinc background service to start automatically at OS login.
    pub start_at_login: bool,
    /// Start the citation engine when an app needs it. Until the user decides, this follows
    /// [`Self::engine_on_demand_enabled`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_on_demand: Option<bool>,
    /// Show a startup notification when the Word add-in or Browser connector is not installed.
    pub prompt_missing_connectors: bool,
}

impl Default for ZoteroCompatSettings {
    fn default() -> Self {
        Self {
            zotero_port_enabled: true,
            zotero_local_api_enabled: true,
            word_processor_port_enabled: true,
            background_mode: BackgroundServiceMode::Off,
            start_at_login: false,
            engine_on_demand: None,
            prompt_missing_connectors: true,
        }
    }
}

impl ZoteroCompatSettings {
    /// Whether apps may start the citation engine. Unless the user chose, only when Zotero is not
    /// on this computer: the engine's ports are Zotero's.
    pub fn engine_on_demand_enabled(&self) -> bool {
        self.engine_on_demand
            .unwrap_or_else(|| !on_demand::zotero_on_this_computer())
    }
}

/// Live runtime state for a Zotero-compatible loopback port (23119 or 23116).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoteroPortState {
    #[default]
    Disabled,
    Active,
    /// Preferred Zotero port (23119 or 23116) is currently held by another process (e.g. Zotero 10).
    BusyByOther,
    Offline,
}

/// Classify a Zotero-compatible port's runtime state from config and listener status.
pub fn classify_port_state(
    enabled: bool,
    running: bool,
    preferred: u16,
    bound: Option<u16>,
) -> ZoteroPortState {
    if !enabled {
        return ZoteroPortState::Disabled;
    }
    if !running {
        return ZoteroPortState::Offline;
    }
    match bound {
        Some(port) if port == preferred => ZoteroPortState::Active,
        Some(_) => ZoteroPortState::BusyByOther,
        None => ZoteroPortState::Offline,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolved_settings_dir() -> PathBuf {
    PathBuf::from(settings_dir(&DirInput::default()))
}

/// Path to `zotero-compat.json` inside Zinc's settings folder (relative fallback on wasm32).
pub fn settings_file_path() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    {
        resolved_settings_dir().join(ZOTERO_COMPAT_SETTINGS_FILE)
    }
    #[cfg(target_arch = "wasm32")]
    {
        PathBuf::from(ZOTERO_COMPAT_SETTINGS_FILE)
    }
}

/// Load Zotero compatibility settings from Zinc's default settings directory,
/// falling back to [`ZoteroCompatSettings::default`] if missing or corrupt.
pub fn load_zotero_compat_settings() -> ZoteroCompatSettings {
    #[cfg(not(target_arch = "wasm32"))]
    {
        load_zotero_compat_settings_in(&resolved_settings_dir())
    }
    #[cfg(target_arch = "wasm32")]
    {
        ZoteroCompatSettings::default()
    }
}

/// Load Zotero compatibility settings from `dir/zotero-compat.json`,
/// falling back to [`ZoteroCompatSettings::default`] if missing or corrupt.
pub fn load_zotero_compat_settings_in(dir: &Path) -> ZoteroCompatSettings {
    #[cfg(not(target_arch = "wasm32"))]
    {
        fs::read(dir.join(ZOTERO_COMPAT_SETTINGS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        ZoteroCompatSettings::default()
    }
}

/// Persist Zotero compatibility settings atomically to Zinc's default settings directory.
pub fn save_zotero_compat_settings(settings: &ZoteroCompatSettings) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        save_zotero_compat_settings_in(&resolved_settings_dir(), settings)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = settings;
        Ok(())
    }
}

/// Persist Zotero compatibility settings atomically to `dir/zotero-compat.json`.
pub fn save_zotero_compat_settings_in(
    dir: &Path,
    settings: &ZoteroCompatSettings,
) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let data = serde_json::to_vec_pretty(settings)
            .context("failed to serialize ZoteroCompatSettings")?;
        write_file_atomic(&dir.join(ZOTERO_COMPAT_SETTINGS_FILE), &data)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (dir, settings);
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_file_atomic(target: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let seq = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tmp");
    let tmp = parent.join(format!("{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = fs::write(&tmp, bytes)
        .with_context(|| format!("failed to write temporary file {}", tmp.display()))
        .and_then(|()| {
            fs::rename(&tmp, target).with_context(|| {
                format!(
                    "failed to rename {} to {}",
                    tmp.display(),
                    target.display()
                )
            })
        });
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

#[cfg(not(target_arch = "wasm32"))]
fn remove_file_if_exists(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to remove {}", path.display())),
    }
}

/// CLI flags used when starting Zinc as a background service at login.
pub fn launch_args_for_mode(mode: BackgroundServiceMode) -> &'static [&'static str] {
    match mode {
        BackgroundServiceMode::SystemTray => &["--tray"],
        BackgroundServiceMode::HeadlessDaemon | BackgroundServiceMode::Off => &["--serve"],
    }
}

fn escape_desktop_exec_arg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Build a valid XDG autostart `.desktop` file for Linux.
pub fn linux_autostart_desktop_entry(exe: &Path, mode: BackgroundServiceMode) -> String {
    let quoted_exe = escape_desktop_exec_arg(&exe.to_string_lossy());
    let args = launch_args_for_mode(mode).join(" ");
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=Zinc Background Service\n\
         Comment=Zinc reference manager background service\n\
         Exec={quoted_exe} {args}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// The `ProgramArguments` entry of a LaunchAgent that runs `exe` with `args`.
fn plist_program_arguments(exe: &Path, args: &[&str]) -> String {
    let escaped_exe = escape_xml(&exe.to_string_lossy());
    let mut out = format!(
        "  <key>ProgramArguments</key>\n  <array>\n    <string>{escaped_exe}</string>\n"
    );
    for arg in args {
        let escaped_arg = escape_xml(arg);
        out.push_str(&format!("    <string>{escaped_arg}</string>\n"));
    }
    out.push_str("  </array>\n");
    out
}

/// A LaunchAgent `.plist` document with `label` and the given entries.
fn plist_document(label: &str, entries: &str) -> String {
    [
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
        r#"<plist version="1.0">"#,
        "<dict>",
        "  <key>Label</key>",
        &format!("  <string>{label}</string>"),
        entries.trim_end_matches('\n'),
        "</dict>",
        "</plist>",
        "",
    ]
    .join("\n")
}

/// Build a valid macOS LaunchAgent `.plist` XML document for `org.zinc.app.service`.
pub fn macos_launch_agent_plist(exe: &Path, mode: BackgroundServiceMode) -> String {
    let mut entries = plist_program_arguments(exe, launch_args_for_mode(mode));
    entries.push_str("  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <false/>\n");
    plist_document(MACOS_LAUNCH_AGENT_LABEL, &entries)
}

/// Format the Windows `HKCU\...\Run` command-line value (`"<exe>" --serve` or `"<exe>" --tray`).
pub fn windows_run_registry_value(exe: &Path, mode: BackgroundServiceMode) -> String {
    let args = launch_args_for_mode(mode).join(" ");
    format!("\"{}\" {args}", exe.to_string_lossy())
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_start_at_login_exe_with<F>(
    appimage: Option<&str>,
    current_exe: F,
) -> anyhow::Result<PathBuf>
where
    F: FnOnce() -> std::io::Result<PathBuf>,
{
    if let Some(path) = appimage.map(str::trim).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    current_exe().context("failed to determine current executable path")
}

/// The path to register with the OS for starting this Zinc later.
///
/// On Linux AppImage launches, prefers `$APPIMAGE` over `std::env::current_exe()` so the
/// persisted entry does not point at an ephemeral `/tmp/.mount_*` path.
#[cfg(not(target_arch = "wasm32"))]
fn stable_exe_path() -> anyhow::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    let appimage = std::env::var("APPIMAGE").ok();
    #[cfg(not(target_os = "linux"))]
    let appimage: Option<String> = None;
    resolve_start_at_login_exe_with(appimage.as_deref(), std::env::current_exe)
}

/// Register or unregister Zinc's background service at OS login using the current executable.
pub fn apply_start_at_login(enabled: bool, mode: BackgroundServiceMode) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        apply_start_at_login_for_exe(enabled, mode, &stable_exe_path()?)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (enabled, mode);
        Ok(())
    }
}

/// Register or unregister Zinc's background service at OS login for an explicit executable path.
pub fn apply_start_at_login_for_exe(
    enabled: bool,
    mode: BackgroundServiceMode,
    exe: &Path,
) -> anyhow::Result<()> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (enabled, mode, exe);
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        apply_windows_run_registry(enabled, mode, exe)
    }
    #[cfg(target_os = "macos")]
    {
        apply_macos_launch_agent_in(&macos_launch_agents_dir()?, enabled, mode, exe)
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        let autostart_dir = xdg_config_dir()?.join("autostart");
        apply_linux_autostart_in(&autostart_dir, enabled, mode, exe)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn user_home() -> anyhow::Result<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .context("HOME environment variable is not set")
}

#[cfg(not(target_arch = "wasm32"))]
fn macos_launch_agents_dir() -> anyhow::Result<PathBuf> {
    Ok(user_home()?.join("Library").join("LaunchAgents"))
}

#[cfg(not(target_arch = "wasm32"))]
fn xdg_config_dir() -> anyhow::Result<PathBuf> {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(xdg) if !xdg.trim().is_empty() => Ok(PathBuf::from(xdg.trim())),
        _ => Ok(user_home()?.join(".config")),
    }
}

/// Write or remove the XDG `.desktop` autostart entry inside `autostart_dir`.
pub fn apply_linux_autostart_in(
    autostart_dir: &Path,
    enabled: bool,
    mode: BackgroundServiceMode,
    exe: &Path,
) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let target = autostart_dir.join(LINUX_AUTOSTART_FILE);
        if enabled {
            let content = linux_autostart_desktop_entry(exe, mode);
            write_file_atomic(&target, content.as_bytes())
        } else {
            remove_file_if_exists(&target)
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (autostart_dir, enabled, mode, exe);
        Ok(())
    }
}

/// Write or remove the macOS LaunchAgent `.plist` inside `agents_dir`.
pub fn apply_macos_launch_agent_in(
    agents_dir: &Path,
    enabled: bool,
    mode: BackgroundServiceMode,
    exe: &Path,
) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let target = agents_dir.join(MACOS_LAUNCH_AGENT_FILE);
        if enabled {
            let content = macos_launch_agent_plist(exe, mode);
            write_file_atomic(&target, content.as_bytes())
        } else {
            remove_file_if_exists(&target)
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (agents_dir, enabled, mode, exe);
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn apply_windows_run_registry(
    enabled: bool,
    mode: BackgroundServiceMode,
    exe: &Path,
) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if enabled {
        let value = windows_run_registry_value(exe, mode);
        let status = Command::new("reg.exe")
            .args([
                "add",
                WINDOWS_RUN_KEY,
                "/v",
                WINDOWS_RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                &value,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("failed to run reg.exe add")?;
        if !status.success() {
            anyhow::bail!("reg.exe add failed with status {status}");
        }
        return Ok(());
    }

    let query_status = Command::new("reg.exe")
        .args(["query", WINDOWS_RUN_KEY, "/v", WINDOWS_RUN_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("failed to run reg.exe query")?;
    if !query_status.success() {
        return Ok(());
    }

    let status = Command::new("reg.exe")
        .args(["delete", WINDOWS_RUN_KEY, "/v", WINDOWS_RUN_VALUE, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("failed to run reg.exe delete")?;
    if !status.success() {
        anyhow::bail!("reg.exe delete failed with status {status}");
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((pos, 4));
    }
    if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        return Some((pos, 2));
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_content_length(headers: &str) -> Option<usize> {
    for line in headers.lines() {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
            && let Ok(len) = value.trim().parse::<usize>()
        {
            return Some(len);
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_http_response(buf: &[u8], require_content_length: bool) -> Option<(u16, String)> {
    let (header_end, sep_len) = find_header_end(buf)?;
    let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let status_line = header_str.lines().next()?;
    let mut parts = status_line.split_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/1.") {
        return None;
    }
    let status: u16 = parts.next()?.parse().ok()?;
    let body = &buf[header_end + sep_len..];
    let content_len = parse_content_length(header_str);

    if require_content_length {
        let expected = content_len?;
        if body.len() < expected {
            return None;
        }
        return Some((
            status,
            String::from_utf8_lossy(&body[..expected]).into_owned(),
        ));
    }

    let body_slice = match content_len {
        Some(expected) if body.len() >= expected => &body[..expected],
        _ => body,
    };
    Some((status, String::from_utf8_lossy(body_slice).into_owned()))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_http_response(stream: &mut TcpStream) -> Option<(u16, String)> {
    const MAX_RESPONSE_BYTES: usize = 64 * 1024;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_RESPONSE_BYTES.saturating_sub(buf.len());
                let take = n.min(remaining);
                buf.extend_from_slice(&chunk[..take]);
                if let Some(parsed) = parse_http_response(&buf, true) {
                    return Some(parsed);
                }
                if buf.len() >= MAX_RESPONSE_BYTES {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(_) => return None,
        }
    }

    parse_http_response(&buf, false)
}

/// The Zinc process that answers on the API port.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortOwner {
    /// The desktop app.
    App,
    /// A `--serve` engine; `leaving` once it was asked to hand the ports over.
    Engine { leaving: bool },
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_role_response(status: u16, body: &str) -> Option<PortOwner> {
    if !(200..300).contains(&status) {
        return None;
    }
    let answer = serde_json::from_str::<serde_json::Value>(body).ok()?;
    match answer.get("role")?.as_str()? {
        "app" => Some(PortOwner::App),
        "daemon" => Some(PortOwner::Engine {
            leaving: answer
                .get("leaving")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        }),
        _ => None,
    }
}

/// Asks `GET /api/internal/role` on `127.0.0.1:{api_port}` which Zinc process has the port.
/// `None` if the port is 0 or closed, nothing answers within 750 ms, or it is not Zinc.
#[cfg(not(target_arch = "wasm32"))]
fn port_owner(api_port: u16) -> Option<PortOwner> {
    if api_port == 0 {
        return None;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], api_port));
    let io_timeout = Duration::from_millis(750);
    let mut stream = TcpStream::connect_timeout(&addr, LOOPBACK_CONNECT_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let req = format!(
        "GET /api/internal/role HTTP/1.1\r\nHost: 127.0.0.1:{api_port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    stream.flush().ok()?;
    let (status, body) = read_http_response(&mut stream)?;
    parse_role_response(status, &body)
}

/// Fast TCP connect timeout for `127.0.0.1` loopback probes.
///
/// An active localhost `LISTEN` backlog completes the kernel TCP handshake in `< 1 ms`, whereas on
/// Windows Winsock a SYN to an unbound `127.0.0.1` port waits out the full connect timeout instead
/// of failing immediately (`~760 ms` at `750 ms` on cold startup). Read/write I/O after connecting
/// still gets the full `750 ms` budget.
#[cfg(not(target_arch = "wasm32"))]
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_millis(25);

/// Probe `GET /api/internal/role` on `127.0.0.1:{api_port}` to check whether the full Zinc
/// desktop app (not just the headless `--serve` daemon) is currently running.
///
/// Returns `true` only when a local server responds 2xx with `"role": "app"`. Returns `false`
/// if `api_port` is 0, closed, times out within 750 ms, or is owned by `--serve`
/// (`"role": "daemon"`).
pub fn is_desktop_app_running(api_port: u16) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        port_owner(api_port) == Some(PortOwner::App)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = api_port;
        false
    }
}

/// Signal an existing Zinc background daemon on `127.0.0.1:{api_port}` to hand off and exit
/// once any active word-processor transaction completes, without waiting for the port to close.
///
/// Only sends `POST /api/internal/handoff` when `GET /api/internal/role` explicitly reports
/// `"role": "daemon"`; another GUI app instance is never terminated. Returns `true` if a
/// daemon accepted the handoff signal.
pub fn signal_daemon_handoff(api_port: u16) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !matches!(port_owner(api_port), Some(PortOwner::Engine { .. })) {
            return false;
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], api_port));
        let io_timeout = Duration::from_millis(750);

        let mut handoff_stream = match TcpStream::connect_timeout(&addr, LOOPBACK_CONNECT_TIMEOUT) {
            Ok(stream) => stream,
            Err(_) => return false,
        };
        let _ = handoff_stream.set_read_timeout(Some(io_timeout));
        let _ = handoff_stream.set_write_timeout(Some(io_timeout));

        let auth_hdr = crate::local_auth::load_token()
            .map(|tok| format!("Authorization: Bearer {tok}\r\n"))
            .unwrap_or_default();
        let post_req = format!(
            "POST /api/internal/handoff HTTP/1.1\r\nHost: 127.0.0.1:{api_port}\r\n{auth_hdr}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        if handoff_stream.write_all(post_req.as_bytes()).is_err() {
            return false;
        }
        let _ = handoff_stream.flush();
        if let Some((handoff_status, _)) = read_http_response(&mut handoff_stream)
            && handoff_status >= 400
        {
            return false;
        }
        drop(handoff_stream);
        true
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = api_port;
        false
    }
}

/// Ask an existing Zinc background daemon on `127.0.0.1:{api_port}` to hand off and exit
/// before the desktop GUI binds the local ports.
///
/// Only sends `POST /api/internal/handoff` when `GET /api/internal/role` explicitly reports
/// `"role": "daemon"`; another GUI app instance is never terminated. Returns `true` if a
/// daemon acknowledged handoff and stopped accepting connections within 1500 ms.
pub fn request_daemon_handoff(api_port: u16) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !signal_daemon_handoff(api_port) {
            return false;
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], api_port));
        let deadline = Instant::now() + Duration::from_millis(1_500);
        loop {
            match TcpStream::connect_timeout(&addr, Duration::from_millis(50)) {
                Err(_) => return true,
                Ok(conn) => drop(conn),
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = api_port;
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn local_daemon_agent(timeout: Duration) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(LOOPBACK_CONNECT_TIMEOUT))
        .timeout_global(Some(timeout))
        .build();
    ureq::Agent::new_with_config(config)
}

#[cfg(not(target_arch = "wasm32"))]
fn normalize_dialog_kind(raw: &str) -> String {
    match raw {
        "citation" | "Citation" => "citation".to_owned(),
        "docPrefs" | "DocPrefs" | "prefs" => "prefs".to_owned(),
        "bibliography" | "Bibliography" => "bibliography".to_owned(),
        other => other.to_owned(),
    }
}

/// Ask an already-running Zinc GUI instance on `127.0.0.1:{api_port}` to open its Universal
/// floating citation picker without lifting the main library window.
///
/// Returns `true` if a running GUI instance acknowledged the request, `false` if nothing is
/// listening or only a headless `--serve` daemon is running.
pub fn request_running_app_open_cite_picker(api_port: u16) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if api_port == 0 {
            return false;
        }
        let agent = local_daemon_agent(Duration::from_millis(600));
        let url = format!("http://127.0.0.1:{api_port}/api/internal/open-cite-picker");
        let mut req = agent.post(&url);
        if let Some(tok) = crate::local_auth::load_token() {
            req = req.header("Authorization", &format!("Bearer {tok}"));
        }
        let Ok(resp) = req.send_empty() else {
            return false;
        };
        if !(200..300).contains(&resp.status().as_u16()) {
            return false;
        }
        let Ok(body) = resp.into_body().read_to_string() else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("opened").and_then(serde_json::Value::as_bool))
            .unwrap_or(false)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = api_port;
        false
    }
}

/// Poll an existing Zinc `--serve` daemon on `127.0.0.1:{api_port}` for a pending interactive
/// word-processor dialog so a newly woken GUI can display and relay it without dropping the
/// daemon's active port 23116 TCP connection.
///
/// Only queries `/zotero-next/integration/dialogs` after `GET /api/internal/role` confirms
/// `"role": "daemon"`.
pub fn poll_remote_daemon_dialog(api_port: u16) -> Option<crate::PendingIntegrationDialog> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if api_port == 0 {
            return None;
        }
        let agent = local_daemon_agent(Duration::from_millis(750));
        let role_url = format!("http://127.0.0.1:{api_port}/api/internal/role");
        let role_resp = agent.get(&role_url).call().ok()?;
        let role_status = role_resp.status().as_u16();
        let role_body = role_resp.into_body().read_to_string().ok()?;
        if !matches!(
            parse_role_response(role_status, &role_body),
            Some(PortOwner::Engine { .. })
        ) {
            return None;
        }

        let dialogs_url = format!("http://127.0.0.1:{api_port}/zotero-next/integration/dialogs");
        let mut dialogs_req = agent.get(&dialogs_url);
        if let Some(tok) = crate::local_auth::load_token() {
            dialogs_req = dialogs_req.header("Authorization", &format!("Bearer {tok}"));
        }
        let resp = dialogs_req.call().ok()?;
        if !(200..300).contains(&resp.status().as_u16()) {
            return None;
        }
        let body = resp.into_body().read_to_string().ok()?;
        let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
        let first = parsed
            .get("pending")
            .and_then(serde_json::Value::as_array)?
            .first()?;
        let id = first
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let secret = first
            .get("secret")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let raw_kind = first
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("citation");
        let kind = normalize_dialog_kind(raw_kind);
        let payload = first
            .get("payload")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        Some(crate::PendingIntegrationDialog {
            id,
            secret,
            kind,
            payload,
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = api_port;
        None
    }
}

/// Relay the user's answer (or cancellation with `None`) for a pending interactive dialog back
/// to the `--serve` daemon on `127.0.0.1:{api_port}` so it can complete its active word-processor
/// transaction before handing ports over to the GUI.
pub fn answer_remote_daemon_dialog(
    api_port: u16,
    id: &str,
    secret: &str,
    result: Option<serde_json::Value>,
) -> std::result::Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if api_port == 0 {
            return Err("invalid daemon API port".to_owned());
        }
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("invalid integration dialog id".to_owned());
        }
        let agent = local_daemon_agent(Duration::from_millis(1_000));
        let url = format!("http://127.0.0.1:{api_port}/zotero-next/integration/dialogs/{id}");
        let body = serde_json::json!({
            "secret": secret,
            "result": result,
        })
        .to_string();

        let mut req = agent
            .post(&url)
            .header("Content-Type", "application/json");
        if let Some(tok) = crate::local_auth::load_token() {
            req = req.header("Authorization", &format!("Bearer {tok}"));
        }
        if !secret.is_empty() && secret.bytes().all(|b| b.is_ascii_graphic()) {
            req = req.header("X-Zinc-Dialog-Secret", secret);
        }
        let resp = req
            .send(body)
            .map_err(|e| format!("failed sending dialog answer to daemon: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp.into_body().read_to_string().unwrap_or_default();
        if (200..300).contains(&status) {
            return Ok(());
        }
        let err_msg = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("daemon rejected dialog answer (HTTP {status})"));
        Err(err_msg)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (api_port, id, secret, result);
        Err("remote daemon dialog relay is not supported on wasm32".to_owned())
    }
}

#[cfg(not(target_arch = "wasm32"))]
static OPEN_CHILDREN: AtomicUsize = AtomicUsize::new(0);

/// Pickers, dialogs and other Zinc processes that this process started and that still run.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_child_windows() -> usize {
    OPEN_CHILDREN.load(Ordering::SeqCst)
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_detached(exe: &Path, args: &[&str]) -> anyhow::Result<()> {
    spawn_detached_with(exe, args, &[])
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_detached_with(
    exe: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> anyhow::Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(all(unix, not(target_os = "macos")))]
    cmd.envs(on_demand::missing_desktop_env());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", exe.display()))?;
    OPEN_CHILDREN.fetch_add(1, Ordering::SeqCst);
    let waiting = std::thread::Builder::new()
        .name("zn-child-wait".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
            OPEN_CHILDREN.fetch_sub(1, Ordering::SeqCst);
        });
    if waiting.is_err() {
        OPEN_CHILDREN.fetch_sub(1, Ordering::SeqCst);
    }
    Ok(())
}

/// Spawn a detached headless daemon (`<exe> --serve [--db <path>]`).
pub fn spawn_headless_daemon(exe: &Path, db_path: Option<&str>) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut args = vec!["--serve"];
        if let Some(db) = db_path.map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--db");
            args.push(db);
        }
        spawn_detached(exe, &args)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (exe, db_path);
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn claim_debounce_slot(
    now_ms: u64,
    debounce_ms: u64,
    last_token: &AtomicU64,
) -> Option<(u64, u64)> {
    // Store (now_ms + 1) so 0 unambiguously represents "never woken yet".
    let now_token = now_ms.saturating_add(1);
    let mut prev = last_token.load(Ordering::Acquire);
    loop {
        if prev != 0 && now_token.saturating_sub(prev) < debounce_ms {
            return None;
        }
        match last_token.compare_exchange_weak(prev, now_token, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return Some((prev, now_token)),
            Err(actual) => prev = actual,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_debounced_flag(
    exe: &Path,
    flag: &str,
    db_path: Option<&str>,
    debounce_ms: u64,
    epoch_lock: &OnceLock<Instant>,
    last_token: &AtomicU64,
) -> anyhow::Result<()> {
    let epoch = epoch_lock.get_or_init(Instant::now);
    let now_ms = u64::try_from(epoch.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
    let Some((prev_token, new_token)) = claim_debounce_slot(now_ms, debounce_ms, last_token) else {
        return Ok(());
    };

    let mut args = vec![flag];
    if let Some(db) = db_path.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--db");
        args.push(db);
    }
    let res = spawn_detached(exe, &args);
    if res.is_err() {
        let _ =
            last_token.compare_exchange(new_token, prev_token, Ordering::AcqRel, Ordering::Acquire);
    }
    res
}

/// Open a window for a word processor's dialog (`<exe> --focus-dialog [--db <path>]`). The dialog
/// queue asks only when no window is showing or starting, so every call opens one.
pub fn wake_gui_for_dialog(exe: &Path, db_path: Option<&str>) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut args = vec!["--focus-dialog"];
        if let Some(db) = db_path.map(str::trim).filter(|s| !s.is_empty()) {
            args.extend(["--db", db]);
        }
        spawn_detached(exe, &args)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (exe, db_path);
        Ok(())
    }
}

/// Holds the key with which the engine's question window asks and answers. In the environment,
/// not on the command line, which every program can read.
#[cfg(not(target_arch = "wasm32"))]
pub const PROMPT_KEY_ENV: &str = "ZN_PROMPT_KEY";

/// Opens the engine's question window (`<exe> --confirm-prompt`), which proves with `key` that
/// the engine started it.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_prompt_window(exe: &Path, key: &str) -> anyhow::Result<()> {
    spawn_detached_with(exe, &["--confirm-prompt"], &[(PROMPT_KEY_ENV, key)])
}

/// The question the engine on `127.0.0.1:{api_port}` has open, if any.
#[cfg(not(target_arch = "wasm32"))]
pub fn engine_prompt(api_port: u16, key: &str) -> Option<crate::PendingPrompt> {
    let resp = local_daemon_agent(Duration::from_secs(2))
        .get(format!("http://127.0.0.1:{api_port}/api/internal/prompt"))
        .header("X-Zinc-Prompt-Key", key)
        .call()
        .ok()?;
    let body = resp.into_body().read_to_string().ok()?;
    let mut answer: serde_json::Value = serde_json::from_str(&body).ok()?;
    serde_json::from_value(answer.get_mut("prompt")?.take()).ok()
}

/// Answers the engine's question `id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn answer_engine_prompt(
    api_port: u16,
    key: &str,
    id: &str,
    approved: bool,
) -> anyhow::Result<()> {
    let mut req = local_daemon_agent(Duration::from_secs(5))
        .post(format!("http://127.0.0.1:{api_port}/api/internal/prompt"))
        .header("Content-Type", "application/json")
        .header("X-Zinc-Prompt-Key", key);
    if let Some(token) = crate::local_auth::load_token() {
        req = req.header("Authorization", &format!("Bearer {token}"));
    }
    let resp = req.send(serde_json::json!({ "id": id, "approved": approved }).to_string())?;
    anyhow::ensure!(
        resp.status().is_success(),
        "the engine did not take the answer (HTTP {})",
        resp.status().as_u16()
    );
    Ok(())
}

/// Spawn a detached standalone floating citation picker (`<exe> --cite-picker [--db <path>]`),
/// debounced to at most once every 1.5 seconds so rapid double-taps do not spawn duplicate pickers.
pub fn spawn_cite_picker(exe: &Path, db_path: Option<&str>) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        static LAST_CITE_PICKER_TOKEN: AtomicU64 = AtomicU64::new(0);

        spawn_debounced_flag(
            exe,
            "--cite-picker",
            db_path,
            CITE_SPAWN_DEBOUNCE_MS,
            &EPOCH,
            &LAST_CITE_PICKER_TOKEN,
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (exe, db_path);
        Ok(())
    }
}

/// Spawn a detached standalone right-edge citation tab (`<exe> --edge-sidebar [--db <path>]`),
/// debounced to at most once every 1.5 seconds so rapid requests do not spawn duplicate windows.
pub fn spawn_edge_sidebar(exe: &Path, db_path: Option<&str>) -> anyhow::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        static LAST_EDGE_SIDEBAR_TOKEN: AtomicU64 = AtomicU64::new(0);

        spawn_debounced_flag(
            exe,
            "--edge-sidebar",
            db_path,
            CITE_SPAWN_DEBOUNCE_MS,
            &EPOCH,
            &LAST_EDGE_SIDEBAR_TOKEN,
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (exe, db_path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    struct TempDir {
        path: PathBuf,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "zn-zotero-compat-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn settings_defaults_and_json_round_trip() {
        let defaults = ZoteroCompatSettings::default();
        assert!(defaults.zotero_port_enabled);
        assert!(defaults.zotero_local_api_enabled);
        assert!(defaults.word_processor_port_enabled);
        assert_eq!(defaults.background_mode, BackgroundServiceMode::Off);
        assert!(!defaults.start_at_login);

        let custom = ZoteroCompatSettings {
            zotero_port_enabled: false,
            zotero_local_api_enabled: true,
            word_processor_port_enabled: false,
            background_mode: BackgroundServiceMode::SystemTray,
            start_at_login: true,
            engine_on_demand: Some(false),
            prompt_missing_connectors: false,
        };
        let json = serde_json::to_string(&custom).expect("serialize settings");
        assert!(json.contains("\"zoteroPortEnabled\":false"));
        assert!(json.contains("\"backgroundMode\":\"system_tray\""));
        let parsed: ZoteroCompatSettings =
            serde_json::from_str(&json).expect("deserialize settings");
        assert_eq!(parsed, custom);

        let partial: ZoteroCompatSettings =
            serde_json::from_str("{}").expect("partial json falls back to defaults");
        assert_eq!(partial, defaults);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn settings_persistence_and_fallback_in_temp_dir() {
        let dir = TempDir::new("settings");

        // Missing file returns defaults.
        assert_eq!(
            load_zotero_compat_settings_in(&dir.path),
            ZoteroCompatSettings::default()
        );

        // Save creates file and round-trips cleanly.
        let nested = dir.path.join("nested");
        let saved = ZoteroCompatSettings {
            zotero_port_enabled: true,
            zotero_local_api_enabled: false,
            word_processor_port_enabled: true,
            background_mode: BackgroundServiceMode::HeadlessDaemon,
            start_at_login: true,
            engine_on_demand: Some(true),
            prompt_missing_connectors: false,
        };
        save_zotero_compat_settings_in(&nested, &saved).expect("save settings");
        assert!(nested.join(ZOTERO_COMPAT_SETTINGS_FILE).is_file());
        assert_eq!(load_zotero_compat_settings_in(&nested), saved);

        // Corrupt JSON falls back to defaults.
        fs::write(nested.join(ZOTERO_COMPAT_SETTINGS_FILE), "{not valid json")
            .expect("write corrupt settings");
        assert_eq!(
            load_zotero_compat_settings_in(&nested),
            ZoteroCompatSettings::default()
        );
    }

    #[test]
    fn classify_port_state_covers_all_combinations() {
        // Disabled overrides everything.
        assert_eq!(
            classify_port_state(false, false, 23119, None),
            ZoteroPortState::Disabled
        );
        assert_eq!(
            classify_port_state(false, true, 23119, Some(23119)),
            ZoteroPortState::Disabled
        );
        assert_eq!(
            classify_port_state(false, true, 23119, Some(50000)),
            ZoteroPortState::Disabled
        );

        // Enabled + not running -> Offline regardless of bound port.
        assert_eq!(
            classify_port_state(true, false, 23119, None),
            ZoteroPortState::Offline
        );
        assert_eq!(
            classify_port_state(true, false, 23116, Some(23116)),
            ZoteroPortState::Offline
        );

        // Enabled + running -> Active on preferred, BusyByOther on fallback, Offline on None.
        assert_eq!(
            classify_port_state(true, true, 23119, Some(23119)),
            ZoteroPortState::Active
        );
        assert_eq!(
            classify_port_state(true, true, 23116, Some(23116)),
            ZoteroPortState::Active
        );
        assert_eq!(
            classify_port_state(true, true, 23119, Some(54321)),
            ZoteroPortState::BusyByOther
        );
        assert_eq!(
            classify_port_state(true, true, 23116, None),
            ZoteroPortState::Offline
        );
    }

    #[test]
    fn launch_args_match_background_mode() {
        assert_eq!(
            launch_args_for_mode(BackgroundServiceMode::Off),
            &["--serve"]
        );
        assert_eq!(
            launch_args_for_mode(BackgroundServiceMode::HeadlessDaemon),
            &["--serve"]
        );
        assert_eq!(
            launch_args_for_mode(BackgroundServiceMode::SystemTray),
            &["--tray"]
        );
    }

    #[test]
    fn linux_desktop_entry_generation() {
        let exe = Path::new("/opt/zinc/zinc-gpui");
        let serve = linux_autostart_desktop_entry(exe, BackgroundServiceMode::HeadlessDaemon);
        assert!(serve.starts_with("[Desktop Entry]\n"));
        assert!(serve.contains("Type=Application\n"));
        assert!(serve.contains("Name=Zinc Background Service\n"));
        assert!(serve.contains("Exec=\"/opt/zinc/zinc-gpui\" --serve\n"));
        assert!(serve.contains("Terminal=false\n"));
        assert!(serve.contains("X-GNOME-Autostart-enabled=true\n"));

        let tray = linux_autostart_desktop_entry(exe, BackgroundServiceMode::SystemTray);
        assert!(tray.contains("Exec=\"/opt/zinc/zinc-gpui\" --tray\n"));

        let special = Path::new("/opt/z$100%/\"zinc\"");
        let escaped = linux_autostart_desktop_entry(special, BackgroundServiceMode::Off);
        assert!(escaped.contains("Exec=\"/opt/z\\$100%%/\\\"zinc\\\"\" --serve\n"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn linux_autostart_create_and_remove_in_temp_dir() {
        let dir = TempDir::new("linux-autostart");
        let autostart = dir.path.join("autostart");
        let exe = Path::new("/usr/local/bin/zinc-gpui");

        apply_linux_autostart_in(&autostart, true, BackgroundServiceMode::SystemTray, exe)
            .expect("create desktop entry");
        let file = autostart.join(LINUX_AUTOSTART_FILE);
        assert!(file.is_file());
        let content = fs::read_to_string(&file).expect("read desktop entry");
        assert!(content.contains("--tray"));

        apply_linux_autostart_in(&autostart, false, BackgroundServiceMode::SystemTray, exe)
            .expect("remove desktop entry");
        assert!(!file.exists());

        // Removing again when already absent is a no-op.
        apply_linux_autostart_in(&autostart, false, BackgroundServiceMode::SystemTray, exe)
            .expect("idempotent remove");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn start_at_login_exe_prefers_appimage_when_present() {
        let appimage = "/home/user/AppImages/zinc.appimage";
        let resolved = resolve_start_at_login_exe_with(Some("  /home/user/AppImages/zinc.appimage  "), || {
            Ok(PathBuf::from("/tmp/.mount_zinc123/usr/bin/zinc-gpui"))
        })
        .expect("resolve with APPIMAGE");
        assert_eq!(resolved, PathBuf::from(appimage));

        let fallback = resolve_start_at_login_exe_with(Some("   "), || {
            Ok(PathBuf::from("/usr/bin/zinc-gpui"))
        })
        .expect("fallback on blank APPIMAGE");
        assert_eq!(fallback, PathBuf::from("/usr/bin/zinc-gpui"));

        let none = resolve_start_at_login_exe_with(None, || {
            Ok(PathBuf::from("/usr/bin/zinc-gpui"))
        })
        .expect("fallback on missing APPIMAGE");
        assert_eq!(none, PathBuf::from("/usr/bin/zinc-gpui"));
    }

    #[test]
    fn macos_plist_generation_and_xml_escaping() {
        let exe = Path::new("/Applications/Zinc & Co/Zinc's <App> \"v1\"/zinc-gpui");
        let plist = macos_launch_agent_plist(exe, BackgroundServiceMode::HeadlessDaemon);
        assert!(plist.contains("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(plist.contains("<string>org.zinc.app.service</string>"));
        assert!(plist.contains(
            "<string>/Applications/Zinc &amp; Co/Zinc&apos;s &lt;App&gt; &quot;v1&quot;/zinc-gpui</string>"
        ));
        assert!(plist.contains("<string>--serve</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(plist.contains("<key>KeepAlive</key>\n  <false/>"));

        let tray = macos_launch_agent_plist(
            Path::new("/Applications/Zinc.app/Contents/MacOS/zinc-gpui"),
            BackgroundServiceMode::SystemTray,
        );
        assert!(tray.contains("<string>--tray</string>"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn macos_launch_agent_create_and_remove_in_temp_dir() {
        let dir = TempDir::new("macos-plist");
        let agents = dir.path.join("LaunchAgents");
        let exe = Path::new("/Applications/Zinc.app/Contents/MacOS/zinc-gpui");

        apply_macos_launch_agent_in(&agents, true, BackgroundServiceMode::HeadlessDaemon, exe)
            .expect("create plist");
        let file = agents.join(MACOS_LAUNCH_AGENT_FILE);
        assert!(file.is_file());
        let content = fs::read_to_string(&file).expect("read plist");
        assert!(content.contains("<string>--serve</string>"));

        apply_macos_launch_agent_in(&agents, false, BackgroundServiceMode::HeadlessDaemon, exe)
            .expect("remove plist");
        assert!(!file.exists());

        // Removing again when already absent is a no-op.
        apply_macos_launch_agent_in(&agents, false, BackgroundServiceMode::HeadlessDaemon, exe)
            .expect("idempotent remove");
    }

    #[test]
    fn windows_run_registry_value_formatting() {
        let exe = Path::new(r"C:\Program Files\Zinc\zinc-gpui.exe");
        assert_eq!(
            windows_run_registry_value(exe, BackgroundServiceMode::HeadlessDaemon),
            r#""C:\Program Files\Zinc\zinc-gpui.exe" --serve"#
        );
        assert_eq!(
            windows_run_registry_value(exe, BackgroundServiceMode::SystemTray),
            r#""C:\Program Files\Zinc\zinc-gpui.exe" --tray"#
        );
        assert_eq!(
            windows_run_registry_value(exe, BackgroundServiceMode::Off),
            r#""C:\Program Files\Zinc\zinc-gpui.exe" --serve"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_picker_window_counts_as_open_until_it_closes() {
        spawn_detached(Path::new("/bin/sh"), &["-c", "sleep 0.5"]).expect("start");
        assert!(open_child_windows() > 0);
        let deadline = Instant::now() + Duration::from_secs(20);
        while open_child_windows() > 0 {
            assert!(Instant::now() < deadline, "the closed window still counts");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cite_spawn_debounce_allows_after_1500ms() {
        let last = AtomicU64::new(0);
        assert!(claim_debounce_slot(0, CITE_SPAWN_DEBOUNCE_MS, &last).is_some());
        assert!(claim_debounce_slot(100, CITE_SPAWN_DEBOUNCE_MS, &last).is_none());
        assert!(claim_debounce_slot(1_499, CITE_SPAWN_DEBOUNCE_MS, &last).is_none());
        assert!(claim_debounce_slot(1_500, CITE_SPAWN_DEBOUNCE_MS, &last).is_some());
        assert!(claim_debounce_slot(2_500, CITE_SPAWN_DEBOUNCE_MS, &last).is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn is_desktop_app_running_handles_closed_daemon_and_desktop_app() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};
        use zn_connector::connector::session::SessionManager;

        use crate::connector_server::{
            ConnectorServerConfig, ConnectorServerHandle, UiSelectionState,
        };

        // 1. Port 0 and closed ephemeral port return false.
        assert!(!is_desktop_app_running(0));
        let unused_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let closed_port = unused_listener.local_addr().expect("local addr").port();
        drop(unused_listener);
        assert!(!is_desktop_app_running(closed_port));

        // 2. Mock `--serve` daemon role endpoint returns false.
        let daemon_listener = TcpListener::bind("127.0.0.1:0").expect("bind daemon mock");
        let daemon_port = daemon_listener.local_addr().expect("local addr").port();
        let daemon_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = daemon_listener.accept() {
                let line = read_request_line(&mut stream);
                assert!(line.starts_with("GET /api/internal/role "), "got: {line}");
                let body = r#"{"role":"daemon","pid":42}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        assert!(!is_desktop_app_running(daemon_port));
        daemon_thread.join().expect("join daemon mock");

        // 3. Mock full Desktop app role endpoint returns true.
        let app_listener = TcpListener::bind("127.0.0.1:0").expect("bind app mock");
        let app_port = app_listener.local_addr().expect("local addr").port();
        let app_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = app_listener.accept() {
                let line = read_request_line(&mut stream);
                assert!(line.starts_with("GET /api/internal/role "), "got: {line}");
                let body = r#"{"role":"app","pid":99}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        assert!(is_desktop_app_running(app_port));
        app_thread.join().expect("join app mock");

        // 4. End-to-end check against real ConnectorServerHandle in daemon vs desktop mode.
        let ui = Arc::new(UiSelectionState::new());
        let mut server = ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: false,
                retry_preferred: false,
                db_path: None,
            },
            Arc::new(Mutex::new(Vec::new())),
            Arc::clone(&ui),
            Arc::new(SessionManager::new()),
        )
        .expect("start local connector server");
        let port = server.port();

        // A server that just started opens its library first, which can take longer than one
        // probe waits when all tests run at once.
        let deadline = Instant::now() + Duration::from_secs(20);
        while port_owner(port).is_none() && Instant::now() < deadline {}
        assert!(is_desktop_app_running(port));
        ui.set_is_daemon(true);
        assert!(!is_desktop_app_running(port));
        ui.set_is_daemon(false);
        assert!(is_desktop_app_running(port));
        server.stop();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_request_line(stream: &mut TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = [0u8; 1024];
        let mut out = Vec::new();
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if out.windows(4).any(|w| w == b"\r\n\r\n") || out.len() >= 4096 {
                break;
            }
        }
        String::from_utf8_lossy(&out)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn request_daemon_handoff_handles_daemon_app_and_closed_port() {
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        // 1. Closed port returns false immediately.
        let unused_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let closed_port = unused_listener.local_addr().expect("local addr").port();
        drop(unused_listener);
        assert!(!request_daemon_handoff(closed_port));

        // 2. Role "app" must NOT receive POST /api/internal/handoff and returns false.
        let app_listener = TcpListener::bind("127.0.0.1:0").expect("bind app mock");
        let app_port = app_listener.local_addr().expect("local addr").port();
        let app_handoff_called = Arc::new(AtomicBool::new(false));
        let app_handoff_flag = Arc::clone(&app_handoff_called);
        let app_thread = std::thread::spawn(move || {
            let _ = app_listener.set_nonblocking(false);
            if let Ok((mut stream, _)) = app_listener.accept() {
                let line = read_request_line(&mut stream);
                assert!(line.starts_with("GET /api/internal/role "), "got: {line}");
                let body = r#"{"role":"app"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
            let _ = app_listener.set_nonblocking(true);
            if let Ok((mut stream, _)) = app_listener.accept() {
                let line = read_request_line(&mut stream);
                if line.contains("/api/internal/handoff") {
                    app_handoff_flag.store(true, Ordering::SeqCst);
                }
            }
        });
        assert!(!request_daemon_handoff(app_port));
        app_thread.join().expect("join app mock");
        assert!(!app_handoff_called.load(Ordering::SeqCst));

        // 3. Role "daemon" receives POST /api/internal/handoff and closes listener -> returns true.
        let daemon_listener = TcpListener::bind("127.0.0.1:0").expect("bind daemon mock");
        let daemon_port = daemon_listener.local_addr().expect("local addr").port();
        let daemon_handoff_called = Arc::new(AtomicBool::new(false));
        let daemon_handoff_flag = Arc::clone(&daemon_handoff_called);
        let daemon_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = daemon_listener.accept() {
                let line = read_request_line(&mut stream);
                assert!(line.starts_with("GET /api/internal/role "), "got: {line}");
                let body = r#"{"role": "daemon"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
            if let Ok((mut stream, _)) = daemon_listener.accept() {
                let line = read_request_line(&mut stream);
                assert!(
                    line.starts_with("POST /api/internal/handoff "),
                    "got: {line}"
                );
                daemon_handoff_flag.store(true, Ordering::SeqCst);
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
            // Drop daemon_listener so port stops accepting connections.
            drop(daemon_listener);
        });
        assert!(request_daemon_handoff(daemon_port));
        daemon_thread.join().expect("join daemon mock");
        assert!(daemon_handoff_called.load(Ordering::SeqCst));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn normalize_dialog_kind_maps_all_known_variants() {
        assert_eq!(normalize_dialog_kind("citation"), "citation");
        assert_eq!(normalize_dialog_kind("Citation"), "citation");
        assert_eq!(normalize_dialog_kind("docPrefs"), "prefs");
        assert_eq!(normalize_dialog_kind("DocPrefs"), "prefs");
        assert_eq!(normalize_dialog_kind("prefs"), "prefs");
        assert_eq!(normalize_dialog_kind("bibliography"), "bibliography");
        assert_eq!(normalize_dialog_kind("Bibliography"), "bibliography");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn signal_daemon_handoff_signals_daemon_without_waiting_and_ignores_app() {
        use std::sync::{Arc, Mutex};
        use zn_connector::connector::session::SessionManager;

        use crate::connector_server::{
            ConnectorServerConfig, ConnectorServerHandle, UiSelectionState,
        };

        let ui = Arc::new(UiSelectionState::new());
        let mut server = ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: false,
                retry_preferred: false,
                db_path: None,
            },
            Arc::new(Mutex::new(Vec::new())),
            Arc::clone(&ui),
            Arc::new(SessionManager::new()),
        )
        .expect("start local connector server");
        let port = server.port();

        // App role must be ignored.
        assert!(!signal_daemon_handoff(port));
        assert!(!ui.handoff_requested());

        // Daemon role receives the handoff signal and returns immediately even while still running.
        ui.set_is_daemon(true);
        let started = Instant::now();
        assert!(signal_daemon_handoff(port));
        assert!(ui.handoff_requested());
        assert!(
            started.elapsed() < Duration::from_millis(1_200),
            "signal_daemon_handoff should not block waiting for port close"
        );

        server.stop();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn remote_daemon_dialog_poll_and_answer_roundtrip() {
        use std::sync::{Arc, Mutex};
        use zn_connector::connector::session::SessionManager;
        use zn_zport::integration::{DialogKind, PendingDialogInfo};

        use crate::connector_server::{
            ConnectorServerConfig, ConnectorServerHandle, UiSelectionState,
        };

        let ui = Arc::new(UiSelectionState::new());
        let mut server = ConnectorServerHandle::start_with_shared(
            ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: false,
                retry_preferred: false,
                db_path: None,
            },
            Arc::new(Mutex::new(Vec::new())),
            Arc::clone(&ui),
            Arc::new(SessionManager::new()),
        )
        .expect("start local connector server");
        let port = server.port();

        let slot = crate::api_routes::integration::slot_for(&ui);
        {
            let mut shared = slot.lock().unwrap();
            let now = crate::api_routes::integration::now_ms();
            shared
                .state
                .exec_command("setDocPrefs", now)
                .expect("start integration transaction");
            shared.state.pending_dialog = Some(PendingDialogInfo {
                id: "dlg12345".to_owned(),
                kind: DialogKind::DocPrefs,
                payload: serde_json::json!({ "style": "apa", "isNew": true }),
                secret: "sec9876543210abcdef12345".to_owned(),
                created_at_ms: now,
            });
        }

        // Must ignore non-daemon servers.
        assert!(poll_remote_daemon_dialog(port).is_none());

        // Daemon server exposes the pending dialog with normalized kind ("docPrefs" -> "prefs").
        ui.set_is_daemon(true);
        let polled = poll_remote_daemon_dialog(port).expect("expected pending daemon dialog");
        assert_eq!(polled.id, "dlg12345");
        assert_eq!(polled.secret, "sec9876543210abcdef12345");
        assert_eq!(polled.kind, "prefs");
        assert_eq!(polled.payload["style"], "apa");

        // Input validation guards.
        assert!(answer_remote_daemon_dialog(0, "dlg12345", "sec", None).is_err());
        assert!(answer_remote_daemon_dialog(port, "", "sec", None).is_err());
        assert!(answer_remote_daemon_dialog(port, "../bad", "sec", None).is_err());

        // Wrong secret must be rejected with an error and leave the dialog open.
        assert!(answer_remote_daemon_dialog(port, "dlg12345", "wrong-secret", None).is_err());
        assert!(poll_remote_daemon_dialog(port).is_some());

        // Correct secret answers the dialog and advances the integration state machine.
        answer_remote_daemon_dialog(port, "dlg12345", "sec9876543210abcdef12345", None)
            .expect("answer remote daemon dialog");
        assert!(poll_remote_daemon_dialog(port).is_none());
        {
            let shared = slot.lock().unwrap();
            assert!(
                shared.parked.is_some(),
                "answering remote daemon dialog should park the next word-processor command"
            );
        }

        server.stop();
    }

    #[test]
    fn closed_loopback_port_handoff_and_app_probes_fail_fast() {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let closed_port = probe.local_addr().expect("local addr").port();
        drop(probe);

        let t0 = Instant::now();
        assert!(!signal_daemon_handoff(closed_port));
        assert!(!is_desktop_app_running(closed_port));
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(350),
            "closed loopback probes must fail fast without 750ms Windows SYN timeout (took {elapsed:?})"
        );
    }
}
