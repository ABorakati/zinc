//! AppState bridge for plugin UI host actions and plugin menus.
//!
//! The app calls [`AppState::apply_plugin_ui_actions`] on the UI thread. Toasts go into Zinc's toast
//! state here, dialog content is mounted, and the dialog surface (`zn-ui-chrome`) is told to redraw.
//! Every call into a plugin that follows from the user's clicks (dialog, toast and menu events) runs
//! off the UI thread, where `ui.confirm` and friends can wait for an answer.

use std::collections::HashSet;

use gpui::Context;
use serde_json::{json, Value};
use zn_db::db::libraries::USER_LIBRARY;
use zn_wasm_runtime::host_extend::{
    CondCtx, EntryKind, MenuTarget, ResolvedEntry, RowKind, TabRef, TreeRow,
};
use zn_wasm_runtime::{dispatch_ui_import, PluginHostRuntime};

pub use zn_wasm_runtime::host_ui::{
    default_ui_text, initial_value, ButtonRole, DialogButton, FormValue, InstanceId, MenuAnchor,
    MenuEntry, MenuItemKind, OpenDialogView, PluginUiHost, RequestId, Tone, UiAction, UiAnswer,
    UiDelivery, UiSurface,
};
pub use zn_wasm_runtime::WitUiEvent;

use crate::backend::menus_extra::ExtraAction;
use crate::backend::AppState;
use crate::types::{ActiveTab, LibraryView, MenuAction, PopupMenuItem, ToastKind};

/// Selected item keys a menu context carries (`extend.context.items`).
const MENU_CONTEXT_ITEMS_MAX: usize = 2_000;

const PLUGIN_TOAST_ID_BIT: u64 = 1 << 63;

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
    }

    fn run_plugin_ui_actions(
        &mut self,
        host: &PluginUiHost,
        cx: &mut Context<Self>,
    ) -> Vec<UiAction> {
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
                    self.dismiss_toast(plugin_toast_state_id(instance), cx);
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
        let (id, kind, subtype) = match &self.active_tab {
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
            ActiveTab::Library | ActiveTab::NewTab(_) => ("library", "library", None),
        };
        TabRef {
            id: id.to_owned(),
            kind: kind.to_owned(),
            subtype: subtype.map(str::to_owned),
        }
    }

    /// The registered entries of `targets` that are shown for this selection. Empty while plugin code holds the
    /// runtime: opening a menu never waits for a plugin.
    fn plugin_menu_items(
        &self,
        targets: &[MenuTarget],
        rows: Vec<TreeRow>,
        items: Vec<String>,
    ) -> Vec<PopupMenuItem> {
        let Ok(runtime) = self.plugin_host.try_lock() else {
            return Vec::new();
        };
        let registry = runtime.extend_registry();
        let registry = registry.lock();
        let tab = self.plugin_tab_ref();
        let selected: HashSet<&str> = items.iter().map(String::as_str).collect();
        let conditions = CondCtx {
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
        };
        let library = u32::try_from(self.library_id).ok();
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

        if let Some(existing) = self.toasts.iter_mut().find(|t| t.id == id) {
            existing.title = title;
            existing.description = description;
            existing.kind = kind;
            self.mirror_notification(id);
        } else {
            self.push_toast(id, title, description, kind);
        }

        if let Some(duration_ms) = toast.duration_ms {
            self.schedule_toast_hide(id, u64::from(duration_ms).div_ceil(1000), cx);
        } else if let Some(secs) = kind.auto_hide_secs() {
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

/// The `extend.context` record a menu handler receives. Without `library.read` (`readable` false) the
/// selection is not told.
fn menu_context(
    tab: &TabRef,
    library: Option<u32>,
    rows: &[TreeRow],
    items: &[String],
    editable: bool,
    readable: bool,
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

        let read = menu_context(&tab, Some(1), &[], &keys, true, true);
        assert_eq!(read["itemCount"], keys.len());
        assert_eq!(read["itemsTruncated"], true);
        assert_eq!(read["items"].as_array().map(Vec::len), Some(MENU_CONTEXT_ITEMS_MAX));

        let unread = menu_context(&tab, Some(1), &[], &keys, true, false);
        assert_eq!(unread["items"], json!([]));
        assert_eq!(unread["itemCount"], 0);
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
