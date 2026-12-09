//! Cross-platform rich-HTML + plain-text native clipboard writer for Zinc's Universal
//! Floating Citation Picker ("SmartCite Anywhere").
//!
//! Writes BOTH plain text AND rich HTML to the OS clipboard so pasting into Google Docs,
//! Notion, Word, Apple Pages, LibreOffice, or email preserves italics, bold, and superscripts,
//! while plain-text targets (terminals, LaTeX/Markdown editors) still receive clean text.
//!
//! - **Windows**: Pure Win32 `OpenClipboard` + `CF_UNICODETEXT` + `CF_HTML` (`build_cf_html`).
//! - **macOS**: Native `NSPasteboard` (`public.utf8-plain-text` + `public.html`).
//! - **Linux X11**: Native `x11rb` multi-target selection owner serving `UTF8_STRING`,
//!   `text/plain;charset=utf-8`, and `text/html` simultaneously.
//! - **Linux Wayland**: `wl-copy --type text/html` fallback when X11 is unavailable.
//! - **wasm32 / headless**: No-op (`false`), leaving GPUI's built-in plain-text clipboard active.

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

#[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
mod windows {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use crate::win_native::build_cf_html;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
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

    static OWNER_GEN: AtomicU64 = AtomicU64::new(0);

    pub(super) fn write(plain: &str, html: &str) -> bool {
        if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
            return false;
        }
        // Prefer X11 multi-target selection owner when DISPLAY is available so both `text/html`
        // and `UTF8_STRING` / `text/plain;charset=utf-8` are offered simultaneously.
        if std::env::var_os("DISPLAY").is_some() && spawn_x11_rich_owner(plain, html) {
            return true;
        }
        // Fallback on pure Wayland: pipe rich HTML to `wl-copy --type text/html` if installed.
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            if let Ok(mut child) = std::process::Command::new("wl-copy")
                .args(["--type", "text/html"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    use std::io::Write;
                    let _ = stdin.write_all(html.as_bytes());
                }
                return true;
            }
        }
        false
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
