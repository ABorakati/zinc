//! Cross-platform Word add-in & browser connector (Chrome / Edge / Chromium / Firefox)
//! integration status, installation, and extension-folder helpers.
//!
//! Ported from `core/src/integrations/api.ts` for Bun-free native execution across
//! Windows, macOS, and Linux:
//! - `GET  /api/integrations`                     -> [`IntegrationsStatus`]
//! - `POST /api/integrations/word/install|uninstall`
//! - `POST /api/integrations/chrome/install|uninstall`
//! - `POST /api/integrations/chrome/open`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zn_base::types::{ApiRequest, ApiResponse};

/// Published / unpacked Chromium extension ID for the Zinc browser connector.
pub const CONNECTOR_EXTENSION_ID: &str = "pakgagonakcalfbmckaolkpidcojacaf";

#[cfg(target_os = "windows")]
const WORD_ADDIN_KEY: &str = r"HKCU\Software\Microsoft\Office\Word\Addins\ZoteroNext.WordAddIn";
#[cfg(target_os = "windows")]
const CHROME_HOST_KEY: &str =
    r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.zotero_next.connector_host";
#[cfg(target_os = "windows")]
const EDGE_HOST_KEY: &str =
    r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.zotero_next.connector_host";

#[cfg(all(not(target_os = "windows"), not(target_arch = "wasm32")))]
const UNSUPPORTED_WORD_MSG: &str =
    "unsupported_word: The native Word COM add-in is only available on Windows; use the cross-platform Office.js add-in via /api/cite/*.";

/// Word add-in installation and runtime status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordIntegrationStatus {
    pub installed: bool,
    pub available: bool,
    pub word_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Browser connector (Chrome / Edge / Chromium) native messaging host and extension status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeIntegrationStatus {
    pub host_installed: bool,
    pub available: bool,
    pub extension_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    pub chrome_found: bool,
    pub edge_found: bool,
    pub chrome_host: bool,
    pub edge_host: bool,
}

/// Top-level response payload for `GET /api/integrations` (matches `core/src/integrations/api.ts`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationsStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<bool>,
    pub word: WordIntegrationStatus,
    pub chrome: ChromeIntegrationStatus,
}

/// Actionable startup reminder when Zinc's Word add-in and/or Zinc Browser Connector is not yet installed.
///
/// Never prompts for the official Zotero web connector — users who prefer the official Zotero
/// Connector can use it directly over port `:23119` without installing Zinc's host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorSetupNotice {
    /// True on Windows when Zinc's Microsoft Word COM add-in is not registered.
    pub word_missing: bool,
    /// True when the Zinc Browser Connector native messaging host is not installed.
    pub browser_missing: bool,
    /// True when Zinc's Word add-in installer & DLL are present for 1-click installation.
    pub word_available: bool,
    /// True when the Zinc Browser Connector installer/extension files are present for 1-click installation.
    pub browser_available: bool,
}

impl ConnectorSetupNotice {
    pub fn title(&self) -> &'static str {
        match (self.word_missing, self.browser_missing) {
            (true, true) => "Zinc Word add-in & Zinc Browser Connector not installed",
            (true, false) => "Zinc Microsoft Word add-in not installed",
            (false, true) => "Zinc Browser Connector not installed",
            (false, false) => "Zinc connectors ready",
        }
    }

    pub fn description(&self) -> &'static str {
        match (self.word_missing, self.browser_missing) {
            (true, true) => {
                "Install Zinc's Microsoft Word add-in and Zinc Browser Connector to cite while writing and save papers even while Zinc is closed."
            }
            (true, false) => {
                "Install Zinc's Microsoft Word add-in to insert Zotero-compatible citations and bibliographies directly in Word."
            }
            (false, true) => {
                "Install the Zinc Browser Connector to save articles and PDFs from Chrome, Edge, or Firefox straight into Zinc — even while Zinc is closed."
            }
            (false, false) => "",
        }
    }
}

/// Evaluate whether a startup reminder should be displayed for missing **Zinc** connectors
/// (never prompts to install the official Zotero web connector).
///
/// On Windows, checks both Zinc's Microsoft Word COM add-in and the Zinc Browser Connector host.
/// On Linux and macOS (where LibreOffice/WordCraft connect directly over `:23116` without a Word
/// COM add-in), checks the Zinc Browser Connector.
pub fn detect_missing_connectors(
    status: &IntegrationsStatus,
    is_windows: bool,
) -> Option<ConnectorSetupNotice> {
    if status.unsupported == Some(true) {
        return None;
    }
    let word_missing = is_windows && !status.word.installed;
    let browser_missing = !status.chrome.host_installed;
    if !word_missing && !browser_missing {
        return None;
    }
    Some(ConnectorSetupNotice {
        word_missing,
        browser_missing,
        word_available: is_windows && status.word.available,
        browser_available: status.chrome.available,
    })
}

/// Host-platform wrapper around [`detect_missing_connectors`].
pub fn detect_missing_connectors_for_host(
    status: &IntegrationsStatus,
) -> Option<ConnectorSetupNotice> {
    detect_missing_connectors(status, cfg!(target_os = "windows"))
}

#[cfg(not(target_arch = "wasm32"))]
mod native_impl {
    use super::*;

#[derive(Debug, Clone)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct IntegrationPaths {
    word_install: PathBuf,
    word_uninstall: PathBuf,
    word_built: PathBuf,
    host_install: PathBuf,
    host_uninstall: PathBuf,
    host_exe: PathBuf,
    extension_dir: PathBuf,
}

/// Locate the repository root containing `word/` and `connector-host/`.
pub fn default_integrations_repo() -> PathBuf {
    if let Ok(env_repo) = std::env::var("ZN_REPO") {
        let trimmed = env_repo.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    let has_scripts = |dir: &Path| {
        dir.join("word").join("install.ps1").is_file()
            || dir.join("connector").join("install.ps1").is_file()
            || dir.join("connector-host").join("install.ps1").is_file()
    };

    // Prefer the installed app directory (Velopack / packaged builds place `word/` and `connector/`
    // right beside `zinc-gpui.exe`) before falling back to dev checkouts.
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(6) {
            if has_scripts(anc) {
                return anc.to_path_buf();
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(6) {
            if has_scripts(anc) {
                return anc.to_path_buf();
            }
        }
    }

    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    if has_scripts(&manifest_root) {
        return manifest_root;
    }

    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed).join("zotero-next");
            if has_scripts(&candidate) {
                return candidate;
            }
        }
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn integration_paths(repo: &Path) -> IntegrationPaths {
    let packaged_ext = repo.join("connector").join("extension");
    let sibling_ext = repo
        .join("..")
        .join("zotero-next-connector")
        .join("build")
        .join("manifestv3");
    let local_ext = repo.join("connector").join("build").join("manifestv3");
    let extension_dir = if packaged_ext.join("manifest.json").is_file() {
        packaged_ext
    } else if local_ext.join("manifest.json").is_file() {
        local_ext
    } else if sibling_ext.exists() || !local_ext.exists() {
        sibling_ext
    } else {
        local_ext
    };

    let host_bin = if cfg!(target_os = "windows") {
        "zotero-next-host.exe"
    } else {
        "zotero-next-host"
    };

    // Support both the packaged Velopack layout (`word/addin/ZoteroNextWord.dll`,
    // `connector/{install.ps1,uninstall.ps1,zotero-next-host.exe}`) and the dev repo layout.
    let packaged_word_dll = repo.join("word").join("addin").join("ZoteroNextWord.dll");
    let dev_word_dll = repo
        .join("word")
        .join("dist")
        .join("addin")
        .join("ZoteroNextWord.dll");
    let word_built = if packaged_word_dll.is_file() {
        packaged_word_dll
    } else {
        dev_word_dll
    };

    let packaged_host_dir = repo.join("connector");
    let dev_host_dir = repo.join("connector-host");
    let use_packaged_host = packaged_host_dir.join("install.ps1").is_file()
        || packaged_host_dir.join(host_bin).is_file();
    let (host_install, host_uninstall, host_exe) = if use_packaged_host {
        (
            packaged_host_dir.join("install.ps1"),
            packaged_host_dir.join("uninstall.ps1"),
            packaged_host_dir.join(host_bin),
        )
    } else {
        (
            dev_host_dir.join("install.ps1"),
            dev_host_dir.join("uninstall.ps1"),
            dev_host_dir.join("dist").join(host_bin),
        )
    };

    IntegrationPaths {
        word_install: repo.join("word").join("install.ps1"),
        word_uninstall: repo.join("word").join("uninstall.ps1"),
        word_built,
        host_install,
        host_uninstall,
        host_exe,
        extension_dir,
    }
}

#[cfg(target_os = "windows")]
fn run_hidden(program: &str, args: &[&str]) -> (i32, String) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    match Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(out) => {
            let code = out.status.code().unwrap_or(-1);
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            if !out.stderr.is_empty() {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(&String::from_utf8_lossy(&out.stderr));
            }
            (code, combined.trim().to_owned())
        }
        Err(e) => (-1, e.to_string()),
    }
}

#[cfg(target_os = "windows")]
fn reg_key_exists(key: &str) -> bool {
    let (code, _) = run_hidden("reg", &["query", key]);
    code == 0
}

#[cfg(target_os = "windows")]
fn is_word_running() -> bool {
    let (_, out) = run_hidden("tasklist", &["/FI", "IMAGENAME eq WINWORD.EXE", "/NH"]);
    out.to_ascii_uppercase().contains("WINWORD.EXE")
}

#[cfg(target_os = "windows")]
fn run_powershell(script: &Path) -> (i32, String) {
    let script_str = script.to_string_lossy().into_owned();
    run_hidden(
        "powershell.exe",
        &[
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script_str,
        ],
    )
}

#[cfg(target_os = "windows")]
fn find_browser_exe(browser: &str) -> Option<PathBuf> {
    let (vendor, product, exe) = match browser {
        "edge" => ("Microsoft", "Edge", "msedge.exe"),
        _ => ("Google", "Chrome", "chrome.exe"),
    };
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_owned());
    let pfx86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| r"C:\Program Files (x86)".to_owned());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();

    let candidates = [
        PathBuf::from(pf)
            .join(vendor)
            .join(product)
            .join("Application")
            .join(exe),
        PathBuf::from(pfx86)
            .join(vendor)
            .join(product)
            .join("Application")
            .join(exe),
        PathBuf::from(local)
            .join(vendor)
            .join(product)
            .join("Application")
            .join(exe),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(target_os = "macos")]
fn find_browser_exe(browser: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match browser {
        "edge" => &["/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
        "firefox" => &["/Applications/Firefox.app/Contents/MacOS/firefox"],
        _ => &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ],
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn find_browser_exe(browser: &str) -> Option<PathBuf> {
    let candidates: &[&str] = match browser {
        "edge" => &["/usr/bin/microsoft-edge", "/usr/bin/microsoft-edge-stable"],
        "firefox" => &["/usr/bin/firefox", "/snap/bin/firefox"],
        _ => &[
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
        ],
    };
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

#[cfg(not(target_os = "windows"))]
fn native_host_manifest_exists(browser: &str) -> bool {
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    let h = PathBuf::from(home);
    let host_file = "com.zotero_next.connector_host.json";
    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = match browser {
        "edge" => vec![h.join("Library/Application Support/Microsoft Edge/NativeMessagingHosts").join(host_file)],
        _ => vec![
            h.join("Library/Application Support/Google/Chrome/NativeMessagingHosts").join(host_file),
            h.join("Library/Application Support/Chromium/NativeMessagingHosts").join(host_file),
        ],
    };
    #[cfg(not(target_os = "macos"))]
    let candidates: Vec<PathBuf> = match browser {
        "edge" => vec![h.join(".config/microsoft-edge/NativeMessagingHosts").join(host_file)],
        _ => vec![
            h.join(".config/google-chrome/NativeMessagingHosts").join(host_file),
            h.join(".config/chromium/NativeMessagingHosts").join(host_file),
        ],
    };
    candidates.iter().any(|p| p.is_file())
}

#[cfg(target_os = "windows")]
fn tail_lines(s: &str) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(4);
    let joined = lines[start..].join(" · ");
    joined.chars().take(400).collect()
}

/// Probe current Word add-in and browser connector integration status for the host OS.
pub fn integrations_status() -> IntegrationsStatus {
    integrations_status_for_repo(&default_integrations_repo())
}

/// Probe integration status relative to an explicit repository root directory.
pub fn integrations_status_for_repo(repo: &Path) -> IntegrationsStatus {
    let p = integration_paths(repo);
    let ext_dir_str = p.extension_dir.to_string_lossy().into_owned();

    #[cfg(target_os = "windows")]
    {
        let word_installed = reg_key_exists(WORD_ADDIN_KEY);
        let chrome_host = reg_key_exists(CHROME_HOST_KEY);
        let edge_host = reg_key_exists(EDGE_HOST_KEY);
        let word_running = is_word_running();
        let chrome_found = find_browser_exe("chrome").is_some();
        let edge_found = find_browser_exe("edge").is_some();
        let host_installed = (chrome_host || !chrome_found)
            && (edge_host || !edge_found)
            && (chrome_host || edge_host);

        let word_avail = p.word_install.is_file() && p.word_built.is_file();
        let chrome_avail = p.host_install.is_file()
            && p.host_exe.is_file()
            && p.extension_dir.join("manifest.json").is_file();

        IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: word_installed,
                available: word_avail,
                word_running,
                problem: if word_avail {
                    None
                } else {
                    Some(format!(
                        "The add-in is not built ({}); run word\\build.ps1 in the repo.",
                        p.word_built.display()
                    ))
                },
            },
            chrome: ChromeIntegrationStatus {
                host_installed,
                available: chrome_avail,
                extension_dir: ext_dir_str,
                problem: if chrome_avail {
                    None
                } else {
                    Some("The connector or its helper is not built (connector-host\\dist, zotero-next-connector\\build).".to_owned())
                },
                chrome_found,
                edge_found,
                chrome_host,
                edge_host,
            },
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let chrome_found = find_browser_exe("chrome").is_some();
        let edge_found = find_browser_exe("edge").is_some();
        let firefox_found = find_browser_exe("firefox").is_some();
        let chrome_host = native_host_manifest_exists("chrome");
        let edge_host = native_host_manifest_exists("edge");
        let host_installed = (chrome_host || !chrome_found)
            && (edge_host || !edge_found)
            && (chrome_host || edge_host);
        let chrome_avail = p.extension_dir.join("manifest.json").is_file();
        let chrome_problem = if chrome_avail {
            None
        } else if !chrome_found && !edge_found && !firefox_found {
            Some("No supported browser (Chrome, Chromium, Edge, or Firefox) was detected.".to_owned())
        } else {
            Some("The browser connector extension is not built (zotero-next-connector/build/manifestv3).".to_owned())
        };

        IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: false,
                available: false,
                word_running: false,
                problem: Some(UNSUPPORTED_WORD_MSG.to_owned()),
            },
            chrome: ChromeIntegrationStatus {
                host_installed,
                available: chrome_avail,
                extension_dir: ext_dir_str,
                problem: chrome_problem,
                chrome_found,
                edge_found,
                chrome_host,
                edge_host,
            },
        }
    }
}

/// Dispatch `/api/integrations` and `/api/integrations/{word|chrome}/{install|uninstall|open}`.
pub fn handle_integrations_api(req: &ApiRequest) -> Option<ApiResponse> {
    let path = req.path.as_str();
    if path != "/api/integrations" && !path.starts_with("/api/integrations/") {
        return None;
    }

    let rest = path
        .strip_prefix("/api/integrations")
        .unwrap_or("")
        .trim_matches('/');
    let parts: Vec<&str> = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split('/').filter(|s| !s.is_empty()).collect()
    };

    let method = req.method.to_ascii_uppercase();
    if parts.is_empty() {
        if method != "GET" {
            return Some(json_resp(405, &json!({ "error": "method not allowed" })));
        }
        return Some(json_resp(200, &integrations_status()));
    }

    if method != "POST" || parts.len() != 2 {
        return Some(json_resp(404, &json!({ "error": "not found" })));
    }

    let (what, action) = (parts[0], parts[1]);
    let repo = default_integrations_repo();
    let p = integration_paths(&repo);

    match (what, action) {
        ("word", "install" | "uninstall") => handle_word_action(action, &p),
        ("chrome", "install" | "uninstall") => handle_chrome_action(action, &p),
        ("chrome", "open") => handle_chrome_open(req, &p),
        _ => Some(json_resp(404, &json!({ "error": "not found" }))),
    }
}

fn handle_word_action(action: &str, p: &IntegrationPaths) -> Option<ApiResponse> {
    #[cfg(target_os = "windows")]
    {
        if is_word_running() {
            return Some(json_resp(
                409,
                &json!({ "error": "Close Microsoft Word first, then try again." }),
            ));
        }
        if action == "install" && !p.word_built.is_file() {
            return Some(json_resp(
                409,
                &json!({ "error": "The Word add-in is not built yet (run word\\build.ps1)." }),
            ));
        }
        let script = if action == "install" {
            &p.word_install
        } else {
            &p.word_uninstall
        };
        if !script.is_file() {
            return Some(json_resp(
                404,
                &json!({ "error": format!("Word {action} script not found: {}", script.display()) }),
            ));
        }
        let (code, out) = run_powershell(script);
        if code != 0 {
            return Some(json_resp(
                500,
                &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
            ));
        }
        Some(json_resp(
            200,
            &json!({ "ok": true, "status": integrations_status() }),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (action, p);
        Some(json_resp(
            501,
            &json!({ "error": UNSUPPORTED_WORD_MSG, "unsupported": true }),
        ))
    }
}

fn handle_chrome_action(action: &str, p: &IntegrationPaths) -> Option<ApiResponse> {
    #[cfg(target_os = "windows")]
    {
        if action == "install" && !p.host_exe.is_file() {
            return Some(json_resp(
                409,
                &json!({ "error": "The connector helper is not built yet (connector-host)." }),
            ));
        }
        let script = if action == "install" {
            &p.host_install
        } else {
            &p.host_uninstall
        };
        if !script.is_file() {
            return Some(json_resp(
                404,
                &json!({ "error": format!("Connector {action} script not found: {}", script.display()) }),
            ));
        }
        let (code, out) = run_powershell(script);
        if code != 0 {
            return Some(json_resp(
                500,
                &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
            ));
        }
        Some(json_resp(
            200,
            &json!({ "ok": true, "status": integrations_status() }),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (action, p);
        Some(json_resp(
            501,
            &json!({
                "error": "Automated native messaging host scripts are Windows-only; load the unpacked extension directory manually.",
                "unsupported": true
            }),
        ))
    }
}

fn handle_chrome_open(req: &ApiRequest, p: &IntegrationPaths) -> Option<ApiResponse> {
    let asked = req.query.get("browser").map(String::as_str);
    let browser = if asked == Some("edge")
        || (asked != Some("chrome") && find_browser_exe("chrome").is_none())
    {
        "edge"
    } else {
        "chrome"
    };

    let exe = find_browser_exe(browser);
    if let Some(ref bin) = exe {
        let _ = Command::new(bin)
            .arg(format!("{browser}://extensions"))
            .spawn();
    }

    if p.extension_dir.exists() {
        #[cfg(target_os = "windows")]
        {
            let win_path = p.extension_dir.to_string_lossy().replace('/', "\\");
            let _ = Command::new("explorer.exe").arg(win_path).spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("open").arg(&p.extension_dir).spawn();
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            let _ = Command::new("xdg-open").arg(&p.extension_dir).spawn();
        }
    }

    let opened = exe.is_some();
    Some(json_resp(
        200,
        &json!({
            "ok": true,
            "browser": browser,
            "opened": opened,
            "chromeOpened": opened,
            "extensionDir": p.extension_dir.to_string_lossy(),
        }),
    ))
}
/// Install or reinstall the Microsoft Word add-in directly (Windows) and return refreshed status.
pub fn install_word_addin() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_word_action_direct("install", &p)
}

/// Uninstall the Microsoft Word add-in directly (Windows) and return refreshed status.
pub fn uninstall_word_addin() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_word_action_direct("uninstall", &p)
}

/// Install or reinstall the Browser Connector native messaging host (Windows) and return refreshed status.
pub fn install_browser_connector() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_chrome_action_direct("install", &p)
}

/// Uninstall the Browser Connector native messaging host (Windows) and return refreshed status.
pub fn uninstall_browser_connector() -> Result<IntegrationsStatus, String> {
    let p = integration_paths(&default_integrations_repo());
    run_chrome_action_direct("uninstall", &p)
}

fn run_word_action_direct(action: &str, p: &IntegrationPaths) -> Result<IntegrationsStatus, String> {
    let Some(resp) = handle_word_action(action, p) else {
        return Err("Word add-in action returned no response.".to_owned());
    };
    if resp.status == 200 {
        Ok(integrations_status())
    } else {
        let msg = serde_json::from_slice::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| format!("Word add-in {action} failed (HTTP {}).", resp.status));
        Err(msg)
    }
}

fn run_chrome_action_direct(
    action: &str,
    p: &IntegrationPaths,
) -> Result<IntegrationsStatus, String> {
    let Some(resp) = handle_chrome_action(action, p) else {
        return Err("Browser connector action returned no response.".to_owned());
    };
    if resp.status == 200 {
        Ok(integrations_status())
    } else {
        let msg = serde_json::from_slice::<Value>(&resp.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| {
                format!("Browser connector {action} failed (HTTP {}).", resp.status)
            });
        Err(msg)
    }
}
} // mod native_impl

#[cfg(not(target_arch = "wasm32"))]
pub use native_impl::{
    default_integrations_repo, handle_integrations_api, install_browser_connector,
    install_word_addin, integrations_status, integrations_status_for_repo,
    uninstall_browser_connector, uninstall_word_addin,
};

#[cfg(target_arch = "wasm32")]
pub fn install_word_addin() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn uninstall_word_addin() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn install_browser_connector() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn uninstall_browser_connector() -> Result<IntegrationsStatus, String> {
    Err("Desktop integrations are not available in browser WASM builds.".to_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn default_integrations_repo() -> PathBuf {
    PathBuf::new()
}

#[cfg(target_arch = "wasm32")]
pub fn integrations_status() -> IntegrationsStatus {
    IntegrationsStatus {
        unsupported: Some(true),
        word: WordIntegrationStatus {
            installed: false,
            available: false,
            word_running: false,
            problem: Some("Desktop integrations are not available in browser WASM builds.".to_owned()),
        },
        chrome: ChromeIntegrationStatus {
            host_installed: false,
            available: false,
            extension_dir: String::new(),
            problem: Some("Desktop integrations are not available in browser WASM builds.".to_owned()),
            chrome_found: false,
            edge_found: false,
            chrome_host: false,
            edge_host: false,
        },
    }
}

#[cfg(target_arch = "wasm32")]
pub fn integrations_status_for_repo(_repo: &Path) -> IntegrationsStatus {
    integrations_status()
}

#[cfg(target_arch = "wasm32")]
pub fn handle_integrations_api(req: &ApiRequest) -> Option<ApiResponse> {
    let path = req.path.as_str();
    if path != "/api/integrations" && !path.starts_with("/api/integrations/") {
        return None;
    }
    if path == "/api/integrations" && req.method.eq_ignore_ascii_case("GET") {
        return Some(json_resp(200, &integrations_status()));
    }
    Some(json_resp(
        501,
        &json!({
            "error": "Desktop integrations are not available in browser WASM builds.",
            "unsupported": true
        }),
    ))
}

fn json_resp<T: Serialize>(status: u16, value: &T) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_owned(),
        "application/json; charset=utf-8".to_owned(),
    );
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    ApiResponse {
        status,
        headers,
        body,
    }
}

/// Parse an [`IntegrationsStatus`] from raw JSON (helper for clients/tests).
pub fn parse_integrations_status(val: &Value) -> Result<IntegrationsStatus, serde_json::Error> {
    serde_json::from_value(val.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(word_installed: bool, word_avail: bool, host_installed: bool, chrome_avail: bool) -> IntegrationsStatus {
        IntegrationsStatus {
            unsupported: None,
            word: WordIntegrationStatus {
                installed: word_installed,
                available: word_avail,
                word_running: false,
                problem: None,
            },
            chrome: ChromeIntegrationStatus {
                host_installed,
                available: chrome_avail,
                extension_dir: String::new(),
                problem: None,
                chrome_found: true,
                edge_found: false,
                chrome_host: host_installed,
                edge_host: false,
            },
        }
    }

    #[test]
    fn detect_missing_connectors_covers_windows_and_unix() {
        let both_missing = detect_missing_connectors(&status(false, true, false, true), true)
            .expect("both missing on Windows");
        assert!(both_missing.word_missing && both_missing.browser_missing);
        assert!(both_missing.word_available && both_missing.browser_available);
        assert_eq!(
            both_missing.title(),
            "Zinc Word add-in & Zinc Browser Connector not installed"
        );

        let word_only = detect_missing_connectors(&status(false, true, true, true), true)
            .expect("word missing on Windows");
        assert!(word_only.word_missing && !word_only.browser_missing);
        assert_eq!(word_only.title(), "Zinc Microsoft Word add-in not installed");

        let browser_only = detect_missing_connectors(&status(true, true, false, true), true)
            .expect("browser missing on Windows");
        assert!(!browser_only.word_missing && browser_only.browser_missing);
        assert_eq!(browser_only.title(), "Zinc Browser Connector not installed");

        assert!(detect_missing_connectors(&status(true, true, true, true), true).is_none());

        // Non-Windows ignores the Windows-only Word COM add-in.
        let unix_browser = detect_missing_connectors(&status(false, false, false, false), false)
            .expect("browser missing on Linux/macOS");
        assert!(!unix_browser.word_missing && unix_browser.browser_missing);
        assert!(detect_missing_connectors(&status(false, false, true, false), false).is_none());
    }
}
