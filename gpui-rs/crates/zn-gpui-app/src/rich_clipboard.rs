//! Cross-platform rich-HTML + plain-text native clipboard writer for Zinc's Universal
//! Floating Citation Picker ("SmartCite Anywhere").
//!
//! Writes BOTH plain text AND rich HTML to the OS clipboard so pasting into Google Docs,
//! Notion, Word, Apple Pages, LibreOffice, or email preserves italics, bold, and superscripts,
//! while plain-text targets (terminals, LaTeX/Markdown editors) still receive clean text.
//!
//! - **Windows**: Pure Win32 `OpenClipboard` + `CF_UNICODETEXT` + `CF_HTML` (`build_cf_html`).
//! - **macOS**: Native `NSPasteboard` (`public.utf8-plain-text` + `public.html`).
//! - **Linux Wayland**: `wl-copy` with proper child reaping and plain-text primary-selection
//!   fallback, checked before `DISPLAY` so Wayland sessions with XWayland use Wayland natively,
//!   plus native XDG Desktop Portal `RemoteDesktop` (`zbus`) synthetic paste when `wtype` is not
//!   installed (works on COSMIC, GNOME, and KDE without extra binaries).
//! - **Linux X11**: Native `x11rb` multi-target selection owner serving `UTF8_STRING`,
//!   `text/plain;charset=utf-8`, and `text/html` simultaneously.
//! - **wasm32 / headless**: No-op (`false`), leaving GPUI's built-in plain-text clipboard active.

use std::ffi::OsStr;

/// Native Linux clipboard backend selected from display environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxClipboardBackend {
    Wayland,
    X11,
    None,
}

/// Select the Linux clipboard backend from `WAYLAND_DISPLAY` and `DISPLAY`.
///
/// Always checks `WAYLAND_DISPLAY` BEFORE `DISPLAY` so Wayland sessions that also expose
/// XWayland (`DISPLAY` set) write directly to the Wayland clipboard first.
pub fn select_linux_clipboard_backend(
    wayland_display: Option<&OsStr>,
    x11_display: Option<&OsStr>,
) -> LinuxClipboardBackend {
    if wayland_display.is_some_and(|v| !v.is_empty()) {
        LinuxClipboardBackend::Wayland
    } else if x11_display.is_some_and(|v| !v.is_empty()) {
        LinuxClipboardBackend::X11
    } else {
        LinuxClipboardBackend::None
    }
}

/// Choose the primary MIME type for `wl-copy` based on whether `html` carries rich markup.
pub fn wayland_clipboard_mime(html: &str) -> &'static str {
    let trimmed = html.trim();
    if !trimmed.is_empty() && trimmed.contains('<') {
        "text/html"
    } else {
        "text/plain;charset=utf-8"
    }
}

/// Linux evdev keycode for Left Control (`KEY_LEFTCTRL`).
pub const WAYLAND_EVDEV_KEY_LEFTCTRL: i32 = 29;
/// Linux evdev keycode for `V` (`KEY_V`).
pub const WAYLAND_EVDEV_KEY_V: i32 = 47;
/// XDG `RemoteDesktop` portal key-pressed state.
pub const WAYLAND_EVDEV_KEY_PRESSED: u32 = 1;
/// XDG `RemoteDesktop` portal key-released state.
pub const WAYLAND_EVDEV_KEY_RELEASED: u32 = 0;

/// Ordered Linux evdev `(keycode, state)` sequence for synthetic `Ctrl+V` paste via the XDG
/// `RemoteDesktop` portal (`NotifyKeyboardKeycode`).
pub const fn wayland_paste_evdev_sequence() -> [(i32, u32); 4] {
    [
        (WAYLAND_EVDEV_KEY_LEFTCTRL, WAYLAND_EVDEV_KEY_PRESSED),
        (WAYLAND_EVDEV_KEY_V, WAYLAND_EVDEV_KEY_PRESSED),
        (WAYLAND_EVDEV_KEY_V, WAYLAND_EVDEV_KEY_RELEASED),
        (WAYLAND_EVDEV_KEY_LEFTCTRL, WAYLAND_EVDEV_KEY_RELEASED),
    ]
}

/// Resolve the persisted Wayland XDG `RemoteDesktop` portal restore-token file path alongside
/// `prefs.json` (`<prefs_dir>/remote-desktop-token`).
#[cfg(not(target_arch = "wasm32"))]
pub fn remote_desktop_token_path() -> Option<std::path::PathBuf> {
    remote_desktop_token_path_from_prefs(zn_ui_state::backend::prefs_path().as_deref())
}

#[cfg(not(target_arch = "wasm32"))]
fn remote_desktop_token_path_from_prefs(
    prefs_file: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    prefs_file
        .and_then(|p| p.parent())
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("remote-desktop-token"))
}

/// Extract the HTML fragment (or full HTML body) from a Windows `CF_HTML` clipboard payload.
pub fn extract_cf_html_fragment(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut start_frag: Option<usize> = None;
    let mut end_frag: Option<usize> = None;
    let mut start_html: Option<usize> = None;
    let mut end_html: Option<usize> = None;

    for line in raw.lines().take(12) {
        if let Some((k, v)) = line.split_once(':') {
            let parsed = v.trim().parse::<usize>().ok();
            match k.trim() {
                "StartFragment" => start_frag = parsed,
                "EndFragment" => end_frag = parsed,
                "StartHTML" => start_html = parsed,
                "EndHTML" => end_html = parsed,
                _ => {}
            }
        }
    }

    if let (Some(s), Some(e)) = (start_frag, end_frag)
        && s < e
        && e <= bytes.len()
        && let Ok(slice) = std::str::from_utf8(&bytes[s..e])
    {
        return slice.to_owned();
    }
    if let (Some(s), Some(e)) = (start_html, end_html)
        && s < e
        && e <= bytes.len()
        && let Ok(slice) = std::str::from_utf8(&bytes[s..e])
    {
        return slice.to_owned();
    }
    raw.to_owned()
}

/// Read `(plain_text, rich_html)` from the native OS clipboard so Clipboard Format & Refresh can
/// inspect `#zn-cite:` rich-HTML anchors pasted from Google Docs, Word, LibreOffice, or email.
pub fn read_plain_and_html() -> (Option<String>, Option<String>) {
    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    {
        windows::read()
    }
    #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
    {
        macos::read()
    }
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    {
        linux::read()
    }
    #[cfg(not(any(
        all(target_os = "windows", not(target_arch = "wasm32")),
        all(target_os = "macos", not(target_arch = "wasm32")),
        all(target_os = "linux", not(target_arch = "wasm32")),
    )))]
    {
        (None, None)
    }
}

/// Write BOTH `plain` text and `html` fragment to the OS clipboard.
/// Returns `true` if the native rich clipboard write succeeded.
pub fn write_plain_and_html(plain: &str, html: &str) -> bool {
    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    {
        windows::write(plain, html)
    }
    #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
    {
        macos::write(plain, html)
    }
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    {
        linux::write(plain, html)
    }
    #[cfg(not(any(
        all(target_os = "windows", not(target_arch = "wasm32")),
        all(target_os = "macos", not(target_arch = "wasm32")),
        all(target_os = "linux", not(target_arch = "wasm32")),
    )))]
    {
        let _ = (plain, html);
        false
    }
}

/// Dispatch a synthetic paste keystroke (`Ctrl+V` on Windows/Linux, `Cmd+V` on macOS) into the
/// previously focused writing application. Returns `true` iff the OS paste event was dispatched;
/// returns `false` cleanly on `wasm32`, headless tests, or Wayland compositors blocking synthetic
/// input so the UI can show a graceful `"Copied — press Ctrl+V"` hint.
pub fn paste_into_previous_window() -> bool {
    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    {
        windows::paste()
    }
    #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
    {
        macos::paste()
    }
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    {
        linux::paste()
    }
    #[cfg(not(any(
        all(target_os = "windows", not(target_arch = "wasm32")),
        all(target_os = "macos", not(target_arch = "wasm32")),
        all(target_os = "linux", not(target_arch = "wasm32")),
    )))]
    {
        false
    }
}

#[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
mod windows {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use crate::win_native::build_cf_html;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const INPUT_KEYBOARD: u32 = 1;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const VK_CONTROL: u16 = 0x11;
    const VK_V: u16 = 0x56;

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(
        dead_code,
        reason = "Win32 INPUT union requires full MOUSEINPUT layout for exact size_of::<Input>()"
    )]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeybdInput {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(
        dead_code,
        reason = "Win32 INPUT union requires full HARDWAREINPUT variant"
    )]
    struct HardwareInput {
        u_msg: u32,
        w_param_l: u16,
        w_param_h: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(
        dead_code,
        reason = "Win32 INPUT union requires mi/hi variants so sizeof(INPUT) matches user32 ABI"
    )]
    union InputUnion {
        mi: MouseInput,
        ki: KeybdInput,
        hi: HardwareInput,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct Input {
        kind: u32,
        u: InputUnion,
    }

    fn key_input(vk: u16, flags: u32) -> Input {
        Input {
            kind: INPUT_KEYBOARD,
            u: InputUnion {
                ki: KeybdInput {
                    w_vk: vk,
                    w_scan: 0,
                    dw_flags: flags,
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
        fn GlobalSize(mem: *mut c_void) -> usize;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn CloseClipboard() -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    }

    pub(super) fn paste() -> bool {
        if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
            return false;
        }
        let inputs = [
            key_input(VK_CONTROL, 0),
            key_input(VK_V, 0),
            key_input(VK_V, KEYEVENTF_KEYUP),
            key_input(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        // SAFETY: `inputs` is a contiguous initialized array of 4 Win32 `INPUT` structs with
        // exact `size_of::<Input>() as i32` ABI size.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<Input>() as i32,
            )
        };
        sent == inputs.len() as u32
    }

    fn alloc_hglobal(bytes: &[u8]) -> *mut c_void {
        // SAFETY: GlobalAlloc / GlobalLock / copy_nonoverlapping / GlobalUnlock operate on a
        // freshly allocated buffer of exact length `bytes.len()`.
        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if hmem.is_null() {
                return null_mut();
            }
            let dst = GlobalLock(hmem) as *mut u8;
            if dst.is_null() {
                GlobalFree(hmem);
                return null_mut();
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            GlobalUnlock(hmem);
            hmem
        }
    }

    pub(super) fn write(plain: &str, html: &str) -> bool {
        let wide_plain: Vec<u16> = plain.encode_utf16().chain(Some(0)).collect();
        let plain_bytes: &[u8] =
            // SAFETY: u16 slice has valid initialized memory of length `wide_plain.len() * 2`.
            unsafe { std::slice::from_raw_parts(wide_plain.as_ptr() as *const u8, wide_plain.len() * 2) };

        let mut cf_html_bytes = build_cf_html(html);
        cf_html_bytes.push(0);

        let fmt_name: Vec<u16> = "HTML Format".encode_utf16().chain(Some(0)).collect();

        // SAFETY: Standard Win32 clipboard transaction; CloseClipboard always pairs OpenClipboard.
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return false;
            }
            let _ = EmptyClipboard();

            let mut ok = false;
            let h_plain = alloc_hglobal(plain_bytes);
            if !h_plain.is_null() {
                if SetClipboardData(CF_UNICODETEXT, h_plain).is_null() {
                    GlobalFree(h_plain);
                } else {
                    ok = true;
                }
            }

            let cf_html_id = RegisterClipboardFormatW(fmt_name.as_ptr());
            if cf_html_id != 0 {
                let h_html = alloc_hglobal(&cf_html_bytes);
                if !h_html.is_null() {
                    if SetClipboardData(cf_html_id, h_html).is_null() {
                        GlobalFree(h_html);
                    } else {
                        ok = true;
                    }
                }
            }

            CloseClipboard();
            ok
        }
    }

    pub(super) fn read() -> (Option<String>, Option<String>) {
        use super::extract_cf_html_fragment;

        let fmt_name: Vec<u16> = "HTML Format".encode_utf16().chain(Some(0)).collect();
        // SAFETY: Standard Win32 clipboard read; CloseClipboard always pairs OpenClipboard.
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return (None, None);
            }
            let mut plain: Option<String> = None;
            let h_plain = GetClipboardData(CF_UNICODETEXT);
            if !h_plain.is_null() {
                let sz = GlobalSize(h_plain);
                let ptr = GlobalLock(h_plain) as *const u16;
                if !ptr.is_null() && sz >= 2 {
                    let units = sz / 2;
                    let slice = std::slice::from_raw_parts(ptr, units);
                    let len = slice.iter().position(|&c| c == 0).unwrap_or(units);
                    let s = String::from_utf16_lossy(&slice[..len]);
                    if !s.is_empty() {
                        plain = Some(s);
                    }
                    GlobalUnlock(h_plain);
                }
            }

            let mut html: Option<String> = None;
            let cf_html_id = RegisterClipboardFormatW(fmt_name.as_ptr());
            if cf_html_id != 0 {
                let h_html = GetClipboardData(cf_html_id);
                if !h_html.is_null() {
                    let sz = GlobalSize(h_html);
                    let ptr = GlobalLock(h_html) as *const u8;
                    if !ptr.is_null() && sz > 0 {
                        let slice = std::slice::from_raw_parts(ptr, sz);
                        let len = slice.iter().position(|&b| b == 0).unwrap_or(sz);
                        let raw = String::from_utf8_lossy(&slice[..len]);
                        let frag = extract_cf_html_fragment(&raw);
                        if !frag.trim().is_empty() {
                            html = Some(frag);
                        }
                        GlobalUnlock(h_html);
                    }
                }
            }
            CloseClipboard();
            (plain, html)
        }
    }
}

#[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
mod macos {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeHTML, NSPasteboardTypeString};
    use objc2_foundation::NSString;

    pub(super) fn write(plain: &str, html: &str) -> bool {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let ns_plain = NSString::from_str(plain);
        let ns_html = NSString::from_str(html);
        // SAFETY: NSPasteboardTypeString and NSPasteboardTypeHTML are constant AppKit externs.
        let (ok_html, ok_plain) = unsafe {
            let h = pb.setString_forType(&ns_html, NSPasteboardTypeHTML);
            let p = pb.setString_forType(&ns_plain, NSPasteboardTypeString);
            (h, p)
        };
        ok_html || ok_plain
    }

    pub(super) fn read() -> (Option<String>, Option<String>) {
        let pb = NSPasteboard::generalPasteboard();
        // SAFETY: NSPasteboardTypeString and NSPasteboardTypeHTML are constant AppKit externs.
        unsafe {
            let html = pb
                .stringForType(NSPasteboardTypeHTML)
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty());
            let plain = pb
                .stringForType(NSPasteboardTypeString)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty());
            (plain, html)
        }
    }

    pub(super) fn paste() -> bool {
        if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
            return false;
        }
        std::process::Command::new("osascript")
            .args([
                "-e",
                r#"tell application "System Events" to keystroke "v" using command down"#,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
mod linux {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
        WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

    use super::{
        LinuxClipboardBackend, select_linux_clipboard_backend, wayland_clipboard_mime,
        wayland_paste_evdev_sequence,
    };

    static OWNER_GEN: AtomicU64 = AtomicU64::new(0);
    static PORTAL_SEQ: AtomicU64 = AtomicU64::new(1);
    static REMOTE_DESKTOP_SESSION: OnceLock<Mutex<Option<WaylandRemoteDesktopSession>>> =
        OnceLock::new();

    struct WaylandRemoteDesktopSession {
        conn: zbus::blocking::Connection,
        session_path: OwnedObjectPath,
    }

    enum PortalError {
        Denied(u32),
        Other(String),
    }

    fn run_cmd_ok(program: &str, args: &[&str]) -> bool {
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn close_portal_session(conn: &zbus::blocking::Connection, session_path: &OwnedObjectPath) {
        if let Ok(session_proxy) = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.portal.Desktop",
            session_path.as_str(),
            "org.freedesktop.portal.Session",
        ) {
            let _ = session_proxy.call::<_, _, ()>("Close", &());
        }
    }

    fn load_remote_desktop_restore_token() -> Option<String> {
        let path = super::remote_desktop_token_path()?;
        let raw = std::fs::read_to_string(path).ok()?;
        let token = raw.trim();
        if token.is_empty() {
            None
        } else {
            Some(token.to_owned())
        }
    }

    fn save_remote_desktop_restore_token(token: &str) {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(path) = super::remote_desktop_token_path() else {
            return;
        };
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            log::debug!("zinc rich-clipboard: failed to create restore token dir: {err}");
            return;
        }
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(err) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
                    log::debug!(
                        "zinc rich-clipboard: failed to tighten restore token permissions: {err}"
                    );
                }
                if let Err(err) = file.write_all(trimmed.as_bytes()) {
                    log::debug!("zinc rich-clipboard: failed to write restore token: {err}");
                }
            }
            Err(err) => {
                log::debug!("zinc rich-clipboard: failed to open restore token file: {err}");
            }
        }
    }

    fn wait_for_portal_response(
        mut iter: zbus::blocking::proxy::SignalIterator<'_>,
    ) -> Result<HashMap<String, OwnedValue>, PortalError> {
        let Some(msg) = iter.next() else {
            return Err(PortalError::Other(
                "Wayland RemoteDesktop portal closed before responding".to_owned(),
            ));
        };
        let (response_code, results) = msg
            .body()
            .deserialize::<(u32, HashMap<String, OwnedValue>)>()
            .map_err(|e| {
                PortalError::Other(format!("Invalid portal Request::Response payload: {e}"))
            })?;
        match response_code {
            0 => Ok(results),
            other => Err(PortalError::Denied(other)),
        }
    }

    fn call_portal_request<F>(
        conn: &zbus::blocking::Connection,
        unique_name: &str,
        handle_token: &str,
        invoke: F,
    ) -> Result<HashMap<String, OwnedValue>, PortalError>
    where
        F: FnOnce() -> zbus::Result<OwnedObjectPath>,
    {
        let expected_req =
            format!("/org/freedesktop/portal/desktop/request/{unique_name}/{handle_token}");
        let req_proxy = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.portal.Desktop",
            expected_req.as_str(),
            "org.freedesktop.portal.Request",
        )
        .map_err(|e| PortalError::Other(e.to_string()))?;
        let resp_iter = req_proxy
            .receive_signal("Response")
            .map_err(|e| PortalError::Other(e.to_string()))?;

        let req_path = invoke().map_err(|e| PortalError::Other(e.to_string()))?;

        if req_path.as_str() == expected_req {
            wait_for_portal_response(resp_iter)
        } else {
            drop(resp_iter);
            let alt_proxy = zbus::blocking::Proxy::new(
                conn,
                "org.freedesktop.portal.Desktop",
                req_path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .map_err(|e| PortalError::Other(e.to_string()))?;
            let alt_iter = alt_proxy
                .receive_signal("Response")
                .map_err(|e| PortalError::Other(e.to_string()))?;
            wait_for_portal_response(alt_iter)
        }
    }

    fn extract_result_string(
        results: &mut HashMap<String, OwnedValue>,
        key: &str,
    ) -> Option<String> {
        let val = results.remove(key)?;
        if let Ok(cloned) = val.try_clone()
            && let Ok(s) = String::try_from(cloned)
            && !s.is_empty()
        {
            return Some(s);
        }
        if let Ok(p) = OwnedObjectPath::try_from(val) {
            let s = p.as_str();
            if !s.is_empty() {
                return Some(s.to_owned());
            }
        }
        None
    }

    fn create_wayland_remote_desktop_session() -> Result<WaylandRemoteDesktopSession, PortalError> {
        let conn =
            zbus::blocking::Connection::session().map_err(|e| PortalError::Other(e.to_string()))?;
        let proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.RemoteDesktop",
        )
        .map_err(|e| PortalError::Other(e.to_string()))?;

        let version: u32 = proxy
            .get_property("version")
            .map_err(|e| PortalError::Other(e.to_string()))?;

        let unique_name = conn
            .unique_name()
            .ok_or_else(|| PortalError::Other("no D-Bus unique name".to_owned()))?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let seq = PORTAL_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = format!("zinc_rd_{}_{}", std::process::id(), seq);
        let session_token = format!("{base}_sess");

        let create_token = format!("{base}_create");
        let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
        create_opts.insert("handle_token", Value::from(create_token.as_str()));
        create_opts.insert("session_handle_token", Value::from(session_token.as_str()));
        let mut create_results = call_portal_request(&conn, &unique_name, &create_token, || {
            proxy.call("CreateSession", &(create_opts,))
        })?;

        let fallback_session_path =
            format!("/org/freedesktop/portal/desktop/session/{unique_name}/{session_token}");
        let session_path_str = extract_result_string(&mut create_results, "session_handle")
            .unwrap_or(fallback_session_path);
        let session_path = OwnedObjectPath::try_from(session_path_str)
            .map_err(|e| PortalError::Other(e.to_string()))?;

        let select_token = format!("{base}_select");
        let saved_restore_token = if version >= 2 {
            load_remote_desktop_restore_token()
        } else {
            None
        };
        let mut select_opts: HashMap<&str, Value<'_>> = HashMap::new();
        select_opts.insert("handle_token", Value::from(select_token.as_str()));
        select_opts.insert("types", Value::U32(1));
        if version >= 2 {
            select_opts.insert("persist_mode", Value::U32(2));
            if let Some(ref token) = saved_restore_token {
                select_opts.insert("restore_token", Value::from(token.as_str()));
            }
        }
        if let Err(err) = call_portal_request(&conn, &unique_name, &select_token, || {
            let session_obj = ObjectPath::from(&session_path);
            proxy.call("SelectDevices", &(session_obj, select_opts))
        }) {
            close_portal_session(&conn, &session_path);
            return Err(err);
        }

        let start_token = format!("{base}_start");
        let mut start_opts: HashMap<&str, Value<'_>> = HashMap::new();
        start_opts.insert("handle_token", Value::from(start_token.as_str()));
        let mut start_results = match call_portal_request(&conn, &unique_name, &start_token, || {
            let session_obj = ObjectPath::from(&session_path);
            proxy.call("Start", &(session_obj, "", start_opts))
        }) {
            Ok(results) => results,
            Err(err) => {
                close_portal_session(&conn, &session_path);
                return Err(err);
            }
        };

        if let Some(new_token) = extract_result_string(&mut start_results, "restore_token") {
            save_remote_desktop_restore_token(&new_token);
        }

        Ok(WaylandRemoteDesktopSession { conn, session_path })
    }

    fn send_ctrl_v_on_session(session: &WaylandRemoteDesktopSession) -> Result<(), String> {
        let proxy = zbus::blocking::Proxy::new(
            &session.conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.RemoteDesktop",
        )
        .map_err(|e| e.to_string())?;

        for (keycode, state) in wayland_paste_evdev_sequence() {
            let session_obj = ObjectPath::from(&session.session_path);
            let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
            proxy
                .call::<_, _, ()>(
                    "NotifyKeyboardKeycode",
                    &(session_obj, empty_opts, keycode, state),
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn paste_via_wayland_remote_desktop() -> bool {
        let cache = REMOTE_DESKTOP_SESSION.get_or_init(|| Mutex::new(None));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(session) = guard.as_ref() {
            match send_ctrl_v_on_session(session) {
                Ok(()) => return true,
                Err(err) => {
                    log::debug!(
                        "zinc rich-clipboard: cached Wayland RemoteDesktop session failed ({err}); recreating once"
                    );
                    if let Some(stale) = guard.take() {
                        close_portal_session(&stale.conn, &stale.session_path);
                    }
                }
            }
        }

        match create_wayland_remote_desktop_session() {
            Ok(session) => match send_ctrl_v_on_session(&session) {
                Ok(()) => {
                    *guard = Some(session);
                    true
                }
                Err(err) => {
                    log::debug!(
                        "zinc rich-clipboard: Wayland RemoteDesktop NotifyKeyboardKeycode failed: {err}"
                    );
                    close_portal_session(&session.conn, &session.session_path);
                    false
                }
            },
            Err(PortalError::Denied(code)) => {
                log::debug!(
                    "zinc rich-clipboard: Wayland RemoteDesktop portal denied or cancelled (code {code})"
                );
                false
            }
            Err(PortalError::Other(err)) => {
                log::debug!("zinc rich-clipboard: Wayland RemoteDesktop portal unavailable: {err}");
                false
            }
        }
    }

    pub(super) fn paste() -> bool {
        if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
            return false;
        }
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY");
        let x11_display = std::env::var_os("DISPLAY");
        if wayland_display.as_deref().is_some_and(|v| !v.is_empty()) {
            if run_cmd_ok("wtype", &["-M", "ctrl", "-k", "v", "-m", "ctrl"]) {
                return true;
            }
            if paste_via_wayland_remote_desktop() {
                return true;
            }
            if run_cmd_ok("ydotool", &["key", "29:1", "47:1", "47:0", "29:0"]) {
                return true;
            }
        }
        if x11_display.as_deref().is_some_and(|v| !v.is_empty())
            && run_cmd_ok("xdotool", &["key", "--clearmodifiers", "ctrl+v"])
        {
            return true;
        }
        false
    }

    pub(super) fn read() -> (Option<String>, Option<String>) {
        if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
            return (None, None);
        }
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY");
        let x11_display = std::env::var_os("DISPLAY");
        match select_linux_clipboard_backend(wayland_display.as_deref(), x11_display.as_deref()) {
            LinuxClipboardBackend::Wayland => {
                if let Some(types_raw) = run_cmd_capture("wl-paste", &["--list-types"]) {
                    let has_html = types_raw.lines().any(|l| l.trim().starts_with("text/html"));
                    let html_mime = types_raw
                        .lines()
                        .map(str::trim)
                        .find(|l| *l == "text/html" || l.starts_with("text/html;"));
                    let plain_mime = types_raw.lines().map(str::trim).find(|l| {
                        *l == "text/plain;charset=utf-8"
                            || *l == "UTF8_STRING"
                            || *l == "text/plain"
                    });
                    let html = if has_html {
                        run_cmd_capture(
                            "wl-paste",
                            &["--no-newline", "--type", html_mime.unwrap_or("text/html")],
                        )
                    } else {
                        None
                    };
                    let plain = plain_mime
                        .and_then(|m| run_cmd_capture("wl-paste", &["--no-newline", "--type", m]))
                        .or_else(|| {
                            if html.is_none() {
                                run_cmd_capture("wl-paste", &["--no-newline"])
                            } else {
                                None
                            }
                        });
                    return (plain, html);
                }
                if x11_display.as_deref().is_some_and(|v| !v.is_empty()) {
                    return read_x11();
                }
                (None, None)
            }
            LinuxClipboardBackend::X11 => read_x11(),
            LinuxClipboardBackend::None => (None, None),
        }
    }

    fn run_cmd_capture(program: &str, args: &[&str]) -> Option<String> {
        let out = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() || out.stdout.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if text.is_empty() { None } else { Some(text) }
    }

    fn read_x11() -> (Option<String>, Option<String>) {
        let html = run_cmd_capture("xclip", &["-o", "-selection", "clipboard", "-t", "text/html"]);
        let plain =
            run_cmd_capture("xclip", &["-o", "-selection", "clipboard", "-t", "UTF8_STRING"])
                .or_else(|| run_cmd_capture("xclip", &["-o", "-selection", "clipboard"]))
                .or_else(|| run_cmd_capture("xsel", &["--clipboard", "--output"]));
        (plain, html)
    }

    pub(super) fn write(plain: &str, html: &str) -> bool {
        if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
            return false;
        }
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY");
        let x11_display = std::env::var_os("DISPLAY");
        match select_linux_clipboard_backend(wayland_display.as_deref(), x11_display.as_deref()) {
            LinuxClipboardBackend::Wayland => {
                if write_wayland(plain, html) {
                    return true;
                }
                // If `wl-copy` is unavailable on a Wayland session with XWayland, fall back to
                // the X11 multi-target owner so both `text/html` and `text/plain` are offered.
                if x11_display.as_deref().is_some_and(|v| !v.is_empty()) {
                    return spawn_x11_rich_owner(plain, html);
                }
                false
            }
            LinuxClipboardBackend::X11 => spawn_x11_rich_owner(plain, html),
            LinuxClipboardBackend::None => false,
        }
    }

    fn run_wl_copy(args: &[&str], payload: &[u8]) -> bool {
        let Ok(mut child) = std::process::Command::new("wl-copy")
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            if stdin.write_all(payload).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            // Dropping `stdin` closes the pipe so `wl-copy` sees EOF, forks, and exits.
        }
        // Reap the short-lived `wl-copy` parent process so we never leak zombie children.
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        // Defensive fallback if a wrapper stays in the foreground: reap on a
                        // background thread so we neither freeze the UI nor leak a zombie.
                        let _ = std::thread::Builder::new()
                            .name("zinc-wl-copy-reap".to_owned())
                            .spawn(move || {
                                let _ = child.wait();
                            });
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return false,
            }
        }
    }

    fn write_wayland(plain: &str, html: &str) -> bool {
        let mime = wayland_clipboard_mime(html);
        if mime == "text/html" {
            if !run_wl_copy(&["--type", "text/html"], html.as_bytes()) {
                return false;
            }
            // `wl-copy` advertises a single MIME type per selection on the regular clipboard, so
            // also publish the plain-text fallback to the Wayland primary selection asynchronously
            // on a background thread so the UI thread never blocks for a second `wl-copy` spawn.
            if !plain.is_empty() {
                let plain_bytes = plain.as_bytes().to_vec();
                let _ = std::thread::Builder::new()
                    .name("zinc-wl-copy-primary".to_owned())
                    .spawn(move || {
                        let _ = run_wl_copy(
                            &["--primary", "--type", "text/plain;charset=utf-8"],
                            &plain_bytes,
                        );
                    });
            }
            true
        } else {
            run_wl_copy(&["--type", "text/plain;charset=utf-8"], plain.as_bytes())
        }
    }

    fn intern(conn: &RustConnection, name: &[u8]) -> Option<u32> {
        conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom)
    }

    fn spawn_x11_rich_owner(plain: &str, html: &str) -> bool {
        let plain_owned = plain.as_bytes().to_vec();
        let html_owned = html.as_bytes().to_vec();
        let gen_id = OWNER_GEN.fetch_add(1, Ordering::SeqCst) + 1;

        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let spawned = std::thread::Builder::new()
            .name("zinc-x11-rich-clip".to_owned())
            .spawn(move || {
                let Ok((conn, screen_num)) = RustConnection::connect(None) else {
                    let _ = tx.send(false);
                    return;
                };
                let root = conn.setup().roots[screen_num].root;
                let Ok(win) = conn.generate_id() else {
                    let _ = tx.send(false);
                    return;
                };
                if conn
                    .create_window(
                        x11rb::COPY_DEPTH_FROM_PARENT,
                        win,
                        root,
                        0,
                        0,
                        1,
                        1,
                        0,
                        WindowClass::INPUT_OUTPUT,
                        0,
                        &CreateWindowAux::new(),
                    )
                    .is_err()
                {
                    let _ = tx.send(false);
                    return;
                }

                let (
                    Some(clipboard),
                    Some(targets),
                    Some(utf8_string),
                    Some(text_plain_utf8),
                    Some(text_plain),
                    Some(text_html),
                ) = (
                    intern(&conn, b"CLIPBOARD"),
                    intern(&conn, b"TARGETS"),
                    intern(&conn, b"UTF8_STRING"),
                    intern(&conn, b"text/plain;charset=utf-8"),
                    intern(&conn, b"text/plain"),
                    intern(&conn, b"text/html"),
                )
                else {
                    let _ = tx.send(false);
                    return;
                };

                if conn
                    .set_selection_owner(win, clipboard, x11rb::CURRENT_TIME)
                    .is_err()
                    || conn.flush().is_err()
                {
                    let _ = tx.send(false);
                    return;
                }
                let _ = tx.send(true);

                let supported_targets: [u32; 6] = [
                    targets,
                    text_html,
                    utf8_string,
                    text_plain_utf8,
                    text_plain,
                    u32::from(AtomEnum::STRING),
                ];

                // Serve clipboard requests until replaced by another copy, SelectionClear, or 10 min.
                let deadline = Instant::now() + Duration::from_secs(600);
                while OWNER_GEN.load(Ordering::Acquire) == gen_id && Instant::now() < deadline {
                    match conn.poll_for_event() {
                        Ok(Some(Event::SelectionClear(_))) => break,
                        Ok(Some(Event::SelectionRequest(req))) => {
                            let prop = if req.property == 0 {
                                req.target
                            } else {
                                req.property
                            };
                            let mut sent_prop = prop;
                            if req.target == targets {
                                let _ = conn.change_property32(
                                    PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    AtomEnum::ATOM,
                                    &supported_targets,
                                );
                            } else if req.target == text_html {
                                let _ = conn.change_property8(
                                    PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    text_html,
                                    &html_owned,
                                );
                            } else if req.target == utf8_string
                                || req.target == text_plain_utf8
                                || req.target == text_plain
                                || req.target == u32::from(AtomEnum::STRING)
                            {
                                let _ = conn.change_property8(
                                    PropMode::REPLACE,
                                    req.requestor,
                                    prop,
                                    req.target,
                                    &plain_owned,
                                );
                            } else {
                                sent_prop = 0;
                            }
                            let notify = SelectionNotifyEvent {
                                response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                                sequence: 0,
                                time: req.time,
                                requestor: req.requestor,
                                selection: req.selection,
                                target: req.target,
                                property: sent_prop,
                            };
                            let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                            let _ = conn.flush();
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                        Err(_) => break,
                    }
                }
                let _ = conn.destroy_window(win);
                let _ = conn.flush();
            });

        if spawned.is_err() {
            return false;
        }
        rx.recv_timeout(Duration::from_millis(250)).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{
        LinuxClipboardBackend, extract_cf_html_fragment, select_linux_clipboard_backend,
        wayland_clipboard_mime,
    };

    #[test]
    fn extract_cf_html_fragment_parses_header_offsets_and_falls_back_cleanly() {
        let fragment = r##"<a href="#zn-cite:v1:smith2024">(Smith, 2024)</a>"##;
        let prefix = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000222\r\nStartFragment:0000000141\r\nEndFragment:0000000189\r\n<html><body><!--StartFragment-->";
        let suffix = "<!--EndFragment--></body></html>";
        let raw = format!("{prefix}{fragment}{suffix}");
        let start = raw.find(fragment).expect("fragment start");
        let end = start + fragment.len();
        let exact = format!(
            "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\n"
        );
        let pad_len = start.saturating_sub(exact.len());
        let doc = format!("{exact}{}{fragment}{suffix}", " ".repeat(pad_len));
        assert_eq!(extract_cf_html_fragment(&doc), fragment);
        assert_eq!(extract_cf_html_fragment(fragment), fragment);
    }

    #[test]
    fn selects_wayland_before_x11_when_both_displays_are_set() {
        assert_eq!(
            select_linux_clipboard_backend(Some(OsStr::new("wayland-0")), Some(OsStr::new(":0"))),
            LinuxClipboardBackend::Wayland,
            "WAYLAND_DISPLAY must take priority over XWayland DISPLAY"
        );
        assert_eq!(
            select_linux_clipboard_backend(Some(OsStr::new("wayland-1")), None),
            LinuxClipboardBackend::Wayland
        );
        assert_eq!(
            select_linux_clipboard_backend(None, Some(OsStr::new(":0"))),
            LinuxClipboardBackend::X11
        );
        assert_eq!(
            select_linux_clipboard_backend(Some(OsStr::new("")), Some(OsStr::new(":0"))),
            LinuxClipboardBackend::X11,
            "empty WAYLAND_DISPLAY should fall back to X11"
        );
        assert_eq!(
            select_linux_clipboard_backend(None, None),
            LinuxClipboardBackend::None
        );
    }

    #[test]
    fn wayland_mime_uses_html_only_for_rich_markup() {
        assert_eq!(
            wayland_clipboard_mime("<i>Smith</i> et al., 2026"),
            "text/html"
        );
        assert_eq!(
            wayland_clipboard_mime("Smith et al., 2026"),
            "text/plain;charset=utf-8"
        );
        assert_eq!(wayland_clipboard_mime(""), "text/plain;charset=utf-8");
    }

    #[test]
    fn paste_into_previous_window_is_noop_in_tests() {
        assert!(!super::paste_into_previous_window());
    }

    #[test]
    fn wayland_paste_evdev_sequence_presses_and_releases_ctrl_v() {
        assert_eq!(
            super::wayland_paste_evdev_sequence(),
            [(29, 1), (47, 1), (47, 0), (29, 0)]
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn remote_desktop_token_path_sits_next_to_prefs_json() {
        use std::path::{Path, PathBuf};

        assert_eq!(
            super::remote_desktop_token_path_from_prefs(Some(Path::new(
                "/home/user/.config/zinc/prefs.json"
            ))),
            Some(PathBuf::from(
                "/home/user/.config/zinc/remote-desktop-token"
            ))
        );
        assert_eq!(super::remote_desktop_token_path_from_prefs(None), None);
        assert_eq!(
            super::remote_desktop_token_path_from_prefs(Some(Path::new("prefs.json"))),
            None
        );

        let prefs = zn_ui_state::backend::prefs_path();
        let token = super::remote_desktop_token_path();
        assert_eq!(
            token,
            prefs
                .as_deref()
                .and_then(|p| p.parent())
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join("remote-desktop-token"))
        );
    }

    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    #[test]
    fn win32_input_struct_matches_abi_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<super::windows::Input>(), 40);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::size_of::<super::windows::Input>(), 28);
    }
}
