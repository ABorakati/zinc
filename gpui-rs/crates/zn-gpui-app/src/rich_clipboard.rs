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
//!   fallback, checked before `DISPLAY` so Wayland sessions with XWayland use Wayland natively.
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
        WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    use super::{LinuxClipboardBackend, select_linux_clipboard_backend, wayland_clipboard_mime};

    static OWNER_GEN: AtomicU64 = AtomicU64::new(0);

    fn run_cmd_ok(program: &str, args: &[&str]) -> bool {
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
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

    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    #[test]
    fn win32_input_struct_matches_abi_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<super::windows::Input>(), 40);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::size_of::<super::windows::Input>(), 28);
    }
}
