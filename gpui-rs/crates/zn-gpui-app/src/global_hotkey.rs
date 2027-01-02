//! Cross-platform global hotkey controller for Zinc's Universal Floating Citation Picker
//! ("SmartCite Anywhere").
//!
//! Zero copyleft dependencies (`Apache-2.0` clean-room native OS backends):
//! - **Linux Wayland**: XDG Desktop Portal `org.freedesktop.portal.GlobalShortcuts` over session
//!   D-Bus (`zbus`), with graceful fallback status if the compositor does not expose the portal.
//! - **Linux X11 / XWayland**: Native `x11rb` root-window `GrabKey` across Lock/NumLock masks.
//! - **Windows**: Pure Win32 `RegisterHotKey` / `UnregisterHotKey` on a dedicated message thread.
//! - **macOS**: Native Carbon `RegisterEventHotKey` / `InstallEventHandler` (`Carbon.framework`).
//! - **wasm32 / other**: Non-failing no-op stub.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use zn_base::wake_signal::WakeSignal;

/// Parsed cross-platform global hotkey specification (e.g. `Ctrl+Alt+K`, `Cmd+Shift+Y`).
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
    /// Parse a user-facing shortcut string like `"Ctrl+Alt+K"`, `"Cmd+Shift+Y"`, or `"Alt+F9"`.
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

    /// Format as a canonical display string (e.g. `"Ctrl+Alt+K"` or `"Cmd+Shift+Y"`).
    pub fn display(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.super_key {
            #[cfg(target_os = "macos")]
            parts.push("Cmd");
            #[cfg(not(target_os = "macos"))]
            parts.push("Super");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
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
    Limited { detail: String },
    Unavailable { reason: String },
}

impl GlobalHotkeyStatus {
    pub fn summary(&self) -> String {
        match self {
            Self::Disabled => "Disabled".to_owned(),
            Self::Active { shortcut, backend } => format!("Active ({shortcut} via {backend})"),
            Self::Limited { detail } => format!("Limited — {detail}"),
            Self::Unavailable { reason } => format!("Unavailable — {reason}"),
        }
    }

    pub fn display_summary(&self) -> String {
        match self {
            Self::Disabled => zn_i18n::t(zn_i18n::MsgId::FirstRunBadgeDisabled).to_string(),
            Self::Active { shortcut, backend } => zn_i18n::tf(
                zn_i18n::MsgId::AppHotkeyActive,
                &[
                    ("shortcut", zn_i18n::Arg::Ltr(shortcut)),
                    ("backend", zn_i18n::Arg::Ltr(backend)),
                ],
            ),
            Self::Limited { detail } => zn_i18n::tf(
                zn_i18n::MsgId::AppHotkeyLimited,
                &[("detail", zn_i18n::Arg::Text(detail))],
            ),
            Self::Unavailable { reason } => zn_i18n::tf(
                zn_i18n::MsgId::AppHotkeyUnavailable,
                &[("reason", zn_i18n::Arg::Text(reason))],
            ),
        }
    }
}

/// Compute the live status for an X11 `GrabKey` registration.
///
/// Inside a Wayland session X11 `GrabKey` only works while an X11 app is in front, so the status
/// says why (`wayland_reason`) instead of falsely reporting `"Active"`.
pub fn x11_grab_status(
    spec: &GlobalHotkeySpec,
    wayland_reason: Option<&str>,
) -> GlobalHotkeyStatus {
    match wayland_reason {
        Some(reason) => GlobalHotkeyStatus::Limited {
            detail: format!("{reason} {} works only over X11 apps.", spec.display()),
        },
        None => GlobalHotkeyStatus::Active {
            shortcut: spec.display(),
            backend: "X11 GrabKey".to_owned(),
        },
    }
}

/// Why a Wayland desktop (`XDG_CURRENT_DESKTOP`) did not take the shortcut.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn wayland_refusal(desktop: Option<&str>, portal_offered: bool) -> String {
    let desktop = desktop
        // The desktop comes after the distribution's own name: `ubuntu:GNOME`.
        .and_then(|names| names.rsplit(':').next())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("This desktop");
    if portal_offered {
        format!("{desktop} did not allow the shortcut.")
    } else {
        format!("{desktop} does not let apps set shortcuts that work in other apps.")
    }
}

struct SharedHotkeyState {
    triggered: AtomicBool,
    stop: AtomicBool,
    detached_listener: AtomicBool,
    status: Mutex<GlobalHotkeyStatus>,
    /// Raised when the shortcut was pressed or the status changed.
    news: Arc<WakeSignal>,
    /// The connection the X11 listener waits on; closing it for reading ends the wait.
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    x11_wait: Mutex<Option<std::os::unix::net::UnixStream>>,
}

impl SharedHotkeyState {
    fn new(initial: GlobalHotkeyStatus, news: Arc<WakeSignal>) -> Self {
        Self {
            triggered: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            detached_listener: AtomicBool::new(false),
            status: Mutex::new(initial),
            news,
            #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
            x11_wait: Mutex::new(None),
        }
    }

    fn set_status(&self, status: GlobalHotkeyStatus) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
        self.news.raise();
    }

    fn trigger(&self) {
        self.triggered.store(true, Ordering::Release);
        self.news.raise();
    }

    fn status(&self) -> GlobalHotkeyStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Handle to the active global hotkey listener.
pub struct GlobalHotkeyHandle {
    shortcut: String,
    shared: Arc<SharedHotkeyState>,
    #[cfg(not(target_arch = "wasm32"))]
    thread: Option<std::thread::JoinHandle<()>>,
    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    win_thread_id: Arc<std::sync::atomic::AtomicU32>,
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    wayland_session: Arc<Mutex<Option<String>>>,
    #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
    mac_state: Option<Arc<macos::MacHotkeyState>>,
}

impl GlobalHotkeyHandle {
    /// Start listening for `shortcut_str` globally. Raises `news` for every press, and when the
    /// status changes.
    pub fn start(shortcut_str: &str, news: Arc<WakeSignal>) -> Self {
        let spec = match GlobalHotkeySpec::parse(shortcut_str) {
            Ok(s) => s,
            Err(err) => {
                return Self {
                    shortcut: shortcut_str.to_owned(),
                    shared: Arc::new(SharedHotkeyState::new(
                        GlobalHotkeyStatus::Unavailable { reason: err },
                        news,
                    )),
                    #[cfg(not(target_arch = "wasm32"))]
                    thread: None,
                    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
                    win_thread_id: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
                    wayland_session: Arc::new(Mutex::new(None)),
                    #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
                    mac_state: None,
                };
            }
        };

        let shared = Arc::new(SharedHotkeyState::new(
            GlobalHotkeyStatus::Unavailable {
                reason: "Initializing global shortcut…".to_owned(),
            },
            news,
        ));

        #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
        let (thread, wayland_session) = {
            let session = Arc::new(Mutex::new(None));
            let handle = linux::spawn(spec, Arc::clone(&shared), Arc::clone(&session));
            (handle, session)
        };

        #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
        let (thread, win_thread_id) = windows::spawn(spec, Arc::clone(&shared));

        #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
        let (thread, mac_state) = (None, Some(macos::start(spec, Arc::clone(&shared))));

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
            #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
            wayland_session,
            #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
            mac_state,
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

    /// Stop the listener cleanly.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
        {
            let tid = self.win_thread_id.load(Ordering::Acquire);
            if tid != 0 {
                windows::post_quit(tid);
            }
        }
        #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
        {
            linux::close_wayland_session(&self.wayland_session);
            linux::end_x11_wait(&self.shared);
        }
        #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
        if let Some(mac) = self.mac_state.take() {
            macos::stop(mac);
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
    use std::net::Shutdown;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, ModMask};
    use x11rb::rust_connection::RustConnection;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::{GlobalHotkeySpec, GlobalHotkeyStatus, SharedHotkeyState, x11_grab_status};

    static PORTAL_SEQ: AtomicU64 = AtomicU64::new(1);

    pub(super) fn spawn(
        spec: GlobalHotkeySpec,
        shared: Arc<SharedHotkeyState>,
        wayland_session: Arc<Mutex<Option<String>>>,
    ) -> Option<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("zinc-global-hotkey".to_owned())
            .spawn(move || run_linux(spec, shared, wayland_session))
            .ok()
    }

    pub(super) fn close_wayland_session(wayland_session: &Arc<Mutex<Option<String>>>) {
        let session_path = wayland_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(path) = session_path else {
            return;
        };
        if let Ok(conn) = zbus::blocking::Connection::session() {
            close_session_path(&conn, &path);
        }
    }

    fn close_wayland_session_on(
        conn: &zbus::blocking::Connection,
        wayland_session: &Arc<Mutex<Option<String>>>,
    ) {
        let session_path = wayland_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(path) = session_path {
            close_session_path(conn, &path);
        }
    }

    fn close_session_path(conn: &zbus::blocking::Connection, session_path: &str) {
        if let Ok(session_proxy) = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.portal.Desktop",
            session_path,
            "org.freedesktop.portal.Session",
        ) {
            let _ = session_proxy.call::<_, _, ()>("Close", &());
        }
    }

    fn run_linux(
        spec: GlobalHotkeySpec,
        shared: Arc<SharedHotkeyState>,
        wayland_session: Arc<Mutex<Option<String>>>,
    ) {
        let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());

        // 1. On Wayland, try XDG Desktop Portal GlobalShortcuts first.
        let wayland_reason = if on_wayland {
            let offered = portal_offered();
            if offered {
                match run_wayland_portal(&spec, &shared, &wayland_session) {
                    Ok(()) => return,
                    Err(portal_err) => {
                        log::debug!(
                            "zinc global-hotkey: Wayland GlobalShortcuts portal unavailable: {portal_err}"
                        );
                    }
                }
            }
            let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
            Some(super::wayland_refusal(desktop.as_deref(), offered))
        } else {
            None
        };

        // 2. On X11 (or XWayland if DISPLAY is present), try native X11 GrabKey via x11rb.
        if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
            match run_x11_grab(&spec, &shared, wayland_reason.as_deref()) {
                Ok(()) => return,
                Err(x11_err) => {
                    log::debug!("zinc global-hotkey: X11 GrabKey unavailable: {x11_err}");
                }
            }
        }

        // 3. Graceful fallback with clear status so Settings guides the user.
        let reason = wayland_reason.unwrap_or_else(|| {
            "No X11 or Wayland display available for global shortcuts".to_owned()
        });
        shared.set_status(GlobalHotkeyStatus::Unavailable { reason });
    }

    /// Whether the desktop's portal implements GlobalShortcuts (COSMIC's does not).
    fn portal_offered() -> bool {
        let version = zbus::blocking::Connection::session().and_then(|conn| {
            zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.GlobalShortcuts",
            )?
            .get_property::<u32>("version")
        });
        version.is_ok()
    }

    fn wait_for_portal_response(
        mut iter: zbus::blocking::proxy::SignalIterator<'_>,
        shared: &Arc<SharedHotkeyState>,
    ) -> Result<HashMap<String, OwnedValue>, String> {
        let Some(msg) = iter.next() else {
            return Err("Wayland portal closed before responding".to_owned());
        };
        if shared.stop.load(Ordering::Acquire) {
            return Err("Global hotkey listener stopped".to_owned());
        }
        let (response_code, results) = msg
            .body()
            .deserialize::<(u32, HashMap<String, OwnedValue>)>()
            .map_err(|e| format!("Invalid portal Request::Response payload: {e}"))?;
        match response_code {
            0 => Ok(results),
            1 => Err("Wayland GlobalShortcuts request was cancelled by user".to_owned()),
            other => Err(format!(
                "Wayland GlobalShortcuts portal rejected request (code {other})"
            )),
        }
    }

    fn extract_session_handle(
        mut results: HashMap<String, OwnedValue>,
        fallback: &str,
    ) -> String {
        if let Some(val) = results.remove("session_handle") {
            if let Ok(cloned) = val.try_clone()
                && let Ok(s) = String::try_from(cloned)
                && !s.is_empty()
            {
                return s;
            }
            if let Ok(p) = OwnedObjectPath::try_from(val) {
                let s = p.as_str();
                if !s.is_empty() {
                    return s.to_owned();
                }
            }
        }
        fallback.to_owned()
    }

    fn run_wayland_portal(
        spec: &GlobalHotkeySpec,
        shared: &Arc<SharedHotkeyState>,
        wayland_session: &Arc<Mutex<Option<String>>>,
    ) -> Result<(), String> {
        let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
        let proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.GlobalShortcuts",
        )
        .map_err(|e| e.to_string())?;

        let unique_name = conn
            .unique_name()
            .ok_or_else(|| "no D-Bus unique name".to_owned())?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let seq = PORTAL_SEQ.fetch_add(1, Ordering::Relaxed);
        let token = format!("zinc_sc_{}_{}", std::process::id(), seq);

        // Subscribe to `org.freedesktop.portal.Request::Response` on the predictable request
        // path BEFORE calling `CreateSession` so the signal cannot race ahead of subscription.
        let create_token = format!("{token}_create");
        let expected_create_req =
            format!("/org/freedesktop/portal/desktop/request/{unique_name}/{create_token}");
        let create_req_proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            expected_create_req.as_str(),
            "org.freedesktop.portal.Request",
        )
        .map_err(|e| e.to_string())?;
        let create_resp_iter = create_req_proxy
            .receive_signal("Response")
            .map_err(|e| e.to_string())?;

        let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
        create_opts.insert("handle_token", Value::from(create_token.as_str()));
        create_opts.insert("session_handle_token", Value::from(token.as_str()));

        let create_req_path: OwnedObjectPath = proxy
            .call("CreateSession", &(create_opts,))
            .map_err(|e| e.to_string())?;

        let create_results = if create_req_path.as_str() == expected_create_req {
            wait_for_portal_response(create_resp_iter, shared)?
        } else {
            drop(create_resp_iter);
            let alt_proxy = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.portal.Desktop",
                create_req_path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .map_err(|e| e.to_string())?;
            let alt_iter = alt_proxy
                .receive_signal("Response")
                .map_err(|e| e.to_string())?;
            wait_for_portal_response(alt_iter, shared)?
        };

        let fallback_session_path =
            format!("/org/freedesktop/portal/desktop/session/{unique_name}/{token}");
        let session_path_str = extract_session_handle(create_results, &fallback_session_path);
        let session_path = zbus::zvariant::ObjectPath::try_from(session_path_str.as_str())
            .map_err(|e| e.to_string())?;

        {
            let mut guard = wayland_session.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(session_path_str.clone());
        }
        if shared.stop.load(Ordering::Acquire) {
            close_wayland_session_on(&conn, wayland_session);
            return Ok(());
        }

        // Subscribe to `org.freedesktop.portal.Request::Response` for `BindShortcuts` BEFORE
        // invoking it, so user cancellation or portal denial is handled explicitly.
        let bind_token = format!("{token}_bind");
        let expected_bind_req =
            format!("/org/freedesktop/portal/desktop/request/{unique_name}/{bind_token}");
        let bind_req_proxy = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            expected_bind_req.as_str(),
            "org.freedesktop.portal.Request",
        )
        .map_err(|e| {
            close_wayland_session_on(&conn, wayland_session);
            e.to_string()
        })?;
        let bind_resp_iter = bind_req_proxy.receive_signal("Response").map_err(|e| {
            close_wayland_session_on(&conn, wayland_session);
            e.to_string()
        })?;

        let mut sc_props: HashMap<&str, Value<'_>> = HashMap::new();
        sc_props.insert("description", Value::from("Open the Zinc Citation Manager"));
        sc_props.insert("preferred_trigger", Value::from(spec.xdg_preferred_trigger()));
        let shortcuts = vec![("open-cite-picker", sc_props)];

        let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
        bind_opts.insert("handle_token", Value::from(bind_token.as_str()));

        let bind_req_path: OwnedObjectPath = proxy
            .call("BindShortcuts", &(session_path, shortcuts, "", bind_opts))
            .map_err(|e| {
                close_wayland_session_on(&conn, wayland_session);
                e.to_string()
            })?;

        let bind_result = if bind_req_path.as_str() == expected_bind_req {
            wait_for_portal_response(bind_resp_iter, shared)
        } else {
            drop(bind_resp_iter);
            let alt_proxy = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.portal.Desktop",
                bind_req_path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .map_err(|e| {
                close_wayland_session_on(&conn, wayland_session);
                e.to_string()
            })?;
            let alt_iter = alt_proxy.receive_signal("Response").map_err(|e| {
                close_wayland_session_on(&conn, wayland_session);
                e.to_string()
            })?;
            wait_for_portal_response(alt_iter, shared)
        };
        if let Err(err) = bind_result {
            close_wayland_session_on(&conn, wayland_session);
            return Err(err);
        }

        shared.detached_listener.store(true, Ordering::Release);
        shared.set_status(GlobalHotkeyStatus::Active {
            shortcut: spec.display(),
            backend: "Wayland GlobalShortcuts portal".to_owned(),
        });

        let mut iter = proxy.receive_signal("Activated").map_err(|e| {
            close_wayland_session_on(&conn, wayland_session);
            e.to_string()
        })?;

        // Poll D-Bus signal stream until stop requested or portal disconnects.
        while !shared.stop.load(Ordering::Acquire) {
            if let Some(msg) = iter.next() {
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
                if let Ok((_session, shortcut_id, _ts, _opts)) = msg
                    .body()
                    .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
                    && shortcut_id == "open-cite-picker"
                {
                    shared.trigger();
                }
            } else {
                break;
            }
        }
        close_wayland_session_on(&conn, wayland_session);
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

    /// Reports every press of `keycode` until [`end_x11_wait`], or until the X server is gone.
    pub(super) fn wait_for_presses(
        conn: &RustConnection,
        keycode: u8,
        shared: &SharedHotkeyState,
    ) -> std::io::Result<()> {
        // A remote display uses a TCP socket, which `shutdown` ends just as well.
        let connection = UnixStream::from(conn.stream().as_fd().try_clone_to_owned()?);
        *shared.x11_wait.lock().unwrap_or_else(|e| e.into_inner()) = Some(connection);
        while !shared.stop.load(Ordering::SeqCst) {
            match conn.wait_for_event() {
                Ok(Event::KeyPress(ev)) if ev.detail == keycode => {
                    shared.trigger();
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let connection = shared
            .x11_wait
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(connection);
        Ok(())
    }

    /// Ends [`wait_for_presses`], once `shared.stop` is set. The listener can still write, so it
    /// gives the shortcut back before it leaves.
    pub(super) fn end_x11_wait(shared: &SharedHotkeyState) {
        let connection = shared.x11_wait.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(connection) = connection {
            let _ = connection.shutdown(Shutdown::Read);
        }
    }

    fn run_x11_grab(
        spec: &GlobalHotkeySpec,
        shared: &Arc<SharedHotkeyState>,
        wayland_reason: Option<&str>,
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

        shared.set_status(x11_grab_status(spec, wayland_reason));

        let result = wait_for_presses(&conn, keycode, shared);

        for extra in extra_masks {
            let mask = ModMask::from(base_mask | extra);
            let _ = conn.ungrab_key(keycode, root, mask);
        }
        let _ = conn.flush();
        if let Err(err) = result {
            log::debug!("zinc global-hotkey: X11 GrabKey listener failed: {err}");
            shared.set_status(GlobalHotkeyStatus::Unavailable {
                reason: format!("Could not listen for {} ({err})", spec.display()),
            });
        }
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
                        shared.trigger();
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
    use std::ptr::{addr_of, null_mut};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use super::{GlobalHotkeySpec, GlobalHotkeyStatus, SharedHotkeyState};

    const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
    const CMD_KEY: u32 = 1 << 8;
    const SHIFT_KEY: u32 = 1 << 9;
    const OPTION_KEY: u32 = 1 << 11;
    const CONTROL_KEY: u32 = 1 << 12;

    #[repr(C)]
    struct DispatchQueue {
        _private: [u8; 0],
    }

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

    #[link(name = "System")]
    unsafe extern "C" {
        static _dispatch_main_q: DispatchQueue;
        fn dispatch_async_f(
            queue: *const DispatchQueue,
            context: *mut c_void,
            work: unsafe extern "C" fn(*mut c_void),
        );
        fn pthread_main_np() -> i32;
    }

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

    struct MacHotkeyRegs {
        handler_ref: *mut c_void,
        hotkey_ref: *mut c_void,
        /// Owned raw `Arc<SharedHotkeyState>` refcount kept alive until `RemoveEventHandler`
        /// completes on the macOS main thread.
        callback_ctx: *const SharedHotkeyState,
    }

    // SAFETY: All Carbon HIToolbox calls that read or mutate these pointers are serialized
    // exclusively onto the macOS main thread (inline when `pthread_main_np() != 0`, or via
    // `dispatch_async_f(&_dispatch_main_q, ...)`).
    unsafe impl Send for MacHotkeyRegs {}

    pub(super) struct MacHotkeyState {
        regs: Mutex<Option<MacHotkeyRegs>>,
        shared: Arc<SharedHotkeyState>,
    }

    struct RegisterTask {
        mac_state: Arc<MacHotkeyState>,
        spec: GlobalHotkeySpec,
        keycode: u32,
        mods: u32,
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
            // SAFETY: `user_data` is an `Arc::into_raw` pointer to `SharedHotkeyState` whose
            // refcount is only reclaimed on the main thread after `RemoveEventHandler` returns.
            let state = unsafe { &*(user_data as *const SharedHotkeyState) };
            state.trigger();
        }
        0
    }

    fn register_on_main(task: RegisterTask) {
        if task.mac_state.shared.stop.load(Ordering::Acquire) {
            return;
        }
        let event_type = EventTypeSpec {
            event_class: K_EVENT_CLASS_KEYBOARD,
            event_kind: K_EVENT_HOT_KEY_PRESSED,
        };
        let mut handler_ref: *mut c_void = null_mut();
        let mut hotkey_ref: *mut c_void = null_mut();
        let callback_ctx = Arc::into_raw(Arc::clone(&task.mac_state.shared));

        // SAFETY: Called exclusively on the macOS main thread; Carbon event handler and hotkey
        // registration are paired with `UnregisterEventHotKey` + `RemoveEventHandler` before
        // `callback_ctx` is reclaimed.
        let status = unsafe {
            let target = GetEventDispatcherTarget();
            let s1 = InstallEventHandler(
                target,
                hotkey_callback,
                1,
                &event_type,
                callback_ctx as *mut c_void,
                &mut handler_ref,
            );
            if s1 != 0 {
                s1
            } else {
                RegisterEventHotKey(
                    task.keycode,
                    task.mods,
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
            // SAFETY: On failure, remove any partially installed handler on the main thread
            // before reclaiming the owned `Arc` refcount.
            unsafe {
                if !handler_ref.is_null() {
                    RemoveEventHandler(handler_ref);
                }
                drop(Arc::from_raw(callback_ctx));
            }
            task.mac_state
                .shared
                .set_status(GlobalHotkeyStatus::Unavailable {
                    reason: format!(
                        "macOS could not register {} (error {status})",
                        task.spec.display()
                    ),
                });
            return;
        }

        if task.mac_state.shared.stop.load(Ordering::Acquire) {
            // SAFETY: Listener was stopped before registration completed; tear down immediately
            // on the main thread and reclaim `callback_ctx`.
            unsafe {
                if !hotkey_ref.is_null() {
                    UnregisterEventHotKey(hotkey_ref);
                }
                if !handler_ref.is_null() {
                    RemoveEventHandler(handler_ref);
                }
                drop(Arc::from_raw(callback_ctx));
            }
            return;
        }

        {
            let mut guard = task
                .mac_state
                .regs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some(MacHotkeyRegs {
                handler_ref,
                hotkey_ref,
                callback_ctx,
            });
        }

        task.mac_state.shared.set_status(GlobalHotkeyStatus::Active {
            shortcut: task.spec.display(),
            backend: "macOS Carbon".to_owned(),
        });
    }

    fn unregister_on_main(mac_state: Arc<MacHotkeyState>) {
        let regs = mac_state.regs.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(regs) = regs {
            // SAFETY: Executed exclusively on the macOS main thread; both Carbon refs were
            // registered by `register_on_main`, and `callback_ctx` is reclaimed only after
            // `RemoveEventHandler` completes so `hotkey_callback` can no longer fire.
            unsafe {
                if !regs.hotkey_ref.is_null() {
                    UnregisterEventHotKey(regs.hotkey_ref);
                }
                if !regs.handler_ref.is_null() {
                    RemoveEventHandler(regs.handler_ref);
                }
                drop(Arc::from_raw(regs.callback_ctx));
            }
        }
    }

    unsafe extern "C" fn register_trampoline(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` was allocated via `Box::into_raw(Box::new(task))` in `start()`.
        let task = unsafe { Box::from_raw(ctx as *mut RegisterTask) };
        register_on_main(*task);
    }

    unsafe extern "C" fn unregister_trampoline(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` was created via `Arc::into_raw` in `stop()`.
        let mac_state = unsafe { Arc::from_raw(ctx as *const MacHotkeyState) };
        unregister_on_main(mac_state);
    }

    pub(super) fn start(
        spec: GlobalHotkeySpec,
        shared: Arc<SharedHotkeyState>,
    ) -> Arc<MacHotkeyState> {
        let mac_state = Arc::new(MacHotkeyState {
            regs: Mutex::new(None),
            shared: Arc::clone(&shared),
        });
        let Some(keycode) = key_to_mac_keycode(&spec.key) else {
            shared.set_status(GlobalHotkeyStatus::Unavailable {
                reason: format!("Unsupported macOS key: {}", spec.key),
            });
            return mac_state;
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

        let task = RegisterTask {
            mac_state: Arc::clone(&mac_state),
            spec,
            keycode,
            mods,
        };

        // SAFETY: `pthread_main_np()` is a thread-safe libSystem query returning non-zero on
        // the macOS main thread.
        let on_main = unsafe { pthread_main_np() != 0 };
        if on_main {
            register_on_main(task);
        } else {
            let ctx = Box::into_raw(Box::new(task)) as *mut c_void;
            // SAFETY: `_dispatch_main_q` is libSystem's static main queue; `register_trampoline`
            // takes ownership of `ctx` and invokes Carbon HIToolbox strictly on the main thread.
            unsafe {
                dispatch_async_f(addr_of!(_dispatch_main_q), ctx, register_trampoline);
            }
        }
        mac_state
    }

    pub(super) fn stop(mac_state: Arc<MacHotkeyState>) {
        // SAFETY: `pthread_main_np()` is a thread-safe libSystem query.
        let on_main = unsafe { pthread_main_np() != 0 };
        if on_main {
            unregister_on_main(mac_state);
        } else {
            let ctx = Arc::into_raw(mac_state) as *mut c_void;
            // SAFETY: `_dispatch_main_q` is libSystem's static main queue; `unregister_trampoline`
            // reclaims the `Arc` and tears down Carbon HIToolbox handles on the main thread.
            unsafe {
                dispatch_async_f(addr_of!(_dispatch_main_q), ctx, unregister_trampoline);
            }
        }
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

    #[test]
    fn default_universal_hotkey_is_non_colliding_and_parses_cleanly() {
        let default = zn_ui_state::default_universal_picker_hotkey();
        assert_ne!(
            default, "Ctrl+Shift+C",
            "default hotkey must not collide with copy_citation or DevTools"
        );
        assert_ne!(
            default, "Cmd+Shift+C",
            "default hotkey must not collide with copy_citation or DevTools"
        );
        #[cfg(target_os = "macos")]
        assert_eq!(default, "Cmd+Shift+Y");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(default, "Ctrl+Alt+K");

        let spec = GlobalHotkeySpec::parse(&default).expect("default hotkey must parse");
        assert_eq!(spec.display(), default);
    }

    #[test]
    fn a_desktop_without_app_shortcuts_is_named_and_never_reported_active() {
        let spec = GlobalHotkeySpec::parse("Ctrl+Alt+K").expect("parse Ctrl+Alt+K");

        let reason = wayland_refusal(Some("COSMIC"), false);
        assert_eq!(
            x11_grab_status(&spec, Some(&reason)).summary(),
            "Limited — COSMIC does not let apps set shortcuts that work in other apps. \
             Ctrl+Alt+K works only over X11 apps."
        );
        assert_eq!(
            GlobalHotkeyStatus::Unavailable { reason }.summary(),
            "Unavailable — COSMIC does not let apps set shortcuts that work in other apps."
        );
        assert_eq!(
            wayland_refusal(Some("ubuntu:GNOME"), true),
            "GNOME did not allow the shortcut."
        );
        assert!(wayland_refusal(None, false).starts_with("This desktop does not"));

        let x11_status = x11_grab_status(&spec, None);
        assert!(matches!(x11_status, GlobalHotkeyStatus::Active { .. }));
        assert!(x11_status.summary().starts_with("Active"));
    }

    /// Plays the X server, which sends a key press or nothing at all.
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    #[test]
    fn the_x11_listener_reports_its_key_and_ends_while_it_waits() {
        use std::io::Write as _;
        use std::time::{Duration, Instant};
        use x11rb::rust_connection::{DefaultStream, RustConnection};

        const KEYCODE: u8 = 54;
        let key_press = |keycode| {
            let mut event = [0u8; 32];
            event[..2].copy_from_slice(&[x11rb::protocol::xproto::KEY_PRESS_EVENT, keycode]);
            event
        };
        let (mut server, client) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        let (stream, _) = DefaultStream::from_unix_stream(client).expect("stream");
        let setup = x11rb::protocol::xproto::Setup {
            resource_id_mask: 0x1f_ffff,
            ..Default::default()
        };
        let conn = RustConnection::for_connected_stream(stream, setup).expect("connection");
        let news = Arc::new(WakeSignal::default());
        let quiet = news.seen();
        let shared = Arc::new(SharedHotkeyState::new(
            GlobalHotkeyStatus::Unavailable { reason: String::new() },
            Arc::clone(&news),
        ));
        let listener = std::thread::spawn({
            let shared = Arc::clone(&shared);
            move || linux::wait_for_presses(&conn, KEYCODE, &shared)
        });
        let within = |limit, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            loop {
                if done() {
                    return true;
                }
                if start.elapsed() > limit {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let triggered = || shared.triggered.swap(false, Ordering::SeqCst);

        server.write_all(&key_press(KEYCODE + 1)).expect("another key");
        assert!(!within(Duration::from_millis(100), &triggered), "not the shortcut");
        assert_eq!(news.seen(), quiet);
        server.write_all(&key_press(KEYCODE)).expect("the shortcut");
        assert!(within(Duration::from_secs(10), &triggered));
        assert!(within(Duration::from_secs(10), &|| news.seen() != quiet), "wakes the window");

        shared.stop.store(true, Ordering::SeqCst);
        assert!(!within(Duration::from_millis(100), &|| listener.is_finished()), "asleep");
        linux::end_x11_wait(&shared);
        assert!(within(Duration::from_secs(10), &|| listener.is_finished()));
        listener.join().expect("listener").expect("connection");
    }

    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    #[test]
    fn the_x11_listener_releases_its_socket_when_the_server_closes() {
        use x11rb::rust_connection::{DefaultStream, RustConnection};

        let (server, client) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        let (stream, _) = DefaultStream::from_unix_stream(client).expect("stream");
        let setup = x11rb::protocol::xproto::Setup {
            resource_id_mask: 0x1f_ffff,
            ..Default::default()
        };
        let conn = RustConnection::for_connected_stream(stream, setup).expect("connection");
        let shared = Arc::new(SharedHotkeyState::new(
            GlobalHotkeyStatus::Unavailable { reason: String::new() },
            Arc::new(WakeSignal::default()),
        ));
        drop(server);
        linux::wait_for_presses(&conn, 54, &shared).expect("wait returns on disconnect");
        assert!(
            shared
                .x11_wait
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "x11_wait must be cleared when wait_for_presses exits"
        );
    }
}
