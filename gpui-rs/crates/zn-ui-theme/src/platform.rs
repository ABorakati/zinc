//! Zero-dependency cross-platform OS helpers for Windows, macOS, and Linux/Unix.
//!
//! Centralizes standard application directories, vendor asset search paths,
//! external URL launching, and file-manager reveal/open actions so the GPUI
//! workspace has no platform-specific ad-hoc shell calls or Bun/Node assumptions.

use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;

/// Application folder name used under OS config and data directories.
pub const APP_DIR_NAME: &str = "zotero-next-gpui";

/// `ZN_CONFIG_DIR` and `ZN_DATA_DIR`, which replace Zinc's config and data folder on every platform
/// (tests, portable installs). Here the value is used as-is: no `zotero-next-gpui` subfolder is added.
/// They win over `APPDATA`, `XDG_CONFIG_HOME` and `HOME`, so a test can move every file without changing
/// `HOME` (changing it under a running macOS app crashes system libraries).
pub use zn_base::util::platform_dirs::{config_dir_override, data_dir_override, zinc_cache_dir};

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Folder for the app folder `app_dir` when `root` is the config override. Zinc's own folder
/// ([`APP_DIR_NAME`]) is `root` itself. Any other name (the legacy `zotero-next-gpui-rs` and
/// `zotero-next` folders) is looked up inside `root`, where an isolated run finds nothing.
pub fn override_app_dir(root: &Path, app_dir: &str) -> PathBuf {
    if app_dir == APP_DIR_NAME {
        root.to_path_buf()
    } else {
        root.join(app_dir)
    }
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn config_dir_windows(appdata: Option<&str>, userprofile: Option<&str>) -> PathBuf {
    if let Some(dir) = appdata.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(APP_DIR_NAME);
    }
    if let Some(home) = userprofile.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(home).join("AppData").join("Roaming").join(APP_DIR_NAME);
    }
    PathBuf::from(APP_DIR_NAME)
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn config_dir_macos(home: Option<&str>) -> PathBuf {
    if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir)
            .join("Library")
            .join("Application Support")
            .join(APP_DIR_NAME);
    }
    PathBuf::from(APP_DIR_NAME)
}

#[cfg_attr(
    not(any(all(not(target_os = "windows"), not(target_os = "macos")), test)),
    allow(dead_code)
)]
fn config_dir_unix(xdg_config_home: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(dir) = xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(APP_DIR_NAME);
    }
    if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(".config").join(APP_DIR_NAME);
    }
    PathBuf::from(APP_DIR_NAME)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn data_dir_windows(
    local_appdata: Option<&str>,
    appdata: Option<&str>,
    userprofile: Option<&str>,
) -> PathBuf {
    if let Some(dir) = local_appdata.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(APP_DIR_NAME);
    }
    if let Some(dir) = appdata.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(APP_DIR_NAME);
    }
    if let Some(home) = userprofile.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(home)
            .join("AppData")
            .join("Local")
            .join(APP_DIR_NAME);
    }
    PathBuf::from(APP_DIR_NAME)
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn data_dir_macos(home: Option<&str>) -> PathBuf {
    config_dir_macos(home)
}

#[cfg_attr(
    not(any(all(not(target_os = "windows"), not(target_os = "macos")), test)),
    allow(dead_code)
)]
fn data_dir_unix(xdg_data_home: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(dir) = xdg_data_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(APP_DIR_NAME);
    }
    if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir)
            .join(".local")
            .join("share")
            .join(APP_DIR_NAME);
    }
    PathBuf::from(APP_DIR_NAME)
}

/// Platform-standard configuration directory for Zinc GPUI. `ZN_CONFIG_DIR` (when set and not
/// blank) wins on every platform and is used as-is; otherwise:
/// - Windows: `%APPDATA%\zotero-next-gpui`
/// - macOS: `$HOME/Library/Application Support/zotero-next-gpui`
/// - Linux/Unix: `$XDG_CONFIG_HOME/zotero-next-gpui` or `$HOME/.config/zotero-next-gpui`
pub fn app_config_dir() -> PathBuf {
    if let Some(dir) = config_dir_override() {
        return dir;
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = non_empty_env("APPDATA");
        let userprofile = non_empty_env("USERPROFILE");
        config_dir_windows(appdata.as_deref(), userprofile.as_deref())
    }
    #[cfg(target_os = "macos")]
    {
        let home = non_empty_env("HOME");
        config_dir_macos(home.as_deref())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let xdg = non_empty_env("XDG_CONFIG_HOME");
        let home = non_empty_env("HOME");
        config_dir_unix(xdg.as_deref(), home.as_deref())
    }
}

/// Platform-standard application data directory for Zinc GPUI. `ZN_DATA_DIR` (when set and not
/// blank) wins on every platform and is used as-is; otherwise:
/// - Windows: `%LOCALAPPDATA%\zotero-next-gpui`
/// - macOS: `$HOME/Library/Application Support/zotero-next-gpui`
/// - Linux/Unix: `$XDG_DATA_HOME/zotero-next-gpui` or `$HOME/.local/share/zotero-next-gpui`
pub fn app_data_dir() -> PathBuf {
    if let Some(dir) = data_dir_override() {
        return dir;
    }
    #[cfg(target_os = "windows")]
    {
        let local = non_empty_env("LOCALAPPDATA");
        let appdata = non_empty_env("APPDATA");
        let userprofile = non_empty_env("USERPROFILE");
        data_dir_windows(local.as_deref(), appdata.as_deref(), userprofile.as_deref())
    }
    #[cfg(target_os = "macos")]
    {
        let home = non_empty_env("HOME");
        data_dir_macos(home.as_deref())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let xdg = non_empty_env("XDG_DATA_HOME");
        let home = non_empty_env("HOME");
        data_dir_unix(xdg.as_deref(), home.as_deref())
    }
}

/// Validate an external URL before handing it to the OS launcher.
///
/// Permits `http://`, `https://`, `mailto:`, and `zinc://` URLs with a non-empty target,
/// and rejects whitespace, control characters (`\r`, `\n`, `\0`, etc.), and raw shell/HTML
/// metacharacters.
pub fn validate_external_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Empty URL".to_owned());
    }
    if trimmed.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || c == '\u{FEFF}'
            || matches!(c, '"' | '<' | '>' | '|' | '^' | '`')
    }) {
        return Err(format!("Invalid characters in URL: {trimmed}"));
    }

    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("mailto:") {
        r
    } else if let Some(r) = lower.strip_prefix("zinc://") {
        r
    } else {
        return Err(format!(
            "Unsupported URL scheme (allowed: http, https, mailto, zinc): {trimmed}"
        ));
    };

    if rest.is_empty() {
        return Err(format!("Incomplete URL: {trimmed}"));
    }

    Ok(trimmed)
}

/// Build the direct OS process argv (never invoking a shell) to open a validated external URL.
///
/// - Windows (`windows` / `win32`): `rundll32.exe url.dll,FileProtocolHandler <url>`
/// - macOS (`macos` / `darwin`): `open <url>`
/// - Linux / other Unix: `xdg-open <url>`
pub fn external_url_opener_argv(platform: &str, url: &str) -> Result<Vec<String>, String> {
    let valid = validate_external_url(url)?;
    Ok(match platform {
        "windows" | "win32" => vec![
            "rundll32.exe".to_owned(),
            "url.dll,FileProtocolHandler".to_owned(),
            valid.to_owned(),
        ],
        "macos" | "darwin" => vec!["open".to_owned(), valid.to_owned()],
        _ => vec!["xdg-open".to_owned(), valid.to_owned()],
    })
}

/// Open a validated external URL (`http://`, `https://`, `mailto:`, `zinc://`) in the user's
/// default handler without invoking a shell.
pub fn open_external_url(url: &str) -> Result<(), String> {
    let valid = validate_external_url(url)?;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", valid])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open URL: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(valid)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open URL: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(valid)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open URL: {e}"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    {
        let _ = valid;
        Err("Opening external URLs is not supported on this platform".to_owned())
    }
}

/// Open a validated external URL from a GPUI UI handler where `cx: &gpui::App` (or `&Context<_>`)
/// is available.
///
/// On `wasm32` (browser / MV3 extension), delegates to `cx.open_url(valid)` so links open browser
/// tabs. On native desktop, delegates to [`open_external_url`] (direct OS launcher, never a shell).
pub fn open_external_url_in_app(url: &str, cx: &gpui::App) -> Result<(), String> {
    let valid = validate_external_url(url)?;
    #[cfg(target_arch = "wasm32")]
    {
        cx.open_url(valid);
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = cx;
        open_external_url(valid)
    }
}

/// What the system calls its file manager.
pub fn file_manager_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Explorer"
    } else if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "Files"
    }
}

/// Reveal a file or directory in the OS file manager:
/// - Windows: `explorer /select,<path>` (or `explorer <dir>` if directory)
/// - macOS: `open -R <path>` (or `open <dir>` if directory)
/// - Linux/Unix: `xdg-open <parent_or_dir>`
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("Empty path".to_owned());
    }

    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("explorer");
        if path.is_dir() {
            cmd.arg(path);
        } else {
            let normalized = path.to_string_lossy().replace('/', "\\");
            cmd.arg(format!("/select,{normalized}"));
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to reveal path in Explorer: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if !path.is_dir() {
            cmd.arg("-R");
        }
        cmd.arg(path);
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to reveal path in Finder: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if path.is_dir() {
            path
        } else {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(path)
        };
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to reveal path in file manager: {e}"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    {
        let _ = path;
        Err("File manager reveal is not supported on this platform".to_owned())
    }
}

const EXECUTABLE_OR_INSTALLER_EXTENSIONS: &[&str] = &[
    // Windows executables, installers, and scripts
    "exe",
    "msi",
    "msp",
    "msix",
    "msixbundle",
    "appx",
    "appxbundle",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "psd1",
    "vbs",
    "vbe",
    "com",
    "scr",
    "pif",
    "cpl",
    "hta",
    "wsf",
    "wsh",
    "jse",
    "lnk",
    "reg",
    "msc",
    "jar",
    "jnlp",
    "chm",
    // macOS bundles, disk images, packages, and scripts
    "app",
    "dmg",
    "pkg",
    "mpkg",
    "command",
    "workflow",
    "action",
    "scpt",
    "scptd",
    "applescript",
    "prefpane",
    "mobileconfig",
    // Linux / Unix scripts, packages, and installers
    "sh",
    "bash",
    "zsh",
    "csh",
    "ksh",
    "fish",
    "appimage",
    "deb",
    "rpm",
    "run",
    "desktop",
    "flatpakref",
    // Disk images that can mount installers
    "iso",
    "img",
];

/// Returns `true` when opening `path` via the OS default launcher could execute a program,
/// script, or installer (matching `core/src/io/dangerous.ts`).
///
/// Ordinary folders and document files (`.pdf`, `.docx`, `.png`, `.bib`, etc.) return `false`.
pub fn is_executable_or_installer_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    // Strip trailing dots/spaces the way Windows normalises extensions.
    let trimmed = file_name.trim_end_matches(|c| c == '.' || c == ' ');
    let ext = Path::new(trimmed)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());

    if let Some(ref e) = ext {
        if EXECUTABLE_OR_INSTALLER_EXTENSIONS.contains(&e.as_str()) {
            return true;
        }
    }

    // On Unix/macOS, a regular file with no extension (or only a trailing numeric version like `.1`)
    // that has an executable bit set will be executed directly by `open` / `xdg-open`.
    // A directory's execute bit only grants traversal, so directories are explicitly excluded.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let has_non_numeric_ext = ext
            .as_deref()
            .is_some_and(|e| !e.is_empty() && !e.bytes().all(|b| b.is_ascii_digit()));
        if !has_non_numeric_ext {
            if let Ok(meta) = std::fs::metadata(path) {
                if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                    return true;
                }
            }
        }
    }

    false
}

#[inline]
fn path_has_nul_byte(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().contains(&0)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        path.as_os_str().encode_wide().any(|u| u == 0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.as_os_str()
            .to_str()
            .is_some_and(|s| s.as_bytes().contains(&0))
    }
}

/// Validate a local file or folder path before passing it to the OS default launcher.
///
/// Rejects empty paths, embedded NUL bytes (which truncate C/Win32 API strings), and
/// executable, script, or installer paths.
pub fn validate_open_file_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("Empty path".to_owned());
    }
    if path_has_nul_byte(path) {
        return Err("Path contains invalid NUL byte".to_owned());
    }
    if is_executable_or_installer_path(path) {
        let fallback_name = zn_i18n::t(zn_i18n::MsgId::PlatformThisFile);
        let display_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(fallback_name.as_str());
        return Err(zn_i18n::tf(
            zn_i18n::MsgId::PlatformRefuseProgramOpen,
            &[("name", zn_i18n::Arg::Text(display_name))],
        ));
    }
    Ok(())
}

/// Whether the operating system (or browser) asks apps to keep animation to a minimum.
/// A setting that cannot be read counts as "animations are fine".
pub fn system_reduces_motion() -> bool {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SystemParametersInfoW(
                ui_action: u32,
                ui_param: u32,
                pv_param: *mut std::ffi::c_void,
                f_win_ini: u32,
            ) -> i32;
        }

        const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
        let mut animations: i32 = 1;
        // SAFETY: this action writes one BOOL through `pv_param`, which points to a live
        // `i32` for the whole call; `ui_param` and `f_win_ini` are unused and zero.
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&raw mut animations).cast(),
                0,
            )
        };
        read != 0 && animations == 0
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("defaults")
            .args(["read", "com.apple.universalaccess", "reduceMotion"])
            .output()
            .is_ok_and(|out| out.stdout.trim_ascii() == b"1")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "enable-animations"])
            .output()
            .is_ok_and(|out| out.stdout.trim_ascii() == b"false")
    }
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast as _, JsValue};

        let global = js_sys::global();
        js_sys::Reflect::get(&global, &JsValue::from_str("matchMedia"))
            .ok()
            .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
            .and_then(|f| {
                f.call1(&global, &JsValue::from_str("(prefers-reduced-motion: reduce)"))
                    .ok()
            })
            .and_then(|list| js_sys::Reflect::get(&list, &JsValue::from_str("matches")).ok())
            .and_then(|matches| matches.as_bool())
            .unwrap_or(false)
    }
}

/// Open a local file or folder with the operating system's default application.
///
/// Refuses to silently launch executables, scripts, or installers; users should open
/// those manually from their file manager.
pub fn open_file_with_default_app(path: &Path) -> Result<(), String> {
    validate_open_file_path(path)?;

    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt as _;

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }

        const SW_SHOWNORMAL: i32 = 1;
        const OPEN_VERB: [u16; 5] = [b'o' as u16, b'p' as u16, b'e' as u16, b'n' as u16, 0];

        let wide_path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: `OPEN_VERB` and `wide_path` are valid, NUL-terminated UTF-16 buffers that
        // outlive `ShellExecuteW`. `validate_open_file_path` already rejected interior NUL code
        // units. Optional pointers (`hwnd`, `lp_parameters`, `lp_directory`) are passed as null.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                OPEN_VERB.as_ptr(),
                wide_path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result <= 32 {
            return Err(format!("Failed to open file (ShellExecuteW error {result})"));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open file: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open file: {e}"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    {
        let _ = path;
        Err("Opening files is not supported on this platform".to_owned())
    }
}

/// The name people know an app by: `Acrobat` for `C:\Program Files\Adobe\Acrobat.exe`.
pub fn app_name(app: &Path) -> String {
    app.file_stem().unwrap_or(app.as_os_str()).to_string_lossy().into_owned()
}

/// Says why `app` cannot be started, if so. Only programs count: a script or a shortcut may treat the name of the file
/// it is given as a command.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_app(app: &Path) -> Result<(), String> {
    let Ok(meta) = std::fs::metadata(app) else {
        return Err(format!("{} is not there any more: {}", app_name(app), app.display()));
    };
    #[cfg(windows)]
    let is_app = meta.is_file() && app.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    #[cfg(unix)]
    let is_app = {
        use std::os::unix::fs::PermissionsExt as _;
        let bundle = cfg!(target_os = "macos") && app.extension().is_some_and(|ext| ext == "app");
        if meta.is_dir() { bundle } else { meta.permissions().mode() & 0o111 != 0 }
    };
    if is_app {
        return Ok(());
    }
    let wanted = if cfg!(windows) { "a program (.exe)" } else { "an app" };
    Err(format!("{} is not {wanted}.", app.file_name().unwrap_or_default().to_string_lossy()))
}

/// Open a document in `app`. As in [`open_file_with_default_app`], `file` must not be a program or a script.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_file_with_app(app: &Path, file: &Path) -> Result<(), String> {
    validate_open_file_path(file)?;
    check_app(app)?;
    let mut command = if cfg!(target_os = "macos") && app.is_dir() {
        let mut open = Command::new("open");
        open.arg("-a").arg(app);
        open
    } else {
        Command::new(app)
    };
    // The AppImage has libraries of its own there, which other apps must not load.
    if std::env::var_os("APPDIR").is_some() {
        command.env_remove("LD_LIBRARY_PATH");
    }
    command
        .arg(file)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{} did not start: {e}", app_name(app)))
}

fn push_unique(roots: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !roots.iter().any(|existing| existing == &candidate) {
        roots.push(candidate);
    }
}

fn collect_vendor_search_roots(
    env_vendor_dir: Option<&str>,
    exe_dir: Option<&Path>,
    manifest_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();

    // 1. Explicit override via `ZN_VENDOR_DIR`
    if let Some(dir) = env_vendor_dir.map(str::trim).filter(|s| !s.is_empty()) {
        push_unique(&mut roots, PathBuf::from(dir));
    }

    // 2. Installed / standalone bundle paths relative to the executable
    if let Some(dir) = exe_dir {
        // Standalone zip / portable layout (`<exe_dir>/vendor`)
        push_unique(&mut roots, dir.join("vendor"));
        // macOS `.app` bundle (`Contents/MacOS/zinc-gpui` -> `Contents/Resources/vendor`)
        if let Some(parent) = dir.parent() {
            push_unique(&mut roots, parent.join("Resources").join("vendor"));
            // Linux FHS install (`/usr/bin/zinc-gpui` -> `/usr/share/zinc/vendor` or `/usr/share/zinc-gpui/vendor`)
            push_unique(
                &mut roots,
                parent.join("share").join("zinc").join("vendor"),
            );
            push_unique(
                &mut roots,
                parent.join("share").join("zinc-gpui").join("vendor"),
            );
            // cargo-packager Linux `.deb` / AppImage resource layout (`/usr/lib/zinc-gpui/vendor`, `/usr/lib/zinc/vendor`, or `/usr/lib/Zinc/vendor`)
            push_unique(
                &mut roots,
                parent.join("lib").join("zinc-gpui").join("vendor"),
            );
            push_unique(&mut roots, parent.join("lib").join("zinc").join("vendor"));
            push_unique(&mut roots, parent.join("lib").join("Zinc").join("vendor"));
        }
    }

    // 3. Workspace development fallbacks
    if let Some(manifest) = manifest_dir {
        // `gpui-rs/crates/zn-ui-theme` -> `gpui-rs`
        if let Some(gpui_rs_root) = manifest.parent().and_then(|p| p.parent()) {
            push_unique(&mut roots, gpui_rs_root.join("dist").join("zinc").join("vendor"));
            push_unique(&mut roots, gpui_rs_root.join("vendor"));
            if let Some(repo_root) = gpui_rs_root.parent() {
                push_unique(
                    &mut roots,
                    repo_root
                        .join("gpui-ui")
                        .join("out")
                        .join("package-aot")
                        .join("zotero-next-gpui")
                        .join("vendor"),
                );
            }
        }
    }

    if let Some(dir) = cwd {
        push_unique(&mut roots, dir.join("vendor"));
        push_unique(&mut roots, dir.join("gpui-rs").join("dist").join("zinc").join("vendor"));
        push_unique(&mut roots, dir.join("gpui-rs").join("vendor"));
    }

    roots
}

/// Ordered candidate roots for bundled `vendor/` assets (icons, fonts, citeproc, styles, translators).
///
/// Priority order:
/// 1. `ZN_VENDOR_DIR` environment variable
/// 2. `<exe_dir>/vendor` (standalone distribution)
/// 3. `<exe_dir>/../Resources/vendor` (macOS `.app` bundle)
/// 4. `<exe_dir>/../share/zinc/vendor` (Linux FHS install)
/// 5. Workspace development fallbacks (`gpui-rs/dist/zinc/vendor`, `gpui-rs/vendor`, CWD `vendor/`)
pub fn vendor_search_roots() -> Vec<PathBuf> {
    let env_vendor = non_empty_env("ZN_VENDOR_DIR");
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cwd = std::env::current_dir().ok();

    collect_vendor_search_roots(
        env_vendor.as_deref(),
        exe_dir.as_deref(),
        Some(manifest_dir.as_path()),
        cwd.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn only_programs_open_files_and_only_documents_are_opened() {
        let program = std::env::current_exe().unwrap();
        assert_eq!(check_app(&program), Ok(()));
        let dir = std::env::temp_dir();
        let gone = check_app(&dir.join("zn-no-such-app.exe")).unwrap_err();
        assert!(gone.starts_with("zn-no-such-app is not there any more"), "{gone}");
        for name in ["zn-check-app.pdf", "zn-check-app.bat"] {
            let file = dir.join(format!("{}-{name}", std::process::id()));
            std::fs::write(&file, b"x").unwrap();
            let refused = check_app(&file);
            std::fs::remove_file(&file).unwrap();
            assert!(refused.is_err(), "{name}");
        }
        assert!(open_file_with_app(&program, Path::new("run-me.bat")).is_err());
    }

    #[test]
    fn app_config_dir_follows_platform_conventions() {
        assert_eq!(
            config_dir_windows(Some(r"C:\Users\alice\AppData\Roaming"), None),
            PathBuf::from(r"C:\Users\alice\AppData\Roaming").join(APP_DIR_NAME)
        );
        assert_eq!(
            config_dir_windows(Some("   "), Some(r"C:\Users\alice")),
            PathBuf::from(r"C:\Users\alice")
                .join("AppData")
                .join("Roaming")
                .join(APP_DIR_NAME)
        );
        assert_eq!(
            config_dir_macos(Some("/Users/alice")),
            PathBuf::from("/Users/alice")
                .join("Library")
                .join("Application Support")
                .join(APP_DIR_NAME)
        );
        assert_eq!(
            config_dir_unix(Some("/custom/xdg"), Some("/home/alice")),
            PathBuf::from("/custom/xdg").join(APP_DIR_NAME)
        );
        assert_eq!(
            config_dir_unix(Some(""), Some("/home/alice")),
            PathBuf::from("/home/alice")
                .join(".config")
                .join(APP_DIR_NAME)
        );
    }

    #[test]
    fn override_app_dir_uses_root_for_zinc_and_nests_other_folders() {
        let root = Path::new("/tmp/zn-test");
        assert_eq!(override_app_dir(root, APP_DIR_NAME), root.to_path_buf());
        assert_eq!(
            override_app_dir(root, "zotero-next-gpui-rs"),
            root.join("zotero-next-gpui-rs")
        );
        assert_eq!(
            override_app_dir(root, "zotero-next"),
            root.join("zotero-next")
        );
    }

    #[test]
    fn app_data_dir_follows_platform_conventions() {
        assert_eq!(
            data_dir_windows(
                Some(r"C:\Users\alice\AppData\Local"),
                Some(r"C:\Users\alice\AppData\Roaming"),
                None,
            ),
            PathBuf::from(r"C:\Users\alice\AppData\Local").join(APP_DIR_NAME)
        );
        assert_eq!(
            data_dir_windows(None, Some(r"C:\Users\alice\AppData\Roaming"), None),
            PathBuf::from(r"C:\Users\alice\AppData\Roaming").join(APP_DIR_NAME)
        );
        assert_eq!(
            data_dir_macos(Some("/Users/alice")),
            PathBuf::from("/Users/alice")
                .join("Library")
                .join("Application Support")
                .join(APP_DIR_NAME)
        );
        assert_eq!(
            data_dir_unix(Some("/srv/xdg-data"), Some("/home/alice")),
            PathBuf::from("/srv/xdg-data").join(APP_DIR_NAME)
        );
        assert_eq!(
            data_dir_unix(None, Some("/home/alice")),
            PathBuf::from("/home/alice")
                .join(".local")
                .join("share")
                .join(APP_DIR_NAME)
        );
    }

    #[test]
    fn vendor_search_roots_prioritizes_env_and_bundle_layouts() {
        let exe_dir = PathBuf::from("/opt/Zinc.app/Contents/MacOS");
        let manifest_dir = PathBuf::from("/repo/gpui-rs/crates/zn-ui-theme");
        let cwd = PathBuf::from("/work");

        let roots = collect_vendor_search_roots(
            Some("/override/vendor"),
            Some(&exe_dir),
            Some(&manifest_dir),
            Some(&cwd),
        );

        assert_eq!(roots[0], PathBuf::from("/override/vendor"));
        assert_eq!(roots[1], exe_dir.join("vendor"));
        assert_eq!(
            roots[2],
            PathBuf::from("/opt/Zinc.app/Contents")
                .join("Resources")
                .join("vendor")
        );
        assert_eq!(
            roots[3],
            PathBuf::from("/opt/Zinc.app/Contents")
                .join("share")
                .join("zinc")
                .join("vendor")
        );
        assert!(roots.contains(
            &PathBuf::from("/opt/Zinc.app/Contents")
                .join("lib")
                .join("zinc-gpui")
                .join("vendor")
        ));
        assert!(roots.contains(&PathBuf::from("/repo/gpui-rs/dist/zinc/vendor")));
        assert!(roots.contains(&PathBuf::from("/work/vendor")));

        // Verify live call returns non-empty unique roots
        let live_roots = vendor_search_roots();
        assert!(!live_roots.is_empty());
        let mut unique = live_roots.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), live_roots.len());
    }

    #[test]
    fn open_external_url_validates_schemes_and_rejects_unsafe_inputs() {
        // Valid URLs pass validation
        assert_eq!(
            validate_external_url("https://doi.org/10.1038/s41586-024-00001-1"),
            Ok("https://doi.org/10.1038/s41586-024-00001-1")
        );
        assert_eq!(
            validate_external_url("  http://localhost:23119/connector/ping?a=1&b=2  "),
            Ok("http://localhost:23119/connector/ping?a=1&b=2")
        );
        assert_eq!(
            validate_external_url("mailto:researcher@example.org"),
            Ok("mailto:researcher@example.org")
        );
        assert_eq!(
            validate_external_url("HTTPS://EXAMPLE.COM/paper"),
            Ok("HTTPS://EXAMPLE.COM/paper")
        );
        assert_eq!(
            validate_external_url("zinc://select/library/items/ABCD1234"),
            Ok("zinc://select/library/items/ABCD1234")
        );

        // Invalid / unsafe URLs are rejected before spawning any process
        for bad in [
            "",
            "   ",
            "https://",
            "http://",
            "mailto:",
            "zinc://",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "https://example.com/path with spaces",
            "https://example.com/a\rb",
            "https://example.com/a\nb",
            "https://example.com/a\0b",
            "https://example.com/\"quoted\"",
            "https://example.com/|whoami",
            "https://example.com/^calc",
            "https://example.com/`id`",
            "example.com/no-scheme",
        ] {
            assert!(
                validate_external_url(bad).is_err(),
                "expected validate_external_url to reject {bad:?}"
            );
            assert!(
                open_external_url(bad).is_err(),
                "expected open_external_url to reject {bad:?}"
            );
            assert!(
                external_url_opener_argv("windows", bad).is_err(),
                "expected external_url_opener_argv to reject {bad:?}"
            );
        }
    }

    #[test]
    fn windows_url_opener_argv_never_invokes_cmd_and_preserves_oauth_ampersands() {
        let oauth_url = "https://www.zotero.org/oauth/authorize?oauth_token=abc123&library_access=1&notes_access=1&write_access=1&all_groups=write";
        let win = external_url_opener_argv("windows", oauth_url).unwrap();
        assert_ne!(win[0].to_ascii_lowercase(), "cmd");
        assert_ne!(win[0].to_ascii_lowercase(), "cmd.exe");
        assert_eq!(
            win,
            vec![
                "rundll32.exe",
                "url.dll,FileProtocolHandler",
                oauth_url,
            ]
        );
        assert!(
            !win[2].contains("^&"),
            "rundll32 argv must pass '&' verbatim without cmd caret-escaping: {}",
            win[2]
        );
        assert_eq!(
            external_url_opener_argv("macos", oauth_url).unwrap(),
            vec!["open", oauth_url]
        );
        assert_eq!(
            external_url_opener_argv("linux", oauth_url).unwrap(),
            vec!["xdg-open", oauth_url]
        );
    }

    #[test]
    fn file_helpers_reject_empty_paths() {
        assert!(reveal_in_file_manager(Path::new("")).is_err());
        assert!(open_file_with_default_app(Path::new("")).is_err());
    }

    #[test]
    fn open_file_path_validation_allows_shell_metachars_and_unicode_and_rejects_nul() {
        for safe in [
            r"C:\Papers\A & B | C ^ D %TEMP%\über 論文.pdf",
            "/tmp/A & B | C ^ D %TEMP%/über 論文.pdf",
            "notes (1) & draft^2.docx",
            "report | final.txt",
        ] {
            assert_eq!(
                validate_open_file_path(Path::new(safe)),
                Ok(()),
                "expected validate_open_file_path to allow {safe:?}"
            );
        }

        for bad in [
            "",
            "paper.pdf\0.txt",
            "paper\0.pdf",
            "\0",
            "evil & calc.exe",
            "run.bat",
        ] {
            assert!(
                validate_open_file_path(Path::new(bad)).is_err(),
                "expected validate_open_file_path to reject {bad:?}"
            );
        }
    }

    #[test]
    fn executable_and_installer_paths_are_blocked() {
        for dangerous in [
            "setup.exe",
            "INSTALLER.MSI",
            "script.bat",
            "launch.cmd",
            "deploy.ps1",
            "macro.vbs",
            "old.com",
            "saver.scr",
            "/Applications/Tool.app",
            "Zinc.dmg",
            "Zinc.pkg",
            "run.command",
            "install.sh",
            "Zinc-x86_64.AppImage",
            "zinc_0.1.0_amd64.deb",
            "zinc-0.1.0.rpm",
            "installer.run",
            "payload.EXE.",
            "script.bat   ",
        ] {
            let p = Path::new(dangerous);
            assert!(
                is_executable_or_installer_path(p),
                "expected {dangerous:?} to be flagged as executable/installer"
            );
            let err = open_file_with_default_app(p)
                .expect_err("open_file_with_default_app must refuse dangerous files");
            assert!(
                err.contains("safety") || err.contains("file manager"),
                "expected friendly error message for {dangerous:?}, got: {err}"
            );
        }

        for safe in [
            "paper.pdf",
            "manuscript.docx",
            "figure.png",
            "references.bib",
            "style.csl",
            "book.epub",
            "notes.txt",
            "report.v2.pdf",
            "/Users/alice/Documents",
            r"C:\Users\alice\Zotero\storage",
        ] {
            assert!(
                !is_executable_or_installer_path(Path::new(safe)),
                "expected {safe:?} to be allowed"
            );
        }

        // Real directory on disk is always allowed
        assert!(!is_executable_or_installer_path(&std::env::temp_dir()));
    }
}
