//! Linux desktop integration (`org.zinc.app.desktop` + hicolor PNG icon) for Wayland/X11 docks.
//!
//! On GNOME/Ubuntu Wayland, the shell matches a running window's `xdg_toplevel.app_id`
//! (`"org.zinc.app"`) against `org.zinc.app.desktop` in `$XDG_DATA_HOME/applications` (or
//! `/usr/share/applications`). When Zinc runs from an AppImage or portable tarball without a
//! system package install, ensuring the user's desktop entry and icon exist before GPUI maps
//! the window lets the dock display Zinc's icon immediately.

use std::path::{Path, PathBuf};

/// Freedesktop application identifier matching `WindowOptions.app_id`.
pub const APP_ID: &str = "org.zinc.app";

/// System-wide desktop entry installed by `.deb` packages.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub const SYSTEM_DESKTOP_FILE: &str = "/usr/share/applications/org.zinc.app.desktop";

/// Result of running [`ensure_desktop_integration_in`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopIntegrationOutcome {
    pub icon_path: PathBuf,
    pub icon_written: bool,
    pub desktop_path: PathBuf,
    pub desktop_written: bool,
}

/// Escape an executable path for placement inside double quotes in a Desktop Entry `Exec=` value.
///
/// Per the Freedesktop Desktop Entry Specification:
/// - General string unescaping runs before `Exec=` argument unescaping, so literal `\`, `"`,
///   `` ` ``, and `$` inside double quotes require a doubled backslash in the `.desktop` file.
/// - Literal `%` must be doubled (`%%`) so it is not interpreted as a field code.
/// - Line breaks are stripped so a malformed path cannot inject INI lines.
pub fn escape_desktop_exec_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    for ch in arg.chars() {
        match ch {
            '\\' => out.push_str(r"\\\\"),
            '"' => out.push_str(r#"\\""#),
            '`' => out.push_str(r"\\`"),
            '$' => out.push_str(r"\\$"),
            '%' => out.push_str("%%"),
            '\r' | '\n' => {}
            other => out.push(other),
        }
    }
    out
}

fn sanitize_single_line(s: &str) -> String {
    s.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

/// Render the `org.zinc.app.desktop` file contents for `exec_path` and `icon_path`.
pub fn render_desktop_entry(exec_path: &Path, icon_path: &Path) -> String {
    let exec_escaped = escape_desktop_exec_arg(&exec_path.to_string_lossy());
    let icon_clean = sanitize_single_line(&icon_path.to_string_lossy());
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Zinc\n\
         Comment=A fast reference manager that works with your Zotero library\n\
         Exec=\"{exec_escaped}\" %U\n\
         Icon={icon_clean}\n\
         Terminal=false\n\
         Categories=Office;Education;Science;\n\
         Keywords=zotero;references;citations;bibliography;pdf;\n\
         StartupWMClass={APP_ID}\n\
         MimeType=x-scheme-handler/zinc;\n"
    )
}

/// Resolve `$XDG_DATA_HOME`, falling back to `$HOME/.local/share`.
pub fn resolve_xdg_data_home(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_data_home.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg));
    }
    home.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".local").join("share"))
}

fn should_skip_for_env_value(val: Option<&str>) -> bool {
    matches!(
        val.map(str::trim),
        Some("1") | Some("true") | Some("TRUE") | Some("yes") | Some("YES")
    )
}

/// Ensure the hicolor icon and `org.zinc.app.desktop` entry exist under `data_home`.
///
/// - Always writes `<data_home>/icons/hicolor/256x256/apps/org.zinc.app.png` if missing or
///   different from `icon_bytes`.
/// - Skips writing `<data_home>/applications/org.zinc.app.desktop` only when `is_appimage` is
///   `false` and `system_desktop_path` already exists (e.g. a system `.deb` install).
/// - Otherwise writes or updates `<data_home>/applications/org.zinc.app.desktop` only when
///   missing or when its `Exec=`, `Icon=`, or `StartupWMClass=` lines differ.
pub fn ensure_desktop_integration_in(
    data_home: &Path,
    exec_path: &Path,
    is_appimage: bool,
    system_desktop_path: &Path,
    icon_bytes: &[u8],
) -> std::io::Result<DesktopIntegrationOutcome> {
    let icon_path = data_home
        .join("icons")
        .join("hicolor")
        .join("256x256")
        .join("apps")
        .join(format!("{APP_ID}.png"));
    let desktop_path = data_home
        .join("applications")
        .join(format!("{APP_ID}.desktop"));

    let icon_needs_write = match std::fs::metadata(&icon_path) {
        Ok(meta) if meta.is_file() && meta.len() == icon_bytes.len() as u64 => {
            match std::fs::read(&icon_path) {
                Ok(existing) => existing.as_slice() != icon_bytes,
                Err(_) => true,
            }
        }
        _ => true,
    };
    let icon_written = if icon_needs_write {
        if let Some(parent) = icon_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&icon_path, icon_bytes)?;
        true
    } else {
        false
    };

    if !is_appimage && system_desktop_path.is_file() {
        return Ok(DesktopIntegrationOutcome {
            icon_path,
            icon_written,
            desktop_path,
            desktop_written: false,
        });
    }

    let exec_escaped = escape_desktop_exec_arg(&exec_path.to_string_lossy());
    let icon_clean = sanitize_single_line(&icon_path.to_string_lossy());
    let desired_exec_line = format!("Exec=\"{exec_escaped}\" %U");
    let desired_icon_line = format!("Icon={icon_clean}");
    let desired_wm_class_line = format!("StartupWMClass={APP_ID}");

    let desktop_needs_write = match std::fs::read_to_string(&desktop_path) {
        Ok(existing) => {
            let mut has_exec = false;
            let mut has_icon = false;
            let mut has_wm_class = false;
            for line in existing.lines() {
                if line == desired_exec_line {
                    has_exec = true;
                } else if line == desired_icon_line {
                    has_icon = true;
                } else if line == desired_wm_class_line {
                    has_wm_class = true;
                }
            }
            !(has_exec && has_icon && has_wm_class)
        }
        Err(_) => true,
    };

    let desktop_written = if desktop_needs_write {
        if let Some(parent) = desktop_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = render_desktop_entry(exec_path, &icon_path);
        std::fs::write(&desktop_path, content)?;
        true
    } else {
        false
    };

    Ok(DesktopIntegrationOutcome {
        icon_path,
        icon_written,
        desktop_path,
        desktop_written,
    })
}

/// Whether `ZN_SKIP_DESKTOP_INTEGRATION` asks to leave the user's desktop and `PATH` alone.
#[cfg(unix)]
pub(crate) fn skipped_by_env() -> bool {
    should_skip_for_env_value(std::env::var("ZN_SKIP_DESKTOP_INTEGRATION").ok().as_deref())
}

/// Ensure Linux desktop integration (icon + `.desktop` entry) is present for the current user.
///
/// Best-effort and idempotent: no-op on non-Linux targets, during tests, or when
/// `ZN_SKIP_DESKTOP_INTEGRATION=1` is set.
#[cfg(target_os = "linux")]
pub fn ensure_desktop_integration() {
    if cfg!(test) || skipped_by_env() {
        return;
    }

    let xdg_data_home = std::env::var("XDG_DATA_HOME").ok();
    let home = std::env::var("HOME").ok();
    let Some(data_home) = resolve_xdg_data_home(xdg_data_home.as_deref(), home.as_deref()) else {
        return;
    };

    let appimage = std::env::var("APPIMAGE")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let (exec_path, is_appimage) = match appimage {
        Some(path) => (PathBuf::from(path), true),
        None => match std::env::current_exe() {
            Ok(exe) => (exe, false),
            Err(err) => {
                log::debug!("linux_desktop: could not resolve current_exe: {err}");
                return;
            }
        },
    };

    if let Err(err) = ensure_desktop_integration_in(
        &data_home,
        &exec_path,
        is_appimage,
        Path::new(SYSTEM_DESKTOP_FILE),
        crate::ZINC_ICON_PNG,
    ) {
        log::debug!("linux_desktop: skipped desktop integration ({err})");
    }
}

/// No-op on non-Linux targets.
#[cfg(not(target_os = "linux"))]
pub fn ensure_desktop_integration() {
    let _ = should_skip_for_env_value(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("zinc_linux_desktop_{label}_{pid}_{n}"));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn escape_desktop_exec_arg_escapes_spec_chars() {
        assert_eq!(
            escape_desktop_exec_arg("/home/user/Applications/Zinc 0.1.0.AppImage"),
            "/home/user/Applications/Zinc 0.1.0.AppImage"
        );
        assert_eq!(
            escape_desktop_exec_arg(r#"/opt/100% "zinc" $a`b`\c"#),
            r#"/opt/100%% \\"zinc\\" \\$a\\`b\\`\\\\c"#
        );
        assert_eq!(
            escape_desktop_exec_arg("/opt/zinc\r\nEvil=1"),
            "/opt/zincEvil=1"
        );
    }

    #[test]
    fn resolve_xdg_data_home_prefers_xdg_then_home_fallback() {
        assert_eq!(
            resolve_xdg_data_home(Some("/custom/data"), Some("/home/alice")),
            Some(PathBuf::from("/custom/data"))
        );
        assert_eq!(
            resolve_xdg_data_home(Some("   "), Some("/home/alice")),
            Some(PathBuf::from("/home/alice").join(".local").join("share"))
        );
        assert_eq!(
            resolve_xdg_data_home(None, Some("/home/alice")),
            Some(PathBuf::from("/home/alice").join(".local").join("share"))
        );
        assert_eq!(resolve_xdg_data_home(None, None), None);
    }

    #[test]
    fn render_desktop_entry_contains_required_keys() {
        let entry = render_desktop_entry(
            Path::new("/home/alice/Apps/Zinc 1.0.AppImage"),
            Path::new("/home/alice/.local/share/icons/hicolor/256x256/apps/org.zinc.app.png"),
        );
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("Type=Application\n"));
        assert!(entry.contains("Name=Zinc\n"));
        assert!(entry.contains("Exec=\"/home/alice/Apps/Zinc 1.0.AppImage\" %U\n"));
        assert!(entry.contains(
            "Icon=/home/alice/.local/share/icons/hicolor/256x256/apps/org.zinc.app.png\n"
        ));
        assert!(entry.contains("StartupWMClass=org.zinc.app\n"));
        assert!(entry.contains("MimeType=x-scheme-handler/zinc;\n"));
    }

    #[test]
    fn installs_icon_and_desktop_entry_and_is_idempotent() {
        let tmp = TempDir::new("idempotent");
        let data_home = tmp.path.join("share");
        let missing_sys = tmp.path.join("sys").join("org.zinc.app.desktop");
        let exec = Path::new("/opt/zinc/zinc-gpui");
        let png = b"\x89PNG\r\n\x1a\nfake-icon";

        let first =
            ensure_desktop_integration_in(&data_home, exec, false, &missing_sys, png).unwrap();
        assert!(first.icon_written);
        assert!(first.desktop_written);
        assert_eq!(std::fs::read(&first.icon_path).unwrap(), png);
        let desktop_text = std::fs::read_to_string(&first.desktop_path).unwrap();
        assert!(desktop_text.contains("Exec=\"/opt/zinc/zinc-gpui\" %U"));
        assert!(desktop_text.contains("StartupWMClass=org.zinc.app"));

        let second =
            ensure_desktop_integration_in(&data_home, exec, false, &missing_sys, png).unwrap();
        assert!(!second.icon_written);
        assert!(!second.desktop_written);
    }

    #[test]
    fn skips_desktop_entry_when_system_desktop_exists_for_non_appimage() {
        let tmp = TempDir::new("sys_skip");
        let data_home = tmp.path.join("share");
        let sys_dir = tmp.path.join("usr_share_apps");
        std::fs::create_dir_all(&sys_dir).unwrap();
        let sys_desktop = sys_dir.join("org.zinc.app.desktop");
        std::fs::write(&sys_desktop, "[Desktop Entry]\nName=Zinc\n").unwrap();

        let out = ensure_desktop_integration_in(
            &data_home,
            Path::new("/usr/bin/zinc-gpui"),
            false,
            &sys_desktop,
            b"png-bytes",
        )
        .unwrap();
        assert!(out.icon_written);
        assert!(!out.desktop_written);
        assert!(!out.desktop_path.exists());
    }

    #[test]
    fn writes_desktop_entry_for_appimage_even_when_system_desktop_exists() {
        let tmp = TempDir::new("appimage_override");
        let data_home = tmp.path.join("share");
        let sys_dir = tmp.path.join("usr_share_apps");
        std::fs::create_dir_all(&sys_dir).unwrap();
        let sys_desktop = sys_dir.join("org.zinc.app.desktop");
        std::fs::write(&sys_desktop, "[Desktop Entry]\nName=Zinc\n").unwrap();

        let out = ensure_desktop_integration_in(
            &data_home,
            Path::new("/home/alice/Downloads/Zinc-linux-x64.AppImage"),
            true,
            &sys_desktop,
            b"png-bytes",
        )
        .unwrap();
        assert!(out.icon_written);
        assert!(out.desktop_written);
        let text = std::fs::read_to_string(&out.desktop_path).unwrap();
        assert!(text.contains("Exec=\"/home/alice/Downloads/Zinc-linux-x64.AppImage\" %U"));
    }

    #[test]
    fn updates_desktop_entry_when_exec_or_icon_changes() {
        let tmp = TempDir::new("update_exec");
        let data_home = tmp.path.join("share");
        let missing_sys = tmp.path.join("missing.desktop");

        let first = ensure_desktop_integration_in(
            &data_home,
            Path::new("/home/alice/Zinc-0.1.0.AppImage"),
            true,
            &missing_sys,
            b"png-v1",
        )
        .unwrap();
        assert!(first.icon_written && first.desktop_written);

        let second = ensure_desktop_integration_in(
            &data_home,
            Path::new("/home/alice/Zinc-0.2.0.AppImage"),
            true,
            &missing_sys,
            b"png-v2-longer",
        )
        .unwrap();
        assert!(second.icon_written);
        assert!(second.desktop_written);
        assert_eq!(std::fs::read(&second.icon_path).unwrap(), b"png-v2-longer");
        let text = std::fs::read_to_string(&second.desktop_path).unwrap();
        assert!(text.contains("Exec=\"/home/alice/Zinc-0.2.0.AppImage\" %U"));
    }

    #[test]
    fn skip_env_flag_parsing() {
        assert!(should_skip_for_env_value(Some("1")));
        assert!(should_skip_for_env_value(Some("true")));
        assert!(!should_skip_for_env_value(Some("0")));
        assert!(!should_skip_for_env_value(None));
    }
}
