//! AppState bridge for plugin UI host actions.
//!
//! The GPUI surface calls [`AppState::take_plugin_ui_actions`] on the UI thread. Toast effects are
//! applied to Zinc's existing toast state here; dialogs, popups and mounted views remain in the
//! returned queue for their owning GPUI surface.

use gpui::{AppContext, Context};
use zn_wasm_runtime::{dispatch_ui_import, PluginUiHost, UiAction};

use crate::backend::AppState;
use crate::types::ToastKind;

const PLUGIN_TOAST_ID_BIT: u64 = 1 << 63;

impl AppState {
    /// Returns the same UI-import host used by live plugin components.
    pub fn plugin_ui_host(&self) -> Option<PluginUiHost> {
        self.plugin_host
            .lock()
            .ok()
            .map(|host| host.plugin_ui_host())
    }

    /// Drains plugin UI actions and applies toast effects to the visible notification state.
    /// Other actions go back to the GPUI surface for dialog, menu and mounted-view handling.
    pub fn take_plugin_ui_actions(&mut self, cx: &mut Context<Self>) -> Vec<UiAction> {
        let actions = self
            .plugin_host
            .lock()
            .ok()
            .map(|host| host.plugin_ui_host().drain_actions())
            .unwrap_or_default();
        let mut pending = Vec::with_capacity(actions.len());

        for action in actions {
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
                other => pending.push(other),
            }
        }
        pending
    }

    /// Applies queued toast actions while leaving every other UI action for its owning surface.
    pub fn apply_plugin_toast_actions(&mut self, cx: &mut Context<Self>) {
        let actions = self
            .plugin_host
            .lock()
            .ok()
            .map(|host| host.plugin_ui_host().drain_toast_actions())
            .unwrap_or_default();
        for action in actions {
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
                _ => {}
            }
        }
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
        } else {
            self.next_toast_hide_token = self.next_toast_hide_token.wrapping_add(1);
            if let Some(existing) = self.toasts.iter_mut().find(|t| t.id == id) {
                existing.hide_token = self.next_toast_hide_token;
            }
        }
        cx.notify();
    }
    pub(super) fn plugin_toast_dismissed(&self, id: u64, cx: &mut Context<Self>) {
        let Some(instance) = plugin_toast_instance(id) else {
            return;
        };
        let Some(delivery) = self
            .plugin_ui_host()
            .and_then(|host| host.toast_dismissed(instance))
        else {
            return;
        };
        self.dispatch_plugin_ui_delivery(delivery, cx);
    }

    pub(super) fn plugin_toast_expired(&self, id: u64) {
        let Some(instance) = plugin_toast_instance(id) else {
            return;
        };
        if let Some(host) = self.plugin_ui_host() {
            host.toast_expired(instance);
        }
    }

    fn dispatch_plugin_ui_delivery(
        &self,
        delivery: zn_wasm_runtime::UiDelivery,
        cx: &mut Context<Self>,
    ) {
        let plugin_host = self.plugin_host.clone();
        cx.background_executor()
            .spawn(async move {
                let Ok(mut host) = plugin_host.lock() else {
                    return;
                };
                for index in 0..delivery.events.len() {
                    if let Some(args) = delivery.call_args(index) {
                        let _ = host.call_component_export(
                            &delivery.plugin_id,
                            "ui-events",
                            "on-event",
                            &args,
                        );
                    }
                }
                if delivery.unmount {
                    let args = [serde_json::json!(delivery.instance)];
                    let _ = host.call_component_export(
                        &delivery.plugin_id,
                        "ui-events",
                        "unmount",
                        &args,
                    );
                }
            })
            .detach();
    }

}

fn plugin_toast_state_id(instance: u64) -> u64 {
    PLUGIN_TOAST_ID_BIT | instance
}

fn plugin_toast_instance(id: u64) -> Option<u64> {
    (id & PLUGIN_TOAST_ID_BIT != 0).then_some(id & !PLUGIN_TOAST_ID_BIT)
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
