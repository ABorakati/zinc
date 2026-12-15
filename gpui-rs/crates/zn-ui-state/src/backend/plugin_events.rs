//! Plugin events and lifecycle from the app's side: the timer pump on GPUI's executor, the
//! main-window hooks, `app-shutdown`, and the toast that says a plugin was turned off.
//!
//! The plugin host runs events under the UI thread's lock, so the app calls it from small
//! methods only: one pump step per wake, one hook per call. A trapping plugin comes back as a
//! failed report, its record is disabled, and the app shows a toast; the other plugins keep
//! their timers and subscriptions.
//!
//! Wiring: [`AppState::wire_plugin_lifecycle`] is called once the main window exists. Tests
//! pump by hand with [`AppState::pump_plugin_events`] so no test waits on wall-clock time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Context, WeakEntity};
use serde_json::Value;
use zn_wasm_runtime::{
    EventOutcome, LifecycleReason, PluginEvent, PluginEventBus, PluginEventReport, PluginHook,
    monotonic_now_ms,
};

use super::*;

/// The pump waits this long when no plugin has a timer, so a new timer starts it again.
pub const PLUGIN_EVENT_PUMP_IDLE_MS: u64 = 400;
/// The pump never waits longer than this while a timer is pending.
pub const PLUGIN_EVENT_PUMP_BUSY_MS: u64 = 25;
/// Longest a plugin event pump step waits for the host lock in tests and diagnostics.
pub const PLUGIN_TIMER_DEADLINE_MS: u64 = 5_000;

fn delay_ms_until(now_ms: u64, next_due_ms: Option<u64>) -> u64 {
    match next_due_ms {
        Some(due) => due
            .saturating_sub(now_ms)
            .clamp(1, PLUGIN_EVENT_PUMP_BUSY_MS),
        None => PLUGIN_EVENT_PUMP_IDLE_MS,
    }
}

impl AppState {
    /// Wires the plugin lifecycle to the window and the app and starts the timer pump.
    /// Called once, after the main window exists.
    pub fn wire_plugin_lifecycle(&mut self, cx: &mut Context<Self>) {
        self.plugin_lifecycle_subs
            .push(cx.on_app_quit(|st: &mut AppState, cx| {
                zn_ui_theme::hot_call(|| st.plugin_app_shutdown(cx));
                async {}
            }));
        self.plugin_main_window_loaded(1, cx);
        self.spawn_plugin_event_pump(cx);
    }

    /// True once [`Self::wire_plugin_lifecycle`] ran.
    pub fn plugin_lifecycle_wired(&self) -> bool {
        !self.plugin_lifecycle_subs.is_empty()
    }

    /// The plugin host's event bus (prefs, permissions, timers, library batches).
    pub fn plugin_event_bus(&self) -> Option<Arc<Mutex<PluginEventBus>>> {
        self.plugin_host.lock().ok().map(|ph| ph.event_bus())
    }

    /// The clock the plugin timer pump uses (monotonic, milliseconds).
    pub fn plugin_clock_ms(&self) -> u64 {
        monotonic_now_ms()
    }

    /// `main-window-load` for a library window that finished loading.
    pub fn plugin_main_window_loaded(&mut self, window: u32, cx: &mut Context<Self>) {
        let reports = self
            .plugin_host
            .lock()
            .map(|mut ph| ph.call_window_hook(window, PluginHook::MainWindowLoad))
            .unwrap_or_default();
        self.apply_plugin_event_reports(reports, cx);
    }

    /// `main-window-unload` for a library window that is closing.
    pub fn plugin_main_window_unloaded(&mut self, window: u32, cx: &mut Context<Self>) {
        let reports = self
            .plugin_host
            .lock()
            .map(|mut ph| ph.call_window_hook(window, PluginHook::MainWindowUnload))
            .unwrap_or_default();
        self.apply_plugin_event_reports(reports, cx);
    }

    /// The app quits: `main-window-unload`, then `shutdown` with `app-shutdown`.
    pub fn plugin_app_shutdown(&mut self, cx: &mut Context<Self>) {
        let reports = self
            .plugin_host
            .lock()
            .map(|mut ph| ph.shutdown_plugins_for_app_quit(1))
            .unwrap_or_default();
        self.plugin_lifecycle_subs.clear();
        self.apply_plugin_event_reports(reports, cx);
    }

    /// Dispatches one event to the plugins that subscribed to it.
    pub fn dispatch_plugin_event(&mut self, event: PluginEvent, cx: &mut Context<Self>) -> usize {
        let reports = self
            .plugin_host
            .lock()
            .map(|mut ph| ph.dispatch_plugin_event(event))
            .unwrap_or_default();
        let count = reports.len();
        self.apply_plugin_event_reports(reports, cx);
        count
    }

    /// The user granted or revoked a permission in Settings > Plugins: tell every running
    /// plugin (`events.on-permission-changed`).
    pub fn notify_plugin_permission_changed(
        &mut self,
        permission: &str,
        granted: bool,
        cx: &mut Context<Self>,
    ) -> usize {
        self.dispatch_plugin_event(
            PluginEvent::PermissionChanged {
                permission: permission.to_owned(),
                granted,
            },
            cx,
        )
    }

    /// The UI language changed (`events.on-locale-changed`).
    pub fn notify_plugin_locale_changed(&mut self, locale: &str, cx: &mut Context<Self>) -> usize {
        self.dispatch_plugin_event(
            PluginEvent::LocaleChanged {
                locale: locale.to_owned(),
            },
            cx,
        )
    }

    /// A library change batch: for one `notifier.subscribe` subscription, or for every
    /// subscription that accepts it when `subscription` is none.
    pub fn notify_plugin_library_batch(
        &mut self,
        subscription: Option<u32>,
        batch: Value,
        cx: &mut Context<Self>,
    ) -> usize {
        self.dispatch_plugin_event(
            PluginEvent::LibraryBatch {
                subscription,
                batch,
            },
            cx,
        )
    }

    /// A reader event, already shaped as the WIT `reader-event` variant
    /// (`events.on-reader-event`); the reader owns that record.
    pub fn notify_plugin_reader_event(
        &mut self,
        kind: &str,
        event: Value,
        cx: &mut Context<Self>,
    ) -> usize {
        self.dispatch_plugin_event(
            PluginEvent::ReaderEvent {
                kind: kind.to_owned(),
                event,
            },
            cx,
        )
    }

    /// Fires the plugin timers due at `now_ms` and the events their imports queued.
    pub fn pump_plugin_events(&mut self, now_ms: u64, cx: &mut Context<Self>) -> usize {
        let reports = self
            .plugin_host
            .lock()
            .map(|mut ph| {
                let mut reports = ph.tick_plugin_timers(now_ms);
                reports.extend(ph.drain_queued_plugin_events());
                reports
            })
            .unwrap_or_default();
        let count = reports.len();
        self.apply_plugin_event_reports(reports, cx);
        count
    }

    /// How long the pump waits before its next step: the next timer when one is pending
    /// (at most [`PLUGIN_EVENT_PUMP_BUSY_MS`]), else [`PLUGIN_EVENT_PUMP_IDLE_MS`].
    pub fn plugin_event_pump_delay_ms(&self) -> u64 {
        let now = self.plugin_clock_ms();
        let next = self
            .plugin_host
            .lock()
            .ok()
            .and_then(|ph| ph.next_plugin_timer_due_ms());
        delay_ms_until(now, next)
    }

    /// Handles the reports of event and lifecycle calls: a failed plugin is already disabled
    /// by the host, so the app shows one toast per failure and refreshes the plugin list.
    pub fn apply_plugin_event_reports(
        &mut self,
        reports: Vec<PluginEventReport>,
        cx: &mut Context<Self>,
    ) {
        let failures: Vec<(String, String)> = reports
            .iter()
            .filter_map(|report| match &report.outcome {
                EventOutcome::Failed(reason) => Some((report.plugin.clone(), reason.clone())),
                _ => None,
            })
            .collect();
        if failures.is_empty() {
            return;
        }
        self.sync_plugins_ui();
        for (plugin_id, reason) in failures {
            let name = self
                .plugins
                .plugins
                .iter()
                .find(|p| p.id == plugin_id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| plugin_id.clone());
            self.toast(
                format!("Turned off the \"{name}\" plugin"),
                Some(reason),
                ToastKind::Error,
                cx,
            );
        }
        cx.notify();
    }

    /// Starts the pump on GPUI's background executor. It runs timer ticks and queued plugin
    /// events strictly off the UI thread (only locking `plugin_host` on the background executor)
    /// and delivers any resulting failure reports back to the UI thread.
    fn spawn_plugin_event_pump(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        {
            // The browser edition has no plugin host, so nothing would ever pump.
            let _ = cx;
        }
        #[cfg(not(target_arch = "wasm32"))]
        cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut next_due_ms: Option<u64> = None;
                let mut first_pass = true;
                loop {
                    let Ok((host, wired)) = this.update(cx, |st, _| {
                        (Arc::clone(&st.plugin_host), st.plugin_lifecycle_wired())
                    }) else {
                        break;
                    };
                    if !wired {
                        break;
                    }

                    if first_pass {
                        first_pass = false;
                        let host_for_delay = Arc::clone(&host);
                        next_due_ms = cx
                            .background_executor()
                            .spawn(async move {
                                host_for_delay
                                    .lock()
                                    .ok()
                                    .and_then(|ph| ph.next_plugin_timer_due_ms())
                            })
                            .await;
                    }

                    let delay = delay_ms_until(monotonic_now_ms(), next_due_ms);
                    cx.background_executor()
                        .timer(Duration::from_millis(delay))
                        .await;

                    // Re-read the current `plugin_host` Arc (in case deferred background services
                    // replaced it) and stop if app quit already cleared the wiring.
                    let Ok((host, wired)) = this.update(cx, |st, _| {
                        (Arc::clone(&st.plugin_host), st.plugin_lifecycle_wired())
                    }) else {
                        break;
                    };
                    if !wired {
                        break;
                    }

                    let (reports, due_after) = cx
                        .background_executor()
                        .spawn(async move {
                            let now_ms = monotonic_now_ms();
                            let Ok(mut ph) = host.lock() else {
                                return (Vec::new(), None);
                            };
                            let mut reports = ph.tick_plugin_timers(now_ms);
                            reports.extend(ph.drain_queued_plugin_events());
                            let next_due = ph.next_plugin_timer_due_ms();
                            (reports, next_due)
                        })
                        .await;
                    next_due_ms = due_after;

                    if !reports.is_empty() {
                        let mut reports = Some(reports);
                        let Ok(keep) = this.update(cx, |st, cx| {
                            zn_ui_theme::hot_call(|| {
                                if let Some(reports) = reports.take() {
                                    st.apply_plugin_event_reports(reports, cx);
                                }
                                st.plugin_lifecycle_wired()
                            })
                        }) else {
                            break;
                        };
                        if !keep {
                            break;
                        }
                    }
                }
            },
        )
        .detach();
    }

    /// Reasons for a lifecycle situation the app itself starts: enables, disables, uninstalls.
    pub fn set_plugin_lifecycle_reason(&mut self, plugin_id: &str, reason: LifecycleReason) {
        if let Ok(mut ph) = self.plugin_host.lock() {
            ph.set_next_lifecycle_reason(plugin_id, reason, None);
        }
    }
}
