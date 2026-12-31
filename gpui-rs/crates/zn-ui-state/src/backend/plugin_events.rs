//! Plugin events and lifecycle from the app's side: the timer pump on GPUI's executor, the
//! main-window hooks, `app-shutdown`, and the toast that says a plugin was turned off.
//!
//! Events and window hooks run under the host's lock on another thread, in the order the app
//! sent them, so the UI thread never runs plugin code for them. A trapping plugin comes back as
//! a failed report through the pump, its record is disabled, and the app shows a toast; the
//! other plugins keep their timers and subscriptions.
//!
//! Wiring: [`AppState::wire_plugin_lifecycle`] is called once the main window exists. Tests
//! pump by hand with [`AppState::pump_plugin_events`] so no test waits on wall-clock time.

use std::future::Future as _;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Value, json};
use zn_wasm_runtime::{
    EventOutcome, LifecycleReason, PluginEvent, PluginEventBus, PluginEventReport, PluginHook,
    PluginHostRuntime, PluginUiAction, monotonic_now_ms,
};

use super::*;

/// The pump looks at its clock at least this often while a timer is pending: its own sleep does
/// not count the time the computer was suspended.
const PLUGIN_EVENT_PUMP_LONGEST_SLEEP_MS: u64 = 60_000;
/// Longest a plugin event pump step waits for the host lock in tests and diagnostics.
pub const PLUGIN_TIMER_DEADLINE_MS: u64 = 5_000;

impl AppState {
    /// Wires the plugin lifecycle to the window and the app and starts the timer pump.
    /// Called once, after the main window exists.
    pub fn wire_plugin_lifecycle(&mut self, cx: &mut Context<Self>) {
        self.plugin_lifecycle_subs
            .push(cx.on_app_quit(|st: &mut AppState, cx| {
                zn_ui_theme::hot_call(|| st.plugin_app_shutdown(cx));
                async {}
            }));
        self.plugin_main_window_loaded(1);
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
    pub fn plugin_main_window_loaded(&self, window: u32) {
        PluginHostRuntime::queue_dispatch(&self.plugin_host, move |host| {
            host.call_window_hook(window, PluginHook::MainWindowLoad)
        });
    }

    /// `main-window-unload` for a library window that is closing.
    pub fn plugin_main_window_unloaded(&self, window: u32) {
        PluginHostRuntime::queue_dispatch(&self.plugin_host, move |host| {
            host.call_window_hook(window, PluginHook::MainWindowUnload)
        });
    }

    /// The app quits: `main-window-unload`, then `shutdown` with `app-shutdown`.
    pub fn plugin_app_shutdown(&mut self, cx: &mut Context<Self>) {
        let reports = self
            .plugin_host
            .lock()
            .map(|mut ph| ph.shutdown_plugins_for_app_quit(1))
            .unwrap_or_default();
        self.plugin_lifecycle_subs.clear();
        self.plugin_pump_signal.raise();
        self.apply_plugin_event_reports(reports, cx);
    }

    /// Sends one event to the plugins that subscribed to it, after the events sent before,
    /// without holding the runtime lock during guest execution so `ui.confirm` works from events.
    pub fn dispatch_plugin_event(&self, event: PluginEvent) {
        PluginHostRuntime::queue_plugin_event(&self.plugin_host, event);
    }

    /// The user granted or revoked a permission in Settings > Plugins: tell every running
    /// plugin (`events.on-permission-changed`).
    pub fn notify_plugin_permission_changed(&self, permission: &str, granted: bool) {
        self.dispatch_plugin_event(PluginEvent::PermissionChanged {
            permission: permission.to_owned(),
            granted,
        });
    }

    /// The UI language changed (`events.on-locale-changed`).
    pub fn notify_plugin_locale_changed(&self, locale: &str) {
        self.dispatch_plugin_event(PluginEvent::LocaleChanged {
            locale: locale.to_owned(),
        });
    }

    /// A library change batch: for one `notifier.subscribe` subscription, or for every
    /// subscription that accepts it when `subscription` is none.
    pub fn notify_plugin_library_batch(&self, subscription: Option<u32>, batch: Value) {
        self.dispatch_plugin_event(PluginEvent::LibraryBatch {
            subscription,
            batch,
        });
    }

    /// A reader event, already shaped as the WIT `reader-event` variant
    /// (`reader-events.on-reader-event`); the reader owns that record. Queue it through
    /// the current event bus without taking the runtime lock or running guest code here.
    pub fn notify_plugin_reader_event(&self, kind: &str, event: Value) {
        if let Ok(mut bus) = self.plugin_reader_event_bus.lock() {
            bus.enqueue_reader_event(kind, event);
        }
    }

    /// Publishes the completed native PDF selection or its explicit clear, using the same
    /// selection record and geometry as reader.get-selection.
    pub fn notify_plugin_pdf_selection(&self, reader_id: &str, selection: Option<Value>) {
        self.notify_plugin_reader_event(
            "selection-changed",
            json!({
                "tag": "selection-changed",
                "val": { "reader": reader_id, "selection": selection },
            }),
        );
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
                zn_i18n::tf(zn_i18n::MsgId::ToastTurnedOffPlugin, &[("name", zn_i18n::Arg::Text(&name))]),
                Some(reason),
                ToastKind::Error,
                cx,
            );
        }
        cx.notify();
    }

    /// Starts the pump on GPUI's background executor. It runs timer ticks and queued plugin
    /// events strictly off the UI thread (only locking `plugin_host` on the background executor)
    /// and delivers any resulting failure reports back to the UI thread. In between it sleeps
    /// until the next timer is due or the host raises its signal.
    fn spawn_plugin_event_pump(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        {
            // The browser edition has no plugin host, so nothing would ever pump.
            let _ = cx;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let signal = Arc::clone(&self.plugin_pump_signal);
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    let seen = signal.seen();
                    // Read the current `plugin_host` Arc (deferred background services may have
                    // replaced it) and stop if app quit already cleared the wiring.
                    let Ok(Some(host)) = this.update(cx, |st, _| {
                        st.plugin_lifecycle_wired()
                            .then(|| Arc::clone(&st.plugin_host))
                    }) else {
                        break;
                    };
                    let (reports, next_due_ms) = cx
                        .background_executor()
                        .spawn(async move {
                            PluginHostRuntime::pump_events_off_lock(&host, monotonic_now_ms())
                        })
                        .await;

                    if !reports.is_empty() {
                        let mut reports = Some(reports);
                        let updated = this.update(cx, |st, cx| {
                            zn_ui_theme::hot_call(|| {
                                if let Some(reports) = reports.take() {
                                    st.apply_plugin_event_reports(reports, cx);
                                }
                            });
                            // What the plugins ask of the window is picked up there.
                            st.window_news.raise();
                            st.plugin_lifecycle_wired()
                        });
                        if !matches!(updated, Ok(true)) {
                            break;
                        }
                    } else {
                        let wired = this.update(cx, |st, _| st.plugin_lifecycle_wired());
                        if !matches!(wired, Ok(true)) {
                            break;
                        }
                    }

                    let mut due = next_due_ms.map(|due| {
                        // Two calls are never closer than a millisecond.
                        let delay = due
                            .saturating_sub(monotonic_now_ms())
                            .clamp(1, PLUGIN_EVENT_PUMP_LONGEST_SLEEP_MS);
                        cx.background_executor().timer(Duration::from_millis(delay))
                    });
                    std::future::poll_fn(|cx| {
                        let raised = signal.poll_since(seen, cx);
                        match due.as_mut().map(|timer| Pin::new(timer).poll(cx)) {
                            Some(Poll::Ready(())) => Poll::Ready(()),
                            _ => raised,
                        }
                    })
                    .await;
                }
            })
            .detach();
        }
    }

    /// Reasons for a lifecycle situation the app itself starts: enables, disables, uninstalls.
    pub fn set_plugin_lifecycle_reason(&mut self, plugin_id: &str, reason: LifecycleReason) {
        if let Ok(mut ph) = self.plugin_host.lock() {
            ph.set_next_lifecycle_reason(plugin_id, reason, None);
        }
    }

    /// Renders plugin item-pane sections off the UI thread and without holding `plugin_host`'s
    /// mutex while guest code executes (each call bounded by `UI_CALL_DEADLINE_MS`).
    pub fn refresh_plugin_sections_off_lock(&mut self, cx: &mut Context<Self>) {
        if self.plugin_sections_rendering {
            self.plugin_sections_stale = true;
            return;
        }
        self.plugin_sections_stale = false;
        if self.plugins.sections.is_empty() {
            return;
        }
        self.plugin_sections_rendering = true;
        let item_ctx = self.selected_item_plugin_context();
        let wanted: Vec<(String, String)> = self
            .plugins
            .sections
            .iter()
            .map(|s| (s.plugin_id.clone(), s.id.clone()))
            .collect();
        let host = Arc::clone(&self.plugin_host);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let bodies = cx
                .background_executor()
                .spawn(async move {
                    wanted
                        .into_iter()
                        .filter_map(|(plugin_id, id)| {
                            let tree = PluginHostRuntime::render_ui_tree_off_lock(
                                &host,
                                &plugin_id,
                                "item-pane-section",
                                item_ctx.clone(),
                            )
                            .ok()?;
                            Some((plugin_id, id, serialize_plugin_ui_tree(&tree)))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                st.plugin_sections_rendering = false;
                if st.plugin_sections_stale {
                    st.refresh_plugin_sections_off_lock(cx);
                    return;
                }
                let mut changed = false;
                for (plugin_id, id, body) in bodies {
                    if let Some(sec) = st
                        .plugins
                        .sections
                        .iter_mut()
                        .find(|s| s.plugin_id == plugin_id && s.id == id)
                        && sec.body != body
                    {
                        sec.body = body;
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Dispatches a section button or declarative plugin UI action off the UI thread and without
    /// holding `plugin_host`'s mutex, so the plugin can open `ui.confirm` / `ui.prompt` / `ui.alert`
    /// and never freezes the window.
    pub fn run_plugin_ui_action_async(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        payload: Value,
        cx: &mut Context<Self>,
    ) {
        let merged_payload = match payload {
            Value::Object(mut map) => {
                map.entry("surface".to_owned())
                    .or_insert_with(|| Value::String("item-pane-section".into()));
                if !map.contains_key("item") {
                    if let Some(ctx_val) = self.selected_item_plugin_context() {
                        map.insert("item".to_owned(), ctx_val);
                    }
                }
                Value::Object(map)
            }
            Value::Null => json!({
                "surface": "item-pane-section",
                "item": self.selected_item_plugin_context(),
            }),
            other => json!({
                "surface": "item-pane-section",
                "value": other,
                "item": self.selected_item_plugin_context(),
            }),
        };

        let ui_action = PluginUiAction {
            plugin_id: plugin_id.to_owned(),
            control_id: action_id.to_owned(),
            payload: merged_payload,
        };
        let plugin_id_owned = plugin_id.to_owned();
        let plugin_name = self.plugins.plugins.iter().find(|p| p.id == plugin_id).map_or_else(|| plugin_id.to_owned(), |p| p.name.clone());
        let host = Arc::clone(&self.plugin_host);

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let action_res = cx
                .background_executor()
                .spawn(async move { PluginHostRuntime::invoke_ui_action_off_lock(&host, ui_action) })
                .await;
            let _ = this.update(cx, |st, cx| {
                match action_res {
                    Ok(tree) => {
                        let serialized = serialize_plugin_ui_tree(&tree);
                        let mut updated = false;
                        for sec in &mut st.plugins.sections {
                            if sec.plugin_id == plugin_id_owned {
                                sec.body = serialized.clone();
                                updated = true;
                            }
                        }
                        if !updated {
                            st.plugins.sections.push(PluginSectionDef {
                                plugin_id: plugin_id_owned.clone(),
                                id: tree.surface.clone(),
                                title: tree.title.clone(),
                                body: serialized,
                            });
                        }
                    }
                    Err(err) => {
                        st.toast(
                            zn_i18n::tf(zn_i18n::MsgId::ToastPluginDidNotFinish, &[("name", zn_i18n::Arg::Text(&plugin_name))]),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggles a plugin on or off on the background worker thread so Wasmtime compilation and
    /// `lifecycle.startup`/`shutdown` never block the UI thread.
    pub fn toggle_plugin_enabled_async(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let target = self
            .plugins
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| (p.enabled, p.name.clone(), p.version.clone()));
        let Some((was_enabled, name, version)) = target else {
            return;
        };
        let next_enabled = !was_enabled;
        if next_enabled {
            if let Some(entry) = self.plugin_blocklist.check_plugin(plugin_id, &version) {
                if entry.severity == zn_plugin_sup::BlockSeverity::Hard {
                    self.toast(
                        zn_i18n::t(zn_i18n::MsgId::ToastPluginIsBlocked).to_string(),
                        Some(format!("{name} ({version}): {}", entry.reason)),
                        ToastKind::Error,
                        cx,
                    );
                    return;
                }
            }
        }
        if let Some(p) = self.plugins.plugins.iter_mut().find(|p| p.id == plugin_id) {
            p.enabled = next_enabled;
        }
        cx.notify();

        let host = Arc::clone(&self.plugin_host);
        let id = plugin_id.to_owned();
        let locale_gen_before = zn_i18n::active_generation();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome: Result<(), String> = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host
                        .lock()
                        .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())?;
                    ph.set_enabled(&id, next_enabled)
                        .map_err(|e| format!("{e:#}"))?;
                    if next_enabled {
                        let _ = ph.start_enabled_plugins();
                    }
                    Ok(())
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                st.sync_plugins_ui();
                st.refresh_plugin_sections_off_lock(cx);
                if zn_i18n::active_generation() != locale_gen_before {
                    st.apply_theme(cx);
                }
                match outcome {
                    Ok(()) => cx.notify(),
                    Err(err) => {
                        st.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastUpdatePluginStateErr).to_string(),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Installs a plugin package from `path` on the background worker thread without blocking the UI.
    pub fn install_plugin_from_path_async(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.plugin_host);
        let locale_gen_before = zn_i18n::active_generation();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let install_res = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host
                        .lock()
                        .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())?;
                    ph.install_plugin_from_path(&path)
                        .map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                match install_res {
                    Ok(summary) => {
                        let name = summary.name.clone();
                        let desc = if summary.version.is_empty() {
                            None
                        } else {
                            Some(format!("Version {}", summary.version))
                        };
                        st.sync_plugins_ui();
                        st.refresh_plugin_sections_off_lock(cx);
                        if zn_i18n::active_generation() != locale_gen_before {
                            st.apply_theme(cx);
                        }
                        st.toast(zn_i18n::tf(zn_i18n::MsgId::ToastInstalledNamed, &[("name", zn_i18n::Arg::Text(&name))]), desc, ToastKind::Success, cx);
                    }
                    Err(err) => {
                        st.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastInstallPluginErr).to_string(),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Uninstalls a plugin on the background worker thread so `lifecycle.shutdown`/`uninstall`
    /// and folder cleanup never block the UI thread.
    pub fn uninstall_plugin_async(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.plugin_host);
        let id = plugin_id.to_owned();
        let locale_gen_before = zn_i18n::active_generation();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let uninstall_res = cx
                .background_executor()
                .spawn(async move {
                    let mut ph = host
                        .lock()
                        .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())?;
                    ph.uninstall_plugin(&id).map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                match uninstall_res {
                    Ok(name) => {
                        st.sync_plugins_ui();
                        st.refresh_plugin_sections_off_lock(cx);
                        if zn_i18n::active_generation() != locale_gen_before {
                            st.apply_theme(cx);
                        }
                        st.toast(zn_i18n::tf(zn_i18n::MsgId::ToastUninstalledNamed, &[("name", zn_i18n::Arg::Text(&name))]), None, ToastKind::Success, cx);
                    }
                    Err(err) => {
                        st.toast(
                            zn_i18n::t(zn_i18n::MsgId::ToastUninstallPluginErr).to_string(),
                            Some(err),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use std::time::Duration;
    use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

    /// The list shows what a plugin changed, and nothing says that another program changed the library.
    #[gpui::test]
    fn a_change_by_a_plugin_is_not_an_outside_change(cx: &mut TestAppContext) {
        let fixture = TempLibraryFixture::seeded("plugin-change").expect("seed fixture");
        let _guard = EnvIsolationGuard::enter(Some(&fixture));
        cx.executor().allow_parking();
        cx.set_global(zn_ui_theme::ThemeTokens::default());
        let state = cx.update(|cx| cx.new(|_| AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open the library")));
        // Zinc changes the library itself after the start and after it loaded the list again. A change at the same
        // moment counts as its own, so the test waits until that is over.
        let settle = |cx: &mut TestAppContext| {
            let started = std::time::Instant::now();
            while started.elapsed() < zn_services::DEFAULT_POLL_INTERVAL + Duration::from_millis(700) {
                state.update(cx, |st, cx| st.poll_service_events(cx));
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        // Waits until `done`, and gives the messages.
        let wait = |cx: &mut TestAppContext, done: fn(&AppState) -> bool| {
            let started = std::time::Instant::now();
            while !state.read_with(cx, |st, _| done(st)) {
                assert!(started.elapsed() < Duration::from_secs(30), "nothing happened");
                std::thread::sleep(Duration::from_millis(50));
                state.update(cx, |st, cx| st.poll_service_events(cx));
                cx.run_until_parked();
            }
            state.read_with(cx, |st, _| st.toasts.iter().map(|t| t.title.to_string()).collect::<Vec<_>>())
        };

        settle(cx);
        let plugins = state.read_with(cx, |st, _| st.plugin_host.lock().unwrap().host_context()).expect("the library of the plugins");
        plugins
            .with_db(true, |db| {
                db.execute("UPDATE items SET title = 'Changed by a plugin' WHERE item_type = 'journalArticle'", &[]).expect("a plugin's change");
                Ok(())
            })
            .expect("open the library");
        let changed = |st: &AppState| st.items.iter().any(|it| it.title == "Changed by a plugin");
        wait(cx, changed);
        settle(cx);
        assert_eq!(wait(cx, changed), Vec::<String>::new());

        let other = fixture.open_db().expect("second connection");
        other.execute("UPDATE items SET year = year", &[]).expect("outside change");
        assert_eq!(wait(cx, |st| !st.toasts.is_empty()), ["Library updated externally"]);
    }
}
