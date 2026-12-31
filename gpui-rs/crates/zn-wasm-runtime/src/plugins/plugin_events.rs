//! Event dispatch of the plugin runtime (`events`, `lifecycle`, `notifier-handler`,
//! `reader-events`): runs the deliveries the event bus produced against the plugin
//! components, and turns a trapping plugin into a failed, disabled plugin.
//!
//! Timers are not run from here on their own: `timers.set-*` only schedules them in
//! [`PluginEventBus`], and the app pump calls [`PluginHostRuntime::tick_plugin_timers`] with
//! its own clock. Every callback gets a wall-clock deadline, so a plugin that loops forever
//! is interrupted instead of freezing the UI thread.

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, MutexGuard};

use serde_json::Value;

use super::*;

use crate::events::{
    Delivery, LifecycleReason, PluginEvent, PluginEventBus, PluginHook, PumpSignal,
    lifecycle_args, monotonic_now_ms,
};

/// Events kept for a plugin whose call is waiting for the user; later ones are dropped.
const MAX_DEFERRED_DELIVERIES: usize = 256;
/// How soon the pump tries again to deliver them.
const DEFERRED_RETRY_MS: u64 = 400;

type Job = Box<dyn FnOnce() + Send>;

/// Jobs waiting behind the one that is running, per key that has a running job.
static JOBS: LazyLock<Mutex<HashMap<String, VecDeque<Job>>>> = LazyLock::new(Mutex::default);

fn jobs() -> MutexGuard<'static, HashMap<String, VecDeque<Job>>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `job` on another thread, after the jobs already queued under `key`; the caller never waits. A key's
/// thread ends when nothing is left for it.
pub(super) fn queue_job(key: String, job: impl FnOnce() + Send + 'static) {
    let mut queues = jobs();
    if let Some(queue) = queues.get_mut(&key) {
        queue.push_back(Box::new(job));
        return;
    }
    queues.insert(key.clone(), VecDeque::new());
    drop(queues);
    let own = key.clone();
    let spawned = std::thread::Builder::new()
        .name("zn-plugin-call".to_owned())
        .spawn(move || {
            let mut next: Option<Job> = Some(Box::new(job));
            while let Some(job) = next {
                job();
                let mut queues = jobs();
                next = queues.get_mut(&own).and_then(VecDeque::pop_front);
                if next.is_none() {
                    queues.remove(&own);
                }
            }
        });
    if let Err(err) = spawned {
        jobs().remove(&key);
        log::warn!("could not start a thread for a plugin call: {err}");
    }
}

/// Wall-clock budget of one event callback (one `on-*` delivery).
pub const EVENT_CALL_DEADLINE_MS: u64 = 5_000;
/// Wall-clock budget of one declarative UI call (`ui-events.mount`, `update-context`, `on-event`, `resync`).
pub const UI_CALL_DEADLINE_MS: u64 = 5_000;
/// How long a call made on a background thread waits for a plugin that is busy.
const CALL_WAIT_MS: u64 = 2_000;

/// The instances (by address) that are answering [`PluginHostRuntime::call_plugin_off_lock`]. Such a call never
/// waits for the user, so other calls can wait for it.
static ANSWERING: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Mutex::default);

fn answering() -> MutexGuard<'static, HashSet<usize>> {
    ANSWERING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lists an instance in [`ANSWERING`] until it is dropped.
struct Answering(usize);

impl Answering {
    #[cfg(test)]
    fn new(component: &SharedComponent) -> Self {
        let address = Arc::as_ptr(component) as usize;
        answering().insert(address);
        Self(address)
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        answering().remove(&self.0);
    }
}

/// Holds a plugin instance lock together with its [`ANSWERING`] marker.
/// Field order guarantees `handle` unlocks before `_answering` removes the marker.
struct AnsweringGuard<'a> {
    handle: MutexGuard<'a, ComponentInstanceHandle>,
    _answering: Answering,
}

/// Tries to lock `component` and list it in [`ANSWERING`] atomically with respect to
/// [`may_wait_for_user`]. Never blocks and never sleeps.
fn lock_answering(component: &SharedComponent) -> Option<AnsweringGuard<'_>> {
    let mut set = answering();
    let handle = idle(component)?;
    let address = Arc::as_ptr(component) as usize;
    set.insert(address);
    Some(AnsweringGuard {
        handle,
        _answering: Answering(address),
    })
}

/// Whether the instance is busy with a call that may wait for the user. A call that answers the app does not count.
fn may_wait_for_user(component: &SharedComponent) -> bool {
    let address = Arc::as_ptr(component) as usize;
    let set = answering();
    idle(component).is_none() && !set.contains(&address)
}
/// Wall-clock budget of one lifecycle hook.
pub const LIFECYCLE_CALL_DEADLINE_MS: u64 = 10_000;
/// Wall-clock budget of `shutdown` when the app quits (`lifecycle.wit`).
pub const APP_SHUTDOWN_DEADLINE_MS: u64 = 5_000;

/// Single persistent worker thread for non-blocking host plugin lifecycle/render/pump work.
static PLUGIN_WORKER: LazyLock<std::sync::mpsc::Sender<Job>> = LazyLock::new(|| {
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    if let Err(err) = std::thread::Builder::new()
        .name("zn-plugin-worker".to_owned())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                job();
            }
        })
    {
        log::warn!("could not start the plugin worker thread: {err}");
    }
    tx
});

/// Queues a job onto the persistent `"zn-plugin-worker"` thread without blocking the caller.
pub fn queue_worker_job(job: impl FnOnce() + Send + 'static) {
    if let Err(err) = PLUGIN_WORKER.send(Box::new(job)) {
        log::warn!("could not enqueue job on plugin worker thread: {err}");
    }
}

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
        self.shared_imports.lock().ok().map(|st| {
            let mut bus = st
                .event_bus
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            f(&mut bus)
        })
    }

    /// Raised when [`Self::pump_events_off_lock`] has something to do.
    pub fn pump_signal(&self) -> Arc<PumpSignal> {
        let st = self
            .shared_imports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bus = st
            .event_bus
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bus.signal()
    }

    /// Lets the replacement runtime wake the pump that is already running.
    pub fn set_pump_signal(&mut self, signal: Arc<PumpSignal>) {
        let st = self
            .shared_imports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut bus = st
            .event_bus
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bus.set_signal(signal);
    }

    /// Keeps a delivery for a plugin whose call is waiting for the user.
    fn defer(&mut self, delivery: &Delivery) {
        if delivery.iface != "lifecycle" && self.deferred.len() < MAX_DEFERRED_DELIVERIES {
            self.deferred.push(delivery.clone());
            self.pump_signal().raise();
        }
    }

    /// Keeps the failures among `reports` for the app.
    pub(crate) fn defer_failures(&mut self, reports: impl IntoIterator<Item = PluginEventReport>) {
        let before = self.deferred_reports.len();
        self.deferred_reports
            .extend(reports.into_iter().filter(|r| r.failure().is_some()));
        if self.deferred_reports.len() > before {
            self.pump_signal().raise();
        }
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
        let mut reports = std::mem::take(&mut self.deferred_reports);
        let deferred = std::mem::take(&mut self.deferred);
        reports.extend(self.run_deliveries(deferred));
        let queued = self
            .with_event_bus(|bus| bus.take_queued_for_dispatch())
            .unwrap_or_default();
        for event in queued {
            let deliveries = self
                .with_event_bus(|bus| bus.queued_deliveries(&event))
                .unwrap_or_default();
            reports.extend(self.run_deliveries(deliveries));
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
                    // A plugin that only opens a file type never runs a component of its own.
                    && !is_document_format_only(r)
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
            let waiting = self.deferred.len();
            let report = self.run_one_delivery(&delivery, EVENT_CALL_DEADLINE_MS);
            // A postponed timer callback has not run yet, so its interval stays busy.
            if let Some(timer) = delivery.timer.filter(|_| self.deferred.len() == waiting) {
                self.with_event_bus(|bus| bus.set_timer_busy(&delivery.plugin, timer, false));
            }
            reports.push(report);
        }
        reports
    }

    fn waits_for_earlier_reader_event(&self, delivery: &Delivery) -> bool {
        delivery.iface == "reader-events"
            && self.deferred.iter().any(|earlier| {
                earlier.iface == "reader-events"
                    && earlier.plugin == delivery.plugin
                    && earlier.subscription == delivery.subscription
            })
    }

    // Reader events contain document text. Recheck the live grant and subscription even
    // if a callback was queued before permission or the subscription changed.
    fn reader_delivery_allowed(
        state: &Mutex<SharedImportState>,
        delivery: &Delivery,
    ) -> bool {
        if delivery.iface != "reader-events" {
            return true;
        }
        state.lock().is_ok_and(|st| {
            InProcessHostDispatcher::check_cap(&st, &delivery.plugin, "reader.read").is_ok()
                && st.event_bus.lock().is_ok_and(|bus| {
                    bus.has_reader_subscription(&delivery.plugin, delivery.subscription)
                })
        })
    }

    fn run_one_delivery(&mut self, delivery: &Delivery, deadline_ms: u64) -> PluginEventReport {
        if !Self::reader_delivery_allowed(&self.shared_imports, delivery) {
            return PluginEventReport::skipped(
                delivery,
                "the reader permission or subscription is no longer active",
            );
        }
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
        let Some(component) = record.component.clone() else {
            return PluginEventReport::skipped(delivery, "the plugin is not running");
        };
        if self.waits_for_earlier_reader_event(delivery) {
            self.defer(delivery);
            return PluginEventReport::skipped(delivery, "an earlier reader event is waiting");
        }
        let Some(mut handle) = idle(&component) else {
            // A call of this plugin is waiting for the user. A lifecycle hook cannot be postponed.
            self.defer(delivery);
            return PluginEventReport::skipped(delivery, "the plugin is waiting for the user");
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
            st.ui_host.clear_plugin(plugin);
            st.extend_registry.clear_plugin(plugin);
            st.chat_prompts.clear(plugin);
            if let Some(ctx) = st.host_context.as_ref() {
                ctx.clear_plugin_state(plugin);
            }
        }
    }

    /// Runs `job` on the persistent plugin worker thread, so the caller never waits for the
    /// runtime's lock. Failures are returned by the next [`Self::drain_queued_plugin_events`].
    pub fn queue_dispatch(
        host: &Arc<Mutex<Self>>,
        job: impl FnOnce(&mut Self) -> Vec<PluginEventReport> + Send + 'static,
    ) {
        let shared = Arc::clone(host);
        queue_worker_job(move || {
            if let Ok(mut runtime) = shared.lock() {
                let reports = job(&mut runtime);
                runtime.defer_failures(reports);
            }
        });
    }

    /// Dispatches one event on the plugin worker thread without holding the runtime lock during
    /// guest execution, so interactive `ui.confirm` / `ui.prompt` calls inside event handlers
    /// can wait for the user without blocking the UI or other plugins.
    pub fn queue_plugin_event(host: &Arc<Mutex<Self>>, event: PluginEvent) {
        let shared = Arc::clone(host);
        queue_worker_job(move || {
            let reports = Self::dispatch_event_off_lock(&shared, event);
            if reports.iter().any(|r| r.failure().is_some()) {
                if let Ok(mut runtime) = shared.lock() {
                    runtime.defer_failures(reports);
                }
            }
        });
    }

    /// Fires due timers and queued plugin events without holding `host`'s mutex while guest
    /// bytecode runs. Each plugin delivery runs under [`EVENT_CALL_DEADLINE_MS`] and inside
    /// [`PluginUiHost::interactive`], so timers and events may show `ui.confirm` / `ui.prompt`
    /// without blocking the UI thread or other plugins.
    ///
    /// Returns the reports and when to come back, if [`Self::pump_signal`] is not raised before.
    pub fn pump_events_off_lock(
        host: &Arc<Mutex<Self>>,
        now_ms: u64,
    ) -> (Vec<PluginEventReport>, Option<u64>) {
        let (mut reports, deliveries) = {
            let Ok(mut runtime) = host.lock() else {
                return (Vec::new(), None);
            };
            let reports = std::mem::take(&mut runtime.deferred_reports);
            let mut deliveries = std::mem::take(&mut runtime.deferred);
            deliveries.extend(
                runtime
                    .with_event_bus(|bus| bus.tick(now_ms))
                    .unwrap_or_default(),
            );
            let queued = runtime
                .with_event_bus(|bus| bus.take_queued_for_dispatch())
                .unwrap_or_default();
            for event in queued {
                deliveries.extend(
                    runtime
                        .with_event_bus(|bus| bus.queued_deliveries(&event))
                        .unwrap_or_default(),
                );
            }
            (reports, deliveries)
        };
        reports.extend(Self::run_deliveries_off_lock(host, deliveries));
        let next_due = host
            .lock()
            .ok()
            .and_then(|runtime| runtime.plan_pump(monotonic_now_ms()));
        (reports, next_due)
    }

    fn plan_pump(&self, now_ms: u64) -> Option<u64> {
        let retry_ms = if !self.deferred_reports.is_empty() {
            Some(now_ms)
        } else if !self.deferred.is_empty() {
            Some(now_ms.saturating_add(DEFERRED_RETRY_MS))
        } else {
            None
        };
        self.with_event_bus(|bus| bus.plan_pump(now_ms, retry_ms))
            .flatten()
    }

    /// Dispatches one event without holding `host`'s mutex while guest callbacks run.
    pub fn dispatch_event_off_lock(
        host: &Arc<Mutex<Self>>,
        event: PluginEvent,
    ) -> Vec<PluginEventReport> {
        let deliveries = {
            let Ok(runtime) = host.lock() else {
                return Vec::new();
            };
            runtime
                .with_event_bus(|bus| bus.deliveries(&event))
                .unwrap_or_default()
        };
        Self::run_deliveries_off_lock(host, deliveries)
    }

    fn run_deliveries_off_lock(
        host: &Arc<Mutex<Self>>,
        deliveries: Vec<Delivery>,
    ) -> Vec<PluginEventReport> {
        let mut reports = Vec::with_capacity(deliveries.len());
        for delivery in deliveries {
            let prepared = {
                let Ok(mut runtime) = host.lock() else {
                    break;
                };
                if !Self::reader_delivery_allowed(&runtime.shared_imports, &delivery) {
                    Err(PluginEventReport::skipped(
                        &delivery,
                        "the reader permission or subscription is no longer active",
                    ))
                } else if let Some(reason) = runtime
                    .with_event_bus(|bus| bus.failure(&delivery.plugin).map(str::to_owned))
                    .flatten()
                {
                    Err(PluginEventReport::skipped(
                        &delivery,
                        format!("the plugin was turned off: {reason}"),
                    ))
                } else {
                    let engine = runtime
                        .sandbox
                        .get()
                        .and_then(|s| s.as_ref().ok())
                        .map(|s| s.engine().clone());
                    let ui_host = runtime.plugin_ui_host();
                    let component = runtime
                        .plugins
                        .get(&delivery.plugin)
                        .and_then(|r| r.component.clone());
                    match (engine, component) {
                        (None, _) => Err(PluginEventReport::skipped(
                            &delivery,
                            "the plugin sandbox is not running",
                        )),
                        (_, None) => {
                            let msg = if runtime.plugins.contains_key(&delivery.plugin) {
                                "the plugin is not running"
                            } else {
                                "the plugin is not installed"
                            };
                            Err(PluginEventReport::skipped(&delivery, msg))
                        }
                        (Some(engine), Some(component)) => {
                            // If this plugin is currently blocked on another interactive call,
                            // defer non-lifecycle deliveries instead of stalling the pump.
                            if runtime.waits_for_earlier_reader_event(&delivery) || may_wait_for_user(&component) {
                                runtime.defer(&delivery);
                                Err(PluginEventReport::skipped(
                                    &delivery,
                                    "the plugin is waiting for the user",
                                ))
                            } else {
                                Ok((engine, component, ui_host, Arc::clone(&runtime.shared_imports)))
                            }
                        }
                    }
                }
            };

            let (engine, component, ui_host, shared_imports) = match prepared {
                Ok(v) => v,
                Err(report) => {
                    reports.push(report);
                    continue;
                }
            };

            let result = {
                let mut handle = component.lock().unwrap_or_else(|e| e.into_inner());
                // A competing guest call can acquire the component first. Check the live
                // grant again immediately before entering the guest, without the runtime lock.
                if !Self::reader_delivery_allowed(&shared_imports, &delivery) {
                    reports.push(PluginEventReport::skipped(
                        &delivery,
                        "the reader permission or subscription is no longer active",
                    ));
                    continue;
                }
                if !handle.has_export(&delivery.iface, &delivery.func) {
                    if let Some(timer) = delivery.timer {
                        if let Ok(runtime) = host.lock() {
                            runtime.with_event_bus(|bus| {
                                bus.set_timer_busy(&delivery.plugin, timer, false);
                            });
                        }
                    }
                    reports.push(PluginEventReport::skipped(
                        &delivery,
                        format!("the plugin does not export {}", delivery.callback()),
                    ));
                    continue;
                }
                ui_host.interactive(&delivery.plugin, || {
                    handle.call_export_within(
                        &delivery.iface,
                        &delivery.func,
                        &delivery.args,
                        &engine,
                        EVENT_CALL_DEADLINE_MS,
                    )
                })
            };

            let report = match result {
                WireResult::Ok(_) => PluginEventReport::new(&delivery, EventOutcome::Delivered),
                WireResult::Err(WireError::NoSuchExport { iface, func }) => {
                    PluginEventReport::skipped(&delivery, format!("no export {iface}.{func}"))
                }
                WireResult::Err(WireError::NotLoaded { .. } | WireError::Disabled { .. }) => {
                    PluginEventReport::skipped(&delivery, "the plugin is not running")
                }
                WireResult::Err(WireError::Wit { payload }) => {
                    PluginEventReport::skipped(&delivery, format!("the call returned {payload}"))
                }
                WireResult::Err(WireError::Trap { message, .. }) => {
                    if let Ok(mut runtime) = host.lock() {
                        runtime.fail_queued_call(
                            &delivery.plugin,
                            &component,
                            &delivery.callback(),
                            &message,
                        );
                    }
                    PluginEventReport::new(&delivery, EventOutcome::Failed(message))
                }
                WireResult::Err(WireError::Timeout { ms, phase }) => {
                    let message = format!(
                        "It did not finish {} within {ms} ms ({phase}).",
                        delivery.callback()
                    );
                    if let Ok(mut runtime) = host.lock() {
                        runtime.fail_queued_call(
                            &delivery.plugin,
                            &component,
                            &delivery.callback(),
                            &message,
                        );
                    }
                    PluginEventReport::new(&delivery, EventOutcome::Failed(message))
                }
                WireResult::Err(WireError::Reentrant { message, .. }) => {
                    if let Ok(mut runtime) = host.lock() {
                        runtime.fail_queued_call(
                            &delivery.plugin,
                            &component,
                            &delivery.callback(),
                            &message,
                        );
                    }
                    PluginEventReport::new(&delivery, EventOutcome::Failed(message))
                }
                WireResult::Err(WireError::Internal { message }) => {
                    log::warn!(
                        "plugin '{}': could not call {}: {message}",
                        delivery.plugin,
                        delivery.callback()
                    );
                    PluginEventReport::skipped(
                        &delivery,
                        format!("the call was not made: {message}"),
                    )
                }
                WireResult::Err(WireError::HostRestarting) => {
                    PluginEventReport::skipped(&delivery, "the plugin host is restarting")
                }
            };

            if let Ok(mut runtime) = host.lock() {
                if let Some(timer) = delivery.timer {
                    runtime.with_event_bus(|bus| {
                        bus.set_timer_busy(&delivery.plugin, timer, false);
                    });
                }
                runtime.sync_shared_runtime_contributions();
            }
            reports.push(report);
        }
        reports
    }

    /// Renders a plugin's declarative UI tree without holding `host`'s mutex while component
    /// bytecode executes, applying [`UI_CALL_DEADLINE_MS`].
    pub fn render_ui_tree_off_lock(
        host: &Arc<Mutex<Self>>,
        plugin_id: &str,
        surface: &str,
        context: Option<Value>,
    ) -> Result<PluginUiTree, String> {
        let surface_key = if surface.trim().is_empty() {
            "preferences-pane"
        } else {
            surface.trim()
        };

        let component_prep = {
            let mut runtime = host
                .lock()
                .map_err(|_| "plugin host lock poisoned".to_owned())?;
            let engine = runtime
                .sandbox
                .get()
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.engine().clone());
            let component = runtime
                .plugins
                .get(plugin_id)
                .and_then(|r| r.component.clone());
            if let Some(component) = component {
                if may_wait_for_user(&component) {
                    if let Some(cached) = runtime
                        .plugins
                        .get(plugin_id)
                        .and_then(|r| r.ui_trees.get(surface_key).cloned())
                    {
                        return Ok(cached);
                    }
                }
                let existing = runtime
                    .plugins
                    .get(plugin_id)
                    .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?
                    .ui_instances
                    .get(surface_key)
                    .copied();
                let (instance_id, is_mount) = if let Some(existing) = existing {
                    (existing, false)
                } else {
                    let id = runtime.next_ui_instance_id;
                    runtime.next_ui_instance_id = runtime.next_ui_instance_id.saturating_add(1);
                    if let Some(rec) = runtime.plugins.get_mut(plugin_id) {
                        rec.ui_instances.insert(surface_key.to_owned(), id);
                    }
                    (id, true)
                };
                Some((component, engine, instance_id, is_mount))
            } else {
                None
            }
        };

        if let Some((component, engine, instance_id, is_mount)) = component_prep {
            let fn_name = if is_mount { "mount" } else { "update-context" };
            let params_str = context
                .as_ref()
                .map(Value::to_string)
                .unwrap_or_else(|| "{}".to_owned());
            let ctx_val = json!({
                "view": surface_key,
                "surface": surface_key,
                "params": params_str,
                "theme": "light",
                "width": Value::Null,
                "height": Value::Null,
                "locale": "en-US",
            });
            let args = [json!({ "$big": instance_id.to_string() }), ctx_val];
            let call_res = {
                let mut handle = component.lock().unwrap_or_else(|e| e.into_inner());
                if handle.has_export("ui-events", "mount") {
                    Some(match &engine {
                        Some(eng) => handle.call_export_within(
                            "ui-events",
                            fn_name,
                            &args,
                            eng,
                            UI_CALL_DEADLINE_MS,
                        ),
                        None => handle.call_export("ui-events", fn_name, &args),
                    })
                } else {
                    None
                }
            };
            if let Some(res) = call_res {
                if let Some(failure) = component_call_failure(&format!("ui-events.{fn_name}"), &res) {
                    if let Ok(mut runtime) = host.lock() {
                        runtime.fail_queued_call(
                            plugin_id,
                            &component,
                            &format!("ui-events.{fn_name}"),
                            &failure,
                        );
                    }
                    return Err(failure);
                }
                if let Ok(mut runtime) = host.lock() {
                    if let Some(rec) = runtime.plugins.get_mut(plugin_id) {
                        if let Some(tree) = apply_component_render_result(
                            rec,
                            surface_key,
                            instance_id,
                            res,
                            engine.as_ref(),
                        ) {
                            return Ok(tree);
                        }
                    }
                }
            }
        }

        let mut runtime = host
            .lock()
            .map_err(|_| "plugin host lock poisoned".to_owned())?;
        runtime.render_ui_tree(plugin_id, surface_key, context)
    }

    /// Invokes a declarative UI section/view action without holding `host`'s mutex while the
    /// component runs, with [`UI_CALL_DEADLINE_MS`] and [`PluginUiHost::interactive`] enabled so
    /// section buttons can open `ui.confirm` / `ui.prompt` / `ui.alert` / `ui.popup-menu`.
    pub fn invoke_ui_action_off_lock(
        host: &Arc<Mutex<Self>>,
        action: PluginUiAction,
    ) -> Result<PluginUiTree, String> {
        let plugin_id = action.plugin_id.clone();
        let surface = action
            .payload
            .get("surface")
            .and_then(Value::as_str)
            .unwrap_or("preferences-pane")
            .to_owned();

        let component_prep = {
            let runtime = host
                .lock()
                .map_err(|_| "plugin host lock poisoned".to_owned())?;
            let engine = runtime
                .sandbox
                .get()
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.engine().clone());
            let ui_host = runtime.plugin_ui_host();
            let rec = runtime
                .plugins
                .get(&plugin_id)
                .ok_or_else(|| format!("unknown plugin id: {plugin_id}"))?;
            if let Some(component) = rec.component.clone() {
                if may_wait_for_user(&component) {
                    return Err("this plugin is still waiting for your answer".to_owned());
                }
                if let Some(&instance_id) = rec.ui_instances.get(&surface) {
                    let rev = rec.wit_ui_trees.get(&surface).map_or(0, |t| t.rev);
                    Some((component, engine, ui_host, instance_id, rev))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((component, engine, ui_host, instance_id, rev)) = component_prep {
            let event_val = json!({
                "handler": action.control_id,
                "nodeKey": action.control_id,
                "kind": "press",
                "modifiers": {},
                "payload": { "tag": "none" },
                "rev": { "$big": rev.to_string() },
            });
            let args = [json!({ "$big": instance_id.to_string() }), event_val];
            let call_res = {
                let mut handle = component.lock().unwrap_or_else(|e| e.into_inner());
                if handle.has_export("ui-events", "on-event") {
                    Some(ui_host.interactive(&plugin_id, || match &engine {
                        Some(eng) => handle.call_export_within(
                            "ui-events",
                            "on-event",
                            &args,
                            eng,
                            UI_CALL_DEADLINE_MS,
                        ),
                        None => handle.call_export("ui-events", "on-event", &args),
                    }))
                } else {
                    None
                }
            };
            if let Some(res) = call_res {
                if let Some(failure) = component_call_failure("ui-events.on-event", &res) {
                    if let Ok(mut runtime) = host.lock() {
                        runtime.fail_queued_call(
                            &plugin_id,
                            &component,
                            "ui-events.on-event",
                            &failure,
                        );
                    }
                    return Err(failure);
                }
                if let Ok(mut runtime) = host.lock() {
                    runtime.sync_shared_runtime_contributions();
                    if let Some(rec) = runtime.plugins.get_mut(&plugin_id) {
                        if let Some(tree) = apply_component_render_result(
                            rec,
                            &surface,
                            instance_id,
                            res,
                            engine.as_ref(),
                        ) {
                            return Ok(tree);
                        }
                    }
                }
            }
        }

        let mut runtime = host
            .lock()
            .map_err(|_| "plugin host lock poisoned".to_owned())?;
        runtime.invoke_ui_action(action)
    }

    /// Runs `extend-handlers.on-menu-showing` off the runtime lock for every registered menu on
    /// `targets` that asked for the `showing` hook, waiting at most `budget_ms` total (120 ms per
    /// `extend.wit`). Busy plugins are skipped immediately; results update `extend_registry`.
    pub fn refresh_menu_showing_off_lock(
        host: &Arc<Mutex<Self>>,
        targets: &[crate::host_extend::MenuTarget],
        context_for: impl Fn(&str) -> Value,
        budget_ms: u64,
    ) -> usize {
        let (jobs, extend_registry, engine) = {
            let Ok(runtime) = host.try_lock() else {
                return 0;
            };
            let extend_registry = runtime.extend_registry();
            let pairs: Vec<(String, String)> = {
                let reg = extend_registry.lock();
                let mut seen = HashSet::new();
                let mut out = Vec::new();
                for &target in targets {
                    for pair in reg.showing_menus(target) {
                        if seen.insert(pair.clone()) {
                            out.push(pair);
                        }
                    }
                }
                out
            };
            if pairs.is_empty() {
                return 0;
            }
            let engine = runtime
                .sandbox
                .get()
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.engine().clone());
            let mut jobs = Vec::new();
            for (plugin_id, menu_id) in pairs {
                let Some(component) = runtime
                    .plugins
                    .get(&plugin_id)
                    .and_then(|r| r.component.clone())
                else {
                    continue;
                };
                if idle(&component).is_none() {
                    continue;
                }
                let ctx = context_for(&plugin_id);
                jobs.push((plugin_id, menu_id, component, ctx));
            }
            (jobs, extend_registry, engine)
        };

        if jobs.is_empty() {
            return 0;
        }

        let total = jobs.len();
        let (tx, rx) = std::sync::mpsc::channel::<(String, String, Result<Value, String>)>();
        for (plugin_id, menu_id, component, ctx) in jobs {
            let tx = tx.clone();
            let engine = engine.clone();
            queue_worker_job(move || {
                let outcome = {
                    let Some(mut handle) = idle(&component) else {
                        let _ = tx.send((
                            plugin_id,
                            menu_id,
                            Err("plugin is busy".to_owned()),
                        ));
                        return;
                    };
                    if !handle.has_export("extend-handlers", "on-menu-showing") {
                        return;
                    }
                    let args = [json!(menu_id), ctx];
                    let res = match &engine {
                        Some(eng) => handle.call_export_within(
                            "extend-handlers",
                            "on-menu-showing",
                            &args,
                            eng,
                            budget_ms.max(1),
                        ),
                        None => handle.call_export("extend-handlers", "on-menu-showing", &args),
                    };
                    match res {
                        WireResult::Ok(val) => Ok(val),
                        WireResult::Err(err) => Err(format!("{err:?}")),
                    }
                };
                let _ = tx.send((plugin_id, menu_id, outcome));
            });
        }
        drop(tx);

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(budget_ms);
        let mut applied = 0usize;
        for _ in 0..total {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match rx.recv_timeout(rem) {
                Ok((plugin_id, menu_id, result)) => {
                    let ok = result.is_ok();
                    extend_registry
                        .lock()
                        .apply_showing_result(&plugin_id, &menu_id, result);
                    if ok {
                        applied += 1;
                    }
                }
                Err(_) => break,
            }
        }
        applied
    }

    /// Makes one call into a plugin and returns its answer, without holding `host`'s mutex while the plugin runs. For
    /// a background thread: a plugin that is busy with another call gets [`CALL_WAIT_MS`] to finish it. The plugin
    /// cannot wait for the user in this call: `confirm`, `prompt` and `popup-menu` answer "dismissed". A trap or a
    /// call that takes longer than [`UI_CALL_DEADLINE_MS`] turns the plugin off.
    pub fn call_plugin_off_lock(
        host: &Arc<Mutex<Self>>,
        call: &crate::host_extend::PluginCall,
    ) -> Result<Value, String> {
        Self::call_off_lock_if(host, call, |_| Ok(()))
    }

    /// The same, if `allowed` still says so once it is the turn of this call.
    pub(super) fn call_off_lock_if(
        host: &Arc<Mutex<Self>>,
        call: &crate::host_extend::PluginCall,
        allowed: impl Fn(&SharedImportState) -> Result<(), String>,
    ) -> Result<Value, String> {
        let (component, engine, shared) = {
            let runtime = host.lock().map_err(|_| "the plugin host is gone".to_owned())?;
            if call.func == "on-column-values" {
                runtime
                    .require_permission(&call.plugin, "library.read")
                    .map_err(|e| format!("permission denied: {e}"))?;
            }
            let component = runtime
                .plugins
                .get(&call.plugin)
                .and_then(|r| r.component.clone())
                .ok_or_else(|| "the plugin is not running".to_owned())?;
            let engine = runtime
                .sandbox
                .get()
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.engine().clone());
            (component, engine, Arc::clone(&runtime.shared_imports))
        };
        let result = {
            let give_up = std::time::Instant::now() + std::time::Duration::from_millis(CALL_WAIT_MS);
            let mut guard = loop {
                if let Some(guard) = lock_answering(&component) {
                    break guard;
                }
                if std::time::Instant::now() >= give_up {
                    return Err("the plugin is busy".to_owned());
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            // The runtime let go of it: the plugin was turned off, updated or removed meanwhile.
            if Arc::strong_count(&component) == 1 {
                return Err("the plugin is not running".to_owned());
            }
            allowed(&*shared.lock().map_err(|_| "the plugin host is gone".to_owned())?)?;
            if !guard.handle.has_export(call.interface, call.func) {
                return Err(format!("the plugin has no {}.{}", call.interface, call.func));
            }
            match &engine {
                Some(eng) => guard.handle.call_export_within(
                    call.interface,
                    call.func,
                    &call.args,
                    eng,
                    UI_CALL_DEADLINE_MS,
                ),
                None => guard.handle.call_export(call.interface, call.func, &call.args),
            }
        };
        let message = match result {
            WireResult::Ok(value) => return Ok(value),
            WireResult::Err(WireError::Trap { message, .. })
            | WireResult::Err(WireError::Reentrant { message, .. }) => message,
            WireResult::Err(WireError::Timeout { ms, phase }) => {
                format!("It did not finish within {ms} ms ({phase}).")
            }
            WireResult::Err(WireError::Wit { payload }) => {
                return Err(match &payload["val"] {
                    Value::String(message) => message.clone(),
                    _ => payload.to_string(),
                });
            }
            WireResult::Err(err) => return Err(format!("{err:?}")),
        };
        if let Ok(mut runtime) = host.lock() {
            let callback = format!("{}.{}", call.interface, call.func);
            runtime.fail_queued_call(&call.plugin, &component, &callback, &message);
        }
        Err(message)
    }

    /// Calls `(interface, function, arguments)` exports of one plugin on another thread, after the calls already
    /// queued for it, without holding the runtime's lock: `alert`, `confirm`, `prompt` and `popup-menu` made inside
    /// them wait for the user. Never blocks the caller. `ui-events` results draw the dialog `dialog`.
    pub fn queue_calls(
        host: &Arc<Mutex<Self>>,
        plugin_id: &str,
        dialog: Option<u64>,
        calls: Vec<(&'static str, &'static str, Vec<Value>)>,
    ) {
        let shared = Arc::clone(host);
        let plugin = plugin_id.to_owned();
        queue_job(format!("{:p}/{plugin_id}", Arc::as_ptr(host)), move || {
            Self::run_calls(&shared, &plugin, dialog, &calls);
        });
    }

    /// The body of [`Self::queue_calls`]: runs with [`UI_CALL_DEADLINE_MS`] (paused while waiting
    /// for the user to answer `ui.alert`/`confirm`/`prompt`/`popup-menu`).
    fn run_calls(
        host: &Mutex<Self>,
        plugin_id: &str,
        dialog: Option<u64>,
        calls: &[(&str, &str, Vec<Value>)],
    ) {
        let running = host.lock().ok().and_then(|runtime| {
            let component = runtime.plugins.get(plugin_id)?.component.clone()?;
            let engine = runtime
                .sandbox
                .get()
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.engine().clone());
            Some((component, runtime.plugin_ui_host(), engine))
        });
        let Some((component, ui_host, engine)) = running else {
            return;
        };
        for (iface, func, args) in calls {
            // The runtime let go of it: the plugin was turned off, updated or removed meanwhile.
            if Arc::strong_count(&component) == 1 {
                return;
            }
            let result = {
                let mut handle = component.lock().unwrap_or_else(|e| e.into_inner());
                if !handle.has_export(iface, func) {
                    continue;
                }
                ui_host.interactive(plugin_id, || match &engine {
                    Some(eng) => {
                        handle.call_export_within(iface, func, args, eng, UI_CALL_DEADLINE_MS)
                    }
                    None => handle.call_export(iface, func, args),
                })
            };
            match result {
                WireResult::Ok(value) => {
                    if let Some(instance) = dialog.filter(|_| *func != "unmount") {
                        ui_host.apply_dialog_render_result(plugin_id, instance, &value);
                    }
                }
                WireResult::Err(WireError::Trap { message, .. }) => {
                    if let Ok(mut runtime) = host.lock() {
                        let callback = format!("{iface}.{func}");
                        runtime.fail_queued_call(plugin_id, &component, &callback, &message);
                    }
                    return;
                }
                WireResult::Err(WireError::Timeout { ms, phase }) => {
                    let callback = format!("{iface}.{func}");
                    let message = format!("It did not finish {callback} within {ms} ms ({phase}).");
                    if let Ok(mut runtime) = host.lock() {
                        runtime.fail_queued_call(plugin_id, &component, &callback, &message);
                    }
                    return;
                }
                WireResult::Err(WireError::Reentrant { message, .. }) => {
                    if let Ok(mut runtime) = host.lock() {
                        let callback = format!("{iface}.{func}");
                        runtime.fail_queued_call(plugin_id, &component, &callback, &message);
                    }
                    return;
                }
                WireResult::Err(err) => {
                    log::warn!("plugin '{plugin_id}': {iface}.{func} failed: {err:?}");
                }
            }
        }
        if let Ok(mut runtime) = host.lock() {
            runtime.sync_shared_runtime_contributions();
        }
    }

    /// A queued call trapped: turn the plugin off, unless it was restarted while the call ran.
    fn fail_queued_call(
        &mut self,
        plugin: &str,
        component: &SharedComponent,
        callback: &str,
        message: &str,
    ) {
        let current = self.plugins.get(plugin).and_then(|r| r.component.as_ref());
        if !current.is_some_and(|c| Arc::ptr_eq(c, component)) {
            return;
        }
        log::warn!("plugin '{plugin}' trapped in {callback}: {message}");
        let report = self
            .record_plugin_failure(plugin, &format!("It stopped in {callback}: {message}"));
        self.defer_failures([report]);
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
            if rec.summary.world == "language-pack" {
                // Data-only language pack: register translations, never start WASM code.
                let _ = zn_i18n::load_pack_from_dir(
                    &rec.summary.plugin_dir,
                    zn_i18n::PackTrust::ThirdParty,
                );
                return Ok(WireResult::Ok(Value::Null));
            }
            if is_document_format_only(rec) {
                // Nothing to start: its instances are made per open document.
                return Ok(WireResult::Ok(Value::Null));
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
            rec.component = Some(Arc::new(Mutex::new(handle)));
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
        if self
            .plugins
            .get(id)
            .is_some_and(|r| r.summary.world == "language-pack")
        {
            zn_i18n::unregister_external_pack_by_plugin_id(id);
            return Ok(());
        }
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
            st.chat_prompts.clear(id);
            if let Some(ctx) = st.host_context.as_ref() {
                ctx.clear_plugin_state(id);
            }
        }
        Ok(())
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
    fn a_stopped_or_failed_plugin_has_no_prompts_and_text_comes_from_its_messages() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("zinc-chat-prompts-{nanos}"));
        let messages = dir.join("locale/en-US");
        std::fs::create_dir_all(&messages).expect("messages folder");
        std::fs::write(messages.join("plugin.ftl"), "sum-title = Summary\nsum = Summarise {title}\n")
            .expect("messages");
        let mut host = PluginHostRuntime::empty();
        for id in ["stops@zinc.test", "fails@zinc.test"] {
            host.plugins.insert(id.to_owned(), test_record(id, None));
            host.shared_imports
                .lock()
                .unwrap()
                .plugin_dirs
                .insert(id.to_owned(), dir.clone());
            let own = |id: &str| json!({ "tag": "localized", "val": { "id": id, "args": [] } });
            let prompt = json!({ "id": "sum", "title": own("sum-title"), "text": own("sum") });
            host.call_host_import(id, "chat", "set-prompts", &[json!([prompt])])
                .expect("no permission is needed");
        }
        let prompts = host.chat_prompts();
        assert_eq!(prompts.list().len(), 2);
        let first = &prompts.list()[0].1[0];
        assert_eq!((first.title.as_str(), first.text.as_str()), ("Summary", "Summarise {title}"));

        let _ = host.stop_plugin("stops@zinc.test");
        assert_eq!(prompts.list().len(), 1);
        host.record_plugin_failure("fails@zinc.test", "trap");
        assert!(prompts.list().is_empty());
        let _ = std::fs::remove_dir_all(dir);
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

    #[test]
    fn queued_jobs_of_one_key_run_in_order_without_blocking_the_caller() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let first = tx.clone();
        queue_job("order-test".to_owned(), move || {
            gate.recv_timeout(std::time::Duration::from_secs(5)).ok();
            first.send(1).ok();
        });
        queue_job("order-test".to_owned(), move || {
            tx.send(2).ok();
        });
        assert!(rx.try_recv().is_err(), "the caller does not run or wait for jobs");
        release.send(()).unwrap();
        let wait = std::time::Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(wait), Ok(1));
        assert_eq!(rx.recv_timeout(wait), Ok(2));
    }

    #[test]
    fn a_dispatch_returns_while_the_runtime_is_locked_and_runs_afterwards() {
        let host = Arc::new(Mutex::new(PluginHostRuntime::empty()));
        let (tx, rx) = std::sync::mpsc::channel();
        let held = host.lock().unwrap();
        PluginHostRuntime::queue_dispatch(&host, move |_| {
            tx.send(()).ok();
            Vec::new()
        });
        assert!(rx.try_recv().is_err());
        drop(held);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(()));
    }

    /// A component whose `wait` calls the host once and returns, and whose `spin` never returns.
    fn gate_component() -> Vec<u8> {
        use wasm_encoder::{
            BlockType, CodeSection, CustomSection, EntityType, ExportKind, ExportSection, Function,
            FunctionSection, ImportSection, Instruction as I, Module, TypeSection,
        };
        use wit_component::{metadata, ComponentEncoder, StringEncoding};
        use wit_parser::{Resolve, UnresolvedPackageGroup};

        let mut resolve = Resolve::new();
        let group = UnresolvedPackageGroup::parse(
            "gate.wit",
            "package test:deadline;\n\
             interface gate { pause: func(); }\n\
             interface guest { wait: func(); spin: func(); }\n\
             world gated { import gate; export guest; }\n",
        )
        .expect("wit");
        let package = resolve.push_group(group).expect("package");
        let world = resolve
            .select_world(&[package], Some("gated"))
            .expect("world");
        let interface_types =
            metadata::encode(&resolve, world, StringEncoding::UTF8, None, false).expect("types");

        let mut types = TypeSection::new();
        types.ty().function([], []);
        let mut imports = ImportSection::new();
        imports.import("test:deadline/gate", "pause", EntityType::Function(0));
        let mut functions = FunctionSection::new();
        functions.function(0).function(0);
        let mut exports = ExportSection::new();
        exports.export("test:deadline/guest#wait", ExportKind::Func, 1);
        exports.export("test:deadline/guest#spin", ExportKind::Func, 2);
        let mut code = CodeSection::new();
        // The loop after the host call is where Wasmtime looks at the epoch once more.
        let mut wait = Function::new([]);
        wait.instruction(&I::Call(0))
            .instruction(&I::Loop(BlockType::Empty))
            .instruction(&I::End)
            .instruction(&I::End);
        code.function(&wait);
        let mut spin = Function::new([]);
        spin.instruction(&I::Loop(BlockType::Empty))
            .instruction(&I::Br(0))
            .instruction(&I::End)
            .instruction(&I::End);
        code.function(&spin);

        let mut module = Module::new();
        module
            .section(&types)
            .section(&imports)
            .section(&functions)
            .section(&exports)
            .section(&code)
            .section(&CustomSection {
                name: "component-type:gated".into(),
                data: interface_types.into(),
            });
        ComponentEncoder::default()
            .module(&module.finish())
            .expect("module")
            .validate(true)
            .encode()
            .expect("component")
    }

    /// Holds the guest inside its host call until the test lets go.
    struct Gate {
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl ComponentImportDispatcher for Gate {
        fn call_import(
            &self,
            _plugin_id: &str,
            _iface: &str,
            _func: &str,
            _args: &[Value],
        ) -> std::result::Result<Value, ComponentImportError> {
            self.entered.send(()).ok();
            if let Ok(release) = self.release.lock() {
                release.recv_timeout(std::time::Duration::from_secs(30)).ok();
            }
            Ok(Value::Null)
        }
    }

    #[test]
    fn one_plugins_timeout_does_not_interrupt_a_plugin_waiting_for_the_user() {
        let sandbox = WasmSandboxEngine::new().expect("engine");
        let component = Component::new(sandbox.engine(), gate_component()).expect("compile");
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let gate: Arc<dyn ComponentImportDispatcher> = Arc::new(Gate {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        });
        // The runaway has to hit its deadline, not run out of fuel.
        let policy = SandboxPolicy {
            fuel_limit: u64::MAX / 2,
            ..SandboxPolicy::default()
        };
        let mut waiting = sandbox
            .instantiate_component("waiting@zinc.test", &component, policy.clone(), gate.clone())
            .expect("waiting instance");
        let mut runaway = sandbox
            .instantiate_component("runaway@zinc.test", &component, policy, gate)
            .expect("runaway instance");

        std::thread::scope(|scope| {
            let answered =
                scope.spawn(move || waiting.call_export("test:deadline/guest", "wait", &[]));
            entered
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("the guest is in its host call");
            let stopped = runaway.call_export_within(
                "test:deadline/guest",
                "spin",
                &[],
                sandbox.engine(),
                50,
            );
            release.send(()).expect("release");
            assert!(
                matches!(stopped, WireResult::Err(WireError::Timeout { .. })),
                "{stopped:?}"
            );
            let answered = answered.join().expect("thread");
            assert!(matches!(answered, WireResult::Ok(_)), "{answered:?}");
        });
    }

    #[test]
    fn a_plugin_that_answers_the_app_is_not_taken_for_one_that_waits_for_the_user() {
        let sandbox = WasmSandboxEngine::new().expect("engine");
        let component = Component::new(sandbox.engine(), gate_component()).expect("compile");
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let gate: Arc<dyn ComponentImportDispatcher> = Arc::new(Gate {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        });
        let instance: SharedComponent = Arc::new(Mutex::new(
            sandbox
                .instantiate_component("busy@zinc.test", &component, SandboxPolicy::default(), gate)
                .expect("instance"),
        ));
        assert!(!may_wait_for_user(&instance));
        for answers_the_app in [true, false] {
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut handle = instance.lock().expect("lock");
                    let _answering = answers_the_app.then(|| Answering::new(&instance));
                    handle.call_export("test:deadline/guest", "wait", &[])
                });
                entered
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .expect("the guest is in its host call");
                let waits = may_wait_for_user(&instance);
                release.send(()).expect("release");
                assert_eq!(waits, !answers_the_app);
            });
        }
        assert!(!may_wait_for_user(&instance));
    }

    #[test]
    fn pump_events_off_lock_runs_timers_without_holding_host_lock() {
        let host = Arc::new(Mutex::new(PluginHostRuntime::empty()));
        {
            let h = host.lock().unwrap();
            let bus = h.event_bus();
            let mut bus = bus.lock().unwrap();
            bus.register_plugin("timer-demo@zinc.test");
            bus.set_timer("timer-demo@zinc.test", TimerKind::Timeout, 10, 0)
                .expect("timer");
        }
        let (reports, next_due) = PluginHostRuntime::pump_events_off_lock(&host, 10);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].callback(), "events.on-timer");
        assert_eq!(next_due, None);
    }

    #[test]
    fn the_pump_comes_back_for_what_it_could_not_deliver() {
        let host = Arc::new(Mutex::new(PluginHostRuntime::empty()));
        let plan = |now_ms| host.lock().unwrap().plan_pump(now_ms);
        assert_eq!(plan(10), None);

        let delivery = Delivery {
            plugin: "demo.plugin".to_owned(),
            iface: "events".to_owned(),
            func: "on-locale-changed".to_owned(),
            args: Vec::new(),
            priority: 0,
            subscription: 0,
            event: "locale-changed".to_owned(),
            timer: None,
        };
        host.lock().unwrap().defer(&delivery);
        assert_eq!(plan(10), Some(10 + DEFERRED_RETRY_MS));

        let failed = PluginEventReport::new(&delivery, EventOutcome::Failed("x".to_owned()));
        let skipped = PluginEventReport::skipped(&delivery, "y");
        host.lock().unwrap().defer_failures([skipped, failed]);
        assert_eq!(plan(10), Some(10), "the app is told about a failure at once");
        let (reports, next_due) = PluginHostRuntime::pump_events_off_lock(&host, 20);
        assert_eq!(reports.iter().filter(|r| r.failure().is_some()).count(), 1);
        assert_eq!(next_due, None);
    }

    #[test]
    fn refresh_menu_showing_off_lock_returns_zero_when_no_menus_have_showing_hook() {
        let host = Arc::new(Mutex::new(PluginHostRuntime::empty()));
        let count = PluginHostRuntime::refresh_menu_showing_off_lock(
            &host,
            &[crate::host_extend::MenuTarget::LibraryItem],
            |_| json!({}),
            crate::host_extend::MENU_SHOWING_WAIT_MS,
        );
        assert_eq!(count, 0);
    }

    fn test_record(id: &str, component: Option<SharedComponent>) -> LoadedPluginRecord {
        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": id,
            "name": id,
            "version": "1.0.0",
        }))
        .expect("manifest");
        let declared = declared_permissions(&manifest);
        LoadedPluginRecord {
            summary: PluginSummary {
                id: id.to_owned(),
                name: id.to_owned(),
                version: "1.0.0".to_owned(),
                enabled: true,
                description: None,
                author: None,
                language: None,
                world: "plugin".to_owned(),
                permissions: Vec::new(),
                declared_permissions: declared,
                aot_cached: false,
                wasm_path: None,
                cwasm_path: None,
                plugin_dir: PathBuf::new(),
                is_sample: false,
                pending_approval: Vec::new(),
            },
            manifest,
            raw_manifest: json!({}),
            static_contributions: Vec::new(),
            static_mcp_tools: Vec::new(),
            web_extractor: None,
            document_format: None,
            default_prefs: BTreeMap::new(),
            user_prefs: BTreeMap::new(),
            grants: Grants::default(),
            ui_trees: BTreeMap::new(),
            wit_ui_trees: BTreeMap::new(),
            ui_instances: BTreeMap::new(),
            last_status_note: None,
            component,
            requested_enabled: true,
        }
    }

    /// Minimal real component with the selection case of the WIT reader event. It forwards
    /// the *typed* value through a test-only import, so canonical ABI conversion and callback
    /// invocation are both exercised (a host-side queue assertion alone cannot prove delivery).
    fn selection_probe_component() -> Vec<u8> {
        use wasm_encoder::{
            CodeSection, ConstExpr, CustomSection, EntityType, ExportKind, ExportSection,
            Function, FunctionSection, GlobalSection, GlobalType, ImportSection,
            Instruction as I, MemorySection, MemoryType, Module, TypeSection, ValType,
        };
        use wit_component::{metadata, ComponentEncoder, StringEncoding};
        use wit_parser::{Resolve, UnresolvedPackageGroup};

        // Reuse the production selection/draft records; only the unrelated reader event
        // arms are omitted by this focused probe. Both callback and capture share the type.
        let reader_wit = include_str!("../../../../../plugin-api/wit/reader.wit");
        let definition = |name: &str| {
            let start = reader_wit.find(name).expect("production WIT definition");
            let stop = reader_wit[start..].find("\n  }").expect("record end");
            &reader_wit[start..start + stop + 4]
        };
        let wit = format!(
            "package zinc:plugin@0.1.0;\ninterface event-types {{\n             type item-key = string; type reader-id = string; type json = string;\n             type rect = tuple<f64, f64, f64, f64>;\n{}\n{}\n{}\n{}\n{}\n             variant reader-event {{ selection-changed(selection-change) }}\n}}\n             interface capture {{ use event-types.{{reader-event}}; record-event: func(event: reader-event); }}\n             interface reader-events {{ use event-types.{{reader-event}}; on-reader-event: func(event: reader-event); }}\n             world probe {{ import capture; export reader-events; }}",
            definition("enum annotation-kind {"), definition("record position {"),
            definition("record new-annotation {"), definition("record text-selection {"),
            definition("record selection-change {"),
        );
        let mut resolve = Resolve::new();
        let group = UnresolvedPackageGroup::parse("selection-probe.wit", &wit).expect("probe WIT");
        let package = resolve.push_group(group).expect("package");
        let world = resolve.select_world(&[package], Some("probe")).expect("world");
        let types_section =
            metadata::encode(&resolve, world, StringEncoding::UTF8, None, false).expect("types");

        // The nested selection record exceeds 16 flat canonical ABI parameters, so both
        // the lifted callback and lowered capture pass one pointer into guest memory.
        let mut types = TypeSection::new();
        types.ty().function([ValType::I32], []);
        types.ty().function([ValType::I32; 4], [ValType::I32]);
        let mut imports = ImportSection::new();
        imports.import("zinc:plugin/capture@0.1.0", "record-event", EntityType::Function(0));
        let mut functions = FunctionSection::new();
        functions.function(1).function(0);
        let mut memories = MemorySection::new();
        memories.memory(MemoryType {
            minimum: 1, maximum: Some(1), memory64: false, shared: false, page_size_log2: None,
        });
        let mut globals = GlobalSection::new();
        globals.global(GlobalType { val_type: ValType::I32, mutable: true, shared: false },
            &ConstExpr::i32_const(1024));
        let mut exports = ExportSection::new();
        exports.export("memory", ExportKind::Memory, 0);
        exports.export("cabi_realloc", ExportKind::Func, 1);
        exports.export("zinc:plugin/reader-events@0.1.0#on-reader-event", ExportKind::Func, 2);
        let mut code = CodeSection::new();
        // Fixed, aligned bump allocation suffices for the few tiny inputs in this test.
        let mut realloc = Function::new([(1, ValType::I32)]);
        realloc.instruction(&I::GlobalGet(0))
            .instruction(&I::I32Const(7)).instruction(&I::I32Add)
            .instruction(&I::I32Const(-8)).instruction(&I::I32And)
            .instruction(&I::LocalTee(4))
            .instruction(&I::LocalGet(3)).instruction(&I::I32Add)
            .instruction(&I::GlobalSet(0)).instruction(&I::LocalGet(4))
            .instruction(&I::End);
        code.function(&realloc);
        let mut callback = Function::new([]);
        callback.instruction(&I::LocalGet(0)).instruction(&I::Call(0)).instruction(&I::End);
        code.function(&callback);
        let mut module = Module::new();
        module.section(&types).section(&imports).section(&functions).section(&memories)
            .section(&globals).section(&exports).section(&code).section(&CustomSection {
                name: "component-type:probe".into(), data: types_section.into(),
            });
        ComponentEncoder::default().module(&module.finish()).expect("module")
            .validate(true).encode().expect("component")
    }

    #[derive(Default)]
    struct SelectionCapture(Mutex<Vec<Value>>);

    impl ComponentImportDispatcher for SelectionCapture {
        fn call_import(
            &self,
            _plugin_id: &str,
            _iface: &str,
            func: &str,
            args: &[Value],
        ) -> std::result::Result<Value, ComponentImportError> {
            assert_eq!(func, "record-event");
            assert_eq!(args.len(), 1);
            self.0.lock().unwrap().push(args[0].clone());
            Ok(Value::Null)
        }
    }

    #[test]
    fn reader_selection_events_reach_a_typed_guest_in_order() {
        let id = "selection-guest@zinc.test";
        let mut runtime = PluginHostRuntime::empty();
        // Never persist synthetic grants or failure state into a real plugin directory.
        runtime.grants_file = None;
        runtime.state_file = None;
        let captured = Arc::new(SelectionCapture::default());
        let component = Component::new(runtime.sandbox().engine(), selection_probe_component())
            .expect("compile real selection component");
        let instance: SharedComponent = Arc::new(Mutex::new(runtime.sandbox()
            .instantiate_component(id, &component, SandboxPolicy::default(), captured.clone())
            .expect("instantiate")));
        runtime.plugins.insert(id.into(), test_record(id, Some(instance.clone())));
        runtime.grant_permission(id, "reader.read").expect("grant");
        runtime.call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])])
            .expect("subscribe");
        let bus = runtime.event_bus();
        let host = Arc::new(Mutex::new(runtime));
        let selection = |text: &str| json!({
            "text": text,
            "draft": {
                "key": null, "kind": "highlight", "color": "#ffd400", "text": text,
                "comment": null, "pageLabel": "1", "sortIndex": null,
                "position": { "pageIndex": 0, "rects": [[1., 2., 3., 4.]], "nextPageRects": [],
                    "paths": [], "width": null, "fontSize": null, "rotation": null, "selector": null },
                "tags": [], "authorName": null, "isExternal": false
            }
        });
        let event = |selection: Value| json!({
            "tag": "selection-changed", "val": {"reader": "PDF00001", "selection": selection}
        });
        let enqueue = |selection: Value| {
            bus.lock().unwrap().enqueue(PluginEvent::ReaderEvent {
                kind: "selection-changed".into(), event: event(selection),
            });
        };
        let pump = || PluginHostRuntime::pump_events_off_lock(&host, monotonic_now_ms()).0;

        // Force the component to look like an interactive call is waiting. The pump must
        // not block and must later deliver A, B, and clear in order.
        let busy = instance.lock().unwrap();
        enqueue(selection("A"));
        let reports = pump();
        assert_eq!(reports.len(), 1);
        assert!(!reports[0].delivered());
        enqueue(selection("B"));
        enqueue(Value::Null);
        assert!(captured.0.lock().unwrap().is_empty());
        drop(busy);
        let reports = pump();
        assert_eq!(reports.len(), 3, "{reports:?}");
        assert!(reports.iter().all(PluginEventReport::delivered), "{reports:?}");
        {
            let received = captured.0.lock().unwrap();
            assert_eq!(received.len(), 3);
            for (record, expected) in received.iter().zip(["A", "B"]) {
                assert_eq!(record["tag"], "selection-changed");
                assert_eq!(record["val"]["reader"], "PDF00001");
                assert_eq!(record["val"]["selection"]["text"], expected);
                assert_eq!(record["val"]["selection"]["draft"]["position"]["pageIndex"], 0);
                assert_eq!(record["val"]["selection"]["draft"]["position"]["rects"], json!([[1., 2., 3., 4.]]));
            }
            assert!(received[2]["val"]["selection"].is_null());
        }
        enqueue(selection("old subscription"));
        host.lock().unwrap().call_host_import(id, "reader", "subscribe", &[json!(["selection-changed"])]).unwrap();
        assert!(pump().is_empty(), "replacing a subscription invalidates its queued text");
        enqueue(selection("revoked"));
        host.lock().unwrap().revoke_permission(id, "reader.read").unwrap();
        assert!(pump().is_empty(), "revocation invalidates its queued text");
        assert_eq!(captured.0.lock().unwrap().len(), 3);
    }

    #[test]
    fn refresh_menu_showing_off_lock_skips_plugin_answering_a_column_call() {
        let sandbox = WasmSandboxEngine::new().expect("engine");
        let component = Component::new(sandbox.engine(), gate_component()).expect("compile");
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let gate: Arc<dyn ComponentImportDispatcher> = Arc::new(Gate {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        });
        let instance: SharedComponent = Arc::new(Mutex::new(
            sandbox
                .instantiate_component("busy-col@zinc.test", &component, SandboxPolicy::default(), gate)
                .expect("instance"),
        ));
        let mut runtime = PluginHostRuntime::empty();
        runtime
            .extend_registry()
            .call(
                "busy-col@zinc.test",
                "register-menu",
                &[json!({
                    "menuId": "m",
                    "target": "library-item",
                    "entries": [{
                        "id": "e",
                        "kind": "item",
                        "label": { "tag": "plain", "val": "E" },
                        "hooks": { "showing": true },
                    }],
                })],
                &|_| true,
            )
            .expect("handled")
            .expect("registered");
        runtime.plugins.insert(
            "busy-col@zinc.test".to_owned(),
            test_record("busy-col@zinc.test", Some(Arc::clone(&instance))),
        );
        let host = Arc::new(Mutex::new(runtime));

        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut guard = lock_answering(&instance).expect("lock");
                guard
                    .handle
                    .call_export("test:deadline/guest", "wait", &[])
            });
            entered
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("guest entered host call");
            let start = std::time::Instant::now();
            let count = PluginHostRuntime::refresh_menu_showing_off_lock(
                &host,
                &[crate::host_extend::MenuTarget::LibraryItem],
                |_| json!({}),
                crate::host_extend::MENU_SHOWING_WAIT_MS,
            );
            let elapsed = start.elapsed();
            release.send(()).expect("release");
            assert_eq!(count, 0, "busy plugin must be skipped");
            assert!(
                elapsed < std::time::Duration::from_millis(500),
                "opening a menu must not wait on a busy column call: {elapsed:?}"
            );
        });
    }

    #[test]
    fn call_plugin_off_lock_requires_library_read_for_column_values() {
        let mut runtime = PluginHostRuntime::empty();
        runtime
            .plugins
            .insert("no-read@zinc.test".to_owned(), test_record("no-read@zinc.test", None));
        let host = Arc::new(Mutex::new(runtime));
        let call = crate::host_extend::PluginCall {
            plugin: "no-read@zinc.test".to_owned(),
            interface: crate::host_extend::HANDLERS_INTERFACE,
            func: "on-column-values",
            args: vec![json!("c"), json!(["ITEM1"])],
        };
        let err = PluginHostRuntime::call_plugin_off_lock(&host, &call).unwrap_err();
        assert!(
            err.contains("permission denied") && err.contains("library.read"),
            "unexpected error: {err}"
        );
    }
}
