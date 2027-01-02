//! AppState bridge for plugin UI host actions and plugin menus.
//!
//! The app calls [`AppState::apply_plugin_ui_actions`] on the UI thread. Toasts go into Zinc's toast
//! state here, dialog content is mounted, and the dialog surface (`zn-ui-chrome`) is told to redraw.
//! Every call into a plugin that follows from the user's clicks (dialog, toast and menu events) runs
//! off the UI thread, where `ui.confirm` and friends can wait for an answer.

use std::collections::{HashMap, HashSet};

use gpui::Context;
use serde::Deserialize;
use serde_json::{json, Value};
use zn_db::db::libraries::USER_LIBRARY;
use zn_wasm_runtime::host_extend::{
    condition_holds, CondCtx, Condition, EntryKind, LocalizedString, MenuTarget, ResolvedEntry, RowKind, TabRef,
    TreeRow, MENU_SHOWING_WAIT_MS,
};
use zn_wasm_runtime::{
    dispatch_ui_import, PluginHostRuntime, PluginReaderHost, ReaderControlAction, ReaderSnapshot,
};

pub use zn_wasm_runtime::host_ui::{
    default_ui_text, initial_value, ButtonRole, DialogButton, FormValue, InstanceId, MenuAnchor,
    MenuEntry, MenuItemKind, OpenDialogView, PluginUiHost, RequestId, Tone, UiAction, UiAnswer,
    UiDelivery, UiSurface,
};
pub use zn_wasm_runtime::WitUiEvent;

use crate::backend::menus_extra::ExtraAction;
use crate::backend::AppState;
use crate::shortcuts::{plugin_command, plugin_command_parts};
use crate::types::{
    ActiveDialog, ActiveTab, LibraryView, MenuAction, PopupMenuItem, ToastKind, ToastMessage,
};

/// Selected item keys a menu context carries (`extend.context.items`).
const MENU_CONTEXT_ITEMS_MAX: usize = 2_000;

const PLUGIN_TOAST_ID_BIT: u64 = 1 << 63;

/// More plugin toasts than this do not wait.
const HELD_TOASTS_MAX: usize = 20;

/// A toast that waits, and for how many seconds it is then shown; without, until it is dismissed.
pub(super) type HeldToast = (ToastMessage, Option<u64>);

impl AppState {
    /// Returns the same UI-import host used by live plugin components.
    pub fn plugin_ui_host(&self) -> Option<PluginUiHost> {
        self.plugin_host
            .lock()
            .ok()
            .map(|host| host.plugin_ui_host())
    }

    /// The UI host, or `None` while plugin code holds the runtime: for drawing and input, which must not wait.
    pub fn try_plugin_ui_host(&self) -> Option<PluginUiHost> {
        self.plugin_host
            .try_lock()
            .ok()
            .map(|host| host.plugin_ui_host())
    }

    /// Tells whether AI Chat shows a question that only the person may answer.
    pub fn set_chat_question_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.chat_question_shown != shown {
            self.chat_question_shown = shown;
            self.sync_held_plugin_toasts(cx);
            cx.notify();
        }
    }

    /// Tells whether Zinc asks what a plugin may do.
    pub fn set_plugin_permissions_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.plugin_permissions_shown != shown {
            self.plugin_permissions_shown = shown;
            self.sync_held_plugin_toasts(cx);
            cx.notify();
        }
    }

    /// Whether the dialogs, menus and toasts of plugins wait: Zinc asks the person something, and
    /// nothing a plugin draws may cover the question, look like it or take a click meant for it.
    /// What waits is kept, and appears when the question is gone.
    pub fn holds_plugin_ui(&self) -> bool {
        self.chat_question_shown
            || self.plugin_permissions_shown
            || matches!(self.open_dialog, Some(ActiveDialog::Question(_)))
    }

    fn sync_held_plugin_toasts(&mut self, cx: &mut Context<Self>) {
        if !self.holds_plugin_ui() {
            for (toast, secs) in self.held_plugin_toasts.take().unwrap_or_default() {
                let id = toast.id;
                self.toasts.push(toast);
                if let Some(secs) = secs {
                    self.schedule_toast_hide(id, secs, cx);
                }
            }
        } else if self.held_plugin_toasts.is_none() {
            let shown = std::mem::take(&mut self.toasts);
            let (held, kept) = shown.into_iter().partition(|t| plugin_toast_instance(t.id).is_some());
            let held: Vec<ToastMessage> = held;
            self.toasts = kept;
            let held = held.into_iter().map(|toast| {
                let secs = toast.kind.auto_hide_secs();
                (toast, secs)
            });
            self.held_plugin_toasts = Some(held.collect());
        }
    }

    /// Carries out the queued plugin UI actions and returns those that are for mounted views (push,
    /// refresh, focus and so on).
    pub fn take_plugin_ui_actions(&mut self, cx: &mut Context<Self>) -> Vec<UiAction> {
        match self.plugin_ui_host() {
            Some(host) => self.run_plugin_ui_actions(&host, cx),
            None => Vec::new(),
        }
    }

    /// The same from the app's render and poll paths: uses `try_lock()` so a plugin call holding
    /// `plugin_host` never blocks them; what is queued is picked up on the next tick.
    pub fn apply_plugin_ui_actions(&mut self, cx: &mut Context<Self>) {
        if let Some(host) = self.try_plugin_ui_host() {
            self.run_plugin_ui_actions(&host, cx);
        }
        self.sync_plugin_reader_state();
        let _ = self.apply_plugin_reader_actions(cx);
    }

    /// Returns the shared `reader` host used by live plugin components. The host has its own
    /// short-lived state lock, independent of the runtime lock held while plugin code executes.
    pub fn plugin_reader_host(&self) -> Option<PluginReaderHost> {
        Some(self.plugin_reader_host.clone())
    }

    /// Handles needed by native reader popup views. Cloning them takes no runtime lock.
    pub fn plugin_popup_runtime(&self) -> std::sync::Arc<std::sync::Mutex<PluginHostRuntime>> {
        self.plugin_host.clone()
    }

    /// The live UI import state for native popup mounting, without taking the runtime lock.
    pub fn plugin_popup_ui_host(&self) -> PluginUiHost {
        self.plugin_popup_ui_host.clone()
    }

    /// Non-blocking variant of [`Self::plugin_reader_host`] for render/poll paths.
    pub fn try_plugin_reader_host(&self) -> Option<PluginReaderHost> {
        self.plugin_host
            .try_lock()
            .ok()
            .map(|_| self.plugin_reader_host.clone())
    }

    /// Clears the readable PDF selection before a pointer drag, without notifying subscribers
    /// until the user releases the pointer or cancels the gesture.
    pub fn begin_plugin_pdf_selection(&self, reader_id: &str) {
        self.plugin_reader_host.begin_pdf_selection(reader_id);
    }

    /// Publishes a completed PDF selection, or explicitly clears one, for the exact reader tab.
    pub fn set_plugin_pdf_selection(&self, reader_id: &str, selection: Option<Value>) {
        if selection.is_some() {
            self.sync_plugin_reader_state();
        }
        if self
            .plugin_reader_host
            .set_pdf_selection(reader_id, selection.clone())
        {
            self.notify_plugin_pdf_selection(reader_id, selection);
        }
    }

    /// Pushes the current open reader tabs into [`PluginReaderHost`] so `reader.list-readers`,
    /// `reader.selected-reader`, and `reader.get-state` answer with live data.
    pub fn sync_plugin_reader_state(&self) {
        let reader_host = &self.plugin_reader_host;
        let lib_id = u32::try_from(self.library_id).unwrap_or(1);
        let read_only = self.is_active_library_readonly();
        let split_orient = self.tab_split.as_ref().map(|s| match s.orientation {
            crate::types::SplitTabOrientation::Vertical => "vertical".to_owned(),
            crate::types::SplitTabOrientation::Horizontal => "horizontal".to_owned(),
        });
        let snapshots: Vec<ReaderSnapshot> = self
            .reader_tabs
            .iter()
            .map(|tab| {
                let kind = reader_subtype(&tab.content_type).unwrap_or("pdf");
                let selected = matches!(&self.active_tab, ActiveTab::Reader(id) if id == &tab.id);
                let parent_item = (!tab.item_key.is_empty() && tab.item_key != tab.id)
                    .then(|| tab.item_key.clone());
                let mut snap = ReaderSnapshot::basic(
                    tab.id.clone(),
                    kind,
                    tab.id.clone(),
                    lib_id,
                    parent_item,
                    tab.title.clone(),
                    read_only,
                    selected,
                );
                if let Some(label) = self.open_reader_page_label_for_tab(&tab.id, &tab.item_key) {
                    snap.page_label = Some(label);
                }
                snap.split = split_orient.clone();
                snap
            })
            .collect();
        for reader_id in reader_host.sync_readers(snapshots) {
            self.notify_plugin_pdf_selection(&reader_id, None);
        }
    }

    /// Applies app-level plugin reader actions (`Open`, `Close`, `Focus`) and returns view-level
    /// actions (`Navigate`, `SetTool`, `Find`, etc.) for the active reader view to consume.
    pub fn apply_plugin_reader_actions(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Vec<ReaderControlAction> {
        let Some(reader_host) = self.try_plugin_reader_host() else {
            return Vec::new();
        };
        let mut remaining = Vec::new();
        for action in reader_host.drain_actions() {
            match action {
                ReaderControlAction::Open {
                    attachment_key: Some(att_key),
                    title,
                    ..
                } => {
                    let display_title = title.unwrap_or_else(|| att_key.clone());
                    let parent_key = self
                        .db
                        .query_rows(
                            "SELECT parent_key FROM items WHERE key = ?",
                            &[zn_base::traits::SqlValue::Text(att_key.clone())],
                        )
                        .ok()
                        .and_then(|rows| {
                            rows.first()
                                .and_then(|r| r.get_str("parent_key"))
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        })
                        .unwrap_or_else(|| att_key.clone());
                    self.open_attachment_tab(&att_key, &display_title, &parent_key, cx);
                }
                ReaderControlAction::Close { reader_id, .. } => {
                    self.close_reader_tab(&reader_id, cx);
                }
                ReaderControlAction::Focus { reader_id, .. } => {
                    if let Some(tab) = self
                        .reader_tabs
                        .iter()
                        .find(|t| t.id == reader_id)
                        .cloned()
                    {
                        self.open_attachment_tab(&tab.id, &tab.title, &tab.item_key, cx);
                    }
                }
                other => remaining.push(other),
            }
        }
        remaining
    }

    fn run_plugin_ui_actions(
        &mut self,
        host: &PluginUiHost,
        cx: &mut Context<Self>,
    ) -> Vec<UiAction> {
        self.sync_held_plugin_toasts(cx);
        let mut views = Vec::new();
        let mut redraw = false;
        for action in host.drain_actions() {
            match action {
                UiAction::ShowToast {
                    instance, toast, ..
                }
                | UiAction::UpdateToast {
                    instance, toast, ..
                } => {
                    self.apply_plugin_toast(instance, &toast, cx);
                }
                UiAction::CloseToast { instance, .. } => {
                    let id = plugin_toast_state_id(instance);
                    if let Some(held) = &mut self.held_plugin_toasts {
                        held.retain(|(toast, _)| toast.id != id);
                    }
                    self.dismiss_toast(id, cx);
                }
                UiAction::OpenDialog {
                    plugin_id,
                    instance,
                    dialog,
                } => {
                    let theme = host.theme_info_json();
                    let context = dialog.view_context(
                        theme["mode"].as_str().unwrap_or("light"),
                        theme["locale"].as_str().unwrap_or("en-US"),
                    );
                    let mount = vec![("ui-events", "mount", vec![json!(instance), context])];
                    PluginHostRuntime::queue_calls(
                        &self.plugin_host,
                        &plugin_id,
                        Some(instance),
                        mount,
                    );
                    redraw = true;
                }
                UiAction::CloseDialog {
                    instance, button, ..
                } => {
                    if let Some(delivery) = host.dialog_closed(instance, button.as_deref()) {
                        self.deliver_plugin_ui(delivery);
                    }
                    redraw = true;
                }
                UiAction::UpdateDialog { .. }
                | UiAction::Alert { .. }
                | UiAction::Confirm { .. }
                | UiAction::Prompt { .. }
                | UiAction::PopupMenu { .. }
                | UiAction::CancelRequest { .. } => redraw = true,
                other => views.push(other),
            }
        }
        if redraw {
            cx.notify();
        }
        views
    }

    /// Runs the `ui-events` calls of a delivery, off the UI thread and in order for that plugin.
    pub fn deliver_plugin_ui(&self, delivery: UiDelivery) {
        let mut calls: Vec<(&'static str, &'static str, Vec<Value>)> = (0..delivery.events.len())
            .filter_map(|index| delivery.call_args(index))
            .map(|args| ("ui-events", "on-event", args))
            .collect();
        if delivery.unmount {
            calls.push(("ui-events", "unmount", vec![json!(delivery.instance)]));
        }
        PluginHostRuntime::queue_calls(
            &self.plugin_host,
            &delivery.plugin_id,
            Some(delivery.instance),
            calls,
        );
    }

    /// The plugin entries of the item right-click menu, for the items `keys`.
    pub fn plugin_item_menu_items(&self, keys: &[String]) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::LibraryItem],
            self.sidebar_tree_rows(),
            keys.to_vec(),
            None,
            None,
        )
    }

    /// The entries plugins put in the menubar (Zinc's Tools menu); those for another menu are named after it.
    pub fn plugin_tools_menu_items(&self) -> Vec<PopupMenuItem> {
        let (rows, items) = match &self.active_tab {
            ActiveTab::Reader(id) => (
                Vec::new(),
                self.reader_tabs
                    .iter()
                    .filter(|t| &t.id == id)
                    .map(|t| t.item_key.clone())
                    .collect(),
            ),
            _ => (self.sidebar_tree_rows(), self.selected_keys.clone()),
        };
        self.plugin_menu_items(
            &[
                MenuTarget::MenubarTools,
                MenuTarget::MenubarFile,
                MenuTarget::MenubarEdit,
                MenuTarget::MenubarView,
                MenuTarget::MenubarGo,
                MenuTarget::MenubarHelp,
            ],
            rows,
            items,
            None,
            None,
        )
    }

    /// The plugin entries of a collection tree row's right-click menu.
    pub fn plugin_collection_menu_items(
        &self,
        library_id: i64,
        view: &LibraryView,
    ) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::LibraryCollection],
            tree_row(library_id, view).into_iter().collect(),
            Vec::new(),
            None,
            None,
        )
    }

    /// The plugin entries of the toolbar "+" Add menu (`library-add`).
    pub fn plugin_add_menu_items(&self) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::LibraryAdd],
            self.sidebar_tree_rows(),
            self.selected_keys.clone(),
            None,
            None,
        )
    }

    /// The plugin entries of the "Add Attachment" menu (`library-add-attachment`).
    pub fn plugin_add_attachment_menu_items(&self, keys: &[String]) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::LibraryAddAttachment],
            self.sidebar_tree_rows(),
            keys.to_vec(),
            None,
            None,
        )
    }

    /// The plugin entries of the "Add Note" menu (`library-add-note`).
    pub fn plugin_add_note_menu_items(&self, keys: &[String]) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::LibraryAddNote],
            self.sidebar_tree_rows(),
            keys.to_vec(),
            None,
            None,
        )
    }

    /// The plugin entries of a tab right-click menu (`tab`).
    pub fn plugin_tab_menu_items(&self, tab: &ActiveTab) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::Tab],
            self.sidebar_tree_rows(),
            self.items_of_tab(tab),
            Some(self.tab_ref_for(tab)),
            None,
        )
    }

    /// The document of a reader or note tab, else what is selected in the list.
    fn items_of_tab(&self, tab: &ActiveTab) -> Vec<String> {
        match tab {
            ActiveTab::Reader(id) => self
                .reader_tabs
                .iter()
                .filter(|t| &t.id == id)
                .map(|t| t.item_key.clone())
                .collect(),
            ActiveTab::Note(id) => vec![id.clone()],
            _ => self.selected_keys.clone(),
        }
    }

    /// The plugin entries of an item pane Info row right-click menu (`item-info-row`).
    pub fn plugin_info_row_menu_items(&self, item_key: &str, field: &str) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::ItemInfoRow],
            self.sidebar_tree_rows(),
            vec![item_key.to_owned()],
            None,
            Some(field),
        )
    }

    /// The plugin entries of the Notes pane "Add Item Note" menu (`notes-add-item-note`).
    pub fn plugin_notes_add_item_note_menu_items(&self, item_key: &str) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::NotesAddItemNote],
            self.sidebar_tree_rows(),
            vec![item_key.to_owned()],
            None,
            None,
        )
    }

    /// The plugin entries of the Notes pane "Add Standalone Note" menu (`notes-add-standalone-note`).
    pub fn plugin_notes_add_standalone_note_menu_items(&self) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[MenuTarget::NotesAddStandaloneNote],
            self.sidebar_tree_rows(),
            self.selected_keys.clone(),
            None,
            None,
        )
    }

    /// The plugin entries of the item pane side-nav "Locate" menu (`sidenav-locate`).
    pub fn plugin_sidenav_locate_menu_items(&self, item_key: Option<&str>) -> Vec<PopupMenuItem> {
        let items = item_key
            .map(|k| vec![k.to_owned()])
            .unwrap_or_else(|| self.selected_keys.clone());
        self.plugin_menu_items(
            &[MenuTarget::SidenavLocate],
            self.sidebar_tree_rows(),
            items,
            None,
            None,
        )
    }

    /// Generic plugin menu items query for any [`MenuTarget`].
    pub fn plugin_menu_items_for_target(
        &self,
        target: MenuTarget,
        field: Option<&str>,
    ) -> Vec<PopupMenuItem> {
        self.plugin_menu_items(
            &[target],
            self.sidebar_tree_rows(),
            self.selected_keys.clone(),
            None,
            field,
        )
    }

    /// A plugin menu entry was clicked: `extend-handlers.on-menu-command`, off the UI thread, where the plugin
    /// may open dialogs and ask questions. `context` is what the menu was opened on.
    pub fn run_plugin_menu_command(
        &self,
        plugin_id: &str,
        menu_id: &str,
        entry_id: &str,
        checked: Option<bool>,
        context: Value,
    ) {
        let args = vec![json!(menu_id), json!(entry_id), json!(checked), context];
        PluginHostRuntime::queue_calls(
            &self.plugin_host,
            plugin_id,
            None,
            vec![("extend-handlers", "on-menu-command", args)],
        );
    }

    /// Lists the commands that plugins registered (`extend.register-shortcut`) under Settings > Shortcuts.
    pub(super) fn poll_plugin_shortcuts(&mut self, cx: &mut Context<Self>) {
        let mut commands: Vec<_> = {
            let registry = self.plugin_extend_registry();
            let registry = registry.lock();
            let shortcuts = registry.shortcuts().list().iter();
            shortcuts.map(|s| plugin_command(&s.plugin, &s.id, &shortcut_label(&s.reg, &s.id), s.reg["defaultAccelerator"].as_str())).collect()
        };
        // Of two plugins that ask for the same keys, always the same one gets them.
        commands.sort_by_key(|command| command.id);
        if self.shortcuts.set_plugin_commands(commands) {
            self.shortcuts_revision = self.shortcuts_revision.wrapping_add(1);
            cx.notify();
        }
    }

    /// Runs `command` when it is one of a plugin and applies here: `extend-handlers.on-shortcut`.
    pub(super) fn run_plugin_shortcut(&self, command: &str) -> bool {
        let Some((plugin, args)) = self.plugin_shortcut_call(command) else {
            return false;
        };
        PluginHostRuntime::queue_calls(
            &self.plugin_host,
            &plugin,
            None,
            vec![("extend-handlers", "on-shortcut", args)],
        );
        true
    }

    /// The plugin, and what it is told, when `command` is pressed now. `None` when the command does not apply here, or
    /// while plugin code holds the runtime.
    pub fn plugin_shortcut_call(&self, command: &str) -> Option<(String, Vec<Value>)> {
        let (plugin, id) = plugin_command_parts(command)?;
        let (tab, rows) = (self.plugin_tab_ref(), self.sidebar_tree_rows());
        let items = self.items_of_tab(&self.active_tab);
        let runtime = self.plugin_host.try_lock().ok()?;
        let registry = runtime.extend_registry();
        let registry = registry.lock();
        let shortcut = &registry.shortcuts().lookup(plugin, id)?.reg;
        let scope = shortcut["scope"].as_str().unwrap_or("global");
        let enabled: Option<Condition> = serde_json::from_value(shortcut["enabledWhen"].clone()).ok()?;
        let conditions = self.menu_conditions(&tab, &rows, &items);
        if !(scope == "global" || scope == tab.kind) || !condition_holds(&enabled, &conditions) {
            return None;
        }
        let library = u32::try_from(self.library_id).ok();
        let readable = runtime.require_permission(plugin, "library.read").is_ok();
        let context = menu_context(&tab, library, &rows, &items, conditions.editable, readable, None);
        Some((plugin.to_owned(), vec![json!(id), context]))
    }

    fn menu_conditions(&self, tab: &TabRef, rows: &[TreeRow], items: &[String]) -> CondCtx {
        let selected: HashSet<&str> = items.iter().map(String::as_str).collect();
        CondCtx {
            tab: tab.clone(),
            item_count: u32::try_from(items.len()).unwrap_or(u32::MAX),
            item_types: self
                .items
                .iter()
                .filter(|i| selected.contains(i.key.as_str()))
                .map(|i| i.item_type.clone())
                .collect(),
            row_kinds: rows.iter().map(|r| r.kind).collect(),
            editable: !self.is_active_library_readonly(),
        }
    }

    fn sidebar_tree_rows(&self) -> Vec<TreeRow> {
        if self.selected_views.is_empty() {
            tree_row(self.library_id, &self.view).into_iter().collect()
        } else {
            self.selected_views
                .iter()
                .filter_map(|(library, view)| tree_row(*library, view))
                .collect()
        }
    }

    fn plugin_tab_ref(&self) -> TabRef {
        self.tab_ref_for(&self.active_tab)
    }

    fn tab_ref_for(&self, active_tab: &ActiveTab) -> TabRef {
        let (id, kind, subtype) = match active_tab {
            ActiveTab::Reader(id) => {
                let subtype = self
                    .reader_tabs
                    .iter()
                    .find(|t| &t.id == id)
                    .and_then(|t| reader_subtype(&t.content_type));
                (id.as_str(), "reader", subtype)
            }
            ActiveTab::Note(id) => (id.as_str(), "note", None),
            ActiveTab::Settings => ("settings", "settings", None),
            ActiveTab::Library | ActiveTab::NewTab(_) | ActiveTab::Chat(_) => ("library", "library", None),
        };
        TabRef {
            id: id.to_owned(),
            kind: kind.to_owned(),
            subtype: subtype.map(str::to_owned),
        }
    }

    /// The registered entries of `targets` that are shown for this selection. Runs any
    /// `on-menu-showing` hooks off the runtime lock (bounded to 120 ms total per `extend.wit`)
    /// before resolving. Empty while plugin code holds the runtime: opening a menu never waits.
    fn plugin_menu_items(
        &self,
        targets: &[MenuTarget],
        rows: Vec<TreeRow>,
        items: Vec<String>,
        tab_override: Option<TabRef>,
        field: Option<&str>,
    ) -> Vec<PopupMenuItem> {
        let tab = tab_override.unwrap_or_else(|| self.plugin_tab_ref());
        let editable = !self.is_active_library_readonly();
        let library = u32::try_from(self.library_id).ok();

        // Snapshot `library.read` permission for plugins with `showing` hooks before releasing the
        // runtime lock, so `refresh_menu_showing_off_lock` never re-enters the lock.
        let showing_readability: HashMap<String, bool> = {
            let Ok(runtime) = self.plugin_host.try_lock() else {
                return Vec::new();
            };
            let registry = runtime.extend_registry();
            let reg = registry.lock();
            let mut map = HashMap::new();
            for &target in targets {
                for (plugin_id, _) in reg.showing_menus(target) {
                    map.entry(plugin_id.clone()).or_insert_with(|| {
                        runtime
                            .require_permission(&plugin_id, "library.read")
                            .is_ok()
                    });
                }
            }
            map
        };
        if !showing_readability.is_empty() {
            PluginHostRuntime::refresh_menu_showing_off_lock(
                &self.plugin_host,
                targets,
                |plugin_id| {
                    let readable = showing_readability.get(plugin_id).copied().unwrap_or(false);
                    menu_context(&tab, library, &rows, &items, editable, readable, field)
                },
                MENU_SHOWING_WAIT_MS,
            );
        }

        let Ok(runtime) = self.plugin_host.try_lock() else {
            return Vec::new();
        };
        let registry = runtime.extend_registry();
        let registry = registry.lock();
        let conditions = self.menu_conditions(&tab, &rows, &items);
        let mut out = Vec::new();
        for &target in targets {
            let menu = match target {
                MenuTarget::MenubarFile => Some("File"),
                MenuTarget::MenubarEdit => Some("Edit"),
                MenuTarget::MenubarView => Some("View"),
                MenuTarget::MenubarGo => Some("Go"),
                MenuTarget::MenubarHelp => Some("Help"),
                _ => None,
            };
            for entry in registry.resolve_target(target, &conditions) {
                let readable = runtime
                    .require_permission(&entry.plugin, "library.read")
                    .is_ok();
                let context = menu_context(
                    &tab,
                    library,
                    &rows,
                    &items,
                    conditions.editable,
                    readable,
                    field,
                );
                let mut item = popup_entry(&entry, &context);
                if let (Some(menu), PopupMenuItem::Action { label, .. }) = (menu, &mut item) {
                    *label = format!("{menu}: {label}");
                }
                out.push(item);
            }
        }
        out
    }

    /// Escape: cancels the plugin question on screen, or closes the newest plugin dialog when it allows
    /// that. `true` when a plugin had something on screen, so nothing under it should react.
    pub fn dismiss_plugin_ui(&mut self, cx: &mut Context<Self>) -> bool {
        // Nobody can want to close what does not show.
        if self.holds_plugin_ui() {
            return false;
        }
        let Some(host) = self.try_plugin_ui_host() else {
            return false;
        };
        let Some(surface) = host.surface_since(0) else {
            return false;
        };
        if let Some(request) = surface.request.as_ref().and_then(UiAction::request_id) {
            host.answer(request, UiAnswer::Cancelled);
        } else if let Some(dialog) = surface.dialogs.last() {
            if dialog.dismiss_on_escape {
                if let Some(delivery) = host.dialog_closed(dialog.instance, None) {
                    self.deliver_plugin_ui(delivery);
                }
            }
        } else {
            return false;
        }
        cx.notify();
        true
    }

    fn apply_plugin_toast(
        &mut self,
        instance: u64,
        toast: &zn_wasm_runtime::host_ui::ToastRequest,
        cx: &mut Context<Self>,
    ) {
        let id = plugin_toast_state_id(instance);
        let title = toast.display_title();
        let description = toast.display_description();
        let kind = match toast.kind() {
            "error" => ToastKind::Error,
            "success" => ToastKind::Success,
            _ => ToastKind::Info,
        };

        let secs = toast
            .duration_ms
            .map(|ms| u64::from(ms).div_ceil(1000))
            .or_else(|| kind.auto_hide_secs());
        if let Some(held) = &mut self.held_plugin_toasts {
            held.retain(|(toast, _)| toast.id != id);
            if held.len() < HELD_TOASTS_MAX {
                held.push((ToastMessage::new(id, title, description, kind), secs));
            } else {
                self.plugin_toast_expired(id);
            }
            return;
        }

        if let Some(existing) = self.toasts.iter_mut().find(|t| t.id == id) {
            existing.title = title;
            existing.description = description;
            existing.kind = kind;
            self.mirror_notification(id);
        } else {
            self.push_toast(id, title, description, kind);
        }

        if let Some(secs) = secs {
            self.schedule_toast_hide(id, secs, cx);
        }
        cx.notify();
    }
    pub(super) fn plugin_toast_dismissed(&self, id: u64, _cx: &mut Context<Self>) {
        let Some(instance) = plugin_toast_instance(id) else {
            return;
        };
        let Some(host) = self.plugin_ui_host() else {
            return;
        };
        if let Some(delivery) = host.toast_dismissed(instance) {
            self.deliver_plugin_ui(delivery);
        }
    }

    pub(super) fn plugin_toast_expired(&self, id: u64) {
        let Some(instance) = plugin_toast_instance(id) else {
            return;
        };
        if let Some(host) = self.plugin_ui_host() {
            host.toast_expired(instance);
        }
    }

}

fn tree_row(library_id: i64, view: &LibraryView) -> Option<TreeRow> {
    let (kind, key) = match view {
        LibraryView::MyLibrary if library_id == USER_LIBRARY => (RowKind::Library, None),
        LibraryView::MyLibrary => (RowKind::GroupLibrary, None),
        LibraryView::Unfiled => (RowKind::Unfiled, None),
        LibraryView::Publications => (RowKind::Publications, None),
        LibraryView::Trash => (RowKind::Trash, None),
        LibraryView::Duplicates => (RowKind::Duplicates, None),
        LibraryView::Collection(key) => (RowKind::Collection, Some(key.clone())),
        LibraryView::SavedSearch(key) => (RowKind::SavedSearch, Some(key.clone())),
    };
    Some(TreeRow {
        kind,
        library: u32::try_from(library_id).ok()?,
        key,
    })
}

/// The `extend.tab-ref` subtype of a reader tab showing `content_type`.
fn reader_subtype(content_type: &str) -> Option<&'static str> {
    match content_type {
        "application/pdf" | "application/x-pdf" => Some("pdf"),
        "application/epub+zip" | "application/epub" => Some("epub"),
        "text/html" | "application/xhtml+xml" | "multipart/related" => Some("snapshot"),
        _ => None,
    }
}

/// The name of a `shortcut-registration`, on one line.
fn shortcut_label(shortcut: &Value, id: &str) -> String {
    let label = LocalizedString::deserialize(&shortcut["label"]).map(|l| l.text()).unwrap_or_default();
    let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if label.is_empty() { id.to_owned() } else { label }
}

/// The `extend.context` record a menu handler receives. Without `library.read` (`readable` false) the
/// selection is not told.
fn menu_context(
    tab: &TabRef,
    library: Option<u32>,
    rows: &[TreeRow],
    items: &[String],
    editable: bool,
    readable: bool,
    field: Option<&str>,
) -> Value {
    let (rows, items) = if readable {
        (rows, items)
    } else {
        (&[][..], &[][..])
    };
    json!({
        "window": 1,
        "tab": tab,
        "library": library,
        "rows": rows,
        "items": &items[..items.len().min(MENU_CONTEXT_ITEMS_MAX)],
        "itemCount": items.len(),
        "itemsTruncated": items.len() > MENU_CONTEXT_ITEMS_MAX,
        "editable": editable,
        "field": field,
    })
}

fn popup_entry(entry: &ResolvedEntry, context: &Value) -> PopupMenuItem {
    let action = match entry.kind {
        EntryKind::Separator => return PopupMenuItem::Separator,
        EntryKind::Submenu => MenuAction::Extra(ExtraAction::Enter(
            entry
                .children
                .iter()
                .map(|child| popup_entry(child, context))
                .collect(),
        )),
        EntryKind::Item => MenuAction::PluginMenuCommand {
            plugin_id: entry.plugin.clone(),
            menu_id: entry.menu_id.clone(),
            entry_id: entry.id.clone(),
            checked: entry.checked.map(|on| !on),
            context: context.clone(),
        },
    };
    PopupMenuItem::Action {
        label: entry.label.clone(),
        icon: Some(entry.icon.clone().unwrap_or_else(|| "puzzle".to_owned())),
        shortcut: None,
        checked: entry.checked == Some(true),
        danger: false,
        disabled: entry.disabled,
        action,
    }
}

fn plugin_toast_state_id(instance: u64) -> u64 {
    PLUGIN_TOAST_ID_BIT | instance
}

fn plugin_toast_instance(id: u64) -> Option<u64> {
    (id & PLUGIN_TOAST_ID_BIT != 0).then_some(id & !PLUGIN_TOAST_ID_BIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_context_tells_only_readers_the_selection_and_cuts_a_long_one() {
        let tab = TabRef {
            id: "library".to_owned(),
            kind: "library".to_owned(),
            subtype: None,
        };
        let keys: Vec<String> = (0..=MENU_CONTEXT_ITEMS_MAX).map(|i| format!("K{i}")).collect();

        let read = menu_context(&tab, Some(1), &[], &keys, true, true, Some("DOI"));
        assert_eq!(read["itemCount"], keys.len());
        assert_eq!(read["itemsTruncated"], true);
        assert_eq!(read["items"].as_array().map(Vec::len), Some(MENU_CONTEXT_ITEMS_MAX));
        assert_eq!(read["field"], "DOI");

        let unread = menu_context(&tab, Some(1), &[], &keys, true, false, None);
        assert_eq!(unread["items"], json!([]));
        assert_eq!(unread["itemCount"], 0);
        assert_eq!(unread["field"], Value::Null);
    }
}

/// Test helper that exercises the same WIT dispatch function as a live plugin.
#[doc(hidden)]
pub fn dispatch_test_ui_import(
    host: &PluginUiHost,
    plugin_id: &str,
    func: &str,
    args: &[serde_json::Value],
) -> Result<Option<serde_json::Value>, zn_wasm_runtime::ComponentImportError> {
    dispatch_ui_import(host, plugin_id, func, args, &|_| true)
}
