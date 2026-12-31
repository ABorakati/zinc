//! Cross-platform system tray controller for Zinc's "Minimize to system tray" mode.
//!
//! Provides a lightweight, non-blocking [`SystemTrayHandle`] that runs the platform tray backend
//! on a dedicated background thread and queues [`TrayCommand`] events for the GPUI event loop:
//! - **Linux**: Freedesktop / KDE / COSMIC `org.kde.StatusNotifierItem` over session D-Bus (`zbus`).
//! - **Windows**: Pure Win32 `Shell_NotifyIconW` with a hidden message-only window and popup menu.
//! - **macOS**: Native AppKit `NSStatusBar` / `NSStatusItem` / `NSMenu` via `objc2-app-kit`.
//! - **Other / wasm32**: Clean non-failing fallback handle (`is_active() == false`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use zn_base::wake_signal::WakeSignal;

/// User-triggered actions emitted by the platform system tray icon or context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Restore and focus the Zinc desktop window.
    ShowWindow,
    /// Open the Universal Floating Citation Picker without lifting the main library window.
    OpenCitePicker,
    /// Open Zinc Settings > Integrations.
    OpenSettings,
    /// Quit Zinc completely (stopping background services).
    Quit,
}

/// Live status snapshot displayed by the tray tooltip and menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStatus {
    pub zotero_port_active: bool,
    pub word_port_active: bool,
    pub tooltip: String,
}

/// Format a concise status tooltip describing the active integration endpoints.
pub fn format_tray_tooltip(zotero_port_active: bool, word_port_active: bool) -> String {
    use zn_i18n::MsgId;
    zn_ui_theme::tr(match (zotero_port_active, word_port_active) {
        (true, true) => MsgId::AppTrayTooltipBoth,
        (true, false) => MsgId::AppTrayTooltipZotero,
        (false, true) => MsgId::AppTrayTooltipWord,
        (false, false) => MsgId::AppTrayTooltipBackground,
    })
    .to_string()
}

struct SharedTrayState {
    commands: Mutex<Vec<TrayCommand>>,
    /// Raised for every command.
    news: Arc<WakeSignal>,
    status: Mutex<TrayStatus>,
    active: AtomicBool,
    stop: AtomicBool,
}

impl SharedTrayState {
    fn new(initial_status: TrayStatus, news: Arc<WakeSignal>) -> Self {
        Self {
            commands: Mutex::new(Vec::new()),
            news,
            status: Mutex::new(initial_status),
            active: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        }
    }

    fn push_command(&self, cmd: TrayCommand) {
        self.commands.lock().unwrap_or_else(|e| e.into_inner()).push(cmd);
        self.news.raise();
    }

    fn drain_commands(&self) -> Vec<TrayCommand> {
        let mut guard = self.commands.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    fn set_status(&self, status: TrayStatus) {
        let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
        *guard = status;
    }

    fn current_tooltip(&self) -> String {
        let guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
        guard.tooltip.clone()
    }
}

/// Handle to the running platform system tray icon.
///
/// Dropping the handle automatically calls [`SystemTrayHandle::stop`] to remove the tray icon
/// and join the background thread cleanly.
pub struct SystemTrayHandle {
    shared: Arc<SharedTrayState>,
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    backend: linux::BackendHandle,
    #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
    backend: windows::BackendHandle,
    #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
    backend: macos::BackendHandle,
    #[cfg(not(any(
        all(target_os = "linux", not(target_arch = "wasm32")),
        all(target_os = "windows", not(target_arch = "wasm32")),
        all(target_os = "macos", not(target_arch = "wasm32")),
    )))]
    backend: fallback::BackendHandle,
}

impl SystemTrayHandle {
    /// Start the platform system tray icon on a background thread.
    /// Returns `Ok(handle)` if started, or `Err(reason)` if the desktop environment has no tray.
    /// Raises `news` for every command.
    pub fn start(initial_status: TrayStatus, news: Arc<WakeSignal>) -> anyhow::Result<Self> {
        let shared = Arc::new(SharedTrayState::new(initial_status, news));

        #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
        let backend = linux::start(Arc::clone(&shared))?;

        #[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
        let backend = windows::start(Arc::clone(&shared))?;

        #[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
        let backend = macos::start(Arc::clone(&shared))?;

        #[cfg(not(any(
            all(target_os = "linux", not(target_arch = "wasm32")),
            all(target_os = "windows", not(target_arch = "wasm32")),
            all(target_os = "macos", not(target_arch = "wasm32")),
        )))]
        let backend = fallback::start(Arc::clone(&shared))?;

        Ok(Self { shared, backend })
    }

    /// Update tooltip/status displayed in the tray menu.
    pub fn update_status(&self, status: TrayStatus) {
        self.shared.set_status(status);
        self.backend.notify_status_changed();
    }

    /// Drain pending user commands from tray icon clicks / context menu items (non-blocking).
    pub fn drain_commands(&self) -> Vec<TrayCommand> {
        self.shared.drain_commands()
    }

    /// Returns true if the platform tray backend is active.
    pub fn is_active(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }

    /// Shut down and remove the tray icon cleanly.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.active.store(false, Ordering::SeqCst);
        self.backend.stop();
    }
}

impl Drop for SystemTrayHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

// -----------------------------------------------------------------------------
// Linux: Freedesktop / KDE / COSMIC StatusNotifierItem over session D-Bus
// -----------------------------------------------------------------------------

#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
mod linux {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread::JoinHandle;

    use anyhow::Context as _;
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Str, Structure};

    use super::{SharedTrayState, TrayCommand};

    const SNI_PATH: &str = "/StatusNotifierItem";
    const SNI_IFACE: &str = "org.kde.StatusNotifierItem";
    const DBUSMENU_PATH: &str = "/MenuBar";
    const DBUSMENU_IFACE: &str = "com.canonical.dbusmenu";
    const WATCHER_SERVICE: &str = "org.kde.StatusNotifierWatcher";
    const WATCHER_PATH: &str = "/StatusNotifierWatcher";
    const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";

    const MENU_ROOT_ID: i32 = 0;
    const MENU_STATUS_ID: i32 = 1;
    const MENU_SEP_TOP_ID: i32 = 2;
    const MENU_OPEN_ID: i32 = 3;
    const MENU_CITE_PICKER_ID: i32 = 7;
    const MENU_SETTINGS_ID: i32 = 4;
    const MENU_SEP_BOTTOM_ID: i32 = 5;
    const MENU_QUIT_ID: i32 = 6;
    const MENU_ALL_IDS: [i32; 8] = [
        MENU_ROOT_ID,
        MENU_STATUS_ID,
        MENU_SEP_TOP_ID,
        MENU_OPEN_ID,
        MENU_CITE_PICKER_ID,
        MENU_SETTINGS_ID,
        MENU_SEP_BOTTOM_ID,
        MENU_QUIT_ID,
    ];
    const MENU_CHILD_IDS: [i32; 7] = [
        MENU_STATUS_ID,
        MENU_SEP_TOP_ID,
        MENU_OPEN_ID,
        MENU_CITE_PICKER_ID,
        MENU_SETTINGS_ID,
        MENU_SEP_BOTTOM_ID,
        MENU_QUIT_ID,
    ];

    static NEXT_INSTANCE_ID: AtomicU32 = AtomicU32::new(1);

    pub(super) struct StatusNotifierItem {
        pub(super) shared: Arc<SharedTrayState>,
        pub(super) icon_name: &'static str,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItem {
        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".to_owned()
        }

        #[zbus(property)]
        fn id(&self) -> String {
            "org.zinc.app".to_owned()
        }

        #[zbus(property)]
        fn title(&self) -> String {
            "Zinc".to_owned()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "Active".to_owned()
        }

        #[zbus(property)]
        fn icon_name(&self) -> String {
            self.icon_name.to_owned()
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        pub(super) fn menu(&self) -> OwnedObjectPath {
            ObjectPath::from_static_str_unchecked(DBUSMENU_PATH).into()
        }

        #[zbus(property)]
        fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
            (
                String::new(),
                Vec::new(),
                "Zinc".to_string(),
                self.shared.current_tooltip(),
            )
        }

        fn activate(&self, _x: i32, _y: i32) {
            self.shared.push_command(TrayCommand::ShowWindow);
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            self.shared.push_command(TrayCommand::ShowWindow);
        }

        fn context_menu(&self, _x: i32, _y: i32) {
            self.shared.push_command(TrayCommand::ShowWindow);
        }

        fn scroll(&self, _delta: i32, _orientation: &str) {}
    }

    pub(super) struct DbusMenu {
        pub(super) shared: Arc<SharedTrayState>,
        pub(super) revision: Arc<AtomicU32>,
    }

    fn prop_str(value: impl Into<Str<'static>>) -> OwnedValue {
        OwnedValue::from(value.into())
    }

    fn command_for_menu_item(id: i32) -> Option<TrayCommand> {
        match id {
            MENU_OPEN_ID => Some(TrayCommand::ShowWindow),
            MENU_CITE_PICKER_ID => Some(TrayCommand::OpenCitePicker),
            MENU_SETTINGS_ID => Some(TrayCommand::OpenSettings),
            MENU_QUIT_ID => Some(TrayCommand::Quit),
            _ => None,
        }
    }

    fn build_node_properties(
        id: i32,
        tooltip: &str,
        property_names: &[String],
    ) -> Option<HashMap<String, OwnedValue>> {
        let mut props = HashMap::new();
        match id {
            MENU_ROOT_ID => {
                props.insert("children-display".to_owned(), prop_str("submenu"));
            }
            MENU_STATUS_ID => {
                props.insert("label".to_owned(), prop_str(tooltip.to_owned()));
                props.insert("enabled".to_owned(), OwnedValue::from(false));
                props.insert("visible".to_owned(), OwnedValue::from(true));
            }
            MENU_SEP_TOP_ID | MENU_SEP_BOTTOM_ID => {
                props.insert("type".to_owned(), prop_str("separator"));
                props.insert("visible".to_owned(), OwnedValue::from(true));
            }
            MENU_OPEN_ID => {
                props.insert(
                "label".to_owned(),
                prop_str(zn_ui_theme::tr(zn_i18n::MsgId::AppTrayOpenZinc).to_string()),
            );
                props.insert("enabled".to_owned(), OwnedValue::from(true));
                props.insert("visible".to_owned(), OwnedValue::from(true));
            }
            MENU_CITE_PICKER_ID => {
                props.insert(
                "label".to_owned(),
                prop_str(zn_ui_theme::tr(zn_i18n::MsgId::AppTrayQuickCite).to_string()),
            );
                props.insert("enabled".to_owned(), OwnedValue::from(true));
                props.insert("visible".to_owned(), OwnedValue::from(true));
            }
            MENU_SETTINGS_ID => {
                props.insert(
                "label".to_owned(),
                prop_str(zn_ui_theme::tr(zn_i18n::MsgId::AppTrayIntegrationsEllipsis).to_string()),
            );
                props.insert("enabled".to_owned(), OwnedValue::from(true));
                props.insert("visible".to_owned(), OwnedValue::from(true));
            }
            MENU_QUIT_ID => {
                props.insert(
                "label".to_owned(),
                prop_str(zn_ui_theme::tr(zn_i18n::MsgId::MenuQuitZinc).to_string()),
            );
                props.insert("enabled".to_owned(), OwnedValue::from(true));
                props.insert("visible".to_owned(), OwnedValue::from(true));
            }
            _ => return None,
        }

        if !property_names.is_empty() {
            props.retain(|key, _| property_names.iter().any(|wanted| wanted == key));
        }

        Some(props)
    }

    fn layout_node(
        id: i32,
        tooltip: &str,
        property_names: &[String],
        children: Vec<OwnedValue>,
    ) -> (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>) {
        let props = build_node_properties(id, tooltip, property_names).unwrap_or_default();
        (id, props, children)
    }

    impl DbusMenu {
        fn handle_event(&self, id: i32, event_id: &str) {
            if event_id == "clicked" {
                if let Some(cmd) = command_for_menu_item(id) {
                    self.shared.push_command(cmd);
                }
            }
        }
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl DbusMenu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> String {
            "ltr".to_owned()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "normal".to_owned()
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }

        pub(super) fn get_layout(
            &self,
            parent_id: i32,
            recursion_depth: i32,
            property_names: Vec<String>,
        ) -> (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)) {
            let revision = self.revision.load(Ordering::Acquire);
            let tooltip = self.shared.current_tooltip();
            let target_id = if build_node_properties(parent_id, &tooltip, &[]).is_some() {
                parent_id
            } else {
                MENU_ROOT_ID
            };
            let children = if target_id == MENU_ROOT_ID && recursion_depth != 0 {
                MENU_CHILD_IDS
                    .iter()
                    .filter_map(|&child_id| {
                        let node = layout_node(child_id, &tooltip, &property_names, Vec::new());
                        OwnedValue::try_from(Structure::from(node)).ok()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let root = layout_node(target_id, &tooltip, &property_names, children);
            (revision, root)
        }

        pub(super) fn get_group_properties(
            &self,
            ids: Vec<i32>,
            property_names: Vec<String>,
        ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
            let tooltip = self.shared.current_tooltip();
            let target_ids: Vec<i32> = if ids.is_empty() {
                MENU_ALL_IDS.to_vec()
            } else {
                ids
            };
            target_ids
                .into_iter()
                .filter_map(|id| {
                    build_node_properties(id, &tooltip, &property_names).map(|props| (id, props))
                })
                .collect()
        }

        pub(super) fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
            let tooltip = self.shared.current_tooltip();
            let mut props = build_node_properties(id, &tooltip, std::slice::from_ref(&name))
                .ok_or_else(|| zbus::fdo::Error::Failed(format!("Unknown menu item id: {id}")))?;
            props.remove(&name).ok_or_else(|| {
                zbus::fdo::Error::Failed(format!("Unknown property '{name}' on menu item {id}"))
            })
        }

        pub(super) fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
            self.handle_event(id, &event_id);
        }

        pub(super) fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
            for (id, event_id, _data, _timestamp) in events {
                self.handle_event(id, &event_id);
            }
            Vec::new()
        }

        pub(super) fn about_to_show(&self, _id: i32) -> bool {
            false
        }

        pub(super) fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
            (Vec::new(), Vec::new())
        }
    }

    #[derive(Default)]
    struct WakeState {
        tooltip_dirty: bool,
    }

    pub(super) struct BackendHandle {
        wake: Arc<(Mutex<WakeState>, Condvar)>,
        thread: Option<JoinHandle<()>>,
    }

    impl BackendHandle {
        pub(super) fn notify_status_changed(&self) {
            let (lock, cvar) = &*self.wake;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.tooltip_dirty = true;
            cvar.notify_all();
        }

        pub(super) fn stop(&mut self) {
            self.wake.1.notify_all();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn resolve_icon_name() -> &'static str {
        let mut roots = Vec::new();
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".local/share/icons"));
        }
        if let Some(xdg_data_home) = std::env::var_os("XDG_DATA_HOME") {
            roots.push(PathBuf::from(xdg_data_home).join("icons"));
        }
        if let Some(xdg_data_dirs) = std::env::var_os("XDG_DATA_DIRS") {
            for dir in std::env::split_paths(&xdg_data_dirs) {
                roots.push(dir.join("icons"));
            }
        } else {
            roots.push(PathBuf::from("/usr/local/share/icons"));
            roots.push(PathBuf::from("/usr/share/icons"));
        }

        let has_zinc_icon = roots.into_iter().any(|root| {
            let hicolor = root.join("hicolor");
            ["scalable/apps/zinc.svg", "256x256/apps/zinc.png", "128x128/apps/zinc.png", "48x48/apps/zinc.png"]
                .iter()
                .any(|rel| hicolor.join(rel).is_file())
        });

        if has_zinc_icon {
            "zinc"
        } else {
            "accessories-dictionary"
        }
    }

    pub(super) fn start(shared: Arc<SharedTrayState>) -> anyhow::Result<BackendHandle> {
        let instance_num = NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
        let bus_name = format!("org.kde.StatusNotifierItem-{}-{instance_num}", std::process::id());
        let icon_name = resolve_icon_name();

        let menu_revision = Arc::new(AtomicU32::new(1));
        let item = StatusNotifierItem {
            shared: Arc::clone(&shared),
            icon_name,
        };
        let menu = DbusMenu {
            shared: Arc::clone(&shared),
            revision: Arc::clone(&menu_revision),
        };

        let conn = zbus::blocking::connection::Builder::session()
            .context("Failed to initialize session D-Bus connection builder")?
            .serve_at(SNI_PATH, item)
            .context("Failed to register StatusNotifierItem interface on D-Bus")?
            .serve_at(DBUSMENU_PATH, menu)
            .context("Failed to register DbusMenu interface on D-Bus")?
            .name(bus_name.as_str())
            .context("Failed to configure StatusNotifierItem D-Bus name")?
            .build()
            .context("Failed to connect to session D-Bus for system tray")?;

        let watcher_registered = match conn.call_method(
            Some(WATCHER_SERVICE),
            WATCHER_PATH,
            Some(WATCHER_IFACE),
            "RegisterStatusNotifierItem",
            &(bus_name.as_str(),),
        ) {
            Ok(_) => true,
            Err(err) => {
                log::debug!(
                    "StatusNotifierWatcher unavailable ({err}); system tray backend not active"
                );
                false
            }
        };

        shared.active.store(watcher_registered, Ordering::Release);

        let wake = Arc::new((Mutex::new(WakeState::default()), Condvar::new()));
        let wake_thread = Arc::clone(&wake);
        let shared_thread = Arc::clone(&shared);

        let thread = std::thread::Builder::new()
            .name("zinc-tray-dbus".to_string())
            .spawn(move || {
                let (lock, cvar) = &*wake_thread;
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !shared_thread.stop.load(Ordering::Acquire) {
                    if guard.tooltip_dirty {
                        guard.tooltip_dirty = false;
                        // Drop the lock before doing blocking D-Bus I/O.
                        drop(guard);
                        let revision = menu_revision.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                        if let Err(err) = conn.emit_signal(
                            None::<&str>,
                            SNI_PATH,
                            SNI_IFACE,
                            "NewToolTip",
                            &(),
                        ) {
                            log::debug!("Failed to emit StatusNotifierItem NewToolTip: {err}");
                        }
                        if let Err(err) = conn.emit_signal(
                            None::<&str>,
                            DBUSMENU_PATH,
                            DBUSMENU_IFACE,
                            "LayoutUpdated",
                            &(revision, MENU_ROOT_ID),
                        ) {
                            log::debug!("Failed to emit dbusmenu LayoutUpdated: {err}");
                        }
                        guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                drop(guard);
                drop(conn);
            })
            .context("Failed to spawn Linux system tray thread")?;

        Ok(BackendHandle {
            wake,
            thread: Some(thread),
        })
    }
}

// -----------------------------------------------------------------------------
// Windows: Pure Win32 Shell_NotifyIconW + hidden message-only window + popup menu
// -----------------------------------------------------------------------------

#[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
mod windows {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread::JoinHandle;

    use anyhow::Context as _;

    use super::{SharedTrayState, TrayCommand};

    const HWND_MESSAGE: *mut c_void = (-3isize) as *mut c_void;
    const GWLP_USERDATA: i32 = -21;

    const WM_NULL: u32 = 0x0000;
    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_USER: u32 = 0x0400;
    const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
    const WM_TRAY_UPDATE_TIP: u32 = WM_USER + 2;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;

    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;

    const IMAGE_ICON: u32 = 1;
    const LR_LOADFROMFILE: u32 = 0x0010;
    const SM_CXSMICON: i32 = 49;
    const IDI_APPLICATION: *const u16 = 32512usize as *const u16;

    const MF_STRING: u32 = 0x0000_0000;
    const MF_SEPARATOR: u32 = 0x0000_0800;

    const TPM_LEFTALIGN: u32 = 0x0000;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_BOTTOMALIGN: u32 = 0x0020;
    const TPM_RETURNCMD: u32 = 0x0100;

    const MENU_OPEN_ZINC: usize = 1;
    const MENU_INTEGRATIONS_SETTINGS: usize = 2;
    const MENU_QUIT_ZINC: usize = 3;
    const MENU_CITE_PICKER: usize = 4;

    static NEXT_TRAY_ID: AtomicU32 = AtomicU32::new(1);

    type WndProc = unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
    }

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: WndProc,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        h_wnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(wnd_class: *const WndClassW) -> u16;
        fn UnregisterClassW(class_name: *const u16, instance: *mut c_void) -> i32;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetMessageW(
            msg: *mut Msg,
            hwnd: *mut c_void,
            msg_filter_min: u32,
            msg_filter_max: u32,
        ) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn PostQuitMessage(exit_code: i32);
        fn LoadImageW(
            hinst: *mut c_void,
            name: *const u16,
            img_type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> *mut c_void;
        fn LoadIconW(hinst: *mut c_void, icon_name: *const u16) -> *mut c_void;
        fn DestroyIcon(hicon: *mut c_void) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn CreatePopupMenu() -> *mut c_void;
        fn AppendMenuW(
            hmenu: *mut c_void,
            flags: u32,
            id_new_item: usize,
            new_item: *const u16,
        ) -> i32;
        fn TrackPopupMenu(
            hmenu: *mut c_void,
            flags: u32,
            x: i32,
            y: i32,
            reserved: i32,
            hwnd: *mut c_void,
            prc_rect: *const c_void,
        ) -> i32;
        fn DestroyMenu(hmenu: *mut c_void) -> i32;
        fn GetCursorPos(point: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        #[cfg(target_pointer_width = "64")]
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new_long: isize) -> isize;
        #[cfg(target_pointer_width = "64")]
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        #[cfg(target_pointer_width = "32")]
        fn SetWindowLongW(hwnd: *mut c_void, index: i32, new_long: i32) -> i32;
        #[cfg(target_pointer_width = "32")]
        fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> i32;
    }

    struct WindowContext {
        shared: Arc<SharedTrayState>,
        tray_id: u32,
        hicon: *mut c_void,
    }

    pub(super) struct BackendHandle {
        hwnd: Arc<AtomicIsize>,
        thread: Option<JoinHandle<()>>,
    }

    impl BackendHandle {
        pub(super) fn notify_status_changed(&self) {
            let raw = self.hwnd.load(Ordering::Acquire);
            if raw != 0 {
                // SAFETY: `raw` is either 0 or the live message-only HWND while the tray thread runs.
                unsafe {
                    PostMessageW(raw as *mut c_void, WM_TRAY_UPDATE_TIP, 0, 0);
                }
            }
        }

        pub(super) fn stop(&mut self) {
            let raw = self.hwnd.load(Ordering::Acquire);
            if raw != 0 {
                // SAFETY: `PostMessageW` is thread-safe and requests the hidden window to close.
                unsafe {
                    PostMessageW(raw as *mut c_void, WM_CLOSE, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn write_tip(dst: &mut [u16; 128], tooltip: &str) {
        dst.fill(0);
        for (slot, unit) in dst.iter_mut().take(127).zip(tooltip.encode_utf16()) {
            *slot = unit;
        }
    }

    fn new_nid(hwnd: *mut c_void, tray_id: u32, hicon: *mut c_void) -> NotifyIconDataW {
        NotifyIconDataW {
            cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
            h_wnd: hwnd,
            u_id: tray_id,
            u_flags: 0,
            u_callback_message: 0,
            h_icon: hicon,
            sz_tip: [0; 128],
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_timeout_or_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: Guid::default(),
            h_balloon_icon: null_mut(),
        }
    }

    fn find_icon_path() -> Option<PathBuf> {
        let mut candidates = Vec::new();
        for root in zn_ui_theme::platform::vendor_search_roots() {
            candidates.push(root.join("icon.ico"));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("icon.ico"));
                candidates.push(dir.join("assets").join("icon.ico"));
            }
        }
        if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from) {
            if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
                candidates.push(gpui_rs_root.join("assets").join("icon.ico"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("gpui-rs").join("assets").join("icon.ico"));
            candidates.push(cwd.join("assets").join("icon.ico"));
            candidates.push(cwd.join("icon.ico"));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    fn load_tray_icon() -> (*mut c_void, bool) {
        // SAFETY: `GetSystemMetrics` and `LoadImageW` / `LoadIconW` are called on the tray thread;
        // returned icon handles are checked against null before use.
        unsafe {
            let cx = match GetSystemMetrics(SM_CXSMICON) {
                n if n > 0 => n,
                _ => 16,
            };
            if let Some(path) = find_icon_path() {
                let wide_path = wide(&path.to_string_lossy());
                let hicon = LoadImageW(
                    null_mut(),
                    wide_path.as_ptr(),
                    IMAGE_ICON,
                    cx,
                    cx,
                    LR_LOADFROMFILE,
                );
                if !hicon.is_null() {
                    return (hicon, true);
                }
            }
            (LoadIconW(null_mut(), IDI_APPLICATION), false)
        }
    }

    fn set_user_data(hwnd: *mut c_void, ptr: isize) {
        #[cfg(target_pointer_width = "64")]
        // SAFETY: `hwnd` is a valid window created on this thread.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
        }
        #[cfg(target_pointer_width = "32")]
        // SAFETY: `hwnd` is a valid window created on this thread.
        unsafe {
            SetWindowLongW(hwnd, GWLP_USERDATA, ptr as i32);
        }
    }

    fn get_user_data(hwnd: *mut c_void) -> isize {
        #[cfg(target_pointer_width = "64")]
        // SAFETY: `hwnd` is a valid window passed by Win32 `DispatchMessageW`.
        unsafe {
            GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        }
        #[cfg(target_pointer_width = "32")]
        // SAFETY: `hwnd` is a valid window passed by Win32 `DispatchMessageW`.
        unsafe {
            GetWindowLongW(hwnd, GWLP_USERDATA) as isize
        }
    }

    fn show_context_menu(hwnd: *mut c_void, shared: &SharedTrayState) {
        let open_label = wide(zn_ui_theme::tr(zn_i18n::MsgId::AppTrayOpenZinc).as_ref());
        let cite_picker_label = wide(zn_ui_theme::tr(zn_i18n::MsgId::AppTrayQuickCite).as_ref());
        let settings_label = wide(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntegrationsSettingsBtn).as_ref());
        let quit_label = wide(zn_ui_theme::tr(zn_i18n::MsgId::MenuQuitZinc).as_ref());

        // SAFETY: All Win32 menu operations occur on the thread owning `hwnd`; menu strings are
        // NUL-terminated UTF-16 slices and `hmenu` is destroyed before returning.
        let selected = unsafe {
            let hmenu = CreatePopupMenu();
            if hmenu.is_null() {
                return;
            }
            AppendMenuW(hmenu, MF_STRING, MENU_OPEN_ZINC, open_label.as_ptr());
            AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_CITE_PICKER,
                cite_picker_label.as_ptr(),
            );
            AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_INTEGRATIONS_SETTINGS,
                settings_label.as_ptr(),
            );
            AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(hmenu, MF_STRING, MENU_QUIT_ZINC, quit_label.as_ptr());

            let mut pt = Point::default();
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(hmenu);
            cmd as usize
        };

        match selected {
            MENU_OPEN_ZINC => shared.push_command(TrayCommand::ShowWindow),
            MENU_CITE_PICKER => shared.push_command(TrayCommand::OpenCitePicker),
            MENU_INTEGRATIONS_SETTINGS => shared.push_command(TrayCommand::OpenSettings),
            MENU_QUIT_ZINC => shared.push_command(TrayCommand::Quit),
            _ => {}
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        let user_ptr = get_user_data(hwnd) as *const WindowContext;
        match msg {
            WM_TRAY_CALLBACK => {
                if !user_ptr.is_null() {
                    // SAFETY: `user_ptr` remains valid for the entire message loop on this thread.
                    let ctx = unsafe { &*user_ptr };
                    let mouse_msg = (lparam as u32) & 0xFFFF;
                    match mouse_msg {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            ctx.shared.push_command(TrayCommand::ShowWindow);
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            show_context_menu(hwnd, &ctx.shared);
                        }
                        _ => {}
                    }
                }
                0
            }
            WM_TRAY_UPDATE_TIP => {
                if !user_ptr.is_null() {
                    // SAFETY: `user_ptr` remains valid for the entire message loop on this thread.
                    let ctx = unsafe { &*user_ptr };
                    let mut nid = new_nid(hwnd, ctx.tray_id, ctx.hicon);
                    nid.u_flags = NIF_TIP;
                    write_tip(&mut nid.sz_tip, &ctx.shared.current_tooltip());
                    // SAFETY: `nid` is fully initialized with `cb_size == size_of::<NotifyIconDataW>()`.
                    unsafe {
                        Shell_NotifyIconW(NIM_MODIFY, &nid);
                    }
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: `hwnd` is owned by this thread and safe to destroy on close.
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                if !user_ptr.is_null() {
                    // SAFETY: `user_ptr` remains valid for the entire message loop on this thread.
                    let ctx = unsafe { &*user_ptr };
                    let delete_nid = new_nid(hwnd, ctx.tray_id, null_mut());
                    // SAFETY: `hwnd` is still valid inside `WM_DESTROY`; deletes the tray icon cleanly.
                    unsafe {
                        Shell_NotifyIconW(NIM_DELETE, &delete_nid);
                    }
                    set_user_data(hwnd, 0);
                }
                // SAFETY: Posts `WM_QUIT` to exit the tray thread's `GetMessageW` loop.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                // SAFETY: Standard Win32 default window procedure forwarding.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    pub(super) fn start(shared: Arc<SharedTrayState>) -> anyhow::Result<BackendHandle> {
        let tray_id = NEXT_TRAY_ID.fetch_add(1, Ordering::Relaxed);
        let hwnd_cell = Arc::new(AtomicIsize::new(0));
        let hwnd_thread = Arc::clone(&hwnd_cell);
        let shared_thread = Arc::clone(&shared);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<anyhow::Result<()>>(1);

        let thread = std::thread::Builder::new()
            .name("zinc-tray-win32".to_string())
            .spawn(move || {
                // SAFETY: `GetModuleHandleW(null)` returns the current executable's HINSTANCE.
                let hinstance = unsafe { GetModuleHandleW(null_mut()) };
                let class_name = wide(&format!("ZincTrayWindow_{tray_id}"));
                let window_name = wide("ZincTray");

                let wc = WndClassW {
                    style: 0,
                    lpfn_wnd_proc: wnd_proc,
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinstance,
                    h_icon: null_mut(),
                    h_cursor: null_mut(),
                    hbr_background: null_mut(),
                    lpsz_menu_name: null_mut(),
                    lpsz_class_name: class_name.as_ptr(),
                };

                // SAFETY: `wc` is valid for the duration of `RegisterClassW`, with NUL-terminated class name.
                let atom = unsafe { RegisterClassW(&wc) };
                if atom == 0 {
                    let _ = ready_tx.send(Err(anyhow::anyhow!("RegisterClassW failed for tray window")));
                    return;
                }

                // SAFETY: Creates a hidden message-only window (`HWND_MESSAGE`) owned by this thread.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        window_name.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        null_mut(),
                        hinstance,
                        null_mut(),
                    )
                };

                if hwnd.is_null() {
                    // SAFETY: `class_name` was registered above on `hinstance`.
                    unsafe {
                        UnregisterClassW(class_name.as_ptr(), hinstance);
                    }
                    let _ = ready_tx.send(Err(anyhow::anyhow!("CreateWindowExW failed for tray window")));
                    return;
                }

                let (hicon, owns_icon) = load_tray_icon();
                let ctx = Box::new(WindowContext {
                    shared: Arc::clone(&shared_thread),
                    tray_id,
                    hicon,
                });
                let ctx_ptr = Box::into_raw(ctx);
                set_user_data(hwnd, ctx_ptr as isize);

                let mut nid = new_nid(hwnd, tray_id, hicon);
                nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                nid.u_callback_message = WM_TRAY_CALLBACK;
                write_tip(&mut nid.sz_tip, &shared_thread.current_tooltip());

                // SAFETY: `nid` points to a valid `NotifyIconDataW` for `hwnd` owned by this thread.
                let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
                if added == 0 {
                    set_user_data(hwnd, 0);
                    // SAFETY: `ctx_ptr` was created via `Box::into_raw` above and no window callbacks remain.
                    unsafe {
                        drop(Box::from_raw(ctx_ptr));
                        DestroyWindow(hwnd);
                        if owns_icon && !hicon.is_null() {
                            DestroyIcon(hicon);
                        }
                        UnregisterClassW(class_name.as_ptr(), hinstance);
                    }
                    let _ = ready_tx.send(Err(anyhow::anyhow!(
                        "Shell_NotifyIconW(NIM_ADD) failed; desktop tray unavailable"
                    )));
                    return;
                }

                hwnd_thread.store(hwnd as isize, Ordering::Release);
                shared_thread.active.store(true, Ordering::Release);
                let _ = ready_tx.send(Ok(()));

                let mut msg = Msg {
                    hwnd: null_mut(),
                    message: 0,
                    w_param: 0,
                    l_param: 0,
                    time: 0,
                    pt: Point::default(),
                };
                loop {
                    // SAFETY: `msg` is stack-allocated and valid for `GetMessageW`.
                    let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                    if res <= 0 {
                        break;
                    }
                    // SAFETY: `msg` was populated by `GetMessageW` on this thread.
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                hwnd_thread.store(0, Ordering::Release);
                shared_thread.active.store(false, Ordering::Release);

                let delete_nid = new_nid(hwnd, tray_id, null_mut());
                // SAFETY: Ensures the tray icon is removed if the loop exited unexpectedly, frees `ctx_ptr`,
                // and releases icon/window class resources owned by this thread.
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &delete_nid);
                    drop(Box::from_raw(ctx_ptr));
                    if owns_icon && !hicon.is_null() {
                        DestroyIcon(hicon);
                    }
                    UnregisterClassW(class_name.as_ptr(), hinstance);
                }
            })
            .context("Failed to spawn Windows system tray thread")?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(BackendHandle {
                hwnd: hwnd_cell,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                Err(anyhow::anyhow!("Windows system tray thread exited before initialization"))
            }
        }
    }
}

// -----------------------------------------------------------------------------
// macOS: Native AppKit NSStatusBar / NSStatusItem / NSMenu via objc2-app-kit
// -----------------------------------------------------------------------------

#[cfg(all(target_os = "macos", not(target_arch = "wasm32")))]
mod macos {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::{NSObject, NSString};

    use super::{SharedTrayState, TrayCommand};

    struct TrayTargetIvars {
        shared: Arc<SharedTrayState>,
    }

    // SAFETY:
    // - `NSObject` has no subclassing invariants beyond standard Cocoa object lifecycle.
    // - `ZincTrayTarget` does not implement `Drop` and is restricted to the AppKit main thread.
    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = TrayTargetIvars]
        struct ZincTrayTarget;

        impl ZincTrayTarget {
            #[unsafe(method(zincShowWindow:))]
            fn zinc_show_window(&self, _sender: Option<&AnyObject>) {
                self.ivars().shared.push_command(TrayCommand::ShowWindow);
            }

            #[unsafe(method(zincOpenCitePicker:))]
            fn zinc_open_cite_picker(&self, _sender: Option<&AnyObject>) {
                self.ivars().shared.push_command(TrayCommand::OpenCitePicker);
            }

            #[unsafe(method(zincOpenSettings:))]
            fn zinc_open_settings(&self, _sender: Option<&AnyObject>) {
                self.ivars().shared.push_command(TrayCommand::OpenSettings);
            }

            #[unsafe(method(zincQuit:))]
            fn zinc_quit(&self, _sender: Option<&AnyObject>) {
                self.ivars().shared.push_command(TrayCommand::Quit);
            }
        }
    );

    impl ZincTrayTarget {
        fn new(mtm: MainThreadMarker, shared: Arc<SharedTrayState>) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(TrayTargetIvars { shared });
            // SAFETY: `NSObject`'s `-init` is safe on a freshly allocated subclass with ivars set.
            unsafe { msg_send![super(this), init] }
        }
    }

    fn make_action_item(
        mtm: MainThreadMarker,
        title: &str,
        action: Sel,
        target: &ZincTrayTarget,
    ) -> Retained<NSMenuItem> {
        let title_ns = NSString::from_str(title);
        let empty = NSString::from_str("");
        // SAFETY: `action` matches a method declared on `ZincTrayTarget`, which stays retained
        // in `BackendHandle` for the lifetime of the menu item.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &title_ns,
                Some(action),
                &empty,
            )
        };
        let target_obj: &AnyObject = target.as_ref();
        // SAFETY: `target` is retained by `BackendHandle` while the menu item is attached to the menu.
        unsafe {
            item.setTarget(Some(target_obj));
        }
        item
    }

    pub(super) struct BackendHandle {
        shared: Arc<SharedTrayState>,
        status_item: Option<Retained<NSStatusItem>>,
        status_menu_item: Option<Retained<NSMenuItem>>,
        _menu: Option<Retained<NSMenu>>,
        _target: Option<Retained<ZincTrayTarget>>,
    }

    impl BackendHandle {
        pub(super) fn notify_status_changed(&self) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let tooltip = self.shared.current_tooltip();
            let tooltip_ns = NSString::from_str(&tooltip);
            if let Some(ref status_item) = self.status_item
                && let Some(button) = status_item.button(mtm)
            {
                button.setToolTip(Some(&tooltip_ns));
            }
            if let Some(ref item) = self.status_menu_item {
                item.setTitle(&tooltip_ns);
            }
        }

        pub(super) fn stop(&mut self) {
            if let Some(item) = self.status_item.take()
                && MainThreadMarker::new().is_some()
            {
                item.setMenu(None);
                NSStatusBar::systemStatusBar().removeStatusItem(&item);
            }
            self.status_menu_item = None;
            self._menu = None;
            self._target = None;
        }
    }

    pub(super) fn start(shared: Arc<SharedTrayState>) -> anyhow::Result<BackendHandle> {
        let Some(mtm) = MainThreadMarker::new() else {
            anyhow::bail!("macOS system tray must be initialized on the AppKit main thread");
        };

        let status_bar = NSStatusBar::systemStatusBar();
        let status_item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
        let tooltip = shared.current_tooltip();
        let tooltip_ns = NSString::from_str(&tooltip);

        if let Some(button) = status_item.button(mtm) {
            let desc = NSString::from_str("Zinc");
            let symbol = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("books.vertical"),
                Some(&desc),
            )
            .or_else(|| {
                NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str("book.closed"),
                    Some(&desc),
                )
            });
            if let Some(img) = symbol {
                img.setTemplate(true);
                button.setImage(Some(&img));
            } else {
                button.setTitle(&NSString::from_str("Zn"));
            }
            button.setToolTip(Some(&tooltip_ns));
        }

        let target = ZincTrayTarget::new(mtm, Arc::clone(&shared));
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Zinc"));

        // Disabled status line showing active Zotero ports (:23119, :23116).
        let empty = NSString::from_str("");
        // SAFETY: `None` selector is valid for a non-interactive status menu item.
        let status_menu_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &tooltip_ns,
                None,
                &empty,
            )
        };
        status_menu_item.setEnabled(false);
        menu.addItem(&status_menu_item);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let open_item = make_action_item(mtm, &zn_ui_theme::tr(zn_i18n::MsgId::AppTrayOpenZinc), sel!(zincShowWindow:), &target);
        menu.addItem(&open_item);

        let cite_picker_item = make_action_item(
            mtm,
            &zn_ui_theme::tr(zn_i18n::MsgId::AppTrayQuickCite),
            sel!(zincOpenCitePicker:),
            &target,
        );
        menu.addItem(&cite_picker_item);

        let settings_item = make_action_item(
            mtm,
            &zn_ui_theme::tr(zn_i18n::MsgId::AppTrayIntegrationsSettings),
            sel!(zincOpenSettings:),
            &target,
        );
        menu.addItem(&settings_item);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let quit_item = make_action_item(mtm, &zn_ui_theme::tr(zn_i18n::MsgId::ShortcutQuit), sel!(zincQuit:), &target);
        menu.addItem(&quit_item);

        status_item.setMenu(Some(&menu));
        shared.active.store(true, Ordering::Release);

        Ok(BackendHandle {
            shared,
            status_item: Some(status_item),
            status_menu_item: Some(status_menu_item),
            _menu: Some(menu),
            _target: Some(target),
        })
    }
}

// -----------------------------------------------------------------------------
// Other Unix / wasm32: Clean non-failing fallback handle
// -----------------------------------------------------------------------------

#[cfg(not(any(
    all(target_os = "linux", not(target_arch = "wasm32")),
    all(target_os = "windows", not(target_arch = "wasm32")),
    all(target_os = "macos", not(target_arch = "wasm32")),
)))]
mod fallback {
    use std::sync::Arc;

    use super::SharedTrayState;

    pub(super) struct BackendHandle;

    impl BackendHandle {
        pub(super) fn notify_status_changed(&self) {}

        pub(super) fn stop(&mut self) {}
    }

    pub(super) fn start(_shared: Arc<SharedTrayState>) -> anyhow::Result<BackendHandle> {
        Ok(BackendHandle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_tray_tooltip_covers_all_combinations() {
        let both = format_tray_tooltip(true, true);
        let zotero_only = format_tray_tooltip(true, false);
        let word_only = format_tray_tooltip(false, true);
        let neither = format_tray_tooltip(false, false);

        assert!(both.starts_with("Zinc"));
        assert!(both.contains(":23119"));
        assert!(both.contains(":23116"));

        assert!(zotero_only.starts_with("Zinc"));
        assert!(zotero_only.contains(":23119"));
        assert!(!zotero_only.contains(":23116"));

        assert!(word_only.starts_with("Zinc"));
        assert!(!word_only.contains(":23119"));
        assert!(word_only.contains(":23116"));

        assert!(neither.starts_with("Zinc"));
        assert!(!neither.contains(":23119"));
        assert!(!neither.contains(":23116"));

        let unique = std::collections::HashSet::from([both, zotero_only, word_only, neither]);
        assert_eq!(unique.len(), 4);
    }

    #[test]
    fn command_queue_preserves_fifo_order_and_drains_cleanly() {
        let state = SharedTrayState::new(TrayStatus {
            zotero_port_active: true,
            word_port_active: true,
            tooltip: format_tray_tooltip(true, true),
        }, Arc::default());

        assert!(state.drain_commands().is_empty());

        state.push_command(TrayCommand::ShowWindow);
        state.push_command(TrayCommand::OpenSettings);
        state.push_command(TrayCommand::Quit);

        assert_eq!(
            state.drain_commands(),
            vec![
                TrayCommand::ShowWindow,
                TrayCommand::OpenSettings,
                TrayCommand::Quit,
            ]
        );
        assert!(state.drain_commands().is_empty());
    }

    #[test]
    fn update_status_refreshes_tooltip() {
        let state = SharedTrayState::new(TrayStatus {
            zotero_port_active: false,
            word_port_active: false,
            tooltip: format_tray_tooltip(false, false),
        }, Arc::default());
        assert_eq!(state.current_tooltip(), format_tray_tooltip(false, false));

        let next = format_tray_tooltip(true, false);
        state.set_status(TrayStatus {
            zotero_port_active: true,
            word_port_active: false,
            tooltip: next.clone(),
        });
        assert_eq!(state.current_tooltip(), next);
    }

    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    #[test]
    fn linux_dbusmenu_layout_matches_expected_items() {
        use std::collections::HashMap;
        use std::sync::atomic::AtomicU32;
        use zbus::zvariant::OwnedValue;

        let tooltip = format_tray_tooltip(true, true);
        let state = Arc::new(SharedTrayState::new(TrayStatus {
            zotero_port_active: true,
            word_port_active: true,
            tooltip: tooltip.clone(),
        }, Arc::default()));
        let menu = linux::DbusMenu {
            shared: Arc::clone(&state),
            revision: Arc::new(AtomicU32::new(1)),
        };

        let (rev, (root_id, root_props, children)) = menu.get_layout(0, -1, Vec::new());
        assert_eq!(rev, 1);
        assert_eq!(root_id, 0);
        assert_eq!(
            <&str>::try_from(&root_props["children-display"]).unwrap(),
            "submenu"
        );
        assert_eq!(children.len(), 7);

        let decoded: Vec<(i32, HashMap<String, OwnedValue>, Vec<OwnedValue>)> = children
            .into_iter()
            .map(|child| TryFrom::try_from(child).unwrap())
            .collect();

        assert_eq!(decoded[0].0, 1);
        assert_eq!(<&str>::try_from(&decoded[0].1["label"]).unwrap(), tooltip);
        assert!(!bool::try_from(&decoded[0].1["enabled"]).unwrap());
        assert!(bool::try_from(&decoded[0].1["visible"]).unwrap());

        assert_eq!(decoded[1].0, 2);
        assert_eq!(
            <&str>::try_from(&decoded[1].1["type"]).unwrap(),
            "separator"
        );

        assert_eq!(decoded[2].0, 3);
        assert_eq!(
            <&str>::try_from(&decoded[2].1["label"]).unwrap(),
            "Open Zinc"
        );
        assert!(bool::try_from(&decoded[2].1["enabled"]).unwrap());

        assert_eq!(decoded[3].0, 7);
        assert_eq!(
            <&str>::try_from(&decoded[3].1["label"]).unwrap(),
            "Quick Cite Picker…"
        );
        assert!(bool::try_from(&decoded[3].1["enabled"]).unwrap());

        assert_eq!(decoded[4].0, 4);
        assert_eq!(
            <&str>::try_from(&decoded[4].1["label"]).unwrap(),
            "Integrations Settings…"
        );
        assert!(bool::try_from(&decoded[4].1["enabled"]).unwrap());

        assert_eq!(decoded[5].0, 5);
        assert_eq!(
            <&str>::try_from(&decoded[5].1["type"]).unwrap(),
            "separator"
        );

        assert_eq!(decoded[6].0, 6);
        assert_eq!(
            <&str>::try_from(&decoded[6].1["label"]).unwrap(),
            "Quit Zinc"
        );
        assert!(bool::try_from(&decoded[6].1["enabled"]).unwrap());

        let (_, (_, _, shallow_children)) = menu.get_layout(0, 0, Vec::new());
        assert!(shallow_children.is_empty());

        let (_, (single_id, single_props, single_children)) = menu.get_layout(3, -1, Vec::new());
        assert_eq!(single_id, 3);
        assert_eq!(
            <&str>::try_from(&single_props["label"]).unwrap(),
            "Open Zinc"
        );
        assert!(single_children.is_empty());

        let label_prop = menu.get_property(3, "label".to_owned()).unwrap();
        assert_eq!(<&str>::try_from(&label_prop).unwrap(), "Open Zinc");
        assert!(menu.get_property(99, "label".to_owned()).is_err());

        let group = menu.get_group_properties(vec![1, 3], vec!["label".to_owned()]);
        assert_eq!(group.len(), 2);
        assert_eq!(group[0].1.len(), 1);
        assert_eq!(group[1].1.len(), 1);

        assert!(!menu.about_to_show(0));
        assert_eq!(menu.about_to_show_group(vec![0, 1]), (Vec::new(), Vec::new()));

        let sni = linux::StatusNotifierItem {
            shared: Arc::clone(&state),
            icon_name: "zinc",
        };
        assert_eq!(sni.menu().as_str(), "/MenuBar");
    }

    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    #[test]
    fn linux_dbusmenu_events_enqueue_expected_tray_commands() {
        use std::sync::atomic::AtomicU32;
        use zbus::zvariant::OwnedValue;

        let state = Arc::new(SharedTrayState::new(TrayStatus {
            zotero_port_active: true,
            word_port_active: true,
            tooltip: format_tray_tooltip(true, true),
        }, Arc::default()));
        let menu = linux::DbusMenu {
            shared: Arc::clone(&state),
            revision: Arc::new(AtomicU32::new(1)),
        };

        menu.event(3, "clicked".to_owned(), OwnedValue::from(0i32), 0);
        menu.event(7, "clicked".to_owned(), OwnedValue::from(0i32), 0);
        menu.event(4, "clicked".to_owned(), OwnedValue::from(0i32), 0);
        menu.event(6, "clicked".to_owned(), OwnedValue::from(0i32), 0);
        menu.event(1, "clicked".to_owned(), OwnedValue::from(0i32), 0);
        menu.event(3, "hovered".to_owned(), OwnedValue::from(0i32), 0);

        assert_eq!(
            state.drain_commands(),
            vec![
                TrayCommand::ShowWindow,
                TrayCommand::OpenCitePicker,
                TrayCommand::OpenSettings,
                TrayCommand::Quit,
            ]
        );

        let errors = menu.event_group(vec![
            (4, "clicked".to_owned(), OwnedValue::from(0i32), 1),
            (6, "clicked".to_owned(), OwnedValue::from(0i32), 2),
        ]);
        assert!(errors.is_empty());
        assert_eq!(
            state.drain_commands(),
            vec![TrayCommand::OpenSettings, TrayCommand::Quit]
        );
    }
}
