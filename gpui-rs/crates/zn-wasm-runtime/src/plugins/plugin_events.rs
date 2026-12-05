//! Event dispatch of the plugin runtime (`events`, `lifecycle`, `notifier-handler`,
//! `reader-events`): runs the deliveries the event bus produced against the plugin
//! components, and turns a trapping plugin into a failed, disabled plugin.
//!
//! Timers are not run from here on their own: `timers.set-*` only schedules them in
//! [`PluginEventBus`], and the app pump calls [`PluginHostRuntime::tick_plugin_timers`] with
//! its own clock. Every callback gets a wall-clock deadline, so a plugin that loops forever
//! is interrupted instead of freezing the UI thread.

use std::sync::Arc;

use serde_json::Value;

use super::*;

use crate::events::{
    Delivery, LifecycleReason, PluginEvent, PluginEventBus, PluginHook, PrefScope, TimerKind,
    lifecycle_args,
};

/// Wall-clock budget of one event callback (one `on-*` delivery).
pub const EVENT_CALL_DEADLINE_MS: u64 = 5_000;
/// Wall-clock budget of one lifecycle hook.
pub const LIFECYCLE_CALL_DEADLINE_MS: u64 = 10_000;
/// Wall-clock budget of `shutdown` when the app quits (`lifecycle.wit`).
pub const APP_SHUTDOWN_DEADLINE_MS: u64 = 5_000;

/// The install reason when `new` replaces `previous`: an install, an upgrade or a downgrade.
pub fn install_reason(previous: Option<&str>, new: &str) -> LifecycleReason {
    match previous {
        Some(prev) => match zn_plugin_sup::semver_compare(prev, new) {
            std::cmp::Ordering::Less => LifecycleReason::AddonUpgrade,
            std::cmp::Ordering::Greater => LifecycleReason::AddonDowngrade,
            std::cmp::Ordering::Equal => LifecycleReason::AddonInstall,
        },
        None => LifecycleReason::AddonInstall,
    }
}

/// What happened to one delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventOutcome {
    /// The plugin's callback returned (its result is ignored: callbacks return nothing).
    Delivered,
    /// There was nobody to call: the plugin is not running, does not export the callback,
    /// or Wasmtime is not up.
    Skipped(String),
    /// The call trapped, timed out or failed inside the host: the plugin was disabled.
    Failed(String),
}

/// Outcome of one exported callback call, handed to the app so it can show a toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEventReport {
    pub plugin: String,
    pub iface: String,
    pub func: String,
    pub event: String,
    pub outcome: EventOutcome,
}

impl PluginEventReport {
    fn new(delivery: &Delivery, outcome: EventOutcome) -> Self {
        Self {
            plugin: delivery.plugin.clone(),
            iface: delivery.iface.clone(),
            func: delivery.func.clone(),
            event: delivery.event.clone(),
            outcome,
        }
    }

    fn skipped(delivery: &Delivery, why: impl Into<String>) -> Self {
        Self::new(delivery, EventOutcome::Skipped(why.into()))
    }

    pub fn delivered(&self) -> bool {
        self.outcome == EventOutcome::Delivered
    }

    /// Why the plugin was turned off, when this report disabled it.
    pub fn failure(&self) -> Option<&str> {
        match &self.outcome {
            EventOutcome::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn skipped_reason(&self) -> Option<&str> {
        match &self.outcome {
            EventOutcome::Skipped(why) => Some(why),
            _ => None,
        }
    }

    /// `events.on-timer` and friends.
    pub fn callback(&self) -> String {
        format!("{}.{}", self.iface, self.func)
    }
}

impl PluginHostRuntime {
    /// The event bus shared with the in-process import dispatcher.
    pub fn event_bus(&self) -> Arc<Mutex<PluginEventBus>> {
        self.shared_imports
            .lock()
            .map(|st| Arc::clone(&st.event_bus))
            .unwrap_or_else(|_| Arc::new(Mutex::new(PluginEventBus::new())))
    }

    pub(crate) fn with_event_bus<R>(&self, f: impl FnOnce(&mut PluginEventBus) -> R) -> Option<R> {
        self.shared_imports.lock().ok().map(|mut st| {
            let mut bus = st
                .event_bus
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            f(&mut bus)
        })
    }

    /// Registers the reason of the next `lifecycle` plan (install / startup / shutdown /
    /// uninstall) for a plugin. `install_plugin_from_path` sets `addon-install` or
    /// `addon-upgrade`; enabling sets `addon-enable`.
    pub fn set_next_lifecycle_reason(
        &mut self,
        id: &str,
        reason: LifecycleReason,
        previous_version: Option<&str>,
    ) {
        self.next_lifecycle_reason
            .insert(id.to_owned(), (reason, previous_version.map(str::to_owned)));
    }

    /// Marks the reason the next stop of a plugin runs (`addon-disable` unless set).
    pub fn set_next_stop_reason(&mut self, id: &str, reason: LifecycleReason) {
        self.next_stop_reason.insert(id.to_owned(), reason);
    }

    /// Takes (and clears) the pending lifecycle reason of a plugin.
    pub fn take_lifecycle_reason(&mut self, id: &str) -> (LifecycleReason, Option<String>) {
        self.next_lifecycle_reason
            .remove(id)
            .unwrap_or((LifecycleReason::AppStartup, None))
    }

    pub(crate) fn take_stop_reason(&mut self, id: &str) -> LifecycleReason {
        self.next_stop_reason
            .remove(id)
            .unwrap_or(LifecycleReason::AddonDisable)
    }

    /// Dispatches one event to every plugin that subscribed or is addressed by it.
    pub fn dispatch_plugin_event(&mut self, event: PluginEvent) -> Vec<PluginEventReport> {
        let deliveries = self
            .with_event_bus(|bus| bus.deliveries(&event))
            .unwrap_or_default();
        self.run_deliveries(deliveries)
    }

    /// Dispatches the events the import handlers queued (prefs, permissions, library
    /// batches), in the order they were queued.
    pub fn drain_queued_plugin_events(&mut self) -> Vec<PluginEventReport> {
        let queued = self
            .with_event_bus(|bus| bus.take_queued())
            .unwrap_or_default();
        let mut reports = Vec::new();
        for event in queued {
            reports.extend(self.dispatch_plugin_event(event));
        }
        reports
    }

    /// Fires the timers due at `now_ms` (the app pump's clock) and re-arms intervals.
    pub fn tick_plugin_timers(&mut self, now_ms: u64) -> Vec<PluginEventReport> {
        let deliveries = self
            .with_event_bus(|bus| bus.tick(now_ms))
            .unwrap_or_default();
        self.run_deliveries(deliveries)
    }

    pub fn has_plugin_timers(&self) -> bool {
        self.with_event_bus(|bus| bus.has_timers()).unwrap_or(false)
    }

    pub fn next_plugin_timer_due_ms(&self) -> Option<u64> {
        self.with_event_bus(|bus| bus.next_due_ms()).flatten()
    }

    pub fn queued_plugin_events(&self) -> usize {
        self.with_event_bus(|bus| bus.queued_len()).unwrap_or(0)
    }

    /// Runs one lifecycle plan (`install` then `startup`, `shutdown` then `uninstall`) and
    /// tells the observers of each hook that it ran. A trap disables the plugin and stops
    /// the rest of the plan.
    pub fn call_lifecycle(
        &mut self,
        plugin: &str,
        reason: LifecycleReason,
        previous_version: Option<&str>,
        window: Option<u32>,
    ) -> Vec<PluginEventReport> {
        let mut reports = Vec::new();
        for &hook in reason.plan() {
            let hook_reports = self.run_hook(plugin, hook, reason, previous_version, window);
            let failed = hook_reports.first().is_some_and(|r| r.failure().is_some());
            reports.extend(hook_reports);
            if failed {
                break;
            }
        }
        reports
    }

    /// The stop plan of `shutdown`: `shutdown`, then `uninstall` when the plugin is removed
    /// or replaced (`lifecycle.wit`: "Called after `shutdown` when the plugin is being removed
    /// or replaced").
    pub fn stop_lifecycle(
        &mut self,
        plugin: &str,
        reason: LifecycleReason,
    ) -> Vec<PluginEventReport> {
        let mut plans: Vec<PluginHook> = vec![PluginHook::Shutdown];
        if matches!(
            reason,
            LifecycleReason::AddonUninstall
                | LifecycleReason::AddonUpgrade
                | LifecycleReason::AddonDowngrade
        ) {
            plans.push(PluginHook::Uninstall);
        }
        let mut reports = Vec::new();
        for hook in plans {
            let hook_reports = self.run_hook(plugin, hook, reason, None, None);
            let failed = hook_reports.first().is_some_and(|r| r.failure().is_some());
            reports.extend(hook_reports);
            if failed {
                break;
            }
        }
        reports
    }

    fn run_hook(
        &mut self,
        plugin: &str,
        hook: PluginHook,
        reason: LifecycleReason,
        previous_version: Option<&str>,
        window: Option<u32>,
    ) -> Vec<PluginEventReport> {
        let version = self
            .plugins
            .get(plugin)
            .map(|r| r.summary.version.clone())
            .unwrap_or_default();
        let deadline_ms = if reason == LifecycleReason::AppShutdown {
            APP_SHUTDOWN_DEADLINE_MS
        } else {
            LIFECYCLE_CALL_DEADLINE_MS
        };
        let delivery = Delivery {
            plugin: plugin.to_owned(),
            iface: "lifecycle".to_owned(),
            func: hook.export_name().to_owned(),
            args: lifecycle_args(hook, plugin, &version, previous_version, reason, window),
            priority: 0,
            subscription: 0,
            event: hook.as_wit().to_owned(),
            timer: None,
        };
        let report = self.run_one_delivery(&delivery, deadline_ms);
        let mut reports = vec![report.clone()];
        if report.failure().is_none() {
            // Observers hear about the hook only after it ran (or was skipped because the
            // plugin does not export it).
            reports.extend(self.dispatch_plugin_event(PluginEvent::PluginHook {
                plugin: plugin.to_owned(),
                hook,
                reason,
            }));
        }
        reports
    }

    /// `main-window-load` / `main-window-unload` for every running plugin.
    pub fn call_window_hook(&mut self, window: u32, hook: PluginHook) -> Vec<PluginEventReport> {
        let reason = match hook {
            PluginHook::MainWindowLoad => LifecycleReason::MainWindowLoad,
            PluginHook::MainWindowUnload => LifecycleReason::MainWindowUnload,
            _ => return Vec::new(),
        };
        let ids = self.running_plugin_ids();
        let mut reports = Vec::new();
        for id in ids {
            reports.extend(self.call_lifecycle(&id, reason, None, Some(window)));
        }
        reports
    }

    /// The app quits: `main-window-unload`, then `shutdown` with `app-shutdown`.
    pub fn shutdown_plugins_for_app_quit(&mut self, window: u32) -> Vec<PluginEventReport> {
        let mut reports = self.call_window_hook(window, PluginHook::MainWindowUnload);
        for id in self.running_plugin_ids() {
            reports.extend(self.call_lifecycle(&id, LifecycleReason::AppShutdown, None, None));
        }
        reports
    }

    /// IDs of the plugins whose component is live, in start order.
    pub fn running_plugin_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .plugins
            .values()
            .filter(|r| r.component.is_some())
            .map(|r| r.summary.id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// IDs of the enabled plugins that have a `.wasm` binary but no live component: they
    /// failed to start at boot.
    pub fn failed_start_plugin_ids(&self) -> Vec<String> {
        self.plugins
            .values()
            .filter(|r| {
                r.summary.enabled
                    && r.component.is_none()
                    && r.summary.wasm_path.as_ref().is_some_and(|p| p.is_file())
            })
            .map(|r| r.summary.id.clone())
            .collect()
    }

    /// Marks a plugin failed (`failed` state in Settings > Plugins) and drops its timers,
    /// subscriptions and live component. Other plugins keep running. A plugin with no record
    /// has nothing to disable, but the bus still refuses its deliveries, and the report is
    /// returned either way.
    pub fn record_plugin_failure(&mut self, plugin: &str, message: &str) -> PluginEventReport {
        let report = PluginEventReport {
            plugin: plugin.to_owned(),
            iface: "lifecycle".to_owned(),
            func: String::new(),
            event: "failed".to_owned(),
            outcome: EventOutcome::Failed(message.to_owned()),
        };
        if self.plugins.contains_key(plugin) {
            self.disable_failed_plugin(plugin, message);
        }
        self.with_event_bus(|bus| bus.record_failure(plugin, message));
        report
    }

    fn run_deliveries(&mut self, deliveries: Vec<Delivery>) -> Vec<PluginEventReport> {
        let mut reports = Vec::with_capacity(deliveries.len());
        for delivery in deliveries {
            let report = self.run_one_delivery(&delivery, EVENT_CALL_DEADLINE_MS);
            if let Some(timer) = delivery.timer {
                self.with_event_bus(|bus| bus.set_timer_busy(&delivery.plugin, timer, false));
            }
            reports.push(report);
        }
        reports
    }

    fn run_one_delivery(&mut self, delivery: &Delivery, deadline_ms: u64) -> PluginEventReport {
        if let Some(reason) = self
            .with_event_bus(|bus| bus.failure(&delivery.plugin).map(str::to_owned))
            .flatten()
        {
            return PluginEventReport::skipped(
                delivery,
                format!("the plugin was turned off: {reason}"),
            );
        }
        let Some(sandbox) = self.sandbox.get().and_then(|engine| engine.as_ref().ok()) else {
            return PluginEventReport::skipped(delivery, "the plugin sandbox is not running");
        };
        let engine = sandbox.engine().clone();
        let Some(record) = self.plugins.get_mut(&delivery.plugin) else {
            return PluginEventReport::skipped(delivery, "the plugin is not installed");
        };
        let Some(handle) = record.component.as_mut() else {
            return PluginEventReport::skipped(delivery, "the plugin is not running");
        };
        if !handle.has_export(&delivery.iface, &delivery.func) {
            return PluginEventReport::skipped(
                delivery,
                format!("the plugin does not export {}", delivery.callback()),
            );
        }

        let result = handle.call_export_within(
            &delivery.iface,
            &delivery.func,
            &delivery.args,
            &engine,
            deadline_ms,
        );
        match result {
            WireResult::Ok(_) => PluginEventReport::new(delivery, EventOutcome::Delivered),
            WireResult::Err(WireError::NoSuchExport { iface, func }) => {
                PluginEventReport::skipped(delivery, format!("no export {iface}.{func}"))
            }
            WireResult::Err(WireError::NotLoaded { .. } | WireError::Disabled { .. }) => {
                PluginEventReport::skipped(delivery, "the plugin is not running")
            }
            WireResult::Err(WireError::Wit { payload }) => {
                // A callback returns nothing; a WIT error is the host refusing the call.
                PluginEventReport::skipped(delivery, format!("the call returned {payload}"))
            }
            WireResult::Err(WireError::Trap { message, .. }) => {
                log::warn!(
                    "plugin '{}' trapped in {}: {message}",
                    delivery.plugin,
                    delivery.callback()
                );
                self.disable_failed_plugin(
                    &delivery.plugin,
                    &format!("It stopped in {}: {message}", delivery.callback()),
                );
                PluginEventReport::new(delivery, EventOutcome::Failed(message))
            }
            WireResult::Err(WireError::Timeout { ms, phase }) => {
                let message = format!(
                    "It did not finish {} within {ms} ms ({phase}).",
                    delivery.callback()
                );
                self.disable_failed_plugin(&delivery.plugin, &message);
                PluginEventReport::new(delivery, EventOutcome::Failed(message))
            }
            WireResult::Err(WireError::Reentrant { message, .. }) => {
                self.disable_failed_plugin(&delivery.plugin, &message);
                PluginEventReport::new(delivery, EventOutcome::Failed(message))
            }
            WireResult::Err(WireError::Internal { message }) => {
                // The host built the call wrong (an argument shape it cannot convert): that is
                // not the plugin's fault, so the plugin keeps running.
                log::warn!(
                    "plugin '{}': could not call {}: {message}",
                    delivery.plugin,
                    delivery.callback()
                );
                PluginEventReport::skipped(delivery, format!("the call was not made: {message}"))
            }
            WireResult::Err(WireError::HostRestarting) => {
                PluginEventReport::skipped(delivery, "the plugin host is restarting")
            }
        }
    }

    fn disable_failed_plugin(&mut self, plugin: &str, message: &str) {
        self.with_event_bus(|bus| bus.record_failure(plugin, message));
        if let Some(record) = self.plugins.get_mut(plugin) {
            record.summary.enabled = false;
            record.last_status_note = Some(message.to_owned());
            record.component = None;
            record.ui_instances.clear();
        }
        self.persist_enabled_state();
        self.runtime_contributions.retain(|c| c.plugin_id != plugin);
        if let Ok(mut st) = self.shared_imports.lock() {
            st.runtime_contributions.retain(|c| c.plugin_id != plugin);
            st.runtime_mcp_tools.remove(plugin);
            st.removed_static_mcp_tools.remove(plugin);
            st.reader_subscriptions.remove(plugin);
        }
    }

    /// Starts a plugin: instantiates its component, stores the handle, then runs the pending
    /// `lifecycle` plan (`install` before `startup`, with `addon-install` / `addon-enable` /
    /// ...). A hook that traps turns the plugin off and makes this call fail.
    pub fn start_plugin_lifecycle(&mut self, id: &str) -> Result<WireResult> {
        let (wasm_path, grants) = {
            let rec = self
                .plugins
                .get(id)
                .with_context(|| format!("unknown plugin id: {id}"))?;
            if !rec.summary.enabled {
                bail!("cannot start disabled plugin '{id}'");
            }
            let path = rec
                .summary
                .wasm_path
                .clone()
                .with_context(|| format!("plugin '{id}' has no .wasm binary on disk"))?;
            (path, rec.grants.clone())
        };

        let bytes = fs::read(&wasm_path)
            .with_context(|| format!("failed to read {}", wasm_path.display()))?;
        if WasmSandboxEngine::detect_wasm_kind(&bytes)? != WasmArtifactKind::Component {
            bail!(
                "plugin '{id}' binary at {} is a core Wasm module, not a zinc:plugin@0.1.0 component",
                wasm_path.display()
            );
        }

        let cwasm_path = cwasm_path_for(&self.cache_dir, id);
        let sandbox = self.sandbox_try()?;
        let comp = sandbox.load_component_cached(&wasm_path, &cwasm_path)?;
        let mut policy = SandboxPolicy::default();
        policy.allow_network = !grants.net_hosts.is_empty();
        policy.allowed_hosts = grants.net_hosts.clone();
        let dispatcher: Arc<dyn ComponentImportDispatcher> = Arc::new(InProcessHostDispatcher {
            state: self.shared_imports.clone(),
        });
        let handle = sandbox.instantiate_component(id, &comp, policy, dispatcher)?;
        if let Some(rec) = self.plugins.get_mut(id) {
            rec.summary.aot_cached = cwasm_path.is_file();
            if rec.summary.aot_cached {
                rec.summary.cwasm_path = Some(cwasm_path);
            }
            rec.component = Some(handle);
        }

        let (reason, previous_version) = self.take_lifecycle_reason(id);
        let reports = self.call_lifecycle(id, reason, previous_version.as_deref(), None);
        if let Some(report) = reports.iter().find(|r| r.failure().is_some()) {
            let message = report.failure().unwrap_or_default();
            bail!(
                "plugin '{id}' failed in lifecycle.{hook}: {message}",
                hook = report.func
            );
        }
        self.with_event_bus(|bus| bus.register_plugin(id));
        self.sync_shared_runtime_contributions();
        Ok(WireResult::Ok(Value::Null))
    }

    /// Stops a plugin: runs its pending stop plan (`shutdown`, then `uninstall` when it is
    /// removed or replaced), drops the component and clears what the plugin registered.
    pub fn stop_plugin_lifecycle(&mut self, id: &str) -> Result<()> {
        let reason = self.take_stop_reason(id);
        let reports = self.stop_lifecycle(id, reason);
        for report in &reports {
            if let Some(message) = report.failure() {
                log::warn!(
                    "plugin '{id}' failed in lifecycle.{}: {message}",
                    report.func
                );
            }
        }
        if let Some(rec) = self.plugins.get_mut(id) {
            rec.component = None;
            rec.ui_instances.clear();
        }
        self.with_event_bus(|bus| bus.unregister_plugin(id));
        self.runtime_contributions.retain(|c| c.plugin_id != id);
        if let Ok(mut st) = self.shared_imports.lock() {
            st.runtime_contributions.retain(|c| c.plugin_id != id);
            st.runtime_mcp_tools.remove(id);
            st.removed_static_mcp_tools.remove(id);
            st.reader_subscriptions.remove(id);
            st.ui_host.clear_plugin(id);
            st.extend_registry.clear_plugin(id);
        }
        Ok(())
    }

    // ---- helpers the in-process import dispatcher calls (arms in `plugins.rs`) ----

    /// `timers.set-timeout` / `set-interval` / `request-idle`: schedules the timer in the bus,
    /// so the app pump fires it later (imports cannot call back into the guest).
    pub(super) fn schedule_timer(
        st: &SharedImportState,
        plugin: &str,
        func: &str,
        args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError> {
        let kind = match func {
            "set-timeout" => TimerKind::Timeout,
            "set-interval" => TimerKind::Interval,
            _ => TimerKind::Idle,
        };
        let ms = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
        let now = crate::events::monotonic_now_ms();
        let mut bus = st
            .event_bus
            .lock()
            .map_err(|_| ComponentImportError::Trap("plugin event bus poisoned".to_owned()))?;
        let id = bus
            .set_timer(plugin, kind, ms, now)
            .map_err(|err| ComponentImportError::limit_exceeded(err.to_string()))?;
        Ok(json!(id))
    }

    pub(super) fn clear_timer(
        st: &SharedImportState,
        plugin: &str,
        args: &[Value],
    ) -> Value {
        let id = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
        if let Ok(mut bus) = st.event_bus.lock() {
            bus.clear_timer(plugin, id);
        }
        Value::Null
    }

    /// Queues an `events.on-pref-changed` for the next pump step (a pref import cannot call
    /// back into the guest).
    pub(super) fn queue_pref_changed(
        st: &SharedImportState,
        plugin: &str,
        key: &str,
        value: Option<&Value>,
    ) {
        if let Ok(mut bus) = st.event_bus.lock() {
            bus.enqueue(PluginEvent::pref_changed(
                Some(plugin),
                key,
                value.cloned(),
            ));
        }
    }

    /// `prefs.observe`: one subscription per key or prefix, with `prefs.app-read` for Zinc's own.
    pub(super) fn observe_pref(
        st: &SharedImportState,
        plugin: &str,
        args: &[Value],
    ) -> std::result::Result<Value, ComponentImportError> {
        let scope = match args.first().and_then(Value::as_str) {
            Some("app") => PrefScope::App,
            _ => PrefScope::PluginOwn,
        };
        if scope == PrefScope::App {
            let flat = st
                .grants
                .get(plugin)
                .map(flatten_grants)
                .unwrap_or_default();
            if !evaluate_permission_check(&flat, "prefs.app-read") {
                return Err(ComponentImportError::permission_denied("prefs.app-read"));
            }
        }
        let key = args.get(1).and_then(Value::as_str).unwrap_or("");
        let prefix = args.get(2).and_then(Value::as_bool).unwrap_or(false);
        let mut bus = st
            .event_bus
            .lock()
            .map_err(|_| ComponentImportError::Trap("plugin event bus poisoned".to_owned()))?;
        Ok(json!(bus.observe_prefs(plugin, scope, key, prefix)))
    }

    pub(super) fn unobserve_pref(
        st: &SharedImportState,
        plugin: &str,
        args: &[Value],
    ) -> Value {
        let id = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
        if let Ok(mut bus) = st.event_bus.lock() {
            bus.unobserve_prefs(plugin, id);
        }
        Value::Null
    }

    /// `plugins.observe-plugins` (needs `plugins.read`): hear every plugin's lifecycle hooks.
    pub(super) fn observe_plugin_hooks(
        st: &SharedImportState,
        plugin: &str,
    ) -> std::result::Result<Value, ComponentImportError> {
        let flat = st
            .grants
            .get(plugin)
            .map(flatten_grants)
            .unwrap_or_default();
        if !evaluate_permission_check(&flat, "plugins.read") {
            return Err(ComponentImportError::permission_denied("plugins.read"));
        }
        if let Ok(mut bus) = st.event_bus.lock() {
            bus.observe_plugin_hooks(plugin);
        }
        Ok(Value::Null)
    }

    pub(super) fn stop_observing_plugin_hooks(
        st: &SharedImportState,
        plugin: &str,
    ) -> Value {
        if let Ok(mut bus) = st.event_bus.lock() {
            bus.stop_observing_plugin_hooks(plugin);
        }
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::TimerKind;

    #[test]
    fn a_failed_plugin_is_disabled_and_keeps_its_reason() {
        let mut host = PluginHostRuntime::empty();
        let report = host
            .record_plugin_failure("missing.plugin", "It stopped in events.on-timer: trap");
        assert_eq!(
            report.failure(),
            Some("It stopped in events.on-timer: trap")
        );
        assert!(host.event_bus().lock().unwrap().is_failed("missing.plugin"));

        // An unknown plugin has no record to disable, but the bus still refuses deliveries.
        let again = host.record_plugin_failure("missing.plugin", "again");
        assert_eq!(again.failure(), Some("again"));
        assert!(host
            .dispatch_plugin_event(PluginEvent::LocaleChanged {
                locale: "fr".into()
            })
            .is_empty());
    }

    #[test]
    fn timers_scheduled_by_an_import_are_ticked_and_cleared_by_the_host() {
        let mut host = PluginHostRuntime::empty();
        {
            let bus = host.event_bus();
            let mut bus = bus.lock().unwrap();
            bus.register_plugin("demo.plugin");
            bus.set_timer("demo.plugin", TimerKind::Timeout, 20, 0)
                .expect("timer");
        }
        assert!(host.has_plugin_timers());
        assert_eq!(host.next_plugin_timer_due_ms(), Some(20));
        assert!(host.tick_plugin_timers(19).is_empty());

        let reports = host.tick_plugin_timers(20);
        assert_eq!(reports.len(), 1, "one delivery was attempted");
        assert_eq!(reports[0].callback(), "events.on-timer");
        assert!(
            reports[0].skipped_reason().is_some(),
            "without a component the call is skipped, not a crash"
        );
        assert!(!host.has_plugin_timers());

        let mut host = PluginHostRuntime::empty();
        host.event_bus()
            .lock()
            .unwrap()
            .set_timer("demo.plugin", TimerKind::Interval, 20, 0)
            .expect("timer");
        assert_eq!(host.tick_plugin_timers(20).len(), 1);
        assert!(host.has_plugin_timers(), "an interval stays armed");
        assert_eq!(host.tick_plugin_timers(40).len(), 1);
        assert_eq!(
            host.record_plugin_failure("demo.plugin", "trap").failure(),
            Some("trap")
        );
        assert!(
            !host.has_plugin_timers(),
            "a failed plugin loses its timers"
        );
    }

    #[test]
    fn a_lifecycle_plan_without_a_component_reports_every_hook() {
        let mut host = PluginHostRuntime::empty();
        let reports = host.call_lifecycle(
            "demo.plugin",
            LifecycleReason::AddonUpgrade,
            Some("0.9.0"),
            None,
        );
        let hooks: Vec<&str> = reports.iter().map(|r| r.func.as_str()).collect();
        assert_eq!(hooks, ["install", "startup"]);
        assert!(reports.iter().all(|r| r.skipped_reason().is_some()));

        let reports = host.call_lifecycle("demo.plugin", LifecycleReason::AppShutdown, None, None);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].func, "shutdown");
    }
}
