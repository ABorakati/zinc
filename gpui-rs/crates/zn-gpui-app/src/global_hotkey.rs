//! Cross-platform global hotkey controller for Zinc's Universal Floating Citation Picker
//! ("SmartCite Anywhere").
//!
//! Zero copyleft dependencies (`MIT OR Apache-2.0` clean-room native OS backends):
//! - **Linux Wayland**: XDG Desktop Portal `org.freedesktop.portal.GlobalShortcuts` over session
//!   D-Bus (`zbus`), with graceful fallback status if the compositor does not expose the portal.
//! - **Linux X11 / XWayland**: Native `x11rb` root-window `GrabKey` across Lock/NumLock masks.
//! - **Windows**: Pure Win32 `RegisterHotKey` / `UnregisterHotKey` on a dedicated message thread.
//! - **macOS**: Native Carbon `RegisterEventHotKey` / `InstallEventHandler` (`Carbon.framework`).
//! - **wasm32 / other**: Non-failing no-op stub.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Parsed cross-platform global hotkey specification (e.g. `Ctrl+Shift+C`, `Cmd+Shift+C`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalHotkeySpec {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    /// Uppercase ASCII letter `'A'..='Z'`, digit `'0'..='9'`, or function key `"F1".."F12"`.
    pub key: String,
}

impl GlobalHotkeySpec {
    /// Parse a user-facing shortcut string like `"Ctrl+Shift+C"`, `"Cmd+Shift+C"`, or `"Alt+F9"`.
    /// Requires at least one modifier key so plain typing is never captured globally.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Shortcut cannot be empty".to_owned());
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut super_key = false;
        let mut key: Option<String> = None;

        for token in trimmed.split('+').map(str::trim).filter(|t| !t.is_empty()) {
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "opt" | "option" => alt = true,
                "shift" => shift = true,
                "cmd" | "command" | "super" | "meta" | "win" => super_key = true,
                other => {
                    if key.is_some() {
                        return Err(format!("Multiple keys in shortcut: {raw}"));
                    }
                    let upper = other.to_ascii_uppercase();
                    if upper.len() == 1
                        && upper
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_alphanumeric())
                    {
                        key = Some(upper);
                    } else if let Some(num) = upper.strip_prefix('F')
                        && let Ok(n) = num.parse::<u8>()
                        && (1..=12).contains(&n)
                    {
                        key = Some(upper);
                    } else {
                        return Err(format!("Unsupported shortcut key: {token}"));
                    }
                }
            }
        }

        if !(ctrl || alt || shift || super_key) {
            return Err("Global shortcut must include at least one modifier (Ctrl, Alt, Shift, or Cmd)".to_owned());
        }
        let key = key.ok_or_else(|| "Global shortcut must include a letter, digit, or F1–F12 key".to_owned())?;
        Ok(Self {
            ctrl,
            alt,
            shift,
            super_key,
            key,
        })
    }

    /// Format as a canonical display string (e.g. `"Ctrl+Shift+C"` or `"Cmd+Shift+C"`).
    pub fn display(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.super_key {
            #[cfg(target_os = "macos")]
            parts.push("Cmd");
            #[cfg(not(target_os = "macos"))]
            parts.push("Super");
        }
        parts.push(&self.key);
        parts.join("+")
    }

    /// Format in XDG `GlobalShortcuts` portal trigger format (e.g. `"CTRL+SHIFT+c"`).
    pub fn xdg_preferred_trigger(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("CTRL".to_owned());
        }
        if self.alt {
            parts.push("ALT".to_owned());
        }
        if self.shift {
            parts.push("SHIFT".to_owned());
        }
        if self.super_key {
            parts.push("LOGO".to_owned());
        }
        if self.key.len() == 1 {
            parts.push(self.key.to_ascii_lowercase());
        } else {
            parts.push(self.key.clone());
        }
        parts.join("+")
    }
}

/// Live status reported by the global hotkey controller for display in Settings > Citations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalHotkeyStatus {
    Disabled,
    Active { shortcut: String, backend: String },
    Unavailable { reason: String },
}

impl GlobalHotkeyStatus {
    pub fn summary(&self) -> String {
        match self {
            Self::Disabled => "Disabled".to_owned(),
            Self::Active { shortcut, backend } => format!("Active ({shortcut} via {backend})"),
            Self::Unavailable { reason } => format!("Unavailable — {reason}"),
        }
    }
}

struct SharedHotkeyState {
    triggered: AtomicBool,
    stop: AtomicBool,
    detached_listener: AtomicBool,
    status: Mutex<GlobalHotkeyStatus>,
}

impl SharedHotkeyState {
    fn new(initial: GlobalHotkeyStatus) -> Self {
        Self {
            triggered: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            detached_listener: AtomicBool::new(false),
            status: Mutex::new(initial),
        }
    }

    fn set_status(&self, status: GlobalHotkeyStatus) {
        let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
        *guard = status;
    }

    fn status(&self) -> GlobalHotkeyStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Handle to the active global hotkey listener thread.
pub struct GlobalHotkeyHandle {
    shortcut: String,
    shared: Arc<SharedHotkeyState>,
    #[cfg(not(target_arch = "wasm32"))]
    thread: Option<std::thread::JoinHandle<()>>,
    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    win_thread_id: Arc<std::sync::atomic::AtomicU32>,
}

impl GlobalHotkeyHandle {
    /// Start listening for `shortcut_str` globally on a dedicated background thread.
    pub fn start(shortcut_str: &str) -> Self {
        let spec = match GlobalHotkeySpec::parse(shortcut_str) {
            Ok(s) => s,
            Err(err) => {
                return Self {
                    shortcut: shortcut_str.to_owned(),
                    shared: Arc::new(SharedHotkeyState::new(GlobalHotkeyStatus::Unavailable {
                        reason: err,
                    })),
                    #[cfg(not(target_arch = "wasm32"))]
                    thread: None,
                    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
                    win_thread_id: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                };
            }
        };

        let shared = Arc::new(SharedHotkeyState::new(GlobalHotkeyStatus::Unavailable {
            reason: "Initializing global shortcut…".to_owned(),
        }));

        #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
        let thread = linux::spawn(spec, Arc::clone(&shared));

        #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
        let (thread, win_thread_id) = windows::spawn(spec, Arc::clone(&shared));

        #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
        let thread = macos::spawn(spec, Arc::clone(&shared));

        #[cfg(not(any(
            all(target_os = "linux", not(target_arch = "wasm32")),
            all(target_os = "windows", not(target_arch = "wasm32")),
            all(target_os = "macos", not(target_arch = "wasm32")),
        )))]
        {
            let _ = spec;
            shared.set_status(GlobalHotkeyStatus::Unavailable {
                reason: "Global shortcuts are not supported on this platform".to_owned(),
            });
            return Self {
                shortcut: shortcut_str.to_owned(),
                shared,
                #[cfg(not(target_arch = "wasm32"))]
                thread: None,
            };
        }

        #[cfg(any(
            all(target_os = "linux", not(target_arch = "wasm32")),
            all(target_os = "windows", not(target_arch = "wasm32")),
            all(target_os = "macos", not(target_arch = "wasm32")),
        ))]
        Self {
            shortcut: shortcut_str.to_owned(),
            shared,
            thread,
            #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
            win_thread_id,
        }
    }

    /// Shortcut string this handle was started with.
    pub fn shortcut(&self) -> &str {
        &self.shortcut
    }

    /// Current live status (safe to poll from UI thread).
    pub fn status(&self) -> GlobalHotkeyStatus {
        self.shared.status()
    }

    /// Returns `true` if the global hotkey fired since the last poll.
    pub fn take_triggered(&self) -> bool {
        self.shared.triggered.swap(false, Ordering::AcqRel)
    }

    /// Stop the listener thread cleanly.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
        {
            let tid = self.win_thread_id.load(Ordering::Acquire);
            if tid != 0 {
                windows::post_quit(tid);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = self.thread.take()
            && !self.shared.detached_listener.load(Ordering::Acquire)
        {
            let _ = handle.join();
        }
    }
}

impl Drop for GlobalHotkeyHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

// -----------------------------------------------------------------------------
// Linux: Wayland XDG GlobalShortcuts portal (zbus) + X11 GrabKey (x11rb)
// -----------------------------------------------------------------------------

#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
mod linux {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, ModMask};
    use x11rb::rust_connection::RustConnection;
    use zbus::zvariant::{OwnedObjectPath, Value};

    use super::{GlobalHotkeySpec, GlobalHotkeyStatus, SharedHotkeyState};

    pub(super) fn spawn(
        spec: GlobalHotkeySpec,
        shared: Arc<SharedHotkeyState>,
    ) -> Option<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("zinc-global-hotkey".to_owned())
            .spawn(move || run_linux(spec, shared))
            .ok()
    }

    fn run_linux(spec: GlobalHotkeySpec, shared: Arc<SharedHotkeyState>) {
        let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();

        // 1. On Wayland, try XDG Desktop Portal GlobalShortcuts first.
        if on_wayland {
            match run_wayland_portal(&spec, &shared) {
                Ok(()) => return,
                Err(portal_err) => {
                    log::debug!("zinc global-hotkey: Wayland GlobalShortcuts portal unavailable: {portal_err}");
                }
            }
        }

        // 2. On X11 (or XWayland if DISPLAY is present), try native X11 GrabKey via x11rb.
        if std::env::var_os("DISPLAY").is_some() {
            match run_x11_grab(&spec, &shared, on_wayland) {
                Ok(()) => return,
                Err(x11_err) => {
                    log::debug!("zinc global-hotkey: X11 GrabKey unavailable: {x11_err}");
                }
            }
        }

        // 3. Graceful fallback with clear status so Settings guides the user.
        let reason = if on_wayland {
            "Wayland compositor did not grant GlobalShortcuts portal — bind a desktop shortcut to `zinc-gpui --cite-picker`"
                .to_owned()
        } else {
            "No X11 or Wayland display available for global shortcuts".to_owned()
        };
        shared.set_status(GlobalHotkeyStatus::Unavailable { reason });
    }

    fn run_wayland_portal(
        spec: &GlobalHotkeySpec,
        shared: &Arc<SharedHotkeyState>,
    ) -> Result<(), String> {
        let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
        let proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.GlobalShortcuts",
        )
        .map_err(|e| e.to_string())?;

        // Probe version property to confirm the compositor implements GlobalShortcuts.
        let _version: u32 = proxy.get_property("version").map_err(|e| e.to_string())?;

        let token = format!("zinc_sc_{}", std::process::id());
        let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
        create_opts.insert("handle_token", Value::from(format!("{token}_create")));
        create_opts.insert("session_handle_token", Value::from(token.clone()));

        let _req_path: OwnedObjectPath = proxy
            .call("CreateSession", &(create_opts,))
            .map_err(|e| e.to_string())?;

        let unique_name = conn
            .unique_name()
            .ok_or_else(|| "no D-Bus unique name".to_owned())?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let session_path_str = format!(
            "/org/freedesktop/portal/desktop/session/{unique_name}/{token}"
        );
        let session_path =
            zbus::zvariant::ObjectPath::try_from(session_path_str.as_str()).map_err(|e| e.to_string())?;

        // Wait briefly for the portal to register the session object, then bind shortcut.
        std::thread::sleep(Duration::from_millis(120));

        let mut sc_props: HashMap<&str, Value<'_>> = HashMap::new();
        sc_props.insert("description", Value::from("Open Zinc Quick Cite Picker"));
        sc_props.insert("preferred_trigger", Value::from(spec.xdg_preferred_trigger()));
        let shortcuts = vec![("open-cite-picker", sc_props)];

        let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
        bind_opts.insert("handle_token", Value::from(format!("{token}_bind")));

        let _bind_req: OwnedObjectPath = proxy
            .call("BindShortcuts", &(session_path, shortcuts, "", bind_opts))
            .map_err(|e| e.to_string())?;

        shared.detached_listener.store(true, Ordering::Release);
        shared.set_status(GlobalHotkeyStatus::Active {
            shortcut: spec.display(),
            backend: "Wayland GlobalShortcuts portal".to_owned(),
        });

        let mut iter = proxy
            .receive_signal("Activated")
            .map_err(|e| e.to_string())?;

        // Poll D-Bus signal stream until stop requested.
        while !shared.stop.load(Ordering::Acquire) {
            if let Some(msg) = iter.next() {
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
                if let Ok((_session, shortcut_id, _ts, _opts)) = msg
                    .body()
                    .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, zbus::zvariant::OwnedValue>)>()
                    && shortcut_id == "open-cite-picker"
                {
                    shared.triggered.store(true, Ordering::Release);
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn key_to_keysym(key: &str) -> Option<u32> {
        if key.len() == 1 {
            let b = key.as_bytes()[0];
            if b.is_ascii_alphabetic() {
                return Some(u32::from(b.to_ascii_lowercase()));
            }
            if b.is_ascii_digit() {
                return Some(u32::from(b));
            }
        }
        match key {
            "F1" => Some(0xFFBE),
            "F2" => Some(0xFFBF),
            "F3" => Some(0xFFC0),
            "F4" => Some(0xFFC1),
            "F5" => Some(0xFFC2),
            "F6" => Some(0xFFC3),
            "F7" => Some(0xFFC4),
            "F8" => Some(0xFFC5),
            "F9" => Some(0xFFC6),
            "F10" => Some(0xFFC7),
            "F11" => Some(0xFFC8),
            "F12" => Some(0xFFC9),
            _ => None,
        }
    }

    fn find_keycode(conn: &RustConnection, target_keysym: u32) -> Option<u8> {
        let setup = conn.setup();
        let min_kc = setup.min_keycode;
        let max_kc = setup.max_keycode;
        let count = max_kc.saturating_sub(min_kc).saturating_add(1);
        let reply = conn.get_keyboard_mapping(min_kc, count).ok()?.reply().ok()?;
        let per = usize::from(reply.keysyms_per_keycode);
        if per == 0 {
            return None;
        }
        for (i, chunk) in reply.keysyms.chunks(per).enumerate() {
            if chunk.contains(&target_keysym) {
                return Some(min_kc.saturating_add(i as u8));
            }
        }
        None
    }

    fn run_x11_grab(
        spec: &GlobalHotkeySpec,
        shared: &Arc<SharedHotkeyState>,
        on_wayland: bool,
    ) -> Result<(), String> {
        let (conn, screen_num) = RustConnection::connect(None).map_err(|e| e.to_string())?;
        let root = conn.setup().roots[screen_num].root;
        let keysym = key_to_keysym(&spec.key).ok_or_else(|| format!("unmapped key {}", spec.key))?;
        let keycode = find_keycode(&conn, keysym)
            .ok_or_else(|| format!("no X11 keycode for {}", spec.key))?;

        let mut base_mask: u16 = 0;
        if spec.shift {
            base_mask |= u16::from(ModMask::SHIFT);
        }
        if spec.ctrl {
            base_mask |= u16::from(ModMask::CONTROL);
        }
        if spec.alt {
            base_mask |= u16::from(ModMask::M1);
        }
        if spec.super_key {
            base_mask |= u16::from(ModMask::M4);
        }

        // Grab across CapsLock (LOCK) and NumLock (M2) modifier combinations.
        let extra_masks: [u16; 4] = [
            0,
            u16::from(ModMask::LOCK),
            u16::from(ModMask::M2),
            u16::from(ModMask::LOCK) | u16::from(ModMask::M2),
        ];

        for extra in extra_masks {
            let mask = ModMask::from(base_mask | extra);
            conn.grab_key(false, root, mask, keycode, GrabMode::ASYNC, GrabMode::ASYNC)
                .map_err(|e| e.to_string())?
                .check()
                .map_err(|e| format!("X11 GrabKey failed (shortcut may already be in use): {e}"))?;
        }
        let _ = conn.flush();

        let backend = if on_wayland {
            "XWayland X11 GrabKey"
        } else {
            "X11 GrabKey"
        };
        shared.set_status(GlobalHotkeyStatus::Active {
            shortcut: spec.display(),
            backend: backend.to_owned(),
        });

        while !shared.stop.load(Ordering::Acquire) {
            match conn.poll_for_event() {
                Ok(Some(Event::KeyPress(ev))) if ev.detail == keycode => {
                    shared.triggered.store(true, Ordering::Release);
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(_) => break,
            }
        }

        for extra in extra_masks {
            let mask = ModMask::from(base_mask | extra);
            let _ = conn.ungrab_key(keycode, root, mask);
        }
        let _ = conn.flush();
        Ok(())
    }
}

// -----------------------------------------------------------------------------
// Windows: Pure Win32 RegisterHotKey / GetMessageW on a dedicated thread
// -----------------------------------------------------------------------------

#[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
mod windows {
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread::JoinHandle;

    use super::{GlobalHotkeySpec, GlobalHotkeyStatus, SharedHotkeyState};

    const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;
    const MOD_NOREPEAT: u32 = 0x4000;
    const HOTKEY_ID: i32 = 0x5A4E;

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
        fn PostThreadMessageW(thread_id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    fn key_to_vk(key: &str) -> Option<u32> {
        if key.len() == 1 {
            let b = key.as_bytes()[0];
            if b.is_ascii_uppercase() || b.is_ascii_digit() {
                return Some(u32::from(b));
            }
        }
        if let Some(num) = key.strip_prefix('F')
            && let Ok(n) = num.parse::<u32>()
            && (1..=12).contains(&n)
        {
            return Some(0x70 + (n - 1));
        }
        None
    }

    pub(super) fn post_quit(thread_id: u32) {
        // SAFETY: PostThreadMessageW with WM_QUIT is safe to signal a Win32 message loop thread.
        unsafe {
            PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
        }
    }

    pub(super) fn spawn(
        spec: GlobalHotkeySpec,
        shared: Arc<SharedHotkeyState>,
    ) -> (Option<JoinHandle<()>>, Arc<AtomicU32>) {
        let tid_cell = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&tid_cell);
        let handle = std::thread::Builder::new()
            .name("zinc-global-hotkey".to_owned())
            .spawn(move || {
                // SAFETY: GetCurrentThreadId has no invariants.
                let tid = unsafe { GetCurrentThreadId() };
                tid_bg.store(tid, Ordering::Release);

                let Some(vk) = key_to_vk(&spec.key) else {
                    shared.set_status(GlobalHotkeyStatus::Unavailable {
                        reason: format!("Unsupported Windows key: {}", spec.key),
                    });
                    return;
                };
                let mut mods = MOD_NOREPEAT;
                if spec.alt {
                    mods |= MOD_ALT;
                }
                if spec.ctrl {
                    mods |= MOD_CONTROL;
                }
                if spec.shift {
                    mods |= MOD_SHIFT;
                }
                if spec.super_key {
                    mods |= MOD_WIN;
                }

                // SAFETY: RegisterHotKey with null HWND associates the hotkey with this thread's
                // Win32 message queue and is paired with UnregisterHotKey before exit.
                let ok = unsafe { RegisterHotKey(null_mut(), HOTKEY_ID, mods, vk) };
                if ok == 0 {
                    shared.set_status(GlobalHotkeyStatus::Unavailable {
                        reason: format!(
                            "Could not register {} (already reserved by another app)",
                            spec.display()
                        ),
                    });
                    return;
                }

                shared.set_status(GlobalHotkeyStatus::Active {
                    shortcut: spec.display(),
                    backend: "Win32 RegisterHotKey".to_owned(),
                });

                let mut msg = Msg::default();
                while !shared.stop.load(Ordering::Acquire) {
                    // SAFETY: msg is a valid, properly aligned Win32 MSG struct.
                    let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                    if res <= 0 {
                        break;
                    }
                    if msg.message == WM_HOTKEY && msg.wparam == HOTKEY_ID as usize {
                        shared.triggered.store(true, Ordering::Release);
                    }
                }

                // SAFETY: UnregisterHotKey balances the successful RegisterHotKey above.
                unsafe {
                    UnregisterHotKey(null_mut(), HOTKEY_ID);
                }
            })
            .ok();
        (handle, tid_cell)
    }
}

// -----------------------------------------------------------------------------
// macOS: Carbon RegisterEventHotKey (HIToolbox / Carbon.framework)
// -----------------------------------------------------------------------------

#[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
mod macos {
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use super::{GlobalHotkeySpec, GlobalHotkeyStatus, SharedHotkeyState};

    const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
    const CMD_KEY: u32 = 1 << 8;
    const SHIFT_KEY: u32 = 1 << 9;
    const OPTION_KEY: u32 = 1 << 11;
    const CONTROL_KEY: u32 = 1 << 12;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventTypeSpec {
        event_class: u32,
        event_kind: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventHotKeyID {
        signature: u32,
        id: u32,
    }

    type EventHandlerUPP =
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetEventDispatcherTarget() -> *mut c_void;
        fn InstallEventHandler(
            in_target: *mut c_void,
            in_handler: EventHandlerUPP,
            in_num_types: u32,
            in_list: *const EventTypeSpec,
            in_user_data: *mut c_void,
            out_ref: *mut *mut c_void,
        ) -> i32;
        fn RemoveEventHandler(in_handler_ref: *mut c_void) -> i32;
        fn RegisterEventHotKey(
            in_hot_key_code: u32,
            in_hot_key_modifiers: u32,
            in_hot_key_id: EventHotKeyID,
            in_target: *mut c_void,
            in_options: u32,
            out_ref: *mut *mut c_void,
        ) -> i32;
        fn UnregisterEventHotKey(in_hot_key: *mut c_void) -> i32;
    }

    fn key_to_mac_keycode(key: &str) -> Option<u32> {
        match key {
            "A" => Some(0),
            "S" => Some(1),
            "D" => Some(2),
            "F" => Some(3),
            "H" => Some(4),
            "G" => Some(5),
            "Z" => Some(6),
            "X" => Some(7),
            "C" => Some(8),
            "V" => Some(9),
            "B" => Some(11),
            "Q" => Some(12),
            "W" => Some(13),
            "E" => Some(14),
            "R" => Some(15),
            "Y" => Some(16),
            "T" => Some(17),
            "1" => Some(18),
            "2" => Some(19),
            "3" => Some(20),
            "4" => Some(21),
            "6" => Some(22),
            "5" => Some(23),
            "9" => Some(25),
            "7" => Some(26),
            "8" => Some(28),
            "0" => Some(29),
            "O" => Some(31),
            "U" => Some(32),
            "I" => Some(34),
            "P" => Some(35),
            "L" => Some(37),
            "J" => Some(38),
            "K" => Some(40),
            "N" => Some(45),
            "M" => Some(46),
            "F1" => Some(122),
            "F2" => Some(120),
            "F3" => Some(99),
            "F4" => Some(118),
            "F5" => Some(96),
            "F6" => Some(97),
            "F7" => Some(98),
            "F8" => Some(100),
            "F9" => Some(101),
            "F10" => Some(109),
            "F11" => Some(103),
            "F12" => Some(111),
            _ => None,
        }
    }

    unsafe extern "C" fn hotkey_callback(
        _next_handler: *mut c_void,
        _event: *mut c_void,
        user_data: *mut c_void,
    ) -> i32 {
        if !user_data.is_null() {
            // SAFETY: user_data points to a live Arc<SharedHotkeyState> kept alive until
            // RemoveEventHandler completes in the owning thread.
            let state = unsafe { &*(user_data as *const SharedHotkeyState) };
            state.triggered.store(true, Ordering::Release);
        }
        0
    }

    pub(super) fn spawn(
        spec: GlobalHotkeySpec,
        shared: Arc<SharedHotkeyState>,
    ) -> Option<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("zinc-global-hotkey".to_owned())
            .spawn(move || {
                let Some(kc) = key_to_mac_keycode(&spec.key) else {
                    shared.set_status(GlobalHotkeyStatus::Unavailable {
                        reason: format!("Unsupported macOS key: {}", spec.key),
                    });
                    return;
                };
                let mut mods = 0u32;
                if spec.super_key {
                    mods |= CMD_KEY;
                }
                if spec.shift {
                    mods |= SHIFT_KEY;
                }
                if spec.alt {
                    mods |= OPTION_KEY;
                }
                if spec.ctrl {
                    mods |= CONTROL_KEY;
                }

                let event_type = EventTypeSpec {
                    event_class: K_EVENT_CLASS_KEYBOARD,
                    event_kind: K_EVENT_HOT_KEY_PRESSED,
                };
                let mut handler_ref: *mut c_void = null_mut();
                let mut hotkey_ref: *mut c_void = null_mut();
                let user_ptr = Arc::as_ptr(&shared) as *mut c_void;

                // SAFETY: Carbon event handler and hotkey registration are paired with
                // UnregisterEventHotKey + RemoveEventHandler before `shared` is dropped.
                let status = unsafe {
                    let target = GetEventDispatcherTarget();
                    let s1 = InstallEventHandler(
                        target,
                        hotkey_callback,
                        1,
                        &event_type,
                        user_ptr,
                        &mut handler_ref,
                    );
                    if s1 != 0 {
                        s1
                    } else {
                        RegisterEventHotKey(
                            kc,
                            mods,
                            EventHotKeyID {
                                signature: u32::from_be_bytes(*b"ZINC"),
                                id: 1,
                            },
                            target,
                            0,
                            &mut hotkey_ref,
                        )
                    }
                };

                if status != 0 {
                    if !handler_ref.is_null() {
                        // SAFETY: handler_ref was initialized by InstallEventHandler above.
                        unsafe {
                            RemoveEventHandler(handler_ref);
                        }
                    }
                    shared.set_status(GlobalHotkeyStatus::Unavailable {
                        reason: format!(
                            "macOS could not register {} (error {status})",
                            spec.display()
                        ),
                    });
                    return;
                }

                shared.set_status(GlobalHotkeyStatus::Active {
                    shortcut: spec.display(),
                    backend: "macOS Carbon".to_owned(),
                });

                while !shared.stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(80));
                }

                // SAFETY: Both refs were registered above and are removed before `shared` drops.
                unsafe {
                    if !hotkey_ref.is_null() {
                        UnregisterEventHotKey(hotkey_ref);
                    }
                    if !handler_ref.is_null() {
                        RemoveEventHandler(handler_ref);
                    }
                }
            })
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_custom_shortcuts() {
        let s = GlobalHotkeySpec::parse("Ctrl+Shift+C").expect("parse Ctrl+Shift+C");
        assert!(s.ctrl && s.shift && !s.alt && !s.super_key);
        assert_eq!(s.key, "C");
        assert_eq!(s.xdg_preferred_trigger(), "CTRL+SHIFT+c");

        let mac = GlobalHotkeySpec::parse("Cmd+Opt+F9").expect("parse Cmd+Opt+F9");
        assert!(mac.super_key && mac.alt && !mac.ctrl && !mac.shift);
        assert_eq!(mac.key, "F9");
        assert_eq!(mac.xdg_preferred_trigger(), "ALT+LOGO+F9");
    }

    #[test]
    fn rejects_invalid_or_unmodified_shortcuts() {
        assert!(GlobalHotkeySpec::parse("").is_err());
        assert!(GlobalHotkeySpec::parse("C").is_err());
        assert!(GlobalHotkeySpec::parse("Ctrl+Shift").is_err());
        assert!(GlobalHotkeySpec::parse("Ctrl+Shift+F99").is_err());
    }
}
