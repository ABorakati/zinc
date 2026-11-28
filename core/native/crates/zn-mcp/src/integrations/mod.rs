//! Word add-in and browser connector integration management API (`core/src/integrations/api.ts`).
//!
//! Pure routing and status logic is `wasm32-unknown-unknown` clean via [`IntegrationsHost`];
//! native process spawning and filesystem probing are gated under `#[cfg(not(target_arch = "wasm32"))]`.

use std::path::PathBuf;
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use serde_json::json;

use zn_base::error::CoreResult;
use zn_base::http::json_response;
use zn_base::types::{ApiRequest, ApiResponse};

pub const WORD_ADDIN_KEY: &str =
    r"HKCU\Software\Microsoft\Office\Word\Addins\ZoteroNext.WordAddIn";
pub const CHROME_HOST_KEY: &str =
    r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.zotero_next.connector_host";
pub const EDGE_HOST_KEY: &str =
    r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.zotero_next.connector_host";
pub const CONNECTOR_EXTENSION_ID: &str = "pakgagonakcalfbmckaolkpidcojacaf";
pub const UNSUPPORTED_MESSAGE: &str = "These integrations are only available on Windows.";

static PLATFORM_OVERRIDE: RwLock<Option<String>> = RwLock::new(None);
static REPO_OVERRIDE: RwLock<Option<String>> = RwLock::new(None);

/// Override the detected platform for tests; pass `None` to restore host detection.
pub fn set_integrations_platform(platform: Option<&str>) {
    let mut guard = PLATFORM_OVERRIDE.write().unwrap_or_else(|e| e.into_inner());
    *guard = platform.map(str::to_owned);
}

/// Override the checkout path holding `word/` and `connector-host/`.
pub fn set_integrations_repo(path: Option<&str>) {
    let mut guard = REPO_OVERRIDE.write().unwrap_or_else(|e| e.into_inner());
    *guard = path.map(str::to_owned);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordStatus {
    pub installed: bool,
    pub available: bool,
    pub word_running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeStatus {
    pub host_installed: bool,
    pub available: bool,
    pub extension_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    pub chrome_found: bool,
    pub edge_found: bool,
    pub chrome_host: bool,
    pub edge_host: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationsStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<bool>,
    pub word: WordStatus,
    pub chrome: ChromeStatus,
}

/// Host abstraction for OS platform, filesystem, environment, and subprocess invocation.
pub trait IntegrationsHost {
    fn platform(&self) -> String;
    fn file_exists(&self, path: &str) -> bool;
    fn run(&self, cmd: &[&str], timeout_ms: u64) -> CoreResult<(i32, String)>;
    fn spawn_detached(&self, cmd: &[&str]) -> CoreResult<()>;
    fn env_var(&self, name: &str) -> Option<String>;
    fn home_dir(&self) -> String;
}

/// Native host implementation using `std::process::Command`, `std::fs`, and `std::env`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeIntegrationsHost;

#[cfg(not(target_arch = "wasm32"))]
impl IntegrationsHost for NativeIntegrationsHost {
    fn platform(&self) -> String {
        if cfg!(target_os = "windows") {
            "win32".to_owned()
        } else if cfg!(target_os = "macos") {
            "darwin".to_owned()
        } else {
            "linux".to_owned()
        }
    }

    fn file_exists(&self, path: &str) -> bool {
        !path.is_empty() && std::path::Path::new(path).exists()
    }

    fn run(&self, cmd: &[&str], timeout_ms: u64) -> CoreResult<(i32, String)> {
        use std::io::Read;
        use std::process::Stdio;
        use std::time::{Duration, Instant};
        let Some((prog, args)) = cmd.split_first() else {
            return Err(zn_base::error::CoreError::InvalidInput("empty command".into()));
        };
        let mut command = std::process::Command::new(prog);
        command.args(args);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|e| zn_base::error::CoreError::Io(e.to_string()))?;
        fn drain<R: Read + Send + 'static>(r: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut buf);
                }
                buf
            })
        }
        let out_h = drain(child.stdout.take());
        let err_h = drain(child.stderr.take());

        let limit = if timeout_ms == 0 { 30_000 } else { timeout_ms };
        let deadline = Instant::now() + Duration::from_millis(limit);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(zn_base::error::CoreError::Io(format!(
                        "command timed out after {limit} ms: {}",
                        cmd.first().copied().unwrap_or("")
                    )));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => return Err(zn_base::error::CoreError::Io(e.to_string())),
            }
        };
        let stdout = out_h.join().unwrap_or_default();
        let stderr = err_h.join().unwrap_or_default();
        let mut combined = String::from_utf8_lossy(&stdout).into_owned();
        combined.push_str(&String::from_utf8_lossy(&stderr));
        Ok((status.code().unwrap_or(1), combined.trim().to_owned()))
    }

    fn spawn_detached(&self, cmd: &[&str]) -> CoreResult<()> {
        let Some((prog, args)) = cmd.split_first() else {
            return Ok(());
        };
        let mut command = std::process::Command::new(prog);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        let _ = command.spawn();
        Ok(())
    }

    fn env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|s| !s.is_empty())
    }

    fn home_dir(&self) -> String {
        if let Some(up) = self.env_var("USERPROFILE") {
            return up;
        }
        self.env_var("HOME").unwrap_or_default()
    }
}

/// Non-Windows/browser stub host for `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
#[derive(Debug, Default, Clone, Copy)]
pub struct WasmIntegrationsHost;

#[cfg(target_arch = "wasm32")]
impl IntegrationsHost for WasmIntegrationsHost {
    fn platform(&self) -> String {
        "wasm32".to_owned()
    }
    fn file_exists(&self, _path: &str) -> bool {
        false
    }
    fn run(&self, _cmd: &[&str], _timeout_ms: u64) -> CoreResult<(i32, String)> {
        Err(zn_base::error::CoreError::Unsupported(
            UNSUPPORTED_MESSAGE.into(),
        ))
    }
    fn spawn_detached(&self, _cmd: &[&str]) -> CoreResult<()> {
        Err(zn_base::error::CoreError::Unsupported(
            UNSUPPORTED_MESSAGE.into(),
        ))
    }
    fn env_var(&self, _name: &str) -> Option<String> {
        None
    }
    fn home_dir(&self) -> String {
        String::new()
    }
}

fn join_path(base: &str, segs: &[&str]) -> String {
    let mut p = PathBuf::from(base);
    for s in segs {
        p.push(s);
    }
    p.to_string_lossy().into_owned()
}

fn effective_platform(host: &dyn IntegrationsHost) -> String {
    if let Some(p) = PLATFORM_OVERRIDE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return p.clone();
    }
    host.platform()
}

fn effective_repo(host: &dyn IntegrationsHost) -> String {
    if let Some(r) = REPO_OVERRIDE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        return r.clone();
    }
    if let Some(env_repo) = host.env_var("ZN_REPO") {
        return env_repo;
    }
    let home = join_path(&host.home_dir(), &["zotero-next"]);
    if host.file_exists(&join_path(&home, &["word", "install.ps1"])) {
        return home;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(cwd) = std::env::current_dir() {
        let s = cwd.to_string_lossy().into_owned();
        if host.file_exists(&join_path(&s, &["word", "install.ps1"])) {
            return s;
        }
    }
    home
}

struct IntegrationPaths {
    word_install: String,
    word_uninstall: String,
    word_built: String,
    host_install: String,
    host_uninstall: String,
    host_exe: String,
    extension_dir: String,
}

fn build_paths(repo: &str) -> IntegrationPaths {
    IntegrationPaths {
        word_install: join_path(repo, &["word", "install.ps1"]),
        word_uninstall: join_path(repo, &["word", "uninstall.ps1"]),
        word_built: join_path(repo, &["word", "dist", "addin", "ZoteroNextWord.dll"]),
        host_install: join_path(repo, &["connector-host", "install.ps1"]),
        host_uninstall: join_path(repo, &["connector-host", "uninstall.ps1"]),
        host_exe: join_path(repo, &["connector-host", "dist", "zotero-next-host.exe"]),
        extension_dir: join_path(
            repo,
            &["..", "zotero-next-connector", "build", "manifestv3"],
        ),
    }
}

fn unsupported_status() -> IntegrationsStatus {
    IntegrationsStatus {
        unsupported: Some(true),
        word: WordStatus {
            installed: false,
            available: false,
            word_running: false,
            problem: Some(UNSUPPORTED_MESSAGE.to_owned()),
        },
        chrome: ChromeStatus {
            host_installed: false,
            available: false,
            extension_dir: String::new(),
            problem: Some(UNSUPPORTED_MESSAGE.to_owned()),
            chrome_found: false,
            edge_found: false,
            chrome_host: false,
            edge_host: false,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Browser {
    Chrome,
    Edge,
}

impl Browser {
    fn as_str(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
        }
    }
}

fn browser_exe(host: &dyn IntegrationsHost, browser: Browser) -> Option<String> {
    let (vendor, product, exe) = match browser {
        Browser::Chrome => ("Google", "Chrome", "chrome.exe"),
        Browser::Edge => ("Microsoft", "Edge", "msedge.exe"),
    };
    let pf = host
        .env_var("ProgramFiles")
        .unwrap_or_else(|| r"C:\Program Files".to_owned());
    let pf86 = host
        .env_var("ProgramFiles(x86)")
        .unwrap_or_else(|| r"C:\Program Files (x86)".to_owned());
    let local = host.env_var("LOCALAPPDATA").unwrap_or_default();
    for base in [pf, pf86, local] {
        let candidate = join_path(&base, &[vendor, product, "Application", exe]);
        if host.file_exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn reg_key_exists(host: &dyn IntegrationsHost, key: &str) -> bool {
    host.run(&["reg", "query", key], 10_000)
        .map(|(code, _)| code == 0)
        .unwrap_or(false)
}

fn is_word_running(host: &dyn IntegrationsHost) -> bool {
    host.run(
        &["tasklist", "/FI", "IMAGENAME eq WINWORD.EXE", "/NH"],
        10_000,
    )
    .map(|(_, out)| out.to_ascii_lowercase().contains("winword.exe"))
    .unwrap_or(false)
}

fn run_ps(host: &dyn IntegrationsHost, script: &str) -> CoreResult<(i32, String)> {
    host.run(
        &[
            "powershell.exe",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            script,
        ],
        120_000,
    )
}

fn tail_lines(s: &str) -> String {
    let lines: Vec<&str> = s
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(4);
    let joined = lines[start..].join(" · ");
    joined.chars().take(400).collect()
}

/// Inspect Word add-in and browser connector integration status.
pub fn integrations_status_with(host: &dyn IntegrationsHost) -> IntegrationsStatus {
    if effective_platform(host) != "win32" {
        return unsupported_status();
    }
    let repo = effective_repo(host);
    let p = build_paths(&repo);

    let word_installed = reg_key_exists(host, WORD_ADDIN_KEY);
    let chrome_host = reg_key_exists(host, CHROME_HOST_KEY);
    let edge_host = reg_key_exists(host, EDGE_HOST_KEY);
    let running = is_word_running(host);

    let chrome_found = browser_exe(host, Browser::Chrome).is_some();
    let edge_found = browser_exe(host, Browser::Edge).is_some();
    let host_installed =
        (chrome_host || !chrome_found) && (edge_host || !edge_found) && (chrome_host || edge_host);
    let word_avail = host.file_exists(&p.word_install) && host.file_exists(&p.word_built);
    let chrome_avail = host.file_exists(&p.host_install)
        && host.file_exists(&p.host_exe)
        && host.file_exists(&join_path(&p.extension_dir, &["manifest.json"]));

    IntegrationsStatus {
        unsupported: None,
        word: WordStatus {
            installed: word_installed,
            available: word_avail,
            word_running: running,
            problem: if word_avail {
                None
            } else {
                Some(format!(
                    "The add-in is not built ({}); run word\\build.ps1 in the repo.",
                    p.word_built
                ))
            },
        },
        chrome: ChromeStatus {
            host_installed,
            available: chrome_avail,
            extension_dir: p.extension_dir,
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

/// Handle `/api/integrations*` requests using an explicit [`IntegrationsHost`].
pub fn handle_integrations_api_with(
    req: &ApiRequest,
    host: &dyn IntegrationsHost,
) -> Option<ApiResponse> {
    if req.path != "/api/integrations" && !req.path.starts_with("/api/integrations/") {
        return None;
    }
    let parts: Vec<&str> = req
        .path
        .split('/')
        .filter(|s| !s.is_empty())
        .skip(2)
        .collect();
    let method = req.method.to_ascii_uppercase();

    if effective_platform(host) != "win32" && method == "POST" && parts.len() == 2 {
        return Some(json_response(
            501,
            &json!({ "error": UNSUPPORTED_MESSAGE, "unsupported": true }),
        ));
    }
    if parts.is_empty() {
        if method != "GET" {
            return Some(json_response(405, &json!({ "error": "method not allowed" })));
        }
        return Some(json_response(200, &integrations_status_with(host)));
    }
    if method != "POST" || parts.len() != 2 {
        return Some(json_response(404, &json!({ "error": "not found" })));
    }

    let (what, action) = (parts[0], parts[1]);
    let repo = effective_repo(host);
    let p = build_paths(&repo);

    if what == "word" && (action == "install" || action == "uninstall") {
        if is_word_running(host) {
            return Some(json_response(
                409,
                &json!({ "error": "Close Microsoft Word first, then try again." }),
            ));
        }
        if action == "install" && !host.file_exists(&p.word_built) {
            return Some(json_response(
                409,
                &json!({ "error": "The Word add-in is not built yet (run word\\build.ps1)." }),
            ));
        }
        let script = if action == "install" {
            &p.word_install
        } else {
            &p.word_uninstall
        };
        let (code, out) = match run_ps(host, script) {
            Ok(res) => res,
            Err(e) => (1, e.to_string()),
        };
        if code != 0 {
            return Some(json_response(
                500,
                &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
            ));
        }
        return Some(json_response(
            200,
            &json!({ "ok": true, "status": integrations_status_with(host) }),
        ));
    }

    if what == "chrome" && (action == "install" || action == "uninstall") {
        if action == "install" && !host.file_exists(&p.host_exe) {
            return Some(json_response(
                409,
                &json!({ "error": "The connector helper is not built yet (connector-host: bun run build)." }),
            ));
        }
        let script = if action == "install" {
            &p.host_install
        } else {
            &p.host_uninstall
        };
        let (code, out) = match run_ps(host, script) {
            Ok(res) => res,
            Err(e) => (1, e.to_string()),
        };
        if code != 0 {
            return Some(json_response(
                500,
                &json!({ "error": format!("The {action}er failed: {}", tail_lines(&out)) }),
            ));
        }
        return Some(json_response(
            200,
            &json!({ "ok": true, "status": integrations_status_with(host) }),
        ));
    }

    if what == "chrome" && action == "open" {
        let asked = req.query.get("browser").map(String::as_str);
        let browser = if asked == Some("edge")
            || (asked != Some("chrome") && browser_exe(host, Browser::Chrome).is_none())
        {
            Browser::Edge
        } else {
            Browser::Chrome
        };
        let exe = browser_exe(host, browser);
        if let Some(ref bin) = exe {
            let url = format!("{}://extensions", browser.as_str());
            let _ = host.spawn_detached(&[bin.as_str(), &url]);
        }
        if host.file_exists(&p.extension_dir) {
            let win_dir = p.extension_dir.replace('/', "\\");
            let _ = host.spawn_detached(&["explorer.exe", &win_dir]);
        }
        return Some(json_response(
            200,
            &json!({
                "ok": true,
                "browser": browser.as_str(),
                "opened": exe.is_some(),
                "chromeOpened": exe.is_some(),
                "extensionDir": p.extension_dir,
            }),
        ));
    }

    Some(json_response(404, &json!({ "error": "not found" })))
}

/// Handle `/api/integrations*` requests using the default host for the current target.
pub fn handle_integrations_api(req: &ApiRequest) -> Option<ApiResponse> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        handle_integrations_api_with(req, &NativeIntegrationsHost)
    }
    #[cfg(target_arch = "wasm32")]
    {
        handle_integrations_api_with(req, &WasmIntegrationsHost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashSet};

    struct MockHost {
        platform: String,
        files: HashSet<String>,
        reg_keys: HashSet<String>,
        word_running: bool,
        ps_result: (i32, String),
        spawned: RefCell<Vec<Vec<String>>>,
        ran: RefCell<Vec<Vec<String>>>,
        env: BTreeMap<String, String>,
    }

    impl MockHost {
        fn new(platform: &str) -> Self {
            Self {
                platform: platform.to_owned(),
                files: HashSet::new(),
                reg_keys: HashSet::new(),
                word_running: false,
                ps_result: (0, String::new()),
                spawned: RefCell::new(Vec::new()),
                ran: RefCell::new(Vec::new()),
                env: BTreeMap::new(),
            }
        }
    }

    impl IntegrationsHost for MockHost {
        fn platform(&self) -> String {
            self.platform.clone()
        }
        fn file_exists(&self, path: &str) -> bool {
            self.files.contains(path)
        }
        fn run(&self, cmd: &[&str], _timeout_ms: u64) -> CoreResult<(i32, String)> {
            self.ran
                .borrow_mut()
                .push(cmd.iter().map(|s| (*s).to_owned()).collect());
            if cmd.first() == Some(&"reg") && cmd.get(1) == Some(&"query") {
                let key = cmd.get(2).copied().unwrap_or("");
                return Ok((if self.reg_keys.contains(key) { 0 } else { 1 }, String::new()));
            }
            if cmd.first() == Some(&"tasklist") {
                return Ok((
                    0,
                    if self.word_running {
                        "WINWORD.EXE                  1234 Console".to_owned()
                    } else {
                        "INFO: No tasks are running".to_owned()
                    },
                ));
            }
            Ok(self.ps_result.clone())
        }
        fn spawn_detached(&self, cmd: &[&str]) -> CoreResult<()> {
            self.spawned
                .borrow_mut()
                .push(cmd.iter().map(|s| (*s).to_owned()).collect());
            Ok(())
        }
        fn env_var(&self, name: &str) -> Option<String> {
            self.env.get(name).cloned()
        }
        fn home_dir(&self) -> String {
            "/home/user".into()
        }
    }

    fn req(method: &str, path: &str) -> ApiRequest {
        ApiRequest {
            method: method.into(),
            path: path.into(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
        }
    }

    #[test]
    fn non_windows_returns_unsupported_and_spawns_nothing() {
        set_integrations_platform(None);
        for plat in ["linux", "darwin"] {
            let host = MockHost::new(plat);
            let res = handle_integrations_api_with(&req("GET", "/api/integrations"), &host).unwrap();
            assert_eq!(res.status, 200);
            let body: serde_json::Value = serde_json::from_slice(&res.body).unwrap();
            assert_eq!(body["unsupported"], true);
            assert_eq!(body["word"]["installed"], false);
            assert_eq!(body["word"]["available"], false);
            assert_eq!(body["word"]["wordRunning"], false);
            assert_eq!(body["chrome"]["hostInstalled"], false);
            assert_eq!(body["chrome"]["available"], false);
            assert!(host.ran.borrow().is_empty());
            assert!(host.spawned.borrow().is_empty());

            for p in [
                "word/install",
                "word/uninstall",
                "chrome/install",
                "chrome/uninstall",
                "chrome/open",
            ] {
                let r = handle_integrations_api_with(
                    &req("POST", &format!("/api/integrations/{p}")),
                    &host,
                )
                .unwrap();
                assert_eq!(r.status, 501);
                let b: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
                assert_eq!(b["unsupported"], true);
            }
            assert!(host.ran.borrow().is_empty());
            assert!(host.spawned.borrow().is_empty());
        }
    }

    #[test]
    fn windows_status_install_and_word_running_guard() {
        set_integrations_platform(None);
        let mut host = MockHost::new("win32");
        host.env.insert("ZN_REPO".into(), "C:/repo".into());
        let p = build_paths("C:/repo");
        host.files.insert(p.word_install.clone());
        host.files.insert(p.word_built.clone());
        host.files.insert(p.host_install.clone());
        host.files.insert(p.host_exe.clone());
        host.files
            .insert(join_path(&p.extension_dir, &["manifest.json"]));
        host.reg_keys.insert(WORD_ADDIN_KEY.into());
        host.reg_keys.insert(CHROME_HOST_KEY.into());

        let s = integrations_status_with(&host);
        assert_eq!(s.unsupported, None);
        assert!(s.word.installed);
        assert!(s.word.available);
        assert!(s.chrome.host_installed);
        assert!(s.chrome.available);

        // Word running blocks install with 409
        host.word_running = true;
        let r409 =
            handle_integrations_api_with(&req("POST", "/api/integrations/word/install"), &host)
                .unwrap();
        assert_eq!(r409.status, 409);

        // Word stopped allows install -> 200
        host.word_running = false;
        let r200 =
            handle_integrations_api_with(&req("POST", "/api/integrations/word/install"), &host)
                .unwrap();
        assert_eq!(r200.status, 200);

        // Non-integrations route returns None
        assert!(handle_integrations_api_with(&req("GET", "/api/items"), &host).is_none());
        // Method not allowed on root
        assert_eq!(
            handle_integrations_api_with(&req("POST", "/api/integrations"), &host)
                .unwrap()
                .status,
            405
        );
    }
}
